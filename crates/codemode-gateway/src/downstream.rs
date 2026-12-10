//! R6 downstream connection: synth started on demand inside the Job, the rmcp client over the guarded pipes, the
//! revision check, the closed latch and the authorized send API (R5). Nothing here restarts synth.

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
};
use rmcp::service::{
    ClientCacheConfig, ClientInitializeError, ClientLifecycleMode, ClientServiceExt, Peer,
    RunningService, ServiceError,
};
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::guard::{self, LINE_CAP, Reply, RequestReceive, SendCounters, SynthClose, SynthState};
use crate::root::is_link;

pub const SYNTH_EXE: &str = "codemode-synth-server.exe";
/// Downstream sends one request may start.
pub const REQUEST_MESSAGES: u32 = 32;
pub const KILL_WAIT: Duration = Duration::from_secs(1);
/// The two revisions this change supports; any other negotiated revision is refused.
pub const REVISIONS: [ProtocolVersion; 2] =
    [ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25];

/// synth's stdout and stdin as the guard sees them.
pub type Pipes = (
    Box<dyn AsyncRead + Send + Unpin>,
    Box<dyn AsyncWrite + Send + Unpin>,
);

/// How synth is started: the fixed executable, or in-memory pipes for in-process tests.
pub enum Launch {
    /// The directory holding the Gateway executable and `codemode-synth-server.exe`.
    Exe(PathBuf),
    Pipes(Box<dyn Fn() -> io::Result<Pipes> + Send + Sync>),
}

/// A send refused or failed; `code` and `call_state` give the R8 values.
#[derive(Clone, Debug, PartialEq)]
pub enum SendError {
    /// The target is not allowed by `decide`; nothing started or sent.
    Denied,
    /// No Job, closed latch or a failed start; nothing sent.
    Unavailable,
    /// The negotiated revision is outside the two; the connection is closed.
    Protocol,
    Timeout {
        dispatched: bool,
    },
    ResourceLimit {
        dispatched: bool,
    },
    MetadataChanged,
    /// The connection closed (synth I/O violation or exit) after send start.
    Closed,
    /// A downstream JSON-RPC error.
    Rpc(ErrorData),
    /// The guard saw a complete reply to the call, but the SDK could not present it as a supported variant.
    Unsupported,
}

impl SendError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Denied => "AuthorizationDenied",
            Self::Unavailable | Self::Closed => "ServerUnavailable",
            Self::Protocol => "ProtocolError",
            Self::Unsupported => "UnsupportedFeature",
            Self::Timeout { .. } => "Timeout",
            Self::ResourceLimit { .. } => "ResourceLimitExceeded",
            Self::MetadataChanged => "MetadataChanged",
            Self::Rpc(_) => "DownstreamError",
        }
    }

    pub fn call_state(&self) -> &'static str {
        match self {
            Self::Denied
            | Self::Unavailable
            | Self::Protocol
            | Self::Timeout { dispatched: false }
            | Self::ResourceLimit { dispatched: false } => "not_dispatched",
            Self::Rpc(_) | Self::Unsupported => "response_received",
            Self::Timeout { dispatched: true }
            | Self::ResourceLimit { dispatched: true }
            | Self::MetadataChanged
            | Self::Closed => "outcome_unknown",
        }
    }
}

enum Conn {
    Idle,
    Ready(RunningService<RoleClient, ClientConfig>),
    Closed,
}

/// The one downstream connection of the process.
pub struct Downstream {
    registration: Registration,
    principal: Principal,
    job_in_place: bool,
    launch: Launch,
    state: Arc<SynthState>,
    starts: AtomicU64,
    child: Arc<Mutex<Option<Child>>>,
    conn: tokio::sync::Mutex<Conn>,
    revision: Mutex<Option<ProtocolVersion>>,
}

impl Downstream {
    /// `job_in_place` is the result of the Job step; without it synth is never started.
    pub fn new(
        registration: Registration,
        principal: Principal,
        job_in_place: bool,
        launch: Launch,
    ) -> Self {
        Self {
            registration,
            principal,
            job_in_place,
            launch,
            state: SynthState::new(),
            starts: AtomicU64::new(0),
            child: Arc::new(Mutex::new(None)),
            conn: tokio::sync::Mutex::new(Conn::Idle),
            revision: Mutex::new(None),
        }
    }

    pub fn counters(&self) -> &SendCounters {
        &self.state.sent
    }

    pub fn synth_starts(&self) -> u64 {
        self.starts.load(Ordering::Relaxed)
    }

    pub fn late(&self) -> u64 {
        self.state.late.load(Ordering::Relaxed)
    }

    pub fn closed(&self) -> Option<SynthClose> {
        self.state.closed()
    }

    pub fn negotiated(&self) -> Option<ProtocolVersion> {
        self.revision.lock().unwrap().clone()
    }

    /// Starts a request's downstream accounting: its deadline, its send count and its receive bytes.
    pub fn begin(&self, deadline: Instant) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            deadline,
            sent: AtomicU32::new(0),
            receive: self.state.begin_request(),
        }
    }

    /// Kills synth through its own child handle and waits at most [`KILL_WAIT`] for it.
    pub async fn shutdown(&self) {
        self.state.close(SynthClose::Shutdown);
        let child = self.child.lock().unwrap().take();
        if let Some(mut child) = child {
            let _ = child.start_kill();
            let _ = timeout(KILL_WAIT, child.wait()).await;
        }
    }

    fn allowed(&self, target: &Target) -> bool {
        decide(&self.registration, &self.principal, target) == Decision::Allow
    }

    /// The connected peer, starting synth on first use (once per process).
    async fn peer(&self, deadline: Instant) -> Result<Peer<RoleClient>, SendError> {
        let mut conn = self.conn.lock().await;
        if self.state.closed().is_some() {
            *conn = Conn::Closed;
        }
        match &*conn {
            Conn::Ready(client) => return Ok(client.peer().clone()),
            Conn::Closed => return Err(SendError::Unavailable),
            Conn::Idle if !self.job_in_place => return Err(SendError::Unavailable),
            Conn::Idle => {}
        }
        // Latched before the attempt: a failed start is never retried.
        *conn = Conn::Closed;
        let client = self.start(deadline).await?;
        let peer = client.peer().clone();
        *conn = Conn::Ready(client);
        Ok(peer)
    }

    async fn start(
        &self,
        deadline: Instant,
    ) -> Result<RunningService<RoleClient, ClientConfig>, SendError> {
        self.starts.fetch_add(1, Ordering::Relaxed);
        let (from_synth, to_synth) = self.spawn().map_err(|_| {
            self.state.close(SynthClose::Exited);
            SendError::Unavailable
        })?;
        let child = self.child.clone();
        let mut closed = self.state.watch_closed();
        tokio::spawn(async move {
            let _ = closed.wait_for(Option::is_some).await;
            if let Some(c) = child.lock().unwrap().as_mut() {
                let _ = c.start_kill();
            }
        });
        let pipes = guard::spawn_synth_guard(self.state.clone(), from_synth, to_synth);
        let transport = AsyncRwTransport::new_client(pipes.rmcp_input, pipes.rmcp_output)
            .with_max_line_length(LINE_CAP);
        let info = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("codemode-gateway", env!("CARGO_PKG_VERSION")),
        );
        let lifecycle = ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            legacy_version: Some(ProtocolVersion::V_2025_11_25),
        };
        let fail = |e: SendError| {
            self.state.close(SynthClose::Negotiation);
            e
        };
        let client =
            match timeout_at(deadline, info.serve_with_lifecycle(transport, lifecycle)).await {
                Err(_) => return Err(fail(SendError::Timeout { dispatched: false })),
                Ok(Err(ClientInitializeError::NoCompatibleProtocolVersion { .. })) => {
                    return Err(fail(SendError::Protocol));
                }
                Ok(Err(_)) => return Err(fail(SendError::Unavailable)),
                Ok(Ok(client)) => client,
            };
        let revision = client
            .peer()
            .peer_info()
            .map(|i| i.protocol_version.clone());
        match revision {
            Some(r) if REVISIONS.contains(&r) => *self.revision.lock().unwrap() = Some(r),
            _ => return Err(fail(SendError::Protocol)),
        }
        client
            .peer()
            .set_response_cache_config(ClientCacheConfig::disabled())
            .await;
        Ok(client)
    }

    fn spawn(&self) -> io::Result<Pipes> {
        let dir = match &self.launch {
            Launch::Pipes(open) => return open(),
            Launch::Exe(dir) => dir,
        };
        let exe = dir.join(SYNTH_EXE);
        let meta = std::fs::symlink_metadata(&exe)?;
        if is_link(&meta) || !meta.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut command = Command::new(&exe);
        command
            .current_dir(dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        let mut child = command.spawn()?;
        let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        *self.child.lock().unwrap() = Some(child);
        Ok((Box::new(stdout), Box::new(stdin)))
    }
}

/// One request's downstream budget hooks: the deadline, sends counted at send start and receive accounting.
pub struct RequestScope<'a> {
    downstream: &'a Downstream,
    deadline: Instant,
    sent: AtomicU32,
    receive: Arc<RequestReceive>,
}

impl Drop for RequestScope<'_> {
    fn drop(&mut self) {
        self.downstream.state.end_request();
    }
}

impl RequestScope<'_> {
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Downstream requests started in this scope.
    pub fn sent(&self) -> u32 {
        self.sent.load(Ordering::Relaxed)
    }

    /// The guard's raw evidence of a complete reply to this scope's most recent send, independent of SDK decoding.
    pub fn reply(&self) -> Option<Reply> {
        self.receive.reply()
    }

    /// Bytes received from synth while this scope was active.
    pub fn received(&self) -> u64 {
        self.receive.bytes.load(Ordering::Relaxed)
    }

    /// One downstream tools/list; needs `Target::Server` allowed. The SDK cache is disabled, so this always sends.
    pub async fn list_tools(
        &self,
        target: &Target,
        params: Option<PaginatedRequestParams>,
    ) -> Result<ListToolsResult, SendError> {
        let ds = self.downstream;
        if !matches!(target, Target::Server(_)) || !ds.allowed(target) {
            return Err(SendError::Denied);
        }
        let peer = self.prepare().await?;
        self.race(peer.list_tools(params)).await
    }

    /// One downstream tools/call through rmcp's variant-preserving call; needs `Target::Tool` allowed for this name.
    pub async fn call_tool(
        &self,
        target: &Target,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, SendError> {
        let ds = self.downstream;
        let named = matches!(target, Target::Tool(_, tool) if *tool == params.name);
        if !named || !ds.allowed(target) {
            return Err(SendError::Denied);
        }
        let peer = self.prepare().await?;
        self.race(peer.call_tool_once(params)).await
    }

    async fn prepare(&self) -> Result<Peer<RoleClient>, SendError> {
        if Instant::now() >= self.deadline {
            return Err(SendError::Timeout { dispatched: false });
        }
        let peer = self.downstream.peer(self.deadline).await?;
        if self.sent.load(Ordering::Relaxed) >= REQUEST_MESSAGES {
            return Err(SendError::ResourceLimit { dispatched: false });
        }
        self.sent.fetch_add(1, Ordering::Relaxed);
        Ok(peer)
    }

    /// Dropping the rmcp future on a limit makes rmcp send notifications/cancelled while the connection is open.
    async fn race<T>(
        &self,
        call: impl Future<Output = Result<T, ServiceError>>,
    ) -> Result<T, SendError> {
        let result = tokio::select! {
            biased;
            _ = self.receive.wait_tripped() => Err(if self.receive.list_changed.load(Ordering::Relaxed) {
                SendError::MetadataChanged
            } else {
                SendError::ResourceLimit { dispatched: true }
            }),
            _ = sleep_until(self.deadline) => Err(SendError::Timeout { dispatched: true }),
            r = call => r.map_err(|e| match e {
                ServiceError::McpError(e) => SendError::Rpc(e),
                ServiceError::UnexpectedResponse => SendError::Unsupported,
                _ => SendError::Closed,
            }),
        };
        // Receipt is the guard's view (R8): a complete reply the SDK failed to deliver is response_received.
        match result {
            Err(SendError::Timeout { dispatched: true } | SendError::Closed)
                if self.receive.reply().is_some() =>
            {
                Err(SendError::Unsupported)
            }
            other => other,
        }
    }
}

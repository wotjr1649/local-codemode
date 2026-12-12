//! R6 downstream connection: synth started on demand inside the Job, the rmcp client over the guarded pipes, the
//! revision check, the closed latch and the authorized send API (R5). Nothing here restarts synth.

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelledNotificationParam, ClientCapabilities,
    ClientConfig, ErrorData, Implementation, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, RequestMetaObject,
};
use rmcp::service::{
    ClientCacheConfig, ClientInitializeError, ClientLifecycleMode, ClientServiceExt, Peer,
    RunningService, ServiceError,
};
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
pub use crate::guard::REQUEST_MESSAGES;
use crate::guard::{self, LINE_CAP, Reply, RequestReceive, SendCounters, SynthClose, SynthState};
use crate::job::JobProvider;
use crate::root::is_link;
use crate::spawn::{self, Child};

pub const SYNTH_EXE: &str = "codemode-synth-server.exe";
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
    job: Arc<dyn JobProvider + Send + Sync>,
    job_in_place: bool,
    launch: Launch,
    state: Arc<SynthState>,
    starts: AtomicU64,
    child: Arc<Mutex<Option<Child>>>,
    conn: tokio::sync::Mutex<Conn>,
    revision: Mutex<Option<ProtocolVersion>>,
}

impl Downstream {
    /// Runs the Job step (R6) through `job` before any child exists; without a Job synth is never started, and a
    /// started child the Job does not hold is killed and never used.
    pub fn new(
        registration: Registration,
        principal: Principal,
        job: Arc<dyn JobProvider + Send + Sync>,
        launch: Launch,
    ) -> Self {
        let job_in_place = job.contain_self().is_ok();
        Self {
            registration,
            principal,
            job,
            job_in_place,
            launch,
            state: SynthState::new(),
            starts: AtomicU64::new(0),
            child: Arc::new(Mutex::new(None)),
            conn: tokio::sync::Mutex::new(Conn::Idle),
            revision: Mutex::new(None),
        }
    }

    /// The Job step's result.
    pub fn job_in_place(&self) -> bool {
        self.job_in_place
    }

    /// Whether the Job of the Job step holds this child (the core's start check, m2-run-code R2).
    pub fn job_holds(&self, process: std::os::windows::io::RawHandle) -> bool {
        self.job.holds(process)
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

    /// Starts a request's downstream accounting: its deadline, its message budget and its receive bytes.
    pub fn begin(&self, deadline: Instant) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            receive: self.state.begin_request(deadline),
        }
    }

    /// Kills synth through its own child handle and waits at most [`KILL_WAIT`] for it.
    pub async fn shutdown(&self) {
        self.state.close(SynthClose::Shutdown);
        let child = self.child.lock().unwrap().take();
        if let Some(mut child) = child {
            child.start_kill();
            let _ = timeout(KILL_WAIT, child.wait()).await;
        }
        // Last: a startup child whose exit was never observed gets one more termination request and one shared
        // KILL_WAIT of observation, whatever the slot count.
        spawn::reap(KILL_WAIT);
    }

    fn allowed(&self, target: &Target) -> bool {
        decide(&self.registration, &self.principal, target) == Decision::Allow
    }

    /// The connected peer, starting synth on first use (once per process).
    async fn peer(&self, owner: &Arc<RequestReceive>) -> Result<Peer<RoleClient>, SendError> {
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
        let client = self.start(owner).await?;
        let peer = client.peer().clone();
        *conn = Conn::Ready(client);
        Ok(peer)
    }

    async fn start(
        &self,
        owner: &Arc<RequestReceive>,
    ) -> Result<RunningService<RoleClient, ClientConfig>, SendError> {
        let deadline = owner.deadline();
        self.starts.fetch_add(1, Ordering::Relaxed);
        self.state.set_negotiator(owner);
        let (from_synth, to_synth) = self.spawn().map_err(|_| {
            self.state.close(SynthClose::Exited);
            SendError::Unavailable
        })?;
        let child = self.child.clone();
        let mut closed = self.state.watch_closed();
        tokio::spawn(async move {
            let _ = closed.wait_for(Option::is_some).await;
            if let Some(c) = child.lock().unwrap().as_mut() {
                c.start_kill();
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
        // A closed connection also ends the client, which drops the sends still queued inside it.
        let service = client.cancellation_token();
        let mut closed = self.state.watch_closed();
        tokio::spawn(async move {
            let _ = closed.wait_for(Option::is_some).await;
            service.cancel();
        });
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
        let system_root = std::env::var_os("SystemRoot");
        let spec = spawn::Spec {
            exe: &exe,
            args: &[],
            cwd: dir,
            system_root: system_root.as_deref(),
            kill_on_drop: true,
        };
        // Created suspended and resumed only when the Job holds it; a refused child is ended before it runs.
        let spawn::Spawned {
            child,
            stdin,
            stdout,
        } = spawn::start(spawn::Kind::Synth, &spec, |h| self.job.holds(h)).map_err(|failure| {
            match failure {
                spawn::Failure::Job | spawn::Failure::Resume => {
                    io::Error::from(io::ErrorKind::PermissionDenied)
                }
                spawn::Failure::Failed => io::Error::from(io::ErrorKind::Other),
            }
        })?;
        *self.child.lock().unwrap() = Some(child);
        Ok((Box::new(stdout), Box::new(stdin)))
    }
}

/// One request's downstream budget hooks: the deadline, messages counted at the guard's send boundary and receive
/// accounting.
pub struct RequestScope<'a> {
    downstream: &'a Downstream,
    receive: Arc<RequestReceive>,
}

impl Drop for RequestScope<'_> {
    fn drop(&mut self) {
        self.downstream.state.end_request(&self.receive);
    }
}

impl RequestScope<'_> {
    pub fn deadline(&self) -> Instant {
        self.receive.deadline()
    }

    /// Only shortens the deadline (m2-run-code R8).
    pub fn narrow(&self, deadline: Instant) {
        self.receive.narrow(deadline);
    }

    /// Whether the receive cap ended a send (as opposed to the message budget).
    pub fn over_receive_cap(&self) -> bool {
        self.receive.over_cap()
    }

    /// Downstream messages sent in this scope at the send boundary, negotiation and cancellations included.
    pub fn sent(&self) -> u32 {
        self.receive.messages()
    }

    /// The guard's raw evidence of a complete reply to this scope's most recent send, independent of SDK decoding.
    pub fn reply(&self) -> Option<Reply> {
        self.receive.reply()
    }

    /// The Host cancelled this request: its R8 `call_state` from the guard's raw evidence ([`SynthState::abandon`]).
    pub fn abandon(&self) -> &'static str {
        self.downstream.state.abandon(&self.receive)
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
        let peer = self.prepare(1).await?;
        let mut params = params.unwrap_or_default();
        self.tag(&mut params.meta);
        self.race(&peer, peer.list_tools(Some(params))).await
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
        // The call and its possible cancellation.
        let peer = self.prepare(2).await?;
        let mut params = params;
        // Absent arguments are {} (R4); explicit null never reaches here.
        params.arguments.get_or_insert_default();
        self.tag(&mut params.meta);
        self.race(&peer, peer.call_tool_once(params)).await
    }

    /// Binds the request to this scope before the SDK can queue it; the send boundary removes the tag.
    fn tag(&self, meta: &mut Option<RequestMetaObject>) {
        let serial = self.receive.serial();
        meta.get_or_insert_default()
            .0
            .insert(guard::SCOPE_KEY.into(), serial.into());
    }

    async fn prepare(&self, need: u32) -> Result<Peer<RoleClient>, SendError> {
        if Instant::now() >= self.deadline() {
            return Err(SendError::Timeout { dispatched: false });
        }
        let peer = self.downstream.peer(&self.receive).await?;
        // The send boundary enforces the budget; this only skips a send it would withhold.
        if self.receive.room() < need {
            return Err(SendError::ResourceLimit { dispatched: false });
        }
        Ok(peer)
    }

    /// A call ended by a deadline or limit after send start owes one cancellation while the connection is open. The
    /// guard keeps that obligation until its send boundary consumes it once, so this explicit cancel and the SDK's
    /// best-effort one on drop never both reach synth.
    async fn race<T>(
        &self,
        peer: &Peer<RoleClient>,
        call: impl Future<Output = Result<T, ServiceError>>,
    ) -> Result<T, SendError> {
        let before = self.receive.requests();
        let result = tokio::select! {
            biased;
            _ = self.receive.wait_tripped() => Err(if self.receive.list_changed.load(Ordering::Relaxed) {
                SendError::MetadataChanged
            } else {
                SendError::ResourceLimit { dispatched: true }
            }),
            _ = sleep_until(self.deadline()) => Err(SendError::Timeout { dispatched: true }),
            r = call => r.map_err(|e| match e {
                ServiceError::McpError(e) => SendError::Rpc(e),
                ServiceError::UnexpectedResponse => SendError::Unsupported,
                _ => SendError::Closed,
            }),
        };
        // Send start and receipt are the guard's view (R8): the call passed its send boundary, and a complete reply
        // the SDK failed to deliver is response_received.
        let dispatched = self.receive.requests() > before;
        if matches!(
            result,
            Err(SendError::Timeout { .. }
                | SendError::ResourceLimit { .. }
                | SendError::MetadataChanged)
        ) && let Some(cancel) = self
            .downstream
            .state
            .owed_cancel(&self.receive)
            .and_then(|id| {
                serde_json::from_value::<CancelledNotificationParam>(
                    serde_json::json!({"requestId": id}),
                )
                .ok()
            })
        {
            let _ = timeout(guard::WRITE_DEADLINE, peer.notify_cancelled(cancel)).await;
        }
        match result {
            Err(SendError::Timeout { .. } | SendError::Closed)
                if dispatched && self.receive.reply().is_some() =>
            {
                Err(SendError::Unsupported)
            }
            Err(SendError::Timeout { .. }) => Err(SendError::Timeout { dispatched }),
            Err(SendError::ResourceLimit { .. }) => Err(SendError::ResourceLimit { dispatched }),
            Err(SendError::Closed) if !dispatched => Err(SendError::Unavailable),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::atomic::Ordering as AtomicOrdering;

    use super::*;
    use crate::job::{FakeJob, UncontainedJob};
    use crate::settings::{Host, Mode, ServerEntry, Settings};
    use crate::spawn::testing::{Fake, Observe, cmd_exe, fixture, install};
    use crate::spawn::{Failure, Kind, Spec, occupied, reap};

    fn downstream(job: Arc<dyn JobProvider + Send + Sync>, dir: PathBuf) -> Downstream {
        Downstream::new(
            Registration::from_settings(&Settings {
                profiles: BTreeMap::new(),
                servers: vec![ServerEntry {
                    server_id: "synth".into(),
                    allow: vec!["echo".into()],
                }],
            }),
            Principal {
                mode: Mode::H,
                host: Host::Codex,
            },
            job,
            Launch::Exe(dir),
        )
    }

    fn reap_for_real(kind: Kind) {
        reap(Duration::from_secs(5));
        assert_eq!(
            occupied(kind),
            None,
            "only a real termination observed signaled empties a slot"
        );
    }

    /// AC-4, synth caller: a refused or failed start maps to the existing PermissionDenied or other failure, the
    /// child sits in the synth slot (nothing in the Downstream's own child field), every later synth start is refused
    /// before creation, and through the Host path that is ServerUnavailable, not_dispatched. A caught unwind deposits
    /// the child as well.
    #[tokio::test]
    async fn the_synth_caller_keeps_an_unreaped_start_failure_in_its_slot() {
        let root = fixture("ds-synth-slot", r"exe\codemode-synth-server.exe");
        let dir = root.join("exe");
        let fake = Rc::new(Fake::new(Observe::Never));
        let installed = install(fake.clone());
        let uncontained = downstream(Arc::new(UncontainedJob), dir.clone());
        let kind = |d: &Downstream| d.spawn().err().map(|e| e.kind());

        assert_eq!(kind(&uncontained), Some(io::ErrorKind::PermissionDenied));
        assert!(uncontained.child.lock().unwrap().is_none());
        assert_eq!(occupied(Kind::Synth), Some(false));
        let wraps = fake.wraps();
        assert_eq!(
            kind(&uncontained),
            Some(io::ErrorKind::Other),
            "refused before creation"
        );
        assert_eq!(fake.wraps(), wraps);

        // Through the Host path a fresh connection is refused by the slot: ServerUnavailable, not_dispatched.
        let fresh = downstream(Arc::new(FakeJob(Ok(()))), dir.clone());
        let err = fresh
            .begin(Instant::now() + Duration::from_secs(5))
            .call_tool(
                &Target::Tool("synth".into(), "echo".into()),
                CallToolRequestParams::new("echo".to_owned()),
            )
            .await
            .unwrap_err();
        assert_eq!(err, SendError::Unavailable);
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "not_dispatched")
        );
        assert_eq!((fresh.synth_starts(), fake.wraps()), (1, wraps));

        // Shutdown ends with the reap inside one total KILL_WAIT, whatever the slot count and a stalled wait.
        let cmd = cmd_exe();
        let core = Spec {
            exe: &cmd,
            args: &[],
            cwd: cmd.parent().unwrap(),
            system_root: None,
            kill_on_drop: false,
        };
        let core_fail = crate::spawn::start(Kind::Core, &core, |_| false);
        assert_eq!(core_fail.err(), Some(Failure::Job));
        assert_eq!(
            (occupied(Kind::Core), occupied(Kind::Synth)),
            (Some(false), Some(false))
        );
        drop(installed);
        let stall = Rc::new(Fake::new(Observe::Stall));
        let installed = install(stall.clone());
        let started = Instant::now();
        uncontained.shutdown().await;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(900) && elapsed < Duration::from_millis(1500),
            "{elapsed:?}"
        );
        assert_eq!(stall.terminates(), 2);
        assert!((occupied(Kind::Core).is_some()) && occupied(Kind::Synth).is_some());
        drop(installed);
        reap_for_real(Kind::Core);
        reap_for_real(Kind::Synth);

        // A caught unwind deposits the synth child, membership proven.
        let fake = Rc::new(Fake::new(Observe::Never));
        fake.panic_resume.store(true, AtomicOrdering::SeqCst);
        let installed = install(fake.clone());
        let held = downstream(Arc::new(FakeJob(Ok(()))), dir);
        let caught =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| held.spawn().is_err()));
        assert!(caught.is_err());
        assert_eq!((fake.terminates(), occupied(Kind::Synth)), (1, Some(true)));
        drop(installed);
        reap_for_real(Kind::Synth);
    }
}

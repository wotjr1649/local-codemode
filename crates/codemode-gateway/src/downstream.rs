//! R6 downstream connection: synth started on demand inside the Job, the rmcp client over the guarded pipes, the
//! revision check, the closed latch and the authorized send API (R5). Nothing here restarts synth.

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion, RequestMetaObject,
};
use rmcp::service::{
    ClientCacheConfig, ClientInitializeError, ClientLifecycleMode, ClientServiceExt, Peer,
    RunningService, ServiceError,
};
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
pub use crate::guard::REQUEST_MESSAGES;
use crate::guard::{
    self, LINE_CAP, Receipt, Reply, RequestReceive, SendCounters, SynthClose, SynthState, Work,
};
use crate::job::JobProvider;
use crate::remote::{self, Connector, Report};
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
    /// The directory holding the Gateway executable and `codemode-synth-server.exe`. A `learn` registration never
    /// starts a child and never selects a connector with this launch: it ends as unavailable.
    Exe(PathBuf),
    /// The production remote connector (`learn.microsoft.com`). Only `main.rs` names it, and only for a `learn`
    /// registration; nothing under `tests/` may.
    Learn,
    Pipes(Box<dyn Fn() -> io::Result<Pipes> + Send + Sync>),
    /// A remote downstream over a caller-supplied connector, behind the same guard as the production one.
    Remote(Connector),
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
    /// A message or receive limit. `received`: the guard had accepted the exact operation's complete reply first.
    ResourceLimit {
        dispatched: bool,
        received: bool,
    },
    /// The tools changed. `dispatched` and `received` are the exact operation's own evidence.
    MetadataChanged {
        dispatched: bool,
        received: bool,
    },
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
            Self::MetadataChanged { .. } => "MetadataChanged",
            Self::Rpc(_) => "DownstreamError",
        }
    }

    pub fn call_state(&self) -> &'static str {
        match self {
            Self::Denied
            | Self::Unavailable
            | Self::Protocol
            | Self::Timeout { dispatched: false } => "not_dispatched",
            Self::Rpc(_) | Self::Unsupported => "response_received",
            Self::Timeout { dispatched: true } | Self::Closed => "outcome_unknown",
            // The error code says why the call ended; the state is the operation's own receipt.
            Self::ResourceLimit {
                dispatched,
                received,
            }
            | Self::MetadataChanged {
                dispatched,
                received,
            } => match (dispatched, received) {
                (_, true) => "response_received",
                (true, false) => "outcome_unknown",
                (false, false) => "not_dispatched",
            },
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
    /// Set for a remote downstream: no Job and no child slot is involved in its start.
    connector: Option<Connector>,
    state: Arc<SynthState>,
    starts: AtomicU64,
    child: Arc<Mutex<Option<Child>>>,
    /// A published normal child's exit is still unconfirmed: raised together with the child's publication and cleared
    /// only by that child's positive exit observation ([`settle_exit`]). The child leaving its slot, a closed
    /// connection or a termination request never clears it.
    exit_owed: AtomicBool,
    conn: tokio::sync::Mutex<Conn>,
    revision: Mutex<Option<ProtocolVersion>>,
    /// The most recent core writer's fate (m3 R6): while it is not positively settled, no further core starts.
    /// One slot, replaced only by a start that was admitted, so a stuck writer never accumulates history.
    core_writer: Mutex<Option<Arc<WriterFate>>>,
    /// The most recent core stdout reader's slot: like the writer's, replaced only by an admitted start, and only once
    /// the earlier one was positively resolved.
    core_reader: Mutex<Option<Arc<ReaderFate>>>,
    /// A unit-test stand-in for synth's child in the shutdown stage ([`StandIn`]).
    #[cfg(test)]
    stand_in: Mutex<Option<Arc<StandIn>>>,
}

/// The one absolute wait of an exit observation inside a shutdown stage: one bound, at most [`KILL_WAIT`] from now and
/// never past `until`. A bound already reached leaves nothing to observe: `wait` is not polled, even one that would
/// be ready (expired time is not extended). A completion at or past the bound is late and is not an observation.
/// `None`: no observation inside the bound. Shared by the production child and by the unit-test stand-in, so a
/// control observes this very bound.
async fn observe_exit<F: Future>(wait: F, until: Instant) -> Option<F::Output> {
    let bound = until.min(Instant::now() + KILL_WAIT);
    if Instant::now() >= bound {
        return None;
    }
    let seen = timeout_at(bound, wait).await.ok()?;
    (Instant::now() < bound).then_some(seen)
}

/// Clears `owed` only when `wait` itself reports the exit inside the bound of [`observe_exit`]. A wait error, a
/// passed bound and a dropped future all leave it raised.
async fn settle_exit<F: Future<Output = io::Result<()>>>(
    owed: &AtomicBool,
    wait: F,
    until: Instant,
) {
    if matches!(observe_exit(wait, until).await, Some(Ok(()))) {
        owed.store(false, Ordering::SeqCst);
    }
}

/// Whether no normal synth child is left unresolved: none published with its exit unconfirmed (`owed`) and none kept
/// in the startup slot (`slot`: `Some` of either Job-proof value is an unreaped child; the value is not an exit).
fn exit_settled(owed: bool, slot: Option<bool>) -> bool {
    !owed && slot.is_none()
}

/// A unit-test stand-in for synth's child, observed by the real shutdown stage through [`observe_exit`]. Its
/// termination is always initiated (counted once); its exit is either already pending or never comes, and what the
/// observation took is recorded. It exists only under test and carries no process.
#[cfg(test)]
pub(crate) struct StandIn {
    kills: std::sync::atomic::AtomicU32,
    exit: tokio::sync::Notify,
    observed: Mutex<Option<(Instant, Instant, bool)>>,
}

#[cfg(test)]
impl StandIn {
    /// `exits`: the exit is already there when it is observed; otherwise it never comes.
    pub(crate) fn new(exits: bool) -> Arc<Self> {
        let exit = tokio::sync::Notify::new();
        if exits {
            exit.notify_one();
        }
        Arc::new(Self {
            kills: std::sync::atomic::AtomicU32::new(0),
            exit,
            observed: Mutex::new(None),
        })
    }

    /// How many times termination was requested.
    pub(crate) fn kills(&self) -> u32 {
        self.kills.load(Ordering::SeqCst)
    }

    /// When the observation began and ended, and whether the exit was seen, once it was made.
    pub(crate) fn observed(&self) -> Option<(Instant, Instant, bool)> {
        *self.observed.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// How the core's stdout reader stands. Only `Resolved` lets another core start: the reader saw the stream's end
/// itself, or its owner was lost and the one raw read it left in flight then completed (or none was in flight, or no
/// reader was ever created). A reader still reading, one whose read stayed unobserved at its bound, and one whose task
/// failed all keep the refusal; the process's exit is a separate fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadFate {
    /// Acquired for a start that has not created its reader.
    Reserved,
    Reading,
    /// The owner was lost with one raw read in flight, which a bounded settlement is observing.
    Settling,
    Resolved,
    Unobserved,
}

pub(crate) struct ReaderFate {
    state: Mutex<ReadFate>,
}

impl ReaderFate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ReadFate::Reserved),
        })
    }

    pub(crate) fn get(&self) -> ReadFate {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forward only: an end (`Resolved` or `Unobserved`) is never undone.
    pub(crate) fn to(&self, next: ReadFate) {
        let rank = |fate: ReadFate| match fate {
            ReadFate::Reserved => 0,
            ReadFate::Reading => 1,
            ReadFate::Settling => 2,
            ReadFate::Resolved | ReadFate::Unobserved => 3,
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if rank(next) > rank(*state) {
            *state = next;
        }
    }
}

/// How one core writer stands. Only `Settled` lets another core start: it is reached by the writer's own end after
/// every byte its adapter accepted was observed flushed (or none was accepted). Neither an adapter drop nor a task
/// that merely ended is a settlement, and the process's exit is a separate fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Not ended and not inside adapter I/O (idle, or about to take its next step).
    Running,
    /// Inside a write or flush its adapter has not completed.
    Parked,
    Settled,
    /// A write or flush returned an error.
    Failed,
    /// The absolute bound passed inside adapter I/O: its outcome was never observed.
    Unobserved,
    /// The writer's task was cancelled or unwound before it reached its own end.
    Lost,
}

/// The shared, observable fate of one core writer. The first end wins; an end is final.
pub(crate) struct WriterFate {
    state: tokio::sync::watch::Sender<Fate>,
}

impl WriterFate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: tokio::sync::watch::channel(Fate::Running).0,
        })
    }

    pub(crate) fn get(&self) -> Fate {
        *self.state.borrow()
    }

    /// Moves between `Running` and `Parked` only: an end is never undone.
    pub(crate) fn park(&self, parked: bool) {
        let to = if parked { Fate::Parked } else { Fate::Running };
        self.state.send_if_modified(|f| {
            let open = matches!(*f, Fate::Running | Fate::Parked) && *f != to;
            if open {
                *f = to;
            }
            open
        });
    }

    /// Records the writer's end (any fate but `Running` and `Parked`); the first one wins.
    pub(crate) fn end(&self, fate: Fate) {
        self.state.send_if_modified(|f| {
            let open = matches!(*f, Fate::Running | Fate::Parked);
            if open {
                *f = fate;
            }
            open
        });
    }

    /// Resolves once the writer is neither idle nor about to move: it ended, or is inside adapter I/O.
    pub(crate) async fn quiet(&self) -> Fate {
        let mut rx = self.state.subscribe();
        match rx.wait_for(|f| *f != Fate::Running).await {
            Ok(f) => *f,
            Err(_) => self.get(),
        }
    }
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
        let connector = match &launch {
            Launch::Remote(c) => Some(c.clone()),
            Launch::Learn if registration.learn() => Some(Connector::learn()),
            _ => None,
        };
        let state = if connector.is_some() {
            SynthState::for_remote(principal)
        } else {
            SynthState::for_policy(registration.v2(), principal)
        };
        #[cfg(test)]
        crate::guard::test_tap::publish(&state);
        Self {
            registration,
            principal,
            job,
            job_in_place,
            launch,
            connector,
            state,
            starts: AtomicU64::new(0),
            child: Arc::new(Mutex::new(None)),
            exit_owed: AtomicBool::new(false),
            conn: tokio::sync::Mutex::new(Conn::Idle),
            revision: Mutex::new(None),
            core_writer: Mutex::new(None),
            core_reader: Mutex::new(None),
            #[cfg(test)]
            stand_in: Mutex::new(None),
        }
    }

    /// Installs the stand-in the next shutdown stage terminates and observes in place of a child.
    #[cfg(test)]
    pub(crate) fn install_stand_in(&self, stand_in: Arc<StandIn>) {
        *self.stand_in.lock().unwrap_or_else(|e| e.into_inner()) = Some(stand_in);
    }

    /// The most recent core writer, if any: another core start needs its positive settlement (m3 R6).
    pub(crate) fn core_writer(&self) -> Option<Arc<WriterFate>> {
        self.core_writer.lock().unwrap().clone()
    }

    /// Acquires the one reader slot of the next core start, atomically with the check that the earlier one was
    /// positively resolved; `None` refuses the start.
    pub(crate) fn acquire_reader(&self) -> Option<Arc<ReaderFate>> {
        let mut slot = self.core_reader.lock().unwrap_or_else(|e| e.into_inner());
        if slot
            .as_ref()
            .is_some_and(|earlier| earlier.get() != ReadFate::Resolved)
        {
            return None;
        }
        let fate = ReaderFate::new();
        *slot = Some(fate.clone());
        Some(fate)
    }

    #[cfg(test)]
    pub(crate) fn reader_fate(&self) -> Option<ReadFate> {
        self.core_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|fate| fate.get())
    }

    /// Records the one core writer whose settlement must be observed before the next core start.
    pub(crate) fn hold_core_writer(&self, fate: Arc<WriterFate>) {
        *self.core_writer.lock().unwrap() = Some(fate);
    }

    /// The guard's retirement of `owner` for a decision the relay takes under the Host's order gate, at the instant a
    /// core frame completes: the same operation as [`RequestScope::abandon`] without taking the gate again. `held`
    /// proves the caller holds this connection's gate; the wake ([`Self::wake_guard`]) follows its release.
    pub(crate) fn retire_owner(
        &self,
        owner: &RequestReceive,
        held: &guard::Ordered<'_>,
    ) -> Option<&'static str> {
        self.state.abandon_ordered(owner, held)
    }

    /// Wakes the blocked downstream writer to look at its owner's authority again. Takes no gate.
    pub(crate) fn wake_guard(&self) {
        self.state.revoke();
    }

    pub(crate) fn attach(&self, host: &guard::HostHandle) -> bool {
        self.state.attach(host)
    }

    pub(crate) fn exact(&self) -> bool {
        self.registration.v2()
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

    /// Test only: the guard state, for observation and the test-only holds.
    #[cfg(test)]
    pub(crate) fn guard(&self) -> &Arc<SynthState> {
        &self.state
    }

    /// Starts a request's downstream accounting: its deadline, its message budget and its receive bytes.
    pub fn begin(&self, deadline: Instant) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            receive: self.state.begin_request(deadline),
        }
    }

    /// As [`Self::begin`] for the handler admitted under `ticket`: the scope binds to that admission alone.
    pub fn begin_for(&self, deadline: Instant, ticket: u64) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            receive: self.state.begin_request_for(deadline, ticket),
        }
    }

    /// Whether the normal synth process obligations are resolved: the child this Downstream published has had its
    /// exit confirmed (or none was published) and no startup child stays in the synth slot. Read it after a
    /// shutdown; repeated shutdowns never turn an unresolved result into a resolved one. It says nothing about the
    /// session, the core or the Host side.
    pub fn exit_settled(&self) -> bool {
        exit_settled(
            self.exit_owed.load(Ordering::SeqCst),
            spawn::occupied(spawn::Kind::Synth),
        )
    }

    /// Kills synth through its own child handle and waits at most [`KILL_WAIT`] for it.
    pub async fn shutdown(&self) {
        self.shutdown_until(Instant::now() + KILL_WAIT * 2).await;
    }

    /// [`Self::shutdown`] inside one absolute stage end. The terminations are requested whatever time is left; each
    /// observation takes at most its own limit and never more than what is left of `until`, so a stage whose time is
    /// gone requests and observes nothing (expired time is not extended). A request alone is not an exit: a startup
    /// child still unconfirmed stays in its slot, which keeps its kind refused.
    pub async fn shutdown_until(&self, until: Instant) {
        self.state.close(SynthClose::Shutdown);
        let child = self.child.lock().unwrap().take();
        if let Some(mut child) = child {
            child.start_kill();
            settle_exit(&self.exit_owed, child.wait(), until).await;
        }
        #[cfg(test)]
        {
            let stand_in = self
                .stand_in
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(stand_in) = stand_in {
                stand_in.kills.fetch_add(1, Ordering::SeqCst);
                let begun = Instant::now();
                let exited = observe_exit(stand_in.exit.notified(), until)
                    .await
                    .is_some();
                *stand_in.observed.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((begun, Instant::now(), exited));
            }
        }
        // Last: a startup child whose exit was never observed gets one more termination request and one shared
        // KILL_WAIT of observation (what is left of `until` at most), whatever the slot count.
        spawn::reap(KILL_WAIT.min(until.saturating_duration_since(Instant::now())));
    }

    fn allowed(&self, target: &Target) -> bool {
        decide(&self.registration, &self.principal, target) == Decision::Allow
    }

    /// The connected peer and the connection generation it belongs to, starting synth on first use (once per
    /// process).
    async fn peer(
        &self,
        owner: &Arc<RequestReceive>,
    ) -> Result<(Peer<RoleClient>, u64), SendError> {
        let mut conn = self.conn.lock().await;
        if self.state.closed().is_some() {
            *conn = Conn::Closed;
        }
        match &*conn {
            Conn::Ready(client) => return Ok((client.peer().clone(), self.state.generation())),
            Conn::Closed => return Err(SendError::Unavailable),
            Conn::Idle if !self.job_in_place && self.connector.is_none() => {
                return Err(SendError::Unavailable);
            }
            Conn::Idle => {}
        }
        // Latched before the attempt: a failed start is never retried.
        *conn = Conn::Closed;
        let client = self.start(owner).await?;
        let peer = client.peer().clone();
        *conn = Conn::Ready(client);
        Ok((peer, self.state.generation()))
    }

    async fn start(
        &self,
        owner: &Arc<RequestReceive>,
    ) -> Result<RunningService<RoleClient, ClientConfig>, SendError> {
        let deadline = owner.deadline();
        self.starts.fetch_add(1, Ordering::Relaxed);
        self.state.set_negotiator(owner);
        let (from_synth, to_synth) = {
            let permitted = || {
                owner.owner_live()
                    && !owner.tripped()
                    && Instant::now() < deadline
                    && self.state.closed().is_none()
                    && !self.state.invalidated.load(Ordering::Acquire)
                    && self.allowed(&Target::Server(
                        self.registration.downstream_id().to_owned(),
                    ))
            };
            let boundary = spawn::Boundary {
                order: &owner.order,
                valid: &permitted,
                image: self.exact(),
            };
            self.spawn_checked(&boundary).map_err(|_| {
                self.state.close(SynthClose::Exited);
                SendError::Unavailable
            })?
        };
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
        let remote = self.connector.is_some();
        // A remote downstream never falls back: Discover with the one revision, never `initialize`.
        let lifecycle = if remote {
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            }
        } else {
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                legacy_version: Some(ProtocolVersion::V_2025_11_25),
            }
        };
        let fail = |e: SendError| {
            self.state.close(SynthClose::Negotiation);
            e
        };
        // The refused second discover closed the binding as `Negotiation` before any error reached the SDK.
        let refused = || remote && self.state.closed() == Some(SynthClose::Negotiation);
        let client =
            match timeout_at(deadline, info.serve_with_lifecycle(transport, lifecycle)).await {
                Err(_) => return Err(fail(SendError::Timeout { dispatched: false })),
                Ok(Err(_)) if refused() => return Err(fail(SendError::Protocol)),
                Ok(Err(ClientInitializeError::NoCompatibleProtocolVersion { .. })) => {
                    return Err(fail(SendError::Protocol));
                }
                // Any reply that is not a modern discover result (another revision, -32022, -32020, another
                // JSON-RPC error, a legacy answer) is a protocol answer; a lost connection is not.
                Ok(Err(
                    ClientInitializeError::JsonRpcError(_)
                    | ClientInitializeError::ExpectedInitResult(_),
                )) if remote => return Err(fail(SendError::Protocol)),
                Ok(Err(_)) => return Err(fail(SendError::Unavailable)),
                Ok(Ok(client)) => client,
            };
        let revision = client
            .peer()
            .peer_info()
            .map(|i| i.protocol_version.clone());
        let supported = |r: &ProtocolVersion| {
            if remote {
                *r == ProtocolVersion::V_2026_07_28
            } else {
                REVISIONS.contains(r)
            }
        };
        match revision {
            Some(r) if supported(&r) => *self.revision.lock().unwrap() = Some(r),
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

    #[cfg(test)]
    fn spawn(&self) -> io::Result<Pipes> {
        self.spawn_checked(&spawn::Boundary {
            order: &Mutex::new(()),
            valid: &|| true,
            image: false,
        })
    }
    fn spawn_checked(&self, boundary: &spawn::Boundary<'_>) -> io::Result<Pipes> {
        if let Some(connector) = &self.connector {
            // The same gate and validity check as a child, with nothing to start but the in-process peer.
            let report: Arc<dyn Report> = self.state.clone();
            return boundary
                .enter(|| remote::spawn(report, connector.clone()))
                .ok_or(io::ErrorKind::PermissionDenied.into());
        }
        let dir = match &self.launch {
            Launch::Pipes(open) => {
                return boundary
                    .enter(open)
                    .ok_or(io::ErrorKind::PermissionDenied)?;
            }
            Launch::Exe(_) if self.registration.learn() => {
                return Err(io::ErrorKind::Unsupported.into());
            }
            Launch::Exe(dir) => dir,
            Launch::Remote(_) | Launch::Learn => return Err(io::ErrorKind::Unsupported.into()),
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
        } = spawn::start_bound(spawn::Kind::Synth, &spec, |h| self.job.holds(h), boundary)
            .map_err(|failure| match failure {
                spawn::Failure::Job | spawn::Failure::Resume => {
                    io::Error::from(io::ErrorKind::PermissionDenied)
                }
                spawn::Failure::Failed => io::Error::from(io::ErrorKind::Other),
            })?;
        {
            let mut slot = self.child.lock().unwrap();
            self.exit_owed.store(true, Ordering::SeqCst);
            *slot = Some(child);
        }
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

/// The one operation a decision was issued for. Dropping it, however its consumer ended, retires exactly that
/// operation's unused decision and never a later one's.
struct Token<'a> {
    state: &'a SynthState,
    owner: &'a RequestReceive,
    op: u64,
}

impl Drop for Token<'_> {
    fn drop(&mut self) {
        self.state.retire_op(self.owner, self.op);
    }
}

impl RequestScope<'_> {
    pub(crate) fn owner(&self) -> &Arc<RequestReceive> {
        &self.receive
    }

    pub fn deadline(&self) -> Instant {
        self.receive.deadline()
    }

    /// Only shortens the deadline (m2-run-code R8).
    pub fn narrow(&self, deadline: Instant) {
        self.receive.narrow(deadline);
        // A blocked writer looks again at its horizon.
        self.downstream.state.revoke();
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

    /// Makes `call` the relay call this scope serves. The receipt returned is bound to the next tools/call sent for
    /// it and outlives the call's future: an abandoned call keeps what the guard accepted.
    pub fn relay(&self, call: u64) -> Arc<Receipt> {
        self.receive.bind_relay(call)
    }

    /// One downstream tools/list; needs `Target::Server` allowed. The SDK cache is disabled, so this always sends.
    /// The decision names this cursor, and the writer sends nothing else.
    pub async fn list_tools(
        &self,
        target: &Target,
        params: Option<PaginatedRequestParams>,
    ) -> Result<ListToolsResult, SendError> {
        let ds = self.downstream;
        if !matches!(target, Target::Server(_)) || !ds.allowed(target) {
            return Err(SendError::Denied);
        }
        let mut params = params.unwrap_or_default();
        let work = Work::List {
            cursor: params.cursor.clone(),
        };
        let (peer, generation) = self.prepare(1).await?;
        let (receipt, token) = self.issue(work, generation)?;
        self.tag(&mut params.meta, token.op);
        self.race(&receipt, false, peer.list_tools(Some(params)))
            .await
    }

    /// One downstream tools/call through rmcp's variant-preserving call; needs `Target::Tool` allowed for this name
    /// and these exact arguments. The decision names the tool and the normalized arguments.
    pub async fn call_tool(
        &self,
        target: &Target,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, SendError> {
        let ds = self.downstream;
        let named = matches!(target, Target::Tool(_, tool) if *tool == params.name);
        if !named
            || !ds.registration.allows_call(
                &ds.principal,
                target,
                params.arguments.as_ref().unwrap_or(&Default::default()),
            )
        {
            return Err(SendError::Denied);
        }
        let mut params = params;
        // Absent arguments are {} (R4); explicit null never reaches here.
        params.arguments.get_or_insert_default();
        let work = Work::Call {
            name: params.name.to_string(),
            arguments: serde_json::Value::Object(params.arguments.clone().unwrap_or_default()),
        };
        // The call and its possible cancellation.
        let (peer, generation) = self.prepare(2).await?;
        let (receipt, token) = self.issue(work, generation)?;
        self.tag(&mut params.meta, token.op);
        self.race(&receipt, true, peer.call_tool_once(params)).await
    }

    /// Issues the single-use decision for the one message the SDK is about to queue. The token retires exactly this
    /// operation's decision when it is dropped, however the operation ends.
    fn issue(&self, work: Work, generation: u64) -> Result<(Arc<Receipt>, Token<'_>), SendError> {
        self.downstream
            .state
            .issue(&self.receive, work, generation)
            .map(|(receipt, op)| {
                (
                    receipt,
                    Token {
                        state: &self.downstream.state,
                        owner: &self.receive,
                        op,
                    },
                )
            })
            .ok_or_else(|| {
                if self.receive.over_cap() || self.receive.over_budget() {
                    SendError::ResourceLimit {
                        dispatched: false,
                        received: false,
                    }
                } else if self.receive.refused() {
                    SendError::Denied
                } else {
                    SendError::Unavailable
                }
            })
    }

    /// Binds the request to this scope and to this one operation before the SDK can queue it; the send boundary
    /// removes both tags.
    fn tag(&self, meta: &mut Option<RequestMetaObject>, op: u64) {
        let serial = self.receive.serial();
        let meta = &mut meta.get_or_insert_default().0;
        meta.insert(guard::SCOPE_KEY.into(), serial.into());
        meta.insert(guard::OP_KEY.into(), op.into());
    }

    pub(crate) fn invalidate(&self) {
        let _gate = self.receive.order.lock().unwrap();
        self.downstream
            .state
            .invalidated
            .store(true, Ordering::Release);
        self.receive.stamp(Instant::now());
        self.receive.list_changed.store(true, Ordering::Release);
        drop(_gate);
        self.downstream.state.revoke();
    }

    async fn prepare(&self, need: u32) -> Result<(Peer<RoleClient>, u64), SendError> {
        if self.downstream.state.invalidated.load(Ordering::Acquire)
            || self.receive.list_changed.load(Ordering::Acquire)
        {
            return Err(SendError::Unavailable);
        }
        if Instant::now() >= self.deadline() {
            return Err(SendError::Timeout { dispatched: false });
        }
        let (peer, generation) = self.downstream.peer(&self.receive).await?;
        // The send boundary enforces the budget; this only skips a send it would withhold.
        if self.receive.room() < need {
            return Err(SendError::ResourceLimit {
                dispatched: false,
                received: false,
            });
        }
        Ok((peer, generation))
    }

    /// A call ended by a deadline or limit after send start owes one cancellation while the connection is open. The
    /// guard stamps that obligation at the event and writes it itself, once, through its own send boundary; the SDK's
    /// best-effort cancel on drop is then a duplicate that boundary withholds. Nothing here enqueues a cancel.
    async fn race<T>(
        &self,
        receipt: &Receipt,
        call: bool,
        work: impl Future<Output = Result<T, ServiceError>>,
    ) -> Result<T, SendError> {
        let result = tokio::select! {
            biased;
            _ = self.receive.wait_tripped() => Err(if self.receive.list_changed.load(Ordering::Relaxed) {
                SendError::MetadataChanged { dispatched: true, received: false }
            } else if self.receive.refused() {
                SendError::Denied
            } else {
                SendError::ResourceLimit { dispatched: true, received: false }
            }),
            // The remote transport ended this one request with no reply; classify below maps it by the receipt. A scope
            // stops at its first failed request: the flag is never cleared, so a later request of it ends at once.
            _ = self.receive.wait_failed() => Err(SendError::Closed),
            _ = sleep_until(self.deadline()) => Err(SendError::Timeout { dispatched: true }),
            r = work => r.map_err(|e| match e {
                ServiceError::McpError(e) => SendError::Rpc(e),
                ServiceError::UnexpectedResponse => SendError::Unsupported,
                _ => SendError::Closed,
            }),
        };
        // Send start and receipt are the guard's view (R8), kept per call: the first nonempty poll of this call's
        // line was made, and a complete reply the SDK failed to deliver is response_received.
        let dispatched = receipt.started();
        // The exact operation's own receipt, for a list page as for a call: never a scope or aggregate inference.
        classify(result, call, dispatched, receipt.reply().is_some())
    }
}

/// The error an operation ends in, from how it ended and its own receipt: `dispatched` is that its first nonempty
/// poll was made, `received` that the guard accepted its complete reply.
fn classify<T>(
    result: Result<T, SendError>,
    call: bool,
    dispatched: bool,
    received: bool,
) -> Result<T, SendError> {
    match result {
        // Only a tool call whose reply the guard accepted but the SDK could not present is UnsupportedFeature;
        // a list page that was lost keeps its discovery error (Timeout or ServerUnavailable).
        Err(SendError::Timeout { .. } | SendError::Closed) if call && dispatched && received => {
            Err(SendError::Unsupported)
        }
        Err(SendError::Timeout { .. }) => Err(SendError::Timeout { dispatched }),
        // The code says why it ended; the receipt says what the guard accepted before that.
        Err(SendError::ResourceLimit { .. }) => Err(SendError::ResourceLimit {
            dispatched,
            received,
        }),
        Err(SendError::MetadataChanged { .. }) => Err(SendError::MetadataChanged {
            dispatched,
            received,
        }),
        Err(SendError::Closed) if !dispatched => Err(SendError::Unavailable),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::atomic::Ordering as AtomicOrdering;

    use tokio::time::{sleep, timeout};

    use super::*;
    use crate::job::{FakeJob, UncontainedJob};
    use crate::settings::{Host, Mode, ServerEntry, Settings};
    use crate::spawn::testing::{Fake, Observe, fixture, install};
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
        let cmd = dir.join(SYNTH_EXE);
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
    /// B2-F4 and B2-F5 at the mapping: a limit or a metadata change keeps the exact operation's receipt in its state
    /// whatever its code, in every combination of start and acceptance; a lost list page stays a discovery error
    /// where a lost tool call whose reply was accepted is UnsupportedFeature.
    #[test]
    fn an_operation_ends_in_its_own_receipt_state() {
        let ended = |e: Result<(), SendError>, call, dispatched, received| {
            classify(e, call, dispatched, received).unwrap_err()
        };
        for call in [true, false] {
            for (dispatched, received, state) in [
                (false, false, "not_dispatched"),
                (true, false, "outcome_unknown"),
                (true, true, "response_received"),
            ] {
                let limit = ended(
                    Err(SendError::ResourceLimit {
                        dispatched: true,
                        received: false,
                    }),
                    call,
                    dispatched,
                    received,
                );
                assert_eq!(
                    (limit.code(), limit.call_state()),
                    ("ResourceLimitExceeded", state)
                );
                let changed = ended(
                    Err(SendError::MetadataChanged {
                        dispatched: true,
                        received: false,
                    }),
                    call,
                    dispatched,
                    received,
                );
                assert_eq!(
                    (changed.code(), changed.call_state()),
                    ("MetadataChanged", state)
                );
            }
        }
        // Accepted but undelivered, then the connection or the deadline ended it.
        for lost in [SendError::Closed, SendError::Timeout { dispatched: true }] {
            let call = ended(Err(lost.clone()), true, true, true);
            assert_eq!(call, SendError::Unsupported);
            let page = ended(Err(lost.clone()), false, true, true);
            assert_eq!(page, lost, "a lost list page keeps its discovery error");
        }
        assert_eq!(
            ended(Err(SendError::Closed), false, false, false),
            SendError::Unavailable
        );
        assert_eq!(
            ended(
                Err(SendError::Timeout { dispatched: true }),
                true,
                false,
                false
            ),
            SendError::Timeout { dispatched: false }
        );
    }
    /// B2-R1-F1 support. The guard-level consumer-loss controls model the loss of an operation's consumer by the call
    /// its guard makes on drop. This ties that call to the real type: dropping the operation's token retires exactly
    /// its unused decision.
    #[tokio::test]
    async fn controls_r1_f1_the_operation_token_retires_its_operation_on_drop() {
        let ds = downstream(Arc::new(FakeJob(Ok(()))), PathBuf::new());
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let work = Work::Call {
            name: "echo".to_owned(),
            arguments: serde_json::json!({}),
        };
        let (_, token) = scope
            .issue(work, ds.guard().generation())
            .expect("a decision");
        assert_eq!(scope.receive.pending_op(), Some(token.op));
        drop(token);
        assert_eq!(scope.receive.pending_op(), None, "retired by the drop");
    }

    /// Q1-R1 controls: what one exit observation proves. Only the wait's own `Ok` inside the bound clears the
    /// obligation; nothing here starts a process.
    #[tokio::test(start_paused = true)]
    async fn exit_obligation_is_cleared_only_by_a_positive_observation() {
        let far = Instant::now() + Duration::from_secs(60);
        let owed = || AtomicBool::new(true);
        let still = |o: &AtomicBool| o.load(Ordering::SeqCst);

        let o = owed();
        settle_exit(&o, std::future::ready(Ok(())), far).await;
        assert!(!still(&o), "a positive wait inside the bound");

        let o = owed();
        settle_exit(&o, std::future::ready(Err(io::Error::other("wait"))), far).await;
        assert!(still(&o), "a wait error is not an exit");

        let o = owed();
        let begun = Instant::now();
        settle_exit(&o, std::future::pending(), far).await;
        assert!(still(&o), "a wait that outlasts the bound");
        let waited = begun.elapsed();
        assert!(
            (KILL_WAIT..KILL_WAIT + Duration::from_millis(5)).contains(&waited),
            "the existing bound, not longer: {waited:?}"
        );

        let o = owed();
        let begun = Instant::now();
        settle_exit(&o, std::future::pending(), begun).await;
        assert!(still(&o), "an expired stage obtains no observation");
        assert!(
            begun.elapsed() < Duration::from_millis(5),
            "and no new allowance"
        );

        // A ready success is not polled once the stage is expired, and is not counted at or past the bound.
        let o = owed();
        let polled = AtomicBool::new(false);
        let ready = async {
            polled.store(true, Ordering::SeqCst);
            Ok(())
        };
        settle_exit(&o, ready, Instant::now()).await;
        assert!(
            still(&o),
            "an expired stage leaves even a ready Ok unresolved"
        );
        assert!(!polled.load(Ordering::SeqCst), "the wait was not polled");

        let o = owed();
        let at_bound = Instant::now() + Duration::from_millis(300);
        let on_time = async {
            sleep(Duration::from_millis(250)).await;
            Ok(())
        };
        settle_exit(&o, on_time, at_bound).await;
        assert!(!still(&o), "completing before the bound is positive");
        let o = owed();
        let at_bound = Instant::now() + Duration::from_millis(300);
        let on_bound = async {
            sleep_until(at_bound).await;
            Ok(())
        };
        settle_exit(&o, on_bound, at_bound).await;
        assert!(still(&o), "completing at the bound is late");
        let o = owed();
        let on_kill_wait = async {
            sleep(KILL_WAIT).await;
            Ok(())
        };
        settle_exit(&o, on_kill_wait, far).await;
        assert!(still(&o), "completing at the KILL_WAIT bound is late");

        // A wait that would succeed, cancelled before it does: the obligation survives the dropped future.
        let late = || async {
            sleep(Duration::from_millis(500)).await;
            Ok(())
        };
        let o = owed();
        assert!(
            timeout(Duration::from_millis(10), settle_exit(&o, late(), far))
                .await
                .is_err()
        );
        assert!(still(&o), "cancelled before the wait completed");
        settle_exit(&o, late(), far).await;
        assert!(!still(&o), "the same wait, left to finish, is positive");
    }

    /// Q1-R1 controls: a repeated shutdown keeps an earlier disposition. With the child already out of its slot, an
    /// unresolved obligation stays unresolved and a confirmed one stays confirmed.
    #[tokio::test(start_paused = true)]
    async fn repeated_shutdown_never_turns_an_unresolved_exit_into_a_resolved_one() {
        let ds = downstream(Arc::new(FakeJob(Ok(()))), PathBuf::new());
        assert!(ds.exit_settled(), "no child was ever published");
        ds.exit_owed.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            ds.shutdown().await;
            assert!(!ds.exit_settled());
        }
        ds.exit_owed.store(false, Ordering::SeqCst);
        for _ in 0..2 {
            ds.shutdown().await;
            assert!(ds.exit_settled());
        }
    }

    /// Q1-R1 controls: an unreaped startup child keeps the disposition open for either Job-proof value, whatever the
    /// published child's own fact; only an empty slot and a cleared obligation settle it.
    #[test]
    fn exit_disposition_needs_a_cleared_obligation_and_an_empty_startup_slot() {
        for (owed, slot, settled) in [
            (false, None, true),
            (true, None, false),
            (false, Some(true), false),
            (false, Some(false), false),
            (true, Some(true), false),
            (true, Some(false), false),
        ] {
            assert_eq!(exit_settled(owed, slot), settled, "{owed} {slot:?}");
        }
    }

    // ---- the remote variant behind the same guard (m4-learn-readonly L4, L5, L7) ----

    use rmcp::model::{CallToolResult, DiscoverResult, ServerCapabilities, Tool};

    use crate::broker::{Grant, Grants, LEARN_QUERY};
    use crate::remote::testing::{Script, Server, answer, answer_error, scripted};
    use crate::settings::{LEARN_ID, Profile};

    fn learn_downstream(script: Vec<Script>) -> (Downstream, Server) {
        let (connector, server) = scripted(script);
        let mut grants = Grants::default();
        for g in [
            Grant::LearnSearch,
            Grant::LearnFetchByte,
            Grant::LearnFetchInt16,
            Grant::LearnFetchUint16,
        ] {
            grants.insert(g);
        }
        let principal = Principal {
            mode: Mode::H,
            host: Host::Codex,
        };
        let profile = Profile {
            mode: Mode::H,
            host: Host::Codex,
            record: false,
        };
        let registration = Registration::selected_for(LEARN_ID, "t", profile, grants);
        // No Job is needed: the remote variant has no child.
        let ds = Downstream::new(
            registration,
            principal,
            Arc::new(UncontainedJob),
            Launch::Remote(connector),
        );
        (ds, server)
    }

    fn discover_ok() -> Script {
        answer(
            serde_json::to_value(DiscoverResult::new(
                vec![ProtocolVersion::V_2026_07_28],
                ServerCapabilities::default(),
            ))
            .unwrap(),
        )
    }

    fn tools_ok() -> Script {
        let tool = |name: &str| -> Tool {
            serde_json::from_value(
                serde_json::json!({"name": name, "inputSchema": {"type": "object"}}),
            )
            .unwrap()
        };
        answer(
            serde_json::to_value(ListToolsResult::with_all_items(vec![
                tool("microsoft_docs_search"),
                tool("microsoft_docs_fetch"),
            ]))
            .unwrap(),
        )
    }

    fn learn_server() -> Target {
        Target::Server(LEARN_ID.into())
    }

    fn five_seconds() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn methods(server: &Server) -> Vec<String> {
        server
            .log
            .lock()
            .unwrap()
            .iter()
            .map(|r| {
                String::from_utf8_lossy(r)
                    .lines()
                    .find_map(|l| l.strip_prefix("Mcp-Method: "))
                    .unwrap_or("")
                    .to_owned()
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_remote_downstream_negotiates_once_without_a_job_and_lists() {
        let (ds, server) = learn_downstream(vec![discover_ok(), tools_ok(), tools_ok()]);
        for _ in 0..2 {
            let listed = ds
                .begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .unwrap();
            assert_eq!(listed.tools.len(), 2);
        }
        assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2026_07_28));
        assert_eq!(
            methods(&server),
            ["server/discover", "tools/list", "tools/list"]
        );
        assert_eq!(ds.synth_starts(), 1);
        assert!(ds.child.lock().unwrap().is_none(), "no child slot is used");
        assert_eq!(ds.closed(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_remote_call_goes_out_under_the_compiled_tuple_and_returns_the_result() {
        let (ds, server) = learn_downstream(vec![
            discover_ok(),
            answer(serde_json::to_value(CallToolResult::success(vec![])).unwrap()),
        ]);
        let mut params = CallToolRequestParams::new("microsoft_docs_search".to_owned());
        params.arguments = serde_json::json!({"query": LEARN_QUERY})
            .as_object()
            .cloned();
        let scope = ds.begin(five_seconds());
        let target = Target::Tool(LEARN_ID.into(), "microsoft_docs_search".into());
        assert!(scope.call_tool(&target, params).await.is_ok());
        assert_eq!(methods(&server), ["server/discover", "tools/call"]);
        let last = String::from_utf8_lossy(&server.log.lock().unwrap()[1]).into_owned();
        assert!(
            last.contains("Mcp-Name: microsoft_docs_search\r\n"),
            "{last}"
        );
        assert_eq!(scope.sent(), 2, "discover and the call, each charged once");
        // An argument the Broker would refuse never gets near the connector.
        let mut other = CallToolRequestParams::new("microsoft_docs_search".to_owned());
        other.arguments = serde_json::json!({"query": "something else"})
            .as_object()
            .cloned();
        assert_eq!(
            scope.call_tool(&target, other).await.unwrap_err(),
            SendError::Denied
        );
        assert_eq!(server.dials.load(AtomicOrdering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn every_answer_that_is_not_a_modern_discover_result_is_a_protocol_error() {
        let supports = |v: &str| serde_json::json!({"code": -32022, "message": "m", "data": {"supported": [v]}});
        let cases: Vec<(&str, Script)> = vec![
            (
                "another revision",
                answer(
                    serde_json::to_value(DiscoverResult::new(
                        vec![ProtocolVersion::V_2025_11_25],
                        ServerCapabilities::default(),
                    ))
                    .unwrap(),
                ),
            ),
            (
                "-32022 without ours",
                answer_error("400 Bad Request", supports("2025-11-25")),
            ),
            (
                "-32022 with ours (a second discover)",
                answer_error("400 Bad Request", supports("2026-07-28")),
            ),
            (
                "-32020",
                answer_error(
                    "400 Bad Request",
                    serde_json::json!({"code": -32020, "message": "m"}),
                ),
            ),
            (
                "other error, status 200",
                answer_error(
                    "200 OK",
                    serde_json::json!({"code": -32603, "message": "m"}),
                ),
            ),
            (
                "legacy-only server",
                answer_error(
                    "404 Not Found",
                    serde_json::json!({"code": -32601, "message": "m"}),
                ),
            ),
        ];
        for (name, script) in cases {
            let (ds, server) = learn_downstream(vec![script, discover_ok(), tools_ok()]);
            let err = ds
                .begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .unwrap_err();
            assert_eq!(err, SendError::Protocol, "{name}");
            assert_eq!(
                (err.code(), err.call_state()),
                ("ProtocolError", "not_dispatched"),
                "{name}"
            );
            assert_eq!(
                methods(&server),
                ["server/discover"],
                "{name}: exactly one discover, nothing after it"
            );
            assert!(
                ds.closed().is_some(),
                "{name}: the binding is closed for the process"
            );
            assert_eq!(ds.negotiated(), None, "{name}");
            let again = ds
                .begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .unwrap_err();
            assert_eq!(again, SendError::Unavailable, "{name}");
            assert_eq!(server.dials.load(AtomicOrdering::SeqCst), 1, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_connect_failure_is_a_request_failure_after_negotiation_and_a_closed_binding_before()
    {
        let (ds, _) = learn_downstream(vec![Script::Refuse]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(err, SendError::Unavailable);
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "not_dispatched")
        );
        assert!(ds.closed().is_some(), "no negotiated binding is left");

        let (ds, server) = learn_downstream(vec![discover_ok(), Script::Refuse, tools_ok()]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "not_dispatched")
        );
        assert_eq!(
            ds.closed(),
            None,
            "a plain connect failure ends only its request"
        );
        assert!(
            ds.begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .is_ok()
        );
        assert_eq!(server.dials.load(AtomicOrdering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reset_after_send_start_is_an_unknown_outcome_and_the_binding_stays_usable() {
        let (ds, server) = learn_downstream(vec![discover_ok(), Script::Close, tools_ok()]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "outcome_unknown")
        );
        assert_eq!(ds.closed(), None);
        // The guard's own owed cancellation for the unanswered request was consumed, never POSTed.
        assert!(
            ds.begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .is_ok()
        );
        assert_eq!(
            methods(&server),
            ["server/discover", "tools/list", "tools/list"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_violation_after_negotiation_closes_the_binding_for_the_process() {
        let redirect = Script::Reply(
            b"HTTP/1.1 301 Moved Permanently\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n".to_vec(),
        );
        let (ds, server) = learn_downstream(vec![discover_ok(), redirect, tools_ok()]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "outcome_unknown")
        );
        assert_eq!(ds.closed(), Some(SynthClose::Transport));
        let again = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(again, SendError::Unavailable);
        assert_eq!(
            server.dials.load(AtomicOrdering::SeqCst),
            2,
            "the redirect was not followed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_raw_size_cap_is_a_resource_limit_with_the_receipt_kept() {
        let big = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"p":"{}"}}}}"#,
            "a".repeat(LINE_CAP)
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{big}",
            big.len()
        );
        let (ds, _) = learn_downstream(vec![discover_ok(), Script::Reply(reply.into_bytes())]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "ResourceLimitExceeded");
        assert_eq!(err.call_state(), "outcome_unknown", "{err:?}");
        assert_eq!(ds.closed(), Some(SynthClose::Transport));
    }

    #[tokio::test(start_paused = true)]
    async fn a_deadline_aborts_the_connection_through_the_guards_own_cancellation() {
        let (ds, server) =
            learn_downstream(vec![discover_ok(), Script::Hold(Vec::new()), tools_ok()]);
        let err = ds
            .begin(Instant::now() + Duration::from_millis(500))
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(err, SendError::Timeout { dispatched: true });
        assert_eq!(err.call_state(), "outcome_unknown");
        for _ in 0..1000 {
            if server.dropped.load(AtomicOrdering::SeqCst) > 0 {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            server.dropped.load(AtomicOrdering::SeqCst),
            1,
            "the held connection was dropped once"
        );
        assert_eq!(
            ds.closed(),
            None,
            "the consumed cancellation does not latch the binding"
        );
        assert!(
            ds.begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .is_ok()
        );
        assert_eq!(
            methods(&server),
            ["server/discover", "tools/list", "tools/list"],
            "no cancel was POSTed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_production_connector_is_chosen_only_by_the_learn_launch() {
        let reg = |learn: bool| {
            let profile = Profile {
                mode: Mode::H,
                host: Host::Codex,
                record: false,
            };
            let mut grants = Grants::default();
            grants.insert(Grant::LearnSearch);
            grants.insert(Grant::EchoSynthetic);
            if learn {
                Registration::selected_for(LEARN_ID, "t", profile, grants)
            } else {
                Registration::selected("t", profile, grants)
            }
        };
        let principal = Principal {
            mode: Mode::H,
            host: Host::Codex,
        };
        let make = |r: Registration, launch: Launch| {
            Downstream::new(r, principal, Arc::new(FakeJob(Ok(()))), launch)
        };
        // Selected, never started here: nothing connects until a request asks.
        assert!(make(reg(true), Launch::Learn).connector.is_some());
        assert!(
            make(reg(false), Launch::Learn).connector.is_none(),
            "the learn launch never selects the production connector for another server"
        );
        assert!(
            make(reg(true), Launch::Exe(PathBuf::new()))
                .connector
                .is_none(),
            "the ordinary launch never selects the production connector"
        );
        assert!(
            make(reg(false), Launch::Exe(PathBuf::new()))
                .connector
                .is_none()
        );
        assert!(
            make(
                reg(true),
                Launch::Pipes(Box::new(|| Err(io::ErrorKind::Unsupported.into())))
            )
            .connector
            .is_none()
        );
        let (connector, _) = scripted(vec![]);
        assert!(
            make(reg(false), Launch::Remote(connector))
                .connector
                .is_some()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_list_changed_notification_before_the_reply_ends_the_request_as_metadata_changed() {
        let changed =
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        let stream = crate::remote::testing::answer_stream(
            vec![changed],
            serde_json::to_value(ListToolsResult::with_all_items(vec![])).unwrap(),
        );
        let (ds, _) = learn_downstream(vec![discover_ok(), stream]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "MetadataChanged", "{err:?}");
    }
}

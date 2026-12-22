//! R6 downstream: one link per effective server (p4-server-registry S7), each started in the background inside the
//! Job, the rmcp client over the link's guarded pipes, the revision check, the link's latch and restarts, and the
//! authorized send API (R5). A request's budget is one object that its scopes on every link share.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion, RequestMetaObject,
    Tool,
};
use rmcp::service::{
    ClientCacheConfig, ClientInitializeError, ClientLifecycleMode, ClientServiceExt, Peer,
    RunningService, ServiceError,
};
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, SemaphorePermit, watch};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
pub use crate::guard::REQUEST_MESSAGES;
use crate::guard::{
    self, Binding, Continue, Gate, LINE_CAP, Receipt, Reply, RequestBudget, RequestReceive,
    SendCounters, SynthClose, SynthState, Work,
};
use crate::job::JobProvider;
use crate::remote::{self, Connector, Report, StartUp};
use crate::settings::{Transport, Value};
use crate::spawn::{self, Child};

pub const SYNTH_EXE: &str = "codemode-synth-server.exe";

pub const KILL_WAIT: Duration = Duration::from_secs(1);
/// The Host side's two revisions; a stdio link accepts [`STDIO_REVISIONS`] and an HTTP link [`HTTP_REVISIONS`].
pub const REVISIONS: [ProtocolVersion; 2] =
    [ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25];
/// Every revision rmcp 3.13 defines, each accepted for a stdio link (S5): the older ones through the legacy adapter.
/// Any other negotiated revision is a negotiation refusal.
pub const STDIO_REVISIONS: [ProtocolVersion; 5] = [
    ProtocolVersion::V_2026_07_28,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
    ProtocolVersion::V_2024_11_05,
];
/// Every revision an HTTP link accepts (P4b S1): 2026-07-28 (stateless) and, after `initialize`, the three older ones
/// with a session. Any other negotiated revision, 2024-11-05 included, is a negotiation refusal.
pub const HTTP_REVISIONS: [ProtocolVersion; 4] = [
    ProtocolVersion::V_2026_07_28,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
];
/// The bound of one link start, its spawn and negotiation together, charged to no request (S7).
pub const START_BOUND: Duration = Duration::from_secs(30);
/// Starts of one link per process (S7).
pub const MAX_STARTS: u64 = 3;
/// server-scale S2: at most this many links are live at once, stdio and HTTP together.
pub const LIVE_LINKS: usize = 8;
/// server-scale S3: an open link unused this long is stopped.
pub const IDLE_STOP: Duration = Duration::from_secs(30 * 60);
/// server-scale S3: a link last used by an earlier request is an eviction candidate only after this long unused.
pub const EVICT_GRACE: Duration = Duration::from_secs(60);
/// server-scale S3: how long a start waits for a live place before the capacity refusal.
pub const CAPACITY_WAIT: Duration = Duration::from_secs(10);
/// server-scale S5: the listing pages one collection step reads from a server.
pub const STEP_PAGES: u32 = 8;
/// server-scale S5: how long a background collection step holds the admission slot.
pub const STEP_HOLD: Duration = Duration::from_secs(3);
/// server-scale S5: the catalog's total entry bytes (serialized JSON) and tools.
pub const CATALOG_BYTES: usize = 16 * 1024 * 1024;
pub const CATALOG_TOOLS: usize = 8192;
/// server-scale S5: an entry older than this is refreshed; sweeps also run this often.
pub const REFRESH: Duration = Duration::from_secs(10 * 60);
/// server-scale S6: how long the session's first H tools/list collects before it publishes.
pub const FIRST_LIST: Duration = Duration::from_secs(30);

/// synth's stdout and stdin as the guard sees them.
pub type Pipes = (
    Box<dyn AsyncRead + Send + Unpin>,
    Box<dyn AsyncWrite + Send + Unpin>,
);

/// Opens one connection's in-memory pipes for a server ID.
pub type OpenPipes = dyn Fn(&str) -> io::Result<Pipes> + Send + Sync;

/// How each link starts.
pub enum Launch {
    /// Production: each effective server's registered entry (S5).
    Registry(Environment),
    /// In-memory pipes opened for the server ID given, for in-process tests.
    Pipes(Box<OpenPipes>),
    /// Each link's registered HTTP entry with the connector the test gives for its server ID in place of its dial,
    /// behind the same guard, for in-process tests.
    Remote(Box<dyn Fn(&str) -> Connector + Send + Sync>),
}

/// What a registered stdio start takes from the Gateway's own process (S5), read once at `serve` start.
pub struct Environment {
    system_root: Option<OsString>,
    path: Option<OsString>,
    cwd: Option<PathBuf>,
    repository: Option<PathBuf>,
    defaults: Vec<(&'static str, OsString)>,
}

impl Environment {
    /// Reads `SystemRoot`, `PATH`, the working directory and the default variables of the Gateway's environment;
    /// `repository` is the start's repository key (S3), if any.
    pub fn read(repository: Option<String>) -> Self {
        Self {
            system_root: std::env::var_os("SystemRoot"),
            path: std::env::var_os("PATH"),
            cwd: std::env::current_dir().ok(),
            repository: repository.map(PathBuf::from),
            defaults: spawn::default_env(|name| std::env::var_os(name)),
        }
    }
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
    /// server-scale S3: no live place came free within [`CAPACITY_WAIT`]; nothing started or sent.
    Busy,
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
            Self::Busy => "Busy",
        }
    }

    pub fn call_state(&self) -> &'static str {
        match self {
            Self::Denied
            | Self::Unavailable
            | Self::Protocol
            | Self::Busy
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

/// Where a link stands (S7).
#[derive(Clone)]
enum Phase {
    /// Not started yet.
    Idle,
    Starting,
    /// Connected: the peer and the connection generation it belongs to, until that connection's latch closes.
    Ready(Peer<RoleClient>, u64),
    /// A start that did not connect: `restart` whether a later request may start the link again, `error` what a
    /// request that waited for that start ends in.
    Failed {
        restart: bool,
        error: SendError,
    },
}

/// One effective server's part of the downstream (S7): its connection's guard state, its child or peer, its latch,
/// its starts.
struct Link {
    id: String,
    /// The server's startup slot: its position in ID order.
    kind: spawn::Kind,
    remote: bool,
    /// Every connection's guard state, the current one last: a restart adds a fresh one.
    states: Mutex<Vec<Arc<SynthState>>>,
    /// The late replies of connections whose state was reclaimed (see [`reclaim`]).
    late_done: AtomicU64,
    phase: watch::Sender<Phase>,
    /// The current connection's client: replacing it ends the earlier connection.
    client: Mutex<Option<RunningService<RoleClient, ClientConfig>>>,
    starts: AtomicU64,
    /// What an HTTP link's peer reports besides the guard's latch (P4b S3, S5).
    signals: Arc<LinkSignals>,
    child: Mutex<Option<Child>>,
    /// The published child's exit is still unconfirmed: raised together with the child's publication and cleared
    /// only by that child's positive exit observation ([`settle_exit`]). The child leaving its slot, a closed
    /// connection or a termination request never clears it.
    exit_owed: AtomicBool,
    /// An earlier child of this link was released with its exit unconfirmed: never cleared.
    unsettled: AtomicBool,
    /// long-parallel-runs S3: the one place in flight of a `"parallel": false` link, taken in arrival order.
    turn: Option<Semaphore>,
    /// server-scale S1: never stopped for idleness, eviction or collection cleanup.
    keep_alive: bool,
    /// server-scale S4: a tools/call send started on the current connection.
    called: AtomicBool,
    /// server-scale S4: the connection was replaced after a call; the next delivered tools/call result says so.
    restarted: AtomicBool,
    /// server-scale S3: since when the open link has been unused (set when it opens and at each use); None while it
    /// is not open.
    idle_since: Mutex<Option<Instant>>,
    /// server-scale S5: the last use by a request, kept across stops: the catalog drops the least recently used first.
    used: Mutex<Option<Instant>>,
    /// Starts counted as `starts` is, but never reset by a normal stop (for observers).
    launches: AtomicU64,
    /// server-scale S5: the server's `tools/list_changed` notifications on any of its connections.
    list_changes: Arc<AtomicU64>,
    /// server-scale S5: connections opened so far; a catalog entry listed on an earlier one is due for refresh.
    connections: AtomicU64,
    /// server-scale S5: a collection cleanup found the link still starting: it is stopped when it opens.
    stop_when_open: AtomicBool,
    /// server-scale S5: a collection step is working on the link (starting it, waiting, listing): a tools change now
    /// is the step's to see.
    collecting: AtomicBool,
    /// server-scale S5: the list-change count the link's latest collection step saw when its listing began.
    covered: AtomicU64,
    /// h-first-list S3: a collection start (a background step or the first list) opened the link and no request start
    /// replaced it since: whichever step lists it cleans it up.
    collection_started: AtomicBool,
    /// Test only: the link's child exit counts as not yet observed (the scripted pipes have no child).
    #[cfg(test)]
    exit_unobserved: AtomicBool,
}

/// What the peer of an HTTP link reports to the link: the start-completion signal of the initialized notification (P4b
/// S3) and a session loss with its restart accounting (P4b S5).
struct LinkSignals {
    start: watch::Sender<StartUp>,
    /// The connection closed because a request that carried a session ID got HTTP 404: the one restart that follows
    /// is not held to [`MAX_STARTS`] and, when it connects, is not counted.
    lost: AtomicBool,
    /// A start that follows a session loss is running: a failure counts it, a success does not.
    restarting: AtomicBool,
}

/// The peer's view of its connection: the guard's own state plus the link's signals.
struct LinkReport {
    state: Arc<SynthState>,
    signals: Arc<LinkSignals>,
}

impl Report for LinkReport {
    fn started(&self, key: &str) -> bool {
        self.state.started(key)
    }
    fn failed(&self, key: &str) {
        self.state.failed(key);
    }
    fn limit(&self, key: &str) {
        self.state.limit(key);
    }
    fn close(&self, why: SynthClose) {
        self.state.close(why);
    }
    fn watch(&self) -> watch::Receiver<Option<SynthClose>> {
        self.state.watch()
    }
    fn lost<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.state.lost(key)
    }
    fn resume(&self, key: &str) -> Continue {
        self.state.resume(key)
    }
    fn session_lost(&self) {
        SynthState::close(&self.state, SynthClose::Exited);
        // Only a close this loss made is a session loss: a shutdown or a violation that came first stays what it was.
        if self.state.closed() == Some(SynthClose::Exited) {
            self.signals.lost.store(true, Ordering::SeqCst);
        }
    }
    fn started_up(&self, outcome: StartUp) {
        self.signals.start.send_replace(outcome);
    }
}

impl Link {
    /// The current connection's guard state.
    fn state(&self) -> Arc<SynthState> {
        self.states
            .lock()
            .unwrap()
            .last()
            .expect("a link has a state")
            .clone()
    }
}

/// What a link's background start needs from the downstream, shared with the start's task.
struct Common {
    registration: Registration,
    principal: Principal,
    job: Arc<dyn JobProvider + Send + Sync>,
    job_in_place: bool,
    launch: Launch,
    /// The order gate and Host attachment every link shares.
    gate: Arc<Gate>,
    /// Downstream messages per method, counted by every link's send boundary.
    sent: Arc<SendCounters>,
    /// Set by the shutdown stage: no link starts again.
    shut: AtomicBool,
    /// The revision negotiated by the first link that connected: the record's `synth_revision` (S7).
    revision: OnceLock<ProtocolVersion>,
    /// server-scale S2: held while a start checks and takes a live place, so two starts never take the last one.
    places: Mutex<()>,
    /// server-scale S2: bumped whenever a live place may have come free.
    freed: Arc<watch::Sender<u64>>,
    /// server-scale S5: a sweep is wanted (an entry was invalidated, among others); a request during a sweep is kept
    /// as the permit and runs after it.
    sweep_wanted: Arc<tokio::sync::Notify>,
    /// server-scale S5: an entry may be invalid now (a `tools/list_changed`, a link closed for the process): the
    /// catalog drops it at once, apart from any sweep in progress, and then wants a sweep.
    invalidated: Arc<tokio::sync::Notify>,
}

impl Common {
    fn place_freed(&self) {
        self.freed.send_modify(|n| *n = n.wrapping_add(1));
    }
}

impl Common {
    fn allowed(&self, target: &Target) -> bool {
        decide(&self.registration, &self.principal, target) == Decision::Allow
    }
}

/// The downstream of the process: one link per effective server and the per-session parts (the Job step, the core
/// writer and reader fates, the Host attachment, the shutdown stage).
pub struct Downstream {
    common: Arc<Common>,
    links: Vec<Arc<Link>>,
    /// server-scale S5: the tool catalog, one entry per server that has one.
    catalog: Mutex<BTreeMap<String, Listing>>,
    /// server-scale S6: the session's first H tools/list has collected.
    first_listed: AtomicBool,
    /// server-scale S6: bumped when the published set can change (an entry becomes, changes or stops being ready).
    revision: watch::Sender<u64>,
    /// server-scale S6: the list-change watcher was handed out (once per session).
    watched: AtomicBool,
    /// server-scale S5: completed sweeps, and whether one runs now (for observers such as tests).
    sweeps: watch::Sender<(u64, bool)>,
    /// The most recent core writer's fate (m3 R6): while it is not positively settled, no further core starts.
    /// One slot, replaced only by a start that was admitted, so a stuck writer never accumulates history.
    core_writer: Mutex<Option<Arc<WriterFate>>>,
    /// The most recent core stdout reader's slot: like the writer's, replaced only by an admitted start, and only once
    /// the earlier one was positively resolved.
    core_reader: Mutex<Option<Arc<ReaderFate>>>,
    /// A unit-test stand-in for a link's child in the shutdown stage ([`StandIn`]).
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

/// Drives every future to its end together.
async fn join_all<F: Future<Output = ()>>(futures: impl IntoIterator<Item = F>) {
    let mut pending: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    std::future::poll_fn(|cx| {
        pending.retain_mut(|f| f.as_mut().poll(cx).is_pending());
        if pending.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

impl Downstream {
    /// Runs the Job step (R6) through `job` before any child exists; without a Job no child is ever started, and a
    /// started child the Job does not hold is killed and never used. One link per effective server, none started yet.
    pub fn new(
        registration: Registration,
        principal: Principal,
        job: Arc<dyn JobProvider + Send + Sync>,
        launch: Launch,
    ) -> Self {
        let job_in_place = job.contain_self().is_ok();
        let gate = Arc::new(Gate::default());
        let sent = Arc::new(SendCounters::default());
        let sweep_wanted = Arc::new(tokio::sync::Notify::new());
        let invalidated = Arc::new(tokio::sync::Notify::new());
        let links = registration
            .registry()
            .servers()
            .iter()
            .enumerate()
            .map(|(position, server)| {
                let remote = match &launch {
                    Launch::Remote(_) => true,
                    Launch::Pipes(_) => false,
                    Launch::Registry(_) => matches!(server.transport, Transport::Http { .. }),
                };
                let state = SynthState::for_link(remote, principal, gate.clone(), sent.clone());
                let list_changes = Arc::new(AtomicU64::new(0));
                state.wake_catalog(list_changes.clone(), invalidated.clone());
                #[cfg(test)]
                crate::guard::test_tap::publish(&state);
                Arc::new(Link {
                    id: server.id.clone(),
                    kind: spawn::Kind::Server(
                        spawn::Slot::new(position).expect("at most 64 effective servers"),
                    ),
                    remote,
                    states: Mutex::new(vec![state]),
                    late_done: AtomicU64::new(0),
                    phase: watch::channel(Phase::Idle).0,
                    client: Mutex::new(None),
                    starts: AtomicU64::new(0),
                    signals: Arc::new(LinkSignals {
                        start: watch::channel(StartUp::Pending).0,
                        lost: AtomicBool::new(false),
                        restarting: AtomicBool::new(false),
                    }),
                    child: Mutex::new(None),
                    exit_owed: AtomicBool::new(false),
                    unsettled: AtomicBool::new(false),
                    turn: (!server.parallel).then(|| Semaphore::new(1)),
                    keep_alive: server.keep_alive,
                    called: AtomicBool::new(false),
                    restarted: AtomicBool::new(false),
                    idle_since: Mutex::new(None),
                    used: Mutex::new(None),
                    launches: AtomicU64::new(0),
                    list_changes,
                    connections: AtomicU64::new(0),
                    stop_when_open: AtomicBool::new(false),
                    collecting: AtomicBool::new(false),
                    covered: AtomicU64::new(0),
                    collection_started: AtomicBool::new(false),
                    #[cfg(test)]
                    exit_unobserved: AtomicBool::new(false),
                })
            })
            .collect();
        Self {
            common: Arc::new(Common {
                registration,
                principal,
                job,
                job_in_place,
                launch,
                gate,
                sent,
                shut: AtomicBool::new(false),
                revision: OnceLock::new(),
                places: Mutex::new(()),
                freed: Arc::new(watch::channel(0).0),
                sweep_wanted,
                invalidated,
            }),
            links,
            catalog: Mutex::new(BTreeMap::new()),
            first_listed: AtomicBool::new(false),
            revision: watch::Sender::new(0),
            watched: AtomicBool::new(false),
            sweeps: watch::Sender::new((0, false)),
            core_writer: Mutex::new(None),
            core_reader: Mutex::new(None),
            #[cfg(test)]
            stand_in: Mutex::new(None),
        }
    }

    /// Test only: makes server `id`'s child exit count as unobserved (`held`) or seen, which frees its place.
    #[cfg(test)]
    pub(crate) fn hold_exit(&self, id: &str, held: bool) {
        if let Some(link) = self.link(id) {
            link.exit_unobserved.store(held, Ordering::SeqCst);
        }
        self.common.place_freed();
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
    /// proves the caller holds the downstream's gate; the wake ([`Self::wake_guard`]) follows its release.
    pub(crate) fn retire_owner(
        &self,
        owner: &RequestBudget,
        held: &guard::Ordered<'_>,
    ) -> Option<&'static str> {
        owner.abandon_ordered(held)
    }

    /// Wakes every link's blocked downstream writer to look at its owner's authority again. Takes no gate.
    pub(crate) fn wake_guard(&self) {
        for link in &self.links {
            link.state().revoke();
        }
    }

    /// Binds the shared gate, and every link's writer wake, to the Host guard.
    pub(crate) fn attach(&self, host: &guard::HostHandle) -> bool {
        self.common.gate.attach(host) && self.links.iter().all(|link| link.state().listen())
    }

    /// The Job step's result.
    pub fn job_in_place(&self) -> bool {
        self.common.job_in_place
    }

    /// Whether the Job of the Job step holds this child (the core's start check, m2-run-code R2).
    pub fn job_holds(&self, process: std::os::windows::io::RawHandle) -> bool {
        self.common.job.holds(process)
    }

    /// Every connection's guard state of every link.
    fn states(&self) -> Vec<Arc<SynthState>> {
        self.links
            .iter()
            .flat_map(|link| link.states.lock().unwrap().clone())
            .collect()
    }

    /// How many connections' guard states the links keep: the current ones, and a closed one only while something still
    /// refers to it ([`reclaim`]).
    pub fn connection_states(&self) -> usize {
        self.states().len()
    }

    /// Downstream messages per method over every connection of every link.
    pub fn counters(&self) -> &SendCounters {
        &self.common.sent
    }

    /// Link starts so far, over every link.
    pub fn synth_starts(&self) -> u64 {
        self.links
            .iter()
            .map(|link| link.launches.load(Ordering::SeqCst))
            .sum()
    }

    pub fn late(&self) -> u64 {
        // Each link's carried total and its retained states are read under the one mutex [`reclaim`] moves them under,
        // so every late reply is counted exactly once, before, during and after a reclaim.
        self.links
            .iter()
            .map(|link| {
                let states = link.states.lock().unwrap();
                link.late_done.load(Ordering::Relaxed)
                    + states
                        .iter()
                        .map(|state| state.late.load(Ordering::Relaxed))
                        .sum::<u64>()
            })
            .sum()
    }

    /// The first link's current connection latch.
    pub fn closed(&self) -> Option<SynthClose> {
        self.links.first().and_then(|link| link.state().closed())
    }

    /// The revision negotiated by the first link that connected.
    pub fn negotiated(&self) -> Option<ProtocolVersion> {
        self.common.revision.get().cloned()
    }

    /// Whether the link of server `id` is starting now: a listing that does not wait leaves it out (S7).
    pub fn starting(&self, id: &str) -> bool {
        self.link(id)
            .is_some_and(|link| matches!(*link.phase.borrow(), Phase::Starting))
    }

    /// Waits until no link is starting, each for at most [`START_BOUND`]: an H tools/list waits for every link still
    /// starting, together, inside its own deadline (S7, P4b S6).
    pub async fn started(&self) {
        join_all(self.links.iter().map(|link| {
            let mut phase = link.phase.subscribe();
            async move {
                let starting = phase.wait_for(|p| !matches!(p, Phase::Starting));
                let _ = timeout_at(Instant::now() + START_BOUND, starting).await;
            }
        }))
        .await;
    }

    /// Test only: the first link's current guard state, for observation and the test-only holds.
    #[cfg(test)]
    pub(crate) fn guard(&self) -> Arc<SynthState> {
        self.links.first().expect("a link").state()
    }

    fn link(&self, id: &str) -> Option<&Arc<Link>> {
        self.links.iter().find(|link| link.id == id)
    }

    /// Starts a request's downstream accounting: its deadline, its message budget and its receive bytes, shared by
    /// its scopes on every link.
    pub fn begin(&self, deadline: Instant) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            budget: self.common.gate.begin(deadline, None),
            collect: AtomicBool::new(false),
            joined: Mutex::new(Vec::new()),
            listed: Mutex::new(Vec::new()),
            restarts: Mutex::new(Vec::new()),
        }
    }

    /// server-scale S5: the scope of one background collection step, bound to no Host admission.
    fn begin_collect(&self, deadline: Instant) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            // Owned by no Host admission: the step holds the admission slot itself (Gate::try_hold).
            budget: {
                let budget = self.common.gate.collection(deadline);
                budget.cap_sends(STEP_PAGES);
                budget
            },
            collect: AtomicBool::new(true),
            joined: Mutex::new(Vec::new()),
            listed: Mutex::new(Vec::new()),
            restarts: Mutex::new(Vec::new()),
        }
    }

    /// As [`Self::begin`] for the handler admitted under `ticket`: the budget binds to that admission alone.
    pub fn begin_for(&self, deadline: Instant, ticket: u64) -> RequestScope<'_> {
        RequestScope {
            downstream: self,
            budget: self.common.gate.begin(deadline, Some(ticket)),
            collect: AtomicBool::new(false),
            joined: Mutex::new(Vec::new()),
            listed: Mutex::new(Vec::new()),
            restarts: Mutex::new(Vec::new()),
        }
    }

    /// server-scale S6: what the catalog says of server `id` now. A `tools/list_changed` seen on the listing's
    /// connection drops the entry; a replaced connection or an old listing still answers and asks for a sweep; a link
    /// closed for the process is `ServerUnavailable`.
    pub fn view(&self, id: &str) -> View {
        self.look(id).0
    }

    /// [`Self::view`], with a ready entry's connection and its list-change count then: they bind a result built from
    /// the entry, which a later `tools/list_changed` on that connection replaces before its first byte.
    fn look(&self, id: &str) -> (View, Option<guard::BindingEntry>) {
        let Some(link) = self.link(id) else {
            return (View::Pending, None);
        };
        let mut catalog = self.catalog.lock().unwrap();
        if self.drop_invalid(&mut catalog, link) {
            self.common.sweep_wanted.notify_one();
        }
        match catalog.get(id) {
            None | Some(Listing::Pending) => (View::Pending, None),
            Some(Listing::Failed(code)) => (View::Failed(code), None),
            Some(Listing::Ready(ready)) => {
                if due(link, ready) {
                    self.common.sweep_wanted.notify_one();
                }
                (
                    View::Ready(ready.tools.clone(), ready.left_out),
                    Some(guard::BindingEntry::Listed(
                        link.list_changes.clone(),
                        ready.seen.0,
                    )),
                )
            }
        }
    }

    /// Drops `link`'s entry when it is invalid now: to `pending` after a `tools/list_changed` its listing did not see,
    /// to `failed` with `ServerUnavailable` when the link is closed for the process (after shutdown every link is, a
    /// stopped one included). True when a ready entry dropped to `pending`. It never asks for a sweep itself.
    fn drop_invalid(&self, catalog: &mut BTreeMap<String, Listing>, link: &Link) -> bool {
        if self.common.shut.load(Ordering::SeqCst) || closed_for_good(link) {
            if !matches!(
                catalog.get(&link.id),
                Some(Listing::Failed("ServerUnavailable"))
            ) {
                self.set(catalog, &link.id, Listing::Failed("ServerUnavailable"));
            }
            return false;
        }
        let stale = matches!(catalog.get(&link.id), Some(Listing::Ready(ready))
            if link.list_changes.load(Ordering::SeqCst) != ready.seen.0);
        if stale {
            self.set(catalog, &link.id, Listing::Pending);
        }
        stale
    }

    /// server-scale S5: drops every invalid entry now (see [`Self::drop_invalid`]).
    fn invalidate(&self) -> bool {
        let mut catalog = self.catalog.lock().unwrap();
        let mut dropped = false;
        for link in &self.links {
            dropped |= self.drop_invalid(&mut catalog, link);
        }
        dropped
    }

    /// server-scale S5: runs collection sweeps in the background for as long as the downstream lives: one at `serve`
    /// start, one when wanted, one when a live place frees while a server waits for one, and one every [`REFRESH`].
    pub fn spawn_collector(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let wanted = self.common.sweep_wanted.clone();
        let mut freed = self.common.freed.subscribe();
        wanted.notify_one();
        // Invalidation does not wait for a sweep in progress: the entry drops, and the Host learns of it, at once.
        let invalidated = self.common.invalidated.clone();
        let watcher = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let notified = tokio::select! {
                    () = invalidated.notified() => true,
                    () = tokio::time::sleep(REFRESH) => false,
                };
                let Some(ds) = watcher.upgrade() else { break };
                let dropped = ds.invalidate();
                // A change no collection step has seen, to an entry that was not ready too, is collected; one a step
                // in progress will see, or already saw, asks for nothing more.
                let uncovered = ds.eligible().iter().any(|link| uncovered(link));
                if notified && (dropped || uncovered) {
                    ds.common.sweep_wanted.notify_one();
                }
            }
        });
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = wanted.notified() => {}
                    changed = freed.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let Some(ds) = weak.upgrade() else { break };
                        if !ds.deferred() {
                            continue;
                        }
                    }
                    () = tokio::time::sleep(REFRESH) => {}
                }
                let Some(ds) = weak.upgrade() else { break };
                if ds.common.shut.load(Ordering::SeqCst) {
                    break;
                }
                ds.sweep().await;
            }
        });
    }

    /// Whether some server waits for a live place to be collected.
    fn deferred(&self) -> bool {
        self.catalog
            .lock()
            .unwrap()
            .values()
            .any(|listing| matches!(listing, Listing::Failed("Busy")))
    }

    /// The links a sweep or the first H list collects: allowed servers in ID order.
    fn eligible(&self) -> Vec<Arc<Link>> {
        self.links
            .iter()
            .filter(|link| self.common.allowed(&Target::Server(link.id.clone())))
            .cloned()
            .collect()
    }

    /// Whether `link`'s entry needs a step: no ready entry, or a ready one that is due; a link closed for the process
    /// never does.
    fn wants_step(&self, link: &Link) -> bool {
        if closed_for_good(link) {
            return false;
        }
        match self.catalog.lock().unwrap().get(&link.id) {
            Some(Listing::Ready(ready)) => {
                due(link, ready) || link.list_changes.load(Ordering::SeqCst) != ready.seen.0
            }
            _ => true,
        }
    }

    /// server-scale S5: one sweep: each eligible server that wants a step gets at most one, in ID order; an entry
    /// dropped for capacity during the sweep waits for the next one.
    pub async fn sweep(&self) {
        self.sweeps.send_modify(|s| s.1 = true);
        self.sweep_links().await;
        self.sweeps.send_modify(|s| *s = (s.0 + 1, false));
    }

    /// Waits until at least one sweep has completed and none runs.
    pub async fn swept(&self) {
        let _ = self
            .sweeps
            .subscribe()
            .wait_for(|&(done, running)| done > 0 && !running)
            .await;
    }

    async fn sweep_links(&self) {
        // Entries invalidated since the last look drop first; this asks for no further sweep.
        self.invalidate();
        let mut dropped = HashSet::new();
        let mut victim = None;
        for link in self.eligible() {
            if self.common.shut.load(Ordering::SeqCst) {
                return;
            }
            if dropped.contains(&link.id) || !self.wants_step(&link) {
                continue;
            }
            // The sweep's own Busy and failure handling decides what it lists again.
            let _collecting = Collecting::on(&link, None);
            let Ok(started) = self.open_for_step(&link, &mut victim, true) else {
                continue;
            };
            // The link's own start bound decides; the margin only guards against a start that never reports.
            if !self
                .await_open(&link, Instant::now() + START_BOUND + Duration::from_secs(1))
                .await
            {
                continue;
            }
            // The step holds the admission slot only while no Host work request is active or waiting.
            let hold = loop {
                match self.common.gate.try_hold() {
                    Ok(hold) => break Some(hold),
                    Err(ended) if ended || self.common.shut.load(Ordering::SeqCst) => break None,
                    Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            };
            let Some(hold) = hold else { return };
            // h-first-list S3: the first list listed it meanwhile and cleaned up the link it found.
            if !self.wants_step(&link) {
                continue;
            }
            let scope = self.begin_collect(Instant::now() + STEP_HOLD);
            let seen = seen(&link);
            let listed = list_all(&scope, &link.id).await;
            drop(scope);
            drop(hold);
            self.store(&link, listed, seen, &mut dropped);
            self.clean_up(&link, started);
        }
    }

    /// server-scale S6: the session's first H tools/list collects itself, once, inside its own admission: steps for
    /// the servers without a ready entry, each charged to `scope`'s budget (the step limits only narrow it), starting
    /// as many links ahead as live places allow, until every eligible server had one attempt, fewer than
    /// [`STEP_PAGES`] sends remain, or `until` passes. The rest is left to the sweeps.
    pub async fn collect_first(&self, scope: &RequestScope<'_>, until: Instant) {
        if self.first_listed.swap(true, Ordering::SeqCst) {
            return;
        }
        let pending: Vec<Arc<Link>> = self
            .eligible()
            .into_iter()
            .filter(|link| self.wants_step(link))
            .collect();
        // The links its steps started are cleaned up however the list ends, a Host cancel included.
        let mut started = Started {
            ds: self,
            ids: HashSet::new(),
        };
        // Each server gets one start attempt in this list: a start that failed is not repeated.
        let mut tried = HashSet::new();
        let mut victim = None;
        let mut dropped = HashSet::new();
        let mut reached = 0;
        scope.collect.store(true, Ordering::SeqCst);
        for (i, link) in pending.iter().enumerate() {
            if Instant::now() >= until || !scope.owner().owner_live() || scope.owner().tripped() {
                break;
            }
            reached = i + 1;
            let _collecting = Collecting::on(link, Some(&self.common.sweep_wanted));
            // h-first-list S2: the step's own start waits for a place like a request start; one ahead only defers.
            if tried.insert(link.id.clone()) {
                match self.start_for_step(scope, link, &mut victim, until).await {
                    Ok(true) => {
                        started.ids.insert(link.id.clone());
                    }
                    Ok(false) => {}
                    Err(()) => continue,
                }
            }
            for ahead in &pending[i + 1..] {
                if !scope.owner().owner_live() || Instant::now() >= until {
                    break;
                }
                if tried.contains(&ahead.id) {
                    continue;
                }
                match self.open_for_step(ahead, &mut victim, false) {
                    Ok(true) => {
                        ahead.collecting.store(true, Ordering::SeqCst);
                        started.ids.insert(ahead.id.clone());
                    }
                    Ok(false) | Err(Begin::Refused) => {}
                    Err(_) => break,
                }
                tried.insert(ahead.id.clone());
            }
            if !self.await_open(link, until).await {
                continue;
            }
            // h-first-list S1: the step counts its own sends and bytes under the list's authority, and its link
            // leaves the list's scope when the step ends. The collection ends at `until` even inside a step.
            let seen = seen(link);
            let step = self.begin_step(scope, until);
            let listed = timeout_at(until, list_all(&step, &link.id))
                .await
                .unwrap_or(Err("Timeout"));
            drop(step);
            if !scope.owner().owner_live() {
                break;
            }
            self.store(link, listed, seen, &mut dropped);
            // h-first-list S3: a link a background step opened is this step's to clean up too.
            let mine =
                started.ids.remove(&link.id) || link.collection_started.load(Ordering::SeqCst);
            self.clean_up(link, mine);
        }
        drop(started);
        scope.collect.store(false, Ordering::SeqCst);
        // What the first list did not reach is the sweeps' work; a server it tried waits for a later sweep (S5).
        if reached < pending.len() {
            self.common.sweep_wanted.notify_one();
        }
    }

    /// h-first-list S2: starts `link` for a step of the first list, waiting for a live place as a request start does
    /// (one idle link past its grace may be stopped; at most [`CAPACITY_WAIT`], never past `until`): whether this
    /// step started it, or `Err` with the entry marked.
    async fn start_for_step(
        &self,
        scope: &RequestScope<'_>,
        link: &Arc<Link>,
        victim: &mut Option<Arc<Link>>,
        until: Instant,
    ) -> Result<bool, ()> {
        let mut freed = self.common.freed.subscribe();
        let mut moved = scope.owner().watch_moved();
        let give_up = until.min(Instant::now() + CAPACITY_WAIT);
        loop {
            freed.borrow_and_update();
            moved.borrow_and_update();
            // Every attempt, a retry after a wait included, starts only while the list still owns its authority and
            // inside its bounds.
            if !scope.owner().owner_live() || scope.owner().tripped() {
                return Err(());
            }
            if Instant::now() >= give_up {
                self.mark_busy(link);
                return Err(());
            }
            match self.open_for_step(link, victim, false) {
                Ok(started) => return Ok(started),
                Err(Begin::Full) => {}
                Err(_) => return Err(()),
            }
            // A link whose grace ends during the wait is a candidate then.
            let eligible = victim
                .as_ref()
                .is_none_or(|v| !holds_place(v))
                .then(|| self.next_eligible())
                .flatten();
            tokio::select! {
                () = sleep_until(eligible.unwrap_or(give_up)), if eligible.is_some() => {}
                _ = freed.changed() => {}
                _ = moved.changed() => {}
                // An exit no watcher reported frees a place too.
                () = tokio::time::sleep(EXIT_LOOK) => {}
                () = sleep_until(give_up) => {}
            }
        }
    }

    /// A server that got no live place: `failed` with `Busy`, a `ready` entry staying `ready`.
    fn mark_busy(&self, link: &Link) {
        let mut catalog = self.catalog.lock().unwrap();
        if !matches!(catalog.get(&link.id), Some(Listing::Ready(_))) {
            self.set(&mut catalog, &link.id, Listing::Failed("Busy"));
        }
    }

    /// h-first-list S1: the scope of one step of the first list: its own budget of [`STEP_PAGES`] sends and the
    /// receive cap, the list's authority and deadline.
    fn begin_step(&self, list: &RequestScope<'_>, until: Instant) -> RequestScope<'_> {
        let budget = RequestBudget::step(&list.budget, until);
        budget.cap_sends(STEP_PAGES);
        RequestScope {
            downstream: self,
            budget,
            collect: AtomicBool::new(true),
            joined: Mutex::new(Vec::new()),
            listed: Mutex::new(Vec::new()),
            restarts: Mutex::new(Vec::new()),
        }
    }

    /// Gets `link` open for a collection step: `Ok(true)` when this call started it, `Ok(false)` when it is open or
    /// starting already, `Err` when it cannot start now (with `mark_busy` its entry records `Busy` for want of a live place).
    /// Without a free place it stops one idle candidate past its grace (S3), one at a time: `victim` is the last one
    /// stopped, and no other is stopped while it still holds its place. It never waits for the place (S5).
    fn open_for_step(
        &self,
        link: &Arc<Link>,
        victim: &mut Option<Arc<Link>>,
        mark_busy: bool,
    ) -> Result<bool, Begin> {
        let phase = link.phase.borrow().clone();
        match phase {
            Phase::Ready(..) if link.state().closed().is_none() => return Ok(false),
            Phase::Starting => return Ok(false),
            _ => {}
        }
        let mut begin = self.try_start_live(link);
        if begin == Begin::Full && victim.as_ref().is_none_or(|v| !holds_place(v)) {
            *victim = self.evict(None);
            if victim.is_some() {
                begin = self.try_start_live(link);
            }
        }
        match begin {
            Begin::Started => {
                link.collection_started.store(true, Ordering::SeqCst);
                Ok(true)
            }
            Begin::Full => {
                if mark_busy {
                    self.mark_busy(link);
                }
                Err(Begin::Full)
            }
            Begin::Refused => {
                let code = match phase {
                    Phase::Failed { error, .. } => error.code(),
                    _ => "ServerUnavailable",
                };
                self.set(
                    &mut self.catalog.lock().unwrap(),
                    &link.id,
                    Listing::Failed(code),
                );
                Err(Begin::Refused)
            }
        }
    }

    /// Waits until `link` is open (true) or its start failed or `until` passed (false; a failed start's code goes to
    /// its entry).
    async fn await_open(&self, link: &Arc<Link>, until: Instant) -> bool {
        let mut phase = link.phase.subscribe();
        loop {
            let current = phase.borrow_and_update().clone();
            match current {
                Phase::Ready(..) if link.state().closed().is_none() => return true,
                Phase::Starting => {}
                Phase::Failed { error, .. } => {
                    self.set(
                        &mut self.catalog.lock().unwrap(),
                        &link.id,
                        Listing::Failed(error.code()),
                    );
                    return false;
                }
                _ => return false,
            }
            tokio::select! {
                changed = phase.changed() => if changed.is_err() { return false },
                () = sleep_until(until) => return false,
            }
        }
    }

    /// Stores one step's outcome for `link` within the catalog's totals: to make room, the ready entries of the least
    /// recently used servers drop to pending (and wait for the next sweep); an entry alone over a total fails.
    fn store(
        &self,
        link: &Link,
        listed: Result<Vec<Tool>, &'static str>,
        seen: Seen,
        dropped: &mut HashSet<String>,
    ) {
        let mut catalog = self.catalog.lock().unwrap();
        // A tools change after the listing began makes its outcome outdated, a failure too: the entry waits for a
        // later sweep.
        let listed = if link.list_changes.load(Ordering::SeqCst) == seen.0 {
            listed
        } else {
            Err("MetadataChanged")
        };
        let tools = match listed {
            Ok(tools) => tools,
            // A tools change during the listing leaves the server to list again, as an invalidated entry.
            Err("MetadataChanged") => {
                self.set(&mut catalog, &link.id, Listing::Pending);
                self.common.sweep_wanted.notify_one();
                return;
            }
            Err(code) => {
                if !matches!(catalog.get(&link.id), Some(Listing::Ready(_))) || code != "Busy" {
                    self.set(&mut catalog, &link.id, Listing::Failed(code));
                }
                return;
            }
        };
        // Only the allowed tools after projection enter (S5, gateway §12.7), before any total is charged: the decided
        // fields with sanitized text, no annotations, icons or `_meta`; a repeated name or an unprojectable schema is
        // left out and counted for each discovery that reads the entry.
        let http = self
            .common
            .registration
            .registry()
            .get(&link.id)
            .is_some_and(|s| matches!(s.transport, Transport::Http { .. }));
        let mut names = HashSet::new();
        let mut left_out = 0;
        let tools: Vec<Tool> = tools
            .into_iter()
            .filter(|t| {
                self.common
                    .allowed(&Target::Tool(link.id.clone(), t.name.to_string()))
            })
            .filter_map(|t| {
                if !names.insert(t.name.to_string()) || !crate::tools::projectable(&t, http) {
                    left_out += 1;
                    return None;
                }
                let description = t.description.map(|d| crate::tools::sanitize(&d).into());
                let mut kept = Tool::new_with_raw(t.name, description, t.input_schema);
                kept.title = t.title.map(|s| crate::tools::sanitize(&s));
                kept.output_schema = t.output_schema;
                Some(kept)
            })
            .collect();
        let bytes = serde_json::to_vec(&tools).map_or(usize::MAX, |b| b.len());
        if bytes > CATALOG_BYTES || tools.len() > CATALOG_TOOLS {
            self.set(
                &mut catalog,
                &link.id,
                Listing::Failed("ResourceLimitExceeded"),
            );
            return;
        }
        // The server's own earlier entry is replaced, so it does not count against the totals.
        loop {
            let (total, count) = catalog.iter().filter(|(id, _)| **id != link.id).fold(
                (0, 0),
                |(b, n), (_, listing)| match listing {
                    Listing::Ready(r) => (b + r.bytes, n + r.tools.len()),
                    _ => (b, n),
                },
            );
            if total + bytes <= CATALOG_BYTES && count + tools.len() <= CATALOG_TOOLS {
                break;
            }
            let victim = catalog
                .iter()
                .filter(|(id, _)| **id != link.id)
                .filter_map(|(id, listing)| match listing {
                    Listing::Ready(r) => {
                        let used = self.link(id).and_then(|l| *l.used.lock().unwrap());
                        Some(((used, r.listed), id.clone()))
                    }
                    _ => None,
                })
                .min()
                .map(|(_, id)| id);
            let Some(victim) = victim else { break };
            self.set(&mut catalog, &victim, Listing::Pending);
            dropped.insert(victim);
        }
        self.set(
            &mut catalog,
            &link.id,
            Listing::Ready(Ready {
                tools: Arc::new(tools),
                bytes,
                listed: Instant::now(),
                seen,
                left_out,
            }),
        );
    }

    /// Sets `id`'s entry; a change of what an H list publishes from it bumps the revision (S6). A refresh with the
    /// same tools, or an entry whose tools no notified Host can express, changes nothing published.
    fn set(&self, catalog: &mut BTreeMap<String, Listing>, id: &str, listing: Listing) {
        // Only 2025-11-25 Hosts are notified (S6): their list is what counts.
        fn published(listing: Option<&Listing>) -> Vec<&Tool> {
            match listing {
                Some(Listing::Ready(ready)) => ready
                    .tools
                    .iter()
                    .filter(|t| crate::tools::expressible(t, false))
                    .collect(),
                _ => Vec::new(),
            }
        }
        let old = catalog.insert(id.to_owned(), listing);
        if published(old.as_ref()) != published(catalog.get(id)) {
            self.revision.send_modify(|r| *r += 1);
        }
    }

    /// server-scale S6: the revision of the published set.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    /// server-scale S6: true once per session, for the first publication that starts the list-change watcher.
    pub fn claim_watch(&self) -> bool {
        !self.watched.swap(true, Ordering::SeqCst)
    }

    /// server-scale S5: a link a step started is stopped right after it, unless it has `keepAlive` or a request used
    /// it meanwhile.
    fn clean_up(&self, link: &Arc<Link>, started: bool) {
        let used_since = link.used.lock().unwrap().is_some_and(|used| {
            link.idle_since
                .lock()
                .unwrap()
                .is_some_and(|since| since <= used)
        });
        if started && !link.keep_alive && !used_since {
            // A start still running is stopped when it opens, never replaced by a later one.
            if matches!(*link.phase.borrow(), Phase::Starting) {
                link.stop_when_open.store(true, Ordering::SeqCst);
            } else {
                self.stop(link, None);
            }
        }
    }

    /// Starts every link in the background (S7, P4-17), charged to no request: at `serve` start, and before an H
    /// tools/list waits for the links, so that a due restart is waited for before the listing's deadline begins.
    pub fn start_all(&self) {
        for link in &self.links {
            self.try_start(link);
        }
    }

    /// Whether every link's child obligations are resolved: each child a link published has had its exit confirmed
    /// (or none was published) and no startup child stays in a server slot. Read it after a shutdown; repeated
    /// shutdowns never turn an unresolved result into a resolved one. It says nothing about the session, the core or
    /// the Host side.
    pub fn exit_settled(&self) -> bool {
        self.links.iter().all(|link| {
            exit_settled(
                link.exit_owed.load(Ordering::SeqCst) || link.unsettled.load(Ordering::SeqCst),
                spawn::occupied(link.kind),
            )
        })
    }

    /// Kills every link's child through its own handle and waits at most [`KILL_WAIT`] for them.
    pub async fn shutdown(&self) {
        self.shutdown_until(Instant::now() + KILL_WAIT * 2).await;
    }

    /// [`Self::shutdown`] inside one absolute stage end. Every link's latch closes and every child's termination is
    /// requested at once, its Job closed with it, whatever time is left; each exit observation takes at most its own
    /// limit and never more than what is left of `until`, so a stage whose time is gone requests and observes nothing
    /// (expired time is not extended). A request alone is not an exit: a startup child still unconfirmed stays in its
    /// slot, which keeps its server's starts refused.
    pub async fn shutdown_until(&self, until: Instant) {
        self.common.shut.store(true, Ordering::SeqCst);
        for link in &self.links {
            link.state().close(SynthClose::Shutdown);
        }
        let mut children: Vec<(&Link, Child)> = self
            .links
            .iter()
            .filter_map(|link| {
                let child = link.child.lock().unwrap().take();
                child.map(|child| (&**link, child))
            })
            .collect();
        for (_, child) in &mut children {
            child.start_kill();
            child.close_job();
        }
        join_all(
            children
                .iter_mut()
                .map(|(link, child)| settle_exit(&link.exit_owed, child.wait(), until)),
        )
        .await;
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

    /// Starts `link` in the background when the rules allow (S7): the downstream is not shut down, the server is
    /// allowed, a child has its Job, the link is idle or closed and restartable (an exit, a failed start or the start
    /// bound; never a violation or a negotiation refusal), and it started fewer than [`MAX_STARTS`] times (the one restart
    /// after an HTTP session loss excepted, P4b S5). True when this call started it.
    fn try_start(&self, link: &Arc<Link>) -> bool {
        self.try_start_live(link) == Begin::Started
    }

    /// [`Self::try_start`], telling a refusal for want of a live place (server-scale S2) apart: the place check and
    /// the move to `Starting` are one step under the places lock.
    fn try_start_live(&self, link: &Arc<Link>) -> Begin {
        let common = &self.common;
        if common.shut.load(Ordering::SeqCst)
            || (!link.remote && !common.job_in_place)
            || !common.allowed(&Target::Server(link.id.clone()))
        {
            return Begin::Refused;
        }
        let _places = common.places.lock().unwrap_or_else(|e| e.into_inner());
        let full = !holds_place(link)
            && self
                .links
                .iter()
                .filter(|other| !Arc::ptr_eq(other, link) && holds_place(other))
                .count()
                >= LIVE_LINKS;
        let mut wanted = false;
        let started = link.phase.send_if_modified(|phase| {
            let restartable = match phase {
                Phase::Idle => true,
                Phase::Starting => false,
                Phase::Ready(..) => matches!(
                    link.state().closed(),
                    Some(SynthClose::Exited | SynthClose::Stopped)
                ),
                Phase::Failed { restart, .. } => *restart,
            };
            // P4b S5: the one restart that follows a session loss is not held to the cap, and is counted only when it fails.
            let after_loss =
                matches!(phase, Phase::Ready(..)) && link.signals.lost.load(Ordering::SeqCst);
            let go = restartable && (after_loss || link.starts.load(Ordering::SeqCst) < MAX_STARTS);
            wanted = go;
            let go = go && !full;
            if go {
                if after_loss {
                    link.signals.restarting.store(true, Ordering::SeqCst);
                } else {
                    link.starts.fetch_add(1, Ordering::SeqCst);
                    link.launches.fetch_add(1, Ordering::SeqCst);
                }
                link.signals.lost.store(false, Ordering::SeqCst);
                *phase = Phase::Starting;
            }
            go
        });
        if started {
            tokio::spawn(start(common.clone(), link.clone()));
            Begin::Started
        } else if wanted {
            Begin::Full
        } else {
            Begin::Refused
        }
    }

    /// server-scale S3: stops one eviction candidate for a start (of the request of `budget`, if any): an open link
    /// without `keepAlive` and with nothing in flight, that this request used and no other live request did, or that
    /// no request refers to and has been unused for [`EVICT_GRACE`]; the least recently used first. The link it
    /// stopped, if any.
    fn evict(&self, budget: Option<&RequestBudget>) -> Option<Arc<Link>> {
        let now = Instant::now();
        let mut candidates: Vec<_> = self
            .links
            .iter()
            .filter_map(|link| {
                let since = idle_candidate(link)?;
                let own = budget.is_some_and(|b| b.joined(&link.state()));
                let idle = !SynthState::requests_refer(&link.state())
                    && now.saturating_duration_since(since) >= EVICT_GRACE;
                (own || idle).then_some((since, link))
            })
            .collect();
        candidates.sort_by_key(|(since, _)| *since);
        candidates
            .into_iter()
            .find(|(_, link)| self.stop(link, budget))
            .map(|(_, link)| link.clone())
    }

    /// server-scale S3: the next instant an open link no request refers to becomes an eviction candidate by its grace.
    fn next_eligible(&self) -> Option<Instant> {
        let now = Instant::now();
        self.links
            .iter()
            .filter(|link| !SynthState::requests_refer(&link.state()))
            .filter_map(|link| idle_candidate(link).map(|since| since + EVICT_GRACE))
            .filter(|at| *at > now)
            .min()
    }

    /// server-scale S3: a normal stop of an open link no other live request than `own` uses: its connection closes as `Stopped` (the close watcher ends a
    /// child and observes its exit), its start bound resets and it may start again on a later need. True when this
    /// call stopped it.
    fn stop(&self, link: &Arc<Link>, own: Option<&RequestBudget>) -> bool {
        let state = link.state();
        if matches!(*link.phase.borrow(), Phase::Starting) || !state.stop_unused(own) {
            return false;
        }
        link.starts.store(0, Ordering::SeqCst);
        link.collection_started.store(false, Ordering::SeqCst);
        *link.idle_since.lock().unwrap() = None;
        link.phase.send_replace(Phase::Idle);
        self.common.place_freed();
        true
    }

    /// server-scale S3: stops every open link without `keepAlive`, with nothing in flight and no request referring to
    /// it, unused for [`IDLE_STOP`]. Called periodically by `serve`.
    pub fn stop_idle(&self) {
        let now = Instant::now();
        for link in &self.links {
            let state = link.state();
            let due = (*link.idle_since.lock().unwrap())
                .is_some_and(|since| now.saturating_duration_since(since) >= IDLE_STOP);
            if due && !link.keep_alive && !SynthState::requests_refer(&state) {
                self.stop(link, None);
            }
        }
    }

    /// How many links hold a live place now (server-scale S2).
    pub fn live(&self) -> usize {
        self.links.iter().filter(|link| holds_place(link)).count()
    }

    /// The connected peer of `link` with its connection's state, waiting within the request's own deadline for a
    /// start in progress, or starting the link once when it is idle or closed and restartable (S7). A request that
    /// waited for a start that did not connect ends in that start's error; one that finds the link closed for good,
    /// or its starts spent, is unavailable. Nothing is re-sent on a new connection.
    async fn ready(
        &self,
        link: &Arc<Link>,
        budget: &RequestBudget,
    ) -> Result<(Arc<SynthState>, Peer<RoleClient>, u64), SendError> {
        if closed_for(link, budget) {
            return Err(SendError::Unavailable);
        }
        let mut phase = link.phase.subscribe();
        let mut moved = budget.watch_moved();
        let mut freed = self.common.freed.subscribe();
        let mut waited = false;
        // server-scale S3: set when a start first found no live place; the capacity refusal comes at this time.
        let mut full_until: Option<Instant> = None;
        // The last link this start stopped: no other is stopped while it still holds its place.
        let mut victim: Option<Arc<Link>> = None;
        loop {
            let current = phase.borrow_and_update().clone();
            freed.borrow_and_update();
            let state = link.state();
            match current {
                Phase::Ready(peer, generation) if state.closed().is_none() => {
                    return Ok((state, peer, generation));
                }
                Phase::Starting => waited = true,
                Phase::Failed { error, .. } if waited => return Err(error),
                // A start this request waited for may end in a normal stop (a collection cleanup): it starts again.
                _ if (!waited || matches!(current, Phase::Idle))
                    && budget.owner_live()
                    && !budget.tripped() =>
                {
                    // A new attempt: a start ended earlier no longer suppresses the capacity wait.
                    waited = false;
                    match self.try_start_live(link) {
                        Begin::Started => {
                            link.collection_started.store(false, Ordering::SeqCst);
                            waited = true;
                        }
                        Begin::Full => {
                            if victim.as_ref().is_none_or(|v| !holds_place(v)) {
                                victim = self.evict(Some(budget));
                            }
                            full_until.get_or_insert(Instant::now() + CAPACITY_WAIT);
                        }
                        Begin::Refused => return Err(SendError::Unavailable),
                    }
                }
                _ => return Err(SendError::Unavailable),
            }
            let capacity = full_until.filter(|_| !waited);
            // A link whose grace ends during the wait is a candidate then.
            let eligible = capacity
                .filter(|_| victim.as_ref().is_none_or(|v| !holds_place(v)))
                .and_then(|_| self.next_eligible());
            tokio::select! {
                () = sleep_until(eligible.unwrap_or_else(|| budget.deadline())), if eligible.is_some() => {}
                changed = phase.changed() => if changed.is_err() {
                    return Err(SendError::Unavailable);
                },
                _ = freed.changed(), if capacity.is_some() => {}
                // An exit observed after the close watcher stopped looking frees a place too: looked for again.
                () = tokio::time::sleep(EXIT_LOOK), if capacity.is_some() => {}
                _ = moved.changed() => if !budget.owner_live() {
                    return Err(SendError::Unavailable);
                },
                () = sleep_until(budget.deadline()) => return Err(SendError::Timeout { dispatched: false }),
                () = sleep_until(capacity.unwrap_or_else(|| budget.deadline())), if capacity.is_some() => {
                    return Err(SendError::Busy);
                }
            }
        }
    }

    #[cfg(test)]
    fn spawn(&self) -> io::Result<Pipes> {
        let link = self.links.first().expect("a link");
        open(
            &self.common,
            link,
            &link.state(),
            &spawn::Boundary {
                order: &Mutex::new(()),
                valid: &|| true,
            },
        )
    }
}

/// Whether a connection of `link` closed after the request of `budget` joined it: the link stays unavailable for the
/// rest of that request, with nothing sent; only a later request starts it again (S7).
fn closed_for(link: &Link, budget: &RequestBudget) -> bool {
    let states = link.states.lock().unwrap().clone();
    // server-scale S3: a normal stop is not a lost connection; the request may start the link again.
    states.iter().any(|state| {
        state.closed().is_some_and(|why| why != SynthClose::Stopped) && budget.joined(state)
    })
}

/// server-scale S3: how often a start waiting for a place looks again for an exit it was not told of.
const EXIT_LOOK: Duration = Duration::from_millis(50);

/// server-scale S3: since when `link` has been unused, when it could be stopped for a start: open, without
/// `keepAlive` and with nothing in flight.
fn idle_candidate(link: &Link) -> Option<Instant> {
    if link.keep_alive || !matches!(&*link.phase.borrow(), Phase::Ready(..)) {
        return None;
    }
    let state = link.state();
    if state.closed().is_some() || !state.flight_idle() {
        return None;
    }
    *link.idle_since.lock().unwrap()
}

/// The links the session's first H list started for its steps: each is cleaned up after its step, and the rest when
/// the list ends, however it ends (a Host cancel drops the collection).
struct Started<'d> {
    ds: &'d Downstream,
    ids: HashSet<String>,
}

impl Drop for Started<'_> {
    fn drop(&mut self) {
        for id in self.ids.drain() {
            if let Some(link) = self.ds.link(&id) {
                link.collecting.store(false, Ordering::SeqCst);
                if uncovered(link) {
                    self.ds.common.sweep_wanted.notify_one();
                }
                self.ds.clean_up(link, true);
            }
        }
    }
}

/// One operation's effects on its link, taken when it ends however it ends (a dropped future included): a send that
/// started is a use of the link (S3; the reply's time when there is one) unless a collection step made it, and a
/// tools/call send marks the connection as called (S4).
struct Sent<'a> {
    link: Option<&'a Arc<Link>>,
    receipt: &'a Receipt,
    collect: bool,
    call: bool,
}

impl Drop for Sent<'_> {
    fn drop(&mut self) {
        let Some(link) = self.link else { return };
        if !self.receipt.started() {
            return;
        }
        if self.call {
            link.called.store(true, Ordering::SeqCst);
        }
        if !self.collect {
            // The reply was just accepted; without one, the send's own start.
            let at = if self.receipt.reply().is_some() {
                Instant::now()
            } else {
                self.receipt.started_at().unwrap_or_else(Instant::now)
            };
            let mut used = link.used.lock().unwrap();
            let at = Some(used.map_or(at, |was| was.max(at)));
            *used = at;
            if link.state().closed().is_none() {
                *link.idle_since.lock().unwrap() = at;
            }
        }
    }
}

/// server-scale S4: a `restarted` key a tools/call result took from its link. Unless the result is delivered
/// ([`Restart::delivered`]), dropping it gives the key back, so the next delivered result of the link carries it.
pub struct Restart {
    link: Arc<Link>,
    delivered: AtomicBool,
}

impl Restart {
    pub fn delivered(&self) {
        self.delivered.store(true, Ordering::SeqCst);
    }
}

impl Drop for Restart {
    fn drop(&mut self) {
        if !self.delivered.load(Ordering::SeqCst) {
            self.link.restarted.store(true, Ordering::SeqCst);
        }
    }
}

impl guard::Delivery for Restart {
    fn delivered(&self) {
        Restart::delivered(self);
    }
}

/// Whether `link` holds a live place (server-scale S2): it is starting or open, or a child of it (published or left
/// in its startup slot) has not had its exit observed.
fn holds_place(link: &Link) -> bool {
    #[cfg(test)]
    if link.exit_unobserved.load(Ordering::SeqCst) {
        return true;
    }
    let open = match &*link.phase.borrow() {
        Phase::Starting => true,
        Phase::Ready(..) => link.state().closed().is_none(),
        _ => false,
    };
    open || (!link.remote
        && (link
            .child
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| !c.exited())
            || spawn::occupied(link.kind).is_some()))
}

/// server-scale S4: on a complete result, a downstream `restarted` key is a forgery (presented as `ProtocolError`
/// through the origin key), else a pending restart signal is added and taken. True when it was added.
fn restart_signal(link: &Link, out: &mut Result<CallToolResponse, SendError>) -> bool {
    let Ok(CallToolResponse::Complete(result)) = out else {
        return false;
    };
    if result
        .meta
        .as_ref()
        .is_some_and(|m| m.contains_key(crate::result::RESTARTED_KEY))
    {
        result.meta.get_or_insert_default().insert(
            crate::result::ORIGIN_KEY.into(),
            serde_json::json!("forged"),
        );
    } else if link.restarted.swap(false, Ordering::SeqCst) {
        result
            .meta
            .get_or_insert_default()
            .insert(crate::result::RESTARTED_KEY.into(), serde_json::json!(true));
        return true;
    }
    false
}

/// server-scale S5: one server's catalog entry.
#[derive(Clone)]
enum Listing {
    Pending,
    Ready(Ready),
    /// The last step's error code, kept as its reason (`Busy`: it waits for a live place).
    Failed(&'static str),
}

#[derive(Clone)]
struct Ready {
    tools: Arc<Vec<Tool>>,
    bytes: usize,
    listed: Instant,
    /// What the listing saw of its server: the list-change count and the connection it was on.
    seen: Seen,
    /// The allowed tools projection left out (a repeated name, an unprojectable schema).
    left_out: u64,
}

/// server-scale S6: what discovery reads of one server: a ready entry's tools and how many projection left out.
#[derive(Clone, Debug)]
pub enum View {
    Ready(Arc<Vec<Tool>>, u64),
    Pending,
    Failed(&'static str),
}

/// A ready entry is due for refresh when it is older than [`REFRESH`] or its connection is no longer the link's own.
fn due(link: &Link, ready: &Ready) -> bool {
    ready.listed.elapsed() >= REFRESH || link.connections.load(Ordering::SeqCst) != ready.seen.1
}

/// What a listing of `link` sees when it begins: the server's list-change count and its connection.
type Seen = (u64, u64);

fn seen(link: &Link) -> Seen {
    let changes = link.list_changes.load(Ordering::SeqCst);
    link.covered.store(changes, Ordering::SeqCst);
    (changes, link.connections.load(Ordering::SeqCst))
}

/// A tools change on `link` that no collection step saw or is working on, while the link can still be collected.
fn uncovered(link: &Link) -> bool {
    !link.collecting.load(Ordering::SeqCst)
        && link.list_changes.load(Ordering::SeqCst) != link.covered.load(Ordering::SeqCst)
        && !closed_for_good(link)
}

/// Marks a link as being worked on by a collection step for as long as it lives; a first-H step that ends before its
/// listing (a cancel included) leaves a change it took over to a sweep.
struct Collecting<'l>(&'l Link, Option<&'l tokio::sync::Notify>);

impl<'l> Collecting<'l> {
    fn on(link: &'l Link, sweep_wanted: Option<&'l tokio::sync::Notify>) -> Self {
        link.collecting.store(true, Ordering::SeqCst);
        Self(link, sweep_wanted)
    }
}

impl Drop for Collecting<'_> {
    fn drop(&mut self) {
        self.0.collecting.store(false, Ordering::SeqCst);
        if let Some(sweep_wanted) = self.1.filter(|_| uncovered(self.0)) {
            sweep_wanted.notify_one();
        }
    }
}

#[cfg(test)]
impl Downstream {
    /// Test only: server `id` has a tools change no collection step saw.
    pub(crate) fn uncovered(&self, id: &str) -> bool {
        self.link(id).is_some_and(|link| uncovered(link))
    }

    /// Test only: opens server `id`'s link as a background collection step does.
    pub(crate) fn open_for_collection(&self, id: &str) {
        let link = self.link(id).expect("a registered server");
        let _ = self.open_for_step(link, &mut None, true);
    }

    /// Test only: the tools changes server `id` announced.
    pub(crate) fn changes_seen(&self, id: &str) -> u64 {
        self.link(id)
            .map_or(0, |link| link.list_changes.load(Ordering::SeqCst))
    }

    /// Test only: whether a sweep was asked for (taking the request).
    pub(crate) async fn sweep_asked(&self) -> bool {
        tokio::time::timeout(
            Duration::from_millis(1),
            self.common.sweep_wanted.notified(),
        )
        .await
        .is_ok()
    }
}

/// Whether `link` is closed for the process: a refused restart, a latched violation or its starts spent.
fn closed_for_good(link: &Link) -> bool {
    match &*link.phase.borrow() {
        Phase::Failed { restart: false, .. } => true,
        Phase::Ready(..) => link.state().closed().is_some_and(|why| match why {
            SynthClose::Stopped => false,
            // An exit the Gateway did not request with the starts spent (S3), the one restart after an HTTP session
            // loss excepted.
            SynthClose::Exited => {
                link.starts.load(Ordering::SeqCst) >= MAX_STARTS
                    && !link.signals.lost.load(Ordering::SeqCst)
            }
            _ => true,
        }),
        Phase::Failed { restart: true, .. } => link.starts.load(Ordering::SeqCst) >= MAX_STARTS,
        _ => false,
    }
}

/// One collection step's listing of server `id` on `scope`: every page, at most [`STEP_PAGES`]; more is
/// `ResourceLimitExceeded`.
async fn list_all(scope: &RequestScope<'_>, id: &str) -> Result<Vec<Tool>, &'static str> {
    let target = Target::Server(id.to_owned());
    let mut tools = Vec::new();
    let mut cursor = None;
    // The step's own allowance of sends within a shared request budget (the first H list's): a page starts only while
    // the step has sent fewer than its pages allow. A background step's budget enforces it at the send boundary.
    let first = scope.budget.messages();
    for _ in 0..STEP_PAGES {
        if scope.budget.messages() - first >= STEP_PAGES {
            return Err("ResourceLimitExceeded");
        }
        let params = cursor.map(|c| PaginatedRequestParams::default().with_cursor(Some(c)));
        let page = scope
            .list_tools(&target, params)
            .await
            .map_err(|e| e.code())?;
        tools.extend(page.tools);
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(tools);
        }
    }
    Err("ResourceLimitExceeded")
}

/// Which way a start request went (server-scale S2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Begin {
    Started,
    /// The link would start, but every live place is taken.
    Full,
    Refused,
}

/// Drops the closed connection states nothing refers to any more (P4b S5): a session loss may restart a link any
/// number of times, so the history must not grow with it. A state stays while anything holds it (a running task, or
/// a request that joined it, which keeps its `closed_for` answer), and the current one always stays. Its late
/// replies are carried over to the link's total first.
fn reclaim(link: &Link, states: &mut Vec<Arc<SynthState>>) {
    let last = states.len() - 1;
    let mut index = 0;
    states.retain(|state| {
        let keep = index == last
            || state.closed().is_none()
            || Arc::strong_count(state) > 1
            || SynthState::requests_refer(state);
        index += 1;
        if !keep {
            link.late_done
                .fetch_add(state.late.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        keep
    });
}

/// One background start of `link` (S7): an earlier child ends with its Job first, then one spawn and negotiation
/// within [`START_BOUND`], charged to no request; every request waiting for the link sees the outcome.
async fn start(common: Arc<Common>, link: Arc<Link>) {
    let deadline = Instant::now() + START_BOUND;
    // A restart needs the earlier child's exit confirmed or its Job closed: its Job is closed here, and its exit
    // observed for a bounded time.
    let earlier = link.child.lock().unwrap().take();
    if let Some(mut child) = earlier {
        child.start_kill();
        child.close_job();
        settle_exit(&link.exit_owed, child.wait(), deadline).await;
        if link.exit_owed.load(Ordering::SeqCst) {
            // server-scale S2: an exit not observed keeps the link's place, so no second child joins it; the child
            // stays with the link for a later start or the shutdown to observe.
            *link.child.lock().unwrap() = Some(child);
            link.stop_when_open.store(false, Ordering::SeqCst);
            link.phase.send_replace(Phase::Failed {
                restart: true,
                error: SendError::Timeout { dispatched: false },
            });
            if closed_for_good(&link) {
                common.invalidated.notify_one();
            }
            common.place_freed();
            return;
        }
    }
    // A connection that never opened is used as it is; a closed one is replaced by a fresh guard state.
    let state = {
        let mut states = link.states.lock().unwrap();
        let current = states.last().expect("a link has a state").clone();
        if current.closed().is_none() {
            current
        } else {
            let fresh = SynthState::for_link(
                link.remote,
                common.principal,
                common.gate.clone(),
                common.sent.clone(),
            );
            fresh.wake_catalog(link.list_changes.clone(), common.invalidated.clone());
            #[cfg(test)]
            crate::guard::test_tap::publish(&fresh);
            states.push(fresh.clone());
            reclaim(&link, &mut states);
            fresh
        }
    };
    let phase = match connect(&common, &link, &state, deadline).await {
        Ok(client) => {
            let peer = client.peer().clone();
            *link.client.lock().unwrap() = Some(client);
            link.connections.fetch_add(1, Ordering::SeqCst);
            if link.called.swap(false, Ordering::SeqCst) {
                link.restarted.store(true, Ordering::SeqCst);
            }
            // server-scale S5: a collection cleanup that found it starting stops it now, as a normal stop.
            if link.stop_when_open.swap(false, Ordering::SeqCst) && !link.keep_alive {
                state.close(SynthClose::Stopped);
                link.starts.store(0, Ordering::SeqCst);
                Phase::Idle
            } else {
                *link.idle_since.lock().unwrap() = Some(Instant::now());
                Phase::Ready(peer, state.generation())
            }
        }
        Err((restart, error)) => {
            // A failed restart after a session loss is counted and has spent the exemption (P4b S5).
            if link.signals.restarting.swap(false, Ordering::SeqCst) {
                link.starts.fetch_add(1, Ordering::SeqCst);
            }
            Phase::Failed { restart, error }
        }
    };
    link.signals.restarting.store(false, Ordering::SeqCst);
    link.stop_when_open.store(false, Ordering::SeqCst);
    link.phase.send_replace(phase);
    // server-scale S5: a start that closed the link for the process drops its entry at once.
    if closed_for_good(&link) {
        common.invalidated.notify_one();
    }
    common.place_freed();
}

/// One connection of `link` on `state`, negotiated by `deadline`. Its own scope owns the SDK's untagged negotiation
/// messages, charged to no request (S7). `Err` carries whether the link may start again and the error a waiting
/// request ends in.
async fn connect(
    common: &Common,
    link: &Arc<Link>,
    state: &Arc<SynthState>,
    deadline: Instant,
) -> Result<RunningService<RoleClient, ClientConfig>, (bool, SendError)> {
    let owner = state.join(&common.gate.unbound(deadline));
    state.set_negotiator(&owner);
    let connected = negotiate(common, link, state, deadline).await;
    // A connected link keeps the scope as its negotiator, so a startup line the SDK queued last is still owned.
    if connected.is_err() {
        state.end_request(&owner);
    }
    connected
}

async fn negotiate(
    common: &Common,
    link: &Arc<Link>,
    state: &Arc<SynthState>,
    deadline: Instant,
) -> Result<RunningService<RoleClient, ClientConfig>, (bool, SendError)> {
    let (from_synth, to_synth) = {
        let permitted = || {
            !common.shut.load(Ordering::SeqCst)
                && Instant::now() < deadline
                && state.closed().is_none()
                && common.allowed(&Target::Server(link.id.clone()))
        };
        let boundary = spawn::Boundary {
            order: common.gate.order(),
            valid: &permitted,
        };
        open(common, link, state, &boundary).map_err(|_| {
            state.close(SynthClose::Exited);
            (true, SendError::Unavailable)
        })?
    };
    // A closed connection ends this connection's child and its Job; a later restart has already ended an earlier one.
    let watched = (link.clone(), state.clone());
    let freed = common.freed.clone();
    let wake = common.invalidated.clone();
    let mut closed = state.watch_closed();
    tokio::spawn(async move {
        let _ = closed.wait_for(Option::is_some).await;
        let (link, state) = watched;
        // server-scale S5: a link closed for the process drops its entry, and the Host learns of it, without waiting.
        if closed_for_good(&link) {
            wake.notify_one();
        }
        if Arc::ptr_eq(&link.state(), &state)
            && let Some(c) = link.child.lock().unwrap().as_mut()
        {
            c.start_kill();
            c.close_job();
        }
        // Waiting starts learn when the place frees: once the child is seen gone, looked for as long as a start waits
        // for a place, or now. The child stays with the link, whose next start or the shutdown confirms its exit.
        let until = Instant::now() + CAPACITY_WAIT;
        while Instant::now() < until
            && link
                .child
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|c| !c.exited())
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        freed.send_modify(|n| *n = n.wrapping_add(1));
    });
    let pipes = guard::spawn_synth_guard(state.clone(), from_synth, to_synth);
    let transport = AsyncRwTransport::new_client(pipes.rmcp_input, pipes.rmcp_output)
        .with_max_line_length(LINE_CAP);
    let info = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("codemode-gateway", env!("CARGO_PKG_VERSION")),
    );
    let remote = link.remote;
    // P4b S1: an HTTP link starts like a stdio one, but the peer sends `initialize` only after a legacy signal of its own
    // (the reply to the one `server/discover`); the SDK's fallback after 10 s without a reply is refused there.
    let lifecycle = ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::V_2025_11_25),
    };
    // A negotiation refusal closes the link for the process.
    let refusal = |e: SendError| {
        state.close(SynthClose::Negotiation);
        (false, e)
    };
    // The refused second discover closed the binding as `Negotiation` before any error reached the SDK.
    let refused = || remote && state.closed() == Some(SynthClose::Negotiation);
    let client = match timeout_at(deadline, info.serve_with_lifecycle(transport, lifecycle)).await {
        Err(_) => {
            state.close(SynthClose::Negotiation);
            return Err((true, SendError::Timeout { dispatched: false }));
        }
        Ok(Err(_)) if refused() => return Err(refusal(SendError::Protocol)),
        Ok(Err(ClientInitializeError::NoCompatibleProtocolVersion { .. })) => {
            return Err(refusal(SendError::Protocol));
        }
        // Any reply that is not a modern discover result (another revision, -32022, -32020, another JSON-RPC error,
        // a legacy answer) is a protocol answer; a lost connection is not.
        Ok(Err(
            ClientInitializeError::JsonRpcError(_) | ClientInitializeError::ExpectedInitResult(_),
        )) if remote => return Err(refusal(SendError::Protocol)),
        // The server's own error answer to `initialize` is a protocol answer too.
        Ok(Err(ClientInitializeError::LegacyFallbackFailed { fallback, .. }))
            if remote
                && matches!(
                    *fallback,
                    ClientInitializeError::JsonRpcError(_)
                        | ClientInitializeError::ExpectedInitResult(_)
                ) =>
        {
            return Err(refusal(SendError::Protocol));
        }
        // An exit may start again; any other failure the negotiation met is a refusal.
        Ok(Err(_)) => {
            let exited = state.closed() == Some(SynthClose::Exited);
            state.close(SynthClose::Negotiation);
            return Err((exited, SendError::Unavailable));
        }
        Ok(Ok(client)) => client,
    };
    let revision = client
        .peer()
        .peer_info()
        .map(|i| i.protocol_version.clone());
    let supported = |r: &ProtocolVersion| {
        if remote {
            HTTP_REVISIONS.contains(r)
        } else {
            STDIO_REVISIONS.contains(r)
        }
    };
    // An `initialize` answer the peer refused (a revision outside the accepted legacy ones, a modern one included) is
    // a negotiation refusal whatever revision the SDK took from it: nothing follows.
    if remote && *link.signals.start.borrow() == StartUp::Refused {
        return Err(refusal(SendError::Protocol));
    }
    let legacy_http = match &revision {
        Some(r) if supported(r) => remote && *r != ProtocolVersion::V_2026_07_28,
        _ => return Err(refusal(SendError::Protocol)),
    };
    // P4b S3: after `initialize` the link is open only when the initialized notification got its 202 (or an empty 200),
    // inside the start bound.
    if legacy_http {
        let mut done = link.signals.start.subscribe();
        let finished = timeout_at(deadline, done.wait_for(|s| *s != StartUp::Pending)).await;
        let outcome = match finished {
            Err(_) => {
                state.close(SynthClose::Negotiation);
                return Err((true, SendError::Timeout { dispatched: false }));
            }
            Ok(Ok(outcome)) => *outcome,
            Ok(Err(_)) => StartUp::Failed,
        };
        match outcome {
            StartUp::Opened => {}
            StartUp::Refused => return Err(refusal(SendError::Protocol)),
            StartUp::Failed | StartUp::Pending => {
                state.close(SynthClose::Exited);
                return Err((true, SendError::Unavailable));
            }
        }
    }
    if let Some(r) = revision {
        let _ = common.revision.set(r);
    }
    client
        .peer()
        .set_response_cache_config(ClientCacheConfig::disabled())
        .await;
    // A closed connection also ends the client, which drops the sends still queued inside it.
    let service = client.cancellation_token();
    let mut closed = state.watch_closed();
    tokio::spawn(async move {
        let _ = closed.wait_for(Option::is_some).await;
        service.cancel();
    });
    Ok(client)
}

/// Opens one connection's pipes inside `boundary`: a test seam, or the registered entry (S5).
fn open(
    common: &Common,
    link: &Link,
    state: &Arc<SynthState>,
    boundary: &spawn::Boundary<'_>,
) -> io::Result<Pipes> {
    if let Launch::Pipes(open) = &common.launch {
        return boundary
            .enter(|| open(&link.id))
            .ok_or(io::ErrorKind::PermissionDenied)?;
    }
    let entry = common
        .registration
        .registry()
        .get(&link.id)
        .filter(|entry| !entry.unresolved)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let (env, command, args, declared) = match (&common.launch, &entry.transport) {
        (_, Transport::Http { url, headers }) => {
            // The registered endpoint (S6); the same gate and validity check as a child, with nothing to start but
            // the in-process peer.
            let endpoint =
                Arc::new(remote::Endpoint::new(url, headers).ok_or(io::ErrorKind::InvalidInput)?);
            let connector = match &common.launch {
                Launch::Remote(connect) => connect(&link.id),
                _ => Connector::to(endpoint.clone()),
            };
            link.signals.start.send_replace(StartUp::Pending);
            let report: Arc<dyn Report> = Arc::new(LinkReport {
                state: state.clone(),
                signals: link.signals.clone(),
            });
            return boundary
                .enter(|| remote::spawn(report, endpoint, connector))
                .ok_or(io::ErrorKind::PermissionDenied.into());
        }
        (
            Launch::Registry(env),
            Transport::Stdio {
                command,
                args,
                env: declared,
            },
        ) => (env, command, args, declared),
        // The remote seam serves HTTP entries only.
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let exe = spawn::resolve(
        command,
        env.path.as_deref(),
        env.cwd.as_deref(),
        env.repository.as_deref(),
    )
    .ok_or(io::ErrorKind::NotFound)?;
    let cwd = exe.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let vars: Vec<(&str, &OsStr)> = env
        .defaults
        .iter()
        .map(|(name, value)| (*name, value.as_os_str()))
        .chain(declared.iter().filter_map(|(name, value)| match value {
            Value::Literal(secret) => Some((name.as_str(), OsStr::new(secret.expose()))),
            Value::Ref(_) => None,
        }))
        .collect();
    let spec = spawn::Spec {
        exe: &exe,
        args: &args,
        cwd,
        system_root: env.system_root.as_deref(),
        env: &vars,
        kill_on_drop: true,
    };
    // Created suspended and resumed only when the Job holds it; a refused child is ended before it runs.
    let spawn::Spawned {
        child,
        stdin,
        stdout,
    } = spawn::start_bound(link.kind, &spec, |h| common.job.holds(h), boundary).map_err(
        |failure| match failure {
            spawn::Failure::Job | spawn::Failure::Resume => {
                io::Error::from(io::ErrorKind::PermissionDenied)
            }
            spawn::Failure::Failed => io::Error::from(io::ErrorKind::Other),
        },
    )?;
    {
        let mut slot = link.child.lock().unwrap();
        link.exit_owed.store(true, Ordering::SeqCst);
        *slot = Some(child);
    }
    Ok((Box::new(stdout), Box::new(stdin)))
}

/// One request's downstream budget hooks: the deadline, messages counted at each link's send boundary and receive
/// accounting, one budget shared by the request's scope on every link it uses (S7).
pub struct RequestScope<'a> {
    downstream: &'a Downstream,
    budget: Arc<RequestBudget>,
    /// server-scale S3, S5: set while the scope runs collection steps: their sends are no use of a link.
    collect: AtomicBool,
    /// This request's scope on each link connection it used, joined on first use.
    joined: Mutex<Vec<(Arc<SynthState>, Arc<RequestReceive>)>>,
    /// The connections this request listed tools on since its last discovery's binding was taken ([`Self::binding`]).
    listed: Mutex<Binding>,
    /// server-scale S4: the links whose `restarted` key a result of this request took ([`Self::take_restart`]).
    restarts: Mutex<Vec<Arc<Link>>>,
}

impl Drop for RequestScope<'_> {
    fn drop(&mut self) {
        let joined = std::mem::take(
            self.joined
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if joined.is_empty() {
            let _gate = self.budget.order.lock().unwrap();
            self.budget.end();
        }
        for (state, receive) in joined {
            state.end_request(&receive);
        }
    }
}

/// One request's scope on one ready link connection, for one operation.
struct On {
    state: Arc<SynthState>,
    receive: Arc<RequestReceive>,
    peer: Peer<RoleClient>,
    generation: u64,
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
    /// server-scale S6: what the catalog says of server `id`.
    pub fn view(&self, id: &str) -> View {
        let (view, bound) = self.downstream.look(id);
        // A result built from a ready entry is bound to its listing (S6).
        if let Some(bound) = bound {
            self.listed.lock().unwrap().push(bound);
        }
        view
    }

    /// server-scale S6: the session's first H tools/list collects inside this request until `until`.
    pub async fn collect_first(&self, until: Instant) {
        self.downstream.collect_first(self, until).await;
    }

    pub(crate) fn owner(&self) -> &Arc<RequestBudget> {
        &self.budget
    }

    pub fn deadline(&self) -> Instant {
        self.budget.deadline()
    }

    /// Only shortens the deadline (m2-run-code R8).
    pub fn narrow(&self, deadline: Instant) {
        self.budget.narrow(deadline);
        // A blocked writer looks again at its horizon.
        self.downstream.wake_guard();
    }

    /// Whether the receive cap ended a send (as opposed to the message budget).
    pub fn over_receive_cap(&self) -> bool {
        self.budget.over_cap()
    }

    /// Downstream messages sent for this request at every link's send boundary, cancellations included.
    pub fn sent(&self) -> u32 {
        self.budget.messages()
    }

    /// The guard's raw evidence of a complete reply to this request's most recent send, on the link it used last,
    /// independent of SDK decoding.
    pub fn reply(&self) -> Option<Reply> {
        self.joined
            .lock()
            .unwrap()
            .last()
            .and_then(|(_, receive)| receive.reply())
    }

    /// The Host cancelled this request: its R8 `call_state` from the guard's raw evidence ([`SynthState::abandon`]).
    pub fn abandon(&self) -> &'static str {
        let state = {
            let held = guard::Ordered::take(&self.budget.order);
            self.budget.abandon_ordered(&held)
        };
        self.budget.wake_writers();
        state.unwrap_or(crate::result::NOT_DISPATCHED)
    }

    /// Bytes received for this request on every link.
    pub fn received(&self) -> u64 {
        self.budget.bytes.load(Ordering::Relaxed)
    }

    /// Starts a relay call of this scope. The receipt returned is bound to the next tools/call sent for it and
    /// outlives the call's future: an abandoned call keeps what the guard accepted.
    pub fn relay(&self) -> Arc<Receipt> {
        self.budget.bind_relay()
    }

    /// One downstream tools/list; needs `Target::Server` allowed. The SDK cache is disabled, so this always sends.
    /// The decision names this cursor, and the writer sends nothing else.
    pub async fn list_tools(
        &self,
        target: &Target,
        params: Option<PaginatedRequestParams>,
    ) -> Result<ListToolsResult, SendError> {
        let Target::Server(id) = target else {
            return Err(SendError::Denied);
        };
        if !self.downstream.common.allowed(target) {
            return Err(SendError::Denied);
        }
        let mut params = params.unwrap_or_default();
        let work = Work::List {
            cursor: params.cursor.clone(),
        };
        let (on, _turn) = self.prepare(id, 1).await?;
        // The discovery that reads this page takes its metadata from this connection: part of its binding (S8).
        {
            let mut listed = self.listed.lock().unwrap();
            let known = listed.iter().any(|entry| {
                matches!(entry, guard::BindingEntry::Live(s) if s.as_ptr() == Arc::as_ptr(&on.state))
            });
            if !known {
                listed.push(guard::BindingEntry::Live(Arc::downgrade(&on.state)));
            }
        }
        let (receipt, token) = self.issue(&on, work, None)?;
        let _sent = self.effects(id, &receipt, false);
        self.tag(&on, &mut params.meta, token.op);
        // The SDK's cache lock spends cooperative budget before it takes the id and queues the line; unconstrained, it
        // cannot yield in between, so lines reach the writer in id order.
        let sent = tokio::task::coop::unconstrained(on.peer.list_tools(Some(params)));
        self.race(&receipt, false, sent).await
    }

    /// One downstream tools/call through rmcp's variant-preserving call; needs `Target::Tool` allowed for this name.
    /// The decision names the tool and the normalized arguments. The receipt of [`Self::relay`] is taken now, so
    /// each call keeps its own however the calls are polled.
    pub fn call_tool<'s>(
        &'s self,
        target: &'s Target,
        params: CallToolRequestParams,
    ) -> impl Future<Output = Result<CallToolResponse, SendError>> + 's {
        let receipt = self.budget.take_relay();
        self.call_with(target, params, receipt)
    }

    async fn call_with(
        &self,
        target: &Target,
        params: CallToolRequestParams,
        relay: Option<Arc<Receipt>>,
    ) -> Result<CallToolResponse, SendError> {
        let Target::Tool(id, tool) = target else {
            return Err(SendError::Denied);
        };
        let ds = self.downstream;
        // An HTTP link carries only a tool name of the S6 grammar: any other is the same denial, nothing is sent and
        // the link stays open. The peer's admission stays the last line.
        let http = ds.link(id).is_some_and(|link| link.remote);
        if *tool != params.name || !ds.common.allowed(target) || (http && !remote::tool_name(tool))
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
        let (on, _turn) = self.prepare(id, 2).await?;
        let (receipt, token) = self.issue(&on, work, relay)?;
        let _sent = self.effects(id, &receipt, true);
        self.tag(&on, &mut params.meta, token.op);
        // As for a list page: from taking the id to queueing the line there is no yield.
        let sent = tokio::task::coop::unconstrained(on.peer.call_tool_once(params));
        let mut out = self.race(&receipt, true, sent).await;
        if let Some(link) = ds.link(id)
            && restart_signal(link, &mut out)
        {
            self.restarts.lock().unwrap().push(link.clone());
        }
        out
    }

    fn effects<'s>(&'s self, id: &str, receipt: &'s Receipt, call: bool) -> Sent<'s> {
        Sent {
            link: self.downstream.link(id),
            receipt,
            collect: self.collect.load(Ordering::SeqCst),
            call,
        }
    }

    /// server-scale S4: the `restarted` key a result of server `id` took in this request, if any; whoever presents
    /// the result gives it back when the result is not delivered.
    pub fn take_restart(&self, id: &str) -> Option<Restart> {
        let mut restarts = self.restarts.lock().unwrap();
        let at = restarts.iter().position(|link| link.id == id)?;
        Some(Restart {
            link: restarts.remove(at),
            delivered: AtomicBool::new(false),
        })
    }

    /// Issues the single-use decision for the one message the SDK is about to queue. The token retires exactly this
    /// operation's decision when it is dropped, however the operation ends.
    fn issue<'o>(
        &self,
        on: &'o On,
        work: Work,
        receipt: Option<Arc<Receipt>>,
    ) -> Result<(Arc<Receipt>, Token<'o>), SendError> {
        on.state
            .issue_with(&on.receive, work, on.generation, receipt)
            .map(|(receipt, op)| {
                (
                    receipt,
                    Token {
                        state: &on.state,
                        owner: &on.receive,
                        op,
                    },
                )
            })
            .ok_or_else(|| {
                if self.budget.over_cap() || self.budget.over_budget() {
                    SendError::ResourceLimit {
                        dispatched: false,
                        received: false,
                    }
                } else if self.budget.refused() {
                    SendError::Denied
                } else {
                    SendError::Unavailable
                }
            })
    }

    /// Binds the request to its scope on the link and to this one operation before the SDK can queue it; the send
    /// boundary removes both tags.
    fn tag(&self, on: &On, meta: &mut Option<RequestMetaObject>, op: u64) {
        let meta = &mut meta.get_or_insert_default().0;
        meta.insert(guard::SCOPE_KEY.into(), on.receive.serial().into());
        meta.insert(guard::OP_KEY.into(), op.into());
    }

    /// Whether the link of server `id` is connected and open now: a search lists only such a link (S7).
    pub fn open(&self, id: &str) -> bool {
        self.downstream.link(id).is_some_and(|link| {
            matches!(*link.phase.borrow(), Phase::Ready(..)) && link.state().closed().is_none()
        })
    }

    /// The binding of the discovery this request just built (S8): the connections it listed tools on, taken, so that
    /// a later discovery of the same request (a run's) starts with none and is never tied to another's links.
    pub(crate) fn binding(&self) -> Binding {
        std::mem::take(&mut *self.listed.lock().unwrap())
    }

    /// The request's scope on the ready link of server `id`, starting or waiting for the link within the request's
    /// own deadline (S7), and on a `"parallel": false` link its turn, held until the operation ends.
    async fn prepare(
        &self,
        id: &str,
        need: u32,
    ) -> Result<(On, Option<SemaphorePermit<'_>>), SendError> {
        if self.budget.list_changed.load(Ordering::Acquire) {
            return Err(SendError::Unavailable);
        }
        if Instant::now() >= self.deadline() {
            return Err(SendError::Timeout { dispatched: false });
        }
        let ds = self.downstream;
        let link = ds.link(id).ok_or(SendError::Unavailable)?;
        let mut turn = None;
        let on = loop {
            let (state, peer, generation) = ds.ready(link, &self.budget).await?;
            let receive = self.join(&state);
            // A normal stop that came before this request joined lost nothing: the link starts again.
            if state.closed() == Some(SynthClose::Stopped) {
                continue;
            }
            let on = On {
                state,
                receive,
                peer,
                generation,
            };
            if let Some(queue) = &link.turn
                && turn.is_none()
            {
                turn = self.turn(queue, &on).await?;
                if on.state.closed() == Some(SynthClose::Stopped) {
                    continue;
                }
            }
            break on;
        };
        // The send boundary enforces the budget; this only skips a send it would withhold.
        if self.budget.room() < need {
            return Err(SendError::ResourceLimit {
                dispatched: false,
                received: false,
            });
        }
        Ok((on, turn))
    }

    /// Waits in arrival order for the one place in flight of a `"parallel": false` link. The wait ends without the
    /// place when the request may send nothing any more or the connection closed: [`Self::issue`] then refuses with
    /// nothing sent.
    async fn turn<'q>(
        &self,
        queue: &'q Semaphore,
        on: &On,
    ) -> Result<Option<SemaphorePermit<'q>>, SendError> {
        let mut moved = on.state.watch_epoch();
        let mut closed = on.state.watch_closed();
        let mut host = self.budget.host_watch();
        // Kept across wakes: the place in the queue stays.
        let mut acquire = std::pin::pin!(queue.acquire());
        loop {
            if !self.budget.owner_live() || self.budget.tripped() || on.state.closed().is_some() {
                return Ok(None);
            }
            tokio::select! {
                biased;
                () = sleep_until(self.deadline()) => return Err(SendError::Timeout { dispatched: false }),
                _ = closed.changed() => {}
                _ = moved.changed() => {}
                () = async {
                    match host.take() {
                        Some(watch) => host = Some(watch.changed().await),
                        None => std::future::pending().await,
                    }
                } => {}
                () = self.budget.wait_tripped() => {}
                permit = &mut acquire => return Ok(permit.ok()),
            }
        }
    }

    /// This request's scope on the connection of `state`, joined on its first use.
    fn join(&self, state: &Arc<SynthState>) -> Arc<RequestReceive> {
        let mut joined = self.joined.lock().unwrap();
        // The link used last stays last: [`Self::reply`] reads it.
        if let Some(at) = joined.iter().position(|(s, _)| Arc::ptr_eq(s, state)) {
            let entry = joined.remove(at);
            let receive = entry.1.clone();
            joined.push(entry);
            return receive;
        }
        let receive = state.join(&self.budget);
        joined.push((state.clone(), receive.clone()));
        receive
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
            _ = self.budget.wait_tripped() => Err(if self.budget.list_changed.load(Ordering::Relaxed) {
                SendError::MetadataChanged { dispatched: true, received: false }
            } else if self.budget.refused() {
                SendError::Denied
            } else {
                SendError::ResourceLimit { dispatched: true, received: false }
            }),
            // The remote transport ended this one operation with no reply; classify below maps it by the receipt. Its
            // scope starts no further operation ([`SynthState::issue_with`]).
            () = receipt.wait_failed() => Err(SendError::Closed),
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
    use std::rc::Rc;
    use std::sync::atomic::Ordering as AtomicOrdering;

    use tokio::time::{sleep, timeout};

    use super::*;
    use crate::job::{FakeJob, UncontainedJob};
    use crate::settings::{Mode, Registry, ServerEntry};
    use crate::spawn::testing::{Fake, Observe, fixture, install};
    use crate::spawn::{Failure, Kind, Slot, Spec, occupied, reap};

    /// The startup slot of the first effective server.
    const FIRST: Kind = Kind::Server(Slot::new(0).expect("eight server slots"));

    /// The test seam's environment: `SystemRoot` alone, no `PATH`, working directory or repository.
    fn environment() -> Environment {
        Environment {
            system_root: std::env::var_os("SystemRoot"),
            path: None,
            cwd: None,
            repository: None,
            defaults: Vec::new(),
        }
    }

    /// Registered stdio servers allowed `echo`, each started from the absolute `command` given.
    fn registration(servers: &[(&str, &std::path::Path)]) -> Registration {
        Registration::from(Registry::new(
            servers
                .iter()
                .map(|(id, command)| ServerEntry {
                    id: (*id).to_owned(),
                    transport: Transport::Stdio {
                        command: command.to_string_lossy().into_owned(),
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    allow: Some(["echo".to_owned()].into()),
                    unresolved: false,
                    keep_alive: false,
                    parallel: true,
                })
                .collect(),
        ))
    }

    /// The `synth` server registered by its absolute path.
    fn downstream(
        job: Arc<dyn JobProvider + Send + Sync>,
        command: &std::path::Path,
    ) -> Downstream {
        Downstream::new(
            registration(&[("synth", command)]),
            Principal { mode: Mode::H },
            job,
            Launch::Registry(environment()),
        )
    }

    /// server-scale S5: a background step may send at most its pages' worth, enforced at the send boundary.
    #[tokio::test]
    async fn a_collection_step_has_its_own_sends() {
        let ds = downstream(Arc::new(UncontainedJob), std::path::Path::new("synth.exe"));
        assert_eq!(ds.begin_collect(Instant::now()).budget.room(), STEP_PAGES);
    }

    /// server-scale S3, S4: a send that started (an unknown outcome included) marks the connection as called and is a
    /// use of the link unless a collection step made it; one that never started does neither; a downstream `restarted`
    /// key is presented as a forgery; a pending signal is added once.
    #[tokio::test]
    async fn the_restart_signal_rules() {
        let ds = Downstream::new(
            registration(&[("synth", std::path::Path::new(r"C:\none\s.exe"))]),
            Principal { mode: Mode::H },
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new(|_: &str| Err(io::ErrorKind::Other.into()))),
        );
        let link = &ds.links[0];
        let sent = |receipt: &Receipt, collect: bool, call: bool| {
            drop(Sent {
                link: Some(link),
                receipt,
                collect,
                call,
            });
        };
        sent(&Receipt::default(), false, true);
        assert!(!link.called.load(AtomicOrdering::SeqCst));
        assert_eq!(*link.used.lock().unwrap(), None, "no send, no use");
        sent(&Receipt::started_for_test(), true, true);
        assert!(link.called.load(AtomicOrdering::SeqCst));
        assert_eq!(*link.used.lock().unwrap(), None, "a step's send is no use");
        // With no reply the use is the send's start, not the time the operation ended.
        let receipt = Receipt::started_for_test();
        std::thread::sleep(Duration::from_millis(5));
        sent(&receipt, false, false);
        assert_eq!(*link.used.lock().unwrap(), receipt.started_at());
        let complete = |meta: Option<serde_json::Value>| {
            let mut r = CallToolResult::success(Vec::new());
            r.meta = meta.map(|m| serde_json::from_value(m).unwrap());
            Ok(CallToolResponse::Complete(r))
        };
        let meta = |out: &Result<CallToolResponse, SendError>| match out {
            Ok(CallToolResponse::Complete(r)) => {
                r.meta.clone().map(|m| serde_json::to_value(m).unwrap())
            }
            _ => panic!("complete"),
        };
        let mut forged = complete(Some(
            serde_json::json!({crate::result::RESTARTED_KEY: true}),
        ));
        restart_signal(link, &mut forged);
        assert_eq!(meta(&forged).unwrap()[crate::result::ORIGIN_KEY], "forged");
        link.restarted.store(true, AtomicOrdering::SeqCst);
        let mut first = complete(None);
        restart_signal(link, &mut first);
        assert_eq!(
            meta(&first),
            Some(serde_json::json!({crate::result::RESTARTED_KEY: true}))
        );
        let mut second = complete(None);
        restart_signal(link, &mut second);
        assert_eq!(meta(&second), None, "once, and no empty _meta added");
    }

    /// F6: the late-reply total stays 1 before, while and after a closed state with one late reply is reclaimed:
    /// `late()` reads the carried total and the retained states under the mutex the reclaim moves them under.
    #[test]
    fn the_late_total_survives_a_reclaim() {
        let ds = downstream(Arc::new(UncontainedJob), std::path::Path::new("synth.exe"));
        let link = ds.links[0].clone();
        let fresh = || {
            SynthState::for_link(
                false,
                ds.common.principal,
                ds.common.gate.clone(),
                ds.common.sent.clone(),
            )
        };
        {
            let old = fresh();
            old.late.store(1, AtomicOrdering::Relaxed);
            old.close(SynthClose::Exited);
            link.states.lock().unwrap().push(old);
            link.states.lock().unwrap().push(fresh());
        }
        assert_eq!(ds.late(), 1, "before");
        assert_eq!(ds.connection_states(), 3);
        std::thread::scope(|scope| {
            let mut states = link.states.lock().unwrap();
            let reader = scope.spawn(|| ds.late());
            // The reader waits on the mutex while the transfer and the removal happen.
            std::thread::sleep(Duration::from_millis(50));
            reclaim(&link, &mut states);
            assert_eq!(
                states.len(),
                2,
                "the closed state with a late reply is gone"
            );
            drop(states);
            assert_eq!(reader.join().unwrap(), 1, "during");
        });
        assert_eq!(ds.late(), 1, "after");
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
        let cmd = dir.join(SYNTH_EXE);
        let fake = Rc::new(Fake::new(Observe::Never));
        let installed = install(fake.clone());
        let uncontained = downstream(Arc::new(UncontainedJob), &cmd);
        let kind = |d: &Downstream| d.spawn().err().map(|e| e.kind());

        assert_eq!(kind(&uncontained), Some(io::ErrorKind::PermissionDenied));
        assert!(uncontained.links[0].child.lock().unwrap().is_none());
        assert_eq!(occupied(FIRST), Some(false));
        let wraps = fake.wraps();
        assert_eq!(
            kind(&uncontained),
            Some(io::ErrorKind::Other),
            "refused before creation"
        );
        assert_eq!(fake.wraps(), wraps);

        // Through the Host path a fresh connection is refused by the slot: ServerUnavailable, not_dispatched.
        let fresh = downstream(Arc::new(FakeJob(Ok(()))), &cmd);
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
        let core = Spec {
            exe: &cmd,
            args: &[],
            cwd: cmd.parent().unwrap(),
            system_root: None,
            env: &[],
            kill_on_drop: false,
        };
        let core_fail = crate::spawn::start(Kind::Core, &core, |_| false);
        assert_eq!(core_fail.err(), Some(Failure::Job));
        assert_eq!(
            (occupied(Kind::Core), occupied(FIRST)),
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
        assert!((occupied(Kind::Core).is_some()) && occupied(FIRST).is_some());
        drop(installed);
        reap_for_real(Kind::Core);
        reap_for_real(FIRST);

        // A caught unwind deposits the synth child, membership proven.
        let fake = Rc::new(Fake::new(Observe::Never));
        fake.panic_resume.store(true, AtomicOrdering::SeqCst);
        let installed = install(fake.clone());
        let held = downstream(Arc::new(FakeJob(Ok(()))), &cmd);
        let caught =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| held.spawn().is_err()));
        assert!(caught.is_err());
        assert_eq!((fake.terminates(), occupied(FIRST)), (1, Some(true)));
        drop(installed);
        reap_for_real(FIRST);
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
        let ds = downstream(Arc::new(FakeJob(Ok(()))), &PathBuf::new());
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let work = Work::Call {
            name: "echo".to_owned(),
            arguments: serde_json::json!({}),
        };
        let state = ds.guard();
        let receive = scope.join(&state);
        let (_, op) = state
            .issue(&receive, work, state.generation())
            .expect("a decision");
        let token = Token {
            state: &state,
            owner: &receive,
            op,
        };
        assert_eq!(receive.pending_op(), Some(token.op));
        drop(token);
        assert_eq!(receive.pending_op(), None, "retired by the drop");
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
        let ds = downstream(Arc::new(FakeJob(Ok(()))), &PathBuf::new());
        assert!(ds.exit_settled(), "no child was ever published");
        ds.links[0].exit_owed.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            ds.shutdown().await;
            assert!(!ds.exit_settled());
        }
        ds.links[0].exit_owed.store(false, Ordering::SeqCst);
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

    use crate::remote::testing::{LEARN_URL, Script, Server, answer, answer_error, scripted};
    use crate::settings::Secret;

    const ENTRY_ID: &str = "learn";

    fn learn_downstream(script: Vec<Script>) -> (Downstream, Server) {
        learn_downstream_with(
            script,
            Some(
                ["microsoft_docs_search", "microsoft_docs_fetch"]
                    .map(str::to_owned)
                    .into(),
            ),
        )
    }

    /// The Learn entry with its `allow` as given (None: omitted).
    fn learn_downstream_with(
        script: Vec<Script>,
        allow: Option<std::collections::BTreeSet<String>>,
    ) -> (Downstream, Server) {
        let (connector, server) = scripted(script);
        let principal = Principal { mode: Mode::H };
        // The Learn entry of S10, registered like any HTTP server; the connector stands in for its dial.
        let registration = Registration::from(Registry::new(vec![ServerEntry {
            id: ENTRY_ID.to_owned(),
            transport: Transport::Http {
                url: Secret::test(LEARN_URL),
                headers: Vec::new(),
            },
            allow,
            unresolved: false,
            keep_alive: false,
            parallel: true,
        }]));
        // No Job is needed: the remote variant has no child.
        let ds = Downstream::new(
            registration,
            principal,
            Arc::new(UncontainedJob),
            Launch::Remote(Box::new(move |_: &str| connector.clone())),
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
        Target::Server(ENTRY_ID.into())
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

    /// server-scale S2 (acceptance 2): HTTP links are live links: one request reaches 10 scripted HTTP peers in turn
    /// while at most 8 links are live, and the least recently used one negotiates again when it is called again.
    #[tokio::test(start_paused = true)]
    async fn http_links_hold_live_places() {
        let ids: Vec<String> = (0..10).map(|i| format!("h{i:02}")).collect();
        let call_ok = || answer(serde_json::json!({"content": [{"type": "text", "text": "ok"}]}));
        let mut connectors = std::collections::HashMap::new();
        let mut servers = std::collections::HashMap::new();
        for id in &ids {
            let (connector, server) =
                scripted(vec![discover_ok(), call_ok(), discover_ok(), call_ok()]);
            connectors.insert(id.clone(), connector);
            servers.insert(id.clone(), server);
        }
        let registration = Registration::from(Registry::new(
            ids.iter()
                .map(|id| ServerEntry {
                    id: id.clone(),
                    transport: Transport::Http {
                        url: Secret::test(&format!("https://{id}.example.invalid/mcp")),
                        headers: Vec::new(),
                    },
                    allow: None,
                    unresolved: false,
                    keep_alive: false,
                    parallel: true,
                })
                .collect(),
        ));
        let ds = Downstream::new(
            registration,
            Principal { mode: Mode::H },
            Arc::new(UncontainedJob),
            Launch::Remote(Box::new(move |id: &str| connectors[id].clone())),
        );
        let scope = ds.begin(Instant::now() + Duration::from_secs(40));
        async fn call(scope: &RequestScope<'_>, id: &str) -> bool {
            let target = Target::Tool(id.to_owned(), "echo".to_owned());
            matches!(
                scope
                    .call_tool(&target, CallToolRequestParams::new("echo".to_owned()))
                    .await,
                Ok(CallToolResponse::Complete(_))
            )
        }
        for id in &ids {
            assert!(call(&scope, id).await, "{id}");
            assert!(ds.live() <= LIVE_LINKS, "{id}: {}", ds.live());
        }
        assert!(call(&scope, "h00").await);
        assert_eq!(
            methods(&servers["h00"]),
            [
                "server/discover",
                "tools/call",
                "server/discover",
                "tools/call"
            ]
        );
        drop(scope);
        ds.shutdown().await;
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
        assert!(
            ds.links[0].child.lock().unwrap().is_none(),
            "no child slot is used"
        );
        assert_eq!(ds.closed(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_remote_call_goes_out_under_its_tool_name_and_returns_the_result() {
        let (ds, server) = learn_downstream(vec![
            discover_ok(),
            answer(serde_json::to_value(CallToolResult::success(vec![])).unwrap()),
        ]);
        let mut params = CallToolRequestParams::new("microsoft_docs_search".to_owned());
        params.arguments = serde_json::json!({"query": "System.Byte.MaxValue Field"})
            .as_object()
            .cloned();
        let scope = ds.begin(five_seconds());
        let target = Target::Tool(ENTRY_ID.into(), "microsoft_docs_search".into());
        assert!(scope.call_tool(&target, params).await.is_ok());
        assert_eq!(methods(&server), ["server/discover", "tools/call"]);
        let last = String::from_utf8_lossy(&server.log.lock().unwrap()[1]).into_owned();
        assert!(
            last.contains("Mcp-Name: microsoft_docs_search\r\n"),
            "{last}"
        );
        assert_eq!(
            scope.sent(),
            1,
            "the call; the discover is charged to no request (S7)"
        );
        assert_eq!(server.dials.load(AtomicOrdering::SeqCst), 2);
    }

    /// S6 (review F2): for an HTTP link the Gateway checks the tool-name grammar before release. With `allow`
    /// omitted, a name outside `[A-Za-z0-9_.-]{1,128}` is the same denial as an unknown or denied tool: nothing is
    /// started or sent, and the link stays open for the next valid request.
    #[tokio::test(start_paused = true)]
    async fn an_http_tool_name_outside_the_grammar_is_denied_and_the_link_stays_open() {
        let (ds, server) = learn_downstream_with(vec![discover_ok(), tools_ok()], None);
        let scope = ds.begin(five_seconds());
        for name in ["a b".to_owned(), String::new(), "a".repeat(129)] {
            let target = Target::Tool(ENTRY_ID.into(), name.clone());
            assert!(ds.common.allowed(&target), "{name:?}: allow omitted");
            let denied = scope
                .call_tool(&target, CallToolRequestParams::new(name.clone()))
                .await;
            assert_eq!(denied.unwrap_err(), SendError::Denied, "{name:?}");
        }
        assert_eq!(scope.sent(), 0, "nothing was sent");
        assert!(server.log.lock().unwrap().is_empty(), "nothing was started");
        let listed = scope.list_tools(&learn_server(), None).await.unwrap();
        assert_eq!(listed.tools.len(), 2, "the link is open");
        assert_eq!(methods(&server), ["server/discover", "tools/list"]);
        assert_eq!(ds.closed(), None);
    }

    /// P4b S1: a discover answer that is neither a modern result, a recognized modern rejection nor a legacy signal is a
    /// failed start: restartable, counted once, never a latch and never an `initialize`.
    #[tokio::test(start_paused = true)]
    async fn other_discover_answers_are_failed_starts_not_refusals() {
        let cases: Vec<(&str, Script)> = vec![
            (
                "another error code at 200",
                answer_error(
                    "200 OK",
                    serde_json::json!({"code": -32603, "message": "m"}),
                ),
            ),
            (
                "404 with -32601",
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
            assert_eq!(err, SendError::Unavailable, "{name}");
            assert_eq!(
                methods(&server),
                ["server/discover"],
                "{name}: no initialize"
            );
            assert_eq!(ds.closed(), Some(SynthClose::Exited), "{name}: restartable");
        }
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

    /// S7 for an HTTP link: a start whose `server/discover` gets no reply is a failed start, which a later request
    /// starts again; a start whose discover meets a violation closes the link for the process.
    #[tokio::test(start_paused = true)]
    async fn a_failed_discover_restarts_and_a_violating_one_does_not() {
        let (ds, server) = learn_downstream(vec![Script::Refuse, discover_ok(), tools_ok()]);
        let err = ds
            .begin(five_seconds())
            .list_tools(&learn_server(), None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "not_dispatched")
        );
        assert_eq!(ds.closed(), Some(SynthClose::Exited));
        assert!(
            ds.begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .is_ok(),
            "a later request starts the link again"
        );
        assert_eq!(ds.synth_starts(), 2);
        assert_eq!(methods(&server), ["server/discover", "tools/list"]);

        let redirect = Script::Reply(
            b"HTTP/1.1 301 Moved Permanently\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n".to_vec(),
        );
        let (ds, server) = learn_downstream(vec![redirect, discover_ok(), tools_ok()]);
        for _ in 0..2 {
            let err = ds
                .begin(five_seconds())
                .list_tools(&learn_server(), None)
                .await
                .unwrap_err();
            assert_eq!(err, SendError::Unavailable);
        }
        assert_eq!(ds.closed(), Some(SynthClose::Transport));
        assert_eq!(ds.synth_starts(), 1, "a violation never restarts");
        assert_eq!(server.dials.load(AtomicOrdering::SeqCst), 1);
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

    // ---- links, the shared budget and background start (p4-server-registry S5, S7, S11 D6) ----

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::Notify;

    /// What a scripted stdio peer does with a tools/list.
    #[derive(Clone, Copy, PartialEq)]
    enum OnList {
        Tools,
        /// A tools/list_changed notification, then the tools.
        Changed,
        /// A line that is not JSON: a framing violation.
        Garbage,
        /// The tools, then the end of its output: an exit.
        Exit,
        /// The tools with a description of 600 KiB: two such replies pass the request's 1 MiB.
        Big,
    }

    /// A stdio peer over in-memory pipes: it refuses server/discover, answers initialize with `revision` (once `gate`,
    /// if any, is released), tools/list as `on_list` says and tools/call with one text block. `seen` records every
    /// method it received, in order.
    fn stdio_peer(
        revision: &'static str,
        on_list: OnList,
        gate: Option<Arc<Notify>>,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> io::Result<Pipes> {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(theirs);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: serde_json::Value = serde_json::from_str(&line).unwrap();
                let method = m["method"].as_str().unwrap_or_default().to_owned();
                seen.lock().unwrap().push(method.clone());
                let reply = |result: serde_json::Value| {
                    serde_json::json!({"jsonrpc": "2.0", "id": m["id"], "result": result})
                        .to_string()
                };
                let tools = reply(serde_json::json!({
                    "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}));
                let out = match method.as_str() {
                    "server/discover" => vec![
                        serde_json::json!({"jsonrpc": "2.0", "id": m["id"],
                        "error": {"code": -32601, "message": "Method not found"}})
                        .to_string(),
                    ],
                    "initialize" => {
                        if let Some(gate) = &gate {
                            gate.notified().await;
                        }
                        vec![reply(serde_json::json!({"protocolVersion": revision,
                            "capabilities": {"tools": {}}, "serverInfo": {"name": "scripted", "version": "1"}}))]
                    }
                    "tools/list" => match on_list {
                        OnList::Tools | OnList::Exit => vec![tools],
                        OnList::Changed => vec![
                            serde_json::json!({"jsonrpc": "2.0",
                                "method": "notifications/tools/list_changed"})
                            .to_string(),
                            tools,
                        ],
                        OnList::Garbage => vec!["not json".to_owned()],
                        OnList::Big => vec![reply(serde_json::json!({"tools": [{"name": "echo",
                            "description": "d".repeat(600 * 1024),
                            "inputSchema": {"type": "object"}}]}))],
                    },
                    "tools/call" => vec![reply(
                        serde_json::json!({"content": [{"type": "text", "text": "echo"}]}),
                    )],
                    _ => Vec::new(),
                };
                for line in out {
                    if w.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
                if on_list == OnList::Exit && method == "tools/list" {
                    return;
                }
            }
        });
        let (r, w) = tokio::io::split(ours);
        Ok((Box::new(r), Box::new(w)))
    }

    /// Stdio servers allowed `echo` behind the in-memory pipe seam, opened per server ID by `open`.
    fn piped(
        ids: &[&str],
        open: impl Fn(&str) -> io::Result<Pipes> + Send + Sync + 'static,
    ) -> Downstream {
        let servers: Vec<(&str, &[&str])> = ids.iter().map(|id| (*id, &["echo"][..])).collect();
        Downstream::new(
            Registration::listed(&servers),
            Principal { mode: Mode::H },
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new(open)),
        )
    }

    fn server(id: &str) -> Target {
        Target::Server(id.into())
    }

    fn seen() -> Arc<Mutex<Vec<String>>> {
        Arc::default()
    }

    /// S7: the request's 32 sends are one count over every link, and the first link to trip trips the request; a later
    /// request lists the changed link again (S8).
    #[tokio::test(start_paused = true)]
    async fn two_links_share_one_budget() {
        let log = seen();
        let ds = piped(&["a", "b"], move |_| {
            stdio_peer("2025-11-25", OnList::Tools, None, log.clone())
        });
        let scope = ds.begin(five_seconds());
        for n in 0..REQUEST_MESSAGES {
            let id = if n % 2 == 0 { "a" } else { "b" };
            assert!(scope.list_tools(&server(id), None).await.is_ok(), "{n}");
        }
        assert_eq!(
            (scope.sent(), scope.owner().room()),
            (REQUEST_MESSAGES, 0),
            "one shared count over both links, negotiation charged to no request"
        );
        for id in ["a", "b"] {
            assert_eq!(
                scope.list_tools(&server(id), None).await.unwrap_err(),
                SendError::ResourceLimit {
                    dispatched: false,
                    received: false
                },
                "{id}"
            );
        }
        assert_eq!(
            ds.counters().tools_list.load(Ordering::Relaxed),
            u64::from(REQUEST_MESSAGES)
        );
        assert_eq!(ds.synth_starts(), 2);
        drop(scope);

        let log = seen();
        let ds = piped(&["a", "b"], move |id| {
            let on_list = if id == "b" {
                OnList::Changed
            } else {
                OnList::Tools
            };
            stdio_peer("2025-11-25", on_list, None, log.clone())
        });
        let scope = ds.begin(five_seconds());
        assert!(scope.list_tools(&server("a"), None).await.is_ok());
        let err = scope.list_tools(&server("b"), None).await.unwrap_err();
        assert_eq!(err.code(), "MetadataChanged", "{err:?}");
        assert_eq!(
            scope.list_tools(&server("a"), None).await.unwrap_err(),
            SendError::Unavailable,
            "the first link to trip trips the request on every link"
        );
        drop(scope);
        let later = ds.begin(five_seconds());
        assert!(later.list_tools(&server("a"), None).await.is_ok());
        assert_eq!(
            later
                .list_tools(&server("b"), None)
                .await
                .unwrap_err()
                .code(),
            "MetadataChanged",
            "the changed link stays open and lists again (S8); this peer changes its tools on every listing"
        );
        drop(later);

        // The receive cap is one count too: the byte over 1 MiB ends the request on whichever link it arrives.
        let log = seen();
        let ds = piped(&["a", "b"], move |_| {
            stdio_peer("2025-11-25", OnList::Big, None, log.clone())
        });
        let scope = ds.begin(five_seconds());
        assert!(scope.list_tools(&server("a"), None).await.is_ok());
        assert!(!scope.over_receive_cap());
        let err = scope.list_tools(&server("b"), None).await.unwrap_err();
        assert_eq!(
            err,
            SendError::ResourceLimit {
                dispatched: true,
                received: false
            }
        );
        assert!(scope.over_receive_cap());
        assert!(
            scope.list_tools(&server("a"), None).await.is_err(),
            "the request is over on every link"
        );
        drop(scope);
        for id in ["a", "b"] {
            assert!(
                ds.begin(five_seconds())
                    .list_tools(&server(id), None)
                    .await
                    .is_ok(),
                "{id}: both links keep working for a later request"
            );
        }
    }

    /// S7: a link refused at negotiation is closed for the process; the other link and its requests go on.
    #[tokio::test(start_paused = true)]
    async fn a_failed_link_latches_only_itself() {
        let log = seen();
        let ds = piped(&["a", "b"], move |id| {
            let revision = if id == "a" {
                "1999-01-01"
            } else {
                "2025-11-25"
            };
            stdio_peer(revision, OnList::Tools, None, log.clone())
        });
        for (n, first) in [(0, SendError::Protocol), (1, SendError::Unavailable)] {
            let scope = ds.begin(five_seconds());
            assert_eq!(
                scope.list_tools(&server("a"), None).await.unwrap_err(),
                first,
                "{n}"
            );
            assert!(scope.list_tools(&server("b"), None).await.is_ok(), "{n}");
        }
        assert_eq!(ds.synth_starts(), 2, "the refused link never starts again");
        assert_eq!(ds.links[0].state().closed(), Some(SynthClose::Negotiation));
        assert_eq!(ds.links[1].state().closed(), None);
    }

    /// S7: shutdown asks every link's child to end at once, closing each Job, and confirms every exit inside the
    /// stage. Two copies of the fixed synth, started in the background as registered servers.
    #[tokio::test]
    async fn shutdown_requests_every_link() {
        let root = fixture("ds-shutdown-links", r"exe\codemode-synth-server.exe");
        let cmd = root.join("exe").join(SYNTH_EXE);
        let ds = Downstream::new(
            registration(&[("a", &cmd), ("b", &cmd)]),
            Principal { mode: Mode::H },
            Arc::new(FakeJob(Ok(()))),
            Launch::Registry(environment()),
        );
        ds.start_all();
        let ready = || {
            ds.links
                .iter()
                .all(|link| matches!(*link.phase.borrow(), Phase::Ready(..)))
        };
        for _ in 0..1000 {
            if ready() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(ready(), "both links connected");
        for link in &ds.links {
            assert!(link.child.lock().unwrap().is_some(), "{}", link.id);
        }
        assert!(!ds.exit_settled(), "two children are running");
        let begun = Instant::now();
        ds.shutdown().await;
        assert!(begun.elapsed() < KILL_WAIT * 2, "{:?}", begun.elapsed());
        assert!(ds.exit_settled(), "every link's child exit was confirmed");
        for link in &ds.links {
            assert!(link.child.lock().unwrap().is_none(), "{}", link.id);
            assert_eq!(
                link.state().closed(),
                Some(SynthClose::Shutdown),
                "{}",
                link.id
            );
        }
        assert!(
            ds.begin(five_seconds())
                .list_tools(&server("a"), None)
                .await
                .is_err(),
            "nothing starts after the shutdown"
        );
        assert_eq!(ds.synth_starts(), 2);
    }

    /// S7, P4-17: the start runs in the background, charged to no request; a request that needs the starting link
    /// waits within its own deadline while the start goes on.
    #[tokio::test(start_paused = true)]
    async fn a_link_starts_in_the_background() {
        let gate = Arc::new(Notify::new());
        let log = seen();
        let (held, kept) = (gate.clone(), log.clone());
        let ds = piped(&["synth"], move |_| {
            stdio_peer(
                "2025-11-25",
                OnList::Tools,
                Some(held.clone()),
                kept.clone(),
            )
        });
        ds.start_all();
        assert!(ds.starting("synth"));
        assert_eq!(ds.synth_starts(), 1);
        let early = ds.begin(Instant::now() + Duration::from_secs(1));
        assert_eq!(
            early.list_tools(&server("synth"), None).await.unwrap_err(),
            SendError::Timeout { dispatched: false }
        );
        assert_eq!(early.sent(), 0, "the start is charged to no request");
        drop(early);
        assert!(ds.starting("synth"), "the start outlives the request");
        gate.notify_one();
        let scope = ds.begin(five_seconds());
        assert!(scope.list_tools(&server("synth"), None).await.is_ok());
        assert_eq!(scope.sent(), 1, "the request's own list alone");
        assert!(!ds.starting("synth"));
        assert_eq!(ds.synth_starts(), 1, "one start served both requests");
        assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2025_11_25));
        assert_eq!(
            *log.lock().unwrap(),
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list"
            ]
        );
    }

    /// S7: a failed start and an exit close the link until a later request starts it again, at most three starts per
    /// process; nothing is re-sent on the new connection.
    #[tokio::test(start_paused = true)]
    async fn a_link_starts_at_most_three_times() {
        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = opens.clone();
        let ds = piped(&["synth"], move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Err(io::ErrorKind::Other.into())
        });
        for n in 1..=4u64 {
            let err = ds
                .begin(five_seconds())
                .list_tools(&server("synth"), None)
                .await
                .unwrap_err();
            assert_eq!(err, SendError::Unavailable, "{n}");
            assert_eq!(ds.synth_starts(), n.min(MAX_STARTS), "{n}");
        }
        assert_eq!(opens.load(Ordering::SeqCst), 3, "never a fourth start");

        // A start timeout: the first peer never answers initialize. The request waits within its own deadline, the
        // start ends at its own bound, and a later request starts the link again.
        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (counted, log, never) = (opens.clone(), seen(), Arc::new(Notify::new()));
        let ds = piped(&["synth"], move |_| {
            let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
            stdio_peer(
                "2025-11-25",
                OnList::Tools,
                first.then(|| never.clone()),
                log.clone(),
            )
        });
        assert_eq!(
            ds.begin(five_seconds())
                .list_tools(&server("synth"), None)
                .await
                .unwrap_err(),
            SendError::Timeout { dispatched: false }
        );
        sleep(START_BOUND).await;
        assert!(!ds.starting("synth"), "the start ended at its bound");
        assert_eq!(ds.closed(), Some(SynthClose::Negotiation));
        assert!(
            ds.begin(five_seconds())
                .list_tools(&server("synth"), None)
                .await
                .is_ok(),
            "a later request starts the timed-out link again"
        );
        assert_eq!((ds.synth_starts(), opens.load(Ordering::SeqCst)), (2, 2));

        let log = seen();
        let kept = log.clone();
        let ds = piped(&["synth"], move |_| {
            stdio_peer("2025-11-25", OnList::Exit, None, kept.clone())
        });
        assert!(
            ds.begin(five_seconds())
                .list_tools(&server("synth"), None)
                .await
                .is_ok()
        );
        for _ in 0..1000 {
            if ds.closed().is_some() {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(ds.closed(), Some(SynthClose::Exited));
        assert!(
            ds.begin(five_seconds())
                .list_tools(&server("synth"), None)
                .await
                .is_ok(),
            "a later request starts the exited link again"
        );
        assert_eq!(ds.synth_starts(), 2);
        assert_eq!(
            *log.lock().unwrap(),
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list",
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list"
            ],
            "the new connection carries only the later request"
        );
    }

    /// S7: a violation or a negotiation refusal closes the link for the process; no later request starts it.
    #[tokio::test(start_paused = true)]
    async fn a_violation_never_restarts() {
        let log = seen();
        let ds = piped(&["synth"], move |_| {
            stdio_peer("2025-11-25", OnList::Garbage, None, log.clone())
        });
        let err = ds
            .begin(five_seconds())
            .list_tools(&server("synth"), None)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "ServerUnavailable", "{err:?}");
        assert!(matches!(ds.closed(), Some(SynthClose::Framing(_))));
        let log = seen();
        let refused = piped(&["synth"], move |_| {
            stdio_peer("1999-01-01", OnList::Tools, None, log.clone())
        });
        let err = refused
            .begin(five_seconds())
            .list_tools(&server("synth"), None)
            .await
            .unwrap_err();
        assert_eq!(err, SendError::Protocol);
        for ds in [&ds, &refused] {
            let again = ds
                .begin(five_seconds())
                .list_tools(&server("synth"), None)
                .await
                .unwrap_err();
            assert_eq!(again, SendError::Unavailable);
            assert_eq!(ds.synth_starts(), 1, "never started again");
        }
    }

    /// S5 revisions: a stdio link accepts every revision rmcp 3.13 defines; the older ones negotiate through the
    /// legacy adapter and list and call, a field the reply lacks staying absent. Any other revision is ProtocolError
    /// and closes the link.
    #[tokio::test(start_paused = true)]
    async fn older_stdio_revisions_negotiate() {
        for revision in ["2025-06-18", "2025-03-26", "2024-11-05"] {
            let log = seen();
            let kept = log.clone();
            let ds = piped(&["synth"], move |_| {
                stdio_peer(revision, OnList::Tools, None, kept.clone())
            });
            let scope = ds.begin(five_seconds());
            let listed = scope.list_tools(&server("synth"), None).await.unwrap();
            assert_eq!(listed.tools.len(), 1, "{revision}");
            let called = scope
                .call_tool(
                    &Target::Tool("synth".into(), "echo".into()),
                    CallToolRequestParams::new("echo".to_owned()),
                )
                .await;
            // The peer's tools/call result carries content alone (no structuredContent or resultType, which 2024-11-05
            // does not define, and no isError) and its tool no outputSchema or title: each stays absent after the
            // mapping.
            let Ok(CallToolResponse::Complete(result)) = called else {
                panic!("{revision}: {called:?}")
            };
            assert_eq!(
                (
                    &result.structured_content,
                    result.is_error,
                    &result.result_type
                ),
                (&None, None, &None),
                "{revision}"
            );
            assert!(
                listed.tools[0].output_schema.is_none() && listed.tools[0].title.is_none(),
                "{revision}"
            );
            assert_eq!(
                ds.negotiated().as_ref().map(ProtocolVersion::as_str),
                Some(revision)
            );
            assert_eq!(
                *log.lock().unwrap(),
                [
                    "server/discover",
                    "initialize",
                    "notifications/initialized",
                    "tools/list",
                    "tools/call"
                ],
                "{revision}"
            );
        }
        let log = seen();
        let ds = piped(&["synth"], move |_| {
            stdio_peer("1999-01-01", OnList::Tools, None, log.clone())
        });
        let err = ds
            .begin(five_seconds())
            .list_tools(&server("synth"), None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.code(), err.call_state()),
            ("ProtocolError", "not_dispatched")
        );
        assert_eq!(ds.closed(), Some(SynthClose::Negotiation));
        assert_eq!(ds.negotiated(), None);
    }
}

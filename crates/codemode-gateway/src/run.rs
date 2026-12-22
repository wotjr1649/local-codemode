//! m2-run-code R2, R3, R6, R8–R10: one `run_code` run relayed to the core (`codemode.exe relay`) over its stdin and
//! stdout. The Gateway starts the core, checks `hello` (pre-run), writes `run` (from its first byte the run is active),
//! answers each `tool_call` through the one Broker decision and keeps the ledger, and turns the core's `result` into the
//! R9 Host result. The Gateway defines the relay frames itself (decision 9); it depends on no core crate.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, JsonObject};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::downstream::{
    Downstream, Fate, KILL_WAIT, ReadFate, ReaderFate, RequestScope, Restart, SendError, WriterFate,
};
use crate::guard::{
    Binding, EndCause, HostWatch, Ordered, RESPONSE_CAP, Receipt, RequestBudget, Trip,
};
use crate::record::Code;
use crate::result::{self, NOT_DISPATCHED, ORIGIN_KEY, RESPONSE_RECEIVED};
use crate::server::{FLUSH_WAIT, RECORD_WAIT, Sink};
use crate::settings::{RESERVED_ID, strict_json};
use crate::spawn;
use crate::tools::{self, GET_TOOL_DEFINITION, RunArgs, SEARCH_TOOLS};

pub const CORE_EXE: &str = "codemode.exe";
pub const RELAY_VERSION: u64 = 2;
/// One relay frame, and each direction's total per run (R2).
pub const MAX_FRAME: usize = 1024 * 1024 + 64 * 1024;
/// server-scale S7: the `run` frame: code and input (bounded by the 1 MiB request input) and the largest announcement
/// a valid settings file yields (under 400 KiB).
pub const MAX_RUN_FRAME: usize = 1024 * 1024 + 576 * 1024;
pub const MAX_TOTAL: u64 = 3 * 1024 * 1024;
/// R8: preparation from T0 (`cancel{deadline}` when no `started`), execution from `started` and the backstop
/// (32 + 20 + 5 + 5 + 1 s).
pub const PREPARATION: Duration = Duration::from_secs(32);
pub const EXECUTION: Duration = Duration::from_secs(20);
pub const BACKSTOP: Duration = Duration::from_secs(63);
/// §11.8: a session end before any run byte (terminate the core, then the §10.6 shutdown) is bounded at 5 s from its
/// accepted event, the whole shutdown included (the core, synth, the final record, the final flush). The active run's
/// backstop is not borrowed for it. The same five seconds are the most the cleanup after an active run may take.
pub const PRERUN_END: Duration = Duration::from_secs(5);
/// What every stage after the core's disposition may take at its own maximum: synth's two bounded observations
/// ([`KILL_WAIT`] each), the final record and the final flush.
const AFTER_CORE: Duration = KILL_WAIT
    .saturating_mul(2)
    .saturating_add(RECORD_WAIT)
    .saturating_add(FLUSH_WAIT);
/// The part of [`PRERUN_END`] the core's exit observation may take: what is left once each later stage has kept its own
/// maximum. The core's own observer answers earlier, within [`spawn::CLEANUP_WAIT`] of the request; this is only the
/// requester's outer limit.
pub(crate) const PRERUN_CORE_WAIT: Duration = PRERUN_END.saturating_sub(AFTER_CORE);

/// The core as the Gateway holds it: its stdout and stdin, termination through its child handle, and the process's
/// own exit, which stdout EOF does not prove (R10).
pub struct Core {
    pub output: Box<dyn AsyncRead + Send + Unpin>,
    pub input: Box<dyn AsyncWrite + Send + Unpin>,
    /// Requests termination; it does not wait.
    pub terminate: Box<dyn FnMut() + Send>,
    /// Resolves with `true` once the process's exit is confirmed, `false` when the observation failed.
    pub exit: Pin<Box<dyn Future<Output = bool> + Send>>,
}

/// How the core is started: the fixed executable in the install directory, or in-memory pipes for tests (R2).
pub enum CoreLaunch {
    /// The install directory; the core is [`core_path`].
    Exe(PathBuf),
    Pipes(Box<dyn Fn() -> io::Result<Core> + Send + Sync>),
    /// A fixed unit-test panic taken at the start of a core, before any core exists and outside the order gate, so the
    /// unwind of a run task with no core can be observed without poisoning the gate.
    #[cfg(test)]
    PanicsBeforeStart,
}

/// `<install dir>\codemode.exe`, the R2 path.
pub fn core_path(install: &Path) -> PathBuf {
    install.join(CORE_EXE)
}

enum StartError {
    /// The started core is not in the Gateway's Job; it was killed.
    Job,
    Failed,
}

impl CoreLaunch {
    /// A launch that never starts a core, for sessions that run no code.
    pub fn unavailable() -> Self {
        Self::Pipes(Box::new(|| Err(io::ErrorKind::NotFound.into())))
    }

    #[cfg(test)]
    fn start(&self, downstream: &Downstream) -> Result<Core, StartError> {
        self.start_checked(
            downstream,
            &spawn::Boundary {
                order: &Mutex::new(()),
                valid: &|| true,
            },
        )
    }

    fn start_checked(
        &self,
        downstream: &Downstream,
        boundary: &spawn::Boundary<'_>,
    ) -> Result<Core, StartError> {
        let install = match self {
            #[cfg(test)]
            Self::PanicsBeforeStart => panic!("injected panic before any core exists"),
            Self::Pipes(open) => {
                let mut core = boundary
                    .enter(open)
                    .ok_or(StartError::Failed)?
                    .map_err(|_| StartError::Failed)?;
                if boundary.enter(|| ()).is_none() {
                    (core.terminate)();
                    return Err(StartError::Failed);
                }
                return Ok(core);
            }
            Self::Exe(install) => install,
        };
        if crate::doctor::check_core(install) != crate::doctor::SynthCheck::Present {
            return Err(StartError::Failed);
        }
        let exe = core_path(install);
        let system_root = std::env::var_os("SystemRoot");
        let spec = spawn::Spec {
            exe: &exe,
            args: &["relay"],
            cwd: exe.parent().unwrap_or(install),
            system_root: system_root.as_deref(),
            env: &[],
            kill_on_drop: false,
        };
        // Created suspended, resumed only after the Job check; a failed start keeps no child but the slot's.
        let spawn::Spawned {
            child,
            stdin: input,
            stdout: output,
        } = spawn::start_bound(
            spawn::Kind::Core,
            &spec,
            |h| downstream.job_holds(h),
            boundary,
        )
        .map_err(|failure| match failure {
            spawn::Failure::Job | spawn::Failure::Resume => StartError::Job,
            spawn::Failure::Failed => StartError::Failed,
        })?;
        Ok(supervised_core(child, Box::new(output), Box::new(input)))
    }
}

/// A started child as the run holds it: its observer task is spawned here and outlives whoever asked for the core.
/// The child's kind is reserved from its start (`spawn::start_bound`), so no moment between the start, this task and the
/// observed exit (or the retention of a child that never confirmed one) leaves it unowned.
fn supervised_core(
    child: impl Supervised + 'static,
    output: Box<dyn AsyncRead + Send + Unpin>,
    input: Box<dyn AsyncWrite + Send + Unpin>,
) -> Core {
    let kill = Arc::new(Notify::new());
    let (exited, exit) = oneshot::channel::<bool>();
    tokio::spawn(supervise(child, kill.clone(), exited));
    Core {
        output,
        input,
        terminate: Box::new(move || kill.notify_one()),
        // A lost observer is no proof of exit either.
        exit: Box::pin(async move { exit.await.unwrap_or(false) }),
    }
}

/// The core process as its observer task holds it; a seam for the unit tests.
trait Supervised: Send {
    /// Waits for the exit: `true` only when the exit is confirmed.
    fn wait(&mut self) -> impl Future<Output = bool> + Send;
    fn start_kill(&mut self);
    /// Hands a child whose exit was never confirmed to the core slot of its kind, which refuses every later start of
    /// that kind until a real termination is observed. Dropping the handle would close it without proving an exit.
    fn retain(self)
    where
        Self: Sized,
    {
    }
}

impl Supervised for spawn::Child {
    async fn wait(&mut self) -> bool {
        spawn::Child::wait(self).await.is_ok()
    }

    fn start_kill(&mut self) {
        spawn::Child::start_kill(self);
    }

    fn retain(self) {
        spawn::retain(spawn::Kind::Core, self);
    }
}

/// The core's observer: it owns the child, reports whether the exit is confirmed, and kills on request. A request is
/// answered by one termination request and an observation of at most `spawn::CLEANUP_WAIT`; a child whose exit is
/// still not confirmed then is retained in the core slot, so no other core starts beside it. The answer to a request
/// is sent only after that. An initial failed observation is answered at once and kills nothing (an active run's
/// backstop is not moved up), but it is not a disposition: the observer then waits for the request, which the run
/// always makes (or its drop does, see [`Reap`]), and carries out the same kill, observation and retention. Until
/// either ends it the child's kind stays reserved, whatever was answered.
async fn supervise(
    mut child: impl Supervised,
    request: Arc<Notify>,
    exited: oneshot::Sender<bool>,
) {
    let mut killed = false;
    let confirmed = tokio::select! {
        confirmed = unwind_is_failure(child.wait()) => confirmed,
        () = request.notified() => {
            killed = true;
            child.start_kill();
            observe_after_kill(&mut child).await
        }
    };
    if !confirmed && killed {
        // The slot is filled before the answer is sent: a caller that has the answer sees the next start refused.
        child.retain();
        let _ = exited.send(false);
        return;
    }
    let _ = exited.send(confirmed);
    if confirmed {
        return;
    }
    request.notified().await;
    child.start_kill();
    if !observe_after_kill(&mut child).await {
        child.retain();
    }
}

/// The one bounded observation that follows a termination request.
async fn observe_after_kill(child: &mut impl Supervised) -> bool {
    timeout(spawn::CLEANUP_WAIT, unwind_is_failure(child.wait()))
        .await
        .unwrap_or(false)
}

/// `wait` with an unwind caught as a failed observation (`false`), so the supervisor keeps the child after it.
async fn unwind_is_failure(wait: impl Future<Output = bool>) -> bool {
    let mut wait = std::pin::pin!(wait);
    std::future::poll_fn(|cx| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wait.as_mut().poll(cx)))
            .unwrap_or(std::task::Poll::Ready(false))
    })
    .await
}

/// Why the Gateway stops an active run (R10): a Host cancel, or a session-ending event (R8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    User,
    Shutdown,
}

/// The control of the one active run: its stop request and its end, and run-local diagnostics: the core's
/// `ipc_version` (R3: recorded, compared with nothing, never persisted) and the Gateway's verdict on each core frame.
pub struct RunCtl {
    order: OnceLock<Arc<Mutex<()>>>,
    /// The run's downstream scope: a stop request ends its authority at once, under the order gate.
    owner: OnceLock<Arc<RequestBudget>>,
    /// The Host guard's entry ticket of the admission this run belongs to: its scope binds to that admission alone.
    ticket: OnceLock<u64>,
    stop: watch::Sender<Option<Stop>>,
    done: watch::Sender<bool>,
    ipc_version: OnceLock<u64>,
    verdicts: Mutex<Vec<&'static str>>,
    /// The run's writer, which a stop reaches in the same order as the stop itself.
    out: OnceLock<std::sync::Weak<Out>>,
    /// The instant the first stop was accepted, under the gate: the event every later bound counts from.
    stopped: OnceLock<Instant>,
    /// T0 of the run, once it began: the active clocks count from it.
    t0: OnceLock<Instant>,
    /// When the run ended (its result, core exit or backstop): the cleanup that follows counts from it.
    completed: OnceLock<Instant>,
    /// A core exists and its independent lifecycle owner ([`backstop`]) settles this record: the run task's own end,
    /// failed or lost, no longer does.
    lifecycle: std::sync::atomic::AtomicBool,
    /// The session's record, in which each discovery of this run counts what it left out ([`Self::omitted`]).
    record: OnceLock<Arc<Sink>>,
}

impl RunCtl {
    /// Binds the run's scope, created later in its own task, to the admission this ticket names.
    pub(crate) fn bind_ticket(&self, ticket: u64) {
        let _ = self.ticket.set(ticket);
    }

    /// The session's record that this run's discoveries count in.
    pub(crate) fn record_to(&self, sink: Arc<Sink>) {
        let _ = self.record.set(sink);
    }

    /// What one discovery of this run left out (p4-server-registry S8), counted once, as a Host discovery's is.
    fn omitted(&self, omitted: &tools::Omitted) {
        if let Some(sink) = self.record.get() {
            sink.omitted(omitted);
        }
    }
}

impl Default for RunCtl {
    fn default() -> Self {
        Self {
            order: OnceLock::new(),
            owner: OnceLock::new(),
            ticket: OnceLock::new(),
            stop: watch::channel(None).0,
            done: watch::channel(false).0,
            ipc_version: OnceLock::new(),
            verdicts: Mutex::default(),
            out: OnceLock::new(),
            stopped: OnceLock::new(),
            t0: OnceLock::new(),
            completed: OnceLock::new(),
            lifecycle: std::sync::atomic::AtomicBool::new(false),
            record: OnceLock::new(),
        }
    }
}

impl RunCtl {
    /// The first stop request wins.
    pub fn stop(&self, why: Stop) {
        let _gate = self.order.get().map(|o| o.lock().unwrap());
        // The reason is the cause the guard accepted first, with its instant and phase: a later acceptance of the
        // other cause, or a watcher that looks late, does not rename the one cancel.
        let why = match self.owner.get().and_then(|owner| owner.first_cause()) {
            Some(EndCause::User) => Stop::User,
            Some(EndCause::Session) => Stop::Shutdown,
            _ => why,
        };
        let first = self.stop.send_if_modified(|s| {
            let first = s.is_none();
            if first {
                *s = Some(why);
            }
            first
        });
        if first {
            let _ = self.stopped.set(Instant::now());
            if let Some(owner) = self.owner.get() {
                owner.stop(match why {
                    Stop::User => EndCause::User,
                    Stop::Shutdown => EndCause::Session,
                });
            }
            // The gate is held: the writer sees this stop in the Host's order, before any watcher has run.
            if let Some(out) = self.out.get().and_then(std::sync::Weak::upgrade) {
                out.stopped(why);
            }
        }
    }

    pub fn ended(&self) {
        let _ = self.completed.set(Instant::now());
        self.done.send_replace(true);
    }

    /// Whether the run's end was recorded.
    pub(crate) fn is_done(&self) -> bool {
        self.completed.get().is_some()
    }

    fn own_lifecycle(&self) {
        self.lifecycle.store(true, Ordering::Release);
    }

    fn lifecycle_owned(&self) -> bool {
        self.lifecycle.load(Ordering::Acquire)
    }

    /// Waits until the run has ended (its result, core exit or the backstop).
    pub async fn finished(&self) {
        let mut done = self.done.subscribe();
        let _ = done.wait_for(|d| *d).await;
    }

    fn watch(&self) -> watch::Receiver<Option<Stop>> {
        self.stop.subscribe()
    }

    /// When the first stop was accepted.
    fn stopped_at(&self) -> Option<Instant> {
        self.stopped.get().copied()
    }

    /// The first accepted event that ended this run, with whether it found the run active: the Host guard's own
    /// acceptance of a cancel or of the session's end and this control's stop, all taken under the one order gate.
    fn first_event(&self) -> Option<(Instant, bool)> {
        self.owner.get().and_then(|owner| owner.first_end())
    }

    /// The instant that ended the run: the earliest accepted event, whatever watcher or consumer has or has not run
    /// since, else `otherwise`.
    fn event_or(&self, otherwise: Instant) -> Instant {
        let first = self.first_event().map(|(at, _)| at);
        match (first, self.stopped_at()) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b).unwrap_or(otherwise),
        }
    }

    /// The latest a session end accepted at `event` waits for this run: an active run's own backstop (it ends there
    /// itself), anything else the core's share of the five seconds from the event. Also bounds a run task that
    /// vanished without reporting its end.
    pub(crate) fn wait_bound(&self, event: Instant) -> Instant {
        match (self.first_event(), self.t0.get()) {
            (Some((_, true)), Some(t0)) => *t0 + BACKSTOP + PRERUN_CORE_WAIT,
            _ => event + PRERUN_CORE_WAIT,
        }
    }

    /// The one absolute end of the whole shutdown (this run's wait, synth, the final record, the final flush) for a
    /// session end accepted at `event`: five seconds from the event when no run was active at the first accepted
    /// event, otherwise five seconds of cleanup from the run's completion (never from before the event), and never
    /// past the original backstop plus those five seconds.
    pub(crate) fn shutdown_deadline(&self, event: Instant) -> Instant {
        match (self.first_event(), self.t0.get()) {
            (Some((_, true)), Some(t0)) => {
                let done = self.completed.get().copied().unwrap_or_else(Instant::now);
                (done.max(event) + PRERUN_END).min(*t0 + BACKSTOP + PRERUN_END)
            }
            _ => event + PRERUN_END,
        }
    }

    pub fn ipc_version(&self) -> Option<u64> {
        self.ipc_version.get().copied()
    }

    /// One entry per core frame read: `accept`, `fault` (pre-run) or `violation` (active).
    pub fn verdicts(&self) -> Vec<&'static str> {
        self.verdicts.lock().map(|v| v.clone()).unwrap_or_default()
    }

    fn verdict(&self, v: &'static str) {
        if let Ok(mut all) = self.verdicts.lock() {
            all.push(v);
        }
    }
}

/// Resolves a reader slot that never got a reader (the run returned before its core started); once the reader task
/// exists the slot belongs to it.
struct ReaderGuard(Arc<ReaderFate>);

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        if self.0.get() == ReadFate::Reserved {
            self.0.to(ReadFate::Resolved);
        }
    }
}

/// Ends a run's record when its task ends by any route (a panic, an abort), unless a core exists: then the core's
/// independent lifecycle owner settles the record, at its natural exit or its bounded termination, and a task that
/// is gone settles nothing.
pub struct SettleOnDrop(pub Arc<RunCtl>);

impl Drop for SettleOnDrop {
    fn drop(&mut self) {
        if !self.0.lifecycle_owned() {
            self.0.ended();
        }
    }
}

/// What a run needs from its session.
pub struct Env {
    pub registration: Registration,
    pub principal: Principal,
    pub downstream: Arc<Downstream>,
    pub core: Arc<CoreLaunch>,
}

/// R3, S8, S16: the explicit `allow` pairs in server-ID order, one `*` pair for each server whose `allow` is omitted,
/// then the two reserved pairs; fixed before the core starts, with no listing, start or send. The registry limits
/// (S1) keep it within the core's 4,098 pairs (server-scale S7).
pub fn announced(registration: &Registration) -> Vec<(String, String)> {
    let mut pairs = registration.pairs();
    for server in registration.registry().servers() {
        if server.allow.is_none() {
            pairs.push((server.id.clone(), "*".to_owned()));
        }
    }
    for tool in [SEARCH_TOOLS, GET_TOOL_DEFINITION] {
        pairs.push((RESERVED_ID.to_owned(), tool.to_owned()));
    }
    pairs
}

/// The `run` frame (R3): the code, the announcement and the input, if any.
fn run_request(registration: &Registration, code: String, input: Option<Value>) -> Value {
    let announced: Vec<Value> = announced(registration)
        .into_iter()
        .map(|(s, t)| json!({"server_id": s, "tool_id": t}))
        .collect();
    let mut run = json!({"type": "run", "relay_version": RELAY_VERSION, "code": code, "announced": announced});
    if let Some(input) = input {
        run["input"] = input;
    }
    run
}

fn gateway(code: Code, modern: bool) -> CallToolResult {
    let mut r = result::gateway_result(code, None);
    result::shape(&mut r, modern);
    r
}

enum Frame {
    /// A complete frame, with the decision taken at the instant it completed.
    Data(Vec<u8>, Ingress),
    /// Over the frame or direction cap: refused before allocation and decided at once; nothing more is parsed.
    Oversize(Ingress),
    /// A frame cut short (a header or body that ended early) or a read that failed: an invalid input, decided at
    /// the instant it was seen, the same way an invalid complete frame is.
    Broken(Ingress),
    /// A clean end: the stream ended exactly between two frames, observed at the instant it carries (the first
    /// instant that proves the core can send nothing more). It decides nothing and is no proof of exit.
    End(Instant),
}

/// How the core's stdout reader ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadEnd {
    /// The stream ended (cleanly, cut, failed or drained after an oversize frame): the task saw the end itself.
    Ended,
    /// The owner (the run's receiver) was gone first, so the task stopped reading. Only the task ended: this is no EOF,
    /// no completion of an adapter read that may still be in flight and no exit of the core. Those stay unknown, and the
    /// core's own supervision (its reserved kind) is what keeps them from being assumed.
    OwnerLost,
}

/// What became of the adapter read that was in flight when the owner was lost. Recorded apart from [`ReadEnd`]: the
/// task's end, the read's completion, the stream's end and the core's exit are four separate facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadSettle {
    /// The very read completed within [`READ_SETTLE`]; `ended` says whether it saw the stream's end or failed, a fact
    /// of that read alone.
    Completed { ended: bool },
    /// Still pending at the bound: nothing is known, and the adapter is let go at the bound with no claim about the
    /// stream or the core.
    Unobserved,
}

/// How long a lost owner's pending read stays observed, each run at most once: the bound of the other observations
/// that follow a loss. The settlement holds the original adapter and its one in-flight read, nothing else.
const READ_SETTLE: Duration = spawn::CLEANUP_WAIT;

type Source = Box<dyn AsyncRead + Send + Unpin>;

/// The largest single read of the core's stdout.
const CHUNK: usize = 8192;

/// One raw read of at most `want` bytes (never more than [`CHUNK`]): the only adapter operation a lost owner can
/// leave in flight. It owns its source and its buffer, so the very operation can be handed on, and it is a single
/// read, so settling it starts no further one.
async fn raw_read(mut r: Source, want: usize) -> (Source, io::Result<Vec<u8>>) {
    let mut buf = vec![0u8; want.min(CHUNK)];
    let read = r.read(&mut buf).await.map(|n| {
        buf.truncate(n);
        buf
    });
    (r, read)
}

/// Whether a raw read saw the end of the stream or failed.
fn read_ended(read: &io::Result<Vec<u8>>) -> bool {
    !matches!(read, Ok(bytes) if !bytes.is_empty())
}

/// How a fill ended short of its bytes. A clean end of the stream and a failed read are different outcomes even when
/// no byte preceded them: a clean end between frames decides nothing, while a failure is an invalid input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Short {
    /// The stream ended cleanly after this many bytes.
    End(usize),
    /// A read failed after this many bytes.
    Failed(usize),
}

/// Exactly `want` bytes through raw reads, each one raced against the owner's loss. `Err`: the stream ended or a read
/// failed, after how many bytes ([`Short`]). `None`: the owner was lost, and at most the one raw read already in
/// flight was handed on; a loss before the next raw read was ever attempted attempts nothing.
async fn fill(
    mut r: Source,
    tx: &mpsc::Sender<Frame>,
    out: &Arc<Out>,
    want: usize,
) -> Option<(Source, Result<Vec<u8>, Short>)> {
    let mut got = Vec::new();
    while got.len() < want {
        let (back, read) = owned(tx, out, raw_read(r, want - got.len()), read_ended).await?;
        r = back;
        match read {
            Ok(bytes) if !bytes.is_empty() => got.extend(bytes),
            Ok(_) => return Some((r, Err(Short::End(got.len())))),
            Err(_) => return Some((r, Err(Short::Failed(got.len())))),
        }
    }
    Some((r, Ok(got)))
}

/// One raw adapter operation as a step: whether the adapter was ever asked is told by the step's first poll, never by
/// the step merely existing, so a loss can tell an operation in flight from one that was never attempted.
struct Attempt<F> {
    step: Pin<Box<F>>,
    polled: bool,
}

impl<F: Future> Future for Attempt<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.get_mut();
        this.polled = true;
        this.step.as_mut().poll(cx)
    }
}

/// Runs one raw read against the loss of its owner, the run's receiver dropped, ordering the first attempt against
/// that loss: a loss that wins before the adapter was first polled leaves nothing in flight, so the step is dropped
/// untouched (no poll, no settlement, the slot stays `Reading` and the loss resolves it). A loss that comes after the
/// first poll leaves exactly that one read in flight. The task is then free to end, but the original source and its
/// in-flight read are not dropped with it: they go to a bounded settlement that observes whether that one read
/// completes ([`settle`]), counted from the owner's loss. A silent source that stays open cannot keep this task alive
/// past its owner, and no end of the stream is inferred from the adapter's drop.
async fn owned<T, F>(
    tx: &mpsc::Sender<Frame>,
    out: &Arc<Out>,
    step: F,
    ended: fn(&T) -> bool,
) -> Option<(Source, T)>
where
    T: Send + 'static,
    F: Future<Output = (Source, T)> + Send + 'static,
{
    let mut attempt = Attempt {
        step: Box::pin(step),
        polled: false,
    };
    tokio::select! {
        biased;
        () = tx.closed() => {
            if attempt.polled {
                let until = out.lost_at().unwrap_or_else(Instant::now) + READ_SETTLE;
                out.reader_to(ReadFate::Settling);
                settle(attempt.step, out.clone(), ended, until);
            }
            None
        }
        done = &mut attempt => Some(done),
    }
}

/// Observes the lost owner's one pending read until `until`, the absolute end carried from the loss itself whatever
/// the scheduling: completed (with what that read saw: the shared slot is then resolved) or, at the end,
/// unobserved (the slot keeps refusing). The deadline is guarded at every poll of the pending read ([`observe_until`]),
/// the first one and every resumed one: a settlement entered late, or woken at or after the bound, polls nothing, and
/// a read that became ready in the meantime is not timely.
fn settle<T, F>(step: Pin<Box<F>>, out: Arc<Out>, ended: fn(&T) -> bool, until: Instant)
where
    T: Send + 'static,
    F: Future<Output = (Source, T)> + Send + 'static,
{
    tokio::spawn(async move {
        let end = match observe_until(step, until).await {
            Some((_source, value)) => ReadSettle::Completed {
                ended: ended(&value),
            },
            None => ReadSettle::Unobserved,
        };
        out.reader_to(match end {
            ReadSettle::Completed { .. } => ReadFate::Resolved,
            ReadSettle::Unobserved => ReadFate::Unobserved,
        });
        out.reader_settled(end);
    });
}

/// Polls the original pending step until `until`, checking the absolute deadline before every poll of it, including
/// those that resume after the first. Tokio's timeout polls its inner future first on each wake, so it cannot stand for
/// this guard. A timer wake keeps a silent step observed to its end. `None`: the bound passed (the step is dropped
/// unpolled at that point and nothing is claimed about the read); `Some`: the step finished in time.
async fn observe_until<T, F>(mut step: Pin<Box<F>>, until: Instant) -> Option<(Source, T)>
where
    F: Future<Output = (Source, T)>,
{
    let mut timer = Box::pin(sleep_until(until));
    std::future::poll_fn(move |cx| {
        if Instant::now() >= until {
            return Poll::Ready(None);
        }
        if let Poll::Ready(done) = step.as_mut().poll(cx) {
            return Poll::Ready(Some(done));
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// The core's stdout: frames within the caps, checked before allocation. After a cap is crossed the rest is read and
/// dropped, so the core's exit is still seen. Every complete frame is decided here, ordered with the writer's progress
/// and the Host's own acceptance ([`Out::ingress`]); the consumer only carries the decision out. The task owns every
/// wait it makes (a header, a body, the queue, the drain after an oversize frame) against its owner's loss and
/// records how it ended ([`ReadEnd`]); the one raw read in flight at the loss is settled on its own ([`ReadSettle`])
/// and resolves the shared slot ([`ReadFate`]).
async fn read_frames(r: Source, tx: mpsc::Sender<Frame>, out: Arc<Out>) {
    out.reader_to(ReadFate::Reading);
    let end = read_owned(r, &tx, &out).await;
    out.reader_ended(end);
}

async fn read_owned(mut r: Source, tx: &mpsc::Sender<Frame>, out: &Arc<Out>) -> ReadEnd {
    let mut total: u64 = 0;
    loop {
        let Some((back, header)) = fill(r, tx, out, 4).await else {
            return ReadEnd::OwnerLost;
        };
        r = back;
        let at = Instant::now();
        let header = match header {
            Ok(bytes) => bytes,
            Err(Short::End(0)) => {
                // The end of the stream is decided here, in the Host's order, not when a consumer next looks. Only a
                // clean end with no byte at all is a clean end between frames: a cut prefix and a failed read, with or
                // without a preceding byte, take the broken-input decision below.
                let at = out.stream_end();
                let _ = tx.send(Frame::End(at)).await;
                return ReadEnd::Ended;
            }
            Err(_) => {
                let _ = tx.send(Frame::Broken(out.ingress_broken())).await;
                let _ = tx.send(Frame::End(at)).await;
                return ReadEnd::Ended;
            }
        };
        let len = header
            .iter()
            .fold(0usize, |n, b| (n << 8) | usize::from(*b));
        total += 4 + len as u64;
        if len > MAX_FRAME || total > MAX_TOTAL {
            if tx
                .send(Frame::Oversize(out.ingress_broken()))
                .await
                .is_err()
            {
                return ReadEnd::OwnerLost;
            }
            loop {
                match owned(tx, out, raw_read(r, CHUNK), read_ended).await {
                    None => return ReadEnd::OwnerLost,
                    Some((back, Ok(bytes))) if !bytes.is_empty() => r = back,
                    Some(_) => break,
                }
            }
            let _ = tx.send(Frame::End(Instant::now())).await;
            return ReadEnd::Ended;
        }
        let Some((back, body)) = fill(r, tx, out, len).await else {
            return ReadEnd::OwnerLost;
        };
        r = back;
        let Ok(body) = body else {
            // A header with no complete body is an interrupted frame, never a clean end.
            let at = Instant::now();
            let _ = tx.send(Frame::Broken(out.ingress_broken())).await;
            let _ = tx.send(Frame::End(at)).await;
            return ReadEnd::Ended;
        };
        // R6: the frame's phase, its bridge slot and every effect of an invalid or terminal frame are decided here, at
        // completion; a consumer that dequeues it later cannot make it timely or valid.
        let ingress = out.ingress(&body);
        if tx.send(Frame::Data(body, ingress)).await.is_err() {
            return ReadEnd::OwnerLost;
        }
    }
}

/// How much of the `run` frame the writer has handed off to the adapter (R6): none, a prefix (or an error, which is
/// uncertain progress and counts as active), or all of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Handoff {
    #[default]
    Zero,
    Partial,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Run,
    Result,
    Cancel,
}

/// The first decision that ends the Gateway's work submissions to the core (R6). A stop or expiry withholds all
/// work and keeps one ordered cancel after a full handoff. A violation also finishes only an already started first
/// result before its cancel. A terminal result or exit withholds everything not handed off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    Stop,
    Violation,
    Terminal,
}

/// What took the one cancel decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    User,
    Shutdown,
    Deadline,
    Violation,
}

/// What a core frame was decided to be at the instant it completed (R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// The first frame: a valid `hello` and its `ipc_version`.
    Hello(u64),
    Started,
    /// A valid call. `answer` is false when an earlier decision already ended the Gateway's work: no answer is owed.
    Call {
        answer: bool,
    },
    /// The terminal result: everything not yet handed off is withheld.
    Result,
    /// Discarded after a violation or a terminal state; true when the frame was well formed.
    Drained(bool),
    /// An invalid frame of an active run, already latched as the violation.
    Violation,
    /// An invalid frame before any run byte: the run frame is discarded for good, already latched.
    Fault,
}

/// A frame's decision and its instant. The first call's retirement was already carried out under the Host's order
/// when the decision was taken; `woken` only records that the blocked downstream writer was told afterwards.
#[derive(Clone, Copy, Debug)]
struct Ingress {
    verdict: Verdict,
    at: Instant,
    woken: bool,
}

struct Queued {
    kind: Kind,
    /// The whole wire frame: length prefix and body.
    bytes: Vec<u8>,
    /// For a prepared `tool_result` success: what goes instead if a tools change or a cap trip is accepted first.
    alt: Option<Alt>,
    /// For a `tool_result`: the receipts of its call's operations, held until the frame is written, so that a change
    /// or cap trip is still charged to the request (long-parallel-runs S3, gateway §12.9).
    _held: Vec<Arc<Receipt>>,
}

/// The classified error frame of one relayed call, built only if a tools change or a cap trip is accepted, or for a
/// discovery a connection of its own binding closes (p4-server-registry S8), before the prepared success has handed off
/// its first byte (R6). The call keeps its received state.
struct Alt {
    call_id: u64,
    tool: bool,
    owner: Arc<RequestBudget>,
    /// The connections this call's discovery listed on; empty for a tool call.
    binding: Binding,
    /// server-scale S4: the `restarted` key the prepared result carries, spent with its first byte and given back if
    /// the result is replaced or never written.
    restart: Option<Restart>,
}

impl Alt {
    fn frame(&self, trip: Trip) -> Vec<u8> {
        let code = match trip {
            Trip::MetadataChanged => Code::MetadataChanged,
            Trip::Limit => Code::ResourceLimitExceeded,
            Trip::Unavailable => Code::ServerUnavailable,
        };
        let limit = (trip == Trip::Limit).then(|| {
            if self.owner.over_cap() {
                (
                    result::DOWNSTREAM_RECEIVE_BYTES,
                    self.owner.bytes.load(Ordering::Relaxed),
                )
            } else {
                (result::DOWNSTREAM_SENDS, result::SENDS_OBSERVED)
            }
        });
        let outcome = if self.tool {
            json!({"status": RESPONSE_RECEIVED, "error": body(code, limit)})
        } else {
            let mut found = result::gateway_result(code, None);
            if let Some((kind, observed)) = limit {
                result::set_limit(&mut found, kind, observed);
            }
            response(found)
        };
        ToCore::wire(&json!({"type": "tool_result", "call_id": self.call_id, "outcome": outcome}))
    }
}

/// The outcome of a call whose result was prepared past the work deadline: `Timeout`, keeping its received state.
fn timeout_outcome(tool: bool) -> Value {
    if tool {
        json!({"status": RESPONSE_RECEIVED, "error": body(Code::Timeout, None)})
    } else {
        response(result::gateway_result(Code::Timeout, None))
    }
}

/// Whether a prepared outcome is a received result rather than an already classified error: only a result a later
/// tools change or cap trip can still replace.
fn replaceable(outcome: &Value) -> bool {
    outcome.get("status") == Some(&json!(RESPONSE_RECEIVED))
        && outcome
            .get("result")
            .is_some_and(|r| r.get("_meta").and_then(|m| m.get(ORIGIN_KEY)).is_none())
}

#[derive(Default)]
struct OutState {
    queue: VecDeque<Queued>,
    waker: Option<Waker>,
    halt: Option<Halt>,
    run: Handoff,
    /// A frame was left incomplete, or a write failed: nothing may follow it.
    broken: bool,
    /// The bridge slot: a call is outstanding until the last byte of its result is handed off.
    busy: bool,
    /// Bytes accepted for the core so far, length prefixes included, against [`MAX_TOTAL`] (R2).
    sent: u64,
    /// A valid `hello` was seen: later frames are classified.
    hello: bool,
    started: bool,
    last_call: Option<u64>,
    /// The one cancel decision was taken; the first one wins.
    decided: bool,
    violation: bool,
    /// The first decision came before any run byte: `true` for a Host stop, `false` for any other cause.
    prerun: Option<bool>,
    /// No frame may follow: the writer closes its adapter once its queue is empty.
    closing: bool,
    /// The outstanding call's downstream work was retired under the order (a violation or the terminal result).
    retired: bool,
}

/// What the writer did with one frame.
#[derive(Debug, PartialEq, Eq)]
enum Hand {
    Done,
    /// Not handed off any further (the writer's owner decided).
    Withheld,
    Failed,
}

/// The shared order between the run loop, the core's frame reader and the one writer task (R6). Every decision, adapter
/// poll and progress update happens under the run's order gate (the Host's own acceptance order) and then one short
/// state lock, in that order only; neither is held across an await.
struct Out {
    state: Mutex<OutState>,
    /// How the writer task stands: the fact the next core start and the run read. Only the writer's own end settles it.
    fate: Arc<WriterFate>,
    ctl: Arc<RunCtl>,
    t0: Instant,
    /// The Host still owns the run (its request, the session, the grant). Not the scope's own retirement.
    live: Box<dyn Fn() -> bool + Send + Sync>,
    /// Retires the outstanding call's downstream work. Called with the order gate held and proven by its argument,
    /// so it takes no gate of its own; the guard wake that follows is [`Self::wake_guard`].
    retire: Box<dyn Fn(&Ordered<'_>) + Send + Sync>,
    /// Tells the blocked downstream writer to look again; called with no gate held.
    wake_guard: Box<dyn Fn() + Send + Sync>,
    /// The Host guard's movement signals, taken by the writer to wake a parked hand-off.
    host: Mutex<Option<HostWatch>>,
    /// The run's core standing, told in the very step of the first handoff progress that the run is active.
    reap: Mutex<Option<Arc<ReapShared>>>,
    /// How the core's stdout reader ended, when it did.
    reader: Mutex<Option<ReadEnd>>,
    /// What became of the read in flight when the reader's owner was lost, once that is known.
    settle: Mutex<Option<ReadSettle>>,
    /// The shared reader slot of this core's start: resolved only by the reader's own end or the completion of the one
    /// read it left in flight, never by a task's end or an adapter's drop.
    reader_fate: Mutex<Option<Arc<ReaderFate>>>,
}

/// The state under its gate. The state lock is released before the gate.
struct Held<'a> {
    state: std::sync::MutexGuard<'a, OutState>,
    gate: Option<Ordered<'a>>,
}

impl Deref for Held<'_> {
    type Target = OutState;

    fn deref(&self) -> &OutState {
        &self.state
    }
}

impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut OutState {
        &mut self.state
    }
}

impl<'a> Held<'a> {
    /// The state and the gate that is held with it, as separate borrows.
    fn parts(&mut self) -> (&mut OutState, Option<&Ordered<'a>>) {
        (&mut *self.state, self.gate.as_ref())
    }
}

impl Out {
    fn new(ctl: Arc<RunCtl>, t0: Instant, live: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self {
            state: Mutex::new(OutState::default()),
            fate: WriterFate::new(),
            ctl,
            t0,
            live,
            retire: Box::new(|_| {}),
            wake_guard: Box::new(|| {}),
            host: Mutex::new(None),
            reap: Mutex::new(None),
            reader: Mutex::new(None),
            settle: Mutex::new(None),
            reader_fate: Mutex::new(None),
        }
    }

    /// Binds the core's standing: from the first progress of the run frame on, its owner is the independent backstop.
    fn bind_reap(&self, reap: Arc<ReapShared>) {
        *self.reap.lock().unwrap_or_else(|e| e.into_inner()) = Some(reap);
    }

    /// The run frame made its first progress (a positive handoff, or uncertain progress after a failed poll). Called
    /// with the order gate and the state lock held, in the same step that records the progress: the run's owner learns
    /// of the active phase there, not at a later dequeue.
    fn activated(&self) {
        if let Some(owner) = self.ctl.owner.get() {
            owner.note_handoff();
        }
        if let Some(reap) = self.reap.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            reap.activate();
        }
    }

    /// The core's stream ended cleanly. Before any valid first frame that ends the run, at this instant, decided under
    /// the Host's order; after one it ends nothing (the exit is observed on its own).
    fn stream_end(&self) -> Instant {
        let h = self.held();
        let at = Instant::now();
        if !h.hello
            && let Some(owner) = self.ctl.owner.get()
        {
            owner.mark_prerun_end(at, EndCause::Stream);
        }
        at
    }

    fn bind_reader(&self, fate: Arc<ReaderFate>) {
        *self.reader_fate.lock().unwrap_or_else(|e| e.into_inner()) = Some(fate);
    }

    fn reader_to(&self, next: ReadFate) {
        if let Some(fate) = self
            .reader_fate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            fate.to(next);
        }
    }

    /// The instant the run (the reader's owner) was lost, once it was.
    fn lost_at(&self) -> Option<Instant> {
        let reap = self.reap.lock().unwrap_or_else(|e| e.into_inner());
        reap.as_ref().and_then(|reap| reap.lost_at.get().copied())
    }

    fn reader_settled(&self, end: ReadSettle) {
        *self.settle.lock().unwrap_or_else(|e| e.into_inner()) = Some(end);
    }

    #[cfg(test)]
    fn read_settle(&self) -> Option<ReadSettle> {
        *self.settle.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reader_ended(&self, end: ReadEnd) {
        // The task saw the stream's end itself, or its owner was lost with no read in flight: nothing is outstanding.
        // A loss with a read in flight was moved to Settling when it was handed on, and stays there.
        let fate = self
            .reader_fate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(fate) = fate
            && (end == ReadEnd::Ended || fate.get() == ReadFate::Reading)
        {
            fate.to(ReadFate::Resolved);
        }
        *self.reader.lock().unwrap_or_else(|e| e.into_inner()) = Some(end);
    }

    #[cfg(test)]
    fn reader_end(&self) -> Option<ReadEnd> {
        *self.reader.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_retire(
        mut self,
        retire: Box<dyn Fn(&Ordered<'_>) + Send + Sync>,
        wake_guard: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        self.retire = retire;
        self.wake_guard = wake_guard;
        self
    }

    fn with_host(self, host: Option<HostWatch>) -> Self {
        *self.host.lock().unwrap_or_else(|e| e.into_inner()) = host;
        self
    }

    /// Lets the run's stop request reach this writer in its own order.
    fn attach(self: &Arc<Self>) {
        let _ = self.ctl.out.set(Arc::downgrade(self));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OutState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The gate of the run's Host request (when it has one), then the state: the order every decision takes.
    fn held(&self) -> Held<'_> {
        let gate = self.ctl.order.get().map(Ordered::take);
        Held {
            state: self.lock(),
            gate,
        }
    }

    /// The instant after which a frame of this kind is no longer handed off: the preparation deadline for `run`, the
    /// backstop for the rest.
    fn horizon(&self, kind: Kind) -> Instant {
        self.t0
            + if kind == Kind::Run {
                PREPARATION
            } else {
                BACKSTOP
            }
    }

    /// Whether a frame of this kind may take (more) bytes now. `started`: a prefix of it is already handed off. The
    /// Host's ownership, any stop and the clock are read here, under the gate, at every poll; the immutable first
    /// result of a violation is finished only while the Host still owns the run.
    fn permits(&self, s: &OutState, kind: Kind, started: bool) -> bool {
        if s.halt == Some(Halt::Terminal) {
            return false;
        }
        if kind == Kind::Cancel {
            // The cancel is owed after a full run and outlives the work deadlines, but not the one absolute bound:
            // at or after it no byte is submitted, even to an adapter that is ready.
            return s.run == Handoff::Full
                && !s.broken
                && Instant::now() < self.horizon(Kind::Cancel);
        }
        let now = Instant::now();
        if self.ctl.stop.borrow().is_some() || !(self.live)() || now >= self.horizon(kind) {
            return false;
        }
        match kind {
            Kind::Run => s.halt.is_none(),
            Kind::Result if !started => s.halt.is_none(),
            _ => matches!(s.halt, None | Some(Halt::Violation)),
        }
    }

    fn wake(waker: Option<Waker>) {
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Queues a whole wire frame, counted with its length prefix against the direction caps (R2). A frame the caps
    /// refuse is never written: it is a violation, and the cancel, if it still fits, is all that follows.
    fn enqueue(&self, kind: Kind, bytes: Vec<u8>) {
        self.enqueue_with(kind, bytes, None);
    }

    fn enqueue_with(&self, kind: Kind, bytes: Vec<u8>, alt: Option<Alt>) {
        self.enqueue_held(kind, bytes, alt, Vec::new());
    }

    fn enqueue_held(&self, kind: Kind, bytes: Vec<u8>, alt: Option<Alt>, held: Vec<Arc<Receipt>>) {
        let waker = {
            let mut h = self.held();
            let s = &mut *h;
            if s.halt.is_some() {
                return;
            }
            let len = bytes.len() as u64;
            let cap = if kind == Kind::Run {
                MAX_RUN_FRAME
            } else {
                MAX_FRAME
            };
            if len.saturating_sub(4) > cap as u64 || s.sent + len > MAX_TOTAL {
                self.violate_held(s);
            } else {
                s.sent += len;
                s.queue.push_back(Queued {
                    kind,
                    bytes,
                    alt,
                    _held: held,
                });
            }
            s.waker.take()
        };
        Self::wake(waker);
    }

    /// Records the first halt and, for a stop or violation, queues its one cancel behind what is owed when its bytes
    /// still fit the direction cap (otherwise the input is closed after what is owed). Returns whether the `run` frame
    /// was still at zero handoff at that instant: no run byte will ever go out, and the frame is dropped for good. A
    /// terminal state wins over any other and drops everything not yet started.
    fn halt_held(&self, s: &mut OutState, halt: Halt, cancel: Option<Vec<u8>>) -> bool {
        let zero = s.run == Handoff::Zero;
        match (s.halt, halt) {
            (Some(Halt::Terminal), _) => {}
            (_, Halt::Terminal) => {
                s.halt = Some(Halt::Terminal);
                s.queue.clear();
            }
            (None, _) if zero => {
                s.halt = Some(Halt::Terminal);
                s.queue.clear();
            }
            (None, _) => {
                s.halt = Some(halt);
                if let Some(bytes) = cancel {
                    let len = bytes.len() as u64;
                    if s.sent + len <= MAX_TOTAL {
                        s.sent += len;
                        s.queue.push_back(Queued {
                            kind: Kind::Cancel,
                            bytes,
                            alt: None,
                            _held: Vec::new(),
                        });
                    } else {
                        s.closing = true;
                    }
                }
            }
            (Some(_), _) => {}
        }
        zero
    }

    /// The state change a decision made, as a wake of the writer (none when nothing changed).
    fn changed(s: &mut OutState, before: (Option<Halt>, bool)) -> Option<Waker> {
        if (s.halt, s.closing) != before {
            s.waker.take()
        } else {
            None
        }
    }

    fn halt(&self, halt: Halt, cancel: Option<Vec<u8>>) -> bool {
        let (zero, waker) = {
            let mut h = self.held();
            let s = &mut *h;
            let before = (s.halt, s.closing);
            let zero = self.halt_held(s, halt, cancel);
            (zero, Self::changed(s, before))
        };
        Self::wake(waker);
        zero
    }

    /// The one cancel decision (a stop, the preparation deadline, a violation), taken once, the first wins. Before any
    /// run byte it discards the frame for good (no cancel, no Worker). True when the run ended pre-run that way.
    fn decide_held(&self, s: &mut OutState, why: Why) -> bool {
        if s.decided || s.halt == Some(Halt::Terminal) {
            return s.prerun.is_some();
        }
        s.decided = true;
        let (halt, reason) = match why {
            Why::User => (Halt::Stop, "user"),
            Why::Shutdown => (Halt::Stop, "shutdown"),
            Why::Deadline => (Halt::Stop, "deadline"),
            Why::Violation => (Halt::Violation, "violation"),
        };
        let wire = ToCore::wire(&json!({"type": "cancel", "reason": reason}));
        if self.halt_held(s, halt, Some(wire)) {
            s.prerun = Some(matches!(why, Why::User | Why::Shutdown));
        }
        s.prerun.is_some()
    }

    fn violate_held(&self, s: &mut OutState) -> bool {
        s.violation = true;
        self.decide_held(s, Why::Violation)
    }

    fn decide(&self, why: Why) -> bool {
        let (ended, waker) = {
            let mut h = self.held();
            let s = &mut *h;
            let before = (s.halt, s.closing);
            let ended = self.decide_held(s, why);
            (ended, Self::changed(s, before))
        };
        Self::wake(waker);
        ended
    }

    /// The Host's stop, called by [`RunCtl::stop`] with the run's gate already held: the same decision, in the same
    /// order, that the SDK watcher's later processing only repeats.
    fn stopped(&self, why: Stop) {
        let why = match why {
            Stop::User => Why::User,
            Stop::Shutdown => Why::Shutdown,
        };
        let waker = {
            let mut s = self.lock();
            let before = (s.halt, s.closing);
            self.decide_held(&mut s, why);
            Self::changed(&mut s, before)
        };
        Self::wake(waker);
    }

    fn prerun(&self) -> Option<bool> {
        self.lock().prerun
    }

    fn violation(&self) -> bool {
        self.lock().violation
    }

    fn halted(&self) -> bool {
        self.lock().halt.is_some()
    }

    /// Whether a frame was left incomplete or a write or flush failed: nothing more is handed off.
    fn broken(&self) -> bool {
        self.lock().broken
    }

    fn decided(&self) -> bool {
        self.lock().decided
    }

    /// The reader's decision for a complete frame at the instant it completed, ordered with the writer's progress, the
    /// Host's acceptance and every other decision: the terminal state, the violation, the slot and the first-call
    /// abandonment all take effect here. A queued frame never becomes valid through later progress.
    fn ingress(&self, body: &[u8]) -> Ingress {
        self.admit(Some(body))
    }

    /// A frame over a cap, or one that cannot be read: an invalid frame, decided the same way.
    fn ingress_broken(&self) -> Ingress {
        self.admit(None)
    }

    fn admit(&self, body: Option<&[u8]>) -> Ingress {
        let hello = body.and_then(hello_ipc_version);
        let frame = body.and_then(core_frame);
        let (ingress, waker) = {
            let mut h = self.held();
            let (s, gate) = h.parts();
            let before = (s.halt, s.closing);
            let at = Instant::now();
            // The decision and the first call's retirement are one step under the order gate.
            let (verdict, woken) = self.classify(s, gate, hello, frame);
            // An invalid frame before any run byte ends the run at its own instant, decided in this same step.
            if verdict == Verdict::Fault
                && let Some(owner) = self.ctl.owner.get()
            {
                owner.mark_prerun_end(at, EndCause::Fault);
            }
            (Ingress { verdict, at, woken }, Self::changed(s, before))
        };
        Self::wake(waker);
        // After the release: the blocked downstream writer looks at its owner's authority again.
        if ingress.woken {
            (self.wake_guard)();
        }
        ingress
    }

    /// Retires the outstanding call's downstream work in the order of the decision that is being taken, under the
    /// gate `gate` proves held. True when a retirement was carried out and the guard wake is owed after the release.
    /// An earlier accepted receipt stays; a later reply is discarded; no further work of the call is handed off.
    fn retire_first(&self, s: &mut OutState, gate: Option<&Ordered<'_>>) -> bool {
        let Some(gate) = gate else {
            return false;
        };
        if !s.busy || s.retired {
            return false;
        }
        (self.retire)(gate);
        s.retired = true;
        true
    }

    /// The verdict of a frame (or of an unreadable one) and whether the guard wake is owed.
    fn classify(
        &self,
        s: &mut OutState,
        gate: Option<&Ordered<'_>>,
        hello: Option<u64>,
        frame: Option<CoreFrame>,
    ) -> (Verdict, bool) {
        if !s.hello {
            return match hello {
                Some(version) => {
                    s.hello = true;
                    (Verdict::Hello(version), false)
                }
                None => {
                    self.violate_held(s);
                    (Verdict::Fault, false)
                }
            };
        }
        if s.halt == Some(Halt::Terminal) {
            return (Verdict::Drained(frame.is_some()), false);
        }
        match frame {
            // A terminal result is valid once the whole run frame was handed off (a rejection needs no `started`), or
            // after a violation has already been latched. Before that it is out of order: a pre-run fault at zero
            // handoff and an active violation at a prefix (the fallthrough arm below).
            Some(CoreFrame::Result(_)) if s.run == Handoff::Full || s.violation => {
                self.halt_held(s, Halt::Terminal, None);
                (Verdict::Result, self.retire_first(s, gate))
            }
            Some(_) if s.violation => (Verdict::Drained(true), false),
            Some(CoreFrame::Started)
                if !s.started && s.last_call.is_none() && s.run == Handoff::Full =>
            {
                s.started = true;
                (Verdict::Started, false)
            }
            Some(CoreFrame::ToolCall { call_id, .. })
                if s.started
                    && (s.halt.is_some() || !s.busy)
                    && s.last_call.is_none_or(|last| call_id > last) =>
            {
                s.last_call = Some(call_id);
                // After a stop, or once the writer is known broken (an incomplete frame, a failed write or flush: the
                // slot freed at the last result byte does not reopen it), a call is valid but never answered.
                let answer = s.halt.is_none() && !s.broken;
                s.busy |= answer;
                (Verdict::Call { answer }, false)
            }
            None if s.violation => (Verdict::Drained(false), false),
            _ => {
                let zero = s.run == Handoff::Zero;
                self.violate_held(s);
                let woken = self.retire_first(s, gate);
                let verdict = if zero {
                    Verdict::Fault
                } else {
                    Verdict::Violation
                };
                (verdict, woken)
            }
        }
    }

    fn poll_next(&self, cx: &mut Context<'_>) -> Poll<Option<Queued>> {
        let mut s = self.lock();
        if s.halt == Some(Halt::Terminal) {
            s.queue.clear();
            return Poll::Ready(None);
        }
        match s.queue.pop_front() {
            Some(frame) => Poll::Ready(Some(frame)),
            None if s.closing => Poll::Ready(None),
            None => {
                s.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    /// One step of handing a frame off: the check, the adapter poll and the progress update are one effect, ordered
    /// with the Host's acceptance, the stop and the clock under the run's gate.
    fn poll_hand(
        &self,
        cx: &mut Context<'_>,
        w: &mut (dyn AsyncWrite + Send + Unpin),
        frame: &mut Queued,
        off: &mut usize,
    ) -> Poll<Hand> {
        let mut h = self.held();
        let s = &mut *h;
        // Not parked until the adapter says so in this very poll.
        self.fate.park(false);
        loop {
            if *off == frame.bytes.len() {
                return Poll::Ready(Hand::Done);
            }
            if !self.permits(s, frame.kind, *off > 0) {
                // A frame without a handed-off byte is dropped for good; a prefix is never completed or followed.
                if *off > 0 {
                    s.broken = true;
                }
                return Poll::Ready(Hand::Withheld);
            }
            // A prepared success that a tools change or a cap trip beat to its first byte goes out as the classified
            // error instead (R6), decided once, here with the poll, under the same gate. After a handed-off byte it
            // is final. The replacement must fit the frame and total caps as any queued frame; otherwise it is the
            // same violation, and neither frame is written.
            // A discovery result is also replaced by the loss of its own binding, never by another call's; a delivered
            // tool result is not.
            let binding = frame
                .alt
                .as_ref()
                .filter(|a| !a.tool)
                .map_or(&[][..], |a| &a.binding[..]);
            if *off == 0
                && frame.kind == Kind::Result
                && frame.alt.is_some()
                && let Some(trip) = self
                    .ctl
                    .owner
                    .get()
                    .and_then(|owner| owner.trip_for(binding))
                && let Some(alt) = frame.alt.take()
            {
                let swapped = alt.frame(trip);
                let total =
                    (s.sent + swapped.len() as u64).saturating_sub(frame.bytes.len() as u64);
                if swapped.len().saturating_sub(4) > MAX_FRAME || total > MAX_TOTAL {
                    self.violate_held(s);
                    return Poll::Ready(Hand::Withheld);
                }
                s.sent = total;
                frame.bytes = swapped;
            }
            match Pin::new(&mut *w).poll_write(cx, &frame.bytes[*off..]) {
                Poll::Pending => {
                    s.waker = Some(cx.waker().clone());
                    self.fate.park(true);
                    return Poll::Pending;
                }
                Poll::Ready(Ok(n)) if n > 0 => {
                    *off += n;
                    // server-scale S4: the prepared result is delivered from its first byte on.
                    if let Some(restart) = frame.alt.as_ref().and_then(|a| a.restart.as_ref()) {
                        restart.delivered();
                    }
                    let whole = *off == frame.bytes.len();
                    match frame.kind {
                        Kind::Run => {
                            s.run = if whole {
                                Handoff::Full
                            } else {
                                Handoff::Partial
                            };
                            self.activated();
                        }
                        // The one-call slot is free from the last byte, not from the flush.
                        Kind::Result if whole => s.busy = false,
                        _ => {}
                    }
                }
                Poll::Ready(_) => {
                    // An error or a zero-byte completion: uncertain progress is active, and nothing may follow.
                    s.broken = true;
                    if frame.kind == Kind::Run && s.run == Handoff::Zero {
                        s.run = Handoff::Partial;
                        self.activated();
                    }
                    return Poll::Ready(Hand::Failed);
                }
            }
        }
    }

    /// The flush of accepted bytes is observed to its end (or to the one absolute bound, [`observe_flush`]). A stop
    /// wakes this poll too.
    fn poll_flush(
        &self,
        cx: &mut Context<'_>,
        w: &mut (dyn AsyncWrite + Send + Unpin),
    ) -> Poll<io::Result<()>> {
        self.lock().waker = Some(cx.waker().clone());
        self.fate.park(false);
        let polled = Pin::new(&mut *w).poll_flush(cx);
        if polled.is_pending() {
            self.fate.park(true);
        }
        polled
    }
}

/// Ends the writer's fate as `Lost` when its task is cancelled or unwinds before recording its own end: that is
/// neither a settlement nor a failure the writer observed. After a recorded end it changes nothing.
struct FateGuard(Arc<WriterFate>);

impl Drop for FateGuard {
    fn drop(&mut self) {
        self.0.end(Fate::Lost);
    }
}

type HostWait = Pin<Box<dyn Future<Output = HostWatch> + Send>>;

/// The one writer of the core's stdin: frames in order, each checked at the last point it can still be withheld
/// (R6). A frame left incomplete, a failed write or a terminal state ends it; the adapter is then dropped, a request
/// for closure that does not prove EOF. The end is recorded as the writer's fate, the settlement the next core start
/// waits on: only a writer that observed every accepted byte flushed (or accepted none) settles; a failed or unbounded
/// observation, a cancelled or unwound task never does.
async fn write_frames(adapter: Box<dyn AsyncWrite + Send + Unpin>, out: Arc<Out>) {
    // Declared first, so dropped last: the adapter is gone before any fate is final, and a task that ends without
    // recording its own end is `Lost`.
    let _lost = FateGuard(out.fate.clone());
    let mut w = adapter;
    let end = hand_off(&mut *w, &out).await;
    drop(w);
    out.fate.end(end);
}

/// The writer's work, and how it ended. Idle waiting for a frame, a blocked hand-off and each flush are all woken by
/// the run's own controls: a stop in the Host's order, a halt, the Host guard's own movement (a cancel accepted or
/// the session's end) and the frame's own clock.
async fn hand_off(w: &mut (dyn AsyncWrite + Send + Unpin), out: &Out) -> Fate {
    // Bytes the adapter accepted whose flush was not yet observed.
    let mut unflushed = false;
    let mut host: Option<HostWait> = out
        .host
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .map(|h| Box::pin(h.changed()) as HostWait);
    // Idle too is bounded by the one absolute bound: after it no frame of any kind can be handed off, so a writer that
    // is still waiting for one ends on its own and does not depend on the consumer to close it.
    while let Some(mut frame) = timeout_at(
        out.horizon(Kind::Cancel),
        std::future::poll_fn(|cx| out.poll_next(cx)),
    )
    .await
    .ok()
    .flatten()
    {
        let mut off = 0;
        let mut nap = Box::pin(sleep_until(out.horizon(frame.kind)));
        let hand = std::future::poll_fn(|cx| {
            // A blocked hand-off looks again at the frame's own deadline and at the Host's own movement.
            let _ = nap.as_mut().poll(cx);
            if let Some(wait) = host.as_mut() {
                while let Poll::Ready(next) = wait.as_mut().poll(cx) {
                    *wait = Box::pin(next.changed()) as HostWait;
                }
            }
            out.poll_hand(cx, &mut *w, &mut frame, &mut off)
        })
        .await;
        unflushed |= off > 0;
        match hand {
            Hand::Done => {}
            Hand::Withheld if off == 0 => continue,
            // A prefix is never completed or followed; what the adapter did accept is still observed below.
            Hand::Withheld => break,
            Hand::Failed => return Fate::Failed,
        }
        if let Err(fate) = observe_flush(&mut *w, out).await {
            return fate;
        }
        unflushed = false;
    }
    if unflushed && let Err(fate) = observe_flush(&mut *w, out).await {
        return fate;
    }
    Fate::Settled
}

/// Observes the flush of already accepted bytes to its end or to the one absolute bound every write of this run
/// shares (its backstop). Only already accepted I/O is observed: nothing is written, and no cancel is spliced in.
async fn observe_flush(w: &mut (dyn AsyncWrite + Send + Unpin), out: &Out) -> Result<(), Fate> {
    let flush = std::future::poll_fn(|cx| out.poll_flush(cx, &mut *w));
    match timeout_at(out.horizon(Kind::Cancel), flush).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => {
            out.lock().broken = true;
            Err(Fate::Failed)
        }
        Err(_) => {
            out.lock().broken = true;
            Err(Fate::Unobserved)
        }
    }
}

/// A valid `hello` (exactly `type`, `relay_version` 2 and an integer `ipc_version`) and its `ipc_version`, which is
/// diagnostic only and compared with nothing.
pub fn hello_ipc_version(bytes: &[u8]) -> Option<u64> {
    let Some(Value::Object(o)) = strict_json(bytes) else {
        return None;
    };
    let valid = o.len() == 3
        && o.get("type") == Some(&json!("hello"))
        && o.get("relay_version").and_then(Value::as_u64) == Some(RELAY_VERSION);
    o.get("ipc_version")
        .and_then(Value::as_u64)
        .filter(|_| valid)
}

/// A core frame after `run`; None is a violation.
#[derive(Debug, PartialEq)]
pub enum CoreFrame {
    Started,
    ToolCall {
        call_id: u64,
        server_id: String,
        tool_id: String,
        arguments: JsonObject,
    },
    Result(Value),
}

fn exactly(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k))
}

pub fn core_frame(bytes: &[u8]) -> Option<CoreFrame> {
    let Value::Object(o) = strict_json(bytes)? else {
        return None;
    };
    match o.get("type")?.as_str()? {
        "started" if o.len() == 1 => Some(CoreFrame::Started),
        "tool_call"
            if exactly(
                &o,
                &["type", "call_id", "server_id", "tool_id", "arguments"],
            ) =>
        {
            Some(CoreFrame::ToolCall {
                call_id: o["call_id"].as_u64()?,
                server_id: o["server_id"].as_str()?.to_owned(),
                tool_id: o["tool_id"].as_str()?.to_owned(),
                arguments: o["arguments"].as_object()?.clone(),
            })
        }
        "result" if exactly(&o, &["type", "execution"]) => {
            execution(&o["execution"]).then(|| CoreFrame::Result(o["execution"].clone()))
        }
        _ => None,
    }
}

// The closed R4 sets of codemode-protocol, mirrored here because the Gateway depends on no core crate (decision 9).
const CODES: [&str; 16] = [
    "UnsupportedHost",
    "MissingCapability",
    "PolicyNotEnforceable",
    "IsolationSetupFailed",
    "VerificationFailed",
    "ResourceLimitExceeded",
    "WorkerTerminated",
    "CleanupFailed",
    "AuthorizationDenied",
    "InvalidRequest",
    "UnsupportedFeature",
    "RuntimeError",
    "Timeout",
    "MetadataChanged",
    "ServerUnavailable",
    "ProtocolError",
];
const STAGES: [&str; 8] = [
    "Validated",
    "Probed",
    "Prepared",
    "Bootstrapping",
    "Ready",
    "Running",
    "Stopping",
    "Reaped",
];
const LIMIT_KINDS: [&str; 15] = [
    "argument_bytes",
    "tool_calls",
    "bridge_bytes",
    "worker_result_bytes",
    "worker_frame_bytes",
    "worker_stdout_declared_bytes",
    "worker_stdout_bytes",
    "worker_stderr_bytes",
    "code_bytes",
    "request_bytes",
    "prepare_time",
    "js_heap",
    "js_time",
    "downstream_sends",
    "downstream_receive_bytes",
];
/// The request-validation kinds, the only ones InvalidRequest carries.
const REQUEST_KINDS: [&str; 2] = ["code_bytes", "request_bytes"];
const MAX_ERROR_MESSAGE: usize = 1024;
const MAX_OBSERVED: u64 = (1 << 53) - 1;

/// R4 ErrorBody: closed code and stage, a message of at most 1 KiB, and a limit only where its code allows that kind.
fn error_body(v: &Value) -> bool {
    let Some(o) = v.as_object() else {
        return false;
    };
    let code = o
        .get("code")
        .and_then(Value::as_str)
        .filter(|c| CODES.contains(c));
    let limit = match o.get("limit") {
        None => true,
        Some(Value::Object(l)) => {
            let kind = l
                .get("kind")
                .and_then(Value::as_str)
                .filter(|k| LIMIT_KINDS.contains(k));
            exactly(l, &["kind", "observed"])
                && l.get("observed")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n <= MAX_OBSERVED)
                && kind.is_some_and(|k| match code {
                    Some("ResourceLimitExceeded") => !REQUEST_KINDS.contains(&k),
                    Some("InvalidRequest") => REQUEST_KINDS.contains(&k),
                    _ => false,
                })
        }
        Some(_) => false,
    };
    let keys = if o.contains_key("limit") { 4 } else { 3 };
    o.len() == keys
        && code.is_some()
        && o.get("stage")
            .and_then(Value::as_str)
            .is_some_and(|s| STAGES.contains(&s))
        && o.get("message")
            .and_then(Value::as_str)
            .is_some_and(|m| m.len() <= MAX_ERROR_MESSAGE)
        && limit
}

/// Standard base64 with padding.
fn is_base64(text: &str) -> bool {
    let bytes = text.as_bytes();
    let body = bytes
        .strip_suffix(b"==")
        .or_else(|| bytes.strip_suffix(b"="))
        .unwrap_or(bytes);
    bytes.len().is_multiple_of(4)
        && body
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

/// The R4 ContentBlock union, as codemode-protocol checks it: each kind's required string fields, base64 data, and an
/// embedded resource with exactly one of `text` or `blob`.
fn content_blocks(v: &Value) -> bool {
    let string = |b: &Map<String, Value>, key: &str| b.get(key).is_some_and(Value::is_string);
    v.as_array().is_some_and(|blocks| {
        blocks.iter().all(|b| {
            let Some(b) = b.as_object() else {
                return false;
            };
            match b.get("type").and_then(Value::as_str) {
                Some("text") => string(b, "text"),
                Some("image" | "audio") => {
                    string(b, "mimeType")
                        && b.get("data").and_then(Value::as_str).is_some_and(is_base64)
                }
                Some("resource_link") => string(b, "uri") && string(b, "name"),
                Some("resource") => b
                    .get("resource")
                    .and_then(Value::as_object)
                    .is_some_and(|r| {
                        let bodies: Vec<&Value> =
                            ["text", "blob"].iter().filter_map(|k| r.get(*k)).collect();
                        string(r, "uri") && bodies.len() == 1 && bodies[0].is_string()
                    }),
                _ => false,
            }
        })
    })
}

/// The deepest result the core can carry on every path it takes: the core's parser allows 32 containers per frame
/// (`MAX_DEPTH`), and the Worker's ToolResult envelope wraps the result in 3 (envelope, body, outcome), so 32 - 3.
/// The relay frame wraps it in only 2 and would pass 30; the first core-side failure is at 30. Mirrored by the core's
/// boundary test `result_depth_boundary_matches_the_gateway_validator` in `codemode-cli` `relay.rs`.
const MAX_RESULT_DEPTH: usize = 29;

/// Whether the core can carry a downstream `CallToolResult` (as `response` serializes it, `resultType` removed):
/// the core's `tool_result` member set, `content_blocks`, and `MAX_RESULT_DEPTH`.
fn carriable_result(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        o.keys().all(|k| {
            matches!(
                k.as_str(),
                "content" | "structuredContent" | "isError" | "_meta"
            )
        }) && content_blocks(o.get("content").unwrap_or(&Value::Null))
            && o.get("isError").is_none_or(Value::is_boolean)
            && o.get("_meta").is_none_or(Value::is_object)
    }) && within_depth(v, MAX_RESULT_DEPTH)
}

/// Whether containers nest at most `max` deep (the value itself counts as 1); iterative, as the core's own walk is.
fn within_depth(v: &Value, max: usize) -> bool {
    let mut stack = vec![(v, 1)];
    while let Some((value, depth)) = stack.pop() {
        match value {
            Value::Array(_) | Value::Object(_) if depth > max => return false,
            Value::Array(items) => stack.extend(items.iter().map(|c| (c, depth + 1))),
            Value::Object(members) => stack.extend(members.values().map(|c| (c, depth + 1))),
            _ => {}
        }
    }
    true
}

/// The ExecutionResult JSON of the core's `result_json`, with R4's error fields.
fn execution(v: &Value) -> bool {
    let Some(o) = v.as_object() else {
        return false;
    };
    let one_of = |key: &str, values: &[&str]| {
        o.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| values.contains(&s))
    };
    let output = match &o.get("output") {
        Some(Value::Null) => true,
        Some(Value::Object(out)) => {
            exactly(out, &["value", "content"]) && content_blocks(&out["content"])
        }
        _ => false,
    };
    let nullable_error = |e: &Value| e.is_null() || error_body(e);
    let call = |c: &Value| {
        c.as_object().is_some_and(|c| {
            exactly(c, &["call_id", "state", "rpc_error_code", "error"])
                && c["call_id"].is_u64()
                && c["state"].as_str().is_some_and(|s| {
                    [
                        "not_dispatched",
                        "dispatched",
                        "response_received",
                        "cancel_requested",
                        "outcome_unknown",
                    ]
                    .contains(&s)
                })
                && (c["rpc_error_code"].is_null() || c["rpc_error_code"].is_i64())
                && nullable_error(&c["error"])
        })
    };
    exactly(
        o,
        &["run_id", "status", "output", "error", "cleanup", "calls"],
    ) && o["run_id"].is_string()
        && one_of(
            "status",
            &["completed", "rejected", "cancelled", "timed_out", "failed"],
        )
        && one_of("cleanup", &["verified", "failed", "unknown"])
        && output
        && nullable_error(&o["error"])
        && o["calls"].as_array().is_some_and(|c| c.iter().all(call))
}

fn body(code: Code, limit: Option<(&str, u64)>) -> Value {
    let mut b =
        json!({"code": result::name(code), "stage": "Running", "message": result::message(code)});
    if let Some((kind, observed)) = limit {
        b["limit"] = json!({"kind": kind, "observed": observed});
    }
    b
}

fn response(mut r: CallToolResult) -> Value {
    r.result_type = None;
    json!({"status": RESPONSE_RECEIVED, "result": r})
}

/// R6 tool call outcomes on the Worker path, and the call's §10.8 state.
fn tool_outcome(
    reply: Result<CallToolResponse, SendError>,
    scope: &RequestScope<'_>,
) -> (Value, &'static str) {
    let received = |code| json!({"status": RESPONSE_RECEIVED, "error": body(code, None)});
    match reply {
        Ok(CallToolResponse::Complete(r))
            if r.meta.as_ref().is_some_and(|m| m.contains_key(ORIGIN_KEY)) =>
        {
            (received(Code::ProtocolError), RESPONSE_RECEIVED)
        }
        // R2 (L1): a reply the core cannot carry is this call's UnsupportedFeature; the run continues.
        Ok(CallToolResponse::Complete(r)) => {
            let out = response(r);
            if carriable_result(&out["result"]) {
                (out, RESPONSE_RECEIVED)
            } else {
                (received(Code::UnsupportedFeature), RESPONSE_RECEIVED)
            }
        }
        Ok(_) | Err(SendError::Unsupported) => {
            (received(Code::UnsupportedFeature), RESPONSE_RECEIVED)
        }
        Err(SendError::Rpc(e)) => (
            json!({"status": RESPONSE_RECEIVED,
                "rpc_error": {"code": e.code.0, "message": result::DOWNSTREAM_ERROR}}),
            RESPONSE_RECEIVED,
        ),
        Err(e) => {
            let state = e.call_state();
            let limit = result::send_limit(&e, scope);
            // server-scale S3: the IPC's closed error set has no Busy; a capacity refusal is ServerUnavailable here.
            let code = match e {
                SendError::Busy => Code::ServerUnavailable,
                _ => result::send_code(&e),
            };
            (json!({"status": state, "error": body(code, limit)}), state)
        }
    }
}

/// R6: one relayed `tool_call`: the outcome for the core and, for a tool route, the call's §10.8 state.
#[allow(clippy::too_many_arguments)]
async fn dispatch(
    env: &Env,
    ctl: &RunCtl,
    scope: &RequestScope<'_>,
    server_id: String,
    tool_id: String,
    arguments: JsonObject,
    modern: bool,
    id: &Value,
) -> (Value, Option<&'static str>) {
    let denied =
        || json!({"status": NOT_DISPATCHED, "error": body(Code::AuthorizationDenied, None)});
    if server_id == RESERVED_ID {
        let outcome = match tool_id.as_str() {
            SEARCH_TOOLS | GET_TOOL_DEFINITION => {
                let (out, omitted) = tools::discovery(
                    &env.registration,
                    &env.principal,
                    scope,
                    &tool_id,
                    &arguments,
                    modern,
                    id,
                )
                .await;
                ctl.omitted(&omitted);
                response(out)
            }
            _ => denied(),
        };
        return (outcome, None);
    }
    let target = Target::Tool(server_id, tool_id.clone());
    if decide(&env.registration, &env.principal, &target) != Decision::Allow {
        return (denied(), Some(NOT_DISPATCHED));
    }
    let mut call = CallToolRequestParams::new(tool_id);
    call.arguments = Some(arguments);
    let (outcome, state) = tool_outcome(scope.call_tool(&target, call).await, scope);
    (outcome, Some(state))
}

// Test-only capture of each ledger insertion of the run loop on the current thread: the call id, the entry as
// inserted and whether the guard's receipt held a reply. Nothing reads it in production (it is compiled out).
#[cfg(test)]
thread_local! {
    static SETTLED: std::cell::RefCell<Vec<(u64, Value, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

// Test-only snapshot of the run loop's own ledger as it stood when the loop ended and nothing could settle another
// call. It is a passive copy for the stop controls; nothing reads it in production (it is compiled out).
#[cfg(test)]
thread_local! {
    static LEDGER_END: std::cell::RefCell<Option<BTreeMap<u64, Value>>> =
        const { std::cell::RefCell::new(None) };
}

/// A relayed call from its dispatch on: its ledger identity and the send counters at its start, kept outside the
/// call's future so that every end of the call, abandonment included, settles its ledger entry (R6).
struct Open {
    call_id: u64,
    /// The server it names: a `restarted` key its result took is spent only by that result's delivery (S4).
    server: String,
    tool: bool,
    entry: Value,
    lists: u64,
    calls: u64,
    /// The guard's receipt for exactly this call, bound before its decision is issued: it keeps what the guard
    /// accepted when the call's future is dropped, and decides the state of an abandoned call.
    receipt: Arc<Receipt>,
}

impl Open {
    fn new(
        env: &Env,
        scope: &RequestScope<'_>,
        call_id: u64,
        server_id: &str,
        tool_id: &str,
    ) -> Self {
        let counters = env.downstream.counters();
        let tool = server_id != RESERVED_ID;
        Self {
            call_id,
            server: server_id.to_owned(),
            tool,
            entry: json!({
                "route": if tool { "tool" } else { "discovery" },
                "server_id": server_id,
                "tool_id": tool_id,
            }),
            lists: counters.tools_list.load(Ordering::Relaxed),
            calls: counters.tools_call.load(Ordering::Relaxed),
            receipt: scope.relay(),
        }
    }

    /// The ledger entry with the sends made since dispatch. A tool call without a state was abandoned: its own
    /// receipt decides it: a complete reply the guard accepted is `response_received`, after a send started it is
    /// otherwise `outcome_unknown` (never retried or completed for the core), before one `not_dispatched`.
    fn settle(self, env: &Env, state: Option<&'static str>, ledger: &mut BTreeMap<u64, Value>) {
        let counters = env.downstream.counters();
        let tool_sends = counters.tools_call.load(Ordering::Relaxed) - self.calls;
        let mut entry = self.entry;
        entry["metadata_sends"] = json!(counters.tools_list.load(Ordering::Relaxed) - self.lists);
        entry["tool_sends"] = json!(tool_sends);
        let state = state.or_else(|| self.tool.then(|| self.receipt.state()));
        if let Some(state) = state {
            entry["downstream_state"] = json!(state);
        }
        #[cfg(test)]
        SETTLED.with(|s| {
            s.borrow_mut()
                .push((self.call_id, entry.clone(), self.receipt.reply().is_some()));
        });
        ledger.insert(self.call_id, entry);
    }
}

/// The Gateway's writes to the core. Every frame, the cancel and all length prefixes included, is counted against the
/// frame and direction caps where it is queued ([`Out`]), and the one cancel is decided at most once. Writes are queued
/// for the one writer task and never awaited, so a core that stops reading cannot hold the run past its backstop; the
/// direction cap bounds the queue. Whether a queued frame is ever handed off is the writer's decision at the last point
/// it can still be withheld.
struct ToCore {
    out: Arc<Out>,
}

impl ToCore {
    fn wire(frame: &Value) -> Vec<u8> {
        let body = serde_json::to_vec(frame).unwrap_or_default();
        let mut wire = (body.len() as u32).to_be_bytes().to_vec();
        wire.extend_from_slice(&body);
        wire
    }

    fn send(&mut self, kind: Kind, frame: Value) {
        self.out.enqueue(kind, Self::wire(&frame));
    }

    /// A `tool_result` that a tools change or cap trip accepted before its first byte replaces with `alt`.
    fn send_replaceable(&mut self, frame: Value, alt: Option<Alt>, held: Vec<Arc<Receipt>>) {
        self.out
            .enqueue_held(Kind::Result, Self::wire(&frame), alt, held);
    }

    /// The one cancel, ordered behind a full handoff. True when no `run` byte was ever handed off: the frame is then
    /// discarded for good and the caller ends the run pre-run (no cancel goes out).
    fn cancel(&mut self, why: Why) -> bool {
        self.out.decide(why)
    }

    /// The run is over: nothing not yet handed off goes out, and the writer closes its adapter after what it owes.
    fn close(&mut self) {
        self.out.halt(Halt::Terminal, None);
    }
}

impl Drop for ToCore {
    /// A run future that is dropped (an abort, a session end) leaves no writer waiting for frames that never come.
    fn drop(&mut self) {
        self.close();
    }
}

enum End {
    Result(Value),
    /// Stdout EOF and process exit, both seen, without a result.
    Exit,
    Backstop,
}

type Pending<'a> = Pin<Box<dyn Future<Output = (Value, Option<&'static str>)> + Send + 'a>>;

/// Drops an in-flight call (its downstream cancel goes out on drop, §10.8) and settles its ledger entry. The call's
/// scope loses its authority first, ordered with the guard's acceptance and handoff: no queued or pending line of
/// it is handed off and no later reply is accepted, before the SDK future goes away.
fn abandon(
    env: &Env,
    scope: &RequestScope<'_>,
    pending: &mut Option<(Open, Pending<'_>)>,
    ledger: &mut BTreeMap<u64, Value>,
) {
    if let Some((open, call)) = pending.take() {
        scope.abandon();
        drop(call);
        open.settle(env, None, ledger);
    }
}

/// One run from T0 to its Host result (R2, R3, R8, R9). `ctl` carries Host cancel and session end; the result is shaped
/// for the Host revision and is discarded by the caller when no request is answered.
pub async fn run(
    env: Env,
    args: RunArgs,
    modern: bool,
    id: Value,
    ctl: Arc<RunCtl>,
) -> CallToolResult {
    let t0 = Instant::now();
    let _ = ctl.t0.set(t0);
    if decide(&env.registration, &env.principal, &Target::Run) != Decision::Allow {
        return gateway(Code::AuthorizationDenied, modern);
    }
    if !env.downstream.job_in_place() {
        return gateway(Code::PolicyNotEnforceable, modern);
    }
    let mut stop = ctl.watch();
    // R6: no other core starts until the earlier core writer positively settled. A writer that is idle or about to
    // take its next step is waited for as an event (it ends, or parks inside adapter I/O), bounded by this run's own
    // stop and preparation deadline; one parked in I/O, failed, unobserved or lost is never waited for: that writer
    // may still hold pending bytes, and nothing accumulates behind it.
    if let Some(earlier) = env.downstream.core_writer() {
        if earlier.get() == Fate::Running {
            tokio::select! {
                biased;
                () = async { let _ = stop.wait_for(Option::is_some).await; } => {
                    return gateway(Code::Cancelled, modern);
                }
                _ = sleep_until(t0 + PREPARATION) => {}
                _ = earlier.quiet() => {}
            }
        }
        if earlier.get() != Fate::Settled {
            return gateway(Code::VerificationFailed, modern);
        }
    }
    // One reader slot for the core's stdout, acquired atomically before anything is launched: an earlier reader that is
    // not positively resolved (lost, failed or unobserved I/O, or one still reading) refuses this start.
    let Some(reader) = env.downstream.acquire_reader() else {
        return gateway(Code::VerificationFailed, modern);
    };
    let _reader = ReaderGuard(reader.clone());
    let scope = match ctl.ticket.get() {
        Some(ticket) => env.downstream.begin_for(t0 + BACKSTOP, *ticket),
        None => env.downstream.begin(t0 + BACKSTOP),
    };
    let run_frame = run_request(&env.registration, args.code, args.input);
    if ctl.order.set(scope.owner().order.clone()).is_err()
        || ctl.owner.set(scope.owner().clone()).is_err()
    {
        return gateway(Code::VerificationFailed, modern);
    }
    let out = {
        let owner = scope.owner().clone();
        let registration = env.registration.clone();
        let principal = env.principal;
        let retired = scope.owner().clone();
        let host = scope.owner().host_watch();
        let (retiring, waking) = (env.downstream.clone(), env.downstream.clone());
        Arc::new(
            Out::new(
                ctl.clone(),
                t0,
                Box::new(move || {
                    owner.host_live()
                        && decide(&registration, &principal, &Target::Run) == Decision::Allow
                }),
            )
            .with_retire(
                Box::new(move |held| {
                    let _ = retiring.retire_owner(&retired, held);
                }),
                Box::new(move || waking.wake_guard()),
            )
            .with_host(host),
        )
    };
    out.attach();
    out.bind_reader(reader);
    let mut core = {
        let valid = || {
            scope.owner().owner_live()
                && ctl.stop.borrow().is_none()
                && Instant::now() < t0 + PREPARATION
                && decide(&env.registration, &env.principal, &Target::Run) == Decision::Allow
        };
        let boundary = spawn::Boundary {
            order: &scope.owner().order,
            valid: &valid,
        };
        match env.core.start_checked(&env.downstream, &boundary) {
            Ok(core) => core,
            Err(StartError::Job) => return gateway(Code::PolicyNotEnforceable, modern),
            Err(StartError::Failed) => {
                // The boundary also refuses on the Host's own stop, or on a cancel or session end the guard accepted
                // before the handler relayed it to `ctl.stop`: those are `Cancelled`, like the other stop paths.
                let stopped = ctl.stop.borrow().is_some()
                    || matches!(
                        ctl.owner.get().and_then(|o| o.first_cause()),
                        Some(EndCause::User | EndCause::Session)
                    );
                let code = if stopped {
                    Code::Cancelled
                } else {
                    Code::VerificationFailed
                };
                return gateway(code, modern);
            }
        }
    };
    let (frames_tx, mut from_core) = mpsc::channel(1);
    // The slot moves to reading in the same step as the reader's creation, before the task is first polled.
    out.reader_to(ReadFate::Reading);
    tokio::spawn(read_frames(core.output, frames_tx, out.clone()));

    // The one termination request of this core, made by the run itself or, before any run byte, by its drop. From the
    // run frame's first progress on, the independent backstop owns the original deadline.
    // The core's exit observation belongs to its own task, which outlives the run: the run reads the answer from it,
    // and so does the independent lifecycle owner after the run is lost.
    let exit_answer = own_exit(&mut core.exit);
    ctl.own_lifecycle();
    let settled = ctl.clone();
    let mut reap = Reap::new(
        core.terminate,
        t0 + BACKSTOP,
        exit_answer,
        Box::new(move || settled.ended()),
    );
    out.bind_reap(reap.shared.clone());

    // Pre-run (R3): any fault terminates the core at once; no Worker can exist yet.
    let hello = tokio::select! {
        biased;
        () = async { let _ = stop.wait_for(Option::is_some).await; } => {
            let event = ctl.event_or(Instant::now());
            terminate_prerun(event, &mut reap, &mut core.exit, false).await;
            return gateway(Code::Cancelled, modern);
        }
        _ = sleep_until(t0 + PREPARATION) => None,
        frame = from_core.recv() => frame,
    };
    let ipc_version = match &hello {
        Some(Frame::Data(_, ingress)) => match ingress.verdict {
            Verdict::Hello(version) => Some(version),
            _ => None,
        },
        _ => None,
    };
    if matches!(
        hello,
        Some(Frame::Data(..) | Frame::Oversize(_) | Frame::Broken(_))
    ) {
        ctl.verdict(if ipc_version.is_some() {
            "accept"
        } else {
            "fault"
        });
    }
    let Some(ipc_version) = ipc_version else {
        // The faulty frame's own arrival, the end of the stream at the instant it was seen, or the preparation deadline
        // when nothing came; an earlier accepted stop or Host event is the event instead.
        let event = match &hello {
            Some(Frame::Data(_, i) | Frame::Oversize(i) | Frame::Broken(i)) => i.at,
            Some(Frame::End(at)) => *at,
            None => t0 + PREPARATION,
        };
        let event = ctl.event_or(event).min(event);
        terminate_prerun(event, &mut reap, &mut core.exit, false).await;
        return gateway(Code::VerificationFailed, modern);
    };
    let _ = ctl.ipc_version.set(ipc_version);

    // Active from the first byte of run: a Worker may exist from here on.
    env.downstream.hold_core_writer(out.fate.clone());
    tokio::spawn(write_frames(core.input, out.clone()));
    let mut to_core = ToCore { out: out.clone() };
    to_core.send(Kind::Run, run_frame);
    let mut ledger: BTreeMap<u64, Value> = BTreeMap::new();
    let mut started: Option<Instant> = None;
    let mut pending: Option<(Open, Pending<'_>)> = None;
    let mut stop_seen = false;
    // `observed`: the exit observation finished; `exited`: it confirmed exit.
    let (mut eof, mut observed, mut exited) = (false, false, false);
    let end = loop {
        let prepare =
            (started.is_none() && !out.decided() && !out.halted()).then_some(t0 + PREPARATION);
        tokio::select! {
            biased;
            _ = sleep_until(t0 + BACKSTOP) => break End::Backstop,
            why = async { stop.wait_for(Option::is_some).await.ok().and_then(|w| *w) }, if !stop_seen => {
                stop_seen = true;
                abandon(&env, &scope, &mut pending, &mut ledger);
                if let Some(why) = why {
                    // R6: the stop was already decided in the Host's own order (`RunCtl::stop`); a stop that won before
                    // the first run byte discarded the frame for good and ends the run pre-run (no cancel, termination
                    // at once); after it the cancel follows a full handoff.
                    let why = match why {
                        Stop::User => Why::User,
                        Stop::Shutdown => Why::Shutdown,
                    };
                    if to_core.cancel(why) {
                        let event = ctl.event_or(Instant::now());
                        return end_prerun(&out, &mut reap, &mut core.exit, observed, event, modern).await;
                    }
                }
            }
            _ = sleep_until(prepare.unwrap_or(t0)), if prepare.is_some() => {
                if to_core.cancel(Why::Deadline) {
                    return end_prerun(&out, &mut reap, &mut core.exit, observed, t0 + PREPARATION, modern).await;
                }
            }
            (outcome, state) = async { pending.as_mut().map(|(_, f)| f).unwrap().await }, if pending.is_some() => {
                if let Some((open, _)) = pending.take() {
                    let call_id = open.call_id;
                    // The work deadline governs preparation, even for work that never waited (below a tools change
                    // and a cap trip, which `expired` leaves to the writer).
                    let outcome = if replaceable(&outcome) && scope.owner().expired() {
                        timeout_outcome(open.tool)
                    } else {
                        outcome
                    };
                    // A key the outcome no longer carries goes back to its link when this handle drops.
                    let restart = scope.take_restart(&open.server).filter(|_| {
                        outcome["result"]["_meta"].get(crate::result::RESTARTED_KEY).is_some()
                    });
                    // Taken for every call, so that each discovery is bound to the connections it listed on alone.
                    let binding = scope.binding();
                    let alt = replaceable(&outcome).then(|| Alt {
                        call_id,
                        tool: open.tool,
                        owner: scope.owner().clone(),
                        binding,
                        restart,
                    });
                    open.settle(&env, state, &mut ledger);
                    to_core.send_replaceable(
                        json!({"type": "tool_result", "call_id": call_id, "outcome": outcome}),
                        alt,
                        scope.owner().take_held(),
                    );
                }
            }
            frame = from_core.recv(), if !eof => {
                let (bytes, ingress) = match frame {
                    None | Some(Frame::End(_)) => {
                        eof = true;
                        if exited {
                            break End::Exit;
                        }
                        continue;
                    }
                    Some(Frame::Oversize(ingress) | Frame::Broken(ingress)) => (Vec::new(), ingress),
                    Some(Frame::Data(bytes, ingress)) => (bytes, ingress),
                };
                // Every effect of the frame was decided when it completed (`read_frames`); this only carries it out.
                match ingress.verdict {
                    Verdict::Result => {
                        ctl.verdict("accept");
                        if let Some(CoreFrame::Result(execution)) = core_frame(&bytes) {
                            break End::Result(execution);
                        }
                    }
                    Verdict::Started => {
                        started = Some(ingress.at);
                        scope.narrow(ingress.at + EXECUTION);
                        ctl.verdict("accept");
                    }
                    Verdict::Call { answer } => {
                        // A call the core sent before it saw the cancel is not answered; the core abandons it.
                        if answer
                            && !out.halted()
                            && !out.broken()
                            && let Some(CoreFrame::ToolCall { call_id, server_id, tool_id, arguments }) =
                                core_frame(&bytes)
                        {
                            let open = Open::new(&env, &scope, call_id, &server_id, &tool_id);
                            let call = dispatch(&env, &ctl, &scope, server_id, tool_id, arguments, modern, &id);
                            pending = Some((open, Box::pin(call)));
                        }
                        ctl.verdict("accept");
                    }
                    Verdict::Drained(well_formed) => {
                        ctl.verdict(if well_formed { "accept" } else { "violation" });
                    }
                    // R6: a frame before any run byte is a pre-run fault (the core is terminated at once and no run
                    // byte, cancel or Worker follows); after a first byte it violates an active run.
                    Verdict::Fault => {
                        ctl.verdict("fault");
                        return end_prerun(&out, &mut reap, &mut core.exit, observed, ingress.at, modern).await;
                    }
                    Verdict::Violation | Verdict::Hello(_) => {
                        ctl.verdict("violation");
                        abandon(&env, &scope, &mut pending, &mut ledger);
                    }
                }
            }
            confirmed = &mut core.exit, if !observed => {
                observed = true;
                exited = confirmed;
                if confirmed {
                    reap.confirmed();
                }
                if exited && eof {
                    break End::Exit;
                }
            }
        }
    };
    abandon(&env, &scope, &mut pending, &mut ledger);
    #[cfg(test)]
    LEDGER_END.with(|l| *l.borrow_mut() = Some(ledger.clone()));
    // Closing the core's stdin. The process is supervised until it exits (a result or stdout EOF is no proof); at the
    // backstop it is terminated (R8, R10).
    to_core.close();
    let violation = out.violation();
    let exited = if observed {
        exited
    } else {
        timeout_at(t0 + BACKSTOP, &mut core.exit)
            .await
            .unwrap_or(false)
    };
    if exited {
        reap.confirmed();
    } else {
        // An unproven exit (no exit yet, or a failed observation) is terminated at the original deadline, not before.
        // The core's observer task keeps the child reserved from its start, so the kind stays refused meanwhile.
        sleep_until(t0 + BACKSTOP).await;
        reap.request();
    }
    match end {
        End::Backstop => gateway(Code::CleanupFailed, modern),
        End::Result(execution) if !exited => {
            failure(Code::CleanupFailed, run_object(&execution, &ledger), modern)
        }
        End::Result(execution) if violation => failure(
            Code::VerificationFailed,
            run_object(&execution, &ledger),
            modern,
        ),
        _ if violation => gateway(Code::VerificationFailed, modern),
        End::Exit => gateway(Code::CleanupFailed, modern),
        End::Result(execution) => present(&execution, &ledger, modern, &id),
    }
}

/// Moves the core's exit observation into a task of its own and leaves `exit` reading the answer from it. The answer
/// is `Some(true)` only for a confirmed exit; an observer that is lost answers nothing, which the reader takes as
/// unconfirmed.
fn own_exit(
    exit: &mut Pin<Box<dyn Future<Output = bool> + Send>>,
) -> watch::Receiver<Option<bool>> {
    let observation = std::mem::replace(exit, Box::pin(std::future::pending()));
    let (seen, answer) = watch::channel(None);
    tokio::spawn(async move {
        let confirmed = observation.await;
        seen.send_replace(Some(confirmed));
    });
    let mut reading = answer.clone();
    *exit = Box::pin(async move { exit_seen(&mut reading).await.unwrap_or(false) });
    answer
}

/// Where a core stands for its run's lifetime: before any run byte (a termination is immediate), after the run frame's
/// first progress (the original backstop is what ends it) or past its one termination request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Prerun,
    Active,
    Done,
}

/// The core's termination request and standing, shared by the run and by the independent owner of its backstop.
struct ReapShared {
    terminate: Mutex<Box<dyn FnMut() + Send>>,
    standing: watch::Sender<Standing>,
    /// The run's own end (its drop, by whatever route): from here nobody else settles its record.
    lost: watch::Sender<bool>,
    /// The instant of that end, the origin of every bound that counts from the owner's loss.
    lost_at: OnceLock<Instant>,
    /// Settles the run's record once the core reached its disposition and the run is gone.
    settled: Box<dyn Fn() + Send + Sync>,
}

impl ReapShared {
    /// The one termination request of this core, made at most once. True when this call made it.
    fn request(&self) -> bool {
        let first = self.standing.send_if_modified(|s| {
            let first = *s != Standing::Done;
            *s = Standing::Done;
            first
        });
        if first {
            let mut terminate = self.terminate.lock().unwrap_or_else(|e| e.into_inner());
            (*terminate)();
        }
        first
    }

    /// The exit was observed: nothing is left to request.
    fn confirmed(&self) {
        self.standing.send_replace(Standing::Done);
    }

    /// The run frame made progress: from here the core's end is the original backstop's, not an immediate request.
    fn activate(&self) {
        self.standing.send_if_modified(|s| {
            let moved = *s == Standing::Prerun;
            if moved {
                *s = Standing::Active;
            }
            moved
        });
    }

    fn standing(&self) -> Standing {
        *self.standing.borrow()
    }
}

/// The independent owner of the original backstop (R8). From the run frame's first progress on it holds the core's
/// termination at `deadline`, whether or not the run that started the core still exists: a requester lost in the
/// active phase ends nothing early (the core is neither killed on its observer's failed answer nor on the loss), and
/// the core's supervisor, which outlives the run, then observes, retains what it could not confirm and keeps the kind
/// reserved. It ends with the standing: a request, or a confirmed exit.
async fn backstop(
    reap: Arc<ReapShared>,
    deadline: Instant,
    mut exit: watch::Receiver<Option<bool>>,
) {
    let mut standing = reap.standing.subscribe();
    let Ok(now) = standing
        .wait_for(|s| *s != Standing::Prerun)
        .await
        .map(|s| *s)
    else {
        return;
    };
    if now != Standing::Done {
        tokio::select! {
            () = sleep_until(deadline) => {
                reap.request();
            }
            // A natural exit confirmed by the observer the run does not own: nothing is left to request. A failed
            // observation is no exit and moves nothing.
            () = async {
                if exit_seen(&mut exit).await == Some(true) {
                    reap.confirmed();
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            // Only the fact is awaited: no guard on the standing is held beyond it.
            () = async { let _ = standing.wait_for(|s| *s == Standing::Done).await.map(|s| *s); } => {}
        }
    }
    // The disposition is the observer's own answer: a confirmed exit or, after the one request, its bounded
    // observation (and retention of what it could not confirm). It is waited for no longer than that.
    let _ = timeout(spawn::CLEANUP_WAIT * 2, exit_seen(&mut exit)).await;
    // Only a run that is gone leaves nobody to settle its record.
    let _ = reap.lost.subscribe().wait_for(|lost| *lost).await;
    (reap.settled)();
}

/// What the core's exit observer answered, once it did: `Some(true)` only for a confirmed exit.
async fn exit_seen(exit: &mut watch::Receiver<Option<bool>>) -> Option<bool> {
    let seen = exit.wait_for(Option::is_some).await.map(|seen| *seen);
    seen.ok().flatten()
}

/// The run's one termination request for its core, made at most once. A run that is dropped before any run byte (an
/// abandoned requester, from before hello to a run frame still at zero handoff) still makes it, so no child is left
/// waiting for a request nobody can send; the core's own observer task, which outlives the run, then kills it, observes
/// the exit once within its bound and retains a child it could not confirm. A run dropped after the run frame's first
/// progress makes none: the independent [`backstop`] already owns the original deadline. A confirmed exit needs no
/// request.
struct Reap {
    shared: Arc<ReapShared>,
}

impl Reap {
    fn new(
        terminate: Box<dyn FnMut() + Send>,
        deadline: Instant,
        exit: watch::Receiver<Option<bool>>,
        settled: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Arc::new(ReapShared {
            terminate: Mutex::new(terminate),
            standing: watch::channel(Standing::Prerun).0,
            lost: watch::channel(false).0,
            lost_at: OnceLock::new(),
            settled,
        });
        tokio::spawn(backstop(shared.clone(), deadline, exit));
        Self { shared }
    }

    fn request(&mut self) {
        self.shared.request();
    }

    /// The exit was observed: nothing is left to request.
    fn confirmed(&mut self) {
        self.shared.confirmed();
    }
}

impl Drop for Reap {
    fn drop(&mut self) {
        // The writer was closed before this (`ToCore` is declared after it): at zero handoff no run byte can follow,
        // and a standing that is already active was set in the step of that progress.
        if self.shared.standing() == Standing::Prerun {
            self.shared.request();
        }
        let _ = self.shared.lost_at.set(Instant::now());
        self.shared.lost.send_replace(true);
    }
}

/// Terminates a core that never received a run byte: one termination request, then its exit observed for at most
/// [`PRERUN_CORE_WAIT`] from `event`, the instant that ended the run (the accepted stop, the preparation deadline, the
/// ingress of the faulty frame), not from the moment this is polled. The core's observer answers within its own
/// narrower bound and retains a child whose exit it could not confirm (its kind stays reserved from the start), so a
/// late or failed answer releases nothing. A request alone proves nothing.
async fn terminate_prerun(
    event: Instant,
    reap: &mut Reap,
    exit: &mut Pin<Box<dyn Future<Output = bool> + Send>>,
    observed: bool,
) {
    reap.request();
    // An observation that already finished is never polled again.
    if !observed && timeout_at(event + PRERUN_CORE_WAIT, exit).await == Ok(true) {
        reap.confirmed();
    }
}

/// A decision at zero handoff ends the run before any Worker can exist: the frame is already discarded for good, the
/// core is terminated at once and no cancel goes out. A Host stop is `Cancelled`, any other cause a failed verification.
async fn end_prerun(
    out: &Out,
    reap: &mut Reap,
    exit: &mut Pin<Box<dyn Future<Output = bool> + Send>>,
    observed: bool,
    event: Instant,
    modern: bool,
) -> CallToolResult {
    terminate_prerun(event, reap, exit, observed).await;
    let code = if out.prerun() == Some(true) {
        Code::Cancelled
    } else {
        Code::VerificationFailed
    };
    gateway(code, modern)
}

/// R9 `run`: `{run_id, status, cleanup, error?, calls}`, each call merged with its ledger entry (route `none` and no
/// sends for a call the core refused).
fn run_object(execution: &Value, ledger: &BTreeMap<u64, Value>) -> Value {
    let calls: Vec<Value> = execution["calls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let mut call = json!({"call_id": c["call_id"], "state": c["state"]});
            for key in ["rpc_error_code", "error"] {
                if !c[key].is_null() {
                    call[key] = c[key].clone();
                }
            }
            let entry = c["call_id"]
                .as_u64()
                .and_then(|id| ledger.get(&id))
                .cloned()
                .unwrap_or_else(|| json!({"route": "none", "metadata_sends": 0, "tool_sends": 0}));
            if let (Value::Object(call), Value::Object(entry)) = (&mut call, entry) {
                call.extend(entry);
            }
            call
        })
        .collect();
    let mut run = json!({
        "run_id": execution["run_id"],
        "status": execution["status"],
        "cleanup": execution["cleanup"],
        "calls": calls,
    });
    if !execution["error"].is_null() {
        run["error"] = execution["error"].clone();
    }
    run
}

/// The text block of a failed run (spec J11): the code's fixed message, then the core's error and the cleanup state as
/// received, one line each. Each value is untrusted text: sanitized, and newlines and Unicode line separators become
/// spaces so no value adds or imitates a line.
fn failure_text(code: Code, run: &Value) -> String {
    let line = |v: &Value| {
        tools::sanitize(v.as_str().unwrap_or_default()).replace(['\n', '\u{2028}', '\u{2029}'], " ")
    };
    let mut text = result::message(code).to_owned();
    let error = &run["error"];
    if error.is_object() {
        text.push_str(&format!(
            "\nerror: {} at {}",
            line(&error["code"]),
            line(&error["stage"])
        ));
        let message = line(&error["message"]);
        if !message.is_empty() {
            text.push_str(&format!(": {message}"));
        }
    }
    text.push_str(&format!("\ncleanup: {}", line(&run["cleanup"])));
    text
}

/// The failure form: `isError`, the J11 text block, `{"codemode": {"error", "run"}}` and no output.
fn failure(code: Code, run: Value, modern: bool) -> CallToolResult {
    let mut r = gateway(code, modern);
    r.content = vec![rmcp::model::ContentBlock::text(failure_text(code, &run))];
    if let Some(Value::Object(codemode)) = r
        .structured_content
        .as_mut()
        .and_then(|s| s.get_mut("codemode"))
    {
        codemode.insert("run".into(), run);
    }
    r
}

/// R9 Host result of a core `result`.
pub fn present(
    execution: &Value,
    ledger: &BTreeMap<u64, Value>,
    modern: bool,
    id: &Value,
) -> CallToolResult {
    let run = run_object(execution, ledger);
    let status = execution["status"].as_str().unwrap_or_default();
    let verified = execution["cleanup"] == "verified";
    let mut out = if status == "completed" && verified && execution["output"].is_object() {
        let value = execution["output"]["value"].clone();
        let content = match execution["output"]["content"].as_array() {
            Some(blocks) if !blocks.is_empty() => Value::Array(blocks.clone()),
            _ => json!([{"type": "text", "text": value.to_string()}]),
        };
        let wire = json!({
            "content": content,
            "structuredContent": {"value": value, "codemode": {"run": run.clone()}},
            "_meta": {ORIGIN_KEY: "gateway"},
        });
        match serde_json::from_value::<CallToolResult>(wire) {
            Ok(mut r) => {
                result::shape(&mut r, modern);
                r
            }
            Err(_) => failure(Code::VerificationFailed, run.clone(), modern),
        }
    } else {
        let named = execution["error"]["code"]
            .as_str()
            .and_then(Code::from_name);
        let code = named.unwrap_or(match status {
            "timed_out" => Code::Timeout,
            "cancelled" => Code::Cancelled,
            "completed" => Code::CleanupFailed,
            _ => Code::VerificationFailed,
        });
        failure(code, run.clone(), modern)
    };
    let observed = result::wire_len(id, &out);
    if observed > RESPONSE_CAP {
        let observed = observed as u64;
        let code = Code::ResourceLimitExceeded;
        out = failure(code, run, modern);
        result::set_limit(&mut out, result::HOST_RESPONSE_BYTES, observed);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// J11: a failed run's text block is the fixed message, the core's error line and the cleanup line, one line each;
    /// the rest of the result is unchanged.
    #[test]
    fn failure_text_carries_the_core_error() {
        let text = |r: &CallToolResult| {
            let blocks = serde_json::to_value(&r.content).unwrap();
            assert_eq!(blocks.as_array().unwrap().len(), 1, "one block");
            blocks[0]["text"].as_str().unwrap().to_owned()
        };
        let failed = |error: Value, cleanup: &str| {
            let mut execution = json!({
                "run_id": "0123456789abcdef0123456789abcdef",
                "status": "failed",
                "output": null,
                "cleanup": cleanup,
                "calls": [],
            });
            if !error.is_null() {
                execution["error"] = error;
            }
            execution
        };
        let present = |execution: &Value| present(execution, &BTreeMap::new(), false, &json!(1));
        let fixed = result::message(Code::RuntimeError);
        let error = |message: Value| json!({"code": "RuntimeError", "stage": "Running", "message": message});

        // A Worker exception text, and a fixed core literal.
        let r = present(&failed(
            error(json!("TypeError: x is not a function")),
            "verified",
        ));
        assert_eq!(
            text(&r),
            format!(
                "{fixed}\nerror: RuntimeError at Running: TypeError: x is not a function\ncleanup: verified"
            )
        );
        let literal =
            json!({"code": "RuntimeError", "stage": "Running", "message": "result not encodable"});
        assert_eq!(
            text(&present(&failed(literal, "verified"))),
            format!(
                "{fixed}\nerror: RuntimeError at Running: result not encodable\ncleanup: verified"
            )
        );
        // No error (a timed-out run) leaves the error line out; an empty or absent message leaves its part out.
        let mut timed_out = failed(Value::Null, "verified");
        timed_out["status"] = json!("timed_out");
        assert_eq!(
            text(&present(&timed_out)),
            format!("{}\ncleanup: verified", result::message(Code::Timeout))
        );
        for message in [json!(""), Value::Null] {
            assert_eq!(
                text(&present(&failed(error(message), "unknown"))),
                format!("{fixed}\nerror: RuntimeError at Running\ncleanup: unknown")
            );
        }
        // Control characters go; a newline and the Unicode line separators become spaces: one line each.
        let r = present(&failed(
            error(json!("a\nb\u{2028}c\u{2029}d\u{1}e\r\tf")),
            "verified",
        ));
        assert_eq!(
            text(&r),
            format!("{fixed}\nerror: RuntimeError at Running: a b c def\ncleanup: verified")
        );
        // Over 1 KiB: cut with the marker.
        let long = text(&present(&failed(
            error(json!("é".repeat(5000))),
            "verified",
        )));
        let line = long.lines().nth(1).unwrap();
        let cut = line
            .strip_prefix("error: RuntimeError at Running: ")
            .unwrap();
        assert_eq!(cut.chars().count(), tools::TEXT_CHARS);
        assert!(cut.ends_with(tools::TRUNCATED));
        // Where the Gateway overrides the core's verdict, the first line is the Gateway's and the rest the core's.
        let run = json!({"status": "completed", "cleanup": "verified",
            "error": {"code": "RuntimeError", "stage": "Running", "message": "m"}});
        for code in [
            Code::CleanupFailed,
            Code::VerificationFailed,
            Code::ResourceLimitExceeded,
        ] {
            let r = failure(code, run.clone(), false);
            assert_eq!(
                text(&r),
                format!(
                    "{}\nerror: RuntimeError at Running: m\ncleanup: verified",
                    result::message(code)
                )
            );
        }
        // structuredContent keeps the core's message exactly, and nothing else of the result changes.
        let raw = "x\ny\u{1}";
        let r = present(&failed(error(json!(raw)), "verified"));
        let structured = r.structured_content.as_ref().unwrap();
        assert_eq!(structured["codemode"]["run"]["error"]["message"], raw);
        assert_eq!(structured["codemode"]["error"], "RuntimeError");
        assert_eq!(r.is_error, Some(true));
        assert!(r.meta.as_ref().unwrap().contains_key(ORIGIN_KEY));
        // A Gateway-owned result with no run object keeps its fixed text, and a completed run is unchanged.
        assert_eq!(
            text(&gateway(Code::Busy, false)),
            result::message(Code::Busy)
        );
        let done = json!({"run_id": "0123456789abcdef0123456789abcdef", "status": "completed",
            "output": {"value": 2, "content": []}, "cleanup": "verified", "calls": []});
        let r = present(&done);
        assert_eq!(r.is_error, None);
        assert_eq!(text(&r), "2");
    }

    /// The work deadline governs preparation: a prepared result found past it is a Timeout that keeps the received
    /// state, unless a tools change or a cap trip (which rank above it) already applies.
    #[tokio::test(start_paused = true)]
    async fn a_result_prepared_past_the_work_deadline_is_a_timeout_that_keeps_the_receipt() {
        let owner =
            crate::guard::SynthState::new().begin_request(Instant::now() + Duration::from_secs(5));
        assert!(!owner.expired());
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(owner.expired());
        for (tool, key) in [(true, "error"), (false, "result")] {
            let outcome = timeout_outcome(tool);
            assert_eq!(outcome["status"], json!(RESPONSE_RECEIVED));
            assert!(
                outcome.get(key).is_some() && outcome.to_string().contains("Timeout"),
                "{outcome}"
            );
        }
        owner.list_changed.store(true, Ordering::SeqCst);
        assert!(!owner.expired(), "a tools change outranks the work timeout");
    }

    #[test]
    fn only_a_received_result_the_gateway_did_not_classify_can_be_replaced() {
        let received = |body: Value| json!({"status": RESPONSE_RECEIVED, "result": body});
        let classified = received(json!({"_meta": {ORIGIN_KEY: "gateway"}}));
        let refused = json!({"status": RESPONSE_RECEIVED, "error": {"code": "Timeout"}});
        assert_eq!(
            [
                replaceable(&received(json!({"content": []}))),
                replaceable(&classified),
                replaceable(&refused),
                replaceable(&json!({"status": NOT_DISPATCHED})),
            ],
            [true, false, false, false]
        );
    }

    #[tokio::test]
    async fn a_trip_frame_keeps_the_received_state_and_names_the_classified_code() {
        let owner = crate::guard::SynthState::new()
            .begin_request(Instant::now() + Duration::from_secs(60))
            .budget()
            .clone();
        for (tool, key) in [(true, "error"), (false, "result")] {
            let alt = Alt {
                call_id: 7,
                tool,
                owner: owner.clone(),
                binding: Vec::new(),
                restart: None,
            };
            let frame = alt.frame(crate::guard::Trip::MetadataChanged);
            let value: Value = serde_json::from_slice(&frame[4..]).unwrap();
            assert_eq!(value["call_id"], json!(7));
            assert_eq!(value["outcome"]["status"], json!(RESPONSE_RECEIVED));
            assert!(value["outcome"].get(key).is_some(), "{tool}: {value}");
            assert!(
                value["outcome"].to_string().contains("MetadataChanged"),
                "{tool}: {value}"
            );
        }
    }

    /// A child whose exit observation fails; it counts the kills that reach it.
    struct Unobservable(Arc<std::sync::atomic::AtomicU32>);

    impl Supervised for Unobservable {
        async fn wait(&mut self) -> bool {
            false
        }

        fn start_kill(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A child whose exit observation unwinds (as a tokio wait can panic); it counts the kills that reach it.
    struct Unwinding(Arc<std::sync::atomic::AtomicU32>);

    impl Supervised for Unwinding {
        async fn wait(&mut self) -> bool {
            panic!("synthetic wait panic")
        }

        fn start_kill(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Review RR2-C4, RR3: after a failed exit observation, a returned failure or an unwind, the observer keeps the
    /// child, reports no exit, does not kill for that alone, and a later termination request still reaches it.
    #[tokio::test]
    async fn termination_reaches_the_child_after_a_failed_observation() {
        let kills = Arc::new(std::sync::atomic::AtomicU32::new(0));
        failed_observation(Unobservable(kills.clone()), &kills).await;
        let kills = Arc::new(std::sync::atomic::AtomicU32::new(0));
        failed_observation(Unwinding(kills.clone()), &kills).await;
    }

    async fn failed_observation(
        child: impl Supervised + 'static,
        kills: &std::sync::atomic::AtomicU32,
    ) {
        let request = Arc::new(Notify::new());
        let (exited, exit) = oneshot::channel();
        tokio::spawn(supervise(child, request.clone(), exited));
        assert_eq!(exit.await, Ok(false));
        assert_eq!(
            kills.load(Ordering::SeqCst),
            0,
            "no kill for a failed observation alone"
        );
        request.notify_one();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(kills.load(Ordering::SeqCst), 1);
    }

    pub(super) fn core_downstream(
        job: Arc<dyn crate::job::JobProvider + Send + Sync>,
    ) -> Downstream {
        use crate::settings::Mode;
        Downstream::new(
            Registration::default(),
            Principal { mode: Mode::H },
            job,
            crate::downstream::Launch::Pipes(Box::new(|_: &str| {
                Err(io::ErrorKind::Unsupported.into())
            })),
        )
    }

    /// The caller's mapping of `CoreLaunch::start`: Job and resume failures are `Job`, anything else and an occupied
    /// slot are `Failed`.
    fn start_kind(launch: &CoreLaunch, downstream: &Downstream) -> &'static str {
        match launch.start(downstream) {
            Ok(_) => "started",
            Err(StartError::Job) => "job",
            Err(StartError::Failed) => "failed",
        }
    }

    /// AC-4, core caller: a failed start maps as before, the unreaped child stays in the core slot (membership
    /// classified by whether the Job check passed), every later core start is refused before creation with
    /// `Failed` (VerificationFailed), another observation or termination failure and a reap that times out leave it in
    /// place, a caught unwind deposits it, and only a real termination observed signaled empties the slot.
    #[test]
    fn the_core_caller_keeps_an_unreaped_start_failure_in_its_slot() {
        use crate::job::{FakeJob, UncontainedJob};
        use crate::spawn::testing::{Fake, Observe, fixture, install};
        use crate::spawn::{Kind, occupied, reap};
        use std::rc::Rc;

        let root = fixture("run-core-slot", "codemode.exe");
        let launch = CoreLaunch::Exe(root.to_path_buf());
        let (held, uncontained) = (
            core_downstream(Arc::new(FakeJob(Ok(())))),
            core_downstream(Arc::new(UncontainedJob)),
        );
        let reap_for_real = || {
            reap(Duration::from_secs(5));
            assert_eq!(
                occupied(Kind::Core),
                None,
                "only a real termination observed signaled empties the slot"
            );
        };

        // A refused check whose exit is not observed: Job, the child in its slot, not proven.
        let fake = Rc::new(Fake::new(Observe::Never));
        let installed = install(fake.clone());
        assert_eq!(start_kind(&launch, &uncontained), "job");
        assert_eq!(occupied(Kind::Core), Some(false));
        // Later starts are refused before anything is created, even with a Job that would hold the child.
        let wraps = fake.wraps();
        assert_eq!(start_kind(&launch, &held), "failed");
        assert_eq!(start_kind(&launch, &uncontained), "failed");
        assert_eq!(fake.wraps(), wraps, "nothing was created");
        // Another failed observation and a reap that times out leave it in place.
        reap(Duration::from_millis(50));
        reap(Duration::from_millis(50));
        assert_eq!(occupied(Kind::Core), Some(false));
        drop(installed);
        reap_for_real();

        // A failure of the wrapper step before the check: not proven, mapped to Failed.
        let fake = Rc::new(Fake {
            fail_wrap: true,
            ..Fake::new(Observe::Never)
        });
        let installed = install(fake.clone());
        assert_eq!(start_kind(&launch, &held), "failed");
        assert_eq!(occupied(Kind::Core), Some(false));
        drop(installed);
        reap_for_real();

        // A failed resume after a passing check: Job, membership proven.
        let fake = Rc::new(Fake {
            fail_resume: true,
            ..Fake::new(Observe::Never)
        });
        let installed = install(fake.clone());
        assert_eq!(start_kind(&launch, &held), "job");
        assert_eq!(occupied(Kind::Core), Some(true));
        drop(installed);
        reap_for_real();

        // A caught unwind deposits the child too.
        let fake = Rc::new(Fake::new(Observe::Never));
        fake.panic_resume
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let installed = install(fake.clone());
        let caught =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| start_kind(&launch, &held)));
        assert!(caught.is_err());
        assert_eq!((fake.terminates(), occupied(Kind::Core)), (1, Some(true)));
        drop(installed);
        reap_for_real();
    }

    /// `containers` arrays nested around one scalar.
    fn nested(containers: usize) -> Value {
        (0..containers).fold(json!(0), |v, _| Value::Array(vec![v]))
    }

    /// Releases a value without recursion: dropping a deeply nested `Value` recurses once per level.
    fn dismantle(v: Value) {
        let mut stack = vec![v];
        while let Some(mut value) = stack.pop() {
            match &mut value {
                Value::Array(items) => stack.append(items),
                Value::Object(members) => {
                    stack.extend(std::mem::take(members).into_iter().map(|(_, c)| c));
                }
                _ => {}
            }
        }
    }

    /// R2 (L1): the validator is a pure mirror of the core's `tool_result` parser over raw JSON, unknown top-level
    /// member included (rmcp's typed result cannot produce one on the integration path).
    #[test]
    fn the_result_validator_mirrors_the_core_parser() {
        let ok = [
            json!({"content": []}),
            json!({"content": [{"type": "text", "text": "t"}], "structuredContent": null, "isError": false, "_meta": {}}),
            json!({"content": [{"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "audio", "data": "QQ==", "mimeType": "audio/wav"}]}),
            json!({"content": [], "structuredContent": nested(28)}),
        ];
        for v in &ok {
            assert!(carriable_result(v), "{v}");
        }
        let bad = [
            json!([]),
            json!({}),
            json!({"content": [], "extra": 1}),
            json!({"content": [], "resultType": "complete"}),
            json!({"content": {}}),
            json!({"content": [], "isError": "no"}),
            json!({"content": [], "_meta": []}),
            json!({"content": [{"type": "image", "data": "not base64!", "mimeType": "image/png"}]}),
            json!({"content": [{"type": "audio", "data": "AAA", "mimeType": "audio/wav"}]}),
            json!({"content": [{"type": "resource", "resource": {"uri": "u", "text": "t", "blob": "b"}}]}),
            json!({"content": [{"type": "unknown"}]}),
        ];
        for v in &bad {
            assert!(!carriable_result(v), "{v}");
        }
    }

    /// R2 (L1): the bound is 29 containers with the result object as 1; the walk is iterative, so a nesting far past
    /// the stack's reach is only refused. The core side is `result_depth_boundary_matches_the_gateway_validator`.
    #[test]
    fn the_result_validator_bounds_depth_at_29() {
        // Built by hand: `json!` serializes its operands recursively.
        let at = |containers| {
            let mut o = Map::new();
            o.insert("content".into(), json!([]));
            o.insert("structuredContent".into(), nested(containers));
            Value::Object(o)
        };
        assert!(carriable_result(&at(28)), "depth 29");
        assert!(!carriable_result(&at(29)), "depth 30");
        // Far past any recursion limit; evaluated and released iteratively before asserting, so a failure cannot
        // drop it recursively.
        let deepest = at(100_000);
        let carried = carriable_result(&deepest);
        dismantle(deepest);
        assert!(!carried);
        let wide: Vec<Value> = (0..1000).map(|_| nested(5)).collect();
        assert!(carriable_result(
            &json!({"content": [], "structuredContent": wide})
        ));
    }

    /// R2 (L1): the walk counts containers only (scalars, empty, mixed and wide shapes).
    #[test]
    fn the_depth_walk_counts_containers_only() {
        let arr = |v: Value| Value::Array(vec![v]);
        let obj = |v: Value| Value::Object(Map::from_iter([("k".to_string(), v)]));
        for s in [json!(null), json!(true), json!(1), json!("s")] {
            assert!(within_depth(&s, 0), "a scalar is no container");
            assert!(
                within_depth(&arr(s.clone()), 1),
                "a scalar leaf adds no depth"
            );
            assert!(!within_depth(&arr(s), 0));
        }
        for e in [json!([]), json!({})] {
            assert!(within_depth(&e, 1) && !within_depth(&e, 0));
            assert!(within_depth(&arr(e.clone()), 2) && !within_depth(&arr(e), 1));
        }
        let mixed = obj(arr(obj(json!("leaf"))));
        assert!(within_depth(&mixed, 3) && !within_depth(&mixed, 2));
        // Only the deepest sibling decides, wherever it sits (first, middle, last), in arrays and in objects.
        for at in [0, 4, 9] {
            let shape = |deepest: usize, object: bool| {
                let child = |i: usize| nested(if i == at { deepest } else { 1 });
                if object {
                    Value::Object((0..10).map(|i| (format!("m{i}"), child(i))).collect())
                } else {
                    Value::Array((0..10).map(child).collect())
                }
            };
            for object in [false, true] {
                assert!(
                    within_depth(&shape(2, object), 3),
                    "at {at}, object {object}"
                );
                assert!(
                    !within_depth(&shape(3, object), 3),
                    "at {at}, object {object}"
                );
            }
        }
    }

    /// A stdio entry `id` with `allow` as given (None: omitted).
    fn entry(id: &str, allow: Option<&[String]>) -> crate::settings::ServerEntry {
        crate::settings::ServerEntry {
            id: id.to_owned(),
            transport: crate::settings::Transport::Stdio {
                command: id.to_owned(),
                args: Vec::new(),
                env: Vec::new(),
            },
            allow: allow.map(|a| a.iter().cloned().collect()),
            unresolved: false,
            keep_alive: false,
            parallel: true,
        }
    }

    /// S8, S16: the explicit pairs in server-ID order, then one `*` pair per server whose `allow` is omitted (whatever
    /// it lists: the registration alone decides), then the two reserved pairs; within the core's 4,098 at the S1 limit.
    #[test]
    fn announce_uses_pairs_then_wildcards() {
        use crate::settings::Registry;
        let names = |n: &[&str]| -> Vec<String> { n.iter().map(|s| (*s).to_owned()).collect() };
        let pair = |s: &str, t: &str| (s.to_owned(), t.to_owned());
        let registration = Registration::from(Registry::new(vec![
            entry("zulu", None),
            entry("bravo", Some(&names(&["y", "x"]))),
            entry("none", Some(&[])),
            entry("alpha", None),
            entry("echo", Some(&names(&["t"]))),
        ]));
        assert_eq!(
            announced(&registration),
            [
                pair("bravo", "x"),
                pair("bravo", "y"),
                pair("echo", "t"),
                pair("alpha", "*"),
                pair("zulu", "*"),
                pair(RESERVED_ID, SEARCH_TOOLS),
                pair(RESERVED_ID, GET_TOOL_DEFINITION),
            ]
        );
        // server-scale S7: the most S1 admits, 64 servers with 64 entries each, is 4,098 pairs with the reserved ones.
        let pairs = announced(&largest());
        assert_eq!(pairs.len(), 4098);
        assert_eq!(pairs[4095].0, format!("{:0>32}", 63));
    }

    /// server-scale S1, S7: 64 servers with 32-byte IDs, each allowing 64 names that take 32 bytes once escaped: more
    /// than any valid settings file of 64 KiB yields.
    fn largest() -> Registration {
        Registration::from(crate::settings::Registry::new(
            (0..64)
                .map(|s| {
                    let names: Vec<String> = (0..64)
                        .map(|t| format!("{}{t:02}", "\"".repeat(15)))
                        .collect();
                    entry(&format!("{s:0>32}"), Some(&names))
                })
                .collect(),
        ))
    }

    /// server-scale S7: the `run` frame with 1 MiB of code and the largest announcement fits its cap, with room for the
    /// JSON the input could add.
    #[test]
    fn the_largest_announcement_fits_the_run_frame() {
        let frame = ToCore::wire(&run_request(&largest(), "a".repeat(1024 * 1024), None));
        assert!(frame.len() - 4 <= MAX_RUN_FRAME, "{}", frame.len());
        assert!(
            frame.len() - 4 - 1024 * 1024 < 400 * 1024,
            "the announcement stays under 400 KiB: {}",
            frame.len()
        );
    }

    #[test]
    fn hello_and_core_frames() {
        assert_eq!(
            hello_ipc_version(br#"{"type":"hello","relay_version":2,"ipc_version":2}"#),
            Some(2)
        );
        for bad in [
            &br#"{"type":"hello","ipc_version":2}"#[..],
            br#"{"type":"hello","relay_version":3,"ipc_version":2}"#,
            br#"{"type":"hello","relay_version":1,"ipc_version":2}"#,
            br#"{"type":"hello","relay_version":"2","ipc_version":2}"#,
            br#"{"type":"hello","relay_version":2,"ipc_version":2,"x":1}"#,
            br#"{"type":"hello","relay_version":2,"relay_version":2,"ipc_version":2}"#,
            br#"{"type":"started"}"#,
            b"x",
        ] {
            assert_eq!(
                hello_ipc_version(bad),
                None,
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        assert_eq!(
            core_frame(br#"{"type":"started"}"#),
            Some(CoreFrame::Started)
        );
        assert!(core_frame(br#"{"type":"started","x":1}"#).is_none());
        assert!(
            core_frame(
                br#"{"type":"tool_call","call_id":0,"server_id":"s","tool_id":"t","arguments":[]}"#
            )
            .is_none()
        );
        let result = r#"{"type":"result","execution":{"run_id":"r","status":"rejected","output":null,"error":{"code":"InvalidRequest","stage":"Validated","message":"m","limit":{"kind":"code_bytes","observed":65537}},"cleanup":"unknown","calls":[]}}"#;
        assert!(matches!(
            core_frame(result.as_bytes()),
            Some(CoreFrame::Result(_))
        ));
        assert!(
            core_frame(
                result
                    .replace("\"calls\":[]", "\"calls\":[],\"x\":0")
                    .as_bytes()
            )
            .is_none()
        );
    }
    // ---------------------------------------------------------------------------------------------------------
    // B2 R1 controls. A scripted in-memory recipient and the production guard and SDK, with the test-only holds of
    // the guard state; nothing here decides an outcome.
    // ---------------------------------------------------------------------------------------------------------

    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};

    use crate::downstream::{Launch, Pipes};
    use crate::guard::{
        OP_KEY, REQUEST_MESSAGES, REQUEST_RECEIVE_CAP, SCOPE_KEY, SynthClose, SynthState, Work,
        spawn_synth_guard,
    };
    use crate::job::FakeJob;
    use crate::settings::Mode;

    const ALL: usize = usize::MAX;

    #[derive(Default)]
    struct Taken {
        script: VecDeque<usize>,
        bytes: Vec<u8>,
        waker: Option<Waker>,
    }

    /// A synth-side adapter that takes what each nonempty poll is scripted to take (nothing scripted: pending).
    #[derive(Clone, Default)]
    struct Script(Arc<Mutex<Taken>>);

    impl Script {
        fn push(&self, take: &[usize]) {
            let mut t = self.0.lock().unwrap();
            t.script.extend(take.iter().copied());
            if let Some(w) = t.waker.take() {
                w.wake();
            }
        }

        fn written(&self) -> Vec<Value> {
            let bytes = self.0.lock().unwrap().bytes.clone();
            let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
            lines.pop();
            lines
                .into_iter()
                .map(|l| serde_json::from_slice(l).unwrap())
                .collect()
        }

        fn len(&self) -> usize {
            self.0.lock().unwrap().bytes.len()
        }
    }

    impl AsyncWrite for Script {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let mut t = self.0.lock().unwrap();
            match t.script.pop_front() {
                None => {
                    t.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
                Some(n) => {
                    let n = n.min(buf.len());
                    t.bytes.extend_from_slice(&buf[..n]);
                    Poll::Ready(Ok(n))
                }
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn call_json(serial: u64, op: u64, id: u64) -> Vec<u8> {
        let mut bytes =
            serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "echo", "arguments": {"message": "synthetic"},
                "_meta": {SCOPE_KEY: serial, OP_KEY: op}}}))
            .unwrap();
        bytes.push(b'\n');
        bytes
    }

    fn echo() -> Work {
        Work::Call {
            name: "echo".to_owned(),
            arguments: json!({"message": "synthetic"}),
        }
    }

    async fn quiet() {
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// B2-R1-F5. The real `RunCtl::stop`, with no test-side revoke, abandon or other signal and with the run's own
    /// watcher absent, must reach a blocked writer by itself while the owner is held open: a queued line is
    /// withheld, a pending-only line is discarded with its reservation released, a positive prefix closes the
    /// connection as a stalled write, and a fully handed-off call's owed cancel is written. The owner's deadline
    /// does not move. Expected on the unchanged draft: the stop reaches only the owner's own notify, which the
    /// blocked writer does not wait on, so pending-only keeps its reservation, the prefix keeps the connection
    /// open and the full handoff writes no cancel.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f5_the_real_run_stop_wakes_a_blocked_writer() {
        for reach in ["queued", "pending", "prefix", "full"] {
            let state = SynthState::for_policy(true, Principal { mode: Mode::G });
            let adapter = Script::default();
            let (_synth_out, from_synth) = duplex(1 << 20);
            let mut pipes = spawn_synth_guard(state.clone(), from_synth, adapter.clone());
            let far = Instant::now() + Duration::from_secs(60);
            let blocker = state.begin_request(far);
            let owner = state.begin_request(far);
            let ctl = RunCtl::default();
            ctl.order.set(owner.order.clone()).unwrap();
            ctl.owner.set(owner.budget().clone()).unwrap();
            let deadline = owner.deadline();

            let id = if reach == "queued" { 2 } else { 1 };
            if reach == "queued" {
                let (_, op) = state.issue(&blocker, echo(), state.generation()).unwrap();
                pipes
                    .rmcp_output
                    .write_all(&call_json(blocker.serial(), op, 1))
                    .await
                    .unwrap();
                quiet().await;
            }
            match reach {
                "prefix" => adapter.push(&[5]),
                "full" => adapter.push(&[ALL, ALL]),
                _ => {}
            }
            let (receipt, op) = state.issue(&owner, echo(), state.generation()).unwrap();
            pipes
                .rmcp_output
                .write_all(&call_json(owner.serial(), op, id))
                .await
                .unwrap();
            quiet().await;
            let before = adapter.len();

            ctl.stop(Stop::User);
            quiet().await;

            assert_eq!(owner.deadline(), deadline, "{reach}: no deadline reset");
            assert!(!owner.owner_live(), "{reach}: the run's scope is stopped");
            match reach {
                "queued" => {
                    assert_eq!(adapter.len(), 0, "{reach}: nothing was ever handed off");
                    state.end_request(&blocker);
                    quiet().await;
                    assert_eq!(adapter.len(), 0, "{reach}: the stopped line is withheld");
                    assert_eq!(receipt.state(), NOT_DISPATCHED, "{reach}");
                    assert_eq!(state.closed(), None, "{reach}");
                }
                "pending" => {
                    assert_eq!(state.closed(), None, "{reach}");
                    assert_eq!(state.owed_cancel(&owner), None, "{reach}");
                    assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{reach}: released");
                }
                "prefix" => {
                    assert_eq!(
                        state.closed(),
                        Some(SynthClose::WriteStalled),
                        "{reach}: closed at the stop, not at a deadline"
                    );
                    assert_eq!(adapter.len(), before, "{reach}: nothing follows the prefix");
                }
                _ => {
                    let written = adapter.written();
                    assert_eq!(written.len(), 2, "{reach}: the call and its owed cancel");
                    assert_eq!(written[1]["method"], "notifications/cancelled", "{reach}");
                    assert_eq!(written[1]["params"]["requestId"], json!(1), "{reach}");
                    assert_eq!(state.closed(), None, "{reach}");
                }
            }
        }
    }

    // ------------------------------------------------------------------------------- recipient and downstream

    /// What the scripted recipient writes for a tools/call it receives.
    pub(super) type OnCall = Box<dyn Fn(&Value) -> Vec<String> + Send + Sync>;

    /// The longest line the scripted recipient may write: the receive cap and a small margin.
    const RECIPIENT_LINE_MAX: usize = REQUEST_RECEIVE_CAP as usize + 64 * 1024;

    pub(super) struct Recipient {
        pub(super) calls: Arc<AtomicUsize>,
        /// tools/list requests the recipient has received.
        pub(super) lists: Arc<AtomicUsize>,
        /// server/discover and initialize requests the recipient has received: its own view of the negotiation.
        pub(super) discovers: Arc<AtomicUsize>,
        pub(super) initializes: Arc<AtomicUsize>,
        /// Bounded: a test injects only a few fixed lines.
        pub(super) inject: mpsc::Sender<String>,
        /// notifications/cancelled lines the recipient has received.
        pub(super) cancels: Arc<AtomicUsize>,
        task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    }

    impl Recipient {
        /// server-scale S5: the collection step at serve start listed once on its own connection, which it then
        /// stopped; the counts start again from zero for what the test itself causes.
        pub(super) fn after_collection(&self) {
            assert_eq!(
                self.lists.load(Ordering::SeqCst),
                1,
                "the collection step listed once"
            );
            for n in [
                &self.calls,
                &self.lists,
                &self.discovers,
                &self.initializes,
                &self.cancels,
            ] {
                n.store(0, Ordering::SeqCst);
            }
        }

        /// Ends the injection side and observes the recipient task settle within a bound; a task that does not is
        /// aborted (cleanup) and the test fails. Call it after the downstream's shutdown.
        pub(super) async fn settled(self) {
            drop(self.inject);
            let task = self.task.lock().unwrap().take();
            if let Some(mut task) = task {
                let abort = task.abort_handle();
                match tokio::time::timeout(Duration::from_secs(5), &mut task).await {
                    Ok(joined) => joined.expect("the recipient task ended normally"),
                    Err(_) => {
                        abort.abort();
                        // Handed back unread, so that a supervisor still reads how the aborted task ended. A
                        // test that has no supervisor simply drops it with the recipient, as before.
                        *self.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
                        panic!("the recipient task did not settle");
                    }
                }
            }
        }

        /// Where the launch stores the recipient's task. A pipe cell's supervisor reads that result from here when
        /// the cell ended before [Self::settled] did; nothing else polls it meanwhile.
        pub(super) fn task_source(&self) -> Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> {
            self.task.clone()
        }
    }

    fn pad_line(size: usize) -> String {
        json!({"jsonrpc": "2.0", "method": "notifications/message",
            "params": {"pad": "p".repeat(size)}})
        .to_string()
    }

    fn list_changed_line() -> String {
        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}).to_string()
    }

    pub(super) fn reply_for(m: &Value, text: usize) -> String {
        json!({"jsonrpc": "2.0", "id": m["id"], "result": {"content": [
            {"type": "text", "text": "r".repeat(text)}]}})
        .to_string()
    }

    /// A recipient speaking either generation: it hands each tools/call to `on_call` and writes any line a test
    /// injects, in order with its own writes. The 2026-07-28 one answers server/discover, has no initialize and
    /// marks every result complete (a list also carries its cache fields); the 2025-11-25 one refuses discover and
    /// answers initialize. Either way the recipient counts the negotiation messages it itself received.
    pub(super) fn recipient_revision(on_call: OnCall, modern: bool) -> (Launch, Recipient) {
        let calls = Arc::new(AtomicUsize::new(0));
        let discovers = Arc::new(AtomicUsize::new(0));
        let initializes = Arc::new(AtomicUsize::new(0));
        let lists = Arc::new(AtomicUsize::new(0));
        let cancels = Arc::new(AtomicUsize::new(0));
        let (inject, rx) = mpsc::channel::<String>(4);
        // Shared by the connections in turn: the collection step's at serve start, then the one a call starts.
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let task = Arc::new(Mutex::new(None));
        let kept = task.clone();
        let counted = calls.clone();
        let lists_seen = lists.clone();
        let cancels_seen = cancels.clone();
        let (discovers_seen, initializes_seen) = (discovers.clone(), initializes.clone());
        let on_call = Arc::new(on_call);
        let launch = Launch::Pipes(Box::new(move |_: &str| {
            let (ours, theirs) = duplex(4 * 1024 * 1024);
            let inject = rx.clone();
            let (counted, on_call) = (counted.clone(), on_call.clone());
            let cancelled = cancels_seen.clone();
            let listed = lists_seen.clone();
            let (discovered, initialized) = (discovers_seen.clone(), initializes_seen.clone());
            let handle = tokio::spawn(async move {
                let (r, mut w) = split(theirs);
                let mut lines = BufReader::new(r).lines();
                loop {
                    let out: Vec<String> = tokio::select! {
                        line = lines.next_line() => {
                            let Ok(Some(line)) = line else { return };
                            let m: Value = serde_json::from_str(&line).unwrap();
                            let id = m["id"].clone();
                            match m["method"].as_str() {
                                Some("server/discover") => {
                                    discovered.fetch_add(1, Ordering::SeqCst);
                                    if modern {
                                        vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                                            "resultType": "complete",
                                            "supportedVersions": ["2026-07-28", "2025-11-25"],
                                            "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
                                            "_meta": {"io.modelcontextprotocol/serverInfo":
                                                {"name": "scripted", "version": "1"}}}}).to_string()]
                                    } else {
                                        vec![json!({"jsonrpc": "2.0", "id": id,
                                            "error": {"code": -32601, "message": "Method not found"}}).to_string()]
                                    }
                                }
                                Some("initialize") => {
                                    initialized.fetch_add(1, Ordering::SeqCst);
                                    vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                                        "serverInfo": {"name": "scripted", "version": "1"}}}).to_string()]
                                }
                                Some("tools/list") => {
                                    listed.fetch_add(1, Ordering::SeqCst);
                                    let mut result = json!({
                                        "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]});
                                    if modern {
                                        result["resultType"] = json!("complete");
                                        result["ttlMs"] = json!(0);
                                        result["cacheScope"] = json!("private");
                                    }
                                    vec![json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()]
                                }
                                Some("tools/call") => {
                                    counted.fetch_add(1, Ordering::SeqCst);
                                    let lines = on_call(&m);
                                    if modern {
                                        lines
                                            .into_iter()
                                            .map(|raw| {
                                                let mut v: Value = serde_json::from_str(&raw).unwrap();
                                                if v.get("result").is_some() {
                                                    v["result"]["resultType"] = json!("complete");
                                                }
                                                v.to_string()
                                            })
                                            .collect()
                                    } else {
                                        lines
                                    }
                                }
                                Some("notifications/cancelled") => {
                                    cancelled.fetch_add(1, Ordering::SeqCst);
                                    vec![]
                                }
                                _ => vec![],
                            }
                        }
                        Some(raw) = async { inject.lock().await.recv().await } => vec![raw],
                    };
                    for l in out {
                        assert!(l.len() <= RECIPIENT_LINE_MAX, "an oversized recipient line");
                        let bytes = format!("{l}\n");
                        let write = w.write_all(bytes.as_bytes());
                        if !matches!(
                            tokio::time::timeout(Duration::from_secs(5), write).await,
                            Ok(Ok(()))
                        ) {
                            return;
                        }
                    }
                }
            });
            *kept.lock().unwrap() = Some(handle);
            let (r, w) = split(ours);
            Ok::<Pipes, io::Error>((Box::new(r), Box::new(w)))
        }));
        (
            launch,
            Recipient {
                calls,
                lists,
                discovers,
                initializes,
                inject,
                cancels,
                task,
            },
        )
    }

    /// A legacy recipient over a downstream: [`recipient_revision`] and the downstream of an H session around it.
    pub(super) fn downstream_with(on_call: OnCall) -> (Downstream, Recipient) {
        downstream_revision(on_call, false)
    }

    /// [`downstream_with`] over a recipient of either generation ([`recipient_revision`]).
    pub(super) fn downstream_revision(on_call: OnCall, modern: bool) -> (Downstream, Recipient) {
        let (launch, recipient) = recipient_revision(on_call, modern);
        let registration = Registration::listed(&[("synth", &["echo"])]);
        let downstream = Downstream::new(
            registration,
            Principal { mode: Mode::H },
            Arc::new(FakeJob(Ok(()))),
            launch,
        );
        (downstream, recipient)
    }

    /// Starts the one connection with a list request in its own scope, as a Host session would.
    pub(super) async fn warm(ds: &Downstream) {
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        scope
            .list_tools(&Target::Server("synth".into()), None)
            .await
            .expect("the warm-up list");
    }

    pub(super) fn echo_target() -> Target {
        Target::Tool("synth".into(), "echo".into())
    }

    pub(super) fn echo_params() -> CallToolRequestParams {
        let mut p = CallToolRequestParams::new("echo".to_owned());
        p.arguments = Some(json!({"message": "synthetic"}).as_object().unwrap().clone());
        p
    }

    /// The two presentations of one call's ending, as H and G produce them, as (code, call_state, limit kind).
    fn presented(
        error: &SendError,
        scope: &RequestScope<'_>,
    ) -> Vec<(&'static str, String, Option<String>, Option<String>)> {
        let mut out = Vec::new();
        for modern in [false, true] {
            let r = result::present_call(Err(error.clone()), modern, &json!(7)).expect("a result");
            assert_eq!(r.is_error, Some(true), "H modern={modern}");
            let c = &r.structured_content.as_ref().expect("structured")["codemode"];
            out.push((
                "H",
                c["call_state"].as_str().expect("a call_state").to_owned(),
                c["error"].as_str().map(str::to_owned),
                None,
            ));
        }
        let (outcome, state) = tool_outcome(Err(error.clone()), scope);
        out.push((
            "G",
            state.to_owned(),
            outcome["error"]["code"].as_str().map(str::to_owned),
            outcome["error"]["limit"]["kind"]
                .as_str()
                .map(str::to_owned),
        ));
        assert_eq!(outcome["status"], json!(state), "G");
        out
    }

    /// B2-R1-C3 (reply first). The recipient writes its complete reply and then an event (a tools change, or bytes
    /// past the receive cap) in one burst. The SDK's delivery is held after the guard's acceptance, so the guard has
    /// accepted the reply and the event in that order before the SDK sees either. Required for both Host
    /// presentations: the code follows the event and the state stays response_received. The held delivery decides
    /// nothing; it is released only after the event is accepted. Expected on the unchanged draft: passes (the
    /// receipt is per operation); it is the barrier the integration rows lack.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_c3_a_reply_accepted_before_the_event_is_response_received() {
        for (kind, code, limit) in [
            ("list", "MetadataChanged", None),
            (
                "cap",
                "ResourceLimitExceeded",
                Some("downstream_receive_bytes"),
            ),
        ] {
            let (ds, probe) = downstream_with(Box::new(move |m| {
                let event = if kind == "list" {
                    list_changed_line()
                } else {
                    pad_line(16 * 1024)
                };
                // Most of the receive credit is spent by the reply itself, so the small event is what trips the cap.
                let text = if kind == "list" {
                    8
                } else {
                    REQUEST_RECEIVE_CAP as usize - 8 * 1024
                };
                vec![reply_for(m, text), event]
            }));
            warm(&ds).await;
            ds.guard().hold.forward.send_replace(true);
            let scope = ds.begin(Instant::now() + Duration::from_secs(5));
            let target = echo_target();
            let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
            let mut early = None;
            for _ in 0..300 {
                tokio::select! {
                    biased;
                    r = &mut call => { early = Some(r); break; }
                    () = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
                if scope.reply().is_some() && scope.owner().tripped() {
                    break;
                }
            }
            assert!(
                scope.reply().is_some() && scope.owner().tripped(),
                "{kind}: the guard accepted the reply and then the event"
            );
            let result = match early {
                Some(r) => r,
                None => call.await,
            };
            ds.guard().hold.forward.send_replace(false);
            let error = result.expect_err("the event ended the call before delivery");
            assert_eq!(probe.calls.load(Ordering::SeqCst), 1, "{kind}");
            assert_eq!(
                (error.code(), error.call_state()),
                (code, "response_received"),
                "{kind}: the code follows the event, the state the receipt"
            );
            for (route, state, error_code, kind_seen) in presented(&error, &scope) {
                assert_eq!(state, "response_received", "{kind} {route}");
                assert_eq!(error_code.as_deref(), Some(code), "{kind} {route}");
                if route == "G" {
                    assert_eq!(kind_seen.as_deref(), limit, "{kind} {route}");
                }
            }
            ds.shutdown().await;
            probe.settled().await;
        }
    }

    /// B2-R1-C3 (event first). The event reaches the guard before the reply: the reply is late, the receipt stays
    /// unknown and the state is outcome_unknown, for both presentations. The SDK's delivery is held after the
    /// guard's acceptance, and the receipt is asserted only after the guard has itself classified the late reply (its
    /// late counter), which is also the pre-SDK barrier of this ordering. Expected on the unchanged draft: passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_c3_an_event_before_the_reply_leaves_the_outcome_unknown() {
        for (kind, code) in [
            ("list", "MetadataChanged"),
            ("cap", "ResourceLimitExceeded"),
        ] {
            let (ds, probe) = downstream_with(Box::new(move |m| {
                let event = if kind == "list" {
                    list_changed_line()
                } else {
                    pad_line(REQUEST_RECEIVE_CAP as usize)
                };
                vec![event, reply_for(m, 8)]
            }));
            warm(&ds).await;
            ds.guard().hold.forward.send_replace(true);
            let scope = ds.begin(Instant::now() + Duration::from_secs(5));
            let error = scope
                .call_tool(&echo_target(), echo_params())
                .await
                .expect_err("the event ended the call");
            // The barrier: the guard has accepted the event and classified the reply that followed it as late,
            // before the SDK was given anything.
            let mut classified = false;
            for _ in 0..300 {
                if ds.guard().late.load(Ordering::Relaxed) >= 1 {
                    classified = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                classified,
                "{kind}: the late reply was not classified in the bound: late={} tripped={} reply_recorded={}",
                ds.guard().late.load(Ordering::Relaxed),
                scope.owner().tripped(),
                scope.reply().is_some()
            );
            assert!(scope.owner().tripped(), "{kind}: the event was accepted");
            ds.guard().hold.forward.send_replace(false);
            assert_eq!(probe.calls.load(Ordering::SeqCst), 1, "{kind}");
            assert_eq!(
                (error.code(), error.call_state()),
                (code, "outcome_unknown"),
                "{kind}"
            );
            assert!(
                scope.reply().is_none(),
                "{kind}: the late reply is no receipt"
            );
            for (route, state, error_code, _) in presented(&error, &scope) {
                assert_eq!(state, "outcome_unknown", "{kind} {route}");
                assert_eq!(error_code.as_deref(), Some(code), "{kind} {route}");
            }
            ds.shutdown().await;
            probe.settled().await;
        }
    }

    /// B2-R1-C3 (positive). With no event, the delivered reply is the result for every presentation: the legacy and
    /// the modern H wrapper and G's tool outcome, and the guard's receipt agrees. Expected on the unchanged draft:
    /// passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_c3_a_delivered_reply_is_the_result() {
        let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 8)]));
        warm(&ds).await;
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let reply = scope
            .call_tool(&echo_target(), echo_params())
            .await
            .expect("a result");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert!(scope.reply().is_some());
        for modern in [false, true] {
            let h = result::present_call(Ok(reply.clone()), modern, &json!(7)).expect("a result");
            assert_ne!(h.is_error, Some(true), "H modern={modern}");
        }
        let (outcome, state) = tool_outcome(Ok(reply), &scope);
        assert_eq!(state, RESPONSE_RECEIVED, "G");
        assert_eq!(outcome["status"], json!(RESPONSE_RECEIVED), "G");
        assert!(outcome.get("result").is_some(), "G carries the result");
        assert!(outcome.get("error").is_none(), "G");
        ds.shutdown().await;
        probe.settled().await;
    }

    /// server-scale S4 (acceptance 5): the Worker path hands a run's script the `restarted` key a result carries.
    #[tokio::test(start_paused = true)]
    async fn a_run_receives_the_restarted_key() {
        let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 8)]));
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let mut r = CallToolResult::success(Vec::new());
        r.meta = Some(serde_json::from_value(json!({crate::result::RESTARTED_KEY: true})).unwrap());
        let (outcome, state) = tool_outcome(Ok(CallToolResponse::Complete(r)), &scope);
        assert_eq!(state, RESPONSE_RECEIVED);
        assert_eq!(
            outcome["result"]["_meta"],
            json!({crate::result::RESTARTED_KEY: true})
        );
        drop(scope);
        ds.shutdown().await;
        probe.settled().await;
    }

    /// B2-R1-C2 (event before the first poll). The decision is issued and the writer's first poll is held, so the
    /// call is not sent; a tools change is then accepted by the guard, and only then is the writer released. Required:
    /// the guard never starts the send (its own counter, and the recipient's), and both presentations are
    /// not_dispatched with the change's code. No sleep decides it: the hold, the issued decision and the accepted
    /// event are each observed. Expected on the unchanged draft: passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_c2_a_change_before_the_first_poll_is_not_dispatched() {
        let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 8)]));
        warm(&ds).await;
        ds.guard().hold.writer.send_replace(true);
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let target = echo_target();
        let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
        let mut early = None;
        for _ in 0..300 {
            tokio::select! {
                biased;
                r = &mut call => { early = Some(r); break; }
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if scope.owner().pending_op().is_some() {
                break;
            }
        }
        assert!(early.is_none(), "the call is waiting for the held writer");
        assert!(
            scope.owner().pending_op().is_some(),
            "the decision is issued"
        );
        assert_eq!(scope.owner().requests(), 0, "the first poll is not made");
        probe.inject.try_send(list_changed_line()).unwrap();
        for _ in 0..300 {
            if scope.owner().list_changed.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            scope.owner().list_changed.load(Ordering::SeqCst),
            "the guard accepted the change"
        );
        let result = call.await;
        ds.guard().hold.writer.send_replace(false);
        quiet().await;
        let error = result.expect_err("the change ended the call");
        assert_eq!(
            (error.code(), error.call_state()),
            ("MetadataChanged", "not_dispatched")
        );
        assert_eq!(
            scope.owner().requests(),
            0,
            "the guard never started the send"
        );
        assert_eq!(ds.guard().sent.tools_call.load(Ordering::Relaxed), 0);
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            0,
            "nor did the recipient see one"
        );
        for (route, state, error_code, _) in presented(&error, &scope) {
            assert_eq!(state, "not_dispatched", "{route}");
            assert_eq!(error_code.as_deref(), Some("MetadataChanged"), "{route}");
        }
        ds.shutdown().await;
        probe.settled().await;
    }

    /// B2-R1-C2 (event after the first poll). The first poll is made and the recipient has the call, with no reply
    /// scripted; the change is then accepted. Required: both presentations are outcome_unknown. The guard's own
    /// send counter and the recipient's count are the independent measure of the send start. Expected on the
    /// unchanged draft: passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_c2_a_change_after_the_first_poll_is_outcome_unknown() {
        let (ds, probe) = downstream_with(Box::new(|_| vec![]));
        warm(&ds).await;
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let target = echo_target();
        let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
        let mut early = None;
        for _ in 0..300 {
            tokio::select! {
                biased;
                r = &mut call => { early = Some(r); break; }
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if probe.calls.load(Ordering::SeqCst) == 1 {
                break;
            }
        }
        assert!(early.is_none(), "the call is unanswered");
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            1,
            "the recipient has the call"
        );
        assert_eq!(scope.owner().requests(), 1, "the guard started the send");
        probe.inject.try_send(list_changed_line()).unwrap();
        let error = call.await.expect_err("the change ended the call");
        assert_eq!(
            (error.code(), error.call_state()),
            ("MetadataChanged", "outcome_unknown")
        );
        for (route, state, error_code, _) in presented(&error, &scope) {
            assert_eq!(state, "outcome_unknown", "{route}");
            assert_eq!(error_code.as_deref(), Some("MetadataChanged"), "{route}");
        }
        ds.shutdown().await;
        probe.settled().await;
    }

    // ---------------------------------------------------------------------------------------------------------
    // B2 R2 controls (run-level). Private tests on the real Downstream, the production guard and the scripted
    // recipient; none changes production behavior.
    // ---------------------------------------------------------------------------------------------------------

    /// B2-R2-F1 (real token). The consumer of a fully handed-off, unanswered call is dropped (the real operation
    /// token's drop, by dropping the future) while its scope stays live and untripped: no Host or task cancellation
    /// and no end of the scope. The recipient must receive exactly one cancellation, the scope is not stopped, and
    /// later authorized work of the same scope is served. Expected on the product-fix-2 bytes: passes (the no-reply
    /// variant the R1 controls had); the reply-after-loss and prefix defects are only reachable at the private
    /// writer, see the guard R2 controls.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f1_a_dropped_call_under_a_live_scope_owes_one_cancel_and_the_scope_continues()
     {
        let (ds, probe) = downstream_with(Box::new(|m| {
            if m["params"]["arguments"]["message"] == "again" {
                vec![reply_for(m, 8)]
            } else {
                vec![]
            }
        }));
        warm(&ds).await;
        let scope = ds.begin(Instant::now() + Duration::from_secs(30));
        let target = echo_target();
        let mut call = Box::pin(scope.call_tool(&target, echo_params()));
        for _ in 0..300 {
            tokio::select! {
                biased;
                _ = &mut call => panic!("the unanswered call ended"),
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if probe.calls.load(Ordering::SeqCst) == 1 {
                break;
            }
        }
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            1,
            "the recipient has the call"
        );
        assert_eq!(ds.guard().sent.tools_call.load(Ordering::Relaxed), 1);
        assert!(scope.owner().owner_live() && !scope.owner().tripped());
        drop(call);
        for _ in 0..300 {
            if probe.cancels.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        quiet().await;
        assert_eq!(
            probe.cancels.load(Ordering::SeqCst),
            1,
            "exactly one cancel"
        );
        assert_eq!(ds.guard().sent.cancelled.load(Ordering::Relaxed), 1);
        assert!(
            scope.owner().owner_live() && !scope.owner().tripped(),
            "the scope was not stopped"
        );
        let mut again = echo_params();
        again.arguments = Some(json!({"message": "again"}).as_object().unwrap().clone());
        scope
            .call_tool(&target, again)
            .await
            .expect("later work of the same scope is served");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
        ds.shutdown().await;
        probe.settled().await;
    }

    /// The original raw input of the F4 rows: a small complete reply and then one notification of about 1 MiB (past
    /// the receive cap), in that order, written together by the recipient. The SDK's delivery is held after the
    /// guard's acceptance (the private forwarder gate). The barrier: the scope records the reply and the trip before
    /// any success or error classification is claimed, and the bytes the guard actually received are past the cap.
    /// A held forwarder gate asserts only that nothing was written toward the SDK from that point; it does not assert that
    /// the SDK has read, or will read, anything. With `ack_forward` the forwarder's own acknowledgement (it took a line off its queue and is parked at the
    /// gate) is also required before the gate is opened. A large trip BEFORE the reply is not this input (that is the
    /// event-first control and is kept).
    async fn small_reply_then_large_trip(ack_forward: bool) {
        let (ds, probe) = downstream_with(Box::new(|m| {
            vec![reply_for(m, 8), pad_line(REQUEST_RECEIVE_CAP as usize)]
        }));
        warm(&ds).await;
        ds.guard().hold.forward.send_replace(true);
        let entered = ds.guard().hold.forward_entered.load(Ordering::SeqCst);
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let target = echo_target();
        let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
        let mut early = None;
        for _ in 0..300 {
            tokio::select! {
                biased;
                r = &mut call => { early = Some(r); break; }
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if scope.reply().is_some() && scope.owner().tripped() {
                break;
            }
        }
        let reply = scope.reply().expect("the guard accepted the reply");
        assert!(reply.bytes < 1024 && !reply.error, "a small complete reply");
        assert!(
            scope.owner().tripped(),
            "the guard accepted the trip after it"
        );
        assert!(
            scope.over_receive_cap(),
            "the bytes the guard actually received are past the cap"
        );
        if ack_forward {
            for _ in 0..300 {
                if ds.guard().hold.forward_entered.load(Ordering::SeqCst) > entered {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                ds.guard().hold.forward_entered.load(Ordering::SeqCst) > entered,
                "the forwarder took the reply line and is parked before SDK delivery"
            );
        }
        let result = match early {
            Some(r) => r,
            None => call.await,
        };
        ds.guard().hold.forward.send_replace(false);
        let error = result.expect_err("the trip ended the call before delivery");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            (error.code(), error.call_state()),
            ("ResourceLimitExceeded", "response_received")
        );
        for (route, state, error_code, kind_seen) in presented(&error, &scope) {
            assert_eq!(state, "response_received", "{route}");
            assert_eq!(
                error_code.as_deref(),
                Some("ResourceLimitExceeded"),
                "{route}"
            );
            if route == "G" {
                assert_eq!(kind_seen.as_deref(), Some("downstream_receive_bytes"));
            }
        }
        ds.shutdown().await;
        probe.settled().await;
    }

    /// B2-R2-F3, the guard accepts the small reply and the large trip, in that order, before any SDK delivery.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f3_a_small_reply_then_a_large_trip_is_response_received() {
        small_reply_then_large_trip(false).await;
    }

    /// B2-R2-F3, the same input, with the forwarder's acknowledgement that it took the reply before the gate opens.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f3_a_small_reply_then_a_large_trip_after_forward_acceptance() {
        small_reply_then_large_trip(true).await;
    }
}

/// m3 R6 private controls of the relay writer and its reader-side decisions. They drive the production [`Out`],
/// [`read_frames`], [`write_frames`] and [`ToCore`] with a scripted adapter and a scripted core; the adapter only takes
/// what it is told to take and records it, the consumer of the reader is held (it records what was decided and acts on
/// nothing), and nothing here decides an outcome. A paused clock stands in for scheduling; every wait is bounded.
#[cfg(test)]
mod relay_order {
    use super::tests::{
        Recipient, downstream_revision, downstream_with, echo_params, echo_target,
        recipient_revision, reply_for, warm,
    };
    use super::*;
    use crate::guard::{Answer, HostGuard, HostHandle, Reply, SessionEnd, SynthClose};
    use crate::job::FakeJob;
    use crate::settings::{Host, Mode};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use tokio::io::{AsyncWriteExt, DuplexStream, ReadHalf, SimplexStream, WriteHalf, duplex};

    #[derive(Default)]
    struct Taken {
        script: VecDeque<usize>,
        open: bool,
        flush_held: bool,
        bytes: Vec<u8>,
        polls: u32,
        flush_polls: u32,
        flushed: u32,
        waker: Option<Waker>,
        flush_waker: Option<Waker>,
        dropped: bool,
        fail: bool,
        /// Every flush completes with an error.
        flush_fail: bool,
        /// The next write unwinds, as a defective adapter might.
        panic_write: bool,
        /// The next write takes all but this many of the bytes it is offered.
        leave: Option<usize>,
    }

    /// The test's control of one adapter.
    #[derive(Clone, Default)]
    struct Adapter(Arc<Mutex<Taken>>);

    impl Adapter {
        fn with<R>(&self, f: impl FnOnce(&mut Taken) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }

        fn script(&self, take: &[usize]) {
            let waker = self.with(|t| {
                t.script.extend(take.iter().copied());
                t.waker.take()
            });
            Out::wake(waker);
        }

        fn open(&self) {
            let waker = self.with(|t| {
                t.open = true;
                t.waker.take()
            });
            Out::wake(waker);
        }

        /// Stops taking bytes again until it is opened or scripted.
        fn hold(&self) {
            self.with(|t| t.open = false);
        }

        /// The next write takes all but its last `keep` bytes, then the adapter holds.
        fn leave_last(&self, keep: usize) {
            let waker = self.with(|t| {
                t.leave = Some(keep);
                t.waker.take()
            });
            Out::wake(waker);
        }

        /// Every later write fails.
        fn fail(&self) {
            let waker = self.with(|t| {
                t.fail = true;
                t.waker.take()
            });
            Out::wake(waker);
        }

        /// Every later flush fails.
        fn fail_flush(&self) {
            let waker = self.with(|t| {
                t.flush_fail = true;
                t.flush_waker.take()
            });
            Out::wake(waker);
        }

        /// The next write unwinds.
        fn panic_on_write(&self) {
            let waker = self.with(|t| {
                t.panic_write = true;
                t.waker.take()
            });
            Out::wake(waker);
        }

        fn hold_flush(&self, held: bool) {
            let waker = self.with(|t| {
                t.flush_held = held;
                if held { None } else { t.flush_waker.take() }
            });
            Out::wake(waker);
        }

        fn bytes(&self) -> Vec<u8> {
            self.with(|t| t.bytes.clone())
        }

        fn len(&self) -> usize {
            self.with(|t| t.bytes.len())
        }

        fn polls(&self) -> u32 {
            self.with(|t| t.polls)
        }

        fn flush_polls(&self) -> u32 {
            self.with(|t| t.flush_polls)
        }

        fn flushed(&self) -> u32 {
            self.with(|t| t.flushed)
        }

        fn dropped(&self) -> bool {
            self.with(|t| t.dropped)
        }
    }

    /// What the writer owns: dropping it is the request for closure.
    struct Handle(Adapter);

    impl Drop for Handle {
        fn drop(&mut self) {
            self.0.with(|t| t.dropped = true);
        }
    }

    impl AsyncWrite for Handle {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let unwind = self.0.with(|t| {
                t.polls += 1;
                t.panic_write
            });
            assert!(!unwind, "synthetic adapter unwind");
            self.0.with(|t| {
                if t.fail {
                    return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                }
                if let Some(keep) = t.leave
                    && buf.len() > keep
                {
                    t.leave = None;
                    let n = buf.len() - keep;
                    t.bytes.extend_from_slice(&buf[..n]);
                    return Poll::Ready(Ok(n));
                }
                match t.script.pop_front().or(t.open.then_some(usize::MAX)) {
                    None => {
                        t.waker = Some(cx.waker().clone());
                        Poll::Pending
                    }
                    Some(n) => {
                        let n = n.min(buf.len());
                        t.bytes.extend_from_slice(&buf[..n]);
                        Poll::Ready(Ok(n))
                    }
                }
            })
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.0.with(|t| {
                t.flush_polls += 1;
                if t.flush_held {
                    t.flush_waker = Some(cx.waker().clone());
                    Poll::Pending
                } else if t.flush_fail {
                    Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
                } else {
                    t.flushed += 1;
                    Poll::Ready(Ok(()))
                }
            })
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn rig() -> (Arc<Out>, Adapter, tokio::task::JoinHandle<()>) {
        let ctl = Arc::new(RunCtl::default());
        let out = Arc::new(Out::new(ctl, Instant::now(), Box::new(|| true)));
        let adapter = Adapter::default();
        let task = tokio::spawn(write_frames(Box::new(Handle(adapter.clone())), out.clone()));
        (out, adapter, task)
    }

    fn run_value() -> Value {
        json!({"type": "run", "relay_version": 2, "code": "g", "announced": []})
    }

    fn run_frame() -> Vec<u8> {
        ToCore::wire(&run_value())
    }

    fn result_frame() -> Vec<u8> {
        ToCore::wire(
            &json!({"type": "tool_result", "call_id": 0, "outcome": {"status": "response_received"}}),
        )
    }

    fn cancel_frame(reason: &str) -> Vec<u8> {
        ToCore::wire(&json!({"type": "cancel", "reason": reason}))
    }

    fn hello() -> Value {
        json!({"type": "hello", "relay_version": 2, "ipc_version": 2})
    }

    fn call(id: u64) -> Value {
        json!({"type": "tool_call", "call_id": id, "server_id": "synth", "tool_id": "echo", "arguments": {}})
    }

    fn terminal() -> Value {
        json!({"type": "result", "execution": {"run_id": "r", "status": "failed", "output": null,
            "error": null, "cleanup": "verified", "calls": []}})
    }

    /// A Run frame handed off, then a prepared Result queued with its trip frame, over one real writer.
    struct Swap {
        out: Arc<Out>,
        a: Adapter,
        task: tokio::task::JoinHandle<()>,
        owner: Arc<RequestBudget>,
        run_len: usize,
    }

    async fn swap_rig() -> Swap {
        swap_rig_for(
            crate::guard::SynthState::new()
                .begin_request(Instant::now() + Duration::from_secs(60))
                .budget()
                .clone(),
        )
        .await
    }

    /// As [swap_rig] over a scope the caller began, so the scope's binding is the real downstream's.
    async fn swap_rig_for(owner: Arc<RequestBudget>) -> Swap {
        let ctl = Arc::new(RunCtl::default());
        let _ = ctl.order.set(owner.order.clone());
        ctl.owner.set(owner.clone()).unwrap();
        let out = Arc::new(Out::new(ctl, Instant::now(), Box::new(|| true)));
        let a = Adapter::default();
        let task = tokio::spawn(write_frames(Box::new(Handle(a.clone())), out.clone()));
        out.enqueue(Kind::Run, run_frame());
        let run_len = run_frame().len();
        a.script(&[run_len]);
        until("the run frame", {
            let a = a.clone();
            move || a.len() == run_len
        })
        .await;
        Swap {
            out,
            a,
            task,
            owner,
            run_len,
        }
    }

    fn alt_for(owner: &Arc<RequestBudget>) -> Alt {
        Alt {
            call_id: 0,
            tool: true,
            owner: owner.clone(),
            binding: Vec::new(),
            restart: None,
        }
    }

    /// The prepared result is replaced once, whichever poll first sees the trip, however the handoff is split, and
    /// the byte accounting follows the frame that is actually written.
    #[tokio::test(start_paused = true)]
    async fn a_trip_swaps_the_prepared_result_once_at_any_poll_and_keeps_the_accounting() {
        for (trip, when) in [
            (crate::guard::Trip::MetadataChanged, "before_first_poll"),
            (crate::guard::Trip::MetadataChanged, "while_pending"),
            (crate::guard::Trip::Limit, "before_first_poll"),
            (crate::guard::Trip::Limit, "while_pending"),
        ] {
            let w = swap_rig().await;
            let set = |owner: &RequestBudget| match trip {
                crate::guard::Trip::MetadataChanged => {
                    owner.list_changed.store(true, Ordering::SeqCst)
                }
                crate::guard::Trip::Limit => owner
                    .bytes
                    .store(crate::guard::REQUEST_RECEIVE_CAP + 1, Ordering::SeqCst),
                crate::guard::Trip::Unavailable => {
                    unreachable!("a binding's loss, not the owner's")
                }
            };
            if when == "before_first_poll" {
                set(&w.owner);
            }
            // The writer's poll count before the result exists: the baseline the parked poll is measured against.
            let polls = w.a.polls();
            w.out
                .enqueue_with(Kind::Result, result_frame(), Some(alt_for(&w.owner)));
            if when == "while_pending" {
                // The first poll finds nothing to take and parks (observed); the trip is accepted while it is parked.
                until("the writer parked at the result", {
                    let a = w.a.clone();
                    move || a.polls() > polls
                })
                .await;
                set(&w.owner);
            }
            // Built once the trip is set: the limit frame names what the owner then shows (receive bytes or sends).
            let expected = alt_for(&w.owner).frame(trip);
            // Three bytes, then a pause, then the rest: the frame does not change size between polls.
            w.a.script(&[3]);
            until("the prefix", {
                let a = w.a.clone();
                let n = w.run_len + 3;
                move || a.len() == n
            })
            .await;
            w.a.open();
            until("the frame", {
                let a = w.a.clone();
                let n = w.run_len + expected.len();
                move || a.len() == n
            })
            .await;
            assert_eq!(&w.a.bytes()[w.run_len..], &expected[..], "{trip:?} {when}");
            assert_eq!(
                w.out.lock().sent,
                (w.run_len + expected.len()) as u64,
                "{trip:?} {when}"
            );
            w.out.halt(Halt::Terminal, None);
            tokio::time::timeout(Duration::from_secs(5), w.task)
                .await
                .expect("the writer ends")
                .expect("the writer does not panic");
        }
    }

    /// B3B-F3 on the relay. A lost binding replaces only a still unwritten discovery result; a delivered tool result
    /// is written as it is.
    #[tokio::test(start_paused = true)]
    async fn a_lost_binding_replaces_only_an_unwritten_discovery_result_in_the_relay() {
        for (tool, replaced) in [(false, true), (true, false)] {
            let w = swap_rig().await;
            // The call listed on a connection that closed before its result's first byte.
            let lost = crate::guard::SynthState::new();
            lost.close(crate::guard::SynthClose::Exited);
            let alt = Alt {
                call_id: 0,
                tool,
                owner: w.owner.clone(),
                binding: vec![crate::guard::BindingEntry::Live(Arc::downgrade(&lost))],
                restart: None,
            };
            let expected = if replaced {
                alt.frame(crate::guard::Trip::Unavailable)
            } else {
                result_frame()
            };
            w.out.enqueue_with(Kind::Result, result_frame(), Some(alt));
            w.a.open();
            until("the frame", {
                let a = w.a.clone();
                let n = w.run_len + expected.len();
                move || a.len() == n
            })
            .await;
            assert_eq!(&w.a.bytes()[w.run_len..], &expected[..], "tool={tool}");
            w.out.halt(Halt::Terminal, None);
            tokio::time::timeout(Duration::from_secs(5), w.task)
                .await
                .expect("the writer ends")
                .expect("the writer does not panic");
        }
    }

    /// RR1-F1 on the relay. The binding is the real downstream's, lost by its actual close with nothing set by the test.
    /// Cold: the scope begins before any connection exists (its first metadata fetch starts it lazily, and it began
    /// under the generation before that start); warm: the connection is up before the scope begins. A discovery result
    /// still unwritten when the binding closes is replaced by the transport-loss frame in both; a delivered tool result
    /// is written as it is in both.
    #[tokio::test(start_paused = true)]
    async fn a_close_after_a_cold_or_warm_acquisition_replaces_only_an_unwritten_discovery_result_in_the_relay()
     {
        for cold in [true, false] {
            for (tool, replaced) in [(false, true), (true, false)] {
                let tag = format!("cold={cold} tool={tool}");
                let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 1)]));
                if !cold {
                    warm(&ds).await;
                }
                let scope = ds.begin(Instant::now() + Duration::from_secs(60));
                assert_eq!(ds.guard().generation(), u64::from(!cold), "{tag}");
                scope
                    .list_tools(&Target::Server("synth".into()), None)
                    .await
                    .expect("the metadata acquisition");
                assert_eq!(ds.guard().generation(), 1, "{tag}: one connection");
                // The acquisition's binding: the one connection it listed on.
                let binding = scope.binding();
                assert_eq!(binding.len(), 1, "{tag}");
                assert!(
                    scope.owner().trip_for(&binding).is_none(),
                    "{tag}: the binding is still open"
                );
                let w = swap_rig_for(scope.owner().clone()).await;
                let alt = Alt {
                    call_id: 0,
                    tool,
                    owner: scope.owner().clone(),
                    binding: binding.clone(),
                    restart: None,
                };
                let expected = if replaced {
                    alt.frame(crate::guard::Trip::Unavailable)
                } else {
                    result_frame()
                };
                w.out.enqueue_with(Kind::Result, result_frame(), Some(alt));
                // The writer parks at the queued result (nothing taken yet): only then does the binding close.
                let polls = w.a.polls();
                until("the writer parked at the result", {
                    let a = w.a.clone();
                    move || a.polls() > polls
                })
                .await;
                ds.shutdown().await;
                assert_eq!(
                    ds.closed(),
                    Some(crate::guard::SynthClose::Shutdown),
                    "{tag}"
                );
                assert_eq!(
                    scope.owner().trip_for(&binding),
                    Some(crate::guard::Trip::Unavailable),
                    "{tag}: the close itself is the binding's loss"
                );
                w.a.open();
                until("the frame", {
                    let a = w.a.clone();
                    let n = w.run_len + expected.len();
                    move || a.len() == n
                })
                .await;
                assert_eq!(&w.a.bytes()[w.run_len..], &expected[..], "{tag}");
                w.out.halt(Halt::Terminal, None);
                tokio::time::timeout(Duration::from_secs(5), w.task)
                    .await
                    .expect("the writer ends")
                    .expect("the writer does not panic");
                drop(scope);
                probe.settled().await;
            }
        }
    }

    /// A replacement that would not fit the direction's total is never written and is a violation, as an oversize
    /// frame is at the queue; the replaced result's bytes are not sent either.
    #[tokio::test(start_paused = true)]
    async fn a_trip_frame_that_would_exceed_the_total_is_a_violation_not_a_write() {
        let w = swap_rig().await;
        let original = result_frame();
        w.out.lock().sent = MAX_TOTAL - original.len() as u64;
        w.owner.list_changed.store(true, Ordering::SeqCst);
        w.out
            .enqueue_with(Kind::Result, original, Some(alt_for(&w.owner)));
        w.a.open();
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                if w.out.lock().halt.is_some() {
                    break;
                }
            }
        })
        .await;
        assert_eq!(w.out.lock().halt, Some(Halt::Violation));
        assert_eq!(w.a.len(), w.run_len, "no byte of either result frame");
        tokio::time::timeout(Duration::from_secs(5), w.task)
            .await
            .expect("the writer ends")
            .expect("the writer does not panic");
    }

    async fn until(what: &str, cond: impl Fn() -> bool) {
        for _ in 0..500 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("not reached: {what}");
    }

    /// The writer task ends within a bound, its adapter is gone, and its fate is the one expected: only an observed
    /// positive end is `Settled`.
    async fn ended_as(out: &Out, adapter: &Adapter, task: tokio::task::JoinHandle<()>, fate: Fate) {
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the writer ends")
            .expect("the writer does not panic");
        assert!(adapter.dropped(), "the adapter is dropped");
        assert_eq!(out.fate.get(), fate, "the writer's fate");
    }

    /// The common case: a positive settlement.
    async fn ended(out: &Out, adapter: &Adapter, task: tokio::task::JoinHandle<()>) {
        ended_as(out, adapter, task, Fate::Settled).await;
    }

    /// Before the first run byte a stop discards the frame for good: no poll after it, no cancel, no byte.
    #[tokio::test(start_paused = true)]
    async fn a_stop_at_zero_handoff_discards_the_run_frame() {
        let (out, a, task) = rig();
        out.enqueue(Kind::Run, run_frame());
        until("the first run poll", || a.polls() == 1).await;
        let zero = out.halt(Halt::Stop, Some(cancel_frame("user")));
        assert!(zero, "no run byte was handed off");
        out.halt(Halt::Terminal, None);
        a.open();
        ended(&out, &a, task).await;
        assert_eq!((a.len(), a.polls()), (0, 1), "no byte and no later poll");
    }

    /// After a prefix a stop withholds the remainder, never splices a cancel and closes the input.
    #[tokio::test(start_paused = true)]
    async fn a_stop_after_a_prefix_withholds_the_remainder() {
        let (out, a, task) = rig();
        a.script(&[1]);
        out.enqueue(Kind::Run, run_frame());
        until("one byte of run", || a.len() == 1).await;
        let zero = out.halt(Halt::Stop, Some(cancel_frame("user")));
        assert!(!zero, "a prefix makes the run active");
        a.open();
        ended(&out, &a, task).await;
        assert_eq!(a.bytes(), run_frame()[..1], "only the handed-off prefix");
    }

    /// After a full handoff the pending flush completes first, and only then the one cancel is polled. The stop's
    /// registration is observed as the wake of the pending flush.
    #[tokio::test(start_paused = true)]
    async fn a_stop_after_the_full_frame_waits_for_the_flush_then_cancels() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX]);
        a.open();
        a.hold_flush(true);
        out.enqueue(Kind::Run, run_frame());
        until("the pending flush", || a.flush_polls() >= 1).await;
        let before = a.flush_polls();
        assert!(!out.halt(Halt::Stop, Some(cancel_frame("user"))));
        until("the stop reached the writer", || a.flush_polls() > before).await;
        assert_eq!(a.polls(), 1, "no cancel poll while the flush is pending");
        assert_eq!(
            a.bytes(),
            run_frame(),
            "no cancel byte while the flush is pending"
        );
        assert_eq!(
            out.fate.get(),
            Fate::Parked,
            "the writer waits inside its flush and is not settled"
        );
        a.hold_flush(false);
        let both = [run_frame(), cancel_frame("user")].concat();
        until("the cancel", || a.len() == both.len()).await;
        assert_eq!(a.bytes(), both, "run, then exactly one cancel");
        out.halt(Halt::Terminal, None);
        ended(&out, &a, task).await;
    }

    /// A violation finishes the immutable first result that was already started, then its cancel.
    #[tokio::test(start_paused = true)]
    async fn a_violation_finishes_a_started_result_before_its_cancel() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX, 1]);
        out.enqueue(Kind::Run, run_frame());
        out.enqueue(Kind::Result, result_frame());
        until("a prefix of the result", || {
            a.len() == run_frame().len() + 1
        })
        .await;
        assert!(!out.halt(Halt::Violation, Some(cancel_frame("violation"))));
        a.open();
        let all = [run_frame(), result_frame(), cancel_frame("violation")].concat();
        until("the cancel", || a.len() == all.len()).await;
        assert_eq!(a.bytes(), all, "run, the whole first result, the cancel");
        out.halt(Halt::Terminal, None);
        ended(&out, &a, task).await;
    }

    /// A drain that fails while a violation finishes the started result leaves no cancel: nothing follows the
    /// broken frame, and the adapter is dropped.
    #[tokio::test(start_paused = true)]
    async fn a_failed_drain_after_a_violation_sends_no_cancel() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX, 1]);
        out.enqueue(Kind::Run, run_frame());
        out.enqueue(Kind::Result, result_frame());
        until("a prefix of the result", || {
            a.len() == run_frame().len() + 1
        })
        .await;
        assert!(!out.halt(Halt::Violation, Some(cancel_frame("violation"))));
        a.fail();
        // A failed write is an observed failure, never a settlement.
        ended_as(&out, &a, task, Fate::Failed).await;
        assert_eq!(
            a.len(),
            run_frame().len() + 1,
            "no byte after the failed write"
        );
    }

    /// An unpublished first result is discarded by a violation; the cancel still follows the full run.
    #[tokio::test(start_paused = true)]
    async fn a_violation_discards_an_unstarted_result() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX]);
        a.hold_flush(true);
        out.enqueue(Kind::Run, run_frame());
        until("the run flush", || a.flush_polls() >= 1).await;
        out.enqueue(Kind::Result, result_frame());
        assert!(!out.halt(Halt::Violation, Some(cancel_frame("violation"))));
        a.open();
        a.hold_flush(false);
        let all = [run_frame(), cancel_frame("violation")].concat();
        until("the cancel", || a.len() == all.len()).await;
        assert_eq!(a.bytes(), all, "the result was never handed off");
        out.halt(Halt::Terminal, None);
        ended(&out, &a, task).await;
    }

    /// A terminal result withholds the rest of a started result and sends no cancel.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_result_withholds_the_remainder_and_any_cancel() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX, 1]);
        out.enqueue(Kind::Run, run_frame());
        out.enqueue(Kind::Result, result_frame());
        until("a prefix of the result", || {
            a.len() == run_frame().len() + 1
        })
        .await;
        out.halt(Halt::Terminal, None);
        a.open();
        ended(&out, &a, task).await;
        assert_eq!(a.len(), run_frame().len() + 1, "no later byte");
    }

    // ---------------------------------------------------------------- the actual reader, its consumer held

    /// The Gateway's writer and reader over scripted ends: the core writes to [`core`], the writer's adapter is
    /// [`a`]. The reader's consumer is held: it records each decision and acts on nothing. [`host`] is the Host's
    /// ownership as the writer reads it; [`revoked`] counts the first-call abandonments the reader took.
    struct Wired {
        out: Arc<Out>,
        ctl: Arc<RunCtl>,
        a: Adapter,
        host: Arc<AtomicBool>,
        revoked: Arc<AtomicUsize>,
        core: Option<DuplexStream>,
        seen: Arc<Mutex<Vec<Verdict>>>,
        /// The clean ends the held consumer saw: a stream that ended exactly between two frames.
        ends: Arc<AtomicUsize>,
        /// Turns the core's stdout into a failed read.
        trip: Arc<Trip>,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    /// A read failure the test causes at a moment of its choosing.
    #[derive(Default)]
    struct Trip {
        failed: AtomicBool,
        waker: Mutex<Option<Waker>>,
    }

    impl Trip {
        fn fail(&self) {
            self.failed.store(true, Ordering::SeqCst);
            if let Some(waker) = self.waker.lock().unwrap().take() {
                waker.wake();
            }
        }
    }

    /// The core's stdout, which fails its next read once tripped.
    struct Faulty {
        inner: DuplexStream,
        trip: Arc<Trip>,
    }

    impl AsyncRead for Faulty {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            if this.trip.failed.load(Ordering::SeqCst) {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            *this.trip.waker.lock().unwrap() = Some(cx.waker().clone());
            Pin::new(&mut this.inner).poll_read(cx, buf)
        }
    }

    /// A writer, a reader and a held consumer over the same `out`. The `Out` is the caller's, so a test can give it
    /// the real guard's retirement and the real Host's liveness.
    fn wired_over(out: Arc<Out>, ctl: Arc<RunCtl>) -> Wired {
        out.attach();
        let host = Arc::new(AtomicBool::new(true));
        let revoked = Arc::new(AtomicUsize::new(0));
        let a = Adapter::default();
        let (core, stdout) = duplex(64 * 1024);
        let trip = Arc::new(Trip::default());
        let reader = Faulty {
            inner: stdout,
            trip: trip.clone(),
        };
        let (tx, mut rx) = mpsc::channel(1);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let ends = Arc::new(AtomicUsize::new(0));
        let (sink, end_sink) = (seen.clone(), ends.clone());
        let held = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                match frame {
                    Frame::Data(_, ingress) | Frame::Oversize(ingress) | Frame::Broken(ingress) => {
                        sink.lock().unwrap().push(ingress.verdict);
                    }
                    Frame::End(_) => {
                        end_sink.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        });
        let tasks = vec![
            tokio::spawn(write_frames(Box::new(Handle(a.clone())), out.clone())),
            tokio::spawn(read_frames(Box::new(reader), tx, out.clone())),
            held,
        ];
        Wired {
            out,
            ctl,
            a,
            host,
            revoked,
            core: Some(core),
            seen,
            ends,
            trip,
            tasks,
        }
    }

    /// The common wiring: the Host's liveness is a flag the test flips, and the first call's retirement is a count.
    fn wired() -> Wired {
        let ctl = Arc::new(RunCtl::default());
        let _ = ctl.order.set(Arc::new(Mutex::new(())));
        let host = Arc::new(AtomicBool::new(true));
        let revoked = Arc::new(AtomicUsize::new(0));
        let (live, count) = (host.clone(), revoked.clone());
        let out = Arc::new(
            Out::new(
                ctl.clone(),
                Instant::now(),
                Box::new(move || live.load(Ordering::SeqCst)),
            )
            .with_retire(
                Box::new(move |_| {
                    count.fetch_add(1, Ordering::SeqCst);
                }),
                Box::new(|| {}),
            ),
        );
        let mut w = wired_over(out, ctl);
        w.host = host;
        w.revoked = revoked;
        w
    }

    impl Wired {
        async fn send(&mut self, frame: Value) {
            let wire = ToCore::wire(&frame);
            self.core.as_mut().unwrap().write_all(&wire).await.unwrap();
        }

        /// The decisions of the first [`n`] frames, once the reader has taken them.
        async fn verdicts(&self, n: usize) -> Vec<Verdict> {
            let seen = self.seen.clone();
            until("the reader decided", move || {
                seen.lock().unwrap().len() >= n
            })
            .await;
            self.seen.lock().unwrap().clone()
        }

        /// The first valid frame, then the run frame handed off in full and flushed: the active phase.
        async fn active(&mut self) {
            self.send(hello()).await;
            self.verdicts(1).await;
            self.a.script(&[usize::MAX]);
            self.out.enqueue(Kind::Run, run_frame());
            let a = self.a.clone();
            until("the run is flushed", move || a.flushed() >= 1).await;
        }

        /// The held consumer's later answer for call 0, queued as the run loop would queue it.
        fn answer(&self) {
            self.out.enqueue(Kind::Result, result_frame());
        }

        /// Everything ends within a bound: the core closes its stdout, the writer and reader are joined and the
        /// adapter is gone and settled.
        async fn finish(&mut self) {
            self.finish_as(Fate::Settled).await;
        }

        /// As [`finish`](Self::finish), for a writer whose final fate is the given one.
        async fn finish_as(&mut self, fate: Fate) {
            self.out.halt(Halt::Terminal, None);
            self.core = None;
            for task in std::mem::take(&mut self.tasks) {
                tokio::time::timeout(Duration::from_secs(5), task)
                    .await
                    .expect("the task ends")
                    .expect("the task does not panic");
            }
            assert!(self.a.dropped(), "the adapter is dropped");
            assert_eq!(self.out.fate.get(), fate, "the writer's final fate");
        }
    }

    impl Drop for Wired {
        fn drop(&mut self) {
            self.out.halt(Halt::Terminal, None);
            for task in &self.tasks {
                task.abort();
            }
        }
    }

    /// A frame behind the hello, before any run byte, is a pre-run fault decided by the reader: the run frame the
    /// consumer queues afterwards is never handed off and the adapter is never polled.
    #[tokio::test(start_paused = true)]
    async fn an_early_started_is_a_pre_run_fault_decided_before_the_consumer_acts() {
        let mut w = wired();
        w.send(hello()).await;
        w.send(json!({"type": "started"})).await;
        assert_eq!(w.verdicts(2).await, [Verdict::Hello(2), Verdict::Fault]);
        assert_eq!(w.out.prerun(), Some(false), "not a Host stop");
        w.out.enqueue(Kind::Run, run_frame());
        w.a.open();
        w.finish().await;
        assert_eq!((w.a.len(), w.a.polls()), (0, 0), "no byte and no poll");
    }

    /// A call before the first started, with the run fully handed off, is a violation latched at ingress: one cancel
    /// follows the run, and no call was in flight to abandon.
    #[tokio::test(start_paused = true)]
    async fn a_call_before_started_is_a_violation_decided_at_ingress() {
        let mut w = wired();
        w.active().await;
        w.send(call(0)).await;
        assert_eq!(w.verdicts(2).await[1], Verdict::Violation);
        assert!(w.out.violation());
        w.a.open();
        let all = [run_frame(), cancel_frame("violation")].concat();
        let a = w.a.clone();
        until("the cancel", move || a.len() == all.len()).await;
        assert_eq!(
            w.a.bytes(),
            [run_frame(), cancel_frame("violation")].concat()
        );
        assert_eq!(w.revoked.load(Ordering::SeqCst), 0, "no call in flight");
        w.finish().await;
    }

    /// The same early started over a partial run is an active violation, not a pre-run fault: the remainder is
    /// withheld and no cancel is spliced behind the prefix.
    #[tokio::test(start_paused = true)]
    async fn an_early_started_over_a_partial_run_is_a_violation_not_a_fault() {
        let mut w = wired();
        w.send(hello()).await;
        w.verdicts(1).await;
        w.a.script(&[1]);
        w.out.enqueue(Kind::Run, run_frame());
        let a = w.a.clone();
        until("a prefix of run", move || a.len() == 1).await;
        w.send(json!({"type": "started"})).await;
        assert_eq!(w.verdicts(2).await[1], Verdict::Violation);
        assert_eq!(w.out.prerun(), None, "the run is active");
        w.a.open();
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(w.a.bytes(), run_frame()[..1], "only the prefix");
        w.finish().await;
    }

    /// A second call while the first result is partly handed off is a violation latched at ingress. The first call
    /// loses its authority then, and the started result is finished before the one cancel.
    #[tokio::test(start_paused = true)]
    async fn a_second_call_is_a_violation_at_ingress_while_the_first_result_is_partial() {
        let mut w = wired();
        w.active().await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        assert_eq!(
            w.verdicts(3).await[1..],
            [Verdict::Started, Verdict::Call { answer: true }]
        );
        w.a.script(&[1]);
        w.answer();
        let a = w.a.clone();
        let prefix = run_frame().len() + 1;
        until("a prefix of the result", move || a.len() == prefix).await;
        w.send(call(1)).await;
        assert_eq!(w.verdicts(4).await[3], Verdict::Violation);
        assert_eq!(
            w.revoked.load(Ordering::SeqCst),
            1,
            "the first call lost its authority"
        );
        w.a.open();
        let all = [run_frame(), result_frame(), cancel_frame("violation")].concat();
        let a = w.a.clone();
        let total = all.len();
        until("the cancel", move || a.len() == total).await;
        assert_eq!(w.a.bytes(), all, "run, the whole first result, the cancel");
        w.finish().await;
    }

    /// An actual stop after the violation, before the last result byte, ends the drain: the exceptional path does
    /// not publish after the loss.
    #[tokio::test(start_paused = true)]
    async fn an_actual_stop_after_a_violation_ends_the_result_drain() {
        let mut w = wired();
        w.active().await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        w.verdicts(3).await;
        w.a.script(&[1]);
        w.answer();
        let a = w.a.clone();
        let prefix = run_frame().len() + 1;
        until("a prefix of the result", move || a.len() == prefix).await;
        w.send(call(1)).await;
        assert_eq!(w.verdicts(4).await[3], Verdict::Violation);
        w.ctl.stop(Stop::User);
        w.a.open();
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(
            w.a.len(),
            prefix,
            "no byte of the result after the stop, and no cancel"
        );
        w.finish().await;
    }

    /// A terminal result is decided by the reader: the rest of a started result is withheld and no cancel follows,
    /// whatever the held consumer does next.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_result_is_decided_at_ingress_before_the_consumer_acts() {
        let mut w = wired();
        w.active().await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        w.verdicts(3).await;
        w.a.script(&[1]);
        w.answer();
        let a = w.a.clone();
        let prefix = run_frame().len() + 1;
        until("a prefix of the result", move || a.len() == prefix).await;
        w.send(terminal()).await;
        assert_eq!(w.verdicts(4).await[3], Verdict::Result);
        w.a.open();
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(w.a.len(), prefix, "no later byte and no cancel");
        w.finish().await;
    }

    /// The Host's accepted cancellation or end is read at the first poll: no byte of a run goes out after it, even
    /// though no stop has reached the run yet.
    #[tokio::test(start_paused = true)]
    async fn a_host_acceptance_before_the_first_poll_discards_the_run_frame() {
        let mut w = wired();
        w.host.store(false, Ordering::SeqCst);
        w.out.enqueue(Kind::Run, run_frame());
        w.a.open();
        // The writer itself took the frame and refused it, before any halt, stop or cleanup supplied another reason.
        let out = w.out.clone();
        until("the writer took the queued frame", move || {
            out.lock().queue.is_empty()
        })
        .await;
        assert!(!w.out.halted(), "no halt has been supplied");
        assert_eq!((w.a.len(), w.a.polls()), (0, 0), "no poll and no byte");
        w.finish().await;
        assert_eq!((w.a.len(), w.a.polls()), (0, 0), "no poll and no byte");
    }

    /// The same acceptance during a partial run withholds the remainder at the next poll.
    #[tokio::test(start_paused = true)]
    async fn a_host_acceptance_during_a_partial_run_withholds_the_remainder() {
        let mut w = wired();
        w.a.script(&[1]);
        w.out.enqueue(Kind::Run, run_frame());
        let a = w.a.clone();
        until("a prefix of run", move || a.len() == 1).await;
        w.host.store(false, Ordering::SeqCst);
        w.a.open();
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(w.a.bytes(), run_frame()[..1], "only the prefix");
        w.finish().await;
    }

    /// The run's stop, taken in the Host's own order, reaches the writer before any watcher has run: a partial run
    /// is withheld, and a stop before the first byte discards the frame for good (the run ends pre-run).
    #[tokio::test(start_paused = true)]
    async fn a_stop_in_the_hosts_order_reaches_the_writer_before_any_watcher() {
        let mut w = wired();
        w.a.script(&[1]);
        w.out.enqueue(Kind::Run, run_frame());
        let a = w.a.clone();
        until("a prefix of run", move || a.len() == 1).await;
        w.ctl.stop(Stop::User);
        assert_eq!(w.out.prerun(), None, "a prefix makes the run active");
        w.a.open();
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(w.a.bytes(), run_frame()[..1], "only the prefix, no cancel");
        w.finish().await;

        let mut w = wired();
        w.out.enqueue(Kind::Run, run_frame());
        let a = w.a.clone();
        until("the first poll", move || a.polls() == 1).await;
        w.ctl.stop(Stop::Shutdown);
        assert_eq!(w.out.prerun(), Some(true), "a Host stop before any byte");
        w.a.open();
        w.finish().await;
        assert_eq!(
            (w.a.len(), w.a.polls()),
            (0, 1),
            "no byte and no later poll"
        );
    }

    /// The preparation deadline withholds the remainder of a blocked run at its own bounded wake, without the
    /// consumer's help and without the adapter making progress.
    #[tokio::test(start_paused = true)]
    async fn the_preparation_deadline_withholds_a_blocked_run_remainder() {
        let mut w = wired();
        w.a.script(&[1]);
        w.out.enqueue(Kind::Run, run_frame());
        let a = w.a.clone();
        until("a prefix of run", move || a.len() == 1).await;
        tokio::time::sleep(PREPARATION + Duration::from_millis(5)).await;
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(w.a.bytes(), run_frame()[..1], "only the prefix");
        w.finish().await;
    }

    /// The next call is valid from the last byte of the first result, while that result's flush is still pending: the
    /// slot is released at the byte, not at the flush.
    #[tokio::test(start_paused = true)]
    async fn the_next_call_is_valid_from_the_last_result_byte_before_its_flush() {
        let mut w = wired();
        w.active().await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        w.verdicts(3).await;
        w.a.hold_flush(true);
        w.a.open();
        w.answer();
        let a = w.a.clone();
        let both = run_frame().len() + result_frame().len();
        until("the whole result", move || a.len() == both).await;
        assert_eq!(w.a.flushed(), 1, "only the run's flush completed");
        w.send(call(1)).await;
        assert_eq!(w.verdicts(4).await[3], Verdict::Call { answer: true });
        assert!(!w.out.violation());
        assert_eq!(w.revoked.load(Ordering::SeqCst), 0);
        w.a.hold_flush(false);
        w.finish().await;
    }

    /// After the result's flush failed (a failed fate, no halt) the next call is valid but unanswered: the slot freed
    /// at the last result byte does not admit work to a broken writer.
    #[tokio::test(start_paused = true)]
    async fn a_call_after_a_failed_result_flush_is_valid_but_not_answered() {
        let mut w = wired();
        w.active().await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        w.verdicts(3).await;
        w.a.hold_flush(true);
        w.a.open();
        w.answer();
        let a = w.a.clone();
        let both = run_frame().len() + result_frame().len();
        until("the whole result", move || a.len() == both).await;
        w.a.fail_flush();
        w.a.hold_flush(false);
        let fate = w.out.fate.clone();
        until("the flush failed", move || fate.get() == Fate::Failed).await;
        assert!(!w.out.halted(), "a failed flush supplies no halt");
        w.send(call(1)).await;
        assert_eq!(w.verdicts(4).await[3], Verdict::Call { answer: false });
        assert!(!w.out.violation());
        assert_eq!(w.revoked.load(Ordering::SeqCst), 0);
        w.finish_as(Fate::Failed).await;
    }

    /// A call that crossed the cancel is valid but unanswered, not a violation.
    #[tokio::test(start_paused = true)]
    async fn a_call_that_crossed_the_cancel_is_valid_but_not_answered() {
        let mut w = wired();
        w.active().await;
        w.send(json!({"type": "started"})).await;
        w.verdicts(2).await;
        w.ctl.stop(Stop::User);
        w.send(call(0)).await;
        assert_eq!(w.verdicts(3).await[2], Verdict::Call { answer: false });
        assert!(!w.out.violation());
        w.a.open();
        let all = [run_frame(), cancel_frame("user")].concat();
        let a = w.a.clone();
        let total = all.len();
        until("the cancel", move || a.len() == total).await;
        assert_eq!(w.a.bytes(), all, "run, then exactly one cancel");
        w.finish().await;
    }

    /// An oversize header is decided when it is read: a fault before any run byte, a violation after.
    #[tokio::test(start_paused = true)]
    async fn an_oversize_header_is_decided_at_ingress() {
        let over = (MAX_FRAME as u32 + 1).to_be_bytes();
        let mut w = wired();
        w.send(hello()).await;
        w.core.as_mut().unwrap().write_all(&over).await.unwrap();
        assert_eq!(w.verdicts(2).await, [Verdict::Hello(2), Verdict::Fault]);
        w.finish().await;

        let mut w = wired();
        w.active().await;
        w.core.as_mut().unwrap().write_all(&over).await.unwrap();
        assert_eq!(w.verdicts(2).await[1], Verdict::Violation);
        w.finish().await;
    }

    // ---------------------------------------------------------------- the direction cap at the actual sender

    /// The wire length of a result frame with no padding.
    fn base() -> usize {
        ToCore::wire(&json!({"type": "tool_result", "call_id": 0, "outcome": {"pad": ""}})).len()
    }

    /// A result frame of exactly [`wire`] bytes on the wire.
    fn padded(wire: usize) -> Value {
        json!({"type": "tool_result", "call_id": 0, "outcome": {"pad": "x".repeat(wire - base())}})
    }

    /// Wire lengths that add up to [`room`], none over the frame cap.
    fn chunks(room: u64) -> Vec<usize> {
        let most = MAX_FRAME as u64 + 4;
        let n = room.div_ceil(most);
        (0..n)
            .map(|i| (room / n + u64::from(i < room % n)) as usize)
            .collect()
    }

    /// The run and then results through the real [`ToCore`], [`used`] bytes in all, all handed off to the adapter.
    async fn spent(used: u64) -> (Arc<Out>, Adapter, tokio::task::JoinHandle<()>, ToCore) {
        let (out, a, task) = rig();
        a.open();
        let mut to_core = ToCore { out: out.clone() };
        to_core.send(Kind::Run, run_value());
        for wire in chunks(used - run_frame().len() as u64) {
            to_core.send(Kind::Result, padded(wire));
        }
        let probe = a.clone();
        until("everything handed off", move || probe.len() as u64 == used).await;
        (out, a, task, to_core)
    }

    /// A cancel that fits the direction cap to the byte is handed off, and nothing goes beyond the cap.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_that_exactly_fits_the_total_is_handed_off() {
        let cancel = cancel_frame("user");
        let (out, a, task, mut to_core) = spent(MAX_TOTAL - cancel.len() as u64).await;
        assert!(!to_core.cancel(Why::User), "the run is active");
        let probe = a.clone();
        until("the cancel", move || probe.len() as u64 == MAX_TOTAL).await;
        assert!(a.bytes().ends_with(&cancel), "the cancel is the last frame");
        assert_eq!(out.lock().sent, MAX_TOTAL, "exactly the cap");
        to_core.close();
        ended(&out, &a, task).await;
        assert_eq!(a.len() as u64, MAX_TOTAL, "nothing beyond the cap");
    }

    /// A cancel one byte over the cap is not sent and not retried: the input is closed after what is owed.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_over_the_total_is_not_sent_and_closes_the_input() {
        let cancel = cancel_frame("user");
        let used = MAX_TOTAL - cancel.len() as u64 + 1;
        let (out, a, task, mut to_core) = spent(used).await;
        assert!(!to_core.cancel(Why::User));
        ended(&out, &a, task).await;
        assert_eq!(a.len() as u64, used, "no cancel byte");
        assert!(!a.bytes().ends_with(&cancel));
        assert_eq!(out.lock().sent, used, "the cap was not passed");
    }

    /// A result the cap refuses is never written; the violation's one cancel still fits and follows it.
    #[tokio::test(start_paused = true)]
    async fn a_result_over_the_total_is_refused_and_violates_with_one_cancel() {
        let cancel = cancel_frame("violation");
        let (out, a, task, mut to_core) = spent(MAX_TOTAL - cancel.len() as u64).await;
        to_core.send(Kind::Result, padded(base()));
        assert!(out.violation());
        let probe = a.clone();
        until("the cancel", move || probe.len() as u64 == MAX_TOTAL).await;
        let bytes = a.bytes();
        assert!(bytes.ends_with(&cancel));
        assert_eq!(
            bytes
                .windows(cancel.len())
                .filter(|w| *w == &cancel[..])
                .count(),
            1,
            "one cancel, no recursion"
        );
        to_core.close();
        ended(&out, &a, task).await;
    }

    /// The same refusal with no room left for a cancel: neither frame is written, and the input is closed.
    #[tokio::test(start_paused = true)]
    async fn a_result_over_the_total_without_room_for_a_cancel_sends_neither() {
        let cancel = cancel_frame("violation");
        let used = MAX_TOTAL - cancel.len() as u64 + 1;
        let (out, a, task, mut to_core) = spent(used).await;
        to_core.send(Kind::Result, padded(base()));
        assert!(out.violation());
        ended(&out, &a, task).await;
        assert_eq!(a.len() as u64, used, "no byte after the cap");
        assert_eq!(out.lock().sent, used, "the cap was not passed");
    }

    /// A body exactly at the frame cap is handed off; one byte over is refused as a violation.
    #[tokio::test(start_paused = true)]
    async fn a_frame_over_the_frame_cap_is_refused_and_one_at_the_cap_is_not() {
        let (out, a, task) = rig();
        a.open();
        let mut to_core = ToCore { out: out.clone() };
        to_core.send(Kind::Run, run_value());
        let at_cap = MAX_FRAME + 4;
        to_core.send(Kind::Result, padded(at_cap));
        let first = run_frame().len() + at_cap;
        let probe = a.clone();
        until("the frame at the cap", move || probe.len() == first).await;
        assert!(!out.violation());
        to_core.send(Kind::Result, padded(at_cap + 1));
        assert!(out.violation());
        let cancel = cancel_frame("violation");
        let probe = a.clone();
        let all = first + cancel.len();
        until("the cancel", move || probe.len() == all).await;
        assert!(a.bytes().ends_with(&cancel), "only the cancel follows");
        to_core.close();
        ended(&out, &a, task).await;
    }

    /// server-scale S7: a `run` frame exactly at its own cap is handed off; one byte over is refused as a violation, and
    /// nothing of it is written.
    #[tokio::test(start_paused = true)]
    async fn a_run_frame_over_its_cap_is_refused_and_one_at_the_cap_is_not() {
        let run = |body: usize| {
            let mut frame = (body as u32).to_be_bytes().to_vec();
            frame.resize(4 + body, b' ');
            frame
        };
        let (out, a, task) = rig();
        a.open();
        out.enqueue(Kind::Run, run(MAX_RUN_FRAME));
        let probe = a.clone();
        until("the run frame at its cap", move || {
            probe.len() == 4 + MAX_RUN_FRAME
        })
        .await;
        assert!(!out.violation());
        ToCore { out: out.clone() }.close();
        ended(&out, &a, task).await;
        let (out, a, task) = rig();
        a.open();
        out.enqueue(Kind::Run, run(MAX_RUN_FRAME + 1));
        assert!(out.violation());
        ToCore { out: out.clone() }.close();
        ended(&out, &a, task).await;
        assert_eq!(a.len(), 0, "no byte of the refused run frame");
    }

    // ------------------------------------------------ invalid inputs by phase (O-F2, O-F3), the consumer held

    /// How much of the run frame the writer had handed off when the input arrived.
    #[derive(Clone, Copy, Debug)]
    enum Phase {
        Zero,
        Partial,
        Full,
    }

    /// How an input was cut short: a partial header then the end, a whole header with a partial body then the end,
    /// a failed read between frames, a failed read inside a body.
    #[derive(Clone, Copy, Debug)]
    enum Cut {
        Header,
        Body,
        Read,
        ReadInBody,
    }

    /// A wired run brought to `phase`, its hello decided, the consumer held.
    async fn at(phase: Phase) -> Wired {
        match phase {
            Phase::Full => {
                let mut w = wired();
                w.active().await;
                w
            }
            Phase::Zero | Phase::Partial => {
                let mut w = wired();
                w.send(hello()).await;
                w.verdicts(1).await;
                if matches!(phase, Phase::Partial) {
                    w.a.script(&[1]);
                    w.out.enqueue(Kind::Run, run_frame());
                    let a = w.a.clone();
                    until("a prefix of run", move || a.len() == 1).await;
                }
                w
            }
        }
    }

    async fn cut(w: &mut Wired, how: Cut) {
        let mut part = 10u32.to_be_bytes().to_vec();
        part.extend_from_slice(b"abc");
        match how {
            Cut::Header => {
                w.core.as_mut().unwrap().write_all(&[0, 0]).await.unwrap();
                w.core = None;
            }
            Cut::Body => {
                w.core.as_mut().unwrap().write_all(&part).await.unwrap();
                w.core = None;
            }
            Cut::Read => w.trip.fail(),
            Cut::ReadInBody => {
                w.core.as_mut().unwrap().write_all(&part).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
                w.trip.fail();
            }
        }
    }

    /// An invalid input is decided by the reader as it is seen: a pre-run fault at zero handoff, an active violation
    /// after the first byte, each effective before the held consumer acts and with nothing more handed off.
    async fn invalid_is_decided_at_ingress(phase: Phase, how: Cut) {
        let mut w = at(phase).await;
        cut(&mut w, how).await;
        let verdict = w.verdicts(2).await[1];
        let label = format!("{phase:?} {how:?}");
        match phase {
            Phase::Zero => {
                assert_eq!(verdict, Verdict::Fault, "{label}");
                assert_eq!(w.out.prerun(), Some(false), "{label}: not a Host stop");
                w.out.enqueue(Kind::Run, run_frame());
                w.a.open();
                w.finish().await;
                assert_eq!(
                    (w.a.len(), w.a.polls()),
                    (0, 0),
                    "{label}: no byte and no poll"
                );
            }
            Phase::Partial => {
                assert_eq!(verdict, Verdict::Violation, "{label}");
                assert_eq!(w.out.prerun(), None, "{label}: the run is active");
                assert!(w.out.violation(), "{label}");
                let a = w.a.clone();
                until("the writer closed", move || a.dropped()).await;
                assert_eq!(w.a.bytes(), run_frame()[..1], "{label}: only the prefix");
                w.finish().await;
            }
            Phase::Full => {
                assert_eq!(verdict, Verdict::Violation, "{label}");
                assert!(w.out.violation(), "{label}");
                w.a.open();
                let all = [run_frame(), cancel_frame("violation")].concat();
                let (a, total) = (w.a.clone(), all.len());
                until("the cancel", move || a.len() == total).await;
                assert_eq!(w.a.bytes(), all, "{label}: the run, then one cancel");
                w.finish().await;
            }
        }
        assert_eq!(
            w.ends.load(Ordering::SeqCst),
            1,
            "{label}: the stream's end follows the decision and decides nothing"
        );
    }

    /// O-F3: a truncated header, a header with a truncated body and a failed read are invalid inputs, not a clean
    /// end, at zero, partial and full handoff alike.
    #[tokio::test(start_paused = true)]
    async fn an_interrupted_frame_is_an_invalid_input_in_every_phase() {
        for phase in [Phase::Zero, Phase::Partial, Phase::Full] {
            for how in [Cut::Header, Cut::Body, Cut::Read, Cut::ReadInBody] {
                invalid_is_decided_at_ingress(phase, how).await;
            }
        }
    }

    /// O-F3 control: the stream ending exactly between two frames is a clean end. It decides nothing, halts nothing
    /// and is not taken for the process's exit.
    #[tokio::test(start_paused = true)]
    async fn a_clean_end_between_frames_decides_nothing() {
        for phase in [Phase::Zero, Phase::Partial, Phase::Full] {
            let mut w = at(phase).await;
            w.core = None;
            let ends = w.ends.clone();
            until("the clean end was seen", move || {
                ends.load(Ordering::SeqCst) == 1
            })
            .await;
            assert_eq!(
                w.seen.lock().unwrap().len(),
                1,
                "{phase:?}: only the hello was decided"
            );
            assert!(
                !w.out.halted() && !w.out.violation() && w.out.prerun().is_none(),
                "{phase:?}: nothing was decided or halted"
            );
            w.finish().await;
        }
    }

    /// O-F2: a terminal result before the run frame is fully handed off is out of order, decided at ingress with the
    /// consumer held: an irrevocable pre-run fault at zero, an active violation at a prefix.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_result_before_the_run_is_complete_is_invalid_at_ingress() {
        let mut w = at(Phase::Zero).await;
        w.send(terminal()).await;
        assert_eq!(w.verdicts(2).await[1], Verdict::Fault);
        assert_eq!(w.out.prerun(), Some(false), "not a Host stop, not a result");
        w.out.enqueue(Kind::Run, run_frame());
        w.a.open();
        w.finish().await;
        assert_eq!((w.a.len(), w.a.polls()), (0, 0), "no byte and no poll");

        let mut w = at(Phase::Partial).await;
        w.send(terminal()).await;
        assert_eq!(w.verdicts(2).await[1], Verdict::Violation);
        assert_eq!(w.out.prerun(), None, "a prefix makes the run active");
        assert!(w.out.violation());
        let a = w.a.clone();
        until("the writer closed", move || a.dropped()).await;
        assert_eq!(w.a.bytes(), run_frame()[..1], "only the prefix, no cancel");
        w.finish().await;
    }

    /// O-F2: a rejection after the whole run frame was handed off is a valid terminal even though no `started` came:
    /// no violation, no cancel, everything not yet handed off withheld.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_result_after_the_whole_run_is_a_valid_rejection_without_started() {
        let mut w = at(Phase::Full).await;
        w.send(terminal()).await;
        assert_eq!(w.verdicts(2).await[1], Verdict::Result);
        assert!(!w.out.violation());
        assert_eq!(w.out.prerun(), None);
        w.out.enqueue(Kind::Result, result_frame());
        w.a.open();
        w.finish().await;
        assert_eq!(
            w.a.bytes(),
            run_frame(),
            "no cancel and nothing after the run"
        );
    }

    /// O-F2: the second call and the terminal result keep their arrival order. A violation first stays the violation
    /// when the terminal follows; a terminal first drains the later call without a violation.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_result_and_a_second_call_are_decided_in_arrival_order() {
        let mut w = at(Phase::Full).await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        w.send(call(1)).await;
        w.send(terminal()).await;
        assert_eq!(
            w.verdicts(5).await[1..],
            [
                Verdict::Started,
                Verdict::Call { answer: true },
                Verdict::Violation,
                Verdict::Result
            ]
        );
        assert!(w.out.violation(), "the violation survives the terminal");
        assert_eq!(
            w.revoked.load(Ordering::SeqCst),
            1,
            "the first call was retired once, at the violation"
        );
        w.finish().await;

        let mut w = at(Phase::Full).await;
        w.send(json!({"type": "started"})).await;
        w.send(call(0)).await;
        w.send(terminal()).await;
        w.send(call(1)).await;
        assert_eq!(
            w.verdicts(5).await[1..],
            [
                Verdict::Started,
                Verdict::Call { answer: true },
                Verdict::Result,
                Verdict::Drained(true)
            ]
        );
        assert!(!w.out.violation(), "a call after the terminal is drained");
        assert_eq!(
            w.revoked.load(Ordering::SeqCst),
            1,
            "the first call was retired at the terminal result"
        );
        w.finish().await;
    }

    // ------------------------------------------------ the first call under the real guard (O-F1), the consumer held

    #[derive(Clone, Copy, Debug)]
    enum Event {
        Terminal,
        SecondCall,
    }

    /// The decision the event takes at ingress, observed through the held consumer's own record.
    async fn bring(w: &mut Wired, event: Event) {
        match event {
            Event::Terminal => {
                w.send(terminal()).await;
                assert_eq!(w.verdicts(4).await[3], Verdict::Result, "{event:?}");
            }
            Event::SecondCall => {
                w.send(call(1)).await;
                assert_eq!(w.verdicts(4).await[3], Verdict::Violation, "{event:?}");
            }
        }
    }

    /// The run's order and owner, the real guard's retirement and wake, over one real downstream scope; a writer, a
    /// reader and a held consumer (which acts on nothing).
    fn real_wired(ds: &Arc<Downstream>, scope: &RequestScope<'_>) -> Wired {
        let ctl = Arc::new(RunCtl::default());
        assert!(ctl.order.set(scope.owner().order.clone()).is_ok());
        assert!(ctl.owner.set(scope.owner().clone()).is_ok());
        let (retiring, waking, retired) = (ds.clone(), ds.clone(), scope.owner().clone());
        let out = Arc::new(
            Out::new(ctl.clone(), Instant::now(), Box::new(|| true)).with_retire(
                Box::new(move |held| {
                    let _ = retiring.retire_owner(&retired, held);
                }),
                Box::new(move || waking.wake_guard()),
            ),
        );
        wired_over(out, ctl)
    }

    /// Polls the pending downstream operation (what the run loop's consumer would do), bounded, until `cond`.
    async fn drive<F: Future + Unpin>(call: &mut F, cond: impl Fn() -> bool) -> Option<F::Output> {
        for _ in 0..300 {
            tokio::select! {
                biased;
                r = &mut *call => return Some(r),
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if cond() {
                return None;
            }
        }
        panic!("the condition was not reached in the bound");
    }

    /// O-F1, no reply before the event. The first downstream tool call is genuinely unanswered by the recipient when
    /// the terminal result or the second call is accepted at ingress, with the run-loop consumer held and the pending
    /// call not polled. The real guard shows the retirement at once: the scope is abandoned, the cancellation is
    /// owed, a later reply is discarded (late) and no further work of the scope is handed off.
    #[tokio::test(start_paused = true)]
    async fn an_event_retires_an_unanswered_first_tool_call_in_the_hosts_order() {
        for event in [Event::Terminal, Event::SecondCall] {
            let seen: Arc<Mutex<Option<Value>>> = Arc::default();
            let capture = seen.clone();
            let (ds, probe) = downstream_with(Box::new(move |m| {
                *capture.lock().unwrap() = Some(m.clone());
                vec![]
            }));
            let ds = Arc::new(ds);
            warm(&ds).await;
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = real_wired(&ds, &scope);
            w.active().await;
            w.send(json!({"type": "started"})).await;
            w.send(call(0)).await;
            w.verdicts(3).await;
            let receipt = scope.relay();
            let target = echo_target();
            let mut first = Box::pin(scope.call_tool(&target, echo_params()));
            let calls = probe.calls.clone();
            assert!(
                drive(&mut first, move || calls.load(Ordering::SeqCst) == 1)
                    .await
                    .is_none(),
                "{event:?}: the recipient has the call and does not answer it"
            );
            assert!(!scope.owner().abandoned(), "{event:?}: not retired before");
            assert!(receipt.reply().is_none(), "{event:?}");

            // C-F4: a controlled barrier before commitment. The guard's writer is held at the entry of each delivery, so
            // the cancellation the event owes is built and queued but cannot commit (and leave the in-flight table) until
            // it is released. The counters give the exact ledger around it.
            let counters = ds.counters();
            let (calls_before, cancels_before) = (
                counters.tools_call.load(Ordering::SeqCst),
                counters.cancelled.load(Ordering::SeqCst),
            );
            let entered = ds.guard().hold.writer_entered.load(Ordering::SeqCst);
            ds.guard().hold.writer.send_replace(true);
            bring(&mut w, event).await;
            // The pending call has not been polled since: only the ingress decision acted.
            assert!(scope.owner().abandoned(), "{event:?}: retired at ingress");
            let held = ds.clone();
            until(
                "the writer holds the owed cancellation at the barrier",
                move || held.guard().hold.writer_entered.load(Ordering::SeqCst) > entered,
            )
            .await;
            assert!(
                ds.guard().owed_cancel(scope.owner()).is_some(),
                "{event:?}: owed and uncommitted while the barrier holds"
            );
            assert_eq!(
                (
                    probe.cancels.load(Ordering::SeqCst),
                    counters.cancelled.load(Ordering::SeqCst)
                ),
                (0, cancels_before),
                "{event:?}: nothing was sent behind the barrier"
            );

            // While it is owed: the later reply is classified late, the receipt and effect state are unchanged and no
            // further work is accepted or sent.
            let id = seen
                .lock()
                .unwrap()
                .clone()
                .expect("the recipient saw the call");
            probe.inject.send(reply_for(&id, 4)).await.unwrap();
            let late = ds.clone();
            until("the later reply was classified", move || late.late() == 1).await;
            assert!(receipt.reply().is_none(), "{event:?}: no receipt");
            assert!(scope.reply().is_none(), "{event:?}");
            assert_eq!(
                receipt.state(),
                crate::result::OUTCOME_UNKNOWN,
                "{event:?}: the later reply replaced nothing"
            );
            let again = scope.call_tool(&target, echo_params()).await;
            assert!(again.is_err(), "{event:?}: no further work is accepted");
            assert_eq!(
                probe.calls.load(Ordering::SeqCst),
                1,
                "{event:?}: none sent"
            );
            assert!(
                ds.guard().owed_cancel(scope.owner()).is_some(),
                "{event:?}: still owed after all of that"
            );

            // Released: the one cancellation is sent, observed by the independent recipient, and no longer owed.
            ds.guard().hold.writer.send_replace(false);
            let cancels = probe.cancels.clone();
            until("the owed cancellation reached the recipient", move || {
                cancels.load(Ordering::SeqCst) == 1
            })
            .await;
            assert!(
                ds.guard().owed_cancel(scope.owner()).is_none(),
                "{event:?}: committed, no longer owed"
            );
            drop(first);
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                (
                    probe.calls.load(Ordering::SeqCst),
                    probe.cancels.load(Ordering::SeqCst),
                    ds.late(),
                    receipt.state(),
                ),
                (1, 1, 1, crate::result::OUTCOME_UNKNOWN),
                "{event:?}: one send, one cancellation, one late reply, effect unknown"
            );
            assert_eq!(
                (
                    counters.tools_call.load(Ordering::SeqCst) - calls_before,
                    counters.cancelled.load(Ordering::SeqCst) - cancels_before,
                ),
                (0, 1),
                "{event:?}: the ledger gained exactly the one cancellation"
            );
            w.finish().await;
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }

    /// O-F1, reply before the event. A complete reply the guard accepted earlier stays the receipt when the event
    /// retires the scope: the state stays `response_received`, and nothing replaces it later.
    #[tokio::test(start_paused = true)]
    async fn an_earlier_accepted_reply_survives_the_event() {
        for event in [Event::Terminal, Event::SecondCall] {
            let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 4)]));
            let ds = Arc::new(ds);
            warm(&ds).await;
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = real_wired(&ds, &scope);
            w.active().await;
            w.send(json!({"type": "started"})).await;
            w.send(call(0)).await;
            w.verdicts(3).await;
            let receipt = scope.relay();
            let target = echo_target();
            let mut first = Box::pin(scope.call_tool(&target, echo_params()));
            let answered = drive(&mut first, || false).await;
            assert!(
                matches!(answered, Some(Ok(_))),
                "{event:?}: the reply was accepted before the event"
            );
            assert!(receipt.reply().is_some(), "{event:?}");

            bring(&mut w, event).await;
            assert!(scope.owner().abandoned(), "{event:?}");
            assert_eq!(
                receipt.state(),
                RESPONSE_RECEIVED,
                "{event:?}: the earlier receipt is kept"
            );
            assert!(receipt.reply().is_some(), "{event:?}");
            w.finish().await;
            drop(first);
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }

    /// O-F1, a discovery operation that is genuinely unresolved: its decision is issued and the guard writer's first
    /// poll is held, so nothing was sent. The event retires it in the same order: when the writer is released it
    /// refuses, and no discovery send is ever counted.
    #[tokio::test(start_paused = true)]
    async fn an_event_retires_an_unsent_first_discovery_operation() {
        for event in [Event::Terminal, Event::SecondCall] {
            let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 4)]));
            let ds = Arc::new(ds);
            warm(&ds).await;
            let lists = ds.counters().tools_list.load(Ordering::Relaxed);
            ds.guard().hold.writer.send_replace(true);
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = real_wired(&ds, &scope);
            w.active().await;
            w.send(json!({"type": "started"})).await;
            w.send(call(0)).await;
            w.verdicts(3).await;
            let target = Target::Server("synth".into());
            let mut first = Box::pin(scope.list_tools(&target, None));
            let owner = scope.owner().clone();
            assert!(
                drive(&mut first, move || owner.pending_op().is_some())
                    .await
                    .is_none(),
                "{event:?}: the decision is issued and the writer is held"
            );
            assert_eq!(scope.owner().requests(), 0, "{event:?}: nothing was sent");

            bring(&mut w, event).await;
            assert!(scope.owner().abandoned(), "{event:?}");
            assert!(
                scope.owner().pending_op().is_none(),
                "{event:?}: the unused decision was retired by the event"
            );
            ds.guard().hold.writer.send_replace(false);
            let result = first.await;
            assert!(result.is_err(), "{event:?}: the retired operation fails");
            assert_eq!(
                ds.counters().tools_list.load(Ordering::Relaxed),
                lists,
                "{event:?}: no discovery was sent after the event"
            );
            assert_eq!(scope.owner().requests(), 0, "{event:?}");
            w.finish().await;
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }

    // ------------------------------------------------ the Host's own acceptance, observed on the real guard (O-F4)

    /// A real Host guard in front of a real downstream: the run's scope is bound to the Host's active request, and the
    /// Host's cancel or session end is accepted by the actual guard, not supplied as a flag.
    struct HostSide {
        handle: HostHandle,
        host_in: DuplexStream,
        _rmcp: (ReadHalf<SimplexStream>, WriteHalf<SimplexStream>),
        _host_out: DuplexStream,
    }

    async fn host_side(ds: &Downstream, exact: bool) -> HostSide {
        let (mut host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let answer: Answer = Arc::new(|_, _| b"{}\n".to_vec());
        let guard = HostGuard::for_policy(guard_in, guard_out, answer, exact);
        assert!(ds.attach(&guard.handle), "the downstream is bound once");
        let mut line =
            serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"message": "synthetic"}}}))
            .unwrap();
        line.push(b'\n');
        host_in.write_all(&line).await.unwrap();
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        HostSide {
            handle: guard.handle,
            host_in,
            _rmcp: (guard.rmcp_input, guard.rmcp_output),
            _host_out: host_out,
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Accept {
        Cancel,
        End,
    }

    /// The Host's stop reaches the actual guard; returns once the guard itself shows the request no longer live.
    async fn accept(host: &mut HostSide, owner: &Arc<RequestBudget>, how: Accept) {
        match how {
            Accept::Cancel => {
                let mut line = serde_json::to_vec(&json!({"jsonrpc": "2.0",
                    "method": "notifications/cancelled", "params": {"requestId": 1}}))
                .unwrap();
                line.push(b'\n');
                host.host_in.write_all(&line).await.unwrap();
            }
            Accept::End => host.handle.end(SessionEnd::Eof),
        }
        let owner = owner.clone();
        until("the guard accepted the Host's stop", move || {
            !owner.host_live()
        })
        .await;
    }

    /// The Host's liveness is the real guard's, the writer wakes on the Host guard's own signal, and no halt, stop or
    /// cleanup is supplied by the test before the observation.
    fn host_wired(scope: &RequestScope<'_>) -> Wired {
        let ctl = Arc::new(RunCtl::default());
        assert!(ctl.order.set(scope.owner().order.clone()).is_ok());
        assert!(ctl.owner.set(scope.owner().clone()).is_ok());
        let live = scope.owner().clone();
        let out = Arc::new(
            Out::new(
                ctl.clone(),
                Instant::now(),
                Box::new(move || live.host_live()),
            )
            .with_host(scope.owner().host_watch()),
        );
        wired_over(out, ctl)
    }

    /// O-F4, before the first controllable handoff. The guard accepts the Host's cancel or end first; the run frame is
    /// queued afterwards over an adapter that would take everything. The writer itself refuses it (it consumed the
    /// frame), with no halt, stop or cleanup supplied, no poll and no byte.
    #[tokio::test(start_paused = true)]
    async fn the_guards_acceptance_withholds_the_run_frame_before_its_first_poll() {
        for exact in [false, true] {
            for how in [Accept::Cancel, Accept::End] {
                let (ds, probe) = downstream_with(Box::new(|_| vec![]));
                let mut host = host_side(&ds, exact).await;
                let scope = ds.begin(Instant::now() + BACKSTOP);
                assert!(scope.owner().host_live(), "bound to the active request");
                let mut w = host_wired(&scope);
                accept(&mut host, scope.owner(), how).await;
                w.out.enqueue(Kind::Run, run_frame());
                w.a.open();
                let out = w.out.clone();
                until("the writer took and refused the frame", move || {
                    out.lock().queue.is_empty()
                })
                .await;
                assert!(!w.out.halted(), "{exact} {how:?}: nothing supplied a halt");
                assert!(w.ctl.stop.borrow().is_none(), "{exact} {how:?}: no stop");
                assert_eq!(
                    (w.a.len(), w.a.polls()),
                    (0, 0),
                    "{exact} {how:?}: no poll and no byte"
                );
                w.finish().await;
                drop(scope);
                ds.shutdown().await;
                probe.settled().await;
            }
        }
    }

    /// O-F4, inside the run frame. The writer is parked in its adapter after a positive prefix; the guard accepts the
    /// Host's stop. The Host guard's own signal wakes the writer, which withholds the remainder, observes the flush of
    /// the accepted prefix and ends settled. The test never opens the adapter, halts, stops or cleans up first.
    #[tokio::test(start_paused = true)]
    async fn the_guards_acceptance_wakes_a_parked_writer_and_withholds_the_remainder() {
        for exact in [false, true] {
            for how in [Accept::Cancel, Accept::End] {
                let (ds, probe) = downstream_with(Box::new(|_| vec![]));
                let mut host = host_side(&ds, exact).await;
                let scope = ds.begin(Instant::now() + BACKSTOP);
                let mut w = host_wired(&scope);
                w.send(hello()).await;
                w.verdicts(1).await;
                w.a.script(&[1]);
                w.out.enqueue(Kind::Run, run_frame());
                let a = w.a.clone();
                until("a prefix of run", move || a.len() == 1).await;
                accept(&mut host, scope.owner(), how).await;
                let a = w.a.clone();
                until("the writer closed itself", move || a.dropped()).await;
                assert!(!w.out.halted(), "{exact} {how:?}: nothing supplied a halt");
                assert!(w.ctl.stop.borrow().is_none(), "{exact} {how:?}");
                assert_eq!(w.a.bytes(), run_frame()[..1], "{exact} {how:?}: the prefix");
                assert_eq!(w.a.flushed(), 1, "{exact} {how:?}: the prefix was observed");
                w.finish().await;
                drop(scope);
                ds.shutdown().await;
                probe.settled().await;
            }
        }
    }

    /// O-F4, inside an ordinary result and inside a violation's drain. The guard accepts the Host's stop after a
    /// positive prefix of the first result: the remainder is withheld in both, and no cancel follows.
    #[tokio::test(start_paused = true)]
    async fn the_guards_acceptance_ends_an_ordinary_and_a_violation_result_drain() {
        for violation in [false, true] {
            for how in [Accept::Cancel, Accept::End] {
                let (ds, probe) = downstream_with(Box::new(|_| vec![]));
                let mut host = host_side(&ds, true).await;
                let scope = ds.begin(Instant::now() + BACKSTOP);
                let mut w = host_wired(&scope);
                w.active().await;
                w.send(json!({"type": "started"})).await;
                w.send(call(0)).await;
                w.verdicts(3).await;
                w.a.script(&[1]);
                w.answer();
                let prefix = run_frame().len() + 1;
                let a = w.a.clone();
                until("a prefix of the result", move || a.len() == prefix).await;
                if violation {
                    w.send(call(1)).await;
                    assert_eq!(w.verdicts(4).await[3], Verdict::Violation);
                }
                accept(&mut host, scope.owner(), how).await;
                let a = w.a.clone();
                until("the writer closed itself", move || a.dropped()).await;
                assert_eq!(
                    w.a.len(),
                    prefix,
                    "{violation} {how:?}: no later byte and no cancel"
                );
                assert!(w.ctl.stop.borrow().is_none(), "{violation} {how:?}");
                w.finish().await;
                drop(scope);
                ds.shutdown().await;
                probe.settled().await;
            }
        }
    }

    /// O-F4, after the last controllable handoff. Every byte of the run frame is handed off and its flush is pending;
    /// the guard accepts the Host's stop. Nothing is withheld, the flush is still awaited, and the writer settles only
    /// when the adapter's flush completes.
    #[tokio::test(start_paused = true)]
    async fn the_guards_acceptance_after_the_last_byte_leaves_the_flush_to_complete() {
        for how in [Accept::Cancel, Accept::End] {
            let (ds, probe) = downstream_with(Box::new(|_| vec![]));
            let mut host = host_side(&ds, true).await;
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = host_wired(&scope);
            w.send(hello()).await;
            w.verdicts(1).await;
            w.a.script(&[usize::MAX]);
            w.a.hold_flush(true);
            w.out.enqueue(Kind::Run, run_frame());
            let a = w.a.clone();
            until("the run flush is pending", move || a.flush_polls() >= 1).await;
            accept(&mut host, scope.owner(), how).await;
            assert_eq!(
                w.out.fate.get(),
                Fate::Parked,
                "{how:?}: still inside the flush"
            );
            assert_eq!(
                w.a.bytes(),
                run_frame(),
                "{how:?}: every byte was handed off"
            );
            assert!(!w.a.dropped(), "{how:?}");
            w.a.hold_flush(false);
            w.finish().await;
            assert_eq!(
                w.a.bytes(),
                run_frame(),
                "{how:?}: nothing else was written"
            );
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }

    // ------------------------------------------------ the writer's fate (P-F3, P-F4)

    /// A flush that never completes is observed only to the one absolute bound; its outcome is then unobserved, and
    /// a later success settles nothing.
    #[tokio::test(start_paused = true)]
    async fn a_flush_that_never_completes_is_unobserved_at_the_one_bound() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX]);
        a.hold_flush(true);
        out.enqueue(Kind::Run, run_frame());
        until("the run flush", || a.flush_polls() >= 1).await;
        out.halt(Halt::Terminal, None);
        tokio::time::sleep(BACKSTOP - Duration::from_secs(1)).await;
        assert_eq!(
            out.fate.get(),
            Fate::Parked,
            "inside the flush before the bound"
        );
        assert!(!a.dropped(), "the adapter is held until the bound");
        tokio::time::sleep(Duration::from_secs(2)).await;
        ended_as(&out, &a, task, Fate::Unobserved).await;
        a.hold_flush(false);
        tokio::task::yield_now().await;
        assert_eq!(
            out.fate.get(),
            Fate::Unobserved,
            "a late success settles nothing"
        );
    }

    /// A flush that fails is a failed fate, never a settlement.
    #[tokio::test(start_paused = true)]
    async fn a_flush_error_is_a_failed_fate() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX]);
        a.fail_flush();
        out.enqueue(Kind::Run, run_frame());
        ended_as(&out, &a, task, Fate::Failed).await;
    }

    /// A completed flush settles only after the adapter is gone: no observer sees `Settled` with the adapter alive.
    #[tokio::test(start_paused = true)]
    async fn a_settled_fate_is_visible_only_after_the_adapter_is_dropped() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX]);
        out.enqueue(Kind::Run, run_frame());
        until("the flush completed", || a.flushed() == 1).await;
        out.halt(Halt::Terminal, None);
        let fate = out.fate.clone();
        until("the writer ended", move || fate.get() == Fate::Settled).await;
        assert!(a.dropped(), "the adapter was dropped first");
        ended(&out, &a, task).await;
    }

    /// A cancelled writer task is lost, not settled, and its adapter is closed with it.
    #[tokio::test(start_paused = true)]
    async fn an_aborted_writer_is_lost_and_not_settled() {
        let (out, a, task) = rig();
        a.script(&[usize::MAX]);
        a.hold_flush(true);
        out.enqueue(Kind::Run, run_frame());
        until("the run flush", || a.flush_polls() >= 1).await;
        task.abort();
        let joined = task.await;
        assert!(joined.expect_err("cancelled").is_cancelled());
        assert!(a.dropped());
        assert_eq!(out.fate.get(), Fate::Lost);
    }

    /// A writer that unwinds is lost, not settled.
    #[tokio::test(start_paused = true)]
    async fn a_writer_that_unwinds_is_lost_and_not_settled() {
        let (out, a, task) = rig();
        a.panic_on_write();
        out.enqueue(Kind::Run, run_frame());
        let joined = task.await;
        assert!(joined.expect_err("unwound").is_panic());
        assert!(a.dropped());
        assert_eq!(out.fate.get(), Fate::Lost);
    }

    /// After an interrupted positive prefix only the accepted I/O is observed: one flush, no further byte and no
    /// spliced cancel; the writer then settles. The same prefix whose flush never completes is unobserved.
    #[tokio::test(start_paused = true)]
    async fn an_interrupted_prefix_only_observes_the_accepted_io() {
        let (out, a, task) = rig();
        a.script(&[1]);
        out.enqueue(Kind::Run, run_frame());
        until("one byte of run", || a.len() == 1).await;
        assert!(!out.halt(Halt::Stop, Some(cancel_frame("user"))));
        ended(&out, &a, task).await;
        assert_eq!(a.bytes(), run_frame()[..1], "no further byte and no cancel");
        assert_eq!(a.flushed(), 1, "the accepted prefix's flush was observed");

        let (out, a, task) = rig();
        a.script(&[1]);
        a.hold_flush(true);
        out.enqueue(Kind::Run, run_frame());
        until("one byte of run", || a.len() == 1).await;
        assert!(!out.halt(Halt::Stop, Some(cancel_frame("user"))));
        until("the prefix flush", || a.flush_polls() >= 1).await;
        tokio::time::sleep(BACKSTOP + Duration::from_secs(1)).await;
        ended_as(&out, &a, task, Fate::Unobserved).await;
        assert_eq!(a.bytes(), run_frame()[..1], "nothing was spliced in");
    }

    // ------------------------------------------------ admission of the next core start (P-F3, P-F4)

    fn code_of(result: &CallToolResult) -> Option<String> {
        result
            .structured_content
            .as_ref()
            .and_then(|s| s["codemode"]["error"].as_str())
            .map(str::to_owned)
    }

    /// An environment whose core launch counts its starts and never yields a core, with `fate` as the earlier writer.
    fn admission(fate: Option<Arc<WriterFate>>) -> (Env, Arc<AtomicUsize>) {
        let starts = Arc::new(AtomicUsize::new(0));
        let counted = starts.clone();
        let downstream = Arc::new(super::tests::core_downstream(Arc::new(FakeJob(Ok(())))));
        if let Some(fate) = fate {
            downstream.hold_core_writer(fate);
        }
        let env = Env {
            registration: Registration::default(),
            principal: Principal { mode: Mode::G },
            downstream,
            core: Arc::new(CoreLaunch::Pipes(Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Err(io::ErrorKind::Unsupported.into())
            }))),
        };
        (env, starts)
    }

    fn fate_of(end: Option<Fate>, park: bool) -> Arc<WriterFate> {
        let fate = WriterFate::new();
        if park {
            fate.park(true);
        }
        if let Some(end) = end {
            fate.end(end);
        }
        fate
    }

    /// Only a positively settled (or no) earlier writer lets a core start; every other fate refuses before any core is
    /// created, whatever time passes, and nothing accumulates behind it.
    #[tokio::test(start_paused = true)]
    async fn only_a_settled_earlier_writer_admits_a_core_start() {
        for (fate, admitted) in [
            (None, true),
            (Some(fate_of(Some(Fate::Settled), false)), true),
            (Some(fate_of(None, true)), false),
            (Some(fate_of(Some(Fate::Failed), false)), false),
            (Some(fate_of(Some(Fate::Unobserved), false)), false),
            (Some(fate_of(Some(Fate::Lost), false)), false),
        ] {
            let label = fate.as_ref().map(|f| f.get());
            let (env, starts) = admission(fate);
            let result = run(
                env,
                "1".into(),
                false,
                json!(1),
                Arc::new(RunCtl::default()),
            )
            .await;
            assert_eq!(
                starts.load(Ordering::SeqCst),
                usize::from(admitted),
                "{label:?}"
            );
            assert_eq!(
                code_of(&result).as_deref(),
                Some("VerificationFailed"),
                "{label:?}: a refusal and a failed start are the same code"
            );
        }
    }

    /// An idle or about-to-end writer is waited for as an event, not a count of scheduling turns: the start is admitted
    /// when the writer settles, whenever that is.
    #[tokio::test(start_paused = true)]
    async fn a_running_earlier_writer_is_awaited_until_it_ends() {
        let fate = WriterFate::new();
        let (env, starts) = admission(Some(fate.clone()));
        let task = tokio::spawn(run(
            env,
            "1".into(),
            false,
            json!(1),
            Arc::new(RunCtl::default()),
        ));
        tokio::time::sleep(PREPARATION / 2).await;
        assert_eq!(
            starts.load(Ordering::SeqCst),
            0,
            "still waiting for the writer"
        );
        fate.end(Fate::Settled);
        let result = task.await.expect("the run ends");
        assert_eq!(starts.load(Ordering::SeqCst), 1, "admitted by the event");
        assert_eq!(code_of(&result).as_deref(), Some("VerificationFailed"));
    }

    /// The wait is bounded by this run's own preparation deadline and its stop; neither starts a core.
    #[tokio::test(start_paused = true)]
    async fn the_wait_for_a_running_writer_is_bounded_by_the_deadline_and_the_stop() {
        let (env, starts) = admission(Some(WriterFate::new()));
        let result = run(
            env,
            "1".into(),
            false,
            json!(1),
            Arc::new(RunCtl::default()),
        )
        .await;
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert_eq!(code_of(&result).as_deref(), Some("VerificationFailed"));

        let (env, starts) = admission(Some(WriterFate::new()));
        let ctl = Arc::new(RunCtl::default());
        let task = tokio::spawn(run(env, "1".into(), false, json!(1), ctl.clone()));
        tokio::time::sleep(Duration::from_secs(1)).await;
        ctl.stop(Stop::User);
        let result = task.await.expect("the run ends");
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert_eq!(code_of(&result).as_deref(), Some("Cancelled"));
    }

    // ------------------------------------------------ pre-run termination and its exit observation (P-F5)

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Waits {
        /// Confirms the exit once the termination request reached it.
        Confirms,
        /// Never observed.
        Never,
        /// The observation itself fails at once.
        Fails,
        /// Exits on its own once the log says so (or when killed): a natural exit, whenever the test chooses.
        Natural,
    }

    /// A supervised child whose every fact is logged in order.
    struct Probe {
        waits: Waits,
        killed: bool,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Supervised for Probe {
        async fn wait(&mut self) -> bool {
            self.log.lock().unwrap().push("wait");
            match self.waits {
                Waits::Fails => false,
                Waits::Never => std::future::pending::<bool>().await,
                Waits::Confirms if self.killed => true,
                Waits::Confirms => std::future::pending::<bool>().await,
                Waits::Natural => loop {
                    if self.killed || self.log.lock().unwrap().contains(&"exits") {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                },
            }
        }

        fn start_kill(&mut self) {
            self.killed = true;
            self.log.lock().unwrap().push("kill");
        }

        fn retain(self) {
            self.log.lock().unwrap().push("retain");
        }
    }

    type Log = Arc<Mutex<Vec<&'static str>>>;

    fn supervised(waits: Waits) -> (Arc<Notify>, oneshot::Receiver<bool>, Log) {
        let log: Log = Arc::default();
        let request = Arc::new(Notify::new());
        let (exited, exit) = oneshot::channel();
        tokio::spawn(supervise(
            Probe {
                waits,
                killed: false,
                log: log.clone(),
            },
            request.clone(),
            exited,
        ));
        (request, exit, log)
    }

    fn count(log: &Log, what: &str) -> usize {
        log.lock().unwrap().iter().filter(|e| **e == what).count()
    }

    /// A termination request, one bounded observation: an exit confirmed in it is the answer and nothing is retained.
    #[tokio::test(start_paused = true)]
    async fn an_exit_confirmed_after_the_request_is_not_retained() {
        let (request, exit, log) = supervised(Waits::Confirms);
        request.notify_one();
        assert_eq!(exit.await, Ok(true));
        assert_eq!((count(&log, "kill"), count(&log, "retain")), (1, 0));
    }

    /// An exit not confirmed within the one bound (`CLEANUP_WAIT`) is retained for its kind, and the retention is in
    /// place before the answer is sent: whoever has the answer sees the next start refused.
    #[tokio::test(start_paused = true)]
    async fn an_exit_not_confirmed_in_the_bound_is_retained_before_the_answer() {
        let (request, exit, log) = supervised(Waits::Never);
        request.notify_one();
        assert_eq!(exit.await, Ok(false));
        assert_eq!(
            (count(&log, "kill"), count(&log, "retain")),
            (1, 1),
            "one request, and the child already retained when the answer arrived"
        );
    }

    /// A failed observation alone kills nothing; a later request kills once and retains a child still unconfirmed.
    #[tokio::test(start_paused = true)]
    async fn a_failed_observation_is_retained_only_after_the_request_could_not_confirm() {
        let (request, exit, log) = supervised(Waits::Fails);
        assert_eq!(exit.await, Ok(false));
        assert_eq!((count(&log, "kill"), count(&log, "retain")), (0, 0));
        request.notify_one();
        for _ in 0..100 {
            if count(&log, "retain") == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!((count(&log, "kill"), count(&log, "retain")), (1, 1));
    }

    /// A stdin that takes nothing and never wakes: the run frame stays at zero handoff.
    struct Blocked(Arc<AtomicUsize>);

    impl AsyncWrite for Blocked {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A stdin that takes one byte of the run frame, so the run is active, and then fails every write.
    struct Failing(bool);

    impl AsyncWrite for Failing {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            if std::mem::replace(&mut self.0, true) {
                Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
            } else {
                Poll::Ready(Ok(1))
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A core the test controls fact by fact: how often it was created, asked to terminate and its exit observed,
    /// when (and how) the exit is answered, and the frames it writes.
    struct FakeCore {
        starts: Arc<AtomicUsize>,
        terminations: Arc<AtomicUsize>,
        observed: Arc<AtomicUsize>,
        polls: Arc<AtomicUsize>,
        exit: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
        stdout: Arc<Mutex<Option<DuplexStream>>>,
    }

    fn fake_core(failing: bool) -> (CoreLaunch, FakeCore) {
        let fake = FakeCore {
            starts: Arc::default(),
            terminations: Arc::default(),
            observed: Arc::default(),
            polls: Arc::default(),
            exit: Arc::default(),
            stdout: Arc::default(),
        };
        let (starts, terminations, observed, polls, exit, stdout) = (
            fake.starts.clone(),
            fake.terminations.clone(),
            fake.observed.clone(),
            fake.polls.clone(),
            fake.exit.clone(),
            fake.stdout.clone(),
        );
        let launch = CoreLaunch::Pipes(Box::new(move || {
            starts.fetch_add(1, Ordering::SeqCst);
            let (to_gateway, gateway_out) = duplex(64 * 1024);
            *stdout.lock().unwrap() = Some(to_gateway);
            let (tx, rx) = oneshot::channel();
            *exit.lock().unwrap() = Some(tx);
            let (terminations, observed) = (terminations.clone(), observed.clone());
            let input: Box<dyn AsyncWrite + Send + Unpin> = if failing {
                Box::new(Failing(false))
            } else {
                Box::new(Blocked(polls.clone()))
            };
            Ok(Core {
                output: Box::new(gateway_out),
                input,
                terminate: Box::new(move || {
                    terminations.fetch_add(1, Ordering::SeqCst);
                }),
                exit: Box::pin(async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    rx.await.unwrap_or(false)
                }),
            })
        }));
        (launch, fake)
    }

    /// The registration of one settings version: the v1 compatibility list, or an exact v2 selection whose profile is
    /// the principal's. The Host revision (`modern`) and the mode are separate axes of their own.
    fn registration(_v2: bool) -> Registration {
        // Interim (p4-server-registry task 1): both policy formats are the one registration now.
        Registration::default()
    }

    fn env_over(launch: CoreLaunch, v2: bool) -> Env {
        Env {
            registration: registration(v2),
            principal: Principal { mode: Mode::G },
            downstream: Arc::new(super::tests::core_downstream(Arc::new(FakeJob(Ok(()))))),
            core: Arc::new(launch),
        }
    }

    impl FakeCore {
        async fn write(&self, frame: Value) {
            let mut guard = self.stdout.lock().unwrap().take();
            guard
                .as_mut()
                .expect("a started core")
                .write_all(&ToCore::wire(&frame))
                .await
                .unwrap();
            *self.stdout.lock().unwrap() = guard;
        }

        fn count(counter: &Arc<AtomicUsize>) -> usize {
            counter.load(Ordering::SeqCst)
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Ending {
        /// A session end before any frame of the core.
        ShutdownBeforeHello,
        /// A Host cancel before any frame of the core.
        CancelBeforeHello,
        /// No frame by the preparation deadline.
        ExpiryBeforeHello,
        /// A first frame that is not a valid hello.
        BadHello,
        /// A valid hello, then `started` before any run byte.
        EarlyStarted,
        /// A valid hello, the run frame at zero handoff (nothing pending is accepted), then a session end.
        ShutdownAtZero,
        CancelAtZero,
        /// The same, ended by the preparation deadline.
        ExpiryAtZero,
    }

    impl Ending {
        fn cancelled(self) -> bool {
            matches!(
                self,
                Self::ShutdownBeforeHello
                    | Self::CancelBeforeHello
                    | Self::ShutdownAtZero
                    | Self::CancelAtZero
            )
        }

        fn at_zero(self) -> bool {
            matches!(
                self,
                Self::ShutdownAtZero | Self::CancelAtZero | Self::ExpiryAtZero
            )
        }
    }

    /// How late [`ExitAnswer::Late`] answers after the event: inside the core's share of the five seconds.
    const LATE: Duration = Duration::from_millis(500);

    /// What the core's exit observation answers after the termination request.
    #[derive(Clone, Copy, Debug)]
    enum ExitAnswer {
        Confirmed,
        Failed,
        /// Confirmed [`LATE`] after the event.
        Late,
        /// Never answered.
        Never,
    }

    /// One pre-run ending, timed from its actual event. The run is answered when the exit answered, or at
    /// [`PRERUN_CORE_WAIT`] from the event at the latest (never the active run's backstop). Creation, termination
    /// request and exit observation are counted independently; the classification is the ending's.
    async fn prerun_case(ending: Ending, modern: bool, v2: bool, answer: ExitAnswer) {
        let label = format!("{ending:?} modern={modern} v2={v2} {answer:?}");
        let (launch, fake) = fake_core(false);
        let ctl = Arc::new(RunCtl::default());
        let start = Instant::now();
        let task = tokio::spawn(run(
            env_over(launch, v2),
            "1".into(),
            modern,
            json!(1),
            ctl.clone(),
        ));
        let starts = fake.starts.clone();
        until("the core was created", move || {
            starts.load(Ordering::SeqCst) == 1
        })
        .await;
        if ending.at_zero() {
            fake.write(hello()).await;
            let polls = fake.polls.clone();
            until("the run frame was offered", move || {
                polls.load(Ordering::SeqCst) >= 1
            })
            .await;
        }
        let event = match ending {
            Ending::ShutdownBeforeHello | Ending::ShutdownAtZero => {
                let at = Instant::now();
                ctl.stop(Stop::Shutdown);
                at
            }
            Ending::CancelBeforeHello | Ending::CancelAtZero => {
                let at = Instant::now();
                ctl.stop(Stop::User);
                at
            }
            Ending::ExpiryBeforeHello | Ending::ExpiryAtZero => {
                tokio::time::sleep_until(start + PREPARATION).await;
                start + PREPARATION
            }
            Ending::BadHello => {
                let at = Instant::now();
                fake.write(json!({"type": "started"})).await;
                at
            }
            Ending::EarlyStarted => {
                fake.write(hello()).await;
                let at = Instant::now();
                fake.write(json!({"type": "started"})).await;
                at
            }
        };
        let (terminations, observed) = (fake.terminations.clone(), fake.observed.clone());
        until("the termination request", move || {
            terminations.load(Ordering::SeqCst) == 1
        })
        .await;
        until("the exit observation began", move || {
            observed.load(Ordering::SeqCst) == 1
        })
        .await;
        let sender = fake.exit.lock().unwrap().take().expect("an exit sender");
        let mut held = Some(sender);
        let tick = Duration::from_millis(100);
        match answer {
            ExitAnswer::Confirmed => {
                let _ = held.take().unwrap().send(true);
            }
            ExitAnswer::Failed => {
                let _ = held.take().unwrap().send(false);
            }
            ExitAnswer::Late => {
                tokio::time::sleep_until(event + LATE - tick).await;
                assert!(!task.is_finished(), "{label}: answered before its exit");
                tokio::time::sleep_until(event + LATE).await;
                let _ = held.take().unwrap().send(true);
            }
            ExitAnswer::Never => {
                tokio::time::sleep_until(event + PRERUN_CORE_WAIT - tick).await;
                assert!(
                    !task.is_finished(),
                    "{label}: answered before the pre-run bound"
                );
            }
        }
        let mut took = None;
        for _ in 0..3000 {
            if task.is_finished() {
                took = Some(Instant::now().saturating_duration_since(event));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let took = took.unwrap_or_else(|| panic!("{label}: the run did not end"));
        let (lo, hi) = match answer {
            ExitAnswer::Confirmed | ExitAnswer::Failed => (Duration::ZERO, tick),
            ExitAnswer::Late => (LATE, LATE + tick),
            ExitAnswer::Never => (PRERUN_CORE_WAIT, PRERUN_CORE_WAIT + tick),
        };
        assert!(
            took >= lo && took <= hi,
            "{label}: ended {took:?} after its event"
        );
        assert!(
            took < BACKSTOP - PREPARATION,
            "{label}: the active clock was borrowed"
        );
        let result = task.await.expect("the run ends");
        let expected = if ending.cancelled() {
            "Cancelled"
        } else {
            "VerificationFailed"
        };
        assert_eq!(code_of(&result).as_deref(), Some(expected), "{label}");
        assert_eq!(
            (
                FakeCore::count(&fake.starts),
                FakeCore::count(&fake.terminations),
                FakeCore::count(&fake.observed)
            ),
            (1, 1, 1),
            "{label}: one creation, one request, one observation"
        );
        drop(held);
    }

    /// C-F3: a pre-run ending (a session end or Host cancel before hello or at zero handoff, the preparation deadline
    /// in either, a faulty first frame) is bounded from its own event by [`PRERUN_CORE_WAIT`] and never by the active
    /// 26 s backstop, whatever the exit observation does: answered at once, failed, late, or never. Both Host
    /// revisions and both registration versions, with the real reason, task result and accounting.
    #[tokio::test(start_paused = true)]
    async fn a_pre_run_ending_is_bounded_from_its_event_not_by_the_active_backstop() {
        for ending in [
            Ending::ShutdownBeforeHello,
            Ending::CancelBeforeHello,
            Ending::ExpiryBeforeHello,
            Ending::BadHello,
            Ending::EarlyStarted,
            Ending::ShutdownAtZero,
            Ending::CancelAtZero,
            Ending::ExpiryAtZero,
        ] {
            for modern in [false, true] {
                for v2 in [false, true] {
                    for answer in [
                        ExitAnswer::Confirmed,
                        ExitAnswer::Failed,
                        ExitAnswer::Late,
                        ExitAnswer::Never,
                    ] {
                        prerun_case(ending, modern, v2, answer).await;
                    }
                }
            }
        }
    }

    /// A failed result writer does not justify ending an active run early: after the run frame's write failed (its
    /// fate is `Failed`), the run stays active and the core is terminated only at the original backstop, where the
    /// run is a cleanup failure; the failed fate keeps every later core start refused.
    #[tokio::test(start_paused = true)]
    async fn a_failed_writer_does_not_end_an_active_run_early() {
        for modern in [false, true] {
            let (launch, fake) = fake_core(true);
            let env = env_over(launch, false);
            let downstream = env.downstream.clone();
            let ctl = Arc::new(RunCtl::default());
            let task = tokio::spawn(run(env, "1".into(), modern, json!(1), ctl));
            let starts = fake.starts.clone();
            until("the core was created", move || {
                starts.load(Ordering::SeqCst) == 1
            })
            .await;
            fake.write(hello()).await;
            let watched = downstream.clone();
            until("the writer failed", move || {
                watched
                    .core_writer()
                    .is_some_and(|fate| fate.get() == Fate::Failed)
            })
            .await;
            tokio::time::sleep(BACKSTOP - Duration::from_secs(2)).await;
            assert!(!task.is_finished(), "modern={modern}: still active");
            assert_eq!(
                FakeCore::count(&fake.terminations),
                0,
                "modern={modern}: not terminated before the backstop"
            );
            tokio::time::sleep(Duration::from_secs(3)).await;
            let result = task.await.expect("the run ends");
            assert_eq!(
                code_of(&result).as_deref(),
                Some("CleanupFailed"),
                "modern={modern}"
            );
            assert_eq!(FakeCore::count(&fake.terminations), 1, "modern={modern}");
            assert_eq!(
                downstream.core_writer().map(|fate| fate.get()),
                Some(Fate::Failed),
                "modern={modern}: a failed writer is never settled"
            );
        }
    }

    // ------------------------------------------------ the owed cancel and the one absolute bound (C-F2)

    fn bound_of(w: &Wired) -> Instant {
        w.out.horizon(Kind::Cancel)
    }

    /// C-F2, a control: the cancel is owed after the earlier work deadline and is still handed off positively and
    /// flushed, because the later bound has not come. The two deadlines stay distinct.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_owed_after_the_work_deadline_is_still_handed_off_before_the_bound() {
        let mut w = wired();
        w.active().await;
        tokio::time::sleep(PREPARATION + Duration::from_secs(1)).await;
        w.a.script(&[usize::MAX]);
        let mut to_core = ToCore { out: w.out.clone() };
        assert!(
            !to_core.cancel(Why::Deadline),
            "the run was handed off in full"
        );
        let all = [run_frame(), cancel_frame("deadline")].concat();
        let (a, total) = (w.a.clone(), all.len());
        until("the cancel was flushed", move || {
            a.flushed() >= 2 && a.len() == total
        })
        .await;
        assert_eq!(w.a.bytes(), all, "the run, then the one cancel");
        w.finish().await;
    }

    /// C-F2: a cancel whose first poll is pending is withheld by the writer itself at the bound, with the consumer
    /// held and no halt of the test's own. An adapter that becomes willing afterwards takes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_with_a_pending_first_poll_ends_at_the_bound_and_a_late_adapter_gets_nothing()
    {
        let mut w = wired();
        w.active().await;
        let before = w.a.polls();
        let mut to_core = ToCore { out: w.out.clone() };
        assert!(!to_core.cancel(Why::User));
        let a = w.a.clone();
        until("the cancel was offered and is pending", move || {
            a.polls() > before
        })
        .await;
        let polls = w.a.polls();
        let bound = bound_of(&w);
        tokio::time::sleep_until(bound - Duration::from_secs(1)).await;
        assert!(!w.a.dropped(), "still waiting inside its bound");
        assert_eq!(w.out.fate.get(), Fate::Parked);
        tokio::time::sleep_until(bound + Duration::from_millis(10)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(w.a.dropped(), "the writer ended itself at the bound");
        assert_eq!(
            w.out.fate.get(),
            Fate::Settled,
            "it accepted nothing of the cancel"
        );
        assert_ne!(
            w.out.lock().halt,
            Some(Halt::Terminal),
            "no terminal halt was supplied"
        );
        w.a.open();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            (w.a.bytes(), w.a.polls()),
            (run_frame(), polls),
            "released too late: not a byte and not a poll"
        );
        w.finish().await;
    }

    /// C-F2: a positive prefix of the cancel then pending is never completed or followed at the bound. The accepted
    /// prefix's flush is observed: completed it settles, held it stays unobserved for good, and a later release of
    /// either the write or the flush changes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_prefix_is_not_completed_at_the_bound_and_its_flush_decides_the_fate() {
        for held in [false, true] {
            let mut w = wired();
            w.active().await;
            w.a.script(&[1]);
            if held {
                w.a.hold_flush(true);
            }
            let mut to_core = ToCore { out: w.out.clone() };
            assert!(!to_core.cancel(Why::User));
            let (a, len) = (w.a.clone(), run_frame().len() + 1);
            until("one byte of the cancel", move || a.len() == len).await;
            tokio::time::sleep_until(bound_of(&w) + Duration::from_millis(10)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            let fate = if held {
                Fate::Unobserved
            } else {
                Fate::Settled
            };
            assert_eq!(w.out.fate.get(), fate, "held flush: {held}");
            assert!(w.a.dropped(), "held flush: {held}");
            let expected = [run_frame(), cancel_frame("user")[..1].to_vec()].concat();
            assert_eq!(w.a.bytes(), expected, "held flush: {held}");
            w.a.hold_flush(false);
            w.a.open();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(
                w.a.bytes(),
                expected,
                "held flush: {held}: nothing followed"
            );
            assert_eq!(
                w.out.fate.get(),
                fate,
                "held flush: {held}: a late release settles nothing"
            );
            w.finish_as(fate).await;
        }
    }

    /// C-F2: a cancel handed off in full whose flush is pending ends unobserved at the bound; a later flush completion
    /// changes nothing.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_pending_in_its_flush_is_unobserved_at_the_bound() {
        let mut w = wired();
        w.active().await;
        w.a.script(&[usize::MAX]);
        w.a.hold_flush(true);
        let before = w.a.flush_polls();
        let mut to_core = ToCore { out: w.out.clone() };
        assert!(!to_core.cancel(Why::User));
        let a = w.a.clone();
        until("the cancel's flush is pending", move || {
            a.flush_polls() > before
        })
        .await;
        assert_eq!(w.out.fate.get(), Fate::Parked);
        tokio::time::sleep_until(bound_of(&w) + Duration::from_millis(10)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(w.out.fate.get(), Fate::Unobserved);
        w.a.hold_flush(false);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            w.out.fate.get(),
            Fate::Unobserved,
            "a late success settles nothing"
        );
        assert_eq!(
            w.a.bytes(),
            [run_frame(), cancel_frame("user")].concat(),
            "the whole cancel, nothing else"
        );
        w.finish_as(Fate::Unobserved).await;
    }

    /// C-F2: a cancel decided at the bound itself is never submitted, though the adapter would take it at once: no
    /// byte and no poll.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_decided_at_the_bound_is_not_submitted_to_a_willing_adapter() {
        let mut w = wired();
        w.active().await;
        w.a.open();
        let polls = w.a.polls();
        tokio::time::sleep_until(bound_of(&w)).await;
        let mut to_core = ToCore { out: w.out.clone() };
        let _ = to_core.cancel(Why::User);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            (w.a.bytes(), w.a.polls()),
            (run_frame(), polls),
            "no byte and no poll at or after the bound"
        );
        w.finish().await;
    }

    // ------------------------------------------------ the observer around a started core (C-F1, C-F3)

    /// A launch whose core is the production wiring of the observer (`supervised_core`) around a controllable child:
    /// the core's stdout is the test's to write, its stdin takes everything (`active`) or nothing.
    fn probe_launch(
        waits: Waits,
        log: Log,
        stdout: Arc<Mutex<Option<DuplexStream>>>,
        active: bool,
    ) -> CoreLaunch {
        CoreLaunch::Pipes(Box::new(move || {
            let (to_gateway, gateway_out) = duplex(64 * 1024);
            *stdout.lock().unwrap() = Some(to_gateway);
            let input: Box<dyn AsyncWrite + Send + Unpin> = if active {
                Box::new(tokio::io::sink())
            } else {
                Box::new(Blocked(Arc::default()))
            };
            Ok(supervised_core(
                Probe {
                    waits,
                    killed: false,
                    log: log.clone(),
                },
                Box::new(gateway_out),
                input,
            ))
        }))
    }

    async fn put(stdout: &Arc<Mutex<Option<DuplexStream>>>, frame: Value) {
        let mut taken = stdout.lock().unwrap().take();
        taken
            .as_mut()
            .expect("a started core")
            .write_all(&ToCore::wire(&frame))
            .await
            .unwrap();
        *stdout.lock().unwrap() = taken;
    }

    /// Spawns a run over a probe child and waits until the observer is watching it.
    async fn probe_run(
        waits: Waits,
        active: bool,
        modern: bool,
    ) -> (
        tokio::task::JoinHandle<CallToolResult>,
        Arc<RunCtl>,
        Log,
        Arc<Mutex<Option<DuplexStream>>>,
        Instant,
    ) {
        let log: Log = Arc::default();
        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
        let ctl = Arc::new(RunCtl::default());
        let start = Instant::now();
        let task = tokio::spawn(run(
            env_over(
                probe_launch(waits, log.clone(), stdout.clone(), active),
                false,
            ),
            "1".into(),
            modern,
            json!(1),
            ctl.clone(),
        ));
        let watching = log.clone();
        until("the observer is watching the child", move || {
            count(&watching, "wait") >= 1
        })
        .await;
        (task, ctl, log, stdout, start)
    }

    /// A launch whose core is the production wiring of the observer around a controllable child, with the core's
    /// stdin an observable adapter: it takes nothing until opened (zero handoff) and records when it is dropped.
    fn probe_launch_over(
        waits: Waits,
        log: Log,
        stdout: Arc<Mutex<Option<DuplexStream>>>,
        input: Adapter,
    ) -> CoreLaunch {
        CoreLaunch::Pipes(Box::new(move || {
            let (to_gateway, gateway_out) = duplex(64 * 1024);
            *stdout.lock().unwrap() = Some(to_gateway);
            Ok(supervised_core(
                Probe {
                    waits,
                    killed: false,
                    log: log.clone(),
                },
                Box::new(gateway_out),
                Box::new(Handle(input.clone())),
            ))
        }))
    }

    type Rig = (
        tokio::task::JoinHandle<CallToolResult>,
        Arc<RunCtl>,
        Log,
        Arc<Mutex<Option<DuplexStream>>>,
        Instant,
        Adapter,
    );

    /// As [probe_run], over an observable stdin that takes the whole run frame at once when [active].
    async fn probe_run_over(waits: Waits, active: bool) -> Rig {
        let log: Log = Arc::default();
        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
        let input = Adapter::default();
        if active {
            input.open();
        }
        let ctl = Arc::new(RunCtl::default());
        let start = Instant::now();
        let task = tokio::spawn(run(
            env_over(
                probe_launch_over(waits, log.clone(), stdout.clone(), input.clone()),
                false,
            ),
            "1".into(),
            false,
            json!(1),
            ctl.clone(),
        ));
        let watching = log.clone();
        until("the observer is watching the child", move || {
            count(&watching, "wait") >= 1
        })
        .await;
        (task, ctl, log, stdout, start, input)
    }

    /// L-F2: a run lost before any run byte (before hello, or with the run frame still at zero handoff) leaves its core
    /// to the observer, which terminates it promptly: one kill, one bounded observation and, for a child whose exit it
    /// could not confirm, the retention. A run lost after the run frame's first positive handoff keeps its core: the
    /// independent owner of the original backstop already holds the deadline, the original input is closed, nothing is
    /// killed on the loss or before the bound, an observer that failed first does not move it up, and at the bound one
    /// kill, one bounded observation and the retention of what stayed unconfirmed follow. Independent observations:
    /// the owner's handoff flag, the adapter's positive progress and flush, the loss, the adapter's drop, the kill
    /// log just before and at the bound.
    #[tokio::test(start_paused = true)]
    async fn a_dropped_run_leaves_its_core_to_an_observer_that_secures_it() {
        for phase in 0..3 {
            for waits in [Waits::Confirms, Waits::Never, Waits::Fails] {
                let label = format!(
                    "phase={phase} {}",
                    match waits {
                        Waits::Confirms => "confirms",
                        Waits::Never => "never",
                        Waits::Fails => "fails first",
                        Waits::Natural => "natural",
                    }
                );
                let (task, ctl, log, stdout, start, input) =
                    probe_run_over(waits, phase == 2).await;
                let owner = ctl.owner.get().expect("the run's owner").clone();
                if phase >= 1 {
                    put(&stdout, hello()).await;
                }
                if phase == 2 {
                    // Positive progress first, observed apart from the run: the owner's flag, the bytes the adapter took
                    // and their flush. Only then does the core say started, as a real core's would.
                    let (flag, adapter) = (owner.clone(), input.clone());
                    until("the run frame was handed off and flushed", move || {
                        flag.handed_off() && adapter.flushed() >= 1
                    })
                    .await;
                    assert!(input.len() > 0, "{label}: bytes were taken");
                    put(&stdout, json!({"type": "started"})).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    assert!(!owner.handed_off(), "{label}: no run byte was handed off");
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert!(!task.is_finished(), "{label}: the run is still going");
                assert_eq!(count(&log, "kill"), 0, "{label}: no kill before the loss");
                task.abort();
                let _ = task.await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                if phase < 2 {
                    tokio::time::sleep(spawn::CLEANUP_WAIT + Duration::from_millis(200)).await;
                    assert_eq!(count(&log, "kill"), 1, "{label}: one prompt kill");
                } else {
                    assert!(input.dropped(), "{label}: the original input was closed");
                    assert_eq!(count(&log, "kill"), 0, "{label}: no kill on the loss");
                    let bound = start + BACKSTOP;
                    tokio::time::sleep_until(bound - Duration::from_secs(1)).await;
                    assert_eq!(count(&log, "kill"), 0, "{label}: no early kill");
                    tokio::time::sleep_until(bound - Duration::from_millis(1)).await;
                    assert_eq!(count(&log, "kill"), 0, "{label}: no kill before the bound");
                    tokio::time::sleep_until(bound + Duration::from_millis(50)).await;
                    assert_eq!(count(&log, "kill"), 1, "{label}: one kill at the bound");
                    tokio::time::sleep(spawn::CLEANUP_WAIT + Duration::from_millis(200)).await;
                }
                assert_eq!(count(&log, "kill"), 1, "{label}: one kill in all");
                let retained = usize::from(!matches!(waits, Waits::Confirms));
                assert_eq!(
                    count(&log, "retain"),
                    retained,
                    "{label}: retained unless the exit was confirmed"
                );
            }
        }
    }

    /// A stop that reached the run before its core start is a `Cancelled` run, counted as such (R11), not a failed
    /// verification: the start boundary refused because the Host stopped the run.
    #[tokio::test(start_paused = true)]
    async fn a_stop_before_the_core_start_is_cancelled_and_counted_so() {
        let s = served_over(None, Waits::Natural, false).await;
        s.ctl.stop(Stop::User);
        let result = s.task.await.expect("the run ends");
        assert_eq!(code_of(&result).as_deref(), Some("Cancelled"));
        let codes = s.sink.snapshot().codes;
        assert_eq!((codes.cancelled, codes.verification_failed), (1, 0));
    }

    /// The guard accepted a Host cancel during the start, before the handler relayed it to `RunCtl::stop`: the start
    /// boundary refuses on the guard's own state, and the run is still `Cancelled`.
    #[tokio::test(start_paused = true)]
    async fn a_guard_accepted_end_during_the_core_start_is_cancelled_and_counted_so() {
        let slot: Arc<std::sync::OnceLock<Arc<RunCtl>>> = Arc::default();
        let seen = slot.clone();
        let CoreLaunch::Pipes(open) = probe_launch_over(
            Waits::Natural,
            Arc::default(),
            Arc::default(),
            Adapter::default(),
        ) else {
            unreachable!("a probe launch is in-memory pipes");
        };
        // Runs under the start boundary's order gate, so the end is accepted without `RunCtl::stop`.
        let launch = CoreLaunch::Pipes(Box::new(move || {
            let ctl = seen.get().expect("the run's control");
            ctl.owner
                .get()
                .expect("the run's owner")
                .stop(EndCause::User);
            open()
        }));
        let s = served_over(Some(launch), Waits::Natural, false).await;
        assert!(slot.set(s.ctl.clone()).is_ok(), "set once");
        let result = s.task.await.expect("the run ends");
        assert!(
            s.ctl.stop.borrow().is_none(),
            "the handler never relayed the cancel"
        );
        assert_eq!(code_of(&result).as_deref(), Some("Cancelled"));
        let codes = s.sink.snapshot().codes;
        assert_eq!((codes.cancelled, codes.verification_failed), (1, 0));
    }

    /// A rejection result classified Terminal before `started` is returned even when the preparation time has already
    /// passed: a halted run does not re-arm the elapsed deadline, which would starve the core's frames until the backstop.
    /// The run future is polled by hand, so the result is classified and the deadline has fired before its next poll.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_result_past_the_preparation_time_is_returned_not_starved() {
        let log: Log = Arc::default();
        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
        let input = Adapter::default();
        input.open();
        let ctl = Arc::new(RunCtl::default());
        let mut run = Box::pin(run(
            env_over(
                probe_launch_over(Waits::Natural, log.clone(), stdout.clone(), input.clone()),
                false,
            ),
            "1".into(),
            false,
            json!(1),
            ctl.clone(),
        ));
        // One poll of the run, as its own task would make it.
        async fn step<F: std::future::Future<Output = CallToolResult>>(
            run: &mut std::pin::Pin<Box<F>>,
        ) -> Option<CallToolResult> {
            std::future::poll_fn(|cx| match run.as_mut().poll(cx) {
                std::task::Poll::Ready(result) => std::task::Poll::Ready(Some(result)),
                std::task::Poll::Pending => std::task::Poll::Ready(None),
            })
            .await
        }
        for _ in 0..500 {
            assert!(
                step(&mut run).await.is_none(),
                "the run is still waiting for hello"
            );
            if count(&log, "wait") >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        put(&stdout, hello()).await;
        for _ in 0..500 {
            assert!(step(&mut run).await.is_none(), "the run has not ended");
            if ctl.owner.get().is_some_and(|o| o.handed_off()) && input.flushed() >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(input.flushed() >= 1, "the whole run frame was handed off");
        // The core exits on its own, so its exit is confirmed without waiting for a bound.
        log.lock().unwrap().push("exits");
        put(&stdout, terminal()).await;
        // While the run is not polled, its reader classifies the result Terminal and its deadline timer fires.
        tokio::time::sleep(PREPARATION + Duration::from_secs(1)).await;
        let out = ctl
            .out
            .get()
            .and_then(std::sync::Weak::upgrade)
            .expect("the run's output state");
        assert!(
            out.halted() && !out.decided(),
            "Terminal and no decision before the run's next poll"
        );
        // On the old code each poll returns only through Tokio's cooperative budget; the explicit advances then bound the
        // run, so a live-lock fails on its assertion and never hangs.
        let mut ended = None;
        for round in 0..200 {
            if round == 100 {
                tokio::time::advance(BACKSTOP).await;
            }
            ended = step(&mut run).await;
            if ended.is_some() {
                break;
            }
            tokio::time::advance(Duration::from_millis(10)).await;
        }
        let result = ended.expect("the run ends");
        assert_ne!(
            code_of(&result).as_deref(),
            Some("CleanupFailed"),
            "the core's result is returned, not the backstop's"
        );
        assert_eq!(
            result
                .structured_content
                .as_ref()
                .map(|s| &s["codemode"]["run"]["run_id"]),
            Some(&json!("r")),
            "the result is the core's own"
        );
    }

    /// C-F1 and C-F3: a session end before hello over a real observer is answered within the observer's own narrower
    /// bound, never the 3 s outer limit and never the active backstop; an observer that already failed answers at
    /// once, and its kill and retention still follow the request without the requester.
    #[tokio::test(start_paused = true)]
    async fn a_pre_run_shutdown_is_answered_within_the_observers_bound_and_the_child_is_secured() {
        for modern in [false, true] {
            for waits in [Waits::Confirms, Waits::Never, Waits::Fails] {
                let label = format!(
                    "modern={modern} {}",
                    match waits {
                        Waits::Confirms => "confirms",
                        Waits::Never => "never",
                        Waits::Fails => "fails first",
                        Waits::Natural => "natural",
                    }
                );
                let (task, ctl, log, _stdout, _) = probe_run(waits, false, modern).await;
                let event = Instant::now();
                ctl.stop(Stop::Shutdown);
                let mut took = None;
                for _ in 0..1000 {
                    if task.is_finished() {
                        took = Some(Instant::now().saturating_duration_since(event));
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let took = took.unwrap_or_else(|| panic!("{label}: the run did not end"));
                let hi = match waits {
                    Waits::Never => spawn::CLEANUP_WAIT + Duration::from_millis(100),
                    _ => Duration::from_millis(100),
                };
                assert!(took <= hi, "{label}: ended {took:?} after the event");
                if matches!(waits, Waits::Never) {
                    assert!(took >= spawn::CLEANUP_WAIT, "{label}: ended {took:?}");
                }
                let result = task.await.expect("the run ends");
                assert_eq!(code_of(&result).as_deref(), Some("Cancelled"), "{label}");
                tokio::time::sleep(spawn::CLEANUP_WAIT + Duration::from_millis(200)).await;
                assert_eq!(count(&log, "kill"), 1, "{label}: one kill");
                assert_eq!(
                    count(&log, "retain"),
                    usize::from(!matches!(waits, Waits::Confirms)),
                    "{label}: retained unless the exit was confirmed"
                );
            }
        }
    }

    /// C-F1: an active run is not ended early by an observer that failed first (or one that never answers): no kill
    /// before the original backstop, then one termination request, the retention of the unconfirmed child by the
    /// observer, and `CleanupFailed`. Both Host revisions.
    #[tokio::test(start_paused = true)]
    async fn an_active_run_is_not_ended_early_by_an_observer_that_failed_first() {
        for modern in [false, true] {
            for waits in [Waits::Fails, Waits::Never] {
                let label = format!(
                    "modern={modern} {waits:?}",
                    waits = match waits {
                        Waits::Never => "never",
                        _ => "fails first",
                    }
                );
                let (task, _ctl, log, stdout, start) = probe_run(waits, true, modern).await;
                put(&stdout, hello()).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
                put(&stdout, json!({"type": "started"})).await;
                tokio::time::sleep_until(start + BACKSTOP - Duration::from_secs(1)).await;
                assert!(
                    !task.is_finished(),
                    "{label}: still active before the backstop"
                );
                assert_eq!(count(&log, "kill"), 0, "{label}: no early kill");
                tokio::time::sleep_until(start + BACKSTOP + Duration::from_millis(50)).await;
                let result = task.await.expect("the run ends");
                assert_eq!(
                    code_of(&result).as_deref(),
                    Some("CleanupFailed"),
                    "{label}"
                );
                tokio::time::sleep(spawn::CLEANUP_WAIT + Duration::from_millis(200)).await;
                assert_eq!(
                    (count(&log, "kill"), count(&log, "retain")),
                    (1, 1),
                    "{label}: one request at the backstop, the child retained"
                );
            }
        }
    }

    // ------------------------------------------------ one accepted event for the whole shutdown (L-F1)

    async fn ended_after(task: &tokio::task::JoinHandle<CallToolResult>, label: &str) -> Instant {
        for _ in 0..3000 {
            if task.is_finished() {
                return Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{label}: the run did not end");
    }

    /// L-F1: the event of a pre-run session end is the guard's own acceptance, published with the reason under the
    /// order, not the later instant at which the run's watcher (its stop) looks. The watcher is held for a short and
    /// for a long time; the core's exit is never observed. Before the change the stop stamped the event when it ran, so
    /// the run ended the core's whole wait after the watcher (0.3 s + the wait; 3 s + the wait); now it ends at the
    /// bound counted from the accepted end, or at once when that bound has passed.
    #[tokio::test(start_paused = true)]
    async fn a_delayed_watcher_does_not_move_the_pre_run_clock() {
        let tick = Duration::from_millis(100);
        for delay in [Duration::from_millis(300), Duration::from_secs(3)] {
            let label = format!("watcher delayed {delay:?}");
            let (launch, fake) = fake_core(false);
            let env = env_over(launch, false);
            let ds = env.downstream.clone();
            let host = host_side(&ds, false).await;
            let ctl = Arc::new(RunCtl::default());
            let task = tokio::spawn(run(env, "1".into(), false, json!(1), ctl.clone()));
            let starts = fake.starts.clone();
            until("the core was created", move || {
                starts.load(Ordering::SeqCst) == 1
            })
            .await;
            let event = Instant::now();
            host.handle.end(SessionEnd::Eof);
            assert_eq!(
                host.handle.ended_at(),
                Some(event),
                "{label}: the instant is published with the reason"
            );
            tokio::time::sleep(delay).await;
            assert!(!task.is_finished(), "{label}: nothing has watched the end");
            ctl.stop(Stop::Shutdown);
            assert_eq!(
                ctl.event_or(Instant::now()),
                event,
                "{label}: the event is the accepted end, not the later stop"
            );
            let ended = ended_after(&task, &label).await;
            let expected = event + delay.max(PRERUN_CORE_WAIT);
            assert!(
                ended >= expected && ended <= expected + tick,
                "{label}: ended {:?} after the accepted end",
                ended.saturating_duration_since(event)
            );
            let result = task.await.expect("the run ends");
            assert_eq!(code_of(&result).as_deref(), Some("Cancelled"), "{label}");
            assert_eq!(
                (
                    FakeCore::count(&fake.starts),
                    FakeCore::count(&fake.terminations),
                    FakeCore::count(&fake.observed)
                ),
                (1, 1, 1),
                "{label}: one creation, one request, one observation"
            );
        }
    }

    /// L-F1: an end of the core's stream before any frame is the event at the instant it was seen, not the preparation
    /// deadline: a core that closed its stdout after one second and whose exit is never observed ends the run at the
    /// core's wait from that instant. Before the change the stream end carried no instant and the fallback was T0 +
    /// 10 s, so the run ended 10 s + the wait after the start.
    #[tokio::test(start_paused = true)]
    async fn an_earlier_end_of_the_stream_is_the_event_not_the_preparation_deadline() {
        let tick = Duration::from_millis(100);
        let (launch, fake) = fake_core(false);
        let start = Instant::now();
        let task = tokio::spawn(run(
            env_over(launch, false),
            "1".into(),
            false,
            json!(1),
            Arc::new(RunCtl::default()),
        ));
        let starts = fake.starts.clone();
        until("the core was created", move || {
            starts.load(Ordering::SeqCst) == 1
        })
        .await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let eof = Instant::now();
        drop(fake.stdout.lock().unwrap().take());
        let ended = ended_after(&task, "end of stream").await;
        assert!(
            ended >= eof + PRERUN_CORE_WAIT && ended <= eof + PRERUN_CORE_WAIT + tick,
            "ended {:?} after the end of the stream",
            ended.saturating_duration_since(eof)
        );
        assert!(
            ended < start + PREPARATION,
            "the preparation deadline was borrowed"
        );
        let result = task.await.expect("the run ends");
        assert_eq!(code_of(&result).as_deref(), Some("VerificationFailed"));
        assert_eq!(
            (
                FakeCore::count(&fake.starts),
                FakeCore::count(&fake.terminations),
                FakeCore::count(&fake.observed)
            ),
            (1, 1, 1)
        );
    }

    /// The Host's guard and a running active run over it: the core said hello, took the whole run frame and said
    /// started. Nothing supplies a stop: the run's own watcher (the server) is not part of this rig, so it is held.
    struct Hosted {
        host: HostSide,
        task: tokio::task::JoinHandle<CallToolResult>,
        ctl: Arc<RunCtl>,
        owner: Arc<RequestBudget>,
        input: Adapter,
    }

    async fn hosted_active_run() -> Hosted {
        let log: Log = Arc::default();
        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
        let input = Adapter::default();
        input.open();
        let env = env_over(
            probe_launch_over(Waits::Confirms, log.clone(), stdout.clone(), input.clone()),
            false,
        );
        let host = host_side(&env.downstream, false).await;
        let ctl = Arc::new(RunCtl::default());
        let task = tokio::spawn(run(env, "1".into(), false, json!(1), ctl.clone()));
        let watching = log.clone();
        until("the observer is watching the child", move || {
            count(&watching, "wait") >= 1
        })
        .await;
        let owner = ctl.owner.get().expect("the run's owner").clone();
        put(&stdout, hello()).await;
        let (flag, adapter) = (owner.clone(), input.clone());
        until("the run frame was handed off and flushed", move || {
            flag.handed_off() && adapter.flushed() >= 1
        })
        .await;
        put(&stdout, json!({"type": "started"})).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        Hosted {
            host,
            task,
            ctl,
            owner,
            input,
        }
    }

    /// O-F1: the cause, the instant and the phase of the first ending event are one fact, taken in the order the
    /// real guard accepted it. The Host's cancel and the session end are accepted in both orders over an active run
    /// whose watcher is held; the watcher then asks for the other reason. The first accepted cause names the one
    /// cancel on the wire and its instant is the clock; the later acceptance changes neither.
    #[tokio::test(start_paused = true)]
    async fn the_first_accepted_cause_names_the_cancel_and_the_clock_in_both_orders() {
        let tick = Duration::from_millis(100);
        for (first, second, cause, reason, later) in [
            (
                Accept::Cancel,
                Accept::End,
                crate::guard::EndCause::User,
                "user",
                Stop::Shutdown,
            ),
            (
                Accept::End,
                Accept::Cancel,
                crate::guard::EndCause::Session,
                "shutdown",
                Stop::User,
            ),
        ] {
            let label = format!("{first:?} then {second:?}");
            let mut h = hosted_active_run().await;
            let before = Instant::now();
            accept(&mut h.host, &h.owner, first).await;
            let (at, handed) = h.owner.first_end().expect("the first event");
            assert!(handed, "{label}: the run was active");
            assert!(
                at >= before && at <= before + tick,
                "{label}: its own instant"
            );
            assert_eq!(h.owner.first_cause(), Some(cause), "{label}");
            tokio::time::sleep(Duration::from_millis(500)).await;
            accept(&mut h.host, &h.owner, second).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                h.ctl.stop.borrow().is_none(),
                "{label}: the watcher is held"
            );
            assert_eq!(
                (h.owner.first_end(), h.owner.first_cause()),
                (Some((at, true)), Some(cause)),
                "{label}: a later acceptance changes nothing"
            );
            // The watcher finally acts, with the other reason.
            h.ctl.stop(later);
            let want = match cause {
                crate::guard::EndCause::User => Stop::User,
                _ => Stop::Shutdown,
            };
            assert_eq!(
                *h.ctl.stop.borrow(),
                Some(want),
                "{label}: the first cause wins"
            );
            assert_eq!(h.ctl.event_or(Instant::now()), at, "{label}: the clock");
            let cancel = cancel_frame(reason);
            let input = h.input.clone();
            let wire = cancel.clone();
            until("the cancel reached the core", move || {
                input.bytes().ends_with(&wire)
            })
            .await;
            let bytes = h.input.bytes();
            assert_eq!(
                bytes.windows(cancel.len()).filter(|w| *w == cancel).count(),
                1,
                "{label}: one cancel, with the first cause's reason"
            );
            tokio::time::sleep(BACKSTOP + Duration::from_secs(2)).await;
            let _ = h.task.await;
        }
    }

    /// O-F1: an earlier pre-run ending (the end of the core's stream, or an invalid first frame) is the event at the
    /// instant the reader decided it, even when the Host's stop reaches a run consumer that has not yet looked at the
    /// frame. The run future is polled by hand: not at all between the ending and the stop, so no later consumer can
    /// have stamped anything. Before the change the stop arm won the biased wait and counted the core's whole wait
    /// from the stop; now the bound counted from the earlier ending has passed and the run ends at once.
    #[tokio::test(start_paused = true)]
    async fn an_earlier_pre_run_ending_stays_the_event_when_a_stop_meets_a_held_consumer() {
        let tick = Duration::from_millis(100);
        for fault in [false, true] {
            let label = if fault {
                "an invalid first frame"
            } else {
                "the end of the stream"
            };
            let (launch, fake) = fake_core(false);
            let ctl = Arc::new(RunCtl::default());
            let mut held = Box::pin(run(
                env_over(launch, false),
                "1".into(),
                false,
                json!(1),
                ctl.clone(),
            ));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(
                std::future::Future::poll(held.as_mut(), &mut cx).is_pending(),
                "{label}"
            );
            assert_eq!(FakeCore::count(&fake.starts), 1, "{label}");
            tokio::time::sleep(Duration::from_secs(1)).await;
            let event = Instant::now();
            if fault {
                fake.write(json!({"type": "nonsense"})).await;
            } else {
                drop(fake.stdout.lock().unwrap().take());
            }
            // Only the reader runs; the consumer is not polled.
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (at, handed) = ctl.owner.get().and_then(|o| o.first_end()).expect(label);
            assert!(!handed, "{label}: before any run byte");
            assert!(
                at >= event && at <= event + tick,
                "{label}: decided when the reader saw it, not when the consumer did"
            );
            ctl.stop(Stop::Shutdown);
            let stopped = Instant::now();
            assert_eq!(ctl.event_or(stopped), at, "{label}: the earlier event");
            let mut result = None;
            for _ in 0..400 {
                if let std::task::Poll::Ready(r) = std::future::Future::poll(held.as_mut(), &mut cx)
                {
                    result = Some(r);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let ended = Instant::now();
            let result = result.expect("the run ends");
            assert_eq!(code_of(&result).as_deref(), Some("Cancelled"), "{label}");
            assert!(
                ended <= stopped + tick,
                "{label}: ended {:?} after the stop, whose bound from the earlier event had passed",
                ended.saturating_duration_since(stopped)
            );
            assert_eq!(
                (
                    FakeCore::count(&fake.starts),
                    FakeCore::count(&fake.terminations),
                    FakeCore::count(&fake.observed)
                ),
                (1, 1, 1),
                "{label}: one creation, one request, one observation"
            );
        }
    }

    /// L-F1: the first ending event is snapshotted once, with the phase it found, and the shutdown's one absolute end
    /// follows the phase: five seconds from the event when no run byte had been handed off, otherwise five seconds of
    /// cleanup from the run's completion (never before the event), never past the original backstop plus five seconds.
    #[tokio::test(start_paused = true)]
    async fn the_first_ending_event_snapshots_the_phase_and_sets_the_shutdown_deadline() {
        let t0 = Instant::now();
        let secs = Duration::from_secs;
        for (handed, finished, expected) in [
            (false, secs(10), secs(3) + PRERUN_END),
            (true, secs(10), secs(10) + PRERUN_END),
            (true, secs(1), secs(3) + PRERUN_END),
            (true, secs(63), BACKSTOP + PRERUN_END),
            (true, secs(67), BACKSTOP + PRERUN_END),
        ] {
            let label = format!("handed={handed} finished={finished:?}");
            let (launch, _fake) = fake_core(false);
            let env = env_over(launch, false);
            let scope = env.downstream.begin(t0 + BACKSTOP);
            let owner = scope.owner().clone();
            assert_eq!(owner.first_end(), None, "{label}");
            if handed {
                owner.note_handoff();
            }
            let event = t0 + secs(3);
            owner.mark_end(event, crate::guard::EndCause::Session);
            owner.mark_end(event + secs(1), crate::guard::EndCause::User);
            assert_eq!(
                (owner.first_end(), owner.first_cause()),
                (Some((event, handed)), Some(crate::guard::EndCause::Session)),
                "{label}: the first event, its phase and its cause, once"
            );
            let ctl = RunCtl::default();
            assert!(ctl.owner.set(owner).is_ok());
            assert!(ctl.t0.set(t0).is_ok());
            assert!(ctl.completed.set(t0 + finished).is_ok());
            assert_eq!(ctl.shutdown_deadline(event), t0 + expected, "{label}");
            assert_eq!(
                ctl.wait_bound(event),
                if handed {
                    t0 + BACKSTOP + PRERUN_CORE_WAIT
                } else {
                    event + PRERUN_CORE_WAIT
                },
                "{label}"
            );
        }
    }

    // ------------------------------------------------ the core's reader belongs to its owner (L-F3)

    /// L-F3: the core's stdout reader ends when its owner is lost, in every wait it can be in, while the source stays
    /// open and silent: partway through a header, through a body, with the queue full, and in the drain after an
    /// oversize frame. Only the task is observed to settle (within a bound, the peer held open throughout); that is
    /// recorded as the owner's loss, never as an end of the stream. Before the change the reader had no arm for its
    /// owner and stayed parked in a read or an oversize drain until the source ended.
    #[tokio::test(start_paused = true)]
    async fn a_lost_owner_ends_the_reader_while_the_source_stays_open() {
        for phase in ["empty", "header", "body", "queue", "oversize"] {
            let out = Arc::new(Out::new(
                Arc::new(RunCtl::default()),
                Instant::now(),
                Box::new(|| true),
            ));
            let (mut peer, source) = duplex(64 * 1024);
            let (tx, rx) = mpsc::channel(1);
            let task = tokio::spawn(read_frames(Box::new(source), tx, out.clone()));
            match phase {
                "empty" => {}
                "header" => peer.write_all(&[0, 0]).await.unwrap(),
                "body" => {
                    peer.write_all(&100u32.to_be_bytes()).await.unwrap();
                    peer.write_all(&[b'x'; 10]).await.unwrap();
                }
                "queue" => {
                    for _ in 0..2 {
                        peer.write_all(&ToCore::wire(&hello())).await.unwrap();
                    }
                }
                _ => {
                    peer.write_all(&((MAX_FRAME as u32) + 1).to_be_bytes())
                        .await
                        .unwrap();
                    peer.write_all(&[0u8; 100]).await.unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!task.is_finished(), "{phase}: parked while owned");
            assert_eq!(out.reader_end(), None, "{phase}: nothing ended yet");
            drop(rx);
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap_or_else(|_| panic!("{phase}: the reader outlived its owner"))
                .expect("the reader does not panic");
            assert_eq!(
                out.reader_end(),
                Some(ReadEnd::OwnerLost),
                "{phase}: the owner's loss, not an end of the stream"
            );
            drop(peer);
        }
    }

    /// L-F3: a reader whose owner is still there ends on the stream's own end and says so.
    #[tokio::test(start_paused = true)]
    async fn a_reader_that_sees_the_end_of_its_stream_records_that() {
        let out = Arc::new(Out::new(
            Arc::new(RunCtl::default()),
            Instant::now(),
            Box::new(|| true),
        ));
        let (peer, source) = duplex(1024);
        let (tx, mut rx) = mpsc::channel(1);
        let task = tokio::spawn(read_frames(Box::new(source), tx, out.clone()));
        drop(peer);
        assert!(matches!(rx.recv().await, Some(Frame::End(_))));
        task.await.expect("the reader ends");
        assert_eq!(out.reader_end(), Some(ReadEnd::Ended));
    }

    /// A source whose reads are held: it delivers its prefix, then stays pending until released (then the end of the
    /// stream). It stands for the adapter's blocking read, which dropping the future that awaits it neither completes
    /// nor cancels.
    #[derive(Default)]
    struct Held {
        prefix: std::collections::VecDeque<u8>,
        released: bool,
        polls: usize,
        dropped: bool,
        waker: Option<std::task::Waker>,
    }

    struct HeldRead(Arc<Mutex<Held>>);

    impl AsyncRead for HeldRead {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let mut held = self.0.lock().unwrap();
            held.polls += 1;
            if !held.prefix.is_empty() {
                let n = held.prefix.len().min(buf.remaining());
                let bytes: Vec<u8> = held.prefix.drain(..n).collect();
                buf.put_slice(&bytes);
                return std::task::Poll::Ready(Ok(()));
            }
            if held.released {
                return std::task::Poll::Ready(Ok(()));
            }
            held.waker = Some(cx.waker().clone());
            std::task::Poll::Pending
        }
    }

    impl Drop for HeldRead {
        fn drop(&mut self) {
            self.0.lock().unwrap().dropped = true;
        }
    }

    /// O-F4: a lost owner leaves the original adapter and its pending read to a bounded settlement, in every wait the
    /// read can be in (a header, a body, the drain after an oversize frame). Until the read ends, or its bound
    /// ([`READ_SETTLE`]) passes, the adapter is still held and polled, nothing is recorded as completed and the
    /// task's own end is no end of the stream. A read that completes is recorded as completed, with whether it saw the
    /// stream's end; one still pending at the bound is recorded as unobserved. The adapter's drop is read as neither.
    #[tokio::test(start_paused = true)]
    async fn a_lost_owner_keeps_its_pending_read_observed_until_it_ends_or_the_bound() {
        let tick = Duration::from_millis(100);
        for phase in ["header", "body", "drain"] {
            for release in [true, false] {
                let label = format!("{phase} released={release}");
                let out = Arc::new(Out::new(
                    Arc::new(RunCtl::default()),
                    Instant::now(),
                    Box::new(|| true),
                ));
                let ds = super::tests::core_downstream(Arc::new(FakeJob(Ok(()))));
                let fate = ds.acquire_reader().expect("the first reader slot");
                out.bind_reader(fate.clone());
                let held = Arc::new(Mutex::new(Held::default()));
                {
                    let mut h = held.lock().unwrap();
                    match phase {
                        "header" => h.prefix.extend([0u8, 0]),
                        "body" => {
                            h.prefix.extend(100u32.to_be_bytes());
                            h.prefix.extend([b'x'; 10]);
                        }
                        _ => {
                            h.prefix.extend(((MAX_FRAME as u32) + 1).to_be_bytes());
                            h.prefix.extend([0u8; 100]);
                        }
                    }
                }
                let (tx, rx) = mpsc::channel(2);
                let task = tokio::spawn(read_frames(
                    Box::new(HeldRead(held.clone())),
                    tx,
                    out.clone(),
                ));
                tokio::time::sleep(tick).await;
                assert!(held.lock().unwrap().polls > 0, "{label}: reading");
                assert_eq!(out.reader_end(), None, "{label}");
                assert_eq!(fate.get(), ReadFate::Reading, "{label}");
                drop(rx);
                tokio::time::timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap_or_else(|_| panic!("{label}: the task outlived its owner"))
                    .expect("the reader does not panic");
                assert_eq!(out.reader_end(), Some(ReadEnd::OwnerLost), "{label}");
                assert_eq!(
                    out.read_settle(),
                    None,
                    "{label}: the read has neither completed nor reached its bound"
                );
                assert!(
                    !held.lock().unwrap().dropped,
                    "{label}: the original adapter is still held by its settlement"
                );
                assert_eq!(fate.get(), ReadFate::Settling, "{label}");
                assert!(
                    ds.acquire_reader().is_none(),
                    "{label}: a pending read keeps the next start refused"
                );
                tokio::time::sleep(tick).await;
                if release {
                    let waker = {
                        let mut h = held.lock().unwrap();
                        h.released = true;
                        h.waker.take()
                    };
                    waker.expect("a read is pending").wake();
                    tokio::time::sleep(tick).await;
                    assert_eq!(
                        out.read_settle(),
                        Some(ReadSettle::Completed { ended: true }),
                        "{label}: an actual completion"
                    );
                    assert_eq!(fate.get(), ReadFate::Resolved, "{label}: resolved by it");
                } else {
                    tokio::time::sleep(READ_SETTLE).await;
                    assert_eq!(
                        out.read_settle(),
                        Some(ReadSettle::Unobserved),
                        "{label}: unobserved at the bound, not completed"
                    );
                    assert_eq!(fate.get(), ReadFate::Unobserved, "{label}");
                    assert!(
                        ds.acquire_reader().is_none(),
                        "{label}: an unobserved read keeps the refusal"
                    );
                }
                assert!(
                    held.lock().unwrap().dropped,
                    "{label}: the adapter goes with its settlement"
                );
                assert_eq!(
                    out.reader_end(),
                    Some(ReadEnd::OwnerLost),
                    "{label}: never inferred as the end of the stream"
                );
            }
        }
    }

    /// A source that delivers its prefix in one read and, in that very poll, loses its owner (the run's receiver goes
    /// away): the loss then falls between two raw reads, with no attempt of the next one outstanding. Every poll is
    /// counted, so what a lost owner left behind is told by the adapter's own first polls, never by a future that
    /// merely exists. Once its prefix is gone it stays pending and is never woken: a second poll is itself the failure.
    struct LosesOwner {
        prefix: Vec<u8>,
        owner: Arc<Mutex<Option<mpsc::Receiver<Frame>>>>,
        polls: Arc<AtomicUsize>,
        dropped: Arc<AtomicBool>,
    }

    impl AsyncRead for LosesOwner {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            this.polls.fetch_add(1, Ordering::SeqCst);
            if this.prefix.is_empty() {
                return std::task::Poll::Pending;
            }
            let n = this.prefix.len().min(buf.remaining());
            let bytes: Vec<u8> = this.prefix.drain(..n).collect();
            buf.put_slice(&bytes);
            drop(this.owner.lock().unwrap().take());
            std::task::Poll::Ready(Ok(()))
        }
    }

    impl Drop for LosesOwner {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    /// Binds a core standing whose owner was lost "ago" before now: the origin the settlement bound counts from.
    fn lost_ago(out: &Out, ago: Duration) {
        let shared = Arc::new(ReapShared {
            terminate: Mutex::new(Box::new(|| {}) as Box<dyn FnMut() + Send>),
            standing: watch::channel(Standing::Prerun).0,
            lost: watch::channel(false).0,
            lost_at: OnceLock::new(),
            settled: Box::new(|| {}),
        });
        let _ = shared
            .lost_at
            .set(Instant::now().checked_sub(ago).expect("a past instant"));
        out.bind_reap(shared);
    }

    /// R2-F1 (no new read on loss): an owner lost before a raw read was ever attempted leaves nothing in flight. The
    /// adapter is told apart by its own first poll: a loss before the task's first poll, between the chunks of a
    /// header, between the header and the body, or at the hand-off of an oversize header does not poll it again, starts
    /// no settlement, drops the source at once and resolves the shared slot. A loss instant already past the settlement
    /// bound changes nothing, since there is no read to observe.
    #[tokio::test(start_paused = true)]
    async fn a_loss_before_any_attempt_releases_the_source_untouched() {
        for expired in [false, true] {
            for phase in [
                "never polled",
                "between header chunks",
                "between header and body",
                "oversize hand-off",
            ] {
                let label = format!("{phase} expired={expired}");
                let out = Arc::new(Out::new(
                    Arc::new(RunCtl::default()),
                    Instant::now(),
                    Box::new(|| true),
                ));
                if expired {
                    lost_ago(&out, READ_SETTLE * 2);
                }
                let ds = super::tests::core_downstream(Arc::new(FakeJob(Ok(()))));
                let fate = ds.acquire_reader().expect("the first reader slot");
                out.bind_reader(fate.clone());
                let (tx, rx) = mpsc::channel(2);
                let owner = Arc::new(Mutex::new(Some(rx)));
                let (polls, dropped) = (
                    Arc::new(AtomicUsize::new(0)),
                    Arc::new(AtomicBool::new(false)),
                );
                let prefix: Vec<u8> = match phase {
                    "never polled" => Vec::new(),
                    "between header chunks" => vec![0, 0],
                    "between header and body" => 10u32.to_be_bytes().to_vec(),
                    _ => ((MAX_FRAME as u32) + 1).to_be_bytes().to_vec(),
                };
                if phase == "never polled" {
                    // The owner is gone before the reader task is first polled.
                    drop(owner.lock().unwrap().take());
                }
                let source = LosesOwner {
                    prefix,
                    owner: owner.clone(),
                    polls: polls.clone(),
                    dropped: dropped.clone(),
                };
                let task = tokio::spawn(read_frames(Box::new(source), tx, out.clone()));
                tokio::time::timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap_or_else(|_| panic!("{label}: the task outlived its owner"))
                    .expect("the reader does not panic");
                // A settlement would be a task of its own: give it every chance to appear.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let first = usize::from(phase != "never polled");
                assert_eq!(
                    polls.load(Ordering::SeqCst),
                    first,
                    "{label}: no adapter poll after the loss"
                );
                assert!(
                    dropped.load(Ordering::SeqCst),
                    "{label}: the source is released at once"
                );
                assert_eq!(out.reader_end(), Some(ReadEnd::OwnerLost), "{label}");
                assert_eq!(
                    out.read_settle(),
                    None,
                    "{label}: nothing was in flight, so nothing is settled"
                );
                assert_eq!(
                    fate.get(),
                    ReadFate::Resolved,
                    "{label}: the slot is positively resolved by the loss itself"
                );
                assert!(
                    ds.acquire_reader().is_some(),
                    "{label}: the next start is admitted"
                );
            }
        }
    }

    /// R2-F1 (original loss deadline): a read already pending when the owner is lost is observed only until the bound
    /// counted from the loss. A settlement that is entered after that bound polls nothing, not even the one pending
    /// read: it is let go unobserved, in every wait it can be in, and the refusal stays.
    #[tokio::test(start_paused = true)]
    async fn a_settlement_entered_after_its_bound_never_polls_the_pending_read() {
        let tick = Duration::from_millis(100);
        for phase in ["header", "body", "drain"] {
            let out = Arc::new(Out::new(
                Arc::new(RunCtl::default()),
                Instant::now(),
                Box::new(|| true),
            ));
            lost_ago(&out, READ_SETTLE * 2);
            let ds = super::tests::core_downstream(Arc::new(FakeJob(Ok(()))));
            let fate = ds.acquire_reader().expect("the first reader slot");
            out.bind_reader(fate.clone());
            let held = Arc::new(Mutex::new(Held::default()));
            {
                let mut h = held.lock().unwrap();
                match phase {
                    "header" => h.prefix.extend([0u8, 0]),
                    "body" => {
                        h.prefix.extend(100u32.to_be_bytes());
                        h.prefix.extend([b'x'; 10]);
                    }
                    _ => {
                        h.prefix.extend(((MAX_FRAME as u32) + 1).to_be_bytes());
                        h.prefix.extend([0u8; 100]);
                    }
                }
            }
            let (tx, rx) = mpsc::channel(2);
            let task = tokio::spawn(read_frames(
                Box::new(HeldRead(held.clone())),
                tx,
                out.clone(),
            ));
            tokio::time::sleep(tick).await;
            let before = held.lock().unwrap().polls;
            assert!(before > 0, "{phase}: a read is pending");
            assert_eq!(fate.get(), ReadFate::Reading, "{phase}");
            drop(rx);
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap_or_else(|_| panic!("{phase}: the task outlived its owner"))
                .expect("the reader does not panic");
            let watched = out.clone();
            until("the late settlement ended", move || {
                watched.read_settle().is_some()
            })
            .await;
            assert_eq!(
                out.read_settle(),
                Some(ReadSettle::Unobserved),
                "{phase}: nothing was observed after the bound"
            );
            assert_eq!(
                held.lock().unwrap().polls,
                before,
                "{phase}: the pending read was not polled again"
            );
            assert!(
                held.lock().unwrap().dropped,
                "{phase}: the adapter was let go"
            );
            assert_eq!(fate.get(), ReadFate::Unobserved, "{phase}");
            assert!(
                ds.acquire_reader().is_none(),
                "{phase}: an unobserved read keeps the refusal"
            );
            assert_eq!(out.reader_end(), Some(ReadEnd::OwnerLost), "{phase}");
        }
    }

    /// The held source of a read wait: the prefix a phase has already delivered, then pending.
    fn held_for(phase: &str) -> Arc<Mutex<Held>> {
        let held = Arc::new(Mutex::new(Held::default()));
        {
            let mut h = held.lock().unwrap();
            match phase {
                "header" => h.prefix.extend([0u8, 0]),
                "body" => {
                    h.prefix.extend(100u32.to_be_bytes());
                    h.prefix.extend([b'x'; 10]);
                }
                _ => {
                    h.prefix.extend(((MAX_FRAME as u32) + 1).to_be_bytes());
                    h.prefix.extend([0u8; 100]);
                }
            }
        }
        held
    }

    /// RD-F1 (the original deadline at every poll): a settlement entered in time keeps observing its one pending read
    /// only until the bound counted from the loss, and never polls the adapter at or after it: not on its own timer
    /// wake, and not when the read has become ready in the meantime, with or without a wake at the bound itself. A
    /// late success is never timely: the slot is left unobserved and keeps refusing, in every wait the read can be in.
    #[tokio::test(start_paused = true)]
    async fn a_settlement_entered_in_time_never_polls_its_pending_read_at_or_after_the_bound() {
        let tick = Duration::from_millis(100);
        for phase in ["header", "body", "drain"] {
            for wake in [
                "still pending",
                "ready, not woken",
                "ready, woken at the bound",
            ] {
                let label = format!("{phase}: {wake}");
                let out = Arc::new(Out::new(
                    Arc::new(RunCtl::default()),
                    Instant::now(),
                    Box::new(|| true),
                ));
                let ds = super::tests::core_downstream(Arc::new(FakeJob(Ok(()))));
                let fate = ds.acquire_reader().expect("the first reader slot");
                out.bind_reader(fate.clone());
                let held = held_for(phase);
                let (tx, rx) = mpsc::channel(2);
                let task = tokio::spawn(read_frames(
                    Box::new(HeldRead(held.clone())),
                    tx,
                    out.clone(),
                ));
                tokio::time::sleep(tick).await;
                assert!(held.lock().unwrap().polls > 0, "{label}: a read is pending");
                let lost = Instant::now();
                drop(rx);
                tokio::time::timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap_or_else(|_| panic!("{label}: the task outlived its owner"))
                    .expect("the reader does not panic");
                // The settlement is entered in time; its first look at the pending read is its last before the bound.
                tokio::time::sleep(tick).await;
                let in_time = held.lock().unwrap().polls;
                assert_eq!(out.read_settle(), None, "{label}: still observed in time");
                assert_eq!(fate.get(), ReadFate::Settling, "{label}");
                let bound = lost + READ_SETTLE;
                tokio::time::sleep_until(bound - tick).await;
                assert_eq!(out.read_settle(), None, "{label}: observed until the bound");
                if wake == "ready, not woken" {
                    // Ready before its own timer wake: only a poll at the bound could see it.
                    held.lock().unwrap().released = true;
                }
                tokio::time::sleep_until(bound).await;
                if wake == "ready, woken at the bound" {
                    let waker = {
                        let mut h = held.lock().unwrap();
                        h.released = true;
                        h.waker.take()
                    };
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                }
                tokio::time::sleep_until(bound + tick).await;
                assert_eq!(
                    out.read_settle(),
                    Some(ReadSettle::Unobserved),
                    "{label}: a late success is never timely"
                );
                assert_eq!(
                    held.lock().unwrap().polls,
                    in_time,
                    "{label}: no adapter poll at or after the bound"
                );
                assert!(
                    held.lock().unwrap().dropped,
                    "{label}: the adapter was let go"
                );
                assert_eq!(fate.get(), ReadFate::Unobserved, "{label}");
                assert!(
                    ds.acquire_reader().is_none(),
                    "{label}: an unobserved read keeps the refusal"
                );
                assert_eq!(out.reader_end(), Some(ReadEnd::OwnerLost), "{label}");
            }
        }
    }

    /// R2-F2: at an empty header position a failed read is not a clean end. The clean end decides nothing and halts
    /// nothing; the failed read takes the same ordered broken-input decision as any other invalid frame: before the
    /// hello (a pre-run fault), and with a first bridge call outstanding behind a held consumer (an active violation
    /// that retires the call, hands off one cancel after the run and never terminates the core early).
    #[tokio::test(start_paused = true)]
    async fn a_failed_read_at_an_empty_header_is_not_a_clean_end() {
        let mut w = wired();
        w.trip.fail();
        assert_eq!(
            w.verdicts(1).await,
            [Verdict::Fault],
            "a failed read before any frame"
        );
        assert!(w.out.violation(), "a failed read before any frame");
        let ends = w.ends.clone();
        until("the end follows the decision", move || {
            ends.load(Ordering::SeqCst) == 1
        })
        .await;
        w.finish().await;

        let mut w = wired();
        w.core = None;
        let ends = w.ends.clone();
        until("the clean end", move || ends.load(Ordering::SeqCst) == 1).await;
        assert!(
            w.seen.lock().unwrap().is_empty(),
            "a clean end before any frame decides nothing"
        );
        assert!(
            !w.out.violation() && !w.out.halted(),
            "a clean end before any frame halts nothing"
        );
        w.finish().await;

        for failed in [true, false] {
            let label = if failed { "failed read" } else { "clean end" };
            let mut w = wired();
            w.active().await;
            w.send(json!({"type": "started"})).await;
            w.send(call(0)).await;
            assert_eq!(
                w.verdicts(3).await[1..],
                [Verdict::Started, Verdict::Call { answer: true }],
                "{label}"
            );
            if failed {
                w.trip.fail();
                assert_eq!(w.verdicts(4).await[3], Verdict::Violation, "{label}");
                assert_eq!(
                    w.revoked.load(Ordering::SeqCst),
                    1,
                    "{label}: the outstanding first call lost its authority"
                );
                assert!(w.out.violation(), "{label}");
                w.a.open();
                let all = [run_frame(), cancel_frame("violation")].concat();
                let (a, total) = (w.a.clone(), all.len());
                until("the one cancel", move || a.len() == total).await;
                assert_eq!(
                    w.a.bytes(),
                    all,
                    "{label}: the run, then one cancel and nothing else"
                );
            } else {
                w.core = None;
                let ends = w.ends.clone();
                until("the clean end", move || ends.load(Ordering::SeqCst) == 1).await;
                assert_eq!(
                    w.seen.lock().unwrap().len(),
                    3,
                    "{label}: only the three frames were decided"
                );
                assert_eq!(
                    w.revoked.load(Ordering::SeqCst),
                    0,
                    "{label}: no call lost its authority"
                );
                assert!(!w.out.violation() && !w.out.halted(), "{label}");
                assert_eq!(
                    w.a.bytes(),
                    run_frame(),
                    "{label}: no cancel follows a clean end"
                );
            }
            w.finish().await;
            assert_eq!(w.ends.load(Ordering::SeqCst), 1, "{label}: one end follows");
        }
    }

    /// The frames of a core's stdin in order (a four-byte length and a JSON body each), and the bytes they used. A
    /// frame the adapter has only partly taken is not counted.
    fn complete_frames(bytes: &[u8]) -> (Vec<Value>, usize) {
        let (mut at, mut frames) = (0, Vec::new());
        while at + 4 <= bytes.len() {
            let n = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
                as usize;
            if at + 4 + n > bytes.len() {
                break;
            }
            frames.push(serde_json::from_slice(&bytes[at + 4..at + 4 + n]).expect("a JSON frame"));
            at += 4 + n;
        }
        (frames, at)
    }

    /// The types of the frames the core's stdin took, every byte accounted for.
    fn took(a: &Adapter) -> Vec<String> {
        let bytes = a.bytes();
        let (frames, used) = complete_frames(&bytes);
        assert_eq!(used, bytes.len(), "no partial frame was left");
        frames
            .iter()
            .map(|f| f["type"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// What the run loop's ledger insertions recorded on this test's thread (see [SETTLED]).
    fn ledger_seen() -> Vec<(u64, Value, bool)> {
        super::SETTLED.with(|s| s.borrow().clone())
    }

    /// The core's stdout, which fails its next read once tripped, over the production wiring of the observer.
    fn faulty_launch(
        waits: Waits,
        log: Log,
        stdout: Arc<Mutex<Option<DuplexStream>>>,
        input: Adapter,
        trip: Arc<Trip>,
    ) -> CoreLaunch {
        CoreLaunch::Pipes(Box::new(move || {
            let (to_gateway, gateway_out) = duplex(64 * 1024);
            *stdout.lock().unwrap() = Some(to_gateway);
            Ok(supervised_core(
                Probe {
                    waits,
                    killed: false,
                    log: log.clone(),
                },
                Box::new(Faulty {
                    inner: gateway_out,
                    trip: trip.clone(),
                }),
                Box::new(Handle(input.clone())),
            ))
        }))
    }

    /// The one tool call's ledger entry, as the run loop inserted it.
    fn the_entry(seen: &[(u64, Value, bool)], state: &str, reply: bool, label: &str) {
        assert_eq!(seen.len(), 1, "{label}: one entry for the one call");
        let (call_id, entry, had_reply) = &seen[0];
        assert_eq!(*call_id, 0, "{label}");
        assert_eq!(entry["route"], "tool", "{label}");
        assert_eq!(entry["server_id"], "synth", "{label}");
        assert_eq!(entry["tool_id"], "echo", "{label}");
        assert_eq!(entry["tool_sends"], 1, "{label}: the one send");
        assert_eq!(entry["metadata_sends"], 0, "{label}");
        assert_eq!(entry["downstream_state"], state, "{label}");
        assert_eq!(*had_reply, reply, "{label}: the receipt's reply");
    }

    /// RD-F4, the real run loop: a failed read and a clean end at an empty header, in `run` itself over a core
    /// the test writes to, the real guarded downstream with the controlled recipient, the actual dispatch, `Open`
    /// and its ledger insertion (seen through the cfg(test) capture [SETTLED], as no result can be presented after
    /// either ending), the actual relay bytes the core's stdin took, and the original backstop observed through the
    /// supervised child's kill log. The first call is pending at the recipient, or was answered before the ending.
    ///
    /// A failed read is the ordered violation: a pending call is abandoned (one cancellation to the recipient; its
    /// entry is the receipt's `outcome_unknown` and a later reply, classified late, replaces nothing and is relayed
    /// to nobody), an answered call keeps its own entry, and one cancel follows the run on the wire. A clean end
    /// decides and retires nothing: the pending call keeps running and its later reply is relayed and recorded as
    /// `response_received`; no cancel, no recipient cancellation. Either way no termination is asked before the
    /// original T0 + backstop, and the result is that backstop's.
    #[tokio::test(start_paused = true)]
    async fn a_real_run_tells_a_read_error_from_a_clean_end_with_a_first_call_pending_or_answered()
    {
        let tick = Duration::from_millis(200);
        for received in [false, true] {
            for close in [Close::ReadError, Close::CleanEnd] {
                let label = format!("received={received} {close:?}");
                super::SETTLED.with(|s| s.borrow_mut().clear());
                let seen: Arc<Mutex<Option<Value>>> = Arc::default();
                let capture = seen.clone();
                let (ds, probe) = downstream_with(Box::new(move |m| {
                    *capture.lock().unwrap() = Some(m.clone());
                    if received {
                        vec![reply_for(m, 4)]
                    } else {
                        vec![]
                    }
                }));
                warm(&ds).await;
                let ds = Arc::new(ds);
                let log: Log = Arc::default();
                let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
                let input = Adapter::default();
                input.open();
                let trip = Arc::new(Trip::default());
                let env = Env {
                    registration: Registration::listed(&[("synth", &["echo"])]),
                    principal: Principal { mode: Mode::G },
                    downstream: ds.clone(),
                    core: Arc::new(faulty_launch(
                        Waits::Never,
                        log.clone(),
                        stdout.clone(),
                        input.clone(),
                        trip.clone(),
                    )),
                };
                let ctl = Arc::new(RunCtl::default());
                let start = Instant::now();
                let task = tokio::spawn(run(env, "1".into(), false, json!(1), ctl.clone()));
                let watching = log.clone();
                until("the observer is watching the child", move || {
                    count(&watching, "wait") >= 1
                })
                .await;
                let owner = ctl.owner.get().expect("the run's owner").clone();
                put(&stdout, hello()).await;
                let (flag, adapter) = (owner.clone(), input.clone());
                until("the run frame was handed off and flushed", move || {
                    flag.handed_off() && adapter.flushed() >= 1
                })
                .await;
                put(&stdout, json!({"type": "started"})).await;
                put(&stdout, call(0)).await;
                let calls = probe.calls.clone();
                until("the recipient has the call", move || {
                    calls.load(Ordering::SeqCst) == 1
                })
                .await;
                let wire = |n: usize| {
                    let adapter = input.clone();
                    move || complete_frames(&adapter.bytes()).0.len() == n
                };
                if received {
                    until("the answer was relayed to the core", wire(2)).await;
                    assert_eq!(took(&input), ["run", "tool_result"], "{label}");
                    the_entry(&ledger_seen(), RESPONSE_RECEIVED, true, &label);
                } else {
                    tokio::time::sleep(tick).await;
                    assert!(ledger_seen().is_empty(), "{label}: the call is still open");
                    assert_eq!(took(&input), ["run"], "{label}");
                }

                match close {
                    Close::ReadError => {
                        trip.fail();
                        if received {
                            until("the one cancel", wire(3)).await;
                            assert_eq!(took(&input), ["run", "tool_result", "cancel"], "{label}");
                        } else {
                            until("the one cancel", wire(2)).await;
                            assert_eq!(took(&input), ["run", "cancel"], "{label}");
                        }
                        let frames = complete_frames(&input.bytes()).0;
                        assert_eq!(
                            frames.last().unwrap()["reason"],
                            "violation",
                            "{label}: the ordered violation's cancel"
                        );
                        if received {
                            assert_eq!(
                                (probe.cancels.load(Ordering::SeqCst), ds.late()),
                                (0, 0),
                                "{label}: the answered call is not cancelled"
                            );
                            the_entry(&ledger_seen(), RESPONSE_RECEIVED, true, &label);
                        } else {
                            let cancels = probe.cancels.clone();
                            until(
                                "the abandoned call's cancellation reached the recipient",
                                move || cancels.load(Ordering::SeqCst) == 1,
                            )
                            .await;
                            the_entry(
                                &ledger_seen(),
                                crate::result::OUTCOME_UNKNOWN,
                                false,
                                &label,
                            );
                            let id = seen
                                .lock()
                                .unwrap()
                                .clone()
                                .expect("the recipient saw the call");
                            probe.inject.send(reply_for(&id, 4)).await.unwrap();
                            let late = ds.clone();
                            until("the later reply was classified", move || late.late() == 1).await;
                            tokio::time::sleep(tick).await;
                            the_entry(
                                &ledger_seen(),
                                crate::result::OUTCOME_UNKNOWN,
                                false,
                                &label,
                            );
                            assert_eq!(
                                took(&input),
                                ["run", "cancel"],
                                "{label}: the late reply was relayed to nobody"
                            );
                        }
                    }
                    Close::CleanEnd => {
                        drop(stdout.lock().unwrap().take());
                        tokio::time::sleep(tick).await;
                        assert!(!task.is_finished(), "{label}: the run goes on");
                        assert_eq!(
                            probe.cancels.load(Ordering::SeqCst),
                            0,
                            "{label}: nothing was cancelled by the end"
                        );
                        if received {
                            assert_eq!(took(&input), ["run", "tool_result"], "{label}");
                            the_entry(&ledger_seen(), RESPONSE_RECEIVED, true, &label);
                        } else {
                            assert!(ledger_seen().is_empty(), "{label}: the call kept running");
                            assert_eq!(
                                took(&input),
                                ["run"],
                                "{label}: no cancel follows a clean end"
                            );
                            let id = seen
                                .lock()
                                .unwrap()
                                .clone()
                                .expect("the recipient saw the call");
                            probe.inject.send(reply_for(&id, 4)).await.unwrap();
                            until("the later reply was relayed", wire(2)).await;
                            assert_eq!(took(&input), ["run", "tool_result"], "{label}");
                            let frames = complete_frames(&input.bytes()).0;
                            assert_eq!(frames[1]["call_id"], 0, "{label}");
                            assert_eq!(
                                frames[1]["outcome"]["status"], RESPONSE_RECEIVED,
                                "{label}: the pending call kept its owner and got its reply"
                            );
                            the_entry(&ledger_seen(), RESPONSE_RECEIVED, true, &label);
                        }
                        assert_eq!(
                            (probe.cancels.load(Ordering::SeqCst), ds.late()),
                            (0, 0),
                            "{label}"
                        );
                    }
                }
                assert_eq!(
                    probe.calls.load(Ordering::SeqCst),
                    1,
                    "{label}: no further work was sent"
                );

                // The original backstop alone ends the active core: nothing before it, one request at it.
                assert_eq!(count(&log, "kill"), 0, "{label}: no early kill");
                tokio::time::sleep_until(start + BACKSTOP - Duration::from_millis(1)).await;
                assert_eq!(count(&log, "kill"), 0, "{label}: no kill before the bound");
                assert!(!task.is_finished(), "{label}: the run lasts to the bound");
                tokio::time::sleep_until(start + BACKSTOP + Duration::from_millis(50)).await;
                assert_eq!(count(&log, "kill"), 1, "{label}: one kill at the bound");
                let result = task.await.expect("the run does not panic");
                assert_eq!(
                    code_of(&result).as_deref(),
                    Some("CleanupFailed"),
                    "{label}: the backstop's end"
                );
                assert_eq!(ledger_seen().len(), 1, "{label}: still the one entry");
                assert!(input.dropped(), "{label}: the core's stdin was closed");
                ds.shutdown().await;
                probe.settled().await;
            }
        }
    }

    /// B3B-F5, the real run loop. The recipient answers in time; the check that prepares the outcome for the core then
    /// reads the clock past the work deadline. The check is controlled, not timed: the scripted read pair (in time /
    /// past the deadline) is consumed by the very preparation check of [run], the other facts are independent
    /// observations: the recipient's call count, the frames the core's stdin took, the per-call ledger insertion
    /// (through the cfg(test) capture [SETTLED]) and the guard's own receipt. Both Host revisions, both Host policies
    /// and both routes. A tool result prepared past the deadline is a Timeout that keeps its received state; one
    /// prepared in time is the recipient's result; neither sends or cancels anything more.
    #[tokio::test(start_paused = true)]
    async fn a_real_run_prepares_past_the_work_deadline_as_a_timeout_and_keeps_the_calls_ledger() {
        for modern in [false, true] {
            for exact in [false, true] {
                for tool in [true, false] {
                    for late in [false, true] {
                        let label =
                            format!("modern={modern} exact={exact} tool={tool} late={late}");
                        super::SETTLED.with(|s| s.borrow_mut().clear());
                        crate::guard::test_clock::clear();
                        let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 4)]));
                        let ds = Arc::new(ds);
                        // No warm-up: the Host guard must attach before any scope begins, and the call prepares and
                        // starts the one connection itself. A search reads the cold catalog (server-scale S6) and so
                        // has a result without any send.
                        let host = host_side(&ds, exact).await;
                        let log: Log = Arc::default();
                        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
                        let input = Adapter::default();
                        input.open();
                        let env = Env {
                            registration: Registration::listed(&[("synth", &["echo"])]),
                            principal: Principal { mode: Mode::G },
                            downstream: ds.clone(),
                            core: Arc::new(probe_launch_over(
                                Waits::Never,
                                log.clone(),
                                stdout.clone(),
                                input.clone(),
                            )),
                        };
                        let ctl = Arc::new(RunCtl::default());
                        let start = Instant::now();
                        let task =
                            tokio::spawn(run(env, "1".into(), modern, json!(1), ctl.clone()));
                        let watching = log.clone();
                        until("the observer is watching the child", move || {
                            count(&watching, "wait") >= 1
                        })
                        .await;
                        let owner = ctl.owner.get().expect("the run's owner").clone();
                        put(&stdout, hello()).await;
                        let (flag, adapter) = (owner.clone(), input.clone());
                        until("the run frame was handed off and flushed", move || {
                            flag.handed_off() && adapter.flushed() >= 1
                        })
                        .await;
                        put(&stdout, json!({"type": "started"})).await;
                        // The one scripted read the call's preparation check will make.
                        let now = Instant::now();
                        crate::guard::test_clock::script([if late {
                            now + Duration::from_secs(24 * 3600)
                        } else {
                            now
                        }]);
                        let frame = if tool {
                            call(0)
                        } else {
                            json!({"type": "tool_call", "call_id": 0, "server_id": RESERVED_ID,
                                "tool_id": "search_tools", "arguments": {"query": "echo"}})
                        };
                        put(&stdout, frame).await;
                        let wire = {
                            let adapter = input.clone();
                            move || complete_frames(&adapter.bytes()).0.len() == 2
                        };
                        until("the outcome was relayed to the core", wire).await;
                        assert_eq!(took(&input), ["run", "tool_result"], "{label}");
                        assert_eq!(
                            crate::guard::test_clock::left(),
                            0,
                            "{label}: the preparation check consumed the scripted read"
                        );
                        let frames = complete_frames(&input.bytes()).0;
                        let outcome = &frames[1]["outcome"];
                        assert_eq!(frames[1]["call_id"], 0, "{label}");
                        assert_eq!(
                            outcome.to_string().contains("Timeout"),
                            late,
                            "{label}: {outcome}"
                        );
                        if tool {
                            assert_eq!(outcome["status"], RESPONSE_RECEIVED, "{label}");
                            assert_eq!(outcome.get("error").is_some(), late, "{label}");
                            assert_eq!(outcome.get("result").is_some(), !late, "{label}");
                        }
                        // The per-call ledger entry: one, for this call, the receipt's own state.
                        let seen = ledger_seen();
                        assert_eq!(seen.len(), 1, "{label}: one entry");
                        let (call_id, entry, had_reply) = &seen[0];
                        assert_eq!(*call_id, 0, "{label}");
                        assert_eq!(
                            entry["route"],
                            if tool { "tool" } else { "discovery" },
                            "{label}"
                        );
                        assert_eq!(entry["tool_sends"], u64::from(tool), "{label}");
                        assert_eq!(
                            entry["metadata_sends"], 0,
                            "{label}: a search sends nothing"
                        );
                        if tool {
                            assert_eq!(entry["downstream_state"], RESPONSE_RECEIVED, "{label}");
                            assert!(*had_reply, "{label}: the receipt holds the reply");
                        } else {
                            assert!(entry.get("downstream_state").is_none(), "{label}");
                        }
                        assert_eq!(
                            (
                                probe.calls.load(Ordering::SeqCst),
                                probe.cancels.load(Ordering::SeqCst)
                            ),
                            (usize::from(tool), 0),
                            "{label}: no further send, no cancellation"
                        );
                        // The run goes on to its original backstop; nothing here ends it earlier.
                        tokio::time::sleep_until(start + BACKSTOP + Duration::from_millis(50))
                            .await;
                        // How the run ends is not this control's subject; that it ends, once, is.
                        let _ = task.await.expect("the run does not panic");
                        assert_eq!(ledger_seen().len(), 1, "{label}: still the one entry");
                        drop(host);
                        ds.shutdown().await;
                        probe.settled().await;
                    }
                }
            }
        }
    }

    /// Counts the terminations asked of the core: a failed read or a clean end asks for none.
    fn counting_reap(out: &Out) -> Arc<AtomicUsize> {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let shared = Arc::new(ReapShared {
            terminate: Mutex::new(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }) as Box<dyn FnMut() + Send>),
            standing: watch::channel(Standing::Prerun).0,
            lost: watch::channel(false).0,
            lost_at: OnceLock::new(),
            settled: Box::new(|| {}),
        });
        out.bind_reap(shared);
        asked
    }

    #[derive(Clone, Copy, Debug)]
    enum Close {
        ReadError,
        CleanEnd,
    }

    /// RD-F4: a failed read and a clean end at an empty header, over the real guarded downstream, the controlled
    /// synthetic recipient and the authoritative receipt, with the first bridge call genuinely pending at the recipient
    /// or already answered. A failed read is the ordered violation: the scope is retired at ingress, a pending call
    /// owes its one cancellation to the recipient (a later reply is classified late and replaces nothing), an
    /// answered call keeps its original receipt, no further work is accepted, the relay gets the run and exactly one
    /// cancel and nothing else, and no termination of the core is asked. A clean end decides and retires nothing:
    /// the pending call keeps its owner, its later reply is the receipt, no cancellation is sent and no byte follows
    /// the run. This is the receipt-level control over the guard's aggregate send counters: it has no run loop, no
    /// per-call ledger entry and no backstop (see the real-run control that follows it).
    #[tokio::test(start_paused = true)]
    async fn a_read_error_and_a_clean_end_differ_on_a_pending_and_a_received_first_call() {
        for received in [false, true] {
            for close in [Close::ReadError, Close::CleanEnd] {
                let label = format!("received={received} {close:?}");
                let seen: Arc<Mutex<Option<Value>>> = Arc::default();
                let capture = seen.clone();
                let (ds, probe) = downstream_with(Box::new(move |m| {
                    *capture.lock().unwrap() = Some(m.clone());
                    if received {
                        vec![reply_for(m, 4)]
                    } else {
                        vec![]
                    }
                }));
                let ds = Arc::new(ds);
                warm(&ds).await;
                let counters = ds.counters();
                let (calls_before, cancels_before) = (
                    counters.tools_call.load(Ordering::SeqCst),
                    counters.cancelled.load(Ordering::SeqCst),
                );
                let scope = ds.begin(Instant::now() + BACKSTOP);
                let mut w = real_wired(&ds, &scope);
                let terminations = counting_reap(&w.out);
                w.active().await;
                w.send(json!({"type": "started"})).await;
                w.send(call(0)).await;
                w.verdicts(3).await;
                let receipt = scope.relay();
                let target = echo_target();
                let mut first = Box::pin(scope.call_tool(&target, echo_params()));
                if received {
                    assert!(
                        matches!(drive(&mut first, || false).await, Some(Ok(_))),
                        "{label}: the reply was accepted before the ending"
                    );
                    assert!(receipt.reply().is_some(), "{label}");
                } else {
                    let calls = probe.calls.clone();
                    assert!(
                        drive(&mut first, move || calls.load(Ordering::SeqCst) == 1)
                            .await
                            .is_none(),
                        "{label}: the recipient has the call and does not answer it"
                    );
                }
                match close {
                    Close::ReadError => {
                        w.trip.fail();
                        assert_eq!(w.verdicts(4).await[3], Verdict::Violation, "{label}");
                        assert!(w.out.violation(), "{label}");
                        assert!(scope.owner().abandoned(), "{label}: retired at ingress");
                        if received {
                            assert_eq!(receipt.state(), RESPONSE_RECEIVED, "{label}");
                            assert!(receipt.reply().is_some(), "{label}: the original receipt");
                        } else {
                            let cancels = probe.cancels.clone();
                            until("the owed cancellation reached the recipient", move || {
                                cancels.load(Ordering::SeqCst) == 1
                            })
                            .await;
                            let id = seen
                                .lock()
                                .unwrap()
                                .clone()
                                .expect("the recipient saw the call");
                            probe.inject.send(reply_for(&id, 4)).await.unwrap();
                            let late = ds.clone();
                            until("the later reply was classified", move || late.late() == 1).await;
                            assert!(receipt.reply().is_none(), "{label}: no receipt");
                            assert_eq!(
                                receipt.state(),
                                crate::result::OUTCOME_UNKNOWN,
                                "{label}: the later reply replaced nothing"
                            );
                        }
                        assert!(
                            scope.call_tool(&target, echo_params()).await.is_err(),
                            "{label}: no further work is accepted"
                        );
                        w.a.open();
                        let all = [run_frame(), cancel_frame("violation")].concat();
                        let (a, total) = (w.a.clone(), all.len());
                        until("the one cancel", move || a.len() == total).await;
                        assert_eq!(
                            w.a.bytes(),
                            all,
                            "{label}: the run, then one cancel and no result"
                        );
                    }
                    Close::CleanEnd => {
                        w.core = None;
                        let ends = w.ends.clone();
                        until("the clean end", move || ends.load(Ordering::SeqCst) == 1).await;
                        assert_eq!(w.seen.lock().unwrap().len(), 3, "{label}: nothing decided");
                        assert!(!w.out.violation() && !w.out.halted(), "{label}");
                        assert!(
                            !scope.owner().abandoned(),
                            "{label}: nothing was retired by the end"
                        );
                        if !received {
                            let id = seen
                                .lock()
                                .unwrap()
                                .clone()
                                .expect("the recipient saw the call");
                            probe.inject.send(reply_for(&id, 4)).await.unwrap();
                            assert!(
                                matches!(drive(&mut first, || false).await, Some(Ok(_))),
                                "{label}: the pending call kept its owner and its reply"
                            );
                        }
                        assert_eq!(receipt.state(), RESPONSE_RECEIVED, "{label}");
                        assert!(receipt.reply().is_some(), "{label}");
                    }
                }
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let cancelled = matches!(close, Close::ReadError) && !received;
                assert_eq!(
                    (
                        probe.calls.load(Ordering::SeqCst),
                        probe.cancels.load(Ordering::SeqCst),
                        counters.tools_call.load(Ordering::SeqCst) - calls_before,
                        counters.cancelled.load(Ordering::SeqCst) - cancels_before,
                    ),
                    (1, usize::from(cancelled), 1, u64::from(cancelled)),
                    "{label}: the recipient's and the guard's aggregate send counters"
                );
                if !matches!(close, Close::ReadError) {
                    assert_eq!(
                        w.a.bytes(),
                        run_frame(),
                        "{label}: nothing is handed off after a clean end"
                    );
                }
                assert_eq!(
                    terminations.load(Ordering::SeqCst),
                    0,
                    "{label}: no termination of the core was asked"
                );
                drop(first);
                w.finish().await;
                drop(scope);
                ds.shutdown().await;
                probe.settled().await;
            }
        }
    }

    /// O-F3: a run lost after its first positive handoff leaves its core to the independent lifecycle owner, which
    /// settles it on its own: a natural exit, whenever it comes, settles the record at once and asks for no kill; an
    /// exit that never comes is settled by the one bounded termination at the original deadline. A lost requester is
    /// no completion in either case.
    #[tokio::test(start_paused = true)]
    async fn the_lifecycle_owner_settles_a_lost_active_run_by_a_natural_exit_or_the_bounded_termination()
     {
        let tick = Duration::from_millis(100);
        for waits in [Waits::Natural, Waits::Never] {
            let label = if waits == Waits::Natural {
                "natural exit"
            } else {
                "no exit"
            };
            let (task, ctl, log, stdout, start, input) = probe_run_over(waits, true).await;
            let owner = ctl.owner.get().expect("the run's owner").clone();
            put(&stdout, hello()).await;
            let (flag, adapter) = (owner.clone(), input.clone());
            until("the run frame was handed off and flushed", move || {
                flag.handed_off() && adapter.flushed() >= 1
            })
            .await;
            put(&stdout, json!({"type": "started"})).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            task.abort();
            let _ = task.await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert!(
                ctl.completed.get().is_none(),
                "{label}: a lost requester is no completion"
            );
            assert_eq!(count(&log, "kill"), 0, "{label}: nothing is killed early");
            if waits == Waits::Natural {
                let exit = Instant::now();
                log.lock().unwrap().push("exits");
                tokio::time::sleep(tick).await;
                let done = *ctl
                    .completed
                    .get()
                    .expect("the natural exit reached the record");
                assert!(
                    done >= exit && done <= exit + tick,
                    "{label}: when it exited"
                );
                assert!(
                    tokio::time::timeout(tick, ctl.finished()).await.is_ok(),
                    "{label}: the run is finished for the session end"
                );
                tokio::time::sleep_until(start + BACKSTOP + Duration::from_secs(2)).await;
                assert_eq!(
                    (count(&log, "kill"), count(&log, "retain")),
                    (0, 0),
                    "{label}: a confirmed exit asks for no termination"
                );
            } else {
                tokio::time::sleep_until(start + BACKSTOP - tick).await;
                assert_eq!(count(&log, "kill"), 0, "{label}");
                assert!(ctl.completed.get().is_none(), "{label}: still held");
                tokio::time::sleep_until(start + BACKSTOP + spawn::CLEANUP_WAIT + tick + tick)
                    .await;
                assert_eq!(
                    (count(&log, "kill"), count(&log, "retain")),
                    (1, 1),
                    "{label}: one request at the original deadline, the unconfirmed child retained"
                );
                let done = *ctl
                    .completed
                    .get()
                    .expect("the bounded termination settled it");
                assert!(
                    done >= start + BACKSTOP
                        && done <= start + BACKSTOP + spawn::CLEANUP_WAIT + tick,
                    "{label}: settled by the bounded observation"
                );
            }
        }
    }

    /// O-F3: a run lost at the first write, in each order. A pending first write, a positive prefix and a held flush
    /// are lost; the core is then killed at once only while no run byte was handed off, and kept to the original
    /// deadline from the first positive byte on. A pending first write that later becomes willing never receives a
    /// byte after the loss.
    #[tokio::test(start_paused = true)]
    async fn a_loss_at_the_first_write_is_decided_by_whether_a_byte_was_handed_off() {
        let tick = Duration::from_millis(100);
        for case in ["pending first write", "positive prefix", "held flush"] {
            let (task, ctl, log, stdout, start, input) = probe_run_over(Waits::Never, false).await;
            let owner = ctl.owner.get().expect("the run's owner").clone();
            put(&stdout, hello()).await;
            match case {
                "pending first write" => {}
                "positive prefix" => input.script(&[1]),
                _ => {
                    input.open();
                    input.hold_flush(true);
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            let active = case != "pending first write";
            assert_eq!(owner.handed_off(), active, "{case}: the owner's own fact");
            task.abort();
            let _ = task.await;
            if case == "pending first write" {
                input.open();
            }
            tokio::time::sleep(tick).await;
            let sent = input.len();
            if active {
                assert_eq!(
                    count(&log, "kill"),
                    0,
                    "{case}: kept to the original deadline"
                );
                assert!(sent > 0, "{case}: the prefix was handed off");
                tokio::time::sleep_until(start + BACKSTOP - tick).await;
                assert_eq!(count(&log, "kill"), 0, "{case}");
                tokio::time::sleep_until(start + BACKSTOP + tick).await;
                assert_eq!(
                    count(&log, "kill"),
                    1,
                    "{case}: one request at the deadline"
                );
            } else {
                assert_eq!(count(&log, "kill"), 1, "{case}: killed at once");
                assert_eq!(
                    sent, 0,
                    "{case}: no byte after the loss, though the adapter is willing"
                );
            }
        }
    }

    /// A Gateway over a probe core, with a real guard on its downstream: the run is started through the handler's own
    /// path ([`crate::server::Gateway::launch_run`]), and the session end is accepted by the actual guard.
    struct Served {
        gateway: crate::server::Gateway,
        ds: Arc<Downstream>,
        host: HostSide,
        ctl: Arc<RunCtl>,
        task: tokio::task::JoinHandle<CallToolResult>,
        log: Log,
        stdout: Arc<Mutex<Option<DuplexStream>>>,
        input: Adapter,
        start: Instant,
        sink: Arc<crate::server::Sink>,
    }

    async fn served(waits: Waits) -> Served {
        served_over(None, waits, true).await
    }

    /// As [`served`] over `launch` (a probe core when none): `observe` waits until the observer watches the child,
    /// which needs the task to have been polled.
    async fn served_over(launch: Option<CoreLaunch>, waits: Waits, observe: bool) -> Served {
        let log: Log = Arc::default();
        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
        let input = Adapter::default();
        input.open();
        let launch = launch.unwrap_or_else(|| {
            probe_launch_over(waits, log.clone(), stdout.clone(), input.clone())
        });
        let ds = Arc::new(super::tests::core_downstream(Arc::new(FakeJob(Ok(())))));
        let host = host_side(&ds, false).await;
        let sink = crate::server::Sink::new(crate::record::Record::new(
            "lifetime",
            Mode::G,
            crate::start::HintResult::Unverified,
            crate::record::JobResult::Ok,
        ));
        let gateway = crate::server::Gateway::with_core(
            registration(false),
            Principal { mode: Mode::G },
            ds.clone(),
            sink.clone(),
            launch,
        );
        let ctl = Arc::new(RunCtl::default());
        let start = Instant::now();
        let task = gateway
            .launch_run(&ctl, "1".into(), false, json!(1))
            .expect("the first run is admitted");
        if observe {
            let watching = log.clone();
            until("the observer is watching the child", move || {
                count(&watching, "wait") >= 1
            })
            .await;
        }
        Served {
            gateway,
            ds,
            host,
            ctl,
            task,
            log,
            stdout,
            input,
            start,
            sink,
        }
    }

    async fn active(s: &Served) {
        let owner = s.ctl.owner.get().expect("the run's owner").clone();
        put(&s.stdout, hello()).await;
        let (flag, adapter) = (owner, s.input.clone());
        until("the run frame was handed off and flushed", move || {
            flag.handed_off() && adapter.flushed() >= 1
        })
        .await;
        put(&s.stdout, json!({"type": "started"})).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    /// O-F2 (deterministic, no OS thread): the production shutdown sequence itself ([`crate::server::shut_down`], the very
    /// code of the session's end) over a real guard, a run started through the handler's path and an unconfirmed
    /// core. The record writer's two ends are test-owned (no thread to race the virtual clock): initiation of the
    /// final record is observed as an event on its channel, and its answer is held or given by the test. An active
    /// core that never exits and a held record: the run waits for its original backstop, the core gets exactly one
    /// termination, the final record is initiated, the record wait ends with the final flush interval still
    /// reserved, and the whole ends inside the one absolute deadline (never past the original backstop plus five
    /// seconds). An earlier end of the core's stream with a late watcher: five seconds from the accepted end; with a
    /// watcher so late that the budget has expired: the termination and the final record are still initiated and
    /// nothing is waited for. The virtual sleeps only advance the test's own clock; no real thread is involved.
    #[tokio::test(start_paused = true)]
    async fn the_production_shutdown_sequence_keeps_one_absolute_end() {
        let tick = Duration::from_millis(100);
        for (case, late) in [
            ("active core, held record", 0u64),
            ("earlier end, late watcher", 2),
            ("earlier end, expired budget", PRERUN_END.as_secs()),
        ] {
            let is_active = case.starts_with("active");
            let s = served(Waits::Never).await;
            if is_active {
                active(&s).await;
            } else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                drop(s.stdout.lock().unwrap().take());
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            s.host.handle.end(SessionEnd::Eof);
            let event = s.host.handle.ended_at().expect("the accepted end");
            // The watcher's late look: nothing has asked the run to stop yet.
            tokio::time::sleep(Duration::from_secs(late)).await;
            let (last, final_version) = std::sync::mpsc::channel();
            let (answer, published) = oneshot::channel::<bool>();
            let mut answer = Some(answer);
            let record_of = {
                let sink = s.sink.clone();
                move || sink.snapshot()
            };
            let begun = Instant::now();
            let chain = crate::server::shut_down(
                &s.gateway,
                &s.ds,
                event,
                Some((last, published)),
                &record_of,
            );
            tokio::pin!(chain);
            let mut asked = None;
            let (_, _, deadline) = loop {
                tokio::select! {
                    out = &mut chain => break out,
                    () = tokio::time::sleep(Duration::from_millis(10)) => {
                        if asked.is_none() && final_version.try_recv().is_ok() {
                            asked = Some(Instant::now());
                            // The held record is never answered; the others are answered once it was asked for.
                            if !is_active {
                                let _ = answer.take().map(|a| a.send(true));
                            }
                        }
                    }
                }
            };
            let finished = Instant::now();
            let initiated = asked.is_some() || final_version.try_recv().is_ok();
            assert!(initiated, "{case}: the final record was initiated");
            assert!(
                finished <= deadline + tick,
                "{case}: ended {:?} past the one absolute deadline",
                finished.saturating_duration_since(deadline)
            );
            assert_eq!(
                count(&s.log, "kill"),
                1,
                "{case}: one termination of the core"
            );
            if is_active {
                assert!(
                    deadline <= s.start + BACKSTOP + PRERUN_END,
                    "{case}: never past the original backstop plus five seconds"
                );
                assert!(
                    finished >= s.start + BACKSTOP,
                    "{case}: the active core's wait"
                );
                assert!(
                    finished + FLUSH_WAIT <= deadline + tick,
                    "{case}: the final flush interval was reserved"
                );
            } else {
                assert_eq!(
                    deadline,
                    event + PRERUN_END,
                    "{case}: counted from the accepted end"
                );
            }
            if late == PRERUN_END.as_secs() {
                assert!(begun >= deadline, "{case}: the budget had already expired");
                assert!(finished <= begun + tick, "{case}: nothing was waited for");
            }
            drop(answer);
            let _ = s.task.await;
        }
    }

    /// The bound of every real wait on an OS thread. A thread's progress is observed only by such a bounded wait on
    /// its own report, never by advancing the virtual clock to guess at it.
    const REAL: Duration = Duration::from_secs(5);

    /// Signals on drop: handed to a thread's closure, it reports that the thread released it, which is its end.
    struct Ends(std::sync::mpsc::Sender<()>);

    impl Drop for Ends {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    /// What the test holds of the record writer's and the flush's threads. Dropping it releases every held gate and
    /// then observes the writer thread's end within a bound, also while a failed assertion unwinds, so no held thread
    /// is left behind and nothing is joined without a bounded observation first.
    struct Gates {
        prior: Option<std::sync::mpsc::Sender<()>>,
        flush: Option<std::sync::mpsc::Sender<()>>,
        writer_ended: Option<std::sync::mpsc::Receiver<()>>,
        flush_ended: Option<std::sync::mpsc::Receiver<()>>,
    }

    impl Gates {
        fn writer_ended(&mut self) {
            if let Some(ended) = self.writer_ended.take() {
                assert!(
                    ended.recv_timeout(REAL).is_ok(),
                    "the record writer thread ended"
                );
            }
        }

        /// Releases the flush gate and then observes the flush callback's end within a bound.
        fn flush_ended(&mut self) {
            drop(self.flush.take());
            if let Some(ended) = self.flush_ended.take() {
                assert!(
                    ended.recv_timeout(REAL).is_ok(),
                    "the flush thread ended once released"
                );
            }
        }
    }

    impl Drop for Gates {
        /// Every gate is released first, then each thread's end is observed within a bound; nothing here panics, so
        /// the first assertion failure of an unwinding test is the one reported.
        fn drop(&mut self) {
            drop(self.prior.take());
            drop(self.flush.take());
            for ended in [self.writer_ended.take(), self.flush_ended.take()]
                .into_iter()
                .flatten()
            {
                let _ = ended.recv_timeout(REAL);
            }
        }
    }

    /// RD-F3: a fixture that unwinds on its first failed assertion still releases its held flush thread and observes
    /// that thread's end before it is gone, and the first failure is the one reported. The thread is fixed and finite.
    /// It reports twice, in order: first on the channel the teardown owns (whether that report found its receiver still
    /// alive is recorded), then on a second channel the test owns. Only a positive bounded receive of the second report
    /// permits the join; an unconfirmed completion fails without joining, and no flag set before a report stands for it.
    #[test]
    fn an_unwinding_fixture_releases_and_observes_its_held_threads() {
        let delivered = Arc::new(AtomicBool::new(false));
        let record = delivered.clone();
        let (hold, gate) = std::sync::mpsc::channel::<()>();
        let (ended_tx, ended) = std::sync::mpsc::channel::<()>();
        let (done_tx, done) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = gate.recv_timeout(REAL);
            record.store(ended_tx.send(()).is_ok(), Ordering::SeqCst);
            let _ = done_tx.send(());
        });
        let gates = Gates {
            prior: None,
            flush: Some(hold),
            writer_ended: None,
            flush_ended: Some(ended),
        };
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _gates = gates;
            panic!("the first failed assertion");
        }));
        let payload = failed.expect_err("the fixture unwound");
        assert_eq!(
            payload.downcast_ref::<&str>().copied(),
            Some("the first failed assertion"),
            "the teardown added no failure of its own"
        );
        assert!(
            done.recv_timeout(REAL).is_ok(),
            "the held flush thread reported its end within the bound"
        );
        assert!(
            delivered.load(Ordering::SeqCst),
            "its first report reached the teardown's receiver, which was still observing it"
        );
        thread.join().expect("the flush thread ended");
    }

    #[derive(Clone, Copy, Debug)]
    enum Chain {
        /// An active core that never exits, a synth that never exits, a prior record publication held on the
        /// writer's thread and a flush that does not end in time.
        Slow,
        /// The core's stream ended early and the watcher looked late: a synth that exits at once, a prior publication
        /// the test ends once the final version is initiated, and a flush that ends at once.
        EarlyEnd,
        /// The budget had expired when the first look came: every stage is initiated and none is waited for.
        Expired,
    }

    /// R2-F4: the whole shutdown chain over the production code of every stage: the run's end, synth's termination
    /// (through a cfg(test) stand-in observed by the very absolute wait the production child uses), the real record
    /// writer thread with a prior publication held in progress while the final version is initiated, and the real final
    /// flush wait (the virtual interval left becomes the real deadline once, at the clock boundary). Each stage's
    /// initiation and disposition is asserted. The OS threads are observed only by bounded real waits on their own
    /// reports; the virtual clock is never advanced to infer one, and every held gate is released on unwind.
    #[tokio::test(start_paused = true)]
    async fn the_full_shutdown_chain_initiates_and_bounds_every_stage() {
        let tick = Duration::from_millis(100);
        for (case, late) in [
            (Chain::Slow, 0u64),
            (Chain::EarlyEnd, 2),
            (Chain::Expired, PRERUN_END.as_secs()),
        ] {
            let s = served(Waits::Never).await;
            match case {
                Chain::Slow => active(&s).await,
                _ => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    drop(s.stdout.lock().unwrap().take());
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            let stand = crate::downstream::StandIn::new(matches!(case, Chain::EarlyEnd));
            s.ds.install_stand_in(stand.clone());

            // The real record writer. A prior publication is held in progress on its thread before the chain starts,
            // and the final version is observably distinct from it.
            let (entered_tx, entered) = std::sync::mpsc::channel::<u64>();
            let (prior, gate) = std::sync::mpsc::channel::<()>();
            let (ended_tx, writer_ended) = std::sync::mpsc::channel::<()>();
            let ends = Ends(ended_tx);
            let publish: crate::server::Publish = Box::new(move |record| {
                let _held = &ends;
                let version = record.unexpressible_tools;
                let _ = entered_tx.send(version);
                if version == 1 {
                    let _ = gate.recv_timeout(REAL);
                }
                true
            });
            let mut gates = Gates {
                prior: Some(prior),
                flush: None,
                writer_ended: Some(writer_ended),
                flush_ended: None,
            };
            let sink = s.sink.clone();
            let baseline = sink.snapshot();
            let (last, published) =
                crate::server::spawn_writer(publish, baseline, move || sink.snapshot());
            s.sink.record.lock().unwrap().unexpressible_tools = 1;
            assert_eq!(
                entered.recv_timeout(REAL),
                Ok(1),
                "{case:?}: the prior publication is in progress"
            );
            s.sink.record.lock().unwrap().unexpressible_tools = 2;

            s.host.handle.end(SessionEnd::Eof);
            let event = s.host.handle.ended_at().expect("the accepted end");
            // The watcher's late look: nothing has asked the run to stop yet.
            tokio::time::sleep(Duration::from_secs(late)).await;
            let initiated = Arc::new(AtomicBool::new(false));
            let record_of = {
                let (sink, flag) = (s.sink.clone(), initiated.clone());
                move || {
                    flag.store(true, Ordering::SeqCst);
                    sink.snapshot()
                }
            };
            let begun = Instant::now();
            let chain = crate::server::shut_down(
                &s.gateway,
                &s.ds,
                event,
                Some((last, published)),
                &record_of,
            );
            tokio::pin!(chain);
            let mut coordinated = false;
            let (record, line, deadline) = loop {
                tokio::select! {
                    out = &mut chain => break out,
                    () = tokio::time::sleep(Duration::from_millis(10)) => {
                        if initiated.load(Ordering::SeqCst) && !coordinated {
                            coordinated = true;
                            if matches!(case, Chain::EarlyEnd) {
                                // Real, bounded waits only: the prior publication ends, the writer takes the final
                                // version and publishes it, and the thread ends, all before the clock moves again.
                                drop(gates.prior.take());
                                assert_eq!(
                                    entered.recv_timeout(REAL),
                                    Ok(2),
                                    "{case:?}: the final version entered the writer"
                                );
                                gates.writer_ended();
                            }
                        }
                    }
                }
            };
            let finished = Instant::now();

            // The run's end and the core's termination.
            assert_eq!(
                count(&s.log, "kill"),
                1,
                "{case:?}: one termination of the core"
            );
            assert!(
                finished <= deadline + tick,
                "{case:?}: ended {:?} past the one absolute deadline",
                finished.saturating_duration_since(deadline)
            );
            // Synth's termination: initiated once whatever time was left, observed within its own limit.
            assert_eq!(
                stand.kills(),
                1,
                "{case:?}: synth's termination was initiated once"
            );
            let (seen_from, seen_to, exited) = stand.observed().expect("synth was observed");
            assert!(
                seen_to.saturating_duration_since(seen_from) <= KILL_WAIT,
                "{case:?}: synth was observed past its own limit"
            );
            let reserve = deadline
                .checked_sub(RECORD_WAIT + FLUSH_WAIT)
                .unwrap_or(seen_from);
            assert!(
                seen_to <= reserve.max(seen_from) + tick,
                "{case:?}: synth's observation took the time reserved for the stages after it"
            );
            // The final record: initiated, distinct from the prior one.
            assert!(
                initiated.load(Ordering::SeqCst),
                "{case:?}: the final record was initiated"
            );
            assert_eq!(record.unexpressible_tools, 2, "{case:?}: the final version");
            match case {
                Chain::Slow => {
                    assert!(!exited, "{case:?}: a slow synth was not seen to exit");
                    assert!(
                        finished >= s.start + BACKSTOP,
                        "{case:?}: the active core's wait"
                    );
                    assert!(
                        deadline <= s.start + BACKSTOP + PRERUN_END,
                        "{case:?}: never past the original backstop plus five seconds"
                    );
                    assert!(
                        finished + FLUSH_WAIT <= deadline + tick,
                        "{case:?}: the final flush interval was reserved"
                    );
                }
                Chain::EarlyEnd => {
                    assert!(exited, "{case:?}: a prompt synth was seen to exit");
                    assert_eq!(seen_to, seen_from, "{case:?}: nothing was waited for");
                    assert_eq!(
                        deadline,
                        event + PRERUN_END,
                        "{case:?}: counted from the accepted end"
                    );
                    assert!(
                        line.is_none(),
                        "{case:?}: the final version was published in time"
                    );
                }
                Chain::Expired => {
                    assert!(
                        begun >= deadline,
                        "{case:?}: the budget had already expired"
                    );
                    assert!(finished <= begun + tick, "{case:?}: nothing was waited for");
                    assert!(
                        !exited,
                        "{case:?}: an expired budget leaves nothing to observe"
                    );
                    assert_eq!(seen_to, seen_from, "{case:?}: nothing was waited for");
                }
            }
            if !matches!(case, Chain::EarlyEnd) {
                assert_eq!(
                    entered.try_recv(),
                    Err(std::sync::mpsc::TryRecvError::Empty),
                    "{case:?}: the final version was not published while the prior one was held"
                );
            }

            // The final flush: the virtual interval left is converted once into a real deadline.
            let remaining = deadline.saturating_duration_since(Instant::now());
            let std_deadline = std::time::Instant::now() + remaining;
            let (flush_in, flush_entered) = std::sync::mpsc::channel::<()>();
            let (hold, flush_gate) = std::sync::mpsc::channel::<()>();
            let (flush_out, flush_ended) = std::sync::mpsc::channel::<()>();
            // The teardown owns the flush's end before the callback exists; the slow rows hold its gate, and the
            // prompt row releases it before the real flush path starts.
            gates.flush_ended = Some(flush_ended);
            if matches!(case, Chain::EarlyEnd) {
                drop(hold);
            } else {
                gates.flush = Some(hold);
            }
            let started = std::time::Instant::now();
            let in_time = crate::server::flush_within(Some(std_deadline), move || {
                let _ = flush_in.send(());
                let _ = flush_gate.recv_timeout(REAL);
                let _ = flush_out.send(());
            });
            let waited = started.elapsed();
            assert_eq!(
                flush_entered.recv_timeout(REAL),
                Ok(()),
                "{case:?}: the final flush was initiated whatever time was left"
            );
            assert_eq!(
                in_time,
                matches!(case, Chain::EarlyEnd),
                "{case:?}: the flush's disposition"
            );
            if matches!(case, Chain::Expired) {
                assert!(
                    waited < FLUSH_WAIT,
                    "{case:?}: an expired budget waits for nothing"
                );
            }
            gates.flush_ended();

            // The held prior publication ends last; the writer then publishes the final version and ends.
            if !matches!(case, Chain::EarlyEnd) {
                drop(gates.prior.take());
                assert_eq!(
                    entered.recv_timeout(REAL),
                    Ok(2),
                    "{case:?}: the final version was published once the prior one ended"
                );
                gates.writer_ended();
            }
            drop(gates);
            let _ = s.task.await;
        }
    }

    /// O-F3, through the session end: a run task that failed after its core's first positive handoff stays registered
    /// while its independent lifecycle owner still holds the core, so the session end waits for it: until a natural
    /// exit (at once, with the five seconds counted from it) or the bounded termination at the original deadline,
    /// never an immediate end that would leave the process to end a still-active core early. A following request
    /// offered in between is refused before anything starts (no second core) and can neither retire nor stop that
    /// registration.
    #[tokio::test(start_paused = true)]
    async fn a_failed_run_task_stays_registered_until_its_core_is_settled() {
        let tick = Duration::from_millis(100);
        for waits in [Waits::Natural, Waits::Never] {
            let label = if waits == Waits::Natural {
                "natural exit"
            } else {
                "no exit"
            };
            let s = served(waits).await;
            active(&s).await;
            s.task.abort();
            let failed = s.task.await;
            assert!(failed.is_err(), "{label}: the task failed");
            s.gateway.retire_run(&s.ctl);
            let b = Arc::new(RunCtl::default());
            assert!(
                s.gateway
                    .launch_run(&b, "2".into(), false, json!(2))
                    .is_none(),
                "{label}: the following request is refused while the earlier lifecycle is unsettled"
            );
            s.gateway.retire_run(&b);
            assert_eq!(
                count(&s.log, "wait"),
                1,
                "{label}: no second core was created"
            );
            assert!(
                !s.ctl.is_done(),
                "{label}: the refused request settled nothing"
            );
            s.host.handle.end(SessionEnd::Eof);
            let event = s.host.handle.ended_at().expect("the accepted end");
            let gateway = s.gateway.clone();
            let ending = tokio::spawn(async move { gateway.end_run_by(event).await });
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert!(
                !ending.is_finished(),
                "{label}: the session end waits for the core"
            );
            assert_eq!(count(&s.log, "kill"), 0, "{label}: nothing is killed early");
            if waits == Waits::Natural {
                let exit = Instant::now();
                s.log.lock().unwrap().push("exits");
                tokio::time::sleep(tick * 2).await;
                assert!(ending.is_finished(), "{label}: ended with the natural exit");
                let deadline = ending.await.expect("the wait ends");
                let done = *s.ctl.completed.get().expect("the settled record");
                assert!(done >= exit && done <= exit + tick, "{label}");
                assert_eq!(deadline, done.max(event) + PRERUN_END, "{label}");
                assert_eq!(count(&s.log, "kill"), 0, "{label}");
            } else {
                tokio::time::sleep_until(s.start + BACKSTOP - tick).await;
                assert!(
                    !ending.is_finished(),
                    "{label}: still held before the deadline"
                );
                assert_eq!(count(&s.log, "kill"), 0, "{label}");
                tokio::time::sleep_until(s.start + BACKSTOP + PRERUN_CORE_WAIT + tick).await;
                let deadline = ending.await.expect("the wait ends");
                assert_eq!(count(&s.log, "kill"), 1, "{label}: one bounded termination");
                assert!(
                    deadline <= s.start + BACKSTOP + PRERUN_END,
                    "{label}: never past the original backstop plus five seconds"
                );
            }
        }
    }

    /// O-F3: a run task that ends before its first poll (aborted) or with no core ever created (a fixed test-only panic
    /// before the start, outside the order gate) settles its own record and frees the registration, so the next
    /// request is admitted. A task that did create a core is the case above.
    #[tokio::test(start_paused = true)]
    async fn a_task_that_never_owned_a_core_settles_its_record_and_frees_the_registration() {
        let before_first_poll = {
            let s = served_over(None, Waits::Never, false).await;
            s.task.abort();
            let failed = s.task.await.expect_err("the task was cancelled");
            assert!(failed.is_cancelled(), "a cancellation, not an unwind");
            assert_eq!(count(&s.log, "wait"), 0, "never polled: no core");
            (s.gateway.clone(), s.ctl.clone(), s.ds.clone(), None)
        };
        let failing_start = {
            // A fixed test-only panic taken before any core exists and outside the order gate, so the gate is not
            // poisoned and the scope's own cleanup runs normally while the task unwinds with the real settle guard.
            let s = served_over(Some(CoreLaunch::PanicsBeforeStart), Waits::Never, false).await;
            let failed = s.task.await.expect_err("the start panicked");
            assert!(failed.is_panic(), "an unwind, not a cancellation");
            (
                s.gateway.clone(),
                s.ctl.clone(),
                s.ds.clone(),
                Some(ReadFate::Resolved),
            )
        };
        for (label, (gateway, ctl, ds, slot)) in [
            ("aborted before its first poll", before_first_poll),
            ("failed start", failing_start),
        ] {
            assert!(
                ctl.is_done(),
                "{label}: the task's own guard settled the record"
            );
            assert_eq!(
                ds.reader_fate(),
                slot,
                "{label}: a start that created no reader leaves its slot resolved or never acquired"
            );
            gateway.retire_run(&ctl);
            let next = Arc::new(RunCtl::default());
            let task = gateway
                .launch_run(&next, "2".into(), false, json!(2))
                .unwrap_or_else(|| panic!("{label}: the next request is admitted"));
            task.abort();
            let _ = task.await;
        }
    }

    /// The core's stdout is the test's held read: every creation is recorded, so the peak number of retained readers
    /// is counted apart from the run's own observations.
    fn held_launch(
        waits: Waits,
        log: Log,
        helds: Arc<Mutex<Vec<Arc<Mutex<Held>>>>>,
        input: Adapter,
    ) -> CoreLaunch {
        CoreLaunch::Pipes(Box::new(move || {
            let held = Arc::new(Mutex::new(Held::default()));
            held.lock().unwrap().prefix.extend(ToCore::wire(&hello()));
            helds.lock().unwrap().push(held.clone());
            Ok(supervised_core(
                Probe {
                    waits,
                    killed: false,
                    log: log.clone(),
                },
                Box::new(HeldRead(held)),
                Box::new(Handle(input.clone())),
            ))
        }))
    }

    /// O-F4 across sequential runs: the child exits naturally and the writer settles first, while the original raw
    /// read stays held. The next start is refused (one reader exists, one held read is retained, no second core is
    /// created) until that very read completes; then it is admitted and the peak stays one retained reader.
    #[tokio::test(start_paused = true)]
    async fn the_next_core_is_refused_while_the_earlier_read_is_unresolved_and_starts_once_it_is() {
        let log: Log = Arc::default();
        let helds: Arc<Mutex<Vec<Arc<Mutex<Held>>>>> = Arc::default();
        let input = Adapter::default();
        input.open();
        let env = env_over(
            held_launch(Waits::Natural, log.clone(), helds.clone(), input.clone()),
            false,
        );
        let ds = env.downstream.clone();
        let next = || Env {
            registration: env.registration.clone(),
            principal: env.principal,
            downstream: ds.clone(),
            core: env.core.clone(),
        };
        let retained = || {
            helds
                .lock()
                .unwrap()
                .iter()
                .filter(|held| !held.lock().unwrap().dropped)
                .count()
        };
        let ctl = Arc::new(RunCtl::default());
        let first = tokio::spawn(run(next(), "1".into(), false, json!(1), ctl.clone()));
        let watching = log.clone();
        until("the observer is watching the child", move || {
            count(&watching, "wait") >= 1
        })
        .await;
        let owner = ctl.owner.get().expect("the run's owner").clone();
        let adapter = input.clone();
        until("the run frame was handed off and flushed", move || {
            owner.handed_off() && adapter.flushed() >= 1
        })
        .await;
        first.abort();
        let _ = first.await;
        let slot = ds.clone();
        until("the owner's loss reached the shared slot", move || {
            slot.reader_fate() == Some(ReadFate::Settling)
        })
        .await;
        log.lock().unwrap().push("exits");
        let writer = ds.clone();
        until("the child exited and the writer settled", move || {
            writer
                .core_writer()
                .is_some_and(|w| w.get() == Fate::Settled)
        })
        .await;
        let finished = ctl.clone();
        until("the lifecycle owner settled the core", move || {
            finished.is_done()
        })
        .await;
        assert_eq!(retained(), 1, "the original read is still retained");
        let refused = run(
            next(),
            "2".into(),
            false,
            json!(2),
            Arc::new(RunCtl::default()),
        )
        .await;
        assert_eq!(code_of(&refused).as_deref(), Some("VerificationFailed"));
        assert_eq!(
            helds.lock().unwrap().len(),
            1,
            "no second core or reader was created"
        );
        assert_eq!(retained(), 1, "peak retained readers");
        // The original read completes: the slot is resolved by it and the next start is admitted.
        let waker = {
            let held = helds.lock().unwrap()[0].clone();
            let mut held = held.lock().unwrap();
            held.released = true;
            held.waker.take()
        };
        waker.expect("the original read is pending").wake();
        let slot = ds.clone();
        until("the read completed and resolved the slot", move || {
            slot.reader_fate() == Some(ReadFate::Resolved)
        })
        .await;
        let second_ctl = Arc::new(RunCtl::default());
        let second = tokio::spawn(run(next(), "3".into(), false, json!(3), second_ctl));
        let created = helds.clone();
        until("the next core started", move || {
            created.lock().unwrap().len() == 2
        })
        .await;
        assert_eq!(
            retained(),
            1,
            "the earlier reader was released before the next was retained"
        );
        second.abort();
        let _ = second.await;
    }

    // ------------------------------------------------ the admission axes

    /// The Host revision, the registration settings version and the mode are separate axes. Only a Gateway mode
    /// principal reaches a core start (no grant is consulted); every other combination is denied before any core is
    /// created, for both Host revisions.
    #[tokio::test(start_paused = true)]
    async fn the_three_axes_decide_admission_before_any_core_start() {
        for modern in [false, true] {
            for v2 in [false, true] {
                for mode in [Mode::G, Mode::H] {
                    let label = format!("modern={modern} v2={v2} mode={mode:?}");
                    let (mut env, starts) = admission(None);
                    env.principal = Principal { mode };
                    env.registration = registration(v2);
                    let allowed = mode == Mode::G;
                    let result = run(
                        env,
                        "1".into(),
                        modern,
                        json!(1),
                        Arc::new(RunCtl::default()),
                    )
                    .await;
                    assert_eq!(
                        starts.load(Ordering::SeqCst),
                        usize::from(allowed),
                        "{label}"
                    );
                    let expected = if allowed {
                        "VerificationFailed"
                    } else {
                        "AuthorizationDenied"
                    };
                    assert_eq!(code_of(&result).as_deref(), Some(expected), "{label}");
                }
            }
        }
    }

    // ------------------------------------------------ F7-RR2-F1: a Host stop at a partial relay result keeps the ledger

    // The public selector controls_rr2_f7_relay_host_stop_by_phase (tests/authorization.rs) stops a real session's run
    // through the Host's own cancel or end of input while the first relay result is held at the core adapter, but a
    // stopped run presents no run object and the public API shows no ledger. This private selector is its pair: the same
    // events through the same actual guard, Gateway handler and run loop, with the ledger observed through the cfg(test)
    // captures [SETTLED] (each insertion) and [LEDGER_END] (the loop's own ledger when it ended). Its core is the
    // supervised fake of [probe_launch_over]; its recipient is the scripted one of either generation ([recipient_revision]),
    // so the selector loops route x policy format x Host revision x peer generation x hold phase x Host event, the 96
    // rows of the public selector's two partial phases (cold downstream start: no warm-up call is made).

    /// The relayed routes: the tool and the two reserved discovery tools.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Route {
        Tool,
        Search,
        Definition,
    }

    impl Route {
        const ALL: [Route; 3] = [Route::Tool, Route::Search, Route::Definition];

        fn discovery(self) -> bool {
            self != Route::Tool
        }

        /// The ids the ledger names for this route's call.
        fn ids(self) -> (&'static str, &'static str) {
            match self {
                Route::Tool => ("synth", "echo"),
                Route::Search => (RESERVED_ID, SEARCH_TOOLS),
                Route::Definition => (RESERVED_ID, GET_TOOL_DEFINITION),
            }
        }

        /// The core's frame for call 0 of this route; the permitted synthetic argument of both policy formats.
        fn frame(self) -> Value {
            let (server_id, tool_id) = self.ids();
            let arguments = match self {
                Route::Tool => json!({"message": "synthetic"}),
                Route::Search => json!({"query": "o"}),
                Route::Definition => json!({"server_id": "synth", "tool_id": "echo"}),
            };
            json!({"type": "tool_call", "call_id": 0, "server_id": server_id, "tool_id": tool_id,
                "arguments": arguments})
        }

        /// The downstream requests this route's call sends: a search reads the catalog only (server-scale S6).
        fn sends(self) -> usize {
            usize::from(self != Route::Search)
        }

        /// The recipient's own count of this route's downstream requests.
        fn recipient(self, probe: &Recipient) -> usize {
            if self.discovery() {
                probe.lists.load(Ordering::SeqCst)
            } else {
                probe.calls.load(Ordering::SeqCst)
            }
        }
    }

    /// How much of the first result the core adapter had taken when the Host stopped the run.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Hold {
        /// One byte.
        First,
        /// Every byte but the last.
        AllButLast,
    }

    /// The Host's end of one real session through the guard's pipes.
    struct HostWire {
        to: DuplexStream,
        from: tokio::io::BufReader<DuplexStream>,
        next: u64,
        sent: u64,
        modern: bool,
    }

    impl HostWire {
        fn meta() -> Value {
            json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {
                    "name": crate::start::expected_client_name(Host::Codex), "version": "1.0.0"}})
        }

        async fn send(&mut self, v: Value) {
            let mut line = serde_json::to_vec(&v).unwrap();
            line.push(b'\n');
            self.sent += line.len() as u64;
            timeout(Duration::from_secs(15), self.to.write_all(&line))
                .await
                .expect("a Host write in time")
                .expect("an open Gateway input");
        }

        /// The next Gateway line within `wait`, or None (nothing came, or the stream ended).
        async fn recv_within(&mut self, wait: Duration) -> Option<Value> {
            use tokio::io::AsyncBufReadExt;
            let mut line = String::new();
            match timeout(wait, self.from.read_line(&mut line)).await {
                Ok(Ok(n)) if n > 0 => Some(serde_json::from_str(&line).expect("one JSON line")),
                _ => None,
            }
        }

        /// The 2025-11-25 handshake; nothing for 2026-07-28.
        async fn ready(&mut self) {
            if self.modern {
                return;
            }
            let id = self.next;
            self.next += 1;
            self.send(
                json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": crate::start::expected_client_name(Host::Codex),
                    "version": "1.0.0"}}}),
            )
            .await;
            let answer = self.recv_within(Duration::from_secs(15)).await;
            assert!(
                answer.is_some_and(|r| r.get("result").is_some()),
                "the handshake is accepted"
            );
            self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
        }

        /// A tools/call without waiting for its answer; its id.
        async fn start_call(&mut self, name: &str, arguments: Value) -> u64 {
            let id = self.next;
            self.next += 1;
            let mut params = json!({"name": name, "arguments": arguments});
            if self.modern {
                params["_meta"] = Self::meta();
            }
            self.send(
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
            )
            .await;
            id
        }

        async fn start_ping(&mut self) -> u64 {
            let id = self.next;
            self.next += 1;
            let mut request = json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
            if self.modern {
                request["params"] = json!({"_meta": Self::meta()});
            }
            self.send(request).await;
            id
        }

        /// The end of the Host's input.
        async fn end_input(&mut self) {
            self.to.shutdown().await.expect("the Host input closes");
        }
    }

    /// The G registration of one policy format that permits the run and the synthetic echo.
    fn relay_registration(_v2: bool) -> Registration {
        // Interim (p4-server-registry task 1): both policy formats are the one registration now.
        Registration::listed(&[("synth", &["echo"])])
    }

    /// The one call's ledger entry as the run loop inserted it, by route: its identity, the sends made since dispatch
    /// (list requests for a discovery, tool calls for a tool) and, for a tool only, the receipt's state and reply.
    fn route_entry(route: Route, seen: &[(u64, Value, bool)], label: &str) {
        assert_eq!(seen.len(), 1, "{label}: one entry for the one call");
        let (call_id, entry, had_reply) = &seen[0];
        let (server_id, tool_id) = route.ids();
        assert_eq!(*call_id, 0, "{label}");
        assert_eq!(
            entry["route"],
            if route.discovery() {
                "discovery"
            } else {
                "tool"
            },
            "{label}"
        );
        assert_eq!(entry["server_id"], server_id, "{label}");
        assert_eq!(entry["tool_id"], tool_id, "{label}");
        assert_eq!(
            entry["metadata_sends"],
            u64::from(route == Route::Definition),
            "{label}"
        );
        assert_eq!(
            entry["tool_sends"],
            u64::from(!route.discovery()),
            "{label}"
        );
        if route.discovery() {
            assert!(entry.get("downstream_state").is_none(), "{label}");
        } else {
            assert_eq!(entry["downstream_state"], RESPONSE_RECEIVED, "{label}");
            assert!(*had_reply, "{label}: the receipt holds the reply");
        }
    }

    /// One cell: a real session whose run has its first relay result held at the core adapter after a prefix, the
    /// Host's cancel or end of input accepted by the actual guard before anything is released, then the release. The
    /// ledger entry of the call is seen before the stop and is the same after it and in the loop's own final ledger;
    /// the remainder and any cancel are withheld, the relay input is closed, the recipient got nothing new, the core
    /// is terminated only at the original bound and the Host receives no response of the stopped run.
    async fn host_stop_ledger_cell(
        route: Route,
        v2: bool,
        modern: bool,
        down_modern: bool,
        hold: Hold,
        event: Accept,
    ) {
        let label = format!(
            "{route:?} v2={v2} modern={modern} peer_modern={down_modern} {hold:?} {event:?}"
        );
        super::SETTLED.with(|s| s.borrow_mut().clear());
        super::LEDGER_END.with(|l| *l.borrow_mut() = None);
        let (launch, probe) = recipient_revision(Box::new(|m| vec![reply_for(m, 4)]), down_modern);
        let registration = relay_registration(v2);
        let principal = Principal { mode: Mode::G };
        let ds = Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(Ok(()))),
            launch,
        ));
        let sink = crate::server::Sink::new(crate::record::Record::new(
            "session",
            Mode::G,
            crate::start::HintResult::Unverified,
            crate::record::JobResult::Ok,
        ));
        let log: Log = Arc::default();
        let stdout: Arc<Mutex<Option<DuplexStream>>> = Arc::default();
        let input = Adapter::default();
        input.open();
        let core = probe_launch_over(Waits::Never, log.clone(), stdout.clone(), input.clone());
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(
            guard_in,
            guard_out,
            crate::server::guard_answer(principal, sink.clone()),
            v2,
        );
        let handle = guard.handle.clone();
        let gateway =
            crate::server::Gateway::with_core(registration, principal, ds.clone(), sink, core);
        let host = HostWire {
            to: host_in,
            from: tokio::io::BufReader::new(host_out),
            next: 1,
            sent: 0,
            modern,
        };
        // The production order of a session: serve, then the shutdown stop of an active run.
        let (serving, ended_by) = (gateway.clone(), handle.clone());
        let session = async move {
            let end = serving.clone().serve(guard).await;
            let _ = serving
                .end_run_by(ended_by.ended_at().unwrap_or_else(Instant::now))
                .await;
            end
        };
        let script = async {
            let mut host = host;
            host.ready().await;
            ds.swept().await;
            probe.after_collection();
            let run_id = host.start_call("run_code", json!({"code": "1+1"})).await;
            // The run's own start control and its T0: the original bound is measured from them.
            let registered = gateway.clone();
            until("the run's start control has its T0", move || {
                registered
                    .active_ctl()
                    .is_some_and(|c| c.t0.get().is_some())
            })
            .await;
            let ctl = gateway.active_ctl().expect("the run's start control");
            let t0 = *ctl.t0.get().expect("the run's T0");
            let watching = log.clone();
            until("the observer is watching the child", move || {
                count(&watching, "wait") >= 1
            })
            .await;
            put(&stdout, hello()).await;
            let flushed = input.clone();
            until("the run frame was flushed", move || flushed.flushed() >= 1).await;
            let run_len = input.len();
            input.hold();
            match hold {
                Hold::First => input.script(&[1]),
                Hold::AllButLast => input.leave_last(1),
            }
            put(&stdout, json!({"type": "started"})).await;
            put(&stdout, route.frame()).await;
            let taken = input.clone();
            until("a positive prefix of the result", move || {
                taken.len() > run_len
            })
            .await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let offset = input.len();
            let partial = offset - run_len;
            assert!(
                partial > usize::from(hold == Hold::AllButLast),
                "{label}: the held prefix is positive and, for all but the last byte, more than one"
            );
            assert!(
                hold == Hold::AllButLast || partial == 1,
                "{label}: the first hold is one byte"
            );
            assert_eq!(
                route.recipient(&probe),
                route.sends(),
                "{label}: the recipient's one request, none for a search"
            );
            // The recipient's own view of the negotiation: the generation the Gateway actually chose.
            let negotiated = (
                probe.discovers.load(Ordering::SeqCst),
                probe.initializes.load(Ordering::SeqCst),
            );
            assert_eq!(
                negotiated,
                match (route.sends(), down_modern) {
                    (0, _) => (0, 0),
                    (_, true) => (1, 0),
                    _ => (1, 1),
                },
                "{label}: the negotiated peer generation"
            );
            let before = ledger_seen();
            route_entry(route, &before, &label);
            assert!(
                super::LEDGER_END.with(|l| l.borrow().is_none()),
                "{label}: the loop is still running"
            );
            // The Host's event, accepted before anything is released. Not input buffering: the guard's own
            // acceptance (the run scope no longer sees a live Host) and the run's stop acceptance (the one stop the
            // handler or the shutdown order recorded). A cancel's sentinel lines are answered only once the
            // stopped request has ended.
            let owner = ctl.owner.get().expect("the run's scope").clone();
            let mut sentinels = None;
            match event {
                Accept::Cancel => {
                    host.send(
                        json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                        "params": {"requestId": run_id}}),
                    )
                    .await;
                    let a = host.start_ping().await;
                    let b = host.start_ping().await;
                    sentinels = Some((a, b));
                }
                Accept::End => host.end_input().await,
            }
            let (live, stopped) = (owner.clone(), ctl.clone());
            until(
                "the guard and the run accepted the Host's stop",
                move || !live.host_live() && stopped.stopped.get().is_some(),
            )
            .await;
            if matches!(event, Accept::End) {
                assert!(
                    handle.ended().is_some(),
                    "{label}: the guard accepted the end"
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            input.open();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let bytes = input.bytes();
            let (frames, used) = complete_frames(&bytes);
            assert!(
                frames.len() == 1 && frames[0]["type"] == "run",
                "{label}: only the run frame is whole"
            );
            assert_eq!(
                (bytes.len(), bytes.len() - used),
                (offset, partial),
                "{label}: the remainder and any cancel were withheld after the stop"
            );
            assert!(input.dropped(), "{label}: the relay input was closed");
            assert!(
                ledger_seen() == before,
                "{label}: the call's entry and receipt are unchanged by the stop"
            );
            assert_eq!(
                route.recipient(&probe),
                route.sends(),
                "{label}: nothing was sent after the stop"
            );
            assert_eq!(
                probe.cancels.load(Ordering::SeqCst),
                0,
                "{label}: no cancellation reached the recipient after its reply"
            );
            // The original backstop alone ends the core.
            tokio::time::sleep_until(t0 + BACKSTOP - Duration::from_millis(1)).await;
            assert_eq!(count(&log, "kill"), 0, "{label}: no early kill");
            tokio::time::sleep_until(t0 + BACKSTOP + Duration::from_millis(50)).await;
            assert_eq!(count(&log, "kill"), 1, "{label}: one kill at the bound");
            // The run's own ledger when its loop ended: the same one entry.
            let ended = super::LEDGER_END
                .with(|l| l.borrow().clone())
                .expect("the run loop ended");
            assert!(
                ended.len() == 1 && ended.get(&0) == Some(&before[0].1),
                "{label}: the loop's final ledger is the same entry"
            );
            assert!(ledger_seen() == before, "{label}: still the one entry");
            // The Host never receives a response of the stopped run.
            if let Some((a, b)) = sentinels {
                let mut got = Vec::new();
                for _ in 0..2 {
                    let answer = host.recv_within(Duration::from_secs(5)).await;
                    got.push(answer.expect("a sentinel answer")["id"].as_u64().unwrap());
                }
                got.sort_unstable();
                assert_eq!(
                    got,
                    [a, b],
                    "{label}: the Host's first answers are the sentinels'"
                );
            }
            assert!(
                host.recv_within(Duration::from_secs(2)).await.is_none(),
                "{label}: the stopped run produced a response"
            );
            if matches!(event, Accept::Cancel) {
                host.end_input().await;
            }
        };
        let (end, ()) = tokio::join!(session, script);
        assert!(
            end == SessionEnd::Eof,
            "{label}: the session ended at the Host's end"
        );
        ds.shutdown().await;
        probe.settled().await;
    }

    /// F7-RR2-F1, the private pair of controls_rr2_f7_relay_host_stop_by_phase: per route (tool, search, definition),
    /// policy format, Host revision, recipient generation, hold of the first result (a prefix, all but the last byte)
    /// and Host event (cancel, end of input), 96 cells: the 96 partial Host-stop rows of the public selector. The
    /// recipient's negotiated generation is read from the recipient's own message counts, not from the choice.
    #[tokio::test(start_paused = true)]
    async fn controls_rr2_f7_relay_host_stop_ledger_by_phase() {
        for route in Route::ALL {
            for v2 in [false, true] {
                for modern in [false, true] {
                    for down_modern in [false, true] {
                        for hold in [Hold::First, Hold::AllButLast] {
                            for event in [Accept::Cancel, Accept::End] {
                                host_stop_ledger_cell(route, v2, modern, down_modern, hold, event)
                                    .await;
                            }
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------------------ B4: the physical pipe controls (N10-10/11)
    //
    // The production wrapper (spawn::wrap_real, the one a started child's pipes go through) over anonymous
    // pipes: the Gateway's ends are Tokio's real ChildStdin and ChildStdout; the test's ends are std pipe ends owned
    // by threads of their own that read or write with blocking calls. No child exists. Nothing here uses the paused
    // clock: real pipe I/O completes on real threads, which a virtual clock would race. Every wait is a bounded poll of
    // an independent observation, never a sleep standing in for one (the two short windows used for NEGATIVE
    // assertions are named where they occur and prove only what they say).
    //
    // Ownership of every fixture actor (checked by the guards below, on success and on unwind):
    // - each thread keeps its handle in an [Owned], which is joined only after the thread's own completion flag was
    //   observed (a join on an unfinished thread could block the test for good) and is otherwise detached with a fixed
    //   diagnostic, never silently;
    // - the opposing endpoint of every blocked wait is released first: the reader gate and the feeder queue are closed
    //   by the guards, so a Gateway write that is blocked on a full pipe fails, and a Gateway read that is blocked on
    //   an empty pipe ends;
    // - the run task is aborted on unwind. A BLOCKING std read on a pipe whose writer is a live Tokio adapter cannot be
    //   interrupted from outside; on an unwinding exit it is released only when the runtime drops that adapter, which
    //   the bounded wait of the guard reports as "not observed finished" if it has not happened by then;
    // - the scripted recipient of a cell has its result owner registered from the cell's first line, before the launch
    //   that creates its task. The downstream is released on every exit of the cell so the recipient ends by itself,
    //   and its return, panic or cancellation is read once by that owner (see [own_result]).

    use crate::downstream::{Launch, Pipes};
    use std::io::{Read, Write};
    use std::os::windows::io::OwnedHandle;
    use std::rc::Rc;
    use tokio::process::ChildStdin;

    /// The longest any one real-time observation may take.
    const PIPE_WAIT: Duration = Duration::from_secs(10);
    /// How long the supervisor lets the actors of one cell settle, runtime running, before it reports them unobserved.
    const SETTLE_WAIT: Duration = Duration::from_secs(5);
    const TAKING_CAP: usize = 4 * 1024 * 1024;

    async fn pipe_wait(what: &str, cond: impl Fn() -> bool) {
        let end = std::time::Instant::now() + PIPE_WAIT;
        while !cond() {
            assert!(std::time::Instant::now() < end, "not observed: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// A mutex taken only to measure or to release a fixture's own resources: a lock that a failed assertion poisoned is
    /// recovered and used as it is. That never turns a lost observation into a success: the body's own failure is what
    /// the supervisor propagates first, and a cleanup that could not run is counted in the [Ledger].
    fn relock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A fixture thread: its completion flag (set by its own last act, an unwind included) and its handle.
    struct Owned {
        done: Arc<AtomicBool>,
        handle: Mutex<Option<std::thread::JoinHandle<()>>>,
        /// Set when the thread was not cleanly reclaimed: its join reported a panic, or it was detached unobserved.
        lost: AtomicBool,
        /// Set when its join reported a panic (a detached thread is lost but did not report one).
        panicked: AtomicBool,
    }

    impl Owned {
        fn spawn(body: impl FnOnce() + Send + 'static) -> Self {
            Self::try_spawn(body).expect("spawn a fixture thread")
        }

        /// As [Self::spawn], handing a refused thread creation back instead of panicking.
        fn try_spawn(body: impl FnOnce() + Send + 'static) -> io::Result<Self> {
            struct Finish(Arc<AtomicBool>);
            impl Drop for Finish {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            let done = Arc::new(AtomicBool::new(false));
            let finish = Finish(done.clone());
            let handle = std::thread::Builder::new().spawn(move || {
                let _finish = finish;
                body();
            })?;
            Ok(Self {
                done,
                handle: Mutex::new(Some(handle)),
                lost: AtomicBool::new(false),
                panicked: AtomicBool::new(false),
            })
        }
    }

    /// What every fixture actor with a thread offers: its completion observed, and its handle reclaimed only after.
    trait Threaded {
        fn owned(&self) -> &OnceLock<Owned>;

        /// A thread that was never started has nothing to observe.
        fn finished(&self) -> bool {
            self.owned()
                .get()
                .is_none_or(|o| o.done.load(Ordering::SeqCst))
        }

        /// Its join reported a panic.
        fn panicked(&self) -> bool {
            self.owned()
                .get()
                .is_some_and(|o| o.panicked.load(Ordering::SeqCst))
        }

        /// Waits (bounded) for the completion flag, then joins and reads the join's outcome: a thread that panicked
        /// is not a clean completion. After the bound the handle is dropped, detaching the thread (a join on an
        /// unfinished thread could block for good), and the thread stays marked as lost. A false result means "not
        /// observed finished cleanly"; once lost, always lost.
        fn reclaim(&self, bound: Duration) -> bool {
            let end = std::time::Instant::now() + bound;
            while !self.finished() {
                if std::time::Instant::now() >= end {
                    if let Some(o) = self.owned().get() {
                        drop(relock(&o.handle).take());
                        o.lost.store(true, Ordering::SeqCst);
                    }
                    return false;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let Some(o) = self.owned().get() else {
                return true;
            };
            let handle = relock(&o.handle).take();
            if let Some(handle) = handle
                && handle.join().is_err()
            {
                o.panicked.store(true, Ordering::SeqCst);
                o.lost.store(true, Ordering::SeqCst);
            }
            !o.lost.load(Ordering::SeqCst)
        }
    }

    // The supervisor. Every actor of a cell registers at creation, on the test's thread: how to release its opposing
    // endpoint or gate, its thread, its task. A cell body runs as a task of its own, so a panic in it is a join result
    // here and not an unwind through destructors that would have to wait while the runtime they need stands still.
    // The supervisor then releases every endpoint and gate (each release is its own failure boundary, taken out of the
    // registry before it runs), lets the runtime run (cancellations are polled, an aborted run drops its adapters),
    // observes each thread and task finish within one absolute bound, READS every join result (a task's through the
    // handle the supervisor itself owns from the task's creation, a thread's through its join), classifies it (returned,
    // aborted on purpose, panicked, cancelled by nobody) and only then propagates the first failure: the body's own.
    #[derive(Default)]
    struct Actors {
        releases: Vec<Rc<dyn Fn()>>,
        threads: Vec<Arc<dyn Threaded>>,
        tasks: Vec<Rc<TaskSlot>>,
        /// The lifecycle owners of a cell's pools: each is also a thread above; its result record is read after it.
        lifecycles: Vec<Arc<Lifecycle>>,
    }

    thread_local! {
        static ACTORS: std::cell::RefCell<Actors> = const {
            std::cell::RefCell::new(Actors {
                releases: Vec::new(),
                threads: Vec::new(),
                tasks: Vec::new(),
                lifecycles: Vec::new(),
            })
        };
    }

    fn register_release(release: impl Fn() + 'static) {
        ACTORS.with(|a| a.borrow_mut().releases.push(Rc::new(release)));
    }

    fn register_thread(thread: Arc<dyn Threaded>) {
        ACTORS.with(|a| a.borrow_mut().threads.push(thread));
    }

    /// Registers a lifecycle owner: its idempotent release (abort the gate, set `abandon`), its thread, and the reader
    /// of its result record.
    fn register_lifecycle(life: Arc<Lifecycle>) {
        let released = life.clone();
        register_release(move || released.abandon());
        register_thread(life.clone());
        ACTORS.with(|a| a.borrow_mut().lifecycles.push(life));
    }

    /// How a registered task ended, as its own join result said.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum TaskEnd {
        /// It returned.
        Returned,
        /// It was cancelled after the supervisor, or its owner, aborted it on purpose.
        Aborted,
        /// It panicked.
        Panicked,
        /// It was cancelled although nothing of the fixture aborted it (a runtime going away): lost evidence.
        Cancelled,
        /// A late-bound slot with nothing left to read: its task was never launched, or its own owner already read the
        /// result. Never a statement about a task that did exist and was not read.
        Absent,
    }

    /// One spawned task, owned by the supervisor from its creation to the reading of its result. Only [Self::settle]
    /// polls the handle, and only once the task has finished, so nothing is polled twice and nothing is detached.
    struct TaskSlot {
        handle: std::cell::RefCell<Option<tokio::task::JoinHandle<()>>>,
        end: std::cell::Cell<Option<TaskEnd>>,
        aborted: std::cell::Cell<bool>,
        /// False for a task that is waited for and never aborted: it is what releases a blocked actor.
        abortable: bool,
        /// For a task its launcher creates later: where the launcher stores the handle. The slot adopts it from there
        /// and is then its only reader.
        late: Option<Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>>,
    }

    impl TaskSlot {
        fn track(handle: tokio::task::JoinHandle<()>, abortable: bool) -> Rc<Self> {
            let slot = Rc::new(Self {
                handle: std::cell::RefCell::new(Some(handle)),
                end: std::cell::Cell::new(None),
                aborted: std::cell::Cell::new(false),
                abortable,
                late: None,
            });
            ACTORS.with(|a| a.borrow_mut().tasks.push(slot.clone()));
            slot
        }

        /// Registers, before the task exists, the owner of a task that a launcher will store in `source` later. From
        /// this call the cell's supervisor reads the result, so a cell that fails before, during or after that launch
        /// still has one reader of it. A launch that never happens leaves [TaskEnd::Absent], which is clean.
        fn late(
            source: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
            abortable: bool,
        ) -> Rc<Self> {
            let slot = Rc::new(Self {
                handle: std::cell::RefCell::new(None),
                end: std::cell::Cell::new(None),
                aborted: std::cell::Cell::new(false),
                abortable,
                late: Some(source),
            });
            ACTORS.with(|a| a.borrow_mut().tasks.push(slot.clone()));
            slot
        }

        /// A late-bound slot takes the stored handle once it exists; nothing else polls it from then on.
        fn adopt(&self) {
            if let Some(source) = &self.late {
                let mut slot = self.handle.borrow_mut();
                if slot.is_none() && self.end.get().is_none() {
                    *slot = relock(source).take();
                }
            }
        }

        /// Aborts an unfinished task that may be aborted; repeated calls change nothing, and a finished task keeps its
        /// own result.
        fn abort(&self) {
            if self.abortable {
                self.cancel();
            }
        }

        /// Aborts an unfinished task whatever its role, and remembers that the abort was ours.
        fn cancel(&self) {
            self.adopt();
            if let Some(handle) = self.handle.borrow().as_ref()
                && !handle.is_finished()
            {
                self.aborted.set(true);
                handle.abort();
            }
        }

        /// The join result of a finished task, read once without waiting; None while it still runs.
        fn settle(&self) -> Option<TaskEnd> {
            if let Some(end) = self.end.get() {
                return Some(end);
            }
            self.adopt();
            let mut slot = self.handle.borrow_mut();
            let Some(handle) = slot.as_mut() else {
                return self.late.as_ref().map(|_| TaskEnd::Absent);
            };
            if !handle.is_finished() {
                return None;
            }
            let mut cx = Context::from_waker(Waker::noop());
            let end = match std::future::Future::poll(Pin::new(handle), &mut cx) {
                Poll::Ready(Ok(())) => TaskEnd::Returned,
                Poll::Ready(Err(e)) if e.is_panic() => TaskEnd::Panicked,
                Poll::Ready(Err(_)) if self.aborted.get() => TaskEnd::Aborted,
                Poll::Ready(Err(_)) => TaskEnd::Cancelled,
                Poll::Pending => return None,
            };
            *slot = None;
            self.end.set(Some(end));
            Some(end)
        }
    }

    /// The body's view of a task the supervisor owns: it may wait for the task's own end (through the one reader of the
    /// handle) and abort it on purpose. Dropped, it aborts the task, an unwind included; the supervisor still reads the
    /// result.
    struct Tracked(Rc<TaskSlot>);

    impl Tracked {
        fn new(handle: tokio::task::JoinHandle<()>) -> Self {
            Self(TaskSlot::track(handle, true))
        }

        /// The task's own end within the bound; None if it did not end in time.
        async fn wait(&self, bound: Duration) -> Option<TaskEnd> {
            let end = std::time::Instant::now() + bound;
            loop {
                if let Some(ended) = self.0.settle() {
                    return Some(ended);
                }
                if std::time::Instant::now() >= end {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        /// The task is stopped on purpose; what it then ended as.
        async fn abort_and_wait(&self, bound: Duration) -> Option<TaskEnd> {
            self.0.cancel();
            self.wait(bound).await
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    /// A tally whose held flush observation is released by the supervisor on every exit.
    fn new_tally() -> Arc<Mutex<Tally>> {
        let tally: Arc<Mutex<Tally>> = Arc::default();
        let released = tally.clone();
        register_release(move || release_flush(&released));
        tally
    }

    /// What the supervisor read. Every field is a count of something that was NOT a clean, observed end: a lost
    /// observation is reported, never converted into a success.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Ledger {
        /// Release callbacks that panicked (each was isolated, and every other release still ran).
        releases_failed: usize,
        /// Threads whose join reported a panic.
        threads_panicked: usize,
        /// Threads that did not finish within the bound and were detached.
        threads_unobserved: usize,
        tasks_panicked: usize,
        /// Tasks cancelled although nothing aborted them, or aborted although they must not be.
        tasks_unexpected: usize,
        /// Tasks that had not finished at the end of the bound (they are aborted then, never silently detached).
        tasks_unfinished: usize,
        /// Tasks the fixture aborted on purpose, which is expected and not a failure.
        tasks_aborted: usize,
        /// Adverse facts of the pools' lifecycle records (a startup failure, a worker whose exit was not confirmed,
        /// unequal starts and stops, a latched handle failure, unbalanced handles, an expired control job, an unobserved
        /// peer or prefill, a missing record). A normal thread return with an adverse record is therefore not clean.
        pool_unclean: usize,
    }

    impl Ledger {
        fn clean(&self) -> bool {
            self.releases_failed
                + self.threads_panicked
                + self.threads_unobserved
                + self.tasks_panicked
                + self.tasks_unexpected
                + self.tasks_unfinished
                + self.pool_unclean
                == 0
        }
    }

    /// What one supervised pipe cell ended in: the body's panic payload, if any, what the supervisor read of every
    /// actor, and whether all of them were observed finished cleanly.
    struct PipeCompletion {
        panic: Option<Box<dyn std::any::Any + Send>>,
        ledger: Ledger,
        settled: bool,
    }

    async fn observe_pipe_cell(body: impl Future<Output = ()> + 'static) -> PipeCompletion {
        observe_pipe_cell_within(body, SETTLE_WAIT).await
    }

    /// As [observe_pipe_cell] with the one absolute bound of the settlement given (a deterministic control of the
    /// bound itself needs a short one).
    async fn observe_pipe_cell_within(
        body: impl Future<Output = ()> + 'static,
        settle: Duration,
    ) -> PipeCompletion {
        ACTORS.with(|a| *a.borrow_mut() = Actors::default());
        let local = tokio::task::LocalSet::new();
        let joined = local
            .run_until(async { tokio::task::spawn_local(body).await })
            .await;
        let panic = match joined {
            Ok(()) => None,
            Err(e) if e.is_panic() => Some(e.into_panic()),
            Err(e) => panic!("the cell body ended abnormally: {e}"),
        };
        let end = std::time::Instant::now() + settle;
        let mut failed = std::collections::BTreeSet::new();
        loop {
            // Whatever was registered so far, also while the cleanup itself runs: the registry is read afresh and its
            // borrow ends before any release is called, so a release may register or drop an actor.
            let (releases, threads, tasks) = ACTORS.with(|a| {
                let a = a.borrow();
                (a.releases.clone(), a.threads.clone(), a.tasks.clone())
            });
            // Releasing is idempotent and repeated: an endpoint may only become releasable after another actor ended.
            // A release that panicked is isolated, counted once and not called again; every other one still runs.
            for (n, release) in releases.iter().enumerate() {
                if failed.contains(&n) {
                    continue;
                }
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (**release)())).is_err()
                {
                    failed.insert(n);
                }
            }
            for task in &tasks {
                task.abort();
            }
            let done =
                threads.iter().all(|t| t.finished()) && tasks.iter().all(|t| t.settle().is_some());
            if done || std::time::Instant::now() >= end {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let (threads, tasks) = ACTORS.with(|a| {
            let a = a.borrow();
            (a.threads.clone(), a.tasks.clone())
        });
        let mut ledger = Ledger {
            releases_failed: failed.len(),
            ..Ledger::default()
        };
        // No short circuit: each thread's own join outcome and each task's own join result is read.
        for thread in &threads {
            if !thread.reclaim(Duration::ZERO) {
                if thread.panicked() {
                    ledger.threads_panicked += 1;
                } else {
                    ledger.threads_unobserved += 1;
                }
            }
        }
        for task in &tasks {
            match task.settle() {
                None => {
                    ledger.tasks_unfinished += 1;
                    task.cancel();
                }
                Some(TaskEnd::Returned | TaskEnd::Absent) => {}
                Some(TaskEnd::Aborted) if task.abortable => ledger.tasks_aborted += 1,
                Some(TaskEnd::Panicked) => ledger.tasks_panicked += 1,
                Some(TaskEnd::Aborted | TaskEnd::Cancelled) => ledger.tasks_unexpected += 1,
            }
        }
        // Read once, after the thread's own reclaim above: a normal return does not hide an adverse record.
        for life in ACTORS.with(|a| a.borrow().lifecycles.clone()) {
            ledger.pool_unclean += life.unclean();
        }
        let settled = ledger.clean();
        PipeCompletion {
            panic,
            ledger,
            settled,
        }
    }

    /// Runs one cell under the supervisor and propagates the first failure after every actor was settled.
    async fn run_pipe_cell(body: impl Future<Output = ()> + 'static) {
        let outcome = observe_pipe_cell(body).await;
        if !outcome.settled {
            eprintln!(
                "fixture actors not observed finished cleanly: {:?} (aborted on purpose: {})",
                outcome.ledger, outcome.ledger.tasks_aborted
            );
        }
        if let Some(payload) = outcome.panic {
            std::panic::resume_unwind(payload);
        }
        assert!(outcome.settled, "a fixture actor was not observed finished");
    }

    /// Shuts a synth connection down on every exit, so a peer blocked in a read ends: a destructor cannot await, so
    /// the shutdown runs as a task the supervisor owns, waits for and never aborts, and whose result it reads.
    struct CloseOnDrop(Arc<Downstream>);

    impl Drop for CloseOnDrop {
        fn drop(&mut self) {
            let ds = self.0.clone();
            TaskSlot::track(tokio::spawn(async move { ds.shutdown().await }), false);
        }
    }

    /// Puts the scripted recipient's result under the cell's supervisor from the cell's first line, before the first
    /// fallible warm-up and before the launch creates the task. The slot is the only reader of that task from its
    /// creation (nothing else polls it unless `Recipient::settled` itself consumed it on the normal path), it is waited
    /// for and never aborted (the downstream's release is what ends it), and a task that never ran is clean.
    fn own_result(recipient: &Recipient) {
        TaskSlot::late(recipient.task_source(), false);
    }

    /// Measurement of the real ChildStdin's calls; the adapter underneath is the production one. Everything is
    /// passed through. A flush observation can be HELD at a barrier: the real flush completes inside the adapter, and
    /// this wrapper keeps reporting pending until the test releases it (a controlled barrier at flush observation).
    #[derive(Clone, Default)]
    struct Tally {
        /// Every write poll, those that were pending and those that failed.
        write_attempts: u32,
        write_pending: u32,
        write_failed: u32,
        /// Bytes the adapter accepted: the positive offset of everything handed off.
        accepted: usize,
        /// Every flush poll, the really pending ones, the completed ones, the failed ones.
        flush_attempts: u32,
        pending: u32,
        flushed: u32,
        flush_failed: u32,
        hold_flush: bool,
        /// Bytes were handed off and the adapter's flush of them has not completed (a flush completed inside the adapter
        /// clears it, also while its observation is held).
        due: bool,
        /// Completed flushes whose observation was held.
        held: u32,
        waker: Option<Waker>,
        dropped: bool,
    }

    fn release_flush(tally: &Arc<Mutex<Tally>>) {
        let waker = {
            let mut t = relock(tally);
            t.hold_flush = false;
            t.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// The bytes the adapter accepted, read without a guard that outlives the call: an assertion over this value
    /// cannot poison the tally it was read from.
    fn accepted_of(tally: &Arc<Mutex<Tally>>) -> usize {
        relock(tally).accepted
    }

    struct Counting {
        inner: ChildStdin,
        tally: Arc<Mutex<Tally>>,
    }

    impl AsyncWrite for Counting {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let ready = Pin::new(&mut self.inner).poll_write(cx, buf);
            let mut t = relock(&self.tally);
            t.write_attempts += 1;
            match &ready {
                Poll::Ready(Ok(n)) => {
                    t.accepted += n;
                    if *n > 0 {
                        t.due = true;
                    }
                }
                Poll::Ready(Err(_)) => t.write_failed += 1,
                Poll::Pending => t.write_pending += 1,
            }
            ready
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let ready = Pin::new(&mut self.inner).poll_flush(cx);
            let mut t = relock(&self.tally);
            t.flush_attempts += 1;
            match ready {
                Poll::Ready(Ok(())) if t.hold_flush => {
                    t.held += 1;
                    t.due = false;
                    t.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
                Poll::Ready(Ok(())) => {
                    t.flushed += 1;
                    t.due = false;
                    Poll::Ready(Ok(()))
                }
                Poll::Ready(Err(e)) => {
                    t.flush_failed += 1;
                    Poll::Ready(Err(e))
                }
                Poll::Pending => {
                    t.pending += 1;
                    Poll::Pending
                }
            }
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    impl Drop for Counting {
        fn drop(&mut self) {
            relock(&self.tally).dropped = true;
        }
    }

    /// The independent reader of one pipe, on a thread of its own: the bytes it took in order, and how it ended. It
    /// reads only once released (the delayed read); a gated thread that is told to quit ends and drops its end, which
    /// is how a blocked Gateway write learns the reader closed. A clean end is a zero-length read; a read error and
    /// a capture that would pass the cap (nothing of that chunk is accepted) are separate, fatal outcomes.
    #[derive(Default)]
    struct Taking {
        bytes: Mutex<Vec<u8>>,
        go: AtomicBool,
        quit: AtomicBool,
        eof: AtomicBool,
        broke: AtomicBool,
        overflow: AtomicBool,
        thread: OnceLock<Owned>,
    }

    impl Threaded for Taking {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    impl Taking {
        fn start(mut reader: std::io::PipeReader, open: bool) -> Arc<Self> {
            let me = Arc::new(Self::default());
            me.go.store(open, Ordering::SeqCst);
            let state = me.clone();
            let owned = Owned::spawn(move || {
                let mut chunk = [0u8; 1024];
                loop {
                    while !state.go.load(Ordering::SeqCst) {
                        if state.quit.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    match reader.read(&mut chunk) {
                        Ok(0) => {
                            state.eof.store(true, Ordering::SeqCst);
                            return;
                        }
                        Ok(n) => {
                            let mut bytes = state.bytes.lock().unwrap();
                            if bytes.len() + n > TAKING_CAP {
                                state.overflow.store(true, Ordering::SeqCst);
                                return;
                            }
                            bytes.extend_from_slice(&chunk[..n]);
                        }
                        Err(_) => {
                            state.broke.store(true, Ordering::SeqCst);
                            return;
                        }
                    }
                    if state.quit.load(Ordering::SeqCst) {
                        return;
                    }
                }
            });
            let _ = me.thread.set(owned);
            let released = me.clone();
            register_release(move || {
                released.quit.store(true, Ordering::SeqCst);
                released.go.store(true, Ordering::SeqCst);
            });
            register_thread(me.clone());
            me
        }

        fn release(&self) {
            self.go.store(true, Ordering::SeqCst);
        }

        fn bytes(&self) -> Vec<u8> {
            self.bytes.lock().unwrap().clone()
        }

        /// The whole frames it took, the bytes they used and the bytes it took.
        fn frames(&self) -> (Vec<Value>, usize, usize) {
            let bytes = self.bytes();
            let (frames, used) = complete_frames(&bytes);
            (frames, used, bytes.len())
        }

        /// The whole newline-delimited JSON lines it took, the bytes they used and the bytes it took.
        fn lines(&self) -> (Vec<Value>, usize, usize) {
            let bytes = self.bytes();
            let (mut at, mut lines) = (0, Vec::new());
            while let Some(n) = bytes[at..].iter().position(|b| *b == b'\n') {
                lines.push(serde_json::from_slice(&bytes[at..at + n]).expect("a JSON line"));
                at += n + 1;
            }
            (lines, at, bytes.len())
        }

        /// Ended cleanly: a zero-length read, no read error, no overflow.
        fn clean(&self) -> bool {
            self.eof.load(Ordering::SeqCst)
                && !self.broke.load(Ordering::SeqCst)
                && !self.overflow.load(Ordering::SeqCst)
        }
    }

    /// Signals the reader to close on every exit; the supervisor observes its end (a destructor cannot wait while
    /// the runtime that may have to drop the opposing endpoint stands still).
    struct Release(Arc<Taking>);

    impl Drop for Release {
        fn drop(&mut self) {
            self.0.quit.store(true, Ordering::SeqCst);
        }
    }

    fn kinds(frames: &[Value]) -> Vec<String> {
        frames
            .iter()
            .map(|f| f["type"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// The test's writer into the core's stdout, owned by a thread of its own with a queue: a test never blocks in a
    /// pipe write, whatever the Gateway is doing. Closing the queue ends the thread and the pipe's writing end.
    struct Feeder {
        queue: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
        pushed: AtomicUsize,
        written: AtomicUsize,
        failed: AtomicBool,
        thread: OnceLock<Owned>,
    }

    impl Threaded for Feeder {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    impl Feeder {
        fn start(mut writer: std::io::PipeWriter) -> Arc<Self> {
            let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
            let me = Arc::new(Self {
                queue: Mutex::new(Some(tx)),
                pushed: AtomicUsize::new(0),
                written: AtomicUsize::new(0),
                failed: AtomicBool::new(false),
                thread: OnceLock::new(),
            });
            let state = me.clone();
            let owned = Owned::spawn(move || {
                for bytes in rx {
                    if writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        state.failed.store(true, Ordering::SeqCst);
                        return;
                    }
                    state.written.fetch_add(1, Ordering::SeqCst);
                }
            });
            let _ = me.thread.set(owned);
            let released = me.clone();
            register_release(move || released.close());
            register_thread(me.clone());
            me
        }

        /// Queues one frame; its ordinal.
        fn push(&self, frame: &Value) -> usize {
            let n = self.pushed.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(queue) = self.queue.lock().unwrap().as_ref() {
                let _ = queue.send(ToCore::wire(frame));
            }
            n
        }

        fn close(&self) {
            drop(relock(&self.queue).take());
        }
    }

    /// A core over real pipes: its stdin is read by [Taking], its stdout is written by [Feeder].
    struct PipedCore {
        taking: Arc<Taking>,
        feeder: Arc<Feeder>,
        tally: Arc<Mutex<Tally>>,
        launch: Option<CoreLaunch>,
        _release: Release,
    }

    impl PipedCore {
        fn new(log: Log, reading: bool) -> Self {
            let (to_core_r, to_core_w) = std::io::pipe().expect("an anonymous pipe");
            let (from_core_r, from_core_w) = std::io::pipe().expect("an anonymous pipe");
            let (stdin, stdout) = crate::spawn::wrap_real(
                OwnedHandle::from(to_core_w),
                OwnedHandle::from(from_core_r),
            )
            .expect("the production wrapper");
            let tally = new_tally();
            let ends = Mutex::new(Some((
                stdout,
                Counting {
                    inner: stdin,
                    tally: tally.clone(),
                },
            )));
            let launch = CoreLaunch::Pipes(Box::new(move || {
                let (output, input) = ends
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or_else(|| io::Error::other("one core"))?;
                Ok(supervised_core(
                    Probe {
                        waits: Waits::Natural,
                        killed: false,
                        log: log.clone(),
                    },
                    Box::new(output),
                    Box::new(input),
                ))
            }));
            let taking = Taking::start(to_core_r, reading);
            Self {
                feeder: Feeder::start(from_core_w),
                tally,
                launch: Some(launch),
                _release: Release(taking.clone()),
                taking,
            }
        }

        fn launch(&mut self) -> CoreLaunch {
            self.launch.take().expect("one launch")
        }

        fn tally(&self) -> Tally {
            self.tally.lock().unwrap().clone()
        }

        /// One frame written to the core's stdout, observed written by the feeder thread.
        async fn send(&self, frame: Value) {
            let n = self.feeder.push(&frame);
            let feeder = self.feeder.clone();
            pipe_wait("a core frame was written to its pipe", move || {
                feeder.written.load(Ordering::SeqCst) >= n || feeder.failed.load(Ordering::SeqCst)
            })
            .await;
            assert!(
                !self.feeder.failed.load(Ordering::SeqCst),
                "the core's stdout pipe closed under a frame"
            );
        }

        /// As [Self::send] for a core whose reader the Gateway may already have closed: queued, nothing asserted.
        fn send_lossy(&self, frame: Value) {
            self.feeder.push(&frame);
        }

        fn end_stdout(&self) {
            self.feeder.close();
        }

        /// The end of a cell on its regular path: both of the test's threads are observed finished, within the bound,
        /// and reclaimed. The reader is released first so a gated one drains to the end of the stream.
        async fn finish(&self) {
            self.feeder.close();
            self.taking.release();
            let (reader, feeder) = (self.taking.clone(), self.feeder.clone());
            pipe_wait("the independent reader thread finished", move || {
                reader.finished()
            })
            .await;
            pipe_wait("the feeder thread finished", move || feeder.finished()).await;
            assert!(
                self.taking.reclaim(Duration::ZERO) && self.feeder.reclaim(Duration::ZERO),
                "a fixture thread was reclaimed after its completion"
            );
        }
    }

    impl Drop for PipedCore {
        fn drop(&mut self) {
            self.feeder.close();
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Pressure {
        /// Small frames, the reader reading: every effect is buffered, flushed and read.
        Buffered,
        /// A frame larger than the pipe, the reader gated: the whole frame is handed off, the flush is really pending,
        /// and a stop owes its cancel only after that flush.
        StopAtFlush,
        /// As above, then the delayed read is released with no stop: the flush completes and nothing else is owed.
        DelayedRead,
        /// The reader reads at once, but the OBSERVATION of the flush is held at a barrier: the reply is received and
        /// read independently before the flush is observed; a stop, the owed cancel's order, an admission refusal
        /// while unsettled and the positive restoration after settlement are checked around the barrier.
        HeldFlush,
        /// As StopAtFlush, then the reader closes: the flush fails.
        ReaderClosed,
    }

    fn principal_g() -> Principal {
        Principal { mode: Mode::G }
    }

    /// Another run is refused while the earlier core writer has not positively settled, before any core start.
    async fn refused_run(ds: &Arc<Downstream>, label: &str, v2: bool) {
        let starts = Arc::new(AtomicUsize::new(0));
        let counted = starts.clone();
        let again = run(
            Env {
                registration: relay_registration(v2),
                principal: principal_g(),
                downstream: ds.clone(),
                core: Arc::new(CoreLaunch::Pipes(Box::new(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Err(io::ErrorKind::NotFound.into())
                }))),
            },
            "1".into(),
            false,
            json!(2),
            Arc::new(RunCtl::default()),
        )
        .await;
        assert_eq!(
            code_of(&again).as_deref(),
            Some("VerificationFailed"),
            "{label}: refused while the writer is unsettled"
        );
        assert_eq!(starts.load(Ordering::SeqCst), 0, "{label}: nothing started");
    }

    /// After a positive settlement the next run starts a core and its run frame is read in full: the refusal was
    /// not permanent.
    async fn restored_run(ds: &Arc<Downstream>, label: &str, v2: bool) {
        let log: Log = Arc::default();
        let mut core = PipedCore::new(log.clone(), true);
        let env = Env {
            registration: relay_registration(v2),
            principal: principal_g(),
            downstream: ds.clone(),
            core: Arc::new(core.launch()),
        };
        let task = Tracked::new(tokio::spawn(async move {
            let _ = run(
                env,
                "1".into(),
                false,
                json!(3),
                Arc::new(RunCtl::default()),
            )
            .await;
        }));
        let watching = log.clone();
        pipe_wait("the restored core is watched", move || {
            count(&watching, "wait") >= 1
        })
        .await;
        core.send(hello()).await;
        let flushed = core.tally.clone();
        pipe_wait("the restored run frame was flushed", move || {
            flushed.lock().unwrap().flushed >= 1
        })
        .await;
        core.send(json!({"type": "started"})).await;
        core.send(terminal()).await;
        log.lock().unwrap().push("exits");
        core.end_stdout();
        assert_eq!(
            task.wait(PIPE_WAIT).await,
            Some(TaskEnd::Returned),
            "{label}: the restored run returned inside the bound, no panic"
        );
        core.finish().await;
        assert!(core.taking.clean(), "{label}: a clean end of the stream");
        let (frames, used, total) = core.taking.frames();
        assert_eq!(kinds(&frames), ["run"], "{label}: the restored run frame");
        assert_eq!(used, total, "{label}: no partial frame");
        let settled = ds.core_writer().expect("the restored run's writer");
        assert_eq!(
            settled.get(),
            Fate::Settled,
            "{label}: the restored writer settled"
        );
    }

    /// Every relay cell, per recipient generation (the Host-side stream pressure is the cell; the recipient's
    /// generation changes what the production relay is waiting on, independently).
    async fn pipe_relay_cell(pressure: Pressure) {
        for v2 in [false, true] {
            for modern in [false, true] {
                pipe_relay_cell_with(pressure, modern, v2).await;
            }
        }
    }

    /// The core's call frame: the v1 list permits any arguments (kept as the earlier cells had them); the exact v2
    /// policy permits only the synthetic echo's one argument.
    fn relay_call(v2: bool, id: u64) -> Value {
        if v2 {
            json!({"type": "tool_call", "call_id": id, "server_id": "synth", "tool_id": "echo",
                "arguments": {"message": "synthetic"}})
        } else {
            call(id)
        }
    }

    async fn pipe_relay_cell_with(pressure: Pressure, modern: bool, v2: bool) {
        let label = format!("{pressure:?} modern={modern} v2={v2}");
        let big = !matches!(pressure, Pressure::Buffered);
        let reading = !matches!(
            pressure,
            Pressure::StopAtFlush | Pressure::DelayedRead | Pressure::ReaderClosed
        );
        let text = if big { 64 * 1024 } else { 4 };
        let mut closed = Closed::start(matches!(pressure, Pressure::ReaderClosed)).await;
        super::SETTLED.with(|s| s.borrow_mut().clear());
        // The exact policy format runs the same physical path: the G profile with the run and the synthetic echo. The
        // recipient's large result is scripted; the request itself stays the small permitted one.
        let (ds, probe) = if v2 {
            let (launch, probe) =
                recipient_revision(Box::new(move |m| vec![reply_for(m, text)]), modern);
            let ds = Downstream::new(
                relay_registration(true),
                principal_g(),
                Arc::new(FakeJob(Ok(()))),
                launch,
            );
            (ds, probe)
        } else {
            downstream_revision(Box::new(move |m| vec![reply_for(m, text)]), modern)
        };
        own_result(&probe);
        let ds = Arc::new(ds);
        // The downstream is released on every exit of the cell, so a recipient blocked on its pipe ends.
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        let log: Log = Arc::default();
        let mut core = PipedCore::new(log.clone(), reading);
        let env = Env {
            registration: relay_registration(v2),
            principal: principal_g(),
            downstream: ds.clone(),
            core: Arc::new(Closed::core(&closed, core.launch())),
        };
        let ctl = Arc::new(RunCtl::default());
        let run_ctl = ctl.clone();
        let task = Tracked::new(tokio::spawn(async move {
            let _ = run(env, "1".into(), false, json!(1), run_ctl).await;
        }));
        let watching = log.clone();
        pipe_wait("the observer is watching the child", move || {
            count(&watching, "wait") >= 1
        })
        .await;
        core.send(hello()).await;
        // The run frame went through the real stdin and its flush completed: the core may now start.
        let flushed = core.tally.clone();
        pipe_wait("the run frame was flushed by the real stdin", move || {
            flushed.lock().unwrap().flushed >= 1
        })
        .await;
        if matches!(pressure, Pressure::HeldFlush) {
            core.tally.lock().unwrap().hold_flush = true;
        }
        // Closed variant only: the run frame's flush was observed above, so the result frame is the first routed write.
        if let Some(closed) = closed.as_mut() {
            let (done, quit) = (core.taking.clone(), core.taking.clone());
            closed
                .hold(
                    &core.tally,
                    move || done.finished(),
                    move || quit.quit.store(true, Ordering::SeqCst),
                )
                .await;
        }
        core.send(json!({"type": "started"})).await;
        core.send(relay_call(v2, 0)).await;
        let calls = probe.calls.clone();
        pipe_wait("the recipient has the call", move || {
            calls.load(Ordering::SeqCst) == 1
        })
        .await;
        let fate = ds.core_writer().expect("the run's writer");
        match pressure {
            Pressure::Buffered => {
                let reader = core.taking.clone();
                pipe_wait("the result reached the independent reader", move || {
                    reader.frames().0.len() == 2
                })
                .await;
                let (frames, used, total) = core.taking.frames();
                assert_eq!(kinds(&frames), ["run", "tool_result"], "{label}");
                assert_eq!(used, total, "{label}: no partial frame");
                assert_eq!(frames[1]["call_id"], 0, "{label}");
                let flushed = core.tally.clone();
                pipe_wait("the result's flush completed", move || {
                    flushed.lock().unwrap().flushed >= 2
                })
                .await;
                let t = core.tally();
                assert_eq!(
                    t.accepted, total,
                    "{label}: the positive offset equals the bytes the reader took"
                );
                assert!(
                    t.write_attempts >= 2 && t.write_failed == 0 && t.flush_failed == 0,
                    "{label}: attempts reached the adapter and none failed"
                );
                assert!(
                    t.write_attempts > t.write_pending
                        && t.flush_attempts == t.flushed + t.pending + t.held + t.flush_failed,
                    "{label}: the wrapper's own counts are consistent"
                );
                route_entry(Route::Tool, &ledger_seen(), &label);
            }
            Pressure::HeldFlush => {
                let reader = core.taking.clone();
                pipe_wait("the reader independently received the result", move || {
                    reader.frames().0.len() == 2
                })
                .await;
                let parked = fate.clone();
                pipe_wait(
                    "the writer waits at the held flush observation",
                    move || parked.get() == Fate::Parked,
                )
                .await;
                let flush = core.tally.clone();
                pipe_wait("the result's flush observation is held", move || {
                    flush.lock().unwrap().held >= 1
                })
                .await;
                let (frames, used, total) = core.taking.frames();
                assert_eq!(kinds(&frames), ["run", "tool_result"], "{label}");
                assert_eq!(used, total, "{label}: no partial frame");
                let held = core.tally();
                assert!(
                    held.held >= 1 && held.flushed == 1,
                    "{label}: the result's flush observation is held, only the run frame's was observed"
                );
                assert_eq!(
                    held.accepted, total,
                    "{label}: everything handed off was read before the flush was observed"
                );
                // The reply was received and its ledger entry made before this flush was observed.
                route_entry(Route::Tool, &ledger_seen(), &label);
                ctl.stop(Stop::User);
                let stopped = ctl.clone();
                pipe_wait("the stop was accepted", move || {
                    stopped.stopped.get().is_some()
                })
                .await;
                // Admission while the writer is unsettled (pending refusal): nothing starts.
                refused_run(&ds, &label, v2).await;
                // A negative window: no cancel is handed off while the flush observation is held. The positive
                // order is the release below.
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert_eq!(
                    core.tally().accepted,
                    held.accepted,
                    "{label}: the owed cancel waits for the flush observation"
                );
                release_flush(&core.tally);
                let reader = core.taking.clone();
                pipe_wait("the cancel followed the flushed result", move || {
                    reader.frames().0.len() == 3
                })
                .await;
                let (frames, used, total) = core.taking.frames();
                assert_eq!(kinds(&frames), ["run", "tool_result", "cancel"], "{label}");
                assert_eq!(frames[2]["reason"], "user", "{label}");
                assert_eq!(used, total, "{label}: no partial frame");
                assert_eq!(
                    core.tally().accepted,
                    total,
                    "{label}: offset equals bytes read"
                );
            }
            Pressure::StopAtFlush | Pressure::DelayedRead | Pressure::ReaderClosed => {
                let parked = fate.clone();
                pipe_wait("the writer is parked in the real flush", move || {
                    parked.get() == Fate::Parked
                })
                .await;
                let held = core.tally();
                assert!(
                    held.pending >= 1 && held.flushed >= 1,
                    "{label}: a real pending flush after the run frame's completed one"
                );
                assert!(
                    held.write_attempts >= 2 && held.write_failed == 0,
                    "{label}: the write attempts reached the adapter"
                );
                assert!(
                    held.accepted > text,
                    "{label}: the whole result frame was handed off"
                );
                assert_eq!(
                    core.taking.bytes().len(),
                    0,
                    "{label}: the gated reader took nothing"
                );
                // The reply was received and its ledger entry made before this flush was observed.
                route_entry(Route::Tool, &ledger_seen(), &label);
                match pressure {
                    Pressure::StopAtFlush => {
                        ctl.stop(Stop::User);
                        let stopped = ctl.clone();
                        pipe_wait("the stop was accepted", move || {
                            stopped.stopped.get().is_some()
                        })
                        .await;
                        // A negative window: nothing more is handed off while the flush is pending. The positive
                        // release below is what shows the order.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        assert_eq!(
                            core.tally().accepted,
                            held.accepted,
                            "{label}: the owed cancel waits for the flush"
                        );
                        core.taking.release();
                        let reader = core.taking.clone();
                        pipe_wait("the cancel followed the flushed result", move || {
                            reader.frames().0.len() == 3
                        })
                        .await;
                        let (frames, used, total) = core.taking.frames();
                        assert_eq!(kinds(&frames), ["run", "tool_result", "cancel"], "{label}");
                        assert_eq!(frames[2]["reason"], "user", "{label}");
                        assert_eq!(used, total, "{label}: no partial frame");
                        assert_eq!(
                            core.tally().accepted,
                            total,
                            "{label}: the positive offset equals the bytes the reader took"
                        );
                    }
                    Pressure::DelayedRead => {
                        core.taking.release();
                        let reader = core.taking.clone();
                        pipe_wait("the delayed read took the result", move || {
                            reader.frames().0.len() == 2
                        })
                        .await;
                        let settled = fate.clone();
                        pipe_wait("the flush completed and the writer went idle", move || {
                            settled.get() != Fate::Parked
                        })
                        .await;
                        let (frames, used, total) = core.taking.frames();
                        assert_eq!(kinds(&frames), ["run", "tool_result"], "{label}");
                        assert_eq!(used, total, "{label}: no partial frame");
                        assert_eq!(
                            core.tally().accepted,
                            total,
                            "{label}: the positive offset equals the bytes the reader took"
                        );
                    }
                    _ => {
                        if let Some(closed) = &closed {
                            let took_nothing = core.taking.bytes().is_empty();
                            closed.queued(&label, &core.tally, took_nothing).await;
                        }
                        core.taking.quit.store(true, Ordering::SeqCst);
                        if let Some(closed) = &closed {
                            closed.taking_closed(&label, &core.taking).await;
                        }
                        let failed = fate.clone();
                        pipe_wait("the writer observed the closed reader", move || {
                            failed.get() == Fate::Failed
                        })
                        .await;
                        let after = core.tally();
                        assert!(
                            after.write_failed + after.flush_failed >= 1,
                            "{label}: the adapter reported the failure"
                        );
                        core.send_lossy(relay_call(v2, 1));
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        assert_eq!(
                            core.tally().accepted,
                            after.accepted,
                            "{label}: no later work was handed off"
                        );
                        assert_eq!(core.taking.bytes().len(), 0, "{label}");
                        // The channel is unusable: another run is refused before any core start. This is the
                        // refusal after a FAILED writer, apart from the one at a pending flush.
                        refused_run(&ds, &label, v2).await;
                    }
                }
            }
        }
        // The core ends the run; the Gateway's stdin end closing is the reader's observable end of stream.
        core.send_lossy(terminal());
        log.lock().unwrap().push("exits");
        core.end_stdout();
        match task.wait(PIPE_WAIT).await {
            Some(TaskEnd::Returned) => {}
            Some(end) => panic!("{label}: the run task ended as {end:?}, not as a return"),
            // A failed writer keeps its run until the original backstop (the virtual-time control of that bound is
            // elsewhere): this real-time control does not wait for it, and stops the run's task on purpose instead.
            // That abort is read as an abort; a panic or a return is told apart from it.
            None if matches!(pressure, Pressure::ReaderClosed) => {
                let end = task.abort_and_wait(PIPE_WAIT).await;
                assert!(
                    matches!(end, Some(TaskEnd::Aborted | TaskEnd::Returned)),
                    "{label}: the stopped run ended as {end:?}, not as an abort on purpose"
                );
            }
            None => panic!("{label}: the run did not end in the bound"),
        }
        if matches!(pressure, Pressure::ReaderClosed) {
            assert!(
                fate.get() == Fate::Failed,
                "{label}: a failed writer stays failed"
            );
            // The reader closed itself, so its end is not an end of stream; the feeder's queue closes.
            core.feeder.close();
            let reader = core.taking.clone();
            pipe_wait("the closed reader thread finished", move || {
                reader.finished()
            })
            .await;
        } else {
            core.finish().await;
            assert!(core.taking.clean(), "{label}: a clean end of the stream");
            let settled = fate.clone();
            pipe_wait("the writer settled positively", move || {
                settled.get() == Fate::Settled
            })
            .await;
            let closed = core.tally.clone();
            pipe_wait("the Gateway released its end", move || {
                closed.lock().unwrap().dropped
            })
            .await;
        }
        let entries = ledger_seen().len();
        assert_eq!(entries, 1, "{label}: still the one entry");
        if matches!(pressure, Pressure::HeldFlush) {
            // Positive restoration after positive settlement, apart from every refusal above.
            restored_run(&ds, &label, v2).await;
        }
        ds.shutdown().await;
        probe.settled().await;
        if let Some(closed) = &closed {
            closed.finish(&label).await;
        }
    }

    #[tokio::test]
    async fn controls_b4_pipes_relay_buffered_effects_and_eof() {
        run_pipe_cell(pipe_relay_cell(Pressure::Buffered)).await;
    }

    #[tokio::test]
    async fn controls_b4_pipes_relay_pending_flush_then_stop() {
        run_pipe_cell(pipe_relay_cell(Pressure::StopAtFlush)).await;
    }

    #[tokio::test]
    async fn controls_b4_pipes_relay_delayed_read_completes_the_flush() {
        run_pipe_cell(pipe_relay_cell(Pressure::DelayedRead)).await;
    }

    #[tokio::test]
    #[ignore = "held under B-4 (conformance 8.3.1)"]
    async fn controls_b4_pipes_relay_reader_closed_at_pending_flush() {
        run_pipe_cell(pipe_relay_cell(Pressure::ReaderClosed)).await;
    }

    #[tokio::test]
    async fn controls_b4_pipes_relay_held_flush_observation_stop_refusal_and_restoration() {
        run_pipe_cell(pipe_relay_cell(Pressure::HeldFlush)).await;
    }

    // ---- the production Host output over a real pipe

    /// The H profile's registration of one policy format over the synthetic echo: the v1 list, or the exact v2 selection
    /// that grants only the synthetic echo (its one permitted argument is the one the cells send).
    fn h_registration(_v2: bool) -> Registration {
        // Interim (p4-server-registry task 1): both policy formats are the one registration now.
        Registration::listed(&[("synth", &["echo"])])
    }

    /// The Gateway's Host output through the production wrapper over a real pipe (the actual host_writer of the real
    /// guard, the Gateway serve loop, the production answer): a 64 KiB answer larger than the Host reader takes, the
    /// reader gated. The adapter underneath is the one the Gateway really uses; the offsets below are THAT adapter's.
    /// Host input is in memory (a few bytes). The executable's own stdout is not observed here (its internal offsets
    /// are not exposed): the executable tests in tests/authorization.rs observe only what the Host thread received.
    /// One Host-output cell, per policy format, Host revision and recipient generation. A modern Host (2026-07-28)
    /// sends only the request, with its per-request envelope; a legacy Host (2025-11-25) first completes the handshake
    /// (initialize, its answer observed flushed, then the initialized notification) and sends the request without an
    /// envelope. The legacy Host's answer to initialize is a small line whose flush completes although the Host reader
    /// is gated, so the Host's input and the Gateway's output are accounted distinctly per revision (1 line in, 1 line
    /// out for the modern Host; 3 lines in, 2 lines out for the legacy one). The request is always the small permitted
    /// one: the large part is the recipient's scripted 64 KiB result, which the adapter hands off whole.
    async fn host_pipe_cell(close: bool, v2: bool, legacy: bool, modern_peer: bool) {
        let label = format!("close={close} v2={v2} legacy_host={legacy} peer_modern={modern_peer}");
        let mut device = Closed::start(close).await;
        let (launch, probe) =
            recipient_revision(Box::new(|m| vec![reply_for(m, 64 * 1024)]), modern_peer);
        own_result(&probe);
        let registration = h_registration(v2);
        let principal = Principal { mode: Mode::H };
        let ds = Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(Ok(()))),
            launch,
        ));
        // The downstream is released on every exit of the cell, so a recipient blocked on its pipe ends.
        let _close = CloseOnDrop(ds.clone());
        let sink = crate::server::Sink::new(crate::record::Record::new(
            "session",
            Mode::H,
            crate::start::HintResult::Unverified,
            crate::record::JobResult::Ok,
        ));
        let (to_host_r, to_host_w) = std::io::pipe().expect("an anonymous pipe");
        let (idle_r, idle_w) = std::io::pipe().expect("an anonymous pipe");
        let (stdin, idle_out) =
            crate::spawn::wrap_real(OwnedHandle::from(to_host_w), OwnedHandle::from(idle_r))
                .expect("the production wrapper");
        let tally = new_tally();
        let output = Counting {
            inner: stdin,
            tally: tally.clone(),
        };
        let taking = Taking::start(to_host_r, false);
        let _release = Release(taking.clone());
        // The unused read half of the wrapper and its far end stay open until the cell ends.
        let _idle = (idle_out, idle_w);
        let (mut host_in, guard_in) = duplex(1 << 20);
        let answer = crate::server::guard_answer(principal, sink.clone());
        let exact = v2;
        let guard = match &device {
            Some(device) => HostGuard::for_policy(guard_in, device.wrap(output), answer, exact),
            None => HostGuard::for_policy(guard_in, output, answer, exact),
        };
        let handle = guard.handle.clone();
        let gateway = crate::server::Gateway::with_core(
            registration,
            principal,
            ds.clone(),
            sink,
            CoreLaunch::unavailable(),
        );
        let (serving, ended_by) = (gateway.clone(), handle.clone());
        let session = async move {
            let end = serving.clone().serve(guard).await;
            let _ = serving
                .end_run_by(ended_by.ended_at().unwrap_or_else(Instant::now))
                .await;
            end
        };
        // The Host's input lines, the Gateway's output lines and the id of the Host's call.
        let (input_lines, output_lines, call_id) = if legacy {
            (3usize, 2usize, 2u64)
        } else {
            (1, 1, 1)
        };
        let script = async {
            let mut sent = 0usize;
            if legacy {
                let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": {"name": crate::start::expected_client_name(Host::Codex),
                        "version": "1.0.0"}}});
                host_in
                    .write_all(format!("{initialize}\n").as_bytes())
                    .await
                    .expect("an open Gateway input");
                sent += 1;
                // The Host continues only once the Gateway's answer was handed off and its flush completed (the
                // Host reader is gated: the small answer does not need it).
                let answered = tally.clone();
                pipe_wait("the initialize answer was flushed", move || {
                    relock(&answered).flushed >= 1
                })
                .await;
                let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
                host_in
                    .write_all(format!("{initialized}\n").as_bytes())
                    .await
                    .expect("an open Gateway input");
                sent += 1;
            }
            // Closed variant only: the legacy handshake answer's flush was observed above (a modern Host has no earlier
            // Host write, its baseline is zero), so the answer line is the first routed write.
            if let Some(device) = device.as_mut() {
                let (done, quit) = (taking.clone(), taking.clone());
                device
                    .hold(
                        &tally,
                        move || done.finished(),
                        move || quit.quit.store(true, Ordering::SeqCst),
                    )
                    .await;
            }
            ds.swept().await;
            probe.after_collection();
            let mut params = json!({
                "name": "synth__echo", "arguments": {"message": "synthetic"}});
            if !legacy {
                params["_meta"] = HostWire::meta();
            }
            let request =
                json!({"jsonrpc": "2.0", "id": call_id, "method": "tools/call", "params": params});
            host_in
                .write_all(format!("{request}\n").as_bytes())
                .await
                .expect("an open Gateway input");
            sent += 1;
            assert_eq!(sent, input_lines, "{label}: the Host's input lines");
            let calls = probe.calls.clone();
            pipe_wait("the recipient has the call", move || {
                calls.load(Ordering::SeqCst) == 1
            })
            .await;
            // The recipient's own view of the negotiation: the generation the Gateway actually chose.
            assert_eq!(
                (
                    probe.discovers.load(Ordering::SeqCst),
                    probe.initializes.load(Ordering::SeqCst)
                ),
                if modern_peer { (1, 0) } else { (1, 1) },
                "{label}: the negotiated peer generation"
            );
            let pending = tally.clone();
            pipe_wait("the Host output is pending in the real flush", move || {
                let t = relock(&pending);
                t.accepted >= 64 * 1024 && t.pending >= 1
            })
            .await;
            let held = relock(&tally).clone();
            assert!(
                held.write_attempts >= 1
                    && held.flushed == u32::from(legacy)
                    && held.write_failed == 0,
                "{label}: the whole answer was handed off; only the legacy handshake answer was flushed"
            );
            assert_eq!(
                taking.bytes().len(),
                0,
                "{label}: the gated Host read nothing"
            );
            if close {
                if let Some(device) = &device {
                    device
                        .queued(&label, &tally, taking.bytes().is_empty())
                        .await;
                }
                taking.quit.store(true, Ordering::SeqCst);
                if let Some(device) = &device {
                    device.taking_closed(&label, &taking).await;
                }
                let ended = handle.clone();
                pipe_wait("the session ended on the failed Host write", move || {
                    ended.ended().is_some()
                })
                .await;
                let t = relock(&tally).clone();
                assert!(
                    t.write_failed + t.flush_failed >= 1,
                    "{label}: the adapter reported the failure"
                );
            } else {
                taking.release();
                let reader = taking.clone();
                pipe_wait("the Host took the whole answer line", move || {
                    reader.lines().0.len() == output_lines
                })
                .await;
                let (lines, used, total) = taking.lines();
                if legacy {
                    assert!(
                        lines[0]["id"] == 1 && lines[0].get("result").is_some(),
                        "{label}: the legacy Host's first line is the initialize answer"
                    );
                }
                let answer = &lines[output_lines - 1];
                assert_eq!(answer["id"], call_id, "{label}: the answer to the call");
                assert!(
                    answer.get("result").is_some() && total > 64 * 1024,
                    "{label}: the whole 64 KiB answer"
                );
                assert_eq!(used, total, "{label}: no partial line");
                let done = tally.clone();
                pipe_wait("the flush completed", move || {
                    relock(&done).flushed > u32::from(legacy)
                })
                .await;
                assert_eq!(
                    accepted_of(&tally),
                    total,
                    "{label}: the offset equals the bytes the Host read"
                );
                // The Host's end of input ends the session.
                drop(host_in);
            }
        };
        let (end, ()) = tokio::join!(session, script);
        if close {
            assert_eq!(end, SessionEnd::WriteBlocked, "{label}");
        } else {
            assert_eq!(end, SessionEnd::Eof, "{label}");
            let reader = taking.clone();
            pipe_wait("the Host saw the end of the output", move || {
                reader.eof.load(Ordering::SeqCst)
            })
            .await;
            assert!(taking.clean(), "{label}: a clean end of the stream");
        }
        let closed = tally.clone();
        pipe_wait("the Gateway released the Host output", move || {
            relock(&closed).dropped
        })
        .await;
        let reader = taking.clone();
        pipe_wait("the Host reader thread finished", move || reader.finished()).await;
        ds.shutdown().await;
        probe.settled().await;
        if let Some(device) = &device {
            device.finish(&label).await;
        }
    }

    /// Every policy format, Host revision and recipient generation of one Host-output cell.
    async fn host_pipe_cells(close: bool) {
        for v2 in [false, true] {
            for legacy in [false, true] {
                for modern_peer in [false, true] {
                    host_pipe_cell(close, v2, legacy, modern_peer).await;
                }
            }
        }
    }

    #[tokio::test]
    async fn controls_b4_pipes_host_output_pending_flush_then_delayed_read() {
        run_pipe_cell(host_pipe_cells(false)).await;
    }

    #[tokio::test]
    #[ignore = "held under B-4 (conformance 8.3.1)"]
    async fn controls_b4_pipes_host_output_reader_closed_at_pending_flush() {
        run_pipe_cell(host_pipe_cells(true)).await;
    }

    // ---- the synth connection over real pipes

    /// How a peer's read loop ended, as the thread itself saw it. A panic is never here: it is the join outcome, which
    /// the supervisor reads.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum End {
        /// A zero-length read: the Gateway's end of the pipe closed cleanly.
        Eof,
        /// A read error.
        ReadError,
        /// The test's explicit close, seen while the peer waited behind its gate.
        Quit,
        /// A line that is not JSON.
        Unparsable,
        /// A reply that could not be written or flushed.
        WriteFailed,
    }

    /// The scripted recipient on real pipes: a thread of its own reads lines and answers; after its first tools/list
    /// answer it waits to be released (or told to quit) before reading again when it gates. It keeps every line it
    /// parsed, counts the replies it itself finished writing, and keeps how its loop ended. A muted peer records a
    /// call and does not answer it. Either generation: the 2026-07-28 peer answers server/discover and marks every
    /// result complete, the 2025-11-25 peer refuses discover and answers initialize.
    struct PipePeer {
        lines: Mutex<Vec<Value>>,
        waiting: AtomicBool,
        go: AtomicBool,
        quit: AtomicBool,
        mute: AtomicBool,
        /// Replies to a tools/call whose write and flush this thread completed.
        replied: AtomicUsize,
        /// The length (newline excluded) of the last such reply.
        reply_len: AtomicUsize,
        /// The bytes of every line the loop read (newline included): what a test compares with an adapter's handoff.
        received: AtomicUsize,
        /// The length of a fixed test-only transport prefix the loop consumes as raw bytes, outside MCP framing, once
        /// it is released and before it reads a line again; 0 for none.
        prefix_len: AtomicUsize,
        /// The bytes of that prefix it consumed, and whether they were exactly the fixed ones.
        prefix_taken: AtomicUsize,
        prefix_ok: AtomicBool,
        end: Mutex<Option<End>>,
        gates: bool,
        modern: bool,
        thread: OnceLock<Owned>,
    }

    impl Threaded for PipePeer {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    impl PipePeer {
        fn new(gates: bool) -> Arc<Self> {
            Self::generation(gates, false)
        }

        /// A peer of either generation, registered with the supervisor at creation: its gate and its close are
        /// released on every exit, and its thread, once the Gateway starts it, is observed finished.
        fn generation(gates: bool, modern: bool) -> Arc<Self> {
            let peer = Arc::new(Self {
                lines: Mutex::default(),
                waiting: AtomicBool::new(false),
                go: AtomicBool::new(false),
                quit: AtomicBool::new(false),
                mute: AtomicBool::new(false),
                replied: AtomicUsize::new(0),
                reply_len: AtomicUsize::new(0),
                received: AtomicUsize::new(0),
                prefix_len: AtomicUsize::new(0),
                prefix_taken: AtomicUsize::new(0),
                prefix_ok: AtomicBool::new(false),
                end: Mutex::new(None),
                gates,
                modern,
                thread: OnceLock::new(),
            });
            let released = peer.clone();
            register_release(move || {
                released.quit.store(true, Ordering::SeqCst);
                released.go.store(true, Ordering::SeqCst);
            });
            register_thread(peer.clone());
            peer
        }

        /// The peer thread's whole loop; how it ended.
        fn serve(&self, to_peer_r: std::io::PipeReader, from_peer_w: std::io::PipeWriter) -> End {
            use std::io::BufRead;
            let mut reader = std::io::BufReader::new(to_peer_r);
            let mut writer = from_peer_w;
            let mut gated = false;
            loop {
                if gated {
                    while !self.go.load(Ordering::SeqCst) {
                        if self.quit.load(Ordering::SeqCst) {
                            return End::Quit;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    gated = false;
                    // A fixed transport prefix, if the test loaded one, is taken whole through the same buffered reader
                    // and checked before the next line, so the framing that follows starts at the right byte.
                    let want = self.prefix_len.swap(0, Ordering::SeqCst);
                    if want > 0 {
                        let mut taken = vec![0u8; want];
                        if reader.read_exact(&mut taken).is_err() {
                            return End::ReadError;
                        }
                        self.prefix_ok
                            .store(taken == prefill_bytes(), Ordering::SeqCst);
                        self.prefix_taken.store(want, Ordering::SeqCst);
                    }
                }
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => return End::Eof,
                    Err(_) => return End::ReadError,
                    Ok(n) => {
                        self.received.fetch_add(n, Ordering::SeqCst);
                    }
                }
                let Ok(m) = serde_json::from_str::<Value>(&line) else {
                    return End::Unparsable;
                };
                self.lines.lock().unwrap().push(m.clone());
                let id = m["id"].clone();
                let mut call = false;
                let out = match m["method"].as_str() {
                    Some("server/discover") if self.modern => Some(
                        json!({"jsonrpc": "2.0", "id": id, "result": {
                            "resultType": "complete",
                            "supportedVersions": ["2026-07-28", "2025-11-25"],
                            "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
                            "_meta": {"io.modelcontextprotocol/serverInfo":
                                {"name": "scripted", "version": "1"}}}})
                        .to_string(),
                    ),
                    Some("server/discover") => Some(
                        json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "Method not found"}})
                        .to_string(),
                    ),
                    Some("initialize") => Some(
                        json!({"jsonrpc": "2.0", "id": id, "result": {
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "scripted", "version": "1"}}})
                        .to_string(),
                    ),
                    Some("tools/list") => {
                        gated = self.gates;
                        let mut result = json!({
                            "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]});
                        if self.modern {
                            result["resultType"] = json!("complete");
                            result["ttlMs"] = json!(0);
                            result["cacheScope"] = json!("private");
                        }
                        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
                    }
                    Some("tools/call") if self.mute.load(Ordering::SeqCst) => None,
                    Some("tools/call") => {
                        call = true;
                        let mut v: Value =
                            serde_json::from_str(&reply_for(&m, 4)).expect("a reply");
                        if self.modern {
                            v["result"]["resultType"] = json!("complete");
                        }
                        Some(v.to_string())
                    }
                    _ => None,
                };
                if let Some(out) = out {
                    if writeln!(writer, "{out}")
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        return End::WriteFailed;
                    }
                    if call {
                        // The length first: the count is what a test waits on.
                        self.reply_len.store(out.len(), Ordering::SeqCst);
                        self.replied.fetch_add(1, Ordering::SeqCst);
                    }
                }
                if gated {
                    self.waiting.store(true, Ordering::SeqCst);
                }
            }
        }

        fn end(&self) -> Option<End> {
            *self.end.lock().unwrap()
        }

        fn lines(&self) -> Vec<Value> {
            self.lines.lock().unwrap().clone()
        }

        /// The thread has ended, and how: a loop's own end, never a panic (that is the join's).
        fn assert_end(&self, expected: End, label: &str) {
            assert!(self.finished(), "{label}: the peer thread finished");
            assert_eq!(
                self.end(),
                Some(expected),
                "{label}: how the peer's loop ended"
            );
            assert!(
                self.reclaim(Duration::ZERO),
                "{label}: the peer thread's join outcome is a clean return"
            );
        }
    }

    fn pipe_recipient(peer: Arc<PipePeer>, tally: Arc<Mutex<Tally>>) -> Launch {
        pipe_recipient_counted(peer, tally, Arc::default())
    }

    /// As [pipe_recipient], with an independent count of how often the connection was launched: a relaunch would be a
    /// second call of this closure, whatever the Gateway's own counters say.
    fn pipe_recipient_counted(
        peer: Arc<PipePeer>,
        tally: Arc<Mutex<Tally>>,
        launches: Arc<AtomicUsize>,
    ) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            launches.fetch_add(1, Ordering::SeqCst);
            let (to_peer_r, to_peer_w) = std::io::pipe()?;
            let (from_peer_r, from_peer_w) = std::io::pipe()?;
            let (stdin, stdout) = crate::spawn::wrap_real(
                OwnedHandle::from(to_peer_w),
                OwnedHandle::from(from_peer_r),
            )?;
            let state = peer.clone();
            let owned = Owned::spawn(move || {
                let end = state.serve(to_peer_r, from_peer_w);
                *state.end.lock().unwrap() = Some(end);
            });
            let _ = peer.thread.set(owned);
            Ok::<Pipes, io::Error>((
                Box::new(stdout),
                Box::new(Counting {
                    inner: stdin,
                    tally: tally.clone(),
                }),
            ))
        }))
    }

    /// The fixed bytes of the transport prefill: letters only, so they are never a newline or a JSON frame.
    fn prefill_bytes() -> Vec<u8> {
        (0..PREFILL).map(|i| b'a' + (i % 26) as u8).collect()
    }

    /// The test's one-shot writer of the transport prefill, a thread of its own (the blocking pipe write stays off the
    /// executor): it owns a duplicate of the launch pipe's writing end, writes [PREFILL] bytes once, counts what the
    /// pipe accepted and closes the duplicate itself before it reports completion. Registered with the supervisor at
    /// creation: a duplicate it never started is dropped on every exit, and its thread is observed finished and its
    /// join outcome read like any other. A write blocked on a full pipe ends when the reader consumes or closes.
    struct Prefill {
        writer: Mutex<Option<std::io::PipeWriter>>,
        /// Duplicates made at launch.
        offered: AtomicUsize,
        /// Bytes the pipe accepted from the prefill, as they were accepted.
        written: AtomicUsize,
        failed: AtomicBool,
        /// The duplicate was dropped (the thread's own last act on its pipe).
        closed: AtomicBool,
        thread: OnceLock<Owned>,
    }

    impl Threaded for Prefill {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    impl Prefill {
        fn new() -> Arc<Self> {
            let me = Arc::new(Self {
                writer: Mutex::new(None),
                offered: AtomicUsize::new(0),
                written: AtomicUsize::new(0),
                failed: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                thread: OnceLock::new(),
            });
            let released = me.clone();
            register_release(move || drop(relock(&released.writer).take()));
            register_thread(me.clone());
            me
        }

        /// The launch hands over its duplicate, made before the production wrapper took the original.
        fn offer(&self, writer: std::io::PipeWriter) {
            self.offered.fetch_add(1, Ordering::SeqCst);
            *relock(&self.writer) = Some(writer);
        }

        /// Starts the one write; false if there is no duplicate to write through.
        fn start(self: &Arc<Self>) -> bool {
            let Some(mut writer) = relock(&self.writer).take() else {
                return false;
            };
            let state = self.clone();
            let owned = Owned::spawn(move || {
                let bytes = prefill_bytes();
                let mut at = 0;
                while at < bytes.len() {
                    match writer.write(&bytes[at..]) {
                        Ok(n) if n > 0 => {
                            at += n;
                            state.written.store(at, Ordering::SeqCst);
                        }
                        _ => {
                            state.failed.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                }
                drop(writer);
                state.closed.store(true, Ordering::SeqCst);
            });
            let _ = self.thread.set(owned);
            true
        }
    }

    /// As [pipe_recipient_counted], with the launch's writing end duplicated for a [Prefill] before the production
    /// wrapper takes the original. Nothing else differs: the wrapper, the adapter and the peer are the same.
    fn pipe_recipient_prefilled(
        peer: Arc<PipePeer>,
        tally: Arc<Mutex<Tally>>,
        launches: Arc<AtomicUsize>,
        prefill: Arc<Prefill>,
    ) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            launches.fetch_add(1, Ordering::SeqCst);
            let (to_peer_r, to_peer_w) = std::io::pipe()?;
            let (from_peer_r, from_peer_w) = std::io::pipe()?;
            prefill.offer(to_peer_w.try_clone()?);
            let (stdin, stdout) = crate::spawn::wrap_real(
                OwnedHandle::from(to_peer_w),
                OwnedHandle::from(from_peer_r),
            )?;
            let state = peer.clone();
            let owned = Owned::spawn(move || {
                let end = state.serve(to_peer_r, from_peer_w);
                *state.end.lock().unwrap() = Some(end);
            });
            let _ = peer.thread.set(owned);
            Ok::<Pipes, io::Error>((
                Box::new(stdout),
                Box::new(Counting {
                    inner: stdin,
                    tally: tally.clone(),
                }),
            ))
        }))
    }

    /// The downstream of an H session over the synthetic echo, in one policy format.
    fn synth_downstream(launch: Launch, v2: bool) -> Downstream {
        Downstream::new(
            h_registration(v2),
            Principal { mode: Mode::H },
            Arc::new(FakeJob(Ok(()))),
            launch,
        )
    }

    /// The scope deadline of an overlapping probe: its own parameter, the only time a probe is given.
    const PROBE: Duration = Duration::from_millis(300);

    /// One synth-boundary cell: the guard's writer over a real ChildStdin to a peer that is not reading, a line larger
    /// than the pipe, then either the peer is released (the delayed read completes the call) or it closes (the call
    /// fails and the peer never parsed the line). Per peer generation, independently.
    async fn pipe_synth_cell(release: bool, modern: bool) {
        let label = format!("release={release} modern={modern}");
        let mut closed = Closed::start(!release).await;
        let peer = PipePeer::generation(true, modern);
        let tally = new_tally();
        // v1 only: the exact v2 policy permits the synthetic echo's one argument and nothing larger, so the 8 KiB line
        // that makes REAL pipe pressure below is refused there; see synth_held_before_acceptance for the v2 cell.
        let ds = Arc::new(synth_downstream(
            Closed::launch(&closed, pipe_recipient(peer.clone(), tally.clone())),
            false,
        ));
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        let waiting = peer.clone();
        pipe_wait(
            "the peer answered the list and stopped reading",
            move || waiting.waiting.load(Ordering::SeqCst),
        )
        .await;
        if closed.is_some() {
            // Closed variant only: the negotiation writes are settled before the baseline, as in the v2 cell.
            let (owed, received_by) = (tally.clone(), peer.clone());
            pipe_wait(
                "every negotiation byte was received and its flush completed",
                move || {
                    let t = relock(&owed);
                    !t.due && t.accepted == received_by.received.load(Ordering::SeqCst)
                },
            )
            .await;
        }
        let parsed = peer.lines().len();
        let base = tally.lock().unwrap().clone();
        if let Some(closed) = closed.as_mut() {
            let (done, quit) = (peer.clone(), peer.clone());
            closed
                .hold(
                    &tally,
                    move || done.finished(),
                    move || quit.quit.store(true, Ordering::SeqCst),
                )
                .await;
        }
        let scope = ds.begin(Instant::now() + Duration::from_secs(30));
        let target = echo_target();
        let mut params = echo_params();
        params.arguments = Some(
            json!({"message": "m".repeat(8192)})
                .as_object()
                .unwrap()
                .clone(),
        );
        let call = scope.call_tool(&target, params);
        let control = async {
            let held = tally.clone();
            let (before, pending) = (base.accepted, base.pending);
            pipe_wait(
                "the line was handed off with its flush really pending",
                move || {
                    let t = held.lock().unwrap();
                    t.accepted >= before + 8192 && t.pending > pending
                },
            )
            .await;
            assert_eq!(
                peer.lines().len(),
                parsed,
                "{label}: the peer parsed nothing yet"
            );
            if release {
                peer.go.store(true, Ordering::SeqCst);
            } else {
                // The negotiation was settled before the baseline, so the baseline's accepted is what the peer received.
                if let Some(closed) = &closed {
                    let took_nothing = peer.received.load(Ordering::SeqCst) == base.accepted;
                    closed.queued(&label, &tally, took_nothing).await;
                }
                peer.quit.store(true, Ordering::SeqCst);
                if let Some(closed) = &closed {
                    closed
                        .peer_closed(&label, &peer, base.accepted, parsed)
                        .await;
                }
            }
        };
        let (result, ()) = tokio::join!(call, control);
        if release {
            // The call ends on the peer's reply; the writer observes the line's flush on its own task, so the tally is
            // copied only once that flush is counted (or the bound fails the cell).
            pipe_wait("the call's flush was observed", || {
                tally.lock().unwrap().flushed > base.flushed
            })
            .await;
        } else {
            pipe_wait("the adapter counted a write or flush failure", || {
                let t = tally.lock().unwrap();
                t.write_failed + t.flush_failed > base.write_failed + base.flush_failed
            })
            .await;
        }
        let lines = peer.lines();
        let t = tally.lock().unwrap().clone();
        assert!(
            t.write_attempts > base.write_attempts,
            "{label}: the write reached the adapter"
        );
        if release {
            assert!(
                result.is_ok(),
                "{label}: the delayed read completed the call"
            );
            let last = lines.last().expect("a parsed line");
            assert_eq!(last["method"], "tools/call", "{label}");
            assert_eq!(
                last["params"]["arguments"]["message"]
                    .as_str()
                    .map(str::len),
                Some(8192),
                "{label}: the whole line was parsed independently"
            );
            assert!(t.flushed > base.flushed, "{label}: the flush completed");
        } else {
            assert!(result.is_err(), "{label}: a closed reader fails the call");
            assert_eq!(
                lines.len(),
                parsed,
                "{label}: the closed peer parsed no further line"
            );
            assert!(
                t.write_failed + t.flush_failed > base.write_failed + base.flush_failed,
                "{label}: the adapter reported the failure"
            );
        }
        drop(scope);
        ds.shutdown().await;
        // The Gateway's ends are gone: the peer's blocking read ends and the thread is observed finished.
        let finished = peer.clone();
        pipe_wait("the peer thread finished", move || finished.finished()).await;
        // A released peer ends on the Gateway's clean close; a closed one ended by its own explicit close.
        peer.assert_end(if release { End::Eof } else { End::Quit }, &label);
        if let Some(closed) = &closed {
            closed.finish(&label).await;
        }
    }

    #[tokio::test]
    async fn controls_b4_pipes_synth_delayed_read_completes() {
        run_pipe_cell(async {
            for modern in [false, true] {
                pipe_synth_cell(true, modern).await;
            }
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "held under B-4 (conformance 8.3.1)"]
    async fn controls_b4_pipes_synth_reader_closed_before_the_line_is_read() {
        run_pipe_cell(async {
            for modern in [false, true] {
                pipe_synth_cell(false, modern).await;
            }
        })
        .await;
    }

    // ---- the v2 synth connection under a bounded, preloaded transport load
    //
    // The exact v2 policy permits the synthetic echo's one small argument and nothing larger, so the 8 KiB line of
    // [pipe_synth_cell] is refused there and the permitted request cannot fill a pipe by itself. These two cells load
    // the SAME anonymous pipe out of band instead: one fixed, bounded prefill of [PREFILL] bytes through a duplicate of
    // the pipe's writing end that is made before the production wrapper takes the original, then the real v2
    // registration, the real production wrapper and the unchanged permitted echo_params. The size is a hypothesis
    // (an anonymous pipe's default buffer), never a proof: what is observed is the order of events. The prefill is
    // transport load only: no protocol parser of the Gateway sees it, the permitted request is not padded, and the
    // peer consumes exactly those bytes at its byte layer, outside MCP framing, before it reads a line again.

    /// The fixed size of the prefill, in bytes.
    const PREFILL: usize = 4096;

    /// The one short window of a NEGATIVE assertion in the pressure cells: for this long the real flush must stay
    /// incomplete and the gated peer must read nothing. It proves only that; the pressure itself is the conjunction of
    /// the positive observations around it, never this time alone.
    const STALL: Duration = Duration::from_millis(250);

    /// One v2 pressure cell per peer generation, independently: warm the connection and observe the negotiation
    /// writes settled and the peer gated behind its list answer; load the pipe once with the fixed prefill and observe
    /// the writer complete, close its duplicate and be reclaimed while the Gateway has moved nothing; then the real
    /// permitted call. Its line is handed off with the flush really pending and the peer's byte layer, the Gateway's
    /// counts and the flush are checked unchanged; only then the peer is released (it consumes exactly the prefill,
    /// parses the one call and answers, and the flush completes) or closed while gated (the call fails with the
    /// adapter's own failure and no call was parsed). An early successful flush is lost evidence, never a pass.
    async fn pipe_synth_v2_pressure_cell(release: bool, modern: bool) {
        let label = format!("v2 release={release} modern={modern}");
        let mut closed = Closed::start(!release).await;
        let peer = PipePeer::generation(true, modern);
        let tally = new_tally();
        let launches = Arc::new(AtomicUsize::new(0));
        let prefill = Prefill::new();
        let ds = Arc::new(synth_downstream(
            Closed::launch(
                &closed,
                pipe_recipient_prefilled(
                    peer.clone(),
                    tally.clone(),
                    launches.clone(),
                    prefill.clone(),
                ),
            ),
            true,
        ));
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        assert_eq!(
            launches.load(Ordering::SeqCst),
            1,
            "{label}: one independent start"
        );
        assert_eq!(
            prefill.offered.load(Ordering::SeqCst),
            1,
            "{label}: one duplicate, made before the wrapper took the original"
        );
        let waiting = peer.clone();
        pipe_wait(
            "the peer answered the list and stopped reading",
            move || waiting.waiting.load(Ordering::SeqCst),
        )
        .await;
        // The negotiation writes are settled: every byte handed off was independently received and no flush is owed,
        // so a flush seen completing later is the call's own.
        let (owed, received_by) = (tally.clone(), peer.clone());
        pipe_wait(
            "every negotiation byte was received and its flush completed",
            move || {
                let t = relock(&owed);
                !t.due && t.accepted == received_by.received.load(Ordering::SeqCst)
            },
        )
        .await;
        let base = relock(&tally).clone();
        let parsed = peer.lines().len();
        let received = peer.received.load(Ordering::SeqCst);
        assert_eq!(base.accepted, received, "{label}: the byte layers agree");
        // The one prefill, completed and closed before the real call: no overlap and no duplicate kept alive.
        peer.prefix_len.store(PREFILL, Ordering::SeqCst);
        assert!(prefill.start(), "{label}: the duplicate was available");
        let loading = prefill.clone();
        pipe_wait(
            "the prefill writer completed and closed its duplicate",
            move || loading.closed.load(Ordering::SeqCst),
        )
        .await;
        assert!(
            !prefill.failed.load(Ordering::SeqCst),
            "{label}: the prefill write did not fail"
        );
        assert_eq!(
            prefill.written.load(Ordering::SeqCst),
            PREFILL,
            "{label}: the pipe accepted exactly the fixed prefill"
        );
        let ended = prefill.clone();
        pipe_wait("the prefill thread finished", move || ended.finished()).await;
        assert!(
            prefill.reclaim(Duration::ZERO),
            "{label}: the prefill thread's join outcome is a clean return"
        );
        {
            let t = relock(&tally);
            assert_eq!(
                (t.accepted, t.write_attempts, t.due),
                (base.accepted, base.write_attempts, false),
                "{label}: the prefill went around the Gateway's adapter"
            );
        }
        assert_eq!(peer.lines().len(), parsed, "{label}: nothing was parsed");
        assert_eq!(
            peer.received.load(Ordering::SeqCst),
            received,
            "{label}: the gated peer read nothing"
        );
        assert_eq!(peer.prefix_taken.load(Ordering::SeqCst), 0, "{label}");
        // Closed variant only: the target's write is queued behind the held worker, so it executes only after the
        // reader's closure is observed; the earlier negotiation flush was observed complete above.
        if let Some(closed) = closed.as_mut() {
            let (done, quit) = (peer.clone(), peer.clone());
            closed
                .hold(
                    &tally,
                    move || done.finished(),
                    move || quit.quit.store(true, Ordering::SeqCst),
                )
                .await;
        }
        // The real permitted call, unchanged.
        let scope = ds.begin(Instant::now() + Duration::from_secs(30));
        let target = echo_target();
        let call = scope.call_tool(&target, echo_params());
        let control = async {
            let (held, before) = (tally.clone(), base.clone());
            pipe_wait(
                "the line was handed off with its flush really pending",
                move || {
                    let t = relock(&held);
                    t.accepted > before.accepted && t.due && t.pending > before.pending
                },
            )
            .await;
            // A first Pending alone is only the scheduling of a blocking write: the flush must stay incomplete, with
            // the peer gated, through the whole window, and only the release or the close below may end that.
            tokio::time::sleep(STALL).await;
            let t = relock(&tally).clone();
            assert!(
                t.due && t.flushed == base.flushed && t.flush_failed == 0 && t.write_failed == 0,
                "{label}: pressure not established: the flush ended before the release"
            );
            assert_eq!(
                peer.lines().len(),
                parsed,
                "{label}: the peer parsed nothing yet"
            );
            assert_eq!(
                peer.received.load(Ordering::SeqCst),
                received,
                "{label}: the peer received none of the call"
            );
            assert_eq!(
                peer.prefix_taken.load(Ordering::SeqCst),
                0,
                "{label}: the prefill is not consumed yet"
            );
            assert!(
                !peer.finished() && peer.end().is_none(),
                "{label}: the peer is still gated"
            );
            if release {
                peer.go.store(true, Ordering::SeqCst);
            } else {
                if let Some(closed) = &closed {
                    let took_nothing = peer.received.load(Ordering::SeqCst) == received;
                    closed.queued(&label, &tally, took_nothing).await;
                }
                peer.quit.store(true, Ordering::SeqCst);
                let closing = peer.clone();
                pipe_wait("the gated peer closed its end", move || closing.finished()).await;
                assert_eq!(
                    peer.end(),
                    Some(End::Quit),
                    "{label}: it closed while gated"
                );
                assert_eq!(peer.lines().len(), parsed, "{label}: no call was parsed");
                assert_eq!(
                    peer.prefix_taken.load(Ordering::SeqCst),
                    0,
                    "{label}: the closed peer consumed none of the prefill"
                );
                if let Some(closed) = &closed {
                    closed.peer_closed(&label, &peer, received, parsed).await;
                }
            }
        };
        let (result, ()) = tokio::join!(call, control);
        if release {
            assert!(
                result.is_ok(),
                "{label}: the delayed read completed the call"
            );
            let (ending, started) = (tally.clone(), base.clone());
            pipe_wait("the real flush completed after the release", move || {
                let t = relock(&ending);
                t.flushed > started.flushed && !t.due
            })
            .await;
            let t = relock(&tally).clone();
            assert!(
                t.write_attempts > base.write_attempts && t.accepted > base.accepted,
                "{label}: the write reached the adapter"
            );
            assert_eq!(
                t.write_failed + t.flush_failed,
                0,
                "{label}: no adapter failure"
            );
            assert_eq!(
                peer.received.load(Ordering::SeqCst),
                t.accepted,
                "{label}: every byte handed off was received"
            );
            assert_eq!(
                peer.prefix_taken.load(Ordering::SeqCst),
                PREFILL,
                "{label}: the prefill was consumed whole before the next line"
            );
            assert!(
                peer.prefix_ok.load(Ordering::SeqCst),
                "{label}: the consumed prefill was exactly the fixed bytes"
            );
            let lines = peer.lines();
            assert_eq!(lines.len(), parsed + 1, "{label}: one call, no replay");
            let last = lines.last().expect("a parsed line");
            assert_eq!(last["method"], "tools/call", "{label}");
            assert_eq!(last["params"]["name"], "echo", "{label}");
            assert_eq!(
                last["params"]["arguments"],
                json!({"message": "synthetic"}),
                "{label}: the permitted request, unpadded"
            );
            assert_eq!(
                ds.counters().cancelled.load(Ordering::Relaxed),
                0,
                "{label}: an answered call owes no cancel"
            );
        } else {
            assert!(result.is_err(), "{label}: a closed reader fails the call");
            pipe_wait("the adapter counted a write or flush failure", || {
                let t = relock(&tally);
                t.write_failed + t.flush_failed > base.write_failed + base.flush_failed
            })
            .await;
            let t = relock(&tally).clone();
            assert!(
                t.write_attempts > base.write_attempts && t.accepted > base.accepted,
                "{label}: the write reached the adapter"
            );
            assert!(
                t.write_failed + t.flush_failed > base.write_failed + base.flush_failed,
                "{label}: the adapter reported the failure"
            );
            assert_eq!(
                peer.lines().len(),
                parsed,
                "{label}: the closed peer parsed no call"
            );
            assert_eq!(
                peer.received.load(Ordering::SeqCst),
                received,
                "{label}: none of the call was received"
            );
        }
        drop(scope);
        ds.shutdown().await;
        let finished = peer.clone();
        pipe_wait("the peer thread finished", move || finished.finished()).await;
        // A released peer ends on the Gateway's clean close (no duplicate kept the pipe open); a closed one by its own close.
        peer.assert_end(if release { End::Eof } else { End::Quit }, &label);
        assert!(
            prefill.finished() && prefill.closed.load(Ordering::SeqCst),
            "{label}: the prefill actor is gone"
        );
        assert_eq!(launches.load(Ordering::SeqCst), 1, "{label}: no relaunch");
        if let Some(closed) = &closed {
            closed.finish(&label).await;
        }
    }

    #[tokio::test]
    #[ignore = "held under B-4 (conformance 8.3.1)"]
    async fn controls_b4_pipes_v2_synth_delayed_read() {
        run_pipe_cell(async {
            for modern in [false, true] {
                pipe_synth_v2_pressure_cell(true, modern).await;
            }
        })
        .await;
    }

    #[tokio::test]
    #[ignore = "held under B-4 (conformance 8.3.1)"]
    async fn controls_b4_pipes_v2_synth_reader_closed() {
        run_pipe_cell(async {
            for modern in [false, true] {
                pipe_synth_v2_pressure_cell(false, modern).await;
            }
        })
        .await;
    }

    /// A peer that reads at once: it independently receives and parses the call and replies while the Gateway's flush
    /// OBSERVATION is held at the barrier (the real flush completed inside the adapter). Before the barrier is
    /// released, two independent observations are made: the peer's own acknowledgement that its reply was completely
    /// written, and the guard's raw receipt of exactly that operation (the receipt bound to this call, its reply
    /// length equal to the length the peer itself wrote), while the flush observation is still withheld; only then
    /// the release, and the settlement is checked separately. The SDK's completion is not required to wait for the flush.
    async fn synth_reply_before_flush(modern: bool, v2: bool) {
        let label = format!("modern={modern} v2={v2}");
        let peer = PipePeer::generation(false, modern);
        let tally = new_tally();
        let ds = Arc::new(synth_downstream(
            pipe_recipient(peer.clone(), tally.clone()),
            v2,
        ));
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        let parsed = peer.lines().len();
        let base = {
            let mut t = tally.lock().unwrap();
            t.hold_flush = true;
            t.clone()
        };
        let scope = ds.begin(Instant::now() + Duration::from_secs(30));
        let receipt = scope.relay();
        let target = echo_target();
        let call = scope.call_tool(&target, echo_params());
        let control = async {
            let seen = peer.clone();
            let held = tally.clone();
            pipe_wait(
                "the peer parsed the call while the flush observation is held",
                move || seen.lines().len() > parsed && held.lock().unwrap().held >= 1,
            )
            .await;
            let last = peer.lines().last().cloned().expect("a line");
            assert_eq!(
                last["method"], "tools/call",
                "{label}: the independent receipt"
            );
            // The peer's own acknowledgement of a completed reply write.
            let replying = peer.clone();
            pipe_wait("the peer completed its reply write", move || {
                replying.replied.load(Ordering::SeqCst) >= 1
            })
            .await;
            let written = peer.reply_len.load(Ordering::SeqCst);
            // The guard's raw receipt of exactly this operation, while the flush observation is still withheld.
            let bound = receipt.clone();
            pipe_wait(
                "the guard accepted the reply of exactly this operation",
                move || bound.reply().is_some(),
            )
            .await;
            assert_eq!(
                receipt.reply(),
                Some(Reply {
                    error: false,
                    bytes: written
                }),
                "{label}: the receipt matches the reply the peer wrote"
            );
            assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED, "{label}");
            assert_eq!(
                scope.reply(),
                receipt.reply(),
                "{label}: the scope's view agrees"
            );
            let t = tally.lock().unwrap().clone();
            assert_eq!(
                t.flushed, base.flushed,
                "{label}: the flush observation is still withheld at the receipt"
            );
            assert!(
                t.accepted > base.accepted,
                "{label}: the line was handed off"
            );
            release_flush(&tally);
        };
        let (result, ()) = tokio::join!(call, control);
        assert!(
            result.is_ok(),
            "{label}: the call completed after the release"
        );
        // The release only wakes the held flush; its completion is polled separately, so wait for it before the snapshot.
        let flushed = tally.clone();
        let before = base.flushed;
        pipe_wait("the flush was observed after the release", move || {
            flushed.lock().unwrap().flushed > before
        })
        .await;
        assert!(
            tally.lock().unwrap().flushed > base.flushed,
            "{label}: the flush was observed after the release"
        );
        assert_eq!(
            ds.counters().cancelled.load(Ordering::Relaxed),
            0,
            "{label}: an answered call owes no cancel"
        );
        drop(scope);
        ds.shutdown().await;
        let finished = peer.clone();
        pipe_wait("the peer thread finished", move || finished.finished()).await;
        peer.assert_end(End::Eof, &label);
    }

    #[tokio::test]
    async fn controls_b4_pipes_synth_reply_before_the_flush_is_observed() {
        run_pipe_cell(async {
            for v2 in [false, true] {
                for modern in [false, true] {
                    synth_reply_before_flush(modern, v2).await;
                }
            }
        })
        .await;
    }

    /// The Gateway's own counts of what it sent: list, call, cancel, other, withheld.
    fn sent_counts(ds: &Downstream) -> [u64; 5] {
        let c = ds.counters();
        [
            &c.tools_list,
            &c.tools_call,
            &c.cancelled,
            &c.other,
            &c.withheld,
        ]
        .map(|n| n.load(Ordering::Relaxed))
    }

    /// The legal small-request counterpart of [pipe_synth_cell] for BOTH policy formats. The exact (v2) policy permits
    /// the synthetic echo's one argument and nothing larger, so a v2 request cannot be inflated to the 8 KiB line that
    /// makes real pipe pressure there, and no grant or padding is added to make it: the physical-pressure cell stays v1
    /// only and its v2 counterpart is not produced (BLOCKED, not inferred). This cell is a DIFFERENT observation
    /// class: the small line sits whole in the pipe and its flush really completes inside the adapter, while the
    /// wrapper holds the OBSERVATION of that flush at a barrier. The peer is gated, so the observation is held BEFORE
    /// the peer accepts the line (it parsed and answered nothing, the guard has no receipt); the peer is then
    /// released and accepts (parses and answers) while the observation is still held; only then the barrier is
    /// released and the settlement is checked. No OS buffer pressure is claimed.
    async fn synth_held_before_acceptance(modern: bool, v2: bool) {
        let label = format!("modern={modern} v2={v2}");
        let peer = PipePeer::generation(true, modern);
        let tally = new_tally();
        let ds = Arc::new(synth_downstream(
            pipe_recipient(peer.clone(), tally.clone()),
            v2,
        ));
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        let waiting = peer.clone();
        pipe_wait(
            "the peer answered the list and stopped reading",
            move || waiting.waiting.load(Ordering::SeqCst),
        )
        .await;
        let parsed = peer.lines().len();
        let base = {
            let mut t = relock(&tally);
            t.hold_flush = true;
            t.clone()
        };
        let scope = ds.begin(Instant::now() + Duration::from_secs(30));
        let receipt = scope.relay();
        let target = echo_target();
        let call = scope.call_tool(&target, echo_params());
        let control = async {
            let held = tally.clone();
            let before = base.accepted;
            pipe_wait(
                "the line was handed off and its flush observation is held",
                move || {
                    let t = relock(&held);
                    t.accepted > before && t.held >= 1
                },
            )
            .await;
            assert_eq!(
                peer.lines().len(),
                parsed,
                "{label}: the gated peer has not accepted the line"
            );
            assert_eq!(
                peer.replied.load(Ordering::SeqCst),
                0,
                "{label}: no reply was written"
            );
            assert!(
                receipt.reply().is_none(),
                "{label}: the guard has no reply receipt yet"
            );
            assert_eq!(
                relock(&tally).flushed,
                base.flushed,
                "{label}: the flush observation is withheld"
            );
            // The peer accepts now: it parses the call and completes its reply, still before the observation.
            peer.go.store(true, Ordering::SeqCst);
            let seen = peer.clone();
            pipe_wait("the peer accepted the line", move || {
                seen.lines().len() > parsed
            })
            .await;
            assert_eq!(
                peer.lines().last().expect("a line")["method"],
                "tools/call",
                "{label}: the line the peer accepted"
            );
            let replying = peer.clone();
            pipe_wait("the peer completed its reply write", move || {
                replying.replied.load(Ordering::SeqCst) >= 1
            })
            .await;
            let written = peer.reply_len.load(Ordering::SeqCst);
            let bound = receipt.clone();
            pipe_wait(
                "the guard accepted the reply of exactly this operation",
                move || bound.reply().is_some(),
            )
            .await;
            assert_eq!(
                receipt.reply(),
                Some(Reply {
                    error: false,
                    bytes: written
                }),
                "{label}: the receipt matches the reply the peer wrote"
            );
            assert_eq!(
                relock(&tally).flushed,
                base.flushed,
                "{label}: the observation is still withheld after the peer accepted"
            );
            release_flush(&tally);
        };
        let (result, ()) = tokio::join!(call, control);
        assert!(
            result.is_ok(),
            "{label}: the call completed after the release"
        );
        // The release only wakes the held flush; its completion is polled separately, so wait for it before the snapshot.
        let flushed = tally.clone();
        let before = base.flushed;
        pipe_wait("the flush was observed after the release", move || {
            relock(&flushed).flushed > before
        })
        .await;
        assert!(
            relock(&tally).flushed > base.flushed,
            "{label}: the flush was observed after the release"
        );
        assert_eq!(
            ds.counters().cancelled.load(Ordering::Relaxed),
            0,
            "{label}: an answered call owes no cancel"
        );
        drop(scope);
        ds.shutdown().await;
        let finished = peer.clone();
        pipe_wait("the peer thread finished", move || finished.finished()).await;
        peer.assert_end(End::Eof, &label);
        let methods: Vec<String> = peer.lines()[parsed..]
            .iter()
            .map(|l| l["method"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(methods, ["tools/call"], "{label}: one call, no replay");
    }

    #[tokio::test]
    async fn controls_b4_pipes_synth_held_flush_before_peer_acceptance() {
        run_pipe_cell(async {
            for v2 in [false, true] {
                for modern in [false, true] {
                    synth_held_before_acceptance(modern, v2).await;
                }
            }
        })
        .await;
    }

    /// A line the peer fully received, no reply, and the call's owner lost (the Host cancelled) while the flush
    /// observation is held. Production windows decide every expectation: the lost call's one cancellation is owed
    /// once the flush is observed, inside WRITE_DEADLINE of the loss; overlapping work is not handed off meanwhile
    /// (its zero-handoff line is discarded at its own deadline). In the window the release settles it: exactly one
    /// notifications/cancelled follows the call at the peer, the bytes handed off are exactly the call and that
    /// cancel, nothing is replayed, and a later permitted call is served on the same connection. Past the window the
    /// transport closes (WriteStalled) and no cancel and no replay ever reaches the peer.
    async fn synth_stop_cell(modern: bool, in_window: bool, v2: bool) {
        let label = format!("modern={modern} in_window={in_window} v2={v2}");
        let peer = PipePeer::generation(false, modern);
        peer.mute.store(true, Ordering::SeqCst);
        let tally = new_tally();
        let launches = Arc::new(AtomicUsize::new(0));
        let ds = Arc::new(synth_downstream(
            pipe_recipient_counted(peer.clone(), tally.clone(), launches.clone()),
            v2,
        ));
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        let parsed = peer.lines().len();
        tally.lock().unwrap().hold_flush = true;
        let scope = ds.begin(Instant::now() + Duration::from_secs(30));
        let receipt = scope.relay();
        let target = echo_target();
        let (drop_call, dropped) = tokio::sync::oneshot::channel::<()>();
        let call = async {
            tokio::select! {
                result = scope.call_tool(&target, echo_params()) => Some(result),
                _ = dropped => None,
            }
        };
        let control = async {
            let seen = peer.clone();
            let held = tally.clone();
            pipe_wait(
                "the peer parsed the whole call while the flush observation is held",
                move || seen.lines().len() > parsed && held.lock().unwrap().held >= 1,
            )
            .await;
            let handed = tally.lock().unwrap().accepted;
            let id = peer.lines().last().expect("a line")["id"].clone();
            assert_eq!(
                peer.lines().last().unwrap()["method"],
                "tools/call",
                "{label}"
            );
            assert!(
                receipt.started() && receipt.reply().is_none(),
                "{label}: sent, no reply receipt"
            );
            assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{label}");
            assert_eq!(
                peer.replied.load(Ordering::SeqCst),
                0,
                "{label}: no reply was written"
            );
            // The stop: the Host's cancellation, then the call's future is dropped as the handler's would be.
            assert_eq!(scope.abandon(), crate::result::OUTCOME_UNKNOWN, "{label}");
            drop_call.send(()).ok();
            // Overlapping work while the earlier operation is unsettled: nothing is handed off for it.
            let other = ds.begin(Instant::now() + PROBE);
            let probe = other.relay();
            let refused = other.call_tool(&target, echo_params()).await;
            assert!(
                refused.is_err(),
                "{label}: overlapping work does not complete"
            );
            assert!(
                !probe.started() && probe.state() == crate::result::NOT_DISPATCHED,
                "{label}: the overlapping call was never dispatched"
            );
            drop(other);
            assert_eq!(
                peer.lines().len(),
                parsed + 1,
                "{label}: nothing further reached the peer"
            );
            assert_eq!(
                accepted_of(&tally),
                handed,
                "{label}: no byte was handed off behind the unobserved flush"
            );
            let c = ds.counters();
            assert_eq!(
                [&c.tools_call, &c.cancelled].map(|n| n.load(Ordering::Relaxed)),
                [1, 0],
                "{label}: one call sent, the owed cancel not yet written"
            );
            if in_window {
                release_flush(&tally);
                let cancelled = peer.clone();
                pipe_wait("the peer received the one owed cancel", move || {
                    cancelled.lines().len() >= parsed + 2
                })
                .await;
                let lines = peer.lines();
                assert_eq!(
                    lines[parsed]["method"], "tools/call",
                    "{label}: the call first"
                );
                assert_eq!(
                    lines[parsed + 1]["method"],
                    "notifications/cancelled",
                    "{label}: the cancel after it"
                );
                assert_eq!(
                    lines[parsed + 1]["params"]["requestId"],
                    id,
                    "{label}: for that call"
                );
                let mut expected = format!(
                    r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
                )
                .into_bytes();
                expected.push(b'\n');
                assert_eq!(
                    accepted_of(&tally),
                    handed + expected.len(),
                    "{label}: the bytes handed off are the call and exactly one cancel"
                );
                assert_eq!(
                    [&c.tools_call, &c.cancelled].map(|n| n.load(Ordering::Relaxed)),
                    [1, 1],
                    "{label}: one call, one cancel"
                );
                assert_eq!(ds.closed(), None, "{label}: the connection stays usable");
            } else {
                pipe_wait("the window ended and the transport closed", || {
                    ds.closed() == Some(SynthClose::WriteStalled)
                })
                .await;
                release_flush(&tally);
                assert_eq!(
                    accepted_of(&tally),
                    handed,
                    "{label}: no byte beyond the one call line was handed off"
                );
                // The closed binding stays closed: one real, authorized request in a new scope is refused with the
                // fixed ServerUnavailable / not_dispatched. Nothing is started, launched, sent, written or read for
                // it, nothing is replayed and no second peer exists. What the Gateway counts (starts, sends) and what
                // the fixture counts on its own (launches, the peer's lines, the adapter's polls and bytes) are both
                // compared, so a relaunch could not hide behind either one.
                let before = (
                    ds.synth_starts(),
                    launches.load(Ordering::SeqCst),
                    peer.lines().len(),
                    relock(&tally).clone(),
                    sent_counts(&ds),
                );
                let again = ds.begin(Instant::now() + Duration::from_secs(5));
                let receipt = again.relay();
                let refused = again.call_tool(&target, echo_params()).await;
                let error = refused.err();
                assert_eq!(
                    error.as_ref().map(|e| (e.code(), e.call_state())),
                    Some(("ServerUnavailable", "not_dispatched")),
                    "{label}: a request on the closed binding is refused with the fixed outcome"
                );
                assert!(
                    !receipt.started() && receipt.state() == crate::result::NOT_DISPATCHED,
                    "{label}: the refused request was never dispatched"
                );
                drop(again);
                assert_eq!(
                    ds.closed(),
                    Some(SynthClose::WriteStalled),
                    "{label}: the binding stays closed for the same reason"
                );
                let after = relock(&tally).clone();
                assert_eq!(
                    (
                        ds.synth_starts(),
                        launches.load(Ordering::SeqCst),
                        peer.lines().len(),
                        sent_counts(&ds),
                    ),
                    (before.0, before.1, before.2, before.4),
                    "{label}: no start, launch, peer line or counted send for the refused request"
                );
                assert_eq!(
                    (
                        after.accepted,
                        after.write_attempts,
                        after.flush_attempts,
                        after.dropped,
                    ),
                    (
                        before.3.accepted,
                        before.3.write_attempts,
                        before.3.flush_attempts,
                        before.3.dropped,
                    ),
                    "{label}: the adapter saw no further poll or byte"
                );
                assert_eq!(
                    launches.load(Ordering::SeqCst),
                    1,
                    "{label}: the one peer ever launched is the first one"
                );
            }
        };
        let (result, ()) = tokio::join!(call, control);
        assert!(
            result.is_none(),
            "{label}: the stopped call did not complete"
        );
        if in_window {
            // Settled: a later permitted call is served on the same connection and answered.
            peer.mute.store(false, Ordering::SeqCst);
            let next = ds.begin(Instant::now() + Duration::from_secs(30));
            let served = next.call_tool(&target, echo_params()).await;
            assert!(
                served.is_ok(),
                "{label}: a permitted call after the settlement"
            );
            assert_eq!(peer.replied.load(Ordering::SeqCst), 1, "{label}");
            drop(next);
        }
        drop(scope);
        ds.shutdown().await;
        let finished = peer.clone();
        pipe_wait("the peer thread finished", move || finished.finished()).await;
        // The stream is complete now: everything the Gateway ever wrote was read before the clean end.
        peer.assert_end(End::Eof, &label);
        let lines = peer.lines();
        let methods: Vec<&str> = lines[parsed..]
            .iter()
            .map(|l| l["method"].as_str().unwrap_or_default())
            .collect();
        if in_window {
            assert_eq!(
                methods,
                ["tools/call", "notifications/cancelled", "tools/call"],
                "{label}: the call, its one cancel, then the later call; no replay"
            );
        } else {
            assert_eq!(
                methods,
                ["tools/call"],
                "{label}: past the window no cancel and no replay reached the peer"
            );
        }
    }

    #[tokio::test]
    async fn controls_b4_pipes_synth_stop_at_held_flush_orders_the_one_cancel() {
        run_pipe_cell(async {
            for v2 in [false, true] {
                for modern in [false, true] {
                    synth_stop_cell(modern, true, v2).await;
                }
            }
        })
        .await;
    }

    #[tokio::test]
    async fn controls_b4_pipes_synth_stop_past_the_window_closes_without_replay() {
        run_pipe_cell(async {
            for v2 in [false, true] {
                for modern in [false, true] {
                    synth_stop_cell(modern, false, v2).await;
                }
            }
        })
        .await;
    }

    /// The supervisor itself, deterministically and without any OS failure: a synthetic panic inside a cell body after
    /// each stage of its setup (a gated reader alone; a whole piped core; a peer never started) is a join result,
    /// and every actor created so far is released, observed finished and joined cleanly by the supervisor, with the
    /// runtime running.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_settles_a_failed_cell() {
        for stage in 0..3u8 {
            let kept: Arc<Mutex<Vec<Arc<dyn Threaded>>>> = Arc::default();
            let shared = kept.clone();
            let outcome = observe_pipe_cell(async move {
                let (reader, _writer) = std::io::pipe().expect("an anonymous pipe");
                shared.lock().unwrap().push(Taking::start(reader, false));
                if stage == 0 {
                    panic!("synthetic cell failure");
                }
                if stage == 1 {
                    let log: Log = Arc::default();
                    let core = PipedCore::new(log, false);
                    shared.lock().unwrap().push(core.taking.clone());
                    shared.lock().unwrap().push(core.feeder.clone());
                    panic!("synthetic cell failure");
                }
                shared.lock().unwrap().push(PipePeer::new(true));
                panic!("synthetic cell failure");
            })
            .await;
            assert!(
                outcome.panic.is_some(),
                "stage {stage}: the body's failure is carried"
            );
            assert!(
                outcome.settled,
                "stage {stage}: every actor was observed settled"
            );
            for thread in kept.lock().unwrap().iter() {
                assert!(thread.finished(), "stage {stage}: an actor finished");
                assert!(
                    thread.reclaim(Duration::ZERO),
                    "stage {stage}: joined cleanly"
                );
            }
        }
    }

    fn payload_text(payload: &(dyn std::any::Any + Send)) -> String {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default()
    }

    /// A thread of the supervisor's own controls: it runs a body that the test scripts (no OS, no external input).
    struct Scripted {
        thread: OnceLock<Owned>,
    }

    impl Threaded for Scripted {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    fn scripted(body: impl FnOnce() + Send + 'static) -> Arc<Scripted> {
        let me = Arc::new(Scripted {
            thread: OnceLock::new(),
        });
        let _ = me.thread.set(Owned::spawn(body));
        register_thread(me.clone());
        me
    }

    /// A failed assertion that holds the tally's lock poisons it. The cleanup must still release the held flush
    /// observation (a poisoned lock is recovered to release an owned resource, never to report success), a release that
    /// itself panics is isolated and counted while every later release still runs, and the first failure, the body's own
    /// failed assertion, is what the cell propagates. Deterministic: no OS failure, no external input.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_survives_a_poisoned_tally_and_a_failed_release() {
        let kept: Arc<Mutex<Vec<Arc<Mutex<Tally>>>>> = Arc::default();
        let later = Rc::new(std::cell::Cell::new(false));
        let (shared, flag) = (kept.clone(), later.clone());
        let outcome = observe_pipe_cell(async move {
            let tally = new_tally();
            shared.lock().unwrap().push(tally.clone());
            // Registered after the tally's release and before one that must still run.
            register_release(|| panic!("synthetic release failure"));
            register_release(move || flag.set(true));
            relock(&tally).hold_flush = true;
            assert_eq!(
                tally.lock().unwrap().accepted,
                1,
                "synthetic failed assertion under the lock"
            );
        })
        .await;
        let payload = outcome
            .panic
            .as_ref()
            .expect("the body's failure is carried");
        assert!(
            payload_text(payload.as_ref()).contains("synthetic failed assertion under the lock"),
            "the first failure is the body's own assertion, not a cleanup failure"
        );
        let tally = kept.lock().unwrap()[0].clone();
        assert!(
            tally.is_poisoned(),
            "the failed assertion poisoned the tally"
        );
        assert!(
            !relock(&tally).hold_flush,
            "the held flush observation was released although the lock was poisoned"
        );
        assert!(later.get(), "a release after the failed one still ran");
        assert_eq!(
            outcome.ledger,
            Ledger {
                releases_failed: 1,
                ..Ledger::default()
            },
            "the failed release is reported, nothing else"
        );
        assert!(
            !outcome.settled,
            "a failed release is not a clean settlement"
        );
    }

    /// Every task's own join result is read and classified: returned, aborted on purpose, panicked (an ordinary task and
    /// a finishing one alike), cancelled by nobody, and still unfinished at the bound (reported, then aborted, never
    /// silently detached). Only the first two are clean. Deterministic: no OS failure.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_reads_every_task_result() {
        let cases: [(u8, Ledger, bool); 7] = [
            (0, Ledger::default(), true),
            (
                1,
                Ledger {
                    tasks_aborted: 1,
                    ..Ledger::default()
                },
                true,
            ),
            (
                2,
                Ledger {
                    tasks_panicked: 1,
                    ..Ledger::default()
                },
                false,
            ),
            (
                3,
                Ledger {
                    tasks_panicked: 1,
                    ..Ledger::default()
                },
                false,
            ),
            (4, Ledger::default(), true),
            (
                5,
                Ledger {
                    tasks_unfinished: 1,
                    ..Ledger::default()
                },
                false,
            ),
            (
                6,
                Ledger {
                    tasks_unexpected: 1,
                    ..Ledger::default()
                },
                false,
            ),
        ];
        for (case, expected, clean) in cases {
            let body = async move {
                match case {
                    // Returns, and the body reads that through the supervisor's one reader of the handle.
                    0 => {
                        let task = Tracked::new(tokio::spawn(async {}));
                        assert_eq!(task.wait(PIPE_WAIT).await, Some(TaskEnd::Returned));
                    }
                    // Never ends by itself: the supervisor aborts it on purpose when the body is done.
                    1 => {
                        let _ = Tracked::new(tokio::spawn(std::future::pending::<()>()));
                    }
                    // Panics; the body reads the panic as a panic, not as an abort.
                    2 => {
                        let task =
                            Tracked::new(tokio::spawn(async { panic!("synthetic task panic") }));
                        assert_eq!(task.wait(PIPE_WAIT).await, Some(TaskEnd::Panicked));
                    }
                    // A finishing task (the shutdown kind: waited for, never aborted) that panics.
                    3 => {
                        TaskSlot::track(
                            tokio::spawn(async { panic!("synthetic shutdown panic") }),
                            false,
                        );
                    }
                    4 => {
                        TaskSlot::track(tokio::spawn(async {}), false);
                    }
                    // A finishing task that never ends is not aborted before the bound.
                    5 => {
                        TaskSlot::track(tokio::spawn(std::future::pending::<()>()), false);
                    }
                    // Cancelled by something that is not the fixture: lost evidence, not an abort on purpose.
                    _ => {
                        let handle = tokio::spawn(std::future::pending::<()>());
                        let outside = handle.abort_handle();
                        // Not abortable by the supervisor, so nothing of the fixture can have cancelled it.
                        TaskSlot::track(handle, false);
                        outside.abort();
                    }
                }
            };
            let bound = if case == 5 {
                Duration::from_millis(150)
            } else {
                SETTLE_WAIT
            };
            let outcome = observe_pipe_cell_within(body, bound).await;
            assert!(
                outcome.panic.is_none(),
                "case {case}: the body did not fail"
            );
            assert_eq!(outcome.ledger, expected, "case {case}: what was read");
            assert_eq!(outcome.settled, clean, "case {case}: settled only if clean");
        }
    }

    /// The thread side of the ledger: a thread that panics is a join result and neither a clean end nor an intentional
    /// one; a thread that ends on its release is clean; a thread that is never released is detached at the bound,
    /// reported as unobserved (and then freed by the test); and the body's own failure stays the propagated first one
    /// next to a thread panic and a task panic. Deterministic: no OS failure.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_reads_every_thread_result() {
        // A thread that panics.
        let outcome = observe_pipe_cell(async {
            scripted(|| panic!("synthetic thread panic"));
        })
        .await;
        assert!(outcome.panic.is_none());
        assert_eq!(
            outcome.ledger,
            Ledger {
                threads_panicked: 1,
                ..Ledger::default()
            },
            "a thread panic is read from its join"
        );
        assert!(!outcome.settled);
        // A thread that ends on its release.
        let outcome = observe_pipe_cell(async {
            let go = Arc::new(AtomicBool::new(false));
            let waiting = go.clone();
            scripted(move || {
                while !waiting.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            register_release(move || go.store(true, Ordering::SeqCst));
        })
        .await;
        assert_eq!(
            outcome.ledger,
            Ledger::default(),
            "released and joined cleanly"
        );
        assert!(outcome.settled);
        // A thread that is never released: detached at the bound, reported, then freed.
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let (waiting, flag) = (stop.clone(), ended.clone());
        let outcome = observe_pipe_cell_within(
            async move {
                scripted(move || {
                    while !waiting.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    flag.store(true, Ordering::SeqCst);
                });
            },
            Duration::from_millis(150),
        )
        .await;
        stop.store(true, Ordering::SeqCst);
        assert_eq!(
            outcome.ledger,
            Ledger {
                threads_unobserved: 1,
                ..Ledger::default()
            },
            "a missing end is not a completion"
        );
        assert!(!outcome.settled);
        let freed = ended.clone();
        pipe_wait("the detached control thread ended", move || {
            freed.load(Ordering::SeqCst)
        })
        .await;
        // The body's own failure stays first, next to a thread panic and a task panic.
        let outcome = observe_pipe_cell(async {
            scripted(|| panic!("synthetic thread panic"));
            TaskSlot::track(
                tokio::spawn(async { panic!("synthetic task panic") }),
                false,
            );
            panic!("synthetic first failure");
        })
        .await;
        let payload = outcome
            .panic
            .as_ref()
            .expect("the body's failure is carried");
        assert_eq!(
            payload_text(payload.as_ref()),
            "synthetic first failure",
            "the first failure is the body's"
        );
        assert_eq!(
            outcome.ledger,
            Ledger {
                threads_panicked: 1,
                tasks_panicked: 1,
                ..Ledger::default()
            },
            "the later failures are reported, not lost"
        );
        assert!(!outcome.settled);
    }

    /// F1. A pipe cell that fails AFTER its scripted recipient really started: the supervisor registered the owner of
    /// the recipient's result before any launch, the cell's own failure is propagated first, the downstream is released
    /// so the recipient ends by itself, and the supervisor reads that as a return (never as an abort). Deterministic: no
    /// OS failure, no external input.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_reads_a_started_recipient_after_a_failed_cell() {
        type Source = Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>;
        let seen: Arc<Mutex<Option<Source>>> = Arc::default();
        let shared = seen.clone();
        let outcome = observe_pipe_cell(async move {
            let (ds, probe) = downstream_revision(Box::new(|m| vec![reply_for(m, 4)]), false);
            own_result(&probe);
            let source = probe.task_source();
            // Registered before the launch: one owner exists and no recipient task does yet.
            assert_eq!(
                ACTORS.with(|a| a.borrow().tasks.len()),
                1,
                "the result owner exists before the launch"
            );
            assert!(
                relock(&source).is_none(),
                "no recipient task exists before the launch"
            );
            let ds = Arc::new(ds);
            let _close = CloseOnDrop(ds.clone());
            warm(&ds).await;
            assert!(
                relock(&source).is_some(),
                "the recipient really started (its task exists)"
            );
            assert_eq!(
                probe.lists.load(Ordering::SeqCst),
                1,
                "the recipient answered the warm-up list"
            );
            *shared.lock().unwrap() = Some(source);
            panic!("synthetic failure after the recipient started");
        })
        .await;
        let payload = outcome
            .panic
            .as_ref()
            .expect("the body's failure is carried");
        assert_eq!(
            payload_text(payload.as_ref()),
            "synthetic failure after the recipient started",
            "the first failure is the body's own"
        );
        assert_eq!(
            outcome.ledger,
            Ledger::default(),
            "the recipient returned by itself after the release; nothing was aborted or lost"
        );
        assert!(outcome.settled, "every actor was observed finished");
        let source = seen.lock().unwrap().clone().expect("the body ran");
        assert!(
            relock(&source).is_none(),
            "the supervisor's slot took the recipient's handle and read its result"
        );
    }

    /// F1. The scripted recipient itself fails (it panics while handling the call). That is a join result the
    /// supervisor reads and reports as a panic, with the downstream released; if the body also fails, the body's own
    /// failure stays the first one. Deterministic: no OS failure.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_reads_a_recipient_that_failed_itself() {
        for body_fails in [false, true] {
            let outcome = observe_pipe_cell(async move {
                let (ds, probe) =
                    downstream_revision(Box::new(|_| panic!("synthetic recipient failure")), false);
                own_result(&probe);
                let source = probe.task_source();
                let ds = Arc::new(ds);
                let _close = CloseOnDrop(ds.clone());
                warm(&ds).await;
                let scope = ds.begin(Instant::now() + Duration::from_secs(5));
                let target = echo_target();
                // The recipient panics on this call and its connection ends; what the call itself returns is not
                // the point of this control.
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    scope.call_tool(&target, echo_params()),
                )
                .await;
                pipe_wait("the recipient task ended", move || {
                    relock(&source)
                        .as_ref()
                        .is_some_and(tokio::task::JoinHandle::is_finished)
                })
                .await;
                if body_fails {
                    panic!("synthetic first failure");
                }
            })
            .await;
            match (&outcome.panic, body_fails) {
                (None, false) => {}
                (Some(payload), true) => assert_eq!(
                    payload_text(payload.as_ref()),
                    "synthetic first failure",
                    "the first failure is the body's"
                ),
                _ => {
                    panic!("body_fails={body_fails}: the body's own result was not carried exactly")
                }
            }
            assert_eq!(
                outcome.ledger,
                Ledger {
                    tasks_panicked: 1,
                    ..Ledger::default()
                },
                "body_fails={body_fails}: the recipient's own panic is read, nothing else"
            );
            assert!(
                !outcome.settled,
                "body_fails={body_fails}: a panicked actor is not a clean settlement"
            );
        }
    }

    /// F1. The late-bound result owner, case by case: never launched, returned, panicked, cancelled by nobody (not an
    /// abort on purpose), never ending inside the bound (reported, then aborted) and already read by its own owner.
    /// Only the first, second and last are clean. Deterministic: no OS failure.
    #[tokio::test]
    async fn controls_b4_pipes_supervisor_reads_a_late_task_result() {
        let cases: [(u8, Ledger, bool); 6] = [
            (0, Ledger::default(), true),
            (1, Ledger::default(), true),
            (
                2,
                Ledger {
                    tasks_panicked: 1,
                    ..Ledger::default()
                },
                false,
            ),
            (
                3,
                Ledger {
                    tasks_unexpected: 1,
                    ..Ledger::default()
                },
                false,
            ),
            (
                4,
                Ledger {
                    tasks_unfinished: 1,
                    ..Ledger::default()
                },
                false,
            ),
            (5, Ledger::default(), true),
        ];
        for (case, expected, clean) in cases {
            let source: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::default();
            let stored = source.clone();
            let body = async move {
                TaskSlot::late(stored.clone(), false);
                match case {
                    // The launch never happens.
                    0 => {}
                    1 => *relock(&stored) = Some(tokio::spawn(async {})),
                    2 => {
                        *relock(&stored) =
                            Some(tokio::spawn(async { panic!("synthetic late task panic") }));
                    }
                    // Cancelled from outside the fixture: lost evidence, never an abort on purpose.
                    3 => {
                        let handle = tokio::spawn(std::future::pending::<()>());
                        let outside = handle.abort_handle();
                        *relock(&stored) = Some(handle);
                        outside.abort();
                    }
                    4 => *relock(&stored) = Some(tokio::spawn(std::future::pending::<()>())),
                    // Its own owner took and read it before the supervisor looked.
                    _ => {
                        *relock(&stored) = Some(tokio::spawn(async {}));
                        let own = relock(&stored).take().expect("the stored task");
                        own.await.expect("read by its own owner");
                    }
                }
            };
            let bound = if case == 4 {
                Duration::from_millis(150)
            } else {
                SETTLE_WAIT
            };
            let outcome = observe_pipe_cell_within(body, bound).await;
            assert!(
                outcome.panic.is_none(),
                "case {case}: the body did not fail"
            );
            assert_eq!(outcome.ledger, expected, "case {case}: what was read");
            assert_eq!(outcome.settled, clean, "case {case}: settled only if clean");
            assert!(
                relock(&source).is_none(),
                "case {case}: nothing is left unread in the launcher's store"
            );
        }
    }

    /// F1. The recipient's own bounded wait: a task that does not settle is aborted and the cell fails, and the aborted
    /// handle is handed back unread, so a supervisor reads a cancellation and never a return. Virtual time, no I/O.
    #[tokio::test(start_paused = true)]
    async fn controls_b4_pipes_recipient_settled_hands_back_an_unread_timeout() {
        let (_launch, probe) = recipient_revision(Box::new(|m| vec![reply_for(m, 4)]), false);
        let source = probe.task_source();
        *relock(&source) = Some(tokio::spawn(std::future::pending::<()>()));
        let waiting = tokio::spawn(probe.settled());
        let joined = waiting.await;
        assert!(
            joined.is_err_and(|e| e.is_panic()),
            "a recipient that does not settle fails the cell"
        );
        let handle = relock(&source)
            .take()
            .expect("the aborted task was handed back unread");
        let end = handle.await;
        assert!(
            end.is_err_and(|e| e.is_cancelled()),
            "the handed-back task reads as cancelled, not as returned"
        );
    }

    // ------------------------------------------------------------------------------------------------------------
    // The scoped pressure observation (docs/changes/m3-pressure-observation) and its closure amendment
    // (docs/changes/m3-pipe-closure). Test-only and supplemental: the two
    // preloaded v2 selectors above stay unchanged ordering controls, and nothing here edits a production path.
    //
    // One dedicated single-worker runtime (the Pool) is built, kept and finally shut down by a lifecycle thread that
    // the supervisor owns from the cell's first line. Only the one target write of the permitted call is routed to it,
    // from inside one synchronous poll of the observer wrapper. While the sample window is open the wrapper never calls
    // the inner adapter, so no second job can exist. The native flag of that one worker is then sampled on the test's own
    // thread. A positive flag alone proves nothing: it counts only with every fact of the vector, and the single
    // verdict rule below refuses everything else.
    //
    // A selector can reach a Candidate at most: every fact that the selector itself observed holds. ESTABLISHED is the
    // verdict of the recorded run set (the capability, unloaded and loaded selectors of one revision), made by the
    // ledger and the independent review; no code here claims it.

    use crate::guard::WRITE_DEADLINE;
    use crate::spawn::testing::{
        Counts, RAW_ABANDONED, RAW_FAILED, RAW_SIGNALED, RAW_TIMEOUT, Sample, Wait, Worker,
        wait_from_raw,
    };
    use std::sync::atomic::AtomicU32;

    /// The lifecycle thread's own absolute serving cap, after which it tears itself down.
    const SERVE_CAP: Duration = Duration::from_secs(60);
    /// The sample tick on the test's own thread.
    const TICK: Duration = Duration::from_millis(2);
    /// The first positive sample must come within this long of the window's opening.
    const FIRST_POSITIVE: Duration = Duration::from_secs(2);
    /// The gate hold cap from the window's opening: the release or close happens before it, or the gate is aborted.
    const HOLD_CAP: Duration = Duration::from_millis(2500);
    /// The scope the permitted call is given, and the least of it that must remain when the window opens.
    const CALL_SCOPE: Duration = Duration::from_secs(30);
    const SCOPE_MARGIN: Duration = Duration::from_secs(15);
    /// The absolute cap of a Gate control job, and the bound within which its plan releases an occupying job.
    const GATE_CAP: Duration = Duration::from_secs(3);
    const PLAN_RELEASE: Duration = Duration::from_millis(1500);
    /// The fixed own line of the capability control.
    const CAPABILITY_LINE: usize = 256;
    const SHARDED_QUEUE: &str = "TOKIO_UNSTABLE_SHARDED_BLOCKING_QUEUE";

    /// The sharded blocking queue changes which worker takes a job, so the cells refuse to start under it.
    fn sharded_queue(value: Option<std::ffi::OsString>) -> bool {
        value.is_some_and(|v| !v.is_empty() && v != "0")
    }

    // ---------------------------------------------------------------- the Pool: ledger, worker identity, route

    /// The only jobs the Pool is ever given. A job that is not one of these cannot exist by construction.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum JobKind {
        /// A fixed job without I/O that returns at once: it starts the one worker.
        Warm,
        /// The routed write of the permitted call. Its start can be shown only by the sample vector.
        Target,
        /// Controls only: a fixed job without I/O that waits for its release flag or its own cap.
        Gate,
        /// Controls only: a bounded blocking read on an own empty pipe.
        Foreign,
        /// Controls only: the one bounded own write of the capability control.
        Capability,
    }

    struct Job {
        kind: JobKind,
        started: AtomicBool,
        finished: AtomicBool,
        /// A control job that ended by its own cap, early, late or without an observed peer disposition: void.
        expired: AtomicBool,
        release: AtomicBool,
        /// The job's own write failed (the reader was gone).
        failed: AtomicBool,
        /// That failure was of kind BrokenPipe, and no other kind.
        broken_pipe: AtomicBool,
        /// When the job's body began; the planned release is bounded from here.
        started_at: Mutex<Option<std::time::Instant>>,
        /// The release found the target's peer endpoint drained or closed already.
        peer_done: AtomicBool,
        /// How the target's peer endpoint looked to the job itself at the instant it gave the worker back (read by the
        /// job's own thread through its witness): the actual order of the endpoint's end and the worker's release.
        freed: Mutex<Option<bool>>,
        witness_fn: Mutex<Option<Box<dyn Fn() -> bool + Send>>>,
    }

    impl Job {
        fn new(kind: JobKind) -> Self {
            Self {
                kind,
                started: AtomicBool::new(false),
                finished: AtomicBool::new(false),
                expired: AtomicBool::new(false),
                release: AtomicBool::new(false),
                failed: AtomicBool::new(false),
                broken_pipe: AtomicBool::new(false),
                started_at: Mutex::new(None),
                peer_done: AtomicBool::new(false),
                freed: Mutex::new(None),
                witness_fn: Mutex::new(None),
            }
        }

        /// What the job's own thread reads of the peer endpoint at the instant it gives the worker back.
        fn witness(&self, seen: impl Fn() -> bool + Send + 'static) {
            *relock(&self.witness_fn) = Some(Box::new(seen));
        }

        /// Called by the job's own thread as it gives the worker back.
        fn free(&self) {
            let seen = relock(&self.witness_fn).as_ref().map(|w| w());
            *relock(&self.freed) = seen;
        }

        /// The plan's release of an occupying control job. Only an observed disposition releases it: the target's peer
        /// endpoint was observed drained or closed first (the caller says so). A release later than the planned bound
        /// from the job's own start voids the control but still happens, because the disposition exists. An unobserved
        /// disposition never releases: the control is void and the job stays held until its own cap or the end of its
        /// pipe. Returns whether the job was released.
        fn plan_release(&self, peer_done: bool) -> bool {
            let in_time = relock(&self.started_at).is_some_and(|at| at.elapsed() <= PLAN_RELEASE);
            if !in_time || !peer_done {
                self.expired.store(true, Ordering::SeqCst);
            }
            self.peer_done.store(peer_done, Ordering::SeqCst);
            if peer_done {
                self.release.store(true, Ordering::SeqCst);
            }
            peer_done
        }
    }

    /// What the start and stop callbacks and the ledger say about the Pool's workers.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Identity {
        /// No worker was started.
        Missing,
        /// Exactly one worker, not stopped.
        #[default]
        One,
        /// A second worker started with none stopped.
        Two,
        /// The one worker stopped.
        Stopped,
        /// A worker stopped and another started.
        Replaced,
    }

    impl Identity {
        /// The refusal this identity stands for; the one worker that is still running has none.
        fn reason(self) -> Option<Reason> {
            match self {
                Identity::One => None,
                Identity::Missing => Some(Reason::NoWorker),
                Identity::Two => Some(Reason::TwoWorkers),
                Identity::Stopped => Some(Reason::WorkerStopped),
                Identity::Replaced => Some(Reason::WorkerReplaced),
            }
        }
    }

    #[derive(Default)]
    struct PoolShared {
        counts: Arc<Counts>,
        /// The retained duplicates, the first being the worker the cell samples; a second start adds to the list.
        workers: Mutex<Vec<Arc<Worker>>>,
        starts: AtomicU32,
        stops: AtomicU32,
        /// A failed or unexpected handle operation or wait. Set once, never cleared: a later success cannot erase it.
        latch: AtomicBool,
        /// A zero-duration wait saw the retained worker exited while sampling.
        stopped_seen: AtomicBool,
        enters: AtomicU32,
        ledger: Mutex<Vec<Arc<Job>>>,
        /// Seam: the start callback behaves as if the duplication failed.
        callback_fails: AtomicBool,
    }

    impl PoolShared {
        fn on_start(&self) {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let captured = if self.callback_fails.load(Ordering::SeqCst) {
                None
            } else {
                Worker::capture(&self.counts)
            };
            match captured {
                Some(worker) => relock(&self.workers).push(Arc::new(worker)),
                None => self.latch.store(true, Ordering::SeqCst),
            }
        }

        fn on_stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }

        fn primary(&self) -> Option<Arc<Worker>> {
            relock(&self.workers).first().cloned()
        }

        fn jobs(&self) -> Vec<Arc<Job>> {
            relock(&self.ledger).clone()
        }

        /// Every native wait goes through here: a failed or unexpected result latches the handle protocol for good,
        /// whoever asked (a sample, an exit, a replacement check) and whatever the caller does with the result.
        fn note_wait(&self, got: Wait) -> Wait {
            if matches!(got, Wait::Failed | Wait::Unexpected) {
                self.latch.store(true, Ordering::SeqCst);
            }
            got
        }

        fn identity(&self) -> Identity {
            let (starts, stops) = (
                self.starts.load(Ordering::SeqCst),
                self.stops.load(Ordering::SeqCst),
            );
            if starts == 0 {
                Identity::Missing
            } else if starts >= 2 {
                if stops >= 1 {
                    Identity::Replaced
                } else {
                    Identity::Two
                }
            } else if stops >= 1 || self.stopped_seen.load(Ordering::SeqCst) {
                Identity::Stopped
            } else {
                Identity::One
            }
        }
    }

    /// The restricted handle that leaves the lifecycle thread: the one synchronous enter of the routed write and the
    /// ledger submissions, and nothing else.
    #[derive(Clone)]
    struct RouteHandle {
        handle: tokio::runtime::Handle,
        shared: Arc<PoolShared>,
    }

    impl RouteHandle {
        /// Runs one poll with the Pool's runtime as the thread's context and drops the guard before returning, so the
        /// guard never crosses an await. The adapter's write job is submitted to the Pool from inside it.
        fn enter<R>(&self, poll: impl FnOnce() -> R) -> R {
            self.shared.enters.fetch_add(1, Ordering::SeqCst);
            relock(&self.shared.ledger).push(Arc::new(Job::new(JobKind::Target)));
            let guard = self.handle.enter();
            let out = poll();
            drop(guard);
            out
        }

        /// Puts a ledger entry in the Pool and submits its fixed body. The entry exists before the job can run.
        fn submit(&self, kind: JobKind, body: impl FnOnce(&Job) + Send + 'static) -> Arc<Job> {
            let job = Arc::new(Job::new(kind));
            relock(&self.shared.ledger).push(job.clone());
            let mine = job.clone();
            drop(self.handle.spawn_blocking(move || {
                *relock(&mine.started_at) = Some(std::time::Instant::now());
                mine.started.store(true, Ordering::SeqCst);
                body(&mine);
                mine.finished.store(true, Ordering::SeqCst);
            }));
            job
        }

        fn warm(&self) -> Arc<Job> {
            self.submit(JobKind::Warm, |_| {})
        }

        /// Holds the worker until its release or its own cap; a job that ended by the cap is expired.
        fn gate_job(&self, cap: Duration) -> Arc<Job> {
            self.submit(JobKind::Gate, move |job| {
                let end = std::time::Instant::now() + cap;
                while !job.release.load(Ordering::SeqCst) {
                    if std::time::Instant::now() >= end {
                        job.expired.store(true, Ordering::SeqCst);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                job.free();
            })
        }

        /// A blocked own read on an own empty pipe; closing that pipe's writing end ends it.
        fn foreign_job(&self, mut reader: std::io::PipeReader) -> Arc<Job> {
            self.submit(JobKind::Foreign, move |job| {
                let mut one = [0u8; 1];
                let _ = reader.read(&mut one);
                job.free();
                if !job.release.load(Ordering::SeqCst) {
                    job.expired.store(true, Ordering::SeqCst);
                }
            })
        }

        /// The capability control's one fixed own write; it drops its writer when it ends.
        fn capability_job(&self, mut writer: std::io::PipeWriter) -> Arc<Job> {
            self.submit(JobKind::Capability, move |job| {
                if let Err(e) = writer.write_all(&[b'c'; CAPABILITY_LINE]) {
                    let closed = e.kind() == io::ErrorKind::BrokenPipe;
                    job.failed.store(true, Ordering::SeqCst);
                    job.broken_pipe.store(closed, Ordering::SeqCst);
                }
            })
        }
    }

    /// Whether the target's peer endpoint is closed or draining: the thread ended, or it took the whole fixed prefill.
    fn peer_gone(peer: &PipePeer) -> bool {
        peer.finished() || peer.prefix_taken.load(Ordering::SeqCst) == PREFILL
    }

    /// The all-exit release of an occupying control job, registered with the supervisor. The callback itself arranges
    /// the disposition of the target's peer endpoint (the close), observes it independently through the probe, and only
    /// then releases the job and the foreign pipe's writing end. An observation that is not made releases nothing: after
    /// the peer bound the control is void and adverse, and the job stays held until its own cap or until the test closes
    /// its own pipe end. It never blocks: the supervisor calls it again on every pass.
    fn hold_release(
        job: Arc<Job>,
        pipe: Arc<Mutex<Option<std::io::PipeWriter>>>,
        arrange: impl Fn() + 'static,
        probe: impl Fn() -> bool + 'static,
    ) -> impl Fn() {
        let first = std::cell::Cell::new(None::<std::time::Instant>);
        move || {
            if job.release.load(Ordering::SeqCst) {
                return;
            }
            let since = first.get().unwrap_or_else(|| {
                let now = std::time::Instant::now();
                first.set(Some(now));
                arrange();
                now
            });
            if probe() {
                job.plan_release(true);
                drop(relock(&pipe).take());
            } else if since.elapsed() >= Bounds::STANDARD.peer {
                job.plan_release(false);
            }
        }
    }

    // ---------------------------------------------------------------- the lifecycle owner

    /// Seams that make one startup or teardown step fail. All default to a real, clean run.
    #[derive(Clone, Copy, Default)]
    struct Inject {
        spawn_fails: bool,
        build_fails: bool,
        build_panics: bool,
        callback_fails: bool,
        sharded: bool,
        /// The lifecycle thread waits before publishing the route until the test opens the barrier (or tears down).
        held_publication: bool,
        /// Replaces the native exit wait of every worker (a failed or unexpected wait).
        exit_wait: Option<Wait>,
    }

    /// The three teardown bounds of R10.
    #[derive(Clone, Copy)]
    struct Bounds {
        peer: Duration,
        shutdown: Duration,
        exit: Duration,
    }

    impl Bounds {
        const STANDARD: Bounds = Bounds {
            peer: Duration::from_millis(500),
            shutdown: Duration::from_secs(2),
            exit: Duration::from_secs(1),
        };
    }

    /// What the lifecycle thread stored as its last act.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    struct LifecycleRecord {
        startup_failed: bool,
        queue_variant: bool,
        shutdown_returned: bool,
        workers: usize,
        /// Workers whose native exit wait said Signaled.
        signaled: usize,
        starts: u32,
        stops: u32,
        /// Control jobs that ended by their own cap, early or late.
        expired: usize,
        latch: bool,
        opened: usize,
        closed: usize,
        /// The peer and prefill actors were observed finished before the runtime's shutdown.
        observed: bool,
    }

    impl LifecycleRecord {
        fn failed_start(queue_variant: bool) -> Self {
            Self {
                startup_failed: true,
                queue_variant,
                observed: true,
                ..Self::default()
            }
        }

        /// The closed count of adverse facts: a normal return with an adverse record is not clean.
        fn unclean(&self) -> usize {
            usize::from(self.startup_failed)
                + (self.workers - self.signaled)
                + usize::from(self.starts != self.stops)
                + usize::from(self.latch)
                + usize::from(self.opened != self.closed)
                + self.expired
                + usize::from(!self.observed)
        }
    }

    /// The signals of the lifecycle thread, behind one mutex and one condition variable.
    #[derive(Default)]
    struct Signals {
        /// The published route; set once by the lifecycle thread.
        route: Option<RouteHandle>,
        /// The publication barrier is open (it is unless the test holds it).
        open: bool,
        teardown: bool,
        /// The owner was dropped or the supervisor released: the thread tears down by itself.
        abandon: bool,
    }

    /// The record that owns the Pool's whole life. It holds no resource itself; the thread it describes owns the runtime.
    struct Lifecycle {
        shared: Arc<PoolShared>,
        signals: Mutex<Signals>,
        wake: std::sync::Condvar,
        /// The runtime's shutdown has begun (set just before the call).
        begun: AtomicBool,
        watched: Mutex<Vec<Box<dyn Fn() -> bool + Send>>>,
        record: Mutex<Option<LifecycleRecord>>,
        thread: OnceLock<Owned>,
    }

    impl Threaded for Lifecycle {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    /// The caller's owning reference to a lifecycle. The registry and the thread hold plain references of their own, so
    /// the drop of this one is a signal that does not depend on the last reference going away.
    struct Owner(Arc<Lifecycle>);

    impl Owner {
        /// A reference that only observes: it never signals when dropped.
        fn observer(&self) -> Arc<Lifecycle> {
            self.0.clone()
        }
    }

    impl std::ops::Deref for Owner {
        type Target = Lifecycle;

        fn deref(&self) -> &Lifecycle {
            &self.0
        }
    }

    impl Drop for Owner {
        fn drop(&mut self) {
            self.0.abandon();
        }
    }

    impl Lifecycle {
        /// The first act of a cell: the record exists and is registered with the supervisor (its release, its thread
        /// slot, its result reader) before any runtime, handle, wrapper, job or launch exists. Only then is the thread
        /// started. A refused thread creation is recorded at once; nothing exists that needs release.
        fn start(inject: Inject, bounds: Bounds, keep_alive: Duration) -> Owner {
            let shared = Arc::new(PoolShared::default());
            shared
                .callback_fails
                .store(inject.callback_fails, Ordering::SeqCst);
            let life = Arc::new(Self {
                shared,
                signals: Mutex::new(Signals {
                    open: !inject.held_publication,
                    ..Signals::default()
                }),
                wake: std::sync::Condvar::new(),
                begun: AtomicBool::new(false),
                watched: Mutex::default(),
                record: Mutex::new(None),
                thread: OnceLock::new(),
            });
            register_lifecycle(life.clone());
            let body = life.clone();
            let started = if inject.spawn_fails {
                Err(io::Error::other("injected thread creation failure"))
            } else {
                Owned::try_spawn(move || run_lifecycle(&body, inject, bounds, keep_alive))
            };
            match started {
                Ok(owned) => {
                    let _ = life.thread.set(owned);
                }
                Err(_) => *relock(&life.record) = Some(LifecycleRecord::failed_start(false)),
            }
            Owner(life)
        }

        /// Changes the signals under the lock and wakes the lifecycle thread after it.
        fn signal(&self, change: impl FnOnce(&mut Signals)) {
            change(&mut relock(&self.signals));
            self.wake.notify_all();
        }

        fn abandon(&self) {
            self.signal(|s| s.abandon = true);
        }

        fn request_teardown(&self) {
            self.signal(|s| s.teardown = true);
        }

        fn open_publication(&self) {
            self.signal(|s| s.open = true);
        }

        /// An actor whose end the teardown observes before the runtime's shutdown (the peer and the prefill).
        fn watch(&self, observed: impl Fn() -> bool + Send + 'static) {
            relock(&self.watched).push(Box::new(observed));
        }

        fn record(&self) -> Option<LifecycleRecord> {
            relock(&self.record).clone()
        }

        /// A missing record counts as one adverse fact.
        fn unclean(&self) -> usize {
            self.record().map_or(1, |r| r.unclean())
        }

        /// The route once the thread published it. None if the thread ended without publishing one (a startup
        /// failure, or a teardown before the barrier opened) or if two seconds passed. It polls in ticks and never
        /// blocks the executor.
        async fn published(&self) -> Option<RouteHandle> {
            let end = std::time::Instant::now() + FIRST_POSITIVE;
            loop {
                if let Some(route) = relock(&self.signals).route.clone() {
                    return Some(route);
                }
                if self.record().is_some() || std::time::Instant::now() >= end {
                    return None;
                }
                tokio::time::sleep(TICK).await;
            }
        }

        /// The record once the thread finished (it stores it as its last act); None if it did not within the bound.
        async fn settled(&self, bound: Duration) -> Option<LifecycleRecord> {
            let end = std::time::Instant::now() + bound;
            while !self.finished() {
                if std::time::Instant::now() >= end {
                    return None;
                }
                tokio::time::sleep(TICK).await;
            }
            self.record()
        }
    }

    fn build_pool(
        shared: &Arc<PoolShared>,
        inject: Inject,
        keep_alive: Duration,
    ) -> io::Result<tokio::runtime::Runtime> {
        if inject.build_fails {
            return Err(io::Error::other("injected runtime build failure"));
        }
        assert!(!inject.build_panics, "injected startup panic");
        let (started, stopped) = (shared.clone(), shared.clone());
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .thread_keep_alive(keep_alive)
            .on_thread_start(move || started.on_start())
            .on_thread_stop(move || stopped.on_stop())
            .build()
    }

    /// The result of one worker's native exit wait: only Signaled is an exit. Timeout is an unconfirmed exit, and a
    /// failed or unexpected wait latches the handle protocol; no other source ever stands in for it.
    fn exit_outcome(shared: &PoolShared, got: Wait) -> bool {
        shared.note_wait(got) == Wait::Signaled
    }

    /// Waits on the signals until they change or the instant passes.
    fn pause<'a>(
        wake: &std::sync::Condvar,
        state: std::sync::MutexGuard<'a, Signals>,
        until: std::time::Instant,
    ) -> std::sync::MutexGuard<'a, Signals> {
        let left = until.saturating_duration_since(std::time::Instant::now());
        wake.wait_timeout(state, left)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
    }

    /// The lifecycle thread: a plain OS thread outside any runtime context that owns the runtime for its whole life.
    /// It serves until a teardown command, abandon or its own cap, then tears down on the same thread: the peer and
    /// prefill observed, the runtime's shutdown (never evidence of exit), the native exit wait of every worker, the
    /// handle accounting, and last the record.
    fn run_lifecycle(life: &Lifecycle, inject: Inject, bounds: Bounds, keep_alive: Duration) {
        let shared = &life.shared;
        if inject.sharded || sharded_queue(std::env::var_os(SHARDED_QUEUE)) {
            *relock(&life.record) = Some(LifecycleRecord::failed_start(true));
            return;
        }
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_pool(shared, inject, keep_alive)
        }));
        let Ok(Ok(runtime)) = built else {
            *relock(&life.record) = Some(LifecycleRecord::failed_start(false));
            return;
        };
        let serving = std::time::Instant::now() + SERVE_CAP;
        {
            let mut state = relock(&life.signals);
            // The barrier, then the publication of the restricted route, then serving until a stop signal or the cap.
            while !(state.open || state.teardown || state.abandon)
                && std::time::Instant::now() < serving
            {
                state = pause(&life.wake, state, serving);
            }
            if state.open {
                state.route = Some(RouteHandle {
                    handle: runtime.handle().clone(),
                    shared: shared.clone(),
                });
            }
            while !(state.teardown || state.abandon) && std::time::Instant::now() < serving {
                state = pause(&life.wake, state, serving);
            }
        }
        // The actors have no signal of their own to wait on, so they are observed in ticks within the bound.
        let observed_all = || relock(&life.watched).iter().all(|seen| seen());
        let waiting = std::time::Instant::now() + bounds.peer;
        while !observed_all() && std::time::Instant::now() < waiting {
            std::thread::sleep(Duration::from_millis(1));
        }
        let observed = observed_all();
        life.begun.store(true, Ordering::SeqCst);
        runtime.shutdown_timeout(bounds.shutdown);
        let workers = std::mem::take(&mut *relock(&shared.workers));
        let exit_ms = u32::try_from(bounds.exit.as_millis()).unwrap_or(u32::MAX - 1);
        let mut signaled = 0;
        for worker in &workers {
            let got = inject.exit_wait.unwrap_or_else(|| worker.wait(exit_ms));
            signaled += usize::from(exit_outcome(shared, got));
        }
        let count = workers.len();
        drop(workers);
        let record = LifecycleRecord {
            startup_failed: false,
            queue_variant: false,
            shutdown_returned: true,
            workers: count,
            signaled,
            starts: shared.starts.load(Ordering::SeqCst),
            stops: shared.stops.load(Ordering::SeqCst),
            expired: shared
                .jobs()
                .iter()
                .filter(|j| j.expired.load(Ordering::SeqCst))
                .count(),
            latch: shared.latch.load(Ordering::SeqCst),
            opened: shared.counts.opened(),
            closed: shared.counts.closed(),
            observed,
        };
        *relock(&life.record) = Some(record);
    }

    // ---------------------------------------------------------------- the single verdict rule

    /// Why a cell is not a candidate. Each reason is produced by some row of the controls.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Reason {
        QueueVariant,
        StartupFailed,
        HandleProtocol,
        SimulatedSource,
        RouteNotEntered,
        NotTheTargetLine,
        NoWorker,
        TwoWorkers,
        WorkerStopped,
        WorkerReplaced,
        ControlExpired,
        UnaccountedJob,
        ForeignIo,
        SampleError,
        NoPositiveSample,
        CapabilityMissing,
        ContrastMissing,
        DeadlineBeforeRelease,
        TerminalMismatch,
        StaleFlag,
        TeardownUnclean,
    }

    impl Reason {
        /// The observer refused an observation that a naive flag oracle would accept; every other reason is evidence missing.
        fn refuses(self) -> bool {
            matches!(
                self,
                Reason::SimulatedSource
                    | Reason::TwoWorkers
                    | Reason::WorkerStopped
                    | Reason::WorkerReplaced
                    | Reason::UnaccountedJob
                    | Reason::ForeignIo
            )
        }
    }

    /// What one selector can say. A Candidate is every fact the selector itself observed holding; ESTABLISHED is the
    /// verdict of the recorded run set and belongs to the ledger and the review, so no code here produces it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Ruling {
        Candidate,
        Rejected(Reason),
        Blocked(Reason),
    }

    impl Ruling {
        /// The ruling a first reason stands for.
        fn of(why: Reason) -> Self {
            if why.refuses() {
                Ruling::Rejected(why)
            } else {
                Ruling::Blocked(why)
            }
        }
    }

    /// What a cell must show besides the absence of every problem. Each needs its own observation.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Role {
        /// A loaded cell: a span of two valid native positives.
        Loaded,
        /// The loaded shapes of the capability control: the same span, named as the capability when it is missing.
        Capability,
        /// An unloaded window: valid negatives and no positive at all (the contrast).
        Quiet,
    }

    /// The problems of one cell, each true when it holds. There is no affirmative field: what a cell must show is
    /// read from its [Sampled] record, whose positives only the native probe can make.
    #[derive(Clone, Copy, Debug)]
    struct Facts {
        queue_variant: bool,
        startup_failed: bool,
        latch: bool,
        simulated: bool,
        route_pending: bool,
        not_target: bool,
        identity: Identity,
        expired: bool,
        unaccounted: bool,
        foreign: bool,
        sample_error: bool,
        deadline: bool,
        terminal_mismatch: bool,
        stale: bool,
        unclean: bool,
    }

    impl Facts {
        /// No problem observed. It is not a verdict: with no evidence the rule still refuses it.
        const NO_PROBLEM: Facts = Facts {
            queue_variant: false,
            startup_failed: false,
            latch: false,
            simulated: false,
            route_pending: false,
            not_target: false,
            identity: Identity::One,
            expired: false,
            unaccounted: false,
            foreign: false,
            sample_error: false,
            deadline: false,
            terminal_mismatch: false,
            stale: false,
            unclean: false,
        };
    }

    /// The first reason that applies, in the fixed order of the rule.
    fn first_reason(f: &Facts, role: Role, sampled: &Sampled) -> Option<Reason> {
        // A passed cap, a late action or a missed scope margin is a deadline, in every role; otherwise the evidence the
        // role needs must be there.
        let late = f.deadline || sampled.deadline;
        let missing = match role {
            Role::Loaded => (!sampled.spanned() && !late).then_some(Reason::NoPositiveSample),
            Role::Capability => (!sampled.spanned() && !late).then_some(Reason::CapabilityMissing),
            Role::Quiet => (!sampled.quiet() && !late).then_some(Reason::ContrastMissing),
        };
        [
            f.queue_variant.then_some(Reason::QueueVariant),
            f.startup_failed.then_some(Reason::StartupFailed),
            f.latch.then_some(Reason::HandleProtocol),
            f.simulated.then_some(Reason::SimulatedSource),
            f.route_pending.then_some(Reason::RouteNotEntered),
            f.not_target.then_some(Reason::NotTheTargetLine),
            f.identity.reason(),
            f.expired.then_some(Reason::ControlExpired),
            f.unaccounted.then_some(Reason::UnaccountedJob),
            f.foreign.then_some(Reason::ForeignIo),
            f.sample_error.then_some(Reason::SampleError),
            missing,
            late.then_some(Reason::DeadlineBeforeRelease),
            f.terminal_mismatch.then_some(Reason::TerminalMismatch),
            f.stale.then_some(Reason::StaleFlag),
            f.unclean.then_some(Reason::TeardownUnclean),
        ]
        .into_iter()
        .flatten()
        .next()
    }

    /// The one rule: the first reason that applies, in this fixed order, is the reported one; later facts never
    /// replace it. A positive taken while any reason before the sample facts applies is an invalid positive and never
    /// evidence. Only a window with its evidence and no problem is a candidate, and only a record with a native look
    /// behind it and no scripted one is evidence: any other record is refused as a simulated source, however favourable.
    fn rule(f: &Facts, role: Role, sampled: &Sampled) -> Ruling {
        match first_reason(f, role, sampled) {
            None if !sampled.native() => Ruling::Rejected(Reason::SimulatedSource),
            None => Ruling::Candidate,
            Some(why) => Ruling::of(why),
        }
    }

    /// A failed or stopped native wait names its reason; only Timeout reads a live worker.
    fn observe_wait(shared: &PoolShared, wait: Wait) -> Option<Reason> {
        match shared.note_wait(wait) {
            Wait::Timeout => None,
            Wait::Signaled => {
                shared.stopped_seen.store(true, Ordering::SeqCst);
                Some(Reason::WorkerStopped)
            }
            Wait::Failed | Wait::Unexpected => Some(Reason::HandleProtocol),
        }
    }

    /// What the ledger shows against the one positive shape: Warm finished, then the one expected job. A Foreign entry
    /// is not an unaccounted job; it is named apart.
    fn ledger_reason(jobs: &[Arc<Job>], expected: JobKind) -> Option<Reason> {
        if jobs.iter().any(|j| j.expired.load(Ordering::SeqCst)) {
            return Some(Reason::ControlExpired);
        }
        let kinds: Vec<JobKind> = jobs
            .iter()
            .map(|j| j.kind)
            .filter(|k| *k != JobKind::Foreign)
            .collect();
        let warm_done = jobs
            .first()
            .is_some_and(|j| j.kind == JobKind::Warm && j.finished.load(Ordering::SeqCst));
        if kinds != [JobKind::Warm, expected] || !warm_done {
            return Some(Reason::UnaccountedJob);
        }
        jobs.iter()
            .any(|j| j.kind == JobKind::Foreign)
            .then_some(Reason::ForeignIo)
    }

    /// The problems the Pool's own record and the cell's samples show.
    fn pool_facts(
        shared: &PoolShared,
        sampled: &Sampled,
        expected: JobKind,
        terminal_ok: Option<bool>,
    ) -> Facts {
        let ledger = ledger_reason(&shared.jobs(), expected);
        Facts {
            latch: shared.latch.load(Ordering::SeqCst),
            simulated: sampled.simulated,
            identity: shared.identity(),
            expired: ledger == Some(Reason::ControlExpired),
            unaccounted: ledger == Some(Reason::UnaccountedJob),
            foreign: ledger == Some(Reason::ForeignIo),
            sample_error: sampled.sample_error,
            deadline: sampled.deadline,
            // A required terminal fact is the independent checks and a live sample after the end. A live positive is
            // the stale flag, not a missing sample: it stays distinct, so the stale reason can be reported.
            terminal_mismatch: terminal_ok
                .is_some_and(|ok| !ok || sampled.terminal == Terminal::Untaken),
            stale: sampled.terminal == Terminal::Positive,
            // A close or disposition that was not observed is an unobserved actor.
            unclean: sampled.unobserved,
            ..Facts::NO_PROBLEM
        }
    }

    /// Adds what the observer gate recorded: the route, the target line and the scope margin at the window's opening.
    fn with_gate(mut facts: Facts, gate: &Mutex<GateState>) -> Facts {
        let g = relock(gate);
        facts.route_pending = g.route_pending;
        facts.not_target = g.not_target;
        // A margin missed at the opening, or a first release after the original hold cap, is a deadline.
        facts.deadline |= g.margin_missed || g.late_release;
        facts
    }

    /// Adds what the lifecycle thread's own record shows; a missing record is an adverse fact.
    fn apply_record(facts: &mut Facts, record: Option<&LifecycleRecord>) {
        facts.startup_failed |= record.is_some_and(|r| r.startup_failed);
        facts.queue_variant |= record.is_some_and(|r| r.queue_variant);
        facts.latch |= record.is_some_and(|r| r.latch);
        facts.unclean |= record.is_none_or(|r| r.unclean() > 0);
    }

    // ---------------------------------------------------------------- the sample window

    /// The fact vector around one sample: the first reason that applies to it, whether every other fact holds, and the
    /// raw numbers, so that a sample counts only if the vector is identical immediately before and after it.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Vector {
        reason: Option<Reason>,
        counts: bool,
        parts: Vec<usize>,
    }

    /// One query of the retained worker with the zero-duration waits taken immediately before and after it, and
    /// whether the worker was read live both times. The source of every sample: the native worker, or a typed script.
    struct Looker {
        shared: Arc<PoolShared>,
        query: Box<dyn Fn() -> Sample>,
        wait: Box<dyn Fn(u32) -> Wait>,
        /// The source is the native worker and its native waits. A typed script is never one.
        native: bool,
    }

    struct Looked {
        sample: Sample,
        live: bool,
        native: bool,
    }

    impl Looker {
        /// None if the Pool holds no retained worker handle: the handle protocol failed or it was closed already.
        fn native(shared: &Arc<PoolShared>) -> Option<Self> {
            let worker = shared.primary()?;
            let waiter = worker.clone();
            Some(Self {
                shared: shared.clone(),
                query: Box::new(move || worker.sample()),
                wait: Box::new(move |millis| waiter.wait(millis)),
                native: true,
            })
        }

        fn look(&self) -> Looked {
            let before = observe_wait(&self.shared, (self.wait)(0)).is_none();
            let sample = (self.query)();
            let after = observe_wait(&self.shared, (self.wait)(0)).is_none();
            Looked {
                sample,
                live: before && after,
                native: self.native,
            }
        }
    }

    /// How the sample after the terminal action went. Only a live, valid negative counts as one.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Terminal {
        #[default]
        Untaken,
        Negative,
        Positive,
    }

    /// What a sample loop saw. The offsets are from the window's opening, which the gate recorded in the one
    /// synchronous poll that handed the target off; no clock is ever restarted.
    #[derive(Default)]
    struct Sampled {
        first: Option<Duration>,
        last: Option<Duration>,
        positives: usize,
        negatives: usize,
        /// The first reason a positive was taken under: it is recorded and never evidence.
        invalid_positive: Option<Reason>,
        sample_error: bool,
        simulated: bool,
        /// A valid negative after the first positive: the flag did not hold across the window.
        broken: bool,
        /// No valid positive within the first-positive bound.
        late_first: bool,
        /// The hold cap, the scope margin or the release time was missed.
        deadline: bool,
        /// Samples whose vector changed around them, that were not live, or that ended after the window.
        discarded: usize,
        terminal: Terminal,
        /// Looks taken at the native worker. Evidence needs at least one, and none from a script.
        native_looks: usize,
        /// A look came from a typed script: the record is never evidence.
        synthetic: bool,
        /// The close or disposition of the target's peer endpoint was not observed where the plan needed it.
        unobserved: bool,
    }

    /// No offset, count or time is shown: only closed facts.
    impl std::fmt::Debug for Sampled {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Sampled")
                .field("spanned", &self.spanned())
                .field("quiet", &self.quiet())
                .field("any_positive", &(self.positives > 0))
                .field("invalid_positive", &self.invalid_positive)
                .field("sample_error", &self.sample_error)
                .field("simulated", &self.simulated)
                .field("broken", &self.broken)
                .field("late_first", &self.late_first)
                .field("deadline", &self.deadline)
                .field("terminal", &self.terminal)
                .field("native", &self.native())
                .field("synthetic", &self.synthetic)
                .field("unobserved", &self.unobserved)
                .finish()
        }
    }

    impl Sampled {
        /// An API failure, a simulated source and the provenance of the look are recorded before any eligibility check,
        /// so no later favourable sample and no discarded vector can hide them.
        fn note(&mut self, looked: &Looked) {
            if looked.native {
                self.native_looks += 1;
            } else {
                self.synthetic = true;
            }
            match looked.sample {
                Sample::Error => self.sample_error = true,
                Sample::Simulated => self.simulated = true,
                Sample::Positive(_) | Sample::Negative => {}
            }
        }

        /// Whether the record stands on native looks alone.
        fn native(&self) -> bool {
            self.native_looks > 0 && !self.synthetic
        }

        fn take(&mut self, at: Duration, sample: Sample, reason: Option<Reason>) {
            match sample {
                Sample::Error | Sample::Simulated => {}
                Sample::Positive(_) => match reason {
                    Some(why) => {
                        self.invalid_positive.get_or_insert(why);
                    }
                    None if self.first.is_none() && at > FIRST_POSITIVE => self.late_first = true,
                    None => {
                        self.first.get_or_insert(at);
                        self.last = Some(at);
                        self.positives += 1;
                    }
                },
                Sample::Negative => {
                    if reason.is_none() {
                        self.negatives += 1;
                        self.broken |= self.first.is_some();
                    }
                }
            }
        }

        /// The release or close action is taken now: a window not finished by the hold cap earns no credit.
        fn acted(&mut self, open: std::time::Instant) {
            if open.elapsed() > HOLD_CAP {
                self.deadline = true;
            }
        }

        /// The sample after the terminal action: a live negative is the required one, a live positive is stale, and
        /// anything else (a failed query, a worker not read live) is no terminal sample at all.
        fn end(&mut self, looked: Looked) {
            self.note(&looked);
            self.terminal = match looked.sample {
                Sample::Negative if looked.live => Terminal::Negative,
                Sample::Positive(_) if looked.live => Terminal::Positive,
                _ => Terminal::Untaken,
            };
        }

        /// Two valid positives at least [STALL] apart with no valid negative between them, all inside the caps. No wait
        /// is evidence.
        fn spanned(&self) -> bool {
            !self.broken
                && !self.deadline
                && !self.late_first
                && !self.sample_error
                && !self.simulated
                && !self.synthetic
                && self
                    .first
                    .zip(self.last)
                    .is_some_and(|(first, last)| last.saturating_sub(first) >= STALL)
        }

        /// Valid negatives and no positive of any kind: the unloaded contrast.
        fn quiet(&self) -> bool {
            self.positives == 0
                && self.invalid_positive.is_none()
                && self.negatives > 0
                && !self.sample_error
                && !self.simulated
                && !self.synthetic
        }

        fn done(&self) -> bool {
            self.spanned()
                || self.sample_error
                || self.simulated
                || self.broken
                || self.late_first
                || self.deadline
        }
    }

    /// One sample step on the window's clock: the vector before, the query with its waits, the vector after. The
    /// query's outcome is noted first; a sample counts only if the worker was live, the vector held and it ended
    /// inside the limit. The offset is taken after the query returned, so a slow query is never credited.
    fn observe_step(
        out: &mut Sampled,
        looker: &Looker,
        vector: &dyn Fn() -> Vector,
        open: std::time::Instant,
        limit: Duration,
    ) {
        let before = vector();
        let looked = looker.look();
        let at = open.elapsed();
        out.note(&looked);
        if at > limit || !looked.live || !before.counts || before != vector() {
            out.discarded += 1;
            return;
        }
        out.take(at, looked.sample, before.reason);
    }

    /// The loaded sample loop on the test's own thread: the first valid positive within two seconds of the window's
    /// opening, then the last one at least [STALL] later, with the gate's hold cap above both. It returns at once after
    /// the last positive, so the caller acts with no await between.
    async fn sample_loaded(
        looker: &Looker,
        vector: &dyn Fn() -> Vector,
        open: std::time::Instant,
    ) -> Sampled {
        let mut out = Sampled::default();
        while !out.done() {
            tokio::time::sleep(TICK).await;
            let waited = open.elapsed();
            if waited > HOLD_CAP {
                out.deadline = true;
                break;
            }
            if out.first.is_none() && waited > FIRST_POSITIVE {
                out.late_first = true;
                break;
            }
            observe_step(&mut out, looker, vector, open, HOLD_CAP);
        }
        out
    }

    /// A fixed window of samples from the window's opening (the unloaded control and the queued controls). A sample
    /// that ends after the window proves nothing about it.
    async fn sample_for(
        looker: &Looker,
        vector: &dyn Fn() -> Vector,
        open: std::time::Instant,
        window: Duration,
    ) -> Sampled {
        let mut out = Sampled::default();
        while open.elapsed() < window && !out.sample_error && !out.simulated {
            tokio::time::sleep(TICK).await;
            observe_step(&mut out, looker, vector, open, window);
        }
        out
    }

    /// Three consecutive live negative samples, 2 ms apart, before the load: anything else is the typed refusal.
    async fn baseline(looker: &Looker) -> Result<(), Reason> {
        for _ in 0..3 {
            tokio::time::sleep(TICK).await;
            let looked = looker.look();
            match looked.sample {
                _ if !looked.live => {
                    return Err(looker
                        .shared
                        .identity()
                        .reason()
                        .unwrap_or(Reason::HandleProtocol));
                }
                Sample::Negative if !looked.native => return Err(Reason::SimulatedSource),
                Sample::Negative => {}
                Sample::Error => return Err(Reason::SampleError),
                Sample::Simulated => return Err(Reason::SimulatedSource),
                Sample::Positive(_) => return Err(Reason::StaleFlag),
            }
        }
        Ok(())
    }

    /// Waits (bounded) for an independent observation; false if it was not made. Never a sleep standing in for one.
    async fn observed_within(bound: Duration, cond: impl Fn() -> bool) -> bool {
        let end = std::time::Instant::now() + bound;
        while !cond() {
            if std::time::Instant::now() >= end {
                return false;
            }
            tokio::time::sleep(TICK).await;
        }
        true
    }

    // ---------------------------------------------------------------- the observer wrapper and its gate

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum GatePhase {
        /// Everything passes through to the inner adapter.
        #[default]
        Pass,
        /// The next nonempty write poll is the target.
        Armed,
        /// The sample window: no poll reaches the inner adapter.
        Window,
        Released,
    }

    /// How the first flush result of the target line ended, as a closed category (C1).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FlushKind {
        /// The adapter completed the write and its flush.
        Completed,
        /// The actual target's own deferred I/O error, of Rust kind BrokenPipe.
        BrokenPipe,
        /// Any other error: it can never stand in for the closed pipe.
        Other,
    }

    /// The first flush result that reached the inner adapter after the handoff, as the wrapper saw it, with the
    /// adapter's own counts at that instant: C1 is judged on this record, before any later cleanup can add to it.
    #[derive(Clone)]
    struct FlushEnd {
        at: std::time::Instant,
        kind: FlushKind,
        tally: Tally,
        /// Shutdown polls that returned from the inner adapter between the handoff and this result.
        shutdowns: u32,
    }

    #[derive(Default)]
    struct GateState {
        phase: GatePhase,
        /// One waker per method: write, flush, shutdown.
        wakers: [Option<Waker>; 3],
        /// The pendings this gate inserted, per method. They are never pressure evidence.
        inserted: [u32; 3],
        /// The accepted count of the one routed write, if it returned ready with the whole line.
        handoff: Option<usize>,
        /// When the one synchronous poll that handed the target off returned: the origin of every window deadline.
        opened: Option<std::time::Instant>,
        /// When the call's scope ends, and whether less than the margin of it remained at the window's opening.
        scope_end: Option<std::time::Instant>,
        margin_missed: bool,
        route_pending: bool,
        not_target: bool,
        aborted: bool,
        dropped: bool,
        /// When the gate was first released (an abort included), read under the lock: the first instant is kept.
        released_at: Option<std::time::Instant>,
        /// The first release came after the original hold cap from the opening: it is an abort, never a success.
        late_release: bool,
        /// Shutdown polls that returned from the inner adapter after the handoff.
        shutdowns: u32,
        /// The first flush result after the handoff: the target line's own, once [eligible] accepts it.
        flushed: Option<FlushEnd>,
    }

    impl GateState {
        /// The one place a release is recorded. The first instant is retained; a release later than the exact hold cap
        /// after the recorded opening is late, and a late release is classified as an abort.
        fn record_release(&mut self, now: std::time::Instant, abort: bool) {
            self.phase = GatePhase::Released;
            let first = *self.released_at.get_or_insert(now);
            self.late_release |= self
                .opened
                .is_some_and(|open| first.saturating_duration_since(open) > HOLD_CAP);
            self.aborted |= abort || self.late_release;
        }
    }

    fn arm_gate(gate: &Mutex<GateState>, scope_end: std::time::Instant) {
        let mut state = relock(gate);
        if state.phase == GatePhase::Pass {
            state.phase = GatePhase::Armed;
            state.scope_end = Some(scope_end);
        }
    }

    /// Opens the gate. The wakers are taken under the lock and woken after it, so none is lost and none woken twice.
    fn release_gate(gate: &Mutex<GateState>, abort: bool) {
        let wakers: Vec<Waker> = {
            let mut state = relock(gate);
            state.record_release(std::time::Instant::now(), abort);
            state.wakers.iter_mut().filter_map(Option::take).collect()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    /// The origin of the window, once the target was handed off; None if no window ever opened.
    fn window_open(gate: &Mutex<GateState>) -> Option<std::time::Instant> {
        relock(gate).opened
    }

    /// One complete LF-terminated line whose JSON is a tools/call of the given name and arguments.
    fn call_line(name: &str, arguments: Value) -> Vec<u8> {
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}}))
        .expect("a JSON line");
        line.push(b'\n');
        line
    }

    /// One complete LF-terminated line whose JSON is the unchanged permitted echo call.
    fn is_target_line(buf: &[u8]) -> bool {
        let Some((last, line)) = buf.split_last() else {
            return false;
        };
        if *last != b'\n' || line.contains(&b'\n') {
            return false;
        }
        serde_json::from_slice::<Value>(line).is_ok_and(|m| {
            m["method"] == "tools/call"
                && m["params"]["name"] == "echo"
                && m["params"]["arguments"] == json!({"message": "synthetic"})
        })
    }

    /// The counting wrapper behind a gate. Only the first nonempty write poll after arming is routed to the Pool, inside
    /// one synchronous enter; from the return of that poll until the release no poll reaches the inner adapter, so a
    /// write that has been handed off can never be advanced or followed by a second job.
    struct Observed {
        inner: Counting,
        gate: Arc<Mutex<GateState>>,
        route: RouteHandle,
    }

    impl Observed {
        /// Whether the window holds this poll: it then stores its waker and reports a pending of the gate's own.
        fn hold(&self, cx: &mut Context<'_>, slot: usize) -> bool {
            let mut state = relock(&self.gate);
            if state.phase != GatePhase::Window {
                return false;
            }
            state.inserted[slot] += 1;
            state.wakers[slot] = Some(cx.waker().clone());
            true
        }

        /// Keeps the first flush result after the handoff (C1) with the adapter's counts at that instant. The result
        /// itself is passed on unchanged by the caller and no poll is added.
        fn note_flush(&self, result: &io::Result<()>) {
            let at = std::time::Instant::now();
            let tally = relock(&self.inner.tally).clone();
            let mut state = relock(&self.gate);
            if state.handoff.is_none() || state.flushed.is_some() {
                return;
            }
            let kind = match result {
                Ok(()) => FlushKind::Completed,
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => FlushKind::BrokenPipe,
                Err(_) => FlushKind::Other,
            };
            let shutdowns = state.shutdowns;
            state.flushed = Some(FlushEnd {
                at,
                kind,
                tally,
                shutdowns,
            });
        }
    }

    impl AsyncWrite for Observed {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if self.hold(cx, 0) {
                return Poll::Pending;
            }
            let routed = {
                let mut state = relock(&self.gate);
                if state.phase == GatePhase::Armed && !buf.is_empty() {
                    let target = is_target_line(buf);
                    if !target {
                        state.not_target = true;
                        state.phase = GatePhase::Pass;
                    }
                    target
                } else {
                    false
                }
            };
            let this = &mut *self;
            if !routed {
                return Pin::new(&mut this.inner).poll_write(cx, buf);
            }
            let ready = this
                .route
                .enter(|| Pin::new(&mut this.inner).poll_write(cx, buf));
            let now = std::time::Instant::now();
            let mut state = relock(&this.gate);
            match &ready {
                Poll::Ready(Ok(n)) if *n == buf.len() => {
                    state.handoff = Some(*n);
                    state.opened = Some(now);
                    state.margin_missed = state
                        .scope_end
                        .is_none_or(|end| end.saturating_duration_since(now) < SCOPE_MARGIN);
                    state.phase = GatePhase::Window;
                }
                _ => {
                    state.route_pending = true;
                    state.phase = GatePhase::Pass;
                }
            }
            ready
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.hold(cx, 1) {
                return Poll::Pending;
            }
            let ready = Pin::new(&mut self.inner).poll_flush(cx);
            if let Poll::Ready(result) = &ready {
                self.note_flush(result);
            }
            ready
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.hold(cx, 2) {
                return Poll::Pending;
            }
            let ready = Pin::new(&mut self.inner).poll_shutdown(cx);
            if ready.is_ready() {
                let mut state = relock(&self.gate);
                if state.handoff.is_some() {
                    state.shutdowns += 1;
                }
            }
            ready
        }
    }

    impl Drop for Observed {
        fn drop(&mut self) {
            // Not a poll: it is allowed on the abort path and only recorded.
            relock(&self.gate).dropped = true;
        }
    }

    /// As [pipe_recipient_prefilled], with the production wrapper behind the observer gate, and the prefill optional.
    /// The wrapper, the adapter and the peer are the same; only the gate, the one routed poll and a passive record of
    /// the first flush and shutdown results are added (the inner results pass through unchanged).
    fn pipe_recipient_observed(
        peer: Arc<PipePeer>,
        tally: Arc<Mutex<Tally>>,
        launches: Arc<AtomicUsize>,
        prefill: Option<Arc<Prefill>>,
        gate: Arc<Mutex<GateState>>,
        route: RouteHandle,
    ) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            launches.fetch_add(1, Ordering::SeqCst);
            let (to_peer_r, to_peer_w) = std::io::pipe()?;
            let (from_peer_r, from_peer_w) = std::io::pipe()?;
            if let Some(prefill) = &prefill {
                prefill.offer(to_peer_w.try_clone()?);
            }
            let (stdin, stdout) = crate::spawn::wrap_real(
                OwnedHandle::from(to_peer_w),
                OwnedHandle::from(from_peer_r),
            )?;
            let state = peer.clone();
            let owned = Owned::spawn(move || {
                let end = state.serve(to_peer_r, from_peer_w);
                *state.end.lock().unwrap() = Some(end);
            });
            let _ = peer.thread.set(owned);
            Ok::<Pipes, io::Error>((
                Box::new(stdout),
                Box::new(Observed {
                    inner: Counting {
                        inner: stdin,
                        tally: tally.clone(),
                    },
                    gate: gate.clone(),
                    route: route.clone(),
                }),
            ))
        }))
    }

    // ---------------------------------------------------------------- the closed-reader order device (closed-order)

    /// The arm of one routed write: set only after the earlier handoffs' flushes were observed complete. The first
    /// non-empty write poll after it is the target; the counts of that one poll are kept for the pre-closure facts.
    #[derive(Default)]
    struct Arm {
        armed: AtomicBool,
        offered: AtomicUsize,
        taken: AtomicUsize,
    }

    /// The passive routing wrapper of a closed variant over the unchanged adapter: only the armed poll runs inside one
    /// `route.enter`, so its write job lands on the Pool behind the gate. Every other poll passes through unchanged,
    /// with no inserted pending, hold or extra poll.
    struct Routed<W> {
        inner: W,
        arm: Arc<Arm>,
        route: RouteHandle,
    }

    impl<W: AsyncWrite + Unpin> AsyncWrite for Routed<W> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let this = &mut *self;
            if buf.is_empty() || !this.arm.armed.swap(false, Ordering::SeqCst) {
                return Pin::new(&mut this.inner).poll_write(cx, buf);
            }
            this.arm.offered.store(buf.len(), Ordering::SeqCst);
            let ready = this
                .route
                .enter(|| Pin::new(&mut this.inner).poll_write(cx, buf));
            if let Poll::Ready(Ok(n)) = &ready {
                this.arm.taken.store(*n, Ordering::SeqCst);
            }
            ready
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    /// The Pool, route and gate of one closed variant (only the closed variants of the four held closure controls
    /// have one): the target's one write is queued behind a held worker, and the reader's closure is observed before
    /// the worker is given back, so the write executes only after a verified closure.
    struct Closed {
        life: Owner,
        route: RouteHandle,
        arm: Arc<Arm>,
        /// The adapter's counts when the target was armed.
        base: Tally,
        gate: Option<Arc<Job>>,
    }

    impl Closed {
        /// The lifecycle owner first (registered with the supervisor), then the published route and the finished warm
        /// job. A variant that is not closed gets None and runs as before.
        async fn start(on: bool) -> Option<Self> {
            if !on {
                return None;
            }
            let life =
                Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
            let route = life.published().await.expect("the Pool started");
            let warmed = route.warm();
            pipe_wait("the Pool's warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            Some(Self {
                life,
                route,
                arm: Arc::default(),
                base: Tally::default(),
                gate: None,
            })
        }

        fn wrap<W>(&self, inner: W) -> Routed<W> {
            Routed {
                inner,
                arm: self.arm.clone(),
                route: self.route.clone(),
            }
        }

        /// The launch with its adapter behind the routing wrapper.
        fn launch(closed: &Option<Self>, launch: Launch) -> Launch {
            let Some(closed) = closed else {
                return launch;
            };
            let Launch::Pipes(open) = launch else {
                panic!("a pipe launch");
            };
            let (arm, route) = (closed.arm.clone(), closed.route.clone());
            Launch::Pipes(Box::new(move |id: &str| {
                let (output, inner) = open(id)?;
                let input: Box<dyn AsyncWrite + Send + Unpin> = Box::new(Routed {
                    inner,
                    arm: arm.clone(),
                    route: route.clone(),
                });
                Ok::<Pipes, io::Error>((output, input))
            }))
        }

        /// As [Self::launch] for the core's stdin.
        fn core(closed: &Option<Self>, launch: CoreLaunch) -> CoreLaunch {
            let Some(closed) = closed else {
                return launch;
            };
            let CoreLaunch::Pipes(open) = launch else {
                panic!("a pipe launch");
            };
            let (arm, route) = (closed.arm.clone(), closed.route.clone());
            CoreLaunch::Pipes(Box::new(move || {
                let mut core = open()?;
                core.input = Box::new(Routed {
                    inner: core.input,
                    arm: arm.clone(),
                    route: route.clone(),
                });
                Ok::<Core, io::Error>(core)
            }))
        }

        /// After the earlier flushes were observed complete: the baseline is taken, the reader's end is watched, one
        /// gate job occupies the only worker and is observed started (its release opens only once the reader's end is
        /// observed), and only then the target is armed.
        async fn hold(
            &mut self,
            tally: &Mutex<Tally>,
            finished: impl Fn() -> bool + Clone + Send + 'static,
            close: impl Fn() + 'static,
        ) {
            self.base = relock(tally).clone();
            self.life.watch(finished.clone());
            let gate = self.route.gate_job(GATE_CAP);
            register_release(hold_release(gate.clone(), Arc::default(), close, finished));
            let started = gate.clone();
            pipe_wait("the occupying job started", move || {
                started.started.load(Ordering::SeqCst)
            })
            .await;
            self.arm.armed.store(true, Ordering::SeqCst);
            self.gate = Some(gate);
        }

        /// The facts before the closure, each named; a missing one fails the selector and nothing is completed or
        /// retried. `took_nothing` is the cell's own observation of its reader.
        async fn queued(&self, label: &str, tally: &Mutex<Tally>, took_nothing: bool) {
            pipe_wait("the adapter's own pending rose above the baseline", || {
                relock(tally).pending > self.base.pending
            })
            .await;
            let t = relock(tally).clone();
            let base = &self.base;
            let (offered, taken) = (
                self.arm.offered.load(Ordering::SeqCst),
                self.arm.taken.load(Ordering::SeqCst),
            );
            let gate = self.gate.as_ref().expect("the gate job");
            let kinds: Vec<JobKind> = self.life.shared.jobs().iter().map(|j| j.kind).collect();
            let failed = unmet(vec![
                (
                    self.life.shared.enters.load(Ordering::SeqCst) == 1,
                    "one routed enter",
                ),
                (
                    kinds == [JobKind::Warm, JobKind::Gate, JobKind::Target],
                    "only the warm job, the gate and the routed target",
                ),
                (
                    taken > 0 && taken == offered,
                    "the routed count is the whole line or frame",
                ),
                (
                    t.accepted == base.accepted + taken,
                    "accepted rose by exactly that count",
                ),
                (t.due, "the flush is owed"),
                (t.flushed == base.flushed, "no flush completed"),
                (t.write_failed + t.flush_failed == 0, "no counted failure"),
                (took_nothing, "the reader took nothing"),
                (
                    gate.started.load(Ordering::SeqCst) && !gate.finished.load(Ordering::SeqCst),
                    "the gate job started and unfinished",
                ),
            ]);
            assert!(
                failed.is_empty(),
                "{label}: before the closure, unmet: {failed:?}"
            );
        }

        /// A `PipePeer` reader after the close request: finished, its own end, nothing received, parsed or taken.
        async fn peer_closed(&self, label: &str, peer: &PipePeer, received: usize, parsed: usize) {
            pipe_wait("the closed reader finished", || peer.finished()).await;
            self.release(
                label,
                vec![
                    (peer.finished(), "the reader finished"),
                    (peer.end() == Some(End::Quit), "the reader's end is Quit"),
                    (
                        peer.received.load(Ordering::SeqCst) == received,
                        "the reader received nothing",
                    ),
                    (peer.lines().len() == parsed, "the reader parsed no line"),
                    (
                        peer.prefix_taken.load(Ordering::SeqCst) == 0,
                        "the reader took no prefill",
                    ),
                ],
            );
        }

        /// A `Taking` reader after the close request: finished, never released to read, nothing taken, no end event.
        async fn taking_closed(&self, label: &str, taking: &Taking) {
            pipe_wait("the closed reader finished", || taking.finished()).await;
            self.release(
                label,
                vec![
                    (taking.finished(), "the reader finished"),
                    (
                        !taking.go.load(Ordering::SeqCst),
                        "the reader was never released to read",
                    ),
                    (taking.bytes().is_empty(), "the reader took nothing"),
                    (
                        !taking.eof.load(Ordering::SeqCst)
                            && !taking.broke.load(Ordering::SeqCst)
                            && !taking.overflow.load(Ordering::SeqCst),
                        "the reader saw no eof, read error or overflow",
                    ),
                ],
            );
        }

        /// Only observed closure facts release the gate; a release after PLAN_RELEASE voids the control and fails.
        fn release(&self, label: &str, facts: Vec<(bool, &'static str)>) {
            let failed = unmet(facts);
            assert!(
                failed.is_empty(),
                "{label}: closure not observed, unmet: {failed:?}"
            );
            let gate = self.gate.as_ref().expect("the gate job");
            gate.plan_release(true);
            assert!(
                !gate.expired.load(Ordering::SeqCst),
                "{label}: the gate was released after PLAN_RELEASE"
            );
        }

        /// The normal path's teardown, asserted as the p6 busy-worker control does. A failing path asserts nothing
        /// further: the supervisor folds the Pool's record into its ledger and the first failure propagates.
        async fn finish(&self, label: &str) {
            self.life.request_teardown();
            let record = self.life.settled(PIPE_WAIT).await.expect("a Pool record");
            assert_eq!(
                (record.workers, record.signaled, record.starts, record.stops),
                (1, 1, 1, 1),
                "{label}: the Pool's one worker"
            );
            assert_eq!(
                record.unclean(),
                0,
                "{label}: the Pool's record: {record:?}"
            );
            let gate = self.gate.as_ref().expect("the gate job");
            assert!(
                gate.finished.load(Ordering::SeqCst) && !gate.expired.load(Ordering::SeqCst),
                "{label}: the gate job ended by its release"
            );
        }
    }

    // ---------------------------------------------------------------- the cells' shared rig and vector

    /// The facts one cell reads around a sample.
    struct WindowCx<'a> {
        shared: &'a PoolShared,
        gate: &'a Mutex<GateState>,
        tally: &'a Mutex<Tally>,
        base: &'a Tally,
        prefill: Option<&'a Prefill>,
        /// The gated recipient's own counters: the bytes it received so far, and whether it is still open and has
        /// taken and parsed nothing of the call.
        recipient: &'a dyn Fn() -> (usize, bool),
    }

    /// The fact vector of R7 for a cell with the real adapter: the first reason that applies, in the order of the
    /// verdict rule, and whether every other fact holds (the target was handed off whole and nothing else moved).
    fn window_vector(cx: &WindowCx<'_>) -> Vector {
        let (route_pending, not_target, handoff) = {
            let g = relock(cx.gate);
            (g.route_pending, g.not_target, g.handoff)
        };
        let enters = cx.shared.enters.load(Ordering::SeqCst);
        let jobs = cx.shared.jobs();
        let t = relock(cx.tally).clone();
        let reason = if cx.shared.latch.load(Ordering::SeqCst) {
            Some(Reason::HandleProtocol)
        } else if route_pending || enters != 1 {
            Some(Reason::RouteNotEntered)
        } else if not_target {
            Some(Reason::NotTheTargetLine)
        } else {
            cx.shared
                .identity()
                .reason()
                .or_else(|| ledger_reason(&jobs, JobKind::Target))
        };
        let (received, quiet) = (cx.recipient)();
        let counts = handoff.is_some_and(|n| t.accepted == cx.base.accepted + n)
            && t.write_attempts == cx.base.write_attempts + 1
            && t.flush_attempts == cx.base.flush_attempts
            && t.due
            && quiet
            && cx
                .prefill
                .is_none_or(|p| p.finished() && p.closed.load(Ordering::SeqCst));
        let mut parts = vec![
            cx.shared.starts.load(Ordering::SeqCst) as usize,
            cx.shared.stops.load(Ordering::SeqCst) as usize,
            enters as usize,
            t.write_attempts as usize,
            t.flush_attempts as usize,
            t.accepted,
            received,
        ];
        parts.extend(jobs.iter().map(|j| {
            usize::from(j.started.load(Ordering::SeqCst))
                | (usize::from(j.finished.load(Ordering::SeqCst)) << 1)
                | (usize::from(j.expired.load(Ordering::SeqCst)) << 2)
        }));
        Vector {
            reason,
            counts,
            parts,
        }
    }

    /// The longest a cell waits for the permitted call once its window is over. A call queued behind an occupying job
    /// that an unobserved disposition keeps held ends here, not at its own scope. It never decides the observer gate:
    /// that is aborted at its own absolute cap, before any wait for a close confirmation.
    const CALL_BOUND: Duration = Duration::from_secs(8);

    /// How the permitted call ended inside [CALL_BOUND].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CallEnd {
        Succeeded,
        /// The closed-channel failure: the connection closed after the send started.
        Closed,
        /// Any other error.
        Refused,
        /// Still pending at the bound.
        Pending,
    }

    /// The bounded call's end and the instant its own bound began: the origin of [CALL_BOUND] for the clock check of C1.
    struct Called {
        begun: std::time::Instant,
        end: CallEnd,
    }

    /// The call, bounded: how it ended and when its bound began.
    async fn bounded<T>(call: impl Future<Output = Result<T, SendError>>) -> Called {
        let begun = std::time::Instant::now();
        let end = match tokio::time::timeout(CALL_BOUND, call).await {
            Err(_) => CallEnd::Pending,
            Ok(Ok(_)) => CallEnd::Succeeded,
            Ok(Err(SendError::Closed)) => CallEnd::Closed,
            Ok(Err(_)) => CallEnd::Refused,
        };
        Called { begun, end }
    }

    /// C1: the kind of the target line's own terminal flush result, only if that result is eligible, judged on what was
    /// recorded at the result itself. None blocks the claim: the result is absent, late, shared with another write,
    /// completed flush or shutdown, or unrelated to the closed pipe. A pending poll is never a result.
    fn eligible(gate: &GateState, base: &Tally, begun: std::time::Instant) -> Option<FlushKind> {
        let (end, handoff, opened) = (gate.flushed.as_ref()?, gate.handoff?, gate.opened?);
        let t = &end.tally;
        let (flushed, failed) = if end.kind == FlushKind::Completed {
            (1, 0)
        } else {
            (0, 1)
        };
        let alone = t.write_attempts == base.write_attempts + 1
            && t.accepted == base.accepted + handoff
            && t.write_failed == base.write_failed
            && t.flushed == base.flushed + flushed
            && t.flush_failed == base.flush_failed + failed
            && end.shutdowns == 0;
        // Strictly before both clocks, and neither was restarted by the gate's release or the peer's close.
        let in_time = end.at < opened + WRITE_DEADLINE && end.at < begun + CALL_BOUND;
        (alone && in_time && end.kind != FlushKind::Other).then_some(end.kind)
    }

    /// The call ended with the closed-channel failure and the first close of the connection was the peer's exit: a
    /// timeout, a refusal, a shutdown or a stalled write never counts as the peer closing without a reply.
    fn closed_call(end: CallEnd, first_close: Option<SynthClose>) -> bool {
        end == CallEnd::Closed && first_close == Some(SynthClose::Exited)
    }

    /// The categories of the normal Foreign cell's closed-before-execution proof (C3): closed facts only, never a
    /// payload, identity, count or time. They are kept apart from the pressure rejection, which they never feed.
    #[derive(Clone, Copy)]
    struct Closure {
        /// Foreign had started and had not finished at every sample and when the peer's end was observed.
        held: bool,
        /// Before anything was released the peer had ended with Quit and had neither read, taken, received nor parsed.
        quit_unread: bool,
        /// Foreign's own witness saw the closed peer, not a drained one, and it ended by its release in time.
        quit_release: bool,
        /// The lifecycle recorded one worker start and one stop.
        one_start_stop: bool,
        /// The ledger holds exactly one Target entry; that entry's own started and finished flags prove nothing.
        one_target: bool,
        /// The eligible result of the target's own flush.
        flush: Option<FlushKind>,
        /// The call failed because the connection closed.
        call_closed: bool,
    }

    fn closure_checks(c: &Closure) -> Vec<(bool, &'static str)> {
        vec![
            (
                c.held,
                "Foreign was started and unfinished at every sample and when the peer's end was observed",
            ),
            (
                c.quit_unread,
                "the peer ended with Quit before the release and read, took, received and parsed nothing",
            ),
            (
                c.quit_release,
                "Foreign's own witness saw the closed peer, not a drained one, and it ended by its release",
            ),
            (
                c.one_start_stop,
                "the lifecycle recorded one worker start and one stop",
            ),
            (c.one_target, "the ledger holds exactly one Target entry"),
            (
                c.flush == Some(FlushKind::BrokenPipe),
                "the target's own terminal flush result was BrokenPipe",
            ),
            (
                c.call_closed,
                "the call failed within its bound because the connection closed",
            ),
        ]
    }

    /// The terminal predicate of the loaded reader-closed cell (C4), beyond its original ownership checks: the call
    /// failed because the peer closed without a reply, and exactly one C1 outcome occurred, the attributable
    /// BrokenPipe or a positive local completion. Neither permits a successful call.
    fn closed_ending(
        call: CallEnd,
        first_close: Option<SynthClose>,
        flush: Option<FlushKind>,
        replies: usize,
    ) -> Vec<(bool, &'static str)> {
        vec![
            (
                closed_call(call, first_close),
                "the call failed within its bound because the peer closed without replying",
            ),
            (replies == 0, "the peer gave no reply"),
            (
                matches!(flush, Some(FlushKind::BrokenPipe | FlushKind::Completed)),
                "the target's own flush gave exactly one eligible result: BrokenPipe or a completed write",
            ),
        ]
    }

    /// The call's end and the target's own flush result, as a cell captured them for the PC1 result line.
    type Ended = (CallEnd, Option<FlushKind>);

    /// The p4 or p9 result line of one revision (PC1): closed categories only, and None for anything but the closed
    /// call with an eligible flush category (BrokenPipe, or a completed write where the selector allows it).
    fn pc1_closed_line(
        key: &str,
        modern: bool,
        (call, flush): Ended,
        completed_ok: bool,
    ) -> Option<String> {
        let flush = match flush? {
            FlushKind::BrokenPipe => "broken-pipe",
            FlushKind::Completed if completed_ok => "completed",
            _ => return None,
        };
        (call == CallEnd::Closed)
            .then(|| format!("pc1 {key} modern={modern} call=closed flush={flush}"))
    }

    /// The two lines of a selector, one per revision in the order false, true: a missing or extra revision, or an
    /// ending outside the grammar, fails the test and no line is written.
    fn pc1_closed_lines(
        key: &str,
        seen: &Mutex<Vec<(bool, Ended)>>,
        completed_ok: bool,
    ) -> Vec<String> {
        let seen = relock(seen);
        assert_eq!(
            seen.iter().map(|(modern, _)| *modern).collect::<Vec<_>>(),
            [false, true],
            "{key}: one ending per revision"
        );
        seen.iter()
            .map(|&(modern, ended)| {
                pc1_closed_line(key, modern, ended, completed_ok)
                    .unwrap_or_else(|| panic!("{key} modern={modern}: no closed ending {ended:?}"))
            })
            .collect()
    }

    /// Writes the PC1 result lines straight to the existing stderr stream, which libtest's output capture does not
    /// intercept. Called only after the selector's cell and its supervised cleanup returned and every verdict held; a
    /// write failure fails the test.
    fn pc1_emit(lines: &[String]) {
        use std::io::Write as _;
        let mut err = std::io::stderr().lock();
        for line in lines {
            writeln!(err, "{line}").expect("a PC1 result line was written");
        }
        err.flush().expect("the PC1 result lines were flushed");
    }

    /// What the cell may do to the target's recipient: each a single synchronous act, and the observation of its end.
    struct Acts<'a> {
        /// The gated recipient starts reading.
        release: &'a dyn Fn(),
        /// The gated recipient closes its end.
        close: &'a dyn Fn(),
        /// The close was observed.
        closed: &'a dyn Fn() -> bool,
    }

    /// The abort of a window. The observer gate and an occupying job are separate transitions: the recipient is asked
    /// to close first and the gate is aborted at once, before any wait for the close to be confirmed, so no failure ever
    /// leaves it in the window. The confirmation is then awaited within the peer bound and returned; a missing one is
    /// the caller's recorded miss, and it never decides the gate.
    async fn abort_window(gate: &Mutex<GateState>, acts: &Acts<'_>) -> bool {
        (acts.close)();
        release_gate(gate, true);
        observed_within(Bounds::STANDARD.peer, || (acts.closed)()).await
    }

    /// The close after the last positive. The recipient is asked to close and its close is awaited only inside what is
    /// left of the hold cap, counted from the window's own opening, and never longer than the peer bound. A missing confirmation is a deadline and a recorded
    /// miss, and the gate is aborted then: it is never kept past its cap, whatever the occupying job still does.
    async fn close_in_budget(
        gate: &Mutex<GateState>,
        acts: &Acts<'_>,
        open: std::time::Instant,
        sampled: &mut Sampled,
    ) {
        (acts.close)();
        // Inside what is left of the hold cap and no longer than the peer bound, so the abort still comes before the cap.
        let left = HOLD_CAP
            .saturating_sub(open.elapsed())
            .min(Bounds::STANDARD.peer);
        let closed = observed_within(left, || (acts.closed)()).await;
        sampled.acted(open);
        sampled.deadline |= !closed;
        sampled.unobserved |= !closed;
        release_gate(gate, !sampled.spanned());
    }

    /// The loaded window, shared by the Gateway cells and the Gateway-free histories. The clock is the gate's own
    /// record of the handoff; the first, the span, the hold cap and the scope margin are all enforced against it
    /// before the one action. A delayed observer therefore never gets a fresh period. After the last positive the
    /// recipient is released (the delayed read) or closed (and observed closed within the cap), with no await between
    /// the last positive and the act; anything else aborts.
    async fn loaded_window(
        gate: &Mutex<GateState>,
        looker: &Looker,
        vector: &dyn Fn() -> Vector,
        acts: &Acts<'_>,
        release: bool,
    ) -> Sampled {
        let Some(open) = window_open(gate) else {
            return Sampled {
                unobserved: !abort_window(gate, acts).await,
                ..Sampled::default()
            };
        };
        let mut sampled = if relock(gate).margin_missed {
            Sampled {
                deadline: true,
                ..Sampled::default()
            }
        } else {
            sample_loaded(looker, vector, open).await
        };
        sampled.acted(open);
        if sampled.spanned() && release {
            (acts.release)();
            release_gate(gate, false);
        } else if sampled.spanned() {
            close_in_budget(gate, acts, open, &mut sampled).await;
        } else {
            sampled.unobserved |= !abort_window(gate, acts).await;
        }
        sampled
    }

    /// Tears the cell's Pool down and applies the verdict rule to the finished facts. The sampled handle is dropped
    /// first, so the handle accounting can balance.
    async fn conclude(
        life: Owner,
        looker: Looker,
        mut facts: Facts,
        role: Role,
        sampled: &Sampled,
    ) -> (Ruling, Facts, Option<LifecycleRecord>) {
        drop(looker);
        life.request_teardown();
        let record = life.settled(PIPE_WAIT).await;
        apply_record(&mut facts, record.as_ref());
        (rule(&facts, role, sampled), facts, record)
    }

    fn unmet(checks: Vec<(bool, &'static str)>) -> Vec<&'static str> {
        checks
            .into_iter()
            .filter(|(held, _)| !held)
            .map(|(_, what)| what)
            .collect()
    }

    /// One real-adapter cell before its target: the lifecycle owner first, then every actor, the warmed connection, the
    /// started worker, the optional prefill, and a negative idle baseline. Nothing is routed yet.
    struct PressureRig {
        life: Owner,
        route: RouteHandle,
        looker: Looker,
        peer: Arc<PipePeer>,
        tally: Arc<Mutex<Tally>>,
        launches: Arc<AtomicUsize>,
        prefill: Option<Arc<Prefill>>,
        gate: Arc<Mutex<GateState>>,
        ds: Arc<Downstream>,
        _close: CloseOnDrop,
        base: Tally,
        parsed: usize,
        received: usize,
    }

    impl PressureRig {
        async fn new(label: &str, modern: bool, loaded: bool) -> Result<Self, Reason> {
            let life =
                Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
            let gate: Arc<Mutex<GateState>> = Arc::default();
            let released = gate.clone();
            register_release(move || release_gate(&released, true));
            let peer = PipePeer::generation(true, modern);
            let tally = new_tally();
            let launches = Arc::new(AtomicUsize::new(0));
            let prefill = loaded.then(Prefill::new);
            let watching = peer.clone();
            life.watch(move || watching.finished());
            if let Some(p) = &prefill {
                let watching = p.clone();
                life.watch(move || watching.finished());
            }
            let Some(route) = life.published().await else {
                return Err(if life.record().is_some_and(|r| r.queue_variant) {
                    Reason::QueueVariant
                } else {
                    Reason::StartupFailed
                });
            };
            let ds = Arc::new(synth_downstream(
                pipe_recipient_observed(
                    peer.clone(),
                    tally.clone(),
                    launches.clone(),
                    prefill.clone(),
                    gate.clone(),
                    route.clone(),
                ),
                true,
            ));
            let close = CloseOnDrop(ds.clone());
            warm(&ds).await;
            assert_eq!(
                launches.load(Ordering::SeqCst),
                1,
                "{label}: one independent start"
            );
            let waiting = peer.clone();
            pipe_wait(
                "the peer answered the list and stopped reading",
                move || waiting.waiting.load(Ordering::SeqCst),
            )
            .await;
            // The negotiation writes are settled: every byte handed off was independently received and no flush is owed.
            let (owed, received_by) = (tally.clone(), peer.clone());
            pipe_wait(
                "every negotiation byte was received and its flush completed",
                move || {
                    let t = relock(&owed);
                    !t.due && t.accepted == received_by.received.load(Ordering::SeqCst)
                },
            )
            .await;
            let base = relock(&tally).clone();
            let parsed = peer.lines().len();
            let received = peer.received.load(Ordering::SeqCst);
            assert_eq!(base.accepted, received, "{label}: the byte layers agree");
            // The one worker starts on a job with no I/O, and its handle is held by its own start callback.
            let warmed = route.warm();
            let shared = life.shared.clone();
            pipe_wait(
                "the Pool's one worker started and finished the warm job",
                move || warmed.finished.load(Ordering::SeqCst) && shared.primary().is_some(),
            )
            .await;
            let Some(looker) = Looker::native(&life.shared) else {
                return Err(Reason::HandleProtocol);
            };
            // One worker that finished the warm job and has not stopped.
            if let Some(why) = life.shared.identity().reason() {
                return Err(why);
            }
            if let Some(prefill) = &prefill {
                // The one prefill, completed and closed before the real call: no overlap and no duplicate kept alive.
                peer.prefix_len.store(PREFILL, Ordering::SeqCst);
                assert!(prefill.start(), "{label}: the duplicate was available");
                let loading = prefill.clone();
                pipe_wait(
                    "the prefill writer completed and closed its duplicate",
                    move || loading.closed.load(Ordering::SeqCst),
                )
                .await;
                assert!(
                    !prefill.failed.load(Ordering::SeqCst)
                        && prefill.written.load(Ordering::SeqCst) == PREFILL,
                    "{label}: the pipe accepted exactly the fixed prefill"
                );
                let ended = prefill.clone();
                pipe_wait("the prefill thread finished", move || ended.finished()).await;
                assert!(
                    prefill.reclaim(Duration::ZERO),
                    "{label}: the prefill thread's join outcome is a clean return"
                );
                {
                    let t = relock(&tally);
                    assert_eq!(
                        (t.accepted, t.write_attempts, t.due),
                        (base.accepted, base.write_attempts, false),
                        "{label}: the prefill went around the Gateway's adapter"
                    );
                }
                assert_eq!(peer.lines().len(), parsed, "{label}: nothing was parsed");
                assert_eq!(
                    peer.received.load(Ordering::SeqCst),
                    received,
                    "{label}: the gated peer read nothing"
                );
            }
            baseline(&looker).await?;
            Ok(Self {
                life,
                route,
                looker,
                peer,
                tally,
                launches,
                prefill,
                gate,
                ds,
                _close: close,
                base,
                parsed,
                received,
            })
        }

        /// The vector of the window as this rig's recipient sees it.
        fn vector(&self) -> Vector {
            let recipient = || {
                let received = self.peer.received.load(Ordering::SeqCst);
                let quiet = received == self.received
                    && self.peer.lines().len() == self.parsed
                    && self.peer.prefix_taken.load(Ordering::SeqCst) == 0
                    && !self.peer.finished()
                    && self.peer.end().is_none();
                (received, quiet)
            };
            window_vector(&WindowCx {
                shared: &self.life.shared,
                gate: &self.gate,
                tally: &self.tally,
                base: &self.base,
                prefill: self.prefill.as_deref(),
                recipient: &recipient,
            })
        }

        /// The Gateway's own close, then the peer's and the prefill's ends and the wrapper's, as the cell planned them.
        /// The gate is aborted only on a plan that aborts it.
        async fn closing(&self, peer_ends: End, aborted: bool) -> Vec<(bool, &'static str)> {
            self.ds.shutdown().await;
            let ended = observed_within(PIPE_WAIT, || self.peer.finished()).await;
            // The wrapper's drop is the writer task's own last act after the close or the failure: observed, not assumed.
            let dropped = observed_within(PIPE_WAIT, || relock(&self.gate).dropped).await;
            let was_aborted = relock(&self.gate).aborted;
            vec![
                (
                    ended && self.peer.end() == Some(peer_ends),
                    "the peer ended as the cell planned",
                ),
                (
                    self.prefill
                        .as_ref()
                        .is_none_or(|p| p.finished() && p.closed.load(Ordering::SeqCst)),
                    "the prefill actor is gone",
                ),
                (
                    self.launches.load(Ordering::SeqCst) == 1,
                    "one launch, no relaunch",
                ),
                (
                    dropped && was_aborted == aborted,
                    "the wrapper was dropped by the Gateway's close and the gate was aborted only as planned",
                ),
            ]
        }
    }

    // ---------------------------------------------------------------- the loaded cells

    /// One loaded cell for one peer generation: the real adapter, the existing prefill and unchanged permitted call.
    /// The target write is routed to the Pool; the gate keeps the inner adapter untouched while the worker's flag is
    /// sampled; only after the last positive the peer is released (the delayed read) or closed (the reader closed), and
    /// the independently observed terminal outcome follows, then one more sample of the same worker.
    async fn observed_cell(release: bool, modern: bool) -> Option<Ended> {
        let label = format!("pressure release={release} modern={modern}");
        let rig = PressureRig::new(&label, modern, true)
            .await
            .unwrap_or_else(|why| panic!("{label}: BLOCKED({why:?})"));
        arm_gate(&rig.gate, std::time::Instant::now() + CALL_SCOPE);
        let scope = rig.ds.begin(Instant::now() + CALL_SCOPE);
        let target = echo_target();
        let call = bounded(scope.call_tool(&target, echo_params()));
        let control = async {
            let gate = rig.gate.clone();
            pipe_wait("the routed write returned", move || {
                relock(&gate).phase != GatePhase::Armed
            })
            .await;
            let go = || rig.peer.go.store(true, Ordering::SeqCst);
            let quit = || rig.peer.quit.store(true, Ordering::SeqCst);
            let closed = || rig.peer.finished();
            let acts = Acts {
                release: &go,
                close: &quit,
                closed: &closed,
            };
            let vector = || rig.vector();
            loaded_window(&rig.gate, &rig.looker, &vector, &acts, release).await
        };
        let (result, mut sampled) = tokio::join!(call, control);
        let mut checks: Vec<(bool, &'static str)> = Vec::new();
        let mut ended = None;
        if sampled.spanned() && release {
            let (ending, started) = (rig.tally.clone(), rig.base.clone());
            let flushed = observed_within(PIPE_WAIT, move || {
                let t = relock(&ending);
                t.flushed > started.flushed && !t.due
            })
            .await;
            let t = relock(&rig.tally).clone();
            let lines = rig.peer.lines();
            checks.extend([
                (
                    result.end == CallEnd::Succeeded,
                    "the delayed read completed the call",
                ),
                (flushed, "the real flush completed after the release"),
                (
                    t.write_attempts > rig.base.write_attempts && t.accepted > rig.base.accepted,
                    "the write reached the adapter",
                ),
                (t.write_failed + t.flush_failed == 0, "no adapter failure"),
                (
                    rig.peer.received.load(Ordering::SeqCst) == t.accepted,
                    "every byte handed off was received",
                ),
                (
                    rig.peer.prefix_taken.load(Ordering::SeqCst) == PREFILL
                        && rig.peer.prefix_ok.load(Ordering::SeqCst),
                    "the exact prefill was consumed whole before the next line",
                ),
                (lines.len() == rig.parsed + 1, "one call, no replay"),
                (
                    lines.last().is_some_and(|l| {
                        l["method"] == "tools/call"
                            && l["params"]["name"] == "echo"
                            && l["params"]["arguments"] == json!({"message": "synthetic"})
                    }),
                    "the permitted request, unpadded",
                ),
                (
                    rig.ds.counters().cancelled.load(Ordering::Relaxed) == 0,
                    "an answered call owes no cancel",
                ),
            ]);
            sampled.end(rig.looker.look());
        } else if sampled.spanned() {
            // The target's own flush result is awaited before the scope or the rig can end it (C1, C4).
            observed_within(PIPE_WAIT, || relock(&rig.gate).flushed.is_some()).await;
            let flush = eligible(&relock(&rig.gate), &rig.base, result.begun);
            ended = Some((result.end, flush));
            let t = relock(&rig.tally).clone();
            checks.extend(closed_ending(
                result.end,
                rig.ds.closed(),
                flush,
                rig.peer.replied.load(Ordering::SeqCst),
            ));
            checks.extend([
                (
                    t.write_attempts > rig.base.write_attempts && t.accepted > rig.base.accepted,
                    "the write reached the adapter",
                ),
                (rig.peer.lines().len() == rig.parsed, "no call was parsed"),
                (
                    rig.peer.received.load(Ordering::SeqCst) == rig.received,
                    "none of the call was received",
                ),
                (
                    rig.peer.prefix_taken.load(Ordering::SeqCst) == 0,
                    "none of the prefill was consumed",
                ),
            ]);
            sampled.end(rig.looker.look());
        }
        drop(scope);
        checks.extend(
            rig.closing(if release { End::Eof } else { End::Quit }, false)
                .await,
        );
        let failed = unmet(checks);
        let facts = with_gate(
            pool_facts(
                &rig.life.shared,
                &sampled,
                JobKind::Target,
                Some(failed.is_empty()),
            ),
            &rig.gate,
        );
        let PressureRig { life, looker, .. } = rig;
        let (ruling, facts, record) = conclude(life, looker, facts, Role::Loaded, &sampled).await;
        assert_eq!(
            ruling,
            Ruling::Candidate,
            "{label}: {facts:?}; sampled {sampled:?}; unmet terminal facts {failed:?}; record {record:?}"
        );
        assert!(
            record.is_some_and(|r| r.shutdown_returned),
            "{label}: the Pool's lifecycle thread stored its record"
        );
        ended
    }

    #[tokio::test]
    async fn controls_b4_pressure_v2_observed_delayed_read() {
        run_pipe_cell(async {
            for modern in [false, true] {
                observed_cell(true, modern).await;
            }
        })
        .await;
    }

    #[tokio::test]
    async fn controls_b4_pressure_v2_observed_reader_closed() {
        let seen: Arc<Mutex<Vec<(bool, Ended)>>> = Arc::default();
        let sink = seen.clone();
        run_pipe_cell(async move {
            for modern in [false, true] {
                let ended = observed_cell(false, modern).await;
                relock(&sink).push((modern, ended.expect("the closed ending was captured")));
            }
        })
        .await;
        pc1_emit(&pc1_closed_lines("p9", &seen, true));
    }

    // ---------------------------------------------------------------- the unloaded contrast

    /// The same cell without the prefill: the routed write completes at once, so the window shows no positive sample;
    /// the gate then opens, the write and the flush complete while the peer is still gated and has received nothing,
    /// and only then the peer is released and the full call, reply and EOF follow.
    async fn unloaded_cell(modern: bool) {
        let label = format!("unloaded modern={modern}");
        let rig = PressureRig::new(&label, modern, false)
            .await
            .unwrap_or_else(|why| panic!("{label}: BLOCKED({why:?})"));
        arm_gate(&rig.gate, std::time::Instant::now() + CALL_SCOPE);
        let scope = rig.ds.begin(Instant::now() + CALL_SCOPE);
        let target = echo_target();
        let call = bounded(scope.call_tool(&target, echo_params()));
        let control = async {
            let gate = rig.gate.clone();
            pipe_wait("the routed write returned", move || {
                relock(&gate).phase != GatePhase::Armed
            })
            .await;
            let mut sampled = Sampled::default();
            let mut completed_gated = false;
            if let Some(open) = window_open(&rig.gate) {
                let vector = || rig.vector();
                sampled = sample_for(&rig.looker, &vector, open, STALL).await;
                sampled.acted(open);
                release_gate(&rig.gate, sampled.deadline);
                let (ending, started) = (rig.tally.clone(), rig.base.clone());
                completed_gated = observed_within(PIPE_WAIT, move || {
                    let t = relock(&ending);
                    t.flushed > started.flushed && !t.due
                })
                .await
                    && rig.peer.received.load(Ordering::SeqCst) == rig.received
                    && rig.peer.lines().len() == rig.parsed
                    && !rig.peer.finished();
            } else {
                release_gate(&rig.gate, true);
            }
            rig.peer.go.store(true, Ordering::SeqCst);
            (sampled, completed_gated)
        };
        let (result, (mut sampled, completed_gated)) = tokio::join!(call, control);
        let lines = rig.peer.lines();
        let t = relock(&rig.tally).clone();
        let mut checks = vec![
            (
                completed_gated,
                "write and flush completed while the peer was gated",
            ),
            (
                result.end == CallEnd::Succeeded,
                "the full call completed after the release",
            ),
            (
                rig.peer.replied.load(Ordering::SeqCst) == 1,
                "the peer answered the one call",
            ),
            (
                rig.peer.received.load(Ordering::SeqCst) == t.accepted,
                "every byte handed off was received",
            ),
            (lines.len() == rig.parsed + 1, "one call, no replay"),
        ];
        sampled.end(rig.looker.look());
        drop(scope);
        checks.extend(rig.closing(End::Eof, false).await);
        let failed = unmet(checks);
        let facts = with_gate(
            pool_facts(
                &rig.life.shared,
                &sampled,
                JobKind::Target,
                Some(failed.is_empty()),
            ),
            &rig.gate,
        );
        let PressureRig { life, looker, .. } = rig;
        let (ruling, facts, record) = conclude(life, looker, facts, Role::Quiet, &sampled).await;
        assert_eq!(
            ruling,
            Ruling::Candidate,
            "{label}: {facts:?}; sampled {sampled:?}; unmet facts {failed:?}; record {record:?}"
        );
    }

    #[tokio::test]
    async fn controls_b4_pressure_v2_unloaded_gated() {
        run_pipe_cell(async {
            for modern in [false, true] {
                unloaded_cell(modern).await;
            }
        })
        .await;
    }

    // ---------------------------------------------------------------- the queued-target controls

    /// How a queued control ends: the full window and the planned ending, or an abort at once or during sampling.
    /// Every plan closes or drains the target's peer endpoint first and only then releases the occupying job.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Plan {
        Normal,
        AbortAtHandoff,
        AbortSampling,
    }

    /// A loaded cell in which a deliberately held job occupies the only worker before the target is routed, so the
    /// target is accepted but queued. The poll history, the accepted count, the owed flush and the occupying job are
    /// asserted from what the unchanged gate exposes (never an inserted pending), the verdict is the typed rejection
    /// whatever the sample says, and the cell then ends in the order of R8. A queued job is never assumed to be
    /// discarded: the target's peer endpoint is drained or closed, and that is observed, before the occupying job is
    /// released, on every exit.
    async fn queued_cell(foreign: bool, modern: bool, plan: Plan) -> Option<Ended> {
        let label = format!("queued foreign={foreign} modern={modern} plan={plan:?}");
        let rig = PressureRig::new(&label, modern, true)
            .await
            .unwrap_or_else(|why| panic!("{label}: BLOCKED({why:?})"));
        let own_end: Arc<Mutex<Option<std::io::PipeWriter>>> = Arc::default();
        let held = if foreign {
            let (reader, writer) = std::io::pipe().expect("an own pipe");
            *relock(&own_end) = Some(writer);
            rig.route.foreign_job(reader)
        } else {
            rig.route.gate_job(GATE_CAP)
        };
        let (arranging, probing, witnessing) =
            (rig.peer.clone(), rig.peer.clone(), rig.peer.clone());
        held.witness(move || peer_gone(&witnessing));
        register_release(hold_release(
            held.clone(),
            own_end.clone(),
            move || arranging.quit.store(true, Ordering::SeqCst),
            move || peer_gone(&probing),
        ));
        let started = held.clone();
        pipe_wait("the occupying job started", move || {
            started.started.load(Ordering::SeqCst)
        })
        .await;
        arm_gate(&rig.gate, std::time::Instant::now() + CALL_SCOPE);
        let scope = rig.ds.begin(Instant::now() + CALL_SCOPE);
        let target = echo_target();
        let call = bounded(scope.call_tool(&target, echo_params()));
        let closes = foreign || plan != Plan::Normal;
        let unfinished =
            || held.started.load(Ordering::SeqCst) && !held.finished.load(Ordering::SeqCst);
        let held_through = std::cell::Cell::new(true);
        let control = async {
            let gate = rig.gate.clone();
            pipe_wait("the routed write returned", move || {
                relock(&gate).phase != GatePhase::Armed
            })
            .await;
            let mut sampled = Sampled::default();
            let mut checks: Vec<(bool, &'static str)> = Vec::new();
            if let Some(open) = window_open(&rig.gate) {
                let observe = match plan {
                    Plan::Normal => STALL,
                    Plan::AbortAtHandoff => Duration::ZERO,
                    Plan::AbortSampling => Duration::from_millis(50),
                };
                let vector = || {
                    held_through.set(held_through.get() && unfinished());
                    rig.vector()
                };
                sampled = sample_for(&rig.looker, &vector, open, observe).await;
                sampled.acted(open);
                let t = relock(&rig.tally).clone();
                let (handoff, inserted) = {
                    let g = relock(&rig.gate);
                    (g.handoff, g.inserted)
                };
                checks.extend([
                    (
                        held.started.load(Ordering::SeqCst)
                            && !held.finished.load(Ordering::SeqCst),
                        "the occupying job held the only worker through the window",
                    ),
                    (
                        handoff.is_some_and(|n| t.accepted == rig.base.accepted + n),
                        "the accepted count rose by the whole line",
                    ),
                    (t.due, "the flush is owed"),
                    (
                        t.write_attempts == rig.base.write_attempts + 1
                            && t.flush_attempts == rig.base.flush_attempts,
                        "one routed inner write poll and no inner poll after it",
                    ),
                    (
                        t.pending == rig.base.pending && t.flushed == rig.base.flushed,
                        "no real flush observation",
                    ),
                    (
                        plan != Plan::Normal || inserted[1] >= 1,
                        "the gate's own pendings are counted apart",
                    ),
                    (
                        rig.peer.lines().len() == rig.parsed
                            && rig.peer.received.load(Ordering::SeqCst) == rig.received
                            && rig.peer.prefix_taken.load(Ordering::SeqCst) == 0,
                        "the gated peer received nothing of the call",
                    ),
                ]);
            }
            // The peer's disposition is arranged first (closed, or draining). The observer gate and the occupying job are
            // separate transitions: an aborting plan aborts the gate at once; the normal plan releases it within the
            // remaining hold budget of its own opening and aborts it on a missing confirmation (a recorded miss). Only an
            // observed disposition releases the occupying job and the foreign pipe's end.
            let peer = rig.peer.clone();
            if closes {
                peer.quit.store(true, Ordering::SeqCst);
            } else {
                peer.go.store(true, Ordering::SeqCst);
            }
            let seen = || {
                if closes {
                    peer.finished()
                } else {
                    peer.prefix_taken.load(Ordering::SeqCst) == PREFILL
                }
            };
            let mut disposed;
            if plan == Plan::Normal {
                let left = window_open(&rig.gate).map_or(Duration::ZERO, |open| {
                    HOLD_CAP.saturating_sub(open.elapsed())
                });
                disposed = observed_within(left, &seen).await;
                release_gate(&rig.gate, !disposed);
                sampled.unobserved |= !disposed;
                if !disposed {
                    disposed = observed_within(PIPE_WAIT, &seen).await;
                }
            } else {
                release_gate(&rig.gate, true);
                disposed = observed_within(PIPE_WAIT, &seen).await;
            }
            // The peer's end and Foreign as they stood when the end was observed, before anything is released (C3).
            let quit_unread = peer.end() == Some(End::Quit)
                && peer.prefix_taken.load(Ordering::SeqCst) == 0
                && peer.received.load(Ordering::SeqCst) == rig.received
                && peer.lines().len() == rig.parsed;
            let still_held = unfinished();
            checks.push((
                disposed,
                "the peer was observed closed or draining before the release",
            ));
            if held.plan_release(disposed) {
                drop(relock(&own_end).take());
            } else {
                sampled.unobserved = true;
            }
            (sampled, checks, (quit_unread, still_held))
        };
        let (result, (mut sampled, mut checks, (quit_unread, still_held))) =
            tokio::join!(call, control);
        let t = relock(&rig.tally).clone();
        if closes {
            let (adapter, started) = (rig.tally.clone(), rig.base.clone());
            let failed = observed_within(PIPE_WAIT, move || {
                let t = relock(&adapter);
                t.write_failed + t.flush_failed > started.write_failed + started.flush_failed
            })
            .await;
            checks.extend([
                (
                    matches!(result.end, CallEnd::Closed | CallEnd::Refused),
                    "the queued target failed once its reader was gone",
                ),
                (failed, "the adapter reported its own failure"),
                (rig.peer.lines().len() == rig.parsed, "no call was parsed"),
            ]);
        } else {
            let (ending, started) = (rig.tally.clone(), rig.base.clone());
            let flushed = observed_within(PIPE_WAIT, move || {
                let t = relock(&ending);
                t.flushed > started.flushed && !t.due
            })
            .await;
            checks.extend([
                (
                    result.end == CallEnd::Succeeded,
                    "the queued target completed after the release",
                ),
                (flushed, "the flush completed after the release"),
                (t.write_failed + t.flush_failed == 0, "no adapter failure"),
                (
                    rig.peer.lines().len() == rig.parsed + 1,
                    "the full call reached the peer",
                ),
                (
                    rig.peer.received.load(Ordering::SeqCst) == t.accepted,
                    "every byte handed off was received",
                ),
                (
                    rig.peer.replied.load(Ordering::SeqCst) == 1,
                    "the peer answered the one call",
                ),
            ]);
        }
        let mut closure = None;
        let mut ended = None;
        if foreign && plan == Plan::Normal {
            checks.push((
                sampled.invalid_positive == Some(Reason::ForeignIo),
                "the foreign read showed a positive that was refused as invalid",
            ));
            // C3: the closed-before-execution facts. The target's own flush result is awaited before the scope or the
            // rig can end it, and none of this feeds the rejection above.
            observed_within(PIPE_WAIT, || relock(&rig.gate).flushed.is_some()).await;
            let flush = eligible(&relock(&rig.gate), &rig.base, result.begun);
            let jobs = rig.life.shared.jobs();
            let targets = jobs.iter().filter(|j| j.kind == JobKind::Target).count();
            ended = Some((result.end, flush));
            closure = Some(Closure {
                held: held_through.get() && still_held,
                quit_unread,
                quit_release: *relock(&held.freed) == Some(true)
                    && rig.peer.prefix_taken.load(Ordering::SeqCst) == 0
                    && held.finished.load(Ordering::SeqCst)
                    && !held.expired.load(Ordering::SeqCst),
                // Set once the lifecycle's record exists.
                one_start_stop: false,
                one_target: targets == 1,
                flush,
                call_closed: closed_call(result.end, rig.ds.closed()),
            });
        }
        checks.extend([
            (
                held.finished.load(Ordering::SeqCst) && !held.expired.load(Ordering::SeqCst),
                "the occupying job ended by its release, in time",
            ),
            (
                held.peer_done.load(Ordering::SeqCst),
                "the occupying job was released only after the peer's disposition was observed",
            ),
            (
                *relock(&held.freed) == Some(true),
                "the job itself saw the peer endpoint closed or draining at the instant it freed the worker",
            ),
        ]);
        sampled.end(rig.looker.look());
        checks.push((
            sampled.terminal == Terminal::Negative,
            "the flag is negative after the end",
        ));
        drop(scope);
        checks.extend(
            rig.closing(
                if closes { End::Quit } else { End::Eof },
                plan != Plan::Normal,
            )
            .await,
        );
        let failed = unmet(checks);
        let facts = with_gate(
            pool_facts(&rig.life.shared, &sampled, JobKind::Target, None),
            &rig.gate,
        );
        let PressureRig { life, looker, .. } = rig;
        let (ruling, facts, record) = conclude(life, looker, facts, Role::Loaded, &sampled).await;
        let expected = if foreign {
            Reason::ForeignIo
        } else {
            Reason::UnaccountedJob
        };
        assert_eq!(
            ruling,
            Ruling::Rejected(expected),
            "{label}: {facts:?}; sampled {sampled:?}"
        );
        let one_start_stop = record.as_ref().map(|r| (r.starts, r.stops)) == Some((1, 1));
        assert!(
            failed.is_empty() && !facts.unclean && one_start_stop,
            "{label}: unmet facts {failed:?}; clean teardown with one worker: {}",
            !facts.unclean
        );
        // The normal Foreign cell's closed-before-execution facts are asserted apart from its rejection (C3).
        if let Some(mut closure) = closure {
            closure.one_start_stop = one_start_stop;
            let missing = unmet(closure_checks(&closure));
            assert!(
                missing.is_empty(),
                "{label}: unmet closed-before-execution facts {missing:?}"
            );
        }
        ended
    }

    #[tokio::test]
    async fn controls_b4_pressure_probe_rejects_unstarted() {
        run_pipe_cell(async {
            for modern in [false, true] {
                queued_cell(false, modern, Plan::Normal).await;
            }
            // An abort at once and one during sampling: the peer is still closed first and observed.
            queued_cell(false, true, Plan::AbortAtHandoff).await;
            queued_cell(false, false, Plan::AbortSampling).await;
        })
        .await;
    }

    #[tokio::test]
    async fn controls_b4_pressure_probe_rejects_foreign_io() {
        let seen: Arc<Mutex<Vec<(bool, Ended)>>> = Arc::default();
        let sink = seen.clone();
        run_pipe_cell(async move {
            for modern in [false, true] {
                let ended = queued_cell(true, modern, Plan::Normal).await;
                relock(&sink).push((modern, ended.expect("the normal cell captured its ending")));
            }
            queued_cell(true, false, Plan::AbortAtHandoff).await;
            queued_cell(true, true, Plan::AbortSampling).await;
        })
        .await;
        pc1_emit(&pc1_closed_lines("p4", &seen, false));
    }

    /// The worker exits by its keep-alive and is natively confirmed exited, then the routed write starts a second
    /// worker: the identity is replaced, both handles are waited on and closed, and the verdict is the rejection. Every
    /// wait here goes through the latch, so a failed one could not pass unseen.
    #[tokio::test]
    async fn controls_b4_pressure_probe_rejects_replaced_worker() {
        run_pipe_cell(async {
            let life = Lifecycle::start(
                Inject::default(),
                Bounds::STANDARD,
                Duration::from_millis(50),
            );
            let route = life.published().await.expect("the Pool started");
            let warmed = route.warm();
            pipe_wait("the warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            let first = life.shared.primary().expect("the first worker's handle");
            let (watched, shared) = (first.clone(), life.shared.clone());
            pipe_wait(
                "the first worker exited and its native exit was confirmed",
                move || shared.note_wait(watched.wait(0)) == Wait::Signaled,
            )
            .await;
            let (read_end, write_end) = std::io::pipe().expect("an own pipe");
            let (out_read, _out_write) = std::io::pipe().expect("an own pipe");
            let (mut stdin, _stdout) =
                crate::spawn::wrap_real(OwnedHandle::from(write_end), OwnedHandle::from(out_read))
                    .expect("the production pipe wrapper");
            let mut cx = Context::from_waker(Waker::noop());
            let polled = route.enter(|| Pin::new(&mut stdin).poll_write(&mut cx, &[b'x'; 64]));
            assert!(
                matches!(polled, Poll::Ready(Ok(64))),
                "the handoff was ready"
            );
            let shared = life.shared.clone();
            pipe_wait("the routed write started a second worker", move || {
                shared.starts.load(Ordering::SeqCst) == 2
            })
            .await;
            let sampled = Sampled::default();
            let facts = pool_facts(&life.shared, &sampled, JobKind::Target, None);
            assert_eq!(
                rule(&facts, Role::Loaded, &sampled),
                Ruling::Rejected(Reason::WorkerReplaced),
                "the replaced worker is refused"
            );
            assert_eq!(
                ledger_reason(&life.shared.jobs(), JobKind::Target),
                None,
                "the ledger itself is exactly Warm, then Target"
            );
            std::future::poll_fn(|cx| Pin::new(&mut stdin).poll_flush(cx))
                .await
                .expect("the one flush");
            drop(first);
            life.request_teardown();
            let record = life.settled(PIPE_WAIT).await.expect("a record");
            assert_eq!(
                (record.workers, record.signaled, record.starts, record.stops),
                (2, 2, 2, 2),
                "both workers were natively confirmed exited"
            );
            assert_eq!(
                (record.opened, record.closed, record.latch, record.unclean()),
                (2, 2, false, 0),
                "both handles were accounted for and closed, and no wait failed"
            );
            drop(read_end);
        })
        .await;
    }

    // ---------------------------------------------------------------- the capability control

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Shape {
        /// Loaded, then the reader drains.
        Drained,
        /// Loaded, then the reader closes.
        Closed,
        /// No prefill: the same write completes.
        Unloaded,
    }

    /// The fact vector of the capability cell, which has no Gateway and no target: Warm finished, then the one
    /// Capability job, on the one worker, with the gated reader having taken nothing; a loaded write is unfinished.
    fn capability_vector(shared: &PoolShared, job: &Job, taking: &Taking, loaded: bool) -> Vector {
        let reason = if shared.latch.load(Ordering::SeqCst) {
            Some(Reason::HandleProtocol)
        } else {
            shared
                .identity()
                .reason()
                .or_else(|| ledger_reason(&shared.jobs(), JobKind::Capability))
        };
        let finished = job.finished.load(Ordering::SeqCst);
        let bytes = taking.bytes().len();
        Vector {
            reason,
            counts: bytes == 0 && (!loaded || !finished),
            parts: vec![
                shared.starts.load(Ordering::SeqCst) as usize,
                shared.stops.load(Ordering::SeqCst) as usize,
                usize::from(finished),
                bytes,
            ],
        }
    }

    /// What the end of one capability shape was observed to be.
    #[derive(Clone, Copy)]
    struct CapEnding {
        /// The write had finished while the reader was still gated, before its release or close.
        finished_gated: bool,
        finished: bool,
        failed: bool,
        /// The failure was of kind BrokenPipe and no other kind.
        broken_pipe: bool,
        /// The bytes the independent reader took, and whether it ended on a clean end of stream.
        captured: usize,
        clean_eof: bool,
        /// The reader's own close was observed.
        reader_closed: bool,
        /// The reader never attempted a read: its gate was never opened before it ended.
        unread: bool,
        /// The reader ended on a read error or an overflow.
        read_failed: bool,
    }

    /// What each shape must have shown at its end, besides the sampled flag. An unloaded write that finishes only after
    /// the reader's release, and a short or failed capture, fail here.
    fn ending_checks(shape: Shape, e: &CapEnding) -> Vec<(bool, &'static str)> {
        match shape {
            Shape::Drained => vec![
                (
                    !e.finished_gated,
                    "the loaded write was unfinished while the reader was gated",
                ),
                (
                    e.finished && !e.failed,
                    "the write completed once the reader drained",
                ),
                (
                    e.captured == PREFILL + CAPABILITY_LINE,
                    "the reader took exactly the fixed bytes",
                ),
                (e.clean_eof, "the reader ended on a clean end of stream"),
            ],
            Shape::Closed => vec![
                (
                    !e.finished_gated,
                    "the loaded write was unfinished while the reader was gated",
                ),
                (
                    e.reader_closed && e.unread,
                    "the reader ended by the intentional close and never attempted a read",
                ),
                (
                    e.captured == 0 && !e.clean_eof && !e.read_failed,
                    "the reader took nothing and showed no clean end or read failure in place of the close",
                ),
                (
                    e.finished && e.failed == e.broken_pipe,
                    "the write returned its whole input or BrokenPipe and nothing else",
                ),
            ],
            Shape::Unloaded => vec![
                (
                    e.finished_gated && !e.failed,
                    "the unloaded write completed while the reader was still gated",
                ),
                (
                    e.captured == CAPABILITY_LINE,
                    "the reader took exactly the fixed line",
                ),
                (e.clean_eof, "the reader ended on a clean end of stream"),
            ],
        }
    }

    /// The p1 result line (PC1): the closed category of the write job's return, local completion or BrokenPipe, and
    /// None for anything else.
    fn pc1_write_line(e: &CapEnding) -> Option<String> {
        let write = match (e.finished, e.failed, e.broken_pipe) {
            (true, false, false) => "completed",
            (true, true, true) => "broken-pipe",
            _ => return None,
        };
        Some(format!("pc1 p1 write={write}"))
    }

    /// One own cell of R8 on a Pool worker, with an own pipe pair and a gated own reader: the idle baseline, the load
    /// (the existing 4096-byte prefill) and then one own write of a fixed 256-byte line. A loaded write must show the
    /// first and the last positive, 250 ms apart, with the reader gated and the write unfinished, then end as drained
    /// or failed with a negative sample afterwards; the unloaded write finishes while the reader is still gated, with
    /// no positive. The verdict is the one rule, with the capability role (loaded) or the contrast role (unloaded).
    async fn capability_cell(shape: Shape) -> (Ruling, Vec<&'static str>, Option<CapEnding>) {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let Some(route) = life.published().await else {
            return (Ruling::Blocked(Reason::StartupFailed), Vec::new(), None);
        };
        let (reader, writer) = std::io::pipe().expect("an own pipe");
        let taking = Taking::start(reader, false);
        let watching = taking.clone();
        life.watch(move || watching.finished());
        let loaded = shape != Shape::Unloaded;
        let prefill = Prefill::new();
        let watching = prefill.clone();
        life.watch(move || watching.finished());
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        let Some(looker) = Looker::native(&life.shared) else {
            return (Ruling::Blocked(Reason::HandleProtocol), Vec::new(), None);
        };
        if loaded {
            prefill.offer(writer.try_clone().expect("a duplicate"));
            assert!(prefill.start(), "the duplicate was available");
            let loading = prefill.clone();
            pipe_wait(
                "the prefill completed and closed its duplicate",
                move || loading.closed.load(Ordering::SeqCst),
            )
            .await;
            assert_eq!(prefill.written.load(Ordering::SeqCst), PREFILL);
        }
        if let Err(why) = baseline(&looker).await {
            return (Ruling::Blocked(why), Vec::new(), None);
        }
        let open = std::time::Instant::now();
        let job = route.capability_job(writer);
        let vector = || capability_vector(&life.shared, &job, &taking, loaded);
        let mut sampled = if loaded {
            sample_loaded(&looker, &vector, open).await
        } else {
            sample_for(&looker, &vector, open, STALL).await
        };
        sampled.acted(open);
        // The reader's act comes only now, and the write's state at this instant is what it was while sampled.
        let finished_gated = job.finished.load(Ordering::SeqCst);
        let reader_closed = if shape == Shape::Closed {
            taking.quit.store(true, Ordering::SeqCst);
            observed_within(PIPE_WAIT, || taking.finished()).await
        } else {
            taking.release();
            observed_within(PIPE_WAIT, || taking.finished()).await;
            false
        };
        let finished = observed_within(PIPE_WAIT, || job.finished.load(Ordering::SeqCst)).await;
        let ending = CapEnding {
            finished_gated,
            finished,
            failed: job.failed.load(Ordering::SeqCst),
            broken_pipe: job.broken_pipe.load(Ordering::SeqCst),
            captured: taking.bytes().len(),
            clean_eof: taking.clean(),
            reader_closed,
            // The reader's gate opens only on a release, and the supervisor's own comes after this body.
            unread: !taking.go.load(Ordering::SeqCst),
            read_failed: taking.broke.load(Ordering::SeqCst)
                || taking.overflow.load(Ordering::SeqCst),
        };
        sampled.end(looker.look());
        let failed = unmet(ending_checks(shape, &ending));
        let role = if loaded {
            Role::Capability
        } else {
            Role::Quiet
        };
        let facts = pool_facts(
            &life.shared,
            &sampled,
            JobKind::Capability,
            Some(failed.is_empty()),
        );
        let (ruling, _, _) = conclude(life, looker, facts, role, &sampled).await;
        (ruling, failed, Some(ending))
    }

    #[tokio::test]
    async fn controls_b4_pressure_probe_capability() {
        let seen: Arc<Mutex<Option<CapEnding>>> = Arc::default();
        let sink = seen.clone();
        run_pipe_cell(async move {
            for shape in [Shape::Drained, Shape::Closed, Shape::Unloaded] {
                let (ruling, unmet, ending) = capability_cell(shape).await;
                assert_eq!(
                    ruling,
                    Ruling::Candidate,
                    "capability {shape:?}: unmet {unmet:?}"
                );
                if shape == Shape::Closed {
                    *relock(&sink) = ending;
                }
            }
        })
        .await;
        // The checks of an ending themselves, with typed endings: each shape passes its own good ending and fails the
        // named bad one.
        let drained = CapEnding {
            finished_gated: false,
            finished: true,
            failed: false,
            broken_pipe: false,
            captured: PREFILL + CAPABILITY_LINE,
            clean_eof: true,
            reader_closed: false,
            unread: false,
            read_failed: false,
        };
        // The two good Closed endings: the job returned its whole input, or the closed peer's BrokenPipe.
        let local = CapEnding {
            captured: 0,
            clean_eof: false,
            reader_closed: true,
            unread: true,
            ..drained
        };
        let closed = CapEnding {
            failed: true,
            broken_pipe: true,
            ..local
        };
        let unloaded = CapEnding {
            finished_gated: true,
            captured: CAPABILITY_LINE,
            ..drained
        };
        for (shape, good) in [
            (Shape::Drained, drained),
            (Shape::Closed, local),
            (Shape::Closed, closed),
            (Shape::Unloaded, unloaded),
        ] {
            assert!(unmet(ending_checks(shape, &good)).is_empty(), "{shape:?}");
        }
        // An unloaded write that completes only after the release, a short or failed capture, and a loaded write that
        // finished while the reader was gated all fail.
        let late = CapEnding {
            finished_gated: false,
            ..unloaded
        };
        assert!(!unmet(ending_checks(Shape::Unloaded, &late)).is_empty());
        let short = CapEnding {
            captured: PREFILL + CAPABILITY_LINE - 1,
            ..drained
        };
        assert!(!unmet(ending_checks(Shape::Drained, &short)).is_empty());
        let broken = CapEnding {
            clean_eof: false,
            ..drained
        };
        assert!(!unmet(ending_checks(Shape::Drained, &broken)).is_empty());
        let early = CapEnding {
            finished_gated: true,
            ..drained
        };
        assert!(!unmet(ending_checks(Shape::Drained, &early)).is_empty());
        let open_reader = CapEnding {
            reader_closed: false,
            ..closed
        };
        assert!(!unmet(ending_checks(Shape::Closed, &open_reader)).is_empty());
        // A Closed ending that is not one of the two good ones is refused, whatever else holds.
        for (what, bad) in [
            (
                "an unfinished job",
                CapEnding {
                    finished: false,
                    ..local
                },
            ),
            (
                "an error that is not BrokenPipe",
                CapEnding {
                    failed: true,
                    ..local
                },
            ),
            (
                "a BrokenPipe without a failure",
                CapEnding {
                    broken_pipe: true,
                    ..local
                },
            ),
            (
                "a reader that attempted a read",
                CapEnding {
                    unread: false,
                    ..closed
                },
            ),
            (
                "a clean end in place of the close",
                CapEnding {
                    clean_eof: true,
                    ..closed
                },
            ),
            (
                "a read error or an overflow",
                CapEnding {
                    read_failed: true,
                    ..closed
                },
            ),
            (
                "captured bytes",
                CapEnding {
                    captured: 1,
                    ..closed
                },
            ),
            (
                "a write finished while the reader was gated",
                CapEnding {
                    finished_gated: true,
                    ..closed
                },
            ),
        ] {
            assert!(
                !unmet(ending_checks(Shape::Closed, &bad)).is_empty(),
                "{what}"
            );
        }
        // The p1 result line maps only the two good job categories, and nothing else gets a line.
        assert_eq!(
            pc1_write_line(&local).as_deref(),
            Some("pc1 p1 write=completed")
        );
        assert_eq!(
            pc1_write_line(&closed).as_deref(),
            Some("pc1 p1 write=broken-pipe")
        );
        for bad in [
            CapEnding {
                finished: false,
                ..local
            },
            CapEnding {
                failed: true,
                ..local
            },
            CapEnding {
                broken_pipe: true,
                ..local
            },
        ] {
            assert!(pc1_write_line(&bad).is_none());
        }
        // The line comes last: after the cell, its settlement and every table.
        let line = relock(&seen).as_ref().and_then(pc1_write_line);
        pc1_emit(&[line.expect("the Closed shape ended in a closed category")]);
    }

    // ---------------------------------------------------------------- the fail-closed seam

    /// The two facts sets merged: every problem of either stays, and the first identity problem is kept.
    fn merge(a: Facts, b: Facts) -> Facts {
        Facts {
            queue_variant: a.queue_variant || b.queue_variant,
            startup_failed: a.startup_failed || b.startup_failed,
            latch: a.latch || b.latch,
            simulated: a.simulated || b.simulated,
            route_pending: a.route_pending || b.route_pending,
            not_target: a.not_target || b.not_target,
            identity: if a.identity == Identity::One {
                b.identity
            } else {
                a.identity
            },
            expired: a.expired || b.expired,
            unaccounted: a.unaccounted || b.unaccounted,
            foreign: a.foreign || b.foreign,
            sample_error: a.sample_error || b.sample_error,
            deadline: a.deadline || b.deadline,
            terminal_mismatch: a.terminal_mismatch || b.terminal_mismatch,
            stale: a.stale || b.stale,
            unclean: a.unclean || b.unclean,
        }
    }

    /// A Pool's shared record as the protocol leaves it after the one routed write: one worker started, the warm job
    /// finished and the target in the ledger. No native object exists in it.
    fn routed_pool() -> Arc<PoolShared> {
        let shared = Arc::new(PoolShared::default());
        shared.starts.store(1, Ordering::SeqCst);
        for kind in [JobKind::Warm, JobKind::Target] {
            let job = Arc::new(Job::new(kind));
            job.finished.store(kind == JobKind::Warm, Ordering::SeqCst);
            relock(&shared.ledger).push(job);
        }
        shared
    }

    /// A looker over typed outcomes and no native call: the queries and the raw wait results are taken in order. A
    /// script can make an error, a negative or a Simulated sample, never a positive, and it is never native: whatever it
    /// shows is refused as evidence. An exhausted script supplies nothing favourable: a Simulated sample and an
    /// unexpected wait, so running out of script is itself an adverse, visible fact.
    fn typed_looker(shared: &Arc<PoolShared>, queries: Vec<Sample>, raws: Vec<u32>) -> Looker {
        let queries = std::cell::RefCell::new(std::collections::VecDeque::from(queries));
        let raws = std::cell::RefCell::new(std::collections::VecDeque::from(raws));
        Looker {
            shared: shared.clone(),
            query: Box::new(move || {
                queries
                    .borrow_mut()
                    .pop_front()
                    .unwrap_or(Sample::Simulated)
            }),
            wait: Box::new(move |_| {
                wait_from_raw(raws.borrow_mut().pop_front().unwrap_or(RAW_ABANDONED))
            }),
            native: false,
        }
    }

    /// Successful scripted waits: every one reads a live worker.
    fn live_waits(steps: usize) -> Vec<u32> {
        vec![RAW_TIMEOUT; steps * 2]
    }

    fn clear_vector() -> Vector {
        Vector {
            reason: None,
            counts: true,
            parts: Vec::new(),
        }
    }

    /// Steps of a window over a looker, against a window that opened now.
    fn seam_window(looker: &Looker, steps: usize, vector: &dyn Fn() -> Vector) -> Sampled {
        let mut out = Sampled::default();
        let open = std::time::Instant::now();
        for _ in 0..steps {
            observe_step(&mut out, looker, vector, open, HOLD_CAP);
        }
        out
    }

    /// A table input, not an observation: typed negatives with no look behind them. It lets the table of the rule be
    /// read row by row; the rule itself refuses such a record as evidence.
    fn table_negatives() -> Sampled {
        let mut out = Sampled::default();
        for _ in 0..3 {
            out.take(Duration::ZERO, Sample::Negative, None);
        }
        out
    }

    /// A table input, not an observation: a span of two valid positives, written as a record with no look behind it.
    /// Only the native probe can make a positive, so this is the one way the table can be read for a loaded role.
    fn table_span() -> Sampled {
        Sampled {
            first: Some(Duration::ZERO),
            last: Some(STALL),
            positives: 2,
            ..Sampled::default()
        }
    }

    /// The seam over the probe and its facts, with no native call at all: every injection is a typed outcome driven
    /// through the same protocol-to-facts and verdict path the cells use (the looker's waits and queries, the latch, the
    /// ledger, the gate, the records, the one rule). Each yields its named refusal in the order of the rule, the
    /// handle-protocol latch survives later successes, a failed query survives later good samples, and a simulated
    /// source never makes a positive. Nothing here is an observation: every source is a typed script or a table input,
    /// and the rule refuses each of them as evidence, so no result below is a candidate. The native positive itself, and
    /// with it the invalid positives under each precedence reason, appears only in the cells that run the real probe
    /// (the capability control and the rejections).
    #[tokio::test]
    async fn controls_b4_pressure_probe_fails_closed() {
        // The raw native results map to the four waits; nothing else is a wait outcome.
        for (raw, expected) in [
            (RAW_SIGNALED, Wait::Signaled),
            (RAW_TIMEOUT, Wait::Timeout),
            (RAW_FAILED, Wait::Failed),
            (RAW_ABANDONED, Wait::Unexpected),
            (RAW_TIMEOUT + 1, Wait::Unexpected),
        ] {
            assert_eq!(wait_from_raw(raw), expected, "a raw native wait result");
        }
        // The table of the rule. These are rule-table results and not observations: with no problem and the evidence a
        // role needs, no reason applies; the rule itself still refuses a record with no native look behind it.
        let clear = Facts::NO_PROBLEM;
        let negatives = table_negatives();
        let span = table_span();
        assert!(negatives.quiet() && !negatives.spanned() && span.spanned() && !span.quiet());
        assert_eq!(first_reason(&clear, Role::Quiet, &negatives), None);
        for role in [Role::Loaded, Role::Capability] {
            assert_eq!(first_reason(&clear, role, &span), None);
            assert_eq!(
                rule(&clear, role, &span),
                Ruling::Rejected(Reason::SimulatedSource),
                "a span with no native look behind it is never evidence"
            );
        }
        assert_eq!(
            rule(&clear, Role::Quiet, &negatives),
            Ruling::Rejected(Reason::SimulatedSource),
            "negatives with no native look behind them are never evidence"
        );
        let rows = [
            (
                Facts {
                    queue_variant: true,
                    ..clear
                },
                Ruling::Blocked(Reason::QueueVariant),
            ),
            (
                Facts {
                    startup_failed: true,
                    ..clear
                },
                Ruling::Blocked(Reason::StartupFailed),
            ),
            (
                Facts {
                    latch: true,
                    ..clear
                },
                Ruling::Blocked(Reason::HandleProtocol),
            ),
            (
                Facts {
                    simulated: true,
                    ..clear
                },
                Ruling::Rejected(Reason::SimulatedSource),
            ),
            (
                Facts {
                    route_pending: true,
                    ..clear
                },
                Ruling::Blocked(Reason::RouteNotEntered),
            ),
            (
                Facts {
                    not_target: true,
                    ..clear
                },
                Ruling::Blocked(Reason::NotTheTargetLine),
            ),
            (
                Facts {
                    identity: Identity::Missing,
                    ..clear
                },
                Ruling::Blocked(Reason::NoWorker),
            ),
            (
                Facts {
                    identity: Identity::Two,
                    ..clear
                },
                Ruling::Rejected(Reason::TwoWorkers),
            ),
            (
                Facts {
                    identity: Identity::Stopped,
                    ..clear
                },
                Ruling::Rejected(Reason::WorkerStopped),
            ),
            (
                Facts {
                    identity: Identity::Replaced,
                    ..clear
                },
                Ruling::Rejected(Reason::WorkerReplaced),
            ),
            (
                Facts {
                    expired: true,
                    ..clear
                },
                Ruling::Blocked(Reason::ControlExpired),
            ),
            (
                Facts {
                    unaccounted: true,
                    ..clear
                },
                Ruling::Rejected(Reason::UnaccountedJob),
            ),
            (
                Facts {
                    foreign: true,
                    ..clear
                },
                Ruling::Rejected(Reason::ForeignIo),
            ),
            (
                Facts {
                    sample_error: true,
                    ..clear
                },
                Ruling::Blocked(Reason::SampleError),
            ),
            (
                Facts {
                    deadline: true,
                    ..clear
                },
                Ruling::Blocked(Reason::DeadlineBeforeRelease),
            ),
            (
                Facts {
                    terminal_mismatch: true,
                    ..clear
                },
                Ruling::Blocked(Reason::TerminalMismatch),
            ),
            (
                Facts {
                    stale: true,
                    ..clear
                },
                Ruling::Blocked(Reason::StaleFlag),
            ),
            (
                Facts {
                    unclean: true,
                    ..clear
                },
                Ruling::Blocked(Reason::TeardownUnclean),
            ),
        ];
        // Each row, and every pair of rows: the earlier row is the reported one, in every role that has its evidence.
        for (facts, expected) in &rows {
            assert_eq!(rule(facts, Role::Quiet, &negatives), *expected, "{facts:?}");
            assert_eq!(rule(facts, Role::Loaded, &span), *expected, "{facts:?}");
        }
        for (i, (early, expected)) in rows.iter().enumerate() {
            for (late, _) in &rows[i + 1..] {
                assert_eq!(
                    rule(&merge(*early, *late), Role::Quiet, &negatives),
                    *expected,
                    "{early:?} against {late:?}"
                );
            }
        }
        // What each role needs, and that negatives alone never make a loaded or capability role.
        let none = Sampled::default();
        for (role, why) in [
            (Role::Loaded, Reason::NoPositiveSample),
            (Role::Capability, Reason::CapabilityMissing),
        ] {
            assert_eq!(rule(&clear, role, &none), Ruling::Blocked(why));
            assert_eq!(rule(&clear, role, &negatives), Ruling::Blocked(why));
        }
        assert_eq!(
            rule(&clear, Role::Quiet, &none),
            Ruling::Blocked(Reason::ContrastMissing)
        );
        // The deadline is the reason in every role when the cap passed, the action was late or the scope margin was
        // missed, also with no evidence at all (an empty contrast record is not a missing contrast then). Earlier
        // handle, route and query failures stay primary.
        let past = std::time::Instant::now()
            .checked_sub(HOLD_CAP + Duration::from_secs(1))
            .expect("a clock that has run for seconds");
        let mut late = table_negatives();
        late.acted(past);
        let mut empty = Sampled::default();
        empty.acted(past);
        for role in [Role::Loaded, Role::Capability, Role::Quiet] {
            for record in [&late, &empty] {
                assert_eq!(
                    rule(&clear, role, record),
                    Ruling::Blocked(Reason::DeadlineBeforeRelease),
                    "{role:?}"
                );
            }
            let margin = Facts {
                deadline: true,
                ..clear
            };
            assert_eq!(
                rule(&margin, role, &none),
                Ruling::Blocked(Reason::DeadlineBeforeRelease),
                "{role:?}: a missed scope margin with no evidence"
            );
            let failed = Facts {
                sample_error: true,
                deadline: true,
                ..clear
            };
            assert_eq!(
                rule(&failed, role, &empty),
                Ruling::Blocked(Reason::SampleError),
                "{role:?}: a failed query stays primary"
            );
        }
        // The terminal sample through the conversion the cells use. A live positive with the independent terminal checks
        // passed is the stale flag and not a missing sample; failed checks or no live sample at all is the mismatch.
        let span_fn: fn() -> Sampled = table_span;
        let negatives_fn: fn() -> Sampled = table_negatives;
        for (role, base, terminal, checks, expected) in [
            (
                Role::Loaded,
                span_fn,
                Terminal::Positive,
                true,
                Some(Reason::StaleFlag),
            ),
            (
                Role::Loaded,
                span_fn,
                Terminal::Positive,
                false,
                Some(Reason::TerminalMismatch),
            ),
            (
                Role::Loaded,
                span_fn,
                Terminal::Untaken,
                true,
                Some(Reason::TerminalMismatch),
            ),
            (Role::Loaded, span_fn, Terminal::Negative, true, None),
            (
                Role::Quiet,
                negatives_fn,
                Terminal::Positive,
                true,
                Some(Reason::StaleFlag),
            ),
            (
                Role::Quiet,
                negatives_fn,
                Terminal::Untaken,
                true,
                Some(Reason::TerminalMismatch),
            ),
            (Role::Quiet, negatives_fn, Terminal::Negative, true, None),
        ] {
            let sampled = Sampled { terminal, ..base() };
            let facts = pool_facts(&routed_pool(), &sampled, JobKind::Target, Some(checks));
            assert_eq!(
                first_reason(&facts, role, &sampled),
                expected,
                "{role:?} {terminal:?} checks {checks}"
            );
        }
        // The same path, from typed protocol outcomes: a Pool record, a looker, the window, the facts, the rule.
        let verdict = |pool: &Arc<PoolShared>, role: Role, sampled: &Sampled| {
            rule(
                &pool_facts(pool, sampled, JobKind::Target, None),
                role,
                sampled,
            )
        };
        // A failed query is a sample error, alone and under a vector that changed around every sample.
        let pool = routed_pool();
        let looker = typed_looker(
            &pool,
            vec![Sample::Error, Sample::Negative, Sample::Negative],
            live_waits(3),
        );
        let seen = seam_window(&looker, 3, &clear_vector);
        assert!(seen.sample_error && seen.negatives == 2 && seen.positives == 0 && seen.synthetic);
        assert_eq!(
            verdict(&pool, Role::Loaded, &seen),
            Ruling::Blocked(Reason::SampleError)
        );
        let steps = std::cell::Cell::new(0usize);
        let moving = || {
            steps.set(steps.get() + 1);
            Vector {
                reason: None,
                counts: true,
                parts: vec![steps.get()],
            }
        };
        let pool = routed_pool();
        let looker = typed_looker(
            &pool,
            vec![Sample::Error, Sample::Negative, Sample::Negative],
            live_waits(3),
        );
        let seen = seam_window(&looker, 3, &moving);
        assert!(seen.discarded == 3 && seen.negatives == 0 && seen.sample_error);
        assert_eq!(
            verdict(&pool, Role::Loaded, &seen),
            Ruling::Blocked(Reason::SampleError),
            "an error under a changed vector survives the discard"
        );
        // One record over every look of a cell: an error under a vector that changes, and then only good samples, or
        // good samples and then an error. No later sample repairs it, in any role.
        for (script, first_moves) in [
            (
                vec![
                    Sample::Error,
                    Sample::Negative,
                    Sample::Negative,
                    Sample::Negative,
                ],
                true,
            ),
            (
                vec![Sample::Negative, Sample::Negative, Sample::Error],
                false,
            ),
        ] {
            let pool = routed_pool();
            let looker = typed_looker(&pool, script, live_waits(4));
            let mut one = Sampled::default();
            let open = std::time::Instant::now();
            for step in 0..3 {
                if first_moves && step == 0 {
                    observe_step(&mut one, &looker, &moving, open, HOLD_CAP);
                } else {
                    observe_step(&mut one, &looker, &clear_vector, open, HOLD_CAP);
                }
            }
            assert!(one.sample_error && !one.quiet() && !one.spanned());
            for role in [Role::Loaded, Role::Capability, Role::Quiet] {
                assert_eq!(
                    verdict(&pool, role, &one),
                    Ruling::Blocked(Reason::SampleError),
                    "{role:?}: a later good sample does not repair a failed query"
                );
            }
        }
        // A negative taken under an invalid vector proves nothing.
        let mut under = Sampled::default();
        under.take(Duration::ZERO, Sample::Negative, Some(Reason::ForeignIo));
        assert!(under.negatives == 0 && !under.broken && !under.quiet());
        // The waits before and after a query: failed or unexpected latches for good, signaled is a stopped worker, and
        // a failed one outranks a stopped one. Every script is padded with successful waits, which cannot clear it.
        for (raws, expected, latched) in [
            (
                vec![RAW_FAILED],
                Ruling::Blocked(Reason::HandleProtocol),
                true,
            ),
            (
                vec![RAW_TIMEOUT, RAW_ABANDONED],
                Ruling::Blocked(Reason::HandleProtocol),
                true,
            ),
            (
                vec![RAW_SIGNALED, RAW_FAILED],
                Ruling::Blocked(Reason::HandleProtocol),
                true,
            ),
            (
                vec![RAW_SIGNALED],
                Ruling::Rejected(Reason::WorkerStopped),
                false,
            ),
            (
                vec![RAW_TIMEOUT, RAW_SIGNALED],
                Ruling::Rejected(Reason::WorkerStopped),
                false,
            ),
        ] {
            let pool = routed_pool();
            let looker = typed_looker(
                &pool,
                vec![Sample::Negative; 4],
                [raws, live_waits(4)].concat(),
            );
            let seen = seam_window(&looker, 4, &clear_vector);
            assert_eq!(verdict(&pool, Role::Loaded, &seen), expected);
            assert_eq!(
                pool.latch.load(Ordering::SeqCst),
                latched,
                "a later successful wait cannot clear the latch"
            );
            assert!(
                seen.discarded > 0,
                "a sample of a worker not read live is no sample"
            );
        }
        // The worker identity, from the start and stop counts.
        for (starts, stops, expected) in [
            (0, 0, Ruling::Blocked(Reason::NoWorker)),
            (2, 0, Ruling::Rejected(Reason::TwoWorkers)),
            (1, 1, Ruling::Rejected(Reason::WorkerStopped)),
            (2, 1, Ruling::Rejected(Reason::WorkerReplaced)),
        ] {
            let pool = routed_pool();
            pool.starts.store(starts, Ordering::SeqCst);
            pool.stops.store(stops, Ordering::SeqCst);
            assert_eq!(verdict(&pool, Role::Loaded, &Sampled::default()), expected);
        }
        // The ledger: an expired control job, an unfinished warm job, an extra job and a foreign read.
        let pool = routed_pool();
        pool.jobs()[0].expired.store(true, Ordering::SeqCst);
        assert_eq!(
            verdict(&pool, Role::Loaded, &Sampled::default()),
            Ruling::Blocked(Reason::ControlExpired)
        );
        let pool = routed_pool();
        pool.jobs()[0].finished.store(false, Ordering::SeqCst);
        assert_eq!(
            verdict(&pool, Role::Loaded, &Sampled::default()),
            Ruling::Rejected(Reason::UnaccountedJob)
        );
        for (kind, expected) in [
            (JobKind::Gate, Reason::UnaccountedJob),
            (JobKind::Foreign, Reason::ForeignIo),
        ] {
            let pool = routed_pool();
            relock(&pool.ledger).insert(1, Arc::new(Job::new(kind)));
            assert_eq!(
                verdict(&pool, Role::Loaded, &Sampled::default()),
                Ruling::Rejected(expected)
            );
        }
        // The gate: the route was not entered, the line was not the target, the scope margin was missed (with and
        // without any evidence).
        for (gate, role, record, expected) in [
            (
                GateState {
                    route_pending: true,
                    ..GateState::default()
                },
                Role::Loaded,
                table_negatives(),
                Ruling::Blocked(Reason::RouteNotEntered),
            ),
            (
                GateState {
                    not_target: true,
                    ..GateState::default()
                },
                Role::Loaded,
                table_negatives(),
                Ruling::Blocked(Reason::NotTheTargetLine),
            ),
            (
                GateState {
                    margin_missed: true,
                    ..GateState::default()
                },
                Role::Quiet,
                table_negatives(),
                Ruling::Blocked(Reason::DeadlineBeforeRelease),
            ),
            (
                GateState {
                    margin_missed: true,
                    ..GateState::default()
                },
                Role::Quiet,
                Sampled::default(),
                Ruling::Blocked(Reason::DeadlineBeforeRelease),
            ),
        ] {
            let pool = routed_pool();
            let facts = with_gate(
                pool_facts(&pool, &record, JobKind::Target, None),
                &Mutex::new(gate),
            );
            assert_eq!(rule(&facts, role, &record), expected);
        }
        // The release: the recorded opening and the FIRST actual release decide, at the exact hold cap. Just inside and
        // exactly on the cap are in time; one millisecond past it is a deadline and an abort. A query or handle failure
        // stays primary. The records are table inputs, so an in-time release is still refused as a simulated source.
        let t0 = std::time::Instant::now();
        let released = |after: Duration, abort: bool| {
            let mut state = GateState {
                opened: Some(t0),
                ..GateState::default()
            };
            state.record_release(t0 + after, abort);
            state
        };
        for (after, late) in [
            (Duration::ZERO, false),
            (HOLD_CAP - Duration::from_millis(1), false),
            (HOLD_CAP, false),
            (HOLD_CAP + Duration::from_millis(1), true),
            (HOLD_CAP * 2, true),
        ] {
            let state = released(after, false);
            assert_eq!(
                (state.late_release, state.aborted, state.released_at),
                (late, late, Some(t0 + after)),
                "{after:?}"
            );
            for (role, record) in [
                (Role::Loaded, table_span()),
                (Role::Quiet, table_negatives()),
            ] {
                let base = || {
                    with_gate(
                        pool_facts(&routed_pool(), &record, JobKind::Target, None),
                        &Mutex::new(released(after, false)),
                    )
                };
                let facts = base();
                assert_eq!(facts.deadline, late, "{role:?} {after:?}");
                assert_eq!(
                    rule(&facts, role, &record),
                    if late {
                        Ruling::Blocked(Reason::DeadlineBeforeRelease)
                    } else {
                        Ruling::Rejected(Reason::SimulatedSource)
                    },
                    "{role:?} {after:?}"
                );
                for (broken, why) in [
                    (
                        Facts {
                            sample_error: true,
                            ..base()
                        },
                        Reason::SampleError,
                    ),
                    (
                        Facts {
                            latch: true,
                            ..base()
                        },
                        Reason::HandleProtocol,
                    ),
                ] {
                    assert_eq!(
                        first_reason(&broken, role, &record),
                        Some(why),
                        "{role:?} {after:?}: the earlier failure stays primary"
                    );
                }
            }
        }
        // The first release is kept: a later call neither moves the instant nor clears a late classification, and a
        // release before any opening is never late.
        let mut state = released(HOLD_CAP + Duration::from_millis(1), false);
        state.record_release(t0, false);
        assert_eq!(
            (state.late_release, state.aborted, state.released_at),
            (true, true, Some(t0 + HOLD_CAP + Duration::from_millis(1)))
        );
        let mut state = GateState::default();
        state.record_release(t0 + HOLD_CAP * 4, false);
        assert!(!state.late_release && !state.aborted);
        // A simulated sample is refused in every role, with every other fact favourable, and makes no positive.
        let pool = routed_pool();
        let looker = typed_looker(&pool, vec![Sample::Simulated; 3], live_waits(3));
        let seen = seam_window(&looker, 3, &clear_vector);
        assert!(seen.simulated && seen.positives == 0 && !seen.spanned());
        for role in [Role::Loaded, Role::Capability, Role::Quiet] {
            assert_eq!(
                verdict(&pool, role, &seen),
                Ruling::Rejected(Reason::SimulatedSource)
            );
        }
        // A favourable script: all-negative samples, successful waits, a favourable Pool and a favourable terminal
        // ending, in every role. It is synthetic, so it is never evidence and never a candidate; its record shows no
        // contrast and no span.
        let pool = routed_pool();
        let looker = typed_looker(&pool, vec![Sample::Negative; 6], live_waits(6));
        let mut seen = seam_window(&looker, 3, &clear_vector);
        seen.end(looker.look());
        assert!(seen.synthetic && !seen.native() && seen.negatives == 3);
        assert_eq!(seen.terminal, Terminal::Negative);
        for (role, why) in [
            (Role::Loaded, Reason::NoPositiveSample),
            (Role::Capability, Reason::CapabilityMissing),
            (Role::Quiet, Reason::ContrastMissing),
        ] {
            let facts = pool_facts(&pool, &seen, JobKind::Target, Some(true));
            assert_eq!(
                rule(&facts, role, &seen),
                Ruling::Blocked(why),
                "{role:?}: a scripted source is refused as evidence"
            );
        }
        // An exhausted script supplies nothing favourable: it is a simulated sample and an unexpected wait.
        let pool = routed_pool();
        let looker = typed_looker(&pool, vec![], vec![]);
        let seen = seam_window(&looker, 3, &clear_vector);
        assert!(seen.simulated && seen.negatives == 0 && pool.latch.load(Ordering::SeqCst));
        for role in [Role::Loaded, Role::Capability, Role::Quiet] {
            assert_eq!(
                verdict(&pool, role, &seen),
                Ruling::Blocked(Reason::HandleProtocol),
                "{role:?}"
            );
        }
        // The terminal sample: only a live sample is one; an error, a failed wait and a missing sample are not.
        for (looked, terminal, mismatch, sample_error, simulated) in [
            (
                Looked {
                    sample: Sample::Negative,
                    live: true,
                    native: false,
                },
                Terminal::Negative,
                false,
                false,
                false,
            ),
            (
                Looked {
                    sample: Sample::Negative,
                    live: false,
                    native: false,
                },
                Terminal::Untaken,
                true,
                false,
                false,
            ),
            (
                Looked {
                    sample: Sample::Error,
                    live: true,
                    native: false,
                },
                Terminal::Untaken,
                true,
                true,
                false,
            ),
            (
                Looked {
                    sample: Sample::Simulated,
                    live: true,
                    native: false,
                },
                Terminal::Untaken,
                true,
                false,
                true,
            ),
        ] {
            let mut sampled = Sampled::default();
            sampled.end(looked);
            let facts = pool_facts(&routed_pool(), &sampled, JobKind::Target, Some(true));
            assert_eq!(sampled.terminal, terminal);
            assert_eq!(
                (
                    facts.terminal_mismatch,
                    facts.stale,
                    facts.sample_error,
                    facts.simulated
                ),
                (mismatch, false, sample_error, simulated)
            );
        }
        // The lifecycle records: a startup failure, the queue variant, a missing record and a latched wait.
        let latched = LifecycleRecord {
            latch: true,
            observed: true,
            shutdown_returned: true,
            ..LifecycleRecord::default()
        };
        let clean = LifecycleRecord {
            observed: true,
            shutdown_returned: true,
            ..LifecycleRecord::default()
        };
        for (record, expected) in [
            (
                Some(LifecycleRecord::failed_start(false)),
                Ruling::Blocked(Reason::StartupFailed),
            ),
            (
                Some(LifecycleRecord::failed_start(true)),
                Ruling::Blocked(Reason::QueueVariant),
            ),
            (None, Ruling::Blocked(Reason::TeardownUnclean)),
            (Some(latched), Ruling::Blocked(Reason::HandleProtocol)),
        ] {
            let mut facts = Facts::NO_PROBLEM;
            apply_record(&mut facts, record.as_ref());
            assert_eq!(rule(&facts, Role::Quiet, &negatives), expected);
        }
        let mut facts = Facts::NO_PROBLEM;
        apply_record(&mut facts, Some(&clean));
        assert_eq!(
            first_reason(&facts, Role::Quiet, &negatives),
            None,
            "a clean record is no reason; it is not evidence"
        );
        // The exit wait: only Signaled is an exit; failed and unexpected latch; Timeout is unconfirmed; the latch stays.
        let pool = PoolShared::default();
        assert!(exit_outcome(&pool, Wait::Signaled) && !pool.latch.load(Ordering::SeqCst));
        assert!(!exit_outcome(&pool, Wait::Timeout) && !pool.latch.load(Ordering::SeqCst));
        assert!(!exit_outcome(&pool, Wait::Failed) && pool.latch.load(Ordering::SeqCst));
        assert!(exit_outcome(&pool, Wait::Signaled) && pool.latch.load(Ordering::SeqCst));
        let pool = PoolShared::default();
        assert!(!exit_outcome(&pool, Wait::Unexpected) && pool.latch.load(Ordering::SeqCst));
        // A start callback whose duplication fails latches, opens nothing and keeps no handle; with no retained
        // handle a looker cannot exist, so a handle can never be used after it closed.
        let pool = Arc::new(PoolShared::default());
        pool.callback_fails.store(true, Ordering::SeqCst);
        pool.on_start();
        assert!(pool.latch.load(Ordering::SeqCst) && pool.primary().is_none());
        assert_eq!(
            pool.counts.opened(),
            0,
            "no handle was opened by a failed callback"
        );
        assert!(Looker::native(&pool).is_none());
        // The idle baseline refuses a failed query, a simulation, a failed wait, a stopped worker, an exhausted script
        // and an all-negative script (a script is never a native baseline).
        for (queries, raws, expected) in [
            (vec![Sample::Error], live_waits(1), Err(Reason::SampleError)),
            (
                vec![Sample::Simulated],
                live_waits(1),
                Err(Reason::SimulatedSource),
            ),
            (vec![], vec![RAW_FAILED], Err(Reason::HandleProtocol)),
            (vec![], vec![RAW_SIGNALED], Err(Reason::WorkerStopped)),
            (vec![], vec![], Err(Reason::HandleProtocol)),
            (
                vec![Sample::Negative; 3],
                live_waits(3),
                Err(Reason::SimulatedSource),
            ),
        ] {
            let pool = routed_pool();
            assert_eq!(
                baseline(&typed_looker(&pool, queries, raws)).await,
                expected
            );
        }
        // The sharded queue variable.
        for (value, refused) in [
            (None, false),
            (Some(""), false),
            (Some("0"), false),
            (Some("1"), true),
            (Some("true"), true),
        ] {
            assert_eq!(sharded_queue(value.map(Into::into)), refused, "{value:?}");
        }
        // Only the exact permitted call is the target line.
        assert!(is_target_line(&call_line(
            "echo",
            json!({"message": "synthetic"})
        )));
        assert!(!is_target_line(&call_line(
            "echo",
            json!({"message": "synthetic", "pad": "x"})
        )));
        assert!(!is_target_line(&call_line(
            "other",
            json!({"message": "synthetic"})
        )));
        let mut unterminated = call_line("echo", json!({"message": "synthetic"}));
        unterminated.pop();
        assert!(!is_target_line(&unterminated));
        let double = [
            call_line("echo", json!({"message": "synthetic"})),
            call_line("echo", json!({"message": "synthetic"})),
        ]
        .concat();
        assert!(!is_target_line(&double));
        assert!(!is_target_line(b""));
        // The release record of an occupying job: only an observed disposition releases it, a late one still does and
        // voids the control, an unobserved one releases nothing. The resource-bearing release, with both real job kinds
        // under the supervisor's callback, is the teardown selector's.
        let job = Job::new(JobKind::Gate);
        *relock(&job.started_at) = Some(std::time::Instant::now());
        assert!(!job.plan_release(false));
        assert!(job.expired.load(Ordering::SeqCst) && !job.release.load(Ordering::SeqCst));
        let job = Job::new(JobKind::Gate);
        assert!(job.plan_release(true));
        assert!(
            job.expired.load(Ordering::SeqCst) && job.release.load(Ordering::SeqCst),
            "a job that never started cannot be released in time, but the observed disposition releases it"
        );
        let job = Job::new(JobKind::Gate);
        *relock(&job.started_at) = Some(std::time::Instant::now());
        assert!(job.plan_release(true));
        assert!(!job.expired.load(Ordering::SeqCst) && job.peer_done.load(Ordering::SeqCst));
        // What the job saw of the peer when it gave the worker back: nothing without a witness.
        let job = Job::new(JobKind::Gate);
        job.free();
        assert_eq!(*relock(&job.freed), None);
        job.witness(|| true);
        job.free();
        assert_eq!(*relock(&job.freed), Some(true));
        // C1 and C5: the eligible result and the terminal predicates of the closed cells, as pure functions of the
        // recorded categories with no live I/O. Every named case below must be refused.
        let t0 = std::time::Instant::now();
        let base = Tally::default();
        let line = 64;
        let ended = |kind: FlushKind| FlushEnd {
            at: t0 + Duration::from_millis(10),
            kind,
            tally: Tally {
                write_attempts: 1,
                accepted: line,
                flushed: u32::from(kind == FlushKind::Completed),
                flush_failed: u32::from(kind != FlushKind::Completed),
                ..Tally::default()
            },
            shutdowns: 0,
        };
        let gate = |flushed: Option<FlushEnd>| GateState {
            handoff: Some(line),
            opened: Some(t0),
            flushed,
            ..GateState::default()
        };
        let altered = |kind: FlushKind, change: &dyn Fn(&mut FlushEnd)| {
            let mut end = ended(kind);
            change(&mut end);
            gate(Some(end))
        };
        for kind in [FlushKind::BrokenPipe, FlushKind::Completed] {
            assert_eq!(
                eligible(&gate(Some(ended(kind))), &base, t0),
                Some(kind),
                "{kind:?}"
            );
        }
        let broken = FlushKind::BrokenPipe;
        for (what, bad) in [
            ("an unrelated failure", gate(Some(ended(FlushKind::Other)))),
            ("no result", gate(None)),
            (
                "a close before the full handoff",
                GateState {
                    handoff: None,
                    ..gate(Some(ended(broken)))
                },
            ),
            (
                "no recorded opening",
                GateState {
                    opened: None,
                    ..gate(Some(ended(broken)))
                },
            ),
            (
                "a partial handoff",
                GateState {
                    handoff: Some(line - 1),
                    ..gate(Some(ended(broken)))
                },
            ),
            (
                "a shutdown result before it",
                altered(broken, &|e: &mut FlushEnd| e.shutdowns = 1),
            ),
            (
                "a second write",
                altered(broken, &|e: &mut FlushEnd| e.tally.write_attempts = 2),
            ),
            (
                "a failed write",
                altered(broken, &|e: &mut FlushEnd| e.tally.write_failed = 1),
            ),
            (
                "more bytes accepted",
                altered(broken, &|e: &mut FlushEnd| e.tally.accepted += 1),
            ),
            (
                "an intervening completed flush",
                altered(broken, &|e: &mut FlushEnd| e.tally.flushed = 1),
            ),
            (
                "a failure at the write deadline",
                altered(broken, &|e: &mut FlushEnd| e.at = t0 + WRITE_DEADLINE),
            ),
            (
                "a failure at the call bound",
                GateState {
                    opened: Some(t0 + Duration::from_secs(4)),
                    ..altered(broken, &|e: &mut FlushEnd| e.at = t0 + CALL_BOUND)
                },
            ),
        ] {
            assert_eq!(eligible(&bad, &base, t0), None, "{what}");
        }
        // Only the peer's own exit as the first close makes the closed-channel failure the peer's close.
        for (end, first, expected) in [
            (CallEnd::Closed, Some(SynthClose::Exited), true),
            (CallEnd::Closed, Some(SynthClose::Shutdown), false),
            (CallEnd::Closed, Some(SynthClose::WriteStalled), false),
            (CallEnd::Closed, None, false),
            (CallEnd::Succeeded, Some(SynthClose::Exited), false),
            (CallEnd::Refused, Some(SynthClose::Exited), false),
            (CallEnd::Pending, Some(SynthClose::Exited), false),
        ] {
            assert_eq!(closed_call(end, first), expected, "{end:?} {first:?}");
        }
        // The normal Foreign cell's terminal predicate: it refuses each missing fact whatever the rejection said.
        let good = Closure {
            held: true,
            quit_unread: true,
            quit_release: true,
            one_start_stop: true,
            one_target: true,
            flush: Some(broken),
            call_closed: true,
        };
        assert!(unmet(closure_checks(&good)).is_empty());
        for (what, bad) in [
            (
                "a Foreign that finished early or never held",
                Closure {
                    held: false,
                    ..good
                },
            ),
            (
                "an unplanned close, a read, a delivery or an open reader",
                Closure {
                    quit_unread: false,
                    ..good
                },
            ),
            (
                "a drained peer in place of the Quit",
                Closure {
                    quit_release: false,
                    ..good
                },
            ),
            (
                "a second or missing worker start or stop",
                Closure {
                    one_start_stop: false,
                    ..good
                },
            ),
            (
                "a second or missing Target entry",
                Closure {
                    one_target: false,
                    ..good
                },
            ),
            (
                "no eligible flush result with the rejection still correct",
                Closure {
                    flush: None,
                    ..good
                },
            ),
            (
                "a local completion in place of the target's own error",
                Closure {
                    flush: Some(FlushKind::Completed),
                    ..good
                },
            ),
            (
                "a call that did not fail on the closed connection",
                Closure {
                    call_closed: false,
                    ..good
                },
            ),
        ] {
            assert!(!unmet(closure_checks(&bad)).is_empty(), "{what}");
        }
        // The loaded reader-closed cell's terminal predicate: exactly one eligible outcome, and a failed call.
        for (flush, expected) in [
            (Some(broken), true),
            (Some(FlushKind::Completed), true),
            (Some(FlushKind::Other), false),
            (None, false),
        ] {
            let checks = closed_ending(CallEnd::Closed, Some(SynthClose::Exited), flush, 0);
            assert_eq!(unmet(checks).is_empty(), expected, "{flush:?}");
        }
        for (what, call, first, replies) in [
            (
                "a successful call after nonreceipt",
                CallEnd::Succeeded,
                Some(SynthClose::Exited),
                0,
            ),
            (
                "a deadline only",
                CallEnd::Pending,
                Some(SynthClose::Exited),
                0,
            ),
            (
                "another refusal",
                CallEnd::Refused,
                Some(SynthClose::Exited),
                0,
            ),
            (
                "a shutdown or an unplanned close",
                CallEnd::Closed,
                Some(SynthClose::Shutdown),
                0,
            ),
            ("a reply", CallEnd::Closed, Some(SynthClose::Exited), 1),
        ] {
            let checks = closed_ending(call, first, Some(broken), replies);
            assert!(!unmet(checks).is_empty(), "{what}");
        }
        // The p4 and p9 result lines: the closed call with an eligible flush category, and nothing else gets a line.
        for (key, modern, ended, completed_ok, expected) in [
            (
                "p4",
                false,
                (CallEnd::Closed, Some(broken)),
                false,
                Some("pc1 p4 modern=false call=closed flush=broken-pipe"),
            ),
            (
                "p4",
                true,
                (CallEnd::Closed, Some(broken)),
                false,
                Some("pc1 p4 modern=true call=closed flush=broken-pipe"),
            ),
            (
                "p9",
                false,
                (CallEnd::Closed, Some(FlushKind::Completed)),
                true,
                Some("pc1 p9 modern=false call=closed flush=completed"),
            ),
            (
                "p9",
                true,
                (CallEnd::Closed, Some(broken)),
                true,
                Some("pc1 p9 modern=true call=closed flush=broken-pipe"),
            ),
            (
                "p4",
                false,
                (CallEnd::Closed, Some(FlushKind::Completed)),
                false,
                None,
            ),
            (
                "p9",
                false,
                (CallEnd::Closed, Some(FlushKind::Other)),
                true,
                None,
            ),
            ("p9", false, (CallEnd::Closed, None), true, None),
            ("p9", true, (CallEnd::Succeeded, Some(broken)), true, None),
            ("p9", true, (CallEnd::Pending, Some(broken)), true, None),
            ("p9", true, (CallEnd::Refused, Some(broken)), true, None),
        ] {
            assert_eq!(
                pc1_closed_line(key, modern, ended, completed_ok).as_deref(),
                expected,
                "{key} {modern} {ended:?}"
            );
        }
    }

    // ---------------------------------------------------------------- the teardown paths

    /// Runs one body under a supervisor of its own and hands back what the body returned and what the supervisor read
    /// of its actors.
    async fn under_supervisor<T: 'static>(
        body: impl Future<Output = T> + 'static,
    ) -> (Option<T>, PipeCompletion) {
        let stored: Arc<Mutex<Option<T>>> = Arc::default();
        let slot = stored.clone();
        let completion = observe_pipe_cell(async move {
            let made = body.await;
            *relock(&slot) = Some(made);
        })
        .await;
        let made = relock(&stored).take();
        (made, completion)
    }

    /// The query of the retained worker replaced by a failure: the waits stay native and the sample is an error.
    fn failing_looker(shared: &Arc<PoolShared>) -> Looker {
        let waiter = shared.primary().expect("the retained worker");
        Looker {
            shared: shared.clone(),
            query: Box::new(|| Sample::Error),
            wait: Box::new(move |millis| waiter.wait(millis)),
            native: true,
        }
    }

    /// The native query, but the one numbered query takes this long: an observer delayed inside the window.
    fn lagged(shared: &Arc<PoolShared>, which: usize, delay: Duration) -> Looker {
        let worker = shared.primary().expect("the retained worker");
        let waiter = worker.clone();
        let calls = std::cell::Cell::new(0usize);
        Looker {
            shared: shared.clone(),
            query: Box::new(move || {
                let n = calls.get();
                calls.set(n + 1);
                if n == which {
                    std::thread::sleep(delay);
                }
                worker.sample()
            }),
            wait: Box::new(move |millis| waiter.wait(millis)),
            native: true,
        }
    }

    /// The Gateway-free window: an own pipe pair, a gated own reader, the existing prefill (optional, one fixed write),
    /// and the observer wrapper that the cell itself polls as the writer task would. It is the actual resource state of
    /// an open window (a wrapper, a routed write, a gate, a peer, a prefill) without a Gateway, as the teardown selector
    /// needs. No second load exists: the target line is the only other write the rig makes.
    struct Bare {
        life: Owner,
        route: RouteHandle,
        looker: Looker,
        taking: Arc<Taking>,
        prefill: Option<Arc<Prefill>>,
        gate: Arc<Mutex<GateState>>,
        tally: Arc<Mutex<Tally>>,
        base: Tally,
        writer: Observed,
        /// The reply pipe's two ends, held only so that neither closes.
        _keep: Box<dyn std::any::Any>,
    }

    impl Bare {
        async fn new(loaded: bool) -> Result<Self, Reason> {
            let life =
                Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
            let gate: Arc<Mutex<GateState>> = Arc::default();
            let released = gate.clone();
            register_release(move || release_gate(&released, true));
            let (read_end, write_end) = std::io::pipe().expect("an own pipe");
            let (out_read, out_write) = std::io::pipe().expect("an own pipe");
            let taking = Taking::start(read_end, false);
            let watching = taking.clone();
            life.watch(move || watching.finished());
            let prefill = loaded.then(Prefill::new);
            if let Some(p) = &prefill {
                let watching = p.clone();
                life.watch(move || watching.finished());
                p.offer(write_end.try_clone().expect("a duplicate"));
            }
            let Some(route) = life.published().await else {
                return Err(Reason::StartupFailed);
            };
            let warmed = route.warm();
            let shared = life.shared.clone();
            pipe_wait(
                "the Pool's one worker started and finished the warm job",
                move || warmed.finished.load(Ordering::SeqCst) && shared.primary().is_some(),
            )
            .await;
            let Some(looker) = Looker::native(&life.shared) else {
                return Err(Reason::HandleProtocol);
            };
            if let Some(p) = &prefill {
                assert!(p.start(), "the duplicate was available");
                let loading = p.clone();
                pipe_wait(
                    "the prefill completed and closed its duplicate",
                    move || loading.closed.load(Ordering::SeqCst),
                )
                .await;
                assert_eq!(p.written.load(Ordering::SeqCst), PREFILL);
            }
            let (stdin, stdout) =
                crate::spawn::wrap_real(OwnedHandle::from(write_end), OwnedHandle::from(out_read))
                    .expect("the production pipe wrapper");
            let tally = new_tally();
            let base = relock(&tally).clone();
            let writer = Observed {
                inner: Counting {
                    inner: stdin,
                    tally: tally.clone(),
                },
                gate: gate.clone(),
                route: route.clone(),
            };
            Ok(Self {
                life,
                route,
                looker,
                taking,
                prefill,
                gate,
                tally,
                base,
                writer,
                _keep: Box::new((stdout, out_write)),
            })
        }

        /// The arming fact this rig can check: an idle baseline of three consecutive live negative samples.
        async fn arm(&self) -> Result<(), Reason> {
            baseline(&self.looker).await
        }

        fn poll_line(&mut self, line: &[u8]) -> Poll<io::Result<usize>> {
            let mut cx = Context::from_waker(Waker::noop());
            Pin::new(&mut self.writer).poll_write(&mut cx, line)
        }

        fn vector(&self) -> Vector {
            let recipient = || {
                let received = self.taking.bytes().len();
                (received, received == 0 && !self.taking.finished())
            };
            window_vector(&WindowCx {
                shared: &self.life.shared,
                gate: &self.gate,
                tally: &self.tally,
                base: &self.base,
                prefill: self.prefill.as_deref(),
                recipient: &recipient,
            })
        }

        /// The loaded window of the shared driver, with the gated own reader as the recipient. `died` (`PeerDies` only)
        /// receives the passive finished observation of the reader, read in the close action before its quit request and
        /// the gate's release; a path that never closes leaves it untouched, so it stays unobserved.
        async fn window(&self, release: bool, died: Option<&AtomicBool>) -> Sampled {
            let go = || self.taking.release();
            let quit = || {
                if let Some(seen) = died {
                    seen.store(self.taking.finished(), Ordering::SeqCst);
                }
                self.taking.quit.store(true, Ordering::SeqCst);
            };
            let closed = || self.taking.finished();
            let acts = Acts {
                release: &go,
                close: &quit,
                closed: &closed,
            };
            let vector = || self.vector();
            loaded_window(&self.gate, &self.looker, &vector, &acts, release).await
        }

        /// The window of the unloaded contrast, with the one abort and the reader's close. The gate is aborted at once;
        /// an unobserved close is carried in the record.
        async fn contrast_window(&self) -> Sampled {
            let Some(open) = window_open(&self.gate) else {
                return Sampled::default();
            };
            let vector = || self.vector();
            let mut sampled = sample_for(&self.looker, &vector, open, STALL).await;
            sampled.acted(open);
            self.taking.quit.store(true, Ordering::SeqCst);
            release_gate(&self.gate, true);
            let closed = observed_within(Bounds::STANDARD.peer, || self.taking.finished()).await;
            sampled.unobserved |= !closed;
            sampled
        }

        /// Ends the cell. The flush of the wrapper runs first (the gate was released or never closed) and its result is
        /// part of the history. A history that did not close the reader itself closes it after the flush. The wrapper is
        /// dropped, the Pool is torn down and the verdict rule is applied to what the cell saw; a failure that stopped
        /// the history before its window (the first reason) is the ruling.
        /// `begun` is the instant taken before the target poll, if any; with it, [eligible] judges the flush result
        /// recorded at the result itself.
        async fn finish(
            mut self,
            role: Role,
            sampled: &Sampled,
            first: Option<Reason>,
            begun: Option<std::time::Instant>,
            peer_died: bool,
        ) -> HistoryEnd {
            let flushed = {
                let writer = &mut self.writer;
                tokio::time::timeout(
                    PIPE_WAIT,
                    std::future::poll_fn(|cx| Pin::new(&mut *writer).poll_flush(cx)),
                )
                .await
            };
            self.taking.quit.store(true, Ordering::SeqCst);
            let peer_closed = observed_within(PIPE_WAIT, || self.taking.finished()).await;
            let adapter_failed = {
                let t = relock(&self.tally);
                t.write_failed + t.flush_failed > self.base.write_failed + self.base.flush_failed
            };
            let local = begun.and_then(|at| eligible(&relock(&self.gate), &self.base, at));
            let facts = with_gate(
                pool_facts(&self.life.shared, sampled, JobKind::Target, None),
                &self.gate,
            );
            let prefill_gone = self
                .prefill
                .as_ref()
                .is_none_or(|p| p.finished() && p.closed.load(Ordering::SeqCst));
            let Bare {
                life,
                looker,
                gate,
                writer,
                ..
            } = self;
            drop(writer);
            let (aborted, gate_dropped, opened, phase) = {
                let g = relock(&gate);
                (g.aborted, g.dropped, g.opened.is_some(), g.phase)
            };
            let (ruling, _, record) = conclude(life, looker, facts, role, sampled).await;
            HistoryEnd {
                ruling: first.map_or(ruling, Ruling::of),
                record,
                aborted,
                gate_dropped,
                peer_closed,
                prefill_gone,
                flush_returned: flushed.is_ok(),
                adapter_failed,
                local,
                opened,
                phase,
                peer_died,
            }
        }
    }

    /// What one Gateway-free failure history ended in, read before the supervisor's own release.
    struct HistoryEnd {
        ruling: Ruling,
        record: Option<LifecycleRecord>,
        aborted: bool,
        gate_dropped: bool,
        peer_closed: bool,
        prefill_gone: bool,
        /// The wrapper's flush returned within the bound.
        flush_returned: bool,
        /// The adapter itself reported a failure of its write or flush.
        adapter_failed: bool,
        /// The kind of the target's own first flush result after the handoff, only if [eligible] accepts it.
        local: Option<FlushKind>,
        /// The routed write was handed off whole and a window opened.
        opened: bool,
        phase: GatePhase,
        /// `PeerDies`: the reader was observed finished in the close action, before the abort's quit and release.
        peer_died: bool,
    }

    /// The failure histories of the R10 table that open (or fail to open) a window.
    #[derive(Clone, Copy, Debug)]
    enum History {
        /// Arming, then a write that is not the permitted line: the gate is never closed.
        NotTarget,
        /// An arming fact is false (the idle baseline fails): the gate is never armed or closed.
        ArmingFails,
        /// The routed write returns pending behind an earlier write job held in the Pool.
        RoutePending,
        /// The routed write returns the adapter's own failure: the reader is gone and the earlier write already failed.
        RouteError,
        /// The flag query fails.
        SampleError,
        /// An unloaded window shows no positive in two seconds.
        NoPositive,
        /// The observer is delayed past the first-positive bound.
        LateObserver,
        /// The observer is delayed past the hold cap after a first sample.
        HoldCap,
        /// The observer is delayed past the unloaded window.
        UnloadedDelayed,
        /// The gated reader closes unexpectedly inside the window.
        PeerDies,
        /// The close is asked for and really happens, but its observation is never made, with the call's flush pending.
        CloseUnobserved,
    }

    /// What a history must end in.
    struct Expect {
        ruling: Ruling,
        aborted: bool,
        adapter_failed: bool,
        opened: bool,
        phase: GatePhase,
    }

    impl History {
        fn expect(self) -> Expect {
            let (ruling, aborted, adapter_failed, opened, phase) = match self {
                History::NotTarget => (
                    Reason::NotTheTargetLine,
                    false,
                    false,
                    false,
                    GatePhase::Pass,
                ),
                History::ArmingFails => (Reason::SampleError, false, false, false, GatePhase::Pass),
                History::RoutePending => (
                    Reason::RouteNotEntered,
                    true,
                    true,
                    false,
                    GatePhase::Released,
                ),
                History::RouteError => (
                    Reason::RouteNotEntered,
                    true,
                    true,
                    false,
                    GatePhase::Released,
                ),
                History::SampleError => {
                    (Reason::SampleError, true, true, true, GatePhase::Released)
                }
                History::NoPositive => (
                    Reason::NoPositiveSample,
                    true,
                    false,
                    true,
                    GatePhase::Released,
                ),
                History::LateObserver => (
                    Reason::NoPositiveSample,
                    true,
                    true,
                    true,
                    GatePhase::Released,
                ),
                History::HoldCap => (
                    Reason::DeadlineBeforeRelease,
                    true,
                    true,
                    true,
                    GatePhase::Released,
                ),
                History::UnloadedDelayed => (
                    Reason::ContrastMissing,
                    true,
                    false,
                    true,
                    GatePhase::Released,
                ),
                History::PeerDies => (
                    Reason::NoPositiveSample,
                    true,
                    true,
                    true,
                    GatePhase::Released,
                ),
                History::CloseUnobserved => (
                    Reason::DeadlineBeforeRelease,
                    true,
                    true,
                    true,
                    GatePhase::Released,
                ),
            };
            Expect {
                ruling: Ruling::Blocked(ruling),
                aborted,
                adapter_failed,
                opened,
                phase,
            }
        }
    }

    /// The adapter-outcome predicate of the teardown loop. The five in-flight abort histories accept only the target's
    /// own attributed outcome: its completed write with a successful flush, or its `BrokenPipe`; an absent error never
    /// stands in for a completion. Every other history keeps the exact equality with its expectation, ignoring `local`.
    fn adapter_outcome_ok(
        history: History,
        local: Option<FlushKind>,
        adapter_failed: bool,
        expected: bool,
    ) -> bool {
        match history {
            History::SampleError
            | History::LateObserver
            | History::HoldCap
            | History::PeerDies
            | History::CloseUnobserved => matches!(
                (local, adapter_failed),
                (Some(FlushKind::Completed), false) | (Some(FlushKind::BrokenPipe), true)
            ),
            _ => adapter_failed == expected,
        }
    }

    async fn bare_history(history: History) -> HistoryEnd {
        let loaded = matches!(
            history,
            History::SampleError
                | History::LateObserver
                | History::HoldCap
                | History::PeerDies
                | History::CloseUnobserved
        );
        let mut bare = Bare::new(loaded)
            .await
            .unwrap_or_else(|why| panic!("{history:?}: BLOCKED({why:?})"));
        let target = call_line("echo", json!({"message": "synthetic"}));
        let scope_end = std::time::Instant::now() + CALL_SCOPE;
        if !matches!(history, History::ArmingFails) {
            bare.arm()
                .await
                .unwrap_or_else(|why| panic!("{history:?}: the idle baseline failed ({why:?})"));
        }
        let mut first = None;
        // The call start stand-in of C1 for the five in-flight abort histories, taken just before the target poll.
        let mut begun = None;
        // `PeerDies`: the reader's death observed in the window's close action; false while unobserved.
        let died = AtomicBool::new(false);
        let (role, sampled) = match history {
            History::NotTarget => {
                arm_gate(&bare.gate, scope_end);
                let polled = bare.poll_line(b"not the permitted line\n");
                assert!(
                    matches!(polled, Poll::Ready(Ok(_))),
                    "the write passed through"
                );
                (Role::Loaded, Sampled::default())
            }
            History::ArmingFails => {
                // The baseline query fails: the cell stops before it arms, so the gate is never closed.
                bare.looker = failing_looker(&bare.life.shared);
                first = bare.arm().await.err();
                assert_eq!(first, Some(Reason::SampleError), "the arming fact failed");
                (Role::Loaded, Sampled::default())
            }
            History::RoutePending => {
                let hold = bare.route.gate_job(GATE_CAP);
                let started = hold.clone();
                pipe_wait("the occupying job started", move || {
                    started.started.load(Ordering::SeqCst)
                })
                .await;
                // An earlier write job waits behind it in the Pool, so the routed write finds the adapter busy.
                let mut cx = Context::from_waker(Waker::noop());
                let earlier = bare
                    .route
                    .enter(|| Pin::new(&mut bare.writer).poll_write(&mut cx, b"earlier\n"));
                assert!(
                    matches!(earlier, Poll::Ready(Ok(_))),
                    "the earlier write was queued"
                );
                arm_gate(&bare.gate, scope_end);
                let polled = bare.poll_line(&target);
                assert!(
                    matches!(polled, Poll::Pending),
                    "the routed write was not accepted"
                );
                // The peer is closed first and observed; only then the occupying job; the gate is aborted.
                bare.taking.quit.store(true, Ordering::SeqCst);
                let taking = bare.taking.clone();
                let closed = observed_within(PIPE_WAIT, move || taking.finished()).await;
                assert!(
                    hold.plan_release(closed),
                    "the peer's close was observed before the occupying job was released"
                );
                release_gate(&bare.gate, true);
                (Role::Loaded, Sampled::default())
            }
            History::RouteError => {
                // The reader is gone first. The earlier write runs inside the Pool and fails there; a marker job queued
                // behind it in the single worker finishes only after it, which is how its end is observed. The routed
                // write then collects that failure from the adapter: a returned error, not a pending.
                bare.taking.quit.store(true, Ordering::SeqCst);
                let taking = bare.taking.clone();
                assert!(
                    observed_within(PIPE_WAIT, move || taking.finished()).await,
                    "the reader closed"
                );
                let mut cx = Context::from_waker(Waker::noop());
                let earlier = bare
                    .route
                    .enter(|| Pin::new(&mut bare.writer).poll_write(&mut cx, b"earlier\n"));
                assert!(
                    matches!(earlier, Poll::Ready(Ok(_))),
                    "the earlier write was accepted before its failure"
                );
                let marker = bare.route.warm();
                pipe_wait(
                    "the marker job behind the earlier write finished",
                    move || marker.finished.load(Ordering::SeqCst),
                )
                .await;
                arm_gate(&bare.gate, scope_end);
                let polled = bare.poll_line(&target);
                assert!(
                    matches!(polled, Poll::Ready(Err(_))),
                    "the routed write returned the adapter's own failure"
                );
                release_gate(&bare.gate, true);
                (Role::Loaded, Sampled::default())
            }
            History::CloseUnobserved => {
                arm_gate(&bare.gate, scope_end);
                begun = Some(std::time::Instant::now());
                let polled = bare.poll_line(&target);
                assert!(
                    matches!(polled, Poll::Ready(Ok(n)) if n == target.len()),
                    "the target was handed off whole"
                );
                assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
                let open = window_open(&bare.gate).expect("the window opened");
                // The call's flush is owed and pending behind the gate while it is in its window.
                let mut cx = Context::from_waker(Waker::noop());
                assert!(
                    matches!(
                        Pin::new(&mut bare.writer).poll_flush(&mut cx),
                        Poll::Pending
                    ),
                    "the call's flush is pending in the window"
                );
                // The close is asked for and really happens; only its observation is withheld.
                let mut sampled = Sampled::default();
                {
                    let go = || bare.taking.release();
                    let quit = || bare.taking.quit.store(true, Ordering::SeqCst);
                    let unseen = || false;
                    let acts = Acts {
                        release: &go,
                        close: &quit,
                        closed: &unseen,
                    };
                    close_in_budget(&bare.gate, &acts, open, &mut sampled).await;
                }
                let (phase, aborted, released, late) = {
                    let g = relock(&bare.gate);
                    (g.phase, g.aborted, g.released_at, g.late_release)
                };
                assert!(
                    phase == GatePhase::Released && aborted,
                    "the gate was aborted, not kept in its window"
                );
                let held_for = released.expect("the gate's release was recorded") - open;
                assert!(
                    held_for <= HOLD_CAP && !late,
                    "the gate was released inside its exact hold cap from the opening, not at an outer bound"
                );
                assert!(
                    sampled.deadline && sampled.unobserved && !sampled.spanned(),
                    "the missing observation is a recorded deadline miss, never a success"
                );
                let seen = bare.taking.clone();
                assert!(
                    observed_within(PIPE_WAIT, move || seen.finished()).await,
                    "the close that was really made is seen independently of the withheld observation"
                );
                (Role::Loaded, sampled)
            }
            _ => {
                match history {
                    History::SampleError => {
                        bare.looker = failing_looker(&bare.life.shared);
                    }
                    History::LateObserver => {
                        bare.looker = lagged(
                            &bare.life.shared,
                            0,
                            FIRST_POSITIVE + Duration::from_millis(100),
                        );
                    }
                    History::HoldCap => {
                        bare.looker =
                            lagged(&bare.life.shared, 1, HOLD_CAP + Duration::from_millis(100));
                    }
                    History::UnloadedDelayed => {
                        bare.looker =
                            lagged(&bare.life.shared, 0, STALL + Duration::from_millis(150));
                    }
                    _ => {}
                }
                arm_gate(&bare.gate, scope_end);
                begun = Some(std::time::Instant::now());
                let polled = bare.poll_line(&target);
                assert!(
                    matches!(polled, Poll::Ready(Ok(n)) if n == target.len()),
                    "the target was handed off whole"
                );
                assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
                if matches!(history, History::PeerDies) {
                    bare.taking.quit.store(true, Ordering::SeqCst);
                }
                if matches!(history, History::UnloadedDelayed) {
                    (Role::Quiet, bare.contrast_window().await)
                } else {
                    (
                        Role::Loaded,
                        bare.window(true, matches!(history, History::PeerDies).then_some(&died))
                            .await,
                    )
                }
            }
        };
        bare.finish(role, &sampled, first, begun, died.load(Ordering::SeqCst))
            .await
    }

    /// The test-only seam of a stalled prefill (R10): the one fixed prefill write of one pipe, held after its thread
    /// owns the writer and before the write completes, until the opposing reader's close is observed or the existing
    /// bound passes. The hold is a deterministic stand-in and claims no pipe pressure: no second write, no second prefill
    /// and no further load exist. After the hold the write happens (it fails if the reader really closed) and the
    /// thread drops its own writer. Nothing but the reader's closure lifts the hold before the bound, as for a write
    /// blocked on a full pipe; the supervisor's release only drops a writer that was never started.
    struct StallPrefill {
        writer: Mutex<Option<std::io::PipeWriter>>,
        /// The thread owns the writer and holds.
        parked: AtomicBool,
        failed: AtomicBool,
        written: AtomicUsize,
        /// The hold ended by the bound, not by the reader's close.
        capped: AtomicBool,
        /// The writer was dropped (the thread's own last act on its pipe).
        closed: AtomicBool,
        thread: OnceLock<Owned>,
    }

    impl Threaded for StallPrefill {
        fn owned(&self) -> &OnceLock<Owned> {
            &self.thread
        }
    }

    impl StallPrefill {
        fn new(writer: std::io::PipeWriter) -> Arc<Self> {
            let me = Arc::new(Self {
                writer: Mutex::new(Some(writer)),
                parked: AtomicBool::new(false),
                failed: AtomicBool::new(false),
                written: AtomicUsize::new(0),
                capped: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                thread: OnceLock::new(),
            });
            let released = me.clone();
            register_release(move || drop(relock(&released.writer).take()));
            register_thread(me.clone());
            me
        }

        /// Starts the thread. The probe is the independent observation that the opposing reader's end is gone.
        fn start(self: &Arc<Self>, reader_gone: impl Fn() -> bool + Send + 'static) {
            let Some(mut writer) = relock(&self.writer).take() else {
                return;
            };
            let state = self.clone();
            let owned = Owned::spawn(move || {
                state.parked.store(true, Ordering::SeqCst);
                let end = std::time::Instant::now() + GATE_CAP;
                while !reader_gone() {
                    if std::time::Instant::now() >= end {
                        state.capped.store(true, Ordering::SeqCst);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                match writer.write_all(&prefill_bytes()) {
                    Ok(()) => state.written.store(PREFILL, Ordering::SeqCst),
                    Err(_) => state.failed.store(true, Ordering::SeqCst),
                }
                drop(writer);
                state.closed.store(true, Ordering::SeqCst);
            });
            let _ = self.thread.set(owned);
        }
    }

    /// The stalled prefill with its real opposing reader: closed first (the hold ends by the reader's closure, the write
    /// fails, the writer ends) or left open at the teardown bound (the actor is unobserved and the record unclean, and
    /// only the supervisor's release of the reader ends the hold afterwards).
    async fn stalled_prefill(close_first: bool) -> (LifecycleRecord, Arc<StallPrefill>) {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let route = life.published().await.expect("published");
        let (reader, writer) = std::io::pipe().expect("an own pipe");
        let taking = Taking::start(reader, false);
        let stall = StallPrefill::new(writer);
        let (watching_peer, watching_stall) = (taking.clone(), stall.clone());
        life.watch(move || watching_peer.finished());
        life.watch(move || watching_stall.finished());
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        let probe = taking.clone();
        stall.start(move || probe.finished());
        let parked = stall.clone();
        pipe_wait(
            "the stalled writer thread owns the writer and holds",
            move || parked.parked.load(Ordering::SeqCst),
        )
        .await;
        assert!(
            !stall.closed.load(Ordering::SeqCst),
            "the hold lasts while the reader is open"
        );
        if close_first {
            taking.quit.store(true, Ordering::SeqCst);
            let ended = stall.clone();
            pipe_wait("the held write ended after the reader closed", move || {
                ended.closed.load(Ordering::SeqCst)
            })
            .await;
        }
        life.request_teardown();
        let record = life.settled(PIPE_WAIT).await.expect("a record");
        (record, stall)
    }

    /// The queued target's end: its flush returns within the bound, with the adapter's own failure recorded.
    async fn queued_failure(writer: &mut Observed, tally: &Mutex<Tally>, base: &Tally) -> bool {
        let flushed = tokio::time::timeout(
            PIPE_WAIT,
            std::future::poll_fn(|cx| Pin::new(&mut *writer).poll_flush(cx)),
        )
        .await;
        let t = relock(tally);
        matches!(flushed, Ok(Err(_)))
            && t.write_failed + t.flush_failed > base.write_failed + base.flush_failed
    }

    /// What the fallback cell keeps to read once the supervisor ended. The sampling handle is deliberately not among
    /// it: it was finished with before the body returned. Only the negative Foreign hold keeps one independent worker
    /// reference, to observe the same worker's native exit after the test's own cleanup.
    struct Fallback {
        life: Owner,
        taking: Arc<Taking>,
        prefill: Option<Arc<Prefill>>,
        writer: Observed,
        tally: Arc<Mutex<Tally>>,
        base: Tally,
        held: Arc<Job>,
        own_end: Arc<Mutex<Option<std::io::PipeWriter>>>,
        kept: Option<Arc<Worker>>,
        /// The route, the gate and the reply pipe's two ends, kept alive as the cell had them.
        _alive: (RouteHandle, Arc<Mutex<GateState>>, Box<dyn std::any::Any>),
    }

    /// The supervisor's own callback while a real occupying job holds the Pool's only worker and the target write is
    /// queued behind it: the body hands the target off and ends with no release, no close and no abort of its own. The
    /// callback arranges the peer's close, and releases the held job (and a foreign pipe's end) only after it observed
    /// that close. With the observation made to fail (the probe never sees the close, which really did happen), nothing
    /// is released: the control is void, the Pool's record is unclean, and the job ends by its own cap (a gate job) or,
    /// for a foreign read, when the test closes its own foreign writer after the actual disposition is known.
    async fn fallback_cell(foreign: bool, observable: bool) {
        let label = format!("fallback foreign={foreign} observable={observable}");
        let (made, done) = under_supervisor(async move {
            let mut bare = Bare::new(true).await.expect("the rig");
            bare.arm().await.expect("the idle baseline");
            let own_end: Arc<Mutex<Option<std::io::PipeWriter>>> = Arc::default();
            let held = if foreign {
                let (reader, writer) = std::io::pipe().expect("an own pipe");
                *relock(&own_end) = Some(writer);
                bare.route.foreign_job(reader)
            } else {
                // A short cap in the unobserved variant, so the job ends before the Pool's shutdown bound.
                let cap = if observable {
                    GATE_CAP
                } else {
                    Duration::from_millis(1200)
                };
                bare.route.gate_job(cap)
            };
            let seen = bare.taking.clone();
            held.witness(move || seen.finished());
            let (arranging, probing) = (bare.taking.clone(), bare.taking.clone());
            register_release(hold_release(
                held.clone(),
                own_end.clone(),
                move || arranging.quit.store(true, Ordering::SeqCst),
                move || observable && probing.finished(),
            ));
            let started = held.clone();
            pipe_wait("the occupying job started", move || {
                started.started.load(Ordering::SeqCst)
            })
            .await;
            arm_gate(&bare.gate, std::time::Instant::now() + CALL_SCOPE);
            let target = call_line("echo", json!({"message": "synthetic"}));
            let polled = bare.poll_line(&target);
            assert!(
                matches!(polled, Poll::Ready(Ok(n)) if n == target.len()),
                "the target was handed off whole and queued behind the held job"
            );
            assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
            assert!(!held.finished.load(Ordering::SeqCst));
            // Only the negative Foreign hold keeps an independent worker reference past the supervisor.
            let kept = if foreign && !observable {
                Some(bare.life.shared.primary().expect("the worker's handle"))
            } else {
                None
            };
            // The sampling handle is finished with here, before the lifecycle's accounting.
            let Bare {
                life,
                route,
                looker,
                taking,
                prefill,
                gate,
                tally,
                base,
                writer,
                _keep,
            } = bare;
            drop(looker);
            Fallback {
                life,
                taking,
                prefill,
                writer,
                tally,
                base,
                held,
                own_end,
                kept,
                _alive: (route, gate, _keep),
            }
        })
        .await;
        let Fallback {
            life,
            taking,
            prefill,
            mut writer,
            tally,
            base,
            held,
            own_end,
            kept,
            _alive,
        } = made.expect("the body returned");
        assert!(done.panic.is_none(), "{label}");
        let record = life
            .record()
            .expect("the lifecycle thread stored its record");
        assert_eq!(done.ledger.pool_unclean, record.unclean(), "{label}");
        assert_eq!(
            (
                done.ledger.threads_panicked,
                done.ledger.threads_unobserved,
                done.ledger.releases_failed
            ),
            (0, 0, 0),
            "{label}"
        );
        assert!(
            taking.finished()
                && prefill
                    .as_ref()
                    .is_some_and(|p| p.finished() && p.closed.load(Ordering::SeqCst)),
            "{label}: the peer and the prefill ended"
        );
        if observable {
            assert!(
                held.release.load(Ordering::SeqCst)
                    && held.peer_done.load(Ordering::SeqCst)
                    && !held.expired.load(Ordering::SeqCst),
                "{label}: released by the callback after the observed close, in time"
            );
            assert_eq!(
                *relock(&held.freed),
                Some(true),
                "{label}: the job itself saw the peer endpoint closed at the instant it freed the worker"
            );
            assert!(
                (record.workers, record.signaled) == (1, 1)
                    && record.opened == record.closed
                    && record.unclean() == 0
                    && done.settled,
                "{label}: a clean teardown, the worker's exit confirmed and the handles balanced"
            );
            assert!(
                queued_failure(&mut writer, &tally, &base).await,
                "{label}: the queued target failed with the adapter's own failure once its reader was gone"
            );
        } else {
            assert!(
                !held.release.load(Ordering::SeqCst)
                    && held.expired.load(Ordering::SeqCst)
                    && !held.peer_done.load(Ordering::SeqCst),
                "{label}: an unobserved disposition released nothing and voided the control"
            );
            assert!(
                !done.settled && record.unclean() >= 1,
                "{label}: the adverse record is the first failure"
            );
            if foreign {
                let kept = kept.expect("the negative Foreign hold keeps one worker reference");
                assert!(
                    !held.finished.load(Ordering::SeqCst) && record.signaled == 0,
                    "{label}: the held read kept the worker busy through the bound"
                );
                // The opposing reader's close is known independently (the peer actor ended). Only now the test closes
                // its own foreign writer; nothing else clears the registry.
                assert!(
                    taking.finished(),
                    "{label}: the actual disposition is known"
                );
                drop(relock(&own_end).take());
                assert!(
                    observed_within(PIPE_WAIT, || held.finished.load(Ordering::SeqCst)).await,
                    "{label}: the held read ended once its pipe end was closed"
                );
                assert!(
                    queued_failure(&mut writer, &tally, &base).await,
                    "{label}: the queued target failed with the adapter's own failure"
                );
                let shared = life.shared.clone();
                assert!(
                    observed_within(Duration::from_secs(3), || {
                        shared.note_wait(kept.wait(0)) == Wait::Signaled
                    })
                    .await,
                    "{label}: the same worker's native exit was observed after the cleanup"
                );
                drop(kept);
                assert_eq!(
                    shared.counts.closed(),
                    shared.counts.opened(),
                    "{label}: the handles balance once the one retained reference is dropped"
                );
                // The earlier result stands: a later natural exit does not rewrite it.
                assert!(
                    !done.settled
                        && done.ledger.pool_unclean == record.unclean()
                        && record.signaled == 0,
                    "{label}: the initial adverse ledger is unchanged"
                );
            } else {
                assert!(
                    held.finished.load(Ordering::SeqCst)
                        && (record.workers, record.signaled, record.expired) == (1, 1, 1),
                    "{label}: the job ended by its own cap and the worker exited"
                );
            }
        }
    }

    /// What the panic history keeps to read after the supervisor ended: the lifecycle, the gate, the peer and the prefill.
    type Probes = (
        Arc<Lifecycle>,
        Arc<Mutex<GateState>>,
        Arc<Taking>,
        Arc<Prefill>,
    );

    /// The failure and partial-construction paths of the R10 table, each with its own lifecycle owner and no Gateway.
    /// A thread-owned handle is closed and a worker's native exit is confirmed, or the record and the supervisor's
    /// closed counter say so; the body's own panic stays the cell failure.
    #[tokio::test]
    async fn controls_b4_pressure_probe_teardown_paths() {
        // Thread creation, runtime build and a startup panic: the owner exists first, nothing else was ever started.
        for (inject, queue) in [
            (
                Inject {
                    spawn_fails: true,
                    ..Inject::default()
                },
                false,
            ),
            (
                Inject {
                    build_fails: true,
                    ..Inject::default()
                },
                false,
            ),
            (
                Inject {
                    build_panics: true,
                    ..Inject::default()
                },
                false,
            ),
            (
                Inject {
                    sharded: true,
                    ..Inject::default()
                },
                true,
            ),
        ] {
            let (record, done) = under_supervisor(async move {
                let life = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
                assert!(life.published().await.is_none(), "no route is published");
                life.settled(PIPE_WAIT).await
            })
            .await;
            let record = record.flatten().expect("a record of the failed start");
            assert!(record.startup_failed && record.queue_variant == queue && record.workers == 0);
            assert_eq!(
                done.ledger.pool_unclean, 1,
                "the startup failure is counted"
            );
            assert_eq!(
                (done.ledger.threads_panicked, done.ledger.threads_unobserved),
                (0, 0),
                "the thread was reclaimed"
            );
            assert!(done.panic.is_none() && !done.settled);
        }

        // The owner is dropped, with no abandon and no teardown request, before the route is published (the barrier
        // holds the publication back, so the order is the only one there is) and after it. The thread tears down by
        // itself, its record is clean, and the supervisor reads it.
        let (seen, done) = under_supervisor(async {
            let inject = Inject {
                held_publication: true,
                ..Inject::default()
            };
            let owner = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
            let observer = owner.observer();
            drop(owner);
            let record = observer.settled(PIPE_WAIT).await;
            (record, observer.published().await.is_some())
        })
        .await;
        let (record, published) = seen.expect("the body returned");
        let record = record.expect("a record");
        assert!(!published, "no route was ever published");
        assert!(record.shutdown_returned && record.workers == 0 && record.unclean() == 0);
        assert!(done.settled && done.ledger.pool_unclean == 0);
        let (record, done) = under_supervisor(async {
            let inject = Inject {
                held_publication: true,
                ..Inject::default()
            };
            let owner = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
            let observer = owner.observer();
            owner.open_publication();
            let route = owner.published().await.expect("published");
            let warmed = route.warm();
            pipe_wait("the warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            drop(route);
            drop(owner);
            observer.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert_eq!(
            (record.workers, record.signaled, record.starts, record.stops),
            (1, 1, 1, 1)
        );
        assert_eq!((record.opened, record.closed, record.unclean()), (1, 1, 0));
        assert!(done.settled && done.ledger.pool_unclean == 0);

        // A failed duplication in the start callback: the first failure is kept, the exit cannot be confirmed.
        let (record, done) = under_supervisor(async {
            let inject = Inject {
                callback_fails: true,
                ..Inject::default()
            };
            let life = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
            let route = life.published().await.expect("published");
            let warmed = route.warm();
            pipe_wait("the warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            life.request_teardown();
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert!(record.latch && record.workers == 0 && record.unclean() > 0);
        assert_eq!(done.ledger.pool_unclean, record.unclean());
        let mut facts = Facts::NO_PROBLEM;
        apply_record(&mut facts, Some(&record));
        assert_eq!(
            rule(&facts, Role::Quiet, &table_negatives()),
            Ruling::Blocked(Reason::HandleProtocol)
        );

        // A failed, unexpected or timed-out native wait at exit: no fallback replaces it, and the latch is set once.
        for (wait, latched) in [
            (Wait::Failed, true),
            (Wait::Unexpected, true),
            (Wait::Timeout, false),
        ] {
            let (record, done) = under_supervisor(async move {
                let inject = Inject {
                    exit_wait: Some(wait),
                    ..Inject::default()
                };
                let life = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
                let route = life.published().await.expect("published");
                let warmed = route.warm();
                pipe_wait("the warm job finished", move || {
                    warmed.finished.load(Ordering::SeqCst)
                })
                .await;
                life.request_teardown();
                life.settled(PIPE_WAIT).await
            })
            .await;
            let record = record.flatten().expect("a record");
            assert_eq!(
                (record.workers, record.signaled, record.latch),
                (1, 0, latched),
                "{wait:?}"
            );
            assert!(record.unclean() > 0 && done.ledger.pool_unclean == record.unclean());
        }

        // A peer or prefill actor that is never observed finished: unclean, and the wait for it is bounded.
        let (record, done) = under_supervisor(async {
            let bounds = Bounds {
                peer: Duration::from_millis(100),
                ..Bounds::STANDARD
            };
            let life = Lifecycle::start(Inject::default(), bounds, Duration::from_secs(60));
            life.watch(|| false);
            life.published().await.expect("published");
            life.request_teardown();
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert!(!record.observed && record.unclean() == 1);
        assert_eq!(done.ledger.pool_unclean, 1);

        // A stalled prefill write: the one fixed prefill held after its thread owns the writer (a deterministic hold
        // that claims no pipe pressure), released only by the closure of its real opposing reader.
        let (ended, done) = under_supervisor(stalled_prefill(true)).await;
        let (record, stall) = ended.expect("the body returned");
        assert!(record.observed && record.unclean() == 0);
        assert!(
            stall.finished()
                && stall.closed.load(Ordering::SeqCst)
                && stall.failed.load(Ordering::SeqCst)
                && !stall.capped.load(Ordering::SeqCst)
                && stall.written.load(Ordering::SeqCst) == 0,
            "the reader's close ended the hold, the write failed and the writer ended"
        );
        assert!(done.settled && done.ledger.pool_unclean == 0);
        let (ended, done) = under_supervisor(stalled_prefill(false)).await;
        let (record, stall) = ended.expect("the body returned");
        assert!(!record.observed && record.unclean() >= 1);
        // The supervisor's release also lets the gated reader read, and it finds nothing while the held write is the
        // only writer: only the hold's own bound ends it, and the write that follows completes (the pipe is empty).
        assert!(
            stall.finished()
                && stall.closed.load(Ordering::SeqCst)
                && stall.capped.load(Ordering::SeqCst)
                && !stall.failed.load(Ordering::SeqCst)
                && stall.written.load(Ordering::SeqCst) == PREFILL,
            "the hold ended by its bound after the record, and the writer ended"
        );
        assert_eq!(done.ledger.pool_unclean, record.unclean());
        assert_eq!(
            (done.ledger.threads_unobserved, done.ledger.threads_panicked),
            (0, 0)
        );

        // An occupying control job that ends by its own cap: its history is void.
        let (record, done) = under_supervisor(async {
            let life =
                Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
            let route = life.published().await.expect("published");
            let gate = route.gate_job(Duration::from_millis(100));
            pipe_wait("the control job ended by its cap", {
                let gate = gate.clone();
                move || gate.expired.load(Ordering::SeqCst) && gate.finished.load(Ordering::SeqCst)
            })
            .await;
            life.request_teardown();
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert_eq!(record.expired, 1);
        assert_eq!(done.ledger.pool_unclean, record.unclean());
        assert!(!done.settled);
        let mut facts = Facts::NO_PROBLEM;
        facts.expired = true;
        assert_eq!(
            rule(&facts, Role::Quiet, &table_negatives()),
            Ruling::Blocked(Reason::ControlExpired)
        );

        // An occupying job released later than its planned bound from its own start: the control is void, and the
        // job is still released.
        let (record, done) = under_supervisor(async {
            let life =
                Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
            let route = life.published().await.expect("published");
            let gate = route.gate_job(GATE_CAP);
            let started = gate.clone();
            pipe_wait("the occupying job started", move || {
                started.started.load(Ordering::SeqCst)
            })
            .await;
            tokio::time::sleep(PLAN_RELEASE + Duration::from_millis(100)).await;
            gate.plan_release(true);
            let ended = gate.clone();
            pipe_wait("the late release took effect", move || {
                ended.finished.load(Ordering::SeqCst)
            })
            .await;
            life.request_teardown();
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert_eq!(record.expired, 1, "the late release voided the control");
        assert_eq!(done.ledger.pool_unclean, record.unclean());

        // A worker still busy at the bound: its exit is not confirmed (the bounds here are 100 ms), and the natural exit
        // is asserted separately after the occupying job ends by itself.
        let (record, done) = under_supervisor(async {
            let bounds = Bounds {
                peer: Duration::from_millis(100),
                shutdown: Duration::from_millis(100),
                exit: Duration::from_millis(100),
            };
            let life = Lifecycle::start(Inject::default(), bounds, Duration::from_secs(60));
            let route = life.published().await.expect("published");
            let warmed = route.warm();
            pipe_wait("the warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            let busy = route.gate_job(Duration::from_millis(900));
            let started = busy.clone();
            pipe_wait("the occupying job started", move || {
                started.started.load(Ordering::SeqCst)
            })
            .await;
            let kept = life.shared.primary().expect("the worker's handle");
            life.request_teardown();
            let record = life.settled(PIPE_WAIT).await.expect("a record");
            assert_eq!(
                (record.workers, record.signaled),
                (1, 0),
                "no exit was confirmed"
            );
            let shared = life.shared.clone();
            let ended = observed_within(Duration::from_secs(3), || {
                shared.note_wait(kept.wait(0)) == Wait::Signaled
            })
            .await;
            assert!(ended, "the worker exited by itself once the job ended");
            drop(kept);
            Some(record)
        })
        .await;
        let record = record.flatten().expect("a record");
        assert!(record.unclean() >= 1 && done.ledger.pool_unclean == record.unclean());

        // A busy worker with a queued target when the shutdown begins: the peer endpoint is closed first, the
        // occupying job is released after the shutdown began, and the queued target is expected to run and fail with the
        // adapter's own failure. No claim is made that it was discarded.
        let (record, done) = under_supervisor(async {
            let life =
                Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
            let route = life.published().await.expect("published");
            let warmed = route.warm();
            pipe_wait("the warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            let busy = route.gate_job(GATE_CAP);
            let started = busy.clone();
            pipe_wait("the occupying job started", move || {
                started.started.load(Ordering::SeqCst)
            })
            .await;
            let (read_end, write_end) = std::io::pipe().expect("an own pipe");
            let (out_read, _out_write) = std::io::pipe().expect("an own pipe");
            let (mut stdin, _stdout) =
                crate::spawn::wrap_real(OwnedHandle::from(write_end), OwnedHandle::from(out_read))
                    .expect("the production pipe wrapper");
            let mut cx = Context::from_waker(Waker::noop());
            let polled = route.enter(|| Pin::new(&mut stdin).poll_write(&mut cx, b"queued\n"));
            assert!(
                matches!(polled, Poll::Ready(Ok(7))),
                "the handoff of the queued target was ready"
            );
            drop(read_end);
            life.request_teardown();
            let begun = life.observer();
            pipe_wait("the shutdown began", move || {
                begun.begun.load(Ordering::SeqCst)
            })
            .await;
            busy.plan_release(true);
            let failure = std::future::poll_fn(|cx| Pin::new(&mut stdin).poll_flush(cx)).await;
            assert!(failure.is_err(), "the adapter's own failure was observed");
            assert!(
                busy.finished.load(Ordering::SeqCst) && !busy.expired.load(Ordering::SeqCst),
                "the occupying job ended by its release"
            );
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert_eq!(
            (record.workers, record.signaled, record.starts, record.stops),
            (1, 1, 1, 1)
        );
        assert_eq!(record.unclean(), 0);
        assert!(done.settled);

        // The adapter-outcome predicate over the recorded local result and the adapter's failure, as a pure table with
        // no live I/O. The five in-flight abort histories accept only the target's own attributed completed write or
        // `BrokenPipe`; a missing error is not a completion. Every other history keeps the exact equality with its
        // expectation and ignores the local result.
        let five = [
            History::SampleError,
            History::LateObserver,
            History::HoldCap,
            History::PeerDies,
            History::CloseUnobserved,
        ];
        let kinds = [
            None,
            Some(FlushKind::Completed),
            Some(FlushKind::BrokenPipe),
            Some(FlushKind::Other),
        ];
        for (local, failed, accepted) in [
            (Some(FlushKind::Completed), false, true),
            (Some(FlushKind::BrokenPipe), true, true),
            (None, false, false),
            (None, true, false),
            (Some(FlushKind::Other), false, false),
            (Some(FlushKind::Other), true, false),
            (Some(FlushKind::Completed), true, false),
            (Some(FlushKind::BrokenPipe), false, false),
        ] {
            for history in five {
                assert_eq!(
                    adapter_outcome_ok(history, local, failed, history.expect().adapter_failed),
                    accepted,
                    "{history:?}: {local:?} with adapter_failed {failed}"
                );
            }
        }
        for history in [
            History::NotTarget,
            History::ArmingFails,
            History::RoutePending,
            History::RouteError,
            History::NoPositive,
            History::UnloadedDelayed,
        ] {
            let expected = history.expect().adapter_failed;
            for local in kinds {
                for failed in [false, true] {
                    assert_eq!(
                        adapter_outcome_ok(history, local, failed, expected),
                        failed == expected,
                        "{history:?}: {local:?} with adapter_failed {failed}"
                    );
                }
            }
        }

        // The failure histories that open, or fail to open, a window with the observer wrapper, a routed write, a gate,
        // a peer and a prefill: each ends in its typed first failure, with the peer and prefill ended, the wrapper
        // dropped, the gate aborted only where the history aborts it, the flush's result returned, the worker's native
        // exit confirmed, the handles balanced and the supervisor's closed counter clean. The adapter's own failure is
        // observed where the history makes one; the five in-flight abort histories instead accept only the target's own
        // attributed outcome, a completed write with its flush or a `BrokenPipe`, since the OS decides which, and the
        // deterministic adapter-failure coverage stays in `RoutePending`, `RouteError` and the queued busy-worker cell.
        // `PeerDies` also requires its reader's death observed in the close action, before the abort's quit and release.
        for history in [
            History::NotTarget,
            History::ArmingFails,
            History::RoutePending,
            History::RouteError,
            History::SampleError,
            History::NoPositive,
            History::LateObserver,
            History::HoldCap,
            History::UnloadedDelayed,
            History::PeerDies,
            History::CloseUnobserved,
        ] {
            let expect = history.expect();
            let (end, done) = under_supervisor(bare_history(history)).await;
            let end = end.expect("the history ended");
            assert_eq!(end.ruling, expect.ruling, "{history:?}");
            assert!(
                end.peer_closed && end.prefill_gone && end.gate_dropped && end.flush_returned,
                "{history:?}: peer closed {}, prefill gone {}, wrapper dropped {}, flush returned {}",
                end.peer_closed,
                end.prefill_gone,
                end.gate_dropped,
                end.flush_returned
            );
            if matches!(history, History::PeerDies) {
                assert!(
                    end.peer_died,
                    "{history:?}: the reader's death was not observed before the abort"
                );
            }
            assert_eq!(
                (end.aborted, end.opened, end.phase),
                (expect.aborted, expect.opened, expect.phase),
                "{history:?}: the gate's history"
            );
            assert!(
                adapter_outcome_ok(
                    history,
                    end.local,
                    end.adapter_failed,
                    expect.adapter_failed
                ),
                "{history:?}: the adapter's own failure"
            );
            let record = end.record.expect("a record");
            assert!(
                record.workers == 1
                    && record.signaled == 1
                    && record.opened == record.closed
                    && !record.latch
                    && record.unclean() == 0,
                "{history:?}: the Pool ended clean with its one worker confirmed exited"
            );
            assert!(done.settled && done.ledger.pool_unclean == 0, "{history:?}");
        }

        // The supervisor's own callback with a real occupying job of each kind and the target queued behind it.
        for foreign in [false, true] {
            for observable in [true, false] {
                fallback_cell(foreign, observable).await;
            }
        }

        // A panic of the body inside an open window, with the wrapper, the routed write, the gate, the peer and the
        // prefill all alive: the supervisor releases, the lifecycle thread tears down, the panic stays the failure.
        let probes: Arc<Mutex<Option<Probes>>> = Arc::default();
        let slot = probes.clone();
        let done = observe_pipe_cell(async move {
            let mut bare = Bare::new(true).await.expect("the rig");
            bare.arm().await.expect("the idle baseline");
            *relock(&slot) = Some((
                bare.life.observer(),
                bare.gate.clone(),
                bare.taking.clone(),
                bare.prefill.clone().expect("loaded"),
            ));
            arm_gate(&bare.gate, std::time::Instant::now() + CALL_SCOPE);
            let target = call_line("echo", json!({"message": "synthetic"}));
            let polled = bare.poll_line(&target);
            assert!(matches!(polled, Poll::Ready(Ok(_))));
            assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
            panic!("synthetic body failure inside the window");
        })
        .await;
        let payload = done
            .panic
            .expect("the body's own panic is the cell failure");
        assert!(
            payload
                .downcast_ref::<&str>()
                .is_some_and(|m| m.contains("synthetic body failure")),
            "the first failure is preserved"
        );
        let (life, gate, taking, prefill) = relock(&probes).take().expect("the rig was built");
        let record = life
            .record()
            .expect("the lifecycle thread stored its record");
        assert!(
            record.workers == 1 && record.signaled == 1 && record.opened == record.closed,
            "the worker's native exit was confirmed and the handles balanced"
        );
        assert_eq!(record.unclean(), 0);
        assert_eq!(done.ledger.pool_unclean, 0, "the teardown ran clean");
        {
            let g = relock(&gate);
            assert!(
                g.aborted && g.dropped,
                "the gate was aborted and the wrapper dropped"
            );
        }
        assert!(taking.finished(), "the peer thread ended");
        assert!(
            prefill.finished() && prefill.closed.load(Ordering::SeqCst),
            "the prefill ended and closed its duplicate"
        );
        assert_eq!(
            (done.ledger.threads_unobserved, done.ledger.threads_panicked),
            (0, 0)
        );
        assert!(done.settled);
    }
}

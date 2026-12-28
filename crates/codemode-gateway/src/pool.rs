//! long-parallel-runs S4, S5, S7: the session's Workers. The [`Pool`] owns the runs that wait for a place and which
//! core holds which run. Each core has one task, [`Link`], that alone owns its process, its pipes and the order of its
//! frames (relay 3). A run's own task talks to both through the pool and hears back through its event channel.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::downstream::Downstream;
use crate::guard::Receipt;
use crate::record::Code;
use crate::run::{self, CoreLaunch, PREPARATION, RunCtl, StartError};
use crate::server::Sink;
use crate::settings::strict_json;
use crate::spawn;

pub const RELAY_VERSION: u64 = 3;
/// One relay frame.
pub const MAX_FRAME: usize = 1024 * 1024 + 64 * 1024;
/// server-scale S7: the `run` frame (code and input) and the `open` frame (the largest announcement a valid settings
/// file yields, under 400 KiB).
pub const MAX_RUN_FRAME: usize = 1024 * 1024 + 576 * 1024;
/// The frames of one run in one direction, length prefixes included.
pub const MAX_TOTAL: u64 = 3 * 1024 * 1024;
/// ipc-protocol §3, held to the shared vector `limits.json`.
pub const SCRIPTS_PER_WORKER: usize = 8;
pub const WORKERS_PER_SESSION: usize = 8;
pub const STARTS_AT_ONCE: usize = 2;
/// S6: from a run's acceptance until it is sent to a Worker.
pub const WORKER_WAIT: Duration = Duration::from_secs(60);
/// How long the free places of a Ready core whose flush is pending still count for the queued runs: an ordinary pipe
/// write is done well within it, a stuck writer is not.
const SETTLE_WAIT: Duration = Duration::from_secs(1);

/// Some while a frame of a core's input is accepted or pending and not yet flushed (S4 d): the core gets no new run, and
/// until the instant its free places count for the queued runs.
type Unsettled = Arc<Mutex<Option<Instant>>>;

fn until(of: &Unsettled) -> MutexGuard<'_, Option<Instant>> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

pub const BUSY_PLACES: &str = "Busy: all 64 run_code places are taken. Nothing was started.";
pub const BUSY_WORKERS: &str =
    "Busy: all 8 Workers are full or finishing older scripts. Nothing was started.";
pub const BUSY_NONE: &str = "Busy: no Worker was ready within 60 s. Nothing was started.";

/// Room a run's direction keeps for its one `cancel`: more than the longest one.
pub(crate) const CANCEL_ROOM: u64 = 128;
/// How long a core that was told to end, or whose pipes ended, is still read and awaited before it is terminated: its
/// cleanup takes up to 11 s (long-parallel-runs S6), and a kill in its middle leaves a run lock.
const DRAIN: Duration = run::PRERUN_CORE_WAIT;
/// What is left for a core with no cleanup to do, after `ended`, its confirmed exit or a kill: the exit and its pipe.
const GONE: Duration = spawn::CLEANUP_WAIT;
/// An exit still to be confirmed, `true` once it is.
type Exit = Pin<Box<dyn Future<Output = bool> + Send>>;
/// Core frame verdicts kept, newest last: a diagnostic, never a growing log.
const VERDICTS: usize = 256;

/// Acceptance order: the instant the Host's request was accepted, then the order of submission.
pub(crate) type Key = (Instant, u64);

/// One run as the pool holds it until its script started: enough to send it again after `closing`.
pub(crate) struct Job {
    pub code: String,
    pub input: Option<Value>,
    pub timeout_seconds: u64,
    pub ctl: Arc<RunCtl>,
    pub events: mpsc::UnboundedSender<Event>,
}

/// What a run's task hears from the pool and from the core that holds it.
#[derive(Debug)]
pub(crate) enum Event {
    /// The first byte of its `run` frame was handed off: from here a Worker may run it.
    Sent(Instant),
    /// The core gave the run back with `closing`: it never ran and waits again.
    Requeued,
    /// The core broke the protocol: its open calls are given up now, and the run ends once the core has.
    Violated,
    Started(Instant),
    Call {
        call_id: u64,
        server_id: String,
        tool_id: String,
        arguments: Map<String, Value>,
    },
    Result(Value),
    /// The run ends with no result to present: `code`, the Gateway limit that ended it, and the failed result a
    /// violating core still wrote, if any.
    Ended {
        code: Code,
        limit: Option<(&'static str, u64)>,
        execution: Option<Value>,
    },
}

fn ended(code: Code) -> Event {
    Event::Ended {
        code,
        limit: None,
        execution: None,
    }
}

/// One `tool_result` on its way to the core, with what decides it at its first byte.
pub(crate) struct Reply {
    pub call_id: u64,
    pub outcome: Value,
    /// The classified error that replaces a prepared success a tools change or a cap trip beat to its first byte.
    pub alt: Option<run::Alt>,
    /// The receipts that keep the operation open on its link until the frame is written (S4 e).
    pub held: Vec<Arc<Receipt>>,
}

enum Command {
    Run(Key, Job),
    Result(Key, Reply),
    Cancel(Key, &'static str),
    /// 60 s after its acceptance: take back the run unless its `run` frame is already being written.
    Withdraw(Key),
    /// A backstop passed: the core is broken (S6).
    Break,
    /// The session ends; the core is given until the instant to end.
    Stop(Instant),
}

/// What every core of the session is started with.
#[derive(Clone)]
pub(crate) struct Session {
    pub downstream: Arc<Downstream>,
    pub announced: Arc<Vec<(String, String)>>,
    /// The Host's order gate.
    pub order: Arc<Mutex<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Starting,
    Ready,
    Closing,
}

struct Worker {
    phase: Phase,
    /// The runs that hold one of its places.
    runs: HashSet<Key>,
    tx: mpsc::UnboundedSender<Command>,
    unsettled: Unsettled,
    slot: usize,
}

#[derive(Default)]
struct State {
    serial: u64,
    next_core: u64,
    queue: BTreeMap<Key, Job>,
    cores: BTreeMap<u64, Worker>,
    session: Option<Session>,
    /// Slots whose core exit was never confirmed: a core may still live there, so none starts in them again.
    lost: HashSet<usize>,
}

/// The session's Workers.
pub struct Pool {
    launch: Arc<CoreLaunch>,
    /// Its first core slot: pools of one process that run at the same time have blocks of their own.
    base: usize,
    state: Mutex<State>,
    /// A core went away.
    gone: Notify,
    closed: AtomicBool,
    verdicts: Mutex<VecDeque<&'static str>>,
    ipc_version: OnceLock<u64>,
    /// The session's record: it keeps the verdict of a Worker's end that was not verified.
    record: OnceLock<Arc<Sink>>,
}

impl Pool {
    pub fn new(launch: CoreLaunch) -> Self {
        Self::shared(Arc::new(launch), 0)
    }

    /// A pool beside others of this process, on the core slots from `base` on.
    pub(crate) fn shared(launch: Arc<CoreLaunch>, base: usize) -> Self {
        Self {
            launch,
            base,
            state: Mutex::default(),
            gone: Notify::new(),
            closed: AtomicBool::new(false),
            verdicts: Mutex::default(),
            ipc_version: OnceLock::new(),
            record: OnceLock::new(),
        }
    }

    pub(crate) fn record_to(&self, sink: Arc<Sink>) {
        let _ = self.record.set(sink);
    }

    /// The first core's `ipc_version`: diagnostic only, compared with nothing.
    pub fn ipc_version(&self) -> Option<u64> {
        self.ipc_version.get().copied()
    }

    /// The Gateway's verdict on the latest core frames: `accept`, `fault` (before `ready`) or `violation`.
    pub fn verdicts(&self) -> Vec<&'static str> {
        let all = self.verdicts.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().copied().collect()
    }

    fn count(&self, code: Code) {
        if let Some(sink) = self.record.get() {
            sink.count_code(code);
        }
    }

    fn verdict(&self, v: &'static str) {
        let mut all = self.verdicts.lock().unwrap_or_else(|e| e.into_inner());
        if all.len() == VERDICTS {
            all.pop_front();
        }
        all.push_back(v);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues a run accepted at `accepted`. It is sent as soon as a Worker takes it.
    pub(crate) fn submit(self: &Arc<Self>, session: Session, accepted: Instant, job: Job) -> Key {
        let mut state = self.state();
        state.serial += 1;
        let key = (accepted, state.serial);
        if self.closed.load(Ordering::Acquire) {
            let _ = job.events.send(ended(Code::Cancelled));
            return key;
        }
        state.session.get_or_insert(session);
        state.queue.insert(key, job);
        self.schedule(&mut state);
        key
    }

    /// Forwards to the core that holds the run, if one does: every run that left one has its last event already.
    fn forward(&self, state: &State, key: Key, command: Command) {
        if let Some(core) = state.cores.values().find(|core| core.runs.contains(&key)) {
            let _ = core.tx.send(command);
        }
    }

    pub(crate) fn tool_result(&self, key: Key, reply: Reply) {
        self.forward(&self.state(), key, Command::Result(key, reply));
    }

    /// Stops the run. True when it left the queue: nothing was sent for it. Otherwise an event ends it.
    pub(crate) fn cancel(&self, key: Key, reason: &'static str) -> bool {
        let mut state = self.state();
        let waiting = state.queue.remove(&key).is_some();
        if !waiting {
            self.forward(&state, key, Command::Cancel(key, reason));
        }
        waiting
    }

    /// The run was not sent in time. True when it left the queue; on a core whose `run` frame is not yet written it is
    /// taken back there, and the event says so.
    pub(crate) fn withdraw(&self, key: Key) -> bool {
        let mut state = self.state();
        let waiting = state.queue.remove(&key).is_some();
        if !waiting {
            self.forward(&state, key, Command::Withdraw(key));
        }
        waiting
    }

    /// The core that holds the run is broken and ends with all its runs.
    pub(crate) fn break_core(&self, key: Key) {
        let state = self.state();
        self.forward(&state, key, Command::Break);
    }

    /// The text of a run that was not sent in time, whether it still waits in the queue or on a core.
    pub(crate) fn busy(&self) -> &'static str {
        let state = self.state();
        let full = state.cores.len() + state.lost.len() >= WORKERS_PER_SESSION
            && state.cores.values().all(|core| {
                core.phase == Phase::Closing
                    || core.runs.len() >= SCRIPTS_PER_WORKER
                    || until(&core.unsettled).is_some()
            });
        if full { BUSY_WORKERS } else { BUSY_NONE }
    }

    /// Session end: no further core starts, waiting runs are cancelled and every core is told to stop at once. A core
    /// that has not ended by `deadline` is terminated by its own task.
    pub fn stop(&self, deadline: Instant) {
        let mut state = self.state();
        self.closed.store(true, Ordering::Release);
        for job in std::mem::take(&mut state.queue).into_values() {
            let _ = job.events.send(ended(Code::Cancelled));
        }
        for core in state.cores.values() {
            let _ = core.tx.send(Command::Stop(deadline));
        }
    }

    /// Whether the pool takes no more runs.
    pub(crate) fn retired(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Closes a pool that holds nothing: no waiting run, no core, and no slot whose core was not seen to end. True when
    /// its slots are free for another pool.
    pub(crate) fn retire(&self) -> bool {
        let state = self.state();
        let empty = state.queue.is_empty() && state.cores.is_empty() && state.lost.is_empty();
        if empty {
            self.closed.store(true, Ordering::Release);
        }
        empty
    }

    /// Returns when every core is gone, or at `until`.
    pub(crate) async fn stopped(&self, until: Instant) {
        let _ = timeout_at(until, async {
            loop {
                let mut gone = std::pin::pin!(self.gone.notified());
                gone.as_mut().enable();
                if self.state().cores.is_empty() {
                    return;
                }
                gone.await;
            }
        })
        .await;
    }

    /// S4: the oldest waiting run goes to the oldest Ready Worker with a free place; a Worker starts only when more
    /// runs wait than the starting Workers, and the Ready ones about to be flushed, have places.
    fn schedule(self: &Arc<Self>, state: &mut State) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        while !state.queue.is_empty() {
            let Some(core) = state.cores.values_mut().find(|core| {
                core.phase == Phase::Ready
                    && core.runs.len() < SCRIPTS_PER_WORKER
                    && until(&core.unsettled).is_none()
            }) else {
                break;
            };
            let Some((key, job)) = state.queue.pop_first() else {
                break;
            };
            core.runs.insert(key);
            // A core task that just ended reports it next: its runs are answered there.
            let _ = core.tx.send(Command::Run(key, job));
        }
        loop {
            let starting = state
                .cores
                .values()
                .filter(|core| core.phase == Phase::Starting)
                .count();
            // Such a core takes the queued runs in a moment: every frame on a pipe is pending for a short while.
            let now = Instant::now();
            let flushing: usize = state
                .cores
                .values()
                .filter(|core| {
                    core.phase == Phase::Ready
                        && until(&core.unsettled).is_some_and(|until| now < until)
                })
                .map(|core| SCRIPTS_PER_WORKER - core.runs.len())
                .sum();
            if state.queue.len() <= starting * SCRIPTS_PER_WORKER + flushing
                || state.cores.len() >= WORKERS_PER_SESSION
                || starting >= STARTS_AT_ONCE
            {
                return;
            }
            let slots = self.base..self.base + WORKERS_PER_SESSION;
            let Some(slot) = slots.into_iter().find(|slot| {
                !state.lost.contains(slot) && state.cores.values().all(|core| core.slot != *slot)
            }) else {
                return;
            };
            let Some(session) = state.session.clone() else {
                return;
            };
            let (tx, rx) = mpsc::unbounded_channel();
            let unsettled = Unsettled::default();
            let id = state.next_core;
            state.next_core += 1;
            state.cores.insert(
                id,
                Worker {
                    phase: Phase::Starting,
                    runs: HashSet::new(),
                    tx,
                    unsettled: unsettled.clone(),
                    slot,
                },
            );
            tokio::spawn(link(self.clone(), id, slot, session, rx, unsettled));
        }
    }

    fn update(self: &Arc<Self>, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        change(&mut state);
        self.schedule(&mut state);
    }

    fn phase(self: &Arc<Self>, id: u64, phase: Phase) {
        self.update(|state| {
            if let Some(core) = state.cores.get_mut(&id) {
                core.phase = phase;
            }
        });
    }

    /// The run is over on its core, or was never written: its place is free.
    fn release(self: &Arc<Self>, id: u64, key: Key) {
        self.update(|state| {
            if let Some(core) = state.cores.get_mut(&id) {
                core.runs.remove(&key);
            }
        });
    }

    /// A run that never ran goes back to where its acceptance puts it: ahead of every run accepted after it.
    fn give_back(self: &Arc<Self>, id: u64, key: Key, job: Job) {
        self.update(|state| {
            if let Some(core) = state.cores.get_mut(&id) {
                core.runs.remove(&key);
            }
            self.requeue(state, key, job);
        });
    }

    /// A run that never ran waits again, unless it may not wait any longer: then it is answered here, since its task
    /// may have no timer and no stop left to hear.
    fn requeue(&self, state: &mut State, key: Key, job: Job) {
        if self.closed.load(Ordering::Acquire) || !job.ctl.live() {
            let _ = job.events.send(ended(Code::Cancelled));
        } else if Instant::now() >= key.0 + WORKER_WAIT {
            let _ = job.events.send(ended(Code::Busy));
        } else {
            let _ = job.events.send(Event::Requeued);
            state.queue.insert(key, job);
        }
    }

    /// A violating core: a run it gave back that no other core has yet may have run there, so it is not sent again.
    fn recall(self: &Arc<Self>, keys: &[Key]) {
        self.update(|state| {
            for key in keys {
                if let Some(job) = state.queue.remove(key) {
                    let _ = job.events.send(ended(Code::VerificationFailed));
                }
            }
        });
    }

    /// The core is gone and its exit settled. Runs it was given and never read go back to the queue. A start that never
    /// became ready answers the oldest waiting runs with its error: nothing was started for them and the start is not
    /// repeated for them.
    fn remove(
        self: &Arc<Self>,
        id: u64,
        mut commands: mpsc::UnboundedReceiver<Command>,
        start_failed: Option<Code>,
    ) {
        self.update(|state| {
            state.cores.remove(&id);
            // A waiting run whose owner is gone may not have heard a stop yet (a start was refused on it).
            state.queue.retain(|_, job| {
                let live = job.ctl.live();
                if !live {
                    let _ = job.events.send(ended(Code::Cancelled));
                }
                live
            });
            // Sends happen under this lock and the core is gone: nothing can arrive after this.
            while let Ok(command) = commands.try_recv() {
                if let Command::Run(key, job) = command {
                    self.requeue(state, key, job);
                }
            }
            let oldest = if start_failed.is_some() {
                SCRIPTS_PER_WORKER
            } else {
                0
            };
            for _ in 0..oldest {
                let Some((_, job)) = state.queue.pop_first() else {
                    break;
                };
                let _ = job
                    .events
                    .send(ended(start_failed.unwrap_or(Code::VerificationFailed)));
            }
            if self.closed.load(Ordering::Acquire) {
                for job in std::mem::take(&mut state.queue).into_values() {
                    let _ = job.events.send(ended(Code::Cancelled));
                }
            }
        });
        self.gone.notify_waiters();
    }

    /// The start of a core is one effect in the Host's order: none after the session's end or with no live run
    /// waiting for it.
    fn start_core(&self, session: &Session, slot: usize) -> Result<run::Core, StartError> {
        let refused = AtomicBool::new(false);
        let valid = || {
            let holds = !self.closed.load(Ordering::Acquire)
                && self.state().queue.values().any(|job| job.ctl.live());
            if !holds {
                refused.store(true, Ordering::Release);
            }
            holds
        };
        let boundary = spawn::Boundary {
            order: &session.order,
            valid: &valid,
        };
        self.launch
            .start_checked(&session.downstream, slot, &boundary)
            .map_err(|error| {
                if refused.load(Ordering::Acquire) {
                    StartError::Refused
                } else {
                    error
                }
            })
    }
}

// ------------------------------------------------------------------ relay 3 frames

/// A core frame of relay 3, its members and their types checked.
pub(crate) enum FromCore {
    Hello(u64),
    Ready,
    Started(usize),
    Call {
        run: usize,
        call_id: u64,
        server_id: String,
        tool_id: String,
        arguments: Map<String, Value>,
    },
    Result(usize, Value),
    Closing,
    /// Whether the Worker's cleanup was verified, and the error of a start that failed.
    Ended(bool, Option<Code>),
}

pub(crate) fn decode(bytes: &[u8]) -> Option<FromCore> {
    let Value::Object(mut o) = strict_json(bytes)? else {
        return None;
    };
    let exactly = |keys: &[&str]| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k));
    let number = |key: &str| o.get(key)?.as_u64();
    let index = |key: &str| usize::try_from(number(key)?).ok();
    let text = |key: &str| Some(o.get(key)?.as_str()?.to_owned());
    Some(match o.get("type")?.as_str()? {
        "hello" if exactly(&["type", "relay_version", "ipc_version"]) => {
            (number("relay_version")? == RELAY_VERSION).then_some(())?;
            FromCore::Hello(number("ipc_version")?)
        }
        "ready" if exactly(&["type"]) => FromCore::Ready,
        "started" if exactly(&["type", "run"]) => FromCore::Started(index("run")?),
        "tool_call"
            if exactly(&[
                "type",
                "run",
                "call_id",
                "server_id",
                "tool_id",
                "arguments",
            ]) =>
        {
            FromCore::Call {
                run: index("run")?,
                call_id: number("call_id")?,
                server_id: text("server_id")?,
                tool_id: text("tool_id")?,
                arguments: match o.remove("arguments")? {
                    Value::Object(arguments) => arguments,
                    _ => return None,
                },
            }
        }
        "result" if exactly(&["type", "run", "execution"]) => {
            let execution = &o["execution"];
            (run::execution(execution) && execution["cleanup"] == "deferred").then_some(())?;
            FromCore::Result(index("run")?, o.remove("execution")?)
        }
        "closing" if exactly(&["type", "reason"]) => {
            let reasons = ["engine", "unresponsive", "age", "cpu", "idle", "failed"];
            reasons.contains(&o["reason"].as_str()?).then_some(())?;
            FromCore::Closing
        }
        "ended" if exactly(&["type", "cleanup", "error"]) => {
            let cleanup = o["cleanup"].as_str()?;
            ["verified", "failed", "unknown"]
                .contains(&cleanup)
                .then_some(())?;
            let verified = cleanup == "verified";
            match &o["error"] {
                Value::Null => FromCore::Ended(verified, None),
                e if run::error_body(e) => {
                    FromCore::Ended(verified, Code::from_name(e["code"].as_str()?))
                }
                _ => return None,
            }
        }
        _ => return None,
    })
}

pub(crate) fn wire(frame: &Value) -> Vec<u8> {
    let mut wire = Vec::with_capacity(128);
    wire.extend_from_slice(&[0; 4]);
    if serde_json::to_writer(&mut wire, frame).is_err() {
        wire.truncate(4);
    }
    let length = (wire.len() - 4) as u32;
    wire[..4].copy_from_slice(&length.to_be_bytes());
    wire
}

/// What the core's stdout yields, one item at a time.
pub(crate) enum Read {
    Frame(Vec<u8>),
    /// A header over the frame cap, or a frame cut short or failed: nothing after it can be read as frames.
    Broken,
    End,
}

/// The core's stdout: frames within the cap, checked before allocation. It ends with its owner, also mid-read.
pub(crate) async fn read_frames(mut r: Box<dyn AsyncRead + Send + Unpin>, tx: mpsc::Sender<Read>) {
    let body = async {
        loop {
            let mut header = [0u8; 4];
            let mut got = 0;
            while got < header.len() {
                if tx.is_closed() {
                    return;
                }
                match r.read(&mut header[got..]).await {
                    Ok(0) if got == 0 => return,
                    Ok(n) if n > 0 => got += n,
                    _ => {
                        let _ = tx.send(Read::Broken).await;
                        return;
                    }
                }
            }
            let len = u32::from_be_bytes(header) as usize;
            let mut frame = vec![0; if len <= MAX_FRAME { len } else { 0 }];
            let mut filled = 0;
            while filled < frame.len() {
                if tx.is_closed() {
                    return;
                }
                match r.read(&mut frame[filled..]).await {
                    Ok(n) if n > 0 => filled += n,
                    _ => break,
                }
            }
            if len > MAX_FRAME || filled < len {
                let _ = tx.send(Read::Broken).await;
                // Drained so that the core can still write its way to its end.
                let mut sink = [0u8; 8192];
                while !tx.is_closed() && r.read(&mut sink).await.is_ok_and(|n| n > 0) {}
                return;
            }
            if tx.send(Read::Frame(frame)).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        biased;
        () = tx.closed() => {}
        () = body => { let _ = tx.send(Read::End).await; }
    }
}

// ------------------------------------------------------------------ one core

/// A frame waiting for the core's input. It is encoded and decided at its first byte.
enum Outgoing {
    Open,
    Run(Key),
    Result(usize, Reply),
    Cancel(usize, &'static str),
    Stop(&'static str),
}

struct Writing {
    bytes: Vec<u8>,
    off: usize,
    /// The run number, for a `run` frame.
    run: Option<usize>,
    /// The run number and the call, for a `tool_result`.
    answers: Option<(usize, u64)>,
    /// Held until the frame is flushed.
    _held: Vec<Arc<Receipt>>,
}

/// One run as its core knows it: its number is its position.
struct OnCore {
    key: Key,
    events: mpsc::UnboundedSender<Event>,
    ctl: Arc<RunCtl>,
    /// Until `started`: what `closing` gives back to the queue.
    job: Option<Job>,
    started: bool,
    /// The core's `result`, or the run was given back: no frame may speak of it.
    answered: bool,
    given_back: bool,
    cancelled: bool,
    /// The bound of its `cancel`.
    overdue: Option<Instant>,
    next_call: u64,
    open: BTreeSet<u64>,
    to_core: u64,
    from_core: u64,
    /// A failed result a violating core wrote after `stop`.
    after_violation: Option<Value>,
}

struct Link {
    pool: Arc<Pool>,
    id: u64,
    session: Session,
    writer: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    queue: VecDeque<Outgoing>,
    writing: Option<Writing>,
    unsettled: Unsettled,
    /// Runs sent to this core, by run number.
    runs: Vec<OnCore>,
    /// Runs given to this core whose `run` frame is not yet written.
    unsent: BTreeMap<Key, Job>,
    hello: bool,
    opened: bool,
    ready: bool,
    closing: bool,
    /// `stop` is queued or written: no frame follows it.
    stopped: Option<&'static str>,
    ended: bool,
    /// `ended` said that the Worker's cleanup was verified.
    verified: bool,
    violated: bool,
    /// The start failed with this code.
    refused: Option<Code>,
    /// The instant at which the core is terminated unless something moves it: the start, or a drain.
    bound: Option<Instant>,
}

/// Takes the core out of the pool when its task ends by any route. After an unwind the process is asked to end here:
/// nothing else would, and its place would stay taken.
struct Leave {
    pool: Arc<Pool>,
    id: u64,
    commands: Option<mpsc::UnboundedReceiver<Command>>,
    terminate: Option<Box<dyn FnMut() + Send>>,
    /// What a start that never became ready answers.
    failed: Option<Code>,
    /// The slot, and whether a core in it may still live.
    slot: usize,
    lost: bool,
    /// The exit that was not seen in time: it frees the slot once it is confirmed.
    unconfirmed: Option<Exit>,
}

impl Drop for Leave {
    fn drop(&mut self) {
        if let Some(mut terminate) = self.terminate.take() {
            terminate();
        }
        if self.lost {
            // Before the core leaves the pool, so that no schedule in between takes the slot.
            self.pool.state().lost.insert(self.slot);
            if let Some(exit) = self.unconfirmed.take() {
                let (pool, slot) = (self.pool.clone(), self.slot);
                tokio::spawn(async move {
                    if exit.await {
                        pool.update(|state| {
                            state.lost.remove(&slot);
                        });
                    }
                });
            }
        }
        if let Some(commands) = self.commands.take() {
            self.pool.remove(self.id, commands, self.failed);
        }
    }
}

/// What ends a link's loop.
enum End {
    /// Its output ended or its bound passed.
    Done,
    /// A backstop, or a fault before `ready`: terminate at once.
    Kill,
}

async fn link(
    pool: Arc<Pool>,
    id: u64,
    slot: usize,
    session: Session,
    commands: mpsc::UnboundedReceiver<Command>,
    unsettled: Unsettled,
) {
    let mut leave = Leave {
        pool: pool.clone(),
        id,
        commands: Some(commands),
        terminate: None,
        failed: Some(Code::VerificationFailed),
        slot,
        lost: false,
        unconfirmed: None,
    };
    let core = match pool.start_core(&session, slot) {
        Ok(core) => core,
        Err(error) => {
            leave.failed = match error {
                StartError::Job => Some(Code::PolicyNotEnforceable),
                StartError::Failed => Some(Code::VerificationFailed),
                // Nothing was tried: nobody is answered and the pool looks again.
                StartError::Refused => None,
            };
            // A failed start may have left its child in the slot, unobserved.
            if let Some(kind) = spawn::Slot::core(slot).map(spawn::Kind::Core)
                && spawn::occupied(kind).is_some()
            {
                leave.lost = true;
                leave.unconfirmed = Some(Box::pin(spawn::freed(kind)));
            }
            return;
        }
    };
    let run::Core {
        output,
        input,
        terminate,
        mut exit,
    } = core;
    leave.terminate = Some(terminate);
    leave.lost = true;
    let (tx, mut frames) = mpsc::channel(1);
    tokio::spawn(read_frames(output, tx));
    let mut link = Link {
        pool: pool.clone(),
        id,
        session,
        writer: Some(input),
        queue: VecDeque::new(),
        writing: None,
        unsettled,
        runs: Vec::new(),
        unsent: BTreeMap::new(),
        hello: false,
        opened: false,
        ready: false,
        closing: false,
        stopped: None,
        ended: false,
        verified: false,
        violated: false,
        refused: None,
        bound: Some(Instant::now() + PREPARATION),
    };
    // Some(confirmed) once the exit observation finished.
    let mut observed = None;
    let mut eof = false;
    let end = loop {
        let writes = link.writer.is_some() && (link.writing.is_some() || !link.queue.is_empty());
        if eof && !writes {
            break End::Done;
        }
        // Everything taken was flushed, and a frame dropped before its first byte left nothing pending.
        if link.writer.is_some() && !writes && until(&link.unsettled).take().is_some() {
            pool.update(|_| {});
        }
        // A flush that outlasts SETTLE_WAIT gives its places up: the schedule is asked again then, with or without
        // another event. A write in this round may only park inside the select, hence the estimate.
        let stuck = (*until(&link.unsettled))
            .or_else(|| writes.then(|| Instant::now() + SETTLE_WAIT))
            .filter(|until| *until > Instant::now());
        let overdue = link.overdue();
        leave.failed = (!link.ready).then_some(Code::VerificationFailed);
        tokio::select! {
            biased;
            () = sleep_until(link.bound.unwrap_or_else(Instant::now)), if link.bound.is_some() => break End::Done,
            () = sleep_until(overdue.unwrap_or_else(Instant::now)), if overdue.is_some() => break End::Kill,
            () = sleep_until(stuck.unwrap_or_else(Instant::now)), if stuck.is_some() => pool.update(|_| {}),
            read = frames.recv(), if !eof => match read {
                Some(Read::Frame(bytes)) => {
                    if let Some(end) = link.frame(&bytes) {
                        break end;
                    }
                }
                Some(Read::Broken) => {
                    if let Some(end) = link.fault() {
                        break end;
                    }
                }
                // The `stop` a broken output owes is still written.
                Some(Read::End) | None if link.violated => eof = true,
                Some(Read::End) | None => break End::Done,
            },
            command = async { leave.commands.as_mut()?.recv().await } => match command {
                Some(command) => {
                    if let Some(end) = link.command(command) {
                        break end;
                    }
                }
                // The pool dropped this core: nothing can reach it any more.
                None => break End::Kill,
            },
            written = std::future::poll_fn(|cx| link.poll_write(cx)), if writes => {
                if written.is_err() {
                    // Nothing more can be written; what the core still writes is read to its end, within a bound. The
                    // latch stays: a failed writer never settles, and its places count no more.
                    *until(&link.unsettled) = Some(Instant::now());
                    for run in link.runs.iter().filter(|run| !run.answered) {
                        run.ctl.lose();
                    }
                    pool.update(|_| {});
                    link.writer = None;
                    link.writing = None;
                    link.queue.clear();
                    link.drain(Instant::now() + DRAIN);
                }
            }
            confirmed = &mut exit, if observed.is_none() => {
                observed = Some(confirmed);
                // What the core wrote before it exited is still in the pipe. A lost observer proves no exit: the core
                // goes on.
                if confirmed {
                    for run in link.runs.iter().filter(|run| !run.answered) {
                        run.ctl.lose();
                    }
                    link.drain(Instant::now() + GONE);
                }
            }
        }
    };
    drop(frames);
    // The core's stdin closes: a core that ended on its own exits by itself.
    link.writer = None;
    link.writing = None;
    let by = match end {
        End::Done if link.ready || link.ended => {
            link.bound.unwrap_or_else(|| Instant::now() + DRAIN)
        }
        _ => Instant::now(),
    };
    // No run goes to a core that is ending. One that never became ready stays Starting: the runs that wait get its
    // failure, not a start of their own first.
    if link.ready {
        pool.phase(id, Phase::Closing);
    }
    // S5: the counters keep the verdict of a Worker's end, when no run says it. Without `open` there was no Worker.
    let unproven = link.opened && !link.verified;
    if !link.fail() && unproven {
        pool.count(Code::CleanupFailed);
    }
    if observed == Some(true) {
        leave.terminate = None;
    } else {
        if observed.is_none() {
            observed = settle(&pool, id, &mut exit, by, &mut leave.commands).await;
        }
        let exited = observed == Some(true);
        let terminate = leave.terminate.take();
        if !exited && let Some(mut terminate) = terminate {
            terminate();
            if observed.is_none() {
                observed = timeout_at(Instant::now() + GONE, &mut exit).await.ok();
            }
        }
    }
    leave.lost = observed != Some(true);
    if observed.is_none() {
        leave.unconfirmed = Some(exit);
    }
    leave.failed = (!link.ready && link.stopped != Some("shutdown"))
        .then(|| link.refused.unwrap_or(Code::VerificationFailed));
}

/// Waits for the exit of a core whose output ended, at most until `by`; the session's end does not wait that long. What
/// the observation said, if it ended.
async fn settle(
    pool: &Arc<Pool>,
    id: u64,
    exit: &mut (impl Future<Output = bool> + Unpin),
    mut by: Instant,
    commands: &mut Option<mpsc::UnboundedReceiver<Command>>,
) -> Option<bool> {
    loop {
        tokio::select! {
            biased;
            confirmed = &mut *exit => return Some(confirmed),
            () = sleep_until(by) => return None,
            command = async { commands.as_mut()?.recv().await } => match command {
                Some(Command::Stop(deadline)) => by = by.min(deadline),
                Some(Command::Run(key, job)) => pool.give_back(id, key, job),
                Some(_) => {}
                None => return None,
            }
        }
    }
}

impl Link {
    fn drain(&mut self, until: Instant) {
        self.bound = Some(self.bound.map_or(until, |b| b.min(until)));
    }

    /// Answers every run this core still holds: a `result` never comes any more. True when one of them was answered
    /// with `CleanupFailed`.
    fn fail(&mut self) -> bool {
        let code = if self.violated {
            Code::VerificationFailed
        } else if self.stopped == Some("shutdown") && self.verified {
            Code::Cancelled
        } else {
            Code::CleanupFailed
        };
        let mut said = false;
        for run in &mut self.runs {
            if !run.answered {
                said = code == Code::CleanupFailed;
                run.answered = true;
                run.ctl.lose();
                run.ctl.retire();
                let _ = run.events.send(Event::Ended {
                    code,
                    limit: None,
                    execution: run.after_violation.take(),
                });
            }
        }
        // Never written, so never run: they wait for another core, unless the session ends.
        for (key, job) in std::mem::take(&mut self.unsent) {
            self.pool.give_back(self.id, key, job);
        }
        said
    }

    /// A violation of the order or the form of the core's frames. Before `ready` the core is terminated; after it the
    /// Gateway says `stop`, drains, and every run without a result fails.
    fn fault(&mut self) -> Option<End> {
        if !self.ready {
            self.pool.verdict("fault");
            return Some(End::Kill);
        }
        self.pool.verdict("violation");
        if !self.violated {
            self.violated = true;
            let given_back: Vec<Key> = self
                .runs
                .iter()
                .filter(|r| r.given_back)
                .map(|r| r.key)
                .collect();
            self.pool.recall(&given_back);
            for run in self.runs.iter().filter(|r| !r.answered) {
                run.ctl.lose();
                run.ctl.retire();
                let _ = run.events.send(Event::Violated);
            }
            // It still has to end its Worker.
            self.stop("violation", Instant::now() + DRAIN);
        }
        None
    }

    fn stop(&mut self, reason: &'static str, until: Instant) {
        self.drain(until);
        if self.stopped.is_some() {
            return;
        }
        self.stopped = Some(reason);
        // Nothing follows `stop`; a frame half written is completed first.
        self.queue.clear();
        self.queue.push_back(Outgoing::Stop(reason));
        self.pool.phase(self.id, Phase::Closing);
    }

    fn command(&mut self, command: Command) -> Option<End> {
        match command {
            Command::Run(key, job) => {
                if self.closing || self.stopped.is_some() {
                    self.pool.give_back(self.id, key, job);
                } else {
                    self.unsent.insert(key, job);
                    self.queue.push_back(Outgoing::Run(key));
                }
            }
            Command::Result(key, reply) => {
                // Nothing follows `stop`, not even the answer of a run that has not heard of it yet.
                if self.stopped.is_none()
                    && let Some(number) = self.number(key)
                {
                    self.queue.push_back(Outgoing::Result(number, reply));
                }
            }
            Command::Cancel(key, reason) => {
                if let Some(job) = self.unsent.remove(&key) {
                    let _ = job.events.send(ended(Code::Cancelled));
                    self.queue
                        .retain(|f| !matches!(f, Outgoing::Run(k) if *k == key));
                    self.pool.release(self.id, key);
                } else if let Some(number) = self.number(key)
                    && !self.runs[number].cancelled
                    && self.stopped.is_none()
                {
                    self.cancel(number, reason);
                }
            }
            Command::Withdraw(key) => {
                if let Some(job) = self.unsent.remove(&key) {
                    let _ = job.events.send(ended(Code::Busy));
                    self.queue
                        .retain(|f| !matches!(f, Outgoing::Run(k) if *k == key));
                    self.pool.release(self.id, key);
                }
            }
            // A session end has its own bound: a run's backstop must not cut the core's cleanup short (S6).
            Command::Break if !self.pool.closed.load(Ordering::Acquire) => return Some(End::Kill),
            Command::Break => {}
            Command::Stop(deadline) => {
                for (key, job) in std::mem::take(&mut self.unsent) {
                    let _ = job.events.send(ended(Code::Cancelled));
                    self.pool.release(self.id, key);
                }
                if !self.opened {
                    // Nothing was opened: there is no Worker to stop.
                    self.stopped = Some("shutdown");
                    return Some(End::Kill);
                }
                // A start that is told to stop ends within the session's bound, not its own.
                if !self.ready {
                    self.bound = None;
                }
                self.stop("shutdown", deadline);
            }
        }
        None
    }

    /// Whether bytes of this run's `run` frame are still to be written.
    fn receiving(&self, number: usize) -> bool {
        self.writing
            .as_ref()
            .is_some_and(|w| w.run == Some(number) && w.off < w.bytes.len())
    }

    /// The number of a run that is still on this core.
    fn number(&self, key: Key) -> Option<usize> {
        self.runs.iter().position(|r| r.key == key && !r.answered)
    }

    /// S6: when a core that left a `cancel` unanswered is broken. Kept here, because the run's own task may be gone.
    fn overdue(&self) -> Option<Instant> {
        if self.pool.closed.load(Ordering::Acquire) {
            return None;
        }
        let open = self.runs.iter().filter(|r| !r.answered);
        open.filter_map(|r| r.overdue).min()
    }

    /// The run's one `cancel`; it takes the place of any result not yet started.
    fn cancel(&mut self, number: usize, reason: &'static str) {
        self.runs[number].cancelled = true;
        self.runs[number].overdue = Some(Instant::now() + run::START_BOUND);
        self.queue
            .retain(|f| !matches!(f, Outgoing::Result(n, _) if *n == number));
        self.queue.push_back(Outgoing::Cancel(number, reason));
    }

    /// One core frame, checked against the order of relay 3 before anything follows from it.
    fn frame(&mut self, bytes: &[u8]) -> Option<End> {
        let size = 4 + bytes.len() as u64;
        let Some(frame) = decode(bytes) else {
            return self.fault();
        };
        if self.violated {
            // Only a failed result of a run is kept, as that run's account.
            if let FromCore::Result(number, execution) = frame
                && let Some(run) = self.runs.get_mut(number)
                && !run.answered
                && execution["status"] != "completed"
            {
                run.after_violation = Some(execution);
            }
            self.pool.verdict("accept");
            return None;
        }
        let ok = match frame {
            FromCore::Hello(version) if !self.hello => {
                self.hello = true;
                let _ = self.pool.ipc_version.set(version);
                self.queue.push_back(Outgoing::Open);
                true
            }
            _ if !self.hello => false,
            FromCore::Hello(_) => false,
            FromCore::Ready if self.opened && !self.ready => {
                self.ready = true;
                if self.stopped.is_none() {
                    self.bound = None;
                    self.pool.phase(self.id, Phase::Ready);
                }
                true
            }
            FromCore::Ready => false,
            FromCore::Ended(verified, error) => {
                let complete = if self.ready {
                    error.is_none()
                        && (self.stopped.is_some()
                            || (self.closing && self.runs.iter().all(|r| r.answered || !r.started)))
                } else {
                    error.is_some() && self.opened
                };
                if complete {
                    // The core's last frame: what it did not answer is answered now.
                    self.ended = true;
                    self.verified = verified;
                    self.refused = error;
                    self.queue.clear();
                    self.drain(Instant::now() + GONE);
                    self.pool.verdict("accept");
                    return Some(End::Done);
                }
                false
            }
            _ if !self.ready => false,
            // No core can answer a `run` it has not received whole.
            FromCore::Started(number) | FromCore::Result(number, _) if self.receiving(number) => {
                false
            }
            FromCore::Started(number) => {
                let closing = self.closing;
                match self.runs.get_mut(number) {
                    Some(run)
                        if !closing && !run.started && !run.answered && fits(run, size, false) =>
                    {
                        run.from_core += size;
                        run.started = true;
                        run.job = None;
                        let _ = run.events.send(Event::Started(Instant::now()));
                        true
                    }
                    _ => false,
                }
            }
            FromCore::Call {
                run: number,
                call_id,
                server_id,
                tool_id,
                arguments,
            } => match self.runs.get_mut(number) {
                Some(run)
                    if run.started
                        && !run.answered
                        && call_id == run.next_call
                        && call_id < TOOL_CALLS
                        && run.open.len() < OPEN_CALLS
                        && fits(run, size, false) =>
                {
                    run.from_core += size;
                    run.next_call += 1;
                    run.open.insert(call_id);
                    // A call that crossed the cancel or the stop is not answered; the core abandons it. Nor is work
                    // done for a core that can no longer be told its outcome.
                    if !run.cancelled && self.stopped.is_none() && self.writer.is_some() {
                        let _ = run.events.send(Event::Call {
                            call_id,
                            server_id,
                            tool_id,
                            arguments,
                        });
                    }
                    true
                }
                _ => false,
            },
            FromCore::Result(number, execution) => {
                let closing = self.closing;
                match self.runs.get_mut(number) {
                    Some(run)
                        if !run.answered && !(closing && !run.started) && fits(run, size, true) =>
                    {
                        run.from_core += size;
                        run.answered = true;
                        run.job = None;
                        run.open.clear();
                        run.ctl.retire();
                        let key = run.key;
                        let _ = run.events.send(Event::Result(execution));
                        self.queue.retain(|f| {
                            !matches!(f, Outgoing::Result(n, _) | Outgoing::Cancel(n, _) if *n == number)
                        });
                        self.pool.release(self.id, key);
                        true
                    }
                    _ => false,
                }
            }
            FromCore::Closing if !self.closing => {
                self.closing = true;
                self.pool.phase(self.id, Phase::Closing);
                self.give_back();
                true
            }
            FromCore::Closing => false,
        };
        if !ok {
            return self.fault();
        }
        self.pool.verdict("accept");
        None
    }

    /// `closing`: a run without `started` never ran and goes back to the queue.
    fn give_back(&mut self) {
        for run in &mut self.runs {
            if run.answered || run.started {
                continue;
            }
            run.answered = true;
            let key = run.key;
            let Some(job) = run.job.take() else { continue };
            if run.cancelled {
                let _ = job.events.send(ended(Code::Cancelled));
                self.pool.release(self.id, key);
            } else {
                run.given_back = true;
                self.pool.give_back(self.id, key, job);
            }
        }
        self.queue.retain(|f| !matches!(f, Outgoing::Run(_)));
        for (key, job) in std::mem::take(&mut self.unsent) {
            self.pool.give_back(self.id, key, job);
        }
    }

    /// Writes queued frames, each one whole: the run's authority is checked with the first byte, under the Host's
    /// order gate, and never withholds the rest of a started frame.
    fn poll_write(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            let Some(w) = self.writer.as_mut() else {
                return Poll::Ready(Ok(()));
            };
            let Some(frame) = &mut self.writing else {
                if self.queue.is_empty() {
                    return Poll::Ready(Ok(()));
                }
                match self.first_byte(cx) {
                    Poll::Pending => return self.park(),
                    Poll::Ready(result) => result?,
                }
                continue;
            };
            while frame.off < frame.bytes.len() {
                match Pin::new(&mut **w).poll_write(cx, &frame.bytes[frame.off..]) {
                    Poll::Pending => return self.park(),
                    Poll::Ready(Ok(0)) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                    Poll::Ready(Ok(n)) => frame.off += n,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                }
            }
            // The place of a call is free with the last byte of its result, not with the flush.
            if let Some((number, call_id)) = frame.answers.take() {
                self.runs[number].open.remove(&call_id);
            }
            match Pin::new(&mut **w).poll_flush(cx) {
                Poll::Pending => return self.park(),
                Poll::Ready(result) => result?,
            }
            self.writing = None;
            if until(&self.unsettled).take().is_some() {
                self.pool.update(|_| {});
            }
        }
    }

    fn park(&mut self) -> Poll<io::Result<()>> {
        until(&self.unsettled).get_or_insert_with(|| Instant::now() + SETTLE_WAIT);
        Poll::Pending
    }

    /// Decides the next frame and hands off its first byte. A frame that may not go is dropped here; one the adapter
    /// takes nothing of stays queued and is decided again.
    fn first_byte(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // The acceptance of a cancel or of the session's end, a tools change and the clock order with this byte.
        let order = self.session.order.clone();
        let _gate = order.lock().unwrap_or_else(|e| e.into_inner());
        // The first classified error stands: a later change cannot replace it while the frame waits for its first byte.
        // The loss of a binding replaces a discovery only: a tool call's result was delivered, whatever it listed first.
        if let Some(Outgoing::Result(_, reply)) = self.queue.front_mut()
            && let Some(outcome) = reply.alt.as_ref().and_then(|a| {
                let binding = if a.tool { &[][..] } else { &a.binding[..] };
                Some(a.outcome(a.owner.trip_for(binding)?))
            })
        {
            // Also drops the restart: a replaced result is not the delivered one.
            reply.outcome = outcome;
            reply.alt = None;
        }
        let bytes = match self.queue.front() {
            None => return Poll::Ready(Ok(())),
            Some(Outgoing::Open) => {
                let announced: Vec<Value> = self
                    .session
                    .announced
                    .iter()
                    .map(|(s, t)| json!({"server_id": s, "tool_id": t}))
                    .collect();
                wire(
                    &json!({"type": "open", "relay_version": RELAY_VERSION, "announced": announced}),
                )
            }
            Some(Outgoing::Run(key)) => {
                let key = *key;
                let late = Instant::now() >= key.0 + WORKER_WAIT;
                match self.unsent.get(&key) {
                    Some(job) if job.ctl.live() && !late => {
                        let mut run = json!({"type": "run", "run": self.runs.len(), "code": job.code,
                            "timeout_seconds": job.timeout_seconds});
                        if let Some(input) = &job.input {
                            run["input"] = input.clone();
                        }
                        wire(&run)
                    }
                    _ => {
                        self.queue.pop_front();
                        if let Some(job) = self.unsent.remove(&key) {
                            let code = if job.ctl.live() {
                                Code::Busy
                            } else {
                                Code::Cancelled
                            };
                            let _ = job.events.send(ended(code));
                        }
                        self.pool.release(self.id, key);
                        return Poll::Ready(Ok(()));
                    }
                }
            }
            Some(Outgoing::Result(number, reply)) => {
                let (number, run) = (*number, &self.runs[*number]);
                // A stopped run gets its cancel instead.
                if run.answered
                    || run.cancelled
                    || !run.ctl.live()
                    || !run.open.contains(&reply.call_id)
                {
                    self.queue.pop_front();
                    return Poll::Ready(Ok(()));
                }
                let bytes = wire(
                    &json!({"type": "tool_result", "run": number, "call_id": reply.call_id,
                    "outcome": reply.outcome}),
                );
                let total = run.to_core + bytes.len() as u64;
                if bytes.len() - 4 > MAX_FRAME || total + CANCEL_ROOM > MAX_TOTAL {
                    // S2: this run alone ends; its cancel still fits. Its other calls lose their authority now, not when
                    // its task looks. Retiring takes the gate itself.
                    drop(_gate);
                    run.ctl.lose();
                    run.ctl.retire();
                    let _ = run.events.send(Event::Ended {
                        code: Code::ResourceLimitExceeded,
                        limit: Some(("bridge_bytes", total)),
                        execution: None,
                    });
                    self.queue.pop_front();
                    self.cancel(number, "user");
                    return Poll::Ready(Ok(()));
                }
                bytes
            }
            Some(Outgoing::Cancel(number, reason)) => {
                if self.runs[*number].answered {
                    self.queue.pop_front();
                    return Poll::Ready(Ok(()));
                }
                wire(&json!({"type": "cancel", "run": number, "reason": reason}))
            }
            Some(Outgoing::Stop(reason)) => wire(&json!({"type": "stop", "reason": reason})),
        };
        let Some(w) = self.writer.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let off = match Pin::new(&mut **w).poll_write(cx, &bytes) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(0)) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
            Poll::Ready(Ok(n)) => n,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
        };
        let size = bytes.len() as u64;
        let mut held = Vec::new();
        let (mut run_frame, mut answers) = (None, None);
        match self.queue.pop_front() {
            Some(Outgoing::Open) => self.opened = true,
            Some(Outgoing::Run(key)) => {
                if let Some(job) = self.unsent.remove(&key) {
                    let _ = job.events.send(Event::Sent(Instant::now()));
                    run_frame = Some(self.runs.len());
                    self.runs.push(OnCore::new(key, job, size));
                }
            }
            Some(Outgoing::Result(number, reply)) => {
                let run = &mut self.runs[number];
                run.to_core += size;
                answers = Some((number, reply.call_id));
                // server-scale S4: the prepared result is delivered from its first byte on.
                if let Some(restart) = reply.alt.as_ref().and_then(|a| a.restart.as_ref()) {
                    restart.delivered();
                }
                held = reply.held;
            }
            Some(Outgoing::Cancel(number, _)) => self.runs[number].to_core += size,
            Some(Outgoing::Stop(_)) | None => {}
        }
        self.writing = Some(Writing {
            bytes,
            off,
            run: run_frame,
            answers,
            _held: held,
        });
        Poll::Ready(Ok(()))
    }
}

impl OnCore {
    /// A run whose `run` frame is being written; the job is kept until `started`, for `closing`.
    fn new(key: Key, job: Job, sent: u64) -> Self {
        Self {
            key,
            events: job.events.clone(),
            ctl: job.ctl.clone(),
            job: Some(job),
            started: false,
            answered: false,
            given_back: false,
            cancelled: false,
            overdue: None,
            next_call: 0,
            open: BTreeSet::new(),
            to_core: sent,
            from_core: 0,
            after_violation: None,
        }
    }
}

/// Open calls of one run and its calls in all (S2); the core holds the same counts.
pub(crate) const OPEN_CALLS: usize = 8;
pub(crate) const TOOL_CALLS: u64 = 128;

/// Whether a core frame of `size` fits its run: what comes before the result leaves it its own room.
fn fits(run: &OnCore, size: u64, result: bool) -> bool {
    let cap = if result {
        MAX_TOTAL
    } else {
        MAX_TOTAL - 4 - MAX_FRAME as u64
    };
    run.from_core + size <= cap
}

/// What the unit tests of the run see of a pool and of its reader.
#[cfg(test)]
pub(crate) mod seam {
    use super::*;

    impl Pool {
        /// The cores the pool holds: the runs with a place on each, and whether its writer is unsettled.
        pub(crate) fn cores(&self) -> Vec<(usize, bool)> {
            let state = self.state();
            let cores = state.cores.values();
            cores
                .map(|core| (core.runs.len(), until(&core.unsettled).is_some()))
                .collect()
        }
    }

    /// What a run's direction to its core keeps free for its `cancel`.
    pub(crate) const RESERVE: u64 = CANCEL_ROOM;

    pub(crate) fn frame(body: &Value) -> Vec<u8> {
        wire(body)
    }

    /// What a core frame says, if it is one: its name and its run, or the version or code it carries.
    pub(crate) fn decoded(bytes: &[u8]) -> Option<(&'static str, Option<u64>, Option<Code>)> {
        let run = |n: usize| Some(n as u64);
        Some(match decode(bytes)? {
            FromCore::Hello(version) => ("hello", Some(version), None),
            FromCore::Ready => ("ready", None, None),
            FromCore::Started(n) => ("started", run(n), None),
            FromCore::Call { run: n, .. } => ("tool_call", run(n), None),
            FromCore::Result(n, _) => ("result", run(n), None),
            FromCore::Closing => ("closing", None, None),
            FromCore::Ended(_, code) => ("ended", None, code),
        })
    }

    /// The owner's end of the core's reader.
    pub(crate) struct Reads(mpsc::Receiver<Read>);

    impl Reads {
        /// The next item, `None` once the reader is gone.
        pub(crate) async fn next(&mut self) -> Option<&'static str> {
            Some(match self.0.recv().await? {
                Read::Frame(_) => "frame",
                Read::Broken => "broken",
                Read::End => "end",
            })
        }
    }

    /// The core's reader task over `source`, as a link starts it.
    pub(crate) fn reader(
        source: Box<dyn AsyncRead + Send + Unpin>,
    ) -> (Reads, impl Future<Output = ()> + Send) {
        let (tx, rx) = mpsc::channel(1);
        (Reads(rx), read_frames(source, tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Stop;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn relay_wire_keeps_the_exact_body_and_big_endian_length() {
        let frame = json!({"type": "run", "code": "λ\n\"\\".repeat(1024)});
        let body = serde_json::to_vec(&frame).unwrap();
        let bytes = wire(&frame);
        assert_eq!(bytes[..4], (body.len() as u32).to_be_bytes());
        assert_eq!(&bytes[4..], body.as_slice());
    }

    #[test]
    fn relay_decode_preserves_nested_values_and_rejects_invalid_shapes() {
        let mut call = json!({"type": "tool_call", "run": 2, "call_id": 1,
            "server_id": "s", "tool_id": "t", "arguments": {"items": [null, {"n": 7}]}});
        let Some(FromCore::Call { arguments, .. }) = decode(&wire(&call)[4..]) else {
            panic!("expected tool_call");
        };
        assert_eq!(Value::Object(arguments), call["arguments"]);
        call["arguments"] = json!([]);
        assert!(decode(&wire(&call)[4..]).is_none());

        let mut result = json!({"type": "result", "run": 2, "execution": {"run_id": "r",
            "status": "completed", "output": {"value": [14, null], "content": []},
            "error": null, "cleanup": "deferred", "calls": []}});
        let Some(FromCore::Result(2, execution)) = decode(&wire(&result)[4..]) else {
            panic!("expected result");
        };
        assert_eq!(execution, result["execution"]);
        result["execution"]["cleanup"] = json!("verified");
        assert!(decode(&wire(&result)[4..]).is_none());
    }

    fn job(stopped: bool) -> (Job, mpsc::UnboundedReceiver<Event>) {
        let (events, heard) = mpsc::unbounded_channel();
        let ctl = Arc::new(RunCtl::default());
        if stopped {
            ctl.stop(Stop::User);
        }
        let job = Job {
            code: "g".into(),
            input: None,
            timeout_seconds: 1,
            ctl,
            events,
        };
        (job, heard)
    }

    fn worker(phase: Phase, slot: usize) -> (Worker, mpsc::UnboundedReceiver<Command>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let worker = Worker {
            phase,
            runs: HashSet::new(),
            tx,
            unsettled: Arc::default(),
            slot,
        };
        (worker, rx)
    }

    /// S4: a run that an ending core gives back is answered when it may not wait any longer.
    #[tokio::test(start_paused = true)]
    async fn an_ending_core_answers_a_run_that_may_not_wait() {
        let pool = Arc::new(Pool::new(CoreLaunch::unavailable()));
        let old = (Instant::now(), 0);
        tokio::time::advance(WORKER_WAIT).await;
        for (key, stopped, expected) in [
            ((Instant::now(), 1), true, Code::Cancelled),
            (old, false, Code::Busy),
        ] {
            let (tx, commands) = mpsc::unbounded_channel();
            let (job, mut heard) = job(stopped);
            let _ = tx.send(Command::Run(key, job));
            pool.remove(0, commands, None);
            assert!(
                matches!(heard.try_recv(), Ok(Event::Ended { code, .. }) if code == expected),
                "{expected:?}"
            );
            assert!(pool.state().queue.is_empty(), "{expected:?}");
        }
    }

    /// A start refused at the boundary never happened: a run that arrived meanwhile is not answered for it, and the
    /// pool starts again.
    #[tokio::test(start_paused = true)]
    async fn a_refused_start_answers_no_waiting_run_and_is_made_again() {
        let opened = Arc::new(AtomicUsize::new(0));
        let (first, mut first_heard) = job(false);
        let (late, mut late_heard) = job(false);
        let first_ctl = first.ctl.clone();
        let late = Arc::new(Mutex::new(Some(late)));
        let shared: Arc<OnceLock<Arc<Pool>>> = Arc::default();
        let (count, held) = (opened.clone(), shared.clone());
        let pool = Arc::new(Pool::new(CoreLaunch::Pipes(Box::new(move || {
            if count.fetch_add(1, Ordering::SeqCst) > 0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            // The one waiting run goes while its core starts, so the second check refuses.
            first_ctl.stop(Stop::User);
            let (pool, late) = (held.get().expect("the pool").clone(), late.clone());
            let (output, input) = tokio::io::split(tokio::io::duplex(64).0);
            Ok(run::Core {
                output: Box::new(output),
                input: Box::new(input),
                // Another run arrives before the refused start is taken back.
                terminate: Box::new(move || {
                    if let Some(job) = late.lock().unwrap().take() {
                        pool.state().queue.insert((Instant::now(), 1), job);
                    }
                }),
                exit: Box::pin(std::future::ready(true)),
            })
        }))));
        let _ = shared.set(pool.clone());
        let downstream = Downstream::new(
            crate::broker::Registration::default(),
            crate::broker::Principal {
                mode: crate::settings::Mode::G,
            },
            Arc::new(crate::job::FakeJob(Ok(()))),
            crate::downstream::Launch::Pipes(Box::new(|_| Err(io::ErrorKind::NotFound.into()))),
        );
        let session = Session {
            downstream: Arc::new(downstream),
            announced: Arc::default(),
            order: Arc::default(),
        };
        let (core, commands) = worker(Phase::Starting, 0);
        let unsettled = core.unsettled.clone();
        {
            let mut state = pool.state();
            state.session = Some(session.clone());
            state.queue.insert((Instant::now(), 0), first);
            state.next_core = 1;
            state.cores.insert(0, core);
        }
        link(pool.clone(), 0, 0, session, commands, unsettled).await;
        assert!(matches!(
            first_heard.try_recv(),
            Ok(Event::Ended {
                code: Code::Cancelled,
                ..
            })
        ));
        assert!(late_heard.try_recv().is_err(), "not answered");
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(opened.load(Ordering::SeqCst), 2, "started again");
    }

    /// review-G3b B: a start that fails and leaves its child keeps the place unused until that child's exit is seen.
    #[tokio::test(start_paused = true)]
    async fn a_failed_start_that_leaves_a_child_frees_its_place_once_the_child_is_gone() {
        use crate::spawn::testing::{Fake, Observe, fixture, install};
        const SLOT: usize = 7;
        let kind = spawn::Kind::Core(spawn::Slot::new(SLOT).expect("a slot"));
        let root = fixture("pool-lost-slot", "codemode.exe");
        let pool = Arc::new(Pool::new(CoreLaunch::Exe(root.to_path_buf())));
        let downstream = Downstream::new(
            crate::broker::Registration::default(),
            crate::broker::Principal {
                mode: crate::settings::Mode::G,
            },
            Arc::new(crate::job::UncontainedJob),
            crate::downstream::Launch::Pipes(Box::new(|_| Err(io::ErrorKind::NotFound.into()))),
        );
        let session = Session {
            downstream: Arc::new(downstream),
            announced: Arc::default(),
            order: Arc::default(),
        };
        let (core, commands) = worker(Phase::Starting, SLOT);
        let unsettled = core.unsettled.clone();
        let (waiting, mut heard) = job(false);
        {
            let mut state = pool.state();
            state.session = Some(session.clone());
            state.queue.insert((Instant::now(), 0), waiting);
            state.next_core = 1;
            state.cores.insert(0, core);
        }
        let installed = install(std::rc::Rc::new(Fake::new(Observe::Never)));
        link(pool.clone(), 0, SLOT, session, commands, unsettled).await;
        assert!(matches!(heard.try_recv(), Ok(Event::Ended { .. })));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            pool.state().lost.contains(&SLOT),
            "not used while unconfirmed"
        );
        drop(installed);
        // The child's end is real; the clock is not.
        for _ in 0..500 {
            if pool.state().lost.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(pool.state().lost.is_empty(), "the place is free again");
        assert_eq!(spawn::occupied(kind), None);
    }
}

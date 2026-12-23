//! `codemode relay` (long-parallel-runs spec S4–S9): one shared Worker and its runs for the Gateway over stdin and
//! stdout, relay version 3. The core sends `hello`, takes `open` and starts the Worker; after `ready` it runs the
//! scripts the Gateway sends and ends with `ended`. The order of both directions is the protocol's `Order`.
//!
//! Three threads: this one starts and supervises the Worker and owns every run; one reads the Gateway and turns its
//! frames into Worker commands; one writes stdout, so that a Gateway that reads slowly holds back no deadline.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::relay::{
    ClosingReason, CoreFrame, Delivery, GatewayFrame, MAX_FRAME, MAX_RUN_FRAME, MAX_TOTAL, Order,
    result_frame,
};
use codemode_protocol::{
    CancelReason, Cleanup, ErrorBody, ErrorCode, ExecutionResult, FrameReader, HostSession, Json,
    PROTOCOL_VERSION, Profile, RunId, Stage, WireError, limits, write_frame,
};
use codemode_sandbox::windows::{
    WindowsBackend, clean_stale_runs, control, new_run_id, observe_process, process_state,
    redact_io,
};
use codemode_sandbox::{
    Backend, Command, Commands, Core, Policy, ProcessRecord, ProcessRole, SharedWorker, inbox,
};

use crate::latch::{self, Refusal, Store};
use crate::run_code::{Steps, admitted, body, result_json, spawn};

/// How often a wait for `open` looks for a console signal.
const CONSOLE_POLL: Duration = Duration::from_millis(100);
/// Unwritten output past this means the Gateway no longer reads: eight runs have at most this much unread.
const MAX_QUEUED: u64 = limits::RUNS_PER_WORKER as u64 * MAX_TOTAL;
/// How long the last frames may take to be read before the core exits without them.
const DRAIN: Duration = Duration::from_secs(5);

pub fn run() -> ExitCode {
    control::run_lock_covers_close();
    let Ok(worker_id) = new_run_id() else {
        return ExitCode::FAILURE;
    };
    let pid = std::process::id();
    let identity = observe_process(pid)
        .and_then(|own| own.ok_or_else(|| io::Error::other("own process not found")))
        .and_then(|own| process_state(&own))
        .map(|(created, _)| (pid, created));
    let seams = Seams {
        admit: admitted,
        backend: WindowsBackend::counting_from,
        store: latch::Dir::runs(),
        identity,
        judge: |dir| latch::before_start(dir, || clean_stale_runs().map(|stale| stale.removed)),
        ids: Box::new(|| new_run_id().ok()),
        console: control::signalled,
        wake: control::request_cancel,
    };
    match serve(io::stdin(), io::stdout(), worker_id, seams) {
        Cleanup::Verified => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

/// The judgement of the locks before a Start.
type Judge<S> = fn(&mut S) -> Option<Refusal>;
/// A new ID for each run of the Gateway.
type Ids = Box<dyn FnMut() -> Option<RunId> + Send>;

/// The seams of one core: the latch check, the backend (given the instant the preparation deadline counts from), the
/// run lock's store, the writing core's identity (process ID, creation time), the judgement before each Start, the run
/// IDs, and the console signal and wake of `control`.
struct Seams<A, F, S> {
    admit: A,
    backend: F,
    store: io::Result<S>,
    identity: io::Result<(u32, u64)>,
    judge: Judge<S>,
    ids: Ids,
    console: fn() -> bool,
    wake: fn(),
}

/// One core over input and out. Returns what is known about the Worker's cleanup.
fn serve<B: Backend, S: Store + Clone + 'static>(
    input: impl Read + Send + 'static,
    out: impl Write + Send + 'static,
    worker_id: RunId,
    seams: Seams<impl FnOnce(&mut HostSession) -> bool, impl FnOnce(Instant) -> B, S>,
) -> Cleanup
where
    B::Output: Send + 'static,
{
    let (commands, inbox) = inbox();
    let link = Arc::new(Link::new(commands, seams.ids, seams.wake));
    link.change(|state| {
        state.send(CoreFrame::Hello {
            ipc_version: PROTOCOL_VERSION,
        })
    });
    let writer = link.clone();
    let reader = link.clone();
    let threads = thread::Builder::new()
        .name("relay-out".to_owned())
        .spawn(move || write_out(&writer, out))
        .and_then(|_| {
            thread::Builder::new()
                .name("relay-in".to_owned())
                .spawn(move || read_gateway(input, &reader))
        });
    if threads.is_err() {
        return Cleanup::Unknown;
    }
    let mut relay = Relay {
        link: link.clone(),
        worker_id,
        store: seams.store,
        identity: seams.identity,
        judge: seams.judge,
        console: seams.console,
        locked: false,
    };
    let (cleanup, error) = match link.opened(seams.console) {
        Some(Ok(())) => match relay.start(seams.admit, seams.backend) {
            Ok(shared) => {
                link.change(State::ready);
                let report = shared.serve(inbox, &mut relay);
                relay.settled(report.cleanup);
                (report.cleanup, None)
            }
            Err((error, cleanup)) => (cleanup, Some(error)),
        },
        Some(Err(error)) => (Cleanup::Unknown, Some(error)),
        None => (Cleanup::Unknown, None),
    };
    link.change(|state| state.ended(cleanup, error));
    link.drain();
    cleanup
}

/// What the three threads share.
struct Link {
    state: Mutex<State>,
    changed: Condvar,
    commands: Commands,
    /// Wakes blocked waits and refuses new phases (`control::request_cancel`); a seam for tests.
    wake: fn(),
}

impl Link {
    fn new(commands: Commands, ids: Ids, wake: fn()) -> Self {
        Self {
            state: Mutex::new(State::new(ids)),
            changed: Condvar::new(),
            commands,
            wake,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>, most: Duration) -> MutexGuard<'a, State> {
        self.changed
            .wait_timeout(state, most)
            .map_or_else(|e| e.into_inner().0, |(state, _)| state)
    }

    /// Changes the state, which may queue output; a queue nobody reads stops the Worker.
    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.lock();
        let got = change(&mut state);
        if state.queued > MAX_QUEUED && !state.eof {
            let stop = state.lost();
            self.command(stop);
        }
        self.changed.notify_all();
        got
    }

    /// The command goes first, then the wake: the Worker's output that the wake breaks is read after the stop.
    fn command(&self, command: Command) {
        let stop = matches!(command, Command::Stop { .. });
        self.commands.send(command);
        if stop {
            (self.wake)();
        }
    }

    /// The content verdict of `open`; None when the Gateway or the console ended the core first.
    fn opened(&self, console: fn() -> bool) -> Option<Result<(), ErrorBody>> {
        let mut state = self.lock();
        loop {
            if let Some(open) = &state.open {
                return Some(open.clone());
            }
            if state.gone() || console() {
                return None;
            }
            state = self.wait(state, CONSOLE_POLL);
        }
    }

    /// Waits for the queued frames to be written, but not for a Gateway that stopped reading.
    fn drain(&self) {
        let until = Instant::now() + DRAIN;
        let mut state = self.lock();
        while state.queued > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = self.wait(state, left);
        }
    }
}

/// A run the Gateway sent, by its number.
struct Sent {
    id: RunId,
    started: bool,
    /// The Worker's ID of each written call, by the call ID on the relay. A call the core refuses has no frame, and the
    /// relay numbers its calls without a gap.
    calls: Vec<u32>,
}

/// The relay's side of the core: the order of both directions, the runs, and the output that waits.
struct State {
    order: Order,
    out: VecDeque<Vec<u8>>,
    /// The bytes not yet written, the one being written included.
    queued: u64,
    /// Set by `open`: its content verdict.
    open: Option<Result<(), ErrorBody>>,
    announced: Vec<(String, String)>,
    runs: Vec<Sent>,
    ids: Ids,
    ready: bool,
    closing: bool,
    /// The Gateway sent `stop`: only `ended` follows.
    stopped: bool,
    violation: bool,
    /// The Gateway's end of input, or of output.
    eof: bool,
}

impl State {
    fn new(ids: Ids) -> Self {
        Self {
            order: Order::default(),
            out: VecDeque::new(),
            queued: 0,
            open: None,
            announced: Vec::new(),
            runs: Vec::new(),
            ids,
            ready: false,
            closing: false,
            stopped: false,
            violation: false,
            eof: false,
        }
    }

    /// No new script starts.
    fn gone(&self) -> bool {
        self.stopped || self.violation || self.eof
    }

    /// Queues one frame; false when the order does not take it, such as a result of a run that was given back.
    fn push(&mut self, bytes: Vec<u8>) -> bool {
        if self.order.core(&bytes).is_err() {
            return false;
        }
        self.queued += bytes.len() as u64;
        self.out.push_back(bytes);
        true
    }

    fn send(&mut self, frame: CoreFrame) -> bool {
        frame
            .to_json()
            .to_bytes()
            .is_ok_and(|bytes| self.push(bytes))
    }

    /// The end of input or of output.
    fn lost(&mut self) -> Command {
        self.eof = true;
        Command::Stop {
            reason: CancelReason::Shutdown,
        }
    }

    fn violated(&mut self) -> Command {
        self.violation = true;
        Command::Stop {
            reason: CancelReason::Violation,
        }
    }

    /// One Gateway frame: the order's verdict on it, and what the Worker is told.
    fn take(&mut self, bytes: &[u8]) -> (Result<Delivery, WireError>, Option<Command>) {
        let verdict = self.order.gateway(bytes);
        let command = match &verdict {
            Err(_) => Some(self.violated()),
            Ok(Delivery::Drop) => None,
            Ok(Delivery::Reject(error)) => {
                self.reject(error.clone());
                None
            }
            Ok(Delivery::Take(frame)) => self.command(frame.clone()),
        };
        (verdict, command)
    }

    /// Content the protocol refused: of `open`, or of a run, which gets its result here.
    fn reject(&mut self, error: ErrorBody) {
        if self.open.is_none() {
            self.open = Some(Err(error));
            return;
        }
        let Some(id) = (self.ids)() else {
            return;
        };
        let mut session = HostSession::new(id.clone(), Profile::P0);
        session.fail(error);
        let number = self.runs.len();
        self.runs.push(Sent {
            id,
            started: false,
            calls: Vec::new(),
        });
        self.write_result(number, session.finish(Cleanup::Deferred));
    }

    fn command(&mut self, frame: GatewayFrame) -> Option<Command> {
        Some(match frame {
            GatewayFrame::Open { announced } => {
                self.announced = announced;
                self.open = Some(Ok(()));
                return None;
            }
            GatewayFrame::Run {
                run: _,
                code,
                input,
                timeout_seconds,
            } => {
                // Without an ID the core cannot go on: its numbers would no longer name its runs.
                let Some(run_id) = (self.ids)() else {
                    return Some(self.lost());
                };
                self.runs.push(Sent {
                    id: run_id.clone(),
                    started: false,
                    calls: Vec::new(),
                });
                Command::Run {
                    run_id,
                    code,
                    input: input.unwrap_or(Json::Null),
                    timeout: Duration::from_secs(timeout_seconds.into()),
                }
            }
            GatewayFrame::ToolResult {
                run,
                call_id,
                outcome,
            } => {
                let run = self.runs.get(run as usize)?;
                Command::ToolResult {
                    run_id: run.id.clone(),
                    call_id: *run.calls.get(call_id as usize)?,
                    outcome,
                }
            }
            GatewayFrame::Cancel { run, reason } => Command::Cancel {
                run_id: self.runs.get(run as usize)?.id.clone(),
                reason,
            },
            GatewayFrame::Stop { reason } => {
                self.stopped = true;
                Command::Stop { reason }
            }
        })
    }

    fn number(&self, run_id: &RunId) -> Option<usize> {
        self.runs.iter().position(|run| run.id == *run_id)
    }

    /// `ready`, unless the Gateway already ended the core during the start.
    fn ready(&mut self) {
        if !self.gone() {
            self.ready = self.send(CoreFrame::Ready);
        }
    }

    fn close(&mut self, reason: ClosingReason) {
        if !self.closing && !self.stopped {
            self.closing = self.send(CoreFrame::Closing { reason });
        }
    }

    /// Writes an authorized call under the next relay ID. Over a frame or total cap the Gateway cannot be asked: only
    /// this run ends.
    fn tool_call(
        &mut self,
        run_id: &RunId,
        call_id: u32,
        server_id: &str,
        tool_id: &str,
        arguments: &Json,
    ) -> Option<Command> {
        let number = self.number(run_id)?;
        if self.stopped {
            return None;
        }
        let frame = CoreFrame::ToolCall {
            run: number as u32,
            call_id: self.runs[number].calls.len() as u32,
            server_id: server_id.to_owned(),
            tool_id: tool_id.to_owned(),
            arguments: arguments.clone(),
        };
        if !self.send(frame) {
            return Some(Command::Cancel {
                run_id: run_id.clone(),
                reason: CancelReason::Violation,
            });
        }
        self.runs[number].calls.push(call_id);
        None
    }

    /// A supervised run's result.
    fn result(&mut self, result: ExecutionResult) {
        let Some(number) = self.number(&result.run_id) else {
            return;
        };
        // Given back: the Gateway runs it elsewhere, or is gone.
        if self.stopped || (self.gone() && !self.runs[number].started) {
            return;
        }
        // The end of input closes the Worker before its runs are answered.
        if self.eof {
            self.close(ClosingReason::Failed);
        }
        self.write_result(number, result);
    }

    /// The written calls keep their relay IDs; calls without a frame come after them.
    fn write_result(&mut self, number: usize, mut result: ExecutionResult) {
        let written = &self.runs[number].calls;
        let mut next = written.len();
        for call in &mut result.calls {
            let at = written.iter().position(|id| *id == call.call_id);
            call.call_id = at.unwrap_or_else(|| {
                next += 1;
                next - 1
            }) as u32;
        }
        result.calls.sort_by_key(|call| call.call_id);
        if let Ok(bytes) = result_frame(number as u32, result_json(&result)) {
            self.push(bytes);
        }
    }

    /// The last frame. A Ready core has said `closing`, unless the Gateway stopped it; only a core that was never Ready
    /// says why it ends.
    fn ended(&mut self, cleanup: Cleanup, error: Option<ErrorBody>) {
        if self.ready {
            self.close(ClosingReason::Failed);
        }
        let error = (!self.ready).then(|| match self.violation {
            true => body(
                ErrorCode::VerificationFailed,
                Stage::Validated,
                "relay violation",
            ),
            false => error.unwrap_or_else(stopped_before_ready),
        });
        self.send(CoreFrame::Ended { cleanup, error });
    }
}

fn stopped_before_ready() -> ErrorBody {
    body(
        ErrorCode::WorkerTerminated,
        Stage::Bootstrapping,
        "stopped before Ready",
    )
}

/// A panic of the Gateway's reader leaves no way to end the Worker from outside, so it ends it as the end of input does.
struct EndOnPanic<'a>(&'a Link);

impl Drop for EndOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            let stop = self.0.change(State::lost);
            self.0.command(stop);
        }
    }
}

/// Every Gateway frame. After a violation it only drains, so that the Gateway's writes do not block.
fn read_gateway(input: impl Read, link: &Link) {
    let _end = EndOnPanic(link);
    // The order holds the caps per run and direction; a core has no total.
    let mut frames = FrameReader::new(input, MAX_RUN_FRAME, u64::MAX);
    loop {
        let read = frames.read_frame();
        let command = link.change(|state| match &read {
            _ if state.violation => None,
            Ok(Some(bytes)) => state.take(bytes).1,
            Ok(None) | Err(WireError::Io(_) | WireError::Truncated) => Some(state.lost()),
            Err(_) => Some(state.violated()),
        });
        // `change` has let the lock go: this thread alone sends the Gateway's commands, so their order holds.
        if let Some(command) = command {
            link.command(command);
        }
        if !matches!(read, Ok(Some(_))) {
            return;
        }
    }
}

/// Writes the queued frames for as long as the process lives; a write failure is the end of the relay.
fn write_out(link: &Link, mut out: impl Write) {
    let mut state = link.lock();
    loop {
        let Some(bytes) = state.out.pop_front() else {
            state = link.wait(state, CONSOLE_POLL);
            continue;
        };
        drop(state);
        let written = write_frame(&mut out, &bytes, MAX_FRAME).is_ok() && out.flush().is_ok();
        state = link.lock();
        state.queued = state.queued.saturating_sub(bytes.len() as u64);
        // Later frames are still taken and fail the same way, so that the end does not wait for them.
        if !written && !state.eof {
            let stop = state.lost();
            link.command(stop);
        }
        link.changed.notify_all();
    }
}

/// The relay's steps around Worker creation (the run lock) and what it does for the runs.
struct Relay<S> {
    link: Arc<Link>,
    /// The Worker's ID, which names the run lock.
    worker_id: RunId,
    store: io::Result<S>,
    identity: io::Result<(u32, u64)>,
    judge: Judge<S>,
    console: fn() -> bool,
    locked: bool,
}

impl<S: Store + Clone + 'static> Relay<S> {
    /// The latch check, probe, prepare, spawn, Hello and Ready. Err is why this core has no Worker.
    fn start<B: Backend>(
        &mut self,
        admit: impl FnOnce(&mut HostSession) -> bool,
        backend: impl FnOnce(Instant) -> B,
    ) -> Result<SharedWorker<B>, (ErrorBody, Cleanup)> {
        let mut session = HostSession::new(self.worker_id.clone(), Profile::P0);
        let opened = Instant::now();
        let Some((sandbox, worker)) = spawn(&mut session, admit, || backend(opened), self) else {
            let error = session.finish(Cleanup::Unknown).error;
            return Err((error.unwrap_or_else(stopped_before_ready), Cleanup::Unknown));
        };
        SharedWorker::open(sandbox, worker).map_err(|(error, report)| {
            self.settled(report.cleanup);
            let error = match report.violation {
                true => body(
                    ErrorCode::VerificationFailed,
                    Stage::Reaped,
                    "drive set changed",
                ),
                false => error,
            };
            (error, report.cleanup)
        })
    }

    /// Removes this core's lock, then its second file; a lock that cannot be removed keeps both.
    fn release(&mut self) {
        if let (true, Ok(store)) = (self.locked, &mut self.store)
            && store
                .remove(&latch::run_lock_name(self.worker_id.as_str()))
                .is_ok()
        {
            let _ = store.remove(&latch::processes_name(self.worker_id.as_str()));
        }
    }

    /// While this core lives only it deletes its run lock, after a verified cleanup or a proven non-entry; otherwise a
    /// start removes it once this core and its processes have ended.
    fn settled(&mut self, cleanup: Cleanup) {
        if cleanup == Cleanup::Verified {
            self.release();
        }
    }
}

impl<S: Store + Clone + 'static> Steps for Relay<S> {
    fn policy(&self) -> Policy {
        Policy::SHARED
    }

    fn recorder(&mut self) -> Option<ProcessRecord> {
        let mut store = self.store.as_ref().ok()?.clone();
        let run_id = self.worker_id.as_str().to_owned();
        Some(Box::new(move |role, pid, created| {
            let role = match role {
                ProcessRole::Launcher => "launcher",
                ProcessRole::Worker => "worker",
            };
            latch::record_process(&mut store, &run_id, role, pid, created).is_ok()
        }))
    }

    /// The relay core writes no main lock: its run lock stays, and the next start judges what is left.
    fn unverified(&mut self, _: &mut HostSession, _: Cleanup) {}

    /// The run lock is written after the latch check, probe and prepare and before spawn, the first point at which a
    /// Worker may exist (spec R10). A core already told to end stops first, with no lock.
    fn before_spawn(&mut self, session: &mut HostSession) -> bool {
        if self.link.lock().gone() || (self.console)() {
            session.fail(body(
                ErrorCode::WorkerTerminated,
                Stage::Prepared,
                "stopped before Ready",
            ));
            return false;
        }
        let run_id = self.worker_id.as_str();
        // The second file exists before the lock, so a lock without it is one of an older version.
        let written = match (&mut self.store, &self.identity) {
            (Ok(store), Ok((pid, created))) => {
                let processes = latch::processes_name(run_id);
                store.append(&processes, "").and_then(|()| {
                    latch::write_run_lock(store, run_id, *pid, *created).inspect_err(|_| {
                        let _ = store.remove(&processes);
                    })
                })
            }
            (Err(e), _) => Err(io::Error::new(e.kind(), "run lock store unavailable")),
            (_, Err(e)) => Err(io::Error::new(e.kind(), "core identity unavailable")),
        };
        if let Err(e) = written {
            let message = format!("run lock not written: {}", redact_io(&e));
            session.fail(body(ErrorCode::CleanupFailed, Stage::Prepared, &message));
            return false;
        }
        self.locked = true;
        true
    }

    /// Removes the lock this core wrote when the sandbox proved that no Worker creation was attempted; a failed removal
    /// leaves it for a later start to judge.
    fn entry_not_reached(&mut self) {
        self.release();
    }
}

impl<S: Store> Core for Relay<S> {
    /// S16: `(server_id, "*")` admits every tool of that server; every other pair is exact.
    fn authorize(&self, server_id: &str, tool_id: &str) -> bool {
        self.link
            .lock()
            .announced
            .iter()
            .any(|(s, t)| s == server_id && (t == tool_id || t == "*"))
    }

    /// The lock judgement of S9, then `started`.
    fn starting(&mut self, run_id: &RunId) -> Result<(), ErrorBody> {
        let found = self.store.as_mut().ok().and_then(self.judge);
        let refused = |code, message: &str| Err(body(code, Stage::Ready, message));
        if let Some(refusal) = found {
            return refused(ErrorCode::CleanupFailed, refusal.message());
        }
        self.link.change(|state| {
            let Some(number) = state.number(run_id).filter(|_| !state.gone()) else {
                return refused(ErrorCode::WorkerTerminated, "stopped before Start");
            };
            if !state.send(CoreFrame::Started { run: number as u32 }) {
                return refused(ErrorCode::VerificationFailed, "started not written");
            }
            state.runs[number].started = true;
            Ok(())
        })
    }

    fn tool_call(
        &mut self,
        run_id: &RunId,
        call_id: u32,
        server_id: &str,
        tool_id: &str,
        arguments: &Json,
    ) {
        let cancel = self
            .link
            .change(|state| state.tool_call(run_id, call_id, server_id, tool_id, arguments));
        if let Some(cancel) = cancel {
            self.link.command(cancel);
        }
    }

    fn result(&mut self, result: ExecutionResult) {
        self.link.change(|state| state.result(result));
    }

    fn closing(&mut self, reason: ClosingReason) {
        self.link.change(|state| state.close(reason));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, VecDeque};
    use std::io::Cursor;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;

    use crate::latch::tests::Mem;
    use crate::run_code::tests::{Counting, Counts, LatchSeam};
    use codemode_protocol::{
        Envelope, HostInput, Limit, LimitKind, Message, Output, Payload, RunStatus, Side,
        WorkerRuns, decode, encode, parse,
    };
    use codemode_sandbox::{
        Capability, Fault, HostInfo, Inspection, Observation, Phase, Reap, RunOutcome, WORKER_AGE,
        WORKER_IDLE,
    };

    const RUN: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210";
    const HELLO: &str = r#"{"type":"hello","relay_version":3,"ipc_version":3}"#;
    const READY: &str = r#"{"type":"ready"}"#;
    const ENDED: &str = r#"{"type":"ended","cleanup":"verified","error":null}"#;
    const OPEN: &str =
        r#"{"type":"open","relay_version":3,"announced":[{"server_id":"synth","tool_id":"echo"}]}"#;
    const STOP: &str = r#"{"type":"stop","reason":"shutdown"}"#;
    const LAUNCHER: (u32, u64) = (40, 400);
    const WORKER: (u32, u64) = (41, 410);
    const EXPIRED: Duration = Duration::from_secs(31);
    const PATIENCE: Duration = Duration::from_secs(10);

    fn quiet() -> bool {
        false
    }
    fn nothing() {}

    fn worker_id() -> RunId {
        RunId::parse(RUN).unwrap()
    }

    /// Run n gets the ID of the digit n + 1, as in the vectors.
    fn ids() -> Ids {
        let mut n = 0_u8;
        Box::new(move || {
            n += 1;
            RunId::parse(&format!("{n:x}").repeat(32)).ok()
        })
    }

    fn get<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
        let Json::Object(pairs) = value else {
            return None;
        };
        pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn str_of<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
        match get(value, key) {
            Some(Json::String(text)) => Some(text),
            _ => None,
        }
    }

    fn number_of(value: &Json, key: &str) -> usize {
        match get(value, key) {
            Some(Json::Number(n)) => n.parse().unwrap(),
            _ => panic!("{key}"),
        }
    }

    fn parsed(text: &str) -> Json {
        parse(text.as_bytes()).unwrap()
    }

    fn run_frame(run: u32, code: &str, timeout: u32) -> String {
        format!(r#"{{"type":"run","run":{run},"code":"{code}","timeout_seconds":{timeout}}}"#)
    }

    fn reply(run: u32, call_id: u32, outcome: &str) -> String {
        format!(r#"{{"type":"tool_result","run":{run},"call_id":{call_id},"outcome":{outcome}}}"#)
    }

    const OK: &str = r#"{"status":"response_received","result":{"content":[]}}"#;

    /// A store shared with the scripted backend, so one event list shows the lock, spawn and reap order.
    #[derive(Clone, Default)]
    struct Log(
        Rc<RefCell<Mem>>,
        Rc<RefCell<Option<AppendHook>>>,
        Rc<Cell<bool>>,
    );

    // Log.0 is the store, Log.1 a hook called around each append and Log.2 a switch that makes every remove fail
    // with PermissionDenied and keep the file.
    /// Called around each append with whether the write is done, and the store.
    type AppendHook = Box<dyn FnMut(bool, &mut Mem)>;

    impl Store for Log {
        fn names(&self) -> io::Result<Vec<String>> {
            self.0.borrow().names()
        }
        fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
            for done in [false, true] {
                if done {
                    self.0.borrow_mut().append(name, text)?;
                }
                if let Some(hook) = self.1.borrow_mut().as_mut() {
                    hook(done, &mut self.0.borrow_mut());
                }
            }
            Ok(())
        }
        fn read(&self, name: &str) -> io::Result<String> {
            self.0.borrow().read(name)
        }
        fn remove(&mut self, name: &str) -> io::Result<()> {
            if self.2.get() {
                self.0.borrow_mut().events.push(format!("remove {name}"));
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.0.borrow_mut().remove(name)
        }
    }

    /// A pipe end the other side writes to; it ends when the writer is dropped.
    struct PipeIn {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: Cursor<Vec<u8>>,
    }

    impl Read for PipeIn {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            loop {
                match self.buf.read(out)? {
                    0 => match self.rx.recv() {
                        Ok(bytes) => self.buf = Cursor::new(bytes),
                        Err(_) => return Ok(0),
                    },
                    n => return Ok(n),
                }
            }
        }
    }

    struct PipeOut(mpsc::Sender<Vec<u8>>);

    impl Write for PipeOut {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .send(bytes.to_vec())
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn pipe() -> (PipeOut, PipeIn) {
        let (tx, rx) = mpsc::channel();
        let buf = Cursor::new(Vec::new());
        (PipeOut(tx), PipeIn { rx, buf })
    }

    fn framed(body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_frame(&mut out, body, MAX_RUN_FRAME).unwrap();
        out
    }

    /// The Worker's side of the fake backend.
    #[derive(Default)]
    struct Peer {
        runs: WorkerRuns,
        out: Option<mpsc::Sender<Vec<u8>>>,
        /// Host frames not yet taken by the harness.
        frames: VecDeque<Vec<u8>>,
        /// Answers by itself, by the script's code; the vector harness drives it otherwise.
        auto: bool,
        /// The replies each script still waits for before its result; None never ends.
        waiting: BTreeMap<RunId, Option<usize>>,
        /// What the Worker was told, for a Gateway thread.
        heard: Option<mpsc::Sender<String>>,
        user_time: Duration,
    }

    impl Peer {
        fn send(&mut self, run: &RunId, message: Message) {
            let body = self.runs.send(run, message).unwrap();
            if let Some(out) = &self.out {
                let _ = out.send(framed(&body));
            }
        }

        fn complete(&mut self, run: &RunId, value: Json) {
            let content = vec![];
            self.send(
                run,
                Message::Result {
                    output: Output { value, content },
                },
            );
            self.send(run, Message::Closed { reusable: true });
        }

        fn call(&mut self, run: &RunId, call_id: u32, tool: &str, arguments: Json) {
            let message = Message::ToolCall {
                call_id,
                server_id: "synth".to_owned(),
                tool_id: tool.to_owned(),
                arguments,
            };
            self.send(run, message);
        }

        fn told(&self, what: String) {
            if let Some(heard) = &self.heard {
                let _ = heard.send(what);
            }
        }

        /// The scripts of the thread tests: `hang`, `heap`, `calls <tool>...`, `stuck <tool>`, else a null result.
        fn hear(&mut self, frame: &[u8]) {
            match self.runs.receive(frame).unwrap() {
                HostInput::Start { run, payload, .. } => {
                    self.told("start".to_owned());
                    let Payload::Javascript { code, .. } = payload else {
                        panic!("payload")
                    };
                    let mut words = code.split(' ');
                    match words.next().unwrap() {
                        "hang" => {
                            self.waiting.insert(run, None);
                        }
                        "heap" => {
                            let error = ErrorBody {
                                limit: Some(Limit {
                                    kind: LimitKind::JsHeap,
                                    observed: 100 << 20,
                                }),
                                ..body(ErrorCode::ResourceLimitExceeded, Stage::Running, "heap")
                            };
                            // At the ceiling the Worker sends no `Closed` and goes on.
                            self.send(&run, Message::Error(error));
                        }
                        kind @ ("calls" | "stuck") => {
                            let tools: Vec<&str> = words.collect();
                            for (call_id, tool) in (0..).zip(&tools) {
                                self.call(&run, call_id, tool, parsed("{}"));
                            }
                            let waits = (kind == "calls").then_some(tools.len());
                            self.waiting.insert(run, waits);
                        }
                        _ => self.complete(&run, Json::Null),
                    }
                }
                HostInput::ToolResult { run, .. } => {
                    self.told("reply".to_owned());
                    if let Some(Some(left)) = self.waiting.get_mut(&run) {
                        *left -= 1;
                        if *left == 0 {
                            self.complete(&run, Json::Null);
                        }
                    }
                }
                HostInput::Cancel { run, .. } => {
                    self.told("cancel".to_owned());
                    self.send(&run, Message::Closed { reusable: true });
                }
                HostInput::Dropped => {}
            }
        }
    }

    /// A point of a start, and what happens there.
    type Cause = (&'static str, Box<dyn Fn()>);

    /// How a scripted start reaches its stop causes and backend entry (m2-followups spec R3).
    #[derive(Default)]
    struct Wiring {
        /// Applies a cause when the start reaches "enter", "spawn" (inside the backend call) or "reaped".
        at: Option<Cause>,
        /// Refuses `enter(Starting)` once the core was told to end, as a console or relay stop does.
        gate: Option<Arc<Link>>,
        /// `spawn_fixed_worker` fails.
        spawn_fault: bool,
        /// The scripted backend clock; the preparation deadline is judged against it.
        clock: Rc<Cell<Duration>>,
        /// The clock runs with the real one.
        real_clock: bool,
        /// The clock once the run lock has been written: the preparation time expires after the write.
        after_lock: Option<Duration>,
        /// Only the launcher is recorded before the spawn fails, as when the Worker is never identified.
        launcher_only: bool,
        /// Every write to the store fails from the spawn on.
        lose_store: bool,
        /// The reap proves nothing, as after a Host stop of the launcher.
        unconfirmed: bool,
        /// Replaces the Worker's output.
        output: Option<Box<dyn Read + Send>>,
        /// Set by a read of the output: the preparation time has passed.
        expired: Arc<AtomicBool>,
    }

    /// A shared-Worker backend with every capability; cleanup is verified.
    struct Scripted {
        log: Log,
        peer: Rc<RefCell<Peer>>,
        output: Option<Box<dyn Read + Send>>,
        /// Called with "prepare", "wake", "start" and "terminate" as the core reaches them.
        hook: Box<dyn FnMut(&str)>,
        wiring: Wiring,
        record: Option<ProcessRecord>,
        born: Instant,
    }

    impl Scripted {
        fn new(log: &Log, peer: &Rc<RefCell<Peer>>, mut wiring: Wiring) -> Self {
            let (tx, rx) = mpsc::channel();
            let hello = Envelope {
                run_id: worker_id(),
                seq: 0,
                message: Message::Hello {
                    worker_build_id: "fixed".into(),
                },
            };
            tx.send(framed(&encode(&hello, Side::Worker).unwrap()))
                .unwrap();
            peer.borrow_mut().out = Some(tx);
            let buf = Cursor::new(Vec::new());
            let output = wiring.output.take();
            Self {
                log: log.clone(),
                peer: peer.clone(),
                output: Some(output.unwrap_or_else(|| Box::new(PipeIn { rx, buf }))),
                hook: Box::new(|_| {}),
                wiring,
                record: None,
                born: Instant::now(),
            }
        }

        fn mark(&self, point: &str) {
            if let Some((at, cause)) = &self.wiring.at
                && *at == point
            {
                cause();
            }
        }
    }

    impl Backend for Scripted {
        type Process = ();
        type Output = Box<dyn Read + Send>;

        fn now(&mut self) -> Duration {
            if self.wiring.expired.load(Ordering::SeqCst) {
                return EXPIRED;
            }
            if self.wiring.real_clock {
                return self.born.elapsed();
            }
            let written = !self.log.0.borrow().events.is_empty();
            match self.wiring.after_lock {
                Some(time) if written => time,
                _ => self.wiring.clock.get(),
            }
        }
        fn host_info(&mut self) -> HostInfo {
            HostInfo {
                release: codemode_sandbox::WindowsRelease::H25H2,
                build: 26200,
                revision: 9278,
                arch: codemode_sandbox::Arch::X64,
            }
        }
        fn capabilities(&mut self) -> Vec<Capability> {
            Policy::SHARED.required().to_vec()
        }
        fn observe_probe(&mut self, _: bool) -> bool {
            true
        }
        fn prepare(&mut self, _: &Policy, _: &RunId) -> Result<(), Fault> {
            (self.hook)("prepare");
            Ok(())
        }
        fn spawn_fixed_worker(&mut self, _: &Policy, _: &RunId) -> Result<(), Fault> {
            self.log.0.borrow_mut().events.push("spawn".to_owned());
            self.mark("spawn");
            self.log.0.borrow_mut().fail |= self.wiring.lose_store;
            let records = !self.wiring.spawn_fault || self.wiring.launcher_only;
            if let Some(record) = &mut self.record
                && records
            {
                let launcher = record(ProcessRole::Launcher, LAUNCHER.0, LAUNCHER.1);
                if !self.wiring.spawn_fault
                    && !(launcher && record(ProcessRole::Worker, WORKER.0, WORKER.1))
                {
                    return Err(Fault::NotRecorded);
                }
            }
            match self.wiring.spawn_fault {
                true => Err(Fault::SetupFailed),
                false => Ok(()),
            }
        }
        fn record_processes(&mut self, record: ProcessRecord) {
            self.record = Some(record);
        }
        fn wake_on_stop(&mut self, _: &mut ()) {
            (self.hook)("wake");
        }
        fn enter(&mut self, _: &RunId, phase: Phase) -> bool {
            if phase != Phase::Starting {
                return true;
            }
            self.mark("enter");
            !self
                .wiring
                .gate
                .as_ref()
                .is_some_and(|link| link.lock().gone())
        }
        fn reaped(&mut self, _: &RunId, cleanup: Cleanup) -> Cleanup {
            self.mark("reaped");
            cleanup
        }
        fn observe(&mut self, _: &()) -> Observation {
            Observation {
                alive: true,
                supervised: true,
                enforced: Policy::SHARED.required().to_vec(),
            }
        }
        fn take_output(&mut self, _: &mut ()) -> Option<Box<dyn Read + Send>> {
            self.output.take()
        }
        fn deliver(&mut self, _: &mut (), _: &[u8], _: Duration) -> RunOutcome {
            RunOutcome::WorkerTerminated
        }
        fn cancel(&mut self, _: &mut (), _: &[u8], _: Duration) -> Option<bool> {
            None
        }
        fn terminate(&mut self, _: ()) -> Reap {
            self.log.0.borrow_mut().events.push("terminate".to_owned());
            (self.hook)("terminate");
            self.peer.borrow_mut().out = None;
            if self.wiring.unconfirmed {
                return Reap::default();
            }
            Reap {
                process_gone: Some(true),
                resources_released: Some(true),
                ..Reap::default()
            }
        }
        fn write(&mut self, _: &mut (), frame: &[u8]) -> bool {
            let start = matches!(
                decode(frame, Side::Host).unwrap().message,
                Message::Start { .. }
            );
            if start {
                (self.hook)("start");
            }
            let mut peer = self.peer.borrow_mut();
            match peer.auto {
                true => peer.hear(frame),
                false => peer.frames.push_back(frame.to_vec()),
            }
            true
        }
        fn serve(&mut self, _: &mut (), _: Duration) -> bool {
            true
        }
        fn inspect(&mut self, _: &()) -> Inspection {
            Inspection {
                drives_changed: false,
                intact: Some(true),
                user_time: Some(self.peer.borrow().user_time),
            }
        }
    }

    /// The judgement over a test store when the processes in alive run and no run directory exists.
    fn judged(log: &mut Log, alive: &[(u32, u64)]) -> Option<Refusal> {
        latch::admit_after_cleanup(
            log,
            || Ok(Vec::new()),
            |pid| Ok(alive.iter().find(|p| p.0 == pid).map(|p| p.1)),
            |_| Ok(false),
            |_| {},
            Duration::ZERO,
            || false,
        )
    }

    /// A relay over a test store, without its threads.
    fn relay_on(store: io::Result<Log>) -> Relay<Log> {
        Relay {
            link: Arc::new(Link::new(inbox().0, ids(), nothing)),
            worker_id: worker_id(),
            store,
            identity: Ok((10, 20)),
            judge: |_| None,
            console: quiet,
            locked: false,
        }
    }

    // ---- The relay v3 vectors against the core ----

    fn vector_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codemode-protocol/tests/vectors/relay-v3")
    }

    fn expand(value: &Json) -> Json {
        match value {
            Json::Object(p) if p.len() == 1 && p[0].0 == "$repeat" => match &p[0].1 {
                Json::Array(a) => match &a[..] {
                    [Json::String(s), Json::Number(n)] => {
                        Json::String(s.repeat(n.parse().unwrap()))
                    }
                    _ => panic!("$repeat"),
                },
                _ => panic!("$repeat"),
            },
            Json::Object(p) => {
                Json::Object(p.iter().map(|(k, v)| (k.clone(), expand(v))).collect())
            }
            Json::Array(a) => Json::Array(a.iter().map(expand).collect()),
            v => v.clone(),
        }
    }

    /// The script the Gateway knows nothing of: its `Closed` closes the Worker for the engine while others run on.
    struct Hiding<'a> {
        relay: &'a mut Relay<Log>,
        hidden: RunId,
    }

    impl Core for Hiding<'_> {
        fn authorize(&self, server_id: &str, tool_id: &str) -> bool {
            self.relay.authorize(server_id, tool_id)
        }
        fn starting(&mut self, run_id: &RunId) -> Result<(), ErrorBody> {
            match *run_id == self.hidden {
                true => Ok(()),
                false => self.relay.starting(run_id),
            }
        }
        fn tool_call(
            &mut self,
            run_id: &RunId,
            call_id: u32,
            server: &str,
            tool: &str,
            args: &Json,
        ) {
            self.relay.tool_call(run_id, call_id, server, tool, args);
        }
        fn result(&mut self, result: ExecutionResult) {
            if result.run_id != self.hidden {
                self.relay.result(result);
            }
        }
        fn closing(&mut self, reason: ClosingReason) {
            self.relay.closing(reason);
        }
    }

    /// One core driven frame by frame: Gateway frames go in as the reader takes them, and the commands they give stay
    /// pending until a frame of the core needs them, so that a vector's crossings happen.
    struct Driven {
        relay: Relay<Log>,
        peer: Rc<RefCell<Peer>>,
        clock: Rc<Cell<Duration>>,
        shared: Option<SharedWorker<Scripted>>,
        pending: VecDeque<Command>,
    }

    impl Driven {
        fn new() -> Self {
            let relay = relay_on(Ok(Log::default()));
            relay.link.change(|state| {
                state.send(CoreFrame::Hello {
                    ipc_version: PROTOCOL_VERSION,
                })
            });
            Self {
                relay,
                peer: Rc::default(),
                clock: Rc::default(),
                shared: None,
                pending: VecDeque::new(),
            }
        }

        fn gateway(&mut self, body: &[u8]) -> String {
            let (verdict, command) = self.relay.link.change(|state| state.take(body));
            self.pending.extend(command);
            match verdict {
                Ok(Delivery::Take(_)) => "accept".into(),
                Ok(Delivery::Drop) => "ignored".into(),
                Ok(Delivery::Reject(error)) => format!("rejected:{}", error.code.as_str()),
                Err(_) => "violation".into(),
            }
        }

        fn next(&mut self) -> Option<String> {
            let mut state = self.relay.link.lock();
            let bytes = state.out.pop_front()?;
            state.queued -= bytes.len() as u64;
            Some(String::from_utf8(bytes).unwrap())
        }

        fn queued(&self) -> bool {
            !self.relay.link.lock().out.is_empty()
        }

        fn open(&mut self) {
            self.open_hooked(Box::new(|_| {}));
        }

        fn open_hooked(&mut self, hook: Box<dyn FnMut(&str)>) {
            let wiring = Wiring {
                clock: self.clock.clone(),
                ..Wiring::default()
            };
            let log = self.relay.store.as_ref().unwrap().clone();
            let mut backend = Scripted::new(&log, &self.peer, wiring);
            backend.hook = hook;
            let Ok(shared) = self.relay.start(|_| true, |_| backend) else {
                panic!("the Worker did not open");
            };
            self.shared = Some(shared);
            self.relay.link.change(State::ready);
        }

        fn command(&mut self, command: Command) {
            let shared = self.shared.as_mut().unwrap();
            let hidden = RunId::parse(OTHER).unwrap();
            shared.command(
                command,
                &mut Hiding {
                    relay: &mut self.relay,
                    hidden,
                },
            );
        }

        fn tick_after(&mut self, later: Duration) {
            self.clock.set(self.clock.get() + later);
            let shared = self.shared.as_mut().unwrap();
            let hidden = RunId::parse(OTHER).unwrap();
            shared.tick(&mut Hiding {
                relay: &mut self.relay,
                hidden,
            });
        }

        /// What the Worker writes for a run, after taking what was written to it.
        fn worker(&mut self, run: &RunId, message: Message) {
            let frame = {
                let mut peer = self.peer.borrow_mut();
                while let Some(frame) = peer.frames.pop_front() {
                    peer.runs.receive(&frame).unwrap();
                }
                peer.runs.send(run, message).unwrap()
            };
            let shared = self.shared.as_mut().unwrap();
            let hidden = RunId::parse(OTHER).unwrap();
            let mut core = Hiding {
                relay: &mut self.relay,
                hidden,
            };
            shared.frame(Ok(Some(frame)), &mut core);
        }

        fn run_hidden(&mut self, timeout: u64) {
            self.command(Command::Run {
                run_id: RunId::parse(OTHER).unwrap(),
                code: "1".into(),
                input: Json::Null,
                timeout: Duration::from_secs(timeout),
            });
        }

        fn end_hidden(&mut self, reusable: bool) {
            let hidden = RunId::parse(OTHER).unwrap();
            let output = Output {
                value: Json::Null,
                content: vec![],
            };
            self.worker(&hidden, Message::Result { output });
            self.worker(&hidden, Message::Closed { reusable });
        }

        fn run_id(&self, number: usize) -> RunId {
            self.relay.link.lock().runs[number].id.clone()
        }

        fn collect(&mut self) {
            let report = self.shared.take().expect("a Worker").collect();
            self.relay.settled(report.cleanup);
            self.relay
                .link
                .change(|state| state.ended(report.cleanup, None));
        }

        /// Makes the core go on towards the expected frame.
        fn progress(&mut self, name: &str, expected: &Json) {
            let kind = str_of(expected, "type").unwrap();
            match kind {
                "ready" => self.open(),
                "tool_call" => {
                    let run = self.run_id(number_of(expected, "run"));
                    let call_id = number_of(expected, "call_id") as u32;
                    let tool = str_of(expected, "tool_id").unwrap();
                    let arguments = get(expected, "arguments").unwrap().clone();
                    self.worker(
                        &run,
                        Message::ToolCall {
                            call_id,
                            server_id: "synth".into(),
                            tool_id: tool.into(),
                            arguments,
                        },
                    );
                }
                "closing" => match str_of(expected, "reason").unwrap() {
                    "age" => self.tick_after(Duration::from_secs(1)),
                    "idle" => self.tick_after(WORKER_IDLE),
                    "cpu" => {
                        self.peer.borrow_mut().user_time = Duration::from_secs(120);
                        self.tick_after(Duration::from_secs(1));
                    }
                    "engine" => {
                        self.run_hidden(120);
                        self.end_hidden(false);
                    }
                    _ => {
                        let command = self.pending.pop_front().expect("a pending command");
                        self.command(command);
                    }
                },
                _ => {
                    if let Some(command) = self.pending.pop_front() {
                        if self.shared.is_some() {
                            self.command(command);
                        }
                    } else if kind == "result" {
                        let run = self.run_id(number_of(expected, "run"));
                        let execution = get(expected, "execution").unwrap();
                        if str_of(execution, "status") == Some("completed") {
                            let value = get(get(execution, "output").unwrap(), "value").unwrap();
                            let output = Output {
                                value: value.clone(),
                                content: vec![],
                            };
                            self.worker(&run, Message::Result { output });
                        }
                        self.worker(&run, Message::Closed { reusable: true });
                    } else if self.shared.is_some() {
                        assert_eq!(kind, "ended", "{name}");
                        self.collect();
                    } else {
                        // No Worker: a refused `open`, or a start that failed, which no fake can word as the vector
                        // does.
                        let refused = self.relay.link.lock().open.clone();
                        let (cleanup, error) = match refused {
                            Some(Err(error)) => (Cleanup::Unknown, error),
                            _ => {
                                let failed = ErrorCode::VerificationFailed;
                                let error = body(failed, Stage::Bootstrapping, "not ready");
                                (Cleanup::Verified, error)
                            }
                        };
                        self.relay
                            .link
                            .change(|state| state.ended(cleanup, Some(error)));
                    }
                }
            }
        }
    }

    /// long-parallel-runs S7: every vector the core takes part in, byte for byte.
    #[test]
    fn relay_vectors_match_the_core() {
        const CORE: [&str; 13] = [
            "active-cancel-one-run",
            "active-closing-unstarted-run",
            "active-ninth-run",
            "active-run-after-closing",
            "active-started-before-closing",
            "active-stop-open-runs",
            "active-timeout-bounds",
            "active-two-runs-crossed",
            "active-unknown-call-gateway",
            "active-unknown-run-gateway",
            "pre-run-hello-good",
            "pre-run-open-refused",
            "pre-run-start-failed",
        ];
        // The other side of these is the Gateway: they forge a core frame.
        const GATEWAY: [&str; 8] = [
            "active-ninth-call",
            "active-oversize",
            "active-second-result",
            "active-started-after-closing",
            "active-unknown-call-core",
            "active-unknown-field",
            "active-unknown-run-core",
            "pre-run-hello-other-version",
        ];
        let mut all: Vec<String> = std::fs::read_dir(vector_dir())
            .unwrap()
            .filter_map(|entry| {
                let file = entry.unwrap().file_name().into_string().unwrap();
                file.strip_suffix(".json").map(str::to_owned)
            })
            .filter(|name| name != "limits")
            .collect();
        all.sort();
        let mut listed = [&CORE[..], &GATEWAY[..]].concat();
        listed.sort_unstable();
        assert_eq!(all, listed, "a vector nobody runs");
        for name in CORE {
            let bytes = std::fs::read(vector_dir().join(format!("{name}.json"))).unwrap();
            let vector = parse(&bytes).unwrap();
            let Some(Json::Array(frames)) = get(&vector, "frames") else {
                panic!("{name}: frames")
            };
            let mut core = Driven::new();
            let ages = frames
                .iter()
                .any(|f| get(f, "json").is_some_and(|j| str_of(j, "reason") == Some("age")));
            for (i, frame) in frames.iter().enumerate() {
                let case = format!("{name} frame {i}");
                if str_of(frame, "from") == Some("gateway") {
                    let body = match (get(frame, "json"), str_of(frame, "raw")) {
                        (Some(json), None) => expand(json).to_bytes().unwrap(),
                        (None, Some(raw)) => raw.as_bytes().to_vec(),
                        _ => panic!("{case}: body"),
                    };
                    let got = core.gateway(&body);
                    assert_eq!(Some(got.as_str()), str_of(frame, "core"), "{case}");
                    continue;
                }
                let expected = expand(get(frame, "json").unwrap());
                if !core.queued() {
                    // Pending commands come one at a time until one makes a frame.
                    for _ in 0..32 {
                        core.progress(name, &expected);
                        if core.queued() {
                            break;
                        }
                    }
                }
                let want = String::from_utf8(expected.to_bytes().unwrap()).unwrap();
                assert_eq!(core.next().as_deref(), Some(want.as_str()), "{case}");
                // The Worker grows old only once it is Ready. The hidden script keeps it from ending as idle until the
                // vector's own run has started.
                let kind = str_of(&expected, "type").unwrap();
                if ages && kind == "ready" {
                    core.run_hidden(3600);
                    core.clock.set(WORKER_AGE - Duration::from_secs(1));
                }
                if ages && kind == "started" {
                    core.end_hidden(true);
                }
            }
            while let Some(command) = core.pending.pop_front() {
                if core.shared.is_some() {
                    core.command(command);
                }
            }
            assert_eq!(core.next(), None, "{name}: a frame too many");
        }
    }

    /// A Worker that opens for a core told to end during its start gets no `ready`, and `ended` says why there was none.
    #[test]
    fn a_worker_opened_after_the_end_gets_no_ready() {
        for trigger in [Trigger::Stop, Trigger::Violation] {
            let mut core = Driven::new();
            core.gateway(OPEN.as_bytes());
            while core.next().is_some() {}
            let link = core.relay.link.clone();
            core.open_hooked(Box::new(move |step| {
                if step == "wake" {
                    apply(&link, trigger);
                }
            }));
            assert_eq!(core.next(), None, "{trigger:?}");
            core.command(Command::Stop {
                reason: CancelReason::Shutdown,
            });
            core.collect();
            let ended = core.next().expect("ended");
            assert!(
                ended.starts_with(r#"{"type":"ended","cleanup":"verified","error":{"#),
                "{ended}"
            );
        }
    }

    /// An `open` the core cannot take ends it with that error before any Worker: the pairs of the announcement, their
    /// number, and the version.
    #[test]
    fn a_refused_announcement_ends_the_core_without_a_worker() {
        let pair = |s: &str, t: &str| format!(r#"{{"server_id":"{s}","tool_id":"{t}"}}"#);
        let open = |version: u32, pairs: &[String]| {
            format!(
                r#"{{"type":"open","relay_version":{version},"announced":[{}]}}"#,
                pairs.join(",")
            )
        };
        let many = |n: usize| -> Vec<String> {
            (0..n)
                .map(|i| pair(&format!("s{}", i / 64), &format!("t{}", i % 64)))
                .collect()
        };
        for (frame, want) in [
            (open(3, &[pair("a", "*"), pair("a", "echo")]), "repeated"),
            (open(3, &[pair("a", "echo"), pair("a", "*")]), "repeated"),
            (open(3, &[pair("a", "*"), pair("a", "*")]), "repeated"),
            (open(3, &[pair("*", "echo")]), "announced ID"),
            (open(3, &[pair("__codemode__", "*")]), "announced ID"),
            (open(3, &[pair("", "echo")]), "announced ID"),
            (open(3, &many(4099)), "4,098"),
            (open(2, &[]), "relay_version"),
        ] {
            let sent = frame.clone();
            let (_, ended, log) = relayed(Setup::default(), move |mut gw| {
                gw.send(&sent);
                gw.until("ended")
            });
            assert!(ended.contains(want), "{ended}");
            let events = log.0.borrow().events.clone();
            assert!(!events.contains(&"spawn".to_owned()), "{want}");
        }
        let held = [pair("a", "*"), pair("b", "echo"), pair("c", "*")];
        for frame in [open(3, &held), open(3, &many(4098))] {
            relayed(Setup::default(), move |mut gw| {
                gw.send(&frame);
                gw.until("ready");
            });
        }
    }

    /// A `run` over a cap is answered alone; the code of the next one reaches the Worker as it was sent.
    #[test]
    fn a_refused_run_is_answered_alone_and_code_is_not_normalized() {
        let mut core = Driven::new();
        core.gateway(OPEN.as_bytes());
        core.open();
        while core.next().is_some() {}
        let cap = "a".repeat(limits::MAX_CODE);
        let input = format!(
            r#"{{"type":"run","run":1,"code":"{cap}","input":"{}","timeout_seconds":100}}"#,
            "b".repeat((1 << 20) - limits::MAX_CODE - 1)
        );
        let over = run_frame(0, &format!("{cap}a"), 100);
        for (frame, limit) in [(over, "code_bytes"), (input, "request_bytes")] {
            let verdict = core.gateway(frame.as_bytes());
            assert_eq!(verdict, "rejected:InvalidRequest");
            let result = core.next().expect("a result");
            assert!(result.starts_with(r#"{"type":"result""#), "{result}");
            assert!(result.contains(limit), "{result}");
        }
        assert!(core.pending.is_empty());
        let code = format!("1\r\n{}", &cap[3..]);
        let escaped = code.replace("\r\n", r"\r\n");
        core.gateway(run_frame(2, &escaped, 100).as_bytes());
        let command = core.pending.pop_front().unwrap();
        core.command(command);
        let peer = core.peer.borrow();
        let start = decode(peer.frames.back().expect("a Start"), Side::Host).unwrap();
        let Message::Start {
            payload: Payload::Javascript { code: started, .. },
            ..
        } = start.message
        else {
            panic!("{:?}", start.message);
        };
        assert_eq!(started, code);
    }

    /// S7: a result over the frame cap keeps its output and drops its calls' messages; the plain frame would be refused
    /// by the order and the run would never be answered.
    #[test]
    fn a_result_over_the_frame_cap_is_still_written() {
        let mut core = Driven::new();
        assert_eq!(core.gateway(OPEN.as_bytes()), "accept");
        core.open();
        core.gateway(run_frame(0, "1", 100).as_bytes());
        let command = core.pending.pop_front().unwrap();
        core.command(command);
        let run = core.run_id(0);
        let message = "m".repeat(limits::MAX_ERROR_MESSAGE);
        let outcome = format!(
            r#"{{"status":"not_dispatched","error":{{"code":"ServerUnavailable","stage":"Running","message":"{message}"}}}}"#
        );
        for call_id in 0..limits::MAX_TOOL_CALLS {
            core.worker(
                &run,
                Message::ToolCall {
                    call_id,
                    server_id: "synth".into(),
                    tool_id: "echo".into(),
                    arguments: parsed("{}"),
                },
            );
            core.gateway(reply(0, call_id, &outcome).as_bytes());
            let command = core.pending.pop_front().unwrap();
            core.command(command);
        }
        while core.next().is_some() {}
        // Under the Worker's output cap of a run, over the frame cap together with the call messages.
        let value = Json::String("v".repeat(980 * 1024));
        let output = Output {
            value,
            content: vec![],
        };
        core.worker(&run, Message::Result { output });
        core.worker(&run, Message::Closed { reusable: true });
        let result = core.next().expect("no result frame");
        assert!(result.len() <= MAX_FRAME as usize);
        assert!(result.contains(r#""status":"completed""#));
        assert!(result.contains(r#""message":"""#));
    }

    // ---- The threads: end to end with a Gateway thread ----

    /// The Gateway's side of one core.
    struct Gw {
        to_core: PipeOut,
        from_core: FrameReader<PipeIn>,
        seen: Vec<String>,
    }

    impl Gw {
        fn send(&mut self, frame: &str) {
            self.to_core.write_all(&framed(frame.as_bytes())).unwrap();
        }

        /// Reads up to the next frame of this type.
        fn until(&mut self, kind: &str) -> String {
            let prefix = format!(r#"{{"type":"{kind}""#);
            loop {
                let frame = self
                    .from_core
                    .read_frame()
                    .unwrap()
                    .expect("the output ended");
                let frame = String::from_utf8(frame).unwrap();
                self.seen.push(frame.clone());
                if frame.starts_with(&prefix) {
                    return frame;
                }
            }
        }

        fn opened(&mut self) {
            self.send(OPEN);
            self.until("ready");
        }
    }

    struct Setup {
        log: Log,
        wiring: Wiring,
        hook: Box<dyn FnMut(&str)>,
        judge: Judge<Log>,
        wake: fn(),
    }

    impl Default for Setup {
        fn default() -> Self {
            Self {
                log: Log::default(),
                wiring: Wiring::default(),
                hook: Box::new(|_| {}),
                // The core's own process runs.
                judge: |log| {
                    latch::judge_before_start(
                        log,
                        |pid| Ok((pid == 10).then_some(20)),
                        |_| Ok(false),
                        |log| judged(log, &[(10, 20)]),
                    )
                },
                wake: nothing,
            }
        }
    }

    /// One core over the scripted backend, with `gateway` on its pipes in its own thread. Returns what the core knows of
    /// the cleanup, what the Gateway returned and the store.
    fn relayed<T: Send + 'static>(
        setup: Setup,
        gateway: impl FnOnce(Gw) -> T + Send + 'static,
    ) -> (Cleanup, T, Log) {
        let (to_core, core_in) = pipe();
        let (core_out, from_core) = pipe();
        let (heard, _) = mpsc::channel();
        let gateway = thread::spawn(move || {
            gateway(Gw {
                to_core,
                from_core: FrameReader::new(from_core, MAX_FRAME, u64::MAX),
                seen: Vec::new(),
            })
        });
        let (cleanup, log) = served(setup, core_in, core_out, heard);
        (cleanup, gateway.join().unwrap(), log)
    }

    fn served(
        setup: Setup,
        input: impl Read + Send + 'static,
        out: impl Write + Send + 'static,
        heard: mpsc::Sender<String>,
    ) -> (Cleanup, Log) {
        let Setup {
            log,
            wiring,
            hook,
            judge,
            wake,
        } = setup;
        let peer = Rc::new(RefCell::new(Peer {
            auto: true,
            heard: Some(heard),
            ..Peer::default()
        }));
        let mut backend = Scripted::new(&log, &peer, wiring);
        backend.hook = hook;
        let seams = Seams {
            admit: |_: &mut HostSession| true,
            backend: move |_| backend,
            store: Ok(log.clone()),
            identity: Ok((10, 20)),
            judge,
            ids: ids(),
            console: quiet,
            wake,
        };
        (serve(input, out, worker_id(), seams), log)
    }

    fn lock_files(log: &Log) -> Vec<String> {
        log.0.borrow().files.keys().cloned().collect()
    }

    /// AC-4: a Gateway not_dispatched answer for an announced pair is a ToolCallError for the Worker, and the run still
    /// completes; a call the core refused has no frame and takes no relay ID. The run lock was written before spawn and
    /// removed after the verified cleanup.
    #[test]
    fn authorized_call_not_dispatched_by_gateway() {
        let (cleanup, seen, log) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "calls annotated echo", 100));
            let call = gw.until("tool_call");
            assert!(
                call.contains(r#""call_id":0,"server_id":"synth","tool_id":"echo""#),
                "{call}"
            );
            let outcome = r#"{"status":"not_dispatched","error":{"code":"ServerUnavailable","stage":"Running","message":"server unavailable"}}"#;
            gw.send(&reply(0, 0, outcome));
            let result = gw.until("result");
            gw.send(STOP);
            gw.until("ended");
            (gw.seen, result)
        });
        let (frames, result) = seen;
        assert_eq!(cleanup, Cleanup::Verified);
        assert!(result.contains(r#""status":"completed""#), "{result}");
        // The forwarded call under its relay ID, then the denied one.
        let states = [
            r#"{"call_id":0,"state":"not_dispatched""#,
            r#"{"call_id":1,"state":"not_dispatched""#,
        ];
        let at = states.map(|s| result.find(s).expect("a call"));
        assert!(at[0] < at[1], "{result}");
        assert!(result.contains("ServerUnavailable"), "{result}");
        assert!(result.find("ServerUnavailable") < result.find("AuthorizationDenied"));
        assert_eq!(frames.len(), 6, "{frames:?}");
        let name = latch::run_lock_name(RUN);
        let processes = latch::processes_name(RUN);
        let mem = log.0.borrow();
        assert_eq!(
            mem.events,
            [
                format!("append {processes}"),
                format!("append {name}"),
                "spawn".to_owned(),
                format!("append {processes}"),
                format!("append {processes}"),
                "terminate".to_owned(),
                format!("remove {name}"),
                format!("remove {processes}")
            ]
        );
        assert!(mem.files.is_empty());
    }

    /// AC-7: core bridge exhaustion fails the run with ResourceLimitExceeded and the bridge_bytes detail in the
    /// result frame.
    #[test]
    fn bridge_bytes_limit_reaches_result() {
        let (_, result, _) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "calls echo echo", 100));
            let text = "a".repeat(600 * 1024);
            let outcome = format!(
                r#"{{"status":"response_received","result":{{"content":[{{"type":"text","text":"{text}"}}]}}}}"#
            );
            gw.until("tool_call");
            gw.until("tool_call");
            gw.send(&reply(0, 0, &outcome));
            gw.send(&reply(0, 1, &outcome));
            let result = gw.until("result");
            gw.send(STOP);
            gw.until("ended");
            result
        });
        assert!(result.contains(r#""status":"failed""#), "{result}");
        assert!(
            result.contains(r#""limit":{"kind":"bridge_bytes","#),
            "{result}"
        );
    }

    /// AC-9: without the required capabilities there is no Worker: `ended` says MissingCapability at Probed.
    #[test]
    fn code_without_capabilities_is_missing_capability() {
        let (to_core, core_in) = pipe();
        let (core_out, from_core) = pipe();
        let mut to_core = to_core;
        to_core.write_all(&framed(OPEN.as_bytes())).unwrap();
        let counts = Rc::new(RefCell::new(Counts::default()));
        let backend = counts.clone();
        let log = Log::default();
        let seams = Seams {
            admit: |_: &mut HostSession| true,
            backend: move |_| Counting(backend),
            store: Ok(log.clone()),
            identity: Ok((10, 20)),
            judge: |_| None,
            ids: ids(),
            console: quiet,
            wake: nothing,
        };
        serve(core_in, core_out, worker_id(), seams);
        let mut from_core = FrameReader::new(from_core, MAX_FRAME, u64::MAX);
        assert_eq!(from_core.read_frame().unwrap().unwrap(), HELLO.as_bytes());
        let ended = String::from_utf8(from_core.read_frame().unwrap().unwrap()).unwrap();
        assert!(
            ended.contains(r#""code":"MissingCapability","stage":"Probed""#),
            "{ended}"
        );
        assert_eq!((counts.borrow().prepares, counts.borrow().spawned), (0, 0));
        assert!(log.0.borrow().events.is_empty());
    }

    /// AC-3: hello is the first frame, and a Gateway that closes before `open` starts nothing.
    #[test]
    fn hello_goes_first_and_no_open_starts_nothing() {
        for input in [Vec::new(), vec![0, 0]] {
            let (core_out, from_core) = pipe();
            let (heard, _) = mpsc::channel();
            let (cleanup, log) = served(Setup::default(), Cursor::new(input), core_out, heard);
            assert_eq!(cleanup, Cleanup::Unknown);
            let mut from_core = FrameReader::new(from_core, MAX_FRAME, u64::MAX);
            assert_eq!(from_core.read_frame().unwrap().unwrap(), HELLO.as_bytes());
            let ended = String::from_utf8(from_core.read_frame().unwrap().unwrap()).unwrap();
            assert!(ended.starts_with(r#"{"type":"ended","cleanup":"unknown","error":{"#));
            assert!(log.0.borrow().events.is_empty());
        }
    }

    /// The Worker's output while it starts: only the wake of a stop ends the wait, as `control::request_cancel` does.
    struct Asleep(&'static AtomicBool);

    impl Read for Asleep {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            let until = Instant::now() + PATIENCE;
            while !self.0.load(Ordering::SeqCst) {
                if Instant::now() > until {
                    return Ok(0);
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(io::ErrorKind::TimedOut.into())
        }
    }

    /// S6: a `stop` or the end of input ends a Worker that still starts, at once and with its lock removed.
    #[test]
    fn a_stop_or_end_of_input_while_the_worker_starts_ends_it() {
        static WOKEN: AtomicBool = AtomicBool::new(false);
        fn wake() {
            WOKEN.store(true, Ordering::SeqCst);
        }
        for stop in [true, false] {
            WOKEN.store(false, Ordering::SeqCst);
            let (waking, woken) = mpsc::channel();
            let setup = Setup {
                wiring: Wiring {
                    output: Some(Box::new(Asleep(&WOKEN))),
                    ..Wiring::default()
                },
                hook: Box::new(move |step| {
                    if step == "wake" {
                        waking.send(()).unwrap();
                    }
                }),
                wake,
                ..Setup::default()
            };
            let started = Instant::now();
            let (cleanup, frames, log) = relayed(setup, move |mut gw| {
                gw.send(OPEN);
                woken.recv_timeout(PATIENCE).unwrap();
                match stop {
                    true => gw.send(STOP),
                    false => drop(std::mem::replace(&mut gw.to_core, pipe().0)),
                }
                gw.until("ended");
                gw.seen
            });
            assert!(started.elapsed() < PATIENCE, "stop={stop}");
            assert_eq!(cleanup, Cleanup::Verified, "stop={stop}");
            assert_eq!(frames.len(), 2, "no ready: {frames:?}");
            assert!(
                frames[1].starts_with(r#"{"type":"ended","cleanup":"verified","error":{"#),
                "{frames:?}"
            );
            assert!(log.0.borrow().events.contains(&"terminate".to_owned()));
            assert!(lock_files(&log).is_empty(), "stop={stop}");
        }
    }

    /// A stdout that fails ends the Worker even while the input stays open.
    #[test]
    fn a_broken_output_stops_the_worker() {
        let (mut to_core, core_in) = pipe();
        let (core_out, from_core) = pipe();
        let (heard, _) = mpsc::channel();
        let gateway = thread::spawn(move || {
            to_core.write_all(&framed(OPEN.as_bytes())).unwrap();
            let mut from_core = FrameReader::new(from_core, MAX_FRAME, u64::MAX);
            for want in [HELLO, READY] {
                assert_eq!(from_core.read_frame().unwrap().unwrap(), want.as_bytes());
            }
            drop(from_core);
            to_core
                .write_all(&framed(run_frame(0, "stuck echo", 100).as_bytes()))
                .unwrap();
            to_core
        });
        let (cleanup, log) = served(Setup::default(), core_in, core_out, heard);
        drop(gateway.join().unwrap());
        assert_eq!(cleanup, Cleanup::Verified);
        assert!(lock_files(&log).is_empty());
    }

    /// What the Gateway sent before it ended the core is not started after it, and nothing but `ended` follows its `stop`.
    #[test]
    fn nothing_starts_or_is_written_after_the_gateway_ended_the_core() {
        let violation = reply(7, 0, OK);
        let stop_violation = r#"{"type":"stop","reason":"violation"}"#;
        for end in [STOP, stop_violation, violation.as_str()] {
            let mut core = Driven::new();
            core.gateway(OPEN.as_bytes());
            core.open();
            core.gateway(run_frame(0, "1", 100).as_bytes());
            let command = core.pending.pop_front().unwrap();
            core.command(command);
            core.gateway(run_frame(1, "1", 100).as_bytes());
            let queued = core.pending.pop_front().unwrap();
            while core.next().is_some() {}
            core.gateway(end.as_bytes());
            // A call of the running script that crossed the end, then the run still queued.
            let run = core.run_id(0);
            if end != violation {
                core.worker(
                    &run,
                    Message::ToolCall {
                        call_id: 0,
                        server_id: "synth".into(),
                        tool_id: "echo".into(),
                        arguments: parsed("{}"),
                    },
                );
            }
            core.command(queued);
            assert_eq!(core.next(), None, "{end}");
            let next = core.run_id(1);
            let peer = core.peer.borrow();
            let started = peer
                .frames
                .iter()
                .any(|f| decode(f, Side::Host).unwrap().run_id == next);
            assert!(!started, "a Start after {end}");
            drop(peer);
            // The Gateway's stop reaches the Worker: its runs are answered to nobody.
            if end != violation {
                let stop = core.pending.pop_front().unwrap();
                core.command(stop);
                assert_eq!(core.next(), None, "{end}");
            }
        }
    }

    /// S7: after `stop` only `ended` follows, whatever was open.
    #[test]
    fn a_stop_ends_the_worker_with_open_runs_and_writes_only_ended() {
        let (cleanup, frames, log) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            for run in 0..2 {
                gw.send(&run_frame(run, "stuck echo", 100));
                gw.until("tool_call");
            }
            gw.send(STOP);
            let before = gw.seen.len();
            gw.until("ended");
            gw.seen.split_off(before)
        });
        assert_eq!(cleanup, Cleanup::Verified);
        assert_eq!(frames, [ENDED]);
        assert!(lock_files(&log).is_empty());
    }

    /// The input closed: every open run is cancelled, never completed, behind `closing`.
    #[test]
    fn the_end_of_input_cancels_the_open_runs_behind_closing() {
        let (cleanup, frames, log) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "stuck echo", 100));
            gw.until("tool_call");
            drop(std::mem::replace(&mut gw.to_core, pipe().0));
            let before = gw.seen.len();
            gw.until("ended");
            gw.seen.split_off(before)
        });
        assert_eq!(cleanup, Cleanup::Verified);
        assert_eq!(frames.len(), 3, "{frames:?}");
        assert_eq!(frames[0], r#"{"type":"closing","reason":"failed"}"#);
        assert!(frames[1].contains(r#""status":"cancelled""#), "{frames:?}");
        assert!(
            frames[1].contains(r#""state":"outcome_unknown""#),
            "{frames:?}"
        );
        assert_eq!(frames[2], ENDED);
        assert!(lock_files(&log).is_empty());
    }

    /// An idle core whose input ends still says `closing` before `ended`, as the order asks of a Ready core.
    #[test]
    fn an_idle_core_whose_input_ends_says_closing_then_ended() {
        let (cleanup, frames, _) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            drop(std::mem::replace(&mut gw.to_core, pipe().0));
            gw.until("ended");
            gw.seen
        });
        assert_eq!(cleanup, Cleanup::Verified);
        let closing = r#"{"type":"closing","reason":"failed"}"#;
        assert_eq!(frames, [HELLO, READY, closing, ENDED]);
    }

    /// A header over the frame cap is a violation, not the end of the input: the started run fails.
    #[test]
    fn a_gateway_frame_over_the_cap_is_a_violation() {
        let (cleanup, frames, log) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "stuck echo", 100));
            gw.until("tool_call");
            let header = (MAX_RUN_FRAME + 1).to_be_bytes();
            gw.to_core.write_all(&header).unwrap();
            let before = gw.seen.len();
            gw.until("ended");
            gw.seen.split_off(before)
        });
        assert_eq!(cleanup, Cleanup::Verified);
        assert_eq!(frames.len(), 3, "{frames:?}");
        assert_eq!(frames[0], r#"{"type":"closing","reason":"failed"}"#);
        assert!(
            frames[1].contains(r#""status":"failed""#)
                && frames[1].contains(r#""code":"VerificationFailed""#),
            "{frames:?}"
        );
        assert_eq!(frames[2], ENDED);
        assert!(lock_files(&log).is_empty());
    }

    /// Panics where the input it wraps would end.
    struct Panics(PipeIn);

    impl Read for Panics {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            match self.0.read(out)? {
                0 => panic!("the reader of the Gateway panics"),
                n => Ok(n),
            }
        }
    }

    #[test]
    fn a_panic_while_reading_the_gateway_stops_the_worker() {
        let (to_core, core_in) = pipe();
        let (core_out, from_core) = pipe();
        let (done, ended) = mpsc::channel();
        thread::spawn(move || {
            let (heard, _) = mpsc::channel();
            let (cleanup, log) = served(Setup::default(), Panics(core_in), core_out, heard);
            done.send((cleanup, lock_files(&log)))
        });
        let mut gw = Gw {
            to_core,
            from_core: FrameReader::new(from_core, MAX_FRAME, u64::MAX),
            seen: Vec::new(),
        };
        gw.opened();
        gw.send(&run_frame(0, "stuck echo", 100));
        gw.until("tool_call");
        drop(std::mem::replace(&mut gw.to_core, pipe().0));
        let (cleanup, locks) = ended
            .recv_timeout(PATIENCE)
            .expect("the Worker was not stopped");
        assert_eq!(cleanup, Cleanup::Verified);
        assert!(locks.is_empty());
        assert!(gw.until("result").contains(r#""status":"cancelled""#));
    }

    /// A Worker whose Hello cannot be read gives the core no Worker.
    #[test]
    fn a_malformed_worker_hello_ends_the_core_before_ready() {
        let setup = Setup {
            wiring: Wiring {
                output: Some(Box::new(Cursor::new(framed(b"{}")))),
                ..Wiring::default()
            },
            ..Setup::default()
        };
        let (cleanup, frames, log) = relayed(setup, |mut gw| {
            gw.send(OPEN);
            gw.until("ended");
            gw.seen
        });
        assert_eq!(cleanup, Cleanup::Verified);
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert!(
            frames[1].contains(r#""code":"VerificationFailed","stage":"Bootstrapping""#),
            "{frames:?}"
        );
        assert!(log.0.borrow().events.contains(&"terminate".to_owned()));
        assert!(lock_files(&log).is_empty());
    }

    /// A killed Gateway closes both pipes: the Worker ends and the lock goes.
    #[test]
    fn a_killed_gateway_leaves_no_worker() {
        let started = Instant::now();
        let (cleanup, (), log) = relayed(Setup::default(), |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "stuck echo", 100));
            gw.until("tool_call");
            drop(gw);
        });
        // Frames nobody can read do not delay the end.
        assert!(started.elapsed() < DRAIN);
        assert_eq!(cleanup, Cleanup::Verified);
        assert!(log.0.borrow().events.contains(&"terminate".to_owned()));
        assert!(lock_files(&log).is_empty());
    }

    /// Takes hello and ready, then blocks until the test lets go, as the pipe of a Gateway that stopped reading does.
    struct Stuck {
        out: PipeOut,
        written: usize,
        held: mpsc::Receiver<()>,
    }

    impl Write for Stuck {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.written == 2 {
                let _ = self.held.recv();
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            self.out.write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.written += 1;
            Ok(())
        }
    }

    /// No callback of the shared Worker waits for a relay write: a run's deadline is kept while stdout is blocked.
    #[test]
    fn a_gateway_that_stops_reading_holds_back_no_deadline() {
        let (mut to_core, core_in) = pipe();
        let (core_out, from_core) = pipe();
        let (release, held) = mpsc::channel();
        let (heard, told) = mpsc::channel();
        let gateway = thread::spawn(move || {
            to_core.write_all(&framed(OPEN.as_bytes())).unwrap();
            let mut from_core = FrameReader::new(from_core, MAX_FRAME, u64::MAX);
            for want in [HELLO, READY] {
                assert_eq!(from_core.read_frame().unwrap().unwrap(), want.as_bytes());
            }
            to_core
                .write_all(&framed(run_frame(0, "hang", 1).as_bytes()))
                .unwrap();
            for want in ["start", "cancel"] {
                assert_eq!(told.recv_timeout(PATIENCE).expect("held back"), want);
            }
            // The input ends while the write is still blocked.
            drop(to_core);
            release
        });
        let setup = Setup {
            wiring: Wiring {
                real_clock: true,
                ..Wiring::default()
            },
            ..Setup::default()
        };
        let out = Stuck {
            out: core_out,
            written: 0,
            held,
        };
        let started = Instant::now();
        let (cleanup, log) = served(setup, core_in, out, heard);
        // The last frames are never read: the core waits for them a bounded time only.
        assert!(started.elapsed() < DRAIN + PATIENCE);
        drop(gateway.join().unwrap());
        assert_eq!(cleanup, Cleanup::Verified);
        assert!(lock_files(&log).is_empty());
    }

    /// The output is bounded: past the cap the Gateway no longer reads, and the Worker is stopped.
    #[test]
    fn unread_output_past_the_cap_stops_the_worker() {
        static WOKEN: AtomicBool = AtomicBool::new(false);
        fn wake() {
            WOKEN.store(true, Ordering::SeqCst);
        }
        let link = Link::new(inbox().0, ids(), wake);
        link.change(|state| state.queued = MAX_QUEUED);
        assert!(!link.lock().eof && !WOKEN.load(Ordering::SeqCst));
        link.change(|state| state.queued += 1);
        assert!(link.lock().eof && WOKEN.load(Ordering::SeqCst));
    }

    /// A call whose frame the order refuses cannot be asked of the Gateway: that run alone is cancelled.
    #[test]
    fn a_call_over_a_frame_cap_cancels_only_its_run() {
        let mut core = Driven::new();
        core.gateway(OPEN.as_bytes());
        core.open();
        core.gateway(run_frame(0, "1", 100).as_bytes());
        let command = core.pending.pop_front().unwrap();
        core.command(command);
        let run = core.run_id(0);
        let large = Json::String("a".repeat(MAX_FRAME as usize));
        let cancel = core
            .relay
            .link
            .change(|state| state.tool_call(&run, 0, "synth", "echo", &large));
        assert!(
            matches!(&cancel, Some(Command::Cancel { run_id, reason: CancelReason::Violation }) if *run_id == run),
            "{cancel:?}"
        );
        assert!(core.relay.link.lock().runs[0].calls.is_empty());
    }

    /// S5, S8: the run at the ceiling gets js_heap alone; its Worker takes nothing new and the other run goes on.
    #[test]
    fn the_ceiling_gives_its_run_js_heap_and_the_others_go_on() {
        // The core answers the run 1 s after its Error, on the clock.
        let setup = Setup {
            wiring: Wiring {
                real_clock: true,
                ..Wiring::default()
            },
            ..Setup::default()
        };
        let (cleanup, frames, _) = relayed(setup, |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "calls echo", 100));
            gw.until("tool_call");
            gw.send(&run_frame(1, "heap", 100));
            let before = gw.seen.len();
            gw.until("result");
            gw.send(&reply(0, 0, OK));
            gw.until("ended");
            gw.seen.split_off(before)
        });
        assert_eq!(cleanup, Cleanup::Verified);
        let of = |run: u32| {
            let prefix = format!(r#"{{"type":"result","run":{run},"#);
            frames
                .iter()
                .find(|f| f.starts_with(&prefix))
                .expect("result")
        };
        assert!(of(1).contains(r#""kind":"js_heap""#), "{frames:?}");
        assert!(of(0).contains(r#""status":"completed""#), "{frames:?}");
        let closing = r#"{"type":"closing","reason":"unresponsive"}"#;
        assert!(frames.iter().any(|f| f == closing), "{frames:?}");
        assert_eq!(frames.last().unwrap(), ENDED);
    }

    /// S5, S9: the locks are judged before each Start; a changed judgement refuses that run, not the running ones.
    #[test]
    fn a_changed_judgement_refuses_only_the_next_run() {
        static JUDGED: AtomicUsize = AtomicUsize::new(0);
        let setup = Setup {
            judge: |_| {
                (JUDGED.fetch_add(1, Ordering::SeqCst) == 1).then(|| Refusal::Latched(Vec::new()))
            },
            ..Setup::default()
        };
        let (_, results, _) = relayed(setup, |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "calls echo", 100));
            gw.until("tool_call");
            gw.send(&run_frame(1, "1", 100));
            let refused = gw.until("result");
            gw.send(&reply(0, 0, OK));
            let running = gw.until("result");
            gw.send(&run_frame(2, "1", 100));
            let next = gw.until("result");
            gw.send(STOP);
            gw.until("ended");
            [refused, running, next]
        });
        let [refused, running, next] = results;
        assert!(refused.contains(r#""run":1,"#), "{refused}");
        assert!(
            refused.contains(r#""code":"CleanupFailed","stage":"Ready""#),
            "{refused}"
        );
        assert!(running.contains(r#""status":"completed""#), "{running}");
        assert!(next.contains(r#""status":"completed""#), "{next}");
        assert_eq!(JUDGED.load(Ordering::SeqCst), 3);
    }

    /// A judgement before Start over the run directories of the test store. Its cleaning removes the one of OTHER and no
    /// other.
    fn judged_with_dirs(log: &mut Log) -> Option<Refusal> {
        let seen = log.clone();
        let exists = |id: &str| Ok(seen.0.borrow().dirs.iter().any(|d| d == id));
        let alive = |pid| Ok((pid == 10).then_some(20));
        latch::judge_before_start(log, alive, exists, |log| {
            log.0.borrow_mut().events.push("clean".to_owned());
            log.0.borrow_mut().dirs.retain(|d| d != OTHER);
            latch::admit_after_cleanup(
                log,
                || Ok(Vec::new()),
                alive,
                exists,
                |_| {},
                Duration::ZERO,
                || false,
            )
        })
    }

    /// S9: a lock that a cleaning removes lets the Start go; one that stays refuses that run only, and an accepted Start
    /// cleans nothing.
    #[test]
    fn a_start_cleans_only_when_a_lock_would_refuse_it() {
        const STUCK: &str = "00112233445566778899aabbccddeeff";
        let mut core = Driven::new();
        core.gateway(OPEN.as_bytes());
        core.open();
        core.relay.judge = judged_with_dirs;
        while core.next().is_some() {}
        let log = core.relay.store.as_ref().unwrap().clone();
        let cleanings = || {
            let events = &log.0.borrow().events;
            events.iter().filter(|e| *e == "clean").count()
        };
        // The lock of an older version whose core has ended: its run directory is what keeps it.
        let plant = |id: &str| {
            let mut mem = log.0.borrow_mut();
            latch::write_run_lock(&mut *mem, id, 10, 99).unwrap();
            mem.dirs.push(id.to_owned());
        };
        let run = |core: &mut Driven, number: u32| {
            core.gateway(run_frame(number, "1", 100).as_bytes());
            let command = core.pending.pop_front().unwrap();
            core.command(command);
            core.next().expect("started or a result")
        };
        assert_eq!(run(&mut core, 0), r#"{"type":"started","run":0}"#);
        assert_eq!(cleanings(), 0);
        plant(OTHER);
        assert_eq!(run(&mut core, 1), r#"{"type":"started","run":1}"#);
        assert_eq!(cleanings(), 1);
        assert!(!lock_files(&log).contains(&latch::run_lock_name(OTHER)));
        plant(STUCK);
        let refused = run(&mut core, 2);
        assert!(
            refused.contains(r#""run":2,"#)
                && refused.contains(r#""code":"CleanupFailed","stage":"Ready""#),
            "{refused}"
        );
        assert_eq!(cleanings(), 2);
        let first = core.run_id(0);
        let output = Output {
            value: Json::Null,
            content: vec![],
        };
        core.worker(&first, Message::Result { output });
        core.worker(&first, Message::Closed { reusable: true });
        let result = core.next().expect("the running run's result");
        assert!(
            result.contains(r#""run":0,"#) && result.contains(r#""status":"completed""#),
            "{result}"
        );
    }

    /// S9: the locks are judged again before each Start; a lock already there stops the first one.
    #[test]
    fn a_lock_found_before_start_stops_it() {
        let log = Log::default();
        {
            // The lock of an ended core (its ID now has another creation time) whose launcher still runs.
            let mut mem = log.0.borrow_mut();
            latch::record_process(&mut *mem, OTHER, "launcher", 10, 20).unwrap();
            latch::write_run_lock(&mut *mem, OTHER, 10, 99).unwrap();
            mem.events.clear();
        }
        let steps = Rc::new(RefCell::new(Vec::new()));
        let seen = steps.clone();
        let setup = Setup {
            log,
            hook: Box::new(move |step| seen.borrow_mut().push(step.to_owned())),
            ..Setup::default()
        };
        let started = Instant::now();
        let (_, result, _) = relayed(setup, |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "1", 100));
            let result = gw.until("result");
            assert!(
                !gw.seen
                    .iter()
                    .any(|f| f.starts_with(r#"{"type":"started""#))
            );
            gw.send(STOP);
            gw.until("ended");
            result
        });
        // The launcher still runs, and the judgement before Start does not look again.
        assert!(started.elapsed() < latch::RUNNING_WAIT);
        assert!(
            result.contains(r#""code":"CleanupFailed","stage":"Ready""#),
            "{result}"
        );
        assert!(!steps.borrow().contains(&"start".to_owned()));
    }

    /// S9: the Worker's line is on disk before Start, and a verified cleanup removes the lock and the second file. S6:
    /// the core asks for a stop to wake the Hello read. S7: `started` is written before Start.
    #[test]
    fn both_processes_are_on_disk_before_start() {
        let log = Log::default();
        let steps = Rc::new(RefCell::new(Vec::new()));
        let (seen, at) = (log.clone(), steps.clone());
        let setup = Setup {
            log,
            hook: Box::new(move |step| {
                let files = &seen.0.borrow().files;
                let file = files.get(&latch::processes_name(RUN)).cloned();
                at.borrow_mut().push((step.to_owned(), file));
            }),
            ..Setup::default()
        };
        let (cleanup, frames, log) = relayed(setup, |mut gw| {
            gw.opened();
            gw.send(&run_frame(0, "1", 100));
            gw.until("result");
            gw.send(STOP);
            gw.until("ended");
            gw.seen
        });
        assert_eq!(cleanup, Cleanup::Verified);
        assert_eq!(frames[2], r#"{"type":"started","run":0}"#);
        let steps = steps.borrow();
        let at = |name: &str| steps.iter().position(|(step, _)| step == name).unwrap();
        assert!(at("wake") < at("start"));
        assert_eq!(
            steps[at("start")].1.as_deref(),
            Some("launcher\t40\t400\nworker\t41\t410\n")
        );
        assert!(lock_files(&log).is_empty());

        // The order itself, with no writer thread: `started` is already in the output when Start reaches the Worker.
        let mut core = Driven::new();
        core.gateway(OPEN.as_bytes());
        let link = core.relay.link.clone();
        let queued = Rc::new(RefCell::new(None));
        let at_start = queued.clone();
        core.open_hooked(Box::new(move |step| {
            if step == "start" {
                *at_start.borrow_mut() = link.lock().out.back().cloned();
            }
        }));
        while core.next().is_some() {}
        core.gateway(run_frame(0, "1", 100).as_bytes());
        let command = core.pending.pop_front().unwrap();
        core.command(command);
        assert_eq!(
            queued.borrow().as_deref(),
            Some(br#"{"type":"started","run":0}"#.as_slice())
        );
    }

    /// Routes a main-lock write to the test store: the real state root is never touched, and a write would show.
    fn main_latch_to(log: &Log) -> LatchSeam {
        let route = log.clone();
        LatchSeam::route(Rc::new(move |id, rank| {
            latch::record(&mut route.clone(), latch::LATCH, id, rank)
        }))
    }

    // ---- The run lock around the start ----

    type Fields = Option<(ErrorCode, Stage, Option<LimitKind>)>;

    fn fields(error: Option<&ErrorBody>) -> Fields {
        let error = error?;
        Some((error.code, error.stage, error.limit.map(|l| l.kind)))
    }

    /// One start against the scripted backend with the main latch routed to `log`.
    fn started(relay: &mut Relay<Log>, wiring: Wiring) -> Result<(), (ErrorBody, Cleanup)> {
        let log = relay.store.as_ref().unwrap().clone();
        let _seam = main_latch_to(&log);
        let backend = Scripted::new(&log, &Rc::default(), wiring);
        relay.start(|_| true, |_| backend).map(|_| ())
    }

    /// A following start on the same store, judged while the processes in alive run: its refusal and the backend calls
    /// it made.
    fn following_run(log: &Log, alive: &[(u32, u64)]) -> (Option<ErrorBody>, usize) {
        let counts = Rc::new(RefCell::new(Counts::default()));
        let mut session = HostSession::new(worker_id(), Profile::P0);
        let mut seen = log.clone();
        let admit = move |session: &mut HostSession| {
            crate::run_code::admit_on(session, judged(&mut seen, alive))
        };
        let backend = counts.clone();
        spawn(&mut session, admit, move || Counting(backend), &mut ());
        let calls = counts.borrow().calls;
        (session.finish(Cleanup::Unknown).error, calls)
    }

    /// Spec R10: the run lock is written right before spawn and removed only after a verified cleanup; a core already
    /// told to end stops with no lock, and a lock that cannot be written refuses with CleanupFailed at Prepared.
    #[test]
    fn run_lock_is_written_before_spawn_and_kept_unless_verified() {
        let name = latch::run_lock_name(RUN);
        for (cleanup, kept) in [
            (Cleanup::Verified, false),
            (Cleanup::Unknown, true),
            (Cleanup::Failed, true),
        ] {
            let mut steps = relay_on(Ok(Log::default()));
            let mut session = HostSession::new(worker_id(), Profile::P0);
            assert!(steps.before_spawn(&mut session));
            let store = steps.store.as_ref().unwrap().clone();
            assert!(store.0.borrow().files[&name].starts_with(&format!("{RUN}\tUnknown\t")));
            assert!(store.0.borrow().files[&name].ends_with("\t10\t20\n"));
            steps.settled(cleanup);
            assert_eq!(
                store.0.borrow().files.contains_key(&name),
                kept,
                "{cleanup:?}"
            );
        }
        let mut steps = relay_on(Ok(Log::default()));
        steps.link.change(State::lost);
        let mut session = HostSession::new(worker_id(), Profile::P0);
        assert!(!steps.before_spawn(&mut session));
        assert!(lock_files(steps.store.as_ref().unwrap()).is_empty());
        let failing = Log::default();
        failing.0.borrow_mut().fail = true;
        for store in [Ok(failing), Err(io::ErrorKind::PermissionDenied.into())] {
            let mut steps = relay_on(store);
            let mut session = HostSession::new(worker_id(), Profile::P0);
            assert!(!steps.before_spawn(&mut session));
            let result = session.finish(Cleanup::Unknown);
            assert_eq!(result.status, RunStatus::Rejected);
            assert_eq!(
                fields(result.error.as_ref()),
                Some((ErrorCode::CleanupFailed, Stage::Prepared, None))
            );
        }
    }

    /// What stops a start before backend entry: a real preparation expiry on the scripted clock, or a cause.
    #[derive(Clone, Copy, Debug)]
    enum Trigger {
        Expiry,
        Stop,
        Eof,
        Violation,
    }

    const TRIGGERS: [Trigger; 4] = [
        Trigger::Expiry,
        Trigger::Stop,
        Trigger::Eof,
        Trigger::Violation,
    ];
    const POINTS: [&str; 3] = ["before write", "during write", "after write"];

    fn apply(link: &Link, trigger: Trigger) {
        link.change(|state| match trigger {
            Trigger::Stop => state.stopped = true,
            Trigger::Eof => state.eof = true,
            Trigger::Violation => state.violation = true,
            Trigger::Expiry => {}
        });
    }

    /// A relay and the wiring of a start that stops at `point`: before the lock write (after the stop check), during the
    /// synced write, or after the write and before backend entry. The hook plants the lock of another run.
    fn stop_before_entry(trigger: Trigger, point: &str, deny_remove: bool) -> (Relay<Log>, Wiring) {
        let log = Log::default();
        log.2.set(deny_remove);
        let relay = relay_on(Ok(log.clone()));
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let (link, ticks) = (relay.link.clone(), clock.clone());
        let (planted, point_now) = (latch::run_lock_name(OTHER), point.to_owned());
        *log.1.borrow_mut() = Some(Box::new(move |done: bool, mem: &mut Mem| {
            if !done {
                mem.files.insert(planted.clone(), "x\n".to_owned());
            }
            let at = match point_now.as_str() {
                "before write" => !done,
                "during write" => done,
                _ => false,
            };
            match (at, trigger) {
                (true, Trigger::Expiry) => ticks.set(EXPIRED),
                (true, _) => apply(&link, trigger),
                _ => {}
            }
        }));
        let after = point == "after write";
        let link = relay.link.clone();
        let wiring = Wiring {
            gate: Some(relay.link.clone()),
            at: after.then(|| -> Cause { ("enter", Box::new(move || apply(&link, trigger))) }),
            clock,
            after_lock: (after && matches!(trigger, Trigger::Expiry)).then_some(EXPIRED),
            ..Wiring::default()
        };
        (relay, wiring)
    }

    /// m2-followups spec R3, AC-3 positive: a real preparation expiry or a cause (stop, end of input, violation) at each
    /// of three points before backend entry. The Worker is never created, only the core's own lock is removed and the
    /// cleanup stays Unknown.
    #[test]
    fn a_stop_before_backend_entry_removes_the_own_run_lock() {
        let (name, other) = (latch::run_lock_name(RUN), latch::run_lock_name(OTHER));
        let processes = latch::processes_name(RUN);
        for trigger in TRIGGERS {
            for point in POINTS {
                let case = format!("{trigger:?} {point}");
                let (mut relay, wiring) = stop_before_entry(trigger, point, false);
                let log = relay.store.as_ref().unwrap().clone();
                let (error, cleanup) = started(&mut relay, wiring).expect_err(&case);
                assert_eq!(cleanup, Cleanup::Unknown, "{case}");
                if matches!(trigger, Trigger::Expiry) {
                    let prepare = (
                        ErrorCode::ResourceLimitExceeded,
                        Stage::Bootstrapping,
                        Some(LimitKind::PrepareTime),
                    );
                    assert_eq!(fields(Some(&error)), Some(prepare), "{case}");
                    assert_eq!(error.limit.unwrap().observed, 31_000, "{case}");
                }
                // No Worker spawn; the lock was written then removed once; the lock of another run stays.
                let mut mem = log.0.borrow_mut();
                assert_eq!(
                    mem.events,
                    [
                        format!("append {processes}"),
                        format!("append {name}"),
                        format!("remove {name}"),
                        format!("remove {processes}"),
                    ],
                    "{case}"
                );
                assert_eq!(mem.files.keys().collect::<Vec<_>>(), [&other], "{case}");
                mem.files.clear();
                drop(mem);
                // Nothing else blocks a following run, which reaches its backend.
                let (_, calls) = following_run(&log, &[]);
                assert!(calls > 0, "{case}");
            }
        }
    }

    /// AC-3 negative: a backend entry error is a possible entry, so the lock stays whatever cause came before, inside or
    /// after the backend call. The core writes no main lock; once it has ended a following run goes on (S9).
    #[test]
    fn a_backend_entry_error_keeps_the_run_lock() {
        let name = latch::run_lock_name(RUN);
        let processes = latch::processes_name(RUN);
        for trigger in TRIGGERS {
            for point in ["enter", "spawn", "reaped"] {
                let case = format!("{trigger:?} {point}");
                let mut relay = relay_on(Ok(Log::default()));
                let link = relay.link.clone();
                let wiring = Wiring {
                    at: Some((point, Box::new(move || apply(&link, trigger)))),
                    spawn_fault: true,
                    ..Wiring::default()
                };
                let log = relay.store.as_ref().unwrap().clone();
                let (error, cleanup) = started(&mut relay, wiring).expect_err(&case);
                assert_eq!(cleanup, Cleanup::Unknown, "{case}");
                assert_eq!(
                    fields(Some(&error)),
                    Some((ErrorCode::IsolationSetupFailed, Stage::Bootstrapping, None)),
                    "{case}"
                );
                // The lock was written, the Worker spawn was attempted once, and no main lock followed.
                let mem = log.0.borrow();
                assert_eq!(
                    mem.events,
                    [
                        format!("append {processes}"),
                        format!("append {name}"),
                        "spawn".to_owned(),
                    ],
                    "{case}"
                );
                assert_eq!(latch::latched(&*mem), Some(vec![name.clone()]), "{case}");
                drop(mem);
                let (_, calls) = following_run(&log, &[]);
                assert!(calls > 0, "{case}");
                assert!(log.0.borrow().files.is_empty(), "{case}");
            }
        }
    }

    /// AC-3 negative, failed removal: a store whose remove fails with PermissionDenied and keeps the file. A real
    /// non-entry start tries once, keeps its own and the other run's lock, gives the same error as with the successful
    /// removal, and the next run is refused with CleanupFailed.
    #[test]
    fn a_failed_lock_removal_keeps_the_lock_and_the_result() {
        let (name, other) = (latch::run_lock_name(RUN), latch::run_lock_name(OTHER));
        let run = |deny: bool| {
            let (mut relay, wiring) = stop_before_entry(Trigger::Stop, "after write", deny);
            let log = relay.store.as_ref().unwrap().clone();
            (log, started(&mut relay, wiring).expect_err("started"))
        };
        let (removed_log, removed) = run(false);
        let (kept_log, kept) = run(true);
        assert_eq!(kept, removed);
        assert_eq!(kept.1, Cleanup::Unknown);
        let processes = latch::processes_name(RUN);
        let want = [
            format!("append {processes}"),
            format!("append {name}"),
            format!("remove {name}"),
        ];
        let removed_want = [&want[..], &[format!("remove {processes}")]].concat();
        assert_eq!(removed_log.0.borrow().events, removed_want);
        let mem = kept_log.0.borrow();
        assert_eq!(mem.events, want, "one remove attempt");
        assert_eq!(
            mem.files.keys().collect::<Vec<_>>(),
            [&name, &other, &processes]
        );
        drop(mem);
        // The other run's planted line blocks by itself; without it the refusal comes from the own lock, whose removal
        // still fails.
        kept_log.0.borrow_mut().files.remove(&other);
        let (next, calls) = following_run(&kept_log, &[]);
        assert_eq!(calls, 0);
        assert_eq!(
            fields(next.as_ref()),
            Some((ErrorCode::CleanupFailed, Stage::Probed, None))
        );
    }

    /// The hook removes only a lock this core wrote: nothing without a written lock, and a failing removal leaves it.
    #[test]
    fn entry_not_reached_removes_only_its_own_written_lock() {
        let (name, other) = (latch::run_lock_name(RUN), latch::run_lock_name(OTHER));
        let log = Log::default();
        log.0
            .borrow_mut()
            .files
            .insert(other.clone(), "x\n".to_owned());
        log.0
            .borrow_mut()
            .files
            .insert(name.clone(), "x\n".to_owned());
        let mut steps = relay_on(Ok(log.clone()));
        // locked is false: this core wrote nothing, so it removes nothing.
        steps.entry_not_reached();
        assert_eq!(log.0.borrow().files.len(), 2);
        steps.locked = true;
        steps.entry_not_reached();
        assert_eq!(lock_files(&log), [other]);
        // A store that cannot be used and a lock that is already gone change nothing and do not panic.
        steps.entry_not_reached();
        let mut steps = relay_on(Err(io::ErrorKind::PermissionDenied.into()));
        steps.locked = true;
        steps.entry_not_reached();
    }

    /// S9: a line that cannot be written ends the start with CleanupFailed before Start; the lock stays.
    #[test]
    fn a_process_that_cannot_be_recorded_gets_no_start() {
        let mut relay = relay_on(Ok(Log::default()));
        let log = relay.store.as_ref().unwrap().clone();
        let wiring = Wiring {
            lose_store: true,
            ..Wiring::default()
        };
        let (error, _) = started(&mut relay, wiring).expect_err("started");
        assert_eq!(
            fields(Some(&error)),
            Some((ErrorCode::CleanupFailed, Stage::Bootstrapping, None))
        );
        assert!(
            log.0
                .borrow()
                .files
                .contains_key(&latch::run_lock_name(RUN))
        );
    }

    /// A Worker that says nothing until the preparation deadline has passed.
    struct Slow(Arc<AtomicBool>);

    impl Read for Slow {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0.store(true, Ordering::SeqCst);
            Err(io::ErrorKind::TimedOut.into())
        }
    }

    /// S9: after a slow start, an output that ends before Hello, a launcher the Host ended and a Worker never identified,
    /// the run lock stays and no main lock is written; a start is refused while a recorded process runs and goes on
    /// after.
    #[test]
    fn a_failed_start_is_followed_by_a_start_that_goes_on() {
        let (name, processes) = (latch::run_lock_name(RUN), latch::processes_name(RUN));
        for case in [
            "slow start",
            "stop before Hello",
            "launcher ended by the Host",
            "Worker never identified",
        ] {
            let mut relay = relay_on(Ok(Log::default()));
            let log = relay.store.as_ref().unwrap().clone();
            let read = Arc::new(AtomicBool::new(false));
            let unidentified = case == "Worker never identified";
            let output: Option<Box<dyn Read + Send>> = match case {
                "slow start" => Some(Box::new(Slow(read.clone()))),
                "stop before Hello" => Some(Box::new(Cursor::new(Vec::new()))),
                _ => None,
            };
            let wiring = Wiring {
                expired: read,
                spawn_fault: unidentified,
                launcher_only: unidentified,
                unconfirmed: true,
                output,
                ..Wiring::default()
            };
            match started(&mut relay, wiring) {
                Ok(()) => assert_eq!(case, "launcher ended by the Host"),
                Err((error, cleanup)) => {
                    assert_eq!(cleanup, Cleanup::Unknown, "{case}");
                    if case == "slow start" {
                        assert_eq!(
                            fields(Some(&error)),
                            Some((
                                ErrorCode::ResourceLimitExceeded,
                                Stage::Bootstrapping,
                                Some(LimitKind::PrepareTime)
                            ))
                        );
                    }
                }
            }
            assert_eq!(
                lock_files(&log),
                [name.clone(), processes.clone()],
                "{case}"
            );

            let (next, calls) = following_run(&log, &[LAUNCHER, WORKER]);
            assert_eq!(calls, 0, "{case}");
            assert_eq!(
                next.map(|e| (e.code, e.message)),
                Some((
                    ErrorCode::CleanupFailed,
                    "a process of an earlier run still runs".to_owned()
                )),
                "{case}"
            );
            let (_, calls) = following_run(&log, &[]);
            assert!(calls > 0, "{case}");
            assert!(log.0.borrow().files.is_empty(), "{case}");
        }
    }

    /// K7: the orphan cleanup runs before the lock decision, so the lock of a run directory it removed is released at the
    /// same start. A failed cleanup releases nothing: the directories are not examinable and the ended lock keeps blocking.
    #[test]
    fn cleanup_runs_before_admission() {
        let name = latch::run_lock_name(RUN);
        let ended = |_: u32| -> io::Result<Option<u64>> { Ok(None) };
        let planted = || {
            let mut mem = Mem::default();
            latch::write_run_lock(&mut mem, RUN, 20, 200).unwrap();
            mem
        };
        let steps = RefCell::new(Vec::new());
        let present = Cell::new(true);
        let mut mem = planted();
        let found = latch::admit_after_cleanup(
            &mut mem,
            || {
                steps.borrow_mut().push("cleanup");
                present.set(false);
                Ok(vec![RUN.to_owned()])
            },
            ended,
            |_| {
                steps.borrow_mut().push("examine");
                Ok(present.get())
            },
            |_| {},
            Duration::ZERO,
            || false,
        );
        assert_eq!(found, None);
        assert!(!mem.files.contains_key(&name));
        assert_eq!(*steps.borrow(), ["cleanup", "examine"]);

        let mut mem = planted();
        let found = latch::admit_after_cleanup(
            &mut mem,
            || Err(io::Error::other("cleanup")),
            ended,
            |_| Ok(false),
            |_| {},
            Duration::ZERO,
            || false,
        );
        assert_eq!(found, Some(Refusal::Latched(vec![name.clone()])));
        assert!(mem.files.contains_key(&name));

        // A run directory the cleanup left keeps its ended lock.
        let mut mem = planted();
        let found = latch::admit_after_cleanup(
            &mut mem,
            || Ok(Vec::new()),
            ended,
            |_| Ok(true),
            |_| {},
            Duration::ZERO,
            || false,
        );
        assert_eq!(found, Some(Refusal::Latched(vec![name.clone()])));

        // A failed removal leaves the lock and blocks until the next start.
        struct NoRemove(Mem);
        impl Store for NoRemove {
            fn names(&self) -> io::Result<Vec<String>> {
                self.0.names()
            }
            fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
                self.0.append(name, text)
            }
            fn read(&self, name: &str) -> io::Result<String> {
                self.0.read(name)
            }
            fn remove(&mut self, _: &str) -> io::Result<()> {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        let mut store = NoRemove(planted());
        let found = latch::admit_after_cleanup(
            &mut store,
            || Ok(Vec::new()),
            ended,
            |_| Ok(false),
            |_| {},
            Duration::ZERO,
            || false,
        );
        assert_eq!(found, Some(Refusal::Latched(vec![name.clone()])));
        assert!(store.0.files.contains_key(&name));
    }

    /// S16: `(server_id, "*")` admits every tool of that server; every other pair is exact.
    #[test]
    fn a_wildcard_pair_admits_only_its_server() {
        let relay = relay_on(Ok(Log::default()));
        relay.link.change(|state| {
            state.announced = [
                ("wild", "*"),
                ("exact", "echo"),
                ("codemode", "search_tools"),
            ]
            .map(|(s, t)| (s.to_owned(), t.to_owned()))
            .to_vec();
        });
        for (server_id, tool_id, admitted) in [
            ("wild", "echo", true),
            ("wild", "any_tool", true),
            ("exact", "echo", true),
            ("exact", "fail", false),
            ("other", "echo", false),
            ("wild-other", "echo", false),
            ("codemode", "search_tools", true),
            ("codemode", "get_tool_definition", false),
        ] {
            assert_eq!(
                relay.authorize(server_id, tool_id),
                admitted,
                "{server_id} {tool_id}"
            );
        }
        assert!(
            relay.link.lock().out.is_empty(),
            "authorization writes no frame"
        );
    }

    /// L1 (m2-followups R2): a result at depth 29 (the result object as 1) passes the relay frame and the core's
    /// `encode` of the Worker's ToolResult; at 30 the relay frame still parses and `encode` refuses, which is why the
    /// Gateway bounds at 29; at 31 the relay frame itself is refused. The Gateway side is `MAX_RESULT_DEPTH` and the
    /// test `a_reply_the_core_cannot_carry_ends_its_call_unsupported` in `codemode-gateway`.
    #[test]
    fn result_depth_boundary_matches_the_gateway_validator() {
        let frame = |depth: usize| {
            let inner = depth - 1;
            let result = format!(
                r#"{{"content":[],"structuredContent":{}0{}}}"#,
                "[".repeat(inner),
                "]".repeat(inner)
            );
            let outcome = format!(r#"{{"status":"response_received","result":{result}}}"#);
            reply(0, 0, &outcome)
        };
        let encoded = |depth: usize| {
            let Ok(GatewayFrame::ToolResult {
                call_id, outcome, ..
            }) = GatewayFrame::decode(frame(depth).as_bytes())
            else {
                return None;
            };
            let envelope = Envelope {
                run_id: worker_id(),
                seq: 1,
                message: Message::ToolResult { call_id, outcome },
            };
            Some(encode(&envelope, Side::Host).is_ok())
        };
        assert_eq!(encoded(29), Some(true));
        assert_eq!(
            encoded(30),
            Some(false),
            "parsed by the relay, refused by encode"
        );
        assert_eq!(encoded(31), None, "refused by the relay frame");
    }
}

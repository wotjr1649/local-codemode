//! One supervised Worker that runs up to eight scripts at once (long-parallel-runs spec S4–S9). The thread in
//! [`SharedWorker::serve`] owns the Worker, its process and every run's session; a second thread only reads the Worker's
//! frames, one at a time, so that unread output stays in the backend's bounded queue.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use codemode_protocol::relay::ClosingReason;
use codemode_protocol::{
    CallOutcome, CancelReason, Cleanup, ErrorBody, ErrorCode, ExecutionResult, FrameReader,
    HostRuns, HostSession, Json, Limit, LimitKind, Message, Payload, Profile, RunId, Stage,
    WireError, limits,
};

use crate::supervisor::{record_stop, running};
use crate::{
    Backend, CANCEL_GRACE, CleanupReport, IsolatedWorker, Phase, SIGNAL_ABORT, Sandbox,
    SandboxError,
};

/// A Worker takes no new script this long after its Ready.
pub const WORKER_AGE: Duration = Duration::from_secs(60 * 60);
/// A Worker that had no script for this long ends.
pub const WORKER_IDLE: Duration = Duration::from_secs(10 * 60);
/// No Worker lives longer from its start: preparation, the age, one longest run and the stop, rounded up.
pub const WORKER_LIFE: Duration = limits::WORKER_LIFE;
/// How often the drive set, the Worker's CPU time and its diagnostic budget are looked at.
const WATCH: Duration = Duration::from_secs(1);
/// The longest wait before the run timers are looked at again.
const POLL: Duration = Duration::from_millis(100);

/// What the core asks of the Worker.
#[derive(Clone, Debug)]
pub enum Command {
    /// Starts a script unless the Worker is closing; then nothing is reported and the run never ran.
    Run {
        run_id: RunId,
        code: String,
        input: Json,
        /// The run time, counted from Start.
        timeout: Duration,
    },
    ToolResult {
        run_id: RunId,
        call_id: u32,
        outcome: CallOutcome,
    },
    /// Stops one run only.
    Cancel { run_id: RunId, reason: CancelReason },
    /// Ends the Worker without Cancel frames. While [`SharedWorker::serve`] runs, this and a console signal are the only
    /// stops it sees.
    Stop { reason: CancelReason },
}

/// What the core does for the runs. Every method runs on the supervising thread and must not wait for a run or for the
/// core's peer (a blocking relay write), or it delays the deadlines of the others.
pub trait Core {
    fn authorize(&self, server_id: &str, tool_id: &str) -> bool;
    /// Right before a run's Start: the lock judgement and `started`. Err refuses that run, which gets this as its result.
    fn starting(&mut self, run_id: &RunId) -> Result<(), ErrorBody>;
    /// An authorized call, to be answered with [`Command::ToolResult`].
    fn tool_call(
        &mut self,
        run_id: &RunId,
        call_id: u32,
        server_id: &str,
        tool_id: &str,
        arguments: &Json,
    );
    /// The one result of a run; its cleanup is `deferred`.
    fn result(&mut self, result: ExecutionResult);
    /// At most once: no new script starts any more. A run sent here that has had no `starting` by now never ran, and
    /// the core gives it back.
    fn closing(&mut self, reason: ClosingReason);
}

enum Input {
    Command(Command),
    Frame(Result<Option<Vec<u8>>, WireError>),
}

/// The core's end of an [`Inbox`]. Dropping it stops the Worker, so a core that lost its peer cannot leave runs going.
pub struct Commands(Sender<Input>);

impl Commands {
    /// False only once [`SharedWorker::serve`] has returned, so true does not say that the run was taken.
    pub fn send(&self, command: Command) -> bool {
        self.0.send(Input::Command(command)).is_ok()
    }
}

impl Drop for Commands {
    fn drop(&mut self) {
        self.send(Command::Stop {
            reason: CancelReason::Shutdown,
        });
    }
}

/// What [`SharedWorker::serve`] reads; made before the Worker is opened, so commands can queue during its start.
pub struct Inbox {
    tx: Sender<Input>,
    rx: Receiver<Input>,
}

pub fn inbox() -> (Commands, Inbox) {
    let (tx, rx) = mpsc::channel();
    (Commands(tx.clone()), Inbox { tx, rx })
}

/// A run without a result.
struct Slot {
    deadline: Duration,
    /// The reason of the run's one stop.
    stop: Option<CancelReason>,
    /// Set by the run's Result, Error or stop: without `Closed` by then the script did not react.
    closed_by: Option<Duration>,
}

/// Why the Worker's life is over.
enum End {
    /// Closing, and the last run has its result.
    Finished,
    Stopped(CancelReason),
    Drive,
    /// A protocol violation, by this run when it is known.
    Violation(Option<RunId>),
    /// The Worker process ended, or an OS or diagnostic limit of it was reached.
    Worker,
}

/// A Ready Worker that takes scripts. Only [`SharedWorker::open`] makes one.
pub struct SharedWorker<B: Backend> {
    sandbox: Sandbox<B>,
    worker: IsolatedWorker<B::Process>,
    frames: Option<FrameReader<B::Output>>,
    runs: HostRuns,
    slots: BTreeMap<RunId, Slot>,
    born: Duration,
    ready: Duration,
    idle_since: Duration,
    watched: Duration,
    /// The outer Job no longer held the two processes: the end of the Worker's output is due by then.
    gone_by: Option<Duration>,
    closing: bool,
    end: Option<End>,
}

impl<B: Backend> SharedWorker<B> {
    /// Hello, then Ready, of a Worker spawned under [`crate::Policy::SHARED`]. Err has ended the Worker and says why.
    /// A queued [`Command::Stop`] is read only by `serve`: `control::request_cancel` is what wakes a waiting Hello read.
    pub fn open(
        mut sandbox: Sandbox<B>,
        mut worker: IsolatedWorker<B::Process>,
    ) -> Result<Self, (ErrorBody, CleanupReport)> {
        let born = sandbox.backend_mut().now();
        let mut runs = HostRuns::new(worker.run_id.clone());
        match start(&mut sandbox, &mut worker, &mut runs, born) {
            Ok(frames) => {
                worker.used = true;
                let ready = sandbox.backend_mut().now();
                Ok(Self {
                    sandbox,
                    worker,
                    frames: Some(frames),
                    runs,
                    slots: BTreeMap::new(),
                    born,
                    ready,
                    idle_since: ready,
                    watched: ready,
                    gone_by: None,
                    closing: false,
                    end: None,
                })
            }
            Err(error) => Err((error, sandbox.terminate_and_collect(worker))),
        }
    }

    /// True once every run has its result and nothing more is taken: [`SharedWorker::collect`] is next.
    pub fn ended(&self) -> bool {
        self.end.is_some()
    }

    /// Supervises until the Worker's end, then reaps it.
    pub fn serve(mut self, inbox: Inbox, core: &mut impl Core) -> CleanupReport
    where
        B::Output: Send + 'static,
    {
        let Inbox { tx, rx } = inbox;
        let (next, taken) = mpsc::channel::<()>();
        if let Some(mut frames) = self.frames.take() {
            thread::spawn(move || {
                loop {
                    let read = frames.read_frame();
                    let last = !matches!(read, Ok(Some(_)));
                    if tx.send(Input::Frame(read)).is_err() || last || taken.recv().is_err() {
                        return;
                    }
                }
            });
        }
        while !self.ended() {
            match rx.recv_timeout(POLL) {
                Ok(Input::Command(command)) => self.command(command, core),
                Ok(Input::Frame(read)) => {
                    self.frame(read, core);
                    let _ = next.send(());
                }
                Err(RecvTimeoutError::Timeout) => self.tick(core),
                // Both senders are gone, so no frame and no command can follow.
                Err(RecvTimeoutError::Disconnected) => self.command(
                    Command::Stop {
                        reason: CancelReason::Shutdown,
                    },
                    core,
                ),
            }
        }
        // The reader must be free to drop its end of the output before the launcher is waited for.
        drop(next);
        self.collect()
    }

    /// Ends the Worker's input, then reaps it. A violation or a drive change ends the Worker without that wait.
    pub fn collect(mut self) -> CleanupReport {
        assert!(
            self.ended(),
            "collect before the end leaves runs without a result"
        );
        self.frames = None;
        if !matches!(self.end, Some(End::Drive | End::Violation(_))) {
            self.sandbox
                .backend_mut()
                .close_input(&mut self.worker.process, CANCEL_GRACE);
        }
        self.sandbox.terminate_and_collect(self.worker)
    }

    #[doc(hidden)]
    pub fn command(&mut self, command: Command, core: &mut impl Core) {
        self.tick(core);
        if self.ended() {
            return;
        }
        match command {
            Command::Run {
                run_id,
                code,
                input,
                timeout,
            } => self.start(run_id, Payload::Javascript { code, input }, timeout, core),
            Command::ToolResult {
                run_id,
                call_id,
                outcome,
            } => self.tool_result(&run_id, call_id, outcome, core),
            Command::Cancel { run_id, reason } => self.stop_run(&run_id, reason, core),
            Command::Stop { reason } => self.finish(End::Stopped(reason), core),
        }
        self.drained();
    }

    /// One read of the Worker's output.
    #[doc(hidden)]
    pub fn frame(&mut self, read: Result<Option<Vec<u8>>, WireError>, core: &mut impl Core) {
        self.tick(core);
        if self.ended() {
            return;
        }
        match read {
            Ok(Some(bytes)) => self.receive(&bytes, core),
            Ok(None) | Err(WireError::Truncated | WireError::Io(_)) => {
                self.finish(End::Worker, core)
            }
            Err(_) => self.finish(End::Violation(None), core),
        }
        self.drained();
    }

    /// The timers: run deadlines, silent scripts, the drive set, CPU time, age and idle time.
    #[doc(hidden)]
    pub fn tick(&mut self, core: &mut impl Core) {
        if self.ended() {
            return;
        }
        let now = self.now();
        if self.sandbox.backend_mut().signalled() {
            return self.finish(End::Stopped(CancelReason::User), core);
        }
        if now.saturating_sub(self.born) >= WORKER_LIFE || self.gone_by.is_some_and(|by| now >= by)
        {
            return self.finish(End::Worker, core);
        }
        if now.saturating_sub(self.watched) >= WATCH {
            self.watched = now;
            let backend = self.sandbox.backend_mut();
            if backend.output_limit(&self.worker.process).is_some() {
                return self.finish(End::Worker, core);
            }
            let seen = backend.inspect(&self.worker.process);
            if seen.drives_changed {
                return self.finish(End::Drive, core);
            }
            // Between Starts the Worker's end may show late, or never, at the end of its output.
            if seen.intact == Some(false) {
                self.gone_by.get_or_insert(now + CANCEL_GRACE);
            }
            let half = self.worker.policy.cpu_limit().map(|limit| limit / 2);
            if half.zip(seen.user_time).is_some_and(|(h, used)| used >= h) {
                self.close(ClosingReason::Cpu, core);
            }
        }
        let silent = |slot: &Slot| slot.closed_by.is_some_and(|by| now >= by);
        let late = |slot: &Slot| slot.closed_by.is_none() && now >= slot.deadline;
        let ids = |of: &dyn Fn(&Slot) -> bool| -> Vec<RunId> {
            let found = self.slots.iter().filter(|(_, slot)| of(slot));
            found.map(|(id, _)| id.clone()).collect()
        };
        let (silent, late) = (ids(&silent), ids(&late));
        for run_id in silent {
            // `closing` goes first: the Gateway must send no run to a Worker whose thread still counts.
            self.close(ClosingReason::Unresponsive, core);
            self.answer(&run_id, core);
        }
        for run_id in late {
            self.stop_run(&run_id, CancelReason::Deadline, core);
        }
        if now.saturating_sub(self.ready) >= WORKER_AGE {
            self.close(ClosingReason::Age, core);
        }
        if self.slots.is_empty() && now.saturating_sub(self.idle_since) >= WORKER_IDLE {
            self.close(ClosingReason::Idle, core);
        }
        self.drained();
    }

    fn now(&mut self) -> Duration {
        self.sandbox.backend_mut().now()
    }

    fn drained(&mut self) {
        if self.end.is_none() && self.closing && self.slots.is_empty() {
            self.end = Some(End::Finished);
        }
    }

    fn close(&mut self, reason: ClosingReason, core: &mut impl Core) {
        if !std::mem::replace(&mut self.closing, true) {
            core.closing(reason);
        }
    }

    /// A frame the backend cannot take means the Worker's input is gone.
    fn write(&mut self, frame: &[u8], core: &mut impl Core) {
        let backend = self.sandbox.backend_mut();
        if self.end.is_none() && !backend.write(&mut self.worker.process, frame) {
            self.finish(End::Worker, core);
        }
    }

    fn start(&mut self, run_id: RunId, payload: Payload, timeout: Duration, core: &mut impl Core) {
        if self.closing {
            return;
        }
        let seen = self.sandbox.backend_mut().inspect(&self.worker.process);
        if seen.drives_changed {
            return self.finish(End::Drive, core);
        }
        match seen.intact {
            Some(true) => {}
            // The Worker or its launcher ended. Frames it wrote before are still to be read.
            Some(false) => {
                self.gone_by = Some(self.now() + CANCEL_GRACE);
                return self.close(ClosingReason::Failed, core);
            }
            // This Worker's own fault: it takes nothing more, and the run is given back.
            None => return self.close(ClosingReason::Failed, core),
        }
        // `starting` writes `started`, so what `runs.start` would refuse for its ID or place is settled first. An open ID
        // gets no result either: that would answer the run that has it.
        if self.slots.contains_key(&run_id) {
            debug_assert!(false, "open run ID");
            return;
        }
        if self.runs.open() >= limits::RUNS_PER_WORKER {
            let full = WireError::Order("open runs");
            return refuse(run_id, before_start(full.code(), &full.to_string()), core);
        }
        if let Err(error) = core.starting(&run_id) {
            return refuse(run_id, error, core);
        }
        match self.runs.start(run_id.clone(), Profile::P0, payload) {
            Ok(frame) => {
                let slot = Slot {
                    deadline: self.now() + timeout,
                    stop: None,
                    closed_by: None,
                };
                self.slots.insert(run_id, slot);
                self.write(&frame, core);
            }
            Err(e) => refuse(run_id, before_start(e.code(), &e.to_string()), core),
        }
    }

    fn receive(&mut self, bytes: &[u8], core: &mut impl Core) {
        let envelope = match self.runs.receive(bytes) {
            Ok(envelope) => envelope,
            Err(violation) => return self.finish(End::Violation(violation.run), core),
        };
        let run_id = envelope.run_id;
        match envelope.message {
            Message::ToolCall {
                call_id,
                server_id,
                tool_id,
                arguments,
            } => self.call(&run_id, call_id, &server_id, &tool_id, &arguments, core),
            Message::Closed { reusable } => {
                if !reusable {
                    self.close(ClosingReason::Engine, core);
                }
                // The late `Closed` of an answered run has no slot.
                if self.slots.contains_key(&run_id) {
                    self.answer(&run_id, core);
                }
            }
            // A Result or an Error: `Closed` is due.
            _ => {
                let by = self.now() + CANCEL_GRACE;
                if let Some(slot) = self.slots.get_mut(&run_id) {
                    slot.closed_by.get_or_insert(by);
                }
            }
        }
    }

    fn call(
        &mut self,
        run_id: &RunId,
        call_id: u32,
        server_id: &str,
        tool_id: &str,
        arguments: &Json,
        core: &mut impl Core,
    ) {
        // A call that crossed the run's stop or its answer is counted by the session and dropped.
        if !self.slots.get(run_id).is_some_and(|s| s.stop.is_none()) {
            return;
        }
        if !core.authorize(server_id, tool_id) {
            let denied = running(ErrorCode::AuthorizationDenied, "tool not authorized");
            let outcome = CallOutcome::NotDispatched(denied);
            return self.tool_result(run_id, call_id, outcome, core);
        }
        let Some(session) = self.runs.session(run_id) else {
            return;
        };
        if session.mark_forwarded(call_id).is_err() {
            session.fail(running(ErrorCode::VerificationFailed, "dispatch refused"));
            return self.finish(End::Violation(Some(run_id.clone())), core);
        }
        core.tool_call(run_id, call_id, server_id, tool_id, arguments);
    }

    fn tool_result(
        &mut self,
        run_id: &RunId,
        call_id: u32,
        outcome: CallOutcome,
        core: &mut impl Core,
    ) {
        // A reply for a stopped or answered run is discarded once.
        if !self.slots.get(run_id).is_some_and(|s| s.stop.is_none()) {
            return;
        }
        let Some(session) = self.runs.session(run_id) else {
            return;
        };
        match session.tool_result(call_id, outcome) {
            Ok(Some(frame)) => self.write(&frame, core),
            Ok(None) => {}
            // A full bridge is what the tools returned, not what the Worker did: only this run ends.
            Err(e) => {
                session.fail(running(e.code(), &e.to_string()));
                self.stop_run(run_id, CancelReason::User, core);
            }
        }
    }

    /// The one Cancel of a run. A run already past its Result only records the cause.
    fn stop_run(&mut self, run_id: &RunId, reason: CancelReason, core: &mut impl Core) {
        let by = self.now() + CANCEL_GRACE;
        let Some(slot) = self.slots.get_mut(run_id).filter(|s| s.stop.is_none()) else {
            return;
        };
        slot.stop = Some(reason);
        slot.closed_by.get_or_insert(by);
        let Some(session) = self.runs.session(run_id) else {
            return;
        };
        match session.cancel(reason) {
            Ok(frame) => self.write(&frame, core),
            Err(_) => {
                record_stop(session, reason);
            }
        }
    }

    fn answer(&mut self, run_id: &RunId, core: &mut impl Core) {
        self.slots.remove(run_id);
        self.idle_since = self.now();
        if let Some(session) = self.runs.answer(run_id) {
            core.result(session.finish(Cleanup::Deferred));
        }
    }

    /// The Worker's end: every run without a result gets it now. Nothing is retried.
    fn finish(&mut self, end: End, core: &mut impl Core) {
        if self.end.is_some() {
            return;
        }
        // The Gateway's own shutdown needs no announcement; every other end does, so that no run is sent here.
        if !matches!(end, End::Stopped(CancelReason::Shutdown)) {
            self.close(ClosingReason::Failed, core);
        }
        let limit = self.worker.policy.cpu_limit();
        let cpu_time = match end {
            End::Worker => {
                let seen = self.sandbox.backend_mut().inspect(&self.worker.process);
                let used = seen
                    .user_time
                    .filter(|used| limit.is_some_and(|l| *used >= l));
                used.map(|used| Limit {
                    kind: LimitKind::CpuTime,
                    observed: used.as_millis().min(u128::from(Limit::MAX_OBSERVED)) as u64,
                })
            }
            _ => None,
        };
        let ids: Vec<RunId> = self.slots.keys().cloned().collect();
        for run_id in ids {
            let stopped = self.slots.get(&run_id).is_some_and(|s| s.stop.is_some());
            if let Some(session) = self.runs.session(&run_id) {
                match &end {
                    // A violation also fails a run that was already cancelled: the relay promises it.
                    End::Stopped(reason) if !stopped || *reason == CancelReason::Violation => {
                        record_stop(session, *reason);
                    }
                    End::Drive => {
                        session.fail(running(ErrorCode::VerificationFailed, "drive set changed"))
                    }
                    End::Violation(Some(run)) if *run == run_id => {
                        session.fail(running(ErrorCode::VerificationFailed, "protocol violation"))
                    }
                    End::Violation(_) | End::Worker if !stopped => session.fail(match cpu_time {
                        Some(limit) => ErrorBody {
                            limit: Some(limit),
                            ..running(ErrorCode::ResourceLimitExceeded, "worker CPU limit")
                        },
                        None => running(ErrorCode::WorkerTerminated, "the shared Worker ended"),
                    }),
                    _ => {}
                }
            }
            self.answer(&run_id, core);
        }
        self.end = Some(end);
    }
}

/// Hello, Ready and the input channel of a shared Worker. The causes it returns are the Worker's start failure.
fn start<B: Backend>(
    sandbox: &mut Sandbox<B>,
    worker: &mut IsolatedWorker<B::Process>,
    runs: &mut HostRuns,
    born: Duration,
) -> Result<FrameReader<B::Output>, ErrorBody> {
    let failed = |code, message: &str| ErrorBody {
        code,
        stage: Stage::Bootstrapping,
        message: message.to_owned(),
        limit: None,
    };
    let refused = |e: SandboxError| ErrorBody {
        limit: e.limit,
        stage: e.stage,
        ..failed(e.code, "sandbox refused")
    };
    if !worker.policy.shared() {
        return Err(failed(
            ErrorCode::InvalidRequest,
            "not a shared Worker policy",
        ));
    }
    let Some(mut frames) = sandbox.worker_output(worker) else {
        return Err(failed(ErrorCode::IsolationSetupFailed, "no worker output"));
    };
    sandbox.wake_on_stop(worker);
    match frames.read_frame() {
        // No run is open yet, so only the Hello of this Worker is taken.
        Ok(Some(bytes)) => {
            runs.receive(&bytes)
                .map_err(|v| failed(v.error.code(), &v.error.to_string()))?;
        }
        Ok(None) => {
            let message = "channel closed before a terminal message";
            return Err(failed(ErrorCode::WorkerTerminated, message));
        }
        Err(e) => {
            if e == WireError::Io(std::io::ErrorKind::TimedOut) {
                sandbox.preparation_expired(worker).map_err(refused)?;
            }
            return Err(ErrorBody {
                limit: frames.limit(),
                ..failed(e.code(), &e.to_string())
            });
        }
    }
    sandbox.verify_ready(worker).map_err(refused)?;
    let backend = sandbox.backend_mut();
    if !backend.enter(&worker.run_id, Phase::Running) {
        return Err(failed(SIGNAL_ABORT, "stopped before Start"));
    }
    let left = WORKER_LIFE.saturating_sub(backend.now().saturating_sub(born));
    if !backend.serve(&mut worker.process, left) {
        return Err(failed(ErrorCode::IsolationSetupFailed, "no worker input"));
    }
    Ok(frames)
}

fn before_start(code: ErrorCode, message: &str) -> ErrorBody {
    ErrorBody {
        stage: Stage::Ready,
        ..running(code, message)
    }
}

/// The result of a run that was never started.
fn refuse(run_id: RunId, error: ErrorBody, core: &mut impl Core) {
    let mut session = HostSession::new(run_id, Profile::P0);
    session.fail(error);
    core.result(session.finish(Cleanup::Deferred));
}

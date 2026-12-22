//! One Worker, many scripts (long-parallel-runs spec S4–S9), over a fake backend, a fake Worker and a fake clock. The
//! fake Worker is the protocol's own `WorkerRuns`, so its frames are numbered and gated like the real one's.

use std::cell::RefCell;
use std::io::{self, Read};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use codemode_protocol::relay::ClosingReason;
use codemode_protocol::{
    CallOutcome, CallState, CancelReason, Cleanup, Envelope, ErrorBody, ErrorCode, ExecutionResult,
    HostInput, HostSession, Json, Limit, LimitKind, Message, Output, Profile, RunId, RunStatus,
    Side, Stage, WorkerRuns, decode, encode, limits, parse, write_frame,
};
use codemode_sandbox::{
    Backend, Broker, Capability, Command, Commands, Core, Fault, HostInfo, Inspection, Observation,
    Policy, Reap, RunOutcome, Sandbox, SharedWorker, WORKER_AGE, WORKER_IDLE, WORKER_LIFE,
    WindowsRelease, inbox,
};

const SECOND: Duration = Duration::from_secs(1);

fn id(n: u8) -> RunId {
    RunId::from_bytes([n; 16])
}

fn worker_id() -> RunId {
    id(0xee)
}

/// What the fake backend sees and what it was asked to do.
struct World {
    now: Duration,
    /// Host frame bodies written to the Worker.
    written: Vec<Vec<u8>>,
    seen: Inspection,
    signalled: bool,
    write_fails: bool,
    served: Option<Duration>,
    output_limit: Option<Limit>,
    observe_cost: Duration,
    chunks: Arc<AtomicUsize>,
    input_closed: u32,
    terminated: u32,
}

impl Default for World {
    fn default() -> Self {
        Self {
            now: Duration::ZERO,
            written: Vec::new(),
            seen: Inspection {
                drives_changed: false,
                intact: Some(true),
                user_time: Some(Duration::ZERO),
            },
            signalled: false,
            write_fails: false,
            served: None,
            output_limit: None,
            observe_cost: Duration::ZERO,
            chunks: Arc::default(),
            input_closed: 0,
            terminated: 0,
        }
    }
}

struct Pipe {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    /// Chunks taken so far.
    taken: Arc<AtomicUsize>,
}

impl Read for Pipe {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.buf.is_empty() {
            self.buf = self.rx.recv().unwrap_or_default();
            self.taken.fetch_add(1, Ordering::SeqCst);
        }
        let n = out.len().min(self.buf.len());
        out[..n].copy_from_slice(&self.buf[..n]);
        self.buf.drain(..n);
        Ok(n)
    }
}

struct Fake {
    world: Rc<RefCell<World>>,
    output: Option<Pipe>,
}

impl Backend for Fake {
    type Process = ();
    type Output = Pipe;

    fn now(&mut self) -> Duration {
        self.world.borrow().now
    }
    fn host_info(&mut self) -> HostInfo {
        HostInfo {
            release: WindowsRelease::H25H2,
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
        Ok(())
    }
    fn spawn_fixed_worker(&mut self, _: &Policy, _: &RunId) -> Result<(), Fault> {
        Ok(())
    }
    fn observe(&mut self, _: &()) -> Observation {
        let mut world = self.world.borrow_mut();
        let cost = std::mem::take(&mut world.observe_cost);
        world.now += cost;
        Observation {
            alive: true,
            supervised: true,
            enforced: Policy::SHARED.required().to_vec(),
        }
    }
    fn take_output(&mut self, _: &mut ()) -> Option<Pipe> {
        self.output.take()
    }
    fn deliver(&mut self, _: &mut (), _: &[u8], _: Duration) -> RunOutcome {
        RunOutcome::WorkerTerminated
    }
    fn cancel(&mut self, _: &mut (), _: &[u8], _: Duration) -> Option<bool> {
        None
    }
    fn terminate(&mut self, _: ()) -> Reap {
        let mut world = self.world.borrow_mut();
        world.terminated += 1;
        Reap {
            process_gone: Some(true),
            resources_released: Some(true),
            stopped_at: world.now,
            ..Reap::default()
        }
    }
    fn write(&mut self, _: &mut (), frame: &[u8]) -> bool {
        let mut world = self.world.borrow_mut();
        world.written.push(frame.to_vec());
        !world.write_fails
    }
    fn serve(&mut self, _: &mut (), lifetime: Duration) -> bool {
        self.world.borrow_mut().served = Some(lifetime);
        true
    }
    fn inspect(&mut self, _: &()) -> Inspection {
        self.world.borrow().seen
    }
    fn close_input(&mut self, _: &mut (), _: Duration) {
        self.world.borrow_mut().input_closed += 1;
    }
    fn signalled(&mut self) -> bool {
        self.world.borrow().signalled
    }
    fn output_limit(&mut self, _: &()) -> Option<Limit> {
        self.world.borrow().output_limit
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Event {
    Starting(RunId),
    Call(RunId, u32),
    Result(Box<ExecutionResult>),
    Closing(ClosingReason),
}

#[derive(Default)]
struct Record {
    events: Vec<Event>,
    refuse_start: Option<ErrorBody>,
}

impl Core for Record {
    fn authorize(&self, _: &str, tool_id: &str) -> bool {
        tool_id != "denied"
    }
    fn starting(&mut self, run_id: &RunId) -> Result<(), ErrorBody> {
        self.events.push(Event::Starting(run_id.clone()));
        self.refuse_start.clone().map_or(Ok(()), Err)
    }
    fn tool_call(&mut self, run_id: &RunId, call_id: u32, _: &str, _: &str, _: &Json) {
        self.events.push(Event::Call(run_id.clone(), call_id));
    }
    fn result(&mut self, result: ExecutionResult) {
        self.events.push(Event::Result(Box::new(result)));
    }
    fn closing(&mut self, reason: ClosingReason) {
        self.events.push(Event::Closing(reason));
    }
}

fn hello_frame() -> Vec<u8> {
    let envelope = Envelope {
        run_id: worker_id(),
        seq: 0,
        message: Message::Hello {
            worker_build_id: "w".into(),
        },
    };
    let mut framed = Vec::new();
    let body = encode(&envelope, Side::Worker).unwrap();
    write_frame(&mut framed, &body, limits::MAX_FRAME).unwrap();
    framed
}

type Spawned = (Sandbox<Fake>, codemode_sandbox::IsolatedWorker<()>);

fn spawned(policy: Policy) -> (Spawned, Sender<Vec<u8>>, Rc<RefCell<World>>) {
    let world = Rc::new(RefCell::new(World::default()));
    let (tx, rx) = mpsc::channel();
    let taken = Arc::new(AtomicUsize::new(0));
    let mut sandbox = Sandbox::new(Fake {
        world: world.clone(),
        output: Some(Pipe {
            rx,
            buf: Vec::new(),
            taken: taken.clone(),
        }),
    });
    let caps = sandbox.probe(policy.required()).unwrap();
    let prepared = sandbox.prepare(caps, policy, worker_id()).unwrap();
    let worker = sandbox.spawn(prepared).unwrap();
    world.borrow_mut().chunks = taken;
    ((sandbox, worker), tx, world)
}

struct Rig {
    shared: SharedWorker<Fake>,
    core: Record,
    world: Rc<RefCell<World>>,
    worker: WorkerRuns,
    taken: usize,
}

fn rig() -> Rig {
    rig_after(Duration::ZERO)
}

/// A Worker whose Ready comes `start_cost` after its start.
fn rig_after(start_cost: Duration) -> Rig {
    let ((sandbox, worker), output, world) = spawned(Policy::SHARED);
    output.send(hello_frame()).unwrap();
    world.borrow_mut().observe_cost = start_cost;
    let Ok(shared) = SharedWorker::open(sandbox, worker) else {
        panic!("the shared Worker did not open");
    };
    Rig {
        shared,
        core: Record::default(),
        world,
        worker: WorkerRuns::default(),
        taken: 0,
    }
}

impl Rig {
    fn command(&mut self, command: Command) {
        self.shared.command(command, &mut self.core);
    }

    fn start(&mut self, n: u8, secs: u64) {
        self.command(Command::Run {
            run_id: id(n),
            code: "1".into(),
            input: Json::Null,
            timeout: Duration::from_secs(secs),
        });
    }

    /// What the Worker's reader takes from the frames written since the last look.
    fn inputs(&mut self) -> Vec<HostInput> {
        let frames = self.world.borrow().written[self.taken..].to_vec();
        self.taken += frames.len();
        frames
            .iter()
            .map(|frame| self.worker.receive(frame).unwrap())
            .collect()
    }

    fn say(&mut self, n: u8, message: Message) {
        self.inputs();
        let frame = self.worker.send(&id(n), message).unwrap();
        self.shared.frame(Ok(Some(frame)), &mut self.core);
    }

    /// A frame no honest Worker writes.
    fn forge(&mut self, run_id: RunId, seq: u32, message: Message) {
        let envelope = Envelope {
            run_id,
            seq,
            message,
        };
        let frame = encode(&envelope, Side::Worker).unwrap();
        self.shared.frame(Ok(Some(frame)), &mut self.core);
    }

    fn call(&mut self, n: u8, call_id: u32) {
        self.say(n, tool_call(call_id, "echo"));
    }

    fn reply(&mut self, n: u8, call_id: u32) {
        self.command(Command::ToolResult {
            run_id: id(n),
            call_id,
            outcome: response(),
        });
    }

    fn complete(&mut self, n: u8) {
        self.say(n, result(n));
        self.say(n, Message::Closed { reusable: true });
    }

    fn cancel(&mut self, n: u8) {
        self.command(Command::Cancel {
            run_id: id(n),
            reason: CancelReason::User,
        });
    }

    fn at(&mut self, now: Duration) {
        self.world.borrow_mut().now = now;
        self.shared.tick(&mut self.core);
    }

    fn results(&self) -> Vec<&ExecutionResult> {
        let results = self.core.events.iter().filter_map(|e| match e {
            Event::Result(result) => Some(&**result),
            _ => None,
        });
        results.collect()
    }

    /// The one result of run `n`.
    fn of(&self, n: u8) -> &ExecutionResult {
        let mut found = self.results().into_iter().filter(|r| r.run_id == id(n));
        let result = found.next().expect("no result");
        assert!(found.next().is_none(), "two results");
        result
    }

    fn closed_for(&self) -> Vec<ClosingReason> {
        let reasons = self.core.events.iter().filter_map(|e| match e {
            Event::Closing(reason) => Some(*reason),
            _ => None,
        });
        reasons.collect()
    }

    fn position(&self, wanted: impl Fn(&Event) -> bool) -> usize {
        self.core.events.iter().position(wanted).expect("no event")
    }

    /// `closing` went out before the first result it explains.
    fn closing_first(&self) -> bool {
        self.position(|e| matches!(e, Event::Closing(_)))
            < self.position(|e| matches!(e, Event::Result(_)))
    }

    fn started(&self) -> usize {
        let world = self.world.borrow();
        let starts = world.written.iter().filter(|frame| {
            let envelope = decode(frame, Side::Host).unwrap();
            matches!(envelope.message, Message::Start { .. })
        });
        starts.count()
    }
}

fn tool_call(call_id: u32, tool: &str) -> Message {
    Message::ToolCall {
        call_id,
        server_id: "synth".into(),
        tool_id: tool.into(),
        arguments: Json::Object(vec![]),
    }
}

fn result(n: u8) -> Message {
    Message::Result {
        output: Output {
            value: Json::Number(n.to_string()),
            content: vec![],
        },
    }
}

fn response() -> CallOutcome {
    CallOutcome::Response(parse(br#"{"content":[]}"#).unwrap())
}

fn code(result: &ExecutionResult) -> Option<ErrorCode> {
    result.error.as_ref().map(|e| e.code)
}

fn states(result: &ExecutionResult) -> Vec<CallState> {
    result.calls.iter().map(|c| c.state).collect()
}

#[test]
fn eight_runs_crossed_keep_their_own_frames() {
    let mut rig = rig();
    for n in 1..=8 {
        rig.start(n, 100);
    }
    rig.start(9, 100);
    assert_eq!(rig.of(9).status, RunStatus::Rejected);
    assert_eq!(rig.started(), 8, "a ninth script does not start");
    for n in [3, 1, 8, 2, 7, 4, 6, 5] {
        rig.call(n, 0);
    }
    rig.inputs();
    for n in (1..=8).rev() {
        rig.reply(n, 0);
        // The reply reaches the Worker as the reply of that run and of no other.
        let got = rig.inputs();
        assert!(
            matches!(&got[..], [HostInput::ToolResult { run, call_id: 0, .. }] if *run == id(n)),
            "{got:?}"
        );
    }
    for n in [5, 2, 8, 1, 4, 7, 3, 6] {
        rig.complete(n);
    }
    for n in 1..=8 {
        let result = rig.of(n);
        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.cleanup, Cleanup::Deferred);
        let output = result.output.as_ref().unwrap();
        assert_eq!(output.value, Json::Number(n.to_string()));
        assert_eq!(states(result), [CallState::ResponseReceived]);
    }
    assert!(rig.closed_for().is_empty());
}

#[test]
fn a_run_id_is_used_once_and_late_commands_reach_nothing() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.call(1, 0);
    rig.reply(1, 0);
    rig.complete(1);
    let written = rig.world.borrow().written.len();
    rig.reply(1, 0);
    rig.cancel(1);
    rig.command(Command::ToolResult {
        run_id: id(9),
        call_id: 0,
        outcome: response(),
    });
    assert_eq!(rig.world.borrow().written.len(), written);
    assert_eq!(rig.results().len(), 1);
    rig.start(1, 100);
    assert_eq!(rig.started(), 1);
    assert_eq!(rig.results()[1].status, RunStatus::Rejected);
    assert!(rig.closed_for().is_empty());
}

/// The core makes a new ID for every run, so an open one that comes again is its bug: caught in a debug build instead of
/// leaving the Gateway to wait for a `started`.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "open run ID")]
fn an_open_run_id_that_comes_again_is_a_bug_of_the_core() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(1, 100);
}

/// `starting` writes `started`: a ninth run gets only the result.
#[test]
fn the_core_is_not_asked_to_start_a_run_that_cannot_start() {
    let mut rig = rig();
    for n in 1..=8 {
        rig.start(n, 100);
    }
    rig.start(9, 100);
    let asked = |n| {
        let starting = rig.core.events.iter();
        starting.filter(|e| **e == Event::Starting(id(n))).count()
    };
    assert_eq!((asked(1), asked(9)), (1, 0));
    assert_eq!(rig.results().len(), 1);
    assert_eq!(rig.of(9).status, RunStatus::Rejected);
    assert_eq!(code(rig.of(9)), Some(ErrorCode::VerificationFailed));
}

#[test]
fn a_frame_without_an_open_run_ends_the_worker() {
    // A run never opened, and a run that has sent its Closed.
    for forged in [id(9), id(3)] {
        let mut rig = rig();
        rig.start(1, 100);
        rig.start(3, 100);
        rig.complete(3);
        rig.start(2, 100);
        rig.call(1, 0);
        rig.forge(forged, 2, Message::Closed { reusable: true });
        assert!(rig.shared.ended());
        assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
        for n in [1, 2] {
            assert_eq!(rig.of(n).status, RunStatus::Failed);
            assert_eq!(code(rig.of(n)), Some(ErrorCode::WorkerTerminated));
        }
        assert_eq!(states(rig.of(1)), [CallState::OutcomeUnknown]);
        assert_eq!(rig.of(3).status, RunStatus::Completed);
    }
}

#[test]
fn a_violation_of_one_run_fails_it_as_unverified() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.forge(id(1), 7, tool_call(0, "echo"));
    assert!(rig.shared.ended());
    assert_eq!(code(rig.of(1)), Some(ErrorCode::VerificationFailed));
    assert_eq!(code(rig.of(2)), Some(ErrorCode::WorkerTerminated));
    // The Worker is not waited for after a violation.
    let world = rig.world.clone();
    rig.shared.collect();
    assert_eq!(world.borrow().input_closed, 0);
    assert_eq!(world.borrow().terminated, 1);
}

#[test]
fn a_deadline_stops_only_its_own_run() {
    let mut rig = rig();
    rig.start(1, 5);
    for n in 2..=8 {
        rig.start(n, 100);
    }
    rig.call(1, 0);
    rig.at(5 * SECOND - Duration::from_millis(1));
    rig.inputs();
    assert!(rig.results().is_empty());
    rig.at(5 * SECOND);
    let got = rig.inputs();
    assert!(
        matches!(&got[..], [HostInput::Cancel { run, reason: CancelReason::Deadline }] if *run == id(1)),
        "{got:?}"
    );
    rig.say(1, Message::Closed { reusable: true });
    assert_eq!(rig.of(1).status, RunStatus::TimedOut);
    assert_eq!(states(rig.of(1)), [CallState::CancelRequested]);
    rig.at(10 * SECOND);
    assert_eq!(rig.results().len(), 1);
    for n in 2..=8 {
        rig.complete(n);
        assert_eq!(rig.of(n).status, RunStatus::Completed);
    }
    assert!(rig.closed_for().is_empty());
}

/// Input that keeps coming leaves the loop no idle tick, so every command and frame looks at the timers first.
#[test]
fn input_that_keeps_coming_does_not_hold_back_a_deadline() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 5);
    rig.start(3, 10);
    rig.call(1, 0);
    // The clock moves on, and nothing but input reaches the Worker.
    rig.world.borrow_mut().now = 5 * SECOND;
    rig.call(1, 1);
    let got = rig.inputs();
    assert!(
        matches!(&got[..], [HostInput::Cancel { run, .. }] if *run == id(2)),
        "a frame: {got:?}"
    );
    rig.world.borrow_mut().now = 10 * SECOND;
    rig.reply(1, 0);
    let got = rig.inputs();
    assert!(
        matches!(&got[..], [HostInput::Cancel { run, .. }, HostInput::ToolResult { .. }] if *run == id(3)),
        "a command: {got:?}"
    );
}

#[test]
fn a_cancel_stops_only_its_own_run() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.call(1, 0);
    rig.call(2, 0);
    rig.inputs();
    rig.cancel(1);
    rig.cancel(1);
    let got = rig.inputs();
    assert!(
        matches!(&got[..], [HostInput::Cancel { run, .. }] if *run == id(1)),
        "{got:?}"
    );
    // A call that crossed the Cancel and a late reply change nothing.
    rig.forge(id(1), 1, tool_call(1, "echo"));
    rig.reply(1, 0);
    assert!(rig.inputs().is_empty());
    assert!(!rig.core.events.contains(&Event::Call(id(1), 1)));
    rig.forge(id(1), 2, Message::Closed { reusable: true });
    assert_eq!(rig.of(1).status, RunStatus::Cancelled);
    assert_eq!(states(rig.of(1)), [CallState::CancelRequested]);
    rig.reply(2, 0);
    rig.complete(2);
    assert_eq!(rig.of(2).status, RunStatus::Completed);
}

#[test]
fn no_closed_within_a_second_closes_the_worker_and_does_not_end_it() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.cancel(1);
    rig.at(Duration::from_millis(999));
    assert!(rig.results().is_empty() && rig.closed_for().is_empty());
    rig.at(SECOND);
    assert_eq!(rig.closed_for(), [ClosingReason::Unresponsive]);
    assert!(rig.closing_first());
    assert_eq!(rig.of(1).status, RunStatus::Cancelled);
    assert!(!rig.shared.ended());
    rig.start(3, 100);
    assert_eq!(rig.started(), 2, "a closing Worker starts nothing");
    assert_eq!(rig.results().len(), 1, "the run is given back");
    // The one late Closed of that script is allowed.
    rig.say(1, Message::Closed { reusable: true });
    assert!(!rig.shared.ended());
    rig.complete(2);
    assert_eq!(rig.of(2).status, RunStatus::Completed);
    assert!(rig.shared.ended());
}

#[test]
fn a_result_without_closed_is_answered_after_a_second() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    // The Worker's own watch: an Error for a script that is left running.
    let js_time = ErrorBody {
        code: ErrorCode::ResourceLimitExceeded,
        stage: Stage::Running,
        message: "js time".into(),
        limit: None,
    };
    rig.say(1, Message::Error(js_time.clone()));
    rig.say(2, result(2));
    rig.at(SECOND);
    assert_eq!(rig.closed_for(), [ClosingReason::Unresponsive]);
    assert_eq!(rig.of(1).error, Some(js_time));
    assert_eq!(rig.of(2).status, RunStatus::Failed, "no Closed, no success");
    assert!(rig.shared.ended());
}

#[test]
fn an_engine_flag_closes_the_worker_and_the_other_scripts_go_on() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.say(1, result(1));
    rig.say(1, Message::Closed { reusable: false });
    assert_eq!(rig.closed_for(), [ClosingReason::Engine]);
    assert_eq!(rig.of(1).status, RunStatus::Completed);
    rig.start(3, 100);
    assert_eq!(rig.started(), 2);
    assert!(!rig.shared.ended());
    rig.complete(2);
    assert_eq!(rig.of(2).status, RunStatus::Completed);
    assert!(rig.shared.ended());
}

#[test]
fn the_age_counts_from_ready() {
    let mut rig = rig_after(20 * SECOND);
    rig.start(1, 3600);
    rig.at(WORKER_AGE + 19 * SECOND);
    assert!(rig.closed_for().is_empty());
    rig.at(WORKER_AGE + 20 * SECOND);
    assert_eq!(rig.closed_for(), [ClosingReason::Age]);
}

#[test]
fn the_worker_takes_no_script_sixty_minutes_after_ready() {
    let mut rig = rig();
    // Scripts of one hour keep it busy up to its age.
    rig.start(1, 3600);
    rig.at(WORKER_AGE - 2 * SECOND);
    rig.start(2, 3600);
    assert!(rig.closed_for().is_empty());
    rig.at(WORKER_AGE);
    assert_eq!(rig.closed_for(), [ClosingReason::Age]);
    rig.start(3, 3600);
    assert_eq!(rig.started(), 2);
    // Run 1 reached its own hour with the age; run 2 goes on.
    rig.say(1, Message::Closed { reusable: true });
    assert_eq!(rig.of(1).status, RunStatus::TimedOut);
    rig.complete(2);
    assert_eq!(rig.of(2).status, RunStatus::Completed);
    assert!(rig.shared.ended());
}

#[test]
fn a_run_of_an_hour_ends_at_its_hour() {
    let mut rig = rig();
    rig.at(SECOND);
    rig.start(1, 3600);
    rig.inputs();
    rig.at(3600 * SECOND);
    assert!(rig.inputs().is_empty());
    rig.at(3601 * SECOND);
    assert!(matches!(
        rig.inputs()[..],
        [HostInput::Cancel {
            reason: CancelReason::Deadline,
            ..
        }]
    ));
    rig.say(1, Message::Closed { reusable: true });
    assert_eq!(rig.of(1).status, RunStatus::TimedOut);
}

#[test]
fn ten_minutes_without_a_script_end_the_worker() {
    let mut rig = rig();
    rig.at(WORKER_IDLE - SECOND);
    rig.start(1, 100);
    rig.at(WORKER_IDLE + SECOND);
    rig.complete(1);
    rig.at(2 * WORKER_IDLE);
    assert!(rig.closed_for().is_empty(), "idle counts from the last run");
    rig.at(2 * WORKER_IDLE + SECOND);
    assert_eq!(rig.closed_for(), [ClosingReason::Idle]);
    assert!(rig.shared.ended());
    let world = rig.world.clone();
    let report = rig.shared.collect();
    assert_eq!(report.cleanup, Cleanup::Verified);
    assert_eq!(
        world.borrow().input_closed,
        1,
        "it exits on the end of its input"
    );
    assert_eq!(world.borrow().terminated, 1);
}

#[test]
fn half_of_the_cpu_limit_closes_the_worker() {
    let limit = Policy::SHARED.cpu_limit().unwrap();
    assert_eq!(limit, 240 * SECOND);
    let mut rig = rig();
    rig.start(1, 100);
    rig.world.borrow_mut().seen.user_time = Some(limit / 2 - Duration::from_millis(1));
    rig.at(SECOND);
    assert!(rig.closed_for().is_empty());
    rig.world.borrow_mut().seen.user_time = Some(limit / 2);
    rig.at(2 * SECOND);
    assert_eq!(rig.closed_for(), [ClosingReason::Cpu]);
    assert!(!rig.shared.ended());
    rig.complete(1);
    assert_eq!(rig.of(1).status, RunStatus::Completed);
}

#[test]
fn a_worker_that_used_its_cpu_limit_says_so_for_its_open_runs() {
    for (used, limit_kind) in [(240, Some(LimitKind::CpuTime)), (239, None)] {
        let mut rig = rig();
        rig.start(1, 100);
        rig.start(2, 100);
        rig.cancel(2);
        rig.world.borrow_mut().seen.user_time = Some(used * SECOND);
        rig.shared.frame(Ok(None), &mut rig.core);
        let error = rig.of(1).error.as_ref().unwrap();
        assert_eq!(error.limit.map(|l| l.kind), limit_kind);
        assert_eq!(rig.of(1).status, RunStatus::Failed);
        // A stop that was recorded keeps its own outcome.
        assert_eq!(rig.of(2).status, RunStatus::Cancelled);
        assert_eq!(rig.of(2).error, None);
    }
}

#[test]
fn a_changed_drive_set_ends_the_worker_at_once() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.call(1, 0);
    rig.say(2, result(2));
    rig.world.borrow_mut().seen.drives_changed = true;
    let written = rig.world.borrow().written.len();
    rig.at(SECOND);
    assert!(rig.shared.ended());
    assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
    assert!(rig.closing_first());
    for n in [1, 2] {
        assert_eq!(rig.of(n).status, RunStatus::Failed);
        assert_eq!(code(rig.of(n)), Some(ErrorCode::VerificationFailed));
    }
    assert_eq!(states(rig.of(1)), [CallState::OutcomeUnknown]);
    assert_eq!(
        rig.world.borrow().written.len(),
        written,
        "nothing more is sent"
    );
    // The Worker is ended at once: its exit on the end of its input is not waited for.
    let world = rig.world.clone();
    rig.shared.collect();
    assert_eq!(world.borrow().input_closed, 0);
    assert_eq!(world.borrow().terminated, 1);
}

#[test]
fn the_end_of_the_worker_gives_every_run_one_result() {
    for read in [Ok(None), Err(codemode_protocol::WireError::Truncated)] {
        let mut rig = rig();
        for n in 1..=8 {
            rig.start(n, 100);
            rig.call(n, 0);
        }
        rig.cancel(8);
        let written = rig.world.borrow().written.len();
        rig.shared.frame(read.clone(), &mut rig.core);
        rig.shared.frame(read, &mut rig.core);
        rig.reply(1, 0);
        assert!(rig.shared.ended());
        assert_eq!(rig.results().len(), 8);
        for n in 1..=7 {
            assert_eq!(code(rig.of(n)), Some(ErrorCode::WorkerTerminated));
            assert_eq!(
                rig.of(n).error.as_ref().unwrap().message,
                "the shared Worker ended"
            );
            assert_eq!(states(rig.of(n)), [CallState::OutcomeUnknown]);
        }
        assert_eq!(states(rig.of(8)), [CallState::CancelRequested]);
        assert_eq!(
            rig.world.borrow().written.len(),
            written,
            "nothing is retried"
        );
    }
}

/// The run at the hard memory ceiling: the Worker says js_heap for it and exits (S5).
#[test]
fn the_run_that_ended_the_worker_keeps_its_own_error() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    let heap = ErrorBody {
        code: ErrorCode::ResourceLimitExceeded,
        stage: Stage::Running,
        message: "js heap".into(),
        limit: Some(Limit {
            kind: LimitKind::JsHeap,
            observed: 96 << 20,
        }),
    };
    rig.say(1, Message::Error(heap.clone()));
    rig.shared.frame(Ok(None), &mut rig.core);
    assert_eq!(rig.of(1).error, Some(heap));
    assert_eq!(code(rig.of(2)), Some(ErrorCode::WorkerTerminated));
}

#[test]
fn a_stop_ends_the_worker_without_cancel_frames() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.call(1, 0);
    rig.inputs();
    rig.command(Command::Stop {
        reason: CancelReason::Shutdown,
    });
    assert!(rig.shared.ended());
    assert!(rig.inputs().is_empty());
    assert!(rig.closed_for().is_empty());
    assert_eq!(rig.of(1).status, RunStatus::Cancelled);
    assert_eq!(states(rig.of(1)), [CallState::OutcomeUnknown]);
}

#[test]
fn a_stop_for_a_violation_announces_closing_and_fails_the_runs() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.command(Command::Stop {
        reason: CancelReason::Violation,
    });
    assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
    assert!(rig.closing_first());
    assert_eq!(rig.of(1).status, RunStatus::Failed);
    assert_eq!(code(rig.of(1)), Some(ErrorCode::VerificationFailed));
}

/// relay-v3 reading 7: every started run without a result fails, also one already cancelled.
#[test]
fn a_stop_for_a_violation_also_fails_a_cancelled_run() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.cancel(1);
    rig.command(Command::Stop {
        reason: CancelReason::Violation,
    });
    assert_eq!(rig.of(1).status, RunStatus::Failed);
    assert_eq!(code(rig.of(1)), Some(ErrorCode::VerificationFailed));
}

#[test]
fn a_console_signal_stops_the_worker() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.world.borrow_mut().signalled = true;
    rig.at(SECOND);
    assert!(rig.shared.ended());
    assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
    assert_eq!(rig.of(1).status, RunStatus::Cancelled);
}

#[test]
fn the_worker_has_a_hard_stop_from_its_start() {
    assert_eq!(WORKER_LIFE, 7260 * SECOND);
    let mut rig = rig();
    assert_eq!(rig.world.borrow().served, Some(WORKER_LIFE));
    rig.start(1, 3600);
    rig.at(WORKER_LIFE);
    assert!(rig.shared.ended());
    assert_eq!(rig.of(1).status, RunStatus::Failed);
    // The backend's own stop gets what is left of the life after the preparation.
    let rig = rig_after(20 * SECOND);
    assert_eq!(rig.world.borrow().served, Some(WORKER_LIFE - 20 * SECOND));
}

#[test]
fn a_failed_write_is_the_end_of_the_worker() {
    let mut rig = rig();
    rig.world.borrow_mut().write_fails = true;
    rig.start(1, 100);
    assert!(rig.shared.ended());
    assert_eq!(code(rig.of(1)), Some(ErrorCode::WorkerTerminated));
}

#[test]
fn nothing_starts_while_the_check_before_start_fails() {
    // The core's own judgement (a blocking lock): only this run is refused.
    let mut rig = rig();
    rig.core.refuse_start = Some(ErrorBody {
        code: ErrorCode::CleanupFailed,
        stage: Stage::Ready,
        message: "locked".into(),
        limit: None,
    });
    rig.start(1, 100);
    assert_eq!(rig.of(1).status, RunStatus::Rejected);
    assert_eq!(code(rig.of(1)), Some(ErrorCode::CleanupFailed));
    assert_eq!((rig.started(), rig.shared.ended()), (0, false));
    rig.core.refuse_start = None;
    rig.start(2, 100);
    assert_eq!(rig.started(), 1);

    // The Job could not be read: this Worker's own fault, so it closes and the run is given back.
    let mut rig = self::rig();
    rig.start(2, 100);
    rig.world.borrow_mut().seen.intact = None;
    rig.start(1, 100);
    assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
    assert!(rig.results().is_empty() && !rig.shared.ended());
    assert!(!rig.core.events.contains(&Event::Starting(id(1))));
    assert_eq!(rig.started(), 1);

    // A changed drive set ends the Worker; the run is given back.
    let mut rig = self::rig();
    rig.world.borrow_mut().seen.drives_changed = true;
    rig.start(1, 100);
    assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
    assert!(rig.shared.ended() && rig.results().is_empty());
    assert!(!rig.core.events.contains(&Event::Starting(id(1))));
    assert_eq!(rig.started(), 0);
}

#[test]
fn a_process_gone_at_a_start_still_lets_the_written_frames_be_read() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.say(1, result(1));
    rig.world.borrow_mut().seen.intact = Some(false);
    rig.start(3, 100);
    assert_eq!(rig.closed_for(), [ClosingReason::Failed]);
    assert_eq!(rig.started(), 2);
    rig.say(1, Message::Closed { reusable: true });
    assert_eq!(rig.of(1).status, RunStatus::Completed);
    // No end of output follows: the Worker is ended a second later.
    rig.at(SECOND);
    assert!(rig.shared.ended());
    assert_eq!(code(rig.of(2)), Some(ErrorCode::WorkerTerminated));
    assert_eq!(rig.results().len(), 2);
}

/// Between Starts the Worker's end shows in the Job before, or without, the end of its output.
#[test]
fn the_watch_sees_a_worker_that_is_gone() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.world.borrow_mut().seen.intact = Some(false);
    rig.at(SECOND);
    assert!(!rig.shared.ended(), "frames it wrote are still to be read");
    rig.at(2 * SECOND);
    assert!(rig.shared.ended());
    assert_eq!(code(rig.of(1)), Some(ErrorCode::WorkerTerminated));
}

#[test]
#[should_panic(expected = "collect before the end")]
fn a_worker_with_open_runs_is_not_collected() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.shared.collect();
}

#[test]
fn a_full_bridge_ends_only_its_run() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.start(2, 100);
    rig.call(1, 0);
    rig.call(2, 0);
    rig.inputs();
    rig.call(1, 1);
    let half = limits::MAX_BRIDGE / 2;
    let big = format!(
        r#"{{"content":[{{"type":"text","text":"{}"}}]}}"#,
        "x".repeat(half)
    );
    for call_id in [0, 1] {
        rig.command(Command::ToolResult {
            run_id: id(1),
            call_id,
            outcome: CallOutcome::Response(parse(big.as_bytes()).unwrap()),
        });
    }
    let got = rig.inputs().split_off(1);
    assert!(
        matches!(&got[..], [HostInput::Cancel { run, .. }] if *run == id(1)),
        "{got:?}"
    );
    rig.say(1, Message::Closed { reusable: true });
    assert_eq!(rig.of(1).status, RunStatus::Failed);
    let limit = rig.of(1).error.as_ref().unwrap().limit.unwrap();
    assert_eq!(limit.kind, LimitKind::BridgeBytes);
    rig.reply(2, 0);
    rig.complete(2);
    assert_eq!(rig.of(2).status, RunStatus::Completed);
    assert!(rig.closed_for().is_empty());
}

#[test]
fn an_unauthorized_call_is_answered_and_not_forwarded() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.say(1, tool_call(0, "denied"));
    let got = rig.inputs();
    assert!(
        matches!(&got[..], [HostInput::ToolResult { outcome: CallOutcome::NotDispatched(e), .. }]
            if e.code == ErrorCode::AuthorizationDenied),
        "{got:?}"
    );
    assert!(!rig.core.events.contains(&Event::Call(id(1), 0)));
    rig.complete(1);
    assert_eq!(states(rig.of(1)), [CallState::NotDispatched]);
}

#[test]
fn a_start_that_fails_ends_the_worker() {
    // The output closes before a Hello.
    let ((sandbox, worker), output, world) = spawned(Policy::SHARED);
    drop(output);
    let Err((error, report)) = SharedWorker::open(sandbox, worker) else {
        panic!("opened without a Hello");
    };
    assert_eq!(error.code, ErrorCode::WorkerTerminated);
    assert_eq!(report.cleanup, Cleanup::Verified);
    assert_eq!(world.borrow().terminated, 1);

    // A one-run policy has a total output cap and 128 MiB: not for several scripts.
    let ((sandbox, worker), _output, _) = spawned(Policy::P0);
    let Err((error, _)) = SharedWorker::open(sandbox, worker) else {
        panic!("opened a one-run Worker");
    };
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[test]
fn the_one_run_paths_refuse_a_shared_worker() {
    let ((mut sandbox, mut worker), output, _) = spawned(Policy::SHARED);
    output.send(hello_frame()).unwrap();
    let mut frames = sandbox.worker_output(&mut worker).unwrap();
    let mut session = HostSession::new(worker_id(), Profile::P0);
    let hello = frames.read_frame().unwrap().unwrap();
    session
        .receive(decode(&hello, Side::Worker).unwrap())
        .unwrap();
    let payload = || codemode_protocol::Payload::Javascript {
        code: "1".into(),
        input: Json::Null,
    };
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let refused = sandbox.run(ready, &mut session, payload());
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidRequest);
    let ready = sandbox.verify_ready(&mut worker).unwrap();
    let refused = sandbox.run_bridged(ready, &mut session, payload(), &mut frames, &mut NoTools);
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidRequest);
}

struct NoTools;

impl Broker for NoTools {
    const FORWARDS: bool = false;
    fn authorize(&self, _: &str, _: &str) -> bool {
        false
    }
    fn dispatch(&mut self, _: &str, _: &str, _: &Json, _: Duration) -> Option<CallOutcome> {
        None
    }
}

/// A core for [`SharedWorker::serve`]: its fake Worker answers each Start through the output pipe.
struct Served {
    record: Record,
    output: Option<Sender<Vec<u8>>>,
    worker: WorkerRuns,
    commands: Option<Commands>,
    /// The core drops its commands at the first result.
    leaves: bool,
    chunks: Arc<AtomicUsize>,
    /// Chunks read while the first call was still being handled.
    read_during_call: Option<usize>,
}

impl Served {
    fn push(&mut self, run_id: &RunId, message: Message) {
        let start = encode(
            &Envelope {
                run_id: run_id.clone(),
                seq: 0,
                message: Message::Start {
                    profile: codemode_protocol::ProfileId::P0,
                    payload: codemode_protocol::Payload::Javascript {
                        code: "1".into(),
                        input: Json::Null,
                    },
                },
            },
            Side::Host,
        )
        .unwrap();
        // Refused for every push after a run's first, which is what one Start means.
        let _ = self.worker.receive(&start);
        let body = self.worker.send(run_id, message).unwrap();
        let mut framed = Vec::new();
        write_frame(&mut framed, &body, limits::MAX_FRAME).unwrap();
        self.output.as_ref().unwrap().send(framed).unwrap();
    }
}

impl Core for Served {
    fn authorize(&self, server_id: &str, tool_id: &str) -> bool {
        self.record.authorize(server_id, tool_id)
    }
    fn starting(&mut self, run_id: &RunId) -> Result<(), ErrorBody> {
        if *run_id == id(3) {
            for call_id in 0..3 {
                self.push(run_id, tool_call(call_id, "echo"));
            }
        } else if *run_id == id(1) {
            self.push(run_id, result(1));
            self.push(run_id, Message::Closed { reusable: true });
        } else {
            // The second run sees the Worker's output end instead.
            self.output = None;
        }
        self.record.starting(run_id)
    }
    fn tool_call(&mut self, _: &RunId, _: u32, _: &str, _: &str, _: &Json) {
        if self.read_during_call.is_none() {
            // Long enough for a reader that does not wait to take the other frames.
            std::thread::sleep(Duration::from_millis(100));
            self.read_during_call = Some(self.chunks.load(Ordering::SeqCst));
            self.commands = None;
        }
    }
    fn result(&mut self, result: ExecutionResult) {
        self.record.result(result);
        if self.leaves {
            self.commands = None;
        }
    }
    fn closing(&mut self, reason: ClosingReason) {
        self.record.closing(reason);
    }
}

fn served(runs: &[u8]) -> (Served, Rc<RefCell<World>>) {
    let ((sandbox, worker), output, world) = spawned(Policy::SHARED);
    output.send(hello_frame()).unwrap();
    let (commands, inbox) = inbox();
    let Ok(shared) = SharedWorker::open(sandbox, worker) else {
        panic!("the shared Worker did not open");
    };
    for n in runs {
        assert!(commands.send(Command::Run {
            run_id: id(*n),
            code: "1".into(),
            input: Json::Null,
            timeout: 100 * SECOND,
        }));
    }
    let mut core = Served {
        record: Record::default(),
        output: Some(output),
        worker: WorkerRuns::default(),
        commands: Some(commands),
        // With a second run only the Worker's own end finishes the supervision.
        leaves: !runs.contains(&2),
        chunks: world.borrow().chunks.clone(),
        read_during_call: None,
    };
    let report = shared.serve(inbox, &mut core);
    assert_eq!(report.cleanup, Cleanup::Verified);
    (core, world)
}

#[test]
fn serve_reads_the_worker_and_reaps_it_when_the_output_ends() {
    let (core, world) = served(&[1, 2]);
    let results: Vec<(RunId, RunStatus)> = core
        .record
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Result(r) => Some((r.run_id.clone(), r.status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [(id(1), RunStatus::Completed), (id(2), RunStatus::Failed)]
    );
    assert_eq!(world.borrow().terminated, 1);
}

#[test]
fn a_core_that_drops_its_commands_stops_the_worker() {
    let (core, world) = served(&[1]);
    assert!(core.record.events.contains(&Event::Starting(id(1))));
    assert_eq!(world.borrow().terminated, 1);
    assert_eq!(world.borrow().input_closed, 1);
}

/// Unread output stays in the backend's bounded queue: the reader takes the next frame only after the last one.
#[test]
fn serve_takes_one_frame_at_a_time() {
    let (core, _) = served(&[3]);
    // The Hello and the first call; the reader holds no second call.
    assert_eq!(core.read_during_call, Some(2));
}

/// The 1 MiB of a one-run Worker's output is per run here: the reader of a shared Worker has no total.
#[test]
fn the_output_of_a_shared_worker_has_no_total_cap() {
    let ((mut sandbox, mut worker), output, _) = spawned(Policy::SHARED);
    let mut framed = Vec::new();
    write_frame(&mut framed, &vec![b'1'; 600 * 1024], limits::MAX_FRAME).unwrap();
    for _ in 0..3 {
        output.send(framed.clone()).unwrap();
    }
    let mut frames = sandbox.worker_output(&mut worker).unwrap();
    for _ in 0..3 {
        assert!(frames.read_frame().unwrap().is_some());
    }
}

#[test]
fn a_diagnostic_overrun_or_a_refused_frame_ends_the_worker() {
    let mut rig = rig();
    rig.start(1, 100);
    rig.world.borrow_mut().output_limit = Some(Limit {
        kind: LimitKind::WorkerStderrBytes,
        observed: 2 << 20,
    });
    rig.at(SECOND);
    assert!(rig.shared.ended());
    assert_eq!(code(rig.of(1)), Some(ErrorCode::WorkerTerminated));

    let mut rig = self::rig();
    rig.start(1, 100);
    let refused = Err(codemode_protocol::WireError::FrameTooLarge);
    rig.shared.frame(refused, &mut rig.core);
    assert!(rig.shared.ended());
    assert_eq!(code(rig.of(1)), Some(ErrorCode::WorkerTerminated));
    let world = rig.world.clone();
    rig.shared.collect();
    assert_eq!(world.borrow().input_closed, 0);
}

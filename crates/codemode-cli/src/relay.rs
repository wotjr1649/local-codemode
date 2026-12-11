//! `codemode relay` (m2-run-code spec R1–R3, R10): one `run_code` run for the Gateway over stdin and stdout. The core
//! sends `hello`, reads one `run` and validates it before any latch, probe, prepare or spawn call; a listed fixture
//! then takes the shared run path of `run_code` with the relay broker, and `result` is the last frame.

use std::cell::{Cell, RefCell};
use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{
    CallOutcome, CancelReason, Cleanup, ErrorBody, ErrorCode, ExecutionResult, FrameReader,
    HostSession, Json, Limit, LimitKind, PROTOCOL_VERSION, Profile, RunStatus, Stage, WireError,
    limits, outcome_from, parse, write_frame,
};
use codemode_sandbox::windows::{
    WindowsBackend, control, hex, new_run_id, observe_process, process_state, redact_io, sha256,
};
use codemode_sandbox::{Backend, Broker};

use crate::doctor::{obj, text};
use crate::latch::{self, Store};
use crate::run_code::{Steps, admitted, body, launch, result_json};

pub const RELAY_VERSION: u32 = 1;
/// One relay frame, and each direction's total per run (spec R2).
const MAX_FRAME: u32 = 1024 * 1024 + 64 * 1024;
const MAX_TOTAL: u64 = 3 * 1024 * 1024;
const MAX_ANNOUNCED: usize = 64;
/// Code plus serialized input (spec R3).
const MAX_REQUEST: usize = 1024 * 1024;
/// How often a wait for a tool_result looks for a console signal.
const CONSOLE_POLL: Duration = Duration::from_millis(100);

/// The reviewed fixtures the relay runs (spec R1): SHA-256 of the fixture text as stored in Git (LF line endings).
/// Changing a fixture or this list changes the core image and needs the regate.
pub const RELAY_FIXTURES: [(&str, &str); 7] = [
    (
        "g-echo",
        "48633a7e36da82e89c48f6b00b8cfc03b75a568f8687e6681b5c5fe5e617b570",
    ),
    (
        "g-blocks",
        "d55d35ad06e555513f290779e609d6aff063fa1007b018b9d664c3d6736fb388",
    ),
    (
        "g-deny",
        "6f9dc1386d889ea1d448f947dd5ec9629457a9cab8bf47c910aab0c94ba5348e",
    ),
    (
        "g-errors",
        "54bde809bf226a177bffaba4f5acdad531416499a378e3645b41ab008f0fe448",
    ),
    (
        "g-discover",
        "d02ce9a80873017d4eab499ebd920e6891a08bf3a1973fb0f731319b0cf575a4",
    ),
    (
        "g-slow",
        "af1c6774de6fdf01dc6b86dafc059efa2cb765172fcecc21513fa0d277c2b713",
    ),
    (
        "throw",
        "92e1230547fd04ad9ebe963404dac2dd7ec3bd75e0b5e12552c67e2dee94c988",
    ),
];

pub fn run() -> ExitCode {
    let Ok(run_id) = new_run_id() else {
        return ExitCode::FAILURE;
    };
    let pid = std::process::id();
    let identity = observe_process(pid)
        .and_then(|own| own.ok_or_else(|| io::Error::other("own process not found")))
        .and_then(|own| process_state(&own))
        .map(|(created, _)| (pid, created));
    let shared = Arc::new(Shared::new(control::signalled, control::request_cancel));
    let seams = Seams {
        admit: admitted,
        backend: WindowsBackend::new,
        store: latch::Dir::runs(),
        identity,
    };
    let session = HostSession::new(run_id, Profile::P0);
    match serve(io::stdin(), io::stdout(), session, shared, seams) {
        Some(r) if r.status == RunStatus::Completed && r.cleanup == Cleanup::Verified => {
            ExitCode::SUCCESS
        }
        _ => ExitCode::FAILURE,
    }
}

/// The seams of one relay run: the latch check, the backend (the `execute_on` seam of `run_code`), the run lock's
/// store and the writing core's identity (process ID, creation time).
struct Seams<A, F, S> {
    admit: A,
    backend: F,
    store: io::Result<S>,
    identity: io::Result<(u32, u64)>,
}

/// One relay run over input and out (spec R3). None when no `run` arrived: the relay closed first, which the
/// Gateway handles as a pre-run fault.
fn serve<B: Backend, S: Store>(
    input: impl Read + Send + 'static,
    out: impl Write,
    mut session: HostSession,
    shared: Arc<Shared>,
    seams: Seams<impl FnOnce(&mut HostSession) -> bool, impl FnOnce() -> B, S>,
) -> Option<ExecutionResult> {
    let out = Rc::new(RefCell::new(Out { w: out, written: 0 }));
    let hello = obj(vec![
        ("type", text("hello")),
        ("relay_version", num(RELAY_VERSION)),
        ("ipc_version", num(PROTOCOL_VERSION)),
    ]);
    out.borrow_mut().send(&hello, false).ok()?;
    let mut frames = FrameReader::new(input, MAX_FRAME, MAX_TOTAL);
    let request = match frames.read_frame() {
        Ok(Some(bytes)) => validate(&bytes),
        Ok(None) | Err(WireError::Io(_) | WireError::Truncated) => return None,
        Err(e) => Err(form(&e.to_string())),
    };
    let validated = Instant::now();
    let cleanup = match request {
        Err(error) => {
            session.fail(error);
            Cleanup::Unknown
        }
        Ok(request) => {
            let reader = shared.clone();
            let started = thread::Builder::new()
                .name("relay".to_owned())
                .spawn(move || read_gateway(frames, &reader));
            let mut steps = Relay {
                shared: shared.clone(),
                out: out.clone(),
                store: seams.store,
                identity: seams.identity,
                validated,
                locked: false,
                run_id: session.run_id().as_str().to_owned(),
            };
            if started.is_err() {
                session.fail(body(
                    ErrorCode::RuntimeError,
                    Stage::Validated,
                    "relay reader unavailable",
                ));
                Cleanup::Unknown
            } else if let Some(cause) = shared.cause() {
                stopped(&mut session, cause, Stage::Validated, validated.elapsed());
                Cleanup::Unknown
            } else {
                let shared_cause = shared.clone();
                let broker = RelayBroker {
                    announced: request.announced,
                    out: out.clone(),
                    shared,
                    seen: Cell::new(0),
                };
                let input = request.input.unwrap_or(Json::Null);
                let cleanup = launch(
                    &mut session,
                    request.code,
                    input,
                    broker,
                    seams.admit,
                    seams.backend,
                    &mut steps,
                );
                // Spec R3, R10: the relay stays active until the result, so a cause recorded during Cancel grace,
                // termination or inspection still decides the verdict, and a violation overrides an earlier cause.
                if let Some(cause) = shared_cause.cause() {
                    session.stopped(cause);
                }
                cleanup
            }
        }
    };
    let result = session.finish(cleanup);
    let frame = obj(vec![
        ("type", text("result")),
        ("execution", result_json(&result)),
    ]);
    // A failed write is ignored: the relay is gone (relay_eof), and the Gateway sees the core exit.
    let _ = out.borrow_mut().send(&frame, true);
    Some(result)
}

fn num(n: impl ToString) -> Json {
    Json::Number(n.to_string())
}

/// A valid `run`.
#[derive(Debug)]
struct Request {
    code: String,
    input: Option<Json>,
    announced: Vec<(String, String)>,
}

fn form(message: &str) -> ErrorBody {
    body(ErrorCode::VerificationFailed, Stage::Validated, message)
}

fn content(message: &str, limit: Option<Limit>) -> ErrorBody {
    ErrorBody {
        limit,
        ..body(ErrorCode::InvalidRequest, Stage::Validated, message)
    }
}

/// Spec R3: version and form refusals are VerificationFailed; the announced rules, the two code caps and the fixture
/// list, in that order, are InvalidRequest. Every refusal is at Validated, before any backend call.
fn validate(frame: &[u8]) -> Result<Request, ErrorBody> {
    let root = parse(frame).map_err(|_| form("run is not strict JSON"))?;
    let Json::Object(pairs) = &root else {
        return Err(form("run form"));
    };
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    let known = ["type", "relay_version", "code", "input", "announced"];
    if pairs.iter().any(|(k, _)| !known.contains(&k.as_str())) || get("type") != Some(&text("run"))
    {
        return Err(form("run form"));
    }
    if get("relay_version") != Some(&num(RELAY_VERSION)) {
        return Err(form("relay_version"));
    }
    let (Some(Json::String(code)), Some(Json::Array(entries))) = (get("code"), get("announced"))
    else {
        return Err(form("run form"));
    };
    let mut announced: Vec<(String, String)> = Vec::new();
    for entry in entries {
        let pair = match entry {
            Json::Object(p) if p.len() == 2 => {
                let id = |key: &str| match p.iter().find(|(k, _)| k == key) {
                    Some((_, Json::String(id))) => Some(id.clone()),
                    _ => None,
                };
                id("server_id").zip(id("tool_id"))
            }
            _ => None,
        };
        let Some(pair) = pair else {
            return Err(form("announced form"));
        };
        if announced.contains(&pair) {
            return Err(content("announced pair repeated", None));
        }
        announced.push(pair);
    }
    let ipc_id = |id: &str| {
        (1..=limits::MAX_MCP_ID).contains(&id.len()) && !id.chars().any(char::is_control)
    };
    if announced.len() > MAX_ANNOUNCED {
        return Err(content("announced over 64 pairs", None));
    }
    if announced.iter().any(|(s, t)| !ipc_id(s) || !ipc_id(t)) {
        return Err(content("announced ID", None));
    }
    let bytes = |kind, observed: usize| {
        Some(Limit {
            kind,
            observed: observed as u64,
        })
    };
    if code.len() > limits::MAX_CODE {
        let limit = bytes(LimitKind::CodeBytes, code.len());
        return Err(content("code over 64 KiB", limit));
    }
    let input = get("input").cloned();
    let input_len = match &input {
        Some(input) => input.to_bytes().map_err(|_| form("input"))?.len(),
        None => 0,
    };
    if code.len() + input_len > MAX_REQUEST {
        let limit = bytes(LimitKind::RequestBytes, code.len() + input_len);
        return Err(content("code and input over 1 MiB", limit));
    }
    if !listed(code) {
        return Err(content("code is not a reviewed fixture", None));
    }
    Ok(Request {
        code: code.clone(),
        input,
        announced,
    })
}

/// The received code bytes, unchanged, hash to a listed fixture (spec R1; the core never normalizes code).
fn listed(code: &str) -> bool {
    sha256(code.as_bytes()).is_ok_and(|hash| {
        let hash = hex(&hash);
        RELAY_FIXTURES.iter().any(|(_, listed)| *listed == hash)
    })
}

/// The core's stdout: relay frames only, within the frame and direction caps (spec R2). Room for the last `result`
/// frame is kept, so a run whose tool calls used the direction can still report.
struct Out<W> {
    w: W,
    written: u64,
}

impl<W: Write> Out<W> {
    /// Err is the stop cause the failed write stands for.
    fn send(&mut self, frame: &Json, last: bool) -> Result<(), CancelReason> {
        let bytes = frame.to_bytes().map_err(|_| CancelReason::Violation)?;
        let cost = 4 + bytes.len() as u64;
        let room = match last {
            true => MAX_TOTAL,
            false => MAX_TOTAL - 4 - u64::from(MAX_FRAME),
        };
        if bytes.len() > MAX_FRAME as usize || self.written + cost > room {
            return Err(CancelReason::Violation);
        }
        // A write failure is relay_eof, whose Worker Cancel reason is shutdown (spec R10).
        write_frame(&mut self.w, &bytes, MAX_FRAME)
            .and_then(|()| self.w.flush().map_err(|e| WireError::Io(e.kind())))
            .map_err(|_| CancelReason::Shutdown)?;
        self.written += cost;
        Ok(())
    }
}

/// What the relay reader thread shares with the run (spec R10): the typed stop cause and the one call in flight.
struct Shared {
    slot: Mutex<Slot>,
    changed: Condvar,
    /// A console signal arrived (`control::signalled`); a seam for tests.
    console: fn() -> bool,
    /// Wakes blocked waits and refuses new phases (`control::request_cancel`); a seam for tests.
    wake: fn(),
}

#[derive(Default)]
struct Slot {
    cause: Option<CancelReason>,
    awaiting: Option<u32>,
    /// The forwarded call a stop abandoned: its one late tool_result is discarded, not a violation.
    abandoned: Option<u32>,
    reply: Option<CallOutcome>,
    cancelled: bool,
}

impl Shared {
    fn new(console: fn() -> bool, wake: fn()) -> Self {
        Self {
            slot: Mutex::new(Slot::default()),
            changed: Condvar::new(),
            console,
            wake,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a cause by the R10 precedence: a violation overrides; otherwise the first cause, relay or console,
    /// wins (a console signal that came first leaves the slot empty and keeps its own path). Then asks the run to
    /// stop. relay_eof is recorded as shutdown, its Worker Cancel reason and status.
    fn stop(&self, cause: CancelReason) {
        {
            let mut slot = self.lock();
            if cause == CancelReason::Violation || (slot.cause.is_none() && !(self.console)()) {
                slot.cause = Some(cause);
            }
        }
        self.changed.notify_all();
        (self.wake)();
    }

    fn cause(&self) -> Option<CancelReason> {
        self.lock().cause
    }

    /// Set before the tool_call frame is written, so a prompt tool_result is never unexpected.
    fn expect(&self, call_id: u32) {
        let mut slot = self.lock();
        slot.awaiting = Some(call_id);
        slot.reply = None;
    }

    /// The expected call's outcome; None when the remaining run time passes or a stop (relay cause or console signal)
    /// comes first, which abandons the call.
    fn await_reply(&self, remaining: Duration) -> Option<CallOutcome> {
        let deadline = Instant::now() + remaining;
        let mut slot = self.lock();
        loop {
            if let Some(reply) = slot.reply.take() {
                slot.awaiting = None;
                return Some(reply);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if slot.cause.is_some() || left.is_zero() || (self.console)() {
                slot.abandoned = slot.awaiting.take();
                return None;
            }
            slot = self
                .changed
                .wait_timeout(slot, left.min(CONSOLE_POLL))
                .map_or_else(|e| e.into_inner().0, |(slot, _)| slot);
        }
    }

    /// A Gateway tool_result: the awaited call's reply, or the abandoned call's one late reply (discarded). Anything
    /// else is unexpected.
    fn deliver(&self, call_id: u32, outcome: CallOutcome) -> bool {
        {
            let mut slot = self.lock();
            if slot.awaiting == Some(call_id) && slot.reply.is_none() {
                slot.reply = Some(outcome);
            } else if slot.abandoned == Some(call_id) {
                slot.abandoned = None;
            } else {
                return false;
            }
        }
        self.changed.notify_all();
        true
    }

    /// `cancel` comes at most once.
    fn first_cancel(&self) -> bool {
        !std::mem::replace(&mut self.lock().cancelled, true)
    }
}

/// A Gateway frame after `run`.
enum Gateway {
    ToolResult(u32, CallOutcome),
    Cancel(CancelReason),
}

fn gateway_frame(bytes: &[u8]) -> Option<Gateway> {
    let root = parse(bytes).ok()?;
    let Json::Object(pairs) = &root else {
        return None;
    };
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    match get("type")? {
        Json::String(t) if t == "tool_result" && pairs.len() == 3 => {
            let call_id = match get("call_id")? {
                Json::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => n.parse().ok()?,
                _ => return None,
            };
            let outcome = outcome_from(get("outcome")?).ok()?;
            Some(Gateway::ToolResult(call_id, outcome))
        }
        Json::String(t) if t == "cancel" && pairs.len() == 2 => {
            let reason = match get("reason")? {
                Json::String(r) if r == "user" => CancelReason::User,
                Json::String(r) if r == "deadline" => CancelReason::Deadline,
                Json::String(r) if r == "shutdown" => CancelReason::Shutdown,
                Json::String(r) if r == "violation" => CancelReason::Violation,
                _ => return None,
            };
            Some(Gateway::Cancel(reason))
        }
        _ => None,
    }
}

/// The relay reader thread: every Gateway frame after `run`. It records a typed cause before asking the run to stop
/// (spec R10) and keeps reading, so frames after a violation are drained within the direction cap.
fn read_gateway(mut frames: FrameReader<impl Read>, shared: &Shared) {
    loop {
        let bytes = match frames.read_frame() {
            Ok(Some(bytes)) => bytes,
            Ok(None) | Err(WireError::Io(_) | WireError::Truncated) => {
                return shared.stop(CancelReason::Shutdown);
            }
            Err(_) => return shared.stop(CancelReason::Violation),
        };
        if !take(&bytes, shared) {
            shared.stop(CancelReason::Violation);
        }
    }
}

/// Whether one Gateway frame is expected; an expected cancel stops the run with its reason.
fn take(bytes: &[u8], shared: &Shared) -> bool {
    match gateway_frame(bytes) {
        Some(Gateway::ToolResult(call_id, outcome)) => shared.deliver(call_id, outcome),
        Some(Gateway::Cancel(reason)) => {
            shared.first_cancel() && {
                shared.stop(reason);
                true
            }
        }
        None => false,
    }
}

/// The relay broker (spec R3, R6): a pair outside `announced` is refused with no relay frame; an announced call is
/// forwarded as `tool_call` and waits for its `tool_result`.
struct RelayBroker<W> {
    announced: Vec<(String, String)>,
    out: Rc<RefCell<Out<W>>>,
    shared: Arc<Shared>,
    /// shortcut: Broker::dispatch carries no call_id, so it is counted here. `Sandbox::relay` authorizes each accepted
    /// ToolCall once in call_id order; pass the call_id instead if the trait gains it.
    seen: Cell<u32>,
}

impl<W: Write> Broker for RelayBroker<W> {
    const FORWARDS: bool = true;

    fn authorize(&self, server_id: &str, tool_id: &str) -> bool {
        self.seen.set(self.seen.get() + 1);
        self.announced
            .iter()
            .any(|(s, t)| s == server_id && t == tool_id)
    }

    fn dispatch(
        &mut self,
        server_id: &str,
        tool_id: &str,
        arguments: &Json,
        remaining: Duration,
    ) -> Option<CallOutcome> {
        let call_id = self.seen.get().checked_sub(1)?;
        self.shared.expect(call_id);
        let frame = obj(vec![
            ("type", text("tool_call")),
            ("call_id", num(call_id)),
            ("server_id", text(server_id)),
            ("tool_id", text(tool_id)),
            ("arguments", arguments.clone()),
        ]);
        if let Err(cause) = self.out.borrow_mut().send(&frame, false) {
            self.shared.stop(cause);
        }
        self.shared.await_reply(remaining)
    }

    fn stop_cause(&self) -> Option<CancelReason> {
        self.shared.cause()
    }
}

/// The relay's steps around Worker creation and Start: stop causes before Start, the run lock and `started`.
struct Relay<S, W> {
    shared: Arc<Shared>,
    out: Rc<RefCell<Out<W>>>,
    store: io::Result<S>,
    identity: io::Result<(u32, u64)>,
    validated: Instant,
    locked: bool,
    run_id: String,
}

impl<S: Store, W: Write> Steps for Relay<S, W> {
    fn stopped(&mut self, session: &mut HostSession, stage: Stage) -> bool {
        match self.shared.cause() {
            Some(cause) => {
                stopped(session, cause, stage, self.validated.elapsed());
                true
            }
            None => false,
        }
    }

    /// The run lock is written after the latch check, probe and prepare and before spawn, the first point at which a
    /// Worker may exist (spec R10). A cause already recorded stops first, with no lock.
    fn before_spawn(&mut self, session: &mut HostSession) -> bool {
        if self.stopped(session, Stage::Prepared) {
            return false;
        }
        let written = match (&mut self.store, &self.identity) {
            (Ok(store), Ok((pid, created))) => {
                latch::write_run_lock(store, &self.run_id, *pid, *created)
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

    /// `started` goes after Ready and right before Start.
    fn before_start(&mut self, session: &mut HostSession) -> bool {
        if self.stopped(session, Stage::Ready) {
            return false;
        }
        let started = obj(vec![("type", text("started"))]);
        let Err(cause) = self.out.borrow_mut().send(&started, false) else {
            return true;
        };
        self.shared.stop(cause);
        // A console signal that came first keeps its own (user) path.
        let cause = self.shared.cause().unwrap_or(CancelReason::User);
        stopped(session, cause, Stage::Ready, self.validated.elapsed());
        false
    }

    /// Only this core deletes its run lock, and only after a verified cleanup; otherwise it stays for the owner.
    fn settled(&mut self, cleanup: Cleanup) {
        if let (true, Cleanup::Verified, Ok(store)) = (self.locked, cleanup, &mut self.store) {
            let _ = store.remove(&latch::run_lock_name(&self.run_id));
        }
    }
}

/// Spec R10 before Start: no new Worker; the cause decides the status, a deadline with `prepare_time` since the
/// core's own validation and a violation with VerificationFailed.
fn stopped(session: &mut HostSession, cause: CancelReason, stage: Stage, since: Duration) {
    session.stopped(cause);
    match cause {
        CancelReason::Deadline => session.fail(ErrorBody {
            limit: Some(Limit {
                kind: LimitKind::PrepareTime,
                observed: since.as_millis().min(u128::from(Limit::MAX_OBSERVED)) as u64,
            }),
            ..body(
                ErrorCode::ResourceLimitExceeded,
                stage,
                "preparation deadline",
            )
        }),
        CancelReason::Violation => {
            session.fail(body(
                ErrorCode::VerificationFailed,
                stage,
                "relay violation",
            ));
        }
        CancelReason::User | CancelReason::Shutdown => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latch::tests::Mem;
    use crate::run_code::tests::{Counting, Counts};
    use codemode_protocol::{Envelope, Message, Output, RunId, Side, encode};
    use codemode_sandbox::{Observation, Policy, Reap, RunOutcome};
    use std::io::Cursor;
    use std::sync::mpsc;

    const RUN: &str = "0123456789abcdef0123456789abcdef";
    const HELLO: &str = r#"{"type":"hello","relay_version":1,"ipc_version":2}"#;

    fn quiet() -> bool {
        false
    }
    fn loud() -> bool {
        true
    }
    fn nothing() {}

    fn session() -> HostSession {
        HostSession::new(RunId::parse(RUN).unwrap(), Profile::P0)
    }

    fn json(text: &str) -> Json {
        parse(text.as_bytes()).unwrap()
    }

    fn framed(body: &[u8]) -> Vec<u8> {
        let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(body);
        bytes
    }

    fn all_frames(bytes: &[u8]) -> Vec<String> {
        let mut frames = FrameReader::new(bytes, MAX_FRAME, MAX_TOTAL);
        std::iter::from_fn(|| frames.read_frame().unwrap())
            .map(|f| String::from_utf8(f).unwrap())
            .collect()
    }

    /// The fixture text as stored in Git (LF line endings).
    fn fixture(dir: &str, name: &str) -> String {
        let path = format!(
            "{}/tests/fixtures/{dir}/{name}.js",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
    }

    fn run_frame(code: &str, extra: &str) -> Vec<u8> {
        let code = String::from_utf8(text(code).to_bytes().unwrap()).unwrap();
        framed(
            format!(r#"{{"type":"run","relay_version":1,"code":{code},"announced":[{{"server_id":"synth","tool_id":"echo"}}]{extra}}}"#)
                .as_bytes(),
        )
    }

    /// One relay run over scripted input with the counting backend (no capabilities, no gate row). The Gateway
    /// writer stays open until serve returns unless eof closes it first, so no reader EOF races the verdict.
    fn counted(input: Vec<u8>, eof: bool) -> (Option<ExecutionResult>, Vec<String>, Counts, bool) {
        let counts = Rc::new(RefCell::new(Counts::default()));
        let backend = counts.clone();
        let admitted = Rc::new(Cell::new(false));
        let seen = admitted.clone();
        let mut out = Vec::new();
        let seams = Seams {
            admit: move |_: &mut HostSession| {
                seen.set(true);
                true
            },
            backend: move || Counting(backend),
            store: Ok(Mem::default()),
            identity: Ok((1, 2)),
        };
        let shared = Arc::new(Shared::new(quiet, nothing));
        let (mut to_core, core_in) = pipe();
        to_core.write_all(&input).unwrap();
        let writer = (!eof).then_some(to_core);
        let result = serve(core_in, &mut out, session(), shared, seams);
        drop(writer);
        let counts = Rc::try_unwrap(counts).ok().unwrap().into_inner();
        (result, all_frames(&out), counts, admitted.get())
    }

    /// The relay vectors (spec R12), read only after README section 8 lists their exact bytes.
    const RELAY_VECTORS: [(&str, &str); 17] = [
        (
            "active-call-outcomes",
            include_str!("../../codemode-gateway/tests/vectors/relay/active-call-outcomes.json"),
        ),
        (
            "active-discovery-and-denials",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/active-discovery-and-denials.json"
            ),
        ),
        (
            "active-gateway-faults",
            include_str!("../../codemode-gateway/tests/vectors/relay/active-gateway-faults.json"),
        ),
        (
            "active-invalid-run-content",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/active-invalid-run-content.json"
            ),
        ),
        (
            "active-invalid-run-version",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/active-invalid-run-version.json"
            ),
        ),
        (
            "active-limit-body",
            include_str!("../../codemode-gateway/tests/vectors/relay/active-limit-body.json"),
        ),
        (
            "active-order-violation",
            include_str!("../../codemode-gateway/tests/vectors/relay/active-order-violation.json"),
        ),
        (
            "active-oversize",
            include_str!("../../codemode-gateway/tests/vectors/relay/active-oversize.json"),
        ),
        (
            "active-second-call",
            include_str!("../../codemode-gateway/tests/vectors/relay/active-second-call.json"),
        ),
        (
            "pre-run-hello-different-version",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/pre-run-hello-different-version.json"
            ),
        ),
        (
            "pre-run-hello-good",
            include_str!("../../codemode-gateway/tests/vectors/relay/pre-run-hello-good.json"),
        ),
        (
            "pre-run-hello-malformed",
            include_str!("../../codemode-gateway/tests/vectors/relay/pre-run-hello-malformed.json"),
        ),
        (
            "pre-run-hello-missing-version",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/pre-run-hello-missing-version.json"
            ),
        ),
        (
            "pre-run-hello-out-of-order",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/pre-run-hello-out-of-order.json"
            ),
        ),
        (
            "pre-run-hello-oversize",
            include_str!("../../codemode-gateway/tests/vectors/relay/pre-run-hello-oversize.json"),
        ),
        (
            "pre-run-hello-unknown-field",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/pre-run-hello-unknown-field.json"
            ),
        ),
        (
            "pre-run-hello-unknown-version",
            include_str!(
                "../../codemode-gateway/tests/vectors/relay/pre-run-hello-unknown-version.json"
            ),
        ),
    ];

    /// The string `s` repeated `n` times for `{"$repeat": [s, n]}` (README section 8).
    fn expand(value: &Json) -> Json {
        match value {
            Json::Object(p) if p.len() == 1 && p[0].0 == "$repeat" => match &p[0].1 {
                Json::Array(a) => match &a[..] {
                    [Json::String(s), Json::Number(n)] => text(s.repeat(n.parse().unwrap())),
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

    /// m2-run-code AC-3: the core's verdict on every Gateway frame of every relay vector: each `run` through the run
    /// validation, and a rejected one through the fake backend with no backend call; later frames in order through one
    /// reader (one direction budget) and the reader's frame check, with each earlier core tool_call awaited. A pre-run
    /// vector's core gets no run and makes no backend call.
    #[test]
    fn relay_vectors_match_the_core() {
        let readme = include_str!("../../codemode-gateway/tests/vectors/README.md");
        let section = readme.split("\n## 8.").nth(1).expect("README section 8");
        let approved: Vec<(String, String)> = section
            .lines()
            .filter_map(
                |l| match l.split('|').map(str::trim).collect::<Vec<_>>()[..] {
                    ["", path, hash, ""] if path.ends_with(".json`") => Some((
                        path.trim_matches('`').to_owned(),
                        hash.trim_matches('`').to_owned(),
                    )),
                    _ => None,
                },
            )
            .collect();
        let found: Vec<(String, String)> = RELAY_VECTORS
            .iter()
            .map(|(name, text)| {
                let hash = hex(&sha256(text.as_bytes()).unwrap());
                (format!("relay/{name}.json"), hash)
            })
            .collect();
        assert_eq!(
            found, approved,
            "README section 8 approves each relay vector's exact bytes"
        );
        for (name, vector) in RELAY_VECTORS {
            let root = json(vector);
            let Json::Object(vector) = &root else {
                panic!("{name}")
            };
            let get = |key: &str| vector.iter().find(|(k, _)| k == key).map(|(_, v)| v);
            let Some(Json::Array(frames)) = get("frames") else {
                panic!("{name}: frames")
            };
            if get("phase") == Some(&text("pre-run")) {
                let (result, _, counts, admitted) = counted(Vec::new(), true);
                assert!(result.is_none(), "{name}");
                assert_eq!((counts.calls, admitted), (0, false), "{name}");
            }
            let body = |f: &Vec<(String, Json)>| {
                let get = |key: &str| f.iter().find(|(k, _)| k == key).map(|(_, v)| v);
                match (get("json"), get("raw"), get("declared")) {
                    (Some(v), None, None) => framed(&expand(v).to_bytes().unwrap()),
                    (None, Some(Json::String(raw)), None) => framed(raw.as_bytes()),
                    (None, None, Some(Json::Number(n))) => {
                        n.parse::<u32>().unwrap().to_be_bytes().to_vec()
                    }
                    _ => panic!("{name}: one body"),
                }
            };
            // Every Gateway frame after run, through one reader, so the direction budget spans the sequence.
            let later: Vec<u8> = frames
                .iter()
                .filter_map(|f| match f {
                    Json::Object(f)
                        if f.iter().any(|(k, v)| k == "from" && *v == text("gateway"))
                            && !f.iter().any(|(k, v)| k == "run" && *v == Json::Bool(true)) =>
                    {
                        Some(body(f))
                    }
                    _ => None,
                })
                .flatten()
                .collect();
            let run = frames
                .iter()
                .find_map(|f| match f {
                    Json::Object(f)
                        if f.iter().any(|(k, v)| k == "run" && *v == Json::Bool(true)) =>
                    {
                        Some(body(f))
                    }
                    _ => None,
                })
                .unwrap_or_default();
            let mut reader = sequence_reader(&run, later);
            let shared = Shared::new(quiet, nothing);
            for (i, frame) in frames.iter().enumerate() {
                let Json::Object(f) = frame else {
                    panic!("{name} {i}")
                };
                let get = |key: &str| f.iter().find(|(k, _)| k == key).map(|(_, v)| v);
                if get("from") == Some(&text("core")) {
                    if let Some(Json::Object(call)) = get("json")
                        && call
                            .iter()
                            .any(|(k, v)| k == "type" && *v == text("tool_call"))
                    {
                        let id = call.iter().find(|(k, _)| k == "call_id").unwrap();
                        let Json::Number(id) = &id.1 else {
                            panic!("{name} {i}")
                        };
                        shared.expect(id.parse().unwrap());
                    }
                    continue;
                }
                let verdict = if get("run") == Some(&Json::Bool(true)) {
                    let bytes = body(f);
                    match validate(&bytes[4..]) {
                        Ok(_) => "accept".to_owned(),
                        Err(e) => {
                            let (result, _, counts, admitted) = counted(bytes, false);
                            let result = result.unwrap();
                            assert_eq!(result.status, RunStatus::Rejected, "{name} frame {i}");
                            assert_eq!(
                                result.error.map(|e| e.code),
                                Some(e.code),
                                "{name} frame {i}"
                            );
                            assert_eq!((counts.calls, admitted), (0, false), "{name} frame {i}");
                            format!("rejected:{}", e.code.as_str())
                        }
                    }
                } else {
                    match reader.read_frame() {
                        Ok(Some(body)) if take(&body, &shared) => "accept".to_owned(),
                        _ => "violation".to_owned(),
                    }
                };
                assert_eq!(Some(&text(&verdict)), get("core"), "{name} frame {i}");
            }
        }
    }

    /// The reader of one vector's Gateway frames after `run`: like production, one reader per direction that has
    /// already read (and charged) the sequence's `run` frame and its header.
    fn sequence_reader(run: &[u8], later: Vec<u8>) -> FrameReader<Cursor<Vec<u8>>> {
        let mut reader =
            FrameReader::new(Cursor::new([run, &later].concat()), MAX_FRAME, MAX_TOTAL);
        if !run.is_empty() {
            assert!(matches!(reader.read_frame(), Ok(Some(_))), "the run frame");
        }
        reader
    }

    /// Review RR1-C11: frames that each fit, and fit together after `run` alone, exceed the direction total once `run`
    /// is charged.
    #[test]
    fn the_vector_reader_charges_run_to_the_direction_budget() {
        let frame = framed(&vec![b' '; MAX_FRAME as usize]);
        let later = [frame.clone(), frame.clone()].concat();
        let mut alone = FrameReader::new(Cursor::new(later.clone()), MAX_FRAME, MAX_TOTAL);
        assert!(matches!(alone.read_frame(), Ok(Some(_))));
        assert!(matches!(alone.read_frame(), Ok(Some(_))));
        let mut reader = sequence_reader(&frame, later);
        assert!(matches!(reader.read_frame(), Ok(Some(_))));
        assert!(
            reader.read_frame().is_err(),
            "run and the later frames exceed the 3 MiB direction total"
        );
    }

    /// AC-5: every listed hash is its file's LF text; the received bytes are never normalized.
    #[test]
    fn relay_fixtures_match_reviewed_files() {
        for (name, hash) in RELAY_FIXTURES {
            let dir = if name == "throw" { "run-code" } else { "relay" };
            let code = fixture(dir, name);
            assert_eq!(hex(&sha256(code.as_bytes()).unwrap()), hash, "{name}");
            assert!(listed(&code), "{name}");
        }
        assert!(!listed(&fixture("relay", "g-echo").replace('\n', "\r\n")));
        assert!(!listed("1"));
    }

    /// AC-3, AC-5, AC-7: an invalid run is a rejected result at Validated before the latch check and any backend call;
    /// form and version are VerificationFailed, the rest InvalidRequest, the code caps with their limit.
    #[test]
    fn invalid_runs_are_rejected_before_any_backend_call() {
        let code_cap = "a".repeat(limits::MAX_CODE);
        let input = format!(
            r#","input":"{}""#,
            "b".repeat(MAX_REQUEST - limits::MAX_CODE - 1)
        );
        let pairs: Vec<String> = (0..65)
            .map(|i| format!(r#"{{"server_id":"s","tool_id":"t{i}"}}"#))
            .collect();
        let raw = |text: String| framed(text.as_bytes());
        let verification = (ErrorCode::VerificationFailed, None);
        let invalid = (ErrorCode::InvalidRequest, None);
        let cases = [
            (framed(b"x"), verification),
            (framed(b"[]"), verification),
            (raw(r#"{"type":"run","relay_version":2,"code":"1","announced":[]}"#.into()), verification),
            (raw(r#"{"type":"run","code":"1","announced":[]}"#.into()), verification),
            (raw(r#"{"type":"run","relay_version":1,"code":"1","announced":[],"x":1}"#.into()), verification),
            (raw(r#"{"type":"run","relay_version":1,"code":1,"announced":[]}"#.into()), verification),
            (raw(r#"{"type":"run","relay_version":1,"code":"1","announced":[{"server_id":"s"}]}"#.into()), verification),
            (
                raw(r#"{"type":"run","relay_version":1,"code":"1","announced":[{"server_id":"s","tool_id":"t"},{"server_id":"s","tool_id":"t"}]}"#.into()),
                invalid,
            ),
            (raw(format!(r#"{{"type":"run","relay_version":1,"code":"1","announced":[{}]}}"#, pairs.join(","))), invalid),
            (raw(r#"{"type":"run","relay_version":1,"code":"1","announced":[{"server_id":"","tool_id":"t"}]}"#.into()), invalid),
            (run_frame("1", ""), invalid),
            (run_frame(&code_cap, ""), invalid),
            (
                run_frame(&format!("{code_cap}a"), ""),
                (ErrorCode::InvalidRequest, Some((LimitKind::CodeBytes, 65537))),
            ),
            (
                run_frame(&code_cap, &input),
                (ErrorCode::InvalidRequest, Some((LimitKind::RequestBytes, MAX_REQUEST as u64 + 1))),
            ),
        ];
        for (i, (input, (code, limit))) in cases.into_iter().enumerate() {
            let (result, frames, counts, admitted) = counted(input, false);
            let result = result.unwrap();
            assert_eq!(result.status, RunStatus::Rejected, "{i}");
            let error = result.error.as_ref().unwrap();
            assert_eq!((error.code, error.stage), (code, Stage::Validated), "{i}");
            assert_eq!(error.limit.map(|l| (l.kind, l.observed)), limit, "{i}");
            assert_eq!((counts.calls, admitted), (0, false), "{i}");
            let execution = String::from_utf8(result_json(&result).to_bytes().unwrap()).unwrap();
            let last = format!(r#"{{"type":"result","execution":{execution}}}"#);
            assert_eq!(frames, [HELLO.to_owned(), last], "{i}");
        }
    }

    /// AC-3: hello is the first frame; a relay that closes before run gets no result.
    #[test]
    fn hello_goes_first_and_no_run_has_no_result() {
        for input in [Vec::new(), vec![0, 0]] {
            let (result, frames, counts, admitted) = counted(input, true);
            assert!(result.is_none());
            assert_eq!(frames, [HELLO]);
            assert_eq!((counts.calls, admitted), (0, false));
        }
    }

    /// AC-9: a listed fixture without a matching gate row is refused MissingCapability at Probed with no Worker.
    #[test]
    fn a_listed_fixture_without_a_row_is_missing_capability() {
        let (result, frames, counts, admitted) =
            counted(run_frame(&fixture("relay", "g-echo"), ""), false);
        let result = result.unwrap();
        assert!(admitted && counts.calls > 0);
        assert_eq!((counts.prepares, counts.spawned), (0, 0));
        assert_eq!(result.status, RunStatus::Rejected);
        let error = result.error.unwrap();
        assert_eq!(
            (error.code, error.stage),
            (ErrorCode::MissingCapability, Stage::Probed)
        );
        assert_eq!(frames.len(), 2);
    }

    /// Spec R10 precedence: a violation overrides; otherwise the first cause wins, and a console signal that came
    /// first leaves the slot to the console path.
    #[test]
    fn cause_slot_keeps_the_first_cause_unless_a_violation() {
        let shared = Shared::new(quiet, nothing);
        shared.stop(CancelReason::User);
        shared.stop(CancelReason::Deadline);
        assert_eq!(shared.cause(), Some(CancelReason::User));
        shared.stop(CancelReason::Violation);
        shared.stop(CancelReason::Shutdown);
        assert_eq!(shared.cause(), Some(CancelReason::Violation));
        let console = Shared::new(loud, nothing);
        console.stop(CancelReason::Deadline);
        assert_eq!(console.cause(), None);
        console.stop(CancelReason::Violation);
        assert_eq!(console.cause(), Some(CancelReason::Violation));
    }

    /// Only the awaited call's reply is taken; the abandoned call's one late reply is discarded.
    #[test]
    fn replies_match_the_awaited_or_abandoned_call() {
        let shared = Shared::new(quiet, nothing);
        let reply = || CallOutcome::Response(json(r#"{"content":[]}"#));
        assert!(!shared.deliver(0, reply()));
        shared.expect(0);
        assert!(!shared.deliver(1, reply()));
        assert!(shared.deliver(0, reply()));
        assert!(!shared.deliver(0, reply()));
        assert_eq!(shared.await_reply(Duration::ZERO), Some(reply()));
        shared.expect(1);
        assert_eq!(shared.await_reply(Duration::ZERO), None);
        assert!(shared.deliver(1, reply()));
        assert!(!shared.deliver(1, reply()));
        assert!(shared.first_cancel());
        assert!(!shared.first_cancel());
    }

    /// The reader records a typed cause per Gateway frame: cancel by its reason, EOF as shutdown, and a second
    /// cancel, an unexpected tool_result or a malformed frame as a violation.
    #[test]
    fn reader_records_typed_causes() {
        let cancel =
            |reason: &str| framed(format!(r#"{{"type":"cancel","reason":"{reason}"}}"#).as_bytes());
        let late = framed(br#"{"type":"tool_result","call_id":0,"outcome":{"status":"response_received","result":{"content":[]}}}"#);
        let cases = [
            (vec![], CancelReason::Shutdown),
            (cancel("user"), CancelReason::User),
            (cancel("deadline"), CancelReason::Deadline),
            (
                [cancel("shutdown"), cancel("user")].concat(),
                CancelReason::Violation,
            ),
            (cancel("other"), CancelReason::Violation),
            (late, CancelReason::Violation),
            (framed(b"{}"), CancelReason::Violation),
            (vec![0, 0x20, 0, 0], CancelReason::Violation),
        ];
        for (i, (input, cause)) in cases.into_iter().enumerate() {
            let shared = Shared::new(quiet, nothing);
            read_gateway(
                FrameReader::new(Cursor::new(input), MAX_FRAME, MAX_TOTAL),
                &shared,
            );
            assert_eq!(shared.cause(), Some(cause), "{i}");
        }
    }

    /// AC-13 before Start: no Worker, and the cause decides the status; a deadline carries prepare_time.
    #[test]
    fn causes_before_start_set_the_status() {
        for (cause, status, code) in [
            (CancelReason::User, RunStatus::Cancelled, None),
            (CancelReason::Shutdown, RunStatus::Cancelled, None),
            (
                CancelReason::Deadline,
                RunStatus::TimedOut,
                Some(ErrorCode::ResourceLimitExceeded),
            ),
            (
                CancelReason::Violation,
                RunStatus::Failed,
                Some(ErrorCode::VerificationFailed),
            ),
        ] {
            let mut session = session();
            stopped(
                &mut session,
                cause,
                Stage::Prepared,
                Duration::from_millis(1234),
            );
            let result = session.finish(Cleanup::Unknown);
            assert_eq!(result.status, status, "{cause:?}");
            assert_eq!(
                result.error.as_ref().map(|e| (e.code, e.stage)),
                code.map(|c| (c, Stage::Prepared))
            );
            let limit = result.error.and_then(|e| e.limit);
            let want = (cause == CancelReason::Deadline).then_some(Limit {
                kind: LimitKind::PrepareTime,
                observed: 1234,
            });
            assert_eq!(limit, want, "{cause:?}");
        }
    }

    fn relay_steps(store: io::Result<Mem>, shared: Arc<Shared>) -> Relay<Mem, Vec<u8>> {
        Relay {
            shared,
            out: Rc::new(RefCell::new(Out {
                w: Vec::new(),
                written: 0,
            })),
            store,
            identity: Ok((10, 20)),
            validated: Instant::now(),
            locked: false,
            run_id: RUN.to_owned(),
        }
    }

    /// Spec R10: the run lock is written right before spawn and removed only after a verified cleanup; a cause
    /// recorded first stops with no lock, and a lock that cannot be written refuses with CleanupFailed at Prepared.
    #[test]
    fn run_lock_is_written_before_spawn_and_kept_unless_verified() {
        let name = latch::run_lock_name(RUN);
        for (cleanup, kept) in [
            (Cleanup::Verified, false),
            (Cleanup::Unknown, true),
            (Cleanup::Failed, true),
        ] {
            let mut steps = relay_steps(Ok(Mem::default()), Arc::new(Shared::new(quiet, nothing)));
            let mut session = session();
            assert!(steps.before_spawn(&mut session));
            let store = steps.store.as_ref().unwrap();
            assert!(store.files[&name].starts_with(&format!("{RUN}\tUnknown\t")));
            assert!(store.files[&name].ends_with("\t10\t20\n"));
            steps.settled(cleanup);
            assert_eq!(
                steps.store.unwrap().files.contains_key(&name),
                kept,
                "{cleanup:?}"
            );
        }
        let shared = Arc::new(Shared::new(quiet, nothing));
        shared.stop(CancelReason::User);
        let mut steps = relay_steps(Ok(Mem::default()), shared);
        let mut stopped = session();
        assert!(!steps.before_spawn(&mut stopped));
        assert!(steps.store.as_ref().unwrap().files.is_empty());
        assert_eq!(
            stopped.finish(Cleanup::Unknown).status,
            RunStatus::Cancelled
        );
        let failing = Mem {
            fail: true,
            ..Mem::default()
        };
        for store in [Ok(failing), Err(io::ErrorKind::PermissionDenied.into())] {
            let mut steps = relay_steps(store, Arc::new(Shared::new(quiet, nothing)));
            let mut session = session();
            assert!(!steps.before_spawn(&mut session));
            let result = session.finish(Cleanup::Unknown);
            assert_eq!(result.status, RunStatus::Rejected);
            let error = result.error.unwrap();
            assert_eq!(
                (error.code, error.stage),
                (ErrorCode::CleanupFailed, Stage::Prepared)
            );
        }
    }

    /// A store shared with the scripted backend, so one event list shows the lock, spawn and reap order.
    #[derive(Clone, Default)]
    struct Log(Rc<RefCell<Mem>>);

    impl Store for Log {
        fn names(&self) -> io::Result<Vec<String>> {
            self.0.borrow().names()
        }
        fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
            self.0.borrow_mut().append(name, text)
        }
        fn read(&self, name: &str) -> io::Result<String> {
            self.0.borrow().read(name)
        }
        fn remove(&mut self, name: &str) -> io::Result<()> {
            self.0.borrow_mut().remove(name)
        }
    }

    /// A backend with every capability and a matching row whose Worker output is scripted IPC frames; cleanup is
    /// verified.
    struct Scripted {
        log: Log,
        worker: Option<Box<dyn Read>>,
        /// Called with "prepare", "send", "cancel" and "terminate" as the run reaches them.
        hook: Box<dyn FnMut(&str)>,
    }

    impl Backend for Scripted {
        type Process = ();
        type Output = Box<dyn Read>;

        fn now(&mut self) -> Duration {
            Duration::ZERO
        }
        fn host_info(&mut self) -> codemode_sandbox::HostInfo {
            codemode_sandbox::HostInfo {
                release: codemode_sandbox::WindowsRelease::H25H2,
                build: 26200,
                revision: 9278,
                arch: codemode_sandbox::Arch::X64,
            }
        }
        fn capabilities(&mut self) -> Vec<codemode_sandbox::Capability> {
            Policy::P0.required().to_vec()
        }
        fn gate_row(&mut self) -> Option<bool> {
            Some(true)
        }
        fn prepare(&mut self, _: &Policy, _: &RunId) -> Result<(), codemode_sandbox::Fault> {
            (self.hook)("prepare");
            Ok(())
        }
        fn spawn_fixed_worker(
            &mut self,
            _: &Policy,
            _: &RunId,
        ) -> Result<(), codemode_sandbox::Fault> {
            self.log.0.borrow_mut().events.push("spawn".to_owned());
            Ok(())
        }
        fn observe(&mut self, _: &()) -> Observation {
            Observation {
                alive: true,
                supervised: true,
                enforced: Policy::P0.required().to_vec(),
            }
        }
        fn take_output(&mut self, _: &mut ()) -> Option<Box<dyn Read>> {
            self.worker.take()
        }
        fn deliver(&mut self, _: &mut (), _: &[u8], _: Duration) -> RunOutcome {
            RunOutcome::WorkerTerminated
        }
        fn cancel(&mut self, _: &mut (), _: &[u8], _: Duration) -> Option<bool> {
            (self.hook)("cancel");
            Some(true)
        }
        fn terminate(&mut self, _: ()) -> Reap {
            self.log.0.borrow_mut().events.push("terminate".to_owned());
            (self.hook)("terminate");
            Reap {
                process_gone: Some(true),
                resources_released: Some(true),
                ..Reap::default()
            }
        }
        fn send(&mut self, _: &mut (), _: &[u8], _: Duration) -> bool {
            (self.hook)("send");
            true
        }
        fn supervise(&mut self, _: &mut ()) -> RunOutcome {
            RunOutcome::Finished
        }
        fn write(&mut self, _: &mut (), _: &[u8]) -> bool {
            true
        }
    }

    /// Worker IPC frames: Hello, a ToolCall per pair, then a null Result.
    fn worker_script(calls: &[(&str, &str)]) -> Box<dyn Read> {
        let run_id = RunId::parse(RUN).unwrap();
        let hello = Message::Hello {
            worker_build_id: "fixed-smoke-1".into(),
        };
        let tool_calls = calls
            .iter()
            .zip(0..)
            .map(|((server, tool), call_id)| Message::ToolCall {
                call_id,
                server_id: (*server).to_owned(),
                tool_id: (*tool).to_owned(),
                arguments: json("{}"),
            });
        let result = Message::Result {
            output: Output {
                value: Json::Null,
                content: vec![],
            },
        };
        let bytes: Vec<u8> = std::iter::once(hello)
            .chain(tool_calls)
            .chain([result])
            .enumerate()
            .flat_map(|(seq, message)| {
                let envelope = Envelope {
                    run_id: run_id.clone(),
                    seq: seq as u32,
                    message,
                };
                framed(&encode(&envelope, Side::Worker).unwrap())
            })
            .collect();
        Box::new(Cursor::new(bytes))
    }

    const ECHO: (&str, &str) = ("synth", "echo");

    /// A Gateway reply to each tool_call: a tool_result with outcome.
    fn answer(outcome: &str) -> impl Fn(&str) -> String + Send + 'static {
        let outcome = outcome.to_owned();
        move |call_id| {
            format!(r#"{{"type":"tool_result","call_id":{call_id},"outcome":{outcome}}}"#)
        }
    }

    type Hook = Box<dyn FnMut(&str)>;

    /// A hook that records each backend step and records cause in shared when the run reaches step.
    fn stop_at(
        step: &'static str,
        shared: &Arc<Shared>,
        cause: CancelReason,
    ) -> (Hook, Rc<RefCell<Vec<String>>>) {
        let steps = Rc::new(RefCell::new(Vec::new()));
        let (seen, shared) = (steps.clone(), shared.clone());
        let hook = move |at: &str| {
            seen.borrow_mut().push(at.to_owned());
            if at == step {
                shared.stop(cause);
            }
        };
        (Box::new(hook), steps)
    }

    fn scripted_seams(
        log: &Log,
        worker: Box<dyn Read>,
        hook: Box<dyn FnMut(&str)>,
    ) -> Seams<impl FnOnce(&mut HostSession) -> bool, impl FnOnce() -> Scripted, Log> {
        let backend = Scripted {
            log: log.clone(),
            worker: Some(worker),
            hook,
        };
        Seams {
            admit: |_: &mut HostSession| true,
            backend: move || backend,
            store: Ok(log.clone()),
            identity: Ok((10, 20)),
        }
    }

    fn kinds(frames: &[String]) -> Vec<String> {
        frames
            .iter()
            .map(|f| match &parse(f.as_bytes()).unwrap() {
                Json::Object(pairs) => match &pairs[0].1 {
                    Json::String(kind) => kind.clone(),
                    _ => panic!("type"),
                },
                _ => panic!("frame"),
            })
            .collect()
    }

    /// The core's stdin as a pipe the Gateway thread writes.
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
        (
            PipeOut(tx),
            PipeIn {
                rx,
                buf: Cursor::new(Vec::new()),
            },
        )
    }

    /// One relay run of g-echo against a scripted Worker and a Gateway thread that answers every tool_call with
    /// reply(call_id). Returns the result, the core's frames and the store events.
    fn relayed(
        worker: Box<dyn Read>,
        reply: impl Fn(&str) -> String + Send + 'static,
        hook: Box<dyn FnMut(&str)>,
        shared: Arc<Shared>,
    ) -> (ExecutionResult, Vec<String>, Log) {
        let (to_core, core_in) = pipe();
        let (core_out, from_core) = pipe();
        let run = run_frame(&fixture("relay", "g-echo"), "");
        let gateway = thread::spawn(move || {
            let mut to_core = to_core;
            let mut frames = FrameReader::new(from_core, MAX_FRAME, MAX_TOTAL);
            let mut seen = Vec::new();
            to_core.write_all(&run).unwrap();
            while let Some(frame) = frames.read_frame().unwrap() {
                let frame = String::from_utf8(frame).unwrap();
                let kind = kinds(std::slice::from_ref(&frame)).remove(0);
                seen.push(frame);
                if kind == "tool_call" {
                    let last = parse(seen.last().unwrap().as_bytes()).unwrap();
                    let Json::Object(pairs) = &last else {
                        panic!("frame")
                    };
                    let Json::Number(call_id) = &pairs[1].1 else {
                        panic!("call_id")
                    };
                    to_core
                        .write_all(&framed(reply(call_id).as_bytes()))
                        .unwrap();
                }
                if kind == "result" {
                    break;
                }
            }
            seen
        });
        let log = Log::default();
        let seams = scripted_seams(&log, worker, hook);
        let result = serve(core_in, core_out, session(), shared, seams).unwrap();
        (result, gateway.join().unwrap(), log)
    }

    /// AC-4: a Gateway not_dispatched answer for an announced pair is a ToolCallError for the Worker, and the run
    /// still completes; the run lock was written before spawn and removed after the verified cleanup.
    #[test]
    fn authorized_call_not_dispatched_by_gateway() {
        let outcome = r#"{"status":"not_dispatched","error":{"code":"ServerUnavailable","stage":"Running","message":"server unavailable"}}"#;
        let shared = Arc::new(Shared::new(quiet, nothing));
        // The denied call also takes a call ID, so the forwarded call keeps its own (review: authorize-count shortcut).
        let worker = worker_script(&[("synth", "annotated"), ECHO]);
        let (result, frames, log) = relayed(worker, answer(outcome), Box::new(|_| {}), shared);
        assert_eq!(result.status, RunStatus::Completed, "{:?}", result.error);
        assert_eq!(result.cleanup, Cleanup::Verified);
        assert_eq!(kinds(&frames), ["hello", "started", "tool_call", "result"]);
        assert!(frames[2].contains(r#""call_id":1,"#), "{}", frames[2]);
        let name = latch::run_lock_name(RUN);
        let mem = log.0.borrow();
        assert_eq!(
            mem.events,
            [
                format!("append {name}"),
                "spawn".to_owned(),
                "terminate".to_owned(),
                format!("remove {name}")
            ]
        );
        assert!(mem.files.is_empty());
    }

    /// AC-7: core bridge exhaustion fails the run with ResourceLimitExceeded and the bridge_bytes detail in the
    /// result frame.
    #[test]
    fn bridge_bytes_limit_reaches_result() {
        let text = "a".repeat(600 * 1024);
        let outcome = format!(
            r#"{{"status":"response_received","result":{{"content":[{{"type":"text","text":"{text}"}}]}}}}"#
        );
        let shared = Arc::new(Shared::new(quiet, nothing));
        let worker = worker_script(&[ECHO, ECHO]);
        let (result, frames, _) = relayed(worker, answer(&outcome), Box::new(|_| {}), shared);
        assert_eq!(result.status, RunStatus::Failed);
        assert_eq!(
            kinds(&frames),
            ["hello", "started", "tool_call", "tool_call", "result"]
        );
        let error = result.error.as_ref().unwrap();
        assert_eq!(error.code, ErrorCode::ResourceLimitExceeded);
        let limit = error.limit.unwrap();
        assert_eq!(limit.kind, LimitKind::BridgeBytes);
        assert!(limit.observed > limits::MAX_BRIDGE as u64, "{limit:?}");
        let execution = String::from_utf8(result_json(&result).to_bytes().unwrap()).unwrap();
        assert!(
            execution.contains(r#""limit":{"kind":"bridge_bytes","#),
            "{execution}"
        );
    }
    /// A Worker output that records cause in shared while the Hello read waits, then ends with EOF or a timeout.
    struct Stall {
        shared: Arc<Shared>,
        cause: CancelReason,
        eof: bool,
    }

    impl Read for Stall {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.shared.stop(self.cause);
            match self.eof {
                true => Ok(0),
                false => Err(io::ErrorKind::TimedOut.into()),
            }
        }
    }

    /// Review F1: a cause recorded during the Hello read decides the status (deadline: timed_out with prepare_time;
    /// user, shutdown or relay EOF: cancelled) with no Start, no output and a verified cleanup.
    #[test]
    fn causes_during_the_hello_read_set_the_status() {
        let ok = r#"{"status":"response_received","result":{"content":[]}}"#;
        for (cause, eof, status) in [
            (CancelReason::Deadline, false, RunStatus::TimedOut),
            (CancelReason::Deadline, true, RunStatus::TimedOut),
            (CancelReason::User, true, RunStatus::Cancelled),
            (CancelReason::User, false, RunStatus::Cancelled),
            // Relay EOF is recorded as shutdown (reader_records_typed_causes).
            (CancelReason::Shutdown, true, RunStatus::Cancelled),
            (CancelReason::Shutdown, false, RunStatus::Cancelled),
        ] {
            let case = format!("{cause:?} eof={eof}");
            let shared = Arc::new(Shared::new(quiet, nothing));
            let worker = Box::new(Stall {
                shared: shared.clone(),
                cause,
                eof,
            });
            let (hook, steps) = stop_at("", &shared, cause);
            let (result, frames, _) = relayed(worker, answer(ok), hook, shared);
            assert_eq!(result.status, status, "{case}");
            assert!(result.output.is_none(), "{case}");
            assert_eq!(result.cleanup, Cleanup::Verified, "{case}");
            assert_eq!(kinds(&frames), ["hello", "result"], "{case}");
            assert!(!steps.borrow().contains(&"send".to_owned()), "{case}");
            let error = result.error.map(|e| (e.code, e.limit.map(|l| l.kind)));
            let want = (cause == CancelReason::Deadline).then_some((
                ErrorCode::ResourceLimitExceeded,
                Some(LimitKind::PrepareTime),
            ));
            assert_eq!(error, want, "{case}");
        }
        // A Worker schema fault stays fail-closed.
        let shared = Arc::new(Shared::new(quiet, nothing));
        let worker = Box::new(Cursor::new(framed(b"{}")));
        let (result, frames, _) = relayed(worker, answer(ok), Box::new(|_| {}), shared);
        assert_eq!(result.status, RunStatus::Rejected);
        assert_eq!(result.error.unwrap().code, ErrorCode::VerificationFailed);
        assert_eq!(kinds(&frames), ["hello", "result"]);
    }

    /// Review F2: a cause recorded during Cancel grace or termination reaches the verdict, a violation overrides an
    /// earlier user or deadline cancellation, and a stopped run has no output. One Cancel at most; cleanup verified.
    #[test]
    fn late_causes_reach_the_final_verdict() {
        let ok = r#"{"status":"response_received","result":{"content":[]}}"#;
        let cancel = |reason: &'static str| -> Box<dyn Fn(&str) -> String + Send> {
            Box::new(move |_: &str| format!(r#"{{"type":"cancel","reason":"{reason}"}}"#))
        };
        let reply = || -> Box<dyn Fn(&str) -> String + Send> { Box::new(answer(ok)) };
        use CancelReason::{Deadline, User, Violation};
        let failed = (RunStatus::Failed, Some(ErrorCode::VerificationFailed));
        let cases = [
            // Controls: a clean completion, and a user cancel with nothing later.
            (vec![], reply(), "", User, (RunStatus::Completed, None), 0),
            (
                vec![ECHO],
                cancel("user"),
                "",
                User,
                (RunStatus::Cancelled, None),
                1,
            ),
            // A cause recorded during termination and inspection.
            (vec![], reply(), "terminate", Violation, failed, 0),
            (
                vec![],
                reply(),
                "terminate",
                User,
                (RunStatus::Cancelled, None),
                0,
            ),
            (
                vec![],
                reply(),
                "terminate",
                Deadline,
                (RunStatus::TimedOut, None),
                0,
            ),
            // A violation during Cancel grace after a user or deadline cancellation.
            (vec![ECHO], cancel("user"), "cancel", Violation, failed, 1),
            (
                vec![ECHO],
                cancel("deadline"),
                "cancel",
                Violation,
                failed,
                1,
            ),
            (
                vec![ECHO],
                cancel("user"),
                "terminate",
                Violation,
                failed,
                1,
            ),
        ];
        for (i, (calls, reply, step, cause, (status, code), cancels)) in
            cases.into_iter().enumerate()
        {
            let shared = Arc::new(Shared::new(quiet, nothing));
            let (hook, steps) = stop_at(step, &shared, cause);
            let (result, _, _) = relayed(worker_script(&calls), reply, hook, shared);
            assert_eq!(result.status, status, "{i}");
            assert_eq!(result.error.map(|e| e.code), code, "{i}");
            assert_eq!(
                result.output.is_some(),
                status == RunStatus::Completed,
                "{i}"
            );
            assert_eq!(result.cleanup, Cleanup::Verified, "{i}");
            let steps = steps.borrow();
            let count = |step: &str| steps.iter().filter(|s| *s == step).count();
            assert_eq!((count("send"), count("cancel")), (1, cancels), "{i}");
        }
    }

    /// Review F4: relay EOF after run and before spawn cancels with no Worker and no run lock, on an explicit schedule:
    /// the writer closes at prepare, which waits until the reader has recorded the cause.
    #[test]
    fn relay_eof_before_spawn_cancels_without_a_worker() {
        let shared = Arc::new(Shared::new(quiet, nothing));
        let (mut to_core, core_in) = pipe();
        to_core
            .write_all(&run_frame(&fixture("relay", "g-echo"), ""))
            .unwrap();
        let (mut writer, barrier) = (Some(to_core), shared.clone());
        let hook = move |step: &str| {
            if step == "prepare" {
                drop(writer.take());
                let mut slot = barrier.lock();
                while slot.cause.is_none() {
                    slot = barrier.changed.wait(slot).unwrap();
                }
            }
        };
        let log = Log::default();
        let seams = scripted_seams(&log, worker_script(&[]), Box::new(hook));
        let mut out = Vec::new();
        let result = serve(core_in, &mut out, session(), shared, seams).unwrap();
        assert_eq!(result.status, RunStatus::Cancelled);
        assert!(result.error.is_none() && result.output.is_none());
        assert_eq!(result.cleanup, Cleanup::Unknown);
        assert!(log.0.borrow().events.is_empty());
        assert_eq!(kinds(&all_frames(&out)), ["hello", "result"]);
    }
}

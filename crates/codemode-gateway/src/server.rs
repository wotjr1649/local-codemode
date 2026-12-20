//! R3 and R4: the rmcp `ServerHandler` for the Host. Exactly the two supported revisions, no client-name check (S9),
//! the tools capability only (`listChanged: false`), and one session served over the I/O guard.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, DiscoverResult, ErrorData, Implementation,
    InitializeRequestParams, InitializeResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ServerCapabilities, ServerConfig, ToolsCapability,
};
use rmcp::service::{RequestContext, ServerInitializeError};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::budget;
use crate::downstream::{self, Downstream, KILL_WAIT, Launch, REVISIONS, RequestScope};
use crate::guard::{Answer, HostGuard, HostHandle, LINE_CAP, Refusal, Replace, SessionEnd};
use crate::job::JobProvider;
use crate::record::{Code, JobResult, Method, Record, Revision};
use crate::result::{self, NOT_DISPATCHED};
use crate::run::{self, CoreLaunch, RunCtl, Stop};
use crate::settings::{Mode, Profile};
use crate::start::HintResult;
use crate::tools;

/// The only revisions the Host side negotiates (rmcp's default list of five is replaced).
pub const HOST_REVISIONS: &[ProtocolVersion] = &REVISIONS;
/// Request `_meta` key of the 2026-07-28 client identity.
pub const CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";
/// Request `_meta` key of the 2026-07-28 revision.
pub const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const IDENTITY_REFUSED: &str = "client identity does not match this Gateway profile";
/// R4: the answer to malformed tools/call input outside G's own tools (and to a malformed tools/list).
pub const INVALID_ARGUMENTS: &str = "invalid arguments";

/// H tools/call terminal states the Gateway keeps in memory, the most recent first to go.
pub const CALL_STATES: usize = 64;

/// R6: at shutdown, waiting for a record write in progress and writing the final version share this budget.
pub const RECORD_WAIT: Duration = Duration::from_secs(1);
/// R6: the final stderr line and flushes get at most this long, the last stage of the shutdown (the executable's).
pub const FLUSH_WAIT: Duration = Duration::from_secs(1);

/// Where one stage of the shutdown ends: its own maximum from `now`, but never into the `later` time reserved for the
/// stages after it, and so never past the one absolute `deadline` the whole shutdown shares. A stage whose time is
/// already gone ends in the past: it is still initiated (a termination is requested) but waits for nothing, and expired
/// time is never extended.
pub fn stage_end(now: Instant, deadline: Instant, own: Duration, later: Duration) -> Instant {
    (now + own).min(deadline.checked_sub(later).unwrap_or(now))
}
/// How long a change waits before the record writer looks for it.
// shortcut: polling also catches producers that never pass through the Sink (guard -32601, late replies, synth
// negotiation) at the cost of idle wakeups; switch to notifications from those producers if the wakeups matter.
const RECORD_TICK: Duration = Duration::from_millis(100);

/// R11: where record versions go, returning whether the version was published. The executable passes a
/// [`crate::record::Writer`] through [`reporting`]; tests pass a seam that can pause or fail.
pub type Publish = Box<dyn FnMut(&Record) -> bool + Send>;

/// `publish` with its first failure in this process printed to `err` as the fixed R11 line, shared with the final
/// line [`run`] returns. It runs on the writer's thread, so a blocked `err` holds up neither requests nor exit.
pub fn reporting(mut publish: Publish, mut err: impl Write + Send + 'static) -> Publish {
    Box::new(move |record| {
        let ok = publish(record);
        if !ok && let Some(line) = crate::record::failure_line() {
            let _ = writeln!(err, "{line}");
        }
        ok
    })
}

// Test-only capture of every H tools/call ending the Sink recorded on the current thread: the Host id and the terminal
// call state. Nothing reads it in production (it is compiled out).
#[cfg(test)]
thread_local! {
    static ENDED: std::cell::RefCell<Vec<(Value, &'static str)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// What one session observed, for the R11 record, and the in-process observation seam of the terminal `call_state`
/// of recent H tools/call requests by Host id (never written to the record or any output).
#[derive(Debug)]
pub struct Sink {
    pub record: Mutex<Record>,
    call_states: Mutex<VecDeque<(Value, &'static str)>>,
}

impl Sink {
    pub fn new(record: Record) -> Arc<Self> {
        Arc::new(Self {
            record: Mutex::new(record),
            call_states: Mutex::new(VecDeque::new()),
        })
    }

    /// The terminal `call_state` of the H tools/call request with this Host id, while it is among the most recent
    /// [`CALL_STATES`].
    pub fn call_state(&self, id: &Value) -> Option<&'static str> {
        let states = self.call_states.lock().unwrap_or_else(|e| e.into_inner());
        states.iter().rev().find(|(i, _)| i == id).map(|(_, s)| *s)
    }

    fn end_call(&self, id: Value, state: &'static str) {
        #[cfg(test)]
        ENDED.with(|e| e.borrow_mut().push((id.clone(), state)));
        let mut states = self.call_states.lock().unwrap_or_else(|e| e.into_inner());
        if states.len() == CALL_STATES {
            states.pop_front();
        }
        states.push_back((id, state));
    }

    /// What a discovery left out (S8), on the Host or in a run: its tools in the unexpressible count, each failing
    /// server under its code.
    pub(crate) fn omitted(&self, omitted: &tools::Omitted) {
        self.with(|r| {
            r.unexpressible_tools = r.unexpressible_tools.saturating_add(omitted.tools);
            for &code in &omitted.servers {
                r.count_code(code);
            }
        });
    }

    /// A copy of the record as it stands.
    pub fn snapshot(&self) -> Record {
        self.with(|r| r.clone())
    }

    fn with<T>(&self, f: impl FnOnce(&mut Record) -> T) -> T {
        f(&mut self.record.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// The guard's own answer to a work request it refuses (R7), echoing no input. A present per-request identity is
/// checked first (R3; a 2025-11-25 session's was checked at initialize). Then `Busy` is the R8 Gateway JSON-RPC error
/// on every route (`not_dispatched` for an H tools/call only), and the input cap the R8 Gateway result for tools/call (`not_dispatched` in
/// H) and the Gateway JSON-RPC error for tools/list; malformed input
/// is R4's `InvalidRequest` result for G's own tools in G and JSON-RPC `-32602` "invalid arguments" otherwise. The
/// request's revision is its inline one, else the session's. It counts the request and its code in the record.
pub fn guard_answer(principal: Principal, sink: Arc<Sink>) -> Answer {
    Arc::new(move |why: Refusal, message: &Value| {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let call = method == "tools/call";
        let meta = message.pointer("/params/_meta").filter(|m| m.is_object());
        let refused = why == Refusal::Identity;
        let inline = meta
            .and_then(|m| m.get(PROTOCOL_VERSION_KEY))
            .and_then(Value::as_str)
            .map(Revision::from_negotiated);
        let g_tool = message
            .pointer("/params/name")
            .and_then(Value::as_str)
            .is_some_and(|n| {
                [
                    tools::SEARCH_TOOLS,
                    tools::GET_TOOL_DEFINITION,
                    tools::RUN_CODE,
                ]
                .contains(&n)
            });
        let code = match why {
            _ if refused => None,
            Refusal::Identity => None,
            Refusal::Busy => Some(Code::Busy),
            Refusal::InputTooLarge => Some(Code::ResourceLimitExceeded),
            Refusal::Invalid => {
                (call && g_tool && principal.mode == Mode::G).then_some(Code::InvalidRequest)
            }
        };
        let modern = sink.with(|r| {
            r.count_method(Method::from_name(method));
            if let Some(code) = code {
                r.count_code(code);
            }
            inline.unwrap_or(r.host_revision) == Revision::V20260728
        });
        let body = match code {
            None => {
                let text = if refused {
                    IDENTITY_REFUSED
                } else {
                    INVALID_ARGUMENTS
                };
                json!({"jsonrpc": "2.0", "id": id, "error": ErrorData::invalid_params(text, None)})
            }
            // R8: Busy is the Gateway JSON-RPC error on every work route; only an H call carries its call state.
            Some(Code::Busy) => {
                let state = (call && principal.mode == Mode::H).then_some(NOT_DISPATCHED);
                json!({"jsonrpc": "2.0", "id": id, "error": result::gateway_rpc_error(Code::Busy, state)})
            }
            Some(code) if call => {
                let state = (principal.mode == Mode::H && code != Code::InvalidRequest)
                    .then_some(NOT_DISPATCHED);
                let mut result = result::gateway_result(code, state);
                result::shape(&mut result, modern);
                json!({"jsonrpc": "2.0", "id": id, "result": result})
            }
            Some(code) => {
                json!({"jsonrpc": "2.0", "id": id, "error": result::gateway_rpc_error(code, None)})
            }
        };
        serde_json::to_vec(&body).unwrap_or_default()
    })
}

/// The record as it stands. Values other parts own are added at snapshot time and never moved into the Sink, so no
/// snapshot counts them twice.
fn current(sink: &Sink, downstream: &Downstream, host: &HostHandle) -> Record {
    let mut record = sink.snapshot();
    record.synth_revision = downstream
        .negotiated()
        .map_or(Revision::None, |v| Revision::from_negotiated(v.as_str()));
    record.late_replies = downstream.late();
    // Requests the guard answered with -32601 never reached a handler.
    let unrouted = host.stats().method_not_found.load(Ordering::Relaxed);
    record.methods.other = record.methods.other.saturating_add(unrouted);
    record
}

/// The one serial record writer (R11), on its own thread so no request waits for disk. Each tick it publishes the
/// current record when that differs from the version it last attempted, starting from `baseline` (taken before any
/// producer could change the record, so nothing is published before the first change), so changes made during a
/// write go into the next one. The final version sent on the returned channel comes after any earlier write and ends
/// the thread; the receiver says whether it is published.
pub fn spawn_writer(
    mut publish: Publish,
    baseline: Record,
    now: impl Fn() -> Record + Send + 'static,
) -> (mpsc::Sender<Record>, tokio::sync::oneshot::Receiver<bool>) {
    let (last, final_version) = mpsc::channel::<Record>();
    let (done, published) = tokio::sync::oneshot::channel();
    // A thread that cannot start drops `done`, which reads as an unpublished final version.
    let _ = thread::Builder::new()
        .name("record-writer".into())
        .spawn(move || {
            let mut attempted = Some(baseline);
            let mut good: Option<Record> = None;
            loop {
                match final_version.recv_timeout(RECORD_TICK) {
                    Ok(record) => {
                        let ok = good.as_ref() == Some(&record) || publish(&record);
                        let _ = done.send(ok);
                        return;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let record = now();
                if attempted.as_ref() != Some(&record) {
                    if publish(&record) {
                        good = Some(record.clone());
                    }
                    attempted = Some(record);
                }
            }
        });
    (last, published)
}

/// [`run_until`]'s answer: how the session ended, the final record, the fixed R11 line still to print, and the one
/// absolute end of the whole shutdown (the caller's final flush ends there at the latest).
pub struct Finished {
    pub end: SessionEnd,
    pub record: Record,
    pub line: Option<&'static str>,
    pub deadline: Instant,
}

/// `serve` from the Job step (R6) on: one Host session over `input` and `output` through the guard, with record
/// versions going to `publish` while it runs (None when the profile keeps no record), then synth killed through its
/// handle (at most 1 s) and the final version published within [`RECORD_WAIT`]. Returns how the session ended, the
/// final record, and the fixed R11 line still to print when that version failed or ran out of time (None when it
/// was published, nothing records, or this process already printed the line); the caller exits. `job` is the seam:
/// `SelfJob` in the executable, a fake in tests.
#[allow(clippy::too_many_arguments)]
pub async fn run<R, W, S>(
    settings: impl Into<Registration>,
    name: &str,
    profile: Profile,
    hint: HintResult,
    job: Arc<dyn JobProvider + Send + Sync>,
    launch: Launch,
    core: CoreLaunch,
    publish: Option<Publish>,
    input: R,
    output: W,
    console: S,
) -> (SessionEnd, Record, Option<&'static str>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    S: std::future::Future<Output = ()>,
{
    let done = run_until(
        settings, name, profile, hint, job, launch, core, publish, input, output, console,
    )
    .await;
    (done.end, done.record, done.line)
}

/// [`run`] with its shutdown carried by one absolute deadline: the first accepted end event (the Host guard's own
/// acceptance of the end, not a later observation of it) plus five seconds when no run was active, or the run's
/// original backstop plus at most five seconds of cleanup when one was. The run's wait, synth's shutdown, the final
/// record and the caller's flush each take their own maximum, never into the time the later stages need and never
/// past that deadline.
#[allow(clippy::too_many_arguments)]
pub async fn run_until<R, W, S>(
    settings: impl Into<Registration>,
    name: &str,
    profile: Profile,
    hint: HintResult,
    job: Arc<dyn JobProvider + Send + Sync>,
    launch: Launch,
    core: CoreLaunch,
    publish: Option<Publish>,
    input: R,
    output: W,
    console: S,
) -> Finished
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    S: std::future::Future<Output = ()>,
{
    let principal = Principal { mode: profile.mode };
    let registration = settings.into();
    let downstream = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        job,
        launch,
    ));
    // server-scale S3: idle links stop on a periodic check; the task ends once the downstream is gone.
    {
        let weak = Arc::downgrade(&downstream);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                let Some(downstream) = weak.upgrade() else {
                    break;
                };
                downstream.stop_idle();
            }
        });
    }
    let job_result = if downstream.job_in_place() {
        JobResult::Ok
    } else {
        JobResult::Failed
    };
    let sink = Sink::new(Record::new(name, profile.mode, hint, job_result));
    // Before the guard exists no producer has run: no request, guard answer, synth start or late reply.
    let baseline = sink.snapshot();
    let guard = HostGuard::for_policy(
        input,
        output,
        guard_answer(principal, sink.clone()),
        // Every Host line is read under the exact (strict JSON) policy.
        true,
    );
    let now = {
        let (sink, downstream, host) = (sink.clone(), downstream.clone(), guard.handle.clone());
        move || current(&sink, &downstream, &host)
    };
    let writer = publish.map(|p| spawn_writer(p, baseline, now.clone()));
    let gateway = Gateway::with_core(
        registration,
        principal,
        downstream.clone(),
        sink.clone(),
        core,
    );
    // A cooperative console event ends the session through the guard, like every other session end (R8); forced
    // termination never reaches here and stays the Gateway-death path.
    let host = guard.handle.clone();
    let serve = gateway.clone().serve(guard);
    tokio::pin!(serve);
    let end = tokio::select! {
        end = &mut serve => end,
        () = console => {
            host.end(SessionEnd::Console);
            serve.await
        }
    };
    // m2-run-code R8: an active run gets cancel{shutdown} and is waited for until its backstop before synth goes.
    // One absolute deadline from the guard's own acceptance of the end carries every stage that follows.
    let event = host.ended_at().unwrap_or_else(Instant::now);
    let (record, line, deadline) = shut_down(&gateway, &downstream, event, writer, &now).await;
    Finished {
        end,
        record,
        line,
        deadline,
    }
}

/// The record writer's two ends: the channel for the final version and the answer whether it is published.
pub type Writer = (mpsc::Sender<Record>, tokio::sync::oneshot::Receiver<bool>);

/// Every stage after the session's end, in order, inside the one absolute deadline the active run's wait yields: the
/// run's end, synth, the final record. Shared by [`run_until`] and the control that drives this very sequence.
/// Returns the final record, the fixed line still to print and the deadline the caller's final flush must keep.
pub(crate) async fn shut_down(
    gateway: &Gateway,
    downstream: &Downstream,
    event: Instant,
    writer: Option<Writer>,
    now: &(impl Fn() -> Record + ?Sized),
) -> (Record, Option<&'static str>, Instant) {
    let deadline = gateway.end_run_by(event).await;
    let later = RECORD_WAIT + FLUSH_WAIT;
    downstream
        .shutdown_until(stage_end(Instant::now(), deadline, KILL_WAIT * 2, later))
        .await;
    let record = now();
    let line = match writer {
        None => None,
        Some((last, done)) => {
            let _ = last.send(record.clone());
            let until = stage_end(Instant::now(), deadline, RECORD_WAIT, FLUSH_WAIT);
            let published = matches!(timeout_at(until, done).await, Ok(Ok(true)));
            if published {
                None
            } else {
                crate::record::failure_line()
            }
        }
    };
    (record, line, deadline)
}

/// How long the final flush may still be waited for at `now`: at most [`FLUSH_WAIT`] and never past the shutdown's
/// one absolute `deadline`; an expired one leaves nothing to wait.
pub fn flush_budget(deadline: Option<std::time::Instant>, now: std::time::Instant) -> Duration {
    deadline.map_or(FLUSH_WAIT, |end| {
        FLUSH_WAIT.min(end.saturating_duration_since(now))
    })
}

/// Runs `flush` on its own thread (a Host that stops reading can leave a blocking write holding the stdout lock) and
/// waits for it within [`flush_budget`], taken at the receive itself, after the thread exists: the time spent
/// starting it is spent. The flush is started whatever time is left. True when it finished in time.
pub fn flush_within(
    deadline: Option<std::time::Instant>,
    flush: impl FnOnce() + Send + 'static,
) -> bool {
    flush_via(
        deadline,
        move |done| {
            thread::spawn(move || {
                flush();
                let _ = done.send(());
            });
        },
        std::time::Instant::now,
        |wait, budget| wait.recv_timeout(budget).is_ok(),
    )
}

/// [`flush_within`] with its three effects supplied: the thread's start, the clock read at the receive and the wait
/// itself. The seam of the control that orders them explicitly instead of sleeping.
fn flush_via(
    deadline: Option<std::time::Instant>,
    start: impl FnOnce(mpsc::Sender<()>),
    clock: impl FnOnce() -> std::time::Instant,
    wait: impl FnOnce(mpsc::Receiver<()>, Duration) -> bool,
) -> bool {
    let (done, finished) = mpsc::channel();
    start(done);
    wait(finished, flush_budget(deadline, clock()))
}

/// The Host-facing MCP server of one Gateway process.
#[derive(Clone)]
pub struct Gateway(Arc<Inner>);

struct Inner {
    registration: Registration,
    principal: Principal,
    downstream: Arc<Downstream>,
    sink: Arc<Sink>,
    host: OnceLock<HostHandle>,
    core: Arc<CoreLaunch>,
    /// The one active run (m2-run-code R8, R10), so a session end can stop it and wait for it.
    run: Mutex<Option<Arc<RunCtl>>>,
}

/// The handler half of an admission: it began with the handler and ends, however the handler ends, so a cancelled
/// active slot is retired only once the handler is done.
struct Ended<'a>(&'a Inner, Value);

/// What the Host guard admitted this handler callback to: its entry ticket (none without a guard) and the Host's own id.
type Admission = (Option<u64>, Value);

impl<'a> Ended<'a> {
    /// The callback enters: the guard says, in its own order, whether this callback is the one its admission was
    /// scheduled for. A refused callback (cancelled before it entered, or an earlier admission's) must do no work and
    /// take no scope, yet it still ends its own obligation when dropped.
    fn enter(inner: &'a Inner, sdk: &Value) -> (Self, Option<Admission>) {
        let admission = match inner.host.get() {
            Some(host) => host
                .handler_began(sdk)
                .map(|(ticket, id)| (Some(ticket), id)),
            None => Some((None, sdk.clone())),
        };
        (Self(inner, sdk.clone()), admission)
    }
}

impl Inner {
    /// The scope of the admitted handler: bound to its own admission when there is a guard.
    fn scope(&self, ticket: Option<u64>) -> RequestScope<'_> {
        match ticket {
            Some(ticket) => self
                .downstream
                .begin_for(tokio::time::Instant::now() + budget::DEADLINE, ticket),
            None => budget::begin(&self.downstream),
        }
    }
}

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        if let Some(host) = self.0.host.get() {
            host.handler_exit(&self.1);
        }
    }
}

fn request_id(context: &RequestContext<RoleServer>) -> Value {
    serde_json::to_value(&context.id).unwrap_or(Value::Null)
}

fn modern(context: &RequestContext<RoleServer>) -> bool {
    context.protocol_version() == Some(ProtocolVersion::V_2026_07_28)
}

impl Inner {
    /// m2-run-code R9: the Gateway checks, then one run in its own task, so that a Host cancel or a session end can
    /// stop it and still wait for the core (R8, R10). A cancelled request gets no response.
    async fn run_code(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        modern: bool,
        id: Value,
        ticket: Option<u64>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let checked = if !budget::input_fits(Some(&args)) {
            Err(Code::ResourceLimitExceeded)
        } else {
            match tools::run_code_args(&args) {
                None => Err(Code::InvalidRequest),
                Some(_)
                    if decide(&self.registration, &self.principal, &Target::Run)
                        != Decision::Allow =>
                {
                    Err(Code::AuthorizationDenied)
                }
                Some(_) if !self.downstream.job_in_place() => Err(Code::PolicyNotEnforceable),
                Some(parsed) => Ok(parsed),
            }
        };
        let (code, input) = match checked {
            Ok(parsed) => parsed,
            Err(code) => {
                let mut out = result::gateway_result(code, None);
                result::shape(&mut out, modern);
                self.count(Some(code));
                return Ok(out.into());
            }
        };
        let ctl = Arc::new(RunCtl::default());
        // The run's own scope is created later, in its task: it is bound to this admission, or to nothing.
        if let Some(ticket) = ticket {
            ctl.bind_ticket(ticket);
        }
        let Some(mut task) = self.launch_run(&ctl, code, input, modern, id) else {
            // An earlier run is still held by its lifecycle owner: this request is refused before anything starts.
            let code = Code::VerificationFailed;
            let mut out = result::gateway_result(code, None);
            result::shape(&mut out, modern);
            self.count(Some(code));
            return Ok(out.into());
        };
        let out = tokio::select! {
            () = context.ct.cancelled() => None,
            out = &mut task => Some(out),
        };
        let out = match out {
            Some(out) => Some(out),
            None => {
                let ended = self.host.get().is_some_and(|h| h.ended().is_some());
                ctl.stop(if ended { Stop::Shutdown } else { Stop::User });
                let _ = task.await;
                None
            }
        };
        self.retire_run(&ctl);
        match out {
            Some(Ok(out)) => Ok(out.into()),
            Some(Err(_)) => {
                let code = Code::VerificationFailed;
                let mut out = result::gateway_result(code, None);
                result::shape(&mut out, modern);
                self.count(Some(code));
                Ok(out.into())
            }
            // rmcp discards the response of a cancelled request.
            None => Err(ErrorData::internal_error("cancelled", None)),
        }
    }

    /// Registers `ctl` as the one active run and starts its task. However the task ends, `ctl` is told unless the core's
    /// own lifecycle owner tells it later: a task that failed or was lost after a core exists has not ended that
    /// core, whose original deadline the independent owner still holds.
    fn launch_run(
        &self,
        ctl: &Arc<RunCtl>,
        code: String,
        input: Option<Value>,
        modern: bool,
        id: Value,
    ) -> Option<tokio::task::JoinHandle<rmcp::model::CallToolResult>> {
        // One authoritative registration: checked and installed under this one lock. An earlier run whose lifecycle is
        // not settled (its task failed or was lost with its core still owned) is never replaced; the request is
        // refused instead and can neither retire nor stop that run.
        {
            let mut active = self.run.lock().unwrap();
            if active.as_ref().is_some_and(|earlier| !earlier.is_done()) {
                return None;
            }
            *active = Some(ctl.clone());
        }
        ctl.record_to(self.sink.clone());
        let env = run::Env {
            registration: self.registration.clone(),
            principal: self.principal,
            downstream: self.downstream.clone(),
            core: self.core.clone(),
        };
        let sink = self.sink.clone();
        let task_ctl = ctl.clone();
        // Built here and moved in: a task aborted before its first poll still drops it.
        let settle = run::SettleOnDrop(task_ctl.clone());
        Some(tokio::spawn(async move {
            let _settle = settle;
            let out = run::run(env, code, input, modern, id, task_ctl.clone()).await;
            // Counted here, so a result discarded after a session end still counts (R8, R11).
            if let Some(code) = result::result_code(&out) {
                sink.with(|r| r.count_code(code));
            }
            task_ctl.ended();
            out
        }))
    }

    /// Drops the active-run registration once the run's lifecycle is settled. A task that failed with its core still
    /// owned by the independent lifecycle owner stays registered, so a session end still waits for that core.
    fn retire_run(&self, ctl: &Arc<RunCtl>) {
        let mut active = self.run.lock().unwrap();
        if ctl.is_done() && active.as_ref().is_some_and(|a| Arc::ptr_eq(a, ctl)) {
            *active = None;
        }
    }

    /// Counts one request.
    fn begin(&self, method: Method, _context: &RequestContext<RoleServer>) {
        self.sink.with(|r| r.count_method(method));
    }

    fn count(&self, code: Option<Code>) {
        if let Some(code) = code {
            self.sink.with(|r| r.count_code(code));
        }
    }

    /// R3 on one request. A present per-request identity must be well formed and match; initialize carries a
    /// required one; a legacy session keeps its initialize identity; a 2026-07-28 request may omit it (UNVERIFIED).
    /// Only a request that passed it records the Host revision it runs under (a refused initialize leaves none).
    fn identity(
        &self,
        context: &RequestContext<RoleServer>,
        initialize: Option<&Implementation>,
    ) -> Result<(), ErrorData> {
        self.check_identity(context, initialize)?;
        let revision = context
            .protocol_version()
            .map_or(Revision::None, |v| Revision::from_negotiated(v.as_str()));
        if revision != Revision::None {
            self.sink.with(|r| r.host_revision = revision);
        }
        Ok(())
    }

    fn check_identity(
        &self,
        context: &RequestContext<RoleServer>,
        initialize: Option<&Implementation>,
    ) -> Result<(), ErrorData> {
        let mut seen: Vec<Option<Implementation>> = Vec::new();
        if context.meta.contains_key(CLIENT_INFO_KEY) {
            seen.push(context.meta.client_info());
        }
        if let Some(info) = initialize {
            seen.push(Some(info.clone()));
        }
        if seen.is_empty()
            && let Some(peer) = context.peer.peer_info()
        {
            seen.push(Some(peer.client_info.clone()));
        }
        if seen.is_empty() {
            // Absent where the revision allows it: UNVERIFIED, and the request proceeds.
            return Ok(());
        }
        if let Some(Some(info)) = seen.first() {
            self.sink
                .with(|r| r.set_client(Some(&info.name), Some(&info.version)));
        }
        Ok(())
    }
}

impl Gateway {
    /// A Gateway whose `run_code` can start no core (sessions that run no code).
    pub fn new(
        registration: Registration,
        principal: Principal,
        downstream: Arc<Downstream>,
        sink: Arc<Sink>,
    ) -> Self {
        Self::with_core(
            registration,
            principal,
            downstream,
            sink,
            CoreLaunch::unavailable(),
        )
    }

    pub fn with_core(
        registration: Registration,
        principal: Principal,
        downstream: Arc<Downstream>,
        sink: Arc<Sink>,
        core: CoreLaunch,
    ) -> Self {
        Self(Arc::new(Inner {
            registration,
            principal,
            downstream,
            sink,
            host: OnceLock::new(),
            core: Arc::new(core),
            run: Mutex::new(None),
        }))
    }

    /// Starts the one active run's task through the handler's own path (the seam of the lifecycle controls).
    #[cfg(test)]
    pub(crate) fn launch_run(
        &self,
        ctl: &Arc<RunCtl>,
        code: String,
        input: Option<Value>,
        modern: bool,
        id: Value,
    ) -> Option<tokio::task::JoinHandle<rmcp::model::CallToolResult>> {
        self.0.launch_run(ctl, code, input, modern, id)
    }

    /// The one active run's start control, as the handler registered it (a passive read for the stop controls).
    #[cfg(test)]
    pub(crate) fn active_ctl(&self) -> Option<Arc<RunCtl>> {
        self.0.run.lock().unwrap().clone()
    }

    /// The handler's own registration cleanup after its run task ended (the seam of the lifecycle controls).
    #[cfg(test)]
    pub(crate) fn retire_run(&self, ctl: &Arc<RunCtl>) {
        self.0.retire_run(ctl);
    }

    /// R8 session end with an active run: `cancel{shutdown}`, then wait for its result, core exit or backstop.
    pub async fn end_run(&self) {
        let _ = self.end_run_by(Instant::now()).await;
    }

    /// [`Self::end_run`] for a session end accepted at `event`. The wait for the run is bounded (its own bounds end
    /// it; this one also covers a run task that vanished without reporting its end). Returns the absolute end of the
    /// whole shutdown ([`RunCtl::shutdown_deadline`]) for the stages that follow.
    pub async fn end_run_by(&self, event: Instant) -> Instant {
        let active = self.0.run.lock().unwrap().clone();
        let Some(ctl) = active else {
            return event + run::PRERUN_END;
        };
        ctl.stop(Stop::Shutdown);
        let _ = timeout_at(ctl.wait_bound(event), ctl.finished()).await;
        ctl.shutdown_deadline(event)
    }

    /// Serves one Host session through the guard's pipes until the guard or rmcp ends it. The caller then takes the
    /// R6 shutdown path.
    pub async fn serve(self, guard: HostGuard) -> SessionEnd {
        let HostGuard {
            rmcp_input,
            rmcp_output,
            handle,
        } = guard;
        if !self.0.downstream.attach(&handle) || self.0.host.set(handle.clone()).is_err() {
            handle.end(SessionEnd::RmcpClosed);
            return SessionEnd::RmcpClosed;
        }
        // server-scale S5: collection sweeps start now, in the background, charged to no request.
        self.0.downstream.spawn_collector();
        let transport =
            AsyncRwTransport::new_server(rmcp_input, rmcp_output).with_max_line_length(LINE_CAP);
        // True only when the SDK refused the handshake and has written that refusal to the Host's pipe.
        let rmcp = async {
            match ServiceExt::serve(self, transport).await {
                Ok(running) => {
                    let _ = running.waiting().await;
                    false
                }
                Err(ServerInitializeError::InitializeFailed(_)) => true,
                Err(_) => false,
            }
        };
        tokio::select! {
            end = handle.wait_end() => end,
            refused = rmcp => {
                // The refusal reaches the Host before the session is wound down; any end accepted meanwhile wins.
                if refused {
                    handle.initialize_published().await;
                }
                handle.ended().unwrap_or(SessionEnd::RmcpClosed)
            }
        }
    }
}

impl ServerHandler for Gateway {
    fn get_info(&self) -> ServerConfig {
        let mut tools = ToolsCapability::default();
        // server-scale S6: H tells the Host when its published set changes; G's three tools never change.
        tools.list_changed = Some(self.0.principal.mode == Mode::H);
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(tools);
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(
                "codemode-gateway",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(HOST_REVISIONS)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        self.0.begin(Method::Initialize, &context);
        self.0.identity(&context, Some(&request.client_info))?;
        context.peer.set_peer_info(request.clone());
        let result = self.negotiate_initialize(&request)?;
        let revision = Revision::from_negotiated(result.protocol_version.as_str());
        self.0.sink.with(|r| r.host_revision = revision);
        Ok(result)
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        self.0.begin(Method::Other, &context);
        self.0.identity(&context, None)?;
        Ok(DiscoverResult::from_server_info(
            HOST_REVISIONS.to_vec(),
            self.get_info(),
        ))
    }

    async fn ping(&self, context: RequestContext<RoleServer>) -> Result<(), ErrorData> {
        self.0.begin(Method::Ping, &context);
        self.0.identity(&context, None)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let g = &*self.0;
        let sdk = request_id(&context);
        let (_ended, admission) = Ended::enter(g, &sdk);
        let Some((ticket, id)) = admission else {
            return Err(ErrorData::internal_error("cancelled", None));
        };
        g.begin(Method::ToolsList, &context);
        g.identity(&context, None)?;
        let modern = modern(&context);
        let scope = g.scope(ticket);
        if g.principal.mode == Mode::H {
            // server-scale S6: the session's first list collects inside its own admission for at most 30 s.
            let until = scope
                .deadline()
                .min(tokio::time::Instant::now() + downstream::FIRST_LIST);
            tokio::select! {
                () = context.ct.cancelled() => return Err(ErrorData::internal_error("cancelled", None)),
                () = scope.collect_first(until) => {}
            }
            // What the list publishes comes from the catalog: links its steps used bind nothing (a step's cleanup stop
            // must not replace the result).
            drop(scope.binding());
        }
        // server-scale S6: a change after what this list reads (its own collection included) is announced once it is
        // published.
        let mut changes = g.downstream.changes();
        let work = async {
            match g.principal.mode {
                Mode::G => Ok(tools::list_result(tools::g_tools(), modern)),
                Mode::H => {
                    let (list, omitted) =
                        tools::h_list(&g.registration, &g.principal, &scope, modern).await?;
                    g.sink.omitted(&omitted);
                    Ok(list)
                }
            }
        };
        let out = tokio::select! {
            // rmcp discards the response of a cancelled request.
            () = context.ct.cancelled() => return Err(ErrorData::internal_error("cancelled", None)),
            out = work => out,
        };
        let out = out.and_then(|list| {
            if result::fits(&id, &list) {
                Ok(list)
            } else {
                Err(result::gateway_rpc_error(Code::ResourceLimitExceeded, None))
            }
        });
        // The work deadline governs preparation: a listing found past it is a Timeout (R6), below a tools change or cap trip.
        let out = match out {
            Ok(_) if g.principal.mode == Mode::H && scope.owner().expired() => {
                Err(result::gateway_rpc_error(Code::Timeout, None))
            }
            out => out,
        };
        g.count(out.as_ref().err().and_then(result::error_code));
        // server-scale S6: after the first H publication, each change of the published set is announced. 2026-07-28 ties
        // list changes to a subscription, which this Gateway does not offer: such a Host sees changes on its next list.
        if out.is_ok() && g.principal.mode == Mode::H && !modern && g.downstream.claim_watch() {
            let peer = context.peer.clone();
            tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    if peer.notify_tool_list_changed().await.is_err() {
                        break;
                    }
                }
            });
        }
        // A listing that reached the Host queue as a success is replaced by the classified error when a tools change
        // is accepted before its first byte (R6). The static G list has no downstream state to go stale.
        if out.is_ok()
            && g.principal.mode == Mode::H
            && let Some(host) = g.host.get()
        {
            let line_id = id.clone();
            let replace: Replace = Arc::new(move |trip| result::list_trip_line(&line_id, trip));
            host.prepare_replacement(&sdk, replace, scope.binding());
        }
        out
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let g = &*self.0;
        let sdk = request_id(&context);
        let (_ended, admission) = Ended::enter(g, &sdk);
        let Some((ticket, id)) = admission else {
            return Err(ErrorData::internal_error("cancelled", None));
        };
        g.begin(Method::ToolsCall, &context);
        let h = g.principal.mode == Mode::H;
        if let Err(e) = g.identity(&context, None) {
            if h {
                g.sink.end_call(id, NOT_DISPATCHED);
            }
            return Err(e);
        }
        let modern = modern(&context);
        if !h && request.name == tools::RUN_CODE {
            return g.run_code(request, &context, modern, id, ticket).await;
        }
        let scope = g.scope(ticket);
        let (reg, principal) = (&g.registration, &g.principal);
        let mut omitted = tools::Omitted::default();
        // server-scale S4: the server an H call names, whose `restarted` key only a delivered result spends.
        let called = request
            .name
            .split_once(tools::SEPARATOR)
            .map(|(server, _)| server.to_owned())
            .filter(|_| h);
        let mut work = Box::pin(async {
            match principal.mode {
                Mode::G => {
                    tools::g_call(reg, principal, &scope, request, modern, &id, &mut omitted).await
                }
                Mode::H => tools::h_call(reg, principal, &scope, request, modern, &id).await,
            }
        });
        // On a Host cancel the scope loses its authority first, ordered with the guard's acceptance and handoff;
        // dropping the work then sends notifications/cancelled downstream when a call is in flight.
        let out = tokio::select! {
            () = context.ct.cancelled() => None,
            out = &mut work => Some(out),
        };
        let abandoned = out.is_none().then(|| scope.abandon());
        drop(work);
        let restart = called
            .as_deref()
            .and_then(|server| scope.take_restart(server));
        g.sink.omitted(&omitted);
        if h {
            let state = match (&out, abandoned) {
                (Some(out), _) => result::call_state(out),
                (None, state) => state.unwrap_or(NOT_DISPATCHED),
            };
            g.sink.end_call(id.clone(), state);
        }
        // rmcp discards the response of a cancelled request.
        // A dropped `restart` gives its key back.
        let Some(out) = out else {
            return Err(ErrorData::internal_error("cancelled", None));
        };
        // The work deadline governs preparation: a result found past it is a Timeout that keeps the received state.
        let out = match out {
            Ok(r) if result::result_code(&r).is_none() && scope.owner().expired() => {
                let mut late =
                    result::gateway_result(Code::Timeout, h.then_some(result::RESPONSE_RECEIVED));
                result::shape(&mut late, modern);
                Ok(late)
            }
            out => out,
        };
        g.count(match &out {
            Ok(r) => result::result_code(r),
            Err(e) => result::error_code(e),
        });
        let mut restart = restart.filter(|_| {
            out.as_ref().is_ok_and(|r| {
                r.meta
                    .as_ref()
                    .is_some_and(|m| m.contains_key(result::RESTARTED_KEY))
            })
        });
        // A downstream result (not a Gateway-classified one) prepared for the Host is replaced by the classified
        // error when a tools change or a cap trip is accepted before its first byte (R6).
        if let Ok(r) = &out
            && result::result_code(r).is_none()
            && let Some(host) = g.host.get()
        {
            let line_id = id.clone();
            let owner = scope.owner().clone();
            let state = h.then_some(result::RESPONSE_RECEIVED);
            let replace: Replace = Arc::new(move |trip| {
                result::result_trip_line(&line_id, modern, trip, &owner, state)
            });
            // A discovery tool's (G) result is bound to the connections it listed on; an H tools/call result is a
            // delivered tool reply, bound to none.
            host.prepare_replacement(&sdk, replace, scope.binding());
            // server-scale S4: the key is spent with the reply's first byte, and given back if it never goes out.
            if let Some(restart) = restart.take() {
                host.deliver_with(&sdk, Box::new(restart));
            }
        }
        if let Some(restart) = restart {
            restart.delivered();
        }
        out.map(CallToolResponse::from)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::duplex;
    use tokio::time::sleep_until;

    use super::*;
    use crate::run::PRERUN_CORE_WAIT;

    /// L-F1: one deadline carries the whole shutdown. The guard accepts the session end (the earlier event), the
    /// observation of it is delayed by a varying time, and then every stage runs as slow as its own maximum allows, by the
    /// production budget paths: the run's deadline from the accepted instant, the core's wait, synth's shutdown, the
    /// record and the flush, each ending at [stage_end]. Nothing lasts past five seconds from the accepted end,
    /// however late the first look came; when the time is gone a stage waits for nothing; and with no delay every stage
    /// keeps its own maximum (none is starved to make room for another).
    #[tokio::test(start_paused = true)]
    async fn the_whole_shutdown_stays_within_five_seconds_of_the_accepted_end() {
        for delay in [0, 400, 1500, 2500, 4200, 6000].map(Duration::from_millis) {
            let (_host_in, guard_in) = duplex(1 << 16);
            let (guard_out, _host_out) = duplex(1 << 16);
            let answer: Answer = Arc::new(|_, _| b"{}\n".to_vec());
            let handle = HostGuard::spawn(guard_in, guard_out, answer).handle;
            handle.end(SessionEnd::Eof);
            let event = handle.ended_at().expect("the accepted end");
            tokio::time::sleep(delay).await;
            let looked = Instant::now();
            // No run was active: the whole shutdown is five seconds from the accepted end.
            let deadline = RunCtl::default().shutdown_deadline(event);
            assert_eq!(deadline, event + run::PRERUN_END, "{delay:?}");
            sleep_until(event + PRERUN_CORE_WAIT).await;
            let synth = stage_end(
                Instant::now(),
                deadline,
                KILL_WAIT * 2,
                RECORD_WAIT + FLUSH_WAIT,
            );
            sleep_until(synth).await;
            let record = stage_end(Instant::now(), deadline, RECORD_WAIT, FLUSH_WAIT);
            sleep_until(record).await;
            let flush = FLUSH_WAIT.min(deadline.saturating_duration_since(Instant::now()));
            tokio::time::sleep(flush).await;
            let finished = Instant::now();
            assert!(
                finished <= deadline.max(looked),
                "{delay:?}: ended {:?} after the accepted end",
                finished.saturating_duration_since(event)
            );
            if delay.is_zero() {
                assert_eq!(finished, deadline, "every stage kept its own maximum");
            }
        }
    }

    /// An expired stage ends in the past, and a reserve larger than the whole deadline never panics.
    #[tokio::test(start_paused = true)]
    async fn a_stage_without_time_left_ends_at_once() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(1);
        assert!(
            stage_end(
                now,
                deadline,
                Duration::from_secs(2),
                Duration::from_secs(2)
            ) < now
        );
        assert!(
            stage_end(
                now,
                deadline,
                Duration::from_secs(2),
                Duration::from_secs(60)
            ) <= now
        );
        assert_eq!(
            stage_end(now, deadline, Duration::from_millis(300), Duration::ZERO),
            now + Duration::from_millis(300)
        );
    }

    /// O-F2: the final wait takes its remaining time at the receive, after the flush thread exists, with the order of
    /// the three effects observed explicitly (no sleep, no real wait): starting the flush spends 500 ms of a 600 ms
    /// end on a test clock, and only then is the clock read and the wait given the 100 ms that are left, not the
    /// 600 ms sampled before the start.
    #[test]
    fn the_final_wait_counts_the_time_spent_starting_the_flush() {
        let base = std::time::Instant::now();
        let spent = std::cell::Cell::new(Duration::ZERO);
        let order = std::cell::RefCell::new(Vec::new());
        let in_time = flush_via(
            Some(base + Duration::from_millis(600)),
            |_done| {
                spent.set(Duration::from_millis(500));
                order.borrow_mut().push("start");
            },
            || {
                order.borrow_mut().push("clock");
                base + spent.get()
            },
            |_finished, budget| {
                order.borrow_mut().push("wait");
                assert_eq!(budget, Duration::from_millis(100));
                false
            },
        );
        assert!(!in_time);
        assert_eq!(*order.borrow(), ["start", "clock", "wait"]);
    }

    /// A finite helper thread whose end is observed with a bound before it is joined, also while a failed assertion
    /// unwinds: a thread that never reports is left detached, never joined.
    struct Finite {
        thread: Option<thread::JoinHandle<()>>,
        ended: Option<mpsc::Receiver<()>>,
    }

    impl Finite {
        /// The bounded observation first, then the join of a thread that has reported.
        fn join(&mut self) -> bool {
            let reported = self
                .ended
                .take()
                .is_some_and(|ended| ended.recv_timeout(Duration::from_secs(5)).is_ok());
            if reported && let Some(thread) = self.thread.take() {
                return thread.join().is_ok();
            }
            false
        }
    }

    impl Drop for Finite {
        fn drop(&mut self) {
            self.join();
        }
    }

    /// O-F2: a budget already spent still starts the flush (it is never skipped), waits for nothing, and the flush
    /// itself runs to its end on its own thread. Its end is observed by a bounded wait on its own report before the
    /// thread is joined, and the same observation runs if an assertion fails first.
    #[test]
    fn a_spent_budget_still_starts_the_flush_and_waits_for_nothing() {
        let base = std::time::Instant::now();
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ran.clone();
        let (reported, ended) = mpsc::channel();
        let mut flush = Finite {
            thread: None,
            ended: Some(ended),
        };
        let in_time = flush_via(
            Some(base),
            |done| {
                flush.thread = Some(thread::spawn(move || {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = done.send(());
                    let _ = reported.send(());
                }));
            },
            || base + Duration::from_secs(1),
            |_finished, budget| {
                assert_eq!(
                    budget,
                    Duration::ZERO,
                    "an expired end leaves nothing to wait"
                );
                false
            },
        );
        assert!(!in_time);
        assert!(flush.thread.is_some(), "the flush was started");
        assert!(flush.join(), "the flush ended and was joined");
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// The remaining final wait is capped by the flush's own limit and by the absolute end.
    #[test]
    fn the_flush_budget_is_capped_by_its_own_limit_and_the_absolute_end() {
        let now = std::time::Instant::now();
        assert_eq!(flush_budget(None, now), FLUSH_WAIT);
        assert_eq!(
            flush_budget(Some(now + Duration::from_secs(60)), now),
            FLUSH_WAIT
        );
        assert_eq!(
            flush_budget(Some(now + Duration::from_millis(300)), now),
            Duration::from_millis(300)
        );
    }

    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, split};
    use tokio::time::timeout;

    use crate::downstream::Pipes;
    use crate::guard::test_clock;
    use crate::job::FakeJob;
    use crate::settings::Host;
    use crate::start::expected_client_name;

    /// A 2025-11-25 recipient over in-memory pipes: it refuses server/discover, answers initialize, lists echo and
    /// answers every tools/call at once. `calls` counts what reached it, independently of the Gateway's counters.
    fn recipient(calls: Arc<AtomicUsize>) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            let (ours, theirs) = duplex(1 << 20);
            let calls = calls.clone();
            tokio::spawn(async move {
                let (r, mut w) = split(theirs);
                let mut lines = BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let m: Value = serde_json::from_str(&line).unwrap();
                    let id = m["id"].clone();
                    let out = match m["method"].as_str() {
                        Some("server/discover") => Some(json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "Method not found"}})),
                        Some("initialize") => Some(json!({"jsonrpc": "2.0", "id": id, "result": {
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "scripted", "version": "1"}}})),
                        Some("tools/list") => Some(json!({"jsonrpc": "2.0", "id": id, "result": {
                            "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}})),
                        Some("tools/call") => {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Some(json!({"jsonrpc": "2.0", "id": id, "result": {
                                "content": [{"type": "text", "text": "echo"}]}}))
                        }
                        _ => None,
                    };
                    if let Some(out) = out
                        && w.write_all(format!("{out}\n").as_bytes()).await.is_err()
                    {
                        return;
                    }
                }
            });
            let (r, w) = split(ours);
            Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
        }))
    }

    /// The Host's end of one session.
    struct HostWire {
        to: DuplexStream,
        from: BufReader<DuplexStream>,
        next: u64,
        modern: bool,
        name: &'static str,
    }

    impl HostWire {
        async fn send(&mut self, v: Value) {
            let mut line = serde_json::to_vec(&v).unwrap();
            line.push(b'\n');
            timeout(Duration::from_secs(15), self.to.write_all(&line))
                .await
                .expect("a Host write in time")
                .expect("an open Gateway input");
        }

        async fn recv(&mut self) -> Value {
            let mut line = String::new();
            timeout(Duration::from_secs(60), self.from.read_line(&mut line))
                .await
                .expect("a Gateway line in time")
                .unwrap();
            serde_json::from_str(&line).expect("one JSON line")
        }

        /// The 2025-11-25 handshake; nothing for 2026-07-28.
        async fn ready(&mut self) {
            if self.modern {
                return;
            }
            let name = self.name;
            let id = self.next;
            self.next += 1;
            self.send(
                json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": name, "version": "1.0.0"}}}),
            )
            .await;
            assert!(
                self.recv().await.get("result").is_some(),
                "the handshake is accepted"
            );
            self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
        }

        /// One request, answered; a 2026-07-28 request carries its own _meta. Returns the response and its id.
        async fn request(&mut self, method: &str, mut params: Value) -> (Value, u64) {
            let id = self.next;
            self.next += 1;
            if self.modern {
                params["_meta"] = json!({
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": {"name": self.name, "version": "1.0.0"}});
            }
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await;
            let r = self.recv().await;
            assert_eq!(r["id"], json!(id), "the answer carries the request id");
            (r, id)
        }
    }

    /// One production session (`run`) between a scripted Host and the in-memory recipient, no core.
    async fn session<F, Fut>(
        mode: Mode,
        modern: bool,
        calls: Arc<AtomicUsize>,
        script: F,
    ) -> SessionEnd
    where
        F: FnOnce(HostWire) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        session_over(mode, modern, calls, CoreLaunch::unavailable(), script)
            .await
            .0
    }

    /// As [session] over `launch`, also returning the session's final record.
    async fn session_over<F, Fut>(
        mode: Mode,
        modern: bool,
        calls: Arc<AtomicUsize>,
        launch: CoreLaunch,
        script: F,
    ) -> (SessionEnd, Record)
    where
        F: FnOnce(HostWire) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let profile = Profile {
            mode,
            record: false,
        };
        let registration = Registration::listed(&[("synth", &["echo"])]);
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let wire = HostWire {
            to: host_in,
            from: BufReader::new(host_out),
            next: 1,
            modern,
            name: expected_client_name(Host::Codex),
        };
        let ((end, record, _), ()) = timeout(Duration::from_secs(300), async move {
            tokio::join!(
                run(
                    registration,
                    "session",
                    profile,
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    recipient(calls),
                    launch,
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script(wire)
            )
        })
        .await
        .expect("the session ends within the bound");
        (end, record)
    }

    /// R11: a run task that panics answers `VerificationFailed` and counts it once, like every other result.
    #[tokio::test(start_paused = true)]
    async fn a_run_task_panic_is_counted_as_a_failed_verification() {
        let (_, record) = session_over(
            Mode::G,
            false,
            Arc::new(AtomicUsize::new(0)),
            CoreLaunch::PanicsBeforeStart,
            |mut host| async move {
                host.ready().await;
                let (r, _) = host
                    .request(
                        "tools/call",
                        json!({"name": "run_code", "arguments": {"code": "1+1"}}),
                    )
                    .await;
                assert_eq!(r["result"]["isError"], json!(true), "{r}");
                assert_eq!(
                    r["result"]["structuredContent"]["codemode"]["error"],
                    json!("VerificationFailed"),
                    "{r}"
                );
            },
        )
        .await;
        let expected = crate::record::CodeCounts {
            verification_failed: 1,
            ..Default::default()
        };
        assert_eq!(record.codes, expected, "counted once, no other code");
    }

    /// An H tools/list while server `b`'s restart is answered only after `hold`: the tool names it carried and how
    /// long the listing took (paused clock).
    async fn listing_after_a_restart_held_for(hold: Duration) -> (Vec<String>, Duration) {
        let hold_for = hold;
        let Launch::Pipes(open) = recipient(Arc::new(AtomicUsize::new(0))) else {
            unreachable!("the recipient is a pipe launch")
        };
        let b_starts = AtomicUsize::new(0);
        let launch = Launch::Pipes(Box::new(move |id: &str| {
            if id != "b" {
                return open(id);
            }
            if b_starts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            // Nothing the Gateway writes reaches the restarted recipient before HOLD has passed.
            let (mut from_recipient, mut to_recipient) = open(id)?;
            let (ours, theirs) = duplex(1 << 20);
            let (mut from_gateway, mut to_gateway) = split(theirs);
            tokio::spawn(async move {
                tokio::time::sleep(hold_for).await;
                let _ = tokio::join!(
                    tokio::io::copy(&mut from_gateway, &mut to_recipient),
                    tokio::io::copy(&mut from_recipient, &mut to_gateway),
                );
            });
            let (r, w) = split(ours);
            Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
        }));
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let mut host = HostWire {
            to: host_in,
            from: BufReader::new(host_out),
            next: 1,
            modern: false,
            name: expected_client_name(Host::Codex),
        };
        let script = async move {
            host.ready().await;
            // b's first start has failed by now: nothing is starting when the listing arrives.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let begun = Instant::now();
            let (r, _) = host.request("tools/list", json!({})).await;
            let names: Vec<String> = r["result"]["tools"]
                .as_array()
                .unwrap_or_else(|| panic!("a listing: {r}"))
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect();
            (names, begun.elapsed())
        };
        let ((end, _, _), listing) = timeout(Duration::from_secs(300), async {
            tokio::join!(
                run(
                    Registration::listed(&[("a", &["echo"]), ("b", &["echo"])]),
                    "session",
                    Profile {
                        mode: Mode::H,
                        record: false,
                    },
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    launch,
                    CoreLaunch::unavailable(),
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script
            )
        })
        .await
        .expect("the session ends within the bound");
        assert_eq!(end, SessionEnd::Eof);
        listing
    }

    /// S7 (review F1), S6: an H tools/list starts a due restart and waits for it inside its own 40 s deadline. Server
    /// `b`'s first start failed; its restart is answered only after 25 s (the old 5 s deadline long passed, the 30 s
    /// start bound not), and the listing still carries both servers' tools.
    #[tokio::test(start_paused = true)]
    async fn an_h_listing_waits_for_a_due_restart_inside_its_deadline() {
        let (names, took) = listing_after_a_restart_held_for(Duration::from_secs(25)).await;
        assert_eq!(names, ["a__echo", "b__echo"]);
        assert!(
            took >= Duration::from_secs(25),
            "the restart was waited for"
        );
    }

    /// S6 row: a start that takes 29 s (just inside the 30 s start bound, far past the old 5 s deadline) is waited for
    /// inside the 40 s deadline; one that is not open when the 30 s bound passes is left out, not waited for longer.
    #[tokio::test(start_paused = true)]
    async fn an_h_listing_with_a_thirty_second_start_stays_inside_the_forty() {
        let (names, took) = listing_after_a_restart_held_for(Duration::from_secs(29)).await;
        assert_eq!(names, ["a__echo", "b__echo"]);
        assert!(
            took >= Duration::from_secs(29) && took < Duration::from_secs(40),
            "{took:?}"
        );
        let (names, took) = listing_after_a_restart_held_for(Duration::from_secs(36)).await;
        assert_eq!(
            names,
            ["a__echo"],
            "b was not open when its 30 s start bound passed"
        );
        assert!(
            took >= Duration::from_secs(30) && took < Duration::from_secs(31),
            "{took:?}: the wait ends at the start bound, inside the 40 s deadline"
        );
    }

    /// server-scale S3, S5, S6: a server whose every start fails is tried once per collection step: the sweep at serve
    /// start and the session's first H list. That list reached every server, so it leaves nothing to a sweep, and a
    /// later list answers from the catalog and starts nothing; every list leaves b out.
    #[tokio::test(start_paused = true)]
    async fn an_h_listing_starts_a_failing_link_once() {
        let Launch::Pipes(open) = recipient(Arc::new(AtomicUsize::new(0))) else {
            unreachable!("the recipient is a pipe launch")
        };
        let b_starts = Arc::new(AtomicUsize::new(0));
        let counted = b_starts.clone();
        let launch = Launch::Pipes(Box::new(move |id: &str| {
            if id != "b" {
                return open(id);
            }
            counted.fetch_add(1, Ordering::SeqCst);
            Err(std::io::ErrorKind::NotFound.into())
        }));
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let mut host = HostWire {
            to: host_in,
            from: BufReader::new(host_out),
            next: 1,
            modern: false,
            name: expected_client_name(Host::Codex),
        };
        let script = async move {
            host.ready().await;
            // b's collection step at serve start has failed by now.
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(b_starts.load(Ordering::SeqCst), 1, "b's collection step");
            for _ in 0..2 {
                let (r, _) = host.request("tools/list", json!({})).await;
                let names: Vec<&str> = r["result"]["tools"]
                    .as_array()
                    .unwrap_or_else(|| panic!("a listing: {r}"))
                    .iter()
                    .map(|t| t["name"].as_str().unwrap())
                    .collect();
                assert_eq!(names, ["a__echo"], "{r}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(
                    b_starts.load(Ordering::SeqCst),
                    2,
                    "the first list's own step only"
                );
            }
        };
        let ((end, _, _), ()) = timeout(Duration::from_secs(300), async {
            tokio::join!(
                run(
                    Registration::listed(&[("a", &["echo"]), ("b", &["echo"])]),
                    "session",
                    Profile {
                        mode: Mode::H,
                        record: false,
                    },
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    launch,
                    CoreLaunch::unavailable(),
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script
            )
        })
        .await
        .expect("the session ends within the bound");
        assert_eq!(end, SessionEnd::Eof);
    }

    /// One session of `run` in `mode` over `launch` for the servers a and b listing `echo`, with `script` as the
    /// 2025-11-25 Host.
    async fn two_server_session<F, Fut>(mode: Mode, launch: Launch, script: F) -> SessionEnd
    where
        F: FnOnce(HostWire) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let host = HostWire {
            to: host_in,
            from: BufReader::new(host_out),
            next: 1,
            modern: false,
            name: expected_client_name(Host::Codex),
        };
        let ((end, _, _), ()) = timeout(Duration::from_secs(3600), async {
            tokio::join!(
                run(
                    Registration::listed(&[("a", &["echo"]), ("b", &["echo"])]),
                    "session",
                    Profile {
                        mode,
                        record: false,
                    },
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    launch,
                    CoreLaunch::unavailable(),
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script(host)
            )
        })
        .await
        .expect("the session ends within the bound");
        end
    }

    async fn tool_names(host: &mut HostWire) -> Vec<String> {
        let (r, _) = host.request("tools/list", json!({})).await;
        r["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("a listing: {r}"))
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// server-scale S5 (acceptance 6): a collection step holds the admission slot for at most `STEP_HOLD`: a Host
    /// request that arrives while a step waits on a server that never answers its list starts once the step gives the
    /// slot back, inside the admission wait, and completes.
    #[tokio::test(start_paused = true)]
    async fn a_step_gives_the_slot_back_to_a_waiting_host_request() {
        let Launch::Pipes(open) = recipient(Arc::new(AtomicUsize::new(0))) else {
            unreachable!("the recipient is a pipe launch")
        };
        let listing = Arc::new(tokio::sync::Notify::new());
        let heard = listing.clone();
        let launch = Launch::Pipes(Box::new(move |id: &str| {
            if id != "a" {
                return open(id);
            }
            // a answers its handshake and never its tools/list.
            let (ours, theirs) = duplex(1 << 20);
            let heard = heard.clone();
            tokio::spawn(async move {
                let (r, mut w) = split(theirs);
                let mut lines = BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let m: Value = serde_json::from_str(&line).unwrap();
                    let out = match m["method"].as_str() {
                        Some("server/discover") => json!({"jsonrpc": "2.0", "id": m["id"],
                            "error": {"code": -32601, "message": "Method not found"}}),
                        Some("initialize") => json!({"jsonrpc": "2.0", "id": m["id"], "result": {
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "scripted", "version": "1"}}}),
                        Some("tools/list") => {
                            heard.notify_one();
                            continue;
                        }
                        _ => continue,
                    };
                    if w.write_all(format!("{out}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
            let (r, w) = split(ours);
            Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
        }));
        let end = two_server_session(Mode::G, launch, |mut host| async move {
            host.ready().await;
            // a's step holds the slot from its tools/list on.
            listing.notified().await;
            let asked = tokio::time::Instant::now();
            let (r, _) = host
                .request(
                    "tools/call",
                    json!({"name": "get_tool_definition", "arguments": {"server_id": "b", "tool_id": "echo"}}),
                )
                .await;
            let waited = tokio::time::Instant::now() - asked;
            assert!(
                r["result"].is_object() && r["result"]["isError"] != json!(true),
                "{r}"
            );
            assert!(waited <= downstream::STEP_HOLD, "{waited:?}");
        })
        .await;
        assert_eq!(end, SessionEnd::Eof);
    }

    /// server-scale S6 (acceptance 7): an entry that becomes ready after the first H publication is announced to a
    /// 2025-11-25 Host with one `tools/list_changed`, and the next list holds its tools; the refresh of an entry with
    /// the same tools announces nothing (a second notice would stand where the list's answer is read).
    #[tokio::test(start_paused = true)]
    async fn a_later_entry_is_announced_to_the_host_once() {
        let Launch::Pipes(open) = recipient(Arc::new(AtomicUsize::new(0))) else {
            unreachable!("the recipient is a pipe launch")
        };
        let b_starts = AtomicUsize::new(0);
        let launch = Launch::Pipes(Box::new(move |id: &str| {
            // b's first two starts fail: the sweep at serve start and the first list's own step.
            if id == "b" && b_starts.fetch_add(1, Ordering::SeqCst) < 2 {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            open(id)
        }));
        let end = two_server_session(Mode::H, launch, |mut host| async move {
            host.ready().await;
            assert_eq!(tool_names(&mut host).await, ["a__echo"]);
            // The refresh sweep re-lists a (unchanged) and lists b.
            tokio::time::sleep(downstream::REFRESH + Duration::from_secs(5)).await;
            let notice = host.recv().await;
            assert_eq!(
                notice,
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
            );
            assert_eq!(tool_names(&mut host).await, ["a__echo", "b__echo"]);
        })
        .await;
        assert_eq!(end, SessionEnd::Eof);
    }

    /// B3B-F5, the handlers. The recipient answers in time; the check that prepares the reply for the Host then reads
    /// the clock past the work deadline. The check is controlled, not timed: the scripted read (in time / past the
    /// deadline) is consumed by the very preparation check of the handler, and the other facts are independent: the
    /// recipient's own call count, the Host's response, and the Sink's per-call ending (cfg(test) capture). Both
    /// policies (H, G), both Host revisions, and each handler that checks: H tools/call (a delivered tool reply keeps
    /// its received state), H tools/list, G discovery.
    #[tokio::test(start_paused = true)]
    async fn a_handler_prepares_past_the_work_deadline_as_a_timeout_that_keeps_the_received_state()
    {
        for (mode, route) in [(Mode::H, "call"), (Mode::H, "list"), (Mode::G, "discover")] {
            for modern in [false, true] {
                for late in [false, true] {
                    let label = format!("{mode:?} {route} modern={modern} late={late}");
                    ENDED.with(|e| e.borrow_mut().clear());
                    test_clock::clear();
                    let calls = Arc::new(AtomicUsize::new(0));
                    let tag = label.clone();
                    let end = session(mode, modern, calls.clone(), |mut host| async move {
                        host.ready().await;
                        let now = Instant::now();
                        test_clock::script([if late {
                            now + Duration::from_secs(24 * 3600)
                        } else {
                            now
                        }]);
                        let (r, id) = match route {
                            "call" => {
                                host.request(
                                    "tools/call",
                                    json!({"name": "synth__echo",
                                    "arguments": {"message": "synthetic"}}),
                                )
                                .await
                            }
                            "list" => host.request("tools/list", json!({})).await,
                            _ => {
                                host.request(
                                    "tools/call",
                                    json!({"name": "search_tools",
                                    "arguments": {"query": "echo"}}),
                                )
                                .await
                            }
                        };
                        if late {
                            if route == "list" {
                                assert!(
                                    r.get("error").is_some() && r.get("result").is_none(),
                                    "{tag}: {r}"
                                );
                            } else {
                                let c = &r["result"]["structuredContent"]["codemode"];
                                assert_eq!(r["result"]["isError"], json!(true), "{tag}: {r}");
                                assert_eq!(c["error"], json!("Timeout"), "{tag}: {r}");
                                let state = if mode == Mode::H {
                                    json!("response_received")
                                } else {
                                    Value::Null
                                };
                                assert_eq!(c["call_state"], state, "{tag}: {r}");
                            }
                        } else if route == "list" {
                            assert!(r["result"]["tools"].is_array(), "{tag}: {r}");
                        } else {
                            assert!(r.get("error").is_none(), "{tag}: {r}");
                            assert_ne!(r["result"]["isError"], json!(true), "{tag}: {r}");
                        }
                        // The Sink's per-call ending for an H call: the received state, late or not.
                        let ended = ENDED.with(|e| e.borrow().clone());
                        if mode == Mode::H && route == "call" {
                            assert_eq!(ended, [(json!(id), "response_received")], "{tag}");
                        } else {
                            assert!(ended.is_empty(), "{tag}: {ended:?}");
                        }
                    })
                    .await;
                    assert_eq!(end, SessionEnd::Eof, "{label}");
                    assert_eq!(
                        test_clock::left(),
                        0,
                        "{label}: the preparation check consumed the read"
                    );
                    assert_eq!(
                        calls.load(Ordering::SeqCst),
                        usize::from(route == "call"),
                        "{label}: the recipient saw exactly the one call, or none for a listing"
                    );
                }
            }
        }
    }

    // ------------------------------------------------------------- F7-O1: an active H receive cap, before the SDK release

    use std::sync::atomic::{AtomicBool, AtomicU64};

    use crate::guard::{REQUEST_RECEIVE_CAP, test_tap};

    /// The scripted recipient of the H cap controls and its own, independent record of what reached it and what it
    /// wrote. The call it is armed for is answered whole and small, and a notification that alone passes the
    /// receive cap is written right behind it.
    #[derive(Default)]
    struct CapPeer {
        /// The peer speaks 2026-07-28 (it answers server/discover and marks every result complete) instead of
        /// 2025-11-25.
        modern: bool,
        calls: AtomicUsize,
        cancels: AtomicUsize,
        /// The next tools/call is followed by the notification past the cap.
        trip: AtomicBool,
        /// The bytes written for tools/call answers and for the notification behind one, delimiters included, counted
        /// before each write.
        wrote: AtomicU64,
        /// The tools/call lines whose write has completed.
        written: AtomicUsize,
    }

    /// The reviewed synth catalog of the integration peer.
    fn cap_catalog() -> Value {
        json!([
            {"name": "echo", "description": "Returns the arguments as JSON text and as structuredContent.",
             "inputSchema": {"type": "object"}},
            {"name": "fail", "description": "Returns a tool error.",
             "inputSchema": {"type": "object", "additionalProperties": false}},
            {"name": "slow", "description": "Answers after 7 seconds.",
             "inputSchema": {"type": "object", "additionalProperties": false}}
        ])
    }

    fn cap_recipient(peer: Arc<CapPeer>) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            let (ours, theirs) = duplex(1 << 22);
            let peer = peer.clone();
            tokio::spawn(async move {
                let (r, mut w) = split(theirs);
                let mut lines = BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let m: Value = serde_json::from_str(&line).unwrap();
                    let id = m["id"].clone();
                    let call = m["method"] == "tools/call";
                    // A 2026-07-28 result says it is complete, and a list carries its cache fields.
                    let result = |mut v: Value| {
                        if peer.modern {
                            v["resultType"] = json!("complete");
                            if m["method"] == "tools/list" {
                                v["ttlMs"] = json!(0);
                                v["cacheScope"] = json!("private");
                            }
                        }
                        json!({"jsonrpc": "2.0", "id": id, "result": v}).to_string()
                    };
                    let out: Vec<String> = match m["method"].as_str() {
                        Some("server/discover") if peer.modern => vec![result(json!({
                            "supportedVersions": ["2026-07-28", "2025-11-25"],
                            "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
                            "_meta": {"io.modelcontextprotocol/serverInfo":
                                {"name": "scripted", "version": "1"}}}))],
                        Some("server/discover") => vec![
                            json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "Method not found"}})
                            .to_string(),
                        ],
                        Some("initialize") => vec![result(json!({
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "scripted", "version": "1"}}))],
                        Some("tools/list") => vec![result(json!({"tools": cap_catalog()}))],
                        Some("tools/call") => {
                            peer.calls.fetch_add(1, Ordering::SeqCst);
                            let mut out = vec![result(json!({
                                "content": [{"type": "text", "text": "echo"}],
                                "structuredContent": m["params"]["arguments"]}))];
                            if peer.trip.swap(false, Ordering::SeqCst) {
                                out.push(
                                    json!({"jsonrpc": "2.0", "method": "notifications/message",
                                        "params": {"pad": "p".repeat(REQUEST_RECEIVE_CAP as usize)}})
                                    .to_string(),
                                );
                            }
                            out
                        }
                        Some("notifications/cancelled") => {
                            peer.cancels.fetch_add(1, Ordering::SeqCst);
                            vec![]
                        }
                        _ => vec![],
                    };
                    for l in out {
                        let bytes = format!("{l}\n");
                        if call {
                            peer.wrote.fetch_add(bytes.len() as u64, Ordering::SeqCst);
                        }
                        let written =
                            timeout(Duration::from_secs(15), w.write_all(bytes.as_bytes()));
                        if !matches!(written.await, Ok(Ok(()))) {
                            return;
                        }
                        if call {
                            peer.written.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            });
            let (r, w) = split(ours);
            Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
        }))
    }

    /// The registration of the cap sessions: synth with `echo` allowed.
    fn cap_registration() -> Registration {
        Registration::listed(&[("synth", &["echo"])])
    }

    /// One production session ([run]) between a scripted Host and the cap recipient, no core.
    async fn cap_session<F, Fut>(
        _v2: bool,
        modern: bool,
        peer: Arc<CapPeer>,
        script: F,
    ) -> SessionEnd
    where
        F: FnOnce(HostWire) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let profile = Profile {
            mode: Mode::H,
            record: false,
        };
        let registration = cap_registration();
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let wire = HostWire {
            to: host_in,
            from: BufReader::new(host_out),
            next: 1,
            modern,
            name: expected_client_name(Host::Codex),
        };
        let ((end, _record, _), ()) = timeout(Duration::from_secs(300), async move {
            tokio::join!(
                run(
                    registration,
                    "session",
                    profile,
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    cap_recipient(peer),
                    CoreLaunch::unavailable(),
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script(wire)
            )
        })
        .await
        .expect("the session ends within the bound");
        end
    }

    /// A tools/call request sent without waiting; its id.
    async fn start_echo(host: &mut HostWire) -> u64 {
        let id = host.next;
        host.next += 1;
        let mut params = json!({"name": "synth__echo", "arguments": {"message": "synthetic"}});
        if host.modern {
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": host.name, "version": "1.0.0"}});
        }
        host.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}))
            .await;
        id
    }

    /// A complete, plain H reply: no Gateway error of any kind.
    fn plain_reply(r: &Value, id: u64) -> bool {
        r["id"] == json!(id)
            && r.get("error").is_none()
            && r["result"]["isError"] != json!(true)
            && r["result"]["structuredContent"] == json!({"message": "synthetic"})
    }

    /// One cell: an H tools/call whose complete small reply and a receive-cap trip are both accepted by the guard
    /// while the SDK delivery is held (the private forwarder gate, acknowledged by the forwarder having taken the
    /// reply line). The request's scope is still active, so the cap is charged to it. Released only afterwards.
    async fn h_active_cap_cell(v2: bool, modern: bool, down_modern: bool) {
        let label = format!("v2={v2} host_modern={modern} peer_modern={down_modern}");
        let tag = label.clone();
        ENDED.with(|e| e.borrow_mut().clear());
        test_tap::clear();
        let peer = Arc::new(CapPeer {
            modern: down_modern,
            ..CapPeer::default()
        });
        let probe = peer.clone();
        let end = cap_session(v2, modern, peer, |mut host| async move {
            host.ready().await;
            // A plain call first: it starts the connection, so the held delivery below carries only this request.
            let warm = start_echo(&mut host).await;
            let r = host.recv().await;
            assert!(plain_reply(&r, warm), "{label}: the warm-up call: {r}");
            let tap = test_tap::last().expect("the session's guard");
            assert_eq!(probe.calls.load(Ordering::SeqCst), 1, "{label}");

            tap.hold.forward.send_replace(true);
            let entered = tap.hold.forward_entered.load(Ordering::SeqCst);
            let base = tap.received_bytes.load(Ordering::Relaxed);
            let wrote0 = probe.wrote.load(Ordering::SeqCst);
            let written0 = probe.written.load(Ordering::SeqCst);
            let sends0 = tap.sent.tools_call.load(Ordering::Relaxed);
            probe.trip.store(true, Ordering::SeqCst);
            let id = start_echo(&mut host).await;

            // The positive barrier: the recipient wrote the reply and the trip whole, the guard read every one of
            // those bytes, and its forwarder took the reply line and is parked at the held SDK delivery.
            for _ in 0..1500 {
                if probe.written.load(Ordering::SeqCst) == written0 + 2
                    && tap.received_bytes.load(Ordering::Relaxed) - base
                        == probe.wrote.load(Ordering::SeqCst) - wrote0
                    && tap.hold.forward_entered.load(Ordering::SeqCst) > entered
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let observed = probe.wrote.load(Ordering::SeqCst) - wrote0;
            assert_eq!(
                probe.written.load(Ordering::SeqCst),
                written0 + 2,
                "{label}: both lines written"
            );
            assert_eq!(
                tap.received_bytes.load(Ordering::Relaxed) - base,
                observed,
                "{label}: the guard read exactly the bytes the recipient wrote"
            );
            assert!(
                observed > REQUEST_RECEIVE_CAP,
                "{label}: the bytes read are past the receive cap"
            );
            assert!(
                tap.hold.forward_entered.load(Ordering::SeqCst) > entered,
                "{label}: the forwarder took the reply line and is parked before SDK delivery"
            );

            // The classified reply is the whole H envelope: no limit detail (G only), the received call's own state.
            let r = host.recv().await;
            assert_eq!(r["id"], json!(id), "{label}");
            let mut keys: Vec<String> = r.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["id", "jsonrpc", "result"], "{label}: {r}");
            let mut want = json!({
                "content": [{"type": "text", "text": result::message(Code::ResourceLimitExceeded)}],
                "structuredContent": {"codemode": {"error": "ResourceLimitExceeded",
                    "call_state": "response_received"}},
                "isError": true,
                "_meta": {result::ORIGIN_KEY: "gateway"}});
            if modern {
                want["resultType"] = json!("complete");
            }
            assert_eq!(r["result"], want, "{label}: the exact H cap envelope");

            // The original receipt: one more call reached the recipient and was counted as a send, its state is
            // the received one, and nothing was cancelled or retried while the delivery was held.
            assert_eq!(probe.calls.load(Ordering::SeqCst), 2, "{label}: no retry");
            assert_eq!(
                tap.sent.tools_call.load(Ordering::Relaxed),
                sends0 + 1,
                "{label}: the guard's one send"
            );
            assert_eq!(
                probe.cancels.load(Ordering::SeqCst),
                0,
                "{label}: no cancel"
            );
            let ended = ENDED.with(|e| e.borrow().clone());
            assert_eq!(
                ended,
                [
                    (json!(warm), "response_received"),
                    (json!(id), "response_received")
                ],
                "{label}: the receipts"
            );

            // Released only now; the next operation of the same connection is served and nothing else moved.
            tap.hold.forward.send_replace(false);
            let next = start_echo(&mut host).await;
            let r = host.recv().await;
            assert!(plain_reply(&r, next), "{label}: the next admission: {r}");
            assert_eq!(probe.calls.load(Ordering::SeqCst), 3, "{label}");
            assert_eq!(
                probe.cancels.load(Ordering::SeqCst),
                0,
                "{label}: still no cancel"
            );
            let ended = ENDED.with(|e| e.borrow().clone());
            assert_eq!(ended.len(), 3, "{label}: the next call's receipt");
            assert_eq!(ended[2], (json!(next), "response_received"), "{label}");
        })
        .await;
        assert_eq!(end, SessionEnd::Eof, "{tag}: the session's bounded end");
    }

    /// F7-O1. The H tools/call route, in both policy formats and with both Host and peer revisions (2 x 2 x 2 cells): a
    /// receive-cap trip accepted in the request's ACTIVE scope, behind a complete small reply, before the SDK delivery
    /// is released.
    #[tokio::test(start_paused = true)]
    async fn controls_rr2_f7_h_active_receive_cap_before_the_sdk_release() {
        for v2 in [false, true] {
            for modern in [false, true] {
                for down_modern in [false, true] {
                    h_active_cap_cell(v2, modern, down_modern).await;
                }
            }
        }
    }
}

//! m2-run-code R8–R10, long-parallel-runs S4–S7: one `run_code` run on the session's Workers. The run waits for a
//! place ([`crate::pool`]), answers each `tool_call` of its script through the one Broker decision, keeps the ledger
//! and turns the core's `result` into the R9 Host result. It depends on no core crate (decision 9).

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, JsonObject};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::downstream::{
    CALL_LOG, CallLog, Downstream, KILL_WAIT, RequestScope, Restart, SendError,
};
use crate::guard::{Binding, EndCause, Ordered, RESPONSE_CAP, Receipt, RequestBudget, Trip};
use crate::pool::{self, Event, Job, Key, Pool, Reply, Session};
use crate::record::Code;
use crate::result::{self, NOT_DISPATCHED, ORIGIN_KEY, RESPONSE_RECEIVED};
use crate::server::{FLUSH_WAIT, RECORD_WAIT, Sink};
use crate::settings::{RESERVED_ID, strict_json};
use crate::spawn;
use crate::tools::{self, GET_TOOL_DEFINITION, MAX_TIMEOUT_SECONDS, RunArgs, SEARCH_TOOLS};

pub use crate::pool::{MAX_FRAME, MAX_RUN_FRAME, MAX_TOTAL, RELAY_VERSION};

pub const CORE_EXE: &str = "codemode.exe";
/// The start of a core until its `ready`: today's preparation bound.
pub const PREPARATION: Duration = Duration::from_secs(32);
/// long-parallel-runs S6: the Gateway's backstop of one run, from `run` to `started`, from `started` past the run's own
/// time and from a cancel. At a backstop the core is broken and ends with all its runs.
pub const START_BOUND: Duration = Duration::from_secs(10);
/// The longest a `run_code` request stays at the Gateway after its acceptance: the wait, to `started`, and past the
/// run's own time. A `cancel` only shortens it. The Host's line and the response write come on top (S6: 3687 s).
pub const BACKSTOP: Duration = pool::WORKER_WAIT
    .saturating_add(Duration::from_secs(MAX_TIMEOUT_SECONDS))
    .saturating_add(START_BOUND.saturating_mul(2));
/// long-parallel-runs S6: the whole shutdown from the session's accepted end, whatever runs or starts are active. A
/// core needs up to 11 s of it (1 s grace, 5 s stop, 5 s check) before its runs' backstops could matter.
pub const PRERUN_END: Duration = Duration::from_secs(16);
/// What every stage after the core's disposition may take at its own maximum: synth's two bounded observations
/// ([`KILL_WAIT`] each), the final record and the final flush.
const AFTER_CORE: Duration = KILL_WAIT
    .saturating_mul(2)
    .saturating_add(RECORD_WAIT)
    .saturating_add(FLUSH_WAIT);
/// How long a core is read and awaited before the session's end terminates it: [`PRERUN_END`] less the later stages'
/// own maxima. A core killed there is still awaited for [`spawn::CLEANUP_WAIT`], so those stages then share less and
/// [`crate::server::stage_end`] shortens synth's observation.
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

pub(crate) enum StartError {
    /// The started core is not in the Gateway's Job; it was killed.
    Job,
    Failed,
    /// The boundary refused: nobody waits for a core any more, or the session ends.
    Refused,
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
            0,
            &spawn::Boundary {
                order: &Mutex::new(()),
                valid: &|| true,
            },
        )
    }

    /// `slot` is the Worker's place among the session's eight: an exit that is never confirmed keeps it.
    pub(crate) fn start_checked(
        &self,
        downstream: &Downstream,
        slot: usize,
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
        let kind = spawn::Kind::Core(spawn::Slot::core(slot).ok_or(StartError::Failed)?);
        let spawn::Spawned {
            child,
            stdin: input,
            stdout: output,
        } = spawn::start_bound(kind, &spec, |h| downstream.job_holds(h), boundary).map_err(
            |failure| match failure {
                spawn::Failure::Job | spawn::Failure::Resume => StartError::Job,
                spawn::Failure::Failed => StartError::Failed,
            },
        )?;
        Ok(supervised_core(
            (child, kind),
            Box::new(output),
            Box::new(input),
        ))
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
    /// The returned future resolves `true` once that exit is confirmed after all.
    fn retain(self) -> impl Future<Output = bool> + Send + 'static
    where
        Self: Sized,
    {
        std::future::ready(false)
    }
}

impl Supervised for (spawn::Child, spawn::Kind) {
    async fn wait(&mut self) -> bool {
        self.0.wait().await.is_ok()
    }

    fn start_kill(&mut self) {
        self.0.start_kill();
    }

    fn retain(self) -> impl Future<Output = bool> + Send + 'static {
        let kind = self.1;
        spawn::retain(kind, self.0);
        spawn::freed(kind)
    }
}

/// The core's observer: it owns the child, reports whether the exit is confirmed, and kills on request. A request is
/// answered by one termination request and an observation of at most `spawn::CLEANUP_WAIT`; a child whose exit is
/// still not confirmed then is retained in the core slot, so no other core starts beside it. The answer to a request
/// is sent only after that. An initial failed observation is answered at once and kills nothing (an active run's
/// backstop is not moved up), but it is not a disposition: the observer then waits for the request, which the run
/// always makes (or its drop does, see `pool::Leave`), and carries out the same kill, observation and retention. Until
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
        // The slot is filled before anything is answered: a caller that has the answer sees the next start refused.
        // The answer waits for the exit itself, so that the place is used again only once it is confirmed.
        let later = child.retain();
        let _ = exited.send(later.await);
        return;
    }
    let _ = exited.send(confirmed);
    if confirmed {
        return;
    }
    request.notified().await;
    child.start_kill();
    if !observe_after_kill(&mut child).await {
        drop(child.retain());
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

/// Why the Gateway stops a run (R10): a Host cancel, or a session-ending event (R8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    User,
    Shutdown,
}

/// The control of one run: its stop request and its end.
pub struct RunCtl {
    order: OnceLock<Arc<Mutex<()>>>,
    /// The run's downstream scope: a stop request ends its authority at once, under the order gate.
    owner: OnceLock<Arc<RequestBudget>>,
    /// The Host guard's entry ticket of the admission this run belongs to: its scope binds to that admission alone.
    ticket: OnceLock<u64>,
    /// When the Host's request was accepted: the run's 60 s to reach a Worker count from it.
    accepted: OnceLock<Instant>,
    stop: watch::Sender<Option<Stop>>,
    done: watch::Sender<bool>,
    /// The session's record, in which each discovery of this run counts what it left out ([`Self::omitted`]).
    record: OnceLock<Arc<Sink>>,
    lost: AtomicBool,
}

impl Default for RunCtl {
    fn default() -> Self {
        Self {
            order: OnceLock::new(),
            owner: OnceLock::new(),
            ticket: OnceLock::new(),
            accepted: OnceLock::new(),
            stop: watch::channel(None).0,
            done: watch::channel(false).0,
            record: OnceLock::new(),
            lost: AtomicBool::new(false),
        }
    }
}

impl RunCtl {
    /// Binds the run's scope, created later in its own task, to the admission this ticket names.
    pub(crate) fn bind_ticket(&self, ticket: u64) {
        let _ = self.ticket.set(ticket);
    }

    /// The instant the Host's request was accepted, when it was before the run's own start.
    pub(crate) fn accept(&self, at: Instant) {
        let _ = self.accepted.set(at);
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

    /// The first stop request wins.
    pub fn stop(&self, why: Stop) {
        let _gate = self.order.get().map(|o| o.lock().unwrap());
        // The reason is the cause the guard accepted first: a later acceptance of the other cause, or a watcher that
        // looks late, does not rename the one cancel.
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
        if first && let Some(owner) = self.owner.get() {
            owner.stop(match why {
                Stop::User => EndCause::User,
                Stop::Shutdown => EndCause::Session,
            });
        }
    }

    /// Whether the run may still be sent: no stop, and the Host still owns its request. Read under the order gate.
    pub(crate) fn live(&self) -> bool {
        self.stop.borrow().is_none() && self.owner.get().is_none_or(|owner| owner.owner_live())
    }

    /// The core's result, or its violation, ends the run's downstream authority with that very frame, in the Host's
    /// order: nothing of the run is sent and no reply accepted while its own task has not looked yet.
    pub(crate) fn retire(&self) {
        let Some(owner) = self.owner.get() else {
            return;
        };
        {
            let held = Ordered::take(&owner.order);
            owner.abandon_ordered(&held);
        }
        owner.wake_writers();
    }

    /// The core that held the run ended or broke: seen here before any event of it is read.
    pub(crate) fn lose(&self) {
        self.lost.store(true, Ordering::Release);
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub fn ended(&self) {
        self.done.send_replace(true);
    }

    /// Whether the run's end was recorded.
    pub(crate) fn is_done(&self) -> bool {
        *self.done.borrow()
    }

    /// Waits until the run has ended.
    pub async fn finished(&self) {
        let mut done = self.done.subscribe();
        let _ = done.wait_for(|d| *d).await;
    }

    fn watch(&self) -> watch::Receiver<Option<Stop>> {
        self.stop.subscribe()
    }
}

/// Ends a run's record when its task ends by any route (a panic, an abort).
pub struct SettleOnDrop(pub Arc<RunCtl>);

impl Drop for SettleOnDrop {
    fn drop(&mut self) {
        self.0.ended();
    }
}

/// What a run needs from its session.
pub struct Env {
    pub registration: Registration,
    pub principal: Principal,
    pub downstream: Arc<Downstream>,
    pub core: Arc<Pool>,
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

fn gateway(code: Code, modern: bool) -> CallToolResult {
    let mut r = result::gateway_result(code, None);
    result::shape(&mut r, modern);
    r
}

fn exactly(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k))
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
const LIMIT_KINDS: [&str; 16] = [
    "cpu_time",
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
pub(crate) fn error_body(v: &Value) -> bool {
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
pub(crate) fn execution(v: &Value) -> bool {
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
        && one_of("cleanup", &["verified", "failed", "unknown", "deferred"])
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
            let mut error = body(code, limit);
            if matches!(e, SendError::ReplyTooLarge { .. }) {
                error["message"] = json!(result::REPLY_TOO_LARGE);
            }
            (json!({"status": state, "error": error}), state)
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

/// The classified error frame of one relayed call, built only if a tools change or a cap trip is accepted, or for a
/// discovery a connection of its own binding closes (p4-server-registry S8), before the prepared success has handed off
/// its first byte (R6). The call keeps its received state.
pub(crate) struct Alt {
    pub tool: bool,
    pub owner: Arc<RequestBudget>,
    /// The connections this call's discovery listed on; empty for a tool call.
    pub binding: Binding,
    /// server-scale S4: the `restarted` key the prepared result carries, spent with its first byte and given back if
    /// the result is replaced or never written.
    pub restart: Option<Restart>,
}

impl Alt {
    pub(crate) fn outcome(&self, trip: Trip) -> Value {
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
                (
                    result::DOWNSTREAM_SENDS,
                    u64::from(self.owner.sends_cap()) + 1,
                )
            }
        });
        if self.tool {
            json!({"status": RESPONSE_RECEIVED, "error": body(code, limit)})
        } else {
            let mut found = result::gateway_result(code, None);
            if let Some((kind, observed)) = limit {
                result::set_limit(&mut found, kind, observed);
            }
            response(found)
        }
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

// ------------------------------------------------------------------ the run

/// A relayed call from its dispatch on: its ledger identity, kept outside the call's future so that every end of the
/// call, abandonment included, settles its ledger entry (R6).
struct Open {
    call_id: u64,
    /// The server it names: a `restarted` key its result took is spent only by that result's delivery (S4).
    server: String,
    tool: bool,
    entry: Value,
    /// What this call alone listed: the calls of a run are polled side by side.
    log: Arc<CallLog>,
    /// The guard's receipt for exactly this call, bound before its decision is issued: it keeps what the guard
    /// accepted when the call's future is dropped, and decides the state of an abandoned call.
    receipt: Arc<Receipt>,
}

impl Open {
    /// The ledger entry with this call's own sends. A tool call without a state was abandoned: its own receipt decides
    /// it: a complete reply the guard accepted is `response_received`, after a send started it is otherwise
    /// `outcome_unknown` (never retried or completed for the core), before one `not_dispatched`.
    fn settle(self, state: Option<&'static str>, ledger: &mut BTreeMap<u64, Value>) {
        let mut entry = self.entry;
        entry["metadata_sends"] = json!(self.log.lists.load(Ordering::Relaxed));
        entry["tool_sends"] = json!(u64::from(self.tool && self.receipt.started()));
        let state = state.or_else(|| self.tool.then(|| self.receipt.state()));
        if let Some(state) = state {
            entry["downstream_state"] = json!(state);
        }
        #[cfg(test)]
        SETTLED.with(|s| {
            let replied = self.receipt.reply().is_some();
            s.borrow_mut().push((self.call_id, entry.clone(), replied));
        });
        ledger.insert(self.call_id, entry);
    }
}

type Pending<'a> = Pin<Box<dyn Future<Output = (Value, Option<&'static str>)> + Send + 'a>>;

/// The first of the open calls to end.
async fn first_done(open: &mut [(Open, Pending<'_>)]) -> (usize, (Value, Option<&'static str>)) {
    std::future::poll_fn(|cx| {
        for (at, (_, call)) in open.iter_mut().enumerate() {
            if let Poll::Ready(done) = call.as_mut().poll(cx) {
                return Poll::Ready((at, done));
            }
        }
        Poll::Pending
    })
    .await
}

/// Drops every open call (its downstream cancel goes out on drop, §10.8) and settles its ledger entry. The run's scope
/// loses its authority first, ordered with the guard's acceptance and handoff: no queued or pending line of it is
/// handed off and no later reply is accepted, before the SDK futures go away.
fn abandon(
    scope: &RequestScope<'_>,
    open: &mut Vec<(Open, Pending<'_>)>,
    ledger: &mut BTreeMap<u64, Value>,
) {
    if open.is_empty() {
        return;
    }
    scope.abandon();
    for (call, future) in open.drain(..) {
        drop(future);
        call.settle(None, ledger);
    }
}

/// A run future that is dropped leaves neither a queued run nor a script behind.
struct Withdraw<'a>(&'a Pool, Option<Key>);

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.1 {
            self.0.cancel(key, "user");
        }
    }
}

fn busy(text: &str, modern: bool) -> CallToolResult {
    let mut r = gateway(Code::Busy, modern);
    r.content = vec![rmcp::model::ContentBlock::text(text)];
    r
}

/// A run that ends with no result: the Gateway's code, and the run's account when a Worker may have run it.
fn lost(
    code: Code,
    limit: Option<(&str, u64)>,
    execution: Option<Value>,
    ledger: &BTreeMap<u64, Value>,
    sent: bool,
    modern: bool,
) -> CallToolResult {
    if sent {
        let execution = execution.unwrap_or_else(|| {
            let calls: Vec<Value> = ledger
                .iter()
                .map(|(id, entry)| {
                    let state = entry["downstream_state"].as_str().unwrap_or("outcome_unknown");
                    json!({"call_id": id, "state": state, "rpc_error_code": null, "error": null})
                })
                .collect();
            json!({"run_id": null, "status": "failed", "cleanup": "unknown", "error": null, "calls": calls})
        });
        failure(code, run_object(&execution, ledger), limit, modern)
    } else {
        let mut out = gateway(code, modern);
        if let Some((kind, observed)) = limit {
            result::set_limit(&mut out, kind, observed);
        }
        out
    }
}

/// One run from its acceptance to its Host result. `ctl` carries Host cancel and session end; the result is shaped for
/// the Host revision and is discarded by the caller when no request is answered.
pub async fn run(
    env: Env,
    args: RunArgs,
    modern: bool,
    id: Value,
    ctl: Arc<RunCtl>,
) -> CallToolResult {
    #[cfg(test)]
    {
        assert!(!PANICS.get(), "injected panic of a run task");
        RUNS.with(|r| r.borrow_mut().push((ctl.clone(), env.core.clone())));
    }
    let accepted = *ctl.accepted.get_or_init(Instant::now);
    if decide(&env.registration, &env.principal, &Target::Run) != Decision::Allow {
        return gateway(Code::AuthorizationDenied, modern);
    }
    if !env.downstream.job_in_place() {
        return gateway(Code::PolicyNotEnforceable, modern);
    }
    let timeout_seconds = args.timeout_seconds;
    if !(1..=MAX_TIMEOUT_SECONDS).contains(&timeout_seconds) {
        return gateway(Code::InvalidRequest, modern);
    }
    let mut stop = ctl.watch();
    let far = accepted + BACKSTOP;
    let scope = match ctl.ticket.get() {
        Some(ticket) => env.downstream.begin_for(far, *ticket),
        None => env.downstream.begin(far),
    };
    scope.owner().cap_sends(crate::guard::RUN_MESSAGES);
    if ctl.order.set(scope.owner().order.clone()).is_err()
        || ctl.owner.set(scope.owner().clone()).is_err()
    {
        return gateway(Code::VerificationFailed, modern);
    }
    if !ctl.live() {
        return gateway(Code::Cancelled, modern);
    }
    let pool = &env.core;
    let (events, mut from_pool) = mpsc::unbounded_channel();
    let session = Session {
        downstream: env.downstream.clone(),
        announced: Arc::new(announced(&env.registration)),
        order: scope.owner().order.clone(),
    };
    let job = Job {
        code: args.code,
        input: args.input,
        timeout_seconds,
        ctl: ctl.clone(),
        events,
    };
    let key = pool.submit(session, accepted, job);
    let mut guard = Withdraw(pool, Some(key));
    let mut ledger: BTreeMap<u64, Value> = BTreeMap::new();
    let mut open: Vec<(Open, Pending<'_>)> = Vec::new();
    // Whether a Worker holds the run now, and whether one ever did.
    let (mut sent, mut ever_sent) = (false, false);
    let mut backstop: Option<Instant> = None;
    let mut stop_seen = false;
    // The Busy text, once the 60 s passed.
    let mut late: Option<&'static str> = None;
    loop {
        let bound = if sent {
            backstop
        } else {
            (late.is_none() && !stop_seen).then_some(accepted + pool::WORKER_WAIT)
        };
        tokio::select! {
            biased;
            why = async { stop.wait_for(Option::is_some).await.ok().and_then(|w| *w) }, if !stop_seen => {
                stop_seen = true;
                abandon(&scope, &mut open, &mut ledger);
                let reason = match why {
                    Some(Stop::Shutdown) => "shutdown",
                    _ => "user",
                };
                // A waiting run leaves the queue at once: nothing was started.
                if pool.cancel(key, reason) {
                    return lost(Code::Cancelled, None, None, &ledger, ever_sent, modern);
                }
                backstop = backstop.map(|b| b.min(Instant::now() + START_BOUND));
            }
            () = sleep_until(bound.unwrap_or(far)), if bound.is_some() => {
                if sent {
                    pool.break_core(key);
                    backstop = None;
                } else {
                    let text = pool.busy();
                    late = Some(text);
                    if pool.withdraw(key) {
                        return busy(text, modern);
                    }
                }
            }
            (at, (outcome, state)) = first_done(&mut open), if !open.is_empty() => {
                let (call, _) = open.remove(at);
                let call_id = call.call_id;
                // The work deadline governs preparation, even for work that never waited (below a tools change and a
                // cap trip, which `expired` leaves to the writer).
                let outcome = if replaceable(&outcome) && scope.owner().expired() {
                    timeout_outcome(call.tool)
                } else {
                    outcome
                };
                // A key the outcome no longer carries stays with its link.
                let restart = outcome["result"]["_meta"]
                    .get(result::RESTARTED_KEY)
                    .is_some()
                    .then(|| scope.take_restart(&call.server))
                    .flatten();
                let binding = std::mem::take(&mut *call.log.listed.lock().unwrap());
                let alt = replaceable(&outcome).then(|| Alt {
                    tool: call.tool,
                    owner: scope.owner().clone(),
                    binding,
                    restart,
                });
                let receipt = call.receipt.clone();
                call.settle(state, &mut ledger);
                // The other calls of the run keep their receipts until their own results are written.
                let held = if open.is_empty() {
                    scope.owner().take_held()
                } else {
                    vec![receipt]
                };
                pool.tool_result(key, Reply { call_id, outcome, alt, held });
            }
            event = from_pool.recv() => match event {
                Some(Event::Sent(at)) => {
                    (sent, ever_sent) = (true, true);
                    backstop = Some(at + START_BOUND);
                }
                Some(Event::Violated) => abandon(&scope, &mut open, &mut ledger),
                Some(Event::Requeued) => {
                    sent = false;
                    backstop = None;
                }
                Some(Event::Started(at)) => {
                    let end = at + Duration::from_secs(timeout_seconds) + START_BOUND;
                    // Downstream waits end with the script's own time; the backstop gives the core longer to say so.
                    scope.narrow(at + Duration::from_secs(timeout_seconds));
                    backstop = backstop.map(|b| if stop_seen { b.min(end) } else { end });
                }
                Some(Event::Call { call_id, server_id, tool_id, arguments }) => {
                    if !stop_seen {
                        let tool = server_id != RESERVED_ID;
                        let call = Open {
                            call_id,
                            server: server_id.clone(),
                            tool,
                            entry: json!({
                                "route": if tool { "tool" } else { "discovery" },
                                "server_id": server_id,
                                "tool_id": tool_id,
                            }),
                            log: Arc::default(),
                            receipt: scope.relay(),
                        };
                        let log = call.log.clone();
                        let future = dispatch(&env, &ctl, &scope, server_id, tool_id, arguments, modern, &id);
                        open.push((call, Box::pin(CALL_LOG.scope(log, future))));
                        // The receipt is taken by the call's own first poll, before another call can replace it.
                        if let Some((_, future)) = open.last_mut() {
                            let first = std::future::poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await;
                            if let Poll::Ready(done) = first {
                                *future = Box::pin(std::future::ready(done));
                            }
                        }
                    }
                }
                Some(Event::Result(execution)) => {
                    abandon(&scope, &mut open, &mut ledger);
                    guard.1 = None;
                    return present(&execution, &ledger, modern, &id);
                }
                Some(Event::Ended { code, limit, execution }) => {
                    abandon(&scope, &mut open, &mut ledger);
                    guard.1 = None;
                    if let Some(text) = late.filter(|_| code == Code::Busy) {
                        return busy(text, modern);
                    }
                    if code == Code::Busy {
                        return busy(pool.busy(), modern);
                    }
                    // A stop accepted before anything was sent names the end.
                    let code = if !ever_sent && (stop_seen || !ctl.live()) { Code::Cancelled } else { code };
                    return lost(code, limit, execution, &ledger, ever_sent, modern);
                }
                None => {
                    abandon(&scope, &mut open, &mut ledger);
                    return lost(Code::CleanupFailed, None, None, &ledger, ever_sent, modern);
                }
            },
        }
    }
}

/// R9 `run`: `{run_id, status, cleanup, error?, calls}`, each call merged with its ledger entry (route `none` and no
/// sends for a call the core refused).
fn run_object(execution: &Value, ledger: &BTreeMap<u64, Value>) -> Value {
    #[cfg(test)]
    LEDGER_END.with(|l| *l.borrow_mut() = Some(ledger.clone()));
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

/// short-tool-text S4: the fixed texts of rows 1 to 6 and the closing sentence.
const TIMED_OUT: &str =
    "The run passed timeout_seconds (default 120, at most 3600) and its result is lost.";
const TOO_MANY_CALLS: &str =
    "The run stopped at its 129th tool call (at most 128 a run): do the rest in a new run.";
const RESULT_TOO_LARGE: &str =
    "The result is over the 1 MiB limit and is lost. Return less: your answer and a short sample.";
const REPLIES_TOO_LARGE: &str = "The replies to this run's calls passed the run's limit together and the run stopped. Fetch less in one run.";
const NO_TIMERS: &str = "There are no timers in a run: use await tools.wait(ms).";
const REFUSED: &str = "A tool call was refused: the tool is unknown or not allowed. Find the allowed tools with tools.search(query).";
const CHECK_SENT: &str =
    "Calls with tool_sends 1 ran or may have run: check them before you run again.";

/// short-tool-text S4: what the model needs after a run that did not go well. A failed run (`Some` code) says the first
/// row that applies, else its code's fixed message; a problem run (`None`) only that a call was refused. The closing
/// sentence follows when a run made again could repeat a call. `limit` is the kind in `codemode.limit`.
fn run_message(failed: Option<Code>, run: &Value, limit: Option<&str>) -> Option<String> {
    let calls = run["calls"].as_array().map_or(&[][..], Vec::as_slice);
    let refused = calls
        .iter()
        .any(|c| c["error"]["code"] == "AuthorizationDenied")
        .then_some(REFUSED);
    let (text, check) = match failed {
        Some(code) => {
            let kind = run["error"]["limit"]["kind"].as_str();
            // The one row that reads script-controlled text; all it can do is add this fixed hint.
            let timers = code == Code::RuntimeError
                && run["error"]["message"].as_str().is_some_and(|m| {
                    ["setTimeout", "setInterval", "setImmediate"]
                        .iter()
                        .any(|timer| m.contains(timer))
                });
            let row = if code == Code::Timeout {
                Some(TIMED_OUT)
            } else if kind == Some("tool_calls") {
                Some(TOO_MANY_CALLS)
            } else if kind == Some("worker_result_bytes")
                || limit == Some(result::HOST_RESPONSE_BYTES)
            {
                Some(RESULT_TOO_LARGE)
            } else if kind == Some("bridge_bytes") || limit == Some("bridge_bytes") {
                Some(REPLIES_TOO_LARGE)
            } else if timers {
                Some(NO_TIMERS)
            } else {
                refused
            };
            let sent = calls.iter().any(|c| c["tool_sends"].as_u64() >= Some(1));
            (Some(row.unwrap_or(result::message(code))), sent)
        }
        None => {
            let unknown = calls.iter().any(|c| {
                matches!(
                    c["state"].as_str(),
                    Some("outcome_unknown" | "cancel_requested")
                )
            });
            (refused, unknown)
        }
    };
    let parts: Vec<&str> = text
        .into_iter()
        .chain(check.then_some(CHECK_SENT))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Whether the block is a text that holds the same JSON as `structured`.
fn is_copy(block: &Value, structured: &Value) -> bool {
    block.as_object().is_some_and(|b| {
        b.len() == 2
            && b.get("type").and_then(Value::as_str) == Some("text")
            && b.get("text").and_then(Value::as_str).is_some_and(|text| {
                strict_json(text.as_bytes()).is_some_and(|v| v == *structured) && f64_holds(text)
            })
    })
}

/// Whether every number of the JSON `text` is an f64 as printed: at most 17 significant digits, equal to
/// the f64's shortest form or to its form of that length.
fn f64_holds(text: &str) -> bool {
    let digits = |n: &str| {
        let n = n
            .split(['e', 'E'])
            .next()
            .unwrap_or_default()
            .replace(['-', '.'], "");
        n.trim_matches('0').to_owned()
    };
    let (mut quoted, mut escaped) = (false, false);
    text.split(|c: char| {
        let inside = quoted;
        quoted ^= c == '"' && !escaped;
        escaped = inside && c == '\\' && !escaped;
        inside || !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E')
    })
    .filter(|n| n.starts_with(|c: char| c == '-' || c.is_ascii_digit()))
    .all(|n| {
        let (d, f) = (digits(n), n.parse::<f64>().unwrap_or(f64::NAN));
        d.len() <= 17
            && [format!("{f:e}"), format!("{f:.*e}", d.len().max(1) - 1)]
                .iter()
                .any(|p| digits(p) == d)
    })
}

/// short-tool-text S5: takes out of `value` every text block that repeats the non-null `structuredContent` beside its
/// `content` array. An object is handled before what it holds, so each comparison sees the sibling as returned.
fn drop_copies(value: &mut Value) {
    let mut open = vec![value];
    while let Some(value) = open.pop() {
        match value {
            Value::Array(items) => open.extend(items),
            Value::Object(map) => {
                let (mut structured, mut content) = (None, None);
                for (key, member) in map.iter_mut() {
                    match key.as_str() {
                        "structuredContent" => structured = Some(member),
                        "content" => content = Some(member),
                        _ => open.push(member),
                    }
                }
                if let (Some(Value::Array(blocks)), Some(structured)) =
                    (content.as_deref_mut(), structured.as_deref())
                    && !structured.is_null()
                {
                    blocks.retain(|block| !is_copy(block, structured));
                }
                open.extend(structured.into_iter().chain(content));
            }
            _ => {}
        }
    }
}

/// The text block of a failed run (spec J11): `first`, the S4 message, then the core's error and the cleanup state as
/// received, one line each. Each value is untrusted text: sanitized, and newlines and Unicode line separators become
/// spaces so no value adds or imitates a line.
fn failure_text(first: &str, run: &Value) -> String {
    let line = |v: &Value| {
        tools::sanitize(v.as_str().unwrap_or_default()).replace(['\n', '\u{2028}', '\u{2029}'], " ")
    };
    let mut text = first.to_owned();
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

/// The failure form: `isError`, the J11 text block, `{"codemode": {"error", "message", "run"}}`, the Gateway's own
/// `limit` when it has one, and no output.
fn failure(code: Code, run: Value, limit: Option<(&str, u64)>, modern: bool) -> CallToolResult {
    let message = run_message(Some(code), &run, limit.map(|(kind, _)| kind)).unwrap_or_default();
    let mut r = gateway(code, modern);
    r.content = vec![rmcp::model::ContentBlock::text(failure_text(
        &message, &run,
    ))];
    if let Some(Value::Object(codemode)) = r
        .structured_content
        .as_mut()
        .and_then(|s| s.get_mut("codemode"))
    {
        codemode.insert("message".into(), message.into());
        codemode.insert("run".into(), run);
    }
    if let Some((kind, observed)) = limit {
        result::set_limit(&mut r, kind, observed);
    }
    r
}

/// The result of a completed run (short-tool-text S3): the value, its exact text copies taken out. A run whose calls
/// all returned a result shows only that and keeps its ledger in `_meta`; any other shows the ledger. Content made by
/// `tools.result` goes instead of `structuredContent`, since a Host shows one of the two.
fn completed(output: &Value, run: &Value) -> Value {
    let mut value = output["value"].clone();
    drop_copies(&mut value);
    let good = run["calls"].as_array().is_some_and(|calls| {
        calls.iter().all(|c| {
            c["state"] == RESPONSE_RECEIVED
                && c.get("rpc_error_code").is_none()
                && c.get("error").is_none()
        })
    });
    let mut structured = json!({"value": value});
    let mut meta = json!({ORIGIN_KEY: "gateway"});
    if good {
        meta[result::RUN_KEY] = run.clone();
    } else {
        structured["codemode"] = json!({"run": run});
        if let Some(message) = run_message(None, run, None) {
            structured["codemode"]["message"] = message.into();
        }
    }
    match output["content"].as_array() {
        Some(blocks) if !blocks.is_empty() => {
            let mut content = blocks.clone();
            if structured != json!({"value": null}) {
                content.push(json!({"type": "text", "text": structured.to_string()}));
            }
            json!({"content": content, "_meta": meta})
        }
        _ => {
            json!({"content": [{"type": "text", "text": structured.to_string()}],
                "structuredContent": structured, "_meta": meta})
        }
    }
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
    // `deferred` is the run's success and no claim about the Worker's end, which comes later (S5).
    let verified = execution["cleanup"] == "verified" || execution["cleanup"] == "deferred";
    let mut out = if status == "completed" && verified && execution["output"].is_object() {
        match serde_json::from_value::<CallToolResult>(completed(&execution["output"], &run)) {
            Ok(mut r) => {
                result::shape(&mut r, modern);
                r
            }
            Err(_) => failure(Code::VerificationFailed, run.clone(), None, modern),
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
        failure(code, run.clone(), None, modern)
    };
    let observed = result::wire_len(id, &out);
    if observed > RESPONSE_CAP {
        let limit = (result::HOST_RESPONSE_BYTES, observed as u64);
        out = failure(Code::ResourceLimitExceeded, run, Some(limit), modern);
    }
    out
}

// What the unit tests see of the runs on their own thread: each run's control and pool, each ledger insertion with whether
// the receipt held a reply, and the ledger a run ended with. `PANICS` makes the next runs unwind before anything else.
#[cfg(test)]
thread_local! {
    static RUNS: std::cell::RefCell<Vec<(Arc<RunCtl>, Arc<Pool>)>> = const { std::cell::RefCell::new(Vec::new()) };
    static SETTLED: std::cell::RefCell<Vec<(u64, Value, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    static LEDGER_END: std::cell::RefCell<Option<BTreeMap<u64, Value>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static PANICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests;

/// m3 R6 private controls of the relay. They drive the production pool and its link task ([`crate::pool`]) with a scripted
/// adapter as the core's stdin and a scripted core; the adapter only takes what it is told to take and records it, the
/// consumer of a run's events is held where a control says so (it acts on nothing), and nothing here decides an outcome. A
/// paused clock stands in for scheduling; every wait is bounded.
#[cfg(test)]
mod relay_order;

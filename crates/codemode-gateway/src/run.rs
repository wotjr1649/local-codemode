//! m2-run-code R2, R3, R6, R8–R10: one `run_code` run relayed to the core (`codemode.exe relay`) over its stdin and
//! stdout. The Gateway starts the core, checks `hello` (pre-run), writes `run` (from its first byte the run is active),
//! answers each `tool_call` through the one Broker decision and keeps the ledger, and turns the core's `result` into the
//! R9 Host result. The Gateway defines the relay frames itself (decision 9); it depends on no core crate.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, JsonObject};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::downstream::{Downstream, RequestScope, SendError};
use crate::record::Code;
use crate::result::{self, NOT_DISPATCHED, ORIGIN_KEY, OUTCOME_UNKNOWN, RESPONSE_RECEIVED};
use crate::settings::{RESERVED_ID, strict_json};
use crate::spawn;
use crate::tools::{self, GET_TOOL_DEFINITION, SEARCH_TOOLS};

pub const CORE_EXE: &str = "codemode.exe";
pub const RELAY_VERSION: u64 = 1;
/// One relay frame, and each direction's total per run (R2).
pub const MAX_FRAME: usize = 1024 * 1024 + 64 * 1024;
pub const MAX_TOTAL: u64 = 3 * 1024 * 1024;
/// R8: preparation from T0 (`cancel{deadline}` when no `started`), execution from `started` and the backstop
/// (10 + 5 + 5 + 5 + 1 s).
pub const PREPARATION: Duration = Duration::from_secs(10);
pub const EXECUTION: Duration = Duration::from_secs(5);
pub const BACKSTOP: Duration = Duration::from_secs(26);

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

/// How the core is started: the fixed executable under the root, or in-memory pipes for tests (R2).
pub enum CoreLaunch {
    /// The repository root; the core is [`core_path`].
    Exe(PathBuf),
    Pipes(Box<dyn Fn() -> io::Result<Core> + Send + Sync>),
}

/// `<root>\target\x86_64-pc-windows-msvc\release\codemode.exe`, the R2 canonical path.
pub fn core_path(root: &Path) -> PathBuf {
    root.join("target")
        .join("x86_64-pc-windows-msvc")
        .join("release")
        .join(CORE_EXE)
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

    fn start(&self, downstream: &Downstream) -> Result<Core, StartError> {
        let root = match self {
            Self::Pipes(open) => return open().map_err(|_| StartError::Failed),
            Self::Exe(root) => root,
        };
        if crate::doctor::check_core(root) != crate::doctor::SynthCheck::Present {
            return Err(StartError::Failed);
        }
        let exe = core_path(root);
        let system_root = std::env::var_os("SystemRoot");
        let spec = spawn::Spec {
            exe: &exe,
            args: &["relay"],
            cwd: exe.parent().unwrap_or(root),
            system_root: system_root.as_deref(),
            kill_on_drop: false,
        };
        // Created suspended, resumed only after the Job check; a failed start keeps no child but the slot's.
        let spawn::Spawned {
            child,
            stdin: input,
            stdout: output,
        } = spawn::start(spawn::Kind::Core, &spec, |h| downstream.job_holds(h)).map_err(
            |failure| match failure {
                spawn::Failure::Job | spawn::Failure::Resume => StartError::Job,
                spawn::Failure::Failed => StartError::Failed,
            },
        )?;
        let kill = Arc::new(Notify::new());
        let (exited, exit) = oneshot::channel::<bool>();
        tokio::spawn(supervise(child, kill.clone(), exited));
        Ok(Core {
            output: Box::new(output),
            input: Box::new(input),
            terminate: Box::new(move || kill.notify_one()),
            // A lost observer is no proof of exit either.
            exit: Box::pin(async move { exit.await.unwrap_or(false) }),
        })
    }
}

/// The core process as its observer task holds it; a seam for the unit tests.
trait Supervised: Send {
    /// Waits for the exit: `true` only when the exit is confirmed.
    fn wait(&mut self) -> impl Future<Output = bool> + Send;
    fn start_kill(&mut self);
}

impl Supervised for spawn::Child {
    async fn wait(&mut self) -> bool {
        spawn::Child::wait(self).await.is_ok()
    }

    fn start_kill(&mut self) {
        spawn::Child::start_kill(self);
    }
}

/// The core's observer: it owns the child, reports whether the exit is confirmed, and kills on request. After an
/// unconfirmed exit it keeps the child and the termination authority until a termination request has acted.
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
            unwind_is_failure(child.wait()).await
        }
    };
    let _ = exited.send(confirmed);
    if !confirmed && !killed {
        request.notified().await;
        child.start_kill();
    }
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
    stop: watch::Sender<Option<Stop>>,
    done: watch::Sender<bool>,
    ipc_version: OnceLock<u64>,
    verdicts: Mutex<Vec<&'static str>>,
}

impl Default for RunCtl {
    fn default() -> Self {
        Self {
            stop: watch::channel(None).0,
            done: watch::channel(false).0,
            ipc_version: OnceLock::new(),
            verdicts: Mutex::default(),
        }
    }
}

impl RunCtl {
    /// The first stop request wins.
    pub fn stop(&self, why: Stop) {
        self.stop.send_if_modified(|s| {
            let first = s.is_none();
            if first {
                *s = Some(why);
            }
            first
        });
    }

    pub fn ended(&self) {
        self.done.send_replace(true);
    }

    /// Waits until the run has ended (its result, core exit or the backstop).
    pub async fn finished(&self) {
        let mut done = self.done.subscribe();
        let _ = done.wait_for(|d| *d).await;
    }

    fn watch(&self) -> watch::Receiver<Option<Stop>> {
        self.stop.subscribe()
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

/// What a run needs from its session.
pub struct Env {
    pub registration: Registration,
    pub principal: Principal,
    pub downstream: Arc<Downstream>,
    pub core: Arc<CoreLaunch>,
}

/// R3: the allowed pairs of the trusted settings plus the two reserved pairs, fixed before the core starts.
pub fn announced(registration: &Registration) -> Vec<(String, String)> {
    let mut pairs = registration.pairs();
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

enum Frame {
    Data(Vec<u8>),
    /// Over the frame or direction cap: refused before allocation; nothing more is parsed.
    Oversize,
    End,
}

/// The core's stdout: frames within the caps, checked before allocation. After a cap is crossed the rest is read and
/// dropped, so the core's exit is still seen.
async fn read_frames(mut r: Box<dyn AsyncRead + Send + Unpin>, tx: mpsc::Sender<Frame>) {
    let mut total: u64 = 0;
    loop {
        let mut header = [0u8; 4];
        if r.read_exact(&mut header).await.is_err() {
            let _ = tx.send(Frame::End).await;
            return;
        }
        let len = u32::from_be_bytes(header) as usize;
        total += 4 + len as u64;
        if len > MAX_FRAME || total > MAX_TOTAL {
            let _ = tx.send(Frame::Oversize).await;
            let mut sink = [0u8; 8192];
            while matches!(r.read(&mut sink).await, Ok(n) if n > 0) {}
            let _ = tx.send(Frame::End).await;
            return;
        }
        let mut body = vec![0; len];
        if r.read_exact(&mut body).await.is_err() {
            let _ = tx.send(Frame::End).await;
            return;
        }
        if tx.send(Frame::Data(body)).await.is_err() {
            return;
        }
    }
}

async fn write_frames(
    mut w: Box<dyn AsyncWrite + Send + Unpin>,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    while let Some(body) = rx.recv().await {
        let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&body);
        if w.write_all(&bytes).await.is_err() || w.flush().await.is_err() {
            return;
        }
    }
}

/// A valid `hello` (exactly `type`, `relay_version` 1 and an integer `ipc_version`) and its `ipc_version`, which is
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
            (
                json!({"status": state, "error": body(result::send_code(&e), limit)}),
                state,
            )
        }
    }
}

/// R6: one relayed `tool_call`: the outcome for the core and, for a tool route, the call's §10.8 state.
async fn dispatch(
    env: &Env,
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
            SEARCH_TOOLS | GET_TOOL_DEFINITION => response(
                tools::discovery(
                    &env.registration,
                    &env.principal,
                    scope,
                    &tool_id,
                    &arguments,
                    modern,
                    id,
                )
                .await,
            ),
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

/// A relayed call from its dispatch on: its ledger identity and the send counters at its start, kept outside the
/// call's future so that every end of the call, abandonment included, settles its ledger entry (R6).
struct Open {
    call_id: u64,
    tool: bool,
    entry: Value,
    lists: u64,
    calls: u64,
}

impl Open {
    fn new(env: &Env, call_id: u64, server_id: &str, tool_id: &str) -> Self {
        let counters = env.downstream.counters();
        let tool = server_id != RESERVED_ID;
        Self {
            call_id,
            tool,
            entry: json!({
                "route": if tool { "tool" } else { "discovery" },
                "server_id": server_id,
                "tool_id": tool_id,
            }),
            lists: counters.tools_list.load(Ordering::Relaxed),
            calls: counters.tools_call.load(Ordering::Relaxed),
        }
    }

    /// The ledger entry with the sends made since dispatch. A tool call without a state was abandoned: after a send
    /// started it is `outcome_unknown` (never retried or completed for the core), before one `not_dispatched`.
    fn settle(self, env: &Env, state: Option<&'static str>, ledger: &mut BTreeMap<u64, Value>) {
        let counters = env.downstream.counters();
        let tool_sends = counters.tools_call.load(Ordering::Relaxed) - self.calls;
        let mut entry = self.entry;
        entry["metadata_sends"] = json!(counters.tools_list.load(Ordering::Relaxed) - self.lists);
        entry["tool_sends"] = json!(tool_sends);
        let state = state.or_else(|| {
            self.tool.then_some(if tool_sends > 0 {
                OUTCOME_UNKNOWN
            } else {
                NOT_DISPATCHED
            })
        });
        if let Some(state) = state {
            entry["downstream_state"] = json!(state);
        }
        ledger.insert(self.call_id, entry);
    }
}

/// The Gateway's writes to the core: within the frame and direction caps, and `cancel` at most once. Writes are
/// queued for the writer task and never awaited, so a core that stops reading cannot hold the run past its backstop;
/// the direction cap bounds the queue.
struct ToCore {
    tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    sent: u64,
    cancelled: bool,
    violation: bool,
}

impl ToCore {
    fn send(&mut self, frame: Value) {
        let bytes = serde_json::to_vec(&frame).unwrap_or_default();
        self.sent += 4 + bytes.len() as u64;
        if bytes.len() > MAX_FRAME || self.sent > MAX_TOTAL {
            // The Gateway's own frame would break the relay caps: never written, handled as a violation.
            return self.violate();
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(bytes);
        }
    }

    fn cancel(&mut self, reason: &str) {
        if !std::mem::replace(&mut self.cancelled, true) {
            self.send(json!({"type": "cancel", "reason": reason}));
        }
    }

    fn violate(&mut self) {
        self.violation = true;
        self.cancel("violation");
    }
}

enum End {
    Result(Value),
    /// Stdout EOF and process exit, both seen, without a result.
    Exit,
    Backstop,
}

type Pending<'a> = Pin<Box<dyn Future<Output = (Value, Option<&'static str>)> + Send + 'a>>;

/// Drops an in-flight call (its downstream cancel goes out on drop, §10.8) and settles its ledger entry.
fn abandon(
    env: &Env,
    pending: &mut Option<(Open, Pending<'_>)>,
    ledger: &mut BTreeMap<u64, Value>,
) {
    if let Some((open, call)) = pending.take() {
        drop(call);
        open.settle(env, None, ledger);
    }
}

/// One run from T0 to its Host result (R2, R3, R8, R9). `ctl` carries Host cancel and session end; the result is shaped
/// for the Host revision and is discarded by the caller when no request is answered.
pub async fn run(
    env: Env,
    code: String,
    input: Option<Value>,
    modern: bool,
    id: Value,
    ctl: Arc<RunCtl>,
) -> CallToolResult {
    let t0 = Instant::now();
    if !env.downstream.job_in_place() {
        return gateway(Code::PolicyNotEnforceable, modern);
    }
    let scope = env.downstream.begin(t0 + BACKSTOP);
    let run_frame = {
        let announced: Vec<Value> = announced(&env.registration)
            .into_iter()
            .map(|(s, t)| json!({"server_id": s, "tool_id": t}))
            .collect();
        let mut run = json!({"type": "run", "relay_version": RELAY_VERSION, "code": code, "announced": announced});
        if let Some(input) = input {
            run["input"] = input;
        }
        run
    };
    let mut stop = ctl.watch();
    let mut core = match env.core.start(&env.downstream) {
        Ok(core) => core,
        Err(StartError::Job) => return gateway(Code::PolicyNotEnforceable, modern),
        Err(StartError::Failed) => return gateway(Code::VerificationFailed, modern),
    };
    let (frames_tx, mut from_core) = mpsc::channel(1);
    tokio::spawn(read_frames(core.output, frames_tx));

    // Pre-run (R3): any fault terminates the core at once; no Worker can exist yet.
    let hello = tokio::select! {
        biased;
        () = async { let _ = stop.wait_for(Option::is_some).await; } => {
            (core.terminate)();
            return gateway(Code::Cancelled, modern);
        }
        _ = sleep_until(t0 + PREPARATION) => None,
        frame = from_core.recv() => frame,
    };
    let ipc_version = match &hello {
        Some(Frame::Data(b)) => hello_ipc_version(b),
        _ => None,
    };
    if matches!(hello, Some(Frame::Data(_) | Frame::Oversize)) {
        ctl.verdict(if ipc_version.is_some() {
            "accept"
        } else {
            "fault"
        });
    }
    let Some(ipc_version) = ipc_version else {
        (core.terminate)();
        return gateway(Code::VerificationFailed, modern);
    };
    let _ = ctl.ipc_version.set(ipc_version);

    // Active from the first byte of run: a Worker may exist from here on.
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(write_frames(core.input, rx));
    let mut to_core = ToCore {
        tx: Some(tx),
        sent: 0,
        cancelled: false,
        violation: false,
    };
    to_core.send(run_frame);
    let mut ledger: BTreeMap<u64, Value> = BTreeMap::new();
    let mut started: Option<Instant> = None;
    let mut last_call: Option<u64> = None;
    let mut pending: Option<(Open, Pending<'_>)> = None;
    let mut stop_seen = false;
    // `observed`: the exit observation finished; `exited`: it confirmed exit.
    let (mut eof, mut observed, mut exited) = (false, false, false);
    let end = loop {
        let prepare = (started.is_none() && !to_core.cancelled).then_some(t0 + PREPARATION);
        tokio::select! {
            biased;
            _ = sleep_until(t0 + BACKSTOP) => break End::Backstop,
            why = async { stop.wait_for(Option::is_some).await.ok().and_then(|w| *w) }, if !stop_seen => {
                stop_seen = true;
                abandon(&env, &mut pending, &mut ledger);
                if let Some(why) = why {
                    to_core.cancel(match why {
                        Stop::User => "user",
                        Stop::Shutdown => "shutdown",
                    });
                }
            }
            _ = sleep_until(prepare.unwrap_or(t0)), if prepare.is_some() => {
                to_core.cancel("deadline");
            }
            (outcome, state) = async { pending.as_mut().map(|(_, f)| f).unwrap().await }, if pending.is_some() => {
                if let Some((open, _)) = pending.take() {
                    let call_id = open.call_id;
                    open.settle(&env, state, &mut ledger);
                    to_core.send(json!({"type": "tool_result", "call_id": call_id, "outcome": outcome}));
                }
            }
            frame = from_core.recv(), if !eof => {
                let bytes = match frame {
                    None | Some(Frame::End) => {
                        eof = true;
                        if exited {
                            break End::Exit;
                        }
                        continue;
                    }
                    Some(Frame::Oversize) => {
                        ctl.verdict("violation");
                        abandon(&env, &mut pending, &mut ledger);
                        to_core.violate();
                        continue;
                    }
                    Some(Frame::Data(bytes)) => bytes,
                };
                let frame = core_frame(&bytes);
                let accepted = match frame {
                    Some(CoreFrame::Result(execution)) => {
                        ctl.verdict("accept");
                        break End::Result(execution);
                    }
                    // After a violation, frames are drained and discarded until result, exit or the backstop.
                    Some(_) if to_core.violation => true,
                    Some(CoreFrame::Started) if started.is_none() && last_call.is_none() => {
                        let now = Instant::now();
                        started = Some(now);
                        scope.narrow(now + EXECUTION);
                        true
                    }
                    Some(CoreFrame::ToolCall { call_id, server_id, tool_id, arguments })
                        if started.is_some()
                            && pending.is_none()
                            && last_call.is_none_or(|last| call_id > last) =>
                    {
                        last_call = Some(call_id);
                        // A call the core sent before it saw the cancel is not answered; the core abandons it.
                        if !to_core.cancelled {
                            let open = Open::new(&env, call_id, &server_id, &tool_id);
                            let call = dispatch(&env, &scope, server_id, tool_id, arguments, modern, &id);
                            pending = Some((open, Box::pin(call)));
                        }
                        true
                    }
                    None if to_core.violation => false,
                    _ => {
                        abandon(&env, &mut pending, &mut ledger);
                        to_core.violate();
                        false
                    }
                };
                ctl.verdict(if accepted { "accept" } else { "violation" });
            }
            confirmed = &mut core.exit, if !observed => {
                observed = true;
                exited = confirmed;
                if exited && eof {
                    break End::Exit;
                }
            }
        }
    };
    abandon(&env, &mut pending, &mut ledger);
    // Closing the core's stdin. The process is supervised until it exits (a result or stdout EOF is no proof); at the
    // backstop it is terminated (R8, R10).
    to_core.tx = None;
    let exited = if observed {
        exited
    } else {
        timeout_at(t0 + BACKSTOP, &mut core.exit)
            .await
            .unwrap_or(false)
    };
    if !exited {
        // An unproven exit (no exit yet, or a failed observation) is terminated at the original deadline, not before.
        sleep_until(t0 + BACKSTOP).await;
        (core.terminate)();
    }
    match end {
        End::Backstop => gateway(Code::CleanupFailed, modern),
        End::Result(execution) if !exited => {
            failure(Code::CleanupFailed, run_object(&execution, &ledger), modern)
        }
        End::Result(execution) if to_core.violation => failure(
            Code::VerificationFailed,
            run_object(&execution, &ledger),
            modern,
        ),
        _ if to_core.violation => gateway(Code::VerificationFailed, modern),
        End::Exit => gateway(Code::CleanupFailed, modern),
        End::Result(execution) => present(&execution, &ledger, modern, &id),
    }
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

/// The failure form: `isError`, the code's fixed message, `{"codemode": {"error", "run"}}` and no output.
fn failure(code: Code, run: Value, modern: bool) -> CallToolResult {
    let mut r = gateway(code, modern);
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
    if !result::fits(id, &out) {
        let observed = result::wire_len(id, &out) as u64;
        let code = Code::ResourceLimitExceeded;
        out = failure(code, run, modern);
        result::set_limit(&mut out, result::HOST_RESPONSE_BYTES, observed);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn core_downstream(job: Arc<dyn crate::job::JobProvider + Send + Sync>) -> Downstream {
        use crate::settings::{Host, Mode, Settings};
        Downstream::new(
            Registration::from_settings(&Settings {
                profiles: BTreeMap::new(),
                servers: vec![],
            }),
            Principal {
                mode: Mode::H,
                host: Host::Codex,
            },
            job,
            crate::downstream::Launch::Pipes(Box::new(|| Err(io::ErrorKind::Unsupported.into()))),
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

        let root = fixture(
            "run-core-slot",
            r"target\x86_64-pc-windows-msvc\release\codemode.exe",
        );
        let launch = CoreLaunch::Exe(root);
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

    #[test]
    fn hello_and_core_frames() {
        assert_eq!(
            hello_ipc_version(br#"{"type":"hello","relay_version":1,"ipc_version":2}"#),
            Some(2)
        );
        for bad in [
            &br#"{"type":"hello","ipc_version":2}"#[..],
            br#"{"type":"hello","relay_version":2,"ipc_version":2}"#,
            br#"{"type":"hello","relay_version":"1","ipc_version":2}"#,
            br#"{"type":"hello","relay_version":1,"ipc_version":2,"x":1}"#,
            br#"{"type":"hello","relay_version":1,"relay_version":1,"ipc_version":2}"#,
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
}

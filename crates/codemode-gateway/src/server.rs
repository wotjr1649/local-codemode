//! R3 and R4: the rmcp `ServerHandler` for the Host. Exactly the two supported revisions, the client identity check on
//! every request, the tools capability only (`listChanged: false`), and one session served over the I/O guard.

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
use rmcp::service::RequestContext;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};

use crate::broker::{Principal, Registration};
use crate::budget;
use crate::downstream::{Downstream, Launch, REVISIONS};
use crate::guard::{Answer, HostGuard, HostHandle, LINE_CAP, Refusal, SessionEnd};
use crate::job::JobProvider;
use crate::record::{Code, JobResult, Method, Record, Revision};
use crate::result::{self, NOT_DISPATCHED};
use crate::run::{self, CoreLaunch, RunCtl, Stop};
use crate::settings::{Mode, Profile, Settings};
use crate::start::{HintResult, IdentityCheck, check_client_identity};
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
        let mut states = self.call_states.lock().unwrap_or_else(|e| e.into_inner());
        if states.len() == CALL_STATES {
            states.pop_front();
        }
        states.push_back((id, state));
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
        let refused = why == Refusal::Identity
            || meta
                .and_then(|m| m.get(CLIENT_INFO_KEY))
                .is_some_and(|info| {
                    let info = serde_json::from_value::<Implementation>(info.clone()).ok();
                    let name = info.as_ref().map(|i| i.name.as_str());
                    check_client_identity(principal.host, true, name) != IdentityCheck::Accept
                });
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

/// `serve` from the Job step (R6) on: one Host session over `input` and `output` through the guard, with record
/// versions going to `publish` while it runs (None when the profile keeps no record), then synth killed through its
/// handle (at most 1 s) and the final version published within [`RECORD_WAIT`]. Returns how the session ended, the
/// final record, and the fixed R11 line still to print when that version failed or ran out of time (None when it
/// was published, nothing records, or this process already printed the line); the caller exits. `job` is the seam:
/// `SelfJob` in the executable, a fake in tests.
#[allow(clippy::too_many_arguments)]
pub async fn run<R, W, S>(
    settings: &Settings,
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
    let principal = Principal {
        mode: profile.mode,
        host: profile.host,
    };
    let registration = Registration::from_settings(settings);
    let downstream = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        job,
        launch,
    ));
    let job_result = if downstream.job_in_place() {
        JobResult::Ok
    } else {
        JobResult::Failed
    };
    let sink = Sink::new(Record::new(name, profile.mode, hint, job_result));
    // Before the guard exists no producer has run: no request, guard answer, synth start or late reply.
    let baseline = sink.snapshot();
    let guard = HostGuard::spawn(input, output, guard_answer(principal, sink.clone()));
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
    gateway.end_run().await;
    downstream.shutdown().await;
    let record = now();
    let line = match writer {
        None => None,
        Some((last, done)) => {
            let _ = last.send(record.clone());
            let published = matches!(tokio::time::timeout(RECORD_WAIT, done).await, Ok(Ok(true)));
            if published {
                None
            } else {
                crate::record::failure_line()
            }
        }
    };
    (end, record, line)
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

/// Frees a cancelled active admission slot once the handler has ended, however it ends.
struct Ended<'a>(&'a Inner, Value);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        if let Some(host) = self.0.host.get() {
            host.handler_ended(&self.1);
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
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let checked = if !budget::input_fits(Some(&args)) {
            Err(Code::ResourceLimitExceeded)
        } else {
            match tools::run_code_args(&args) {
                None => Err(Code::InvalidRequest),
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
        *self.run.lock().unwrap() = Some(ctl.clone());
        let env = run::Env {
            registration: self.registration.clone(),
            principal: self.principal,
            downstream: self.downstream.clone(),
            core: self.core.clone(),
        };
        let sink = self.sink.clone();
        let task_ctl = ctl.clone();
        let mut task = tokio::spawn(async move {
            let out = run::run(env, code, input, modern, id, task_ctl.clone()).await;
            // Counted here, so a result discarded after a session end still counts (R8, R11).
            if let Some(code) = result::result_code(&out) {
                sink.with(|r| r.count_code(code));
            }
            task_ctl.ended();
            out
        });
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
        let mut active = self.run.lock().unwrap();
        if active.as_ref().is_some_and(|a| Arc::ptr_eq(a, &ctl)) {
            *active = None;
        }
        drop(active);
        match out {
            Some(Ok(out)) => Ok(out.into()),
            Some(Err(_)) => {
                let mut out = result::gateway_result(Code::VerificationFailed, None);
                result::shape(&mut out, modern);
                Ok(out.into())
            }
            // rmcp discards the response of a cancelled request.
            None => Err(ErrorData::internal_error("cancelled", None)),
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
        for info in &seen {
            let name = info.as_ref().map(|i| i.name.as_str());
            if check_client_identity(self.principal.host, true, name) != IdentityCheck::Accept {
                return Err(ErrorData::invalid_params(IDENTITY_REFUSED, None));
            }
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

    /// R8 session end with an active run: `cancel{shutdown}`, then wait for its result, core exit or backstop.
    pub async fn end_run(&self) {
        let active = self.0.run.lock().unwrap().clone();
        if let Some(ctl) = active {
            ctl.stop(Stop::Shutdown);
            ctl.finished().await;
        }
    }

    /// Serves one Host session through the guard's pipes until the guard or rmcp ends it. The caller then takes the
    /// R6 shutdown path.
    pub async fn serve(self, guard: HostGuard) -> SessionEnd {
        let HostGuard {
            rmcp_input,
            rmcp_output,
            handle,
        } = guard;
        let _ = self.0.host.set(handle.clone());
        let transport =
            AsyncRwTransport::new_server(rmcp_input, rmcp_output).with_max_line_length(LINE_CAP);
        let rmcp = async {
            if let Ok(running) = ServiceExt::serve(self, transport).await {
                let _ = running.waiting().await;
            }
        };
        tokio::select! {
            end = handle.wait_end() => end,
            () = rmcp => handle.ended().unwrap_or(SessionEnd::RmcpClosed),
        }
    }
}

impl ServerHandler for Gateway {
    fn get_info(&self) -> ServerConfig {
        let mut tools = ToolsCapability::default();
        tools.list_changed = Some(false);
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
        let id = request_id(&context);
        let _ended = Ended(g, id.clone());
        g.begin(Method::ToolsList, &context);
        g.identity(&context, None)?;
        let modern = modern(&context);
        let scope = budget::begin(&g.downstream);
        let work = async {
            match g.principal.mode {
                Mode::G => Ok(tools::list_result(tools::g_tools(), modern)),
                Mode::H => {
                    let (list, left_out) =
                        tools::h_list(&g.registration, &g.principal, &scope, modern).await?;
                    g.sink.with(|r| {
                        r.unexpressible_tools = r.unexpressible_tools.saturating_add(left_out);
                    });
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
        g.count(out.as_ref().err().and_then(result::error_code));
        out
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let g = &*self.0;
        let id = request_id(&context);
        let _ended = Ended(g, id.clone());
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
            return g.run_code(request, &context, modern, id).await;
        }
        let scope = budget::begin(&g.downstream);
        let (reg, principal) = (&g.registration, &g.principal);
        let work = async {
            match principal.mode {
                Mode::G => tools::g_call(reg, principal, &scope, request, modern, &id).await,
                Mode::H => tools::h_call(reg, principal, &scope, request, modern, &id).await,
            }
        };
        // Dropping the work on a Host cancel sends notifications/cancelled downstream when a call is in flight.
        let out = tokio::select! {
            () = context.ct.cancelled() => None,
            out = work => Some(out),
        };
        if h {
            let state = match &out {
                Some(out) => result::call_state(out),
                None => scope.abandon(),
            };
            g.sink.end_call(id.clone(), state);
        }
        // rmcp discards the response of a cancelled request.
        let Some(out) = out else {
            return Err(ErrorData::internal_error("cancelled", None));
        };
        g.count(match &out {
            Ok(r) => result::result_code(r),
            Err(e) => result::error_code(e),
        });
        out.map(CallToolResponse::from)
    }
}

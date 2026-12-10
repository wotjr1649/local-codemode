//! R3 and R4: the rmcp `ServerHandler` for the Host. Exactly the two supported revisions, the client identity check on
//! every request, the tools capability only (`listChanged: false`), and one session served over the I/O guard.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, OnceLock};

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
use crate::guard::{BusyAnswer, HostGuard, HostHandle, InvalidAnswer, LINE_CAP, SessionEnd};
use crate::job::JobProvider;
use crate::record::{Code, JobResult, Method, Record, Revision};
use crate::result::{self, NOT_DISPATCHED};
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
/// R4: the H answer to malformed tools/call input.
pub const INVALID_ARGUMENTS: &str = "invalid arguments";

/// What one session observed, for the R11 record.
#[derive(Debug)]
pub struct Sink {
    pub record: Mutex<Record>,
}

impl Sink {
    pub fn new(record: Record) -> Arc<Self> {
        Arc::new(Self {
            record: Mutex::new(record),
        })
    }

    /// A copy of the record as it stands.
    pub fn snapshot(&self) -> Record {
        self.with(|r| r.clone())
    }

    fn with<T>(&self, f: impl FnOnce(&mut Record) -> T) -> T {
        f(&mut self.record.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// The guard's `Busy` answer in the R8 shape: a Gateway result for tools/call (`not_dispatched` in H) and a
/// Gateway JSON-RPC error for tools/list. It counts the request and the code in the record.
pub fn busy_answer(mode: Mode, sink: Arc<Sink>) -> BusyAnswer {
    Arc::new(move |id: &Value, method: &str| {
        let modern = sink.with(|r| {
            r.count_method(Method::from_name(method));
            r.count_code(Code::Busy);
            r.host_revision == Revision::V20260728
        });
        let body = if method == "tools/call" {
            let mut busy =
                result::gateway_result(Code::Busy, (mode == Mode::H).then_some(NOT_DISPATCHED));
            result::shape(&mut busy, modern);
            json!({"jsonrpc": "2.0", "id": id, "result": busy})
        } else {
            json!({"jsonrpc": "2.0", "id": id, "error": result::gateway_rpc_error(Code::Busy, None)})
        };
        serde_json::to_vec(&body).unwrap_or_default()
    })
}

/// The guard's answer to a malformed tools/call, which never reaches rmcp: JSON-RPC `-32602` "invalid arguments" in H
/// and the `InvalidRequest` result in G (R4), echoing no input. A present per-request identity is still checked first
/// (R3); a 2025-11-25 session's identity was checked at initialize. It counts the request and the G code.
pub fn invalid_answer(principal: Principal, sink: Arc<Sink>) -> InvalidAnswer {
    Arc::new(move |id: &Value, message: &Value| {
        let meta = message.pointer("/params/_meta");
        let identity = meta.and_then(|m| m.get(CLIENT_INFO_KEY));
        // A 2026-07-28 request names its revision; a 2025-11-25 session's was recorded at initialize.
        let inline = meta
            .and_then(|m| m.get(PROTOCOL_VERSION_KEY))
            .and_then(Value::as_str)
            .map(Revision::from_negotiated);
        let refused = identity.is_some_and(|i| {
            let name = i.get("name").and_then(Value::as_str);
            check_client_identity(principal.host, true, name) != IdentityCheck::Accept
        });
        let g = principal.mode == Mode::G && !refused;
        let modern = sink.with(|r| {
            r.count_method(Method::ToolsCall);
            if g {
                r.count_code(Code::InvalidRequest);
            }
            inline.unwrap_or(r.host_revision) == Revision::V20260728
        });
        let body = if refused {
            json!({"jsonrpc": "2.0", "id": id, "error": ErrorData::invalid_params(IDENTITY_REFUSED, None)})
        } else if g {
            let mut invalid = result::gateway_result(Code::InvalidRequest, None);
            result::shape(&mut invalid, modern);
            json!({"jsonrpc": "2.0", "id": id, "result": invalid})
        } else {
            json!({"jsonrpc": "2.0", "id": id, "error": ErrorData::invalid_params(INVALID_ARGUMENTS, None)})
        };
        serde_json::to_vec(&body).unwrap_or_default()
    })
}

/// `serve` from the Job step (R6) on: one Host session over `input` and `output` through the guard, then synth killed
/// through its handle (at most 1 s). Returns how the session ended and the completed record; the caller writes the
/// record and exits. `job` is the seam: `SelfJob` in the executable, a fake in tests.
#[allow(clippy::too_many_arguments)]
pub async fn run<R, W>(
    settings: &Settings,
    name: &str,
    profile: Profile,
    hint: HintResult,
    job: &dyn JobProvider,
    launch: Launch,
    input: R,
    output: W,
) -> (SessionEnd, Record)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let job_in_place = job.contain_self().is_ok();
    let principal = Principal {
        mode: profile.mode,
        host: profile.host,
    };
    let registration = Registration::from_settings(settings);
    let downstream = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        job_in_place,
        launch,
    ));
    let job_result = if job_in_place {
        JobResult::Ok
    } else {
        JobResult::Failed
    };
    let sink = Sink::new(Record::new(name, profile.mode, hint, job_result));
    let guard = HostGuard::spawn(
        input,
        output,
        busy_answer(profile.mode, sink.clone()),
        invalid_answer(principal, sink.clone()),
    );
    let host = guard.handle.clone();
    let end = Gateway::new(registration, principal, downstream.clone(), sink.clone())
        .serve(guard)
        .await;
    downstream.shutdown().await;
    let mut record = sink.snapshot();
    record.synth_revision = downstream
        .negotiated()
        .map_or(Revision::None, |v| Revision::from_negotiated(v.as_str()));
    record.late_replies = downstream.late();
    // Requests the guard answered with -32601 never reached a handler.
    let unrouted = host
        .stats()
        .method_not_found
        .load(std::sync::atomic::Ordering::Relaxed);
    record.methods.other = record.methods.other.saturating_add(unrouted);
    (end, record)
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
    /// Counts one request and records the Host revision it runs under.
    fn begin(&self, method: Method, context: &RequestContext<RoleServer>) {
        let revision = context
            .protocol_version()
            .map_or(Revision::None, |v| Revision::from_negotiated(v.as_str()));
        self.sink.with(|r| {
            r.count_method(method);
            if revision != Revision::None {
                r.host_revision = revision;
            }
        });
    }

    fn count(&self, code: Option<Code>) {
        if let Some(code) = code {
            self.sink.with(|r| r.count_code(code));
        }
    }

    /// R3 on one request. A present per-request identity must be well formed and match; initialize carries a
    /// required one; a legacy session keeps its initialize identity; a 2026-07-28 request may omit it (UNVERIFIED).
    fn identity(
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
    pub fn new(
        registration: Registration,
        principal: Principal,
        downstream: Arc<Downstream>,
        sink: Arc<Sink>,
    ) -> Self {
        Self(Arc::new(Inner {
            registration,
            principal,
            downstream,
            sink,
            host: OnceLock::new(),
        }))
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
        g.identity(&context, None)?;
        let modern = modern(&context);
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
            () = context.ct.cancelled() => return Err(ErrorData::internal_error("cancelled", None)),
            out = work => out,
        };
        g.count(match &out {
            Ok(r) => result::result_code(r),
            Err(e) => result::error_code(e),
        });
        out.map(CallToolResponse::from)
    }
}

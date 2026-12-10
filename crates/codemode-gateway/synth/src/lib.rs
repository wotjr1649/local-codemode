//! Fixed synthetic MCP server of spec R6, used by the Gateway's Broker path and tests.
//!
//! It reads no files, opens no network, starts no process and reads no environment variable.

pub mod tools;

use std::{borrow::Cow, ffi::OsStr};

use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, ConstString, DiscoverRequestMethod,
        Implementation, JsonRpcMessage, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ServerCapabilities, ServerConfig, ServerJsonRpcMessage,
    },
    service::{
        RequestContext, RunningService, RxJsonRpcMessage, ServerInitializeError, TxJsonRpcMessage,
    },
    transport::{Transport, async_rw::AsyncRwTransport},
};
use tokio::io::{AsyncRead, AsyncWrite};

/// The only argument synth accepts: serve MCP revision 2025-11-25 alone.
pub const LEGACY_ONLY_ARG: &str = "--legacy-only";

/// Cache TTL hint (3,600 s) on every tools/list response whose revision defines one.
pub const LIST_TTL_MS: u64 = 3_600_000;

const LEGACY_ONLY: &[ProtocolVersion] = &[ProtocolVersion::V_2025_11_25];
const BOTH: &[ProtocolVersion] = &[ProtocolVersion::V_2025_11_25, ProtocolVersion::V_2026_07_28];

/// Returns `Some(legacy_only)` for an accepted argument list (program name excluded).
pub fn parse_args<A: AsRef<OsStr>>(args: &[A]) -> Option<bool> {
    match args {
        [] => Some(false),
        [arg] if arg.as_ref() == OsStr::new(LEGACY_ONLY_ARG) => Some(true),
        _ => None,
    }
}

/// Serves synth over one read/write pair through rmcp's async read/write transport.
pub async fn serve<R, W>(
    legacy_only: bool,
    read: R,
    write: W,
) -> Result<RunningService<RoleServer, Synth>, Box<ServerInitializeError>>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let inner = AsyncRwTransport::new_server(read, write);
    Synth::new(legacy_only)
        .serve(SynthTransport { inner, legacy_only })
        .await
        .map_err(Box::new)
}

/// Under `--legacy-only`, answers `server/discover` with -32601 as a 2025-11-25 server does.
/// This sits below rmcp because rmcp validates a discover request's modern metadata before any
/// handler could refuse it.
struct SynthTransport<T> {
    inner: T,
    legacy_only: bool,
}

impl<T: Transport<RoleServer>> Transport<RoleServer> for SynthTransport<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.inner.send(item)
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        loop {
            match self.inner.receive().await? {
                JsonRpcMessage::Request(request)
                    if self.legacy_only
                        && request.request.method() == DiscoverRequestMethod::VALUE =>
                {
                    let error = McpError::method_not_found::<DiscoverRequestMethod>();
                    let reply = ServerJsonRpcMessage::error(error, Some(request.id));
                    self.inner.send(reply).await.ok()?;
                }
                message => return Some(message),
            }
        }
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Synth {
    legacy_only: bool,
}

impl Synth {
    pub fn new(legacy_only: bool) -> Self {
        Self { legacy_only }
    }
}

impl ServerHandler for Synth {
    #[expect(
        deprecated,
        reason = "synth sends log notifications, so it declares logging"
    )]
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_logging()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_server_info(Implementation::new(
            "codemode-synth-server",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    // Replaces rmcp's default list of five revisions.
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(if self.legacy_only { LEGACY_ONLY } else { BOTH })
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // rmcp drops the hint for 2025-11-25 peers: that revision has no cache hint fields.
        Ok(ListToolsResult::with_all_items(tools::catalog()).with_ttl_ms(LIST_TTL_MS))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let modern = context
            .protocol_version()
            .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
        tools::call(&request.name, request.arguments, modern, &context.peer).await
    }
}

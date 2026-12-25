//! Fixed synthetic MCP server of spec R6, used by the Gateway's Broker path and tests.
//!
//! It reads no files, opens no network, starts no process and reads no environment variable.

pub mod tools;

use std::{borrow::Cow, ffi::OsStr, time::Duration};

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

/// Serve MCP revision 2025-11-25 alone.
pub const LEGACY_ONLY_ARG: &str = "--legacy-only";
/// `--delay-ms <0..=DELAY_MS_MAX>`: every `tools/call` waits this long before it answers.
pub const DELAY_MS_ARG: &str = "--delay-ms";
pub const DELAY_MS_MAX: u64 = 5_000;
/// `--shift <0..=SHIFT_MAX>`: `dataset` serves other amounts, so that several instances hold different records.
pub const SHIFT_ARG: &str = "--shift";
pub const SHIFT_MAX: i64 = 7;

/// `--held-out`: the four tools of [`tools::HELD_OUT`] follow the catalog.
pub const HELD_OUT_ARG: &str = "--held-out";

/// The start options; all are off by default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Options {
    pub legacy_only: bool,
    pub delay: Duration,
    pub shift: i64,
    pub held_out: bool,
}

/// Cache TTL hint (3,600 s) on every tools/list response whose revision defines one.
pub const LIST_TTL_MS: u64 = 3_600_000;

const LEGACY_ONLY: &[ProtocolVersion] = &[ProtocolVersion::V_2025_11_25];
const BOTH: &[ProtocolVersion] = &[ProtocolVersion::V_2025_11_25, ProtocolVersion::V_2026_07_28];

/// Returns the options of an accepted argument list (program name excluded): each option at most once.
pub fn parse_args<A: AsRef<OsStr>>(args: &[A]) -> Option<Options> {
    let mut options = Options::default();
    let mut delay = None;
    let mut shift = None;
    let mut args = args.iter().map(AsRef::as_ref);
    while let Some(arg) = args.next() {
        if arg == LEGACY_ONLY_ARG && !options.legacy_only {
            options.legacy_only = true;
        } else if arg == HELD_OUT_ARG && !options.held_out {
            options.held_out = true;
        } else if arg == DELAY_MS_ARG && delay.is_none() {
            let ms = args.next()?.to_str()?.parse().ok()?;
            delay = Some((ms <= DELAY_MS_MAX).then(|| Duration::from_millis(ms))?);
        } else if arg == SHIFT_ARG && shift.is_none() {
            let value = args.next()?.to_str()?.parse().ok()?;
            shift = Some((0..=SHIFT_MAX).contains(&value).then_some(value)?);
        } else {
            return None;
        }
    }
    options.delay = delay.unwrap_or_default();
    options.shift = shift.unwrap_or_default();
    Some(options)
}

/// Serves synth over one read/write pair through rmcp's async read/write transport.
pub async fn serve<R, W>(
    options: Options,
    read: R,
    write: W,
) -> Result<RunningService<RoleServer, Synth>, Box<ServerInitializeError>>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let inner = AsyncRwTransport::new_server(read, write);
    let Options {
        legacy_only,
        delay,
        shift,
        held_out,
    } = options;
    Synth {
        delay,
        shift,
        held_out: held_out.then(tools::HeldOut::default),
        ..Synth::new(legacy_only)
    }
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

#[derive(Clone, Debug)]
pub struct Synth {
    legacy_only: bool,
    delay: Duration,
    shift: i64,
    meetings: tools::Meetings,
    held_out: Option<tools::HeldOut>,
}

impl Synth {
    pub fn new(legacy_only: bool) -> Self {
        Self {
            legacy_only,
            delay: Duration::ZERO,
            shift: 0,
            meetings: tools::Meetings::default(),
            held_out: None,
        }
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
        Ok(
            ListToolsResult::with_all_items(tools::catalog(self.held_out.is_some()))
                .with_ttl_ms(LIST_TTL_MS),
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let modern = context
            .protocol_version()
            .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
        // A zero sleep would still wait for a timer tick, which the no-delay cells would measure.
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        tools::call(
            &request.name,
            request.arguments,
            modern,
            &context,
            &self.meetings,
            self.shift,
            self.held_out.as_ref(),
        )
        .await
    }
}

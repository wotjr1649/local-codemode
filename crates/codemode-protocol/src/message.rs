//! The IPC v3 envelope and the closed message union (ipc-protocol, long-parallel-runs spec S7). Fields are required
//! unless stated optional, and extra fields are refused.

use crate::codec::{Json, WireError, parse};
use crate::{ErrorCode, PROTOCOL_VERSION, limits};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Host,
    Worker,
}

/// Host가 만든 128비트 난수의 소문자 hex 32자.
#[derive(Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct RunId(String);

impl RunId {
    pub fn parse(text: &str) -> Result<Self, WireError> {
        if text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(text.to_owned()))
        } else {
            Err(WireError::Schema("run_id"))
        }
    }

    /// 난수 출처는 Host(sandbox/cli) 소관이다.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(32);
        for b in bytes {
            text.push(HEX[usize::from(b >> 4)] as char);
            text.push(HEX[usize::from(b & 0xF)] as char);
        }
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// spec §5의 수명주기 상태 이름. Error.stage는 이 중 하나여야 한다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    Validated,
    Probed,
    Prepared,
    Bootstrapping,
    Ready,
    Running,
    Stopping,
    Reaped,
}

impl Stage {
    const ALL: [Self; 8] = [
        Self::Validated,
        Self::Probed,
        Self::Prepared,
        Self::Bootstrapping,
        Self::Ready,
        Self::Running,
        Self::Stopping,
        Self::Reaped,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validated => "Validated",
            Self::Probed => "Probed",
            Self::Prepared => "Prepared",
            Self::Bootstrapping => "Bootstrapping",
            Self::Ready => "Ready",
            Self::Running => "Running",
            Self::Stopping => "Stopping",
            Self::Reaped => "Reaped",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stage| stage.as_str() == name)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub stage: Stage,
    /// 가린 UTF-8, 최대 1 KiB.
    pub message: String,
    /// The cap that was crossed (m2-run-code spec R4). Allowed with ResourceLimitExceeded, and with InvalidRequest only
    /// for the request-validation kinds.
    pub limit: Option<Limit>,
}

/// The limit detail kinds that may cross IPC in an ErrorBody (m2-run-code spec R4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LimitKind {
    ArgumentBytes,
    ToolCalls,
    BridgeBytes,
    WorkerResultBytes,
    WorkerFrameBytes,
    WorkerStdoutDeclaredBytes,
    WorkerStdoutBytes,
    WorkerStderrBytes,
    CodeBytes,
    RequestBytes,
    PrepareTime,
    JsHeap,
    JsTime,
    CpuTime,
    DownstreamSends,
    DownstreamReceiveBytes,
}

impl LimitKind {
    const ALL: [Self; 16] = [
        Self::ArgumentBytes,
        Self::ToolCalls,
        Self::BridgeBytes,
        Self::WorkerResultBytes,
        Self::WorkerFrameBytes,
        Self::WorkerStdoutDeclaredBytes,
        Self::WorkerStdoutBytes,
        Self::WorkerStderrBytes,
        Self::CodeBytes,
        Self::RequestBytes,
        Self::PrepareTime,
        Self::JsHeap,
        Self::JsTime,
        Self::CpuTime,
        Self::DownstreamSends,
        Self::DownstreamReceiveBytes,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ArgumentBytes => "argument_bytes",
            Self::ToolCalls => "tool_calls",
            Self::BridgeBytes => "bridge_bytes",
            Self::WorkerResultBytes => "worker_result_bytes",
            Self::WorkerFrameBytes => "worker_frame_bytes",
            Self::WorkerStdoutDeclaredBytes => "worker_stdout_declared_bytes",
            Self::WorkerStdoutBytes => "worker_stdout_bytes",
            Self::WorkerStderrBytes => "worker_stderr_bytes",
            Self::CodeBytes => "code_bytes",
            Self::RequestBytes => "request_bytes",
            Self::PrepareTime => "prepare_time",
            Self::JsHeap => "js_heap",
            Self::JsTime => "js_time",
            Self::CpuTime => "cpu_time",
            Self::DownstreamSends => "downstream_sends",
            Self::DownstreamReceiveBytes => "downstream_receive_bytes",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// The two request-validation kinds, whose code stays InvalidRequest.
    pub fn request(self) -> bool {
        matches!(self, Self::CodeBytes | Self::RequestBytes)
    }
}

/// `observed` is a JSON integer `0..2^53-1` in the unit of its kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limit {
    pub kind: LimitKind,
    pub observed: u64,
}

impl Limit {
    pub const MAX_OBSERVED: u64 = (1 << 53) - 1;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CancelReason {
    User,
    Deadline,
    Shutdown,
    Violation,
}

impl CancelReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Deadline => "deadline",
            Self::Shutdown => "shutdown",
            Self::Violation => "violation",
        }
    }
}

/// Start의 profile_id(spec §6.1). Conformance는 [D-4] 시험 정책이며 native_fixture만 싣는다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileId {
    P0,
    Conformance,
}

impl ProfileId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::Conformance => "conformance",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Payload {
    /// 검토된 고정 자체 Worker manifest의 fixture ID만 받는다.
    NativeFixture { fixture_id: String, input: Json },
    /// M1 이후 단계용. M0 HostSession은 거부한다.
    Javascript { code: String, input: Json },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CallOutcome {
    /// MCP 도구 결과 객체 원문(content 필수, structuredContent/isError/_meta 선택)을 그대로 보존한다.
    Response(Json),
    /// JSON-RPC 오류는 tool isError로 바꾸지 않는다. data 부재와 null을 구분한다.
    RpcError {
        code: i64,
        message: String,
        data: Option<Json>,
    },
    NotDispatched(ErrorBody),
    OutcomeUnknown(ErrorBody),
    /// A complete reply that cannot be presented: `{status:"response_received", error:ErrorBody}`.
    ResponseError(ErrorBody),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Output {
    pub value: Json,
    pub content: Vec<Json>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Message {
    Hello {
        worker_build_id: String,
    },
    Start {
        profile: ProfileId,
        payload: Payload,
    },
    ToolCall {
        call_id: u32,
        server_id: String,
        tool_id: String,
        arguments: Json,
    },
    ToolResult {
        call_id: u32,
        outcome: CallOutcome,
    },
    Result {
        output: Output,
    },
    Cancel {
        reason: CancelReason,
    },
    Error(ErrorBody),
    /// The last frame of a run; `reusable` false stops new scripts in this Worker (S5).
    Closed {
        reusable: bool,
    },
}

impl Message {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "Hello",
            Self::Start { .. } => "Start",
            Self::ToolCall { .. } => "ToolCall",
            Self::ToolResult { .. } => "ToolResult",
            Self::Result { .. } => "Result",
            Self::Cancel { .. } => "Cancel",
            Self::Error(_) => "Error",
            Self::Closed { .. } => "Closed",
        }
    }

    /// 이 메시지를 보낼 수 있는 쪽. Error는 양방향이라 None.
    pub fn sender(&self) -> Option<Side> {
        match self {
            Self::Hello { .. }
            | Self::ToolCall { .. }
            | Self::Result { .. }
            | Self::Closed { .. } => Some(Side::Worker),
            Self::Start { .. } | Self::ToolResult { .. } | Self::Cancel { .. } => Some(Side::Host),
            Self::Error(_) => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Envelope {
    /// For Hello, which belongs to no run, the Worker's ID: the wire names it `worker_id`.
    pub run_id: RunId,
    pub seq: u32,
    pub message: Message,
}

/// 한 프레임 본문을 envelope로 검증한다. from은 실제 채널에서 이 프레임을 보낸 쪽이다.
pub fn decode(frame: &[u8], from: Side) -> Result<Envelope, WireError> {
    let mut root = parse(frame)?;
    // The body is moved out of the parsed frame, and each free-form value out of the body, so that none is held twice.
    // A frame without a body fails in `fields`.
    let body = take(&mut root, "body");
    let p = fields(
        &root,
        "envelope",
        &["version", "seq", "kind", "body"],
        &["run_id", "worker_id"],
    )?;
    if as_u32(req(p, "version")?, "version")? != PROTOCOL_VERSION {
        return Err(WireError::Schema("version"));
    }
    let seq = as_u32(req(p, "seq")?, "seq")?;
    let message = message_from(as_str(req(p, "kind")?, "kind")?, body?)?;
    let (key, other) = match id_key(&message) {
        "worker_id" => ("worker_id", "run_id"),
        _ => ("run_id", "worker_id"),
    };
    if field(p, other).is_some() {
        return Err(WireError::Schema("envelope"));
    }
    let run_id = RunId::parse(as_str(req(p, key)?, key)?)?;
    match &message {
        m if m.sender().is_some_and(|side| side != from) => Err(WireError::Order("direction")),
        Message::Error(body) if from == Side::Worker && !body.code.worker_may_send() => {
            Err(WireError::Schema("worker error code"))
        }
        Message::Error(body) if body.code.call_only() => Err(WireError::Schema("error.code")),
        _ => Ok(Envelope {
            run_id,
            seq,
            message,
        }),
    }
}

/// 보내는 프레임도 받는 쪽과 같은 검증(크기·깊이·schema·방향)을 통과해야 한다.
pub fn encode(envelope: &Envelope, from: Side) -> Result<Vec<u8>, WireError> {
    let bytes = serialize(envelope)?;
    if bytes.len() > limits::MAX_FRAME as usize {
        return Err(WireError::FrameTooLarge);
    }
    decode(&bytes, from)?;
    Ok(bytes)
}

/// The byte length `encode` would produce, before its frame size check: the observed size in the limit detail of a
/// frame refused for its size (m2-run-code spec R4).
pub fn encoded_len(envelope: &Envelope) -> Result<usize, WireError> {
    serialize(envelope).map(|bytes| bytes.len())
}

fn serialize(envelope: &Envelope) -> Result<Vec<u8>, WireError> {
    if !values_within_depth(&envelope.message) {
        return Err(WireError::DepthExceeded);
    }
    obj(vec![
        ("version", num(PROTOCOL_VERSION)),
        (id_key(&envelope.message), text(envelope.run_id.as_str())),
        ("seq", num(envelope.seq)),
        ("kind", text(envelope.message.kind())),
        ("body", message_json(&envelope.message)),
    ])
    .to_bytes()
}

fn id_key(message: &Message) -> &'static str {
    match message {
        Message::Hello { .. } => "worker_id",
        _ => "run_id",
    }
}

pub(crate) type Pairs = [(String, Json)];

pub(crate) fn fields<'a>(
    value: &'a Json,
    what: &'static str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Pairs, WireError> {
    let Json::Object(pairs) = value else {
        return Err(WireError::Schema(what));
    };
    let known = |key: &str| required.contains(&key) || optional.contains(&key);
    if pairs.iter().any(|(key, _)| !known(key))
        || required.iter().any(|key| field(pairs, key).is_none())
    {
        return Err(WireError::Schema(what));
    }
    Ok(pairs)
}

pub(crate) fn field<'a>(pairs: &'a Pairs, key: &str) -> Option<&'a Json> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub(crate) fn req<'a>(pairs: &'a Pairs, key: &'static str) -> Result<&'a Json, WireError> {
    field(pairs, key).ok_or(WireError::Schema(key))
}

/// Moves a field's value out of an object and leaves `null` in its place; an error when there is no such field.
fn take(object: &mut Json, key: &'static str) -> Result<Json, WireError> {
    let Json::Object(pairs) = object else {
        return Err(WireError::Schema(key));
    };
    pairs
        .iter_mut()
        .find(|(k, _)| k == key)
        .map(|(_, value)| std::mem::replace(value, Json::Null))
        .ok_or(WireError::Schema(key))
}

pub(crate) fn as_str<'a>(value: &'a Json, what: &'static str) -> Result<&'a str, WireError> {
    match value {
        Json::String(text) => Ok(text),
        _ => Err(WireError::Schema(what)),
    }
}

/// JSON 정수 0..2^32-1만 받는다(부호·소수점·지수 거부).
pub(crate) fn as_u32(value: &Json, what: &'static str) -> Result<u32, WireError> {
    match value {
        Json::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
            n.parse().map_err(|_| WireError::Schema(what))
        }
        _ => Err(WireError::Schema(what)),
    }
}

fn as_u53(value: &Json, what: &'static str) -> Result<u64, WireError> {
    match value {
        Json::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => n
            .parse()
            .ok()
            .filter(|n| *n <= Limit::MAX_OBSERVED)
            .ok_or(WireError::Schema(what)),
        _ => Err(WireError::Schema(what)),
    }
}

fn as_i64(value: &Json, what: &'static str) -> Result<i64, WireError> {
    match value {
        Json::Number(n)
            if n.trim_start_matches('-')
                .bytes()
                .all(|b| b.is_ascii_digit()) =>
        {
            n.parse().map_err(|_| WireError::Schema(what))
        }
        _ => Err(WireError::Schema(what)),
    }
}

pub(crate) fn ascii_id(value: &Json, what: &'static str) -> Result<String, WireError> {
    let id = as_str(value, what)?;
    if (1..=limits::MAX_ASCII_ID).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(id.to_owned())
    } else {
        Err(WireError::Schema(what))
    }
}

pub(crate) fn mcp_id(value: &Json, what: &'static str) -> Result<String, WireError> {
    let id = as_str(value, what)?;
    if (1..=limits::MAX_MCP_ID).contains(&id.len()) && !id.chars().any(char::is_control) {
        Ok(id.to_owned())
    } else {
        Err(WireError::Schema(what))
    }
}

fn message_from(kind: &str, mut body: Json) -> Result<Message, WireError> {
    Ok(match kind {
        "Hello" => {
            let p = fields(
                &body,
                "Hello",
                &["protocol_version", "worker_build_id"],
                &[],
            )?;
            if as_u32(req(p, "protocol_version")?, "protocol_version")? != PROTOCOL_VERSION {
                return Err(WireError::Schema("protocol_version"));
            }
            Message::Hello {
                worker_build_id: ascii_id(req(p, "worker_build_id")?, "worker_build_id")?,
            }
        }
        "Start" => {
            let p = fields(&body, "Start", &["profile_id", "payload"], &[])?;
            let profile = match as_str(req(p, "profile_id")?, "profile_id")? {
                "P0" => ProfileId::P0,
                "conformance" => ProfileId::Conformance,
                _ => return Err(WireError::Schema("profile_id")),
            };
            let payload = payload_from(take(&mut body, "payload")?)?;
            // 시험 정책은 컴파일된 fixture만 실행한다. JavaScript를 실을 수 없다.
            if profile == ProfileId::Conformance
                && !matches!(payload, Payload::NativeFixture { .. })
            {
                return Err(WireError::Schema("conformance payload"));
            }
            Message::Start { profile, payload }
        }
        "ToolCall" => {
            let p = fields(
                &body,
                "ToolCall",
                &["call_id", "server_id", "tool_id", "arguments"],
                &[],
            )?;
            if !matches!(req(p, "arguments")?, Json::Object(_)) {
                return Err(WireError::Schema("arguments"));
            }
            Message::ToolCall {
                call_id: as_u32(req(p, "call_id")?, "call_id")?,
                server_id: mcp_id(req(p, "server_id")?, "server_id")?,
                tool_id: mcp_id(req(p, "tool_id")?, "tool_id")?,
                arguments: take(&mut body, "arguments")?,
            }
        }
        "ToolResult" => {
            let p = fields(&body, "ToolResult", &["call_id", "outcome"], &[])?;
            Message::ToolResult {
                call_id: as_u32(req(p, "call_id")?, "call_id")?,
                outcome: outcome_of(take(&mut body, "outcome")?)?,
            }
        }
        "Result" => {
            let p = fields(&body, "Result", &["output"], &[])?;
            let o = fields(req(p, "output")?, "output", &["value", "content"], &[])?;
            check_content(req(o, "content")?)?;
            let mut output = take(&mut body, "output")?;
            let value = take(&mut output, "value")?;
            // `Json` has a `Drop` of its own, so the blocks are taken through a borrow.
            let mut content = take(&mut output, "content")?;
            let Json::Array(blocks) = &mut content else {
                return Err(WireError::Schema("content"));
            };
            Message::Result {
                output: Output {
                    value,
                    content: std::mem::take(blocks),
                },
            }
        }
        "Cancel" => {
            let p = fields(&body, "Cancel", &["reason"], &[])?;
            let reason = match as_str(req(p, "reason")?, "reason")? {
                "user" => CancelReason::User,
                "deadline" => CancelReason::Deadline,
                "shutdown" => CancelReason::Shutdown,
                "violation" => CancelReason::Violation,
                _ => return Err(WireError::Schema("reason")),
            };
            Message::Cancel { reason }
        }
        "Error" => Message::Error(error_body(&body)?),
        "Closed" => {
            let p = fields(&body, "Closed", &["reusable"], &[])?;
            let Json::Bool(reusable) = *req(p, "reusable")? else {
                return Err(WireError::Schema("reusable"));
            };
            Message::Closed { reusable }
        }
        _ => return Err(WireError::Schema("kind")),
    })
}

fn payload_from(mut value: Json) -> Result<Payload, WireError> {
    let Json::Object(p) = &value else {
        return Err(WireError::Schema("payload"));
    };
    let native = match as_str(req(p, "kind")?, "payload")? {
        "native_fixture" => true,
        "javascript" => false,
        _ => return Err(WireError::Schema("payload")),
    };
    if native {
        let p = fields(&value, "payload", &["kind", "fixture_id", "input"], &[])?;
        Ok(Payload::NativeFixture {
            fixture_id: ascii_id(req(p, "fixture_id")?, "fixture_id")?,
            input: take(&mut value, "input")?,
        })
    } else {
        let p = fields(&value, "payload", &["kind", "code", "input"], &[])?;
        Ok(Payload::Javascript {
            code: as_str(req(p, "code")?, "code")?.to_owned(),
            input: take(&mut value, "input")?,
        })
    }
}

/// A CallOutcome as IPC carries it; the relay core reads the Gateway's `tool_result` outcome with it (m2-run-code R3).
pub fn outcome_from(value: &Json) -> Result<CallOutcome, WireError> {
    outcome_of(value.clone())
}

fn outcome_of(mut value: Json) -> Result<CallOutcome, WireError> {
    let Json::Object(p) = &value else {
        return Err(WireError::Schema("outcome"));
    };
    let status = as_str(req(p, "status")?, "status")?;
    match status {
        "response_received" if field(p, "result").is_some() => {
            fields(&value, "outcome", &["status", "result"], &[])?;
            let result = take(&mut value, "result")?;
            Ok(CallOutcome::Response(tool_result(result)?))
        }
        "response_received" if field(p, "error").is_some() => {
            let p = fields(&value, "outcome", &["status", "error"], &[])?;
            Ok(CallOutcome::ResponseError(error_body(req(p, "error")?)?))
        }
        "response_received" => {
            fields(&value, "outcome", &["status", "rpc_error"], &[])?;
            let mut rpc = take(&mut value, "rpc_error")?;
            let e = fields(&rpc, "rpc_error", &["code", "message"], &["data"])?;
            let code = as_i64(req(e, "code")?, "rpc_error.code")?;
            let message = as_str(req(e, "message")?, "rpc_error.message")?.to_owned();
            // An absent `data` and a `null` one stay apart.
            let data = take(&mut rpc, "data").ok();
            Ok(CallOutcome::RpcError {
                code,
                message,
                data,
            })
        }
        "not_dispatched" | "outcome_unknown" => {
            let p = fields(&value, "outcome", &["status", "error"], &[])?;
            let body = error_body(req(p, "error")?)?;
            Ok(if status == "not_dispatched" {
                CallOutcome::NotDispatched(body)
            } else {
                CallOutcome::OutcomeUnknown(body)
            })
        }
        _ => Err(WireError::Schema("status")),
    }
}

fn tool_result(value: Json) -> Result<Json, WireError> {
    let p = fields(
        &value,
        "result",
        &["content"],
        &["structuredContent", "isError", "_meta"],
    )?;
    check_content(req(p, "content")?)?;
    // structuredContent is any JSON value, null included.
    let typed = |key, ok: fn(&Json) -> bool| field(p, key).is_none_or(ok);
    if !typed("isError", |v| matches!(v, Json::Bool(_)))
        || !typed("_meta", |v| matches!(v, Json::Object(_)))
    {
        return Err(WireError::Schema("result"));
    }
    Ok(value)
}

/// MCP ContentBlock 닫힌 union: type과 그 종류의 필수 필드·타입을 확인하고, 선택 필드(annotations·_meta 등)는
/// 손실 없이 보존한다.
pub fn content_blocks(value: &Json) -> Result<Vec<Json>, WireError> {
    check_content(value).map(<[Json]>::to_vec)
}

/// The blocks of a valid `content` array, borrowed.
fn check_content(value: &Json) -> Result<&[Json], WireError> {
    let Json::Array(blocks) = value else {
        return Err(WireError::Schema("content"));
    };
    for block in blocks {
        let Json::Object(p) = block else {
            return Err(WireError::Schema("content block"));
        };
        let strings: &[&str] = match as_str(req(p, "type")?, "content type")? {
            "text" => &["text"],
            "image" | "audio" => &["data", "mimeType"],
            "resource_link" => &["uri", "name"],
            "resource" => {
                let resource = req(p, "resource")?;
                let Json::Object(r) = resource else {
                    return Err(WireError::Schema("content block"));
                };
                as_str(req(r, "uri")?, "content block")?;
                // embedded resource는 text 또는 blob 문자열 중 정확히 하나를 가진다.
                let body: Vec<_> = ["text", "blob"]
                    .iter()
                    .filter_map(|k| field(r, k))
                    .collect();
                if body.len() != 1 || !matches!(body[0], Json::String(_)) {
                    return Err(WireError::Schema("content block"));
                }
                &[]
            }
            _ => return Err(WireError::Schema("content type")),
        };
        for key in strings {
            as_str(req(p, key)?, "content block")?;
        }
        if strings.contains(&"data") && !is_base64(as_str(req(p, "data")?, "content block")?) {
            return Err(WireError::Schema("content block"));
        }
    }
    Ok(blocks)
}

/// Standard base64 alphabet with padding.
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

pub(crate) fn error_body(value: &Json) -> Result<ErrorBody, WireError> {
    let p = fields(value, "error", &["code", "stage", "message"], &["limit"])?;
    let code = ErrorCode::from_name(as_str(req(p, "code")?, "error.code")?)
        .ok_or(WireError::Schema("error.code"))?;
    let stage = Stage::from_name(as_str(req(p, "stage")?, "error.stage")?)
        .ok_or(WireError::Schema("error.stage"))?;
    let message = as_str(req(p, "message")?, "error.message")?;
    if message.len() > limits::MAX_ERROR_MESSAGE {
        return Err(WireError::Schema("error.message"));
    }
    let limit = field(p, "limit").map(limit_from).transpose()?;
    let allowed = |limit: Limit| match code {
        ErrorCode::ResourceLimitExceeded => !limit.kind.request(),
        ErrorCode::InvalidRequest => limit.kind.request(),
        _ => false,
    };
    if limit.is_some_and(|limit| !allowed(limit)) {
        return Err(WireError::Schema("error.limit"));
    }
    Ok(ErrorBody {
        code,
        stage,
        message: message.to_owned(),
        limit,
    })
}

fn limit_from(value: &Json) -> Result<Limit, WireError> {
    let p = fields(value, "limit", &["kind", "observed"], &[])?;
    Ok(Limit {
        kind: LimitKind::from_name(as_str(req(p, "kind")?, "limit.kind")?)
            .ok_or(WireError::Schema("limit.kind"))?,
        observed: as_u53(req(p, "observed")?, "limit.observed")?,
    })
}

pub(crate) fn obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub(crate) fn num(n: impl ToString) -> Json {
    Json::Number(n.to_string())
}

pub(crate) fn text(s: &str) -> Json {
    Json::String(s.to_owned())
}

pub(crate) fn error_json(body: &ErrorBody) -> Json {
    let mut pairs = vec![
        ("code", text(body.code.as_str())),
        ("stage", text(body.stage.as_str())),
        ("message", text(&body.message)),
    ];
    if let Some(limit) = body.limit {
        pairs.push((
            "limit",
            obj(vec![
                ("kind", text(limit.kind.as_str())),
                ("observed", num(limit.observed)),
            ]),
        ));
    }
    obj(pairs)
}

/// 직렬화는 clone과 재귀를 쓰므로, 파서를 거치지 않은 Host 값은 그 전에 반복문으로 깊이를 확인한다.
fn values_within_depth(message: &Message) -> bool {
    let values: Vec<&Json> = match message {
        Message::Start { payload, .. } => match payload {
            Payload::NativeFixture { input, .. } | Payload::Javascript { input, .. } => vec![input],
        },
        Message::ToolCall { arguments, .. } => vec![arguments],
        Message::ToolResult { outcome, .. } => match outcome {
            CallOutcome::Response(result) => vec![result],
            CallOutcome::RpcError {
                data: Some(data), ..
            } => vec![data],
            _ => vec![],
        },
        Message::Result { output } => std::iter::once(&output.value)
            .chain(output.content.iter())
            .collect(),
        _ => vec![],
    };
    values
        .into_iter()
        .all(|v| v.depth_within(limits::MAX_DEPTH))
}

fn message_json(message: &Message) -> Json {
    match message {
        Message::Hello { worker_build_id } => obj(vec![
            ("protocol_version", num(PROTOCOL_VERSION)),
            ("worker_build_id", text(worker_build_id)),
        ]),
        Message::Start { profile, payload } => {
            let payload = match payload {
                Payload::NativeFixture { fixture_id, input } => obj(vec![
                    ("kind", text("native_fixture")),
                    ("fixture_id", text(fixture_id)),
                    ("input", input.clone()),
                ]),
                Payload::Javascript { code, input } => obj(vec![
                    ("kind", text("javascript")),
                    ("code", text(code)),
                    ("input", input.clone()),
                ]),
            };
            obj(vec![
                ("profile_id", text(profile.as_str())),
                ("payload", payload),
            ])
        }
        Message::ToolCall {
            call_id,
            server_id,
            tool_id,
            arguments,
        } => obj(vec![
            ("call_id", num(call_id)),
            ("server_id", text(server_id)),
            ("tool_id", text(tool_id)),
            ("arguments", arguments.clone()),
        ]),
        Message::ToolResult { call_id, outcome } => {
            let outcome = match outcome {
                CallOutcome::Response(result) => obj(vec![
                    ("status", text("response_received")),
                    ("result", result.clone()),
                ]),
                CallOutcome::RpcError {
                    code,
                    message,
                    data,
                } => {
                    let mut e = vec![("code", num(code)), ("message", text(message))];
                    if let Some(data) = data {
                        e.push(("data", data.clone()));
                    }
                    obj(vec![
                        ("status", text("response_received")),
                        ("rpc_error", obj(e)),
                    ])
                }
                CallOutcome::NotDispatched(body) => obj(vec![
                    ("status", text("not_dispatched")),
                    ("error", error_json(body)),
                ]),
                CallOutcome::OutcomeUnknown(body) => obj(vec![
                    ("status", text("outcome_unknown")),
                    ("error", error_json(body)),
                ]),
                CallOutcome::ResponseError(body) => obj(vec![
                    ("status", text("response_received")),
                    ("error", error_json(body)),
                ]),
            };
            obj(vec![("call_id", num(call_id)), ("outcome", outcome)])
        }
        Message::Result { output } => obj(vec![(
            "output",
            obj(vec![
                ("value", output.value.clone()),
                ("content", Json::Array(output.content.clone())),
            ]),
        )]),
        Message::Cancel { reason } => obj(vec![("reason", text(reason.as_str()))]),
        Message::Error(body) => error_json(body),
        Message::Closed { reusable } => obj(vec![("reusable", Json::Bool(*reusable))]),
    }
}

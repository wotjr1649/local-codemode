//! R8: how downstream replies reach the Host, the Gateway's own errors and the cause-to-state table.

use rmcp::model::{
    CallToolResponse, CallToolResult, ContentBlock, ErrorCode, ErrorData, MetaObject, ResultType,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::downstream::{RequestScope, SendError};
use crate::guard::{RESPONSE_CAP, RequestBudget, Trip};
use crate::record::Code;

/// The `_meta` key that marks a Gateway-originated result.
pub const ORIGIN_KEY: &str = "io.github.wotjr1649.local-codemode/origin";
/// short-tool-text S3: where the ledger of a run goes whose result does not show it.
pub const RUN_KEY: &str = "io.github.wotjr1649.local-codemode/run";
/// server-scale S4: set on the first tools/call result after a link's child or HTTP binding was replaced.
pub const RESTARTED_KEY: &str = "io.github.wotjr1649.local-codemode/restarted";
/// JSON-RPC code of the Gateway's own errors that have no tool-result form (Busy and failures of an H tools/list).
pub const GATEWAY_RPC_CODE: ErrorCode = ErrorCode(-32000);
pub const UNKNOWN_TOOL: &str = "unknown tool";
pub const DOWNSTREAM_ERROR: &str = "downstream error";

pub const NOT_DISPATCHED: &str = "not_dispatched";
/// m2-run-code R4, R9: the Gateway-owned limit kinds of `codemode.limit` and Gateway ErrorBodies.
pub const HOST_RESPONSE_BYTES: &str = "host_response_bytes";
pub const DOWNSTREAM_SENDS: &str = "downstream_sends";
pub const DOWNSTREAM_RECEIVE_BYTES: &str = "downstream_receive_bytes";
/// The send that was refused: one past the request's own cap.
fn sends_observed(owner: &RequestBudget) -> u64 {
    u64::from(owner.sends_cap()) + 1
}
pub const RESPONSE_RECEIVED: &str = "response_received";
pub const OUTCOME_UNKNOWN: &str = "outcome_unknown";

pub const fn name(code: Code) -> &'static str {
    match code {
        Code::InvalidRequest => "InvalidRequest",
        Code::AuthorizationDenied => "AuthorizationDenied",
        Code::Busy => "Busy",
        Code::Timeout => "Timeout",
        Code::ResourceLimitExceeded => "ResourceLimitExceeded",
        Code::MetadataChanged => "MetadataChanged",
        Code::ServerUnavailable => "ServerUnavailable",
        Code::ProtocolError => "ProtocolError",
        Code::DownstreamError => "DownstreamError",
        Code::UnsupportedFeature => "UnsupportedFeature",
        Code::UnsupportedHost => "UnsupportedHost",
        Code::MissingCapability => "MissingCapability",
        Code::PolicyNotEnforceable => "PolicyNotEnforceable",
        Code::IsolationSetupFailed => "IsolationSetupFailed",
        Code::VerificationFailed => "VerificationFailed",
        Code::WorkerTerminated => "WorkerTerminated",
        Code::CleanupFailed => "CleanupFailed",
        Code::RuntimeError => "RuntimeError",
        Code::Cancelled => "Cancelled",
    }
}

/// The fixed message of each code; it never carries input, paths or peer text.
pub const fn message(code: Code) -> &'static str {
    match code {
        Code::InvalidRequest => "The arguments do not match the tool's input rules.",
        Code::AuthorizationDenied => "The tool is not available.",
        Code::Busy => "The Gateway is busy; try again later.",
        Code::Timeout => "The request did not finish within its deadline.",
        Code::ResourceLimitExceeded => "The request exceeded a Gateway resource limit.",
        Code::MetadataChanged => "The tool list changed during the request; list the tools again.",
        Code::ServerUnavailable => "The tool server is unavailable.",
        Code::ProtocolError => "The tool server broke the protocol.",
        Code::DownstreamError => "The tool server returned an error.",
        Code::UnsupportedFeature => "The Gateway does not support this feature.",
        Code::UnsupportedHost => "This system is not supported for isolated runs.",
        Code::MissingCapability => "A required isolation capability is missing on this system.",
        Code::PolicyNotEnforceable => "The isolation policy cannot be enforced here.",
        Code::IsolationSetupFailed => "The isolated Worker could not be set up.",
        Code::VerificationFailed => "The run could not be verified.",
        Code::WorkerTerminated => "The Worker ended before the run finished.",
        Code::CleanupFailed => {
            "Cleanup after the run could not be verified; later runs are refused until the owner recovers."
        }
        Code::RuntimeError => "The script failed with a runtime error.",
        Code::Cancelled => "The run was cancelled.",
    }
}

fn codemode(code: Code, call_state: Option<&str>) -> Value {
    let mut inner = json!({"error": name(code)});
    if let Some(state) = call_state {
        inner["call_state"] = json!(state);
    }
    json!({"codemode": inner})
}

/// long-parallel-runs S3: the message of a tools/call whose reply was refused for its size.
pub const REPLY_TOO_LARGE: &str = "The tool server sent more than this call may receive and it was discarded. The \
                                   call may have run. Ask for less: filter, page or limit the result.";

/// A Gateway-originated tool result; `call_state` is given for H tools/call only.
pub fn gateway_result(code: Code, call_state: Option<&str>) -> CallToolResult {
    let mut result = CallToolResult::error(vec![ContentBlock::text(message(code))]);
    result.structured_content = Some(codemode(code, call_state));
    let mut meta = MetaObject::new();
    meta.insert(ORIGIN_KEY.into(), json!("gateway"));
    result.meta = Some(meta);
    result
}

/// A Gateway-originated JSON-RPC error.
pub fn gateway_rpc_error(code: Code, call_state: Option<&str>) -> ErrorData {
    ErrorData::new(
        GATEWAY_RPC_CODE,
        message(code),
        Some(codemode(code, call_state)),
    )
}

/// R4: unknown, denied and unregistered tools get the same error.
pub fn unknown_tool() -> ErrorData {
    ErrorData::invalid_params(UNKNOWN_TOOL, None)
}

/// A downstream JSON-RPC error in H: its code (with the 2026-07-28 mapping of -32002 to -32602, which rmcp does
/// not apply to a tools/call handler error), a fixed message and Gateway data; the downstream message and data go.
pub fn downstream_rpc_error(error: &ErrorData, modern_host: bool, call: bool) -> ErrorData {
    let code = if modern_host && error.code == ErrorCode::RESOURCE_NOT_FOUND {
        ErrorCode::INVALID_PARAMS
    } else {
        error.code
    };
    let state = call.then_some(RESPONSE_RECEIVED);
    ErrorData::new(
        code,
        DOWNSTREAM_ERROR,
        Some(codemode(Code::DownstreamError, state)),
    )
}

pub fn send_code(error: &SendError) -> Code {
    Code::from_name(error.code()).unwrap_or(Code::ProtocolError)
}

/// Whether the Host response line for this result stays within the R7 output cap.
pub fn fits(id: &Value, result: &impl Serialize) -> bool {
    wire_len(id, result) <= RESPONSE_CAP
}

/// The serialized length of the Host response line for this result (`usize::MAX` when it cannot be serialized).
pub fn wire_len(id: &Value, result: &impl Serialize) -> usize {
    serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
        .map_or(usize::MAX, |line| line.len())
}

/// Adds the Gateway-owned `codemode.limit` `{kind, observed}` to a Gateway result (m2-run-code R9).
pub fn set_limit(result: &mut CallToolResult, kind: &str, observed: u64) {
    let observed = observed.min((1 << 53) - 1);
    if let Some(Value::Object(codemode)) = result
        .structured_content
        .as_mut()
        .and_then(|s| s.get_mut("codemode"))
    {
        codemode.insert("limit".into(), json!({"kind": kind, "observed": observed}));
    }
}

/// The limit detail of a downstream limit refusal: sends exhausted, or the receive cap with the bytes read.
pub fn send_limit(error: &SendError, scope: &RequestScope<'_>) -> Option<(&'static str, u64)> {
    match error {
        SendError::ResourceLimit { dispatched, .. } if *dispatched && scope.over_receive_cap() => {
            Some((DOWNSTREAM_RECEIVE_BYTES, scope.received()))
        }
        SendError::ResourceLimit { .. } => Some((DOWNSTREAM_SENDS, sends_observed(scope.owner()))),
        SendError::ReplyTooLarge { bytes } => Some((DOWNSTREAM_RECEIVE_BYTES, *bytes)),
        _ => None,
    }
}

/// Gives a result the envelope of the Host revision, as rmcp would, so its size is measured as sent.
pub fn shape(result: &mut CallToolResult, modern_host: bool) {
    result.result_type = modern_host.then_some(ResultType::COMPLETE);
}

/// R8 presentation of one H tools/call reply.
pub fn present_call(
    reply: Result<CallToolResponse, SendError>,
    modern_host: bool,
    id: &Value,
) -> Result<CallToolResult, ErrorData> {
    let received = Some(RESPONSE_RECEIVED);
    let mut result = match reply {
        Ok(CallToolResponse::Complete(result)) => result,
        // Additional-input and task replies: no follow-up, no polling.
        Ok(_) => return Ok(gateway_result(Code::UnsupportedFeature, received)),
        Err(SendError::Rpc(error)) => return Err(downstream_rpc_error(&error, modern_host, true)),
        Err(SendError::Denied) => return Err(unknown_tool()),
        Err(error) => {
            let mut result = gateway_result(send_code(&error), Some(error.call_state()));
            if matches!(error, SendError::ReplyTooLarge { .. }) {
                result.content = vec![ContentBlock::text(REPLY_TOO_LARGE)];
            }
            return Ok(result);
        }
    };
    if result
        .meta
        .as_ref()
        .is_some_and(|m| m.contains_key(ORIGIN_KEY))
    {
        return Ok(gateway_result(Code::ProtocolError, received));
    }
    // rmcp would move a non-object structuredContent into a text block for a 2025-11-25 Host.
    if !modern_host
        && result
            .structured_content
            .as_ref()
            .is_some_and(|v| !v.is_object())
    {
        return Ok(gateway_result(Code::UnsupportedFeature, received));
    }
    shape(&mut result, modern_host);
    if !fits(id, &result) {
        return Ok(gateway_result(Code::ResourceLimitExceeded, received));
    }
    Ok(result)
}

/// A failed downstream step of G search or definition lookup: a result with no call_state, and with
/// `codemode.limit` for a limit (m2-run-code R9).
pub fn discovery_error(error: &SendError, scope: &RequestScope<'_>) -> CallToolResult {
    let mut result = gateway_result(send_code(error), None);
    if let Some((kind, observed)) = send_limit(error, scope) {
        set_limit(&mut result, kind, observed);
    }
    result
}

fn trip_code(trip: Trip) -> Code {
    match trip {
        Trip::MetadataChanged => Code::MetadataChanged,
        Trip::Limit => Code::ResourceLimitExceeded,
        Trip::Unavailable => Code::ServerUnavailable,
    }
}

/// The Host line (no delimiter) that goes instead of a prepared tools/call success a tools change or a cap trip beat
/// to its first byte: the classified result (with the received call's own state for an H call, and the limit detail
/// of a limit).
pub(crate) fn result_trip_line(
    id: &Value,
    modern_host: bool,
    trip: Trip,
    owner: &RequestBudget,
    call_state: Option<&str>,
) -> Vec<u8> {
    let mut result = gateway_result(trip_code(trip), call_state);
    // The limit detail belongs to G only; an H tools/call (it carries a call state) never has it.
    if trip == Trip::Limit && call_state.is_none() {
        let (kind, observed) = if owner.over_cap() {
            (
                DOWNSTREAM_RECEIVE_BYTES,
                owner.bytes.load(std::sync::atomic::Ordering::Relaxed),
            )
        } else {
            (DOWNSTREAM_SENDS, sends_observed(owner))
        };
        set_limit(&mut result, kind, observed);
    }
    shape(&mut result, modern_host);
    serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "result": result})).unwrap_or_default()
}

/// As [`result_trip_line`] for an H tools/list: the Gateway JSON-RPC error.
pub(crate) fn list_trip_line(id: &Value, trip: Trip) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"jsonrpc": "2.0", "id": id, "error": gateway_rpc_error(trip_code(trip), None)}),
    )
    .unwrap_or_default()
}

/// A failed downstream tools/list behind an H tools/list.
pub fn list_error(error: &SendError, modern_host: bool) -> ErrorData {
    match error {
        SendError::Rpc(e) => downstream_rpc_error(e, modern_host, false),
        e => gateway_rpc_error(send_code(e), None),
    }
}

fn code_in(data: Option<&Value>) -> Option<Code> {
    Code::from_name(data?.pointer("/codemode/error")?.as_str()?)
}

/// The R8 code of a Gateway-originated result; None for a downstream result.
pub fn result_code(result: &CallToolResult) -> Option<Code> {
    let gateway = result.meta.as_ref()?.get(ORIGIN_KEY)? == "gateway";
    gateway
        .then(|| code_in(result.structured_content.as_ref()))
        .flatten()
}

/// The R8 `call_state` an H tools/call ended in: a Gateway result or error carries it, a downstream result is
/// `response_received`, and a refusal without one (identity, unknown tool, malformed input) was never dispatched.
pub fn call_state(out: &Result<CallToolResult, ErrorData>) -> &'static str {
    let data = match out {
        Ok(r) if result_code(r).is_none() => return RESPONSE_RECEIVED,
        Ok(r) => r.structured_content.as_ref(),
        Err(e) => e.data.as_ref(),
    };
    match data
        .and_then(|d| d.pointer("/codemode/call_state"))
        .and_then(Value::as_str)
    {
        Some(RESPONSE_RECEIVED) => RESPONSE_RECEIVED,
        Some(OUTCOME_UNKNOWN) => OUTCOME_UNKNOWN,
        _ => NOT_DISPATCHED,
    }
}

/// The R8 code of a Gateway or downstream JSON-RPC error; None for SDK or routing errors.
pub fn error_code(error: &ErrorData) -> Option<Code> {
    code_in(error.data.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B3B-F6. A late limit replacement keeps the H/G distinction: no `codemode.limit` in H, the detail in G, in
    /// both Host envelopes.
    #[test]
    fn a_late_limit_replacement_has_no_limit_detail_in_h_and_keeps_it_in_g() {
        let owner = crate::guard::SynthState::new()
            .begin_request(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
        owner.bytes.store(
            crate::guard::REQUEST_RECEIVE_CAP + 1,
            std::sync::atomic::Ordering::SeqCst,
        );
        for modern in [false, true] {
            let h: Value = serde_json::from_slice(&result_trip_line(
                &json!(1),
                modern,
                Trip::Limit,
                &owner,
                Some(RESPONSE_RECEIVED),
            ))
            .unwrap();
            let codemode = &h["result"]["structuredContent"]["codemode"];
            assert_eq!(
                codemode["error"],
                json!("ResourceLimitExceeded"),
                "{modern}"
            );
            assert_eq!(
                codemode["call_state"],
                json!("response_received"),
                "{modern}"
            );
            assert!(codemode.get("limit").is_none(), "{modern}");
            assert_eq!(h["result"].get("resultType").is_some(), modern, "{modern}");
            let g: Value = serde_json::from_slice(&result_trip_line(
                &json!(1),
                modern,
                Trip::Limit,
                &owner,
                None,
            ))
            .unwrap();
            let codemode = &g["result"]["structuredContent"]["codemode"];
            assert_eq!(
                codemode["limit"]["kind"],
                json!(DOWNSTREAM_RECEIVE_BYTES),
                "{modern}"
            );
            assert!(codemode.get("call_state").is_none(), "{modern}");
        }
    }

    #[test]
    fn a_list_trip_line_is_the_classified_rpc_error_for_its_own_id() {
        for (trip, code) in [
            (Trip::MetadataChanged, Code::MetadataChanged),
            (Trip::Limit, Code::ResourceLimitExceeded),
        ] {
            let line: Value = serde_json::from_slice(&list_trip_line(&json!("a"), trip)).unwrap();
            assert_eq!(line["id"], json!("a"));
            assert_eq!(line.get("result"), None);
            assert_eq!(
                line["error"]["data"]["codemode"]["error"],
                json!(name(code))
            );
        }
    }

    #[test]
    fn gateway_result_shape() {
        let r = serde_json::to_value(gateway_result(Code::Timeout, Some(OUTCOME_UNKNOWN))).unwrap();
        assert_eq!(
            r,
            json!({
                "resultType": "complete",
                "content": [{"type": "text", "text": message(Code::Timeout)}],
                "isError": true,
                "structuredContent": {"codemode": {"error": "Timeout", "call_state": "outcome_unknown"}},
                "_meta": {ORIGIN_KEY: "gateway"},
            })
        );
        let r = serde_json::to_value(gateway_result(Code::InvalidRequest, None)).unwrap();
        assert_eq!(
            r["structuredContent"],
            json!({"codemode": {"error": "InvalidRequest"}})
        );
    }

    #[test]
    fn every_code_round_trips_and_send_errors_map() {
        for code in [
            Code::InvalidRequest,
            Code::AuthorizationDenied,
            Code::Busy,
            Code::Timeout,
            Code::ResourceLimitExceeded,
            Code::MetadataChanged,
            Code::ServerUnavailable,
            Code::ProtocolError,
            Code::DownstreamError,
            Code::UnsupportedFeature,
        ] {
            assert_eq!(Code::from_name(name(code)), Some(code));
            assert_eq!(result_code(&gateway_result(code, None)), Some(code));
            assert_eq!(error_code(&gateway_rpc_error(code, None)), Some(code));
        }
        let rows = [
            (SendError::Denied, Code::AuthorizationDenied, NOT_DISPATCHED),
            (
                SendError::Unavailable,
                Code::ServerUnavailable,
                NOT_DISPATCHED,
            ),
            (SendError::Protocol, Code::ProtocolError, NOT_DISPATCHED),
            (
                SendError::Timeout { dispatched: false },
                Code::Timeout,
                NOT_DISPATCHED,
            ),
            (
                SendError::Timeout { dispatched: true },
                Code::Timeout,
                OUTCOME_UNKNOWN,
            ),
            (
                SendError::ResourceLimit {
                    dispatched: true,
                    received: false,
                },
                Code::ResourceLimitExceeded,
                OUTCOME_UNKNOWN,
            ),
            (
                SendError::ResourceLimit {
                    dispatched: false,
                    received: false,
                },
                Code::ResourceLimitExceeded,
                NOT_DISPATCHED,
            ),
            (
                SendError::ResourceLimit {
                    dispatched: true,
                    received: true,
                },
                Code::ResourceLimitExceeded,
                RESPONSE_RECEIVED,
            ),
            (
                SendError::MetadataChanged {
                    dispatched: true,
                    received: false,
                },
                Code::MetadataChanged,
                OUTCOME_UNKNOWN,
            ),
            (
                SendError::MetadataChanged {
                    dispatched: false,
                    received: false,
                },
                Code::MetadataChanged,
                NOT_DISPATCHED,
            ),
            (
                SendError::MetadataChanged {
                    dispatched: true,
                    received: true,
                },
                Code::MetadataChanged,
                RESPONSE_RECEIVED,
            ),
            (SendError::Closed, Code::ServerUnavailable, OUTCOME_UNKNOWN),
            (
                SendError::Unsupported,
                Code::UnsupportedFeature,
                RESPONSE_RECEIVED,
            ),
            (SendError::Busy, Code::Busy, NOT_DISPATCHED),
        ];
        for (e, code, state) in rows {
            assert_eq!((send_code(&e), e.call_state()), (code, state), "{e:?}");
        }
    }

    #[test]
    fn downstream_errors_keep_code_and_drop_text() {
        let e = ErrorData::new(
            ErrorCode(-32002),
            "SYNTH-CANARY-RPC",
            Some(json!("SYNTH-CANARY-DATA")),
        );
        let modern = downstream_rpc_error(&e, true, true);
        let legacy = downstream_rpc_error(&e, false, true);
        assert_eq!(
            (modern.code, legacy.code),
            (ErrorCode(-32602), ErrorCode(-32002))
        );
        let other =
            downstream_rpc_error(&ErrorData::new(ErrorCode(-32000), "x", None), true, false);
        assert_eq!(other.code, ErrorCode(-32000));
        assert_eq!(
            other.data,
            Some(json!({"codemode": {"error": "DownstreamError"}}))
        );
        let text = serde_json::to_string(&[modern, legacy]).unwrap();
        assert!(!text.contains("CANARY"));
        assert!(text.contains(r#""call_state":"response_received""#));
    }

    #[test]
    fn output_cap_boundary() {
        let id = json!(7);
        let empty = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "result": ""}))
            .unwrap()
            .len();
        let exact = "a".repeat(RESPONSE_CAP - empty);
        assert!(fits(&id, &exact));
        assert!(!fits(&id, &format!("{exact}a")));
    }

    #[test]
    fn presentation_rows() {
        let id = json!(1);
        let complete = |v: Value| -> Result<CallToolResponse, SendError> {
            Ok(CallToolResponse::Complete(
                serde_json::from_value(v).unwrap(),
            ))
        };
        let code = |r: Result<CallToolResult, ErrorData>| r.ok().as_ref().and_then(result_code);
        let forged = json!({"content": [], "_meta": {ORIGIN_KEY: "gateway"}});
        assert_eq!(
            code(present_call(complete(forged), true, &id)),
            Some(Code::ProtocolError)
        );
        let scalar = json!({"content": [], "structuredContent": 42});
        assert_eq!(
            code(present_call(complete(scalar.clone()), false, &id)),
            Some(Code::UnsupportedFeature)
        );
        let null = json!({"content": [], "structuredContent": null});
        assert_eq!(
            code(present_call(complete(null.clone()), false, &id)),
            Some(Code::UnsupportedFeature)
        );
        let passed = present_call(complete(null), true, &id).unwrap();
        assert_eq!(
            serde_json::to_value(passed).unwrap()["structuredContent"],
            Value::Null
        );
        assert_eq!(
            present_call(complete(scalar), true, &id)
                .unwrap()
                .structured_content,
            Some(json!(42))
        );
        let legacy = present_call(
            complete(json!({"content": [], "isError": true})),
            false,
            &id,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(legacy).unwrap(),
            json!({"content": [], "isError": true})
        );
        let big = json!({"content": [{"type": "text", "text": "b".repeat(RESPONSE_CAP)}]});
        assert_eq!(
            code(present_call(complete(big), true, &id)),
            Some(Code::ResourceLimitExceeded)
        );
        assert_eq!(
            present_call(Err(SendError::Denied), true, &id).unwrap_err(),
            unknown_tool()
        );
    }
}

//! The fixed R6 catalog: tool definitions and behaviors.

use std::{
    collections::{HashMap, HashSet},
    ops::RangeInclusive,
    sync::{Arc, Mutex},
    time::Duration,
};

use rmcp::service::RequestContext;
use rmcp::{
    ErrorData as McpError, Peer, RoleServer,
    model::{
        CallToolResponse, CallToolResult, ContentBlock, CreateTaskResult, ErrorCode,
        InputRequiredResult, JsonObject, MetaObject, Task, TaskStatus, Tool, ToolAnnotations,
    },
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

/// The Gateway origin key of spec R8; `forge` puts it into a downstream result.
pub const ORIGIN_META_KEY: &str = "io.github.wotjr1649.local-codemode/origin";
/// `rpc-error` answers with this code by default, or with [`RPC_ERROR_ALT_CODE`] when asked.
pub const RPC_ERROR_CODE: i32 = -32000;
pub const RPC_ERROR_ALT_CODE: i32 = -32002;
pub const RPC_ERROR_MESSAGE: &str = "synth rpc-error SYNTH-CANARY-RPC";
pub const FAIL_TEXT: &str = "synth fail";
pub const ARGUMENT_ERROR_TEXT: &str = "arguments outside the tool's fixed schema";
pub const LEGACY_UNAVAILABLE_TEXT: &str = "not available under MCP revision 2025-11-25";
pub const SCALAR_VALUE: i64 = 42;
pub const SLOW_DELAY: Duration = Duration::from_secs(7);
/// `slow` takes `ms` up to this, its default being [`SLOW_DELAY`], and `meet` in [`MEET`].
pub const SLOW_MS_MAX: i64 = 3_600_000;
pub const MEET: RangeInclusive<i64> = 2..=64;
/// The tool error of a `slow` call that waited its whole time without enough others.
pub const MEET_TIMEOUT_TEXT: &str = "synth slow: no meeting in time";
pub const BIG_LEN: usize = 1024 * 1024 + 1;
pub const MEDIUM_LEN: usize = 200_000;
pub const NOTIFY_DURING_MAX_BYTES: i64 = 2 * 1024 * 1024;
pub const NOTIFY_AFTER_MAX: i64 = 64;
/// `dataset` serves this many pages of this many records each.
pub const DATASET_PAGES: i64 = 4;
pub const DATASET_PAGE_LEN: i64 = 50;
/// `notify-during` splits its bytes into log notifications whose data strings hold at most this many.
pub const LOG_CHUNK_BYTES: usize = 64 * 1024;
pub const INPUT_REQUIRED_STATE: &str = "synth-input-required";
pub const TASK_ID: &str = "synth-task";
const TASK_TIME: &str = "2026-01-01T00:00:00Z";
// shortcut: rmcp exposes no hook for "response written", so notify-after waits a fixed delay after
// answering; replace it if rmcp gains one.
const NOTIFY_AFTER_DELAY: Duration = Duration::from_millis(100);

const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
const WAV_BASE64: &str = "UklGRiYAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQIAAACAgA==";

/// Every tool id with its fixed description, in tools/list order.
pub const CATALOG: [(&str, &str); 16] = [
    (
        "echo",
        "Returns the arguments as JSON text and as structuredContent.",
    ),
    ("annotated", "As echo, annotated readOnlyHint."),
    (
        "blocks",
        "Returns text, image, audio, resource link and embedded resource blocks.",
    ),
    ("fail", "Returns a tool error."),
    ("rpc-error", "Answers with a JSON-RPC error."),
    ("scalar", "Returns a number as structuredContent."),
    ("slow", "Answers after 7 seconds."),
    ("big", "Returns one text block of 1 MiB + 1 byte."),
    (
        "medium",
        "Returns one text block of 200,000 ASCII characters.",
    ),
    ("notify", "Sends tools/list_changed, then answers as echo."),
    (
        "notify-during",
        "Sends log notifications totalling bytes, then answers as echo.",
    ),
    (
        "notify-after",
        "Answers as echo, then sends count log notifications.",
    ),
    (
        "forge",
        "Returns a result whose _meta carries the Gateway origin key.",
    ),
    (
        "input-required",
        "Answers with an additional-input reply (2026-07-28).",
    ),
    ("task", "Answers with a task reply (2026-07-28)."),
    (
        "dataset",
        "Returns page 1-4 (default 1) of 50 fixed records {id, category, amount}.",
    ),
];

/// The tools `--held-out` adds after [`CATALOG`] (next-measurement S2).
pub const HELD_OUT: [(&str, &str); 4] = [
    (
        "inventory",
        "Returns how many units of an item are in stock.",
    ),
    (
        "step",
        "Applies step n to this server's running code and returns the new code.",
    ),
    (
        "put",
        "Stores a value under a key once and returns a receipt.",
    ),
    ("memo", "Returns this week's planning memo as text."),
];

/// The tool errors of `put`.
pub const PUT_QUOTA_TEXT: &str = "synth put: value over quota";
pub const PUT_STORED_TEXT: &str = "synth put: key already stored";

/// The text of `memo`, one line.
const MEMO: &str = "Planning memo, week 14. The quarterly review moves from Thursday to Friday because the main room is being repainted. Coffee will be served in the small kitchen, not in the lobby. Mira asks everyone to send their slides by Wednesday noon. Facilities will lock the north door at six every evening this week. Last week we agreed that Dana would present the budget, since she prepared most of it. Dana has since been asked to join the client visit, which falls on the same Friday, so she cannot present. In that case the budget goes to whoever joined the team most recently, as the team decided in January. Of the current members, Dana joined in 2021, Mira in 2022, Tomas in 2023, Lena in February of this year and Arjun in May of this year. Lena will still chair the session. Parking passes are at the front desk. Please do not book the main room for the following Monday.";

pub fn catalog(held_out: bool) -> Vec<Tool> {
    CATALOG
        .iter()
        .chain(HELD_OUT.iter().filter(|_| held_out))
        .map(|&(id, description)| {
            let tool = Tool::new(id, description, input_schema(id));
            if id == "annotated" {
                tool.with_annotations(ToolAnnotations::new().read_only(true))
            } else {
                tool
            }
        })
        .collect()
}

fn input_schema(id: &str) -> JsonObject {
    let field = |name: &str, range: RangeInclusive<i64>| {
        json!({
            "type": "object",
            "properties": {name: {"type": "integer", "minimum": range.start(), "maximum": range.end()}},
            "required": [name],
            "additionalProperties": false,
        })
    };
    let schema = match id {
        "echo" | "annotated" | "notify" => json!({"type": "object"}),
        "rpc-error" => json!({
            "type": "object",
            "properties": {"code": {"type": "integer", "enum": [RPC_ERROR_CODE, RPC_ERROR_ALT_CODE]}},
            "additionalProperties": false,
        }),
        "notify-during" => field("bytes", 0..=NOTIFY_DURING_MAX_BYTES),
        "notify-after" => field("count", 1..=NOTIFY_AFTER_MAX),
        "dataset" => json!({
            "type": "object",
            "properties": {"page": {"type": "integer", "minimum": 1, "maximum": DATASET_PAGES}},
            "additionalProperties": false,
        }),
        "inventory" => json!({
            "type": "object",
            "properties": {"item": {"type": "string", "minLength": 1, "maxLength": 32}},
            "required": ["item"],
            "additionalProperties": false,
        }),
        "step" => field("n", 1..=9),
        "put" => json!({
            "type": "object",
            "properties": {
                "key": {"type": "string", "pattern": "^[a-z]{1,16}$"},
                "value": {"type": "integer", "minimum": 0, "maximum": 100},
            },
            "required": ["key", "value"],
            "additionalProperties": false,
        }),
        "slow" => json!({
            "type": "object",
            "properties": {
                "ms": {"type": "integer", "minimum": 1, "maximum": SLOW_MS_MAX},
                "meet": {"type": "integer", "minimum": MEET.start(), "maximum": MEET.end()},
            },
            "additionalProperties": false,
        }),
        _ => json!({"type": "object", "additionalProperties": false}),
    };
    match schema {
        Value::Object(map) => map,
        _ => unreachable!("every schema above is an object"),
    }
}

/// Checks arguments against the tool's fixed schema; returns its integer field, or 0 when it has none.
fn check_arguments(id: &str, args: &JsonObject) -> Option<i64> {
    let field = |name: &str, range: RangeInclusive<i64>| {
        (args.len() == 1)
            .then(|| args.get(name)?.as_i64())
            .flatten()
            .filter(|n| range.contains(n))
    };
    match id {
        "echo" | "annotated" | "notify" => Some(0),
        "rpc-error" if args.is_empty() => Some(RPC_ERROR_CODE.into()),
        "rpc-error" => {
            let codes = [RPC_ERROR_CODE, RPC_ERROR_ALT_CODE].map(i64::from);
            field("code", i64::MIN..=i64::MAX).filter(|code| codes.contains(code))
        }
        "notify-during" => field("bytes", 0..=NOTIFY_DURING_MAX_BYTES),
        "notify-after" => field("count", 1..=NOTIFY_AFTER_MAX),
        "dataset" if args.is_empty() => Some(1),
        "dataset" => field("page", 1..=DATASET_PAGES),
        _ => args.is_empty().then_some(0),
    }
}

/// The fixed `blocks` content, each block with `_meta`.
pub fn blocks_json() -> Value {
    json!([
        {"type": "text", "text": "synth blocks", "_meta": {"synth/block": "text"}},
        {"type": "image", "data": PNG_BASE64, "mimeType": "image/png", "_meta": {"synth/block": "image"}},
        {"type": "audio", "data": WAV_BASE64, "mimeType": "audio/wav", "_meta": {"synth/block": "audio"}},
        {"type": "resource_link", "uri": "synth://blocks/link", "name": "link", "mimeType": "text/plain",
         "_meta": {"synth/block": "resource_link"}},
        {"type": "resource",
         "resource": {"uri": "synth://blocks/embedded", "mimeType": "text/plain", "text": "embedded"},
         "_meta": {"synth/block": "resource"}},
    ])
}

/// One fixed `dataset` page; the records follow fixed formulas so every call returns the same data. `shift` moves the
/// amounts only.
pub fn dataset_page(page: i64, shift: i64) -> Value {
    let first = (page - 1) * DATASET_PAGE_LEN + 1;
    let records: Vec<Value> = (first..first + DATASET_PAGE_LEN)
        .map(|id| {
            let category = ["a", "b", "c", "d"][(id * 3 % 4) as usize];
            json!({"id": id, "category": category, "amount": (id * 37 + shift) % 97 + 1})
        })
        .collect();
    json!({"page": page, "records": records})
}

fn text_result(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn tool_error(text: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text)])
}

/// One text block holding the JSON of `value`, and `value` as structuredContent.
fn object_result(value: Value) -> CallToolResult {
    let mut result = text_result(value.to_string());
    result.structured_content = Some(value);
    result
}

fn echo(args: JsonObject) -> CallToolResult {
    object_result(Value::Object(args))
}

fn byte_sum(text: &str) -> i64 {
    text.bytes().map(i64::from).sum()
}

/// The state of the held-out tools, kept for the process: the running code of `step` and the keys `put` stored.
#[derive(Clone, Debug)]
pub struct HeldOut(Arc<Mutex<(i64, HashSet<String>)>>);

impl Default for HeldOut {
    fn default() -> Self {
        Self(Arc::new(Mutex::new((101, HashSet::new()))))
    }
}

impl HeldOut {
    /// Runs one tool of [`HELD_OUT`].
    async fn call(&self, name: &str, args: &JsonObject) -> CallToolResult {
        let refused = || tool_error(ARGUMENT_ERROR_TEXT);
        match name {
            "inventory" => {
                let item = args.get("item").and_then(Value::as_str);
                match item {
                    Some(item) if args.len() == 1 && (1..=32).contains(&item.chars().count()) => {
                        let count = (7 * byte_sum(item)) % 900 + 100;
                        object_result(json!({"item": item, "count": count}))
                    }
                    _ => refused(),
                }
            }
            "step" => {
                let n = args.get("n").and_then(Value::as_i64);
                let Some(n) = n.filter(|n| args.len() == 1 && (1..=9).contains(n)) else {
                    return refused();
                };
                // A later step waits less, so that calls made together finish in reverse order.
                tokio::time::sleep(Duration::from_millis((10 - n).unsigned_abs() * 100)).await;
                let mut state = self.0.lock().unwrap();
                state.0 = (state.0 * 31 + 17 * n) % 9973;
                object_result(json!({"n": n, "code": state.0}))
            }
            "put" => {
                let key = args.get("key").and_then(Value::as_str).filter(|key| {
                    (1..=16).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_lowercase())
                });
                let value = args.get("value").and_then(Value::as_i64);
                match (key, value.filter(|value| (0..=100).contains(value))) {
                    (Some(key), Some(value)) if args.len() == 2 => {
                        if value > 25 {
                            tool_error(PUT_QUOTA_TEXT)
                        } else if !self.0.lock().unwrap().1.insert(key.to_owned()) {
                            tool_error(PUT_STORED_TEXT)
                        } else {
                            let receipt = 1000 + (13 * byte_sum(key) + 7 * value) % 9000;
                            object_result(json!({"key": key, "receipt": receipt}))
                        }
                    }
                    _ => refused(),
                }
            }
            _ if args.is_empty() => text_result(MEMO),
            _ => refused(),
        }
    }
}

#[expect(
    deprecated,
    reason = "MCP log notifications are what notify-during and notify-after send"
)]
async fn send_log(peer: &Peer<RoleServer>, data: Value) -> Result<(), McpError> {
    use rmcp::model::{LoggingLevel, LoggingMessageNotificationParam};
    peer.notify_logging_message(LoggingMessageNotificationParam::new(
        LoggingLevel::Info,
        data,
    ))
    .await
    .map_err(|_| McpError::internal_error("notification send failed", None))
}

/// The arguments of `slow`: the wait, and the number of calls to meet.
fn slow_arguments(args: &JsonObject) -> Option<(Duration, Option<i64>)> {
    let mut wait = SLOW_DELAY;
    let mut meet = None;
    for (name, value) in args {
        let value = value.as_i64()?;
        match name.as_str() {
            "ms" if (1..=SLOW_MS_MAX).contains(&value) => {
                wait = Duration::from_millis(value.unsigned_abs());
            }
            "meet" if MEET.contains(&value) => meet = Some(value),
            _ => return None,
        }
    }
    Some((wait, meet))
}

/// The `slow` calls waiting to meet, by the number each asks for, in arrival order.
#[derive(Clone, Debug, Default)]
pub struct Meetings(Arc<Mutex<HashMap<i64, Vec<oneshot::Sender<()>>>>>);

impl Meetings {
    /// Waits until `n` calls with this `n` wait, at most `wait`. The last to arrive releases the others newest first and
    /// answers before them, which on a current-thread runtime also fixes the order of the replies. False when time ran
    /// out or `cancelled` ended first; such a call no longer counts.
    async fn meet(&self, n: i64, wait: Duration, cancelled: impl Future<Output = ()>) -> bool {
        let released = {
            let mut meetings = self.0.lock().unwrap();
            let waiting = meetings.entry(n).or_default();
            // A call that stopped waiting no longer counts.
            waiting.retain(|call| !call.is_closed());
            if i64::try_from(waiting.len()).is_ok_and(|len| len + 1 >= n) {
                for call in waiting.drain(..).rev() {
                    let _ = call.send(());
                }
                return true;
            }
            let (call, released) = oneshot::channel();
            waiting.push(call);
            released
        };
        tokio::select! {
            () = cancelled => false,
            met = tokio::time::timeout(wait, released) => matches!(met, Ok(Ok(()))),
        }
    }
}

/// Runs one catalog tool. `modern` is true when the request's revision is 2026-07-28.
pub async fn call(
    name: &str,
    arguments: Option<JsonObject>,
    modern: bool,
    context: &RequestContext<RoleServer>,
    meetings: &Meetings,
    shift: i64,
    held_out: Option<&HeldOut>,
) -> Result<CallToolResponse, McpError> {
    let peer = &context.peer;
    let held_out = held_out.filter(|_| HELD_OUT.iter().any(|&(id, _)| id == name));
    if held_out.is_none() && !CATALOG.iter().any(|&(id, _)| id == name) {
        return Err(McpError::invalid_params("unknown tool", None));
    }
    let args = arguments.unwrap_or_default();
    if let Some(held_out) = held_out {
        return Ok(held_out.call(name, &args).await.into());
    }
    // A plain wait does not watch cancellation, so it runs to the end; rmcp then drops the response of a request the
    // client cancelled, so no late reply reaches the client. A meeting call does, or it would still be counted.
    if name == "slow" {
        let Some((wait, meet)) = slow_arguments(&args) else {
            return Ok(tool_error(ARGUMENT_ERROR_TEXT).into());
        };
        let met = match meet {
            Some(n) => meetings.meet(n, wait, context.ct.cancelled()).await,
            None => {
                tokio::time::sleep(wait).await;
                true
            }
        };
        return Ok(if met {
            text_result("slow done")
        } else {
            tool_error(MEET_TIMEOUT_TEXT)
        }
        .into());
    }
    let Some(n) = check_arguments(name, &args) else {
        return Ok(tool_error(ARGUMENT_ERROR_TEXT).into());
    };
    let result = match name {
        "echo" | "annotated" => echo(args),
        "blocks" => CallToolResult::success(
            serde_json::from_value(blocks_json()).expect("the fixed blocks are valid content"),
        ),
        "fail" => tool_error(FAIL_TEXT),
        "rpc-error" => {
            let code = if n == i64::from(RPC_ERROR_ALT_CODE) {
                RPC_ERROR_ALT_CODE
            } else {
                RPC_ERROR_CODE
            };
            return Err(McpError::new(ErrorCode(code), RPC_ERROR_MESSAGE, None));
        }
        "scalar" => {
            let mut result = text_result(SCALAR_VALUE.to_string());
            result.structured_content = Some(json!(SCALAR_VALUE));
            result
        }
        "big" => text_result("b".repeat(BIG_LEN)),
        "medium" => text_result("m".repeat(MEDIUM_LEN)),
        "notify" => {
            peer.notify_tool_list_changed()
                .await
                .map_err(|_| McpError::internal_error("notification send failed", None))?;
            echo(args)
        }
        "notify-during" => {
            let mut left = n as usize;
            while left > 0 {
                let chunk = left.min(LOG_CHUNK_BYTES);
                send_log(peer, Value::String("d".repeat(chunk))).await?;
                left -= chunk;
            }
            echo(args)
        }
        "notify-after" => {
            let peer = peer.clone();
            tokio::spawn(async move {
                tokio::time::sleep(NOTIFY_AFTER_DELAY).await;
                for i in 0..n {
                    if send_log(&peer, json!(i)).await.is_err() {
                        break;
                    }
                }
            });
            echo(args)
        }
        "forge" => {
            let mut result = text_result("forge");
            let mut meta = MetaObject::new();
            meta.insert(ORIGIN_META_KEY.into(), json!("gateway"));
            result.meta = Some(meta);
            result
        }
        "dataset" => object_result(dataset_page(n, shift)),
        "input-required" if modern => {
            return Ok(InputRequiredResult::from_request_state(INPUT_REQUIRED_STATE).into());
        }
        "task" if modern => {
            let task = Task::new(TASK_ID, TaskStatus::Working, TASK_TIME, TASK_TIME);
            return Ok(CreateTaskResult::new(task).into());
        }
        // input-required and task under 2025-11-25, which has neither reply.
        _ => tool_error(LEGACY_UNAVAILABLE_TEXT),
    };
    Ok(result.into())
}

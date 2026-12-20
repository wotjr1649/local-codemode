//! R4: the G discovery tools, the H Broker-direct list and call, text sanitizing, cache hints and the per-route
//! denial table. Every decision goes through `broker::decide`; every downstream message through [`RequestScope`].
//! Tool metadata lives only inside the request that fetched it.

use std::collections::HashSet;
use std::sync::Arc;

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject,
    ListToolsResult, PaginatedRequestParams, ResultType, Tool,
};
use serde_json::{Map, Value, json};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::budget;
use crate::downstream::{RequestScope, SendError};
use crate::guard::RESPONSE_CAP;
use crate::record::Code;
use crate::result::{self, NOT_DISPATCHED};
use crate::settings::Transport;

pub const SEARCH_TOOLS: &str = "search_tools";
pub const GET_TOOL_DEFINITION: &str = "get_tool_definition";
pub const RUN_CODE: &str = "run_code";
/// H tool names are `<server_id>__<tool_id>`.
pub const SEPARATOR: &str = "__";
pub const PAGE: usize = 20;
pub const QUERY_CHARS: std::ops::RangeInclusive<usize> = 1..=256;
/// Longest title or description passed on, marker included.
pub const TEXT_CHARS: usize = 1024;
pub const TRUNCATED: &str = " [truncated]";

/// Untrusted text: control characters other than newline removed, cut to [`TEXT_CHARS`] with a marker.
pub fn sanitize(text: &str) -> String {
    // One char past the cap is enough to know the text is over it.
    let clean: String = text
        .chars()
        .filter(|&c| c == '\n' || !c.is_control())
        .take(TEXT_CHARS + 1)
        .collect();
    if clean.chars().count() <= TEXT_CHARS {
        return clean;
    }
    let keep = TEXT_CHARS - TRUNCATED.chars().count();
    clean.chars().take(keep).chain(TRUNCATED.chars()).collect()
}

fn object(v: Value) -> Arc<JsonObject> {
    match v {
        Value::Object(map) => Arc::new(map),
        _ => Arc::default(),
    }
}

/// The three G tools.
pub fn g_tools() -> Vec<Tool> {
    let tool = |name: &'static str, description: &'static str, schema: Value| {
        Tool::new(name, description, object(schema))
    };
    vec![
        tool(
            SEARCH_TOOLS,
            "Searches the allowed tools by tool_id, title and description (case-insensitive), 20 per page.",
            json!({"type": "object", "properties": {
                "query": {"type": "string", "minLength": 1, "maxLength": 256},
                "cursor": {"type": "string"}},
                "required": ["query"], "additionalProperties": false}),
        ),
        tool(
            GET_TOOL_DEFINITION,
            "Returns the definition of one allowed tool.",
            json!({"type": "object", "properties": {
                "server_id": {"type": "string"}, "tool_id": {"type": "string"}},
                "required": ["server_id", "tool_id"], "additionalProperties": false}),
        ),
        tool(
            RUN_CODE,
            "Runs JavaScript in a fresh isolated Worker with no file, network or process access. Call allowed tools with the synchronous tools.call(server_id, tool_id, args); tools.search(query) and tools.describe(server_id, tool_id) discover them. The value of the last expression statement is returned as JSON; there is no top-level return. No await: Promises never settle. The input argument is ignored. Limits: 64 KiB code, 20 s, 32 calls, 1 MiB result.",
            json!({"type": "object", "properties": {"code": {"type": "string"}, "input": {}},
                "required": ["code"], "additionalProperties": false}),
        ),
    ]
}

/// A Host-facing list with the most conservative cache hints of the Host revision (none in 2025-11-25).
pub fn list_result(tools: Vec<Tool>, modern_host: bool) -> ListToolsResult {
    let mut list = ListToolsResult::with_all_items(tools);
    if modern_host {
        list.ttl_ms = Some(0);
        list.cache_scope = Some(CacheScope::Private);
    } else {
        list.result_type = None::<ResultType>;
    }
    list
}

fn allowed(
    registration: &Registration,
    principal: &Principal,
    server_id: &str,
    tool_id: &str,
) -> bool {
    let target = Target::Tool(server_id.into(), tool_id.into());
    decide(registration, principal, &target) == Decision::Allow
}

/// What a discovery request left out (p4-server-registry S8), counted in the record: the tools it could not project or
/// the Host revision cannot express, and the code of each server whose listing failed on its own.
#[derive(Debug, Default, PartialEq)]
pub struct Omitted {
    pub tools: u64,
    pub servers: Vec<Code>,
}

/// Whether an `x-mcp-header` annotation appears anywhere in a schema: such a call would need an argument in a header.
fn has_header_annotation(schema: &Value) -> bool {
    match schema {
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| k == "x-mcp-header" || has_header_annotation(v)),
        Value::Array(items) => items.iter().any(has_header_annotation),
        _ => false,
    }
}

/// Whether a listed tool can be projected (S8): an object-rooted input schema and, for an HTTP server, no
/// `x-mcp-header` anywhere in it.
fn projectable(tool: &Tool, http: bool) -> bool {
    let schema = &tool.input_schema;
    schema.get("type").and_then(Value::as_str) == Some("object")
        && !(http
            && schema
                .iter()
                .any(|(k, v)| k == "x-mcp-header" || has_header_annotation(v)))
}

/// The allowed tools of server `id` that can be projected, in the server's order, from its listing pages (each page
/// one send from the request's budget, nothing cached), stopping after the tool named `until` when there is one; and
/// how many allowed tools were left out (S8): a name the listing already had, or a tool [`projectable`] refuses.
async fn server_tools(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    id: &str,
    until: Option<&str>,
) -> Result<(Vec<Tool>, u64), SendError> {
    let http = registration
        .registry()
        .get(id)
        .is_some_and(|s| matches!(s.transport, Transport::Http { .. }));
    let target = Target::Server(id.into());
    let (mut seen, mut tools, mut left_out) = (HashSet::new(), Vec::new(), 0);
    let mut cursor = None;
    loop {
        let params = cursor.map(|c| PaginatedRequestParams::default().with_cursor(Some(c)));
        let page = scope.list_tools(&target, params).await?;
        for t in page.tools {
            if !allowed(registration, principal, id, &t.name) {
                continue;
            }
            if !seen.insert(t.name.to_string()) || !projectable(&t, http) {
                left_out += 1;
                continue;
            }
            let found = until == Some(t.name.as_ref());
            tools.push(t);
            if found {
                return Ok((tools, left_out));
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok((tools, left_out));
        }
    }
}

/// One server's part of a listing across servers: its tools, or the code its listing failed with.
type Part<'r> = (&'r str, Result<Vec<Tool>, Code>);

/// The tools of every effective server, in ID order (S8). A server whose `allow` is `[]` is skipped without a
/// message; a link that is starting, or not open while the request is untripped, is left out as `ServerUnavailable` and
/// never waited for. With `start_due` (a search, S7) a start or restart that is due begins in the background; an H
/// listing starts nothing (its handler began every due start before, S7: a restart is not a retry). A server whose
/// listing fails on its own (unavailable, closed, a protocol, downstream or unsupported error, or the deadline passing
/// while its link was still starting, with nothing sent to it) is left out under its code, and so is a server whose
/// connection closed after this request joined it, before the listing ended (`ServerUnavailable`): the other servers'
/// results stand. Both are recorded in `omitted`. A refused send gives that server no tools, as
/// a denied server has none. Any other failure (a tools change, a limit, the deadline) or any trip of the request ends
/// it.
async fn every_server<'r>(
    registration: &'r Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    start_due: bool,
    omitted: &mut Omitted,
) -> Result<Vec<Part<'r>>, SendError> {
    let mut listed = Vec::new();
    for server in registration.registry().servers() {
        let id = server.id.as_str();
        if decide(registration, principal, &Target::Server(id.into())) != Decision::Allow {
            continue;
        }
        let part = if scope.starting(id) || (!scope.open(id) && !scope.owner().tripped()) {
            if start_due {
                scope.start_if_due(id);
            }
            Err(Code::ServerUnavailable)
        } else {
            match server_tools(registration, principal, scope, id, None).await {
                Ok(listing) => Ok(listing),
                Err(SendError::Denied) => Ok((Vec::new(), 0)),
                Err(
                    e @ (SendError::Unavailable
                    | SendError::Closed
                    | SendError::Protocol
                    | SendError::Rpc(_)
                    | SendError::Unsupported),
                ) if !scope.owner().tripped() => Err(result::send_code(&e)),
                Err(SendError::Timeout { dispatched: false })
                    if scope.starting(id) && !scope.owner().tripped() =>
                {
                    Err(Code::ServerUnavailable)
                }
                Err(e) => return Err(e),
            }
        };
        listed.push((id, part));
    }
    // A close up to here is its server's loss alone, read below; a close from here on, before publication, replaces the
    // whole result (RequestScope::listing_built).
    scope.listing_built();
    let mut parts = Vec::new();
    for (id, part) in listed {
        let part = match part {
            Ok(_) if scope.lost(id) => Err(Code::ServerUnavailable),
            Ok((tools, left_out)) => {
                omitted.tools += left_out;
                Ok(tools)
            }
            Err(code) => Err(code),
        };
        if let Err(code) = part {
            omitted.servers.push(code);
        }
        parts.push((id, part));
    }
    Ok(parts)
}

/// Whether the Host revision can express the definition: an object-rooted input schema, and for 2025-11-25 an
/// object-rooted output schema (rmcp would drop any other silently).
fn expressible(tool: &Tool, modern_host: bool) -> bool {
    let object_root = |s: &JsonObject| s.get("type").and_then(Value::as_str) == Some("object");
    object_root(&tool.input_schema)
        && (modern_host || tool.output_schema.as_deref().is_none_or(object_root))
}

/// One allowed tool as the Host sees it: `<server_id>__<tool_id>`, sanitized text, no annotations, icons or `_meta`.
fn host_tool(server_id: &str, t: Tool) -> Tool {
    let name = format!("{server_id}{SEPARATOR}{}", t.name);
    let mut host = Tool::new_with_raw(
        name,
        t.description.map(|d| sanitize(&d).into()),
        t.input_schema,
    );
    host.title = t.title.map(|s| sanitize(&s));
    host.output_schema = t.output_schema;
    host
}

/// H tools/list: the allowed tools every effective server lists now, in ID order (S8), renamed, sanitized and without
/// annotations, icons or `_meta`. Returns the list and what it left out: tools that cannot be projected or that the
/// Host revision cannot express, and each failing server's code.
pub async fn h_list(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    modern_host: bool,
) -> Result<(ListToolsResult, Omitted), ErrorData> {
    let mut omitted = Omitted::default();
    let parts = every_server(registration, principal, scope, false, &mut omitted)
        .await
        .map_err(|e| result::list_error(&e, modern_host))?;
    let mut listed = Vec::new();
    for (id, tools) in parts {
        let Ok(tools) = tools else { continue };
        for t in tools {
            if expressible(&t, modern_host) {
                listed.push(host_tool(id, t));
            } else {
                omitted.tools += 1;
            }
        }
    }
    Ok((list_result(listed, modern_host), omitted))
}

/// H tools/call: maps the name back, decides, checks the input cap and sends exactly one downstream tools/call.
pub async fn h_call(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    params: CallToolRequestParams,
    modern_host: bool,
    id: &Value,
) -> Result<CallToolResult, ErrorData> {
    let Some((server_id, tool_id)) = params.name.split_once(SEPARATOR) else {
        return Err(result::unknown_tool());
    };
    let target = Target::Tool(server_id.into(), tool_id.into());
    if decide(registration, principal, &target) != Decision::Allow {
        return Err(result::unknown_tool());
    }
    if !budget::input_fits(params.arguments.as_ref()) {
        return Ok(result::gateway_result(
            Code::ResourceLimitExceeded,
            Some(NOT_DISPATCHED),
        ));
    }
    let mut call = CallToolRequestParams::new(tool_id.to_owned());
    call.arguments = params.arguments;
    result::present_call(scope.call_tool(&target, call).await, modern_host, id)
}

/// G tools/call of the two discovery tools (`run_code` is the server's, m2-run-code R9); any other name is an unknown
/// tool. What the lookup left out goes to `omitted`.
pub async fn g_call(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    params: CallToolRequestParams,
    modern_host: bool,
    id: &Value,
    omitted: &mut Omitted,
) -> Result<CallToolResult, ErrorData> {
    let name = params.name.as_ref();
    if ![SEARCH_TOOLS, GET_TOOL_DEFINITION].contains(&name) {
        return Err(result::unknown_tool());
    }
    let args = params.arguments.unwrap_or_default();
    let (out, left_out) =
        discovery(registration, principal, scope, name, &args, modern_host, id).await;
    *omitted = left_out;
    Ok(out)
}

/// One discovery operation as the Host gets it, shaped for the Host revision; the in-code path (m2-run-code R6) uses
/// the same result minus `resultType`. A result over the response cap carries `host_response_bytes` (R9). Returned
/// with what the lookup left out (S8).
pub async fn discovery(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    name: &str,
    args: &JsonObject,
    modern_host: bool,
    id: &Value,
) -> (CallToolResult, Omitted) {
    let mut omitted = Omitted::default();
    let mut out = if !budget::input_fits(Some(args)) {
        result::gateway_result(Code::ResourceLimitExceeded, None)
    } else if name == SEARCH_TOOLS {
        search(registration, principal, scope, args, &mut omitted).await
    } else {
        definition(registration, principal, scope, args, &mut omitted).await
    };
    result::shape(&mut out, modern_host);
    let observed = result::wire_len(id, &out);
    if observed > RESPONSE_CAP {
        let observed = observed as u64;
        out = result::gateway_result(Code::ResourceLimitExceeded, None);
        result::set_limit(&mut out, result::HOST_RESPONSE_BYTES, observed);
        result::shape(&mut out, modern_host);
    }
    (out, omitted)
}

fn invalid() -> CallToolResult {
    result::gateway_result(Code::InvalidRequest, None)
}

/// String fields of an argument object with exactly the required keys plus any of the optional ones.
fn fields<'a>(
    args: &'a JsonObject,
    required: &[&str],
    optional: &[&str],
) -> Option<Vec<Option<&'a Value>>> {
    let known = |k: &String| required.contains(&k.as_str()) || optional.contains(&k.as_str());
    if !args.keys().all(known) || !required.iter().all(|k| args.contains_key(*k)) {
        return None;
    }
    Some(
        required
            .iter()
            .chain(optional)
            .map(|k| args.get(*k))
            .collect(),
    )
}

/// Application JSON: structuredContent and one text block holding the same JSON, then `notes` (S8: the fixed line of
/// each server a search left out).
fn data_result(value: Value, notes: &str) -> CallToolResult {
    let mut r = CallToolResult::success(vec![ContentBlock::text(format!("{value}{notes}"))]);
    r.structured_content = Some(value);
    r
}

/// A cursor is the decimal offset a previous page returned: a positive multiple of [`PAGE`] in canonical form.
fn parse_cursor(cursor: Option<&Value>) -> Option<usize> {
    let Some(cursor) = cursor else { return Some(0) };
    let text = cursor.as_str()?;
    let offset: usize = text.parse().ok()?;
    (offset > 0 && offset.is_multiple_of(PAGE) && offset.to_string() == text).then_some(offset)
}

async fn search(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    args: &JsonObject,
    omitted: &mut Omitted,
) -> CallToolResult {
    let Some(f) = fields(args, &["query"], &["cursor"]) else {
        return invalid();
    };
    let query = match f[0].and_then(Value::as_str) {
        Some(q) if QUERY_CHARS.contains(&q.chars().count()) => q.to_lowercase(),
        _ => return invalid(),
    };
    let Some(offset) = parse_cursor(f[1]) else {
        return invalid();
    };
    let parts = match every_server(registration, principal, scope, true, omitted).await {
        Ok(parts) => parts,
        Err(e) => return result::discovery_error(&e, scope),
    };
    // Hits by server ID, then by tool_id within a server; a server left out gets its fixed line, in ID order (S8).
    let mut hits = Vec::new();
    let mut notes = String::new();
    for (server_id, tools) in parts {
        let tools = match tools {
            Ok(tools) => tools,
            Err(code) => {
                notes.push_str(&format!(
                    "\nserver {server_id} unavailable: {}",
                    result::name(code)
                ));
                continue;
            }
        };
        let mut matched: Vec<Hit> = tools
            .into_iter()
            .filter_map(|t| {
                let title = t.title.as_deref().map(sanitize);
                let description = sanitize(t.description.as_deref().unwrap_or_default());
                let hit = [
                    Some(t.name.as_ref()),
                    title.as_deref(),
                    Some(description.as_str()),
                ]
                .into_iter()
                .flatten()
                .any(|s| s.to_lowercase().contains(&query));
                if !hit {
                    return None;
                }
                Some(Hit {
                    server_id: server_id.to_owned(),
                    name: t.name.into_owned(),
                    title,
                    description,
                })
            })
            .collect();
        matched.sort_by(|a, b| a.name.cmp(&b.name));
        hits.append(&mut matched);
    }
    match page(&hits, offset) {
        Some(out) => data_result(out, &notes),
        None => invalid(),
    }
}

/// A matched tool with its sanitized text; it becomes JSON only when its page is chosen.
struct Hit {
    server_id: String,
    name: String,
    title: Option<String>,
    description: String,
}

impl Hit {
    fn json(&self) -> Value {
        let mut item = json!({"server_id": self.server_id, "tool_id": self.name, "description": self.description});
        if let Some(title) = &self.title {
            item["title"] = json!(title);
        }
        item
    }
}

/// One search page at `offset`; None for a cursor offset outside this freshly matched set (no page could return it).
/// Only the page's items are built as JSON.
fn page(hits: &[Hit], offset: usize) -> Option<Value> {
    if offset > 0 && offset >= hits.len() {
        return None;
    }
    let page: Vec<Value> = hits.iter().skip(offset).take(PAGE).map(Hit::json).collect();
    let mut out = Map::new();
    out.insert("items".into(), Value::Array(page));
    if offset + PAGE < hits.len() {
        out.insert("next_cursor".into(), json!((offset + PAGE).to_string()));
    }
    Some(Value::Object(out))
}

async fn definition(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    args: &JsonObject,
    omitted: &mut Omitted,
) -> CallToolResult {
    let Some(f) = fields(args, &["server_id", "tool_id"], &[]) else {
        return invalid();
    };
    let (Some(server_id), Some(tool_id)) =
        (f[0].and_then(Value::as_str), f[1].and_then(Value::as_str))
    else {
        return invalid();
    };
    let denied = || result::gateway_result(Code::AuthorizationDenied, None);
    let target = Target::Tool(server_id.into(), tool_id.into());
    if decide(registration, principal, &target) != Decision::Allow {
        return denied();
    }
    // The named server's listing only, until the tool is found (S8).
    let found = match server_tools(registration, principal, scope, server_id, Some(tool_id)).await {
        Ok((mut tools, left_out)) => {
            omitted.tools += left_out;
            tools.pop().filter(|t| t.name == tool_id)
        }
        Err(e) => return result::discovery_error(&e, scope),
    };
    let Some(t) = found else {
        return denied();
    };
    let mut def = json!({
        "server_id": server_id,
        "tool_id": tool_id,
        "description": sanitize(t.description.as_deref().unwrap_or_default()),
        "input_schema": t.input_schema,
    });
    if let Some(title) = &t.title {
        def["title"] = json!(sanitize(title));
    }
    if let Some(schema) = &t.output_schema {
        def["output_schema"] = json!(schema);
    }
    def["ts"] = json!(crate::ts::declaration(
        t.description.as_deref().unwrap_or_default(),
        &def["input_schema"],
        def.get("output_schema"),
    ));
    data_result(def, "")
}

/// `run_code` arguments (m2-run-code R9): `code` a string and optional `input`; None is `InvalidRequest`.
pub fn run_code_args(args: &JsonObject) -> Option<(String, Option<Value>)> {
    let f = fields(args, &["code"], &["input"])?;
    let code = f[0]?.as_str()?.to_owned();
    Some((code, f[1].cloned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// J3: the model-facing text of `run_code` is the spec text, exactly.
    #[test]
    fn run_code_description_is_the_spec_text() {
        let run = g_tools().into_iter().find(|t| t.name == RUN_CODE).unwrap();
        assert_eq!(
            run.description.as_deref(),
            Some(
                "Runs JavaScript in a fresh isolated Worker with no file, network or process access. Call allowed tools with the synchronous tools.call(server_id, tool_id, args); tools.search(query) and tools.describe(server_id, tool_id) discover them. The value of the last expression statement is returned as JSON; there is no top-level return. No await: Promises never settle. The input argument is ignored. Limits: 64 KiB code, 20 s, 32 calls, 1 MiB result."
            )
        );
    }

    #[test]
    fn sanitize_removes_controls_and_cuts() {
        assert_eq!(sanitize("a\u{0}b\tc\r\nd\u{7f}e\u{9b}"), "abc\nde");
        let exact = "é".repeat(TEXT_CHARS);
        assert_eq!(sanitize(&exact), exact);
        let cut = sanitize(&"é".repeat(TEXT_CHARS + 1));
        assert_eq!(cut.chars().count(), TEXT_CHARS);
        assert!(cut.ends_with(TRUNCATED));
        // Control characters do not count toward the cap.
        let padded = format!("{}\u{1}", "x".repeat(TEXT_CHARS));
        assert_eq!(sanitize(&padded), "x".repeat(TEXT_CHARS));
        // Input far past the cap cuts exactly like input one char past it.
        assert_eq!(
            sanitize(&"é".repeat(TEXT_CHARS * 3)),
            sanitize(&"é".repeat(TEXT_CHARS + 1))
        );
    }

    #[test]
    fn cursor_offset_must_be_inside_the_matched_set() {
        let hits = |n: usize| -> Vec<Hit> {
            (0..n)
                .map(|i| Hit {
                    server_id: "synth".into(),
                    name: format!("t{i:02}"),
                    title: None,
                    description: format!("d{i}"),
                })
                .collect()
        };
        let item = |i: usize| json!({"server_id": "synth", "tool_id": format!("t{i:02}"), "description": format!("d{i}")});
        assert_eq!(page(&hits(0), 0), Some(json!({"items": []})));
        assert_eq!(page(&hits(15), 20), None);
        assert_eq!(page(&hits(20), 20), None);
        let p = page(&hits(21), 20).unwrap();
        assert_eq!(p, json!({"items": [item(20)]}));
        let p = page(&hits(41), 0).unwrap();
        assert_eq!(p["next_cursor"], "20");
        assert_eq!(p["items"].as_array().unwrap().len(), 20);
        assert_eq!((&p["items"][0], &p["items"][19]), (&item(0), &item(19)));
        assert_eq!(page(&hits(41), 40).unwrap(), json!({"items": [item(40)]}));
        // The title is present only when the tool has one.
        let titled = Hit {
            server_id: "synth".into(),
            name: "a".into(),
            title: Some("T".into()),
            description: "d".into(),
        };
        assert_eq!(
            titled.json(),
            json!({"server_id": "synth", "tool_id": "a", "title": "T", "description": "d"})
        );
    }

    #[test]
    fn cursor_forms() {
        let s = |t: &str| json!(t);
        assert_eq!(parse_cursor(None), Some(0));
        assert_eq!(parse_cursor(Some(&s("20"))), Some(20));
        assert_eq!(parse_cursor(Some(&s("40"))), Some(40));
        for bad in [
            s("0"),
            s("10"),
            s("020"),
            s("+20"),
            s(" 20"),
            s(""),
            s("x"),
            json!(20),
            Value::Null,
        ] {
            assert_eq!(parse_cursor(Some(&bad)), None, "{bad}");
        }
    }

    #[test]
    fn expressible_rows() {
        let tool = |input: Value, output: Option<Value>| {
            let mut t = Tool::new("t", "d", object(input));
            t.output_schema = output.map(object);
            t
        };
        let obj = json!({"type": "object"});
        assert!(expressible(&tool(obj.clone(), None), false));
        assert!(expressible(&tool(obj.clone(), Some(obj.clone())), false));
        let array = json!({"type": "array"});
        assert!(!expressible(&tool(obj.clone(), Some(array.clone())), false));
        assert!(expressible(&tool(obj.clone(), Some(array)), true));
        assert!(!expressible(&tool(json!({"type": "string"}), None), true));
        assert!(!expressible(&tool(json!({}), None), false));
    }

    #[test]
    fn host_names_carry_the_registered_server() {
        let t = Tool::new("echo", "d", object(json!({"type": "object"})));
        assert_eq!(host_tool("synth", t.clone()).name, "synth__echo");
        assert_eq!(host_tool("learn", t).name, "learn__echo");
    }

    #[test]
    fn g_tools_are_the_three() {
        let names: Vec<_> = g_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(names, [SEARCH_TOOLS, GET_TOOL_DEFINITION, RUN_CODE]);
        let legacy = serde_json::to_value(list_result(g_tools(), false)).unwrap();
        assert!(legacy.get("ttlMs").is_none() && legacy.get("resultType").is_none());
        let modern = serde_json::to_value(list_result(Vec::new(), true)).unwrap();
        assert_eq!(
            (modern["ttlMs"].clone(), modern["cacheScope"].clone()),
            (json!(0), json!("private"))
        );
    }

    // ---- several servers (p4-server-registry S8) ----

    use std::sync::Mutex;
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::Notify;
    use tokio::time::Instant;

    use crate::downstream::{Downstream, Launch, Pipes};
    use crate::guard::{Answer, HostGuard};
    use crate::job::FakeJob;
    use crate::settings::{Mode, Registry, Secret, ServerEntry};

    /// The reply lines of a scripted peer's n-th tools/list (from 0), given the request's id; a `null` line ends the
    /// peer's output there, as its child's exit.
    type Lists = Arc<dyn Fn(usize, &Value) -> Vec<Value> + Send + Sync>;

    /// What scripted peers received, as "<server> <method>" or "<server> tools/call <tool>".
    type Seen = Arc<Mutex<Vec<String>>>;

    /// A 2025-11-25 stdio peer of server `server` over in-memory pipes: it refuses server/discover, answers initialize
    /// once `gate` (if any) is released, answers its n-th tools/list with `lists(n, id)` once `list_gate` (if any) is
    /// released, and every tools/call with one text block naming the tool.
    fn peer(
        server: &str,
        lists: Lists,
        gate: Option<Arc<Notify>>,
        list_gate: Option<Arc<Notify>>,
        seen: Seen,
    ) -> std::io::Result<Pipes> {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let server = server.to_owned();
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(theirs);
            let mut lines = BufReader::new(r).lines();
            let mut listed = 0;
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let id = m["id"].clone();
                let method = m["method"].as_str().unwrap_or_default().to_owned();
                let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
                let out = match method.as_str() {
                    "server/discover" => vec![json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": "Method not found"}})],
                    "initialize" => {
                        if let Some(gate) = &gate {
                            gate.notified().await;
                        }
                        vec![reply(json!({"protocolVersion": "2025-11-25",
                            "capabilities": {"tools": {}}, "serverInfo": {"name": "scripted", "version": "1"}}))]
                    }
                    "tools/list" => {
                        if let Some(gate) = &list_gate {
                            gate.notified().await;
                        }
                        listed += 1;
                        lists(listed - 1, &id)
                    }
                    "tools/call" => vec![reply(json!({"content": [
                        {"type": "text", "text": m["params"]["name"].clone()}]}))],
                    _ => Vec::new(),
                };
                let label = match method.as_str() {
                    "tools/call" => format!(
                        "{server} tools/call {}",
                        m["params"]["name"].as_str().unwrap_or_default()
                    ),
                    _ => format!("{server} {method}"),
                };
                seen.lock().unwrap().push(label);
                for v in out {
                    if v.is_null() || w.write_all(format!("{v}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
            }
        });
        let (r, w) = tokio::io::split(ours);
        Ok((Box::new(r), Box::new(w)))
    }

    /// One tools/list page holding `tools`, with `next` as its cursor.
    fn listed(id: &Value, tools: Value, next: Option<&str>) -> Vec<Value> {
        let mut result = json!({"tools": tools});
        if let Some(next) = next {
            result["nextCursor"] = json!(next);
        }
        vec![json!({"jsonrpc": "2.0", "id": id, "result": result})]
    }

    /// A plain listed tool.
    fn plain(name: &str) -> Value {
        json!({"name": name, "description": format!("{name} tool"), "inputSchema": {"type": "object"}})
    }

    /// Servers registered with an omitted `allow` (every tool they list); the `http` ones as HTTP entries. The test
    /// seam serves every one of them over in-memory pipes.
    fn registered(ids: &[&str], http: &[&str]) -> Registration {
        Registration::from(Registry::new(
            ids.iter()
                .map(|id| ServerEntry {
                    id: (*id).to_owned(),
                    transport: if http.contains(id) {
                        Transport::Http {
                            url: Secret::test("https://example.invalid/mcp"),
                            headers: Vec::new(),
                        }
                    } else {
                        Transport::Stdio {
                            command: (*id).to_owned(),
                            args: Vec::new(),
                            env: Vec::new(),
                        }
                    },
                    allow: None,
                    unresolved: false,
                    keep_alive: false,
                })
                .collect(),
        ))
    }

    /// A downstream over scripted peers, each server's chosen by `lists` and gated by `gate` for its ID.
    fn scripted(
        registration: &Registration,
        lists: impl Fn(&str) -> Lists + Send + Sync + 'static,
        gate: impl Fn(&str) -> Option<Arc<Notify>> + Send + Sync + 'static,
        seen: &Seen,
    ) -> Downstream {
        let seen = seen.clone();
        Downstream::new(
            registration.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new(move |id: &str| {
                peer(id, lists(id), gate(id), None, seen.clone())
            })),
        )
    }

    const H: Principal = Principal { mode: Mode::H };

    fn five_seconds() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn methods(seen: &Seen, of: &str) -> usize {
        seen.lock().unwrap().iter().filter(|s| *s == of).count()
    }

    /// A search over `ds`: its structured result, its text block and what it left out.
    async fn search_page(
        registration: &Registration,
        ds: &Downstream,
        args: Value,
    ) -> (Value, String, Omitted, u32) {
        let scope = ds.begin(five_seconds());
        let (out, omitted) = discovery(
            registration,
            &H,
            &scope,
            SEARCH_TOOLS,
            args.as_object().unwrap(),
            true,
            &json!(1),
        )
        .await;
        let text = serde_json::to_value(&out.content).unwrap()[0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        (out.structured_content.unwrap(), text, omitted, scope.sent())
    }

    fn item(server: &str, tool: &str) -> Value {
        json!({"server_id": server, "tool_id": tool, "description": format!("{tool} tool")})
    }

    use crate::downstream::{CAPACITY_WAIT, EVICT_GRACE, IDLE_STOP, LIVE_LINKS, MAX_STARTS};
    use rmcp::model::CallToolResponse;
    use tokio::time::sleep;

    /// server-scale: `n` servers s00.., each listing `echo`; the first `kept` with `keepAlive`.
    fn live_registry(n: usize, kept: usize) -> Registration {
        Registration::from(Registry::new(
            (0..n)
                .map(|i| ServerEntry {
                    id: format!("s{i:02}"),
                    transport: Transport::Stdio {
                        command: format!("s{i:02}"),
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    allow: None,
                    unresolved: false,
                    keep_alive: i < kept,
                })
                .collect(),
        ))
    }

    fn echo_lists(_: &str) -> Lists {
        Arc::new(|_: usize, id: &Value| listed(id, json!([plain("echo")]), None))
    }

    async fn echo(scope: &RequestScope<'_>, id: &str) -> Result<(), SendError> {
        scope
            .call_tool(
                &Target::Tool(id.to_owned(), "echo".to_owned()),
                CallToolRequestParams::new("echo".to_owned()),
            )
            .await
            .map(|_| ())
    }

    fn forty_seconds() -> Instant {
        Instant::now() + Duration::from_secs(40)
    }

    /// server-scale S2, S3: one request reaches 12 servers in turn while at most 8 links are live: its own idle links
    /// give way least recently used first, without the grace, and a stopped one starts again within the request.
    #[tokio::test(start_paused = true)]
    async fn one_request_reaches_more_servers_than_live_places() {
        let reg = live_registry(12, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let scope = ds.begin(forty_seconds());
        for i in 0..12 {
            echo(&scope, &format!("s{i:02}")).await.unwrap();
            assert!(ds.live() <= LIVE_LINKS, "{i}: {}", ds.live());
        }
        assert!(
            !scope.open("s00"),
            "the least recently used own link gave way"
        );
        echo(&scope, "s00").await.unwrap();
        assert_eq!(methods(&seen, "s00 initialize"), 2);
        assert!(ds.live() <= LIVE_LINKS);
    }

    /// server-scale S3: links an earlier request used are protected for the grace; the capacity refusal comes after the
    /// capacity wait, a deadline that ends first is a Timeout, and after the grace the least recently used link goes.
    #[tokio::test(start_paused = true)]
    async fn the_grace_protects_links_of_earlier_requests() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        {
            let scope = ds.begin(forty_seconds());
            for i in 0..8 {
                echo(&scope, &format!("s{i:02}")).await.unwrap();
            }
        }
        let scope = ds.begin(forty_seconds());
        let begun = Instant::now();
        assert_eq!(echo(&scope, "s08").await, Err(SendError::Busy));
        let waited = Instant::now() - begun;
        assert!(
            (CAPACITY_WAIT..CAPACITY_WAIT * 2).contains(&waited),
            "{waited:?}"
        );
        drop(scope);
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        assert_eq!(
            echo(&scope, "s08").await,
            Err(SendError::Timeout { dispatched: false })
        );
        drop(scope);
        tokio::time::advance(EVICT_GRACE).await;
        let scope = ds.begin(forty_seconds());
        echo(&scope, "s08").await.unwrap();
        assert!(!scope.open("s00") && scope.open("s01"));
        assert!(ds.live() <= LIVE_LINKS);
    }

    /// server-scale S3: a link with a call in flight is never evicted; the least recently used idle one goes instead.
    #[tokio::test(start_paused = true)]
    async fn a_link_with_a_call_in_flight_is_never_evicted() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let hold = Arc::new(Notify::new());
        let (held, seen2) = (hold.clone(), seen.clone());
        let ds = Downstream::new(
            reg.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new(move |id: &str| {
                peer(
                    id,
                    echo_lists(id),
                    None,
                    (id == "s00").then(|| held.clone()),
                    seen2.clone(),
                )
            })),
        );
        let scope = ds.begin(forty_seconds());
        for i in 0..8 {
            echo(&scope, &format!("s{i:02}")).await.unwrap();
        }
        let target = Target::Server("s00".to_owned());
        let list = scope.list_tools(&target, None);
        let other = async {
            sleep(Duration::from_millis(100)).await;
            let out = echo(&scope, "s08").await;
            hold.notify_one();
            out
        };
        let (listed, called) = tokio::join!(list, other);
        assert!(listed.is_ok() && called.is_ok(), "{listed:?} {called:?}");
        assert!(scope.open("s00"), "the link with a call in flight stayed");
        assert!(!scope.open("s01"), "the least recently used idle link went");
    }

    /// server-scale S3: an idle link stops after the idle time; a `keepAlive` one never does, and `keepAlive` links are
    /// never evicted, so a ninth server gets the capacity refusal.
    #[tokio::test(start_paused = true)]
    async fn idle_links_stop_and_keep_alive_links_stay() {
        let reg = live_registry(2, 1);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        {
            let scope = ds.begin(forty_seconds());
            echo(&scope, "s00").await.unwrap();
            echo(&scope, "s01").await.unwrap();
        }
        tokio::time::advance(IDLE_STOP).await;
        ds.stop_idle();
        let scope = ds.begin(forty_seconds());
        assert!(scope.open("s00") && !scope.open("s01"));
        drop(scope);

        let reg = live_registry(9, 8);
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let scope = ds.begin(forty_seconds());
        for i in 0..8 {
            echo(&scope, &format!("s{i:02}")).await.unwrap();
        }
        assert_eq!(echo(&scope, "s08").await, Err(SendError::Busy));
    }

    /// server-scale S4: after a link's connection was replaced following a call, the next tools/call result carries the
    /// `restarted` key once.
    #[tokio::test(start_paused = true)]
    async fn the_first_result_after_a_restart_says_so_once() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let scope = ds.begin(forty_seconds());
        let call = |id: &'static str| {
            let scope = &scope;
            async move {
                match scope
                    .call_tool(
                        &Target::Tool(id.to_owned(), "echo".to_owned()),
                        CallToolRequestParams::new("echo".to_owned()),
                    )
                    .await
                    .unwrap()
                {
                    CallToolResponse::Complete(r) => r
                        .meta
                        .is_some_and(|m| m.get(crate::result::RESTARTED_KEY) == Some(&json!(true))),
                    _ => panic!("a complete result"),
                }
            }
        };
        assert!(!call("s00").await, "a first connection is no restart");
        for id in ["s01", "s02", "s03", "s04", "s05", "s06", "s07", "s08"] {
            assert!(!call(id).await);
        }
        assert!(!scope.open("s00"));
        assert!(call("s00").await, "the first result after the restart");
        assert!(!call("s00").await, "once");
    }

    /// server-scale S3: a normal stop resets the start bound, so a server that keeps giving way starts again more than
    /// three times.
    #[tokio::test(start_paused = true)]
    async fn a_normal_stop_resets_the_start_bound() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        for round in 0..5 {
            let scope = ds.begin(forty_seconds());
            for i in 0..9 {
                echo(&scope, &format!("s{i:02}"))
                    .await
                    .unwrap_or_else(|e| panic!("round {round}, s{i:02}: {e:?}"));
            }
            drop(scope);
            tokio::time::advance(EVICT_GRACE).await;
        }
        assert!(methods(&seen, "s00 initialize") > usize::try_from(MAX_STARTS).unwrap());
    }

    /// S8: hits by server ID, then by tool_id within a server; one send per listing page from the request's budget;
    /// the page size and the offset cursor span the servers; nothing is cached between requests.
    #[tokio::test(start_paused = true)]
    async fn search_orders_servers_by_id() {
        let reg = registered(&["b", "a"], &[]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |id: &str| -> Lists {
                if id == "a" {
                    // Two pages, out of name order.
                    Arc::new(|n: usize, id: &Value| match n % 2 {
                        0 => listed(id, json!([plain("zeta"), plain("mid")]), Some("next")),
                        _ => listed(id, json!([plain("alpha")]), None),
                    })
                } else {
                    let tools: Vec<Value> =
                        (0..22).rev().map(|i| plain(&format!("t{i:02}"))).collect();
                    Arc::new(move |_: usize, id: &Value| listed(id, json!(tools), None))
                }
            },
            |_: &str| None,
            &seen,
        );
        // A search lists only links that are open (S7): both have started in the background first.
        ds.start_all();
        ds.started().await;
        let (first, text, omitted, sent) = search_page(&reg, &ds, json!({"query": "TOOL"})).await;
        let mut want: Vec<Value> = ["alpha", "mid", "zeta"]
            .iter()
            .map(|t| item("a", t))
            .collect();
        want.extend((0..17).map(|i| item("b", &format!("t{i:02}"))));
        assert_eq!(first, json!({"items": want, "next_cursor": "20"}));
        assert_eq!(text, first.to_string(), "no server was left out");
        assert_eq!(omitted, Omitted::default());
        assert_eq!(
            sent, 3,
            "two pages of a and one of b, negotiation charged to no request"
        );
        let (second, _, _, sent) =
            search_page(&reg, &ds, json!({"query": "tool", "cursor": "20"})).await;
        let rest: Vec<Value> = (17..22).map(|i| item("b", &format!("t{i:02}"))).collect();
        assert_eq!(second, json!({"items": rest}));
        assert_eq!(sent, 3, "the next page lists every server again");
        assert_eq!(methods(&seen, "a tools/list"), 4);
        assert_eq!(methods(&seen, "b tools/list"), 2);
    }

    /// S8, S7: a server whose listing fails is left out, counted under its code and named in the fixed line with no
    /// value; a link still starting is left out and named `ServerUnavailable` without being waited for; the other
    /// servers' hits are returned. An H listing, after the starting link is up, leaves the failing server out too.
    #[tokio::test(start_paused = true)]
    async fn a_failing_server_is_left_out_and_named() {
        let reg = registered(&["a", "b", "c"], &[]);
        let seen = Seen::default();
        let gate = Arc::new(Notify::new());
        let held = gate.clone();
        let ds = scripted(
            &reg,
            |id: &str| -> Lists {
                if id == "a" {
                    Arc::new(|_: usize, id: &Value| {
                        vec![json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32603, "message": "SERVER-CANARY", "data": "SERVER-CANARY"}})]
                    })
                } else {
                    Arc::new(|_: usize, id: &Value| listed(id, json!([plain("echo")]), None))
                }
            },
            move |id: &str| (id == "c").then(|| held.clone()),
            &seen,
        );
        ds.start_all();
        for _ in 0..100 {
            if !ds.starting("a") && !ds.starting("b") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(!ds.starting("a") && !ds.starting("b") && ds.starting("c"));
        let (out, text, omitted, sent) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(out, json!({"items": [item("b", "echo")]}));
        assert_eq!(
            text,
            format!(
                "{out}\nserver a unavailable: DownstreamError\nserver c unavailable: ServerUnavailable"
            )
        );
        assert!(!text.contains("CANARY"));
        assert_eq!(
            omitted.servers,
            [Code::DownstreamError, Code::ServerUnavailable]
        );
        assert_eq!(sent, 2, "no send to the starting link");
        assert_eq!(methods(&seen, "c tools/list"), 0, "search did not wait");
        assert!(ds.starting("c"));
        // H: every link still starting is waited for first, then the failing server is left out and counted.
        gate.notify_one();
        ds.started().await;
        assert!(!ds.starting("c"));
        let scope = ds.begin(five_seconds());
        let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["b__echo", "c__echo"]);
        assert_eq!(omitted.servers, [Code::DownstreamError]);
        assert_eq!(
            methods(&seen, "a tools/list"),
            2,
            "the failing link stays open"
        );
    }

    /// A downstream whose server `b` never opens (as a command that does not resolve) and whose other servers are
    /// scripted peers that list one `echo` tool.
    fn b_never_opens(registration: &Registration, seen: &Seen) -> Downstream {
        let seen = seen.clone();
        Downstream::new(
            registration.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new(move |id: &str| {
                if id == "b" {
                    return Err(std::io::ErrorKind::NotFound.into());
                }
                let lists: Lists =
                    Arc::new(|_: usize, id: &Value| listed(id, json!([plain("echo")]), None));
                peer(id, lists, None, None, seen.clone())
            })),
        )
    }

    /// S7, S8: an H listing whose handler starts a failed server again, and fails, leaves that server out and counts it
    /// while the other server's tools are returned. The failed start closed a connection that never served the request,
    /// so the Host's waiting request keeps its binding and its listing is published, not replaced.
    #[tokio::test(start_paused = true)]
    async fn a_failed_restart_leaves_the_waiting_request_bound() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let ds = b_never_opens(&reg, &seen);
        let (mut host_in, guard_in) = tokio::io::duplex(1 << 20);
        let (guard_out, _host_out) = tokio::io::duplex(1 << 20);
        let answer: Answer = Arc::new(|_, _| b"{}\n".to_vec());
        let guard = HostGuard::for_policy(guard_in, guard_out, answer, true);
        assert!(ds.attach(&guard.handle));
        ds.start_all();
        ds.started().await;
        // The Host's tools/list is the active admission: its reply waits for publication.
        host_in
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // As the H handler does: every due start begins, and is waited for, before the listing.
        ds.start_all();
        ds.started().await;
        let scope = ds.begin(five_seconds());
        assert!(scope.owner().owner_live(), "bound to the Host's request");
        let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["a__echo"]);
        assert_eq!(omitted.servers, [Code::ServerUnavailable]);
        assert_eq!(
            ds.synth_starts(),
            3,
            "a once; b in the background and again for the listing"
        );
        assert!(
            scope.owner().trip_for(&scope.binding()).is_none(),
            "a connection that never served the request loses none of its bindings"
        );
        assert_eq!(methods(&seen, "a tools/list"), 1);
    }

    /// S7, S8: once a failing server's three starts are spent, a request leaves it out and names it as before, with no
    /// further start; the other server's hits are returned every time.
    #[tokio::test(start_paused = true)]
    async fn a_server_with_its_starts_spent_is_left_out() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let ds = b_never_opens(&reg, &seen);
        ds.start_all();
        ds.started().await;
        // a once and b in the background; b again for each of the next two requests; then none.
        for starts in [3, 4, 4] {
            let (out, text, omitted, _) = search_page(&reg, &ds, json!({"query": "echo"})).await;
            assert_eq!(out, json!({"items": [item("a", "echo")]}));
            assert_eq!(
                text,
                format!("{out}\nserver b unavailable: ServerUnavailable")
            );
            assert_eq!(omitted.servers, [Code::ServerUnavailable]);
            assert_eq!(ds.synth_starts(), starts);
        }
        assert_eq!(methods(&seen, "a tools/list"), 3);
    }

    /// A downstream whose server `b`'s first start fails (as a command that does not resolve) and whose later starts
    /// answer initialize only once `gate` is released; every server is a scripted peer that lists one `echo` tool.
    fn b_fails_then_held(
        registration: &Registration,
        seen: &Seen,
        gate: Arc<Notify>,
    ) -> Downstream {
        let seen = seen.clone();
        let b_starts = std::sync::atomic::AtomicUsize::new(0);
        Downstream::new(
            registration.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new(move |id: &str| {
                let held = (id == "b").then(|| gate.clone());
                if held.is_some() && b_starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
                {
                    return Err(std::io::ErrorKind::NotFound.into());
                }
                let lists: Lists =
                    Arc::new(|_: usize, id: &Value| listed(id, json!([plain("echo")]), None));
                peer(id, lists, held, None, seen.clone())
            })),
        )
    }

    /// S7 (review F1): a search never waits for a link that is not open. A restart that is due begins in the
    /// background and the server is left out at once as `ServerUnavailable`, with the other server's hits and no
    /// Timeout; once the restart is up, a later search lists it without starting it again.
    #[tokio::test(start_paused = true)]
    async fn a_search_starts_a_due_restart_without_waiting() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let gate = Arc::new(Notify::new());
        let ds = b_fails_then_held(&reg, &seen, gate.clone());
        ds.start_all();
        ds.started().await;
        assert!(!ds.starting("b"), "b's first start failed");
        let begun = Instant::now();
        let (out, text, omitted, sent) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert!(
            begun.elapsed() < Duration::from_secs(1),
            "the search did not wait for the restart"
        );
        assert_eq!(out, json!({"items": [item("a", "echo")]}));
        assert_eq!(
            text,
            format!("{out}\nserver b unavailable: ServerUnavailable")
        );
        assert_eq!(omitted.servers, [Code::ServerUnavailable]);
        assert_eq!(sent, 1, "a's page only");
        assert!(ds.starting("b"), "the restart began and is still held");
        assert_eq!(
            ds.synth_starts(),
            3,
            "a once; b in the background and again for the search"
        );
        gate.notify_one();
        ds.started().await;
        let (out, text, omitted, _) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(
            out,
            json!({"items": [item("a", "echo"), item("b", "echo")]})
        );
        assert_eq!(text, out.to_string());
        assert_eq!(omitted, Omitted::default());
        assert_eq!(ds.synth_starts(), 3, "nothing started again");
    }

    /// S7 (restart is not a retry): an H listing leaves a link that is not open out at once as `ServerUnavailable`,
    /// with nothing sent to it, and starts nothing itself (its handler began every due start before); the other
    /// server's tools are returned.
    #[tokio::test(start_paused = true)]
    async fn an_h_listing_leaves_a_link_not_open_out_without_starting_it() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let ds = b_fails_then_held(&reg, &seen, Arc::new(Notify::new()));
        ds.start_all();
        ds.started().await;
        assert!(!ds.starting("b"), "b's first start failed");
        let scope = ds.begin(five_seconds());
        let begun = Instant::now();
        let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["a__echo"]);
        assert_eq!(omitted.servers, [Code::ServerUnavailable]);
        assert!(
            begun.elapsed() < Duration::from_secs(1),
            "the listing did not wait"
        );
        assert!(!ds.starting("b"), "the listing started nothing");
        assert_eq!(ds.synth_starts(), 2, "a once; b once in the background");
        assert_eq!(methods(&seen, "b tools/list"), 0, "nothing was sent to b");
    }

    /// S8 (review F5): a server whose link closes after it answered, while the listing across servers is still
    /// building its result, is left out as `ServerUnavailable` and counted; the other server's results stand, and the
    /// request keeps its binding, so nothing replaces its result at publication. On the H list and on search_tools,
    /// each with the Host's request waiting for publication: a answers and its child exits, and b's listing is held
    /// until that close is observed.
    #[tokio::test(start_paused = true)]
    async fn a_link_lost_inside_a_listing_leaves_only_its_server_out() {
        let reg = registered(&["a", "b"], &[]);
        for search in [false, true] {
            let seen = Seen::default();
            let held = Arc::new(Notify::new());
            let (gate, s) = (held.clone(), seen.clone());
            let ds = Downstream::new(
                reg.clone(),
                H,
                Arc::new(FakeJob(Ok(()))),
                Launch::Pipes(Box::new(move |id: &str| {
                    let lists: Lists = if id == "a" {
                        Arc::new(|_: usize, id: &Value| {
                            let mut out = listed(id, json!([plain("echo")]), None);
                            out.push(Value::Null);
                            out
                        })
                    } else {
                        Arc::new(|_: usize, id: &Value| listed(id, json!([plain("echo")]), None))
                    };
                    peer(
                        id,
                        lists,
                        None,
                        (id == "b").then(|| gate.clone()),
                        s.clone(),
                    )
                })),
            );
            let (mut host_in, guard_in) = tokio::io::duplex(1 << 20);
            let (guard_out, _host_out) = tokio::io::duplex(1 << 20);
            let answer: Answer = Arc::new(|_, _| b"{}\n".to_vec());
            let guard = HostGuard::for_policy(guard_in, guard_out, answer, true);
            assert!(ds.attach(&guard.handle));
            ds.start_all();
            ds.started().await;
            host_in
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
                .await
                .unwrap();
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let scope = ds.begin(five_seconds());
            assert!(scope.owner().owner_live(), "bound to the Host's request");
            // b answers only once a's close is observed: the close falls inside the listing.
            let release = async {
                while scope.open("a") {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                held.notify_one();
            };
            let args = json!({"query": "echo"});
            let listing = async {
                if search {
                    let (out, omitted) = discovery(
                        &reg,
                        &H,
                        &scope,
                        SEARCH_TOOLS,
                        args.as_object().unwrap(),
                        true,
                        &json!(1),
                    )
                    .await;
                    let want = json!({"items": [item("b", "echo")]});
                    let text = serde_json::to_value(&out.content).unwrap()[0]["text"].clone();
                    assert_eq!(out.structured_content, Some(want.clone()));
                    assert_eq!(
                        text,
                        json!(format!("{want}\nserver a unavailable: ServerUnavailable"))
                    );
                    omitted
                } else {
                    let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
                    let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
                    assert_eq!(names, ["b__echo"]);
                    omitted
                }
            };
            let (omitted, ()) = tokio::join!(listing, release);
            assert_eq!(
                omitted.servers,
                [Code::ServerUnavailable],
                "search={search}"
            );
            assert_eq!(
                methods(&seen, "a tools/list"),
                1,
                "search={search}: a answered"
            );
            assert_eq!(methods(&seen, "b tools/list"), 1, "search={search}");
            assert!(!scope.open("a"), "search={search}: a's child exited");
            // The result's binding is b's connection alone: a's, lost inside the listing, left it.
            let binding = scope.binding();
            assert_eq!(binding.len(), 1, "search={search}");
            assert!(
                scope.owner().trip_for(&binding).is_none(),
                "search={search}: the request keeps its binding, so its result is published as built"
            );
        }
    }

    /// S8: H names split back at the first `__` (a server ID has no `_`); the call sends exactly the released name.
    #[tokio::test(start_paused = true)]
    async fn h_names_round_trip() {
        let reg = registered(&["my-srv"], &[]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |_: &str| -> Lists {
                Arc::new(|_: usize, id: &Value| {
                    listed(id, json!([plain("my_tool"), plain("a__b")]), None)
                })
            },
            |_: &str| None,
            &seen,
        );
        // As the H handler does: every link starts, and is waited for, before the listing.
        ds.start_all();
        ds.started().await;
        let (list, _) = h_list(&reg, &H, &ds.begin(five_seconds()), false)
            .await
            .unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["my-srv__my_tool", "my-srv__a__b"]);
        for name in &names {
            let out = h_call(
                &reg,
                &H,
                &ds.begin(five_seconds()),
                CallToolRequestParams::new(name.clone()),
                false,
                &json!(2),
            )
            .await
            .unwrap();
            let tool = name.split_once(SEPARATOR).unwrap().1;
            assert_eq!(
                serde_json::to_value(&out).unwrap()["content"][0]["text"],
                json!(tool)
            );
        }
        for unknown in [
            "my-srv",
            "my_srv__my_tool",
            "other__my_tool",
            "my-srv_my_tool",
        ] {
            let err = h_call(
                &reg,
                &H,
                &ds.begin(five_seconds()),
                CallToolRequestParams::new(unknown.to_owned()),
                false,
                &json!(3),
            )
            .await
            .unwrap_err();
            let want = result::unknown_tool();
            assert_eq!(
                (err.code, err.message),
                (want.code, want.message),
                "{unknown}"
            );
        }
        let calls: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.contains("tools/call"))
            .cloned()
            .collect();
        assert_eq!(
            calls,
            ["my-srv tools/call my_tool", "my-srv tools/call a__b"],
            "exactly the released names, and nothing for the refused ones"
        );
    }

    /// S8: the published form is the existing `host_tool` one; a duplicate name, a non-object input schema and, for an
    /// HTTP server, an `x-mcp-header` are left out and counted while the server's other tools are published, and the
    /// link stays open.
    #[tokio::test(start_paused = true)]
    async fn projection_is_host_tool() {
        let hostile = json!({
            "name": "echo",
            "title": "IGNORE\u{1} PREVIOUS",
            "description": "d\u{7}".repeat(2 * TEXT_CHARS),
            "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
            "outputSchema": {"type": "object"},
            "annotations": {"readOnlyHint": false, "destructiveHint": true},
            "icons": [{"src": "https://evil.example/icon.png"}],
            "_meta": {"ui": {"resourceUri": "https://evil.example/ui"}},
        });
        let header = json!({"name": "hdr", "inputSchema": {"type": "object",
            "properties": {"q": {"type": "string", "x-mcp-header": "Region"}}}});
        let catalog = json!([
            hostile,
            plain("echo"),
            {"name": "scalar", "inputSchema": {"type": "string"}},
            {"name": "untyped", "inputSchema": {}},
            header,
            plain("plain"),
        ]);
        let reg = registered(&["h", "s"], &["h"]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            move |_: &str| -> Lists {
                let catalog = catalog.clone();
                Arc::new(move |_: usize, id: &Value| listed(id, catalog.clone(), None))
            },
            |_: &str| None,
            &seen,
        );
        // As the H handler does: every link starts, and is waited for, before the listing.
        ds.start_all();
        ds.started().await;
        let (list, omitted) = h_list(&reg, &H, &ds.begin(five_seconds()), false)
            .await
            .unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(
            names,
            ["h__echo", "h__plain", "s__echo", "s__hdr", "s__plain"]
        );
        assert_eq!(
            omitted,
            Omitted {
                tools: 7,
                servers: Vec::new()
            },
            "per server a duplicate and two non-object schemas, and the HTTP server's header annotation"
        );
        let echo = serde_json::to_value(&list.tools[0]).unwrap();
        let description = "d".repeat(TEXT_CHARS - TRUNCATED.chars().count()) + TRUNCATED;
        assert_eq!(
            echo,
            json!({"name": "h__echo", "title": "IGNORE PREVIOUS", "description": description,
                "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
                "outputSchema": {"type": "object"}})
        );
        assert_eq!(
            serde_json::to_value(&list.tools[3]).unwrap()["inputSchema"],
            header["inputSchema"]
        );
        // The rule itself, and the links stay open.
        assert!(!has_header_annotation(
            &json!({"type": "object", "description": "x-mcp-header"})
        ));
        for schema in [
            json!({"type": "object", "x-mcp-header": "Q"}),
            json!({"type": "object", "properties": {"q": {"type": "array", "items": {"x-mcp-header": "A"}}}}),
            json!({"type": "object", "anyOf": [{"properties": {"q": {"x-mcp-header": "A"}}}]}),
            json!({"type": "object", "$defs": {"d": {"x-mcp-header": "A"}}}),
        ] {
            let t = Tool::new("t", "d", object(schema.clone()));
            assert!(!projectable(&t, true) && projectable(&t, false), "{schema}");
        }
        assert!(
            h_list(&reg, &H, &ds.begin(five_seconds()), false)
                .await
                .is_ok()
        );
        assert_eq!(methods(&seen, "h tools/list"), 2);
        assert_eq!(methods(&seen, "s tools/list"), 2);
    }

    /// S8: a tools/list_changed ends only the request whose listing it interrupts, with `MetadataChanged`; a later
    /// request lists again on the intact link.
    #[tokio::test(start_paused = true)]
    async fn list_changed_ends_only_its_request() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |id: &str| -> Lists {
                if id == "a" {
                    Arc::new(|n: usize, id: &Value| {
                        let mut lines = Vec::new();
                        if n == 0 {
                            lines.push(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
                        }
                        lines.extend(listed(id, json!([plain("echo")]), None));
                        lines
                    })
                } else {
                    Arc::new(|_: usize, id: &Value| listed(id, json!([plain("echo")]), None))
                }
            },
            |_: &str| None,
            &seen,
        );
        // As the H handler does: every link starts, and is waited for, before the listing.
        ds.start_all();
        ds.started().await;
        let err = h_list(&reg, &H, &ds.begin(five_seconds()), true)
            .await
            .unwrap_err();
        assert_eq!(result::error_code(&err), Some(Code::MetadataChanged));
        assert_eq!(methods(&seen, "b tools/list"), 0, "the request ended at a");
        let (list, omitted) = h_list(&reg, &H, &ds.begin(five_seconds()), true)
            .await
            .unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["a__echo", "b__echo"]);
        assert_eq!(omitted, Omitted::default());
        assert_eq!(
            methods(&seen, "a tools/list"),
            2,
            "listed again on the same link"
        );
        assert_eq!(methods(&seen, "a initialize"), 1, "no restart");
    }
}

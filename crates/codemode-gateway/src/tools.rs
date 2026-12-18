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
use crate::settings::SERVER_ID;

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
            "Runs a reviewed fixed script over the allowed tools in a fresh isolated Worker; any other code is refused.",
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

fn allowed(registration: &Registration, principal: &Principal, tool_id: &str) -> bool {
    let target = Target::Tool(SERVER_ID.into(), tool_id.into());
    decide(registration, principal, &target) == Decision::Allow
}

/// Only a known tool with the reviewed wire schema can be projected. Ignore all
/// returned display metadata, including annotations. The sender never defines scope.
fn project(reg: &Registration, tool: &Tool) -> Option<Tool> {
    let (name, description, original, restricted) = match tool.name.as_ref() {
        "echo" => (
            "echo",
            "Returns the arguments as JSON text and as structuredContent.",
            json!({"type":"object"}),
            json!({"type":"object","properties":{"message":{"type":"string","enum":reg.echoes().collect::<Vec<_>>()}},"required":["message"],"additionalProperties":false}),
        ),
        "slow" => (
            "slow",
            "Answers after 7 seconds.",
            json!({"type":"object","additionalProperties":false}),
            json!({"type":"object","additionalProperties":false}),
        ),
        _ => return None,
    };
    if tool.output_schema.is_some() || original.as_object() != Some(tool.input_schema.as_ref()) {
        return None;
    }
    let Value::Object(schema) = restricted else {
        return None;
    };
    Some(Tool::new(name, description, schema))
}

/// synth's current tools that are allowed, following downstream pages (bounded by
/// the request's send cap). A denied server gives no tools and no downstream message.
async fn current_tools(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
) -> Result<Vec<Tool>, SendError> {
    let target = Target::Server(SERVER_ID.into());
    let mut tools = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = None;
    loop {
        let params = cursor.map(|c| PaginatedRequestParams::default().with_cursor(Some(c)));
        let page = match scope.list_tools(&target, params).await {
            Err(SendError::Denied) => return Ok(Vec::new()),
            page => page?,
        };
        if registration.v2() {
            for tool in page.tools {
                if !seen.insert(tool.name.to_string()) {
                    scope.invalidate();
                    return Err(SendError::MetadataChanged {
                        dispatched: true,
                        received: true,
                    });
                }
                if allowed(registration, principal, &tool.name) {
                    let Some(display) = project(registration, &tool) else {
                        scope.invalidate();
                        return Err(SendError::MetadataChanged {
                            dispatched: true,
                            received: true,
                        });
                    };
                    tools.push(display);
                }
            }
        } else {
            tools.extend(page.tools.into_iter().filter(|t| {
                allowed(registration, principal, &t.name) && seen.insert(t.name.to_string())
            }));
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    Ok(tools)
}

/// Whether the Host revision can express the definition: an object-rooted input schema, and for 2025-11-25 an
/// object-rooted output schema (rmcp would drop any other silently).
fn expressible(tool: &Tool, modern_host: bool) -> bool {
    let object_root = |s: &JsonObject| s.get("type").and_then(Value::as_str) == Some("object");
    object_root(&tool.input_schema)
        && (modern_host || tool.output_schema.as_deref().is_none_or(object_root))
}

/// H tools/list: allowed tools synth lists now, renamed, sanitized and without annotations, icons or `_meta`.
/// Returns the list and how many tools were left out as unexpressible.
pub async fn h_list(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    modern_host: bool,
) -> Result<(ListToolsResult, u64), ErrorData> {
    let tools = current_tools(registration, principal, scope)
        .await
        .map_err(|e| result::list_error(&e, modern_host))?;
    let mut left_out = 0;
    let mut listed = Vec::new();
    for t in tools {
        if !expressible(&t, modern_host) {
            left_out += 1;
            continue;
        }
        let name = format!("{SERVER_ID}{SEPARATOR}{}", t.name);
        let mut host = Tool::new_with_raw(
            name,
            t.description.map(|d| sanitize(&d).into()),
            t.input_schema,
        );
        host.title = t.title.map(|s| sanitize(&s));
        host.output_schema = t.output_schema;
        listed.push(host);
    }
    Ok((list_result(listed, modern_host), left_out))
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
    if !registration.allows_call(
        principal,
        &target,
        params.arguments.as_ref().unwrap_or(&Map::new()),
    ) {
        return Err(result::unknown_tool());
    }
    let mut call = CallToolRequestParams::new(tool_id.to_owned());
    call.arguments = params.arguments;
    result::present_call(scope.call_tool(&target, call).await, modern_host, id)
}

/// G tools/call of the two discovery tools (`run_code` is the server's, m2-run-code R9); any other name is an unknown
/// tool.
pub async fn g_call(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    params: CallToolRequestParams,
    modern_host: bool,
    id: &Value,
) -> Result<CallToolResult, ErrorData> {
    let name = params.name.as_ref();
    if ![SEARCH_TOOLS, GET_TOOL_DEFINITION].contains(&name) {
        return Err(result::unknown_tool());
    }
    let args = params.arguments.unwrap_or_default();
    Ok(discovery(registration, principal, scope, name, &args, modern_host, id).await)
}

/// One discovery operation as the Host gets it, shaped for the Host revision; the in-code path (m2-run-code R6) uses
/// the same result minus `resultType`. A result over the response cap carries `host_response_bytes` (R9).
pub async fn discovery(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    name: &str,
    args: &JsonObject,
    modern_host: bool,
    id: &Value,
) -> CallToolResult {
    let mut out = if !budget::input_fits(Some(args)) {
        result::gateway_result(Code::ResourceLimitExceeded, None)
    } else if name == SEARCH_TOOLS {
        search(registration, principal, scope, args).await
    } else {
        definition(registration, principal, scope, args).await
    };
    result::shape(&mut out, modern_host);
    let observed = result::wire_len(id, &out);
    if observed > RESPONSE_CAP {
        let observed = observed as u64;
        out = result::gateway_result(Code::ResourceLimitExceeded, None);
        result::set_limit(&mut out, result::HOST_RESPONSE_BYTES, observed);
        result::shape(&mut out, modern_host);
    }
    out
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

/// Application JSON: structuredContent and one text block holding the same JSON.
fn data_result(value: Value) -> CallToolResult {
    let mut r = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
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
    let tools = match current_tools(registration, principal, scope).await {
        Ok(tools) => tools,
        Err(e) => return result::discovery_error(&e, scope),
    };
    let mut hits: Vec<Hit> = tools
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
                name: t.name.into_owned(),
                title,
                description,
            })
        })
        .collect();
    hits.sort_by(|a, b| a.name.cmp(&b.name));
    match page(&hits, offset) {
        Some(out) => data_result(out),
        None => invalid(),
    }
}

/// A matched tool with its sanitized text; it becomes JSON only when its page is chosen.
struct Hit {
    name: String,
    title: Option<String>,
    description: String,
}

impl Hit {
    fn json(&self) -> Value {
        let mut item =
            json!({"server_id": SERVER_ID, "tool_id": self.name, "description": self.description});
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
    let tools = match current_tools(registration, principal, scope).await {
        Ok(tools) => tools,
        Err(e) => return result::discovery_error(&e, scope),
    };
    let Some(t) = tools.into_iter().find(|t| t.name == tool_id) else {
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
    data_result(def)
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
                    name: format!("t{i:02}"),
                    title: None,
                    description: format!("d{i}"),
                })
                .collect()
        };
        let item = |i: usize| json!({"server_id": SERVER_ID, "tool_id": format!("t{i:02}"), "description": format!("d{i}")});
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
            name: "a".into(),
            title: Some("T".into()),
            description: "d".into(),
        };
        assert_eq!(
            titled.json(),
            json!({"server_id": SERVER_ID, "tool_id": "a", "title": "T", "description": "d"})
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
}

//! R4: the G tool, discovery, the H Broker-direct list and call, text sanitizing, cache hints and the per-route
//! denial table. Every decision goes through `broker::decide`; every downstream message through [`RequestScope`].
//! Search and the H list read the Gateway's tool catalog (server-scale S5, S6); a definition is fetched live.

use std::collections::HashSet;
use std::sync::Arc;

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject,
    ListToolsResult, MetaObject, PaginatedRequestParams, ResultType, Tool,
};
use serde_json::{Map, Value, json};

use crate::broker::{Decision, Principal, Registration, Target, decide};
use crate::budget;
use crate::downstream::{RequestScope, SendError, View};
use crate::guard::RESPONSE_CAP;
use crate::record::Code;
use crate::result::{self, NOT_DISPATCHED};
use crate::settings::{Mode, Transport};

/// With [`GET_TOOL_DEFINITION`], the tool IDs of the reserved in-code route; G lists neither.
pub const SEARCH_TOOLS: &str = "search_tools";
pub const GET_TOOL_DEFINITION: &str = "get_tool_definition";
pub const RUN_CODE: &str = "run_code";
/// H tool names are `<server_id>__<tool_id>`.
pub const SEPARATOR: &str = "__";
pub const PAGE: usize = 20;
/// An empty query has no word, like one of whitespace only (fewer-retries S2).
pub const QUERY_CHARS: std::ops::RangeInclusive<usize> = 0..=256;
/// fewer-retries S3: the message of a refused `tools.search`.
pub const SEARCH_USAGE: &str = "Use tools.search(query) with one string of at most 256 characters; a second argument may only be a next_cursor it returned.";
/// fewer-retries S3: the hint of a search with words that returns no item.
pub const NO_HIT_HINT: &str =
    "No tool has every word of the query: search fewer or other words, or '' for every tool.";
/// search-partial-match S2: the hint of a partial answer.
pub const PARTIAL_HINT: &str =
    "No tool has every word of the query; these tools have the most of its words.";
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

/// The first line of the G server instructions; one line, since Codex shows only a first line of at most 250
/// characters.
const INSTRUCTIONS: &str = "Use run_code when a task needs data or actions of the MCP servers the user registered, even if none is named: in its JavaScript, tools.search, tools.describe and tools.call find and call their tools. Not for work that needs no such server.";

/// The server instructions of this start, G only. Only the user's server IDs go in: text from a server is untrusted
/// and the instructions are a trusted place.
pub fn instructions(registration: &Registration, principal: &Principal) -> Option<String> {
    if principal.mode != Mode::G {
        return None;
    }
    let ids: Vec<&str> = registration
        .registry()
        .servers()
        .iter()
        .map(|s| s.id.as_str())
        .filter(|&id| {
            decide(registration, principal, &Target::Server(id.into())) == Decision::Allow
        })
        .collect();
    Some(if ids.is_empty() {
        INSTRUCTIONS.to_owned()
    } else {
        format!(
            "{INSTRUCTIONS}\nRegistered servers (server_id): {}",
            ids.join(", ")
        )
    })
}

fn object(v: Value) -> Arc<JsonObject> {
    match v {
        Value::Object(map) => Arc::new(map),
        _ => Arc::default(),
    }
}

/// The G tool.
pub fn g_tools() -> Vec<Tool> {
    let schema = json!({"type": "object", "properties": {"code": {"type": "string"},
        "timeout_seconds": {"type": "integer", "maximum": MAX_TIMEOUT_SECONDS, "default": DEFAULT_TIMEOUT_SECONDS}},
        "required": ["code"], "additionalProperties": false});
    // Claude Code otherwise defers an MCP tool behind a search request.
    let mut meta = MetaObject::new();
    meta.insert("anthropic/alwaysLoad".into(), json!(true));
    let description = "Runs JavaScript over the registered MCP servers' tools; returns the last expression (no top-level return). await tools.call(server_id, tool_id, args) gives {content, structuredContent, isError}; isError is not thrown. await tools.search('word') gives {structuredContent: {items}}. Each run costs a model turn, so do the whole task in as few runs as you can. When the task names the server and tool, call it without searching first. At most 128 calls a run: they run in parallel, or await them one after another in the same run when order matters. Return your answer and a short sample, not all data, in the same run. Await ordered calls in one script and stop on isError or rejection.";
    vec![Tool::new(RUN_CODE, description, object(schema)).with_meta(meta)]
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
pub(crate) fn projectable(tool: &Tool, http: bool) -> bool {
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

/// One server's part of a discovery from the catalog: its tools, or its reason for having no `ready` entry (`None`:
/// pending, else the entry's code).
type Part<'r> = (&'r str, Result<Vec<Tool>, Option<&'static str>>);

/// The tools of every effective server from the catalog, in ID order (server-scale S6); nothing is sent. A server
/// whose `allow` is `[]` is skipped without a message. A `ready` entry gives its allowed tools, projected when they
/// were stored (S8; the ones left out then count in `omitted`); a server without one is left out under its reason,
/// recorded in `omitted` as that code (`ServerUnavailable` while pending).
fn catalogued<'r>(
    registration: &'r Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    omitted: &mut Omitted,
) -> Vec<Part<'r>> {
    let mut parts = Vec::new();
    for server in registration.registry().servers() {
        let id = server.id.as_str();
        if decide(registration, principal, &Target::Server(id.into())) != Decision::Allow {
            continue;
        }
        let part = match scope.view(id) {
            View::Ready(listed, left_out) => {
                omitted.tools += left_out;
                Ok(listed
                    .iter()
                    .filter(|t| allowed(registration, principal, id, &t.name))
                    .cloned()
                    .collect())
            }
            View::Pending => {
                omitted.servers.push(Code::ServerUnavailable);
                Err(None)
            }
            View::Failed(code) => {
                omitted
                    .servers
                    .push(Code::from_name(code).unwrap_or(Code::ServerUnavailable));
                Err(Some(code))
            }
        };
        parts.push((id, part));
    }
    parts
}

/// Whether the Host revision can express the definition: an object-rooted input schema, and for 2025-11-25 an
/// object-rooted output schema (rmcp would drop any other silently).
pub(crate) fn expressible(tool: &Tool, modern_host: bool) -> bool {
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

/// H tools/list: the allowed tools of the catalog's `ready` entries, in ID order (server-scale S6), renamed, sanitized
/// and without annotations, icons or `_meta`. Returns the list and what it left out: tools that cannot be projected or
/// that the Host revision cannot express, and each server without a `ready` entry.
pub async fn h_list(
    registration: &Registration,
    principal: &Principal,
    scope: &RequestScope<'_>,
    modern_host: bool,
) -> Result<(ListToolsResult, Omitted), ErrorData> {
    let mut omitted = Omitted::default();
    let parts = catalogued(registration, principal, scope, &mut omitted);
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

/// One discovery operation as a run's `tools.search` or `tools.describe` gets it, once the caller has taken off
/// `resultType`. A result over the response cap carries `host_response_bytes` (R9). Returned with what the lookup
/// left out (S8).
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

/// A refused search also says how to call it, in one text block of the same JSON, as a search reply has
/// (fewer-retries S3).
fn search_refused() -> CallToolResult {
    let mut out = invalid();
    if let Some(value) = &mut out.structured_content {
        value["codemode"]["message"] = json!(SEARCH_USAGE);
        out.content = vec![ContentBlock::text(value.to_string())];
    }
    out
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
    omitted: &mut Omitted,
) -> CallToolResult {
    let Some(f) = fields(args, &["query"], &["cursor"]) else {
        return search_refused();
    };
    let query = match f[0].and_then(Value::as_str) {
        Some(q) if QUERY_CHARS.contains(&q.chars().count()) => q.to_lowercase(),
        _ => return search_refused(),
    };
    let Some(offset) = parse_cursor(f[1]) else {
        return search_refused();
    };
    // Distinct, so that a repeated word cannot outweigh another (search-partial-match S1).
    let words: HashSet<&str> = query.split_whitespace().collect();
    let parts = catalogued(registration, principal, scope, omitted);
    // Each tool with a word of the query (every tool when it has none) and how many, by server ID, then by tool_id
    // within a server; a server without a `ready` entry is named in `incomplete`, in ID order (server-scale S6).
    let mut counted: Vec<(usize, Hit)> = Vec::new();
    let mut incomplete = Map::new();
    for (server_id, tools) in parts {
        let tools = match tools {
            Ok(tools) => tools,
            Err(reason) => {
                let why = match reason {
                    None => "pending".to_owned(),
                    Some(code) => format!("unavailable: {code}"),
                };
                incomplete.insert(server_id.to_owned(), why.into());
                continue;
            }
        };
        let mut matched: Vec<(usize, Hit)> = tools
            .into_iter()
            .filter_map(|t| {
                let title = t.title.as_deref().map(sanitize);
                let description = sanitize(t.description.as_deref().unwrap_or_default());
                let fields: Vec<String> = [
                    Some(server_id),
                    Some(t.name.as_ref()),
                    title.as_deref(),
                    Some(description.as_str()),
                ]
                .into_iter()
                .flatten()
                .map(str::to_lowercase)
                .collect();
                // A word counts when some field holds it, in any order.
                let count = words
                    .iter()
                    .filter(|word| fields.iter().any(|field| field.contains(*word)))
                    .count();
                if count == 0 && !words.is_empty() {
                    return None;
                }
                let hit = Hit {
                    server_id: server_id.to_owned(),
                    name: t.name.into_owned(),
                    title,
                    description,
                    input_schema: t.input_schema,
                    output_schema: t.output_schema,
                };
                Some((count, hit))
            })
            .collect();
        matched.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        counted.append(&mut matched);
    }
    // With no full match, the tools with the most words answer when they fit one page (search-partial-match S1), but
    // not while a server is missing: it may hold the full match (S3).
    let most = counted.iter().map(|(count, _)| *count).max().unwrap_or(0);
    let tied = counted.iter().filter(|(count, _)| *count == most).count();
    let partial = incomplete.is_empty() && most < words.len() && (1..=PAGE).contains(&tied);
    let wanted = if partial { most } else { words.len() };
    let hits: Vec<Hit> = counted
        .into_iter()
        .filter(|(count, _)| *count == wanted)
        .map(|(_, hit)| hit)
        .collect();
    match page(&hits, offset) {
        Some(mut out) => {
            if !incomplete.is_empty() {
                // A server left out may hold the tool, so no hint.
                out["incomplete"] = incomplete.into();
            } else if partial {
                out["hint"] = json!(PARTIAL_HINT);
            } else if hits.is_empty() && !words.is_empty() {
                out["hint"] = json!(NO_HIT_HINT);
            }
            data_result(out)
        }
        None => search_refused(),
    }
}

/// A matched tool with its sanitized text; it becomes JSON only when its page is chosen.
struct Hit {
    server_id: String,
    name: String,
    title: Option<String>,
    description: String,
    input_schema: Arc<JsonObject>,
    output_schema: Option<Arc<JsonObject>>,
}

impl Hit {
    fn json(&self) -> Value {
        let output = self.output_schema.as_ref().map(|s| json!(s));
        let ts = crate::ts::search_form(&json!(self.input_schema), output.as_ref());
        let mut item = json!({"server_id": self.server_id, "tool_id": self.name, "description": self.description, "ts": ts});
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
    data_result(def)
}

/// long-parallel-runs S6: the run time of a call in seconds, when not asked for and at most.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
pub const MAX_TIMEOUT_SECONDS: u64 = 3600;

/// The checked arguments of one `run_code` call.
#[derive(Debug)]
pub struct RunArgs {
    pub code: String,
    pub input: Option<Value>,
    pub timeout_seconds: u64,
}

/// A run of `code` with no input and the default time.
impl From<&str> for RunArgs {
    fn from(code: &str) -> Self {
        Self {
            code: code.to_owned(),
            input: None,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
        }
    }
}

/// `run_code` arguments (m2-run-code R9): `code` a string, optional `input` and optional `timeout_seconds`; None is
/// `InvalidRequest`.
pub fn run_code_args(args: &JsonObject) -> Option<RunArgs> {
    let f = fields(args, &["code"], &["input", "timeout_seconds"])?;
    let code = f[0]?.as_str()?.to_owned();
    let timeout_seconds = match f[2] {
        None => DEFAULT_TIMEOUT_SECONDS,
        Some(t) => t
            .as_u64()
            .filter(|t| (1..=MAX_TIMEOUT_SECONDS).contains(t))?,
    };
    Some(RunArgs {
        code,
        input: f[1].cloned(),
        timeout_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// short-tool-text S1: the fixed first line, as the spec writes it.
    const FIRST_LINE: &str = "Use run_code when a task needs data or actions of the MCP servers the user registered, even if none is named: in its JavaScript, tools.search, tools.describe and tools.call find and call their tools. Not for work that needs no such server.";
    const G: Principal = Principal { mode: Mode::G };

    /// server-instructions S1, S2: the IDs in ID order; the first line alone with no server; none in H.
    #[test]
    fn instructions_are_the_spec_text() {
        let eight = Registration::listed(&[
            ("s8", &["echo"]),
            ("s2", &["echo"]),
            ("s3", &["echo"]),
            ("s4", &["echo"]),
            ("s5", &["echo"]),
            ("s6", &["echo"]),
            ("s7", &["echo"]),
            ("s1", &["echo"]),
        ]);
        let text = instructions(&eight, &G).unwrap();
        assert_eq!(
            text,
            format!("{FIRST_LINE}\nRegistered servers (server_id): s1, s2, s3, s4, s5, s6, s7, s8")
        );
        assert_eq!(text.len(), 302);
        for none in [
            Registration::default(),
            Registration::listed(&[("off", &[])]),
        ] {
            assert_eq!(instructions(&none, &G).as_deref(), Some(FIRST_LINE));
        }
        assert_eq!(instructions(&eight, &H), None);
    }

    /// server-instructions S2: a server with `allow: []` is left out, one with an unresolved reference stays.
    #[test]
    fn instructions_name_what_search_could_name() {
        let entry =
            |id: &str, allow: Option<std::collections::BTreeSet<String>>, unresolved| ServerEntry {
                id: id.to_owned(),
                transport: Transport::Stdio {
                    command: id.to_owned(),
                    args: Vec::new(),
                    env: Vec::new(),
                },
                allow,
                unresolved,
                keep_alive: false,
                parallel: true,
            };
        let registration = Registration::from(Registry::new(vec![
            entry("closed", Some(Default::default()), false),
            entry("open", None, false),
            entry("unset", None, true),
        ]));
        assert_eq!(
            instructions(&registration, &G).unwrap(),
            format!("{FIRST_LINE}\nRegistered servers (server_id): open, unset")
        );
    }

    /// server-instructions S4: the settings limits keep the whole text short enough with every ID.
    #[test]
    fn instructions_keep_every_id_at_the_limits() {
        let ids: Vec<String> = (0..64).map(|n| format!("{n:0>32}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let text = instructions(&registered(&ids, &[]), &G).unwrap();
        assert!(text.len() <= 2446, "{}", text.len());
        assert!(ids.iter().all(|id| text.contains(id)));
        let first = text.lines().next().unwrap();
        assert_eq!((first, first.len()), (FIRST_LINE, 239));
    }

    /// short-tool-text S1: the model-facing text and schema of `run_code` are the spec's, exactly; the first line
    /// names it, and neither text holds a benchmark task word.
    #[test]
    fn run_code_description_is_the_spec_text() {
        let run = g_tools().into_iter().find(|t| t.name == RUN_CODE).unwrap();
        let description = run.description.as_deref().unwrap();
        assert_eq!(
            description,
            "Runs JavaScript over the registered MCP servers' tools; returns the last expression (no top-level return). await tools.call(server_id, tool_id, args) gives {content, structuredContent, isError}; isError is not thrown. await tools.search('word') gives {structuredContent: {items}}. Each run costs a model turn, so do the whole task in as few runs as you can. When the task names the server and tool, call it without searching first. At most 128 calls a run: they run in parallel, or await them one after another in the same run when order matters. Return your answer and a short sample, not all data, in the same run. Await ordered calls in one script and stop on isError or rejection."
        );
        assert_eq!(description.len(), 684);
        assert_eq!(
            json!(run.input_schema),
            json!({"type": "object", "properties": {"code": {"type": "string"},
                "timeout_seconds": {"type": "integer", "maximum": 3600, "default": 120}},
                "required": ["code"], "additionalProperties": false})
        );
        assert!(FIRST_LINE.contains(RUN_CODE));
        for model_facing in [FIRST_LINE, description] {
            let lower = model_facing.to_lowercase();
            for word in [
                "dataset", "page", "record", "amount", "category", "sum", "integer", "reply",
            ] {
                assert!(!lower.contains(word), "{word}: {model_facing}");
            }
        }
    }

    /// long-parallel-runs S6: `timeout_seconds` is an integer 1 to 3600, 120 when absent.
    #[test]
    fn run_code_time_is_bounded() {
        let time = |args: Value| {
            let args = args.as_object().expect("an object").clone();
            run_code_args(&args).map(|a| a.timeout_seconds)
        };
        assert_eq!(time(json!({"code": "1"})), Some(120));
        for ok in [1, 120, 3600] {
            assert_eq!(
                time(json!({"code": "1", "timeout_seconds": ok})),
                Some(ok),
                "{ok}"
            );
        }
        for bad in [
            json!(0),
            json!(3601),
            json!(-1),
            json!(1.5),
            json!(120.0),
            json!("120"),
            json!(null),
        ] {
            let args = json!({"code": "1", "timeout_seconds": bad});
            assert_eq!(time(args), None, "{bad}");
        }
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
                    input_schema: object(json!({"type": "object"})),
                    output_schema: None,
                })
                .collect()
        };
        let item = |i: usize| {
            json!({"server_id": "synth", "tool_id": format!("t{i:02}"), "description": format!("d{i}"),
                "ts": "type Input = {};"})
        };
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
            input_schema: object(json!({"type": "object"})),
            output_schema: None,
        };
        assert_eq!(
            titled.json(),
            json!({"server_id": "synth", "tool_id": "a", "title": "T", "description": "d", "ts": "type Input = {};"})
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
    fn g_lists_run_code_only() {
        let listed = g_tools();
        let names: Vec<_> = listed.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, [RUN_CODE]);
        assert_eq!(
            json!(listed[0])["_meta"],
            json!({"anthropic/alwaysLoad": true})
        );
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

    use crate::downstream::View;
    use crate::downstream::{Downstream, Launch, Pipes};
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
                        if server != "loud"
                            && let Some(gate) = &gate
                        {
                            gate.notified().await;
                        }
                        let mut out = vec![reply(json!({"protocolVersion": "2025-11-25",
                            "capabilities": {"tools": {}}, "serverInfo": {"name": "scripted", "version": "1"}}))];
                        // `chatty` announces a tools change right after every start.
                        if server == "chatty" {
                            out.push(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
                        }
                        out
                    }
                    "tools/list" => {
                        if let Some(gate) = &list_gate {
                            gate.notified().await;
                        }
                        listed += 1;
                        let out = lists(listed - 1, &id);
                        // `loud` answers its first list, then, once `gate` is released, sends a 600 KiB notification.
                        if server == "loud" && listed == 1 {
                            for v in out {
                                let _ = w.write_all(format!("{v}\n").as_bytes()).await;
                            }
                            if let Some(gate) = &gate {
                                gate.notified().await;
                            }
                            vec![json!({"jsonrpc": "2.0", "method": "notifications/message",
                                "params": {"level": "info", "data": "n".repeat(600 << 10)}})]
                        } else {
                            out
                        }
                    }
                    // `vanish` closes the connection instead of answering; `announce` answers, then changes its tools.
                    "tools/call" if m["params"]["name"] == "vanish" => vec![Value::Null],
                    "tools/call" if m["params"]["name"] == "announce" => vec![
                        reply(json!({"content": []})),
                        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
                    ],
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
                    parallel: true,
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
        json!({"server_id": server, "tool_id": tool, "description": format!("{tool} tool"), "ts": "type Input = {};"})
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
                    parallel: true,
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

    async fn call_on(
        scope: &RequestScope<'_>,
        id: &str,
        tool: &str,
    ) -> Result<CallToolResponse, SendError> {
        scope
            .call_tool(
                &Target::Tool(id.to_owned(), tool.to_owned()),
                CallToolRequestParams::new(tool.to_owned()),
            )
            .await
    }

    fn says_restarted(out: Result<CallToolResponse, SendError>) -> bool {
        match out {
            Ok(CallToolResponse::Complete(r)) => r
                .meta
                .is_some_and(|m| m.get(crate::result::RESTARTED_KEY) == Some(&json!(true))),
            other => panic!("a complete result: {other:?}"),
        }
    }

    /// server-scale S5, S6: a tools change seen with no request on the link replaces a prepared listing built from the
    /// entry before its first byte, and reaches the catalog at once: the entry drops and is listed again by a sweep the
    /// change itself started, so the published set moves without anyone looking.
    #[tokio::test(start_paused = true)]
    async fn a_tools_change_reaches_the_catalog_and_a_prepared_listing_at_once() {
        let reg = live_registry(1, 1);
        let seen = Seen::default();
        let ds = Arc::new(scripted(&reg, echo_lists, |_: &str| None, &seen));
        ds.sweep().await;
        let listing = ds.begin(five_seconds());
        let (list, _) = h_list(&reg, &H, &listing, false).await.unwrap();
        assert_eq!(list.tools.len(), 1);
        let binding = listing.binding();
        assert_eq!(listing.owner().trip_for(&binding), None);
        ds.spawn_collector();
        for _ in 0..10 {
            sleep(Duration::from_millis(1)).await;
        }
        let before = *ds.changes().borrow();
        let _ = call_on(&ds.begin(five_seconds()), "s00", "announce").await;
        for _ in 0..10 {
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            listing.owner().trip_for(&binding),
            Some(crate::guard::Trip::MetadataChanged)
        );
        assert!(
            *ds.changes().borrow() > before,
            "the entry dropped by itself"
        );
        assert_eq!(methods(&seen, "s00 tools/list"), 2, "and was listed again");
        assert!(matches!(ds.view("s00"), View::Ready(..)));
    }

    /// server-scale S5: a tools change on a later connection of the server invalidates an entry listed on an earlier
    /// one: the count belongs to the server, not to one connection.
    #[tokio::test(start_paused = true)]
    async fn a_tools_change_on_a_later_connection_invalidates_the_entry() {
        let reg = live_registry(1, 1);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        ds.sweep().await;
        let listing = ds.begin(five_seconds());
        h_list(&reg, &H, &listing, false).await.unwrap();
        let binding = listing.binding();
        let _ = call_on(&ds.begin(five_seconds()), "s00", "vanish").await;
        let scope = ds.begin(five_seconds());
        call_on(&scope, "s00", "echo").await.unwrap();
        assert_eq!(methods(&seen, "s00 initialize"), 2, "a second connection");
        let _ = call_on(&scope, "s00", "announce").await;
        drop(scope);
        assert_eq!(
            listing.owner().trip_for(&binding),
            Some(crate::guard::Trip::MetadataChanged)
        );
        assert!(matches!(ds.view("s00"), View::Pending));
    }

    /// server-scale S5: a link the first H list started ahead and left still starting is stopped when it opens, never
    /// left live after the list.
    #[tokio::test(start_paused = true)]
    async fn a_start_left_running_by_the_first_list_stops_when_it_opens() {
        let reg = live_registry(1, 0);
        let seen = Seen::default();
        let held = Arc::new(Notify::new());
        let ds = scripted(
            &reg,
            echo_lists,
            {
                let held = held.clone();
                move |_: &str| Some(held.clone())
            },
            &seen,
        );
        let scope = ds.begin(forty_seconds());
        scope
            .collect_first(Instant::now() + Duration::from_secs(1))
            .await;
        assert_eq!(ds.live(), 1, "still starting");
        held.notify_one();
        for _ in 0..10 {
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(methods(&seen, "s00 initialize"), 1);
        assert!(!scope.open("s00"));
        assert_eq!(ds.live(), 0);
    }

    /// server-scale S6: the first H list stops collecting at its end even inside a step that has no reply, and the
    /// link it started ahead and never reached is stopped.
    #[tokio::test(start_paused = true)]
    async fn the_first_list_ends_its_collection_on_time() {
        let reg = live_registry(2, 0);
        let seen = Seen::default();
        let held = Arc::new(Notify::new());
        let ds = Downstream::new(
            reg.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new({
                let seen = seen.clone();
                move |id: &str| {
                    let list_gate = (id == "s00").then(|| held.clone());
                    peer(id, echo_lists(id), None, list_gate, seen.clone())
                }
            })),
        );
        let scope = ds.begin(forty_seconds());
        let begun = Instant::now();
        scope
            .collect_first(begun + crate::downstream::FIRST_LIST)
            .await;
        let took = Instant::now() - begun;
        assert!(
            took < crate::downstream::FIRST_LIST + Duration::from_secs(1),
            "{took:?}"
        );
        assert!(matches!(ds.view("s00"), View::Failed("Timeout")));
        assert!(!scope.open("s01"), "the link started ahead was cleaned up");
    }

    /// server-scale S2, S3 (acceptance 2): a stopped link whose exit is not yet observed keeps its place: the start that
    /// stopped it stops no second link meanwhile, and starts once the exit is seen.
    #[tokio::test(start_paused = true)]
    async fn an_unobserved_exit_keeps_its_place_and_no_second_link_is_stopped() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        {
            let scope = ds.begin(forty_seconds());
            for i in 0..8 {
                echo(&scope, &format!("s{i:02}")).await.unwrap();
            }
        }
        tokio::time::advance(EVICT_GRACE).await;
        ds.hold_exit("s00", true);
        let scope = ds.begin(forty_seconds());
        let check = async {
            sleep(Duration::from_secs(1)).await;
            let others = (1..8).all(|i| scope.open(&format!("s{i:02}")));
            let live = ds.live();
            ds.hold_exit("s00", false);
            (others, live)
        };
        let (out, (others, live)) = tokio::join!(echo(&scope, "s08"), check);
        out.unwrap();
        assert!(others, "no second link was stopped");
        assert_eq!(live, LIVE_LINKS, "the stopped link still held its place");
        assert!(!scope.open("s00") && scope.open("s08"));
    }

    /// server-scale S3: a start that waits for a place stops a link the moment its grace ends, instead of refusing.
    #[tokio::test(start_paused = true)]
    async fn a_waiting_start_takes_a_link_whose_grace_ends() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        {
            let scope = ds.begin(forty_seconds());
            for i in 0..8 {
                echo(&scope, &format!("s{i:02}")).await.unwrap();
            }
        }
        tokio::time::advance(EVICT_GRACE - Duration::from_secs(1)).await;
        let scope = ds.begin(forty_seconds());
        let begun = Instant::now();
        echo(&scope, "s08").await.unwrap();
        let waited = Instant::now() - begun;
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        assert!(!scope.open("s00"));
        assert!(ds.live() <= LIVE_LINKS);
    }

    /// server-scale S3, S5: the third exit the Gateway did not request closes the link for the process at once: a
    /// sweep it starts itself drops the entry to `ServerUnavailable`, before anyone looks.
    #[tokio::test(start_paused = true)]
    async fn exits_that_spend_the_starts_close_the_entry_at_once() {
        let reg = live_registry(1, 1);
        let seen = Seen::default();
        let ds = Arc::new(scripted(&reg, echo_lists, |_: &str| None, &seen));
        ds.sweep().await;
        ds.spawn_collector();
        for _ in 0..10 {
            sleep(Duration::from_millis(1)).await;
        }
        let before = *ds.changes().borrow();
        for _ in 0..MAX_STARTS {
            let lost = call_on(&ds.begin(five_seconds()), "s00", "vanish").await;
            assert!(lost.is_err(), "{lost:?}");
        }
        for _ in 0..10 {
            sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(*ds.changes().borrow(), before + 1, "dropped by itself");
        assert!(matches!(ds.view("s00"), View::Failed("ServerUnavailable")));
    }

    /// server-scale S5: a tools change a collection step already sees asks for no further sweep: a server that
    /// announces a change on every start and then fails its listing is not collected again and again.
    #[tokio::test(start_paused = true)]
    async fn a_change_the_step_sees_starts_no_further_sweep() {
        let reg = registered(&["chatty"], &[]);
        let seen = Seen::default();
        let ds = Arc::new(scripted(
            &reg,
            |_: &str| -> Lists {
                Arc::new(|_: usize, id: &Value| {
                    vec![json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32603, "message": "no listing"}})]
                })
            },
            |_: &str| None,
            &seen,
        ));
        ds.spawn_collector();
        for _ in 0..100 {
            sleep(Duration::from_millis(10)).await;
        }
        let lists = methods(&seen, "chatty tools/list");
        assert!((1..=2).contains(&lists), "{lists}");
        sleep(Duration::from_secs(5)).await;
        assert_eq!(
            methods(&seen, "chatty tools/list"),
            lists,
            "no further sweep"
        );
    }

    /// server-scale S5: a server closed for the process cannot keep another server's seen changes collecting.
    #[tokio::test(start_paused = true)]
    async fn a_closed_server_leaves_no_uncovered_change() {
        let reg = live_registry(1, 1);
        let seen = Seen::default();
        let ds = Arc::new(scripted(&reg, echo_lists, |_: &str| None, &seen));
        ds.sweep().await;
        let scope = ds.begin(five_seconds());
        let _ = call_on(&scope, "s00", "announce").await;
        assert!(ds.uncovered("s00"), "a change after the listing");
        for _ in 0..MAX_STARTS {
            let lost = call_on(&ds.begin(five_seconds()), "s00", "vanish").await;
            assert!(lost.is_err(), "{lost:?}");
        }
        assert!(!ds.uncovered("s00"), "closed for the process");
    }

    /// server-scale S5: a first H list cancelled after a server's change was taken over by its pending step leaves
    /// that change to a sweep.
    #[tokio::test(start_paused = true)]
    async fn a_cancelled_first_list_leaves_a_taken_change_to_a_sweep() {
        let reg = registered(&["blocked", "chatty"], &[]);
        let seen = Seen::default();
        let gate = Arc::new(Notify::new());
        let ds = Downstream::new(
            reg.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new({
                let seen = seen.clone();
                move |id: &str| {
                    let list_gate = (id == "blocked").then(|| gate.clone());
                    peer(id, echo_lists(id), None, list_gate, seen.clone())
                }
            })),
        );
        let scope = ds.begin(forty_seconds());
        let first = scope.collect_first(Instant::now() + crate::downstream::FIRST_LIST);
        tokio::select! {
            () = first => panic!("the held listing ended"),
            () = async {
                while !(scope.open("chatty") && ds.changes_seen("chatty") > 0) {
                    sleep(Duration::from_millis(1)).await;
                }
            } => {}
        }
        assert!(ds.uncovered("chatty"), "cancelled before its listing");
        assert!(ds.sweep_asked().await, "a sweep was asked for");
    }

    /// h-first-list S1, S5: with 64 servers and a cold catalog the session's first H list holds every server.
    #[tokio::test(start_paused = true)]
    async fn the_first_h_list_holds_64_servers() {
        let reg = live_registry(64, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let scope = ds.begin(forty_seconds());
        scope
            .collect_first(Instant::now() + crate::downstream::FIRST_LIST)
            .await;
        let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
        let servers: std::collections::HashSet<&str> = list
            .tools
            .iter()
            .map(|t| t.name.split_once(SEPARATOR).unwrap().0)
            .collect();
        assert_eq!((servers.len(), omitted.servers.len()), (64, 0));
        assert_eq!(ds.live(), 0, "every link the list started was stopped");
    }

    /// h-first-list S1: a step over its own sends fails its own entry; the list goes on and its budget is untouched.
    #[tokio::test(start_paused = true)]
    async fn a_first_list_step_over_its_sends_fails_alone() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |id: &str| -> Lists {
                let pages = if id == "a" { 9 } else { 1 };
                Arc::new(move |n: usize, rid: &Value| {
                    let next = (n % pages + 1 < pages).then(|| format!("p{}", n % pages + 1));
                    listed(rid, json!([plain(&format!("t{n}"))]), next.as_deref())
                })
            },
            |_: &str| None,
            &seen,
        );
        let scope = ds.begin(forty_seconds());
        scope
            .collect_first(Instant::now() + crate::downstream::FIRST_LIST)
            .await;
        assert!(matches!(
            ds.view("a"),
            View::Failed("ResourceLimitExceeded")
        ));
        assert!(matches!(ds.view("b"), View::Ready(..)));
        assert_eq!(methods(&seen, "a tools/list"), 8);
        assert!(!scope.owner().tripped() && scope.sent() == 0);
    }

    /// h-first-list S1: the list's authority bounds its steps: once the list has ended, no step sends again.
    #[tokio::test(start_paused = true)]
    async fn the_first_list_steps_stop_with_their_list() {
        let reg = registered(&["blocked", "next"], &[]);
        let seen = Seen::default();
        let held = Arc::new(Notify::new());
        let ds = Downstream::new(
            reg.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new({
                let seen = seen.clone();
                let held = held.clone();
                move |id: &str| {
                    let list_gate = (id == "blocked").then(|| held.clone());
                    peer(id, echo_lists(id), None, list_gate, seen.clone())
                }
            })),
        );
        let scope = ds.begin(forty_seconds());
        let stop = async {
            sleep(Duration::from_secs(1)).await;
            scope.owner().end();
            held.notify_one();
        };
        tokio::join!(
            scope.collect_first(Instant::now() + crate::downstream::FIRST_LIST),
            stop
        );
        assert_eq!(
            methods(&seen, "next tools/list"),
            0,
            "no step after the list ended"
        );
        assert!(!matches!(ds.view("blocked"), View::Ready(..)));
    }

    /// h-first-list S1, S2: a step waiting for a place starts nothing once its list has lost its authority, even when
    /// a place frees later (here: grace ends).
    #[tokio::test(start_paused = true)]
    async fn a_waiting_first_list_step_starts_nothing_after_its_list_ended() {
        let reg = live_registry(9, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        {
            let calls = ds.begin(forty_seconds());
            for i in 0..8 {
                echo(&calls, &format!("s{i:02}")).await.unwrap();
            }
        }
        // The places' grace ends 5 s into the step's capacity wait, after the list ended at 2 s.
        sleep(EVICT_GRACE - Duration::from_secs(5)).await;
        let scope = ds.begin(forty_seconds());
        let stop = async {
            sleep(Duration::from_secs(2)).await;
            scope.owner().end();
            sleep(CAPACITY_WAIT).await;
        };
        tokio::join!(
            scope.collect_first(Instant::now() + crate::downstream::FIRST_LIST),
            stop
        );
        assert!(!scope.open("s08"), "no start after the list ended");
        assert!(
            (0..8).all(|i| scope.open(&format!("s{i:02}"))),
            "no link stopped"
        );
    }

    /// h-first-list S2, S5: with every live place held by `keepAlive` links, the first list waits for a place within
    /// its bound only, and leaves the rest `Busy` or `pending`.
    #[tokio::test(start_paused = true)]
    async fn a_first_list_with_every_place_kept_ends_on_time() {
        let reg = live_registry(12, 8);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let scope = ds.begin(forty_seconds());
        let begun = Instant::now();
        scope
            .collect_first(begun + crate::downstream::FIRST_LIST)
            .await;
        assert!(Instant::now() - begun <= crate::downstream::FIRST_LIST + Duration::from_secs(1));
        assert_eq!(ds.live(), LIVE_LINKS);
        assert!(matches!(ds.view("s08"), View::Failed("Busy")));
        for i in 9..12 {
            let view = ds.view(&format!("s{i:02}"));
            assert!(
                matches!(view, View::Failed("Busy") | View::Pending),
                "s{i:02}"
            );
        }
    }

    /// h-first-list S3: a link a background step opened is cleaned up by the first list that lists it, and the
    /// background sweep does not list it again.
    #[tokio::test(start_paused = true)]
    async fn the_first_list_cleans_up_a_link_a_sweep_opened() {
        let reg = live_registry(2, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        ds.open_for_collection("s00");
        let scope = ds.begin(forty_seconds());
        scope
            .collect_first(Instant::now() + crate::downstream::FIRST_LIST)
            .await;
        assert!(matches!(ds.view("s00"), View::Ready(..)));
        assert!(!scope.open("s00"), "cleaned up by the list");
        drop(scope);
        ds.sweep().await;
        assert_eq!(methods(&seen, "s00 tools/list"), 1, "listed once");
    }

    /// h-first-list S1, S5: an earlier step's open link never charges a later step: `loud` (keepAlive) sends 600 KiB
    /// during `m`'s step, which receives a 600 KiB listing and is `ready`.
    #[tokio::test(start_paused = true)]
    async fn an_earlier_step_link_never_charges_a_later_step() {
        let mut reg = registered(&["loud", "m"], &[]);
        reg = Registration::from(Registry::new(
            reg.registry()
                .servers()
                .iter()
                .cloned()
                .map(|mut s| {
                    s.keep_alive = s.id == "loud";
                    s
                })
                .collect(),
        ));
        let seen = Seen::default();
        let loud = Arc::new(Notify::new());
        let held = Arc::new(Notify::new());
        let ds = Downstream::new(
            reg.clone(),
            H,
            Arc::new(FakeJob(Ok(()))),
            Launch::Pipes(Box::new({
                let seen = seen.clone();
                let (loud, held) = (loud.clone(), held.clone());
                move |id: &str| {
                    if id == "loud" {
                        peer(id, echo_lists(id), Some(loud.clone()), None, seen.clone())
                    } else {
                        let big: Lists = Arc::new(|_: usize, rid: &Value| {
                            listed(
                                rid,
                                json!([{"name": "big", "description": "d".repeat(600 << 10),
                                    "inputSchema": {"type": "object"}}]),
                                None,
                            )
                        });
                        peer(id, big, None, Some(held.clone()), seen.clone())
                    }
                }
            })),
        );
        let scope = ds.begin(forty_seconds());
        let drive = async {
            sleep(Duration::from_secs(1)).await;
            loud.notify_one();
            sleep(Duration::from_secs(1)).await;
            held.notify_one();
        };
        tokio::join!(
            scope.collect_first(Instant::now() + crate::downstream::FIRST_LIST),
            drive
        );
        assert!(matches!(ds.view("m"), View::Ready(..)));
    }

    /// server-scale S6: an entry with nothing a Host list could hold changes nothing published.
    #[tokio::test(start_paused = true)]
    async fn an_entry_with_nothing_to_publish_changes_nothing() {
        let reg = live_registry(1, 0);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |_: &str| -> Lists { Arc::new(|_: usize, id: &Value| listed(id, json!([]), None)) },
            |_: &str| None,
            &seen,
        );
        ds.sweep().await;
        assert!(matches!(ds.view("s00"), View::Ready(..)));
        assert_eq!(*ds.changes().borrow(), 0);
    }

    /// server-scale S4: a result that is not delivered gives its `restarted` key back to the next result of the link.
    #[tokio::test(start_paused = true)]
    async fn an_undelivered_result_gives_the_restarted_key_back() {
        let reg = live_registry(1, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let _ = call_on(&ds.begin(five_seconds()), "s00", "vanish").await;
        let scope = ds.begin(five_seconds());
        assert!(says_restarted(call_on(&scope, "s00", "echo").await));
        // Dropped undelivered, it goes back.
        drop(scope.take_restart("s00").expect("taken"));
        assert!(
            says_restarted(call_on(&scope, "s00", "echo").await),
            "given back"
        );
        assert!(!says_restarted(call_on(&scope, "s00", "echo").await));
    }

    /// server-scale S4 (acceptance 5): a call whose outcome is unknown (the server closed its connection during the
    /// call) marks the connection as called, so the first result after the restart carries the `restarted` key, once.
    #[tokio::test(start_paused = true)]
    async fn an_unknown_outcome_leads_to_the_restarted_key() {
        let reg = live_registry(1, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        let lost = call_on(&ds.begin(five_seconds()), "s00", "vanish")
            .await
            .unwrap_err();
        assert_eq!(lost.call_state(), "outcome_unknown", "{lost:?}");
        // A later request starts the link again (the closing request may not, gateway section 10.6).
        let scope = ds.begin(five_seconds());
        assert!(
            says_restarted(call_on(&scope, "s00", "echo").await),
            "the first result after the restart"
        );
        assert!(
            !says_restarted(call_on(&scope, "s00", "echo").await),
            "once"
        );
        assert_eq!(methods(&seen, "s00 initialize"), 2);
    }

    /// server-scale S4 (acceptance 5): a collection step that starts a called link again does not consume the signal:
    /// the next tools/call result carries the `restarted` key.
    #[tokio::test(start_paused = true)]
    async fn a_collection_step_leaves_the_restarted_key_to_the_next_call() {
        let reg = live_registry(1, 0);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        echo(&ds.begin(five_seconds()), "s00").await.unwrap();
        tokio::time::advance(IDLE_STOP).await;
        ds.stop_idle();
        ds.sweep().await;
        assert!(matches!(ds.view("s00"), View::Ready(..)));
        assert_eq!(ds.live(), 0, "the step's link was stopped after it");
        let scope = ds.begin(five_seconds());
        assert!(says_restarted(call_on(&scope, "s00", "echo").await));
        assert!(!says_restarted(call_on(&scope, "s00", "echo").await));
        assert_eq!(
            methods(&seen, "s00 initialize"),
            3,
            "the call, the step, the call"
        );
    }

    /// server-scale S5 (acceptance 6): a connection that closes during a step fails only that step: the other server's
    /// entry is ready, a call starts the link again, and the next sweep lists it.
    #[tokio::test(start_paused = true)]
    async fn a_link_closing_during_a_step_fails_only_that_step() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let reg = live_registry(2, 0);
        let seen = Seen::default();
        let first = Arc::new(AtomicBool::new(true));
        let ds = scripted(
            &reg,
            move |id: &str| -> Lists {
                if id != "s00" {
                    return echo_lists(id);
                }
                let first = first.clone();
                // The first listing closes the connection instead of answering.
                Arc::new(move |_: usize, id: &Value| {
                    if first.swap(false, Ordering::SeqCst) {
                        vec![Value::Null]
                    } else {
                        listed(id, json!([plain("echo")]), None)
                    }
                })
            },
            |_: &str| None,
            &seen,
        );
        ds.sweep().await;
        assert!(matches!(ds.view("s00"), View::Failed(_)));
        assert!(matches!(ds.view("s01"), View::Ready(..)));
        echo(&ds.begin(five_seconds()), "s00").await.unwrap();
        ds.sweep().await;
        assert!(matches!(ds.view("s00"), View::Ready(..)));
    }

    /// server-scale S5 (acceptance 6): a catalog entry authorizes nothing: a listed tool outside the server's `allow`
    /// is not published, stays denied and is never sent.
    #[tokio::test(start_paused = true)]
    async fn a_catalog_entry_authorizes_nothing() {
        let reg = Registration::from(Registry::new(vec![ServerEntry {
            id: "s00".to_owned(),
            transport: Transport::Stdio {
                command: "s00".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
            },
            allow: Some(["echo".to_owned()].into()),
            unresolved: false,
            keep_alive: false,
            parallel: true,
        }]));
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |_: &str| -> Lists {
                Arc::new(|_: usize, id: &Value| {
                    listed(id, json!([plain("echo"), plain("secret")]), None)
                })
            },
            |_: &str| None,
            &seen,
        );
        ds.sweep().await;
        assert!(matches!(ds.view("s00"), View::Ready(..)));
        let scope = ds.begin(five_seconds());
        let (list, _) = h_list(&reg, &H, &scope, false).await.unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["s00__echo"]);
        let denied = h_call(
            &reg,
            &H,
            &scope,
            CallToolRequestParams::new("s00__secret".to_owned()),
            false,
            &json!(2),
        )
        .await;
        assert!(
            !matches!(&denied, Ok(r) if r.is_error != Some(true)),
            "{denied:?}"
        );
        assert_eq!(methods(&seen, "s00 tools/call secret"), 0);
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

    /// server-scale S6: a search reads the catalog only: it sends nothing and starts nothing, and pages over the
    /// `ready` entries' tools by server ID, then by tool_id.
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
        ds.sweep().await;
        let starts = ds.synth_starts();
        let (first, text, omitted, sent) = search_page(&reg, &ds, json!({"query": "TOOL"})).await;
        let mut want: Vec<Value> = ["alpha", "mid", "zeta"]
            .iter()
            .map(|t| item("a", t))
            .collect();
        want.extend((0..17).map(|i| item("b", &format!("t{i:02}"))));
        assert_eq!(first, json!({"items": want, "next_cursor": "20"}));
        assert_eq!(text, first.to_string(), "no server was left out");
        assert_eq!(omitted, Omitted::default());
        assert_eq!(sent, 0, "a search sends nothing");
        let (second, _, _, sent) =
            search_page(&reg, &ds, json!({"query": "tool", "cursor": "20"})).await;
        let rest: Vec<Value> = (17..22).map(|i| item("b", &format!("t{i:02}"))).collect();
        assert_eq!(second, json!({"items": rest}));
        assert_eq!(sent, 0);
        assert_eq!(methods(&seen, "a tools/list"), 2, "the sweep's two pages");
        assert_eq!(methods(&seen, "b tools/list"), 1);
        assert_eq!(ds.synth_starts(), starts, "a search starts nothing");
        assert_eq!(
            ds.live(),
            0,
            "each link a step started was stopped after it"
        );
    }

    /// fewer-requests S4: the server ID matches too, every word must be found in some field, in any order; only allowed
    /// tools, by server ID then tool_id.
    #[tokio::test(start_paused = true)]
    async fn search_matches_server_id_and_every_word() {
        let reg = Registration::listed(&[
            ("s2", &["dataset", "echo"]),
            ("s1", &["dataset", "echo"]),
            ("s3", &[]),
        ]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |_: &str| -> Lists {
                Arc::new(|_: usize, id: &Value| {
                    let tools = json!([plain("dataset"), plain("echo"), plain("hidden")]);
                    listed(id, tools, None)
                })
            },
            |_: &str| None,
            &seen,
        );
        ds.sweep().await;
        let dataset = vec![item("s1", "dataset")];
        let s1 = vec![item("s1", "dataset"), item("s1", "echo")];
        let all = [s1.clone(), vec![item("s2", "dataset"), item("s2", "echo")]].concat();
        for (query, want) in [
            ("s1 dataset", &dataset),
            ("dataset s1", &dataset),
            ("S1", &s1),
            // search-partial-match AC8: the server ID is a word, so it is a partial answer.
            ("s1 nothing", &s1),
            (" ", &all),
        ] {
            let out = search_same(&reg, &ds, json!({"query": query})).await;
            let mut expected = json!({"items": want});
            if query == "s1 nothing" {
                expected["hint"] = json!(PARTIAL);
            }
            assert_eq!(out, expected, "{query:?}");
        }
    }

    /// short-tool-text S10: each item carries its tool's declaration without the description; one over 1 KiB gives the
    /// marker; a tool that is not allowed has no item and nothing is sent.
    #[tokio::test(start_paused = true)]
    async fn search_items_carry_the_declaration() {
        let reg = Registration::listed(&[("s", &["dataset", "echo", "long", "out"])]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |_: &str| -> Lists {
                Arc::new(|_: usize, id: &Value| {
                    let tools = json!([
                        {"name": "dataset", "description": "Rows.", "inputSchema": {"type": "object",
                            "properties": {"page": {"type": "integer"}}}},
                        plain("echo"),
                        plain("hidden"),
                        {"name": "long", "inputSchema": {"type": "object",
                            "properties": {("k".repeat(1024)): {"type": "string"}}}},
                        {"name": "out", "inputSchema": {"type": "object"}, "outputSchema": {"type": "object",
                            "properties": {"n": {"type": "number"}}, "required": ["n"]}},
                    ]);
                    listed(id, tools, None)
                })
            },
            |_: &str| None,
            &seen,
        );
        ds.sweep().await;
        let (out, text, _, sent) = search_page(&reg, &ds, json!({"query": " "})).await;
        let ts: Vec<&str> = out["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["ts"].as_str().unwrap())
            .collect();
        assert_eq!(
            ts,
            [
                "type Input = { \"page\"?: number };",
                "type Input = {};",
                crate::ts::SEARCH_OMITTED,
                "type Input = {};\ntype Output = { \"n\": number };",
            ]
        );
        assert_eq!(text, out.to_string());
        assert_eq!(sent, 0, "a search sends nothing");
    }

    /// server-scale S5, S6: a cold catalog makes a search `incomplete` and names every server `pending`; after a sweep a
    /// server whose step failed is named with its code (no value passes), a server whose start did not finish with its
    /// start's code, and the other server's hits are returned. A later sweep tries the failed servers again. Nothing is
    /// ever sent by the search itself.
    #[tokio::test(start_paused = true)]
    async fn a_failing_server_is_left_out_and_named() {
        let reg = registered(&["a", "b", "c"], &[]);
        let seen = Seen::default();
        let held = Arc::new(Notify::new());
        let c_starts = std::sync::atomic::AtomicUsize::new(0);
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
            // Only c's first start is held, past its start bound.
            move |id: &str| {
                (id == "c" && c_starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0)
                    .then(|| held.clone())
            },
            &seen,
        );
        let (out, text, omitted, sent) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(
            out,
            json!({"incomplete": {"a": "pending", "b": "pending", "c": "pending"}, "items": []})
        );
        assert_eq!(text, out.to_string(), "nothing follows the JSON");
        assert_eq!(omitted.servers, [Code::ServerUnavailable; 3]);
        assert_eq!(
            (sent, ds.synth_starts()),
            (0, 0),
            "a cold search sends and starts nothing"
        );
        ds.sweep().await;
        let (out, text, omitted, sent) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(
            out,
            json!({"incomplete": {"a": "unavailable: DownstreamError", "c": "unavailable: Timeout"},
                "items": [item("b", "echo")]})
        );
        assert_eq!(text, out.to_string());
        assert!(!text.contains("CANARY"));
        assert_eq!(omitted.servers, [Code::DownstreamError, Code::Timeout]);
        assert_eq!(sent, 0);
        assert_eq!(methods(&seen, "c tools/list"), 0);
        assert_eq!(ds.live(), 0, "the step links were stopped");
        // c's next start answers at once; a fails again.
        ds.sweep().await;
        let scope = ds.begin(five_seconds());
        let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
        let names: Vec<_> = list.tools.iter().map(|t| t.name.to_string()).collect();
        assert_eq!(names, ["b__echo", "c__echo"]);
        assert_eq!(omitted.servers, [Code::DownstreamError]);
        assert_eq!(scope.sent(), 0, "a later H list answers from the catalog");
        assert_eq!(methods(&seen, "a tools/list"), 2, "one try per sweep");
        assert_eq!(
            methods(&seen, "b tools/list"),
            1,
            "a ready entry is not listed again"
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

    /// server-scale S3, S5: each sweep tries a server whose start fails once; after three failed starts since its last
    /// normal stop its link is closed for the process, its entry is `failed` with `ServerUnavailable` and no sweep
    /// starts it again. The other server's entry stays `ready` and is not listed again.
    #[tokio::test(start_paused = true)]
    async fn a_server_with_its_starts_spent_is_left_out() {
        let reg = registered(&["a", "b"], &[]);
        let seen = Seen::default();
        let ds = b_never_opens(&reg, &seen);
        for starts in [2, 3, 4, 4] {
            ds.sweep().await;
            let (out, text, omitted, _) = search_page(&reg, &ds, json!({"query": "echo"})).await;
            assert_eq!(
                out,
                json!({"incomplete": {"b": "unavailable: ServerUnavailable"}, "items": [item("a", "echo")]})
            );
            assert_eq!(text, out.to_string());
            assert_eq!(omitted.servers, [Code::ServerUnavailable]);
            assert_eq!(ds.synth_starts(), starts);
        }
        assert_eq!(methods(&seen, "a tools/list"), 1);
    }

    /// server-scale S6: the session's first H list collects inside its own request: a step per server without a
    /// `ready` entry, all charged to the list's budget, until fewer than 8 sends remain; the servers it did not reach
    /// are left to the sweeps and the next list after a sweep holds them. Its links are stopped after its steps, and a
    /// second first-list collection does nothing.
    #[tokio::test(start_paused = true)]
    async fn the_first_h_list_collects_every_server_with_step_budgets() {
        let reg = registered(&["a", "b", "c", "d", "e", "f"], &[]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |_: &str| -> Lists {
                // Eight pages of one tool each: a whole step's page limit.
                Arc::new(|n: usize, id: &Value| {
                    let next = (n % 8 < 7).then(|| format!("p{}", n % 8 + 1));
                    listed(id, json!([plain(&format!("t{}", n % 8))]), next.as_deref())
                })
            },
            |_: &str| None,
            &seen,
        );
        let scope = ds.begin(forty_seconds());
        scope
            .collect_first(Instant::now() + crate::downstream::FIRST_LIST)
            .await;
        assert_eq!(scope.sent(), 0, "the steps spend none of the list's budget");
        let (list, omitted) = h_list(&reg, &H, &scope, true).await.unwrap();
        assert_eq!(
            (list.tools.len(), omitted.servers.len()),
            (48, 0),
            "six steps of eight pages"
        );
        assert_eq!(ds.live(), 0, "every link the list started was stopped");
        scope
            .collect_first(Instant::now() + crate::downstream::FIRST_LIST)
            .await;
        assert_eq!(
            methods(&seen, "e tools/list"),
            8,
            "only the session's first list collects"
        );
        drop(scope);
        ds.sweep().await;
        assert_eq!(methods(&seen, "f tools/list"), 8);
        assert_eq!(
            methods(&seen, "a tools/list"),
            8,
            "a ready entry is not collected again"
        );
    }

    /// server-scale S5: a step that would read more than 8 pages fails that entry with `ResourceLimitExceeded`; the
    /// catalog's tool total drops the least recently listed `ready` entry to `pending` to make room, and a dropped entry
    /// waits for the next sweep, so each sweep visits each server once and ends.
    #[tokio::test(start_paused = true)]
    async fn the_catalog_limits_hold_at_their_bounds() {
        let reg = registered(&["a", "b", "c", "d"], &[]);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |id: &str| -> Lists {
                if id == "d" {
                    // Nine pages: one more than a step reads.
                    return Arc::new(|n: usize, id: &Value| {
                        listed(id, json!([plain(&format!("t{n}"))]), Some("more"))
                    });
                }
                // 3,000 tools in three pages: three servers exceed the 8,192-tool total.
                let page = |n: usize| -> Vec<Value> {
                    (0..1000).map(|i| plain(&format!("t{n}-{i:04}"))).collect()
                };
                Arc::new(move |n: usize, id: &Value| {
                    let next = (n % 3 < 2).then_some("next");
                    listed(id, json!(page(n % 3)), next)
                })
            },
            |_: &str| None,
            &seen,
        );
        let ready = |id: &str| matches!(ds.view(id), View::Ready(..));
        ds.sweep().await;
        assert!(
            !ready("a") && ready("b") && ready("c"),
            "a was dropped for c"
        );
        assert!(matches!(ds.view("a"), View::Pending));
        assert!(matches!(
            ds.view("d"),
            View::Failed("ResourceLimitExceeded")
        ));
        assert_eq!(
            methods(&seen, "d tools/list"),
            8,
            "a step reads at most 8 pages"
        );
        ds.sweep().await;
        assert!(
            ready("a") && !ready("b") && ready("c"),
            "b was dropped for a"
        );
        assert_eq!(methods(&seen, "a tools/list"), 6, "once per sweep");
        assert_eq!(methods(&seen, "c tools/list"), 3, "c stayed ready");
    }

    /// server-scale S5: with 8 `keepAlive` links holding every live place, a sweep defers the other servers with `Busy`
    /// and ends; their entries are named so in a search.
    #[tokio::test(start_paused = true)]
    async fn keep_alive_links_holding_every_place_defer_the_rest() {
        let reg = live_registry(10, LIVE_LINKS);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        ds.sweep().await;
        assert_eq!(
            ds.live(),
            LIVE_LINKS,
            "the kept links stay open after their steps"
        );
        let (out, text, _, _) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(out["items"].as_array().unwrap().len(), LIVE_LINKS);
        assert_eq!(
            out["incomplete"],
            json!({"s08": "unavailable: Busy", "s09": "unavailable: Busy"})
        );
        assert_eq!(text, out.to_string());
        assert_eq!(methods(&seen, "s08 initialize"), 0);
    }

    /// server-scale S5: a `tools/list_changed` drops its server's entry to `pending` at once, so a search no longer serves
    /// it, and the next sweep lists it again. Each change of the published set moves the revision (S6); a refresh with
    /// the same tools does not.
    #[tokio::test(start_paused = true)]
    async fn list_changed_drops_the_entry_until_a_sweep() {
        let reg = live_registry(2, 1);
        let seen = Seen::default();
        let ds = scripted(
            &reg,
            |id: &str| -> Lists {
                if id == "s00" {
                    // The second listing is followed by a tools change.
                    Arc::new(|n: usize, id: &Value| {
                        let mut lines = listed(id, json!([plain("echo")]), None);
                        if n == 1 {
                            lines.push(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
                        }
                        lines
                    })
                } else {
                    echo_lists(id)
                }
            },
            |_: &str| None,
            &seen,
        );
        ds.sweep().await;
        assert!(matches!(ds.view("s00"), View::Ready(..)));
        let scope = ds.begin(five_seconds());
        // The change arrives while this request is active, so it also ends the request (S8).
        let listed = scope.list_tools(&Target::Server("s00".into()), None).await;
        assert!(
            matches!(listed, Err(SendError::MetadataChanged { .. })),
            "{listed:?}"
        );
        drop(scope);
        for _ in 0..10 {
            sleep(Duration::from_millis(1)).await;
        }
        let (out, text, _, _) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(
            out,
            json!({"incomplete": {"s00": "pending"}, "items": [item("s01", "echo")]})
        );
        assert_eq!(text, out.to_string());
        let dropped = *ds.changes().borrow();
        ds.sweep().await;
        let (out, _, _, _) = search_page(&reg, &ds, json!({"query": "echo"})).await;
        assert_eq!(
            out,
            json!({"items": [item("s00", "echo"), item("s01", "echo")]})
        );
        assert_eq!(
            methods(&seen, "s00 initialize"),
            1,
            "the kept link was never restarted"
        );
        let relisted = *ds.changes().borrow();
        assert_eq!(relisted, dropped + 1, "the entry back is one change");
        tokio::time::advance(crate::downstream::REFRESH + Duration::from_secs(1)).await;
        ds.sweep().await;
        assert_eq!(
            methods(&seen, "s01 tools/list"),
            2,
            "the expired entry was listed again"
        );
        assert_eq!(
            *ds.changes().borrow(),
            relisted,
            "the same tools change nothing published"
        );
    }

    /// fewer-retries S3: the message of a refused search and the hint of an empty one, as the spec writes them.
    const USAGE: &str = "Use tools.search(query) with one string of at most 256 characters; a second argument may only be a next_cursor it returned.";
    const HINT: &str =
        "No tool has every word of the query: search fewer or other words, or '' for every tool.";

    /// fewer-retries S2: an empty query has no word, so it gives what whitespace gives: every allowed tool.
    #[tokio::test(start_paused = true)]
    async fn empty_query_is_whitespace() {
        let reg = Registration::listed(&[("s1", &["echo"]), ("s2", &["echo"]), ("s3", &["echo"])]);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        ds.sweep().await;
        let (empty, text, _, sent) = search_page(&reg, &ds, json!({"query": ""})).await;
        let (space, _, _, _) = search_page(&reg, &ds, json!({"query": " "})).await;
        let all = json!({"items": [item("s1", "echo"), item("s2", "echo"), item("s3", "echo")]});
        assert_eq!((&empty, &space), (&all, &all));
        assert_eq!(text, empty.to_string());
        assert_eq!(sent, 0, "a search sends nothing");
    }

    /// fewer-retries S3: every refused search says how to call it, in one text block of the same JSON; a refused
    /// `tools.describe` keeps the code's message.
    #[tokio::test(start_paused = true)]
    async fn refused_search_says_how() {
        let reg = registered(&["a"], &[]);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        ds.sweep().await;
        let want = json!({"codemode": {"error": "InvalidRequest", "message": USAGE}});
        for args in [
            json!({"query": 5}),
            json!({"query": "q".repeat(257)}),
            json!({"query": {}}),
            json!({}),
            json!({"query": "echo", "cursor": "x"}),
            json!({"query": "echo", "cursor": 20}),
            json!({"query": "echo", "cursor": "10"}),
            json!({"query": "echo", "cursor": "20"}),
            json!({"query": "echo", "extra": 1}),
        ] {
            let scope = ds.begin(five_seconds());
            let (out, _) = discovery(
                &reg,
                &H,
                &scope,
                SEARCH_TOOLS,
                args.as_object().unwrap(),
                true,
                &json!(1),
            )
            .await;
            assert_eq!(out.is_error, Some(true), "{args}");
            assert_eq!(out.structured_content.as_ref(), Some(&want), "{args}");
            assert_eq!(
                json!(out.content),
                json!([{"type": "text", "text": want.to_string()}]),
                "{args}"
            );
            assert_eq!(scope.sent(), 0, "{args}");
        }
        let args = json!({"server_id": "a"});
        let (out, _) = discovery(
            &reg,
            &H,
            &ds.begin(five_seconds()),
            GET_TOOL_DEFINITION,
            args.as_object().unwrap(),
            true,
            &json!(1),
        )
        .await;
        assert_eq!(
            out.structured_content,
            Some(json!({"codemode": {"error": "InvalidRequest"}}))
        );
    }

    /// fewer-retries S3: only a search with a word, no hit and no server left out carries the hint.
    #[tokio::test(start_paused = true)]
    async fn hint_only_when_nothing_matches() {
        let reg = registered(&["a"], &[]);
        let seen = Seen::default();
        let ds = scripted(&reg, echo_lists, |_: &str| None, &seen);
        // Not listed yet: the tool may be there.
        let (out, _, _, _) = search_page(&reg, &ds, json!({"query": "nothing"})).await;
        assert_eq!(out, json!({"incomplete": {"a": "pending"}, "items": []}));
        ds.sweep().await;
        let (out, text, _, _) = search_page(&reg, &ds, json!({"query": "nothing"})).await;
        assert_eq!(out, json!({"hint": HINT, "items": []}));
        assert_eq!(text, out.to_string());
        for query in ["echo", " ", ""] {
            let (out, _, _, _) = search_page(&reg, &ds, json!({"query": query})).await;
            assert_eq!(out, json!({"items": [item("a", "echo")]}), "{query:?}");
        }
        // With no tool at all, a query with no word finds nothing and still has no hint.
        let none = Registration::default();
        let ds = scripted(&none, echo_lists, |_: &str| None, &seen);
        for query in ["", " "] {
            let (out, _, _, _) = search_page(&none, &ds, json!({"query": query})).await;
            assert_eq!(out, json!({"items": []}), "{query:?}");
        }
    }

    /// search-partial-match S2: the hint of a partial answer, as the spec writes it.
    const PARTIAL: &str =
        "No tool has every word of the query; these tools have the most of its words.";

    /// A swept downstream whose servers each list what `tools` gives for their ID.
    async fn swept(registration: &Registration, tools: fn(&str) -> Value) -> Downstream {
        let ds = scripted(
            registration,
            move |server: &str| -> Lists {
                let tools = tools(server);
                Arc::new(move |_: usize, id: &Value| listed(id, tools.clone(), None))
            },
            |_: &str| None,
            &Seen::default(),
        );
        ds.sweep().await;
        ds
    }

    /// A search that sends nothing and whose text block is its structured JSON.
    async fn search_same(registration: &Registration, ds: &Downstream, args: Value) -> Value {
        let (out, text, _, sent) = search_page(registration, ds, args).await;
        assert_eq!(sent, 0, "a search sends nothing");
        assert_eq!(text, out.to_string());
        out
    }

    /// A listed tool with its own description.
    fn described(name: &str, description: &str) -> Value {
        json!({"name": name, "description": description, "inputSchema": {"type": "object"}})
    }

    /// The search item of a [`described`] tool.
    fn found(server: &str, tool: &str, description: &str) -> Value {
        json!({"server_id": server, "tool_id": tool, "description": description, "ts": "type Input = {};"})
    }

    /// `n` plain tools t00.., which all hold the word "tool".
    fn numbered(n: usize) -> Value {
        (0..n).map(|i| plain(&format!("t{i:02}"))).collect()
    }

    /// search-partial-match AC1: with a word no tool holds, the tools with the other word come back, marked.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_is_marked() {
        let reg = Registration::listed(&[("s", &["dataset", "echo"])]);
        let ds = swept(&reg, |_| {
            json!([described("dataset", "Rows of a table."), plain("echo")])
        })
        .await;
        let out = search_same(&reg, &ds, json!({"query": "dataset zz9"})).await;
        let dataset = found("s", "dataset", "Rows of a table.");
        assert_eq!(out, json!({"hint": PARTIAL, "items": [dataset]}));
    }

    /// search-partial-match AC2: only the tools with the most words, ties by server ID then tool_id.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_takes_the_most_words_in_order() {
        let reg = registered(&["b", "a"], &[]);
        let ds = swept(&reg, |server| match server {
            "a" => json!([described("one", "Rows.")]),
            _ => json!([
                described("two", "Rows of a table."),
                described("all", "Rows.")
            ]),
        })
        .await;
        let two = found("b", "two", "Rows of a table.");
        let out = search_same(&reg, &ds, json!({"query": "rows table zz9"})).await;
        assert_eq!(out, json!({"hint": PARTIAL, "items": [two.clone()]}));
        let out = search_same(&reg, &ds, json!({"query": "rows zz9"})).await;
        let items = [found("a", "one", "Rows."), found("b", "all", "Rows."), two];
        assert_eq!(out, json!({"hint": PARTIAL, "items": items}));
    }

    /// search-partial-match AC3: a repeated word counts once.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_counts_distinct_words() {
        let reg = registered(&["s"], &[]);
        let ds = swept(&reg, |_| json!([plain("zz9"), plain("echo")])).await;
        let out = search_same(&reg, &ds, json!({"query": "echo echo zz9"})).await;
        let items = [item("s", "echo"), item("s", "zz9")];
        assert_eq!(out, json!({"hint": PARTIAL, "items": items}));
    }

    /// search-partial-match AC4: a full match, no hit, no word and a missing server answer as before.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_changes_nothing_else() {
        let reg = registered(&["s"], &[]);
        let ds = swept(&reg, |_| {
            json!([
                described("dataset", "Rows of a table."),
                described("some", "Rows."),
                plain("echo")
            ])
        })
        .await;
        let dataset = found("s", "dataset", "Rows of a table.");
        let all = json!({"items": [dataset, item("s", "echo"), found("s", "some", "Rows.")]});
        let none = json!({"hint": HINT, "items": []});
        for (query, want) in [
            ("rows table", json!({"items": [dataset]})),
            ("zz9", none.clone()),
            ("zz8 zz9", none),
            ("", all.clone()),
            (" ", all),
        ] {
            let out = search_same(&reg, &ds, json!({"query": query})).await;
            assert_eq!(out, want, "{query:?}");
        }
        // A server still pending may hold the full match.
        let reg = registered(&["a", "b"], &[]);
        let held = Arc::new(Notify::new());
        let ds = scripted(
            &reg,
            echo_lists,
            {
                let held = held.clone();
                move |id: &str| (id == "b").then(|| held.clone())
            },
            &Seen::default(),
        );
        let (_, out) = tokio::join!(ds.sweep(), async {
            sleep(Duration::from_millis(1)).await;
            let out = search_same(&reg, &ds, json!({"query": "echo zz9"})).await;
            held.notify_one();
            out
        });
        assert_eq!(out, json!({"incomplete": {"b": "pending"}, "items": []}));
    }

    /// search-partial-match AC5: a partial answer is one page; more tools tied than that give the no-hit hint.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_is_at_most_one_page() {
        let reg = registered(&["s"], &[]);
        let ds = swept(&reg, |_| numbered(PAGE)).await;
        let out = search_same(&reg, &ds, json!({"query": "tool zz9"})).await;
        let items: Vec<Value> = (0..20).map(|i| item("s", &format!("t{i:02}"))).collect();
        assert_eq!(out, json!({"hint": PARTIAL, "items": items}));
        let ds = swept(&reg, |_| numbered(PAGE + 1)).await;
        let out = search_same(&reg, &ds, json!({"query": "tool zz9"})).await;
        assert_eq!(out, json!({"hint": HINT, "items": []}));
    }

    /// search-partial-match AC6: every cursor is past a partial set.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_has_no_next_page() {
        let reg = registered(&["s"], &[]);
        let ds = swept(&reg, |_| numbered(PAGE)).await;
        let out = search_same(&reg, &ds, json!({"query": "tool zz9", "cursor": "20"})).await;
        assert_eq!(
            out,
            json!({"codemode": {"error": "InvalidRequest", "message": USAGE}})
        );
    }

    /// search-partial-match AC7: a tool that is not allowed does not count, so it cannot hide a partial answer.
    #[tokio::test(start_paused = true)]
    async fn partial_answer_counts_allowed_tools_only() {
        let reg = Registration::listed(&[("s", &["some"])]);
        let ds = swept(&reg, |_| {
            json!([
                described("hidden", "Rows of a table."),
                described("some", "Rows.")
            ])
        })
        .await;
        let out = search_same(&reg, &ds, json!({"query": "rows table"})).await;
        let some = found("s", "some", "Rows.");
        assert_eq!(out, json!({"hint": PARTIAL, "items": [some]}));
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
        ds.sweep().await;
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
    /// HTTP server, an `x-mcp-header` are left out and counted while the server's other tools are published.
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
        ds.sweep().await;
        // Projection happened before the entry was stored: only what can be published counts against the totals.
        let View::Ready(stored, left_out) = ds.view("h") else {
            panic!("ready")
        };
        let stored: Vec<_> = stored.iter().map(|t| t.name.to_string()).collect();
        assert_eq!((stored, left_out), (vec!["echo".into(), "plain".into()], 4));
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
        // The rule itself.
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
        assert_eq!(
            methods(&seen, "h tools/list"),
            1,
            "both lists read the catalog"
        );
        assert_eq!(methods(&seen, "s tools/list"), 1);
    }
}

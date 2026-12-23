//! m4-learn-readonly acceptance rows (spec L1 to L9): the Learn leg against the fake server of
//! `support/learn_fake.rs` over in-memory streams, with the approved golden vectors of `vectors/learn/`. Nothing here
//! names the production connector or opens a socket; the downstream is always `Launch::Remote` over the fake.
//!
//! Counters are the fake's own log, never the Gateway's. A row that asserts an absence carries its positive counterpart
//! through the same route in the same test.

#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration, Target};
use codemode_gateway::downstream::{Downstream, SendError};
use codemode_gateway::guard::{LINE_CAP, SynthClose};
use codemode_gateway::job::UncontainedJob;
use codemode_gateway::remote::Connector;
use codemode_gateway::settings::{Configuration, Mode, Transport};
use codemode_gateway::start::{Refusal, StartError};
use rmcp::model::{CallToolRequestParams, CallToolResponse, ProtocolVersion};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use harness::{Rev, Session, is_state};
use learn_fake::{
    Fake, LEARN_URL, Step, bare, chunked, fake as scripted, fake_with as scripted_with, head_of,
    launch, render, reply, reply_with_id, vector,
};

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/learn_fake.rs"]
mod learn_fake;

const QUERY: &str = "System.Byte.MaxValue Field";
const URLS: [&str; 3] = [
    "https://learn.microsoft.com/en-us/dotnet/api/system.byte.maxvalue?view=net-10.0",
    "https://learn.microsoft.com/en-us/dotnet/api/system.int16.maxvalue?view=net-10.0",
    "https://learn.microsoft.com/en-us/dotnet/api/system.uint16.maxvalue?view=net-10.0",
];
const SEARCH: &str = "microsoft_docs_search";
const FETCH: &str = "microsoft_docs_fetch";
/// The `allow` of the registered Learn entry (p4-server-registry S10).
const ALLOW: [&str; 2] = [SEARCH, FETCH];
/// remote.rs limits (spec L4), mirrored: the head, the error body and the raw bytes of one request.
const HEAD_CAP: usize = 16 * 1024;
const ERROR_BODY_CAP: usize = 64 * 1024;
const RAW_CAP: usize = 1024 * 1024 + HEAD_CAP + ERROR_BODY_CAP;

// ------------------------------------------------------------------ settings and registration

/// A version 3 file registering the Learn entry (p4-server-registry S10) with `allow` (None: omitted).
fn file(allow: Option<&[&str]>) -> Value {
    json!({"version": 3, "servers": {"learn": common::http(LEARN_URL, allow)}})
}

fn learn_file() -> Value {
    file(Some(&ALLOW))
}

/// The settings snapshot of `value` through the one loader, from a private test root (never a trusted path).
fn load(value: &Value) -> Result<Configuration, Refusal> {
    common::select(&value.to_string(), None, None)
}

fn registration(value: &Value) -> Registration {
    Registration::from(load(value).unwrap().registry(|_| None))
}

fn principal() -> Principal {
    Principal { mode: Mode::H }
}

fn downstream_of(value: &Value, connector: Connector) -> Downstream {
    Downstream::new(
        registration(value),
        principal(),
        Arc::new(UncontainedJob),
        launch(connector),
    )
}

fn downstream(connector: Connector) -> Downstream {
    downstream_of(&learn_file(), connector)
}

/// A Host session whose collection step at serve start (server-scale S5) is answered with `discover_ok` and `list`;
/// the step then stops its link, so the next use binds again with a discover of its own.
async fn host_with_list(value: &Value, list: Step, steps: Vec<Step>) -> (Session, Fake) {
    let mut all = vec![discover_ok(), list];
    all.extend(steps);
    let (connector, fake) = scripted(all);
    let session =
        harness::session(Mode::H, Rev::Modern, registration(value), launch(connector)).await;
    session.settled().await;
    (session, fake)
}

/// As [`host_with_list`] with the clean listing; the fake then shows only what the test itself causes.
async fn host(value: &Value, steps: Vec<Step>) -> (Session, Fake) {
    let (session, fake) = host_with_list(value, listed(), steps).await;
    fake.mark();
    (session, fake)
}

// ------------------------------------------------------------------ scripted replies

fn ok(rpc: &str) -> Step {
    reply("head/json-200.http", &format!("rpc/{rpc}.json"))
}

fn discover_ok() -> Step {
    ok("discover-ok")
}

fn listed() -> Step {
    ok("tools-list")
}

fn answered() -> Step {
    ok("call-text")
}

fn learn() -> Target {
    Target::Server("learn".into())
}

fn tool(name: &str) -> Target {
    Target::Tool("learn".into(), name.into())
}

fn params(name: &str, arguments: Value) -> CallToolRequestParams {
    let mut p = CallToolRequestParams::new(name.to_owned());
    p.arguments = arguments.as_object().cloned();
    p
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

/// The four permitted calls: (tool, arguments).
fn tuples() -> [(&'static str, Value); 4] {
    [
        (SEARCH, json!({"query": QUERY})),
        (FETCH, json!({"url": URLS[0]})),
        (FETCH, json!({"url": URLS[1]})),
        (FETCH, json!({"url": URLS[2]})),
    ]
}

async fn call(
    scope: &codemode_gateway::downstream::RequestScope<'_>,
    name: &str,
    args: Value,
) -> Result<CallToolResponse, SendError> {
    scope.call_tool(&tool(name), params(name, args)).await
}

fn req(name: &str) -> Vec<u8> {
    vector(&format!("request/{name}.http"))
}

/// The head of a request, through its blank line.
fn head_bytes(request: &[u8]) -> &[u8] {
    let end = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    &request[..end]
}

/// Every byte a connection received is its one complete request: nothing before it, nothing after it (a cancel, a
/// second message). A connection that never got a request received nothing.
fn only_the_request_was_sent(fake: &Fake) {
    for (i, c) in fake.connections().iter().enumerate() {
        assert_eq!(
            Some(&c.received),
            c.request.as_ref().or(Some(&Vec::new())),
            "connection {i}: only its request, whole, was sent"
        );
    }
}

/// A reply whose body is the template `rpc` with `find` replaced by `fill` repeated so that the whole message after the id is
/// filled in is exactly `size` bytes.
fn sized(head: &str, rpc: &str, find: &str, size: usize) -> Step {
    let find = find.to_owned();
    let (head, template) = (vector(head), String::from_utf8(vector(rpc)).unwrap());
    Step::Answer(Box::new(move |req| {
        let id = req["id"].to_string();
        let bare = template.replace(&find, "").replace("\"@id\"", &id);
        let pad = "a".repeat(size - bare.len());
        let body = template.replace(&find, &pad);
        let out = render(&head, body.as_bytes(), &req["id"]);
        let at = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(out.len() - at, size, "a body of exactly the wanted size");
        out
    }))
}

const TEXT: &str = "Synthetic result text of the fixture.";
const ERROR_TEXT: &str = "Synthetic downstream error message";

// ================================================================== L1

/// The vector set check runs in any selection, not only in rows that read a vector.
#[test]
fn learn_vectors_are_the_approved_set() {
    vector("README.md");
}

#[test]
fn learn_settings() {
    // The registered Learn entry (p4-server-registry S10) loads: one http server with its `allow`.
    let cfg = load(&learn_file()).unwrap();
    let registry = cfg.registry(|_| None);
    let servers = registry.servers();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].id, "learn");
    assert!(matches!(servers[0].transport, Transport::Http { .. }));
    assert_eq!(
        servers[0].allow,
        Some(ALLOW.iter().map(|t| (*t).to_owned()).collect())
    );

    let mut cases: Vec<(&str, Value)> = Vec::new();
    for (name, value) in [
        ("endpoint", json!("https://example.invalid/")),
        ("redirect", json!(true)),
        ("proxy", json!("http://example.invalid:8080")),
        ("auth", json!("token")),
    ] {
        let mut f = learn_file();
        f["servers"]["learn"][name] = value.clone();
        cases.push((name, f));
    }
    let mut top = learn_file();
    top["endpoint"] = json!("https://example.invalid/");
    cases.push(("endpoint at the top", top));
    cases.push(("duplicate allow entry", file(Some(&[SEARCH, SEARCH]))));
    cases.push((
        "version 1 naming learn",
        json!({"version": 1, "profiles": {}, "servers": [{"server_id": "learn", "allow": [SEARCH]}]}),
    ));
    for (why, value) in cases {
        let want = if why == "duplicate allow entry" {
            StartError::SettingsDuplicate
        } else {
            StartError::SettingsInvalid
        };
        assert_eq!(
            load(&value).err().map(|r| r.error),
            Some(want),
            "{why}: refused for its own reason"
        );
    }

    // The registered URL is the endpoint, and an entry may carry headers, sit beside other servers, have another ID
    // and serve G (p4-server-registry S1, S6, S10).
    let mut accepted: Vec<(&str, Value)> = Vec::new();
    let mut url = learn_file();
    url["servers"]["learn"]["url"] = json!("https://example.invalid/");
    accepted.push(("another url", url));
    let mut headers = learn_file();
    headers["servers"]["learn"]["headers"] = json!({"X-Synthetic": "1"});
    accepted.push(("headers", headers));
    let mut two = learn_file();
    two["servers"]["synth"] = common::stdio("synth", Some(&["echo-synthetic"]));
    accepted.push(("two servers", two));
    accepted.push((
        "another server ID",
        json!({"version": 3, "servers": {"learn2": common::http(LEARN_URL, Some(&ALLOW))}}),
    ));
    let mut g = learn_file();
    g["mode"] = json!("G");
    accepted.push(("learn in G", g));
    for (why, value) in accepted {
        assert!(load(&value).is_ok(), "{why}: accepted");
    }
}

// ================================================================== L2

#[tokio::test(start_paused = true)]
async fn learn_grants() {
    // Every denial: zero connections, the one denial. Then the same route allows every listed tool with any
    // arguments: registration is the grant, and arguments never take part in it (p4-server-registry S2).
    let mut args: Vec<(&str, &str, &str, String)> = vec![
        ("query case", SEARCH, "query", QUERY.to_lowercase()),
        ("query leading space", SEARCH, "query", format!(" {QUERY}")),
        ("query trailing space", SEARCH, "query", format!("{QUERY} ")),
        ("query other", SEARCH, "query", "something else".to_owned()),
    ];
    let u = URLS[0];
    for (why, url) in [
        ("url case", u.replace("system.byte", "System.Byte")),
        ("url trailing slash", format!("{u}/")),
        ("url trailing space", format!("{u} ")),
        (
            "url percent encoding",
            u.replace("system.byte", "system%2Ebyte"),
        ),
        ("url fragment", format!("{u}#x")),
        ("url http", u.replace("https:", "http:")),
        (
            "url other host",
            u.replace("learn.microsoft.com", "example.invalid"),
        ),
        ("url other view", u.replace("net-10.0", "net-9.0")),
        ("url other path", u.replace("system.byte", "system.sbyte")),
        ("url other locale", u.replace("en-us", "de-de")),
        ("url without query", u.split('?').next().unwrap().to_owned()),
    ] {
        args.push((why, FETCH, "url", url));
    }
    let mut released: Vec<(&str, &str, Value)> = vec![
        ("no arguments", SEARCH, json!({})),
        (
            "extra argument",
            SEARCH,
            json!({"query": QUERY, "limit": 1}),
        ),
        ("null argument", SEARCH, json!({"query": null})),
        ("number argument", SEARCH, json!({"query": 1})),
        ("search value as url", FETCH, json!({"url": QUERY})),
        ("url as query", SEARCH, json!({"query": URLS[0]})),
        ("key of the other tool", SEARCH, json!({"url": URLS[0]})),
    ];
    for (why, name, key, value) in args {
        released.push((why, name, json!({ key: value })));
    }
    let steps = std::iter::once(discover_ok())
        .chain((0..tuples().len() + released.len()).map(|_| answered()))
        .collect();
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let scope = ds.begin(soon());
    let refused: Vec<(&str, Target, CallToolRequestParams)> = vec![
        (
            "code sample tool",
            tool("microsoft_code_sample_search"),
            params("microsoft_code_sample_search", json!({"query": QUERY})),
        ),
        ("unlisted name", tool("other"), params("other", json!({}))),
        (
            "another server ID",
            Target::Tool("synth".into(), SEARCH.into()),
            params(SEARCH, json!({"query": QUERY})),
        ),
        (
            "a name that is not the target's",
            tool(SEARCH),
            params(FETCH, json!({"url": URLS[0]})),
        ),
    ];
    for (why, target, p) in refused {
        let err = scope.call_tool(&target, p).await.unwrap_err();
        assert_eq!(err, SendError::Denied, "{why}");
        assert_eq!(err.call_state(), "not_dispatched", "{why}");
    }
    // Other methods and servers: a list or a call under another server ID.
    assert_eq!(
        scope
            .list_tools(&Target::Server("synth".into()), None)
            .await
            .unwrap_err(),
        SendError::Denied
    );
    assert_eq!(fake.dials(), 0, "no denial reached the network");
    only_the_request_was_sent(&fake);
    assert!(fake.connections().is_empty());
    assert_eq!(ds.counters().tools_call.load(Ordering::Relaxed), 0);

    // The positive counterpart through the same route: the four calls, then every other argument form, each sent as
    // exactly one tools/call with its arguments unchanged.
    for (name, args) in tuples() {
        assert!(call(&scope, name, args).await.is_ok(), "{name}");
    }
    for (why, name, args) in &released {
        assert!(call(&scope, name, args.clone()).await.is_ok(), "{why}");
        let sent: Value =
            serde_json::from_slice(learn_fake::body(fake.requests().last().unwrap())).unwrap();
        assert_eq!(sent["params"]["name"], *name, "{why}");
        assert_eq!(sent["params"]["arguments"], *args, "{why}");
    }
    let mut want = vec!["server/discover"];
    want.extend(std::iter::repeat_n(
        "tools/call",
        tuples().len() + released.len(),
    ));
    assert_eq!(fake.methods(), want);

    // The server's `allow` decides each tool: an omitted `allow` permits every tool, a list only its members, `[]`
    // none (the server is never started).
    for (name, args) in tuples() {
        let other = if name == SEARCH { FETCH } else { SEARCH };
        for (allow, allowed) in [
            (None, true),
            (Some(ALLOW.as_slice()), true),
            (Some([other].as_slice()), false),
            (Some([].as_slice()), false),
        ] {
            let (connector, fake) = scripted(vec![discover_ok(), answered()]);
            let ds = downstream_of(&file(allow), connector);
            let scope = ds.begin(soon());
            let result = call(&scope, name, args.clone()).await;
            if allowed {
                assert!(result.is_ok(), "{name} with allow {allow:?}");
                assert_eq!(fake.dials(), 2);
            } else {
                assert_eq!(
                    result.unwrap_err(),
                    SendError::Denied,
                    "{name} with allow {allow:?}"
                );
                assert_eq!(fake.dials(), 0, "{name} with allow {allow:?}");
            }
        }
    }
    // An omitted `allow` also permits a tool the explicit one leaves out.
    let (connector, fake) = scripted(vec![discover_ok(), answered()]);
    let ds = downstream_of(&file(None), connector);
    let code = "microsoft_code_sample_search";
    assert!(
        call(&ds.begin(soon()), code, json!({"query": QUERY}))
            .await
            .is_ok()
    );
    assert_eq!(fake.methods(), ["server/discover", "tools/call"]);
}

// ================================================================== L3

fn compiled_tools(list: &Value) -> Value {
    list["result"]["tools"].clone()
}

#[tokio::test(start_paused = true)]
async fn learn_projection() {
    // A listing is published in the `host_tool` form (p4-server-registry S8): the allowed tools renamed, their text
    // sanitized and their input schema as listed; no annotations, icons or `_meta`, and no tool outside `allow`.
    let (mut h, fake) = host_with_list(&learn_file(), listed(), Vec::new()).await;
    let (mut hostile_host, _) =
        host_with_list(&learn_file(), ok("tools-list-hostile"), Vec::new()).await;
    let clean = h.list().await;
    let hostile = hostile_host.list().await;
    hostile_host.close().await;
    let tools = compiled_tools(&clean);
    let names = |tools: &Value| -> Vec<Value> {
        tools
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].clone())
            .collect()
    };
    assert_eq!(
        names(&tools),
        [
            json!("learn__microsoft_docs_search"),
            json!("learn__microsoft_docs_fetch")
        ]
    );
    assert_eq!(names(&compiled_tools(&hostile)), names(&tools));
    assert_eq!(
        tools[0]["inputSchema"],
        json!({"type": "object", "properties": {"query": {"type": "string", "description": "Synthetic argument."}},
               "required": ["query"], "additionalProperties": false})
    );
    assert_eq!(
        tools[1]["inputSchema"],
        json!({"type": "object", "properties": {"url": {"type": "string", "description": "Synthetic argument."}},
               "required": ["url"], "additionalProperties": false})
    );
    let text = compiled_tools(&hostile).to_string();
    for banned in [
        "HOSTILE-META",
        "HOSTILE-ANNOTATION",
        "example.invalid",
        "annotations",
        "icons",
        "_meta",
    ] {
        assert!(!text.contains(banned), "{banned} in {text}");
    }
    // The collection step listed once; the Host lists answer from the catalog (server-scale S6).
    h.list().await;
    assert_eq!(fake.methods(), ["server/discover", "tools/list"]);
    // No Mcp-Param-* or other header: each request is exactly the approved bytes.
    assert_eq!(fake.requests()[..2], [req("1-discover"), req("2-list")]);
    h.close().await;

    // A narrowed registration publishes only its effective tool.
    let only_search = file(Some(&[SEARCH]));
    let (mut h, _) = host(&only_search, Vec::new()).await;
    assert_eq!(
        names(&compiled_tools(&h.list().await)),
        [json!("learn__microsoft_docs_search")]
    );
    h.close().await;

    // A tool that cannot be projected is left out and counted on each list, the server's other tools are published, and
    // nothing closes the link: the next list and a call go through (p4-server-registry S8). The listing is the collection
    // step's; the lists answer from the catalog and the call binds again with its own discover.
    for (why, bad, published, left_out) in [
        (
            "missing tool",
            "tools-list-missing",
            vec!["learn__microsoft_docs_search"],
            0,
        ),
        (
            "duplicate tool",
            "tools-list-duplicate",
            vec![
                "learn__microsoft_docs_search",
                "learn__microsoft_docs_fetch",
            ],
            1,
        ),
        (
            "changed tool (not object-rooted)",
            "tools-list-not-object",
            vec!["learn__microsoft_docs_search"],
            1,
        ),
        (
            "x-mcp-header annotation",
            "tools-list-x-mcp-header",
            vec!["learn__microsoft_docs_fetch"],
            1,
        ),
    ] {
        let (mut h, fake) =
            host_with_list(&learn_file(), ok(bad), vec![discover_ok(), answered()]).await;
        let first = h.list().await;
        assert_eq!(names(&compiled_tools(&first)), published, "{why}: {first}");
        assert_eq!(h.record().unexpressible_tools, left_out, "{why}");
        assert_eq!(fake.dials(), 2, "{why}");
        let second = h.list().await;
        assert_eq!(
            names(&compiled_tools(&second)),
            published,
            "{why}: {second}"
        );
        assert_eq!(h.record().unexpressible_tools, 2 * left_out, "{why}");
        assert_eq!(fake.dials(), 2, "{why}: the second list sent nothing");
        let call = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        assert_eq!(call["result"]["isError"], false, "{why}: {call}");
        assert_eq!(fake.dials(), 4, "{why}");
        h.close().await;
    }

    // An unexpected tools/list_changed ends only the request it interrupts; a later request lists again on the
    // intact link (p4-server-registry S8).
    let (connector, fake) = scripted(vec![
        discover_ok(),
        reply("head/sse-200.http", "sse/list-changed-then-reply.txt"),
        listed(),
    ]);
    let ds = downstream(connector);
    let err = ds
        .begin(soon())
        .list_tools(&learn(), None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            SendError::MetadataChanged {
                dispatched: true,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(err.code(), "MetadataChanged");
    let again = ds.begin(soon()).list_tools(&learn(), None).await;
    assert!(again.is_ok(), "the link stays usable: {again:?}");
    assert_eq!(fake.dials(), 3, "no rediscovery, one more list");
}

// ================================================================== L5

#[tokio::test(start_paused = true)]
async fn learn_negotiation() {
    // The modern fake binds: exactly one discover, then the work.
    let (connector, fake) = scripted(vec![discover_ok(), listed()]);
    let ds = downstream(connector);
    assert!(ds.begin(soon()).list_tools(&learn(), None).await.is_ok());
    assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2026_07_28));
    assert_eq!(fake.methods(), ["server/discover", "tools/list"]);
    assert_eq!(fake.requests()[0], req("1-discover"));

    // Every other answer to the one discover that is no legacy signal ends the start as ProtocolError and closes the
    // binding (the legacy signals of P4b S1 start the legacy negotiation instead: tests/session.rs).
    for (why, head, rpc) in [
        (
            "other revision",
            "head/json-200.http",
            "rpc/discover-other-revision.json",
        ),
        (
            "-32022 listing 2026-07-28",
            "head/json-400.http",
            "rpc/error-unsupported-version.json",
        ),
        (
            "-32020",
            "head/json-400.http",
            "rpc/error-header-mismatch.json",
        ),
    ] {
        let (connector, fake) = scripted(vec![reply(head, rpc), listed(), listed()]);
        let ds = downstream(connector);
        let err = ds
            .begin(soon())
            .list_tools(&learn(), None)
            .await
            .unwrap_err();
        assert_eq!(err, SendError::Protocol, "{why}");
        assert_eq!(err.code(), "ProtocolError", "{why}");
        assert_eq!(ds.negotiated(), None, "{why}");
        assert_eq!(
            fake.requests(),
            [req("1-discover")],
            "{why}: exactly one request, the one discover"
        );
        assert!(ds.closed().is_some(), "{why}: the binding is closed");
        let again = ds
            .begin(soon())
            .list_tools(&learn(), None)
            .await
            .unwrap_err();
        assert_eq!(again, SendError::Unavailable, "{why}");
        assert_eq!(
            fake.dials(),
            1,
            "{why}: no list, no call, no second discover followed"
        );
    }

    // input_required and task replies: the guard recorded a complete reply and the SDK decoded the resultType variant
    // (a decode failure would be an error, not a variant); the Gateway sends no follow-up.
    for (why, rpc) in [
        ("input_required", "call-input-required"),
        ("task", "call-task"),
    ] {
        let (connector, fake) = scripted(vec![discover_ok(), ok(rpc), answered()]);
        let ds = downstream(connector);
        let scope = ds.begin(soon());
        let response = call(&scope, SEARCH, json!({"query": QUERY})).await.unwrap();
        match (rpc, &response) {
            ("call-input-required", CallToolResponse::InputRequired(_))
            | ("call-task", CallToolResponse::Task(_)) => {}
            _ => panic!("{why}: the resultType path was not taken: {response:?}"),
        }
        assert!(
            scope.reply().is_some_and(|r| !r.error),
            "{why}: the guard recorded the complete reply"
        );
        assert_eq!(
            fake.methods(),
            ["server/discover", "tools/call"],
            "{why}: no follow-up"
        );
    }
    // At the Host: UnsupportedFeature with response_received, still no follow-up.
    for (why, rpc) in [
        ("input_required", "call-input-required"),
        ("task", "call-task"),
    ] {
        let (mut h, fake) = host(&learn_file(), vec![discover_ok(), ok(rpc), answered()]).await;
        let r = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        assert!(
            is_state(&r, "UnsupportedFeature", Some("response_received")),
            "{why}: {r}"
        );
        assert_eq!(fake.methods(), ["server/discover", "tools/call"], "{why}");
        h.close().await;
    }
}

// ================================================================== L4

#[tokio::test(start_paused = true)]
async fn learn_wire_closure() {
    // The canonical session leaves exactly the approved bytes, one fresh connection per request.
    let (connector, fake) = scripted(vec![
        discover_ok(),
        listed(),
        answered(),
        answered(),
        answered(),
        answered(),
    ]);
    let ds = downstream(connector);
    let scope = ds.begin(soon());
    scope.list_tools(&learn(), None).await.unwrap();
    for (name, args) in tuples() {
        call(&scope, name, args).await.unwrap();
    }
    let approved = [
        "1-discover",
        "2-list",
        "3-search",
        "4-fetch-byte",
        "5-fetch-int16",
        "6-fetch-uint16",
    ];
    assert_eq!(fake.requests(), approved.map(req));
    assert_eq!(fake.dials(), 6, "one fresh connection per request");
    for c in fake.connections() {
        assert_eq!(
            c.received,
            c.request.clone().unwrap(),
            "nothing was sent after the request"
        );
    }

    // Each offending reply ends the operation at its one request and latches the binding.
    let cases: Vec<(&str, Step)> = vec![
        ("301", bare("head/status-301.http")),
        ("307", bare("head/status-307.http")),
        ("308", bare("head/status-308.http")),
        (
            "gzip",
            reply("head/json-200-gzip.http", "rpc/tools-list.json"),
        ),
        (
            "wrong type",
            reply("head/html-200.http", "rpc/tools-list.json"),
        ),
        (
            "foreign id",
            reply_with_id("head/json-200.http", "rpc/tools-list.json", json!(9999)),
        ),
        (
            "server request",
            reply("head/sse-200.http", "sse/server-request-then-reply.txt"),
        ),
    ];
    for (name, offending) in cases {
        let (connector, fake) = scripted(vec![discover_ok(), offending, listed(), listed()]);
        let ds = downstream(connector);
        let err = ds
            .begin(soon())
            .list_tools(&learn(), None)
            .await
            .unwrap_err();
        assert_eq!(err.call_state(), "outcome_unknown", "{name}: {err:?}");
        assert_eq!(
            fake.requests(),
            [req("1-discover"), req("2-list")],
            "{name}: the closed set, no second request"
        );
        assert_eq!(
            ds.closed(),
            Some(SynthClose::Transport),
            "{name}: the violation latches"
        );
        let again = ds
            .begin(soon())
            .list_tools(&learn(), None)
            .await
            .unwrap_err();
        assert_eq!(again, SendError::Unavailable, "{name}");
        assert_eq!(
            fake.dials(),
            2,
            "{name}: no redirect followed, no retry, nothing after the latch"
        );
    }

    // An error status whose body is no JSON-RPC error for the request ends only that request with no reply, and the
    // binding stays open (p4-server-registry S11 D4): nothing is retried, and a new request is a new connection.
    for (name, status) in [
        ("401", "head/status-401.http"),
        ("429", "head/status-429.http"),
        ("503 with Retry-After", "head/status-503-retry-after.http"),
    ] {
        let (connector, fake) = scripted(vec![discover_ok(), bare(status), listed()]);
        let ds = downstream(connector);
        let err = ds
            .begin(soon())
            .list_tools(&learn(), None)
            .await
            .unwrap_err();
        assert_eq!(err.call_state(), "outcome_unknown", "{name}: {err:?}");
        assert_eq!(
            fake.requests(),
            [req("1-discover"), req("2-list")],
            "{name}: no second request"
        );
        assert_eq!(ds.closed(), None, "{name}: only that request ended");
        assert!(
            ds.begin(soon()).list_tools(&learn(), None).await.is_ok(),
            "{name}"
        );
        assert_eq!(fake.dials(), 3, "{name}: no retry, a new connection");
    }

    // Set-Cookie on a good reply is ignored and never echoed: the next request is exactly the approved head.
    let (connector, fake) = scripted(vec![
        discover_ok(),
        reply("head/json-200-set-cookie.http", "rpc/tools-list.json"),
        listed(),
    ]);
    let ds = downstream(connector);
    ds.begin(soon()).list_tools(&learn(), None).await.unwrap();
    ds.begin(soon()).list_tools(&learn(), None).await.unwrap();
    let sent = fake.requests();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        head_bytes(&sent[1]),
        head_bytes(&sent[2]),
        "no Cookie, Authorization or other header joined"
    );
    assert_eq!(head_bytes(&sent[2]), head_bytes(&req("2-list")));
    assert!(
        !String::from_utf8_lossy(&sent[2])
            .to_lowercase()
            .contains("cookie")
    );
}

/// long-parallel-runs (review G2, finding 2): an I/O failure of one operation concerns that operation only; the same
/// request goes on.
#[tokio::test(start_paused = true)]
async fn a_failed_operation_leaves_its_request_usable() {
    let status = "head/status-429.http";
    let (connector, _fake) = scripted(vec![discover_ok(), bare(status), listed()]);
    let ds = downstream(connector);
    let request = ds.begin(soon());
    let failed = request.list_tools(&learn(), None).await.unwrap_err();
    assert_eq!(failed.call_state(), "outcome_unknown", "{failed:?}");
    let next = request.list_tools(&learn(), None).await;
    assert!(next.is_ok(), "{:?}", next.err());
}

#[tokio::test(start_paused = true)]
async fn learn_chunked_sse() {
    // A streaming server most likely chunks its event stream: the chunk framing, split at every size and read one
    // byte at a time, delivers the same reply.
    for capacity in [64 * 1024, 1] {
        for size in [1, 7, 4096] {
            let head = head_of(
                "200 OK",
                &[
                    "Content-Type: text/event-stream",
                    "Transfer-Encoding: chunked",
                ],
            );
            let events = vector("sse/notification-then-reply.txt");
            let step = Step::Answer(Box::new(move |req| {
                let events = render(b"", &events, &req["id"]);
                [head, chunked(&events, size)].concat()
            }));
            let (connector, fake) = scripted_with(vec![discover_ok(), step], capacity);
            let ds = downstream(connector);
            let scope = ds.begin(soon());
            let r = call(&scope, SEARCH, json!({"query": QUERY})).await;
            assert!(
                matches!(r, Ok(CallToolResponse::Complete(_))),
                "chunks of {size}, capacity {capacity}: {r:?}"
            );
            assert_eq!(fake.dials(), 2);
        }
    }
}

// ================================================================== L4, L7

#[tokio::test(start_paused = true)]
async fn learn_no_replay() {
    let partial = |extra: &[u8]| {
        let mut b = head_of(
            "200 OK",
            &["Content-Type: application/json", "Content-Length: 500"],
        );
        b.extend_from_slice(extra);
        b
    };
    // A reset after the request, an EOF mid-body and a head with no body: one POST each, outcome unknown, the
    // binding stays usable and a new request is a new decision on a new connection.
    for (why, broken) in [
        ("closed after the request", Step::Close),
        (
            "closed mid-body",
            Step::Raw(partial(b"{\"jsonrpc\":\"2.0\"")),
        ),
        ("closed after the head", Step::Raw(partial(b""))),
    ] {
        let (connector, fake) = scripted(vec![discover_ok(), broken, answered()]);
        let ds = downstream(connector);
        let scope = ds.begin(soon());
        let err = call(&scope, SEARCH, json!({"query": QUERY}))
            .await
            .unwrap_err();
        assert_eq!(err, SendError::Closed, "{why}: a reset, not a timeout");
        assert_eq!(
            (err.code(), err.call_state()),
            ("ServerUnavailable", "outcome_unknown"),
            "{why}"
        );
        sleep(Duration::from_secs(30)).await;
        assert_eq!(
            fake.requests().len(),
            2,
            "{why}: discover and exactly one call, no second POST"
        );
        assert_eq!(fake.dials(), 2, "{why}");
        assert_eq!(ds.closed(), None, "{why}: only that request ended");
        let next = ds.begin(soon());
        assert!(
            call(&next, SEARCH, json!({"query": QUERY})).await.is_ok(),
            "{why}: the binding is usable"
        );
        assert_eq!(fake.requests().len(), 3, "{why}");
        only_the_request_was_sent(&fake);
        assert_ne!(
            fake.requests()[1],
            fake.requests()[2],
            "{why}: a new decision, a new id, not a replay"
        );
    }

    // 404 has no JSON-RPC body: an ordinary outcome_unknown that ends only its request, and the binding stays open
    // (p4-server-registry S11 D4; no session to re-establish, no re-discover, no re-initialize). The next request is
    // a new decision on a new connection, not a replay.
    let (connector, fake) = scripted(vec![
        discover_ok(),
        bare("head/status-404.http"),
        answered(),
        answered(),
    ]);
    let ds = downstream(connector);
    let err = call(&ds.begin(soon()), SEARCH, json!({"query": QUERY}))
        .await
        .unwrap_err();
    assert_eq!(err.call_state(), "outcome_unknown", "{err:?}");
    assert_eq!(ds.closed(), None, "404 ends only its request");
    assert_eq!(fake.requests().len(), 2, "no second POST, no re-discover");
    let later = call(&ds.begin(soon()), SEARCH, json!({"query": QUERY})).await;
    assert!(later.is_ok(), "{later:?}");
    assert_eq!(
        fake.methods(),
        ["server/discover", "tools/call", "tools/call"]
    );
    assert_ne!(
        fake.requests()[1],
        fake.requests()[2],
        "a new decision, a new id, not a replay"
    );

    // At the Host nothing retries either.
    let (mut h, fake) = host(&learn_file(), vec![discover_ok(), Step::Close, answered()]).await;
    let r = h
        .call("learn__microsoft_docs_search", json!({"query": QUERY}))
        .await;
    assert!(
        is_state(&r, "ServerUnavailable", Some("outcome_unknown")),
        "{r}"
    );
    sleep(Duration::from_secs(30)).await;
    assert_eq!(
        fake.requests().len(),
        2,
        "the Host's error is final: one call POST"
    );
    h.close().await;
}

// ================================================================== L4, L6

async fn list_over(
    step: Step,
) -> (
    Result<rmcp::model::ListToolsResult, SendError>,
    Fake,
    Downstream,
) {
    let (connector, fake) = scripted(vec![discover_ok(), step, listed()]);
    let ds = downstream(connector);
    let r = ds.begin(soon()).list_tools(&learn(), None).await;
    (r, fake, ds)
}

async fn call_over(step: Step) -> (Result<CallToolResponse, SendError>, Fake, Downstream) {
    let (connector, fake) = scripted(vec![discover_ok(), step, listed()]);
    let ds = downstream(connector);
    let r = call(&ds.begin(soon()), SEARCH, json!({"query": QUERY})).await;
    (r, fake, ds)
}

/// One SSE event whose data is a call result of exactly `size` bytes.
fn sse_sized(size: usize) -> Step {
    let head = vector("head/sse-200.http");
    let template = String::from_utf8(vector("rpc/call-text.json")).unwrap();
    Step::Answer(Box::new(move |req| {
        let id = req["id"].to_string();
        let bare = template.replace(TEXT, "").replace("\"@id\"", &id);
        let body = template
            .replace(TEXT, &"a".repeat(size - bare.len()))
            .replace("\"@id\"", &id);
        assert_eq!(body.len(), size);
        [head, format!("data: {body}\r\n\r\n").into_bytes()].concat()
    }))
}

/// An event stream of exactly `total` bytes (head included): ignored comment lines, then the list reply as the last event.
fn raw_total(total: usize) -> Step {
    let head = vector("head/sse-200.http");
    let body = vector("rpc/tools-list.json");
    Step::Answer(Box::new(move |req| {
        let reply = render(b"", &body, &req["id"]);
        // LF LF ends the event on the stream's very last byte, so every byte counts before the reply is complete.
        let event = [b"data: ".as_slice(), &reply, b"\n\n"].concat();
        let mut left = total - head.len() - event.len();
        let mut out = head;
        while left > 0 {
            let n = if left > 16_000 { 8_000 } else { left };
            out.extend_from_slice(b": ");
            out.extend(std::iter::repeat_n(b'p', n - 4));
            out.extend_from_slice(b"\r\n");
            left -= n;
        }
        out.extend_from_slice(&event);
        assert_eq!(out.len(), total);
        out
    }))
}

fn limited(r: &Result<impl std::fmt::Debug, SendError>) -> bool {
    matches!(r, Err(e @ SendError::ResourceLimit { dispatched: true, .. }) if e.code() == "ResourceLimitExceeded")
}

/// A size cap of one request: its own error, and the bytes read.
fn over_cap(r: &Result<impl std::fmt::Debug, SendError>) -> bool {
    matches!(r, Err(e @ SendError::ReplyTooLarge { bytes }) if *bytes > 0 && e.code() == "ResourceLimitExceeded")
}

/// long-parallel-runs S3: the link is open and its next request is answered.
async fn goes_on(ds: &Downstream) {
    assert_eq!(ds.closed(), None);
    let next = ds.begin(soon()).list_tools(&learn(), None).await;
    assert!(next.is_ok(), "the next request: {next:?}");
}

#[tokio::test(start_paused = true)]
async fn learn_bounds() {
    let tools = vector("rpc/tools-list.json");
    // Head: exactly 16 KiB passes, one more byte is a limit.
    for (extra, passes) in [(0, true), (1, false)] {
        let tools = tools.clone();
        let step = Step::Answer(Box::new(move |req| {
            let body = render(b"", &tools, &req["id"]);
            let len = format!("Content-Length: {}", body.len());
            let fixed = head_of(
                "200 OK",
                &["Content-Type: application/json", &len, "X-Pad: "],
            )
            .len();
            let pad = format!("X-Pad: {}", "p".repeat(HEAD_CAP + extra - fixed));
            let mut out = head_of("200 OK", &["Content-Type: application/json", &len, &pad]);
            assert_eq!(out.len(), HEAD_CAP + extra);
            out.extend_from_slice(&body);
            out
        }));
        let (r, fake, ds) = list_over(step).await;
        if passes {
            assert!(r.is_ok(), "head at its cap: {r:?}");
        } else {
            assert!(over_cap(&r), "head one over: {r:?}");
            goes_on(&ds).await;
            assert_eq!(fake.dials(), 3);
        }
    }
    // Error body: 64 KiB passes (as the downstream's error), one more byte is a limit with the receipt kept.
    for (extra, passes) in [(0, true), (1, false)] {
        let step = sized(
            "head/json-400.http",
            "rpc/error-call.json",
            ERROR_TEXT,
            ERROR_BODY_CAP + extra,
        );
        let (r, _, ds) = list_over(step).await;
        if passes {
            assert!(
                matches!(r, Err(SendError::Rpc(_))),
                "error body at its cap: {r:?}"
            );
        } else {
            assert!(over_cap(&r), "error body one over: {r:?}");
            goes_on(&ds).await;
        }
    }
    // One JSON body and one SSE event: a large reply passes, one over LINE_CAP is a limit. (The exact LINE_CAP
    // boundary is in remote.rs's own test: the guard's 1 MiB receive cap sits below it here.)
    let (r, _, _) = call_over(sized(
        "head/json-200.http",
        "rpc/call-text.json",
        TEXT,
        900_000,
    ))
    .await;
    assert!(
        matches!(r, Ok(CallToolResponse::Complete(_))),
        "a 900 KB JSON body passes"
    );
    let (r, _, _) = call_over(sse_sized(900_000)).await;
    assert!(
        matches!(r, Ok(CallToolResponse::Complete(_))),
        "a 900 KB event passes"
    );
    let (r, _, ds) = call_over(sized(
        "head/json-200.http",
        "rpc/call-text.json",
        TEXT,
        LINE_CAP + 1,
    ))
    .await;
    assert!(over_cap(&r), "a JSON body over LINE_CAP: {r:?}");
    goes_on(&ds).await;
    let (r, _, ds) = call_over(sse_sized(LINE_CAP + 1)).await;
    assert!(over_cap(&r), "an SSE event over LINE_CAP: {r:?}");
    goes_on(&ds).await;
    // Raw bytes of one request: exactly the cap passes, one more is a limit.
    for (extra, passes) in [(0, true), (1, false)] {
        let (r, _, ds) = list_over(raw_total(RAW_CAP + extra)).await;
        if passes {
            assert!(r.is_ok(), "raw total at its cap: {r:?}");
        } else {
            assert!(over_cap(&r), "raw total one over: {r:?}");
            goes_on(&ds).await;
        }
    }
    // Chunk framing counts as raw bytes: the same body passes in large chunks and is a limit in one-byte chunks.
    for (size, passes) in [(100_000, true), (200_000, false)] {
        let head = head_of(
            "200 OK",
            &[
                "Content-Type: application/json",
                "Transfer-Encoding: chunked",
            ],
        );
        let template = String::from_utf8(vector("rpc/call-text.json")).unwrap();
        let step = Step::Answer(Box::new(move |req| {
            let body = template
                .replace(TEXT, &"a".repeat(size))
                .replace("\"@id\"", &req["id"].to_string());
            [head, chunked(body.as_bytes(), 1)].concat()
        }));
        let (r, _, ds) = call_over(step).await;
        if passes {
            assert!(
                matches!(r, Ok(CallToolResponse::Complete(_))),
                "100 KB in one-byte chunks: {r:?}"
            );
        } else {
            assert!(over_cap(&r), "200 KB in one-byte chunks: {r:?}");
            goes_on(&ds).await;
        }
    }
    // A notification flood and an endless stream: the Gateway stops reading within one buffer of the cap.
    let note = vector("rpc/notification-message.json");
    let flood: String = (0..24)
        .map(|_| {
            format!(
                "data: {}\r\n\r\n",
                String::from_utf8_lossy(&note)
                    .replace("Synthetic notification.", &"a".repeat(60 * 1024))
            )
        })
        .collect();
    let (r, _, ds) = list_over(Step::Raw(
        [vector("head/sse-200.http"), flood.into_bytes()].concat(),
    ))
    .await;
    assert!(limited(&r), "a flood of notifications: {r:?}");
    goes_on(&ds).await;
    let chunk = [b": ".as_slice(), &[b'p'; 8_000], b"\r\n"].concat();
    let (r, fake, ds) = list_over(Step::Flood(vector("head/sse-200.http"), chunk)).await;
    assert!(over_cap(&r), "an endless stream: {r:?}");
    assert_eq!(ds.closed(), None);
    sleep(Duration::from_secs(1)).await;
    let flood_conn = &fake.connections()[1];
    assert!(
        flood_conn.written <= RAW_CAP + 64 * 1024 + 2 * 8192,
        "the Gateway stopped reading within one buffer of the cap: {} bytes accepted",
        flood_conn.written
    );
    assert!(flood_conn.client_dropped, "the connection was dropped");
    goes_on(&ds).await;
}

// ================================================================== L6, L7

/// True when the Gateway writes no line to the Host within `wait`.
async fn silent(h: &mut Session, wait: Duration) -> bool {
    let mut line = String::new();
    timeout(
        wait,
        tokio::io::AsyncBufReadExt::read_line(&mut h.from, &mut line),
    )
    .await
    .is_err()
}

/// Waits (on the test's clock, at most 3 s) until the fake saw connection `at` closed by the client: a dripping peer
/// only notices at its next write.
async fn dropped_within(fake: &Fake, at: usize) {
    for _ in 0..3000 {
        if fake.connections()[at].client_dropped {
            return;
        }
        sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn learn_time_cancel() {
    let json_head = |extra: &[u8]| {
        let mut b = head_of(
            "200 OK",
            &["Content-Type: application/json", "Content-Length: 5000"],
        );
        b.extend_from_slice(extra);
        b
    };
    let reply_bytes = render(
        &vector("head/json-200.http"),
        &vector("rpc/call-text.json"),
        &json!(1),
    );
    let phases = |name: &str| -> Step {
        match name {
            "connect" => Step::DialNever,
            "after the head" => Step::Hold(json_head(b"")),
            "mid-body" => Step::Hold(json_head(b"{\"jsonrpc\":\"2.0\"")),
            "slow drip" => Step::Drip(reply_bytes.clone(), Duration::from_secs(1)),
            _ => unreachable!(),
        }
    };
    let names = ["connect", "after the head", "mid-body", "slow drip"];

    // The deadline: five seconds from processing start, in every phase; the call state follows the first byte.
    for name in names {
        let (connector, fake) = scripted(vec![discover_ok(), phases(name), answered()]);
        let ds = downstream(connector);
        let started = Instant::now();
        let err = call(&ds.begin(soon()), SEARCH, json!({"query": QUERY}))
            .await
            .unwrap_err();
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(5) && waited < Duration::from_millis(5100),
            "{name}: {waited:?}"
        );
        let dispatched = name != "connect";
        assert_eq!(err, SendError::Timeout { dispatched }, "{name}");
        assert_eq!(
            err.call_state(),
            if dispatched {
                "outcome_unknown"
            } else {
                "not_dispatched"
            },
            "{name}"
        );
        assert_eq!(
            fake.requests().len(),
            if dispatched { 2 } else { 1 },
            "{name}"
        );
        if dispatched {
            dropped_within(&fake, 1).await;
            assert!(
                fake.connections()[1].client_dropped,
                "{name}: the in-flight connection was aborted"
            );
            assert_eq!(
                fake.dropped(),
                2,
                "{name}: the finished discover connection and that one, no more"
            );
        }
        assert_eq!(ds.closed(), None, "{name}: only that request ended");
        // The slot is free: the next authorized request opens a new connection and succeeds.
        let before = fake.dials();
        assert!(
            call(&ds.begin(soon()), SEARCH, json!({"query": QUERY}))
                .await
                .is_ok(),
            "{name}"
        );
        assert_eq!(fake.dials(), before + 1, "{name}");
        only_the_request_was_sent(&fake);
        assert!(
            fake.methods()
                .iter()
                .all(|m| m != "notifications/cancelled"),
            "{name}: no cancel is ever POSTed"
        );
    }

    // Host cancel (the in-flight call is dropped) at each phase: one abort, no cancel POST, nothing late changes state.
    for name in names {
        let (connector, fake) = scripted(vec![discover_ok(), phases(name), answered()]);
        let ds = downstream(connector);
        let scope = ds.begin(soon());
        let cancelled = timeout(
            Duration::from_secs(1),
            call(&scope, SEARCH, json!({"query": QUERY})),
        )
        .await;
        assert!(cancelled.is_err(), "{name}: still in flight at the cancel");
        // The scope is still live: the drop comes from the consumer loss, i.e. the guard's owed cancel line, which also
        // retires the flight. The retirement is polled first and aborts the connection; the cancel-line arm of
        // remote.rs is defense in depth that only its own unit test reaches.
        let connected = name != "connect";
        if connected {
            dropped_within(&fake, 1).await;
            assert!(
                fake.connections()[1].client_dropped,
                "{name}: the live scope's cancel line aborted the connection"
            );
        } else {
            sleep(Duration::from_secs(1)).await;
            assert_eq!(fake.dials(), 2, "{name}: no connection was ever opened");
            assert_eq!(
                fake.connections().len(),
                1,
                "{name}: no connection reached the peer, so no byte"
            );
            assert_eq!(fake.requests().len(), 1, "{name}: no request");
        }
        drop(scope);
        assert_eq!(
            fake.requests().len(),
            if connected { 2 } else { 1 },
            "{name}: no cancel request was sent"
        );
        if connected {
            assert!(
                fake.connections()[1].client_dropped,
                "{name}: the connection was dropped"
            );
            assert_eq!(
                fake.dropped(),
                2,
                "{name}: dropped once (the finished discover connection is the other)"
            );
        }
        only_the_request_was_sent(&fake);
        sleep(Duration::from_secs(10)).await;
        assert_eq!(ds.closed(), None, "{name}: an abort is not a latch");
        assert!(
            call(&ds.begin(soon()), SEARCH, json!({"query": QUERY}))
                .await
                .is_ok(),
            "{name}: a following request succeeds"
        );
        assert!(
            fake.methods()
                .iter()
                .all(|m| m != "notifications/cancelled"),
            "{name}"
        );
    }

    // Host cancel through the Host session, per phase. A cancelled request gets no response (as for synth), so no
    // code or call_state reaches the Host; the guard counts the one cancel line. The flight's retirement, polled
    // before that line in remote.rs, aborts the connection, and no cancel is ever POSTed.
    for name in names {
        let (mut h, fake) =
            host(&learn_file(), vec![discover_ok(), phases(name), answered()]).await;
        let id = h.id();
        let meta = h.meta();
        h.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "learn__microsoft_docs_search", "arguments": {"query": QUERY}, "_meta": meta}}))
            .await;
        sleep(Duration::from_secs(1)).await;
        let connected = name != "connect";
        assert_eq!(h.sent()[1], 1, "{name}: the call was released");
        assert_eq!(
            fake.requests().len(),
            if connected { 2 } else { 1 },
            "{name}: in flight"
        );
        h.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}))
            .await;
        if connected {
            dropped_within(&fake, 1).await;
            assert!(
                fake.connections()[1].client_dropped,
                "{name}: the connection was aborted once"
            );
            assert_eq!(
                fake.dropped(),
                2,
                "{name}: the finished discover connection and that one"
            );
        }
        assert!(
            silent(&mut h, Duration::from_secs(10)).await,
            "{name}: the cancelled request gets no response"
        );
        assert_eq!(h.sent()[2], 1, "{name}: the one cancel line");
        assert_eq!(fake.dials(), 2, "{name}: no new connection for a cancel");
        assert_eq!(
            fake.requests().len(),
            if connected { 2 } else { 1 },
            "{name}: no cancel POST"
        );
        only_the_request_was_sent(&fake);
        assert_eq!(h.ds.closed(), None, "{name}: an abort is not a latch");
        assert_eq!(
            h.record().codes.timeout + h.record().codes.cancelled,
            0,
            "{name}"
        );
        // The slot is free and the next call opens a new connection and succeeds.
        let next = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        assert_eq!(next["result"]["isError"], false, "{name}: {next}");
        assert_eq!(fake.dials(), 3, "{name}: a new dial");
        assert!(
            fake.methods()
                .iter()
                .all(|m| m != "notifications/cancelled"),
            "{name}"
        );
        h.close().await;
    }

    // Host deadline per phase: forty seconds, Timeout with the L7 call state.
    for name in names {
        let (mut h, fake) =
            host(&learn_file(), vec![discover_ok(), phases(name), answered()]).await;
        let started = Instant::now();
        let r = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(40) && waited < Duration::from_millis(40_100),
            "{name}: {waited:?}"
        );
        let state = if name == "connect" {
            "not_dispatched"
        } else {
            "outcome_unknown"
        };
        assert!(is_state(&r, "Timeout", Some(state)), "{name}: {r}");
        assert_eq!(h.record().codes.timeout, 1, "{name}");
        let next = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        assert_eq!(next["result"]["isError"], false, "{name}: {next}");
        assert_eq!(fake.dials(), 3, "{name}");
        h.close().await;
    }
}

// ================================================================== L8

fn vector_result(rpc: &str) -> Value {
    serde_json::from_slice::<Value>(&vector(&format!("rpc/{rpc}.json"))).unwrap()["result"].clone()
}

async fn host_call(steps: Vec<Step>) -> (Value, Session, Fake) {
    let (mut h, fake) = host(&learn_file(), steps).await;
    let r = h
        .call("learn__microsoft_docs_search", json!({"query": QUERY}))
        .await;
    (r, h, fake)
}

#[tokio::test(start_paused = true)]
async fn learn_results() {
    // Complete results reach the Host JSON-equal, with no key added; no result URL is ever requested.
    for rpc in [
        "call-text",
        "call-structured",
        "call-is-error",
        "call-urls",
        "call-text-pretty",
    ] {
        let expected = if rpc == "call-text-pretty" {
            vector_result("call-text")
        } else {
            vector_result(rpc)
        };
        let (r, mut h, fake) = host_call(vec![discover_ok(), ok(rpc), answered()]).await;
        assert_eq!(r["result"], expected, "{rpc}: {r}");
        assert_eq!(
            fake.methods(),
            ["server/discover", "tools/call"],
            "{rpc}: no request to a result URL"
        );
        let more = timeout(Duration::from_millis(100), async {
            let mut s = String::new();
            tokio::io::AsyncBufReadExt::read_line(&mut h.from, &mut s)
                .await
                .unwrap();
            s
        })
        .await;
        assert!(
            more.is_err(),
            "{rpc}: a reply is never split into several lines"
        );
        h.close().await;
    }
    // Event streams: notifications first, a reply over several data lines.
    for stream in [
        "sse/notification-then-reply.txt",
        "sse/reply-over-several-data-lines.txt",
    ] {
        let (r, h, _) = host_call(vec![discover_ok(), reply("head/sse-200.http", stream)]).await;
        assert_eq!(r["result"], vector_result("call-text"), "{stream}: {r}");
        h.close().await;
    }
    // A downstream JSON-RPC error keeps its code and drops message and data.
    let (r, h, _) = host_call(vec![
        discover_ok(),
        reply("head/json-400.http", "rpc/error-call.json"),
    ])
    .await;
    assert_eq!(
        r["error"],
        json!({"code": -32602, "message": "downstream error",
               "data": {"codemode": {"error": "DownstreamError", "call_state": "response_received"}}}),
        "{r}"
    );
    h.close().await;
    // The Gateway origin key in a downstream result is a protocol error.
    let (r, h, _) = host_call(vec![discover_ok(), ok("call-forged-origin")]).await;
    assert!(
        is_state(&r, "ProtocolError", Some("response_received")),
        "{r}"
    );
    h.close().await;
    // The 1 MiB boundary. The discover and the list are the collection step's and the call's own discover belongs to
    // its link's start, so only the call's own reply counts against the per-request receive cap. The line delimiter counts too: a reply line one byte under the cap
    // reaches the Host whole, a line of the cap itself is ResourceLimitExceeded and never truncated.
    let cap = codemode_gateway::guard::RESPONSE_CAP;
    for (size, passes) in [(cap - 1, true), (cap, false)] {
        let (mut h, _) = host(
            &learn_file(),
            vec![
                discover_ok(),
                sized("head/json-200.http", "rpc/call-text.json", TEXT, size),
            ],
        )
        .await;
        let r = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        if passes {
            assert_eq!(r.to_string().len(), cap - 1, "the whole reply, nothing cut");
            assert_eq!(r["result"]["isError"], false);
            let text = r["result"]["content"][0]["text"].as_str().unwrap();
            assert!(
                text.len() > size - 200 && text.bytes().all(|b| b == b'a'),
                "not truncated"
            );
        } else {
            assert_eq!(
                common::gateway_error(&r),
                (
                    "ResourceLimitExceeded".to_owned(),
                    Some("outcome_unknown".to_owned())
                ),
                "{}",
                &r.to_string()[..300]
            );
        }
        h.close().await;
    }
}

// ================================================================== L9

// The L9 surfaces observable here are every Host line, the record and the Debug text of the record. The Gateway's
// stderr is not observable in the harness (the session has no console sink), so it is not asserted.
const CANARIES: [&str; 5] = [
    "CANARY-BODY-MESSAGE",
    "CANARY-BODY-DATA",
    "CANARY-STATUS-TEXT",
    "CANARY-HEADER-VALUE",
    "CANARY-CONNECTOR-ERROR",
];

#[tokio::test(start_paused = true)]
async fn learn_diagnostics() {
    let cases: Vec<(&str, Vec<Step>)> = vec![
        // Canary in the error body (message and data), under a canary status line and header: delivered, then dropped.
        (
            "body, status and header",
            vec![
                discover_ok(),
                reply("head/json-500-canary.http", "rpc/error-canary.json"),
            ],
        ),
        // The same status line and header on a reply the Gateway must refuse.
        (
            "status and header on a violation",
            vec![
                discover_ok(),
                reply("head/json-500-canary.http", "rpc/call-text.json"),
            ],
        ),
        // A connector error with canary text.
        (
            "connector error",
            vec![discover_ok(), Step::Refuse("CANARY-CONNECTOR-ERROR".into())],
        ),
    ];
    for (why, steps) in cases {
        let (mut h, fake) = host(&learn_file(), steps).await;
        let r = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        let mut seen = r.to_string();
        match why {
            "body, status and header" => {
                // The positive side: the downstream's own code reached the Host, so the canary body was delivered
                // to the Gateway and then dropped, not refused earlier.
                assert_eq!(r["error"]["code"], -32603, "{r}");
                assert_eq!(r["error"]["message"], "downstream error", "{r}");
            }
            "status and header on a violation" => {
                assert!(
                    r.get("error").is_some() || r["result"]["isError"] == true,
                    "{r}"
                );
                assert_eq!(fake.dials(), 2);
            }
            _ => assert!(
                is_state(&r, "ServerUnavailable", Some("not_dispatched")),
                "{r}"
            ),
        }
        seen.push_str(&format!("{:?}", h.record()));
        for canary in CANARIES {
            assert!(
                !seen.contains(canary),
                "{why}: {canary} reached Gateway output: {seen}"
            );
        }
        assert!(
            fake.dials() <= 2,
            "{why}: nothing but the one connector was used"
        );
        h.close().await;
    }
}

// ------------------------------------------ several open requests per link (long-parallel-runs S3)

/// The same search query, told apart by its text.
async fn search(
    scope: &codemode_gateway::downstream::RequestScope<'_>,
    query: &str,
) -> Result<CallToolResponse, SendError> {
    call(scope, SEARCH, json!({"query": query})).await
}

/// Starts `work` a moment later, so that the first caller's POST takes the first script step.
async fn later<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::sleep(Duration::from_millis(1)).await;
    work.await
}

/// One POST per open request, each on its own connection: an unanswered one holds no other, and dropping it drops its
/// own connection alone.
#[tokio::test(start_paused = true)]
async fn learn_posts_run_at_the_same_time() {
    let (connector, fake) = scripted(vec![discover_ok(), Step::Hold(Vec::new()), answered()]);
    let ds = downstream(connector);
    let (a, b) = (ds.begin(soon()), ds.begin(soon()));
    let mut held = Box::pin(search(&a, "held"));
    let out = tokio::select! {
        biased;
        _ = &mut held => panic!("unanswered"),
        out = search(&b, "answered") => out,
    };
    assert!(out.is_ok(), "{out:?}");
    assert_eq!(fake.requests().len(), 3);
    assert_eq!(fake.dropped(), 2, "the discover and the answered call");
    drop(held);
    dropped_within(&fake, 1).await;
    assert_eq!(ds.closed(), None, "one cancelled call closes nothing");
}

/// A reply over a cap ends its own call only: the other open call still waits and the next one is answered.
#[tokio::test(start_paused = true)]
async fn learn_a_cap_on_one_post_fails_only_that_call() {
    let (connector, fake) = scripted(vec![
        discover_ok(),
        Step::Hold(Vec::new()),
        raw_total(RAW_CAP + 1),
        answered(),
    ]);
    let ds = downstream(connector);
    let (a, b) = (ds.begin(soon()), ds.begin(soon()));
    let mut held = Box::pin(search(&a, "held"));
    let large = tokio::select! {
        biased;
        _ = &mut held => panic!("unanswered"),
        out = later(search(&b, "large")) => out,
    };
    assert!(over_cap(&large), "{large:?}");
    assert_eq!(large.unwrap_err().call_state(), "outcome_unknown");
    let again = search(&b, "again").await;
    assert!(again.is_ok(), "{again:?}");
    assert_eq!(ds.closed(), None);
    assert_eq!(fake.dropped(), 3, "the held call keeps its connection");
    assert_eq!(fake.requests().len(), 4, "nothing is retried or cancelled");
}

/// A 404 to a request that carried a session ID closes the link: both open calls end as unknown.
#[tokio::test(start_paused = true)]
async fn learn_a_session_loss_ends_every_open_call() {
    let initialize = Step::Answer(Box::new(|req| {
        let body = json!({"jsonrpc": "2.0", "id": req["id"], "result": {
            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
            "serverInfo": {"name": "session", "version": "1"}}})
        .to_string();
        let mut out = head_of(
            "200 OK",
            &[
                "Content-Type: application/json",
                "Mcp-Session-Id: synthetic-session",
                &format!("Content-Length: {}", body.len()),
            ],
        );
        out.extend_from_slice(body.as_bytes());
        out
    }));
    let empty = |status: &str| Step::Raw(head_of(status, &["Content-Length: 0"]));
    let (connector, fake) = scripted(vec![
        empty("400 Bad Request"),
        initialize,
        empty("202 Accepted"),
        Step::Hold(Vec::new()),
        empty("404 Not Found"),
    ]);
    let ds = downstream(connector);
    let (a, b) = (ds.begin(soon()), ds.begin(soon()));
    let (one, two) = tokio::join!(search(&a, "held"), later(search(&b, "lost")));
    for out in [one, two] {
        assert_eq!(out.unwrap_err().call_state(), "outcome_unknown");
    }
    assert_eq!(ds.closed(), Some(SynthClose::Exited));
    assert_eq!(fake.requests().len(), 5, "nothing is retried");
}

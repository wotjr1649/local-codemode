//! m4-learn-readonly acceptance rows (spec L1 to L9): the Learn leg against the fake server of
//! `support/learn_fake.rs` over in-memory streams, with the approved golden vectors of `vectors/learn/`. Nothing here
//! names the production connector or opens a socket; the downstream is always `Launch::Remote` over the fake.
//!
//! Counters are the fake's own log, never the Gateway's. A row that asserts an absence carries its positive counterpart
//! through the same route in the same test.

#![allow(dead_code)]

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration, Target};
use codemode_gateway::downstream::{Downstream, Launch, SendError};
use codemode_gateway::guard::{LINE_CAP, SynthClose};
use codemode_gateway::job::UncontainedJob;
use codemode_gateway::remote::Connector;
use codemode_gateway::settings::{Configuration, Host, Mode};
use codemode_gateway::start::StartError;
use rmcp::model::{CallToolRequestParams, CallToolResponse, ProtocolVersion};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use harness::{Rev, Session, is_state};
use learn_fake::{
    Fake, Step, bare, chunked, fake as scripted, fake_with as scripted_with, head_of, render,
    reply, reply_with_id, vector,
};

use codemode_gateway::spawn::HoldDirectory;
#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/learn_fake.rs"]
mod learn_fake;
#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;

const QUERY: &str = "System.Byte.MaxValue Field";
const URLS: [&str; 3] = [
    "https://learn.microsoft.com/en-us/dotnet/api/system.byte.maxvalue?view=net-10.0",
    "https://learn.microsoft.com/en-us/dotnet/api/system.int16.maxvalue?view=net-10.0",
    "https://learn.microsoft.com/en-us/dotnet/api/system.uint16.maxvalue?view=net-10.0",
];
const SEARCH: &str = "microsoft_docs_search";
const FETCH: &str = "microsoft_docs_fetch";
const GRANTS: [&str; 4] = [
    "learn-search",
    "learn-fetch-byte",
    "learn-fetch-int16",
    "learn-fetch-uint16",
];
/// remote.rs limits (spec L4), mirrored: the head, the error body and the raw bytes of one request.
const HEAD_CAP: usize = 16 * 1024;
const ERROR_BODY_CAP: usize = 64 * 1024;
const RAW_CAP: usize = 1024 * 1024 + HEAD_CAP + ERROR_BODY_CAP;

// ------------------------------------------------------------------ settings and registration

fn file(user: &[&str], hosts: &[&str], profile: &[&str], server: &[&str]) -> Value {
    json!({
        "version": 2,
        "user": user,
        "hosts": {"codex": hosts, "claude-code": hosts},
        "profiles": {"h": {"host": "claude-code", "mode": "H", "record": false, "allow": profile}},
        "servers": [{"server_id": "learn", "allow": server}],
    })
}

fn learn_file() -> Value {
    file(&GRANTS, &GRANTS, &GRANTS, &GRANTS)
}

/// The settings snapshot of `value` through the one loader, from a private test root (never a trusted path).
fn load(value: &Value) -> Result<Configuration, StartError> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let root = PrivateRoot::new(&format!("learn-{}", N.fetch_add(1, Ordering::SeqCst)));
    fs::create_dir_all(root.join(".local").join("config")).unwrap();
    fs::write(
        root.join(".local").join("config").join("gateway.json"),
        value.to_string(),
    )
    .unwrap();
    Configuration::load(&root)
}

fn registration(value: &Value) -> Registration {
    load(value).unwrap().registration("h").unwrap()
}

fn principal() -> Principal {
    Principal {
        mode: Mode::H,
        host: Host::ClaudeCode,
    }
}

fn downstream_of(value: &Value, connector: Connector) -> Downstream {
    Downstream::new(
        registration(value),
        principal(),
        Arc::new(UncontainedJob),
        Launch::Remote(connector),
    )
}

fn downstream(connector: Connector) -> Downstream {
    downstream_of(&learn_file(), connector)
}

async fn host(value: &Value, steps: Vec<Step>) -> (Session, Fake) {
    let (connector, fake) = scripted(steps);
    let session = harness::session(
        Mode::H,
        Rev::Modern,
        registration(value),
        Launch::Remote(connector),
    )
    .await;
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
    // The valid file starts and selects learn.
    let cfg = load(&learn_file()).unwrap();
    assert!(cfg.v2());
    assert!(cfg.registration("h").unwrap().learn());

    let mut cases: Vec<(&str, Value)> = Vec::new();
    for (name, value) in [
        ("endpoint", json!("https://example.invalid/")),
        ("url", json!("https://example.invalid/")),
        ("redirect", json!(true)),
        ("proxy", json!("http://example.invalid:8080")),
        ("headers", json!({"X-Synthetic": "1"})),
        ("auth", json!("token")),
    ] {
        let mut f = learn_file();
        f["servers"][0][name] = value.clone();
        cases.push((name, f));
    }
    let mut top = learn_file();
    top["endpoint"] = json!("https://example.invalid/");
    cases.push(("endpoint at the top", top));
    cases.push((
        "unknown grant",
        file(
            &GRANTS,
            &GRANTS,
            &GRANTS,
            &["learn-search", "learn-fetch-int32"],
        ),
    ));
    cases.push((
        "duplicate grant",
        file(&GRANTS, &GRANTS, &GRANTS, &["learn-search", "learn-search"]),
    ));
    let mut g = learn_file();
    g["profiles"]["g"] =
        json!({"host": "claude-code", "mode": "G", "record": false, "allow": ["learn-search"]});
    cases.push(("learn in a G profile list", g));
    cases.push((
        "run-fixed in the server list",
        file(&GRANTS, &GRANTS, &GRANTS, &["run-fixed"]),
    ));
    cases.push((
        "run-fixed in an H list",
        file(&GRANTS, &GRANTS, &["run-fixed"], &GRANTS),
    ));
    let mut two = learn_file();
    two["servers"] = json!([
        {"server_id": "learn", "allow": GRANTS},
        {"server_id": "synth", "allow": ["echo-synthetic"]}
    ]);
    cases.push(("two servers", two));
    let mut other = learn_file();
    other["servers"][0]["server_id"] = json!("learn2");
    cases.push(("another server ID", other));
    cases.push((
        "version 1 naming learn",
        json!({"version": 1, "profiles": {}, "servers": [{"server_id": "learn", "allow": [SEARCH]}]}),
    ));
    for (why, value) in cases {
        let want = if why == "duplicate grant" {
            StartError::SettingsDuplicate
        } else {
            StartError::SettingsInvalid
        };
        assert_eq!(
            load(&value).err(),
            Some(want),
            "{why}: refused for its own reason"
        );
    }

    // A G profile with no Learn grant, and the unchanged synth files, still start.
    let mut g_ok = learn_file();
    g_ok["profiles"]["g"] =
        json!({"host": "claude-code", "mode": "G", "record": false, "allow": []});
    assert!(
        load(&g_ok).is_ok(),
        "a G list without a Learn grant is valid"
    );
    let synth_v2 = json!({
        "version": 2, "user": ["echo-synthetic"], "hosts": {"codex": ["echo-synthetic"], "claude-code": ["echo-synthetic"]},
        "profiles": {"h": {"host": "claude-code", "mode": "H", "record": false, "allow": ["echo-synthetic"]}},
        "servers": [{"server_id": "synth", "allow": ["echo-synthetic"]}],
    });
    let synth = load(&synth_v2).unwrap();
    assert!(synth.v2() && !synth.registration("h").unwrap().learn());
    let v1 = json!({"version": 1, "profiles": {"h": {"mode": "H", "host": "codex", "record": false}},
        "servers": [{"server_id": "synth", "allow": ["echo"]}]});
    let v1 = load(&v1).unwrap();
    assert!(!v1.v2() && !v1.registration("h").unwrap().learn());
}

// ================================================================== L2

#[tokio::test(start_paused = true)]
async fn learn_grants() {
    // Every denial: zero connections, the one denial. Then the same route allows the exact tuples.
    let (connector, fake) = scripted(vec![
        discover_ok(),
        answered(),
        answered(),
        answered(),
        answered(),
    ]);
    let ds = downstream(connector);
    let scope = ds.begin(soon());
    let mut refused: Vec<(&str, Target, CallToolRequestParams)> = vec![
        (
            "code sample tool",
            tool("microsoft_code_sample_search"),
            params("microsoft_code_sample_search", json!({"query": QUERY})),
        ),
        ("unlisted name", tool("other"), params("other", json!({}))),
        ("no arguments", tool(SEARCH), params(SEARCH, json!({}))),
        (
            "extra argument",
            tool(SEARCH),
            params(SEARCH, json!({"query": QUERY, "limit": 1})),
        ),
        (
            "null argument",
            tool(SEARCH),
            params(SEARCH, json!({"query": null})),
        ),
        (
            "number argument",
            tool(SEARCH),
            params(SEARCH, json!({"query": 1})),
        ),
        (
            "search value as url",
            tool(FETCH),
            params(FETCH, json!({"url": QUERY})),
        ),
        (
            "url as query",
            tool(SEARCH),
            params(SEARCH, json!({"query": URLS[0]})),
        ),
        (
            "key of the other tool",
            tool(SEARCH),
            params(SEARCH, json!({"url": URLS[0]})),
        ),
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
    let mut args = vec![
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
    for (why, name, key, value) in args {
        refused.push((why, tool(name), params(name, json!({ key: value }))));
    }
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

    // The positive counterpart through the same route.
    for (name, args) in tuples() {
        assert!(call(&scope, name, args).await.is_ok(), "{name}");
    }
    assert_eq!(
        fake.methods(),
        [
            "server/discover",
            "tools/call",
            "tools/call",
            "tools/call",
            "tools/call"
        ]
    );

    // Five factors: a grant must be in every layer (user, Host, profile, server) to be effective.
    for (i, (name, args)) in tuples().into_iter().enumerate() {
        let without =
            |g: &str| -> Vec<&str> { GRANTS.iter().copied().filter(|x| *x != g).collect() };
        let omit = without(GRANTS[i]);
        for layer in ["none", "user", "host", "profile", "server"] {
            let pick = |l: &str| -> Vec<&str> {
                if l == layer {
                    omit.clone()
                } else {
                    GRANTS.to_vec()
                }
            };
            let value = file(
                &pick("user"),
                &pick("host"),
                &pick("profile"),
                &pick("server"),
            );
            let (connector, fake) = scripted(vec![discover_ok(), answered()]);
            let ds = downstream_of(&value, connector);
            let scope = ds.begin(soon());
            let result = call(&scope, name, args.clone()).await;
            if layer == "none" {
                assert!(result.is_ok(), "{name}: every layer holds the grant");
                assert_eq!(fake.dials(), 2);
            } else {
                assert_eq!(
                    result.unwrap_err(),
                    SendError::Denied,
                    "{name} without {layer}"
                );
                assert_eq!(fake.dials(), 0, "{name} without {layer}");
            }
        }
    }
}

// ================================================================== L3

fn compiled_tools(list: &Value) -> Value {
    list["result"]["tools"].clone()
}

#[tokio::test(start_paused = true)]
async fn learn_projection() {
    // Hostile upstream text is never published: a clean and a hostile listing project to the same two tools.
    let (mut h, fake) = host(
        &learn_file(),
        vec![discover_ok(), listed(), ok("tools-list-hostile")],
    )
    .await;
    let clean = h.list().await;
    let hostile = h.list().await;
    let tools = compiled_tools(&clean);
    assert_eq!(
        tools,
        compiled_tools(&hostile),
        "no upstream text is published"
    );
    let names: Vec<_> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].clone())
        .collect();
    assert_eq!(
        names,
        [
            json!("learn__microsoft_docs_search"),
            json!("learn__microsoft_docs_fetch")
        ]
    );
    assert_eq!(
        tools[0]["inputSchema"],
        json!({"type": "object", "properties": {"query": {"type": "string", "enum": [QUERY]}},
               "required": ["query"], "additionalProperties": false})
    );
    assert_eq!(
        tools[1]["inputSchema"],
        json!({"type": "object", "properties": {"url": {"type": "string", "enum": URLS}},
               "required": ["url"], "additionalProperties": false})
    );
    let text = tools.to_string();
    for banned in [
        "HOSTILE",
        "Synthetic",
        "microsoft_code_sample_search",
        "example.invalid",
        "annotations",
        "icons",
        "_meta",
    ] {
        assert!(!text.contains(banned), "{banned} in {text}");
    }
    // Nothing is cached: each Host list sent its own downstream list (one discover, two lists).
    assert_eq!(
        fake.methods(),
        ["server/discover", "tools/list", "tools/list"]
    );
    // No Mcp-Param-* or other header: each request is exactly the approved bytes.
    assert_eq!(fake.requests()[..2], [req("1-discover"), req("2-list")]);
    h.close().await;

    // A narrowed registration publishes only its effective tool.
    let only_search = file(&GRANTS[..1], &GRANTS[..1], &GRANTS[..1], &GRANTS[..1]);
    let (mut h, _) = host(&only_search, vec![discover_ok(), listed()]).await;
    let names: Vec<_> = compiled_tools(&h.list().await)
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].clone())
        .collect();
    assert_eq!(names, [json!("learn__microsoft_docs_search")]);
    h.close().await;

    // A catalog mismatch invalidates the binding for the process: the Host sees the error, and no rediscovery,
    // no second list and no stale list follows.
    for (why, bad) in [
        ("missing tool", "tools-list-missing"),
        ("duplicate tool", "tools-list-duplicate"),
        ("changed tool (not object-rooted)", "tools-list-not-object"),
        ("x-mcp-header annotation", "tools-list-x-mcp-header"),
    ] {
        let (mut h, fake) = host(
            &learn_file(),
            vec![discover_ok(), ok(bad), listed(), listed()],
        )
        .await;
        let first = h.list().await;
        assert_eq!(
            first["error"]["data"]["codemode"]["error"], "MetadataChanged",
            "{why}: {first}"
        );
        assert_eq!(fake.dials(), 2, "{why}");
        let second = h.list().await;
        assert_eq!(
            second["error"]["data"]["codemode"]["error"], "ServerUnavailable",
            "{why}: latched: {second}"
        );
        assert_eq!(fake.dials(), 2, "{why}: no rediscovery, no new list");
        let call = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        assert!(
            is_state(&call, "ServerUnavailable", Some("not_dispatched")),
            "{why}: {call}"
        );
        assert_eq!(
            fake.dials(),
            2,
            "{why}: nothing is sent after the invalidation"
        );
        h.close().await;
    }

    // An unexpected tools/list_changed ends the request and invalidates the binding the same way.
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
    assert!(again.is_err(), "the binding stays invalidated");
    assert_eq!(fake.dials(), 2, "no rediscovery");
}

// ================================================================== L5

fn assert_closed_set(fake: &Fake) {
    for r in fake.requests() {
        assert!(
            r.starts_with(b"POST /api/mcp HTTP/1.1\r\n"),
            "only POST /api/mcp is ever sent"
        );
    }
    let methods = fake.methods();
    assert!(
        methods
            .iter()
            .all(|m| ["server/discover", "tools/list", "tools/call"].contains(&m.as_str())),
        "{methods:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn learn_negotiation() {
    // The modern fake binds: exactly one discover, then the work.
    let (connector, fake) = scripted(vec![discover_ok(), listed()]);
    let ds = downstream(connector);
    assert!(ds.begin(soon()).list_tools(&learn(), None).await.is_ok());
    assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2026_07_28));
    assert_eq!(fake.methods(), ["server/discover", "tools/list"]);
    assert_eq!(fake.requests()[0], req("1-discover"));

    // Every other answer to the one discover ends the start as ProtocolError and closes the binding.
    for (why, head, rpc) in [
        (
            "legacy-only (non-modern JSON-RPC error)",
            "head/json-400.http",
            "rpc/error-method-not-found.json",
        ),
        (
            "legacy-only under 200",
            "head/json-200.http",
            "rpc/error-method-not-found.json",
        ),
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
        assert_closed_set(&fake);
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
        ("401", bare("head/status-401.http")),
        ("429", bare("head/status-429.http")),
        (
            "503 with Retry-After",
            bare("head/status-503-retry-after.http"),
        ),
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

    // 404 has no JSON-RPC body: an ordinary outcome_unknown, and the violation latches the binding (no session to
    // re-establish, no re-discover, no re-initialize).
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
    assert_eq!(
        ds.closed(),
        Some(SynthClose::Transport),
        "404 latches the binding"
    );
    let later = call(&ds.begin(soon()), SEARCH, json!({"query": QUERY}))
        .await
        .unwrap_err();
    assert_eq!(later, SendError::Unavailable);
    assert_eq!(fake.requests().len(), 2, "no second POST, no re-discover");
    assert_eq!(fake.methods(), ["server/discover", "tools/call"]);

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
    let (connector, fake) = scripted(vec![discover_ok(), step]);
    let ds = downstream(connector);
    let r = ds.begin(soon()).list_tools(&learn(), None).await;
    (r, fake, ds)
}

async fn call_over(step: Step) -> (Result<CallToolResponse, SendError>, Fake, Downstream) {
    let (connector, fake) = scripted(vec![discover_ok(), step]);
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
            assert!(limited(&r), "head one over: {r:?}");
            assert_eq!(ds.closed(), Some(SynthClose::Transport));
            assert_eq!(fake.dials(), 2);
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
            assert!(limited(&r), "error body one over: {r:?}");
            assert_eq!(ds.closed(), Some(SynthClose::Transport));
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
    assert!(limited(&r), "a JSON body over LINE_CAP: {r:?}");
    assert_eq!(ds.closed(), Some(SynthClose::Transport));
    let (r, _, _) = call_over(sse_sized(LINE_CAP + 1)).await;
    assert!(limited(&r), "an SSE event over LINE_CAP: {r:?}");
    // Raw bytes of one request: exactly the cap passes, one more is a limit.
    for (extra, passes) in [(0, true), (1, false)] {
        let (r, _, _) = list_over(raw_total(RAW_CAP + extra)).await;
        if passes {
            assert!(r.is_ok(), "raw total at its cap: {r:?}");
        } else {
            assert!(limited(&r), "raw total one over: {r:?}");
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
        let (r, _, _) = call_over(step).await;
        if passes {
            assert!(
                matches!(r, Ok(CallToolResponse::Complete(_))),
                "100 KB in one-byte chunks: {r:?}"
            );
        } else {
            assert!(limited(&r), "200 KB in one-byte chunks: {r:?}");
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
    let (r, _, _) = list_over(Step::Raw(
        [vector("head/sse-200.http"), flood.into_bytes()].concat(),
    ))
    .await;
    assert!(limited(&r), "a flood of notifications: {r:?}");
    let chunk = [b": ".as_slice(), &[b'p'; 8_000], b"\r\n"].concat();
    let (r, fake, ds) = list_over(Step::Flood(vector("head/sse-200.http"), chunk)).await;
    assert!(limited(&r), "an endless stream: {r:?}");
    assert_eq!(ds.closed(), Some(SynthClose::Transport));
    sleep(Duration::from_secs(1)).await;
    let flood_conn = &fake.connections()[1];
    assert!(
        flood_conn.written <= RAW_CAP + 64 * 1024 + 2 * 8192,
        "the Gateway stopped reading within one buffer of the cap: {} bytes accepted",
        flood_conn.written
    );
    assert!(flood_conn.client_dropped, "the connection was dropped");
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
        // retires the flight (remote.rs consumes the line as the abort; its own unit test isolates that arm).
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
    // code or call_state reaches the Host; the guard counts the one cancel line, which remote.rs consumes as the
    // abort and never POSTs.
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

    // Host deadline per phase: five seconds, Timeout with the L7 call state.
    for name in names {
        let (mut h, fake) =
            host(&learn_file(), vec![discover_ok(), phases(name), answered()]).await;
        let started = Instant::now();
        let r = h
            .call("learn__microsoft_docs_search", json!({"query": QUERY}))
            .await;
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(5) && waited < Duration::from_millis(5100),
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
    // The 1 MiB boundary. The discover and the list happen in earlier Host requests, so only the call's own reply
    // counts against the per-request receive cap. The line delimiter counts too: a reply line one byte under the cap
    // reaches the Host whole, a line of the cap itself is ResourceLimitExceeded and never truncated.
    let cap = codemode_gateway::guard::RESPONSE_CAP;
    for (size, passes) in [(cap - 1, true), (cap, false)] {
        let (mut h, _) = host(
            &learn_file(),
            vec![
                discover_ok(),
                listed(),
                sized("head/json-200.http", "rpc/call-text.json", TEXT, size),
            ],
        )
        .await;
        h.list().await;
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

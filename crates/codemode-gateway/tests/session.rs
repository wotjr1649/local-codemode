//! P4b session Streamable HTTP acceptance rows (spec S1 to S5): the legacy session leg against the in-memory session
//! server of `support/session_fake.rs` over in-memory streams only. Nothing here names the production connector or opens a
//! socket; the downstream is always `Launch::Remote` over the fake. Counters are the fake's own log, never the Gateway's.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration, Target};
use codemode_gateway::downstream::{Downstream, RequestScope, SendError};
use codemode_gateway::guard::SynthClose;
use codemode_gateway::job::UncontainedJob;
use codemode_gateway::remote::Connector;
use codemode_gateway::settings::Mode;
use rmcp::model::{CallToolRequestParams, CallToolResponse};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use harness::{Rev, Session};

use learn_fake::{Fake, LEARN_URL, Step, fake as scripted, head_of, header, launch};
use session_fake::{
    CANARY, Ids, cut_noting, init_reply, json_reply, legacy_405, resumed, rpc, sse_cut, start,
    status, vector,
};

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/learn_fake.rs"]
mod learn_fake;
#[path = "support/session_fake.rs"]
mod session_fake;

const QUERY: &str = "System.Byte.MaxValue Field";
const SEARCH: &str = "microsoft_docs_search";

// ------------------------------------------------------------------ setup

fn registration() -> Registration {
    let file = json!({"version": 3, "servers": {"learn": common::http(LEARN_URL, Some(&[SEARCH, "microsoft_docs_fetch"]))}});
    let config = common::select(&file.to_string(), None, None).unwrap();
    Registration::from(config.registry(|_| None))
}

fn downstream(connector: Connector) -> Downstream {
    Downstream::new(
        registration(),
        Principal { mode: Mode::H },
        Arc::new(UncontainedJob),
        launch(connector),
    )
}

fn learn() -> Target {
    Target::Server("learn".into())
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(40)
}

async fn list(ds: &Downstream) -> Result<(), SendError> {
    ds.begin(later())
        .list_tools(&learn(), None)
        .await
        .map(|_| ())
}

async fn call(scope: &RequestScope<'_>) -> Result<CallToolResponse, SendError> {
    let mut params = CallToolRequestParams::new(SEARCH.to_owned());
    params.arguments = json!({"query": QUERY}).as_object().cloned();
    scope
        .call_tool(&Target::Tool("learn".into(), SEARCH.into()), params)
        .await
}

async fn work(ds: &Downstream) -> Result<CallToolResponse, SendError> {
    call(&ds.begin(later())).await
}

/// The `Mcp-Method` of each request ("" for the ones that have none), in order.
fn methods(fake: &Fake) -> Vec<String> {
    fake.methods()
}

/// The JSON-RPC method of each complete request body, in order ("GET" for a resume).
fn verbs(fake: &Fake) -> Vec<String> {
    fake.requests()
        .iter()
        .map(|r| {
            if r.starts_with(b"GET ") {
                return "GET".to_owned();
            }
            let body: Value = serde_json::from_slice(learn_fake::body(r)).unwrap_or(Value::Null);
            body["method"].as_str().unwrap_or("").to_owned()
        })
        .collect()
}

fn text(request: &[u8]) -> String {
    String::from_utf8_lossy(request).into_owned()
}

fn caps(err: &SendError) -> (&'static str, &'static str) {
    (err.code(), err.call_state())
}

// ------------------------------------------------------------------ vectors

#[test]
fn session_vectors_are_the_approved_set() {
    vector("README.md");
}

#[tokio::test(start_paused = true)]
async fn session_requests_match_the_vectors() {
    let exact = |got: &[u8], name: &str| assert_eq!(text(got), text(&vector(name)), "{name}");
    // 2025-11-25 with a session: initialize, initialized, a call cut after a priming event, the resume GET.
    let mut steps = start("2025-11-25", Some(CANARY));
    let ids = Ids::default();
    steps.push(cut_noting("id: 7\nretry: 0\ndata:\n\n", &ids));
    steps.push(resumed(&ids, "", "call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    work(&ds).await.unwrap();
    let r = fake.requests();
    assert_eq!(
        verbs(&fake),
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/call",
            "GET"
        ]
    );
    exact(&r[1], "request/1-initialize.http");
    exact(&r[2], "request/2-initialized-2025-11-25.http");
    exact(&r[3], "request/3-call-2025-11-25.http");
    exact(&r[4], "request/4-resume-get-2025-11-25.http");
    // 2025-06-18 without a session: a list.
    let mut steps = start("2025-06-18", None);
    steps.push(rpc("tools-list"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    list(&ds).await.unwrap();
    exact(
        &fake.requests()[3],
        "request/5-list-2025-06-18-no-session.http",
    );
    // 2025-03-26 with a session: no version header.
    let mut steps = start("2025-03-26", Some(CANARY));
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    work(&ds).await.unwrap();
    let r = fake.requests();
    exact(&r[2], "request/6-initialized-2025-03-26.http");
    exact(&r[3], "request/7-call-2025-03-26.http");
}

// ------------------------------------------------------------------ S1: era detection and the start boundary

fn discover_answer(status: &str, body: &str) -> Step {
    Step::Raw(json_reply(status, &[], body))
}

/// A JSON-RPC error with `code` under the id of the request it answers.
fn discover_error(status: &str, code: i64) -> Step {
    let status = status.to_owned();
    Step::Answer(Box::new(move |req| {
        let body = json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": code, "message": "SERVER-TEXT-CANARY"}});
        json_reply(&status, &[], &body.to_string())
    }))
}

/// A legacy signal starts the legacy negotiation; the made line carries no server text.
#[tokio::test(start_paused = true)]
async fn legacy_fallback_rows() {
    let rows: Vec<(&str, Step)> = vec![
        ("405 empty", legacy_405()),
        ("400 empty", status("400 Bad Request")),
        (
            "400 html",
            Step::Raw(
                head_of(
                    "400 Bad Request",
                    &["Content-Type: text/html", "Content-Length: 12"],
                )
                .into_iter()
                .chain(b"<html></html>".iter().copied().take(12))
                .collect(),
            ),
        ),
        (
            "400 json object",
            discover_answer("400 Bad Request", "{\"a\":1}"),
        ),
        (
            "400 json primitive",
            discover_answer("400 Bad Request", "5"),
        ),
        (
            "400 unrelated rpc error",
            discover_error("400 Bad Request", -32603),
        ),
        ("400 -32601", discover_error("400 Bad Request", -32601)),
        (
            "405 -32601",
            discover_error("405 Method Not Allowed", -32601),
        ),
        ("200 -32601", discover_error("200 OK", -32601)),
    ];
    for (name, discover) in rows {
        let mut steps = vec![discover];
        steps.extend(start("2025-11-25", Some(CANARY)).into_iter().skip(1));
        steps.push(rpc("tools-list"));
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        list(&ds).await.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            verbs(&fake),
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list"
            ],
            "{name}"
        );
        assert!(ds.closed().is_none(), "{name}");
    }
}

/// Not a legacy signal and no modern rejection: a failed start, restartable, with no `initialize`.
#[tokio::test(start_paused = true)]
async fn other_discover_outcomes_are_failed_starts() {
    let rows: Vec<(&str, Step)> = vec![
        ("404 empty", status("404 Not Found")),
        ("404 -32601", discover_error("404 Not Found", -32601)),
        ("401", status("401 Unauthorized")),
        ("403", status("403 Forbidden")),
        ("429", status("429 Too Many Requests")),
        ("503", status("503 Service Unavailable")),
        ("200 other code", discover_error("200 OK", -32603)),
        ("connect", Step::Refuse("refused".into())),
    ];
    for (name, discover) in rows {
        let (connector, fake) = scripted(vec![discover, rpc("tools-list")]);
        let ds = downstream(connector);
        let err = list(&ds).await.unwrap_err();
        assert_eq!(err, SendError::Unavailable, "{name}");
        assert_eq!(
            ds.closed(),
            Some(SynthClose::Exited),
            "{name}: restartable, no latch"
        );
        assert!(!verbs(&fake).iter().any(|v| v == "initialize"), "{name}");
    }
}

/// A modern server answering after the SDK's 10 s fallback, or never: the fallback `initialize` is refused and sent as
/// no byte at all.
#[tokio::test(start_paused = true)]
async fn no_initialize_without_a_legacy_signal() {
    let late = |gap_ms: u64| {
        let mut bytes = Vec::new();
        let step = vec![Step::Drip(
            {
                bytes.extend_from_slice(&json_reply(
                    "200 OK",
                    &[],
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}",
                ));
                bytes
            },
            Duration::from_millis(gap_ms),
        )];
        step
    };
    for (name, steps) in [
        ("a reply after 10 s", late(500)),
        ("no reply", vec![Step::Hold(Vec::new())]),
    ] {
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        let err = list(&ds).await.unwrap_err();
        assert_eq!(err, SendError::Unavailable, "{name}");
        assert_eq!(
            fake.dials(),
            1,
            "{name}: one discover POST and no initialize POST"
        );
        assert_eq!(
            ds.closed(),
            Some(SynthClose::Exited),
            "{name}: a failed start, no latch"
        );
    }
}

// ------------------------------------------------------------------ S1 revisions, S2 head and session

#[tokio::test(start_paused = true)]
async fn http_session_revisions_negotiate() {
    for version in ["2025-11-25", "2025-06-18", "2025-03-26"] {
        let mut steps = start(version, Some(CANARY));
        steps.push(rpc("tools-list"));
        steps.push(rpc("call-text"));
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        list(&ds)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e:?}"));
        work(&ds)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e:?}"));
        let r = fake.requests();
        for later in &r[3..] {
            let head = text(later);
            assert!(
                head.contains(&format!("Mcp-Session-Id: {CANARY}\r\n")),
                "{version}"
            );
            assert!(
                !head.contains("Mcp-Method"),
                "{version}: a legacy head carries no Mcp-Method"
            );
            assert_eq!(
                head.contains(&format!("MCP-Protocol-Version: {version}\r\n")),
                version != "2025-03-26",
                "{version}"
            );
        }
        let init = text(&r[1]);
        assert!(
            !init.contains("MCP-Protocol-Version") && !init.contains("Mcp-Session-Id"),
            "{version}"
        );
    }
    for version in ["2024-11-05", "2099-01-01"] {
        let mut steps = start(version, Some(CANARY));
        steps.push(rpc("tools-list"));
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        let err = list(&ds).await.unwrap_err();
        assert_eq!(err, SendError::Protocol, "{version}");
        assert_eq!(
            ds.closed(),
            Some(SynthClose::Negotiation),
            "{version}: closed for the process"
        );
        assert!(!verbs(&fake).iter().any(|v| v == "tools/list"), "{version}");
        assert_eq!(
            list(&ds).await.unwrap_err(),
            SendError::Unavailable,
            "{version}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn session_head_rows() {
    // The ID comes from the initialize reply's header only: a body field or a later reply's header assigns none.
    let long = "a".repeat(300);
    let rows: Vec<(&str, Vec<&str>, Option<&str>)> = vec![
        ("assigned", vec![CANARY], Some(CANARY)),
        ("none", vec![], None),
        ("300 bytes", vec![long.as_str()], Some(long.as_str())),
    ];
    for (name, header_lines, expected) in rows {
        let steps = vec![
            legacy_405(),
            init_reply("2025-11-25", &header_lines),
            status("202 Accepted"),
            rpc("tools-list"),
        ];
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        list(&ds).await.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let sent = fake.requests();
        assert_eq!(
            header(&sent[3], "Mcp-Session-Id").as_deref(),
            expected,
            "{name}"
        );
    }
    // A bad, empty or duplicate ID is a violation: the link closes for the process and nothing more is sent.
    let rows: Vec<(&str, Vec<&str>)> = vec![
        ("empty", vec![""]),
        ("space inside", vec!["a b"]),
        ("duplicate", vec![CANARY, CANARY]),
    ];
    for (name, header_lines) in rows {
        let steps = vec![
            legacy_405(),
            init_reply("2025-11-25", &header_lines),
            status("202 Accepted"),
            rpc("tools-list"),
        ];
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        let err = list(&ds).await.unwrap_err();
        assert!(ds.closed().is_some(), "{name}: {err:?}");
        assert_eq!(ds.closed(), Some(SynthClose::Transport), "{name}");
        assert!(
            !verbs(&fake)
                .iter()
                .any(|v| v.starts_with("notifications") || v == "tools/list"),
            "{name}"
        );
        assert!(
            !format!("{err:?} {}", err.code()).contains(CANARY),
            "{name}"
        );
    }
}

// ------------------------------------------------------------------ S3 start completion

#[tokio::test(start_paused = true)]
async fn initialized_result_gates_open() {
    let ok_rows: Vec<(&str, Step)> = vec![
        ("202", status("202 Accepted")),
        ("200 empty", status("200 OK")),
    ];
    for (name, initialized) in ok_rows {
        let (connector, fake) = scripted(vec![
            legacy_405(),
            init_reply("2025-11-25", &[CANARY]),
            initialized,
            rpc("tools-list"),
        ]);
        let ds = downstream(connector);
        list(&ds).await.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(verbs(&fake).last().unwrap(), "tools/list", "{name}");
    }
    let bad_rows: Vec<(&str, Step)> = vec![
        ("500", status("500 Internal Server Error")),
        ("401", status("401 Unauthorized")),
        (
            "200 with a body",
            Step::Raw(json_reply("200 OK", &[], "{}")),
        ),
        ("eof", Step::Close),
    ];
    for (name, initialized) in bad_rows {
        let (connector, fake) = scripted(vec![
            legacy_405(),
            init_reply("2025-11-25", &[CANARY]),
            initialized,
            rpc("tools-list"),
        ]);
        let ds = downstream(connector);
        let err = list(&ds).await.unwrap_err();
        assert_eq!(err, SendError::Unavailable, "{name}");
        assert_eq!(
            ds.closed(),
            Some(SynthClose::Exited),
            "{name}: a failed start, restartable"
        );
        assert!(
            !verbs(&fake).iter().any(|v| v == "tools/list"),
            "{name}: no work POST after it"
        );
    }
}

// ------------------------------------------------------------------ S4 resume

#[tokio::test(start_paused = true)]
async fn a_cut_stream_resumes_by_get() {
    let mut steps = start("2025-06-18", Some(CANARY));
    let ids = Ids::default();
    steps.push(cut_noting("id: 7\nretry: 0\ndata:\n\n", &ids));
    // A GET answers the same request: its stream is cut again with no reply.
    steps.push(sse_cut("id: 8\nretry: 0\n\n"));
    steps.push(resumed(&ids, "", "call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let scope = ds.begin(later());
    call(&scope).await.unwrap();
    assert_eq!(
        verbs(&fake),
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/call",
            "GET",
            "GET"
        ]
    );
    let r = fake.requests();
    assert_eq!(header(&r[4], "Last-Event-ID").as_deref(), Some("7"));
    assert_eq!(header(&r[5], "Last-Event-ID").as_deref(), Some("8"));
    assert_eq!(
        scope.sent(),
        3,
        "the POST and each GET spend one of the request's sends"
    );
    assert!(!text(&r[4]).contains("Mcp-Method"));
}

#[tokio::test(start_paused = true)]
async fn resume_rows() {
    // No usable cursor: the cut stream is outcome_unknown and no GET is sent.
    let cursors: Vec<(&str, &str)> = vec![
        ("no id", "data:\n\n"),
        ("empty id after a valid one", "id: 7\nid:\ndata:\n\n"),
        ("space in id", "id: a b\ndata:\n\n"),
        ("non-ascii id", "id: é\ndata:\n\n"),
    ];
    for (name, events) in cursors {
        let mut steps = start("2025-11-25", Some(CANARY));
        steps.push(sse_cut(events));
        steps.push(sse_cut("id: 1\ndata:\n\n"));
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        let err = work(&ds).await.unwrap_err();
        assert_eq!(caps(&err).1, "outcome_unknown", "{name}: {err:?}");
        assert_eq!(fake.dials(), 4, "{name}: no GET");
    }
    // A GET answered by anything but a 200 SSE stream is outcome_unknown, the link stays open.
    for (name, answer) in [
        ("405", status("405 Method Not Allowed")),
        ("200 json", Step::Raw(json_reply("200 OK", &[], "{}"))),
    ] {
        let mut steps = start("2025-11-25", Some(CANARY));
        steps.push(sse_cut("id: 7\nretry: 0\ndata:\n\n"));
        steps.push(answer);
        let (connector, fake) = scripted(steps);
        let ds = downstream(connector);
        let err = work(&ds).await.unwrap_err();
        assert_eq!(caps(&err).1, "outcome_unknown", "{name}: {err:?}");
        assert_eq!(fake.dials(), 5, "{name}");
        assert!(ds.closed().is_none(), "{name}: the binding stays open");
    }
    // A cut 2026-07-28 stream has no resume (the modern fake needs no session).
    // A cut stream before the initialize reply is complete is a failed start with no GET.
    let steps = vec![
        legacy_405(),
        Step::Raw({
            let mut out = head_of(
                "200 OK",
                &[
                    "Content-Type: text/event-stream",
                    "Mcp-Session-Id: sess-canary-7c41d9e2",
                ],
            );
            out.extend_from_slice(b"id: 3\nretry: 0\ndata:\n\n");
            out
        }),
        sse_cut("id: 4\ndata:\n\n"),
    ];
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert_eq!(list(&ds).await.unwrap_err(), SendError::Unavailable);
    assert_eq!(fake.dials(), 2, "no GET during startup");
    assert_eq!(ds.closed(), Some(SynthClose::Exited));
}

/// The retry wait spends the one deadline: a long `retry` ends the request at its deadline, not later.
#[tokio::test(start_paused = true)]
async fn a_long_retry_ends_at_the_deadline() {
    let mut steps = start("2025-11-25", Some(CANARY));
    steps.push(sse_cut("id: 7\nretry: 4000000000\ndata:\n\n"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let begun = Instant::now();
    let err = ds
        .begin(soon())
        .call_tool(&Target::Tool("learn".into(), SEARCH.into()), {
            let mut p = CallToolRequestParams::new(SEARCH.to_owned());
            p.arguments = json!({"query": QUERY}).as_object().cloned();
            p
        })
        .await
        .unwrap_err();
    assert!(matches!(err, SendError::Timeout { .. }), "{err:?}");
    assert!(begun.elapsed() >= Duration::from_secs(5) && begun.elapsed() < Duration::from_secs(6));
    assert_eq!(fake.dials(), 4, "no GET was written");
}

#[tokio::test(start_paused = true)]
async fn resume_budget_stops_at_the_send_bound() {
    let mut steps = start("2025-11-25", Some(CANARY));
    for i in 0..60 {
        steps.push(sse_cut(&format!("id: {i}\nretry: 0\ndata:\n\n")));
    }
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let scope = ds.begin(later());
    let err = call(&scope).await.unwrap_err();
    // The same refusal as a send with no room: the request is over its budget, dispatched, outcome unknown.
    assert_eq!(
        caps(&err),
        ("ResourceLimitExceeded", "outcome_unknown"),
        "{err:?}"
    );
    let gets = verbs(&fake).iter().filter(|v| *v == "GET").count();
    assert!(
        (2..32).contains(&gets),
        "the GETs spend the request's 32 sends: {gets}"
    );
    assert!(
        scope.sent() <= 32,
        "POST, GETs and the reserved cancel stay within 32: {}",
        scope.sent()
    );
    assert_eq!(
        verbs(&fake).iter().filter(|v| *v == "tools/call").count(),
        1,
        "one POST, never re-sent"
    );
    let dials = fake.dials();
    sleep(Duration::from_secs(30)).await;
    assert_eq!(fake.dials(), dials, "no further GET");
}

// ------------------------------------------------------------------ S5 session loss

fn expired() -> Step {
    status("404 Not Found")
}

#[tokio::test(start_paused = true)]
async fn a_session_loss_restarts_on_the_next_request() {
    let mut steps = start("2025-11-25", Some(CANARY));
    steps.push(expired());
    steps.extend(start("2025-11-25", Some("second-session")));
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let err = work(&ds).await.unwrap_err();
    assert_eq!(caps(&err).1, "outcome_unknown", "{err:?}");
    assert!(!format!("{err:?} {}", err.code()).contains(CANARY));
    assert_eq!(ds.closed(), Some(SynthClose::Exited));
    work(&ds).await.unwrap();
    let r = fake.requests();
    assert_eq!(
        header(r.last().unwrap(), "Mcp-Session-Id").as_deref(),
        Some("second-session")
    );
    assert_eq!(
        verbs(&fake).iter().filter(|v| *v == "tools/call").count(),
        2,
        "the failed line was not re-sent: one POST per request"
    );
}

#[tokio::test(start_paused = true)]
async fn a_session_restart_is_not_a_counted_start() {
    let mut steps = Vec::new();
    for _ in 0..5 {
        steps.extend(start("2025-11-25", Some(CANARY)));
        steps.push(expired());
    }
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    for _ in 0..5 {
        assert!(work(&ds).await.is_err());
    }
    work(&ds).await.unwrap();
    assert_eq!(fake.dials(), 5 * 4 + 4);
}

#[tokio::test(start_paused = true)]
async fn a_session_restart_at_the_cap_is_admitted() {
    // Two failed starts and a third that succeeds fill the cap; the one restart after a session loss still goes.
    let mut steps = vec![
        status("503 Service Unavailable"),
        status("503 Service Unavailable"),
    ];
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(expired());
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert!(list(&ds).await.is_err());
    assert!(list(&ds).await.is_err());
    assert!(work(&ds).await.is_err(), "the expiry");
    work(&ds).await.unwrap();
    assert_eq!(fake.dials(), 2 + 4 + 4);
}

#[tokio::test(start_paused = true)]
async fn a_failed_session_restart_counts() {
    let mut steps = vec![
        status("503 Service Unavailable"),
        status("503 Service Unavailable"),
    ];
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(expired());
    steps.push(status("503 Service Unavailable"));
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert!(list(&ds).await.is_err());
    assert!(list(&ds).await.is_err());
    assert!(work(&ds).await.is_err(), "the expiry");
    assert!(
        work(&ds).await.is_err(),
        "the session restart fails and is counted"
    );
    let dials = fake.dials();
    assert_eq!(work(&ds).await.unwrap_err(), SendError::Unavailable);
    assert_eq!(
        fake.dials(),
        dials,
        "the ordinary cap refuses the next request with no dial"
    );
}

#[tokio::test(start_paused = true)]
async fn no_session_loss_exemption_for_a_violation() {
    let mut steps = start("2025-11-25", Some(CANARY));
    steps.push(Step::Raw(json_reply("200 OK", &[], "not json")));
    steps.extend(start("2025-11-25", Some(CANARY)));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert!(work(&ds).await.is_err());
    assert_eq!(ds.closed(), Some(SynthClose::Transport));
    let dials = fake.dials();
    assert_eq!(work(&ds).await.unwrap_err(), SendError::Unavailable);
    assert_eq!(fake.dials(), dials);
}

/// A 404 to a POST that carried no session ID is no session loss.
#[tokio::test(start_paused = true)]
async fn a_404_without_a_session_is_no_loss() {
    let mut steps = start("2025-11-25", None);
    steps.push(expired());
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert!(work(&ds).await.is_err());
    assert!(ds.closed().is_none(), "the binding stays open");
    work(&ds).await.unwrap();
    assert_eq!(fake.dials(), 5);
}

/// A 404 to a resume GET that carried a session ID is a session loss; one that carried none is not.
#[tokio::test(start_paused = true)]
async fn resume_404_rows() {
    for (session, closed) in [(Some(CANARY), Some(SynthClose::Exited)), (None, None)] {
        let mut steps = start("2025-11-25", session);
        steps.push(sse_cut("id: 7\nretry: 0\ndata:\n\n"));
        steps.push(expired());
        let (connector, _fake) = scripted(steps);
        let ds = downstream(connector);
        let err = work(&ds).await.unwrap_err();
        assert_eq!(caps(&err).1, "outcome_unknown", "{err:?}");
        assert_eq!(ds.closed(), closed, "session {session:?}");
    }
}

// ------------------------------------------------------------------ S4/S5 rows added after the first pass

/// An H Host session over the session fake, with the learn entry registered with `keepAlive`: the collection step at
/// serve start (server-scale S5) lists on the link the steps start, and the link stays for the test's own requests.
/// `steps` begins with the start; the collection's list answer is put right after it.
async fn host(mut steps: Vec<Step>) -> (Session, Fake) {
    steps.insert(3, rpc("tools-list"));
    let mut file = json!({"version": 3, "servers": {"learn": common::http(LEARN_URL, Some(&[SEARCH, "microsoft_docs_fetch"]))}});
    file["servers"]["learn"]["keepAlive"] = json!(true);
    let config = common::select(&file.to_string(), None, None).unwrap();
    let registration = Registration::from(config.registry(|_| None));
    let (connector, fake) = scripted(steps);
    let session = harness::session(Mode::H, Rev::Modern, registration, launch(connector)).await;
    session.settled().await;
    (session, fake)
}

/// S4 at the guard: a resumed call is one tool call with one receipt. The POST alone is counted as the call; the two GETs
/// are sends of the same request and no new call, and the complete reply is recorded once.
#[tokio::test(start_paused = true)]
async fn resume_keeps_one_tool_call() {
    let mut steps = start("2025-11-25", Some(CANARY));
    let ids = Ids::default();
    steps.push(cut_noting("id: 7\nretry: 0\ndata:\n\n", &ids));
    steps.push(sse_cut("id: 8\nretry: 0\n\n"));
    steps.push(resumed(&ids, "", "call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let scope = ds.begin(later());
    call(&scope).await.unwrap();
    let counters = ds.counters();
    let load = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        load(&counters.tools_call),
        1,
        "one tool call, whatever the GETs"
    );
    assert_eq!(load(&counters.cancelled), 0);
    assert!(scope.reply().is_some_and(|r| !r.error), "the one receipt");
    assert_eq!(verbs(&fake).iter().filter(|v| *v == "GET").count(), 2);
    assert_eq!(scope.sent(), 3, "the POST and the two GETs spend sends");
}

/// S4 through the Host: a Host cancel while the peer waits out `retry` (and again one millisecond before the GET would
/// go) aborts the request: one downstream cancel line is consumed, no GET is written, no response reaches the Host, and
/// the call was counted once.
#[tokio::test(start_paused = true)]
async fn a_host_cancel_during_the_resume_wait_writes_no_get() {
    for cancel_at in [Duration::from_secs(2), Duration::from_millis(4_999)] {
        let mut steps = start("2025-11-25", Some(CANARY));
        steps.push(sse_cut("id: 7\nretry: 5000\ndata:\n\n"));
        steps.push(sse_cut("id: 8\ndata:\n\n"));
        let (mut h, fake) = host(steps).await;
        let id = h.id();
        let meta = h.meta();
        h.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "learn__microsoft_docs_search", "arguments": {"query": QUERY}, "_meta": meta}}))
            .await;
        sleep(cancel_at).await;
        assert_eq!(h.sent()[1], 1, "the call was released once");
        assert_eq!(verbs(&fake).iter().filter(|v| *v == "GET").count(), 0);
        h.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}))
            .await;
        sleep(Duration::from_secs(30)).await;
        assert_eq!(
            verbs(&fake).iter().filter(|v| *v == "GET").count(),
            0,
            "no GET after the cancel"
        );
        assert_eq!(
            fake.dials(),
            5,
            "{cancel_at:?}: the start's three, the collection step's list and the call"
        );
        assert_eq!(h.sent()[1], 1);
        h.close().await;
    }
}

/// S5: no exemption after a negotiation refusal or a shutdown. After a session loss, a restart whose `initialize` is
/// answered with 2024-11-05 latches the link for the process, and the link started again after a loss is closed by a
/// shutdown for good: neither is dialed again.
#[tokio::test(start_paused = true)]
async fn no_session_loss_exemption_after_a_refusal_or_a_shutdown() {
    // A negotiation refusal in the exempt restart.
    let mut steps = start("2025-11-25", Some(CANARY));
    steps.push(expired());
    steps.extend(start("2024-11-05", Some(CANARY)));
    steps.extend(start("2025-11-25", Some(CANARY)));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert!(work(&ds).await.is_err(), "the expiry");
    assert_eq!(
        work(&ds).await.unwrap_err(),
        SendError::Protocol,
        "the refused restart"
    );
    assert_eq!(ds.closed(), Some(SynthClose::Negotiation));
    let dials = fake.dials();
    assert_eq!(work(&ds).await.unwrap_err(), SendError::Unavailable);
    assert_eq!(fake.dials(), dials, "no exemption: the latch holds");
    // A shutdown after a session loss.
    let mut steps = start("2025-11-25", Some(CANARY));
    steps.push(expired());
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(rpc("call-text"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert!(work(&ds).await.is_err(), "the expiry");
    ds.shutdown().await;
    let dials = fake.dials();
    assert!(work(&ds).await.is_err());
    assert_eq!(fake.dials(), dials, "nothing starts after a shutdown");
}

// ------------------------------------------------------------------ build-review rows (F1 to F4, S3, S4)

/// F1: an `initialize` answer naming a revision outside the accepted legacy ones, 2026-07-28 included, is a negotiation
/// refusal even though the SDK takes it: the link closes for the process, no initialized and no work POST follows.
#[tokio::test(start_paused = true)]
async fn an_initialize_answer_naming_the_modern_revision_is_refused() {
    let mut steps = start("2026-07-28", Some(CANARY));
    steps.push(rpc("tools-list"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    assert_eq!(list(&ds).await.unwrap_err(), SendError::Protocol);
    assert_eq!(ds.closed(), Some(SynthClose::Negotiation));
    assert_eq!(
        verbs(&fake),
        ["server/discover", "initialize"],
        "no initialized, no work"
    );
    let dials = fake.dials();
    assert_eq!(list(&ds).await.unwrap_err(), SendError::Unavailable);
    assert_eq!(fake.dials(), dials, "the latch holds");
}

/// F4: repeated session losses restart the link without bound, and the connection states they leave do not pile up:
/// once the requests are gone only the current one (and what a task still holds) remains, not one per expiry.
#[tokio::test(start_paused = true)]
async fn session_restarts_do_not_pile_up_connection_states() {
    let mut steps = Vec::new();
    for _ in 0..12 {
        steps.extend(start("2025-11-25", Some(CANARY)));
        steps.push(expired());
    }
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(rpc("call-text"));
    let (connector, _fake) = scripted(steps);
    let ds = downstream(connector);
    for _ in 0..12 {
        assert!(work(&ds).await.is_err());
    }
    work(&ds).await.unwrap();
    assert!(
        ds.connection_states() <= 3,
        "12 expiries left {} states",
        ds.connection_states()
    );
}

/// S3: an `initialized` POST that is never answered is a failed start at the 30 s start bound: restartable, not Open, no
/// work POST; the next request starts the link again and works.
#[tokio::test(start_paused = true)]
async fn an_unanswered_initialized_is_a_failed_start_at_the_start_bound() {
    let mut steps = vec![
        legacy_405(),
        init_reply("2025-11-25", &[CANARY]),
        Step::Hold(Vec::new()),
    ];
    steps.extend(start("2025-11-25", Some(CANARY)));
    steps.push(rpc("tools-list"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let begun = Instant::now();
    assert!(list(&ds).await.is_err());
    assert_eq!(begun.elapsed(), Duration::from_secs(30), "the start bound");
    assert!(
        !verbs(&fake).iter().any(|v| v == "tools/list"),
        "no work POST"
    );
    list(&ds).await.unwrap();
    assert_eq!(verbs(&fake).last().unwrap(), "tools/list");
}

/// S4: a `tools/list` cut after the link is Open resumes by GET like a call.
#[tokio::test(start_paused = true)]
async fn a_cut_tools_list_stream_resumes_by_get() {
    let mut steps = start("2025-11-25", Some(CANARY));
    let ids = Ids::default();
    steps.push(cut_noting("id: 7\nretry: 0\ndata:\n\n", &ids));
    steps.push(resumed(&ids, "", "tools-list"));
    let (connector, fake) = scripted(steps);
    let ds = downstream(connector);
    let listed = ds.begin(later()).list_tools(&learn(), None).await.unwrap();
    assert_eq!(listed.tools.len(), 2);
    assert_eq!(
        verbs(&fake),
        [
            "server/discover",
            "initialize",
            "notifications/initialized",
            "tools/list",
            "GET"
        ]
    );
}

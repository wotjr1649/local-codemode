//! AC-6 rows that need no golden vectors: JSON-equal pass-through, R8 error shapes and states, one downstream send
//! per call with no follow-up, late replies, unexpressible definitions, cache hints and no stale metadata, and canary
//! strings kept out of Gateway output and records.

use std::time::Duration;

use codemode_gateway::settings::Mode;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::time::{Instant, sleep, timeout};

use common::*;
use harness::*;
use synth::*;

/// synth's fixed `blocks` content (synth/src/tools.rs `blocks_json`).
fn blocks() -> Value {
    json!([
        {"type": "text", "text": "synth blocks", "_meta": {"synth/block": "text"}},
        {"type": "image", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==", "mimeType": "image/png", "_meta": {"synth/block": "image"}},
        {"type": "audio", "data": "UklGRiYAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQIAAACAgA==", "mimeType": "audio/wav", "_meta": {"synth/block": "audio"}},
        {"type": "resource_link", "uri": "synth://blocks/link", "name": "link", "mimeType": "text/plain",
         "_meta": {"synth/block": "resource_link"}},
        {"type": "resource",
         "resource": {"uri": "synth://blocks/embedded", "mimeType": "text/plain", "text": "embedded"},
         "_meta": {"synth/block": "resource"}},
    ])
}

const ALL: &[&str] = &[
    "blocks",
    "fail",
    "rpc-error",
    "scalar",
    "forge",
    "input-required",
    "task",
    "medium",
    "echo",
];

#[tokio::test]
async fn synth_results_in_four_revision_combinations() {
    let synth = Synth::new("results-combinations");
    for legacy_synth in [false, true] {
        for rev in [Rev::Legacy, Rev::Modern] {
            let launch = if legacy_synth {
                synth.legacy_launch()
            } else {
                synth.launch()
            };
            let mut h = session(Mode::H, rev, synth.registration(ALL), launch).await;
            let modern = rev == Rev::Modern;
            let mut expected = json!({"content": blocks(), "isError": false});
            if modern {
                expected["resultType"] = json!("complete");
            }
            assert_eq!(
                h.call("synth__blocks", json!({})).await["result"],
                expected,
                "{rev:?} {legacy_synth}"
            );
            let mut fail =
                json!({"content": [{"type": "text", "text": "synth fail"}], "isError": true});
            if modern {
                fail["resultType"] = json!("complete");
            }
            assert_eq!(h.call("synth__fail", json!({})).await["result"], fail);
            let medium = h.call("synth__medium", json!({})).await;
            assert_eq!(
                medium["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::len),
                Some(200_000)
            );

            let mut lines = Vec::new();
            for code in [-32000, -32002] {
                let r = h.call("synth__rpc-error", json!({"code": code})).await;
                let mapped = if code == -32002 && modern {
                    -32602
                } else {
                    code
                };
                assert_eq!(
                    r["error"],
                    json!({"code": mapped, "message": "downstream error",
                    "data": {"codemode": {"error": "DownstreamError", "call_state": "response_received"}}}),
                    "{r}"
                );
                lines.push(r.to_string());
            }
            let scalar = h.call("synth__scalar", json!({})).await;
            if legacy_synth {
                // synth's own SDK already moved the number into a text block for its 2025-11-25 peer.
                assert!(
                    scalar["result"].get("structuredContent").is_none(),
                    "{scalar}"
                );
                assert_eq!(scalar["result"]["content"][0]["text"], "42");
            } else if modern {
                assert_eq!(scalar["result"]["structuredContent"], 42);
            } else {
                assert!(
                    is_state(&scalar, "UnsupportedFeature", Some("response_received")),
                    "{scalar}"
                );
            }
            let forge = h.call("synth__forge", json!({})).await;
            assert!(
                is_state(&forge, "ProtocolError", Some("response_received")),
                "{forge}"
            );
            let calls = h.sent()[1];
            let input = h.call("synth__input-required", json!({})).await;
            let task = h.call("synth__task", json!({})).await;
            if legacy_synth {
                // Under --legacy-only both are fixed tool errors, passed on as such.
                for r in [&input, &task] {
                    assert_eq!(r["result"]["isError"], true, "{r}");
                    assert!(r["result"].get("_meta").is_none());
                }
            } else {
                assert!(
                    is_state(&input, "UnsupportedFeature", Some("response_received")),
                    "{input}"
                );
                // rmcp refuses a task reply to a client that declared no tasks: a downstream JSON-RPC error.
                assert_eq!(task["error"]["code"], -32021, "{task}");
                assert_eq!(task["error"]["message"], "downstream error");
            }
            assert_eq!(
                h.sent()[1],
                calls + 2,
                "one send per call, no follow-up or poll"
            );
            lines.extend([input.to_string(), task.to_string()]);
            for l in &lines {
                assert!(!l.contains("CANARY"), "{l}");
            }
            let record = format!("{:?}", h.record());
            assert!(!record.contains("CANARY"), "{record}");
            assert_eq!(
                h.record().codes.downstream_error,
                if legacy_synth { 2 } else { 3 }
            );
            h.close().await;
        }
    }
    synth.remove().await;
}

fn peer_replying(result: Value) -> codemode_gateway::downstream::Launch {
    scripted(move |m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(
            m,
            &json!([{"name": "echo", "inputSchema": {"type": "object"}}]),
        )],
        _ => vec![reply(m, result.clone())],
    })
}

#[tokio::test]
async fn unsupported_complete_replies_are_received() {
    let task = json!({"resultType": "task", "taskId": "t", "status": "working",
        "createdAt": "2026-01-01T00:00:00Z", "lastUpdatedAt": "2026-01-01T00:00:00Z"});
    for result in [task, json!(5), json!({"content": [{"type": "hologram"}]})] {
        let mut h = session(
            Mode::H,
            Rev::Modern,
            registration(&["echo"]),
            peer_replying(result.clone()),
        )
        .await;
        let r = h.call("synth__echo", json!({})).await;
        assert!(
            is_state(&r, "UnsupportedFeature", Some("response_received")),
            "{result}: {r}"
        );
        assert_eq!(h.sent(), [0, 1, 0], "one send, no follow-up or cancel");
        h.close().await;
    }
}

#[tokio::test]
async fn null_and_absent_fields() {
    let null = json!({"content": [], "structuredContent": null, "_meta": {"k": null}});
    let mut modern = session(
        Mode::H,
        Rev::Modern,
        registration(&["echo"]),
        peer_replying(null.clone()),
    )
    .await;
    assert_eq!(
        modern.call("synth__echo", json!({})).await["result"],
        json!({"content": [], "structuredContent": null, "_meta": {"k": null}, "resultType": "complete"})
    );
    modern.close().await;
    let mut legacy = session(
        Mode::H,
        Rev::Legacy,
        registration(&["echo"]),
        peer_replying(null),
    )
    .await;
    let r = legacy.call("synth__echo", json!({})).await;
    assert!(
        is_state(&r, "UnsupportedFeature", Some("response_received")),
        "{r}"
    );
    legacy.close().await;
    let mut absent = session(
        Mode::H,
        Rev::Legacy,
        registration(&["echo"]),
        peer_replying(json!({"content": []})),
    )
    .await;
    assert_eq!(
        absent.call("synth__echo", json!({})).await["result"],
        json!({"content": []})
    );
    absent.close().await;
}

#[tokio::test]
async fn unexpressible_definitions_are_left_out_and_counted() {
    let peer = || {
        scripted(|m| match m["method"].as_str() {
            Some("tools/list") => vec![tools_reply(
                m,
                &json!([
                    {"name": "echo", "inputSchema": {"type": "object"}, "outputSchema": {"type": "object"}},
                    {"name": "arr", "inputSchema": {"type": "object"}, "outputSchema": {"type": "array"}},
                ]),
            )],
            _ => vec![reply(
                m,
                json!({"content": [{"type": "text", "text": "ok"}]}),
            )],
        })
    };
    let reg = || registration(&["echo", "arr"]);
    let mut legacy = session(Mode::H, Rev::Legacy, reg(), peer()).await;
    assert_eq!(legacy.names().await, ["synth__echo"]);
    assert_eq!(legacy.sink.snapshot().unexpressible_tools, 1);
    // A direct call is decided like any other; no metadata is kept for it.
    let lists = legacy.sent()[0];
    assert_eq!(
        legacy.call("synth__arr", json!({})).await["result"]["content"][0]["text"],
        "ok"
    );
    assert_eq!(legacy.sent()[0], lists);
    legacy.close().await;
    let mut modern = session(Mode::H, Rev::Modern, reg(), peer()).await;
    let r = modern.list().await;
    assert_eq!(
        r["result"]["tools"][1]["outputSchema"],
        json!({"type": "array"})
    );
    modern.close().await;
    let mut g = calling_session(Mode::G, Rev::Legacy, reg(), peer()).await;
    let def = g
        .discover(
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "arr"}),
        )
        .await;
    assert_eq!(
        def["result"]["structuredContent"]["output_schema"],
        json!({"type": "array"})
    );
    g.close().await;
}

#[tokio::test]
async fn host_cancel_then_late_reply() {
    // "slow" is answered only after its cancel arrives, so that reply is late.
    let peer = scripted(
        |m| match (m["method"].as_str(), m["params"]["name"].as_str()) {
            (Some("tools/call"), Some("slow")) => vec![],
            (Some("notifications/cancelled"), _) => vec![
                json!({"jsonrpc": "2.0", "id": m["params"]["requestId"],
            "result": {"content": [{"type": "text", "text": "SYNTH-CANARY-LATE"}]}})
                .to_string(),
            ],
            (Some("tools/list"), _) => vec![tools_reply(m, &json!([]))],
            _ => vec![reply(
                m,
                json!({"content": [{"type": "text", "text": "ok"}]}),
            )],
        },
    );
    let mut h = session(Mode::H, Rev::Modern, registration(&["slow", "echo"]), peer).await;
    let id = h.id();
    let meta = h.meta();
    h.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "synth__slow", "arguments": {}, "_meta": meta}}))
        .await;
    let end = Instant::now() + Duration::from_secs(5);
    while h.sent()[1] == 0 {
        assert!(Instant::now() < end);
        sleep(Duration::from_millis(20)).await;
    }
    h.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}})).await;
    while h.ds.late() == 0 {
        assert!(Instant::now() < end, "the late reply");
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(h.sent(), [0, 1, 1]);
    // The cancelled request gets no response, and its slot is free again.
    let next = h.call("synth__echo", json!({})).await;
    assert_eq!(next["result"]["content"][0]["text"], "ok", "{next}");
    assert!(h.silent(Duration::from_millis(200)).await);
    h.close().await;
}

#[tokio::test]
async fn hints_ignored_and_no_stale_metadata_after_close() {
    let synth = Synth::new("results-stale");
    let mut h = session(
        Mode::H,
        Rev::Modern,
        synth.registration(&["echo"]),
        synth.launch(),
    )
    .await;
    h.settled().await;
    let first = h.list().await;
    assert_eq!(first["result"]["ttlMs"], 0);
    h.list().await;
    // Both lists answer from the catalog the collection step filled (server-scale S6): synth's 3,600 s hint is not
    // used, the catalog refreshes on its own 10 minutes.
    assert_eq!(h.sent()[0], 0, "the lists sent nothing");
    h.ds.shutdown().await;
    // A server that is gone is left out of the listing and counted under its code (p4-server-registry S8); nothing
    // stale is listed.
    let after = h.list().await;
    assert_eq!(after["result"]["tools"], json!([]), "{after}");
    assert_eq!(h.record().codes.server_unavailable, 1);
    assert_eq!(h.sent()[0], 0);
    h.close().await;
    let mut g = calling_session(
        Mode::G,
        Rev::Legacy,
        synth.registration(&["echo"]),
        synth.launch(),
    )
    .await;
    g.settled().await;
    let found = g.discover("search_tools", json!({"query": "echo"})).await;
    let items = &found["result"]["structuredContent"]["items"];
    assert_eq!(items.as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(
        items[0]["ts"]
            .as_str()
            .map(|ts| ts.starts_with("type Input = ")),
        Some(true),
        "{found}"
    );
    g.ds.shutdown().await;
    // The search names the server it left out in its `incomplete` object, with no stale hit.
    let r = g.discover("search_tools", json!({"query": "echo"})).await;
    let want = json!({"incomplete": {"synth": "unavailable: ServerUnavailable"}, "items": []});
    assert_eq!(r["result"]["structuredContent"], want, "{r}");
    assert_eq!(r["result"]["content"][0]["text"], want.to_string(), "{r}");
    assert_eq!(g.record().codes.server_unavailable, 1);
    g.close().await;
    synth.remove().await;
}

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/legacy.rs"]
mod legacy;
#[path = "support/synth.rs"]
mod synth;

impl Session {
    /// Names in a tools/list response.
    async fn names(&mut self) -> Vec<String> {
        let r = self.list().await;
        r["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{r}"))
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// True when no line arrives within `wait`.
    async fn silent(&mut self, wait: Duration) -> bool {
        let mut line = String::new();
        timeout(wait, self.from.read_line(&mut line)).await.is_err()
    }
}

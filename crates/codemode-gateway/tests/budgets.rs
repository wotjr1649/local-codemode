//! AC-5 rows that go through the server routes: the request deadline with its late reply, the downstream receive
//! cap, `MetadataChanged`, the outside-request window, the Host input cap, the 32 downstream messages, the output cap
//! and the guard's own answers in the R4 and R8 shapes.

use std::time::Duration;

use codemode_gateway::broker::Principal;
use codemode_gateway::budget::INPUT_CAP;
use codemode_gateway::guard::{Refusal, SynthClose};
use codemode_gateway::record::{JobResult, Record, Revision};
use codemode_gateway::server::{
    CLIENT_INFO_KEY, IDENTITY_REFUSED, INVALID_ARGUMENTS, Sink, guard_answer,
};
use codemode_gateway::settings::Mode;
use codemode_gateway::start::HintResult;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use common::*;
use harness::*;
use synth::*;

async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn slow_times_out_and_is_cancelled_downstream() {
    let synth = Synth::new("budgets-slow");
    let mut h = session(
        Mode::H,
        Rev::Modern,
        synth.registration(&["slow", "echo"]),
        synth.launch(),
    )
    .await;
    h.call("synth__echo", json!({})).await;
    let started = Instant::now();
    let r = h.call("synth__slow", json!({})).await;
    let took = started.elapsed();
    assert!(is_state(&r, "Timeout", Some("outcome_unknown")), "{r}");
    assert!(
        took >= Duration::from_millis(4_900) && took < Duration::from_secs(6),
        "{took:?}"
    );
    // rmcp in synth drops the reply of a cancelled request, so no late reply follows here; results.rs covers a
    // late reply with a scripted peer.
    assert_eq!(h.sent(), [0, 2, 1], "one call each, one cancel, no retry");
    assert_eq!(
        h.call("synth__echo", json!({"a": 1})).await["result"]["structuredContent"],
        json!({"a": 1})
    );
    assert_eq!(h.starts(), 1);
    h.close().await;
    synth.remove().await;
}

#[tokio::test]
async fn receive_cap_and_metadata_changed() {
    // One session per row: what synth sends after an ended request is charged to the outside-request window.
    let synth = Synth::new("budgets-receive");
    let allow = ["big", "notify", "notify-during"];
    let rows = [
        ("synth__big", json!({}), "ResourceLimitExceeded"),
        (
            "synth__notify-during",
            json!({"bytes": 1024 * 1024}),
            "ResourceLimitExceeded",
        ),
        ("synth__notify", json!({}), "MetadataChanged"),
        ("synth__notify-during", json!({"bytes": 1000}), ""),
    ];
    for (name, args, code) in rows {
        let mut h = session(
            Mode::H,
            Rev::Legacy,
            synth.registration(&allow),
            synth.launch(),
        )
        .await;
        h.list().await;
        let lists = h.sent()[0];
        let r = h.call(name, args.clone()).await;
        if code.is_empty() {
            assert_eq!(r["result"]["structuredContent"], args);
        } else {
            assert!(is_state(&r, code, Some("outcome_unknown")), "{name}: {r}");
        }
        assert_eq!(
            h.sent()[0],
            lists,
            "nothing is fetched again inside the request"
        );
        // A deadline or limit after send start on an open connection owes exactly one cancel.
        let cancels = u64::from(!code.is_empty());
        wait_for("the owed cancel", || h.sent()[2] >= cancels).await;
        sleep(Duration::from_millis(200)).await;
        assert_eq!(h.sent()[1..], [1, cancels], "{name}");
        assert_eq!(h.ds.closed(), None);
        h.close().await;
    }
    synth.remove().await;
}

#[tokio::test]
async fn outside_request_window_thirty_two_and_thirty_three() {
    let synth = Synth::new("budgets-outside");
    for (count, closes) in [(32, false), (33, true)] {
        let mut h = session(
            Mode::H,
            Rev::Modern,
            synth.registration(&["notify-after", "echo"]),
            synth.launch(),
        )
        .await;
        // synth starts with the session, so the notifications after the first request fall in the connection's first
        // window.
        let r = h.call("synth__notify-after", json!({"count": count})).await;
        assert_eq!(r["result"]["structuredContent"], json!({"count": count}));
        if closes {
            wait_for("the closed latch", || h.ds.closed().is_some()).await;
            assert_eq!(h.ds.closed(), Some(SynthClose::OutsideWindow));
            let next = h.call("synth__echo", json!({})).await;
            assert!(
                is_state(&next, "ServerUnavailable", Some("not_dispatched")),
                "{next}"
            );
        } else {
            sleep(Duration::from_millis(500)).await;
            assert_eq!(h.ds.closed(), None);
            assert_eq!(
                h.call("synth__echo", json!({})).await["result"]["structuredContent"],
                json!({})
            );
        }
        assert_eq!(h.starts(), 1, "never restarted");
        h.close().await;
    }
    synth.remove().await;
}

fn echo_peer() -> codemode_gateway::downstream::Launch {
    scripted(|m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(
            m,
            &json!([{"name": "echo", "inputSchema": {"type": "object"}}]),
        )],
        _ => vec![reply(
            m,
            json!({"content": [{"type": "text", "text": "ok"}]}),
        )],
    })
}

#[tokio::test]
async fn host_input_cap_is_the_whole_work_line() {
    for mode in [Mode::H, Mode::G] {
        let mut s = session(mode, Rev::Modern, registration(&["echo"]), echo_peer()).await;
        let name = if mode == Mode::H {
            "synth__echo"
        } else {
            "run_code"
        };
        let meta = s.meta();
        // A tools/call line of exactly `len` bytes, newline excluded; the envelope and metadata count too.
        let call = |id: u64, len: usize| {
            let at = |pad: usize| {
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": {"name": name, "arguments": {"a": "x".repeat(pad)}, "_meta": meta}})
            };
            let v = at(len - at(0).to_string().len());
            assert_eq!(v.to_string().len(), len);
            v
        };
        let state = (mode == Mode::H).then_some("not_dispatched");
        // The link starts with the session (p4-server-registry S7); the line over the cap starts and sends nothing.
        s.settled().await;
        let before = (s.starts(), s.all_sent());
        s.send(&call(1001, INPUT_CAP + 1)).await;
        let over = s.recv().await;
        assert_eq!(over["id"], 1001);
        assert!(is_state(&over, "ResourceLimitExceeded", state), "{over}");
        assert_eq!(over["result"]["resultType"], "complete");
        assert_eq!((s.starts(), s.all_sent()), before);
        s.send(&call(1002, INPUT_CAP)).await;
        let exact = s.recv().await;
        match mode {
            Mode::H => assert_eq!(exact["result"]["content"][0]["text"], "ok"),
            // run_code wants a code string: the cap passed, then the arguments were checked.
            Mode::G => assert!(is_state(&exact, "InvalidRequest", None)),
        }
        // A tools/list has no tool-result form: the fixed Gateway JSON-RPC error.
        let list = json!({"jsonrpc": "2.0", "id": 1003, "method": "tools/list",
            "params": {"_meta": meta, "cursor": "c".repeat(INPUT_CAP)}});
        s.send(&list).await;
        let r = s.recv().await;
        assert_eq!(
            (r["error"]["code"].clone(), r["error"]["data"].clone()),
            (
                json!(-32000),
                json!({"codemode": {"error": "ResourceLimitExceeded"}})
            ),
            "{r}"
        );
        assert_eq!(s.record().codes.resource_limit_exceeded, 2);
        s.close().await;
    }
}

/// A peer that pages each tools/list walk: the page after cursor "p{n}" offers "p{n+1}" until `pages` pages.
fn paging_peer(pages: u64) -> codemode_gateway::downstream::Launch {
    scripted(move |m| {
        let n = m["params"]["cursor"]
            .as_str()
            .and_then(|c| c.strip_prefix('p'))
            .and_then(|c| c.parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        let mut result = json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]});
        if n < pages {
            result["nextCursor"] = json!(format!("p{n}"));
        }
        vec![reply(m, result)]
    })
}

fn items(r: &Value) -> usize {
    r["result"]["structuredContent"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .len()
}

#[tokio::test]
async fn thirty_two_downstream_messages_per_request_cold_and_warm() {
    let search = json!({"query": "echo"});
    // The legacy negotiation (server/discover, initialize, notifications/initialized) belongs to the link's background
    // start, charged to no request (p4-server-registry S7): it is sent, but the first request has its whole 32.
    let mut cold = session(
        Mode::G,
        Rev::Legacy,
        registration(&["echo"]),
        paging_peer(29),
    )
    .await;
    cold.settled().await;
    assert_eq!(cold.all_sent(), 3);
    assert_eq!(items(&cold.call("search_tools", search.clone()).await), 1);
    assert_eq!((cold.sent()[0], cold.all_sent()), (29, 32));
    cold.close().await;
    // 32 pages are within the budget cold and warm; 33 are over it cold and warm. The 33rd message is never sent.
    for (pages, fits) in [(32, true), (33, false)] {
        let mut s = session(
            Mode::G,
            Rev::Legacy,
            registration(&["echo"]),
            paging_peer(pages),
        )
        .await;
        s.settled().await;
        for request in 1..=2 {
            let r = s.call("search_tools", search.clone()).await;
            if fits {
                assert_eq!(items(&r), 1);
            } else {
                assert!(is_state(&r, "ResourceLimitExceeded", None), "{r}");
            }
            assert_eq!(s.all_sent(), 3 + 32 * request, "{pages} pages");
        }
        s.close().await;
    }
}

#[tokio::test]
async fn oversized_result_becomes_resource_limit_exceeded() {
    // A 600,000-byte schema arrives within the receive cap, but its definition (structuredContent plus the same JSON
    // as text) exceeds the output cap.
    let peer = scripted(|m| {
        let schema = json!({"type": "object", "description": "s".repeat(600_000)});
        vec![tools_reply(
            m,
            &json!([{"name": "echo", "inputSchema": schema}]),
        )]
    });
    let mut g = session(Mode::G, Rev::Modern, registration(&["echo"]), peer).await;
    let r = g
        .call(
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "echo"}),
        )
        .await;
    assert!(is_state(&r, "ResourceLimitExceeded", None), "{r}");
    g.close().await;
}

#[test]
fn guard_answers_have_the_r4_and_r8_shapes() {
    let sink = Sink::new(Record::new("p", Mode::H, HintResult::Match, JobResult::Ok));
    let line = |mode, why, message: &Value| -> Value {
        let principal = Principal { mode };
        serde_json::from_slice(&guard_answer(principal, sink.clone())(why, message)).unwrap()
    };
    let call = |name: &str| json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": name, "arguments": "SECRET-INPUT"}});
    let list = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"});
    // R8: Busy is the Gateway JSON-RPC error on every route; only an H call carries not_dispatched.
    let busy = |data: Value| {
        json!({"jsonrpc": "2.0", "id": 9, "error": {"code": -32000,
        "message": "The Gateway is busy; try again later.", "data": {"codemode": data}}})
    };
    let h_call = busy(json!({"error": "Busy", "call_state": "not_dispatched"}));
    let other = busy(json!({"error": "Busy"}));
    let mut inline = call("synth__echo");
    inline["params"]["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    assert_eq!(line(Mode::H, Refusal::Busy, &call("synth__echo")), h_call);
    assert_eq!(line(Mode::H, Refusal::Busy, &inline), h_call);
    assert_eq!(line(Mode::H, Refusal::Busy, &list), other);
    sink.record.lock().unwrap().host_revision = Revision::V20260728;
    for name in ["search_tools", "get_tool_definition", "run_code"] {
        assert_eq!(line(Mode::G, Refusal::Busy, &call(name)), other, "{name}");
    }
    assert_eq!(line(Mode::G, Refusal::Busy, &list), other);
    // The input cap: R8's not_dispatched result for an H call, none in G, the JSON-RPC error for a list.
    let big = line(Mode::H, Refusal::InputTooLarge, &call("synth__echo"));
    assert!(is_state(
        &big,
        "ResourceLimitExceeded",
        Some("not_dispatched")
    ));
    let big = line(Mode::G, Refusal::InputTooLarge, &call("search_tools"));
    assert!(is_state(&big, "ResourceLimitExceeded", None));
    let big_list = line(Mode::H, Refusal::InputTooLarge, &list);
    assert_eq!(
        big_list["error"]["data"],
        json!({"codemode": {"error": "ResourceLimitExceeded"}})
    );
    // Malformed input (R4): G's own tools in G get InvalidRequest; any other name, H and tools/list get -32602.
    assert!(is_state(
        &line(Mode::G, Refusal::Invalid, &call("search_tools")),
        "InvalidRequest",
        None
    ));
    let invalid = json!({"code": -32602, "message": INVALID_ARGUMENTS});
    for (mode, message) in [
        (Mode::G, call("synth__echo")),
        (Mode::G, call("nope")),
        (Mode::H, call("search_tools")),
        (Mode::H, call("synth__echo")),
        (Mode::H, list.clone()),
    ] {
        assert_eq!(line(mode, Refusal::Invalid, &message)["error"], invalid);
    }
    // The guard's identity refusal (an initialize without a well-formed client identity) is the R3 JSON-RPC error. A
    // version 3 start expects no client name (p4-server-registry S2, gateway.md §10.3): an inline identity,
    // contradictory or malformed, refuses nothing, and the answer follows the guard's reason.
    for info in [
        json!({"name": "SECRET-other", "version": "1"}),
        json!({"name": "claude-code"}),
    ] {
        let mut wrong = call("search_tools");
        wrong["params"]["_meta"] = json!({CLIENT_INFO_KEY: info});
        for (mode, busy) in [(Mode::G, &other), (Mode::H, &h_call)] {
            let r = line(mode, Refusal::Identity, &wrong);
            assert_eq!(
                r["error"],
                json!({"code": -32602, "message": IDENTITY_REFUSED})
            );
            assert!(!r.to_string().contains("SECRET"), "{r}");
            assert_eq!(&line(mode, Refusal::Busy, &wrong), busy);
        }
    }
    let record = sink.record.lock().unwrap().clone();
    assert_eq!(
        (
            record.codes.busy,
            record.codes.resource_limit_exceeded,
            record.codes.invalid_request,
            record.methods.tools_call,
            record.methods.tools_list,
        ),
        (7 + 4, 3, 1, 5 + 2 + 1 + 4 + 8, 4)
    );
}

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/synth.rs"]
mod synth;

impl Session {
    fn starts(&self) -> u64 {
        self.ds.synth_starts()
    }

    /// Every downstream message sent, of any method (negotiation included).
    fn all_sent(&self) -> u64 {
        let c = self.ds.counters();
        [&c.tools_list, &c.tools_call, &c.cancelled, &c.other]
            .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
            .iter()
            .sum()
    }
}

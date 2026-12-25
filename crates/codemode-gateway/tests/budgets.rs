//! AC-5 rows that go through the server routes: the request deadline with its late reply, the downstream receive
//! cap, `MetadataChanged`, the outside-request window, the Host input cap, a run's downstream messages, the output cap
//! and the guard's own answers in the R4 and R8 shapes.

use std::time::Duration;

use codemode_gateway::broker::Principal;
use codemode_gateway::budget::INPUT_CAP;
use codemode_gateway::guard::{RUN_MESSAGES, Refusal, SynthClose};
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

/// S6: the stages of the longest direct call, on the paused clock. Request B's line is cut in two and completes at 1.9 s
/// from its first byte (inside the 2 s Host line receipt); four A requests hold the direct places until 6.8 s, so B waits
/// 4.9 s for admission (inside the 5 s bound), then works to its own 40 s deadline and is answered at once: 46.8 s from
/// its first byte (at most 60) and 44.9 s from its complete line (at most 50).
#[tokio::test(start_paused = true)]
async fn late_input_boundary() {
    let peer = scripted_delayed(|m| {
        if m.get("id").is_none() {
            return vec![];
        }
        let done = |ms: u64| {
            vec![(
                Duration::from_millis(ms),
                reply(m, json!({"content": [{"type": "text", "text": "done"}]})),
            )]
        };
        match m["params"]["name"].as_str() {
            Some("hold") => done(m["params"]["arguments"]["ms"].as_u64().unwrap()),
            Some("after41") => done(41_000),
            _ => done(0),
        }
    });
    let mut h = session(
        Mode::H,
        Rev::Modern,
        registration(&["hold", "after41"]),
        peer,
    )
    .await;
    h.settled().await;
    let t0 = Instant::now();
    let mut holders = Vec::new();
    for _ in 0..codemode_gateway::guard::DIRECT_PLACES {
        let (a, line) = h.call_line("synth__hold", json!({"ms": 6_800}));
        h.write_raw(&line).await;
        holders.push(a);
    }
    let (b, line) = h.call_line("synth__after41", json!({}));
    let cut = line.len() / 2;
    h.write_raw(&line[..cut]).await;
    sleep(Duration::from_millis(1_900)).await;
    h.write_raw(&line[cut..]).await;
    let complete = Instant::now();
    while !holders.is_empty() {
        let first = h.recv().await;
        let at = holders
            .iter()
            .position(|a| first["id"] == json!(a))
            .unwrap_or_else(|| panic!("{first}"));
        holders.remove(at);
        assert_eq!(first["result"]["content"][0]["text"], "done", "{first}");
        assert_eq!(t0.elapsed(), Duration::from_millis(6_800));
    }
    let second = h.recv().await;
    assert_eq!(second["id"], json!(b), "{second}");
    assert!(
        is_state(&second, "Timeout", Some("outcome_unknown")),
        "{second}"
    );
    let (from_first_byte, from_complete) = (t0.elapsed(), complete.elapsed());
    assert_eq!(
        from_first_byte,
        Duration::from_millis(46_800),
        "1.9 + 4.9 admission + 40 s"
    );
    assert!(from_first_byte <= Duration::from_secs(60));
    assert!(
        from_complete <= Duration::from_secs(50),
        "{from_complete:?}"
    );
    h.close().await;
}

/// S6: the deadline of a work call is 40 s from processing start (paused clock): a tool answering after 39 s is
/// returned, one answering after 41 s ends in `Timeout` / `outcome_unknown` at 40 s with one cancel and no retry.
#[tokio::test(start_paused = true)]
async fn a_call_ends_at_the_forty_second_deadline() {
    let peer = scripted_delayed(|m| {
        if m.get("id").is_none() {
            return vec![];
        }
        let after = |secs: u64| {
            vec![(
                Duration::from_secs(secs),
                reply(m, json!({"content": [{"type": "text", "text": "done"}]})),
            )]
        };
        match m["params"]["name"].as_str() {
            Some("after39") => after(39),
            Some("after41") => after(41),
            _ => after(0),
        }
    });
    let mut h = session(
        Mode::H,
        Rev::Modern,
        registration(&["after39", "after41", "echo"]),
        peer,
    )
    .await;
    h.settled().await;
    let first = h.call("synth__echo", json!({})).await;
    assert_eq!(first["result"]["content"][0]["text"], "done", "{first}");
    let started = Instant::now();
    let r = h.call("synth__after39", json!({})).await;
    assert_eq!(started.elapsed(), Duration::from_secs(39));
    assert_eq!(r["result"]["content"][0]["text"], "done", "{r}");
    let started = Instant::now();
    let r = h.call("synth__after41", json!({})).await;
    assert_eq!(started.elapsed(), Duration::from_secs(40));
    assert!(is_state(&r, "Timeout", Some("outcome_unknown")), "{r}");
    // The late reply at 41 s is discarded; the connection stays usable and nothing was sent again (the collection
    // step's listing is not recorded).
    assert_eq!(h.sent(), [0, 3, 1], "one call each, one cancel, no retry");
    assert_eq!(
        h.call("synth__echo", json!({"a": 1})).await["result"]["content"][0]["text"],
        "done"
    );
    assert_eq!(
        h.starts(),
        2,
        "the collection step's start, then the one the first call made"
    );
    h.close().await;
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
        let published = *h.ds.changes().borrow();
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
        if name == "synth__notify" {
            // The catalog drops the changed entry without a later request, which is what the Host is told of.
            wait_for("the entry dropped", || {
                h.ds.changes().borrow().to_owned() > published
            })
            .await;
        }
        h.close().await;
    }
    synth.remove().await;
}

/// The peer sends the notifications 100 ms after its reply, on the paused clock: it advances only when every task is
/// idle, so the call is closed first on any machine and each notification falls outside a request.
#[tokio::test(start_paused = true)]
async fn outside_request_window_thirty_two_and_thirty_three() {
    for (count, closes) in [(32, false), (33, true)] {
        let peer = scripted_delayed(move |m| {
            if m.get("id").is_none() {
                return vec![];
            }
            if m["method"] == "tools/list" {
                let tool = |name: &str| json!({"name": name, "inputSchema": {"type": "object"}});
                let tools = json!([tool("notify-after"), tool("echo")]);
                return vec![(Duration::ZERO, tools_reply(m, &tools))];
            }
            let echo = json!({"content": [], "structuredContent": m["params"]["arguments"]});
            let mut out = vec![(Duration::ZERO, reply(m, echo))];
            if m["params"]["name"] == "notify-after" {
                let log = json!({"jsonrpc": "2.0", "method": "notifications/message",
                    "params": {"level": "info", "data": "log"}})
                .to_string();
                let after = |i| Duration::from_millis(if i == 0 { 100 } else { 0 });
                out.extend((0..count).map(|i| (after(i), log.clone())));
            }
            out
        });
        let mut h = session(
            Mode::H,
            Rev::Modern,
            registration(&["notify-after", "echo"]),
            peer,
        )
        .await;
        // The notifications fall in the connection's first window.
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

/// A peer that pages each tools/list walk: the page after cursor "p{n}" offers "p{n+1}" until `pages` pages; `echo`
/// is on the last page only, so a definition of it pages through them all.
fn paging_peer(pages: u64) -> codemode_gateway::downstream::Launch {
    scripted(move |m| {
        let n = m["params"]["cursor"]
            .as_str()
            .and_then(|c| c.strip_prefix('p'))
            .and_then(|c| c.parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        let name = if n < pages {
            format!("pad{n}")
        } else {
            "echo".to_owned()
        };
        let mut result = json!({"tools": [{"name": name, "inputSchema": {"type": "object"}}]});
        if n < pages {
            result["nextCursor"] = json!(format!("p{n}"));
        }
        vec![reply(m, result)]
    })
}

#[tokio::test]
async fn a_runs_downstream_messages_cold_and_warm() {
    let definition = json!({"server_id": "synth", "tool_id": "echo"});
    // A definition is looked up in a run (short-tool-text S11), which has its own message budget.
    let cap = u64::from(RUN_MESSAGES);
    // The collection sweep at serve start is not recorded and stops its link (server-scale S5); the legacy negotiation
    // (server/discover, initialize, notifications/initialized) of each link start is charged to no request
    // (p4-server-registry S7): it is sent, but a run has its whole budget. A definition pages until it finds its tool:
    // as many pages as the budget are within it cold and warm; one more is over it cold and warm, and that message is
    // never sent.
    for (pages, fits) in [(cap - 3, true), (cap, true), (cap + 1, false)] {
        let mut s = calling_session(
            Mode::G,
            Rev::Legacy,
            registration(&["echo"]),
            paging_peer(pages),
        )
        .await;
        s.settled().await;
        assert_eq!(
            s.all_sent(),
            3,
            "{pages} pages: the collection step's listing is not recorded"
        );
        for request in 1..=2 {
            let r = s.discover("get_tool_definition", definition.clone()).await;
            if fits {
                assert_eq!(r["result"]["structuredContent"]["tool_id"], "echo", "{r}");
            } else {
                assert!(is_state(&r, "ResourceLimitExceeded", None), "{r}");
            }
            assert_eq!(
                (s.sent()[0], s.all_sent()),
                (pages.min(cap) * request, 6 + pages.min(cap) * request),
                "{pages} pages, request {request}: the request's link started cold once, then stayed warm"
            );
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
    let mut g = calling_session(Mode::G, Rev::Modern, registration(&["echo"]), peer).await;
    let r = g
        .discover(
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
    // Malformed input (R4): G's own tool in G gets InvalidRequest; any other name, the two Host-side discovery names
    // included, H and tools/list get -32602.
    assert!(is_state(
        &line(Mode::G, Refusal::Invalid, &call("run_code")),
        "InvalidRequest",
        None
    ));
    let invalid = json!({"code": -32602, "message": INVALID_ARGUMENTS});
    for (mode, message) in [
        (Mode::G, call("synth__echo")),
        (Mode::G, call("nope")),
        (Mode::G, call("search_tools")),
        (Mode::G, call("get_tool_definition")),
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
        (7 + 4, 3, 1, 5 + 2 + 1 + 6 + 8, 4)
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

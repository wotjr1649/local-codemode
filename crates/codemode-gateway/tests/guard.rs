//! AC-5 guard rows: framing, the Host message-class table, admission, cancellation, the control window, output
//! capacity and the synth-side classes. In-process over Tokio in-memory pipes; the test plays Host, rmcp and synth.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codemode_gateway::guard::RequestReceive;
use codemode_gateway::guard::{
    Answer, HostGuard, INPUT_CAP, LINE_CAP, OUTPUT_QUEUE, OUTSIDE_QUEUE, REQUEST_MESSAGES,
    RESPONSE_CAP, Refusal, SCOPE_KEY, SessionEnd, SynthClose, SynthState, Violation, WAIT_LIMIT,
    WAITING_SLOTS, control_well_formed, spawn_synth_guard, well_formed,
};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, duplex,
};
use tokio::time::{Instant, sleep, timeout};

const BIG: usize = 4 * 1024 * 1024;

/// The reason as the message; the method in `data` shows the answer saw the complete Host message.
fn answer() -> Answer {
    Arc::new(|why: Refusal, message: &Value| {
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": message["id"],
            "error": {"code": -32000, "message": format!("{why:?}"), "data": message["method"]}}))
        .unwrap()
    })
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, v: Value) {
    let mut line = serde_json::to_vec(&v).unwrap();
    line.push(b'\n');
    w.write_all(&line).await.unwrap();
}

async fn recv<R: AsyncRead + Unpin>(r: &mut BufReader<R>) -> Value {
    let mut line = String::new();
    timeout(Duration::from_secs(3), r.read_line(&mut line))
        .await
        .expect("a line in time")
        .unwrap();
    serde_json::from_str(&line).expect("one JSON value")
}

async fn silent<R: AsyncRead + Unpin>(r: &mut BufReader<R>) {
    let mut line = String::new();
    assert!(
        timeout(Duration::from_millis(300), r.read_line(&mut line))
            .await
            .is_err(),
        "unexpected line: {line}"
    );
}

fn call(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "echo"}})
}

fn cancel(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}})
}

fn response(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"content": []}})
}

struct Host {
    input: DuplexStream,
    output: BufReader<DuplexStream>,
    rmcp_in: BufReader<tokio::io::ReadHalf<tokio::io::SimplexStream>>,
    rmcp_out: tokio::io::WriteHalf<tokio::io::SimplexStream>,
    guard: codemode_gateway::guard::HostHandle,
}

fn host_with(output_buf: usize, input_buf: usize) -> Host {
    let (input, guard_in) = duplex(input_buf);
    let (guard_out, output) = duplex(output_buf);
    let g = HostGuard::spawn(guard_in, guard_out, answer());
    Host {
        input,
        output: BufReader::new(output),
        rmcp_in: BufReader::new(g.rmcp_input),
        rmcp_out: g.rmcp_output,
        guard: g.handle,
    }
}

fn host() -> Host {
    host_with(BIG, BIG)
}

async fn end_of(h: &Host) -> SessionEnd {
    timeout(Duration::from_secs(3), h.guard.wait_end())
        .await
        .expect("session end in time")
}

#[tokio::test]
async fn host_message_classes() {
    let mut h = host();
    for (method, id) in [
        ("initialize", Some(1)),
        ("ping", Some(2)),
        ("server/discover", Some(3)),
        ("notifications/initialized", None),
    ] {
        let mut m = json!({"jsonrpc": "2.0", "method": method});
        if let Some(id) = id {
            m["id"] = json!(id);
        }
        if method == "initialize" {
            m["params"] = json!({"protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "claude-code", "version": "1"}});
        }
        send(&mut h.input, m.clone()).await;
        assert_eq!(recv(&mut h.rmcp_in).await, m, "{method} is passed to rmcp");
    }
    // An initialize whose required clientInfo is missing or malformed is refused by the guard, never passed on (R3).
    for params in [
        json!({"protocolVersion": "2025-11-25", "capabilities": {}}),
        json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "claude-code"}}),
    ] {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": "i", "method": "initialize", "params": params}),
        )
        .await;
        let answer = recv(&mut h.output).await;
        assert_eq!(
            (answer["id"].clone(), answer["error"]["message"].clone()),
            (json!("i"), json!("Identity"))
        );
    }
    assert_eq!(h.guard.stats().identity.load(Ordering::Relaxed), 2);
    for method in [
        "resources/list",
        "prompts/list",
        "completion/complete",
        "logging/setLevel",
        "nope",
    ] {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": method, "method": method}),
        )
        .await;
        let answer = recv(&mut h.output).await;
        assert_eq!(answer["id"], json!(method));
        assert_eq!(answer["error"]["code"], json!(-32601));
    }
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "method": "notifications/progress"}),
    )
    .await;
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}),
    )
    .await;
    // The other half of the cross-product: a control request name sent as a notification is dropped, a control
    // notification name sent as a request gets -32601, and neither reaches rmcp.
    for method in [
        "initialize",
        "ping",
        "server/discover",
        "tools/list",
        "tools/call",
    ] {
        send(&mut h.input, json!({"jsonrpc": "2.0", "method": method})).await;
    }
    for method in ["notifications/initialized", "notifications/cancelled"] {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": method, "method": method}),
        )
        .await;
        let answer = recv(&mut h.output).await;
        assert_eq!(
            (answer["id"].clone(), answer["error"]["code"].clone()),
            (json!(method), json!(-32601))
        );
    }
    silent(&mut h.rmcp_in).await;
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"}),
    )
    .await;
    assert_eq!(recv(&mut h.rmcp_in).await["method"], json!("tools/list"));
    silent(&mut h.rmcp_in).await;
    let stats = h.guard.stats();
    assert_eq!(stats.method_not_found.load(Ordering::Relaxed), 7);
    assert_eq!(stats.dropped.load(Ordering::Relaxed), 7);
    assert_eq!(h.guard.ended(), None);
}

#[test]
fn well_formed_is_rmcp_decoding_and_raw_shape() {
    let ok = |method: &str, params: Option<Value>| {
        let mut v = json!({"jsonrpc": "2.0", "id": 1, "method": method});
        if let Some(p) = params {
            v["params"] = p;
        }
        well_formed(&serde_json::to_vec(&v).unwrap(), &v)
    };
    for (method, params) in [
        ("tools/call", Some(json!({"name": "echo"}))),
        (
            "tools/call",
            Some(json!({"name": "echo", "arguments": {"a": 1}, "_meta": {"k": 1}})),
        ),
        ("tools/list", None),
        ("tools/list", Some(json!({}))),
        ("tools/list", Some(json!({"cursor": "c", "_meta": {}}))),
    ] {
        assert!(ok(method, params.clone()), "{method} {params:?}");
    }
    for (method, params) in [
        (
            "tools/call",
            Some(json!({"name": "echo", "arguments": "x"})),
        ),
        (
            "tools/call",
            Some(json!({"name": "echo", "arguments": null})),
        ),
        ("tools/call", Some(json!({"name": 5}))),
        ("tools/call", Some(json!("x"))),
        ("tools/call", None),
        ("tools/call", Some(json!({"name": "echo", "_meta": [1]}))),
        (
            "tools/call",
            Some(json!({"name": "echo", "inputResponses": "x"})),
        ),
        (
            "tools/call",
            Some(json!({"name": "echo", "requestState": 5})),
        ),
        ("tools/list", Some(json!({"_meta": "x"}))),
        // rmcp would read these as absent; the raw shape refuses them.
        ("tools/list", Some(json!({"cursor": 5}))),
        ("tools/list", Some(json!({"cursor": null}))),
        ("tools/list", Some(Value::Null)),
        ("tools/list", Some(json!([]))),
        ("tools/list", Some(json!({"_meta": null}))),
        ("tools/call", Some(json!({"name": "echo", "_meta": null}))),
        (
            "tools/call",
            Some(json!({"name": "echo", "requestState": null})),
        ),
        (
            "tools/call",
            Some(json!({"name": "echo", "inputResponses": null})),
        ),
    ] {
        assert!(!ok(method, params.clone()), "{method} {params:?}");
    }
}

#[tokio::test]
async fn refused_work_requests_take_their_turn_and_never_reach_rmcp() {
    let mut h = host();
    // An active request holds the only slot: refused requests wait like any work request (R7).
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    let calls = [
        json!({"name": "echo", "arguments": "SECRET-INPUT"}),
        json!({"name": "nope", "arguments": "SECRET-INPUT"}),
        json!({"name": "echo", "arguments": null}),
        json!({"name": "echo", "arguments": [1, 2]}),
        json!({"name": "echo", "arguments": 7}),
        json!({"name": 5, "arguments": {}}),
        json!("SECRET-INPUT"),
        // Fields rmcp decodes beyond name and arguments.
        json!({"name": "echo", "arguments": {}, "_meta": [1]}),
        json!({"name": "echo", "arguments": {}, "inputResponses": "SECRET-INPUT"}),
        json!({"name": "echo", "requestState": 5}),
    ];
    let mut rows: Vec<Value> = calls
        .iter()
        .map(|p| json!({"jsonrpc": "2.0", "method": "tools/call", "params": p}))
        .collect();
    rows.push(json!({"jsonrpc": "2.0", "method": "tools/call"}));
    rows.push(json!({"jsonrpc": "2.0", "method": "tools/list", "params": {"_meta": "x"}}));
    rows.push(json!({"jsonrpc": "2.0", "method": "tools/list", "params": {"cursor": 5}}));
    rows.push(json!({"jsonrpc": "2.0", "method": "tools/list", "params": null}));
    for (i, row) in rows.iter_mut().enumerate() {
        row["id"] = json!(10 + i);
        send(&mut h.input, row.clone()).await;
    }
    let valid = json!({"jsonrpc": "2.0", "id": 31, "method": "tools/call", "params": {"name": "echo", "arguments": {"a": 1}}});
    send(&mut h.input, valid).await;
    silent(&mut h.output).await;
    assert_eq!(
        h.guard.stats().peak_waiting.load(Ordering::Relaxed),
        rows.len() as u64 + 1
    );
    // When the slot frees, each refused request gets the guard's answer in turn; the valid one then starts.
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(1));
    for row in &rows {
        let answer = recv(&mut h.output).await;
        assert_eq!(
            answer,
            json!({"jsonrpc": "2.0", "id": row["id"], "error": {"code": -32000, "message": "Invalid", "data": row["method"]}})
        );
    }
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(31));
    silent(&mut h.rmcp_in).await;
    assert_eq!(
        h.guard.stats().invalid_calls.load(Ordering::Relaxed),
        rows.len() as u64
    );
    // With the slot free, a refused request is answered at once; refusals are not control messages.
    send(&mut h.rmcp_out, response(&json!(31))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(31));
    for id in 100..140 {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "echo", "_meta": []}}),
        )
        .await;
        assert_eq!(recv(&mut h.output).await["error"]["message"], "Invalid");
    }
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn host_response_or_error_ends_the_session() {
    for m in [
        response(&json!(1)),
        json!({"jsonrpc": "2.0", "id": 1, "error": {"code": 1, "message": "x"}}),
    ] {
        let mut h = host();
        send(&mut h.input, m).await;
        assert_eq!(end_of(&h).await, SessionEnd::HostResponse);
        silent(&mut h.rmcp_in).await;
    }
}

#[tokio::test]
async fn host_framing_violations_end_the_session() {
    for (bytes, want) in [
        (b"{\n".to_vec(), Violation::Unparsable),
        (b"\n".to_vec(), Violation::Unparsable),
        (b"{\"a\":1}\n".to_vec(), Violation::NotJsonRpc),
        (
            b"[{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}]\n".to_vec(),
            Violation::NotJsonRpc,
        ),
        (
            b"{\"jsonrpc\":\"1.0\",\"method\":\"ping\",\"id\":1}\n".to_vec(),
            Violation::NotJsonRpc,
        ),
        (
            b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":null}\n".to_vec(),
            Violation::NotJsonRpc,
        ),
    ] {
        let mut h = host();
        h.input.write_all(&bytes).await.unwrap();
        assert_eq!(end_of(&h).await, SessionEnd::Framing(want), "{bytes:?}");
    }
    let mut h = host();
    drop(std::mem::replace(&mut h.input, duplex(1).0));
    assert_eq!(end_of(&h).await, SessionEnd::Eof);
}

/// A tools/call line of exactly `len` bytes, newline excluded.
fn padded_call(id: u64, len: usize) -> Vec<u8> {
    let base = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "echo", "pad": ""}})).unwrap();
    let pad = len - base.len();
    let v = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "echo", "pad": "p".repeat(pad)}});
    let line = serde_json::to_vec(&v).unwrap();
    assert_eq!(line.len(), len);
    line
}

#[tokio::test]
async fn host_line_cap_input_cap_and_byte_count() {
    let mut h = host();
    // The input cap is the whole work line: exactly the cap reaches rmcp.
    let mut line = padded_call(1, INPUT_CAP);
    line.push(b'\n');
    let (r, w) = (&mut h.rmcp_in, &mut h.input);
    let (_, got) = tokio::join!(async { w.write_all(&line).await.unwrap() }, recv(r));
    assert_eq!(
        got["id"],
        json!(1),
        "a work line of exactly the input cap passes"
    );
    assert_eq!(
        h.guard.stats().received_bytes.load(Ordering::Relaxed),
        line.len() as u64
    );
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(1));
    // Over the input cap and up to the line cap: the guard's answer, the session goes on.
    for (id, len) in [(2, INPUT_CAP + 1), (3, LINE_CAP)] {
        let mut line = padded_call(id, len);
        line.push(b'\n');
        h.input.write_all(&line).await.unwrap();
        let answer = recv(&mut h.output).await;
        assert_eq!(
            (answer["id"].clone(), answer["error"]["message"].clone()),
            (json!(id), json!("InputTooLarge"))
        );
    }
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.stats().too_large.load(Ordering::Relaxed), 2);
    assert_eq!(h.guard.ended(), None);

    let mut h = host();
    let mut line = padded_call(1, LINE_CAP + 1);
    line.push(b'\n');
    h.input.write_all(&line).await.unwrap();
    assert_eq!(end_of(&h).await, SessionEnd::Framing(Violation::Oversize));
}

#[tokio::test]
async fn host_incomplete_line_ends_after_ten_seconds() {
    let mut h = host();
    let start = Instant::now();
    h.input.write_all(b"{\"jsonrpc\":").await.unwrap();
    let end = timeout(Duration::from_secs(13), h.guard.wait_end())
        .await
        .unwrap();
    assert_eq!(end, SessionEnd::Framing(Violation::Incomplete));
    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(9_900), "{waited:?}");
}

#[tokio::test]
async fn admission_one_active_and_thirty_two_waiting() {
    let mut h = host();
    for id in 1..=33 {
        send(&mut h.input, call(id)).await;
    }
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    silent(&mut h.rmcp_in).await;
    silent(&mut h.output).await;
    assert_eq!(
        h.guard.stats().peak_waiting.load(Ordering::Relaxed),
        WAITING_SLOTS as u64
    );

    send(&mut h.input, call(34)).await;
    let refused = recv(&mut h.output).await;
    assert_eq!(
        (refused["id"].clone(), refused["error"]["message"].clone()),
        (json!(34), json!("Busy"))
    );
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 35, "method": "tools/list"}),
    )
    .await;
    assert_eq!(recv(&mut h.output).await["id"], json!(35));
    silent(&mut h.rmcp_in).await;

    // The active response frees the slot; the oldest waiting request becomes active.
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(1));
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(2));
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.stats().busy.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn waiting_request_gets_busy_after_five_seconds() {
    let mut h = host();
    send(&mut h.input, call(1)).await;
    send(&mut h.input, call(2)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    let start = Instant::now();
    let mut line = String::new();
    timeout(Duration::from_secs(7), h.output.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (v["id"].clone(), v["error"]["message"].clone()),
        (json!(2), json!("Busy"))
    );
    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(4_500), "{waited:?}");
    // The refused request never reaches rmcp, also after the active one ends.
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(1));
    silent(&mut h.rmcp_in).await;
}

#[tokio::test]
async fn expired_waiting_request_is_refused_when_the_slot_frees() {
    let mut h = host();
    // A holds the slot and B waits. A ping overfills the pipe to rmcp, whose reader is paused, so the dispatcher is
    // stuck writing while B's wait limit passes and A's response frees the slot: both are ready when it runs again.
    let mut a = padded_call(1, 8 * 1024);
    a.push(b'\n');
    h.input.write_all(&a).await.unwrap();
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await;
    let base = json!({"jsonrpc": "2.0", "id": "p", "method": "ping", "params": {"pad": ""}});
    let pad = 1024 * 1024 - 64 - base.to_string().len();
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": "p", "method": "ping", "params": {"pad": "p".repeat(pad)}}),
    )
    .await;
    sleep(WAIT_LIMIT + Duration::from_millis(500)).await;
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(1));
    // The writer frees the slot right after writing A's response.
    sleep(Duration::from_millis(200)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("p"));
    let busy = recv(&mut h.output).await;
    assert_eq!(
        (busy["id"].clone(), busy["error"]["message"].clone()),
        (json!(2), json!("Busy"))
    );
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn cancels_for_waiting_active_delivered_and_repeated() {
    let mut h = host();
    for id in 1..=3 {
        send(&mut h.input, call(id)).await;
    }
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    // Waiting: removed with no response and never passed on.
    send(&mut h.input, cancel(2)).await;
    silent(&mut h.output).await;
    silent(&mut h.rmcp_in).await;
    // Active: passed to rmcp once; a repeat is a no-op.
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    send(&mut h.input, cancel(1)).await;
    silent(&mut h.rmcp_in).await;
    // rmcp writes nothing for a cancelled request; the handler's end frees the slot.
    h.guard.handler_ended(&json!(1));
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(3));
    // Delivered: a cancel after the response was written is a no-op.
    send(&mut h.rmcp_out, response(&json!(3))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(3));
    send(&mut h.input, cancel(3)).await;
    silent(&mut h.rmcp_in).await;
    // An uncancelled request is not freed by the handler signal alone.
    send(&mut h.input, call(4)).await;
    send(&mut h.input, call(5)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(4));
    h.guard.handler_ended(&json!(4));
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn cancel_without_a_request_id_is_dropped_and_a_2026_ping_is_not_found() {
    let mut h = host();
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    // Absent or null requestId in either revision: dropped and counted, with no answer and no effect.
    let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    let cancelled = json!({"jsonrpc": "2.0", "method": "notifications/cancelled"});
    for params in [
        None,
        Some(json!({})),
        Some(json!({"requestId": null})),
        Some(json!({"_meta": meta})),
        Some(json!({"requestId": null, "_meta": meta})),
    ] {
        let mut c = cancelled.clone();
        if let Some(p) = params {
            c["params"] = p;
        }
        send(&mut h.input, c).await;
    }
    silent(&mut h.output).await;
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.stats().dropped.load(Ordering::Relaxed), 5);
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    // A ping naming 2026-07-28 is answered by the guard; any other ping reaches rmcp.
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": "p", "method": "ping", "params": {"_meta": meta}}),
    )
    .await;
    assert_eq!(
        recv(&mut h.output).await,
        json!({"jsonrpc": "2.0", "id": "p", "error": {"code": -32601, "message": "Method not found"}})
    );
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": "q", "method": "ping"}),
    )
    .await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("q"));
    silent(&mut h.output).await;
    assert_eq!(h.guard.stats().method_not_found.load(Ordering::Relaxed), 1);
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn control_window_messages_and_bytes() {
    let mut h = host();
    for id in 1..=32 {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": id, "method": "ping"}),
        )
        .await;
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(id));
    }
    assert_eq!(h.guard.ended(), None);
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 33, "method": "ping"}),
    )
    .await;
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);
    silent(&mut h.rmcp_in).await;

    // Repeated cancels count too.
    let mut h = host();
    for _ in 0..33 {
        send(&mut h.input, cancel(77)).await;
    }
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);

    // Bytes: two dropped notifications of 600 KB exceed 1 MiB.
    let mut h = host();
    let pad = "p".repeat(600_000);
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "method": "notifications/x", "params": {"pad": pad}}),
    )
    .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(h.guard.ended(), None);
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "method": "notifications/x", "params": {"pad": pad}}),
    )
    .await;
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);
}

/// RR7: a control request rmcp could not answer with its ID is refused by the guard and never opens an entry, so the
/// drain observer settles; unanswered control requests stay bounded across windows and one more ends the session.
#[tokio::test]
async fn malformed_control_is_refused_and_open_control_stays_bounded() {
    let mut h = host();
    let mut bytes = 0u64;
    let mut sent = async |h: &mut Host, v: Value| {
        bytes += serde_json::to_vec(&v).unwrap().len() as u64 + 1;
        send(&mut h.input, v).await;
        bytes
    };
    async fn settles(h: &Host, bytes: u64) -> bool {
        let start = Instant::now();
        while !h.guard.settled(bytes) {
            if start.elapsed() > Duration::from_secs(3) {
                return false;
            }
            sleep(Duration::from_millis(10)).await;
        }
        true
    }
    let ping = |id: &str| json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
    let malformed = [
        json!({"jsonrpc": "2.0", "id": "m1", "method": "ping", "params": {"_meta": []}}),
        json!({"jsonrpc": "2.0", "id": "m2", "method": "ping", "params": [1]}),
        json!({"jsonrpc": "2.0", "id": "m3", "method": "server/discover", "params": {"_meta": "x"}}),
        json!({"jsonrpc": "2.0", "id": "m4", "method": "initialize", "params": {"_meta": [],
            "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "1"}}}),
    ];
    for m in &malformed {
        assert!(!control_well_formed(&serde_json::to_vec(m).unwrap(), m));
    }
    assert!(control_well_formed(
        &serde_json::to_vec(&ping("p")).unwrap(),
        &ping("p")
    ));

    // Window 1: each malformed control gets the guard's correlated refusal; the valid follow-up is the first line
    // rmcp sees, and the observer settles once rmcp answers it.
    for m in &malformed {
        sent(&mut h, m.clone()).await;
        let answer = recv(&mut h.output).await;
        assert_eq!(
            (answer["id"].clone(), answer["error"]["message"].clone()),
            (m["id"].clone(), json!("Invalid"))
        );
    }
    let n = sent(&mut h, ping("v1")).await;
    let seen = recv(&mut h.rmcp_in).await;
    assert_eq!(seen["id"], json!("v1"));
    assert!(!h.guard.settled(n), "an unanswered control request is open");
    send(&mut h.rmcp_out, response(&seen["id"])).await;
    assert_eq!(recv(&mut h.output).await["id"], json!("v1"));
    assert!(
        settles(&h, n).await,
        "no orphaned entry after the malformed controls"
    );
    for i in 0..27 {
        sent(&mut h, ping(&format!("u{i}"))).await;
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(format!("u{i}")));
    }
    assert_eq!(h.guard.ended(), None);

    // Window 2: a further malformed control is still refused; the unanswered entries stay at most one window's worth
    // and one more control request ends the session before it reaches rmcp.
    sleep(Duration::from_millis(5_100)).await;
    sent(&mut h, malformed[0].clone()).await;
    assert_eq!(recv(&mut h.output).await["id"], json!("m1"));
    for i in 27..32 {
        sent(&mut h, ping(&format!("u{i}"))).await;
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(format!("u{i}")));
    }
    assert_eq!(h.guard.ended(), None);
    sent(&mut h, ping("over")).await;
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.stats().invalid_calls.load(Ordering::Relaxed), 5);
}

#[tokio::test]
async fn full_queue_stops_stdin_and_a_blocked_write_ends_the_session() {
    // The Host never reads stdout; its pipes hold little.
    let mut h = host_with(1, 4 * 1024);
    for id in 1..=33 {
        send(&mut h.input, call(id)).await;
    }
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    let start = Instant::now();
    let flood = async {
        for id in 100..2_100 {
            send(&mut h.input, call(id)).await;
        }
    };
    assert!(
        timeout(Duration::from_secs(1), flood).await.is_err(),
        "stdin reading must stop"
    );
    let busy = h.guard.stats().busy.load(Ordering::Relaxed);
    // At most: one line in the writer, the queue, and one refusal waiting for room.
    assert!(busy <= OUTPUT_QUEUE as u64 + 2, "{busy}");
    let end = timeout(Duration::from_secs(7), h.guard.wait_end())
        .await
        .unwrap();
    assert_eq!(end, SessionEnd::WriteBlocked);
    assert!(start.elapsed() >= Duration::from_secs(4));
}

#[tokio::test]
async fn output_cap_at_the_writer() {
    let pad_to = |len: usize| {
        let base =
            serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "result": {"pad": ""}})).unwrap();
        let mut v = serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": 1, "result": {"pad": "r".repeat(len - base.len())}}),
        )
        .unwrap();
        assert_eq!(v.len(), len);
        v.push(b'\n');
        v
    };
    let mut h = host();
    send(&mut h.input, call(1)).await;
    recv(&mut h.rmcp_in).await;
    h.rmcp_out.write_all(&pad_to(RESPONSE_CAP)).await.unwrap();
    let mut line = String::new();
    timeout(Duration::from_secs(3), h.output.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(line.len(), RESPONSE_CAP + 1, "exactly the cap passes");

    let mut h = host();
    send(&mut h.input, call(1)).await;
    recv(&mut h.rmcp_in).await;
    let big = pad_to(RESPONSE_CAP + 1);
    let w = &mut h.rmcp_out;
    let _ = timeout(Duration::from_secs(2), w.write_all(&big)).await;
    assert_eq!(end_of(&h).await, SessionEnd::OutputTooLarge);
    // Nothing is written: the writer closes the Host output at the session end.
    let mut rest = String::new();
    let n = timeout(Duration::from_secs(3), h.output.read_line(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n, 0, "unexpected output: {rest}");
}

// ---------------------------------------------------------------- synth side

struct Synth {
    state: Arc<SynthState>,
    /// The test as synth: reads what the guard sends, writes what synth answers.
    synth_in: BufReader<DuplexStream>,
    synth_out: DuplexStream,
    rmcp_in: BufReader<tokio::io::ReadHalf<tokio::io::SimplexStream>>,
    rmcp_out: tokio::io::WriteHalf<tokio::io::SimplexStream>,
}

fn synth() -> Synth {
    synth_with(BIG)
}

/// The pipe toward synth holds `buf` bytes.
fn synth_with(buf: usize) -> Synth {
    let (synth_out, guard_from) = duplex(BIG);
    let (guard_to, synth_in) = duplex(buf);
    let state = SynthState::new();
    let p = spawn_synth_guard(state.clone(), guard_from, guard_to);
    Synth {
        state,
        synth_in: BufReader::new(synth_in),
        synth_out,
        rmcp_in: BufReader::new(p.rmcp_input),
        rmcp_out: p.rmcp_output,
    }
}

/// A request deadline no test reaches.
fn far() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

async fn closed_of(s: &Synth) -> SynthClose {
    let mut rx = s.state.watch_closed();
    let c = timeout(Duration::from_secs(7), rx.wait_for(Option::is_some))
        .await
        .expect("closed in time");
    c.unwrap().unwrap()
}

#[tokio::test]
async fn synth_replies_counters_and_late_replies() {
    let mut s = synth();
    let r = s.state.begin_request(far());
    s.state.set_negotiator(&r);
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    send(&mut s.rmcp_out, owned(list.clone(), &r)).await;
    assert_eq!(recv(&mut s.synth_in).await, list);
    send(&mut s.synth_out, response(&json!(1))).await;
    assert_eq!(recv(&mut s.rmcp_in).await["id"], json!(1));
    // A second reply to the same id and an unknown id are late: discarded and counted.
    send(&mut s.synth_out, response(&json!(1))).await;
    send(&mut s.synth_out, response(&json!("x"))).await;
    silent(&mut s.rmcp_in).await;
    assert_eq!(s.state.late.load(Ordering::Relaxed), 2);

    send(&mut s.rmcp_out, owned(call(2), &r)).await;
    recv(&mut s.synth_in).await;
    send(&mut s.rmcp_out, cancel(2)).await;
    recv(&mut s.synth_in).await;
    send(&mut s.synth_out, response(&json!(2))).await;
    silent(&mut s.rmcp_in).await;
    assert_eq!(
        s.state.late.load(Ordering::Relaxed),
        3,
        "a reply after cancel is late"
    );
    send(
        &mut s.rmcp_out,
        json!({"jsonrpc": "2.0", "id": 3, "method": "initialize"}),
    )
    .await;
    recv(&mut s.synth_in).await;
    let c = &s.state.sent;
    let counts =
        [&c.tools_list, &c.tools_call, &c.cancelled, &c.other].map(|a| a.load(Ordering::Relaxed));
    assert_eq!(counts, [1, 1, 1, 1]);
    assert_eq!(s.state.closed(), None);
}

#[tokio::test]
async fn synth_request_closes_the_connection() {
    let mut s = synth();
    send(
        &mut s.synth_out,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
    )
    .await;
    assert_eq!(closed_of(&s).await, SynthClose::SynthRequest);
    let mut line = String::new();
    let n = timeout(Duration::from_secs(1), s.rmcp_in.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n, 0, "rmcp sees end of input");
}

#[tokio::test]
async fn synth_framing_violations_close() {
    for (bytes, want) in [
        (b"{\n".to_vec(), Violation::Unparsable),
        (b"{\"id\":1}\n".to_vec(), Violation::NotJsonRpc),
        (
            [b"{\"x\":\"".to_vec(), vec![b'a'; LINE_CAP]].concat(),
            Violation::Oversize,
        ),
    ] {
        let mut s = synth();
        s.synth_out.write_all(&bytes).await.unwrap();
        assert_eq!(closed_of(&s).await, SynthClose::Framing(want));
    }
    let mut s = synth();
    s.synth_out.write_all(b"{\"jsonrpc\"").await.unwrap();
    let start = Instant::now();
    assert_eq!(
        closed_of(&s).await,
        SynthClose::Framing(Violation::Incomplete)
    );
    assert!(start.elapsed() >= Duration::from_millis(4_900));
    let mut s = synth();
    drop(std::mem::replace(&mut s.synth_out, duplex(1).0));
    assert_eq!(closed_of(&s).await, SynthClose::Exited);
}

fn log_note(pad: usize) -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "d".repeat(pad)}})
}

#[tokio::test]
async fn outside_request_window_and_active_request_accounting() {
    let mut s = synth();
    for _ in 0..32 {
        send(&mut s.synth_out, log_note(1)).await;
        recv(&mut s.rmcp_in).await;
    }
    assert_eq!(s.state.closed(), None);
    send(&mut s.synth_out, log_note(1)).await;
    assert_eq!(closed_of(&s).await, SynthClose::OutsideWindow);

    // During a request, notifications are charged to it instead.
    let mut s = synth();
    let receive = s.state.begin_request(far());
    for _ in 0..40 {
        send(&mut s.synth_out, log_note(1)).await;
        recv(&mut s.rmcp_in).await;
    }
    assert_eq!(s.state.closed(), None);
    assert!(!receive.tripped());
    send(&mut s.synth_out, log_note(1024 * 1024)).await;
    timeout(Duration::from_secs(2), receive.wait_tripped())
        .await
        .unwrap();
    assert!(receive.over_cap());
    s.state.end_request(&receive);

    let mut s = synth();
    let receive = s.state.begin_request(far());
    send(
        &mut s.synth_out,
        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
    )
    .await;
    timeout(Duration::from_secs(2), receive.wait_tripped())
        .await
        .unwrap();
    assert!(receive.list_changed.load(Ordering::Relaxed) && !receive.over_cap());
    recv(&mut s.rmcp_in).await;
}

/// Fills the pipe to rmcp (whose reader stays paused) with one in-request line, then queues outside-request
/// notifications: `first` in the first fixed window and `second` in the next, so only the guard's queue can fill.
async fn queue_across_windows(first: usize, second: usize) -> Synth {
    let mut s = synth();
    let t0 = Instant::now();
    let receive = s.state.begin_request(far());
    let base = log_note(0).to_string().len();
    let mut filler = serde_json::to_vec(&log_note(LINE_CAP - base)).unwrap();
    assert_eq!(filler.len(), LINE_CAP);
    filler.push(b'\n');
    s.synth_out.write_all(&filler).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert!(receive.over_cap(), "the filler was admitted in the request");
    s.state.end_request(&receive);
    for _ in 0..first {
        send(&mut s.synth_out, log_note(1)).await;
    }
    let boundary = t0 + Duration::from_millis(5_300);
    assert!(
        Instant::now() < boundary - Duration::from_secs(1),
        "first batch inside the first window"
    );
    tokio::time::sleep_until(boundary).await;
    for _ in 0..second {
        send(&mut s.synth_out, log_note(1)).await;
    }
    sleep(Duration::from_millis(300)).await;
    s
}

#[tokio::test]
async fn outside_queue_holds_thirty_two() {
    let mut s = queue_across_windows(16, 16).await;
    assert_eq!(s.state.closed(), None);
    assert_eq!(s.state.held_outside.load(Ordering::Relaxed), OUTSIDE_QUEUE);
    // Resuming rmcp's reader drains the filler and every queued notification.
    let mut line = String::new();
    s.rmcp_in.read_line(&mut line).await.unwrap();
    assert_eq!(line.len(), LINE_CAP + 1);
    for _ in 0..OUTSIDE_QUEUE {
        assert_eq!(
            recv(&mut s.rmcp_in).await["method"],
            json!("notifications/message")
        );
    }
    assert_eq!(s.state.held_outside.load(Ordering::Relaxed), 0);
    assert_eq!(s.state.closed(), None);
}

#[tokio::test]
async fn outside_queue_overflow_closes() {
    let s = queue_across_windows(16, 17).await;
    assert_eq!(s.state.closed(), Some(SynthClose::OutsideQueue));
}

/// A downstream request tagged as the Gateway tags its own, owned by `r`.
fn owned(mut v: Value, r: &RequestReceive) -> Value {
    v["params"]["_meta"][SCOPE_KEY] = json!(r.serial());
    v
}

fn list(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"})
}

#[tokio::test]
async fn send_boundary_charges_every_message_to_its_request() {
    let mut s = synth();
    let a = s.state.begin_request(far());
    s.state.set_negotiator(&a);
    // Negotiation messages count like any other: 1 + 31 = 32.
    send(
        &mut s.rmcp_out,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    recv(&mut s.synth_in).await;
    for id in 1..REQUEST_MESSAGES as u64 {
        send(&mut s.rmcp_out, owned(list(id), &a)).await;
        assert_eq!(recv(&mut s.synth_in).await["id"], json!(id));
    }
    assert_eq!((a.messages(), a.requests()), (32, 31));
    assert!(!a.tripped());
    // The 33rd message is never sent and ends the request; so is a cancellation over the budget.
    send(&mut s.rmcp_out, owned(call(99), &a)).await;
    silent(&mut s.synth_in).await;
    assert!(a.over_budget() && a.tripped());
    send(&mut s.rmcp_out, cancel(5)).await;
    silent(&mut s.synth_in).await;
    let c = &s.state.sent;
    let sum = [&c.tools_list, &c.tools_call, &c.cancelled, &c.other]
        .map(|n| n.load(Ordering::Relaxed))
        .iter()
        .sum::<u64>();
    assert_eq!((sum, c.withheld.load(Ordering::Relaxed)), (32, 2));
    assert_eq!(a.messages(), 32);
    s.state.end_request(&a);
    // Nothing of an ended request is sent, negotiation messages included.
    send(&mut s.rmcp_out, owned(list(100), &a)).await;
    silent(&mut s.synth_in).await;
    send(
        &mut s.rmcp_out,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    silent(&mut s.synth_in).await;
    // A new request has its own budget; past its deadline only a cancellation for its call is still sent.
    let b = s
        .state
        .begin_request(Instant::now() + Duration::from_millis(300));
    send(&mut s.rmcp_out, owned(call(101), &b)).await;
    assert_eq!(recv(&mut s.synth_in).await["id"], json!(101));
    sleep(Duration::from_millis(400)).await;
    send(&mut s.rmcp_out, owned(call(102), &b)).await;
    silent(&mut s.synth_in).await;
    send(&mut s.rmcp_out, cancel(101)).await;
    assert_eq!(recv(&mut s.synth_in).await, cancel(101));
    assert_eq!((b.messages(), b.requests()), (2, 1));
    assert_eq!(c.withheld.load(Ordering::Relaxed), 5);
    assert_eq!(s.state.closed(), None);
}

#[tokio::test]
async fn late_reply_never_charges_the_next_request() {
    let mut s = synth();
    let a = s.state.begin_request(far());
    send(&mut s.rmcp_out, owned(call(1), &a)).await;
    recv(&mut s.synth_in).await;
    // A ends with its call unanswered and its cancel not yet sent; B starts.
    s.state.end_request(&a);
    let b = s.state.begin_request(far());
    send(&mut s.rmcp_out, owned(call(2), &b)).await;
    recv(&mut s.synth_in).await;
    // A's delayed 900,000-byte reply overlaps B, then B's own 200,000-byte reply: together over the receive cap.
    let reply = |id: u64, n: usize| json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "r".repeat(n)}]}});
    send(&mut s.synth_out, reply(1, 900_000)).await;
    send(&mut s.synth_out, reply(2, 200_000)).await;
    assert_eq!(recv(&mut s.rmcp_in).await["id"], json!(2));
    assert_eq!(s.state.late.load(Ordering::Relaxed), 1);
    assert!(!b.tripped());
    assert_eq!(
        b.bytes.load(Ordering::Relaxed),
        reply(2, 200_000).to_string().len() as u64 + 1
    );
    assert!(b.reply().is_some());
    assert_eq!(a.bytes.load(Ordering::Relaxed), 0);
    assert_eq!(s.state.closed(), None);
}

#[tokio::test]
async fn late_reply_before_a_queued_timeout_cancel_keeps_the_one_cancel() {
    let mut s = synth();
    let a = s
        .state
        .begin_request(Instant::now() + Duration::from_millis(200));
    send(&mut s.rmcp_out, owned(call(1), &a)).await;
    recv(&mut s.synth_in).await;
    sleep(Duration::from_millis(250)).await;
    // A's deadline passed and its cancel is still queued when the reply arrives: discarded, the cancel still owed.
    send(&mut s.synth_out, response(&json!(1))).await;
    silent(&mut s.rmcp_in).await;
    assert_eq!(s.state.late.load(Ordering::Relaxed), 1);
    assert_eq!(s.state.owed_cancel(&a), Some(json!(1)));
    s.state.end_request(&a);
    let b = s.state.begin_request(far());
    send(&mut s.rmcp_out, cancel(1)).await;
    assert_eq!(recv(&mut s.synth_in).await, cancel(1));
    // A second cancel for the same call (the SDK's and the explicit one) is withheld, never sent again.
    send(&mut s.rmcp_out, cancel(1)).await;
    silent(&mut s.synth_in).await;
    let c = &s.state.sent;
    assert_eq!(
        [&c.tools_call, &c.cancelled, &c.withheld].map(|n| n.load(Ordering::Relaxed)),
        [1, 1, 1]
    );
    assert_eq!(s.state.owed_cancel(&a), None);
    assert_eq!((a.messages(), a.room()), (2, REQUEST_MESSAGES - 2));
    assert_eq!((b.messages(), b.bytes.load(Ordering::Relaxed)), (0, 0));
    assert_eq!(s.state.closed(), None);
}

#[tokio::test]
async fn host_cancel_state_follows_the_raw_receipt_order() {
    let mut s = synth();
    // A complete reply accepted while SDK delivery is paused (nothing reads rmcp's side), then the Host cancels.
    let r = s.state.begin_request(far());
    send(&mut s.rmcp_out, owned(call(1), &r)).await;
    recv(&mut s.synth_in).await;
    send(&mut s.synth_out, response(&json!(1))).await;
    let end = Instant::now() + Duration::from_secs(3);
    while r.reply().is_none() {
        assert!(Instant::now() < end, "the reply is accepted");
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(s.state.abandon(&r), "response_received");
    s.state.end_request(&r);
    // Control: cancelled while its call is pending; the later reply is discarded and the cancel stays owed.
    let r = s.state.begin_request(far());
    send(&mut s.rmcp_out, owned(call(2), &r)).await;
    recv(&mut s.synth_in).await;
    assert_eq!(s.state.abandon(&r), "outcome_unknown");
    send(&mut s.synth_out, response(&json!(2))).await;
    let end = Instant::now() + Duration::from_secs(3);
    while s.state.late.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < end, "the reply is discarded");
        sleep(Duration::from_millis(10)).await;
    }
    assert!(r.reply().is_none());
    assert_eq!(s.state.owed_cancel(&r), Some(json!(2)));
    send(&mut s.rmcp_out, cancel(2)).await;
    assert_eq!(recv(&mut s.synth_in).await, cancel(2));
    s.state.end_request(&r);
    // Cancelled before send start: not dispatched, and its queued call is withheld.
    let r = s.state.begin_request(far());
    assert_eq!(s.state.abandon(&r), "not_dispatched");
    send(&mut s.rmcp_out, owned(call(3), &r)).await;
    silent(&mut s.synth_in).await;
    assert_eq!(s.state.sent.tools_call.load(Ordering::Relaxed), 2);
    assert_eq!(s.state.closed(), None);
}

#[tokio::test]
async fn stalled_write_closes_at_the_owning_deadline() {
    // synth reads nothing and its pipe holds 1 KiB.
    let mut s = synth_with(1024);
    let r = s
        .state
        .begin_request(Instant::now() + Duration::from_millis(500));
    let start = Instant::now();
    send(
        &mut s.rmcp_out,
        owned(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "echo", "arguments": {"pad": "p".repeat(64 * 1024)}}}), &r),
    )
    .await;
    assert_eq!(closed_of(&s).await, SynthClose::WriteStalled);
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(450) && took < Duration::from_secs(2),
        "{took:?}"
    );
    assert_eq!(s.state.sent.tools_call.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_call_keeps_room_for_its_cancel() {
    let mut s = synth();
    let r = s.state.begin_request(far());
    for id in 1..=30 {
        send(&mut s.rmcp_out, owned(list(id), &r)).await;
        recv(&mut s.synth_in).await;
        send(&mut s.synth_out, response(&json!(id))).await;
        recv(&mut s.rmcp_in).await;
    }
    // Two messages left: the call goes out holding the last one for its cancellation.
    send(&mut s.rmcp_out, owned(call(31), &r)).await;
    assert_eq!(recv(&mut s.synth_in).await["id"], json!(31));
    assert_eq!((r.messages(), r.room()), (31, 0));
    send(&mut s.rmcp_out, owned(list(32), &r)).await;
    silent(&mut s.synth_in).await;
    assert!(r.over_budget());
    send(&mut s.rmcp_out, cancel(31)).await;
    assert_eq!(recv(&mut s.synth_in).await, cancel(31));
    assert_eq!(r.messages(), REQUEST_MESSAGES);
    s.state.end_request(&r);

    // One message left: a call is withheld rather than sent without room for its cancellation.
    let r = s.state.begin_request(far());
    for id in 100..131 {
        send(&mut s.rmcp_out, owned(list(id), &r)).await;
        recv(&mut s.synth_in).await;
    }
    assert_eq!(r.room(), 1);
    send(&mut s.rmcp_out, owned(call(131), &r)).await;
    silent(&mut s.synth_in).await;
    assert!(r.over_budget());
    assert_eq!(s.state.sent.tools_call.load(Ordering::Relaxed), 1);
    // An answered call frees its reservation.
    s.state.end_request(&r);
    let r = s.state.begin_request(far());
    send(&mut s.rmcp_out, owned(call(200), &r)).await;
    recv(&mut s.synth_in).await;
    assert_eq!(r.room(), REQUEST_MESSAGES - 2);
    send(&mut s.synth_out, response(&json!(200))).await;
    recv(&mut s.rmcp_in).await;
    assert_eq!(r.room(), REQUEST_MESSAGES - 1);
}

#[tokio::test]
async fn queued_line_of_an_ended_request_is_withheld_not_sent_under_the_next() {
    // synth's pipe holds 1 KiB and synth reads nothing yet, so A's first line blocks the outbound task and A's
    // second line is serialized into the pipe from rmcp but not consumed.
    let mut s = synth_with(1024);
    let a = s.state.begin_request(far());
    let big = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "echo", "arguments": {"pad": "p".repeat(8 * 1024)}}});
    send(&mut s.rmcp_out, owned(big, &a)).await;
    send(&mut s.rmcp_out, owned(call(2), &a)).await;
    sleep(Duration::from_millis(100)).await;
    // A ends; B becomes active with its own budget and deadline; then synth reads and the guard consumes A's line.
    s.state.end_request(&a);
    let b = s.state.begin_request(far());
    assert_eq!(recv(&mut s.synth_in).await["id"], json!(1));
    silent(&mut s.synth_in).await;
    assert_eq!(s.state.sent.withheld.load(Ordering::Relaxed), 1);
    assert_eq!(
        (b.messages(), b.requests(), b.room()),
        (0, 0, REQUEST_MESSAGES)
    );
    assert_eq!((a.messages(), a.requests()), (1, 1));
    // B's own call goes out; A's late reply is late and never reaches B's accounting or receipt.
    send(&mut s.rmcp_out, owned(call(3), &b)).await;
    assert_eq!(recv(&mut s.synth_in).await["id"], json!(3));
    send(&mut s.synth_out, response(&json!(1))).await;
    send(&mut s.synth_out, response(&json!(3))).await;
    assert_eq!(recv(&mut s.rmcp_in).await["id"], json!(3));
    assert_eq!(s.state.late.load(Ordering::Relaxed), 1);
    assert_eq!(
        b.bytes.load(Ordering::Relaxed),
        response(&json!(3)).to_string().len() as u64 + 1
    );
    assert_eq!(b.messages(), 1);
    assert_eq!(s.state.closed(), None);
}

/// Through the server route: a malformed tools/list keeps admission and gets the fixed answer with no synth start or
/// send; a valid list after it is served.
#[tokio::test]
async fn malformed_list_at_the_route_then_a_valid_list() {
    use codemode_gateway::broker::{Principal, Registration};
    use codemode_gateway::downstream::{Downstream, Launch, Pipes};
    use codemode_gateway::job::FakeJob;
    use codemode_gateway::record::{JobResult, Record};
    use codemode_gateway::server::{Gateway, Sink, guard_answer};
    use codemode_gateway::settings::{Host, Mode, ServerEntry, Settings};
    use codemode_gateway::start::HintResult;
    use std::sync::atomic::AtomicU64;
    use tokio::io::split;

    let opened = Arc::new(AtomicU64::new(0));
    let count = opened.clone();
    // A legacy peer: refuses server/discover, answers initialize and lists one tool.
    let launch = Launch::Pipes(Box::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
        let (ours, theirs) = duplex(BIG);
        tokio::spawn(async move {
            let (r, mut w) = split(theirs);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let out = match m["method"].as_str() {
                    Some("server/discover") => {
                        json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "Method not found"}})
                    }
                    Some("initialize") => {
                        json!({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": "2025-11-25",
                        "capabilities": {"tools": {}}, "serverInfo": {"name": "peer", "version": "1"}}})
                    }
                    Some("tools/list") => {
                        json!({"jsonrpc": "2.0", "id": m["id"], "result": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}})
                    }
                    _ => continue,
                };
                w.write_all(format!("{out}\n").as_bytes()).await.unwrap();
            }
        });
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }));
    let registration = Registration::from_settings(&Settings {
        profiles: Default::default(),
        servers: vec![ServerEntry {
            server_id: "synth".into(),
            allow: vec!["echo".into()],
        }],
    });
    let principal = Principal {
        mode: Mode::H,
        host: Host::ClaudeCode,
    };
    let ds = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        Arc::new(FakeJob(Ok(()))),
        launch,
    ));
    let sink = Sink::new(Record::new(
        "test",
        Mode::H,
        HintResult::Unverified,
        JobResult::Ok,
    ));
    let (mut input, guard_in) = duplex(BIG);
    let (guard_out, output) = duplex(BIG);
    let mut output = BufReader::new(output);
    let guard = HostGuard::spawn(guard_in, guard_out, guard_answer(principal, sink.clone()));
    let serve = tokio::spawn(Gateway::new(registration, principal, ds.clone(), sink).serve(guard));
    let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "claude-code", "version": "1"}});
    for (id, params) in [
        (1, json!({"_meta": meta, "cursor": 5})),
        (2, json!({"_meta": meta, "cursor": null})),
        (3, Value::Null),
    ] {
        send(
            &mut input,
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params}),
        )
        .await;
        let r = recv(&mut output).await;
        assert_eq!(
            r,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "invalid arguments"}})
        );
    }
    let c = ds.counters();
    assert_eq!(
        (
            ds.synth_starts(),
            opened.load(Ordering::Relaxed),
            c.tools_list.load(Ordering::Relaxed)
        ),
        (0, 0, 0)
    );
    send(
        &mut input,
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {"_meta": meta}}),
    )
    .await;
    let r = recv(&mut output).await;
    assert_eq!(r["id"], 4);
    assert_eq!(r["result"]["tools"][0]["name"], "synth__echo", "{r}");
    assert_eq!(
        (ds.synth_starts(), c.tools_list.load(Ordering::Relaxed)),
        (1, 1)
    );
    drop(input);
    let _ = timeout(Duration::from_secs(3), serve).await;
    ds.shutdown().await;
}

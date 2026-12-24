//! AC-5 guard rows: framing, the Host message-class table, admission, cancellation, the control window, output
//! capacity and the synth-side classes. In-process over Tokio in-memory pipes; the test plays Host, rmcp and synth.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use codemode_gateway::budget::DEADLINE;
use codemode_gateway::guard::RequestReceive;
use codemode_gateway::guard::{
    Answer, HOST_LINE_DEADLINE, HostGuard, INPUT_CAP, LINE_CAP, OUTPUT_QUEUE, OUTSIDE_QUEUE,
    REQUEST_MESSAGES, RESPONSE_CAP, RUN_PLACES, Refusal, SCOPE_KEY, SessionEnd, SynthClose,
    SynthState, Violation, WAIT_LIMIT, WAITING_SLOTS, WINDOW, WINDOW_MESSAGES, WRITE_DEADLINE,
    control_well_formed, first_line, spawn_synth_guard, well_formed,
};
use codemode_gateway::run::BACKSTOP;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream,
    duplex,
};
use tokio::time::{Instant, sleep, timeout};

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;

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

/// After the session ended the guard closes its input to rmcp: end of file, nothing buffered.
async fn closed<R: AsyncRead + Unpin>(r: &mut BufReader<R>) {
    let mut line = String::new();
    let n = timeout(Duration::from_millis(300), r.read_line(&mut line))
        .await
        .expect("rmcp input was not closed")
        .unwrap();
    assert!(n == 0 && line.is_empty(), "unexpected line: {line}");
}

fn call(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "synth__echo"}})
}

/// The session's first listing, answered: it may reach the servers, so only a later one is a read, the class with one
/// place (long-parallel-runs S4).
async fn listed(h: &mut Host) {
    send(&mut h.input, list_id(&json!("first"))).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("first"));
    send(&mut h.rmcp_out, response(&json!("first"))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!("first"));
}

/// [`listed`] for a held writer; what it wrote is then forgotten.
async fn listed_held(h: &mut Held) {
    h.wire.release(usize::MAX / 2);
    send(&mut h.input, list_id(&json!("first"))).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("first"));
    send(&mut h.rmcp_out, response(&json!("first"))).await;
    let wire = h.wire.clone();
    until("the first listing's reply", move || {
        wire.lines().len() == 1 && wire.flush_polls() >= 1
    })
    .await;
    let mut w = h.wire.0.lock().unwrap();
    w.taken.clear();
    w.flush_polls = 0;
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
        ("tools/call", Some(json!({"name": "synth__echo"}))),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "arguments": {"a": 1}, "_meta": {"k": 1}})),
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
            Some(json!({"name": "synth__echo", "arguments": "x"})),
        ),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "arguments": null})),
        ),
        ("tools/call", Some(json!({"name": 5}))),
        ("tools/call", Some(json!("x"))),
        ("tools/call", None),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "_meta": [1]})),
        ),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "inputResponses": "x"})),
        ),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "requestState": 5})),
        ),
        ("tools/list", Some(json!({"_meta": "x"}))),
        // rmcp would read these as absent; the raw shape refuses them.
        ("tools/list", Some(json!({"cursor": 5}))),
        ("tools/list", Some(json!({"cursor": null}))),
        ("tools/list", Some(Value::Null)),
        ("tools/list", Some(json!([]))),
        ("tools/list", Some(json!({"_meta": null}))),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "_meta": null})),
        ),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "requestState": null})),
        ),
        (
            "tools/call",
            Some(json!({"name": "synth__echo", "inputResponses": null})),
        ),
    ] {
        assert!(!ok(method, params.clone()), "{method} {params:?}");
    }
}

#[tokio::test]
async fn refused_work_requests_take_their_turn_and_never_reach_rmcp() {
    let mut h = host();
    listed(&mut h).await;
    // Active requests hold every direct place: refused requests wait like any work request (R7).
    for id in 1..=4 {
        send(&mut h.input, call(id)).await;
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(id));
    }
    let calls = [
        json!({"name": "synth__echo", "arguments": "SECRET-INPUT"}),
        json!({"name": "nope", "arguments": "SECRET-INPUT"}),
        json!({"name": "synth__echo", "arguments": null}),
        json!({"name": "synth__echo", "arguments": [1, 2]}),
        json!({"name": "synth__echo", "arguments": 7}),
        json!({"name": 5, "arguments": {}}),
        json!("SECRET-INPUT"),
        // Fields rmcp decodes beyond name and arguments.
        json!({"name": "synth__echo", "arguments": {}, "_meta": [1]}),
        json!({"name": "synth__echo", "arguments": {}, "inputResponses": "SECRET-INPUT"}),
        json!({"name": "synth__echo", "requestState": 5}),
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
    }
    // long-parallel-runs S4: a request waits only behind its class. Those of another class than the held one are
    // answered at once.
    let (rows, at_once): (Vec<Value>, Vec<Value>) =
        rows.into_iter().partition(|r| r["method"] == "tools/call");
    assert!(!rows.is_empty() && !at_once.is_empty());
    for row in &at_once {
        send(&mut h.input, row.clone()).await;
        assert_eq!(
            recv(&mut h.output).await,
            json!({"jsonrpc": "2.0", "id": row["id"], "error": {"code": -32000, "message": "Invalid", "data": row["method"]}})
        );
    }
    for row in &rows {
        send(&mut h.input, row.clone()).await;
    }
    let valid = json!({"jsonrpc": "2.0", "id": 31, "method": "tools/call", "params": {"name": "synth__echo", "arguments": {"a": 1}}});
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
        (rows.len() + at_once.len()) as u64
    );
    // With the slot free, a refused request is answered at once; refusals are not control messages.
    send(&mut h.rmcp_out, response(&json!(31))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(31));
    for id in 100..140 {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "synth__echo", "_meta": []}}),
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
        closed(&mut h.rmcp_in).await;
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
    let base = serde_json::to_vec(
        &json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {"pad": ""}}),
    )
    .unwrap();
    let pad = len - base.len();
    let v = json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {"pad": "p".repeat(pad)}});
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

#[tokio::test(start_paused = true)]
async fn host_incomplete_line_ends_after_two_seconds() {
    let mut h = host();
    let start = Instant::now();
    h.input.write_all(b"{\"jsonrpc\":").await.unwrap();
    let end = timeout(Duration::from_secs(13), h.guard.wait_end())
        .await
        .unwrap();
    assert_eq!(end, SessionEnd::Framing(Violation::Incomplete));
    assert_eq!(start.elapsed(), HOST_LINE_DEADLINE);
    assert_eq!(HOST_LINE_DEADLINE, Duration::from_secs(2));
}

/// S2: a line completing 1.9 s after its first byte is accepted; the same line at 2.1 s is not (paused clock). The
/// worst case from the first byte stays within the plugin entry's tool time limit, from the exported constants only.
#[tokio::test(start_paused = true)]
async fn host_line_receipt_boundary_and_worst_case() {
    let mut line = serde_json::to_vec(&call(1)).unwrap();
    line.push(b'\n');
    let cut = line.len() / 2;
    let mut h = host();
    h.input.write_all(&line[..cut]).await.unwrap();
    sleep(Duration::from_millis(1_900)).await;
    h.input.write_all(&line[cut..]).await.unwrap();
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    assert_eq!(h.guard.ended(), None);

    let mut h = host();
    h.input.write_all(&line[..cut]).await.unwrap();
    sleep(Duration::from_millis(2_100)).await;
    assert_eq!(end_of(&h).await, SessionEnd::Framing(Violation::Incomplete));

    let worst = |work: Duration| HOST_LINE_DEADLINE + work + WRITE_DEADLINE;
    // A run waits for its place and its Worker inside its backstop (long-parallel-runs S6).
    assert_eq!(worst(BACKSTOP), Duration::from_secs(3687));
    assert_eq!(worst(WAIT_LIMIT + DEADLINE), Duration::from_secs(52));
    assert!(worst(BACKSTOP) <= Duration::from_secs(3720));
}

/// S2: `first_line` reads the first Host line under the guard's limits. A completed line is replayed with the rest of the
/// stream; a late, over-cap, cut or absent line is None and its bytes are replayed once, then the stream ends.
#[tokio::test(start_paused = true)]
async fn first_line_reads_and_replays_the_stream() {
    async fn all<R: AsyncRead + Unpin>(mut r: R) -> Vec<u8> {
        let mut out = Vec::new();
        r.read_to_end(&mut out).await.unwrap();
        out
    }
    // A line and the bytes after it, then the rest of the stream.
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(b"{\"a\":1}\nrest").await.unwrap();
    let (line, replay) = first_line(rx).await;
    assert_eq!(line.as_deref(), Some(&b"{\"a\":1}"[..]));
    tx.write_all(b"more").await.unwrap();
    drop(tx);
    assert_eq!(all(replay).await, b"{\"a\":1}\nrestmore");

    // A line completing at 1.9 s is read; at 2.1 s it is None, and the late bytes are never replayed.
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(b"{\"a\":").await.unwrap();
    let writer = tokio::spawn(async move {
        sleep(Duration::from_millis(1_900)).await;
        tx.write_all(b"1}\n").await.unwrap();
        tx
    });
    let (line, _) = first_line(rx).await;
    assert_eq!(line.as_deref(), Some(&b"{\"a\":1}"[..]));
    drop(writer.await.unwrap());
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(b"{\"a\":").await.unwrap();
    let late = tokio::spawn(async move {
        sleep(Duration::from_millis(2_100)).await;
        // Nothing reads any more by then.
        let _ = tx.write_all(b"1}\n").await;
    });
    let (line, replay) = first_line(rx).await;
    assert_eq!(line, None);
    assert_eq!(all(replay).await, b"{\"a\":");
    late.await.unwrap();

    // Over the cap, EOF inside a line and an empty stream: the bytes read, then the end.
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(&vec![b'x'; LINE_CAP + 1]).await.unwrap();
    let (line, replay) = first_line(rx).await;
    assert_eq!((line, all(replay).await.len()), (None, LINE_CAP + 1));
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(b"abc").await.unwrap();
    drop(tx);
    let (line, replay) = first_line(rx).await;
    assert_eq!((line, all(replay).await), (None, b"abc".to_vec()));
    let (tx, rx) = duplex(BIG);
    drop(tx);
    let (line, replay) = first_line(rx).await;
    assert_eq!((line, all(replay).await), (None, Vec::new()));
}

/// S2, connected: `first_line` feeds a real `HostGuard`. A line completing 1.9 s after its first byte is accepted; at
/// 2.1 s the session ends as a terminal framing refusal at 2 s, and bytes that arrive later recover nothing. The worst
/// case from the first byte through this path is 3687 s (`run_code`) and 52 s (direct), from the exported constants.
#[tokio::test(start_paused = true)]
async fn first_line_into_the_guard_keeps_the_two_second_receipt() {
    let mut line = serde_json::to_vec(&call(1)).unwrap();
    line.push(b'\n');
    let cut = line.len() / 2;
    let connect = |rx: DuplexStream| async move {
        let (first, replay) = first_line(rx).await;
        let (guard_out, output) = duplex(BIG);
        let g = HostGuard::spawn(replay, guard_out, answer());
        (first, g, BufReader::new(output))
    };

    // 1.9 s: the line completes, the guard forwards it, the session stays open.
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(&line[..cut]).await.unwrap();
    let rest = line[cut..].to_vec();
    let writer = tokio::spawn(async move {
        sleep(Duration::from_millis(1_900)).await;
        tx.write_all(&rest).await.unwrap();
        tx
    });
    let (first, mut g, _output) = connect(rx).await;
    assert!(first.is_some());
    let mut rmcp_in = BufReader::new(g.rmcp_input);
    assert_eq!(recv(&mut rmcp_in).await["id"], json!(1));
    assert_eq!(g.handle.ended(), None);
    let _ = (&mut g.rmcp_output, writer.await.unwrap());

    // 2.1 s: first_line gives up at 2 s; the guard ends the session as Incomplete without a fresh 2 s, forwards
    // nothing, and the later bytes recover nothing.
    let (mut tx, rx) = duplex(BIG);
    tx.write_all(&line[..cut]).await.unwrap();
    let rest = line[cut..].to_vec();
    let start = Instant::now();
    let late = tokio::spawn(async move {
        sleep(Duration::from_millis(2_100)).await;
        let _ = tx.write_all(&rest).await;
    });
    let (first, g, _output) = connect(rx).await;
    assert_eq!(first, None);
    let end = timeout(Duration::from_secs(3), g.handle.wait_end())
        .await
        .unwrap();
    assert_eq!(end, SessionEnd::Framing(Violation::Incomplete));
    assert_eq!(start.elapsed(), HOST_LINE_DEADLINE);
    let mut rmcp_in = BufReader::new(g.rmcp_input);
    closed(&mut rmcp_in).await;
    late.await.unwrap();
    assert_eq!(
        g.handle.ended(),
        Some(SessionEnd::Framing(Violation::Incomplete))
    );

    let worst = |work: Duration| HOST_LINE_DEADLINE + work + WRITE_DEADLINE;
    // A run waits for its place and its Worker inside its backstop (long-parallel-runs S6).
    assert_eq!(worst(BACKSTOP), Duration::from_secs(3687));
    assert_eq!(worst(WAIT_LIMIT + DEADLINE), Duration::from_secs(52));
}

fn named(id: u64, name: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name}})
}

/// long-parallel-runs S4: 64 runs, 4 direct requests and 1 read are active at once. A full class holds back only its
/// own, oldest first.
#[tokio::test]
async fn admission_has_three_classes() {
    let mut h = host();
    let list = |id: u64| json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"});
    // The session's first listing reaches the servers; a later one reads memory only.
    send(&mut h.input, list(2)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(2));
    send(&mut h.rmcp_out, response(&json!(2))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(2));
    // An H `search_tools` call is a direct request (short-tool-text S11): it waits when the four places are taken.
    for (name, over, places, first) in [
        ("run_code", "run_code", 64, 100),
        ("echo", "search_tools", 4, 200),
    ] {
        for id in first..first + places {
            send(&mut h.input, named(id, name)).await;
            assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(id), "{name}");
        }
        send(&mut h.input, named(first + places, over)).await;
        silent(&mut h.rmcp_in).await;
    }
    // A later listing is a read, the third class: it has one place, and the next waits behind the one that waits.
    send(&mut h.input, list(300)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(300));
    send(&mut h.input, list(301)).await;
    silent(&mut h.rmcp_in).await;
    send(&mut h.input, list(1)).await;
    silent(&mut h.rmcp_in).await;
    for (freed, next) in [(300, 301), (200, 204), (100, 164), (301, 1)] {
        send(&mut h.rmcp_out, response(&json!(freed))).await;
        assert_eq!(recv(&mut h.output).await["id"], json!(freed));
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(next));
        silent(&mut h.rmcp_in).await;
    }
}

/// S4, S6: a run waits for its place as long as it waits for a Worker, any other request 5 s; a cancelled waiting run
/// leaves the queue at once.
#[tokio::test(start_paused = true)]
async fn a_run_waits_sixty_seconds_for_a_place() {
    let mut h = host();
    for id in 0..64 {
        send(&mut h.input, named(id, "run_code")).await;
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(id));
    }
    let t0 = Instant::now();
    send(&mut h.input, named(64, "run_code")).await;
    send(&mut h.input, named(65, "run_code")).await;
    sleep(Duration::from_millis(10)).await;
    send(&mut h.input, cancel(64)).await;
    let mut line = String::new();
    timeout(Duration::from_secs(61), h.output.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let busy: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (busy["id"].clone(), t0.elapsed() >= Duration::from_secs(60)),
        (json!(65), true),
        "{busy}"
    );
    assert!(t0.elapsed() < Duration::from_secs(61));
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn admission_one_active_and_thirty_two_waiting() {
    let mut h = host();
    listed(&mut h).await;
    for id in 1..=33 {
        send(&mut h.input, list(id)).await;
    }
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    silent(&mut h.rmcp_in).await;
    silent(&mut h.output).await;
    assert_eq!(
        h.guard.stats().peak_waiting.load(Ordering::Relaxed),
        WAITING_SLOTS as u64
    );

    send(&mut h.input, list(34)).await;
    let refused = recv(&mut h.output).await;
    assert_eq!(
        (refused["id"].clone(), refused["error"]["message"].clone()),
        (json!(34), json!("Busy"))
    );
    send(&mut h.input, list(35)).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(35));
    silent(&mut h.rmcp_in).await;
    // long-parallel-runs S4: a request of another class with a free place does not wait behind them.
    send(&mut h.input, named(36, "run_code")).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(36));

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
    listed(&mut h).await;
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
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
    listed(&mut h).await;
    // A holds the slot and B waits. A ping overfills the pipe to rmcp, whose reader is paused, so the dispatcher is
    // stuck writing while B's wait limit passes and A's response frees the slot: both are ready when it runs again.
    let mut a = padded_call(1, 8 * 1024);
    a.push(b'\n');
    h.input.write_all(&a).await.unwrap();
    send(&mut h.input, list(2)).await;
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
    listed(&mut h).await;
    for id in 1..=3 {
        send(&mut h.input, list(id)).await;
    }
    let one = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(one, json!(1));
    // Waiting: removed with no response and never passed on.
    send(&mut h.input, cancel(2)).await;
    silent(&mut h.output).await;
    silent(&mut h.rmcp_in).await;
    // Active: passed to rmcp once; a repeat is a no-op.
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    send(&mut h.input, cancel(1)).await;
    silent(&mut h.rmcp_in).await;
    // rmcp writes nothing for a cancelled request; the handler's end, under the id the SDK received, frees the slot.
    h.guard.handler_ended(&one);
    // From the first retirement of an unanswered request on, the SDK knows each request under an id of the guard's own.
    let three = recv(&mut h.rmcp_in).await["id"].clone();
    // Delivered: a cancel after the response was written is a no-op.
    send(&mut h.rmcp_out, response(&three)).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(3));
    send(&mut h.input, cancel(3)).await;
    silent(&mut h.rmcp_in).await;
    // An uncancelled request is not freed by the handler signal alone.
    send(&mut h.input, list(4)).await;
    send(&mut h.input, list(5)).await;
    let four = recv(&mut h.rmcp_in).await["id"].clone();
    h.guard.handler_ended(&four);
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.ended(), None);
}

/// A Host may cancel every run at once: 64 active and 32 waiting cancels in one burst are not window traffic.
#[tokio::test(start_paused = true)]
async fn cancelling_every_run_at_once_keeps_the_session() {
    let mut h = host();
    let places = RUN_PLACES as u64;
    let all = places + WAITING_SLOTS as u64;
    for id in 0..places {
        send(&mut h.input, named(id, "run_code")).await;
        assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(id));
    }
    for id in places..all {
        send(&mut h.input, named(id, "run_code")).await;
    }
    silent(&mut h.rmcp_in).await;
    assert_eq!(
        h.guard.stats().peak_waiting.load(Ordering::Relaxed),
        WAITING_SLOTS as u64
    );
    for id in (places..all).chain(0..places) {
        send(&mut h.input, cancel(id)).await;
    }
    for id in 0..places {
        assert_eq!(recv(&mut h.rmcp_in).await, cancel(id));
    }
    silent(&mut h.rmcp_in).await;
    silent(&mut h.output).await;
    assert_eq!(h.guard.ended(), None);
    for id in 0..places {
        h.guard.handler_ended(&json!(id));
    }
    for name in ["run_code", "echo"] {
        send(&mut h.input, named(all, name)).await;
        let seen = next_call(&mut h.rmcp_in).await["id"].clone();
        send(&mut h.rmcp_out, response(&seen)).await;
        assert_eq!(recv(&mut h.output).await["id"], json!(all), "{name}");
    }
    assert_eq!(h.guard.ended(), None);
}

/// A cancel that takes nothing back is charged as any control message: an unknown ID, a repeat, or no target.
#[tokio::test(start_paused = true)]
async fn cancels_that_take_nothing_back_still_fill_the_window() {
    let limit = u64::from(WINDOW_MESSAGES);

    let mut h = host();
    for id in 0..=limit {
        send(&mut h.input, cancel(1000 + id)).await;
    }
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);

    // The one cancel that takes the request back is free; its repeats are not.
    let mut h = host();
    send(&mut h.input, named(1, "run_code")).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    for _ in 0..=limit {
        send(&mut h.input, cancel(1)).await;
    }
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    silent(&mut h.rmcp_in).await;
    assert_eq!(h.guard.ended(), None);
    send(&mut h.input, cancel(1)).await;
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);

    let mut h = host();
    for _ in 0..=limit {
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled"}),
        )
        .await;
    }
    assert_eq!(end_of(&h).await, SessionEnd::ControlWindow);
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
    closed(&mut h.rmcp_in).await;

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
    closed(&mut h.rmcp_in).await;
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

/// Leaves one request of `r` sent and unanswered: a notification is charged only to a request with something open on
/// the connection (long-parallel-runs S3).
async fn open_request(s: &mut Synth, r: &Arc<RequestReceive>) {
    s.state.set_negotiator(r);
    send(&mut s.rmcp_out, list(9)).await;
    recv(&mut s.synth_in).await;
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
            // long-parallel-runs S3: still a possible reply, so it waits for its newline until the line deadline.
            Violation::Incomplete,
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

const MIB: usize = 1024 * 1024;
/// The byte bound of a dropped line (long-parallel-runs S3).
const DROP: usize = 16 * MIB;

/// A reply line of `len` bytes, newline excluded, with the id after the result, as the official TypeScript SDK writes it.
fn long_reply(id: u64, len: usize) -> Vec<u8> {
    let head = r#"{"result":{"p":""#;
    let tail = format!(r#""}},"jsonrpc":"2.0","id":{id}}}"#);
    let mut line = head.as_bytes().to_vec();
    line.resize(len - tail.len(), b'p');
    line.extend_from_slice(tail.as_bytes());
    line.push(b'\n');
    line
}

/// `r` has the calls `ids` sent and unanswered.
async fn open_calls(s: &mut Synth, r: &Arc<RequestReceive>, ids: &[u64]) {
    s.state.set_negotiator(r);
    for &id in ids {
        send(&mut s.rmcp_out, owned(call(id), r)).await;
        recv(&mut s.synth_in).await;
    }
}

#[tokio::test]
async fn a_reply_over_one_mib_is_dropped_and_the_link_stays() {
    // The newline counts: a line of exactly 1 MiB passes; one byte more, parsed or not, is dropped.
    for (len, delivered) in [
        (MIB - 1, true),
        (MIB, false),
        (LINE_CAP, false),
        (LINE_CAP + 1, false),
        (DROP, false),
    ] {
        let mut s = synth();
        let r = s.state.begin_request(far());
        open_calls(&mut s, &r, &[1, 2]).await;
        s.synth_out.write_all(&long_reply(1, len)).await.unwrap();
        if delivered {
            let mut line = String::new();
            timeout(Duration::from_secs(3), s.rmcp_in.read_line(&mut line))
                .await
                .expect("the line is delivered")
                .unwrap();
            assert_eq!(line.len(), len + 1);
        } else {
            send(&mut s.synth_out, response(&json!(2))).await;
            assert_eq!(recv(&mut s.rmcp_in).await["id"], json!(2), "{len}");
            assert!(
                !r.tripped(),
                "{len}: nothing of the dropped reply is charged"
            );
        }
        assert_eq!(
            (s.state.closed(), s.state.late.load(Ordering::Relaxed)),
            (None, 0),
            "{len}"
        );
    }
}

#[tokio::test]
async fn a_dropped_line_has_a_byte_and_a_time_bound() {
    let mut s = synth();
    let r = s.state.begin_request(far());
    open_calls(&mut s, &r, &[1]).await;
    let line = long_reply(1, DROP + 1);
    // The guard stops reading at the bound, so the rest of the write has nowhere to go.
    let _ = s.synth_out.write_all(&line).await;
    assert_eq!(
        closed_of(&s).await,
        SynthClose::Framing(Violation::Oversize)
    );

    let mut s = synth();
    let r = s.state.begin_request(far());
    open_calls(&mut s, &r, &[1]).await;
    let line = long_reply(1, 2 * MIB);
    let start = Instant::now();
    s.synth_out
        .write_all(&line[..line.len() - 2])
        .await
        .unwrap();
    assert_eq!(
        closed_of(&s).await,
        SynthClose::Framing(Violation::Incomplete)
    );
    assert!(start.elapsed() >= Duration::from_millis(4_900));
}

/// One window message each, however long the line: late, unknown, or a second reply to a live owner.
#[tokio::test]
async fn a_dropped_line_nobody_waits_for_costs_one_window_message() {
    let mut s = synth();
    let r = s.state.begin_request(far());
    open_calls(&mut s, &r, &[1]).await;
    s.synth_out
        .write_all(&long_reply(1, LINE_CAP + 1))
        .await
        .unwrap();
    // The second reply to 1, then 31 unknown IDs: 32 messages.
    for id in std::iter::once(1).chain(100..131) {
        s.synth_out
            .write_all(&long_reply(id, LINE_CAP + 1))
            .await
            .unwrap();
    }
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        (s.state.closed(), s.state.late.load(Ordering::Relaxed)),
        (None, 32)
    );
    assert!(!r.tripped());
    let _ = s.synth_out.write_all(&long_reply(131, LINE_CAP + 1)).await;
    assert_eq!(closed_of(&s).await, SynthClose::OutsideWindow);
}

#[tokio::test]
async fn a_line_over_the_cap_that_is_no_reply_closes_the_link() {
    let pad = "p".repeat(LINE_CAP);
    for line in [
        format!(r#"{{"jsonrpc":"2.0","method":"notifications/message","params":{{"d":"{pad}"}}}}"#),
        format!(r#"{{"jsonrpc":"2.0","params":{{"d":"{pad}"}},"id":1,"method":"ping"}}"#),
        format!(r#"{{"jsonrpc":"2.0","id":1,"params":{{"d":"{pad}"}},"m\u0065thod":"ping"}}"#),
        format!(r#"{{"jsonrpc":"2.0","result":{{"d":"{pad}"}},"\u0069d":1}}"#),
    ] {
        let mut s = synth();
        let r = s.state.begin_request(far());
        open_calls(&mut s, &r, &[1]).await;
        let _ = s.synth_out.write_all(format!("{line}\n").as_bytes()).await;
        assert_eq!(
            closed_of(&s).await,
            SynthClose::Framing(Violation::Oversize),
            "{}",
            &line[line.len() - 40..]
        );
    }

    // The reply to a start request is never dropped.
    let mut s = synth();
    let r = s.state.begin_request(far());
    s.state.set_negotiator(&r);
    send(
        &mut s.rmcp_out,
        json!({"jsonrpc": "2.0", "id": 5, "method": "initialize"}),
    )
    .await;
    recv(&mut s.synth_in).await;
    let _ = s.synth_out.write_all(&long_reply(5, LINE_CAP + 1)).await;
    assert_eq!(
        closed_of(&s).await,
        SynthClose::Framing(Violation::Oversize)
    );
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
    open_request(&mut s, &receive).await;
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
    open_request(&mut s, &receive).await;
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
    open_request(&mut s, &receive).await;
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
        owned(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "synth__echo", "arguments": {"pad": "p".repeat(64 * 1024)}}}), &r),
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

/// An adapter that takes every byte offered at once and holds its flush until released: a line handed off whole
/// whose flush is still pending.
struct HeldFlush {
    inner: DuplexStream,
    held: Arc<AtomicBool>,
    waker: Arc<std::sync::Mutex<Option<Waker>>>,
}

impl AsyncWrite for HeldFlush {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        *self.waker.lock().unwrap() = Some(cx.waker().clone());
        if self.held.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A synth whose pipe is a [`HeldFlush`] over a buffer of `buf` bytes; the returned closure releases the flush.
fn synth_held(buf: usize) -> (Synth, impl Fn()) {
    let (synth_out, guard_from) = duplex(BIG);
    let (guard_to, synth_in) = duplex(buf);
    let held = Arc::new(AtomicBool::new(true));
    let waker = Arc::new(std::sync::Mutex::new(None::<Waker>));
    let state = SynthState::new();
    let p = spawn_synth_guard(
        state.clone(),
        guard_from,
        HeldFlush {
            inner: guard_to,
            held: held.clone(),
            waker: waker.clone(),
        },
    );
    let release = move || {
        held.store(false, Ordering::SeqCst);
        if let Some(w) = waker.lock().unwrap().take() {
            w.wake();
        }
    };
    (
        Synth {
            state,
            synth_in: BufReader::new(synth_in),
            synth_out,
            rmcp_in: BufReader::new(p.rmcp_input),
            rmcp_out: p.rmcp_output,
        },
        release,
    )
}

#[tokio::test]
async fn queued_line_of_an_ended_request_is_withheld_not_sent_under_the_next() {
    // A's first line is handed to the adapter whole, but the adapter's flush is still pending, so the writer is busy
    // and A's second line is serialized into the pipe from rmcp but not consumed.
    let (mut s, release) = synth_held(16 * 1024);
    let a = s.state.begin_request(far());
    let big = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "synth__echo", "arguments": {"pad": "p".repeat(8 * 1024)}}});
    send(&mut s.rmcp_out, owned(big, &a)).await;
    send(&mut s.rmcp_out, owned(call(2), &a)).await;
    sleep(Duration::from_millis(100)).await;
    // A ends; B becomes active with its own budget and deadline; then the flush completes and the guard consumes
    // A's line.
    s.state.end_request(&a);
    let b = s.state.begin_request(far());
    release();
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

/// A real partial line: synth's pipe holds 1 KiB and synth reads nothing yet, so only a prefix of A's first line
/// is handed off. When A ends, the rest is withheld and the connection closes: nothing follows the prefix, no cancel
/// and no later line.
#[tokio::test]
async fn partial_line_of_an_ended_request_closes_the_connection() {
    let mut s = synth_with(1024);
    let a = s.state.begin_request(far());
    let big = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "synth__echo", "arguments": {"pad": "p".repeat(8 * 1024)}}});
    send(&mut s.rmcp_out, owned(big, &a)).await;
    send(&mut s.rmcp_out, owned(call(2), &a)).await;
    sleep(Duration::from_millis(100)).await;
    s.state.end_request(&a);
    assert_eq!(closed_of(&s).await, SynthClose::WriteStalled);
    // Only the prefix reached synth: no complete line, then end of input.
    let mut seen = Vec::new();
    timeout(
        Duration::from_secs(3),
        s.synth_in.read_until(b'\n', &mut seen),
    )
    .await
    .expect("the pipe ends")
    .unwrap();
    assert!(seen.len() <= 1024 && seen.last() != Some(&b'\n'));
    let c = &s.state.sent;
    assert_eq!(
        [&c.tools_call, &c.cancelled].map(|n| n.load(Ordering::Relaxed)),
        [1, 0]
    );
    assert_eq!(a.requests(), 1);
    assert_eq!(s.state.owed_cancel(&a), None);
}

/// Through the server route: a malformed tools/list keeps admission and gets the fixed answer with no start or send of
/// its own; a valid list after it is served, with one registered server and with two (p4-server-registry S7, S8).
#[tokio::test]
async fn malformed_list_at_the_route_then_a_valid_list() {
    use codemode_gateway::broker::Principal;
    use codemode_gateway::downstream::{Downstream, Launch, Pipes};
    use codemode_gateway::job::FakeJob;
    use codemode_gateway::record::{JobResult, Record};
    use codemode_gateway::server::{Gateway, Sink, guard_answer};
    use codemode_gateway::settings::Mode;
    use codemode_gateway::start::HintResult;
    use std::sync::atomic::AtomicU64;
    use tokio::io::split;

    for ids in [&["synth"][..], &["alpha", "synth"]] {
        let opened = Arc::new(AtomicU64::new(0));
        let count = opened.clone();
        // A legacy peer for each server: refuses server/discover, answers initialize and lists one tool.
        let launch = Launch::Pipes(Box::new(move |_: &str| {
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
        let servers: Vec<(&str, &[&str])> = ids.iter().map(|id| (*id, &["echo"][..])).collect();
        let registration = common::registration_of(&servers);
        let principal = Principal { mode: Mode::H };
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
        let mut serve =
            tokio::spawn(Gateway::new(registration, principal, ds.clone(), sink).serve(guard));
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
        // Each link's one start is the collection sweep's at serve start; its listing is not recorded (server-scale S5).
        let n = ids.len() as u64;
        tokio::time::timeout(Duration::from_secs(60), ds.swept())
            .await
            .expect("the first sweep ends");
        let c = ds.counters();
        assert_eq!(
            (
                ds.synth_starts(),
                opened.load(Ordering::Relaxed),
                c.tools_list.load(Ordering::Relaxed)
            ),
            (n, n, 0)
        );
        send(
            &mut input,
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {"_meta": meta}}),
        )
        .await;
        let r = recv(&mut output).await;
        assert_eq!(r["id"], 4);
        let names: Vec<Value> = r["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{r}"))
            .iter()
            .map(|t| t["name"].clone())
            .collect();
        let want: Vec<Value> = ids.iter().map(|id| json!(format!("{id}__echo"))).collect();
        assert_eq!(names, want, "{r}");
        assert_eq!(
            (ds.synth_starts(), c.tools_list.load(Ordering::Relaxed)),
            (n, 0),
            "the list answers from the catalog the sweep filled"
        );
        drop(input);
        // Downstream cleanup runs before a serve task that did not end cleanly within 3 s fails the test.
        let ended = close::serve_ended(&mut serve).await;
        ds.shutdown().await;
        if let Err(why) = ended {
            panic!("{why}");
        }
        assert!(ds.exit_settled());
    }
}

fn padded(id: &Value, bytes: usize) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"pad": "x".repeat(bytes)}})
}

/// A Host output the test meters byte by byte: nothing is taken until released, so a positive count of pending polls
/// is the acknowledgement that the writer reached a line and is parked at the offset the taken bytes show.
#[derive(Default)]
struct Wire {
    taken: Vec<u8>,
    budget: usize,
    pending: usize,
    waker: Option<Waker>,
    dropped: bool,
    flush: Flush,
    flush_polls: usize,
    flush_waker: Option<Waker>,
}

/// What the metered Host output does at a flush: completes, parks until told otherwise, or fails.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Flush {
    #[default]
    Ready,
    Pending,
    Fail,
}

#[derive(Clone, Default)]
struct Scripted(Arc<std::sync::Mutex<Wire>>);

impl Scripted {
    fn release(&self, n: usize) {
        let waker = {
            let mut w = self.0.lock().unwrap();
            w.budget = w.budget.saturating_add(n);
            w.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Sets the flush behaviour and wakes a parked flush so it looks again.
    fn set_flush(&self, flush: Flush) {
        let waker = {
            let mut w = self.0.lock().unwrap();
            w.flush = flush;
            w.flush_waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// How many times the writer polled the flush: the acknowledgement that it reached it.
    fn flush_polls(&self) -> usize {
        self.0.lock().unwrap().flush_polls
    }

    fn taken(&self) -> Vec<u8> {
        self.0.lock().unwrap().taken.clone()
    }

    fn pending(&self) -> usize {
        self.0.lock().unwrap().pending
    }

    fn dropped(&self) -> bool {
        self.0.lock().unwrap().dropped
    }

    /// The complete lines taken, parsed.
    fn lines(&self) -> Vec<Value> {
        let bytes = self.taken();
        let mut parts: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
        parts.pop();
        parts
            .into_iter()
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect()
    }
}

/// What the writer owns: dropping it is the writer's exit.
struct WireHandle(Scripted);

impl Drop for WireHandle {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().dropped = true;
    }
}

impl AsyncWrite for WireHandle {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let mut w = self.0.0.lock().unwrap();
        if w.budget == 0 {
            w.pending += 1;
            w.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let n = w.budget.min(buf.len());
        w.taken.extend_from_slice(&buf[..n]);
        w.budget -= n;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let mut w = self.0.0.lock().unwrap();
        w.flush_polls += 1;
        match w.flush {
            Flush::Ready => Poll::Ready(Ok(())),
            Flush::Pending => {
                w.flush_waker = Some(cx.waker().clone());
                Poll::Pending
            }
            Flush::Fail => Poll::Ready(Err(std::io::Error::other("the flush failed"))),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct Held {
    input: DuplexStream,
    wire: Scripted,
    rmcp_in: BufReader<tokio::io::ReadHalf<tokio::io::SimplexStream>>,
    rmcp_out: tokio::io::WriteHalf<tokio::io::SimplexStream>,
    guard: codemode_gateway::guard::HostHandle,
}

fn held() -> Held {
    let (input, guard_in) = duplex(BIG);
    let wire = Scripted::default();
    let g = HostGuard::spawn(guard_in, WireHandle(wire.clone()), answer());
    Held {
        input,
        wire,
        rmcp_in: BufReader::new(g.rmcp_input),
        rmcp_out: g.rmcp_output,
        guard: g.handle,
    }
}

async fn end_of_held(h: &Held) -> SessionEnd {
    timeout(Duration::from_secs(3), h.guard.wait_end())
        .await
        .expect("session end in time")
}

/// A finite wait on an observation: true within the bound, or the test fails with what was awaited.
async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        sleep(Duration::from_millis(2)).await;
    }
    panic!("not reached: {what}");
}

/// The first work request line the SDK side receives; the id it carries is the id the SDK knows.
async fn next_call(r: &mut BufReader<tokio::io::ReadHalf<tokio::io::SimplexStream>>) -> Value {
    for _ in 0..8 {
        let line = recv(r).await;
        if line["method"] == json!("tools/call") || line["method"] == json!("tools/list") {
            return line;
        }
    }
    panic!("no call reached the SDK");
}

/// One unanswered request, then the SDK's replies to it and a probe: the probe is dropped as a reply nothing owns,
/// which proves every reply before it was read and bound. `unowned` is how many of `replies` are themselves dropped
/// as owned by no admission: the probe is the last drop, so the count reaches `before + unowned + 1` only when it was
/// read, whatever the replies did.
async fn reply_and_probe(h: &mut Held, replies: &[Value], unowned: u64) {
    let before = h.guard.stats().dropped.load(Ordering::Relaxed);
    for reply in replies {
        send(&mut h.rmcp_out, reply.clone()).await;
    }
    send(&mut h.rmcp_out, response(&json!("probe"))).await;
    let guard = h.guard.clone();
    until("the probe was read", move || {
        guard.stats().dropped.load(Ordering::Relaxed) == before + unowned + 1
    })
    .await;
}

/// A Host cancel the dispatcher is known to have accepted. The dispatcher handles Host lines in order, so a ping sent
/// right behind the cancel reaches rmcp only after the cancel's effect on the admission (and on the parked writer) is
/// in place. The ping is never answered: it stays one open control request and writes nothing to the Host. Returns
/// every line that reached rmcp ahead of the ping, which is exactly what the guard forwarded for the cancel (the
/// dispatcher is in order), so each caller asserts the count its cell owes: zero for a bound or committed reply, the
/// one owned cancel for an unanswered request.
async fn cancel_accepted(h: &mut Held, id: u64, barrier: &str) -> Vec<Value> {
    send(&mut h.input, cancel(id)).await;
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": barrier, "method": "ping"}),
    )
    .await;
    let mut ahead = Vec::new();
    for _ in 0..4 {
        let line = recv(&mut h.rmcp_in).await;
        if line["method"] == json!("ping") && line["id"] == json!(barrier) {
            return ahead;
        }
        ahead.push(line);
    }
    panic!("the ping behind the cancel never reached rmcp");
}

/// One typed table: what a Host cancel or the session's end does to one reply at each phase of its publication,
/// observed on the metered Host output (bytes and lines, writer parked or gone) and on the next admission.
#[tokio::test]
async fn host_publication_matrix_cancel_and_end_at_each_phase() {
    struct Cell {
        phase: &'static str,
        event: &'static str,
        /// The ids of the lines that reach the Host whole before call 2's own reply (a cancel only).
        lines: &'static [&'static str],
        /// The bytes of a line the writer had already handed off when the session ended.
        prefix: usize,
    }
    let cells = [
        Cell {
            phase: "before_reply",
            event: "cancel",
            lines: &[],
            prefix: 0,
        },
        Cell {
            phase: "queued",
            event: "cancel",
            lines: &["p"],
            prefix: 0,
        },
        Cell {
            phase: "first_byte",
            event: "cancel",
            lines: &["1"],
            prefix: 0,
        },
        Cell {
            phase: "before_reply",
            event: "end",
            lines: &[],
            prefix: 0,
        },
        Cell {
            phase: "queued",
            event: "end",
            lines: &[],
            prefix: 0,
        },
        Cell {
            phase: "first_byte",
            event: "end",
            lines: &[],
            prefix: 3,
        },
    ];
    for cell in cells {
        let tag = format!("{} / {}", cell.phase, cell.event);
        let mut h = held();
        let before_pending = h.wire.pending();
        match cell.phase {
            "before_reply" => {
                send(&mut h.input, call(1)).await;
                assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1), "{tag}");
            }
            "queued" => {
                send(
                    &mut h.input,
                    json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}),
                )
                .await;
                send(&mut h.input, call(1)).await;
                assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("p"), "{tag}");
                assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1), "{tag}");
                reply_and_probe(&mut h, &[padded(&json!("p"), 300), response(&json!(1))], 0).await;
                // The writer holds the control line at offset zero; the reply of 1 is queued behind it.
                let wire = h.wire.clone();
                until("the writer is parked at the control line", move || {
                    wire.pending() > before_pending
                })
                .await;
                assert!(h.wire.taken().is_empty(), "{tag}");
            }
            _ => {
                send(&mut h.input, call(1)).await;
                assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1), "{tag}");
                h.wire.release(3);
                reply_and_probe(&mut h, &[padded(&json!(1), 300)], 0).await;
                let wire = h.wire.clone();
                until("three bytes handed off", move || wire.taken().len() == 3).await;
                // The release came before the reply, so any pending poll is the one after the prefix.
                let wire = h.wire.clone();
                until("the writer is parked after them", move || {
                    wire.pending() >= 1
                })
                .await;
            }
        }
        if cell.event == "cancel" {
            if cell.phase == "before_reply" {
                // The SDK's late reply to the cancelled request arrives after the cancellation was accepted: the
                // cancel passed on to rmcp is the acceptance.
                send(&mut h.input, cancel(1)).await;
                let c = recv(&mut h.rmcp_in).await;
                assert_eq!(
                    c,
                    cancel(1),
                    "{tag}: the one owned cancel, naming the unanswered request"
                );
                reply_and_probe(&mut h, &[padded(&json!(1), 300)], 1).await;
            } else {
                // The writer is released only after the cancel was accepted: nothing of the reply is out yet (the
                // queued line) or only its committed prefix (the first byte), whichever way the cancel is not passed on.
                let forwarded = cancel_accepted(&mut h, 1, "accepted").await;
                assert!(
                    forwarded.is_empty(),
                    "{tag}: a cancel of a bound or committed reply is never forwarded"
                );
            }
            h.wire.release(usize::MAX / 2);
            // The next admission goes through and publishes: that is the positive proof the slot retired once.
            send(&mut h.input, call(2)).await;
            let two = next_call(&mut h.rmcp_in).await["id"].clone();
            send(&mut h.rmcp_out, response(&two)).await;
            let wire = h.wire.clone();
            let want = cell.lines.len() + 1;
            until("call 2's own line", move || wire.lines().len() == want).await;
            let ids: Vec<String> = h
                .wire
                .lines()
                .iter()
                .map(|l| l["id"].to_string().trim_matches('"').to_string())
                .collect();
            let mut expected: Vec<String> = cell.lines.iter().map(|s| s.to_string()).collect();
            expected.push("2".into());
            assert_eq!(ids, expected, "{tag}");
        } else {
            h.guard.end(SessionEnd::Eof);
            assert_eq!(end_of_held(&h).await, SessionEnd::Eof, "{tag}");
            let wire = h.wire.clone();
            until("the writer is gone", move || wire.dropped()).await;
            // Nothing more is handed off, however much the output would now take.
            h.wire.release(usize::MAX / 2);
            assert_eq!(h.wire.taken().len(), cell.prefix, "{tag}");
            assert!(!h.wire.taken().contains(&b'\n'), "{tag}");
        }
    }
}

#[tokio::test]
async fn a_cancel_before_the_first_byte_suppresses_the_queued_reply_and_retires_once() {
    let mut h = held();
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}),
    )
    .await;
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("p"));
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    reply_and_probe(&mut h, &[padded(&json!("p"), 300), response(&json!(1))], 0).await;
    let wire = h.wire.clone();
    until("the writer is parked at the control line", move || {
        wire.pending() > 0
    })
    .await;
    // The reply of 1 is bound and queued, not one byte of it out: the cancel is accepted (the ping behind it reached
    // rmcp) and not passed on, and only then is the writer released.
    let forwarded = cancel_accepted(&mut h, 1, "accepted").await;
    assert!(
        forwarded.is_empty(),
        "a cancel of a bound reply is never forwarded"
    );
    send(&mut h.input, call(2)).await;
    h.wire.release(usize::MAX / 2);
    let two = next_call(&mut h.rmcp_in).await["id"].clone();
    send(&mut h.rmcp_out, response(&two)).await;
    let wire = h.wire.clone();
    until("both lines", move || wire.lines().len() == 2).await;
    let ids: Vec<Value> = h.wire.lines().iter().map(|l| l["id"].clone()).collect();
    assert_eq!(ids, [json!("p"), json!(2)]);
    assert_eq!(h.guard.ended(), None);
}

/// The opposite order of the queued cancel: the writer is released first and the reply of 1 is handed off whole
/// behind the control line; only then is the cancel sent, and it is a completed-request cancel that changes nothing.
#[tokio::test]
async fn a_cancel_after_a_queued_reply_was_handed_off_whole_is_a_completed_request_cancel() {
    let mut h = held();
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}),
    )
    .await;
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!("p"));
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    reply_and_probe(&mut h, &[padded(&json!("p"), 300), response(&json!(1))], 0).await;
    let wire = h.wire.clone();
    until("the writer is parked at the control line", move || {
        wire.pending() > 0
    })
    .await;
    h.wire.release(usize::MAX / 2);
    let wire = h.wire.clone();
    until("both lines are out whole", move || wire.lines().len() == 2).await;
    let forwarded = cancel_accepted(&mut h, 1, "accepted").await;
    assert!(
        forwarded.is_empty(),
        "a cancel of a completed request is never forwarded"
    );
    send(&mut h.input, call(2)).await;
    let two = next_call(&mut h.rmcp_in).await["id"].clone();
    send(&mut h.rmcp_out, response(&two)).await;
    let wire = h.wire.clone();
    until("call 2's own line", move || wire.lines().len() == 3).await;
    let ids: Vec<Value> = h.wire.lines().iter().map(|l| l["id"].clone()).collect();
    assert_eq!(ids, [json!("p"), json!(1), json!(2)]);
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn a_cancel_after_the_first_byte_is_a_completed_request_cancel() {
    let mut h = held();
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    h.wire.release(3);
    reply_and_probe(&mut h, &[padded(&json!(1), 300)], 0).await;
    let wire = h.wire.clone();
    until("three bytes handed off", move || wire.taken().len() == 3).await;
    // The committed reply is final: the cancel is accepted as a no-op and is not passed to the SDK. It is accepted
    // before the writer is released, so it cannot be the release that makes the line whole.
    let forwarded = cancel_accepted(&mut h, 1, "accepted").await;
    assert!(
        forwarded.is_empty(),
        "a cancel of a committed reply is never forwarded"
    );
    send(&mut h.input, call(2)).await;
    h.wire.release(usize::MAX / 2);
    let two = next_call(&mut h.rmcp_in).await;
    assert_eq!(two["method"], json!("tools/call"));
    send(&mut h.rmcp_out, response(&two["id"])).await;
    let wire = h.wire.clone();
    until("both lines", move || wire.lines().len() == 2).await;
    let lines = h.wire.lines();
    assert_eq!(
        (
            lines[0]["id"].clone(),
            lines[0]["result"]["pad"].as_str().map(str::len)
        ),
        (json!(1), Some(300))
    );
    assert_eq!(lines[1]["id"], json!(2));
}

#[tokio::test]
async fn a_session_end_after_a_committed_first_byte_writes_nothing_more() {
    let mut h = held();
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    h.wire.release(3);
    reply_and_probe(&mut h, &[padded(&json!(1), 300)], 0).await;
    let wire = h.wire.clone();
    until("three bytes handed off", move || wire.taken().len() == 3).await;
    h.guard.end(SessionEnd::Eof);
    assert_eq!(end_of_held(&h).await, SessionEnd::Eof);
    let wire = h.wire.clone();
    until("the writer is gone", move || wire.dropped()).await;
    h.wire.release(usize::MAX / 2);
    assert_eq!(
        h.wire.taken().len(),
        3,
        "only the committed prefix, no completion, no later line"
    );
}

#[tokio::test]
async fn a_reply_no_admission_owns_is_dropped_and_never_bound_to_a_reused_id() {
    let mut h = held();
    h.wire.release(usize::MAX / 2);
    send(&mut h.input, call(1)).await;
    let first = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(first, json!(1));
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    h.guard.handler_ended(&first);
    // The retired request's id has no owner: a late reply for it is dropped, not written. The probe is the second drop.
    let dropped = h.guard.stats().dropped.load(Ordering::Relaxed);
    reply_and_probe(&mut h, &[response(&first)], 1).await;
    assert_eq!(
        h.guard.stats().dropped.load(Ordering::Relaxed),
        dropped + 2,
        "the late reply and the probe"
    );
    assert!(h.wire.taken().is_empty());
    // The id is reusable, and its own reply goes out once, under the Host's id.
    send(&mut h.input, call(1)).await;
    let sdk = next_call(&mut h.rmcp_in).await["id"].clone();
    send(&mut h.rmcp_out, response(&sdk)).await;
    let wire = h.wire.clone();
    until("the reply", move || wire.lines().len() == 1).await;
    assert_eq!(h.wire.lines()[0]["id"], json!(1));
}

#[tokio::test]
async fn an_id_already_outstanding_is_refused_not_admitted() {
    let mut h = host();
    listed(&mut h).await;
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["result"], json!({"content": []}));
    assert_eq!(
        recv(&mut h.output).await["error"]["message"],
        json!("Invalid")
    );
    silent(&mut h.rmcp_in).await;
}

/// Modern id reuse after a cancel, repeated well past any bound: every use travels under an id the SDK has never
/// seen, a stale reply or handler callback of any earlier use (the first and the last included) is never bound to
/// the current one, and the current use's reply keeps the Host's own id. Every cancel is a control message charged to
/// the control window, so the rounds run in successive legal windows on the paused clock: a batch never exceeds the
/// window's message count, each of its cancels was seen at rmcp (so charged) before the window is left, and the
/// window is left only by moving the paused clock past it. No quota is raised or reset (the cap and its negative
/// control are in `control_window_messages_and_bytes`).
#[tokio::test(start_paused = true)]
async fn a_reused_id_after_a_cancel_never_takes_a_stale_reply() {
    // A whole batch of cancels plus the two later ones stays under the cap of one window.
    const BATCH: u32 = WINDOW_MESSAGES - 2;
    let mut h = host();
    listed(&mut h).await;
    let mut seen: Vec<Value> = Vec::new();
    let mut charged = 0u32;
    for round in 0..70 {
        send(&mut h.input, list(1)).await;
        let sdk = next_call(&mut h.rmcp_in).await["id"].clone();
        assert!(
            !seen.contains(&sdk),
            "round {round}: an SDK id is never recycled"
        );
        send(&mut h.input, json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}})).await;
        charged += 1;
        let c = recv(&mut h.rmcp_in).await;
        assert_eq!(
            c["params"]["requestId"], sdk,
            "round {round}: the cancel names the SDK's id"
        );
        h.guard.handler_ended(&sdk);
        seen.push(sdk);
        assert!(charged <= WINDOW_MESSAGES, "round {round}: a legal window");
        if charged == BATCH {
            // The batch's last cancel was read at rmcp, so it is charged; the next window starts only now.
            assert_eq!(h.guard.ended(), None, "round {round}");
            sleep(WINDOW + Duration::from_millis(1)).await;
            charged = 0;
        }
    }
    // The current use, then the stale replies of the first and the last earlier use arrive before its own reply.
    send(&mut h.input, list(1)).await;
    let current = next_call(&mut h.rmcp_in).await["id"].clone();
    assert!(!seen.contains(&current));
    let dropped = h.guard.stats().dropped.load(Ordering::Relaxed);
    send(&mut h.rmcp_out, response(&seen[0])).await;
    send(&mut h.rmcp_out, response(&seen[69])).await;
    let guard = h.guard.clone();
    until("both stale replies read", move || {
        guard.stats().dropped.load(Ordering::Relaxed) == dropped + 2
    })
    .await;
    silent(&mut h.output).await;
    // A delayed handler callback of an earlier use enters nothing and retires nothing.
    assert!(h.guard.handler_began(&seen[0]).is_none());
    h.guard.handler_ended(&seen[0]);
    send(&mut h.rmcp_out, response(&current)).await;
    let line = recv(&mut h.output).await;
    assert_eq!(
        (line["id"].clone(), line["result"].clone()),
        (json!(1), json!({"content": []}))
    );
    silent(&mut h.output).await;
    // The next use waits behind a second admission; every earlier use's callback, repeated, frees nothing of it.
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
    let last = next_call(&mut h.rmcp_in).await["id"].clone();
    assert!(!seen.contains(&last) && last != current);
    send(&mut h.input, cancel(1)).await;
    charged += 1;
    assert!(charged <= WINDOW_MESSAGES);
    let c = recv(&mut h.rmcp_in).await;
    assert_eq!(c["params"]["requestId"], last);
    for stale in seen.iter().chain([&current]) {
        h.guard.handler_ended(stale);
    }
    silent(&mut h.rmcp_in).await;
    h.guard.handler_ended(&last);
    let two = next_call(&mut h.rmcp_in).await["id"].clone();
    send(&mut h.rmcp_out, response(&two)).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(2));
    assert_eq!(h.guard.ended(), None);
}

/// RR1-F2. After an unanswered retirement the Host reuses its id: the old SDK id of the earlier use is a completion
/// the current use does not own. Repeated, it leaves the current use's handler half untouched (its cancel does not free
/// the slot, so the next admission stays blocked) and the current use's own SDK completion ends it exactly once (a
/// repeat of that completion does not touch the next use either). A Host id is never a completion.
#[tokio::test]
async fn a_completion_under_an_old_sdk_id_after_host_id_reuse_ends_nothing_of_the_current_use() {
    let mut h = host();
    listed(&mut h).await;
    send(&mut h.input, list(1)).await;
    let old = recv(&mut h.rmcp_in).await["id"].clone();
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    h.guard.handler_ended(&old);
    // The same Host id again, with another request queued behind it.
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
    let current = next_call(&mut h.rmcp_in).await["id"].clone();
    assert_ne!(current, old);
    // The old id, and the Host's id as such, complete nothing of the current use.
    h.guard.handler_ended(&old);
    h.guard.handler_ended(&json!(1));
    send(&mut h.input, cancel(1)).await;
    let c = recv(&mut h.rmcp_in).await;
    assert_eq!(c["params"]["requestId"], current);
    h.guard.handler_ended(&old);
    silent(&mut h.rmcp_in).await;
    // Its own SDK id ends it, and call 2 starts once.
    h.guard.handler_ended(&current);
    let two = next_call(&mut h.rmcp_in).await["id"].clone();
    assert!(two != old && two != current);
    // A repeat of the finished use's completion does not end the use that now holds the slot.
    h.guard.handler_ended(&current);
    h.guard.handler_ended(&old);
    send(&mut h.input, list(3)).await;
    send(&mut h.input, cancel(2)).await;
    let c = recv(&mut h.rmcp_in).await;
    assert_eq!(c["params"]["requestId"], two);
    silent(&mut h.rmcp_in).await;
    h.guard.handler_ended(&two);
    assert_eq!(
        next_call(&mut h.rmcp_in).await["method"],
        json!("tools/list")
    );
}

/// A control request that reuses an id a retired work request carried gets an id of its own: the stale work reply
/// can never be taken for the control reply, and the control reply reaches the Host under its own id.
#[tokio::test]
async fn a_control_id_that_a_stale_work_reply_could_carry_is_refused() {
    let mut h = host();
    send(&mut h.input, call(1)).await;
    let first = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(first, json!(1));
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    h.guard.handler_ended(&first);
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
    )
    .await;
    let ping = recv(&mut h.rmcp_in).await;
    assert_eq!(ping["method"], json!("ping"));
    let sdk = ping["id"].clone();
    assert_ne!(
        sdk,
        json!(1),
        "the control request does not reuse the retired id"
    );
    let dropped = h.guard.stats().dropped.load(Ordering::Relaxed);
    send(&mut h.rmcp_out, response(&json!(1))).await;
    send(&mut h.rmcp_out, response(&json!("probe"))).await;
    let guard = h.guard.clone();
    until("stale reply and probe read", move || {
        guard.stats().dropped.load(Ordering::Relaxed) == dropped + 2
    })
    .await;
    silent(&mut h.output).await;
    send(
        &mut h.rmcp_out,
        json!({"jsonrpc": "2.0", "id": sdk, "result": {}}),
    )
    .await;
    let reply = recv(&mut h.output).await;
    assert_eq!(
        (reply["id"].clone(), reply["result"].clone()),
        (json!(1), json!({}))
    );
}

/// The id the SDK actually received for the next work request, after its line was read.
fn gw(n: u64) -> Value {
    json!(format!("codemode-gw-{n}"))
}

fn list_id(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"})
}

fn call_id(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "synth__echo"}})
}

fn is_guard_id(id: &Value) -> bool {
    id.as_str().is_some_and(|s| s.starts_with("codemode-gw-"))
}

/// A Host id inside the guard's own namespace is an ordinary Host id: admitted, never refused. It always travels under
/// a fresh SDK id that is neither the Host's text nor one used before, in the raw mode before any unanswered
/// retirement and after it, and its reply reaches the Host under the id the Host chose.
#[tokio::test]
async fn a_host_id_in_the_guards_namespace_is_remapped_and_answered_under_its_own_id() {
    let mut h = host();
    let mut used: Vec<Value> = Vec::new();
    // Raw mode (no retirement yet): the namespace id is still remapped, a plain id still is not.
    send(&mut h.input, call_id(&gw(7))).await;
    let first = next_call(&mut h.rmcp_in).await["id"].clone();
    assert!(is_guard_id(&first) && first != gw(7), "{first}");
    send(&mut h.rmcp_out, response(&first)).await;
    assert_eq!(recv(&mut h.output).await["id"], gw(7));
    used.push(first);
    send(&mut h.input, call(5)).await;
    let five = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(five, json!(5), "a plain id is untouched");
    // One unanswered retirement switches to internal ids for everything.
    send(&mut h.input, cancel(5)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(5));
    h.guard.handler_ended(&five);
    for round in 0..3u64 {
        let id = if round == 1 { json!(6) } else { gw(round + 1) };
        send(&mut h.input, call_id(&id)).await;
        let sdk = next_call(&mut h.rmcp_in).await["id"].clone();
        assert!(is_guard_id(&sdk) && sdk != id, "round {round}: {sdk}");
        assert!(!used.contains(&sdk), "round {round}: no serial is reused");
        send(&mut h.rmcp_out, response(&sdk)).await;
        let line = recv(&mut h.output).await;
        assert_eq!(line["id"], id, "round {round}: the Host's own id");
        used.push(sdk);
    }
}

/// A Host id that equals the SDK id another request travels under is a different request: it is admitted (queued or
/// active), never refused as a duplicate, and neither the stale reply of the earlier use of that text nor the
/// cancel of the other request is ever taken for it.
#[tokio::test]
async fn a_host_id_equal_to_an_outstanding_sdk_id_is_admitted_and_never_confused() {
    let mut h = host();
    listed(&mut h).await;
    // The first namespace admission travels as "codemode-gw-1".
    send(&mut h.input, list_id(&gw(20))).await;
    let active = next_call(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(active, gw(1));
    // Queued behind it: a Host id equal to the active request's SDK id, and another plain id.
    send(&mut h.input, list_id(&active)).await;
    send(&mut h.input, list(3)).await;
    silent(&mut h.rmcp_in).await;
    // The Host cancels the active one by the Host's id: the SDK is told the id it knows.
    send(&mut h.input, json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "codemode-gw-20"}})).await;
    let c = recv(&mut h.rmcp_in).await;
    assert_eq!(c["params"]["requestId"], active);
    h.guard.handler_ended(&active);
    // The queued request whose Host id looks like an SDK id now runs under its own fresh id.
    let second = next_call(&mut h.rmcp_in).await["id"].clone();
    assert!(is_guard_id(&second) && second != active, "{second}");
    // A stale reply under the old SDK id is dropped; the request's own reply is restored to the Host's text.
    let dropped = h.guard.stats().dropped.load(Ordering::Relaxed);
    reply_and_probe_plain(&mut h, &[response(&active)]).await;
    assert_eq!(h.guard.stats().dropped.load(Ordering::Relaxed), dropped + 2);
    silent(&mut h.output).await;
    send(&mut h.rmcp_out, response(&second)).await;
    let line = recv(&mut h.output).await;
    assert_eq!(
        line["id"], active,
        "the Host's id is the one the Host sent, whatever the SDK saw"
    );
    h.guard.handler_ended(&second);
    let third = next_call(&mut h.rmcp_in).await["id"].clone();
    assert!(!is_guard_id(&third) || (third != active && third != second));
    send(&mut h.rmcp_out, response(&third)).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(3));
}

/// As [reply_and_probe] over the plain Host rig: the probe is dropped as a reply nothing owns, which proves every
/// reply before it was read and bound.
async fn reply_and_probe_plain(h: &mut Host, replies: &[Value]) {
    let before = h.guard.stats().dropped.load(Ordering::Relaxed);
    for reply in replies {
        send(&mut h.rmcp_out, reply.clone()).await;
    }
    send(&mut h.rmcp_out, response(&json!("probe"))).await;
    let guard = h.guard.clone();
    until("the probe was read", move || {
        guard.stats().dropped.load(Ordering::Relaxed) > before
    })
    .await;
}

/// A control request whose Host id is in the guard's namespace is admitted and remapped like a work request: the SDK
/// sees an id of its own, a stale reply under the text the Host chose is never its reply, and the answer reaches the
/// Host under the Host's id.
#[tokio::test]
async fn a_control_id_in_the_guards_namespace_is_remapped_and_answered_under_its_own_id() {
    let mut h = host();
    // Use up codemode-gw-1 on a work request first, so the Host's control id collides with a used SDK id.
    send(&mut h.input, call_id(&gw(30))).await;
    let work = next_call(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(work, gw(1));
    send(&mut h.rmcp_out, response(&work)).await;
    assert_eq!(recv(&mut h.output).await["id"], gw(30));
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": gw(1), "method": "ping"}),
    )
    .await;
    let ping = recv(&mut h.rmcp_in).await;
    assert_eq!(ping["method"], json!("ping"));
    let sdk = ping["id"].clone();
    assert!(is_guard_id(&sdk) && sdk != work, "{sdk}");
    let dropped = h.guard.stats().dropped.load(Ordering::Relaxed);
    reply_and_probe_plain(
        &mut h,
        &[json!({"jsonrpc": "2.0", "id": gw(1), "result": {}})],
    )
    .await;
    assert_eq!(
        h.guard.stats().dropped.load(Ordering::Relaxed),
        dropped + 2,
        "a reply under the Host's text is nobody's"
    );
    silent(&mut h.output).await;
    send(
        &mut h.rmcp_out,
        json!({"jsonrpc": "2.0", "id": sdk, "result": {}}),
    )
    .await;
    let reply = recv(&mut h.output).await;
    assert_eq!(
        (reply["id"].clone(), reply["result"].clone()),
        (gw(1), json!({}))
    );
}

/// A reply already handed off but not flushed keeps its admission unsettled: the next request is not started while
/// the flush is parked, a cancel of the delivered reply is a completed-request cancel that goes nowhere, and the
/// flush's completion is what settles the slot.
#[tokio::test]
async fn a_pending_flush_keeps_the_slot_unsettled_until_the_flush_completes() {
    let mut h = held();
    listed_held(&mut h).await;
    h.wire.release(usize::MAX / 2);
    h.wire.set_flush(Flush::Pending);
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
    let first = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(first, json!(1));
    send(&mut h.rmcp_out, response(&first)).await;
    let wire = h.wire.clone();
    until(
        "the whole line was handed off and its flush polled",
        move || wire.lines().len() == 1 && wire.flush_polls() >= 1,
    )
    .await;
    h.guard.handler_ended(&first);
    silent(&mut h.rmcp_in).await;
    send(&mut h.input, cancel(1)).await;
    silent(&mut h.rmcp_in).await;
    h.wire.set_flush(Flush::Ready);
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(2));
    assert_eq!(h.wire.lines().len(), 1, "nothing was written twice");
}

/// A failed flush of handed-off bytes ends the session as a blocked write: the bytes stay, nothing follows, and the
/// next request is never started.
#[tokio::test]
async fn a_failed_flush_ends_the_session_as_a_blocked_write() {
    let mut h = held();
    listed_held(&mut h).await;
    h.wire.release(usize::MAX / 2);
    h.wire.set_flush(Flush::Fail);
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(end_of_held(&h).await, SessionEnd::WriteBlocked);
    let wire = h.wire.clone();
    until("the writer is gone", move || wire.dropped()).await;
    assert_eq!(h.wire.lines().len(), 1, "the handed-off line stays");
    // The bare guard only publishes the end reason; the dispatcher parked on its select looks at it again at its next
    // wake. The normal teardown that follows is the Host's input closing, which is what shows rmcp its end of input
    // (the dropped output adapter above is not that observation): call 2 was never started.
    drop(h.input);
    let mut rest = String::new();
    timeout(Duration::from_secs(3), h.rmcp_in.read_line(&mut rest))
        .await
        .expect("rmcp sees the end in time")
        .unwrap();
    assert!(rest.is_empty(), "no further request reached rmcp: {rest}");
}

/// A flush that never completes is bounded: at the write deadline the session ends as a blocked write, whatever was
/// handed off stays and no later line goes out. Virtual time, driven only by the runtime's own idle advance.
#[tokio::test(start_paused = true)]
async fn a_flush_that_never_completes_ends_the_session_at_the_write_deadline() {
    let mut h = held();
    h.wire.release(usize::MAX / 2);
    h.wire.set_flush(Flush::Pending);
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    send(&mut h.rmcp_out, response(&json!(1))).await;
    let wire = h.wire.clone();
    until("the flush was reached", move || wire.flush_polls() >= 1).await;
    let ended = timeout(WRITE_DEADLINE + Duration::from_secs(2), h.guard.wait_end())
        .await
        .expect("the write deadline ends the session");
    assert_eq!(ended, SessionEnd::WriteBlocked);
    assert_eq!(h.wire.lines().len(), 1);
}

/// A late SDK rejection of a cancelled request, in both orders of the reply and the handler's end: the slot retires
/// once, the late reply is never written, and the next admission is not held.
#[tokio::test]
async fn a_late_sdk_rejection_of_a_cancelled_request_retires_once_in_both_orders() {
    for order in ["reply_first", "handler_first"] {
        let mut h = host();
        send(&mut h.input, call(1)).await;
        let first = recv(&mut h.rmcp_in).await["id"].clone();
        assert_eq!(first, json!(1), "{order}");
        send(&mut h.input, cancel(1)).await;
        assert_eq!(recv(&mut h.rmcp_in).await, cancel(1), "{order}");
        let rejection =
            json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": "rejected"}});
        let dropped = h.guard.stats().dropped.load(Ordering::Relaxed);
        if order == "reply_first" {
            send(&mut h.rmcp_out, rejection.clone()).await;
            let guard = h.guard.clone();
            until("the rejection was bound and dropped", move || {
                guard.stats().dropped.load(Ordering::Relaxed) == dropped + 1
            })
            .await;
        } else {
            h.guard.handler_ended(&first);
        }
        send(&mut h.input, call(2)).await;
        let two = next_call(&mut h.rmcp_in).await["id"].clone();
        if order == "handler_first" {
            send(&mut h.rmcp_out, rejection).await;
            let guard = h.guard.clone();
            until("the late rejection was dropped", move || {
                guard.stats().dropped.load(Ordering::Relaxed) == dropped + 1
            })
            .await;
        }
        silent(&mut h.output).await;
        send(&mut h.rmcp_out, response(&two)).await;
        assert_eq!(recv(&mut h.output).await["id"], json!(2), "{order}");
    }
}

/// A cancelled request is held until its handler or the SDK's own reply ends it: no elapsed time retires it, so a
/// waiting request is refused (Busy) rather than admitted under an unresolved obligation, and the handler's end
/// then frees the slot for the next admission.
#[tokio::test(start_paused = true)]
async fn a_cancelled_request_is_held_until_its_handler_or_the_sdk_reply_ends_it() {
    let mut h = host();
    listed(&mut h).await;
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
    let first = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(first, json!(1));
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    sleep(WAIT_LIMIT + Duration::from_secs(10)).await;
    let busy = recv(&mut h.output).await;
    assert_eq!(
        (busy["id"].clone(), busy["error"]["message"].clone()),
        (json!(2), json!("Busy"))
    );
    send(&mut h.input, list(3)).await;
    sleep(WAIT_LIMIT + Duration::from_secs(1)).await;
    let busy = recv(&mut h.output).await;
    assert_eq!(
        (busy["id"].clone(), busy["error"]["message"].clone()),
        (json!(3), json!("Busy"))
    );
    silent(&mut h.rmcp_in).await;
    h.guard.handler_ended(&first);
    send(&mut h.input, list(4)).await;
    assert_eq!(
        next_call(&mut h.rmcp_in).await["method"],
        json!("tools/list")
    );
}

/// The entry ticket of a request cancelled before its handler began is revoked: the delayed callback gets no
/// admission, does no work and, when it ends, frees exactly its own slot; a callback of an earlier admission can
/// neither enter nor retire a later one.
#[tokio::test]
async fn an_orphan_handler_callback_cannot_enter_retire_or_attach_to_a_later_admission() {
    let mut h = host();
    listed(&mut h).await;
    send(&mut h.input, list(1)).await;
    send(&mut h.input, list(2)).await;
    let first = recv(&mut h.rmcp_in).await["id"].clone();
    assert_eq!(first, json!(1));
    send(&mut h.input, cancel(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await, cancel(1));
    // Cancelled before entry: the delayed callback is refused, yet it is the obligation that ends the slot.
    assert!(h.guard.handler_began(&first).is_none());
    silent(&mut h.rmcp_in).await;
    h.guard.handler_ended(&first);
    let two = next_call(&mut h.rmcp_in).await["id"].clone();
    // The earlier admission's callback arrives again, late: no entry, no retirement of the later slot.
    assert!(h.guard.handler_began(&first).is_none());
    h.guard.handler_ended(&first);
    send(&mut h.input, list(3)).await;
    silent(&mut h.rmcp_in).await;
    // The later admission's own handler enters, keeps its slot to its end, and the Host id comes back with its ticket.
    let (_, host_id) = h
        .guard
        .handler_began(&two)
        .expect("the later admission's own handler");
    assert_eq!(host_id, json!(2));
    send(&mut h.rmcp_out, response(&two)).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(2));
    silent(&mut h.rmcp_in).await;
    h.guard.handler_ended(&two);
    assert_eq!(
        next_call(&mut h.rmcp_in).await["method"],
        json!("tools/list")
    );
}

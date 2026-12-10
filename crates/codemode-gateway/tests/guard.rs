//! AC-5 guard rows: framing, the Host message-class table, admission, cancellation, the control window, output
//! capacity and the synth-side classes. In-process over Tokio in-memory pipes; the test plays Host, rmcp and synth.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codemode_gateway::guard::{
    BusyAnswer, HostGuard, InvalidAnswer, LINE_CAP, OUTPUT_QUEUE, OUTSIDE_QUEUE, RESPONSE_CAP,
    SessionEnd, SynthClose, SynthState, Violation, WAITING_SLOTS, spawn_synth_guard,
};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, duplex,
};
use tokio::time::{Instant, sleep, timeout};

const BIG: usize = 4 * 1024 * 1024;

fn busy() -> BusyAnswer {
    Arc::new(|id: &Value, _method: &str| {
        serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "Busy"}}),
        )
        .unwrap()
    })
}

fn invalid() -> InvalidAnswer {
    Arc::new(|id: &Value, _message: &Value| {
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "invalid arguments"}}))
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
    let g = HostGuard::spawn(guard_in, guard_out, busy(), invalid());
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
        send(&mut h.input, m.clone()).await;
        assert_eq!(recv(&mut h.rmcp_in).await, m, "{method} is passed to rmcp");
    }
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
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"}),
    )
    .await;
    assert_eq!(recv(&mut h.rmcp_in).await["method"], json!("tools/list"));
    silent(&mut h.rmcp_in).await;
    let stats = h.guard.stats();
    assert_eq!(stats.method_not_found.load(Ordering::Relaxed), 5);
    assert_eq!(stats.dropped.load(Ordering::Relaxed), 2);
    assert_eq!(h.guard.ended(), None);
}

#[tokio::test]
async fn malformed_tools_call_is_answered_by_the_guard() {
    let mut h = host();
    // An active request holds the only slot; the guard still answers malformed calls at once.
    send(&mut h.input, call(1)).await;
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(1));
    let rows = [
        json!({"name": "echo", "arguments": "SECRET-INPUT"}),
        json!({"name": "nope", "arguments": "SECRET-INPUT"}),
        json!({"name": "echo", "arguments": null}),
        json!({"name": "echo", "arguments": [1, 2]}),
        json!({"name": "echo", "arguments": 7}),
        json!({"name": 5, "arguments": {}}),
        json!("SECRET-INPUT"),
    ];
    for (i, params) in rows.iter().enumerate() {
        let id = 10 + i as u64;
        send(
            &mut h.input,
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
        )
        .await;
        let answer = recv(&mut h.output).await;
        assert_eq!(
            answer,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "invalid arguments"}}),
            "row {i}"
        );
    }
    // No params at all is malformed too; an object or absent arguments is not.
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 30, "method": "tools/call"}),
    )
    .await;
    assert_eq!(recv(&mut h.output).await["error"]["code"], json!(-32602));
    silent(&mut h.rmcp_in).await;
    assert_eq!(
        h.guard.stats().invalid_calls.load(Ordering::Relaxed),
        rows.len() as u64 + 1
    );
    assert_eq!(h.guard.stats().peak_waiting.load(Ordering::Relaxed), 0);
    send(
        &mut h.input,
        json!({"jsonrpc": "2.0", "id": 31, "method": "tools/call", "params": {"name": "echo", "arguments": {"a": 1}}}),
    )
    .await;
    send(&mut h.rmcp_out, response(&json!(1))).await;
    assert_eq!(recv(&mut h.output).await["id"], json!(1));
    assert_eq!(recv(&mut h.rmcp_in).await["id"], json!(31));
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
async fn host_line_cap_boundary_and_byte_count() {
    let mut h = host();
    let mut line = padded_call(1, LINE_CAP);
    line.push(b'\n');
    let (r, w) = (&mut h.rmcp_in, &mut h.input);
    let (_, got) = tokio::join!(async { w.write_all(&line).await.unwrap() }, recv(r));
    assert_eq!(got["id"], json!(1), "a line of exactly the cap passes");
    assert_eq!(
        h.guard.stats().received_bytes.load(Ordering::Relaxed),
        line.len() as u64
    );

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
    silent(&mut h.output).await;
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
    let (synth_out, guard_from) = duplex(BIG);
    let (guard_to, synth_in) = duplex(BIG);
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
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    send(&mut s.rmcp_out, list.clone()).await;
    assert_eq!(recv(&mut s.synth_in).await, list);
    send(&mut s.synth_out, response(&json!(1))).await;
    assert_eq!(recv(&mut s.rmcp_in).await["id"], json!(1));
    // A second reply to the same id and an unknown id are late: discarded and counted.
    send(&mut s.synth_out, response(&json!(1))).await;
    send(&mut s.synth_out, response(&json!("x"))).await;
    silent(&mut s.rmcp_in).await;
    assert_eq!(s.state.late.load(Ordering::Relaxed), 2);

    send(&mut s.rmcp_out, call(2)).await;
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
    let receive = s.state.begin_request();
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
    s.state.end_request();

    let mut s = synth();
    let receive = s.state.begin_request();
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
    let receive = s.state.begin_request();
    let base = log_note(0).to_string().len();
    let mut filler = serde_json::to_vec(&log_note(LINE_CAP - base)).unwrap();
    assert_eq!(filler.len(), LINE_CAP);
    filler.push(b'\n');
    s.synth_out.write_all(&filler).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert!(receive.over_cap(), "the filler was admitted in the request");
    s.state.end_request();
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

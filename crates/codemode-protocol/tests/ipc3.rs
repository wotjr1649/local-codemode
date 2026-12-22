//! IPC 3 (long-parallel-runs spec S2, S7): runs of one Worker, seen from the core and from the Worker.

use codemode_protocol::limits::{
    MAX_ERROR_MESSAGE, MAX_OPEN_CALLS, MAX_TOOL_CALLS, MAX_WORKER_OUTPUT, RUN_END_RESERVE,
    RUNS_PER_WORKER, TIMEOUT_SECONDS,
};
use codemode_protocol::{
    CallOutcome, CallState, CancelReason, Cleanup, Envelope, ErrorBody, ErrorCode, HostInput,
    HostRuns, Json, Limit, LimitKind, Message, Output, Payload, Profile, RunId, RunStatus, Side,
    Stage, WireError, WorkerRuns, decode, encode, parse,
};

fn id(n: u8) -> RunId {
    RunId::from_bytes([n; 16])
}

const WORKER: u8 = 0xAA;

fn from_worker(run: u8, seq: u32, message: Message) -> Vec<u8> {
    let envelope = Envelope {
        run_id: id(run),
        seq,
        message,
    };
    encode(&envelope, Side::Worker).unwrap()
}

fn from_host(run: u8, seq: u32, message: Message) -> Vec<u8> {
    let envelope = Envelope {
        run_id: id(run),
        seq,
        message,
    };
    encode(&envelope, Side::Host).unwrap()
}

fn hello() -> Message {
    Message::Hello {
        worker_build_id: "w".into(),
    }
}

fn js() -> Payload {
    Payload::Javascript {
        code: "1".into(),
        input: Json::Null,
    }
}

fn start_message() -> Message {
    Message::Start {
        profile: codemode_protocol::ProfileId::P0,
        payload: js(),
    }
}

fn call(call_id: u32) -> Message {
    Message::ToolCall {
        call_id,
        server_id: "srv".into(),
        tool_id: "read".into(),
        arguments: Json::Object(vec![]),
    }
}

fn response() -> CallOutcome {
    CallOutcome::Response(parse(br#"{"content":[]}"#).unwrap())
}

fn result() -> Message {
    Message::Result {
        output: Output {
            value: Json::Null,
            content: vec![],
        },
    }
}

fn closed() -> Message {
    Message::Closed { reusable: true }
}

fn error(code: ErrorCode) -> Message {
    Message::Error(ErrorBody {
        code,
        stage: Stage::Running,
        message: "x".into(),
        limit: None,
    })
}

/// A Worker past Hello with the given runs started.
fn host(runs: &[u8]) -> HostRuns {
    let mut h = HostRuns::new(id(WORKER));
    h.receive(&from_worker(WORKER, 0, hello())).unwrap();
    for &run in runs {
        h.start(id(run), Profile::P0, js()).unwrap();
    }
    h
}

fn refused(h: &mut HostRuns, frame: Vec<u8>) -> (Option<RunId>, WireError) {
    let violation = h.receive(&frame).unwrap_err();
    (violation.run, violation.error)
}

#[test]
fn the_numbers_of_s2_s4_and_s6() {
    assert_eq!((MAX_OPEN_CALLS, MAX_TOOL_CALLS), (8, 128));
    assert_eq!(TIMEOUT_SECONDS, 1..=3600);
    assert_eq!(LimitKind::from_name("cpu_time"), Some(LimitKind::CpuTime));
}

#[test]
fn hello_names_the_worker_and_no_run() {
    let bytes = from_worker(WORKER, 0, hello());
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(
        text.contains(r#""worker_id":"aaaa"#) && !text.contains("run_id"),
        "{text}"
    );
    // Each key belongs to one kind only.
    for bad in [
        text.replace("worker_id", "run_id"),
        String::from_utf8(from_worker(1, 0, closed()))
            .unwrap()
            .replace("run_id", "worker_id"),
    ] {
        assert!(decode(bad.as_bytes(), Side::Worker).is_err(), "{bad}");
    }
    let mut h = HostRuns::new(id(WORKER));
    assert!(
        h.start(id(1), Profile::P0, js()).is_err(),
        "start before Hello"
    );
    assert!(
        h.receive(&from_worker(1, 0, hello())).is_err(),
        "other Worker"
    );
    let mut h = HostRuns::new(id(WORKER));
    assert!(
        h.receive(&from_worker(WORKER, 1, hello())).is_err(),
        "seq 0"
    );
    let mut h = host(&[]);
    assert!(h.receive(&bytes).is_err(), "a second Hello");
}

#[test]
fn closed_is_a_worker_message_with_one_field() {
    let bytes = from_worker(1, 0, closed());
    assert_eq!(decode(&bytes, Side::Worker).unwrap().message, closed());
    assert!(decode(&bytes, Side::Host).is_err());
}

#[test]
fn seq_is_strict_inside_a_run_and_free_between_runs() {
    let mut h = host(&[1, 2]);
    h.receive(&from_worker(2, 0, call(0))).unwrap();
    h.receive(&from_worker(1, 0, call(0))).unwrap();
    h.receive(&from_worker(1, 1, call(1))).unwrap();
    assert_eq!(
        refused(&mut h, from_worker(2, 2, call(1))),
        (Some(id(2)), WireError::Order("seq"))
    );
}

#[test]
fn a_run_is_completed_by_its_result_and_its_closed() {
    for cleanup in [Cleanup::Verified, Cleanup::Deferred] {
        let mut h = host(&[1]);
        h.receive(&from_worker(1, 0, result())).unwrap();
        assert_eq!(h.session(&id(1)).unwrap().closed(), None);
        h.receive(&from_worker(1, 1, closed())).unwrap();
        assert_eq!(h.session(&id(1)).unwrap().closed(), Some(true));
        let done = h.answer(&id(1)).unwrap().finish(cleanup);
        assert_eq!(done.status, RunStatus::Completed, "{cleanup:?}");
    }
    let mut h = host(&[1]);
    h.receive(&from_worker(1, 0, result())).unwrap();
    let cut = h.answer(&id(1)).unwrap().finish(Cleanup::Verified);
    assert_eq!(cut.status, RunStatus::Failed);
    assert_eq!(cut.error.map(|e| e.code), Some(ErrorCode::WorkerTerminated));
    assert_eq!(cut.output, None);
}

#[test]
fn only_closed_follows_the_result_and_nothing_follows_closed() {
    for second in [result(), error(ErrorCode::RuntimeError), call(0)] {
        let mut h = host(&[1]);
        h.receive(&from_worker(1, 0, result())).unwrap();
        assert!(h.receive(&from_worker(1, 1, second)).is_err());
    }
    for late in [result(), closed(), call(0)] {
        let mut h = host(&[1]);
        h.receive(&from_worker(1, 0, result())).unwrap();
        h.receive(&from_worker(1, 1, closed())).unwrap();
        assert!(h.receive(&from_worker(1, 2, late)).is_err());
    }
}

#[test]
fn unknown_runs_and_used_ids_are_refused() {
    let mut h = host(&[1]);
    assert_eq!(
        refused(&mut h, from_worker(9, 0, call(0))),
        (None, WireError::Order("unknown run"))
    );
    let mut h = host(&[1]);
    h.receive(&from_worker(1, 0, closed())).unwrap();
    h.answer(&id(1)).unwrap();
    assert_eq!(
        refused(&mut h, from_worker(1, 1, closed())),
        (Some(id(1)), WireError::Order("frame after Closed"))
    );
    assert!(h.start(id(1), Profile::P0, js()).is_err(), "a run ID again");
}

#[test]
fn a_ninth_open_run_is_refused() {
    let mut h = host(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(h.open(), RUNS_PER_WORKER);
    assert!(h.start(id(9), Profile::P0, js()).is_err());
    // A run answered without Closed still holds its thread in the Worker.
    h.answer(&id(1)).unwrap();
    assert!(h.start(id(9), Profile::P0, js()).is_err());
    h.receive(&from_worker(1, 0, closed())).unwrap();
    h.start(id(9), Profile::P0, js()).unwrap();
}

#[test]
fn eight_calls_are_open_at_once_and_finish_in_any_order() {
    let mut h = host(&[1]);
    for n in 0..8 {
        h.receive(&from_worker(1, n, call(n))).unwrap();
        h.session(&id(1)).unwrap().mark_dispatched(n).unwrap();
    }
    for n in [7, 0, 3] {
        assert!(
            h.session(&id(1))
                .unwrap()
                .tool_result(n, response())
                .unwrap()
                .is_some()
        );
    }
    for n in 8..11 {
        h.receive(&from_worker(1, n, call(n))).unwrap();
    }
    assert_eq!(
        refused(&mut h, from_worker(1, 11, call(11))),
        (Some(id(1)), WireError::Order("open calls"))
    );
}

#[test]
fn a_repeated_or_skipped_call_id_is_refused() {
    for bad in [0, 2] {
        let mut h = host(&[1]);
        h.receive(&from_worker(1, 0, call(0))).unwrap();
        assert!(h.receive(&from_worker(1, 1, call(bad))).is_err(), "{bad}");
    }
}

#[test]
fn the_129th_call_passes_the_tool_call_limit() {
    let mut h = host(&[1]);
    for n in 0..MAX_TOOL_CALLS {
        h.receive(&from_worker(1, n, call(n))).unwrap();
        h.session(&id(1))
            .unwrap()
            .tool_result(n, response())
            .unwrap();
    }
    assert_eq!(
        refused(&mut h, from_worker(1, 128, call(128))).1,
        WireError::Limit("tool calls")
    );
    let done = h.answer(&id(1)).unwrap().finish(Cleanup::Deferred);
    let limit = done.error.and_then(|e| e.limit);
    assert_eq!(
        limit,
        Some(Limit {
            kind: LimitKind::ToolCalls,
            observed: 129
        })
    );
}

#[test]
fn worker_output_is_counted_per_run() {
    let big = |run: u8, seq: u32| {
        from_worker(
            run,
            seq,
            Message::ToolCall {
                call_id: seq,
                server_id: "srv".into(),
                tool_id: "read".into(),
                arguments: Json::Object(vec![("a".into(), Json::String("x".repeat(600 * 1024)))]),
            },
        )
    };
    let mut h = host(&[1, 2]);
    h.receive(&big(1, 0)).unwrap();
    // The other run has its own count.
    h.receive(&big(2, 0)).unwrap();
    assert_eq!(refused(&mut h, big(1, 1)).1, WireError::Limit("run output"));
    let done = h.answer(&id(1)).unwrap().finish(Cleanup::Deferred);
    let limit = done.error.and_then(|e| e.limit).unwrap();
    assert_eq!(limit.kind, LimitKind::WorkerStdoutBytes);
    assert!(limit.observed > MAX_WORKER_OUTPUT);
}

#[test]
fn cancel_crosses_frames_and_allows_one_late_closed() {
    let mut h = host(&[1, 2]);
    h.receive(&from_worker(1, 0, call(0))).unwrap();
    h.session(&id(1)).unwrap().mark_dispatched(0).unwrap();
    h.session(&id(1))
        .unwrap()
        .cancel(CancelReason::User)
        .unwrap();
    // The answer is given before the Worker has closed the run: the frames that crossed still count.
    let done = h.answer(&id(1)).unwrap().finish(Cleanup::Deferred);
    assert_eq!(done.status, RunStatus::Cancelled);
    assert_eq!(done.calls[0].state, CallState::CancelRequested);
    h.receive(&from_worker(1, 1, call(1))).unwrap();
    h.receive(&from_worker(1, 2, result())).unwrap();
    h.receive(&from_worker(1, 3, closed())).unwrap();
    assert!(h.receive(&from_worker(1, 4, closed())).is_err());
    // The other run is untouched.
    let mut h = host(&[2]);
    h.receive(&from_worker(2, 0, result())).unwrap();
}

#[test]
fn a_script_that_did_not_react_sends_one_late_closed() {
    let mut h = host(&[1]);
    h.receive(&from_worker(1, 0, error(ErrorCode::ResourceLimitExceeded)))
        .unwrap();
    h.answer(&id(1)).unwrap();
    h.receive(&from_worker(1, 1, closed())).unwrap();
    assert!(h.receive(&from_worker(1, 2, closed())).is_err());
}

#[test]
fn an_error_with_calls_open_leaves_them_unknown() {
    let mut h = host(&[1]);
    h.receive(&from_worker(1, 0, call(0))).unwrap();
    h.session(&id(1)).unwrap().mark_dispatched(0).unwrap();
    h.receive(&from_worker(1, 1, error(ErrorCode::ResourceLimitExceeded)))
        .unwrap();
    h.receive(&from_worker(1, 2, closed())).unwrap();
    let done = h.answer(&id(1)).unwrap().finish(Cleanup::Deferred);
    assert_eq!(done.calls[0].state, CallState::OutcomeUnknown);
}

fn started(runs: &[u8]) -> WorkerRuns {
    let mut w = WorkerRuns::default();
    for &run in runs {
        let input = w.receive(&from_host(run, 0, start_message())).unwrap();
        assert!(matches!(input, HostInput::Start { .. }));
    }
    w
}

fn result_frame(seq: u32) -> Message {
    Message::ToolResult {
        call_id: seq,
        outcome: response(),
    }
}

#[test]
fn the_worker_opens_a_run_once_and_eight_at_most() {
    let mut w = started(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(
        w.receive(&from_host(9, 0, start_message())).is_err(),
        "ninth"
    );
    w.send(&id(1), closed()).unwrap();
    assert!(
        w.receive(&from_host(1, 0, start_message())).is_err(),
        "again"
    );
    w.receive(&from_host(9, 0, start_message())).unwrap();
    let mut w = WorkerRuns::default();
    assert!(
        w.receive(&from_host(1, 1, start_message())).is_err(),
        "seq 0"
    );
}

#[test]
fn the_worker_sends_calls_then_one_result_or_error_then_closed() {
    let mut w = started(&[1]);
    let seq = |frame: Vec<u8>| decode(&frame, Side::Worker).unwrap().seq;
    assert!(w.send(&id(1), call(1)).is_err(), "call IDs from 0");
    assert_eq!(seq(w.send(&id(1), call(0)).unwrap()), 0);
    for n in 1..8 {
        w.send(&id(1), call(n)).unwrap();
    }
    assert!(w.send(&id(1), call(8)).is_err(), "ninth open call");
    assert!(w.send(&id(1), result()).is_err(), "result with open calls");
    w.send(&id(1), error(ErrorCode::ResourceLimitExceeded))
        .unwrap();
    for after in [result(), error(ErrorCode::RuntimeError), call(8)] {
        assert!(w.send(&id(1), after).is_err());
    }
    assert_eq!(seq(w.send(&id(1), closed()).unwrap()), 9);
    assert!(w.send(&id(1), closed()).is_err());
}

#[test]
fn after_cancel_the_worker_sends_only_closed() {
    let mut w = started(&[1]);
    w.send(&id(1), call(0)).unwrap();
    let cancel = Message::Cancel {
        reason: CancelReason::User,
    };
    assert_eq!(
        w.receive(&from_host(1, 1, cancel)).unwrap(),
        HostInput::Cancel {
            run: id(1),
            reason: CancelReason::User
        }
    );
    for after in [result(), call(1)] {
        assert!(w.send(&id(1), after).is_err());
    }
    // A ToolResult that follows the Cancel is dropped.
    assert_eq!(
        w.receive(&from_host(1, 2, result_frame(0))).unwrap(),
        HostInput::Dropped
    );
    w.send(&id(1), closed()).unwrap();
}

#[test]
fn late_frames_of_an_ended_run_are_dropped_and_unknown_runs_end_the_worker() {
    let mut w = started(&[1]);
    w.send(&id(1), call(0)).unwrap();
    w.send(&id(1), closed()).unwrap();
    let cancel = || Message::Cancel {
        reason: CancelReason::Deadline,
    };
    for late in [result_frame(0), cancel()] {
        assert_eq!(
            w.receive(&from_host(1, 1, late)).unwrap(),
            HostInput::Dropped
        );
    }
    for never in [result_frame(0), cancel()] {
        assert_eq!(
            w.receive(&from_host(2, 1, never)),
            Err(WireError::Order("unknown run"))
        );
    }
}

#[test]
fn the_worker_refuses_a_wrong_seq_and_an_unknown_or_repeated_call_id() {
    for (seq, call_id) in [(2, 0), (1, 1)] {
        let mut w = started(&[1]);
        w.send(&id(1), call(0)).unwrap();
        let frame = from_host(1, seq, result_frame(call_id));
        assert!(w.receive(&frame).is_err(), "{seq} {call_id}");
    }
    let mut w = started(&[1]);
    w.send(&id(1), call(0)).unwrap();
    w.receive(&from_host(1, 1, result_frame(0))).unwrap();
    assert!(w.receive(&from_host(1, 2, result_frame(0))).is_err());
}

/// Sends a frame of a run from the Worker's state to the core's.
fn pass(w: &mut WorkerRuns, h: &mut HostRuns, run: u8, message: Message) {
    let frame = w.send(&id(run), message).unwrap();
    h.receive(&frame).unwrap();
}

/// A Worker and its core with the given runs started.
fn pair(runs: &[u8]) -> (WorkerRuns, HostRuns) {
    let (mut w, mut h) = (WorkerRuns::default(), host(&[]));
    for &run in runs {
        let start = h.start(id(run), Profile::P0, js()).unwrap();
        w.receive(&start).unwrap();
    }
    (w, h)
}

fn text_response(len: usize) -> CallOutcome {
    let text = "x".repeat(len);
    let json = format!(r#"{{"content":[{{"type":"text","text":"{text}"}}]}}"#);
    CallOutcome::Response(parse(json.as_bytes()).unwrap())
}

/// Tool output that fills the bridge is not the Worker's doing: that run ends, by Cancel, and no other.
#[test]
fn a_full_bridge_cancels_its_run_and_spares_the_worker() {
    let (mut w, mut h) = pair(&[1, 2]);
    pass(&mut w, &mut h, 1, call(0));
    pass(&mut w, &mut h, 1, call(1));
    let s = h.session(&id(1)).unwrap();
    s.mark_forwarded(0).unwrap();
    s.mark_forwarded(1).unwrap();
    let first = s.tool_result(0, text_response(600 * 1024)).unwrap();
    w.receive(&first.unwrap()).unwrap();
    assert_eq!(
        s.tool_result(1, text_response(600 * 1024)),
        Err(WireError::Limit("bridge bytes"))
    );
    assert!(s.mark_forwarded(1).is_err(), "nothing more is sent out");
    // The refused result took no number: the Worker takes the Cancel as the next frame.
    let cancel = s.cancel(CancelReason::Shutdown).unwrap();
    assert!(s.cancel(CancelReason::User).is_err(), "one Cancel");
    // What crossed the Cancel.
    pass(&mut w, &mut h, 1, call(2));
    w.receive(&cancel).unwrap();
    h.receive(&from_worker(1, 3, result())).unwrap();
    h.receive(&from_worker(1, 4, closed())).unwrap();

    pass(&mut w, &mut h, 2, result());
    pass(&mut w, &mut h, 2, closed());
    let other = h.answer(&id(2)).unwrap().finish(Cleanup::Deferred);
    assert_eq!(other.status, RunStatus::Completed);
    let full = h.answer(&id(1)).unwrap().finish(Cleanup::Deferred);
    let error = full.error.unwrap();
    assert_eq!(
        (full.status, error.code, error.limit.map(|l| l.kind)),
        (
            RunStatus::Failed,
            ErrorCode::ResourceLimitExceeded,
            Some(LimitKind::BridgeBytes)
        )
    );
}

#[test]
fn a_run_the_core_failed_takes_crossing_calls_and_one_cancel() {
    let mut h = host(&[1]);
    let s = h.session(&id(1)).unwrap();
    s.fail(ErrorBody {
        code: ErrorCode::CleanupFailed,
        stage: Stage::Running,
        message: "core".into(),
        limit: None,
    });
    h.receive(&from_worker(1, 0, call(0))).unwrap();
    let s = h.session(&id(1)).unwrap();
    s.cancel(CancelReason::User).unwrap();
    assert!(s.cancel(CancelReason::User).is_err());
    h.receive(&from_worker(1, 1, closed())).unwrap();
    let done = h.answer(&id(1)).unwrap().finish(Cleanup::Deferred);
    assert_eq!(
        (done.status, done.error.map(|e| e.code), done.calls.len()),
        (RunStatus::Failed, Some(ErrorCode::CleanupFailed), 0)
    );
}

/// The core takes more than 1 MiB of one run for a Worker violation, so the Worker itself stops short of it.
#[test]
fn a_run_keeps_room_for_its_error_and_closed() {
    let large = |call_id, len| Message::ToolCall {
        call_id,
        server_id: "srv".into(),
        tool_id: "read".into(),
        arguments: Json::Object(vec![("a".into(), Json::String("x".repeat(len)))]),
    };
    let answer = |w: &mut WorkerRuns, h: &mut HostRuns, call_id| {
        let s = h.session(&id(1)).unwrap();
        s.mark_forwarded(call_id).unwrap();
        let frame = s.tool_result(call_id, response()).unwrap().unwrap();
        w.receive(&frame).unwrap();
    };
    let (mut w, mut h) = pair(&[1]);
    pass(&mut w, &mut h, 1, large(0, 1000 * 1024));
    answer(&mut w, &mut h, 0);
    let full =
        |sent: Result<Vec<u8>, WireError>| sent.err() == Some(WireError::Limit("run output"));
    assert!(full(w.send(&id(1), large(1, 20 * 1024))));
    // A refused frame changes nothing.
    pass(&mut w, &mut h, 1, call(1));
    answer(&mut w, &mut h, 1);
    let output = Output {
        value: Json::String("x".repeat(20 * 1024)),
        content: vec![],
    };
    assert!(full(w.send(&id(1), Message::Result { output })));
    let worst = Message::Error(ErrorBody {
        code: ErrorCode::ResourceLimitExceeded,
        stage: Stage::Bootstrapping,
        message: "\u{1}".repeat(MAX_ERROR_MESSAGE),
        limit: Some(Limit {
            kind: LimitKind::WorkerStdoutBytes,
            observed: Limit::MAX_OBSERVED,
        }),
    });
    let room =
        from_worker(1, u32::MAX, worst.clone()).len() + from_worker(1, u32::MAX, closed()).len();
    assert!(room as u64 + 8 <= RUN_END_RESERVE, "{room}");
    pass(&mut w, &mut h, 1, worst);
    pass(&mut w, &mut h, 1, closed());
}

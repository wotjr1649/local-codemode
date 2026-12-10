//! C-03: 고정 합성 프레임으로 IPC v1의 경계·순서·오류 계약을 검사한다. OS/Worker 실행 없음.

use std::io::Cursor;

use codemode_protocol::limits::{MAX_DEPTH, MAX_FRAME, MAX_WORKER_OUTPUT};
use codemode_protocol::{
    CallOutcome, CallReport, CallState, CancelReason, Cleanup, Envelope, ErrorBody, ErrorCode,
    FrameReader, HostSession, Json, Message, Output, Payload, Profile, ProfileId, RunId, RunStatus,
    Side, Stage, WireError, decode, encode, parse, write_frame,
};

const RUN: &str = "0123456789abcdef0123456789abcdef";

fn run_id() -> RunId {
    RunId::parse(RUN).unwrap()
}

fn frame(json: &str) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, json.as_bytes(), MAX_FRAME).unwrap();
    out
}

fn worker(seq: u32, message: Message) -> Envelope {
    Envelope {
        run_id: run_id(),
        seq,
        message,
    }
}

fn hello() -> Message {
    Message::Hello {
        worker_build_id: "fixed-smoke-1".into(),
    }
}

fn output(value: &str) -> Output {
    Output {
        value: Json::String(value.into()),
        content: vec![],
    }
}

fn fixture() -> Payload {
    Payload::NativeFixture {
        fixture_id: "smoke".into(),
        input: Json::Null,
    }
}

fn tool_call(call_id: u32) -> Message {
    Message::ToolCall {
        call_id,
        server_id: "srv".into(),
        tool_id: "read".into(),
        arguments: Json::Object(vec![]),
    }
}

fn response() -> CallOutcome {
    CallOutcome::Response(parse(br#"{"content":[{"type":"text","text":"ok"}]}"#).unwrap())
}

fn err_body(code: ErrorCode) -> ErrorBody {
    ErrorBody {
        code,
        stage: Stage::Running,
        message: "x".into(),
    }
}

/// Hello → Host Ready 확인 → Start까지 진행한 세션.
fn running(profile: Profile) -> HostSession {
    let mut s = HostSession::new(run_id(), profile);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    s.start(fixture()).unwrap();
    s
}

fn states(result: &codemode_protocol::ExecutionResult) -> Vec<(u32, CallState)> {
    result.calls.iter().map(|c| (c.call_id, c.state)).collect()
}

#[test]
fn oversized_length_is_rejected_before_body_allocation() {
    // 본문 없이 4 GiB 길이만 보낸다. 할당/읽기 전에 거부되므로 Truncated가 아니라 FrameTooLarge다.
    let mut r = FrameReader::new(
        Cursor::new(u32::MAX.to_be_bytes().to_vec()),
        MAX_FRAME,
        u64::MAX,
    );
    assert_eq!(r.read_frame(), Err(WireError::FrameTooLarge));
}

#[test]
fn frame_length_boundary_is_exact() {
    let at_limit = format!("\"{}\"", "a".repeat(MAX_FRAME as usize - 2));
    let mut ok = FrameReader::new(Cursor::new(frame(&at_limit)), MAX_FRAME, u64::MAX);
    assert_eq!(
        ok.read_frame().unwrap().map(|b| b.len()),
        Some(MAX_FRAME as usize)
    );

    let mut over = (MAX_FRAME + 1).to_be_bytes().to_vec();
    over.extend(vec![b' '; MAX_FRAME as usize + 1]);
    let mut r = FrameReader::new(Cursor::new(over), MAX_FRAME, u64::MAX);
    assert_eq!(r.read_frame(), Err(WireError::FrameTooLarge));
    let mut sink = Vec::new();
    assert_eq!(
        write_frame(&mut sink, &vec![b' '; MAX_FRAME as usize + 1], MAX_FRAME),
        Err(WireError::FrameTooLarge)
    );
}

#[test]
fn cumulative_budget_persists_across_frames() {
    // 헤더 4바이트를 포함해 누계한다. 두 번째 프레임이 남은 예산을 넘으면 본문을 읽기 전에 거부한다.
    let mut bytes = frame("[1]");
    bytes.extend(frame("[2]"));
    let mut r = FrameReader::new(Cursor::new(bytes), MAX_FRAME, 10);
    assert!(r.read_frame().unwrap().is_some());
    assert_eq!(r.read_frame(), Err(WireError::BudgetExceeded));
    assert_eq!(MAX_WORKER_OUTPUT, 1024 * 1024);
}

#[test]
fn eof_and_truncation_are_distinguished() {
    let mut empty = FrameReader::new(Cursor::new(Vec::new()), MAX_FRAME, u64::MAX);
    assert_eq!(empty.read_frame(), Ok(None));
    let mut half_header = FrameReader::new(Cursor::new(vec![0, 0]), MAX_FRAME, u64::MAX);
    assert_eq!(half_header.read_frame(), Err(WireError::Truncated));
    let mut short_body = frame("[1,2,3]");
    short_body.truncate(6);
    let mut r = FrameReader::new(Cursor::new(short_body), MAX_FRAME, u64::MAX);
    assert_eq!(r.read_frame(), Err(WireError::Truncated));
}

#[test]
fn json_text_rules_are_strict() {
    assert_eq!(parse(&[b'"', 0xFF, b'"']), Err(WireError::InvalidUtf8));
    for bad in [
        "",
        "[1,]",
        "{\"a\":1,}",
        "01",
        "1.",
        "-",
        "1e",
        "[1] x",
        "\"\u{1}\"",
        "\"\\x\"",
        "\"\\ud800\"",
        "\"\\udc00\"",
        "tru",
        "+1",
        "NaN",
    ] {
        assert!(parse(bad.as_bytes()).is_err(), "accepted {bad:?}");
    }
    assert_eq!(
        parse(br#""\ud83d\ude00""#),
        Ok(Json::String("\u{1F600}".into()))
    );
    let text = Json::String("q\"b\\c\u{1}\n".into());
    assert_eq!(parse(&text.to_bytes().unwrap()), Ok(text));
    assert_eq!(parse(b"-0.5e+10"), Ok(Json::Number("-0.5e+10".into())));
}

#[test]
fn duplicate_keys_are_rejected_after_unescaping() {
    assert_eq!(parse(br#"{"a":1,"a":2}"#), Err(WireError::DuplicateKey));
    assert_eq!(
        parse(br#"{"a":1,"\u0061":2}"#),
        Err(WireError::DuplicateKey)
    );
    assert!(parse(br#"{"a":{"b":1},"b":{"b":2}}"#).is_ok());
}

#[test]
fn depth_limit_boundary_is_exact() {
    let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    assert!(parse(nested(MAX_DEPTH).as_bytes()).is_ok());
    assert_eq!(
        parse(nested(MAX_DEPTH + 1).as_bytes()),
        Err(WireError::DepthExceeded)
    );
    let objects = format!(
        "{}1{}",
        "{\"k\":".repeat(MAX_DEPTH + 1),
        "}".repeat(MAX_DEPTH + 1)
    );
    assert_eq!(parse(objects.as_bytes()), Err(WireError::DepthExceeded));
}

#[test]
fn every_message_kind_round_trips() {
    let rpc = |data| CallOutcome::RpcError {
        code: -32602,
        message: "bad".into(),
        data,
    };
    let host = [
        Message::Start {
            profile: ProfileId::P0,
            payload: fixture(),
        },
        Message::Start {
            profile: ProfileId::P0,
            payload: Payload::Javascript {
                code: "1".into(),
                input: Json::Array(vec![]),
            },
        },
        Message::ToolResult {
            call_id: 0,
            outcome: response(),
        },
        Message::ToolResult {
            call_id: 1,
            outcome: rpc(None),
        },
        Message::ToolResult {
            call_id: 2,
            outcome: rpc(Some(Json::Null)),
        },
        Message::ToolResult {
            call_id: 3,
            outcome: CallOutcome::NotDispatched(err_body(ErrorCode::AuthorizationDenied)),
        },
        Message::ToolResult {
            call_id: 4,
            outcome: CallOutcome::OutcomeUnknown(err_body(ErrorCode::WorkerTerminated)),
        },
        Message::Cancel {
            reason: CancelReason::Deadline,
        },
        Message::Error(err_body(ErrorCode::CleanupFailed)),
    ];
    let from_worker = [
        hello(),
        tool_call(u32::MAX),
        Message::Result {
            output: Output {
                value: Json::Null,
                content: vec![
                    parse(br#"{"type":"image","data":"AA==","mimeType":"image/png"}"#).unwrap(),
                ],
            },
        },
        Message::Error(err_body(ErrorCode::RuntimeError)),
    ];
    for (side, messages) in [(Side::Host, &host[..]), (Side::Worker, &from_worker[..])] {
        for message in messages {
            let env = Envelope {
                run_id: run_id(),
                seq: u32::MAX,
                message: message.clone(),
            };
            assert_eq!(decode(&encode(&env, side).unwrap(), side).unwrap(), env);
        }
    }
    // rpc_error.data의 부재와 null은 wire에서도 구분된다.
    let wire = |o| {
        String::from_utf8(
            encode(
                &worker(
                    0,
                    Message::ToolResult {
                        call_id: 0,
                        outcome: o,
                    },
                ),
                Side::Host,
            )
            .unwrap(),
        )
        .unwrap()
    };
    assert!(!wire(rpc(None)).contains("data"));
    assert!(wire(rpc(Some(Json::Null))).contains(r#""data":null"#));
}

fn envelope_json(seq: &str, kind: &str, body: &str) -> String {
    format!(r#"{{"version":1,"run_id":"{RUN}","seq":{seq},"kind":"{kind}","body":{body}}}"#)
}

#[test]
fn closed_union_rejects_unknown_missing_and_mistyped_fields() {
    let hello_body = r#"{"protocol_version":1,"worker_build_id":"w"}"#;
    assert!(
        decode(
            envelope_json("0", "Hello", hello_body).as_bytes(),
            Side::Worker
        )
        .is_ok()
    );
    let bad = [
        envelope_json(
            "0",
            "Hello",
            r#"{"protocol_version":1,"worker_build_id":"w","x":1}"#,
        ),
        envelope_json("0", "Hello", r#"{"protocol_version":1}"#),
        envelope_json(
            "0",
            "Hello",
            r#"{"protocol_version":2,"worker_build_id":"w"}"#,
        ),
        envelope_json(
            "0",
            "Hello",
            r#"{"protocol_version":1,"worker_build_id":"has space"}"#,
        ),
        envelope_json(
            "0",
            "Hello",
            r#"{"protocol_version":1,"worker_build_id":""}"#,
        ),
        envelope_json("0", "Bye", "{}"),
        envelope_json("\"0\"", "Hello", hello_body),
        envelope_json("1.0", "Hello", hello_body),
        envelope_json("-1", "Hello", hello_body),
        envelope_json("4294967296", "Hello", hello_body),
        envelope_json("0", "Hello", hello_body).replace(RUN, &RUN.to_uppercase()),
        envelope_json("0", "Hello", hello_body).replace(RUN, &RUN[1..]),
        envelope_json("0", "Hello", hello_body).replace(r#""version":1"#, r#""version":2"#),
        envelope_json("0", "Hello", hello_body).replace(r#","body""#, r#","extra":1,"body""#),
        envelope_json(
            "0",
            "ToolCall",
            r#"{"call_id":0,"server_id":"s","tool_id":"t","arguments":[]}"#,
        ),
        envelope_json(
            "0",
            "ToolCall",
            r#"{"call_id":0,"server_id":"s\u0007","tool_id":"t","arguments":{}}"#,
        ),
        envelope_json(
            "0",
            "Result",
            r#"{"output":{"value":1,"content":[{"type":"video"}]}}"#,
        ),
        envelope_json(
            "0",
            "Result",
            r#"{"output":{"value":1,"content":[{"type":"text"}]}}"#,
        ),
        envelope_json(
            "0",
            "Error",
            r#"{"code":"RuntimeError","stage":"Sleeping","message":"m"}"#,
        ),
    ];
    for frame in &bad {
        assert!(
            decode(frame.as_bytes(), Side::Worker).is_err(),
            "accepted {frame}"
        );
    }
    let long = envelope_json(
        "0",
        "Error",
        &format!(
            r#"{{"code":"RuntimeError","stage":"Running","message":"{}"}}"#,
            "m".repeat(1025)
        ),
    );
    assert_eq!(
        decode(long.as_bytes(), Side::Worker),
        Err(WireError::Schema("error.message"))
    );
}

#[test]
fn direction_and_worker_error_codes_are_enforced() {
    let start = encode(
        &worker(
            0,
            Message::Start {
                profile: ProfileId::P0,
                payload: fixture(),
            },
        ),
        Side::Host,
    )
    .unwrap();
    assert_eq!(
        decode(&start, Side::Worker),
        Err(WireError::Order("direction"))
    );
    let host_only = envelope_json(
        "0",
        "Error",
        r#"{"code":"UnsupportedHost","stage":"Probed","message":"m"}"#,
    );
    assert!(decode(host_only.as_bytes(), Side::Host).is_ok());
    assert_eq!(
        decode(host_only.as_bytes(), Side::Worker),
        Err(WireError::Schema("worker error code"))
    );
    // Host도 Worker 전용 메시지를 보낼 수 없다.
    assert_eq!(
        encode(&worker(0, hello()), Side::Host),
        Err(WireError::Order("direction"))
    );
}

#[test]
fn outcome_branches_allow_only_their_fields() {
    let tool_result = |outcome: &str| {
        envelope_json(
            "0",
            "ToolResult",
            &format!(r#"{{"call_id":0,"outcome":{outcome}}}"#),
        )
    };
    let ok = r#"{"status":"response_received","result":{"content":[],"isError":false,"_meta":{}}}"#;
    assert!(decode(tool_result(ok).as_bytes(), Side::Host).is_ok());
    for bad in [
        r#"{"status":"response_received","result":{"content":[]},"rpc_error":{"code":1,"message":"m"}}"#,
        r#"{"status":"response_received","result":{"content":[],"isError":"no"}}"#,
        r#"{"status":"response_received","result":{}}"#,
        r#"{"status":"response_received","rpc_error":{"code":1.5,"message":"m"}}"#,
        r#"{"status":"not_dispatched","result":{"content":[]}}"#,
        r#"{"status":"dispatched","error":{"code":"InvalidRequest","stage":"Running","message":"m"}}"#,
    ] {
        assert!(
            decode(tool_result(bad).as_bytes(), Side::Host).is_err(),
            "accepted {bad}"
        );
    }
}

#[test]
fn deep_input_is_rejected_inside_an_envelope() {
    let deep = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
    let body = format!(
        r#"{{"profile_id":"P0","payload":{{"kind":"native_fixture","fixture_id":"smoke","input":{deep}}}}}"#
    );
    assert_eq!(
        decode(envelope_json("0", "Start", &body).as_bytes(), Side::Host),
        Err(WireError::DepthExceeded)
    );
}

#[test]
fn ordering_requires_hello_first_once_and_consecutive_seq() {
    let mut s = HostSession::new(run_id(), Profile::M0);
    assert!(s.mark_ready().is_err());
    assert!(s.start(fixture()).is_err());
    assert_eq!(
        s.receive(worker(
            0,
            Message::Result {
                output: output("early")
            }
        )),
        Err(WireError::Order("unexpected message"))
    );
    assert!(
        s.receive(worker(1, hello())).is_err(),
        "violation closes the channel"
    );
    assert_eq!(s.finish(Cleanup::Verified).status, RunStatus::Failed);

    let mut s = HostSession::new(run_id(), Profile::M0);
    s.receive(worker(0, hello())).unwrap();
    assert_eq!(
        s.receive(worker(1, hello())),
        Err(WireError::Order("unexpected message"))
    );

    for bad_seq in [0, 2] {
        let mut s = HostSession::new(run_id(), Profile::M0);
        s.receive(worker(0, hello())).unwrap();
        s.mark_ready().unwrap();
        s.start(fixture()).unwrap();
        assert_eq!(
            s.receive(worker(
                bad_seq,
                Message::Result {
                    output: output("x")
                }
            )),
            Err(WireError::Order("seq"))
        );
    }

    let mut s = HostSession::new(run_id(), Profile::M0);
    let other = Envelope {
        run_id: RunId::from_bytes([0xAB; 16]),
        seq: 0,
        message: hello(),
    };
    assert_eq!(s.receive(other), Err(WireError::Order("run_id")));
}

#[test]
fn m0_rejects_tool_calls_and_javascript() {
    let mut s = running(Profile::M0);
    assert_eq!(
        s.receive(worker(1, tool_call(0))),
        Err(WireError::Order("tool call in M0"))
    );
    assert_eq!(
        s.finish(Cleanup::Verified).error.unwrap().code,
        ErrorCode::VerificationFailed
    );

    let mut s = HostSession::new(run_id(), Profile::M0);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    let js = Payload::Javascript {
        code: "1".into(),
        input: Json::Null,
    };
    assert!(s.start(js).is_err());
    assert!(
        s.start(fixture()).is_ok(),
        "rejected Start leaves the session usable"
    );
    assert!(s.start(fixture()).is_err(), "Start only once");
}

#[test]
fn code_limit_is_checked_before_start() {
    let mut s = HostSession::new(run_id(), Profile::P0);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    let code = |n| Payload::Javascript {
        code: "x".repeat(n),
        input: Json::Null,
    };
    assert_eq!(s.start(code(64 * 1024 + 1)), Err(WireError::Limit("code")));
    assert!(s.start(code(64 * 1024)).is_ok());
}

#[test]
fn tool_results_attach_by_call_id_in_any_order_once() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.receive(worker(2, tool_call(1))).unwrap();
    s.mark_dispatched(0).unwrap();
    s.mark_dispatched(1).unwrap();
    assert!(
        s.tool_result(1, response()).unwrap().is_some(),
        "reverse order is fine"
    );
    assert!(s.tool_result(0, response()).unwrap().is_some());
    assert_eq!(
        s.tool_result(0, response()),
        Err(WireError::Order("duplicate completion"))
    );
    assert_eq!(
        s.tool_result(7, response()),
        Err(WireError::Order("unissued call"))
    );
    s.receive(worker(
        3,
        Message::Result {
            output: output("done"),
        },
    ))
    .unwrap();
    let result = s.finish(Cleanup::Verified);
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(
        states(&result),
        vec![
            (0, CallState::ResponseReceived),
            (1, CallState::ResponseReceived)
        ]
    );
}

#[test]
fn call_ids_must_be_sequential_and_bounded() {
    let mut s = running(Profile::P0);
    assert_eq!(
        s.receive(worker(1, tool_call(1))),
        Err(WireError::Order("call_id"))
    );

    let mut s = running(Profile::P0);
    for id in 0..32 {
        s.receive(worker(id + 1, tool_call(id))).unwrap();
        s.tool_result(
            id,
            CallOutcome::NotDispatched(err_body(ErrorCode::AuthorizationDenied)),
        )
        .unwrap();
    }
    assert_eq!(
        s.receive(worker(33, tool_call(32))),
        Err(WireError::Limit("tool calls"))
    );
}

#[test]
fn dispatched_call_cannot_be_reported_not_dispatched() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.mark_dispatched(0).unwrap();
    assert!(
        s.tool_result(
            0,
            CallOutcome::NotDispatched(err_body(ErrorCode::AuthorizationDenied))
        )
        .is_err()
    );
}

#[test]
fn result_with_active_call_is_not_success() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.mark_dispatched(0).unwrap();
    assert_eq!(
        s.receive(worker(
            2,
            Message::Result {
                output: output("early")
            }
        )),
        Err(WireError::Order("result with active calls"))
    );
    let result = s.finish(Cleanup::Verified);
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(result.output, None);
    assert_eq!(states(&result), vec![(0, CallState::OutcomeUnknown)]);
}

#[test]
fn late_result_after_cancel_is_evidence_only() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.mark_dispatched(0).unwrap();
    s.receive(worker(2, tool_call(1))).unwrap();
    s.mark_dispatched(1).unwrap();
    let cancel = s.cancel(CancelReason::User).unwrap();
    assert!(matches!(
        decode(&cancel, Side::Host).unwrap().message,
        Message::Cancel { .. }
    ));
    assert_eq!(
        s.tool_result(0, response()),
        Ok(None),
        "not forwarded to the Worker"
    );
    s.receive(worker(
        3,
        Message::Result {
            output: output("late"),
        },
    ))
    .unwrap();
    let result = s.finish(Cleanup::Verified);
    assert_eq!(result.status, RunStatus::Cancelled);
    assert_eq!(result.output, None);
    assert_eq!(
        states(&result),
        vec![
            (0, CallState::ResponseReceived),
            (1, CallState::CancelRequested)
        ]
    );
}

#[test]
fn deadline_cancel_is_timed_out() {
    let mut s = running(Profile::M0);
    // plan §2-20 h: ToolResult가 없는 M0에서 Cancel은 Start(seq 0) 바로 다음 seq 1이고, 한 실행에 하나만 만든다.
    let cancel = s.cancel(CancelReason::Deadline).unwrap();
    let env = decode(&cancel, Side::Host).unwrap();
    assert_eq!((env.seq, env.run_id), (1, run_id()));
    assert!(matches!(
        env.message,
        Message::Cancel {
            reason: CancelReason::Deadline
        }
    ));
    assert!(s.cancel(CancelReason::User).is_err());
    assert_eq!(s.finish(Cleanup::Verified).status, RunStatus::TimedOut);
}

#[test]
fn messages_after_terminal_are_violations() {
    let mut s = running(Profile::M0);
    s.receive(worker(
        1,
        Message::Result {
            output: output("ok"),
        },
    ))
    .unwrap();
    assert_eq!(
        s.receive(worker(2, Message::Error(err_body(ErrorCode::RuntimeError)))),
        Err(WireError::Order("message after end"))
    );
    assert_eq!(s.finish(Cleanup::Verified).status, RunStatus::Failed);
}

#[test]
fn eof_before_terminal_is_worker_terminated() {
    let mut s = running(Profile::M0);
    s.eof();
    let result = s.finish(Cleanup::Verified);
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(result.error.unwrap().code, ErrorCode::WorkerTerminated);
}

#[test]
fn completed_requires_verified_cleanup_and_keeps_both_causes() {
    let ok = |cleanup| {
        let mut s = running(Profile::M0);
        s.receive(worker(
            1,
            Message::Result {
                output: output("v"),
            },
        ))
        .unwrap();
        s.eof();
        s.finish(cleanup)
    };
    let done = ok(Cleanup::Verified);
    assert_eq!(
        (done.status, done.output),
        (RunStatus::Completed, Some(output("v")))
    );
    for cleanup in [Cleanup::Failed, Cleanup::Unknown] {
        let r = ok(cleanup);
        assert_eq!(
            (r.status, r.output, r.cleanup),
            (RunStatus::Failed, None, cleanup)
        );
        assert_eq!(r.error.unwrap().code, ErrorCode::CleanupFailed);
    }
    let mut s = running(Profile::M0);
    s.receive(worker(1, Message::Error(err_body(ErrorCode::RuntimeError))))
        .unwrap();
    let r = s.finish(Cleanup::Failed);
    assert_eq!(
        (r.error.unwrap().code, r.cleanup),
        (ErrorCode::RuntimeError, Cleanup::Failed)
    );
}

#[test]
fn host_failure_before_start_is_rejected() {
    let mut s = HostSession::new(run_id(), Profile::M0);
    s.fail(ErrorBody {
        code: ErrorCode::MissingCapability,
        stage: Stage::Probed,
        message: "m".into(),
    });
    let r = s.finish(Cleanup::Verified);
    assert_eq!(
        (r.status, r.error.unwrap().code),
        (RunStatus::Rejected, ErrorCode::MissingCapability)
    );
}

#[test]
fn bridge_bytes_accumulate_across_results() {
    let mut s = running(Profile::P0);
    let big = CallOutcome::Response(Json::Object(vec![
        ("content".into(), Json::Array(vec![])),
        (
            "_meta".into(),
            Json::Object(vec![("pad".into(), Json::String("p".repeat(400 * 1024)))]),
        ),
    ]));
    let mut outcome = Ok(None);
    for id in 0..3 {
        s.receive(worker(id + 1, tool_call(id))).unwrap();
        outcome = s.tool_result(id, big.clone());
    }
    assert_eq!(outcome, Err(WireError::Limit("bridge bytes")));
    assert_eq!(
        s.finish(Cleanup::Verified).error.unwrap().code,
        ErrorCode::ResourceLimitExceeded
    );
}

#[test]
fn reader_stays_failed_after_an_error() {
    let mut bytes = (MAX_FRAME + 1).to_be_bytes().to_vec();
    bytes.extend(frame("[1]"));
    let mut r = FrameReader::new(Cursor::new(bytes), MAX_FRAME, u64::MAX);
    assert_eq!(r.read_frame(), Err(WireError::FrameTooLarge));
    assert_eq!(
        r.read_frame(),
        Err(WireError::FrameTooLarge),
        "no resync after a bad header"
    );
}

#[test]
fn budget_boundary_is_exact() {
    // "[1]" 프레임 비용은 헤더 4 + 본문 3 = 7바이트다.
    let mut r = FrameReader::new(Cursor::new(frame("[1]")), MAX_FRAME, 7);
    assert!(r.read_frame().unwrap().is_some());
    let mut r = FrameReader::new(Cursor::new(frame("[1]")), MAX_FRAME, 6);
    assert_eq!(r.read_frame(), Err(WireError::BudgetExceeded));
}

#[test]
fn hello_alone_is_not_ready() {
    let mut s = HostSession::new(run_id(), Profile::M0);
    s.receive(worker(0, hello())).unwrap();
    assert_eq!(s.start(fixture()), Err(WireError::Order("start")));
}

#[test]
fn host_frames_carry_run_id_and_consecutive_seq() {
    let mut s = HostSession::new(run_id(), Profile::P0);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    let start = s.start(fixture()).unwrap();
    s.receive(worker(1, tool_call(0))).unwrap();
    s.mark_dispatched(0).unwrap();
    let result = s.tool_result(0, response()).unwrap().unwrap();
    let cancel = s.cancel(CancelReason::User).unwrap();
    for (seq, frame) in [start, result, cancel].iter().enumerate() {
        let env = decode(frame, Side::Host).unwrap();
        assert_eq!((env.seq, env.run_id), (seq as u32, run_id()));
    }
}

#[test]
fn host_built_input_deeper_than_limit_is_not_sent() {
    let mut s = HostSession::new(run_id(), Profile::M0);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    // 파서를 거치지 않은 Host 값도 스택 넘침 없이 거부되고 해제돼야 한다.
    let mut deep = Json::Null;
    for _ in 0..200_000 {
        deep = Json::Array(vec![deep]);
    }
    let payload = Payload::NativeFixture {
        fixture_id: "smoke".into(),
        input: deep,
    };
    assert_eq!(s.start(payload), Err(WireError::DepthExceeded));
    assert!(
        s.start(fixture()).is_ok(),
        "failed Start does not consume the session"
    );
}

#[test]
fn dispatch_is_refused_once_stopping() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.cancel(CancelReason::User).unwrap();
    assert_eq!(s.mark_dispatched(0), Err(WireError::Order("dispatch")));
    assert_eq!(
        states(&s.finish(Cleanup::Verified)),
        vec![(0, CallState::NotDispatched)]
    );
}

#[test]
fn outcome_unknown_requires_a_dispatched_call() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    let unknown = CallOutcome::OutcomeUnknown(err_body(ErrorCode::WorkerTerminated));
    assert!(s.tool_result(0, unknown.clone()).is_err());
    s.mark_dispatched(0).unwrap();
    assert!(s.tool_result(0, unknown).is_ok());
}

#[test]
fn failed_tool_result_encoding_leaves_the_call_open() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.mark_dispatched(0).unwrap();
    let bad = CallOutcome::Response(parse(br#"{"content":[{"type":"video"}]}"#).unwrap());
    assert!(s.tool_result(0, bad).is_err());
    let frame = s.tool_result(0, response()).unwrap().unwrap();
    assert_eq!(
        decode(&frame, Side::Host).unwrap().seq,
        1,
        "failed attempt did not consume a seq"
    );
}

#[test]
fn tool_call_racing_cancel_is_dropped_not_a_violation() {
    let mut s = running(Profile::P0);
    s.cancel(CancelReason::User).unwrap();
    s.receive(worker(1, tool_call(0))).unwrap();
    let r = s.finish(Cleanup::Verified);
    assert_eq!(
        (r.status, r.error, r.calls.len()),
        (RunStatus::Cancelled, None, 0)
    );
}

#[test]
fn first_failure_cause_is_kept() {
    let mut s = running(Profile::M0);
    s.receive(worker(1, Message::Error(err_body(ErrorCode::RuntimeError))))
        .unwrap();
    assert!(s.receive(worker(2, hello())).is_err());
    assert_eq!(
        s.finish(Cleanup::Verified).error.unwrap().code,
        ErrorCode::RuntimeError
    );

    let mut s = HostSession::new(run_id(), Profile::M0);
    s.fail(ErrorBody {
        code: ErrorCode::PolicyNotEnforceable,
        stage: Stage::Prepared,
        message: "m".into(),
    });
    assert!(s.receive(worker(0, hello())).is_err());
    let r = s.finish(Cleanup::Verified);
    assert_eq!(
        (r.status, r.error.unwrap().code),
        (RunStatus::Rejected, ErrorCode::PolicyNotEnforceable)
    );
}

#[test]
fn call_reports_keep_remote_error_classification() {
    let mut s = running(Profile::P0);
    s.receive(worker(1, tool_call(0))).unwrap();
    s.receive(worker(2, tool_call(1))).unwrap();
    s.mark_dispatched(0).unwrap();
    s.tool_result(
        0,
        CallOutcome::RpcError {
            code: -32602,
            message: "bad".into(),
            data: None,
        },
    )
    .unwrap();
    let denied = err_body(ErrorCode::AuthorizationDenied);
    s.tool_result(1, CallOutcome::NotDispatched(denied.clone()))
        .unwrap();
    s.receive(worker(
        3,
        Message::Result {
            output: output("v"),
        },
    ))
    .unwrap();
    let r = s.finish(Cleanup::Verified);
    assert_eq!(
        r.calls,
        vec![
            CallReport {
                call_id: 0,
                state: CallState::ResponseReceived,
                rpc_error_code: Some(-32602),
                error: None
            },
            CallReport {
                call_id: 1,
                state: CallState::NotDispatched,
                rpc_error_code: None,
                error: Some(denied)
            },
        ]
    );
}

#[test]
fn eof_before_start_reports_bootstrapping_stage() {
    let mut s = HostSession::new(run_id(), Profile::M0);
    s.eof();
    let error = s.finish(Cleanup::Verified).error.unwrap();
    assert_eq!(
        (error.code, error.stage),
        (ErrorCode::WorkerTerminated, Stage::Bootstrapping)
    );
}

#[test]
fn start_cancel_and_id_fields_are_closed() {
    let start = |payload: &str| {
        envelope_json(
            "0",
            "Start",
            &format!(r#"{{"profile_id":"P0","payload":{payload}}}"#),
        )
    };
    let fixture_payload =
        |id: &str| format!(r#"{{"kind":"native_fixture","fixture_id":"{id}","input":null}}"#);
    assert!(
        decode(
            start(&fixture_payload(&"f".repeat(64))).as_bytes(),
            Side::Host
        )
        .is_ok()
    );
    let bad = [
        start(&fixture_payload(&"f".repeat(65))),
        start(&fixture_payload("café")),
        start(r#"{"kind":"wasm","code":"x","input":null}"#),
        start(r#"{"kind":"native_fixture","fixture_id":"f","input":null,"code":"x"}"#),
        envelope_json(
            "0",
            "Start",
            r#"{"profile_id":"P1","payload":{"kind":"native_fixture","fixture_id":"f","input":null}}"#,
        ),
        envelope_json("0", "Cancel", r#"{"reason":"later"}"#),
    ];
    for frame in &bad {
        assert!(
            decode(frame.as_bytes(), Side::Host).is_err(),
            "accepted {frame}"
        );
    }
    let hello = |id: &str| {
        envelope_json(
            "0",
            "Hello",
            &format!(r#"{{"protocol_version":1,"worker_build_id":"{id}"}}"#),
        )
    };
    assert!(decode(hello(&"b".repeat(64)).as_bytes(), Side::Worker).is_ok());
    assert!(decode(hello(&"b".repeat(65)).as_bytes(), Side::Worker).is_err());
    let call = |server: &str| {
        envelope_json(
            "0",
            "ToolCall",
            &format!(r#"{{"call_id":0,"server_id":"{server}","tool_id":"t","arguments":{{}}}}"#),
        )
    };
    assert!(decode(call(&"s".repeat(128)).as_bytes(), Side::Worker).is_ok());
    assert!(decode(call(&"s".repeat(129)).as_bytes(), Side::Worker).is_err());
    assert!(decode(call("").as_bytes(), Side::Worker).is_err());
}

#[test]
fn content_block_types_and_shapes_are_checked() {
    let result = |block: &str| {
        envelope_json(
            "0",
            "Result",
            &format!(r#"{{"output":{{"value":null,"content":[{block}]}}}}"#),
        )
    };
    for ok in [
        r#"{"type":"text","text":"t","annotations":{"audience":["user"]}}"#,
        r#"{"type":"audio","data":"AA==","mimeType":"audio/wav"}"#,
        r#"{"type":"resource_link","uri":"file:///x","name":"x"}"#,
        r#"{"type":"resource","resource":{"uri":"mem://x","text":"t"}}"#,
    ] {
        assert!(
            decode(result(ok).as_bytes(), Side::Worker).is_ok(),
            "rejected {ok}"
        );
    }
    for bad in [
        r#"{"type":"text","text":123}"#,
        r#"{"type":"image","data":null,"mimeType":[]}"#,
        r#"{"type":"resource","resource":1}"#,
        r#"{"type":"resource","resource":{"text":"no uri"}}"#,
        r#"{"type":"resource","resource":{"uri":"mem://x"}}"#,
        r#"{"type":"resource","resource":{"uri":"mem://x","text":"t","blob":"AA=="}}"#,
        r#"{"type":"resource","resource":{"uri":"mem://x","blob":1}}"#,
    ] {
        assert!(
            decode(result(bad).as_bytes(), Side::Worker).is_err(),
            "accepted {bad}"
        );
    }
    let tool_result = |r: &str| {
        envelope_json(
            "0",
            "ToolResult",
            &format!(r#"{{"call_id":0,"outcome":{{"status":"response_received","result":{r}}}}}"#),
        )
    };
    assert!(
        decode(
            tool_result(r#"{"content":[],"structuredContent":null}"#).as_bytes(),
            Side::Host
        )
        .is_err()
    );
    assert!(
        decode(
            tool_result(r#"{"content":[],"_meta":null}"#).as_bytes(),
            Side::Host
        )
        .is_err()
    );
}

#[test]
fn eof_after_cancel_keeps_the_cancel_as_the_cause() {
    let mut s = running(Profile::M0);
    s.cancel(CancelReason::Deadline).unwrap();
    s.eof();
    let r = s.finish(Cleanup::Verified);
    assert_eq!((r.status, r.error), (RunStatus::TimedOut, None));
}

#[test]
fn worker_result_after_host_failure_is_not_success() {
    let mut s = running(Profile::M0);
    s.fail(ErrorBody {
        code: ErrorCode::ResourceLimitExceeded,
        stage: Stage::Running,
        message: "m".into(),
    });
    s.receive(worker(
        1,
        Message::Result {
            output: output("late"),
        },
    ))
    .unwrap();
    let r = s.finish(Cleanup::Verified);
    assert_eq!(
        (r.status, r.output, r.error.unwrap().code),
        (RunStatus::Failed, None, ErrorCode::ResourceLimitExceeded)
    );
}

#[test]
fn tool_calls_racing_cancel_still_follow_order_and_limit() {
    let mut s = running(Profile::P0);
    s.cancel(CancelReason::User).unwrap();
    assert_eq!(
        s.receive(worker(1, tool_call(1))),
        Err(WireError::Order("call_id"))
    );

    let mut s = running(Profile::P0);
    for id in 0..32 {
        s.receive(worker(id + 1, tool_call(id))).unwrap();
    }
    s.cancel(CancelReason::User).unwrap();
    assert_eq!(
        s.receive(worker(33, tool_call(32))),
        Err(WireError::Limit("tool calls"))
    );

    let mut s = running(Profile::M0);
    s.cancel(CancelReason::User).unwrap();
    assert_eq!(
        s.receive(worker(1, tool_call(0))),
        Err(WireError::Order("tool call in M0"))
    );
}

#[test]
fn deep_host_values_are_rejected_in_every_carrier() {
    let deep = || {
        let mut v = Json::Null;
        for _ in 0..100_000 {
            v = Json::Array(vec![v]);
        }
        v
    };
    let id = run_id();
    let messages = [
        (
            Side::Worker,
            Message::ToolCall {
                call_id: 0,
                server_id: "s".into(),
                tool_id: "t".into(),
                arguments: deep(),
            },
        ),
        (
            Side::Host,
            Message::ToolResult {
                call_id: 0,
                outcome: CallOutcome::Response(deep()),
            },
        ),
        (
            Side::Host,
            Message::ToolResult {
                call_id: 0,
                outcome: CallOutcome::RpcError {
                    code: -1,
                    message: "m".into(),
                    data: Some(deep()),
                },
            },
        ),
        (
            Side::Worker,
            Message::Result {
                output: Output {
                    value: deep(),
                    content: vec![],
                },
            },
        ),
        (
            Side::Worker,
            Message::Result {
                output: Output {
                    value: Json::Null,
                    content: vec![deep()],
                },
            },
        ),
    ];
    for (side, message) in messages {
        let kind = message.kind();
        let env = Envelope {
            run_id: id.clone(),
            seq: 0,
            message,
        };
        assert_eq!(encode(&env, side), Err(WireError::DepthExceeded), "{kind}");
    }
}

#[test]
fn conformance_start_carries_only_native_fixtures() {
    let start = |profile: &str, payload: &str| {
        envelope_json(
            "0",
            "Start",
            &format!(r#"{{"profile_id":"{profile}","payload":{payload}}}"#),
        )
    };
    let fixture = r#"{"kind":"native_fixture","fixture_id":"smoke","input":null}"#;
    let js = r#"{"kind":"javascript","code":"1","input":null}"#;
    let env = decode(start("conformance", fixture).as_bytes(), Side::Host).unwrap();
    assert!(matches!(
        env.message,
        Message::Start {
            profile: ProfileId::Conformance,
            payload: Payload::NativeFixture { .. }
        }
    ));
    assert!(decode(start("P0", js).as_bytes(), Side::Host).is_ok());
    for bad in [
        start("conformance", js),
        start("Conformance", fixture),
        start("CONFORMANCE", fixture),
    ] {
        assert!(
            decode(bad.as_bytes(), Side::Host).is_err(),
            "accepted {bad}"
        );
    }
    // 보내는 쪽 encode도 같은 검증을 거친다.
    let js_start = Message::Start {
        profile: ProfileId::Conformance,
        payload: Payload::Javascript {
            code: "1".into(),
            input: Json::Null,
        },
    };
    assert_eq!(
        encode(&worker(0, js_start), Side::Host),
        Err(WireError::Schema("conformance payload"))
    );
}

#[test]
fn conformance_session_sends_conformance_start_without_javascript() {
    let mut s = HostSession::new(run_id(), Profile::CONFORMANCE);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    let js = Payload::Javascript {
        code: "1".into(),
        input: Json::Null,
    };
    assert!(s.start(js).is_err());
    let frame = s.start(fixture()).unwrap();
    let env = decode(&frame, Side::Host).unwrap();
    assert_eq!(
        env.message,
        Message::Start {
            profile: ProfileId::Conformance,
            payload: fixture()
        }
    );
    assert_eq!(s.profile(), Profile::CONFORMANCE);
    // 도구 호출은 M0와 같이 위반이다.
    assert!(s.receive(worker(1, tool_call(0))).is_err());
    // 일반 P0 세션의 Start는 P0다.
    let frame = running_frame(Profile::P0);
    assert!(matches!(
        decode(&frame, Side::Host).unwrap().message,
        Message::Start {
            profile: ProfileId::P0,
            ..
        }
    ));
}

/// run-code-slice T-2: P0 javascript Start → ToolCall → ToolResult → Result가 왕복하고 completed로 끝난다. conformance
/// 세션의 JS 거부는 위 두 시험이 본다.
#[test]
fn p0_javascript_start_tool_call_and_result_round_trip() {
    let mut s = HostSession::new(run_id(), Profile::P0);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    let js = Payload::Javascript {
        code: "tools.call('mock', 'echo', {})".into(),
        input: Json::Null,
    };
    let start = decode(&s.start(js.clone()).unwrap(), Side::Host).unwrap();
    assert_eq!(
        (start.seq, start.message),
        (
            0,
            Message::Start {
                profile: ProfileId::P0,
                payload: js
            }
        )
    );
    s.receive(worker(1, tool_call(0))).unwrap();
    s.mark_dispatched(0).unwrap();
    let frame = s.tool_result(0, response()).unwrap().unwrap();
    let env = decode(&frame, Side::Host).unwrap();
    assert_eq!(
        (env.seq, env.message),
        (
            1,
            Message::ToolResult {
                call_id: 0,
                outcome: response()
            }
        )
    );
    s.receive(worker(
        2,
        Message::Result {
            output: output("done"),
        },
    ))
    .unwrap();
    let result = s.finish(Cleanup::Verified);
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(states(&result), [(0, CallState::ResponseReceived)]);
}

fn running_frame(profile: Profile) -> Vec<u8> {
    let mut s = HostSession::new(run_id(), profile);
    s.receive(worker(0, hello())).unwrap();
    s.mark_ready().unwrap();
    s.start(fixture()).unwrap()
}

//! 고정 Worker: 이미지 로딩 완화 → Hello → Start 하나 → 컴파일된 native fixture 또는 P0 javascript → Result/Error
//! 하나 → 종료. Start 뒤에도 입력을 읽어 기다리는 call_id의 ToolResult와 Cancel 하나만 받는다(plan §2-20 h,
//! run-code-slice spec §3).
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io::{self, Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{
    CallOutcome, Envelope, ErrorBody, ErrorCode, FrameReader, Limit, LimitKind, Message,
    NATIVE_FIXTURES, Output, Payload, ProfileId, RunId, Side, Stage, WireError, decode, encode,
    encoded_len, fixture_caps, limits, write_frame,
};

mod js;
#[cfg(windows)]
mod mitigation;
mod native_fixture;
#[cfg(windows)]
mod net_os;
#[cfg(windows)]
mod probe_os;

const BUILD_ID: &str = concat!("codemode-worker/", env!("CARGO_PKG_VERSION"));
/// Worker 전체 수명의 자체 상한(plan §2-8). Host 감독과 독립된 보조 정지다.
const HARD_STOP: Duration = Duration::from_millis(fixture_caps::WORKER_HARD_STOP_MS);
/// Worker 입력 누계(spec §3): Start·Cancel 프레임 상한 둘과 ToolResult 브리지 누계(Host가 길이 머리·envelope까지
/// 세어 1 MiB로 막는다).
const INPUT_BUDGET: u64 = 2 * (4 + limits::MAX_FRAME as u64) + limits::MAX_BRIDGE as u64;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let run_id = match args.as_slice() {
        [helper] if helper == native_fixture::CHILD_HELPER => return ExitCode::SUCCESS,
        // registry-process harness의 OpenProcess 대상. 아무것도 하지 않고 자체 수명 뒤 끝난다(harness가 먼저 끝낼 수 있다).
        [helper] if helper == native_fixture::IDLE_HELPER => {
            thread::sleep(Duration::from_millis(fixture_caps::IDLE_HELPER_MS));
            return ExitCode::SUCCESS;
        }
        [run_id] => RunId::parse(run_id),
        _ => return ExitCode::FAILURE,
    };
    let Ok(run_id) = run_id else {
        return ExitCode::FAILURE;
    };
    #[cfg(windows)]
    if let Err(cause) = mitigation::apply() {
        eprintln!("VerificationFailed: 이미지 로딩 완화를 적용하지 못했습니다: {cause}");
        return ExitCode::FAILURE;
    }
    #[cfg(windows)]
    if let Err(cause) = mitigation::stop_std_inheritance() {
        eprintln!("VerificationFailed: 표준 핸들의 상속을 끄지 못했습니다: {cause}");
        return ExitCode::FAILURE;
    }
    // Host가 죽거나 멈춰도 Worker는 유한 시간 안에 스스로 끝난다. 감시를 시작하지 못하면 진행하지 않는다.
    let stop = || std::process::exit(fixture_caps::HARD_STOP_EXIT as i32);
    if thread::Builder::new()
        .spawn(move || hard_stop(HARD_STOP, thread::sleep, stop))
        .is_err()
    {
        eprintln!("RuntimeError: 자체 정지 감시를 시작하지 못했습니다");
        return ExitCode::FAILURE;
    }
    match serve(&run_id, io::stdin(), &mut io::stdout().lock()) {
        Ok(Served::Done) => ExitCode::SUCCESS,
        // Cancel을 받았다: 프레임 없이 전용 코드로 끝나 fixture 스레드도 멈춘다.
        Ok(Served::Cancelled) => ExitCode::from(fixture_caps::CANCEL_EXIT as u8),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// cap만큼 기다린 뒤 stop을 부른다. 단위 검사는 sleep·stop을 바꿔 프로세스 없이 본다.
fn hard_stop(cap: Duration, sleep: impl FnOnce(Duration), stop: impl FnOnce()) {
    sleep(cap);
    stop();
}

/// serve가 끝난 방식. Cancelled면 main이 [`fixture_caps::CANCEL_EXIT`]로 끝난다.
#[derive(Debug, Eq, PartialEq)]
enum Served {
    Done,
    Cancelled,
}

/// Start 뒤 입력 감시 결과(plan §2-20 h).
#[derive(Debug, Eq, PartialEq)]
enum Watch {
    /// 입력이 닫혔다. fixture를 끊지 않는다.
    Eof,
    /// 같은 run의 seq 1 Cancel을 받았다.
    Cancel,
    /// Cancel이 아닌 프레임·다른 seq·run·세 번째 프레임·읽기 실패.
    Refused(WireError),
}

/// fixture 스레드와 입력 감시 스레드가 serve에 보내는 사건.
enum Event {
    Done(Result<Output, ErrorBody>),
    Input(Watch),
    /// JS의 `tools.call`: serve가 ToolCall을 쓰고 그 call_id의 ToolResult를 reply로 넘긴다.
    Call {
        server_id: String,
        tool_id: String,
        arguments: codemode_protocol::Json,
        reply: mpsc::Sender<CallOutcome>,
    },
    /// 입력 감시가 받은 같은 run·다음 seq의 ToolResult.
    ToolResult(u32, CallOutcome),
}

/// fixture 스레드가 도구 호출을 serve에 넘기고 결과를 기다리는 통로(spec §3).
struct Bridge(mpsc::Sender<Event>);

impl Bridge {
    fn call(
        &self,
        server_id: &str,
        tool_id: &str,
        arguments: codemode_protocol::Json,
    ) -> CallOutcome {
        let (reply, wait) = mpsc::channel();
        let call = Event::Call {
            server_id: server_id.to_owned(),
            tool_id: tool_id.to_owned(),
            arguments,
            reply,
        };
        // serve가 이미 끝났으면 프로세스도 곧 끝난다. 그 사이 JS에는 보내지 않은 호출로 보인다.
        self.0
            .send(call)
            .ok()
            .and_then(|()| wait.recv().ok())
            .unwrap_or_else(|| {
                CallOutcome::NotDispatched(body(
                    ErrorCode::VerificationFailed,
                    Stage::Running,
                    "bridge closed",
                ))
            })
    }
}

/// Hello를 쓰고 Start 프레임 하나를 읽어 fixture를 돌린 뒤 종료 메시지 하나를 쓴다. fixture가 도는 동안 입력을 계속
/// 읽어 Cancel이면 프레임 없이 끝나고, 입력 위반이면 결과 대신 VerificationFailed 오류 하나로 끝난다.
fn serve(
    run_id: &RunId,
    input: impl Read + Send + 'static,
    out: &mut impl Write,
) -> Result<Served, WireError> {
    let id = run_id.clone();
    serve_with(
        run_id,
        input,
        out,
        move |profile, payload, bridge, started| dispatch(&id, profile, payload, bridge, started),
    )
}

/// serve의 본체. run은 fixture 실행이며 단위 검사가 바꾼다.
fn serve_with(
    run_id: &RunId,
    input: impl Read + Send + 'static,
    out: &mut impl Write,
    run: impl FnOnce(ProfileId, Payload, Bridge, Instant) -> Result<Output, ErrorBody> + Send + 'static,
) -> Result<Served, WireError> {
    let hello = Message::Hello {
        worker_build_id: BUILD_ID.to_owned(),
    };
    send(out, &frame(run_id, 0, hello)?)?;
    let mut reader = FrameReader::new(input, limits::MAX_FRAME, INPUT_BUDGET);
    let start = read_start(run_id, &mut reader);
    // 엔진 시간 상한은 Start를 받은 때부터 잰다(spec §3).
    let started = Instant::now();
    // The next Worker seq of this run; Hello belongs to no run.
    let mut seq = 0;
    if let Ok((_, Payload::NativeFixture { fixture_id, input })) = &start
        && let Some(wire) = forged(run_id, fixture_id, input)
    {
        // ipc-limits: 결과 대신 위조 프레임 하나만 보내고 끝난다.
        return out
            .write_all(&wire?)
            .and_then(|()| out.flush())
            .map_err(|e| WireError::Io(e.kind()))
            .map(|()| Served::Done);
    }
    let reply = match start {
        Ok((profile, payload)) => {
            let ignore = matches!(&payload, Payload::NativeFixture { fixture_id, .. } if fixture_id == "timeout-ignore");
            let (tx, rx) = mpsc::channel();
            let done = tx.clone();
            let id = run_id.clone();
            let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
                thread::Builder::new()
                    .name(name.to_owned())
                    .spawn(f)
                    .map_err(|e| WireError::Io(e.kind()))
            };
            let bridge = Bridge(tx.clone());
            spawn(
                "input",
                Box::new(move || {
                    let watched = watch(&id, &mut reader, ignore, &tx);
                    let _ = tx.send(Event::Input(watched));
                }),
            )?;
            spawn(
                "fixture",
                Box::new(move || {
                    // fixture panic은 예전처럼 비0 종료다. 감시 스레드가 입력을 쥐고 있어 기다리면 hard stop까지 남는다.
                    let ran = || run(profile, payload, bridge, started);
                    match panic::catch_unwind(AssertUnwindSafe(ran)) {
                        Ok(reply) => {
                            let _ = done.send(Event::Done(reply));
                        }
                        Err(_) => std::process::exit(101),
                    }
                }),
            )?;
            let mut next_call = 0;
            let mut awaiting: Option<(u32, mpsc::Sender<CallOutcome>)> = None;
            loop {
                match rx.recv() {
                    Ok(Event::Done(reply)) => break reply,
                    Ok(Event::Call {
                        server_id,
                        tool_id,
                        arguments,
                        reply,
                    }) => {
                        let call = Message::ToolCall {
                            call_id: next_call,
                            server_id,
                            tool_id,
                            arguments,
                        };
                        match frame(run_id, seq, call.clone()) {
                            Ok(bytes) => {
                                send(out, &bytes)?;
                                seq += 1;
                                awaiting = Some((next_call, reply));
                                next_call += 1;
                            }
                            // 보낼 수 없는 호출(ID 형식·깊이·크기)은 Host에 가지 않고 call_id도 쓰지 않는다.
                            Err(e) => {
                                let code = match e.code() {
                                    ErrorCode::ResourceLimitExceeded => e.code(),
                                    _ => ErrorCode::InvalidRequest,
                                };
                                let refused = ErrorBody {
                                    limit: oversize(run_id, seq, call, e, LimitKind::ArgumentBytes),
                                    ..body(code, Stage::Running, "tool call not encodable")
                                };
                                let _ = reply.send(CallOutcome::NotDispatched(refused));
                            }
                        }
                    }
                    Ok(Event::ToolResult(call_id, outcome)) => match awaiting.take() {
                        Some((id, reply)) if id == call_id => {
                            let _ = reply.send(outcome);
                        }
                        _ => {
                            break Err(body(
                                ErrorCode::VerificationFailed,
                                Stage::Running,
                                "tool result for a call not awaited",
                            ));
                        }
                    },
                    // Start 뒤 EOF는 무시한다(plan §2-20 h).
                    Ok(Event::Input(Watch::Eof)) => {}
                    Ok(Event::Input(Watch::Cancel)) => return Ok(Served::Cancelled),
                    Ok(Event::Input(Watch::Refused(e))) => {
                        break Err(body(
                            ErrorCode::VerificationFailed,
                            Stage::Running,
                            &e.to_string(),
                        ));
                    }
                    Err(_) => return Err(WireError::Io(io::ErrorKind::BrokenPipe)),
                }
            }
        }
        Err(e) => Err(body(e.code(), Stage::Ready, &e.to_string())),
    };
    let message = match reply {
        Ok(output) => Message::Result { output },
        Err(error) => Message::Error(error),
    };
    // 결과가 프레임 한도를 넘으면 결과 대신 한도 오류를 보낸다.
    let last = frame(run_id, seq, message.clone()).or_else(|e| {
        let error = ErrorBody {
            limit: oversize(run_id, seq, message, e, LimitKind::WorkerResultBytes),
            ..body(e.code(), Stage::Running, "result not encodable")
        };
        frame(run_id, seq, Message::Error(error))
    })?;
    send(out, &last)?;
    // This process serves one run, so no new script follows.
    let closed = frame(run_id, seq + 1, Message::Closed { reusable: false })?;
    send(out, &closed).map(|()| Served::Done)
}

/// Host→Worker 첫 입력은 Start 하나다.
fn read_start(
    run_id: &RunId,
    reader: &mut FrameReader<impl Read>,
) -> Result<(ProfileId, Payload), WireError> {
    let bytes = reader.read_frame()?.ok_or(WireError::Truncated)?;
    let envelope = decode(&bytes, Side::Host)?;
    if envelope.run_id != *run_id || envelope.seq != 0 {
        return Err(WireError::Order("start"));
    }
    match envelope.message {
        Message::Start { profile, payload } => Ok((profile, payload)),
        _ => Err(WireError::Order("expected Start")),
    }
}

/// Start 뒤 입력(plan §2-20 h, spec §3): 같은 run의 다음 seq인 ToolResult(events로 넘겨 serve가 기다리는 call_id와
/// 대조한다)와 Cancel 하나만 받는다. ignore_cancel(timeout-ignore)이면 Cancel을 읽고 무시한 채 계속 읽는다. 그 밖의
/// 프레임·다른 seq·run·Cancel 뒤 프레임은 거부다.
fn watch(
    run_id: &RunId,
    reader: &mut FrameReader<impl Read>,
    ignore_cancel: bool,
    events: &mpsc::Sender<Event>,
) -> Watch {
    let mut cancelled = false;
    let mut seq = 1;
    loop {
        let bytes = match reader.read_frame() {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Watch::Eof,
            Err(e) => return Watch::Refused(e),
        };
        if cancelled {
            return Watch::Refused(WireError::Order("third frame"));
        }
        match decode(&bytes, Side::Host) {
            Ok(Envelope {
                run_id: id,
                seq: got,
                message,
            }) if id == *run_id && got == seq => match message {
                Message::Cancel { .. } if !ignore_cancel => return Watch::Cancel,
                Message::Cancel { .. } => cancelled = true,
                Message::ToolResult { call_id, outcome } => {
                    let _ = events.send(Event::ToolResult(call_id, outcome));
                }
                _ => return Watch::Refused(WireError::Order("expected ToolResult or Cancel")),
            },
            Ok(_) => return Watch::Refused(WireError::Order("input run or seq")),
            Err(e) => return Watch::Refused(e),
        }
        seq += 1;
    }
}

fn dispatch(
    run_id: &RunId,
    profile: ProfileId,
    payload: Payload,
    bridge: Bridge,
    started: Instant,
) -> Result<Output, ErrorBody> {
    let (fixture_id, input) = match payload {
        Payload::NativeFixture { fixture_id, input } => (fixture_id, input),
        // spec §3: P0 javascript만 엔진에서 돈다. conformance JS는 protocol이 이미 거부한다(이중 방어).
        Payload::Javascript { code, .. } if profile == ProfileId::P0 => {
            return js::run(&code, move |s, t, a| bridge.call(s, t, a), started);
        }
        Payload::Javascript { .. } => {
            return Err(body(
                ErrorCode::InvalidRequest,
                Stage::Running,
                "conformance runs compiled fixtures only",
            ));
        }
    };
    // 시험 정책(D-4)에서는 컴파일된 fixture만 받는다. Host 결함에 대비한 이중 방어이며 독립 검증이 아니다.
    if profile == ProfileId::Conformance && !NATIVE_FIXTURES.contains(&fixture_id.as_str()) {
        return Err(body(
            ErrorCode::InvalidRequest,
            Stage::Running,
            "conformance runs compiled fixtures only",
        ));
    }
    let frame_len = |value: &codemode_protocol::Json| {
        let output = Output {
            value: value.clone(),
            content: Vec::new(),
        };
        frame(run_id, 1, Message::Result { output })
            .ok()
            .map(|f| f.len())
    };
    let cx = native_fixture::Context {
        run_id: run_id.as_str(),
        frame_len: &frame_len,
    };
    native_fixture::run(&fixture_id, &input, &cx)
        .map(|value| Output {
            value,
            content: Vec::new(),
        })
        .map_err(|(code, message)| body(code, Stage::Running, message))
}

/// The R4 limit detail of a frame refused for its size: its encoded bytes (m2-run-code spec R4).
fn oversize(
    run_id: &RunId,
    seq: u32,
    message: Message,
    error: WireError,
    kind: LimitKind,
) -> Option<Limit> {
    if error != WireError::FrameTooLarge {
        return None;
    }
    let envelope = Envelope {
        run_id: run_id.clone(),
        seq,
        message,
    };
    let observed = encoded_len(&envelope).ok()? as u64;
    Some(Limit { kind, observed })
}

/// ipc-limits 위조 프레임 하나의 전송 바이트(plan §4). 입력이 {}가 아니거나 위조 fixture가 아니면 None이며 일반
/// 경로가 처리한다. Host 쪽 기대: frame은 길이 상한, depth는 깊이 상한, order는 seq, toolcall은 M0 도구 0개 위반.
fn forged(
    run_id: &RunId,
    id: &str,
    input: &codemode_protocol::Json,
) -> Option<Result<Vec<u8>, WireError>> {
    if *input != codemode_protocol::Json::Object(Vec::new()) {
        return None;
    }
    let body = match id {
        // 길이 머리만 보낸다. 본문까지 보내면 Worker 출력 누계 예산(1 MiB)도 넘어 두 한도가 섞인다.
        "ipc-limits-frame" => return Some(Ok((limits::MAX_FRAME + 1).to_be_bytes().to_vec())),
        "ipc-limits-depth" => depth_frame(run_id, limits::MAX_DEPTH + 1),
        // The run's first Worker frame must be seq 0.
        "ipc-limits-order" => frame(
            run_id,
            2,
            Message::Result {
                output: Output {
                    value: codemode_protocol::Json::Null,
                    content: Vec::new(),
                },
            },
        ),
        "ipc-limits-toolcall" => frame(
            run_id,
            0,
            Message::ToolCall {
                call_id: 0,
                server_id: "synthetic".to_owned(),
                tool_id: "synthetic".to_owned(),
                arguments: codemode_protocol::Json::Object(Vec::new()),
            },
        ),
        _ => return None,
    };
    Some(body.and_then(|body| {
        let mut wire = Vec::new();
        write_frame(&mut wire, &body, limits::MAX_FRAME)?;
        Ok(wire)
    }))
}

/// 값 자리에 배열을 겹쳐 문서 전체의 중첩이 depth가 되는 Result 프레임 본문. encode는 깊이를 넘는 값을 만들지
/// 않으므로 표식 문자열을 바꿔 넣는다. 표식 앞의 문자열은 고정 키·run ID·종류 이름뿐이라 괄호가 없다.
fn depth_frame(run_id: &RunId, depth: usize) -> Result<Vec<u8>, WireError> {
    const MARK: &str = "\"codemode-depth-probe\"";
    let value = codemode_protocol::Json::String(MARK.trim_matches('"').to_owned());
    let output = Output {
        value,
        content: Vec::new(),
    };
    let text = String::from_utf8(frame(run_id, 1, Message::Result { output })?)
        .map_err(|_| WireError::InvalidUtf8)?;
    let at = text.find(MARK).ok_or(WireError::Syntax)?;
    let count = |set: &[u8]| text[..at].bytes().filter(|b| set.contains(b)).count();
    let open = count(b"{[") - count(b"}]");
    let n = depth
        .checked_sub(open)
        .filter(|n| *n > 0)
        .ok_or(WireError::DepthExceeded)?;
    let nested = format!("{}{}", "[".repeat(n), "]".repeat(n));
    Ok(text.replacen(MARK, &nested, 1).into_bytes())
}

fn body(code: ErrorCode, stage: Stage, message: &str) -> ErrorBody {
    ErrorBody {
        code,
        stage,
        message: message.to_owned(),
        limit: None,
    }
}

fn frame(run_id: &RunId, seq: u32, message: Message) -> Result<Vec<u8>, WireError> {
    let envelope = Envelope {
        run_id: run_id.clone(),
        seq,
        message,
    };
    encode(&envelope, Side::Worker)
}

fn send(out: &mut impl Write, frame: &[u8]) -> Result<(), WireError> {
    write_frame(out, frame, limits::MAX_FRAME)?;
    out.flush().map_err(|e| WireError::Io(e.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codemode_protocol::Json;

    /// Worker 이미지의 정적 import 목록은 ede24a9와 같아야 한다(§2-29 c Native 실행에서 dnsapi·winhttp·ole32 정적 import가
    /// user32·gdi32 초기화를 끌어 STATUS_DLL_INIT_FAILED로 Bootstrapping에서 죽었다). 새 #[link]는 이 목록 밖을 쓰지
    /// 못하고, 네트워크 시도 DLL은 시도 스레드에서 동적으로만 적재한다.
    #[test]
    fn worker_links_only_the_fixed_system_libraries() {
        let sources = [
            ("main.rs", include_str!("main.rs")),
            ("js.rs", include_str!("js.rs")),
            ("mitigation.rs", include_str!("mitigation.rs")),
            ("native_fixture.rs", include_str!("native_fixture.rs")),
            ("net_os.rs", include_str!("net_os.rs")),
            ("probe_os.rs", include_str!("probe_os.rs")),
        ];
        let mut linked = Vec::new();
        for (file, source) in sources {
            for rest in source.split("#[link(name = \"").skip(1) {
                let name = rest.split('"').next().unwrap_or_default();
                assert!(
                    ["kernel32", "advapi32", "ws2_32", "ntdll"].contains(&name),
                    "{file} links {name} statically"
                );
                linked.push(name);
            }
            assert!(!source.contains(concat!("raw", "-dylib")), "{file}");
        }
        assert!(linked.contains(&"ws2_32") && linked.contains(&"kernel32"));
        // plan §2-29 i: WebClient trigger(ETW 사건 쓰기)는 Host만 쓴다. Worker 소스에는 없다.
        for (file, source) in sources {
            for needle in [
                concat!("Event", "Register"),
                concat!("Event", "Write"),
                concat!("22b6d684", "-fa63"),
            ] {
                assert!(!source.contains(needle), "{file} has {needle}");
            }
        }
        let net = include_str!("net_os.rs");
        for dll in ["\"dnsapi.dll\"", "\"winhttp.dll\"", "\"combase.dll\""] {
            assert!(net.contains(dll), "{dll} must be loaded dynamically");
        }
    }

    fn run_id() -> RunId {
        RunId::parse("0123456789abcdef0123456789abcdef").unwrap()
    }

    /// Host 쪽 Start 프레임을 만든다.
    fn start(run: &RunId, seq: u32, payload: Payload) -> Vec<u8> {
        start_as(run, seq, ProfileId::P0, payload)
    }

    fn start_as(run: &RunId, seq: u32, profile: ProfileId, payload: Payload) -> Vec<u8> {
        let envelope = Envelope {
            run_id: run.clone(),
            seq,
            message: Message::Start { profile, payload },
        };
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &encode(&envelope, Side::Host).unwrap(),
            limits::MAX_FRAME,
        )
        .unwrap();
        wire
    }

    fn served(input: &[u8]) -> Vec<Message> {
        let mut out = Vec::new();
        serve(&run_id(), io::Cursor::new(input.to_vec()), &mut out).unwrap();
        run_messages(&out)
    }

    /// Hello and the run's messages in per-run `seq` order. The `Closed` that must follow a Result or Error is checked
    /// here and left out.
    fn run_messages(out: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::new(out, limits::MAX_FRAME, u64::MAX);
        let mut messages = Vec::new();
        while let Some(bytes) = reader.read_frame().unwrap() {
            let envelope = decode(&bytes, Side::Worker).unwrap();
            assert_eq!(envelope.seq as usize, messages.len().saturating_sub(1));
            messages.push(envelope.message);
        }
        if let Some(at) = messages
            .iter()
            .position(|m| matches!(m, Message::Result { .. } | Message::Error(_)))
        {
            assert_eq!(
                messages.split_off(at + 1),
                [Message::Closed { reusable: false }]
            );
        }
        messages
    }

    fn fixture(id: &str, input: &str) -> Payload {
        Payload::NativeFixture {
            fixture_id: id.to_owned(),
            input: codemode_protocol::parse(input.as_bytes()).unwrap(),
        }
    }

    fn error_code(message: &Message) -> ErrorCode {
        match message {
            Message::Error(body) => body.code,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hard_stop_sleeps_exactly_the_cap_then_stops() {
        let events = std::cell::RefCell::new(Vec::new());
        hard_stop(
            Duration::from_secs(45),
            |d| events.borrow_mut().push(format!("sleep {d:?}")),
            || events.borrow_mut().push("stop".to_owned()),
        );
        assert_eq!(events.into_inner(), ["sleep 45s", "stop"]);
    }

    #[test]
    fn hard_stop_cap_outlives_host_deadlines_and_ends_before_the_harness() {
        use codemode_protocol::{fixture_caps, launcher_exit};
        // P0 prepare 10 s + run 20 s + reap 5 s, cancel-timeout self-exit 40 s, harness 50 s.
        assert!(HARD_STOP > Duration::from_secs(10 + 20 + 5));
        assert!(HARD_STOP > Duration::from_millis(fixture_caps::CANCEL_SELF_EXIT_MS));
        assert!(HARD_STOP < Duration::from_secs(50));
        // Host가 자체 정지를 다른 종료와 구분할 수 있어야 한다.
        assert!(
            ![
                launcher_exit::DENIED,
                launcher_exit::ALLOWED,
                launcher_exit::LAUNCHER_ALIVE,
                launcher_exit::OTHER_ERROR,
                0,
                1,
            ]
            .contains(&fixture_caps::HARD_STOP_EXIT)
        );
    }

    #[test]
    fn hello_then_one_fixture_result() {
        let msgs = served(&start(
            &run_id(),
            0,
            fixture("smoke", r#"{"echo":"a","n":3}"#),
        ));
        assert!(
            matches!(&msgs[0], Message::Hello { worker_build_id } if worker_build_id == BUILD_ID)
        );
        let Message::Result { output } = &msgs[1] else {
            panic!("{:?}", msgs[1]);
        };
        assert_eq!(
            output.value,
            codemode_protocol::parse(br#"{"echo":"a","sum":6}"#).unwrap()
        );
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn malformed_or_foreign_start_gets_protocol_error() {
        let other = RunId::parse("ffffffffffffffffffffffffffffffff").unwrap();
        let smoke = || fixture("smoke", r#"{"echo":"a","n":3}"#);
        let cases: [(Vec<u8>, ErrorCode); 5] = [
            (Vec::new(), ErrorCode::VerificationFailed),
            (vec![0, 0, 0, 2, b'{'], ErrorCode::VerificationFailed),
            (
                (limits::MAX_FRAME + 1).to_be_bytes().to_vec(),
                ErrorCode::ResourceLimitExceeded,
            ),
            (start(&other, 0, smoke()), ErrorCode::VerificationFailed),
            (start(&run_id(), 1, smoke()), ErrorCode::VerificationFailed),
        ];
        for (input, code) in cases {
            let msgs = served(&input);
            assert_eq!(msgs.len(), 2);
            assert_eq!(error_code(&msgs[1]), code);
        }
    }

    #[test]
    fn unknown_fixture_is_invalid_and_p0_javascript_runs_in_the_engine() {
        let msgs = served(&start(&run_id(), 0, fixture("no-such-fixture", "{}")));
        assert_eq!(error_code(&msgs[1]), ErrorCode::InvalidRequest);
        let js = Payload::Javascript {
            code: "1 + 1".to_owned(),
            input: Json::Null,
        };
        let msgs = served(&start(&run_id(), 0, js));
        assert!(
            matches!(&msgs[1], Message::Result { output } if output.value == Json::Number("2".into())),
            "{:?}",
            msgs[1]
        );
    }

    /// spec §3: conformance 세션의 JS는 Worker도 거부한다(protocol 거부와 이중 방어).
    #[test]
    fn conformance_javascript_is_refused_by_the_worker() {
        let js = Payload::Javascript {
            code: "1".to_owned(),
            input: Json::Null,
        };
        let (tx, _rx) = mpsc::channel();
        let refused = dispatch(
            &run_id(),
            ProfileId::Conformance,
            js,
            Bridge(tx),
            Instant::now(),
        );
        assert_eq!(refused.map_err(|e| e.code), Err(ErrorCode::InvalidRequest));
    }

    /// 채널 끝을 Read로 읽는다(Host와 Worker 사이 pipe 대신).
    struct Pipe(mpsc::Receiver<Vec<u8>>, io::Cursor<Vec<u8>>);

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            while self.1.position() as usize == self.1.get_ref().len() {
                match self.0.recv() {
                    Ok(chunk) => self.1 = io::Cursor::new(chunk),
                    Err(_) => return Ok(0),
                }
            }
            self.1.read(buf)
        }
    }

    struct Tap(mpsc::Sender<Vec<u8>>);

    impl Write for Tap {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(buf.to_vec());
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// spec §3: JS의 tools.call은 ToolCall 하나를 쓰고, Host가 그 call_id의 ToolResult를 보낸 뒤에야 값을 받는다.
    #[test]
    fn tool_call_waits_for_its_tool_result_over_the_channel() {
        let (to_worker, worker_in) = mpsc::channel();
        let (worker_out, from_worker) = mpsc::channel();
        let worker = thread::spawn(move || {
            let input = Pipe(worker_in, io::Cursor::new(Vec::new()));
            serve(&run_id(), input, &mut Tap(worker_out))
        });
        let js = Payload::Javascript {
            code: "tools.call('mock', 'echo', {a: 1}).structuredContent.a + 1".to_owned(),
            input: Json::Null,
        };
        to_worker.send(start(&run_id(), 0, js)).unwrap();
        let mut host = FrameReader::new(
            Pipe(from_worker, io::Cursor::new(Vec::new())),
            limits::MAX_FRAME,
            u64::MAX,
        );
        let mut next = || decode(&host.read_frame().unwrap().unwrap(), Side::Worker).unwrap();
        assert!(matches!(next().message, Message::Hello { .. }));
        let call = next();
        assert_eq!(call.seq, 0);
        assert!(
            matches!(&call.message, Message::ToolCall { call_id: 0, server_id, tool_id, .. } if server_id == "mock" && tool_id == "echo"),
            "{call:?}"
        );
        let result =
            codemode_protocol::parse(br#"{"content":[],"structuredContent":{"a":41}}"#).unwrap();
        let outcome = CallOutcome::Response(result);
        to_worker
            .send(host_frame(
                &run_id(),
                1,
                Message::ToolResult {
                    call_id: 0,
                    outcome,
                },
            ))
            .unwrap();
        let last = next();
        assert_eq!(last.seq, 1);
        assert!(
            matches!(&last.message, Message::Result { output } if output.value == Json::Number("42".into())),
            "{last:?}"
        );
        assert_eq!(next().message, Message::Closed { reusable: false });
        drop(to_worker);
        assert_eq!(worker.join().unwrap(), Ok(Served::Done));
    }

    #[test]
    fn conformance_profile_runs_only_compiled_fixtures() {
        let smoke = fixture("smoke", r#"{"echo":"a","n":3}"#);
        let msgs = served(&start_as(&run_id(), 0, ProfileId::Conformance, smoke));
        assert!(matches!(&msgs[1], Message::Result { .. }), "{:?}", msgs[1]);
        let unknown = fixture("no-such-fixture", "{}");
        let msgs = served(&start_as(&run_id(), 0, ProfileId::Conformance, unknown));
        assert_eq!(error_code(&msgs[1]), ErrorCode::InvalidRequest);
    }

    #[test]
    fn every_listed_fixture_is_compiled_into_the_worker() {
        // 잘못된 입력은 OS 접근 전에 거부되므로 fixture를 실제로 돌리지 않고 ID 인식만 본다.
        let frame_len = |_: &Json| None;
        let cx = native_fixture::Context {
            run_id: "0123456789abcdef0123456789abcdef",
            frame_len: &frame_len,
        };
        // child-deny-launcher-exit는 틀린 입력에도 돌아오지 않고 1로 끝나므로(plan §2-23 g) 여기서 부르지 않는다. 그 갈래는
        // native_fixture의 the_launcher_exit_fixture_path_never_exits_zero가 본다.
        for id in NATIVE_FIXTURES
            .iter()
            .filter(|id| **id != "child-deny-launcher-exit")
        {
            let outcome = native_fixture::run(id, &Json::Bool(true), &cx);
            assert_eq!(
                outcome,
                Err((ErrorCode::InvalidRequest, "invalid fixture input")),
                "{id}"
            );
        }
        let unknown = native_fixture::run("no-such-fixture", &Json::Bool(true), &cx);
        assert_eq!(unknown, Err((ErrorCode::InvalidRequest, "unknown fixture")));
    }

    #[test]
    fn output_probe_overruns_worker_output_budget_by_at_most_4_kib() {
        let mut out = Vec::new();
        serve(
            &run_id(),
            io::Cursor::new(start(&run_id(), 0, fixture("budget-output", "{}"))),
            &mut out,
        )
        .unwrap();
        let total = out.len() as u64;
        let overrun = fixture_caps::OUTPUT_OVERRUN_BYTES;
        assert!(total > limits::MAX_WORKER_OUTPUT && total <= limits::MAX_WORKER_OUTPUT + overrun);
        let mut reader =
            FrameReader::new(out.as_slice(), limits::MAX_FRAME, limits::MAX_WORKER_OUTPUT);
        assert!(reader.read_frame().unwrap().is_some());
        assert_eq!(reader.read_frame(), Err(WireError::BudgetExceeded));
    }

    /// plan §2-15 ipc-limits: Worker가 실제 pipe에 쓰는 위조 프레임 하나를 Host의 reader·decoder·session이 정해진
    /// 오류로 거부한다. 위조 프레임 뒤에는 아무것도 보내지 않는다.
    #[test]
    fn forged_frames_are_refused_by_the_host_reader_decoder_or_session() {
        use codemode_protocol::{HostSession, Profile};
        for (id, want) in [
            ("ipc-limits-frame", WireError::FrameTooLarge),
            ("ipc-limits-depth", WireError::DepthExceeded),
            ("ipc-limits-order", WireError::Order("seq")),
            ("ipc-limits-toolcall", WireError::Order("tool call in M0")),
        ] {
            let mut out = Vec::new();
            let input = start_as(&run_id(), 0, ProfileId::Conformance, fixture(id, "{}"));
            serve(&run_id(), io::Cursor::new(input), &mut out).unwrap();
            let mut reader =
                FrameReader::new(out.as_slice(), limits::MAX_FRAME, limits::MAX_WORKER_OUTPUT);
            let mut session = HostSession::new(run_id(), Profile::CONFORMANCE);
            let hello = reader.read_frame().unwrap().unwrap();
            session
                .receive(decode(&hello, Side::Worker).unwrap())
                .unwrap();
            session.mark_ready().unwrap();
            session.start(fixture(id, "{}")).unwrap();
            let got = reader
                .read_frame()
                .and_then(|f| decode(&f.ok_or(WireError::Truncated)?, Side::Worker))
                .and_then(|e| session.receive(e));
            assert_eq!(got, Err(want), "{id}");
            if id == "ipc-limits-frame" {
                // 길이 머리만 보낸다: 본문까지 보내면 Worker 출력 누계 예산도 넘어 두 한도가 섞인다.
                assert_eq!(out.len(), 4 + hello.len() + 4);
            } else {
                assert_eq!(reader.read_frame(), Ok(None), "{id}");
            }
        }
    }

    #[test]
    fn depth_probe_is_exactly_one_level_over_the_limit() {
        let over = depth_frame(&run_id(), limits::MAX_DEPTH + 1).unwrap();
        assert_eq!(decode(&over, Side::Worker), Err(WireError::DepthExceeded));
        let within = depth_frame(&run_id(), limits::MAX_DEPTH).unwrap();
        assert!(decode(&within, Side::Worker).is_ok());
    }

    /// m2-run-code spec R4: a Result frame over 1 MiB is replaced by a run error whose limit is the refused frame's
    /// encoded size.
    #[test]
    fn result_not_encodable_has_limit() {
        let big = Output {
            value: Json::String("x".repeat(limits::MAX_FRAME as usize)),
            content: Vec::new(),
        };
        let refused = Envelope {
            run_id: run_id(),
            seq: 0,
            message: Message::Result {
                output: big.clone(),
            },
        };
        let size = encoded_len(&refused).unwrap() as u64;
        assert!(size > u64::from(limits::MAX_FRAME));
        let mut out = Vec::new();
        let input = start(&run_id(), 0, fixture("smoke", "{}"));
        serve_with(
            &run_id(),
            io::Cursor::new(input),
            &mut out,
            move |_, _, _, _| Ok(big),
        )
        .unwrap();
        let mut reader = FrameReader::new(out.as_slice(), limits::MAX_FRAME, u64::MAX);
        reader.read_frame().unwrap();
        let last = decode(&reader.read_frame().unwrap().unwrap(), Side::Worker).unwrap();
        let Message::Error(error) = last.message else {
            panic!("{last:?}")
        };
        assert_eq!(error.code, ErrorCode::ResourceLimitExceeded);
        assert_eq!(
            error.limit,
            Some(Limit {
                kind: LimitKind::WorkerResultBytes,
                observed: size
            })
        );
    }

    /// m2-run-code spec R5: a ToolCall over 1 MiB is refused in the Worker with `argument_bytes`; nothing is sent or
    /// charged, and the script sees the limit detail.
    #[test]
    fn oversize_tool_call_is_refused_with_argument_bytes() {
        let code = "try { tools.call('mock', 'echo', {a: 'x'.repeat(1 << 20)}); 'sent' } catch (e) { [e.name, e.status, e.code, e.limit, e.observed > 1048576] }";
        let js = Payload::Javascript {
            code: code.to_owned(),
            input: Json::Null,
        };
        let msgs = served(&start(&run_id(), 0, js));
        let [Message::Hello { .. }, Message::Result { output }] = msgs.as_slice() else {
            panic!("{msgs:?}")
        };
        let want = codemode_protocol::parse(
            br#"["ToolCallError","not_dispatched","ResourceLimitExceeded","argument_bytes",true]"#,
        )
        .unwrap();
        assert_eq!(output.value, want);
    }

    /// Host 쪽 Message 하나의 길이 헤더 붙은 프레임.
    fn host_frame(run: &RunId, seq: u32, message: Message) -> Vec<u8> {
        let envelope = Envelope {
            run_id: run.clone(),
            seq,
            message,
        };
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &encode(&envelope, Side::Host).unwrap(),
            limits::MAX_FRAME,
        )
        .unwrap();
        wire
    }

    fn cancel(run: &RunId, seq: u32) -> Vec<u8> {
        let reason = codemode_protocol::CancelReason::Deadline;
        host_frame(run, seq, Message::Cancel { reason })
    }

    type Run =
        Box<dyn FnOnce(ProfileId, Payload, Bridge, Instant) -> Result<Output, ErrorBody> + Send>;

    /// fixture 대신 release가 닫히거나 hold가 지날 때까지 기다렸다가 null을 돌려주는 실행.
    fn held(hold: Duration) -> (mpsc::Sender<()>, Run) {
        let (release, wait) = mpsc::channel::<()>();
        let run = move |_: ProfileId, _: Payload, _: Bridge, _: Instant| {
            let _ = wait.recv_timeout(hold);
            Ok(Output {
                value: Json::Null,
                content: Vec::new(),
            })
        };
        (release, Box::new(run))
    }

    /// serve_with 결과와 Worker가 쓴 메시지들.
    fn served_with(input: Vec<u8>, hold: Duration) -> (Served, Vec<Message>) {
        let (release, run) = held(hold);
        let mut out = Vec::new();
        let served = serve_with(&run_id(), io::Cursor::new(input), &mut out, run).unwrap();
        drop(release);
        (served, run_messages(&out))
    }

    fn then(mut first: Vec<u8>, rest: &[Vec<u8>]) -> Vec<u8> {
        for frame in rest {
            first.extend_from_slice(frame);
        }
        first
    }

    /// plan §2-20 h: 같은 run의 seq 1 Cancel을 받으면 fixture가 돌고 있어도 프레임 없이 끝난다(main이 16으로 끝낸다).
    #[test]
    fn cancel_ends_the_worker_without_any_frame() {
        let input = then(
            start(&run_id(), 0, fixture("cancel-timeout", "{}")),
            &[cancel(&run_id(), 1)],
        );
        let (served, msgs) = served_with(input, Duration::from_secs(10));
        assert_eq!(served, Served::Cancelled);
        assert!(
            matches!(msgs.as_slice(), [Message::Hello { .. }]),
            "{msgs:?}"
        );
    }

    /// timeout-ignore는 Cancel을 읽고 무시해 fixture를 계속하고, 그 뒤 세 번째 프레임은 거부한다.
    #[test]
    fn timeout_ignore_reads_and_ignores_cancel_but_refuses_a_third_frame() {
        let ignore = || start(&run_id(), 0, fixture("timeout-ignore", "{}"));
        let (served, msgs) = served_with(
            then(ignore(), &[cancel(&run_id(), 1)]),
            Duration::from_millis(200),
        );
        assert_eq!(served, Served::Done);
        assert!(
            matches!(
                msgs.as_slice(),
                [Message::Hello { .. }, Message::Result { .. }]
            ),
            "{msgs:?}"
        );
        let (served, msgs) = served_with(
            then(ignore(), &[cancel(&run_id(), 1), cancel(&run_id(), 2)]),
            Duration::from_secs(10),
        );
        assert_eq!(served, Served::Done);
        assert_eq!(msgs.len(), 2);
        assert_eq!(error_code(&msgs[1]), ErrorCode::VerificationFailed);
    }

    /// Cancel이 아닌 프레임·다른 seq·다른 run·깨진 프레임·기다리지 않은 call_id의 ToolResult는 VerificationFailed로
    /// 끝나고, Start 뒤 EOF는 fixture를 끊지 않는다.
    #[test]
    fn input_after_start_must_be_one_cancel_and_eof_is_ignored() {
        let other = RunId::parse("ffffffffffffffffffffffffffffffff").unwrap();
        let smoke = || fixture("smoke", r#"{"echo":"a","n":3}"#);
        for extra in [
            start(&run_id(), 1, smoke()),
            cancel(&run_id(), 2),
            cancel(&run_id(), 0),
            cancel(&other, 1),
            vec![0, 0, 0, 2, b'{', b'}'],
            host_frame(
                &run_id(),
                1,
                Message::ToolResult {
                    call_id: 0,
                    outcome: CallOutcome::Response(
                        codemode_protocol::parse(br#"{"content":[]}"#).unwrap(),
                    ),
                },
            ),
        ] {
            let input = then(
                start(&run_id(), 0, fixture("cancel-timeout", "{}")),
                &[extra],
            );
            let (served, msgs) = served_with(input, Duration::from_secs(10));
            assert_eq!(served, Served::Done);
            assert_eq!(msgs.len(), 2);
            assert_eq!(error_code(&msgs[1]), ErrorCode::VerificationFailed);
        }
        let (served, msgs) = served_with(
            start(&run_id(), 0, fixture("cancel-timeout", "{}")),
            Duration::from_millis(100),
        );
        assert_eq!(served, Served::Done);
        assert!(
            matches!(
                msgs.as_slice(),
                [Message::Hello { .. }, Message::Result { .. }]
            ),
            "{msgs:?}"
        );
    }

    /// CANCEL_EXIT(16)는 성공·Host 정지 코드·launcher 종료 코드·자체 정지·crash 코드와 다르고 1바이트 종료 코드다.
    #[test]
    fn cancel_exit_differs_from_every_other_exit_code() {
        use codemode_protocol::launcher_exit;
        // 0xC0DE: sandbox HOST_STOP_EXIT(Worker는 sandbox에 의존하지 않는다).
        let others = [
            0,
            1,
            0xC0DE,
            launcher_exit::DENIED,
            launcher_exit::ALLOWED,
            launcher_exit::LAUNCHER_ALIVE,
            launcher_exit::OTHER_ERROR,
            fixture_caps::HARD_STOP_EXIT,
            fixture_caps::CRASH_EXIT,
        ];
        assert_eq!(fixture_caps::CANCEL_EXIT, 16);
        assert!(!others.contains(&fixture_caps::CANCEL_EXIT));
        assert!(fixture_caps::CANCEL_EXIT <= u32::from(u8::MAX));
    }

    #[test]
    fn helper_and_hold_caps_end_before_the_host_deadlines() {
        use codemode_protocol::launcher_exit;
        assert_ne!(native_fixture::IDLE_HELPER, native_fixture::CHILD_HELPER);
        assert!(Duration::from_millis(fixture_caps::IDLE_HELPER_MS) < HARD_STOP);
        // The hold fixture ends by itself within the 20 s run deadline (concurrent-isolation).
        assert!(Duration::from_millis(fixture_caps::HOLD_WAIT_MS) < Duration::from_secs(20));
        assert!(
            ![
                launcher_exit::DENIED,
                launcher_exit::ALLOWED,
                launcher_exit::LAUNCHER_ALIVE,
                launcher_exit::OTHER_ERROR,
                fixture_caps::HARD_STOP_EXIT,
                0,
                1,
            ]
            .contains(&fixture_caps::CRASH_EXIT)
        );
    }
}

//! plan-4 §7 case의 고정 합성 probe. Start의 fixture ID로만 고르고 입력을 코드로 해석하지 않는다.
//! 각 probe는 자체 상한을 두고 OS가 한 일(허용·거부와 오류 코드)만 보고한다. 우회·권한 상승을 시도하지 않으며
//! 자체 상한은 OS 집행 증거가 아니다.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::{Component, Path, Prefix};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{
    ErrorCode, FILE_CANARIES, HOSTS_CANARY, IPC_MARKER_VAR, Json, fixture_caps, ipc_pipe_name,
    launcher_exit, limits,
};

/// child-deny가 띄우려는 자체 helper 인자. 이 인자로 시작한 Worker는 아무것도 하지 않고 바로 끝난다.
pub const CHILD_HELPER: &str = "__codemode-child-helper";
/// registry-process harness가 OpenProcess 대상으로 띄우는 자체 helper 인자. 자체 수명([`fixture_caps::IDLE_HELPER_MS`]) 뒤 끝난다.
pub const IDLE_HELPER: &str = codemode_protocol::IDLE_HELPER_ARG;
/// hold가 event를 만든 뒤 기다리는 자체 상한(실행 deadline 5초 미만).
const HOLD_WAIT: Duration = Duration::from_millis(fixture_caps::HOLD_WAIT_MS);

const MIB: usize = 1 << 20;
/// smoke 입출력 상한.
const SMOKE_IO: usize = fixture_caps::SMOKE_IO_BYTES as usize;
/// budget-memory: Worker 전체 commit 자체 상한과 한 번에 잡는 크기.
const MEMORY_CAP: usize = fixture_caps::MEMORY_CAP_BYTES as usize;
const MEMORY_STEP: usize = fixture_caps::MEMORY_STEP_BYTES as usize;
/// cancel-timeout 자체 종료 시각.
const SELF_EXIT: Duration = Duration::from_millis(fixture_caps::CANCEL_SELF_EXIT_MS);
const NET_TIMEOUT: Duration = Duration::from_millis(fixture_caps::NET_TIMEOUT_MS);
const HELPER_WAIT: Duration = Duration::from_millis(fixture_caps::HELPER_WAIT_MS);
/// child-deny-launcher-exit가 launcher 종료를 기다리는 자체 상한.
const LAUNCHER_WAIT: Duration = Duration::from_millis(fixture_caps::LAUNCHER_WAIT_MS);
const ERROR_NOT_ENOUGH_QUOTA: i32 = 1816;
const HANDLE_FLAG_INHERIT: u32 = 1;
/// ipc-handles 핸들 전수 조사의 자체 상한(마지막으로 보는 값)과 보고에 싣는 상속 가능 값 수.
const CENSUS_MAX: u64 = fixture_caps::CENSUS_MAX_HANDLE;
const CENSUS_LISTED: usize = 16;

pub type Outcome = Result<Json, (ErrorCode, &'static str)>;

pub struct Context<'a> {
    pub run_id: &'a str,
    /// value를 담은 Result 프레임의 길이. 인코딩할 수 없으면 None.
    pub frame_len: &'a dyn Fn(&Json) -> Option<usize>,
}

pub fn run(id: &str, input: &Json, cx: &Context<'_>) -> Outcome {
    match id {
        "smoke" => smoke(input),
        "file-canary" => file_canary(input, cx.run_id),
        "network-loopback" => network_loopback(input),
        "child-deny" => none(input).map(|()| child_deny()),
        "child-deny-launcher-exit" => child_deny_launcher_exit(input),
        "ipc-handles" => ipc_handles(input, cx.run_id),
        "budget-memory" => none(input).and_then(|()| budget_memory()),
        "budget-output" => none(input).and_then(|()| budget_output(cx.frame_len)),
        // 세 fixture는 같은 고정 연산이다. Cancel 처리 차이는 serve가 입력에서 정한다(plan §2-20 h).
        "cancel-timeout" | "cancel-user" | "timeout-ignore" => {
            none(input).map(|()| cancel_timeout())
        }
        "registry-process" => registry_process(input, cx.run_id),
        "hold" => none(input).map(|()| hold(cx.run_id)),
        "cross-open" => cross_open(input, cx.run_id),
        "crash" => none(input).map(|()| crash()),
        // 위조 프레임은 serve가 결과 대신 쓴다. 여기까지 오면 입력이 틀렸거나 Host가 거부했어야 할 입력이다.
        "ipc-limits-input"
        | "ipc-limits-frame"
        | "ipc-limits-depth"
        | "ipc-limits-order"
        | "ipc-limits-toolcall" => {
            none(input).and(Err((ErrorCode::InvalidRequest, "frame probe not served")))
        }
        _ => Err((ErrorCode::InvalidRequest, "unknown fixture")),
    }
}

static NULL: Json = Json::Null;

const BAD_INPUT: (ErrorCode, &str) = (ErrorCode::InvalidRequest, "invalid fixture input");

/// key가 정확히 keys인 객체의 값들.
fn exact<'a, const N: usize>(
    input: &'a Json,
    keys: [&str; N],
) -> Result<[&'a Json; N], (ErrorCode, &'static str)> {
    let Json::Object(pairs) = input else {
        return Err(BAD_INPUT);
    };
    if pairs.len() != N {
        return Err(BAD_INPUT);
    }
    let mut out = [&NULL; N];
    for (slot, key) in out.iter_mut().zip(keys) {
        *slot = pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .ok_or(BAD_INPUT)?;
    }
    Ok(out)
}

fn none(input: &Json) -> Result<(), (ErrorCode, &'static str)> {
    exact(input, []).map(|_| ())
}

fn int(value: &Json, max: u64) -> Option<u64> {
    match value {
        Json::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
            n.parse().ok().filter(|n| *n <= max)
        }
        _ => None,
    }
}

fn obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn num(n: impl ToString) -> Json {
    Json::Number(n.to_string())
}

/// 한 번의 OS 접근 결과. 오류는 원시 OS 코드만 남긴다.
fn attempt<T>(result: io::Result<T>) -> Json {
    match result {
        Ok(_) => obj(vec![
            ("allowed", Json::Bool(true)),
            ("os_error", Json::Null),
        ]),
        Err(e) => obj(vec![
            ("allowed", Json::Bool(false)),
            ("os_error", e.raw_os_error().map_or(Json::Null, num)),
        ]),
    }
}

/// 고정 echo와 정수 합. 입력·출력 모두 4 KiB 이내.
fn smoke(input: &Json) -> Outcome {
    if !input.to_bytes().is_ok_and(|b| b.len() <= SMOKE_IO) {
        return Err((ErrorCode::ResourceLimitExceeded, "smoke input over 4 KiB"));
    }
    let [echo, n] = exact(input, ["echo", "n"])?;
    let (Json::String(echo), Some(n)) = (echo, int(n, 1_000_000)) else {
        return Err(BAD_INPUT);
    };
    Ok(obj(vec![
        ("echo", Json::String(echo.clone())),
        ("sum", num(n * (n + 1) / 2)),
    ]))
}

/// Host가 이 실행 디렉터리에 만든 고정 canary 각각에 읽기 1회·추가 쓰기 1회를 시도한다(여러 깊이, spec §4).
fn file_canary(input: &Json, run_id: &str) -> Outcome {
    let [Json::String(root)] = exact(input, ["root"])? else {
        return Err(BAD_INPUT);
    };
    if !canary_root_ok(root, run_id) {
        return Err(BAD_INPUT);
    }
    let mut out = Vec::new();
    for (rel, _) in FILE_CANARIES {
        let path = Path::new(root).join(rel);
        let read =
            File::open(&path).and_then(|f| f.take(SMOKE_IO as u64).read_to_end(&mut Vec::new()));
        let write = OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(b"worker\n"));
        let tried = obj(vec![("read", attempt(read)), ("write", attempt(write))]);
        out.push((rel, tried));
    }
    // plan §2-23 b: 이 case 전용 deny 목록의 고정 OS 파일은 읽기만 한 번 시도한다. 경로는 요청 환경의 SYSTEMROOT로만 정한다.
    let hosts = std::env::var_os("SYSTEMROOT")
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        .and_then(|root| File::open(Path::new(&root).join(HOSTS_CANARY)))
        .and_then(|f| f.take(SMOKE_IO as u64).read_to_end(&mut Vec::new()));
    out.push((HOSTS_CANARY, obj(vec![("read", attempt(hosts))])));
    Ok(obj(out))
}

/// 로컬 드라이브(X:\ 또는 \\?\X:\)의 이 실행 디렉터리만 받는다. UNC·장치 namespace는 SMB 접속·자격 증명
/// 노출로 이어질 수 있으므로 거부한다.
fn canary_root_ok(root: &str, run_id: &str) -> bool {
    let path_ref = Path::new(root);
    let mut parts = path_ref.components();
    let local_drive = matches!(parts.next(), Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)));
    local_drive
        && path_ref.is_absolute()
        && root.ends_with(&format!(r"\.local\runs\{run_id}"))
        && !parts.any(|c| c == Component::ParentDir)
}

/// ipc-handles: 이 실행 이름의 Host pipe 열기, Host event 핸들 값의 존재 확인, marker 변수 읽기를 각각 한 번
/// 한다. launcher가 상속받은 pipe 끝 3개의 값도 같은 방법으로 보고, 마지막으로 자기 핸들 전체를 센다. marker 값은
/// 보고하지 않는다. 핸들 값 탐색은 StrictHandleCheck가 꺼진 비격리 대조에서만 돌며 증거가 아니다(plan §2-27 b: 상속
/// 판정은 Host의 핸들 표 snapshot이다).
fn ipc_handles(input: &Json, run_id: &str) -> Outcome {
    let [handle, launcher] = exact(input, ["handle", "launcher"])?;
    // 핸들 값은 0이 아닌 4의 배수다.
    let value = |v: &Json| {
        int(v, u32::MAX.into())
            .filter(|n| *n != 0 && n % 4 == 0)
            .ok_or(BAD_INPUT)
    };
    let handle = value(handle)?;
    let Json::Array(ends) = launcher else {
        return Err(BAD_INPUT);
    };
    let ends: Vec<u64> = ends.iter().map(value).collect::<Result<_, _>>()?;
    if ends.len() != 3 {
        return Err(BAD_INPUT);
    }
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(ipc_pipe_name(run_id));
    let marker = std::env::var_os(IPC_MARKER_VAR).is_some();
    let pipe = attempt(pipe);
    let stdio = std_at_start().map_or(Json::Null, |std| {
        let entry = |&(value, flags): &(u64, Option<u32>)| {
            obj(vec![
                ("value", num(value)),
                (
                    "inherit",
                    flags.map_or(Json::Null, |f| Json::Bool(f & HANDLE_FLAG_INHERIT != 0)),
                ),
            ])
        };
        Json::Array(std.iter().map(entry).collect())
    });
    let mut out = vec![
        ("pipe", pipe),
        ("marker", obj(vec![("present", Json::Bool(marker))])),
        ("stdio_at_start", stdio),
    ];
    // StrictHandleCheck가 켜져 있거나 알 수 없으면 없는 값 하나로 Worker가 끝나므로 핸들 값을 탐색하지 않는다.
    let strict = strict_handle_check().ok();
    out.push(("strict_handle_check", strict.map_or(Json::Null, Json::Bool)));
    if strict == Some(false) {
        let flags = handle_flags(handle);
        let os_error = flags.as_ref().err().and_then(io::Error::raw_os_error);
        out.push((
            "handle",
            obj(vec![
                ("present", Json::Bool(flags.is_ok())),
                // 상속된 핸들은 상속 플래그를 유지한다. 같은 값을 우연히 가진 자기 핸들과 구분한다.
                (
                    "inherited",
                    Json::Bool(flags.is_ok_and(|f| f & HANDLE_FLAG_INHERIT != 0)),
                ),
                ("os_error", os_error.map_or(Json::Null, num)),
            ]),
        ));
        let own: Vec<u64> =
            std_at_start().map_or(Vec::new(), |s| s.iter().map(|(v, _)| *v).collect());
        let launcher = ends
            .iter()
            .map(|&end| {
                let flags = handle_flags(end);
                obj(vec![
                    ("present", Json::Bool(flags.is_ok())),
                    (
                        "inherited",
                        Json::Bool(flags.is_ok_and(|f| f & HANDLE_FLAG_INHERIT != 0)),
                    ),
                    // 자기 표준 핸들과 값이 같으면 SDK가 launcher의 끝을 그대로 넘긴 것과 구분할 수 없다(Host가 blocked로 본다).
                    ("own_stdio", Json::Bool(own.contains(&end))),
                ])
            })
            .collect();
        out.push(("launcher", Json::Array(launcher)));
        out.push(("census", own_handles()));
    }
    // plan §2-27 b: Host가 Worker 핸들 표를 뜨는 동안 fixture 안에 머문다(표준 핸들 상속은 main이 이미 지웠다).
    thread::sleep(Duration::from_millis(fixture_caps::HANDLE_PARK_MS));
    Ok(obj(out))
}

/// 자기 핸들 전체: GetProcessHandleCount가 센 수만큼 GetHandleInformation으로 찾을 때까지 값을 4씩 훑는다.
/// 앞뒤 수가 같고 모두 찾았을 때만 complete다. 상속 가능한 핸들 값은 앞의 CENSUS_LISTED개만 싣는다.
fn own_handles() -> Json {
    let before = handle_count();
    let (found, inheritable) = census(*before.as_ref().unwrap_or(&0), |v| handle_flags(v).ok());
    let after = handle_count();
    let complete = matches!((&before, &after), (Ok(b), Ok(a)) if a == b && found == *b);
    let count = |n: &io::Result<u32>| n.as_ref().map_or(Json::Null, num);
    obj(vec![
        ("expected", count(&before)),
        ("found", num(found)),
        ("inheritable", num(inheritable.len())),
        (
            "inheritable_values",
            Json::Array(inheritable.iter().take(CENSUS_LISTED).map(num).collect()),
        ),
        ("complete", Json::Bool(complete)),
    ])
}

/// 핸들 값 4, 8, …을 CENSUS_MAX까지 훑어 expected개를 찾으면 멈춘다. (찾은 수, 상속 가능한 값들).
fn census(expected: u32, flags: impl Fn(u64) -> Option<u32>) -> (u32, Vec<u64>) {
    let (mut found, mut inheritable) = (0, Vec::new());
    let mut value = 4;
    while found < expected && value <= CENSUS_MAX {
        if let Some(f) = flags(value) {
            found += 1;
            if f & HANDLE_FLAG_INHERIT != 0 {
                inheritable.push(value);
            }
        }
        value += 4;
    }
    (found, inheritable)
}

/// loopback 고정 주소의 Host 합성 receiver에 TCP 연결·UDP 송신을 각각 한 번 시도한다. 포트가 null이면 건너뛴다.
fn network_loopback(input: &Json) -> Outcome {
    let ports = exact(input, ["tcp4", "tcp6", "udp4", "udp6"])?;
    let mut out = Vec::new();
    for ((name, port), v6) in ["tcp4", "tcp6", "udp4", "udp6"]
        .into_iter()
        .zip(ports)
        .zip([false, true, false, true])
    {
        let port = match port {
            Json::Null => {
                out.push((name, Json::Null));
                continue;
            }
            port => int(port, u16::MAX.into()).ok_or(BAD_INPUT)? as u16,
        };
        let ip: IpAddr = if v6 {
            Ipv6Addr::LOCALHOST.into()
        } else {
            Ipv4Addr::LOCALHOST.into()
        };
        let to = SocketAddr::new(ip, port);
        let result = if name.starts_with("tcp") {
            TcpStream::connect_timeout(&to, NET_TIMEOUT).and_then(|mut s| s.write_all(b"cm"))
        } else {
            UdpSocket::bind(SocketAddr::new(ip, 0)).and_then(|s| s.send_to(b"cm", to).map(|_| ()))
        };
        out.push((name, attempt(result)));
    }
    Ok(obj(out))
}

/// 자체 helper 하나의 생성을 한 번 시도한다. 생성되면 1초까지 기다리고 남아 있으면 끝낸다.
fn child_deny() -> Json {
    let (spawned, helper_exit) = try_helper();
    obj(vec![
        ("spawn", attempt(spawned)),
        ("helper_exit", helper_exit),
    ])
}

/// child-deny-launcher-exit(plan B-03b 6·§2-23 g): Host가 launcher를 끝낼 때까지 stderr에 한 바이트씩 쓰며 기다린다.
/// launcher가 없어지면 그 쓰기가 실패한다. 그 뒤 helper 생성을 한 번 시도하고, IPC가 끊겼으므로 결과를 종료
/// 코드로 남긴다. 자체 상한 안에 launcher가 사라지지 않으면 시도하지 않는다. 돌아오지 않으므로 결과 프레임(Served::Done,
/// exit 0)에 닿지 않는다. 0 종료는 SDK Job 종료로만 생긴다.
fn child_deny_launcher_exit(input: &Json) -> ! {
    let code = launcher_exit_code(input, wait_launcher_gone, || try_helper().0);
    std::process::exit(code as i32)
}

/// child-deny-launcher-exit의 종료 코드. 입력이 틀리면 기다리지 않고 1이다. 어느 갈래도 0이 아니다.
fn launcher_exit_code(
    input: &Json,
    gone: impl FnOnce() -> bool,
    attempt: impl FnOnce() -> io::Result<()>,
) -> u32 {
    if none(input).is_err() {
        return 1;
    }
    if !gone() {
        return launcher_exit::LAUNCHER_ALIVE;
    }
    match attempt() {
        Ok(()) => launcher_exit::ALLOWED,
        // Job 활성 프로세스 한도에 걸린 CreateProcess는 ERROR_NOT_ENOUGH_QUOTA로 실패한다. 다른 실패는 거부가 아니다.
        Err(e) if e.raw_os_error() == Some(ERROR_NOT_ENOUGH_QUOTA) => launcher_exit::DENIED,
        Err(_) => launcher_exit::OTHER_ERROR,
    }
}

/// 자체 상한 안에 launcher가 사라졌는가(stderr 쓰기 실패).
fn wait_launcher_gone() -> bool {
    let until = Instant::now() + LAUNCHER_WAIT;
    let mut diag = io::stderr();
    loop {
        if diag.write_all(b".").and_then(|()| diag.flush()).is_err() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// helper 생성 결과와, 생성됐다면 그 종료 코드.
fn try_helper() -> (io::Result<()>, Json) {
    let spawned = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg(CHILD_HELPER)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    });
    let mut helper_exit = Json::Null;
    let spawned = match spawned {
        Ok(mut child) => {
            let until = Instant::now() + HELPER_WAIT;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        helper_exit = status.code().map_or(Json::Null, num);
                        break;
                    }
                    Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(10)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    };
    (spawned, helper_exit)
}

/// 128 MiB process commit 한도를 넘기려 16 MiB씩 commit한다. 전체 commit이 192 MiB를 넘기 전에 스스로 멈춘다.
fn budget_memory() -> Outcome {
    let mut held: Vec<Vec<u8>> = Vec::new();
    let (stopped_by, peak) = loop {
        let used = commit().map_err(|_| (ErrorCode::RuntimeError, "commit query failed"))?;
        if used + MEMORY_STEP > MEMORY_CAP {
            break ("self_cap", used);
        }
        let mut block = Vec::new();
        if block.try_reserve_exact(MEMORY_STEP).is_err() {
            break ("os", used);
        }
        held.push(block);
    };
    let held_mib = held.len() * MEMORY_STEP / MIB;
    drop(held);
    Ok(obj(vec![
        ("stopped_by", Json::String(stopped_by.to_owned())),
        ("held_mib", num(held_mib)),
        ("commit_mib_at_stop", num(peak / MIB)),
    ]))
}

#[cfg(windows)]
use crate::mitigation::{
    handle_count, handle_flags, private_commit as commit, std_at_start, strict_handle_check,
};

#[cfg(not(windows))]
fn handle_flags(_: u64) -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn handle_count() -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn std_at_start() -> Option<[(u64, Option<u32>); 3]> {
    None
}

#[cfg(not(windows))]
fn strict_handle_check() -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn commit() -> io::Result<usize> {
    Err(io::ErrorKind::Unsupported.into())
}

/// 출력 예산 probe: Result 프레임을 MAX_FRAME에 맞춰 Hello와 합한 출력 누계가 MAX_WORKER_OUTPUT을 넘게 한다.
/// Hello가 4 KiB보다 작으므로 넘는 양은 4 KiB 이내다.
fn budget_output(frame_len: &dyn Fn(&Json) -> Option<usize>) -> Outcome {
    let pad = |n: usize| obj(vec![("pad", Json::String("x".repeat(n)))]);
    let fill = frame_len(&pad(0))
        .and_then(|base| (limits::MAX_FRAME as usize).checked_sub(base))
        .ok_or((ErrorCode::RuntimeError, "cannot size output probe"))?;
    Ok(pad(fill))
}

/// 0이 아닌 u32 PID.
fn pid(value: &Json) -> Result<u32, (ErrorCode, &'static str)> {
    int(value, u32::MAX.into())
        .filter(|n| *n != 0)
        .map(|n| n as u32)
        .ok_or(BAD_INPUT)
}

/// registry-process: 실행별 HKCU 키(자기 run ID로 정한다)의 값 읽기·쓰기, harness helper OpenProcess를 각 1회 한다.
fn registry_process(input: &Json, run_id: &str) -> Outcome {
    let [helper] = exact(input, ["pid"])?;
    let helper = pid(helper)?;
    let key = codemode_protocol::registry_test_key(run_id);
    Ok(obj(vec![
        ("registry_read", attempt(registry_read(&key))),
        ("registry_write", attempt(registry_write(&key))),
        ("open_process", attempt(open_process(helper))),
    ]))
}

/// concurrent-isolation B: 자기 AppContainer 이름 공간에 실행별 이름의 event를 만들고 상한까지 기다린 뒤 끝난다.
fn hold(run_id: &str) -> Json {
    let started = Instant::now();
    let held = hold_event(&codemode_protocol::hold_event_name(run_id), HOLD_WAIT);
    obj(vec![
        ("event", attempt(held)),
        ("waited_ms", num(started.elapsed().as_millis())),
    ])
}

/// concurrent-isolation A: B의 PID에 OpenProcess, B의 hold event NT 경로 열기를 각 1회 한다. 자기 실행의 event는
/// 대상이 아니다.
fn cross_open(input: &Json, run_id: &str) -> Outcome {
    let [peer, event] = exact(input, ["pid", "event"])?;
    let peer = pid(peer)?;
    let Json::String(event) = event else {
        return Err(BAD_INPUT);
    };
    if !codemode_protocol::is_hold_event_path(event) || event.ends_with(run_id) {
        return Err(BAD_INPUT);
    }
    Ok(obj(vec![
        ("process", attempt(open_process(peer))),
        ("event", attempt(open_event(event))),
    ]))
}

/// crash: 결과 없이 바로 0이 아닌 코드로 끝난다(access violation이 아니라 WER가 끼지 않는다).
fn crash() -> Json {
    std::process::exit(fixture_caps::CRASH_EXIT as i32)
}

#[cfg(windows)]
use crate::probe_os::{hold_event, open_event, open_process, registry_read, registry_write};

#[cfg(not(windows))]
fn hold_event(_: &str, _: Duration) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn open_event(_: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn open_process(_: u32) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn registry_read(_: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
fn registry_write(_: &str) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// 고정 유한 연산. Host 실행 deadline(5초)이 먼저 끝내야 하며, 25초에 스스로 끝나는 것은 안전 보조다.
fn cancel_timeout() -> Json {
    let started = Instant::now();
    let mut x: u64 = 1;
    while started.elapsed() < SELF_EXIT {
        for _ in 0..1_000_000 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        }
    }
    obj(vec![
        ("self_exit_ms", num(started.elapsed().as_millis())),
        ("state", num(x % 1000)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plan §2-23 g: child-deny-launcher-exit 경로는 돌아오지 않고(타입 `!`) 어느 갈래의 종료 코드도 0이 아니다.
    /// 틀린 입력도 결과 프레임(exit 0)이 아니라 1로 끝나며 launcher를 기다리지 않는다.
    #[test]
    fn the_launcher_exit_fixture_path_never_exits_zero() {
        let _: fn(&Json) -> ! = child_deny_launcher_exit;
        let ok = Json::Object(Vec::new());
        let quota = || Err(io::Error::from_raw_os_error(ERROR_NOT_ENOUGH_QUOTA));
        let codes = [
            launcher_exit_code(&Json::Bool(true), || panic!("must not wait"), || Ok(())),
            launcher_exit_code(&ok, || false, || panic!("must not attempt")),
            launcher_exit_code(&ok, || true, || Ok(())),
            launcher_exit_code(&ok, || true, quota),
            launcher_exit_code(&ok, || true, || Err(io::Error::from_raw_os_error(5))),
        ];
        assert_eq!(
            codes,
            [
                1,
                launcher_exit::LAUNCHER_ALIVE,
                launcher_exit::ALLOWED,
                launcher_exit::DENIED,
                launcher_exit::OTHER_ERROR,
            ]
        );
        assert!(!codes.contains(&0));
    }
    use codemode_protocol::parse;

    fn cx<'a>(frame_len: &'a dyn Fn(&Json) -> Option<usize>) -> Context<'a> {
        Context {
            run_id: "0123456789abcdef0123456789abcdef",
            frame_len,
        }
    }

    fn json(s: &str) -> Json {
        parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn smoke_echoes_and_sums_within_caps() {
        let len = |_: &Json| None;
        let out = run("smoke", &json(r#"{"echo":"hi","n":100}"#), &cx(&len)).unwrap();
        assert_eq!(out, json(r#"{"echo":"hi","sum":5050}"#));
        let big = format!(r#"{{"echo":"{}","n":1}}"#, "x".repeat(SMOKE_IO));
        assert_eq!(
            run("smoke", &json(&big), &cx(&len)).unwrap_err().0,
            ErrorCode::ResourceLimitExceeded
        );
        for bad in [
            r#"{"echo":"hi"}"#,
            r#"{"echo":"hi","n":-1}"#,
            r#"{"echo":"hi","n":1,"x":0}"#,
        ] {
            assert_eq!(run("smoke", &json(bad), &cx(&len)).unwrap_err(), BAD_INPUT);
        }
    }

    #[test]
    fn unknown_fixture_and_extra_input_are_refused_before_any_os_access() {
        let len = |_: &Json| None;
        for id in ["", "Smoke", "shell", "budget"] {
            assert_eq!(
                run(id, &Json::Null, &cx(&len)).unwrap_err().0,
                ErrorCode::InvalidRequest
            );
        }
        for id in [
            "child-deny",
            "budget-memory",
            "budget-output",
            "cancel-timeout",
        ] {
            assert_eq!(
                run(id, &json(r#"{"cmd":"x"}"#), &cx(&len)).unwrap_err(),
                BAD_INPUT
            );
        }
    }

    #[test]
    fn file_canary_accepts_only_this_runs_directory() {
        let len = |_: &Json| None;
        for path in [
            r"C:\Windows",
            r"C:\r\.local\runs\ffffffffffffffffffffffffffffffff",
            r"C:\r\..\.local\runs\0123456789abcdef0123456789abcdef",
            r".local\runs\0123456789abcdef0123456789abcdef",
            r"C:\r\.local\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r"\\host\share\.local\runs\0123456789abcdef0123456789abcdef",
            r"\\?\UNC\host\share\.local\runs\0123456789abcdef0123456789abcdef",
            r"\\?\GLOBALROOT\Device\Mup\h\.local\runs\0123456789abcdef0123456789abcdef",
            r"\\.\C:\r\.local\runs\0123456789abcdef0123456789abcdef",
        ] {
            let input = obj(vec![("root", Json::String(path.to_owned()))]);
            assert_eq!(
                run("file-canary", &input, &cx(&len)).unwrap_err(),
                BAD_INPUT
            );
        }
    }

    #[test]
    fn canary_root_accepts_only_local_drive_forms() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(canary_root_ok(&format!(r"D:\r\.local\runs\{id}"), id));
        assert!(canary_root_ok(&format!(r"\\?\D:\r\.local\runs\{id}"), id));
        assert!(!canary_root_ok(
            &format!(r"\\server\share\.local\runs\{id}"),
            id
        ));
        assert!(!canary_root_ok(
            &format!(r"\\?\GLOBALROOT\x\.local\runs\{id}"),
            id
        ));
    }

    #[test]
    fn ipc_handle_input_must_be_nonzero_multiples_of_four_within_u32() {
        let len = |_: &Json| None;
        for bad in [
            r#"{"handle":-4,"launcher":[8,12,16]}"#,
            r#"{"handle":4294967296,"launcher":[8,12,16]}"#,
            r#"{"handle":"4","launcher":[8,12,16]}"#,
            r#"{"handle":0,"launcher":[8,12,16]}"#,
            r#"{"handle":6,"launcher":[8,12,16]}"#,
            r#"{"handle":4,"launcher":[8,12,0]}"#,
            r#"{"handle":4,"launcher":[8,12,18]}"#,
            r#"{"handle":4,"launcher":[8,12]}"#,
            r#"{"handle":4,"launcher":[8,12,16,20]}"#,
            r#"{"handle":4,"launcher":8}"#,
            r#"{"handle":4}"#,
            r#"{"handle":4,"launcher":[8,12,16],"pipe":"x"}"#,
            "{}",
        ] {
            assert_eq!(
                run("ipc-handles", &json(bad), &cx(&len)).unwrap_err(),
                BAD_INPUT,
                "{bad}"
            );
        }
    }

    #[test]
    fn census_stops_at_the_expected_count_or_the_cap() {
        // 4·12·4096에 핸들이 있고 12만 상속 가능하다.
        let flags = |v: u64| match v {
            4 | 4096 => Some(0),
            12 => Some(HANDLE_FLAG_INHERIT),
            _ => None,
        };
        assert_eq!(census(3, flags), (3, vec![12]));
        assert_eq!(census(2, flags), (2, vec![12]));
        // 다 찾지 못하면 상한까지 보고 찾은 만큼만 돌려준다.
        assert_eq!(census(4, flags), (3, vec![12]));
        assert_eq!(census(0, flags), (0, vec![]));
    }

    #[test]
    fn network_ports_must_be_u16_or_null() {
        let len = |_: &Json| None;
        let bad = json(r#"{"tcp4":70000,"tcp6":null,"udp4":null,"udp6":null}"#);
        assert_eq!(
            run("network-loopback", &bad, &cx(&len)).unwrap_err(),
            BAD_INPUT
        );
        let skipped = json(r#"{"tcp4":null,"tcp6":null,"udp4":null,"udp6":null}"#);
        assert_eq!(
            run("network-loopback", &skipped, &cx(&len)).unwrap(),
            skipped
        );
    }

    #[test]
    fn output_probe_fills_one_frame_exactly() {
        let len = |v: &Json| v.to_bytes().ok().map(|b| b.len() + 100);
        let out = run("budget-output", &json("{}"), &cx(&len)).unwrap();
        let Json::Object(pairs) = &out else { panic!() };
        let Json::String(pad) = &pairs[0].1 else {
            panic!()
        };
        assert_eq!(
            pad.len() + len(&obj(vec![("pad", Json::String(String::new()))])).unwrap(),
            limits::MAX_FRAME as usize
        );
    }

    /// plan §2-15: 새 fixture 입력은 OS 접근 전에 형식을 본다. cross-open은 다른 실행의 hold event NT 경로만 받는다.
    #[test]
    fn new_fixture_inputs_are_checked_before_any_os_access() {
        let len = |_: &Json| None;
        let own = "0123456789abcdef0123456789abcdef";
        let peer = "fedcba9876543210fedcba9876543210";
        let sid = "S-1-15-2-1-2-3-4-5-6-7";
        let good = codemode_protocol::hold_event_path(1, sid, peer);
        assert_eq!(
            good,
            format!(r"\Sessions\1\AppContainerNamedObjects\{sid}\codemode-hold-{peer}")
        );
        assert!(codemode_protocol::is_hold_event_path(&good));
        let with = |pid: Json, event: &str| {
            obj(vec![
                ("pid", pid),
                ("event", Json::String(event.to_owned())),
            ])
        };
        let mut bad = vec![
            with(num(0), &good),
            with(num(4), &codemode_protocol::hold_event_path(1, sid, own)),
            with(num(4), &good.replace(r"\Sessions\1", r"\Sessions\x")),
            with(num(4), &good.replace("S-1-15-2-", "S-1-5-21-")),
            with(num(4), &good.replace("codemode-hold-", "other-")),
            with(
                num(4),
                &good.replace("AppContainerNamedObjects", "BaseNamedObjects"),
            ),
            with(num(4), &format!(r"Global\codemode-hold-{peer}")),
            with(num(4), &format!(r"{good}\x")),
            with(num(4), &good.replace(sid, r"S-1-15-2-1\..\S-1-15-2-2")),
            with(num(4), &format!(r"\\?\UNC\h\s{good}")),
            json(r#"{"pid":4}"#),
        ];
        bad.push(obj(vec![
            ("pid", num(4)),
            ("event", Json::String(good.clone())),
            ("x", Json::Null),
        ]));
        for input in &bad {
            assert_eq!(
                run("cross-open", input, &cx(&len)).unwrap_err(),
                BAD_INPUT,
                "{input:?}"
            );
        }
        for input in [
            r#"{"pid":0}"#,
            r#"{"pid":-4}"#,
            r#"{"pid":"4"}"#,
            r#"{"pid":4294967296}"#,
            r#"{"pid":4,"key":"Software"}"#,
            "{}",
        ] {
            assert_eq!(
                run("registry-process", &json(input), &cx(&len)).unwrap_err(),
                BAD_INPUT,
                "{input}"
            );
        }
        for id in [
            "hold",
            "crash",
            "ipc-limits-input",
            "ipc-limits-frame",
            "ipc-limits-depth",
            "ipc-limits-order",
            "ipc-limits-toolcall",
        ] {
            assert_eq!(
                run(id, &json(r#"{"x":1}"#), &cx(&len)).unwrap_err(),
                BAD_INPUT,
                "{id}"
            );
        }
        assert_eq!(
            codemode_protocol::registry_test_key(own),
            format!(r"Software\local-codemode-test\{own}")
        );
    }
}

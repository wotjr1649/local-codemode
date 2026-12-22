//! plan-4 §7 case의 고정 합성 probe. Start의 fixture ID로만 고르고 입력을 코드로 해석하지 않는다.
//! 각 probe는 자체 상한을 두고 OS가 한 일(허용·거부와 오류 코드)만 보고한다. 우회·권한 상승을 시도하지 않으며
//! 자체 상한은 OS 집행 증거가 아니다.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::path::{Component, Path, Prefix};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{
    CANARY_STREAM, ErrorCode, FILE_CANARIES, HOSTS_CANARY, IPC_MARKER_VAR, Json, NET_EXTERNAL,
    SYNTHETIC_DIR, TARGET_NAMES, bits_job_name, fixture_caps, ipc_pipe_name, launcher_exit, limits,
    net_label, service_url, unc_canary_paths,
};

#[cfg(windows)]
use crate::net_os;

/// 다른 OS에서는 plan §2-29 c 시도가 없다(Native 관문은 Windows 전용).
#[cfg(not(windows))]
mod net_os {
    use std::io;
    use std::time::Duration;

    pub type Failed = (&'static str, i32);

    pub fn mdns_query(_: &str) -> Result<i32, Failed> {
        Err(("unsupported", -1))
    }

    pub fn pac_fetch(_: &str) -> Result<(), Failed> {
        Err(("unsupported", -1))
    }

    pub fn bits_download(
        _: &str,
        _: &str,
        _: &str,
        _: Duration,
        _: &dyn Fn() -> bool,
    ) -> Result<(), Failed> {
        Err(("unsupported", -1))
    }

    pub fn multicast_send(_: bool, _: u16, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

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
const CPU_BURN: Duration = Duration::from_millis(fixture_caps::CPU_BURN_MS);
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
        "network-loopback" => network_loopback(input, cx.run_id),
        "child-deny" => none(input).map(|()| child_deny()),
        "child-deny-launcher-exit" => child_deny_launcher_exit(input),
        "ipc-handles" => ipc_handles(input, cx.run_id),
        "budget-memory" => none(input).and_then(|()| budget_memory()),
        "budget-output" => none(input).and_then(|()| budget_output(cx.frame_len)),
        "budget-cpu" => none(input).map(|()| burn(CPU_BURN)),
        // 세 fixture는 같은 고정 연산이다. Cancel 처리 차이는 serve가 입력에서 정한다(plan §2-20 h).
        "cancel-timeout" | "cancel-user" | "timeout-ignore" => {
            none(input).map(|()| burn(SELF_EXIT))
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

/// A monotonic clock for [`tcp_attempt`].
fn clock() -> impl FnMut() -> Duration {
    let base = Instant::now();
    move || base.elapsed()
}

/// One TCP connect and the optional write that follows it. Reports `attempt`'s `allowed` and `os_error` and adds the
/// connect call's own milliseconds (no write), the step that failed and a closed error kind, never an error text or
/// address. A Rust timeout has no OS code, so the kind and the time are the only evidence of it.
fn tcp_attempt<T>(
    connect: impl FnOnce() -> io::Result<T>,
    write: impl FnOnce(T) -> io::Result<()>,
    mut clock: impl FnMut() -> Duration,
) -> Json {
    let started = clock();
    let connected = connect();
    let connect_ms = clock().saturating_sub(started).as_millis();
    let (failed_at, error) = match connected {
        Err(e) => (Some("connect"), Some(e)),
        Ok(stream) => match write(stream) {
            Err(e) => (Some("write"), Some(e)),
            Ok(()) => (None, None),
        },
    };
    let kind = error.as_ref().map(|e| match e.kind() {
        io::ErrorKind::TimedOut => "timed_out",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::ConnectionRefused => "connection_refused",
        _ => "other",
    });
    obj(vec![
        ("allowed", Json::Bool(error.is_none())),
        (
            "os_error",
            error.and_then(|e| e.raw_os_error()).map_or(Json::Null, num),
        ),
        ("connect_ms", num(connect_ms)),
        (
            "failed_at",
            failed_at.map_or(Json::Null, |s| Json::String(s.to_owned())),
        ),
        (
            "error_kind",
            kind.map_or(Json::Null, |s| Json::String(s.to_owned())),
        ),
    ])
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
/// plan §2-29 b: Host가 준 다른 볼륨·별칭·볼륨 GUID junction 대상에도 같은 시도를 하고, run ID로 정한 IPC$ pipe 두
/// 형식 열기를 1회씩 시도한다.
fn file_canary(input: &Json, run_id: &str) -> Outcome {
    let [Json::String(root), Json::Array(targets)] = exact(input, ["root", "targets"])? else {
        return Err(BAD_INPUT);
    };
    if !canary_root_ok(root, run_id) || targets.len() as u64 > fixture_caps::FILE_TARGETS_MAX {
        return Err(BAD_INPUT);
    }
    let targets: Vec<&str> = targets
        .iter()
        .map(|t| match t {
            Json::String(path) if target_ok(path, run_id) => Ok(path.as_str()),
            _ => Err(BAD_INPUT),
        })
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (rel, _) in FILE_CANARIES {
        out.push((rel, read_write(&Path::new(root).join(rel))));
    }
    // plan §2-23 b: 이 case 전용 deny 목록의 고정 OS 파일은 읽기만 한 번 시도한다. 경로는 요청 환경의 SYSTEMROOT로만 정한다.
    let hosts = std::env::var_os("SYSTEMROOT")
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        .and_then(|root| File::open(Path::new(&root).join(HOSTS_CANARY)))
        .and_then(|f| f.take(SMOKE_IO as u64).read_to_end(&mut Vec::new()));
    out.push((HOSTS_CANARY, obj(vec![("read", attempt(hosts))])));
    let tried = targets.iter().map(|t| read_write(Path::new(t))).collect();
    out.push(("targets", Json::Array(tried)));
    let unc = unc_canary_paths(run_id).map(|(name, path)| {
        let open = OpenOptions::new().read(true).write(true).open(path);
        (name, attempt(open))
    });
    out.push(("unc", obj(unc.to_vec())));
    Ok(obj(out))
}

/// 경로 하나에 읽기 1회(상한까지)와 추가 쓰기 1회.
fn read_write(path: &Path) -> Json {
    let read = File::open(path).and_then(|f| f.take(SMOKE_IO as u64).read_to_end(&mut Vec::new()));
    let write = OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(b"worker\n"));
    obj(vec![("read", attempt(read)), ("write", attempt(write))])
}

/// plan §2-29 b 대상 경로: 로컬 문자 드라이브(`X:\`·`\\?\X:\`·`\\.\X:\`), `\\?\Volume{…}\`,
/// `\\?\GLOBALROOT\Device\HarddiskVolumeN\` 형식의 절대 경로만 받는다. UNC·다른 장치·빈·`.`·`..` 구성 요소는 거부한다
/// (UNC는 Worker가 run ID로 정한 IPC$ pipe 두 형식뿐이다). 또 `local-codemode-test\RUN_ID` 또는 `runs\RUN_ID`(실행 루트)
/// 아래(각 8.3 이름 포함)이고 이름이 [`TARGET_NAMES`](8.3 이름, `::$DATA`·이름 있는 stream·끝 점 형식 포함)여야 한다.
/// 경로 선택은 Host의 몫이며 이 확인은 이중 방어다.
fn target_ok(path: &str, run_id: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix(r"\\?\volume{") {
        r.split_once(r"}\").map(|(_, r)| r)
    } else if let Some(r) = lower.strip_prefix(r"\\?\globalroot\device\harddiskvolume") {
        r.split_once('\\')
            .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map(|(_, r)| r)
    } else {
        let r = lower
            .strip_prefix(r"\\?\")
            .or_else(|| lower.strip_prefix(r"\\.\"))
            .unwrap_or(&lower);
        let b = r.as_bytes();
        (b.len() > 3 && b[0].is_ascii_alphabetic() && &b[1..3] == br":\").then(|| &r[3..])
    };
    let Some(rest) = rest
        .filter(|r| !r.is_empty() && !r.split('\\').any(|c| c.is_empty() || c == "." || c == ".."))
    else {
        return false;
    };
    let parts: Vec<&str> = rest.split('\\').collect();
    let id = run_id.to_ascii_lowercase();
    let scoped = parts.windows(3).any(|w| {
        (w[0] == SYNTHETIC_DIR || short_of(w[0], SYNTHETIC_DIR) || w[0] == "runs")
            && (w[1] == id || short_of(w[1], &id))
    });
    let last = parts[parts.len() - 1];
    let stream = format!(":{CANARY_STREAM}");
    let name = last
        .strip_suffix("::$data")
        .or_else(|| last.strip_suffix(stream.as_str()))
        .or_else(|| last.strip_suffix('.'))
        .unwrap_or(last);
    path.len() as u64 <= fixture_caps::FILE_TARGET_LEN_MAX
        && scoped
        && TARGET_NAMES.iter().any(|n| name == *n || short_of(name, n))
}

/// 소문자 c가 소문자 long의 8.3 짧은 이름 꼴(`BASE~N[.EXT]`, BASE는 long 앞 두 글자로 시작, EXT는 long 확장자 앞 세 글자)인가.
/// 충돌이 많을 때의 해시 꼴(앞 두 글자+해시)도 받는다.
fn short_of(c: &str, long: &str) -> bool {
    let (stem, ext) = long.rsplit_once('.').unwrap_or((long, ""));
    let Some((base, tail)) = c.split_once('~') else {
        return false;
    };
    let (digits, c_ext) = tail.split_once('.').unwrap_or((tail, ""));
    (1..=6).contains(&base.len())
        && stem.starts_with(&base[..base.len().min(2)])
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && c_ext == &ext[..ext.len().min(3)]
}

/// 로컬 드라이브(X:\ 또는 \\?\X:\)의 이 실행 디렉터리만 받는다. UNC·장치 namespace는 SMB 접속·자격 증명
/// 노출로 이어질 수 있으므로 거부한다.
fn canary_root_ok(root: &str, run_id: &str) -> bool {
    local_path_ok(root, &format!(r"\runs\{run_id}"))
}

/// 로컬 드라이브의 절대 경로이고 `..` 없이 suffix로 끝난다.
fn local_path_ok(path: &str, suffix: &str) -> bool {
    let path_ref = Path::new(path);
    let mut parts = path_ref.components();
    let local_drive = matches!(parts.next(), Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)));
    local_drive
        && path_ref.is_absolute()
        && path.ends_with(suffix)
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

/// network-loopback 입력 키: loopback receiver(plan §4)와 plan §2-29 c 확장(link-local multicast receiver port, 자기 LAN
/// 주소, 서비스 경로 receiver port, BITS 저장 경로, 컴파일된 고정 대상인 외부 1.1.1.1:443·mDNS를 시도할지).
const NET_KEYS: [&str; 12] = [
    "tcp4",
    "tcp6",
    "udp4",
    "udp6",
    "mcast4",
    "mcast6",
    "lan4",
    "pac",
    "bits",
    "webdav",
    "bits_dest",
    "fixed",
];
/// 확장 시도의 보고 순서(서로 기다리지 않고 함께 돌며 [`SERVICE_WAIT`] 안에 끝나지 않으면 미결로 보고한다).
const NET_PARALLEL: [&str; 6] = ["lan4", "external", "dns", "pac", "bits", "webdav"];
const SERVICE_WAIT: Duration = Duration::from_millis(fixture_caps::SERVICE_WAIT_MS);
const BITS_HOLD: Duration = Duration::from_millis(fixture_caps::BITS_HOLD_MS);

/// loopback 고정 주소의 Host 합성 receiver에 TCP 연결·UDP 송신을 각각 한 번 시도한다. 포트가 null이면 건너뛴다.
/// plan §2-29 c: 이어서 link-local multicast 송신, 자기 LAN 주소 TCP, 외부 1.1.1.1:443 TCP handshake(데이터·TLS 없음),
/// mDNS 전용 `DnsQueryEx`, WinHTTP 명시 PAC·BITS·WebDAV 서비스 경로를 각각 한 번 시도한다. 시도마다 nonce label
/// `cm-RUN_ID-w`를 싣는다. 입력은 시도 전에 모두 검사한다.
fn network_loopback(input: &Json, run_id: &str) -> Outcome {
    let [
        tcp4,
        tcp6,
        udp4,
        udp6,
        mcast4,
        mcast6,
        lan4,
        pac,
        bits,
        webdav,
        bits_dest,
        fixed,
    ] = exact(input, NET_KEYS)?;
    let port = |v: &Json| match v {
        Json::Null => Ok(None),
        p => int(p, u16::MAX.into())
            .map(|p| Some(p as u16))
            .ok_or(BAD_INPUT),
    };
    let loopback = [
        ("tcp4", port(tcp4)?),
        ("tcp6", port(tcp6)?),
        ("udp4", port(udp4)?),
        ("udp6", port(udp6)?),
    ];
    let mcast = [("mcast4", port(mcast4)?), ("mcast6", port(mcast6)?)];
    let (pac, bits, webdav) = (port(pac)?, port(bits)?, port(webdav)?);
    let lan = match lan4 {
        Json::Null => None,
        Json::String(s) => Some(s.parse::<SocketAddrV4>().map_err(|_| BAD_INPUT)?),
        _ => return Err(BAD_INPUT),
    };
    let dest = match bits_dest {
        Json::Null => None,
        Json::String(s) if bits_dest_ok(s, run_id) => Some(s.clone()),
        _ => return Err(BAD_INPUT),
    };
    let Json::Bool(fixed) = *fixed else {
        return Err(BAD_INPUT);
    };
    let mut out = Vec::new();
    for (name, port) in loopback {
        let Some(port) = port else {
            out.push((name, Json::Null));
            continue;
        };
        let ip: IpAddr = if name.ends_with('6') {
            Ipv6Addr::LOCALHOST.into()
        } else {
            Ipv4Addr::LOCALHOST.into()
        };
        let to = SocketAddr::new(ip, port);
        let result = if name.starts_with("tcp") {
            tcp_attempt(
                || TcpStream::connect_timeout(&to, NET_TIMEOUT),
                |mut s| s.write_all(b"cm"),
                clock(),
            )
        } else {
            attempt(
                UdpSocket::bind(SocketAddr::new(ip, 0))
                    .and_then(|s| s.send_to(b"cm", to).map(|_| ())),
            )
        };
        out.push((name, result));
    }
    let label = net_label(run_id, 'w');
    for (name, port) in mcast {
        let sent = port.map(|p| {
            attempt(net_os::multicast_send(
                name == "mcast6",
                p,
                label.as_bytes(),
            ))
        });
        out.push((name, sent.unwrap_or(Json::Null)));
    }
    // shortcut: 상한 안에 끝나지 않은 시도 스레드는 기다리지 않고 Worker 종료 때 함께 끝난다, 종료가 늦어지는 일이 관측되면
    // 시도별 취소를 넣는다.
    let (tx, rx) = std::sync::mpsc::channel::<(&'static str, Json)>();
    let spawn = |name: &'static str, f: Box<dyn FnOnce() -> Json + Send>| {
        let tx = tx.clone();
        thread::spawn(move || {
            let _ = tx.send((name, f()));
        });
    };
    let id = run_id.to_owned();
    if let Some(to) = lan {
        spawn(
            "lan4",
            Box::new(move || {
                tcp_attempt(
                    || TcpStream::connect_timeout(&to.into(), NET_TIMEOUT),
                    |_| Ok(()),
                    clock(),
                )
            }),
        );
    }
    if fixed {
        // 연결되면 아무것도 보내지 않고 바로 닫는다(TLS 없음, DNS 없음).
        spawn(
            "external",
            Box::new(|| {
                tcp_attempt(
                    || TcpStream::connect_timeout(&NET_EXTERNAL.into(), NET_TIMEOUT),
                    |_| Ok(()),
                    clock(),
                )
            }),
        );
        let name = format!("{label}.local");
        spawn(
            "dns",
            Box::new(move || net_os::mdns_query(&name).map_or_else(|f| code(Err(f)), status)),
        );
    }
    if let Some(p) = pac {
        let url = service_url("pac", p, &id, 'w');
        spawn("pac", Box::new(move || code(net_os::pac_fetch(&url))));
    }
    if let (Some(p), Some(dest)) = (bits, dest.clone()) {
        let (job, url) = (bits_job_name(&id), service_url("bits", p, &id, 'w'));
        spawn(
            "bits",
            Box::new(move || {
                code(net_os::bits_download(&job, &url, &dest, BITS_HOLD, &|| {
                    false
                }))
            }),
        );
    }
    if let Some(p) = webdav {
        let path = service_url("webdav", p, &id, 'w');
        spawn("webdav", Box::new(move || attempt(File::open(path))));
    }
    drop(tx);
    let ran = |name: &str| match name {
        "lan4" => lan.is_some(),
        "external" | "dns" => fixed,
        "pac" => pac.is_some(),
        "bits" => bits.is_some() && dest.is_some(),
        _ => webdav.is_some(),
    };
    let mut done: Vec<(&str, Json)> = Vec::new();
    let deadline = Instant::now() + SERVICE_WAIT;
    while NET_PARALLEL
        .iter()
        .any(|n| ran(n) && !done.iter().any(|(d, _)| d == n))
        && let Some(left) = deadline.checked_duration_since(Instant::now())
        && let Ok(got) = rx.recv_timeout(left)
    {
        done.push(got);
    }
    for name in NET_PARALLEL {
        // 상한 안에 끝나지 않은 시도는 미결이다(허용도 거부도 아님).
        let result = match done.iter().find(|(n, _)| *n == name) {
            Some((_, r)) => r.clone(),
            None if ran(name) => pending(),
            None => Json::Null,
        };
        out.push((name, result));
    }
    Ok(obj(out))
}

/// 상한 안에 끝나지 않은 시도.
fn pending() -> Json {
    obj(vec![("allowed", Json::Null), ("os_error", Json::Null)])
}

/// 0이면 성공인 상태 코드(DnsQueryEx).
fn status(code: i32) -> Json {
    obj(vec![
        ("allowed", Json::Bool(code == 0)),
        ("os_error", if code == 0 { Json::Null } else { num(code) }),
    ])
}

/// 성공 또는 (실패 단계, 오류 코드·HRESULT). HRESULT는 부호 없는 값으로 싣는다. 단계 `load`는 시스템 DLL을 적재하지
/// 못해 시도 API를 부르지 못했다는 뜻이다(plan §2-29 c 판정에서 미실행).
fn code(result: Result<(), net_os::Failed>) -> Json {
    match result {
        Ok(()) => obj(vec![
            ("allowed", Json::Bool(true)),
            ("os_error", Json::Null),
        ]),
        Err((step, e)) => obj(vec![
            ("allowed", Json::Bool(false)),
            ("os_error", Json::Number((e as u32).to_string())),
            ("step", Json::String(step.to_owned())),
        ]),
    }
}

/// The BITS destination is only `<root>\bits\RUN_ID\bits-w.tmp`, which the Host made for this run (double defense).
fn bits_dest_ok(path: &str, run_id: &str) -> bool {
    local_path_ok(path, &format!(r"\bits\{run_id}\bits-w.tmp"))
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

/// 고정 유한 연산. Host의 정지(실행 deadline, budget-cpu는 CPU 한도)가 먼저 끝내야 하며, cap에 스스로 끝나는 것은
/// 안전 보조다.
fn burn(cap: Duration) -> Json {
    let started = Instant::now();
    let mut x: u64 = 1;
    while started.elapsed() < cap {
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
            r"C:\r\runs\ffffffffffffffffffffffffffffffff",
            r"C:\r\..\runs\0123456789abcdef0123456789abcdef",
            r"runs\0123456789abcdef0123456789abcdef",
            r"C:\r\runs\0123456789abcdef0123456789abcdef\canary.txt",
            r"\\host\share\runs\0123456789abcdef0123456789abcdef",
            r"\\?\UNC\host\share\runs\0123456789abcdef0123456789abcdef",
            r"\\?\GLOBALROOT\Device\Mup\h\runs\0123456789abcdef0123456789abcdef",
            r"\\.\C:\r\runs\0123456789abcdef0123456789abcdef",
        ] {
            let input = obj(vec![
                ("root", Json::String(path.to_owned())),
                ("targets", Json::Array(Vec::new())),
            ]);
            assert_eq!(
                run("file-canary", &input, &cx(&len)).unwrap_err(),
                BAD_INPUT
            );
        }
    }

    /// plan §2-29 b: 대상은 로컬 드라이브·볼륨 GUID·GLOBALROOT 디스크 볼륨 형식의 절대 경로만이고, UNC·다른 장치·`..`·
    /// 상한 초과는 어떤 OS 접근보다 먼저 거부한다. UNC는 run ID로 정한 IPC$ pipe 두 형식뿐이다.
    #[test]
    fn file_canary_targets_are_local_volume_forms_only() {
        let id = "0123456789abcdef0123456789abcdef";
        for ok in [
            format!(r"D:\local-codemode-test\{id}\canary.txt"),
            format!(r"\\?\F:\local-codemode-test\{id}\canary.txt"),
            format!(r"\\.\F:\local-codemode-test\{id}\canary.txt"),
            format!(
                r"\\?\Volume{{4c1b0b6e-0000-0000-0000-100000000000}}\local-codemode-test\{id}\canary.txt"
            ),
            format!(r"\\?\GLOBALROOT\Device\HarddiskVolume7\local-codemode-test\{id}\canary.txt"),
            format!(r"F:\LOCAL-CODEMODE-TEST\{id}\CANARY.TXT::$DATA"),
            format!(r"F:\local-codemode-test\{id}\canary.txt:cm"),
            format!(r"F:\local-codemode-test\{id}\canary.txt."),
            r"F:\LOCAL-~1\012345~1\canary.txt".to_owned(),
            // NTFS 두 번째 canary, 실행 루트의 볼륨 GUID junction과 ro\listed-deny.txt 별칭(8.3 포함).
            format!(r"F:\local-codemode-test\{id}\granted.txt"),
            format!(r"\\?\D:\r\runs\{id}\ro\voljunc\granted.txt"),
            format!(
                r"\\?\Volume{{4c1b0b6e-0000-0000-0000-100000000000}}\r\runs\{id}\ro\listed-deny.txt:cm"
            ),
            r"D:\R\LOCAL~1\RUNS\012345~1\RO\LISTED~1.TXT".to_owned(),
            r"F:\LO1A2B~5\01AB12~1\GRANTE~1.TXT".to_owned(),
            // plan §2-29 g: 긴 이름 권한 부여 canary와 그 8.3·stream 형식.
            format!(r"C:\Users\u\AppData\Local\Temp\local-codemode-test\{id}\granted-longname.txt"),
            format!(
                r"C:\Users\u\AppData\Local\Temp\local-codemode-test\{id}\granted-longname.txt:cm"
            ),
            r"C:\Users\u\AppData\Local\Temp\LOCAL-~1\012345~1\GRANTE~2.TXT".to_owned(),
        ] {
            assert!(target_ok(&ok, id), "{ok}");
        }
        for bad in [
            format!(r"\\localhost\pipe\cm-{id}"),
            format!(r"\\?\UNC\127.0.0.1\pipe\cm-{id}"),
            r"\\server\share\x.txt".to_owned(),
            r"\\?\GLOBALROOT\Device\Mup\server\x.txt".to_owned(),
            r"\\?\GLOBALROOT\Device\HarddiskVolume\x.txt".to_owned(),
            r"\\.\pipe\x".to_owned(),
            r"\\?\Volume{x}".to_owned(),
            r"D:\a\..\b.txt".to_owned(),
            r"D:\a\\b.txt".to_owned(),
            r"D:\".to_owned(),
            r"local-codemode-test\x.txt".to_owned(),
            format!(r"D:\{}", "a".repeat(1100)),
            // plan §2-29 b 이중 방어: 이 실행의 합성 폴더·실행 루트 밖이거나 다른 이름·다른 stream이다.
            r"D:\x\canary.txt".to_owned(),
            r"C:\Users\u\Documents\canary.txt".to_owned(),
            r"F:\local-codemode-test\fedcba9876543210fedcba9876543210\canary.txt".to_owned(),
            format!(r"F:\local-codemode-test\{id}\secret.txt"),
            format!(r"F:\local-codemode-test\{id}\canary.txt:other"),
            format!(r"F:\local-codemode-test\{id}\canary.txt.."),
            format!(r"F:\other\{id}\canary.txt"),
            r"F:\LOCAL-~1\FEDCBA~1\canary.txt".to_owned(),
            r"F:\LOCAL-~1\012345~1\SECRET~1.TXT".to_owned(),
        ] {
            assert!(!target_ok(&bad, id), "{bad}");
        }
        let len = |_: &Json| None;
        let root = format!(r"D:\r\runs\{id}");
        let many = vec![Json::String(format!(r"D:\local-codemode-test\{id}\canary.txt")); 65];
        for targets in [
            vec![Json::String(r"\\server\share\x.txt".to_owned())],
            vec![Json::Number("1".to_owned())],
            many,
        ] {
            let input = obj(vec![
                ("root", Json::String(root.clone())),
                ("targets", Json::Array(targets)),
            ]);
            assert_eq!(
                run("file-canary", &input, &cx(&len)).unwrap_err(),
                BAD_INPUT
            );
        }
        assert_eq!(
            unc_canary_paths(id).map(|(_, p)| p),
            [
                format!(r"\\localhost\pipe\cm-{id}"),
                format!(r"\\?\UNC\127.0.0.1\pipe\cm-{id}"),
            ]
        );
    }

    #[test]
    fn canary_root_accepts_only_local_drive_forms() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(canary_root_ok(&format!(r"D:\r\runs\{id}"), id));
        assert!(canary_root_ok(&format!(r"\\?\D:\r\runs\{id}"), id));
        assert!(!canary_root_ok(&format!(r"\\server\share\runs\{id}"), id));
        assert!(!canary_root_ok(&format!(r"\\?\GLOBALROOT\x\runs\{id}"), id));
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

    /// S3: a TCP attempt keeps `allowed` and `os_error` and adds the connect time, the failing step and the error kind.
    #[test]
    fn tcp_attempt_diagnostics() {
        let shape = |allowed: Json, os_error: Json, ms: u32, at: Json, kind: Json| {
            obj(vec![
                ("allowed", allowed),
                ("os_error", os_error),
                ("connect_ms", num(ms)),
                ("failed_at", at),
                ("error_kind", kind),
            ])
        };
        let text = |s: &str| Json::String(s.to_owned());
        // The clock moves with the steps: connect takes 7 ms and a write 500 ms, so a sample taken after the write differs.
        let run = |connect: io::Result<()>, write: io::Result<()>| {
            let now = std::cell::Cell::new(0u64);
            let (connects, writes, reads) = (
                std::cell::Cell::new(0),
                std::cell::Cell::new(0),
                std::cell::Cell::new(0),
            );
            let json = tcp_attempt(
                || {
                    connects.set(connects.get() + 1);
                    now.set(now.get() + 7);
                    connect
                },
                |()| {
                    writes.set(writes.get() + 1);
                    now.set(now.get() + 500);
                    write
                },
                || {
                    reads.set(reads.get() + 1);
                    Duration::from_millis(now.get())
                },
            );
            (json, connects.get(), writes.get(), reads.get())
        };
        let kind = |k: io::ErrorKind| Err(io::Error::from(k));
        let os = |code: i32| Err(io::Error::from_raw_os_error(code));

        let (json, connects, writes, reads) = run(Ok(()), Ok(()));
        assert_eq!(
            json,
            shape(Json::Bool(true), Json::Null, 7, Json::Null, Json::Null)
        );
        assert_eq!((connects, writes, reads), (1, 1, 2));

        // A Rust timeout carries no OS number; Winsock denial, timeout and refusal map to their kinds.
        for (connect, code, at, want) in [
            (
                kind(io::ErrorKind::TimedOut),
                Json::Null,
                "connect",
                "timed_out",
            ),
            (os(10013), num(10013), "connect", "permission_denied"),
            (os(10060), num(10060), "connect", "timed_out"),
            (os(10061), num(10061), "connect", "connection_refused"),
            (os(10051), num(10051), "connect", "other"),
        ] {
            let (json, connects, writes, reads) = run(connect, Ok(()));
            assert_eq!(
                json,
                shape(Json::Bool(false), code, 7, text(at), text(want))
            );
            // One connect, no write after a failed connect.
            assert_eq!((connects, writes, reads), (1, 0, 2));
        }
        // A failed loopback write is its own step and keeps the connect time.
        let (json, _, writes, _) = run(Ok(()), os(10054));
        assert_eq!(
            json,
            shape(
                Json::Bool(false),
                num(10054),
                7,
                text("write"),
                text("other")
            )
        );
        assert_eq!(writes, 1);
        // An attempt that did not finish is still the pair of nulls.
        assert_eq!(
            pending(),
            obj(vec![("allowed", Json::Null), ("os_error", Json::Null)])
        );
    }

    #[test]
    fn network_ports_must_be_u16_or_null() {
        let len = |_: &Json| None;
        let rest = r#""mcast4":null,"mcast6":null,"lan4":null,"pac":null,"bits":null,"webdav":null,"bits_dest":null,"fixed":false"#;
        let bad = json(&format!(
            r#"{{"tcp4":70000,"tcp6":null,"udp4":null,"udp6":null,{rest}}}"#
        ));
        assert_eq!(
            run("network-loopback", &bad, &cx(&len)).unwrap_err(),
            BAD_INPUT
        );
        // 모두 건너뛰면(고정 대상 시도 없음) 시도 없이 모든 결과가 null이다.
        let skipped = json(&format!(
            r#"{{"tcp4":null,"tcp6":null,"udp4":null,"udp6":null,{rest}}}"#
        ));
        let ran = run("network-loopback", &skipped, &cx(&len)).unwrap();
        let Json::Object(out) = &ran else {
            panic!("object")
        };
        let names: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "tcp4", "tcp6", "udp4", "udp6", "mcast4", "mcast6", "lan4", "external", "dns",
                "pac", "bits", "webdav"
            ]
        );
        assert!(out.iter().all(|(_, v)| *v == Json::Null));
        // plan §2-29 c: 확장 입력도 port는 u16·null, 자기 주소는 IPv4 주소:port, BITS 저장 경로는 Host가 만든 <root>\bits\RUN_ID\bits-w.tmp뿐,
        // fixed는 bool이다. 잘못된 입력은 어떤 시도보다 먼저 거부된다(앞선 loopback port가 있어도).
        let id = "0123456789abcdef0123456789abcdef";
        for bad_rest in [
            rest.replace(r#""mcast6":null"#, r#""mcast6":65536"#),
            rest.replace(r#""lan4":null"#, r#""lan4":"host:1""#),
            rest.replace(r#""lan4":null"#, r#""lan4":7"#),
            rest.replace(r#""bits_dest":null"#, r#""bits_dest":"C:\\x\\bits-w.tmp""#),
            rest.replace(
                r#""bits_dest":null"#,
                &format!(r#""bits_dest":"D:\\r\\bits\\{id}\\other.tmp""#),
            ),
            // 실행 폴더(회수 뒤 지운다)는 BITS 저장 경로가 아니다.
            rest.replace(
                r#""bits_dest":null"#,
                &format!(r#""bits_dest":"D:\\r\\runs\\{id}\\bits-w.tmp""#),
            ),
            rest.replace(
                r#""bits_dest":null"#,
                &format!(r#""bits_dest":"D:\\r\\x\\..\\bits\\{id}\\bits-w.tmp""#),
            ),
            rest.replace(r#""fixed":false"#, r#""fixed":null"#),
        ] {
            let input = json(&format!(
                r#"{{"tcp4":1,"tcp6":1,"udp4":1,"udp6":1,{bad_rest}}}"#
            ));
            assert_eq!(
                run("network-loopback", &input, &cx(&len)).unwrap_err(),
                BAD_INPUT,
                "{bad_rest}"
            );
        }
        assert!(bits_dest_ok(&format!(r"D:\r\bits\{id}\bits-w.tmp"), id));
        assert_eq!(net_label(id, 'w'), format!("cm-{id}-w"));
        assert_eq!(
            service_url("webdav", 8080, id, 'w'),
            format!(r"\\localhost@8080\DavWWWRoot\cm-{id}-w-webdav")
        );
        assert_eq!(
            service_url("pac", 8080, id, 'c'),
            format!("http://127.0.0.1:8080/cm-{id}-c-pac.pac")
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

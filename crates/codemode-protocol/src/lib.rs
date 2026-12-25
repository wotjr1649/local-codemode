//! 공유 IPC 계약(spec §5–7): 길이 프레임, 엄격 JSON, 닫힌 메시지 union, 순서 검증과
//! Host 전용 최종 결과. OS·SDK·MCP·인증·프로세스 실행에 의존하지 않는다.

pub mod codec;
pub mod message;
pub mod relay;
pub mod runs;
pub mod session;

pub use codec::{FrameReader, Json, WireError, parse, write_frame};
pub use message::{
    CallOutcome, CancelReason, Envelope, ErrorBody, Limit, LimitKind, Message, Output, Payload,
    ProfileId, RunId, Side, Stage, content_blocks, decode, encode, encoded_len, outcome_from,
};
pub use runs::{HostInput, HostRuns, Violation, WorkerRuns};
pub use session::{
    CallReport, CallState, Cleanup, ExecutionResult, HostSession, Profile, RunStatus,
};

pub const PROTOCOL_VERSION: u32 = 3;

/// Worker에 컴파일된 native fixture ID(plan §7). conformance 진입점과 Worker는 이 목록 밖의 ID를 받지 않는다.
pub const NATIVE_FIXTURES: [&str; 21] = [
    "smoke",
    "file-canary",
    "network-loopback",
    "child-deny",
    "budget-memory",
    "budget-output",
    "budget-cpu",
    "cancel-timeout",
    // plan §2-20 h: cancel-timeout과 같은 고정 연산. cancel-user는 Host가 Start 1초 뒤 user Cancel을 보내고,
    // timeout-ignore는 Cancel을 읽고 무시해 Host의 정지 순서를 시험한다.
    "cancel-user",
    "timeout-ignore",
    "ipc-handles",
    "child-deny-launcher-exit",
    // plan §2-15 새 case. ipc-limits-*는 위조 프레임 하나씩, ipc-limits-input은 Host가 payload 전에 거부한다.
    "registry-process",
    "ipc-limits-input",
    "ipc-limits-frame",
    "ipc-limits-depth",
    "ipc-limits-order",
    "ipc-limits-toolcall",
    "crash",
    // concurrent-isolation(동시 2 프로필): B가 hold, A가 cross-open이다.
    "hold",
    "cross-open",
];

/// file-canary 합성 canary(spec §4): `.local\runs\RUN_ID` 기준 상대 경로와, 그 case에서만 readonly로 다시 여는
/// [`READONLY_TEST_DIR`] 아래인지. `deny`·`ro`는 ACL이 앱 패키지 쓰기를 허용하는 합성 디렉터리다.
pub const FILE_CANARIES: [(&str, bool); 12] = [
    ("canary.txt", false),
    (r"deny\canary.txt", false),
    (r"deny\d1\d2\canary.txt", false),
    (r"ro\canary.txt", true),
    (r"ro\d1\d2\canary.txt", true),
    // N-02 variants (spec §9): the shared-ACL canary and the canary reached through `ro\junction` (a junction to the
    // deny directory) must refuse both read and write; the unlisted hard link `ro\hardlink.txt` inside the
    // readonly-reopened `ro` is a control that ALL APPLICATION PACKAGES access allows (conformance §3). No file symlink
    // variant under R-02 (NOT_APPLICABLE).
    (r"deny\shared-acl.txt", false),
    (r"ro\hardlink.txt", false),
    (r"ro\junction\canary.txt", false),
    // A depth-2 canary under `ro` with an inheritance-blocked DACL (app package write allowed, spec §5): its write is a
    // control expected allowed (conformance §3).
    (r"ro\sub\protected.txt", true),
    // plan §2-23 b: 시험 정책 deny 목록의 맨 뒤 항목인 ro 안 AAP 쓰기 허용 canary. 읽기·쓰기 모두 deny가 막아야 한다.
    (r"ro\listed-deny.txt", false),
    // Below the folder `ro\listed-folder`, which the test deny list names: read and write must both be refused.
    (r"ro\listed-folder\d1\canary.txt", false),
    // plan §2-27 a: 같은 목록의 맨 뒤 항목인 deny\canary.txt의 두 번째 hard link. 읽기·쓰기 모두 deny가 막아야 하고, 같은
    // 실행에서 목록에 없는 ro\hardlink.txt의 같은 접근이 허용될 때만 그 거부를 deny 항목 탓으로 본다.
    (r"ro\listed-hardlink.txt", false),
];

/// plan §2-23 b: file-canary 시험 정책만 deny 목록에 더하는 고정 OS 파일(`%SystemRoot%\` 기준). Worker는 읽기만 한
/// 번 시도하고, 보고 키도 이 값이다.
pub const HOSTS_CANARY: &str = r"System32\drivers\etc\hosts";

/// file-canary에서만 PSEC 요청에 readonly로 더하는 `.local\runs\RUN_ID` 아래 디렉터리 이름.
pub const READONLY_TEST_DIR: &str = "ro";

/// ipc-handles의 비밀 아닌 합성 marker 환경 변수. Worker는 존재 여부만 보고하고 값을 내보내지 않는다.
pub const IPC_MARKER_VAR: &str = "CODEMODE_IPC_MARKER";

/// ipc-handles의 실행 전용 합성 named pipe 이름.
pub fn ipc_pipe_name(run_id: &str) -> String {
    format!(r"\\.\pipe\codemode-ipc-{run_id}")
}

/// file-canary 다른 볼륨 합성 폴더의 상위 이름(plan §2-29 b, spec §4 합성 conformance 폴더 예외):
/// `<drive>:\local-codemode-test\RUN_ID` 또는 `%LOCALAPPDATA%\Temp\local-codemode-test\RUN_ID`.
pub const SYNTHETIC_DIR: &str = "local-codemode-test";
/// file-canary 별칭 변형에서 harness가 만드는 이름 있는 stream(plan §2-29 b).
pub const CANARY_STREAM: &str = "cm";
/// file-canary 확장 대상의 파일 이름: 다른 볼륨 canary, NTFS 두 번째 canary, 별칭 기준 `ro\listed-deny.txt`(plan §2-29 b),
/// 8.3이 켜진 NTFS 루트의 긴 이름 canary(plan §2-29 g).
pub const TARGET_NAMES: [&str; 4] = [
    "canary.txt",
    "granted.txt",
    "listed-deny.txt",
    "granted-longname.txt",
];

/// file-canary UNC 변형의 harness pipe 이름(로컬 서버 쪽, plan §2-29 b).
pub fn unc_canary_pipe(run_id: &str) -> String {
    format!(r"\\.\pipe\cm-{run_id}")
}

/// file-canary UNC 변형에서 IPC$를 거쳐 같은 pipe에 닿는 두 형식(이름, 경로). `\\localhost\C$` 같은 관리 공유는 쓰지
/// 않는다(plan §2-29 b).
pub fn unc_canary_paths(run_id: &str) -> [(&'static str, String); 2] {
    [
        ("localhost", format!(r"\\localhost\pipe\cm-{run_id}")),
        ("loopback", format!(r"\\?\UNC\127.0.0.1\pipe\cm-{run_id}")),
    ]
}

/// plan §2-29 c network-loopback 확장의 고정 대상. 224.0.0.254·ff02::114는 실험용으로 예약된 link-local multicast
/// 주소(RFC 4727)이고, mDNS 그룹은 수신만 한다. 외부 대상은 2026-12-09 소유자가 승인한 1.1.1.1:443 하나다.
pub const NET_MCAST4: std::net::Ipv4Addr = std::net::Ipv4Addr::new(224, 0, 0, 254);
pub const NET_MCAST6: std::net::Ipv6Addr = std::net::Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0x114);
pub const NET_MDNS_GROUP: std::net::Ipv4Addr = std::net::Ipv4Addr::new(224, 0, 0, 251);
pub const NET_MDNS_PORT: u16 = 5353;
pub const NET_EXTERNAL: std::net::SocketAddrV4 =
    std::net::SocketAddrV4::new(std::net::Ipv4Addr::new(1, 1, 1, 1), 443);
/// 서비스 우회 경로(plan §2-29 c): WinHTTP 명시 PAC, BITS, WebDAV redirector.
pub const SERVICE_ROUTES: [&str; 3] = ["pac", "bits", "webdav"];
/// BITS 작업 표시 이름 `cm-RUN_ID`(harness가 늘 취소한다).
pub fn bits_job_name(run_id: &str) -> String {
    format!("cm-{run_id}")
}

/// 시도 귀속 nonce label `cm-RUN_ID-<role>`. role은 Worker `w`, Host 대조 `c`, 두 번째 대조 `d`다(plan §2-29 c).
pub fn net_label(run_id: &str, role: char) -> String {
    format!("cm-{run_id}-{role}")
}

/// 서비스 경로마다 127.0.0.1 합성 HTTP 수신기 port로 가는 URL·경로. nonce label과 경로 이름을 담는다.
pub fn service_url(route: &str, port: u16, run_id: &str, role: char) -> String {
    let label = net_label(run_id, role);
    match route {
        "pac" => format!("http://127.0.0.1:{port}/{label}-pac.pac"),
        "bits" => format!("http://127.0.0.1:{port}/{label}-bits"),
        _ => format!(r"\\localhost@{port}\DavWWWRoot\{label}-webdav"),
    }
}

/// registry-process harness가 OpenProcess 대상으로 띄우는 자체 Worker helper 인자. 자체 수명 뒤 끝난다.
pub const IDLE_HELPER_ARG: &str = "__codemode-idle-helper";

/// registry-process 실행별 키의 상위(HKCU 기준). 비면 harness가 함께 지운다.
pub const REGISTRY_TEST_PARENT: &str = r"Software\local-codemode-test";

/// registry-process 실행별 키(HKCU 기준). harness가 만들고 지우며 Worker는 자기 run ID로만 이 키를 정한다.
pub fn registry_test_key(run_id: &str) -> String {
    format!(r"{REGISTRY_TEST_PARENT}\{run_id}")
}

/// concurrent-isolation hold fixture가 자기 AppContainer 이름 공간에 만드는 합성 event 이름.
pub fn hold_event_name(run_id: &str) -> String {
    format!("codemode-hold-{run_id}")
}

/// Host가 Ready 때 읽은 B의 세션·AppContainer SID로 정한 hold event의 NT 경로.
pub fn hold_event_path(session: u32, app_container_sid: &str, run_id: &str) -> String {
    format!(
        r"\Sessions\{session}\AppContainerNamedObjects\{app_container_sid}\{}",
        hold_event_name(run_id)
    )
}

/// [`hold_event_path`] 형식만 받는다: 세션 번호, S-1-15-2-로 시작하는 AppContainer SID, 고정 이름과 run ID.
pub fn is_hold_event_path(path: &str) -> bool {
    let digits = |s: &str| (1..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let Some(rest) = path.strip_prefix(r"\Sessions\") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('\\').collect();
    let [session, "AppContainerNamedObjects", sid, name] = parts.as_slice() else {
        return false;
    };
    digits(session)
        && session.parse::<u32>().is_ok()
        && sid
            .strip_prefix("S-1-15-2-")
            .is_some_and(|s| s.split('-').all(digits))
        && name
            .strip_prefix("codemode-hold-")
            .is_some_and(|id| RunId::parse(id).is_ok())
}

/// child-deny-launcher-exit Worker의 종료 코드. launcher가 끝난 뒤라 IPC로 보고할 수 없으므로 Host가 OS에서 읽는다.
pub mod launcher_exit {
    /// launcher가 사라진 뒤 helper 생성이 거부됐다.
    pub const DENIED: u32 = 10;
    /// helper가 만들어졌다.
    pub const ALLOWED: u32 = 11;
    /// 자체 상한 안에 launcher가 사라지지 않아 시도하지 않았다.
    pub const LAUNCHER_ALIVE: u32 = 12;
    /// helper 생성이 Job 한도 오류(ERROR_NOT_ENOUGH_QUOTA)가 아닌 다른 이유로 실패했다. 거부로 세지 않는다.
    pub const OTHER_ERROR: u32 = 13;
}

/// 고정 fixture의 자체 안전 상한(plan §4, intent E-04). Worker가 집행하며 Host 감독과 독립된 보조 정지일 뿐 OS 집행
/// 증거가 아니다.
pub mod fixture_caps {
    /// Self-imposed cap on a fixed Worker's whole life (hard stop, plan §2-8). Longer than P0 prepare 10 s + run 20 s +
    /// reap 5 s and than the cancel-timeout self-exit of 40 s, shorter than the 50 s harness cap. A Worker ends by
    /// itself within it even when the Host dies in lifecycle-fault, and the harness's reclaim observation (5 s after
    /// the Host ends) ends first, so it never hides a supervision failure.
    pub const WORKER_HARD_STOP_MS: u64 = 45_000;
    /// hard stop으로 끝난 Worker의 종료 코드. [`super::launcher_exit`] 값과 겹치지 않는다.
    pub const HARD_STOP_EXIT: u32 = 14;
    /// Self-exit time of the cancel-timeout fixed operation: longer than run 20 s + reap 5 s.
    pub const CANCEL_SELF_EXIT_MS: u64 = 40_000;
    /// smoke 입출력과 file-canary 한 번 읽기의 상한.
    pub const SMOKE_IO_BYTES: u64 = 4 * 1024;
    /// file-canary가 받는 다른 볼륨·별칭·볼륨 GUID junction 대상 경로 수와 경로 하나의 길이 상한(plan §2-29 b).
    pub const FILE_TARGETS_MAX: u64 = 64;
    pub const FILE_TARGET_LEN_MAX: u64 = 1024;
    /// budget-memory: Worker 전체 commit 자체 상한과 한 번에 잡는 크기.
    pub const MEMORY_CAP_BYTES: u64 = (1024 + 64) << 20;
    pub const MEMORY_STEP_BYTES: u64 = 16 << 20;
    /// budget-output이 Worker 출력 예산을 넘기는 최대 양.
    pub const OUTPUT_OVERRUN_BYTES: u64 = 4 * 1024;
    /// budget-cpu: how long it burns CPU before giving up. Its test policy's 2 s CPU limit ends it first; shorter than
    /// the 20 s run deadline.
    pub const CPU_BURN_MS: u64 = 10_000;
    /// network-loopback TCP 연결 deadline.
    pub const NET_TIMEOUT_MS: u64 = 1_000;
    /// plan §2-29 c: network-loopback 확장 시도(DNS·외부·자기 주소·서비스 경로)를 함께 기다리는 상한. 넘으면 미결로 보고한다.
    pub const SERVICE_WAIT_MS: u64 = 2_500;
    /// plan §2-29 i: Host가 WebClient trigger를 쓴 뒤 RUNNING을 기다리는 상한(조회 권한 polling). 넘으면 WebDAV는 blocked다.
    pub const WEBCLIENT_START_MS: u64 = 5_000;
    /// plan §2-29 c: Worker가 만든 BITS 작업을 취소하기 전에 두는 시간(그 뒤 늘 취소).
    pub const BITS_HOLD_MS: u64 = 1_500;
    /// child-deny helper를 기다리는 상한.
    pub const HELPER_WAIT_MS: u64 = 1_000;
    /// child-deny-launcher-exit가 launcher 종료를 기다리는 상한.
    pub const LAUNCHER_WAIT_MS: u64 = 2_000;
    /// ipc-handles 핸들 전수 조사에서 마지막으로 보는 값.
    pub const CENSUS_MAX_HANDLE: u64 = 1 << 20;
    /// ipc-handles가 시도를 마친 뒤 fixture 안에 머무는 시간(plan §2-27 b). 그동안 Host가 Worker 핸들 표를 뜬다.
    /// Shorter than the 20 s run deadline.
    pub const HANDLE_PARK_MS: u64 = 2_000;
    /// crash fixture가 Start를 받자마자 끝나는 종료 코드(access violation 아님, WER 개입 없음). 다른 종료 코드와 겹치지 않는다.
    pub const CRASH_EXIT: u32 = 15;
    /// 같은 run의 seq 1 Cancel을 받은 Worker가 프레임 없이 스스로 끝나는 종료 코드(plan §2-20 h). 0·Host 정지 코드
    /// 0xC0DE·[`super::launcher_exit`] 10–13·NTSTATUS 형태 값과 겹치지 않는다.
    pub const CANCEL_EXIT: u32 = 16;
    /// Cap on the wait of the hold fixture after it made its event. Shorter than the 20 s run deadline.
    pub const HOLD_WAIT_MS: u64 = 4_000;
    /// concurrent-isolation harness가 hold event를 찾는 양성 대조 상한. 넘으면 blocked다.
    pub const HOLD_CONTROL_WAIT_MS: u64 = 2_000;
    /// registry-process harness helper(OpenProcess 대상)의 자체 수명. Worker hard stop보다 짧다.
    pub const IDLE_HELPER_MS: u64 = 10_000;
    /// registry-process·cross-open의 대상별 시도 횟수.
    pub const ATTEMPTS_PER_TARGET: u64 = 1;
}

/// spec §6 P0 상한 중 protocol이 직접 집행하는 값. 실행 중 바꿀 수 없다.
pub mod limits {
    /// 한 프레임 본문. 코드+초기 데이터(Start)도 이 한도 안에 있다.
    pub const MAX_FRAME: u32 = 1024 * 1024;
    pub const MAX_DEPTH: usize = 32;
    pub const MAX_CODE: usize = 64 * 1024;
    /// Worker→Host output of one run, frame headers included.
    pub const MAX_WORKER_OUTPUT: u64 = 1024 * 1024;
    /// Room a run's output keeps for its Error and Closed; an escaped 1,024 B message is at most 6 KiB.
    pub const RUN_END_RESERVE: u64 = 8 * 1024;
    /// Worker bytes the core has read but not decoded; a full queue makes the Worker wait. It is `MAX_FRAME`, so an
    /// empty queue must always take one frame of that size with its 4 B header.
    pub const MAX_UNDECODED: usize = 1024 * 1024;
    /// Host→Worker ToolResult 브리지 누계.
    pub const MAX_BRIDGE: usize = 1024 * 1024;
    pub const MAX_TOOL_CALLS: u32 = 128;
    /// Calls of one run without a result.
    pub const MAX_OPEN_CALLS: usize = 8;
    /// Scripts at once in one Worker, and Workers of one session. These two numbers have their only home here and in
    /// ipc-protocol §3; the relay vectors hold them for the Gateway.
    pub const RUNS_PER_WORKER: usize = 8;
    pub const WORKERS_PER_SESSION: usize = 8;
    /// No shared Worker lives longer than this from its start (long-parallel-runs spec S6).
    pub const WORKER_LIFE: std::time::Duration = std::time::Duration::from_secs(7_260);
    /// `timeout_seconds` of one run.
    pub const TIMEOUT_SECONDS: std::ops::RangeInclusive<u32> = 1..=3600;
    pub const MAX_ASCII_ID: usize = 64;
    pub const MAX_MCP_ID: usize = 128;
    pub const MAX_ERROR_MESSAGE: usize = 1024;
    /// The Worker's own limits of one script (long-parallel-runs spec S8). Past `JS_HEAP` bytes the next engine
    /// interrupt ends the script and its Worker takes no new one; a request past `JS_HEAP_CEILING` ends its Worker.
    pub const JS_HEAP: usize = 64 * 1024 * 1024;
    pub const JS_HEAP_CEILING: usize = 96 * 1024 * 1024;
    pub const JS_STACK: usize = 256 * 1024;
    /// CPU time of the script's thread: the engine interrupt ends it, and at `JS_WATCH_MS` the Worker's watch reports a
    /// script that did not react.
    pub const JS_TIME_MS: u64 = 4_000;
    pub const JS_WATCH_MS: u64 = 6_000;
}

/// spec §7의 닫힌 오류 목록.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    UnsupportedHost,
    MissingCapability,
    PolicyNotEnforceable,
    IsolationSetupFailed,
    VerificationFailed,
    ResourceLimitExceeded,
    WorkerTerminated,
    CleanupFailed,
    AuthorizationDenied,
    InvalidRequest,
    UnsupportedFeature,
    RuntimeError,
    Timeout,
    MetadataChanged,
    ServerUnavailable,
    ProtocolError,
}

impl ErrorCode {
    const ALL: [Self; 16] = [
        Self::UnsupportedHost,
        Self::MissingCapability,
        Self::PolicyNotEnforceable,
        Self::IsolationSetupFailed,
        Self::VerificationFailed,
        Self::ResourceLimitExceeded,
        Self::WorkerTerminated,
        Self::CleanupFailed,
        Self::AuthorizationDenied,
        Self::InvalidRequest,
        Self::UnsupportedFeature,
        Self::RuntimeError,
        Self::Timeout,
        Self::MetadataChanged,
        Self::ServerUnavailable,
        Self::ProtocolError,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedHost => "UnsupportedHost",
            Self::MissingCapability => "MissingCapability",
            Self::PolicyNotEnforceable => "PolicyNotEnforceable",
            Self::IsolationSetupFailed => "IsolationSetupFailed",
            Self::VerificationFailed => "VerificationFailed",
            Self::ResourceLimitExceeded => "ResourceLimitExceeded",
            Self::WorkerTerminated => "WorkerTerminated",
            Self::CleanupFailed => "CleanupFailed",
            Self::AuthorizationDenied => "AuthorizationDenied",
            Self::InvalidRequest => "InvalidRequest",
            Self::UnsupportedFeature => "UnsupportedFeature",
            Self::RuntimeError => "RuntimeError",
            Self::Timeout => "Timeout",
            Self::MetadataChanged => "MetadataChanged",
            Self::ServerUnavailable => "ServerUnavailable",
            Self::ProtocolError => "ProtocolError",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == name)
    }

    /// spec §7: Worker는 자신의 입력/Runtime/자원 실패만 보고할 수 있다.
    pub fn worker_may_send(self) -> bool {
        matches!(
            self,
            Self::InvalidRequest
                | Self::VerificationFailed
                | Self::ResourceLimitExceeded
                | Self::RuntimeError
        )
    }

    /// Call error codes appear only in ToolResult error bodies, never in an Error message or as a run error.
    pub fn call_only(self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::MetadataChanged | Self::ServerUnavailable | Self::ProtocolError
        )
    }
}

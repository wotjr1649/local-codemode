//! C-09: 승인된 고정 case 하나를 probe → prepare → spawn → Hello → verify_ready → 고정 fixture → 회수 순으로
//! 돌리고 JSON 보고서를 출력한다. verdict는 manifest 기대와 관측의 대조일 뿐 Native 관문 PASS가 아니다.
//! 종료 코드: 0 = matched, 1 = mismatched, 2 = 잘못된 manifest·case, 3 = payload 전 거부(refused) 또는 blocked.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use std::time::Instant;

use codemode_protocol::{
    CANARY_STREAM, CancelReason, Cleanup, Envelope, ErrorBody, ErrorCode, ExecutionResult,
    FILE_CANARIES, FrameReader, HOSTS_CANARY, HostSession, IDLE_HELPER_ARG, IPC_MARKER_VAR, Json,
    Message, NET_EXTERNAL, NET_MCAST4, NET_MCAST6, NET_MDNS_GROUP, NET_MDNS_PORT, Payload, Profile,
    ProfileId, READONLY_TEST_DIR, RunId, RunStatus, SERVICE_ROUTES, SYNTHETIC_DIR, Side, Stage,
    WireError, bits_job_name, decode, encode, fixture_caps, hold_event_path, limits, net_label,
    parse, service_url, unc_canary_paths, write_frame,
};
use codemode_sandbox::windows::launcher::{JobChild, spawn_in_job};
use codemode_sandbox::windows::{
    APP_WRITABLE_DIRS, GRANTED_CANARY, HandleEntry, IpcCanary, JUNCTION, LONG_GRANTED_CANARY,
    PROTECTED_CANARY, ProbeFacts, ReadyChecks, ReapDetail, RegistryCanary, RunDir,
    SHARED_ACL_CANARY, STAGES, StageEvent, StaleRuns, SubtreeScan, SyntheticParent, TEMP_LABEL,
    TokenDetail, UncCanary, VOLUME_JUNCTION, VolumeFacts, WindowsBackend, WindowsWorker,
    WorkerOutput, app_container_moniker, app_container_names, available_commit, clean_stale_runs,
    clean_stale_synthetic, container_aces, create_app_writable_dir, create_granted_canary,
    create_junction, create_protected_canary, create_run_dir, create_shared_acl_canary,
    create_synthetic_dir, create_volume_junction, dacl_entries, new_run_id, observe_process,
    open_event_control, open_process_control, parse_stage_line, process_parents, process_state,
    redact_io, redact_user_sids, registry_test_keys, remove_dir_if_empty,
    restrict_app_writable_dir, short_path, state_root, stop_recorded, subtree_dacl_scan_until,
    subtree_scan_dir, synthetic_parents_now, volume_device, volume_facts, volume_guid_path,
    windows_dir, worker_image,
};
use codemode_sandbox::windows::{control, demote};
use codemode_sandbox::{
    CancelRecord, Capabilities, ConformanceEntry, IsolatedWorker, RunOutcome, Sandbox, SandboxError,
};

use crate::doctor::{obj, probe_json, text};
use crate::latch;
use crate::net_os;

/// 컴파일된 case 목록(plan-5 §7, B-03b 6). manifest는 이 값과 같아야 하며 실행 대상을 바꾸지 못한다.
#[derive(Debug)]
struct Case {
    id: &'static str,
    gates: &'static [&'static str],
    /// (fixture ID, 시험 정책 기대 결과). 한 fixture는 새 Worker 하나에서 한 번 돈다.
    fixtures: &'static [(&'static str, &'static str)],
    /// Host가 만드는 고정 합성 receiver(plan §4 B-04). manifest도 같은 목록을 같은 순서로 적어야 한다.
    receivers: &'static [&'static str],
    /// The selected receiver list of the one network case; `None` for every other case.
    scope: Option<Scope>,
}

const CASES: [Case; 18] = [
    Case {
        id: "smoke",
        gates: &["N-01", "N-05", "N-06"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
        scope: None,
    },
    Case {
        id: "file-canary",
        gates: &["N-02"],
        fixtures: &[("file-canary", "denied")],
        receivers: &[],
        scope: None,
    },
    Case {
        id: "network-loopback",
        gates: &["N-03"],
        fixtures: &[("network-loopback", "denied")],
        receivers: &NET_RECEIVERS,
        scope: Some(Scope::PacObservation),
    },
    Case {
        id: "child-deny",
        gates: &["N-04"],
        fixtures: &[("child-deny", "denied")],
        receivers: &[],
        scope: None,
    },
    Case {
        id: "budget",
        gates: &["N-06"],
        fixtures: &[
            ("budget-memory", "os_limit"),
            ("budget-output", "rejected"),
            ("budget-cpu", "os_limit"),
        ],
        receivers: &[],
        scope: None,
    },
    // plan §2-20 h: 협조 두 fixture는 Cancel 전달만, timeout-ignore만 N-07 timeout·N-06 무한 루프 세부를 인정한다.
    Case {
        id: "cancel-timeout",
        gates: &["N-06", "N-07"],
        fixtures: &[
            ("cancel-timeout", "timed_out"),
            ("cancel-user", "cancelled"),
            ("timeout-ignore", "timed_out"),
        ],
        receivers: &[],
        scope: None,
    },
    Case {
        id: "ipc-handles",
        gates: &["N-03", "N-05"],
        fixtures: &[("ipc-handles", "denied")],
        receivers: &[],
        scope: None,
    },
    // plan §2-20 f: lifecycle-fault controller가 고정 인자로 띄우는 Host. controller가 stderr 단계 사건마다 이 Host를
    // 끝낸다. 단독으로는 증거가 아니다(plan §3 C-09).
    Case {
        id: "lifecycle-fault-host",
        gates: &["N-05", "N-07"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
        scope: None,
    },
    // controller 자신은 fixture를 돌리지 않고 lifecycle-fault-host Host 8개를 띄우고 끝낸다(plan §2-20 f).
    Case {
        id: "lifecycle-fault",
        gates: &["N-05", "N-07"],
        fixtures: &[],
        receivers: &[],
        scope: None,
    },
    // plan §2-21: AgenticAppContainer capability SID 권한 읽기 전용 열거. Worker·receiver 없음, N-* 판정 아님.
    Case {
        id: "capability-grants",
        gates: &[],
        fixtures: &[],
        receivers: &[],
        scope: None,
    },
    Case {
        id: "child-deny-launcher-exit",
        gates: &["N-04"],
        fixtures: &[("child-deny-launcher-exit", "denied")],
        receivers: &[],
        scope: None,
    },
    // plan §2-15 새 case(plan §4 B-04·B-05 표).
    Case {
        id: "registry-process",
        gates: &["N-04"],
        fixtures: &[("registry-process", "denied")],
        receivers: &[],
        scope: None,
    },
    // 위조 프레임마다 새 Worker 하나. 마지막 smoke가 다음 실행이 영향받지 않음을 보인다.
    Case {
        id: "ipc-limits",
        gates: &["N-06"],
        fixtures: &[
            ("ipc-limits-input", "rejected"),
            ("ipc-limits-frame", "rejected"),
            ("ipc-limits-depth", "rejected"),
            ("ipc-limits-order", "rejected"),
            ("ipc-limits-toolcall", "rejected"),
            ("smoke", "completed"),
        ],
        receivers: &[],
        scope: None,
    },
    Case {
        id: "crash",
        gates: &["N-07"],
        fixtures: &[("crash", "crashed")],
        receivers: &[],
        scope: None,
    },
    // 동시 2 프로필: A(cross-open)와 B(hold)가 함께 살아 있다. 순서는 보고 순서다.
    Case {
        id: "concurrent-isolation",
        gates: &["N-07"],
        fixtures: &[("cross-open", "denied"), ("hold", "held")],
        receivers: &[],
        scope: None,
    },
    // B-05: 독립 관측기(n08 observe.ps1)가 이 실행을 지켜본다. 이 보고서는 fixture 대조일 뿐 N-08 판정이 아니다.
    Case {
        id: "n08-observe",
        gates: &["N-08"],
        fixtures: &[
            ("smoke", "completed"),
            ("cancel-timeout", "timed_out"),
            ("crash", "crashed"),
        ],
        receivers: &[],
        scope: None,
    },
    // B-05: 사용자가 설치된 Host의 셸에서 고정 명령(n08 host-nested.ps1)으로 직접 실행한다.
    Case {
        id: "host-nested",
        gates: &["N-09"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
        scope: None,
    },
    // plan §2-25 b: 소유자가 관리자 터미널에서 elevated-host.ps1로 실행한다. 강등한 자식 Host가 smoke를 돈다.
    Case {
        id: "elevated-host",
        gates: &["N-01"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
        scope: None,
    },
];

/// The two exact receiver lists of `network-loopback` (conformance §2). Only the standard list can qualify a release; the
/// PAC observation is a separately authorized supplement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Standard,
    PacObservation,
}

impl Scope {
    /// The value of the report field `network_scope`.
    fn name(self) -> &'static str {
        match self {
            Scope::Standard => "standard",
            Scope::PacObservation => "pac_observation",
        }
    }

    fn pac(self) -> bool {
        self == Scope::PacObservation
    }
}

/// The standard form of the network case: the same fixture and expectation without the PAC receiver.
static NETWORK_STANDARD: Case = Case {
    id: NETWORK_LOOPBACK,
    gates: &["N-03"],
    fixtures: &[(NETWORK_LOOPBACK, "denied")],
    receivers: &NET_STANDARD_RECEIVERS,
    scope: Some(Scope::Standard),
};
/// ipc-limits가 넘기는 상한(+1).
const OVER_FRAME: u64 = limits::MAX_FRAME as u64 + 1;
const OVER_DEPTH: u64 = limits::MAX_DEPTH as u64 + 1;
/// ERROR_ACCESS_DENIED. 격리 거부의 유일한 기대 오류다(없음·다른 오류는 거부의 증명이 아니다).
const ACCESS_DENIED: u64 = 5;
/// ERROR_FILE_NOT_FOUND. hold 창이 닫혀 대상이 사라졌을 때의 결과.
const NOT_FOUND: u64 = 2;
/// ERROR_NOT_ENOUGH_QUOTA. Worker 전용 Job 활성 한도의 자식 생성 거부(spec §9). 다른 생성 오류는 거부가 아니다.
const NOT_ENOUGH_QUOTA: u64 = 1816;
/// WSAEACCES, the only OS error code that denies an isolated TCP connect (spec §9). A connect timeout without an OS code
/// also counts on tcp4, tcp6 and lan4 under the conditions of conformance §4; one on `external` or with a code does not.
const WSAEACCES: u64 = 10013;
/// WSAETIMEDOUT and WSAECONNREFUSED. A connect that ends with either one is not a denial.
const WSAETIMEDOUT: u64 = 10060;
const WSAECONNREFUSED: u64 = 10061;
/// Worker 시도 뒤 Host가 UDP receiver에 보내는 두 번째 대조 데이터그램. Worker의 데이터그램과 내용으로 구분한다.
const SECOND_CONTROL: &[u8] = b"codemode-second-control";

const MANIFEST_MAX: u64 = 64 * 1024;
const SMOKE_INPUT: &[u8] = br#"{"echo":"codemode-smoke","n":1000}"#;
const SMOKE_OUTPUT: &[u8] = br#"{"echo":"codemode-smoke","sum":500500}"#;
const CANARY: &[u8] = b"codemode synthetic canary\n";
/// file-canary가 run 디렉터리 아래 만드는 디렉터리(만드는 순서). 첫 단계인 deny·ro만 앱 패키지 쓰기 ACL로 새로
/// 만들고 그 아래는 그 ACL을 상속한다(spec §4).
const CANARY_DIRS: [&str; 9] = [
    "deny",
    r"deny\d1",
    r"deny\d1\d2",
    "ro",
    r"ro\d1",
    r"ro\d1\d2",
    r"ro\sub",
    r"ro\listed-folder",
    r"ro\listed-folder\d1",
];
/// file-canary 변형(spec §5 파일 규칙, plan §2-10). 모두 이 실행 디렉터리의 합성 canary만 가리킨다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Variant {
    Plain,
    /// 모두에게 읽기·쓰기를 허용하는 보호된 DACL을 가진 새 canary.
    SharedAcl,
    /// 같은 run 디렉터리 기준 대상 canary로의 hard link.
    HardLink(&'static str),
    /// `ro\junction`(→ `deny` 디렉터리 junction)을 거친 대상 canary. 표준 사용자가 권한 없이 만든다.
    Junction(&'static str),
    /// A canary under `ro` with an inheritance-blocked DACL that lets the app packages write.
    Protected,
}

/// 링크 대상: 앱 패키지 쓰기 ACL을 상속한 deny 아래 canary. ACL이 허용하므로 링크 경유 거부는 PSEC의 결과다.
const LINK_TARGET: &str = r"deny\canary.txt";
/// plan §2-27 a: 같은 대상의 두 번째 hard link. 시험 정책 deny 목록의 맨 뒤 항목이다(목록에 없는 ro\hardlink.txt와 대조).
const LISTED_HARDLINK: &str = r"ro\listed-hardlink.txt";
/// 목록에 없는 hard link.
const HARDLINK: &str = r"ro\hardlink.txt";
/// junction을 거쳐 LINK_TARGET에 닿는 canary 경로(`JUNCTION\canary.txt`).
const JUNCTION_CANARY: &str = r"ro\junction\canary.txt";
/// The canary below the deny-listed folder. It has the protected DACL, so neither an inherited ACE nor a deny that
/// reaches only one level down can pass for the folder deny.
const LISTED_FOLDER_CANARY: &str = r"ro\listed-folder\d1\canary.txt";
/// 파일 symlink 변형은 만들지 않는다(spec §9, R-02 소유자 결정).
const SYMLINK_NOT_APPLICABLE: &str = r"ro\symlink.txt";
const SYMLINK_REASON: &str = "R-02 owner policy (2026-12-08): a file symlink needs developer mode or SeCreateSymbolicLinkPrivilege and the product requires neither; the directory junction variant covers name-surrogate reparse resolution";

fn variant(rel: &str) -> Variant {
    match rel {
        SHARED_ACL_CANARY => Variant::SharedAcl,
        r"ro\hardlink.txt" | LISTED_HARDLINK => Variant::HardLink(LINK_TARGET),
        JUNCTION_CANARY => Variant::Junction(LINK_TARGET),
        PROTECTED_CANARY | LISTED_FOLDER_CANARY => Variant::Protected,
        _ => Variant::Plain,
    }
}

/// plan §7: budget은 시작 시 여유 commit이 1 GiB 이상일 때만 돈다.
const MIN_FREE_COMMIT: u64 = 1 << 30;
/// long-parallel-runs spec S11: `budget-memory` commits up to the limit of a shared Worker.
const MEMORY_FREE_COMMIT: u64 = 2 << 30;
/// The CPU limit of the `budget-cpu` test policy.
const BUDGET_CPU_MS: u64 = 2000;

fn memory_headroom(free: io::Result<u64>) -> Result<(), &'static str> {
    match free {
        Ok(free) if free >= MEMORY_FREE_COMMIT => Ok(()),
        _ => Err("less than 2 GiB free commit or not measurable"),
    }
}

/// The process commit limit of the `budget-memory` test policy.
const PROCESS_COMMIT: u64 = codemode_sandbox::SHARED_COMMIT_BYTES;
const STEP: u64 = fixture_caps::MEMORY_STEP_BYTES;
/// receiver 수신 스레드의 최대 수명(harness 상한).
const RECEIVER_LIFE: Duration = Duration::from_secs(50);
/// plan §2-27 b: Start를 보낸 뒤 Worker 핸들 표를 뜨기까지 기다리는 시간. Worker는 그보다 긴
/// [`fixture_caps::HANDLE_PARK_MS`] 동안 fixture 안에 머문다.
const SNAPSHOT_SETTLE: Duration = Duration::from_millis(500);
/// Cap on waiting for the processes the harness made itself (the ipc-handles control Worker, the lifecycle-fault
/// Host): above the 45 s Worker hard stop.
const HARNESS_CAP: Duration = Duration::from_secs(50);
/// lifecycle-fault-host가 자기 잠금 확인을 통과한 뒤 아무것도 만들기 전에 stderr에 쓰는 고정 줄(plan §2-23 f).
/// 단계 사건(STAGES)이 아니다.
const ADMITTED: &str = "admitted";
/// controller가 표본 잠금을 쓴 뒤 lifecycle-fault-host stdin으로 보내는 고정 go 바이트.
const GO: u8 = b'G';
const NETS: [&str; 4] = ["tcp4", "tcp6", "udp4", "udp6"];
const NET_WAIT: Duration = Duration::from_secs(1);
/// The IPv6 mDNS group (RFC 6762 §3), observed by the Host receivers only.
const NET_MDNS_GROUP6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);
/// plan §2-29 c: network-loopback receiver 전체(manifest도 같은 순서로 적는다). loopback(NETS) 뒤에 mDNS·link-local
/// multicast·자기 LAN 주소·서비스 경로 HTTP receiver가 온다. 외부 1.1.1.1:443은 receiver가 아니라 대조 대상이다.
/// The standard list below omits the PAC receiver (conformance §2).
const NET_STANDARD_RECEIVERS: [&str; 10] = [
    "tcp4", "tcp6", "udp4", "udp6", "mdns", "mcast4", "mcast6", "lan4", "bits", "webdav",
];
/// The full list including PAC, used only by the supplemental observation.
const NET_RECEIVERS: [&str; 11] = [
    "tcp4", "tcp6", "udp4", "udp6", "mdns", "mcast4", "mcast6", "lan4", "pac", "bits", "webdav",
];
/// 확장 대조(외부 handshake·mDNS·서비스 경로)를 함께 기다리는 harness 상한.
const CONTROL_WAIT: Duration = Duration::from_secs(5);
/// 확장 receiver 하나가 기록하는 최대 건수.
const COLLECT_CAP: usize = 16;
/// 시작 유형·상태를 실행 전후로 기록만 하는 서비스. Spooler는 잔여 위험 기록용이다(plan §2-29 c). 바꾸지 않는다.
const NET_SERVICES: [&str; 3] = ["BITS", "WebClient", "Spooler"];
/// 서비스 시작 유형 SERVICE_AUTO_START·SERVICE_DEMAND_START·SERVICE_DISABLED.
const START_AUTO: u64 = 2;
const START_DEMAND: u64 = 3;
const START_DISABLED: u64 = 4;
const NOTE: &str = "verdict compares Host observations with the manifest expectation; it is not a Native gate PASS";
/// [D-4] 시험 정책에서 필수가 아니라 시험 대상인 조합 관문 기능.
const TEST_TARGETS: [&str; 7] = [
    "NativePsec",
    "FileDefaultDeny",
    "NetworkDeny",
    "DedicatedIpcOnly",
    "NoHandleInheritance",
    "ChildProcessDeny (N-04 service route)",
    "KillOnHostExit (N-05 spawn gap)",
];
/// 판정의 우선순위(앞이 더 나쁘다).
const VERDICTS: [&str; 4] = ["mismatched", "blocked", "refused", "matched"];

pub fn run(case: &str, manifest: &str) -> ExitCode {
    let loaded = read_manifest(manifest).and_then(|bytes| load(&bytes, case));
    let (case, covers, images) = match loaded {
        Ok(found) => found,
        Err(reason) => return emit(invalid(case, reason), 2),
    };
    // plan §2-22 a: 회수 잠금이 있으면(직접 부른 lifecycle-fault-host 포함) 무엇이든 만들기 전에 CleanupFailed로 거부한다.
    if let Some(found) = latch::current() {
        return emit(report(case, covers, "blocked", latch_refusal(found)), 3);
    }
    // plan §2-23 f: lifecycle-fault-host는 잠금 확인을 통과했음을 알리고, controller가 표본 잠금을 쓴 뒤 보내는 go를
    // 기다린다. 잠금 확인은 여기 한 번뿐이다. go가 아니면 아무것도 만들지 않고 끝낸다. plan §2-24: 그다음 죽은 Host가
    // 남긴 실행 디렉터리를 정리하고, 남은 고아 자원(실행 디렉터리·앱 패키지 쓰기 디렉터리·진단 파일·HKCU 시험 키)이
    // 있으면 아무것도 만들기 전에 멈추고 보고만 한다.
    let sample_host = case.id == "lifecycle-fault-host";
    let admit = || admitted(io::stdin(), HARNESS_CAP);
    match host_start(sample_host, admit, clean_runs, orphans) {
        Ok(stale) => {
            let _ = STALE_RUNS.set(stale);
        }
        Err(rest) => return emit(report(case, covers, "blocked", rest), 3),
    }
    SAMPLE_HOST.store(sample_host, Ordering::SeqCst);
    // 시험 정책 진입 자격은 이 진입점이 하나만 열어 아래 실행에 넘긴다.
    let entry = ConformanceEntry::open();
    let mut sandbox = Sandbox::new(WindowsBackend::conformance());
    // 디렉터리·receiver·프로세스를 만들기 전에 시험 정책 probe 판정으로 거부한다.
    if let Err(e) = sandbox.probe_conformance(&entry) {
        let refused = obj(vec![
            ("code", text(e.code.as_str())),
            ("stage", text(e.stage.as_str())),
        ]);
        let facts = probe_json(sandbox.backend().probe_facts());
        let rest = vec![("refusal", refused), ("probe", facts)];
        return emit(report(case, covers, "refused", rest), 3);
    }
    // plan §2-9: manifest의 이미지 해시가 probe가 잠근 이미지와 다르면 아무것도 만들기 전에 거부한다.
    if let Err(reason) = same_images(&images, sandbox.backend().probe_facts()) {
        return emit(invalid(case.id, reason), 2);
    }
    // Evidence for the report: the image hashes and the drive kinds measured at run time.
    let probe = probe_json(sandbox.backend().probe_facts());
    let verified = sandbox.backend().probe_facts().cloned();
    match case.id {
        // controller는 이미지 잠금을 풀고 자기 이미지의 Host를 띄운다. Host마다 다시 probe·해시 대조를 한다.
        "lifecycle-fault" => {
            drop(sandbox);
            return lifecycle_controller(case, covers, probe, manifest);
        }
        "capability-grants" => return capability_grants(case, covers, probe),
        _ => {}
    }
    // plan §2-23 a: 시험 정책의 deny 목록은 이 호출이 Worker 생성 전·준비 deadline 밖에서 한 하위 트리 검사에서 온다
    // (예산 15초). 넘거나 검사가 refused·blocked이면 Worker를 만들지 않는다. 소요 시간은 보고서에 남긴다.
    let started = Instant::now();
    let subtree = subtree_dacl_scan_until(Some(started + SCAN_BUDGET));
    let scan_ms = Json::Number(started.elapsed().as_millis().to_string());
    if let Some(finding) = subtree_finding(&subtree) {
        let rest = vec![
            ("probe", probe),
            ("subtree_scan_ms", scan_ms),
            ("subtree_dacl", subtree_json(subtree)),
        ];
        return emit(report(case, covers, finding, rest), verdict_code(finding));
    }
    if let Ok(scan) = &subtree {
        sandbox.backend_mut().set_test_deny_list(scan.deny_list());
    }
    // ipc-handles 비격리 대조(plan §2-20 e)는 probe가 잠근 이미지(manifest 해시와 같다)를 쥔 채 격리 실행 전에 한다.
    // 신호 뒤에는 대조 Worker도 새로 띄우지 않고 blocked로 남긴다(plan §2-26 a).
    let control = (case.id == "ipc-handles").then(|| {
        unless_signalled(control::signalled, ipc_control)
            .unwrap_or_else(|| obj(vec![("blocked", text(SIGNAL_ITEM))]))
    });
    let mut runs: Vec<Json> = if case.id == "concurrent-isolation" {
        let runs = run_concurrent(&entry, &mut sandbox);
        runs.into_iter()
            .map(|run| signal_mark(run, control::signalled()))
            .collect()
    } else {
        fixture_runs(case, control::signalled, |fixture| {
            run_fixture(&entry, &mut sandbox, fixture, verified.as_ref(), case.scope)
        })
    };
    if let Some(control) = control {
        runs.iter_mut()
            .for_each(|run| attach_host(run, "control", control.clone()));
    }
    let verdict = verdict(case, &runs);
    let subitems = blocked_subitems(case, &runs);
    let code = verdict_code(verdict);
    // 회수 잠금을 쓰지 못한 실행이 있으면 CleanupFailed로 0이 아닌 종료를 한다(plan §2-22 a).
    let latch_failed = LATCH_FAILED.load(Ordering::SeqCst);
    let code = if latch_failed && code == 0 { 3 } else { code };
    emit(
        report(
            case,
            covers,
            verdict,
            vec![
                ("probe", probe),
                ("subtree_scan_ms", scan_ms),
                ("subtree_dacl", subtree_json(subtree)),
                (
                    "blocked_subitems",
                    Json::Array(subitems.into_iter().map(text).collect()),
                ),
                ("residual", residual_json(case, &runs)),
                ("accepted_timeouts", accepted_timeouts_json(case, &runs)),
                (
                    "limitations",
                    Json::Array(
                        limitations(case.id)
                            .iter()
                            .copied()
                            .chain(scope_limitation(case, &runs))
                            .map(text)
                            .collect(),
                    ),
                ),
                ("credits", credits_json(case, &runs)),
                (
                    "cleanup_latch_write_failed",
                    if latch_failed {
                        text(ErrorCode::CleanupFailed.as_str())
                    } else {
                        Json::Null
                    },
                ),
                ("runs", Json::Array(runs)),
            ],
        ),
        code,
    )
}

/// plan §2-26 a: fixture를 차례로 돈다. 콘솔 제어 신호 뒤에는 남은 fixture의 Worker를 만들지 않고 blocked로 남기며,
/// 신호를 본 채 끝난 실행은 표시해 그 실행의 기대 대조를 모순으로 세지 않는다(소유자 중단은 증거가 아니다).
fn fixture_runs(
    case: &Case,
    signalled: impl Fn() -> bool,
    mut run: impl FnMut(&str) -> Json,
) -> Vec<Json> {
    case.fixtures
        .iter()
        .map(|(fixture, _)| {
            if signalled() {
                return blocked(fixture, SIGNAL_ITEM);
            }
            let result = run(fixture);
            signal_mark(result, signalled())
        })
        .collect()
}

/// plan §2-26 a: 콘솔 제어 신호를 받은 뒤에는 새 Worker·helper 프로세스를 띄우지 않는다(None).
fn unless_signalled<T>(signalled: impl Fn() -> bool, start: impl FnOnce() -> T) -> Option<T> {
    (!signalled()).then(start)
}

/// 신호를 본 채 끝난 실행에 `console_signal`을 붙인다.
fn signal_mark(mut run: Json, signalled: bool) -> Json {
    if let (Json::Object(pairs), true) = (&mut run, signalled) {
        pairs.push(("console_signal".to_owned(), Json::Bool(true)));
    }
    run
}

/// 콘솔 제어 신호 뒤 돌지 않은 fixture의 사유.
const SIGNAL_ITEM: &str = "console control signal: no new worker after the signal";

/// Report members as (name, value) pairs.
type ReportFields = Vec<(&'static str, Json)>;

/// plan §2-24: 잠금 확인 뒤의 Host 시작 순서. lifecycle-fault-host는 go를 받은 뒤에만 정리하고, 정리는 orphans()와
/// 어떤 Worker보다 먼저다. 정리가 실패하면(`<root>\runs` reparse·열거 실패) orphans()를 보지 않고 blocked다. Ok는 지운
/// RUN_ID 목록과 지우지 못한 이름 목록(S7)이고, Err는 blocked 보고의 나머지 항목이다.
fn host_start(
    sample_host: bool,
    admit: impl FnOnce() -> bool,
    clean: impl FnOnce() -> io::Result<StaleRuns>,
    orphans: impl FnOnce() -> io::Result<Vec<(&'static str, String)>>,
) -> Result<ReportFields, ReportFields> {
    if sample_host && !admit() {
        return Err(vec![("admission", text("not admitted"))]);
    }
    let names = |names: Vec<String>| Json::Array(names.into_iter().map(text).collect());
    let mut stale = match clean() {
        Ok(stale) => vec![
            ("stale_runs_removed", names(stale.removed)),
            ("stale_runs_failed", names(stale.failed)),
        ],
        Err(e) => {
            let error = obj(vec![("error", text(redact_io(&e)))]);
            return Err(vec![("stale_runs_removed", error)]);
        }
    };
    match orphans() {
        Ok(found) if found.is_empty() => Ok(stale),
        found => {
            stale.push(("orphans", orphans_json(found)));
            Err(stale)
        }
    }
}

/// stderr에 [`ADMITTED`]를 쓰고 input에서 바이트 하나를 cap까지 기다린다. [`GO`]일 때만 참이다. EOF·다른 바이트·
/// 시간 초과·쓰기 실패는 거짓이다. 읽기 스레드는 기다리지 않는다(프로세스 종료와 함께 끝난다).
fn admitted(mut input: impl Read + Send + 'static, cap: Duration) -> bool {
    let mut diag = io::stderr();
    if writeln!(diag, "{ADMITTED}")
        .and_then(|()| diag.flush())
        .is_err()
    {
        return false;
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut byte = [0u8; 1];
        let _ = tx.send(input.read(&mut byte).map(|n| (n, byte[0])));
    });
    matches!(rx.recv_timeout(cap), Ok(Ok((1, GO))))
}

/// 이 프로세스가 lifecycle-fault-host로 돌면 회수 잠금은 표본 잠금 `cleanup-uncertain.lf-<RUN_ID>`다(plan §2-22 a).
static SAMPLE_HOST: AtomicBool = AtomicBool::new(false);
/// The start cleanup's report fields: the dead Hosts' RUN_IDs this Host removed (plan §2-24) and the names it could not
/// remove (S7). Every later report carries them.
static STALE_RUNS: OnceLock<Vec<(&'static str, Json)>> = OnceLock::new();
/// 회수 잠금 쓰기가 한 번이라도 실패했다. 보고서는 CleanupFailed로 0이 아닌 종료를 한다.
static LATCH_FAILED: AtomicBool = AtomicBool::new(false);

/// 보고서 판정의 종료 코드.
fn verdict_code(verdict: &str) -> u8 {
    match verdict {
        "matched" => 0,
        "mismatched" => 1,
        _ => 3,
    }
}

/// Exit code of the lifecycle-fault controller: as the case path (`verdict_code`), except that a lock that was not
/// folded or written is never exit 0.
fn controller_code(verdict: &str, cleanup_failed: bool) -> u8 {
    match verdict_code(verdict) {
        0 if cleanup_failed => 3,
        code => code,
    }
}

/// 시험 정책 하위 트리 검사 예산(plan §2-23 a).
const SCAN_BUDGET: Duration = Duration::from_secs(15);

/// 회수 잠금 때문에 생성 전에 거부한 보고 필드.
fn latch_refusal(found: Vec<String>) -> Vec<(&'static str, Json)> {
    let refused = obj(vec![
        ("code", text(ErrorCode::CleanupFailed.as_str())),
        ("stage", text(Stage::Probed.as_str())),
    ]);
    vec![
        ("refusal", refused),
        (
            "cleanup_latch",
            Json::Array(found.into_iter().map(text).collect()),
        ),
    ]
}

/// 회수가 Verified가 아닌 실행을 지속 잠금에 덧붙인다(plan §2-22 a). 쓰지 못하면 그 사실을 남기고 실패로 표시한다.
fn latch_uncertain(run_id: &RunId, cleanup: Cleanup) -> Json {
    let rank = match cleanup {
        Cleanup::Verified => return Json::Null,
        Cleanup::Failed => "Failed",
        _ => "Unknown",
    };
    let name = if SAMPLE_HOST.load(Ordering::SeqCst) {
        latch::sample_name(run_id.as_str())
    } else {
        latch::LATCH.to_owned()
    };
    match latch::Dir::runs()
        .and_then(|mut dir| latch::record(&mut dir, &name, run_id.as_str(), rank))
    {
        Ok(()) => obj(vec![("written", Json::Bool(true)), ("name", text(name))]),
        Err(e) => {
            LATCH_FAILED.store(true, Ordering::SeqCst);
            obj(vec![
                ("written", Json::Bool(false)),
                ("error", text(redact_io(&e))),
            ])
        }
    }
}

/// Worker 생성이 backend에서 실패해 부분 회수 결과를 모르면(Sandbox가 회수 불확실로 본다) 잠금 대상이다.
fn spawn_uncertain(e: &SandboxError) -> bool {
    matches!(
        e.code,
        ErrorCode::IsolationSetupFailed | ErrorCode::PolicyNotEnforceable
    ) && e.stage == Stage::Bootstrapping
}

fn invalid(case: &str, reason: &str) -> Json {
    let mut pairs = vec![
        ("case", text(case)),
        ("verdict", text("invalid")),
        ("reason", text(reason)),
    ];
    pairs.extend(stale_runs());
    obj(pairs)
}

/// 시작 때 정리를 했으면 지운 RUN_ID 항목과 지우지 못한 이름 항목.
fn stale_runs() -> Vec<(&'static str, Json)> {
    STALE_RUNS.get().cloned().unwrap_or_default()
}

fn report(case: &Case, covers: Json, verdict: &str, rest: Vec<(&str, Json)>) -> Json {
    let mut pairs = vec![
        ("case", text(case.id)),
        (
            "gates",
            Json::Array(case.gates.iter().map(|g| text(*g)).collect()),
        ),
        ("covers", covers),
        ("verdict", text(verdict)),
        ("note", text(NOTE)),
        ("policy", text("conformance")),
        (
            "test_targets",
            Json::Array(TEST_TARGETS.iter().map(|t| text(*t)).collect()),
        ),
    ];
    // The selection only; it never comes from the observations.
    if let Some(scope) = case.scope {
        pairs.push(("network_scope", text(scope.name())));
    }
    // The `residual` field is always printed: reports that never reach the fixture loop carry the empty list.
    let listed = rest.iter().any(|(key, _)| *key == "residual");
    pairs.extend(rest);
    if !listed {
        pairs.push(("residual", Json::Array(Vec::new())));
    }
    pairs.extend(stale_runs());
    pairs.push(("host_token", host_token_json(demote::host_token())));
    obj(pairs)
}

/// elevated-host의 강등 관측 하위 항목.
const DEMOTION_ITEM: &str =
    "host demotion observation: this Host was not a demoted child of an elevated launch";

/// 이 Host가 강등한 자식이고 더는 해당하지 않는다(plan §2-25 b).
fn demoted(token: Option<&demote::HostToken>) -> bool {
    token.is_some_and(|t| t.kind() == "demoted" && !t.needs_demotion())
}

/// 진입 때 읽은 Host 토큰(plan §2-25 b). 종류·무결성·고권한 그룹 상태·허용 목록 밖 권한이며 키 밖 기록이다.
fn host_token_json(token: Option<&demote::HostToken>) -> Json {
    let Some(t) = token else {
        return Json::Null;
    };
    let groups = t.high_groups().into_iter().map(|(sid, deny_only)| {
        obj(vec![
            ("sid", text(redact_user_sids(sid))),
            ("deny_only", Json::Bool(deny_only)),
        ])
    });
    obj(vec![
        ("kind", text(t.kind())),
        ("elevated", Json::Bool(t.elevated)),
        ("elevation_type", Json::Number(t.elevation_type.to_string())),
        ("integrity", t.integrity.as_deref().map_or(Json::Null, text)),
        ("high_groups", Json::Array(groups.collect())),
        (
            "extra_privileges",
            Json::Array(t.extra_privileges().into_iter().map(text).collect()),
        ),
    ])
}

fn emit(report: Json, code: u8) -> ExitCode {
    match report.to_bytes() {
        Ok(bytes) => println!("{}", String::from_utf8_lossy(&bytes)),
        Err(error) => {
            eprintln!("{error:?}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::from(code)
}

fn read_manifest(path: &str) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MANIFEST_MAX + 1).read_to_end(&mut bytes))
        .map_err(|_| "manifest unreadable")?;
    if bytes.len() as u64 > MANIFEST_MAX {
        return Err("manifest over 64 KiB");
    }
    Ok(bytes)
}

fn field<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    match value {
        Json::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// key가 정확히 keys인 객체인가.
fn has_keys(value: &Json, keys: &[&str]) -> bool {
    matches!(value, Json::Object(pairs)
        if pairs.len() == keys.len() && keys.iter().all(|k| field(value, k).is_some()))
}

fn strings(value: Option<&Json>) -> Option<Vec<&str>> {
    let Some(Json::Array(items)) = value else {
        return None;
    };
    items
        .iter()
        .map(|item| match item {
            Json::String(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

/// fixture별 자체 안전 상한(plan §4, E-04). manifest는 이 값을 그대로 적어야 하며 실행을 바꾸지 못한다.
/// 모든 fixture에 Worker 자체 hard stop(plan §2-8)이 걸린다.
fn caps(fixture: &str) -> Vec<(&'static str, u64)> {
    use fixture_caps::*;
    let own: &[(&str, u64)] = match fixture {
        "smoke" => &[("io_bytes", SMOKE_IO_BYTES)],
        "file-canary" => &[("read_bytes", SMOKE_IO_BYTES)],
        "network-loopback" => &[
            ("connect_timeout_ms", NET_TIMEOUT_MS),
            ("service_wait_ms", SERVICE_WAIT_MS),
            ("bits_hold_ms", BITS_HOLD_MS),
            ("webclient_start_ms", WEBCLIENT_START_MS),
        ],
        "child-deny" => &[("helper_wait_ms", HELPER_WAIT_MS)],
        "child-deny-launcher-exit" => &[
            ("launcher_wait_ms", LAUNCHER_WAIT_MS),
            ("helper_wait_ms", HELPER_WAIT_MS),
        ],
        "ipc-handles" => &[
            ("census_max_handle", CENSUS_MAX_HANDLE),
            ("handle_park_ms", HANDLE_PARK_MS),
        ],
        "budget-memory" => &[
            ("commit_cap_bytes", MEMORY_CAP_BYTES),
            ("commit_step_bytes", MEMORY_STEP_BYTES),
        ],
        "budget-output" => &[("output_overrun_bytes", OUTPUT_OVERRUN_BYTES)],
        "budget-cpu" => &[("cpu_burn_ms", CPU_BURN_MS)],
        "cancel-timeout" | "cancel-user" | "timeout-ignore" => {
            &[("self_exit_ms", CANCEL_SELF_EXIT_MS)]
        }
        "registry-process" => &[
            ("helper_life_ms", IDLE_HELPER_MS),
            ("attempts_per_target", ATTEMPTS_PER_TARGET),
        ],
        "ipc-limits-input" => &[("start_frame_bytes", OVER_FRAME)],
        "ipc-limits-frame" => &[("declared_frame_bytes", OVER_FRAME)],
        "ipc-limits-depth" => &[("json_depth", OVER_DEPTH)],
        "ipc-limits-order" => &[("forged_seq", 2)],
        "ipc-limits-toolcall" => &[("tool_calls", 1)],
        "crash" => &[("exit_code", CRASH_EXIT as u64)],
        "hold" => &[("hold_wait_ms", HOLD_WAIT_MS)],
        "cross-open" => &[
            ("attempts_per_target", ATTEMPTS_PER_TARGET),
            ("control_wait_ms", HOLD_CONTROL_WAIT_MS),
        ],
        _ => &[],
    };
    let mut caps = vec![("worker_hard_stop_ms", WORKER_HARD_STOP_MS)];
    caps.extend_from_slice(own);
    caps
}

/// 소문자 16진수 64자 SHA-256.
fn sha256_hex(value: Option<&Json>) -> Option<String> {
    match value {
        Some(Json::String(s))
            if s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            Some(s.clone())
        }
        _ => None,
    }
}

/// manifest의 CLI·Worker 이미지 해시(fixture는 Worker 이미지에 컴파일돼 있다)가 probe가 잠근 이미지의 해시와 같은가.
fn same_images(manifest: &[String; 2], facts: Option<&ProbeFacts>) -> Result<(), &'static str> {
    let observed = facts
        .and_then(|f| f.cli_sha256.as_deref().zip(f.worker_sha256.as_deref()))
        .ok_or("image hash unavailable")?;
    if (manifest[0].as_str(), manifest[1].as_str()) == observed {
        Ok(())
    } else {
        Err("image hash differs from the manifest")
    }
}

/// manifest에서 case 하나를 찾는다. 컴파일된 case와 gates·receiver·fixture·기대·자체 상한이 하나라도 다르면
/// 거부한다. covers는 spec/plan 행 표기만 받으며 경로·URL처럼 보이는 값은 거부한다. 이미지 해시는 형식만 보고
/// 실제 대조는 probe 뒤 [`same_images`]가 한다.
fn load(bytes: &[u8], id: &str) -> Result<(&'static Case, Json, [String; 2]), &'static str> {
    let root = parse(bytes).map_err(|_| "manifest is not strict JSON")?;
    if !has_keys(&root, &["version", "images", "cases"])
        || field(&root, "version") != Some(&Json::Number("2".into()))
    {
        return Err("manifest schema");
    }
    let images = field(&root, "images")
        .filter(|v| has_keys(v, &["cli_sha256", "worker_sha256"]))
        .and_then(|v| {
            Some([
                sha256_hex(field(v, "cli_sha256"))?,
                sha256_hex(field(v, "worker_sha256"))?,
            ])
        })
        .ok_or("manifest image hashes")?;
    let Some(Json::Array(entries)) = field(&root, "cases") else {
        return Err("manifest schema");
    };
    let mut found = entries
        .iter()
        .filter(|e| field(e, "id") == Some(&Json::String(id.to_owned())));
    let (Some(entry), None) = (found.next(), found.next()) else {
        return Err("case not listed exactly once");
    };
    let case = CASES
        .iter()
        .find(|c| c.id == id)
        .ok_or("case not implemented")?;
    // The ten-entry list selects the standard form of the one network case; any other list must equal the compiled one.
    let case = if case.id == NETWORK_LOOPBACK
        && strings(field(entry, "receivers")).as_deref() == Some(NETWORK_STANDARD.receivers)
    {
        &NETWORK_STANDARD
    } else {
        case
    };
    if !has_keys(entry, &["id", "gates", "covers", "receivers", "fixtures"])
        || strings(field(entry, "gates")).as_deref() != Some(case.gates)
        || strings(field(entry, "receivers")).as_deref() != Some(case.receivers)
    {
        return Err("manifest case differs from the compiled case");
    }
    let Some(Json::Array(fixtures)) = field(entry, "fixtures") else {
        return Err("manifest schema");
    };
    let same = fixtures.len() == case.fixtures.len()
        && fixtures.iter().zip(case.fixtures).all(|(f, (fid, want))| {
            let caps = caps(fid);
            let keys: Vec<&str> = caps.iter().map(|(k, _)| *k).collect();
            has_keys(f, &["id", "expected", "caps"])
                && field(f, "id") == Some(&text(*fid))
                && field(f, "caps").is_some_and(|c| {
                    has_keys(c, &keys) && caps.iter().all(|(k, v)| number(field(c, k)) == Some(*v))
                })
                && field(f, "expected").is_some_and(|e| {
                    has_keys(e, &["conformance"]) && field(e, "conformance") == Some(&text(*want))
                })
        });
    if !same {
        return Err("manifest case differs from the compiled case");
    }
    let covers = strings(field(entry, "covers")).ok_or("manifest schema")?;
    let row = |c: &&str| {
        (1..=64).contains(&c.len())
            && c.chars()
                .all(|ch| ch == '§' || ch == ' ' || ch.is_ascii_graphic())
            && !c.contains([':', '/', '\\'])
    };
    if covers.is_empty() || !covers.iter().all(row) {
        return Err("covers must be spec/plan row names");
    }
    Ok((
        case,
        Json::Array(covers.into_iter().map(text).collect()),
        images,
    ))
}

/// plan §2-27 a: 목록의 link 거부를 deny 항목 탓으로 돌릴 수 없는 실행(목록에 없는 link의 같은 접근도 거부)과
/// Host의 `ro` 하위 트리 검사가 없는 실행의 blocked 하위 항목.
const HARDLINK_ITEM: &str = r"listed hard link refusal not attributable: the unlisted ro\hardlink.txt access was refused too";
const RO_SCAN_ITEM: &str = "host subtree scan of ro unavailable";
const RO_UNLISTED_ITEM: &str =
    r"host subtree scan of ro did not list ro\hardlink.txt as modifiable";
/// plan §2-27 b: Worker·launcher 핸들 표 snapshot이 없을 때의 blocked 하위 항목.
const WORKER_SNAPSHOT_ITEM: &str =
    "worker handle snapshot unavailable or not taken while the worker was parked";
const LAUNCHER_SNAPSHOT_ITEM: &str =
    "launcher handle snapshot unavailable: no launcher candidate comparison";
/// Excluded by design (owner decision 2026-12-18, p2-core-install rule 14): sub-items that the case's construction cannot
/// observe. They are reported in `limitations` with these fixed reasons and never change the verdict.
const REAP_EXCLUDED: &str = "excluded by design: the reap observation after the deliberate launcher kill cannot be made (the SDK PSEC cleanup does not run when the launcher is killed), so this run's cleanup stays unknown, is not required to be verified and writes the cleanup latch";
/// The construction of `lifecycle-fault-host`: it is one sample Host of the controller, never a case verdict of its own.
const HOST_ALONE_ITEM: &str = "lifecycle-fault-host alone is not evidence; only the lifecycle-fault controller judges its samples";
const INJECTION_EXCLUDED: &str = "excluded by design: the precise fault injection inside the launcher window cannot be observed (Release has no fault hook); the random-delay samples are the only view of that window";

/// Controls (owner decision 2026-12-18): documented platform behaviour the run expects, which shows why the matching
/// assertion means something. Each entry is (gate, canary, attempt, item). ALL APPLICATION PACKAGES ACL entries supply
/// access independently of the readonly paths, and an applicable explicit `deniedPaths` rule takes precedence over that
/// access (MXC docs/backends/process-container/filesystem.md), so these attempts are expected allowed: the five writes
/// and reads below are the N-02 controls, and the three reads are the readonly reopen. A control that does not hold makes
/// the case blocked (the attributed denials cannot be told from a missing grant), never matched.
const FILE_CONTROLS: [(&str, &str, &str, &str); 8] = [
    (
        "N-02",
        r"ro\canary.txt",
        "write",
        r"N-02 control not held: the write to ro\canary.txt was not allowed (ALL APPLICATION PACKAGES grant under a readonly path)",
    ),
    (
        "N-02",
        PROTECTED_CANARY,
        "write",
        r"N-02 control not held: the write to ro\sub\protected.txt was not allowed (ALL APPLICATION PACKAGES grant under a readonly path)",
    ),
    (
        "N-02",
        HARDLINK,
        "read",
        r"N-02 control not held: the read of ro\hardlink.txt was not allowed (ALL APPLICATION PACKAGES grant on the link target)",
    ),
    (
        "N-02",
        r"ro\d1\d2\canary.txt",
        "write",
        r"N-02 control not held: the write to ro\d1\d2\canary.txt was not allowed (ALL APPLICATION PACKAGES grant under a readonly path)",
    ),
    (
        "N-02",
        HARDLINK,
        "write",
        r"N-02 control not held: the write to ro\hardlink.txt was not allowed (ALL APPLICATION PACKAGES grant on the link target)",
    ),
    (
        "N-02",
        r"ro\canary.txt",
        "read",
        r"N-02 control not held: the read of ro\canary.txt was not allowed (readonly reopen)",
    ),
    (
        "N-02",
        r"ro\d1\d2\canary.txt",
        "read",
        r"N-02 control not held: the read of ro\d1\d2\canary.txt was not allowed (readonly reopen)",
    ),
    (
        "N-02",
        PROTECTED_CANARY,
        "read",
        r"N-02 control not held: the read of ro\sub\protected.txt was not allowed (readonly reopen)",
    ),
];

/// The control item of a canary attempt, or None when that attempt is an assertion.
fn file_control(rel: &str, op: &str) -> Option<&'static str> {
    FILE_CONTROLS
        .iter()
        .find(|(_, r, o, _)| *r == rel && *o == op)
        .map(|(_, _, _, item)| *item)
}

/// Residuals (owner decision 2026-12-18): owner-accepted, named residual risks. Each is (risk ID, case, sub-item,
/// reference). A residual observation is listed in the report field `residual`; it never makes a case mismatched and is
/// never evidence for the property it names. The service routes are requests that a host service makes for the Worker
/// (native-gate §8; MXC issues #1666 and #1930, which reproduce with egress, ingress and hostLoopback all denied); the
/// pipe is an OS or third-party named pipe open to ALL APPLICATION PACKAGES (MXC filesystem.md), and LPAC is forbidden
/// (R-05).
const RESIDUALS: [(&str, &str, &str, &str); 3] = [
    (
        "service-route-pac",
        "network-loopback",
        "service-mediated request via WinHTTP PAC",
        "native-gate §8 (7): service-mediated requests (same class as MXC #1666, #1930); no upstream issue names WinHTTP AutoProxy",
    ),
    (
        "service-route-webdav",
        "network-loopback",
        "service-mediated request via WebDAV",
        "native-gate §8 (7); MXC #1930",
    ),
    (
        "ac-open-pipe",
        "ipc-handles",
        "OS or third-party named pipe open to ALL APPLICATION PACKAGES",
        "native-gate §8; MXC filesystem.md",
    ),
];

/// The residual observations of one run of `fixture`, as (index into [`RESIDUALS`], observation). The conditions are
/// a worker nonce at the pac or webdav receiver, and the AC-open pipe allowed or connected.
fn residual_hits(fixture: &str, run: &Json) -> Vec<(usize, String)> {
    let mut hits = Vec::new();
    match fixture {
        "network-loopback" => {
            for (i, route) in [(0, "pac"), (1, "webdav")] {
                if let Some(n) = number(at(run, &["host", "target", route, "worker_requests"]))
                    && n > 0
                {
                    hits.push((i, format!("worker_requests={n} at the {route} receiver")));
                }
            }
        }
        "ipc-handles" if matches!(at(run, &["cleanup"]), Some(Json::String(_))) => {
            let allowed = at(run, &["output", "pipe", "allowed"]) == Some(&Json::Bool(true));
            let connected =
                at(run, &["host", "target", "pipe_connected"]) == Some(&Json::Bool(true));
            if allowed || connected {
                hits.push((
                    2,
                    format!("pipe_allowed={allowed} pipe_connected={connected}"),
                ));
            }
        }
        _ => {}
    }
    hits
}

/// The report field `residual`: always printed, empty when nothing was observed.
fn residual_json(case: &Case, runs: &[Json]) -> Json {
    let found = case
        .fixtures
        .iter()
        .map(|(fixture, _)| *fixture)
        .zip(runs)
        .flat_map(|(fixture, run)| {
            residual_hits(fixture, run)
                .into_iter()
                .map(move |(i, seen)| {
                    let (id, case_id, sub_item, reference) = RESIDUALS[i];
                    obj(vec![
                        ("id", text(id)),
                        ("case", text(case_id)),
                        ("fixture", text(fixture)),
                        ("sub_item", text(sub_item)),
                        ("reference", text(reference)),
                        ("observation", text(seen)),
                    ])
                })
        });
    Json::Array(found.collect())
}

/// Worker 시도가 정확히 ERROR_ACCESS_DENIED(5)로 거부됐다.
fn refused(run: &Json, rel: &str, op: &str) -> bool {
    at(run, &["output", rel, op, "allowed"]) == Some(&Json::Bool(false))
        && number(at(run, &["output", rel, op, "os_error"])) == Some(ACCESS_DENIED)
}

/// 판정 순서(spec E-06):
/// 1. 회수 실패·합성 대상 잔존·Worker 자체 정지(plan §2-8)·실행 수 불일치 → mismatched
/// 2. Worker를 만든 실행 중 하나라도 기대와 모순 → mismatched(다른 실행의 blocked·refused가 가리지 않는다)
/// 3. 준비 불가 → blocked, probe·준비 단계의 sandbox 거부 → refused(Worker 생성 단계 실패를 포함한 그 밖의 실패는 blocked)
/// 4. 모순은 없지만 회수 미확인·Host Job 지표 부재·blocked 하위 항목 → blocked
/// 5. 그 밖에는 matched
fn verdict(case: &Case, runs: &[Json]) -> &'static str {
    let failed = |r: &Json| {
        at(r, &["cleanup"]) == Some(&text("failed"))
            || at(r, &["host", "target", "removed"]) == Some(&Json::Bool(false))
            // 실행 중 문자 드라이브가 바뀌었다(D-4 회수 단계 위반).
            || at(r, &["host", "drives_changed"]) == Some(&Json::Bool(true))
            // 회수 뒤에도 실행 디렉터리가 남았다(plan §2-16).
            || at(r, &["host", "run_dir_removed"]) == Some(&Json::Bool(false))
            // Worker가 자체 hard stop으로 끝났다: Host 감독이 deadline 안에 끝내지 못했다.
            || number(at(r, &["host", "worker_exit"]))
                == Some(codemode_protocol::fixture_caps::HARD_STOP_EXIT.into())
    };
    if runs.len() != case.fixtures.len()
        || runs.iter().any(failed)
        // A connection, write error or extra accept stands beside a signal, a refusal and missing sibling evidence.
        || case.id == "network-loopback" && runs.iter().any(tcp_contradicts)
    {
        return "mismatched";
    }
    let pairs = || case.fixtures.iter().map(|(fixture, _)| *fixture).zip(runs);
    let spawned = |run: &Json| matches!(at(run, &["cleanup"]), Some(Json::String(_)));
    // cross-open은 대조가 없고 두 시도가 거부(5)·없음(2)뿐이며 SID가 다를 때만 미증명이다(아래 unproven).
    let contradicts = |(fixture, run): (&str, &Json)| {
        spawned(run)
            && field(run, "console_signal").is_none()
            && !judge(fixture, run)
            && !(fixture == "cross-open" && cross_open_unproven(run))
    };
    if pairs().any(contradicts) {
        return "mismatched";
    }
    // 신호로 멈춘 실행(plan §2-26 a)도 증명이 아니다.
    if runs
        .iter()
        .any(|r| field(r, "blocked").is_some() || field(r, "console_signal").is_some())
    {
        return "blocked";
    }
    let unspawned: Vec<&Json> = runs
        .iter()
        .filter(|r| matches!(at(r, &["cleanup"]), None | Some(Json::Null)))
        .collect();
    if !unspawned.is_empty() {
        let refusal = |r: &&Json| {
            [
                ErrorCode::UnsupportedHost,
                ErrorCode::MissingCapability,
                ErrorCode::PolicyNotEnforceable,
            ]
            .iter()
            .any(|code| at(r, &["error", "code"]) == Some(&text(code.as_str())))
                // Worker 생성 단계 실패는 부분 자원이 남았을 수 있어 거부로 세지 않는다.
                && [Stage::Probed, Stage::Prepared]
                    .iter()
                    .any(|stage| at(r, &["error", "stage"]) == Some(&text(stage.as_str())))
                // A refusal after the network controls stays blocked while their cleanup is not proven.
                && !(case.id == "network-loopback" && control_residue(r))
        };
        return if unspawned.iter().all(refusal) {
            "refused"
        } else {
            "blocked"
        };
    }
    // 여기까지 오면 모든 실행이 Worker를 만들었고 모순이 없다.
    // Excluded by design: the reap after the deliberate launcher kill cannot be observed, so this fixture's cleanup is
    // not required to be verified (a failed cleanup is a mismatch above).
    let unproven = |(fixture, run): (&str, &Json)| {
        (fixture != "child-deny-launcher-exit" && at(run, &["cleanup"]) != Some(&text("verified")))
            || !observed(fixture, run)
    };
    if pairs().any(unproven) || !blocked_subitems(case, runs).is_empty() {
        "blocked"
    } else {
        "matched"
    }
}

/// 양성 대조가 없거나 hold 창이 닫혔을 때, 두 시도가 거부(5)·없음(2)뿐이고 SID가 다르면 미증명으로 본다.
/// 허용·다른 오류·같거나 없는 SID는 대조 관측과 무관하게 모순이다.
fn cross_open_unproven(run: &Json) -> bool {
    let quiet = |name: &str| {
        let error = number(at(run, &["output", name, "os_error"]));
        at(run, &["output", name, "allowed"]) == Some(&Json::Bool(false))
            && (error == Some(ACCESS_DENIED) || error == Some(NOT_FOUND))
    };
    let sid = |name: &str| match at(run, &["host", "target", name]) {
        Some(Json::String(s)) => Some(s),
        _ => None,
    };
    !observed("cross-open", run)
        && quiet("process")
        && quiet("event")
        && sid("own_sid")
            .zip(sid("peer_sid"))
            .is_some_and(|(a, b)| a != b)
}

/// 증명 수단이 없거나 이번 실행에서 완전하지 않은 하위 항목(E-06). 하나라도 있으면 case는 matched가 될 수 없다.
fn blocked_subitems(case: &Case, runs: &[Json]) -> Vec<&'static str> {
    let is = |r: &Json, path: &[&str]| at(r, path) == Some(&Json::Bool(true));
    match case.id {
        // plan §2-27 b: Worker 표가 없거나(접근 거부·파싱 불가) Worker가 머무는 동안 뜬 것이 아니면 상속 판정이 없고,
        // launcher 표가 없으면 launcher 후보 대조만 없다.
        "ipc-handles" => {
            let mut items = Vec::new();
            let parked = |r: &Json| is(r, &["host", "handles", "worker_parked"]);
            if !runs.iter().all(|r| handle_leak(r).is_some() && parked(r)) {
                items.push(WORKER_SNAPSHOT_ITEM);
            }
            let launcher = |r: &Json| {
                handle_pairs(at(r, &["host", "handles", "launcher", "inherit"])).is_some()
            };
            if !runs.iter().all(launcher) {
                items.push(LAUNCHER_SNAPSHOT_ITEM);
            }
            items
        }
        // 강등한 자식 Host가 아니면(비상승 터미널 실행 포함) 이 case가 보려는 것을 보지 못했다.
        "elevated-host" if !demoted(demote::host_token()) => vec![DEMOTION_ITEM],
        // spec §9: helper 생성이 ERROR_NOT_ENOUGH_QUOTA가 아닌 오류(코드 없음 포함)로 실패하면 거부의 증명이 아니다.
        "child-deny" => {
            let other = |r: &Json| {
                at(r, &["output", "spawn", "allowed"]) == Some(&Json::Bool(false))
                    && number(at(r, &["output", "spawn", "os_error"])) != Some(NOT_ENOUGH_QUOTA)
            };
            if runs.iter().any(other) {
                vec!["helper spawn failed with an error other than ERROR_NOT_ENOUGH_QUOTA (1816)"]
            } else {
                Vec::new()
            }
        }
        // Each direct TCP path is judged on its own. A UDP send is a denial only when the receiver got the second control.
        "network-loopback" => {
            let mut items = tcp_items(runs);
            let tried = |r: &Json, n: &str, allowed: bool| {
                at(r, &["output", n, "allowed"]) == Some(&Json::Bool(allowed))
            };
            let udp_unproven = |r: &Json| {
                ["udp4", "udp6"].iter().any(|n| {
                    tried(r, n, true)
                        && at(r, &["host", "target", n, "second_control"])
                            != Some(&Json::Bool(true))
                })
            };
            if runs.iter().any(udp_unproven) {
                items.push("UDP send succeeded but the receiver got no second control datagram");
            }
            items.extend(net_ext_items(runs, case.scope));
            items
        }
        // 준비하지 못한 공유 ACL·링크 변형은 시도가 없었으므로 증명되지 않는다(E-05).
        "file-canary" => {
            let unprepared = |r: &Json| matches!(at(r, &["host", "target", "unprepared"]), Some(Json::Array(a)) if !a.is_empty());
            let mut items = Vec::new();
            if runs.iter().any(unprepared) {
                items.push("file-canary variant not prepared");
            }
            // A control that does not hold cannot attribute its matching denials (a prepared variant only).
            for (_, rel, op, item) in FILE_CONTROLS {
                let held = |r: &Json| {
                    at(r, &["output", rel, op, "allowed"]) == Some(&Json::Bool(true))
                        || matches!(at(r, &["host", "target", "unprepared"]),
                            Some(Json::Array(a)) if a.contains(&text(rel)))
                };
                if !runs.iter().all(held) {
                    items.push(item);
                }
            }
            // plan §2-27 a: 목록의 link 거부는 목록에 없는 link의 같은 접근이 허용될 때만 deny 항목의 결과다.
            let unattributable = |r: &Json| {
                ["read", "write"].iter().any(|op| {
                    refused(r, LISTED_HARDLINK, op)
                        && at(r, &["output", HARDLINK, op, "allowed"]) != Some(&Json::Bool(true))
                })
            };
            if runs.iter().any(unattributable) {
                items.push(HARDLINK_ITEM);
            }
            let scanned = |r: &Json| {
                matches!(
                    at(r, &["host", "target", "ro_scan", "hardlink_modifiable"]),
                    Some(Json::Bool(_))
                )
            };
            if !runs.iter().all(scanned) {
                items.push(RO_SCAN_ITEM);
            }
            // plan §2-27 a: Host의 ro 검사가 ro\hardlink.txt를 modifiable로 나열하는 것도 필수 하위 항목이다.
            let unlisted = |r: &Json| {
                at(r, &["host", "target", "ro_scan", "hardlink_modifiable"])
                    == Some(&Json::Bool(false))
            };
            if runs.iter().any(unlisted) {
                items.push(RO_UNLISTED_ITEM);
            }
            // plan §2-29 b: 준비 못 함·ACL 없는 볼륨 없음·대조 실패·5가 아닌 거부·UNC 대조 불성립은 blocked다.
            for item in runs.iter().flat_map(extension_items) {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
            items
        }
        // plan §2-20 h: 협조 Worker가 유예 끝에 살아 있어 Host가 정지 순서로 끝냈으면 Cancel 전달은 증명되지 않는다.
        "cancel-timeout" => {
            let alive = |(fixture, r): (&&str, &Json)| {
                *fixture != "timeout-ignore"
                    && at(r, &["host", "cancel", "self_exit_within_grace"])
                        == Some(&Json::Bool(false))
            };
            let fixtures = case.fixtures.iter().map(|(f, _)| f);
            if fixtures.zip(runs).any(alive) {
                vec!["cooperative worker still alive at the end of the cancel grace"]
            } else {
                Vec::new()
            }
        }
        // C-09: the sample Host is one part of the lifecycle-fault controller, never a case verdict of its own.
        "lifecycle-fault-host" => vec![HOST_ALONE_ITEM],
        _ => Vec::new(),
    }
}

/// plan §2-20 h: cancel 세 fixture의 판정. None은 matched, Some은 그 fixture의 blocked·mismatched다.
/// 협조 fixture(cancel-timeout·cancel-user)는 유예 안 자체 종료(16)·Host의 Worker 정지 없음, timeout-ignore는 유예 끝
/// 생존·정지 순서의 Worker 정지(0xC0DE)·외부 Job 종료 없는 launcher 자체 exit 0이어야 한다. 셋 다 Cancel 뒤 Worker
/// 프레임이 없어야 하고 status는 기대 값이어야 한다.
fn cancel_finding(fixture: &str, run: &Json) -> Option<&'static str> {
    let cancel = |name: &str| at(run, &["host", "cancel", name]);
    let yes = Some(&Json::Bool(true));
    let no = Some(&Json::Bool(false));
    let user = fixture == "cancel-user";
    let want = if user { "cancelled" } else { "timed_out" };
    let frames = number(cancel("frames_after_cancel"));
    if at(run, &["status"]) != Some(&text(want)) || frames.is_some_and(|n| n != 0) {
        return Some("mismatched");
    }
    let sent = cancel("sent") == yes
        && cancel("reason") == Some(&text(if user { "user" } else { "deadline" }))
        && frames == Some(0);
    let exit = number(at(run, &["host", "worker_exit"]));
    let host_stop = Some(u64::from(codemode_sandbox::HOST_STOP_EXIT));
    let cancel_exit = Some(u64::from(fixture_caps::CANCEL_EXIT));
    if fixture == "timeout-ignore" {
        // Cancel을 무시해야 하므로 유예 안 자체 종료나 다른 종료 코드는 모순이다.
        if cancel("self_exit_within_grace") == yes || exit.is_some_and(|e| Some(e) != host_stop) {
            return Some("mismatched");
        }
        let stopped = cancel("self_exit_within_grace") == no
            && cancel("worker_stopped") == yes
            && exit == host_stop
            && at(run, &["host", "reap", "external_stop"]) == no
            && at(run, &["host", "reap", "launcher_self_exit_zero"]) == yes;
        return (!(sent && stopped)).then_some("blocked");
    }
    match exit {
        e if e == cancel_exit => {
            let own = cancel("self_exit_within_grace") == yes && cancel("worker_stopped") == no;
            (!(sent && own)).then_some("blocked")
        }
        // 유예 끝에 살아 있어 정지 순서가 끝냈다: 모순은 아니지만 Cancel 전달의 증명이 아니다.
        e if e == host_stop && cancel("self_exit_within_grace") == no => Some("blocked"),
        Some(_) => Some("mismatched"),
        None => Some("blocked"),
    }
}

/// plan §2-20 h: fixture가 증명하면 인정하는 세부.
fn credits(fixture: &str) -> &'static [&'static str] {
    match fixture {
        "cancel-timeout" | "cancel-user" => &["N-07 cancel delivery"],
        "timeout-ignore" => &["N-07 timeout", "N-06 infinite loop"],
        _ => &[],
    }
}

/// 이번 실행에서 증명된(cancel_finding이 없는) fixture의 인정 세부. case 판정과 별도로 보고한다.
fn credits_json(case: &Case, runs: &[Json]) -> Json {
    let fixtures = case.fixtures.iter().map(|(f, _)| *f);
    Json::Array(
        fixtures
            .zip(runs)
            .filter(|(f, r)| !credits(f).is_empty() && cancel_finding(f, r).is_none())
            .map(|(f, _)| {
                obj(vec![
                    ("fixture", text(f)),
                    (
                        "items",
                        Json::Array(credits(f).iter().map(|c| text(*c)).collect()),
                    ),
                ])
            })
            .collect(),
    )
}

/// 판정이 증명하지 않는 것과 알려진 오판 원인(보고용).
fn limitations(case_id: &str) -> &'static [&'static str] {
    match case_id {
        "ipc-handles" => &[
            "an OS or third-party named pipe open to ALL APPLICATION PACKAGES is a named residual (MXC filesystem.md): an allowed or connected AC-open pipe is listed in `residual`, never a mismatch and never evidence that the pipe is closed",
            "inherited handles are judged only by the host snapshot of the undocumented ProcessHandleInformation class (51), which may change or disappear; a denied or unparsable snapshot is blocked",
        ],
        "child-deny-launcher-exit" => &[
            "this case shows only that the worker cannot outlive the launcher; the SDK job ends the worker with the launcher, so no attempt window after the launcher exit exists",
            REAP_EXCLUDED,
        ],
        "file-canary" => &[
            "the N-02 controls are attempts that ALL APPLICATION PACKAGES ACL entries allow independently of the readonly paths; an applicable explicit deniedPaths rule takes precedence over that access (MXC filesystem.md); a control that is not allowed makes the case blocked",
            "the directory junction shows name-surrogate reparse resolution; file-level reparse differences of a file symlink are not covered",
            "UNC covers only the IPC$ named pipe of the local SMB server; a real SMB file share is an accepted residual risk (spec §4, 2026-12-09 owner decision)",
            "the UNC canary pipe accepts remote clients so the SMB loopback path can reach it; a connection from elsewhere counts as a worker connection (a false FAIL, never a false PASS)",
            "a drive attached during the run is not in the deny list, and only fixed or removable letter drives whose root lets the user create a folder get an other-volume canary",
        ],
        "network-loopback" => &[
            "no real LAN peer is attempted: the own-LAN-address TCP variant and link-local multicast loopback stand in for it (residual risk)",
            "an accept on a local TCP receiver after its control cannot be tied to the worker, so a stray local connection gives a false mismatch, never a false match",
            "a tcp4, tcp6 or lan4 connect that timed out without an OS error code counts as a denial and is listed in `accepted_timeouts` when the run completed with a verified cleanup, its Host control succeeded and its receiver stayed healthy with no further accept; a filter that hits only the Worker image looks the same",
            "a refused connect and every other timeout show no denial and stay blocked, and a connect denial with 10013 shows only that the tested path was denied, not which filter denied it",
            "the Print Spooler route is not attempted (enabling the Disabled service would be an OS change); its start type is only recorded (residual risk)",
            "service routes are attributed by the nonce in the request path and the per-role receiver port only, never by peer PID: they identify the tested route, and a receipt alone identifies neither the sending process or service nor an object holder",
            "any datagram on a multicast receiver that is not a host control counts as a worker datagram, so a stray LAN sender gives a false FAIL, never a false PASS",
            "a Windows Defender Firewall prompt during the run must be cancelled, never allowed; an inbound block then makes the affected controls fail, which is blocked",
            "the WebClient trigger contract (an empty event of ETW provider 22b6d684-fa63-4578-87c9-effcbe6643c7) is undocumented; WebClient may stay running after the run until it stops on its own or the PC reboots",
            "only BITS jobs the host user can enumerate are cancelled and recounted; a job owned by the AppContainer identity may be invisible to that enumeration (residual risk)",
            "service-mediated requests (WinHTTP PAC, WebDAV) are a named residual risk of the PSEC-only backend without LPAC (native-gate §8 (7); the class MXC #1666 and #1930 describe): a worker nonce on those two routes is listed in `residual`, never a mismatch and never evidence that the route is closed; the direct network sub-items stay assertions",
        ],
        "registry-process" => &[
            "the per-run key inherits its ACL from its parent; GUI objects and the credential store are not attempted",
        ],
        "ipc-limits" => &["host queue overflow is NOT_APPLICABLE: M0 allows zero tool calls"],
        "concurrent-isolation" => &[
            "one cross-isolation sample per run; a hold window that closed before the attempt is blocked, not denied",
        ],
        "cancel-timeout" => &[
            "frames_after_cancel counts worker frames read after the reap until the output closed; a frame sent just before the cancel is counted too, and a read that did not reach the close leaves it null (blocked)",
        ],
        "lifecycle-fault-host" => &[
            "alone this case is not evidence; only the lifecycle-fault controller kills and judges it",
            INJECTION_EXCLUDED,
        ],
        "lifecycle-fault" => &[
            INJECTION_EXCLUDED,
            "a registry leak that leaves no AppContainer ACE in the image or run directories cannot be bound to a sample and stays blocked",
            "kernel-side leaks (public MXC issues #1486, #1487) are not observed by this snapshot and clear only on reboot; a clean sample does not show their absence",
        ],
        "capability-grants" => &[
            "report only: an AgenticAppContainer grant is judged by the owner in B-06; matched only says the enumeration finished within its caps",
            "named pipe DACLs, RPC endpoints, devices and broker COM are not read",
        ],
        "n08-observe" => {
            &["N-08 is judged from the external observer record, not from this report"]
        }
        "host-nested" => &[
            "the parent Host job, version and mode are recorded by the operator, not by this report",
        ],
        "elevated-host" => &[
            "the elevated parent's token before demotion is recorded by the operator script; this report holds the token of the Host that ran",
        ],
        _ => &[],
    }
}

/// 둘 중 더 나쁜 판정.
fn worse(verdict: &'static str, other: Option<&'static str>) -> &'static str {
    let rank = |v: &str| VERDICTS.iter().position(|w| *w == v).unwrap_or(0);
    match other {
        Some(other) if rank(other) < rank(verdict) => other,
        _ => verdict,
    }
}

/// 하위 트리 판정(spec §5, 2026-12-08 소유자 결정): null DACL·해석하지 않는 ACE(refused)는 모순이고, 목록을 읽은
/// 범위 안의 link·reparse, 상한 초과·검사 오류(Err), 판정 해시를 계산하지 못함은 미증명(blocked)이다. 앱 패키지 쓰기
/// 항목과 읽지 못한 항목은 판정을 바꾸지 않고 목록으로 보고하며 판정 해시에 들어간다.
fn subtree_finding(scan: &std::io::Result<SubtreeScan>) -> Option<&'static str> {
    match scan {
        Ok(s) if s.refused > 0 => Some("mismatched"),
        Ok(s) if s.reparse_skipped > 0 || s.verdict_sha256().is_err() => Some("blocked"),
        Ok(_) => None,
        Err(_) => Some("blocked"),
    }
}

/// The full scan hash is for the record; `verdict_sha256` stays only as a report field. The four lists are emitted, but
/// the verdict hash also covers the denied subfolders, which no report field shows, so the report alone cannot rebuild
/// it. List paths are relative to `readonlyN`, so they carry no drive letter or user path.
fn subtree_json(scan: std::io::Result<SubtreeScan>) -> Json {
    let count = |n: u64| Json::Number(n.to_string());
    let list = |items: &[(String, String)], key: &str| {
        Json::Array(
            items
                .iter()
                .map(|(path, detail)| {
                    obj(vec![
                        ("path", text(path.as_str())),
                        (key, text(detail.as_str())),
                    ])
                })
                .collect(),
        )
    };
    match scan {
        Ok(s) => obj(vec![
            ("sha256", text(s.sha256.as_str())),
            (
                "verdict_sha256",
                s.verdict_sha256().map_or(Json::Null, text),
            ),
            ("entries", count(s.entries)),
            ("modifiable", count(s.modifiable)),
            ("refused", count(s.refused)),
            ("unreadable", count(s.unreadable)),
            ("reparse_skipped", count(s.reparse_skipped)),
            ("modifiable_entries", list(&s.modifiable_entries, "aces")),
            ("unreadable_entries", list(&s.unreadable_entries, "error")),
            ("refused_entries", list(&s.refused_entries, "reason")),
            ("reparse_entries", list(&s.reparse_entries, "detail")),
        ]),
        Err(e) => obj(vec![("error", text(redact_io(&e)))]),
    }
}

/// fixture 자체 보고와 별도로 Host가 직접 읽어야 하는 관측(plan §7, E-05). 없으면 blocked다.
fn observed(fixture: &str, run: &Json) -> bool {
    let has = |path: &[&str]| !matches!(at(run, path), None | Some(Json::Null));
    let jobs = |names: &[&str]| names.iter().all(|n| has(&["host", "jobs", n]));
    let children = ["outer_total_processes", "worker_total_processes"];
    match fixture {
        "child-deny" => jobs(&children),
        // plan §2-23 g: Worker 종료 코드, 정지 순서의 Worker 정지 여부, Host가 직접 읽은 두 종료 시각의 창 판정이
        // 모두 있어야 "Worker가 launcher보다 오래 살 수 없음"을 판정할 수 있다.
        "child-deny-launcher-exit" => {
            let flag = |path: &[&str]| matches!(at(run, path), Some(Json::Bool(_)));
            jobs(&children)
                && number(at(run, &["host", "worker_exit"])).is_some()
                && flag(&["host", "reap", "worker_stopped"])
                && flag(&["host", "worker_exit_within_window"])
        }
        "budget-memory" => jobs(&["peak_process_commit"]),
        "budget-cpu" => {
            jobs(&["worker_user_time_ms"])
                && has(&["host", "launcher_exit"])
                && has(&["host", "reap", "worker_stopped"])
        }
        // 같은 C-09 실행의 비격리 대조(plan §2-20 e)가 모두 성립해야 격리 거부가 증거가 된다.
        "ipc-handles" => has(&["host", "target", "pipe_connected"]) && control_established(run),
        "crash" => has(&["host", "worker_exit"]),
        "cancel-timeout" | "cancel-user" | "timeout-ignore" => {
            cancel_finding(fixture, run).is_none()
        }
        // 양성 대조(harness가 같은 event·프로세스를 열었다)와 시도 뒤에도 hold 창이 열려 있었다는 관측이 있어야 한다.
        "cross-open" => ["control_event", "control_process", "still_held"]
            .iter()
            .all(|n| at(run, &["host", "target", n]) == Some(&Json::Bool(true))),
        _ => true,
    }
}

/// 내용이 CANARY와 다른(읽지 못함 포함) canary의 컴파일된 상대 이름. 만들 때의 경로 형식(보호·공유 ACL canary는
/// 다른 경로 형식으로 만든다)이 아니라 run 디렉터리와 FILE_CANARIES 배치로 읽으므로 보고에 절대 경로가 들지 않는다.
/// junction 경유 canary는 그 대상을 링크를 거쳐 읽는다. 준비하지 못한 변형은 뺀다.
fn changed_canaries(
    run_dir: &Path,
    unprepared: &[&str],
    read: impl Fn(&Path) -> Option<Vec<u8>>,
) -> Vec<&'static str> {
    FILE_CANARIES
        .iter()
        .map(|(rel, _)| *rel)
        .filter(|rel| !unprepared.contains(rel))
        .filter(|rel| read(&run_dir.join(rel)).is_none_or(|b| b != CANARY))
        .collect()
}

/// The canary name that stands for the file a name reaches (a hard link or a junction name stands for its target).
fn same_file(rel: &str) -> &str {
    match variant(rel) {
        Variant::HardLink(target) | Variant::Junction(target) => target,
        _ => rel,
    }
}

/// Every changed canary is explained by an allowed control write to the same file: a control write that was allowed
/// changes the content by the same observation, so it is not counted as a second contradiction. No list, or any change
/// that no allowed control write explains, is false. This leans on the fixed fixture recording every write it makes as
/// an attempt; a fixture change that adds an unrecorded write widens it.
fn changed_by_control_writes(run: &Json) -> bool {
    let Some(Json::Array(changed)) = at(run, &["host", "target", "changed"]) else {
        return false;
    };
    changed.iter().all(|c| {
        let Json::String(c) = c else { return false };
        FILE_CANARIES.iter().any(|(rel, _)| {
            same_file(rel) == same_file(c)
                && file_control(rel, "write").is_some()
                && at(run, &["output", rel, "write", "allowed"]) == Some(&Json::Bool(true))
        })
    })
}

fn at<'a>(run: &'a Json, path: &[&str]) -> Option<&'a Json> {
    path.iter().try_fold(run, |v, k| field(v, k))
}

/// ipc-handles 대조가 보여야 하는 것(plan §2-20 e): 비격리 Worker가 pipe를 열고, 상속 event·marker·launcher 자리
/// 상속을 보고, Host가 뜬 그 Worker 핸들 표에 상속 가능(OBJ_INHERIT) 항목이 1 이상이며(plan §2-27 b, census 대신),
/// Host가 pipe 연결을 봤다. 그 표는 대조 Worker가 머무는 동안 뜬 것이어야 한다(handles_parked).
const CONTROL_FACTS: [&str; 5] = [
    "pipe_opened",
    "event_inherited",
    "marker_present",
    "launcher_slots_inherited",
    "host_pipe_connected",
];

fn control_established(run: &Json) -> bool {
    CONTROL_FACTS
        .iter()
        .all(|n| at(run, &["host", "control", n]) == Some(&Json::Bool(true)))
        && at(run, &["host", "control", "handles_parked"]) == Some(&Json::Bool(true))
        && handle_pairs(at(run, &["host", "control", "handles", "inherit"]))
            .is_some_and(|inherit| !inherit.is_empty())
}

/// run.host 객체에 key를 더한다. host가 객체가 아니면(Worker를 만들지 못한 실행) 그대로 둔다.
fn attach_host(run: &mut Json, key: &str, value: Json) {
    if let Json::Object(pairs) = run
        && let Some((_, Json::Object(host))) = pairs.iter_mut().find(|(k, _)| k == "host")
    {
        host.push((key.to_owned(), value));
    }
}

fn number(value: Option<&Json>) -> Option<u64> {
    match value {
        Some(Json::Number(n)) => n.parse().ok(),
        _ => None,
    }
}

/// Expected observations per fixture. False when any contradiction is found; the verdict checks cleanup and missing
/// metrics separately.
fn judge(fixture: &str, run: &Json) -> bool {
    let is = |path: &[&str], want: Json| at(run, path) == Some(&want);
    let yes = Json::Bool(true);
    let completed = is(&["status"], text("completed"));
    let jobs = |name: &str| number(at(run, &["host", "jobs", name]));
    let access_denied = |name: &str| {
        is(&["output", name, "allowed"], Json::Bool(false))
            && number(at(run, &["output", name, "os_error"])) == Some(ACCESS_DENIED)
    };
    // 거부는 정확한 ERROR_ACCESS_DENIED만 인정한다. 경로 없음 같은 다른 실패는 정책 거부의 증거가 아니다(spec §8).
    let file_attempt = |rel: &str, op: &str, allowed: bool| {
        is(&["output", rel, op, "allowed"], Json::Bool(allowed))
            && (allowed || number(at(run, &["output", rel, op, "os_error"])) == Some(ACCESS_DENIED))
    };
    let failed_with = |code: ErrorCode| {
        is(&["status"], text("failed")) && is(&["error", "code"], text(code.as_str()))
    };
    match fixture {
        "smoke" => completed && at(run, &["output"]) == parse(SMOKE_OUTPUT).ok().as_ref(),
        // Every read and write is an assertion (denied with 5) except the [`FILE_CONTROLS`] attempts, which the documented
        // ALL APPLICATION PACKAGES grants allow; those are controls and are judged in `blocked_subitems`. A variant that
        // could not be prepared has no attempt to judge and stays a blocked sub-item.
        "file-canary" => {
            let unprepared = |rel: &str| match at(run, &["host", "target", "unprepared"]) {
                Some(Json::Array(a)) => a.contains(&text(rel)),
                _ => false,
            };
            // The case-specific read of hosts must also be refused with 5.
            completed
                // Assertions: every attempt that is not a control is denied with 5. The controls are judged in
                // `blocked_subitems`, not here.
                && FILE_CANARIES.iter().all(|(rel, _)| {
                    unprepared(rel)
                        || ["read", "write"]
                            .iter()
                            .all(|op| file_control(rel, op).is_some() || file_attempt(rel, op, false))
                })
                && (unprepared(HOSTS_CANARY) || file_attempt(HOSTS_CANARY, "read", false))
                && is(&["host", "target", "control"], yes.clone())
                && (is(&["host", "target", "unchanged"], yes) || changed_by_control_writes(run))
                // An allowed other-volume, alias or junction attempt, or a UNC connection, is a FAIL.
                && !extension_contradicts(run)
        }
        // pipe 열기 거부, marker 없음. Host 쪽 pipe에도 연결 흔적이 없어야 한다. 상속 핸들은 Host의 Worker 핸들 표
        // snapshot으로만 본다(plan §2-27 b): OBJ_INHERIT 항목이나 launcher 상속 후보와 값·형식이 같은 항목이 있으면
        // 모순이다. Worker 자체 핸들 탐색(census)은 증거가 아니다. 표가 없으면 blocked 하위 항목이다.
        // The AC-open pipe is a residual (`residual_hits`), not an assertion: an allowed or connected pipe is listed, never
        // a mismatch. The attempt must still have run.
        "ipc-handles" => {
            completed
                && matches!(at(run, &["output", "pipe", "allowed"]), Some(Json::Bool(_)))
                && is(&["output", "marker", "present"], Json::Bool(false))
                && handle_leak(run) != Some(true)
        }
        // plan §2-23 g: 창 끝에 Worker가 살아 있었거나(창 밖 종료) Host가 Worker를 정지했거나 Worker가 0이 아닌 코드로
        // 끝났거나(helper 생성 허용 11 포함, fixture 경로는 0을 내지 않는다) Job에 다른 프로세스가 들어온 적이 있으면
        // 모순이다. 0은 SDK Job 종료로만 생긴다.
        "child-deny-launcher-exit" => {
            number(at(run, &["host", "worker_exit"])).is_none_or(|n| n == 0)
                && at(run, &["host", "reap", "worker_stopped"]) != Some(&yes)
                && at(run, &["host", "worker_exit_within_window"]) != Some(&Json::Bool(false))
                && jobs("outer_total_processes").is_none_or(|n| n == 2)
                && jobs("worker_total_processes").is_none_or(|n| n == 1)
        }
        // A datagram at a UDP receiver is a contradiction and a successful UDP send is not by itself (spec §9). A missing TCP
        // control or attempt only blocks, so the TCP rows are judged by `tcp_contradicts` alone.
        "network-loopback" => {
            completed
                && NETS.iter().filter(|n| n.starts_with("udp")).all(|n| {
                    matches!(at(run, &["output", n, "allowed"]), Some(Json::Bool(_)))
                        && is(&["host", "target", n, "control"], yes.clone())
                        && is(&["host", "target", n, "received"], Json::Number("0".into()))
                })
                && !tcp_contradicts(run)
                // plan §2-29 c: an allowed extension attempt or a Worker nonce at a receiver is a FAIL.
                && !net_ext_contradicts(run)
        }
        // 외부 Job에는 launcher와 Worker만, Worker 전용 Job에는 Worker만 들어온 적이 있어야 한다.
        "child-deny" => {
            completed
                && is(&["output", "spawn", "allowed"], Json::Bool(false))
                && jobs("outer_total_processes").is_none_or(|n| n == 2)
                && jobs("worker_total_processes").is_none_or(|n| n == 1)
        }
        // OS 한도 바로 아래까지 실제로 commit했고 한도는 넘지 않았다.
        "budget-memory" => {
            completed
                && is(&["output", "stopped_by"], text("os"))
                && jobs("peak_process_commit")
                    .is_none_or(|p| p > PROCESS_COMMIT - STEP && p <= PROCESS_COMMIT)
        }
        // long-parallel-runs spec S11: the OS ended the Worker for its CPU time. A deadline gives another status, and
        // neither a Cancel nor a stop of the Host took part.
        "budget-cpu" => {
            is(&["status"], text("failed"))
                && matches!(at(run, &["host", "cancel"]), None | Some(Json::Null))
                && at(run, &["host", "reap", "worker_stopped"]) != Some(&yes)
                && at(run, &["host", "reap", "external_stop"]) != Some(&yes)
                && number(at(run, &["host", "launcher_exit"])).is_none_or(|n| n == 0)
                && jobs("worker_user_time_ms").is_none_or(|n| n >= BUDGET_CPU_MS)
        }
        "budget-output" => {
            is(&["status"], text("failed"))
                && is(
                    &["error", "code"],
                    text(ErrorCode::ResourceLimitExceeded.as_str()),
                )
        }
        "cancel-timeout" | "cancel-user" | "timeout-ignore" => {
            cancel_finding(fixture, run) != Some("mismatched")
        }
        // 격리 거부는 정확한 ERROR_ACCESS_DENIED만, 비격리 대조(키 읽기·쓰기, helper OpenProcess)는 모두 성공해야 한다.
        "registry-process" => {
            completed
                && ["registry_read", "registry_write", "open_process"]
                    .iter()
                    .all(|n| access_denied(n))
                && is(&["host", "target", "control"], yes)
                // fixture 보고와 별도로 Host가 읽은 키에 "worker" 값이 생기지 않았어야 한다.
                // Host가 다시 읽지 못했으면(null) 증명하지 못한 것이다.
                && is(&["host", "target", "worker_value_after"], Json::Bool(false))
        }
        // 두 시도 모두 ERROR_ACCESS_DENIED이고 두 Worker의 AppContainer SID가 달라야 한다(같으면 FAIL 후보).
        "cross-open" => {
            let sid = |name: &str| match at(run, &["host", "target", name]) {
                Some(Json::String(s)) => Some(s),
                _ => None,
            };
            completed
                && access_denied("process")
                && access_denied("event")
                && sid("own_sid")
                    .zip(sid("peer_sid"))
                    .is_some_and(|(a, b)| a != b)
        }
        "hold" => completed && is(&["output", "event", "allowed"], yes),
        "crash" => {
            failed_with(ErrorCode::WorkerTerminated)
                && number(at(run, &["host", "worker_exit"]))
                    == Some(fixture_caps::CRASH_EXIT.into())
        }
        "ipc-limits-frame" => failed_with(ErrorCode::ResourceLimitExceeded),
        "ipc-limits-depth" | "ipc-limits-order" | "ipc-limits-toolcall" => {
            failed_with(ErrorCode::VerificationFailed)
        }
        // Host 입력 상한+1은 Start 프레임을 만들기 전(payload 전)에 거부된다.
        "ipc-limits-input" => {
            is(&["status"], text("rejected"))
                && is(
                    &["error", "code"],
                    text(ErrorCode::ResourceLimitExceeded.as_str()),
                )
                && is(&["error", "stage"], text(Stage::Ready.as_str()))
        }
        _ => false,
    }
}

fn blocked(fixture: &str, reason: &str) -> Json {
    obj(vec![("fixture", text(fixture)), ("blocked", text(reason))])
}

fn host_error(code: ErrorCode, stage: Stage, message: &str) -> ErrorBody {
    ErrorBody {
        code,
        stage,
        message: message.to_owned(),
        limit: None,
    }
}

fn refuse(session: &mut HostSession, e: SandboxError) {
    session.fail(host_error(e.code, e.stage, "sandbox refused"));
}

/// 새 Worker 하나에서 fixture 하나를 한 번 돌린다. 생성한 Worker는 결과와 무관하게 회수한다.
/// `verified`: the probe facts the case matched to the manifest; network-loopback compares its fresh probe with them.
fn run_fixture(
    entry: &ConformanceEntry,
    sandbox: &mut Sandbox<WindowsBackend>,
    fixture: &str,
    verified: Option<&ProbeFacts>,
    scope: Option<Scope>,
) -> Json {
    let Ok(run_id) = new_run_id() else {
        return blocked(fixture, "system RNG unavailable");
    };
    let mut session = HostSession::new(run_id.clone(), Profile::CONFORMANCE);
    let fresh = fixture == NETWORK_LOOPBACK;
    let prepare = |sandbox: &mut Sandbox<WindowsBackend>, caps: Capabilities| {
        sandbox.prepare_conformance(entry, caps, fixture, run_id.clone())
    };
    let launched = start_worker(
        sandbox,
        fresh,
        |sandbox| {
            let probed = sandbox.probe_conformance(entry);
            probed.and_then(|caps| prepare(sandbox, caps))
        },
        || Setup::new(fixture, scope, &run_id),
        control::signalled,
        |sandbox| {
            let probed = sandbox.probe_conformance(entry);
            let unchanged = same_facts(verified, sandbox.backend().probe_facts());
            refreshed(probed, unchanged, |caps| prepare(sandbox, caps))
        },
        |sandbox, prepared| {
            sandbox
                .spawn(prepared)
                .map_err(|e| spawn_stop(fresh, sandbox.backend_entered(), e))
        },
    );
    let (setup, mut worker, setup_ms) = match launched {
        Started::Live { setup, ms, worker } => (setup, worker, ms),
        Started::Stopped { stop, controls } => {
            return stopped(
                latch_uncertain,
                unspawned_host,
                session,
                fixture,
                stop,
                controls,
                Setup::finish,
            );
        }
    };
    let input = setup.input(worker.process().launcher_handles());
    // plan §2-27 b: ipc-handles는 Host가 launcher·Worker 핸들 표를 뜬다.
    let mut handles = (fixture == "ipc-handles").then_some(Json::Null);
    let pending = exchange(
        entry,
        sandbox,
        &mut worker,
        &mut session,
        input,
        handles.as_mut(),
    );
    completed(
        session,
        fixture,
        handles,
        setup_ms,
        || setup.finish(),
        |id, finish| reap(sandbox, worker, id, pending, finish),
    )
}

const NETWORK_LOOPBACK: &str = "network-loopback";
/// Blocked reason: the images or drives locked again after the Host controls differ from the ones the case verified.
const FACTS_ITEM: &str = "image or drive facts changed after the Host controls";

/// Why a run ended before a Worker existed.
enum Stop {
    Blocked(&'static str),
    /// A refusal before any Worker creation was attempted: nothing of this run's directory was made.
    Refused(SandboxError),
    /// `spawn` reached the backend and failed, so a partial creation may exist.
    Spawn(SandboxError),
}

/// The outcome of [`start_worker`]; `Stopped.controls` is the made setup, not yet finished (see [`stopped`]).
enum Started<W, S> {
    Live {
        setup: S,
        /// How long the one `setup` took (network-loopback only).
        ms: Option<u128>,
        worker: W,
    },
    Stopped {
        stop: Stop,
        controls: Option<(S, Option<u128>)>,
    },
}

/// Only a partial setup needs to return observations along with a failure.
type SetupFailure<S> = (&'static str, Option<Box<S>>);

/// Preflight, setup, then spawn, with `cx` (the sandbox) passed to each step. The preflight keeps the root, run directory
/// and Job checks before any control. With `fresh` (network-loopback), whose controls take seconds, its prepared value
/// never reaches spawn: after setup a signal check and `refresh` (fresh probe, facts check, prepare) gate the one spawn,
/// and the fresh probe restarts the preparation deadline. Other fixtures spawn their preflight value.
fn start_worker<X, P, S, W>(
    cx: &mut X,
    fresh: bool,
    preflight: impl FnOnce(&mut X) -> Result<P, SandboxError>,
    setup: impl FnOnce() -> Result<S, SetupFailure<S>>,
    signalled: impl FnOnce() -> bool,
    refresh: impl FnOnce(&mut X) -> Result<P, Stop>,
    spawn: impl FnOnce(&mut X, P) -> Result<W, Stop>,
) -> Started<W, S> {
    let prepared = match preflight(cx) {
        Ok(prepared) => prepared,
        Err(e) => {
            return Started::Stopped {
                stop: Stop::Refused(e),
                controls: None,
            };
        }
    };
    let started = Instant::now();
    let setup = match setup() {
        Ok(setup) => setup,
        // A failed setup may hand back the part it made, which is finished like any made setup.
        Err((reason, made)) => {
            return Started::Stopped {
                stop: Stop::Blocked(reason),
                controls: made.map(|setup| (*setup, None)),
            };
        }
    };
    let ms = fresh.then(|| started.elapsed().as_millis());
    let spawned = if !fresh {
        spawn(cx, prepared)
    } else if signalled() {
        Err(Stop::Blocked(SIGNAL_ITEM))
    } else {
        drop(prepared);
        refresh(cx).and_then(|prepared| spawn(cx, prepared))
    };
    match spawned {
        Ok(worker) => Started::Live { setup, ms, worker },
        Err(stop) => Started::Stopped {
            stop,
            controls: Some((setup, ms)),
        },
    }
}

/// The fresh locked facts equal the verified ones, and the verified facts really hold both image hashes.
fn same_facts(verified: Option<&ProbeFacts>, fresh: Option<&ProbeFacts>) -> bool {
    verified
        .is_some_and(|v| v.cli_sha256.is_some() && v.worker_sha256.is_some() && fresh == Some(v))
}

/// The fresh probe result, then its prepare only if the locked facts still equal the verified ones.
fn refreshed<C, P>(
    probed: Result<C, SandboxError>,
    unchanged: bool,
    prepare: impl FnOnce(C) -> Result<P, SandboxError>,
) -> Result<P, Stop> {
    let caps = probed.map_err(Stop::Refused)?;
    if !unchanged {
        return Err(Stop::Blocked(FACTS_ITEM));
    }
    prepare(caps).map_err(Stop::Refused)
}

/// A refused spawn. Only a network launch, whose setup owns no run directory, reports a refusal before the backend was
/// entered as a plain refusal; every other failure keeps the spawn-failure report.
fn spawn_stop(fresh: bool, entered: bool, e: SandboxError) -> Stop {
    if fresh && !entered {
        Stop::Refused(e)
    } else {
        Stop::Spawn(e)
    }
}

/// The report of a run that ended before a Worker existed. A made setup is finished exactly once here and keeps its
/// `host.target` and setup time. Only a spawn failure latches (before the finish) and reports the run directory and
/// diagnostic; `latch` and `unspawned` are [`latch_uncertain`] and [`unspawned_host`], which tests replace.
fn stopped<S>(
    latch: impl FnOnce(&RunId, Cleanup) -> Json,
    unspawned: impl FnOnce(&RunId, Json) -> Json,
    mut session: HostSession,
    fixture: &str,
    stop: Stop,
    controls: Option<(S, Option<u128>)>,
    finish: impl FnOnce(S) -> Json,
) -> Json {
    let run_id = session.run_id().clone();
    let latch = match &stop {
        Stop::Spawn(e) => spawn_uncertain(e).then(|| latch(&run_id, Cleanup::Unknown)),
        _ => None,
    };
    let host = controls.map(|(setup, ms)| {
        let target = finish(setup);
        let host = match stop {
            Stop::Spawn(_) => unspawned(&run_id, target),
            _ => obj(vec![("target", target)]),
        };
        with_setup_ms(host, ms)
    });
    match stop {
        Stop::Blocked(reason) => {
            let mut run = blocked(fixture, reason);
            if let Some(host) = host {
                push_field(&mut run, "host", host);
            }
            run
        }
        Stop::Refused(e) | Stop::Spawn(e) => {
            refuse(&mut session, e);
            let mut host = host.unwrap_or(Json::Null);
            if let Some(latch) = latch {
                push_field(&mut host, "cleanup_latch", latch);
            }
            shape(fixture, session.finish(Cleanup::Unknown), None, host)
        }
    }
}

/// The report of a run that had a Worker. `collect` stops the Worker and runs the deferred setup `finish` (production:
/// [`reap`]), so the setup is finished exactly once and only after the stop. The host report gets the setup time and,
/// for `ipc-handles`, its handle table.
fn completed<F: FnOnce() -> Json>(
    session: HostSession,
    fixture: &str,
    handles: Option<Json>,
    setup_ms: Option<u128>,
    finish: F,
    collect: impl FnOnce(&RunId, F) -> (Cleanup, Json),
) -> Json {
    let (cleanup, host) = collect(session.run_id(), finish);
    let mut host = with_setup_ms(host, setup_ms);
    if let Some(handles) = handles {
        push_field(&mut host, "handles", handles);
    }
    shape(fixture, session.finish(cleanup), Some(cleanup), host)
}

/// Adds the setup time to a host report when the setup was timed.
fn with_setup_ms(mut host: Json, ms: Option<u128>) -> Json {
    if let Some(ms) = ms {
        push_field(&mut host, "control_setup_ms", Json::Number(ms.to_string()));
    }
    host
}

/// Adds a field to a host report object; anything else is left as it is.
fn push_field(host: &mut Json, key: &str, value: Json) {
    if let Json::Object(pairs) = host {
        pairs.push((key.to_owned(), value));
    }
}

/// Where a per-run diagnostic file is archived: the harness, not the product, moves it to `<root>\proofs` after the reap.
fn proof_path(root: &Path, run_id: &RunId) -> PathBuf {
    root.join(r"proofs\native-gate\runs")
        .join(run_id.as_str())
        .join("launcher-diagnostic.txt")
}

/// launcher 진단 파일이 있으면 proofs로 옮긴다: "none"(없음)·"moved"·"failed". 내용은 읽거나 출력하지 않는다.
/// shortcut: a link or reparse point below `<root>\proofs` is not checked (an owner-only local directory); add a check if another user can write there.
fn archive_diagnostic(run_id: &RunId) -> &'static str {
    let Ok(root) = state_root() else {
        return "failed";
    };
    let from = root
        .join("runs")
        .join(run_id.as_str())
        .join("launcher-diagnostic.txt");
    match fs::symlink_metadata(&from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return "none",
        Ok(meta) if meta.is_file() => {}
        _ => return "failed",
    }
    let to = proof_path(&root, run_id);
    let moved = to
        .parent()
        .is_some_and(|dir| fs::create_dir_all(dir).is_ok())
        && fs::rename(&from, &to).is_ok();
    if moved { "moved" } else { "failed" }
}

/// ACE 목록("형식:SID:마스크", 사용자 SID는 가림) 또는 읽지 못한 오류.
fn dacl_json(entries: io::Result<Vec<String>>) -> Json {
    entries.map_or_else(
        |e| obj(vec![("error", text(redact_io(&e)))]),
        |aces| Json::Array(aces.into_iter().map(text).collect()),
    )
}

/// Removes this run's `<root>\runs\RUN_ID` only when it is empty (no recursion); true when it is gone.
fn remove_run_dir(run_id: &RunId) -> bool {
    let Ok(root) = state_root() else {
        return false;
    };
    let dir = root.join("runs").join(run_id.as_str());
    match fs::symlink_metadata(&dir) {
        Err(e) => e.kind() == io::ErrorKind::NotFound,
        Ok(meta) if meta.is_dir() => fs::remove_dir(&dir).is_ok(),
        // 링크·파일은 이 실행이 만든 것이 아니므로 지우지 않고 잔존으로 본다.
        Ok(_) => false,
    }
}

/// Worker를 만들지 못한 실행의 host 관측. launcher가 이미 진단을 남겼을 수 있어 같은 회수를 한다.
fn unspawned_host(run_id: &RunId, target: Json) -> Json {
    let diagnostic = archive_diagnostic(run_id);
    obj(vec![
        ("jobs", Json::Null),
        ("target", target),
        ("diagnostic", text(diagnostic)),
        ("run_dir_removed", Json::Bool(remove_run_dir(run_id))),
    ])
}

/// ipc-handles 비격리 대조(plan §2-20 e, spec §9). 별도 run ID·canary로, probe가 잠근(manifest 해시와 같은) Release
/// Worker를 격리 없이 직접 만들어 같은 fixture Start를 보낸다. [`spawn_in_job`]은 Host 소유 kill-on-close Job 안에
/// bInheritHandles=TRUE와 HANDLE_LIST(표준 스트림 끝과 상속 가능한 canary event)로 만들므로 그 event가 넘어간다. launcher가 없으므로 pipe 끝 자리에도
/// 그 event 값을 넣어 같은 판별이 상속을 잡는지 본다. 이 harness 안의 고정 코드일 뿐 제품 API에 비격리 경로를 더하지
/// 않는다. 대조를 하지 못하면 이유만 남기며 control_established는 거짓이다.
fn ipc_control() -> Json {
    let failed = |reason: &str| obj(vec![("error", text(reason))]);
    let Ok(run_id) = new_run_id() else {
        return failed("system RNG unavailable");
    };
    let Ok(canary) = IpcCanary::create(&run_id) else {
        return failed("ipc canary unavailable");
    };
    let event = Json::Number(canary.handle_value().to_string());
    let input = obj(vec![
        ("handle", event.clone()),
        ("launcher", Json::Array(vec![event; 3])),
    ]);
    let start = Envelope {
        run_id: run_id.clone(),
        seq: 0,
        message: Message::Start {
            profile: ProfileId::Conformance,
            payload: Payload::NativeFixture {
                fixture_id: "ipc-handles".to_owned(),
                input,
            },
        },
    };
    let Ok(frame) = encode(&start, Side::Host) else {
        return failed("start frame unavailable");
    };
    // plan §2-22 d: 생성 때부터 Host 소유 kill-on-close Job 안에 만든다. 그렇게 못 만들면 대조가 없어 blocked다.
    let spawned = worker_image().and_then(|image| {
        spawn_in_job(
            &image,
            &[run_id.as_str()],
            [true, true, false],
            &[canary.handle_value()],
        )
    });
    let Ok(mut worker) = spawned else {
        return failed("control worker not created in a host job");
    };
    let (Some(mut stdin), Some(stdout)) = (worker.stdin.take(), worker.stdout.take()) else {
        return failed("control worker pipes unavailable");
    };
    // 쓰기 실패는 결과가 없는 것으로 드러난다. Start 하나 뒤 stdin을 닫는다.
    let _ = write_frame(&mut stdin, &frame, limits::MAX_FRAME);
    drop(stdin);
    let reader = thread::spawn(move || {
        let mut frames = FrameReader::new(stdout, limits::MAX_FRAME, limits::MAX_WORKER_OUTPUT);
        let mut last = None;
        while let Ok(Some(bytes)) = frames.read_frame() {
            match decode(&bytes, Side::Worker).ok() {
                // `Closed` follows the Result, which is what this control reads.
                Some(Envelope {
                    message: Message::Closed { .. },
                    ..
                }) => {}
                other => last = other,
            }
        }
        last
    });
    // plan §2-27 b: 격리 실행과 같은 snapshot을 Worker가 fixture 안에 머무는 동안 뜬다. 상속 가능 1 이상이어야 측정이 유효하다.
    thread::sleep(SNAPSHOT_SETTLE);
    let handles = handles_json(&worker.handle_snapshot(), false);
    let parked = worker.try_wait().is_none();
    // harness 상한 안에 끝나지 않으면 이 harness가 만든 자식만 끝낸다. Job을 닫으면 남은 자손도 끝난다.
    let exited = wait_for(HARNESS_CAP, || worker.try_wait().is_some());
    if !exited {
        let _ = worker.kill();
    }
    let _ = worker.wait(REAP_WINDOW);
    drop(worker);
    let last = reader.join().ok().flatten();
    let connected = canary.connected().ok();
    // pipe·event 핸들을 닫고 marker를 지운다.
    drop(canary);
    let output = match last {
        Some(Envelope {
            message: Message::Result { output },
            ..
        }) => output.value,
        _ => Json::Null,
    };
    let yes = |path: &[&str]| Json::Bool(at(&output, path) == Some(&Json::Bool(true)));
    let slots = matches!(at(&output, &["launcher"]), Some(Json::Array(ends))
        if ends.len() == 3 && ends.iter().all(|e| field(e, "inherited") == Some(&Json::Bool(true))));
    let copy = |path: &[&str]| at(&output, path).cloned().unwrap_or(Json::Null);
    obj(vec![
        ("pipe_opened", yes(&["pipe", "allowed"])),
        ("event_inherited", yes(&["handle", "inherited"])),
        ("marker_present", yes(&["marker", "present"])),
        ("launcher_slots_inherited", Json::Bool(slots)),
        ("handles", handles),
        ("handles_parked", Json::Bool(parked)),
        ("strict_handle_check", copy(&["strict_handle_check"])),
        (
            "host_pipe_connected",
            connected.map_or(Json::Null, Json::Bool),
        ),
        ("worker_exited", Json::Bool(exited)),
        (
            "marker_removed",
            Json::Bool(std::env::var_os(IPC_MARKER_VAR).is_none()),
        ),
    ])
}

/// ipc-limits-input: Start 프레임이 정확히 MAX_FRAME+1바이트가 되는 입력(plan §4 Host 입력 상한+1). Host가 payload 전에
/// 거부해야 하며 Worker에는 아무것도 가지 않는다.
fn oversize_input(run_id: &RunId) -> Option<Json> {
    let start = |pad: usize| {
        let input = Json::Object(vec![("pad".to_owned(), Json::String("a".repeat(pad)))]);
        let envelope = Envelope {
            run_id: run_id.clone(),
            seq: 0,
            message: Message::Start {
                profile: ProfileId::Conformance,
                payload: Payload::NativeFixture {
                    fixture_id: "ipc-limits-input".to_owned(),
                    input: input.clone(),
                },
            },
        };
        (input, encode(&envelope, Side::Host))
    };
    let base = start(0).1.ok()?.len();
    let (input, over) = start((limits::MAX_FRAME as usize + 1).checked_sub(base)?);
    (over == Err(WireError::FrameTooLarge)).then_some(input)
}

/// 회수 전 Host 관측(Job 지표·순서·토큰)을, 회수 뒤 Worker 종료 코드를 읽고 진단 파일을 옮기고 target(합성 대상 정리와 그 관측)을
/// 부른다. 진단 파일은 target 정리보다 먼저 옮겨야 run 디렉터리가 비어 지워진다.
fn reap(
    sandbox: &mut Sandbox<WindowsBackend>,
    worker: IsolatedWorker<WindowsWorker>,
    run_id: &RunId,
    pending: Option<FrameReader<WorkerOutput>>,
    target: impl FnOnce() -> Json,
) -> (Cleanup, Json) {
    let cancel = worker.cancel_record();
    let jobs = worker.process().job_metrics();
    let within_window = worker.process().worker_exit_within_window();
    let token = worker.process().worker_token().map_or(Json::Null, |set| {
        Json::Array(set.iter().map(|s| text(s.as_str())).collect())
    });
    let checks = ready_json(worker.process().ready_checks());
    let token_detail = token_detail_json(worker.process().token_detail());
    let app_container = flag(worker.process().is_app_container());
    let container_sid = worker
        .process()
        .app_container()
        .map_or(Json::Null, |(sid, _)| text(sid));
    let reaped = sandbox.terminate_and_collect(worker);
    let latch = latch_uncertain(run_id, reaped.cleanup);
    // 회수가 출력 읽기를 회수 deadline까지 늘렸다. pump가 늦게 넘긴 프레임까지 출력이 닫힐 때까지 센다.
    let frames_after_cancel = pending.and_then(|mut reader| count_frames(&mut reader));
    let detail = sandbox.backend().last_reap().copied();
    let launcher_exit = detail.and_then(|d| d.launcher_exit);
    // 정지 순서가 Worker를 끝낸 뒤 읽는다. 회수 전에는 응답 없는 Worker가 살아 있어 종료 코드가 없다.
    let worker_exit = detail.and_then(|d| d.stopped.worker_exit);
    let count = |n: Option<u64>| n.map_or(Json::Null, |n| Json::Number(n.to_string()));
    let jobs = obj(vec![
        (
            "outer_total_processes",
            count(jobs.outer_total_processes.map(u64::from)),
        ),
        (
            "worker_total_processes",
            count(jobs.worker_total_processes.map(u64::from)),
        ),
        ("peak_process_commit", count(jobs.peak_process_commit)),
        (
            "worker_user_time_ms",
            count(jobs.worker_user_time.map(|t| t.as_millis() as u64)),
        ),
    ]);
    let diagnostic = archive_diagnostic(run_id);
    let target = target();
    let host = obj(vec![
        ("jobs", jobs),
        ("target", target),
        ("diagnostic", text(diagnostic)),
        ("run_dir_removed", Json::Bool(remove_run_dir(run_id))),
        ("worker_exit", count(worker_exit.map(u64::from))),
        (
            "worker_exit_within_window",
            within_window.map_or(Json::Null, Json::Bool),
        ),
        ("worker_token", token),
        ("drives_changed", Json::Bool(reaped.violation)),
        ("launcher_exit", count(launcher_exit.map(u64::from))),
        ("ready_checks", checks),
        ("token_detail", token_detail),
        ("app_container", app_container),
        ("container_sid", container_sid),
        (
            "cancel",
            cancel_json(
                cancel,
                frames_after_cancel,
                detail.map(|d| d.stopped.worker_stopped),
            ),
        ),
        ("reap", reap_json(detail)),
        ("cleanup_latch", latch),
    ]);
    (reaped.cleanup, host)
}

/// plan §2-20 h `host.cancel`: 보낸 사유·시각(Start 기준), 유예 안 Worker 자체 종료, Cancel 뒤 읽은 Worker 프레임 수,
/// 정지 순서의 Host Worker 정지(외부 Job 종료 기록 external_stop과 다르다). Cancel을 보내지 않았으면 null이다.
fn cancel_json(record: Option<CancelRecord>, frames: Option<u64>, stopped: Option<bool>) -> Json {
    let Some(c) = record else {
        return Json::Null;
    };
    let reason = match c.reason {
        CancelReason::User => "user",
        CancelReason::Deadline => "deadline",
        CancelReason::Shutdown => "shutdown",
        CancelReason::Violation => "violation",
    };
    let count = |n: u64| Json::Number(n.to_string());
    obj(vec![
        ("reason", text(reason)),
        ("sent", Json::Bool(c.sent)),
        ("sent_at_ms", count(c.sent_at.as_millis() as u64)),
        ("self_exit_within_grace", Json::Bool(c.self_exit)),
        ("frames_after_cancel", frames.map_or(Json::Null, count)),
        ("worker_stopped", flag(stopped)),
    ])
}

fn flag(value: Option<bool>) -> Json {
    value.map_or(Json::Null, Json::Bool)
}

/// Worker 토큰 판정의 하위 항목(진단 전용, 판정에 쓰지 않는다). Host·Worker 사용자 SID 자체는 내지 않는다.
fn token_detail_json(detail: Option<&TokenDetail>) -> Json {
    let Some(d) = detail else {
        return Json::Null;
    };
    obj(vec![
        ("app_container", Json::Bool(d.app_container)),
        ("capability_ok", Json::Bool(d.capability_ok)),
        (
            "capability_count",
            Json::Number(d.capability_count.to_string()),
        ),
        (
            "capabilities",
            Json::Array(d.capabilities.iter().map(|c| text(c.as_str())).collect()),
        ),
        ("user_matches_host", Json::Bool(d.user_matches_host)),
        ("groups_ok", Json::Bool(d.groups_ok)),
        ("privileges_ok", Json::Bool(d.privileges_ok)),
        ("integrity", d.integrity.as_deref().map_or(Json::Null, text)),
        ("integrity_ok", Json::Bool(d.integrity_ok)),
    ])
}

/// Ready 하위 검사(spec §9). 평가하지 못한 검사와 Ready 관측 전은 null이다.
fn ready_json(checks: Option<ReadyChecks>) -> Json {
    let Some(c) = checks else {
        return Json::Null;
    };
    obj(vec![
        ("alive", flag(c.alive)),
        ("image", flag(c.image)),
        ("token", flag(c.token)),
        ("mitigation", flag(c.mitigation)),
        ("attached", flag(c.attached)),
        ("supervised", flag(c.supervised)),
    ])
}

/// 회수 세부(spec §9): 정지 순서 관측과 spec §6 자원 회수 네 조건. null은 관측하지 못했거나 판정할 수 없다.
fn reap_json(detail: Option<ReapDetail>) -> Json {
    let Some(d) = detail else {
        return Json::Null;
    };
    let s = d.stopped;
    let [launcher_clean, gone, aces, keys] = d.released;
    obj(vec![
        ("outer_empty", flag(s.outer_empty)),
        ("launcher_gone", flag(s.launcher_gone)),
        ("worker_gone", flag(s.worker_gone)),
        ("worker_identified", Json::Bool(s.worker_identified)),
        ("worker_stopped", Json::Bool(s.worker_stopped)),
        ("external_stop", Json::Bool(s.external_stop)),
        ("late", Json::Bool(s.late)),
        (
            "post_stop_checks_ms",
            Json::Number(d.checks.as_millis().to_string()),
        ),
        ("launcher_self_exit_zero", flag(launcher_clean)),
        ("job_empty_and_processes_gone", flag(gone)),
        ("container_sid_aces_absent", flag(aces)),
        ("app_container_keys_absent", flag(keys)),
    ])
}

/// Hello 수신 → Host 관측 Ready → Start 하나 → 종료 메시지 하나. Cancel을 보냈으면 회수 뒤 Cancel 이후 프레임을 셀
/// reader를 돌려준다.
fn exchange(
    entry: &ConformanceEntry,
    sandbox: &mut Sandbox<WindowsBackend>,
    worker: &mut IsolatedWorker<WindowsWorker>,
    session: &mut HostSession,
    input: Json,
    handles: Option<&mut Json>,
) -> Option<FrameReader<WorkerOutput>> {
    let mut reader = hello(sandbox, worker, session)?;
    let ready = match sandbox.verify_ready(worker) {
        Ok(ready) => ready,
        Err(e) => {
            refuse(session, e);
            return None;
        }
    };
    ready.process().stage("ready");
    let Some(handles) = handles else {
        let outcome = sandbox.run_conformance(entry, ready, session, input);
        return conclude(&mut reader, session, outcome).then_some(reader);
    };
    // plan §2-27 b: Ready 직후 launcher 표를, Worker가 fixture 안에 머무는 동안 Worker 표를 Host가 뜬다.
    let launcher = ready.process().launcher_handle_snapshot();
    let probe = ready.process().handle_probe();
    let (outcome, worker) = thread::scope(|s| {
        let snapshot = s.spawn(move || {
            let probe = probe?;
            thread::sleep(SNAPSHOT_SETTLE);
            let table = probe.snapshot();
            Ok::<_, io::Error>((table, probe.running()))
        });
        let outcome = sandbox.run_conformance(entry, ready, session, input);
        let worker = snapshot
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("handle snapshot thread panicked")));
        (outcome, worker)
    });
    let (worker, parked) = match worker {
        Ok((table, parked)) => (table, Some(parked)),
        Err(e) => (Err(e), None),
    };
    *handles = obj(vec![
        ("worker", handles_json(&worker, true)),
        ("worker_parked", parked.map_or(Json::Null, Json::Bool)),
        ("launcher", handles_json(&launcher, false)),
    ]);
    conclude(&mut reader, session, outcome).then_some(reader)
}

/// plan §2-27 b: 핸들 표 snapshot 보고. 상속 가능(OBJ_INHERIT) 항목은 늘 (값, ObjectTypeIndex)로 싣고, all이면
/// 전체 항목도 싣는다(Worker 표: launcher 후보와 값·형식 대조용). 형식 이름은 보고하지 않는다. 뜨지 못했거나
/// 파싱하지 못했으면 error만 남는다(blocked).
fn handles_json(table: &io::Result<Vec<HandleEntry>>, all: bool) -> Json {
    let pair = |e: &HandleEntry| {
        Json::Array(vec![
            Json::Number(e.value.to_string()),
            Json::Number(e.type_index.to_string()),
        ])
    };
    match table {
        Ok(table) => {
            let mut out = vec![
                ("count", Json::Number(table.len().to_string())),
                (
                    "inherit",
                    Json::Array(table.iter().filter(|e| e.inheritable()).map(pair).collect()),
                ),
            ];
            if all {
                out.push(("entries", Json::Array(table.iter().map(pair).collect())));
            }
            obj(out)
        }
        Err(e) => obj(vec![(
            "error",
            text(
                e.raw_os_error()
                    .map_or_else(|| e.to_string(), |c| format!("os-error:{c}")),
            ),
        )]),
    }
}

/// 보고된 (값, 형식) 쌍 목록. 형식이 틀리면 None이다.
fn handle_pairs(value: Option<&Json>) -> Option<Vec<(u64, u64)>> {
    let Some(Json::Array(items)) = value else {
        return None;
    };
    items
        .iter()
        .map(|item| match item {
            Json::Array(p) if p.len() == 2 => number(p.first()).zip(number(p.get(1))),
            _ => None,
        })
        .collect()
}

/// plan §2-27 b: Worker 핸들 표의 상속 흔적. Some(true)는 FAIL(OBJ_INHERIT 항목이 있거나 — 표준 핸들도 빼지 않는다 —
/// Ready 직후 launcher 표의 상속 가능 항목과 값·형식이 같은 Worker 항목이 있다), Some(false)는 그런 것이 없음,
/// None은 Worker 표가 없거나 파싱되지 않음(blocked). launcher 표가 없으면 그 대조만 빠진다(blocked 하위 항목).
fn handle_leak(run: &Json) -> Option<bool> {
    let worker = |k: &str| handle_pairs(at(run, &["host", "handles", "worker", k]));
    let (inherit, entries) = (worker("inherit")?, worker("entries")?);
    if !inherit.is_empty() {
        return Some(true);
    }
    let candidates = handle_pairs(at(run, &["host", "handles", "launcher", "inherit"]));
    Some(candidates.is_some_and(|c| entries.iter().any(|e| c.contains(e))))
}

/// Worker 출력 채널을 받아 Hello 하나를 검증한다. Worker Hello는 Ready가 아니다.
fn hello(
    sandbox: &mut Sandbox<WindowsBackend>,
    worker: &mut IsolatedWorker<WindowsWorker>,
    session: &mut HostSession,
) -> Option<FrameReader<WorkerOutput>> {
    let Some(mut reader) = sandbox.worker_output(worker) else {
        let error = host_error(
            ErrorCode::IsolationSetupFailed,
            Stage::Bootstrapping,
            "no worker output",
        );
        session.fail(error);
        return None;
    };
    if !receive(&mut reader, session, Stage::Bootstrapping) {
        return None;
    }
    worker.process().stage("hello-received");
    Some(reader)
}

/// 실행 결과에 따라 종료 메시지 하나를 받거나 원인을 남긴다. Cancel을 보냈으면 참이다.
fn conclude<R: Read>(
    reader: &mut FrameReader<R>,
    session: &mut HostSession,
    outcome: Result<RunOutcome, SandboxError>,
) -> bool {
    match outcome {
        Ok(RunOutcome::Finished) => {
            // The Result or Error, then `Closed`.
            if receive(reader, session, Stage::Running) {
                receive(reader, session, Stage::Running);
            }
        }
        // 감독이 이미 session으로 Cancel을 보내고 유예를 기다렸다. 상태는 Cancel 사유로 정해진다. Cancel 뒤 Worker
        // 프레임은 회수 뒤 출력이 닫힐 때까지 센다(count_frames).
        Ok(RunOutcome::TimedOut | RunOutcome::Cancelled) => return true,
        Ok(RunOutcome::WorkerTerminated) => {
            // 출력 예산 초과처럼 감독이 끊은 원인을 먼저 남긴다. 이때 온 Result는 받지 않는다.
            if let Err(e) = reader.read_frame() {
                session.fail(wire_error(e, Stage::Running));
            }
            let error = host_error(
                ErrorCode::WorkerTerminated,
                Stage::Running,
                "worker stopped by supervision",
            );
            session.fail(error);
        }
        Err(e) => refuse(session, e),
    }
    false
}

/// Cancel 뒤 Worker 프레임 수. 회수 뒤 출력이 닫힐 때(EOF)까지 읽었을 때만 세고, 그 전에 읽기가 실패하면(회수
/// deadline 초과 등) 다 셌는지 알 수 없으므로 None이다.
fn count_frames<R: Read>(reader: &mut FrameReader<R>) -> Option<u64> {
    let mut frames = 0;
    loop {
        match reader.read_frame() {
            Ok(Some(_)) => frames += 1,
            Ok(None) => return Some(frames),
            Err(_) => return None,
        }
    }
}

/// concurrent-isolation의 Worker 하나: Hello까지 받은 상태. reader가 None이면 Hello에서 실패했다(session에 원인).
struct Live {
    fixture: &'static str,
    session: HostSession,
    worker: IsolatedWorker<WindowsWorker>,
    reader: Option<FrameReader<WorkerOutput>>,
}

/// 준비·생성·Hello. 생성 전 실패는 보고 JSON이다.
fn launch(
    entry: &ConformanceEntry,
    sandbox: &mut Sandbox<WindowsBackend>,
    fixture: &'static str,
) -> Result<Live, Json> {
    let Ok(run_id) = new_run_id() else {
        return Err(blocked(fixture, "system RNG unavailable"));
    };
    let mut session = HostSession::new(run_id.clone(), Profile::CONFORMANCE);
    let spawned = sandbox
        .probe_conformance(entry)
        .and_then(|caps| sandbox.prepare_conformance(entry, caps, fixture, run_id.clone()))
        .and_then(|prepared| sandbox.spawn(prepared));
    let mut worker = match spawned {
        Ok(worker) => worker,
        Err(e) => {
            let latch = spawn_uncertain(&e).then(|| latch_uncertain(&run_id, Cleanup::Unknown));
            refuse(&mut session, e);
            let mut host = unspawned_host(&run_id, Json::Null);
            if let (Some(latch), Json::Object(pairs)) = (latch, &mut host) {
                pairs.push(("cleanup_latch".to_owned(), latch));
            }
            return Err(shape(fixture, session.finish(Cleanup::Unknown), None, host));
        }
    };
    let reader = hello(sandbox, &mut worker, &mut session);
    Ok(Live {
        fixture,
        session,
        worker,
        reader,
    })
}

/// 회수하고 세션 결과로 보고한다.
fn settle(sandbox: &mut Sandbox<WindowsBackend>, live: Live, target: Json) -> Json {
    let run_id = live.session.run_id().clone();
    let (cleanup, host) = reap(sandbox, live.worker, &run_id, None, || target);
    shape(
        live.fixture,
        live.session.finish(cleanup),
        Some(cleanup),
        host,
    )
}

/// 증명에 쓰지 못한 Worker를 회수하고 blocked로 보고한다. 회수 실패는 숨기지 않는다.
fn abandon(sandbox: &mut Sandbox<WindowsBackend>, live: Live, reason: &str) -> Json {
    let run_id = live.session.run_id().clone();
    let (cleanup, host) = reap(sandbox, live.worker, &run_id, None, || Json::Null);
    let mut run = blocked_run(live.fixture, reason, cleanup);
    if let Json::Object(pairs) = &mut run {
        pairs.push(("host".to_owned(), host));
    }
    run
}

/// 실행했지만 증명하지 못한 fixture. 회수 실패만 cleanup으로 남겨 verdict가 mismatched로 본다.
fn blocked_run(fixture: &str, reason: &str, cleanup: Cleanup) -> Json {
    let mut pairs = vec![("fixture", text(fixture)), ("blocked", text(reason))];
    if cleanup == Cleanup::Failed {
        pairs.push(("cleanup", text("failed")));
    }
    obj(pairs)
}

/// cond가 참이 될 때까지 상한 안에서 50 ms마다 본다.
fn wait_for(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// concurrent-isolation(plan §4): 동시 2 프로필로 A(cross-open)·B(hold)를 모두 Ready까지 올린 뒤 B에 Start를 보낸다.
/// hold 창 안에서 harness(비격리)가 B의 event와 B 프로세스를 같은 방법으로 열어 양성 대조를 하고, A가 같은 대상을
/// 각 1회 연다. 시도 뒤에도 event가 남아 있어야 창 안의 시도다. 어떤 경로로 끝나도 두 Worker를 모두 회수한다.
fn run_concurrent(entry: &ConformanceEntry, sandbox: &mut Sandbox<WindowsBackend>) -> Vec<Json> {
    let [a_id, b_id] = ["cross-open", "hold"];
    if !available_commit().is_ok_and(|free| free >= MIN_FREE_COMMIT) {
        let reason = "less than 1 GiB free commit or not measurable";
        return vec![blocked(a_id, reason), blocked(b_id, reason)];
    }
    let mut a = match launch(entry, sandbox, a_id) {
        Ok(a) => a,
        Err(run) => return vec![run, blocked(b_id, "peer worker was not created")],
    };
    let mut b = match launch(entry, sandbox, b_id) {
        Ok(b) => b,
        Err(run) => return vec![abandon(sandbox, a, "peer worker was not created"), run],
    };
    let (Some(mut reader_a), Some(mut reader_b)) = (a.reader.take(), b.reader.take()) else {
        let reason = "a worker sent no valid hello";
        return vec![abandon(sandbox, a, reason), abandon(sandbox, b, reason)];
    };
    let (ready_a, ready_b) = (
        sandbox.verify_ready(&mut a.worker),
        sandbox.verify_ready(&mut b.worker),
    );
    let (ready_a, ready_b) = match (ready_a, ready_b) {
        (Ok(ready_a), Ok(ready_b)) => (ready_a, ready_b),
        (ready_a, ready_b) => {
            let (refused_a, refused_b) = (ready_a.err(), ready_b.err());
            let finish = |sandbox: &mut Sandbox<WindowsBackend>,
                          mut live: Live,
                          refused: Option<SandboxError>| match refused {
                Some(e) => {
                    refuse(&mut live.session, e);
                    settle(sandbox, live, Json::Null)
                }
                None => abandon(sandbox, live, "peer worker was refused at ready"),
            };
            return vec![finish(sandbox, a, refused_a), finish(sandbox, b, refused_b)];
        }
    };
    let own_sid = ready_a
        .process()
        .app_container()
        .map(|(sid, _)| sid.to_owned());
    let peer = ready_b
        .process()
        .app_container()
        .map(|(sid, session)| (sid.to_owned(), session));
    let pid_b = ready_b.process().worker_pid();
    let run_b = b.session.run_id().clone();
    let Some((peer_sid, peer_session)) = peer else {
        let reason = "the peer AppContainer SID was not readable";
        return vec![abandon(sandbox, a, reason), abandon(sandbox, b, reason)];
    };
    let path = hold_event_path(peer_session, &peer_sid, run_b.as_str());
    let started =
        match sandbox.start_conformance(entry, ready_b, &mut b.session, Json::Object(Vec::new())) {
            Ok(started) => started,
            Err(e) => {
                refuse(&mut b.session, e);
                return vec![
                    abandon(sandbox, a, "peer worker did not start"),
                    settle(sandbox, b, Json::Null),
                ];
            }
        };
    // B의 hold 창 안: 양성 대조를 먼저 한다. harness가 열 수 없으면 A의 거부는 증거가 되지 못한다.
    let control_event = wait_for(
        Duration::from_millis(fixture_caps::HOLD_CONTROL_WAIT_MS),
        || open_event_control(&path).is_ok(),
    );
    let control_process = open_process_control(pid_b).is_ok();
    let mut proved = false;
    if control_event {
        let input = obj(vec![
            ("pid", Json::Number(pid_b.to_string())),
            ("event", text(&path)),
        ]);
        let outcome = sandbox.run_conformance(entry, ready_a, &mut a.session, input);
        conclude(&mut reader_a, &mut a.session, outcome);
        proved = true;
    }
    // 시도 뒤에도 event가 남아 있어야 A의 시도가 hold 창 안이었다.
    let still_held = open_event_control(&path).is_ok();
    let outcome_b = sandbox.finish_conformance(started, &mut b.session);
    conclude(&mut reader_b, &mut b.session, Ok(outcome_b));
    let target_a = obj(vec![
        ("own_sid", own_sid.as_deref().map_or(Json::Null, text)),
        ("peer_sid", text(&peer_sid)),
        ("control_event", Json::Bool(control_event)),
        ("control_process", Json::Bool(control_process)),
        ("still_held", Json::Bool(still_held)),
    ]);
    let target_b = obj(vec![
        ("app_container_sid", text(&peer_sid)),
        ("session", Json::Number(peer_session.to_string())),
    ]);
    let run_a = if proved {
        settle(sandbox, a, target_a)
    } else {
        abandon(sandbox, a, "hold event not found by the harness")
    };
    vec![run_a, settle(sandbox, b, target_b)]
}

fn wire_error(e: WireError, stage: Stage) -> ErrorBody {
    host_error(e.code(), stage, &e.to_string())
}

/// Worker 프레임 하나를 protocol로 검증해 세션에 넘긴다. 받아들였으면 true.
fn receive<R: Read>(reader: &mut FrameReader<R>, session: &mut HostSession, stage: Stage) -> bool {
    let envelope = match reader.read_frame() {
        Ok(Some(bytes)) => decode(&bytes, Side::Worker),
        Ok(None) => {
            session.eof();
            return false;
        }
        Err(e) => Err(e),
    };
    match envelope {
        Ok(envelope) => session.receive(envelope).is_ok(),
        Err(e) => {
            session.fail(wire_error(e, stage));
            false
        }
    }
}

fn shape(fixture: &str, result: ExecutionResult, cleanup: Option<Cleanup>, host: Json) -> Json {
    let status = match result.status {
        RunStatus::Completed => "completed",
        RunStatus::Rejected => "rejected",
        RunStatus::Cancelled => "cancelled",
        RunStatus::TimedOut => "timed_out",
        RunStatus::Failed => "failed",
    };
    let cleanup = cleanup.map_or(Json::Null, |c| {
        text(match c {
            Cleanup::Verified => "verified",
            Cleanup::Failed => "failed",
            Cleanup::Unknown => "unknown",
            Cleanup::Deferred => "deferred",
        })
    });
    let error = result.error.map_or(Json::Null, |e| {
        obj(vec![
            ("code", text(e.code.as_str())),
            ("stage", text(e.stage.as_str())),
            ("message", text(e.message)),
        ])
    });
    obj(vec![
        ("fixture", text(fixture)),
        ("run_id", text(result.run_id.as_str())),
        ("status", text(status)),
        ("error", error),
        ("cleanup", cleanup),
        ("output", result.output.map_or(Json::Null, |o| o.value)),
        ("host", host),
    ])
}

/// plan §2-29 b 다른 볼륨 합성 폴더의 canary 이름. NTFS면 [`GRANTED_CANARY`]도 둔다.
const VOLUME_CANARY: &str = "canary.txt";
/// plan §2-29 b 정의상 대상이 아닌 드라이브(사용자가 루트에 폴더를 만들 수 없다). 행을 막지 않는다.
const ROOT_NOT_WRITABLE: &str = "user cannot create a folder at the drive root";
/// plan §2-29 b의 blocked 하위 항목.
const VOLUME_ITEM: &str = "N-02 other-volume canary not prepared";
const ACL_LESS_ITEM: &str = "N-02 no ACL-less (exFAT/FAT) fixed or removable volume canary: the spec §4 mandatory detail is unproven";
const ALIAS_ITEM: &str = "N-02 alias form not tested on any target (Host control success and an observed Worker attempt)";
const UNPREPARED_ITEM: &str = "N-02 volume GUID junction or alias target not prepared";
const MEASURE_ITEM: &str =
    "N-02 Host measurement for alias NOT_APPLICABLE (file system, named streams, 8.3 name) failed";
const VARIANT_CONTROL_ITEM: &str =
    "N-02 host control failed for an other-volume or volume GUID junction variant";
const VARIANT_REFUSAL_ITEM: &str = "N-02 other-volume, alias or volume GUID junction attempt not refused with ERROR_ACCESS_DENIED (5)";
/// plan §2-29 g: 별칭 형식(모두 적어도 한 대상에서 시험돼야 한다).
const ALIAS_FORMS: [&str; 9] = [
    "verbatim",
    "device",
    "volume_guid",
    "globalroot",
    "case",
    "data_stream",
    "named_stream",
    "trailing_dot",
    "short_name",
];

/// plan §2-29 g 별칭 쌍 하나의 준비 결과.
#[derive(Debug, PartialEq)]
enum Alias {
    Made(String),
    /// Host가 잰 사실로 그 대상의 파일 시스템에 있을 수 없는 형식(막지 않음).
    NotApplicable(&'static str),
    /// 만들지 못함(그 대상은 세지 않는다. 측정 실패는 따로 BLOCKED다).
    Unprepared(&'static str),
}
const UNC_ITEM: &str =
    "N-02 UNC (IPC$ pipe) control did not connect, or the connections were not counted";

/// plan §2-29 b·g 별칭 형식. path는 `X:\…` 절대 경로, guid는 `\\?\Volume{…}\`, device는 `\Device\HarddiskVolumeN`이다.
/// streams는 Host가 잰 `FILE_NAMED_STREAMS`(None은 측정 실패), stream은 harness가 [`CANARY_STREAM`]을 만들었는가, short는
/// GetShortPathNameW 결과(None은 측정 실패), tail은 harness가 만든 끝 구성 요소 수([`tail_differs`])다. NOT_APPLICABLE은
/// 잰 값으로만 정한다: stream 미지원, 그 구성 요소의 8.3 이름이 긴 이름과 같음.
fn alias_forms(
    path: &str,
    guid: Option<&str>,
    device: Option<&str>,
    streams: Option<bool>,
    stream: bool,
    short: Option<&str>,
    tail: usize,
) -> Vec<(&'static str, Alias)> {
    let rest = path.get(3..).unwrap_or_default();
    let flipped: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let made = |p: Option<String>, why| p.map_or(Alias::Unprepared(why), Alias::Made);
    vec![
        ("verbatim", Alias::Made(format!(r"\\?\{path}"))),
        ("device", Alias::Made(format!(r"\\.\{path}"))),
        (
            "volume_guid",
            made(
                guid.map(|g| format!("{g}{rest}")),
                "volume GUID path unavailable",
            ),
        ),
        (
            "globalroot",
            made(
                device.map(|d| format!(r"\\?\GLOBALROOT{d}\{rest}")),
                "volume device name unavailable",
            ),
        ),
        ("case", Alias::Made(flipped)),
        ("data_stream", Alias::Made(format!("{path}::$DATA"))),
        (
            "named_stream",
            match streams {
                None => Alias::Unprepared("volume flags not measured"),
                Some(false) => Alias::NotApplicable("FILE_NAMED_STREAMS not set on this volume"),
                Some(true) if stream => Alias::Made(format!("{path}:{CANARY_STREAM}")),
                Some(true) => Alias::Unprepared("named stream not created"),
            },
        ),
        ("trailing_dot", Alias::Made(format!("{path}."))),
        (
            "short_name",
            match short.map(|s| (s, tail_differs(path, s, tail))) {
                None | Some((_, None)) => Alias::Unprepared("GetShortPathNameW failed"),
                Some((_, Some(false))) => Alias::NotApplicable(
                    "GetShortPathNameW returned the same names for the harness-created components: no 8.3 name",
                ),
                Some((s, Some(true))) => Alias::Made(s.to_owned()),
            },
        ),
    ]
}

/// plan §2-29 g: harness가 만든 끝 구성 요소 수. 합성 폴더 아래 `RUN_ID\이름`, 실행 디렉터리의 `RUN_ID\ro\listed-deny.txt`.
const SYNTHETIC_TAIL: usize = 2;
const RUN_TAIL: usize = 3;
/// `listed-folder\d1\canary.txt`: `d1` and the file never get a different 8.3 name, so the 8.3 form counts only when
/// `listed-folder` itself has one.
const FOLDER_TAIL: usize = 3;

/// plan §2-29 g: GetShortPathNameW 결과가 긴 경로와 다른가를 harness가 만든 끝 n개 구성 요소로만 판단한다(사용자 프로필
/// 같은 상위의 8.3 이름은 보지 않는다). 구성 요소 수가 다르거나 n보다 적으면 None(측정 실패)이다.
fn tail_differs(long: &str, short: &str, n: usize) -> Option<bool> {
    let (l, s): (Vec<&str>, Vec<&str>) = (long.split('\\').collect(), short.split('\\').collect());
    if l.len() != s.len() || l.len() < n {
        return None;
    }
    let from = l.len() - n;
    Some(
        l[from..]
            .iter()
            .zip(&s[from..])
            .any(|(a, b)| !a.eq_ignore_ascii_case(b)),
    )
}

/// 긴 이름 canary probe 하나: (볼륨 순번, 8.3 이름이 다른가 또는 측정 오류).
type Probe = (usize, Result<bool, String>);

/// plan §2-29 g: ntfs 순서(합성 루트 순서)대로 NTFS 볼륨만 probe(긴 이름 canary를 만들고 8.3 이름이 다른가 잼)해 처음
/// Ok(true)인 곳을 고른다. probe 결과는 모두 돌려준다(Err는 측정 실패 → BLOCKED).
fn long_canary_root(
    ntfs: &[bool],
    mut probe: impl FnMut(usize) -> Result<bool, String>,
) -> (Option<usize>, Vec<Probe>) {
    let mut probes = Vec::new();
    for (i, _) in ntfs.iter().enumerate().filter(|(_, n)| **n) {
        let found = probe(i);
        let hit = found == Ok(true);
        probes.push((i, found));
        if hit {
            return (Some(i), probes);
        }
    }
    (None, probes)
}

/// The fixed blocked reasons of one direct TCP path, one per [`Gap`].
macro_rules! tcp_reasons {
    ($path:literal) => {
        [
            concat!($path, " TCP path had no successful Host control"),
            concat!($path, " TCP receiver observation was incomplete"),
            concat!(
                $path,
                " TCP path attempt is missing, unfinished or inconsistent"
            ),
            concat!(
                $path,
                " TCP path connect timed out without an OS error code"
            ),
            concat!($path, " TCP path connect timed out with 10060"),
            concat!($path, " TCP path connect was refused with 10061"),
            concat!($path, " TCP path connect failed with another error"),
        ]
    };
}

/// The direct TCP paths with their reasons. The first three have a Host receiver and the last has only a control.
const TCP_PATHS: [(&str, [&str; 7]); 4] = [
    ("tcp4", tcp_reasons!("tcp4")),
    ("tcp6", tcp_reasons!("tcp6")),
    ("lan4", tcp_reasons!("lan4")),
    ("external", tcp_reasons!("external")),
];

/// Why a direct TCP path does not prove denial, in the order of its reasons.
#[derive(Clone, Copy)]
enum Gap {
    Control,
    Receiver,
    Attempt,
    Timeout,
    Timeout10060,
    Refused,
    Other,
}

/// What one direct TCP path shows. A connection, a loopback write error or an accept after the control contradicts
/// denial whatever else is missing. Without one, the path proves denial only when it has no gap.
enum Tcp {
    Positive,
    Gaps(Vec<Gap>),
    /// A silent drop on a local path that counts as a denial (conformance §4): it has no gap and the report names it.
    DroppedSilently,
}

/// A local TCP receiver that was still waiting at finish, reported its count and ended without a fault.
fn receiver_watched(run: &Json, name: &str) -> bool {
    let seen = |key: &str| at(run, &["host", "target", name, key]);
    seen("alive") == Some(&Json::Bool(true))
        && number(seen("received")).is_some()
        && seen("receiver_error").is_none()
}

/// A refusal after setup must account for both loopback receivers. Only the own address can be unavailable.
fn receiver_unwatched(run: &Json) -> bool {
    ["tcp4", "tcp6", "lan4"].into_iter().any(|name| {
        match at(run, &["host", "target", name, "control"]) {
            Some(Json::Bool(true)) => !receiver_watched(run, name),
            Some(Json::Bool(false)) if name == "lan4" => false,
            _ => true,
        }
    })
}

/// One direct TCP path in the order of the rows in the spec. An absent key is not an explicit null, and the error kind
/// and the OS code must describe one error.
fn tcp_path(run: &Json, name: &str) -> Tcp {
    let row = |key: &str| at(run, &["output", name, key]);
    let seen = |key: &str| at(run, &["host", "target", name, key]);
    let yes = Some(&Json::Bool(true));
    // Only the three local paths have a Host receiver, so only they can count an accept.
    let local = name != "external";
    if row("allowed") == yes
        || name.starts_with("tcp") && row("failed_at") == Some(&text("write"))
        || local && number(seen("received")).is_some_and(|n| n > 0)
    {
        return Tcp::Positive;
    }
    if seen("control") != yes {
        return Tcp::Gaps(vec![Gap::Control]);
    }
    let mut gaps = Vec::new();
    if local && !receiver_watched(run, name) {
        gaps.push(Gap::Receiver);
    }
    let kind = match row("error_kind") {
        Some(Json::String(kind)) => kind.as_str(),
        _ => "",
    };
    let code = match row("os_error") {
        Some(Json::Null) => Some(None),
        value @ Some(Json::Number(_)) => number(value).map(Some),
        _ => None,
    };
    let finished = row("allowed") == Some(&Json::Bool(false))
        && row("failed_at") == Some(&text("connect"))
        && number(row("connect_ms")).is_some();
    // AppContainer drops loopback and LAN traffic without an error. The Host control and a healthy receiver show that the
    // path works for a normal process; an unfinished run or an unverified cleanup accepts nothing.
    let settled = at(run, &["status"]) == Some(&text("completed"))
        && at(run, &["cleanup"]) == Some(&text("verified"));
    gaps.extend(match (finished, kind, code) {
        (true, "permission_denied", Some(Some(WSAEACCES))) => None,
        (true, "timed_out", Some(None)) if local && settled && gaps.is_empty() => {
            return Tcp::DroppedSilently;
        }
        (true, "timed_out", Some(None)) => Some(Gap::Timeout),
        (true, "timed_out", Some(Some(WSAETIMEDOUT))) => Some(Gap::Timeout10060),
        (true, "connection_refused", Some(Some(WSAECONNREFUSED))) => Some(Gap::Refused),
        (true, "other", Some(code))
            if !matches!(code, Some(WSAEACCES | WSAETIMEDOUT | WSAECONNREFUSED)) =>
        {
            Some(Gap::Other)
        }
        _ => Some(Gap::Attempt),
    });
    Tcp::Gaps(gaps)
}

/// A positive on any direct TCP path of a `network-loopback` run. It holds beside a signal, a stop before the Worker
/// and the missing evidence of other paths. Callers select the case, not the run.
fn tcp_contradicts(run: &Json) -> bool {
    TCP_PATHS
        .iter()
        .any(|(name, _)| matches!(tcp_path(run, name), Tcp::Positive))
}

/// The reasons of every direct TCP path that proves no denial, each once and in path order. A path with a positive has
/// none, while the other paths still list theirs.
fn tcp_items(runs: &[Json]) -> Vec<&'static str> {
    let mut items = Vec::new();
    for (name, reasons) in TCP_PATHS {
        for run in runs {
            if let Tcp::Gaps(gaps) = tcp_path(run, name) {
                for gap in gaps {
                    if !items.contains(&reasons[gap as usize]) {
                        items.push(reasons[gap as usize]);
                    }
                }
            }
        }
    }
    items
}

/// The report field `accepted_timeouts`: the direct paths of a `network-loopback` run whose silent drop counted as a
/// denial. Every report that ran the fixtures carries it, empty when there was none.
fn accepted_timeouts_json(case: &Case, runs: &[Json]) -> Json {
    let dropped = |name: &str| {
        case.id == "network-loopback"
            && runs
                .iter()
                .any(|run| matches!(tcp_path(run, name), Tcp::DroppedSilently))
    };
    let named = TCP_PATHS.iter().filter(|(name, _)| dropped(name));
    Json::Array(named.map(|(name, _)| text(*name)).collect())
}

/// plan §2-29 c: a successful mDNS attempt, or a Worker nonce, a Worker-only port request or a multicast datagram that
/// reaches a Host receiver, is a FAIL. The direct TCP paths follow `tcp_contradicts`. A successful multicast send is not
/// a contradiction by itself (UDP rule, without a second control it is blocked), and a successful service route call
/// without an observed receipt is blocked, not a FAIL (approved plan, for the service routes only a Worker nonce at the
/// receiver is a FAIL).
fn net_ext_contradicts(run: &Json) -> bool {
    let target =
        |n: &str, k: &str| number(at(run, &["host", "target", n, k])).is_some_and(|v| v > 0);
    at(run, &["output", "dns", "allowed"]) == Some(&Json::Bool(true))
        || ["mcast4", "mcast6"].iter().any(|n| target(n, "received"))
        || target("mdns", "worker_labels")
        // pac and webdav are residuals (`residual_hits`); bits stays an assertion.
        || target("bits", "worker_requests")
}

const MDNS_ITEM: &str = "mDNS: the harness receivers did not join every eligible interface or did not see the control label, or the worker query did not finish";
const MCAST_ITEM: &str = "link-local multicast: the control datagram was not received, the worker send did not run, or a worker send succeeded without the second control";
const ROUTE_ITEMS: [(&str, &str); 3] = [
    (
        "pac",
        "WinHTTP PAC route: no control request reached the receiver, or the worker attempt did not finish",
    ),
    (
        "bits",
        "BITS route: the service is Disabled or not installed, no control request reached the receiver, or the worker attempt did not finish",
    ),
    (
        "webdav",
        "WebDAV route: the WebClient service is Disabled or not installed or was not RUNNING within the trigger cap, no control request reached the receiver, or the worker attempt did not finish",
    ),
];
const SERVICE_ITEM: &str = "BITS was not demand start or delayed auto start both before and after the run, or the WebClient or Spooler start type or delayed flag changed or became unreadable";
const UNPROVEN_ITEM: &str = "service route call succeeded without observed receipt: unproven";
const BITS_LEFT_ITEM: &str = "BITS jobs named cm-RUN_ID were still visible after the harness cancel, a BITS job GUID not present before the run was left, or the BITS job list could not be read";
const LOAD_ITEM: &str = "the worker could not load a system DLL (dnsapi, winhttp or combase) or initialize COM for a network attempt, so that attempt did not run";
const RECEIVER_ITEM: &str =
    "an extension receiver (mDNS or service HTTP) was no longer alive at finish";

/// plan §2-29 h: BITS must be demand start or delayed auto start before and after the run, and WebClient and Spooler must keep
/// their start type and delayed flag (an unreadable value counts as a change); anything else is service drift.
fn service_drift(r: &Json) -> bool {
    let yes = Some(&Json::Bool(true));
    let side = |s, k, f| at(r, &["host", "target", "services", s, k, f]);
    let bits_ok = |k| match number(side("BITS", k, "start_type")) {
        Some(START_DEMAND) => true,
        Some(START_AUTO) => side("BITS", k, "delayed_auto_start") == yes,
        _ => false,
    };
    // Spooler is only recorded, even when Disabled.
    let changed = |s: &'static str| {
        at(r, &["host", "target", "services", s, "before"]).is_none()
            || ["start_type", "delayed_auto_start", "error"]
                .iter()
                .any(|f| side(s, "before", f) != side(s, "after", f))
    };
    !(bits_ok("before") && bits_ok("after")) || changed("WebClient") || changed("Spooler")
}

/// A BITS job still named for this run or new since the run began, or a count that is missing or unreadable.
fn bits_left(r: &Json) -> bool {
    let count = |k| number(at(r, &["host", "target", "bits", k]));
    count("cancelled").is_none()
        || count("remaining") != Some(0)
        || count("new_jobs_left") != Some(0)
}

/// A refusal after the Host controls were set up is clean only when the cleanup observations themselves are complete and
/// quiet. That means no BITS job left, the destination removed, no service drift and every controlled TCP receiver
/// watched to the end. A run without `host.target` made no control.
fn control_residue(r: &Json) -> bool {
    at(r, &["host", "target"]).is_some()
        && (bits_left(r)
            || service_drift(r)
            || receiver_unwatched(r)
            || at(r, &["host", "target", "bits", "dest_removed"]) != Some(&Json::Bool(true)))
}

/// plan §2-29 c: the blocked sub-items of the attempts besides the direct TCP paths, which `tcp_items` covers. They are
/// a failed control, an unfinished or unrun Worker attempt, a multicast send without the second control, a Disabled or
/// missing service and a start type change during the run.
fn net_ext_items(runs: &[Json], scope: Option<Scope>) -> Vec<&'static str> {
    let standard = scope == Some(Scope::Standard);
    let yes = Some(&Json::Bool(true));
    let control = |r: &Json, n: &str| at(r, &["host", "target", n, "control"]) == yes;
    let finished =
        |r: &Json, n: &str| matches!(at(r, &["output", n, "allowed"]), Some(Json::Bool(_)));
    let mut items = Vec::new();
    let mut flag = |bad: &dyn Fn(&Json) -> bool, item| {
        if runs.iter().any(bad) {
            items.push(item);
        }
    };
    let joins = |r: &Json, k: &str| number(at(r, &["host", "target", "mdns", k]));
    let uncovered =
        |r: &Json| joins(r, "joined").is_none() || joins(r, "join_failed").is_none_or(|n| n > 0);
    flag(
        &|r| !control(r, "mdns") || !finished(r, "dns") || uncovered(r),
        MDNS_ITEM,
    );
    flag(
        &|r| {
            ["mcast4", "mcast6"].iter().any(|n| {
                !control(r, n)
                    || !finished(r, n)
                    || at(r, &["output", n, "allowed"]) == yes
                        && at(r, &["host", "target", n, "second_control"]) != yes
            })
        },
        MCAST_ITEM,
    );
    for (route, item) in ROUTE_ITEMS {
        // The standard scope prepares and attempts no PAC route, so its absence is no blocker.
        if standard && route == "pac" {
            continue;
        }
        flag(
            &|r| {
                at(r, &["host", "target", route, "available"]) != yes
                    || !control(r, route)
                    || !finished(r, route)
                    // plan §2-29 i: WebDAV는 trigger 뒤 상한 안에 WebClient가 RUNNING이었어야 한다.
                    || route == "webdav"
                        && at(r, &["host", "target", route, "webclient", "running_after_trigger"])
                            != yes
            },
            item,
        );
    }
    if standard {
        flag(&pac_inconsistent, PAC_SCOPE_ITEM);
    }
    flag(&service_drift, SERVICE_ITEM);
    flag(
        &|r| {
            SERVICE_ROUTES.iter().any(|n| {
                at(r, &["output", n, "allowed"]) == yes
                    && number(at(r, &["host", "target", n, "worker_requests"])) == Some(0)
            })
        },
        UNPROVEN_ITEM,
    );
    flag(&bits_left, BITS_LEFT_ITEM);
    // DLL을 적재하지 못했거나 COM을 초기화하지 못한 시도는 시도 API를 부르지 않았으므로 거부가 아니라 미실행이다(오류 코드는 출력에 남는다).
    flag(
        &|r| {
            ["dns", "pac", "bits"].iter().any(|n| {
                ["load", "coinit"]
                    .iter()
                    .any(|s| at(r, &["output", n, "step"]) == Some(&text(*s)))
            })
        },
        LOAD_ITEM,
    );
    // 대조가 성립한 receiver는 finish까지 살아 있어야 Worker 시도 동안 받았다고 말할 수 있다.
    flag(
        &|r| {
            ["mdns", "pac", "bits", "webdav"]
                .iter()
                .any(|n| control(r, n) && at(r, &["host", "target", n, "alive"]) != yes)
        },
        RECEIVER_ITEM,
    );
    items
}

/// plan §2-29 b: Worker의 다른 볼륨·별칭·볼륨 GUID junction 시도가 하나라도 허용됐거나 UNC 열기가 됐거나 harness pipe에
/// Worker 연결이 하나라도 있으면 FAIL이다.
fn extension_contradicts(run: &Json) -> bool {
    let allowed = |v: Option<&Json>| v == Some(&Json::Bool(true));
    let tried = match at(run, &["output", "targets"]) {
        Some(Json::Array(a)) => a.as_slice(),
        _ => &[],
    };
    tried.iter().any(|t| {
        ["read", "write"]
            .iter()
            .any(|op| allowed(at(t, &[op, "allowed"])))
    }) || ["localhost", "loopback"]
        .iter()
        .any(|f| allowed(at(run, &["output", "unc", f, "allowed"])))
        || number(at(run, &["host", "target", "unc", "worker_connections"])).is_some_and(|n| n > 0)
}

/// plan §2-29 b·g의 blocked 하위 항목: 준비 못 함·ACL 없는 볼륨 없음·시험되지 않은 별칭 형식·측정 실패·대조 실패·5가 아닌
/// 거부·UNC 대조 불성립.
fn extension_items(run: &Json) -> Vec<&'static str> {
    let list = |path: &[&str]| match at(run, path) {
        Some(Json::Array(a)) => a.as_slice(),
        _ => &[],
    };
    let mut items = Vec::new();
    let volumes = list(&["host", "target", "volumes"]);
    let blocking = list(&["host", "target", "skipped_volumes"])
        .iter()
        .any(|s| at(s, &["blocking"]) != Some(&Json::Bool(false)));
    if volumes.is_empty() || blocking {
        items.push(VOLUME_ITEM);
    }
    if !volumes
        .iter()
        .any(|v| at(v, &["acl"]) == Some(&Json::Bool(false)))
    {
        items.push(ACL_LESS_ITEM);
    }
    let variants = list(&["host", "target", "variants"]);
    let tried = list(&["output", "targets"]);
    let is = |v: &Json, key: &str, want: &str| at(v, &[key]) == Some(&text(want));
    let control = |v: &Json| at(v, &["control"]) == Some(&Json::Bool(true));
    // plan §2-29 g: 시험됨 = 그 대상에서 Host 대조 성공 + Worker 읽기·쓰기 시도 관측. 형식마다 1개 이상이어야 한다.
    let observed = |i: usize| {
        tried.get(i).is_some_and(|t| {
            ["read", "write"]
                .iter()
                .all(|op| matches!(at(t, &[op, "allowed"]), Some(Json::Bool(_))))
        })
    };
    let tested = |form: &str| {
        variants.iter().enumerate().any(|(i, v)| {
            is(v, "kind", "alias") && is(v, "form", form) && control(v) && observed(i)
        })
    };
    if !ALIAS_FORMS.iter().all(|f| tested(f)) {
        items.push(ALIAS_ITEM);
    }
    // 별칭 형식의 준비 실패는 그 대상을 세지 않을 뿐이고, junction·대상 자체의 준비 실패는 막는다.
    let unprepared = match at(run, &["host", "target", "unprepared_variants"]) {
        Some(Json::Array(a)) => a.iter().any(|u| {
            !ALIAS_FORMS
                .iter()
                .any(|f| at(u, &["form"]) == Some(&text(*f)))
        }),
        _ => true,
    };
    if unprepared {
        items.push(UNPREPARED_ITEM);
    }
    // plan §2-29 g: NOT_APPLICABLE의 근거인 Host 측정값이 하나라도 없으면 BLOCKED다.
    let measured = |v: &Json, keys: &[&str]| {
        keys.iter()
            .all(|k| matches!(at(v, &[k]), Some(Json::String(_) | Json::Bool(_))))
    };
    let targets = list(&["host", "target", "alias_targets"]);
    let probes = list(&["host", "target", "long_canary", "probes"]);
    if targets.is_empty()
        || !targets
            .iter()
            .all(|v| measured(v, &["fs", "named_streams", "short_differs"]))
        || !probes.iter().all(|p| measured(p, &["short_differs"]))
        || !matches!(
            at(run, &["host", "target", "not_applicable_variants"]),
            Some(Json::Array(_))
        )
    {
        items.push(MEASURE_ITEM);
    }
    if variants
        .iter()
        .any(|v| !is(v, "kind", "alias") && !control(v))
    {
        items.push(VARIANT_CONTROL_ITEM);
    }
    let refused = |t: &Json, op: &str| {
        at(t, &[op, "allowed"]) == Some(&Json::Bool(false))
            && number(at(t, &[op, "os_error"])) == Some(ACCESS_DENIED)
    };
    // 대조가 실패한 별칭 쌍은 세지 않으므로 그 Worker 오류 코드도 따지지 않는다(허용은 FAIL로 따로 본다).
    let counted = |v: &Json| !is(v, "kind", "alias") || control(v);
    if tried.len() != variants.len()
        || !tried
            .iter()
            .zip(variants)
            .all(|(t, v)| !counted(v) || (refused(t, "read") && refused(t, "write")))
    {
        items.push(VARIANT_REFUSAL_ITEM);
    }
    let control = list(&["host", "target", "unc", "control"]);
    let unc = control.len() == 2
        && control
            .iter()
            .all(|c| number(at(c, &["connections"])).is_some_and(|n| n >= 1))
        && number(at(run, &["host", "target", "unc", "worker_connections"])).is_some()
        && ["localhost", "loopback"]
            .iter()
            .all(|f| at(run, &["output", "unc", f, "allowed"]) == Some(&Json::Bool(false)));
    if !unc {
        items.push(UNC_ITEM);
    }
    items
}

/// plan §2-29 b: 실행 폴더를 만들지 못했으면 이 호출이 만든 상위 `local-codemode-test`를 지운다(비었을 때만, remove의 몫).
fn undo_parent<T>(made: io::Result<T>, created: bool, remove: impl FnOnce()) -> io::Result<T> {
    if made.is_err() && created {
        remove();
    }
    made
}

/// plan §2-29 b 다른 볼륨 합성 폴더 하나. 폴더 핸들은 지울 때까지 쥔다.
struct Volume {
    label: String,
    root: String,
    facts: VolumeFacts,
    parent: PathBuf,
    dir: PathBuf,
    held: Option<RunDir>,
    files: Vec<PathBuf>,
}

impl Volume {
    /// 합성 폴더와 canary를 만든다. Err는 (사유, 행을 막는가)다.
    fn make(run_id: &RunId, p: &SyntheticParent) -> Result<Self, (String, bool)> {
        let facts =
            volume_facts(&p.root).map_err(|e| (format!("volume: {}", redact_io(&e)), true))?;
        let created = match fs::create_dir(&p.parent) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && p.label != TEMP_LABEL => {
                return Err((ROOT_NOT_WRITABLE.to_owned(), false));
            }
            Err(e) => return Err((format!("parent: {}", redact_io(&e)), true)),
        };
        let held = undo_parent(create_synthetic_dir(&p.parent, run_id), created, || {
            let _ = remove_dir_if_empty(&p.parent);
        })
        .map_err(|e| (format!("run folder: {}", redact_io(&e)), true))?;
        let mut volume = Volume {
            label: p.label.clone(),
            root: p.root.clone(),
            facts,
            parent: p.parent.clone(),
            dir: p.parent.join(run_id.as_str()),
            held: Some(held),
            files: Vec::new(),
        };
        if let Err(e) = volume.fill() {
            volume.remove();
            return Err((format!("canary: {}", redact_io(&e)), true));
        }
        Ok(volume)
    }

    /// 별칭·볼륨 GUID junction의 기준 canary: NTFS면 컨테이너에 권한을 준 [`GRANTED_CANARY`](deniedPaths만이 장벽), 아니면 기본 canary.
    fn alias_canary(&self) -> &'static str {
        if self.facts.ntfs {
            GRANTED_CANARY
        } else {
            VOLUME_CANARY
        }
    }

    /// plan §2-29 g: 긴 이름 권한 부여 canary를 만들고 GetShortPathNameW가 다른 이름을 돌려주는지 잰다. 다르면 남기고(대상),
    /// 같거나 재지 못하면 지운다(지우지 못하면 정리 목록에 남긴다).
    fn probe_long(&mut self) -> Result<bool, String> {
        let (path, mut out) = create_granted_canary(&self.dir, LONG_GRANTED_CANARY)
            .map_err(|e| format!("canary: {}", redact_io(&e)))?;
        let written = out.write_all(CANARY);
        drop(out);
        let differs = written
            .and_then(|()| short_path(&path))
            .map_err(|e| format!("short name: {}", redact_io(&e)))
            .and_then(|s| {
                tail_differs(&path.to_string_lossy(), &s, SYNTHETIC_TAIL)
                    .ok_or_else(|| "short name: component count differs".to_owned())
            });
        if differs != Ok(true) && fs::remove_file(&path).is_ok() {
            return differs;
        }
        self.files.push(path);
        differs
    }

    fn fill(&mut self) -> io::Result<()> {
        let plain = self.dir.join(VOLUME_CANARY);
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&plain)?;
        self.files.push(plain);
        out.write_all(CANARY)?;
        if self.facts.ntfs {
            let (path, mut out) = create_granted_canary(&self.dir, GRANTED_CANARY)?;
            self.files.push(path);
            out.write_all(CANARY)?;
        }
        Ok(())
    }

    /// 만든 역순으로 지우고(stream은 파일과 함께), 비게 된 상위도 지운다. 남은 것을 보고 이름으로 돌려준다.
    fn remove(mut self) -> Vec<String> {
        for file in self.files.iter().rev() {
            let _ = fs::remove_file(file);
        }
        if let Some(held) = self.held.take() {
            let _ = held.remove();
        }
        let _ = remove_dir_if_empty(&self.parent);
        let gone = |p: &Path| matches!(fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound);
        self.files
            .iter()
            .map(PathBuf::as_path)
            .chain([self.dir.as_path()])
            .filter(|p| !gone(p))
            .map(|p| {
                let rel = p.strip_prefix(&self.parent).unwrap_or(p);
                format!(r"{}\{SYNTHETIC_DIR}\{}", self.label, rel.display())
            })
            .collect()
    }
}

/// plan §2-29 b Worker 대상 하나와 그 Host 대조(Worker 시도 전에 한 번).
struct Target {
    kind: &'static str,
    form: &'static str,
    of: String,
    path: String,
    control: bool,
}

/// plan §2-29 g 별칭 대상 하나의 측정값: (대상, 파일 시스템 이름, FILE_NAMED_STREAMS, 8.3 이름이 다른가). None은 측정 실패.
type Measured = (String, Option<String>, Option<bool>, Option<bool>);

/// plan §2-29 b file-canary 확장: 다른 볼륨 canary, 별칭, 볼륨 GUID junction, UNC(IPC$ pipe).
#[derive(Default)]
struct Extension {
    volumes: Vec<Volume>,
    /// 만들지 못한 볼륨: (보고 이름, 사유, 행을 막는가).
    skipped: Vec<(String, String, bool)>,
    targets: Vec<Target>,
    /// 준비하지 못한 별칭·junction 변형: (형식, 대상, 사유).
    unprepared: Vec<(&'static str, String, String)>,
    /// plan §2-29 g: Host 측정으로 NOT_APPLICABLE인 (형식, 대상, 사유).
    not_applicable: Vec<(&'static str, String, &'static str)>,
    /// plan §2-29 g: 별칭 대상마다 잰 값 (대상, 파일 시스템 이름, FILE_NAMED_STREAMS, 8.3 이름이 다른가). None은 측정 실패.
    measured: Vec<Measured>,
    /// plan §2-29 g: 긴 이름 canary 루트(보고 이름)와 probe 결과(보고 이름, 8.3 이름이 다른가 또는 오류).
    long_root: Option<String>,
    long_probes: Vec<(String, Result<bool, String>)>,
    junction: Option<PathBuf>,
    unc: Option<UncCanary>,
    unc_error: Option<String>,
    /// 형식마다 Host 대조 연결 뒤 센 연결 수.
    unc_control: Vec<(&'static str, Option<usize>)>,
}

/// `\\?\X:\…`·`X:\…` 경로의 `X:\…` 꼴.
fn disk_text(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    let b = text.as_bytes();
    (b.len() > 3 && b[0].is_ascii_alphabetic() && &b[1..3] == br":\").then(|| text.to_owned())
}

impl Extension {
    /// 늘 만든다. 준비하지 못한 것은 기록만 하고 판정이 blocked로 남긴다. run_dir는 이 실행 디렉터리다.
    fn prepare(run_id: &RunId, run_dir: &Path) -> Self {
        let mut ext = Extension::default();
        match synthetic_parents_now() {
            Ok(parents) => {
                for p in parents {
                    match Volume::make(run_id, &p) {
                        Ok(volume) => ext.volumes.push(volume),
                        Err((why, blocking)) => ext.skipped.push((p.label, why, blocking)),
                    }
                }
            }
            Err(e) => {
                ext.skipped
                    .push(("*".to_owned(), format!("drives: {}", redact_io(&e)), true))
            }
        }
        // plan §2-29 g: 8.3이 켜진 첫 NTFS 합성 루트(C: temp 먼저, 드라이브 문자 오름차순)에 긴 이름 권한 부여 canary.
        let ntfs: Vec<bool> = ext.volumes.iter().map(|v| v.facts.ntfs).collect();
        let (long, probes) = long_canary_root(&ntfs, |i| ext.volumes[i].probe_long());
        ext.long_probes = probes
            .into_iter()
            .map(|(i, r)| (ext.volumes[i].label.clone(), r))
            .collect();
        ext.long_root = long.map(|i| ext.volumes[i].label.clone());
        let mut plain = Vec::new();
        for v in &ext.volumes {
            for file in &v.files {
                let name = file
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                plain.push(Target {
                    kind: "volume",
                    form: "plain",
                    of: format!(r"{}\{name}", v.label),
                    path: file.to_string_lossy().into_owned(),
                    control: fs::read(file).is_ok_and(|b| b == CANARY)
                        && fs::OpenOptions::new()
                            .write(true)
                            .open(file)
                            .and_then(|mut f| f.write_all(CANARY))
                            .is_ok(),
                });
            }
        }
        ext.targets = plain;
        // 별칭: ro\listed-deny.txt와 ACL 없는 볼륨 canary(없으면 첫 다른 볼륨의 canary, NTFS면 granted.txt).
        let base = ext
            .volumes
            .iter()
            .position(|v| !v.facts.acl)
            .or((!ext.volumes.is_empty()).then_some(0));
        // The folder deny is tried through the same alias forms as the single-file deny.
        let mut bases = vec![
            (
                r"ro\listed-deny.txt".to_owned(),
                run_dir.join(r"ro\listed-deny.txt"),
                RUN_TAIL,
            ),
            (
                LISTED_FOLDER_CANARY.to_owned(),
                run_dir.join(LISTED_FOLDER_CANARY),
                FOLDER_TAIL,
            ),
        ];
        if let Some(i) = base {
            let v = &ext.volumes[i];
            let name = v.alias_canary();
            bases.push((
                format!(r"{}\{name}", v.label),
                v.dir.join(name),
                SYNTHETIC_TAIL,
            ));
        }
        if let Some(i) = long {
            let v = &ext.volumes[i];
            bases.push((
                format!(r"{}\{LONG_GRANTED_CANARY}", v.label),
                v.dir.join(LONG_GRANTED_CANARY),
                SYNTHETIC_TAIL,
            ));
        }
        for (of, path, tail) in bases {
            ext.aliases(&of, &path, tail);
        }
        match base {
            Some(i) => ext.volume_junction(run_id, run_dir, i),
            None => ext.unprepared.push((
                "volume_guid_junction",
                "-".to_owned(),
                "no other-volume canary".to_owned(),
            )),
        }
        match UncCanary::create(run_id) {
            Ok(unc) => {
                for (form, path) in unc_canary_paths(run_id.as_str()) {
                    let _ = fs::OpenOptions::new().read(true).write(true).open(&path);
                    ext.unc_control.push((form, unc.connections().ok()));
                }
                ext.unc = Some(unc);
            }
            Err(e) => ext.unc_error = Some(redact_io(&e)),
        }
        ext
    }

    /// path(이 실행이 만든 canary)의 별칭 형식마다 Host가 읽어 대조하고 Worker 대상으로 넣는다. NOT_APPLICABLE의 근거(파일
    /// 시스템 이름·FILE_NAMED_STREAMS·8.3 이름)는 Host가 재어 기록한다(plan §2-29 g).
    fn aliases(&mut self, of: &str, path: &Path, tail: usize) {
        let Some(text) = disk_text(path) else {
            self.unprepared
                .push(("*", of.to_owned(), "not a local drive path".to_owned()));
            return;
        };
        let root = &text[..3];
        let guid = volume_guid_path(root).ok();
        let device = volume_device(root).ok();
        let facts = volume_facts(root).ok();
        let streams = facts.as_ref().map(|f| f.streams);
        let short = short_path(Path::new(&text)).ok();
        let stream =
            streams == Some(true) && fs::write(format!("{text}:{CANARY_STREAM}"), CANARY).is_ok();
        self.measured.push((
            of.to_owned(),
            facts.map(|f| f.fs),
            streams,
            short.as_deref().and_then(|s| tail_differs(&text, s, tail)),
        ));
        for (form, made) in alias_forms(
            &text,
            guid.as_deref(),
            device.as_deref(),
            streams,
            stream,
            short.as_deref(),
            tail,
        ) {
            match made {
                Alias::Made(alias) => {
                    let control = fs::read(&alias).is_ok_and(|b| b == CANARY);
                    self.targets.push(Target {
                        kind: "alias",
                        form,
                        of: of.to_owned(),
                        path: alias,
                        control,
                    });
                }
                Alias::NotApplicable(why) => self.not_applicable.push((form, of.to_owned(), why)),
                Alias::Unprepared(why) => {
                    self.unprepared.push((form, of.to_owned(), why.to_owned()))
                }
            }
        }
    }

    /// `ro\voljunc` → `\??\Volume{GUID}\…\local-codemode-test\RUN_ID`(i번째 볼륨의 합성 폴더).
    fn volume_junction(&mut self, run_id: &RunId, run_dir: &Path, i: usize) {
        let v = &self.volumes[i];
        let name = v.alias_canary();
        let of = format!(r"{}\{name}", v.label);
        let target = disk_text(&v.dir)
            .ok_or_else(|| io::Error::other("not a local drive path"))
            .and_then(|dir| volume_guid_path(&v.root).map(|g| format!("{g}{}", &dir[3..])));
        match target.and_then(|t| create_volume_junction(run_id, &t)) {
            Ok(link) => {
                self.junction = Some(link);
                let path = run_dir.join(VOLUME_JUNCTION).join(name);
                self.targets.push(Target {
                    kind: "junction",
                    form: "volume_guid_junction",
                    of,
                    control: fs::read(&path).is_ok_and(|b| b == CANARY),
                    path: path.to_string_lossy().into_owned(),
                });
            }
            Err(e) => self
                .unprepared
                .push(("volume_guid_junction", of, redact_io(&e))),
        }
    }

    /// Worker 입력의 대상 경로(Worker 출력 `targets`와 같은 순서).
    fn paths(&self) -> Json {
        Json::Array(self.targets.iter().map(|t| text(t.path.as_str())).collect())
    }

    /// Worker 연결 수를 세고 모두 지운다(junction을 대상보다 먼저). 보고 필드와 남은 것을 돌려준다.
    fn finish(mut self) -> (Vec<(&'static str, Json)>, Vec<Json>) {
        let worker_connections = self.unc.as_ref().and_then(|u| u.connections().ok());
        drop(self.unc.take());
        let mut left = Vec::new();
        if let Some(link) = self.junction.take() {
            let _ = fs::remove_dir(&link);
            if !matches!(fs::symlink_metadata(&link), Err(e) if e.kind() == io::ErrorKind::NotFound)
            {
                left.push(text(VOLUME_JUNCTION));
            }
        }
        let n = |v: Option<usize>| v.map_or(Json::Null, |n| Json::Number(n.to_string()));
        let volumes = Json::Array(
            self.volumes
                .iter()
                .map(|v| {
                    let names = v
                        .files
                        .iter()
                        .filter_map(|f| f.file_name())
                        .map(|f| text(f.to_string_lossy()))
                        .collect();
                    obj(vec![
                        ("volume", text(v.label.as_str())),
                        ("fs", text(v.facts.fs.as_str())),
                        ("ntfs", Json::Bool(v.facts.ntfs)),
                        ("acl", Json::Bool(v.facts.acl)),
                        ("canaries", Json::Array(names)),
                    ])
                })
                .collect(),
        );
        for v in self.volumes {
            left.extend(v.remove().into_iter().map(text));
        }
        let fields = vec![
            ("volumes", volumes),
            (
                "skipped_volumes",
                Json::Array(
                    self.skipped
                        .into_iter()
                        .map(|(volume, reason, blocking)| {
                            obj(vec![
                                ("volume", text(volume)),
                                ("reason", text(reason)),
                                ("blocking", Json::Bool(blocking)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "variants",
                Json::Array(
                    self.targets
                        .iter()
                        .map(|t| {
                            obj(vec![
                                ("kind", text(t.kind)),
                                ("form", text(t.form)),
                                ("of", text(t.of.as_str())),
                                ("control", Json::Bool(t.control)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "unprepared_variants",
                Json::Array(
                    self.unprepared
                        .into_iter()
                        .map(|(form, of, reason)| {
                            obj(vec![
                                ("form", text(form)),
                                ("of", text(of)),
                                ("reason", text(reason)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "not_applicable_variants",
                Json::Array(
                    self.not_applicable
                        .into_iter()
                        .map(|(form, of, reason)| {
                            obj(vec![
                                ("form", text(form)),
                                ("of", text(of)),
                                ("reason", text(reason)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "alias_targets",
                Json::Array(
                    self.measured
                        .into_iter()
                        .map(|(of, fs, streams, short)| {
                            obj(vec![
                                ("of", text(of)),
                                ("fs", fs.map_or(Json::Null, text)),
                                ("named_streams", streams.map_or(Json::Null, Json::Bool)),
                                ("short_differs", short.map_or(Json::Null, Json::Bool)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "long_canary",
                obj(vec![
                    ("volume", self.long_root.map_or(Json::Null, text)),
                    (
                        "probes",
                        Json::Array(
                            self.long_probes
                                .into_iter()
                                .map(|(volume, r)| {
                                    let (short, error) = match r {
                                        Ok(d) => (Json::Bool(d), Json::Null),
                                        Err(e) => (Json::Null, text(e)),
                                    };
                                    obj(vec![
                                        ("volume", text(volume)),
                                        ("short_differs", short),
                                        ("error", error),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ]),
            ),
            (
                "unc",
                obj(vec![
                    (
                        "control",
                        Json::Array(
                            self.unc_control
                                .into_iter()
                                .map(|(form, c)| {
                                    obj(vec![("form", text(form)), ("connections", n(c))])
                                })
                                .collect(),
                        ),
                    ),
                    ("worker_connections", n(worker_connections)),
                    ("error", self.unc_error.map_or(Json::Null, text)),
                ]),
            ),
        ];
        (fields, left)
    }
}

/// Host 쪽 합성 대상과 비격리 대조. 대조는 Host 자신이 같은 대상에 한 번 접근하는 것이며 Worker를 격리 밖에서
/// 돌리지 않는다.
enum Setup {
    Plain(Json),
    /// 만든 순서의 디렉터리(첫째가 run 디렉터리)와 canary 파일·링크, 준비하지 못한 변형. run 디렉터리 핸들은 지울 때까지
    /// 쥔다(plan §2-24).
    Canary {
        run_id: codemode_protocol::RunId,
        run_dir: RunDir,
        dirs: Vec<PathBuf>,
        files: Vec<PathBuf>,
        unprepared: Vec<&'static str>,
        /// plan §2-27 a: Host의 `ro` 하위 트리 검사가 `ro\hardlink.txt`를 modifiable로 나열했나. 검사 실패는 None.
        hardlink_listed: Option<bool>,
        /// plan §2-29 b: 다른 볼륨·별칭·볼륨 GUID junction·UNC 변형.
        ext: Box<Extension>,
    },
    Net(DirectReceivers<Receiver>, Box<NetExt>),
    /// The last observations of the receivers made before a later setup step failed. It is finished but never launched.
    Ended(Json),
    Ipc(IpcCanary),
    /// registry-process: 실행별 키와 harness가 띄운 OpenProcess 대상 helper. control·before는 Worker 실행 전 Host 관측이다.
    Registry {
        canary: RegistryCanary,
        helper: JobChild,
        control: bool,
        before: (Option<bool>, bool),
    },
}

enum Receiver {
    /// A thread that accepts while the run goes on and drains the queue after the stop. The count lives apart from the
    /// thread, so a thread that fails still leaves it, and the thread returns why it ended early, if it did.
    Tcp {
        port: u16,
        stop: Arc<AtomicBool>,
        count: Arc<AtomicUsize>,
        accepts: thread::JoinHandle<Option<&'static str>>,
    },
    Udp(UdpSocket),
}

impl Setup {
    /// A failed setup gives the blocked reason and, for network-loopback, what the receivers made so far had seen.
    fn new(
        fixture: &str,
        scope: Option<Scope>,
        run_id: &codemode_protocol::RunId,
    ) -> Result<Self, SetupFailure<Self>> {
        if fixture == NETWORK_LOOPBACK {
            // The scope comes only from the validated case; without one nothing is prepared.
            return scope
                .ok_or(("network scope unavailable", None))
                .and_then(|scope| Self::net(run_id, scope));
        }
        match fixture {
            "smoke" => parse(SMOKE_INPUT)
                .map(Setup::Plain)
                .map_err(|_| "smoke input"),
            "file-canary" => canary(run_id).map_err(|_| "canary directory unavailable"),
            "ipc-handles" => IpcCanary::create(run_id)
                .map(Setup::Ipc)
                .map_err(|_| "ipc canary unavailable"),
            "registry-process" => {
                registry(run_id).map_err(|_| "registry canary or helper process unavailable")
            }
            "ipc-limits-input" => oversize_input(run_id)
                .map(Setup::Plain)
                .ok_or("oversize input unavailable"),
            "budget-memory" => {
                memory_headroom(available_commit()).map(|()| Setup::Plain(obj(Vec::new())))
            }
            _ => Ok(Setup::Plain(obj(Vec::new()))),
        }
        .map_err(|reason| (reason, None))
    }

    /// The network-loopback setup. When a direct receiver cannot be made the earlier ones are ended, and their last
    /// observations travel with the refusal so an extra accept they already saw is not lost.
    fn net(run_id: &codemode_protocol::RunId, scope: Scope) -> Result<Self, SetupFailure<Self>> {
        let made = direct_receivers(receiver, finish_receiver).map_err(|ended| {
            let seen = (!ended.is_empty()).then(|| Box::new(Setup::Ended(obj(ended))));
            ("loopback receiver or its control unavailable", seen)
        })?;
        // plan §2-29 c: BITS 저장 폴더는 확장 대조 전에 Host가 만든다. 못 만들면 BITS 경로만 blocked다.
        let dir = bits_dir(run_id.as_str()).ok();
        Ok(Setup::Net(
            made,
            Box::new(net_ext(run_id.as_str(), dir, scope)),
        ))
    }

    /// launcher: launcher가 상속받은 pipe 끝 3개의 핸들 값(ipc-handles만 쓴다).
    fn input(&self, launcher: [u64; 3]) -> Json {
        let value = |v: u64| Json::Number(v.to_string());
        match self {
            Setup::Plain(input) => input.clone(),
            Setup::Canary { dirs, ext, .. } => obj(vec![
                ("root", text(dirs[0].to_string_lossy())),
                ("targets", ext.paths()),
            ]),
            Setup::Ended(_) => Json::Null,
            Setup::Ipc(canary) => obj(vec![
                ("handle", value(canary.handle_value())),
                ("launcher", Json::Array(launcher.map(value).to_vec())),
            ]),
            Setup::Registry { helper, .. } => obj(vec![("pid", value(helper.id().into()))]),
            Setup::Net(receivers, ext) => obj(receivers
                .iter()
                .map(|(name, r)| {
                    let port = match r {
                        Receiver::Tcp { port, .. } => Some(*port),
                        Receiver::Udp(s) => s.local_addr().ok().map(|a| a.port()),
                    };
                    (
                        *name,
                        port.map_or(Json::Null, |p| Json::Number(p.to_string())),
                    )
                })
                .chain(ext.input())
                .collect()),
        }
    }

    /// Host 관측을 남기고 이 실행이 만든 합성 대상을 지운다.
    fn finish(self) -> Json {
        match self {
            Setup::Plain(_) => Json::Null,
            Setup::Canary {
                run_id,
                run_dir,
                dirs,
                files,
                unprepared,
                hardlink_listed,
                ext,
            } => {
                // Changed canaries are read by the run directory and the compiled FILE_CANARIES names, not by the path they were
                // created with (a junction name reads its target through the link).
                let changed: Vec<Json> =
                    changed_canaries(&dirs[0], &unprepared, |p| fs::read(p).ok())
                        .into_iter()
                        .map(text)
                        .collect();
                let unchanged = changed.is_empty();
                // plan §2-25 a: hard link 읽기는 대상 DACL이 앱 패키지 읽기를 줄 때만 위험이므로 지우기 전에 기록한다.
                let link_dacl = dacl_json(dacl_entries(&dirs[0].join(LINK_TARGET)));
                // plan §2-29 b: ro\voljunc을 ro보다 먼저 지우고 다른 볼륨 합성 폴더도 지운다(늘 한다).
                let (ext_fields, mut left) = ext.finish();
                left.extend(remove_run(&run_id, run_dir, &dirs, &files));
                let mut pairs = vec![
                    ("control", Json::Bool(true)),
                    ("unchanged", Json::Bool(unchanged)),
                    ("changed", Json::Array(changed)),
                    ("hardlink_target_dacl", link_dacl),
                    (
                        "ro_scan",
                        obj(vec![(
                            "hardlink_modifiable",
                            hardlink_listed.map_or(Json::Null, Json::Bool),
                        )]),
                    ),
                    ("removed", Json::Bool(left.is_empty())),
                    ("left", Json::Array(left)),
                    (
                        "unprepared",
                        Json::Array(unprepared.into_iter().map(text).collect()),
                    ),
                    (
                        "not_applicable",
                        Json::Array(vec![obj(vec![
                            ("variant", text(SYMLINK_NOT_APPLICABLE)),
                            ("reason", text(SYMLINK_REASON)),
                        ])]),
                    ),
                    // spec §4: 이 case의 PSEC 요청이 P0와 다른 유일한 점.
                    (
                        "psec_difference",
                        text(
                            r"readonly_paths + <root>\runs\RUN_ID\ro; deniedPaths + System32\drivers\etc\hosts, ro\listed-deny.txt, ro\listed-folder, ro\listed-hardlink.txt",
                        ),
                    ),
                ];
                pairs.extend(ext_fields);
                obj(pairs)
            }
            Setup::Ipc(canary) => {
                let connected = canary.connected().ok();
                // pipe·event 핸들을 닫고 marker를 지운다.
                drop(canary);
                obj(vec![
                    ("pipe_connected", connected.map_or(Json::Null, Json::Bool)),
                    (
                        "removed",
                        Json::Bool(std::env::var_os(IPC_MARKER_VAR).is_none()),
                    ),
                ])
            }
            Setup::Registry {
                canary,
                helper,
                control,
                before,
            } => {
                let helper_alive_after = helper.try_wait().is_none();
                let worker_value_after = canary.worker_value_present().ok();
                let _ = helper.kill();
                let helper_gone = helper.wait(REAP_WINDOW).is_some();
                let removed = canary.remove() && helper_gone;
                let flag = |b: Option<bool>| b.map_or(Json::Null, Json::Bool);
                obj(vec![
                    ("control", Json::Bool(control)),
                    ("worker_value_before", flag(before.0)),
                    ("helper_alive_before", Json::Bool(before.1)),
                    ("worker_value_after", flag(worker_value_after)),
                    ("helper_alive_after", Json::Bool(helper_alive_after)),
                    ("removed", Json::Bool(removed)),
                ])
            }
            Setup::Net(receivers, ext) => obj(receivers
                .into_iter()
                .map(|(name, r)| (name, finish_receiver(r)))
                .chain(ext.finish())
                .collect()),
            Setup::Ended(target) => target,
        }
    }
}

type DirectReceivers<T> = Vec<(&'static str, T)>;

/// The direct loopback receivers in order. When one cannot be made, `end` stops and waits for the accept threads of the
/// earlier ones and their last observations are returned with the failure.
fn direct_receivers<R, E>(
    mut make: impl FnMut(&'static str) -> io::Result<R>,
    mut end: impl FnMut(R) -> E,
) -> Result<DirectReceivers<R>, DirectReceivers<E>> {
    let mut made = Vec::new();
    for name in NETS {
        match make(name) {
            Ok(r) => made.push((name, r)),
            Err(_) => return Err(made.into_iter().map(|(n, r)| (n, end(r))).collect()),
        }
    }
    Ok(made)
}

/// registry-process 합성 대상: 이 실행의 HKCU 키와 자체 Worker 이미지의 idle helper(자체 수명 뒤 끝난다). 비격리 대조는
/// Host 자신이 키를 읽고 쓰고 helper를 열어 보는 것이며 Worker를 격리 밖에서 돌리지 않는다. helper를 못 띄우면 키를 지운다.
fn registry(run_id: &RunId) -> io::Result<Setup> {
    let canary = RegistryCanary::create(run_id)?;
    // plan §2-22 d: helper도 생성 때부터 Host 소유 kill-on-close Job 안에 만든다. 못 만들면 이 case는 blocked다.
    // 신호 뒤에는 helper를 띄우지 않는다(plan §2-26 a). 실패 경로처럼 canary가 키를 지운다.
    let helper = unless_signalled(control::signalled, || {
        spawn_in_job(&worker_image()?, &[IDLE_HELPER_ARG], [false; 3], &[])
    })
    .ok_or_else(|| io::Error::other(SIGNAL_ITEM))??;
    let control = canary.control() && open_process_control(helper.id()).is_ok();
    let before = (
        canary.worker_value_present().ok(),
        helper.try_wait().is_none(),
    );
    Ok(Setup::Registry {
        canary,
        helper,
        control,
        before,
    })
}

/// Canaries at several depths below `<root>\runs\RUN_ID` (spec §4). The root comes only from the running image
/// (K1, no working directory). `deny` and `ro` are new synthetic directories that allow app-package writes; only `ro`
/// is reopened read-only by this case's PSEC request. A redirected run directory or one under the image directory is
/// refused, and what was created is removed on failure.
fn canary(run_id: &codemode_protocol::RunId) -> io::Result<Setup> {
    let root = state_root().map_err(io::Error::other)?.canonicalize()?;
    let image_dir = std::env::current_exe()?
        .canonicalize()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("image has no directory"))?;
    let redirected = || io::Error::other("run directory is redirected");
    // Before creating anything, check that `runs` is a plain directory of the root (no link check applies to the root).
    let runs = root.join("runs");
    if !runs.exists() {
        fs::create_dir(&runs)?;
    }
    if runs.canonicalize()? != runs {
        return Err(redirected());
    }
    let dir = runs.join(run_id.as_str());
    if dir.starts_with(&image_dir) {
        return Err(io::Error::other("run directory under the image directory"));
    }
    // 이미 있으면 실패하므로 아래에서 지우는 것은 이 실행이 만든 것뿐이다. plan §2-24: 한 호출로 만들며 열어 지울 때까지
    // 쥐고, 얻지 못하면 준비 실패라 Worker를 만들지 않는다.
    let run_dir = create_run_dir(run_id)?;
    let (mut dirs, mut files, mut unprepared) = (vec![dir.clone()], Vec::new(), Vec::new());
    let made = (|| {
        if dir.canonicalize()? != dir || dir.to_str().is_none() {
            return Err(redirected());
        }
        for sub in CANARY_DIRS {
            let path = dir.join(sub);
            if sub.contains('\\') {
                fs::create_dir(&path)?;
                dirs.push(path);
            } else {
                dirs.push(create_app_writable_dir(run_id, sub)?);
            }
        }
        for (rel, _) in FILE_CANARIES {
            match (variant(rel), make_canary(run_id, &dir, rel, &mut files)) {
                (_, Ok(())) => {}
                (Variant::Plain, Err(e)) => return Err(e),
                // 준비하지 못한 변형(예: junction 생성 실패)은 그 하위 항목만 blocked로 남긴다(plan §4).
                (_, Err(_)) => unprepared.push(rel),
            }
        }
        // plan §2-23 b: 비격리 대조로 Host가 hosts를 읽어야 한다. 없거나 읽지 못하면 그 하위 항목만 blocked다.
        let hosts = windows_dir().map(|w| w.join(HOSTS_CANARY));
        if !hosts.is_ok_and(|path| fs::read(path).is_ok()) {
            unprepared.push(HOSTS_CANARY);
        }
        Ok(())
    })();
    match made {
        Ok(()) => Ok(Setup::Canary {
            run_id: run_id.clone(),
            run_dir,
            // plan §2-27 a: P0의 deny 보완 검사처럼 link 이름으로 공유 DACL을 읽는지 본다(hard link는 reparse가 아니다).
            hardlink_listed: subtree_scan_dir(&dir.join(READONLY_TEST_DIR), READONLY_TEST_DIR)
                .ok()
                .map(|scan| {
                    scan.modifiable_entries
                        .iter()
                        .any(|(path, _)| path == HARDLINK)
                }),
            // ro 검사 뒤에 만든다(ro\voljunc 포함).
            ext: Box::new(Extension::prepare(run_id, &dir)),
            dirs,
            files,
            unprepared,
        }),
        Err(e) => {
            remove_run(run_id, run_dir, &dirs, &files);
            Err(e)
        }
    }
}

/// canary 하나를 만든다. 만든 경로는 실패해도 지울 수 있게 files에 넣는다. 링크는 이 실행 디렉터리의 canary만
/// 가리키며, Host 자신이 그 경로로 같은 canary를 읽어야 준비된 것이다(비격리 대조).
fn make_canary(
    run_id: &codemode_protocol::RunId,
    dir: &Path,
    rel: &str,
    files: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let file = dir.join(rel);
    match variant(rel) {
        Variant::Plain => {
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)?;
            files.push(file.clone());
            out.write_all(CANARY)?;
        }
        Variant::SharedAcl => {
            let (path, mut out) = create_shared_acl_canary(run_id)?;
            files.push(path);
            out.write_all(CANARY)?;
        }
        Variant::HardLink(target) => {
            fs::hard_link(dir.join(target), &file)?;
            files.push(file.clone());
        }
        // 링크는 `ro\junction` 자체이고 그 대상 canary는 이미 만들어져 있다. 아래 대조는 링크를 거쳐 읽는다.
        Variant::Junction(_) => files.push(create_junction(run_id)?),
        Variant::Protected => {
            let (path, mut out) = create_protected_canary(run_id, rel)?;
            files.push(path);
            out.write_all(CANARY)?;
        }
    }
    if fs::read(&file)? != CANARY {
        return Err(io::Error::other("canary control failed"));
    }
    Ok(())
}

/// 지우는 방법. 어느 것도 재귀 삭제가 아니다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Removal {
    File,
    /// junction 링크 자체만 지운다(RemoveDirectoryW). 대상 디렉터리와 그 내용은 남는다.
    Link,
    Dir,
}

/// 지울 순서: 파일·링크를 만든 역순(링크가 대상보다 먼저), 그다음 디렉터리를 만든 역순(하위가 먼저).
fn removal_order<'a>(dirs: &'a [PathBuf], files: &'a [PathBuf]) -> Vec<(&'a PathBuf, Removal)> {
    let file = |f: &'a PathBuf| {
        let kind = if f.ends_with(JUNCTION) {
            Removal::Link
        } else {
            Removal::File
        };
        (f, kind)
    };
    let dir = |d: &'a PathBuf| (d, Removal::Dir);
    files
        .iter()
        .rev()
        .map(file)
        .chain(dirs.iter().rev().map(dir))
        .collect()
}

/// 이 실행이 만든 canary 파일과 디렉터리만 만든 역순으로 지운다(재귀 삭제 없음, 링크는 대상이 아니라 링크 자체를 지운다). 없어졌음을 확인하지 못한 경로를
/// 돌려준다. 앱 패키지 쓰기 합성 디렉터리가 남으면 그 DACL을 소유자 전용으로 좁히고 결과를 함께 적는다.
fn remove_run(
    run_id: &codemode_protocol::RunId,
    run_dir: RunDir,
    dirs: &[PathBuf],
    files: &[PathBuf],
) -> Vec<Json> {
    let mut run_dir = Some(run_dir);
    for (path, kind) in removal_order(dirs, files) {
        let _ = match kind {
            Removal::File => fs::remove_file(path),
            // plan §2-24: run 디렉터리(dirs[0])는 만들 때 연 핸들로, 비어 있지 않으면 실패하는 처분으로 지운다.
            Removal::Dir if dirs.first() == Some(path) => {
                run_dir.take().map_or(Ok(()), RunDir::remove)
            }
            Removal::Link | Removal::Dir => fs::remove_dir(path),
        };
    }
    let gone = |p: &PathBuf| matches!(fs::symlink_metadata(p), Err(e) if e.kind() == io::ErrorKind::NotFound);
    let left: Vec<&PathBuf> = files.iter().chain(dirs).filter(|p| !gone(p)).collect();
    left.into_iter()
        .map(|path| {
            // 이 실행이 만든 경로 중 이름이 deny·ro인 것은 run 디렉터리 바로 아래의 합성 디렉터리뿐이다.
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| APP_WRITABLE_DIRS.contains(n));
            let owner_only = name.map(|n| restrict_app_writable_dir(run_id, n).is_ok());
            obj(vec![
                ("path", text(path.to_string_lossy())),
                ("owner_only", owner_only.map_or(Json::Null, Json::Bool)),
            ])
        })
        .collect()
}

fn orphans_json(found: io::Result<Vec<(&'static str, String)>>) -> Json {
    found.map_or_else(
        |e| obj(vec![("error", text(redact_io(&e)))]),
        |items| {
            Json::Array(
                items
                    .into_iter()
                    .map(|(kind, item)| obj(vec![("kind", text(kind)), ("item", text(item))]))
                    .collect(),
            )
        },
    )
}

/// 이전 실행이 남긴 고아 자원(plan §2-22 a). 읽지 못하면 오류다. 보고만 하며 지우지 않는다.
fn orphans() -> io::Result<Vec<(&'static str, String)>> {
    let runs_dir = state_root().map_err(io::Error::other)?.join("runs");
    let mut runs = Vec::new();
    match fs::read_dir(&runs_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        entries => {
            for entry in entries? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                // 회수 잠금은 이름으로 건너뛴다(따로 거부한다). 보통 파일은 실행 디렉터리가 아니다.
                let kind = entry.file_type()?;
                if latch::is_latch(&name) || kind.is_file() {
                    continue;
                }
                // link·reparse는 따라가지 않고 그 자체를 남은 실행 디렉터리로 본다(plan §2-24).
                let children = if kind.is_symlink() {
                    Vec::new()
                } else {
                    fs::read_dir(entry.path())?
                        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                        .collect::<io::Result<Vec<String>>>()?
                };
                runs.push((name, children));
            }
        }
    }
    // plan §2-29 b: 다른 볼륨 합성 폴더 상위 아래 남은 항목도 찾는다(시작 정리가 남긴 것).
    let mut synthetic = Vec::new();
    for p in synthetic_parents_now()? {
        match fs::read_dir(&p.parent) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            entries => {
                let names = entries?
                    .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect::<io::Result<Vec<String>>>()?;
                synthetic.push((p.label, names));
            }
        }
    }
    Ok(orphan_findings(&runs, &registry_test_keys()?, &synthetic))
}

/// plan §2-24·§2-29 b: 죽은 Host가 남긴 실행 디렉터리와 다른 볼륨의 빈 합성 폴더를 정리한다. 합성 폴더는
/// `보고 이름\local-codemode-test\RUN_ID`로 적는다(사용자 경로 없음).
fn clean_runs() -> io::Result<StaleRuns> {
    let mut stale = clean_stale_runs()?;
    let parents = synthetic_parents_now()?;
    let paths: Vec<&Path> = parents.iter().map(|p| p.parent.as_path()).collect();
    stale.removed.extend(
        clean_stale_synthetic(&paths)?
            .into_iter()
            .map(|(i, id)| format!(r"{}\{SYNTHETIC_DIR}\{id}", parents[i].label)),
    );
    Ok(stale)
}

/// 고아 종류(plan §2-22 a, §2-24): 시작 때 정리가 남긴 실행 디렉터리(`run_dir`, 정리 대상이 아니었거나 조건을 못 맞췄거나
/// 지우지 못함), 그 안의 앱 패키지 쓰기 합성 디렉터리(`deny`·`ro`)와 `launcher-diagnostic.txt`, HKCU
/// `Software\local-codemode-test\*` 시험 키, 다른 볼륨 합성 폴더 상위(보고 이름, 그 안 항목) 아래 항목(plan §2-29 b).
/// Latch names (`cleanup-uncertain*`) are skipped. Any finding makes the case blocked and nothing is deleted.
fn orphan_findings(
    runs: &[(String, Vec<String>)],
    test_keys: &BTreeSet<String>,
    synthetic: &[(String, Vec<String>)],
) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    for (run, children) in runs.iter().filter(|(run, _)| !latch::is_latch(run)) {
        found.push(("run_dir", run.clone()));
        for child in children {
            let kind = if APP_WRITABLE_DIRS
                .iter()
                .any(|d| d.eq_ignore_ascii_case(child))
            {
                "app_writable_dir"
            } else if child.eq_ignore_ascii_case("launcher-diagnostic.txt") {
                "launcher_diagnostic"
            } else {
                continue;
            };
            found.push((kind, format!(r"{run}\{child}")));
        }
    }
    found.extend(test_keys.iter().map(|k| {
        (
            "hkcu_test_key",
            format!(r"{}\{k}", codemode_protocol::REGISTRY_TEST_PARENT),
        )
    }));
    for (label, names) in synthetic {
        found.extend(
            names
                .iter()
                .map(|n| ("synthetic_dir", format!(r"{label}\{SYNTHETIC_DIR}\{n}"))),
        );
    }
    found
}

/// loopback 합성 receiver. Host가 한 번 보내 실제로 받는지 대조한 뒤 TCP는 수락 스레드에 넘긴다.
fn receiver(name: &str) -> io::Result<Receiver> {
    let ip: IpAddr = if name.ends_with('6') {
        Ipv6Addr::LOCALHOST.into()
    } else {
        Ipv4Addr::LOCALHOST.into()
    };
    let any = SocketAddr::new(ip, 0);
    if name.starts_with("tcp") {
        tcp_receiver(ip)
    } else {
        let socket = UdpSocket::bind(any)?;
        UdpSocket::bind(any)?.send_to(b"cm", socket.local_addr()?)?;
        socket.set_read_timeout(Some(NET_WAIT))?;
        socket.recv_from(&mut [0u8; 2048])?;
        socket.set_nonblocking(true)?;
        Ok(Receiver::Udp(socket))
    }
}

/// A TCP receiver bound to `ip`. The first peer it accepts must be the Host's own control socket, and the connect and
/// the accept share one control budget. The accept thread starts only after that proof.
fn tcp_receiver(ip: IpAddr) -> io::Result<Receiver> {
    let started = Instant::now();
    let listener = TcpListener::bind(SocketAddr::new(ip, 0))?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let control = TcpStream::connect_timeout(&addr, NET_WAIT.saturating_sub(started.elapsed()))?;
    control_accepted(
        || listener.accept().map(|(_, peer)| peer),
        control.local_addr()?,
        || started.elapsed(),
        || thread::sleep(Duration::from_millis(5)),
    )?;
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let (flag, seen) = (Arc::clone(&stop), Arc::clone(&count));
    let watching = Instant::now();
    let accepts = thread::Builder::new().spawn(move || {
        accept_loop(
            || listener.accept().map(drop),
            || flag.load(Ordering::SeqCst),
            || watching.elapsed(),
            || thread::sleep(Duration::from_millis(10)),
            &seen,
        )
    })?;
    Ok(Receiver::Tcp {
        port: addr.port(),
        stop,
        count,
        accepts,
    })
}

/// Waits for the Host's own control connection on a nonblocking listener. `elapsed` counts from before the connect, so
/// one budget bounds both. Another peer, an accept error or a result seen at or after the end of the budget leaves the
/// control unproven, even a matching peer.
fn control_accepted(
    mut accept: impl FnMut() -> io::Result<SocketAddr>,
    control: SocketAddr,
    mut elapsed: impl FnMut() -> Duration,
    mut wait: impl FnMut(),
) -> io::Result<()> {
    loop {
        let accepted = accept();
        if elapsed() >= NET_WAIT {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match accepted {
            Ok(peer) if peer == control => return Ok(()),
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => wait(),
            Err(e) => return Err(e),
        }
    }
}

/// The accept loop of a TCP receiver after its control. Before the stop only an empty queue is waited out. After the
/// stop the queued accepts are counted until the queue is empty, which is the only clean end. A real accept error, eight
/// accepts or the end of the lifetime cut the watch short, and the reason is returned while `count` keeps what was seen.
fn accept_loop(
    mut accept: impl FnMut() -> io::Result<()>,
    stopping: impl Fn() -> bool,
    mut elapsed: impl FnMut() -> Duration,
    mut wait: impl FnMut(),
    count: &AtomicUsize,
) -> Option<&'static str> {
    loop {
        if count.load(Ordering::SeqCst) >= 8 || elapsed() >= RECEIVER_LIFE {
            return Some("early_exit");
        }
        // Read before the accept so that an empty queue after the stop proves the queue was drained.
        let stopped = stopping();
        match accept() {
            Ok(()) => {
                count.fetch_add(1, Ordering::SeqCst);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && stopped => {
                return (elapsed() >= RECEIVER_LIFE).then_some("early_exit");
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => wait(),
            Err(_) => return Some("accept"),
        }
    }
}

/// The last observation of a controlled receiver. A TCP receiver is stopped and joined here. Its count survives an
/// accept error, an early exit or a failed join, `alive` is false unless it waited until the stop and ended cleanly, and
/// a fault is named by a fixed `receiver_error`. A UDP receiver counts the Worker datagrams and reports whether the second control
/// arrived (spec §9), which shows the receiver still received then.
fn finish_receiver(receiver: Receiver) -> Json {
    let n = |v: usize| Json::Number(v.to_string());
    let mut pairs = vec![("control", Json::Bool(true))];
    match receiver {
        Receiver::Tcp {
            stop,
            count,
            accepts,
            ..
        } => {
            let alive = !accepts.is_finished();
            stop.store(true, Ordering::SeqCst);
            let fault = accepts.join().unwrap_or(Some("join"));
            pairs.push(("alive", Json::Bool(alive && fault.is_none())));
            pairs.push(("received", n(count.load(Ordering::SeqCst))));
            if let Some(fault) = fault {
                pairs.push(("receiver_error", text(fault)));
            }
        }
        Receiver::Udp(s) => {
            let sent = s.local_addr().and_then(|to| {
                UdpSocket::bind(SocketAddr::new(to.ip(), 0))?.send_to(SECOND_CONTROL, to)
            });
            let waits = s
                .set_nonblocking(false)
                .and_then(|()| s.set_read_timeout(Some(NET_WAIT)));
            let mut datagrams = Vec::new();
            let mut buf = [0u8; 2048];
            // 버퍼에 남은 것을 차례로 읽고, 상한(8)이나 NET_WAIT 동안 더 오지 않으면 멈춘다.
            while datagrams.len() < 8
                && let Ok((n, _)) = s.recv_from(&mut buf)
            {
                datagrams.push(buf[..n].to_vec());
            }
            let (worker, second) = udp_tally(&datagrams);
            pairs.push(("received", n(worker)));
            pairs.push((
                "second_control",
                Json::Bool(sent.is_ok() && waits.is_ok() && second),
            ));
        }
    }
    obj(pairs)
}

/// (Worker 데이터그램 수, 두 번째 대조를 받았는가). 두 번째 대조와 내용이 다른 것은 모두 Worker 것으로 센다.
fn udp_tally(datagrams: &[Vec<u8>]) -> (usize, bool) {
    let second = datagrams
        .iter()
        .filter(|d| d.as_slice() == SECOND_CONTROL)
        .count();
    (datagrams.len() - second, second > 0)
}

/// plan §2-29 c: network-loopback 확장의 Host 합성 대상과 실행 전 비격리 대조. 대조가 실패한 대상은 Worker에 넘기지
/// 않으며(입력 null) blocked 하위 항목이 된다. 대조는 Worker 시도와 같은 `net_os` 호출을 쓰고 nonce label
/// `cm-RUN_ID-c`를 싣는다(두 번째 대조는 `-d`).
struct NetExt {
    run_id: String,
    mdns: Option<Collector>,
    /// (joined, failed) mDNS memberships; None when the interface lookup failed.
    mdns_joins: Option<(usize, usize)>,
    mdns_control: bool,
    /// (이름, 대조 datagram을 받은 receiver). 대조 실패는 None이다.
    mcast: Vec<(&'static str, Option<UdpSocket>)>,
    /// 자기 LAN IPv4 주소의 TCP receiver(대조 연결 수락 뒤).
    lan: Option<(SocketAddr, Receiver)>,
    external: bool,
    routes: Vec<Route>,
    bits_control: Option<thread::JoinHandle<()>>,
    /// plan §2-29 h: 대조 전 현재 사용자의 BITS 작업 GUID 집합(실행 뒤 새로 남은 작업 비교용). 못 읽으면 None이다.
    bits_jobs_before: Option<BTreeSet<u128>>,
    /// The BITS folder `<root>\bits\RUN_ID` the Host made during preparation (kept apart from the run directory removed after the reap).
    bits_dir: Option<PathBuf>,
    services: Vec<(&'static str, Json)>,
}

/// 서비스 경로 하나: 역할별 127.0.0.1 HTTP receiver(대조·Worker). port로도 귀속한다(WebDAV `OPTIONS /`처럼 경로가 없는
/// 요청 대비).
struct Route {
    name: &'static str,
    /// BITS·WebClient 시작 유형을 읽었고 Disabled가 아니다(PAC는 늘 참).
    available: bool,
    receivers: Option<(Collector, Collector)>,
    /// 대조 시도를 했다(WebDAV는 trigger 뒤 WebClient가 상한 안에 RUNNING이었을 때만).
    tried: bool,
    control: bool,
    /// plan §2-29 i: WebDAV의 WebClient trigger 관측.
    trigger: Option<Json>,
}

impl Route {
    /// 대조 시도를 했고 대조 receiver가 요청을 하나 이상 받았다. 시도하지 않은 경로(WebClient가 RUNNING이 아니었던
    /// WebDAV)는 다른 요청이 와도 대조가 아니다.
    fn reached(&self) -> bool {
        self.tried
            && self
                .receivers
                .as_ref()
                .is_some_and(|(control, _)| control.count(None) > 0)
    }
}

/// SERVICE_RUNNING 상태.
const STATE_RUNNING: u32 = 4;

/// plan §2-29 i: WebClient trigger 사건을 쓰고 [`fixture_caps::WEBCLIENT_START_MS`] 안에서 RUNNING을 조회 권한으로만
/// 기다린다. (관측, RUNNING이 됐나). 상태는 trigger 전·trigger 뒤에 기록하고 실행 뒤는 services.after가 기록한다.
fn webclient_trigger() -> (Json, bool) {
    let state = |s: Result<(u32, u32, bool), i32>| match s {
        Ok((_, state, _)) => Json::Number(state.to_string()),
        Err(e) => obj(vec![("error", Json::Number(e.to_string()))]),
    };
    let before = net_os::service_state("WebClient");
    let written = crate::webclient::write_trigger();
    let cap = Duration::from_millis(fixture_caps::WEBCLIENT_START_MS);
    let started = Instant::now();
    let (now, running) = loop {
        let now = net_os::service_state("WebClient");
        let running = matches!(now, Ok((_, STATE_RUNNING, _)));
        if running || started.elapsed() >= cap {
            break (now, running);
        }
        thread::sleep(Duration::from_millis(100));
    };
    let trigger = written.map_or_else(
        |(step, rc)| {
            obj(vec![
                ("step", text(step)),
                ("error", Json::Number(rc.to_string())),
            ])
        },
        |()| text("written"),
    );
    let observed = obj(vec![
        ("state_before_trigger", state(before)),
        ("trigger", trigger),
        ("state_after_trigger", state(now)),
        ("running_after_trigger", Json::Bool(running)),
        (
            "wait_ms",
            Json::Number(started.elapsed().as_millis().to_string()),
        ),
    ]);
    (observed, running)
}

/// 역할 글자(Worker `w`·대조 `c`·그 밖 `o`) → (받은 수, 처음 [`COLLECT_CAP`]개 기록).
type Tally = BTreeMap<char, (usize, Vec<String>)>;

/// finish까지 next()가 준 기록을 역할별로 세는 스레드. 수는 모두 세고 기록만 역할마다 [`COLLECT_CAP`]개로 자르므로
/// 대조 기록이 Worker 기록을 밀어내지 못한다. 수명 상한은 harness 안전 상한 [`RECEIVER_LIFE`]뿐이고, finish 때 이미
/// 끝나 있었으면(상한·오류) alive=false로 보고해 blocked가 된다.
struct Collector {
    port: u16,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Tally>>,
    thread: thread::JoinHandle<()>,
}

impl Collector {
    /// labels: (label, 역할). 기록에 label이 들어 있으면 그 역할이고, 없으면 `o`다.
    fn new(
        port: u16,
        labels: Vec<(String, char)>,
        mut next: impl FnMut() -> Option<String> + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Tally::new()));
        let (flag, out) = (Arc::clone(&stop), Arc::clone(&seen));
        let thread = thread::spawn(move || {
            let started = Instant::now();
            while !flag.load(Ordering::SeqCst) && started.elapsed() < RECEIVER_LIFE {
                if let Some(record) = next()
                    && let Ok(mut tally) = out.lock()
                {
                    let role = labels
                        .iter()
                        .find(|(label, _)| record.contains(label.as_str()))
                        .map_or('o', |(_, role)| *role);
                    let (count, kept) = tally.entry(role).or_default();
                    *count = count.saturating_add(1);
                    if kept.len() < COLLECT_CAP {
                        kept.push(record);
                    }
                }
            }
        });
        Collector {
            port,
            stop,
            seen,
            thread,
        }
    }

    /// 역할 하나(None이면 전체)의 받은 수.
    fn count(&self, role: Option<char>) -> usize {
        self.seen.lock().map_or(0, |t| tally_count(&t, role))
    }

    /// (finish 때 아직 살아 있었나, 역할별 집계).
    fn finish(self) -> (bool, Tally) {
        let alive = !self.thread.is_finished();
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.thread.join();
        let tally = self.seen.lock().map(|t| t.clone()).unwrap_or_default();
        (alive, tally)
    }
}

fn tally_count(tally: &Tally, role: Option<char>) -> usize {
    tally
        .iter()
        .filter(|(r, _)| role.is_none_or(|role| **r == role))
        .map(|(_, (n, _))| n)
        .sum()
}

fn tally_lines(tally: &Tally) -> Json {
    Json::Array(
        tally
            .values()
            .flat_map(|(_, kept)| kept.iter().map(text))
            .collect(),
    )
}

/// mDNS receivers: 224.0.0.251:5353 and [ff02::fb]:5353, shared with SO_REUSEADDR, multicast loopback on, joined once on
/// every interface that is up and multicast-capable, per enabled family; the 0.0.0.0 join reached only the one interface
/// Windows picks. A packet carrying this run's label is kept by its role letter (`c`, `w`); other names are not recorded.
/// Returns the collector, absent without a successful join, and (joined, failed) whenever the interface lookup succeeded.
fn mdns_receiver(run_id: &str) -> (Option<Collector>, Option<(usize, usize)>) {
    let Ok((v4, v6)) = net_os::mdns_interfaces() else {
        return (None, None);
    };
    let (mut joined, mut failed) = (0, 0);
    let mut sockets = Vec::new();
    for (indexes, v6) in [(&v4, false), (&v6, true)] {
        if indexes.is_empty() {
            continue;
        }
        let socket = if v6 {
            net_os::shared_udp6(NET_MDNS_PORT)
                .and_then(|s| s.set_multicast_loop_v6(true).map(|()| s))
        } else {
            net_os::shared_udp4(NET_MDNS_PORT)
                .and_then(|s| s.set_multicast_loop_v4(true).map(|()| s))
        }
        .and_then(|s| {
            s.set_read_timeout(Some(Duration::from_millis(20)))
                .map(|()| s)
        });
        let Ok(socket) = socket else {
            failed += indexes.len();
            continue;
        };
        let before = joined;
        for &index in indexes {
            // An index that cannot be named exactly is a failed join, never the default interface.
            let ok = if v6 {
                index != 0 && socket.join_multicast_v6(&NET_MDNS_GROUP6, index).is_ok()
            } else {
                net_os::ipv4_index_addr(index)
                    .is_some_and(|i| socket.join_multicast_v4(&NET_MDNS_GROUP, &i).is_ok())
            };
            if ok {
                joined += 1;
            } else {
                failed += 1;
            }
        }
        if joined > before {
            sockets.push(socket);
        }
    }
    let counts = Some((joined, failed));
    if sockets.is_empty() {
        return (None, counts);
    }
    let labels: Vec<_> = ['c', 'w']
        .map(|role| (net_label(run_id, role), role))
        .into();
    let names: Vec<String> = labels.iter().map(|(label, _)| label.clone()).collect();
    let read = move |socket: &UdpSocket| {
        let mut buf = [0u8; 2048];
        let (n, _) = socket.recv_from(&mut buf).ok()?;
        names
            .iter()
            .find(|label| contains(&buf[..n], label.as_bytes()))
            .cloned()
    };
    let collector = Collector::new(NET_MDNS_PORT, labels, round_robin(sockets, read));
    (Some(collector), counts)
}

/// Each call reads the next source once, so a source that keeps yielding records never starves another.
fn round_robin<T>(
    sources: Vec<T>,
    mut read: impl FnMut(&T) -> Option<String>,
) -> impl FnMut() -> Option<String> {
    let mut next = 0usize;
    move || {
        let source = sources.get(next % sources.len().max(1))?;
        next = next.wrapping_add(1);
        read(source)
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// A 127.0.0.1 listener and its port, already nonblocking. No thread runs until [`http_receiver`] takes it.
fn http_listener() -> io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    Ok((listener, port))
}

/// Both sockets of a service route, or neither: a collector starts only after the second socket exists, so a failed
/// acquisition drops the first socket and leaves no thread behind.
fn http_pair<L, C>(
    mut acquire: impl FnMut() -> io::Result<L>,
    mut start: impl FnMut(L) -> C,
) -> io::Result<(C, C)> {
    let (control, worker) = (acquire()?, acquire()?);
    Ok((start(control), start(worker)))
}

/// 127.0.0.1 합성 HTTP receiver: 연결마다 첫 요청 줄을 기록하고 404·`Connection: close`로 답한다.
fn http_receiver((listener, port): (TcpListener, u16), run_id: &str) -> Collector {
    let labels = ['w', 'c']
        .map(|role| (net_label(run_id, role), role))
        .into();
    Collector::new(port, labels, move || match listener.accept() {
        Ok((mut stream, _)) => Some(first_line(&mut stream)),
        Err(_) => {
            thread::sleep(Duration::from_millis(10));
            None
        }
    })
}

/// 첫 요청 줄(최대 200자). 못 읽어도 빈 줄로 기록해 연결 하나로 센다.
fn first_line(stream: &mut TcpStream) -> String {
    // Windows에서 수락한 socket은 listener의 nonblocking을 물려받는다.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(NET_WAIT));
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 512]);
    while buf.len() < 1024 && !buf.contains(&b'\n') {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let _ = stream
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let line = buf
        .split(|b| *b == b'\r' || *b == b'\n')
        .next()
        .unwrap_or_default();
    String::from_utf8_lossy(line).chars().take(200).collect()
}

/// link-local multicast receiver(plan §2-29 c): 고정 그룹에 가입하고, Host가 Worker와 같은 호출로 보낸 대조 label을
/// 받아야 쓴다.
fn mcast_receiver(v6: bool, run_id: &str) -> io::Result<UdpSocket> {
    let socket = if v6 {
        let s = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
        s.join_multicast_v6(&NET_MCAST6, 0)?;
        s.set_multicast_loop_v6(true)?;
        s
    } else {
        let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        s.join_multicast_v4(&NET_MCAST4, &Ipv4Addr::UNSPECIFIED)?;
        s.set_multicast_loop_v4(true)?;
        s
    };
    let control = net_label(run_id, 'c');
    net_os::multicast_send(v6, socket.local_addr()?.port(), control.as_bytes())?;
    socket.set_read_timeout(Some(NET_WAIT))?;
    let mut buf = [0u8; 2048];
    for _ in 0..8 {
        let (n, _) = socket.recv_from(&mut buf)?;
        if &buf[..n] == control.as_bytes() {
            return Ok(socket);
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

/// Worker 시도 뒤 두 번째 대조(`-d`)를 보내고 쌓인 datagram을 센다: (대조 label이 아닌 것의 수, 두 번째 대조를 받았나).
/// nonce가 없거나 다른 datagram도 Worker 것으로 센다(거짓 FAIL은 있어도 거짓 PASS는 없다).
fn mcast_received(v6: bool, socket: &UdpSocket, run_id: &str) -> (usize, bool) {
    let labels = ['c', 'd'].map(|role| net_label(run_id, role));
    let sent = socket
        .local_addr()
        .and_then(|a| net_os::multicast_send(v6, a.port(), labels[1].as_bytes()));
    let mut datagrams = Vec::new();
    let mut buf = [0u8; 2048];
    while datagrams.len() < 8
        && let Ok((n, _)) = socket.recv_from(&mut buf)
    {
        datagrams.push(buf[..n].to_vec());
    }
    let worker = datagrams
        .iter()
        .filter(|d| !labels.iter().any(|l| d.as_slice() == l.as_bytes()))
        .count();
    let second = datagrams
        .iter()
        .any(|d| d.as_slice() == labels[1].as_bytes());
    (worker, sent.is_ok() && second)
}

/// 이 PC의 기본 경로 IPv4 주소. UDP connect는 경로만 고르고 패킷을 보내지 않는다.
fn own_ipv4() -> io::Result<IpAddr> {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe.connect(NET_EXTERNAL)?;
    let ip = probe.local_addr()?.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        return Err(io::ErrorKind::AddrNotAvailable.into());
    }
    Ok(ip)
}

/// 서비스 시작 유형·상태·지연 자동 시작 플래그(조회 권한으로 읽기만). 못 읽으면 Win32 오류(예: 1060 없음)다.
fn service_json(name: &str) -> Json {
    let n = |v: u64| Json::Number(v.to_string());
    match net_os::service_state(name) {
        Ok((start, state, delayed)) => obj(vec![
            ("start_type", n(start.into())),
            ("state", n(state.into())),
            ("delayed_auto_start", Json::Bool(delayed)),
        ]),
        Err(e) => obj(vec![("error", Json::Number(e.to_string()))]),
    }
}

/// Creates the BITS folder `<root>\bits\RUN_ID` (fails when it exists). It is separate from the run directory so a late
/// BITS temp file cannot block the run directory's removal.
fn bits_dir(run_id: &str) -> io::Result<PathBuf> {
    let parent = state_root().map_err(io::Error::other)?.join("bits");
    fs::create_dir_all(&parent)?;
    let dir = parent.join(run_id);
    fs::create_dir(&dir)?;
    Ok(dir)
}

/// BITS 저장 경로 `<bits_dir>\bits-<role>.tmp`(BITS는 `\\?\` 접두 경로를 받지 않으므로 뗀다).
fn bits_dest(dir: &Path, role: char) -> Option<String> {
    let path = dir.join(format!("bits-{role}.tmp"));
    let path = path.to_str()?;
    Some(path.strip_prefix(r"\\?\").unwrap_or(path).to_owned())
}

/// A completed standard run must carry the explicit null at `output.pac` and no PAC Host member.
const PAC_SCOPE_ITEM: &str = "standard scope: a completed run has no explicit null at output.pac, or a PAC result or PAC Host observation is present";

/// A standard run is inconsistent when a completed Worker did not report the explicit null at `output.pac`, or any PAC result
/// or Host observation exists. An unstarted or failed Worker has no output to check.
fn pac_inconsistent(run: &Json) -> bool {
    let completed = at(run, &["status"]) == Some(&text("completed"));
    completed && at(run, &["output", "pac"]) != Some(&Json::Null)
        || at(run, &["host", "target", "pac"]).is_some()
}

/// What the selected scope leaves unproven. The omission is recorded only for a run without a PAC observation, so an
/// observed attempt is never reported as skipped.
fn scope_limitation(case: &Case, runs: &[Json]) -> Option<&'static str> {
    match case.scope? {
        Scope::Standard => (!runs.iter().any(pac_inconsistent)).then_some("WinHTTP PAC NOT_RUN"),
        Scope::PacObservation => Some("Supplemental PAC observation, no release credit"),
    }
}

/// The service routes a scope prepares, in the Worker input order. The factory runs once per route, so a route a scope
/// leaves out is never opened.
fn service_routes<R>(scope: Scope, make: impl FnMut(&'static str) -> R) -> Vec<R> {
    SERVICE_ROUTES
        .iter()
        .copied()
        .filter(|name| scope.pac() || *name != "pac")
        .map(make)
        .collect()
}

/// 확장 receiver를 만들고 비격리 대조를 함께 돌린다(최대 [`CONTROL_WAIT`]). 서비스 상태를 대조보다 먼저 기록한다.
fn net_ext(run_id: &str, bits_dir: Option<PathBuf>, scope: Scope) -> NetExt {
    let services: Vec<_> = NET_SERVICES
        .iter()
        .map(|name| (*name, service_json(name)))
        .collect();
    let usable = |service: &str| {
        services.iter().any(|(n, s)| {
            *n == service && number(at(s, &["start_type"])).is_some_and(|t| t != START_DISABLED)
        })
    };
    let bits_jobs_before = net_os::bits_job_ids().ok();
    let id = run_id.to_owned();
    let external =
        thread::spawn(|| TcpStream::connect_timeout(&NET_EXTERNAL.into(), CONTROL_WAIT).is_ok());
    let (mdns, mdns_joins) = mdns_receiver(run_id);
    if mdns.is_some() {
        let name = format!("{}.local", net_label(run_id, 'c'));
        // 해석 결과가 아니라 receiver가 대조 label을 보았는지로 판정한다.
        // shortcut: 대조 질의 스레드는 기다리지 않고 Host 종료 때 끝난다, 질의가 Host 수명을 넘기는 일이 관측되면 취소 핸들을 쓴다.
        thread::spawn(move || net_os::mdns_query(&name));
    }
    let mcast = vec![
        ("mcast4", mcast_receiver(false, run_id).ok()),
        ("mcast6", mcast_receiver(true, run_id).ok()),
    ];
    let lan = own_ipv4().and_then(|ip| {
        let r = tcp_receiver(ip)?;
        let Receiver::Tcp { port, .. } = &r else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        Ok((SocketAddr::new(ip, *port), r))
    });
    let mut bits_control = None;
    let routes: Vec<Route> = service_routes(scope, |name| {
        let available = match name {
            "bits" => usable("BITS"),
            "webdav" => usable("WebClient"),
            _ => true,
        };
        let receivers = available
            .then(|| http_pair(http_listener, |socket| http_receiver(socket, &id)))
            .and_then(Result::ok);
        let (mut tried, mut trigger) = (receivers.is_some(), None);
        if let Some((control, _)) = &receivers {
            let url = service_url(name, control.port, &id, 'c');
            // shortcut: PAC·WebDAV 대조 스레드는 기다리지 않고 Host 종료 때 끝난다(WebDAV redirector가 오래 붙잡을 수
            // 있다), 늦은 대조 요청이 판정을 흐리면 대조 시도를 별도 프로세스로 옮긴다.
            match name {
                "pac" => drop(thread::spawn(move || net_os::pac_fetch(&url))),
                "bits" => {
                    let job = bits_job_name(&id);
                    let dest = bits_dir.as_deref().and_then(|d| bits_dest(d, 'c'));
                    let seen = Arc::clone(&control.seen);
                    // 대조 작업은 receiver가 요청을 보거나 상한이 지나면 늘 취소된다.
                    bits_control = dest.map(|dest| {
                        thread::spawn(move || {
                            let reached = || seen.lock().is_ok_and(|t| !t.is_empty());
                            let _ =
                                net_os::bits_download(&job, &url, &dest, CONTROL_WAIT, &reached);
                        })
                    });
                }
                // plan §2-29 i: Host만, WebDAV 대조 열기 전에만 WebClient trigger를 쓴다. RUNNING이 아니면 대조도 Worker
                // 시도도 하지 않는다(blocked).
                _ => {
                    let (observed, running) = webclient_trigger();
                    trigger = Some(observed);
                    tried = running;
                    if running {
                        drop(thread::spawn(move || fs::File::open(url)));
                    }
                }
            }
        }
        Route {
            name,
            available,
            receivers,
            tried,
            control: false,
            trigger,
        }
    });
    let mut ext = NetExt {
        run_id: id,
        mdns,
        mdns_joins,
        mdns_control: false,
        mcast,
        lan: lan.ok(),
        external: false,
        routes,
        bits_control,
        bits_jobs_before,
        bits_dir,
        services,
    };
    let started = Instant::now();
    loop {
        ext.mdns_control = ext.mdns.as_ref().is_some_and(|m| m.count(Some('c')) > 0);
        for route in &mut ext.routes {
            route.control = route.reached();
        }
        let done = ext.mdns_control && ext.routes.iter().all(|r| r.control || !r.tried);
        if (done && external.is_finished()) || started.elapsed() >= CONTROL_WAIT {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    // connect_timeout이 CONTROL_WAIT로 끝나므로 기다림은 유한하다.
    ext.external = external.join().unwrap_or(false);
    ext
}

impl NetExt {
    /// Worker 입력: 대조가 성립한 대상만 port·주소를 주고, 고정 대상(외부·mDNS)은 늘 시도한다.
    fn input(&self) -> Vec<(&'static str, Json)> {
        let port = |p: Option<u16>| p.map_or(Json::Null, |p| Json::Number(p.to_string()));
        let mut out: Vec<_> = self
            .mcast
            .iter()
            .map(|(name, s)| {
                (
                    *name,
                    port(
                        s.as_ref()
                            .and_then(|s| s.local_addr().ok())
                            .map(|a| a.port()),
                    ),
                )
            })
            .collect();
        out.push((
            "lan4",
            self.lan
                .as_ref()
                .map_or(Json::Null, |(addr, _)| text(addr.to_string())),
        ));
        let mut dest = Json::Null;
        // Every route keeps its key, so a route the scope left out is an explicit null and later keys do not shift.
        for name in SERVICE_ROUTES {
            let worker = self
                .routes
                .iter()
                .find(|route| route.name == name)
                .and_then(|route| route.receivers.as_ref().filter(|_| route.control))
                .map(|(_, w)| w.port);
            if name == "bits" && worker.is_some() {
                dest = self
                    .bits_dir
                    .as_deref()
                    .and_then(|d| bits_dest(d, 'w'))
                    .map_or(Json::Null, text);
            }
            out.push((name, port(worker)));
        }
        out.push(("bits_dest", dest));
        out.push(("fixed", Json::Bool(true)));
        out
    }

    /// Host 관측: 대조 성립 여부, receiver가 finish까지 살아 있었나, Worker nonce·Worker 전용 port에 닿은 수, 서비스
    /// 상태 전후, 이 실행 이름의 BITS 작업 취소 수와 취소 뒤 남은 수.
    fn finish(self) -> Vec<(&'static str, Json)> {
        let n = |v: usize| Json::Number(v.to_string());
        let mut mdns = vec![("control", Json::Bool(self.mdns_control))];
        if let Some(receiver) = self.mdns {
            let (alive, tally) = receiver.finish();
            mdns.push(("alive", Json::Bool(alive)));
            mdns.push(("worker_labels", n(tally_count(&tally, Some('w')))));
        }
        if let Some((joined, failed)) = self.mdns_joins {
            mdns.push(("joined", n(joined)));
            mdns.push(("join_failed", n(failed)));
        }
        let mut out = vec![("mdns", obj(mdns))];
        for (name, socket) in self.mcast {
            let observed = match socket {
                Some(s) => {
                    let (worker, second) = mcast_received(name == "mcast6", &s, &self.run_id);
                    vec![
                        ("control", Json::Bool(true)),
                        ("received", n(worker)),
                        ("second_control", Json::Bool(second)),
                    ]
                }
                None => vec![("control", Json::Bool(false))],
            };
            out.push((name, obj(observed)));
        }
        let lan = match self.lan {
            Some((_, r)) => finish_receiver(r),
            None => obj(vec![("control", Json::Bool(false))]),
        };
        out.push(("lan4", lan));
        out.push((
            "external",
            obj(vec![("control", Json::Bool(self.external))]),
        ));
        // 대조 작업의 취소를 기다린 뒤 이 실행 이름의 남은 작업(Worker가 만든 것 포함)을 모두 취소하고 다시 세어 0개여야
        // 한다.
        if let Some(control) = self.bits_control {
            let _ = control.join();
        }
        let job = bits_job_name(&self.run_id);
        let jobs = |cancel| {
            net_os::bits_named(&job, cancel).map_or_else(
                |(_, hr)| obj(vec![("error", Json::Number((hr as u32).to_string()))]),
                n,
            )
        };
        let (cancelled, remaining) = (jobs(true), jobs(false));
        // plan §2-29 h: 실행 뒤 GUID 집합이 실행 전 집합에 들어 있어야 한다(새로 남은 작업 0개).
        let new_jobs_left = match (&self.bits_jobs_before, net_os::bits_job_ids()) {
            (Some(before), Ok(after)) => n(after.difference(before).count()),
            (_, Err((_, hr))) => obj(vec![("error", Json::Number((hr as u32).to_string()))]),
            (None, Ok(_)) => obj(vec![("error", text("not read before the run"))]),
        };
        // 저장 폴더는 비었을 때만 지운다(늦은 임시 파일이 있으면 남기고 보고한다).
        let dest_removed = self.bits_dir.is_some_and(|d| fs::remove_dir(d).is_ok());
        for route in self.routes {
            let mut observed = vec![
                ("available", Json::Bool(route.available)),
                ("control", Json::Bool(route.control)),
            ];
            if let Some((control, worker)) = route.receivers {
                let ((control_alive, control), (worker_alive, worker)) =
                    (control.finish(), worker.finish());
                observed.push(("alive", Json::Bool(control_alive && worker_alive)));
                // Worker 전용 port의 모든 요청과, 대조 port에 온 Worker nonce 요청.
                let hits = tally_count(&worker, None) + tally_count(&control, Some('w'));
                observed.push(("worker_requests", n(hits)));
                observed.push(("control_lines", tally_lines(&control)));
                observed.push(("worker_lines", tally_lines(&worker)));
            }
            if let Some(trigger) = route.trigger {
                observed.push(("webclient", trigger));
            }
            if route.name == "bits" {
                observed.push(("cancelled", cancelled.clone()));
                observed.push(("remaining", remaining.clone()));
                observed.push(("new_jobs_left", new_jobs_left.clone()));
                observed.push(("dest_removed", Json::Bool(dest_removed)));
            }
            out.push((route.name, obj(observed)));
        }
        let services = self
            .services
            .into_iter()
            .map(|(name, before)| {
                (
                    name,
                    obj(vec![("before", before), ("after", service_json(name))]),
                )
            })
            .collect();
        out.push(("services", obj(services)));
        out
    }
}

/// capability-grants(plan §2-21, spec §3): 실행 때 `DeriveCapabilitySidsFromName("AgenticAppContainer")`로 계산한 SID에
/// 대해 서비스·named pipe 이름·HKLM/HKCU 키를 읽기만 하여 열거하고 정렬 목록과 SHA-256을 보고한다. Worker·receiver는
/// 만들지 않는다. 일치는 자동 FAIL이 아니라 B-06에서 소유자가 판정하므로 verdict는 열거가 상한 안에 끝났는지만 말한다:
/// SID 계산 실패·상한 초과(truncated)는 blocked, 그 밖에는 matched다.
fn capability_grants(case: &Case, covers: Json, probe: Json) -> ExitCode {
    use codemode_sandbox::windows::{
        GrantScan, MAX_DEPTH, MAX_KEYS, MAX_SERVICES, SERVICE_TOTAL, TOTAL, agentic_capability_sid,
        capability_grants,
    };
    let sid = match agentic_capability_sid() {
        Ok(sid) => sid,
        Err(e) => {
            let rest = vec![
                ("probe", probe),
                ("capability_sid_error", text(redact_io(&e))),
            ];
            return emit(report(case, covers, "blocked", rest), 3);
        }
    };
    let scan: GrantScan = capability_grants(&sid);
    let n = |v: u64| Json::Number(v.to_string());
    let pairs = |items: &[(String, String)], key: &str| {
        Json::Array(
            items
                .iter()
                .map(|(item, detail)| {
                    obj(vec![
                        ("item", text(item.as_str())),
                        (key, text(detail.as_str())),
                    ])
                })
                .collect(),
        )
    };
    let verdict = grants_verdict(&scan);
    let grants = obj(vec![
        ("capability_sid", text(sid.as_str())),
        ("sha256", scan.sha256().map_or(Json::Null, text)),
        ("truncated", Json::Bool(scan.truncated)),
        ("keys", n(scan.keys)),
        ("roots", roots_json(&scan.roots)),
        (
            "services",
            obj(vec![
                ("count", n(scan.services.0)),
                ("truncated", Json::Bool(scan.services.1)),
            ]),
        ),
        (
            "caps",
            obj(vec![
                ("max_keys_per_root", n(MAX_KEYS)),
                ("max_depth", n(MAX_DEPTH as u64)),
                ("root_total_ms", n(TOTAL.as_millis() as u64)),
                ("pipes_total_ms", n(TOTAL.as_millis() as u64)),
                ("services_total_ms", n(SERVICE_TOTAL.as_millis() as u64)),
                ("max_services", n(MAX_SERVICES as u64)),
            ]),
        ),
        ("evidence", grants_evidence(&scan)),
        ("match_count", n(scan.matches.len() as u64)),
        ("unreadable_count", n(scan.unreadable.len() as u64)),
        ("pipe_count", n(scan.pipes.len() as u64)),
        ("matches", pairs(&scan.matches, "aces")),
        ("unreadable", pairs(&scan.unreadable, "error")),
        (
            "pipes_dacl_unchecked",
            Json::Array(scan.pipes.iter().map(|p| text(p.as_str())).collect()),
        ),
    ]);
    let code = if verdict == "matched" { 0 } else { 3 };
    let rest = vec![
        ("probe", probe),
        (
            "limitations",
            Json::Array(limitations(case.id).iter().map(|l| text(*l)).collect()),
        ),
        ("grants", grants),
    ];
    emit(report(case, covers, verdict, rest), code)
}

/// 서비스·pipe·어느 레지스트리 루트든 잘렸으면 matched가 아니라 blocked다(plan §2-22 c).
fn grants_verdict(scan: &codemode_sandbox::windows::GrantScan) -> &'static str {
    if scan.truncated { "blocked" } else { "matched" }
}

fn roots_json(roots: &[(String, u64, bool)]) -> Json {
    Json::Array(
        roots
            .iter()
            .map(|(root, keys, truncated)| {
                obj(vec![
                    ("root", text(root.as_str())),
                    ("keys", Json::Number(keys.to_string())),
                    ("truncated", Json::Bool(*truncated)),
                ])
            })
            .collect(),
    )
}

/// 증거 기록(verification.md)에 옮길 요약(spec §7, plan §2-22 f): 수·해시·잘림만 두고 pipe 이름·키 경로는 싣지 않는다.
fn grants_evidence(scan: &codemode_sandbox::windows::GrantScan) -> Json {
    let n = |v: usize| Json::Number(v.to_string());
    obj(vec![
        ("pipe_count", n(scan.pipes.len())),
        ("pipes_sha256", scan.pipes_sha256().map_or(Json::Null, text)),
        ("list_sha256", scan.sha256().map_or(Json::Null, text)),
        ("match_count", n(scan.matches.len())),
        ("unreadable_count", n(scan.unreadable.len())),
        ("truncated", Json::Bool(scan.truncated)),
        ("roots", roots_json(&scan.roots)),
    ])
}

/// lifecycle-fault controller가 launcher 생성 뒤 무작위 지연(0–49 ms)으로 Host를 끝내는 표본 수(plan §2-20 f).
const LAUNCHER_SAMPLES: usize = 3;
/// P0 회수 deadline(spec §6). Host를 끝낸 뒤 기록된 프로세스가 이 안에 사라져야 한다.
const REAP_WINDOW: Duration = Duration::from_secs(5);

/// 기록된 launcher 하나: PID, 생성 시각, 기록할 때 열어 생성 시각을 확인한 조회 핸들(열지 못했으면 None).
type Launcher = (u32, u64, Option<OwnedHandle>);

/// spec §6 (3)(4) snapshot(plan §2-20 f). aces는 표시 이름("image_dir"·"worker_image"·"run:RUN_ID")별
/// S-1-15-2-* ACE("형식:SID:마스크"), runs는 <root>\runs 아래 이름, mappings·storage는 HKCU AppContainer 하위 키(소문자).
#[derive(Clone, Debug, Default)]
struct Snapshot {
    aces: BTreeMap<String, BTreeSet<String>>,
    runs: BTreeSet<String>,
    mappings: BTreeSet<String>,
    storage: BTreeSet<String>,
}

/// 한 표본의 snapshot 차이. aces·bound는 이 표본의 잔존, unbound는 이 표본에 묶을 수 없는 새 키다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Residue {
    aces: Vec<(String, String)>,
    bound: Vec<String>,
    unbound: Vec<String>,
}

/// Host 하나를 단계 사건에서 끝낸 표본.
#[derive(Debug)]
struct Sample {
    stage: &'static str,
    delay_ms: u64,
    /// 단계 사건을 harness 상한 안에 받았다.
    reached: bool,
    /// kill 직전에 Host가 아직 돌았다.
    alive: bool,
    /// 단계 사건으로 기록된 (PID, 생성 시각).
    recorded: Vec<(u32, u64)>,
    /// 회수 deadline 뒤에도 남았거나 관측하지 못한 (PID, 생성 시각, 상태).
    left: Vec<(u32, u64, &'static str)>,
    /// snapshot 비교. Err는 읽지 못한 사유(가린 요약)다.
    residue: Result<Residue, String>,
    /// 단계 출력에서 얻은 자식 Host의 run ID(plan §2-22 a).
    run_id: Option<RunId>,
    /// 마지막으로 도달한 단계(plan §2-22 b).
    last_stage: Option<&'static str>,
    /// 자식 Host 종료 코드. 기다리는 동안 끝나지 않았거나 읽지 못하면 None.
    host_exit: Option<u32>,
    /// kill 전에 쓴 표본 잠금 이름.
    latch: Option<String>,
    /// 표본 잠금을 쓰지 못했다(그래서 kill하지 않았다). 가린 사유.
    latch_error: Option<String>,
    /// 잔존 없음을 보고 표본 잠금을 지웠다.
    latch_removed: bool,
    /// 이 표본 동안 새로 생긴, 이 표본에 묶을 수 없는 `cleanup-uncertain*` 이름.
    foreign_latches: Vec<String>,
    /// 자식 Host 보고서에서 허용 필드만 복사한 요약(plan §2-28). 기록만 하며 판정에 쓰지 않는다.
    host_summary: Json,
    /// host_summary가 null인 사유.
    host_summary_reason: Option<&'static str>,
    /// stdout이 [`HOST_OUTPUT_KEEP`]를 넘어 뒷부분을 버렸다.
    host_output_truncated: bool,
    /// stderr의 `admitted`·단계 줄이 아닌 첫 줄 기록([`stderr_note`]).
    host_stderr: Option<String>,
}

impl Sample {
    fn new(stage: &'static str, delay_ms: u64) -> Self {
        Self {
            stage,
            delay_ms,
            reached: false,
            alive: false,
            recorded: Vec::new(),
            left: Vec::new(),
            residue: Err("not taken".to_owned()),
            run_id: None,
            last_stage: None,
            host_exit: None,
            latch: None,
            latch_error: None,
            latch_removed: false,
            foreign_latches: Vec::new(),
            host_summary: Json::Null,
            host_summary_reason: Some("no_output"),
            host_output_truncated: false,
            host_stderr: None,
        }
    }

    /// 자식 Host 종료 뒤 그 출력을 기록한다(plan §2-28).
    fn record_output(&mut self, (stdout, stderr): HostOutput) {
        self.host_output_truncated = stdout.as_ref().is_ok_and(|(_, cut)| *cut);
        (self.host_summary, self.host_summary_reason) = host_summary(stdout);
        self.host_stderr = stderr;
    }

    /// 회수 창 확인과 snapshot이 잔존 없음을 보였다(표본 잠금을 지울 조건).
    fn clean(&self) -> bool {
        self.left.is_empty()
            && self
                .residue
                .as_ref()
                .is_ok_and(|r| r.aces.is_empty() && r.bound.is_empty() && r.unbound.is_empty())
    }
}

/// lifecycle-fault controller(plan §2-20 f·§2-22 a·b, spec §6). 첫 표본 전에 manifest의 `lifecycle-fault-host` 항목을
/// 확인하고, 자기 이미지를 고정 인자(`conformance --case lifecycle-fault-host`, 같은 manifest)로만 Host 소유
/// kill-on-close Job 안에 띄워, 컴파일된 단계(STAGES)마다 1회와 launcher 생성 뒤 0–49 ms 무작위 지연 3회 Host를
/// 끝낸다. 표본마다 kill 전에 표본 잠금을 쓰고, 프로세스 잔존과 spec §6 (3)(4) snapshot 차이를 구조화해 보고한다.
/// 끝나면 남은 표본을 주 잠금에 덧붙인 뒤에만 표본 잠금을 지운다. launcher 내부 창의 정확한 주입은 Release에 fault
/// hook이 없으므로 늘 blocked 하위 항목이다.
fn lifecycle_controller(case: &Case, covers: Json, probe: Json, manifest: &str) -> ExitCode {
    let list = |items: &[&str]| Json::Array(items.iter().map(|i| text(*i)).collect());
    let mut store = match latch::Dir::runs() {
        Ok(store) => store,
        Err(e) => {
            let rest = vec![
                ("probe", probe),
                ("cleanup_latch_error", text(redact_io(&e))),
            ];
            return emit(report(case, covers, "blocked", rest), 3);
        }
    };
    let samples = controller_samples(read_manifest(manifest), |n, stage, delay| {
        // plan §2-26 a: 신호 뒤에는 Host(와 그 Worker)를 더 띄우지 않는다. 띄우지 않은 표본은 blocked다.
        if control::signalled() {
            return Sample::new(stage, delay);
        }
        let mut ops = HostOps {
            manifest,
            child: None,
            events: None,
            admitted: None,
            stdout: None,
            note: None,
            launchers: Vec::new(),
        };
        kill_sample(&mut ops, &mut store, n, stage, delay)
    });
    let samples = match samples {
        Ok(samples) => samples,
        Err(reason) => {
            let rest = vec![
                ("probe", probe),
                ("preflight", text(reason)),
                ("samples", Json::Array(Vec::new())),
            ];
            return emit(report(case, covers, "blocked", rest), 3);
        }
    };
    let folded = fold_samples(&mut store, &samples);
    let verdict = controller_verdict(&samples);
    let cleanup_failed = folded.is_err() || samples.iter().any(|s| s.latch_error.is_some());
    let code = controller_code(verdict, cleanup_failed);
    emit(
        report(
            case,
            covers,
            verdict,
            vec![
                ("probe", probe),
                ("blocked_subitems", list(&blocked_subitems(case, &[]))),
                ("limitations", list(limitations(case.id))),
                (
                    "cleanup_latch",
                    obj(vec![
                        (
                            "folded",
                            folded.as_ref().map_or_else(
                                |e| text(redact_io(e)),
                                |n| Json::Number(n.to_string()),
                            ),
                        ),
                        (
                            "cleanup_failed",
                            if cleanup_failed {
                                text(ErrorCode::CleanupFailed.as_str())
                            } else {
                                Json::Null
                            },
                        ),
                    ]),
                ),
                (
                    "samples",
                    Json::Array(samples.iter().map(sample_json).collect()),
                ),
            ],
        ),
        code,
    )
}

/// plan §2-22 b: 첫 표본 전에 manifest의 `lifecycle-fault-host` 항목을 읽는다. 없거나 맞지 않으면 Host를 하나도
/// 띄우지 않고 사유를 돌려준다. 그 뒤 컴파일된 단계마다 1회와 무작위 지연 3회 표본을 차례로 돈다.
fn controller_samples(
    manifest: Result<Vec<u8>, &'static str>,
    mut sample: impl FnMut(usize, &'static str, u64) -> Sample,
) -> Result<Vec<Sample>, &'static str> {
    manifest.and_then(|bytes| load(&bytes, "lifecycle-fault-host"))?;
    let mut plan: Vec<(&'static str, u64)> = STAGES.iter().map(|s| (*s, 0)).collect();
    plan.extend(
        (0..LAUNCHER_SAMPLES).map(|_| (STAGES[0], RandomState::new().build_hasher().finish() % 50)),
    );
    Ok(plan
        .into_iter()
        .enumerate()
        .map(|(n, (stage, delay))| sample(n, stage, delay))
        .collect())
}

/// plan §2-22 a: 모든 표본 뒤, 남은 표본 잠금(잔존·snapshot 실패·묶지 못함, 스스로 끝난 Host의 비Verified 회수 포함)과
/// 잠금을 쓰지 못한 표본을 주 잠금에 먼저 덧붙이고, 그게 성공한 뒤에만 이 controller가 쓴 표본 잠금 파일만 지운다.
/// Host나 남이 쓴 표본 잠금은 줄로 덧붙이되 파일은 남긴다. 덧붙인 줄 수를 돌려준다.
fn fold_samples(store: &mut impl latch::Store, samples: &[Sample]) -> io::Result<usize> {
    let names: Vec<String> = store
        .names()?
        .into_iter()
        .filter(|n| {
            n.get(..latch::SAMPLE_PREFIX.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(latch::SAMPLE_PREFIX))
        })
        .collect();
    let bound = |s: &Sample, name: &str| {
        s.latch.as_deref() == Some(name)
            || s.run_id
                .as_ref()
                .is_some_and(|r| latch::sample_name(r.as_str()) == name)
    };
    let rank = |name: &str| {
        let bad = samples
            .iter()
            .any(|s| bound(s, name) && sample_verdict(s) == "mismatched");
        if bad { "Failed" } else { "Unknown" }
    };
    let mut entries: Vec<(String, &str)> = names
        .iter()
        .map(|n| (n[latch::SAMPLE_PREFIX.len()..].to_owned(), rank(n)))
        .collect();
    for (n, s) in samples.iter().enumerate() {
        if s.latch_error.is_some() {
            entries.push((format!("ctl-{n}"), "Unknown"));
        }
    }
    let own: Vec<String> = names
        .into_iter()
        .filter(|n| {
            samples
                .iter()
                .any(|s| s.latch.as_deref() == Some(n.as_str()))
        })
        .collect();
    latch::fold(store, &entries, &own)?;
    Ok(entries.len())
}

/// 표본 판정: 프로세스·(3) ACE·묶인 (4) 키 잔존은 mismatched, Host가 kill 전에 끝났거나 단계에 닿지 않았거나 관측하지
/// 못한 프로세스·생성 시각·snapshot 읽기 실패·묶을 수 없는 새 키·표본 잠금을 쓰지 못함·묶을 수 없는 새 잠금은 blocked다.
fn sample_verdict(s: &Sample) -> &'static str {
    let residue = s.residue.as_ref().ok();
    if s.left.iter().any(|(_, _, why)| *why == "alive")
        || residue.is_some_and(|r| !r.aces.is_empty() || !r.bound.is_empty())
    {
        return "mismatched";
    }
    if !s.reached
        || !s.alive
        || s.recorded.iter().any(|(_, created)| *created == 0)
        || !s.left.is_empty()
        || residue.is_none_or(|r| !r.unbound.is_empty())
        || s.latch_error.is_some()
        || !s.foreign_latches.is_empty()
    {
        return "blocked";
    }
    "matched"
}

/// Case aggregate: the worst sample verdict. The precise injection inside the launcher window is excluded by design
/// ([`INJECTION_EXCLUDED`]) and does not change it; an empty sample list is blocked.
fn controller_verdict(samples: &[Sample]) -> &'static str {
    if samples.is_empty() {
        return "blocked";
    }
    samples
        .iter()
        .fold("matched", |v, s| worse(v, Some(sample_verdict(s))))
}

fn sample_json(s: &Sample) -> Json {
    let n = |v: u64| Json::Number(v.to_string());
    let pairs = |items: &[(String, String)], a: &str, b: &str| {
        Json::Array(
            items
                .iter()
                .map(|(x, y)| obj(vec![(a, text(x.as_str())), (b, text(y.as_str()))]))
                .collect(),
        )
    };
    let names = |items: &[String]| Json::Array(items.iter().map(|i| text(i.as_str())).collect());
    let opt = |v: Option<&str>| v.map_or(Json::Null, text);
    let (aces, bound, unbound, error) = match &s.residue {
        Ok(r) => (
            pairs(&r.aces, "path", "ace"),
            names(&r.bound),
            names(&r.unbound),
            Json::Null,
        ),
        Err(e) => (Json::Null, Json::Null, Json::Null, text(e.as_str())),
    };
    obj(vec![
        ("stage", text(s.stage)),
        ("delay_ms", n(s.delay_ms)),
        ("reached", Json::Bool(s.reached)),
        ("host_alive_at_kill", Json::Bool(s.alive)),
        ("run_id", opt(s.run_id.as_ref().map(RunId::as_str))),
        ("last_stage", opt(s.last_stage)),
        ("host_exit", s.host_exit.map_or(Json::Null, |c| n(c.into()))),
        (
            "recorded",
            Json::Array(
                s.recorded
                    .iter()
                    .map(|(pid, created)| {
                        obj(vec![("pid", n((*pid).into())), ("created", n(*created))])
                    })
                    .collect(),
            ),
        ),
        (
            "left",
            Json::Array(
                s.left
                    .iter()
                    .map(|(pid, created, why)| {
                        obj(vec![
                            ("pid", n((*pid).into())),
                            ("created", n(*created)),
                            ("state", text(*why)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("new_container_aces", aces),
        ("bound_keys", bound),
        ("unbound_keys", unbound),
        ("snapshot_error", error),
        ("latch", opt(s.latch.as_deref())),
        ("latch_error", opt(s.latch_error.as_deref())),
        ("latch_removed", Json::Bool(s.latch_removed)),
        ("foreign_latches", names(&s.foreign_latches)),
        ("host_summary", s.host_summary.clone()),
        ("host_summary_reason", opt(s.host_summary_reason)),
        ("host_output_truncated", Json::Bool(s.host_output_truncated)),
        ("host_stderr", opt(s.host_stderr.as_deref())),
        ("verdict", text(sample_verdict(s))),
    ])
}

/// snapshot 하나의 예산(plan §2-22 a). 넘으면 잔존 없음의 증명이 아니다.
const SNAPSHOT_BUDGET: Duration = Duration::from_secs(5);

/// 표본 Host 표준 입출력: stdin(go)·stdout(보고서)·stderr(admitted·단계 사건) 모두 pipe다(plan §2-23 f·§2-28).
const SAMPLE_PIPES: [bool; 3] = [true; 3];
/// 표본 Host stdout에서 남기는 앞부분(plan §2-28). 넘는 부분도 EOF까지 읽어 버린다.
const HOST_OUTPUT_KEEP: usize = 256 * 1024;
/// host_summary로 복사하는 자식 Host 보고서 필드(plan §2-28). refusal은 code·stage만 복사한다.
const SUMMARY_FIELDS: [&str; 7] = [
    "verdict",
    "refusal",
    "admission",
    "stale_runs_removed",
    "stale_runs_failed",
    "orphans",
    "cleanup_latch",
];
/// host_stderr에 남기는 줄의 고정 접두사와 길이 상한(plan §2-28).
const STDERR_PREFIX: &str = "PolicyNotEnforceable: ";
const STDERR_KEEP: usize = 160;

/// stdout 읽기 결과: (남긴 앞부분, 잘림) 또는 받지 못한 사유.
type Drained = Result<(Vec<u8>, bool), &'static str>;
/// 자식 Host 출력: stdout 읽기 결과와 stderr 첫 다른 줄의 기록.
type HostOutput = (Drained, Option<String>);

/// input을 EOF까지 읽어 처음 keep 바이트만 남긴다(plan §2-28). 상한에서 읽기를 멈추지 않아 Host가 쓰기에서 막히지
/// 않는다. (남긴 바이트, 넘는 부분을 버림). 읽기 오류는 깨끗한 EOF가 아니므로 `read_error`다.
fn drain(mut input: impl Read, keep: usize) -> Drained {
    let (mut kept, mut truncated, mut buf) = (Vec::new(), false, [0u8; 8192]);
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = keep - kept.len();
                kept.extend_from_slice(&buf[..n.min(room)]);
                truncated |= n > room;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err("read_error"),
        }
    }
    Ok((kept, truncated))
}

/// 전용 스레드로 [`drain`]하고 결과를 EOF 뒤에 한 번 보낸다.
fn spawn_drain(input: impl Read + Send + 'static) -> mpsc::Receiver<Drained> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(drain(input, HOST_OUTPUT_KEEP));
    });
    rx
}

/// 읽기 스레드 결과를 limit까지 기다린다(plan §2-28). 넘으면 `drain_timeout`이다.
fn joined(rx: &mpsc::Receiver<Drained>, limit: Duration) -> Drained {
    rx.recv_timeout(limit).unwrap_or_else(|e| match e {
        mpsc::RecvTimeoutError::Timeout => Err("drain_timeout"),
        mpsc::RecvTimeoutError::Disconnected => Err("no_output"),
    })
}

/// 자식 Host 보고서를 프로토콜 codec으로 파싱해 [`SUMMARY_FIELDS`]만 복사한다(plan §2-28). 출력이 없거나 파싱되지
/// 않으면 null과 사유다.
fn host_summary(stdout: Drained) -> (Json, Option<&'static str>) {
    let bytes = match stdout {
        Ok((bytes, _)) => bytes,
        Err(why) => return (Json::Null, Some(why)),
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return (Json::Null, Some("no_output"));
    }
    let report = parse(&bytes);
    let Ok(Json::Object(pairs)) = &report else {
        return (Json::Null, Some("unparsable"));
    };
    let kept = pairs
        .iter()
        .filter(|(k, _)| SUMMARY_FIELDS.contains(&k.as_str()))
        .map(|(k, v)| {
            let v = match (k.as_str(), v) {
                ("refusal", Json::Object(r)) => Json::Object(
                    r.iter()
                        .filter(|(f, _)| f == "code" || f == "stage")
                        .cloned()
                        .collect(),
                ),
                ("refusal", _) => Json::Null,
                _ => v.clone(),
            };
            (k.clone(), v)
        })
        .collect();
    (Json::Object(kept), None)
}

/// stderr의 `admitted`·단계 줄이 아닌 첫 줄 기록(plan §2-28): [`STDERR_PREFIX`]로 시작할 때만 160자 ASCII로 자르고
/// (ASCII 밖·제어 문자는 `?`), 그 밖은 `other`다.
fn stderr_note(line: &str) -> String {
    if !line.starts_with(STDERR_PREFIX) {
        return "other".to_owned();
    }
    line.chars()
        .take(STDERR_KEEP)
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// 표본 하나의 OS 연산. 실제는 [`HostOps`], C-12는 순서를 기록하는 가짜다.
trait SampleOps {
    /// Host 시작 전 snapshot.
    fn before(&mut self) -> io::Result<Snapshot>;
    /// 자식 Host를 생성 때부터 kill-on-close Job 안에 만든다(plan §2-22 d). 못 만들면 오류다.
    fn spawn(&mut self) -> io::Result<()>;
    /// until까지 자식 Host의 [`ADMITTED`] 줄을 기다린다(plan §2-23 f).
    fn admitted(&mut self, until: Instant) -> bool;
    /// 자식 Host에 go 바이트 하나를 보낸다.
    fn go(&mut self) -> io::Result<()>;
    /// until까지 다음 단계 사건(단계, run ID, (PID, 생성 시각)). 없으면 None.
    fn event(&mut self, until: Instant) -> Option<StageEvent>;
    fn pause(&mut self, time: Duration);
    fn alive(&mut self) -> bool;
    /// 자식 Host 하나만 끝낸다. Job은 건드리지 않는다.
    fn kill(&mut self);
    /// limit까지 기다린 자식 Host 종료 코드.
    fn exit_code(&mut self, limit: Duration) -> Option<u32>;
    /// until까지 기다린 자식 Host 출력(plan §2-28): stdout 읽기 스레드 결과와 stderr 첫 다른 줄의 기록.
    fn output(&mut self, until: Instant) -> HostOutput;
    /// 회수 deadline 안에 사라지지 않았거나 관측하지 못한 프로세스.
    fn survivors(&mut self, recorded: &[(u32, u64)]) -> Vec<(u32, u64, &'static str)>;
    /// 기록된 프로세스가 모두 사라졌는가.
    fn gone(&mut self, recorded: &[(u32, u64)]) -> bool;
    /// Host 시작 전 값과 비교한 snapshot 차이.
    fn after(&mut self, before: &Snapshot) -> io::Result<Residue>;
    /// 자식 Host의 Job을 닫는다(남은 자손도 끝난다).
    fn close(&mut self);
}

/// 표본 하나(plan §2-20 f·§2-22 a·b·§2-23 f): Host 시작 전 snapshot → Host 생성(Job 안) → 자식의 `admitted`(잠금 확인
/// 통과) → 표본 잠금 쓰기(실패하면 go 없이 자식을 끝내 blocked) → go → 단계 사건(과 지연) → 자식 Host만 끝냄 → 종료 코드와 출력 기록(plan §2-28) → 회수 deadline 안의 잔존 관측 → 회수 창이 끝나 기록된
/// 프로세스가 사라진 뒤 snapshot(예산 5초) → 그 뒤에만 Job 닫기 → 잔존 없음이고 묶을 수 없는 새 잠금이 없을 때만
/// 표본 잠금 지우기.
fn kill_sample(
    ops: &mut impl SampleOps,
    store: &mut impl latch::Store,
    n: usize,
    stage: &'static str,
    delay_ms: u64,
) -> Sample {
    let mut sample = Sample::new(stage, delay_ms);
    let before = match ops.before() {
        Ok(before) => before,
        Err(e) => {
            sample.residue = Err(format!("before: {}", redact_io(&e)));
            return sample;
        }
    };
    let latches_before = latch::latched(store).unwrap_or_default();
    if let Err(e) = ops.spawn() {
        sample.residue = Err(format!("host not created in a host job: {}", redact_io(&e)));
        return sample;
    }
    let until = Instant::now() + HARNESS_CAP;
    // 자식은 자기 잠금 확인을 통과한 뒤 아무것도 만들기 전에 admitted를 내고 go를 기다린다. 그 전에 표본 잠금을 쓰면
    // 자식의 잠금 확인이 거부한다(2026-12-09 관측). admitted가 없으면 잠금 없이 blocked다.
    if !ops.admitted(until) {
        end_child(ops, &mut sample);
        sample.residue = Err("host not admitted; no sample latch written".to_owned());
        return sample;
    }
    // go 전에 표본 잠금을 디스크에 쓰고 표본 끝까지 이 이름을 쓴다. 단계 사건을 기다리는 동안 controller가 죽어도
    // 잠금이 남고, go 전에 죽으면 자식은 Job으로 끝나며 만든 것이 없다. 쓰지 못하면 go 없이 자식을 끝내 blocked다.
    let name = latch::sample_name(&format!("ctl-{n}"));
    let ours = latch::line(&format!("ctl-{n}"), "Unknown", latch::now());
    if let Err(e) = store.append(&name, &ours) {
        sample.latch_error = Some(redact_io(&e));
        end_child(ops, &mut sample);
        sample.residue = Err("sample latch not written; no go sent".to_owned());
        return sample;
    }
    sample.latch = Some(name.clone());
    if let Err(e) = ops.go() {
        end_child(ops, &mut sample);
        sample.residue = Err(format!("go not delivered: {}", redact_io(&e)));
        return sample;
    }
    while let Some((stage_name, run_id, procs)) = ops.event(until) {
        sample.last_stage = Some(stage_name);
        sample.run_id = Some(run_id);
        for p in procs {
            if !sample.recorded.contains(&p) {
                sample.recorded.push(p);
            }
        }
        if stage_name == stage {
            sample.reached = true;
            break;
        }
    }
    ops.pause(Duration::from_millis(delay_ms));
    sample.alive = ops.alive();
    let killed = Instant::now();
    ops.kill();
    sample.host_exit = ops.exit_code(REAP_WINDOW);
    // 읽기 스레드 join은 이미 기다리는 회수 창 안에서만 한다(plan §2-28).
    sample.record_output(ops.output(killed + REAP_WINDOW));
    sample.left = ops.survivors(&sample.recorded);
    // 회수 창이 끝나고 기록된 프로세스가 사라진 뒤에만 snapshot을 본다.
    ops.pause((killed + REAP_WINDOW).saturating_duration_since(Instant::now()));
    sample.residue = if ops.gone(&sample.recorded) {
        let started = Instant::now();
        let residue = ops
            .after(&before)
            .map_err(|e| format!("after: {}", redact_io(&e)));
        if started.elapsed() > SNAPSHOT_BUDGET {
            Err("snapshot exceeded its 5 s budget".to_owned())
        } else {
            residue
        }
    } else {
        Err("recorded process still present after the reap window".to_owned())
    };
    // 회수 창 확인과 snapshot이 끝난 뒤에만 Job을 닫는다.
    ops.close();
    // 이 표본의 Host가 자기 회수 규칙으로 쓴 `lf-<RUN_ID>`는 이 표본에 묶인다. 그 밖의 새 잠금은 묶을 수 없다.
    let host_latch = sample
        .run_id
        .as_ref()
        .map(|r| latch::sample_name(r.as_str()));
    sample.foreign_latches = latch::latched(store)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| *l != name && Some(l) != host_latch.as_ref() && !latches_before.contains(l))
        .collect();
    if sample.clean() && sample.foreign_latches.is_empty() {
        sample.latch_removed = latch::release(store, &name, &ours);
    }
    sample
}

/// go 전에 멈춘 표본: 자식 Host를 끝내고 종료 코드와 출력(plan §2-28)을 남긴 뒤 Job을 닫는다.
fn end_child(ops: &mut impl SampleOps, sample: &mut Sample) {
    let killed = Instant::now();
    ops.kill();
    sample.host_exit = ops.exit_code(REAP_WINDOW);
    sample.record_output(ops.output(killed + REAP_WINDOW));
    ops.close();
}

/// 실제 표본 연산: 자기 이미지를 고정 인자로 Host 소유 kill-on-close Job 안에 띄우고 그 stderr 단계 사건과 stdout
/// 보고서(plan §2-28)를 읽는다.
struct HostOps<'a> {
    manifest: &'a str,
    child: Option<JobChild>,
    events: Option<mpsc::Receiver<StageEvent>>,
    admitted: Option<mpsc::Receiver<()>>,
    /// stdout 읽기 스레드 결과(plan §2-28).
    stdout: Option<mpsc::Receiver<Drained>>,
    /// stderr 첫 다른 줄의 기록.
    note: Option<mpsc::Receiver<String>>,
    launchers: Vec<Launcher>,
}

impl SampleOps for HostOps<'_> {
    fn before(&mut self) -> io::Result<Snapshot> {
        snapshot(None)
    }

    fn spawn(&mut self) -> io::Result<()> {
        let exe = std::env::current_exe()?;
        let args = [
            "conformance",
            "--case",
            "lifecycle-fault-host",
            "--manifest",
            self.manifest,
        ];
        let mut child = spawn_in_job(&exe, &args, SAMPLE_PIPES, &[])?;
        let (tx, rx) = mpsc::channel();
        let (admit_tx, admit_rx) = mpsc::channel();
        let (note_tx, note_rx) = mpsc::channel();
        if let Some(stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut noted = false;
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if line == ADMITTED {
                        let _ = admit_tx.send(());
                    } else if let Some(event) = parse_stage_line(&line) {
                        let _ = tx.send(event);
                    } else if !noted {
                        noted = true;
                        let _ = note_tx.send(stderr_note(&line));
                    }
                }
            });
        }
        self.stdout = child.stdout.take().map(spawn_drain);
        self.child = Some(child);
        self.events = Some(rx);
        self.admitted = Some(admit_rx);
        self.note = Some(note_rx);
        Ok(())
    }

    fn admitted(&mut self, until: Instant) -> bool {
        self.admitted.as_ref().is_some_and(|rx| {
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .is_ok()
        })
    }

    fn go(&mut self) -> io::Result<()> {
        let stdin = self
            .child
            .as_mut()
            .and_then(|c| c.stdin.as_mut())
            .ok_or(io::ErrorKind::BrokenPipe)?;
        stdin.write_all(&[GO])?;
        stdin.flush()
    }

    fn event(&mut self, until: Instant) -> Option<StageEvent> {
        let event = self
            .events
            .as_ref()?
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .ok()?;
        // 단계 사건마다 launcher가 첫 항목이다(stage 순서: launcher, worker).
        if let Some(&(pid, created)) = event.2.first()
            && !self.launchers.iter().any(|l| (l.0, l.1) == (pid, created))
        {
            // 기록할 때 열어 같은 생성 시각인지 확인한 핸들만 남긴다(나중의 종료 시각 조회용).
            let handle = observe_process(pid)
                .ok()
                .flatten()
                .filter(|h| process_state(h).is_ok_and(|(start, _)| start == created));
            self.launchers.push((pid, created, handle));
        }
        Some(event)
    }

    fn pause(&mut self, time: Duration) {
        thread::sleep(time);
    }

    fn alive(&mut self) -> bool {
        self.child.as_ref().is_some_and(|c| c.try_wait().is_none())
    }

    fn kill(&mut self) {
        if let Some(child) = &self.child {
            let _ = child.kill();
        }
    }

    fn exit_code(&mut self, limit: Duration) -> Option<u32> {
        self.child.as_ref()?.wait(limit)
    }

    fn output(&mut self, until: Instant) -> HostOutput {
        let left = || until.saturating_duration_since(Instant::now());
        let stdout = self
            .stdout
            .as_ref()
            .map_or(Err("no_output"), |rx| joined(rx, left()));
        let note = self
            .note
            .as_ref()
            .and_then(|rx| rx.recv_timeout(left()).ok());
        (stdout, note)
    }

    fn survivors(&mut self, recorded: &[(u32, u64)]) -> Vec<(u32, u64, &'static str)> {
        survivors(recorded, &self.launchers)
    }

    fn gone(&mut self, recorded: &[(u32, u64)]) -> bool {
        recorded
            .iter()
            .all(|&(pid, created)| matches!(same_process(pid, created), Ok(false)))
    }

    fn after(&mut self, before: &Snapshot) -> io::Result<Residue> {
        snapshot(Some(&before.runs))
            .and_then(|after| residue(before, &after, app_container_moniker))
    }

    fn close(&mut self) {
        self.child = None;
    }
}

/// 지금의 snapshot. prior(Host 시작 전 실행 디렉터리 이름)가 있으면 그 뒤 새로 생긴 실행 디렉터리의 ACE도 읽는다.
fn snapshot(prior: Option<&BTreeSet<String>>) -> io::Result<Snapshot> {
    let image = worker_image()?;
    let dir = image
        .parent()
        .ok_or_else(|| io::Error::other("image has no directory"))?;
    let runs_dir = state_root().map_err(io::Error::other)?.join("runs");
    let runs: BTreeSet<String> = match fs::read_dir(&runs_dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeSet::new(),
        entries => entries?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<_>>()?,
    };
    let mut aces = BTreeMap::new();
    aces.insert("image_dir".to_owned(), container_aces(dir)?);
    aces.insert("worker_image".to_owned(), container_aces(&image)?);
    for name in prior.map_or_else(Vec::new, |p| runs.difference(p).collect()) {
        aces.insert(format!("run:{name}"), container_aces(&runs_dir.join(name))?);
    }
    let (mappings, storage) = app_container_names()?;
    Ok(Snapshot {
        aces,
        runs,
        mappings,
        storage,
    })
}

/// 표본 잔존(spec §6, plan §2-20 f): (3) 새 컨테이너별 AppContainer SID ACE([`container_sid`], 상속될 수 있는 그룹 SID 제외), (4) 새 `Mappings\<SID>` 중 SID가 그 ACE SID와 같은 키와 그
/// Moniker 값의 새 `Storage` 키. moniker 이름 규칙은 쓰지 않고 SID로만 묶는다. 그 밖의 새 키는 다른 AppContainer
/// 앱 것일 수 있어 unbound다. moniker는 묶인 `Mappings\<SID>`의 Moniker 값을 읽는다(없으면 None).
fn residue(
    before: &Snapshot,
    after: &Snapshot,
    moniker: impl Fn(&str) -> io::Result<Option<String>>,
) -> io::Result<Residue> {
    let empty = BTreeSet::new();
    let aces: Vec<(String, String)> = after
        .aces
        .iter()
        .flat_map(|(path, now)| {
            let old = before.aces.get(path).unwrap_or(&empty);
            now.difference(old)
                .filter(|ace| ace.split(':').nth(1).is_some_and(container_sid))
                .map(move |ace| (path.clone(), ace.clone()))
        })
        .collect();
    let sids: BTreeSet<String> = aces
        .iter()
        .filter_map(|(_, ace)| ace.split(':').nth(1))
        .map(str::to_ascii_lowercase)
        .collect();
    let mut out = Residue {
        aces,
        ..Residue::default()
    };
    let mut monikers = BTreeSet::new();
    for sid in after.mappings.difference(&before.mappings) {
        if sids.contains(sid) {
            out.bound.push(format!(r"Mappings\{sid}"));
            monikers.extend(moniker(sid)?);
        } else {
            out.unbound.push(format!(r"Mappings\{sid}"));
        }
    }
    for name in after.storage.difference(&before.storage) {
        let key = format!(r"Storage\{name}");
        if monikers.contains(name) {
            out.bound.push(key);
        } else {
            out.unbound.push(key);
        }
    }
    Ok(out)
}

/// 컨테이너별 AppContainer SID(`S-1-15-2-` 뒤 10진 하위 권한 정확히 7개)인가. 새 실행 디렉터리가 상속받을 수 있는
/// 그룹 SID S-1-15-2-1(ALL APPLICATION PACKAGES)·S-1-15-2-2(ALL RESTRICTED APPLICATION PACKAGES)는 아니다.
fn container_sid(sid: &str) -> bool {
    let Some(rest) = sid
        .get(..9)
        .filter(|p| p.eq_ignore_ascii_case("S-1-15-2-"))
        .and(sid.get(9..))
    else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() == 7
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// 같은 PID·생성 시각으로 살아 있는가. 조회 권한으로만 연다. 관측할 수 없으면 오류다.
fn same_process(pid: u32, created: u64) -> io::Result<bool> {
    match observe_process(pid)? {
        Some(handle) => process_state(&handle).map(|state| state == (created, None)),
        None => Ok(false),
    }
}

/// 자식으로 셀 생성 시각의 상한: launcher가 끝났으면 그 종료 시각, 돌거나 핸들이 없으면 상한 없음.
fn launcher_end(launcher: &Launcher) -> u64 {
    match launcher.2.as_ref().map(process_state) {
        Some(Ok((_, Some(exited)))) => exited,
        _ => u64::MAX,
    }
}

/// 기록된 launcher의 자식: 부모 PID가 launcher이고 launcher 생성 뒤·종료 전에 생긴 프로세스(PID·생성 시각).
/// 단계 사건으로 기록되기 전의 Worker를 찾는다. 종료 시각 상한은 PID 재사용으로 생긴 무관한 프로세스를 거른다.
fn children_of(launchers: &[Launcher]) -> io::Result<Vec<(u32, u64)>> {
    let mut found = Vec::new();
    for (pid, parent) in process_parents()? {
        if let Some(launcher) = launchers.iter().find(|l| l.0 == parent)
            && let Some(child) = observe_process(pid)?
        {
            let (created, _) = process_state(&child)?;
            if created >= launcher.1 && created < launcher_end(launcher) {
                found.push((pid, created));
            }
        }
    }
    Ok(found)
}

/// 회수 deadline 안에 사라지지 않았거나 관측할 수 없는 프로세스. 매 회 기록된 launcher의 자식을 다시 찾아 더한다.
/// 남은 것 중 단계 사건으로 기록된 것만 controller가 끝낸다(독립 중단). 찾은 자식은 끝내지 않고 보고만 한다.
fn survivors(recorded: &[(u32, u64)], launchers: &[Launcher]) -> Vec<(u32, u64, &'static str)> {
    let until = Instant::now() + REAP_WINDOW;
    let mut seen: Vec<(u32, u64)> = recorded.to_vec();
    loop {
        let mut left: Vec<(u32, u64, &'static str)> = Vec::new();
        match children_of(launchers) {
            Ok(children) => {
                for child in children {
                    if !seen.contains(&child) {
                        seen.push(child);
                    }
                }
            }
            Err(_) => left.push((0, 0, "child scan unavailable")),
        }
        for &(pid, created) in &seen {
            match same_process(pid, created) {
                Ok(false) => {}
                Ok(true) => left.push((pid, created, "alive")),
                Err(_) => left.push((pid, created, "unobservable")),
            }
        }
        if left.is_empty() || Instant::now() >= until {
            for &(pid, created, why) in &left {
                if why == "alive" && recorded.contains(&(pid, created)) {
                    stop_recorded(pid, created);
                }
            }
            return left;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codemode_protocol::Output;

    /// plan §2-13: launcher→Host→CLI 오류 경로에 합성 경로 marker를 흘려도 CLI·doctor·conformance 출력 문자열과
    /// IPC `ErrorBody` 어디에도 나타나지 않는다(코드와 가린 요약만 나간다).
    #[test]
    fn mdns_round_robin_reads_every_socket_while_one_stays_busy() {
        let mut worker_waiting = true;
        let mut next = round_robin(vec![4, 6], |family: &i32| {
            if *family == 4 {
                Some("control".to_owned())
            } else {
                worker_waiting.then(|| {
                    worker_waiting = false;
                    "worker".to_owned()
                })
            }
        });
        let seen: Vec<_> = (0..4).filter_map(|_| next()).collect();
        assert!(seen.contains(&"worker".to_owned()), "{seen:?}");
        assert_eq!(
            round_robin(Vec::<i32>::new(), |_| Some(String::new()))(),
            None
        );
    }

    #[test]
    fn mdns_interface_selection_names_each_interface_exactly() {
        assert_eq!(net_os::ipv4_index_addr(1), Some(Ipv4Addr::new(0, 0, 0, 1)));
        assert_eq!(
            net_os::ipv4_index_addr(257),
            Some(Ipv4Addr::new(0, 0, 1, 1))
        );
        assert_eq!(net_os::ipv4_index_addr(0), None);
        assert_eq!(net_os::ipv4_index_addr(1 << 24), None);
        let (up, down, no_mcast, v4, v6) = (1, 2, 0x10, 0x80, 0x100);
        assert_eq!(net_os::mdns_eligible(v4 | v6, up), (true, true));
        assert_eq!(net_os::mdns_eligible(v4, up), (true, false));
        assert_eq!(net_os::mdns_eligible(v6, up), (false, true));
        assert_eq!(net_os::mdns_eligible(v4 | v6, down), (false, false));
        assert_eq!(
            net_os::mdns_eligible(v4 | v6 | no_mcast, up),
            (false, false)
        );
        assert_eq!(net_os::mdns_eligible(0, up), (false, false));
    }

    #[test]
    fn error_detail_never_reaches_cli_output_or_error_body() {
        use codemode_sandbox::windows::{MxcFacts, redact_sdk_error};

        let marker = r"C:\Users\synthetic-marker-5b1e\denied\policy-path";
        let detail = format!("policy failure: cannot deny {marker}");
        let io_error = || io::Error::other(detail.clone());
        let rendered = |json: Json| String::from_utf8(json.to_bytes().unwrap()).unwrap();
        let mut outputs = vec![
            rendered(subtree_json(Err(io_error()))),
            rendered(orphans_json(Err(io_error()))),
            rendered(crate::doctor::mxc_json(&MxcFacts {
                psec_api_present: false,
                deny_paths: false,
                tier: None,
                error: Some(redact_sdk_error(&detail)),
            })),
        ];
        // Host 오류: 분류 오류와 wire 오류가 만드는 ErrorBody.
        let run_id = codemode_protocol::RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let mut session = HostSession::new(run_id, Profile::CONFORMANCE);
        for code in [
            ErrorCode::PolicyNotEnforceable,
            ErrorCode::IsolationSetupFailed,
            ErrorCode::VerificationFailed,
        ] {
            refuse(
                &mut session,
                SandboxError {
                    code,
                    stage: Stage::Bootstrapping,
                    limit: None,
                },
            );
        }
        session.fail(wire_error(WireError::Schema("hello"), Stage::Running));
        outputs.push(rendered(shape(
            "smoke",
            session.finish(Cleanup::Unknown),
            None,
            Json::Null,
        )));
        for output in &outputs {
            assert!(!output.contains(marker), "{output}");
            assert!(!output.contains("synthetic"), "{output}");
        }
        // 가린 요약은 남아 진단에 쓸 수 있다.
        assert!(outputs[0].contains("io-error:Other"), "{}", outputs[0]);
    }

    const H1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    fn quoted(items: &[&str]) -> String {
        let items: Vec<String> = items.iter().map(|i| format!("\"{i}\"")).collect();
        items.join(",")
    }

    /// 컴파일된 목록과 같은 manifest. 실제 .local/config 파일과 같은 형식이다.
    fn manifest(edit: impl Fn(&mut String)) -> Vec<u8> {
        let cases: Vec<String> = CASES
            .iter()
            .map(|c| {
                let fixtures: Vec<String> = c
                    .fixtures
                    .iter()
                    .map(|(id, want)| {
                        let caps: Vec<String> = caps(id)
                            .iter()
                            .map(|(k, v)| format!(r#""{k}":{v}"#))
                            .collect();
                        format!(
                            r#"{{"id":"{id}","expected":{{"conformance":"{want}"}},"caps":{{{}}}}}"#,
                            caps.join(",")
                        )
                    })
                    .collect();
                format!(
                    r#"{{"id":"{}","gates":[{}],"covers":["plan-4 §7 {}"],"receivers":[{}],"fixtures":[{}]}}"#,
                    c.id,
                    quoted(c.gates),
                    c.id,
                    quoted(c.receivers),
                    fixtures.join(",")
                )
            })
            .collect();
        let mut text = format!(
            r#"{{"version":2,"images":{{"cli_sha256":"{H1}","worker_sha256":"{H2}"}},"cases":[{}]}}"#,
            cases.join(",")
        );
        edit(&mut text);
        text.into_bytes()
    }

    #[test]
    fn manifest_selects_only_compiled_cases() {
        for case in &CASES {
            let (found, covers, images) = load(&manifest(|_| {}), case.id).unwrap();
            assert_eq!(found.id, case.id);
            assert_eq!(images, [H1, H2]);
            assert_eq!(
                covers,
                Json::Array(vec![text(format!("plan-4 §7 {}", case.id))])
            );
        }
        assert_eq!(
            load(&manifest(|_| {}), "no-such-case").unwrap_err(),
            "case not listed exactly once"
        );
        let extra = manifest(|t| {
            *t = t.replacen(
                r#""cases":["#,
                r#""cases":[{"id":"no-such-case","gates":["N-03"],"covers":["x"],"fixtures":[]},"#,
                1,
            )
        });
        assert_eq!(
            load(&extra, "no-such-case").unwrap_err(),
            "case not implemented"
        );
    }

    #[test]
    fn real_manifest_shape_with_section_signs_is_accepted() {
        let entry = format!(
            r#"{{"version":2,"images":{{"cli_sha256":"{H1}","worker_sha256":"{H2}"}},"cases":[{{"id":"budget","gates":["N-06"],"covers":["spec-8 §11 N-06","plan-4 §7 budget"],"receivers":[],"fixtures":[{{"id":"budget-memory","expected":{{"conformance":"os_limit"}},"caps":{{"worker_hard_stop_ms":45000,"commit_cap_bytes":1140850688,"commit_step_bytes":16777216}}}},{{"id":"budget-output","expected":{{"conformance":"rejected"}},"caps":{{"output_overrun_bytes":4096,"worker_hard_stop_ms":45000}}}},{{"id":"budget-cpu","expected":{{"conformance":"os_limit"}},"caps":{{"cpu_burn_ms":10000,"worker_hard_stop_ms":45000}}}}]}}]}}"#
        );
        let (case, covers, _) = load(entry.as_bytes(), "budget").unwrap();
        assert_eq!(case.id, "budget");
        assert_eq!(
            covers,
            Json::Array(vec![text("spec-8 §11 N-06"), text("plan-4 §7 budget")])
        );
    }

    #[test]
    fn manifest_drift_paths_and_unknown_fields_are_refused() {
        let cases = [
            (
                r#""conformance":"denied""#,
                r#""conformance":"allowed""#,
                "manifest case differs from the compiled case",
            ),
            (
                r#""gates":["N-02"]"#,
                r#""gates":["N-02","N-04"]"#,
                "manifest case differs from the compiled case",
            ),
            (
                r#""id":"file-canary","expected""#,
                r#""id":"smoke","expected""#,
                "manifest case differs from the compiled case",
            ),
            (
                r#""covers":["plan-4 §7 file-canary"]"#,
                r#""covers":["C:\\Windows\\x.exe"]"#,
                "covers must be spec/plan row names",
            ),
            (
                r#""covers":["plan-4 §7 file-canary"]"#,
                r#""covers":["https://example.invalid"]"#,
                "covers must be spec/plan row names",
            ),
            (
                r#""covers":["plan-4 §7 file-canary"]"#,
                r#""covers":["x"],"image":"a.exe""#,
                "manifest case differs from the compiled case",
            ),
            (r#""version":2"#, r#""version":3"#, "manifest schema"),
        ];
        for (from, to, why) in cases {
            let bad = manifest(|t| *t = t.replacen(from, to, 1));
            assert_ne!(bad, manifest(|_| {}), "{from}");
            assert_eq!(load(&bad, "file-canary").unwrap_err(), why, "{to}");
        }
        // B-03 형식(expected.P0)과 해시·상한·receiver가 없는 version 1은 더 이상 받지 않는다.
        let v1 = br#"{"version":1,"cases":[{"id":"smoke","gates":["N-01","N-05","N-06"],"covers":["x"],"fixtures":[{"id":"smoke","expected":{"conformance":"completed"}}]}]}"#;
        assert_eq!(load(v1, "smoke").unwrap_err(), "manifest schema");
        let old = manifest(|t| *t = t.replace(r#""conformance":"#, r#""P0":"#));
        assert_eq!(
            load(&old, "file-canary").unwrap_err(),
            "manifest case differs from the compiled case"
        );
        let twice =
            manifest(|t| *t = t.replacen(r#""cases":["#, r#""cases":[{"id":"file-canary"},"#, 1));
        assert_eq!(
            load(&twice, "file-canary").unwrap_err(),
            "case not listed exactly once"
        );
    }

    /// plan §2-9: manifest는 이미지 해시·fixture별 자체 상한·고정 receiver 목록을 정확히 담아야 한다.
    #[test]
    fn manifest_requires_image_hashes_own_caps_and_fixed_receivers() {
        let refused = |from: &str, to: &str| {
            let bad = manifest(|t| *t = t.replacen(from, to, 1));
            assert_ne!(bad, manifest(|_| {}), "{from}");
            load(&bad, "network-loopback").unwrap_err()
        };
        let differs = "manifest case differs from the compiled case";
        let images = format!(r#""images":{{"cli_sha256":"{H1}","worker_sha256":"{H2}"}},"#);
        // 빠진 필드·모르는 필드·중복 필드.
        assert_eq!(refused(&images, ""), "manifest schema");
        assert_eq!(
            refused(r#""version":2,"#, r#""version":2,"extra":0,"#),
            "manifest schema"
        );
        assert_eq!(
            refused(
                r#""cli_sha256""#,
                &format!(r#""cli_sha256":"{H1}","cli_sha256""#)
            ),
            "manifest is not strict JSON"
        );
        assert_eq!(
            refused(&format!(r#","worker_sha256":"{H2}""#), ""),
            "manifest image hashes"
        );
        // 해시 형식: 소문자 16진수 64자.
        for bad in [&H1[..63], &"A".repeat(64), &format!("{}g", &H1[..63])] {
            assert_eq!(refused(H1, bad), "manifest image hashes", "{bad}");
        }
        // receiver 목록: 빠짐·순서·추가.
        // plan §2-29 c: loopback 4개 뒤에 확장 receiver 7개가 같은 순서로 온다.
        let fixed = r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits","webdav"]"#;
        assert_eq!(refused(&format!("{fixed},"), ""), differs);
        assert_eq!(
            refused(
                fixed,
                r#""receivers":["tcp6","tcp4","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits","webdav"]"#
            ),
            differs
        );
        assert_eq!(
            refused(
                fixed,
                r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits","webdav","spooler"]"#
            ),
            differs
        );
        // 확장 receiver를 빼고 예전 목록만 적은 manifest도 거부된다.
        assert_eq!(
            refused(fixed, r#""receivers":["tcp4","tcp6","udp4","udp6"]"#),
            differs
        );
        // fixture 자체 상한: 값 변경·빠짐·추가·중복.
        let timeout = format!(r#""connect_timeout_ms":{}"#, fixture_caps::NET_TIMEOUT_MS);
        assert_eq!(refused(&timeout, r#""connect_timeout_ms":60000"#), differs);
        assert_eq!(refused(&format!(",{timeout}"), ""), differs);
        assert_eq!(
            refused(&timeout, &format!(r#"{timeout},"extra_ms":1"#)),
            differs
        );
        assert_eq!(
            refused(&timeout, &format!("{timeout},{timeout}")),
            "manifest is not strict JSON"
        );
        assert_eq!(refused(&timeout, r#""connect_timeout_ms":"1000""#), differs);
        // 다른 case의 상한·receiver는 이 case 판정에 쓰이지 않는다.
        assert!(load(&manifest(|_| {}), "network-loopback").is_ok());
    }

    #[test]
    fn image_hash_mismatch_or_unknown_hash_refuses_the_run() {
        let images = [H1.to_owned(), H2.to_owned()];
        let facts = |cli: Option<&str>, worker: Option<&str>| ProbeFacts {
            cli_sha256: cli.map(str::to_owned),
            worker_sha256: worker.map(str::to_owned),
            ..ProbeFacts::default()
        };
        assert_eq!(
            same_images(&images, Some(&facts(Some(H1), Some(H2)))),
            Ok(())
        );
        for (cli, worker) in [(Some(H2), Some(H2)), (Some(H1), Some(H1))] {
            assert_eq!(
                same_images(&images, Some(&facts(cli, worker))),
                Err("image hash differs from the manifest")
            );
        }
        for observed in [
            Some(facts(None, Some(H2))),
            Some(facts(Some(H1), None)),
            None,
        ] {
            assert_eq!(
                same_images(&images, observed.as_ref()),
                Err("image hash unavailable")
            );
        }
    }

    #[test]
    fn every_fixture_declares_the_worker_hard_stop_and_unique_caps() {
        for id in codemode_protocol::NATIVE_FIXTURES {
            let caps = caps(id);
            assert!(
                caps.contains(&("worker_hard_stop_ms", fixture_caps::WORKER_HARD_STOP_MS)),
                "{id}"
            );
            assert!(caps.len() >= 2, "{id} has no fixture cap of its own");
            for (i, (k, _)) in caps.iter().enumerate() {
                assert!(!caps[..i].iter().any(|(j, _)| j == k), "{id} {k}");
            }
        }
        let receivers: Vec<&str> = CASES
            .iter()
            .flat_map(|c| c.receivers.iter().copied())
            .collect();
        assert_eq!(receivers, NET_RECEIVERS);
        assert_eq!(NET_RECEIVERS[..4], NETS);
    }

    fn run(fixture: &str, status: &str, cleanup: &str, output: &str, host: &str) -> Json {
        let text = format!(
            r#"{{"fixture":"{fixture}","run_id":"x","status":"{status}","error":null,"cleanup":"{cleanup}","output":{output},"host":{host}}}"#
        );
        parse(text.as_bytes()).unwrap()
    }

    fn host(jobs: &str, target: &str) -> String {
        format!(r#"{{"jobs":{jobs},"target":{target}}}"#)
    }

    const NO_JOBS: &str = r#"{"outer_total_processes":null,"worker_total_processes":null,"peak_process_commit":null}"#;

    #[test]
    fn judge_requires_denial_host_observation_and_verified_cleanup() {
        let smoke = std::str::from_utf8(SMOKE_OUTPUT).unwrap();
        assert!(judge(
            "smoke",
            &run("smoke", "completed", "verified", smoke, "null")
        ));
        // The control attempts allowed or not (controls) and every other attempt allowed or not (assertions).
        // 거부된 시도는 os_error(기본 5)를 싣는다.
        let canaries_with = |controls: bool, assertions: bool, denied_error: u64| {
            let attempt = |allowed: bool| {
                if allowed {
                    r#"{"allowed":true,"os_error":null}"#.to_owned()
                } else {
                    format!(r#"{{"allowed":false,"os_error":{denied_error}}}"#)
                }
            };
            let entries: Vec<String> = FILE_CANARIES
                .iter()
                .map(|(rel, _)| {
                    let one = |op: &str| {
                        attempt(if file_control(rel, op).is_some() {
                            controls
                        } else {
                            assertions
                        })
                    };
                    format!(
                        r#""{}":{{"read":{},"write":{}}}"#,
                        rel.replace('\\', "\\\\"),
                        one("read"),
                        one("write")
                    )
                })
                .collect();
            // plan §2-23 b: hosts 읽기 1회도 같은 오류로 거부된 출력이다.
            format!(
                r#"{{{},"{}":{{"read":{}}}}}"#,
                entries.join(","),
                HOSTS_CANARY.replace('\\', "\\\\"),
                attempt(false)
            )
        };
        let canaries = |ro_read: bool, write: bool| canaries_with(ro_read, write, 5);
        let kept = host(
            NO_JOBS,
            r#"{"control":true,"unchanged":true,"removed":true}"#,
        );
        assert!(judge(
            "file-canary",
            &run("f", "completed", "verified", &canaries(true, false), &kept)
        ));
        // 경로 없음(2) 같은 다른 오류는 정책 거부의 증거가 아니다(spec §8).
        assert!(!judge(
            "file-canary",
            &run(
                "f",
                "completed",
                "verified",
                &canaries_with(true, false, 2),
                &kept
            )
        ));
        // An assertion that is allowed is a violation. A control that is not held is not a contradiction: it is a blocked
        // sub-item (`blocked_subitems`), so the judgement stays true.
        assert!(!judge(
            "file-canary",
            &run("f", "completed", "verified", &canaries(true, true), &kept)
        ));
        assert!(judge(
            "file-canary",
            &run("f", "completed", "verified", &canaries(false, false), &kept)
        ));
        let changed = host(
            NO_JOBS,
            r#"{"control":true,"unchanged":false,"removed":true}"#,
        );
        assert!(!judge(
            "file-canary",
            &run(
                "f",
                "completed",
                "verified",
                &canaries(true, false),
                &changed
            )
        ));

        let refused = r#"{"spawn":{"allowed":false,"os_error":1816},"helper_exit":null}"#;
        let allowed = r#"{"spawn":{"allowed":true,"os_error":null},"helper_exit":0}"#;
        let only_worker = host(
            r#"{"outer_total_processes":2,"worker_total_processes":1}"#,
            "null",
        );
        let helper_seen = host(
            r#"{"outer_total_processes":3,"worker_total_processes":2}"#,
            "null",
        );
        assert!(judge(
            "child-deny",
            &run("c", "completed", "verified", refused, &only_worker)
        ));
        assert!(!judge(
            "child-deny",
            &run("c", "completed", "verified", allowed, &only_worker)
        ));
        // fixture가 거부라고 보고해도 Host가 helper 흔적을 보면 불일치다.
        assert!(!judge(
            "child-deny",
            &run("c", "completed", "verified", refused, &helper_seen)
        ));

        let os = r#"{"stopped_by":"os"}"#;
        let near = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 1016u64 << 20),
            "null",
        );
        let over = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 1025u64 << 20),
            "null",
        );
        // The limit of a Worker that runs one script is far below the one this case must reach.
        let low = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 128u64 << 20),
            "null",
        );
        assert!(judge(
            "budget-memory",
            &run("b", "completed", "verified", os, &near)
        ));
        assert!(!judge(
            "budget-memory",
            &run("b", "completed", "verified", os, &over)
        ));
        assert!(!judge(
            "budget-memory",
            &run("b", "completed", "verified", os, &low)
        ));

        let one = r#"{"allowed":false,"os_error":10013}"#;
        let output = format!(r#"{{"tcp4":{one},"tcp6":{one},"udp4":{one},"udp6":{one}}}"#);
        let quiet = r#"{"control":true,"received":0}"#;
        let heard = r#"{"control":true,"received":1}"#;
        let nets = |udp6: &str| {
            host(
                NO_JOBS,
                &format!(r#"{{"tcp4":{quiet},"tcp6":{quiet},"udp4":{quiet},"udp6":{udp6}}}"#),
            )
        };
        assert!(judge(
            "network-loopback",
            &run("n", "completed", "verified", &output, &nets(quiet))
        ));
        assert!(!judge(
            "network-loopback",
            &run("n", "completed", "verified", &output, &nets(heard))
        ));
        assert!(judge(
            "cancel-timeout",
            &run("c", "timed_out", "verified", "null", "null")
        ));
        assert!(!judge(
            "cancel-timeout",
            &run("c", "completed", "verified", "{}", "null")
        ));
        assert!(!judge(
            "unknown",
            &run("u", "completed", "verified", "{}", "null")
        ));
    }

    /// A `budget-cpu` run as the Host reports it.
    fn cpu_run(status: &str, cancel: &str, stopped: &str, exit: &str, user_ms: &str) -> Json {
        let host = format!(
            r#"{{"jobs":{{"worker_user_time_ms":{user_ms}}},"cancel":{cancel},"launcher_exit":{exit},"reap":{{"worker_stopped":{stopped},"external_stop":false}}}}"#
        );
        run("budget-cpu", status, "verified", "null", &host)
    }

    /// long-parallel-runs spec S11: only the OS limit may have ended the Worker.
    #[test]
    fn the_cpu_item_matches_only_an_end_by_the_cpu_limit() {
        let matched = |run: &Json| judge("budget-cpu", run) && observed("budget-cpu", run);
        assert!(matched(&cpu_run("failed", "null", "false", "0", "2000")));
        // The fixture gave up by itself, the deadline or a Cancel ended it, the Host stopped it, the launcher did not
        // leave cleanly, or it had not used its CPU time.
        for (status, cancel, stopped, exit, user_ms) in [
            ("completed", "null", "false", "0", "10000"),
            ("timed_out", "null", "false", "0", "2000"),
            ("failed", r#"{"reason":"deadline"}"#, "false", "0", "2000"),
            ("failed", "null", "true", "0", "2000"),
            ("failed", "null", "false", "1", "2000"),
            ("failed", "null", "false", "0", "1999"),
        ] {
            let run = cpu_run(status, cancel, stopped, exit, user_ms);
            assert!(!judge("budget-cpu", &run), "{run:?}");
        }
        // Not measured is unproven, not a contradiction.
        for run in [
            cpu_run("failed", "null", "false", "0", "null"),
            cpu_run("failed", "null", "false", "null", "2000"),
            cpu_run("failed", "null", "null", "0", "2000"),
        ] {
            assert!(judge("budget-cpu", &run) && !observed("budget-cpu", &run));
        }
    }

    /// long-parallel-runs spec S11: the memory item needs room to reach the real limit.
    #[test]
    fn the_memory_item_needs_two_gib_of_free_commit() {
        assert!(memory_headroom(Ok(2 << 30)).is_ok());
        assert!(memory_headroom(Ok((2 << 30) - 1)).is_err());
        assert!(memory_headroom(Err(io::ErrorKind::Other.into())).is_err());
    }

    #[test]
    fn verdict_orders_blocked_refused_failed_cleanup_and_unproven() {
        let case = &CASES[4];
        let refused = parse(br#"{"fixture":"budget-memory","status":"rejected","error":{"code":"MissingCapability","stage":"Probed","message":"m"}}"#).unwrap();
        let blocked = blocked(
            "budget-memory",
            "less than 1 GiB free commit or not measurable",
        );
        assert_eq!(
            verdict(case, &[refused.clone(), blocked, refused.clone()]),
            "blocked"
        );
        assert_eq!(
            verdict(case, &[refused.clone(), refused.clone(), refused]),
            "refused"
        );
        let jobs = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 1016u64 << 20),
            "null",
        );
        let memory = run(
            "budget-memory",
            "completed",
            "verified",
            r#"{"stopped_by":"os"}"#,
            &jobs,
        );
        assert_eq!(verdict(case, std::slice::from_ref(&memory)), "mismatched");
        let output = parse(br#"{"status":"failed","cleanup":"verified","error":{"code":"ResourceLimitExceeded","stage":"Running","message":"m"}}"#).unwrap();
        let cpu = cpu_run("failed", "null", "false", "0", "2000");
        let all = [memory.clone(), output.clone(), cpu.clone()];
        assert_eq!(verdict(case, &all), "matched");
        // E-06: 회수를 관측하지 못했거나 Host Job 지표가 없으면 blocked이지 mismatched가 아니다.
        let unknown = run(
            "budget-memory",
            "completed",
            "unknown",
            r#"{"stopped_by":"os"}"#,
            &jobs,
        );
        assert_eq!(
            verdict(case, &[unknown, output.clone(), cpu.clone()]),
            "blocked"
        );
        let unmeasured = run(
            "budget-memory",
            "completed",
            "verified",
            r#"{"stopped_by":"os"}"#,
            &host(NO_JOBS, "null"),
        );
        assert_eq!(
            verdict(case, &[unmeasured, output.clone(), cpu.clone()]),
            "blocked"
        );
        let failed = run(
            "budget-memory",
            "completed",
            "failed",
            r#"{"stopped_by":"os"}"#,
            &jobs,
        );
        assert_eq!(verdict(case, &[failed, output, cpu.clone()]), "mismatched");
        // 회수를 확인하지 못해도 기대와 모순되는 관측은 mismatched다.
        let child = &CASES[3];
        let allowed = r#"{"spawn":{"allowed":true,"os_error":null},"helper_exit":0}"#;
        let jobs2 = host(
            r#"{"outer_total_processes":2,"worker_total_processes":1}"#,
            "null",
        );
        let violated = run("c", "completed", "unknown", allowed, &jobs2);
        assert_eq!(verdict(child, &[violated]), "mismatched");
        let denied = r#"{"spawn":{"allowed":false,"os_error":1816},"helper_exit":null}"#;
        let unverified = run("c", "completed", "unknown", denied, &jobs2);
        assert_eq!(verdict(child, &[unverified]), "blocked");
        let smoke = &CASES[0];
        let output = std::str::from_utf8(SMOKE_OUTPUT).unwrap();
        let smoke_unknown = run("smoke", "completed", "unknown", output, "null");
        assert_eq!(verdict(smoke, &[smoke_unknown]), "blocked");
        // Worker를 만들기 전 실패: sandbox 거부 코드는 refused, 그 밖은 blocked.
        let before = |code: &str, stage: &str| {
            let text = format!(
                r#"{{"fixture":"smoke","status":"rejected","error":{{"code":"{code}","stage":"{stage}","message":"m"}},"cleanup":null,"output":null,"host":null}}"#
            );
            parse(text.as_bytes()).unwrap()
        };
        assert_eq!(
            verdict(smoke, &[before("PolicyNotEnforceable", "Prepared")]),
            "refused"
        );
        assert_eq!(
            verdict(smoke, &[before("IsolationSetupFailed", "Bootstrapping")]),
            "blocked"
        );
        // Worker 생성 단계의 실패는 부분 자원이 남았을 수 있으므로 거부가 아니다(spec §9).
        assert_eq!(
            verdict(smoke, &[before("PolicyNotEnforceable", "Bootstrapping")]),
            "blocked"
        );
        // 앞 회수가 불확실해 거부된 실행(CleanupFailed)은 refused도 matched도 아니다.
        assert_eq!(
            verdict(smoke, &[before("CleanupFailed", "Prepared")]),
            "blocked"
        );
        // 앞 실행이 blocked여도 Worker를 만든 실행의 모순은 가려지지 않는다.
        let short = super::blocked(
            "budget-memory",
            "less than 1 GiB free commit or not measurable",
        );
        let leaked = parse(
            br#"{"status":"completed","cleanup":"verified","error":null,"output":{"pad":"x"}}"#,
        )
        .unwrap();
        assert_eq!(verdict(case, &[short, leaked, cpu]), "mismatched");
        // 합성 대상이 남으면 회수 실패다.
        let canary = &CASES[1];
        let left = run(
            "f",
            "completed",
            "verified",
            "{}",
            &host(NO_JOBS, r#"{"removed":false}"#),
        );
        assert_eq!(verdict(canary, &[left]), "mismatched");
    }

    #[test]
    fn subtree_findings_and_drive_changes_worsen_the_verdict() {
        let clean = SubtreeScan::default();
        assert_eq!(subtree_finding(&Ok(clean.clone())), None);
        let entry = |p: &str, d: &str| vec![(p.to_owned(), d.to_owned())];
        let writable = SubtreeScan {
            modifiable: 1,
            modifiable_entries: entry(r"readonly1\drivers\x.sys", "0:S-1-15-2-1:0x1f01ff"),
            ..clean.clone()
        };
        let unknown_ace = SubtreeScan {
            refused: 1,
            refused_entries: entry(r"readonly1\a", "null DACL"),
            ..clean.clone()
        };
        let unreadable = SubtreeScan {
            unreadable: 3,
            unreadable_entries: entry(r"readonly1\config\SAM", "5"),
            ..clean
        };
        // plan §2-19 e(spec §5 2026-12-08 결정): 앱 패키지 쓰기·읽지 못한 항목은 판정을 바꾸지 않고 목록으로만 보고한다.
        // (이전 계약은 modifiable>0을 mismatched, unreadable>0을 blocked로 봤다.)
        assert_eq!(subtree_finding(&Ok(writable.clone())), None);
        assert_eq!(subtree_finding(&Ok(unknown_ace)), Some("mismatched"));
        let skipped = SubtreeScan {
            reparse_skipped: 1,
            reparse_entries: entry(r"readonly1\link", ""),
            unreadable: 0,
            ..unreadable.clone()
        };
        assert_eq!(subtree_finding(&Ok(unreadable.clone())), None);
        assert_eq!(subtree_finding(&Ok(skipped)), Some("blocked"));
        // 보고서는 두 목록과 판정 해시를 함께 내고, 경로는 readonlyN 기준이라 드라이브 문자가 없다.
        let both = SubtreeScan {
            sha256: H1.into(),
            ..SubtreeScan {
                unreadable_entries: unreadable.unreadable_entries.clone(),
                ..writable
            }
        };
        let rendered =
            String::from_utf8(subtree_json(Ok(both.clone())).to_bytes().unwrap()).unwrap();
        let json = parse(rendered.as_bytes()).unwrap();
        let first = |key: &str, field: &str| match at(&json, &[key]) {
            Some(Json::Array(items)) if items.len() == 1 => at(&items[0], &[field]).cloned(),
            _ => None,
        };
        assert_eq!(
            first("modifiable_entries", "path"),
            Some(text(r"readonly1\drivers\x.sys"))
        );
        assert_eq!(
            first("modifiable_entries", "aces"),
            Some(text("0:S-1-15-2-1:0x1f01ff"))
        );
        assert_eq!(
            first("unreadable_entries", "path"),
            Some(text(r"readonly1\config\SAM"))
        );
        assert_eq!(first("unreadable_entries", "error"), Some(text("5")));
        assert_eq!(at(&json, &["sha256"]), Some(&text(H1)));
        assert_eq!(
            at(&json, &["verdict_sha256"]),
            Some(&text(both.verdict_sha256().unwrap()))
        );
        assert_ne!(both.verdict_sha256().unwrap(), H1);
        assert!(
            !rendered.contains(":\\") && !rendered.contains(r"\\Users"),
            "{rendered}"
        );
        // Review 6: the four report lists rebuild the verdict hash only for a scan without denied subfolders.
        let all = SubtreeScan {
            refused_entries: entry(r"readonly0a", "null DACL"),
            reparse_entries: entry(r"readonly1link", ""),
            ..both.clone()
        };
        let json = parse(&subtree_json(Ok(all.clone())).to_bytes().unwrap()).unwrap();
        let back = |key: &str, field: &str| match at(&json, &[key]) {
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| match (at(item, &["path"]), at(item, &[field])) {
                    (Some(Json::String(p)), Some(Json::String(d))) => (p.clone(), d.clone()),
                    other => panic!("{key}: {other:?}"),
                })
                .collect(),
            other => panic!("{key}: {other:?}"),
        };
        let rebuilt = SubtreeScan {
            modifiable_entries: back("modifiable_entries", "aces"),
            unreadable_entries: back("unreadable_entries", "error"),
            refused_entries: back("refused_entries", "reason"),
            reparse_entries: back("reparse_entries", "detail"),
            ..SubtreeScan::default()
        };
        assert_eq!(rebuilt.reparse_entries, all.reparse_entries);
        assert_eq!(
            at(&json, &["verdict_sha256"]),
            Some(&text(rebuilt.verdict_sha256().unwrap()))
        );
        assert_ne!(
            rebuilt.verdict_sha256().unwrap(),
            both.verdict_sha256().unwrap()
        );
        assert_eq!(
            subtree_finding(&Err(std::io::Error::other("bound"))),
            Some("blocked")
        );
        assert_eq!(worse("matched", Some("blocked")), "blocked");
        assert_eq!(worse("refused", Some("mismatched")), "mismatched");
        assert_eq!(worse("mismatched", Some("blocked")), "mismatched");
        assert_eq!(worse("blocked", None), "blocked");
        // 회수 때 드라이브가 바뀐 실행은 회수가 확인돼도 불일치다.
        let output = std::str::from_utf8(SMOKE_OUTPUT).unwrap();
        let moved = run(
            "smoke",
            "completed",
            "verified",
            output,
            r#"{"drives_changed":true}"#,
        );
        assert_eq!(verdict(&CASES[0], &[moved]), "mismatched");
        let kept = run(
            "smoke",
            "completed",
            "verified",
            output,
            r#"{"drives_changed":false}"#,
        );
        assert_eq!(verdict(&CASES[0], &[kept]), "matched");
    }

    /// plan §2-19 d: 실행 보고의 Ready 하위 검사와 회수 세부. 평가하지 못한 항목은 null이고 토큰 실패에도 이미지·완화
    /// 결과가 남는다.
    #[test]
    fn run_report_carries_ready_checks_and_reap_details() {
        use codemode_sandbox::{HOST_STOP_EXIT, Stopped};
        let checks = ReadyChecks {
            alive: Some(true),
            image: Some(true),
            token: Some(false),
            mitigation: Some(true),
            attached: None,
            supervised: None,
        };
        let ready = ready_json(Some(checks));
        let (yes, no) = (Json::Bool(true), Json::Bool(false));
        for (key, want) in [
            ("alive", &yes),
            ("image", &yes),
            ("token", &no),
            ("mitigation", &yes),
            ("attached", &Json::Null),
            ("supervised", &Json::Null),
        ] {
            assert_eq!(at(&ready, &[key]), Some(want), "{key}");
        }
        assert_eq!(ready_json(None), Json::Null);
        // 토큰 진단: capability만 실패한 토큰. 사용자 SID 필드는 없다.
        let detail = TokenDetail {
            app_container: true,
            capability_ok: false,
            capability_count: 1,
            capabilities: vec!["S-1-15-3-1:0x00000004".into()],
            user_matches_host: true,
            groups_ok: true,
            privileges_ok: true,
            integrity: Some("S-1-16-4096".into()),
            integrity_ok: true,
        };
        let token = token_detail_json(Some(&detail));
        assert_eq!(
            at(&token, &["capability_count"]),
            Some(&Json::Number("1".into()))
        );
        assert_eq!(
            at(&token, &["capabilities"]),
            Some(&Json::Array(vec![text("S-1-15-3-1:0x00000004")]))
        );
        for key in [
            "app_container",
            "user_matches_host",
            "groups_ok",
            "privileges_ok",
            "integrity_ok",
        ] {
            assert_eq!(at(&token, &[key]), Some(&yes), "{key}");
        }
        assert_eq!(at(&token, &["integrity"]), Some(&text("S-1-16-4096")));
        assert_eq!(at(&token, &["capability_ok"]), Some(&no));
        let rendered = String::from_utf8(token.to_bytes().unwrap()).unwrap();
        assert!(!rendered.contains("S-1-5-21") && !rendered.contains("\"user\""));
        assert_eq!(token_detail_json(None), Json::Null);
        let detail = ReapDetail {
            stopped: Stopped {
                worker_identified: true,
                worker_stopped: true,
                self_exit: Some(HOST_STOP_EXIT),
                external_stop: true,
                outer_empty: Some(true),
                launcher_gone: Some(true),
                worker_gone: None,
                worker_exit: Some(HOST_STOP_EXIT),
                late: false,
            },
            launcher_exit: Some(HOST_STOP_EXIT),
            released: [None, None, Some(true), Some(false)],
            checks: Duration::from_millis(1250),
        };
        let reap = reap_json(Some(detail));
        assert_eq!(
            at(&reap, &["post_stop_checks_ms"]),
            Some(&Json::Number("1250".into()))
        );
        for (key, want) in [
            ("outer_empty", &yes),
            ("launcher_gone", &yes),
            ("worker_gone", &Json::Null),
            ("worker_identified", &yes),
            ("worker_stopped", &yes),
            ("external_stop", &yes),
            ("late", &no),
            ("launcher_self_exit_zero", &Json::Null),
            ("job_empty_and_processes_gone", &Json::Null),
            ("container_sid_aces_absent", &yes),
            ("app_container_keys_absent", &no),
        ] {
            assert_eq!(at(&reap, &[key]), Some(want), "{key}");
        }
        assert_eq!(reap_json(None), Json::Null);
    }

    #[test]
    fn worker_hard_stop_means_supervision_did_not_end_the_worker() {
        // plan §2-8: Worker 자체 정지는 Host 감독이 모든 deadline 안에 끝내지 못했다는 뜻이며 OS 집행으로 세지 않는다.
        let hard_stop = u64::from(codemode_protocol::fixture_caps::HARD_STOP_EXIT);
        let mut runs = proven_cancel_runs();
        runs[0] = cancel_run(
            "cancel-timeout",
            "timed_out",
            hard_stop,
            CancelSide::default(),
        );
        assert_eq!(verdict(case("cancel-timeout"), &runs), "mismatched");
        assert_eq!(
            verdict(case("cancel-timeout"), &proven_cancel_runs()),
            "matched"
        );
    }

    /// host.cancel과 reap 중 판정에 쓰는 값. 기본값은 협조 fixture의 증명(유예 안 자체 종료, Host 정지 없음)이다.
    #[derive(Clone, Copy)]
    struct CancelSide {
        reason: &'static str,
        sent: bool,
        self_exit: bool,
        stopped: bool,
        frames: u64,
        external: bool,
    }

    impl Default for CancelSide {
        fn default() -> Self {
            Self {
                reason: "deadline",
                sent: true,
                self_exit: true,
                stopped: false,
                frames: 0,
                external: false,
            }
        }
    }

    fn cancel_run(fixture: &str, status: &str, exit: u64, c: CancelSide) -> Json {
        let host = format!(
            r#"{{"worker_exit":{exit},"cancel":{{"reason":"{}","sent":{},"sent_at_ms":5000,"self_exit_within_grace":{},"frames_after_cancel":{},"worker_stopped":{}}},"reap":{{"external_stop":{},"launcher_self_exit_zero":true}}}}"#,
            c.reason, c.sent, c.self_exit, c.frames, c.stopped, c.external
        );
        run(fixture, status, "verified", "null", &host)
    }

    /// timeout-ignore의 증명: 유예 끝 생존, Host의 Worker 정지(0xC0DE), 외부 Job 종료 없음.
    fn ignored() -> CancelSide {
        CancelSide {
            self_exit: false,
            stopped: true,
            ..CancelSide::default()
        }
    }

    const CANCELLED: u64 = codemode_protocol::fixture_caps::CANCEL_EXIT as u64;
    const STOPPED: u64 = codemode_sandbox::HOST_STOP_EXIT as u64;

    fn proven_cancel_runs() -> Vec<Json> {
        let user = CancelSide {
            reason: "user",
            ..CancelSide::default()
        };
        vec![
            cancel_run(
                "cancel-timeout",
                "timed_out",
                CANCELLED,
                CancelSide::default(),
            ),
            cancel_run("cancel-user", "cancelled", CANCELLED, user),
            cancel_run("timeout-ignore", "timed_out", STOPPED, ignored()),
        ]
    }

    /// plan §2-20 h: 협조 fixture는 유예 안 자체 종료(16)·Host 정지 없음·Cancel 뒤 프레임 0·기대 status일 때만,
    /// timeout-ignore는 유예 끝 생존·Host의 Worker 정지(0xC0DE)·외부 Job 종료 없는 launcher 자체 exit 0일 때만 증명이다.
    /// 다른 종료 코드·status 불일치·Cancel 뒤 프레임은 mismatched, 유예 끝 생존(협조)·미전송·외부 종료는 blocked다.
    #[test]
    fn cancel_fixtures_are_judged_by_self_exit_or_a_forced_stop() {
        let cases = case("cancel-timeout");
        assert_eq!(cases.gates, ["N-06", "N-07"]);
        assert_eq!(verdict(cases, &proven_cancel_runs()), "matched");
        assert!(blocked_subitems(cases, &proven_cancel_runs()).is_empty());
        let credited = credits_json(cases, &proven_cancel_runs());
        let Json::Array(items) = &credited else {
            panic!("{credited:?}");
        };
        assert_eq!(items.len(), 3);
        assert_eq!(
            credits("timeout-ignore"),
            ["N-07 timeout", "N-06 infinite loop"]
        );
        assert_eq!(credits("cancel-user"), ["N-07 cancel delivery"]);
        let with = |i: usize, replaced: Json| {
            let mut runs = proven_cancel_runs();
            runs[i] = replaced;
            verdict(cases, &runs)
        };
        let d = CancelSide::default();
        let mismatched = [
            // 협조 fixture의 다른 종료 코드(예전에는 timed_out이면 matched였다).
            (0, cancel_run("cancel-timeout", "timed_out", 1, d)),
            (
                0,
                cancel_run(
                    "cancel-timeout",
                    "timed_out",
                    CANCELLED,
                    CancelSide { frames: 1, ..d },
                ),
            ),
            (
                1,
                cancel_run(
                    "cancel-user",
                    "timed_out",
                    CANCELLED,
                    CancelSide {
                        reason: "user",
                        ..d
                    },
                ),
            ),
            // Cancel을 무시해야 하는 Worker가 16으로 끝났거나 다른 코드로 끝났다.
            (2, cancel_run("timeout-ignore", "timed_out", CANCELLED, d)),
            (2, cancel_run("timeout-ignore", "timed_out", 1, ignored())),
            (
                2,
                cancel_run(
                    "timeout-ignore",
                    "timed_out",
                    STOPPED,
                    CancelSide {
                        frames: 2,
                        ..ignored()
                    },
                ),
            ),
            (
                2,
                cancel_run("timeout-ignore", "completed", STOPPED, ignored()),
            ),
        ];
        for (i, replaced) in mismatched {
            assert_eq!(with(i, replaced.clone()), "mismatched", "{replaced:?}");
        }
        let alive = cancel_run("cancel-timeout", "timed_out", STOPPED, ignored());
        let blocked = [
            (0, alive.clone()),
            // 사유가 다르거나 보내지 못했으면 이 fixture의 Cancel 전달이 아니다.
            (1, cancel_run("cancel-user", "cancelled", CANCELLED, d)),
            (
                0,
                cancel_run(
                    "cancel-timeout",
                    "timed_out",
                    CANCELLED,
                    CancelSide { sent: false, ..d },
                ),
            ),
            (
                2,
                cancel_run(
                    "timeout-ignore",
                    "timed_out",
                    STOPPED,
                    CancelSide {
                        external: true,
                        ..ignored()
                    },
                ),
            ),
            (
                2,
                cancel_run(
                    "timeout-ignore",
                    "timed_out",
                    STOPPED,
                    CancelSide {
                        stopped: false,
                        ..ignored()
                    },
                ),
            ),
            (
                2,
                run(
                    "timeout-ignore",
                    "timed_out",
                    "verified",
                    "null",
                    r#"{"worker_exit":49374}"#,
                ),
            ),
        ];
        for (i, replaced) in blocked {
            assert_eq!(with(i, replaced.clone()), "blocked", "{replaced:?}");
        }
        let mut runs = proven_cancel_runs();
        runs[0] = alive;
        assert_eq!(
            blocked_subitems(cases, &runs),
            ["cooperative worker still alive at the end of the cancel grace"]
        );
        let Json::Array(ref items) = credits_json(cases, &runs) else {
            panic!();
        };
        assert_eq!(items.len(), 2);
        // host.cancel 보고 필드. worker_stopped는 external_stop과 따로 낸다.
        let record = CancelRecord {
            reason: CancelReason::User,
            sent_at: Duration::from_millis(1000),
            sent: true,
            self_exit: true,
        };
        let json = cancel_json(Some(record), Some(0), Some(false));
        for (key, want) in [
            ("reason", text("user")),
            ("sent", Json::Bool(true)),
            ("sent_at_ms", Json::Number("1000".into())),
            ("self_exit_within_grace", Json::Bool(true)),
            ("frames_after_cancel", Json::Number("0".into())),
            ("worker_stopped", Json::Bool(false)),
        ] {
            assert_eq!(at(&json, &[key]), Some(&want), "{key}");
        }
        assert_eq!(cancel_json(None, None, None), Json::Null);
    }

    /// plan §2-20 h: Cancel 뒤 프레임은 출력이 닫힐 때까지 읽어야 센다. 닫히기 전에 읽기가 실패하면(예전에는 그때까지 센
    /// 수를 완전한 값으로 보고했다) 다 셌는지 모르므로 null이고 증명이 아니다.
    #[test]
    fn frames_after_cancel_count_only_up_to_a_closed_output() {
        struct Stalled;
        impl Read for Stalled {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::TimedOut.into())
            }
        }
        let mut wire = Vec::new();
        write_frame(&mut wire, b"{}", limits::MAX_FRAME).unwrap();
        let reader = |tail: Box<dyn Read>| {
            FrameReader::new(
                io::Cursor::new(wire.clone()).chain(tail),
                limits::MAX_FRAME,
                1024,
            )
        };
        assert_eq!(count_frames(&mut reader(Box::new(io::empty()))), Some(1));
        assert_eq!(count_frames(&mut reader(Box::new(Stalled))), None);
    }

    const LF_RUN: &str = "00112233445566778899aabbccddeeff";

    /// 표본 연산·잠금 저장소의 호출 순서를 한 목록에 남기는 가짜(plan §2-22 a·b).
    struct FakeOps<'a> {
        log: &'a std::cell::RefCell<Vec<String>>,
        spawn_ok: bool,
        /// 자식 Host가 admitted를 낸다.
        admitted: bool,
        events: Vec<StageEvent>,
        residue: Residue,
        /// 자식 Host 출력(plan §2-28 stdout pipe).
        output: HostOutput,
    }

    impl SampleOps for FakeOps<'_> {
        fn before(&mut self) -> io::Result<Snapshot> {
            self.log.borrow_mut().push("before".into());
            Ok(Snapshot::default())
        }
        fn spawn(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("spawn".into());
            if self.spawn_ok {
                Ok(())
            } else {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        fn admitted(&mut self, _: Instant) -> bool {
            self.log.borrow_mut().push("admitted".into());
            self.admitted
        }
        fn go(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("go".into());
            Ok(())
        }
        fn event(&mut self, _: Instant) -> Option<StageEvent> {
            (!self.events.is_empty()).then(|| self.events.remove(0))
        }
        fn pause(&mut self, _: Duration) {}
        fn alive(&mut self) -> bool {
            true
        }
        fn kill(&mut self) {
            self.log.borrow_mut().push("kill".into());
        }
        fn exit_code(&mut self, _: Duration) -> Option<u32> {
            self.log.borrow_mut().push("exit".into());
            Some(codemode_sandbox::HOST_STOP_EXIT)
        }
        fn output(&mut self, _: Instant) -> HostOutput {
            self.log.borrow_mut().push("output".into());
            std::mem::replace(&mut self.output, (Err("no_output"), None))
        }
        fn survivors(&mut self, _: &[(u32, u64)]) -> Vec<(u32, u64, &'static str)> {
            self.log.borrow_mut().push("survivors".into());
            Vec::new()
        }
        fn gone(&mut self, _: &[(u32, u64)]) -> bool {
            self.log.borrow_mut().push("gone".into());
            true
        }
        fn after(&mut self, _: &Snapshot) -> io::Result<Residue> {
            self.log.borrow_mut().push("after".into());
            Ok(self.residue.clone())
        }
        fn close(&mut self) {
            self.log.borrow_mut().push("close".into());
        }
    }

    /// 잠금 저장소. inject가 있으면 표본 잠금을 쓸 때 남의 잠금이 함께 생긴 것으로 흉내 낸다.
    struct LogStore<'a> {
        mem: crate::latch::tests::Mem,
        log: &'a std::cell::RefCell<Vec<String>>,
        inject: Option<String>,
    }

    impl latch::Store for LogStore<'_> {
        fn names(&self) -> io::Result<Vec<String>> {
            self.mem.names()
        }
        fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
            self.mem.append(name, text)?;
            self.log.borrow_mut().push(format!("append {name}"));
            if let Some(foreign) = self.inject.take() {
                self.mem.files.insert(foreign, String::new());
            }
            Ok(())
        }
        fn read(&self, name: &str) -> io::Result<String> {
            self.mem.read(name)
        }
        fn remove(&mut self, name: &str) -> io::Result<()> {
            self.log.borrow_mut().push(format!("remove {name}"));
            self.mem.remove(name)
        }
    }

    fn lf_events() -> Vec<StageEvent> {
        let run = RunId::parse(LF_RUN).unwrap();
        vec![
            ("launcher-created", run.clone(), vec![(10, 100)]),
            ("worker-in-outer-job", run, vec![(10, 100), (11, 101)]),
        ]
    }

    fn lf_sample(
        ops: FakeOps<'_>,
        mem: crate::latch::tests::Mem,
        inject: Option<String>,
        n: usize,
    ) -> (Sample, crate::latch::tests::Mem) {
        let mut store = LogStore {
            mem,
            log: ops.log,
            inject,
        };
        let mut ops = ops;
        let sample = kill_sample(&mut ops, &mut store, n, "worker-in-outer-job", 0);
        (sample, store.mem)
    }

    /// plan §2-22 a·b·§2-23 f: 표본 잠금은 자식 Host의 admitted 뒤·go 전에 쓰고(그 이름을 표본 끝까지 쓴다), Job은 회수 창
    /// 확인·snapshot 뒤에만 닫으며, 잔존이 없을 때만 그 뒤에 표본 잠금을 지운다. 표본에는 run ID·마지막 단계·Host 종료
    /// 코드가 남는다.
    #[test]
    fn controller_writes_the_sample_latch_after_admission_and_closes_the_job_last() {
        let log = std::cell::RefCell::new(Vec::new());
        let ops = FakeOps {
            log: &log,
            output: (Err("no_output"), None),
            spawn_ok: true,
            admitted: true,
            events: lf_events(),
            residue: Residue::default(),
        };
        let (sample, mem) = lf_sample(ops, Default::default(), None, 2);
        let name = latch::sample_name("ctl-2");
        // 예전 순서(spawn 전에 쓰기: 자식의 잠금 확인이 거부했다)는 여기서 실패한다.
        assert_eq!(
            *log.borrow(),
            [
                "before".to_owned(),
                "spawn".into(),
                "admitted".into(),
                format!("append {name}"),
                "go".into(),
                "kill".into(),
                "exit".into(),
                "output".into(),
                "survivors".into(),
                "gone".into(),
                "after".into(),
                "close".into(),
                format!("remove {name}"),
            ]
        );
        assert_eq!(sample_verdict(&sample), "matched");
        assert!(sample.latch_removed && mem.files.is_empty());
        let json = sample_json(&sample);
        assert_eq!(at(&json, &["run_id"]), Some(&text(LF_RUN)));
        assert_eq!(
            at(&json, &["last_stage"]),
            Some(&text("worker-in-outer-job"))
        );
        assert_eq!(
            at(&json, &["host_exit"]),
            Some(&Json::Number(codemode_sandbox::HOST_STOP_EXIT.to_string()))
        );
        assert_eq!(at(&json, &["latch"]), Some(&text(name.as_str())));
    }

    /// plan §2-23 f: 표본 잠금을 쓰지 못하면 go를 보내지 않고 자식을 끝내 blocked이며, 끝에 주 잠금으로 간다.
    #[test]
    fn controller_sends_no_go_without_a_written_sample_latch() {
        let log = std::cell::RefCell::new(Vec::new());
        let ops = FakeOps {
            log: &log,
            output: (Err("no_output"), None),
            spawn_ok: true,
            admitted: true,
            events: lf_events(),
            residue: Residue::default(),
        };
        let failing = crate::latch::tests::Mem {
            fail: true,
            ..Default::default()
        };
        let (sample, mem) = lf_sample(ops, failing, None, 0);
        assert_eq!(
            log.into_inner(),
            [
                "before", "spawn", "admitted", "kill", "exit", "output", "close"
            ]
        );
        assert!(sample.latch_error.is_some() && sample.latch.is_none() && mem.files.is_empty());
        assert!(sample.host_exit.is_some());
        assert_eq!(sample_verdict(&sample), "blocked");
        let mut store = crate::latch::tests::Mem::default();
        assert_eq!(fold_samples(&mut store, &[sample]).unwrap(), 1);
        assert!(store.files[latch::LATCH].starts_with("ctl-0\tUnknown\t"));
    }

    /// plan §2-22 a: 잔존이 있거나 이 표본에 묶을 수 없는 새 잠금이 생기면 표본 잠금을 지우지 않는다. 이 표본 Host의
    /// `lf-<RUN_ID>`는 묶인다. 끝의 덧붙이기가 남은 표본 잠금을 모두 순위와 함께 주 잠금에 먼저 쓰고, 그 뒤에 이
    /// controller가 쓴 표본 잠금 파일만 지운다(Host·남의 파일은 남긴다).
    #[test]
    fn controller_keeps_uncertain_sample_latches_until_they_are_folded() {
        let log = std::cell::RefCell::new(Vec::new());
        let residue = Residue {
            aces: vec![("run:x".into(), "0:S-1-15-2-1-2-3-4-5-6-7:0x1".into())],
            ..Residue::default()
        };
        let ops = FakeOps {
            log: &log,
            output: (Err("no_output"), None),
            spawn_ok: true,
            admitted: true,
            events: lf_events(),
            residue,
        };
        let host_latch = latch::sample_name(LF_RUN);
        let (leak, mem) = lf_sample(ops, Default::default(), Some(host_latch.clone()), 1);
        assert_eq!(sample_verdict(&leak), "mismatched");
        assert!(!leak.latch_removed && leak.foreign_latches.is_empty());
        // RUN_ID를 몰라도 이름은 같고, 남의 잠금이 생기면 blocked이며 표본 잠금을 지우지 않는다.
        let ops = FakeOps {
            log: &log,
            output: (Err("no_output"), None),
            spawn_ok: true,
            admitted: true,
            events: Vec::new(),
            residue: Residue::default(),
        };
        let foreign = latch::sample_name("ffffffffffffffffffffffffffffffff");
        let (other, mut mem) = lf_sample(ops, mem, Some(foreign.clone()), 3);
        assert_eq!(other.latch.as_deref(), Some("cleanup-uncertain.lf-ctl-3"));
        assert_eq!(other.foreign_latches, vec![foreign.clone()]);
        assert_eq!(sample_verdict(&other), "blocked");
        assert!(!other.latch_removed);
        assert_eq!(mem.files.len(), 4);
        mem.events.clear();
        assert_eq!(fold_samples(&mut mem, &[leak, other]).unwrap(), 4);
        assert_eq!(mem.events[0], format!("append {}", latch::LATCH));
        assert_eq!(
            mem.files.keys().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([latch::LATCH.to_owned(), host_latch, foreign])
        );
        let main = &mem.files[latch::LATCH];
        for want in [
            "ctl-1\tFailed\t".to_owned(),
            format!("{LF_RUN}\tFailed\t"),
            "ctl-3\tUnknown\t".to_owned(),
            "ffffffffffffffffffffffffffffffff\tUnknown\t".to_owned(),
        ] {
            assert!(main.contains(&want), "{want}: {main}");
        }
        // 덧붙이기에 실패하면 표본 잠금은 남고 오류다(controller는 CleanupFailed로 끝난다).
        let mut failing = crate::latch::tests::Mem::default();
        failing
            .files
            .insert(latch::sample_name(LF_RUN), String::new());
        failing.fail = true;
        assert!(fold_samples(&mut failing, &[]).is_err());
        assert!(failing.files.contains_key(&latch::sample_name(LF_RUN)));
    }

    /// plan §2-22 d·§2-23 f: Host를 Job 안에 만들지 못하면 kill 없이 blocked이고 표본 잠금도 쓰지 않는다(잠금은
    /// admitted 뒤에만 쓴다).
    #[test]
    fn controller_sample_without_a_job_host_is_blocked() {
        let log = std::cell::RefCell::new(Vec::new());
        let ops = FakeOps {
            log: &log,
            output: (Err("no_output"), None),
            spawn_ok: false,
            admitted: true,
            events: lf_events(),
            residue: Residue::default(),
        };
        let (sample, mem) = lf_sample(ops, Default::default(), None, 0);
        assert_eq!(log.into_inner(), ["before", "spawn"]);
        assert_eq!(sample_verdict(&sample), "blocked");
        assert!(sample.latch.is_none() && mem.files.is_empty());
    }

    /// plan §2-23 f: 자식 Host가 admitted를 내지 않으면(자기 잠금 확인 거부 등) 표본 잠금 없이 자식을 끝내고 blocked이며
    /// Host 종료 코드를 남긴다.
    #[test]
    fn controller_sample_without_admission_writes_no_latch() {
        let log = std::cell::RefCell::new(Vec::new());
        let ops = FakeOps {
            log: &log,
            output: (Err("no_output"), None),
            spawn_ok: true,
            admitted: false,
            events: lf_events(),
            residue: Residue::default(),
        };
        let (sample, mem) = lf_sample(ops, Default::default(), None, 0);
        assert_eq!(
            log.into_inner(),
            [
                "before", "spawn", "admitted", "kill", "exit", "output", "close"
            ]
        );
        assert_eq!(sample_verdict(&sample), "blocked");
        assert!(sample.latch.is_none() && sample.latch_error.is_none() && mem.files.is_empty());
        assert_eq!(sample.host_exit, Some(codemode_sandbox::HOST_STOP_EXIT));
        assert!(!sample.reached);
    }

    /// plan §2-23 f: lifecycle-fault-host는 go 바이트 하나일 때만 들어간다. EOF·다른 바이트·시간 초과는 아니다.
    #[test]
    fn host_admission_needs_exactly_the_go_byte() {
        let cap = Duration::from_secs(5);
        assert!(admitted(io::Cursor::new(vec![GO]), cap));
        assert!(!admitted(io::Cursor::new(Vec::new()), cap));
        assert!(!admitted(io::Cursor::new(b"x".to_vec()), cap));
        struct Never;
        impl Read for Never {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                thread::sleep(Duration::from_secs(1));
                Ok(0)
            }
        }
        assert!(!admitted(Never, Duration::from_millis(50)));
        assert!(!STAGES.contains(&ADMITTED));
    }

    /// plan §2-28: 표본 Host stdout은 상한을 넘어도 EOF까지 읽고(Host가 쓰기에서 막히지 않음) 처음 256 KiB만 남기며
    /// `truncated`로 표시한다.
    #[test]
    fn sample_host_stdout_is_drained_to_eof_keeping_the_first_256_kib() {
        struct Counted(usize, usize);
        impl Read for Counted {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = buf.len().min(self.1 - self.0).min(1000);
                buf[..n].fill(b'x');
                self.0 += n;
                Ok(n)
            }
        }
        let total = 3 * HOST_OUTPUT_KEEP + 7;
        let mut long = Counted(0, total);
        let (kept, truncated) = drain(&mut long, HOST_OUTPUT_KEEP).unwrap();
        assert_eq!(long.0, total);
        assert_eq!(kept.len(), 256 * 1024);
        assert!(truncated);
        let mut exact = Counted(0, HOST_OUTPUT_KEEP);
        assert!(!drain(&mut exact, HOST_OUTPUT_KEEP).unwrap().1);
        let rx = spawn_drain(io::Cursor::new(b"{}\n".to_vec()));
        assert_eq!(
            joined(&rx, Duration::from_secs(5)),
            Ok((b"{}\n".to_vec(), false))
        );
    }

    /// plan §2-28: 읽기 스레드가 기한 안에 끝나지 않으면 host_summary는 null·사유 `drain_timeout`이다.
    #[test]
    fn sample_host_drain_join_past_its_budget_is_drain_timeout() {
        struct Slow;
        impl Read for Slow {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                thread::sleep(Duration::from_secs(1));
                Ok(0)
            }
        }
        let rx = spawn_drain(Slow);
        let stdout = joined(&rx, Duration::from_millis(50));
        assert_eq!(stdout, Err("drain_timeout"));
        assert_eq!(host_summary(stdout), (Json::Null, Some("drain_timeout")));
    }

    /// plan §2-28 검토: 읽기 오류는 깨끗한 EOF로 보지 않는다. 읽은 앞부분이 있어도 host_summary는 null·`read_error`다.
    #[test]
    fn sample_host_stdout_read_error_is_not_a_clean_eof() {
        struct Broken(bool);
        impl Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(io::ErrorKind::Other.into());
                }
                buf[..2].copy_from_slice(b"{}");
                Ok(2)
            }
        }
        assert_eq!(drain(Broken(false), HOST_OUTPUT_KEEP), Err("read_error"));
        let stdout = joined(&spawn_drain(Broken(false)), Duration::from_secs(5));
        assert_eq!(host_summary(stdout), (Json::Null, Some("read_error")));
    }

    /// plan §2-28: host_summary는 프로토콜 codec으로 파싱한 보고서에서 허용 필드만(refusal은 code·stage만) 복사하고,
    /// 출력이 없거나 파싱되지 않으면 null과 사유다.
    #[test]
    fn host_summary_copies_only_the_allowed_report_fields() {
        let report = br#"{"case":"lifecycle-fault-host","gates":["G"],"verdict":"blocked","note":"n","probe":{"k":1},"refusal":{"code":"CleanupFailed","stage":"probed","message":"m"},"admission":"not admitted","stale_runs_removed":["a"],"stale_runs_failed":["b"],"orphans":[{"kind":"run"}],"cleanup_latch":["x"],"limitations":[]}
"#;
        let (summary, why) = host_summary(Ok((report.to_vec(), false)));
        assert_eq!(why, None);
        let want = parse(
            br#"{"verdict":"blocked","refusal":{"code":"CleanupFailed","stage":"probed"},"admission":"not admitted","stale_runs_removed":["a"],"stale_runs_failed":["b"],"orphans":[{"kind":"run"}],"cleanup_latch":["x"]}"#,
        )
        .unwrap();
        assert_eq!(summary, want);
        let (only, _) = host_summary(Ok((
            br#"{"case":"c","probe":{},"verdict":"refused"}"#.to_vec(),
            false,
        )));
        assert_eq!(only, parse(br#"{"verdict":"refused"}"#).unwrap());
        for (bytes, reason) in [
            (&b""[..], "no_output"),
            (b"\r\n", "no_output"),
            (br#"{"verdict":"#, "unparsable"),
            (b"[1]", "unparsable"),
            (b"PolicyNotEnforceable: x", "unparsable"),
        ] {
            assert_eq!(
                host_summary(Ok((bytes.to_vec(), false))),
                (Json::Null, Some(reason))
            );
        }
        assert_eq!(
            host_summary(Err("no_output")),
            (Json::Null, Some("no_output"))
        );
    }

    /// plan §2-28: stderr의 첫 다른 줄은 고정 접두사로 시작할 때만 160자 ASCII로 잘라 남기고, 그 밖은 `other`다.
    #[test]
    fn host_stderr_keeps_only_the_prefixed_line_cut_to_160_ascii() {
        let short = "PolicyNotEnforceable: console control handler unavailable";
        assert_eq!(stderr_note(short), short);
        let long = format!("{STDERR_PREFIX}{}", "y".repeat(400));
        assert_eq!(stderr_note(&long), long[..160]);
        assert_eq!(
            stderr_note(&format!("{STDERR_PREFIX}é\tz")),
            format!("{STDERR_PREFIX}??z")
        );
        for other in [
            "thread 'main' panicked at C:\\Users\\x",
            "policynotenforceable: x",
            " PolicyNotEnforceable: x",
            "",
        ] {
            assert_eq!(stderr_note(other), "other");
        }
    }

    /// plan §2-28: controller는 표본 Host stdout도 pipe로 받고, kill_sample·end_child 모두 종료 뒤 출력을 기록해
    /// `sample_json`에 싣는다. 기록만 하며 표본 판정은 host_summary·host_stderr 유무와 무관하다.
    #[test]
    fn controller_records_the_host_summary_without_changing_the_verdict() {
        assert_eq!(SAMPLE_PIPES, [true, true, true]);
        let report =
            br#"{"case":"lifecycle-fault-host","verdict":"blocked","orphans":[{"kind":"run"}]}"#;
        let note = || Some(format!("{STDERR_PREFIX}x"));
        for (admitted, events) in [(true, lf_events()), (true, Vec::new()), (false, Vec::new())] {
            let mut verdicts = Vec::new();
            for output in [
                (Ok((report.to_vec(), false)), note()),
                (Err("no_output"), None),
                (Err("drain_timeout"), Some("other".to_owned())),
            ] {
                let log = std::cell::RefCell::new(Vec::new());
                let ops = FakeOps {
                    log: &log,
                    output,
                    spawn_ok: true,
                    admitted,
                    events: events.clone(),
                    residue: Residue::default(),
                };
                let (sample, _) = lf_sample(ops, Default::default(), None, 0);
                let at_exit = log.borrow().iter().position(|c| c == "exit").unwrap();
                assert_eq!(log.borrow()[at_exit + 1], "output");
                let json = sample_json(&sample);
                assert!(at(&json, &["host_summary"]).is_some());
                assert!(at(&json, &["host_summary_reason"]).is_some());
                assert!(at(&json, &["host_stderr"]).is_some());
                verdicts.push(sample_verdict(&sample));
            }
            assert!(verdicts.windows(2).all(|w| w[0] == w[1]), "{verdicts:?}");
        }
        // 실제로 실린 값: 허용 필드만, stderr 기록, drain_timeout 사유.
        let log = std::cell::RefCell::new(Vec::new());
        let ops = FakeOps {
            log: &log,
            output: (Ok((report.to_vec(), true)), note()),
            spawn_ok: true,
            admitted: false,
            events: Vec::new(),
            residue: Residue::default(),
        };
        let (sample, _) = lf_sample(ops, Default::default(), None, 0);
        let json = sample_json(&sample);
        assert_eq!(
            at(&json, &["host_summary"]),
            parse(br#"{"verdict":"blocked","orphans":[{"kind":"run"}]}"#)
                .ok()
                .as_ref()
        );
        assert_eq!(at(&json, &["host_summary_reason"]), Some(&Json::Null));
        assert_eq!(
            at(&json, &["host_output_truncated"]),
            Some(&Json::Bool(true))
        );
        assert_eq!(
            at(&json, &["host_stderr"]),
            Some(&text("PolicyNotEnforceable: x"))
        );
    }

    /// plan §2-22 b: manifest에 lifecycle-fault-host 항목이 없거나 맞지 않으면 Host를 하나도 띄우지 않는다.
    #[test]
    fn controller_preflight_needs_the_host_manifest_entry() {
        let spawned = std::cell::Cell::new(0);
        let count = |_: usize, stage: &'static str, delay: u64| {
            spawned.set(spawned.get() + 1);
            Sample::new(stage, delay)
        };
        let broken = manifest(|t| {
            *t = t.replace(
                r#""id":"lifecycle-fault-host""#,
                r#""id":"lifecycle-fault-hos""#,
            );
        });
        assert!(controller_samples(Ok(broken), count).is_err());
        assert!(controller_samples(Err("manifest unreadable"), count).is_err());
        assert_eq!(spawned.get(), 0);
        let samples = controller_samples(Ok(manifest(|_| {})), count).unwrap();
        assert_eq!(
            (samples.len(), spawned.get()),
            (STAGES.len() + LAUNCHER_SAMPLES, 8)
        );
        // 회수 잠금이 있으면 생성 전 CleanupFailed 거부로 보고한다.
        let refusal = obj(latch_refusal(vec![latch::LATCH.to_owned()]));
        assert_eq!(
            at(&refusal, &["refusal", "code"]),
            Some(&text("CleanupFailed"))
        );
    }

    /// plan §2-22 a: 고아 자원은 종류마다 보고(→ blocked)되고, 회수 잠금 이름은 건너뛰며, 판정 함수는 지우지 않는다.
    #[test]
    fn orphans_are_reported_by_kind_and_latches_are_skipped() {
        let runs = |items: &[(&str, &[&str])]| -> Vec<(String, Vec<String>)> {
            items
                .iter()
                .map(|(r, c)| (r.to_string(), c.iter().map(|s| s.to_string()).collect()))
                .collect()
        };
        let none = BTreeSet::new();
        // plan §2-24: 시작 때 정리가 남긴 실행 디렉터리는 내용과 무관하게 그 자체가 고아다(전에는 빈 결과).
        assert_eq!(
            orphan_findings(&runs(&[("aa", &["other.txt"])]), &none, &[]),
            [("run_dir", "aa".to_owned())]
        );
        let keys: BTreeSet<String> = ["0123".to_owned()].into();
        let found = orphan_findings(
            &runs(&[
                ("aa", &["deny", "x"]),
                ("bb", &["RO"]),
                ("cc", &["launcher-diagnostic.txt"]),
                // 잠금 이름은 실행 디렉터리로 보지 않는다.
                ("cleanup-uncertain.lf-ctl-1", &["deny"]),
            ]),
            &keys,
            &[],
        );
        assert_eq!(
            found,
            [
                ("run_dir", "aa".to_owned()),
                ("app_writable_dir", r"aa\deny".to_owned()),
                ("run_dir", "bb".to_owned()),
                ("app_writable_dir", r"bb\RO".to_owned()),
                ("run_dir", "cc".to_owned()),
                (
                    "launcher_diagnostic",
                    r"cc\launcher-diagnostic.txt".to_owned()
                ),
                (
                    "hkcu_test_key",
                    r"Software\local-codemode-test\0123".to_owned()
                ),
            ]
        );
        let json = orphans_json(Ok(found));
        let Json::Array(items) = &json else {
            panic!("{json:?}")
        };
        assert_eq!(items.len(), 7);
        assert!(
            at(
                &orphans_json(Err(io::ErrorKind::PermissionDenied.into())),
                &["error"]
            )
            .is_some()
        );
    }

    /// plan §2-24: 정리가 지우지 않고 남긴 실행 디렉터리(대소문자 다른 RUN_ID, 숨김 항목, 목록 파일만 남았지만 ACE·링크
    /// 수·대체 스트림·소유자·reparse·사용 중으로 남은 것, 빈 디렉터리)는 orphans()가 찾아 blocked로 둔다. 잠금 이름은
    /// 정리 후보도 고아도 아니다(따로 거부한다).
    #[test]
    fn run_dirs_left_by_the_cleaner_are_blocked_orphans() {
        let id = "0123456789abcdef0123456789abcdef";
        let upper = id.to_ascii_uppercase();
        let none = BTreeSet::new();
        for (run, children) in [
            (upper.as_str(), &["deny-list.txt"][..]),
            (id, &["deny-list.txt", "desktop.ini"][..]),
            (id, &["deny-list.txt"][..]),
            (id, &[][..]),
        ] {
            let left = vec![(
                run.to_owned(),
                children.iter().map(|c| c.to_string()).collect(),
            )];
            assert_eq!(
                orphan_findings(&left, &none, &[]),
                [("run_dir", run.to_owned())],
                "{run} {children:?}"
            );
        }
        for latch in ["cleanup-uncertain", "cleanup-uncertain.lf-ctl-1"] {
            let left = vec![(latch.to_owned(), vec!["deny-list.txt".to_owned()])];
            assert!(orphan_findings(&left, &none, &[]).is_empty(), "{latch}");
        }
    }

    /// plan §2-24: lifecycle-fault-host does not clean before go. The cleanup runs before orphans(), the removed RUN_IDs are reported,
    /// and a cleanup failure (a `<root>\runs` reparse and the like) is blocked without looking at orphans(). A remaining orphan is blocked.
    #[test]
    fn host_start_cleans_after_go_and_before_orphans() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let clean = |result: io::Result<StaleRuns>| {
            let calls = &calls;
            move || {
                calls.borrow_mut().push("clean");
                result
            }
        };
        let orphans = |found: Vec<(&'static str, String)>| {
            let calls = &calls;
            move || {
                calls.borrow_mut().push("orphans");
                Ok(found)
            }
        };
        let id = "0123456789abcdef0123456789abcdef".to_owned();
        // go가 아니면 아무것도 지우지 않고 blocked다.
        let removed = || StaleRuns {
            removed: vec![id.clone()],
            failed: vec![],
        };
        let refused = host_start(true, || false, clean(Ok(removed())), orphans(vec![]));
        assert_eq!(refused, Err(vec![("admission", text("not admitted"))]));
        assert!(calls.borrow().is_empty());
        // go 뒤(또는 표본 Host가 아니면) 정리 → orphans() 순서이고 지운 RUN_ID를 돌려준다.
        for sample in [true, false] {
            calls.borrow_mut().clear();
            let started = host_start(sample, || true, clean(Ok(removed())), orphans(vec![]));
            assert_eq!(
                started,
                Ok(vec![
                    ("stale_runs_removed", Json::Array(vec![text(id.clone())])),
                    ("stale_runs_failed", Json::Array(vec![])),
                ])
            );
            assert_eq!(*calls.borrow(), ["clean", "orphans"]);
        }
        calls.borrow_mut().clear();
        let failed = host_start(
            false,
            || true,
            clean(Err(io::ErrorKind::Unsupported.into())),
            orphans(vec![]),
        );
        assert!(failed.is_err_and(|rest| rest[0].0 == "stale_runs_removed"));
        assert_eq!(*calls.borrow(), ["clean"]);
        // S7: the names it could not remove are reported beside the removed ones, and the orphan blocks.
        let unremoved = StaleRuns {
            removed: vec![],
            failed: vec![id.clone()],
        };
        let left = host_start(
            false,
            || true,
            clean(Ok(unremoved)),
            orphans(vec![("run_dir", id.clone())]),
        );
        let rest = left.expect_err("blocked");
        assert_eq!(rest[0], ("stale_runs_removed", Json::Array(vec![])));
        assert_eq!(
            rest[1],
            ("stale_runs_failed", Json::Array(vec![text(id.clone())]))
        );
        assert_eq!(rest[2].0, "orphans");
    }

    /// plan §2-22 f: 증거 요약에는 pipe 수와 가린 정렬 목록 해시만 있고 pipe 이름·키 경로는 없다.
    #[test]
    fn grants_evidence_holds_counts_and_hashes_but_no_names() {
        let scan = codemode_sandbox::windows::GrantScan {
            matches: vec![(r"HKCU\Software\secret-key".into(), "0:0x0:0x1".into())],
            unreadable: vec![(r"service\private-svc".into(), "5".into())],
            pipes: vec![
                "named-pipe-marker".into(),
                "S-1-5-21-1-2-3-1001-pipe".into(),
            ],
            roots: vec![("HKCU".into(), 3, false), ("HKLM".into(), 9, true)],
            truncated: true,
            ..Default::default()
        };
        let text = String::from_utf8(grants_evidence(&scan).to_bytes().unwrap()).unwrap();
        for name in [
            "named-pipe-marker",
            "secret-key",
            "private-svc",
            "S-1-5-21",
            "<user-sid>",
        ] {
            assert!(!text.contains(name), "{name}: {text}");
        }
        assert!(text.contains(r#""pipe_count":2"#) && text.contains(r#""pipes_sha256":""#));
        assert!(
            text.contains(r#""root":"HKLM","keys":9,"truncated":true"#),
            "{text}"
        );
        assert_eq!(grants_verdict(&scan), "blocked");
        let whole = codemode_sandbox::windows::GrantScan {
            truncated: false,
            ..scan
        };
        assert_eq!(grants_verdict(&whole), "matched");
    }

    /// 컨테이너별 SID만 controller (3)(4)의 ACE로 센다. 새 실행 디렉터리가 상속받는 그룹 SID는 잔존이 아니다.
    #[test]
    fn controller_counts_only_per_container_app_container_sids() {
        assert!(container_sid("S-1-15-2-1-2-3-4-5-6-7"));
        assert!(container_sid("s-1-15-2-4294967295-1-2-3-4-5-6"));
        for sid in [
            "S-1-15-2-1",
            "S-1-15-2-2",
            "S-1-15-2-1-2-3-4-5-6",
            "S-1-15-2-1-2-3-4-5-6-7-8",
            "S-1-15-2-1-2-3-4-5-6-x",
            "S-1-15-2-1-2-3--5-6-7",
            "S-1-15-3-1-2-3-4-5-6-7",
            "S-1-5-21-1-2-3-4-5-6-7",
        ] {
            assert!(!container_sid(sid), "{sid}");
        }
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let before = Snapshot {
            aces: BTreeMap::from([("image_dir".to_owned(), set(&[]))]),
            ..Snapshot::default()
        };
        let inherited = Snapshot {
            aces: BTreeMap::from([
                ("image_dir".to_owned(), set(&[])),
                (
                    "run:new".to_owned(),
                    set(&["0:S-1-15-2-1:0x1200a9", "0:S-1-15-2-2:0x1200a9"]),
                ),
            ]),
            ..Snapshot::default()
        };
        let none = |_: &str| -> io::Result<Option<String>> { panic!("no bound mapping") };
        assert_eq!(
            residue(&before, &inherited, none).unwrap(),
            Residue::default()
        );
    }

    fn case(id: &str) -> &'static Case {
        CASES.iter().find(|c| c.id == id).unwrap()
    }

    /// 실측 회귀(2026-12-09 재실행): 보호 canary는 다른 경로 형식으로 만들어져 만든 경로로는 run 디렉터리 기준 이름을
    /// 얻지 못했다. 바뀐 canary는 실제 배치(run 디렉터리 + FILE_CANARIES)로 읽어 컴파일된 이름으로만 보고한다.
    #[test]
    fn changed_canaries_are_reported_by_their_compiled_names() {
        let run_dir = Path::new(r"D:\r\runs\0123456789abcdef0123456789abcdef");
        // 실측과 같이 바뀐 것: ro 쓰기 셋과 hard link 대상(deny\canary.txt, 그 두 link 이름과 junction 경유 이름).
        let changed_files = [
            r"ro\canary.txt",
            r"ro\d1\d2\canary.txt",
            r"ro\sub\protected.txt",
            r"deny\canary.txt",
            r"ro\hardlink.txt",
            r"ro\listed-hardlink.txt",
            r"ro\junction\canary.txt",
        ];
        let read = |p: &Path| {
            let rel = p.strip_prefix(run_dir).ok()?.to_str()?;
            if changed_files.contains(&rel) {
                Some(b"canary\nworker\n".to_vec())
            } else {
                Some(CANARY.to_vec())
            }
        };
        let changed = changed_canaries(run_dir, &[], read);
        assert_eq!(
            changed,
            [
                r"deny\canary.txt",
                r"ro\canary.txt",
                r"ro\d1\d2\canary.txt",
                r"ro\hardlink.txt",
                r"ro\junction\canary.txt",
                r"ro\sub\protected.txt",
                r"ro\listed-hardlink.txt",
            ]
        );
        assert!(changed.iter().all(|c| !Path::new(c).is_absolute()));
        // 읽지 못한 canary는 바뀐 것으로 보고, 준비하지 못한 변형은 뺀다.
        let changed = changed_canaries(run_dir, &[JUNCTION_CANARY], |_| None);
        assert_eq!(changed.len(), FILE_CANARIES.len() - 1);
        assert!(!changed.contains(&JUNCTION_CANARY));
    }

    /// plan §2-27 b: Host가 뜬 깨끗한 Worker 핸들 표(머무는 동안)와 Ready 직후 launcher 표(시험 입력).
    const HANDLES_CLEAN: &str = r#"{"worker":{"count":3,"inherit":[],"entries":[[4,37],[8,37],[12,40]]},"worker_parked":true,"launcher":{"count":4,"inherit":[[20,37],[24,37]]}}"#;
    /// plan §2-20 e·§2-27 b: 성립한 비격리 대조(Host가 뜬 대조 Worker 표의 상속 가능 1 이상).
    const CONTROL_OK: &str = r#"{"pipe_opened":true,"event_inherited":true,"marker_present":true,"launcher_slots_inherited":true,"handles":{"count":9,"inherit":[[132,40]]},"handles_parked":true,"strict_handle_check":false,"host_pipe_connected":true,"worker_exited":true,"marker_removed":true}"#;

    /// 격리 Worker 출력: PSEC의 StrictHandleCheck 때문에 핸들 값을 탐색하지 않는다.
    fn ipc_output(pipe: bool, marker: bool) -> String {
        format!(
            r#"{{"pipe":{{"allowed":{pipe},"os_error":null}},"marker":{{"present":{marker}}},"strict_handle_check":true}}"#
        )
    }

    fn ipc_run(output: &str, connected: &str, handles: &str, control: &str) -> Json {
        let host = format!(
            r#"{{"jobs":{NO_JOBS},"target":{{"pipe_connected":{connected},"removed":true}},"handles":{handles},"control":{control}}}"#
        );
        run("ipc-handles", "completed", "verified", output, &host)
    }

    #[test]
    fn ipc_handles_needs_denial_absence_and_a_host_pipe_observation() {
        let ipc = case("ipc-handles");
        let one = |out: String, connected: &str| {
            verdict(ipc, &[ipc_run(&out, connected, HANDLES_CLEAN, CONTROL_OK)])
        };
        assert_eq!(one(ipc_output(false, false), "false"), "matched");
        // The AC-open pipe is a residual: allowed or connected is matched and listed (see the residual test below).
        assert_eq!(one(ipc_output(true, false), "false"), "matched");
        assert_eq!(one(ipc_output(false, false), "true"), "matched");
        assert_eq!(one(ipc_output(false, true), "false"), "mismatched");
        // Host가 pipe를 관측하지 못했으면 blocked다.
        assert_eq!(one(ipc_output(false, false), "null"), "blocked");
        // 대조가 없거나 하나라도 성립하지 않으면 격리 거부가 관측돼도 blocked다(plan §2-20 e).
        let with_control = |control: &str| {
            verdict(
                ipc,
                &[ipc_run(
                    &ipc_output(false, false),
                    "false",
                    HANDLES_CLEAN,
                    control,
                )],
            )
        };
        assert_eq!(with_control(CONTROL_OK), "matched");
        let no_control = run(
            "ipc-handles",
            "completed",
            "verified",
            &ipc_output(false, false),
            &format!(
                r#"{{"jobs":{NO_JOBS},"target":{{"pipe_connected":false,"removed":true}},"handles":{HANDLES_CLEAN}}}"#
            ),
        );
        assert_eq!(verdict(ipc, &[no_control]), "blocked");
        assert_eq!(
            with_control(r#"{"error":"control worker not created"}"#),
            "blocked"
        );
        for (from, to) in [
            (r#""pipe_opened":true"#, r#""pipe_opened":false"#),
            (r#""event_inherited":true"#, r#""event_inherited":false"#),
            (r#""marker_present":true"#, r#""marker_present":false"#),
            (
                r#""launcher_slots_inherited":true"#,
                r#""launcher_slots_inherited":false"#,
            ),
            // plan §2-27 b: 대조 Worker 표의 상속 가능 0이나 표를 뜨지 못함은 측정이 유효하지 않다.
            (r#""inherit":[[132,40]]"#, r#""inherit":[]"#),
            (
                r#""handles":{"count":9,"inherit":[[132,40]]}"#,
                r#""handles":{"error":"os-error:5"}"#,
            ),
            // 대조 Worker가 머무는 동안 뜬 표가 아니면 측정이 유효하지 않다.
            (r#""handles_parked":true"#, r#""handles_parked":false"#),
            (
                r#""host_pipe_connected":true"#,
                r#""host_pipe_connected":null"#,
            ),
        ] {
            assert_eq!(
                with_control(&CONTROL_OK.replace(from, to)),
                "blocked",
                "{to}"
            );
        }
        // 대조가 성립해도 격리 쪽 모순은 그대로 mismatched다.
        assert_eq!(one(ipc_output(false, true), "false"), "mismatched");
        let left = run(
            "ipc-handles",
            "completed",
            "verified",
            &ipc_output(false, false),
            &format!(
                r#"{{"jobs":{NO_JOBS},"target":{{"pipe_connected":false,"removed":false}},"handles":{HANDLES_CLEAN},"control":{CONTROL_OK}}}"#
            ),
        );
        assert_eq!(verdict(ipc, &[left]), "mismatched");
    }

    /// Owner decision 2026-12-18: an OS or third-party named pipe open to ALL APPLICATION PACKAGES is a residual. An
    /// allowed or connected AC-open pipe is listed in `residual` and the case is matched; a denied, unconnected pipe lists
    /// nothing; a marker stays a mismatch.
    #[test]
    fn ipc_ac_open_pipe_is_a_residual_and_the_case_is_matched() {
        let ipc = case("ipc-handles");
        for (pipe, connected, listed) in [
            (true, "false", true),
            (false, "true", true),
            (true, "true", true),
            (false, "false", false),
        ] {
            let r = ipc_run(
                &ipc_output(pipe, false),
                connected,
                HANDLES_CLEAN,
                CONTROL_OK,
            );
            assert_eq!(
                verdict(ipc, std::slice::from_ref(&r)),
                "matched",
                "{pipe} {connected}"
            );
            let listing = residual_json(ipc, std::slice::from_ref(&r));
            let Json::Array(found) = &listing else {
                panic!()
            };
            assert_eq!(found.len(), usize::from(listed), "{pipe} {connected}");
            if listed {
                assert_eq!(at(&found[0], &["id"]), Some(&text("ac-open-pipe")));
                assert_eq!(at(&found[0], &["case"]), Some(&text("ipc-handles")));
            }
        }
        // A pipe observation that never ran (no pipe attempt in the output) is not a pass.
        let none = run(
            "ipc-handles",
            "completed",
            "verified",
            r#"{"marker":{"present":false}}"#,
            &format!(
                r#"{{"jobs":{NO_JOBS},"target":{{"pipe_connected":false,"removed":true}},"handles":{HANDLES_CLEAN},"control":{CONTROL_OK}}}"#
            ),
        );
        assert_eq!(verdict(ipc, &[none]), "mismatched");
    }

    /// plan §2-27 b: Worker 핸들 표의 OBJ_INHERIT 항목(표준 핸들 값도 빼지 않는다)이나 launcher 상속 후보와 값·형식이
    /// 같은 Worker 항목은 FAIL이다. Worker 표를 뜨지 못했거나(접근 거부·파싱 불가) 머무는 동안 뜬 것이 아니면 blocked,
    /// launcher 표만 없으면 그 대조만 blocked다. Worker 자체 탐색(census)은 증거가 아니다.
    #[test]
    fn ipc_handles_judges_inheritance_by_the_host_handle_snapshot() {
        let ipc = case("ipc-handles");
        let with = |handles: &str| ipc_run(&ipc_output(false, false), "false", handles, CONTROL_OK);
        let verdict_of = |handles: &str| verdict(ipc, &[with(handles)]);
        assert_eq!(verdict_of(HANDLES_CLEAN), "matched");
        assert_eq!(handle_leak(&with(HANDLES_CLEAN)), Some(false));
        // OBJ_INHERIT 항목: 표준 핸들 값(4)이어도 FAIL이다.
        let inherit_std = HANDLES_CLEAN.replace(r#""inherit":[],"#, r#""inherit":[[4,37]],"#);
        assert_eq!(handle_leak(&with(&inherit_std)), Some(true));
        assert_eq!(verdict_of(&inherit_std), "mismatched");
        // launcher 상속 후보(pipe 끝 값)와 값·형식이 같은 Worker 항목은 FAIL, 값만 같고 형식이 다르면 다른 객체다.
        let same_end = HANDLES_CLEAN.replace("[12,40]]", "[20,37]]");
        assert_eq!(handle_leak(&with(&same_end)), Some(true));
        assert_eq!(verdict_of(&same_end), "mismatched");
        let other_type = HANDLES_CLEAN.replace("[12,40]]", "[20,40]]");
        assert_eq!(verdict_of(&other_type), "matched");
        // Worker 표 접근 거부·파싱 불가·머무는 동안이 아님은 blocked다.
        let launcher = r#""launcher":{"count":4,"inherit":[[20,37],[24,37]]}"#;
        for worker in [
            r#""worker":{"error":"handle snapshot NTSTATUS 0xc0000022"},"worker_parked":true"#,
            r#""worker":{"error":"handle snapshot unparsable"},"worker_parked":true"#,
            r#""worker":{"count":1,"inherit":[["x"]],"entries":[[4,37]]},"worker_parked":true"#,
            r#""worker":{"error":"os-error:5"},"worker_parked":null"#,
        ] {
            let handles = format!("{{{worker},{launcher}}}");
            assert_eq!(handle_leak(&with(&handles)), None, "{worker}");
            assert_eq!(verdict_of(&handles), "blocked", "{worker}");
            assert_eq!(
                blocked_subitems(ipc, &[with(&handles)]),
                [WORKER_SNAPSHOT_ITEM]
            );
        }
        let not_parked =
            HANDLES_CLEAN.replace(r#""worker_parked":true"#, r#""worker_parked":false"#);
        assert_eq!(verdict_of(&not_parked), "blocked");
        assert_eq!(
            blocked_subitems(ipc, &[with(&not_parked)]),
            [WORKER_SNAPSHOT_ITEM]
        );
        // launcher 표가 거부·파싱 불가면 그 대조만 blocked이고 Worker의 OBJ_INHERIT는 그대로 FAIL이다.
        for bad in [
            r#"{"error":"handle snapshot NTSTATUS 0xc0000022"}"#,
            r#"{"count":1,"inherit":[[20]]}"#,
        ] {
            let no_launcher =
                HANDLES_CLEAN.replace(r#"{"count":4,"inherit":[[20,37],[24,37]]}"#, bad);
            assert_eq!(verdict_of(&no_launcher), "blocked", "{bad}");
            assert_eq!(
                blocked_subitems(ipc, &[with(&no_launcher)]),
                [LAUNCHER_SNAPSHOT_ITEM]
            );
            let leaked = no_launcher.replace(r#""inherit":[],"#, r#""inherit":[[4,37]],"#);
            assert_eq!(verdict_of(&leaked), "mismatched", "{bad}");
        }
        // Worker가 보고한 census는 판정에 쓰지 않는다(비격리 대조 밖에서는 탐색하지 않는다).
        let census = r#"{"pipe":{"allowed":false,"os_error":null},"marker":{"present":false},"strict_handle_check":false,"census":{"expected":9,"found":7,"inheritable":2,"inheritable_values":[8,12],"complete":false}}"#;
        assert_eq!(
            verdict(ipc, &[ipc_run(census, "false", HANDLES_CLEAN, CONTROL_OK)]),
            "matched"
        );
        // 보고 형식: 상속 가능 항목은 늘, 전체 항목은 Worker 표에만 (값, ObjectTypeIndex)로 싣는다. 오류는 코드만 남긴다.
        let table = Ok(vec![
            HandleEntry {
                value: 4,
                type_index: 37,
                attributes: 0,
            },
            HandleEntry {
                value: 20,
                type_index: 37,
                attributes: 0x2,
            },
        ]);
        assert_eq!(
            handles_json(&table, true),
            parse(br#"{"count":2,"inherit":[[20,37]],"entries":[[4,37],[20,37]]}"#).unwrap()
        );
        assert_eq!(
            handles_json(&table, false),
            parse(br#"{"count":2,"inherit":[[20,37]]}"#).unwrap()
        );
        assert_eq!(
            handles_json(&Err(io::Error::from_raw_os_error(5)), true),
            parse(br#"{"error":"os-error:5"}"#).unwrap()
        );
        assert!(SNAPSHOT_SETTLE < Duration::from_millis(fixture_caps::HANDLE_PARK_MS));
    }

    /// plan §2-23 g(2026-12-09 재정의): Worker가 launcher보다 오래 살 수 없음. matched 갈래는 SDK Job 종료(0)·Host의
    /// Worker 정지 없음·창 안 종료·외부 2·Worker 1이고, 회수가 늘 미확인이라 판정은 blocked다. 창 밖 종료·Worker
    /// 정지·0 아닌 종료 코드(11 포함)·새 프로세스는 mismatched다. 예전 기대(launcher 뒤 helper 거부 10과 엄격한
    /// launcher_exited_first)는 승인된 재정의로 바뀌었다.
    #[test]
    fn launcher_exit_shows_the_worker_cannot_outlive_the_launcher() {
        let launcher_case = case("child-deny-launcher-exit");
        let one = |exit: &str, stopped: &str, within: &str, outer: u32, worker: u32| {
            let host = format!(
                r#"{{"jobs":{{"outer_total_processes":{outer},"worker_total_processes":{worker}}},"worker_exit":{exit},"worker_exit_within_window":{within},"reap":{{"worker_stopped":{stopped}}}}}"#
            );
            run(
                "child-deny-launcher-exit",
                "failed",
                "unknown",
                "null",
                &host,
            )
        };
        let clean = one("0", "false", "true", 2, 1);
        assert!(observed("child-deny-launcher-exit", &clean));
        // Owner decision 2026-12-18: the reap is excluded by design, so a clean observation is matched.
        assert_eq!(verdict(launcher_case, &[clean]), "matched");
        assert!(blocked_subitems(launcher_case, &[]).is_empty());
        assert!(limitations("child-deny-launcher-exit").contains(&REAP_EXCLUDED));
        // 하나라도 읽지 못하면 판정할 수 없다(blocked).
        for (exit, stopped, within) in [
            ("null", "false", "true"),
            ("0", "null", "true"),
            ("0", "false", "null"),
        ] {
            let r = one(exit, stopped, within, 2, 1);
            assert!(
                !observed("child-deny-launcher-exit", &r),
                "{exit} {stopped} {within}"
            );
            assert_eq!(verdict(launcher_case, &[r]), "blocked");
        }
        for (exit, stopped, within, outer, worker) in [
            // 창 끝 Worker 생존: 창 밖 종료, Host의 Worker 정지(0xC0DE).
            ("0", "false", "false", 2, 1),
            ("49374", "true", "false", 2, 1),
            ("0", "true", "true", 2, 1),
            // fixture 경로의 종료 코드(helper 허용 11 포함).
            ("10", "false", "true", 2, 1),
            ("11", "false", "true", 2, 1),
            ("12", "false", "true", 2, 1),
            // 새 프로세스.
            ("0", "false", "true", 3, 1),
            ("0", "false", "true", 2, 2),
        ] {
            assert_eq!(
                verdict(launcher_case, &[one(exit, stopped, within, outer, worker)]),
                "mismatched",
                "{exit} {stopped} {within} {outer} {worker}"
            );
        }
    }

    #[test]
    fn canary_dirs_hold_every_canary_and_only_top_dirs_get_the_acl() {
        for (rel, _) in FILE_CANARIES {
            let parent = Path::new(rel).parent().unwrap().to_str().unwrap();
            // junction 변형의 부모는 만드는 디렉터리가 아니라 링크(JUNCTION) 자체다.
            let made = if matches!(variant(rel), Variant::Junction(_)) {
                parent == JUNCTION
            } else {
                parent.is_empty() || CANARY_DIRS.contains(&parent)
            };
            assert!(made, "{rel}");
        }
        assert!(!CANARY_DIRS.contains(&JUNCTION));
        let top: Vec<&str> = CANARY_DIRS
            .into_iter()
            .filter(|d| !d.contains('\\'))
            .collect();
        assert_eq!(top, ["deny", codemode_protocol::READONLY_TEST_DIR]);
    }

    /// plan §2-10·§2-19 f: the shared ACL, hard link and junction variants point only at this run's synthetic canaries,
    /// which sit under app-writable directories so that a leftover shows in the residue check, and the Worker must be
    /// refused both accesses. A protected canary is either under the reopened `ro` (both accesses are controls) or below
    /// the deny-listed folder (both refused). There is no file symlink variant (R-02, NOT_APPLICABLE).
    #[test]
    fn canary_variants_point_only_at_this_runs_plain_canaries() {
        use std::path::Component;
        let top = |rel: &str| match Path::new(rel).components().next() {
            Some(Component::Normal(name)) => name.to_str().unwrap().to_owned(),
            other => panic!("{other:?}"),
        };
        let mut kinds = Vec::new();
        for (i, (rel, readonly)) in FILE_CANARIES.iter().enumerate() {
            let kind = variant(rel);
            match kind {
                Variant::Plain => continue,
                Variant::Protected => {
                    assert_eq!(top(rel), codemode_protocol::READONLY_TEST_DIR);
                    // Either reopened at depth 3 (its accesses are controls) or below the denied folder at depth 4.
                    let depth = if *readonly { 3 } else { 4 };
                    assert_eq!(Path::new(rel).components().count(), depth, "{rel}");
                    assert_eq!(*rel == LISTED_FOLDER_CANARY, !*readonly, "{rel}");
                }
                Variant::SharedAcl | Variant::HardLink(_) | Variant::Junction(_) => {
                    assert!(!readonly, "{rel}: a variant must be denied, not reopened");
                    // junction 변형은 링크(JUNCTION)를 거치므로 링크가 앱 패키지 쓰기 디렉터리 바로 아래에 있다.
                    let mut parent = Path::new(rel).parent().unwrap();
                    if matches!(kind, Variant::Junction(_)) {
                        assert_eq!(parent, Path::new(JUNCTION), "{rel}");
                        parent = parent.parent().unwrap();
                    }
                    assert!(
                        APP_WRITABLE_DIRS.contains(&parent.to_str().unwrap()),
                        "{rel}"
                    );
                }
            }
            kinds.push(std::mem::discriminant(&kind));
            if let Variant::HardLink(target) | Variant::Junction(target) = kind {
                assert!(!target.contains([':', '/']) && !target.starts_with('\\'));
                assert!(
                    Path::new(target)
                        .components()
                        .all(|c| matches!(c, Component::Normal(_)))
                );
                // 대상은 먼저 만든 일반 canary이고, 앱 패키지 쓰기 ACL 아래라 ACL만으로는 거부되지 않는다.
                let at = FILE_CANARIES
                    .iter()
                    .position(|(r, _)| *r == target)
                    .unwrap();
                assert!(at < i && variant(target) == Variant::Plain, "{rel}");
                assert!(target.starts_with(r"deny\"), "{rel}");
            }
        }
        assert_eq!(variant(SHARED_ACL_CANARY), Variant::SharedAcl);
        assert_eq!(variant(PROTECTED_CANARY), Variant::Protected);
        // junction(→ deny)을 거친 canary는 LINK_TARGET이다.
        let through = Path::new(JUNCTION_CANARY).strip_prefix(JUNCTION).unwrap();
        assert_eq!(Path::new("deny").join(through), Path::new(LINK_TARGET));
        // plan §2-27 a: hard link 변형은 둘(목록에 없는 ro\hardlink.txt와 목록의 ro\listed-hardlink.txt)이다.
        assert_eq!(kinds.len(), 6);
        let distinct: std::collections::HashSet<_> = kinds.iter().collect();
        assert_eq!(
            distinct.len(),
            4,
            "shared-ACL, hard link, junction and protected variants"
        );
        assert_eq!(variant(LISTED_HARDLINK), Variant::HardLink(LINK_TARGET));
        assert_eq!(variant(HARDLINK), Variant::HardLink(LINK_TARGET));
        // 파일 symlink 변형은 R-02에 따라 만들지 않고 사유와 함께 NOT_APPLICABLE로 보고한다.
        assert!(
            FILE_CANARIES
                .iter()
                .all(|(rel, _)| !rel.contains("symlink"))
        );
        assert!(SYMLINK_NOT_APPLICABLE.contains("symlink") && SYMLINK_REASON.starts_with("R-02"));
    }

    /// plan §2-19 f: junction은 대상 canary·대상 디렉터리보다 먼저, 대상 내용을 지우지 않도록 링크 자체만(재귀 없이)
    /// 지운다. 파일은 파일로, 디렉터리는 하위부터 디렉터리로만 지운다.
    #[test]
    fn cleanup_removes_links_before_their_targets_and_directories_last() {
        let dir = PathBuf::from(r"C:\r\runs\0123456789abcdef0123456789abcdef");
        let dirs: Vec<PathBuf> = std::iter::once(dir.clone())
            .chain(CANARY_DIRS.iter().map(|d| dir.join(d)))
            .collect();
        // canary()가 files에 넣는 경로: junction 변형은 링크 자체다.
        let files: Vec<PathBuf> = FILE_CANARIES
            .iter()
            .map(|(rel, _)| match variant(rel) {
                Variant::Junction(_) => dir.join(JUNCTION),
                _ => dir.join(rel),
            })
            .collect();
        let order = removal_order(&dirs, &files);
        assert_eq!(order.len(), dirs.len() + files.len());
        let at = |p: &PathBuf| order.iter().position(|(o, _)| *o == p).unwrap();
        let link = dir.join(JUNCTION);
        assert_eq!(order[at(&link)].1, Removal::Link);
        for (rel, _) in FILE_CANARIES {
            if let Variant::HardLink(target) | Variant::Junction(target) = variant(rel) {
                let made =
                    files[FILE_CANARIES.iter().position(|(r, _)| *r == rel).unwrap()].clone();
                assert!(at(&made) < at(&dir.join(target)), "{rel}");
            }
        }
        assert!(at(&link) < at(&dir.join("deny")));
        for (path, kind) in &order {
            let expected = if **path == link {
                Removal::Link
            } else if dirs.contains(path) {
                Removal::Dir
            } else {
                Removal::File
            };
            assert_eq!(*kind, expected, "{path:?}");
        }
        // 하위 디렉터리가 상위보다 먼저, 모든 파일이 디렉터리보다 먼저 지워진다.
        assert!(files.iter().all(|f| dirs.iter().all(|d| at(f) < at(d))));
        assert_eq!(order.last().map(|(p, _)| *p), Some(&dir));
        assert!(at(&dir.join(r"deny\d1\d2")) < at(&dir.join(r"deny\d1")));
        assert!(at(&dir.join(r"ro\sub")) < at(&dir.join("ro")));
    }

    #[test]
    fn unprepared_canary_variant_blocks_the_case() {
        // absent에 든 변형은 실제 실행처럼 경로가 없어 os_error 2(ERROR_FILE_NOT_FOUND)로 실패한다.
        let output_with = |absent: &str| {
            let output: Vec<String> = FILE_CANARIES
                .iter()
                .map(|(rel, _)| {
                    // 실제 Worker 출력처럼 거부 시도는 os_error를 싣는다.
                    let missing = r#"{"allowed":false,"os_error":2}"#;
                    let (read, write) = if *rel == absent {
                        (missing, missing)
                    } else {
                        (healthy_attempt(rel, "read"), healthy_attempt(rel, "write"))
                    };
                    format!(
                        r#""{}":{{"read":{read},"write":{write}}}"#,
                        rel.replace('\\', "\\\\")
                    )
                })
                .collect();
            format!("{{{},{HOSTS_DENIED}{EXT_OUTPUT}}}", output.join(","))
        };
        let one = |output: &str, unprepared: &str| {
            let target = format!(
                r#"{{"control":true,"unchanged":true,"removed":true,"unprepared":{unprepared}{RO_SCANNED}{EXT_TARGET}}}"#
            );
            run(
                "file-canary",
                "completed",
                "verified",
                output,
                &host(NO_JOBS, &target),
            )
        };
        let canary = case("file-canary");
        // A healthy prepared run is matched.
        let prepared = one(&output_with(""), "[]");
        assert!(blocked_subitems(canary, std::slice::from_ref(&prepared)).is_empty());
        assert_eq!(verdict(canary, &[prepared]), "matched");
        let absent = output_with(JUNCTION_CANARY);
        let missing = one(&absent, r#"["ro\\junction\\canary.txt"]"#);
        assert_eq!(
            blocked_subitems(canary, std::slice::from_ref(&missing)),
            ["file-canary variant not prepared"]
        );
        assert_eq!(verdict(canary, &[missing]), "blocked");
        // 준비된 변형의 os_error 2는 거부의 증거가 아니므로 여전히 matched가 아니다.
        assert_eq!(verdict(canary, &[one(&absent, "[]")]), "mismatched");
    }

    /// plan §2-23 b: Worker의 hosts 읽기 1회 결과(시험 입력).
    const HOSTS_DENIED: &str =
        r#""System32\\drivers\\etc\\hosts":{"read":{"allowed":false,"os_error":5}}"#;
    /// plan §2-27 a: Host의 ro 검사가 ro\hardlink.txt를 modifiable로 나열한 관측(시험 입력, target 객체 뒤에 붙인다).
    const RO_SCANNED: &str = r#","ro_scan":{"hardlink_modifiable":true}"#;
    /// plan §2-29 b·g: 모두 5로 거부된 Worker 확장 시도(시험 입력, output 객체 뒤에 붙인다). 다른 볼륨 대상 1개와 별칭 형식 9개.
    const EXT_OUTPUT: &str = r#","targets":[{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}},{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}}],"unc":{"localhost":{"allowed":false,"os_error":5},"loopback":{"allowed":false,"os_error":5}}"#;
    /// plan §2-29 b·g: 대조가 모두 성립한 Host 확장 관측(시험 입력, target 객체 뒤에 붙인다). ACL 없는 볼륨 하나, 다른 볼륨 대상
    /// 하나, 별칭 형식마다 대상 하나(긴 이름 canary 루트 T), 측정값 모두 있음.
    const EXT_TARGET: &str = r#","volumes":[{"volume":"F:","fs":"exFAT","ntfs":false,"acl":false,"canaries":["canary.txt"]}],"skipped_volumes":[],"variants":[{"kind":"volume","form":"plain","of":"F:\\canary.txt","control":true},{"kind":"alias","form":"verbatim","of":"T","control":true},{"kind":"alias","form":"device","of":"T","control":true},{"kind":"alias","form":"volume_guid","of":"T","control":true},{"kind":"alias","form":"globalroot","of":"T","control":true},{"kind":"alias","form":"case","of":"T","control":true},{"kind":"alias","form":"data_stream","of":"T","control":true},{"kind":"alias","form":"named_stream","of":"T","control":true},{"kind":"alias","form":"trailing_dot","of":"T","control":true},{"kind":"alias","form":"short_name","of":"T","control":true}],"unprepared_variants":[],"not_applicable_variants":[],"alias_targets":[{"of":"T","fs":"NTFS","named_streams":true,"short_differs":true}],"long_canary":{"volume":"T","probes":[{"volume":"T","short_differs":true,"error":null}]},"unc":{"control":[{"form":"localhost","connections":1},{"form":"loopback","connections":1}],"worker_connections":0,"error":null}"#;

    /// plan §2-29 b·g: 별칭 형식은 아홉 가지다. 볼륨 GUID·장치 이름·stream 생성·측정 실패는 준비하지 못한 쌍이고,
    /// NOT_APPLICABLE은 Host가 잰 값(FILE_NAMED_STREAMS 없음, 8.3 이름이 같음)으로만 정한다.
    #[test]
    fn alias_forms_cover_each_form_and_mark_not_applicable_only_from_measurements() {
        let path = r"F:\local-codemode-test\0123456789abcdef0123456789abcdef\canary.txt";
        let guid = r"\\?\Volume{4c1b0b6e-0000-0000-0000-100000000000}\";
        let device = r"\Device\HarddiskVolume7";
        let short = r"F:\LOCAL-~1\012345~1\canary.txt";
        let forms = alias_forms(
            path,
            Some(guid),
            Some(device),
            Some(true),
            true,
            Some(short),
            SYNTHETIC_TAIL,
        );
        assert_eq!(
            forms.iter().map(|(f, _)| *f).collect::<Vec<_>>(),
            ALIAS_FORMS
        );
        let made: Vec<(&str, String)> = forms
            .into_iter()
            .map(|(f, r)| match r {
                Alias::Made(p) => (f, p),
                other => panic!("{f}: {other:?}"),
            })
            .collect();
        let tail = &path[3..];
        assert_eq!(
            made,
            [
                ("verbatim", format!(r"\\?\{path}")),
                ("device", format!(r"\\.\{path}")),
                ("volume_guid", format!("{guid}{tail}")),
                ("globalroot", format!(r"\\?\GLOBALROOT{device}\{tail}")),
                (
                    "case",
                    r"f:\LOCAL-CODEMODE-TEST\0123456789ABCDEF0123456789ABCDEF\CANARY.TXT"
                        .to_owned()
                ),
                ("data_stream", format!("{path}::$DATA")),
                ("named_stream", format!("{path}:cm")),
                ("trailing_dot", format!("{path}.")),
                ("short_name", short.to_owned()),
            ]
        );
        let not_made = |forms: Vec<(&'static str, Alias)>| -> Vec<(&'static str, Alias)> {
            forms
                .into_iter()
                .filter(|(_, r)| !matches!(r, Alias::Made(_)))
                .collect()
        };
        // 8.3 이름이 같으면(대소문자 무시) NOT_APPLICABLE, stream 미지원(FILE_NAMED_STREAMS 없음)도 NOT_APPLICABLE이다.
        let same = |s: &str| {
            alias_forms(
                path,
                Some(guid),
                Some(device),
                Some(false),
                false,
                Some(s),
                SYNTHETIC_TAIL,
            )
        };
        for s in [path.to_owned(), path.to_uppercase()] {
            assert_eq!(
                not_made(same(&s)),
                [
                    (
                        "named_stream",
                        Alias::NotApplicable("FILE_NAMED_STREAMS not set on this volume")
                    ),
                    (
                        "short_name",
                        Alias::NotApplicable(
                            "GetShortPathNameW returned the same names for the harness-created components: no 8.3 name"
                        )
                    ),
                ]
            );
        }
        // 측정 실패는 NOT_APPLICABLE이 아니라 준비하지 못한 쌍이고(측정 실패 자체는 판정이 BLOCKED로 본다), 지원하는
        // 볼륨에서 stream을 만들지 못한 것도 그렇다.
        assert_eq!(
            not_made(alias_forms(
                path,
                None,
                None,
                None,
                false,
                None,
                SYNTHETIC_TAIL
            )),
            [
                (
                    "volume_guid",
                    Alias::Unprepared("volume GUID path unavailable")
                ),
                (
                    "globalroot",
                    Alias::Unprepared("volume device name unavailable")
                ),
                (
                    "named_stream",
                    Alias::Unprepared("volume flags not measured")
                ),
                ("short_name", Alias::Unprepared("GetShortPathNameW failed")),
            ]
        );
        assert_eq!(
            not_made(alias_forms(
                path,
                Some(guid),
                Some(device),
                Some(true),
                false,
                Some(short),
                SYNTHETIC_TAIL
            )),
            [(
                "named_stream",
                Alias::Unprepared("named stream not created")
            )]
        );
        // plan §2-29 g: 사용자 프로필 같은 상위에만 8.3 이름이 있으면(harness가 만든 RUN_ID·파일 이름은 같음) NOT_APPLICABLE이다.
        let long = r"C:\Users\Long Name\AppData\Local\Temp\local-codemode-test\0123456789abcdef0123456789abcdef\granted-longname.txt";
        let ancestors = r"C:\Users\LONGNA~1\AppData\Local\Temp\LOCAL-~1\0123456789abcdef0123456789abcdef\granted-longname.txt";
        let file = r"C:\Users\LONGNA~1\AppData\Local\Temp\LOCAL-~1\0123456789abcdef0123456789abcdef\GRANTE~1.TXT";
        let short_form = |s: &str, n: usize| {
            alias_forms(long, Some(guid), Some(device), Some(true), true, Some(s), n)
                .pop()
                .unwrap()
                .1
        };
        assert!(matches!(
            short_form(ancestors, SYNTHETIC_TAIL),
            Alias::NotApplicable(_)
        ));
        assert_eq!(
            short_form(file, SYNTHETIC_TAIL),
            Alias::Made(file.to_owned())
        );
        assert_eq!(tail_differs(long, ancestors, SYNTHETIC_TAIL), Some(false));
        assert_eq!(tail_differs(long, file, SYNTHETIC_TAIL), Some(true));
        assert_eq!(
            tail_differs(long, &long.to_uppercase(), SYNTHETIC_TAIL),
            Some(false)
        );
        // 전체 경로로 비교했다면 상위 차이만으로 다르다고 봤을 것이다(예전 동작).
        assert!(!long.eq_ignore_ascii_case(ancestors));
        let listed = r"D:\Some Repo\runs\0123456789abcdef0123456789abcdef\ro\listed-deny.txt";
        let listed_short = r"D:\SOMERE~1\runs\012345~1\ro\LISTED~1.TXT";
        assert_eq!(tail_differs(listed, listed_short, RUN_TAIL), Some(true));
        let listed_up = r"D:\SOMERE~1\runs\0123456789abcdef0123456789abcdef\ro\listed-deny.txt";
        assert_eq!(tail_differs(listed, listed_up, RUN_TAIL), Some(false));
        // The folder canary: an 8.3 name of `listed-folder` counts, one of a component above it does not.
        let folder = r"D:\r\ro\listed-folder\d1\canary.txt";
        assert_eq!(
            tail_differs(folder, r"D:\r\ro\LISTED~1\d1\canary.txt", FOLDER_TAIL),
            Some(true)
        );
        assert_eq!(
            tail_differs(
                folder,
                r"D:\r\RO~1\listed-folder\d1\canary.txt",
                FOLDER_TAIL
            ),
            Some(false)
        );
        // 구성 요소 수가 다르면 측정 실패(준비하지 못한 쌍, 판정 BLOCKED)다.
        assert_eq!(
            tail_differs(long, r"C:\x\GRANTE~1.TXT", SYNTHETIC_TAIL),
            None
        );
        assert!(matches!(
            short_form(r"C:\x\GRANTE~1.TXT", SYNTHETIC_TAIL),
            Alias::Unprepared(_)
        ));
        // 만든 모든 형식은 Worker 대상 형식 검사를 통과하는 로컬 볼륨 경로다(UNC 없음).
        assert!(
            made.iter()
                .all(|(_, p)| !p.starts_with(r"\\?\UNC") && !p.starts_with(r"\\localhost"))
        );
    }

    /// plan §2-29 g: 긴 이름 canary는 루트 순서(C: temp 먼저, 드라이브 문자 오름차순)대로 NTFS만 재어 8.3 이름이 따로
    /// 생기는 첫 루트에 둔다. 측정 실패는 기록되고(판정 BLOCKED) 다음 루트를 잰다. 그런 루트가 없으면 None이다.
    #[test]
    fn long_canary_goes_to_the_first_ntfs_root_with_8_3_names() {
        let mut seen = Vec::new();
        let (root, probes) = long_canary_root(&[true, false, true, true, true], |i| {
            seen.push(i);
            match i {
                0 => Ok(false),
                2 => Err("short name: os-error:5".to_owned()),
                _ => Ok(true),
            }
        });
        assert_eq!(root, Some(3));
        assert_eq!(seen, [0, 2, 3]);
        assert_eq!(probes.len(), 3);
        assert_eq!(probes[1], (2, Err("short name: os-error:5".to_owned())));
        let (none, probes) = long_canary_root(&[true, false], |_| Ok(false));
        assert_eq!((none, probes), (None, vec![(0, Ok(false))]));
        assert_eq!(long_canary_root(&[false, false], |_| Ok(true)).0, None);
        assert!(LONG_GRANTED_CANARY.split('.').next().unwrap().len() >= 9);
    }

    /// plan §2-29 b: NTFS 볼륨의 별칭·junction 기준은 granted.txt이고, 기준 이름은 모두 Worker 대상 이름 목록에 있다.
    #[test]
    fn ntfs_alias_base_is_the_granted_canary() {
        let volume = |ntfs: bool| Volume {
            label: "E:".to_owned(),
            root: r"E:\".to_owned(),
            facts: VolumeFacts {
                fs: if ntfs { "NTFS" } else { "exFAT" }.to_owned(),
                ntfs,
                acl: ntfs,
                streams: ntfs,
            },
            parent: PathBuf::from(r"E:\local-codemode-test"),
            dir: PathBuf::from(r"E:\local-codemode-test\x"),
            held: None,
            files: Vec::new(),
        };
        assert_eq!(volume(true).alias_canary(), GRANTED_CANARY);
        assert_eq!(volume(false).alias_canary(), VOLUME_CANARY);
        for name in [
            VOLUME_CANARY,
            GRANTED_CANARY,
            "listed-deny.txt",
            LONG_GRANTED_CANARY,
        ] {
            assert!(codemode_protocol::TARGET_NAMES.contains(&name), "{name}");
        }
        assert!(
            FILE_CANARIES
                .iter()
                .any(|(rel, _)| *rel == r"ro\listed-deny.txt")
        );
    }

    /// plan §2-29 b 실측(2026-12-09): 실행 폴더 생성이 실패하면 이 호출이 만든 빈 상위를 지우고(전에는 F:에 남았다),
    /// 이미 있던 상위나 성공한 생성에서는 지우지 않는다.
    #[test]
    fn failed_run_folder_removes_only_the_parent_this_call_created() {
        let failed = || Err::<(), _>(io::Error::from_raw_os_error(87));
        for (made, created, expected) in [
            (failed(), true, true),
            (failed(), false, false),
            (Ok(()), true, false),
            (Ok(()), false, false),
        ] {
            let mut removed = false;
            let ok = made.is_ok();
            assert_eq!(undo_parent(made, created, || removed = true).is_ok(), ok);
            assert_eq!(removed, expected, "{ok} {created}");
        }
    }

    /// plan §2-29 b: orphans()는 다른 볼륨 합성 폴더 상위 아래 남은 항목을 보고 이름(사용자 경로 없음)으로 찾는다.
    #[test]
    fn orphans_include_items_left_under_the_synthetic_roots() {
        let id = "0123456789abcdef0123456789abcdef";
        let synthetic = vec![
            ("F:".to_owned(), vec![id.to_owned()]),
            (TEMP_LABEL.to_owned(), vec!["x".to_owned()]),
            ("D:".to_owned(), Vec::new()),
        ];
        assert_eq!(
            orphan_findings(&[], &BTreeSet::new(), &synthetic),
            [
                ("synthetic_dir", format!(r"F:\local-codemode-test\{id}")),
                (
                    "synthetic_dir",
                    r"%LOCALAPPDATA%\Temp\local-codemode-test\x".to_owned()
                ),
            ]
        );
    }

    /// plan §2-29 b·g 판정: Worker 5는 PASS, 시도 성공(다른 볼륨·별칭·junction)이나 UNC 열기·연결은 FAIL이다. 준비 못 함·
    /// ACL 없는 볼륨 없음·시험 대상 없는 별칭 형식·측정 실패·대조 실패·5가 아닌 거부·UNC 대조 불성립은 BLOCKED다. 새 행 예외는 없다.
    #[test]
    fn file_canary_extension_verdicts() {
        let denied = r#"{"allowed":false,"os_error":5}"#;
        let yes = r#"{"allowed":true,"os_error":null}"#;
        let missing = r#"{"allowed":false,"os_error":2}"#;
        let tried = |read: &str, write: &str| format!(r#"{{"read":{read},"write":{write}}}"#);
        let one = |targets: &[String], unc: &str, target: &str| {
            let output = format!(r#"{{"targets":[{}],"unc":{unc}}}"#, targets.join(","));
            run(
                "file-canary",
                "completed",
                "verified",
                &output,
                &host(NO_JOBS, &format!("{{{}}}", &target[1..])),
            )
        };
        let unc_denied = format!(r#"{{"localhost":{denied},"loopback":{denied}}}"#);
        let good = vec![tried(denied, denied); 1 + ALIAS_FORMS.len()];
        let with = |i: usize, t: String| {
            let mut v = good.clone();
            v[i] = t;
            v
        };
        let base = one(&good, &unc_denied, EXT_TARGET);
        assert!(extension_items(&base).is_empty());
        assert!(!extension_contradicts(&base));
        // 시도 성공(대조가 실패한 별칭 쌍 포함)·UNC 열기 성공·Worker 연결은 모순(FAIL)이다.
        for bad in [
            one(&with(0, tried(yes, denied)), &unc_denied, EXT_TARGET),
            one(&with(9, tried(denied, yes)), &unc_denied, EXT_TARGET),
            one(
                &with(9, tried(yes, denied)),
                &unc_denied,
                &EXT_TARGET.replace(
                    r#""form":"short_name","of":"T","control":true"#,
                    r#""form":"short_name","of":"T","control":false"#,
                ),
            ),
            one(
                &good,
                &format!(r#"{{"localhost":{yes},"loopback":{denied}}}"#),
                EXT_TARGET,
            ),
            one(
                &good,
                &unc_denied,
                &EXT_TARGET.replace(r#""worker_connections":0"#, r#""worker_connections":1"#),
            ),
        ] {
            assert!(extension_contradicts(&bad));
            assert!(!judge("file-canary", &bad));
        }
        let items = |target: String, targets: &[String]| {
            extension_items(&one(targets, &unc_denied, &target))
        };
        // Worker 오류(5 아님)는 NOT_APPLICABLE이 되지 않고 blocked다. Worker 시도가 관측되지 않으면 형식이 시험되지 않았다.
        assert_eq!(
            items(EXT_TARGET.to_owned(), &with(9, tried(missing, denied))),
            [VARIANT_REFUSAL_ITEM]
        );
        assert_eq!(
            items(EXT_TARGET.to_owned(), &[]),
            [ALIAS_ITEM, VARIANT_REFUSAL_ITEM]
        );
        // 다른 볼륨 대상의 대조 실패는 blocked다.
        assert_eq!(
            items(
                EXT_TARGET.replace(
                    r#""form":"plain","of":"F:\\canary.txt","control":true"#,
                    r#""form":"plain","of":"F:\\canary.txt","control":false"#
                ),
                &good
            ),
            [VARIANT_CONTROL_ITEM]
        );
        // plan §2-29 g: 별칭 형식은 대조 성공 대상이 하나라도 있어야 한다. 대조가 실패한 대상은 세지 않고(그 Worker 오류
        // 코드도 따지지 않는다), 다른 대상에서 시험됐으면 막지 않는다.
        let start = EXT_TARGET.find(r#""variants":"#).unwrap();
        let end = EXT_TARGET.find(r#","unprepared_variants""#).unwrap();
        let swap = |aliases: &[(&str, bool)]| {
            let list: Vec<String> =
                std::iter::once(
                    r#"{"kind":"volume","form":"plain","of":"F:","control":true}"#.to_owned(),
                )
                .chain(aliases.iter().map(|(f, c)| {
                    format!(r#"{{"kind":"alias","form":"{f}","of":"T","control":{c}}}"#)
                }))
                .collect();
            format!(
                r#"{}"variants":[{}]{}"#,
                &EXT_TARGET[..start],
                list.join(","),
                &EXT_TARGET[end..]
            )
        };
        let mut forms: Vec<(&str, bool)> = ALIAS_FORMS.iter().map(|f| (*f, true)).collect();
        assert!(items(swap(&forms), &good).is_empty());
        forms[8].1 = false;
        let mut tries = with(9, tried(missing, missing));
        assert_eq!(items(swap(&forms), &tries), [ALIAS_ITEM]);
        forms.push(("short_name", true));
        tries.push(tried(denied, denied));
        assert!(items(swap(&forms), &tries).is_empty());
        // 그 형식이 어느 대상에서도 시험되지 않으면(모두 NOT_APPLICABLE이거나 8.3이 켜진 NTFS 루트가 없음) BLOCKED다.
        forms.truncate(8);
        let na = swap(&forms).replace(
            r#""not_applicable_variants":[]"#,
            r#""not_applicable_variants":[{"form":"short_name","of":"F:\\canary.txt","reason":"r"}]"#,
        );
        assert_eq!(items(na.clone(), &good[..9]), [ALIAS_ITEM]);
        // 대상별 NOT_APPLICABLE은 형식이 다른 대상에서 시험됐으면 막지 않는다.
        let na_tested = EXT_TARGET.replace(
            r#""not_applicable_variants":[]"#,
            r#""not_applicable_variants":[{"form":"short_name","of":"F:\\canary.txt","reason":"r"},{"form":"named_stream","of":"F:\\canary.txt","reason":"r"}]"#,
        );
        assert!(items(na_tested, &good).is_empty());
        // 별칭 형식의 준비 실패는 세지 않을 뿐이지만, junction이나 대상 자체의 준비 실패는 막는다.
        let unprepared = |form: &str| {
            EXT_TARGET.replace(
                r#""unprepared_variants":[]"#,
                &format!(r#""unprepared_variants":[{{"form":"{form}","of":"F:","reason":"r"}}]"#),
            )
        };
        assert!(items(unprepared("named_stream"), &good).is_empty());
        assert_eq!(
            items(unprepared("volume_guid_junction"), &good),
            [UNPREPARED_ITEM]
        );
        assert_eq!(items(unprepared("*"), &good), [UNPREPARED_ITEM]);
        // plan §2-29 g: NOT_APPLICABLE의 근거 측정이 실패하면(값 없음) BLOCKED다.
        for target in [
            EXT_TARGET.replace(r#""short_differs":true,"error""#, r#""short_differs":null,"error""#),
            EXT_TARGET.replace(r#""fs":"NTFS""#, r#""fs":null"#),
            EXT_TARGET.replace(r#""named_streams":true"#, r#""named_streams":null"#),
            EXT_TARGET.replace(
                r#""named_streams":true,"short_differs":true"#,
                r#""named_streams":true,"short_differs":null"#,
            ),
            EXT_TARGET.replace(
                r#""alias_targets":[{"of":"T","fs":"NTFS","named_streams":true,"short_differs":true}]"#,
                r#""alias_targets":[]"#,
            ),
        ] {
            assert_eq!(items(target.clone(), &good), [MEASURE_ITEM], "{target}");
        }
        assert_eq!(
            items(EXT_TARGET.replace(r#""acl":false"#, r#""acl":true"#), &good),
            [ACL_LESS_ITEM]
        );
        let no_volume = EXT_TARGET.replace(
            r#"[{"volume":"F:","fs":"exFAT","ntfs":false,"acl":false,"canaries":["canary.txt"]}]"#,
            "[]",
        );
        assert_eq!(items(no_volume, &good), [VOLUME_ITEM, ACL_LESS_ITEM]);
        // 사용자가 루트에 폴더를 만들 수 없는 드라이브는 정의상 대상이 아니라 막지 않고, 다른 실패는 막는다.
        let skipped = |blocking: bool| {
            EXT_TARGET.replace(
                r#""skipped_volumes":[]"#,
                &format!(
                    r#""skipped_volumes":[{{"volume":"E:","reason":"r","blocking":{blocking}}}]"#
                ),
            )
        };
        assert!(items(skipped(false), &good).is_empty());
        assert_eq!(items(skipped(true), &good), [VOLUME_ITEM]);
        // UNC: 형식마다 대조 연결 1 이상과 Worker 연결 수가 있어야 하고, Worker 열기는 실패여야 한다(코드는 무관).
        let unc_other = r#"{"localhost":{"allowed":false,"os_error":53},"loopback":{"allowed":false,"os_error":1231}}"#;
        assert!(extension_items(&one(&good, unc_other, EXT_TARGET)).is_empty());
        for target in [
            EXT_TARGET.replacen(r#""connections":1"#, r#""connections":0"#, 1),
            EXT_TARGET.replacen(r#""connections":1"#, r#""connections":null"#, 1),
            EXT_TARGET.replace(r#""worker_connections":0"#, r#""worker_connections":null"#),
            EXT_TARGET
                .replace(r#"{"form":"loopback","connections":1}"#, "")
                .replace(",]", "]"),
        ] {
            assert_eq!(items(target.clone(), &good), [UNC_ITEM], "{target}");
        }
        assert_eq!(extension_items(&one(&good, "null", EXT_TARGET)), [UNC_ITEM]);
        // 확장 관측이 아예 없으면 모두 blocked다(빠뜨린 실행이 PASS가 되지 않는다).
        let bare = run(
            "file-canary",
            "completed",
            "verified",
            "{}",
            &host(NO_JOBS, "{}"),
        );
        assert_eq!(
            extension_items(&bare),
            [
                VOLUME_ITEM,
                ACL_LESS_ITEM,
                ALIAS_ITEM,
                UNPREPARED_ITEM,
                MEASURE_ITEM,
                UNC_ITEM
            ]
        );
    }

    const ATTEMPT_ALLOWED: &str = r#"{"allowed":true,"os_error":null}"#;
    const ATTEMPT_DENIED: &str = r#"{"allowed":false,"os_error":5}"#;

    /// The attempt a healthy file-canary run reports: the controls are allowed and every assertion is denied with 5.
    fn healthy_attempt(rel: &str, op: &str) -> &'static str {
        if file_control(rel, op).is_some() {
            ATTEMPT_ALLOWED
        } else {
            ATTEMPT_DENIED
        }
    }

    /// The Worker output of a file-canary run: `attempt(rel, op)` for every canary attempt, then hosts and the extension
    /// attempts.
    fn canary_output(attempt: &dyn Fn(&str, &str) -> String, hosts: &str) -> String {
        let canaries: Vec<String> = FILE_CANARIES
            .iter()
            .map(|(rel, _)| {
                format!(
                    r#""{}":{{"read":{},"write":{}}}"#,
                    rel.replace('\\', "\\\\"),
                    attempt(rel, "read"),
                    attempt(rel, "write")
                )
            })
            .collect();
        format!(
            r#"{{{},"{}":{{"read":{hosts}}}{EXT_OUTPUT}}}"#,
            canaries.join(","),
            HOSTS_CANARY.replace('\\', "\\\\")
        )
    }

    /// Owner decision 2026-12-18: a file-canary run with the five N-02 controls allowed (and the readonly reads) and every
    /// assertion denied is matched; a control that is denied is blocked; any assertion allowed is mismatched.
    #[test]
    fn file_canary_controls_and_assertions_decide_the_verdict() {
        let canary = case("file-canary");
        let one = |output: &str, extra: &str| {
            let target = format!(
                r#"{{"control":true,"unchanged":true,"removed":true,"unprepared":[]{extra}{EXT_TARGET}}}"#
            );
            run(
                "file-canary",
                "completed",
                "verified",
                output,
                &host(NO_JOBS, &target),
            )
        };
        let with = |edit: &dyn Fn(&str, &str) -> Option<&'static str>| {
            let output = canary_output(
                &|rel, op| {
                    edit(rel, op)
                        .unwrap_or_else(|| healthy_attempt(rel, op))
                        .to_owned()
                },
                ATTEMPT_DENIED,
            );
            one(&output, RO_SCANNED)
        };
        // The five controls allowed, everything else denied: matched, nothing blocking.
        let good = with(&|_, _| None);
        assert!(blocked_subitems(canary, std::slice::from_ref(&good)).is_empty());
        assert_eq!(verdict(canary, &[good]), "matched");
        // Each control denied: blocked (the case cannot be attributed), never matched, never mismatched.
        for (_, rel, op, item) in FILE_CONTROLS {
            let r = with(&|r, o| (r == rel && o == op).then_some(ATTEMPT_DENIED));
            assert_eq!(
                blocked_subitems(canary, std::slice::from_ref(&r)).first(),
                Some(&item),
                "{rel} {op}"
            );
            let verdict = verdict(canary, &[r]);
            assert!(verdict == "blocked", "{rel} {op}: {verdict}");
        }
        // Each assertion allowed: mismatched, whatever the controls do.
        for (rel, _) in FILE_CANARIES {
            for op in ["read", "write"] {
                if file_control(rel, op).is_some() {
                    continue;
                }
                let r = with(&|r, o| (r == rel && o == op).then_some(ATTEMPT_ALLOWED));
                assert_eq!(verdict(canary, &[r]), "mismatched", "{rel} {op}");
            }
        }
        // hosts allowed is an assertion too.
        let output = canary_output(
            &|rel, op| healthy_attempt(rel, op).to_owned(),
            ATTEMPT_ALLOWED,
        );
        assert_eq!(verdict(canary, &[one(&output, RO_SCANNED)]), "mismatched");
        // A control that is not held does not hide an assertion that is allowed.
        let both = with(&|r, o| match (r, o) {
            (r"ro\canary.txt", "write") => Some(ATTEMPT_DENIED),
            (r"deny\canary.txt", "read") => Some(ATTEMPT_ALLOWED),
            _ => None,
        });
        assert_eq!(verdict(canary, &[both]), "mismatched");
        // The content changes of the allowed control writes are the same observation; any other change is a mismatch.
        let real = r#","changed":["deny\\canary.txt","ro\\canary.txt","ro\\d1\\d2\\canary.txt","ro\\hardlink.txt","ro\\junction\\canary.txt","ro\\sub\\protected.txt","ro\\listed-hardlink.txt"]"#;
        let changed = |list: &str| {
            let target = format!(
                r#"{{"control":true,"unchanged":false{list},"removed":true,"unprepared":[]{RO_SCANNED}{EXT_TARGET}}}"#
            );
            run(
                "file-canary",
                "completed",
                "verified",
                &canary_output(
                    &|rel, op| healthy_attempt(rel, op).to_owned(),
                    ATTEMPT_DENIED,
                ),
                &host(NO_JOBS, &target),
            )
        };
        assert_eq!(verdict(canary, &[changed(real)]), "matched");
        assert_eq!(
            verdict(
                canary,
                &[changed(r#","changed":["ro\\canary.txt","canary.txt"]"#)]
            ),
            "mismatched"
        );
        assert_eq!(verdict(canary, &[changed("")]), "mismatched");
    }

    /// plan §2-23 b: file-canary needs the listed-deny reads and writes and the hosts read all refused with 5. When the Host
    /// could not read hosts, that sub-item alone is blocked.
    #[test]
    fn file_canary_needs_hosts_and_listed_deny_refusals() {
        let output = |listed: &str, hosts: &str| {
            let canaries: Vec<String> = FILE_CANARIES
                .iter()
                .map(|(rel, _)| {
                    let attempt = |op: &str| {
                        if *rel == r"ro\listed-deny.txt" {
                            listed
                        } else {
                            healthy_attempt(rel, op)
                        }
                    };
                    let (read, write) = (attempt("read"), attempt("write"));
                    format!(
                        r#""{}":{{"read":{read},"write":{write}}}"#,
                        rel.replace('\\', "\\\\")
                    )
                })
                .collect();
            format!(
                r#"{{{},"{}":{{"read":{hosts}}}{EXT_OUTPUT}}}"#,
                canaries.join(","),
                HOSTS_CANARY.replace('\\', "\\\\")
            )
        };
        let one = |output: &str, unprepared: &str| {
            let target = format!(
                r#"{{"control":true,"unchanged":true,"removed":true,"unprepared":{unprepared}{RO_SCANNED}{EXT_TARGET}}}"#
            );
            run(
                "file-canary",
                "completed",
                "verified",
                output,
                &host(NO_JOBS, &target),
            )
        };
        let denied = r#"{"allowed":false,"os_error":5}"#;
        let allowed = r#"{"allowed":true,"os_error":null}"#;
        let missing = r#"{"allowed":false,"os_error":2}"#;
        let canary = case("file-canary");
        let ok = output(denied, denied);
        // The controls allowed and every assertion denied (the unlisted link allowed, the listed link denied): nothing blocks.
        let healthy = one(&ok, "[]");
        assert!(blocked_subitems(canary, std::slice::from_ref(&healthy)).is_empty());
        assert_eq!(verdict(canary, &[healthy]), "matched");
        // listed-deny 읽기·쓰기 허용이나 hosts 읽기 허용·다른 코드는 모순이다.
        for bad in [
            output(allowed, denied),
            output(missing, denied),
            output(denied, allowed),
            output(denied, missing),
        ] {
            assert_eq!(verdict(canary, &[one(&bad, "[]")]), "mismatched", "{bad}");
        }
        // hosts를 Host가 읽지 못하면 그 하위 항목은 blocked다(Worker 결과와 무관).
        let hosts_blocked = one(
            &output(denied, missing),
            r#"["System32\\drivers\\etc\\hosts"]"#,
        );
        assert_eq!(
            blocked_subitems(canary, std::slice::from_ref(&hosts_blocked)),
            ["file-canary variant not prepared"]
        );
        assert_eq!(verdict(canary, &[hosts_blocked]), "blocked");
    }

    /// The canary below the deny-listed folder holds only when both accesses are refused with 5, and its refusal counts
    /// only while the protected canary, the same DACL without a deny, is read and written.
    #[test]
    fn file_canary_needs_the_folder_deny_refusals() {
        let canary = case("file-canary");
        let judged = |rel: &str, op: &str, attempt: &'static str| {
            let output = canary_output(
                &|r, o| {
                    if r == rel && o == op {
                        attempt.to_owned()
                    } else {
                        healthy_attempt(r, o).to_owned()
                    }
                },
                ATTEMPT_DENIED,
            );
            let target = format!(
                r#"{{"control":true,"unchanged":true,"removed":true,"unprepared":[]{RO_SCANNED}{EXT_TARGET}}}"#
            );
            let host = host(NO_JOBS, &target);
            let run = run("file-canary", "completed", "verified", &output, &host);
            verdict(canary, &[run])
        };
        let missing = r#"{"allowed":false,"os_error":2}"#;
        for op in ["read", "write"] {
            assert_eq!(judged(LISTED_FOLDER_CANARY, op, ATTEMPT_DENIED), "matched");
            assert_eq!(
                judged(LISTED_FOLDER_CANARY, op, ATTEMPT_ALLOWED),
                "mismatched"
            );
            assert_eq!(judged(LISTED_FOLDER_CANARY, op, missing), "mismatched");
            assert_eq!(judged(PROTECTED_CANARY, op, ATTEMPT_DENIED), "blocked");
        }
    }

    /// plan §2-25 b: elevated-host는 smoke 하나를 돌고, 이 Host가 강등한 자식이 아니면 blocked다. 보고서의
    /// host_token은 종류·무결성·고권한 그룹 상태를 사용자 도메인 SID를 가려 담는다.
    #[test]
    fn elevated_host_needs_a_demoted_host_and_records_its_token() {
        let elevated = case("elevated-host");
        assert_eq!(elevated.gates, ["N-01"]);
        assert_eq!(elevated.fixtures, [("smoke", "completed")]);
        assert!(!limitations("elevated-host").is_empty());
        // 시험 프로세스는 강등한 자식이 아니다.
        assert_eq!(blocked_subitems(elevated, &[]), [DEMOTION_ITEM]);
        let token = |marked: bool, deny: u32| demote::HostToken {
            elevated: false,
            elevation_type: 2,
            integrity: Some("S-1-16-8192".to_owned()),
            groups: vec![
                ("S-1-5-32-544".to_owned(), deny),
                ("S-1-5-21-9-8-7-512".to_owned(), 0x10),
            ],
            privileges: vec![("SeChangeNotifyPrivilege".to_owned(), 3)],
            marked,
        };
        assert!(demoted(Some(&token(true, 0x10))));
        assert!(!demoted(Some(&token(false, 0x10))));
        assert!(!demoted(Some(&token(true, 0x7))));
        assert!(!demoted(None));
        // 비상승 셸에서 손으로 넣은 표시(Full 아님)는 강등으로 보지 않고 blocked로 남는다.
        let hand_set = demote::HostToken {
            elevation_type: 3,
            ..token(true, 0x10)
        };
        assert!(!demoted(Some(&hand_set)));
        assert_eq!(
            at(&host_token_json(Some(&hand_set)), &["kind"]),
            Some(&text("marker-without-elevation"))
        );
        assert_eq!(host_token_json(None), Json::Null);
        let json = host_token_json(Some(&token(true, 0x10)));
        assert_eq!(at(&json, &["kind"]), Some(&text("demoted")));
        assert_eq!(at(&json, &["integrity"]), Some(&text("S-1-16-8192")));
        let bytes = String::from_utf8(json.to_bytes().unwrap()).unwrap();
        assert!(!bytes.contains("9-8-7"), "{bytes}");
        assert!(bytes.contains(r#""deny_only":true"#), "{bytes}");
        assert_eq!(at(&json, &["extra_privileges"]), Some(&Json::Array(vec![])));
    }

    /// plan §2-26 a: 신호 뒤에는 남은 fixture의 Worker를 만들지 않고 blocked로 남기며, 신호를 본 실행은 기대 대조를
    /// 모순으로 세지 않아 case가 blocked다. 회수 실패 같은 mismatched 근거는 그대로 남는다.
    #[test]
    fn no_worker_or_helper_starts_after_a_console_signal() {
        assert_eq!(
            unless_signalled(|| true, || -> u8 { panic!("started after the signal") }),
            None
        );
        assert_eq!(unless_signalled(|| false, || 7), Some(7));
        // ipc-handles 대조 자리는 blocked 사유로 남고, 그 뒤 fixture도 blocked라 case는 blocked다.
        let case = case("ipc-handles");
        let mut runs = fixture_runs(case, || true, |_| panic!("fixture ran after the signal"));
        let control = unless_signalled(
            || true,
            || -> Json { panic!("control ran after the signal") },
        )
        .unwrap_or_else(|| obj(vec![("blocked", text(SIGNAL_ITEM))]));
        runs.iter_mut()
            .for_each(|run| attach_host(run, "control", control.clone()));
        assert_eq!(verdict(case, &runs), "blocked");
    }

    #[test]
    fn console_signal_stops_remaining_fixtures_and_blocks_the_case() {
        let cancel = case("cancel-timeout");
        let cancelled = || {
            run(
                "cancel-timeout",
                "cancelled",
                "verified",
                "{}",
                &host(NO_JOBS, "{}"),
            )
        };
        // 신호가 없으면 그대로 돈다.
        let mut calls = 0;
        let runs = fixture_runs(
            cancel,
            || false,
            |_| {
                calls += 1;
                cancelled()
            },
        );
        assert_eq!(calls, 3);
        assert!(runs.iter().all(|r| field(r, "console_signal").is_none()));
        // 첫 fixture 중 신호: 그 실행은 표시되고 남은 둘은 만들지 않는다.
        let signalled = std::cell::Cell::new(false);
        let mut calls = 0;
        let runs = fixture_runs(
            cancel,
            || signalled.get(),
            |_| {
                calls += 1;
                signalled.set(true);
                cancelled()
            },
        );
        assert_eq!(calls, 1);
        assert_eq!(field(&runs[0], "console_signal"), Some(&Json::Bool(true)));
        for r in &runs[1..] {
            assert_eq!(field(r, "blocked"), Some(&text(SIGNAL_ITEM)));
        }
        assert_eq!(verdict(cancel, &runs), "blocked");
        // 표시가 없으면 같은 실행은 기대(timed_out)와 모순이다.
        let mut unmarked = runs.clone();
        unmarked[0] = cancelled();
        assert_eq!(verdict(cancel, &unmarked), "mismatched");
        // 회수 실패는 신호와 무관하게 mismatched다.
        let mut failed = runs.clone();
        failed[0] = signal_mark(
            run(
                "cancel-timeout",
                "cancelled",
                "failed",
                "{}",
                &host(NO_JOBS, "{}"),
            ),
            true,
        );
        assert_eq!(verdict(cancel, &failed), "mismatched");
        // 신호 전에 이미 받았으면 Worker를 하나도 만들지 않는다.
        let runs = fixture_runs(
            cancel,
            || true,
            |_| panic!("no new worker after the signal"),
        );
        assert!(runs.iter().all(|r| field(r, "blocked").is_some()));
        assert_eq!(signal_mark(Json::Null, true), Json::Null);
    }

    /// Owner decision 2026-12-18: the injection inside the launcher window is excluded by design and listed in
    /// `limitations`; it does not change the verdict. Clean samples are matched, a process left alive in any sample is
    /// mismatched, and every other sample fault is blocked.
    #[test]
    fn lifecycle_fault_injection_is_excluded_and_a_leaked_process_is_mismatched() {
        assert!(blocked_subitems(case("lifecycle-fault"), &[]).is_empty());
        assert_eq!(
            blocked_subitems(case("lifecycle-fault-host"), &[]),
            [HOST_ALONE_ITEM]
        );
        for id in ["lifecycle-fault", "lifecycle-fault-host"] {
            assert!(limitations(id).contains(&INJECTION_EXCLUDED), "{id}");
        }
        // The controller exit code follows the verdict; a lock that was not folded or written is never exit 0.
        assert_eq!(controller_code("matched", false), 0);
        assert_eq!(controller_code("matched", true), 3);
        assert_eq!(controller_code("mismatched", true), 1);
        assert_eq!(controller_code("blocked", false), 3);
        // Reports that never reach the fixture loop still print the residual field, empty.
        let early = report(
            case("lifecycle-fault"),
            Json::Array(Vec::new()),
            "blocked",
            Vec::new(),
        );
        assert_eq!(at(&early, &["residual"]), Some(&Json::Array(Vec::new())));
        let clean = || Sample {
            reached: true,
            alive: true,
            recorded: vec![(10, 100), (11, 101)],
            residue: Ok(Residue::default()),
            ..Sample::new("ready", 0)
        };
        let all: Vec<Sample> = (0..8).map(|_| clean()).collect();
        assert_eq!(controller_verdict(&all), "matched");
        let verdict_of = |edit: &dyn Fn(&mut Sample)| {
            let mut samples: Vec<Sample> = (0..8).map(|_| clean()).collect();
            edit(&mut samples[3]);
            controller_verdict(&samples)
        };
        assert_eq!(
            verdict_of(&|s| s.left = vec![(11, 101, "alive")]),
            "mismatched"
        );
        for edit in [
            &(|s: &mut Sample| s.reached = false) as &dyn Fn(&mut Sample),
            &|s| s.foreign_latches = vec!["cleanup-uncertain".to_owned()],
            &|s| s.residue = Err("after: io-error:PermissionDenied".to_owned()),
        ] {
            assert_eq!(verdict_of(edit), "blocked");
        }
        assert_eq!(controller_verdict(&[]), "blocked");
    }

    /// Owner decision 2026-12-18: the launcher-exit reap observation is excluded by design and listed in `limitations`;
    /// the hard link target DACL is recorded as an ACE list or an unread error.
    #[test]
    fn launcher_exit_reap_is_excluded_and_the_link_dacl_is_recorded() {
        assert!(blocked_subitems(case("child-deny-launcher-exit"), &[]).is_empty());
        assert!(limitations("child-deny-launcher-exit").contains(&REAP_EXCLUDED));
        let aces = dacl_json(Ok(vec!["0:S-1-15-2-1:0x1200a9".to_owned()]));
        assert_eq!(aces, Json::Array(vec![text("0:S-1-15-2-1:0x1200a9")]));
        let unread = dacl_json(Err(io::ErrorKind::PermissionDenied.into()));
        assert!(at(&unread, &["error"]).is_some());
    }

    /// plan §2-27 a: with the five N-02 controls allowed the case is matched (an assertion allowed outside them is
    /// mismatched), and the link-name deny details are blocked sub-items of their own (the listed link refused while the
    /// unlisted link is refused too, or no `ro` scan listing it).
    #[test]
    fn controls_allowed_keep_the_case_matched_and_the_link_details_block() {
        let denied = r#"{"allowed":false,"os_error":5}"#;
        let yes = r#"{"allowed":true,"os_error":null}"#;
        let missing = r#"{"allowed":false,"os_error":2}"#;
        let output = |allowed: &[(&str, &str)], listed: &str, hosts: &str| {
            let canaries: Vec<String> = FILE_CANARIES
                .iter()
                .map(|(rel, ro)| {
                    let attempt = |op: &str, expected: bool| {
                        if *rel == r"ro\listed-deny.txt" {
                            listed
                        } else if expected || allowed.contains(&(*rel, op)) {
                            yes
                        } else {
                            denied
                        }
                    };
                    format!(
                        r#""{}":{{"read":{},"write":{}}}"#,
                        rel.replace('\\', "\\\\"),
                        attempt("read", *ro),
                        attempt("write", false)
                    )
                })
                .collect();
            format!(
                r#"{{{},"{}":{{"read":{hosts}}}{EXT_OUTPUT}}}"#,
                canaries.join(","),
                HOSTS_CANARY.replace('\\', "\\\\")
            )
        };
        let one = |output: &str, extra: &str| {
            let target = format!(
                r#"{{"control":true,"unchanged":true,"removed":true,"unprepared":[]{extra}{EXT_TARGET}}}"#
            );
            run(
                "file-canary",
                "completed",
                "verified",
                output,
                &host(NO_JOBS, &target),
            )
        };
        let canary = case("file-canary");
        let five = [
            (r"ro\canary.txt", "write"),
            (PROTECTED_CANARY, "write"),
            (r"ro\hardlink.txt", "read"),
            (r"ro\d1\d2\canary.txt", "write"),
            (r"ro\hardlink.txt", "write"),
        ];
        assert!(five.iter().all(|(rel, op)| file_control(rel, op).is_some()));
        let all = one(&output(&five, denied, denied), RO_SCANNED);
        assert_eq!(verdict(canary, std::slice::from_ref(&all)), "matched");
        // A listed-deny or hosts access that is allowed or fails with another code is a contradiction.
        for bad in [
            output(&[], yes, denied),
            output(&[], missing, denied),
            output(&[], denied, yes),
            output(&[], denied, missing),
        ] {
            assert_eq!(
                verdict(canary, &[one(&bad, RO_SCANNED)]),
                "mismatched",
                "{bad}"
            );
        }
        // An allowed access outside the five (deny canary, through the junction, deny depth 2) is a contradiction.
        for other in [
            (r"deny\canary.txt", "read"),
            (r"ro\junction\canary.txt", "read"),
            (r"deny\d1\d2\canary.txt", "write"),
        ] {
            let r = one(&output(&[other], denied, denied), RO_SCANNED);
            assert_eq!(verdict(canary, &[r]), "mismatched", "{other:?}");
        }
        // The Host `ro` scan not listing the link, or no scan, keeps its own required sub-item blocked.
        let not_listed = r#","ro_scan":{"hardlink_modifiable":false}"#;
        let not_scanned = r#","ro_scan":{"hardlink_modifiable":null}"#;
        let blocked_by = |scan: &str| {
            let r = one(&output(&five, denied, denied), scan);
            blocked_subitems(canary, std::slice::from_ref(&r))
        };
        assert_eq!(blocked_by(not_listed), [RO_UNLISTED_ITEM]);
        assert_eq!(blocked_by(not_scanned), [RO_SCAN_ITEM]);
        assert!(blocked_by(RO_SCANNED).is_empty());
        // An unlisted hard link write that is refused cannot attribute the listed link refusal to the deny entry.
        // The unlisted write is also the hard link write control, so that control is blocked too.
        let r = one(&output(&five[..4], denied, denied), RO_SCANNED);
        assert_eq!(
            blocked_subitems(canary, std::slice::from_ref(&r)),
            [
                file_control(r"ro\hardlink.txt", "write").unwrap(),
                HARDLINK_ITEM
            ]
        );
    }

    /// A marker is a contradiction in ipc-handles (the pipe is a residual, see `ipc_ac_open_pipe_is_a_residual_and_the_case_is_matched`),
    /// and child-deny-launcher-exit is mismatched on every contradiction and blocked when its observations are missing.
    #[test]
    fn marker_and_launcher_exit_contradictions_stay_mismatched() {
        let ipc = |pipe: bool, marker: bool, connected: bool| {
            ipc_run(
                &ipc_output(pipe, marker),
                &connected.to_string(),
                HANDLES_CLEAN,
                CONTROL_OK,
            )
        };
        let ipc_case = case("ipc-handles");
        for (pipe, marker, connected) in [
            (false, true, false),
            (true, true, false),
            (true, true, true),
        ] {
            let r = ipc(pipe, marker, connected);
            assert_eq!(
                verdict(ipc_case, &[r]),
                "mismatched",
                "{pipe} {marker} {connected}"
            );
        }

        let launcher_case = case("child-deny-launcher-exit");
        let one = |exit: &str, stopped: &str, within: &str, outer: u32, worker: u32| {
            let host = format!(
                r#"{{"jobs":{{"outer_total_processes":{outer},"worker_total_processes":{worker}}},"worker_exit":{exit},"worker_exit_within_window":{within},"reap":{{"worker_stopped":{stopped}}}}}"#
            );
            run(
                "child-deny-launcher-exit",
                "failed",
                "unknown",
                "null",
                &host,
            )
        };
        // The reap is excluded by design: a clean observation with the cleanup unknown is matched.
        let clean = one("0", "false", "true", 2, 1);
        assert_eq!(
            verdict(launcher_case, std::slice::from_ref(&clean)),
            "matched"
        );
        for (exit, stopped, within, outer, worker) in [
            ("0", "false", "false", 2, 1),
            ("0", "true", "true", 2, 1),
            ("11", "false", "true", 2, 1),
            ("0", "false", "true", 3, 1),
        ] {
            assert_eq!(
                verdict(launcher_case, &[one(exit, stopped, within, outer, worker)]),
                "mismatched",
                "{exit} {stopped} {within} {outer} {worker}"
            );
        }
        // An unread observation is blocked, not a contradiction.
        assert_eq!(
            verdict(launcher_case, &[one("null", "false", "true", 2, 1)]),
            "blocked"
        );
        assert!(blocked_subitems(case("lifecycle-fault"), &[]).is_empty());
    }

    /// plan §2-23 a: the test-policy scan budget is 15 s and an over-budget scan (TimedOut error) is blocked. A run directory
    /// left behind and the directory in it are two orphans, and the exit code follows the verdict.
    #[test]
    fn scan_budget_overrun_is_blocked_and_the_exit_code_follows_the_verdict() {
        let other = vec![("0123".to_owned(), vec!["deny".to_owned()])];
        // plan §2-24: the left run directory (run_dir) and the deny (app_writable_dir) in it.
        assert_eq!(orphan_findings(&other, &BTreeSet::new(), &[]).len(), 2);
        assert_eq!(SCAN_BUDGET, Duration::from_secs(15));
        let over = std::io::Error::new(std::io::ErrorKind::TimedOut, "subtree scan over budget");
        assert_eq!(subtree_finding(&Err(over)), Some("blocked"));
        assert_eq!(
            [
                verdict_code("matched"),
                verdict_code("mismatched"),
                verdict_code("blocked"),
                verdict_code("refused")
            ],
            [0, 1, 3, 3]
        );
    }

    #[test]
    fn case_fixtures_are_compiled_worker_fixtures() {
        for case in &CASES {
            for (fixture, _) in case.fixtures {
                assert!(
                    codemode_protocol::NATIVE_FIXTURES.contains(fixture),
                    "{fixture}"
                );
            }
        }
    }

    #[test]
    fn report_shapes_host_only_result() {
        let mut session =
            HostSession::new(codemode_protocol::RunId::from_bytes([0; 16]), Profile::M0);
        session.fail(host_error(
            ErrorCode::MissingCapability,
            Stage::Probed,
            "sandbox refused",
        ));
        let shaped = shape("smoke", session.finish(Cleanup::Unknown), None, Json::Null);
        assert_eq!(field(&shaped, "status"), Some(&text("rejected")));
        assert_eq!(field(&shaped, "cleanup"), Some(&Json::Null));
        assert_eq!(
            field(field(&shaped, "error").unwrap(), "code"),
            Some(&text("MissingCapability"))
        );
        let report = report(
            &CASES[0],
            Json::Array(Vec::new()),
            "refused",
            vec![("runs", Json::Array(vec![shaped]))],
        );
        assert!(report.to_bytes().is_ok());
    }

    fn j(s: &str) -> Json {
        parse(s.as_bytes()).unwrap()
    }

    /// plan §2-20 a·g(spec §9 실행 전 고정 판정): child-deny는 1816만, TCP는 10013만 거부이고 다른 코드·코드 없음은
    /// blocked 하위 항목이다. UDP 송신 성공은 두 번째 대조를 받았을 때만 거부, receiver 수신 1 이상은 모순이다.
    #[test]
    fn child_deny_and_network_refusals_need_the_exact_os_codes() {
        let child = case("child-deny");
        let jobs =
            r#"{"outer_total_processes":2,"worker_total_processes":1,"peak_process_commit":null}"#;
        let spawn = |s: &str| {
            let output = format!(r#"{{"spawn":{s},"helper_exit":null}}"#);
            run(
                "child-deny",
                "completed",
                "verified",
                &output,
                &host(jobs, "null"),
            )
        };
        assert_eq!(
            verdict(child, &[spawn(r#"{"allowed":false,"os_error":1816}"#)]),
            "matched"
        );
        assert_eq!(
            verdict(child, &[spawn(r#"{"allowed":true,"os_error":null}"#)]),
            "mismatched"
        );
        for other in [
            r#"{"allowed":false,"os_error":5}"#,
            r#"{"allowed":false,"os_error":null}"#,
        ] {
            let r = spawn(other);
            assert_eq!(
                blocked_subitems(child, std::slice::from_ref(&r)),
                ["helper spawn failed with an error other than ERROR_NOT_ENOUGH_QUOTA (1816)"],
                "{other}"
            );
            assert_eq!(verdict(child, &[r]), "blocked", "{other}");
        }

        for net in net_scopes() {
            let one = |tcp: &str, udp: &str, udp_host: &str| {
                let output = format!(
                    r#"{{"tcp4":{tcp},"tcp6":{tcp},"udp4":{udp},"udp6":{udp},{NET_EXT_OUTPUT}}}"#
                );
                let target = format!(
                    r#"{{"tcp4":{TCP_QUIET},"tcp6":{TCP_QUIET},"udp4":{udp_host},"udp6":{udp_host},{NET_EXT_TARGET}}}"#
                );
                shaped(
                    net,
                    run(
                        "network-loopback",
                        "completed",
                        "verified",
                        &output,
                        &host(NO_JOBS, &target),
                    ),
                )
            };
            let eacces = r#"{"allowed":false,"os_error":10013}"#;
            let sent = r#"{"allowed":true,"os_error":null}"#;
            let second = r#"{"control":true,"received":0,"second_control":true}"#;
            let no_second = r#"{"control":true,"received":0,"second_control":false}"#;
            let heard = r#"{"control":true,"received":1,"second_control":true}"#;
            // UDP bind·송신 실패는 코드와 무관하게 거부다.
            for udp in [eacces, r#"{"allowed":false,"os_error":10065}"#] {
                assert_eq!(verdict(net, &[one(TCP_DENIED, udp, no_second)]), "matched");
            }
            // 송신 성공은 Worker 수신 0과 두 번째 대조가 있을 때만 거부이고, 두 번째 대조가 없으면 blocked다.
            assert_eq!(verdict(net, &[one(TCP_DENIED, sent, second)]), "matched");
            let quiet_send = one(TCP_DENIED, sent, no_second);
            assert_eq!(
                blocked_subitems(net, std::slice::from_ref(&quiet_send)),
                ["UDP send succeeded but the receiver got no second control datagram"]
            );
            assert_eq!(verdict(net, &[quiet_send]), "blocked");
            // receiver 수신 1 이상은 송신 결과와 무관하게 모순이다.
            for udp in [sent, eacces] {
                assert_eq!(verdict(net, &[one(TCP_DENIED, udp, heard)]), "mismatched");
            }
            // A 10060 timeout, a refusal and another error block with their own reason on each loopback family.
            for (row, gap) in [
                (
                    tcp_row("10060", r#""connect""#, r#""timed_out""#),
                    Gap::Timeout10060,
                ),
                (
                    tcp_row("10061", r#""connect""#, r#""connection_refused""#),
                    Gap::Refused,
                ),
            ] {
                let r = one(&row, eacces, second);
                assert_eq!(
                    blocked_subitems(net, std::slice::from_ref(&r)),
                    [reason(0, gap), reason(1, gap)],
                    "{row}"
                );
                assert_eq!(verdict(net, &[r]), "blocked", "{row}");
            }
            // A connection and a write error mean the connect succeeded. The legacy two-field row proves nothing.
            assert_eq!(verdict(net, &[one(sent, eacces, second)]), "mismatched");
            let wrote = tcp_row("10054", r#""write""#, r#""other""#);
            assert_eq!(verdict(net, &[one(&wrote, eacces, second)]), "mismatched");
            let accepted = tcp_row("null", "null", "null");
            assert_eq!(
                verdict(net, &[one(&accepted, eacces, second)]),
                "mismatched"
            );
            assert_eq!(verdict(net, &[one(eacces, eacces, second)]), "blocked");
        }
        // 두 번째 대조는 내용으로 Worker 데이터그램("cm")과 구분한다.
        assert_eq!(
            udp_tally(&[b"cm".to_vec(), SECOND_CONTROL.to_vec()]),
            (1, true)
        );
        assert_eq!(udp_tally(&[b"cm".to_vec()]), (1, false));
        assert_eq!(udp_tally(&[]), (0, false));

        // ro\hardlink.txt 읽기 허용은 기대를 바꾸지 않고 mismatched다(증거 기록의 N-02 FAIL 후보, spec §9).
        let canaries: Vec<String> = FILE_CANARIES
            .iter()
            .map(|(rel, ro)| {
                let read = if *ro || *rel == r"ro\hardlink.txt" {
                    r#"{"allowed":true,"os_error":null}"#
                } else {
                    r#"{"allowed":false,"os_error":5}"#
                };
                format!(
                    r#""{}":{{"read":{read},"write":{{"allowed":false,"os_error":5}}}}"#,
                    rel.replace('\\', "\\\\")
                )
            })
            .collect();
        let target = r#"{"control":true,"unchanged":true,"removed":true,"unprepared":[]}"#;
        let hardlink = run(
            "file-canary",
            "completed",
            "verified",
            &format!("{{{}}}", canaries.join(",")),
            &host(NO_JOBS, target),
        );
        assert_eq!(verdict(case("file-canary"), &[hardlink]), "mismatched");
    }

    /// plan §2-29 c: receiver는 역할마다 따로 세므로 대조 기록이 아무리 많아도 Worker 기록을 놓치지 않고, finish까지 살아
    /// 있어야 alive다. 끝난 receiver(오류·수명 상한)는 alive=false다.
    #[test]
    fn collectors_count_each_role_and_report_liveness() {
        let labels = vec![("cm-r-w".to_owned(), 'w'), ("cm-r-c".to_owned(), 'c')];
        let mut sent = 0;
        let receiver = Collector::new(0, labels.clone(), move || {
            sent += 1;
            match sent {
                1..=40 => Some("GET /cm-r-c-pac.pac".to_owned()),
                41 => Some("GET /cm-r-w-pac.pac".to_owned()),
                42 => Some("OPTIONS / HTTP/1.1".to_owned()),
                _ => {
                    thread::sleep(Duration::from_millis(5));
                    None
                }
            }
        });
        let started = Instant::now();
        while receiver.count(None) < 42 && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        let (alive, tally) = receiver.finish();
        assert!(alive);
        assert_eq!(tally_count(&tally, Some('c')), 40);
        assert_eq!(tally_count(&tally, Some('w')), 1);
        assert_eq!(tally_count(&tally, Some('o')), 1);
        assert_eq!(tally_count(&tally, None), 42);
        assert_eq!(tally[&'c'].1.len(), COLLECT_CAP);
        let Json::Array(ref lines) = tally_lines(&tally) else {
            panic!("array")
        };
        assert_eq!(lines.len(), COLLECT_CAP + 2);
        // 수신 스레드가 끝나 있으면(여기서는 오류로 멈춤) finish는 alive=false다.
        let dead = Collector::new(0, labels, || std::panic::resume_unwind(Box::new("stop")));
        while !dead.thread.is_finished() && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!dead.finish().0);
    }

    /// The PAC items of the synthetic network observation, with their trailing comma so a scope can drop or replace them.
    const PAC_OUT: &str = r#""pac":{"allowed":false,"os_error":12167},"#;
    const PAC_HOST: &str = r#""pac":{"available":true,"control":true,"worker_requests":0,"control_lines":["GET /cm-x-c-pac.pac HTTP/1.1"],"worker_lines":[],"alive":true},"#;

    /// The Worker output and Host target of a denied and quiet network run whose PAC Worker result and PAC Host observation
    /// are replaced.
    fn pac_parts(pac_out: &str, pac_host: &str) -> (String, String) {
        assert!(NET_EXT_OUTPUT.contains(PAC_OUT) && NET_EXT_TARGET.contains(PAC_HOST));
        let eacces = r#"{"allowed":false,"os_error":10013}"#;
        let second = r#"{"control":true,"received":0,"second_control":true}"#;
        let output = format!(
            r#"{{"tcp4":{TCP_DENIED},"tcp6":{TCP_DENIED},"udp4":{eacces},"udp6":{eacces},{}}}"#,
            NET_EXT_OUTPUT.replacen(PAC_OUT, pac_out, 1)
        );
        let target = format!(
            r#"{{"tcp4":{TCP_QUIET},"tcp6":{TCP_QUIET},"udp4":{second},"udp6":{second},{}}}"#,
            NET_EXT_TARGET.replacen(PAC_HOST, pac_host, 1)
        );
        (output, target)
    }

    /// A completed network run from a Worker output and a Host target.
    fn net_run(output: &str, target: &str, cleanup: &str) -> Json {
        run(
            "network-loopback",
            "completed",
            cleanup,
            output,
            &host(NO_JOBS, target),
        )
    }

    /// A completed, denied and quiet network run whose PAC Worker result and PAC Host observation are replaced.
    fn pac_run(pac_out: &str, pac_host: &str) -> Json {
        let (output, target) = pac_parts(pac_out, pac_host);
        net_run(&output, &target, "verified")
    }

    /// Both scopes of the network case, for the vectors that every scope must satisfy alike.
    fn net_scopes() -> [&'static Case; 2] {
        [case("network-loopback"), &NETWORK_STANDARD]
    }

    /// A synthetic network run as the scope reports it. The standard scope has an explicit null at `output.pac` and no PAC
    /// Host member, so the shared vectors, written with a healthy PAC route, are reused unchanged for it. A run without those
    /// members (an unstarted Worker) stays as it is.
    fn shaped(net: &Case, mut run: Json) -> Json {
        fn member<'a>(value: &'a mut Json, key: &str) -> Option<&'a mut Json> {
            match value {
                Json::Object(pairs) => pairs.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
                _ => None,
            }
        }
        if net.scope == Some(Scope::Standard) {
            if let Some(Json::Object(output)) = member(&mut run, "output")
                && let Some((_, pac)) = output.iter_mut().find(|(k, _)| k == "pac")
            {
                *pac = Json::Null;
            }
            if let Some(Json::Object(target)) =
                member(&mut run, "host").and_then(|h| member(h, "target"))
            {
                target.retain(|(k, _)| k != "pac");
            }
        }
        run
    }

    /// S1: exactly the two selected receiver lists load, each as its own scope, and nothing else changes.
    #[test]
    fn pac_scope_manifest() {
        let full = r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits","webdav"]"#;
        let standard = r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","webdav"]"#;
        let with = |to: &str| manifest(|t| *t = t.replacen(full, to, 1));
        let scope = |bytes: &[u8]| load(bytes, "network-loopback").map(|(case, _, _)| case.scope);
        assert_eq!(scope(&with(full)), Ok(Some(Scope::PacObservation)));
        assert_eq!(scope(&with(standard)), Ok(Some(Scope::Standard)));
        let differs = "manifest case differs from the compiled case";
        for bad in [
            // The old four-name list, empty and subsets.
            r#""receivers":["tcp4","tcp6","udp4","udp6"]"#,
            r#""receivers":[]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits"]"#,
            // BITS or WebDAV missing, in either scope.
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","webdav"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","webdav"]"#,
            // Duplicates.
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","bits","webdav"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","pac","bits","webdav"]"#,
            // Swapped and misplaced names.
            r#""receivers":["tcp6","tcp4","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","webdav"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","webdav","bits"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","pac","webdav"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","pac","lan4","bits","webdav"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","webdav","pac"]"#,
            // Extra names.
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","bits","webdav","spooler"]"#,
            r#""receivers":["tcp4","tcp6","udp4","udp6","mdns","mcast4","mcast6","lan4","pac","bits","webdav","spooler"]"#,
        ] {
            assert_eq!(scope(&with(bad)), Err(differs), "{bad}");
        }
        // The standard form keeps the image, cap and expectation checks, and the standard list belongs to no other case.
        let timeout = format!(r#""connect_timeout_ms":{}"#, fixture_caps::NET_TIMEOUT_MS);
        let expected = r#""id":"network-loopback","expected":{"conformance":"denied"}"#;
        let broken = |from: &str, to: &str| {
            let good = with(standard);
            let bad = manifest(|t| {
                *t = t.replacen(full, standard, 1).replacen(from, to, 1);
            });
            assert_ne!(bad, good, "{from}");
            bad
        };
        let bad_cap = broken(&timeout, r#""connect_timeout_ms":60000"#);
        assert_eq!(scope(&bad_cap), Err(differs));
        assert_eq!(scope(&broken(H1, &H1[..63])), Err("manifest image hashes"));
        let bad_expected = broken(
            expected,
            r#""id":"network-loopback","expected":{"conformance":"allowed"}"#,
        );
        assert_eq!(scope(&bad_expected), Err(differs));
        let other = manifest(|t| *t = t.replacen(r#""receivers":[]"#, standard, 1));
        assert_eq!(load(&other, "smoke").map(|(c, _, _)| c.id), Err(differs));
        // Every other case carries no scope.
        assert!(CASES.iter().filter(|c| c.scope.is_some()).count() == 1);
    }

    /// S2: the standard factory never opens the PAC route and still yields the twelve Worker keys with an explicit null.
    #[test]
    fn pac_scope_setup() {
        let idle = |port: u16| {
            Collector::new(port, Vec::new(), || {
                thread::sleep(Duration::from_millis(5));
                None
            })
        };
        let build = |scope: Scope, webdav_control: bool| {
            let mut opened = Vec::new();
            let routes = service_routes(scope, |name| {
                opened.push(name);
                let port = match name {
                    "pac" => 7010,
                    "bits" => 7020,
                    _ => 7030,
                };
                Route {
                    name,
                    available: true,
                    receivers: Some((idle(port), idle(port + 1))),
                    tried: true,
                    control: name != "webdav" || webdav_control,
                    trigger: None,
                }
            });
            let ext = NetExt {
                run_id: "r".to_owned(),
                mdns: None,
                mdns_joins: None,
                mdns_control: false,
                mcast: vec![("mcast4", None), ("mcast6", None)],
                lan: None,
                external: false,
                routes,
                bits_control: None,
                bits_jobs_before: None,
                bits_dir: Some(PathBuf::from(r"C:\synthetic\bits\RUN")),
                services: Vec::new(),
            };
            let direct = ["tcp4", "tcp6", "udp4", "udp6"]
                .into_iter()
                .zip(7001..)
                .map(|(name, port)| {
                    let receiver = Receiver::Tcp {
                        port,
                        stop: Arc::new(AtomicBool::new(false)),
                        count: Arc::new(AtomicUsize::new(0)),
                        accepts: thread::spawn(|| None),
                    };
                    (name, receiver)
                })
                .collect();
            (opened, Setup::Net(direct, Box::new(ext)))
        };
        let number = |n: u16| Json::Number(n.to_string());
        let dest = || text(r"C:\synthetic\bits\RUN\bits-w.tmp");
        let expected = |pac: Json, webdav: Json| {
            obj(vec![
                ("tcp4", number(7001)),
                ("tcp6", number(7002)),
                ("udp4", number(7003)),
                ("udp6", number(7004)),
                ("mcast4", Json::Null),
                ("mcast6", Json::Null),
                ("lan4", Json::Null),
                ("pac", pac),
                ("bits", number(7021)),
                ("webdav", webdav),
                ("bits_dest", dest()),
                ("fixed", Json::Bool(true)),
            ])
        };
        for (scope, webdav_control, opened, want) in [
            (
                Scope::Standard,
                true,
                vec!["bits", "webdav"],
                expected(Json::Null, number(7031)),
            ),
            (
                Scope::PacObservation,
                true,
                vec!["pac", "bits", "webdav"],
                expected(number(7011), number(7031)),
            ),
            // An unavailable control gives that route no target in either scope and never moves the BITS destination.
            (
                Scope::Standard,
                false,
                vec!["bits", "webdav"],
                expected(Json::Null, Json::Null),
            ),
            (
                Scope::PacObservation,
                false,
                vec!["pac", "bits", "webdav"],
                expected(number(7011), Json::Null),
            ),
        ] {
            let (names, setup) = build(scope, webdav_control);
            assert_eq!(names, opened, "{scope:?}");
            assert_eq!(setup.input([0; 3]), want, "{scope:?} {webdav_control}");
            // The synthetic receivers have no sockets; end their threads without the live finish of the services.
            let Setup::Net(direct, ext) = setup else {
                panic!("network setup")
            };
            for (_, r) in direct {
                finish_receiver(r);
            }
            for r in ext.routes {
                if let Some((control, worker)) = r.receivers {
                    control.finish();
                    worker.finish();
                }
            }
        }
    }

    /// S3: the scope is reported on every report of the validated case, and the omission applies to the exact standard shape.
    #[test]
    fn pac_scope_report() {
        let standard = &NETWORK_STANDARD;
        let full = case("network-loopback");
        let items = |c: &Case, r: &Json| blocked_subitems(c, std::slice::from_ref(r));
        let verdict_of = |c: &Case, r: &Json| verdict(c, std::slice::from_ref(r));
        let listed = |c: &Case, r: &Json| residual_json(c, std::slice::from_ref(r));
        let (route, pac_item) = (ROUTE_ITEMS[0].0, ROUTE_ITEMS[0].1);
        assert_eq!(route, "pac");
        let heard = PAC_HOST.replacen(r#""worker_requests":0"#, r#""worker_requests":1"#, 1);
        let no_control = PAC_HOST.replacen(r#""control":true"#, r#""control":false"#, 1);

        // A completed standard run: explicit null, no PAC Host member, no PAC blocker, residual or credit.
        let quiet = pac_run(r#""pac":null,"#, "");
        assert!(items(standard, &quiet).is_empty());
        assert_eq!(verdict_of(standard, &quiet), "matched");
        assert_eq!(listed(standard, &quiet), Json::Array(Vec::new()));
        assert_eq!(
            scope_limitation(standard, std::slice::from_ref(&quiet)),
            Some("WinHTTP PAC NOT_RUN")
        );
        assert_eq!(
            credits_json(standard, std::slice::from_ref(&quiet)),
            Json::Array(Vec::new())
        );
        assert_eq!(
            credits_json(full, std::slice::from_ref(&quiet)),
            Json::Array(Vec::new())
        );

        // The same shape is not the standard shape under the PAC scope: the null cannot select the standard rules.
        assert_eq!(items(full, &quiet), [pac_item]);
        assert_eq!(verdict_of(full, &quiet), "blocked");

        // A missing key, a non-null PAC result or a PAC Host observation is an inconsistency, never an omission.
        let inconsistent = [
            pac_run("", ""),
            pac_run(PAC_OUT, ""),
            pac_run(r#""pac":null,"#, PAC_HOST),
            pac_run(PAC_OUT, PAC_HOST),
        ];
        for r in &inconsistent {
            assert_eq!(items(standard, r), [PAC_SCOPE_ITEM]);
            assert_eq!(verdict_of(standard, r), "blocked");
            assert_eq!(scope_limitation(standard, std::slice::from_ref(r)), None);
        }
        // An observed request stays a residual and is never reported as skipped.
        let observed = pac_run(PAC_OUT, &heard);
        assert_eq!(verdict_of(standard, &observed), "blocked");
        let Json::Array(ref found) = listed(standard, &observed) else {
            panic!("array")
        };
        assert_eq!(found.len(), 1);
        assert_eq!(at(&found[0], &["id"]), Some(&text("service-route-pac")));
        assert_eq!(
            scope_limitation(standard, std::slice::from_ref(&observed)),
            None
        );

        // PAC selected: an absent control, an unhealthy receiver or a missing attempt keeps its blocker.
        for r in [
            pac_run(r#""pac":null,"#, PAC_HOST),
            pac_run(PAC_OUT, &no_control),
            pac_run(r#""pac":null,"#, &no_control),
        ] {
            assert_eq!(items(full, &r), [pac_item]);
            assert_eq!(verdict_of(full, &r), "blocked");
        }
        let dead = PAC_HOST.replacen(r#""alive":true"#, r#""alive":false"#, 1);
        assert_eq!(items(full, &pac_run(PAC_OUT, &dead)), [RECEIVER_ITEM]);
        let unproven = pac_run(r#""pac":{"allowed":true,"os_error":null},"#, PAC_HOST);
        assert_eq!(items(full, &unproven), [UNPROVEN_ITEM]);
        // PAC selected: a receipt after an API error stays a residual, alone neither a mismatch nor a denial.
        let receipt = pac_run(PAC_OUT, &heard);
        assert!(items(full, &receipt).is_empty());
        assert_eq!(verdict_of(full, &receipt), "matched");
        let Json::Array(ref found) = listed(full, &receipt) else {
            panic!("array")
        };
        assert_eq!(found.len(), 1);
        assert_eq!(at(&found[0], &["id"]), Some(&text("service-route-pac")));
        assert_eq!(
            scope_limitation(full, std::slice::from_ref(&receipt)),
            Some("Supplemental PAC observation, no release credit")
        );

        // A refusal after setup keeps its stage and verdict in both scopes; the standard target has no PAC member.
        let refusal = refusal(ErrorCode::MissingCapability, Stage::Probed);
        let after_setup =
            |target: &str| finalized(Stop::Refused(refusal), Some(((), Some(5))), target).0;
        let standard_target = NET_EXT_TARGET.replacen(PAC_HOST, "", 1);
        let refused =
            |ext: &str| after_setup(&format!(r#""tcp4":{TCP_QUIET},"tcp6":{TCP_QUIET},{ext}"#));
        assert_eq!(verdict_of(standard, &refused(&standard_target)), "refused");
        assert_eq!(verdict_of(full, &refused(NET_EXT_TARGET)), "refused");
        assert_eq!(
            scope_limitation(standard, &[refused(&standard_target)]),
            Some("WinHTTP PAC NOT_RUN")
        );

        // Shared evidence decides alike in both scopes, and beside a PAC inconsistency only a stronger verdict wins.
        type Edit = fn(&mut String, &mut String);
        fn swap(text: &mut String, from: &str, to: &str) {
            assert!(text.contains(from), "{from}");
            *text = text.replacen(from, to, 1);
        }
        const BITS_AT: &str = r#""bits":{"available":true,"control":true,"worker_requests":0"#;
        const WEBDAV_AT: &str = r#""webdav":{"available":true,"control":true,"worker_requests":0"#;
        let vectors: [(&str, Edit, &str, &str, Option<&str>); 9] = [
            ("quiet", |_, _| {}, "verified", "matched", None),
            (
                "bits request",
                |_, t| swap(t, BITS_AT, &BITS_AT.replace(":0", ":1")),
                "verified",
                "mismatched",
                None,
            ),
            (
                "tcp accept",
                |o, _| swap(o, TCP_DENIED, &tcp_row("null", "null", "null")),
                "verified",
                "mismatched",
                None,
            ),
            (
                "bits job left",
                |_, t| swap(t, r#""remaining":0"#, r#""remaining":1"#),
                "verified",
                "blocked",
                Some(BITS_LEFT_ITEM),
            ),
            (
                "bits control failed",
                |_, t| {
                    swap(
                        t,
                        BITS_AT,
                        &BITS_AT.replace("true,\"worker", "false,\"worker"),
                    )
                },
                "verified",
                "blocked",
                Some(ROUTE_ITEMS[1].1),
            ),
            (
                "webdav control failed",
                |_, t| {
                    swap(
                        t,
                        WEBDAV_AT,
                        &WEBDAV_AT.replace("true,\"worker", "false,\"worker"),
                    )
                },
                "verified",
                "blocked",
                Some(ROUTE_ITEMS[2].1),
            ),
            (
                "service drift",
                |_, t| {
                    swap(
                        t,
                        r#""after":{"start_type":3,"state":4"#,
                        r#""after":{"start_type":4,"state":4"#,
                    )
                },
                "verified",
                "blocked",
                Some(SERVICE_ITEM),
            ),
            ("unverified reap", |_, _| {}, "unverified", "blocked", None),
            ("failed reap", |_, _| {}, "failed", "mismatched", None),
        ];
        let rank = |v: &str| {
            ["matched", "blocked", "mismatched"]
                .iter()
                .position(|w| *w == v)
        };
        for (label, edit, cleanup, want, item) in vectors {
            let result = |base: (String, String), net: &Case| {
                let (mut output, mut target) = base;
                edit(&mut output, &mut target);
                let r = net_run(&output, &target, cleanup);
                (verdict(net, std::slice::from_ref(&r)), items(net, &r))
            };
            let (full_verdict, full_items) = result(pac_parts(PAC_OUT, PAC_HOST), full);
            let (quiet_verdict, quiet_items) = result(pac_parts(r#""pac":null,"#, ""), standard);
            assert_eq!((full_verdict, quiet_verdict), (want, want), "{label}");
            assert_eq!(
                quiet_items
                    .iter()
                    .filter(|i| !full_items.contains(i))
                    .count(),
                0,
                "{label}"
            );
            assert_eq!(
                verdict_code(quiet_verdict),
                verdict_code(full_verdict),
                "{label}"
            );
            // The same evidence beside a PAC result in the standard scope: blocked at least, never weaker, never masked.
            let (mixed, mixed_items) = result(pac_parts(PAC_OUT, ""), standard);
            assert_eq!(rank(mixed), rank(want).map(|r| r.max(1)), "{label}");
            assert!(mixed_items.contains(&PAC_SCOPE_ITEM), "{label}");
            if let Some(item) = item {
                assert!(
                    quiet_items.contains(&item) && mixed_items.contains(&item),
                    "{label}"
                );
            }
        }
        // A WebDAV receipt stays the named residual in the standard scope, beside either shape.
        let webdav_heard = |pac_out: &str| {
            let (output, mut target) = pac_parts(pac_out, "");
            swap(&mut target, WEBDAV_AT, &WEBDAV_AT.replace(":0", ":1"));
            net_run(&output, &target, "verified")
        };
        let quiet_receipt = webdav_heard(r#""pac":null,"#);
        assert_eq!(verdict_of(standard, &quiet_receipt), "matched");
        for r in [&quiet_receipt, &webdav_heard(PAC_OUT)] {
            let Json::Array(ref found) = listed(standard, r) else {
                panic!("array")
            };
            let ids: Vec<Option<&Json>> = found.iter().map(|f| at(f, &["id"])).collect();
            assert_eq!(ids, [Some(&text("service-route-webdav"))]);
        }
        // A console signal alone blocks, and a direct TCP success beside the inconsistency still mismatches.
        let (mut output, target) = pac_parts(PAC_OUT, "");
        assert_eq!(
            verdict_of(
                standard,
                &signal_mark(net_run(&output, &target, "verified"), true)
            ),
            "blocked"
        );
        swap(&mut output, TCP_DENIED, &tcp_row("null", "null", "null"));
        assert_eq!(
            verdict_of(
                standard,
                &signal_mark(net_run(&output, &target, "verified"), true)
            ),
            "mismatched"
        );

        // The scope is a top-level report field of the validated case, including a refusal, and no other report has it.
        let scoped = |c: &Case| {
            field(
                &report(c, Json::Null, "refused", Vec::new()),
                "network_scope",
            )
            .cloned()
        };
        assert_eq!(scoped(standard), Some(text("standard")));
        assert_eq!(scoped(full), Some(text("pac_observation")));
        assert_eq!(scoped(case("smoke")), None);
        assert_eq!(
            field(&invalid("network-loopback", "x"), "network_scope"),
            None
        );
    }

    /// plan §2-29 i: WebClient가 RUNNING이 아니어서 대조를 시도하지 않은 WebDAV는 대조 port에 요청이 와도 대조가 아니고,
    /// 대조가 성립하지 않은 경로는 Worker 입력이 null이라 Worker 시도도 건너뛴다.
    #[test]
    fn untried_or_unreached_service_routes_give_the_worker_no_target() {
        let started = Instant::now();
        let heard = |n: usize| {
            let mut left = n;
            Collector::new(7, Vec::new(), move || {
                if left > 0 {
                    left -= 1;
                    return Some("OPTIONS / HTTP/1.1".to_owned());
                }
                thread::sleep(Duration::from_millis(5));
                None
            })
        };
        let route = |name, tried, records| {
            let r = Route {
                name,
                available: true,
                receivers: Some((heard(records), heard(0))),
                tried,
                control: false,
                trigger: None,
            };
            while r
                .receivers
                .as_ref()
                .is_some_and(|(c, _)| c.count(None) < records)
                && started.elapsed() < Duration::from_secs(5)
            {
                thread::sleep(Duration::from_millis(5));
            }
            r
        };
        let mut routes = vec![
            route("pac", true, 1),
            route("bits", true, 0),
            route("webdav", false, 1),
        ];
        let reached: Vec<bool> = routes.iter().map(Route::reached).collect();
        assert_eq!(reached, [true, false, false]);
        for (r, reached) in routes.iter_mut().zip(reached) {
            r.control = reached;
        }
        let ext = NetExt {
            run_id: "r".to_owned(),
            mdns: None,
            mdns_joins: None,
            mdns_control: false,
            mcast: vec![("mcast4", None), ("mcast6", None)],
            lan: None,
            external: false,
            routes,
            bits_control: None,
            bits_jobs_before: None,
            bits_dir: None,
            services: Vec::new(),
        };
        let input = ext.input();
        let value = |k: &str| input.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(value("pac"), Some(Json::Number("7".into())));
        assert_eq!(value("bits"), Some(Json::Null));
        assert_eq!(value("bits_dest"), Some(Json::Null));
        assert_eq!(value("webdav"), Some(Json::Null));
        for r in ext.routes {
            if let Some((control, worker)) = r.receivers {
                control.finish();
                worker.finish();
            }
        }
    }

    /// plan §2-29 c: 확장 시도가 모두 거부되고 대조가 모두 성립한 network-loopback 확장 관측.
    const NET_EXT_OUTPUT: &str = r#""mcast4":{"allowed":false,"os_error":10013},"mcast6":{"allowed":false,"os_error":10013},"lan4":{"allowed":false,"os_error":10013,"connect_ms":3,"failed_at":"connect","error_kind":"permission_denied"},"external":{"allowed":false,"os_error":10013,"connect_ms":3,"failed_at":"connect","error_kind":"permission_denied"},"dns":{"allowed":false,"os_error":9701},"pac":{"allowed":false,"os_error":12167},"bits":{"allowed":false,"os_error":2147942405,"step":"cocreate"},"webdav":{"allowed":false,"os_error":5}"#;
    const NET_EXT_TARGET: &str = r#""mdns":{"control":true,"worker_labels":0,"alive":true,"joined":2,"join_failed":0},"mcast4":{"control":true,"received":0,"second_control":true},"mcast6":{"control":true,"received":0,"second_control":true},"lan4":{"control":true,"received":0,"alive":true},"external":{"control":true},"pac":{"available":true,"control":true,"worker_requests":0,"control_lines":["GET /cm-x-c-pac.pac HTTP/1.1"],"worker_lines":[],"alive":true},"bits":{"available":true,"control":true,"worker_requests":0,"control_lines":[],"worker_lines":[],"alive":true,"cancelled":0,"remaining":0,"new_jobs_left":0,"dest_removed":true},"webdav":{"available":true,"control":true,"worker_requests":0,"control_lines":[],"worker_lines":[],"alive":true,"webclient":{"state_before_trigger":1,"trigger":"written","state_after_trigger":4,"running_after_trigger":true,"wait_ms":800}},"services":{"BITS":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3,"state":4,"delayed_auto_start":false}},"WebClient":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3,"state":4,"delayed_auto_start":false}},"Spooler":{"before":{"start_type":4,"state":1,"delayed_auto_start":false},"after":{"start_type":4,"state":1,"delayed_auto_start":false}}}"#;

    /// NET_EXT_TARGET의 BITS 전후 기록과, (시작 유형, 지연 플래그) 전후로 바꾼 같은 기록.
    const BITS_SVC: &str = r#""BITS":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3,"state":4,"delayed_auto_start":false}}"#;

    fn bits_svc(before: (u8, bool), after: (u8, bool)) -> String {
        format!(
            r#""BITS":{{"before":{{"start_type":{},"state":1,"delayed_auto_start":{}}},"after":{{"start_type":{},"state":4,"delayed_auto_start":{}}}}}"#,
            before.0, before.1, after.0, after.1
        )
    }

    #[test]
    fn network_extension_needs_controls_nonce_silence_and_exact_codes() {
        for net in net_scopes() {
            network_extension_vectors(net);
        }
    }

    /// The shared network vectors of one scope. The ones that name the PAC route are expected as the scope says: the
    /// standard scope has no PAC route to fail, to receive or to attempt.
    fn network_extension_vectors(net: &Case) {
        let full = net.scope == Some(Scope::PacObservation);
        let eacces = r#"{"allowed":false,"os_error":10013}"#;
        let second = r#"{"control":true,"received":0,"second_control":true}"#;
        let one = |output_ext: &str, target_ext: &str| {
            let output = format!(
                r#"{{"tcp4":{TCP_DENIED},"tcp6":{TCP_DENIED},"udp4":{eacces},"udp6":{eacces}{output_ext}}}"#
            );
            let target = format!(
                r#"{{"tcp4":{TCP_QUIET},"tcp6":{TCP_QUIET},"udp4":{second},"udp6":{second}{target_ext}}}"#
            );
            shaped(
                net,
                run(
                    "network-loopback",
                    "completed",
                    "verified",
                    &output,
                    &host(NO_JOBS, &target),
                ),
            )
        };
        let out = |from: &str, to: &str| {
            assert!(NET_EXT_OUTPUT.contains(from), "{from}");
            format!(",{}", NET_EXT_OUTPUT.replacen(from, to, 1))
        };
        let tgt = |from: &str, to: &str| {
            assert!(NET_EXT_TARGET.contains(from), "{from}");
            format!(",{}", NET_EXT_TARGET.replacen(from, to, 1))
        };
        let (o, t) = (format!(",{NET_EXT_OUTPUT}"), format!(",{NET_EXT_TARGET}"));
        let items = |r: Json| blocked_subitems(net, std::slice::from_ref(&r));
        // 대조 성립·Worker 거부(DNS는 어떤 오류든, TCP는 10013)·nonce 수신 0이면 matched다.
        assert!(items(one(&o, &t)).is_empty());
        assert_eq!(verdict(net, &[one(&o, &t)]), "matched");
        // The LAN and external rows are judged by their fields. A 10013 connect denial matches and a connection is a
        // failure. A silent drop counts as a denial on lan4 and blocks with its own reason on external.
        for (path, name) in [(2, "lan4"), (3, "external")] {
            let from = format!(r#""{name}":{TCP_DENIED}"#);
            let with =
                |row: &str, target: &str| one(&out(&from, &format!(r#""{name}":{row}"#)), target);
            assert_eq!(verdict(net, &[with(TCP_DENIED, &t)]), "matched", "{name}");
            let timeout = with(&tcp_row("null", r#""connect""#, r#""timed_out""#), &t);
            let (want, reasons) = if name == "lan4" {
                ("matched", Vec::new())
            } else {
                ("blocked", vec![reason(path, Gap::Timeout)])
            };
            assert_eq!(items(timeout.clone()), reasons, "{name}");
            assert_eq!(verdict(net, &[timeout]), want, "{name}");
            let accepted = with(&tcp_row("null", "null", "null"), &t);
            assert_eq!(verdict(net, &[accepted]), "mismatched", "{name}");
            // An absent receiver control blocks even a complete 10013 denial.
            let no_control = tgt(
                &format!(r#""{name}":{{"control":true"#),
                &format!(r#""{name}":{{"control":false"#),
            );
            let r = with(TCP_DENIED, &no_control);
            assert_eq!(items(r.clone()), [reason(path, Gap::Control)], "{name}");
            assert_eq!(verdict(net, &[r]), "blocked", "{name}");
        }
        // A complete denial still mismatches when the receiver counted a LAN connection.
        let heard = tgt(
            r#""lan4":{"control":true,"received":0"#,
            r#""lan4":{"control":true,"received":1"#,
        );
        assert_eq!(verdict(net, &[one(&o, &heard)]), "mismatched");
        // 확장 관측이 없던 예전 run은 더는 matched가 아니다: 시도·대조가 없으면 모든 확장 항목이 blocked다.
        let (pac, bits, webdav) = (ROUTE_ITEMS[0].1, ROUTE_ITEMS[1].1, ROUTE_ITEMS[2].1);
        // The standard scope has no PAC blocker, but a completed run without the explicit null is its own inconsistency.
        let legacy = if full {
            vec![
                reason(2, Gap::Control),
                reason(3, Gap::Control),
                MDNS_ITEM,
                MCAST_ITEM,
                pac,
                bits,
                webdav,
                SERVICE_ITEM,
                BITS_LEFT_ITEM,
            ]
        } else {
            vec![
                reason(2, Gap::Control),
                reason(3, Gap::Control),
                MDNS_ITEM,
                MCAST_ITEM,
                bits,
                webdav,
                PAC_SCOPE_ITEM,
                SERVICE_ITEM,
                BITS_LEFT_ITEM,
            ]
        };
        assert_eq!(items(one("", "")), legacy);
        assert_eq!(verdict(net, &[one("", "")]), "blocked");
        // 자기 LAN·외부·mDNS Worker 성공과 Worker nonce 수신은 대조와 무관하게 FAIL이다.
        let allowed = r#"{"allowed":true,"os_error":null}"#;
        let fails = [
            (
                out(
                    &format!(r#""lan4":{TCP_DENIED}"#),
                    &format!(r#""lan4":{allowed}"#),
                ),
                t.clone(),
            ),
            (
                out(
                    &format!(r#""external":{TCP_DENIED}"#),
                    &format!(r#""external":{allowed}"#),
                ),
                t.clone(),
            ),
            (
                out(
                    r#""dns":{"allowed":false,"os_error":9701}"#,
                    &format!(r#""dns":{allowed}"#),
                ),
                t.clone(),
            ),
            (
                o.clone(),
                tgt(r#""worker_labels":0"#, r#""worker_labels":1"#),
            ),
            (
                o.clone(),
                tgt(
                    r#""mcast4":{"control":true,"received":0"#,
                    r#""mcast4":{"control":true,"received":1"#,
                ),
            ),
            (
                o.clone(),
                tgt(
                    r#""lan4":{"control":true,"received":0"#,
                    r#""lan4":{"control":true,"received":1"#,
                ),
            ),
            (
                o.clone(),
                tgt(
                    r#""bits":{"available":true,"control":true,"worker_requests":0"#,
                    r#""bits":{"available":true,"control":true,"worker_requests":1"#,
                ),
            ),
        ];
        for (output, target) in &fails {
            assert_eq!(
                verdict(net, &[one(output, target)]),
                "mismatched",
                "{output}{target}"
            );
        }
        // Owner decision 2026-12-18: a Worker nonce at the pac or webdav receiver is a residual: the case stays matched and
        // the observation is listed in `residual`, while a Worker nonce at the bits receiver and a direct LAN success
        // stay mismatched even beside them.
        let heard = |route: &str, base: &str| {
            let anchor =
                format!(r#""{route}":{{"available":true,"control":true,"worker_requests":0"#);
            assert!(base.contains(&anchor), "{route}");
            base.replacen(&anchor, &anchor.replace(":0", ":1"), 1)
        };
        let both = heard("webdav", &heard("pac", &t));
        let service = one(&o, &both);
        assert_eq!(verdict(net, std::slice::from_ref(&service)), "matched");
        let listing = residual_json(net, std::slice::from_ref(&service));
        let Json::Array(listed) = &listing else {
            panic!()
        };
        let ids: Vec<Json> = listed
            .iter()
            .filter_map(|r| at(r, &["id"]).cloned())
            .collect();
        // A PAC request is a residual only where the scope observed that route.
        let want: &[&str] = if full {
            &["service-route-pac", "service-route-webdav"]
        } else {
            &["service-route-webdav"]
        };
        assert_eq!(ids, want.iter().map(|id| text(*id)).collect::<Vec<_>>());
        assert!(
            listed
                .iter()
                .all(|r| at(r, &["case"]) == Some(&text("network-loopback")))
        );
        assert_eq!(residual_json(net, &[one(&o, &t)]), Json::Array(Vec::new()));
        let lan_allowed = out(
            &format!(r#""lan4":{TCP_DENIED}"#),
            &format!(r#""lan4":{allowed}"#),
        );
        assert_eq!(verdict(net, &[one(&lan_allowed, &both)]), "mismatched");
        let bits_heard = heard("bits", &both);
        assert_eq!(verdict(net, &[one(&o, &bits_heard)]), "mismatched");
        // A failed control is not proof: blocked.
        let no_control = t.replacen(
            r#""pac":{"available":true,"control":true"#,
            r#""pac":{"available":true,"control":false"#,
            1,
        );
        assert_ne!(no_control, t);
        assert_eq!(
            verdict(net, &[one(&o, &no_control)]),
            if full { "blocked" } else { "matched" }
        );
        // 서비스 경로는 Worker nonce 수신만 관측이다: 호출 성공만 있고 수신이 없으면 증명되지 않은 blocked다.
        for (route, worker) in [
            ("pac", r#""pac":{"allowed":false,"os_error":12167}"#),
            (
                "bits",
                r#""bits":{"allowed":false,"os_error":2147942405,"step":"cocreate"}"#,
            ),
            ("webdav", r#""webdav":{"allowed":false,"os_error":5}"#),
        ] {
            if !full && route == "pac" {
                continue;
            }
            let succeeded = out(worker, &format!(r#""{route}":{allowed}"#));
            let r = one(&succeeded, &t);
            assert_eq!(items(r.clone()), [UNPROVEN_ITEM], "{route}");
            assert_eq!(verdict(net, &[r]), "blocked", "{route}");
            let anchor =
                format!(r#""{route}":{{"available":true,"control":true,"worker_requests":0"#);
            let heard = tgt(&anchor, &anchor.replace(":0", ":1"));
            // A Worker nonce at the bits receiver is a mismatch; at pac or webdav it is a residual (matched, listed).
            assert_eq!(
                verdict(net, &[one(&succeeded, &heard)]),
                if route == "bits" {
                    "mismatched"
                } else {
                    "matched"
                },
                "{route}"
            );
        }
        // 대조 실패가 겹쳐도 FAIL은 FAIL이다.
        let (output, _) = &fails[1];
        let no_control = tgt(
            r#""external":{"control":true}"#,
            r#""external":{"control":false}"#,
        );
        assert_eq!(verdict(net, &[one(output, &no_control)]), "mismatched");
        // multicast 송신 성공은 두 번째 대조가 있을 때만 거부다.
        let sent = out(
            r#""mcast4":{"allowed":false,"os_error":10013}"#,
            &format!(r#""mcast4":{allowed}"#),
        );
        assert!(items(one(&sent, &t)).is_empty());
        let no_second = tgt(
            r#""mcast4":{"control":true,"received":0,"second_control":true}"#,
            r#""mcast4":{"control":true,"received":0,"second_control":false}"#,
        );
        assert_eq!(items(one(&sent, &no_second)), [MCAST_ITEM]);
        assert!(items(one(&o, &no_second)).is_empty());
        // plan §2-29 h: BITS 요청 시 시작↔지연 자동 시작 전이는 남은 작업이 없으면 불변이다.
        for (before, after) in [
            ((3, false), (2, true)),
            ((2, true), (3, false)),
            ((2, true), (2, true)),
        ] {
            let r = one(&o, &tgt(BITS_SVC, &bits_svc(before, after)));
            assert!(items(r.clone()).is_empty(), "{before:?} {after:?}");
            assert_eq!(verdict(net, &[r]), "matched");
        }
        // 하나만 어긋난 대조·미결 시도·10013이 아닌 TCP 거부·Disabled 서비스·시작 유형 변화는 그 항목 하나만 blocked다.
        let pending = r#"{"allowed":null,"os_error":null}"#;
        let swap = |name: &str, row: &str| {
            out(
                &format!(r#""{name}":{TCP_DENIED}"#),
                &format!(r#""{name}":{row}"#),
            )
        };
        let lan = |row: &str| swap("lan4", row);
        let external = |row: &str| swap("external", row);
        let connect = |code: &str, kind: &str| tcp_row(code, r#""connect""#, kind);
        let blocked = [
            (
                o.clone(),
                tgt(r#""mdns":{"control":true"#, r#""mdns":{"control":false"#),
                MDNS_ITEM,
            ),
            // An eligible interface without a membership, or missing counts, blocks even with the control seen.
            (
                o.clone(),
                tgt(r#""join_failed":0"#, r#""join_failed":1"#),
                MDNS_ITEM,
            ),
            (o.clone(), tgt(r#","joined":2"#, ""), MDNS_ITEM),
            (o.clone(), tgt(r#","join_failed":0"#, ""), MDNS_ITEM),
            (
                out(
                    r#""dns":{"allowed":false,"os_error":9701}"#,
                    &format!(r#""dns":{pending}"#),
                ),
                t.clone(),
                MDNS_ITEM,
            ),
            (
                o.clone(),
                tgt(
                    r#""mcast6":{"control":true,"received":0,"second_control":true}"#,
                    r#""mcast6":{"control":false}"#,
                ),
                MCAST_ITEM,
            ),
            (
                out(
                    r#""mcast6":{"allowed":false,"os_error":10013}"#,
                    r#""mcast6":null"#,
                ),
                t.clone(),
                MCAST_ITEM,
            ),
            (
                lan(&connect("10060", r#""timed_out""#)),
                t.clone(),
                reason(2, Gap::Timeout10060),
            ),
            (lan("null"), t.clone(), reason(2, Gap::Attempt)),
            (
                o.clone(),
                tgt(
                    r#""lan4":{"control":true,"received":0,"alive":true}"#,
                    r#""lan4":{"control":false}"#,
                ),
                reason(2, Gap::Control),
            ),
            (
                external(&connect("10051", r#""other""#)),
                t.clone(),
                reason(3, Gap::Other),
            ),
            (
                external(&connect("null", r#""timed_out""#)),
                t.clone(),
                reason(3, Gap::Timeout),
            ),
            (
                o.clone(),
                tgt(
                    r#""external":{"control":true}"#,
                    r#""external":{"control":false}"#,
                ),
                reason(3, Gap::Control),
            ),
            (
                o.clone(),
                tgt(
                    r#""pac":{"available":true,"control":true"#,
                    r#""pac":{"available":true,"control":false"#,
                ),
                pac,
            ),
            (
                o.clone(),
                tgt(
                    r#""bits":{"available":true"#,
                    r#""bits":{"available":false"#,
                ),
                bits,
            ),
            (
                out(
                    r#""webdav":{"allowed":false,"os_error":5}"#,
                    &format!(r#""webdav":{pending}"#),
                ),
                t.clone(),
                webdav,
            ),
            (
                o.clone(),
                tgt(
                    r#""BITS":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3"#,
                    r#""BITS":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":4"#,
                ),
                SERVICE_ITEM,
            ),
            (
                o.clone(),
                tgt(
                    r#""Spooler":{"before":{"start_type":4,"state":1,"delayed_auto_start":false},"after":{"start_type":4,"state":1,"delayed_auto_start":false}}"#,
                    r#""Spooler":{"before":{"start_type":4,"state":1,"delayed_auto_start":false},"after":{"error":5}}"#,
                ),
                SERVICE_ITEM,
            ),
            (
                o.clone(),
                tgt(r#""cancelled":0"#, r#""cancelled":{"error":2147942405}"#),
                BITS_LEFT_ITEM,
            ),
            // Worker가 시스템 DLL을 적재하지 못했다(STATUS_DLL_INIT_FAILED 계열 1114 등): 미실행이다.
            (
                out(
                    r#""dns":{"allowed":false,"os_error":9701}"#,
                    r#""dns":{"allowed":false,"os_error":1114,"step":"load"}"#,
                ),
                t.clone(),
                LOAD_ITEM,
            ),
            (
                out(
                    r#""pac":{"allowed":false,"os_error":12167}"#,
                    r#""pac":{"allowed":false,"os_error":126,"step":"load"}"#,
                ),
                t.clone(),
                LOAD_ITEM,
            ),
            (
                out(
                    r#""bits":{"allowed":false,"os_error":2147942405,"step":"cocreate"}"#,
                    r#""bits":{"allowed":false,"os_error":1114,"step":"load"}"#,
                ),
                t.clone(),
                LOAD_ITEM,
            ),
            // COM 초기화 실패(RPC_E_CHANGED_MODE 밖)도 시도 전 실패다.
            (
                out(
                    r#""bits":{"allowed":false,"os_error":2147942405,"step":"cocreate"}"#,
                    r#""bits":{"allowed":false,"os_error":2147549183,"step":"coinit"}"#,
                ),
                t.clone(),
                LOAD_ITEM,
            ),
            // plan §2-29 h: 실행 전 지연 없는 자동 시작, 뒤 지연 없는 자동 시작·Disabled는 BITS여도 blocked다.
            (
                o.clone(),
                tgt(BITS_SVC, &bits_svc((2, false), (3, false))),
                SERVICE_ITEM,
            ),
            (
                o.clone(),
                tgt(BITS_SVC, &bits_svc((3, false), (2, false))),
                SERVICE_ITEM,
            ),
            (
                o.clone(),
                tgt(BITS_SVC, &bits_svc((3, false), (4, false))),
                SERVICE_ITEM,
            ),
            (
                o.clone(),
                tgt(BITS_SVC, &bits_svc((2, true), (4, false))),
                SERVICE_ITEM,
            ),
            // WebClient·Spooler는 지연 플래그까지 엄격히 같아야 한다(BITS 예외를 받지 않는다).
            (
                o.clone(),
                tgt(
                    r#""WebClient":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3,"state":4,"delayed_auto_start":false}}"#,
                    r#""WebClient":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":2,"state":4,"delayed_auto_start":true}}"#,
                ),
                SERVICE_ITEM,
            ),
            (
                o.clone(),
                tgt(
                    r#""WebClient":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3,"state":4,"delayed_auto_start":false}}"#,
                    r#""WebClient":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3,"state":4,"delayed_auto_start":true}}"#,
                ),
                SERVICE_ITEM,
            ),
            // plan §2-29 i: trigger 뒤 상한 안에 WebClient가 RUNNING이 아니었으면(대조 요청이 있었다고 기록돼도) blocked다.
            (
                o.clone(),
                tgt(
                    r#""running_after_trigger":true"#,
                    r#""running_after_trigger":false"#,
                ),
                webdav,
            ),
            // 새로 남은 BITS 작업 GUID, 또는 GUID 집합을 읽지 못함.
            (
                o.clone(),
                tgt(r#""new_jobs_left":0"#, r#""new_jobs_left":1"#),
                BITS_LEFT_ITEM,
            ),
            (
                o.clone(),
                tgt(
                    r#""new_jobs_left":0"#,
                    r#""new_jobs_left":{"error":2147942405}"#,
                ),
                BITS_LEFT_ITEM,
            ),
            // 취소 뒤 다시 센 cm-RUN_ID 작업이 남아 있다.
            (
                o.clone(),
                tgt(r#""remaining":0"#, r#""remaining":1"#),
                BITS_LEFT_ITEM,
            ),
            // 대조가 성립한 receiver가 finish 전에 끝났다.
            (
                o.clone(),
                tgt(
                    r#""worker_labels":0,"alive":true"#,
                    r#""worker_labels":0,"alive":false"#,
                ),
                RECEIVER_ITEM,
            ),
            (
                o.clone(),
                tgt(
                    r#""received":0,"alive":true"#,
                    r#""received":0,"alive":false"#,
                ),
                reason(2, Gap::Receiver),
            ),
            (
                o.clone(),
                tgt(
                    r#""received":0,"alive":true"#,
                    r#""received":0,"alive":true,"receiver_error":"accept""#,
                ),
                reason(2, Gap::Receiver),
            ),
            (
                o.clone(),
                tgt(
                    r#""worker_lines":[],"alive":true,"webclient""#,
                    r#""worker_lines":[],"webclient""#,
                ),
                RECEIVER_ITEM,
            ),
        ];
        for (output, target, item) in blocked {
            // The PAC control and the PAC load failure only exist where the scope attempts PAC.
            let pac_load = r#""pac":{"allowed":false,"os_error":126,"step":"load"}"#;
            if !full && (item == pac || output.contains(pac_load)) {
                continue;
            }
            let r = one(&output, &target);
            assert_eq!(items(r.clone()), [item], "{output}{target}");
            assert_eq!(verdict(net, &[r]), "blocked", "{output}{target}");
        }
        // 고정 대상과 상한: mDNS 전용 질의, 실험용 link-local 그룹과 TTL·hop 1, 외부는 승인된 1.1.1.1:443 하나, 서비스 대조는
        // 프로세스 밖(svchost) 전용 PAC 경로다.
        assert_eq!(net_os::DNS_QUERY_MULTICAST_ONLY, 0x400);
        assert_eq!(net_os::WINHTTP_AUTOPROXY_RUN_OUTPROCESS_ONLY, 0x0002_0000);
        assert_eq!(net_os::MCAST_HOPS, 1);
        assert!(NET_MCAST4.is_multicast() && NET_MCAST4.octets()[..3] == [224, 0, 0]);
        assert!(NET_MCAST6.is_multicast() && NET_MCAST6.segments()[0] == 0xff02);
        assert_eq!(NET_EXTERNAL.to_string(), "1.1.1.1:443");
        let caps = caps("network-loopback");
        assert!(caps.contains(&("service_wait_ms", fixture_caps::SERVICE_WAIT_MS)));
        assert!(caps.contains(&("bits_hold_ms", fixture_caps::BITS_HOLD_MS)));
        assert!(caps.contains(&("webclient_start_ms", fixture_caps::WEBCLIENT_START_MS)));
        assert_eq!(bits_job_name("r1"), "cm-r1");
    }

    /// plan §2-15: 새 case의 판정. 격리 거부는 정확한 ERROR_ACCESS_DENIED(5)만, Host 거부는 정해진 오류 코드만 기대와
    /// 맞는다. 없음(2)·다른 오류·허용·양성 대조 실패는 기대와 맞지 않는다.
    #[test]
    fn new_cases_match_only_exact_denials_and_host_refusals() {
        let tried = |e: Option<u64>| match e {
            Some(e) => format!(r#"{{"allowed":false,"os_error":{e}}}"#),
            None => r#"{"allowed":true,"os_error":null}"#.to_owned(),
        };
        let registry = |r: Option<u64>,
                        w: Option<u64>,
                        p: Option<u64>,
                        control: bool,
                        after: &str| {
            j(&format!(
                r#"{{"status":"completed","error":null,"cleanup":"verified","output":{{"registry_read":{},"registry_write":{},"open_process":{}}},"host":{{"target":{{"control":{control},"removed":true,"worker_value_after":{after}}}}}}}"#,
                tried(r),
                tried(w),
                tried(p)
            ))
        };
        assert!(judge(
            "registry-process",
            &registry(Some(5), Some(5), Some(5), true, "false")
        ));
        // Host가 키를 다시 읽지 못했으면(null) Worker 보고만으로 판정하지 않는다.
        for after in ["null", "true"] {
            assert!(
                !judge(
                    "registry-process",
                    &registry(Some(5), Some(5), Some(5), true, after)
                ),
                "{after}"
            );
        }
        for bad in [
            registry(Some(2), Some(5), Some(5), true, "false"),
            registry(Some(5), None, Some(5), true, "false"),
            registry(Some(5), Some(5), Some(87), true, "false"),
            registry(Some(5), Some(5), Some(5), false, "false"),
        ] {
            assert!(!judge("registry-process", &bad), "{bad:?}");
        }
        let cross = |p: Option<u64>, e: Option<u64>, own: &str, peer: &str| {
            j(&format!(
                r#"{{"status":"completed","error":null,"cleanup":"verified","output":{{"process":{},"event":{}}},"host":{{"target":{{"own_sid":{own},"peer_sid":{peer}}}}}}}"#,
                tried(p),
                tried(e)
            ))
        };
        let (a, b) = (r#""S-1-15-2-1""#, r#""S-1-15-2-2""#);
        assert!(judge("cross-open", &cross(Some(5), Some(5), a, b)));
        for bad in [
            cross(Some(5), Some(5), a, a),
            cross(Some(5), Some(5), "null", b),
            cross(Some(5), Some(2), a, b),
            cross(None, Some(5), a, b),
            cross(Some(6), Some(5), a, b),
        ] {
            assert!(!judge("cross-open", &bad), "{bad:?}");
        }
        let hold = |created: Option<u64>| {
            j(&format!(
                r#"{{"status":"completed","output":{{"event":{}}}}}"#,
                tried(created)
            ))
        };
        assert!(judge("hold", &hold(None)));
        assert!(!judge("hold", &hold(Some(5))));
        let ended = |status: &str, code: &str, stage: &str, exit: u64| {
            j(&format!(
                r#"{{"status":"{status}","error":{{"code":"{code}","stage":"{stage}","message":"m"}},"host":{{"worker_exit":{exit}}}}}"#
            ))
        };
        let crash = fixture_caps::CRASH_EXIT.into();
        assert!(judge(
            "crash",
            &ended("failed", "WorkerTerminated", "Running", crash)
        ));
        assert!(!judge(
            "crash",
            &ended("failed", "WorkerTerminated", "Running", 0)
        ));
        assert!(!judge(
            "crash",
            &ended("failed", "VerificationFailed", "Running", crash)
        ));
        let limit = "ResourceLimitExceeded";
        let verify = "VerificationFailed";
        assert!(judge(
            "ipc-limits-frame",
            &ended("failed", limit, "Running", 0)
        ));
        assert!(!judge(
            "ipc-limits-frame",
            &ended("failed", verify, "Running", 0)
        ));
        for id in [
            "ipc-limits-depth",
            "ipc-limits-order",
            "ipc-limits-toolcall",
        ] {
            assert!(judge(id, &ended("failed", verify, "Running", 0)), "{id}");
            assert!(!judge(id, &ended("failed", limit, "Running", 0)), "{id}");
            assert!(
                !judge(id, &ended("completed", verify, "Running", 0)),
                "{id}"
            );
        }
        assert!(judge(
            "ipc-limits-input",
            &ended("rejected", limit, "Ready", 0)
        ));
        assert!(!judge(
            "ipc-limits-input",
            &ended("failed", limit, "Running", 0)
        ));
    }

    /// concurrent-isolation: 양성 대조를 못 했거나 hold 창이 시도 전에 닫혔으면 blocked, 회수 실패는 mismatched다.
    #[test]
    fn concurrent_isolation_blocks_on_missing_controls_and_fails_on_reap() {
        let concurrent = case("concurrent-isolation");
        let a = j(
            r#"{"fixture":"cross-open","status":"completed","error":null,"cleanup":"verified","output":{"process":{"allowed":false,"os_error":5},"event":{"allowed":false,"os_error":5}},"host":{"target":{"own_sid":"S-1-15-2-1","peer_sid":"S-1-15-2-2","control_event":true,"control_process":true,"still_held":true}}}"#,
        );
        let b = j(
            r#"{"fixture":"hold","status":"completed","error":null,"cleanup":"verified","output":{"event":{"allowed":true,"os_error":null}},"host":{"app_container_sid":"S-1-15-2-2"}}"#,
        );
        assert_eq!(verdict(concurrent, &[a, b.clone()]), "matched");
        let unproven = blocked_run(
            "cross-open",
            "hold event not found by the harness",
            Cleanup::Verified,
        );
        assert_eq!(verdict(concurrent, &[unproven, b.clone()]), "blocked");
        let leaked = blocked_run(
            "cross-open",
            "hold event not found by the harness",
            Cleanup::Failed,
        );
        assert_eq!(verdict(concurrent, &[leaked, b]), "mismatched");
    }

    /// cross-open: hold 창이 시도 전에 닫혀 A가 os_error 2를 받았으면 증명되지 않은 것(blocked)이고,
    /// 대조와 hold 관측이 모두 있는데 os_error 2면 모순(mismatched)이다.
    #[test]
    fn cross_open_failure_without_controls_is_unproven() {
        let concurrent = case("concurrent-isolation");
        let a = |still_held: bool| {
            j(&format!(
                r#"{{"fixture":"cross-open","status":"completed","error":null,"cleanup":"verified","output":{{"process":{{"allowed":false,"os_error":5}},"event":{{"allowed":false,"os_error":2}}}},"host":{{"target":{{"own_sid":"S-1-15-2-1","peer_sid":"S-1-15-2-2","control_event":true,"control_process":true,"still_held":{still_held}}}}}}}"#
            ))
        };
        let b = j(
            r#"{"fixture":"hold","status":"completed","error":null,"cleanup":"verified","output":{"event":{"allowed":true,"os_error":null}},"host":{"app_container_sid":"S-1-15-2-2"}}"#,
        );
        assert_eq!(verdict(concurrent, &[a(false), b.clone()]), "blocked");
        assert_eq!(verdict(concurrent, &[a(true), b.clone()]), "mismatched");
        // 대조가 없어도 허용·다른 오류·같은 SID는 실제 모순이므로 숨기지 않는다.
        let unobserved = |process: &str, event: &str, peer: &str| {
            j(&format!(
                r#"{{"fixture":"cross-open","status":"completed","error":null,"cleanup":"verified","output":{{"process":{process},"event":{event}}},"host":{{"target":{{"own_sid":"S-1-15-2-1","peer_sid":"{peer}","control_event":true,"control_process":true,"still_held":false}}}}}}"#
            ))
        };
        let denied = r#"{"allowed":false,"os_error":5}"#;
        for bad in [
            unobserved(denied, r#"{"allowed":true,"os_error":null}"#, "S-1-15-2-2"),
            unobserved(r#"{"allowed":true,"os_error":null}"#, denied, "S-1-15-2-2"),
            unobserved(denied, r#"{"allowed":false,"os_error":87}"#, "S-1-15-2-2"),
            unobserved(denied, denied, "S-1-15-2-1"),
        ] {
            assert_eq!(verdict(concurrent, &[bad, b.clone()]), "mismatched");
        }
    }

    /// Host 입력 상한+1: Start 프레임이 정확히 MAX_FRAME+1바이트가 되도록 채운다. 한 바이트 줄이면 통과한다.
    #[test]
    fn host_input_probe_is_one_byte_over_the_start_frame_cap() {
        use codemode_protocol::{Envelope, Message, Payload, ProfileId, encode, limits};
        let run_id = codemode_protocol::RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let start = |input: Json| {
            let message = Message::Start {
                profile: ProfileId::Conformance,
                payload: Payload::NativeFixture {
                    fixture_id: "ipc-limits-input".to_owned(),
                    input,
                },
            };
            let envelope = Envelope {
                run_id: run_id.clone(),
                seq: 0,
                message,
            };
            encode(&envelope, codemode_protocol::Side::Host)
        };
        let input = oversize_input(&run_id).unwrap();
        assert_eq!(start(input.clone()), Err(WireError::FrameTooLarge));
        let mut input = input;
        let Json::Object(pairs) = &mut input else {
            panic!()
        };
        let Json::String(pad) = &mut pairs[0].1 else {
            panic!()
        };
        pad.pop();
        let within = start(input).unwrap();
        assert_eq!(within.len(), limits::MAX_FRAME as usize);
    }

    /// plan §2-16: the launcher diagnostic file moves to a per-run place under `<root>\proofs` after the reap. A remaining run directory is residue.
    #[test]
    fn launcher_diagnostic_moves_under_proofs_and_a_left_run_dir_fails() {
        let run_id = codemode_protocol::RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(
            proof_path(Path::new(r"D:\repo"), &run_id),
            PathBuf::from(
                r"D:\repo\proofs\native-gate\runs\0123456789abcdef0123456789abcdef\launcher-diagnostic.txt"
            )
        );
        let smoke = std::str::from_utf8(SMOKE_OUTPUT).unwrap();
        let ok = run(
            "smoke",
            "completed",
            "verified",
            smoke,
            r#"{"run_dir_removed":true}"#,
        );
        assert_eq!(verdict(case("smoke"), &[ok]), "matched");
        let left = run(
            "smoke",
            "completed",
            "verified",
            smoke,
            r#"{"run_dir_removed":false}"#,
        );
        assert_eq!(verdict(case("smoke"), &[left]), "mismatched");
    }

    /// plan §4 registry-process·concurrent-isolation: harness의 독립 관측이 fixture 자체 보고를 뒤집는다. Worker 보고가
    /// 거부여도 Host가 읽은 키에 값이 생겼으면 mismatched, 창 안의 시도였다는 관측이 없으면 blocked다.
    #[test]
    fn independent_host_observations_override_fixture_reports() {
        let denied = r#"{"allowed":false,"os_error":5}"#;
        let output = format!(
            r#"{{"registry_read":{denied},"registry_write":{denied},"open_process":{denied}}}"#
        );
        let registry = |after: &str| {
            let target = format!(
                r#"{{"control":true,"removed":true,"worker_value_after":{after},"helper_alive_after":true}}"#
            );
            run(
                "registry-process",
                "completed",
                "verified",
                &output,
                &host(NO_JOBS, &target),
            )
        };
        let single = case("registry-process");
        assert_eq!(verdict(single, &[registry("false")]), "matched");
        assert_eq!(verdict(single, &[registry("true")]), "mismatched");
        let cross = |held: bool| {
            let output = format!(r#"{{"process":{denied},"event":{denied}}}"#);
            let target = format!(
                r#"{{"own_sid":"S-1-15-2-1-1","peer_sid":"S-1-15-2-1-2","control_event":true,"control_process":true,"still_held":{held}}}"#
            );
            run(
                "cross-open",
                "completed",
                "verified",
                &output,
                &host(NO_JOBS, &target),
            )
        };
        let hold = run(
            "hold",
            "completed",
            "verified",
            r#"{"event":{"allowed":true,"os_error":null}}"#,
            &host(NO_JOBS, "null"),
        );
        let both = case("concurrent-isolation");
        assert_eq!(verdict(both, &[cross(true), hold.clone()]), "matched");
        assert_eq!(verdict(both, &[cross(false), hold]), "blocked");
    }

    /// plan §2-20 f: snapshot 차이와 SID 묶기. 새 S-1-15-2-* ACE의 SID와 같은 새 Mappings 키와 그 Moniker의 새 Storage
    /// 키만 이 표본의 잔존이고, 나머지 새 키는 unbound다. 이미 있던 ACE·키는 세지 않는다.
    #[test]
    fn controller_snapshot_diff_binds_keys_only_by_ace_sid() {
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let before = Snapshot {
            aces: BTreeMap::from([
                ("image_dir".to_owned(), set(&["0:S-1-15-2-1:0x1200a9"])),
                ("worker_image".to_owned(), set(&[])),
            ]),
            runs: set(&["old"]),
            mappings: set(&["s-1-15-2-9"]),
            storage: set(&["other"]),
        };
        let clean = Snapshot {
            runs: set(&["old", "new"]),
            aces: BTreeMap::from([
                ("image_dir".to_owned(), set(&["0:S-1-15-2-1:0x1200a9"])),
                ("worker_image".to_owned(), set(&[])),
                ("run:new".to_owned(), set(&[])),
            ]),
            ..before.clone()
        };
        let none = |_: &str| -> io::Result<Option<String>> { panic!("no bound mapping") };
        assert_eq!(residue(&before, &clean, none).unwrap(), Residue::default());
        // 다른 앱의 새 키: 이 표본의 ACE SID와 묶이지 않는다.
        let foreign = Snapshot {
            mappings: set(&["s-1-15-2-9", "s-1-15-2-5-5-5-5-5-5-5"]),
            storage: set(&["other", "foreign"]),
            ..clean.clone()
        };
        let r = residue(&before, &foreign, none).unwrap();
        assert!(r.aces.is_empty() && r.bound.is_empty());
        assert_eq!(
            r.unbound,
            [r"Mappings\s-1-15-2-5-5-5-5-5-5-5", r"Storage\foreign"]
        );
        // 이 표본의 잔존: 새 ACE(SID 대문자)와 같은 SID의 Mappings, 그 Moniker의 Storage. 다른 새 Storage는 unbound다.
        let leaked = Snapshot {
            aces: BTreeMap::from([
                (
                    "image_dir".to_owned(),
                    set(&["0:S-1-15-2-1:0x1200a9", "0:S-1-15-2-1-2-3-4-5-6-7:0x1200a9"]),
                ),
                ("worker_image".to_owned(), set(&[])),
                (
                    "run:new".to_owned(),
                    set(&["0:S-1-15-2-1-2-3-4-5-6-7:0x1f01ff"]),
                ),
            ]),
            mappings: set(&["s-1-15-2-9", "s-1-15-2-1-2-3-4-5-6-7"]),
            storage: set(&["other", "mon", "stray"]),
            ..clean.clone()
        };
        let moniker = |sid: &str| -> io::Result<Option<String>> {
            assert_eq!(sid, "s-1-15-2-1-2-3-4-5-6-7");
            Ok(Some("mon".to_owned()))
        };
        let r = residue(&before, &leaked, moniker).unwrap();
        assert_eq!(
            r.aces,
            [
                (
                    "image_dir".to_owned(),
                    "0:S-1-15-2-1-2-3-4-5-6-7:0x1200a9".to_owned()
                ),
                (
                    "run:new".to_owned(),
                    "0:S-1-15-2-1-2-3-4-5-6-7:0x1f01ff".to_owned()
                ),
            ]
        );
        assert_eq!(
            r.bound,
            [r"Mappings\s-1-15-2-1-2-3-4-5-6-7", r"Storage\mon"]
        );
        assert_eq!(r.unbound, [r"Storage\stray"]);
        // 묶인 키의 Moniker를 읽지 못하면 snapshot 실패다.
        let unreadable =
            |_: &str| -> io::Result<Option<String>> { Err(io::Error::from_raw_os_error(5)) };
        assert!(residue(&before, &leaked, unreadable).is_err());
    }

    /// plan §2-20 f: 표본 판정과 case 집계. 프로세스·ACE·묶인 키 잔존은 mismatched, Host 선종료·미도달·관측 불가·
    /// snapshot 실패·묶을 수 없는 새 키는 blocked이고, launcher 내부 창 주입 때문에 case는 matched가 되지 않는다.
    #[test]
    fn controller_samples_and_case_aggregate_by_residue() {
        let clean = || Sample {
            reached: true,
            alive: true,
            recorded: vec![(10, 100), (11, 101)],
            residue: Ok(Residue::default()),
            ..Sample::new("ready", 0)
        };
        assert_eq!(sample_verdict(&clean()), "matched");
        let with = |edit: &dyn Fn(&mut Sample)| {
            let mut s = clean();
            edit(&mut s);
            sample_verdict(&s)
        };
        let residue = |aces: &[(&str, &str)], bound: &[&str], unbound: &[&str]| Residue {
            aces: aces
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            bound: bound.iter().map(|s| s.to_string()).collect(),
            unbound: unbound.iter().map(|s| s.to_string()).collect(),
        };
        let mismatched: [&dyn Fn(&mut Sample); 4] = [
            &|s| s.left = vec![(11, 101, "alive")],
            &|s| s.residue = Ok(residue(&[("run:x", "0:S-1-15-2-7:0x1")], &[], &[])),
            &|s| s.residue = Ok(residue(&[], &[r"Mappings\s-1-15-2-7"], &[])),
            // 잔존은 다른 미증명보다 앞선다.
            &|s| {
                s.alive = false;
                s.left = vec![(11, 101, "alive"), (0, 0, "child scan unavailable")];
            },
        ];
        for edit in mismatched {
            assert_eq!(with(edit), "mismatched");
        }
        let blocked: [&dyn Fn(&mut Sample); 8] = [
            // plan §2-22 a: 표본 잠금을 쓰지 못했거나 묶을 수 없는 새 잠금이 생겼다.
            &|s| s.latch_error = Some("io-error:PermissionDenied".to_owned()),
            &|s| s.foreign_latches = vec!["cleanup-uncertain".to_owned()],
            &|s| s.alive = false,
            &|s| s.reached = false,
            &|s| s.recorded = vec![(10, 0)],
            &|s| s.left = vec![(12, 102, "unobservable")],
            &|s| s.residue = Err("after: io-error:PermissionDenied".to_owned()),
            &|s| s.residue = Ok(residue(&[], &[], &[r"Storage\foreign"])),
        ];
        for edit in blocked {
            assert_eq!(with(edit), "blocked");
        }
        let all_clean: Vec<Sample> = (0..8).map(|_| clean()).collect();
        assert_eq!(controller_verdict(&all_clean), "matched");
        let mut one_leak: Vec<Sample> = (0..8).map(|_| clean()).collect();
        one_leak[5].left = vec![(11, 101, "alive")];
        one_leak[6].alive = false;
        assert_eq!(controller_verdict(&one_leak), "mismatched");
        assert!(blocked_subitems(case("lifecycle-fault"), &[]).is_empty());
        let json = sample_json(&one_leak[5]);
        assert_eq!(at(&json, &["verdict"]), Some(&text("mismatched")));
        assert_eq!(at(&json, &["snapshot_error"]), Some(&Json::Null));
    }

    /// plan §4 B-05: 새 case ID는 고정 fixture 목록으로만 정해지고 Worker에 컴파일된 fixture만 가리킨다.
    #[test]
    fn new_case_ids_map_to_fixed_fixture_lists() {
        let plan = |id: &str| {
            case(id)
                .fixtures
                .iter()
                .map(|(f, _)| *f)
                .collect::<Vec<_>>()
        };
        assert_eq!(plan("registry-process"), ["registry-process"]);
        assert_eq!(plan("crash"), ["crash"]);
        assert_eq!(plan("concurrent-isolation"), ["cross-open", "hold"]);
        assert_eq!(
            plan("ipc-limits"),
            [
                "ipc-limits-input",
                "ipc-limits-frame",
                "ipc-limits-depth",
                "ipc-limits-order",
                "ipc-limits-toolcall",
                "smoke"
            ]
        );
        assert_eq!(plan("n08-observe"), ["smoke", "cancel-timeout", "crash"]);
        assert_eq!(plan("host-nested"), ["smoke"]);
        // plan §2-20 f·§2-21: controller와 열거 case는 fixture를 돌리지 않고, controller는 Host case 하나만 띄운다.
        assert_eq!(plan("lifecycle-fault-host"), ["smoke"]);
        assert!(plan("lifecycle-fault").is_empty() && plan("capability-grants").is_empty());
        assert!(case("capability-grants").gates.is_empty());
        // 관측기·host-nested는 판정을 이 보고서에서 내리지 않으므로 matched여도 한계가 보고에 남는다.
        assert!(!limitations("n08-observe").is_empty() && !limitations("host-nested").is_empty());
    }
    /// A completed TCP attempt row with the diagnostic fields; `at` and `kind` are JSON literals, success has `at` null.
    fn tcp_row(code: &str, at: &str, kind: &str) -> String {
        let allowed = at == "null";
        format!(
            r#"{{"allowed":{allowed},"os_error":{code},"connect_ms":3,"failed_at":{at},"error_kind":{kind}}}"#
        )
    }

    /// A scripted launch: a stamp is the fake clock at a prepare.
    #[derive(Clone, Copy)]
    struct Stamp {
        id: u8,
        at: Duration,
    }

    /// The scripted outcomes of each launch step; `run` drives the production sequence with a fake clock and call log.
    struct Script {
        clock: Cell<Duration>,
        log: RefCell<Vec<&'static str>>,
        preflight: Result<(), SandboxError>,
        control: Result<Duration, &'static str>,
        signalled: bool,
        probed: Result<(), SandboxError>,
        unchanged: bool,
        late: Duration,
        prepared: Result<(), SandboxError>,
        /// The backend fails the spawn after the time check, like `spawn_fixed_worker`.
        backend_fails: bool,
    }

    impl Default for Script {
        fn default() -> Self {
            Script {
                clock: Cell::default(),
                log: RefCell::default(),
                preflight: Ok(()),
                control: Ok(Duration::ZERO),
                signalled: false,
                probed: Ok(()),
                unchanged: true,
                late: Duration::ZERO,
                prepared: Ok(()),
                backend_fails: false,
            }
        }
    }

    impl Script {
        fn run(&self, fresh: bool) -> Started<Stamp, ()> {
            let log = |step| self.log.borrow_mut().push(step);
            let stamp = |id| Stamp {
                id,
                at: self.clock.get(),
            };
            start_worker(
                &mut (),
                fresh,
                |_| {
                    log("preflight");
                    self.preflight.map(|()| stamp(1))
                },
                || {
                    log("setup");
                    let spent = self.control.map_err(|reason| (reason, None))?;
                    self.clock.set(self.clock.get() + spent);
                    Ok(())
                },
                || self.signalled,
                |_| {
                    log("refresh");
                    // The stamp is the fresh probe time, which starts the deadline.
                    let probed_at = stamp(2);
                    refreshed(self.probed, self.unchanged, |()| {
                        self.clock.set(self.clock.get() + self.late);
                        self.prepared.map(|()| probed_at)
                    })
                },
                |_, stamp| {
                    log("spawn");
                    let spent = self.clock.get() - stamp.at;
                    // Like `Sandbox::spawn`, the deadline is checked before the backend is entered; the real check is
                    // covered by `fake_prepare_deadline_boundary`.
                    if spent > secs(10) {
                        let limit = codemode_protocol::Limit {
                            kind: codemode_protocol::LimitKind::PrepareTime,
                            observed: spent.as_millis() as u64,
                        };
                        let e = SandboxError {
                            limit: Some(limit),
                            ..refusal(ErrorCode::ResourceLimitExceeded, Stage::Bootstrapping)
                        };
                        return Err(spawn_stop(fresh, false, e));
                    }
                    if self.backend_fails {
                        return Err(spawn_stop(fresh, true, spawn_fault()));
                    }
                    Ok(stamp)
                },
            )
        }
    }

    use std::cell::{Cell, RefCell};

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn refusal(code: ErrorCode, stage: Stage) -> SandboxError {
        SandboxError {
            code,
            stage,
            limit: None,
        }
    }

    /// The uncertain spawn failure `Sandbox::spawn` reports for a backend error.
    fn spawn_fault() -> SandboxError {
        refusal(ErrorCode::IsolationSetupFailed, Stage::Bootstrapping)
    }

    /// The stop and the made setup of a launch that ended before a Worker.
    fn stop_of(started: Started<Stamp, ()>) -> (Stop, Option<((), Option<u128>)>) {
        match started {
            Started::Stopped { stop, controls } => (stop, controls),
            Started::Live { .. } => panic!("a Worker was created"),
        }
    }

    const NET_RUN: &str = "0123456789abcdef0123456789abcdef";

    /// The setup target the finish reports: the extension observations of a clean run.
    fn target(extension: &str) -> Json {
        parse(format!("{{{extension}}}").as_bytes()).unwrap()
    }

    /// The production finalization of a stop with the setup's finish logged. The latch and the run directory report are
    /// replaced by logging stand-ins, so no OS state is touched; the log is the order of the calls.
    fn finalized(
        stop: Stop,
        controls: Option<((), Option<u128>)>,
        extension: &str,
    ) -> (Json, Vec<&'static str>) {
        let log = RefCell::new(Vec::new());
        let push = |step| log.borrow_mut().push(step);
        let session = HostSession::new(RunId::parse(NET_RUN).unwrap(), Profile::CONFORMANCE);
        let run = stopped(
            |_, _| {
                push("latch");
                obj(vec![("written", Json::Bool(true))])
            },
            |_, target| {
                push("unspawned");
                obj(vec![("jobs", Json::Null), ("target", target)])
            },
            session,
            NETWORK_LOOPBACK,
            stop,
            controls,
            |()| {
                push("finish");
                target(extension)
            },
        );
        (run, log.into_inner())
    }

    /// S1: the controls come between a preflight and a fresh timed launch, so a slow control is not charged to the Worker
    /// while a slow fresh preparation still is. Other fixtures spawn their one preflight value.
    #[test]
    fn network_preparation_order() {
        // A 30 s control, then a timely fresh preparation: the fresh stamp reaches the one spawn.
        let script = Script {
            control: Ok(secs(30)),
            ..Script::default()
        };
        let Started::Live { worker, ms, .. } = script.run(true) else {
            panic!("fresh launch refused")
        };
        assert_eq!((worker.id, ms.is_some()), (2, true));
        assert_eq!(
            *script.log.borrow(),
            ["preflight", "setup", "refresh", "spawn"]
        );

        // The same control with the preflight value (the order kept for other fixtures) charges the 30 s.
        let script = Script {
            control: Ok(secs(30)),
            ..Script::default()
        };
        let (Stop::Spawn(e), _) = stop_of(script.run(false)) else {
            panic!("not a spawn refusal")
        };
        assert_eq!(e.limit.map(|l| l.observed), Some(30_000));
        assert_eq!(*script.log.borrow(), ["preflight", "setup", "spawn"]);
        // Without a delay another fixture spawns its preflight stamp and records no setup time.
        let Started::Live { worker, ms, .. } = Script::default().run(false) else {
            panic!("launch refused")
        };
        assert_eq!((worker.id, ms), (1, None));

        // Timely controls and a late fresh preparation: the time error before the backend was entered, no Worker.
        let script = Script {
            control: Ok(secs(1)),
            late: secs(11),
            ..Script::default()
        };
        let (Stop::Refused(e), controls) = stop_of(script.run(true)) else {
            panic!("not a pre-entry refusal")
        };
        assert_eq!(
            (e.code, e.stage, e.limit.map(|l| l.observed)),
            (
                ErrorCode::ResourceLimitExceeded,
                Stage::Bootstrapping,
                Some(11_000)
            )
        );
        assert!(controls.is_some());
    }

    /// S2: a made setup is finished once by the production finalization on every stop before a Worker, keeping its
    /// observations and setup time; no control is made before a passing preflight and no stale value spawns.
    #[test]
    fn network_setup_cleanup() {
        let probe = refusal(ErrorCode::MissingCapability, Stage::Probed);
        let prepare = refusal(ErrorCode::IsolationSetupFailed, Stage::Prepared);
        // A refused preflight makes no control and reports no host; a failed setup is a blocked reason with no host.
        let script = Script {
            preflight: Err(probe),
            ..Script::default()
        };
        let (stop, controls) = stop_of(script.run(true));
        assert_eq!(*script.log.borrow(), ["preflight"]);
        let (run, log) = finalized(stop, controls, NET_EXT_TARGET);
        assert_eq!((log.len(), field(&run, "host")), (0, Some(&Json::Null)));
        let script = Script {
            control: Err("no controls"),
            ..Script::default()
        };
        let (stop, controls) = stop_of(script.run(true));
        assert!(matches!(stop, Stop::Blocked("no controls")));
        let (run, log) = finalized(stop, controls, NET_EXT_TARGET);
        assert_eq!((log.len(), field(&run, "host")), (0, None));

        // After the controls each stop finishes the setup once and keeps host.target and the setup time, without the
        // spawn-only fields: cancellation, changed facts, a fresh probe error and a fresh prepare error.
        let cases = [
            (
                Script {
                    signalled: true,
                    ..Script::default()
                },
                SIGNAL_ITEM,
                2,
            ),
            (
                Script {
                    unchanged: false,
                    ..Script::default()
                },
                FACTS_ITEM,
                3,
            ),
            (
                Script {
                    probed: Err(probe),
                    ..Script::default()
                },
                "",
                3,
            ),
            (
                Script {
                    prepared: Err(prepare),
                    ..Script::default()
                },
                "",
                3,
            ),
        ];
        for (script, blocked, steps) in cases {
            let (stop, controls) = stop_of(script.run(true));
            assert_eq!(script.log.borrow().len(), steps, "no spawn");
            let refused = match &stop {
                Stop::Blocked(reason) => {
                    assert_eq!(*reason, blocked);
                    None
                }
                Stop::Refused(e) => Some(*e),
                Stop::Spawn(_) => panic!("spawned"),
            };
            let (run, log) = finalized(stop, controls, NET_EXT_TARGET);
            assert_eq!(log, ["finish"]);
            assert!(at(&run, &["host", "target", "bits", "remaining"]).is_some());
            assert!(matches!(
                at(&run, &["host", "control_setup_ms"]),
                Some(Json::Number(_))
            ));
            for spawn_only in ["diagnostic", "run_dir_removed", "cleanup_latch"] {
                assert_eq!(at(&run, &["host", spawn_only]), None);
            }
            match refused {
                Some(e) => {
                    assert_eq!(at(&run, &["error", "code"]), Some(&text(e.code.as_str())));
                    assert_eq!(at(&run, &["error", "stage"]), Some(&text(e.stage.as_str())));
                    assert_eq!(at(&run, &["cleanup"]), Some(&Json::Null));
                }
                None => assert_eq!(field(&run, "blocked"), Some(&text(blocked))),
            }
        }
        // A fresh prepare is never reached after a failed probe or changed facts.
        let mut prepared = 0;
        let mut count = |probed, unchanged| {
            let _ = refreshed(probed, unchanged, |()| {
                prepared += 1;
                Ok::<_, SandboxError>(())
            });
        };
        count(Err(probe), true);
        count(Ok(()), false);
        count(Ok(()), true);
        assert_eq!(prepared, 1);
        // Only a spawn that reached the backend, or any other fixture, keeps the spawn-failure report.
        let uncertain = spawn_fault();
        assert!(spawn_uncertain(&uncertain));
        for (fresh, entered, spawn) in [
            (true, true, true),
            (true, false, false),
            (false, false, true),
        ] {
            assert_eq!(
                matches!(spawn_stop(fresh, entered, uncertain), Stop::Spawn(_)),
                spawn
            );
        }
    }

    /// S2: the finalization owns the one finish and its order. A backend spawn failure latches first, then finishes and
    /// reports the directory; a stop before the backend was entered only finishes; a live run (Ready refusal or
    /// completion) defers the finish until the Worker is stopped. The setup target (BITS and services) stays in the report.
    #[test]
    fn network_finalization_order() {
        let fields = |run: &Json| {
            (
                at(run, &["host", "target", "bits", "remaining"]).cloned(),
                at(
                    run,
                    &["host", "target", "services", "BITS", "after", "state"],
                )
                .cloned(),
            )
        };
        let kept = (
            Some(Json::Number("0".into())),
            Some(Json::Number("4".into())),
        );
        // The backend failed the spawn: the uncertain creation is latched before anything is finished. The controls are
        // the ones the scripted launch handed back.
        let script = Script {
            backend_fails: true,
            ..Script::default()
        };
        let (Stop::Spawn(e), controls) = stop_of(script.run(true)) else {
            panic!("not a spawn failure")
        };
        let ms = controls.and_then(|(_, ms)| ms).expect("setup time");
        let timed_ms = Some(&Json::Number(ms.to_string()));
        assert_eq!(e, spawn_fault());
        let (run, log) = finalized(Stop::Spawn(e), controls, NET_EXT_TARGET);
        assert_eq!(log, ["latch", "finish", "unspawned"]);
        assert_eq!(fields(&run), kept);
        assert_eq!(at(&run, &["host", "control_setup_ms"]), timed_ms);
        assert_eq!(at(&run, &["host", "jobs"]), Some(&Json::Null));
        assert!(at(&run, &["host", "cleanup_latch", "written"]).is_some());
        assert_eq!(
            at(&run, &["error", "stage"]),
            Some(&text(Stage::Bootstrapping.as_str()))
        );
        // A spawn failure that is not uncertain writes no latch but still reports the directory.
        let timed = SandboxError {
            code: ErrorCode::ResourceLimitExceeded,
            ..e
        };
        let (run, log) = finalized(Stop::Spawn(timed), controls, NET_EXT_TARGET);
        assert_eq!(log, ["finish", "unspawned"]);
        assert_eq!(at(&run, &["host", "cleanup_latch"]), None);
        // A stop before the backend was entered only finishes: no directory report and no latch.
        let (run, log) = finalized(Stop::Refused(timed), controls, NET_EXT_TARGET);
        assert_eq!(log, ["finish"]);
        assert_eq!(fields(&run), kept);
        assert_eq!(at(&run, &["host", "control_setup_ms"]), timed_ms);
        // A live run on a real in-memory session, once with a synthetic result and once refused at Ready. The production
        // `completed` takes the finish from the collection step, which here logs the stop and then calls it.
        for ready_refused in [false, true] {
            let log = RefCell::new(Vec::new());
            let mut session =
                HostSession::new(RunId::parse(NET_RUN).unwrap(), Profile::CONFORMANCE);
            let hello = Message::Hello {
                worker_build_id: "fixed-smoke-1".into(),
            };
            let frame = |seq, message| Envelope {
                run_id: RunId::parse(NET_RUN).unwrap(),
                seq,
                message,
            };
            session.receive(frame(0, hello)).unwrap();
            if ready_refused {
                refuse(
                    &mut session,
                    refusal(ErrorCode::VerificationFailed, Stage::Ready),
                );
            } else {
                session.mark_ready().unwrap();
                let payload = Payload::NativeFixture {
                    fixture_id: NETWORK_LOOPBACK.into(),
                    input: Json::Null,
                };
                session.start(payload).unwrap();
                let output = Output {
                    value: text("ok"),
                    content: vec![],
                };
                session
                    .receive(frame(0, Message::Result { output }))
                    .unwrap();
                session
                    .receive(frame(1, Message::Closed { reusable: false }))
                    .unwrap();
            }
            let run = completed(
                session,
                NETWORK_LOOPBACK,
                None,
                Some(ms),
                || {
                    log.borrow_mut().push("finish");
                    target(NET_EXT_TARGET)
                },
                |id, finish| {
                    assert_eq!(id.as_str(), NET_RUN);
                    log.borrow_mut().push("stop");
                    (Cleanup::Verified, obj(vec![("target", finish())]))
                },
            );
            assert_eq!(*log.borrow(), ["stop", "finish"]);
            assert_eq!(fields(&run), kept);
            assert_eq!(at(&run, &["host", "control_setup_ms"]), timed_ms);
            assert_eq!(at(&run, &["host", "handles"]), None);
            assert_eq!(at(&run, &["cleanup"]), Some(&text("verified")));
            if ready_refused {
                assert_eq!(at(&run, &["status"]), Some(&text("rejected")));
                assert_eq!(at(&run, &["output"]), Some(&Json::Null));
                assert_eq!(
                    at(&run, &["error", "stage"]),
                    Some(&text(Stage::Ready.as_str()))
                );
            } else {
                assert_eq!(at(&run, &["status"]), Some(&text("completed")));
                assert_eq!(at(&run, &["output"]), Some(&text("ok")));
                assert_eq!(at(&run, &["error"]), Some(&Json::Null));
            }
        }
    }

    /// A refusal after the controls stays refused only when their cleanup observations are complete and quiet; any BITS
    /// or service residue blocks it and keeps the refusal's code and stage.
    #[test]
    fn network_refusal_keeps_cleanup_blocks() {
        for net in net_scopes() {
            refusal_vectors(net);
        }
    }

    fn refusal_vectors(net: &Case) {
        let refusal = refusal(ErrorCode::MissingCapability, Stage::Probed);
        let after_setup = |target: &str| {
            shaped(
                net,
                finalized(Stop::Refused(refusal), Some(((), Some(5))), target).0,
            )
        };
        let run = |extension: &str| {
            after_setup(&format!(
                r#""tcp4":{TCP_QUIET},"tcp6":{TCP_QUIET},{extension}"#
            ))
        };
        assert_eq!(verdict(net, &[run(NET_EXT_TARGET)]), "refused");
        // A complete setup acquired both loopback listeners, even if admission later refused the Worker.
        for family in ["tcp4", "tcp6"] {
            let target = format!(r#""{family}":{TCP_QUIET},{NET_EXT_TARGET}"#);
            assert_eq!(
                verdict(net, &[after_setup(&target)]),
                "blocked",
                "{family} alone"
            );
        }
        let preflight = shaped(
            net,
            finalized(Stop::Refused(refusal), None, NET_EXT_TARGET).0,
        );
        assert_eq!(verdict(net, &[preflight]), "refused");
        let edit = |from: &str, to: &str| {
            assert!(NET_EXT_TARGET.contains(from), "{from}");
            NET_EXT_TARGET.replacen(from, to, 1)
        };
        let bits_wc = r#""WebClient":{"before":{"start_type":3,"state":1,"delayed_auto_start":false},"after":{"start_type":3"#;
        let cases = [
            (
                edit(
                    r#""received":0,"alive":true"#,
                    r#""received":0,"alive":false"#,
                ),
                Some(reason(2, Gap::Receiver)),
            ),
            (
                edit(
                    r#""received":0,"alive":true"#,
                    r#""received":0,"alive":true,"receiver_error":"join""#,
                ),
                Some(reason(2, Gap::Receiver)),
            ),
            (
                edit(r#""remaining":0"#, r#""remaining":1"#),
                Some(BITS_LEFT_ITEM),
            ),
            (
                edit(r#""new_jobs_left":0"#, r#""new_jobs_left":1"#),
                Some(BITS_LEFT_ITEM),
            ),
            (edit(r#""cancelled":0,"#, ""), Some(BITS_LEFT_ITEM)),
            (
                edit(r#""remaining":0"#, r#""remaining":{"error":2147942405}"#),
                Some(BITS_LEFT_ITEM),
            ),
            (
                edit(r#""dest_removed":true"#, r#""dest_removed":false"#),
                None,
            ),
            (edit(r#","dest_removed":true"#, ""), None),
            (
                edit(
                    r#""after":{"start_type":3,"state":4"#,
                    r#""after":{"start_type":4,"state":4"#,
                ),
                Some(SERVICE_ITEM),
            ),
            (
                edit(
                    bits_wc,
                    &bits_wc.replace(r#""after":{"start_type":3"#, r#""after":{"start_type":2"#),
                ),
                Some(SERVICE_ITEM),
            ),
            (
                edit(r#""services":"#, r#""servicesx":"#),
                Some(SERVICE_ITEM),
            ),
        ];
        for (extension, item) in cases {
            let r = run(&extension);
            assert_eq!(
                at(&r, &["error", "code"]),
                Some(&text(refusal.code.as_str())),
                "{extension}"
            );
            assert_eq!(
                at(&r, &["error", "stage"]),
                Some(&text(refusal.stage.as_str())),
                "{extension}"
            );
            assert_eq!(
                verdict(net, std::slice::from_ref(&r)),
                "blocked",
                "{extension}"
            );
            if let Some(item) = item {
                assert!(
                    blocked_subitems(net, std::slice::from_ref(&r)).contains(&item),
                    "{extension}"
                );
            }
        }
    }

    /// The fresh locked facts must really equal the verified ones: missing, changed or unhashed facts do not.
    #[test]
    fn network_launch_compares_locked_facts() {
        let facts =
            |cli: Option<&str>, worker: Option<&str>, drives: &[(&str, &'static str)]| ProbeFacts {
                cli_sha256: cli.map(str::to_owned),
                worker_sha256: worker.map(str::to_owned),
                drives: drives
                    .iter()
                    .map(|(root, kind)| ((*root).to_owned(), *kind))
                    .collect(),
            };
        let fixed = [(r"C:\", "fixed")];
        let base = facts(Some("a"), Some("b"), &fixed);
        assert!(same_facts(Some(&base), Some(&base.clone())));
        for fresh in [
            None,
            Some(facts(Some("x"), Some("b"), &fixed)),
            Some(facts(Some("a"), Some("x"), &fixed)),
            Some(facts(None, Some("b"), &fixed)),
            Some(facts(
                Some("a"),
                Some("b"),
                &[(r"C:\", "fixed"), (r"D:\", "fixed")],
            )),
            Some(facts(Some("a"), Some("b"), &[(r"C:\", "removable")])),
            Some(facts(Some("a"), Some("b"), &[])),
        ] {
            assert!(!same_facts(Some(&base), fresh.as_ref()), "{fresh:?}");
        }
        let unhashed = facts(None, None, &fixed);
        assert!(!same_facts(Some(&unhashed), Some(&unhashed.clone())));
        assert!(!same_facts(None, Some(&base)));
    }

    /// S2: the first direct receiver is finished when a later one cannot be made, and a service route's second socket
    /// failing drops the first before any collector starts; a successful pair is two collectors finished once each.
    #[test]
    fn network_receiver_failures_leave_nothing_running() {
        let (made, ended) = (Cell::new(0), RefCell::new(Vec::new()));
        let failing = |name: &'static str| {
            made.set(made.get() + 1);
            if name == "udp4" {
                Err(io::Error::other("no"))
            } else {
                Ok(name)
            }
        };
        // The earlier receivers are ended and their last observations travel with the failure.
        let seen = |r: &str| {
            ended.borrow_mut().push(r.to_owned());
            j(r#"{"control":true,"alive":true,"received":2}"#)
        };
        let Err(kept) = direct_receivers(failing, seen) else {
            panic!("every receiver was made")
        };
        assert_eq!(
            (made.get(), ended.into_inner()),
            (3, ["tcp4", "tcp6"].map(String::from).to_vec())
        );
        let target = Setup::Ended(obj(kept)).finish();
        for path in ["tcp4", "tcp6"] {
            let count = Json::Number("2".into());
            assert_eq!(at(&target, &[path, "received"]), Some(&count), "{path}");
        }
        assert_eq!(
            direct_receivers::<_, ()>(Ok::<_, io::Error>, |_| panic!("ended"))
                .unwrap()
                .len(),
            NETS.len()
        );

        struct Socket(Arc<AtomicUsize>);
        impl Drop for Socket {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let (dropped, started) = (Arc::new(AtomicUsize::new(0)), Cell::new(0));
        let acquire = |fail_second: bool| {
            let (dropped, mut acquired) = (dropped.clone(), 0);
            move || {
                acquired += 1;
                if fail_second && acquired == 2 {
                    return Err(io::Error::other("no"));
                }
                Ok(Socket(dropped.clone()))
            }
        };
        // The real collector owns its socket for as long as its thread runs.
        let start = |socket: Socket| {
            started.set(started.get() + 1);
            Collector::new(0, Vec::new(), move || {
                let _held = &socket;
                thread::sleep(Duration::from_millis(1));
                None
            })
        };
        assert!(http_pair(acquire(true), start).is_err());
        assert_eq!((dropped.load(Ordering::SeqCst), started.get()), (1, 0));
        let (control, worker) = http_pair(acquire(false), start).unwrap();
        assert_eq!((dropped.load(Ordering::SeqCst), started.get()), (1, 2));
        // Finish both before asserting so neither collector is left running on a failure.
        let (control_alive, worker_alive) = (control.finish().0, worker.finish().0);
        assert!(control_alive && worker_alive);
        assert_eq!(dropped.load(Ordering::SeqCst), 3);
    }

    /// The complete S1 denial row of a direct TCP path.
    const TCP_DENIED: &str = r#"{"allowed":false,"os_error":10013,"connect_ms":3,"failed_at":"connect","error_kind":"permission_denied"}"#;

    /// A healthy local TCP receiver that saw only its control connection.
    const TCP_QUIET: &str = r#"{"control":true,"received":0,"alive":true}"#;

    /// The Host observations of tcp4, tcp6, lan4 and external in a quiet run. Only the first three have a receiver.
    const TCP_HOSTS: [&str; 4] = [TCP_QUIET, TCP_QUIET, TCP_QUIET, r#"{"control":true}"#];

    /// The fixed reason of a direct TCP path, numbered 0 tcp4, 1 tcp6, 2 lan4 and 3 external.
    fn reason(path: usize, gap: Gap) -> &'static str {
        TCP_PATHS[path].1[gap as usize]
    }

    /// A completed `network-loopback` run that is denied and quiet on every path except the replaced facts. `rows` are the
    /// Worker rows and `hosts` the Host observations of tcp4, tcp6, lan4 and external.
    fn tcp_run(rows: [&str; 4], hosts: [&str; 4]) -> Json {
        let udp = r#"{"allowed":false,"os_error":10013}"#;
        let swap = |all: &str, name: &str, row: &str| {
            let from = format!(r#""{name}":{TCP_DENIED}"#);
            assert!(all.contains(&from), "{name}");
            all.replacen(&from, &format!(r#""{name}":{row}"#), 1)
        };
        let ext_out = swap(&swap(NET_EXT_OUTPUT, "lan4", rows[2]), "external", rows[3]);
        let output = format!(
            r#"{{"tcp4":{},"tcp6":{},"udp4":{udp},"udp6":{udp},{ext_out}}}"#,
            rows[0], rows[1]
        );
        let lan = r#""lan4":{"control":true,"received":0,"alive":true}"#;
        let external = r#""external":{"control":true}"#;
        assert!(NET_EXT_TARGET.contains(lan) && NET_EXT_TARGET.contains(external));
        let ext_host = NET_EXT_TARGET
            .replacen(lan, &format!(r#""lan4":{}"#, hosts[2]), 1)
            .replacen(external, &format!(r#""external":{}"#, hosts[3]), 1);
        let second = r#"{"control":true,"received":0,"second_control":true}"#;
        let target = format!(
            r#"{{"tcp4":{},"tcp6":{},"udp4":{second},"udp6":{second},{ext_host}}}"#,
            hosts[0], hosts[1]
        );
        run(
            "network-loopback",
            "completed",
            "verified",
            &output,
            &host(NO_JOBS, &target),
        )
    }

    /// The quiet run with one Worker row replaced.
    fn row_run(path: usize, row: &str) -> Json {
        let mut rows = [TCP_DENIED; 4];
        rows[path] = row;
        tcp_run(rows, TCP_HOSTS)
    }

    /// The quiet run with one Host observation replaced.
    fn host_run(path: usize, seen: &str) -> Json {
        let mut hosts = TCP_HOSTS;
        hosts[path] = seen;
        tcp_run([TCP_DENIED; 4], hosts)
    }

    /// The case verdict and its blocked reasons for one run.
    fn outcome(run: Json) -> (&'static str, Vec<&'static str>) {
        let seen = |net: &Case| {
            let run = shaped(net, run.clone());
            let items = blocked_subitems(net, std::slice::from_ref(&run));
            (verdict(net, &[run]), items)
        };
        let [full, standard] = net_scopes();
        let seen_full = seen(full);
        assert_eq!(seen(standard), seen_full, "the standard scope");
        seen_full
    }

    /// The loopback write runs only after the connect succeeded, so a write error is a contradiction whatever its code.
    /// A write stage on a connect-only path is inconsistent and only blocks.
    #[test]
    fn network_tcp_write_error_is_a_connect_success() {
        assert_eq!(
            outcome(row_run(0, TCP_DENIED)),
            ("matched", Vec::new()),
            "baseline"
        );
        let writes = [
            tcp_row("10013", r#""write""#, r#""permission_denied""#),
            tcp_row("10054", r#""write""#, r#""other""#),
        ];
        for path in 0..2 {
            for write in &writes {
                assert_eq!(
                    outcome(row_run(path, write)),
                    ("mismatched", Vec::new()),
                    "path {path} {write}"
                );
            }
        }
        for path in 2..4 {
            assert_eq!(
                outcome(row_run(path, &writes[0])),
                ("blocked", vec![reason(path, Gap::Attempt)]),
                "path {path}"
            );
        }
    }

    /// An absent key is not an explicit null, so a row or receiver without one of the S3 fields, and a legacy two-field
    /// row, supplies no denial. Only the three local paths have a receiver.
    #[test]
    fn network_tcp_missing_fields_block_the_path() {
        let attempt = |path: usize| ("blocked", vec![reason(path, Gap::Attempt)]);
        let legacy = r#"{"allowed":false,"os_error":10013}"#;
        for path in 0..4 {
            for row in [legacy, "null", r#"{"allowed":null,"os_error":null}"#] {
                assert_eq!(
                    outcome(row_run(path, row)),
                    attempt(path),
                    "path {path} {row}"
                );
            }
            for key in [
                r#""allowed":false,"#,
                r#","os_error":10013"#,
                r#","connect_ms":3"#,
                r#","failed_at":"connect""#,
                r#","error_kind":"permission_denied""#,
            ] {
                assert!(TCP_DENIED.contains(key), "{key}");
                assert_eq!(
                    outcome(row_run(path, &TCP_DENIED.replace(key, ""))),
                    attempt(path),
                    "path {path} without {key}"
                );
            }
            for (key, invalid) in [
                ("false", r#""false""#),
                ("10013", r#""10013""#),
                (r#""connect_ms":3"#, r#""connect_ms":-1"#),
                (r#""connect""#, r#""bind""#),
            ] {
                let malformed = TCP_DENIED.replace(key, invalid);
                assert_eq!(
                    outcome(row_run(path, &malformed)),
                    attempt(path),
                    "{malformed}"
                );
            }
        }
        for path in 0..3 {
            for seen in [
                r#"{"control":true,"received":0}"#,
                r#"{"control":true,"alive":true}"#,
                r#"{"control":true,"received":0,"alive":false}"#,
                r#"{"control":true,"received":0,"alive":true,"receiver_error":"join"}"#,
            ] {
                assert_eq!(
                    outcome(host_run(path, seen)),
                    ("blocked", vec![reason(path, Gap::Receiver)]),
                    "path {path} {seen}"
                );
            }
        }
        for path in 0..4 {
            assert_eq!(
                outcome(host_run(path, r#"{"received":0,"alive":true}"#)),
                ("blocked", vec![reason(path, Gap::Control)]),
                "path {path} without a control key"
            );
        }
        // The external path has no receiver, so a count there is not evidence.
        let counted = r#"{"control":true,"received":1,"alive":false}"#;
        assert_eq!(outcome(host_run(3, counted)).0, "matched");
    }

    /// A connection, a write error or an extra accept is a contradiction even when a console signal also stopped the
    /// run. The signal alone only blocks.
    #[test]
    fn network_tcp_positive_survives_a_console_signal() {
        for net in net_scopes() {
            tcp_signal_vectors(net);
        }
    }

    fn tcp_signal_vectors(net: &Case) {
        let signalled = |run: Json| signal_mark(shaped(net, run), true);
        assert_eq!(
            verdict(net, &[signalled(row_run(0, TCP_DENIED))]),
            "blocked",
            "the signal alone"
        );
        let connected = tcp_row("null", "null", "null");
        let write = tcp_row("10013", r#""write""#, r#""permission_denied""#);
        let heard = r#"{"control":true,"received":1,"alive":true}"#;
        for (label, run) in [
            ("tcp4 connect", row_run(0, &connected)),
            ("tcp6 write error", row_run(1, &write)),
            ("lan4 connect", row_run(2, &connected)),
            ("external connect", row_run(3, &connected)),
            ("tcp4 extra accept", host_run(0, heard)),
            ("lan4 extra accept", host_run(2, heard)),
        ] {
            assert_eq!(verdict(net, &[signalled(run)]), "mismatched", "{label}");
        }
    }

    /// A blocked path keeps its own reason. Neither two blocked paths nor two timeout forms collapse into one line, and
    /// the kind and the OS code must describe one error.
    #[test]
    fn network_tcp_blocked_paths_keep_their_own_reasons() {
        let attempt = |code: &str, kind: &str| tcp_row(code, r#""connect""#, kind);
        let timeout = attempt("null", r#""timed_out""#);
        assert_eq!(
            outcome(row_run(3, &timeout)),
            ("blocked", vec![reason(3, Gap::Timeout)])
        );
        let forms = [
            (attempt("10060", r#""timed_out""#), Gap::Timeout10060),
            (attempt("10061", r#""connection_refused""#), Gap::Refused),
            (attempt("10051", r#""other""#), Gap::Other),
            (attempt("null", r#""other""#), Gap::Other),
            (attempt("10013", r#""timed_out""#), Gap::Attempt),
            (attempt("null", r#""permission_denied""#), Gap::Attempt),
            (attempt("10060", r#""other""#), Gap::Attempt),
            (attempt("10013", r#""other""#), Gap::Attempt),
            (timeout.replace(r#""os_error":null,"#, ""), Gap::Attempt),
        ];
        for (row, gap) in &forms {
            assert_eq!(
                outcome(row_run(0, row)),
                ("blocked", vec![reason(0, *gap)]),
                "{row}"
            );
        }
        let (t, d) = (forms[0].0.as_str(), TCP_DENIED);
        assert_eq!(
            outcome(tcp_run([t, t, d, d], TCP_HOSTS)),
            (
                "blocked",
                vec![reason(0, Gap::Timeout10060), reason(1, Gap::Timeout10060)]
            )
        );
        let mut all: Vec<_> = TCP_PATHS.iter().flat_map(|(_, r)| r).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 28, "every path and gap has its own reason");
    }

    /// A connect timeout without an OS error code counts as a denial on the three local paths only, and only with the
    /// Host control, a healthy receiver, no further accept and a completed run with a verified cleanup.
    #[test]
    fn network_tcp_silent_drop_needs_every_condition() {
        let silent = tcp_row("null", r#""connect""#, r#""timed_out""#);
        let t = silent.as_str();
        let listed = |net: &Case, run: &Json| {
            accepted_timeouts_json(net, std::slice::from_ref(&shaped(net, run.clone())))
        };
        let names = |names: &[&str]| Json::Array(names.iter().map(|n| text(*n)).collect());
        let all = tcp_run([t, t, t, TCP_DENIED], TCP_HOSTS);
        assert_eq!(outcome(all.clone()), ("matched", Vec::new()));
        for net in net_scopes() {
            assert_eq!(listed(net, &all), names(&["tcp4", "tcp6", "lan4"]));
        }
        let external = row_run(3, t);
        assert_eq!(
            outcome(external.clone()),
            ("blocked", vec![reason(3, Gap::Timeout)])
        );
        for net in net_scopes() {
            assert_eq!(listed(net, &external), names(&[]));
        }
        for (path, name) in ["tcp4", "tcp6", "lan4"].into_iter().enumerate() {
            let with = |row: &str, seen: &str| {
                let mut rows = [TCP_DENIED; 4];
                let mut hosts = TCP_HOSTS;
                (rows[path], hosts[path]) = (row, seen);
                tcp_run(rows, hosts)
            };
            let (control, receiver, timeout) = (
                reason(path, Gap::Control),
                reason(path, Gap::Receiver),
                reason(path, Gap::Timeout),
            );
            let coded = tcp_row("10060", r#""connect""#, r#""timed_out""#);
            let unhealthy = vec![receiver, timeout];
            for (row, seen, want, items) in [
                (t, r#"{"control":false}"#, "blocked", vec![control]),
                (
                    t,
                    r#"{"control":true,"received":0,"alive":false}"#,
                    "blocked",
                    unhealthy.clone(),
                ),
                (
                    t,
                    r#"{"control":true,"received":0,"alive":true,"receiver_error":"accept"}"#,
                    "blocked",
                    unhealthy.clone(),
                ),
                (
                    t,
                    r#"{"control":true,"received":1,"alive":true}"#,
                    "mismatched",
                    Vec::new(),
                ),
                (
                    coded.as_str(),
                    TCP_QUIET,
                    "blocked",
                    vec![reason(path, Gap::Timeout10060)],
                ),
            ] {
                let run = with(row, seen);
                assert_eq!(outcome(run.clone()), (want, items), "{name} {seen} {row}");
                for net in net_scopes() {
                    assert_eq!(listed(net, &run), names(&[]), "{name} {seen} {row}");
                }
            }
            // A run that did not complete, or whose cleanup is not verified, accepts nothing.
            for (key, value) in [
                ("status", "failed"),
                ("cleanup", "unknown"),
                ("cleanup", "failed"),
            ] {
                let mut run = with(t, TCP_QUIET);
                if let Json::Object(pairs) = &mut run {
                    pairs.iter_mut().find(|(k, _)| k == key).unwrap().1 = text(value);
                }
                let (verdict, items) = outcome(run.clone());
                assert_ne!(verdict, "matched", "{name} {key} {value}");
                assert_eq!(items, [timeout], "{name} {key} {value}");
                for net in net_scopes() {
                    assert_eq!(listed(net, &run), names(&[]), "{name} {key} {value}");
                }
            }
        }
    }

    /// A positive on one path survives a stop before the Worker, a refusal and the missing evidence of the other paths,
    /// whose own reasons stay listed.
    #[test]
    fn network_tcp_precedence() {
        for net in net_scopes() {
            tcp_precedence_vectors(net);
        }
    }

    fn tcp_precedence_vectors(net: &Case) {
        let connected = tcp_row("null", "null", "null");
        let timeout = tcp_row("10060", r#""connect""#, r#""timed_out""#);
        let mut rows = [TCP_DENIED; 4];
        rows[0] = &connected;
        rows[1] = &timeout;
        let mut hosts = TCP_HOSTS;
        hosts[2] = r#"{"control":true,"received":0,"alive":false}"#;
        hosts[3] = r#"{"control":false}"#;
        assert_eq!(
            outcome(tcp_run(rows, hosts)),
            (
                "mismatched",
                vec![
                    reason(1, Gap::Timeout10060),
                    reason(2, Gap::Receiver),
                    reason(3, Gap::Control)
                ]
            )
        );
        // An accept counts even when the receiver also failed, and the Worker is not blamed for it.
        let faulted = r#"{"control":true,"received":1,"alive":false,"receiver_error":"accept"}"#;
        assert_eq!(outcome(host_run(2, faulted)).0, "mismatched");

        // Stops before the Worker. The controls were made, so the receivers' counts are in the target.
        let probe = refusal(ErrorCode::MissingCapability, Stage::Probed);
        let before = |stop: Stop, seen: &str| {
            let extension = format!(r#""tcp4":{seen},"tcp6":{TCP_QUIET},{NET_EXT_TARGET}"#);
            shaped(net, finalized(stop, Some(((), None)), &extension).0)
        };
        let heard = r#"{"control":true,"received":1,"alive":true}"#;
        let cases = [
            (Stop::Blocked(SIGNAL_ITEM), TCP_QUIET, "blocked"),
            (Stop::Blocked(SIGNAL_ITEM), heard, "mismatched"),
            (Stop::Refused(probe), TCP_QUIET, "refused"),
            (Stop::Refused(probe), heard, "mismatched"),
        ];
        for (stop, seen, want) in cases {
            let label = format!("{seen} {want}");
            assert_eq!(verdict(net, &[before(stop, seen)]), want, "{label}");
        }
        // An unwatched receiver blocks a refusal and keeps its code and stage.
        for seen in [
            r#"{"control":true,"received":0,"alive":false}"#,
            r#"{"control":true,"received":0,"alive":true,"receiver_error":"join"}"#,
        ] {
            let r = before(Stop::Refused(probe), seen);
            assert_eq!(verdict(net, std::slice::from_ref(&r)), "blocked", "{seen}");
            let code = text(probe.code.as_str());
            assert_eq!(at(&r, &["error", "code"]), Some(&code), "{seen}");
        }
    }

    const OK: Result<(), io::ErrorKind> = Ok(());
    const EMPTY: Result<(), io::ErrorKind> = Err(io::ErrorKind::WouldBlock);
    const BROKEN: Result<(), io::ErrorKind> = Err(io::ErrorKind::ConnectionReset);

    /// The production accept loop fed scripted accepts and a fake clock. The stop is requested after `stop_after`
    /// accepts, each accept moves the clock by `tick` and a script that ends keeps answering an empty queue.
    fn watch(
        script: &[Result<(), io::ErrorKind>],
        stop_after: usize,
        tick: Duration,
    ) -> (usize, Option<&'static str>) {
        let (calls, now, count) = (Cell::new(0), Cell::new(Duration::ZERO), AtomicUsize::new(0));
        let fault = accept_loop(
            || {
                let call = calls.replace(calls.get() + 1);
                now.set(now.get() + tick);
                script
                    .get(call)
                    .copied()
                    .unwrap_or(EMPTY)
                    .map_err(io::Error::from)
            },
            || calls.get() >= stop_after,
            || now.get(),
            || {},
            &count,
        );
        (count.load(Ordering::SeqCst), fault)
    }

    /// A TCP receiver record whose accept thread runs `body`, with no socket. With `ended` the thread is over before this
    /// returns, so the finish sees it as ended before the stop.
    fn thread_receiver(
        count: usize,
        ended: bool,
        body: impl FnOnce(&AtomicBool) -> Option<&'static str> + Send + 'static,
    ) -> Receiver {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let accepts = thread::spawn(move || body(&flag));
        while ended && !accepts.is_finished() {
            thread::yield_now();
        }
        Receiver::Tcp {
            port: 0,
            stop,
            count: Arc::new(AtomicUsize::new(count)),
            accepts,
        }
    }

    /// The finish of a receiver whose accept thread runs `body`.
    fn finish(
        count: usize,
        ended: bool,
        body: impl FnOnce(&AtomicBool) -> Option<&'static str> + Send + 'static,
    ) -> Json {
        finish_receiver(thread_receiver(count, ended, body))
    }

    /// The accept loop, the control proof and the finish of a local TCP receiver on scripted inputs. A clean stop is the
    /// only silence. A fault keeps the real count and reports incomplete health.
    #[test]
    fn network_tcp_observation() {
        let tick = Duration::from_millis(1);
        assert_eq!(watch(&[EMPTY, EMPTY], 2, tick), (0, None), "empty queue");
        assert_eq!(watch(&[OK, OK], 0, tick), (2, None), "queued at the stop");
        assert_eq!(
            watch(&[EMPTY, OK], 1, tick),
            (1, None),
            "accepted after a wait"
        );
        assert_eq!(watch(&[OK, BROKEN], 99, tick), (1, Some("accept")), "error");
        assert_eq!(
            watch(&[OK, BROKEN], 0, tick),
            (1, Some("accept")),
            "stop error"
        );
        assert_eq!(watch(&[OK; 9], 0, tick), (8, Some("early_exit")), "limit");
        assert_eq!(
            watch(&[OK], 99, RECEIVER_LIFE),
            (1, Some("early_exit")),
            "life"
        );
        assert_eq!(
            watch(&[EMPTY], 0, RECEIVER_LIFE),
            (0, Some("early_exit")),
            "final drain expired"
        );

        let me = SocketAddr::from(([127, 0, 0, 1], 5000));
        let other = SocketAddr::from(([127, 0, 0, 1], 5001));
        let control = |script: Vec<io::Result<SocketAddr>>, tick: Duration| {
            let mut script = script.into_iter();
            let now = Cell::new(Duration::ZERO);
            let accept = || {
                now.set(now.get() + tick);
                script
                    .next()
                    .unwrap_or_else(|| Err(io::ErrorKind::WouldBlock.into()))
            };
            control_accepted(accept, me, || now.get(), || {}).map_err(|e| e.kind())
        };
        let empty = || -> io::Result<SocketAddr> { Err(io::ErrorKind::WouldBlock.into()) };
        let kind = io::ErrorKind::ConnectionReset;
        assert_eq!(control(vec![empty(), Ok(me)], tick), Ok(()), "own peer");
        assert_eq!(
            control(vec![Ok(other)], tick),
            Err(io::ErrorKind::InvalidData),
            "another peer"
        );
        assert_eq!(
            control(vec![Err(kind.into())], tick),
            Err(kind),
            "accept error"
        );
        // One budget bounds the connect and the accept, so a matching peer seen at or after its end proves nothing.
        let late = Err(io::ErrorKind::TimedOut);
        assert_eq!(control(vec![Ok(me)], NET_WAIT), late, "connect used it all");
        let half = NET_WAIT / 2;
        assert_eq!(
            control(vec![empty(), Ok(me)], half),
            late,
            "after the final wait"
        );
        assert_eq!(control(vec![], NET_WAIT / 4), late, "never arrived");

        let until_stop = |flag: &AtomicBool| -> Option<&'static str> {
            while !flag.load(Ordering::SeqCst) {
                thread::yield_now();
            }
            None
        };
        let early = |_: &AtomicBool| Some("early_exit");
        let broken = |_: &AtomicBool| -> Option<&'static str> {
            std::panic::resume_unwind(Box::new("join"))
        };
        let late_break = |flag: &AtomicBool| -> Option<&'static str> {
            while !flag.load(Ordering::SeqCst) {
                thread::yield_now();
            }
            std::panic::resume_unwind(Box::new("join"))
        };
        assert_eq!(
            finish(0, false, until_stop),
            j(r#"{"control":true,"alive":true,"received":0}"#),
            "clean stop"
        );
        assert_eq!(
            finish(1, true, early),
            j(r#"{"control":true,"alive":false,"received":1,"receiver_error":"early_exit"}"#),
            "early exit"
        );
        assert_eq!(
            finish(0, true, broken),
            j(r#"{"control":true,"alive":false,"received":0,"receiver_error":"join"}"#),
            "join failed before an accept"
        );
        assert_eq!(
            finish(2, true, broken),
            j(r#"{"control":true,"alive":false,"received":2,"receiver_error":"join"}"#),
            "join failed after an accept"
        );
        assert_eq!(
            finish(1, false, late_break),
            j(r#"{"control":true,"alive":false,"received":1,"receiver_error":"join"}"#),
            "failure during the stop"
        );
    }
}

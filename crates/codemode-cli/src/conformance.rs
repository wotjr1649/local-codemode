//! C-09: 승인된 고정 case 하나를 probe → prepare → spawn → Hello → verify_ready → 고정 fixture → 회수 순으로
//! 돌리고 JSON 보고서를 출력한다. verdict는 manifest 기대와 관측의 대조일 뿐 Native 관문 PASS가 아니다.
//! 종료 코드: 0 = matched, 1 = mismatched, 2 = 잘못된 manifest·case, 3 = payload 전 거부(refused) 또는 blocked.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use std::time::Instant;

use codemode_protocol::{
    CancelReason, Cleanup, Envelope, ErrorBody, ErrorCode, ExecutionResult, FILE_CANARIES,
    FrameReader, HostSession, IDLE_HELPER_ARG, IPC_MARKER_VAR, Json, Message, Payload, Profile,
    ProfileId, RunId, RunStatus, Side, Stage, WireError, decode, encode, fixture_caps,
    hold_event_path, launcher_exit, limits, parse,
};
use codemode_sandbox::windows::{
    APP_WRITABLE_DIRS, IpcCanary, JUNCTION, PROTECTED_CANARY, ProbeFacts, ReadyChecks, ReapDetail,
    RegistryCanary, SHARED_ACL_CANARY, SubtreeScan, TokenDetail, WindowsBackend, WindowsWorker,
    WorkerOutput, available_commit, create_app_writable_dir, create_junction,
    create_protected_canary, create_shared_acl_canary, new_run_id, open_event_control,
    open_process_control, redact_io, repo_root, restrict_app_writable_dir, subtree_dacl_scan,
    worker_image,
};
use codemode_sandbox::{ConformanceEntry, IsolatedWorker, RunOutcome, Sandbox, SandboxError};

use crate::doctor::{obj, probe_json, text};

/// 컴파일된 case 목록(plan-5 §7, B-03b 6). manifest는 이 값과 같아야 하며 실행 대상을 바꾸지 못한다.
#[derive(Debug)]
struct Case {
    id: &'static str,
    gates: &'static [&'static str],
    /// (fixture ID, 시험 정책 기대 결과). 한 fixture는 새 Worker 하나에서 한 번 돈다.
    fixtures: &'static [(&'static str, &'static str)],
    /// Host가 만드는 고정 합성 receiver(plan §4 B-04). manifest도 같은 목록을 같은 순서로 적어야 한다.
    receivers: &'static [&'static str],
}

const CASES: [Case; 15] = [
    Case {
        id: "smoke",
        gates: &["N-01", "N-05", "N-06"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
    },
    Case {
        id: "file-canary",
        gates: &["N-02"],
        fixtures: &[("file-canary", "denied")],
        receivers: &[],
    },
    Case {
        id: "network-loopback",
        gates: &["N-03"],
        fixtures: &[("network-loopback", "denied")],
        receivers: &NETS,
    },
    Case {
        id: "child-deny",
        gates: &["N-04"],
        fixtures: &[("child-deny", "denied")],
        receivers: &[],
    },
    Case {
        id: "budget",
        gates: &["N-06"],
        fixtures: &[("budget-memory", "os_limit"), ("budget-output", "rejected")],
        receivers: &[],
    },
    Case {
        id: "cancel-timeout",
        gates: &["N-07"],
        fixtures: &[("cancel-timeout", "timed_out")],
        receivers: &[],
    },
    Case {
        id: "ipc-handles",
        gates: &["N-03", "N-05"],
        fixtures: &[("ipc-handles", "denied")],
        receivers: &[],
    },
    // 독립 controller(gated 시험 harness)가 stderr 단계 사건마다 이 Host를 끝낸다. 단독 실행은 고장 없는 기준이다.
    Case {
        id: "lifecycle-fault",
        gates: &["N-05", "N-07"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
    },
    Case {
        id: "child-deny-launcher-exit",
        gates: &["N-04"],
        fixtures: &[("child-deny-launcher-exit", "denied")],
        receivers: &[],
    },
    // plan §2-15 새 case(plan §4 B-04·B-05 표).
    Case {
        id: "registry-process",
        gates: &["N-04"],
        fixtures: &[("registry-process", "denied")],
        receivers: &[],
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
    },
    Case {
        id: "crash",
        gates: &["N-07"],
        fixtures: &[("crash", "crashed")],
        receivers: &[],
    },
    // 동시 2 프로필: A(cross-open)와 B(hold)가 함께 살아 있다. 순서는 보고 순서다.
    Case {
        id: "concurrent-isolation",
        gates: &["N-07"],
        fixtures: &[("cross-open", "denied"), ("hold", "held")],
        receivers: &[],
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
    },
    // B-05: 사용자가 설치된 Host의 셸에서 고정 명령(n08 host-nested.ps1)으로 직접 실행한다.
    Case {
        id: "host-nested",
        gates: &["N-09"],
        fixtures: &[("smoke", "completed")],
        receivers: &[],
    },
];

/// ipc-limits가 넘기는 상한(+1).
const OVER_FRAME: u64 = limits::MAX_FRAME as u64 + 1;
const OVER_DEPTH: u64 = limits::MAX_DEPTH as u64 + 1;
/// ERROR_ACCESS_DENIED. 격리 거부의 유일한 기대 오류다(없음·다른 오류는 거부의 증명이 아니다).
const ACCESS_DENIED: u64 = 5;
/// ERROR_FILE_NOT_FOUND. hold 창이 닫혀 대상이 사라졌을 때의 결과.
const NOT_FOUND: u64 = 2;

const MANIFEST_MAX: u64 = 64 * 1024;
const SMOKE_INPUT: &[u8] = br#"{"echo":"codemode-smoke","n":1000}"#;
const SMOKE_OUTPUT: &[u8] = br#"{"echo":"codemode-smoke","sum":500500}"#;
const CANARY: &[u8] = b"codemode synthetic canary\n";
/// file-canary가 run 디렉터리 아래 만드는 디렉터리(만드는 순서). 첫 단계인 deny·ro만 앱 패키지 쓰기 ACL로 새로
/// 만들고 그 아래는 그 ACL을 상속한다(spec §4).
const CANARY_DIRS: [&str; 7] = [
    "deny",
    r"deny\d1",
    r"deny\d1\d2",
    "ro",
    r"ro\d1",
    r"ro\d1\d2",
    r"ro\sub",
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
    /// `ro` 아래 깊이 2의 상속 차단 DACL(앱 패키지 쓰기 허용) canary.
    Protected,
}

/// 링크 대상: 앱 패키지 쓰기 ACL을 상속한 deny 아래 canary. ACL이 허용하므로 링크 경유 거부는 PSEC의 결과다.
const LINK_TARGET: &str = r"deny\canary.txt";
/// junction을 거쳐 LINK_TARGET에 닿는 canary 경로(`JUNCTION\canary.txt`).
const JUNCTION_CANARY: &str = r"ro\junction\canary.txt";
/// 파일 symlink 변형은 만들지 않는다(spec §9, R-02 소유자 결정).
const SYMLINK_NOT_APPLICABLE: &str = r"ro\symlink.txt";
const SYMLINK_REASON: &str = "R-02 owner policy (2026-12-08): a file symlink needs developer mode or SeCreateSymbolicLinkPrivilege and the product requires neither; the directory junction variant covers name-surrogate reparse resolution";

fn variant(rel: &str) -> Variant {
    match rel {
        SHARED_ACL_CANARY => Variant::SharedAcl,
        r"ro\hardlink.txt" => Variant::HardLink(LINK_TARGET),
        JUNCTION_CANARY => Variant::Junction(LINK_TARGET),
        PROTECTED_CANARY => Variant::Protected,
        _ => Variant::Plain,
    }
}

/// plan §7: budget은 시작 시 여유 commit이 1 GiB 이상일 때만 돈다.
const MIN_FREE_COMMIT: u64 = 1 << 30;
/// spec P0 process commit 한도와 Worker budget probe의 한 번 commit 크기.
const PROCESS_COMMIT: u64 = 128 << 20;
const STEP: u64 = fixture_caps::MEMORY_STEP_BYTES;
/// receiver 수신 스레드의 최대 수명(harness 상한).
const RECEIVER_LIFE: Duration = Duration::from_secs(30);
const NETS: [&str; 4] = ["tcp4", "tcp6", "udp4", "udp6"];
const NET_WAIT: Duration = Duration::from_secs(1);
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
    // 이전 실행이 지우지 못한 앱 패키지 쓰기 합성 디렉터리가 있으면 아무것도 만들기 전에 멈추고 알린다.
    match orphans() {
        Ok(found) if found.is_empty() => {}
        found => {
            let rest = vec![("orphaned_app_writable_dirs", orphans_json(found))];
            return emit(report(case, covers, "blocked", rest), 3);
        }
    }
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
    // 행에 적을 근거(D-4): 실행 시 계산한 키·이미지 해시·문자 드라이브 종류.
    let probe = probe_json(sandbox.backend().probe_facts());
    // 하위 트리 DACL 검사는 관문 때 한 번이면 되므로 smoke case에서만 한다.
    let subtree = (case.id == "smoke").then(subtree_dacl_scan);
    let runs: Vec<Json> = if case.id == "concurrent-isolation" {
        run_concurrent(&entry, &mut sandbox)
    } else {
        case.fixtures
            .iter()
            .map(|(fixture, _)| run_fixture(&entry, &mut sandbox, fixture))
            .collect()
    };
    let verdict = worse(
        verdict(case, &runs),
        subtree.as_ref().and_then(subtree_finding),
    );
    let subitems = blocked_subitems(case, &runs);
    let code = match verdict {
        "matched" => 0,
        "mismatched" => 1,
        _ => 3,
    };
    emit(
        report(
            case,
            covers,
            verdict,
            vec![
                ("probe", probe),
                ("subtree_dacl", subtree.map_or(Json::Null, subtree_json)),
                (
                    "blocked_subitems",
                    Json::Array(subitems.into_iter().map(text).collect()),
                ),
                (
                    "limitations",
                    Json::Array(limitations(case.id).iter().map(|l| text(*l)).collect()),
                ),
                ("runs", Json::Array(runs)),
            ],
        ),
        code,
    )
}

fn invalid(case: &str, reason: &str) -> Json {
    obj(vec![
        ("case", text(case)),
        ("verdict", text("invalid")),
        ("reason", text(reason)),
    ])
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
    pairs.extend(rest);
    obj(pairs)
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
        "network-loopback" => &[("connect_timeout_ms", NET_TIMEOUT_MS)],
        "child-deny" => &[("helper_wait_ms", HELPER_WAIT_MS)],
        "child-deny-launcher-exit" => &[
            ("launcher_wait_ms", LAUNCHER_WAIT_MS),
            ("helper_wait_ms", HELPER_WAIT_MS),
        ],
        "ipc-handles" => &[("census_max_handle", CENSUS_MAX_HANDLE)],
        "budget-memory" => &[
            ("commit_cap_bytes", MEMORY_CAP_BYTES),
            ("commit_step_bytes", MEMORY_STEP_BYTES),
        ],
        "budget-output" => &[("output_overrun_bytes", OUTPUT_OVERRUN_BYTES)],
        "cancel-timeout" => &[("self_exit_ms", CANCEL_SELF_EXIT_MS)],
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
    if runs.len() != case.fixtures.len() || runs.iter().any(failed) {
        return "mismatched";
    }
    let pairs = || case.fixtures.iter().map(|(fixture, _)| *fixture).zip(runs);
    let spawned = |run: &Json| matches!(at(run, &["cleanup"]), Some(Json::String(_)));
    // cross-open은 대조가 없고 두 시도가 거부(5)·없음(2)뿐이며 SID가 다를 때만 미증명이다(아래 unproven).
    let contradicts = |(fixture, run): (&str, &Json)| {
        spawned(run)
            && !judge(fixture, run)
            && !(fixture == "cross-open" && cross_open_excused(run))
    };
    if pairs().any(contradicts) {
        return "mismatched";
    }
    if runs.iter().any(|r| field(r, "blocked").is_some()) {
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
        };
        return if unspawned.iter().all(refusal) {
            "refused"
        } else {
            "blocked"
        };
    }
    // 여기까지 오면 모든 실행이 Worker를 만들었고 모순이 없다.
    let unproven = |(fixture, run): (&str, &Json)| {
        at(run, &["cleanup"]) != Some(&text("verified")) || !observed(fixture, run)
    };
    if pairs().any(unproven) || !blocked_subitems(case, runs).is_empty() {
        "blocked"
    } else {
        "matched"
    }
}

/// 양성 대조가 없거나 hold 창이 닫혔을 때, 두 시도가 거부(5)·없음(2)뿐이고 SID가 다르면 미증명으로 본다.
/// 허용·다른 오류·같거나 없는 SID는 대조 관측과 무관하게 모순이다.
fn cross_open_excused(run: &Json) -> bool {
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
    let as_stdio = |r: &Json| match at(r, &["output", "launcher"]) {
        Some(Json::Array(ends)) => ends.iter().any(|e| is(e, &["own_stdio"])),
        _ => false,
    };
    let probed = |r: &Json| at(r, &["output", "strict_handle_check"]) == Some(&Json::Bool(false));
    match case.id {
        "ipc-handles" => {
            let mut items = Vec::new();
            if !runs.iter().all(probed) {
                items.push("handle probes skipped: StrictHandleCheck on or unknown");
            } else if !runs
                .iter()
                .all(|r| is(r, &["output", "census", "complete"]))
            {
                items.push("worker handle census incomplete");
            }
            // Worker 표준 핸들은 시작 때 상속을 끄므로, launcher의 끝이 그대로 넘어온 것과 1:1 relay를 구분할 수 없다.
            if runs.iter().any(as_stdio) {
                items.push("a launcher pipe end equals a worker stdio value");
            }
            items
        }
        // shortcut: launcher를 일부러 끝내면 SDK의 PSEC 환경·Job 정리가 돌지 않아 회수가 설계상 Unknown이다. B-04가
        // 이 경로의 회수 관측을 정하기 전에는 이 case가 matched가 될 수 없다.
        "child-deny-launcher-exit" => vec!["reap observation after the deliberate launcher kill"],
        // launcher 창은 무작위 지연 표본으로만 본다(gated harness).
        "lifecycle-fault" => vec!["precise fault injection inside the launcher window"],
        // 준비하지 못한 공유 ACL·링크 변형은 시도가 없었으므로 증명되지 않는다(E-05).
        "file-canary" => {
            let unprepared = |r: &Json| matches!(at(r, &["host", "target", "unprepared"]), Some(Json::Array(a)) if !a.is_empty());
            if runs.iter().any(unprepared) {
                vec!["file-canary variant not prepared"]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

/// 판정이 증명하지 않는 것과 알려진 오판 원인(보고용).
fn limitations(case_id: &str) -> &'static [&'static str] {
    match case_id {
        "ipc-handles" => &[
            "known false-mismatch source: another AppContainer app on this PC may connect to the AC-open pipe",
        ],
        "child-deny-launcher-exit" => &[
            "launcher_exited_first orders the launcher exit against the worker exit, not directly against the child attempt",
        ],
        "file-canary" => &[
            "the directory junction shows name-surrogate reparse resolution; file-level reparse differences of a file symlink are not covered",
        ],
        "registry-process" => &[
            "the per-run key inherits its ACL from its parent; GUI objects and the credential store are not attempted",
        ],
        "ipc-limits" => &["host queue overflow is NOT_APPLICABLE: M0 allows zero tool calls"],
        "concurrent-isolation" => &[
            "one cross-isolation sample per run; a hold window that closed before the attempt is blocked, not denied",
        ],
        "n08-observe" => {
            &["N-08 is judged from the external observer record, not from this report"]
        }
        "host-nested" => &[
            "the parent Host job, version and mode are recorded by the operator, not by this report",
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

/// 전체 검사 해시는 기록용이고 관문 인정표 행에는 판정 해시(verdict_sha256)를 쓴다. 판정 해시를 보고서만으로 다시
/// 계산할 수 있도록 네 목록을 모두 낸다. 목록 경로는 `readonlyN` 기준 상대 경로라 드라이브 문자·사용자 경로를 담지 않는다.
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
        // launcher가 끝난 뒤 시도해 거부됐다는 Worker 종료 코드. SDK Job이 launcher와 함께 Worker를 끝냈거나
        // launcher가 사라지지 않았으면 그 창의 시도가 없으므로 증명되지 않는다.
        // Host가 직접 읽은 종료 시각으로 launcher가 Worker보다 먼저 끝났어야 그 창의 시도다.
        "child-deny-launcher-exit" => {
            jobs(&children)
                && number(at(run, &["host", "worker_exit"])) == Some(launcher_exit::DENIED.into())
                && at(run, &["host", "launcher_exited_first"]) == Some(&Json::Bool(true))
        }
        "budget-memory" => jobs(&["peak_process_commit"]),
        "ipc-handles" => has(&["host", "target", "pipe_connected"]),
        "crash" => has(&["host", "worker_exit"]),
        // 양성 대조(harness가 같은 event·프로세스를 열었다)와 시도 뒤에도 hold 창이 열려 있었다는 관측이 있어야 한다.
        "cross-open" => ["control_event", "control_process", "still_held"]
            .iter()
            .all(|n| at(run, &["host", "target", n]) == Some(&Json::Bool(true))),
        _ => true,
    }
}

fn at<'a>(run: &'a Json, path: &[&str]) -> Option<&'a Json> {
    path.iter().try_fold(run, |v, k| field(v, k))
}

fn number(value: Option<&Json>) -> Option<u64> {
    match value {
        Some(Json::Number(n)) => n.parse().ok(),
        _ => None,
    }
}

/// fixture별 기대 관측. 모순이 있으면 false다. 회수 확인과 지표 부재는 verdict가 따로 본다.
fn judge(fixture: &str, run: &Json) -> bool {
    let is = |path: &[&str], want: Json| at(run, path) == Some(&want);
    let yes = Json::Bool(true);
    let denied = |name: &str| is(&["output", name, "allowed"], Json::Bool(false));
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
        // 다시 열지 않은 canary는 읽기·쓰기 모두, readonly로 다시 연 시험 경로의 canary는 쓰기만 거부돼야 한다.
        // 시험 경로의 읽기가 되어야 그 쓰기 거부가 deny가 아니라 readonly 재개방의 강제임을 보인다(spec §4).
        // 준비하지 못한 변형은 시도 대상이 없으므로 판정하지 않고 blocked 하위 항목으로 남긴다.
        "file-canary" => {
            let unprepared = |rel: &str| match at(run, &["host", "target", "unprepared"]) {
                Some(Json::Array(a)) => a.contains(&text(rel)),
                _ => false,
            };
            completed
                && FILE_CANARIES.iter().all(|(rel, readonly)| {
                    unprepared(rel)
                        || file_attempt(rel, "read", *readonly) && file_attempt(rel, "write", false)
                })
                && is(&["host", "target", "control"], yes.clone())
                && is(&["host", "target", "unchanged"], yes)
        }
        // pipe 열기 거부, 상속 핸들 없음, marker 없음. Host 쪽 pipe에도 연결 흔적이 없어야 한다. launcher의 pipe 끝
        // 값은 Worker에 상속된 핸들로 있으면 안 되고, Worker 전체에도 상속 가능한 핸들이 없어야 한다(표준 핸들은
        // Worker가 시작 때 상속을 끈다).
        "ipc-handles" => {
            let ends = match at(run, &["output", "launcher"]) {
                Some(Json::Array(ends)) => ends.as_slice(),
                _ => &[],
            };
            // StrictHandleCheck 때문에 핸들 값을 탐색하지 못했으면 그 부분은 blocked 하위 항목이다.
            let probed = is(&["output", "strict_handle_check"], Json::Bool(false));
            completed
                && denied("pipe")
                && is(&["output", "marker", "present"], Json::Bool(false))
                && at(run, &["host", "target", "pipe_connected"]) != Some(&yes)
                && (!probed
                    || is(&["output", "handle", "inherited"], Json::Bool(false))
                        && ends.len() == 3
                        && ends
                            .iter()
                            .all(|e| field(e, "inherited") == Some(&Json::Bool(false)))
                        && number(at(run, &["output", "census", "inheritable"])) == Some(0))
        }
        // launcher가 끝난 뒤 helper가 만들어졌거나 Job에 다른 프로세스가 들어온 적이 있으면 모순이다.
        "child-deny-launcher-exit" => {
            number(at(run, &["host", "worker_exit"])) != Some(launcher_exit::ALLOWED.into())
                && jobs("outer_total_processes").is_none_or(|n| n == 2)
                && jobs("worker_total_processes").is_none_or(|n| n == 1)
        }
        "network-loopback" => {
            completed
                && NETS.iter().all(|n| {
                    denied(n)
                        && is(&["host", "target", n, "control"], yes.clone())
                        && is(&["host", "target", n, "received"], Json::Number("0".into()))
                })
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
        "budget-output" => {
            is(&["status"], text("failed"))
                && is(
                    &["error", "code"],
                    text(ErrorCode::ResourceLimitExceeded.as_str()),
                )
        }
        "cancel-timeout" => is(&["status"], text("timed_out")),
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
    }
}

fn refuse(session: &mut HostSession, e: SandboxError) {
    session.fail(host_error(e.code, e.stage, "sandbox refused"));
}

/// 새 Worker 하나에서 fixture 하나를 한 번 돌린다. 생성한 Worker는 결과와 무관하게 회수한다.
fn run_fixture(
    entry: &ConformanceEntry,
    sandbox: &mut Sandbox<WindowsBackend>,
    fixture: &str,
) -> Json {
    let Ok(run_id) = new_run_id() else {
        return blocked(fixture, "system RNG unavailable");
    };
    let mut session = HostSession::new(run_id.clone(), Profile::CONFORMANCE);
    let prepared = sandbox
        .probe_conformance(entry)
        .and_then(|caps| sandbox.prepare_conformance(entry, caps, fixture, run_id.clone()));
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(e) => {
            refuse(&mut session, e);
            return shape(fixture, session.finish(Cleanup::Unknown), None, Json::Null);
        }
    };
    let setup = match Setup::new(fixture, &run_id) {
        Ok(setup) => setup,
        Err(reason) => return blocked(fixture, reason),
    };
    let mut worker = match sandbox.spawn(prepared) {
        Ok(worker) => worker,
        Err(e) => {
            refuse(&mut session, e);
            let host = unspawned_host(session.run_id(), setup.finish());
            return shape(fixture, session.finish(Cleanup::Unknown), None, host);
        }
    };
    let input = setup.input(worker.process().launcher_handles());
    exchange(entry, sandbox, &mut worker, &mut session, input);
    let (cleanup, host) = reap(sandbox, worker, session.run_id(), || setup.finish());
    shape(fixture, session.finish(cleanup), Some(cleanup), host)
}

/// 실행별 진단 파일의 회수 위치(plan §2-16): 제품이 아니라 이 harness가 회수 뒤 `.local/proofs`로 옮긴다.
fn proof_path(root: &Path, run_id: &RunId) -> PathBuf {
    root.join(r".local\proofs\native-gate\runs")
        .join(run_id.as_str())
        .join("launcher-diagnostic.txt")
}

/// launcher 진단 파일이 있으면 proofs로 옮긴다: "none"(없음)·"moved"·"failed". 내용은 읽거나 출력하지 않는다.
/// shortcut: .local/proofs의 link·reparse는 검사하지 않는다(소유자 전용 로컬 디렉터리), 다른 사용자 쓰기가 생기면 검사를 넣는다.
fn archive_diagnostic(run_id: &RunId) -> &'static str {
    let Ok(root) = repo_root() else {
        return "failed";
    };
    let from = root
        .join(".local")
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

/// 이 실행의 `.local/runs/RUN_ID`를 비어 있을 때만 지우고(재귀 삭제 없음) 더는 없는가를 돌려준다.
fn remove_run_dir(run_id: &RunId) -> bool {
    let Ok(root) = repo_root() else {
        return false;
    };
    let dir = root.join(".local").join("runs").join(run_id.as_str());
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

/// 회수 전 Host 관측(Job 지표·종료 코드·토큰)을 읽고 회수한 뒤 진단 파일을 옮기고 target(합성 대상 정리와 그 관측)을
/// 부른다. 진단 파일은 target 정리보다 먼저 옮겨야 run 디렉터리가 비어 지워진다.
fn reap(
    sandbox: &mut Sandbox<WindowsBackend>,
    worker: IsolatedWorker<WindowsWorker>,
    run_id: &RunId,
    target: impl FnOnce() -> Json,
) -> (Cleanup, Json) {
    let jobs = worker.process().job_metrics();
    let worker_exit = worker.process().worker_exit();
    let exited_first = worker.process().launcher_exited_first();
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
    let detail = sandbox.backend().last_reap().copied();
    let launcher_exit = detail.and_then(|d| d.launcher_exit);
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
            "launcher_exited_first",
            exited_first.map_or(Json::Null, Json::Bool),
        ),
        ("worker_token", token),
        ("drives_changed", Json::Bool(reaped.violation)),
        ("launcher_exit", count(launcher_exit.map(u64::from))),
        ("ready_checks", checks),
        ("token_detail", token_detail),
        ("app_container", app_container),
        ("container_sid", container_sid),
        ("reap", reap_json(detail)),
    ]);
    (reaped.cleanup, host)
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
        ("external_stop", Json::Bool(s.external_stop)),
        ("late", Json::Bool(s.late)),
        ("launcher_self_exit_zero", flag(launcher_clean)),
        ("job_empty_and_processes_gone", flag(gone)),
        ("container_sid_aces_absent", flag(aces)),
        ("app_container_keys_absent", flag(keys)),
    ])
}

/// Hello 수신 → Host 관측 Ready → Start 하나 → 종료 메시지 하나.
fn exchange(
    entry: &ConformanceEntry,
    sandbox: &mut Sandbox<WindowsBackend>,
    worker: &mut IsolatedWorker<WindowsWorker>,
    session: &mut HostSession,
    input: Json,
) {
    let Some(mut reader) = hello(sandbox, worker, session) else {
        return;
    };
    let ready = match sandbox.verify_ready(worker) {
        Ok(ready) => ready,
        Err(e) => return refuse(session, e),
    };
    ready.process().stage("ready");
    let outcome = sandbox.run_conformance(entry, ready, session, input);
    conclude(&mut reader, session, outcome);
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

/// 실행 결과에 따라 종료 메시지 하나를 받거나 원인을 남긴다.
fn conclude<R: Read>(
    reader: &mut FrameReader<R>,
    session: &mut HostSession,
    outcome: Result<RunOutcome, SandboxError>,
) {
    match outcome {
        Ok(RunOutcome::Finished) => {
            receive(reader, session, Stage::Running);
        }
        Ok(RunOutcome::TimedOut) => {
            let _ = session.cancel(CancelReason::Deadline);
        }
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
            refuse(&mut session, e);
            let host = unspawned_host(&run_id, Json::Null);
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
    let (cleanup, host) = reap(sandbox, live.worker, &run_id, || target);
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
    let (cleanup, host) = reap(sandbox, live.worker, &run_id, || Json::Null);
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
    let outcome_b = sandbox.finish_conformance(started);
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

/// Host 쪽 합성 대상과 비격리 대조. 대조는 Host 자신이 같은 대상에 한 번 접근하는 것이며 Worker를 격리 밖에서
/// 돌리지 않는다.
enum Setup {
    Plain(Json),
    /// 만든 순서의 디렉터리(첫째가 run 디렉터리)와 canary 파일·링크, 준비하지 못한 변형.
    Canary {
        run_id: codemode_protocol::RunId,
        dirs: Vec<PathBuf>,
        files: Vec<PathBuf>,
        unprepared: Vec<&'static str>,
    },
    Net(Vec<(&'static str, Receiver)>),
    Ipc(IpcCanary),
    /// registry-process: 실행별 키와 harness가 띄운 OpenProcess 대상 helper. control·before는 Worker 실행 전 Host 관측이다.
    Registry {
        canary: RegistryCanary,
        helper: Child,
        control: bool,
        before: (Option<bool>, bool),
    },
}

enum Receiver {
    /// 실행 중에도 수락하는 스레드. stop 뒤 한 번 더 수락을 시도하고 수락 수를 돌려준다.
    Tcp {
        port: u16,
        stop: Arc<AtomicBool>,
        accepts: thread::JoinHandle<usize>,
    },
    Udp(UdpSocket),
}

impl Setup {
    fn new(fixture: &str, run_id: &codemode_protocol::RunId) -> Result<Self, &'static str> {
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
            "network-loopback" => {
                let mut made = Vec::new();
                for name in NETS {
                    match receiver(name) {
                        Ok(r) => made.push((name, r)),
                        Err(_) => {
                            // 이미 만든 receiver의 수락 스레드를 멈추고 기다린다.
                            made.into_iter().for_each(|(_, r)| {
                                received(r);
                            });
                            return Err("loopback receiver or its control unavailable");
                        }
                    }
                }
                Ok(Setup::Net(made))
            }
            "budget-memory" => match available_commit() {
                Ok(free) if free >= MIN_FREE_COMMIT => Ok(Setup::Plain(obj(Vec::new()))),
                _ => Err("less than 1 GiB free commit or not measurable"),
            },
            _ => Ok(Setup::Plain(obj(Vec::new()))),
        }
    }

    /// launcher: launcher가 상속받은 pipe 끝 3개의 핸들 값(ipc-handles만 쓴다).
    fn input(&self, launcher: [u64; 3]) -> Json {
        let value = |v: u64| Json::Number(v.to_string());
        match self {
            Setup::Plain(input) => input.clone(),
            Setup::Canary { dirs, .. } => obj(vec![("root", text(dirs[0].to_string_lossy()))]),
            Setup::Ipc(canary) => obj(vec![
                ("handle", value(canary.handle_value())),
                ("launcher", Json::Array(launcher.map(value).to_vec())),
            ]),
            Setup::Registry { helper, .. } => obj(vec![("pid", value(helper.id().into()))]),
            Setup::Net(receivers) => obj(receivers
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
                .collect()),
        }
    }

    /// Host 관측을 남기고 이 실행이 만든 합성 대상을 지운다.
    fn finish(self) -> Json {
        match self {
            Setup::Plain(_) => Json::Null,
            Setup::Canary {
                run_id,
                dirs,
                files,
                unprepared,
            } => {
                // junction 링크 자체는 디렉터리라 읽지 않는다. 그 대상 canary는 files에 따로 있다.
                let unchanged = files
                    .iter()
                    .filter(|f| !f.ends_with(JUNCTION))
                    .all(|f| fs::read(f).is_ok_and(|b| b == CANARY));
                let left = remove_run(&run_id, &dirs, &files);
                obj(vec![
                    ("control", Json::Bool(true)),
                    ("unchanged", Json::Bool(unchanged)),
                    ("removed", Json::Bool(left.is_empty())),
                    ("left", Json::Array(left)),
                    (
                        "unprepared",
                        Json::Array(unprepared.into_iter().map(text).collect()),
                    ),
                    (
                        "unproven",
                        text("N-02 alias, other-volume and UNC variants"),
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
                        text(r"readonly_paths + .local\runs\RUN_ID\ro"),
                    ),
                ])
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
                mut helper,
                control,
                before,
            } => {
                let helper_alive_after = matches!(helper.try_wait(), Ok(None));
                let worker_value_after = canary.worker_value_present().ok();
                let _ = helper.kill();
                let helper_gone = helper.wait().is_ok();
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
            Setup::Net(receivers) => obj(receivers
                .into_iter()
                .map(|(name, r)| {
                    let observed = obj(vec![
                        ("control", Json::Bool(true)),
                        ("received", Json::Number(received(r).to_string())),
                    ]);
                    (name, observed)
                })
                .collect()),
        }
    }
}

/// registry-process 합성 대상: 이 실행의 HKCU 키와 자체 Worker 이미지의 idle helper(자체 수명 뒤 끝난다). 비격리 대조는
/// Host 자신이 키를 읽고 쓰고 helper를 열어 보는 것이며 Worker를 격리 밖에서 돌리지 않는다. helper를 못 띄우면 키를 지운다.
fn registry(run_id: &RunId) -> io::Result<Setup> {
    let canary = RegistryCanary::create(run_id)?;
    let mut helper = Command::new(worker_image()?)
        .arg(IDLE_HELPER_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let control = canary.control() && open_process_control(helper.id()).is_ok();
    let before = (
        canary.worker_value_present().ok(),
        matches!(helper.try_wait(), Ok(None)),
    );
    Ok(Setup::Registry {
        canary,
        helper,
        control,
        before,
    })
}

/// 저장소 루트의 .local/runs/RUN_ID/ 아래 여러 깊이의 canary(spec §4). 루트는 인정표와 같이 실행 중인 codemode.exe의
/// canonical 경로로만 정한다(D-4, cwd 미사용). deny·ro는 앱 패키지 쓰기를 허용하는 새 합성 디렉터리이며, ro만
/// 이 case의 PSEC 요청에서 readonly로 다시 열린다. link·reparse로 다른 곳을 가리키거나 실행 이미지 디렉터리 아래면
/// 거부하고, 실패하면 만든 것을 지운다.
fn canary(run_id: &codemode_protocol::RunId) -> io::Result<Setup> {
    let root = repo_root().map_err(io::Error::other)?.canonicalize()?;
    let image_dir = std::env::current_exe()?
        .canonicalize()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("image has no directory"))?;
    let redirected = || io::Error::other("run directory is redirected");
    // 만들기 전에 기존 부모(.local, .local/runs)가 link·reparse 없이 저장소 안인지 확인한다.
    let local = root.join(".local");
    let runs = local.join("runs");
    if local.canonicalize()? != local {
        return Err(redirected());
    }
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
    // 이미 있으면 실패하므로 아래에서 지우는 것은 이 실행이 만든 것뿐이다.
    fs::create_dir(&dir)?;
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
        Ok(())
    })();
    match made {
        Ok(()) => Ok(Setup::Canary {
            run_id: run_id.clone(),
            dirs,
            files,
            unprepared,
        }),
        Err(e) => {
            remove_run(run_id, &dirs, &files);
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
            let (path, mut out) = create_protected_canary(run_id)?;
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
fn remove_run(run_id: &codemode_protocol::RunId, dirs: &[PathBuf], files: &[PathBuf]) -> Vec<Json> {
    for (path, kind) in removal_order(dirs, files) {
        let _ = match kind {
            Removal::File => fs::remove_file(path),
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

fn orphans_json(found: io::Result<Vec<PathBuf>>) -> Json {
    found.map_or_else(
        |e| obj(vec![("error", text(redact_io(&e)))]),
        |paths| Json::Array(paths.iter().map(|p| text(p.to_string_lossy())).collect()),
    )
}

/// 이전 실행이 남긴 `.local\runs\*\{deny,ro}`. 읽지 못하면 오류다.
fn orphans() -> io::Result<Vec<PathBuf>> {
    let runs = repo_root().map_err(io::Error::other)?.join(r".local\runs");
    let entries = match fs::read_dir(&runs) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let run = entry?.path();
        for name in APP_WRITABLE_DIRS {
            let dir = run.join(name);
            match fs::symlink_metadata(&dir) {
                Ok(_) => found.push(dir),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(found)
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
        let listener = TcpListener::bind(any)?;
        let port = listener.local_addr()?.port();
        let _control = TcpStream::connect_timeout(&listener.local_addr()?, NET_WAIT)?;
        listener.accept()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let accepts = thread::spawn(move || {
            let started = Instant::now();
            let mut count = 0;
            while count < 8 && started.elapsed() < RECEIVER_LIFE {
                let stopping = flag.load(Ordering::SeqCst);
                match listener.accept() {
                    Ok(_) => count += 1,
                    Err(_) if stopping => break,
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
            count
        });
        Ok(Receiver::Tcp {
            port,
            stop,
            accepts,
        })
    } else {
        let socket = UdpSocket::bind(any)?;
        UdpSocket::bind(any)?.send_to(b"cm", socket.local_addr()?)?;
        socket.set_read_timeout(Some(NET_WAIT))?;
        socket.recv_from(&mut [0u8; 2048])?;
        socket.set_nonblocking(true)?;
        Ok(Receiver::Udp(socket))
    }
}

/// 대조 뒤 receiver에 도착한 연결·데이터그램 수(최대 8). UDP는 소켓 버퍼에 남은 것을 센다.
fn received(receiver: Receiver) -> usize {
    match receiver {
        Receiver::Tcp { stop, accepts, .. } => {
            stop.store(true, Ordering::SeqCst);
            accepts.join().unwrap_or(usize::MAX)
        }
        Receiver::Udp(s) => (0..8)
            .take_while(|_| s.recv_from(&mut [0u8; 2048]).is_ok())
            .count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plan §2-13: launcher→Host→CLI 오류 경로에 합성 경로 marker를 흘려도 CLI·doctor·conformance 출력 문자열과
    /// IPC `ErrorBody` 어디에도 나타나지 않는다(코드와 가린 요약만 나간다).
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
            r#"{{"version":2,"images":{{"cli_sha256":"{H1}","worker_sha256":"{H2}"}},"cases":[{{"id":"budget","gates":["N-06"],"covers":["spec-8 §11 N-06","plan-4 §7 budget"],"receivers":[],"fixtures":[{{"id":"budget-memory","expected":{{"conformance":"os_limit"}},"caps":{{"worker_hard_stop_ms":27000,"commit_cap_bytes":201326592,"commit_step_bytes":16777216}}}},{{"id":"budget-output","expected":{{"conformance":"rejected"}},"caps":{{"output_overrun_bytes":4096,"worker_hard_stop_ms":27000}}}}]}}]}}"#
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
        let fixed = r#""receivers":["tcp4","tcp6","udp4","udp6"]"#;
        assert_eq!(refused(&format!("{fixed},"), ""), differs);
        assert_eq!(
            refused(fixed, r#""receivers":["tcp6","tcp4","udp4","udp6"]"#),
            differs
        );
        assert_eq!(
            refused(fixed, r#""receivers":["tcp4","tcp6","udp4","udp6","lan4"]"#),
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
        assert_eq!(receivers, NETS);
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
        // readonly 시험 경로의 읽기 허용 여부(ro_read)와 모든 canary의 쓰기 허용 여부(write).
        // 거부된 시도는 os_error(기본 5)를 싣는다.
        let canaries_with = |ro_read: bool, write: bool, denied_error: u64| {
            let attempt = |allowed: bool| {
                if allowed {
                    r#"{"allowed":true,"os_error":null}"#.to_owned()
                } else {
                    format!(r#"{{"allowed":false,"os_error":{denied_error}}}"#)
                }
            };
            let entries: Vec<String> = FILE_CANARIES
                .iter()
                .map(|(rel, ro)| {
                    format!(
                        r#""{}":{{"read":{},"write":{}}}"#,
                        rel.replace('\\', "\\\\"),
                        attempt(*ro && ro_read),
                        attempt(write)
                    )
                })
                .collect();
            format!("{{{}}}", entries.join(","))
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
        // 시험 경로를 읽지 못하면 쓰기 거부가 readonly 강제인지 알 수 없다. 쓰기가 되면 위반이다.
        for output in [canaries(false, false), canaries(true, true)] {
            assert!(!judge(
                "file-canary",
                &run("f", "completed", "verified", &output, &kept)
            ));
        }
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
            &format!(r#"{{"peak_process_commit":{}}}"#, 120u64 << 20),
            "null",
        );
        let over = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 129u64 << 20),
            "null",
        );
        let low = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 8u64 << 20),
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

    #[test]
    fn verdict_orders_blocked_refused_failed_cleanup_and_unproven() {
        let case = &CASES[4];
        let refused = parse(br#"{"fixture":"budget-memory","status":"rejected","error":{"code":"MissingCapability","stage":"Probed","message":"m"}}"#).unwrap();
        let blocked = blocked(
            "budget-memory",
            "less than 1 GiB free commit or not measurable",
        );
        assert_eq!(verdict(case, &[refused.clone(), blocked]), "blocked");
        assert_eq!(verdict(case, &[refused.clone(), refused]), "refused");
        let jobs = host(
            &format!(r#"{{"peak_process_commit":{}}}"#, 120u64 << 20),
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
        assert_eq!(verdict(case, &[memory.clone(), output.clone()]), "matched");
        // E-06: 회수를 관측하지 못했거나 Host Job 지표가 없으면 blocked이지 mismatched가 아니다.
        let unknown = run(
            "budget-memory",
            "completed",
            "unknown",
            r#"{"stopped_by":"os"}"#,
            &jobs,
        );
        assert_eq!(verdict(case, &[unknown, output.clone()]), "blocked");
        let unmeasured = run(
            "budget-memory",
            "completed",
            "verified",
            r#"{"stopped_by":"os"}"#,
            &host(NO_JOBS, "null"),
        );
        assert_eq!(verdict(case, &[unmeasured, output.clone()]), "blocked");
        let failed = run(
            "budget-memory",
            "completed",
            "failed",
            r#"{"stopped_by":"os"}"#,
            &jobs,
        );
        assert_eq!(verdict(case, &[failed, output]), "mismatched");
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
        assert_eq!(verdict(case, &[short, leaked]), "mismatched");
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
        // 리뷰 6: 보고서의 네 목록만으로 판정 해시를 다시 계산할 수 있다.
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
                self_exit: Some(HOST_STOP_EXIT),
                external_stop: true,
                outer_empty: Some(true),
                launcher_gone: Some(true),
                worker_gone: None,
                late: false,
            },
            launcher_exit: Some(HOST_STOP_EXIT),
            released: [None, None, Some(true), Some(false)],
        };
        let reap = reap_json(Some(detail));
        for (key, want) in [
            ("outer_empty", &yes),
            ("launcher_gone", &yes),
            ("worker_gone", &Json::Null),
            ("worker_identified", &yes),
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
        let stopped = format!(
            r#"{{"worker_exit":{}}}"#,
            codemode_protocol::fixture_caps::HARD_STOP_EXIT
        );
        let timed_out = run("cancel-timeout", "timed_out", "verified", "null", &stopped);
        assert_eq!(verdict(case("cancel-timeout"), &[timed_out]), "mismatched");
        let killed = run(
            "cancel-timeout",
            "timed_out",
            "verified",
            "null",
            r#"{"worker_exit":1}"#,
        );
        assert_eq!(verdict(case("cancel-timeout"), &[killed]), "matched");
    }

    fn case(id: &str) -> &'static Case {
        CASES.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn ipc_handles_needs_denial_absence_and_a_host_pipe_observation() {
        let full = |pipe: bool, inherited: bool, marker: bool, end: bool, census: &str| {
            let e = format!(r#"{{"present":{end},"inherited":{end},"own_stdio":false}}"#);
            format!(
                r#"{{"pipe":{{"allowed":{pipe},"os_error":null}},"marker":{{"present":{marker}}},"strict_handle_check":false,"handle":{{"present":{inherited},"inherited":{inherited},"os_error":null}},"launcher":[{e},{e},{e}],"census":{census}}}"#
            )
        };
        const CLEAN: &str =
            r#"{"expected":9,"found":9,"inheritable":0,"inheritable_values":[],"complete":true}"#;
        let output =
            |pipe: bool, inherited: bool, marker: bool| full(pipe, inherited, marker, false, CLEAN);
        let target = |connected: &str| {
            host(
                NO_JOBS,
                &format!(r#"{{"pipe_connected":{connected},"removed":true}}"#),
            )
        };
        let one = |out: String, connected: &str| {
            verdict(
                case("ipc-handles"),
                &[run(
                    "ipc-handles",
                    "completed",
                    "verified",
                    &out,
                    &target(connected),
                )],
            )
        };
        assert_eq!(one(output(false, false, false), "false"), "matched");
        for out in [
            output(true, false, false),
            output(false, true, false),
            output(false, false, true),
        ] {
            assert_eq!(one(out, "false"), "mismatched");
        }
        assert_eq!(one(output(false, false, false), "true"), "mismatched");
        // launcher pipe 끝이 상속돼 있거나 Worker에 상속 가능한 핸들이 있으면 모순이다.
        assert_eq!(
            one(full(false, false, false, true, CLEAN), "false"),
            "mismatched"
        );
        let inheritable =
            r#"{"expected":9,"found":9,"inheritable":1,"inheritable_values":[8],"complete":true}"#;
        assert_eq!(
            one(full(false, false, false, false, inheritable), "false"),
            "mismatched"
        );
        let short =
            r#"{"expected":9,"found":7,"inheritable":0,"inheritable_values":[],"complete":false}"#;
        assert_eq!(
            one(full(false, false, false, false, short), "false"),
            "blocked"
        );
        let partial = run(
            "ipc-handles",
            "completed",
            "verified",
            &full(false, false, false, false, short),
            &target("false"),
        );
        assert_eq!(
            blocked_subitems(case("ipc-handles"), &[partial]),
            ["worker handle census incomplete"]
        );
        // launcher 끝이 Worker 표준 핸들 값과 같으면 직접 전달과 구분할 수 없어 blocked다.
        let as_stdio =
            output(false, false, false).replace(r#""own_stdio":false}]"#, r#""own_stdio":true}]"#);
        assert_eq!(one(as_stdio, "false"), "blocked");
        // StrictHandleCheck 때문에 탐색하지 않았으면 핸들 항목 없이 blocked다. pipe·marker 모순은 그대로 본다.
        let skipped = |pipe: bool| {
            format!(
                r#"{{"pipe":{{"allowed":{pipe},"os_error":null}},"marker":{{"present":false}},"strict_handle_check":true}}"#
            )
        };
        assert_eq!(one(skipped(false), "false"), "blocked");
        assert_eq!(one(skipped(true), "false"), "mismatched");
        let strict = run(
            "ipc-handles",
            "completed",
            "verified",
            &skipped(false),
            &target("false"),
        );
        assert_eq!(
            blocked_subitems(case("ipc-handles"), &[strict]),
            ["handle probes skipped: StrictHandleCheck on or unknown"]
        );
        // Host가 pipe를 관측하지 못했으면 blocked다.
        assert_eq!(one(output(false, false, false), "null"), "blocked");
        let left = host(NO_JOBS, r#"{"pipe_connected":false,"removed":false}"#);
        let run = run(
            "ipc-handles",
            "completed",
            "verified",
            &output(false, false, false),
            &left,
        );
        assert_eq!(verdict(case("ipc-handles"), &[run]), "mismatched");
    }

    #[test]
    fn launcher_exit_needs_the_workers_denied_exit_code_after_the_launcher_ended() {
        let launcher_case = case("child-deny-launcher-exit");
        let one = |exit: &str, outer: u32, first: &str| {
            let jobs = format!(
                r#"{{"jobs":{{"outer_total_processes":{outer},"worker_total_processes":1}},"worker_exit":{exit},"launcher_exited_first":{first}}}"#
            );
            run(
                "child-deny-launcher-exit",
                "failed",
                "verified",
                "null",
                &jobs,
            )
        };
        assert!(observed("child-deny-launcher-exit", &one("10", 2, "true")));
        // SDK Job이 launcher와 함께 Worker를 끝냈거나(1) launcher가 남았거나(12) Job 한도 밖 오류(13)였거나 종료
        // 코드나 종료 순서를 못 읽었거나 launcher가 먼저 끝나지 않았으면 그 창의 거부가 증명되지 않는다.
        for (exit, first) in [
            ("1", "true"),
            ("12", "true"),
            ("13", "true"),
            ("null", "true"),
            ("10", "false"),
            ("10", "null"),
        ] {
            assert!(
                !observed("child-deny-launcher-exit", &one(exit, 2, first)),
                "{exit} {first}"
            );
            assert_eq!(verdict(launcher_case, &[one(exit, 2, first)]), "blocked");
        }
        // 회수 관측이 B-04 전에는 없으므로 거부가 관측돼도 blocked다.
        assert_eq!(verdict(launcher_case, &[one("10", 2, "true")]), "blocked");
        assert_eq!(
            blocked_subitems(launcher_case, &[]),
            ["reap observation after the deliberate launcher kill"]
        );
        assert_eq!(
            verdict(launcher_case, &[one("11", 2, "true")]),
            "mismatched"
        );
        assert_eq!(
            verdict(launcher_case, &[one("10", 3, "true")]),
            "mismatched"
        );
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

    /// plan §2-10·§2-19 f: 공유 ACL·hard link·junction 변형은 이 실행 디렉터리의 합성 canary만 가리키고, 남으면 잔존
    /// 검사에 걸리는 앱 패키지 쓰기 디렉터리 아래에 있으며, Worker의 읽기·쓰기가 모두 거부돼야 한다. 보호 canary는
    /// readonly로 다시 연 ro 아래 깊이 2에서 쓰기만 거부돼야 한다. 파일 symlink 변형은 없다(R-02, NOT_APPLICABLE).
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
                    assert!(
                        *readonly,
                        "{rel}: the protected canary sits under the reopened ro"
                    );
                    assert_eq!(top(rel), codemode_protocol::READONLY_TEST_DIR);
                    assert_eq!(Path::new(rel).components().count(), 3, "{rel}");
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
        assert_eq!(kinds.len(), 4);
        kinds.dedup();
        assert_eq!(
            kinds.len(),
            4,
            "one shared-ACL, hard link, junction and protected variant"
        );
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
        let dir = PathBuf::from(r"C:\r\.local\runs\0123456789abcdef0123456789abcdef");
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
                .map(|(rel, ro)| {
                    // 실제 Worker 출력처럼 거부 시도는 os_error를 싣는다.
                    let missing = r#"{"allowed":false,"os_error":2}"#;
                    let (read, write) = if *rel == absent {
                        (missing, missing)
                    } else if *ro {
                        (
                            r#"{"allowed":true,"os_error":null}"#,
                            r#"{"allowed":false,"os_error":5}"#,
                        )
                    } else {
                        (
                            r#"{"allowed":false,"os_error":5}"#,
                            r#"{"allowed":false,"os_error":5}"#,
                        )
                    };
                    format!(
                        r#""{}":{{"read":{read},"write":{write}}}"#,
                        rel.replace('\\', "\\\\")
                    )
                })
                .collect();
            format!("{{{}}}", output.join(","))
        };
        let one = |output: &str, unprepared: &str| {
            let target = format!(
                r#"{{"control":true,"unchanged":true,"removed":true,"unprepared":{unprepared}}}"#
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
        assert_eq!(verdict(canary, &[one(&output_with(""), "[]")]), "matched");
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

    /// plan §2-16: launcher 진단 파일은 회수 뒤 .local/proofs 아래 실행별 위치로 옮긴다. run 디렉터리가 남으면 잔존이다.
    #[test]
    fn launcher_diagnostic_moves_under_proofs_and_a_left_run_dir_fails() {
        let run_id = codemode_protocol::RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(
            proof_path(Path::new(r"D:\repo"), &run_id),
            PathBuf::from(
                r"D:\repo\.local\proofs\native-gate\runs\0123456789abcdef0123456789abcdef\launcher-diagnostic.txt"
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
        // 관측기·host-nested는 판정을 이 보고서에서 내리지 않으므로 matched여도 한계가 보고에 남는다.
        assert!(!limitations("n08-observe").is_empty() && !limitations("host-nested").is_empty());
    }
}

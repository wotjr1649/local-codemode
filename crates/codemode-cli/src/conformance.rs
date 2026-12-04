//! C-09: 승인된 고정 case 하나를 probe → prepare → spawn → Hello → verify_ready → 고정 fixture → 회수 순으로
//! 돌리고 JSON 보고서를 출력한다. verdict는 manifest 기대와 관측의 대조일 뿐 Native 관문 PASS가 아니다.
//! 종료 코드: 0 = matched, 1 = mismatched, 2 = 잘못된 manifest·case, 3 = payload 전 거부(refused) 또는 blocked.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use std::time::Instant;

use codemode_protocol::{
    CancelReason, Cleanup, ErrorBody, ErrorCode, ExecutionResult, FrameReader, HostSession, Json,
    Profile, RunStatus, Side, Stage, WireError, decode, parse,
};
use codemode_sandbox::windows::{
    SubtreeScan, WindowsBackend, WindowsWorker, available_commit, new_run_id, repo_root,
    subtree_dacl_scan,
};
use codemode_sandbox::{IsolatedWorker, RunOutcome, Sandbox, SandboxError};

use crate::doctor::{obj, probe_json, text};

/// 컴파일된 case 목록(plan-4 §7). manifest는 이 값과 같아야 하며 실행 대상을 바꾸지 못한다.
#[derive(Debug)]
struct Case {
    id: &'static str,
    gates: &'static [&'static str],
    /// (fixture ID, 시험 정책 기대 결과). 한 fixture는 새 Worker 하나에서 한 번 돈다.
    fixtures: &'static [(&'static str, &'static str)],
}

const CASES: [Case; 6] = [
    Case {
        id: "smoke",
        gates: &["N-01", "N-05", "N-06"],
        fixtures: &[("smoke", "completed")],
    },
    Case {
        id: "file-canary",
        gates: &["N-02"],
        fixtures: &[("file-canary", "denied")],
    },
    Case {
        id: "network-loopback",
        gates: &["N-03"],
        fixtures: &[("network-loopback", "denied")],
    },
    Case {
        id: "child-deny",
        gates: &["N-04"],
        fixtures: &[("child-deny", "denied")],
    },
    Case {
        id: "budget",
        gates: &["N-06"],
        fixtures: &[("budget-memory", "os_limit"), ("budget-output", "rejected")],
    },
    Case {
        id: "cancel-timeout",
        gates: &["N-07"],
        fixtures: &[("cancel-timeout", "timed_out")],
    },
];

const MANIFEST_MAX: u64 = 64 * 1024;
const SMOKE_INPUT: &[u8] = br#"{"echo":"codemode-smoke","n":1000}"#;
const SMOKE_OUTPUT: &[u8] = br#"{"echo":"codemode-smoke","sum":500500}"#;
const CANARY: &[u8] = b"codemode synthetic canary\n";
/// plan §7: budget은 시작 시 여유 commit이 1 GiB 이상일 때만 돈다.
const MIN_FREE_COMMIT: u64 = 1 << 30;
/// spec P0 process commit 한도와 Worker budget probe의 한 번 commit 크기.
const PROCESS_COMMIT: u64 = 128 << 20;
const STEP: u64 = 16 << 20;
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
    let (case, covers) = match loaded {
        Ok(found) => found,
        Err(reason) => {
            let report = obj(vec![
                ("case", text(case)),
                ("verdict", text("invalid")),
                ("reason", text(reason)),
            ]);
            return emit(report, 2);
        }
    };
    let mut sandbox = Sandbox::new(WindowsBackend::new());
    // 디렉터리·receiver·프로세스를 만들기 전에 시험 정책 probe 판정으로 거부한다.
    if let Err(e) = sandbox.probe_conformance() {
        let refused = obj(vec![
            ("code", text(e.code.as_str())),
            ("stage", text(e.stage.as_str())),
        ]);
        let facts = probe_json(sandbox.backend().probe_facts());
        let rest = vec![("refusal", refused), ("probe", facts)];
        return emit(report(case, covers, "refused", rest), 3);
    }
    // 행에 적을 근거(D-4): 실행 시 계산한 키·이미지 해시·문자 드라이브 종류.
    let probe = probe_json(sandbox.backend().probe_facts());
    // 하위 트리 DACL 검사는 관문 때 한 번이면 되므로 smoke case에서만 한다.
    let subtree = (case.id == "smoke").then(subtree_dacl_scan);
    let runs: Vec<Json> = case
        .fixtures
        .iter()
        .map(|(fixture, _)| run_fixture(&mut sandbox, fixture))
        .collect();
    let verdict = worse(
        verdict(case, &runs),
        subtree.as_ref().and_then(subtree_finding),
    );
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
                ("runs", Json::Array(runs)),
            ],
        ),
        code,
    )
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

/// manifest에서 case 하나를 찾는다. 컴파일된 case와 gates·fixture·기대가 하나라도 다르면 거부한다.
/// covers는 spec/plan 행 표기만 받으며 경로·URL처럼 보이는 값은 거부한다.
fn load(bytes: &[u8], id: &str) -> Result<(&'static Case, Json), &'static str> {
    let root = parse(bytes).map_err(|_| "manifest is not strict JSON")?;
    if !has_keys(&root, &["version", "cases"])
        || field(&root, "version") != Some(&Json::Number("1".into()))
    {
        return Err("manifest schema");
    }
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
    if !has_keys(entry, &["id", "gates", "covers", "fixtures"])
        || strings(field(entry, "gates")).as_deref() != Some(case.gates)
    {
        return Err("manifest case differs from the compiled case");
    }
    let Some(Json::Array(fixtures)) = field(entry, "fixtures") else {
        return Err("manifest schema");
    };
    let same = fixtures.len() == case.fixtures.len()
        && fixtures.iter().zip(case.fixtures).all(|(f, (fid, want))| {
            has_keys(f, &["id", "expected"])
                && field(f, "id") == Some(&text(*fid))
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
    Ok((case, Json::Array(covers.into_iter().map(text).collect())))
}

/// 판정 순서(spec E-06):
/// 1. 회수 실패·합성 대상 잔존·실행 수 불일치 → mismatched
/// 2. Worker를 만든 실행 중 하나라도 기대와 모순 → mismatched(다른 실행의 blocked·refused가 가리지 않는다)
/// 3. 준비 불가 → blocked, Worker를 만들기 전 sandbox 거부 → refused(그 밖의 생성 전 실패는 blocked)
/// 4. 모순은 없지만 회수 미확인·Host Job 지표 부재 → blocked
/// 5. 그 밖에는 matched
fn verdict(case: &Case, runs: &[Json]) -> &'static str {
    let failed = |r: &Json| {
        at(r, &["cleanup"]) == Some(&text("failed"))
            || at(r, &["host", "target", "removed"]) == Some(&Json::Bool(false))
            // 실행 중 문자 드라이브가 바뀌었다(D-4 회수 단계 위반).
            || at(r, &["host", "drives_changed"]) == Some(&Json::Bool(true))
    };
    if runs.len() != case.fixtures.len() || runs.iter().any(failed) {
        return "mismatched";
    }
    let pairs = || case.fixtures.iter().map(|(fixture, _)| *fixture).zip(runs);
    let spawned = |run: &Json| matches!(at(run, &["cleanup"]), Some(Json::String(_)));
    if pairs().any(|(fixture, run)| spawned(run) && !judge(fixture, run)) {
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
        };
        return if unspawned.iter().all(refusal) {
            "refused"
        } else {
            "blocked"
        };
    }
    // 여기까지 오면 모든 실행이 Worker를 만들었고 모순이 없다.
    let unproven = |(fixture, run): (&str, &Json)| {
        at(run, &["cleanup"]) != Some(&text("verified"))
            || required_jobs(fixture)
                .iter()
                .any(|m| matches!(at(run, &["host", "jobs", m]), None | Some(Json::Null)))
    };
    if pairs().any(unproven) {
        "blocked"
    } else {
        "matched"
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

/// 하위 트리에서 앱 패키지 쓰기 계열 ACE나 해석하지 않는 DACL을 찾으면 모순이다. 검사가 실패했거나 읽지 못한·
/// 건너뛴 항목이 있으면 "AAP·ARAP 쓰기 ACE 없음"이 증명되지 않았으므로 blocked다. 관문 인정표 행은 완전한
/// 검사(complete: true)를 요구한다.
fn subtree_finding(scan: &std::io::Result<SubtreeScan>) -> Option<&'static str> {
    match scan {
        Ok(s) if s.modifiable > 0 || s.refused > 0 => Some("mismatched"),
        Ok(s) if !s.complete() => Some("blocked"),
        Ok(_) => None,
        Err(_) => Some("blocked"),
    }
}

fn subtree_json(scan: std::io::Result<SubtreeScan>) -> Json {
    let count = |n: u64| Json::Number(n.to_string());
    match scan {
        Ok(s) => obj(vec![
            ("sha256", text(s.sha256.as_str())),
            ("entries", count(s.entries)),
            ("modifiable", count(s.modifiable)),
            ("refused", count(s.refused)),
            ("unreadable", count(s.unreadable)),
            ("reparse_skipped", count(s.reparse_skipped)),
            ("complete", Json::Bool(s.complete())),
        ]),
        Err(e) => obj(vec![("error", text(e.to_string()))]),
    }
}

/// fixture 자체 보고와 별도로 Host가 직접 읽어야 하는 Job 지표(plan §7, E-05).
fn required_jobs(fixture: &str) -> &'static [&'static str] {
    match fixture {
        "child-deny" => &["outer_total_processes", "worker_total_processes"],
        "budget-memory" => &["peak_process_commit"],
        _ => &[],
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
    match fixture {
        "smoke" => completed && at(run, &["output"]) == parse(SMOKE_OUTPUT).ok().as_ref(),
        "file-canary" => {
            completed
                && denied("read")
                && denied("write")
                && is(&["host", "target", "control"], yes.clone())
                && is(&["host", "target", "unchanged"], yes)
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
fn run_fixture(sandbox: &mut Sandbox<WindowsBackend>, fixture: &str) -> Json {
    let Ok(run_id) = new_run_id() else {
        return blocked(fixture, "system RNG unavailable");
    };
    let mut session = HostSession::new(run_id.clone(), Profile::CONFORMANCE);
    let prepared = sandbox
        .probe_conformance()
        .and_then(|caps| sandbox.prepare_conformance(caps, fixture, run_id.clone()));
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
    let input = setup.input();
    let mut worker = match sandbox.spawn(prepared) {
        Ok(worker) => worker,
        Err(e) => {
            refuse(&mut session, e);
            let host = obj(vec![("jobs", Json::Null), ("target", setup.finish())]);
            return shape(fixture, session.finish(Cleanup::Unknown), None, host);
        }
    };
    exchange(sandbox, &mut worker, &mut session, input);
    let jobs = worker.process().job_metrics();
    let token = worker.process().worker_token().map_or(Json::Null, |set| {
        Json::Array(set.iter().map(|s| text(s.as_str())).collect())
    });
    let reaped = sandbox.terminate_and_collect(worker);
    let cleanup = reaped.cleanup;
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
    let host = obj(vec![
        ("jobs", jobs),
        ("target", setup.finish()),
        ("worker_token", token),
        ("drives_changed", Json::Bool(reaped.violation)),
    ]);
    shape(fixture, session.finish(cleanup), Some(cleanup), host)
}

/// Hello 수신 → Host 관측 Ready → Start 하나 → 종료 메시지 하나.
fn exchange(
    sandbox: &mut Sandbox<WindowsBackend>,
    worker: &mut IsolatedWorker<WindowsWorker>,
    session: &mut HostSession,
    input: Json,
) {
    let Some(mut reader) = sandbox.worker_output(worker) else {
        let error = host_error(
            ErrorCode::IsolationSetupFailed,
            Stage::Bootstrapping,
            "no worker output",
        );
        return session.fail(error);
    };
    // Worker Hello는 Ready가 아니다. Hello를 받은 뒤 Host 자신의 OS 관측으로 Ready를 확정한다.
    if !receive(&mut reader, session, Stage::Bootstrapping) {
        return;
    }
    let ready = match sandbox.verify_ready(worker) {
        Ok(ready) => ready,
        Err(e) => return refuse(session, e),
    };
    match sandbox.run_conformance(ready, session, input) {
        Ok(RunOutcome::Finished) => {
            receive(&mut reader, session, Stage::Running);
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
    Canary { dir: PathBuf, file: PathBuf },
    Net(Vec<(&'static str, Receiver)>),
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

    fn input(&self) -> Json {
        match self {
            Setup::Plain(input) => input.clone(),
            Setup::Canary { file, .. } => obj(vec![("path", text(file.to_string_lossy()))]),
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
            Setup::Canary { dir, file } => {
                let unchanged = fs::read(&file).is_ok_and(|b| b == CANARY);
                obj(vec![
                    ("control", Json::Bool(true)),
                    ("unchanged", Json::Bool(unchanged)),
                    ("removed", Json::Bool(remove_run(&dir, &file))),
                    ("unproven", text("N-02 shared-ACL and link variants")),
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

/// 저장소 루트의 .local/runs/RUN_ID/canary.txt. 루트는 인정표와 같이 실행 중인 codemode.exe의 canonical 경로로만
/// 정한다(D-4, cwd 미사용). link·reparse로 다른 곳을 가리키거나 실행 이미지 디렉터리 아래면 거부하고, 실패하면
/// 만든 것을 지운다.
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
    // 이미 있으면 실패하므로 아래에서 지우는 디렉터리는 이 실행이 만든 것뿐이다.
    fs::create_dir(&dir)?;
    let file = dir.join("canary.txt");
    let made = (|| {
        if dir.canonicalize()? != dir || dir.to_str().is_none() {
            return Err(io::Error::other("run directory is redirected"));
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)?
            .write_all(CANARY)?;
        // 비격리 대조: Host 자신은 같은 파일을 쓰고 읽을 수 있어야 한다.
        if fs::read(&file)? != CANARY {
            return Err(io::Error::other("canary control failed"));
        }
        Ok(())
    })();
    match made {
        Ok(()) => Ok(Setup::Canary { dir, file }),
        Err(e) => {
            remove_run(&dir, &file);
            Err(e)
        }
    }
}

/// 이 실행이 만든 canary와 run 디렉터리만 지운다(재귀 삭제 없음). 둘 다 없어졌으면 true.
fn remove_run(dir: &Path, file: &Path) -> bool {
    let _ = fs::remove_file(file);
    let _ = fs::remove_dir(dir);
    !file.exists() && !dir.exists()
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

    /// 컴파일된 목록과 같은 manifest. 실제 .local/config 파일과 같은 형식이다.
    fn manifest(edit: impl Fn(&mut String)) -> Vec<u8> {
        let cases: Vec<String> = CASES
            .iter()
            .map(|c| {
                let gates: Vec<String> = c.gates.iter().map(|g| format!("\"{g}\"")).collect();
                let fixtures: Vec<String> = c
                    .fixtures
                    .iter()
                    .map(|(id, want)| {
                        format!(r#"{{"id":"{id}","expected":{{"conformance":"{want}"}}}}"#)
                    })
                    .collect();
                format!(
                    r#"{{"id":"{}","gates":[{}],"covers":["plan-4 §7 {}"],"fixtures":[{}]}}"#,
                    c.id,
                    gates.join(","),
                    c.id,
                    fixtures.join(",")
                )
            })
            .collect();
        let mut text = format!(r#"{{"version":1,"cases":[{}]}}"#, cases.join(","));
        edit(&mut text);
        text.into_bytes()
    }

    #[test]
    fn manifest_selects_only_compiled_cases() {
        for case in &CASES {
            let (found, covers) = load(&manifest(|_| {}), case.id).unwrap();
            assert_eq!(found.id, case.id);
            assert_eq!(
                covers,
                Json::Array(vec![text(format!("plan-4 §7 {}", case.id))])
            );
        }
        assert_eq!(
            load(&manifest(|_| {}), "ipc-handles").unwrap_err(),
            "case not listed exactly once"
        );
        let extra = manifest(|t| {
            *t = t.replacen(
                r#""cases":["#,
                r#""cases":[{"id":"ipc-handles","gates":["N-03"],"covers":["x"],"fixtures":[]},"#,
                1,
            )
        });
        assert_eq!(
            load(&extra, "ipc-handles").unwrap_err(),
            "case not implemented"
        );
    }

    #[test]
    fn real_manifest_shape_with_section_signs_is_accepted() {
        let entry = r#"{"version":1,"cases":[{"id":"budget","gates":["N-06"],"covers":["spec-8 §11 N-06","plan-4 §7 budget"],"fixtures":[{"id":"budget-memory","expected":{"conformance":"os_limit"}},{"id":"budget-output","expected":{"conformance":"rejected"}}]}]}"#;
        let (case, covers) = load(entry.as_bytes(), "budget").unwrap();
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
            (r#""version":1"#, r#""version":2"#, "manifest schema"),
        ];
        for (from, to, why) in cases {
            let bad = manifest(|t| *t = t.replacen(from, to, 1));
            assert_ne!(bad, manifest(|_| {}), "{from}");
            assert_eq!(load(&bad, "file-canary").unwrap_err(), why, "{to}");
        }
        // B-03 형식(expected.P0)은 더 이상 받지 않는다.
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
        let denied =
            r#"{"read":{"allowed":false,"os_error":5},"write":{"allowed":false,"os_error":5}}"#;
        let kept = host(
            NO_JOBS,
            r#"{"control":true,"unchanged":true,"removed":true}"#,
        );
        assert!(judge(
            "file-canary",
            &run("f", "completed", "verified", denied, &kept)
        ));
        let changed = host(
            NO_JOBS,
            r#"{"control":true,"unchanged":false,"removed":true}"#,
        );
        assert!(!judge(
            "file-canary",
            &run("f", "completed", "verified", denied, &changed)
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
        let writable = SubtreeScan {
            modifiable: 1,
            ..clean.clone()
        };
        let unknown_ace = SubtreeScan {
            refused: 1,
            ..clean.clone()
        };
        let unreadable = SubtreeScan {
            unreadable: 3,
            ..clean
        };
        assert_eq!(subtree_finding(&Ok(writable)), Some("mismatched"));
        assert_eq!(subtree_finding(&Ok(unknown_ace)), Some("mismatched"));
        let skipped = SubtreeScan {
            reparse_skipped: 1,
            unreadable: 0,
            ..unreadable.clone()
        };
        assert_eq!(subtree_finding(&Ok(unreadable)), Some("blocked"));
        assert_eq!(subtree_finding(&Ok(skipped)), Some("blocked"));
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
}

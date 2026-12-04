//! C-09 Native conformance: 실제 Job·launcher·Worker를 만드므로 기본 실행에서 빠진다.
//! `--ignored`와 CODEMODE_NATIVE_CONFORMANCE=1이 함께 있어야 돌며, 미지원 Host에서는 CLI가 probe 판정으로
//! 아무것도 만들기 전에 거부한다(그 경우 이 테스트는 실패이고 PASS가 아니다).
//! 대상은 C-05 Release 산출물이며 case는 한 번에 하나씩, harness 상한 30초로 돈다.
//! ipc-handles 대조군과 lifecycle-fault의 독립 controller는 이 harness에만 있고 제품 API를 거치지 않는다.
//! 이 둘은 `jobrun` 아래에서 돌린다(jobrun이 harness 자신의 독립 중단 수단이다).
//! shortcut: jobrun --timeout 60을 거치지 않는다. 기록된 C-09 명령이 정식 실행 경로이고 이 파일은 편의 wrapper다.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{
    Envelope, FrameReader, IPC_MARKER_VAR, Json, Message, Payload, ProfileId, Side, decode, encode,
    limits, parse, write_frame,
};
use codemode_sandbox::windows::{IpcCanary, STAGES, new_run_id, parse_stage_line};

const OPT_IN: &str = "CODEMODE_NATIVE_CONFORMANCE";
const HARNESS: Duration = Duration::from_secs(30);
/// P0 회수 deadline(spec §6). Host를 끝낸 뒤 기록된 프로세스가 이 안에 사라져야 한다.
const REAP: Duration = Duration::from_secs(5);
const RELEASE: &str = "target/x86_64-pc-windows-msvc/release/codemode.exe";
const WORKER: &str = "target/x86_64-pc-windows-msvc/release/codemode-worker.exe";
const MANIFEST: &str = ".local/config/native-fixtures.json";
/// launcher 생성 뒤 무작위 지연(0–49 ms)으로 Host를 끝내는 표본 수.
const LAUNCHER_SAMPLES: usize = 3;

/// plan §7: 승인된 case 하나만 실행한다. 환경 변수 읽기·쓰기도 이 잠금 아래에서만 한다.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn opt_in() -> MutexGuard<'static, ()> {
    let one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    if std::env::var(OPT_IN).as_deref() != Ok("1") {
        panic!("{OPT_IN}=1 is required; this run is NOT_RUN, not PASS");
    }
    one
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn release(path: &str) -> PathBuf {
    let exe = root().join(path);
    assert!(
        exe.is_file(),
        "build the C-05 release first: {}",
        exe.display()
    );
    exe
}

fn host(case: &str, stdout: Stdio, stderr: Stdio) -> Child {
    Command::new(release(RELEASE))
        .args(["conformance", "--case", case, "--manifest", MANIFEST])
        .current_dir(root())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .unwrap()
}

/// harness 상한까지 기다린다. 넘으면 끝내고 실패한다.
fn wait(child: &mut Child, what: &str) -> ExitStatus {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if started.elapsed() > HARNESS {
            let _ = child.kill();
            let _ = child.wait();
            panic!("harness cap of 30 s reached for {what}");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn conformance(case: &str) {
    let _one = opt_in();
    let mut child = host(case, Stdio::piped(), Stdio::null());
    let mut stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let status = wait(&mut child, case);
    let report = reader.join().unwrap();
    assert!(
        status.code() == Some(0) && report.contains(r#""verdict":"matched""#),
        "case {case} did not match ({status}): {report}"
    );
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn smoke() {
    conformance("smoke");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn file_canary() {
    conformance("file-canary");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn network_loopback() {
    conformance("network-loopback");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn child_deny() {
    conformance("child-deny");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn child_deny_launcher_exit() {
    conformance("child-deny-launcher-exit");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn budget() {
    conformance("budget");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn cancel_timeout() {
    conformance("cancel-timeout");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn ipc_handles() {
    conformance("ipc-handles");
}

fn at<'a>(value: &'a Json, path: &[&str]) -> Option<&'a Json> {
    path.iter().try_fold(value, |v, key| match v {
        Json::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    })
}

/// ipc-handles 대조군(plan-5 B-03b 6). 제품 API를 거치지 않고 codemode-worker.exe를 격리 없이 직접 만들어 같은
/// fixture Start를 보낸다. std의 Windows spawn은 attribute list 없이 bInheritHandles=TRUE로 CreateProcessW를
/// 부르므로(1.100 std 소스) HANDLE_LIST가 없다. 세 시도가 모두 성공해야 대조군이 동작한 것이다.
#[test]
#[ignore = "creates a non-isolated Worker; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn ipc_handles_control() {
    let _one = opt_in();
    let run_id = new_run_id().unwrap();
    let canary = IpcCanary::create(&run_id).unwrap();
    let mut worker = Command::new(release(WORKER))
        .arg(run_id.as_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // launcher가 없으므로 pipe 끝 자리에도 상속된 event 값을 넣어 같은 판별이 상속을 잡는지 본다.
    let event = canary.handle_value();
    let input = format!(r#"{{"handle":{event},"launcher":[{event},{event},{event}]}}"#);
    let start = Envelope {
        run_id,
        seq: 0,
        message: Message::Start {
            profile: ProfileId::Conformance,
            payload: Payload::NativeFixture {
                fixture_id: "ipc-handles".into(),
                input: parse(input.as_bytes()).unwrap(),
            },
        },
    };
    let mut stdin = worker.stdin.take().unwrap();
    let frame = encode(&start, Side::Host).unwrap();
    write_frame(&mut stdin, &frame, limits::MAX_FRAME).unwrap();
    drop(stdin);
    let stdout = worker.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut frames = FrameReader::new(stdout, limits::MAX_FRAME, limits::MAX_WORKER_OUTPUT);
        let mut last = None;
        while let Ok(Some(bytes)) = frames.read_frame() {
            last = decode(&bytes, Side::Worker).ok();
        }
        last
    });
    let status = wait(&mut worker, "ipc-handles control");
    let last = reader.join().unwrap();
    let connected = canary.connected();
    drop(canary);
    assert!(std::env::var_os(IPC_MARKER_VAR).is_none(), "marker left");
    let Some(Envelope {
        message: Message::Result { output },
        ..
    }) = last
    else {
        panic!("control worker sent no result ({status}): {last:?}");
    };
    let yes = Some(&Json::Bool(true));
    let value = &output.value;
    assert_eq!(at(value, &["pipe", "allowed"]), yes, "{value:?}");
    assert_eq!(at(value, &["handle", "inherited"]), yes, "{value:?}");
    assert_eq!(at(value, &["marker", "present"]), yes, "{value:?}");
    let Some(Json::Array(ends)) = at(value, &["launcher"]) else {
        panic!("no launcher entries: {value:?}");
    };
    assert!(
        ends.iter().all(|e| at(e, &["inherited"]) == yes),
        "{value:?}"
    );
    assert_eq!(
        at(value, &["strict_handle_check"]),
        Some(&Json::Bool(false)),
        "{value:?}"
    );
    assert_eq!(at(value, &["census", "complete"]), yes, "{value:?}");
    assert_ne!(
        at(value, &["census", "inheritable"]),
        Some(&Json::Number("0".into())),
        "{value:?}"
    );
    assert_eq!(connected.ok(), Some(true), "host saw no pipe client");
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn GetProcessTimes(
        process: *mut c_void,
        created: *mut u64,
        exited: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
    fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
    fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
    fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
}

/// PROCESSENTRY32W.
#[repr(C)]
struct ProcessEntry {
    size: u32,
    usage: u32,
    pid: u32,
    heap_id: usize,
    module_id: u32,
    threads: u32,
    parent: u32,
    base_priority: i32,
    flags: u32,
    exe: [u16; 260],
}

/// PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE.
const OBSERVE: u32 = 0x1000 | 0x0010_0000;
const PROCESS_TERMINATE: u32 = 0x1;
const WAIT_TIMEOUT: u32 = 0x102;
const ERROR_INVALID_PARAMETER: i32 = 87;
const TH32CS_SNAPPROCESS: u32 = 0x2;

/// pid를 access로 연다. 그런 프로세스가 없으면 None.
fn open(pid: u32, access: u32) -> io::Result<Option<OwnedHandle>> {
    // SAFETY: 실패하면 null을 돌려주는 단순 호출이다.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(ERROR_INVALID_PARAMETER) => Ok(None),
            _ => Err(error),
        };
    }
    // SAFETY: 방금 OS에서 받은 유일 소유 핸들이다.
    Ok(Some(unsafe { OwnedHandle::from_raw_handle(raw) }))
}

/// (생성 시각, 실행 중).
fn state(handle: &OwnedHandle) -> io::Result<(u64, bool)> {
    let [created, _] = times(handle)?;
    // SAFETY: 기다리지 않고 상태만 본다.
    let running = unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } == WAIT_TIMEOUT;
    Ok((created, running))
}

/// (생성, 종료) 시각. 아직 돌면 종료 시각은 0이다.
fn times(handle: &OwnedHandle) -> io::Result<[u64; 2]> {
    let mut times = [0u64; 4];
    let [start, exit, kernel, user] = &mut times;
    // SAFETY: 유효 핸들과 FILETIME 크기의 지역 출력 변수만 넘긴다.
    if unsafe { GetProcessTimes(handle.as_raw_handle(), start, exit, kernel, user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok([times[0], times[1]])
}

/// 기록된 launcher 하나: PID, 생성 시각, 기록할 때 열어 생성 시각을 확인한 조회 핸들(열지 못했으면 None).
type Launcher = (u32, u64, Option<OwnedHandle>);

/// 자식으로 셀 생성 시각의 상한: launcher가 끝났으면 그 종료 시각, 돌거나 핸들이 없으면 상한 없음.
fn launcher_end(launcher: &Launcher) -> u64 {
    match &launcher.2 {
        Some(handle) => match (state(handle), times(handle)) {
            (Ok((_, false)), Ok([_, exited])) => exited,
            _ => u64::MAX,
        },
        None => u64::MAX,
    }
}

/// 같은 PID·생성 시각으로 살아 있는가. 조회 권한으로만 연다. 관측할 수 없으면 오류다.
fn same_process(pid: u32, created: u64) -> io::Result<bool> {
    match open(pid, OBSERVE)? {
        Some(handle) => state(&handle).map(|(start, running)| start == created && running),
        None => Ok(false),
    }
}

/// 같은 PID·생성 시각임을 종료 권한 핸들로 다시 확인한 뒤에만 끝낸다(PID 재사용 방지).
fn stop_same(pid: u32, created: u64) {
    if let Ok(Some(handle)) = open(pid, OBSERVE | PROCESS_TERMINATE)
        && state(&handle).is_ok_and(|(start, running)| start == created && running)
    {
        // SAFETY: 이 실행이 만든 것으로 기록된 PID·생성 시각과 같은 프로세스의 유효 핸들이다.
        unsafe { TerminateProcess(handle.as_raw_handle(), 1) };
    }
}

/// 기록된 launcher의 자식: 부모 PID가 launcher이고 launcher 생성 뒤·종료 전에 생긴 프로세스(PID·생성 시각).
/// 단계 사건으로 기록되기 전의 Worker를 찾는다. 종료 시각 상한은 PID 재사용으로 생긴 무관한 프로세스를 거른다.
fn children_of(launchers: &[Launcher]) -> io::Result<Vec<(u32, u64)>> {
    // SAFETY: 플래그 값만 넘긴다. 실패하면 INVALID_HANDLE_VALUE다.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 방금 OS에서 받은 유일 소유 핸들이다.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: 정수·배열만 담은 구조체라 0 값이 유효하다.
    let mut entry: ProcessEntry = unsafe { std::mem::zeroed() };
    entry.size = size_of::<ProcessEntry>() as u32;
    let mut found = Vec::new();
    // SAFETY: 유효 snapshot과 size를 채운 지역 구조체만 넘긴다.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if let Some(launcher) = launchers.iter().find(|l| l.0 == entry.parent)
            && let Some(child) = open(entry.pid, OBSERVE)?
        {
            let (created, _) = state(&child)?;
            if created >= launcher.1 && created < launcher_end(launcher) {
                found.push((entry.pid, created));
            }
        }
        // SAFETY: 위와 같다.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    Ok(found)
}

/// 회수 deadline 안에 사라지지 않았거나 관측할 수 없는 프로세스. 매 회 기록된 launcher의 자식을 다시 찾아 더한다.
/// 남은 것 중 단계 사건으로 기록된 것만 harness가 끝낸다(독립 중단). 찾은 자식은 끝내지 않고 보고만 한다.
fn survivors(recorded: &[(u32, u64)], launchers: &[Launcher]) -> Vec<(u32, u64, &'static str)> {
    let until = Instant::now() + REAP;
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
                    stop_same(pid, created);
                }
            }
            return left;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// stage 사건을 읽은 직후(무작위 지연 뒤) Host를 끝내고 잔존을 본다. Host가 그 전에 이미 끝났으면 false.
fn kill_at(stage: &str, delay: Duration) -> bool {
    let mut child = host("lifecycle-fault", Stdio::null(), Stdio::piped());
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(event) = parse_stage_line(&line) {
                let _ = tx.send(event);
            }
        }
    });
    let until = Instant::now() + HARNESS;
    let mut seen: Vec<(u32, u64)> = Vec::new();
    let mut launchers: Vec<Launcher> = Vec::new();
    let reached = loop {
        let left = until.saturating_duration_since(Instant::now());
        let Ok((name, procs)) = rx.recv_timeout(left) else {
            break false;
        };
        // 단계 사건마다 launcher가 첫 항목이다(stage 순서: launcher, worker).
        if let Some(&(pid, created)) = procs.first()
            && !launchers.iter().any(|l| (l.0, l.1) == (pid, created))
        {
            // 기록할 때 열어 같은 생성 시각인지 확인한 핸들만 남긴다(나중의 종료 시각 조회용).
            let handle = open(pid, OBSERVE)
                .ok()
                .flatten()
                .filter(|h| state(h).is_ok_and(|(start, _)| start == created));
            launchers.push((pid, created, handle));
        }
        for p in procs {
            if !seen.contains(&p) {
                seen.push(p);
            }
        }
        if name == stage {
            break true;
        }
    };
    thread::sleep(delay);
    let alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    let left = survivors(&seen, &launchers);
    assert!(
        left.is_empty() && seen.iter().all(|(_, created)| *created != 0),
        "{stage}+{delay:?}: recorded processes {seen:?}, left after the {REAP:?} reap deadline {left:?}"
    );
    assert!(
        reached,
        "stage {stage} was not reported within the harness cap"
    );
    alive
}

/// lifecycle-fault(plan-5 B-03b 6, N-05·N-07). 독립 controller가 conformance Host의 stderr 단계 사건 하나를 읽은
/// 직후 Host를 끝내고, 기록된 PID와 기록된 launcher의 자식이 같은 생성 시각으로 회수 deadline 안에 모두 사라졌는지
/// 본다. launcher 내부 창(SDK spawn 전후)은 launcher 생성 뒤 짧은 무작위 지연의 표본으로만 관측하므로 정확한 주입은
/// BLOCKED이고, 그래서 이 시험은 잔존이 없어도 PASS로 끝나지 않는다(E-06). Host가 kill 전에 끝난 표본도 관측되지
/// 않은 것으로 센다.
#[test]
#[ignore = "creates and kills Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn lifecycle_fault() {
    let _one = opt_in();
    let mut plan: Vec<(&str, Duration)> = STAGES.iter().map(|s| (*s, Duration::ZERO)).collect();
    plan.extend((0..LAUNCHER_SAMPLES).map(|_| {
        let jitter = RandomState::new().build_hasher().finish() % 50;
        (STAGES[0], Duration::from_millis(jitter))
    }));
    let mut blocked = vec!["precise fault injection inside the launcher window".to_owned()];
    for (stage, delay) in plan {
        if !kill_at(stage, delay) {
            blocked.push(format!("{stage}+{delay:?}: Host exited before the kill"));
        }
    }
    panic!("lifecycle-fault: no survivors, but BLOCKED sub-items remain: {blocked:?}");
}

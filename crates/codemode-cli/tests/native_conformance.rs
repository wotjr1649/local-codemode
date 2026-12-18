//! C-09 Native conformance: 실제 Job·launcher·Worker를 만드므로 기본 실행에서 빠진다.
//! `--ignored`와 CODEMODE_NATIVE_CONFORMANCE=1이 함께 있어야 돌며, 미지원 Host에서는 CLI가 probe 판정으로
//! 아무것도 만들기 전에 거부한다(그 경우 이 테스트는 실패이고 PASS가 아니다).
//! 대상은 C-05 Release 산출물이며 case는 한 번에 하나씩, harness 상한 30초(cancel-timeout fixture 셋은 120초,
//! lifecycle-fault controller는 330초)로 돈다.
//! ipc-handles 비격리 대조군과 lifecycle-fault controller는 C-09 case(`ipc-handles`·`lifecycle-fault`) 안의 고정
//! 코드다(plan §2-20 e·f). 이 파일은 C-09를 부르는 개발 편의 래퍼일 뿐이며 증거 기준은 C-09 Release 보고서다(spec §9).
//! shortcut: the recorded C-09 command is the official run path and this file is a convenience wrapper.
#![cfg(windows)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const OPT_IN: &str = "CODEMODE_NATIVE_CONFORMANCE";
const HARNESS: Duration = Duration::from_secs(30);
/// cancel-timeout: fixture 셋(cancel-timeout·cancel-user·timeout-ignore)을 한 case에서 차례로 돈다(plan §2-22 g).
const CANCEL_CAP: Duration = Duration::from_secs(120);
/// lifecycle-fault controller: longer than 8 Host runs x (harness 30 s + reclaim 5 s).
const LIFECYCLE_CAP: Duration = Duration::from_secs(330);
const RELEASE: &str = "target/x86_64-pc-windows-msvc/release/codemode.exe";
const MANIFEST: &str = ".local/config/native-fixtures.json";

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
fn wait(child: &mut Child, what: &str, cap: Duration) -> ExitStatus {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if started.elapsed() > cap {
            let _ = child.kill();
            let _ = child.wait();
            panic!("harness cap of {cap:?} reached for {what}");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn conformance(case: &str) {
    conformance_within(case, HARNESS);
}

fn conformance_within(case: &str, cap: Duration) {
    let _one = opt_in();
    let mut child = host(case, Stdio::piped(), Stdio::null());
    let mut stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let status = wait(&mut child, case, cap);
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
    conformance_within("cancel-timeout", CANCEL_CAP);
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn ipc_handles() {
    conformance("ipc-handles");
}

/// lifecycle-fault(plan §2-20 f): controller는 C-09 `lifecycle-fault` case 안의 고정 코드다. Host 8회라 상한이 길다.
/// launcher 내부 창의 정확한 주입은 늘 blocked이므로 이 래퍼는 matched로 끝나지 않는다(E-06).
#[test]
#[ignore = "creates and kills Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn lifecycle_fault() {
    conformance_within("lifecycle-fault", LIFECYCLE_CAP);
}

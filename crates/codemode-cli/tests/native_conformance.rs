//! C-09 Native conformance: 실제 Job·launcher·Worker를 만드므로 기본 실행에서 빠진다.
//! `--ignored`와 CODEMODE_NATIVE_CONFORMANCE=1이 함께 있어야 돌며, 미지원 Host에서는 CLI가 probe 판정으로
//! 아무것도 만들기 전에 거부한다(그 경우 이 테스트는 실패이고 PASS가 아니다).
//! 대상은 C-05 Release 산출물이며 case는 한 번에 하나씩, harness 상한 30초로 돈다.
//! shortcut: jobrun --timeout 60을 거치지 않는다. 기록된 C-09 명령이 정식 실행 경로이고 이 파일은 편의 wrapper다.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const OPT_IN: &str = "CODEMODE_NATIVE_CONFORMANCE";
const HARNESS: Duration = Duration::from_secs(30);
const RELEASE: &str = "target/x86_64-pc-windows-msvc/release/codemode.exe";
const MANIFEST: &str = ".local/config/native-fixtures.json";

/// plan §7: 승인된 case 하나만 실행한다.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn conformance(case: &str) {
    if std::env::var(OPT_IN).as_deref() != Ok("1") {
        panic!("{OPT_IN}=1 is required; this run is NOT_RUN, not PASS");
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let exe = root.join(RELEASE);
    assert!(
        exe.is_file(),
        "build the C-05 release first: {}",
        exe.display()
    );
    let mut child = Command::new(exe)
        .args(["conformance", "--case", case, "--manifest", MANIFEST])
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > HARNESS {
            let _ = child.kill();
            let _ = child.wait();
            panic!("harness cap of 30 s reached for case {case}");
        }
        thread::sleep(Duration::from_millis(50));
    };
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
fn budget() {
    conformance("budget");
}

#[test]
#[ignore = "creates Native processes; needs --ignored and CODEMODE_NATIVE_CONFORMANCE=1"]
fn cancel_timeout() {
    conformance("cancel-timeout");
}

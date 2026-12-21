use std::process::ExitCode;

#[cfg(windows)]
mod broker;
#[cfg(windows)]
mod conformance;
mod doctor;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod latch;
/// plan §2-29 c: Host 비격리 대조가 Worker 시도와 같은 OS 호출을 쓰도록 Worker의 선언 파일을 그대로 포함한다.
#[cfg(windows)]
#[path = "../../codemode-worker/src/net_os.rs"]
mod net_os;
#[cfg(windows)]
mod relay;
#[cfg(windows)]
mod run_code;
#[cfg(windows)]
mod webclient;

fn main() -> ExitCode {
    // plan §2-25 b: 다른 어떤 일보다 먼저(모든 하위 명령) Host 토큰을 보고, 상승·고권한이면 강등한 자식만 돈다.
    #[cfg(windows)]
    {
        use codemode_sandbox::windows::demote::{Outcome, entry, exit_code};
        match entry() {
            Outcome::Continue => {}
            Outcome::Exit(code) => std::process::exit(exit_code(code)),
            Outcome::Refused(reason) => {
                eprintln!("PolicyNotEnforceable: {reason}");
                return ExitCode::from(codemode_sandbox::windows::launcher::EXIT_NOT_ENFORCEABLE);
            }
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // plan §2-26 a: Host(launcher 모드 밖 모든 하위 명령)는 콘솔 제어 처리기를 먼저 설치한다. 못 하면 거부다.
    #[cfg(windows)]
    let host = args.first().map(String::as_str) != Some(codemode_sandbox::windows::launcher::MODE);
    #[cfg(windows)]
    if host && codemode_sandbox::windows::control::install().is_err() {
        eprintln!("PolicyNotEnforceable: console control handler unavailable");
        return ExitCode::from(codemode_sandbox::windows::launcher::EXIT_NOT_ENFORCEABLE);
    }
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = match argv.as_slice() {
        ["doctor", "--json"] => doctor::run(),
        #[cfg(windows)]
        [word, ..] if install::is_command(word) => install::main(&argv),
        #[cfg(windows)]
        ["conformance", "--case", case, "--manifest", manifest] => conformance::run(case, manifest),
        #[cfg(windows)]
        ["run-code", "--code", file] => held(|| run_code::run(file)),
        #[cfg(windows)]
        ["relay"] => held(relay::run),
        #[cfg(windows)]
        [
            codemode_sandbox::windows::launcher::MODE,
            run_id,
            list_sha256,
        ] => codemode_sandbox::windows::launcher::run(run_id, list_sha256, false),
        #[cfg(windows)]
        [
            codemode_sandbox::windows::launcher::MODE,
            run_id,
            list_sha256,
            codemode_sandbox::windows::launcher::READONLY_TEST,
        ] => codemode_sandbox::windows::launcher::run(run_id, list_sha256, true),
        _ => {
            eprintln!(
                "usage: codemode doctor --json\n       codemode conformance --case ID --manifest PATH\n       codemode run-code --code FILE\n       codemode relay\n       codemode install [--version vX.Y.Z | --release-json FILE] [--no-provenance]\n       codemode update\n       codemode uninstall [--purge [--yes]]"
            );
            ExitCode::from(2)
        }
    };
    // 안전 지점: 신호를 받았고 진행 중 실행이 없으면 고정 코드(STATUS_CONTROL_C_EXIT)로 끝낸다.
    #[cfg(windows)]
    if host {
        codemode_sandbox::windows::control::exit_if_signalled();
    }
    code
}

/// install-layout S4: a command that starts other images holds its installed version directory for its whole run, so
/// no sweep or uninstall can remove it, and refuses from a displaced directory before settings or policy are read.
#[cfg(windows)]
fn held(run: impl FnOnce() -> ExitCode) -> ExitCode {
    match codemode_sandbox::windows::hold_own_version_dir() {
        Ok(hold) => {
            let code = run();
            drop(hold);
            code
        }
        Err(reason) => {
            eprintln!("PolicyNotEnforceable: {reason}");
            ExitCode::from(codemode_sandbox::windows::launcher::EXIT_NOT_ENFORCEABLE)
        }
    }
}

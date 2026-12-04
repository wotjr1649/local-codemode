#![cfg_attr(windows, windows_subsystem = "windows")]

use codemode_protocol::ErrorCode;
use std::process::ExitCode;

#[cfg(windows)]
mod mitigation;

fn main() -> ExitCode {
    let error = ErrorCode::VerificationFailed;
    // 프레임을 읽기 전에 적용한다(D-3). 실패하면 아무것도 읽지 않고 끝낸다.
    #[cfg(windows)]
    if let Err(cause) = mitigation::apply() {
        eprintln!("{error:?}: 이미지 로딩 완화를 적용하지 못했습니다: {cause}");
        return ExitCode::FAILURE;
    }
    eprintln!("{error:?}: 전용 IPC와 격리 감독이 구현되기 전에는 Worker를 실행할 수 없습니다.");
    ExitCode::FAILURE
}

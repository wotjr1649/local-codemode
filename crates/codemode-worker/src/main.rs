use codemode_protocol::ErrorCode;
use std::process::ExitCode;

fn main() -> ExitCode {
    let error = ErrorCode::VerificationFailed;
    eprintln!("{error:?}: 전용 IPC와 격리 감독이 구현되기 전에는 Worker를 실행할 수 없습니다.");
    ExitCode::FAILURE
}

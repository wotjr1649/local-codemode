use std::process::ExitCode;

fn main() -> ExitCode {
    let error: codemode_protocol::ErrorCode = codemode_sandbox::unavailable_reason();
    eprintln!("{error:?}: Native 백엔드가 아직 구현되지 않았습니다.");
    ExitCode::FAILURE
}

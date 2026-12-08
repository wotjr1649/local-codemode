use std::process::ExitCode;

#[cfg(windows)]
mod conformance;
mod doctor;
#[cfg(windows)]
mod latch;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["doctor", "--json"] => doctor::run(),
        #[cfg(windows)]
        ["conformance", "--case", case, "--manifest", manifest] => conformance::run(case, manifest),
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
                "usage: codemode doctor --json\n       codemode conformance --case ID --manifest PATH"
            );
            ExitCode::from(2)
        }
    }
}

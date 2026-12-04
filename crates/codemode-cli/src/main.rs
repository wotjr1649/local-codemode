use std::process::ExitCode;

#[cfg(windows)]
mod conformance;
mod doctor;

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
        [codemode_sandbox::windows::launcher::MODE, run_id] => {
            codemode_sandbox::windows::launcher::run(run_id, false)
        }
        #[cfg(windows)]
        [
            codemode_sandbox::windows::launcher::MODE,
            run_id,
            codemode_sandbox::windows::launcher::READONLY_TEST,
        ] => codemode_sandbox::windows::launcher::run(run_id, true),
        _ => {
            eprintln!(
                "usage: codemode doctor --json\n       codemode conformance --case ID --manifest PATH"
            );
            ExitCode::from(2)
        }
    }
}

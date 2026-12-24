//! Fixed synthetic MCP server used by the Gateway's Broker path and tests.

use std::process::ExitCode;

use codemode_synth_server::{parse_args, serve};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["doctor", "--json"] {
        return stand_in_core();
    }
    let Some(options) = parse_args(&args) else {
        eprintln!(
            "codemode-synth-server: the accepted arguments are --legacy-only, --delay-ms <0..5000>, --shift <0..7> and --held-out"
        );
        return ExitCode::from(2);
    };
    let Ok(server) = serve(options, tokio::io::stdin(), tokio::io::stdout()).await else {
        return ExitCode::FAILURE;
    };
    match server.waiting().await {
        Ok(_) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// A test stand-in for the core's `doctor --json` (S9), reached only when a test copies this binary as `codemode.exe`
/// and writes `stand-in-core.txt` beside it: the first line is the mode, the rest the reply. `print` prints the rest,
/// `hang` never answers and `flood` never stops writing. It starts no server and reads nothing else.
fn stand_in_core() -> ExitCode {
    use std::io::Write;
    let script = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::read_to_string(exe.with_file_name("stand-in-core.txt")).ok())
        .unwrap_or_default();
    let (mode, reply) = script.split_once('\n').unwrap_or((script.as_str(), ""));
    match mode {
        "print" => {
            print!("{reply}");
            ExitCode::SUCCESS
        }
        "hang" => loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        },
        "flood" => {
            let chunk = [b'x'; 4096];
            let mut out = std::io::stdout().lock();
            while out.write_all(&chunk).is_ok() {}
            ExitCode::FAILURE
        }
        _ => ExitCode::from(2),
    }
}

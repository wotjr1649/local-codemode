//! Fixed synthetic MCP server used by the Gateway's Broker path and tests.

use std::process::ExitCode;

use codemode_synth_server::{Synth, parse_args};
use rmcp::ServiceExt;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(legacy_only) = parse_args(&args) else {
        eprintln!("codemode-synth-server: the only accepted argument is --legacy-only");
        return ExitCode::from(2);
    };
    let Ok(server) = Synth::new(legacy_only)
        .serve((tokio::io::stdin(), tokio::io::stdout()))
        .await
    else {
        return ExitCode::FAILURE;
    };
    match server.waiting().await {
        Ok(_) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

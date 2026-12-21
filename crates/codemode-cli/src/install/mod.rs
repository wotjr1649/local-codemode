//! `codemode install`, `update` and `uninstall` (install-layout S3, S4). They create no Worker. Downloads,
//! provenance and the child processes sit behind [`Release`]; every other OS edge sits behind [`Machine`], so tests
//! drive the whole order on their own roots.

mod args;
mod edges;
mod env;
mod files;
mod flow;
mod guard;
mod manifest;
mod net;
mod online;
mod sweep;
#[cfg(test)]
mod tests;
mod uninstall;

use std::path::PathBuf;
use std::process::ExitCode;

pub use args::is_command;
use args::{Command, USAGE_LINE};
use edges::{Child, Machine, Release};
pub use env::doctor_json;
use manifest::Target;

/// Exit codes, as the v0.2.0 installer had them.
pub const ERROR: u8 = 1;
pub const USAGE: u8 = 2;
/// OS, core or environment refused.
pub const REFUSED: u8 = 3;
pub const BUSY: u8 = 4;
/// Verification failed.
pub const VERIFY: u8 = 5;

/// A stopped run: its exit code, a closed identifier and a closed detail (never file content or an OS message).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stop {
    pub code: u8,
    pub id: &'static str,
    pub detail: String,
}

impl Stop {
    pub fn new(code: u8, id: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            id,
            detail: detail.into(),
        }
    }

    /// The one stderr line of the stop.
    pub fn line(&self) -> String {
        if self.detail.is_empty() {
            format!("codemode: {}", self.id)
        } else {
            format!("codemode: {}: {}", self.id, self.detail)
        }
    }
}

/// The two roots of a run: `LA` (`<Known Folder LocalAppData>\local-codemode`) and `S`
/// (`<Known Folder Profile>\.local-codemode`). Only [`env::roots`] builds them in the product; tests pass their own.
#[derive(Clone, Debug)]
pub struct Roots {
    pub la: PathBuf,
    pub state: PathBuf,
}

/// The entry of the three commands.
pub fn main(args: &[&str]) -> ExitCode {
    let Some(command) = args::parse(args) else {
        eprintln!("{USAGE_LINE}");
        return ExitCode::from(USAGE);
    };
    let mut machine = edges::Host;
    let code = match env::roots() {
        Ok(roots) => run(
            &command,
            &roots,
            &mut machine,
            &mut online::Online::new(&roots.la),
        ),
        Err(stop) => {
            machine.warn(&stop.line());
            stop.code
        }
    };
    ExitCode::from(code)
}

/// One command on the given roots and edges; the exit code.
fn run(command: &Command, roots: &Roots, m: &mut impl Machine, r: &mut impl Release) -> u8 {
    let result = match command {
        Command::Install(request) => flow::install(request, roots, m, r),
        Command::Uninstall { purge, yes } => uninstall::run(*purge, *yes, roots, m),
    };
    match result {
        Ok(()) => 0,
        Err(stop) => {
            m.warn(&stop.line());
            stop.code
        }
    }
}

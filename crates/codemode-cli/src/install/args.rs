//! The command forms (S3). Anything else is a usage error (exit 2) before any root is read.

use std::path::PathBuf;

use codemode_sandbox::windows::is_version;

pub const USAGE_LINE: &str = "usage: codemode install [--version vX.Y.Z | --release-json FILE] [--no-provenance]\n       codemode update\n       codemode uninstall [--purge [--yes]]";

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Request {
    /// `update`: the latest release, with an existing install required.
    pub update: bool,
    /// The version of `--version vX.Y.Z`, without its `v`.
    pub version: Option<String>,
    pub release_json: Option<PathBuf>,
    pub no_provenance: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Install(Request),
    Uninstall { purge: bool, yes: bool },
}

pub fn is_command(word: &str) -> bool {
    matches!(word, "install" | "update" | "uninstall")
}

pub fn parse(args: &[&str]) -> Option<Command> {
    let (command, rest) = args.split_first()?;
    match *command {
        "install" => install(rest).map(Command::Install),
        "update" => rest.is_empty().then(|| {
            Command::Install(Request {
                update: true,
                ..Request::default()
            })
        }),
        "uninstall" => match rest {
            [] => Some((false, false)),
            ["--purge"] => Some((true, false)),
            ["--purge", "--yes"] | ["--yes", "--purge"] => Some((true, true)),
            _ => None,
        }
        .map(|(purge, yes)| Command::Uninstall { purge, yes }),
        _ => None,
    }
}

/// Each flag at most once; `--version` and `--release-json` exclude each other.
fn install(rest: &[&str]) -> Option<Request> {
    let mut request = Request::default();
    let mut words = rest.iter();
    while let Some(flag) = words.next() {
        let chosen = request.version.is_some() || request.release_json.is_some();
        match *flag {
            "--version" if !chosen => {
                let version = words.next()?.strip_prefix('v').filter(|v| is_version(v))?;
                request.version = Some(version.to_owned());
            }
            "--release-json" if !chosen => {
                request.release_json = Some(PathBuf::from(words.next()?));
            }
            "--no-provenance" if !request.no_provenance => request.no_provenance = true,
            _ => return None,
        }
    }
    Some(request)
}

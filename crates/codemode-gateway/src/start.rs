//! R3: launch arguments, start errors, the environment hint table and the expected client names.

use std::fmt;

use crate::settings::{Host, Mode};

/// The Code Mode hint variable, read once at start (R3).
pub const HINT_VAR: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";

/// The one stderr line of a version 3 start whose effective mode G meets `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` (I8).
pub const HINT_WARNING: &str = "codemode-gateway: warning: CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1 with mode G; remove that variable from the shell environment or the Claude Code user settings, or set the mode to H";

/// A refused start. Each variant has one fixed name; the settings variants carry their reason in a [`Refusal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    Usage,
    InstallDir,
    SettingsUnreadable,
    SettingsTooLarge,
    SettingsMalformed,
    SettingsDuplicate,
    SettingsInvalid,
}

impl StartError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Usage => {
                "codemode-gateway: bad arguments; run exactly 'serve [--host claude-code|codex]', 'doctor [--host claude-code|codex]', 'setup' or 'version'"
            }
            Self::InstallDir => {
                "codemode-gateway: cannot resolve the directory of the running executable; run the installed binary from a plain path"
            }
            Self::SettingsUnreadable
            | Self::SettingsTooLarge
            | Self::SettingsMalformed
            | Self::SettingsDuplicate
            | Self::SettingsInvalid => "codemode-gateway: settings invalid",
        }
    }

    /// The closed name that `doctor` reports for a root or settings error.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Usage => "Usage",
            Self::InstallDir => "InstallDir",
            Self::SettingsUnreadable => "SettingsUnreadable",
            Self::SettingsTooLarge => "SettingsTooLarge",
            Self::SettingsMalformed => "SettingsMalformed",
            Self::SettingsDuplicate => "SettingsDuplicate",
            Self::SettingsInvalid => "SettingsInvalid",
        }
    }
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for StartError {}

/// A refused start with its optional settings reason. The reason is built only from closed templates and numbers: it
/// never holds a value, a key, an argument or an OS message of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub error: StartError,
    pub detail: Option<String>,
}

impl Refusal {
    pub fn settings(error: StartError, detail: impl Into<String>) -> Self {
        Self {
            error,
            detail: Some(detail.into()),
        }
    }

    /// The one stderr line of a refused start.
    pub fn line(&self) -> String {
        match &self.detail {
            Some(detail) => format!("codemode-gateway: settings invalid: {detail}"),
            None => self.error.message().to_owned(),
        }
    }
}

impl From<StartError> for Refusal {
    fn from(error: StartError) -> Self {
        Self {
            error,
            detail: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Serve,
    Doctor,
    /// S3: check the installed layout and the OS, and create the default settings file when there is none.
    Setup,
    /// S4: print the Gateway's own version.
    Version,
}

/// The record label of a start (§10.11): the `--host` value or `default`.
pub const fn label(host: Option<Host>) -> &'static str {
    match host {
        Some(host) => host_name(host),
        None => "default",
    }
}

pub const fn host_name(host: Host) -> &'static str {
    match host {
        Host::ClaudeCode => "claude-code",
        Host::Codex => "codex",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    pub command: Command,
    /// The `--host` value; None without it.
    pub host: Option<Host>,
}

/// Parses the arguments after the program name: `serve` or `doctor`, alone or with one `--host claude-code|codex`.
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> Result<Args, StartError> {
    let (cmd, rest) = args.split_first().ok_or(StartError::Usage)?;
    let command = match cmd.as_ref() {
        "serve" => Command::Serve,
        "doctor" => Command::Doctor,
        // `setup` and `version` take no other argument.
        "setup" | "version" if rest.is_empty() => {
            let command = if cmd.as_ref() == "setup" {
                Command::Setup
            } else {
                Command::Version
            };
            return Ok(Args {
                command,
                host: None,
            });
        }
        _ => return Err(StartError::Usage),
    };
    let host = match rest {
        [] => None,
        [flag, value] => match (flag.as_ref(), value.as_ref()) {
            ("--host", "claude-code") => Some(Host::ClaudeCode),
            ("--host", "codex") => Some(Host::Codex),
            _ => return Err(StartError::Usage),
        },
        _ => return Err(StartError::Usage),
    };
    Ok(Args { command, host })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintResult {
    Contradiction,
    Match,
    Unverified,
}

impl HintResult {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contradiction => "contradiction",
            Self::Match => "match",
            Self::Unverified => "UNVERIFIED",
        }
    }
}

/// The R3 hint table; value is `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` (None when absent or not Unicode).
pub fn check_hint(mode: Mode, value: Option<&str>) -> HintResult {
    match (mode, value) {
        (Mode::G, Some("1")) => HintResult::Contradiction,
        (Mode::G, Some("0")) | (Mode::H, Some("1")) => HintResult::Match,
        _ => HintResult::Unverified,
    }
}

/// The Host a client name selects (S2): exact and case-sensitive; any other name or none is no Host (`default`).
pub fn host_of_client(name: Option<&str>) -> Option<Host> {
    [Host::ClaudeCode, Host::Codex]
        .into_iter()
        .find(|h| Some(expected_client_name(*h)) == name)
}

/// The client name of a first Host line (S2): the `initialize` `clientInfo.name`, else the name in the request's
/// 2026-07-28 client identity. Nothing else in the line is read.
pub fn client_name_of(line: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let at = if value.get("method").and_then(serde_json::Value::as_str) == Some("initialize") {
        "/params/clientInfo/name".to_owned()
    } else {
        let key = crate::server::CLIENT_INFO_KEY
            .replace('~', "~0")
            .replace('/', "~1");
        format!("/params/_meta/{key}/name")
    };
    value.pointer(&at)?.as_str().map(str::to_owned)
}

/// S8: the version the plugin expects, from `<root>\expected-version`: one line of at most 16 bytes in `X.Y.Z` form
/// (an optional final newline). Anything else, a missing file or an unreadable one is None; it selects no policy.
pub fn expected_version(root: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(root.join("expected-version"))
        .ok()?
        .take(17)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut parts = text.split('.');
    let numeric =
        |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    (bytes.len() <= 16
        && numeric(parts.next())
        && numeric(parts.next())
        && numeric(parts.next())
        && parts.next().is_none())
    .then(|| text.to_owned())
}

/// The one stderr line of a start whose version differs from the plugin's expected one (S8).
pub fn version_notice(own: &str, expected: &str) -> String {
    format!(
        "codemode-gateway: version {own} differs from the version the plugin expects ({expected}); close Host sessions and run install.ps1 -Action Update"
    )
}

pub const fn expected_client_name(host: Host) -> &'static str {
    match host {
        Host::ClaudeCode => "claude-code",
        Host::Codex => "codex-mcp-client",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(forms: &[&str]) -> Result<Args, StartError> {
        parse_args(forms)
    }

    #[test]
    fn args_accept_only_the_forms() {
        let serve = |host| Args {
            command: Command::Serve,
            host,
        };
        assert_eq!(args(&["serve"]), Ok(serve(None)));
        assert_eq!(
            args(&["serve", "--host", "claude-code"]),
            Ok(serve(Some(Host::ClaudeCode)))
        );
        assert_eq!(
            args(&["serve", "--host", "codex"]),
            Ok(serve(Some(Host::Codex)))
        );
        assert_eq!(
            args(&["doctor"]).unwrap(),
            Args {
                command: Command::Doctor,
                host: None
            }
        );
        assert_eq!(
            args(&["doctor", "--host", "codex"]).unwrap().command,
            Command::Doctor
        );
        for (word, command) in [("setup", Command::Setup), ("version", Command::Version)] {
            assert_eq!(
                args(&[word]),
                Ok(Args {
                    command,
                    host: None
                })
            );
        }
        let bad: [&[&str]; 25] = [
            &["setup", "--host", "codex"],
            &["setup", "x"],
            &["version", "x"],
            &[],
            &["--host", "codex"],
            &["serve", "--host"],
            &["serve", "--profile"],
            &["serve", "--host", "codex", "--host", "codex"],
            &["serve", "--host", "codex", "--profile", "a"],
            &["serve", "--profile", "a", "--host", "codex"],
            &["serve", "--profile", "a", "--profile", "a"],
            &["serve", "--host", "codex", "x"],
            &["serve", "--host=codex"],
            &["serve", "--host", "Codex"],
            &["serve", "--host", "codex-mcp-client"],
            &["serve", "--host", ""],
            &["serve", "--profile=a"],
            &["serve", "--mode", "a"],
            &["run", "--profile", "a"],
            &["--profile", "a", "serve"],
            &["serve", "--profile", "A"],
            &["serve", "--profile", ""],
            &["serve", "--profile", "a b"],
            &["serve", "x"],
            &["doctor", "--host", "codex", "extra"],
        ];
        for b in bad {
            assert_eq!(parse_args(b), Err(StartError::Usage), "{b:?}");
        }
        assert!(!StartError::Usage.message().contains("--profile"));
    }

    /// S9: `--profile` is the existing usage error for both commands, with any name.
    #[test]
    fn profile_is_a_usage_error() {
        for command in ["serve", "doctor"] {
            for name in ["cc-g", "x", "default", "codex"] {
                assert_eq!(
                    parse_args(&[command, "--profile", name]),
                    Err(StartError::Usage),
                    "{command} {name}"
                );
            }
        }
        let usage = StartError::Usage.message();
        assert!(!usage.contains("--profile") && !usage.contains("profile"));
        assert_eq!(StartError::Usage.name(), "Usage");
    }

    #[test]
    fn labels_are_the_selected_name() {
        assert_eq!(label(None), "default");
        assert_eq!(label(Some(Host::ClaudeCode)), "claude-code");
        assert_eq!(label(Some(Host::Codex)), "codex");
        for label in ["default", "claude-code", "codex"] {
            assert!(crate::settings::valid_name(label));
        }
    }

    #[test]
    fn hint_table_rows() {
        use HintResult::*;
        let rows = [
            (Mode::G, Some("1"), Contradiction),
            (Mode::G, Some("0"), Match),
            (Mode::G, None, Unverified),
            (Mode::G, Some("true"), Unverified),
            (Mode::G, Some(""), Unverified),
            (Mode::H, Some("1"), Match),
            (Mode::H, Some("0"), Unverified),
            (Mode::H, None, Unverified),
            (Mode::H, Some("2"), Unverified),
        ];
        for (m, v, want) in rows {
            assert_eq!(check_hint(m, v), want, "{m:?} {v:?}");
        }
        assert!(HINT_WARNING.contains(HINT_VAR) && !HINT_WARNING.contains('\n'));
    }

    #[test]
    fn messages_are_fixed_single_lines() {
        for e in [
            StartError::Usage,
            StartError::InstallDir,
            StartError::SettingsUnreadable,
            StartError::SettingsTooLarge,
            StartError::SettingsMalformed,
            StartError::SettingsDuplicate,
            StartError::SettingsInvalid,
        ] {
            assert!(!e.to_string().contains('\n'));
            assert!(!Refusal::from(e).line().contains('\n'));
            assert!(!e.name().is_empty());
        }
        assert_eq!(
            Refusal::settings(StartError::SettingsInvalid, "missing member at $.version").line(),
            "codemode-gateway: settings invalid: missing member at $.version"
        );
    }

    /// S2: the exact, case-sensitive client-name map and the first-line identity.
    #[test]
    fn host_rows() {
        for (name, want) in [
            (Some("claude-code"), Some(Host::ClaudeCode)),
            (Some("codex-mcp-client"), Some(Host::Codex)),
            (Some("Codex"), None),
            (Some("codex"), None),
            (Some("claude-code "), None),
            (Some(""), None),
            (None, None),
        ] {
            assert_eq!(host_of_client(name), want, "{name:?}");
        }
        let init = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"codex-mcp-client","version":"1"}}}"#;
        assert_eq!(client_name_of(init).as_deref(), Some("codex-mcp-client"));
        let modern = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/clientInfo":{"name":"claude-code","version":"1"}}}}"#;
        assert_eq!(client_name_of(modern).as_deref(), Some("claude-code"));
        for line in [
            &b"not json"[..],
            br#"{"method":"tools/list","params":{}}"#,
            br#"{"method":"initialize","params":{"clientInfo":{"name":1}}}"#,
        ] {
            assert_eq!(client_name_of(line), None);
        }
    }

    /// S8: the expected-version file is one line of at most 16 bytes in `X.Y.Z` form; anything else is ignored.
    #[test]
    fn expected_version_rows() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/gateway/test-roots/expected-version-unit");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(expected_version(&dir), None, "no file");
        for (bytes, want) in [
            (&b"0.1.0\n"[..], Some("0.1.0")),
            (b"0.1.0", Some("0.1.0")),
            (b"10.20.30\n", Some("10.20.30")),
            (b"0.1\n", None),
            (b"0.1.0.1\n", None),
            (b"0.1.x\n", None),
            (b"v0.1.0\n", None),
            (b"0.1.0\r\n", None),
            (b"0.1.0\nextra\n", None),
            (b"\xEF\xBB\xBF0.1.0\n", None),
            (b"", None),
            (b"123456.123456.1234\n", None),
        ] {
            std::fs::write(dir.join("expected-version"), bytes).unwrap();
            assert_eq!(expected_version(&dir).as_deref(), want, "{bytes:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

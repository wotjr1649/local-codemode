//! R3: launch arguments, start errors, the environment hint table and the client identity check.

use std::fmt;

use crate::settings::{Host, Mode, valid_name};

/// The only environment variable the Gateway reads, once at start (R3).
pub const HINT_VAR: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";

/// The one stderr line of a version 3 start whose effective mode G meets `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` (I8).
pub const HINT_WARNING: &str = "codemode-gateway: warning: CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1 with mode G; remove that variable from the shell environment or the Claude Code user settings, or set the mode to H";

/// A refused start. Each variant has one fixed name; the settings variants carry their reason in a [`Refusal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    Usage,
    UnknownProfile,
    InstallDir,
    SettingsUnreadable,
    SettingsTooLarge,
    SettingsMalformed,
    SettingsDuplicate,
    SettingsInvalid,
    HintContradiction,
}

impl StartError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Usage => {
                "codemode-gateway: bad arguments; run exactly 'serve [--host claude-code|codex]' or 'doctor [--host claude-code|codex]'"
            }
            Self::UnknownProfile => {
                "codemode-gateway: the profile is not in settings.json; fix --profile or add the profile to settings.json"
            }
            Self::InstallDir => {
                "codemode-gateway: cannot resolve the directory of the running executable; run the installed binary from a plain path"
            }
            Self::SettingsUnreadable
            | Self::SettingsTooLarge
            | Self::SettingsMalformed
            | Self::SettingsDuplicate
            | Self::SettingsInvalid => "codemode-gateway: settings invalid",
            Self::HintContradiction => {
                "codemode-gateway: profile mode G contradicts CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1; remove that variable from the shell environment or the Claude Code user settings, or change the profile to mode H"
            }
        }
    }

    /// The closed name that `doctor` reports for a root or settings error.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Usage => "Usage",
            Self::UnknownProfile => "UnknownProfile",
            Self::InstallDir => "InstallDir",
            Self::SettingsUnreadable => "SettingsUnreadable",
            Self::SettingsTooLarge => "SettingsTooLarge",
            Self::SettingsMalformed => "SettingsMalformed",
            Self::SettingsDuplicate => "SettingsDuplicate",
            Self::SettingsInvalid => "SettingsInvalid",
            Self::HintContradiction => "HintContradiction",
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
}

/// What names the settings entry of a start: a version 1 or 2 profile, or a Host (or none) for version 3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    Profile(String),
    Host(Option<Host>),
}

impl Selector {
    /// The name of the selected entry; the record label (§10.11) is the same: the profile name, the `--host` value or
    /// `default`.
    pub fn label(&self) -> &str {
        match self {
            Self::Profile(name) => name,
            Self::Host(Some(host)) => host_name(*host),
            Self::Host(None) => "default",
        }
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
    pub selector: Selector,
}

/// Parses the arguments after the program name: `serve` or `doctor`, alone or with exactly one of `--host claude-code|codex`
/// and `--profile NAME` (versions 1 and 2 only; not part of the usage line).
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> Result<Args, StartError> {
    let (cmd, rest) = args.split_first().ok_or(StartError::Usage)?;
    let command = match cmd.as_ref() {
        "serve" => Command::Serve,
        "doctor" => Command::Doctor,
        _ => return Err(StartError::Usage),
    };
    let selector = match rest {
        [] => Selector::Host(None),
        [flag, value] => match (flag.as_ref(), value.as_ref()) {
            ("--host", "claude-code") => Selector::Host(Some(Host::ClaudeCode)),
            ("--host", "codex") => Selector::Host(Some(Host::Codex)),
            ("--profile", name) if valid_name(name) => Selector::Profile(name.to_owned()),
            _ => return Err(StartError::Usage),
        },
        _ => return Err(StartError::Usage),
    };
    Ok(Args { command, selector })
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

/// serve: in a profile start (version 1 or 2) a contradiction refuses the start; in a version 3 start it proceeds
/// with its result, and the caller writes `HINT_WARNING`. The other results proceed.
pub fn enforce_hint(
    mode: Mode,
    value: Option<&str>,
    profile_start: bool,
) -> Result<HintResult, StartError> {
    match check_hint(mode, value) {
        HintResult::Contradiction if profile_start => Err(StartError::HintContradiction),
        other => Ok(other),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityCheck {
    Accept,
    Refuse,
    Unverified,
}

pub const fn expected_client_name(host: Host) -> &'static str {
    match host {
        Host::ClaudeCode => "claude-code",
        Host::Codex => "codex-mcp-client",
    }
}

/// Client identity of one request. `host` is the profile's Host of a version 1 or 2 start; a version 3 start has none
/// and never refuses a name (the record's category counts it). `name` is None when the identity is missing or
/// malformed (the caller maps both to None); a present name that differs from the Host's expected one is refused on
/// every request.
pub fn check_client_identity(
    host: Option<Host>,
    revision_requires_identity: bool,
    name: Option<&str>,
) -> IdentityCheck {
    let Some(host) = host else {
        return IdentityCheck::Accept;
    };
    match name {
        Some(n) if n == expected_client_name(host) => IdentityCheck::Accept,
        Some(_) => IdentityCheck::Refuse,
        None if revision_requires_identity => IdentityCheck::Refuse,
        None => IdentityCheck::Unverified,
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
        let serve = |selector| Args {
            command: Command::Serve,
            selector,
        };
        assert_eq!(args(&["serve"]), Ok(serve(Selector::Host(None))));
        assert_eq!(
            args(&["serve", "--host", "claude-code"]),
            Ok(serve(Selector::Host(Some(Host::ClaudeCode))))
        );
        assert_eq!(
            args(&["serve", "--host", "codex"]),
            Ok(serve(Selector::Host(Some(Host::Codex))))
        );
        assert_eq!(
            args(&["serve", "--profile", "cc-g"]),
            Ok(serve(Selector::Profile("cc-g".into())))
        );
        assert_eq!(
            args(&["doctor"]).unwrap(),
            Args {
                command: Command::Doctor,
                selector: Selector::Host(None)
            }
        );
        assert_eq!(
            args(&["doctor", "--host", "codex"]).unwrap().command,
            Command::Doctor
        );
        assert_eq!(
            args(&["doctor", "--profile", "x"]).unwrap().selector,
            Selector::Profile("x".into())
        );
        let bad: [&[&str]; 22] = [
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

    #[test]
    fn labels_are_the_selected_name() {
        assert_eq!(Selector::Host(None).label(), "default");
        assert_eq!(
            Selector::Host(Some(Host::ClaudeCode)).label(),
            "claude-code"
        );
        assert_eq!(Selector::Host(Some(Host::Codex)).label(), "codex");
        assert_eq!(Selector::Profile("cc-g".into()).label(), "cc-g");
        for label in ["default", "claude-code", "codex"] {
            assert!(valid_name(label));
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
        assert_eq!(
            enforce_hint(Mode::G, Some("1"), true),
            Err(StartError::HintContradiction)
        );
        assert_eq!(enforce_hint(Mode::G, Some("1"), false), Ok(Contradiction));
        assert_eq!(enforce_hint(Mode::G, Some("0"), true), Ok(Match));
        assert!(StartError::HintContradiction.message().contains(HINT_VAR));
        assert!(HINT_WARNING.contains(HINT_VAR) && !HINT_WARNING.contains('\n'));
    }

    #[test]
    fn identity_rows() {
        use IdentityCheck::*;
        for (host, good, bad) in [
            (Host::ClaudeCode, "claude-code", "codex-mcp-client"),
            (Host::Codex, "codex-mcp-client", "claude-code"),
        ] {
            let host = Some(host);
            for requires in [true, false] {
                assert_eq!(check_client_identity(host, requires, Some(good)), Accept);
                // A mismatch is refused on every request, also after an accepted one.
                assert_eq!(check_client_identity(host, requires, Some(bad)), Refuse);
                assert_eq!(check_client_identity(host, requires, Some("")), Refuse);
                assert_eq!(
                    check_client_identity(host, requires, Some("Claude-Code")),
                    Refuse
                );
            }
            assert_eq!(check_client_identity(host, true, None), Refuse);
            assert_eq!(check_client_identity(host, false, None), Unverified);
        }
        // A version 3 start has no Host: no name is refused.
        for name in [
            Some("claude-code"),
            Some("codex-mcp-client"),
            Some("x"),
            Some(""),
            None,
        ] {
            assert_eq!(check_client_identity(None, true, name), Accept);
        }
    }

    #[test]
    fn messages_are_fixed_single_lines() {
        for e in [
            StartError::Usage,
            StartError::UnknownProfile,
            StartError::InstallDir,
            StartError::SettingsUnreadable,
            StartError::SettingsTooLarge,
            StartError::SettingsMalformed,
            StartError::SettingsDuplicate,
            StartError::SettingsInvalid,
            StartError::HintContradiction,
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
}

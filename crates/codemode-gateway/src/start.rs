//! R3: launch arguments, start errors, the environment hint table and the client identity check.

use std::fmt;

use crate::settings::{Host, Mode, valid_name};

/// The only environment variable the Gateway reads, once at start (R3).
pub const HINT_VAR: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";

/// A refused start. Each variant has one fixed message (cause and fix) and never echoes input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    Usage,
    UnknownProfile,
    RootLayout,
    RootLink,
    SettingsMissing,
    SettingsLink,
    SettingsOrigin,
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
                "codemode-gateway: bad arguments; run exactly 'serve --profile <name>' or 'doctor --profile <name>'"
            }
            Self::UnknownProfile => {
                "codemode-gateway: the profile is not in gateway.json; fix --profile or add the profile to .local/config/gateway.json"
            }
            Self::RootLayout => {
                "codemode-gateway: the executable is not at <root>\\target\\gateway\\x86_64-pc-windows-msvc\\(release|debug)\\ of a root holding Cargo.toml and .local; run the binary built under the repository root"
            }
            Self::RootLink => {
                "codemode-gateway: a link or reparse point is on the executable or root path; run the binary from a plain path under the repository root"
            }
            Self::SettingsMissing => {
                "codemode-gateway: .local/config/gateway.json is missing or unreadable; create it under the repository root"
            }
            Self::SettingsLink => {
                "codemode-gateway: .local/config/gateway.json or its directory is a link or reparse point; replace it with a plain file"
            }
            Self::SettingsOrigin => {
                "codemode-gateway: cannot verify settings origin. Use a private, operator-controlled local installation"
            }
            Self::SettingsTooLarge => {
                "codemode-gateway: gateway.json is larger than 64 KiB; shorten it"
            }
            Self::SettingsMalformed => {
                "codemode-gateway: gateway.json is not valid JSON; fix its syntax"
            }
            Self::SettingsDuplicate => {
                "codemode-gateway: gateway.json has a duplicate key or entry; remove the duplicate"
            }
            Self::SettingsInvalid => {
                "codemode-gateway: gateway.json does not match the selected settings schema. Check the version and fields"
            }
            Self::HintContradiction => {
                "codemode-gateway: profile mode G contradicts CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1; remove that variable from the shell environment or the Claude Code user settings, or change the profile to mode H"
            }
        }
    }
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for StartError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Serve,
    Doctor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    pub command: Command,
    pub profile: String,
}

/// Parses the arguments after the program name: exactly `serve|doctor --profile <name>`.
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> Result<Args, StartError> {
    let [cmd, flag, name] = args else {
        return Err(StartError::Usage);
    };
    let command = match cmd.as_ref() {
        "serve" => Command::Serve,
        "doctor" => Command::Doctor,
        _ => return Err(StartError::Usage),
    };
    if flag.as_ref() != "--profile" || !valid_name(name.as_ref()) {
        return Err(StartError::Usage);
    }
    Ok(Args {
        command,
        profile: name.as_ref().to_owned(),
    })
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

/// serve: a contradiction refuses the start; the other results proceed.
pub fn enforce_hint(mode: Mode, value: Option<&str>) -> Result<HintResult, StartError> {
    match check_hint(mode, value) {
        HintResult::Contradiction => Err(StartError::HintContradiction),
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

/// Client identity of one request. `name` is None when the identity is missing or malformed (the caller
/// maps both to None); a present name that differs from the Host's expected one is refused on every request.
pub fn check_client_identity(
    host: Host,
    revision_requires_identity: bool,
    name: Option<&str>,
) -> IdentityCheck {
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

    #[test]
    fn args_accept_only_the_two_forms() {
        let ok = parse_args(&["serve", "--profile", "cc-g"]).unwrap();
        assert_eq!(
            ok,
            Args {
                command: Command::Serve,
                profile: "cc-g".into()
            }
        );
        assert_eq!(
            parse_args(&["doctor", "--profile", "x"]).unwrap().command,
            Command::Doctor
        );
        let bad: [&[&str]; 11] = [
            &[],
            &["serve"],
            &["serve", "--profile"],
            &["serve", "--profile", "a", "b"],
            &["serve", "--profile=a"],
            &["serve", "--mode", "a"],
            &["run", "--profile", "a"],
            &["--profile", "a", "serve"],
            &["serve", "--profile", "A"],
            &["serve", "--profile", ""],
            &["serve", "--profile", "a b"],
        ];
        for b in bad {
            assert_eq!(parse_args(b), Err(StartError::Usage), "{b:?}");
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
            enforce_hint(Mode::G, Some("1")),
            Err(StartError::HintContradiction)
        );
        assert_eq!(enforce_hint(Mode::G, Some("0")), Ok(Match));
        assert!(StartError::HintContradiction.message().contains(HINT_VAR));
    }

    #[test]
    fn identity_rows() {
        use IdentityCheck::*;
        for (host, good, bad) in [
            (Host::ClaudeCode, "claude-code", "codex-mcp-client"),
            (Host::Codex, "codex-mcp-client", "claude-code"),
        ] {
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
    }

    #[test]
    fn messages_are_fixed_single_lines() {
        for e in [
            StartError::Usage,
            StartError::UnknownProfile,
            StartError::RootLayout,
            StartError::RootLink,
            StartError::SettingsMissing,
            StartError::SettingsLink,
            StartError::SettingsOrigin,
            StartError::SettingsTooLarge,
            StartError::SettingsMalformed,
            StartError::SettingsDuplicate,
            StartError::SettingsInvalid,
            StartError::HintContradiction,
        ] {
            assert!(!e.to_string().contains('\n'));
        }
    }
}

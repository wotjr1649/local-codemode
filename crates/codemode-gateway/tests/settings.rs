//! AC-3 settings rows and AC-4 registration from settings (R2, R5).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use codemode_gateway::broker::{Decision, Principal, Registration, Target, decide};
use codemode_gateway::settings::{
    Host, MAX_SETTINGS_BYTES, Mode, RESERVED_ID, Settings, TOOL_IDS, valid_name,
};
use codemode_gateway::start::StartError;

const VALID: &str = r#"{"version":1,"profiles":{"cc-g":{"mode":"G","host":"claude-code","record":true},"cx-h":{"mode":"H","host":"codex","record":false}},"servers":[{"server_id":"synth","allow":["echo","fail"]}]}"#;

fn parse(s: &str) -> Result<Settings, StartError> {
    Settings::parse(s.as_bytes())
}

#[test]
fn valid_file_parses() {
    let s = parse(VALID).unwrap();
    assert_eq!(s.profiles.len(), 2);
    let p = s.profile("cc-g").unwrap();
    assert_eq!(
        (p.mode, p.host, p.record),
        (Mode::G, Host::ClaudeCode, true)
    );
    let p = s.profile("cx-h").unwrap();
    assert_eq!((p.mode, p.host, p.record), (Mode::H, Host::Codex, false));
    assert_eq!(s.servers.len(), 1);
    assert_eq!(s.servers[0].allow, ["echo", "fail"]);
    assert_eq!(s.profile("nope"), Err(StartError::UnknownProfile));
}

#[test]
fn empty_servers_and_empty_allow_are_valid_and_authorize_nothing() {
    for json in [
        r#"{"version":1,"profiles":{},"servers":[]}"#,
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"codex","record":false}},"servers":[]}"#,
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":[]}]}"#,
    ] {
        let s = parse(json).unwrap();
        let reg = Registration::from_settings(&s);
        let p = Principal {
            mode: Mode::G,
            host: Host::Codex,
        };
        assert_eq!(
            decide(&reg, &p, &Target::Server("synth".into())),
            Decision::Deny
        );
        assert_eq!(
            decide(&reg, &p, &Target::Tool("synth".into(), "echo".into())),
            Decision::Deny
        );
    }
}

#[test]
fn every_catalog_tool_can_be_allowed() {
    let all = TOOL_IDS
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(",");
    let json = format!(
        r#"{{"version":1,"profiles":{{}},"servers":[{{"server_id":"synth","allow":[{all}]}}]}}"#
    );
    let s = parse(&json).unwrap();
    assert_eq!(s.servers[0].allow.len(), 15);
    let reg = Registration::from_settings(&s);
    let p = Principal {
        mode: Mode::H,
        host: Host::ClaudeCode,
    };
    for t in TOOL_IDS {
        assert_eq!(
            decide(&reg, &p, &Target::Tool("synth".into(), t.into())),
            Decision::Allow
        );
    }
}

#[test]
fn schema_violations_are_refused() {
    let p = r#""profiles":{}"#;
    let sv = r#""servers":[]"#;
    let bad = [
        // version
        format!(r#"{{"version":2,{p},{sv}}}"#),
        format!(r#"{{"version":"1",{p},{sv}}}"#),
        format!(r#"{{"version":1.0,{p},{sv}}}"#),
        format!(r#"{{{p},{sv}}}"#),
        // top level shape
        format!(r#"{{"version":1,{p},{sv},"extra":1}}"#),
        format!(r#"{{"version":1,{p}}}"#),
        format!(r#"{{"version":1,"profiles":[],{sv}}}"#),
        format!(r#"{{"version":1,{p},"servers":{{}}}}"#),
        "[]".into(),
        "null".into(),
        // profile fields and values
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"codex"}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"codex","record":true,"x":1}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":{"mode":"g","host":"codex","record":true}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":{"mode":"X","host":"codex","record":true}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"other","record":true}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"codex","record":"true"}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"codex","record":null}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a":null},"servers":[]}"#.into(),
        // names
        r#"{"version":1,"profiles":{"":{"mode":"G","host":"codex","record":true}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"A":{"mode":"G","host":"codex","record":true}},"servers":[]}"#.into(),
        r#"{"version":1,"profiles":{"a_b":{"mode":"G","host":"codex","record":true}},"servers":[]}"#.into(),
        format!(r#"{{"version":1,"profiles":{{"{}":{{"mode":"G","host":"codex","record":true}}}},"servers":[]}}"#, "a".repeat(33)),
        // servers
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"other","allow":[]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"Synth","allow":[]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth"}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"allow":[]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":[],"x":1}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":"echo"}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":[1]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":["nope"]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":["Echo"]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":["*"]}]}"#.into(),
        r#"{"version":1,"profiles":{},"servers":["synth"]}"#.into(),
    ];
    for b in &bad {
        assert_eq!(parse(b), Err(StartError::SettingsInvalid), "{b}");
    }
    // A name of exactly 32 characters is the boundary that passes.
    let ok = format!(
        r#"{{"version":1,"profiles":{{"{}":{{"mode":"G","host":"codex","record":true}}}},"servers":[]}}"#,
        "a".repeat(32)
    );
    assert!(parse(&ok).is_ok());
}

#[test]
fn duplicates_are_refused_anywhere() {
    let bad = [
        // duplicate top-level keys, also with identical values
        r#"{"version":1,"version":1,"profiles":{},"servers":[]}"#,
        r#"{"version":1,"profiles":{},"profiles":{},"servers":[]}"#,
        // duplicate profile names
        r#"{"version":1,"profiles":{"a":{"mode":"G","host":"codex","record":true},"a":{"mode":"H","host":"codex","record":true}},"servers":[]}"#,
        // duplicate key inside a profile
        r#"{"version":1,"profiles":{"a":{"mode":"G","mode":"G","host":"codex","record":true}},"servers":[]}"#,
        // duplicate key inside a server entry
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":[],"allow":["echo"]}]}"#,
        // duplicate server entries
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":[]},{"server_id":"synth","allow":["echo"]}]}"#,
        // duplicate allow entries
        r#"{"version":1,"profiles":{},"servers":[{"server_id":"synth","allow":["echo","echo"]}]}"#,
        // duplicate key hidden in an ignored-looking nested value is still a duplicate
        r#"{"version":1,"profiles":{},"servers":[],"x":{"a":1,"a":2}}"#,
    ];
    for b in bad {
        assert_eq!(parse(b), Err(StartError::SettingsDuplicate), "{b}");
    }
}

#[test]
fn malformed_and_oversize_input_is_refused() {
    for b in [
        &b""[..],
        b"{",
        b"{\"version\":1,\"profiles\":{},\"servers\":[]} x",
        b"\xEF\xBB\xBF{}",
        b"\xFF",
        b"{'a':1}",
    ] {
        assert_eq!(
            Settings::parse(b),
            Err(StartError::SettingsMalformed),
            "{b:?}"
        );
    }
    // Exactly 64 KiB passes the size rule; one byte more does not.
    let head = br#"{"version":1,"profiles":{},"servers":[]"#;
    let mut at_cap = head.to_vec();
    at_cap.resize(MAX_SETTINGS_BYTES - 1, b' ');
    at_cap.push(b'}');
    assert_eq!(at_cap.len(), MAX_SETTINGS_BYTES);
    assert!(Settings::parse(&at_cap).is_ok());
    at_cap.push(b' ');
    assert_eq!(Settings::parse(&at_cap), Err(StartError::SettingsTooLarge));
    // Deeply nested input ends as malformed, never as a crash.
    let deep = format!("{}{}", "[".repeat(30_000), "]".repeat(30_000));
    assert_eq!(
        Settings::parse(deep.as_bytes()),
        Err(StartError::SettingsMalformed)
    );
}

use codemode_gateway::spawn::HoldDirectory;
#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/bounded.rs"]
mod bounded;

struct TestRoot(PrivateRoot);

impl TestRoot {
    fn new(case: &str) -> Self {
        let p = PrivateRoot::new(&format!("settings-{case}"));
        fs::create_dir_all(p.join(".local")).unwrap();
        TestRoot(p)
    }
    fn config_dir(&self) -> PathBuf {
        self.0.join(".local").join("config")
    }
    fn write(&self, bytes: &[u8]) {
        fs::create_dir_all(self.config_dir()).unwrap();
        fs::write(self.config_dir().join("gateway.json"), bytes).unwrap();
    }
}

fn junction(root: &PrivateRoot, config: bool) {
    // Only fixed, relative literals reach the command interpreter. The verified
    // parent is passed as the process cwd, never interpolated into a command.
    let (link, target) = if config {
        (r".local\config", "real-config")
    } else {
        (".local", "real-local")
    };
    let system = PathBuf::from(env!("SystemRoot"));
    assert!(system.is_absolute());
    let out = bounded::run(
        root,
        Command::new(system.join(r"System32\cmd.exe"))
            .current_dir(root)
            .args(["/D", "/V:OFF", "/C", "mklink", "/J", link, target]),
        std::time::Instant::now() + std::time::Duration::from_secs(10),
    );
    assert!(out.status.success(), "junction creation failed");
}

#[test]
fn load_reads_the_fixed_file() {
    let t = TestRoot::new("ok");
    t.write(VALID.as_bytes());
    assert_eq!(Settings::load(&t.0).unwrap(), parse(VALID).unwrap());
}

#[test]
fn load_refuses_missing_file_and_directories() {
    let t = TestRoot::new("missing");
    assert_eq!(Settings::load(&t.0), Err(StartError::SettingsMissing));
    fs::create_dir_all(t.config_dir()).unwrap();
    assert_eq!(Settings::load(&t.0), Err(StartError::SettingsMissing));
    // A directory in place of the file is not a settings file.
    fs::create_dir(t.config_dir().join("gateway.json")).unwrap();
    assert_eq!(Settings::load(&t.0), Err(StartError::SettingsMissing));
    let nolocal = TestRoot::new("nolocal");
    fs::remove_dir(nolocal.0.join(".local")).unwrap();
    assert_eq!(Settings::load(&nolocal.0), Err(StartError::SettingsMissing));
}

#[test]
fn load_refuses_oversize_file() {
    let t = TestRoot::new("oversize");
    let mut b = VALID.as_bytes().to_vec();
    b.resize(MAX_SETTINGS_BYTES + 1, b' ');
    t.write(&b);
    assert_eq!(Settings::load(&t.0), Err(StartError::SettingsTooLarge));
    b.truncate(MAX_SETTINGS_BYTES);
    t.write(&b);
    assert!(Settings::load(&t.0).is_ok());
}

#[test]
fn load_refuses_links_on_the_path() {
    // A junction in place of .local/config.
    let t = TestRoot::new("junction-dir");
    let real = t.0.join("real-config");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("gateway.json"), VALID).unwrap();
    junction(&t.0, true);
    assert_eq!(Settings::load(&t.0), Err(StartError::SettingsLink));
    fs::remove_dir(t.config_dir()).unwrap();

    // A junction in place of .local.
    let t = TestRoot::new("junction-local");
    let real = t.0.join("real-local");
    fs::create_dir_all(real.join("config")).unwrap();
    fs::write(real.join("config").join("gateway.json"), VALID).unwrap();
    fs::remove_dir(t.0.join(".local")).unwrap();
    junction(&t.0, false);
    assert_eq!(Settings::load(&t.0), Err(StartError::SettingsLink));
    fs::remove_dir(t.0.join(".local")).unwrap();

    // A file symbolic link needs a privilege some machines lack; refuse it when it can be made.
    let t = TestRoot::new("symlink-file");
    fs::create_dir_all(t.config_dir()).unwrap();
    fs::write(t.0.join("real.json"), VALID).unwrap();
    if std::os::windows::fs::symlink_file(
        t.0.join("real.json"),
        t.config_dir().join("gateway.json"),
    )
    .is_ok()
    {
        assert_eq!(Settings::load(&t.0), Err(StartError::SettingsLink));
    } else {
        eprintln!(
            "file symlink not creatable on this machine; the junction rows above cover reparse refusal"
        );
    }
}

/// m2-run-code R6, AC-4: a registration that collides with the reserved discovery ID is refused at start, whether as
/// the server ID or as a profile name, and the ID is outside the name grammar.
#[test]
fn reserved_id_is_refused() {
    assert!(!valid_name(RESERVED_ID));
    for json in [
        format!(
            r#"{{"version":1,"profiles":{{}},"servers":[{{"server_id":"{RESERVED_ID}","allow":[]}}]}}"#
        ),
        format!(
            r#"{{"version":1,"profiles":{{}},"servers":[{{"server_id":"{RESERVED_ID}","allow":["search_tools"]}}]}}"#
        ),
        format!(
            r#"{{"version":1,"profiles":{{"{RESERVED_ID}":{{"mode":"G","host":"codex","record":false}}}},"servers":[]}}"#
        ),
    ] {
        assert_eq!(parse(&json), Err(StartError::SettingsInvalid), "{json}");
    }
}

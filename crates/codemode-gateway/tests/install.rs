//! P1 installed start: the built Gateway and synth are copied by `Install` into `<root>\bin` of a private root, so the
//! state root is the private root (computed from the copy's own path). No marker file, no environment variable and no
//! real install or state is involved.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::start::StartError;
use serde_json::{Value, json};

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/bounded.rs"]
mod bounded;
use bounded::ChildOwner;
#[path = "support/install.rs"]
mod install;
use install::Install;

const BOUND: Duration = Duration::from_secs(15);

const HINT: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";

/// One bounded run of the copy with a null stdin: exit code, stdout and stderr.
fn run(install: &Install, args: &[&str]) -> (Option<i32>, String, String) {
    run_with(install, args, &[])
}

fn run_with(
    install: &Install,
    args: &[&str],
    env: &[(&str, &str)],
) -> (Option<i32>, String, String) {
    let mut command = install.command(args);
    // The nested Host variable is absent unless a test sets it.
    command.env_remove(HINT).envs(env.iter().copied());
    let out = bounded::run(&install.root, &mut command, Instant::now() + BOUND);
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn doctor(install: &Install, args: &[&str]) -> Value {
    doctor_with(install, args, &[])
}

fn doctor_with(install: &Install, args: &[&str], env: &[(&str, &str)]) -> Value {
    let mut full = vec!["doctor"];
    full.extend_from_slice(args);
    let (code, out, err) = run_with(install, &full, env);
    assert_eq!((code, err.as_str()), (Some(0), ""));
    assert_eq!(out.lines().count(), 1, "{out}");
    serde_json::from_str(&out).unwrap()
}

/// A running copy playing the Host side over its stdin and stdout.
struct Gw {
    child: ChildOwner,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Gw {
    fn serve(install: &Install, args: &[&str]) -> Self {
        Self::serve_with(install, args, &[])
    }

    fn serve_with(install: &Install, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut full = vec!["serve"];
        full.extend_from_slice(args);
        let mut child = ChildOwner(
            install
                .command(&full)
                .env_remove(HINT)
                .envs(env.iter().copied())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout.take(8 * 1024 * 1024))
                .lines()
                .map_while(Result::ok)
            {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
        }
    }

    fn send(&mut self, v: Value) {
        let w = self.stdin.as_mut().unwrap();
        writeln!(w, "{v}").unwrap();
        w.flush().unwrap();
    }

    fn recv(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(10))
            .expect("a response in time");
        serde_json::from_str(&line).unwrap()
    }

    fn initialize(&mut self, name: &str) {
        self.send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": name, "version": "2.0.0"}}}),
        );
        assert_eq!(self.recv()["result"]["protocolVersion"], "2025-11-25");
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    /// Ends the input and waits for the exit; the stderr text is left for `stderr_text`.
    fn end(&mut self) -> i32 {
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code().unwrap();
            }
            assert!(
                Instant::now() < until,
                "the Gateway did not exit within 5 s"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Gw {
    /// Everything the exited process wrote to stderr (small: the warning lines only).
    fn stderr_text(&mut self) -> String {
        let mut text = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        text
    }
}

#[test]
fn serve_starts_from_a_plain_install_dir() {
    let install = Install::new("install-plain");
    // No Cargo.toml, no .local, no settings file anywhere.
    assert!(!install.root.join("Cargo.toml").exists() && !install.root.join(".local").exists());
    assert!(!install.settings_path().exists());
    let mut gw = Gw::serve(&install, &["--host", "claude-code"]);
    gw.initialize("claude-code");
    gw.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let list = gw.recv();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["search_tools", "get_tool_definition", "run_code"],
        "{list}"
    );
    assert_eq!(gw.end(), 0);

    let d = doctor(&install, &["--host", "claude-code"]);
    assert_eq!(d["root_found"], true);
    assert_eq!(d["settings_valid"], true);
    assert_eq!(d["root_error"], Value::Null);
    assert_eq!(
        d["settings_path"],
        install
            .canonical_root()
            .join("settings.json")
            .to_str()
            .unwrap()
    );
    // No settings file: no registered server, and no `synth` or `profile` member (p4-server-registry S12).
    assert_eq!(
        (d["servers"].as_u64(), d["servers_unresolved"].as_u64()),
        (Some(0), Some(0))
    );
    let members = d.as_object().unwrap();
    assert!(!members.contains_key("synth") && !members.contains_key("profile"));
    // doctor creates nothing: only the record writer created records\.
    assert!(!install.settings_path().exists());
}

#[test]
fn a_missing_file_equals_version_3_defaults() {
    let install = Install::new("install-defaults");
    let missing = doctor(&install, &[]);
    assert_eq!(missing["settings_valid"], true);
    assert_eq!(missing["mode"], "G");
    assert_eq!(missing["settings_error"], Value::Null);
    install.write_settings(r#"{"version":3}"#);
    let written = doctor(&install, &[]);
    assert_eq!(missing, written);
    for host in ["claude-code", "codex"] {
        install.write_settings(r#"{"version":3}"#);
        let with = doctor(&install, &["--host", host]);
        assert_eq!(with["settings_valid"], true);
        std::fs::remove_file(install.settings_path()).unwrap();
        assert_eq!(with, doctor(&install, &["--host", host]));
    }
}

/// The reason `text` names at its parsed position, as the parser itself reports it.
fn parser_position(bytes: &[u8]) -> String {
    let e = serde_json::from_slice::<Value>(bytes).unwrap_err();
    format!("line {} column {}", e.line(), e.column())
}

/// The state of the settings path before a case runs.
enum Setup {
    File(Vec<u8>),
    Directory,
}

#[test]
fn each_invalid_file_gives_its_reason() {
    const CANARY: &str = "CANARY-7f3a";
    let v1 = format!(
        r#"{{"version":1,"profiles":{{"{CANARY}":{{"mode":"H","host":"codex","record":false}}}},"servers":[]}}"#
    );
    let entry = |id: &str, entry: &str| format!(r#"{{"version":3,"servers":{{"{id}":{entry}}}}}"#);
    let big = vec![b' '; 65537];
    // (settings state, extra arguments, closed name, the reason after "settings invalid: ")
    let file = |bytes: Vec<u8>| Setup::File(bytes);
    let cases: Vec<(Setup, Vec<&str>, &str, String)> = vec![
        (
            file(big),
            vec![],
            "SettingsTooLarge",
            "file is larger than 65536 bytes".into(),
        ),
        (
            file(format!(r#"{{"version": {CANARY}}}"#).into_bytes()),
            vec![],
            "SettingsMalformed",
            format!(
                "not valid JSON at {}",
                parser_position(format!(r#"{{"version": {CANARY}}}"#).as_bytes())
            ),
        ),
        (
            file(br#"{"version":3,"mode":"G","mode":"H"}"#.to_vec()),
            vec![],
            "SettingsDuplicate",
            "duplicate member at line 1 column ".into(),
        ),
        (
            file(format!(r#"{{"version":3,"{CANARY}":1}}"#).into_bytes()),
            vec![],
            "SettingsInvalid",
            "unknown member in $".into(),
        ),
        (
            file(format!(r#"{{"version":3,"hosts":{{"{CANARY}":{{}}}}}}"#).into_bytes()),
            vec![],
            "SettingsInvalid",
            "unknown member in $.hosts".into(),
        ),
        (
            file(br#"{"version":3,"mode":7}"#.to_vec()),
            vec![],
            "SettingsInvalid",
            "wrong type at $.mode".into(),
        ),
        (
            file(
                format!(r#"{{"version":3,"hosts":{{"codex":{{"mode":"{CANARY}"}}}}}}"#)
                    .into_bytes(),
            ),
            vec![],
            "SettingsInvalid",
            "unsupported value at $.hosts.codex.mode".into(),
        ),
        (
            file(format!(r#"{{"version":"{CANARY}"}}"#).into_bytes()),
            vec![],
            "SettingsInvalid",
            "wrong type at $.version".into(),
        ),
        (
            file(br#"{"version":9}"#.to_vec()),
            vec![],
            "SettingsInvalid",
            "unsupported version at $.version".into(),
        ),
        (
            file(b"{}".to_vec()),
            vec![],
            "SettingsInvalid",
            "missing member at $.version".into(),
        ),
        (
            file(v1.clone().into_bytes()),
            vec![],
            "SettingsInvalid",
            "unsupported version at $.version".into(),
        ),
        (
            file(br#"{"version":2}"#.to_vec()),
            vec!["--host", "codex"],
            "SettingsInvalid",
            "unsupported version at $.version".into(),
        ),
        // Registry rows (p4-server-registry S1): no ID, command, URL or value is printed.
        (
            file(entry(CANARY, r#"{"transport":"stdio","command":"srv"}"#).into_bytes()),
            vec![],
            "SettingsInvalid",
            "unsupported value at $.servers.*".into(),
        ),
        (
            file(
                entry(
                    "srv",
                    &format!(r#"{{"transport":"stdio","command":"C:\\{CANARY}\\..\\x.exe"}}"#),
                )
                .into_bytes(),
            ),
            vec![],
            "SettingsInvalid",
            "unsupported value at $.servers.*.command".into(),
        ),
        (
            file(
                entry(
                    "srv",
                    &format!(r#"{{"transport":"http","url":"http://{CANARY}.example/mcp?k={CANARY}"}}"#),
                )
                .into_bytes(),
            ),
            vec!["--host", "claude-code"],
            "SettingsInvalid",
            "unsupported value at $.servers.*.url".into(),
        ),
        (
            file(
                entry(
                    "srv",
                    &format!(r#"{{"transport":"stdio","command":"srv","env":{{"{CANARY}-x":"{CANARY}"}}}}"#),
                )
                .into_bytes(),
            ),
            vec![],
            "SettingsInvalid",
            "unsupported value at $.servers.*.env.*".into(),
        ),
        (
            file(
                format!(r#"{{"version":3,"servers":{{"srv":{{"transport":"stdio","command":"srv"}}}},"repositories":{{"C:\\{CANARY}":{{"servers":{{"srv":{{"transport":"stdio","command":"srv"}}}}}}}}}}"#)
                    .into_bytes(),
            ),
            vec!["--host", "codex"],
            "SettingsDuplicate",
            "duplicate member at $.repositories.*.servers.*".into(),
        ),
        // A directory at the path.
        (
            Setup::Directory,
            vec![],
            "SettingsUnreadable",
            "cannot read the file".into(),
        ),
    ];
    for (i, (setup, extra, name, reason)) in cases.iter().enumerate() {
        let install = Install::new(&format!("install-invalid-{i}"));
        match setup {
            Setup::File(bytes) => install.write_settings(bytes),
            Setup::Directory => std::fs::create_dir(install.settings_path()).unwrap(),
        }
        let mut args = vec!["serve"];
        args.extend(extra.iter().copied());
        let (code, out, err) = run(&install, &args);
        assert_eq!((code, out.as_str()), (Some(2), ""), "case {i}");
        let line = err
            .strip_suffix("\r\n")
            .or(err.strip_suffix('\n'))
            .unwrap_or(&err);
        let rest = line
            .strip_prefix("codemode-gateway: settings invalid: ")
            .unwrap_or_else(|| panic!("case {i}: {err}"));
        assert!(!rest.contains('\n'), "case {i}");
        if reason.ends_with("column ") {
            assert!(
                rest.strip_prefix(reason.as_str())
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
                "case {i}: {rest}"
            );
        } else {
            assert_eq!(rest, reason, "case {i}");
        }
        assert!(
            !err.contains("CANARY") && !err.to_lowercase().contains("canary"),
            "case {i}"
        );
        // doctor: exit 0, the closed name and the same reason, nothing of the file's values.
        let mut full = vec!["doctor"];
        full.extend(extra.iter().copied());
        let (code, out, err) = run(&install, &full);
        assert_eq!((code, err.as_str()), (Some(0), ""), "case {i}");
        assert!(!out.to_lowercase().contains("canary"), "case {i}");
        let d: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(d["settings_valid"], false, "case {i}");
        assert_eq!(d["root_error"], Value::Null, "case {i}");
        assert_eq!(d["settings_error"], *name, "case {i}");
        assert_eq!(d["settings_detail"], rest, "case {i}");
    }
}

#[test]
fn version_3_warns_and_observes() {
    let install = Install::new("install-hint");
    install.write_settings(r#"{"version":3}"#);
    let env = [(HINT, "1")];
    let mut gw = Gw::serve_with(&install, &["--host", "codex"], &env);
    // The client name is the other Host's: never refused, counted in the record's category.
    gw.initialize("claude-code");
    gw.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    assert!(
        gw.recv()["result"]["tools"]
            .as_array()
            .is_some_and(|t| t.len() == 3)
    );
    assert_eq!(gw.end(), 0);
    let warning = gw.stderr_text();
    assert_eq!(warning.lines().count(), 1, "{warning}");
    assert_eq!(warning.trim_end(), codemode_gateway::start::HINT_WARNING);

    let d = doctor_with(&install, &["--host", "codex"], &env);
    assert_eq!(d["hint"], "contradiction");
    assert_eq!(d["nested_code_mode"], true);
    assert_eq!(
        (d["host"].as_str(), d["mode"].as_str()),
        (Some("codex"), Some("G"))
    );
    assert!(!d.as_object().unwrap().contains_key("profile"));
    assert_eq!(d["observation"]["status"], "observed");
    assert_eq!(d["observation"]["host"], "claude-code");
    // Without the variable there is no warning and no contradiction.
    let d = doctor(&install, &["--host", "codex"]);
    assert_eq!(
        (d["hint"].as_str(), d["nested_code_mode"].as_bool()),
        (Some("UNVERIFIED"), Some(false))
    );
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    assert_eq!(gw.stderr_text(), "");
}

#[test]
fn serve_prunes_old_records() {
    let install = Install::new("install-prune");
    install.write_settings(r#"{"version":3,"record":false}"#);
    let dir = install.root.join("records");
    std::fs::create_dir_all(&dir).unwrap();
    let name = |i: u32| {
        format!(
            "19700101T{:02}{:02}{:02}000Z-{i}.json",
            i / 3600,
            i / 60 % 60,
            i % 60
        )
    };
    for i in 1..=105 {
        std::fs::write(dir.join(name(i)), "x").unwrap();
    }
    for other in ["notes.txt", "20700101T000000000Z-1.json.bak"] {
        std::fs::write(dir.join(other), "x").unwrap();
    }
    std::fs::write(dir.join(format!("{}.tmp", name(1))), "x").unwrap();
    // record false: nothing is written, yet the sweep runs.
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left.iter().filter(|n| n.ends_with(".json")).count(),
        100,
        "{left:?}"
    );
    assert!(!left.contains(&name(5)) && left.contains(&name(6)));
    assert!(!left.contains(&format!("{}.tmp", name(1))));
    assert!(left.contains(&"notes.txt".to_owned()));
    // With record true the process adds its own file after the sweep, which keeps 100 names first.
    for i in 106..=108 {
        std::fs::write(dir.join(name(i)), "x").unwrap();
    }
    install.write_settings(r#"{"version":3}"#);
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    assert_eq!(names.len(), 100 + 1, "{names:?}");
    assert!(names.contains(&name(9)) && !names.contains(&name(8)));
    assert_eq!(names.iter().filter(|n| !n.starts_with("1970")).count(), 1);
}

#[test]
fn run_code_without_a_core_is_an_error() {
    // No codemode.exe sits next to the copied Gateway: run_code answers VerificationFailed and the session goes on.
    let install = Install::new("install-no-core");
    assert!(!install.bin.join("codemode.exe").exists());
    let d = doctor(&install, &["--host", "claude-code"]);
    assert_eq!(d["core"], "missing");
    let mut gw = Gw::serve(&install, &["--host", "claude-code"]);
    gw.initialize("claude-code");
    for id in [2, 3] {
        gw.send(
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "run_code", "arguments": {"code": "1+1", "input": {}}}}),
        );
        let r = gw.recv();
        assert_eq!(r["id"], json!(id));
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert_eq!(
            r["result"]["structuredContent"]["codemode"]["error"], "VerificationFailed",
            "{r}"
        );
    }
    gw.send(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}));
    assert_eq!(gw.recv()["id"], json!(4));
    assert_eq!(gw.end(), 0);
    assert_eq!(gw.stderr_text(), "");
}

/// p4-server-registry S9: `--profile` is the usage error for `serve` and `doctor`, whatever the file holds.
#[test]
fn profile_is_a_usage_error() {
    let install = Install::new("install-profile");
    install.write_settings(r#"{"version":3}"#);
    for command in ["serve", "doctor"] {
        for args in [
            &["--profile", "canary-arg"][..],
            &["--host", "codex", "--profile", "canary-arg"],
        ] {
            let mut full = vec![command];
            full.extend_from_slice(args);
            let (code, out, err) = run(&install, &full);
            assert_eq!((code, out.as_str()), (Some(2), ""), "{full:?}");
            assert_eq!(err.trim_end(), StartError::Usage.message(), "{full:?}");
        }
    }
}

/// p4-server-registry S4 at process level: a resolved reference, a literal value and a URL with a query reach no
/// stdout, stderr, record or doctor line, and an unresolved reference makes only its own server unavailable.
#[test]
fn registry_never_prints_a_value() {
    const REF: &str = "CANARY-REF-91c4";
    const LITERAL: &str = "CANARY-LITERAL-91c4";
    const QUERY: &str = "CANARY-QUERY-91c4";
    let install = Install::new("install-secrets");
    let settings = json!({"version": 3, "hosts": {"claude-code": {"mode": "H"}}, "servers": {
        "synth": {"transport": "stdio", "command": install.synth(), "allow": ["echo"],
            "env": {"SYNTH_TOKEN": {"env": "CM_TEST_SECRET_REF"}, "SYNTH_LITERAL": LITERAL}},
        // Unresolved, so never dialed: the absent header reference makes it unavailable.
        "remote": {"transport": "http", "url": format!("http://127.0.0.1:9/mcp?key={QUERY}"),
            "headers": {"X-Key": {"env": "CM_TEST_SECRET_ABSENT"}}}}});
    install.write_settings(settings.to_string());
    let env = [("CM_TEST_SECRET_REF", REF)];
    let mut out = Vec::new();
    let mut gw = Gw::serve_with(&install, &["--host", "claude-code"], &env);
    gw.initialize("claude-code");
    gw.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let list = gw.recv();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["synth__echo"], "{list}");
    out.push(list.to_string());
    gw.send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "synth__echo", "arguments": {"a": 1}}}));
    let echo = gw.recv();
    assert_eq!(
        echo["result"]["structuredContent"],
        json!({"a": 1}),
        "{echo}"
    );
    out.push(echo.to_string());
    gw.send(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "remote__search", "arguments": {}}}));
    let remote = gw.recv();
    assert_eq!(
        remote["result"]["structuredContent"]["codemode"]["error"], "ServerUnavailable",
        "{remote}"
    );
    out.push(remote.to_string());
    assert_eq!(gw.end(), 0);
    out.push(gw.stderr_text());
    let records: Vec<String> = std::fs::read_dir(install.root.join("records"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    out.extend(records);
    let d = doctor_with(&install, &["--host", "claude-code"], &env);
    assert_eq!(
        (d["servers"].as_u64(), d["servers_unresolved"].as_u64()),
        (Some(2), Some(1))
    );
    out.push(d.to_string());
    for text in &out {
        for canary in [REF, LITERAL, QUERY, "CM_TEST_SECRET", "X-Key", "127.0.0.1"] {
            assert!(!text.contains(canary), "{canary} in {text}");
        }
    }
}

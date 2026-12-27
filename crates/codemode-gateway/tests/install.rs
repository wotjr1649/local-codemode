//! P1 installed start: the built Gateway and synth are copied by `Install` into `<root>\bin` of a private root, so the
//! state root is the private root (computed from the copy's own path). No marker file, no environment variable and no
//! real install or state is involved.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::record;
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
    assert_eq!(names, ["run_code"], "{list}");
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
            .is_some_and(|t| t.len() == 1)
    );
    assert_eq!(gw.end(), 0);
    let warning = gw.stderr_text();
    assert_eq!(warning.lines().count(), 1, "{warning}");
    assert_eq!(warning.trim_end(), codemode_gateway::start::HINT_WARNING);

    let d = doctor_with(&install, &["--host", "codex"], &env);
    assert_eq!(d["hint"], "contradiction");
    assert_eq!(d["nested_code_mode"], "UNVERIFIED");
    assert_eq!(
        (d["host"].as_str(), d["mode"].as_str()),
        (Some("codex"), Some("G"))
    );
    assert!(!d.as_object().unwrap().contains_key("profile"));
    assert_eq!(d["observation"]["status"], "observed");
    assert_eq!(d["observation"]["host"], "claude-code");
    let claude = doctor_with(&install, &["--host", "claude-code"], &env);
    assert_eq!(claude["nested_code_mode"], true);
    // Without the variable there is no warning and no contradiction.
    let d = doctor(&install, &["--host", "codex"]);
    assert_eq!(
        (d["hint"].as_str(), d["nested_code_mode"].as_str()),
        (Some("UNVERIFIED"), Some("UNVERIFIED"))
    );
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    assert_eq!(gw.stderr_text(), "");
}

#[test]
fn serve_keeps_every_file_of_the_records_directory() {
    let install = Install::new("install-no-retention");
    install.write_settings(r#"{"version":3,"record":false}"#);
    let dir = install.root.join("records");
    std::fs::create_dir_all(&dir).unwrap();
    // Old-form record files, temporary files and other names: nothing prunes or sweeps them.
    let mut kept: Vec<String> = (1..=105)
        .map(|i| format!("19700101T000000{i:03}Z-{i}.json"))
        .collect();
    kept.extend(
        [
            "notes.txt",
            "codex-G.json.1-00000000000000aa.tmp",
            "codex-G.json.tmp",
            "20700101T000000000Z-1.json.bak",
        ]
        .map(str::to_owned),
    );
    for name in &kept {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let listing = || {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    kept.sort();
    // record false: nothing is written either.
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    assert_eq!(listing(), kept);
    // With record true the process adds only the file of its label and mode.
    install.write_settings(r#"{"version":3}"#);
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    let mut with_record = kept.clone();
    with_record.push("codex-G.json".to_owned());
    with_record.sort();
    assert_eq!(listing(), with_record);
    let record: Value =
        serde_json::from_slice(&std::fs::read(dir.join("codex-G.json")).unwrap()).unwrap();
    let time = record["time"].as_str().unwrap();
    assert_eq!(time.len(), 20, "{time}");
    // A second process of the same label and mode replaces the file: still one new file, and doctor reports the
    // time of the record it reads.
    let mut gw = Gw::serve(&install, &["--host", "codex"]);
    gw.initialize("codex-mcp-client");
    assert_eq!(gw.end(), 0);
    assert_eq!(listing(), with_record);
    let record: Value =
        serde_json::from_slice(&std::fs::read(dir.join("codex-G.json")).unwrap()).unwrap();
    let d = doctor(&install, &["--host", "codex"]);
    assert_eq!(d["observation"]["time"], record["time"]);
    assert_eq!(d["invalid_records"], 0);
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
    let stderr = gw.stderr_text();
    out.push(stderr.clone());
    // One published record. Any other entry is only the temporary file of a write the Gateway reported failed: a
    // writer still writing at the process exit leaves it (gateway.md §10.6, §10.11). A silent loss still fails.
    let mut records = Vec::new();
    for entry in std::fs::read_dir(install.root.join("records")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if record::parse_file_name(&name).is_some() {
            assert!(
                record::read(&entry.path()).is_some(),
                "the record {name} is a complete valid file"
            );
            records.push(name.clone());
        } else {
            assert!(
                name.ends_with(".tmp") && stderr.contains(record::WRITE_FAILED_LINE),
                "the entry {name} is the temporary file of a write reported failed"
            );
        }
        let bytes = std::fs::read(entry.path()).unwrap();
        out.push(format!("{name}: {}", String::from_utf8_lossy(&bytes)));
    }
    assert_eq!(records.len(), 1, "one record: {records:?}");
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

// ---------------------------------------------------------------- P5 lifecycle: version, setup, doctor members

const READY: &str = r#"{"osCheck":{"precheck":null,"probe":"ready","hint":null}}"#;

fn print(reply: &str) -> String {
    format!("print\n{reply}\n")
}

/// S4: `version` prints the number and nothing else; it takes no argument.
#[test]
fn version_prints_the_number() {
    let install = Install::new("install-version");
    let (code, out, err) = run(&install, &["version"]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (Some(0), concat!(env!("CARGO_PKG_VERSION"), "\n"), "")
    );
    for args in [&["version", "x"][..], &["version", "--host", "codex"]] {
        let (code, out, err) = run(&install, args);
        assert_eq!((code, out.as_str()), (Some(2), ""));
        assert_eq!(err.trim_end(), StartError::Usage.message());
    }
}

/// A deny ACE for adding files to one directory of this test, for the current user only and not inherited; dropping it
/// removes the entry again.
struct DenyAddFile {
    dir: std::path::PathBuf,
    user: String,
}

impl DenyAddFile {
    fn on(dir: &std::path::Path) -> Self {
        let user = Command::new("whoami").output().unwrap().stdout;
        let user = String::from_utf8(user).unwrap().trim().to_owned();
        assert!(!user.is_empty());
        let this = Self {
            dir: dir.to_owned(),
            user,
        };
        let status = Command::new("icacls")
            .arg(dir)
            .args(["/deny", &format!("{}:(WD)", this.user)])
            .output()
            .unwrap();
        assert!(status.status.success(), "icacls deny failed");
        this
    }
}

impl Drop for DenyAddFile {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.dir)
            .args(["/remove:d", &self.user])
            .output();
    }
}

/// S3: the checks in order, the one JSON line, and the settings file created only when there is none.
#[test]
fn setup_rows() {
    const CANARY: &str = "CANARY-SETUP-77d1";
    let default = codemode_gateway::setup::DEFAULT_SETTINGS;
    let settings = |install: &Install| std::fs::read(install.settings_path()).ok();

    // A missing core, then a missing worker: a fixed line, exit 1, no OS check (a hanging stand-in would take 30 s).
    let install = Install::new("setup-missing");
    let (code, out, err) = run(&install, &["setup"]);
    assert_eq!((code, out.as_str()), (Some(1), ""));
    assert_eq!(
        err.trim_end(),
        "codemode-gateway: setup failed: codemode.exe is missing"
    );
    install.stand_in_core("hang\n");
    std::fs::remove_file(install.bin.join("codemode-worker.exe")).unwrap();
    let started = Instant::now();
    let (code, out, err) = run(&install, &["setup"]);
    assert_eq!((code, out.as_str()), (Some(1), ""));
    assert_eq!(
        err.trim_end(),
        "codemode-gateway: setup failed: codemode-worker.exe is missing"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(settings(&install), None);

    // No file: written, then kept and unchanged; one stdout line.
    let install = Install::new("setup-written");
    install.stand_in_core(&print(READY));
    let want = format!(
        r#"{{"setup":"ok","settings":"written","version":"{}"}}"#,
        env!("CARGO_PKG_VERSION")
    );
    let (code, out, err) = run(&install, &["setup"]);
    assert_eq!(
        (code, out.trim_end(), err.as_str()),
        (Some(0), want.as_str(), "")
    );
    assert_eq!(settings(&install).as_deref(), Some(default.as_bytes()));
    let (code, out, _) = run(&install, &["setup"]);
    assert_eq!(
        (code, out.trim_end()),
        (Some(0), want.replace("written", "kept").as_str())
    );
    assert_eq!(settings(&install).as_deref(), Some(default.as_bytes()));

    // A root that the settings lookup can read but that refuses the create-new write: exit 1 with the fixed line, no
    // success line, no partial settings file, and what was there stays. The refusal is a deny ACE for the current user
    // on this test's own directory, removed again before the directory is.
    let install = Install::new("setup-unwritable");
    install.stand_in_core(&print(READY));
    std::fs::write(install.root.join("canary.txt"), CANARY).unwrap();
    {
        // The capture files of the bounded runner go to another test root: this one refuses new files.
        let captures = PrivateRoot::new("setup-unwritable-out");
        let deny = DenyAddFile::on(&install.root);
        let mut command = install.command(&["setup"]);
        command.env_remove(HINT);
        let out = bounded::run(&captures, &mut command, Instant::now() + BOUND);
        drop(deny);
        let (code, out, err) = (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        );
        assert_eq!((code, out.as_str()), (Some(1), ""));
        assert_eq!(
            err.trim_end(),
            "codemode-gateway: setup failed: cannot write the default settings file"
        );
    }
    assert_eq!(settings(&install), None);
    assert_eq!(
        std::fs::read(install.root.join("canary.txt")).unwrap(),
        CANARY.as_bytes()
    );
    // With the refusal lifted the same root is written, so the refusal above was the ACE and nothing else.
    let (code, out, _) = run(&install, &["setup"]);
    assert_eq!(
        (code, out.contains(r#""settings":"written""#)),
        (Some(0), true)
    );

    // A valid file is kept byte for byte; an invalid one exits 2 with its reason and no value; neither is rewritten.
    let install = Install::new("setup-valid");
    install.stand_in_core(&print(READY));
    let valid = format!(
        r#"{{"version":3,"mode":"H","servers":{{"s":{{"transport":"stdio","command":"C:\\x.exe","env":{{"K":"{CANARY}"}}}}}}}}"#
    );
    install.write_settings(&valid);
    let (code, out, _) = run(&install, &["setup"]);
    assert_eq!(
        (code, out.contains(r#""settings":"kept""#)),
        (Some(0), true)
    );
    assert_eq!(settings(&install).as_deref(), Some(valid.as_bytes()));
    for bad in [
        format!(r#"{{"version":3,"mode":"{CANARY}"}}"#),
        format!(r#"{{"version":3,"unknown":"{CANARY}"}}"#),
        format!(
            r#"{{"version":3,"record":"{CANARY}"}} {}"#,
            " ".repeat(70_000)
        ),
    ] {
        install.write_settings(&bad);
        let (code, out, err) = run(&install, &["setup"]);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{bad:.60}");
        assert!(
            err.starts_with("codemode-gateway: settings invalid: "),
            "{err}"
        );
        assert!(!err.contains(CANARY), "{err}");
        assert_eq!(settings(&install).as_deref(), Some(bad.as_bytes()));
    }

    // A refused OS check writes nothing: a closed reason, the fixed sentences, exit 3.
    for (reply, first, extra) in [
        (
            r#"{"osCheck":{"precheck":"os_too_old","probe":"skipped","hint":null}}"#,
            "os_too_old",
            vec!["Windows 11 24H2 or later on x64 is required"],
        ),
        (
            r#"{"osCheck":{"precheck":"arch_not_x64","probe":"skipped","hint":null}}"#,
            "arch_not_x64",
            vec!["Windows 11 24H2 or later on x64 is required"],
        ),
        (
            r#"{"osCheck":{"precheck":null,"probe":"MissingCapability","hint":"install_latest_cumulative_update"}}"#,
            "missing_capability",
            vec!["install the latest Windows cumulative update, then run setup again"],
        ),
        (
            r#"{"osCheck":{"precheck":null,"probe":"MissingCapability","hint":null}}"#,
            "missing_capability",
            vec![],
        ),
        // Not parsable, an unlisted name, a missing member and no script at all are the one closed reason.
        ("not json", "core_not_runnable", vec![]),
        (
            r#"{"osCheck":{"precheck":"CANARY","probe":"ready","hint":null}}"#,
            "core_not_runnable",
            vec![],
        ),
        (
            r#"{"osCheck":{"precheck":null,"probe":"ready"}}"#,
            "core_not_runnable",
            vec![],
        ),
        (r#"{"version":"1"}"#, "core_not_runnable", vec![]),
    ] {
        let install = Install::new("setup-refused");
        install.stand_in_core(&print(reply));
        let (code, out, err) = run(&install, &["setup"]);
        assert_eq!((code, out.as_str()), (Some(3), ""), "{reply}");
        let lines: Vec<&str> = err.lines().collect();
        assert_eq!(
            lines[0],
            format!("codemode-gateway: setup refused: {first}"),
            "{reply}"
        );
        assert_eq!(&lines[1..], &extra[..], "{reply}");
        assert_eq!(settings(&install), None, "{reply}");
    }
    // A core that cannot start (not an executable image) is the same closed reason.
    let install = Install::new("setup-unstartable");
    install.stand_in_core("");
    std::fs::write(install.bin.join("codemode.exe"), b"not an executable").unwrap();
    let (code, _, err) = run(&install, &["setup"]);
    assert_eq!(code, Some(3));
    assert_eq!(
        err.trim_end(),
        "codemode-gateway: setup refused: core_not_runnable"
    );
    assert_eq!(settings(&install), None);
}

/// S4: doctor's new members, and the core child bounded by its cap and its time.
#[test]
fn doctor_rows() {
    let closed = |d: &Value| d["os"].clone();
    // No core: `os` is the unavailable form and the leaves are reported.
    let install = Install::new("doctor-no-core");
    let d = doctor(&install, &[]);
    assert_eq!(
        closed(&d),
        json!({"precheck": null, "probe": "unavailable", "hint": null})
    );
    assert_eq!(
        (d["core"].as_str(), d["worker"].as_str()),
        (Some("missing"), Some("missing"))
    );
    assert_eq!(d["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(d["expected_version"], Value::Null);
    assert!(d.get("env_names").is_none());

    // An answering core: the closed fields are copied; nothing else of its reply is.
    let install = Install::new("doctor-answers");
    install.stand_in_core(&print(
        r#"{"osCheck":{"precheck":null,"probe":"MissingCapability","hint":"install_latest_cumulative_update"},"canary":"CANARY-CORE"}"#,
    ));
    let d = doctor(&install, &[]);
    assert_eq!(
        closed(&d),
        json!({"precheck": null, "probe": "MissingCapability", "hint": "install_latest_cumulative_update"})
    );
    assert_eq!(
        (d["core"].as_str(), d["worker"].as_str()),
        (Some("present"), Some("present"))
    );
    assert!(!d.to_string().contains("CANARY-CORE"));

    // Non-JSON output, an unlisted name and an over-cap flood are all unavailable.
    let unavailable = json!({"precheck": null, "probe": "unavailable", "hint": null});
    for script in [
        print("not json"),
        print(r#"{"osCheck":{"precheck":"CANARY","probe":"ready","hint":null}}"#),
        "flood\n".to_owned(),
        "nothing\n".to_owned(),
    ] {
        install.stand_in_core(&script);
        let started = Instant::now();
        assert_eq!(closed(&doctor(&install, &[])), unavailable, "{script}");
        assert!(started.elapsed() < Duration::from_secs(10), "{script}");
    }

    // A core that never answers is killed after 30 s.
    install.stand_in_core("hang\n");
    let started = Instant::now();
    let mut command = install.command(&["doctor"]);
    command.env_remove(HINT);
    let out = bounded::run(
        &install.root,
        &mut command,
        Instant::now() + Duration::from_secs(60),
    );
    let waited = started.elapsed();
    let d: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(closed(&d), unavailable);
    assert!(
        waited >= Duration::from_secs(29) && waited < Duration::from_secs(45),
        "{waited:?}"
    );
}

/// S6: the pointer `bin\current` is read only for an install directory `<Known Folder LocalAppData>\local-codemode\bin\<V>`
/// (unit-tested with injected Known Folders in `root.rs`), so a copy in a private root prints no notice and doctor
/// reports no expected version, whatever files lie beside it; an `expected-version` file is not read at all.
#[test]
fn no_version_notice_outside_the_installed_layout() {
    let install = Install::new("version-notice");
    // The old file, a pointer in the private bin and one beside it, all naming another version.
    std::fs::write(install.root.join("expected-version"), "9.9.9\n").unwrap();
    std::fs::write(install.bin.join("current"), "9.9.9").unwrap();
    std::fs::write(install.root.join("current"), "9.9.9").unwrap();
    let mut gw = Gw::serve(&install, &[]);
    gw.initialize("claude-code");
    gw.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    assert!(gw.recv()["result"]["tools"].is_array());
    assert_eq!(gw.end(), 0);
    assert_eq!(gw.stderr_text(), "");
    assert_eq!(doctor(&install, &[])["expected_version"], Value::Null);
}

/// S2 at process level: without `--host` the Host comes from the first client identity, once; the key is the valid
/// `CLAUDE_PROJECT_DIR` else the working directory, for every Host. A later, different name changes neither the tool
/// list nor the record's label and mode.
#[test]
fn host_rows() {
    let install = Install::new("host-rows");
    install.write_settings(
        json!({"version": 3, "mode": "H", "hosts": {"codex": {"mode": "G"}},
            "repositories": {r"C:\work\app": {"servers": {"synth": {
                "transport": "stdio", "command": install.synth(), "allow": ["echo"]}}}}})
        .to_string(),
    );
    let list = |gw: &mut Gw, id: u64| -> Vec<String> {
        gw.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"}));
        let list = gw.recv();
        list["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{list}"))
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    // The tools after a second initialize, and the label and mode the record kept.
    let observe = |name: &str, env: &[(&str, &str)]| -> (Vec<String>, String, String) {
        let records = install.root.join("records");
        let _ = std::fs::remove_dir_all(&records);
        let mut gw = Gw::serve_with(&install, &[], env);
        gw.initialize(name);
        let before = list(&mut gw, 2);
        // A later, different name changes nothing.
        gw.send(
            json!({"jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "codex-mcp-client", "version": "1"}}}),
        );
        let _ = gw.recv();
        let after = list(&mut gw, 4);
        assert_eq!(before, after, "{name}");
        assert_eq!(gw.end(), 0);
        let record = std::fs::read_dir(&records)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let record: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
        (
            after,
            record["profile"].as_str().unwrap().to_owned(),
            record["mode"].as_str().unwrap().to_owned(),
        )
    };
    // Codex: the hosts entry (G). Claude Code and any other name: the top-level mode (H), and no repository without a key.
    let (tools, label, mode) = observe("codex-mcp-client", &[]);
    assert!(tools.contains(&"run_code".to_owned()), "{tools:?}");
    assert_eq!((label.as_str(), mode.as_str()), ("codex", "G"));
    assert_eq!(
        observe("Codex", &[]),
        (vec![], "default".to_owned(), "H".to_owned())
    );
    assert_eq!(
        observe("claude-code", &[]),
        (vec![], "claude-code".to_owned(), "H".to_owned())
    );
    // A valid CLAUDE_PROJECT_DIR selects the repository's servers for any Host name; an invalid one is ignored.
    let echo = vec!["synth__echo".to_owned()];
    let at = |dir: &str| [("CLAUDE_PROJECT_DIR", dir.to_owned())];
    for (name, dir, want) in [
        ("claude-code", r"C:\work\app", Some(echo.clone())),
        ("something-else", "C:/work/app/", Some(echo.clone())),
        ("claude-code", r"C:\work\..\app", None),
    ] {
        let env = at(dir);
        let (tools, _, _) = observe(name, &[(env[0].0, env[0].1.as_str())]);
        assert_eq!(Some(tools).filter(|t| !t.is_empty()), want, "{name} {dir}");
    }
}

/// S2: the first request may carry the 2026-07-28 client identity in its `_meta` instead of an `initialize`; that
/// name selects the Host, and the session answers.
#[test]
fn the_modern_first_request_selects_the_host() {
    let install = Install::new("host-modern");
    install.write_settings(r#"{"version":3,"mode":"H","hosts":{"codex":{"mode":"G"}}}"#);
    let mut gw = Gw::serve(&install, &[]);
    gw.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "codex-mcp-client", "version": "1.0.0"}}}}),
    );
    let list = gw.recv();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"run_code"), "{list}");
    assert_eq!(gw.end(), 0);
    let record = std::fs::read_dir(install.root.join("records"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    assert_eq!(
        (record["profile"].as_str(), record["mode"].as_str()),
        (Some("codex"), Some("G"))
    );
}

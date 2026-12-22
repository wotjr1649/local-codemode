//! AC-3 settings rows and AC-4 registration from settings through the real loader: the version 3 file and its server
//! registry (R2, R5, p4-server-registry S1-S4).

use std::ffi::{OsStr, OsString};
use std::fs;

use codemode_gateway::broker::{Decision, Principal, Registration, Target, decide};
use codemode_gateway::settings::{
    Configuration, Host, MAX_SETTINGS_BYTES, Mode, RESERVED_ID, Transport, Value, valid_name,
};
use codemode_gateway::start::{Refusal, StartError};
use serde_json::json;

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;

const CANARY: &str = "CANARY-5e2b";

/// The example of p4-server-registry S1.
const VALID: &str = r#"{"version":3,
  "servers":{"learn":{"transport":"http","url":"https://learn.microsoft.com/api/mcp"}},
  "repositories":{"C:\\work\\app":{"servers":{
    "notes":{"transport":"stdio","command":"C:\\tools\\notes\\server.exe","args":["--read-only"],
      "env":{"NOTES_TOKEN":{"env":"NOTES_TOKEN"}},"allow":["search"]}}}}}"#;

struct TestRoot(PrivateRoot);

impl TestRoot {
    fn new(case: &str) -> Self {
        TestRoot(PrivateRoot::new(&format!("settings-{case}")))
    }

    fn write(&self, bytes: &[u8]) {
        fs::write(self.0.join("settings.json"), bytes).unwrap();
    }

    /// What the loader makes of the file now in this root, for `--host` `host` and the key source `source`.
    fn select(&self, host: Option<Host>, source: Option<&str>) -> Result<Configuration, Refusal> {
        Configuration::select(&self.0, host, source.map(OsStr::new))
    }

    /// The loader's result for `bytes` as the whole file, with no `--host`.
    fn load(&self, bytes: &[u8]) -> Result<Configuration, Refusal> {
        self.write(bytes);
        self.select(None, None)
    }

    /// The refusal of `bytes` as the whole file.
    fn refusal(&self, bytes: &[u8]) -> Refusal {
        self.load(bytes)
            .err()
            .unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(bytes)))
    }
}

fn loaded(c: Result<Configuration, Refusal>) -> Configuration {
    c.unwrap_or_else(|r| panic!("{}", r.line()))
}

fn ids(c: &Configuration) -> Vec<String> {
    c.registry(|_| None)
        .servers()
        .iter()
        .map(|s| s.id.clone())
        .collect()
}

const G: Principal = Principal { mode: Mode::G };

#[test]
fn the_documented_registry_loads() {
    let t = TestRoot::new("documented");
    t.write(VALID.as_bytes());
    // The repository entry joins the global servers for its own key and below it, never for a sibling or no key.
    for (host, source, effective) in [
        (
            Some(Host::ClaudeCode),
            Some(r"C:\work\app"),
            &["learn", "notes"][..],
        ),
        (
            Some(Host::ClaudeCode),
            Some(r"c:/WORK/app/sub/"),
            &["learn", "notes"],
        ),
        (
            Some(Host::Codex),
            Some(r"\\?\C:\work\app"),
            &["learn", "notes"],
        ),
        (Some(Host::ClaudeCode), Some(r"C:\work\app2"), &["learn"]),
        (Some(Host::ClaudeCode), None, &["learn"]),
        // The key does not depend on a Host (S2).
        (None, Some(r"C:\work\app"), &["learn", "notes"]),
    ] {
        let c = loaded(t.select(host, source));
        assert_eq!(ids(&c), effective, "{host:?} {source:?}");
        assert_eq!((c.profile().mode, c.profile().record), (Mode::G, true));
    }
    let c = loaded(t.select(Some(Host::ClaudeCode), Some(r"C:\work\app")));
    let var = |name: &str| (name == "NOTES_TOKEN").then(|| OsString::from(CANARY));
    let registry = c.registry(var);
    let [learn, notes] = registry.servers() else {
        panic!("two servers")
    };
    assert!(matches!(&learn.transport, Transport::Http { url, headers }
        if url.expose() == "https://learn.microsoft.com/api/mcp" && headers.is_empty()));
    assert_eq!((learn.allow.as_ref(), learn.unresolved), (None, false));
    let Transport::Stdio { command, args, env } = &notes.transport else {
        panic!("notes is a stdio entry")
    };
    assert_eq!(
        (command.as_str(), args.as_slice()),
        (
            r"C:\tools\notes\server.exe",
            &["--read-only".to_owned()][..]
        )
    );
    assert!(
        matches!(&env[..], [(name, Value::Literal(v))] if name == "NOTES_TOKEN" && v.expose() == CANARY)
    );
    assert_eq!(
        notes
            .allow
            .as_ref()
            .map(|a| a.iter().cloned().collect::<Vec<_>>()),
        Some(vec!["search".to_owned()])
    );
    assert!(!notes.unresolved);
    // An absent reference leaves only its own server unresolved.
    let unresolved: Vec<bool> = c
        .registry(|_| None)
        .servers()
        .iter()
        .map(|s| s.unresolved)
        .collect();
    assert_eq!(unresolved, [false, true]);
    // A bare command, a loopback http URL with a query and the host modes.
    let other = br#"{"version":3,"mode":"H","hosts":{"codex":{"mode":"G"}},"record":false,"servers":{
        "npx-srv":{"transport":"stdio","command":"npx","args":["-y","pkg"]},
        "local":{"transport":"http","url":"http://127.0.0.1:8080/mcp?k=v","headers":{"X-Key":"literal"}}}}"#;
    t.write(other);
    for (host, mode) in [
        (None, Mode::H),
        (Some(Host::ClaudeCode), Mode::H),
        (Some(Host::Codex), Mode::G),
    ] {
        let c = loaded(t.select(host, None));
        assert_eq!(
            (c.profile().mode, c.profile().record),
            (mode, false),
            "{host:?}"
        );
        assert_eq!(ids(&c), ["local", "npx-srv"]);
    }
}

#[test]
fn empty_servers_and_empty_allow_are_valid_and_authorize_nothing() {
    let t = TestRoot::new("empty");
    for text in [
        r#"{"version":3}"#,
        r#"{"version":3,"servers":{}}"#,
        r#"{"version":3,"servers":{"synth":{"transport":"stdio","command":"synth","allow":[]}}}"#,
        r#"{"version":3,"repositories":{"C:\\work\\app":{"servers":{"synth":{"transport":"stdio","command":"synth"}}}}}"#,
    ] {
        let reg = Registration::from(loaded(t.load(text.as_bytes())).registry(|_| None));
        for p in [G, Principal { mode: Mode::H }] {
            assert_eq!(
                decide(&reg, &p, &Target::Server("synth".into())),
                Decision::Deny,
                "{text}"
            );
            assert_eq!(
                decide(&reg, &p, &Target::Tool("synth".into(), "echo".into())),
                Decision::Deny,
                "{text}"
            );
        }
    }
}

/// Registration is the grant (S2): an omitted `allow` permits every tool name but `*`, an explicit one its own names.
#[test]
fn registration_is_the_grant() {
    let t = TestRoot::new("grant");
    let text = br#"{"version":3,"servers":{
        "all":{"transport":"stdio","command":"all"},
        "some":{"transport":"http","url":"https://example.com/mcp","allow":["echo","not-in-any-catalog"]}}}"#;
    let reg = Registration::from(loaded(t.load(text)).registry(|_| None));
    let tool = |s: &str, t: &str| decide(&reg, &G, &Target::Tool(s.into(), t.into()));
    assert_eq!(tool("all", "echo"), Decision::Allow);
    assert_eq!(tool("all", "anything_else"), Decision::Allow);
    assert_eq!(tool("all", "*"), Decision::Deny);
    assert_eq!(tool("some", "echo"), Decision::Allow);
    assert_eq!(tool("some", "not-in-any-catalog"), Decision::Allow);
    assert_eq!(tool("some", "fail"), Decision::Deny);
    assert_eq!(tool("other", "echo"), Decision::Deny);
    for s in ["all", "some"] {
        assert_eq!(decide(&reg, &G, &Target::Server(s.into())), Decision::Allow);
    }
    assert_eq!(decide(&reg, &G, &Target::Run), Decision::Allow);
    assert_eq!(
        decide(&reg, &Principal { mode: Mode::H }, &Target::Run),
        Decision::Deny
    );
}

/// long-parallel-runs S3: calls to one server run at the same time unless its entry says `"parallel": false`.
#[test]
fn parallel_is_true_unless_an_entry_says_false() {
    let t = TestRoot::new("parallel");
    let text = br#"{"version":3,"servers":{
        "a":{"transport":"stdio","command":"a"},
        "b":{"transport":"stdio","command":"b","parallel":false},
        "c":{"transport":"http","url":"https://example.com/mcp","parallel":false},
        "d":{"transport":"http","url":"https://example.com/mcp","parallel":true}}}"#;
    let registry = loaded(t.load(text)).registry(|_| None);
    let parallel: Vec<bool> = registry.servers().iter().map(|s| s.parallel).collect();
    assert_eq!(parallel, [true, false, false, true]);
}

#[test]
fn schema_violations_are_refused() {
    let t = TestRoot::new("schema");
    let entry = |e: serde_json::Value| json!({"version": 3, "servers": {"s": e}}).to_string();
    let stdio = |extra: serde_json::Value| {
        let mut e = json!({"transport": "stdio", "command": "srv"});
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        entry(e)
    };
    let http = |extra: serde_json::Value| {
        let mut e = json!({"transport": "http", "url": "https://example.com/mcp"});
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        entry(e)
    };
    let many = |n: usize, allow: Option<usize>| {
        let servers: serde_json::Map<String, serde_json::Value> = (0..n)
            .map(|i| {
                let mut e = json!({"transport": "stdio", "command": "srv"});
                if let Some(k) = allow {
                    e["allow"] = json!((0..k).map(|j| format!("t{j}")).collect::<Vec<_>>());
                }
                (format!("s{i}"), e)
            })
            .collect();
        json!({"version": 3, "servers": servers}).to_string()
    };
    let rows: Vec<(String, &str)> = vec![
        // version
        (
            r#"{"version":2}"#.into(),
            "unsupported version at $.version",
        ),
        (
            r#"{"version":1,"profiles":{},"servers":[]}"#.into(),
            "unsupported version at $.version",
        ),
        (r#"{"version":"3"}"#.into(), "wrong type at $.version"),
        (r#"{"version":3.0}"#.into(), "wrong type at $.version"),
        ("{}".into(), "missing member at $.version"),
        ("[]".into(), "wrong type at $"),
        ("null".into(), "wrong type at $"),
        // top level and the existing members
        (
            format!(r#"{{"version":3,"{CANARY}":1}}"#),
            "unknown member in $",
        ),
        (
            r#"{"version":3,"profiles":{}}"#.into(),
            "unknown member in $",
        ),
        (
            r#"{"version":3,"servers":[]}"#.into(),
            "wrong type at $.servers",
        ),
        (
            r#"{"version":3,"mode":"g"}"#.into(),
            "unsupported value at $.mode",
        ),
        (
            r#"{"version":3,"record":"true"}"#.into(),
            "wrong type at $.record",
        ),
        // server IDs
        (
            entry(json!(null)).replace("\"s\"", &format!("\"{CANARY}\"")),
            "unsupported value at $.servers.*",
        ),
        (
            entry(json!({})).replace("\"s\"", "\"a_b\""),
            "unsupported value at $.servers.*",
        ),
        (
            entry(json!({})).replace("\"s\"", &format!("\"{}\"", "a".repeat(33))),
            "unsupported value at $.servers.*",
        ),
        (
            entry(json!({})).replace("\"s\"", &format!("\"{RESERVED_ID}\"")),
            "unsupported value at $.servers.*",
        ),
        // entries
        (entry(json!("srv")), "wrong type at $.servers.*"),
        (
            entry(json!({"command": "srv"})),
            "missing member at $.servers.*.transport",
        ),
        (
            entry(json!({"transport": "sse"})),
            "unsupported value at $.servers.*.transport",
        ),
        (
            entry(json!({"transport": 1})),
            "wrong type at $.servers.*.transport",
        ),
        (
            stdio(json!({"url": "https://example.com/mcp"})),
            "unknown member in $.servers.*",
        ),
        (
            http(json!({"command": "srv"})),
            "unknown member in $.servers.*",
        ),
        (
            entry(json!({"transport": "stdio"})),
            "missing member at $.servers.*.command",
        ),
        (
            entry(json!({"transport": "http"})),
            "missing member at $.servers.*.url",
        ),
        // commands and arguments
        (
            entry(json!({"transport": "stdio", "command": format!(r"{CANARY}\x.exe")})),
            "unsupported value at $.servers.*.command",
        ),
        (
            entry(json!({"transport": "stdio", "command": r"C:\a\..\x.exe"})),
            "unsupported value at $.servers.*.command",
        ),
        (
            entry(json!({"transport": "stdio", "command": "C:/a/x.exe"})),
            "unsupported value at $.servers.*.command",
        ),
        (
            entry(json!({"transport": "stdio", "command": r"C:\"})),
            "unsupported value at $.servers.*.command",
        ),
        (
            entry(json!({"transport": "stdio", "command": format!(r"C:\{}", "a".repeat(258))})),
            "value out of range at $.servers.*.command",
        ),
        (
            entry(json!({"transport": "stdio", "command": "two words"})),
            "unsupported value at $.servers.*.command",
        ),
        (
            stdio(json!({"args": "-y"})),
            "wrong type at $.servers.*.args",
        ),
        (
            stdio(json!({"args": vec!["a"; 33]})),
            "value out of range at $.servers.*.args",
        ),
        (
            entry(
                json!({"transport": "stdio", "command": "run.CMD", "args": [format!("{CANARY}\"")]}),
            ),
            "unsupported value at $.servers.*.args",
        ),
        (
            entry(json!({"transport": "stdio", "command": "run.bat", "args": ["%PATH%"]})),
            "unsupported value at $.servers.*.args",
        ),
        // allow
        (
            stdio(json!({"parallel": 1})),
            "wrong type at $.servers.*.parallel",
        ),
        (
            http(json!({"parallel": null})),
            "wrong type at $.servers.*.parallel",
        ),
        (
            stdio(json!({"allow": "echo"})),
            "wrong type at $.servers.*.allow",
        ),
        (
            stdio(json!({"allow": [1]})),
            "wrong type at $.servers.*.allow",
        ),
        (
            stdio(json!({"allow": ["*"]})),
            "unsupported value at $.servers.*.allow",
        ),
        (
            stdio(json!({"allow": [""]})),
            "unsupported value at $.servers.*.allow",
        ),
        (
            stdio(json!({"allow": ["x".repeat(129)]})),
            "value out of range at $.servers.*.allow",
        ),
        // values
        (
            stdio(json!({"env": {"SYSTEMROOT": "x"}})),
            "unsupported value at $.servers.*.env.*",
        ),
        (
            stdio(json!({"env": {"1BAD": "x"}})),
            "unsupported value at $.servers.*.env.*",
        ),
        (
            stdio(json!({"env": {"A": 1}})),
            "wrong type at $.servers.*.env.*",
        ),
        (
            stdio(json!({"env": {"A": {"env": "1BAD"}}})),
            "unsupported value at $.servers.*.env.*.env",
        ),
        (
            stdio(json!({"env": {"A": {"var": "A"}}})),
            "unknown member in $.servers.*.env.*",
        ),
        // URLs and headers
        (
            http(json!({"url": format!("ftp://{CANARY}/mcp")})),
            "unsupported value at $.servers.*.url",
        ),
        (
            http(json!({"url": "http://example.com/mcp"})),
            "unsupported value at $.servers.*.url",
        ),
        (
            http(json!({"url": "https://example.com/mcp#f"})),
            "unsupported value at $.servers.*.url",
        ),
        (
            http(json!({"url": "https://user@example.com/mcp"})),
            "unsupported value at $.servers.*.url",
        ),
        (
            http(json!({"headers": {"Host": "x"}})),
            "unsupported value at $.servers.*.headers.*",
        ),
        (
            http(json!({"headers": {"Mcp-Session-Id": "x"}})),
            "unsupported value at $.servers.*.headers.*",
        ),
        (
            http(json!({"headers": {"A": "1", "B": "2", "C": "3", "D": "4", "E": "5"}})),
            "value out of range at $.servers.*.headers",
        ),
        // repositories
        (
            r#"{"version":3,"repositories":[]}"#.into(),
            "wrong type at $.repositories",
        ),
        (
            r#"{"version":3,"repositories":{"work\\app":{"servers":{}}}}"#.into(),
            "unsupported value at $.repositories.*",
        ),
        (
            r#"{"version":3,"repositories":{"C:\\work\\app\\":{"servers":{}}}}"#.into(),
            "unsupported value at $.repositories.*",
        ),
        (
            r#"{"version":3,"repositories":{"C:\\work\\app":{}}}"#.into(),
            "missing member at $.repositories.*.servers",
        ),
        (
            r#"{"version":3,"repositories":{"C:\\work\\app":{"servers":{},"x":1}}}"#.into(),
            "unknown member in $.repositories.*",
        ),
        // limits over the global scope with one repository's
        (many(65, None), "value out of range at $.servers"),
        (many(1, Some(65)), "value out of range at $.servers.*.allow"),
    ];
    for (text, reason) in &rows {
        let r = t.refusal(text.as_bytes());
        assert_eq!(r.error, StartError::SettingsInvalid, "{text}");
        assert_eq!(r.detail.as_deref(), Some(*reason), "{text}");
        assert!(!r.line().to_lowercase().contains("canary"), "{text}");
    }
    // The boundaries that pass: an ID of exactly 32 characters, 64 servers, 64 allow entries on each of them.
    for text in [
        entry(json!({"transport": "stdio", "command": "srv"}))
            .replace("\"s\"", &format!("\"{}\"", "a".repeat(32))),
        many(64, None),
        many(1, Some(64)),
        many(64, Some(64)),
    ] {
        loaded(t.load(text.as_bytes()));
    }
    // A repository's servers count with the global ones: 40 + 25 is over the limit.
    let mut text =
        json!({"version": 3, "servers": {}, "repositories": {r"C:\work\app": {"servers": {}}}});
    for i in 0..40 {
        text["servers"][format!("g{i}")] = json!({"transport": "stdio", "command": "srv"});
    }
    for i in 0..25 {
        text["repositories"][r"C:\work\app"]["servers"][format!("r{i}")] =
            json!({"transport": "stdio", "command": "srv"});
    }
    let r = t.refusal(text.to_string().as_bytes());
    assert_eq!(
        r.detail.as_deref(),
        Some("value out of range at $.repositories.*.servers")
    );
}

#[test]
fn duplicates_are_refused_anywhere() {
    let t = TestRoot::new("duplicates");
    let rows = [
        // duplicate top-level keys, also with identical values
        (r#"{"version":3,"version":3}"#, None),
        (r#"{"version":3,"mode":"G","mode":"G"}"#, None),
        // a duplicate key inside a hosts entry and inside a server entry
        (
            r#"{"version":3,"hosts":{"codex":{"mode":"G","mode":"G"}}}"#,
            None,
        ),
        (
            r#"{"version":3,"servers":{"s":{"transport":"stdio","command":"a","command":"a"}}}"#,
            None,
        ),
        // a duplicate server ID in one scope, and across the global and a repository scope
        (
            r#"{"version":3,"servers":{"s":{"transport":"stdio","command":"a"},"s":{"transport":"stdio","command":"a"}}}"#,
            None,
        ),
        (
            r#"{"version":3,"servers":{"s":{"transport":"stdio","command":"a"}},"repositories":{"C:\\r":{"servers":{"s":{"transport":"stdio","command":"a"}}}}}"#,
            Some("duplicate member at $.repositories.*.servers.*"),
        ),
        // two repository keys equal under case
        (
            r#"{"version":3,"repositories":{"C:\\Work":{"servers":{}},"c:\\work":{"servers":{}}}}"#,
            Some("duplicate member at $.repositories.*"),
        ),
        // duplicate allow entries, env names equal under case, header names equal under case
        (
            r#"{"version":3,"servers":{"s":{"transport":"stdio","command":"a","allow":["echo","echo"]}}}"#,
            Some("duplicate member at $.servers.*.allow"),
        ),
        (
            r#"{"version":3,"servers":{"s":{"transport":"stdio","command":"a","env":{"Token":"x","TOKEN":"y"}}}}"#,
            Some("duplicate member at $.servers.*.env.*"),
        ),
        (
            r#"{"version":3,"servers":{"s":{"transport":"http","url":"https://e.com/m","headers":{"X-K":"x","x-k":"y"}}}}"#,
            Some("duplicate member at $.servers.*.headers.*"),
        ),
        // a duplicate key hidden in an unknown nested value is still a duplicate
        (r#"{"version":3,"x":{"a":1,"a":2}}"#, None),
    ];
    for (text, reason) in rows {
        let r = t.refusal(text.as_bytes());
        assert_eq!(r.error, StartError::SettingsDuplicate, "{text}");
        let detail = r.detail.unwrap();
        match reason {
            Some(reason) => assert_eq!(detail, reason, "{text}"),
            None => assert!(
                detail.starts_with("duplicate member at line 1 column "),
                "{text}: {detail}"
            ),
        }
    }
}

#[test]
fn malformed_and_oversize_input_is_refused() {
    let t = TestRoot::new("malformed");
    for b in [
        &b""[..],
        b"{",
        b"{\"version\":3} x",
        b"\xEF\xBB\xBF\xEF\xBB\xBF{\"version\":3}",
        b"\xFF",
        b"{'a':1}",
    ] {
        assert_eq!(t.refusal(b).error, StartError::SettingsMalformed, "{b:?}");
    }
    // One leading byte-order mark is skipped.
    loaded(t.load(b"\xEF\xBB\xBF{\"version\":3}"));
    // Exactly 64 KiB passes the size rule; one byte more does not.
    let head = br#"{"version":3"#;
    let mut at_cap = head.to_vec();
    at_cap.resize(MAX_SETTINGS_BYTES - 1, b' ');
    at_cap.push(b'}');
    assert_eq!(at_cap.len(), MAX_SETTINGS_BYTES);
    loaded(t.load(&at_cap));
    at_cap.push(b' ');
    let r = t.refusal(&at_cap);
    assert_eq!(r.error, StartError::SettingsTooLarge);
    assert_eq!(r.detail.as_deref(), Some("file is larger than 65536 bytes"));
    // Deeply nested input ends as malformed, never as a crash.
    let deep = format!("{}{}", "[".repeat(30_000), "]".repeat(30_000));
    assert_eq!(
        t.refusal(deep.as_bytes()).error,
        StartError::SettingsMalformed
    );
}

/// R-08: the loader reads `<root>\settings.json` alone; a settings file or `.mcp.json` in the repository the key names
/// is never read.
#[test]
fn load_reads_the_fixed_file() {
    let t = TestRoot::new("ok");
    t.write(br#"{"version":3,"servers":{"synth":{"transport":"stdio","command":"synth"}}}"#);
    let repo = t.0.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("settings.json"), "not json").unwrap();
    fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"other":{"command":"other"}}}"#,
    )
    .unwrap();
    let source = repo
        .to_str()
        .unwrap()
        .trim_start_matches(r"\\?\")
        .to_owned();
    for host in [Host::ClaudeCode, Host::Codex] {
        let c = loaded(t.select(Some(host), Some(&source)));
        assert_eq!(ids(&c), ["synth"]);
    }
}

#[test]
fn load_refuses_missing_file_and_directories() {
    let t = TestRoot::new("missing");
    // A missing file is the version 3 defaults: mode G, records on, no server.
    let c = loaded(t.select(Some(Host::ClaudeCode), None));
    assert_eq!((c.profile().mode, c.profile().record), (Mode::G, true));
    assert!(ids(&c).is_empty());
    // A directory in place of the file is not a settings file.
    fs::create_dir(t.0.join("settings.json")).unwrap();
    let r = t.select(None, None).err().expect("a refusal");
    assert_eq!(
        (r.error, r.detail.as_deref()),
        (StartError::SettingsUnreadable, Some("cannot read the file"))
    );
}

#[test]
fn load_refuses_oversize_file() {
    let t = TestRoot::new("oversize");
    let mut b = VALID.as_bytes().to_vec();
    b.resize(MAX_SETTINGS_BYTES + 1, b' ');
    assert_eq!(t.refusal(&b).error, StartError::SettingsTooLarge);
    b.truncate(MAX_SETTINGS_BYTES);
    loaded(t.load(&b));
}

/// m2-run-code R6, AC-4: a registration that collides with the reserved discovery ID is refused at start, in the global
/// scope and in a repository's, and the ID is outside the name grammar.
#[test]
fn reserved_id_is_refused() {
    assert!(!valid_name(RESERVED_ID));
    let t = TestRoot::new("reserved");
    let entry = json!({"transport": "stdio", "command": "srv", "allow": ["search_tools"]});
    for (text, reason) in [
        (
            json!({"version": 3, "servers": {RESERVED_ID: entry}}),
            "unsupported value at $.servers.*",
        ),
        (
            json!({"version": 3, "repositories": {r"C:\work": {"servers": {RESERVED_ID: entry}}}}),
            "unsupported value at $.repositories.*.servers.*",
        ),
    ] {
        let r = t.refusal(text.to_string().as_bytes());
        assert_eq!(
            (r.error, r.detail.as_deref()),
            (StartError::SettingsInvalid, Some(reason)),
            "{text}"
        );
    }
}

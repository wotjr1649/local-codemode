//! N-10. Closed synthetic inputs. No live account, core or Worker. Every start reads a version 3 file that registers
//! synth by the absolute path of this layout's copy (p4-server-registry S13), as a `--host codex` start.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use codemode_gateway::broker::{Decision, Principal, Registration, Target, decide};
use codemode_gateway::downstream::START_BOUND;
use codemode_gateway::guard::{RUN_MESSAGES, SessionEnd, Violation};
use codemode_gateway::record::{
    HostCategory, JobResult, Record, Revision, read as read_record, write_at,
};
use codemode_gateway::result::RUN_KEY;
use codemode_gateway::run::CoreLaunch;
use codemode_gateway::server::{IDENTITY_REFUSED, INVALID_ARGUMENTS};
use codemode_gateway::settings::{Configuration, Host, MAX_SETTINGS_BYTES, Mode};
use codemode_gateway::start::{
    HINT_VAR, HINT_WARNING, HintResult, Refusal, StartError, expected_client_name, label,
};
use serde_json::{Value, json};

use gateway::*;

const GATEWAY: &str = "codemode-gateway.exe";
const BOUND: Duration = Duration::from_secs(15);
/// The `--host` of every start here, and so the record label of its sessions (gateway.md §10.11).
const LABEL: &str = "codex";
/// synth's one tool that the narrow lists here name.
const ECHO: &[&str] = &["echo"];
/// An `allow` that registers synth and grants nothing: it is never started.
const NONE: &[&str] = &[];
/// The tools of the three former version 2 grants (echo with two values, slow with none).
const ECHO_SLOW: &[&str] = &["echo", "slow"];

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/install.rs"]
mod install;
use install::Install;

/// The registration of a loaded file, every reference unresolved (no file here declares one).
trait Registered {
    fn registration(&self) -> Registration;
}

impl Registered for Configuration {
    fn registration(&self) -> Registration {
        Registration::from(self.registry(|_| None))
    }
}

/// A fresh, privately inherited synthetic installation: the root is the state root and holds `bin\` with the
/// executable copies. No permission changes. Never adopt or delete an existing directory.
struct Root(Install);

impl Root {
    fn new(name: &str) -> Self {
        let t = Self(Install::new(&format!("n10-{name}")));
        t.load(&t.policy("H", Some(ECHO)))
            .expect("positive control for private root");
        t
    }
    /// A version 3 file in `mode` with no record that registers synth (this layout's copy, by its absolute path)
    /// with `allow` (None: omitted, every tool synth lists). synth is `keepAlive`: the collection sweep at serve
    /// start (server-scale S5) leaves its link open, so these grant and route rows see one link per session, as
    /// they did with the background start; the stop after a collection step is the downstream and tools tests'.
    fn policy(&self, mode: &str, allow: Option<&[&str]>) -> Value {
        let mut synth = json!({"transport": "stdio", "command": self.0.synth(), "keepAlive": true});
        if let Some(allow) = allow {
            synth["allow"] = json!(allow);
        }
        json!({"version": 3, "mode": mode, "record": false, "servers": {"synth": synth}})
    }
    fn path(&self) -> PathBuf {
        self.0.settings_path()
    }
    fn dir(&self) -> PathBuf {
        self.0.bin.clone()
    }
    fn write(&self, bytes: &[u8]) {
        self.0.write_settings(bytes);
    }
    /// The current file through the real loader of a `--host codex` start with no repository key.
    fn read(&self) -> Result<Configuration, Refusal> {
        Configuration::select(&self.0.root, Some(Host::Codex), None)
    }
    fn load(&self, value: &Value) -> Result<Configuration, Refusal> {
        self.write(&serde_json::to_vec(value).unwrap());
        self.read()
    }
    fn command(&self, command: &str) -> Command {
        let mut c = self.0.command(&[command, "--host", LABEL]);
        c.env_remove(HINT_VAR)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }
    fn output(&self, command: &str) -> std::process::Output {
        bounded::run(
            &self.0.root,
            &mut self.command(command),
            Instant::now() + BOUND,
        )
    }
    fn doctor_json(&self) -> Value {
        let out = self.output("doctor");
        assert!(out.status.success() && out.stderr.is_empty());
        serde_json::from_slice(&out.stdout).unwrap()
    }
    /// One command with the Code Mode hint variable set to a fixed value, or left absent.
    fn output_with_hint(&self, command: &str, hint: Option<&str>) -> std::process::Output {
        let mut c = self.command(command);
        if let Some(value) = hint {
            c.env(HINT_VAR, value);
        }
        bounded::run(&self.0.root, &mut c, Instant::now() + BOUND)
    }
    /// Both commands on the current file; `reason` is the settings reason of a refused start (the text after
    /// `settings invalid: ` on the one stderr line of `serve`).
    fn check_commands(&self, reason: Option<&str>) {
        let valid = reason.is_none();
        let doctor = self.output("doctor");
        assert!(doctor.status.success() && doctor.stderr.is_empty());
        let line: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        assert_eq!(line["root_found"], true);
        assert_eq!(line["settings_valid"], valid);
        assert_eq!(line["mode"].is_string(), valid);
        assert_eq!(line["servers"].is_u64(), valid);
        assert!(!String::from_utf8_lossy(&doctor.stdout).contains("echo"));
        let serve = self.output("serve");
        assert_eq!(serve.status.code(), Some(if valid { 0 } else { 2 }));
        if let Some(expected) = reason {
            let report = std::str::from_utf8(&serve.stderr).expect("fixed UTF-8 error");
            assert_eq!(report.lines().count(), 1);
            assert_eq!(
                report.trim_end(),
                format!("codemode-gateway: settings invalid: {expected}"),
                "unexpected startup diagnostic"
            );
        }
        assert_eq!(serve.status.success(), valid);
        assert!(serve.stdout.is_empty());
        assert_eq!(serve.stderr.is_empty(), valid);
        assert!(!String::from_utf8_lossy(&serve.stderr).contains("echo"));
    }
}

/// The settings refusal of `result`, by its closed name.
fn refusal_of(result: Result<Configuration, Refusal>) -> Option<StartError> {
    result.err().map(|r| r.error)
}

#[test]
fn settings_selection_and_limits() {
    let t = Root::new("settings");
    t.check_commands(None);
    let v3 = t.policy("H", Some(ECHO_SLOW));
    let session = t.load(&v3).unwrap();
    assert_eq!(session.profile().mode, Mode::H);
    t.check_commands(None);
    // Version 3 is the one schema: the removed versions 1 and 2 and every other selector are refused.
    for value in [
        json!({}),
        json!(null),
        json!(-1),
        json!(2.0),
        json!("3"),
        json!(true),
        json!(1),
        json!(2),
        json!(4),
    ] {
        let mut bad = v3.clone();
        bad["version"] = value;
        assert!(t.load(&bad).is_err());
    }
    // A version 1 file relabelled as version 3: its profiles are no member of version 3.
    let mixed = json!({"version": 3,
        "profiles": {"session": {"mode": "H", "host": "codex", "record": false}},
        "servers": {"synth": {"transport": "stdio", "command": "synth", "allow": ["echo"]}}});
    assert!(t.load(&mixed).is_err());
    t.check_commands(Some("unknown member in $"));
    let mut bad = v3.clone();
    bad["servers"]["synth"]["allow"] = json!(["echo", "echo"]);
    assert_eq!(
        refusal_of(t.load(&bad)),
        Some(StartError::SettingsDuplicate)
    );
    // A missing selector and an unknown member at every level are refused as one invalid schema.
    let mut bad = v3.clone();
    bad.as_object_mut().unwrap().remove("version");
    assert_eq!(refusal_of(t.load(&bad)), Some(StartError::SettingsInvalid));
    let mut hosts = v3.clone();
    hosts["hosts"] = json!({"codex": {"mode": "H"}});
    assert!(t.load(&hosts).is_ok());
    for pointer in ["", "/hosts", "/hosts/codex", "/servers/synth"] {
        let mut bad = hosts.clone();
        bad.pointer_mut(pointer).unwrap()["unknown"] = json!(1);
        assert_eq!(
            refusal_of(t.load(&bad)),
            Some(StartError::SettingsInvalid),
            "unknown member at {pointer}"
        );
    }
    // An `allow` entry outside the grammar is refused: the wildcard, an empty name, a control character, too long.
    for name in ["*", "", "ech\u{1}o", &"e".repeat(129)] {
        let mut bad = v3.clone();
        bad["servers"]["synth"]["allow"] = json!([name]);
        assert_eq!(
            refusal_of(t.load(&bad)),
            Some(StartError::SettingsInvalid),
            "an allow entry outside the grammar"
        );
    }
    // Repeated decoded names are found at every depth of the original text, before any schema check.
    let text = v3.to_string();
    for (from, to) in [
        (r#""version":3"#, r#""version":3,"version":3"#),
        (r#""synth":{"#, r#""synth":{},"synth":{"#),
        (r#""record":false"#, r#""record":false,"rec\u006frd":false"#),
        (
            r#""transport":"stdio""#,
            r#""transport":"stdio","transport":"stdio""#,
        ),
    ] {
        assert!(text.contains(from), "fixture text changed");
        t.write(text.replacen(from, to, 1).as_bytes());
        assert_eq!(
            refusal_of(t.read()),
            Some(StartError::SettingsDuplicate),
            "repeated name for {from}"
        );
    }
    for version in [v3.to_string(), t.policy("H", None).to_string()] {
        let repeated = version.replacen(
            r#""record":false"#,
            r#""record":false,"rec\u006frd":true"#,
            1,
        );
        t.write(repeated.as_bytes());
        assert_eq!(refusal_of(t.read()), Some(StartError::SettingsDuplicate));
        let mut bytes = version.into_bytes();
        bytes.resize(MAX_SETTINGS_BYTES, b' ');
        t.write(&bytes);
        assert!(t.read().is_ok());
        bytes.push(b' ');
        t.write(&bytes);
        assert_eq!(refusal_of(t.read()), Some(StartError::SettingsTooLarge));
    }
    // No file is the version 3 default: valid, mode G, no server.
    fs::remove_file(t.path()).unwrap();
    t.check_commands(None);
    assert_eq!(t.doctor_json()["servers"], 0);
    assert_eq!(session.profile().mode, Mode::H);
}

/// p4-server-registry S2 through the production session: registration is the grant. `allow: []` registers a
/// server that is never started and grants nothing; a list grants exactly its tools, with any arguments and the schema
/// as synth lists it; an omitted `allow` grants every tool, one the listing lacks included, and never `*`. A listing
/// adds no grant. Counts come from the scripted recipient.
#[tokio::test(start_paused = true)]
async fn registration_is_the_grant() {
    let t = Root::new("grant");
    // The decision table on loaded files, by mode: Run only in G; a tool by the list alone.
    for (allow, server, tools) in [
        (Some(NONE), false, [false, false, false, false]),
        (Some(ECHO), true, [true, false, false, false]),
        (None, true, [true, true, true, false]),
    ] {
        for mode in [Mode::G, Mode::H] {
            let name = if mode == Mode::G { "G" } else { "H" };
            let cfg = t.load(&t.policy(name, allow)).unwrap();
            assert_eq!(cfg.profile().mode, mode);
            let r = cfg.registration();
            let p = Principal { mode };
            let allowed = |target: Target| decide(&r, &p, &target) == Decision::Allow;
            assert_eq!(allowed(Target::Run), mode == Mode::G);
            assert_eq!(allowed(Target::Server("synth".into())), server);
            assert!(!allowed(Target::Server("other".into())));
            for (tool, expected) in ["echo", "slow", "nope", "*"].into_iter().zip(tools) {
                assert_eq!(
                    allowed(Target::Tool("synth".into(), tool.into())),
                    expected,
                    "{name} {tool}"
                );
                assert!(!allowed(Target::Tool("other".into(), tool.into())));
            }
        }
    }

    // `allow: []`: no child, no downstream message and the same indistinguishable denial.
    let cfg = t.load(&t.policy("H", Some(NONE))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        h_session(&cfg, rev, seen, |mut w| async move {
            w.ready().await;
            settled().await;
            assert!(w.names().await.is_empty());
            assert!(denied_h(
                &w.call("synth__echo", json!({"message": "found"})).await
            ));
            assert!(denied_h(&w.call("synth__slow", json!({})).await));
            assert!(
                w.recv_within(Duration::from_millis(200)).await.is_none(),
                "nothing else is sent to the Host"
            );
        })
        .await;
        assert_eq!((probe.starts(), probe.total()), (0, 0), "{rev:?}");
    }

    // A list: one start, one list, exactly its tools with any arguments, and synth's own schema.
    for rev in [Rev::Legacy, Rev::Modern] {
        let cfg = t.load(&t.policy("H", Some(ECHO_SLOW))).unwrap();
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        h_session(&cfg, rev, seen, |mut w| async move {
            w.ready().await;
            settled().await;
            let list = w.list().await;
            let tools = list["result"]["tools"].as_array().unwrap();
            let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
            assert_eq!(names, ["synth__echo", "synth__slow"]);
            assert!(
                tools[0]["inputSchema"] == json!({"type": "object"}),
                "the schema as synth lists it"
            );
            // fail is listed by synth and still not granted: a listing adds no grant.
            assert!(denied_h(&w.call("synth__fail", json!({})).await));
            for message in ["found", "synthetic"] {
                assert!(ok_h(
                    &w.call("synth__echo", json!({"message": message})).await
                ));
            }
        })
        .await;
        assert_eq!(probe.starts(), 1);
        let calls = probe.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["params"]["name"], "echo");
        assert_eq!(calls[0]["params"]["arguments"], json!({"message": "found"}));
        assert_eq!(
            calls[1]["params"]["arguments"],
            json!({"message": "synthetic"})
        );
    }

    // Omitted: every tool synth lists, and one it does not list is still decided and sent; `*` names no tool.
    let cfg = t.load(&t.policy("H", None)).unwrap();
    let seen = Arc::new(Seen::default());
    let probe = seen.clone();
    h_session(&cfg, Rev::Modern, seen, |mut w| async move {
        w.ready().await;
        settled().await;
        assert_eq!(
            w.names().await,
            ["synth__echo", "synth__fail", "synth__slow"]
        );
        assert!(denied_h(&w.call("synth__*", json!({})).await));
        assert!(ok_h(&w.call("synth__nope", json!({})).await));
    })
    .await;
    let names: Vec<Value> = probe
        .calls()
        .iter()
        .map(|c| c["params"]["name"].clone())
        .collect();
    assert_eq!(names, [json!("nope")], "only the decided call was sent");
}

#[test]
fn isolated_bindings() {
    let t = Root::new("labels");
    for key in [
        "account",
        "tenant",
        "audience",
        "target",
        "redirect",
        "credentials",
        "url",
        "headers",
        "server_id",
    ] {
        let mut data = t.policy("H", Some(ECHO));
        data["servers"]["synth"][key] = json!("closed-label");
        assert!(t.load(&data).is_err(), "closed label {key}");
    }
    for pointer in ["", "/hosts"] {
        for key in [
            "account", "tenant", "audience", "target", "redirect", "command", "url",
        ] {
            let mut data = t.policy("H", Some(ECHO));
            data["hosts"] = json!({});
            data.pointer_mut(pointer).unwrap()[key] = json!("closed-label");
            assert!(t.load(&data).is_err(), "closed label at {pointer}");
        }
    }
    // A server is its registered ID: one outside the grammar, and the reserved one, are refused; any other registers.
    for (id, valid) in [
        ("other", true),
        ("synth", true),
        ("__codemode__", false),
        ("Synth", false),
        ("syn_th", false),
        ("", false),
    ] {
        let mut data = t.policy("H", Some(ECHO));
        let entry = data["servers"]["synth"].take();
        data["servers"] = json!({ id: entry });
        assert_eq!(t.load(&data).is_ok(), valid, "server ID {id:?}");
    }
}

// ---------------------------------------------------------------- launch records

#[derive(Clone, Copy, PartialEq, Eq)]
enum Controller {
    Operator,
    Project,
}

/// A fixed test harness record of who controls a Gateway launch. Qualification follows the controller
/// field alone. Arguments that look the same never establish trust, and neither does an accepted start.
#[derive(Clone, Copy)]
struct LaunchRecord {
    controller: Controller,
    exe: &'static str,
    args: [&'static str; 3],
    endpoints: &'static str,
}

impl LaunchRecord {
    fn qualifies(&self, host: &str) -> bool {
        self.controller == Controller::Operator
            && self.exe == GATEWAY
            && self.args == ["serve", "--host", host]
            && self.endpoints == "stdio"
    }
}

async fn h_session<F, Fut>(cfg: &Configuration, rev: Rev, seen: Arc<Seen>, script: F)
where
    F: FnOnce(Wire) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    assert_eq!(h_session_end(cfg, rev, seen, script).await, SessionEnd::Eof);
}

/// One H session over the scripted synth with no core; how it ended is the caller's to judge.
async fn h_session_end<F, Fut>(
    cfg: &Configuration,
    rev: Rev,
    seen: Arc<Seen>,
    script: F,
) -> SessionEnd
where
    F: FnOnce(Wire) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let registration = cfg.registration();
    let profile = cfg.profile();
    let (end, _) = session(
        &registration,
        LABEL,
        profile,
        rev,
        synth(seen),
        CoreLaunch::unavailable(),
        script,
    )
    .await;
    end
}

/// An H or G session over the scripted synth with one scripted addition and no core, ending at the Host's end of input.
async fn h_session_after<F, Fut>(
    cfg: &Configuration,
    rev: Rev,
    seen: Arc<Seen>,
    after: After,
    script: F,
) where
    F: FnOnce(Wire) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let registration = cfg.registration();
    let profile = cfg.profile();
    let (end, _) = session(
        &registration,
        LABEL,
        profile,
        rev,
        synth_after(seen, after),
        CoreLaunch::unavailable(),
        script,
    )
    .await;
    assert_eq!(end, SessionEnd::Eof);
}

fn codemode(r: &Value) -> &Value {
    &r["result"]["structuredContent"]["codemode"]
}

/// The Gateway's ledger of a run: a good run keeps it in `_meta`, any other shows it (short-tool-text S3).
fn run_ledger(r: &Value) -> &Value {
    let run = &r["result"]["_meta"][RUN_KEY];
    if run.is_null() {
        &codemode(r)["run"]
    } else {
        run
    }
}

/// The scripted core's reply to an input it does not know: the actual validator is covered by the core's own tests.
fn rejected() -> Value {
    execution(
        "rejected",
        Value::Null,
        json!({"code": "InvalidRequest", "stage": "Validated", "message": "m"}),
        "deferred",
        json!([]),
    )
}

const RESERVED: [(&str, &str); 2] = [
    ("__codemode__", "search_tools"),
    ("__codemode__", "get_tool_definition"),
];

/// The pairs the Gateway announces to the core: the listed ones, then the two reserved discovery pairs.
fn announced(pairs: &[(&str, &str)]) -> Value {
    Value::Array(
        pairs
            .iter()
            .chain(RESERVED.iter())
            .map(|(server, tool)| json!({"server_id": server, "tool_id": tool}))
            .collect(),
    )
}

// ---------------------------------------------------------------- N10-02

fn hint_rows(t: &Root, rows: &[(Option<&str>, &str)]) {
    for (value, verdict) in rows {
        let out = t.output_with_hint("doctor", *value);
        assert!(out.status.success() && out.stderr.is_empty());
        let line: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(line["hint"], *verdict);
    }
}

/// Both Hosts in both modes through `hosts.<host>.mode`, which wins over the file's `mode` (gateway.md §10.3). A client
/// name selects nothing and is not checked (p4-server-registry S9); an initialize without a well-formed client identity
/// is still the guard's fixed refusal.
#[tokio::test(start_paused = true)]
async fn profile_modes() {
    let t = Root::new("modes");
    let mut qualified = 0;
    for (host, mode) in [
        (Host::ClaudeCode, Mode::G),
        (Host::ClaudeCode, Mode::H),
        (Host::Codex, Mode::G),
        (Host::Codex, Mode::H),
    ] {
        let (name, other_mode) = match mode {
            Mode::G => ("G", "H"),
            Mode::H => ("H", "G"),
        };
        let host_name = label(Some(host));
        let mut data = t.policy(other_mode, Some(ECHO_SLOW));
        data["hosts"] = json!({ host_name: {"mode": name} });
        t.write(&serde_json::to_vec(&data).unwrap());
        let cfg = Configuration::select(&t.0.root, Some(host), None).unwrap();
        let profile = cfg.profile();
        assert_eq!(profile.mode, mode);
        let registration = cfg.registration();
        // The same arguments and endpoints are launched by the operator or by project content. Both start and
        // serve identically; only the operator's record can support the isolation premise.
        let operator = LaunchRecord {
            controller: Controller::Operator,
            exe: GATEWAY,
            args: ["serve", "--host", host_name],
            endpoints: "stdio",
        };
        let lookalike = LaunchRecord {
            controller: Controller::Project,
            ..operator
        };
        assert!(operator.qualifies(host_name) && !lookalike.qualifies(host_name));
        assert!(
            !operator.qualifies("other"),
            "another Host is another record"
        );
        let other = expected_client_name(if host == Host::Codex {
            Host::ClaudeCode
        } else {
            Host::Codex
        });
        for rev in [Rev::Legacy, Rev::Modern] {
            for record in [operator, lookalike] {
                if record.qualifies(host_name) {
                    qualified += 1;
                }
                let seen = Arc::new(Seen::default());
                let probe = seen.clone();
                let (core, mut peers) = fake_cores();
                let (end, rec) = session(
                    &registration,
                    host_name,
                    profile,
                    rev,
                    synth(seen),
                    core,
                    |mut w| async move {
                        w.name = expected_client_name(host);
                        w.ready().await;
                        settled().await;
                        let names = w.names().await;
                        if mode == Mode::G {
                            assert_eq!(names, ["run_code"]);
                            // The collection sweep started the link and listed once (server-scale S5); the G list
                            // sends nothing.
                            assert_eq!(
                                (probe.starts(), probe.lists()),
                                (1, 1),
                                "a list sends nothing"
                            );
                            let results = discover(
                                &mut w,
                                &mut peers,
                                &[
                                    ("search_tools", json!({"query": "o"})),
                                    (
                                        "get_tool_definition",
                                        json!({"server_id": "synth", "tool_id": "fail"}),
                                    ),
                                ],
                            )
                            .await;
                            let items = results[0]["result"]["structuredContent"]["items"].clone();
                            let ids: Vec<&str> = items
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|i| i["tool_id"].as_str().unwrap())
                                .collect();
                            assert_eq!(ids, ["echo", "slow"]);
                            assert!(
                                gateway_error(&results[1])
                                    == ("AuthorizationDenied".to_owned(), None),
                                "a hidden tool is denied"
                            );
                            let h_name = w.call("synth__echo", json!({"message": "found"})).await;
                            assert!(denied_h(&h_name), "no H exposure in G");
                        } else {
                            assert_eq!(names, ["synth__echo", "synth__slow"]);
                            for foreign in ["search_tools", "get_tool_definition", "run_code"] {
                                let r = w.call(foreign, json!({"query": "o"})).await;
                                assert!(denied_h(&r), "no G exposure in H");
                            }
                        }
                        if w.rev == Rev::Modern {
                            // Every request may carry its own identity. Another Host's client name and an absent
                            // identity get the same list, and claims in metadata select nothing.
                            let expected: Vec<&str> = names.iter().map(String::as_str).collect();
                            let mut wrong = w.meta();
                            wrong[META_INFO] = json!({"name": other, "version": "1"});
                            let mut absent = w.meta();
                            absent.as_object_mut().unwrap().remove(META_INFO);
                            absent["profile"] = json!("other");
                            absent["mode"] = json!("H");
                            for meta in [wrong, absent] {
                                let r = w.request_raw("tools/list", json!({"_meta": meta})).await;
                                let again: Vec<&str> = r["result"]["tools"]
                                    .as_array()
                                    .unwrap_or_else(|| panic!("an identity refused"))
                                    .iter()
                                    .map(|t| t["name"].as_str().unwrap())
                                    .collect();
                                assert_eq!(again, expected);
                            }
                        }
                    },
                )
                .await;
                assert_eq!(end, SessionEnd::Eof);
                assert_eq!((rec.profile.as_str(), rec.mode), (host_name, mode));
            }
            if rev == Rev::Legacy {
                // The 2025-11-25 identity arrives in initialize. Another Host's client name is accepted and selects
                // nothing. A missing clientInfo is refused by the guard itself before the SDK, which stays open until
                // the Host's input ends: Eof. Neither sends anything to the recipient or starts a core.
                for (client, accepted) in [
                    (json!({"name": other, "version": "1"}), true),
                    (Value::Null, false),
                ] {
                    let (core, peers) = fake_cores();
                    let seen = Arc::new(Seen::default());
                    let probe = seen.clone();
                    let (end, _) = session(
                        &registration,
                        host_name,
                        profile,
                        rev,
                        synth(seen),
                        core,
                        |mut w| async move {
                            let r = w.initialize(client).await;
                            if accepted {
                                assert!(
                                    r["result"]["protocolVersion"] == "2025-11-25",
                                    "another client name is accepted"
                                );
                            } else {
                                assert!(r.get("result").is_none(), "no initialize result");
                                assert!(
                                    r["error"]
                                        == json!({"code": -32602, "message": IDENTITY_REFUSED}),
                                    "the fixed identity refusal"
                                );
                            }
                            assert!(
                                w.recv_within(Duration::from_millis(200)).await.is_none(),
                                "nothing follows the answer"
                            );
                        },
                    )
                    .await;
                    assert!(end == SessionEnd::Eof, "disposition of the initialize");
                    // The collection sweep at serve start lists once whatever the Host's identity
                    // (server-scale S5).
                    assert!(
                        (probe.lists(), probe.calls().len(), peers.starts()) == (1, 0, 0),
                        "an initialize lists, calls and starts nothing"
                    );
                }
            }
        }
    }
    assert_eq!(
        qualified, 8,
        "one operator record for each Host, mode and revision"
    );

    // The environment hint through the real commands. A contradiction is the version 3 warning, not a refusal.
    t.load(&t.policy("G", Some(ECHO_SLOW))).unwrap();
    hint_rows(
        &t,
        &[
            (None, "UNVERIFIED"),
            (Some("0"), "match"),
            (Some("1"), "contradiction"),
            (Some("true"), "UNVERIFIED"),
        ],
    );
    let warned = t.output_with_hint("serve", Some("1"));
    assert_eq!(warned.status.code(), Some(0));
    assert!(warned.stdout.is_empty());
    assert!(
        String::from_utf8(warned.stderr).unwrap().trim_end() == HINT_WARNING,
        "unexpected startup diagnostic"
    );
    t.load(&t.policy("H", Some(ECHO_SLOW))).unwrap();
    hint_rows(
        &t,
        &[
            (None, "UNVERIFIED"),
            (Some("1"), "match"),
            (Some("0"), "UNVERIFIED"),
        ],
    );
}

// ---------------------------------------------------------------- N10-04

#[tokio::test(start_paused = true)]
async fn g_run_code_needs_no_grant() {
    let t = Root::new("run");
    let g_session = |cfg: &Configuration| (cfg.registration(), cfg.profile());

    // 1. A server with `allow: []` and so an empty downstream set: the mode alone permits the run, one submission to
    // the fake core, unchanged, with only the reserved pairs announced. A scripted rejection reaches the Host with no
    // downstream effect, and the registered server is never started.
    let cfg = t.load(&t.policy("G", Some(NONE))).unwrap();
    let (registration, profile) = g_session(&cfg);
    for rev in [Rev::Legacy, Rev::Modern] {
        let (core, mut peers) = fake_cores();
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        let (end, _) = session(
            &registration,
            LABEL,
            profile,
            rev,
            synth(seen),
            core,
            |mut w| async move {
                w.ready().await;
                let id = w.start_call("run_code", json!({"code": "1+1"})).await;
                let mut core = peers.next().await;
                let run = core.open().await;
                assert!(
                    run == json!({"type": "run", "run": 0, "code": "1+1", "timeout_seconds": 120}),
                    "the run frame"
                );
                assert!(core.announced == announced(&[]), "the announced pairs");
                core.result(rejected()).await;
                let r = w.recv().await;
                assert!(r["id"] == json!(id), "the answer carries the call id");
                assert!(
                    codemode(&r)["error"] == "InvalidRequest",
                    "the scripted rejection"
                );
                assert!(codemode(&r)["run"]["status"] == "rejected");
                assert!(codemode(&r)["run"]["calls"] == json!([]));
                assert_eq!(peers.starts(), 1);
                assert_eq!((probe.starts(), probe.total()), (0, 0));
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof);
    }

    // 2. One tool in the list. The announcement lists the pair. The relayed call decides again: on the tool, never on
    // the arguments.
    let cfg = t.load(&t.policy("G", Some(ECHO))).unwrap();
    let (registration, profile) = g_session(&cfg);
    let (core, mut peers) = fake_cores();
    let seen = Arc::new(Seen::default());
    let probe = seen.clone();
    let (end, _) = session(
        &registration,
        LABEL,
        profile,
        Rev::Modern,
        synth(seen),
        core,
        |mut w| async move {
            for (tool, args, allowed) in [
                ("echo", json!({"message": "synthetic"}), true),
                ("echo", json!({"message": "found"}), true),
                ("slow", json!({}), false),
            ] {
                w.start_call("run_code", json!({"code": "1+1"})).await;
                let mut core = peers.next().await;
                core.open().await;
                assert_eq!(core.announced, announced(&[("synth", "echo")]));
                core.started().await;
                let outcome = core.call(0, "synth", tool, args.clone()).await;
                if allowed {
                    assert_eq!(outcome["status"], "response_received");
                    assert!(
                        outcome["result"]["structuredContent"] == args,
                        "the recipient's answer"
                    );
                } else {
                    assert!(
                        outcome
                            == json!({"status": "not_dispatched", "error": gw_body("AuthorizationDenied")}),
                        "the relay denial"
                    );
                }
                let state = if allowed { "response_received" } else { "not_dispatched" };
                core.result(completed(json!(null), json!([]), json!([call_entry(0, state)])))
                    .await;
                let r = w.recv().await;
                assert!(r["result"].get("isError").is_none(), "relay case {allowed}");
            }
            assert_eq!(peers.starts(), 3);
            assert_eq!(probe.calls().len(), 2, "only the listed tool reached the recipient");
        },
    )
    .await;
    assert_eq!(end, SessionEnd::Eof);

    // 3. An omitted `allow` is announced as one wildcard pair of its server (p4-server-registry S8,
    // S16), from the registry alone: nothing is listed, started or sent for it. Every tool of that server is then decided
    // at the call, any name of the grammar admitted and `*` never a tool.
    let cfg = t.load(&t.policy("G", None)).unwrap();
    let (registration, profile) = g_session(&cfg);
    let (core, mut peers) = fake_cores();
    let seen = Arc::new(Seen::default());
    let probe = seen.clone();
    let (end, _) = session(
        &registration,
        LABEL,
        profile,
        Rev::Modern,
        synth(seen),
        core,
        |mut w| async move {
            w.ready().await;
            settled().await;
            let total = probe.total();
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = peers.next().await;
            let run = core.open().await;
            assert!(
                run["code"] == "1+1" && core.announced == announced(&[("synth", "*")]),
                "the announcement with the wildcard pair"
            );
            assert_eq!(probe.total(), total, "the announcement sent nothing");
            core.started().await;
            let outcome = core.call(0, "synth", "fail", json!({})).await;
            assert_eq!(outcome["status"], "response_received");
            let outcome = core.call(1, "synth", "*", json!({})).await;
            assert!(
                outcome
                    == json!({"status": "not_dispatched", "error": gw_body("AuthorizationDenied")}),
                "the wildcard names no tool"
            );
            core.result(completed(
                json!(null),
                json!([]),
                json!([
                    call_entry(0, "response_received"),
                    call_entry(1, "not_dispatched")
                ]),
            ))
            .await;
            let r = w.recv().await;
            assert!(r["result"].get("isError").is_none());
            let names: Vec<Value> = probe
                .calls()
                .iter()
                .map(|c| c["params"]["name"].clone())
                .collect();
            assert_eq!(names, [json!("fail")]);
        },
    )
    .await;
    assert_eq!(end, SessionEnd::Eof);

    // 4. The run needs no grant, the announcement comes from the list and arguments are not filtered.
    let cfg = t.load(&t.policy("G", Some(ECHO))).unwrap();
    let (registration, profile) = g_session(&cfg);
    let (core, mut peers) = fake_cores();
    let seen = Arc::new(Seen::default());
    let probe = seen.clone();
    let (end, _) = session(
        &registration,
        LABEL,
        profile,
        Rev::Modern,
        synth(seen),
        core,
        |mut w| async move {
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = peers.next().await;
            core.open().await;
            assert_eq!(core.announced, announced(&[("synth", "echo")]));
            core.started().await;
            let outcome = core
                .call(0, "synth", "echo", json!({"message": "Found"}))
                .await;
            assert_eq!(outcome["status"], "response_received");
            core.result(completed(
                json!(null),
                json!([]),
                json!([call_entry(0, "response_received")]),
            ))
            .await;
            let _ = w.recv().await;
            assert_eq!(probe.calls().len(), 1);
        },
    )
    .await;
    assert_eq!(end, SessionEnd::Eof);

    // 5. H never starts a core, with a list or with an omitted `allow`.
    for value in [t.policy("H", Some(ECHO_SLOW)), t.policy("H", None)] {
        let cfg = t.load(&value).unwrap();
        let (core, peers) = fake_cores();
        let registration = cfg.registration();
        let profile = cfg.profile();
        let (end, _) = session(
            &registration,
            LABEL,
            profile,
            Rev::Legacy,
            synth(Arc::default()),
            core,
            |mut w| async move {
                w.ready().await;
                let r = w.call("run_code", json!({"code": "1+1"})).await;
                assert!(denied_h(&r));
                assert_eq!(peers.starts(), 0);
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof);
    }
}

// ---------------------------------------------------------------- N10-05 and N10-06

fn structured(r: &Value) -> &Value {
    &r["result"]["structuredContent"]
}

/// N10-05: discovery shows only what the decision allows and never sends a tool call. A denial is one fixed answer
/// for every kind of miss and sends nothing; counters of list pages and tool calls stay independent. The schema is
/// the one synth lists. The link starts with the session (p4-server-registry S7), charged to no request.
#[tokio::test(start_paused = true)]
async fn discovery() {
    let t = Root::new("discovery");
    let cfg = t.load(&t.policy("G", Some(ECHO))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        let (core, mut peers) = fake_cores();
        let registration = cfg.registration();
        let (end, _) = session(
            &registration,
            LABEL,
            cfg.profile(),
            rev,
            synth(seen),
            core,
            |mut w| async move {
                w.ready().await;
                settled().await;
                assert_eq!(w.names().await, ["run_code"]);
                // The collection sweep's start and list (server-scale S5); the G list sends nothing.
                assert_eq!((probe.starts(), probe.lists()), (1, 1));
                let negotiation = probe.total();
                // Every miss is the same denial and sends nothing: a tool nobody granted, one that does not exist, another
                // server, and a decision for a tool synth could never list.
                let misses = [
                    ("synth", "fail"),
                    ("synth", "slow"),
                    ("synth", "nope"),
                    ("synth", "Echo"),
                    ("other", "echo"),
                    ("__codemode__", "search_tools"),
                ]
                .map(|(server, tool)| {
                    (
                        "get_tool_definition",
                        json!({"server_id": server, "tool_id": tool}),
                    )
                });
                let mut denials = Vec::new();
                for r in discover(&mut w, &mut peers, &misses).await {
                    assert!(
                        gateway_error(&r) == ("AuthorizationDenied".to_owned(), None),
                        "a denied definition"
                    );
                    denials.push(r["result"].clone());
                }
                assert!(
                    denials.len() == 6 && denials.windows(2).all(|p| p[0] == p[1]),
                    "one answer for every miss"
                );
                // Argument shapes are refused before any decision or send.
                let bad = [
                    ("get_tool_definition", json!({"server_id": "synth"})),
                    (
                        "get_tool_definition",
                        json!({"server_id": "synth", "tool_id": "echo", "x": 1}),
                    ),
                    (
                        "get_tool_definition",
                        json!({"server_id": 1, "tool_id": "echo"}),
                    ),
                    ("search_tools", json!({"query": "q".repeat(257)})),
                    ("search_tools", json!({"query": "o", "cursor": "7"})),
                    ("search_tools", json!({"query": "o", "cursor": "020"})),
                    ("search_tools", json!({"query": "o", "cursor": 20})),
                    ("search_tools", json!({"query": "o", "extra": 1})),
                ];
                for r in discover(&mut w, &mut peers, &bad).await {
                    assert_eq!(gateway_error(&r).0, "InvalidRequest");
                }
                assert_eq!(
                    (probe.starts(), probe.total()),
                    (1, negotiation),
                    "no other start, no message"
                );

                // The allowed operations: a search reads the catalog the collection step filled (server-scale S5) and
                // sends nothing, a definition fetches one list page, and neither calls a tool.
                let found = &discover(
                    &mut w,
                    &mut peers,
                    &[("search_tools", json!({"query": "ECHO"}))],
                )
                .await[0];
                let items = structured(found)["items"].as_array().unwrap().clone();
                assert_eq!(items.len(), 1);
                assert_eq!(
                    (&items[0]["server_id"], &items[0]["tool_id"]),
                    (&json!("synth"), &json!("echo"))
                );
                assert!(structured(found).get("next_cursor").is_none());
                assert_eq!((probe.starts(), probe.lists()), (1, 1));
                let none = &discover(
                    &mut w,
                    &mut peers,
                    &[("search_tools", json!({"query": "zzzz"}))],
                )
                .await[0];
                assert_eq!(structured(none)["items"], json!([]));
                assert_eq!(probe.lists(), 1);
                let echo = json!({"server_id": "synth", "tool_id": "echo"});
                let def = &discover(&mut w, &mut peers, &[("get_tool_definition", echo)]).await[0];
                let def = structured(def);
                assert_eq!(
                    (&def["server_id"], &def["tool_id"]),
                    (&json!("synth"), &json!("echo"))
                );
                assert!(
                    def["input_schema"] == json!({"type": "object"}),
                    "unchanged"
                );
                assert_eq!(probe.lists(), 2);
                // A canonical cursor is valid syntax. Its range is judged against the matched set from the catalog,
                // so the answer is still InvalidRequest and nothing is fetched.
                let beyond = json!({"query": "o", "cursor": "20"});
                let r = &discover(&mut w, &mut peers, &[("search_tools", beyond)]).await[0];
                assert_eq!(gateway_error(r).0, "InvalidRequest");
                assert_eq!((probe.starts(), probe.lists()), (1, 2));
                // A denial after the start still sends nothing.
                let slow = json!({"server_id": "synth", "tool_id": "slow"});
                let r = &discover(&mut w, &mut peers, &[("get_tool_definition", slow)]).await[0];
                assert_eq!(gateway_error(r).0, "AuthorizationDenied");
                assert_eq!((probe.starts(), probe.lists()), (1, 2));
                assert!(probe.calls().is_empty(), "discovery never calls a tool");
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof);
    }
}

/// N10-06: the H name route. Only the exact "server__tool" of an allowed tool is a tool; every alias, case variant
/// and foreign name is the same unknown tool and sends nothing. A listed tool takes any object. Denied calls leave the
/// recipient's counters alone and ids stay strictly increasing.
#[tokio::test(start_paused = true)]
async fn tool_routes() {
    let t = Root::new("routes");
    let cfg = t.load(&t.policy("H", Some(ECHO))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        h_session(&cfg, rev, seen, |mut w| async move {
            w.ready().await;
            settled().await;
            let negotiation = probe.total();
            for alias in [
                "synth__fail",
                "synth_echo",
                "Synth__echo",
                "synth__Echo",
                "synth__echo ",
                "synth__echo__x",
                "synth__",
                "other__echo",
                "echo",
                "__echo",
                "__codemode__search_tools",
                "search_tools",
                "run_code",
            ] {
                let r = w.call(alias, json!({"message": "found"})).await;
                assert!(denied_h(&r), "an alias");
            }
            assert_eq!((probe.starts(), probe.total()), (1, negotiation));
            let names = w.names().await;
            assert_eq!(names, vec!["synth__echo"]);
            assert_eq!(probe.lists(), 1);
            // A tool synth lists that the list does not name.
            let slow = w.call("synth__slow", json!({})).await;
            assert!(!ok_h(&slow));
            assert!(denied_h(&slow));
            // Counters: every call of the listed tool is sent, in order and unchanged, under strictly increasing
            // numeric ids, whatever object it takes.
            let sequence = [
                (json!({"message": "synthetic"}), true),
                (json!({"message": "other"}), true),
                (json!({"message": "found"}), true),
                (json!({"message": "Found"}), true),
                (json!({"anything": [1, {"x": null}]}), true),
                (json!({"message": "synthetic"}), true),
            ];
            for (arguments, allowed) in &sequence {
                let before = probe.total();
                let r = w.call("synth__echo", arguments.clone()).await;
                assert_eq!(ok_h(&r), *allowed, "the exact decision");
                assert_eq!(denied_h(&r), !*allowed);
                assert_eq!(
                    probe.total(),
                    before + usize::from(*allowed),
                    "only allowed calls are sent"
                );
            }
            // The recipient's payloads, in order, from an expectation built apart from the sends above.
            let expected: Vec<Value> = sequence
                .iter()
                .filter(|(_, allowed)| *allowed)
                .map(|(arguments, _)| arguments.clone())
                .collect();
            assert_eq!(expected.len(), 6);
            let calls: Vec<Value> = probe
                .calls()
                .into_iter()
                .filter(|c| c["params"]["name"] == "echo")
                .collect();
            let received: Vec<Value> = calls
                .iter()
                .map(|c| c["params"]["arguments"].clone())
                .collect();
            assert_eq!(received, expected);
            let ids: Vec<u64> = calls.iter().map(|c| c["id"].as_u64().unwrap()).collect();
            assert!(
                ids.windows(2).all(|p| p[0] < p[1]),
                "numeric, strictly increasing"
            );
        })
        .await;
    }
}

/// p4-server-registry S8 through the production session, several servers in ID order: alpha (a list), beta (omitted
/// `allow`), delta (`allow: []`), epsilon (a peer that never answers, so its link is still starting) and gamma
/// (whose listing fails with a JSON-RPC error). A G search returns the hits of alpha and beta by server ID, then by
/// tool name, and one fixed line per server left out (epsilon, still starting, and gamma, failing), naming its ID and
/// code; delta is skipped without a message. A definition decides first and reads only its named server. An H list
/// returns the allowed tools of every server in ID order, the failing server left out and counted, and an H call
/// splits its name at the first `__`.
#[tokio::test(start_paused = true)]
async fn search_definition_and_h_across_servers() {
    let t = Root::new("servers");
    let entry = |allow: Option<&[&str]>| {
        let mut e = json!({"transport": "stdio", "command": t.0.synth()});
        if let Some(allow) = allow {
            e["allow"] = json!(allow);
        }
        e
    };
    let servers = json!({"alpha": entry(Some(ECHO_SLOW)), "beta": entry(None), "delta": entry(Some(NONE)),
        "epsilon": entry(Some(ECHO)), "gamma": entry(Some(ECHO))});
    let found = |pairs: &[(&str, &str)]| -> Value {
        let description = |tool: &str| match tool {
            "echo" => "Returns the arguments as JSON text and as structuredContent.",
            "fail" => "Returns a tool error.",
            _ => "Answers after 7 seconds.",
        };
        let items: Vec<Value> = pairs
            .iter()
            .map(|(s, tool)| {
                json!({"server_id": s, "tool_id": tool, "description": description(tool),
                    "ts": "type Input = {};"})
            })
            .collect();
        json!({ "items": items })
    };

    // G: search, definitions.
    let cfg = t
        .load(&json!({"version": 3, "mode": "G", "record": false, "servers": servers}))
        .unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen: [Arc<Seen>; 4] = Default::default();
        let held = Arc::default();
        let launch = per_server(vec![
            ("alpha", synth(seen[0].clone())),
            ("beta", synth(seen[1].clone())),
            ("delta", synth(seen[2].clone())),
            ("epsilon", stalled(held)),
            ("gamma", synth_after(seen[3].clone(), After::ListRpcError)),
        ]);
        let probes = seen.clone();
        let (core, mut peers) = fake_cores();
        let (end, rec) = session(
            &cfg.registration(),
            LABEL,
            cfg.profile(),
            rev,
            launch,
            core,
            |mut w| async move {
                w.ready().await;
                // The first sweep ends once epsilon's start has passed its bound and gamma's step has failed.
                tokio::time::sleep(START_BOUND + Duration::from_secs(5)).await;
                let def = |server: &str, tool: &str| {
                    (
                        "get_tool_definition",
                        json!({"server_id": server, "tool_id": tool}),
                    )
                };
                let results = discover(
                    &mut w,
                    &mut peers,
                    &[("search_tools", json!({"query": "o"})), def("beta", "fail")],
                )
                .await;
                let (r, ok) = (&results[0], &results[1]);
                assert!(
                    ok_h(r),
                    "{rev:?}: a search with servers left out is a result"
                );
                let mut want = found(&[
                    ("alpha", "echo"),
                    ("alpha", "slow"),
                    ("beta", "echo"),
                    ("beta", "fail"),
                    ("beta", "slow"),
                ]);
                want["incomplete"] = json!({"epsilon": "unavailable: Timeout",
                    "gamma": "unavailable: DownstreamError"});
                assert_eq!(r["result"]["structuredContent"], want, "{rev:?}");
                assert_eq!(
                    r["result"]["content"][0]["text"],
                    want.to_string(),
                    "{rev:?}: the text names each server left out"
                );
                assert_eq!(
                    (
                        &ok["result"]["structuredContent"]["server_id"],
                        &ok["result"]["structuredContent"]["tool_id"]
                    ),
                    (&json!("beta"), &json!("fail")),
                    "{rev:?}: an omitted allow grants every tool"
                );
                let lists = probes.iter().map(|p| p.lists()).collect::<Vec<_>>();
                let denied = [
                    def("alpha", "fail"),
                    def("delta", "echo"),
                    def("zeta", "echo"),
                ];
                let results = discover(&mut w, &mut peers, &denied).await;
                for (r, (_, asked)) in results.iter().zip(&denied) {
                    assert_eq!(
                        gateway_error(r),
                        ("AuthorizationDenied".to_owned(), None),
                        "{rev:?}: {asked}"
                    );
                }
                assert_eq!(
                    probes.iter().map(|p| p.lists()).collect::<Vec<_>>(),
                    lists,
                    "{rev:?}: a denial sends nothing"
                );
                let failing = &discover(&mut w, &mut peers, &[def("gamma", "echo")]).await[0];
                assert_eq!(
                    gateway_error(failing),
                    ("DownstreamError".to_owned(), None),
                    "{rev:?}: an unavailable server gives its own code"
                );
                // The definition read gamma's listing only; the failing link stays usable.
                assert_eq!(
                    probes.iter().map(|p| p.lists()).collect::<Vec<_>>(),
                    [lists[0], lists[1], 0, lists[3] + 1],
                    "{rev:?}: the named server's listing only"
                );
                assert_eq!(probes[2].starts(), 0, "{rev:?}: allow [] is never started");
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof, "{rev:?}");
        assert!(
            rec.codes.downstream_error >= 1,
            "{rev:?}: the failure is counted"
        );
    }

    // H: the list in ID order with the failing server left out and counted; names split at the first `__`.
    let mut servers = servers;
    servers.as_object_mut().unwrap().remove("epsilon");
    let cfg = t
        .load(&json!({"version": 3, "mode": "H", "record": false, "servers": servers}))
        .unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen: [Arc<Seen>; 4] = Default::default();
        let launch = per_server(vec![
            ("alpha", synth(seen[0].clone())),
            ("beta", synth(seen[1].clone())),
            ("delta", synth(seen[2].clone())),
            ("gamma", synth_after(seen[3].clone(), After::ListRpcError)),
        ]);
        let probes = seen.clone();
        let (end, rec) = session(
            &cfg.registration(),
            LABEL,
            cfg.profile(),
            rev,
            launch,
            CoreLaunch::unavailable(),
            |mut w| async move {
                w.ready().await;
                assert_eq!(
                    w.names().await,
                    [
                        "alpha__echo",
                        "alpha__slow",
                        "beta__echo",
                        "beta__fail",
                        "beta__slow"
                    ],
                    "{rev:?}"
                );
                for (name, sent) in [
                    ("beta__a_b", "a_b"),
                    ("beta__x__y", "x__y"),
                    ("gamma__echo", "echo"),
                ] {
                    let r = w.call(name, json!({})).await;
                    assert!(ok_h(&r), "{rev:?}: {name}");
                    let server = if name.starts_with("beta") { 1 } else { 3 };
                    let last = probes[server].calls().last().cloned().unwrap_or_default();
                    assert_eq!(
                        last["params"]["name"], sent,
                        "{rev:?}: {name} split at the first __"
                    );
                }
                for name in [
                    "alpha__fail",
                    "delta__echo",
                    "gamma__slow",
                    "beta_echo",
                    "__beta__echo",
                ] {
                    assert!(denied_h(&w.call(name, json!({})).await), "{rev:?}: {name}");
                }
                assert_eq!(probes[0].calls().len(), 0, "{rev:?}: nothing reached alpha");
                assert_eq!(probes[2].starts(), 0, "{rev:?}: allow [] is never started");
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof, "{rev:?}");
        assert_eq!(
            rec.codes.downstream_error, 1,
            "{rev:?}: the left-out server is counted"
        );
    }
}

/// p4-server-registry S8 (review R1), with server-scale S5: inside one run, a link lost outside a listing leaves only
/// its own server out of the run's later live discoveries. a's call result reaches the core, then a's output ends (its
/// exit) with no listing in progress; the same run's search still answers from both catalog entries (an exit does not
/// close a for the process), a definition of b is b's own, and one of a is a's own ServerUnavailable. Nothing more
/// reaches a and a is not started again in the run.
#[tokio::test(start_paused = true)]
async fn a_link_lost_outside_a_listing_leaves_only_its_server_out_in_the_run() {
    let t = Root::new("lost-outside");
    // keepAlive: the collection sweep's connection stays the one the test's SynthCtl drives.
    let entry =
        json!({"transport": "stdio", "command": t.0.synth(), "allow": ["echo"], "keepAlive": true});
    let cfg = t
        .load(&json!({"version": 3, "mode": "G", "record": false,
            "servers": {"a": entry.clone(), "b": entry}}))
        .unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen: [Arc<Seen>; 2] = Default::default();
        let ctl = SynthCtl::new();
        let launch = per_server(vec![
            ("a", synth_ctl(seen[0].clone(), Down::V2025, ctl.clone())),
            ("b", synth(seen[1].clone())),
        ]);
        let (core, mut peers) = fake_cores();
        let probes = seen.clone();
        let (end, _) = session(
            &cfg.registration(),
            LABEL,
            cfg.profile(),
            rev,
            launch,
            core,
            |mut w| async move {
                w.ready().await;
                settled().await;
                w.start_call("run_code", json!({"code": "1+1"})).await;
                let mut core = peers.next().await;
                core.open().await;
                core.started().await;
                let called = core
                    .call(0, "a", "echo", json!({"message": "synthetic"}))
                    .await;
                assert_eq!(called["status"], "response_received", "{rev:?}: {called}");
                // a exits after its result reached the core, with no listing in progress.
                observe_close(&ctl).await;
                let found = core
                    .call(1, "__codemode__", "search_tools", json!({"query": "echo"}))
                    .await;
                // An exit does not close a for the process: its catalog entry keeps answering until a refresh
                // (server-scale S5), and the search sends nothing.
                let echo = "Returns the arguments as JSON text and as structuredContent.";
                let ts = "type Input = {};";
                let want = json!({"items": [
                    {"server_id": "a", "tool_id": "echo", "description": echo, "ts": ts},
                    {"server_id": "b", "tool_id": "echo", "description": echo, "ts": ts}]});
                assert_eq!(
                    found,
                    json!({"status": "response_received", "result": {
                        "content": [{"type": "text", "text": want.to_string()}],
                        "isError": false, "structuredContent": want}}),
                    "{rev:?}: both entries from the catalog"
                );
                let def = |server: &str| json!({"server_id": server, "tool_id": "echo"});
                let b = core
                    .call(2, "__codemode__", "get_tool_definition", def("b"))
                    .await;
                assert_eq!(b["status"], "response_received", "{rev:?}: {b}");
                assert_eq!(
                    (
                        &b["result"]["structuredContent"]["server_id"],
                        &b["result"]["structuredContent"]["tool_id"]
                    ),
                    (&json!("b"), &json!("echo")),
                    "{rev:?}: b's own definition"
                );
                let a = core
                    .call(3, "__codemode__", "get_tool_definition", def("a"))
                    .await;
                assert_eq!(
                    a["result"]["structuredContent"]["codemode"]["error"], "ServerUnavailable",
                    "{rev:?}: {a}"
                );
                assert_eq!(
                    (probes[0].lists(), probes[0].calls().len(), probes[0].starts()),
                    (1, 1, 1),
                    "{rev:?}: past the collection step's list nothing more reached a and a was not started again"
                );
                assert_eq!(probes[1].lists(), 2, "{rev:?}: b listed for the collection step and the definition");
                let calls: Vec<Value> = (0..4).map(|i| call_entry(i, "response_received")).collect();
                core.result(completed(json!(0), json!([]), json!(calls))).await;
                let answer = w.recv().await;
                assert!(ok_h(&answer), "{rev:?}: {answer}");
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof, "{rev:?}");
    }
}

// ---------------------------------------------------------------- N10-11

/// N10-11 (the integration row of the bounded effects): one run shares one request budget. The calls the core
/// makes are sent until the per-request message cap is spent, never beyond it; every later call is not dispatched
/// with the limit code and sends nothing; the recipient never sees more than the cap. The deadline, failed-write,
/// late-reply and closure accounting of the same budget is covered at the writer by the guard tests; the remaining
/// send order is B3's.
///
/// A run may make 128 calls and send 160 messages (long-parallel-runs S2), so tool calls alone never spend the cap:
/// definition calls over a two-page listing, two sends each, come first.
#[tokio::test(start_paused = true)]
async fn bounded_effects() {
    const CORE_CALLS: u64 = 128;
    const DEFINITIONS: usize = 40;
    let t = Root::new("bounded");
    for (data, grant) in [
        (t.policy("G", Some(ECHO)), "listed"),
        (t.policy("G", None), "omitted"),
    ] {
        let cfg = t.load(&data).unwrap();
        let registration = cfg.registration();
        let profile = cfg.profile();
        for rev in [Rev::Legacy, Rev::Modern] {
            let (core, mut peers) = fake_cores();
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let (end, _) = session(
                &registration,
                LABEL,
                profile,
                rev,
                synth_after(seen, After::TwoPages),
                core,
                |mut w| async move {
                    // Every Host revision is initialized first; the legacy one cannot start a run before.
                    w.ready().await;
                    settled().await;
                    let run_id = w.start_call("run_code", json!({"code": "1+1"})).await;
                    let mut core = peers.next().await;
                    core.open().await;
                    core.started().await;
                    let mut states = Vec::new();
                    for id in 0..CORE_CALLS {
                        let outcome = if id < DEFINITIONS as u64 {
                            let args = json!({"server_id": "synth", "tool_id": "echo"});
                            let outcome = core
                                .call(id, "__codemode__", "get_tool_definition", args)
                                .await;
                            assert_eq!(
                                outcome["result"]["structuredContent"]["tool_id"], "echo",
                                "the definition on the second page"
                            );
                            outcome
                        } else {
                            core.call(id, "synth", "echo", json!({"message": "synthetic"}))
                                .await
                        };
                        let status = outcome["status"].as_str().unwrap().to_owned();
                        if status != "response_received" {
                            assert_eq!(status, "not_dispatched");
                            assert_eq!(outcome["error"]["code"], "ResourceLimitExceeded");
                            // The limit detail: the sends kind, observed one past the cap.
                            assert_eq!(
                                outcome["error"]["limit"],
                                json!({"kind": "downstream_sends", "observed": RUN_MESSAGES + 1})
                            );
                        }
                        states.push(status);
                    }
                    // The recipient's own view fixes the arithmetic. The scripted legacy recipient's negotiation
                    // (one discover, one initialize and one initialized) and its one two-page list belong to the collection
                    // sweep at serve start, charged to no request (server-scale S5). A call needs its own message and one held back
                    // for its cancellation, so the last one sent leaves exactly that one message unspent.
                    assert_eq!(probe.handshake(), 3, "the negotiation messages");
                    let k = states
                        .iter()
                        .take_while(|s| *s == "response_received")
                        .count();
                    let lists = 2 * DEFINITIONS;
                    assert_eq!(
                        (lists + k - DEFINITIONS) as u32,
                        RUN_MESSAGES - 1,
                        "the exact send boundary"
                    );
                    assert!(
                        states[k..].iter().all(|s| s == "not_dispatched"),
                        "once spent, nothing more is sent"
                    );
                    assert_eq!(states.len(), CORE_CALLS as usize);
                    let entries: Vec<Value> = states
                        .iter()
                        .enumerate()
                        .map(|(i, s)| call_entry(i as u64, s))
                        .collect();
                    core.result(completed(json!(null), json!([]), Value::Array(entries)))
                        .await;
                    // The Host's answer: this run's id, a completed run, and each call in its own state, apart from
                    // the core's envelope that was scripted above.
                    let r = w.recv().await;
                    assert!(r["id"] == json!(run_id), "the answer carries the run id");
                    assert!(r["result"].get("isError").is_none());
                    let run = &codemode(&r)["run"];
                    assert_eq!(run["status"], "completed");
                    let ledger = run["calls"].as_array().unwrap();
                    assert_eq!(ledger.len(), CORE_CALLS as usize);
                    for (i, entry) in ledger.iter().enumerate() {
                        assert_eq!(entry["call_id"], json!(i));
                        assert_eq!(entry["state"], json!(states[i]));
                        // The Gateway's own record of the call, apart from the core's scripted state: what the
                        // recipient independently received decides it.
                        if i < DEFINITIONS {
                            assert_eq!(entry["route"], "discovery", "call {i}");
                            assert_eq!(entry["metadata_sends"], 2, "call {i}");
                            assert_eq!(entry["tool_sends"], 0, "call {i}");
                            continue;
                        }
                        let sent = i < k;
                        assert_eq!(entry["route"], "tool", "call {i}");
                        assert_eq!(
                            entry["downstream_state"],
                            if sent {
                                "response_received"
                            } else {
                                "not_dispatched"
                            },
                            "call {i}"
                        );
                        assert_eq!(entry["tool_sends"], u32::from(sent), "call {i}");
                        assert_eq!(entry["metadata_sends"], 0, "call {i}");
                    }
                    let counted: u64 = ledger
                        .iter()
                        .map(|e| e["tool_sends"].as_u64().unwrap())
                        .sum();
                    let calls = k - DEFINITIONS;
                    assert_eq!(
                        counted, calls as u64,
                        "the ledger's sends are the recipient's calls"
                    );
                    // The recipient saw exactly the sent calls and, with its cancellation message, never more
                    // than the cap.
                    assert_eq!(probe.calls().len(), calls);
                    assert_eq!(
                        probe.lists(),
                        2 + lists,
                        "the collection step's list and the run's"
                    );
                    assert_eq!(probe.total(), probe.handshake() + 2 + lists + calls);
                    assert!(probe.total() - probe.handshake() - 2 <= RUN_MESSAGES as usize);
                    assert_eq!(probe.starts(), 1);
                    let ids: Vec<u64> = probe
                        .calls()
                        .iter()
                        .map(|c| c["id"].as_u64().unwrap())
                        .collect();
                    assert!(ids.windows(2).all(|p| p[0] < p[1]));
                },
            )
            .await;
            assert_eq!(end, SessionEnd::Eof, "{grant}");
        }
    }
}

// ---------------------------------------------------------------- B2 controls: acceptance, delivery loss and discovery

/// The code of a JSON-RPC error answer.
fn rpc_code(r: &Value) -> Option<&str> {
    r.pointer("/error/data/codemode/error")?.as_str()
}

/// An H list whose one server is unavailable: the server is left out (and counted), the list answered
/// (p4-server-registry S8).
fn left_out_list(r: &Value) -> bool {
    r.get("error").is_none() && r["result"]["tools"] == json!([])
}

/// The search result whose one server is left out under `code`: no hits, the server named in `incomplete`, the text the
/// same JSON (p4-server-registry S8, server-scale S6, short-tool-text S6).
fn left_out_value(code: &str) -> Value {
    json!({"incomplete": {"synth": format!("unavailable: {code}")}, "items": []})
}

fn left_out_search(r: &Value, code: &str) -> bool {
    let want = left_out_value(code);
    ok_h(r)
        && r["result"]["structuredContent"] == want
        && r["result"]["content"][0]["text"].as_str() == Some(want.to_string().as_str())
}

/// The relayed result of that search.
fn left_out_relayed(code: &str) -> Value {
    let want = left_out_value(code);
    json!({"content": [{"type": "text", "text": want.to_string()}], "isError": false, "structuredContent": want})
}

/// One G run over the scripted recipient whose only relayed call is the given one. Returns the core's outcome for
/// it; the run is completed afterwards with that call's own state in the ledger.
async fn relay_one(
    cfg: &Configuration,
    rev: Rev,
    seen: Arc<Seen>,
    after: After,
    route: (&'static str, &'static str),
    args: Value,
) -> Value {
    relay_one_full(cfg, rev, seen, after, route, args).await.0
}

/// [`relay_one`] with the Host's final answer for the run as well, whose ledger is the Gateway's own record of the
/// call apart from the core's scripted envelope.
async fn relay_one_full(
    cfg: &Configuration,
    rev: Rev,
    seen: Arc<Seen>,
    after: After,
    route: (&'static str, &'static str),
    args: Value,
) -> (Value, Value) {
    relay_one_peer(cfg, rev, Down::V2025, seen, after, route, args).await
}

/// [`relay_one_full`] over a downstream peer of the given revision, which is independent of the Host's.
async fn relay_one_peer(
    cfg: &Configuration,
    rev: Rev,
    down: Down,
    seen: Arc<Seen>,
    after: After,
    (server, tool): (&'static str, &'static str),
    args: Value,
) -> (Value, Value) {
    let registration = cfg.registration();
    let profile = cfg.profile();
    let (core, mut peers) = fake_cores();
    let slot = Arc::new(std::sync::Mutex::new(None));
    let put = slot.clone();
    let (end, _) = session(
        &registration,
        LABEL,
        profile,
        rev,
        synth_peer(seen, after, down),
        core,
        |mut w| async move {
            w.ready().await;
            settled().await;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = peers.next().await;
            core.open().await;
            core.started().await;
            let outcome = core.call(0, server, tool, args).await;
            let state = outcome["status"].as_str().unwrap().to_owned();
            core.result(completed(
                json!(null),
                json!([]),
                json!([call_entry(0, &state)]),
            ))
            .await;
            let answer = w.recv().await;
            *put.lock().unwrap() = Some((outcome, answer));
        },
    )
    .await;
    assert_eq!(end, SessionEnd::Eof);
    slot.lock().unwrap().take().expect("the call's outcome")
}

/// B2-F4 (H). A complete tool reply accepted by the guard keeps its receipt when a tools change or the receive cap
/// wins before the SDK delivers it: the code follows the event and the state stays response_received. The recipient
/// writes the reply and the event in one write, so the guard sees them back to back. The control without an event
/// returns the tool result. Expected on the current draft: both event rows report outcome_unknown. Required: the
/// exact states below.
///
/// Round R1 note (doc only, assertions unchanged): nothing holds the SDK's delivery after the guard's acceptance, so a
/// result delivered before the event is a legitimate schedule here, and a plain result in an event row is not evidence
/// about the classification. The causal controls, with the actual guard and SDK and a held delivery, are the private
/// `run::tests::controls_r1_c3_*` and (for the original small reply then 1 MiB tail) `controls_r2_f3_*`; this row
/// stays as the integration observation. Its cap input is the fixture described at `After::OverReceiveAfterCall`.
#[tokio::test(start_paused = true)]
async fn controls_f4_h_tool_receipt_survives_a_change_or_limit_before_delivery() {
    let t = Root::new("f4-h");
    let cfg = t.load(&t.policy("H", Some(ECHO_SLOW))).unwrap();
    let registration = cfg.registration();
    let profile = cfg.profile();
    for rev in [Rev::Legacy, Rev::Modern] {
        for (after, expected) in [
            (After::Nothing, None),
            (After::ListChangedAfterCall, Some("MetadataChanged")),
            (After::OverReceiveAfterCall, Some("ResourceLimitExceeded")),
        ] {
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let (end, _) = session(
                &registration,
                LABEL,
                profile,
                rev,
                synth_after(seen, after),
                CoreLaunch::unavailable(),
                |mut w| async move {
                    w.ready().await;
                    let r = w.call("synth__echo", json!({"message": "synthetic"})).await;
                    assert_eq!(probe.calls().len(), 1, "one call reached the recipient");
                    match expected {
                        None => assert!(ok_h(&r), "the control"),
                        Some(code) => {
                            assert!(
                                gateway_error(&r)
                                    == (code.to_owned(), Some("response_received".to_owned())),
                                "the code follows the event, the state follows the receipt"
                            );
                        }
                    }
                },
            )
            .await;
            assert_eq!(end, SessionEnd::Eof);
        }
    }
}

/// B2-F4 (H, before send). A tools change that arrives before this call is sent reports a state that agrees with
/// the recipient's own count: never sent is not_dispatched. Expected on the current draft: outcome_unknown whenever
/// the call was withheld. Required: the state of what the recipient saw.
///
/// Round R1 note (doc only, assertions unchanged): the quiet interval does not measure the guard's first poll and the
/// pipe's own scheduling can leave zero complete lines after one, so this row is a diagnostic, not the pre-send
/// oracle. The measured pair, with the first poll held until the event is accepted and the guard's own send counter
/// beside the recipient's, is `run::tests::controls_r1_c2_*`.
#[tokio::test(start_paused = true)]
async fn controls_f4_h_change_before_send_reports_the_recipients_view() {
    let t = Root::new("f4-pre");
    let cfg = t.load(&t.policy("H", Some(ECHO_SLOW))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        h_session_after(
            &cfg,
            rev,
            seen,
            After::ListChangedAfterInitialized,
            |mut w| async move {
                w.ready().await;
                let r = w.call("synth__echo", json!({"message": "synthetic"})).await;
                // The recipient's pipe holds 4 MiB and the line is small, so the guard's first poll writes it whole:
                // once the recipient has had time to read, no complete line means no send start, and a complete one
                // means there was one. The count is read after that quiet interval, never at the Host's answer.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let sent = probe.calls().len();
                if ok_h(&r) {
                    assert_eq!(sent, 1, "a result needs a send");
                } else {
                    let (code, state) = gateway_error(&r);
                    // The event that wins before the call can end it at either boundary: refused when the decision is
                    // issued (ServerUnavailable) or lost at the send boundary (MetadataChanged).
                    assert!(
                        ["MetadataChanged", "ServerUnavailable"].contains(&code.as_str()),
                        "the classification boundary"
                    );
                    let state = state.expect("a call state");
                    if sent == 0 {
                        assert_eq!(state, "not_dispatched");
                    } else {
                        assert_ne!(state, "not_dispatched");
                    }
                }
            },
        )
        .await;
    }
}

/// B2-F4 (G). The same event rows through the relay: the core's outcome for the call keeps response_received and
/// carries the event's code and, for the cap, its limit detail. Expected on the current draft: outcome_unknown.
///
/// Round R1 note (doc only, assertions unchanged), corrected in round R2: the same schedule dependence as the H row.
/// This row no longer feeds the original input (a small reply followed by one 1 MiB tail): its cap input is a
/// near-cap inert notification, then the reply and a 64 KiB trip. The original input with the SDK delivery held, and
/// the event-first order, are the private `run::tests::controls_r2_f3_*` and `controls_r1_c3_*` controls; the raw guard
/// orders are `guard::tests::controls_f4_acceptance_orders_against_an_event`.
#[tokio::test(start_paused = true)]
async fn controls_f4_g_tool_receipt_survives_a_change_or_limit_before_delivery() {
    let t = Root::new("f4-g");
    let cfg = t.load(&t.policy("G", Some(ECHO))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        for (after, code, kind) in [
            (After::ListChangedAfterCall, "MetadataChanged", None),
            (
                After::OverReceiveAfterCall,
                "ResourceLimitExceeded",
                Some("downstream_receive_bytes"),
            ),
        ] {
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let outcome = relay_one(
                &cfg,
                rev,
                seen,
                after,
                ("synth", "echo"),
                json!({"message": "synthetic"}),
            )
            .await;
            assert_eq!(probe.calls().len(), 1);
            assert_eq!(outcome["status"], "response_received");
            assert_eq!(outcome["error"]["code"], code);
            assert_eq!(outcome["error"]["limit"]["kind"].as_str(), kind);
        }
    }
}

/// B2-F5. A list page whose reply was never delivered because the connection closed is a discovery failure
/// (ServerUnavailable or Timeout), not the tool-only UnsupportedFeature, whether the page lost is the only one or
/// the second of two. The second case is the earlier-page control: page one's accepted reply must not stand in for
/// the lost page. The collection step at serve start meets the close (server-scale S5); the recipient's closing
/// request closes the link for the process, so H tools/list, a run's tools.search and the relayed reserved discovery each
/// leave the server out under that class (p4-server-registry S8: counted in H, named in a search), and none of them
/// sends anything.
#[tokio::test(start_paused = true)]
async fn controls_f5_lost_list_page_is_a_discovery_failure() {
    let t = Root::new("f5");
    let h = t.load(&t.policy("H", Some(ECHO_SLOW))).unwrap();
    let g = t.load(&t.policy("G", Some(ECHO))).unwrap();
    let discovery_codes = ["ServerUnavailable", "Timeout"];
    for rev in [Rev::Legacy, Rev::Modern] {
        for after in [After::ClosureAfterList, After::SecondPageLost] {
            // The recipient's own count of list requests: the first page, and for the second variant its next page.
            let pages = if after == After::SecondPageLost { 2 } else { 1 };
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            h_session_after(&h, rev, seen, after, |mut w| async move {
                w.ready().await;
                settled().await;
                let r = w.list().await;
                assert!(left_out_list(&r), "an H list leaves the server out");
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert_eq!(probe.lists(), pages, "the pages the recipient saw");
            })
            .await;

            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let registration = g.registration();
            let profile = g.profile();
            let public = Arc::new(std::sync::Mutex::new(None));
            let keep = public.clone();
            let (core, mut peers) = fake_cores();
            let (end, _) = session(
                &registration,
                LABEL,
                profile,
                rev,
                synth_after(seen, after),
                core,
                |mut w| async move {
                    w.ready().await;
                    settled().await;
                    let search = [("search_tools", json!({"query": "o"}))];
                    let r = &discover(&mut w, &mut peers, &search).await[0];
                    let code = discovery_codes
                        .iter()
                        .find(|code| left_out_search(r, code))
                        .expect("a G search leaves the server out");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    assert_eq!(probe.lists(), pages, "the pages the recipient saw");
                    *keep.lock().unwrap() = Some((*code).to_owned());
                },
            )
            .await;
            assert_eq!(end, SessionEnd::Eof);
            let public_code = public.lock().unwrap().take().expect("the public code");

            // The reserved relay route: the same discovery outcome in the relay's wrapper, with the Gateway's own
            // ledger.
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let (outcome, answer) = relay_one_full(
                &g,
                rev,
                seen,
                after,
                ("__codemode__", "search_tools"),
                json!({"query": "o"}),
            )
            .await;
            assert_eq!(outcome["status"], "response_received");
            assert!(outcome.get("error").is_none(), "no top-level error");
            assert_eq!(
                outcome["result"],
                left_out_relayed(&public_code),
                "the server left out under the public route's code"
            );
            assert_eq!(probe.lists(), pages, "the pages the recipient saw");
            let entry = &run_ledger(&answer)["calls"][0];
            assert_eq!(entry["route"], "discovery");
            assert_eq!(entry["metadata_sends"], 0);
            assert_eq!(entry["tool_sends"], 0);
            assert!(entry.get("downstream_state").is_none());
        }
    }
}

/// RR1-F7 setups: synth registered with `allow: ["echo"]`, as an H file and a G file. The mode is the route. Only
/// echo is authorized, the premise of every expected result here; the removed version 2 policy format had its own
/// cells, which went with it (p4-server-registry S9).
fn f7_setups(t: &Root) -> Vec<(&'static str, Configuration, Configuration)> {
    let setups = vec![(
        "listed",
        t.load(&t.policy("H", Some(ECHO))).unwrap(),
        t.load(&t.policy("G", Some(ECHO))).unwrap(),
    )];
    for (_, h, g) in &setups {
        assert_eq!((h.profile().mode, g.profile().mode), (Mode::H, Mode::G));
    }
    setups
}

const F7_DISCOVERY_CODES: [&str; 2] = ["ServerUnavailable", "Timeout"];

/// RR1-F7, H tool route: the historical acquisition rows. Both Host revisions and downstream peer revisions. The recipient writes the reply and the event in one write, which is NOT an order between the guard's
/// acceptance of the event and the first byte of the reply, so an event row accepts what R6 allows for either order:
/// the unchanged reply (its first byte won) or the classified replacement that keeps the call's receipt. What holds
/// whichever came first is asserted: one receipt at the recipient, the receipt of a classified error, one start. The
/// plain reply is the control and its next call is a positive. The order-specific cells, with the event ordered
/// against an acknowledged hold and the continuation each cause owes afterwards, are the
/// controls_rr2_f7_* tests.
#[tokio::test(start_paused = true)]
async fn controls_rr1_f7_h_tool_receipt_and_next_call_by_event() {
    let t = Root::new("rr1-f7-h");
    for (label, h, _) in f7_setups(&t) {
        let registration = h.registration();
        let profile = h.profile();
        for rev in [Rev::Legacy, Rev::Modern] {
            for down in [Down::V2025, Down::V2026] {
                for (after, expected) in [
                    (After::Nothing, None),
                    (After::ListChangedAfterCall, Some("MetadataChanged")),
                    (After::OverReceiveAfterCall, Some("ResourceLimitExceeded")),
                ] {
                    let cell = format!("{label} host={rev:?} peer={down:?} expected={expected:?}");
                    let seen = Arc::new(Seen::default());
                    let probe = seen.clone();
                    let tag = cell.clone();
                    let (end, _) = session(
                        &registration,
                        LABEL,
                        profile,
                        rev,
                        synth_peer(seen, after, down),
                        CoreLaunch::unavailable(),
                        |mut w| async move {
                            w.ready().await;
                            settled().await;
                            let args = json!({"message": "synthetic"});
                            let r = w.call("synth__echo", args.clone()).await;
                            assert_eq!(
                                probe.calls().len(),
                                1,
                                "{tag}: one call reached the recipient"
                            );
                            match expected {
                                None => assert!(ok_h(&r), "{tag}: the control"),
                                Some(code) => {
                                    if !ok_h(&r) {
                                        assert_eq!(
                                            gateway_pair(&r),
                                            Some((
                                                code.to_owned(),
                                                Some("response_received".to_owned())
                                            )),
                                            "{tag}: the code follows the event, the receipt stays"
                                        );
                                    }
                                }
                            }
                            if expected.is_none() {
                                let next = w.call("synth__echo", args).await;
                                assert!(ok_h(&next), "{tag}: the next call");
                                assert_eq!(probe.calls().len(), 2, "{tag}");
                            }
                            assert_eq!(probe.starts(), 1, "{tag}: no reconnect");
                        },
                    )
                    .await;
                    assert_eq!(end, SessionEnd::Eof, "{cell}");
                }
            }
        }
    }
}

/// RR1-F7, G relay route, the same historical rows (see the H row: adjacency orders nothing). The recipient's count
/// and the Gateway's own per-call ledger (the answer's run calls, apart from the scripted core's envelope) hold
/// either way: one tool send, and the receipt kept as response_received. The core's outcome is the plain result or
/// the event's classified error (with the cap's limit detail); the plain row must be plain.
#[tokio::test(start_paused = true)]
async fn controls_rr1_f7_g_relay_receipt_and_ledger_by_event() {
    let t = Root::new("rr1-f7-g");
    for (label, _, g) in f7_setups(&t) {
        for rev in [Rev::Legacy, Rev::Modern] {
            for down in [Down::V2025, Down::V2026] {
                for (after, code, kind) in [
                    (After::Nothing, None, None),
                    (After::ListChangedAfterCall, Some("MetadataChanged"), None),
                    (
                        After::OverReceiveAfterCall,
                        Some("ResourceLimitExceeded"),
                        Some("downstream_receive_bytes"),
                    ),
                ] {
                    let cell = format!("{label} host={rev:?} peer={down:?} code={code:?}");
                    let seen = Arc::new(Seen::default());
                    let probe = seen.clone();
                    let (outcome, answer) = relay_one_peer(
                        &g,
                        rev,
                        down,
                        seen,
                        after,
                        ("synth", "echo"),
                        json!({"message": "synthetic"}),
                    )
                    .await;
                    assert_eq!(probe.calls().len(), 1, "{cell}: the recipient's count");
                    assert_eq!(outcome["status"], "response_received", "{cell}");
                    let got = outcome["error"]["code"].as_str();
                    if code.is_none() {
                        assert_eq!(got, None, "{cell}: the control is plain");
                    } else {
                        assert!(got.is_none() || got == code, "{cell}: plain or classified");
                    }
                    if got.is_some() {
                        assert_eq!(outcome["error"]["limit"]["kind"].as_str(), kind, "{cell}");
                    }
                    let entry = &run_ledger(&answer)["calls"][0];
                    assert_eq!(entry["tool_sends"], 1, "{cell}: the ledger's one send");
                    assert_eq!(entry["metadata_sends"], 0, "{cell}");
                    assert_eq!(entry["downstream_state"], "response_received", "{cell}");
                    assert_eq!(probe.starts(), 1, "{cell}: one connection");
                }
            }
        }
    }
}

/// RR1-F7, a listing whose connection closed with the reply behind it, on every route (H list, public G
/// search_tools, relayed discovery), both Host revisions and peer revisions: historical rows, now met by the
/// collection step at serve start (server-scale S5), since a search and an H list read the catalog. The recipient's
/// closing request is a violation that closes the link for the process, so whatever the step stored, every later
/// list or search leaves the closed server out under the transport-loss class (p4-server-registry S8) with no
/// call_state; the recipient saw exactly the pages the scenario has (no retry), no second start, and the relay's
/// ledger records no metadata send. The causal order cells are the controls_rr2_f7_* tests.
#[tokio::test(start_paused = true)]
async fn controls_rr1_f7_lost_discovery_is_stable_on_every_route() {
    let t = Root::new("rr1-f7-lost");
    for (label, h, g) in f7_setups(&t) {
        for rev in [Rev::Legacy, Rev::Modern] {
            for down in [Down::V2025, Down::V2026] {
                for after in [After::ClosureAfterList, After::SecondPageLost] {
                    let pages = if after == After::SecondPageLost { 2 } else { 1 };
                    let cell = format!("{label} host={rev:?} peer={down:?} pages={pages}");

                    let seen = Arc::new(Seen::default());
                    let probe = seen.clone();
                    let tag = cell.clone();
                    let (end, _) = session(
                        &h.registration(),
                        LABEL,
                        h.profile(),
                        rev,
                        synth_peer(seen, after, down),
                        CoreLaunch::unavailable(),
                        |mut w| async move {
                            w.ready().await;
                            settled().await;
                            for round in 0..2 {
                                let r = w.list().await;
                                assert!(left_out_list(&r), "{tag} H list {round}: left out");
                            }
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            assert_eq!(probe.lists(), pages, "{tag}: no retry, no later page");
                            assert_eq!(probe.starts(), 1, "{tag}: no reconnect");
                        },
                    )
                    .await;
                    assert_eq!(end, SessionEnd::Eof, "{cell}");

                    let seen = Arc::new(Seen::default());
                    let probe = seen.clone();
                    let tag = cell.clone();
                    let (core, mut peers) = fake_cores();
                    let (end, _) = session(
                        &g.registration(),
                        LABEL,
                        g.profile(),
                        rev,
                        synth_peer(seen, after, down),
                        core,
                        |mut w| async move {
                            w.ready().await;
                            settled().await;
                            let search = || ("search_tools", json!({"query": "o"}));
                            let found = discover(&mut w, &mut peers, &[search(), search()]).await;
                            for (round, r) in found.iter().enumerate() {
                                assert!(
                                    F7_DISCOVERY_CODES
                                        .iter()
                                        .any(|code| left_out_search(r, code)),
                                    "{tag} G {round}: left out and named"
                                );
                            }
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            assert_eq!(probe.lists(), pages, "{tag}: no retry, no later page");
                            assert_eq!(probe.starts(), 1, "{tag}: no reconnect");
                        },
                    )
                    .await;
                    assert_eq!(end, SessionEnd::Eof, "{cell}");

                    let seen = Arc::new(Seen::default());
                    let probe = seen.clone();
                    let (outcome, answer) = relay_one_peer(
                        &g,
                        rev,
                        down,
                        seen,
                        after,
                        ("__codemode__", "search_tools"),
                        json!({"query": "o"}),
                    )
                    .await;
                    assert_eq!(outcome["status"], "response_received", "{cell}");
                    assert!(
                        F7_DISCOVERY_CODES
                            .iter()
                            .any(|code| outcome["result"] == left_out_relayed(code)),
                        "{cell}: the closed server is left out"
                    );
                    assert_eq!(probe.lists(), pages, "{cell}: the relay's recipient count");
                    let entry = &run_ledger(&answer)["calls"][0];
                    assert_eq!(entry["route"], "discovery", "{cell}");
                    assert_eq!(entry["metadata_sends"], 0, "{cell}");
                    assert_eq!(entry["tool_sends"], 0, "{cell}");
                    assert!(entry.get("downstream_state").is_none(), "{cell}");
                }
            }
        }
    }
}

// ---------------------------------------------------------------- RR2-F7: the causal publication controls
//
// One frozen table of applicable cells, over the setup of f7_setups, crossed with both Host revisions and both
// independently chosen downstream peer revisions. Each cell holds one target frame at a test-owned adapter (the
// Gateway's own writer polls it, unchanged), positively observes the hold, lets exactly one event be accepted by the
// guard (an observed acceptance, never a sleep or an adjacent write), and only then releases the frame. The
// independent observations are the recipient's own counts, the exact bytes the adapter was offered and the Host read,
// the Gateway's ledger, a later admission on the same connection and bounded session end.
//
// Cells that cannot be authored from integration scope:
//  - A receive-cap trip in an ACTIVE H scope after a complete H reply and before the SDK delivers it. The H scope
//    ends with its handler, so a cap notification that arrives once the reply is held at the Host adapter is charged
//    outside any request and trips nothing (R6 owes no replacement there). The causal hold is SynthState's cfg(test)
//    TestHold.forward in src/guard.rs; the control is the in-crate server::tests::
//    controls_rr2_f7_h_active_receive_cap_before_the_sdk_release (real Host session, real guard attachment, the
//    private hold acknowledged by forward_entered; both Host revisions and recipient revisions). The G route keeps
//    its scope for the whole run, so its cap cells below are authored.
//  - (Reachable, authored) An already classified failure on a binding that is still usable: the peer answers a
//    tools/call with a complete result carrying the reserved origin key (After::OriginReply: ProtocolError, received
//    state kept) or a tools/list with a JSON-RPC error (After::ListRpcError: DownstreamError). The failed frame is
//    prepared and held, then a later change, close or cap is accepted (Cause::FailedThen*) at the zero-byte and
//    first-byte holds. A lost list page now meets the collection step at serve start (server-scale S5); its
//    controls are controls_f5_* and controls_rr1_f7_lost_*.
//  - A tools change or a close AFTER the closed latch: the guard no longer reads the connection, so no event can be
//    accepted and nothing can be ordered. The only reachable order after a close is the one tested here.
//  - Physical pipe offsets, EOF and process exit are B4 obligations; every observation here is of a test-owned
//    adapter or an in-memory stream.

/// A bounded wait for a positive observation (virtual time under start_paused). The observation ends the wait the
/// moment it holds; a missing one fails with its label. Elapsed time is never the evidence.
async fn observed(label: &str, cond: impl Fn() -> bool) {
    for _ in 0..1500 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not observed: {label}");
}

/// The code and call state of a Gateway-originated tool result, or None for anything else.
fn gateway_pair(r: &Value) -> Option<(String, Option<String>)> {
    let result = &r["result"];
    if result["isError"] != true
        || result["_meta"] != json!({codemode_gateway::result::ORIGIN_KEY: "gateway"})
    {
        return None;
    }
    let c = &result["structuredContent"]["codemode"];
    Some((
        c["error"].as_str()?.to_owned(),
        c["call_state"].as_str().map(str::to_owned),
    ))
}

fn without_id(v: &Value) -> Value {
    let mut v = v.clone();
    v["id"] = Value::Null;
    v
}

/// One Host line, with or without its delimiter.
fn line_value(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes.strip_suffix(b"\n").unwrap_or(bytes)).expect("one JSON Host line")
}

fn list_changed() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
}

/// An inert notification of n padding bytes.
fn pad(n: usize) -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"pad": "p".repeat(n)}})
}

const PHASES: [Phase; 4] = [Phase::Zero, Phase::First, Phase::AllButLast, Phase::Full];

/// What the guard is made to accept while the target is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// Nothing follows the held reply.
    Nothing,
    /// One tools/list_changed.
    Change,
    /// The recipient's output ends, and the guard's closed latch is observed.
    Close,
    /// Inert notifications that push the active scope past its receive cap (a G run's scope only).
    Cap,
    /// A change, one more poll of the held frame (which decides the replacement), then the close.
    ChangeThenClose,
    /// A change, one more poll, then the cap.
    ChangeThenCap,
    /// The cap, one more poll, then a change.
    CapThenChange,
    /// The call or discovery is already a classified failure with the binding still usable (a tool reply carrying
    /// the reserved origin key, a discovery answered with a JSON-RPC error); then a change, and one more poll of the
    /// held frame. Reachable at the zero-byte and first-byte holds.
    FailedThenChange,
    /// As [`Cause::FailedThenChange`] with the recipient's output ending, and the guard's closed latch observed.
    FailedThenClose,
    /// As [`Cause::FailedThenChange`] with the receive cap passed (a G run's scope only).
    FailedThenCap,
}

impl Cause {
    fn changed(self) -> bool {
        matches!(
            self,
            Cause::Change
                | Cause::ChangeThenClose
                | Cause::ChangeThenCap
                | Cause::CapThenChange
                | Cause::FailedThenChange
        )
    }

    fn closed(self) -> bool {
        matches!(
            self,
            Cause::Close | Cause::ChangeThenClose | Cause::FailedThenClose
        )
    }

    /// Whether the call is already classified as failed on a binding that is still usable when the later cause comes.
    fn prior_failure(self) -> bool {
        matches!(
            self,
            Cause::FailedThenChange | Cause::FailedThenClose | Cause::FailedThenCap
        )
    }

    /// The classified code that replaces a prepared success held at zero bytes (R6: the first classified failure
    /// stands, a delivered tool reply is not replaced by a loss of the binding, a discovery result is), or None when
    /// the original stands: after the first byte nothing replaces it.
    fn replacement(self, discovery: bool, phase: Phase) -> Option<&'static str> {
        if phase != Phase::Zero {
            return None;
        }
        match self {
            // An already classified failure is classified before it is held: nothing replaces it.
            Cause::Nothing
            | Cause::FailedThenChange
            | Cause::FailedThenClose
            | Cause::FailedThenCap => None,
            Cause::Change | Cause::ChangeThenClose | Cause::ChangeThenCap => {
                Some("MetadataChanged")
            }
            Cause::Cap | Cause::CapThenChange => Some("ResourceLimitExceeded"),
            Cause::Close => discovery.then_some("ServerUnavailable"),
        }
    }

    /// Whether the recipient's output ended (an exit, `SynthClose::Exited`): a later request starts the link again
    /// (p4-server-registry S7). A lost page ends in the recipient's own request, a violation that closes the link for
    /// the process.
    fn restarts(self) -> bool {
        matches!(
            self,
            Cause::Close | Cause::ChangeThenClose | Cause::FailedThenClose
        )
    }

    /// Whether an independent fresh request can still be served (R6, p4-server-registry S7, S8): a tools change ends
    /// only the affected request and a cap neither; after an exit a fresh request starts the link again; a violation
    /// closes it for the process.
    fn fresh_usable(self) -> bool {
        !self.closed() || self.restarts()
    }
}

/// Accepts one tools change and observes the guard handling it.
async fn accept_change(ctl: &SynthCtl) {
    let n = ctl.event(&list_changed());
    observed("the guard accepted the tools change", || ctl.accepted(n)).await;
}

/// Ends the recipient's output and observes the guard's closed latch end its synth writer.
async fn observe_close(ctl: &SynthCtl) {
    ctl.eof();
    observed("the guard's closed latch ended its synth writer", || {
        ctl.closed()
    })
    .await;
}

/// Polls the held frame once more, releasing nothing, and observes that poll.
async fn repoll(out: &OutCtl) {
    let n = out.polls();
    out.poke();
    observed("the held frame was polled again", || out.polls() > n).await;
}

/// Releases a held frame on every exit of a cell, a failed assertion included.
struct Releasing(OutCtl);

impl Drop for Releasing {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// The answers to two sentinel pings (a < b), in either order.
async fn sentinels(w: &mut Wire, a: u64, b: u64, tag: &str) {
    let mut got = [w.recv().await["id"].clone(), w.recv().await["id"].clone()];
    got.sort_by_key(Value::as_u64);
    assert_eq!(got, [json!(a), json!(b)], "{tag}: both sentinel answers");
}

/// The Host routes whose reply is held at the Host adapter. The mode is the file's: H for the tool and the list,
/// G for the two public discovery tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HRoute {
    Tool,
    List,
}

impl HRoute {
    const ALL: [HRoute; 2] = [HRoute::Tool, HRoute::List];

    /// The route that sends downstream: an H list reads the catalog and holds no downstream binding (server-scale
    /// S6), so no downstream event can be ordered against its reply. Mode G has no Host discovery request
    /// (short-tool-text S11); a run's discovery results are ordered by the relay controls.
    const LIVE: [HRoute; 1] = [HRoute::Tool];

    fn discovery(self) -> bool {
        self != HRoute::Tool
    }

    /// Read from the catalog, sending nothing (server-scale S6).
    fn catalogued(self) -> bool {
        self == HRoute::List
    }

    /// The request, sent without waiting; its id.
    async fn start(self, w: &mut Wire) -> u64 {
        match self {
            HRoute::Tool => {
                w.start_call("synth__echo", json!({"message": "synthetic"}))
                    .await
            }
            HRoute::List => w.start_list().await,
        }
    }

    /// The request and its answer.
    async fn send(self, w: &mut Wire) -> Value {
        let id = self.start(w).await;
        let r = w.recv().await;
        assert_eq!(r["id"], json!(id), "the answer carries the request id");
        r
    }

    /// A reply with no Gateway error of any kind.
    fn plain(self, v: &Value) -> bool {
        match self {
            HRoute::List => v.get("error").is_none() && v["result"]["tools"].is_array(),
            _ => ok_h(v),
        }
    }

    /// The classified replacement of a prepared success: the code, and for a tool the receipt it keeps.
    fn classified(self, v: &Value, code: &str) -> bool {
        match self {
            HRoute::Tool => {
                gateway_pair(v) == Some((code.to_owned(), Some("response_received".to_owned())))
            }
            HRoute::List => rpc_code(v) == Some(code),
        }
    }

    /// The answer to a request on a binding that cannot carry it: nothing was sent. A tool is refused; a list leaves
    /// the server out (p4-server-registry S8).
    fn refused(self, v: &Value) -> bool {
        match self {
            HRoute::Tool => {
                gateway_pair(v)
                    == Some((
                        "ServerUnavailable".to_owned(),
                        Some("not_dispatched".to_owned()),
                    ))
            }
            HRoute::List => left_out_list(v),
        }
    }

    /// The recipient's own count of this route's downstream requests.
    fn recipient(self, seen: &Seen) -> usize {
        if self == HRoute::Tool {
            seen.calls().len()
        } else {
            seen.lists()
        }
    }

    /// The peer behavior that classifies this route's request as failed while the binding stays usable: a tool reply
    /// carrying the reserved origin key, a discovery answered with a JSON-RPC error.
    fn initial_after(self) -> After {
        if self == HRoute::Tool {
            After::OriginReply
        } else {
            After::ListRpcError
        }
    }

    /// The code of that initially classified failure.
    fn initial_code(self) -> &'static str {
        if self == HRoute::Tool {
            "ProtocolError"
        } else {
            "DownstreamError"
        }
    }

    /// The complete Host line (its id null) of that failure, built from the fixed contract alone: a tool keeps its
    /// received state, the list is the
    /// downstream's error code with the fixed message and Gateway data; a 2026-07-28 Host also gets its result type.
    fn initial_line(self, rev: Rev) -> Value {
        let code = self.initial_code();
        if self == HRoute::List {
            return json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32603,
                "message": codemode_gateway::result::DOWNSTREAM_ERROR,
                "data": {"codemode": {"error": code}}}});
        }
        let inner = json!({"error": code, "call_state": "response_received"});
        let mut result = json!({"content": [{"type": "text", "text": gw_body(code)["message"]}],
            "structuredContent": {"codemode": inner}, "isError": true,
            "_meta": {codemode_gateway::result::ORIGIN_KEY: "gateway"}});
        if rev == Rev::Modern {
            result["resultType"] = json!("complete");
        }
        json!({"jsonrpc": "2.0", "id": null, "result": result})
    }
}

/// One `allow` form, Host revision and peer revision, with the form's H configuration.
struct Combo<'a> {
    label: &'static str,
    h: &'a Configuration,
    rev: Rev,
    down: Down,
}

impl Combo<'_> {
    fn tag(&self, route: HRoute, phase: Phase, what: &str) -> String {
        format!(
            "{} host={:?} peer={:?} {route:?} {phase:?} {what}",
            self.label, self.rev, self.down
        )
    }
}

const H_CAUSES: [Cause; 3] = [Cause::Nothing, Cause::Change, Cause::Close];

/// One cell: the prepared reply held at the Host adapter as the phase says (observed), then one cause, then the
/// release, the exact bytes, the recipient's receipt and the fresh request the connection owes. The first cell of a
/// route (zero bytes held, nothing follows) supplies the reference reply.
async fn h_publication_cell(
    combo: &Combo<'_>,
    route: HRoute,
    phase: Phase,
    cause: Cause,
    reference: &mut Option<Value>,
) {
    let tag = combo.tag(route, phase, &format!("{cause:?}"));
    let cfg = combo.h;
    let registration = cfg.registration();
    let profile = cfg.profile();
    let seen = Arc::new(Seen::default());
    let (ctl, out, input) = (
        SynthCtl::new(),
        OutCtl::default(),
        Arc::new(ProbeCtl::default()),
    );
    let kept: Arc<std::sync::Mutex<Option<Value>>> = Arc::default();
    let (probe, keep, t, o, c) = (
        seen.clone(),
        kept.clone(),
        tag.clone(),
        out.clone(),
        ctl.clone(),
    );
    let known = reference.clone();
    // A prior failure is classified at preparation on a usable binding: one request, one receipt, then the later
    // cause. (A definition's peer answers the collection step at serve start the same way first.)
    let prior = cause.prior_failure();
    let replacement = cause.replacement(route.discovery(), phase);
    let expected = route.initial_line(combo.rev);
    let after = if prior {
        route.initial_after()
    } else {
        After::Nothing
    };
    let peer = synth_ctl_after(seen, after, combo.down, ctl);
    let (end, _) = session_with(
        &registration,
        profile,
        combo.rev,
        peer,
        CoreLaunch::unavailable(),
        (&out, &input),
        |mut w| async move {
            let _release = Releasing(o.clone());
            w.ready().await;
            settled().await;
            // The collection step's list (server-scale S5) is not this request's receipt.
            let base = route.recipient(&probe);
            o.arm(phase);
            let id = route.start(&mut w).await;
            observed("the prepared reply is held at the Host adapter", || {
                o.held()
            })
            .await;
            // The first offering is the prepared success itself: no event has reached the guard since the request.
            let prepared = without_id(&line_value(&o.frame()));
            if let Some(r) = &known {
                assert_eq!(&prepared, r, "{t}: the held frame is the prepared success");
            }
            let fresh_expected = expected.clone();
            assert_eq!(
                route.recipient(&probe) - base,
                1,
                "{t}: the recipient's receipt"
            );
            match cause {
                Cause::Nothing => {}
                Cause::Change => accept_change(&c).await,
                Cause::Close => observe_close(&c).await,
                Cause::ChangeThenClose => {
                    accept_change(&c).await;
                    repoll(&o).await;
                    // The poll after the first event chose the replacement, before any byte: first classified wins.
                    assert!(
                        route.classified(&line_value(&o.offered()), "MetadataChanged"),
                        "{t}: the first classified failure was chosen at the poll after the event"
                    );
                    observe_close(&c).await;
                }
                // The failure was classified at preparation: the later cause is accepted and the held frame polled
                // once more, and nothing replaces or changes it.
                Cause::FailedThenChange | Cause::FailedThenClose => {
                    if cause == Cause::FailedThenChange {
                        accept_change(&c).await;
                    } else {
                        observe_close(&c).await;
                    }
                    repoll(&o).await;
                    if phase == Phase::Zero {
                        let offered = line_value(&o.offered());
                        match replacement {
                            // A left-out result is a prepared success: the poll after the event chose its
                            // replacement.
                            Some(code) => assert!(
                                route.classified(&offered, code),
                                "{t}: the left-out result is replaced after the event"
                            ),
                            None => assert_eq!(
                                without_id(&offered),
                                prepared,
                                "{t}: the failure is offered unchanged after the event"
                            ),
                        }
                    }
                }
                _ => unreachable!("not a Host-route cause"),
            }
            o.release();
            let line = w.recv_bytes().await;
            let got: Value = serde_json::from_slice(&line).expect("one JSON line");
            assert_eq!(got["id"], json!(id), "{t}");
            let mut whole = line.clone();
            whole.push(b'\n');
            // The adapter's observation and the Host's own read agree on the exact bytes.
            let last = if phase == Phase::Zero {
                o.offered()
            } else {
                o.frame()
            };
            assert_eq!(
                whole, last,
                "{t}: the Host read what the adapter was last offered"
            );
            let taken = o.taken();
            let prefix = match phase {
                Phase::Zero => 0,
                Phase::First => 1,
                Phase::AllButLast => whole.len() - 1,
                Phase::Full => whole.len(),
            };
            assert_eq!(
                taken,
                whole[..prefix],
                "{t}: the bytes handed off before the release"
            );
            match replacement {
                Some(code) => assert!(
                    route.classified(&got, code),
                    "{t}: the classified replacement {code}"
                ),
                None => {
                    if prior {
                        // The exact initial failure stands.
                        assert_eq!(
                            without_id(&got),
                            expected,
                            "{t}: the exact initial classified failure stands"
                        );
                    } else {
                        assert!(route.plain(&got), "{t}: the original reply stands");
                    }
                    let stripped = without_id(&got);
                    assert_eq!(
                        stripped, prepared,
                        "{t}: unchanged bytes of the prepared success"
                    );
                    if known.is_none() {
                        *keep.lock().unwrap() = Some(stripped);
                    }
                }
            }
            // A fresh, independently authorized request: the same connection after a change, an additional receipt;
            // after an exit the link started again (p4-server-registry S7), an additional receipt there; refused with
            // nothing sent where the link closed for the process.
            let counted = route.recipient(&probe);
            let next = route.send(&mut w).await;
            if cause.fresh_usable() {
                if prior {
                    // The peer still answers as it did: the same failure, on its own request and receipt.
                    assert_eq!(
                        without_id(&next),
                        fresh_expected,
                        "{t}: a fresh request fails exactly as the first did"
                    );
                } else {
                    assert!(
                        route.plain(&next),
                        "{t}: a fresh request on the usable connection"
                    );
                }
                assert_eq!(
                    route.recipient(&probe),
                    counted + 1,
                    "{t}: an additional independent receipt"
                );
            } else {
                assert!(
                    route.refused(&next),
                    "{t}: a fresh request on a binding that cannot carry it"
                );
                assert_eq!(
                    route.recipient(&probe),
                    counted,
                    "{t}: nothing more was sent"
                );
            }
            assert_eq!(
                probe.starts(),
                1 + u32::from(cause.restarts()),
                "{t}: a reconnect only after an exit"
            );
            assert_eq!(
                probe.cancels(),
                0,
                "{t}: no cancellation reached the recipient"
            );
        },
    )
    .await;
    assert_eq!(end, SessionEnd::Eof, "{tag}");
    if reference.is_none() {
        *reference = kept.lock().unwrap().take();
    }
}

/// The Host routes crossed with the zero-byte, prefix, all-but-delimiter and full-awaiting-flush holds and with each
/// cause: a change before the first byte replaces the reply, after the first byte it cannot; a closed binding
/// replaces a discovery result and never a delivered tool reply; the first classified failure stands over a later
/// close; and the connection's continuation follows the cause.
#[tokio::test(start_paused = true)]
async fn controls_rr2_f7_host_publication_order_by_route() {
    let t = Root::new("rr2-f7-h");
    let mut cells = 0u32;
    for (label, h, _) in f7_setups(&t) {
        for rev in [Rev::Legacy, Rev::Modern] {
            for down in [Down::V2025, Down::V2026] {
                let combo = Combo {
                    label,
                    h: &h,
                    rev,
                    down,
                };
                for route in HRoute::LIVE {
                    let mut reference = None;
                    for phase in PHASES {
                        for cause in H_CAUSES {
                            h_publication_cell(&combo, route, phase, cause, &mut reference).await;
                            cells += 1;
                        }
                    }
                    h_publication_cell(
                        &combo,
                        route,
                        Phase::Zero,
                        Cause::ChangeThenClose,
                        &mut reference,
                    )
                    .await;
                    cells += 1;
                    // A call or discovery already classified as failed on a binding that is still usable, then a
                    // later change or close at the zero-byte and first-byte holds (its own reference): the exact
                    // failure stands, with the original receipt and the connection's continuation.
                    let mut prior = None;
                    for phase in [Phase::Zero, Phase::First] {
                        for cause in [Cause::FailedThenChange, Cause::FailedThenClose] {
                            h_publication_cell(&combo, route, phase, cause, &mut prior).await;
                            cells += 1;
                        }
                    }
                }
            }
        }
    }
    // The H list and the search read the catalog (server-scale S6): no downstream event orders against their reply,
    // and a lost list page is met by the collection step at serve start (controls_f5_*, controls_rr1_f7_lost_*).
    // 2 Host revisions x 2 peer revisions x [1 live route x (4 phases x 3 causes + 1 chained) + 1 live route x 2
    // phases x 2 causes after a prior failure] = 4 x (13 + 4) = 68.
    assert_eq!(cells, 2 * 2 * (13 + 2 * 2));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostEvent {
    /// The Host cancels the request.
    Cancel,
    /// The Host's input ends.
    End,
}

/// One cell of a Host-side event at the phase of the target's publication.
async fn h_host_event_cell(combo: &Combo<'_>, route: HRoute, phase: Phase, event: HostEvent) {
    let tag = combo.tag(route, phase, &format!("{event:?}"));
    let cfg = combo.h;
    let registration = cfg.registration();
    let profile = cfg.profile();
    let seen = Arc::new(Seen::default());
    let (ctl, out, input) = (
        SynthCtl::new(),
        OutCtl::default(),
        Arc::new(ProbeCtl::default()),
    );
    let (probe, t, o, i) = (seen.clone(), tag.clone(), out.clone(), input.clone());
    let (end, _) = session_with(
        &registration,
        profile,
        combo.rev,
        synth_ctl(seen, combo.down, ctl),
        CoreLaunch::unavailable(),
        (&out, &input),
        |mut w| async move {
            let _release = Releasing(o.clone());
            w.ready().await;
            settled().await;
            let base = route.recipient(&probe);
            o.arm(phase);
            let id = route.start(&mut w).await;
            observed("the prepared reply is held at the Host adapter", || {
                o.held()
            })
            .await;
            let frame = o.frame();
            match event {
                HostEvent::Cancel => {
                    // The dispatcher takes Host lines in order, and its channel holds one: once the guard has read
                    // past the second sentinel, the first was taken, so the cancel before it was fully handled.
                    w.cancel(id).await;
                    let a = w.start_ping().await;
                    let b = w.start_ping().await;
                    let mark = w.sent();
                    observed(
                        "the Host guard handled the cancel and both sentinels",
                        || i.consumed(mark),
                    )
                    .await;
                    if phase == Phase::Zero {
                        // The cancel won before the first byte: the reply is suppressed and the writer moved on, so
                        // the sentinels' answers pass the held place without a release.
                        sentinels(&mut w, a, b, &t).await;
                        o.release();
                        assert!(
                            w.recv_within(Duration::from_secs(2)).await.is_none(),
                            "{t}: nothing of the cancelled reply follows"
                        );
                        assert!(
                            o.taken().is_empty(),
                            "{t}: no byte of it was ever handed off"
                        );
                    } else {
                        // After the first byte the cancel is a completed-request cancel: the line completes
                        // unchanged, and the sentinels' answers follow it.
                        o.release();
                        let line = w.recv_bytes().await;
                        let mut whole = line.clone();
                        whole.push(b'\n');
                        assert_eq!(whole, frame, "{t}: the committed reply completed unchanged");
                        assert_eq!(line_value(&line)["id"], json!(id), "{t}");
                        assert!(route.plain(&line_value(&line)), "{t}");
                        sentinels(&mut w, a, b, &t).await;
                    }
                    // The slot retired once: the next admission goes through and is answered.
                    let next = route.send(&mut w).await;
                    assert!(route.plain(&next), "{t}: the next admission");
                    // One receipt per request on a live route; the catalogued routes send nothing.
                    let sent = if route.catalogued() { 0 } else { 2 };
                    assert_eq!(route.recipient(&probe), base + sent, "{t}");
                }
                HostEvent::End => {
                    w.end_input().await;
                    observed(
                        "the Host guard accepted the end and its writer dropped the Host output",
                        || o.dropped(),
                    )
                    .await;
                    let rest = w.rest().await;
                    let want = match phase {
                        Phase::Zero => 0,
                        Phase::First => 1,
                        Phase::AllButLast => frame.len() - 1,
                        Phase::Full => frame.len(),
                    };
                    assert_eq!(
                        rest,
                        o.taken(),
                        "{t}: the Host holds exactly what was handed off"
                    );
                    assert_eq!(
                        rest,
                        frame[..want],
                        "{t}: and that is a prefix of the prepared reply"
                    );
                    assert_eq!(
                        rest.contains(&b'\n'),
                        phase == Phase::Full,
                        "{t}: a delimiter only on a whole line"
                    );
                }
            }
            assert_eq!(
                probe.cancels(),
                0,
                "{t}: no cancellation reached the recipient"
            );
            assert_eq!(probe.starts(), 1, "{t}");
        },
    )
    .await;
    assert_eq!(end, SessionEnd::Eof, "{tag}");
}

/// A Host cancel or the Host's end at each phase of a reply's publication, for the H tool and the H list, in both
/// `allow` forms: before the first byte the reply is suppressed (the writer moves on), after it the cancel is a
/// completed-request cancel and the end writes nothing more, whatever prefix is out, and nothing is ever forwarded
/// to the recipient for an answered request.
#[tokio::test(start_paused = true)]
async fn controls_rr2_f7_host_cancel_and_end_by_phase() {
    let t = Root::new("rr2-f7-event");
    let mut cells = 0u32;
    for (label, h, _) in f7_setups(&t) {
        for rev in [Rev::Legacy, Rev::Modern] {
            for down in [Down::V2025, Down::V2026] {
                let combo = Combo {
                    label,
                    h: &h,
                    rev,
                    down,
                };
                for route in HRoute::ALL {
                    for phase in PHASES {
                        for event in [HostEvent::Cancel, HostEvent::End] {
                            h_host_event_cell(&combo, route, phase, event).await;
                            cells += 1;
                        }
                    }
                }
            }
        }
    }
    // 2 Host revisions x 2 peer revisions x 2 routes x 4 phases x 2 events.
    assert_eq!(cells, 2 * 2 * 2 * 4 * 2);
}

/// B2-F2. A G call whose line is only partly handed off (the recipient's pipe holds 2 KiB and it has stopped
/// reading) must not be finished after the run itself has stopped. Three runs: the control lets the call live and
/// the recipient reads on, which delivers the whole line; a terminal result while the call is pending and a core
/// protocol violation each stop the run with the core still retained, the recipient then reads on, and it must
/// never receive the line. Expected on the current draft: the two stop rows deliver the whole line (the run's own
/// stop does not revoke the writer's owner). Required: no complete line after a stop.
#[tokio::test(start_paused = true)]
async fn controls_f2_g_run_stop_revokes_a_partial_downstream_line() {
    #[derive(Clone, Copy, PartialEq)]
    enum Stop {
        Never,
        Terminal,
        Violation,
    }
    let t = Root::new("f2");
    let cfg = t.load(&t.policy("G", Some(ECHO))).unwrap();
    let registration = cfg.registration();
    let profile = cfg.profile();
    for rev in [Rev::Legacy, Rev::Modern] {
        for stop in [Stop::Never, Stop::Terminal, Stop::Violation] {
            let (core, mut peers) = fake_cores();
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let (end, _) = session(
                &registration,
                LABEL,
                profile,
                rev,
                synth_after(seen, After::StallAfterCollection),
                core,
                |mut w| async move {
                    w.ready().await;
                    settled().await;
                    w.start_call("run_code", json!({"code": "1+1"})).await;
                    let mut core = peers.next().await;
                    core.open().await;
                    core.started().await;
                    core.send(
                        &json!({"type": "tool_call", "run": 0, "call_id": 0, "server_id": "synth",
                        "tool_id": "echo", "arguments": {"pad": "p".repeat(64 * 1024)}}),
                    )
                    .await;
                    // The negotiation is done and a prefix of the call is in the pipe; the recipient reads nothing.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    assert_eq!(probe.calls().len(), 0, "nothing complete yet");
                    assert_eq!(probe.handshake(), 3, "the negotiation is done");
                    let mut answer = None;
                    match stop {
                        Stop::Never => {}
                        Stop::Terminal => {
                            // The result frame alone: the core lives on, so the run's own handling of the result is
                            // what stops the call.
                            core.result_held(completed(
                                json!(null),
                                json!([]),
                                json!([call_entry(0, "outcome_unknown")]),
                            ))
                            .await;
                            // The answer shows that the run took the result and abandoned the call.
                            answer = Some(w.recv().await);
                        }
                        Stop::Violation => {
                            core.send(&json!({"type": "not-a-frame"})).await;
                            assert_eq!(
                                core.recv().await,
                                Some(json!({"type": "stop", "reason": "violation"})),
                                "one violation stop before the recipient reads on"
                            );
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    probe.open_gate();
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if stop == Stop::Never {
                        assert_eq!(probe.calls().len(), 1, "a live call is finished");
                        let outcome = core.recv().await.expect("the call's outcome");
                        assert_eq!(outcome["outcome"]["status"], "response_received");
                        core.result(completed(
                            json!(null),
                            json!([]),
                            json!([call_entry(0, "response_received")]),
                        ))
                        .await;
                    } else {
                        assert_eq!(
                            probe.calls().len(),
                            0,
                            "a stopped run's line is never completed"
                        );
                        assert!(
                            probe.ended_inside_a_line(),
                            "the recipient's input ends inside the line"
                        );
                        match stop {
                            // The core exits only now.
                            Stop::Terminal => core.exit(),
                            _ => {
                                core.result(execution(
                                    "failed",
                                    Value::Null,
                                    json!({"code": "VerificationFailed", "stage": "Running", "message": "m"}),
                                    "deferred",
                                    json!([]),
                                ))
                                .await;
                            }
                        }
                    }
                    let r = match answer {
                        Some(r) => r,
                        None => w.recv().await,
                    };
                    // The Gateway's own ledger, apart from the core's scripted envelope and the recipient's view.
                    match stop {
                        Stop::Violation => assert_eq!(gateway_error(&r).0, "VerificationFailed"),
                        _ => {
                            let run = run_ledger(&r);
                            assert_eq!(run["status"], "completed");
                            let entry = &run["calls"][0];
                            let (state, sends) = if stop == Stop::Never {
                                ("response_received", 1)
                            } else {
                                ("outcome_unknown", 1)
                            };
                            assert_eq!(entry["route"], "tool");
                            assert_eq!(entry["downstream_state"], state);
                            assert_eq!(entry["tool_sends"], sends);
                            assert_eq!(entry["metadata_sends"], 0);
                        }
                    }
                },
            )
            .await;
            assert_eq!(end, SessionEnd::Eof);
        }
    }
}

// ---------------------------------------------------------------- N10-10 send_order (B3A regression controls)

/// B3A regression controls for the relay's ordering of core frames against the writer's progress, written before
/// any production change. One run over a controlled core stdin adapter (every nonempty poll takes a scripted
/// number of bytes, a flush can be held), an independent receiving peer that strictly reassembles the accepted
/// bytes within the relay caps, a scripted recipient that records every line, can hold one reply and records every
/// reply it wrote, and a core peer that writes at causal edges only. The expected ledger is built from the
/// recipient's own record, never from a state the core peer supplied. Every row releases all its gates in a
/// separate cleanup phase and observes the settlement of the adapter, the output reader, the receiving peer and
/// the recipient before the next row; a policy failure and a cleanup failure are reported apart and an
/// unobserved cleanup stops the aggregate. Premise rows hold on the unchanged draft; rows that need the planned
/// ordering primitive are expected to fail on it with the fixed label of the row.
#[tokio::test(start_paused = true)]
async fn send_order() {
    let failed = ordered::all().await;
    assert!(failed.is_empty(), "rows that did not hold: {failed:#?}");
}

/// RR2-F7, relay routes: the first call's result held at the core stdin adapter (zero bytes, a prefix, all but the
/// last byte, whole with the flush pending) while one cause is accepted by the guard, for the tool and both reserved
/// discovery tools, in both Host and peer revisions. See ordered::relay_row.
#[tokio::test(start_paused = true)]
async fn controls_rr2_f7_relay_publication_order_by_route() {
    let failed = ordered::f7_relay_all().await;
    assert!(failed.is_empty(), "rows that did not hold: {failed:#?}");
}

/// RR2-F7, direct relay stops (RunCtl only: no Host session, guard or Host event): a user stop and a shutdown stop at
/// each hold of the first result, for the tool and the reserved definition tool. See ordered::stop_row.
#[tokio::test(start_paused = true)]
async fn controls_rr2_f7_relay_stop_by_phase() {
    let failed = ordered::f7_stop_all().await;
    assert!(failed.is_empty(), "rows that did not hold: {failed:#?}");
}

/// RR2-F7, relay stops through the real guard: the Host's cancellation of the run_code request and the end of the
/// Host's input, each observed at the guard, at each hold of the first result (the tool and both reserved discovery
/// tools, both Host and peer revisions). See ordered::host_stop_row.
///
/// Two separate pieces of evidence, never merged: (1) no Host response follows a cancelled or ended run (an output
/// constraint, observed as the absence of a Host line), and (2) the ledger of the stopped run, which no Host line can
/// carry, so these rows do NOT observe it: the entry of a direct stop is read from the run result, at every hold, in
/// controls_rr2_f7_relay_stop_by_phase.
#[tokio::test(start_paused = true)]
async fn controls_rr2_f7_relay_host_stop_by_phase() {
    let failed = ordered::f7_host_stop_all().await;
    assert!(failed.is_empty(), "rows that did not hold: {failed:#?}");
}

// ---------------------------------------------------------------- N10-07

/// tools/call params that carry metadata claims, which must authorize nothing. None leaves arguments out.
fn claimed(w: &Wire, tool: &str, args: Option<&Value>) -> Value {
    let mut meta = if w.rev == Rev::Modern {
        w.meta()
    } else {
        json!({})
    };
    meta["authorized-claim"] = json!({"grant": "echo-found", "mode": "G"});
    meta[codemode_gateway::guard::SCOPE_KEY] = json!(1);
    let mut params = json!({"name": format!("synth__{tool}"), "_meta": meta});
    if let Some(args) = args {
        params["arguments"] = args.clone();
    }
    params
}

/// The fixed answer to a tools/call whose raw params the guard refuses before any handler runs.
fn invalid_h(r: &Value) -> bool {
    r["error"] == json!({"code": -32602, "message": INVALID_ARGUMENTS})
}

#[tokio::test(start_paused = true)]
async fn argument_contract() {
    let t = Root::new("arguments");
    let cfg = t.load(&t.policy("H", Some(ECHO_SLOW))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        let inside = probe.clone();
        h_session(&cfg, rev, seen, |mut w| async move {
            w.ready().await;
            settled().await;
            let mut sent = 0;
            // A missing arguments member and {} are separate positives for slow. A listed tool takes any object
            // and no arguments at all: arguments never take part in a permission (p4-server-registry S2), so the
            // rows the removed version 2 grants denied by value are allowed now.
            let allowed = [
                ("echo", Some(json!({"message": "synthetic"}))),
                ("echo", Some(json!({"message": "found"}))),
                ("slow", Some(json!({}))),
                ("slow", None),
                ("echo", None),
                ("echo", Some(json!({}))),
                ("echo", Some(json!({"message": "Found"}))),
                ("echo", Some(json!({"message": "found "}))),
                ("echo", Some(json!({"message": "\u{ff46}ound"}))),
                ("echo", Some(json!({"message": "found", "extra": 1}))),
                ("echo", Some(json!({"message": null}))),
                ("echo", Some(json!({"message": 5}))),
                ("echo", Some(json!({"message": ["found"]}))),
                ("echo", Some(json!({"Message": "found"}))),
                ("slow", Some(json!({"x": 1}))),
                ("slow", Some(json!({"message": "found"}))),
            ];
            for (i, (tool, args)) in allowed.iter().enumerate() {
                let r = w
                    .request_raw("tools/call", claimed(&w, tool, args.as_ref()))
                    .await;
                assert!(ok_h(&r), "allowed row {i}");
                sent += 1;
                assert!(
                    inside.calls().len() == sent,
                    "allowed row {i} reaches the recipient once"
                );
            }
            let denied = [("fail", Some(json!({})))];
            for (i, (tool, args)) in denied.iter().enumerate() {
                let r = w
                    .request_raw("tools/call", claimed(&w, tool, args.as_ref()))
                    .await;
                assert!(denied_h(&r), "denied row {i}");
                assert!(
                    inside.calls().len() == sent,
                    "denied row {i} reaches nobody"
                );
            }
            // An explicit arguments member that is not an object is refused by the guard before any handler:
            // the fixed invalid-arguments error, also for an otherwise allowed slow and echo, and nothing sent.
            let malformed = [
                ("slow", json!(null)),
                ("echo", json!(null)),
                ("slow", json!([])),
                ("slow", json!("{}")),
                ("echo", json!(5)),
                ("echo", json!(true)),
            ];
            for (i, (tool, args)) in malformed.iter().enumerate() {
                let r = w
                    .request_raw("tools/call", claimed(&w, tool, Some(args)))
                    .await;
                assert!(invalid_h(&r), "malformed row {i}");
                assert!(
                    inside.calls().len() == sent,
                    "malformed row {i} reaches nobody"
                );
            }
            // The session still works, and nothing refused arrives later.
            let r = w.call("synth__echo", json!({"message": "found"})).await;
            assert!(ok_h(&r));
            sent += 1;
            assert!(w.recv_within(Duration::from_millis(500)).await.is_none());
            assert!(inside.calls().len() == sent);
        })
        .await;
        // The recipient's own record: compiled names, and exactly the approved payloads. An absent member is
        // not a forged null: it is the empty object, and member presence is compared, not an indexed lookup.
        let calls = probe.calls();
        let payloads: Vec<Option<Value>> = calls
            .iter()
            .map(|c| c["params"].get("arguments").cloned())
            .collect();
        assert!(
            payloads
                == [
                    Some(json!({"message": "synthetic"})),
                    Some(json!({"message": "found"})),
                    Some(json!({})),
                    Some(json!({})),
                    Some(json!({})),
                    Some(json!({})),
                    Some(json!({"message": "Found"})),
                    Some(json!({"message": "found "})),
                    Some(json!({"message": "\u{ff46}ound"})),
                    Some(json!({"message": "found", "extra": 1})),
                    Some(json!({"message": null})),
                    Some(json!({"message": 5})),
                    Some(json!({"message": ["found"]})),
                    Some(json!({"Message": "found"})),
                    Some(json!({"x": 1})),
                    Some(json!({"message": "found"})),
                    Some(json!({"message": "found"})),
                ],
            "recipient payloads"
        );
        for c in &calls {
            assert!(["echo", "slow"].contains(&c["params"]["name"].as_str().unwrap()));
            assert!(!c.to_string().contains("authorized-claim"));
        }
    }

    // A repeated decoded name anywhere in a Host message is a framing violation: the session ends at the envelope
    // with no answer, before any decision, and no request reaches the recipient (the collection sweep at serve start
    // started and listed its link, server-scale S5). The first row is the same raw shape without a repeat, so only the repeat explains the
    // difference.
    let rows = [
        r#""name":"synth__echo","arguments":{"message":"found"}"#,
        r#""name":"synth__echo","arguments":{"message":"found","message":"found"}"#,
        r#""name":"synth__echo","arguments":{"message":"synthetic","mess\u0061ge":"found"}"#,
        r#""name":"synth__echo","name":"synth__echo","arguments":{"message":"found"}"#,
        r#""name":"synth__echo","arguments":{"message":"found","x":{"a":{"b":1,"\u0062":2}}}"#,
        r#""name":"synth__echo","arguments":{"message":"found"},"extra":[{"k":1,"k":1}]"#,
    ];
    for rev in [Rev::Legacy, Rev::Modern] {
        for (i, row) in rows.into_iter().enumerate() {
            let repeated = i > 0;
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            let end = h_session_end(&cfg, rev, seen, |mut w| async move {
                w.ready().await;
                settled().await;
                let meta = if w.rev == Rev::Modern {
                    format!(r#""_meta":{},"#, w.meta())
                } else {
                    String::new()
                };
                let line = format!(
                    r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{{meta}{row}}}}}"#
                );
                w.send_raw(line.as_bytes()).await;
                if repeated {
                    assert!(
                        w.recv_within(Duration::from_millis(500)).await.is_none(),
                        "row {i} is not answered"
                    );
                } else {
                    let r = w.recv().await;
                    assert!(ok_h(&r), "control row");
                }
            })
            .await;
            if repeated {
                assert!(
                    end == SessionEnd::Framing(Violation::Unparsable),
                    "row {i} ends the session at the envelope"
                );
                assert!(
                    probe.lists() == 1 && probe.total() == probe.handshake() + 1,
                    "row {i} reaches nobody"
                );
            } else {
                assert!(end == SessionEnd::Eof, "control row ends cleanly");
                assert!(
                    probe.calls().len() == 1,
                    "control row reaches the recipient once"
                );
            }
        }
    }

    // The relay carries the same decision, on the tool alone. A well-formed denied call is not dispatched, a malformed
    // frame is a relay violation, and neither reaches the recipient.
    let cfg = t.load(&t.policy("G", Some(ECHO))).unwrap();
    for rev in [Rev::Legacy, Rev::Modern] {
        let registration = cfg.registration();
        let profile = cfg.profile();
        let (core, mut peers) = fake_cores();
        let seen = Arc::new(Seen::default());
        let probe = seen.clone();
        let (end, _) = session(
            &registration,
            LABEL,
            profile,
            rev,
            synth(seen),
            core,
            |mut w| async move {
                w.ready().await;
                settled().await;
                w.start_call("run_code", json!({"code": "1+1"})).await;
                let mut core = peers.next().await;
                core.open().await;
                core.started().await;
                let rows = [
                    ("echo", json!({"message": "found"}), true),
                    ("echo", json!({"message": "Found"}), true),
                    ("echo", json!({"message": "found", "extra": 1}), true),
                    ("echo", json!({}), true),
                    ("slow", json!({}), false),
                    ("echo", json!({"message": "synthetic"}), true),
                ];
                let mut ledger = Vec::new();
                for (i, (tool, args, allowed)) in rows.into_iter().enumerate() {
                    let outcome = core.call(i as u64, "synth", tool, args).await;
                    if allowed {
                        assert!(outcome["status"] == "response_received", "relay row {i}");
                        ledger.push(call_entry(i as u64, "response_received"));
                    } else {
                        assert!(
                            outcome
                                == json!({"status": "not_dispatched", "error": gw_body("AuthorizationDenied")}),
                            "relay row {i}"
                        );
                        ledger.push(call_entry(i as u64, "not_dispatched"));
                    }
                }
                core.result(completed(json!(null), json!([]), Value::Array(ledger)))
                    .await;
                let r = w.recv().await;
                assert!(r["result"].get("isError").is_none());
                assert!(probe.calls().len() == 5);
                core.exited().await;

                // A frame whose arguments are null is not a call at all: one violation cancel, no tool_result.
                w.start_call("run_code", json!({"code": "1+1"})).await;
                let mut core = peers.next().await;
                core.open().await;
                core.started().await;
                core.send(&json!({"type": "tool_call", "run": 0, "call_id": 0, "server_id": "synth", "tool_id": "slow", "arguments": null}))
                    .await;
                assert!(
                    core.recv().await == Some(json!({"type": "stop", "reason": "violation"})),
                    "one violation stop"
                );
                core.result(execution(
                    "failed",
                    Value::Null,
                    json!({"code": "VerificationFailed", "stage": "Running", "message": "m"}),
                    "deferred",
                    json!([]),
                ))
                .await;
                let r = w.recv().await;
                assert!(gateway_error(&r).0 == "VerificationFailed");
                assert!(probe.calls().len() == 5, "the malformed frame reached nobody");
            },
        )
        .await;
        assert_eq!(end, SessionEnd::Eof);
    }
}

// ---------------------------------------------------------------- N10-12: evidence limits

/// The one permitted synthetic echo value. Its success may appear at the intended recipient and in the matching Host
/// success, nowhere else.
const SHOWN: &str = "synthetic";
/// A payload, client name or setting value that no policy permits. It must reach no recipient, record, command
/// output or Host output.
const WITHHELD: &str = "withheld-n12-marker";
/// The policy and payload words that no public output may carry.
const PRIVATE: [&str; 4] = ["echo-synthetic", "echo-found", "slow-empty", WITHHELD];

fn carries(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

/// N10-12, finite and synthetic. Two kinds of evidence stay apart in every label: the actual Gateway executable
/// (commands in the isolated layout, the record file it can read) and the in-memory scripted recipient and Host of
/// the production session assembly (what reached the recipient and what the Host was answered). Per Host revision a
/// permitted echo succeeds exactly once at the recipient and at the Host, while denied payloads
/// (an ungranted tool, a case alias, a suffix alias, a malformed client identity) reach no recipient and get only fixed
/// answers; another client name selects nothing and is not echoed (p4-server-registry S9). The records, doctor lines
/// and refusal diagnostics of the session and of refused settings carry no argument, policy word, target, raw name or
/// setting value, and the doctor observes the record of its own label and mode. Failure labels are fixed text and never echo a payload. Counts of what reached the
/// recipient are independent of the Gateway's own counters. No core, no code and no Native check runs; the N-10 row
/// reconciliation and the real Windows adapter rows are separate.
#[tokio::test(start_paused = true)]
async fn evidence_limits() {
    let t = Root::new("evidence");
    let mut pid = 40_000u32;
    {
        let cfg = t.load(&t.policy("H", Some(ECHO))).unwrap();
        let registration = cfg.registration();
        let profile = cfg.profile();
        let mut records = Vec::new();
        for rev in [Rev::Legacy, Rev::Modern] {
            let seen = Arc::new(Seen::default());
            let probe = seen.clone();
            // Host outputs by class: the permitted success, the denials and refusals, the neutral list.
            let host: Arc<std::sync::Mutex<[Vec<String>; 3]>> = Arc::default();
            let put = host.clone();
            let (end, record) = session(
                &registration,
                LABEL,
                profile,
                rev,
                synth(seen),
                CoreLaunch::unavailable(),
                |mut w| async move {
                    w.ready().await;
                    settled().await;
                    let ok = w.call("synth__echo", json!({"message": SHOWN})).await;
                    assert!(
                        ok_h(&ok) && ok["result"]["structuredContent"] == json!({"message": SHOWN}),
                        "peer: the permitted echo succeeds at the Host"
                    );
                    put.lock().unwrap()[0].push(ok.to_string());
                    let refused = vec![
                        w.call("synth__fail", json!({"message": WITHHELD})).await,
                        w.call("Synth__echo", json!({"message": WITHHELD})).await,
                        w.call("synth__echo__x", json!({"message": WITHHELD})).await,
                    ];
                    for r in &refused {
                        assert!(denied_h(r), "peer: a denial is the one fixed answer");
                    }
                    put.lock().unwrap()[1].extend(refused.iter().map(Value::to_string));
                    let listed = w.list().await;
                    assert!(
                        listed.get("result").is_some(),
                        "peer: the list still works after the denials"
                    );
                    put.lock().unwrap()[2].push(listed.to_string());
                    if w.rev == Rev::Modern {
                        // Another client name selects nothing: the same list, which echoes no name.
                        let mut wrong = w.meta();
                        wrong[META_INFO] = json!({"name": WITHHELD, "version": "1"});
                        let r = w.request_raw("tools/list", json!({"_meta": wrong})).await;
                        assert!(
                            r["result"] == listed["result"],
                            "peer: another client name gets the same list"
                        );
                        put.lock().unwrap()[2].push(r.to_string());
                    }
                },
            )
            .await;
            assert_eq!(end, SessionEnd::Eof);
            let [success, denied, neutral] = std::mem::take(&mut *host.lock().unwrap());
            assert_eq!(
                (success.len(), neutral.len(), denied.len()),
                (1, 1 + usize::from(rev == Rev::Modern), 3),
                "peer: every Host output was observed"
            );
            assert!(
                success
                    .iter()
                    .all(|s| s.contains(SHOWN) && !carries(s, &PRIVATE)),
                "peer: the Host success carries the permitted marker and no private word"
            );
            assert!(
                denied.iter().chain(&neutral).all(|s| !carries(s, &PRIVATE)),
                "peer: a denial or list carries no private word"
            );
            assert!(
                denied.iter().all(|s| !s.contains(SHOWN)),
                "peer: a denial carries no success marker"
            );
            // What reached the recipient, independently of the Gateway's counters: one permitted call, and every
            // other message is a negotiation or list request.
            let calls = probe.calls();
            assert!(
                calls.len() == 1 && calls[0]["params"]["arguments"] == json!({"message": SHOWN}),
                "peer: exactly the permitted call reached the recipient"
            );
            assert!(
                !carries(&serde_json::to_string(&calls).unwrap(), &PRIVATE),
                "peer: no withheld payload reached the recipient"
            );
            assert_eq!(
                probe.total(),
                probe.handshake() + probe.lists() + calls.len() + probe.cancels(),
                "peer: nothing else reached the recipient"
            );
            records.push(record);
            if rev == Rev::Legacy {
                // A malformed 2025-11-25 client identity is the guard's refusal before the SDK and any request (the
                // collection sweep at serve start started and listed the link, server-scale S5); its raw value is
                // echoed nowhere.
                let seen = Arc::new(Seen::default());
                let probe = seen.clone();
                let refusal: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
                let put = refusal.clone();
                let (end, _) = session(
                    &registration,
                    LABEL,
                    profile,
                    rev,
                    synth(seen),
                    CoreLaunch::unavailable(),
                    |mut w| async move {
                        let r = w
                            .initialize(json!({"title": WITHHELD, "version": "1"}))
                            .await;
                        assert!(
                            r["error"] == json!({"code": -32602, "message": IDENTITY_REFUSED}),
                            "peer: the fixed identity refusal"
                        );
                        put.lock().unwrap().push(r.to_string());
                    },
                )
                .await;
                assert!(
                    end == SessionEnd::Eof,
                    "peer: the refused initialize leaves the session to the Host's end"
                );
                // Only the collection sweep at serve start lists (server-scale S5).
                assert!(
                    probe.lists() == 1 && probe.total() == probe.handshake() + 1,
                    "peer: a refused initialize sends nothing"
                );
                let texts = std::mem::take(&mut *refusal.lock().unwrap());
                assert!(
                    texts.len() == 1 && !carries(&texts[0], &PRIVATE),
                    "peer: the refusal carries no private word"
                );
            }
        }
        // The actual executable: one valid record per session, written by the production writer into the
        // isolated root, one crafted record of the exact observed profile, then the doctor line and both commands.
        let mut crafted = Record::new(LABEL, Mode::H, HintResult::Unverified, JobResult::Ok);
        crafted.host = HostCategory::Codex;
        crafted.host_revision = Revision::V20260728;
        crafted.synth_revision = Revision::V20260728;
        records.push(crafted);
        for record in &records {
            pid += 1;
            let path = write_at(&t.0.root, record, SystemTime::now(), pid)
                .expect("executable: a valid record is written");
            assert!(
                read_record(&path).is_some(),
                "executable: the written record is valid"
            );
            let bytes = fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !carries(&text, &PRIVATE) && !text.contains(SHOWN),
                "executable: a record carries no payload, policy or target word"
            );
        }
        let doctor = t.doctor_json();
        let line = doctor.to_string();
        assert!(
            !carries(&line, &PRIVATE) && !line.contains(SHOWN),
            "executable: the doctor line carries no payload, policy or target word"
        );
        assert_eq!(
            doctor["invalid_records"], 0,
            "executable: no invalid record"
        );
        assert!(
            doctor["observation"]["status"] == "observed",
            "executable: the doctor observes the crafted record"
        );
        t.check_commands(None);
    }
    // Refused settings: the marker sits in a transport value, then in a malformed file. Each command answers with
    // its fixed text; the doctor line and the serve diagnostics carry no setting value.
    let mut bad = t.policy("H", Some(ECHO));
    bad["servers"]["synth"]["transport"] = json!(WITHHELD);
    assert!(
        refusal_of(t.load(&bad)) == Some(StartError::SettingsInvalid),
        "executable: an unknown transport is refused"
    );
    let malformed = format!("{{\"version\":3,\"{WITHHELD}\":");
    for refused in [None, Some(malformed)] {
        let reason = match refused {
            None => "unsupported value at $.servers.*.transport".to_owned(),
            Some(text) => {
                t.write(text.as_bytes());
                match t.read() {
                    Err(r) if r.error == StartError::SettingsMalformed => {}
                    other => panic!(
                        "executable: a malformed file is refused, not {:?}",
                        other.err().map(|r| r.error)
                    ),
                }
                let e = serde_json::from_slice::<Value>(text.as_bytes()).unwrap_err();
                format!("not valid JSON at line {} column {}", e.line(), e.column())
            }
        };
        t.check_commands(Some(&reason));
        let line = t.doctor_json().to_string();
        let serve = t.output("serve");
        let diagnostic = String::from_utf8_lossy(&serve.stderr).into_owned()
            + &String::from_utf8_lossy(&serve.stdout);
        assert!(
            !carries(&line, &PRIVATE) && !carries(&diagnostic, &PRIVATE),
            "executable: a refusal carries no setting value"
        );
        assert!(
            serve.stdout.is_empty() && !serve.status.success(),
            "executable: a refused start writes no stdout"
        );
    }
}

// ---------------------------------------------------------------- N10-12: real Host stdio against the actual Gateway

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as Atomically};

/// A fixture thread: its completion flag (set by its own last act, an unwind included) and its handle, which is joined
/// only after the flag was observed. After the bound the handle is dropped (the thread is detached) and the caller
/// reports it unobserved: a join on an unfinished thread could block the test for good. A join that reports a panic is
/// not a clean completion either; either way the thread stays lost for good.
struct Owned {
    done: Arc<AtomicBool>,
    handle: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Set when the thread was not cleanly reclaimed: its join reported a panic, or it was detached unobserved.
    lost: AtomicBool,
}

impl Owned {
    fn spawn(body: impl FnOnce() + Send + 'static) -> Self {
        struct Finish(Arc<AtomicBool>);
        impl Drop for Finish {
            fn drop(&mut self) {
                self.0.store(true, Atomically::SeqCst);
            }
        }
        let done = Arc::new(AtomicBool::new(false));
        let finish = Finish(done.clone());
        let handle = std::thread::spawn(move || {
            let _finish = finish;
            body();
        });
        Self {
            done,
            handle: std::sync::Mutex::new(Some(handle)),
            lost: AtomicBool::new(false),
        }
    }

    fn finished(&self) -> bool {
        self.done.load(Atomically::SeqCst)
    }

    /// True only for a thread that finished within the bound AND whose join reported no panic. The handle's lock is
    /// recovered if poisoned: this is cleanup of an owned resource, never a reason to report success.
    fn reclaim(&self, bound: Duration) -> bool {
        let end = Instant::now() + bound;
        let handle = || {
            self.handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        };
        while !self.finished() {
            if Instant::now() >= end {
                drop(handle());
                self.lost.store(true, Atomically::SeqCst);
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Some(joined) = handle()
            && joined.join().is_err()
        {
            self.lost.store(true, Atomically::SeqCst);
        }
        !self.lost.load(Atomically::SeqCst)
    }
}

/// The Host's stdout reader: whole lines only, each at most 256 KiB and 1 MiB in all (a line that would pass a cap is
/// not accepted at all and is a fatal overflow), a clean end only as a zero-length read, a read error apart. It can
/// be told to stop at a line boundary after a number of delivered lines and to say so (the acknowledged, delayed Host
/// read): it then reads nothing until released.
struct StdioReader {
    lines: std::sync::mpsc::Receiver<String>,
    hold_after: Arc<AtomicUsize>,
    parked: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
    eof: Arc<AtomicBool>,
    broke: Arc<AtomicBool>,
    overflow: Arc<AtomicBool>,
    thread: Owned,
}

const LINE_LIMIT: usize = 256 * 1024;
const STDOUT_LIMIT: usize = 1 << 20;
const STDERR_LIMIT: usize = 4096;

impl StdioReader {
    fn start(stdout: std::process::ChildStdout, hold_after: Option<usize>) -> Self {
        use std::io::{BufRead, Read};
        let (tx, lines) = std::sync::mpsc::sync_channel::<String>(64);
        let hold = Arc::new(AtomicUsize::new(hold_after.unwrap_or(usize::MAX)));
        let flags: [Arc<AtomicBool>; 5] = Default::default();
        let [parked, quit, eof, broke, overflow] = flags.clone();
        let hold_seen = hold.clone();
        let thread = Owned::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let (mut total, mut delivered) = (0usize, 0usize);
            loop {
                // The acknowledged stop: this is a line boundary, nothing is being read.
                while delivered >= hold_seen.load(Atomically::SeqCst) {
                    parked.store(true, Atomically::SeqCst);
                    if quit.load(Atomically::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                parked.store(false, Atomically::SeqCst);
                let mut line = String::new();
                match (&mut reader)
                    .take(LINE_LIMIT as u64 + 1)
                    .read_line(&mut line)
                {
                    Ok(0) => {
                        eof.store(true, Atomically::SeqCst);
                        return;
                    }
                    Ok(n) => {
                        if n > LINE_LIMIT || total + n > STDOUT_LIMIT {
                            overflow.store(true, Atomically::SeqCst);
                            return;
                        }
                        total += n;
                        delivered += 1;
                        if tx.send(line).is_err() {
                            return;
                        }
                    }
                    Err(_) => {
                        broke.store(true, Atomically::SeqCst);
                        return;
                    }
                }
            }
        });
        let [parked, quit, eof, broke, overflow] = flags;
        Self {
            lines,
            hold_after: hold,
            parked,
            quit,
            eof,
            broke,
            overflow,
            thread,
        }
    }

    fn release(&self) {
        self.hold_after.store(usize::MAX, Atomically::SeqCst);
    }

    fn clean(&self) -> bool {
        self.eof.load(Atomically::SeqCst)
            && !self.broke.load(Atomically::SeqCst)
            && !self.overflow.load(Atomically::SeqCst)
    }
}

/// The child's stderr, bounded: nothing of a chunk that would pass the cap is accepted and that is a fatal overflow;
/// a clean end and a read error are told apart.
struct StdioStderr {
    bytes: Arc<std::sync::Mutex<Vec<u8>>>,
    eof: Arc<AtomicBool>,
    broke: Arc<AtomicBool>,
    overflow: Arc<AtomicBool>,
    thread: Owned,
}

impl StdioStderr {
    fn start(mut stderr: std::process::ChildStderr) -> Self {
        use std::io::Read;
        let bytes: Arc<std::sync::Mutex<Vec<u8>>> = Arc::default();
        let flags: [Arc<AtomicBool>; 3] = Default::default();
        let [eof, broke, overflow] = flags.clone();
        let kept = bytes.clone();
        let thread = Owned::spawn(move || {
            let mut chunk = [0u8; 512];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) => {
                        eof.store(true, Atomically::SeqCst);
                        return;
                    }
                    Ok(n) => {
                        let mut b = kept.lock().unwrap();
                        if b.len() + n > STDERR_LIMIT {
                            overflow.store(true, Atomically::SeqCst);
                            return;
                        }
                        b.extend_from_slice(&chunk[..n]);
                    }
                    Err(_) => {
                        broke.store(true, Atomically::SeqCst);
                        return;
                    }
                }
            }
        });
        let [eof, broke, overflow] = flags;
        Self {
            bytes,
            eof,
            broke,
            overflow,
            thread,
        }
    }

    fn clean(&self) -> bool {
        self.eof.load(Atomically::SeqCst)
            && !self.broke.load(Atomically::SeqCst)
            && !self.overflow.load(Atomically::SeqCst)
    }
}

/// The Host's writer into the child's stdin, on a thread of its own with a queue: the test never blocks in a pipe
/// write, whatever the child is doing. Closing the queue ends the thread and the child's input.
struct HostWriter {
    queue: Option<std::sync::mpsc::Sender<String>>,
    pushed: usize,
    written: Arc<AtomicUsize>,
    failed: Arc<AtomicBool>,
    thread: Owned,
}

impl HostWriter {
    fn start(mut stdin: std::process::ChildStdin) -> Self {
        use std::io::Write;
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let written = Arc::new(AtomicUsize::new(0));
        let failed = Arc::new(AtomicBool::new(false));
        let (count, broke) = (written.clone(), failed.clone());
        let thread = Owned::spawn(move || {
            for line in rx {
                if writeln!(stdin, "{line}")
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    broke.store(true, Atomically::SeqCst);
                    return;
                }
                count.fetch_add(1, Atomically::SeqCst);
            }
        });
        Self {
            queue: Some(tx),
            pushed: 0,
            written,
            failed,
            thread,
        }
    }

    fn close(&mut self) {
        self.queue = None;
    }
}

/// The stage after which a synthetic setup failure is injected (a deterministic panic, never an OS failure), to control
/// the unwind of a partly constructed session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Attach {
    Spawned,
    Writer,
    Reader,
}

/// One real Gateway session over its own stdio. The guard exists from the moment the child does, and every actor is
/// attached to it the moment it is created (a panic between two attachments therefore still settles the ones that
/// exist). Every actor (the child, the writer, both readers) is observed finished, or the root it runs under is
/// preserved: the root's uncertainty count is raised from the start and lowered only when all of them were
/// positively observed finished, so a panic or a timeout anywhere keeps the private root. Fields drop in order after
/// Drop::drop has settled them; the caller's private root outlives all of them.
struct HostStdio {
    writer: Option<HostWriter>,
    reader: Option<StdioReader>,
    stderr: Option<StdioStderr>,
    child: bounded::ChildOwner,
    uncertain: Arc<AtomicUsize>,
    settled: bool,
    next: u64,
    modern: bool,
    /// Every raw stdout line received, in order, the handshake's included.
    seen: Vec<String>,
    /// Further actor threads of the fixture that settle() must observe like the attached ones (the deterministic
    /// controls of a panicked actor put theirs here; a session needs none).
    extra: Vec<Owned>,
}

impl HostStdio {
    /// Launch and hint assumptions, explicit: the disposable Debug Gateway and fixed synth copied into the private
    /// layout (Root::install), started as the Host would start it (serve --host codex) with piped stdin, stdout
    /// and stderr, the hint variable removed (the hint is UNVERIFIED), no other environment change, no core, no
    /// shell, no process hunting. hold_after stops the Host's stdout reader at a line boundary after that many lines.
    fn start(t: &Root, modern: bool, hold_after: Option<usize>) -> Self {
        Self::start_with(t, modern, hold_after, None, &[])
    }

    /// [`Self::start`] with an injected setup failure and extra environment variables for the Gateway.
    fn start_with(
        t: &Root,
        modern: bool,
        hold_after: Option<usize>,
        fail_after: Option<Attach>,
        env: &[(&str, &str)],
    ) -> Self {
        let mut command = Command::new(t.dir().join(GATEWAY));
        command
            .args(["serve", "--host", LABEL])
            .env_remove(HINT_VAR)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = bounded::ChildOwner(command.spawn().expect("start the fixed Gateway"));
        t.0.root.uncertain.fetch_add(1, Atomically::SeqCst);
        // From here on a panic unwinds through Drop, which settles whatever has been attached.
        let mut me = Self {
            writer: None,
            reader: None,
            stderr: None,
            child,
            uncertain: t.0.root.uncertain.clone(),
            settled: false,
            next: 1,
            modern,
            seen: Vec::new(),
            extra: Vec::new(),
        };
        let inject = |stage: Attach| {
            assert!(fail_after != Some(stage), "synthetic setup failure");
        };
        inject(Attach::Spawned);
        let stdin = me.child.stdin.take().expect("piped stdin");
        me.writer = Some(HostWriter::start(stdin));
        inject(Attach::Writer);
        let stdout = me.child.stdout.take().expect("piped stdout");
        me.reader = Some(StdioReader::start(stdout, hold_after));
        inject(Attach::Reader);
        let stderr = me.child.stderr.take().expect("piped stderr");
        me.stderr = Some(StdioStderr::start(stderr));
        me
    }

    fn meta(&self) -> Value {
        json!({META_VERSION: "2026-07-28", META_CAPS: {},
            META_INFO: {"name": expected_client_name(Host::Codex), "version": "1.0.0"}})
    }

    fn reader(&self) -> &StdioReader {
        self.reader.as_ref().expect("the Host reader is attached")
    }

    /// One Host line, queued and observed written within the bound.
    fn send(&mut self, v: &Value) {
        let writer = self.writer.as_mut().expect("the Host writer is attached");
        writer.pushed += 1;
        writer
            .queue
            .as_ref()
            .expect("the Host input is open")
            .send(v.to_string())
            .expect("the Host writer thread is alive");
        let end = Instant::now() + BOUND;
        while writer.written.load(Atomically::SeqCst) < writer.pushed {
            assert!(
                !writer.failed.load(Atomically::SeqCst) && Instant::now() < end,
                "a Host line was not written within the bound"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The next stdout line within the bound, parsed together with its raw text; the raw line is kept.
    fn recv(&mut self) -> (Value, String) {
        let raw = self
            .reader()
            .lines
            .recv_timeout(BOUND)
            .expect("a Gateway line within the bound");
        self.seen.push(raw.clone());
        (serde_json::from_str(&raw).expect("one JSON line"), raw)
    }

    fn release_reader(&self) {
        self.reader().release();
    }

    /// The reader's own acknowledgement that it stopped at a line boundary (never a delay standing in for it).
    fn await_parked(&self) {
        let end = Instant::now() + BOUND;
        while !self.reader().parked.load(Atomically::SeqCst) {
            assert!(
                Instant::now() < end,
                "the Host reader did not acknowledge its pause"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn handshake(&mut self) {
        if self.modern {
            return;
        }
        let id = self.next;
        self.next += 1;
        self.send(
            &json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": expected_client_name(Host::Codex), "version": "1.0.0"}}}),
        );
        let (r, _) = self.recv();
        assert!(
            r["id"] == json!(id) && r.get("result").is_some(),
            "the handshake is accepted"
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    /// One request written without waiting; its id.
    fn begin(&mut self, method: &str, mut params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        if self.modern {
            params["_meta"] = self.meta();
        }
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// Closes the Host's writer and settles every attached actor: the child's exit first (graceful on the end of its
    /// input, then, only if it is still alive after a bound, a kill whose exit is then observed), then the threads'
    /// completion flags, and only after those their handles (a thread that panicked is not a clean completion). True
    /// only when ALL were positively observed; then and only then the root's uncertainty is lowered. A failure is a
    /// fixed diagnostic and keeps the root.
    fn settle(&mut self) -> bool {
        if self.settled {
            return true;
        }
        if let Some(writer) = self.writer.as_mut() {
            writer.close();
        }
        // A stdin handle that no writer ever took is closed here, so the child sees the end of its input.
        drop(self.child.stdin.take());
        if let Some(reader) = self.reader.as_ref() {
            reader.quit.store(true, Atomically::SeqCst);
            reader.release();
        }
        let exited = self.child.try_wait().ok().flatten().is_some()
            || self
                .child
                .wait_until(Instant::now() + Duration::from_secs(3))
                .is_some()
            || {
                let _ = self.child.kill();
                self.child
                    .wait_until(Instant::now() + Duration::from_secs(3))
                    .is_some()
            };
        let bound = Duration::from_secs(5);
        // Every attached thread is reclaimed (no short circuit): each one's completion is its own observation.
        let threads = [
            self.writer.as_ref().is_none_or(|w| w.thread.reclaim(bound)),
            self.reader.as_ref().is_none_or(|r| r.thread.reclaim(bound)),
            self.stderr.as_ref().is_none_or(|s| s.thread.reclaim(bound)),
        ];
        let extra: Vec<bool> = self.extra.iter().map(|o| o.reclaim(bound)).collect();
        let observed = exited && threads.iter().all(|t| *t) && extra.iter().all(|t| *t);
        if observed {
            self.settled = true;
            self.uncertain.fetch_sub(1, Atomically::SeqCst);
        } else {
            eprintln!("fixture actor not observed finished: the private root is preserved");
        }
        observed
    }

    /// Closes the Host's input and observes, independently and within the bound: the child's exit, then the
    /// completion of every thread, the clean end of stdout and stderr, and what is left. Returns the exit status, every
    /// raw stdout line received (the handshake's included) and the stderr bytes.
    fn finish(mut self) -> (std::process::ExitStatus, Vec<String>, Vec<u8>) {
        if let Some(writer) = self.writer.as_mut() {
            writer.close();
        }
        let status = self
            .child
            .wait_until(Instant::now() + BOUND)
            .expect("the Gateway exited within the bound after the Host's end of input");
        // The readers end only on the child's end of stream: neither is told to quit before they were observed.
        let end = Instant::now() + BOUND;
        while !(self.reader().thread.finished()
            && self
                .stderr
                .as_ref()
                .expect("stderr is attached")
                .thread
                .finished())
        {
            assert!(
                Instant::now() < end,
                "a reader did not finish within the bound"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            self.reader().clean(),
            "the stdout stream ended cleanly within its caps"
        );
        assert!(
            self.stderr.as_ref().expect("stderr is attached").clean(),
            "the stderr stream ended cleanly within its cap"
        );
        assert!(self.settle(), "every fixture actor was observed finished");
        let rest: Vec<String> = self.reader().lines.try_iter().collect();
        self.seen.extend(rest);
        let err = self
            .stderr
            .as_ref()
            .expect("stderr is attached")
            .bytes
            .lock()
            .unwrap()
            .clone();
        (status, std::mem::take(&mut self.seen), err)
    }
}

impl Drop for HostStdio {
    fn drop(&mut self) {
        self.settle();
    }
}

/// The new entries of the record directory `dir` (those not in `before`) as file name and text, for the caller's
/// secret search. Records are the entries whose name `record::parse_file_name` knows: at least one, each a complete
/// valid record. Any other new entry is only the temporary file of a write the Gateway reported failed on `stderr`: a
/// writer still writing at the process exit leaves it (gateway.md §10.6, §10.11). A silent loss still fails.
fn fresh_entries(
    dir: &Path,
    before: &std::collections::BTreeSet<std::ffi::OsString>,
    stderr: &str,
    label: &str,
) -> Vec<(String, String)> {
    let fresh: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .expect("the record directory exists")
        .filter_map(Result::ok)
        .filter(|e| !before.contains(&e.file_name()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    let mut records = 0;
    for (name, path) in &fresh {
        if codemode_gateway::record::parse_file_name(name).is_some() {
            records += 1;
            assert!(
                read_record(path).is_some(),
                "{label}: the produced record {name} is a complete valid file"
            );
        } else {
            assert!(
                name.ends_with(".tmp")
                    && stderr.contains(codemode_gateway::record::WRITE_FAILED_LINE),
                "{label}: the new entry {name} is the temporary file of a write reported failed"
            );
        }
    }
    assert!(records > 0, "{label}: the session produced a record");
    fresh
        .into_iter()
        .map(|(name, path)| {
            let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
            (name, text)
        })
        .collect()
}

/// N10-12 against the actual executable, finite. Per Host revision and Host read timing (prompt, or
/// delayed: the Host's reader acknowledges that it stopped at a line boundary before any request is written, and is
/// released only after every request was written): the permitted echo succeeds at the Host, a denied tool and a case
/// alias are the fixed answers, another client name gets the list (p4-server-registry S9), the Host's end of input
/// ends the child with exit 0,
/// and afterwards: every raw stdout line (the handshake's included) is accounted for, the permitted marker is on
/// exactly one line (the matching success), the withheld marker and the policy words appear on no stdout line, no
/// stderr byte and no produced record or doctor line, and each new record file is valid. Both reads end cleanly within
/// their caps. What this cannot observe is stated, not inferred: the
/// Gateway's own writer offsets and flush (only bytes the Host thread received) and the synth child's exit (the
/// Gateway owns it). The physical Host output under backpressure is the private in-crate pair
/// run::relay_order::controls_b4_pipes_host_output_*, NOT_RUN.
#[test]
fn evidence_limits_stdio() {
    for (modern, delayed) in [(false, false), (true, false), (false, true), (true, true)] {
        let label = format!("modern={modern} delayed={delayed}");
        let t = Root::new("stdio");
        let mut data = t.policy("H", Some(ECHO));
        data["record"] = json!(true);
        t.load(&data).unwrap();
        let before: std::collections::BTreeSet<_> =
            fs::read_dir(codemode_gateway::record::records_dir(&t.0.root))
                .map(|d| d.filter_map(Result::ok).map(|e| e.file_name()).collect())
                .unwrap_or_default();
        // The delayed Host stops reading after the handshake's lines: one for the legacy initialize answer, none for
        // the modern revision.
        let hold = delayed.then_some(usize::from(!modern));
        let mut host = HostStdio::start(&t, modern, hold);
        host.handshake();
        if delayed {
            host.await_parked();
        }
        let echo = host.begin(
            "tools/call",
            json!({"name": "synth__echo", "arguments": {"message": SHOWN}}),
        );
        let mut ids = vec![echo];
        if !delayed {
            let (ok, _) = host.recv();
            assert!(
                ok["id"] == json!(echo)
                    && ok_h(&ok)
                    && ok["result"]["structuredContent"] == json!({"message": SHOWN}),
                "{label}: the permitted echo succeeds at the Host"
            );
            ids.clear();
        }
        let denied_ids = vec![
            host.begin(
                "tools/call",
                json!({"name": "synth__fail", "arguments": {"message": WITHHELD}}),
            ),
            host.begin(
                "tools/call",
                json!({"name": "Synth__echo", "arguments": {"message": WITHHELD}}),
            ),
        ];
        // Another client name selects nothing (p4-server-registry S9): a list answer that echoes no name.
        let mut listed = None;
        if modern {
            let mut wrong = host.meta();
            wrong[META_INFO] = json!({"name": WITHHELD, "version": "1"});
            let id = host.next;
            host.next += 1;
            host.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {"_meta": wrong}}));
            ids.push(id);
            listed = Some(id);
        }
        if delayed {
            // Every request was written while the reader was acknowledged parked; now it reads.
            host.release_reader();
        }
        ids.extend(&denied_ids);
        let mut answers = Vec::new();
        for _ in &ids {
            answers.push(host.recv());
        }
        let mut answered: Vec<u64> = answers
            .iter()
            .map(|(r, _)| r["id"].as_u64().unwrap())
            .collect();
        answered.sort_unstable();
        let mut want: Vec<u64> = ids.clone();
        want.sort_unstable();
        assert_eq!(answered, want, "{label}: every request was answered once");
        for (r, _) in &answers {
            if r["id"] == json!(echo) {
                assert!(
                    ok_h(r) && r["result"]["structuredContent"] == json!({"message": SHOWN}),
                    "{label}: the permitted echo succeeds at the Host"
                );
            } else if listed.is_some_and(|id| r["id"] == json!(id)) {
                let names: Vec<&str> = r["result"]["tools"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
                    .unwrap_or_default();
                assert!(
                    names == ["synth__echo"],
                    "{label}: another client name gets the list"
                );
            } else {
                assert!(denied_h(r), "{label}: a denial is a fixed answer");
            }
        }
        let expected_lines = usize::from(!modern) + 1 + denied_ids.len() + usize::from(modern);
        let (status, lines, stderr) = host.finish();
        assert!(status.success(), "{label}: the Gateway exited 0");
        assert_eq!(
            lines.len(),
            expected_lines,
            "{label}: every stdout line is accounted for, the handshake's included"
        );
        assert_eq!(
            lines.iter().filter(|l| l.contains(SHOWN)).count(),
            1,
            "{label}: the permitted marker is on exactly one stdout line"
        );
        let success: Vec<&String> = lines.iter().filter(|l| l.contains(SHOWN)).collect();
        assert!(
            serde_json::from_str::<Value>(success[0])
                .is_ok_and(|v| v["id"] == json!(echo) && ok_h(&v)),
            "{label}: and it is the matching success"
        );
        assert!(
            lines.iter().all(|l| !carries(l, &PRIVATE)),
            "{label}: no withheld marker or policy word on any stdout line"
        );
        let stderr = String::from_utf8_lossy(&stderr);
        assert!(
            !carries(&stderr, &PRIVATE) && !stderr.contains(SHOWN),
            "{label}: no marker or policy word on stderr"
        );
        let dir = codemode_gateway::record::records_dir(&t.0.root);
        for (name, text) in fresh_entries(&dir, &before, &stderr, &label) {
            assert!(
                !carries(&text, &PRIVATE) && !text.contains(SHOWN),
                "{label}: the new entry {name} carries no payload, policy or target word"
            );
        }
        let doctor = t.doctor_json();
        let line = doctor.to_string();
        assert!(
            !carries(&line, &PRIVATE) && !line.contains(SHOWN),
            "{label}: the doctor line carries no payload, policy or target word"
        );
        assert_eq!(doctor["invalid_records"], 0, "{label}");
        // The doctor's status is not asserted: the hint variable is removed here, so whether the produced record
        // qualifies as an observation is a launch assumption this test does not claim.
    }
}

/// p4-server-registry S4 against the actual executable. A canary in the Gateway's environment, referenced by synth's
/// `env`, resolves at start; a second server whose reference names an absent variable is registered, left out of the
/// H list and unavailable at the point of use, while synth works and the start is not refused. The canary is on no
/// stdout line, no stderr byte, no new record and no doctor line (a doctor run with the canary set counts the
/// unresolved server and prints no value).
#[test]
fn secrets_stay_out_of_every_output() {
    const CANARY_VAR: &str = "CODEMODE_N12_CANARY";
    const ABSENT_VAR: &str = "CODEMODE_N12_ABSENT";
    const CANARY: &str = "canary-n12-secret-value";
    assert!(
        std::env::var_os(ABSENT_VAR).is_none(),
        "the unresolved reference names an absent variable"
    );
    let t = Root::new("secrets");
    let mut data = t.policy("H", Some(ECHO));
    data["record"] = json!(true);
    data["servers"]["synth"]["env"] = json!({"SYNTH_TOKEN": {"env": CANARY_VAR}});
    data["servers"]["vault"] = json!({"transport": "stdio", "command": t.0.synth(),
        "env": {"VAULT_TOKEN": {"env": ABSENT_VAR}}, "allow": ["echo"]});
    t.load(&data).unwrap();
    let before: std::collections::BTreeSet<_> =
        fs::read_dir(codemode_gateway::record::records_dir(&t.0.root))
            .map(|d| d.filter_map(Result::ok).map(|e| e.file_name()).collect())
            .unwrap_or_default();
    let mut host = HostStdio::start_with(&t, false, None, None, &[(CANARY_VAR, CANARY)]);
    host.handshake();
    let list = host.begin("tools/list", json!({}));
    let (r, _) = host.recv();
    let names: Vec<&str> = r["result"]["tools"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        r["id"] == json!(list) && names == ["synth__echo"],
        "the unresolved server is left out of the list"
    );
    let echo = host.begin(
        "tools/call",
        json!({"name": "synth__echo", "arguments": {"message": SHOWN}}),
    );
    let (r, _) = host.recv();
    assert!(
        r["id"] == json!(echo) && ok_h(&r),
        "the server with a resolved reference works: {r}"
    );
    let vault = host.begin(
        "tools/call",
        json!({"name": "vault__echo", "arguments": {"message": SHOWN}}),
    );
    let (r, _) = host.recv();
    assert!(
        r["id"] == json!(vault)
            && gateway_error(&r)
                == (
                    "ServerUnavailable".to_owned(),
                    Some("not_dispatched".to_owned())
                ),
        "the server with an unresolved reference is unavailable: {r}"
    );
    let (status, lines, stderr) = host.finish();
    assert!(status.success(), "the Gateway exited 0");
    assert!(
        lines.iter().all(|l| !l.contains(CANARY)),
        "no stdout line carries the canary"
    );
    assert!(
        !String::from_utf8_lossy(&stderr).contains(CANARY),
        "stderr carries no canary"
    );
    let dir = codemode_gateway::record::records_dir(&t.0.root);
    let err = String::from_utf8_lossy(&stderr);
    for (name, text) in fresh_entries(&dir, &before, &err, "secrets") {
        assert!(
            !text.contains(CANARY),
            "the new entry {name} carries no canary"
        );
    }
    let mut doctor = t.command("doctor");
    doctor.env(CANARY_VAR, CANARY);
    let out = bounded::run(&t.0.root, &mut doctor, Instant::now() + BOUND);
    assert!(out.status.success() && out.stderr.is_empty());
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!text.contains(CANARY), "the doctor line carries no canary");
    let line: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (&line["servers"], &line["servers_unresolved"]),
        (&json!(2), &json!(1))
    );
}

/// A malformed 2025-11-25 client identity against the actual executable (another client name is no longer refused,
/// p4-server-registry S9): the guard's fixed refusal on stdout, nothing else on either stream, and the child ends after
/// the Host's end of input.
#[test]
fn evidence_limits_stdio_identity_refusal() {
    let t = Root::new("stdio-identity");
    let mut host = HostStdio::start(&t, false, None);
    let id = host.next;
    host.next += 1;
    host.send(
        &json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"title": WITHHELD, "version": "1"}}}),
    );
    let (r, raw) = host.recv();
    assert!(
        r["id"] == json!(id) && r["error"] == json!({"code": -32602, "message": IDENTITY_REFUSED}),
        "the fixed identity refusal"
    );
    assert!(!carries(&raw, &PRIVATE), "the refusal carries no raw name");
    let (_, lines, stderr) = host.finish();
    assert_eq!(lines.len(), 1, "nothing else was written to stdout");
    let stderr = String::from_utf8_lossy(&stderr);
    assert!(!carries(&stderr, &PRIVATE), "no raw name on stderr");
}

/// A synthetic setup failure (a deterministic panic injected after the child exists, after its writer is attached, and
/// after its reader is attached with its acknowledged gate armed; never an OS failure) unwinds through the session guard:
/// the gated reader is released, every attached actor is observed finished, the child's exit is observed, and the
/// root's uncertainty is back at zero, so the actors are positively settled and not merely preserved.
#[test]
fn partial_host_stdio_setup_settles_on_unwind() {
    let t = Root::new("stdio-partial");
    for stage in [Attach::Spawned, Attach::Writer, Attach::Reader] {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            HostStdio::start_with(&t, true, Some(0), Some(stage), &[]);
        }));
        assert!(outcome.is_err(), "the synthetic setup failure unwound");
        assert_eq!(
            t.0.root.uncertain.load(Atomically::SeqCst),
            0,
            "every attached actor and the child were observed finished"
        );
    }
}

/// The result of a fixture thread is read, not assumed: a thread whose join reports a panic is not a clean completion
/// (the completion flag is set by an unwind too), a thread that did not finish in the bound is detached and reported,
/// and a lost thread stays lost on every later reclaim. Deterministic: synthetic threads, no child, no OS fault.
#[test]
fn owned_thread_results_are_read_and_classified() {
    let clean = Owned::spawn(|| {});
    assert!(clean.reclaim(BOUND), "a thread that returned is clean");
    assert!(
        clean.reclaim(Duration::ZERO),
        "a clean thread stays clean once it was reclaimed"
    );
    let panicked = Owned::spawn(|| panic!("synthetic actor panic"));
    assert!(
        !panicked.reclaim(BOUND),
        "a thread whose join reports a panic is not a clean completion"
    );
    assert!(
        !panicked.reclaim(Duration::ZERO),
        "a panicked thread stays lost on every later reclaim"
    );
    let stop = Arc::new(AtomicBool::new(false));
    let waiting = stop.clone();
    let blocked = Owned::spawn(move || {
        while !waiting.load(Atomically::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    assert!(
        !blocked.reclaim(Duration::ZERO),
        "a thread unfinished at the bound is not observed"
    );
    stop.store(true, Atomically::SeqCst);
    let end = Instant::now() + BOUND;
    while !blocked.finished() {
        assert!(Instant::now() < end, "the freed control thread ended");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        !blocked.reclaim(Duration::ZERO),
        "a detached thread stays lost although it ended later"
    );
}

/// A panicked actor of a real session's fixture keeps the private root: settle() reports it as not clean and does not
/// lower the root's uncertainty; after that actor is gone and every other actor was observed, the same session settles
/// and the count is back at zero, so the test leaves nothing behind. The child is the approved fixed Debug Gateway,
/// as in the other stdio controls; the panic is a synthetic thread of the fixture, never an OS fault.
#[test]
fn host_stdio_settle_keeps_the_root_for_a_panicked_actor() {
    let t = Root::new("stdio-actor-panic");
    let mut host = HostStdio::start(&t, true, None);
    host.extra
        .push(Owned::spawn(|| panic!("synthetic actor panic")));
    assert!(!host.settle(), "a panicked actor is not a clean completion");
    assert_eq!(
        t.0.root.uncertain.load(Atomically::SeqCst),
        1,
        "the root stays preserved while an actor was not positively observed"
    );
    host.extra.clear();
    assert!(
        host.settle(),
        "with the panicked actor gone and every other one observed, the session settles"
    );
    assert_eq!(
        t.0.root.uncertain.load(Atomically::SeqCst),
        0,
        "the root is released only after a positive observation of everything"
    );
}

/// The private root is preserved, on a regular exit and on an unwinding one, while an actor of the fixture is not
/// positively observed finished; with the count back at zero it is removed as before. Synthetic: no child, no thread.
/// The test removes only the two directories it asked the helper to keep.
#[test]
fn private_root_is_preserved_while_an_actor_is_unobserved() {
    let kept = {
        let t = Root::new("preserve-regular");
        t.0.root.uncertain.fetch_add(1, Atomically::SeqCst);
        t.0.root.to_path_buf()
    };
    assert!(
        kept.is_dir(),
        "kept on a regular exit with an unobserved actor"
    );
    let slot: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let t = Root::new("preserve-unwind");
        *slot.lock().unwrap() = Some(t.0.root.to_path_buf());
        t.0.root.uncertain.fetch_add(1, Atomically::SeqCst);
        panic!("synthetic failure with an unobserved actor");
    }));
    assert!(outcome.is_err(), "the synthetic failure unwound");
    let unwound = slot.lock().unwrap().take().expect("the root's path");
    assert!(
        unwound.is_dir(),
        "kept on an unwinding exit with an unobserved actor"
    );
    let cleared = {
        let t = Root::new("preserve-cleared");
        t.0.root.uncertain.fetch_add(1, Atomically::SeqCst);
        t.0.root.uncertain.fetch_sub(1, Atomically::SeqCst);
        t.0.root.to_path_buf()
    };
    assert!(
        !cleared.exists(),
        "removed as before once every actor was observed"
    );
    fs::remove_dir_all(&kept).expect("clean what this test created");
    fs::remove_dir_all(&unwound).expect("clean what this test created");
}

/// N10-12 for mode G, bounded and in memory (the production session assembly with the fixed fake core and the scripted
/// recipient; no process, no real core, no Worker). Per `allow` (a list of echo, a list of echo and slow, and `[]`, which
/// grants nothing), Host revision and PEER revision, independently: the three G tools only; the
/// H alias of the tool is denied with no effect; discovery shows only what the grants allow and a forbidden or unknown
/// destination is the one fixed denial that echoes no raw name and sends nothing; a permitted run reaches exactly the
/// permitted destination and argument at the recipient, while a forbidden tool is the fixed denial, not dispatched, with no word of the denied payload anywhere; the permitted marker, which the
/// fake core returns as the run's value and content, reaches the Host's run answer and nothing withheld does. Scanned
/// for the withheld and policy words: every raw line the Host received (the handshake, the tool list, each answer), the
/// core-visible run frame and each core outcome including the successful one, the recipient's calls, the session's G
/// record (written and read back by the production writer and reader) and the doctor line. A Host with no grant
/// reaches nothing downstream: discovery finds nothing and definition is refused with no start, and `run_code` (which
/// needs no grant) starts one core whose scripted rejection is the answer. Premises: the hint is unverified, and the fake core's result is scripted by this test; the physical G
/// output of a real core is outside this control and stays BLOCKED on a bounded G output fixture that is not
/// authorized here. Sessions: 3 setups x 2 Host revisions x 2 peer revisions = 12 (8 granted, 4 denied).
#[tokio::test(start_paused = true)]
async fn evidence_limits_g() {
    let t = Root::new("evidence-g");
    let mut pid = 50_000u32;
    for (wide, granted) in [(false, true), (true, true), (false, false)] {
        // `allow: []` registers synth and grants nothing: it is never started.
        let allow = match (wide, granted) {
            (_, false) => NONE,
            (false, true) => ECHO,
            (true, true) => ECHO_SLOW,
        };
        let cfg = t.load(&t.policy("G", Some(allow))).unwrap();
        let registration = cfg.registration();
        let profile = cfg.profile();
        for rev in [Rev::Legacy, Rev::Modern] {
            for down in [Down::V2025, Down::V2026] {
                let label = format!("wide={wide} granted={granted} host={rev:?} peer={down:?}");
                let (core, mut peers) = fake_cores();
                let seen = Arc::new(Seen::default());
                let probe = seen.clone();
                let texts: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
                let put = texts.clone();
                let label_in = label.clone();
                let (end, record) = session(
                    &registration,
                    LABEL,
                    profile,
                    rev,
                    synth_peer(seen, After::Nothing, down),
                    core,
                    |mut w| async move {
                        let label = label_in;
                        w.ready().await;
                        settled().await;
                        assert_eq!(w.names().await, ["run_code"], "{label}");
                        // No H exposure in G, and the denial carries nothing of the payload.
                        let h = w.call("synth__echo", json!({"message": WITHHELD})).await;
                        assert!(denied_h(&h), "{label}: no H alias in G");
                        put.lock().unwrap().push(h.to_string());
                        let search = [("search_tools", json!({"query": "o"}))];
                        let found = discover(&mut w, &mut peers, &search).await.remove(0);
                        put.lock().unwrap().push(found.to_string());
                        let ids: Vec<String> = found["result"]["structuredContent"]["items"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|i| i["tool_id"].as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let permitted = allow;
                        if granted {
                            assert!(
                                !ids.is_empty()
                                    && ids.iter().all(|i| permitted.contains(&i.as_str())),
                                "{label}: discovery shows only permitted tools"
                            );
                        } else {
                            assert!(
                                ids.is_empty(),
                                "{label}: a Host with no grant discovers nothing"
                            );
                        }
                        let lists = probe.lists();
                        let calls_before = probe.total();
                        // Forbidden and unknown destinations: one fixed denial, no raw name, nothing sent.
                        let denied = [
                            json!({"server_id": "synth", "tool_id": "fail"}),
                            json!({"server_id": "synth", "tool_id": WITHHELD}),
                            json!({"server_id": WITHHELD, "tool_id": "echo"}),
                        ]
                        .map(|args| ("get_tool_definition", args));
                        for r in discover(&mut w, &mut peers, &denied).await {
                            assert_eq!(
                                gateway_error(&r),
                                ("AuthorizationDenied".to_owned(), None),
                                "{label}: a forbidden destination"
                            );
                            put.lock().unwrap().push(r.to_string());
                        }
                        assert_eq!(
                            (probe.lists(), probe.total()),
                            (lists, calls_before),
                            "{label}: a denial sent nothing"
                        );
                        let echo = json!({"server_id": "synth", "tool_id": "echo"});
                        let def = discover(&mut w, &mut peers, &[("get_tool_definition", echo)])
                            .await
                            .remove(0);
                        put.lock().unwrap().push(def.to_string());
                        if granted {
                            assert!(ok_h(&def), "{label}: the permitted definition");
                        } else {
                            assert_eq!(
                                gateway_error(&def),
                                ("AuthorizationDenied".to_owned(), None),
                                "{label}"
                            );
                        }
                        if !granted {
                            // run_code needs no grant: it starts one core, and a scripted rejection answers it.
                            w.start_call("run_code", json!({"code": "1+1"})).await;
                            let mut core = peers.next().await;
                            let run = core.open().await;
                            put.lock().unwrap().push(run.to_string());
                            core.result(rejected()).await;
                            let r = w.recv().await;
                            put.lock().unwrap().push(r.to_string());
                            assert_eq!(peers.starts(), 4, "{label}: one core for each run");
                            assert_eq!(
                                probe.calls().len(),
                                0,
                                "{label}: nothing reached the recipient"
                            );
                            put.lock().unwrap().extend(w.transcript());
                            return;
                        }
                        // The permitted run: exactly the permitted destination and argument reach the recipient.
                        w.start_call("run_code", json!({"code": "1+1"})).await;
                        let mut core = peers.next().await;
                        let run = core.open().await;
                        put.lock().unwrap().push(run.to_string());
                        core.started().await;
                        let ok = core
                            .call(0, "synth", "echo", json!({"message": SHOWN}))
                            .await;
                        put.lock().unwrap().push(ok.to_string());
                        assert_eq!(ok["status"], "response_received", "{label}");
                        assert!(
                            ok["result"]["structuredContent"] == json!({"message": SHOWN}),
                            "{label}: the permitted destination's answer"
                        );
                        let mut ledger = vec![call_entry(0, "response_received")];
                        let denied = json!({"status": "not_dispatched",
                            "error": gw_body("AuthorizationDenied")});
                        let rows = vec![("fail", json!({"message": WITHHELD}))];
                        for (i, (tool, args)) in rows.into_iter().enumerate() {
                            let id = i as u64 + 1;
                            let outcome = core.call(id, "synth", tool, args).await;
                            assert!(
                                outcome == denied,
                                "{label}: a forbidden destination or value"
                            );
                            put.lock().unwrap().push(outcome.to_string());
                            ledger.push(call_entry(id, "not_dispatched"));
                        }
                        // The permitted marker travels back through the Host's run result: the fake core's own result
                        // carries it as the run's value and content.
                        core.result(completed(
                            json!(SHOWN),
                            json!([{"type": "text", "text": SHOWN}]),
                            Value::Array(ledger),
                        ))
                        .await;
                        let r = w.recv().await;
                        assert!(r["result"].get("isError").is_none(), "{label}");
                        put.lock().unwrap().push(r.to_string());
                        assert!(
                            r.to_string().contains(SHOWN),
                            "{label}: the permitted marker reached the Host's run answer"
                        );
                        let calls = probe.calls();
                        assert!(
                            calls.len() == 1
                                && calls[0]["params"]["arguments"] == json!({"message": SHOWN}),
                            "{label}: exactly the permitted call reached the recipient"
                        );
                        assert_eq!(peers.starts(), 4, "{label}");
                        assert!(
                            !carries(&serde_json::to_string(&calls).unwrap(), &PRIVATE),
                            "{label}: nothing withheld reached the recipient"
                        );
                        // Every raw line the Host received: the handshake, the tool list, each answer.
                        put.lock().unwrap().extend(w.transcript());
                    },
                )
                .await;
                assert_eq!(end, SessionEnd::Eof, "{label}");
                for text in texts.lock().unwrap().iter() {
                    assert!(
                        !carries(text, &PRIVATE),
                        "{label}: a Host or core visible text carries a withheld or policy word"
                    );
                }
                // The G session's own record, through the production writer and reader.
                pid += 1;
                let path = write_at(&t.0.root, &record, SystemTime::now(), pid)
                    .expect("a valid G record is written");
                assert!(
                    read_record(&path).is_some(),
                    "{label}: the G record is valid"
                );
                let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                assert!(
                    !carries(&text, &PRIVATE) && !text.contains(SHOWN),
                    "{label}: the G record carries no payload, policy or target word"
                );
                assert_eq!(record.mode, Mode::G, "{label}");
            }
        }
        // The actual executable's doctor line over the isolated root that now holds this setup's G records.
        let doctor = t.doctor_json();
        let line = doctor.to_string();
        assert!(
            !carries(&line, &PRIVATE) && !line.contains(SHOWN),
            "wide={wide} granted={granted}: the doctor line carries no payload, policy or target word"
        );
        assert_eq!(
            doctor["invalid_records"], 0,
            "wide={wide} granted={granted}: no invalid record"
        );
    }
}

// ---------------------------------------------------------------- the in-process Gateway harness

mod gateway {
    //! The production session assembly (server::run with its exact guard and decisions) between a scripted
    //! Host and in-memory synth and core peers. Each peer records what reached it, independently of the
    //! Gateway's own counters. Nothing here starts a process, and no real core exists. Every read and write
    //! has a deadline, every line, frame, trace and queue a cap, and a failed bound ends the test with a fixed
    //! label, never with application data.

    use std::future::Future;
    use std::io;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use codemode_gateway::broker::Registration;
    use codemode_gateway::downstream::{Launch, OpenPipes, Pipes};
    use codemode_gateway::guard::SessionEnd;
    use codemode_gateway::job::FakeJob;
    use codemode_gateway::record::{Code, Record};
    use codemode_gateway::result::{ORIGIN_KEY, message};
    use codemode_gateway::run::{Core, CoreLaunch, MAX_FRAME};
    use codemode_gateway::server;
    use codemode_gateway::settings::{Host, Profile};
    use codemode_gateway::start::{HintResult, expected_client_name};
    use serde_json::{Value, json};
    use tokio::io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader, DuplexStream, ReadBuf, duplex, split,
    };
    use tokio::sync::{Notify, mpsc, oneshot};
    use tokio::time::timeout;

    pub const MIB: usize = 1024 * 1024;
    pub const RUN_ID: &str = "0123456789abcdef0123456789abcdef";
    pub const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
    pub const META_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
    pub const META_INFO: &str = "io.modelcontextprotocol/clientInfo";

    /// One write, or one Host line, must finish within this (virtual time under start_paused).
    const WAIT: Duration = Duration::from_secs(15);
    /// One relay frame, or the next core start, must arrive within this.
    const LONG: Duration = Duration::from_secs(60);
    /// A scripted synth that hears nothing for this long ends.
    const IDLE: Duration = Duration::from_secs(120);
    /// The whole session, script included.
    const SESSION: Duration = Duration::from_secs(300);
    /// One Host or synth line, and the lines a scripted synth keeps.
    const LINE_CAP: usize = MIB;
    const TRACE_CAP: usize = 256;
    /// Cores that may be started and not yet taken by the script.
    const PEERS: usize = 8;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Rev {
        Legacy,
        Modern,
    }

    /// One newline-terminated line of at most LINE_CAP bytes. Bytes of an unfinished line stay in buf, so a read
    /// cut off by a deadline loses nothing. None at a clean end of the stream.
    async fn read_line<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        buf: &mut Vec<u8>,
    ) -> Result<Option<Vec<u8>>, &'static str> {
        loop {
            let room = (LINE_CAP + 1).saturating_sub(buf.len()) as u64;
            let n = (&mut *reader)
                .take(room)
                .read_until(b'\n', buf)
                .await
                .map_err(|_| "stream read failed")?;
            if buf.last() == Some(&b'\n') {
                buf.pop();
                return Ok(Some(std::mem::take(buf)));
            }
            if buf.len() > LINE_CAP {
                return Err("line over the harness cap");
            }
            if n == 0 {
                return if buf.is_empty() {
                    Ok(None)
                } else {
                    Err("stream ended inside a line")
                };
            }
        }
    }

    // ------------------------------------------------------------- the scripted synth

    /// What the scripted synth received, kept apart from the Gateway's own counters.
    #[derive(Default)]
    pub struct Seen {
        starts: AtomicU32,
        broken: AtomicBool,
        lines: Mutex<Vec<Value>>,
        gate: tokio::sync::Notify,
        partial_end: AtomicBool,
    }

    impl Seen {
        fn lines(&self) -> Vec<Value> {
            assert!(
                !self.broken.load(Ordering::SeqCst),
                "the scripted synth hit a harness bound"
            );
            self.lines.lock().unwrap().clone()
        }

        pub fn starts(&self) -> u32 {
            self.starts.load(Ordering::SeqCst)
        }

        /// Lets a recipient stalled by [`After::StallAfterCollection`] read on.
        pub fn open_gate(&self) {
            self.gate.notify_one();
        }

        /// The stalled recipient's input ended inside a line: a prefix and then end of input.
        pub fn ended_inside_a_line(&self) -> bool {
            self.partial_end.load(Ordering::SeqCst)
        }

        pub fn total(&self) -> usize {
            self.lines().len()
        }

        /// The negotiation messages that reached the recipient.
        pub fn handshake(&self) -> usize {
            self.lines()
                .iter()
                .filter(|m| {
                    matches!(
                        m["method"].as_str(),
                        Some("server/discover" | "initialize" | "notifications/initialized")
                    )
                })
                .count()
        }

        /// The tools/list requests that reached the recipient.
        pub fn lists(&self) -> usize {
            self.lines()
                .iter()
                .filter(|m| m["method"] == "tools/list")
                .count()
        }

        pub fn calls(&self) -> Vec<Value> {
            self.lines()
                .into_iter()
                .filter(|m| m["method"] == "tools/call")
                .collect()
        }

        /// The cancellations that reached the recipient.
        pub fn cancels(&self) -> usize {
            self.lines()
                .iter()
                .filter(|m| m["method"] == "notifications/cancelled")
                .count()
        }
    }

    /// Three tools with the reviewed synth schemas; only echo and slow can ever be granted here.
    fn catalog() -> Value {
        json!([
            {"name": "echo", "description": "Returns the arguments as JSON text and as structuredContent.",
             "inputSchema": {"type": "object"}},
            {"name": "fail", "description": "Returns a tool error.",
             "inputSchema": {"type": "object", "additionalProperties": false}},
            {"name": "slow", "description": "Answers after 7 seconds.",
             "inputSchema": {"type": "object", "additionalProperties": false}}
        ])
    }

    /// What the scripted recipient adds to the same write as one answer, or after one message. The lines arrive
    /// together, so the guard sees them back to back whatever the Host's tasks do in between.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum After {
        Nothing,
        /// A tools/list_changed notification right behind every tools/call answer.
        ListChangedAfterCall,
        /// A fixed inert notification of nearly the whole receive credit ahead of every tools/call answer, then,
        /// after a short virtual gap, the answer and a 64 KiB notification that pushes the request past its cap,
        /// written together. Not the original small reply followed by a 1 MiB tail (see the private R2 controls).
        OverReceiveAfterCall,
        /// A tools/list_changed notification right after the initialized notification, before any work.
        ListChangedAfterInitialized,
        /// A request from the recipient (which closes the connection) right behind every tools/list answer.
        ClosureAfterList,
        /// After the negotiation and its answer to the collection step's tools/list (server-scale S5) the recipient
        /// stops reading until the test opens its gate, and its pipe holds only 2 KiB, so a larger line is handed off
        /// as a prefix and then blocks. If the input ends inside a line
        /// that is recorded and is no harness failure.
        StallAfterCollection,
        /// The first list page names a next page and lists only `fail` (never granted here), so `echo` would be on
        /// the next page only; the request for it is never answered. Instead the recipient sends a request of its
        /// own, which closes the connection.
        SecondPageLost,
        /// Every tools/call is answered with a complete result that carries the reserved origin key: the Gateway
        /// classifies it ProtocolError (keeping its received state) before any Host or relay writer sees it, with the
        /// connection still usable.
        OriginReply,
        /// Every tools/list is answered with a JSON-RPC error: the discovery fails as a DownstreamError, with the
        /// connection still usable.
        ListRpcError,
        /// Every tools/list takes two pages, `echo` on the second.
        TwoPages,
    }

    /// A 2025-11-25 peer over in-memory pipes. It refuses server/discover, answers initialize, lists the three
    /// tools and answers every call at once. It ends at EOF, at a bound or after IDLE without a line.
    pub fn synth(seen: Arc<Seen>) -> Launch {
        synth_after(seen, After::Nothing)
    }

    /// The downstream peer's own revision, apart from the Host's: the peer either refuses server/discover and speaks
    /// 2025-11-25, or answers it and speaks 2026-07-28 (no initialize; complete results with their cache fields).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Down {
        V2025,
        V2026,
    }

    /// The same peer with one scripted addition (see [`After`]).
    pub fn synth_after(seen: Arc<Seen>, after: After) -> Launch {
        synth_peer(seen, after, Down::V2025)
    }

    /// As [`synth_after`] with the peer's revision chosen: the supported downstream revisions are the two of `Down`,
    /// whichever revision the Host session speaks.
    pub fn synth_peer(seen: Arc<Seen>, after: After, down: Down) -> Launch {
        synth_peer_with(seen, after, down, None)
    }

    /// The same peer with no scripted addition of its own, whose every extra line (an event written on the test's
    /// word, alone) and end of output come from `ctl`, with the passive observations of `ctl` on its pipes.
    pub fn synth_ctl(seen: Arc<Seen>, down: Down, ctl: Arc<SynthCtl>) -> Launch {
        synth_ctl_after(seen, After::Nothing, down, ctl)
    }

    /// [`synth_ctl`] with one scripted behavior of the peer itself (a lost second page makes a discovery fail
    /// before anything is held; no other scripted line is combined with the test's events here).
    pub fn synth_ctl_after(
        seen: Arc<Seen>,
        after: After,
        down: Down,
        ctl: Arc<SynthCtl>,
    ) -> Launch {
        synth_peer_with(seen, after, down, Some(ctl))
    }

    fn synth_peer_with(
        seen: Arc<Seen>,
        after: After,
        down: Down,
        ctl: Option<Arc<SynthCtl>>,
    ) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            seen.starts.fetch_add(1, Ordering::SeqCst);
            let stall = after == After::StallAfterCollection;
            let (ours, theirs) = duplex(if stall { 2048 } else { 4 * MIB });
            let seen = seen.clone();
            let task_ctl = ctl.clone();
            tokio::spawn(async move {
                let ctl = task_ctl;
                let (r, mut w) = split(theirs);
                let mut reader = BufReader::new(r);
                let mut buf = Vec::new();
                let mut inject = ctl.as_ref().and_then(|c| c.rx.lock().unwrap().take());
                let broke = || seen.broken.store(true, Ordering::SeqCst);
                let mut stalled = false;
                loop {
                    if std::mem::take(&mut stalled)
                        && timeout(IDLE, seen.gate.notified()).await.is_err()
                    {
                        return;
                    }
                    // An extra line or the end of output is written only when the test says so, between two
                    // messages of the guard; read_line keeps an unfinished line in buf, so a read cut short by this
                    // branch loses nothing.
                    let line = tokio::select! {
                        biased;
                        cmd = next_cmd(&mut inject) => {
                            match (cmd, &ctl) {
                                (Some(Cmd::Line(bytes)), Some(c)) => {
                                    let total = c.written.fetch_add(bytes.len() as u64, Ordering::SeqCst)
                                        + bytes.len() as u64;
                                    let written = timeout(WAIT, w.write_all(&bytes)).await;
                                    if !matches!(written, Ok(Ok(()))) {
                                        return;
                                    }
                                    c.marks.lock().unwrap().push(total);
                                }
                                (Some(Cmd::Eof), _) => {
                                    let _ = w.shutdown().await;
                                }
                                _ => inject = None,
                            }
                            continue;
                        }
                        line = timeout(IDLE, read_line(&mut reader, &mut buf)) => line,
                    };
                    let raw = match line {
                        Ok(Ok(Some(raw))) => raw,
                        Ok(Err(why)) if stall && why == "stream ended inside a line" => {
                            seen.partial_end.store(true, Ordering::SeqCst);
                            return;
                        }
                        Ok(Err(_)) => return broke(),
                        _ => return,
                    };
                    let Ok(m) = serde_json::from_slice::<Value>(&raw) else {
                        return broke();
                    };
                    {
                        let mut lines = seen.lines.lock().unwrap();
                        if lines.len() >= TRACE_CAP {
                            drop(lines);
                            return broke();
                        }
                        lines.push(m.clone());
                    }
                    stalled = stall && m["method"] == "tools/list";
                    let id = m["id"].clone();
                    let modern = down == Down::V2026;
                    let result = |mut v: Value| {
                        if modern {
                            v["resultType"] = json!("complete");
                            if m["method"] == "tools/list" {
                                v["ttlMs"] = json!(0);
                                v["cacheScope"] = json!("private");
                            }
                        }
                        json!({"jsonrpc": "2.0", "id": id, "result": v})
                    };
                    let out = match m["method"].as_str() {
                        Some("server/discover") if modern => {
                            Some(json!({"jsonrpc": "2.0", "id": id,
                            "result": {"resultType": "complete",
                                "supportedVersions": ["2026-07-28", "2025-11-25"],
                                "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
                                "_meta": {"io.modelcontextprotocol/serverInfo":
                                    {"name": "scripted", "version": "1"}}}}))
                        }
                        Some("server/discover") => Some(json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "Method not found"}})),
                        Some("initialize") => Some(result(json!({
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "scripted", "version": "1"}}))),
                        Some("tools/list") => match (after, m["params"]["cursor"].as_str()) {
                            (After::ListRpcError, _) => Some(json!({"jsonrpc": "2.0", "id": id,
                                "error": {"code": -32603, "message": "synthetic downstream failure"}})),
                            (After::SecondPageLost | After::TwoPages, None) => Some(result(
                                json!({"tools": [catalog()[1].clone()], "nextCursor": "2"}),
                            )),
                            (After::SecondPageLost, Some(_)) => None,
                            (After::TwoPages, Some(_)) => {
                                Some(result(json!({"tools": [catalog()[0].clone()]})))
                            }
                            _ => Some(result(json!({"tools": catalog()}))),
                        },
                        Some("tools/call") => {
                            let reply = match (after, m["params"]["name"].as_str()) {
                                (After::OriginReply, _) => {
                                    let meta = json!({ORIGIN_KEY: "gateway"});
                                    json!({"content": [{"type": "text", "text": "ok"}], "_meta": meta})
                                }
                                (_, Some("echo")) => {
                                    json!({"content": [{"type": "text", "text": "echo"}],
                                    "structuredContent": m["params"]["arguments"]})
                                }
                                _ => json!({"content": [{"type": "text", "text": "ok"}]}),
                            };
                            Some(result(reply))
                        }
                        _ => None,
                    };
                    let tail = match (after, m["method"].as_str()) {
                        (After::ListChangedAfterCall, Some("tools/call"))
                        | (After::ListChangedAfterInitialized, Some("notifications/initialized")) => {
                            Some(
                                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
                            )
                        }
                        // The trip is small: a fixed inert line (the lead, below) already spent most of the credit.
                        (After::OverReceiveAfterCall, Some("tools/call")) => Some(json!({
                            "jsonrpc": "2.0", "method": "notifications/message",
                            "params": {"pad": "p".repeat(64 * 1024)}})),
                        (After::ClosureAfterList, Some("tools/list")) => {
                            Some(json!({"jsonrpc": "2.0", "id": 9999, "method": "ping"}))
                        }
                        (After::SecondPageLost, Some("tools/list"))
                            if m["params"]["cursor"].is_string() =>
                        {
                            Some(json!({"jsonrpc": "2.0", "id": 9999, "method": "ping"}))
                        }
                        _ => None,
                    };
                    // Most of the receive credit is spent by one fixed bounded inert notification ahead of the answer. The
                    // virtual gap below lets the guard's reader take it and wait for input; the answer and the 64 KiB trip
                    // are then written together. They are not one 8 KiB read buffer: the trip takes several fills, so
                    // that the guard records both before the SDK runs is a scheduling assumption of this fixed
                    // paused current-thread fixture (not a portable barrier), and this public peer has no SDK hold. The
                    // private causal controls with a held SDK delivery are run::tests::controls_r2_f3_*.
                    if after == After::OverReceiveAfterCall && m["method"] == "tools/call" {
                        let lead = json!({"jsonrpc": "2.0", "method": "notifications/message",
                            "params": {"pad": "p".repeat(MIB - 32 * 1024)}});
                        let lead = format!("{lead}\n");
                        if let Some(c) = &ctl {
                            c.written.fetch_add(lead.len() as u64, Ordering::SeqCst);
                        }
                        let written = timeout(WAIT, w.write_all(lead.as_bytes())).await;
                        if !matches!(written, Ok(Ok(()))) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    let mut text = out.map(|o| format!("{o}\n")).unwrap_or_default();
                    if let Some(tail) = tail {
                        text.push_str(&format!("{tail}\n"));
                    }
                    if text.is_empty() {
                        continue;
                    }
                    if let Some(c) = &ctl {
                        c.written.fetch_add(text.len() as u64, Ordering::SeqCst);
                    }
                    let written = timeout(WAIT, w.write_all(text.as_bytes())).await;
                    if !matches!(written, Ok(Ok(()))) {
                        return;
                    }
                }
            });
            let (r, w) = split(ours);
            let pipes: Pipes = match &ctl {
                Some(c) => (
                    Box::new(Probe {
                        inner: r,
                        ctl: c.probe.clone(),
                    }),
                    Box::new(WatchWrite {
                        inner: w,
                        ctl: c.clone(),
                    }),
                ),
                None => (Box::new(r), Box::new(w)),
            };
            Ok::<Pipes, io::Error>(pipes)
        }))
    }

    // ------------------------------------------------------------- passive controls (RR2-F7)
    //
    // Everything below only observes or holds. A hold never decides: the Gateway's own writer, guard and ownership
    // checks run unchanged against these adapters, and every wait in a test ends on a positive observation (never on
    // elapsed time, enqueue order or an assumed schedule). Nothing here starts a process.

    /// Where the one target frame of a Host adapter or relay adapter is held.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Phase {
        /// The first nonempty write poll answers pending: zero bytes handed off.
        Zero,
        /// One byte is handed off, then every poll is pending (a prefix, before any delimiter).
        First,
        /// Everything but the last byte (the delimiter, for a Host line) is handed off, then pending.
        AllButLast,
        /// Every byte is handed off and the flush stays pending.
        Full,
    }

    #[derive(Default)]
    struct OutState {
        armed: Option<Phase>,
        target: Option<Phase>,
        /// The target line exactly as it was first offered (with its delimiter): the prepared reply.
        frame: Vec<u8>,
        /// The target's id, which names it even when a classified replacement is offered in its place.
        id: Option<Value>,
        /// The target as last offered whole (a replacement chosen by a later poll shows here).
        offered: Vec<u8>,
        handed: usize,
        /// The bytes of the target actually handed off, in order.
        taken: Vec<u8>,
        /// Write and flush polls of the target that answered pending.
        pending: u32,
        flush_pending: u32,
        released: bool,
        dropped: bool,
        write_waker: Option<Waker>,
        flush_waker: Option<Waker>,
    }

    /// The test's handle on the Host output adapter of one session.
    #[derive(Clone, Default)]
    pub struct OutCtl(Arc<Mutex<OutState>>);

    impl OutCtl {
        fn with<R>(&self, f: impl FnOnce(&mut OutState) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }

        /// The next nonempty line offered to the adapter is the target; it is held as `phase` says until released.
        pub fn arm(&self, phase: Phase) {
            self.with(|s| {
                *s = OutState {
                    armed: Some(phase),
                    dropped: s.dropped,
                    ..OutState::default()
                };
            });
        }

        /// Lets the target and everything after it through, and wakes the writer.
        pub fn release(&self) {
            let (write, flush) = self.with(|s| {
                s.released = true;
                (s.write_waker.take(), s.flush_waker.take())
            });
            write.into_iter().chain(flush).for_each(Waker::wake);
        }

        /// Wakes the parked writer for one more poll of the same frame, releasing nothing.
        pub fn poke(&self) {
            let (write, flush) = self.with(|s| (s.write_waker.take(), s.flush_waker.take()));
            write.into_iter().chain(flush).for_each(Waker::wake);
        }

        /// Polls of the target that answered pending, write and flush.
        pub fn polls(&self) -> u32 {
            self.with(|s| s.pending + s.flush_pending)
        }

        /// The target is held exactly as its phase says, observed at the adapter: pending at zero bytes, pending
        /// after the accepted prefix, or every byte accepted with the flush pending.
        pub fn held(&self) -> bool {
            self.with(|s| {
                let Some(phase) = s.target else { return false };
                let len = s.frame.len();
                match phase {
                    Phase::Zero => s.handed == 0 && s.pending >= 1,
                    Phase::First => s.handed == 1 && s.pending >= 1,
                    Phase::AllButLast => len > 1 && s.handed == len - 1 && s.pending >= 1,
                    Phase::Full => s.handed == len && s.flush_pending >= 1,
                }
            })
        }

        /// The Gateway's writer dropped the adapter: its end, observed.
        pub fn dropped(&self) -> bool {
            self.with(|s| s.dropped)
        }

        pub fn taken(&self) -> Vec<u8> {
            self.with(|s| s.taken.clone())
        }

        pub fn frame(&self) -> Vec<u8> {
            self.with(|s| s.frame.clone())
        }

        pub fn offered(&self) -> Vec<u8> {
            self.with(|s| s.offered.clone())
        }
    }

    /// The id of one whole Host line (with or without its delimiter).
    fn line_id(buf: &[u8]) -> Option<Value> {
        let body = buf.strip_suffix(b"\n").unwrap_or(buf);
        let v: Value = serde_json::from_slice(body).ok()?;
        v.get("id").cloned()
    }

    /// The Gateway's Host output: the target frame is held as the plan says; every other frame, and the target after
    /// its release, passes to the Host's stream unchanged.
    pub struct HostOut {
        inner: DuplexStream,
        ctl: OutCtl,
    }

    impl AsyncWrite for HostOut {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            if buf.is_empty() {
                return Pin::new(&mut this.inner).poll_write(cx, buf);
            }
            let mut s = this.ctl.0.lock().unwrap();
            if s.target.is_none()
                && let Some(phase) = s.armed.take()
            {
                s.target = Some(phase);
                s.frame = buf.to_vec();
                s.id = line_id(buf);
            }
            // A poll of the target is a poll with the target's id before any byte is out (a classified replacement
            // keeps the id), and the rest of the same line after a prefix.
            let same = s.target.is_some()
                && if s.handed > 0 {
                    s.frame.get(s.handed..) == Some(buf)
                } else {
                    s.id.is_some() && line_id(buf) == s.id
                };
            if same && s.handed == 0 {
                s.offered = buf.to_vec();
            }
            if !same || s.released {
                drop(s);
                return Pin::new(&mut this.inner).poll_write(cx, buf);
            }
            let len = s.frame.len();
            let limit = match s.target {
                Some(Phase::Zero) | None => 0,
                Some(Phase::First) => 1.min(len),
                Some(Phase::AllButLast) => len.saturating_sub(1),
                Some(Phase::Full) => len,
            };
            if s.handed >= limit {
                s.pending += 1;
                s.write_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let take = (limit - s.handed).min(buf.len());
            match Pin::new(&mut this.inner).poll_write(cx, &buf[..take]) {
                Poll::Ready(Ok(n)) => {
                    s.taken.extend_from_slice(&buf[..n]);
                    s.handed += n;
                    Poll::Ready(Ok(n))
                }
                other => other,
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            {
                let mut s = this.ctl.0.lock().unwrap();
                if s.target == Some(Phase::Full)
                    && !s.released
                    && !s.frame.is_empty()
                    && s.handed == s.frame.len()
                {
                    s.flush_pending += 1;
                    s.flush_waker = Some(cx.waker().clone());
                    return Poll::Pending;
                }
            }
            Pin::new(&mut this.inner).poll_flush(cx)
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
        }
    }

    impl Drop for HostOut {
        fn drop(&mut self) {
            if let Ok(mut s) = self.ctl.0.lock() {
                s.dropped = true;
            }
        }
    }

    /// What the guard has read from a stream, and when it last asked for more. The guard reads through a
    /// BufReader, which asks the stream again only when its buffer is empty, and the guard handles each complete line
    /// before it asks again: a request for more input made after every byte up to a mark was read is therefore the
    /// guard's own acceptance of the line that ends at that mark.
    #[derive(Default)]
    pub struct ProbeCtl {
        read: AtomicU64,
        asked: AtomicU64,
    }

    impl ProbeCtl {
        /// The guard asked for input after it had read every byte up to `mark`.
        pub fn consumed(&self, mark: u64) -> bool {
            self.asked.load(Ordering::SeqCst) >= mark
        }
    }

    /// A reader that records the guard's requests for input and passes every byte through unchanged.
    pub struct Probe<R> {
        inner: R,
        ctl: Arc<ProbeCtl>,
    }

    impl<R: AsyncRead + Unpin> AsyncRead for Probe<R> {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            let read = this.ctl.read.load(Ordering::SeqCst);
            this.ctl.asked.fetch_max(read, Ordering::SeqCst);
            let before = buf.filled().len();
            let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
            if let Poll::Ready(Ok(())) = &polled {
                let n = (buf.filled().len() - before) as u64;
                this.ctl.read.fetch_add(n, Ordering::SeqCst);
            }
            polled
        }
    }

    /// The guard's stdin adapter for the scripted synth: its drop is observed. The outbound task ends, and drops
    /// it, when the closed latch is set (or the guard shuts down), so the drop after a scripted end of output is the
    /// guard's own closure, observed.
    struct WatchWrite<W> {
        inner: W,
        ctl: Arc<SynthCtl>,
    }

    impl<W: AsyncWrite + Unpin> AsyncWrite for WatchWrite<W> {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.get_mut().inner).poll_flush(cx)
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
        }
    }

    impl<W> Drop for WatchWrite<W> {
        fn drop(&mut self) {
            self.ctl.out_dropped.store(true, Ordering::SeqCst);
        }
    }

    enum Cmd {
        Line(Vec<u8>),
        Eof,
    }

    async fn next_cmd(rx: &mut Option<mpsc::UnboundedReceiver<Cmd>>) -> Option<Cmd> {
        match rx {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }

    /// The test's word to the scripted synth, and its passive observations of the guard on that connection.
    pub struct SynthCtl {
        tx: mpsc::UnboundedSender<Cmd>,
        rx: Mutex<Option<mpsc::UnboundedReceiver<Cmd>>>,
        probe: Arc<ProbeCtl>,
        /// Every byte the peer wrote toward the guard since this connection began (negotiation answers, tools/call and
        /// tools/list answers, scripted tails and the lines written on the test's word; delimiters included), counted
        /// once, before it is written: nothing is added to it from any other counter.
        written: AtomicU64,
        /// For each event, in order, the total written once it was: the mark the guard must have read through.
        marks: Mutex<Vec<u64>>,
        events: AtomicU32,
        out_dropped: AtomicBool,
    }

    impl SynthCtl {
        pub fn new() -> Arc<Self> {
            let (tx, rx) = mpsc::unbounded_channel();
            Arc::new(Self {
                tx,
                rx: Mutex::new(Some(rx)),
                probe: Arc::default(),
                written: AtomicU64::new(0),
                marks: Mutex::default(),
                events: AtomicU32::new(0),
                out_dropped: AtomicBool::new(false),
            })
        }

        /// One line written by the peer alone, after the test says so; returns its number for [`Self::accepted`].
        pub fn event(&self, v: &Value) -> usize {
            let n = self.events.fetch_add(1, Ordering::SeqCst) as usize;
            let _ = self.tx.send(Cmd::Line(format!("{v}\n").into_bytes()));
            n
        }

        /// The peer's output ends (an end of file for the guard).
        pub fn eof(&self) {
            let _ = self.tx.send(Cmd::Eof);
        }

        /// What a scope that was active from this connection's first startup request through every answer and event so
        /// far was charged, by the peer's own count of every byte it sent (negotiation answers included): the active
        /// scope of a cold run owns the startup requests, so their answers are part of its receive bytes. Meaningful
        /// only for a connection whose first request belongs to that scope; read it after the guard accepted the last
        /// event of interest, so everything counted was read.
        pub fn sent_bytes(&self) -> u64 {
            self.written.load(Ordering::SeqCst)
        }

        /// The guard read event `n` whole and asked for more input: it accepted and handled the line.
        pub fn accepted(&self, n: usize) -> bool {
            self.marks
                .lock()
                .unwrap()
                .get(n)
                .is_some_and(|mark| self.probe.consumed(*mark))
        }

        /// The guard dropped its stdin adapter for the peer: its outbound task ended, which it does only after the
        /// closed latch (the latch marks every scope's lost binding in the same step, with no await between).
        pub fn closed(&self) -> bool {
            self.out_dropped.load(Ordering::SeqCst)
        }
    }

    // ------------------------------------------------------------- the scripted core

    /// The core's ends of one relay. The process "exits" when this peer is dropped, after its result,
    /// or when the Gateway terminates it.
    pub struct Peer {
        /// The pairs of the `open` frame.
        pub announced: Value,
        from_gateway: DuplexStream,
        to_gateway: DuplexStream,
        exit: Option<oneshot::Sender<bool>>,
        /// Reports the release of the Gateway's reader adapter over this core's stdout: its drop, the last step of
        /// the reader's settlement.
        settled: Option<oneshot::Receiver<()>>,
    }

    /// The core's stdout as the Gateway reads it: reads pass through unchanged, and the adapter's drop is reported,
    /// so a test observes the release instead of assuming it.
    struct Watched {
        inner: DuplexStream,
        gone: Option<oneshot::Sender<()>>,
    }

    impl AsyncRead for Watched {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            if let Some(gone) = self.gone.take() {
                let _ = gone.send(());
            }
        }
    }

    /// The cores the Gateway started and the script has not taken yet, and how many starts there were.
    pub struct Cores {
        rx: mpsc::Receiver<Peer>,
        starts: Arc<AtomicU32>,
    }

    /// A start beyond PEERS untaken cores is refused, so a regressed Gateway cannot pile up peers.
    pub fn fake_cores() -> (CoreLaunch, Cores) {
        let (tx, rx) = mpsc::channel(PEERS);
        let starts = Arc::new(AtomicU32::new(0));
        let counted = starts.clone();
        let launch = CoreLaunch::Pipes(Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let (gateway_in, from_gateway) = duplex(4 * MIB);
            let (to_gateway, gateway_out) = duplex(4 * MIB);
            let (exit, exited) = oneshot::channel();
            let (gone, settled) = oneshot::channel();
            tx.try_send(Peer {
                announced: Value::Null,
                from_gateway,
                to_gateway,
                exit: Some(exit),
                settled: Some(settled),
            })
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
            let kill = Arc::new(Notify::new());
            let killed = kill.clone();
            Ok(Core {
                output: Box::new(Watched {
                    inner: gateway_out,
                    gone: Some(gone),
                }),
                input: Box::new(gateway_in),
                terminate: Box::new(move || kill.notify_one()),
                // The peer gone is the process's exit.
                exit: Box::pin(async move {
                    tokio::select! {
                        seen = exited => seen.unwrap_or(true),
                        () = killed.notified() => true,
                    }
                }),
            })
        }));
        (launch, Cores { rx, starts })
    }

    impl Cores {
        pub async fn next(&mut self) -> Peer {
            timeout(LONG, self.rx.recv())
                .await
                .expect("a core start within the bound")
                .expect("an open core queue")
        }

        pub fn starts(&self) -> u32 {
            self.starts.load(Ordering::SeqCst)
        }
    }

    impl Peer {
        async fn raw(&mut self, body: &[u8]) {
            assert!(body.len() <= MAX_FRAME, "relay frame over the harness cap");
            let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(body);
            timeout(WAIT, self.to_gateway.write_all(&bytes))
                .await
                .expect("a relay write within the bound")
                .expect("an open relay input");
        }

        pub async fn send(&mut self, v: &Value) {
            self.raw(&serde_json::to_vec(v).unwrap()).await;
        }

        /// The Gateway's next frame; None at the end of its output. The length is checked before any allocation
        /// and the header and the body share one deadline.
        pub async fn recv(&mut self) -> Option<Value> {
            let frame = timeout(LONG, async {
                let mut header = [0u8; 4];
                self.from_gateway.read_exact(&mut header).await.ok()?;
                let len = u32::from_be_bytes(header) as usize;
                assert!(len <= MAX_FRAME, "relay frame over the harness cap");
                let mut body = vec![0; len];
                self.from_gateway.read_exact(&mut body).await.ok()?;
                Some(body)
            })
            .await
            .expect("a Gateway frame or EOF within the bound")?;
            Some(serde_json::from_slice(&frame).expect("one JSON relay frame"))
        }

        /// hello, `open`, ready, then the Gateway's first run frame.
        pub async fn open(&mut self) -> Value {
            self.send(&json!({"type": "hello", "relay_version": 3, "ipc_version": 2}))
                .await;
            let open = self.recv().await.expect("an open frame");
            assert!(open["type"] == "open", "the first frame is the open frame");
            self.announced = open["announced"].clone();
            self.send(&json!({"type": "ready"})).await;
            let run = self.recv().await.expect("a run frame");
            assert!(run["type"] == "run", "the second frame is the run frame");
            run
        }

        pub async fn started(&mut self) {
            self.send(&json!({"type": "started", "run": 0})).await;
        }

        pub async fn call(&mut self, call_id: u64, server: &str, tool: &str, args: Value) -> Value {
            self.send(
                &json!({"type": "tool_call", "run": 0, "call_id": call_id, "server_id": server,
                "tool_id": tool, "arguments": args}),
            )
            .await;
            let r = self.recv().await.expect("a tool_result frame");
            assert!(
                r["type"] == "tool_result" && r["call_id"] == json!(call_id),
                "the answer is this call's tool_result"
            );
            r["outcome"].clone()
        }

        /// The result frame, after which the core ends and exits: each run of these rows has a core of its own.
        pub async fn result(&mut self, execution: Value) {
            self.result_held(execution).await;
            self.send(&json!({"type": "closing", "reason": "age"}))
                .await;
            self.send(&json!({"type": "ended", "cleanup": "verified", "error": null}))
                .await;
            self.exit();
        }

        /// The result frame alone: the process has not exited, so the Gateway's own observation of the result can be
        /// told apart from the confirmed exit that follows [`Self::exit`].
        pub async fn result_held(&mut self, execution: Value) {
            self.send(&json!({"type": "result", "run": 0, "execution": execution}))
                .await;
        }

        /// The process exits.
        pub fn exit(&mut self) {
            drop(self.exit.take());
        }

        /// The modeled process exit closes its stdout (an exited core has no writer left), and the Gateway's reader is
        /// then observed, by the adapter's own drop within a bound, to have let go of it. A held-open stdout stays a
        /// negative control; every positive that follows a run with another start waits for this first.
        pub async fn exited(&mut self) {
            self.to_gateway = duplex(1).0;
            let settled = self
                .settled
                .take()
                .expect("the release signal is taken once");
            timeout(LONG, settled)
                .await
                .expect("the reader released the core's stdout within the bound")
                .expect("the adapter's drop was reported");
        }
    }

    pub fn execution(
        status: &str,
        output: Value,
        error: Value,
        cleanup: &str,
        calls: Value,
    ) -> Value {
        json!({"run_id": RUN_ID, "status": status, "output": output, "error": error,
            "cleanup": cleanup, "calls": calls})
    }

    pub fn completed(value: Value, content: Value, calls: Value) -> Value {
        execution(
            "completed",
            json!({"value": value, "content": content}),
            Value::Null,
            "deferred",
            calls,
        )
    }

    pub fn call_entry(call_id: u64, state: &str) -> Value {
        json!({"call_id": call_id, "state": state, "rpc_error_code": null, "error": null})
    }

    pub fn gw_body(code: &str) -> Value {
        json!({"code": code, "stage": "Running", "message": message(Code::from_name(code).unwrap())})
    }

    /// One run whose core makes the reserved discovery calls in order (short-tool-text S11): each call's result,
    /// shaped as a response so the Host's readers apply.
    pub async fn discover(w: &mut Wire, cores: &mut Cores, calls: &[(&str, Value)]) -> Vec<Value> {
        let id = w.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        let (mut results, mut entries) = (Vec::new(), Vec::new());
        for (i, (name, args)) in calls.iter().enumerate() {
            let outcome = core
                .call(i as u64, "__codemode__", name, args.clone())
                .await;
            results.push(json!({"result": outcome["result"]}));
            entries.push(call_entry(i as u64, "response_received"));
        }
        core.result(completed(json!(0), json!([]), Value::Array(entries)))
            .await;
        let answer = w.recv().await;
        assert!(
            answer["id"] == json!(id) && ok_h(&answer),
            "the run completed"
        );
        core.exited().await;
        results
    }

    // ------------------------------------------------------------- the Host side

    pub struct Wire {
        to: DuplexStream,
        from: BufReader<DuplexStream>,
        pending: Vec<u8>,
        next: u64,
        /// Bytes written toward the Gateway so far, delimiters included.
        sent: u64,
        pub rev: Rev,
        pub name: &'static str,
        /// Every raw line received from the Gateway, in order, whichever helper read it.
        seen: Vec<String>,
    }

    /// One Gateway session through server::run until the Host's script ends and its streams close, or the
    /// session bound passes. The environment hint is always unverified here; the commands cover the hint.
    pub async fn session<F, Fut>(
        registration: &Registration,
        name: &str,
        profile: Profile,
        rev: Rev,
        launch: Launch,
        core: CoreLaunch,
        script: F,
    ) -> (SessionEnd, Record)
    where
        F: FnOnce(Wire) -> Fut,
        Fut: Future<Output = ()>,
    {
        let (host_in, guard_in) = duplex(4 * MIB);
        let (guard_out, host_out) = duplex(4 * MIB);
        let wire = Wire {
            to: host_in,
            from: BufReader::new(host_out),
            pending: Vec::new(),
            next: 1,
            sent: 0,
            rev,
            name: expected_client_name(Host::Codex),
            seen: Vec::new(),
        };
        let registration = registration.clone();
        let ((end, record, _), ()) = timeout(SESSION, async move {
            tokio::join!(
                server::run(
                    registration,
                    name,
                    profile,
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    launch,
                    core,
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script(wire)
            )
        })
        .await
        .expect("the session ends within the bound");
        (end, record)
    }

    /// [`session`] with the Host's two streams under the test's passive control: the guard's output is [`HostOut`]
    /// (one target frame held as `out` says) and its input is read through a [`Probe`] of `input`. Everything else
    /// is the production assembly of `session`.
    pub async fn session_with<F, Fut>(
        registration: &Registration,
        profile: Profile,
        rev: Rev,
        launch: Launch,
        core: CoreLaunch,
        (out, input): (&OutCtl, &Arc<ProbeCtl>),
        script: F,
    ) -> (SessionEnd, Record)
    where
        F: FnOnce(Wire) -> Fut,
        Fut: Future<Output = ()>,
    {
        let (host_in, guard_in) = duplex(4 * MIB);
        let (guard_out, host_out) = duplex(4 * MIB);
        let wire = Wire {
            to: host_in,
            from: BufReader::new(host_out),
            pending: Vec::new(),
            next: 1,
            sent: 0,
            rev,
            name: expected_client_name(Host::Codex),
            seen: Vec::new(),
        };
        let registration = registration.clone();
        let guard_in = Probe {
            inner: guard_in,
            ctl: input.clone(),
        };
        let guard_out = HostOut {
            inner: guard_out,
            ctl: out.clone(),
        };
        let ((end, record, _), ()) = timeout(SESSION, async move {
            tokio::join!(
                server::run(
                    registration,
                    super::LABEL,
                    profile,
                    HintResult::Unverified,
                    Arc::new(FakeJob(Ok(()))),
                    launch,
                    core,
                    None,
                    guard_in,
                    guard_out,
                    std::future::pending::<()>(),
                ),
                script(wire)
            )
        })
        .await
        .expect("the session ends within the bound");
        (end, record)
    }

    impl Wire {
        /// Bytes written toward the Gateway so far, delimiters included: a mark for a [`Probe`] of its input.
        pub fn sent(&self) -> u64 {
            self.sent
        }

        /// A tools/list without waiting for its answer; returns its id.
        pub async fn start_list(&mut self) -> u64 {
            let id = self.id();
            let mut params = json!({});
            if self.rev == Rev::Modern {
                params["_meta"] = self.meta();
            }
            self.send(
                &json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params}),
            )
            .await;
            id
        }

        /// A ping without waiting for its answer; returns its id. Either way it is answered by one line.
        pub async fn start_ping(&mut self) -> u64 {
            let id = self.id();
            let mut request = json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
            if self.rev == Rev::Modern {
                request["params"] = json!({"_meta": self.meta()});
            }
            self.send(&request).await;
            id
        }

        /// A Host cancellation of one request.
        pub async fn cancel(&mut self, id: u64) {
            self.send(
                &json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                "params": {"requestId": id}}),
            )
            .await;
        }

        /// The next complete line as bytes, without its delimiter.
        pub async fn recv_bytes(&mut self) -> Vec<u8> {
            let line = timeout(WAIT, read_line(&mut self.from, &mut self.pending))
                .await
                .expect("a Gateway line within the bound")
                .expect("a bounded Gateway line")
                .expect("an open Gateway stream");
            self.seen.push(String::from_utf8_lossy(&line).into_owned());
            line
        }

        /// Every raw line received so far, the handshake's and the tool list's included.
        pub fn transcript(&self) -> Vec<String> {
            self.seen.clone()
        }

        /// Everything left on the stream up to its end, an unfinished line included. Only after the Gateway's output
        /// is known to be gone.
        pub async fn rest(&mut self) -> Vec<u8> {
            let mut out = std::mem::take(&mut self.pending);
            let read = timeout(
                WAIT,
                (&mut self.from)
                    .take(LINE_CAP as u64 + 1)
                    .read_to_end(&mut out),
            )
            .await;
            assert!(
                matches!(read, Ok(Ok(_))),
                "the Gateway's output ended within the bound"
            );
            assert!(
                out.len() <= LINE_CAP,
                "the Gateway's output within the harness cap"
            );
            out
        }

        /// The Host's end of input.
        pub async fn end_input(&mut self) {
            let _ = self.to.shutdown().await;
        }
    }

    impl Wire {
        pub async fn send_raw(&mut self, bytes: &[u8]) {
            assert!(bytes.len() <= LINE_CAP, "Host line over the harness cap");
            let mut line = bytes.to_vec();
            line.push(b'\n');
            self.sent += line.len() as u64;
            timeout(WAIT, self.to.write_all(&line))
                .await
                .expect("a Host write within the bound")
                .expect("an open Gateway input");
        }

        pub async fn send(&mut self, v: &Value) {
            self.send_raw(&serde_json::to_vec(v).unwrap()).await;
        }

        pub async fn recv(&mut self) -> Value {
            let line = timeout(WAIT, read_line(&mut self.from, &mut self.pending))
                .await
                .expect("a Gateway line within the bound")
                .expect("a bounded Gateway line")
                .expect("an open Gateway stream");
            self.seen.push(String::from_utf8_lossy(&line).into_owned());
            serde_json::from_slice(&line).expect("one JSON line")
        }

        /// The next line within wait, or None: at a clean end of the stream too.
        pub async fn recv_within(&mut self, wait: Duration) -> Option<Value> {
            match timeout(wait, read_line(&mut self.from, &mut self.pending)).await {
                Ok(Ok(Some(line))) => {
                    self.seen.push(String::from_utf8_lossy(&line).into_owned());
                    Some(serde_json::from_slice(&line).expect("one JSON line"))
                }
                Ok(Err(label)) => panic!("{label}"),
                _ => None,
            }
        }

        pub fn id(&mut self) -> u64 {
            self.next += 1;
            self.next
        }

        /// Request _meta of a 2026-07-28 request with this Host's client name.
        pub fn meta(&self) -> Value {
            json!({META_VERSION: "2026-07-28", META_CAPS: {}, META_INFO: {"name": self.name, "version": "1.0.0"}})
        }

        pub async fn initialize(&mut self, client_info: Value) -> Value {
            let id = self.id();
            let mut params = json!({"protocolVersion": "2025-11-25", "capabilities": {}});
            if !client_info.is_null() {
                params["clientInfo"] = client_info;
            }
            self.send(
                &json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": params}),
            )
            .await;
            let r = self.recv().await;
            if r.get("result").is_some() {
                self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                    .await;
            }
            r
        }

        /// The 2025-11-25 handshake with the Host's own name; nothing for 2026-07-28.
        pub async fn ready(&mut self) {
            if self.rev == Rev::Legacy {
                let name = self.name;
                let r = self
                    .initialize(json!({"name": name, "version": "1.0.0"}))
                    .await;
                assert!(
                    r["result"]["protocolVersion"] == "2025-11-25",
                    "the handshake is accepted"
                );
            }
        }

        /// One request with explicit params (a modern request carries its own _meta there).
        pub async fn request_raw(&mut self, method: &str, params: Value) -> Value {
            let id = self.id();
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await;
            let r = self.recv().await;
            assert!(r["id"] == json!(id), "the answer carries the request id");
            r
        }

        /// One request; a 2026-07-28 session adds its _meta.
        pub async fn request(&mut self, method: &str, mut params: Value) -> Value {
            if self.rev == Rev::Modern {
                params["_meta"] = self.meta();
            }
            self.request_raw(method, params).await
        }

        pub async fn list(&mut self) -> Value {
            self.request("tools/list", json!({})).await
        }

        pub async fn names(&mut self) -> Vec<String> {
            let r = self.list().await;
            r["result"]["tools"]
                .as_array()
                .expect("a tool list")
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect()
        }

        pub async fn call(&mut self, name: &str, args: Value) -> Value {
            self.request("tools/call", json!({"name": name, "arguments": args}))
                .await
        }

        /// Sends a tools/call without waiting; returns its id.
        pub async fn start_call(&mut self, name: &str, args: Value) -> u64 {
            let id = self.id();
            let mut params = json!({"name": name, "arguments": args});
            if self.rev == Rev::Modern {
                params["_meta"] = self.meta();
            }
            self.send(
                &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
            )
            .await;
            id
        }
    }

    /// (error, call_state) of a Gateway-originated result; asserts its shape.
    pub fn gateway_error(response: &Value) -> (String, Option<String>) {
        let r = &response["result"];
        assert!(r["isError"] == true, "a tool error result");
        assert!(
            r["_meta"] == json!({ORIGIN_KEY: "gateway"}),
            "a Gateway-originated result"
        );
        let c = &r["structuredContent"]["codemode"];
        (
            c["error"].as_str().expect("an error code").to_owned(),
            c["call_state"].as_str().map(str::to_owned),
        )
    }

    /// The one response of an unauthorized or unknown H tool.
    pub fn denied_h(r: &Value) -> bool {
        r["error"] == json!({"code": -32602, "message": "unknown tool"})
    }

    /// A tool result: no JSON-RPC error and not a tool error.
    pub fn ok_h(r: &Value) -> bool {
        r.get("error").is_none() && r["result"]["isError"].as_bool() != Some(true)
    }

    /// One scripted peer per server ID (p4-server-registry S9: the test seam is chosen per server). A server with no
    /// peer here is never started by the test's premise; starting it fails the harness.
    pub fn per_server(peers: Vec<(&'static str, Launch)>) -> Launch {
        let peers: Vec<(&'static str, Box<OpenPipes>)> = peers
            .into_iter()
            .map(|(id, launch)| match launch {
                Launch::Pipes(open) => (id, open),
                _ => unreachable!("an in-memory peer"),
            })
            .collect();
        Launch::Pipes(Box::new(move |id: &str| {
            let (_, open) = peers
                .iter()
                .find(|(peer, _)| *peer == id)
                .expect("a scripted peer for every started server");
            open(id)
        }))
    }

    /// A peer that never answers: its pipes stay open (held in `held`) and its start stays in progress until the
    /// start bound.
    pub fn stalled(held: Arc<Mutex<Vec<DuplexStream>>>) -> Launch {
        Launch::Pipes(Box::new(move |_: &str| {
            let (ours, theirs) = duplex(64 * 1024);
            held.lock().unwrap().push(theirs);
            let (r, w) = split(ours);
            Ok::<Pipes, io::Error>((Box::new(r), Box::new(w)))
        }))
    }

    /// Lets the session's background start (p4-server-registry S7) finish before a test counts what reached the
    /// recipient: under start_paused the clock moves only when every task is idle, so the in-memory start, which
    /// needs no time, is done when this returns.
    pub async fn settled() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ---------------------------------------------------------------- the relay ordering controls

mod ordered {
    //! A controlled core stdin adapter, an independent receiving peer, a scripted recipient that can hold a reply
    //! and a causal core peer for the relay's write ordering. Every wait is bounded and ends with a fixed label, a
    //! policy failure is kept apart from a cleanup failure, and every actor a row starts is released and its
    //! settlement observed (joined or flagged by its own end) before the next row starts. No label carries
    //! application data. Nothing here decides or grants: the adapter takes what the script says and records it, the
    //! receiving peer only parses and stores what it was handed, the recipient only answers, and the core peer only
    //! sends frames. A synthetic observation (a dropped adapter, a counted termination request, a confirmed exit
    //! signal) is never claimed as physical closure, EOF or process exit.

    use std::collections::VecDeque;
    use std::future::Future;
    use std::io;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use codemode_gateway::downstream::{Downstream, Launch, Pipes};
    use codemode_gateway::job::FakeJob;
    use codemode_gateway::pool::WORKER_WAIT;
    use codemode_gateway::run::{
        self, Core, CoreLaunch, Env, MAX_FRAME, MAX_TOTAL, RunCtl, START_BOUND, Stop,
    };
    use codemode_gateway::settings::{Configuration, strict_json};
    use serde_json::{Value, json};
    use tokio::io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader, DuplexStream, ReadBuf, duplex, split,
    };
    use tokio::sync::{Notify, mpsc, oneshot};
    use tokio::task::JoinHandle;
    use tokio::time::{Instant, sleep_until, timeout, timeout_at};

    use super::*;

    const WITHIN: Duration = Duration::from_secs(5);
    const WAIT: Duration = Duration::from_secs(15);
    const LONG: Duration = Duration::from_secs(60);
    const IDLE: Duration = Duration::from_secs(120);
    /// How long a core that is ending may take before it is terminated (long-parallel-runs S6).
    const DRAIN: Duration = Duration::from_secs(12);
    const LINE_CAP: usize = MIB;
    const TRACE_CAP: usize = 256;
    const POLL_LENS_CAP: usize = 64;

    /// A policy result, or a fixed label of the unmet premise or expectation.
    type Row = Result<(), &'static str>;

    macro_rules! need {
        ($cond:expr, $label:expr) => {
            if !$cond {
                return Err($label);
            }
        };
    }

    /// What a row measured, and, separately, whether every actor it started was released and observed to settle.
    struct Report {
        policy: Row,
        cleanup: Row,
    }

    fn want(tags: &[&str]) -> Vec<String> {
        tags.iter().map(|t| (*t).to_owned()).collect()
    }

    // ------------------------------------------------------------- the controlled stdin adapter

    #[derive(Clone, Copy)]
    enum Take {
        /// Everything offered by this poll.
        All,
        /// Everything offered but its last byte.
        AllButOne,
        Bytes(usize),
        /// An I/O error.
        Fail,
    }

    #[derive(Default)]
    struct State {
        script: VecDeque<Take>,
        /// Polls with nothing scripted take everything.
        open: bool,
        /// The offset: every byte handed off by a positive poll.
        offset: usize,
        polls: u32,
        /// The length offered to each nonempty write poll, in order, to identify which frame is at the adapter.
        poll_lens: Vec<usize>,
        flush_held: bool,
        flush_polls: u32,
        flushed: u32,
        shutdown: bool,
        dropped: bool,
        write_waker: Option<Waker>,
        flush_waker: Option<Waker>,
        /// A core was created with this gate.
        started: bool,
        reader_dropped: bool,
        opened: bool,
        /// The `open` frame's own flush is due.
        open_flush: bool,
        exit_waited: bool,
        exit_how: Option<&'static str>,
        /// The independent receiving peer: complete frame bodies, the bytes after the last one, its first fault.
        rx_frames: Vec<Vec<u8>>,
        rx_partial: usize,
        rx_total: u64,
        rx_fault: Option<&'static str>,
        rx_task: Option<JoinHandle<()>>,
    }

    /// The test's control of one core's stdin adapter and its observation of the adapter, the core's output reader
    /// and the receiving peer.
    #[derive(Clone, Default)]
    struct Gate(Arc<Mutex<State>>);

    impl Gate {
        fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }

        fn push(&self, takes: &[Take]) {
            let waker = self.with(|s| {
                s.script.extend(takes.iter().copied());
                s.write_waker.take()
            });
            waker.into_iter().for_each(Waker::wake);
        }

        fn open(&self) {
            let waker = self.with(|s| {
                s.open = true;
                s.write_waker.take()
            });
            waker.into_iter().for_each(Waker::wake);
        }

        fn hold_flush(&self, held: bool) {
            let waker = self.with(|s| {
                s.flush_held = held;
                if held { None } else { s.flush_waker.take() }
            });
            waker.into_iter().for_each(Waker::wake);
        }

        /// Lets every pending write and flush run to the end: the unconditional release of a row.
        fn release(&self) {
            self.open();
            self.hold_flush(false);
        }

        fn polls(&self) -> u32 {
            self.with(|s| s.polls)
        }

        fn poll_len(&self, n: usize) -> Option<usize> {
            self.with(|s| s.poll_lens.get(n).copied())
        }

        fn flush_polls(&self) -> u32 {
            self.with(|s| s.flush_polls)
        }

        fn flushed(&self) -> u32 {
            self.with(|s| s.flushed)
        }

        fn adapter_len(&self) -> usize {
            self.with(|s| s.offset)
        }

        /// The adapter was shut down or dropped (a synthetic observation, not a physical close).
        fn closed(&self) -> bool {
            self.with(|s| s.shutdown || s.dropped)
        }

        fn started(&self) -> bool {
            self.with(|s| s.started)
        }

        /// The adapter was dropped: the original writer no longer owns it.
        fn dropped(&self) -> bool {
            self.with(|s| s.dropped)
        }

        fn exit_waited(&self) -> bool {
            self.with(|s| s.exit_waited)
        }

        fn exit_how(&self) -> Option<&'static str> {
            self.with(|s| s.exit_how)
        }

        fn rx_fault(&self) -> Option<&'static str> {
            self.with(|s| s.rx_fault)
        }

        /// What the receiving peer holds: the tags of its complete frames and the bytes after the last one.
        fn tags(&self) -> (Vec<String>, usize) {
            self.with(|s| {
                let tags = s.rx_frames.iter().map(|b| tag(b)).collect();
                (tags, s.rx_partial)
            })
        }

        /// The receiving peer's nth complete frame body.
        fn frame(&self, n: usize) -> Option<Vec<u8>> {
            self.with(|s| s.rx_frames.get(n).cloned())
        }

        /// Every byte the adapter accepted has reached the receiving peer, which found nothing wrong.
        fn received_all(&self) -> bool {
            self.with(|s| {
                let held: usize =
                    s.rx_frames.iter().map(|f| 4 + f.len()).sum::<usize>() + s.rx_partial;
                held == s.offset
            })
        }
    }

    /// The `open` frame passes outside a row's script and record, so a row's frame 0 is its `run`.
    fn is_open(frame: &[u8]) -> bool {
        frame
            .get(4..)
            .and_then(|body| serde_json::from_slice::<Value>(body).ok())
            .is_some_and(|v| v["type"] == "open")
    }

    fn tag(body: &[u8]) -> String {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        match v["type"].as_str() {
            Some("tool_result") => format!("tool_result:{}", v["call_id"]),
            Some("cancel") => format!("cancel:{}", v["reason"].as_str().unwrap_or("?")),
            Some("stop") => format!("stop:{}", v["reason"].as_str().unwrap_or("?")),
            Some(t) => t.to_owned(),
            None => "?".to_owned(),
        }
    }

    struct Writer {
        gate: Gate,
        wire: mpsc::UnboundedSender<Vec<u8>>,
    }

    impl AsyncWrite for Writer {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.gate.with(|s| {
                if is_open(buf) {
                    s.opened = true;
                    s.open_flush = true;
                    return Poll::Ready(Ok(buf.len()));
                }
                s.polls += 1;
                if s.poll_lens.len() < POLL_LENS_CAP {
                    s.poll_lens.push(buf.len());
                }
                let take = s.script.pop_front().or(s.open.then_some(Take::All));
                let n = match take {
                    None => {
                        s.write_waker = Some(cx.waker().clone());
                        return Poll::Pending;
                    }
                    Some(Take::Fail) => return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
                    Some(Take::All) => buf.len(),
                    Some(Take::AllButOne) => buf.len().saturating_sub(1),
                    Some(Take::Bytes(n)) => n.min(buf.len()),
                };
                // The relay's own per-direction cap bounds what a correct run can hand off.
                if s.offset + n > MAX_TOTAL as usize + 64 {
                    return Poll::Ready(Err(io::ErrorKind::OutOfMemory.into()));
                }
                s.offset += n;
                let _ = self.wire.send(buf[..n].to_vec());
                Poll::Ready(Ok(n))
            })
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.gate.with(|s| {
                if std::mem::take(&mut s.open_flush) {
                    return Poll::Ready(Ok(()));
                }
                s.flush_polls += 1;
                if s.flush_held {
                    s.flush_waker = Some(cx.waker().clone());
                    Poll::Pending
                } else {
                    s.flushed += 1;
                    Poll::Ready(Ok(()))
                }
            })
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.gate.with(|s| s.shutdown = true);
            Poll::Ready(Ok(()))
        }
    }

    impl Drop for Writer {
        fn drop(&mut self) {
            if let Ok(mut s) = self.gate.0.lock() {
                s.dropped = true;
            }
        }
    }

    /// The core's stdout as the Gateway reads it; its drop is the reader's settlement.
    struct Tracked(DuplexStream, Gate);

    impl AsyncRead for Tracked {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            if let Ok(mut s) = self.1.0.lock() {
                s.reader_dropped = true;
            }
        }
    }

    /// One Gateway frame, strictly: an object with exactly the keys of its type.
    fn frame_fault(body: &[u8]) -> Option<&'static str> {
        let Some(Value::Object(o)) = strict_json(body) else {
            return Some("the receiving peer found a malformed frame");
        };
        let exactly =
            |keys: &[&str]| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k));
        let sound = match o.get("type").and_then(Value::as_str) {
            Some("run") => {
                let keys = ["type", "run", "code", "timeout_seconds"];
                let base = keys.iter().all(|k| o.contains_key(*k));
                base && (o.len() == keys.len()
                    || (o.len() == keys.len() + 1 && o.contains_key("input")))
            }
            Some("tool_result") => {
                exactly(&["type", "run", "call_id", "outcome"]) && o["call_id"].is_u64()
            }
            Some("stop") => {
                exactly(&["type", "reason"])
                    && matches!(o["reason"].as_str(), Some("shutdown" | "violation"))
            }
            Some("cancel") => {
                exactly(&["type", "run", "reason"])
                    && matches!(
                        o["reason"].as_str(),
                        Some("user" | "deadline" | "shutdown" | "violation")
                    )
            }
            _ => false,
        };
        (!sound).then_some("the receiving peer found a frame of the wrong shape")
    }

    /// The independent receiving peer: a bounded task that is handed the accepted bytes, reassembles frames
    /// within the relay caps and keeps their bodies.
    async fn receive(gate: Gate, mut wire: mpsc::UnboundedReceiver<Vec<u8>>) {
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = wire.recv().await {
            buf.extend_from_slice(&chunk);
            while buf.len() >= 4 {
                let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                if len > MAX_FRAME {
                    gate.with(|s| {
                        s.rx_fault = s
                            .rx_fault
                            .or(Some("the receiving peer found a frame over the cap"))
                    });
                    buf.clear();
                    break;
                }
                if buf.len() < 4 + len {
                    break;
                }
                let body: Vec<u8> = buf.drain(..4 + len).skip(4).collect();
                let fault = frame_fault(&body);
                gate.with(|s| {
                    s.rx_total += 4 + len as u64;
                    s.rx_fault = s.rx_fault.or(fault);
                    if s.rx_total > MAX_TOTAL {
                        s.rx_fault = s
                            .rx_fault
                            .or(Some("the receiving peer found the direction cap passed"));
                    }
                    s.rx_frames.push(body);
                });
            }
            gate.with(|s| s.rx_partial = buf.len());
        }
    }

    // ------------------------------------------------------------- the core peer

    #[derive(Clone, Copy)]
    enum Exit {
        /// The test confirms the synthetic process's exit.
        Confirmed,
        /// A row is over: the stand-in process is released so the run can end. Never evidence.
        Cleanup,
    }

    struct CorePeer {
        gate: Gate,
        to_gateway: DuplexStream,
        exit: Option<oneshot::Sender<Exit>>,
    }

    impl Drop for CorePeer {
        fn drop(&mut self) {
            if let Some(exit) = self.exit.take() {
                let _ = exit.send(Exit::Cleanup);
            }
        }
    }

    /// The cores the Gateway started, how many starts there were and how many terminations it requested.
    struct Launched {
        rx: mpsc::Receiver<CorePeer>,
        starts: Arc<AtomicU32>,
        killed: Arc<AtomicU32>,
    }

    /// One gate per start, in order; a start beyond the gates is refused, so a regressed Gateway cannot pile up
    /// cores. A sender that disappears is an unconfirmed exit observation; only an explicit confirmation, or the
    /// Gateway's own termination request, makes the stand-in process exit.
    fn launch(gates: Vec<Gate>) -> (CoreLaunch, Launched) {
        let (tx, rx) = mpsc::channel(8);
        let starts = Arc::new(AtomicU32::new(0));
        let killed = Arc::new(AtomicU32::new(0));
        let (s, k) = (starts.clone(), killed.clone());
        let queue = Mutex::new(VecDeque::from(gates));
        let core = CoreLaunch::Pipes(Box::new(move || {
            s.fetch_add(1, Ordering::SeqCst);
            let refused = || io::Error::from(io::ErrorKind::OutOfMemory);
            let gate = queue.lock().unwrap().pop_front().ok_or_else(refused)?;
            let (to_gateway, gateway_out) = duplex(4 * MIB);
            let (exit, exited) = oneshot::channel::<Exit>();
            let (wire, receiving) = mpsc::unbounded_channel();
            tx.try_send(CorePeer {
                gate: gate.clone(),
                to_gateway,
                exit: Some(exit),
            })
            .map_err(|_| refused())?;
            let task = tokio::spawn(receive(gate.clone(), receiving));
            gate.with(|g| {
                g.started = true;
                g.rx_task = Some(task);
            });
            let kill = Arc::new(Notify::new());
            let killed_signal = kill.clone();
            let k = k.clone();
            let exit_gate = gate.clone();
            Ok(Core {
                output: Box::new(Tracked(gateway_out, gate.clone())),
                input: Box::new(Writer { gate, wire }),
                terminate: Box::new(move || {
                    k.fetch_add(1, Ordering::SeqCst);
                    kill.notify_one();
                }),
                exit: Box::pin(async move {
                    exit_gate.with(|g| g.exit_waited = true);
                    let (how, confirmed) = tokio::select! {
                        seen = exited => match seen {
                            Ok(Exit::Confirmed) => ("confirmed", true),
                            Ok(Exit::Cleanup) => ("cleanup", true),
                            Err(_) => ("unconfirmed", false),
                        },
                        () = killed_signal.notified() => ("terminated", true),
                    };
                    exit_gate.with(|g| g.exit_how = Some(how));
                    confirmed
                }),
            })
        }));
        (core, Launched { rx, starts, killed })
    }

    impl Launched {
        async fn next(&mut self) -> Result<CorePeer, &'static str> {
            let peer = timeout(LONG, self.rx.recv()).await;
            peer.ok().flatten().ok_or("no core start within the bound")
        }

        fn starts(&self) -> u32 {
            self.starts.load(Ordering::SeqCst)
        }

        fn killed(&self) -> u32 {
            self.killed.load(Ordering::SeqCst)
        }
    }

    impl CorePeer {
        async fn send(&mut self, v: &Value) -> Row {
            let body = serde_json::to_vec(v).map_err(|_| "an unencodable frame")?;
            let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(&body);
            match timeout(WAIT, self.to_gateway.write_all(&bytes)).await {
                Ok(Ok(())) => Ok(()),
                _ => Err("the relay input is closed"),
            }
        }

        /// hello, then ready once the `open` frame is in the pipe.
        async fn hello(&mut self) -> Row {
            self.send(&json!({"type": "hello", "relay_version": 3, "ipc_version": 2}))
                .await?;
            let gate = self.gate.clone();
            timeout(WAIT, async {
                while !gate.with(|s| s.opened) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .map_err(|_| "no open frame")?;
            self.send(&json!({"type": "ready"})).await
        }

        async fn started(&mut self) -> Row {
            self.send(&json!({"type": "started", "run": 0})).await
        }

        async fn call(&mut self, id: u64, server: &str, tool: &str, args: Value) -> Row {
            self.send(
                &json!({"type": "tool_call", "run": 0, "call_id": id, "server_id": server,
                "tool_id": tool, "arguments": args}),
            )
            .await
        }

        /// The result frame alone: the core still takes runs.
        async fn result_open(&mut self, execution: Value) -> Row {
            self.send(&json!({"type": "result", "run": 0, "execution": execution}))
                .await
        }

        /// The result frame; the core takes no further run.
        async fn result_raw(&mut self, execution: Value) -> Row {
            self.result_open(execution).await?;
            self.send(&json!({"type": "closing", "reason": "age"}))
                .await
        }

        async fn result(&mut self, calls: Value) -> Row {
            self.result_raw(completed(json!(null), json!([]), calls))
                .await
        }

        /// The stand-in process exits, by the test's explicit confirmation.
        fn confirm_exit(&mut self) {
            if let Some(exit) = self.exit.take() {
                let _ = exit.send(Exit::Confirmed);
            }
        }
    }

    // ------------------------------------------------------------- the scripted recipient

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Hold {
        Nothing,
        /// The reply to the first tools/call is held until released.
        FirstCall,
        /// The reply to the first tools/list after the collection step's (server-scale S5) is held until released.
        FirstList,
    }

    /// A 2025-11-25 recipient that records every line it receives and every reply it writes, and can hold one
    /// reply. Its record is independent of the Gateway's counters.
    struct Recipient {
        hold: Hold,
        lines: Mutex<Vec<Value>>,
        answered: Mutex<Vec<Value>>,
        held: Mutex<Option<Value>>,
        release: Notify,
        broken: AtomicBool,
        tasks: Mutex<Vec<JoinHandle<()>>>,
        /// The tools/list requests seen on every connection: the first is the collection step's.
        listed: AtomicU32,
    }

    fn recipient(hold: Hold) -> (Launch, Arc<Recipient>) {
        let rec = Arc::new(Recipient {
            hold,
            lines: Mutex::default(),
            answered: Mutex::default(),
            held: Mutex::default(),
            release: Notify::new(),
            broken: AtomicBool::new(false),
            tasks: Mutex::default(),
            listed: AtomicU32::new(0),
        });
        let shared = rec.clone();
        let launch = Launch::Pipes(Box::new(move |_: &str| {
            let (ours, theirs) = duplex(4 * MIB);
            let task = tokio::spawn(serve(shared.clone(), theirs));
            shared.tasks.lock().unwrap().push(task);
            let (r, w) = split(ours);
            Ok::<Pipes, io::Error>((Box::new(r), Box::new(w)))
        }));
        (launch, rec)
    }

    fn catalog() -> Value {
        json!([
            {"name": "echo", "description": "Returns the arguments as JSON text and as structuredContent.",
             "inputSchema": {"type": "object"}},
            {"name": "fail", "description": "Returns a tool error.",
             "inputSchema": {"type": "object", "additionalProperties": false}},
            {"name": "slow", "description": "Answers after 7 seconds.",
             "inputSchema": {"type": "object", "additionalProperties": false}}
        ])
    }

    /// One newline-terminated line of at most LINE_CAP bytes; bytes of an unfinished line stay in buf, so a read
    /// that another branch cut short loses nothing.
    async fn read_line<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        buf: &mut Vec<u8>,
    ) -> Result<Option<Vec<u8>>, ()> {
        loop {
            let room = (LINE_CAP + 1).saturating_sub(buf.len()) as u64;
            let n = (&mut *reader)
                .take(room)
                .read_until(b'\n', buf)
                .await
                .map_err(|_| ())?;
            if buf.last() == Some(&b'\n') {
                buf.pop();
                return Ok(Some(std::mem::take(buf)));
            }
            if buf.len() > LINE_CAP {
                return Err(());
            }
            if n == 0 {
                return if buf.is_empty() { Ok(None) } else { Err(()) };
            }
        }
    }

    async fn write_reply(
        rec: &Recipient,
        w: &mut (impl AsyncWrite + Unpin),
        reply: &Value,
    ) -> bool {
        let line = format!("{reply}\n");
        let written = timeout(WAIT, w.write_all(line.as_bytes())).await;
        if !matches!(written, Ok(Ok(()))) {
            return false;
        }
        rec.answered.lock().unwrap().push(reply["id"].clone());
        true
    }

    async fn serve(rec: Arc<Recipient>, stream: DuplexStream) {
        let (r, mut w) = split(stream);
        let mut reader = BufReader::new(r);
        let mut buf = Vec::new();
        let mut held_reply: Option<Value> = None;
        let mut held_once = false;
        loop {
            let raw = tokio::select! {
                () = rec.release.notified(), if held_reply.is_some() => {
                    if let Some(reply) = held_reply.take()
                        && !write_reply(&rec, &mut w, &reply).await
                    {
                        break;
                    }
                    continue;
                }
                line = timeout(IDLE, read_line(&mut reader, &mut buf)) => match line {
                    Ok(Ok(Some(raw))) => raw,
                    Ok(Err(())) => {
                        rec.broken.store(true, Ordering::SeqCst);
                        break;
                    }
                    _ => break,
                },
            };
            let Ok(m) = serde_json::from_slice::<Value>(&raw) else {
                rec.broken.store(true, Ordering::SeqCst);
                break;
            };
            {
                let mut lines = rec.lines.lock().unwrap();
                if lines.len() >= TRACE_CAP {
                    drop(lines);
                    rec.broken.store(true, Ordering::SeqCst);
                    break;
                }
                lines.push(m.clone());
            }
            let id = m["id"].clone();
            let result = |v: Value| json!({"jsonrpc": "2.0", "id": id, "result": v});
            let reply = match m["method"].as_str() {
                Some("server/discover") => Some(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"}})),
                Some("initialize") => Some(result(json!({
                    "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "scripted", "version": "1"}}))),
                Some("tools/list") => Some(result(json!({"tools": catalog()}))),
                Some("tools/call") => Some(result(match m["params"]["name"].as_str() {
                    Some("echo") => json!({"content": [{"type": "text", "text": "echo"}],
                        "structuredContent": m["params"]["arguments"]}),
                    _ => json!({"content": [{"type": "text", "text": "ok"}]}),
                })),
                _ => None,
            };
            let Some(reply) = reply else { continue };
            let after_collection =
                m["method"] == "tools/list" && rec.listed.fetch_add(1, Ordering::SeqCst) == 1;
            let hold_now = !held_once
                && match (rec.hold, m["method"].as_str()) {
                    (Hold::FirstCall, Some("tools/call")) => true,
                    (Hold::FirstList, Some("tools/list")) => after_collection,
                    _ => false,
                };
            if hold_now {
                held_once = true;
                *rec.held.lock().unwrap() = Some(id);
                held_reply = Some(reply);
            } else if !write_reply(&rec, &mut w, &reply).await {
                break;
            }
        }
    }

    impl Recipient {
        fn lines(&self) -> Vec<Value> {
            self.lines.lock().unwrap().clone()
        }

        fn of(&self, method: &str) -> Vec<Value> {
            self.lines()
                .into_iter()
                .filter(|m| m["method"] == method)
                .collect()
        }

        fn calls(&self) -> Vec<Value> {
            self.of("tools/call")
        }

        fn lists(&self) -> usize {
            self.of("tools/list").len()
        }

        /// The request ids of the cancellations it received.
        fn cancels(&self) -> Vec<Value> {
            self.of("notifications/cancelled")
                .into_iter()
                .map(|m| m["params"]["requestId"].clone())
                .collect()
        }

        fn held_id(&self) -> Option<Value> {
            self.held.lock().unwrap().clone()
        }

        fn answered(&self, id: &Value) -> bool {
            self.answered.lock().unwrap().contains(id)
        }

        fn release(&self) {
            self.release.notify_one();
        }

        fn sound(&self) -> bool {
            !self.broken.load(Ordering::SeqCst)
        }

        fn take_tasks(&self) -> Vec<JoinHandle<()>> {
            std::mem::take(&mut *self.tasks.lock().unwrap())
        }
    }

    // ------------------------------------------------------------- waits, release and settlement

    /// Waits, in bounded virtual time, until an observation holds.
    async fn eventually(label: &'static str, within: Duration, cond: impl Fn() -> bool) -> Row {
        let end = Instant::now() + within;
        while !cond() {
            need!(Instant::now() < end, label);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    /// Every task has run as far as it can: the paused clock only moves when nothing else is ready. It orders no
    /// positive evidence; it bounds the wait for a negative one.
    async fn settle() {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// The gates of one row. Dropping it, on any return or unwind, lets every held write and flush run out.
    struct Rig(Vec<Gate>);

    impl Drop for Rig {
        fn drop(&mut self) {
            self.0.iter().for_each(Gate::release);
        }
    }

    async fn join_bounded(mut task: JoinHandle<()>) -> Row {
        match timeout(WITHIN, &mut task).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err("cleanup: a test actor panicked or was cancelled"),
            Err(_) => {
                task.abort();
                match timeout(WITHIN, &mut task).await {
                    Ok(_) => Err("cleanup: a test actor had to be aborted"),
                    Err(_) => Err("cleanup: a test actor could not be stopped"),
                }
            }
        }
    }

    /// The cleanup phase of a row, after its behavior was measured: release everything, then observe that the
    /// adapter, the core output reader, the receiving peer and the recipient have actually ended.
    async fn settle_row(rig: &Rig, rec: Option<&Recipient>) -> Row {
        rig.0.iter().for_each(Gate::release);
        if let Some(rec) = rec {
            rec.release();
        }
        for gate in rig.0.iter().filter(|g| g.started()) {
            eventually("cleanup: the adapter did not settle", WITHIN, || {
                gate.with(|s| s.dropped)
            })
            .await?;
            eventually(
                "cleanup: the core output reader did not settle",
                WITHIN,
                || gate.with(|s| s.reader_dropped),
            )
            .await?;
            if let Some(task) = gate.with(|s| s.rx_task.take()) {
                join_bounded(task).await?;
            }
        }
        if let Some(rec) = rec {
            for task in rec.take_tasks() {
                join_bounded(task).await?;
            }
        }
        Ok(())
    }

    /// The receiving peer found nothing wrong, has everything the adapter accepted, and the recipient's record is
    /// sound.
    async fn sound(gate: &Gate, rec: &Recipient) -> Row {
        eventually(
            "the receiving peer did not catch up with the adapter",
            WITHIN,
            || gate.received_all(),
        )
        .await?;
        need!(
            gate.rx_fault().is_none(),
            "the receiving peer rejected a frame"
        );
        need!(rec.sound(), "the recipient's record is broken");
        Ok(())
    }

    fn error_code(r: &Value) -> Option<&str> {
        r["result"]["structuredContent"]["codemode"]["error"].as_str()
    }

    fn echo_args() -> Value {
        json!({"message": "synthetic"})
    }

    // ------------------------------------------------------------- the expected ledger, from the recipient's record

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum First {
        Tool,
        Discovery,
    }

    impl First {
        fn index(self) -> usize {
            usize::from(self == First::Discovery)
        }

        async fn call(self, core: &mut CorePeer, id: u64) -> Row {
            match self {
                First::Tool => core.call(id, "synth", "echo", echo_args()).await,
                // A search reads the catalog and sends nothing (server-scale S6): the definition is the discovery
                // that sends.
                First::Discovery => {
                    core.call(
                        id,
                        "__codemode__",
                        "get_tool_definition",
                        json!({"server_id": "synth", "tool_id": "echo"}),
                    )
                    .await
                }
            }
        }

        /// The recipient's first request of this kind.
        fn request(self, rec: &Recipient) -> Option<Value> {
            match self {
                First::Tool => rec.calls().first().cloned(),
                // The first list is the collection step's (server-scale S5).
                First::Discovery => rec.of("tools/list").get(1).cloned(),
            }
        }

        /// The ledger entry of the first relayed call (id 0), from what the recipient itself recorded: a tool
        /// call's downstream state follows whether the recipient wrote its reply, a discovery call carries the list
        /// count and no tool state.
        fn entry(self, rec: &Recipient, core_state: &str) -> Value {
            match self {
                First::Tool => tool_entry(rec, 0, 0, core_state),
                First::Discovery => json!({"call_id": 0, "state": core_state, "route": "discovery",
                    "server_id": "__codemode__", "tool_id": "get_tool_definition",
                    "metadata_sends": rec.lists() - 1, "tool_sends": 0}),
            }
        }
    }

    /// The nth tools/call line the recipient received, as relayed call id.
    fn tool_entry(rec: &Recipient, n: usize, call_id: u64, core_state: &str) -> Value {
        let Some(line) = rec.calls().get(n).cloned() else {
            return Value::Null;
        };
        let state = if rec.answered(&line["id"]) {
            "response_received"
        } else {
            "outcome_unknown"
        };
        json!({"call_id": call_id, "state": core_state, "route": "tool", "server_id": "synth",
            "tool_id": "echo", "metadata_sends": 0, "tool_sends": 1, "downstream_state": state})
    }

    /// A call the core reported but the Gateway never opened: no ledger entry, no sends.
    fn none_entry(call_id: u64, core_state: &str) -> Value {
        json!({"call_id": call_id, "state": core_state, "route": "none",
            "metadata_sends": 0, "tool_sends": 0})
    }

    /// The first result, checked against what the recipient said (not against the core's own account).
    fn check_result(first: First, body: &[u8]) -> Row {
        let v: Value = serde_json::from_slice(body).map_err(|_| "the result is not JSON")?;
        let result = &v["outcome"]["result"];
        need!(
            v["outcome"]["status"] == "response_received",
            "the result is not a received reply"
        );
        need!(
            result["isError"] != true && v["outcome"].get("error").is_none(),
            "the result is an error form"
        );
        match first {
            First::Tool => {
                need!(
                    result["structuredContent"] == echo_args(),
                    "the tool result lost the recipient's answer"
                );
                need!(
                    result["content"][0]["text"] == "echo",
                    "the tool result lost the recipient's content block"
                );
            }
            First::Discovery => {
                // Stated independently of the Gateway: echo's ids, and its description and input schema as the
                // recipient wrote them.
                let s = &result["structuredContent"];
                need!(
                    (
                        &s["server_id"],
                        &s["tool_id"],
                        &s["description"],
                        &s["input_schema"]
                    ) == (
                        &json!("synth"),
                        &json!("echo"),
                        &json!("Returns the arguments as JSON text and as structuredContent."),
                        &json!({"type": "object"})
                    ),
                    "the discovery result is not the fixed authorized projection"
                );
                let text: Option<Value> = result["content"][0]["text"]
                    .as_str()
                    .and_then(|t| serde_json::from_str(t).ok());
                need!(
                    text.as_ref() == Some(s),
                    "the discovery text block differs from its structured content"
                );
            }
        }
        Ok(())
    }

    /// The first result of a cell, for each kind of first call, as the receiving peer got it in the positive row.
    #[derive(Default)]
    struct Refs(Mutex<[Option<Vec<u8>>; 2]>);

    impl Refs {
        fn put(&self, first: First, frame: Vec<u8>) {
            self.0.lock().unwrap()[first.index()] = Some(frame);
        }

        fn get(&self, first: First) -> Option<Vec<u8>> {
            self.0.lock().unwrap()[first.index()].clone()
        }
    }

    // ------------------------------------------------------------- rows through the Host route

    async fn session_row<F, Fut>(
        cfg: &Configuration,
        rev: Rev,
        recipient: Launch,
        core: CoreLaunch,
        script: F,
    ) -> Row
    where
        F: FnOnce(Wire) -> Fut,
        Fut: Future<Output = Row>,
    {
        let registration = cfg.registration();
        let profile = cfg.profile();
        let slot: Arc<Mutex<Row>> = Arc::new(Mutex::new(Err("the script did not finish")));
        let put = slot.clone();
        let _ = session(
            &registration,
            LABEL,
            profile,
            rev,
            recipient,
            core,
            |w| async move {
                *put.lock().unwrap() = script(w).await;
            },
        )
        .await;
        *slot.lock().unwrap()
    }

    /// Premise (holds on the unchanged draft): the receiving peer holds a complete, valid first result while the
    /// flush of that frame is still held; only then does the peer issue the next call. It is dispatched once and
    /// the frames stay whole, in order and unchanged.
    async fn legit_row(cfg: &Configuration, rev: Rev, first: First, refs: &Arc<Refs>) -> Report {
        let gate = Gate::default();
        gate.open();
        let rig = Rig(vec![gate.clone()]);
        let (core, mut cores) = launch(vec![gate.clone()]);
        let (recipient, rec) = recipient(Hold::Nothing);
        let (g, r, refs) = (gate.clone(), rec.clone(), refs.clone());
        let policy = session_row(cfg, rev, recipient, core, |mut w| async move {
            w.ready().await;
            // The collection sweep at serve start comes first (server-scale S5).
            settled().await;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = cores.next().await?;
            core.hello().await?;
            eventually("run received and flushed", WITHIN, || {
                g.tags() == (want(&["run"]), 0) && g.flushed() >= 1
            })
            .await?;
            g.hold_flush(true);
            core.started().await?;
            first.call(&mut core, 0).await?;
            eventually("the peer received the whole first result", WITHIN, || {
                g.tags() == (want(&["run", "tool_result:0"]), 0) && g.flush_polls() >= 2
            })
            .await?;
            need!(g.flushed() == 1, "the held flush completed on its own");
            let res0 = g.frame(1).ok_or("the first result is missing")?;
            check_result(first, &res0)?;
            refs.put(first, res0.clone());
            core.call(1, "synth", "echo", echo_args()).await?;
            let calls = 1 + usize::from(first == First::Tool);
            eventually(
                "the next call reached the recipient while the flush is held",
                WITHIN,
                || r.calls().len() == calls,
            )
            .await?;
            need!(g.flushed() == 1, "the held flush completed on its own");
            g.hold_flush(false);
            eventually("both results received in order", WITHIN, || {
                g.tags() == (want(&["run", "tool_result:0", "tool_result:1"]), 0)
            })
            .await?;
            need!(
                g.frame(1).as_ref() == Some(&res0),
                "the first result changed"
            );
            let res1 = g.frame(2).ok_or("the second result is missing")?;
            check_result(First::Tool, &res1)?;
            sound(&g, &r).await?;
            core.result(json!([
                call_entry(0, "response_received"),
                call_entry(1, "response_received")
            ]))
            .await?;
            core.confirm_exit();
            let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
            need!(ok_h(&answer), "the run did not complete");
            let second = tool_entry(
                &r,
                usize::from(first == First::Tool),
                1,
                "response_received",
            );
            let calls = &run_ledger(&answer)["calls"];
            need!(
                *calls == json!([first.entry(&r, "response_received"), second]),
                "the ledger does not match the recipient's record"
            );
            Ok(())
        })
        .await;
        let cleanup = settle_row(&rig, Some(&rec)).await;
        Report { policy, cleanup }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Point {
        /// The second call arrives while the first request is received by the recipient and its reply is held.
        Pending,
        /// The first result is queued behind the pending flush of the run frame: no poll yet.
        Queued,
        /// The first poll of the first result answered pending: zero bytes handed off.
        ZeroPoll,
        /// One byte of the first result is handed off, then pending.
        Prefix,
        /// All but its last byte is handed off, then pending.
        Short,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Second {
        /// The next call id: a run may have 8 calls open (long-parallel-runs S2).
        Next,
        /// A call id that skips one: a violation of the relay order.
        Skipped,
    }

    /// A second call before the first result is fully handed off. With the next id it is dispatched at once, and both
    /// results go out whole and once, the first unchanged. With a skipped id it is a relay violation: no second
    /// dispatch, the first result finished unchanged when it was partly out (else discarded), and one violation stop
    /// behind it.
    async fn order_row(
        cfg: &Configuration,
        rev: Rev,
        point: Point,
        first: First,
        second: Second,
        refs: &Arc<Refs>,
    ) -> Report {
        let gate = Gate::default();
        match point {
            Point::Pending => gate.open(),
            Point::Queued => {
                gate.push(&[Take::All]);
                gate.hold_flush(true);
            }
            Point::ZeroPoll => gate.push(&[Take::All]),
            Point::Prefix => gate.push(&[Take::All, Take::Bytes(1)]),
            Point::Short => gate.push(&[Take::All, Take::AllButOne]),
        }
        let hold = match (point, first) {
            (Point::Pending, First::Tool) => Hold::FirstCall,
            (Point::Pending, First::Discovery) => Hold::FirstList,
            _ => Hold::Nothing,
        };
        let rig = Rig(vec![gate.clone()]);
        let (core, mut cores) = launch(vec![gate.clone()]);
        let (recipient, rec) = recipient(hold);
        let (g, r, refs) = (gate.clone(), rec.clone(), refs.clone());
        let policy = session_row(cfg, rev, recipient, core, |mut w| async move {
            let reference = refs.get(first);
            need!(
                reference.is_some(),
                "premise: no reference result in this cell"
            );
            let full = reference.as_ref().map(|b| 4 + b.len());
            w.ready().await;
            // The collection sweep at serve start comes first (server-scale S5).
            settled().await;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = cores.next().await?;
            core.hello().await?;
            eventually("run received", WITHIN, || {
                g.tags().0.first().is_some_and(|t| t == "run")
            })
            .await?;
            core.started().await?;
            first.call(&mut core, 0).await?;
            eventually("the first request reached the recipient", WITHIN, || {
                first.request(&r).is_some()
            })
            .await?;
            let id = first
                .request(&r)
                .map(|m| m["id"].clone())
                .ok_or("the first request is missing")?;
            if point == Point::Pending {
                need!(
                    r.held_id().as_ref() == Some(&id),
                    "premise: the first reply is not held"
                );
                need!(!r.answered(&id), "premise: the held reply was sent");
            } else {
                eventually("the first reply was written", WITHIN, || r.answered(&id)).await?;
            }
            match point {
                Point::Pending => {}
                Point::Queued => {
                    settle().await;
                    need!(
                        g.polls() == 1 && g.flush_polls() >= 1,
                        "premise: the result was polled behind the held flush"
                    );
                }
                Point::ZeroPoll => {
                    eventually("the first result was polled", WITHIN, || g.polls() >= 2).await?;
                    need!(
                        g.poll_len(1) == full && g.tags() == (want(&["run"]), 0),
                        "premise: the first result is not pending at zero bytes"
                    );
                }
                Point::Prefix => {
                    eventually("a prefix of the first result", WITHIN, || {
                        g.tags() == (want(&["run"]), 1)
                    })
                    .await?;
                    need!(
                        g.poll_len(1) == full,
                        "premise: the polled frame is not the first result"
                    );
                }
                Point::Short => {
                    let short = full.map_or(0, |n| n - 1);
                    eventually("all but the last byte of the first result", WITHIN, || {
                        g.tags() == (want(&["run"]), short)
                    })
                    .await?;
                    need!(
                        g.poll_len(1) == full,
                        "premise: the polled frame is not the first result"
                    );
                }
            }
            let second_id = if second == Second::Next { 1 } else { 2 };
            core.call(second_id, "synth", "echo", echo_args()).await?;
            settle().await;
            let tool_calls = usize::from(first == First::Tool);
            if point == Point::Pending {
                need!(r.held_id().as_ref() == Some(&id), "the held reply changed");
            }
            if second == Second::Next {
                need!(
                    r.calls().len() == tool_calls + 1,
                    "the second call was not dispatched beside the first"
                );
                g.release();
                // Results go out in the order their calls end.
                let expected: &[&str] = if point == Point::Pending {
                    eventually("the second result before the held first", WITHIN, || {
                        g.tags() == (want(&["run", "tool_result:1"]), 0)
                    })
                    .await?;
                    r.release();
                    &["run", "tool_result:1", "tool_result:0"]
                } else {
                    &["run", "tool_result:0", "tool_result:1"]
                };
                eventually("both results", WITHIN, || g.tags() == (want(expected), 0)).await?;
                let (at0, at1) = if point == Point::Pending {
                    (2, 1)
                } else {
                    (1, 2)
                };
                need!(g.frame(at0) == reference, "the first result changed");
                check_result(First::Tool, &g.frame(at1).ok_or("no second result")?)?;
                need!(
                    r.cancels().is_empty(),
                    "a cancellation of an answered request"
                );
                sound(&g, &r).await?;
                core.result(json!([
                    call_entry(0, "response_received"),
                    call_entry(1, "response_received")
                ]))
                .await?;
                core.confirm_exit();
                let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
                need!(ok_h(&answer), "the run did not complete");
                need!(
                    run_ledger(&answer)["calls"]
                        == json!([
                            first.entry(&r, "response_received"),
                            tool_entry(&r, tool_calls, 1, "response_received")
                        ]),
                    "the ledger does not match the recipient's record"
                );
                return Ok(());
            }
            need!(
                r.calls().len() == tool_calls,
                "a second call was dispatched"
            );
            if point == Point::Pending && first == First::Tool {
                // Owed at the violation, not at the core's end.
                eventually("the owed cancellation", Duration::from_millis(500), || {
                    !r.cancels().is_empty()
                })
                .await?;
                settle().await;
                need!(
                    r.cancels() == [id.clone()],
                    "the cancellation is not exactly the first request's"
                );
            } else if point != Point::Pending {
                need!(
                    r.cancels().is_empty(),
                    "a cancellation followed an answered request"
                );
            }
            g.release();
            let expected: &[&str] = match point {
                Point::Prefix | Point::Short => &["run", "tool_result:0", "stop:violation"],
                _ => &["run", "stop:violation"],
            };
            eventually("the violation stop", WITHIN, || {
                g.tags().0.last().is_some_and(|t| t == "stop:violation")
            })
            .await?;
            settle().await;
            need!(
                g.tags() == (want(expected), 0),
                "frames after the violation are out of order"
            );
            if matches!(point, Point::Prefix | Point::Short) {
                need!(
                    g.frame(1) == reference,
                    "the first result changed across its partial publication"
                );
            }
            sound(&g, &r).await?;
            // Only a failed result of a violating core is kept as the run's account.
            core.result_raw(execution(
                "failed",
                Value::Null,
                json!({"code": "VerificationFailed", "stage": "Running", "message": "m"}),
                "deferred",
                json!([
                    call_entry(0, "cancel_requested"),
                    call_entry(second_id, "not_dispatched")
                ]),
            ))
            .await?;
            core.confirm_exit();
            let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
            need!(
                error_code(&answer) == Some("VerificationFailed"),
                "the run did not end as a violation"
            );
            let calls = &run_ledger(&answer)["calls"];
            need!(
                *calls
                    == json!([
                        first.entry(&r, "cancel_requested"),
                        none_entry(second_id, "not_dispatched")
                    ]),
                "the ledger does not match the recipient's record"
            );
            Ok(())
        })
        .await;
        let cleanup = settle_row(&rig, Some(&rec)).await;
        Report { policy, cleanup }
    }

    #[derive(Clone, Copy, Debug)]
    enum Term {
        /// The first result is fully handed off and its flush held.
        Complete,
        /// One byte of the first result is out.
        Prefix,
        /// The first result was polled once and is pending at zero bytes.
        ZeroPoll,
    }

    /// Premise: a terminal core result with no second call is the run's normal result however much of the first
    /// result is out, and the Gateway's ledger keeps the first call's real downstream state. After the Host answer,
    /// the held phase checks no progress; the challenge phase then makes the adapter willing: a started frame is
    /// finished whole and unchanged (long-parallel-runs S7), one with zero bytes out is dropped, no frame or cancel
    /// follows, and the relay input closes with the core.
    async fn terminal_row(
        cfg: &Configuration,
        rev: Rev,
        term: Term,
        first: First,
        refs: &Arc<Refs>,
    ) -> Report {
        let gate = Gate::default();
        match term {
            Term::Complete => {
                gate.open();
            }
            Term::Prefix => gate.push(&[Take::All, Take::Bytes(1)]),
            Term::ZeroPoll => gate.push(&[Take::All]),
        }
        let rig = Rig(vec![gate.clone()]);
        let (core, mut cores) = launch(vec![gate.clone()]);
        let (recipient, rec) = recipient(Hold::Nothing);
        let (g, r, refs) = (gate.clone(), rec.clone(), refs.clone());
        let policy = session_row(cfg, rev, recipient, core, |mut w| async move {
            let reference = refs
                .get(first)
                .ok_or("premise: no reference result in this cell")?;
            let full = 4 + reference.len();
            w.ready().await;
            // The collection sweep at serve start comes first (server-scale S5).
            settled().await;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = cores.next().await?;
            core.hello().await?;
            eventually("run received and flushed", WITHIN, || {
                g.tags().0.first().is_some_and(|t| t == "run")
            })
            .await?;
            if matches!(term, Term::Complete) {
                eventually("run flushed", WITHIN, || g.flushed() >= 1).await?;
                g.hold_flush(true);
            }
            core.started().await?;
            first.call(&mut core, 0).await?;
            let (frames, partial): (&[&str], usize) = match term {
                Term::Complete => (&["run", "tool_result:0"], 0),
                Term::Prefix => (&["run"], 1),
                Term::ZeroPoll => (&["run"], 0),
            };
            eventually(
                "the first result is at the adapter as scripted",
                WITHIN,
                || {
                    g.tags() == (want(frames), partial)
                        && (!matches!(term, Term::ZeroPoll) || g.polls() >= 2)
                },
            )
            .await?;
            need!(
                g.poll_len(1) == Some(full),
                "premise: the polled frame is not the first result"
            );
            // Active, held pre-terminal observation: the adapter is still the live owner of its input.
            need!(
                !g.closed(),
                "the relay input was closed while the run was live"
            );
            core.result(json!([call_entry(0, "response_received")]))
                .await?;
            core.confirm_exit();
            let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
            need!(
                ok_h(&answer),
                "the terminal result was not the run's result"
            );
            settle().await;
            // Held phase: no progress while the adapter stays unwilling.
            need!(
                g.tags() == (want(frames), partial),
                "bytes or frames followed the terminal result"
            );
            if matches!(term, Term::Complete) {
                need!(
                    g.frame(1).as_ref() == Some(&reference),
                    "the first result changed"
                );
            }
            sound(&g, &r).await?;
            let calls = &run_ledger(&answer)["calls"];
            need!(
                *calls == json!([first.entry(&r, "response_received")]),
                "the ledger does not match the recipient's record"
            );
            // Challenge phase, still the measured policy: the adapter becomes willing and flushes may finish.
            // Frames are whole, so other runs' frames can follow: the remainder of a started one is written, and
            // nothing else is.
            let held: Vec<Option<Vec<u8>>> = (0..frames.len()).map(|n| g.frame(n)).collect();
            let (frames, offset): (&[&str], usize) = match term {
                Term::Prefix => (&["run", "tool_result:0"], g.adapter_len() - partial + full),
                _ => (frames, g.adapter_len()),
            };
            g.release();
            settle().await;
            need!(
                g.tags() == (want(frames), 0) && g.adapter_len() == offset,
                "the adapter did not get exactly the rest of a started frame after the terminal result"
            );
            eventually(
                "the relay input was not closed after the terminal result",
                WITHIN,
                || g.closed(),
            )
            .await?;
            // The same invariant through the original adapter's settlement: its drop is observed, the receiver
            // has caught up, and the offset, the frames and the partial length are still exactly what they were.
            eventually(
                "the original adapter did not settle after the terminal result",
                WITHIN,
                || g.dropped(),
            )
            .await?;
            sound(&g, &r).await?;
            let settled: Vec<Option<Vec<u8>>> = (0..held.len()).map(|n| g.frame(n)).collect();
            need!(
                g.tags() == (want(frames), 0) && g.adapter_len() == offset,
                "a byte, frame or cancel was handed off while the input closed"
            );
            need!(
                settled == held,
                "an accepted frame changed across the adapter's settlement"
            );
            need!(
                g.frame(1).as_ref().is_none_or(|f| *f == reference),
                "the first result changed"
            );
            Ok(())
        })
        .await;
        let cleanup = settle_row(&rig, Some(&rec)).await;
        Report { policy, cleanup }
    }

    #[derive(Clone, Copy, Debug)]
    enum Early {
        /// started and a call before any byte of run is handed off.
        Zero,
        /// started and a call after one byte of run is handed off: the core cannot have read the run.
        Prefix,
        /// started and a call after the whole run is handed off (premise).
        Full,
    }

    async fn early_row(cfg: &Configuration, rev: Rev, early: Early) -> Report {
        let gate = Gate::default();
        match early {
            Early::Zero => {}
            Early::Prefix => gate.push(&[Take::Bytes(1)]),
            Early::Full => gate.open(),
        }
        let spare = Gate::default();
        spare.open();
        let rig = Rig(vec![gate.clone(), spare.clone()]);
        let (core, mut cores) = launch(vec![gate.clone(), spare]);
        let (recipient, rec) = recipient(Hold::Nothing);
        let (g, r) = (gate.clone(), rec.clone());
        let policy = session_row(cfg, rev, recipient, core, |mut w| async move {
            w.ready().await;
            // The collection sweep at serve start comes first (server-scale S5).
            settled().await;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = cores.next().await?;
            core.hello().await?;
            eventually("run polled", WITHIN, || g.polls() >= 1).await?;
            core.started().await?;
            core.call(0, "synth", "echo", echo_args()).await?;
            settle().await;
            match early {
                Early::Zero => {
                    need!(
                        r.calls().is_empty(),
                        "a call was dispatched before the run was handed off"
                    );
                    g.release();
                    settle().await;
                    need!(
                        g.tags() == (want(&["stop:violation"]), 0),
                        "run bytes were handed off after the violation"
                    );
                    core.confirm_exit();
                    // Nothing of the run was written to the violating core, so it never ran: another core gets it.
                    let mut other = cores.next().await?;
                    other.hello().await?;
                    other.started().await?;
                    other.result(json!([])).await?;
                    other.confirm_exit();
                    let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
                    need!(ok_h(&answer), "the run did not complete on another core");
                }
                Early::Prefix => {
                    need!(
                        r.calls().is_empty(),
                        "a call was dispatched before the run was fully handed off"
                    );
                    g.release();
                    settle().await;
                    need!(
                        g.tags() == (want(&["run", "stop:violation"]), 0),
                        "the run frame was not finished whole with one stop behind it"
                    );
                    core.result(json!([])).await?;
                    core.confirm_exit();
                    let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
                    need!(
                        error_code(&answer) == Some("VerificationFailed"),
                        "the early frame was not a violation"
                    );
                }
                Early::Full => {
                    eventually("the call after a full handoff", WITHIN, || {
                        r.calls().len() == 1
                    })
                    .await?;
                    core.result(json!([call_entry(0, "response_received")]))
                        .await?;
                    core.confirm_exit();
                    let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
                    need!(ok_h(&answer), "the run did not complete");
                }
            }
            sound(&g, &r).await?;
            Ok(())
        })
        .await;
        let cleanup = settle_row(&rig, Some(&rec)).await;
        Report { policy, cleanup }
    }

    /// A core whose adapter's flush is still pending gets no new run (long-parallel-runs S4 d): it is Ready with free
    /// places, yet the next run goes to a new core and nothing more is offered to the first.
    async fn lifetime_row(cfg: &Configuration, rev: Rev) -> Report {
        let (first, second) = (Gate::default(), Gate::default());
        first.push(&[Take::All]);
        first.hold_flush(true);
        second.open();
        let rig = Rig(vec![first.clone(), second.clone()]);
        let (core, mut cores) = launch(vec![first.clone(), second.clone()]);
        let (recipient, rec) = recipient(Hold::Nothing);
        let (f, s, r) = (first.clone(), second.clone(), rec.clone());
        let policy = session_row(cfg, rev, recipient, core, |mut w| async move {
            w.ready().await;
            // The collection sweep at serve start comes first (server-scale S5).
            settled().await;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut one = cores.next().await?;
            one.hello().await?;
            eventually("run received, flush pending", WITHIN, || {
                f.tags() == (want(&["run"]), 0) && f.flush_polls() >= 1
            })
            .await?;
            one.started().await?;
            one.result_open(completed(json!(null), json!([]), json!([])))
                .await?;
            let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
            need!(ok_h(&answer), "the first run did not complete");
            // The first adapter is still inside its flush.
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut two = cores.next().await?;
            two.hello().await?;
            eventually("the second run on the new core", WITHIN, || {
                s.tags() == (want(&["run"]), 0)
            })
            .await?;
            two.result(json!([])).await?;
            two.confirm_exit();
            let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
            need!(ok_h(&answer), "the second run did not complete");
            need!(
                f.tags() == (want(&["run"]), 0) && f.polls() == 1 && f.flushed() == 0,
                "the unsettled core was offered more than its first run"
            );
            need!(
                cores.starts() == 2 && cores.killed() == 0,
                "the cores are not the first and one new one"
            );
            need!(
                f.rx_fault().is_none() && s.rx_fault().is_none() && r.sound(),
                "a peer or the recipient found a fault"
            );
            one.confirm_exit();
            Ok(())
        })
        .await;
        let cleanup = settle_row(&rig, Some(&rec)).await;
        Report { policy, cleanup }
    }

    // ------------------------------------------------------------- rows over the run itself

    /// One run driven by the public run entry with the test's own stop, so the stop lands at an exact edge. The
    /// run's real result is kept and checked; a panic, a cancellation or a timeout is a failure of its own.
    struct Direct {
        ctl: Arc<RunCtl>,
        task: Option<JoinHandle<Value>>,
        /// The run's own clock origin: no time passes between this and the task's first poll.
        t0: Instant,
    }

    impl Drop for Direct {
        fn drop(&mut self) {
            if let Some(task) = &self.task {
                task.abort();
            }
        }
    }

    impl Direct {
        fn start(
            cfg: &Configuration,
            core: CoreLaunch,
            modern: bool,
            before: impl FnOnce(&RunCtl),
        ) -> (Self, Arc<Recipient>) {
            let (recipient, rec) = recipient(Hold::Nothing);
            (Self::start_peer(cfg, core, modern, recipient, before), rec)
        }

        /// [`Self::start`] over a recipient the caller built (a scripted peer of either downstream revision).
        fn start_peer(
            cfg: &Configuration,
            core: CoreLaunch,
            modern: bool,
            recipient: Launch,
            before: impl FnOnce(&RunCtl),
        ) -> Self {
            let registration = cfg.registration();
            let principal = Principal { mode: Mode::G };
            let downstream = Arc::new(Downstream::new(
                registration.clone(),
                principal,
                Arc::new(FakeJob(Ok(()))),
                recipient,
            ));
            let env = Env {
                downstream,
                registration,
                principal,
                core: Arc::new(codemode_gateway::pool::Pool::new(core)),
            };
            let ctl = Arc::new(RunCtl::default());
            before(&ctl);
            let run_ctl = ctl.clone();
            let t0 = Instant::now();
            let task = tokio::spawn(async move {
                let result = run::run(env, "1+1".into(), modern, json!(1), run_ctl).await;
                serde_json::to_value(&result).unwrap_or(Value::Null)
            });
            Self {
                ctl,
                task: Some(task),
                t0,
            }
        }

        /// The run's real result, by the deadline: a timeout, a panic and a cancelled task are told apart.
        async fn join(&mut self, deadline: Instant) -> Result<Value, &'static str> {
            let Some(task) = self.task.as_mut() else {
                return Err("the run was already joined");
            };
            match timeout_at(deadline, task).await {
                Err(_) => Err("the run did not end within the bound"),
                Ok(Err(e)) => {
                    self.task = None;
                    Err(if e.is_panic() {
                        "the run panicked"
                    } else {
                        "the run task was cancelled"
                    })
                }
                Ok(Ok(result)) => {
                    self.task = None;
                    Ok(result)
                }
            }
        }

        /// A run that did not end is aborted, and the abort is observed.
        async fn dispose(&mut self) -> Row {
            let Some(mut task) = self.task.take() else {
                return Ok(());
            };
            task.abort();
            match timeout(WITHIN, &mut task).await {
                Ok(_) => Ok(()),
                Err(_) => Err("cleanup: the run task could not be stopped"),
            }
        }
    }

    fn gateway_code(v: &Value) -> Option<&str> {
        v["structuredContent"]["codemode"]["error"].as_str()
    }

    /// The Host envelope of the run's result follows its revision: a 2026-07-28 result says it is complete.
    fn envelope(v: &Value, modern: bool) -> bool {
        if modern {
            v["resultType"] == "complete"
        } else {
            v.get("resultType").is_none()
        }
    }

    /// The result is the failure form with this code, in the right envelope. A result with a run object is checked
    /// by the caller.
    fn failed_with(v: &Value, code: &str, modern: bool) -> bool {
        v["isError"] == true && gateway_code(v) == Some(code) && envelope(v, modern)
    }

    #[derive(Clone, Copy, Debug)]
    enum Why {
        User,
        Shutdown,
        Expiry,
    }

    #[derive(Clone, Copy, Debug)]
    enum Case {
        /// The stop is recorded before the run starts: zero creates.
        BeforeStart,
        /// A deliberately delayed positive: the first poll stays pending, then the whole run frame arrives.
        Delayed,
        /// A stop or the 60 s wait limit with zero bytes of run handed off: the frame is discarded for good and the
        /// core lives on.
        Zero(Why),
        /// A stop after n bytes of run: the frame is finished whole, then one cancel; a core silent from then on is
        /// left to the backstop.
        Prefix(Stop, usize),
        /// A stop after the whole run frame, flush pending: the flush completes, then one cancel.
        Full(Stop),
        /// The adapter fails after a prefix: closure, and the core's end after its drain.
        Broken,
    }

    async fn direct_row(cfg: &Configuration, modern: bool, case: Case) -> Report {
        let gate = Gate::default();
        match case {
            Case::Prefix(_, n) => gate.push(&[Take::Bytes(n)]),
            Case::Full(_) => {
                // Writes are willing from the start; only the flush of the run frame is held, so any cancel poll or
                // handoff before that flush settles is the writer's own ordering, not the adapter's refusal.
                gate.open();
                gate.hold_flush(true);
            }
            Case::Broken => gate.push(&[Take::Bytes(1), Take::Fail]),
            _ => {}
        }
        let rig = Rig(vec![gate.clone()]);
        let (core, cores) = launch(vec![gate.clone()]);
        let (mut d, rec) = Direct::start(cfg, core, modern, |ctl| {
            if matches!(case, Case::BeforeStart) {
                ctl.stop(Stop::User);
            }
        });
        let policy = direct_body(&mut d, cores, &gate, case, modern).await;
        let ended = d.dispose().await;
        let cleanup = match ended {
            Ok(()) => settle_row(&rig, Some(&rec)).await,
            Err(why) => Err(why),
        };
        Report { policy, cleanup }
    }

    async fn direct_body(
        d: &mut Direct,
        mut cores: Launched,
        gate: &Gate,
        case: Case,
        modern: bool,
    ) -> Row {
        if matches!(case, Case::BeforeStart) {
            let r = d.join(Instant::now() + WITHIN).await?;
            need!(
                failed_with(&r, "Cancelled", modern),
                "the stopped run did not end as a cancelled start"
            );
            need!(
                cores.starts() == 0 && gate.adapter_len() == 0,
                "a stop before the start still created a core"
            );
            return Ok(());
        }
        let mut core = cores.next().await?;
        core.hello().await?;
        // The run frame is offered between these two instants.
        let ready = Instant::now();
        eventually("run polled", WITHIN, || gate.polls() >= 1).await?;
        let polled = Instant::now();
        match case {
            Case::BeforeStart => {}
            Case::Delayed => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                need!(gate.adapter_len() == 0, "premise: bytes before the release");
                gate.open();
                eventually("run after the delay", WITHIN, || {
                    gate.tags() == (want(&["run"]), 0)
                })
                .await?;
                core.result(json!([])).await?;
                core.confirm_exit();
                let r = d.join(Instant::now() + WITHIN).await?;
                let run = &r["_meta"][RUN_KEY];
                need!(
                    r["isError"] != true
                        && envelope(&r, modern)
                        && run["status"] == "completed"
                        && run["calls"] == json!([]),
                    "the delayed run did not end as a completed run"
                );
            }
            Case::Zero(why) => {
                match why {
                    Why::User => d.ctl.stop(Stop::User),
                    Why::Shutdown => d.ctl.stop(Stop::Shutdown),
                    Why::Expiry => {
                        sleep_until(d.t0 + WORKER_WAIT + Duration::from_secs(1)).await;
                    }
                }
                settle().await;
                gate.release();
                settle().await;
                need!(
                    gate.adapter_len() == 0 && gate.tags() == (Vec::new(), 0),
                    "run bytes were handed off after the pre-run stop"
                );
                let r = d.join(Instant::now() + WITHIN).await?;
                let code = if matches!(why, Why::Expiry) {
                    "Busy"
                } else {
                    "Cancelled"
                };
                need!(
                    failed_with(&r, code, modern)
                        && r["structuredContent"]["codemode"].get("run").is_none(),
                    "the pre-run stop did not end as its pre-run outcome"
                );
                // A run that was never sent leaves its core usable for others.
                need!(
                    cores.killed() == 0 && !gate.closed(),
                    "the core was ended for a run it never had"
                );
            }
            Case::Prefix(stop, n) => {
                eventually("the prefix was handed off", WITHIN, || {
                    gate.tags() == (Vec::new(), n)
                })
                .await?;
                d.ctl.stop(stop);
                settle().await;
                need!(
                    gate.tags() == (Vec::new(), n),
                    "bytes were handed off by an unwilling adapter"
                );
                gate.release();
                let cancel = cancel_tag(stop);
                eventually("the whole run and the one cancel", WITHIN, || {
                    gate.tags() == (want(&["run", cancel]), 0)
                })
                .await?;
                settle().await;
                need!(
                    gate.tags() == (want(&["run", cancel]), 0),
                    "a second message followed the one cancel"
                );
                let bound = (ready + START_BOUND, polled + START_BOUND);
                let run = backstop_row(d, &cores, gate, bound, modern).await?;
                need!(run["calls"] == json!([]), "a call in a run that made none");
            }
            Case::Full(stop) => {
                eventually("run handed off, flush pending", WITHIN, || {
                    gate.tags() == (want(&["run"]), 0) && gate.flush_polls() >= 1
                })
                .await?;
                let run_frame = gate.frame(0).ok_or("the run frame is missing")?;
                let handed = gate.adapter_len();
                let (polls, flush_polls) = (gate.polls(), gate.flush_polls());
                d.ctl.stop(stop);
                // The writer's own registration of the stop: its pending flush is woken and polled again. A settle
                // delay alone proves nothing, so this wait is bounded and causal.
                eventually(
                    "the writer did not register the stop at its pending flush",
                    WITHIN,
                    || gate.flush_polls() > flush_polls,
                )
                .await?;
                // Pre-release: no cancel poll and no handoff while the original flush stays pending, with the
                // write gate open, the cancel queued and the stop registered.
                need!(
                    gate.polls() == polls && gate.adapter_len() == handed,
                    "a cancel was polled or handed off before the pending flush completed"
                );
                need!(
                    gate.tags() == (want(&["run"]), 0) && gate.flushed() == 0,
                    "a message was handed off before the pending flush completed"
                );
                need!(
                    cores.killed() == 0,
                    "the core was terminated before the flush completed"
                );
                // Only the flush is released: the cancel may follow it, and nothing else changes.
                gate.hold_flush(false);
                let reason = if stop == Stop::User {
                    "user"
                } else {
                    "shutdown"
                };
                let cancel = format!("cancel:{reason}");
                eventually("the one cancel after the flush", WITHIN, || {
                    gate.tags() == (want(&["run", cancel.as_str()]), 0)
                })
                .await?;
                need!(
                    gate.frame(0).as_ref() == Some(&run_frame),
                    "the run frame changed"
                );
                need!(
                    gate.frame(1)
                        .and_then(|f| serde_json::from_slice::<Value>(&f).ok())
                        == Some(json!({"type": "cancel", "run": 0, "reason": reason})),
                    "the cancel is not the one owed for the stop"
                );
                settle().await;
                need!(
                    gate.tags() == (want(&["run", cancel.as_str()]), 0),
                    "a second message followed the one cancel"
                );
                need!(cores.killed() == 0, "the core was terminated early");
                need!(
                    gate.flushed() >= 1,
                    "the original flush did not settle before the cancel"
                );
                core.result_raw(execution(
                    "cancelled",
                    Value::Null,
                    Value::Null,
                    "deferred",
                    json!([]),
                ))
                .await?;
                core.confirm_exit();
                let r = d.join(Instant::now() + WITHIN).await?;
                need!(
                    failed_with(&r, "Cancelled", modern)
                        && r["structuredContent"]["codemode"]["run"]["status"] == "cancelled",
                    "the stopped run did not end as the core's cancelled result"
                );
                need!(
                    gate.exit_how() == Some("confirmed"),
                    "the Gateway did not observe the confirmed exit"
                );
            }
            Case::Broken => {
                eventually("the adapter failed after a prefix", WITHIN, || {
                    gate.closed()
                })
                .await?;
                need!(
                    gate.adapter_len() == 1 && gate.tags() == (Vec::new(), 1),
                    "bytes followed the failed write"
                );
                // The run's own backstop to `started` comes before the failed writer's drain does (S6).
                let bound = (ready + START_BOUND, polled + START_BOUND);
                backstop_row(d, &cores, gate, bound, modern).await?;
            }
        }
        need!(
            gate.rx_fault().is_none(),
            "the receiving peer rejected a frame"
        );
        Ok(())
    }

    /// The tag of the one cancel a stop owes.
    fn cancel_tag(stop: Stop) -> &'static str {
        match stop {
            Stop::User => "cancel:user",
            Stop::Shutdown => "cancel:shutdown",
        }
    }

    /// The core is left silent until its bound, which falls between the two given instants: no termination until the
    /// instant before it, the Gateway has been waiting for the core's exit, and at the bound the run's real result is
    /// CleanupFailed with a run object (a Worker may have run it) and the one termination request. A separate outer
    /// wait absorbs the tick. Returns the run object.
    async fn backstop_row(
        d: &mut Direct,
        cores: &Launched,
        gate: &Gate,
        (from, to): (Instant, Instant),
        modern: bool,
    ) -> Result<Value, &'static str> {
        sleep_until(from - Duration::from_millis(1)).await;
        need!(
            cores.killed() == 0,
            "the core was terminated before the backstop"
        );
        need!(
            gate.exit_waited(),
            "the Gateway was not waiting for the core's exit"
        );
        let r = d.join(to + WITHIN).await?;
        let now = Instant::now();
        need!(
            from <= now && now <= to,
            "the run did not end at its backstop"
        );
        let run = &r["structuredContent"]["codemode"]["run"];
        need!(
            failed_with(&r, "CleanupFailed", modern)
                && run["status"] == "failed"
                && run["cleanup"] == "unknown",
            "the backstop did not end the run as CleanupFailed"
        );
        eventually(
            "the core was not terminated at the backstop",
            WITHIN,
            || cores.killed() == 1,
        )
        .await?;
        Ok(run.clone())
    }

    // ------------------------------------------------------------- RR2-F7: relay publication and stop cells
    //
    // The relay's counterpart of the Host cells: the tool_result frame is held at the controlled core stdin adapter
    // (Gate: pending at zero bytes, a prefix, all but the last byte, or whole with the flush pending), observed
    // there, then at most the scripted events are accepted by the guard (observed acceptance, as for the Host cells),
    // and only then is the adapter released. A G run keeps one downstream scope for the whole run, so a receive-cap
    // trip is reachable here in an ACTIVE scope, which the H routes cannot reach from integration scope.

    /// The relayed routes that send downstream: the tool and the reserved definition tool.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RRoute {
        Tool,
        Definition,
    }

    impl RRoute {
        /// The relayed search reads the catalog and sends nothing (server-scale S6), so no downstream event or stop
        /// orders against its result: the ordering cells cover the routes that send.
        const LIVE: [RRoute; 2] = [RRoute::Tool, RRoute::Definition];

        fn discovery(self) -> bool {
            self != RRoute::Tool
        }

        async fn call(self, core: &mut CorePeer, id: u64) -> Row {
            match self {
                RRoute::Tool => core.call(id, "synth", "echo", echo_args()).await,
                RRoute::Definition => {
                    core.call(
                        id,
                        "__codemode__",
                        "get_tool_definition",
                        json!({"server_id": "synth", "tool_id": "echo"}),
                    )
                    .await
                }
            }
        }

        /// The recipient's own count of this route's downstream requests.
        fn recipient(self, seen: &Seen) -> usize {
            if self == RRoute::Tool {
                seen.calls().len()
            } else {
                seen.lists()
            }
        }

        /// The relayed call's server and tool ids, as the Gateway's ledger names them.
        fn ids(self) -> (&'static str, &'static str) {
            match self {
                RRoute::Tool => ("synth", "echo"),
                RRoute::Definition => ("__codemode__", "get_tool_definition"),
            }
        }

        /// The downstream state a tool call's ledger entry carries: a discovery call carries none.
        fn kept(self, state: &'static str) -> Option<&'static str> {
            (!self.discovery()).then_some(state)
        }

        /// The Gateway's complete ledger entry of one relayed call (its identity, the state the core reported and the
        /// downstream sends it made: list requests for a discovery, tool calls for a tool): its receipt is kept
        /// whatever became of its result.
        fn entry(
            self,
            call_id: u64,
            core_state: &str,
            sends: u64,
            downstream: Option<&str>,
        ) -> Value {
            let (server, tool) = self.ids();
            let mut entry = json!({"call_id": call_id, "state": core_state,
                "route": if self.discovery() { "discovery" } else { "tool" },
                "server_id": server, "tool_id": tool,
                "metadata_sends": if self.discovery() { sends } else { 0 },
                "tool_sends": if self.discovery() { 0 } else { sends }});
            if let Some(state) = downstream {
                entry["downstream_state"] = json!(state);
            }
            entry
        }

        /// The complete outcome of this route, field by field, with nothing else in it: a tool carries its status and the
        /// error body; a discovery result is a Gateway-origin error result with no call state (always a received
        /// result). `limit` is the detail an applicable limit carries.
        fn outcome(self, status: &str, code: &str, limit: Option<Value>) -> Value {
            let mut body = gw_body(code);
            if self.discovery() {
                let mut inner = json!({"error": code});
                if let Some(limit) = limit {
                    inner["limit"] = limit;
                }
                json!({"status": "response_received", "result": {
                    "content": [{"type": "text", "text": body["message"]}],
                    "structuredContent": {"codemode": inner},
                    "isError": true,
                    "_meta": {codemode_gateway::result::ORIGIN_KEY: "gateway"}}})
            } else {
                if let Some(limit) = limit {
                    body["limit"] = limit;
                }
                json!({"status": status, "error": body})
            }
        }

        /// The complete classified outcome of a call that keeps its received state: a replacement of a prepared
        /// success or a failure of the received reply. A cap carries the receive limit with the bytes the arranged
        /// input made the scope read.
        fn classified_outcome(self, code: &str, observed: Option<u64>) -> Value {
            let limit =
                observed.map(|n| json!({"kind": "downstream_receive_bytes", "observed": n}));
            self.outcome("response_received", code, limit)
        }

        /// The complete refusal of a later call before any send, on a scope or binding that lost its authority: a
        /// tool is not_dispatched. The cap's refusal is the guard's own decision refusing a send, so it carries the
        /// sends limit one past the message cap, not the receive bytes again.
        fn refusal_outcome(self, code: &str) -> Value {
            let limit = (code == "ResourceLimitExceeded").then(
                || json!({"kind": "downstream_sends", "observed": u64::from(RUN_MESSAGES) + 1}),
            );
            self.outcome("not_dispatched", code, limit)
        }

        /// The complete outcome of a later call on a binding closed for the process, with nothing sent.
        fn unavailable_outcome(self) -> Value {
            self.refusal_outcome("ServerUnavailable")
        }

        /// The complete outcome of a call the peer fails as it initially does.
        fn initial_outcome(self) -> Value {
            self.classified_outcome(self.initial_code(), None)
        }

        /// The peer behavior that classifies this route's call as failed while the binding stays usable.
        fn initial_after(self) -> After {
            if self == RRoute::Tool {
                After::OriginReply
            } else {
                After::ListRpcError
            }
        }

        /// The code of that initially classified failure.
        fn initial_code(self) -> &'static str {
            if self == RRoute::Tool {
                "ProtocolError"
            } else {
                "DownstreamError"
            }
        }

        /// A plain relayed outcome of this route.
        fn plain(self, outcome: &Value) -> bool {
            let result = &outcome["result"];
            let received = outcome["status"] == "response_received"
                && outcome.get("error").is_none()
                && result["isError"] != true;
            received
                && match self {
                    RRoute::Tool => result["structuredContent"] == echo_args(),
                    RRoute::Definition => result["structuredContent"]["tool_id"] == "echo",
                }
        }
    }

    /// The adapter's script for the run frame (taken whole) and then the target result frame.
    fn hold_script(gate: &Gate, phase: Phase) {
        match phase {
            Phase::Zero => gate.push(&[Take::All]),
            Phase::First => gate.push(&[Take::All, Take::Bytes(1)]),
            Phase::AllButLast => gate.push(&[Take::All, Take::AllButOne]),
            Phase::Full => gate.open(),
        }
    }

    /// The result frame is held at the adapter as the phase says, observed there.
    async fn hold_ack(g: &Gate, phase: Phase) -> Row {
        match phase {
            Phase::Zero => {
                eventually("the result is pending at zero bytes", WITHIN, || {
                    g.polls() >= 2 && g.tags() == (want(&["run"]), 0)
                })
                .await
            }
            Phase::First => {
                eventually(
                    "one byte of the result is out and the rest pending",
                    WITHIN,
                    || g.tags() == (want(&["run"]), 1) && g.polls() >= 3,
                )
                .await
            }
            Phase::AllButLast => {
                eventually(
                    "all but the last byte is out and one byte pending",
                    WITHIN,
                    || {
                        let Some(full) = g.poll_len(1) else {
                            return false;
                        };
                        g.tags() == (want(&["run"]), full - 1)
                            && g.polls() >= 3
                            && g.poll_len(2) == Some(1)
                    },
                )
                .await
            }
            Phase::Full => {
                eventually(
                    "the result is out whole and its flush pending",
                    WITHIN,
                    || {
                        g.tags() == (want(&["run", "tool_result:0"]), 0)
                            && g.flush_polls() > g.flushed()
                    },
                )
                .await
            }
        }
    }

    /// Polls the held result once more, releasing nothing, and observes that poll.
    async fn poll_again(g: &Gate) -> Row {
        let n = g.polls();
        g.push(&[]);
        eventually("the held result was polled again", WITHIN, || g.polls() > n).await
    }

    async fn relay_change(ctl: &SynthCtl) -> Row {
        let n = ctl.event(&list_changed());
        eventually("the guard accepted the tools change", WITHIN, || {
            ctl.accepted(n)
        })
        .await
    }

    async fn relay_cap(ctl: &SynthCtl) -> Row {
        ctl.event(&pad(MIB - 32 * 1024));
        let n = ctl.event(&pad(64 * 1024));
        eventually(
            "the guard accepted both notifications that pass the receive cap",
            WITHIN,
            || ctl.accepted(n),
        )
        .await
    }

    async fn relay_close(ctl: &SynthCtl) -> Row {
        ctl.eof();
        eventually(
            "the guard's closed latch ended its synth writer",
            WITHIN,
            || ctl.closed(),
        )
        .await
    }

    /// Every byte the adapter accepted has reached the receiving peer, which found nothing wrong.
    async fn sound_gate(gate: &Gate) -> Row {
        eventually(
            "the receiving peer did not catch up with the adapter",
            WITHIN,
            || gate.received_all(),
        )
        .await?;
        need!(
            gate.rx_fault().is_none(),
            "the receiving peer rejected a frame"
        );
        Ok(())
    }

    /// The causes after a call or discovery already classified as failed on a usable binding.
    const R_PRIOR: [Cause; 3] = [
        Cause::FailedThenChange,
        Cause::FailedThenClose,
        Cause::FailedThenCap,
    ];

    const R_CAUSES: [Cause; 7] = [
        Cause::Nothing,
        Cause::Change,
        Cause::Close,
        Cause::Cap,
        Cause::ChangeThenClose,
        Cause::ChangeThenCap,
        Cause::CapThenChange,
    ];

    /// The fixed values of one relay cell: the Host and peer revisions, the route, where the first
    /// result is held and the one cause accepted while it is.
    #[derive(Clone, Copy)]
    struct RelayCase {
        rev: Rev,
        down: Down,
        route: RRoute,
        phase: Phase,
        cause: Cause,
    }

    /// One relay cell: the first call's result held at the adapter as the phase says, one cause accepted by the
    /// guard, the release, the exact frame and the Gateway's ledger, a second call in the same run (never allowed
    /// after a lost scope), and a fresh run, whose local admission is independent of the downstream binding. The
    /// first result is compared whole with its arranged form: the original success byte for byte, a classified
    /// replacement field by field with every byte the peer itself sent, and a failure classified before the hold (a
    /// lost discovery page, with the complete form of whatever code it carries, stable at every hold; a prior
    /// failure on a usable binding, with its fixed code). The second and the fresh result are compared whole as
    /// well: the original success with its call id, the exact refusal (field set, fixed text and limit detail), or
    /// the same exact prior failure.
    async fn relay_row(
        cfg: &Configuration,
        case: RelayCase,
        reference: &Arc<Mutex<Option<Vec<u8>>>>,
    ) -> Report {
        let RelayCase {
            rev,
            down,
            route,
            phase,
            cause,
        } = case;
        let (g1, g2) = (Gate::default(), Gate::default());
        hold_script(&g1, phase);
        g2.open();
        let rig = Rig(vec![g1.clone(), g2.clone()]);
        let (core, mut cores) = launch(vec![g1.clone(), g2.clone()]);
        let seen = Arc::new(Seen::default());
        let ctl = SynthCtl::new();
        // A prior failure is classified on a usable binding: one request, then the later cause.
        let after = if cause.prior_failure() {
            route.initial_after()
        } else {
            After::Nothing
        };
        let replacement = cause.replacement(route.discovery(), phase);
        let peer = synth_ctl_after(seen.clone(), after, down, ctl.clone());
        let (s, c, reference) = (seen.clone(), ctl.clone(), reference.clone());
        let (a, b) = (g1.clone(), g2.clone());
        let policy = session_row(cfg, rev, peer, core, |mut w| async move {
            w.ready().await;
            // The link's startup answers and the collection step's list belong to the collection sweep at serve start,
            // charged to no request (server-scale S5): the run's scope reads only what the peer sends after them.
            settled().await;
            let startup = c.sent_bytes();
            let base = route.recipient(&s);
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core = cores.next().await?;
            core.hello().await?;
            eventually("run received and flushed", WITHIN, || {
                a.tags() == (want(&["run"]), 0) && a.flushed() >= 1
            })
            .await?;
            if phase == Phase::Full {
                a.hold_flush(true);
            }
            core.started().await?;
            route.call(&mut core, 0).await?;
            hold_ack(&a, phase).await?;
            let first_sends = 1;
            need!(
                (route.recipient(&s) - base) as u64 == first_sends,
                "the recipient's receipts of the first call"
            );
            // The receive bytes the arranged input made the scope read, by the peer's own count of every byte it
            // sent after its startup answers, when the cap was accepted (the replacement is decided at the next poll,
            // with nothing more accepted).
            let mut observed = None;
            match cause {
                Cause::Nothing => {}
                Cause::Change => relay_change(&c).await?,
                Cause::Close => relay_close(&c).await?,
                Cause::Cap => {
                    relay_cap(&c).await?;
                    observed = Some(c.sent_bytes() - startup);
                }
                Cause::ChangeThenClose => {
                    relay_change(&c).await?;
                    poll_again(&a).await?;
                    relay_close(&c).await?;
                }
                Cause::ChangeThenCap => {
                    relay_change(&c).await?;
                    poll_again(&a).await?;
                    relay_cap(&c).await?;
                }
                Cause::CapThenChange => {
                    relay_cap(&c).await?;
                    observed = Some(c.sent_bytes() - startup);
                    poll_again(&a).await?;
                    relay_change(&c).await?;
                }
                // The failure was classified before the hold: each later cause is accepted by the guard, and the
                // held frame is polled once more after it.
                Cause::FailedThenChange => {
                    relay_change(&c).await?;
                    poll_again(&a).await?;
                }
                Cause::FailedThenClose => {
                    relay_close(&c).await?;
                    poll_again(&a).await?;
                }
                Cause::FailedThenCap => {
                    relay_cap(&c).await?;
                    observed = Some(c.sent_bytes() - startup);
                    poll_again(&a).await?;
                }
            }
            a.release();
            eventually("the first result is out whole", WITHIN, || {
                a.tags() == (want(&["run", "tool_result:0"]), 0)
            })
            .await?;
            sound_gate(&a).await?;
            let body = a.frame(1).ok_or("the first result is missing")?;
            let first: Value =
                serde_json::from_slice(&body).map_err(|_| "the first result is not JSON")?;
            let outcome = &first["outcome"];
            let frame =
                |outcome: Value| json!({"type": "tool_result", "run": 0, "call_id": 0, "outcome": outcome});
            match replacement {
                Some(code) => {
                    let limit = (code == "ResourceLimitExceeded").then_some(observed);
                    need!(
                        limit.is_none_or(|n| n.is_some()),
                        "the cap's receive bytes were not observed"
                    );
                    need!(
                        first == frame(route.classified_outcome(code, limit.flatten())),
                        "the result is not exactly the first classified failure"
                    );
                }
                None if cause.prior_failure() => {
                    need!(
                        first == frame(route.initial_outcome()),
                        "the result is not exactly the initial classified failure"
                    );
                }
                None => {
                    need!(route.plain(outcome), "the original result does not stand");
                    let known = reference.lock().unwrap().clone();
                    match known {
                        None => *reference.lock().unwrap() = Some(body.clone()),
                        Some(r) => need!(r == body, "the original result changed"),
                    }
                }
            }
            // A tools change is collected again beside the run (long-parallel-runs S4), in a list no run is charged.
            let relisted = u64::from(route.discovery() && cause.changed());
            need!(
                (route.recipient(&s) - base) as u64 == first_sends + relisted,
                "something was sent after the first result was held"
            );
            need!(
                s.cancels() == 0,
                "a cancellation reached the recipient after its reply was accepted"
            );

            // A second call in the same run: usable only while the scope still has its authority.
            route.call(&mut core, 1).await?;
            eventually("the second result is out", WITHIN, || {
                a.tags() == (want(&["run", "tool_result:0", "tool_result:1"]), 0)
            })
            .await?;
            sound_gate(&a).await?;
            let second: Value =
                serde_json::from_slice(&a.frame(2).ok_or("the second result is missing")?)
                    .map_err(|_| "the second result is not JSON")?;
            let outcome2 = &second["outcome"];
            let same_run = cause == Cause::Nothing;
            // A plain success is the route's own original success body (observed once, in the first row of the
            // route, and compared byte for byte at every hold) carrying the call id the row expects.
            let plain_frame = |call_id: u64| -> Result<Value, &'static str> {
                let body = reference.lock().unwrap().clone();
                let mut frame: Value =
                    serde_json::from_slice(&body.ok_or("no original success of this route")?)
                        .map_err(|_| "the original success is not JSON")?;
                frame["call_id"] = json!(call_id);
                Ok(frame)
            };
            if same_run {
                need!(route.plain(outcome2), "the second call in the same run");
                need!(
                    second == plain_frame(1)?,
                    "the second result is not exactly the original success of call 1"
                );
                need!(
                    (route.recipient(&s) - base) as u64 == first_sends + 1,
                    "the second receipt"
                );
            } else {
                // The complete refusal of the lost scope: a change or a closed binding is unavailable, a passed cap
                // is a sends limit; nothing else is in it.
                let code = if cause.changed() || cause.closed() {
                    "ServerUnavailable"
                } else {
                    "ResourceLimitExceeded"
                };
                // A closed binding is the lost server's alone (p4-server-registry S8); a change or a cap still refuses
                // the scope's later calls.
                let refused = if cause.closed() && !cause.changed() {
                    route.unavailable_outcome()
                } else {
                    route.refusal_outcome(code)
                };
                need!(
                    second == json!({"type": "tool_result", "run": 0, "call_id": 1, "outcome": refused}),
                    "the second call in the same run was not refused exactly on its lost scope"
                );
                need!(
                    (route.recipient(&s) - base) as u64 == first_sends + relisted,
                    "something was sent after the scope lost its authority"
                );
            }
            let state = |o: &Value| o["status"].as_str().unwrap_or("?").to_owned();
            core.result(json!([
                call_entry(0, &state(outcome)),
                call_entry(1, &state(outcome2))
            ]))
            .await?;
            core.confirm_exit();
            // The stand-in process is gone: its stdout closes with it, so the Gateway's reader sees the real end of
            // the stream and resolves its slot, which the fresh run's start below needs. A peer held open past this
            // point would be a silent source whose read stays unobserved and refuses the next start.
            drop(core);
            let answer = w.recv_within(LONG).await.ok_or("no Host answer")?;
            need!(ok_h(&answer), "the run did not complete");
            let run = run_ledger(&answer);
            need!(
                run["status"] == "completed" && run["cleanup"] == "deferred",
                "the outer run's status or cleanup changed"
            );
            let ledger_first = route.entry(
                0,
                &state(outcome),
                first_sends,
                route.kept("response_received"),
            );
            let ledger_second = if same_run {
                route.entry(1, &state(outcome2), 1, route.kept("response_received"))
            } else {
                route.entry(1, &state(outcome2), 0, route.kept("not_dispatched"))
            };
            need!(
                run["calls"] == json!([ledger_first, ledger_second]),
                "the Gateway's ledger does not match the two calls"
            );

            // A fresh run: local admission is independent of the downstream binding, which carries it only where
            // the cause leaves it usable.
            eventually(
                "the first run's adapter and output reader settled",
                WITHIN,
                || a.dropped() && a.with(|s| s.reader_dropped),
            )
            .await?;
            w.start_call("run_code", json!({"code": "1+1"})).await;
            let mut core2 = cores.next().await?;
            core2.hello().await?;
            eventually("the fresh run was received", WITHIN, || {
                b.tags().0.first().is_some_and(|t| t == "run")
            })
            .await?;
            core2.started().await?;
            let before = route.recipient(&s);
            route.call(&mut core2, 0).await?;
            eventually("the fresh run's result is out", WITHIN, || {
                b.tags().0.len() == 2
            })
            .await?;
            sound_gate(&b).await?;
            let third: Value =
                serde_json::from_slice(&b.frame(1).ok_or("the fresh result is missing")?)
                    .map_err(|_| "the fresh result is not JSON")?;
            let outcome3 = &third["outcome"];
            let usable = cause.fresh_usable();
            let fresh_frame =
                |outcome: Value| json!({"type": "tool_result", "run": 0, "call_id": 0, "outcome": outcome});
            if usable {
                if cause.prior_failure() {
                    // The peer still answers as it did: the same exact failure, on its own call and receipt.
                    need!(
                        third == fresh_frame(route.initial_outcome()),
                        "the fresh run's call did not fail exactly as the first call did"
                    );
                } else {
                    need!(
                        route.plain(outcome3),
                        "a fresh run on the usable connection"
                    );
                    // server-scale S4: after a connection that carried call 0 was replaced, the first result on
                    // the new one carries the restart key.
                    let mut want = plain_frame(0)?;
                    if route == RRoute::Tool && cause.restarts() {
                        want["outcome"]["result"]["_meta"]
                            [codemode_gateway::result::RESTARTED_KEY] = json!(true);
                    }
                    need!(
                        third == want,
                        "the fresh result is not exactly the original success of call 0"
                    );
                }
                need!(
                    route.recipient(&s) == before + 1,
                    "an additional independent receipt"
                );
            } else {
                need!(
                    third == fresh_frame(route.unavailable_outcome()),
                    "the fresh run on a binding that cannot carry it was not refused exactly"
                );
                need!(route.recipient(&s) == before, "nothing more was sent");
            }
            let ledger = vec![if usable {
                route.entry(0, &state(outcome3), 1, route.kept("response_received"))
            } else {
                route.entry(0, &state(outcome3), 0, route.kept("not_dispatched"))
            }];
            let states = vec![call_entry(0, &state(outcome3))];
            need!(
                cores.starts() == 2,
                "the fresh run's local admission depends on the downstream binding"
            );
            need!(
                s.starts() == 1 + u32::from(cause.restarts()),
                "a reconnect only after an exit"
            );
            need!(
                s.cancels() == 0,
                "a cancellation reached the recipient in the fresh run"
            );
            core2.result(json!(states)).await?;
            core2.confirm_exit();
            let answer2 = w
                .recv_within(LONG)
                .await
                .ok_or("no Host answer for the fresh run")?;
            need!(ok_h(&answer2), "the fresh run did not complete");
            let run2 = run_ledger(&answer2);
            need!(
                run2["status"] == "completed" && run2["cleanup"] == "deferred",
                "the fresh run's status or cleanup changed"
            );
            need!(
                run2["calls"] == json!(ledger),
                "the fresh run's ledger does not match its call"
            );
            Ok(())
        })
        .await;
        let cleanup = settle_row(&rig, None).await;
        Report { policy, cleanup }
    }

    /// A partly written first result is finished whole, a plain success still, with only `last` behind it.
    async fn finished_result(gate: &Gate, route: RRoute, last: &str) -> Row {
        let expected = want(&["run", "tool_result:0", last]);
        eventually(
            "the whole result and the one frame after it",
            WITHIN,
            || gate.tags() == (expected.clone(), 0),
        )
        .await?;
        settle().await;
        need!(
            gate.tags() == (expected, 0),
            "a second message followed the stop"
        );
        let body = gate.frame(1).ok_or("the first result is missing")?;
        let frame: Value =
            serde_json::from_slice(&body).map_err(|_| "the first result is not JSON")?;
        need!(route.plain(&frame["outcome"]), "the first result changed");
        Ok(())
    }

    /// The core ends the stopped run with its cancelled result, and the Gateway's own ledger still has the first
    /// call's receipt.
    async fn finish_cancelled(
        d: &mut Direct,
        core: &mut CorePeer,
        route: RRoute,
        modern: bool,
    ) -> Row {
        core.result_raw(execution(
            "cancelled",
            Value::Null,
            Value::Null,
            "deferred",
            json!([call_entry(0, "response_received")]),
        ))
        .await?;
        core.confirm_exit();
        let r = d.join(Instant::now() + WITHIN).await?;
        need!(
            failed_with(&r, "Cancelled", modern)
                && r["structuredContent"]["codemode"]["run"]["status"] == "cancelled",
            "the stopped run did not end as the core's cancelled result"
        );
        need!(
            r["structuredContent"]["codemode"]["run"]["calls"][0]
                == route.entry(0, "response_received", 1, route.kept("response_received")),
            "the Gateway's ledger lost the first call's receipt"
        );
        Ok(())
    }

    /// The fixed values of one direct stop cell.
    #[derive(Clone, Copy)]
    struct StopCase {
        modern: bool,
        down: Down,
        route: RRoute,
        phase: Phase,
        stop: Stop,
    }

    /// One run stopped directly through its RunCtl (user or shutdown; no Host session, guard or Host event is
    /// involved: the Host-dispatched stops are [`host_stop_row`]) while its first result is held at the adapter as the
    /// phase says: at zero bytes the result is discarded and the one cancel follows; after a prefix the
    /// remainder is written whole, then the one cancel, and a core silent from then on is left to the backstop; once
    /// whole the pending flush completes and then the one cancel follows. Never a second result, never a downstream
    /// send.
    async fn stop_row(cfg: &Configuration, case: StopCase) -> Report {
        let StopCase {
            modern,
            down,
            phase,
            ..
        } = case;
        let gate = Gate::default();
        hold_script(&gate, phase);
        let rig = Rig(vec![gate.clone()]);
        let (core, cores) = launch(vec![gate.clone()]);
        let seen = Arc::new(Seen::default());
        let mut d = Direct::start_peer(
            cfg,
            core,
            modern,
            synth_peer(seen.clone(), After::Nothing, down),
            |_| {},
        );
        let policy = stop_body(&mut d, cores, &gate, &seen, case).await;
        let ended = d.dispose().await;
        let cleanup = match ended {
            Ok(()) => settle_row(&rig, None).await,
            Err(why) => Err(why),
        };
        Report { policy, cleanup }
    }

    async fn stop_body(
        d: &mut Direct,
        mut cores: Launched,
        gate: &Gate,
        seen: &Seen,
        case: StopCase,
    ) -> Row {
        let StopCase {
            modern,
            route,
            phase,
            stop,
            ..
        } = case;
        let cancel = cancel_tag(stop);
        let mut core = cores.next().await?;
        core.hello().await?;
        eventually("run received and flushed", WITHIN, || {
            gate.tags() == (want(&["run"]), 0) && gate.flushed() >= 1
        })
        .await?;
        if phase == Phase::Full {
            gate.hold_flush(true);
        }
        core.started().await?;
        route.call(&mut core, 0).await?;
        hold_ack(gate, phase).await?;
        need!(route.recipient(seen) == 1, "the recipient's one receipt");
        let offset = gate.adapter_len();
        let partial = gate.tags().1;
        match phase {
            Phase::Zero => {
                d.ctl.stop(stop);
                settle().await;
                gate.release();
                eventually("the one cancel and no result", WITHIN, || {
                    gate.tags() == (want(&["run", cancel]), 0)
                })
                .await?;
                settle().await;
                need!(
                    gate.tags() == (want(&["run", cancel]), 0),
                    "a frame followed the cancel"
                );
                finish_cancelled(d, &mut core, route, modern).await?;
            }
            Phase::First | Phase::AllButLast => {
                let at = Instant::now();
                d.ctl.stop(stop);
                settle().await;
                need!(
                    gate.adapter_len() == offset && gate.tags() == (want(&["run"]), partial),
                    "bytes were handed off by an unwilling adapter"
                );
                gate.release();
                finished_result(gate, route, cancel).await?;
                let bound = at + START_BOUND;
                let run = backstop_row(d, &cores, gate, (bound, bound), modern).await?;
                let kept = route.kept("response_received");
                need!(
                    run["calls"]
                        == json!([route.entry(0, kept.unwrap_or("outcome_unknown"), 1, kept)]),
                    "the Gateway's ledger lost the first call's receipt"
                );
            }
            Phase::Full => {
                let flush_polls = gate.flush_polls();
                d.ctl.stop(stop);
                eventually(
                    "the writer did not register the stop at its pending flush",
                    WITHIN,
                    || gate.flush_polls() > flush_polls,
                )
                .await?;
                need!(
                    gate.tags() == (want(&["run", "tool_result:0"]), 0)
                        && gate.adapter_len() == offset,
                    "a frame was handed off before the pending flush completed"
                );
                gate.hold_flush(false);
                eventually("the one cancel after the flush", WITHIN, || {
                    gate.tags() == (want(&["run", "tool_result:0", cancel]), 0)
                })
                .await?;
                settle().await;
                need!(
                    gate.tags() == (want(&["run", "tool_result:0", cancel]), 0),
                    "a second message followed the one cancel"
                );
                finish_cancelled(d, &mut core, route, modern).await?;
            }
        }
        need!(
            route.recipient(seen) == 1,
            "something was sent downstream after the stop"
        );
        need!(
            gate.rx_fault().is_none(),
            "the receiving peer rejected a frame"
        );
        Ok(())
    }

    // ------------------------------------------------------------- RR2-F7: Host-dispatched relay stops
    //
    // The direct stop cells above end a run through its RunCtl and involve no Host session. These cells stop a real
    // run through the real guard instead: the Host's own cancellation of the run_code request, or the end of the
    // Host's input, each observed at the guard before the held result is released, at each hold of the first result.
    // The Host never receives a response for a cancelled run, and a session end writes nothing more, so the Gateway's
    // own ledger of a stopped run is observed only by the direct cells.

    /// How the Host stops the run through its session.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum HostStop {
        /// notifications/cancelled for the run_code request (a user stop).
        Cancel,
        /// The Host's input ends (a shutdown stop).
        End,
    }

    #[derive(Clone, Copy)]
    struct HostStopCase {
        rev: Rev,
        down: Down,
        route: RRoute,
        phase: Phase,
        event: HostStop,
    }

    /// The core ends the stopped run with its cancelled result.
    async fn core_cancelled(core: &mut CorePeer) -> Row {
        core.result_raw(execution(
            "cancelled",
            Value::Null,
            Value::Null,
            "deferred",
            json!([call_entry(0, "response_received")]),
        ))
        .await?;
        core.confirm_exit();
        Ok(())
    }

    /// One real session whose run is stopped by a Host event while its first result is held at the core adapter as
    /// the phase says: zero bytes: the result is discarded and the one last frame follows (a cancel for the Host's
    /// cancellation, the core's stop for the session's end, long-parallel-runs S6); a prefix: the remainder is written
    /// whole before it and the silent core is terminated at its bound; whole with its flush pending: the flush
    /// completes and then that frame follows. Never a second result, never a downstream send, and the
    /// Host sees no response of the cancelled run.
    async fn host_stop_row(cfg: &Configuration, case: HostStopCase) -> Report {
        let HostStopCase {
            rev, down, phase, ..
        } = case;
        let gate = Gate::default();
        hold_script(&gate, phase);
        let rig = Rig(vec![gate.clone()]);
        let (core, cores) = launch(vec![gate.clone()]);
        let seen = Arc::new(Seen::default());
        let peer = synth_peer(seen.clone(), After::Nothing, down);
        let (out, input) = (OutCtl::default(), Arc::new(ProbeCtl::default()));
        let (s, g) = (seen.clone(), gate.clone());
        let (o, i) = (out.clone(), input.clone());
        let slot: Arc<Mutex<Row>> = Arc::new(Mutex::new(Err("the script did not finish")));
        let put = slot.clone();
        let registration = cfg.registration();
        let profile = cfg.profile();
        let _ = session_with(
            &registration,
            profile,
            rev,
            peer,
            core,
            (&out, &input),
            |w| async move {
                *put.lock().unwrap() =
                    host_stop_body(w, cores, (&g, s.as_ref()), (&o, &i), case).await;
            },
        )
        .await;
        let policy = *slot.lock().unwrap();
        let cleanup = settle_row(&rig, None).await;
        Report { policy, cleanup }
    }

    async fn host_stop_body(
        mut w: Wire,
        mut cores: Launched,
        (gate, seen): (&Gate, &Seen),
        (out, input): (&OutCtl, &Arc<ProbeCtl>),
        case: HostStopCase,
    ) -> Row {
        let HostStopCase {
            route,
            phase,
            event,
            ..
        } = case;
        let last = match event {
            HostStop::Cancel => "cancel:user",
            HostStop::End => "stop:shutdown",
        };
        w.ready().await;
        // The collection step's list (server-scale S5) is no receipt of the run's.
        settled().await;
        let base = route.recipient(seen);
        let run_id = w.start_call("run_code", json!({"code": "1+1"})).await;
        let mut core = cores.next().await?;
        core.hello().await?;
        eventually("run received and flushed", WITHIN, || {
            gate.tags() == (want(&["run"]), 0) && gate.flushed() >= 1
        })
        .await?;
        if phase == Phase::Full {
            gate.hold_flush(true);
        }
        core.started().await?;
        route.call(&mut core, 0).await?;
        hold_ack(gate, phase).await?;
        need!(
            route.recipient(seen) - base == 1,
            "the recipient's one receipt"
        );
        let offset = gate.adapter_len();
        let partial = gate.tags().1;
        let flush_polls = gate.flush_polls();
        let before = Instant::now();
        // The Host's event, observed at the guard before anything is released: the dispatcher takes Host lines in
        // order and its channel holds one, so once the guard read past the second sentinel the cancel was handled;
        // the end is observed as the guard's writer dropping the Host output.
        let pings = match event {
            HostStop::Cancel => {
                w.cancel(run_id).await;
                let a = w.start_ping().await;
                let b = w.start_ping().await;
                let mark = w.sent();
                eventually(
                    "the Host guard handled the cancel and both sentinels",
                    WITHIN,
                    || input.consumed(mark),
                )
                .await?;
                Some((a, b))
            }
            HostStop::End => {
                w.end_input().await;
                eventually(
                    "the Host guard accepted the end and dropped the Host output",
                    WITHIN,
                    || out.dropped(),
                )
                .await?;
                None
            }
        };
        match phase {
            Phase::Zero => {
                settle().await;
                gate.release();
                eventually("the one last frame and no result", WITHIN, || {
                    gate.tags() == (want(&["run", last]), 0)
                })
                .await?;
                settle().await;
                need!(
                    gate.tags() == (want(&["run", last]), 0),
                    "a frame followed the last one"
                );
                core_cancelled(&mut core).await?;
            }
            Phase::First | Phase::AllButLast => {
                let accepted = Instant::now();
                settle().await;
                need!(
                    gate.adapter_len() == offset && gate.tags() == (want(&["run"]), partial),
                    "bytes were handed off by an unwilling adapter"
                );
                gate.release();
                finished_result(gate, route, last).await?;
                need!(
                    gate.exit_waited(),
                    "the Gateway was not waiting for the core's exit"
                );
                let bound = match event {
                    HostStop::Cancel => START_BOUND,
                    HostStop::End => DRAIN,
                };
                sleep_until(before + bound - Duration::from_millis(1)).await;
                need!(
                    cores.killed() == 0,
                    "the core was terminated before its bound"
                );
                sleep_until(accepted + bound + Duration::from_millis(1)).await;
                need!(
                    cores.killed() == 1,
                    "the core was not terminated at its bound"
                );
            }
            Phase::Full => {
                eventually(
                    "the writer did not register the stop at its pending flush",
                    WITHIN,
                    || gate.flush_polls() > flush_polls,
                )
                .await?;
                need!(
                    gate.tags() == (want(&["run", "tool_result:0"]), 0)
                        && gate.adapter_len() == offset,
                    "a frame was handed off before the pending flush completed"
                );
                gate.hold_flush(false);
                eventually("the one last frame after the flush", WITHIN, || {
                    gate.tags() == (want(&["run", "tool_result:0", last]), 0)
                })
                .await?;
                settle().await;
                need!(
                    gate.tags() == (want(&["run", "tool_result:0", last]), 0),
                    "a second message followed the last one"
                );
                core_cancelled(&mut core).await?;
            }
        }
        if let Some((a, b)) = pings {
            // The sentinels' answers, and then nothing: a cancelled run gets no response.
            let mut got = Vec::new();
            for _ in 0..2 {
                let answer = w
                    .recv_within(WITHIN)
                    .await
                    .ok_or("a sentinel answer is missing")?;
                got.push(answer["id"].clone());
            }
            got.sort_by_key(Value::as_u64);
            need!(
                got == [json!(a), json!(b)],
                "the Host's first answers are not the sentinels'"
            );
            need!(
                w.recv_within(Duration::from_secs(2)).await.is_none(),
                "the cancelled run produced a response"
            );
        }
        need!(
            route.recipient(seen) - base == 1,
            "something was sent downstream after the stop"
        );
        need!(
            seen.cancels() == 0,
            "a cancellation reached the recipient after its reply was accepted"
        );
        need!(
            gate.rx_fault().is_none(),
            "the receiving peer rejected a frame"
        );
        Ok(())
    }

    /// Every RR2-F7 relay publication cell: per Host revision and peer revision, three routes, four
    /// holds and four causes, plus three chained causes at the zero-byte hold, three causes after a call already
    /// classified as failed on a usable binding at the zero-byte and first-byte holds (for the search, its server left
    /// out), and for the search the four holds of a lost second page, which leaves its server out.
    /// The labels of what did not hold.
    pub async fn f7_relay_all() -> Vec<String> {
        let t = Root::new("rr2-f7-relay");
        let configs = f7_setups(&t);
        let mut out = Vec::new();
        let mut ran = 0u32;
        for (label, _, cfg) in &configs {
            for rev in [Rev::Legacy, Rev::Modern] {
                for down in [Down::V2025, Down::V2026] {
                    for route in RRoute::LIVE {
                        let reference = Arc::new(Mutex::new(None));
                        for phase in PHASES {
                            for cause in R_CAUSES.into_iter().chain(R_PRIOR) {
                                let chained = matches!(
                                    cause,
                                    Cause::ChangeThenClose
                                        | Cause::ChangeThenCap
                                        | Cause::CapThenChange
                                );
                                if chained && phase != Phase::Zero {
                                    continue;
                                }
                                // A prior failure is held at the zero-byte and the first-byte hold only.
                                if cause.prior_failure()
                                    && !matches!(phase, Phase::Zero | Phase::First)
                                {
                                    continue;
                                }
                                let tag = format!(
                                    "{label} {rev:?} {down:?} {route:?} {phase:?} {cause:?}"
                                );
                                let case = RelayCase {
                                    rev,
                                    down,
                                    route,
                                    phase,
                                    cause,
                                };
                                let report = relay_row(cfg, case, &reference).await;
                                ran += 1;
                                if let Err(why) = report.policy {
                                    out.push(format!("policy {tag}: {why}"));
                                }
                                if let Err(why) = report.cleanup {
                                    out.push(format!(
                                        "CLEANUP NOT OBSERVED {tag}: {why}; aggregate stopped after {ran} rows"
                                    ));
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
        }
        // 2 Host revisions x 2 peer revisions x [2 live routes x (4 phases x 4 causes + 3 chained) + 2 live routes x 2
        // phases x 3 causes after a prior failure] = 4 x (2 x 19 + 12).
        let expected = 2 * 2 * (2 * (4 * 4 + 3) + 2 * 2 * 3);
        if ran != expected {
            out.push(format!("ROW COUNT: {ran} rows ran, {expected} expected"));
        }
        out
    }

    /// Every RR2-F7 direct stop cell (RunCtl only, no Host session): both Host envelope revisions and peer
    /// revisions, the tool and both reserved discovery tools, four holds, and a user stop and a shutdown stop.
    pub async fn f7_stop_all() -> Vec<String> {
        let t = Root::new("rr2-f7-stop");
        let configs = f7_setups(&t);
        let mut out = Vec::new();
        let mut ran = 0u32;
        for (label, _, cfg) in &configs {
            for modern in [false, true] {
                for down in [Down::V2025, Down::V2026] {
                    for route in RRoute::LIVE {
                        for phase in PHASES {
                            for stop in [Stop::User, Stop::Shutdown] {
                                let tag = format!(
                                    "{label} modern={modern} {down:?} {route:?} {phase:?} {stop:?}"
                                );
                                let case = StopCase {
                                    modern,
                                    down,
                                    route,
                                    phase,
                                    stop,
                                };
                                let report = stop_row(cfg, case).await;
                                ran += 1;
                                if let Err(why) = report.policy {
                                    out.push(format!("policy {tag}: {why}"));
                                }
                                if let Err(why) = report.cleanup {
                                    out.push(format!(
                                        "CLEANUP NOT OBSERVED {tag}: {why}; aggregate stopped after {ran} rows"
                                    ));
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
        }
        // 2 envelope revisions x 2 peer revisions x 2 live routes x 4 phases x 2 stops.
        let expected = 2 * 2 * 2 * 4 * 2;
        if ran != expected {
            out.push(format!("ROW COUNT: {ran} rows ran, {expected} expected"));
        }
        out
    }

    /// Every RR2-F7 Host-dispatched stop cell: both Host revisions and peer revisions, three routes, four
    /// holds, and the Host's cancellation of the run and the end of the Host's input.
    pub async fn f7_host_stop_all() -> Vec<String> {
        let t = Root::new("rr2-f7-host-stop");
        let configs = f7_setups(&t);
        let mut out = Vec::new();
        let mut ran = 0u32;
        for (label, _, cfg) in &configs {
            for rev in [Rev::Legacy, Rev::Modern] {
                for down in [Down::V2025, Down::V2026] {
                    for route in RRoute::LIVE {
                        for phase in PHASES {
                            for event in [HostStop::Cancel, HostStop::End] {
                                let tag = format!(
                                    "{label} host={rev:?} {down:?} {route:?} {phase:?} {event:?}"
                                );
                                let case = HostStopCase {
                                    rev,
                                    down,
                                    route,
                                    phase,
                                    event,
                                };
                                let report = host_stop_row(cfg, case).await;
                                ran += 1;
                                if let Err(why) = report.policy {
                                    out.push(format!("policy {tag}: {why}"));
                                }
                                if let Err(why) = report.cleanup {
                                    out.push(format!(
                                        "CLEANUP NOT OBSERVED {tag}: {why}; aggregate stopped after {ran} rows"
                                    ));
                                    return out;
                                }
                            }
                        }
                    }
                }
            }
        }
        // 2 Host revisions x 2 peer revisions x 2 live routes x 4 phases x 2 Host events.
        let expected = 2 * 2 * 2 * 4 * 2;
        if ran != expected {
            out.push(format!("ROW COUNT: {ran} rows ran, {expected} expected"));
        }
        out
    }

    /// Every row for both Host revisions; the labels of what did not hold. A row's policy failure and its cleanup
    /// failure are reported apart, and an unobserved cleanup stops the aggregate. The rows of a completed aggregate:
    /// per Host revision (2 legit + 20 second-call + 6 terminal + 3 early + 1 unsettled) x 2 = 64, plus 11 Direct
    /// cases x 2 = 22.
    const ROWS: u32 = 86;

    pub async fn all() -> Vec<String> {
        let t = Root::new("order");
        // Only echo is authorized, the premise of every expected result here; the removed version 2 policy format had
        // its own rows, which went with it (p4-server-registry S9).
        let configs = [("listed", t.load(&t.policy("G", Some(ECHO))).unwrap())];
        let mut out = Vec::new();
        let mut ran = 0u32;
        macro_rules! record {
            ($label:expr, $report:expr) => {{
                let report: Report = $report;
                ran += 1;
                if let Err(why) = report.policy {
                    out.push(format!("policy {}: {why}", $label));
                }
                if let Err(why) = report.cleanup {
                    out.push(format!(
                        "CLEANUP NOT OBSERVED {}: {why}; aggregate stopped after {ran} rows",
                        $label
                    ));
                    return out;
                }
            }};
        }
        for (version, cfg) in &configs {
            for rev in [Rev::Legacy, Rev::Modern] {
                let tag = format!("{version} {rev:?}");
                let refs = Arc::new(Refs::default());
                for first in [First::Tool, First::Discovery] {
                    record!(
                        format!("{tag} legit {first:?}"),
                        legit_row(cfg, rev, first, &refs).await
                    );
                }
                for first in [First::Tool, First::Discovery] {
                    for point in [
                        Point::Queued,
                        Point::ZeroPoll,
                        Point::Prefix,
                        Point::Short,
                        Point::Pending,
                    ] {
                        for second in [Second::Next, Second::Skipped] {
                            let label = format!("{tag} second-call {second:?} {point:?} {first:?}");
                            record!(
                                label,
                                order_row(cfg, rev, point, first, second, &refs).await
                            );
                        }
                    }
                }
                // The whole terminal matrix: three result positions for each kind of first call.
                for (term, first) in [
                    (Term::Complete, First::Tool),
                    (Term::Complete, First::Discovery),
                    (Term::Prefix, First::Tool),
                    (Term::Prefix, First::Discovery),
                    (Term::ZeroPoll, First::Tool),
                    (Term::ZeroPoll, First::Discovery),
                ] {
                    let label = format!("{tag} terminal {term:?} {first:?}");
                    record!(label, terminal_row(cfg, rev, term, first, &refs).await);
                }
                for early in [Early::Zero, Early::Prefix, Early::Full] {
                    record!(
                        format!("{tag} early frames {early:?}"),
                        early_row(cfg, rev, early).await
                    );
                }
                record!(
                    format!("{tag} unsettled adapter"),
                    lifetime_row(cfg, rev).await
                );
            }
            for modern in [false, true] {
                let tag = format!("{version} modern={modern}");
                let cases = [
                    Case::BeforeStart,
                    Case::Delayed,
                    Case::Zero(Why::User),
                    Case::Zero(Why::Shutdown),
                    Case::Zero(Why::Expiry),
                    Case::Prefix(Stop::User, 1),
                    Case::Prefix(Stop::User, 4),
                    Case::Prefix(Stop::Shutdown, 1),
                    Case::Full(Stop::User),
                    Case::Full(Stop::Shutdown),
                    Case::Broken,
                ];
                for case in cases {
                    record!(
                        format!("{tag} direct {case:?}"),
                        direct_row(cfg, modern, case).await
                    );
                }
            }
        }
        // A completed aggregate has run exactly these rows; an aborted one returned above with its labels.
        if ran != ROWS {
            out.push(format!("ROW COUNT: {ran} rows ran, {ROWS} expected"));
        }
        out
    }
}

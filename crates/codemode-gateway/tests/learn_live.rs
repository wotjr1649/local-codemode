//! m4-learn-first-contact F2, F3: the Host side of the first live contact with the Learn endpoint, played over the stdin
//! and stdout of the built Gateway executable in an isolated test root. Ignored: run only on the owner's live
//! authority, one test with --exact, and only while the owner-placed marker file exists. The verdict is read from the
//! printed lines, never from the exit code of this test.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::settings::{Configuration, Host, Transport};
use codemode_gateway::start::HINT_VAR;
use serde_json::json;

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/install.rs"]
mod install;
use install::Install;

const MARKER: &str = ".local/learn-first-contact.authorized";
/// Mode H for claude-code with records, and the `learn` entry of p4-server-registry S10 registered (S14).
const SETTINGS: &str = r#"{"version":3,"hosts":{"claude-code":{"mode":"H"}},"record":true,"servers":{"learn":{"transport":"http","url":"https://learn.microsoft.com/api/mcp","allow":["microsoft_docs_search","microsoft_docs_fetch"]}}}"#;

fn repo_root() -> PathBuf {
    let root = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"))
}

/// The one builder of the Learn root, an `Install`: the fixed settings at the state root and the byte copies of the built
/// executables in `bin`. Returns the root and the Gateway copy's path. Used by the driver and by the doctor test.
fn learn_root(name: &str) -> (PrivateRoot, PathBuf) {
    let install = Install::new(name);
    install.write_settings(SETTINGS);
    let exe = install.gateway();
    (install.root, exe)
}

/// The zero-traffic start proof: `doctor --host claude-code` on the Learn root clears the start conditions of `serve`.
/// It never connects.
#[test]
fn learn_root_passes_doctor() {
    let (root, exe) = learn_root("learn-doctor");
    let out = bounded::run(
        &root,
        Command::new(&exe)
            .args(["doctor", "--host", "claude-code"])
            .env_remove(HINT_VAR)
            .env_remove("CLAUDE_PROJECT_DIR"),
        Instant::now() + Duration::from_secs(10),
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    let doctor: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doctor["root_found"], true);
    assert_eq!(doctor["settings_valid"], true);
    assert_eq!(doctor["mode"], "H");
    assert_eq!(doctor["servers"], 1);
    assert_eq!(doctor["servers_unresolved"], 0);
    // `doctor` reports counts only: the registry says the one server is the `learn` HTTP entry.
    let registry = Configuration::select(&root, Some(Host::ClaudeCode), None)
        .unwrap_or_else(|r| panic!("{}", r.line()))
        .registry(|_| None);
    let servers = registry.servers();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].id, "learn");
    assert!(matches!(servers[0].transport, Transport::Http { .. }));
}

/// Sends one JSON message to the Gateway's stdin as one line and flushes.
fn send(child: &mut Child, v: serde_json::Value) {
    let w = child.stdin.as_mut().unwrap();
    writeln!(w, "{v}").unwrap();
    w.flush().unwrap();
}

/// The first live contact: the background start at `serve` sends one `server/discover` (charged to no request), and the
/// Host's one `tools/list` makes the Gateway send the one downstream `tools/list` (p4-server-registry S14). No call of
/// a tool, no second request, no retry.
#[test]
#[ignore = "dials the real Learn endpoint; owner live authority and marker file only (m4-learn-first-contact)"]
fn learn_first_contact() {
    assert!(
        repo_root().join(MARKER).is_file(),
        "the owner-placed marker file is missing: no live authority"
    );

    // The isolated root of F3 in a private per-user directory: the shared builder of the doctor test.
    let (root, exe) = learn_root("learn-first-contact");

    let mut child = Command::new(&exe)
        .args(["serve", "--host", "claude-code"])
        .env_remove(HINT_VAR)
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Raised until the child's exit is positively observed: a root whose child was not observed to exit is preserved.
    root.uncertain.fetch_add(1, Ordering::SeqCst);
    let stdout = child.stdout.take().unwrap();
    let (tx, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });

    send(
        &mut child,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
    );
    let init = lines.recv_timeout(Duration::from_secs(10));
    let mut reply = None;
    if init.is_ok() {
        send(
            &mut child,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
        send(
            &mut child,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        );
        reply = lines.recv_timeout(Duration::from_secs(10)).ok();
    }
    match &reply {
        Some(line) => println!("tools/list reply: {line}"),
        None => println!("tools/list reply: none in time"),
    }

    // EOF, then the exit within five seconds, else the child is killed.
    child.stdin = None;
    let until = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            root.uncertain.fetch_sub(1, Ordering::SeqCst);
            break Some(s);
        }
        if Instant::now() >= until {
            let _ = child.kill();
            if child.wait().is_ok() {
                root.uncertain.fetch_sub(1, Ordering::SeqCst);
            }
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };
    match status {
        Some(s) => println!("gateway exit: {s}"),
        None => println!("gateway exit: none in time, killed"),
    }

    // The one Record file the Gateway published, after it exited.
    let records = root.join("records");
    let files: Vec<PathBuf> = std::fs::read_dir(&records)
        .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    match files.as_slice() {
        [one] => println!(
            "record: {}",
            std::fs::read_to_string(one).unwrap_or_default()
        ),
        other => println!("record: observation failure, {} files", other.len()),
    }

    assert!(init.is_ok(), "no initialize reply in time");
    assert!(reply.is_some(), "no tools/list reply in time");
    assert!(status.is_some(), "the Gateway did not exit in time");
}

//! m4-learn-first-contact F2, F3: the Host side of the first live contact with the Learn endpoint, played over the stdin
//! and stdout of the built Gateway executable in an isolated test root. Ignored: run only on the owner's live
//! authority, one test with --exact, and only while the owner-placed marker file exists. The verdict is read from the
//! printed lines, never from the exit code of this test.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::start::HINT_VAR;
use serde_json::json;

const GATEWAY_EXE: &str = "codemode-gateway.exe";
const MARKER: &str = ".local/learn-first-contact.authorized";
const SETTINGS: &str = r#"{"version":2,"user":["learn-search"],"hosts":{"codex":["learn-search"],"claude-code":["learn-search"]},"profiles":{"h":{"host":"claude-code","mode":"H","record":true,"allow":["learn-search"]}},"servers":[{"server_id":"learn","allow":["learn-search"]}]}"#;

fn repo_root() -> PathBuf {
    let root = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"))
}

/// Sends one JSON message to the Gateway's stdin as one line and flushes.
fn send(child: &mut Child, v: serde_json::Value) {
    let w = child.stdin.as_mut().unwrap();
    writeln!(w, "{v}").unwrap();
    w.flush().unwrap();
}

/// The first live contact: one `tools/list` of the Host, so one `server/discover` and then the `tools/list` of the
/// same request go to the Learn endpoint. No call of a tool, no second request, no retry.
#[test]
#[ignore = "dials the real Learn endpoint; owner live authority and marker file only (m4-learn-first-contact)"]
fn learn_first_contact() {
    assert!(
        repo_root().join(MARKER).is_file(),
        "the owner-placed marker file is missing: no live authority"
    );
    let repo = repo_root();

    // The isolated root of F3: the executable's own layout, the fixed settings and nothing else.
    let root = repo.join("target/gateway/test-roots/learn-first-contact");
    assert!(!root.exists(), "the test root already exists: not started");
    let dir = root.join(r"target\gateway\x86_64-pc-windows-msvc\debug");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(root.join(r".local\config")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    std::fs::write(root.join(r".local\config\gateway.json"), SETTINGS).unwrap();
    let exe = dir.join(GATEWAY_EXE);
    std::fs::copy(env!("CARGO_BIN_EXE_codemode-gateway"), &exe).unwrap();

    let mut child = Command::new(&exe)
        .args(["serve", "--profile", "h"])
        .env_remove(HINT_VAR)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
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
            break Some(s);
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };
    match status {
        Some(s) => println!("gateway exit: {s}"),
        None => println!("gateway exit: none in time, killed"),
    }

    // The one Record file the Gateway published, after it exited.
    let records = root.join(r".local\gateway\records");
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

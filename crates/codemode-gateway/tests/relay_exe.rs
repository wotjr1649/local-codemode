//! m2-run-code AC-3, AC-13: the Gateway executable and the Release core in one test root (R2 layouts), with synthetic
//! settings. Ignored: run only on the owner's instruction, one test at a time with --exact; it starts the real core,
//! which refuses a non-fixture before any latch, probe or spawn and refuses every run while a run lock exists.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::downstream::SYNTH_EXE;
use codemode_gateway::run::{CORE_EXE, core_path};
use codemode_gateway::start::HINT_VAR;
use serde_json::{Value, json};

const GATEWAY_EXE: &str = "codemode-gateway.exe";
const SETTINGS: &str = r#"{"version":1,"profiles":{"cc-g":{"mode":"G","host":"claude-code","record":false}},"servers":[{"server_id":"synth","allow":["echo"]}]}"#;
const RUN: &str = "0123456789abcdef0123456789abcdef";

fn repo_root() -> PathBuf {
    let root = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"))
}

/// A fixture as its Git blob text (LF), as R1 requires.
fn fixture(dir: &str, name: &str) -> String {
    let path = repo_root().join(format!(
        "crates/codemode-cli/tests/fixtures/{dir}/{name}.js"
    ));
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// A running Gateway process playing the Host side over its stdin and stdout.
struct Gw {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

impl Gw {
    fn start(exe: &Path, profile: &str) -> Self {
        let mut child = Command::new(exe)
            .args(["serve", "--profile", profile])
            .env_remove(HINT_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut gw = Self {
            child,
            stdin,
            lines,
            next: 2,
        };
        gw.send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
        );
        assert_eq!(gw.recv(Duration::from_secs(10))["id"], 1);
        gw.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        gw
    }

    fn send(&mut self, v: Value) {
        let w = self.stdin.as_mut().unwrap();
        writeln!(w, "{v}").unwrap();
        w.flush().unwrap();
    }

    fn recv(&self, wait: Duration) -> Value {
        let line = self.lines.recv_timeout(wait).expect("a response in time");
        serde_json::from_str(&line).unwrap()
    }

    /// Sends run_code with `code`; returns the request id.
    fn start_run(&mut self, code: &str) -> u64 {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "run_code", "arguments": {"code": code}}}));
        id
    }

    /// The result of one run, within the 26 s backstop plus a margin.
    fn run(&mut self, code: &str) -> Value {
        let id = self.start_run(code);
        let r = self.recv(Duration::from_secs(31));
        assert_eq!(r["id"], json!(id));
        r["result"].clone()
    }

    /// Closes stdin and waits up to `wait` for the exit.
    fn close(mut self, wait: Duration) {
        self.stdin = None;
        let until = Instant::now() + wait;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until, "the Gateway did not exit in time");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn codemode(result: &Value) -> &Value {
    &result["structuredContent"]["codemode"]
}

/// target/gateway/test-roots/<case>/ holding Cargo.toml, .local/config/gateway.json, the Gateway and synth copies at
/// the Gateway layout and the Release core at its R2 path.
fn test_root(case: &str) -> (PathBuf, PathBuf) {
    let repo = repo_root();
    let built_synth = repo
        .join("target/gateway/x86_64-pc-windows-msvc/debug")
        .join(SYNTH_EXE);
    let built_core = core_path(&repo);
    assert!(
        built_synth.is_file() && built_core.is_file(),
        "build synth and the Release core first"
    );
    let root = repo.join("target/gateway/test-roots").join(case);
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join(r"target\gateway\x86_64-pc-windows-msvc\debug");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(root.join(r".local\config")).unwrap();
    std::fs::create_dir_all(root.join(r".local\runs")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    std::fs::write(root.join(r".local\config\gateway.json"), SETTINGS).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_codemode-gateway"),
        dir.join(GATEWAY_EXE),
    )
    .unwrap();
    std::fs::copy(&built_synth, dir.join(SYNTH_EXE)).unwrap();
    let core = core_path(&root);
    std::fs::create_dir_all(core.parent().unwrap()).unwrap();
    std::fs::copy(&built_core, &core).unwrap();
    assert!(core.ends_with(CORE_EXE));
    (root, dir.join(GATEWAY_EXE))
}

/// AC-3: hello and run between the executables; a non-fixture is the core's `rejected` result with no call.
#[test]
#[ignore = "starts the real core executable; owner instruction only (m2-run-code AC-3)"]
fn handshake_between_executables() {
    let (root, gateway) = test_root("relay-exe-handshake");
    let mut gw = Gw::start(&gateway, "cc-g");
    let r = gw.run("1+1");
    assert_eq!(r["isError"], true, "{r}");
    let run = &codemode(&r)["run"];
    assert_eq!(codemode(&r)["error"], "InvalidRequest");
    assert_eq!(
        (&run["status"], &run["cleanup"]),
        (&json!("rejected"), &json!("unknown"))
    );
    assert_eq!(run["error"]["stage"], "Validated");
    assert_eq!(run["calls"], json!([]));
    gw.close(Duration::from_secs(5));
    std::fs::remove_dir_all(root).unwrap();
}

/// AC-13: a planted run lock (a synthetic ended owner) refuses a fresh Gateway `run_code` and `codemode run-code`
/// with CleanupFailed before any probe, and the lock stays.
#[test]
#[ignore = "starts the real core executable; owner instruction only (m2-run-code AC-13)"]
fn run_lock_refuses_after_restart() {
    let (root, gateway) = test_root("relay-exe-run-lock");
    let lock = root.join(format!(r".local\runs\cleanup-uncertain.relay-{RUN}"));
    std::fs::write(&lock, format!("{RUN}\tUnknown\t1\t4294967294\t1\n")).unwrap();
    for _ in 0..2 {
        let mut gw = Gw::start(&gateway, "cc-g");
        let r = gw.run(&fixture("relay", "g-echo"));
        assert_eq!(codemode(&r)["error"], "CleanupFailed", "{r}");
        assert_eq!(codemode(&r)["run"]["calls"], json!([]));
        gw.close(Duration::from_secs(5));
    }
    let echo = repo_root().join("crates/codemode-cli/tests/fixtures/run-code/echo.js");
    let out = Command::new(core_path(&root))
        .args(["run-code", "--code"])
        .arg(echo)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("CleanupFailed"));
    assert!(lock.is_file(), "only the owner removes a run lock");
    std::fs::remove_dir_all(root).unwrap();
}

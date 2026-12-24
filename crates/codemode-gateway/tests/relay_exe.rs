//! m2-run-code AC-3, AC-13 and p2-core-install K7: the Gateway executable, the Release core and the Release Worker in
//! one test root (R2 layouts), with synthetic settings. Ignored: run only on the owner's instruction, one test at a
//! time with --exact; it starts the real core, which admits valid code and runs it in a Worker, refuses every run while a
//! blocking run lock exists and releases an ended lock whose run directory is absent. Build both workspaces' Release
//! first. Only the refusal needs no MXC.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::result::RUN_KEY;
use codemode_gateway::run::{CORE_EXE, PRERUN_END, core_path};
use codemode_gateway::start::HINT_VAR;
use serde_json::{Value, json};

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/install.rs"]
mod install;
use install::Install;

const RUN: &str = "0123456789abcdef0123456789abcdef";
const WORKER_EXE: &str = "codemode-worker.exe";
/// The session's end bound (long-parallel-runs S6) plus a margin.
const CLOSE: Duration = PRERUN_END.saturating_add(Duration::from_secs(5));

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
    fn start(exe: &Path) -> Self {
        let mut child = Command::new(exe)
            .args(["serve", "--host", "claude-code"])
            .env_remove(HINT_VAR)
            .env_remove("CLAUDE_PROJECT_DIR")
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

    /// The result of one quick run, within a bound it never reaches.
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

/// A panic too ends the session and waits for the Gateway: a test process that ended first would kill it, its core and
/// its Worker in the middle of their cleanup.
impl Drop for Gw {
    fn drop(&mut self) {
        self.stdin = None;
        let until = Instant::now() + CLOSE;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < until {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn codemode(result: &Value) -> &Value {
    &result["structuredContent"]["codemode"]
}

/// A Release executable Cargo built, at the repository's own target directory.
fn built(name: &str) -> PathBuf {
    let path = repo_root()
        .join(r"target\x86_64-pc-windows-msvc\release")
        .join(name);
    assert!(path.is_file(), "build the Release {name} first");
    path
}

/// An `Install` holding the synthetic settings (mode G for claude-code, no records, its synth copy registered by its
/// absolute path with `echo` allowed) and the Release core and Worker copied next to the Gateway; returns it with the
/// Gateway copy's path. The core and the Worker derive their state root (`install.root`) from `bin`.
fn test_root(case: &str) -> (Install, PathBuf) {
    let install = Install::new(case);
    let settings = json!({"version": 3, "hosts": {"claude-code": {"mode": "G"}}, "record": false,
        "servers": {"synth": {"transport": "stdio", "command": install.synth(), "allow": ["echo", "slow"]}}});
    install.write_settings(settings.to_string());
    let core = core_path(&install.bin);
    std::fs::copy(built(CORE_EXE), &core).unwrap();
    assert!(core.ends_with(CORE_EXE));
    std::fs::copy(built(WORKER_EXE), install.bin.join(WORKER_EXE)).unwrap();
    let gateway = install.gateway();
    (install, gateway)
}

/// Plants the relay run lock of a synthetic ended owner (no process has this ID and creation time) in the install's
/// `runs`, creating it; returns the lock path.
fn plant_ended_lock(install: &Install) -> PathBuf {
    let runs = install.root.join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let lock = runs.join(format!("cleanup-uncertain.relay-{RUN}"));
    std::fs::write(&lock, format!("{RUN}\tUnknown\t1\t4294967294\t1\n")).unwrap();
    lock
}

/// AC-3: hello and run between the executables; any code is admitted and `1+1` completes with value 2.
#[test]
#[ignore = "starts the real core and Worker (MXC); owner instruction only (m2-run-code AC-3)"]
fn handshake_between_executables() {
    let (root, gateway) = test_root("relay-exe-handshake");
    let mut gw = Gw::start(&gateway);
    let r = gw.run("1+1");
    assert!(r.get("isError").is_none(), "{r}");
    let run = &r["_meta"][RUN_KEY];
    assert_eq!(
        (&run["status"], &run["cleanup"]),
        (&json!("completed"), &json!("deferred"))
    );
    assert_eq!(r["structuredContent"]["value"], json!(2));
    assert_eq!(run["calls"], json!([]));
    gw.close(CLOSE);
    drop(root);
}

/// long-parallel-runs join: two scripts at once on one Gateway, whose calls wait for each other and are answered
/// newest first; each gets back its own token.
#[test]
#[ignore = "starts the real core and Worker (MXC); owner instruction only (long-parallel-runs join)"]
fn two_crossed_scripts_get_their_own_replies() {
    let (root, gateway) = test_root("relay-exe-crossed");
    let mut gw = Gw::start(&gateway);
    let code = |token: u32| {
        format!(
            r#"const met = await tools.call("synth", "slow", {{ meet: 2, ms: 10000 }});
const echoed = await tools.call("synth", "echo", {{ token: {token} }});
({{ met: met.isError !== true, token: echoed.structuredContent.token }});"#
        )
    };
    let mut open = vec![(gw.start_run(&code(1)), 1), (gw.start_run(&code(2)), 2)];
    while !open.is_empty() {
        let r = gw.recv(Duration::from_secs(60));
        let at = open.iter().position(|(id, _)| r["id"] == json!(id));
        let (_, token) = open.remove(at.expect("a response of one of the two runs"));
        assert!(r["result"].get("isError").is_none(), "{r}");
        assert_eq!(
            r["result"]["structuredContent"]["value"],
            json!({"met": true, "token": token}),
            "{r}"
        );
    }
    gw.close(CLOSE);
    drop(root);
}

/// K7: a planted relay run lock whose owner has ended and whose `<root>\runs\<RUN_ID>` directory is absent is released
/// at the next run: the run completes and, after the session's end, no lock name is left.
#[test]
#[ignore = "starts the real core and Worker (MXC); owner instruction only (p2-core-install K7)"]
fn ended_lock_without_run_dir_is_released() {
    let (root, gateway) = test_root("relay-exe-lock-free");
    let lock = plant_ended_lock(&root);
    let mut gw = Gw::start(&gateway);
    let r = gw.run(&fixture("relay", "g-echo"));
    assert!(r.get("isError").is_none(), "{r}");
    let run = &r["_meta"][RUN_KEY];
    assert_eq!(
        (&run["status"], &run["cleanup"]),
        (&json!("completed"), &json!("deferred")),
        "{r}"
    );
    gw.close(CLOSE);
    assert!(
        !lock.exists(),
        "the ended lock without a directory is released"
    );
    let left: Vec<String> = std::fs::read_dir(root.root.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("cleanup-uncertain"))
        .collect();
    assert!(left.is_empty(), "no lock name is left: {left:?}");
}

/// K7 (AC-13): a planted relay run lock whose owner has ended and whose run directory is present stays, and a fresh
/// Gateway `run_code` and `codemode run-code` refuse with CleanupFailed before any probe. The directory holds a file
/// besides a deny list, so the start's orphan cleanup keeps it.
#[test]
#[ignore = "starts the real core executable, no Worker or MXC; owner instruction only (p2-core-install K7, m2-run-code AC-13)"]
fn ended_lock_with_run_dir_stays_and_refuses() {
    let (root, gateway) = test_root("relay-exe-lock-stays");
    let lock = plant_ended_lock(&root);
    let run_dir = root.root.join("runs").join(RUN);
    std::fs::create_dir(&run_dir).unwrap();
    std::fs::write(run_dir.join("keep.txt"), "x").unwrap();
    for _ in 0..2 {
        let mut gw = Gw::start(&gateway);
        let r = gw.run(&fixture("relay", "g-echo"));
        assert_eq!(codemode(&r)["error"], "CleanupFailed", "{r}");
        // The core has no Worker: the run was never sent to it.
        assert!(codemode(&r)["run"].is_null(), "{r}");
        gw.close(CLOSE);
    }
    let echo = repo_root().join("crates/codemode-cli/tests/fixtures/run-code/echo.js");
    let out = Command::new(core_path(&root.bin))
        .args(["run-code", "--code"])
        .arg(echo)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("CleanupFailed"));
    assert!(lock.is_file(), "only the owner removes a blocking run lock");
    assert!(
        run_dir.is_dir(),
        "the run directory is not deleted by the rule"
    );
    // The planted state is this test's own: remove it so the root can be removed. A failed assertion above keeps it.
    std::fs::remove_dir_all(&run_dir).unwrap();
    std::fs::remove_file(&lock).unwrap();
}

//! AC-10 child supervision: disposable Gateway processes run from test roots laid out as R2 requires, each with its own
//! synth copy, so a synth process is identified by its executable path. Every wait is finite, and every case leaves no
//! process and removes its root. The Job failure path runs in-process through the Job provider seam.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use codemode_gateway::downstream::{Launch, SYNTH_EXE};
use codemode_gateway::guard::SessionEnd;
use codemode_gateway::job::{FakeJob, JobError, JobProvider, UncontainedJob};
use codemode_gateway::record::{self, HostCategory, JobResult, Record, Revision};
use codemode_gateway::server;
use codemode_gateway::settings::{Mode, Settings};
use codemode_gateway::start::{HINT_VAR, HintResult, StartError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, duplex};

const GATEWAY_EXE: &str = "codemode-gateway.exe";
const SETTINGS: &str = r#"{"version":1,"profiles":{"cc-h":{"mode":"H","host":"claude-code","record":true}},"servers":[{"server_id":"synth","allow":["echo"]}]}"#;
/// R6: the Gateway exits within 5 s of the session end; synth is gone within 6 s in every case (AC-10).
const EXIT_LIMIT: Duration = Duration::from_secs(5);
const SYNTH_GONE: Duration = Duration::from_secs(6);

/// target/gateway/test-roots/<case>/ holding Cargo.toml, .local/config/gateway.json and both executables.
struct Root {
    root: PathBuf,
    dir: PathBuf,
}

impl Root {
    fn new(case: &str) -> Self {
        let gateway = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway");
        let built_synth = gateway.join("x86_64-pc-windows-msvc/debug").join(SYNTH_EXE);
        assert!(built_synth.is_file(), "build the workspace first");
        let base = std::fs::canonicalize(&gateway).unwrap().join("test-roots");
        let root = PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\")).join(case);
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(r"target\gateway\x86_64-pc-windows-msvc\debug");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join(r".local\config")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        std::fs::write(root.join(r".local\config\gateway.json"), SETTINGS).unwrap();
        std::fs::copy(
            env!("CARGO_BIN_EXE_codemode-gateway"),
            dir.join(GATEWAY_EXE),
        )
        .unwrap();
        std::fs::copy(&built_synth, dir.join(SYNTH_EXE)).unwrap();
        Self { root, dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(self.dir.join(GATEWAY_EXE));
        c.args(args)
            .env_remove(HINT_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// PIDs of running synth processes started from this root's copy (process identity by executable path).
    fn synth_pids(&self) -> Vec<u32> {
        let exe = self.dir.join(SYNTH_EXE);
        let script = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='{SYNTH_EXE}'\" | Where-Object {{ $_.ExecutablePath -eq '{}' }} | ForEach-Object {{ $_.ProcessId }}",
            exe.display()
        );
        let out = Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(Stdio::null())
            .output()
            .expect("pwsh runs");
        assert!(out.status.success(), "process query failed");
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect()
    }

    fn assert_synth_gone(&self) {
        let until = Instant::now() + SYNTH_GONE;
        while !self.synth_pids().is_empty() {
            assert!(Instant::now() < until, "synth still runs after 6 s");
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn records(&self) -> Vec<PathBuf> {
        std::fs::read_dir(record::runs_dir(&self.root))
            .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        for _ in 0..50 {
            if std::fs::remove_dir_all(&self.root).is_ok() || !self.root.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// A running Gateway process playing the Host side over its stdin and stdout.
struct Gw {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Gw {
    fn serve(root: &Root) -> Self {
        let mut child = root
            .command(&["serve", "--profile", "cc-h"])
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

    fn initialize(&mut self) {
        self.send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
        );
        assert_eq!(self.recv()["result"]["protocolVersion"], "2025-11-25");
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call(&mut self, id: u64) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"n": id}}}));
        let r = self.recv();
        assert_eq!(r["id"], json!(id));
        r
    }

    /// The exit code, which must come within the R6 limit.
    fn exit_within_limit(&mut self) -> i32 {
        let until = Instant::now() + EXIT_LIMIT;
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

impl Drop for Gw {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A successful echo from the executable is also the positive containment evidence: serve uses SelfJob, whose check
/// (IsProcessInJob on the Gateway's own Job handle) must hold the child, or the call fails closed.
fn echoed(r: &Value) {
    assert_eq!(r["result"]["structuredContent"], json!({"n": 2}), "{r}");
}

#[test]
fn host_eof_shuts_down_writes_the_record_and_doctor_reads_it() {
    let root = Root::new("lc-eof");
    let mut gw = Gw::serve(&root);
    gw.initialize();
    echoed(&gw.call(2));
    assert_eq!(root.synth_pids().len(), 1);
    drop(gw.stdin.take());
    assert_eq!(gw.exit_within_limit(), 0);
    root.assert_synth_gone();

    let records = root.records();
    assert_eq!(records.len(), 1);
    let rec = record::read(&records[0]).expect("a valid record");
    assert_eq!(
        (rec.profile.as_str(), rec.mode, rec.host, rec.job),
        ("cc-h", Mode::H, HostCategory::ClaudeCode, JobResult::Ok)
    );
    assert_eq!(rec.host_revision, Revision::V20251125);
    assert_eq!(rec.synth_revision, Revision::V20260728);
    assert_eq!((rec.methods.initialize, rec.methods.tools_call), (1, 1));

    let out = root
        .command(&["doctor", "--profile", "cc-h"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    let d: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(d["root_found"], true);
    assert_eq!(d["settings_valid"], true);
    assert_eq!(
        d["profile"],
        json!({"name": "cc-h", "mode": "H", "host": "claude-code"})
    );
    assert_eq!(d["hint"], "UNVERIFIED");
    assert_eq!(d["job_probe"], "ok");
    assert_eq!(d["synth"], "present");
    assert_eq!(d["rmcp_version"], "3.13.0");
    assert_eq!(
        d["supported_revisions"],
        json!(["2026-07-28", "2025-11-25"])
    );
    assert_eq!(d["observation"]["status"], "observed");
    assert_eq!(d["observation"]["host_revision"], "2025-11-25");
    assert_eq!(d["observation"]["synth_revision"], "2026-07-28");
    assert_eq!(d["observation"]["job"], "ok");
    assert_eq!(d["invalid_records"], 0);
    // doctor started no synth.
    assert!(root.synth_pids().is_empty());
}

#[test]
fn host_violation_with_stdin_kept_open_still_exits() {
    let root = Root::new("lc-violation");
    let mut gw = Gw::serve(&root);
    gw.initialize();
    echoed(&gw.call(2));
    // A Host response ends the session; stdin stays open (gw.stdin is kept).
    gw.send(json!({"jsonrpc": "2.0", "id": 9, "result": {}}));
    assert_eq!(gw.exit_within_limit(), 1);
    assert!(gw.stdin.is_some());
    root.assert_synth_gone();
    assert_eq!(root.records().len(), 1);
}

#[test]
fn gateway_killed_while_synth_runs() {
    let root = Root::new("lc-killed");
    let mut gw = Gw::serve(&root);
    gw.initialize();
    echoed(&gw.call(2));
    assert_eq!(root.synth_pids().len(), 1);
    // A hard kill with stdin open. synth also ends on its stdin EOF, so this alone does not prove the Job.
    gw.child.kill().unwrap();
    gw.child.wait().unwrap();
    root.assert_synth_gone();
    assert!(root.records().is_empty());
}

#[test]
fn gateway_killed_after_observed_child_creation() {
    let root = Root::new("lc-killed-start");
    let mut gw = Gw::serve(&root);
    gw.initialize();
    gw.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "synth__echo", "arguments": {}}}));
    // Killed after the child's creation was observed. Startup may or may not have finished by then; this case does
    // not claim to cover the interval before negotiation completes.
    let until = Instant::now() + Duration::from_secs(10);
    while root.synth_pids().is_empty() {
        assert!(Instant::now() < until, "synth was never created");
    }
    gw.child.kill().unwrap();
    gw.child.wait().unwrap();
    root.assert_synth_gone();
}

#[test]
fn stopped_stdout_reader_with_stdin_open_still_exits() {
    let root = Root::new("lc-stdout-stopped");
    let mut child = root
        .command(&["serve", "--profile", "cc-h"])
        .spawn()
        .unwrap();
    // stdout is held open and never read; stdin stays open.
    let _stdout = child.stdout.take().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut send = |v: Value| {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    };
    send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
    );
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    // Each echo answer is about 600 KB, far beyond what the pipe holds unread.
    let big = "x".repeat(300_000);
    let sent = Instant::now();
    for id in [2, 3] {
        send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"s": big}}}));
    }
    // Gw only for its kill on drop.
    let mut gw = Gw {
        child,
        stdin: None,
        lines: mpsc::channel().1,
    };
    // The guard's 5 s write deadline ends the session; R6 then exits within 5 s.
    let until = sent + Duration::from_secs(15);
    let code = loop {
        if let Some(status) = gw.child.try_wait().unwrap() {
            break status.code().unwrap();
        }
        assert!(Instant::now() < until, "the Gateway did not exit");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(code, 1);
    root.assert_synth_gone();
    drop(stdin);
}

#[test]
fn synth_crash_latches_server_unavailable() {
    let root = Root::new("lc-synth-crash");
    let mut gw = Gw::serve(&root);
    gw.initialize();
    echoed(&gw.call(2));
    let pids = root.synth_pids();
    assert_eq!(pids.len(), 1);
    let killed = Command::new("taskkill")
        .args(["/F", "/PID", &pids[0].to_string()])
        .output()
        .unwrap();
    assert!(killed.status.success());
    root.assert_synth_gone();
    thread::sleep(Duration::from_millis(300));
    let r = gw.call(3);
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["error"], "ServerUnavailable",
        "{r}"
    );
    // Not restarted.
    assert!(root.synth_pids().is_empty());
    drop(gw.stdin.take());
    assert_eq!(gw.exit_within_limit(), 0);
    let rec = record::read(&root.records()[0]).unwrap();
    assert_eq!(rec.codes.server_unavailable, 1);
}

#[test]
fn refused_start_writes_one_line_and_nothing_on_stdout() {
    let root = Root::new("lc-refused");
    let out = root
        .command(&["serve", "--profile", "nope"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap().trim_end(),
        StartError::UnknownProfile.message()
    );
    assert!(root.synth_pids().is_empty());
}

/// One H echo call through `server::run` with the given Job provider, then Host EOF.
async fn one_call(
    root: &Root,
    job: Arc<dyn JobProvider + Send + Sync>,
) -> (SessionEnd, Record, Value) {
    let settings = Settings::parse(SETTINGS.as_bytes()).unwrap();
    let profile = *settings.profile("cc-h").unwrap();
    let (mut host_in, guard_in) = duplex(1 << 20);
    let (guard_out, host_out) = duplex(1 << 20);
    let host = async {
        let mut lines = tokio::io::BufReader::new(host_out).lines();
        let mut exchange = async |v: Value| -> Value {
            host_in
                .write_all(format!("{v}\n").as_bytes())
                .await
                .unwrap();
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        };
        exchange(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
        )
        .await;
        let r = exchange(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {}}}))
        .await;
        drop(exchange);
        host_in.shutdown().await.unwrap();
        r
    };
    let ((end, rec), r) = tokio::join!(
        server::run(
            &settings,
            "cc-h",
            profile,
            HintResult::Unverified,
            job,
            Launch::Exe(root.dir.clone()),
            guard_in,
            guard_out,
        ),
        host
    );
    (end, rec, r)
}

fn unavailable(r: &Value) {
    assert_eq!(
        r["result"]["structuredContent"]["codemode"],
        json!({"error": "ServerUnavailable", "call_state": "not_dispatched"}),
        "{r}"
    );
}

#[tokio::test]
async fn failed_job_serves_without_synth() {
    let root = Root::new("lc-no-job");
    let (end, rec, r) = one_call(&root, Arc::new(FakeJob(Err(JobError::Assign)))).await;
    unavailable(&r);
    assert_eq!(end, SessionEnd::Eof);
    assert_eq!(rec.job, JobResult::Failed);
    assert_eq!(rec.synth_revision, Revision::None);
    assert_eq!(rec.codes.server_unavailable, 1);
    assert!(root.synth_pids().is_empty());
}

/// Negative control for the containment check: the Job step succeeds, but the started child is not in the Job, so
/// it is killed and never used.
#[tokio::test]
async fn a_child_outside_the_job_fails_closed() {
    let root = Root::new("lc-uncontained");
    let (end, rec, r) = one_call(&root, Arc::new(UncontainedJob)).await;
    unavailable(&r);
    assert_eq!(end, SessionEnd::Eof);
    assert_eq!(rec.job, JobResult::Ok);
    assert_eq!(rec.synth_revision, Revision::None);
    assert_eq!(rec.codes.server_unavailable, 1);
    // run's shutdown waited for the killed child.
    assert!(root.synth_pids().is_empty());
}

//! AC-10 child supervision: disposable Gateway processes run from test roots laid out as R2 requires, each with its own
//! synth copy, so a synth process is identified by its executable path. Every wait is finite, and every case leaves no
//! process and removes its root. The Job failure path runs in-process through the Job provider seam.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use codemode_gateway::broker::Registration;
use codemode_gateway::downstream::{Environment, Launch, Pipes, SYNTH_EXE};
use codemode_gateway::guard::SessionEnd;
use codemode_gateway::job::{FakeJob, JobError, JobProvider, UncontainedJob};
use codemode_gateway::record::{
    self, CodeCounts, HostCategory, JobResult, Method, Record, Revision, WRITE_FAILED_LINE,
};
use codemode_gateway::run::CoreLaunch;
use codemode_gateway::server;
use codemode_gateway::settings::{Configuration, Host, Mode, Profile};
use codemode_gateway::start::{HINT_VAR, HintResult, StartError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, DuplexStream, duplex};

const GATEWAY_EXE: &str = "codemode-gateway.exe";
/// The record label and `--host` value of every start here.
const HOST: &str = "claude-code";
/// R6: the Gateway exits within 5 s of the session end; synth is gone within 6 s in every case (AC-10).
const EXIT_LIMIT: Duration = Duration::from_secs(5);
const SYNTH_GONE: Duration = Duration::from_secs(6);
/// Bounds a PowerShell helper against a hang only: no case measures a time with it, and a busy PC takes most of a minute.
const HELPER: Duration = Duration::from_secs(90);

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/install.rs"]
mod install;
use install::Install;
#[path = "support/bounded.rs"]
mod bounded;
use bounded::ChildOwner;
#[path = "support/common.rs"]
mod common;

/// The installed PowerShell 7 with no module search in the child: its module path is only the installed
/// PSHOME modules and `pwsh_script` turns autoload off. Nothing here changes the machine or the parent.
fn pwsh() -> Command {
    let home = PathBuf::from(env!("ProgramFiles")).join(r"PowerShell\7");
    assert!(home.is_absolute());
    let mut command = Command::new(home.join("pwsh.exe"));
    command
        .env("PSModulePath", home.join("Modules"))
        .env("CM_TEST_PSHOME", &home);
    command
}

/// Fixed script text. The child proves its own PSHOME, disables module autoload, then imports only the
/// named installed manifests by absolute path. A command from any other module cannot resolve.
fn pwsh_script(modules: &[&str], body: &str) -> String {
    let mut script = String::from(
        "$PSModuleAutoLoadingPreference='None'; $ErrorActionPreference='Stop'; if ($PSHOME -ine $env:CM_TEST_PSHOME) {exit 4}; ",
    );
    for module in modules {
        script.push_str(&format!(
            "Import-Module -Name \"$PSHOME\\Modules\\{module}\\{module}.psd1\" -ErrorAction Stop; "
        ));
    }
    script.push_str(body);
    script
}

/// A disposable installation: the root is the state root, with `settings.json` and `bin\` holding both executables.
struct Root {
    root: PrivateRoot,
    dir: PathBuf,
}

impl Root {
    /// Mode H for claude-code with records, and the synth copy registered as `synth` with `echo` allowed.
    fn new(case: &str) -> Self {
        Self::with(case, true, &["synth"])
    }

    /// As `new`, with `record` and the synth copy registered by its absolute path under each of `ids` with `echo`
    /// allowed (p4-server-registry S13).
    fn with(case: &str, record: bool, ids: &[&str]) -> Self {
        let install = Install::new(case);
        let entry = json!({"transport": "stdio", "command": install.synth(), "allow": ["echo"]});
        let servers: serde_json::Map<String, Value> = ids
            .iter()
            .map(|id| ((*id).to_owned(), entry.clone()))
            .collect();
        install.write_settings(
            json!({"version": 3, "hosts": {HOST: {"mode": "H"}}, "record": record, "servers": servers})
                .to_string(),
        );
        let Install { root, bin: dir } = install;
        Self::configuration(&root);
        Self { root, dir }
    }

    /// The settings of a `--host claude-code` start of this root, read by the real loader.
    fn configuration(root: &PrivateRoot) -> Configuration {
        Configuration::select(root, Some(Host::ClaudeCode), None)
            .unwrap_or_else(|r| panic!("private settings: {}", r.line()))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(self.dir.join(GATEWAY_EXE));
        c.args(args)
            .env_remove(HINT_VAR)
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// PIDs of running synth processes started from this root's copy (process identity by executable path).
    fn synth_pids(&self) -> Vec<u32> {
        let exe = self.dir.join(SYNTH_EXE);
        let script = pwsh_script(
            &["CimCmdlets"],
            &format!(
                "Get-CimInstance Win32_Process -ErrorAction Stop -Filter \"Name='{SYNTH_EXE}'\" | Where-Object {{ $_.ExecutablePath -eq $env:CM_TEST_SYNTH }} | ForEach-Object {{ $_.ProcessId }}"
            ),
        );
        let out = bounded::run(
            &self.root,
            pwsh()
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .env("CM_TEST_SYNTH", exe),
            Instant::now() + HELPER,
        );
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "process query failed"
        );
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect()
    }

    /// Whether a process runs this root's synth copy: Windows refuses to open a running image for writing. A process
    /// query can take longer than the time it has to prove, so no absence is read from one. Never polled while a synth
    /// may be starting, which the open handle would break.
    fn synth_runs(&self) -> bool {
        match std::fs::OpenOptions::new()
            .write(true)
            .open(self.dir.join(SYNTH_EXE))
        {
            Ok(_) => false,
            // ERROR_ACCESS_DENIED or ERROR_SHARING_VIOLATION.
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) => true,
            Err(e) => panic!("synth image probe: {e}"),
        }
    }

    fn assert_synth_gone(&self) {
        let until = Instant::now() + SYNTH_GONE;
        while self.synth_runs() {
            assert!(Instant::now() < until, "synth still runs after 6 s");
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn records(&self) -> Vec<PathBuf> {
        std::fs::read_dir(record::records_dir(&self.root))
            .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default()
    }

    /// A published record version that satisfies `want`, waited for until `wait` has passed. Only final names count:
    /// a complete `.json.tmp` is not published until it is renamed.
    fn published_within(&self, want: impl Fn(&Record) -> bool, wait: Duration) -> Option<Record> {
        let until = Instant::now() + wait;
        loop {
            let found = self
                .records()
                .iter()
                .filter(|p| p.extension().is_some_and(|e| e == "json"))
                .filter_map(|p| record::read(p))
                .find(|r| want(r));
            if found.is_some() || Instant::now() >= until {
                return found;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits, with a finite deadline, for a published record version that satisfies `want`.
    fn published(&self, want: impl Fn(&Record) -> bool) -> Record {
        self.published_within(want, Duration::from_secs(10))
            .expect("no such record version in time")
    }

    /// doctor's one JSON object for `--host claude-code`.
    fn doctor(&self) -> Value {
        let out = bounded::run(
            &self.root,
            &mut self.command(&["doctor", "--host", HOST]),
            Instant::now() + Duration::from_secs(10),
        );
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty());
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text.lines().count(), 1);
        serde_json::from_str(&text).unwrap()
    }
}

/// A running Gateway process playing the Host side over its stdin and stdout.
struct Gw {
    child: ChildOwner,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Gw {
    fn serve(root: &Root) -> Self {
        let mut child = ChildOwner(root.command(&["serve", "--host", HOST]).spawn().unwrap());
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
        // Backpressure must not bypass the wait bound or the child owner.
        let mut w = self.stdin.take().unwrap();
        let (tx, done) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let written = writeln!(w, "{v}").and_then(|()| w.flush());
            let _ = tx.send((w, written));
        });
        let (w, written) = done
            .recv_timeout(Duration::from_secs(10))
            .expect("bounded Host write");
        written.expect("write fixed Host input");
        self.stdin = Some(w);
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

    fn ping(&mut self, id: u64) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "ping"}));
        assert_eq!(self.recv()["id"], json!(id));
    }

    fn call(&mut self, id: u64) -> Value {
        self.call_on("synth", id)
    }

    /// An echo call to the server registered as `server`.
    fn call_on(&mut self, server: &str, id: u64) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": format!("{server}__echo"), "arguments": {"n": id}}}));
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
    assert!(root.synth_runs(), "the probe sees a running synth");
    drop(gw.stdin.take());
    assert_eq!(gw.exit_within_limit(), 0);
    root.assert_synth_gone();

    // Exactly one record file and no temporary file remain.
    let records = root.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].extension().unwrap(), "json");
    let rec = record::read(&records[0]).expect("a valid record");
    assert_eq!(
        (rec.profile.as_str(), rec.mode, rec.host, rec.job),
        (HOST, Mode::H, HostCategory::ClaudeCode, JobResult::Ok)
    );
    assert_eq!(rec.host_revision, Revision::V20251125);
    assert_eq!(rec.synth_revision, Revision::V20260728);
    assert_eq!((rec.methods.initialize, rec.methods.tools_call), (1, 1));

    let out = bounded::run(
        &root.root,
        &mut root.command(&["doctor", "--host", HOST]),
        Instant::now() + Duration::from_secs(10),
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1);
    let d: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(d["root_found"], true);
    assert_eq!(d["settings_valid"], true);
    // p4-server-registry S12: the mode and Host of the start, and the registered server count, in place of the profile
    // and the fixed synth.
    assert_eq!((&d["mode"], &d["host"]), (&json!("H"), &json!(HOST)));
    assert_eq!(d["hint"], "UNVERIFIED");
    assert_eq!(d["job_probe"], "ok");
    assert_eq!(
        (&d["servers"], &d["servers_unresolved"]),
        (&json!(1), &json!(0))
    );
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
    assert!(!root.synth_runs());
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
    // A published version shows both negotiated revisions and the completed call.
    let complete = |r: &Record| {
        r.host_revision == Revision::V20251125
            && r.synth_revision == Revision::V20260728
            && r.methods.tools_call == 1
    };
    root.published(complete);
    // doctor reads the live record as complete JSON.
    let d = root.doctor();
    assert_eq!(d["observation"]["status"], "observed");
    assert_eq!(d["observation"]["synth_revision"], "2026-07-28");
    // A hard kill with stdin open. synth also ends on its stdin EOF, so this alone does not prove the Job.
    gw.child.kill().unwrap();
    gw.child
        .wait_until(Instant::now() + EXIT_LIMIT)
        .expect("killed child exit");
    root.assert_synth_gone();
    let records = root.records();
    assert_eq!(records.len(), 1, "one file, no temporary one");
    assert!(record::read(&records[0]).is_some_and(|r| complete(&r)));
}

/// p4-server-registry S5, S7: two registered servers, each with its own synth child in its own Job. A Host EOF ends both
/// children with the session, and a hard kill of the Gateway ends both too.
#[test]
fn every_link_ends_with_the_gateway() {
    for (case, kill) in [("lc-links-eof", false), ("lc-links-killed", true)] {
        let root = Root::with(case, true, &["alpha", "synth"]);
        let mut gw = Gw::serve(&root);
        gw.initialize();
        for (id, server) in [(2, "alpha"), (3, "synth")] {
            let r = gw.call_on(server, id);
            assert_eq!(r["result"]["structuredContent"], json!({"n": id}), "{r}");
        }
        assert_eq!(root.synth_pids().len(), 2);
        if kill {
            gw.child.kill().unwrap();
            gw.child
                .wait_until(Instant::now() + EXIT_LIMIT)
                .expect("killed child exit");
        } else {
            drop(gw.stdin.take());
            assert_eq!(gw.exit_within_limit(), 0);
        }
        root.assert_synth_gone();
    }
}

#[test]
fn record_failures_print_one_line_and_a_later_version_recovers() {
    let root = Root::new("lc-record-recovers");
    // records is a regular file, so every version fails until it is removed.
    let runs = root.root.join("records");
    std::fs::write(&runs, "x").unwrap();
    let mut gw = Gw::serve(&root);
    let stderr = gw.child.stderr.take().unwrap();
    let (tx, err_lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr.take(65536))
            .lines()
            .map_while(Result::ok)
        {
            let _ = tx.send(line);
        }
    });
    gw.initialize();
    assert_eq!(
        err_lines.recv_timeout(Duration::from_secs(10)).unwrap(),
        WRITE_FAILED_LINE
    );
    echoed(&gw.call(2));
    gw.ping(3);
    std::fs::remove_file(&runs).unwrap();
    gw.ping(4);
    root.published(|r| r.methods.ping == 2);
    drop(gw.stdin.take());
    assert_eq!(gw.exit_within_limit(), 0);
    root.assert_synth_gone();
    // The reader ends at the Gateway's exit; no second line came.
    assert!(matches!(
        err_lines.recv_timeout(Duration::from_secs(5)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let records = root.records();
    assert_eq!(records.len(), 1);
    let rec = record::read(&records[0]).unwrap();
    assert_eq!((rec.methods.ping, rec.methods.tools_call), (2, 1));
}

#[test]
fn record_false_writes_nothing() {
    let root = Root::with("lc-record-off", false, &["synth"]);
    let mut gw = Gw::serve(&root);
    gw.initialize();
    echoed(&gw.call(2));
    drop(gw.stdin.take());
    assert_eq!(gw.exit_within_limit(), 0);
    root.assert_synth_gone();
    let mut stderr = gw.child.stderr.take().unwrap();
    let (tx, seen) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = tx.send(stderr.read(&mut [0u8; 1]));
    });
    assert!(
        matches!(seen.recv_timeout(EXIT_LIMIT), Ok(Ok(0))),
        "expected bounded empty stderr"
    );
    assert!(!record::records_dir(&root.root).exists());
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
    let until = Instant::now() + HELPER;
    while root.synth_pids().is_empty() {
        assert!(Instant::now() < until, "synth was never created");
    }
    gw.child.kill().unwrap();
    gw.child
        .wait_until(Instant::now() + EXIT_LIMIT)
        .expect("killed child exit");
    root.assert_synth_gone();
}

#[test]
fn stopped_stdout_reader_with_stdin_open_still_exits() {
    let root = Root::new("lc-stdout-stopped");
    let mut child = ChildOwner(root.command(&["serve", "--host", HOST]).spawn().unwrap());
    // stdout is held open and never read; stdin stays open.
    let _stdout = child.stdout.take().unwrap();
    let mut gw = Gw {
        stdin: child.stdin.take(),
        child,
        lines: mpsc::channel().1,
    };
    gw.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
    );
    gw.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    // Each echo answer is about 600 KB, far beyond what the pipe holds unread.
    let big = "x".repeat(300_000);
    let sent = Instant::now();
    for id in [2, 3] {
        gw.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"s": big}}}));
    }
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
    drop(gw.stdin.take());
}

/// Ends the synth process `pid` of this root's copy and waits for its exit.
fn kill_synth(root: &Root, pid: u32) {
    // Keep the queried process handle open through the identity check and stop.
    // A reused PID cannot direct termination at another program.
    let stop = pwsh_script(
        &["Microsoft.PowerShell.Management"],
        r#"$p=Get-Process -Id ([int]$env:CM_FIXTURE_PID) -ErrorAction Stop
        try {
            $handle=$p.SafeHandle
            if ($handle.IsInvalid -or $p.HasExited -or $p.Path -ine $env:CM_TEST_SYNTH) {exit 2}
            $p.Kill()
            if (!$p.WaitForExit(3000)){exit 3}
        } finally { $p.Dispose() }"#,
    );
    let killed = bounded::run(
        &root.root,
        pwsh()
            .args(["-NoProfile", "-NonInteractive", "-Command", &stop])
            .env("CM_TEST_SYNTH", root.dir.join(SYNTH_EXE))
            .env("CM_FIXTURE_PID", pid.to_string()),
        Instant::now() + HELPER,
    );
    assert!(killed.status.success() && killed.stderr.is_empty());
}

/// p4-server-registry S7: an exit closes the link until a later request starts it again, at most three starts per
/// process; after the third start's exit the server stays unavailable and is not started again.
#[test]
fn synth_exits_restart_until_the_start_cap() {
    let root = Root::new("lc-synth-crash");
    let mut gw = Gw::serve(&root);
    gw.initialize();
    echoed(&gw.call(2));
    for id in 3..=5 {
        let pids = root.synth_pids();
        assert_eq!(pids.len(), 1);
        kill_synth(&root, pids[0]);
        root.assert_synth_gone();
        thread::sleep(Duration::from_millis(300));
        let r = gw.call(id);
        if id < 5 {
            // The request after the exit started the link again.
            assert_eq!(r["result"]["structuredContent"], json!({"n": id}), "{r}");
        } else {
            assert_eq!(
                r["result"]["structuredContent"]["codemode"]["error"], "ServerUnavailable",
                "{r}"
            );
        }
    }
    // Not restarted.
    assert!(!root.synth_runs());
    drop(gw.stdin.take());
    assert_eq!(gw.exit_within_limit(), 0);
    let rec = record::read(&root.records()[0]).unwrap();
    assert_eq!(rec.codes.server_unavailable, 1);
}

#[test]
fn refused_start_writes_one_line_and_nothing_on_stdout() {
    let root = Root::new("lc-refused");
    let out = bounded::run(
        &root.root,
        &mut root.command(&["serve", "--profile", "nope"]),
        Instant::now() + Duration::from_secs(10),
    );
    assert_ne!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    // p4-server-registry S9: `--profile` is the usage error.
    assert!(String::from_utf8(out.stderr).unwrap().trim_end() == StartError::Usage.message());
    assert!(!root.synth_runs());
}

/// One H echo call through `server::run` with the given Job provider, then Host EOF. synth starts from its registered
/// entry, as in serve.
async fn one_call(
    root: &Root,
    job: Arc<dyn JobProvider + Send + Sync>,
) -> (SessionEnd, Record, Value) {
    let settings = Root::configuration(&root.root);
    let profile = settings.profile();
    let registration = Registration::from(settings.registry(|_| None));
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
    let ((end, rec, _), r) = tokio::join!(
        server::run(
            registration,
            HOST,
            profile,
            HintResult::Unverified,
            job,
            Launch::Registry(Environment::read(None)),
            CoreLaunch::unavailable(),
            None,
            guard_in,
            guard_out,
            std::future::pending(),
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
    assert!(!root.synth_runs());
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
    assert!(!root.synth_runs());
}

// ------------------------------------------------------------------ record versions in-process (R11, AC-10)

/// The writer seam: record versions in the order they were handed over; while held, a write waits; the first `fail`
/// attempts fail. `entered` counts attempts.
#[derive(Default)]
struct Seam {
    fail: u64,
    versions: Mutex<Vec<Record>>,
    entered: AtomicU64,
    writing: AtomicBool,
    overlapped: AtomicBool,
    held: Mutex<bool>,
    release: Condvar,
}

impl Seam {
    fn publish(self: &Arc<Self>) -> server::Publish {
        let seam = self.clone();
        Box::new(move |r: &Record| {
            if seam.writing.swap(true, Ordering::SeqCst) {
                seam.overlapped.store(true, Ordering::SeqCst);
            }
            let attempt = seam.entered.fetch_add(1, Ordering::SeqCst) + 1;
            seam.pass();
            let ok = attempt > seam.fail;
            if ok {
                seam.versions.lock().unwrap().push(r.clone());
            }
            seam.writing.store(false, Ordering::SeqCst);
            ok
        })
    }

    /// Returns once the seam is not held.
    fn pass(&self) {
        let mut held = self.held.lock().unwrap();
        while *held {
            held = self.release.wait(held).unwrap();
        }
    }

    fn hold(&self, on: bool) {
        *self.held.lock().unwrap() = on;
        self.release.notify_all();
    }

    fn versions(&self) -> Vec<Record> {
        self.versions.lock().unwrap().clone()
    }

    /// Waits, with a finite deadline, until `ready` holds.
    async fn wait(&self, ready: impl Fn(&Self) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !ready(self) {
            assert!(
                Instant::now() < until,
                "the writer did not get there in time"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn entered(&self, n: u64) {
        self.wait(|s| s.entered.load(Ordering::SeqCst) >= n).await;
    }

    /// The first published version that satisfies `want`, waited for with a finite deadline.
    async fn until(&self, want: impl Fn(&Record) -> bool) -> Record {
        self.wait(|s| s.versions().iter().any(&want)).await;
        self.versions().into_iter().find(want).unwrap()
    }
}

/// The Host side of an in-process session.
struct HostIo {
    to: DuplexStream,
    lines: tokio::io::Lines<tokio::io::BufReader<DuplexStream>>,
    next: u64,
}

impl HostIo {
    async fn send(&mut self, v: Value) {
        self.to
            .write_all(format!("{v}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
            .await
            .expect("a response in time")
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        self.next += 1;
        let mut m = json!({"jsonrpc": "2.0", "id": self.next, "method": method});
        if let Some(p) = params {
            m["params"] = p;
        }
        self.send(m).await;
        let r = self.recv().await;
        assert_eq!(r["id"], json!(self.next), "{r}");
        r
    }

    async fn initialize(&mut self) {
        let r = self
            .request(
                "initialize",
                Some(json!({"protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": {"name": "claude-code", "version": "2.0.0"}})),
            )
            .await;
        assert_eq!(r["result"]["protocolVersion"], "2025-11-25", "{r}");
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
    }

    async fn ping(&mut self) {
        let r = self.request("ping", None).await;
        assert!(r.get("result").is_some(), "{r}");
    }

    /// Host EOF, and when it happened.
    async fn eof(&mut self) -> Instant {
        self.to.shutdown().await.unwrap();
        Instant::now()
    }
}

/// A Host side and the Gateway's ends of its pipes.
fn host() -> (HostIo, DuplexStream, DuplexStream) {
    let (to, guard_in) = duplex(1 << 20);
    let (guard_out, from) = duplex(1 << 20);
    let io = HostIo {
        to,
        lines: tokio::io::BufReader::new(from).lines(),
        next: 0,
    };
    (io, guard_in, guard_out)
}

/// Releases a held seam however the test ends, so no writer thread stays blocked behind a failed assertion.
struct Release(Arc<Seam>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.hold(false);
    }
}

/// `server::run` in mode H with records, `synth` registered with `echo` and `slow` (`slow` for the active-call
/// snapshot), with record versions going to `publish`.
async fn run_with(
    launch: Launch,
    publish: server::Publish,
    input: DuplexStream,
    output: DuplexStream,
) -> (SessionEnd, Record, Option<&'static str>) {
    let profile = Profile {
        mode: Mode::H,
        record: true,
    };
    server::run(
        common::registration(&["echo", "slow"]),
        HOST,
        profile,
        HintResult::Unverified,
        Arc::new(FakeJob(Ok(()))),
        launch,
        CoreLaunch::unavailable(),
        Some(publish),
        input,
        output,
        std::future::pending(),
    )
    .await
}

/// A downstream whose one background start fails (p4-server-registry S7); nothing else starts it in these cases.
fn unused() -> Launch {
    Launch::Pipes(Box::new(|_: &str| {
        Err(std::io::ErrorKind::Unsupported.into())
    }))
}

/// A scripted 2025-11-25 peer with `echo` and `slow` (never answered); a cancelled request gets its reply anyway, which
/// the Gateway counts as late.
fn peer() -> Launch {
    Launch::Pipes(Box::new(|_: &str| {
        let (ours, theirs) = duplex(1 << 20);
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(theirs);
            let mut lines = tokio::io::BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let reply =
                    |result: Value| json!({"jsonrpc": "2.0", "id": m["id"], "result": result});
                let out = match m["method"].as_str().unwrap_or_default() {
                    "server/discover" => {
                        json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "Method not found"}})
                    }
                    "initialize" => reply(json!({"protocolVersion": "2025-11-25",
                        "capabilities": {"tools": {}}, "serverInfo": {"name": "scripted", "version": "1"}})),
                    "tools/list" => reply(json!({"tools": [
                        {"name": "echo", "inputSchema": {"type": "object"}},
                        {"name": "slow", "inputSchema": {"type": "object"}}]})),
                    "tools/call" if m["params"]["name"] == "slow" => continue,
                    "tools/call" => reply(json!({"content": [{"type": "text", "text": "ok"}]})),
                    "notifications/cancelled" => {
                        json!({"jsonrpc": "2.0", "id": m["params"]["requestId"],
                        "result": {"content": [{"type": "text", "text": "late"}]}})
                    }
                    _ => continue,
                };
                if w.write_all(format!("{out}\n").as_bytes()).await.is_err() {
                    return;
                }
            }
        });
        let (r, w) = tokio::io::split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }))
}

/// A record the writer-level cases start from.
fn base() -> Record {
    Record::new(HOST, Mode::H, HintResult::Unverified, JobResult::Ok)
}

/// The variable that makes a test body run in its disposable process.
const CHILD_VAR: &str = "CODEMODE_LIFECYCLE_CHILD";

fn in_child_process() -> bool {
    std::env::var_os(CHILD_VAR).is_some()
}

/// The line a disposable process prints once its Host EOF is sent.
const EOF_MARKER: &str = "codemode-lifecycle-child: host eof sent";

/// Prints [`EOF_MARKER`] to the observing parent and flushes it.
fn mark_eof() {
    let mut out = std::io::stdout();
    // On a line of its own: libtest has already printed "test <name> ... " without a newline.
    writeln!(out, "\n{EOF_MARKER}").unwrap();
    out.flush().unwrap();
}

/// Runs the test `name` of this binary alone in a disposable process and returns its stderr. The failure-line latch is
/// per process, and a writer or diagnostic left blocked, or a shutdown that waits for one, must not hold up this
/// observer: the process gets a generous overall deadline, and once it reports its Host EOF ([`EOF_MARKER`]) it must
/// terminate within R6's 5 s; otherwise it is killed and the case fails.
fn in_child(name: &str) -> String {
    let mut child = ChildOwner(
        Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--test-threads=1", "--nocapture"])
            .env(CHILD_VAR, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.stdout.take().unwrap();
    let (tx, out_lines) = mpsc::channel();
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
    let mut stderr = child.stderr.take().unwrap().take(65537);
    let (report, diagnostic) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut s = String::new();
        if stderr.read_to_string(&mut s).is_ok() && s.len() <= 65536 {
            let _ = report.send(s);
        }
    });
    let mut out = Vec::new();
    let setup = Instant::now() + Duration::from_secs(30);
    let mut exit_by: Option<Instant> = None;
    let status = loop {
        for line in out_lines.try_iter() {
            if line == EOF_MARKER && exit_by.is_none() {
                exit_by = Some(Instant::now() + EXIT_LIMIT);
            }
            out.push(line);
        }
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        let late = match exit_by {
            Some(t) => Instant::now() >= t,
            None => Instant::now() >= setup,
        };
        if late {
            panic!(
                "the disposable test process did not exit in time (Host EOF seen: {})",
                exit_by.is_some()
            );
        }
        thread::sleep(Duration::from_millis(20));
    };
    let err = diagnostic
        .recv_timeout(EXIT_LIMIT)
        .expect("bounded child diagnostic");
    assert!(status.success(), "disposable control failed");
    // Collect all output through observed EOF, with a finite deadline.
    let until = Instant::now() + EXIT_LIMIT;
    loop {
        match out_lines.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(line) => out.push(line),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => panic!("missing bounded child EOF"),
        }
    }
    assert!(
        exit_by.is_some() || out.iter().any(|l| l == EOF_MARKER),
        "no Host EOF marker"
    );
    assert!(
        out.iter().any(|l| l.contains("test result: ok. 1 passed")),
        "the case did not run"
    );
    err
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

/// A stderr that never takes a byte.
struct Stuck;

impl Write for Stuck {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        loop {
            thread::park();
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The bound a shutdown with a blocked record write must keep: the record budget plus scheduling slack.
fn bounded(took: Duration) {
    assert!(
        took < server::RECORD_WAIT + Duration::from_millis(800),
        "shutdown took {took:?}"
    );
}

#[test]
fn a_temporary_record_alone_is_not_published() {
    let root = Root::new("lc-published-helper");
    let p = record::write_at(&root.root, &base(), UNIX_EPOCH + Duration::from_secs(1), 1).unwrap();
    let tmp = p.with_extension("json.tmp");
    std::fs::rename(&p, &tmp).unwrap();
    assert!(
        root.published_within(|_| true, Duration::from_millis(300))
            .is_none()
    );
    std::fs::rename(&tmp, &p).unwrap();
    // The reader returns the record with the time of its first publication.
    assert_eq!(
        root.published(|_| true),
        Record {
            time: Some("1970-01-01T00:00:01Z".into()),
            ..base()
        }
    );
}

#[tokio::test]
async fn a_writer_that_starts_late_still_publishes_the_first_change() {
    let seam = Arc::new(Seam::default());
    // While the gate is held, the writer cannot take its first look at the record.
    let gate = Arc::new(Seam::default());
    gate.hold(true);
    let _release = Release(gate.clone());
    let state = Arc::new(Mutex::new(base()));
    let now = {
        let (state, gate) = (state.clone(), gate.clone());
        move || {
            gate.pass();
            state.lock().unwrap().clone()
        }
    };
    let (last, done) = server::spawn_writer(seam.publish(), base(), now);
    // A first answered request changes the record before the writer looks.
    state.lock().unwrap().count_method(Method::Initialize);
    gate.hold(false);
    // The Host then stays idle with stdin open: no further change and no EOF, yet the change is published.
    let first = seam.until(|v| v.methods.initialize == 1).await;
    assert_eq!(seam.versions(), std::slice::from_ref(&first));
    last.send(first).unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), done).await,
        Ok(Ok(true))
    ));
    assert_eq!(
        seam.versions().len(),
        1,
        "an unchanged final version is not written again"
    );
}

#[tokio::test]
async fn an_unused_writer_publishes_only_the_final_version() {
    let seam = Arc::new(Seam::default());
    let looks = Arc::new(AtomicU64::new(0));
    let now = {
        let looks = looks.clone();
        move || {
            looks.fetch_add(1, Ordering::SeqCst);
            base()
        }
    };
    let (last, done) = server::spawn_writer(seam.publish(), base(), now);
    // Three looks at the unchanged record publish nothing.
    seam.wait(|_| looks.load(Ordering::SeqCst) >= 3).await;
    assert!(seam.versions().is_empty());
    last.send(base()).unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), done).await,
        Ok(Ok(true))
    ));
    assert_eq!(seam.versions(), [base()]);
}

#[tokio::test]
async fn the_final_version_comes_after_a_write_in_progress() {
    let seam = Arc::new(Seam::default());
    seam.hold(true);
    let _release = Release(seam.clone());
    let state = Arc::new(Mutex::new(base()));
    state.lock().unwrap().count_method(Method::Ping);
    let now = {
        let state = state.clone();
        move || state.lock().unwrap().clone()
    };
    let (last, done) = server::spawn_writer(seam.publish(), base(), now);
    seam.entered(1).await;
    state.lock().unwrap().count_method(Method::Ping);
    // The final version is handed over while the earlier write is still held.
    let fin = state.lock().unwrap().clone();
    last.send(fin.clone()).unwrap();
    seam.hold(false);
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), done).await,
        Ok(Ok(true))
    ));
    let v = seam.versions();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].methods.ping, 1);
    assert_eq!(v[1], fin, "the final version is the last one");
    assert!(!seam.overlapped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_paused_write_coalesces_changes_and_requests_do_not_wait_for_it() {
    let seam = Arc::new(Seam::default());
    seam.hold(true);
    let _release = Release(seam.clone());
    let (mut io, input, output) = host();
    let s = seam.clone();
    let script = async move {
        io.initialize().await;
        s.entered(1).await;
        // Requests are answered while the first write is paused.
        for _ in 0..3 {
            io.ping().await;
        }
        assert!(s.versions().is_empty());
        s.hold(false);
        // The next version is a fresh snapshot holding all three changes.
        s.until(|v| v.methods.ping == 3).await;
        io.eof().await
    };
    let ((end, last, line), _) =
        tokio::join!(run_with(unused(), seam.publish(), input, output), script);
    assert_eq!((end, line), (SessionEnd::Eof, None));
    let v = seam.versions();
    assert_eq!(v.len(), 2, "three changes in one version");
    assert_eq!(v[0].methods.ping, 0);
    assert_eq!(v[1], last);
    assert!(!seam.overlapped.load(Ordering::SeqCst));
}

#[test]
fn repeated_failures_and_a_write_blocked_at_shutdown_print_one_line() {
    let name = "repeated_failures_and_a_write_blocked_at_shutdown_print_one_line";
    if !in_child_process() {
        let err = in_child(name);
        let lines = err.lines().filter(|l| *l == WRITE_FAILED_LINE).count();
        assert_eq!(lines, 1, "{err}");
        return;
    }
    block_on(async {
        // The first three attempts fail; a later one publishes; the last stays blocked through shutdown.
        let seam = Arc::new(Seam {
            fail: 3,
            ..Seam::default()
        });
        let _release = Release(seam.clone());
        let (mut io, input, output) = host();
        let s = seam.clone();
        let script = async move {
            io.initialize().await;
            for n in 1..=3 {
                s.entered(n).await;
                io.ping().await;
            }
            s.until(|v| v.methods.ping == 3).await;
            let attempts = s.entered.load(Ordering::SeqCst);
            s.hold(true);
            io.ping().await;
            s.entered(attempts + 1).await;
            let eof = io.eof().await;
            mark_eof();
            eof
        };
        let publish = server::reporting(seam.publish(), std::io::stderr());
        let session = async { tokio::join!(run_with(unused(), publish, input, output), script) };
        let ((end, last, line), eof) = tokio::time::timeout(Duration::from_secs(10), session)
            .await
            .expect("the session ends in time");
        bounded(eof.elapsed());
        assert_eq!(end, SessionEnd::Eof);
        assert_eq!(line, None, "the earlier failure already printed the line");
        assert_eq!(last.methods.ping, 4);
        assert!(seam.versions().iter().all(|v| v.methods.ping == 3));
    });
}

#[test]
fn a_blocked_failure_line_holds_up_neither_requests_nor_shutdown() {
    let name = "a_blocked_failure_line_holds_up_neither_requests_nor_shutdown";
    if !in_child_process() {
        let err = in_child(name);
        assert!(!err.contains(WRITE_FAILED_LINE), "{err}");
        return;
    }
    block_on(async {
        let seam = Arc::new(Seam {
            fail: 1,
            ..Seam::default()
        });
        let (mut io, input, output) = host();
        let s = seam.clone();
        let script = async move {
            io.initialize().await;
            s.entered(1).await;
            // The writer is now stuck printing the line; requests are still answered.
            io.ping().await;
            io.ping().await;
            let eof = io.eof().await;
            mark_eof();
            eof
        };
        let publish = server::reporting(seam.publish(), Stuck);
        let session = async { tokio::join!(run_with(unused(), publish, input, output), script) };
        let ((end, last, line), eof) = tokio::time::timeout(Duration::from_secs(10), session)
            .await
            .expect("the session ends in time");
        bounded(eof.elapsed());
        assert_eq!(end, SessionEnd::Eof);
        assert_eq!(line, None, "the stuck writer already took the line");
        assert_eq!(last.methods.ping, 2);
        assert!(seam.versions().is_empty());
    });
    // The test returns with the writer still blocked; the process exits anyway, which in_child observes.
}

#[tokio::test]
async fn idle_producers_lead_to_new_versions_without_double_counting() {
    let seam = Arc::new(Seam::default());
    let (mut io, input, output) = host();
    let s = seam.clone();
    let script = async move {
        io.initialize().await;
        let r = io
            .request(
                "tools/call",
                Some(json!({"name": "synth__echo", "arguments": {}})),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        // Synth negotiation.
        s.until(|v| v.synth_revision == Revision::V20251125 && v.methods.tools_call == 1)
            .await;
        // A snapshot during an active call counts the call before its outcome is known.
        io.send(
            json!({"jsonrpc": "2.0", "id": "slow", "method": "tools/call",
            "params": {"name": "synth__slow", "arguments": {}}}),
        )
        .await;
        let active = s.until(|v| v.methods.tools_call == 2).await;
        assert_eq!(active.codes, CodeCounts::default());
        // Cancelling it draws a late reply downstream while no handler runs.
        io.send(
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": "slow"}}),
        )
        .await;
        s.until(|v| v.late_replies == 1).await;
        // A request only the guard answers.
        let r = io.request("resources/list", Some(json!({}))).await;
        assert_eq!(r["error"]["code"], -32601, "{r}");
        s.until(|v| v.methods.other == 1).await;
        // Later versions read the same totals again.
        io.ping().await;
        io.ping().await;
        s.until(|v| v.methods.ping == 2).await;
        io.eof().await
    };
    let ((end, last, line), _) =
        tokio::join!(run_with(peer(), seam.publish(), input, output), script);
    assert_eq!((end, line), (SessionEnd::Eof, None));
    let v = seam.versions();
    assert_eq!(v.last(), Some(&last));
    assert_eq!(
        (
            last.methods.tools_call,
            last.methods.other,
            last.methods.ping,
            last.late_replies
        ),
        (2, 1, 2, 1)
    );
    assert_eq!(last.synth_revision, Revision::V20251125);
    assert!(
        v.iter()
            .all(|r| r.methods.other <= 1 && r.late_replies <= 1)
    );
    assert!(!seam.overlapped.load(Ordering::SeqCst));
}

//! m2-run-code AC-12, AC-13 Native (spec R14, R15; p2-core-install K12): the Gateway that Cargo built for this test,
//! copied into a private `Install` (`<root>\bin`, `<root>` the state root) with the Release core and Worker beside it
//! and the Install's synthetic version 3 settings, relays to that core. Ignored: run only after this PC's support conditions are
//! rechecked (`doctor`) and the smoke Worker ran, one test at a time with --exact.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codemode_gateway::record::{self, Record};
use codemode_gateway::root::state_root;
use codemode_gateway::run::{CORE_EXE, core_path};
use codemode_gateway::start::HINT_VAR;
use serde_json::{Value, json};

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/install.rs"]
mod install;
use install::Install;

const WORKER_EXE: &str = "codemode-worker.exe";
const RUN_LOCK: &str = "cleanup-uncertain.relay-";
const MAIN_LOCK: &str = "cleanup-uncertain";

/// The state root of an install (the parent of its `bin` directory): `settings.json`, `records\` and `runs\` are here.
fn state_dir(install: &Install) -> PathBuf {
    state_root(&install.bin).unwrap()
}

/// A Release executable Cargo built, at the repository's own target directory.
fn built(name: &str) -> PathBuf {
    let path = repo_root()
        .join(r"target\x86_64-pc-windows-msvc\release")
        .join(name);
    assert!(path.is_file(), "blocked: build the Release {name} first");
    path
}

/// The `--host` value of every start here and its record label.
const HOST: &str = "claude-code";

/// An `Install` (the Gateway and synth copied by the helper) with the Release core and Worker copied beside them and
/// the Install's own synthetic settings written: mode G for claude-code, the synth copy registered by its absolute path
/// with the five tools the R1 table of gateway §11.1 needs (p4-server-registry S13), and `record: true`, which gives
/// the g-slow check its record. The core and the Worker derive their state root from this directory.
fn native(case: &str) -> Install {
    let install = Install::new(case);
    let settings = json!({"version": 3, "hosts": {HOST: {"mode": "G"}}, "record": true,
        "servers": {"synth": {"transport": "stdio", "command": install.synth(),
            "allow": ["echo", "blocks", "fail", "rpc-error", "slow"]}}});
    install.write_settings(settings.to_string());
    std::fs::copy(built(CORE_EXE), core_path(&install.bin)).unwrap();
    std::fs::copy(built(WORKER_EXE), install.bin.join(WORKER_EXE)).unwrap();
    install
}

/// As `native`, after one fixed run that makes the product create `runs` itself: a lock listing or a snapshot taken
/// before the first run would find no directory.
fn native_warm(case: &str) -> Install {
    let install = native(case);
    let mut gw = gateway(&install);
    let r = gw.run(&fixture("relay", "g-echo"));
    assert!(r.get("isError").is_none(), "blocked: the warm-up run: {r}");
    gw.close(Duration::from_secs(5));
    install
}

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
    /// The whole stderr once the Gateway exits; only when started with `start_capturing`.
    stderr: Option<Receiver<std::io::Result<Vec<u8>>>>,
    next: u64,
}

impl Gw {
    fn start(exe: &Path) -> Self {
        Self::start_with(exe, false)
    }

    /// As `start`, keeping stderr for `close_stderr`.
    fn start_capturing(exe: &Path) -> Self {
        Self::start_with(exe, true)
    }

    fn start_with(exe: &Path, capture: bool) -> Self {
        let mut child = Command::new(exe)
            .args(["serve", "--host", HOST])
            .env_remove(HINT_VAR)
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if capture {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().map(|e| {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(read_all(e));
            });
            rx
        });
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
            stderr,
            next: 2,
        };
        gw.send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
        );
        // A Gateway that exits at once usually means it could not start from the install: blocked, not a product failure.
        let first = gw
            .lines
            .recv_timeout(Duration::from_secs(10))
            .expect("blocked: no initialize response (did the install start?)");
        assert_eq!(serde_json::from_str::<Value>(&first).unwrap()["id"], 1);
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

    /// Waits until a Host search no longer marks the catalog incomplete (server-scale S5, S6): an in-code search reads
    /// the same catalog, which the collection sweep at serve start fills in the background.
    fn catalogued(&mut self) {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let id = self.next;
            self.next += 1;
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": "search_tools", "arguments": {"query": "echo"}}}));
            let r = self.recv(Duration::from_secs(10));
            assert_eq!(r["id"], json!(id));
            if r["result"]["structuredContent"].get("incomplete").is_none() {
                return;
            }
            assert!(
                Instant::now() < until,
                "blocked: the catalog stayed incomplete: {r}"
            );
            thread::sleep(Duration::from_millis(200));
        }
    }

    /// The result of one run, within the 26 s backstop plus a margin.
    fn run(&mut self, code: &str) -> Value {
        let id = self.start_run(code);
        let r = self.recv(Duration::from_secs(31));
        assert_eq!(r["id"], json!(id));
        r["result"].clone()
    }

    /// Closes stdin and waits up to `wait` for the exit; the exit status.
    fn close(mut self, wait: Duration) -> ExitStatus {
        self.stdin = None;
        let until = Instant::now() + wait;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "the Gateway did not exit in time");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// `close`, then the exit status and the Gateway's whole stderr; stderr missing, unread to its end or failed to
    /// read is blocked.
    fn close_stderr(mut self, wait: Duration) -> (ExitStatus, String) {
        let stderr = self.stderr.take();
        let status = self.close(wait);
        let read = stderr.and_then(|rx| rx.recv_timeout(Duration::from_secs(5)).ok());
        let text = captured(read).unwrap_or_else(|e| panic!("blocked: {e}"));
        (status, text)
    }
}

fn codemode(result: &Value) -> &Value {
    &result["structuredContent"]["codemode"]
}

/// A Gateway started from the install's own copy, on the Install's synthetic version 3 settings.
fn gateway(install: &Install) -> Gw {
    Gw::start(&install.gateway())
}

fn runs(install: &Install) -> PathBuf {
    state_dir(install).join("runs")
}

/// Names in the install's `runs` starting with `prefix`. A failed enumeration (a missing directory included) or an
/// unreadable name panics: an unproven lock state never reads as no lock.
fn locks(install: &Install, prefix: &str) -> BTreeSet<String> {
    std::fs::read_dir(runs(install))
        .expect("blocked: runs could not be enumerated")
        .map(|e| {
            e.ok()
                .and_then(|e| e.file_name().into_string().ok())
                .expect("blocked: a runs entry could not be read")
        })
        .filter(|n| n.starts_with(prefix))
        .collect()
}

/// The reviewed read-only residue snapshot of the install's state root into a new file under .local; None when it fails.
fn snapshot(install: &Install, label: &str) -> Option<Value> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let out = repo_root().join(format!(r".local\native-g\{label}-{stamp}.json"));
    std::fs::create_dir_all(out.parent().unwrap()).ok()?;
    let script = repo_root().join("crates/codemode-cli/tests/fixtures/residue-snapshot.ps1");
    let ok = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(script)
        .arg("-Out")
        .arg(&out)
        .arg("-StateRoot")
        .arg(state_dir(install))
        .stdin(Stdio::null())
        .status()
        .ok()?
        .success();
    ok.then(|| serde_json::from_slice(&std::fs::read(&out).ok()?).ok())
        .flatten()
}

/// Whether a snapshot is a complete observation: every field present, no read error and the named-object enumeration
/// ran to its end (STATUS_NO_MORE_ENTRIES). Anything else is unproven.
fn complete(s: &Value) -> bool {
    let arrays = [
        "mappings", "storage", "packages", "acno", "acl", "runs", "procs",
    ];
    s.get("at").is_some()
        && arrays
            .iter()
            .all(|k| s.get(*k).is_some_and(Value::is_array))
        && s["acno_last_status"] == "0x8000001A"
        && s["read_errors"] == 0
}

/// Whether `after` equals `before` outside the time field, with `expected` the only new `runs` entries (each
/// named and present); any other change, or an incomplete snapshot, is residue.
fn clean(before: &Value, after: &Value, expected: &[String]) -> bool {
    if !complete(before) || !complete(after) {
        return false;
    }
    let mut b = before.clone();
    let mut a = after.clone();
    let names = |v: &mut Value| -> Option<BTreeSet<String>> {
        let o = v.as_object_mut()?;
        o.remove("at");
        serde_json::from_value(o.remove("runs")?).ok()
    };
    let (Some(rb), Some(ra)) = (names(&mut b), names(&mut a)) else {
        return false;
    };
    let added: BTreeSet<String> = ra.difference(&rb).cloned().collect();
    a == b && rb.is_subset(&ra) && added == expected.iter().cloned().collect()
}

/// codemode* process identities (PID and creation time) from an independent query; None when the query fails or a
/// line does not parse, never an empty set.
fn processes() -> Option<BTreeSet<(u32, String)>> {
    let script = "Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'codemode*' } | ForEach-Object { \"$($_.ProcessId) $($_.CreationDate.ToFileTimeUtc())\" }";
    let out = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()?
        .lines()
        .map(|l| {
            let (p, c) = l.split_once(' ')?;
            Some((p.parse().ok()?, c.to_owned()))
        })
        .collect()
}

/// Waits until every process started since `before` is gone; a failed query never proves that.
fn task_processes_gone(before: &BTreeSet<(u32, String)>, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        if processes().is_some_and(|now| now.is_subset(before)) {
            return true;
        }
        if Instant::now() > until {
            return false;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// synth's fixed `blocks` content as an independent literal (synth/src/tools.rs `blocks_json`; the same copy is in
/// tests/results.rs): the expected whole `content` array of g-blocks.
fn blocks() -> Value {
    json!([
        {"type": "text", "text": "synth blocks", "_meta": {"synth/block": "text"}},
        {"type": "image", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==", "mimeType": "image/png", "_meta": {"synth/block": "image"}},
        {"type": "audio", "data": "UklGRiYAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQIAAACAgA==", "mimeType": "audio/wav", "_meta": {"synth/block": "audio"}},
        {"type": "resource_link", "uri": "synth://blocks/link", "name": "link", "mimeType": "text/plain",
         "_meta": {"synth/block": "resource_link"}},
        {"type": "resource",
         "resource": {"uri": "synth://blocks/embedded", "mimeType": "text/plain", "text": "embedded"},
         "_meta": {"synth/block": "resource"}},
    ])
}

/// Reads `r` to its end; any read error loses the whole read, so a valid-looking prefix is never evidence.
fn read_all(mut r: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    r.read_to_end(&mut bytes).map(|_| bytes)
}

/// Captured stderr text from a channel result: a missing delivery or a read error is no capture.
fn captured(read: Option<std::io::Result<Vec<u8>>>) -> Result<String, &'static str> {
    match read {
        Some(Ok(bytes)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Some(Err(_)) => Err("the Gateway's stderr could not be read to its end"),
        None => Err("the Gateway's stderr was not delivered"),
    }
}

/// R15: whether a record-producing Gateway's last published version is its final one: it exited with success (a
/// crash can leave an earlier good version without any diagnostic) and its stderr has no record-publication failure line.
fn record_is_final(exit_ok: bool, stderr: &str) -> bool {
    exit_ok && !stderr.contains(record::WRITE_FAILED_LINE)
}

/// The names in `dir`, listed completely: an entry error or a name that is not UTF-8 fails the whole listing.
fn list_names(dir: &Path) -> std::io::Result<BTreeSet<String>> {
    std::fs::read_dir(dir)?
        .map(|e| {
            e?.file_name()
                .into_string()
                .map_err(|_| std::io::Error::other("a name is not UTF-8"))
        })
        .collect()
}

/// The record directory's names before a record-writing Gateway starts; a directory not created yet is empty, any
/// other failure is blocked.
fn record_names_before(install: &Install) -> BTreeSet<String> {
    match list_names(&record::records_dir(&state_dir(install))) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        r => r.expect("blocked: the records directory could not be listed"),
    }
}

/// R15: the one record file the Gateway process `pid` published, among the names that are new since `before`
/// (ending `-<pid>.json`); none or several is an error, and an older file with the same ID is never picked.
fn pick_new(
    before: &BTreeSet<String>,
    after: &BTreeSet<String>,
    pid: u32,
) -> Result<String, String> {
    let suffix = format!("-{pid}.json");
    let new: Vec<&String> = after
        .difference(before)
        .filter(|n| n.ends_with(&suffix))
        .collect();
    match new[..] {
        [one] => Ok(one.clone()),
        _ => Err(format!("{} new record files for the Gateway", new.len())),
    }
}

/// R15: the record the closed Gateway `pid` published as a new file; anything unproven is blocked.
fn record_of(install: &Install, pid: u32, before: &BTreeSet<String>) -> Record {
    let dir = record::records_dir(&state_dir(install));
    let after = list_names(&dir).expect("blocked: the records directory could not be listed");
    let name = pick_new(before, &after, pid).unwrap_or_else(|e| panic!("blocked: {e}"));
    record::read(&dir.join(name)).expect("blocked: the record file could not be read")
}

/// One process of the independent query: image name, ID, creation time (FILETIME) and parent ID.
#[derive(Debug, PartialEq)]
struct Proc {
    name: String,
    pid: u32,
    created: u64,
    parent: u32,
}

/// All-or-nothing parse of the query output, one `PID CREATED PARENT NAME` line per process: empty output or any
/// line that does not parse is no observation.
fn parse_procs(text: &str) -> Option<Vec<Proc>> {
    let procs: Option<Vec<Proc>> = text
        .lines()
        .map(|l| {
            let mut f = l.splitn(4, ' ');
            Some(Proc {
                pid: f.next()?.parse().ok()?,
                created: f.next()?.parse().ok()?,
                parent: f.next()?.parse().ok()?,
                name: f.next().filter(|n| !n.is_empty())?.to_owned(),
            })
        })
        .collect();
    procs.filter(|p| !p.is_empty())
}

/// Whether `p` descends from `gateway` within 8 parent steps; a parent must be older than its child, so a reused
/// parent ID never links.
fn descends(procs: &[Proc], p: &Proc, gateway: u32) -> bool {
    let mut cur = p;
    for _ in 0..8 {
        let Some(up) = procs
            .iter()
            .find(|q| q.pid == cur.parent && q.created <= cur.created)
        else {
            return false;
        };
        if up.pid == gateway {
            return true;
        }
        cur = up;
    }
    false
}

/// R15: the sample's Worker (PID, creation time) when the query shows this Gateway's own synth child and a Worker,
/// absent `before`, that descends from the Gateway. Process presence only: it is not evidence of the downstream send.
fn sample_worker(
    procs: &[Proc],
    gateway: u32,
    before: &BTreeSet<(u32, String)>,
) -> Option<(u32, u64)> {
    let synth = procs
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case("codemode-synth-server.exe") && p.parent == gateway);
    let worker = procs.iter().find(|p| {
        p.name.eq_ignore_ascii_case("codemode-worker.exe")
            && !before.contains(&(p.pid, p.created.to_string()))
            && descends(procs, p, gateway)
    })?;
    synth.then_some((worker.pid, worker.created))
}

/// How a bounded observer ended.
#[derive(Debug, PartialEq)]
enum Bounded {
    /// Exited with success, its whole stdout read, all within the deadline.
    Output(String),
    /// No observation: failed, late, unreadable, or killed with its exit observed.
    Failed,
    /// Killed but its exit was not observed in time (PID): the observer may still run, the caller blocks.
    Unproven(u32),
}

/// Whether `exited` turns true within `bound` (polled; the bound is finite).
fn observe_exit(mut exited: impl FnMut() -> bool, bound: Duration) -> bool {
    let until = Instant::now() + bound;
    loop {
        if exited() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// The verdict on an observer that has exited: only success, in time, with its whole stdout read as UTF-8 counts. `now`
/// is taken after the output was received.
fn judge(
    now: Instant,
    until: Instant,
    success: bool,
    read: Option<std::io::Result<Vec<u8>>>,
) -> Bounded {
    match read {
        Some(Ok(bytes)) if success && now < until => {
            String::from_utf8(bytes).map_or(Bounded::Failed, Bounded::Output)
        }
        _ => Bounded::Failed,
    }
}

/// Runs `cmd` under one absolute deadline set before it starts; see [`Bounded`]. On expiry or a wait error only that
/// child is killed, and its exit is then polled for a short bound, never waited for without one. stdout is read on a
/// thread so a full pipe cannot stall the child, and the wait for it counts against the same deadline.
fn bounded_output(mut cmd: Command, budget: Duration) -> Bounded {
    let until = Instant::now() + budget;
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Bounded::Failed;
    };
    let pid = child.id();
    let reap = |child: &mut Child| {
        let _ = child.kill();
        let gone = observe_exit(
            || matches!(child.try_wait(), Ok(Some(_))),
            Duration::from_secs(2),
        );
        if gone {
            Bounded::Failed
        } else {
            Bounded::Unproven(pid)
        }
    };
    let Some(out) = child.stdout.take() else {
        return reap(&mut child);
    };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(read_all(out));
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
            _ => return reap(&mut child),
        }
    };
    let read = rx
        .recv_timeout(until.saturating_duration_since(Instant::now()))
        .ok();
    judge(Instant::now(), until, status.success(), read)
}

/// One independent query of every process, errors terminating, within `budget`: Ok(None) is no observation, Err(PID)
/// an observer whose end is unproven.
fn query_procs(budget: Duration) -> Result<Option<Vec<Proc>>, u32> {
    let script = "$ErrorActionPreference = 'Stop'; Get-CimInstance Win32_Process | ForEach-Object { $c = if ($_.CreationDate) { $_.CreationDate.ToFileTimeUtc() } else { 0 }; \"$($_.ProcessId) $c $($_.ParentProcessId) $($_.Name)\" }";
    let mut cmd = Command::new("pwsh");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    match bounded_output(cmd, budget) {
        Bounded::Output(text) => Ok(parse_procs(&text)),
        Bounded::Failed => Ok(None),
        Bounded::Unproven(pid) => Err(pid),
    }
}

/// Waits within the preparation bound (10 s, one deadline also bounding each query) for [`sample_worker`], then
/// settles 1 s and requires the same Worker to be present again (that query bounded to 5 s). An observer whose end is
/// unproven is not observed. Process-presence evidence only (shortcut: no output shows that synth received the slow
/// call, so Native dispatch-before-cancel stays unproven; upgrade when one exists).
fn wait_slow_in_flight(gateway: u32, before: &BTreeSet<(u32, String)>) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    let worker_in = |budget| match query_procs(budget) {
        Ok(procs) => Some(procs.and_then(|p| sample_worker(&p, gateway, before))),
        Err(pid) => {
            eprintln!("blocked: observer {pid} could not be confirmed ended");
            None
        }
    };
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let Some(seen) = worker_in(left) else {
            return false;
        };
        // The deadline is checked again before a match is accepted.
        if Instant::now() >= until {
            return false;
        }
        if let Some(worker) = seen {
            thread::sleep(Duration::from_secs(1));
            return worker_in(Duration::from_secs(5)) == Some(Some(worker));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// AC-12: each R1 fixture through the Release Gateway, with the R1 table and R9 forms.
#[test]
#[ignore = "Native: owner instruction only (m2-run-code AC-12, R15)"]
fn fixed_fixtures_end_to_end() {
    let install = native("native-g-fixed");
    let mut gw = gateway(&install);
    let ok = |r: &Value| {
        assert!(r.get("isError").is_none(), "{r}");
        let run = &r["structuredContent"]["codemode"]["run"];
        assert_eq!(
            (&run["status"], &run["cleanup"]),
            (&json!("completed"), &json!("verified")),
            "{r}"
        );
        (
            r["structuredContent"]["value"].clone(),
            run["calls"].clone(),
        )
    };

    let (value, calls) = ok(&gw.run(&fixture("relay", "g-echo")));
    assert_eq!(value["structuredContent"], json!({"message": "synthetic"}));
    assert_eq!(
        value["content"],
        json!([{"type": "text", "text": "{\"message\":\"synthetic\"}"}])
    );
    assert_eq!(
        (
            &calls[0]["state"],
            &calls[0]["route"],
            &calls[0]["tool_sends"]
        ),
        (&json!("response_received"), &json!("tool"), &json!(1))
    );

    let r = gw.run(&fixture("relay", "g-blocks"));
    let (value, _) = ok(&r);
    assert_eq!(value, Value::Null);
    // The whole array against the fixed oracle: types, order, payloads, annotations and `_meta` (review of PR #8).
    assert_eq!(r["content"], blocks(), "{r}");

    let (value, calls) = ok(&gw.run(&fixture("relay", "g-deny")));
    assert_eq!(
        value,
        json!(vec![
            json!([
                "ToolCallError",
                "not_dispatched",
                "AuthorizationDenied"
            ]);
            4
        ])
    );
    for c in calls.as_array().unwrap() {
        assert_eq!(
            (
                &c["state"],
                &c["route"],
                &c["tool_sends"],
                &c["metadata_sends"]
            ),
            (
                &json!("not_dispatched"),
                &json!("none"),
                &json!(0),
                &json!(0)
            )
        );
    }

    let (value, calls) = ok(&gw.run(&fixture("relay", "g-errors")));
    assert_eq!(
        value,
        json!({"fail_is_error": true, "rpc": ["ToolCallError", "response_received", "RpcError", -32000]})
    );
    assert_eq!(calls[1]["rpc_error_code"], -32000);

    gw.catalogued();
    let (value, calls) = ok(&gw.run(&fixture("relay", "g-discover")));
    assert_eq!(
        value,
        json!({"has_echo": true, "has_ts": true, "echoed": {"message": "found"}})
    );
    for c in &calls.as_array().unwrap()[..2] {
        assert_eq!(c["route"], "discovery");
    }
    // The search reads the catalog and sends nothing; the definition reads the live listing (server-scale S6).
    assert_eq!(calls[0]["metadata_sends"], 0);
    assert!(calls[1]["metadata_sends"].as_u64().unwrap() >= 1);
    assert_eq!(
        (&calls[2]["route"], &calls[2]["tool_sends"]),
        (&json!("tool"), &json!(1))
    );

    // g-slow on its own Gateway, whose record (the synthetic settings record) is read by its PID: one tool send and,
    // after synth's 7 s delay has passed, no late reply. rmcp in synth drops the reply of a cancelled request, and no Native output
    // counts cancel notifications, so neither is claimed here (spec R1, R15).
    let known = record_names_before(&install);
    let mut slow = Gw::start_capturing(&install.gateway());
    let slow_pid = slow.child.id();
    let r = slow.run(&fixture("relay", "g-slow"));
    let run = &codemode(&r)["run"];
    assert_eq!(codemode(&r)["error"], "Timeout");
    assert_eq!(
        (&run["status"], &run["cleanup"]),
        (&json!("timed_out"), &json!("verified"))
    );
    assert_eq!(
        (
            &run["calls"][0]["state"],
            &run["calls"][0]["downstream_state"]
        ),
        (&json!("cancel_requested"), &json!("outcome_unknown"))
    );
    assert_eq!(run["calls"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(
        run["calls"][0]["tool_sends"], 1,
        "one tool send, no retry: {r}"
    );
    // The call was sent before the result, so synth's reply (7 s) would be due within 7 s of it.
    thread::sleep(Duration::from_secs(8));
    let (exit, stderr) = slow.close_stderr(Duration::from_secs(5));
    // The product keeps its last good version when the final publication fails, and says so on stderr; a Gateway that
    // did not exit with success may never have reached the final publication.
    assert!(
        record_is_final(exit.success(), &stderr),
        "blocked: the final record version is unproven ({exit})"
    );
    let rec = record_of(&install, slow_pid, &known);
    assert_eq!((rec.profile.as_str(), rec.methods.tools_call), (HOST, 1));
    assert_eq!(rec.late_replies, 0, "no late reply reached the Gateway");

    let r = gw.run(&fixture("run-code", "throw"));
    assert_eq!(codemode(&r)["error"], "RuntimeError");
    assert_eq!(
        (
            &codemode(&r)["run"]["status"],
            &codemode(&r)["run"]["cleanup"]
        ),
        (&json!("failed"), &json!("verified"))
    );

    // The resource fixtures end as a failed run with the limit code; the Worker is reclaimed (cleanup verified).
    for name in ["cpu", "memory"] {
        let r = gw.run(&fixture("run-code", name));
        assert_eq!(
            codemode(&r)["error"],
            "ResourceLimitExceeded",
            "{name}: {r}"
        );
        assert_eq!(
            (
                &codemode(&r)["run"]["status"],
                &codemode(&r)["run"]["cleanup"]
            ),
            (&json!("failed"), &json!("verified")),
            "{name}: {r}"
        );
    }

    // Any code is admitted: a reviewed inline expression completes, and a reviewed hostile snippet (60 000 nested
    // parentheses, the code the engine test `hostile_source_ends_as_an_error` records for the same string) ends as a
    // RuntimeError with the Worker reclaimed.
    let (value, calls) = ok(&gw.run("1+1"));
    assert_eq!((value, calls), (json!(2), json!([])));
    let r = gw.run(&"(".repeat(60_000));
    assert_eq!(codemode(&r)["error"], "RuntimeError", "{r}");
    assert_eq!(
        (
            &codemode(&r)["run"]["status"],
            &codemode(&r)["run"]["cleanup"]
        ),
        (&json!("failed"), &json!("verified")),
        "{r}"
    );
    gw.close(Duration::from_secs(5));
    assert!(
        locks(&install, RUN_LOCK).is_empty(),
        "every verified run deleted its run lock"
    );
}

/// AC-13: a Host cancel and an EOF during `g-slow` end the run cooperatively: no response to the run, no task process
/// left, no run lock and no residue.
#[test]
#[ignore = "Native: owner instruction only (m2-run-code AC-13, R15)"]
fn cooperative_ends_during_g_slow() {
    let install = native_warm("native-g-coop");
    for eof in [false, true] {
        assert!(
            locks(&install, MAIN_LOCK).is_empty(),
            "a cleanup-uncertain lock exists: owner recovery first"
        );
        let before = snapshot(&install, "coop-before").expect("snapshot");
        let procs = processes().expect("blocked: the process query failed");
        let mut gw = gateway(&install);
        let id = gw.start_run(&fixture("relay", "g-slow"));
        // Finding 4: cancel or close only after process presence of this sample's synth and Worker (a proxy for the
        // slow call, not proof of its send), else the sample is blocked.
        if !wait_slow_in_flight(gw.child.id(), &procs) {
            gw.close(Duration::from_secs(31));
            panic!("blocked: the slow call was not observed in flight in time");
        }
        if eof {
            gw.close(Duration::from_secs(31));
        } else {
            gw.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}));
            gw.send(json!({"jsonrpc": "2.0", "id": 99, "method": "tools/list", "params": {}}));
            assert_eq!(
                gw.recv(Duration::from_secs(31))["id"],
                99,
                "no response to the cancelled run"
            );
            gw.close(Duration::from_secs(5));
        }
        assert!(task_processes_gone(&procs, Duration::from_secs(10)));
        assert!(locks(&install, RUN_LOCK).is_empty());
        assert!(
            clean(
                &before,
                &snapshot(&install, "coop-after").expect("snapshot"),
                &[]
            ),
            "residue"
        );
    }
}

/// How a kill sample ends the run.
#[derive(Clone, Copy)]
enum Kill {
    Gateway,
    Core,
    EofThenTree,
    TreeWithoutEof,
}

fn taskkill(pid: u32, tree: bool) {
    let pid = pid.to_string();
    let mut args = vec!["/PID", pid.as_str(), "/F"];
    if tree {
        args.push("/T");
    }
    let _ = Command::new("taskkill")
        .args(args)
        .stdin(Stdio::null())
        .output();
}

/// Whether `child` has exited within `wait` (try_wait polling, never an unbounded wait); a failed query is no exit.
fn exited_within(child: &mut Child, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(50)),
            _ => return false,
        }
    }
}

/// The one core started by the Gateway with PID `gateway`: its PID and exact creation time (FILETIME, as the core
/// writes it into its run lock); None when the query fails or finds no single core.
fn core_of(gateway: u32) -> Option<(u32, u64)> {
    let script = format!(
        "$c = @(Get-CimInstance Win32_Process -Filter \"ParentProcessId={gateway} AND Name='codemode.exe'\"); if ($c.Count -eq 1) {{ \"$($c[0].ProcessId) $((Get-Process -Id $c[0].ProcessId).StartTime.ToFileTimeUtc())\" }}"
    );
    let out = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let (pid, created) = text.trim().split_once(' ')?;
    Some((pid.parse().ok()?, created.parse().ok()?))
}

/// The owner identity in a run lock line: `RUN_ID\tUnknown\tTIME\tPID\tCREATION_TIME\n` (spec R10).
fn lock_owner(install: &Install, name: &str) -> Option<(u32, u64)> {
    let text = std::fs::read_to_string(runs(install).join(name)).ok()?;
    match text.strip_suffix('\n')?.split('\t').collect::<Vec<_>>()[..] {
        [id, "Unknown", _, pid, created] if name.ends_with(id) => {
            Some((pid.parse().ok()?, created.parse().ok()?))
        }
        _ => None,
    }
}

/// One kill sample under the R15 guard: refuse if any lock exists; wait for the core's run lock within the
/// preparation bound and tie its owner identity to this Gateway's core (else blocked, nothing killed); write the guard
/// synchronously before the kill (else kill nothing, CleanupFailed); after a core kill, the run's core-loss result is
/// verified and the original Gateway closed within a bound; after the kill, every task process is gone, a restarted Gateway's `run_code` and C-17 `echo` are
/// refused with CleanupFailed, the Unknown sample is appended to the main lock first, and the guard is deleted only
/// when the after-snapshot shows no residue. The run lock stays for owner recovery.
fn kill_sample(n: u32, how: Kill) {
    let mut shared = KILL_INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    if shared.is_none() {
        let left = earlier_kill_roots();
        assert!(
            left.is_empty(),
            "a kill-sample root of an earlier run remains: owner recovery first: {left:?}"
        );
    }
    let install = shared.get_or_insert_with(|| native_warm("native-g-kill"));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| kill_body(install, n, how)));
    // A sample that left no lock or run directory leaves nothing to carry: the root goes (it is removed on drop), and
    // the next sample starts a new one. Otherwise the root stays shared, so the next sample's owner-recovery check
    // finds the lock this one left and refuses, as a lock in a shared state root does.
    if !install.root.holds_product_state() && install.root.uncertain.load(Ordering::SeqCst) == 0 {
        *shared = None;
    }
    drop(shared);
    if let Err(panic) = outcome {
        panic::resume_unwind(panic);
    }
}

/// Kill-sample roots left by earlier processes: a clean sample's root is removed on drop, so any one left holds state
/// the owner must review first.
fn earlier_kill_roots() -> Vec<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("private local directory"));
    let own = format!("codemode-fixture-{}-", std::process::id());
    std::fs::read_dir(&base)
        .expect("blocked: the local application data directory could not be listed")
        .map(|e| e.expect("blocked: an entry could not be read").file_name())
        .filter_map(|n| n.into_string().ok())
        .filter(|n| {
            n.starts_with("codemode-fixture-")
                && n.ends_with("-native-g-kill")
                && !n.starts_with(&own)
        })
        .map(|n| base.join(n))
        .collect()
}

/// The `Install` the four kill samples share while one of them leaves state for the owner (see `kill_sample`). The
/// mutex also keeps the samples of one process one after another.
static KILL_INSTALL: Mutex<Option<Install>> = Mutex::new(None);

fn kill_body(install: &Install, n: u32, how: Kill) {
    assert!(
        locks(install, MAIN_LOCK).is_empty(),
        "a cleanup-uncertain lock exists: owner recovery first"
    );
    let before = snapshot(install, "kill-before")
        .filter(complete)
        .expect("snapshot before; sample blocked");
    let procs = processes().expect("blocked: the process query failed");
    let mut gw = gateway(install);
    let id = gw.start_run(&fixture("relay", "g-slow"));
    let until = Instant::now() + Duration::from_secs(10);
    let run_lock = loop {
        if let Some(name) = locks(install, RUN_LOCK).into_iter().next() {
            break name;
        }
        if Instant::now() > until {
            gw.close(Duration::from_secs(31));
            panic!("blocked: no run lock within the preparation bound; nothing was killed");
        }
        thread::sleep(Duration::from_millis(100));
    };
    let pid = gw.child.id();
    let core = core_of(pid);
    if core.is_none() || lock_owner(install, &run_lock) != core {
        gw.close(Duration::from_secs(31));
        panic!("blocked: the run lock is not tied to this sample's core; nothing was killed");
    }
    let (core, _) = core.unwrap();
    let guard = format!("{MAIN_LOCK}.ng-ctl-{n}");
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(runs(install).join(&guard))
        .and_then(|mut f| {
            f.write_all(format!("ng-ctl-{n}\tUnknown\n").as_bytes())?;
            f.sync_all()
        });
    if written.is_err() {
        gw.close(Duration::from_secs(31));
        panic!("CleanupFailed: the guard could not be written; nothing was killed");
    }
    match how {
        Kill::Gateway => taskkill(pid, false),
        Kill::Core => {
            taskkill(core, false);
            // R8: the core's loss ends the run with CleanupFailed; then the original Gateway closes within a bound.
            let r = gw.recv(Duration::from_secs(31));
            assert_eq!(r["id"], json!(id), "{r}");
            assert_eq!(codemode(&r["result"])["error"], "CleanupFailed", "{r}");
            gw.stdin = None;
        }
        Kill::EofThenTree => {
            gw.stdin = None;
            taskkill(pid, true);
        }
        Kill::TreeWithoutEof => taskkill(pid, true),
    }
    // The Gateway is killed or closed in every branch; task_processes_gone bounds the wait for it and its core.
    let gone = task_processes_gone(&procs, Duration::from_secs(31));
    let after = snapshot(install, "kill-after");
    // R15: the killed core's run directory, holding only its deny list, is the one expected entry besides the locks.
    let run_dir = run_lock[RUN_LOCK.len()..].to_owned();
    let lock_kept = runs(install).join(&run_lock).exists();
    let expected = kill_expected(
        matches!(how, Kill::EofThenTree),
        lock_kept,
        &run_lock,
        &guard,
    );
    if matches!(how, Kill::EofThenTree) {
        eprintln!(
            "R15 pair (a) outcome: {}",
            if lock_kept {
                "Gateway death"
            } else {
                "cooperative end"
            }
        );
    }
    let residue = !gone
        || (expected.contains(&run_dir) && !holds_only_deny_list(&runs(install).join(&run_dir)))
        || after.as_ref().is_none_or(|a| !clean(&before, a, &expected));
    // Reap the Gateway only once its exit is established; otherwise end this sample's own child, still bounded.
    if !gone {
        let _ = gw.child.kill();
    }
    let reaped = exited_within(&mut gw.child, Duration::from_secs(5));
    // The run lock refuses both paths before any Worker.
    let mut fresh = gateway(install);
    let r = fresh.run(&fixture("relay", "g-echo"));
    fresh.close(Duration::from_secs(5));
    let echo = Command::new(core_path(&install.bin))
        .args(["run-code", "--code"])
        .arg(repo_root().join("crates/codemode-cli/tests/fixtures/run-code/echo.js"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    // The fold rule: append the Unknown sample to the main lock before deleting any guard.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let folded = OpenOptions::new()
        .append(true)
        .create(true)
        .open(runs(install).join(MAIN_LOCK))
        .and_then(|mut f| {
            f.write_all(format!("ng-ctl-{n}\tUnknown\t{stamp}\n").as_bytes())?;
            f.sync_all()
        });
    assert!(
        folded.is_ok(),
        "CleanupFailed: the main lock append failed; every guard stays"
    );
    if !residue && reaped {
        std::fs::remove_file(runs(install).join(&guard)).unwrap();
    }
    // The install root holds the state this sample leaves (a run lock, the main lock, a guard); it is removed on drop
    // only when the sample ended clean and left no lock for the owner.
    if residue || !gone || !reaped || lock_kept {
        install.root.uncertain.fetch_add(1, Ordering::SeqCst);
    }
    assert!(gone, "a task process outlived the kill");
    assert!(
        reaped,
        "the sample's Gateway exit is unproven; the guard stays"
    );
    assert!(!residue, "residue after the kill; the guard stays");
    assert_eq!(codemode(&r)["error"], "CleanupFailed", "{r}");
    assert!(!echo.status.success());
    assert!(String::from_utf8_lossy(&echo.stdout).contains("CleanupFailed"));
    assert!(
        !expected.contains(&run_lock) || runs(install).join(&run_lock).is_file(),
        "the run lock stays for owner recovery"
    );
}

#[test]
#[ignore = "Native kill sample: owner instruction only, owner recovery before each (m2-run-code R15)"]
fn gateway_killed_mid_run() {
    kill_sample(1, Kill::Gateway);
}

#[test]
#[ignore = "Native kill sample: owner instruction only, owner recovery before each (m2-run-code R15)"]
fn core_killed_mid_run() {
    kill_sample(2, Kill::Core);
}

#[test]
#[ignore = "Native kill sample: owner instruction only, owner recovery before each (m2-run-code R15)"]
fn host_eof_then_tree_termination() {
    kill_sample(3, Kill::EofThenTree);
}

#[test]
#[ignore = "Native kill sample: owner instruction only, owner recovery before each (m2-run-code R15)"]
fn host_tree_termination_without_eof() {
    kill_sample(4, Kill::TreeWithoutEof);
}

/// R15: the expected new `runs` entries after a kill sample. Only pair (a) may end cooperatively, and then only
/// with the run lock gone (its core cleared it after `verified`); every other outcome keeps the run lock and directory.
fn kill_expected(eof_first: bool, lock_kept: bool, run_lock: &str, guard: &str) -> Vec<String> {
    if eof_first && !lock_kept {
        return vec![guard.to_owned()];
    }
    let run_dir = run_lock[RUN_LOCK.len()..].to_owned();
    vec![run_lock.to_owned(), run_dir, guard.to_owned()]
}

/// R15: whether a killed run's directory holds exactly one entry, the regular file `deny-list.txt`; a read error, a
/// link, a directory of that name or any other entry is residue.
fn holds_only_deny_list(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .and_then(|d| {
            d.map(|e| e.and_then(|e| Ok((e.file_name(), e.file_type()?.is_file()))))
                .collect::<Result<Vec<_>, _>>()
        })
        .is_ok_and(|entries| matches!(&entries[..], [(name, true)] if name == "deny-list.txt"))
}

/// A complete synthetic snapshot in the form of residue-snapshot.ps1.
#[cfg(test)]
fn synthetic_snapshot() -> Value {
    json!({"at": "t", "mappings": [], "storage": [], "packages": ["p"], "acno": ["a"],
        "acno_last_status": "0x8000001A", "acl": [{"path": ".", "sddl": "D:"}], "runs": ["r"],
        "procs": [], "read_errors": 0})
}

/// R15 (review C5): equal but incomplete snapshots are never clean, so they never permit deleting a guard.
#[test]
fn incomplete_snapshots_are_never_clean() {
    let good = synthetic_snapshot();
    assert!(clean(&good, &good, &[]));
    let incomplete: [fn(&mut Value); 5] = [
        |s| s["read_errors"] = json!(1),
        |s| drop(s.as_object_mut().unwrap().remove("runs")),
        |s| drop(s.as_object_mut().unwrap().remove("procs")),
        |s| s["acno"] = Value::Null,
        |s| s["acno_last_status"] = json!("0xC0000022"),
    ];
    for spoil in incomplete {
        let mut s = good.clone();
        spoil(&mut s);
        assert!(!clean(&s, &s, &[]), "{s}");
        assert!(!clean(&good, &s, &[]), "{s}");
    }
}

/// R15 (review of the kill-sample amendment): only the regular deny-list file is the expected run directory content.
#[test]
fn only_a_deny_list_file_is_expected() {
    let base = std::env::temp_dir().join(format!("ng-deny-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let case = |name: &str| {
        let d = base.join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    };
    let file = case("file");
    std::fs::write(file.join("deny-list.txt"), "x").unwrap();
    assert!(holds_only_deny_list(&file));
    let dir = case("dir");
    std::fs::create_dir(dir.join("deny-list.txt")).unwrap();
    assert!(!holds_only_deny_list(&dir));
    assert!(!holds_only_deny_list(&case("empty")));
    let extra = case("extra");
    std::fs::write(extra.join("deny-list.txt"), "x").unwrap();
    std::fs::write(extra.join("other"), "x").unwrap();
    assert!(!holds_only_deny_list(&extra));
    assert!(!holds_only_deny_list(&base.join("missing")));
    std::fs::remove_dir_all(&base).unwrap();
}

/// R15 (finding 1): a record counts only as a new file of this Gateway process; every other case is an error.
#[test]
fn record_selection_needs_exactly_one_new_file() {
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    let old = set(&["20260101T000000000Z-5.json"]);
    let both = set(&["20260101T000000000Z-5.json", "20261211T000000000Z-5.json"]);
    // An older file with the same ID is ignored.
    assert_eq!(
        pick_new(&old, &both, 5),
        Ok("20261211T000000000Z-5.json".to_owned())
    );
    // No new file: the old one is never taken.
    assert!(pick_new(&old, &old, 5).is_err());
    // Two new files for the ID; a new file of another process does not count.
    let two = set(&["a-5.json", "b-5.json"]);
    assert!(pick_new(&BTreeSet::new(), &two, 5).is_err());
    assert!(pick_new(&BTreeSet::new(), &set(&["a-6.json", "b-5.json.tmp"]), 5).is_err());
    // An enumeration failure is an error.
    assert!(list_names(&std::env::temp_dir().join("ng-no-such-records-dir")).is_err());
}

/// R15 (RR2-2): a new matching record is final only after a successful exit and a stderr without the failure line;
/// the exit status is a real one here (no process is started for the failing case's decision).
#[test]
fn a_record_is_final_only_after_a_clean_successful_exit() {
    let old = BTreeSet::new();
    let new: BTreeSet<String> = ["a-5.json".to_owned()].into();
    // A matching new record exists, but the Gateway did not exit with success: not final.
    assert!(pick_new(&old, &new, 5).is_ok());
    assert!(!record_is_final(false, ""));
    assert!(record_is_final(true, ""));
    let line = format!("x\n{}\n", record::WRITE_FAILED_LINE);
    assert!(!record_is_final(true, &line));
}

/// Reads valid-looking rows, then fails.
struct PartialThenError(bool);

impl Read for PartialThenError {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.0 {
            return Err(std::io::Error::other("read failed"));
        }
        self.0 = true;
        let rows = b"5 10 1 g.exe\n11 30 5 codemode-synth-server.exe\n";
        let n = rows.len().min(buf.len());
        buf[..n].copy_from_slice(&rows[..n]);
        Ok(n)
    }
}

/// R15 (RR2-1): a read error after valid-looking partial data is no evidence: not stderr, not an observation.
#[test]
fn a_read_error_is_never_evidence() {
    assert!(read_all(PartialThenError(false)).is_err());
    let partial = Some(read_all(PartialThenError(false)));
    assert!(captured(partial).is_err());
    assert!(captured(None).is_err());
    assert_eq!(captured(Some(Ok(b"ok".to_vec()))), Ok("ok".to_owned()));
    let (now, until) = (Instant::now(), Instant::now() + Duration::from_secs(10));
    let partial = Some(read_all(PartialThenError(false)));
    assert_eq!(judge(now, until, true, partial), Bounded::Failed);
}

/// R15 (RR2-3): only success, in time, with the whole output counts; a late completion is refused, and an exit that is
/// never observed is a bounded negative, not a wait.
#[test]
fn a_late_or_unreaped_observer_is_never_credited() {
    let until = Instant::now() + Duration::from_secs(10);
    let out = || Some(Ok(b"5 10 1 g.exe\n".to_vec()));
    let early = until - Duration::from_secs(1);
    assert_eq!(
        judge(early, until, true, out()),
        Bounded::Output("5 10 1 g.exe\n".to_owned())
    );
    assert_eq!(
        judge(until, until, true, out()),
        Bounded::Failed,
        "at the deadline"
    );
    assert_eq!(
        judge(until + Duration::from_secs(1), until, true, out()),
        Bounded::Failed,
        "late"
    );
    assert_eq!(judge(early, until, false, out()), Bounded::Failed);
    assert_eq!(judge(early, until, true, None), Bounded::Failed);
    assert_eq!(
        judge(early, until, true, Some(Ok(vec![0xff]))),
        Bounded::Failed
    );
    let started = Instant::now();
    assert!(!observe_exit(|| false, Duration::from_millis(100)));
    assert!(started.elapsed() < Duration::from_secs(2));
    let mut polls = 0;
    assert!(observe_exit(
        || {
            polls += 1;
            polls == 3
        },
        Duration::from_secs(2)
    ));
}

/// R15 (finding 2): the slow call shows as process presence only with this Gateway's own synth child and a new Worker
/// that descends from the Gateway.
#[test]
fn sample_worker_needs_own_synth_and_a_descendant_worker() {
    let before: BTreeSet<(u32, String)> = [(7, "70".to_owned())].into();
    let table = |text: &str| parse_procs(text).unwrap();
    // 5 Gateway, 6 core under it, 11 its synth, 12 a Worker under the core.
    let full = table(
        "5 10 1 codemode-gateway.exe\n6 20 5 codemode.exe\n11 30 5 codemode-synth-server.exe\n12 40 6 codemode-worker.exe",
    );
    assert_eq!(sample_worker(&full, 5, &before), Some((12, 40)));
    assert_eq!(
        sample_worker(&full, 6, &before),
        None,
        "synth is not 6's child"
    );
    // An unrelated new Worker is rejected.
    let stray = table(
        "5 10 1 codemode-gateway.exe\n11 30 5 codemode-synth-server.exe\n13 40 99 codemode-worker.exe\n99 1 1 other.exe",
    );
    assert_eq!(sample_worker(&stray, 5, &before), None);
    // No Worker yet, no synth yet, and a Worker present before the sample.
    assert_eq!(sample_worker(&full[..3], 5, &before), None);
    let no_synth = table("5 10 1 g.exe\n6 20 5 codemode.exe\n12 40 6 codemode-worker.exe");
    assert_eq!(sample_worker(&no_synth, 5, &before), None);
    let old = table("5 10 1 g.exe\n11 30 5 codemode-synth-server.exe\n7 70 5 codemode-worker.exe");
    assert_eq!(
        sample_worker(&old, 5, &before),
        None,
        "a Worker from before"
    );
    // A parent created after its child is a reused ID, not a link.
    let reused = table(
        "5 10 1 g.exe\n11 30 5 codemode-synth-server.exe\n12 40 6 codemode-worker.exe\n6 50 5 codemode.exe",
    );
    assert_eq!(sample_worker(&reused, 5, &before), None);
}

/// R15 (finding 3): the query output is all-or-nothing: empty, partial or malformed output is no observation.
#[test]
fn query_output_is_all_or_nothing() {
    assert!(parse_procs("5 10 1 codemode-gateway.exe\n9 0 0 Memory Compression").is_some());
    assert_eq!(parse_procs(""), None);
    assert_eq!(parse_procs("5 10 1 ok.exe\nbroken line"), None);
    assert_eq!(parse_procs("5 10 1 ok.exe\n6 x 1 bad.exe"), None);
    assert_eq!(parse_procs("5 10 1"), None);
    assert_eq!(parse_procs("5 10 1 ok.exe\n\n6 11 1 b.exe"), None);
}

/// R15 (finding 3): a command's output counts only when it exits with success within its budget; on expiry only the
/// observer is killed. ping stands in for a stalled query.
#[test]
fn bounded_output_is_finite_and_needs_success() {
    let cmd = |args: &[&str]| {
        let mut c = Command::new("cmd");
        c.args(["/C"]).args(args);
        c
    };
    let ok = bounded_output(cmd(&["echo", "hi"]), Duration::from_secs(10));
    assert!(matches!(ok, Bounded::Output(t) if t.trim() == "hi"));
    assert_eq!(
        bounded_output(cmd(&["exit", "3"]), Duration::from_secs(10)),
        Bounded::Failed
    );
    let started = Instant::now();
    let mut stalled = Command::new("ping");
    stalled.args(["-n", "30", "127.0.0.1"]);
    assert_eq!(
        bounded_output(stalled, Duration::from_millis(300)),
        Bounded::Failed
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// R15 pair (a): the cooperative outcome expects only the guard; every other case expects the run lock and directory.
#[test]
fn only_pair_a_may_end_cooperatively() {
    let (lock, guard) = ("cleanup-uncertain.relay-r1", "cleanup-uncertain.ng-ctl-3");
    let full = vec![lock.to_owned(), "r1".to_owned(), guard.to_owned()];
    assert_eq!(kill_expected(true, true, lock, guard), full);
    assert_eq!(
        kill_expected(true, false, lock, guard),
        vec![guard.to_owned()]
    );
    assert_eq!(kill_expected(false, true, lock, guard), full);
    // A missing run lock outside pair (a) is never cooperative: the full set stays expected, so the sample fails.
    assert_eq!(kill_expected(false, false, lock, guard), full);
}

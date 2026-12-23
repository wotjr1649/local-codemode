//! m2-run-code AC-12, AC-13 Native (spec R14, R15; p2-core-install K12): the Gateway that Cargo built for this test,
//! copied into a private `Install` (`<root>\bin`, `<root>` the state root) with the Release core and Worker beside it
//! and the Install's synthetic version 3 settings, relays to that core. Ignored: run only after this PC's support conditions are
//! rechecked (`doctor`) and the smoke Worker ran, one test at a time with --exact.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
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
use codemode_gateway::run::{BACKSTOP, CORE_EXE, PREPARATION, PRERUN_END, core_path};
use codemode_gateway::settings::Mode;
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
const PROCESSES: &str = "processes.";
/// The session's end bound (long-parallel-runs S6) plus a margin.
const CLOSE: Duration = PRERUN_END.saturating_add(Duration::from_secs(5));
/// conformance section 3: an added named object that is gone this much later is Windows' deferred cleanup.
const RECHECK: Duration = Duration::from_secs(10);
/// A set of runs of this file that needs no long wait: its longest script makes a 60 s call after a 10 s one.
const SET_WAIT: Duration = Duration::from_secs(120);
/// g-full's `timeout_seconds`, above the 120 s its calls may wait (conformance section 10).
const FULL_TIMEOUT: u64 = 180;
/// One process query on a busy PC.
const QUERY: Duration = Duration::from_secs(60);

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
    gw.close(CLOSE);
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
    /// The install's `runs`, which a failed row reports.
    runs: Option<PathBuf>,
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
            runs: exe
                .parent()
                .and_then(|bin| state_root(bin).ok())
                .map(|root| root.join("runs")),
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
        self.start_run_with(json!({"code": code}))
    }

    fn start_run_with(&mut self, arguments: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "run_code", "arguments": arguments}}));
        id
    }

    /// The results of the runs `ids`, in their order, whatever order they arrive in; no other response is taken.
    fn collect(&self, ids: &[u64], wait: Duration) -> Vec<Value> {
        let until = Instant::now() + wait;
        let mut got: Vec<Option<Value>> = vec![None; ids.len()];
        while got.iter().any(Option::is_none) {
            let r = self.recv(until.saturating_duration_since(Instant::now()));
            let at = ids.iter().position(|id| r["id"] == json!(id));
            let slot = &mut got[at.unwrap_or_else(|| panic!("an unexpected response: {r}"))];
            assert!(slot.is_none(), "answered twice: {r}");
            *slot = Some(r["result"].clone());
        }
        got.into_iter().flatten().collect()
    }

    /// No response is waiting and the Gateway still answers: no run sent so far has ended.
    fn all_running(&self) -> bool {
        matches!(self.lines.try_recv(), Err(mpsc::TryRecvError::Empty))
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

    /// The result of one run, within the backstop plus a margin.
    fn run(&mut self, code: &str) -> Value {
        self.run_with(json!({"code": code}))
    }

    fn run_with(&mut self, arguments: Value) -> Value {
        let id = self.start_run_with(arguments);
        let r = self.recv(BACKSTOP + Duration::from_secs(5));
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

/// Every way out of a row, a panic too, ends the session and waits for the Gateway: a test process that ended first
/// would kill it, its core and its Worker in the middle of their cleanup.
impl Drop for Gw {
    fn drop(&mut self) {
        // Before the session ends: its cores then release their locks, and the test root goes with them.
        if thread::panicking()
            && let Some(runs) = &self.runs
        {
            eprintln!("{}", evidence_now(runs));
        }
        self.stdin = None;
        exited_within(&mut self.child, CLOSE);
    }
}

fn codemode(result: &Value) -> &Value {
    &result["structuredContent"]["codemode"]
}

/// Whether a `run_code` result is a completed run. Its cleanup is `deferred` (long-parallel-runs S5): the Worker's
/// verified end shows as its run lock's removal.
fn completed(result: &Value) -> bool {
    let run = &codemode(result)["run"];
    result.get("isError").is_none() && run["status"] == "completed" && run["cleanup"] == "deferred"
}

/// Every one of `n` results completed with `met` and `own` true and a token of its own (g-shared, g-full).
fn own_tokens(results: &[Value], n: usize) -> Result<(), String> {
    let mut tokens = BTreeSet::new();
    for r in results {
        let value = &r["structuredContent"]["value"];
        if !completed(r) || value["met"] != true || value["own"] != true {
            return Err(format!("not a completed run that met and got its own: {r}"));
        }
        match value["token"].as_u64() {
            Some(token) if tokens.insert(token) => {}
            _ => return Err(format!("no token of its own: {r}")),
        }
    }
    (results.len() == n)
        .then_some(())
        .ok_or_else(|| format!("{} results of {n}", results.len()))
}

/// Whether a run failed with the core's error `code`.
fn failed_with(r: &Value, code: &str) -> bool {
    codemode(r)["error"] == code && codemode(r)["run"]["status"] == "failed"
}

fn heap_stopped(r: &Value) -> bool {
    failed_with(r, "ResourceLimitExceeded")
        && codemode(r)["run"]["error"]["limit"]["kind"] == "js_heap"
}

/// g-shared-heap, first set: the one script ends with `js_heap`, the seven beside it give their value.
fn mark_set(one: &Value, others: &[Value]) -> Result<(), String> {
    if !heap_stopped(one) {
        return Err(format!("g-mark did not end with js_heap: {one}"));
    }
    let good = |r: &&Value| completed(r) && r["structuredContent"]["value"] == json!(499_999);
    (others.len() == 7 && others.iter().filter(good).count() == 7)
        .then_some(())
        .ok_or_else(|| format!("not seven completed neighbours: {others:?}"))
}

/// g-shared-heap, second set: the one script ends with `js_heap`, the seven beside it with `WorkerTerminated`.
fn ceiling_set(one: &Value, others: &[Value]) -> Result<(), String> {
    if !heap_stopped(one) {
        return Err(format!("g-ceiling did not end with js_heap: {one}"));
    }
    let ended = |r: &&Value| failed_with(r, "WorkerTerminated");
    (others.len() == 7 && others.iter().filter(ended).count() == 7)
        .then_some(())
        .ok_or_else(|| format!("not seven ended neighbours: {others:?}"))
}

/// g-shared-end: each of eight runs failed with its first call answered and its second one, sent once, open when the
/// Worker ended.
fn ended_with_calls_open(results: &[Value]) -> Result<(), String> {
    let open = |r: &&Value| {
        let calls = &codemode(r)["run"]["calls"];
        failed_with(r, "WorkerTerminated")
            && calls.as_array().is_some_and(|c| c.len() == 2)
            && calls[0]["state"] == "response_received"
            && calls[0]["tool_sends"] == 1
            && calls[1]["state"] == "outcome_unknown"
            && calls[1]["tool_sends"] == 1
    };
    (results.len() == 8 && results.iter().filter(open).count() == 8)
        .then_some(())
        .ok_or_else(|| format!("not eight runs ended with a call open: {results:?}"))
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
        "mappings", "storage", "packages", "families", "acno", "acl", "runs", "procs",
    ];
    s.get("at").is_some()
        && arrays
            .iter()
            .all(|k| s.get(*k).is_some_and(Value::is_array))
        && s["acno_last_status"] == "0x8000001A"
        && s["read_errors"] == 0
}

/// The named-object entries a comparison leaves out, by rule of conformance section 3. Counts only: an entry is a SID.
#[derive(Debug, Default, PartialEq)]
struct LeftOut {
    removed: usize,
    gone_later: usize,
    other_app: usize,
}

/// Whether an entry of `group` in the snapshot `s` is an installed app's (conformance section 3): its name is a family
/// that `s` lists, and the SID that goes with it (the mapping itself, or every mapping of that moniker) is the one the
/// snapshot derived from the name.
fn app_entry(s: &Value, group: &str, entry: &Value) -> bool {
    let is_mapping = group == "mappings";
    let Some(name) = (if is_mapping { &entry["moniker"] } else { entry }).as_str() else {
        return false;
    };
    let same = |v: &Value, want: &str| v.as_str().is_some_and(|x| x.eq_ignore_ascii_case(want));
    let family = |f: &&Value| same(&f["name"], name);
    let Some(sid) = s["families"]
        .as_array()
        .and_then(|all| all.iter().find(family)?["sid"].as_str())
    else {
        return false;
    };
    if is_mapping {
        return same(&entry["sid"], sid);
    }
    s["mappings"].as_array().is_some_and(|all| {
        all.iter()
            .filter(|m| same(&m["moniker"], name))
            .all(|m| same(&m["sid"], sid))
    })
}

/// The named-object group of two complete snapshots: what is left out, or None when an addition counts. A removed
/// entry, an added one of an app that `before` already registers or `after` lists as installed, and an added one that is
/// gone in the snapshot `later` takes are no residue; without a complete `later` an addition counts.
fn named_objects(
    before: &Value,
    after: &Value,
    later: impl FnOnce() -> Option<Value>,
) -> Option<LeftOut> {
    let names = |s: &Value| serde_json::from_value::<BTreeSet<String>>(s["acno"].clone()).ok();
    let (was, is) = (names(before)?, names(after)?);
    let registered = before["mappings"].as_array()?;
    let installed = after["families"].as_array()?;
    let (other, own): (Vec<&String>, Vec<&String>) = is.difference(&was).partition(|name| {
        registered
            .iter()
            .chain(installed)
            .filter_map(|m| m["sid"].as_str())
            .any(|sid| sid.eq_ignore_ascii_case(name))
    });
    if !own.is_empty() {
        let stays = names(&later().filter(complete)?)?;
        if own.iter().any(|name| stays.contains(*name)) {
            return None;
        }
    }
    Some(LeftOut {
        removed: was.difference(&is).count(),
        gone_later: own.len(),
        other_app: other.len(),
    })
}

/// Whether `after` equals `before` outside the time field, the family list, the named-object group and the entries of
/// installed apps ([`app_entry`]: added ones judged by `after`, removed ones by `before`), with `expected` the only new
/// `runs` entries (each named and present); any other change, an addition [`named_objects`] counts, or an incomplete
/// snapshot is residue. What is left out is printed.
fn clean(
    before: &Value,
    after: &Value,
    expected: &[String],
    later: impl FnOnce() -> Option<Value>,
) -> bool {
    if !complete(before) || !complete(after) {
        return false;
    }
    let mut b = before.clone();
    let mut a = after.clone();
    let names = |v: &mut Value| -> Option<BTreeSet<String>> {
        let o = v.as_object_mut()?;
        o.remove("at");
        o.remove("acno");
        o.remove("families");
        serde_json::from_value(o.remove("runs")?).ok()
    };
    let (Some(rb), Some(ra)) = (names(&mut b), names(&mut a)) else {
        return false;
    };
    let added: BTreeSet<String> = ra.difference(&rb).cloned().collect();
    let mut apps = 0;
    for group in ["mappings", "storage", "packages"] {
        let (Some(was), Some(is)) = (before[group].as_array(), after[group].as_array()) else {
            return false;
        };
        let keep = |s: &Value, entries: &[Value], others: &[Value]| -> Vec<Value> {
            entries
                .iter()
                .filter(|e| others.contains(e) || !app_entry(s, group, e))
                .cloned()
                .collect()
        };
        let (kept_was, kept_is) = (keep(before, was, is), keep(after, is, was));
        apps += was.len() - kept_was.len() + is.len() - kept_is.len();
        b[group] = Value::Array(kept_was);
        a[group] = Value::Array(kept_is);
    }
    if a != b || !rb.is_subset(&ra) || added != expected.iter().cloned().collect() {
        return false;
    }
    let Some(left) = named_objects(before, after, later) else {
        return false;
    };
    if left != LeftOut::default() || apps != 0 {
        eprintln!(
            "residue check, left out (conformance section 3): named objects removed={} gone_after_10s={} other_app={}; mappings/storage/packages other_app={apps}",
            left.removed, left.gone_later, left.other_app
        );
    }
    true
}

/// [`clean`] against the install as it is now, with the second snapshot of conformance section 3 when one is needed; no
/// snapshot is residue.
fn unchanged(install: &Install, before: &Value, label: &str) -> bool {
    snapshot(install, label).is_some_and(|after| {
        clean(before, &after, &[], || {
            thread::sleep(RECHECK);
            snapshot(install, &format!("{label}-recheck"))
        })
    })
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

/// The record file of the label and mode of these tests' Gateways: one file for every process of that label and mode, so
/// the newest write wins.
fn record_file(install: &Install) -> PathBuf {
    record::records_dir(&state_dir(install)).join(record::file_name(HOST, Mode::G))
}

/// The bytes of that file before a record-writing Gateway starts; a file not created yet is None, any other failure
/// is blocked.
fn record_before(install: &Install) -> Option<Vec<u8>> {
    match std::fs::read(record_file(install)) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!("blocked: the record file could not be read ({e})"),
    }
}

/// R15: the record the closed Gateway published: the file read after its exit must exist, be valid and differ from
/// what it was before the Gateway started, so an older version is never taken as this Gateway's.
fn pick_changed(before: Option<&[u8]>, after: Option<&[u8]>) -> Result<Record, String> {
    let after = after.ok_or("no record file")?;
    if before == Some(after) {
        return Err("the record file did not change".to_owned());
    }
    Record::parse(after).ok_or_else(|| "the record file is not a valid record".to_owned())
}

/// R15: the record the closed Gateway published; anything unproven is blocked.
fn record_of(install: &Install, before: Option<&[u8]>) -> Record {
    let after = std::fs::read(record_file(install)).ok();
    pick_changed(before, after.as_deref()).unwrap_or_else(|e| panic!("blocked: {e}"))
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
    let worker = workers_of(procs, gateway, before).into_iter().next();
    worker.filter(|_| synth)
}

/// The Workers (PID, creation time), absent `before`, that descend from the Gateway.
fn workers_of(procs: &[Proc], gateway: u32, before: &BTreeSet<(u32, String)>) -> Vec<(u32, u64)> {
    procs
        .iter()
        .filter(|p| {
            p.name.eq_ignore_ascii_case("codemode-worker.exe")
                && !before.contains(&(p.pid, p.created.to_string()))
                && descends(procs, p, gateway)
        })
        .map(|p| (p.pid, p.created))
        .collect()
}

/// [`workers_of`] from one query; no observation blocks the row.
fn workers(gateway: u32, before: &BTreeSet<(u32, String)>) -> Vec<(u32, u64)> {
    let procs = query_procs(QUERY)
        .unwrap_or_else(|pid| panic!("blocked: observer {pid} could not be confirmed ended"));
    workers_of(
        &procs.expect("blocked: the process query failed"),
        gateway,
        before,
    )
}

/// The one Worker of the Gateway's session.
fn only_worker(gateway: u32, before: &BTreeSet<(u32, String)>) -> (u32, u64) {
    match workers(gateway, before)[..] {
        [worker] => worker,
        ref found => panic!("not one Worker: {found:?}"),
    }
}

/// Whether `holds` turns true within `bound`, checked twice a second.
fn within(bound: Duration, mut holds: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + bound;
    loop {
        if holds() {
            return true;
        }
        if Instant::now() > until {
            return false;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// What every row ends with (conformance section 10): the Gateway exits with success within the session's bound, no
/// task process or lock is left, and the snapshot equals the one taken before the row.
fn leaves_nothing(
    gw: Gw,
    install: &Install,
    procs: &BTreeSet<(u32, String)>,
    before: &Value,
    label: &str,
) {
    assert!(
        gw.close(CLOSE).success(),
        "the Gateway did not exit with success"
    );
    no_residue(install, procs, before, label);
}

fn no_residue(install: &Install, procs: &BTreeSet<(u32, String)>, before: &Value, label: &str) {
    assert!(task_processes_gone(procs, Duration::from_secs(10)));
    for name in [MAIN_LOCK, PROCESSES] {
        let left = locks(install, name);
        assert!(left.is_empty(), "left:\n{}", evidence_now(&runs(install)));
    }
    assert!(unchanged(install, before, label), "residue");
}

/// What a failed row says about the locks in `runs` before its root is removed: no ID, process ID, SID or path. A lock
/// whose core still runs is that core's own; one whose core ended was left by a cleanup that was not Verified, or by a
/// removal that failed. `alive` is (process ID, creation time) of the running processes, None when unknown.
fn lock_evidence(runs: &Path, alive: Option<&[(u32, u64)]>, now: u64) -> String {
    let Ok(entries) = std::fs::read_dir(runs) else {
        return "lock evidence: runs could not be read".into();
    };
    // CIM gives creation times to the microsecond, truncated or rounded, the files to 100 ns.
    let state = |pid: Option<&str>, created: Option<&str>| {
        let pid: Option<u32> = pid.and_then(|v| v.parse().ok());
        let created: Option<u64> = created.and_then(|v| v.parse().ok());
        match (alive, pid, created) {
            (Some(alive), Some(pid), Some(created)) => {
                let same = |p: &(u32, u64)| p.0 == pid && p.1.abs_diff(created) <= 10;
                if alive.iter().any(same) {
                    "alive"
                } else {
                    "ended"
                }
            }
            _ => "unknown",
        }
    };
    let read = |name: String| std::fs::read_to_string(runs.join(name)).ok();
    let mut ids = BTreeSet::new();
    let mut said = String::from("lock evidence:");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(id) = name
            .strip_prefix(RUN_LOCK)
            .or_else(|| name.strip_prefix(PROCESSES))
        {
            ids.insert(id.to_owned());
        } else if name.starts_with(MAIN_LOCK) {
            said += "\n a lock that is not a run lock";
        }
    }
    for (n, id) in ids.iter().enumerate() {
        said += &format!("\n core {}: ", n + 1);
        match read(format!("{RUN_LOCK}{id}")) {
            Some(lock) => {
                let f: Vec<&str> = lock.trim_end().split('\t').collect();
                let age = f.get(2).and_then(|t| t.parse::<u64>().ok());
                said += &format!(
                    "lock written {} s ago, core {}",
                    age.map_or("?".into(), |t| now.saturating_sub(t).to_string()),
                    state(f.get(3).copied(), f.get(4).copied())
                );
            }
            None => said += "no readable lock",
        }
        for line in read(format!("{PROCESSES}{id}")).unwrap_or_default().lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let role = match f[0] {
                "launcher" => "launcher",
                "worker" => "worker",
                _ => "unknown role",
            };
            said += &format!(", {role} {}", state(f.get(1).copied(), f.get(2).copied()));
        }
    }
    said
}

/// [`lock_evidence`] of this moment. It does not panic: it also runs while a row unwinds.
fn evidence_now(runs: &Path) -> String {
    // The bounded query: a stuck one must not keep a failed row from its verdict.
    let alive: Option<Vec<(u32, u64)>> = query_procs(QUERY)
        .ok()
        .flatten()
        .map(|all| all.into_iter().map(|p| (p.pid, p.created)).collect());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    lock_evidence(runs, alive.as_deref(), now)
}

/// What a row starts from: a warm install with no main lock, its snapshot and the processes already running.
fn row(case: &str) -> (Install, Value, BTreeSet<(u32, String)>) {
    let install = native_warm(case);
    assert!(
        locks(&install, MAIN_LOCK).is_empty(),
        "a cleanup-uncertain lock exists: owner recovery first"
    );
    let before = snapshot(&install, &format!("{case}-before")).expect("snapshot");
    let procs = processes().expect("blocked: the process query failed");
    (install, before, procs)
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

/// Waits within the preparation bound ([`PREPARATION`], one deadline also bounding each query) for [`sample_worker`], then
/// settles 1 s and requires the same Worker to be present again (that query bounded to 5 s). An observer whose end is
/// unproven is not observed. Process-presence evidence only (shortcut: no output shows that synth received the slow
/// call, so Native dispatch-before-cancel stays unproven; upgrade when one exists).
fn wait_slow_in_flight(gateway: u32, before: &BTreeSet<(u32, String)>) -> bool {
    let until = Instant::now() + PREPARATION;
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
    let (install, before, procs) = row("native-g-fixed");
    let mut gw = gateway(&install);
    let ok = |r: &Value| {
        assert!(r.get("isError").is_none(), "{r}");
        let run = &r["structuredContent"]["codemode"]["run"];
        assert_eq!(
            (&run["status"], &run["cleanup"]),
            (&json!("completed"), &json!("deferred")),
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

    // g-slow on its own Gateway, whose record (the synthetic settings record) is the file its last write changed: one tool send and,
    // after synth's 7 s delay has passed, no late reply. rmcp in synth drops the reply of a cancelled request, and no Native output
    // counts cancel notifications, so neither is claimed here (spec R1, R15).
    let known = record_before(&install);
    let mut slow = Gw::start_capturing(&install.gateway());
    let r = slow.run_with(json!({"code": fixture("relay", "g-slow"), "timeout_seconds": 5}));
    let run = &codemode(&r)["run"];
    assert_eq!(codemode(&r)["error"], "Timeout");
    assert_eq!(
        (&run["status"], &run["cleanup"]),
        (&json!("timed_out"), &json!("deferred"))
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
    let (exit, stderr) = slow.close_stderr(CLOSE);
    // The product keeps its last good version when the final publication fails, and says so on stderr; a Gateway that
    // did not exit with success may never have reached the final publication.
    assert!(
        record_is_final(exit.success(), &stderr),
        "blocked: the final record version is unproven ({exit})"
    );
    let rec = record_of(&install, known.as_deref());
    assert_eq!((rec.profile.as_str(), rec.methods.tools_call), (HOST, 1));
    assert_eq!(rec.late_replies, 0, "no late reply reached the Gateway");

    let r = gw.run(&fixture("run-code", "throw"));
    assert_eq!(codemode(&r)["error"], "RuntimeError");
    assert_eq!(
        (
            &codemode(&r)["run"]["status"],
            &codemode(&r)["run"]["cleanup"]
        ),
        (&json!("failed"), &json!("deferred"))
    );

    // The resource fixtures end as a failed run with the limit code; the Worker's verified cleanup shows as no run lock at the end.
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
            (&json!("failed"), &json!("deferred")),
            "{name}: {r}"
        );
    }

    // Any code is admitted: a reviewed inline expression completes, and a reviewed hostile snippet (60 000 nested
    // parentheses, the code the engine test `hostile_source_ends_as_an_error` records for the same string) ends as a
    // RuntimeError.
    let (value, calls) = ok(&gw.run("1+1"));
    assert_eq!((value, calls), (json!(2), json!([])));
    let r = gw.run(&"(".repeat(60_000));
    assert_eq!(codemode(&r)["error"], "RuntimeError", "{r}");
    assert_eq!(
        (
            &codemode(&r)["run"]["status"],
            &codemode(&r)["run"]["cleanup"]
        ),
        (&json!("failed"), &json!("deferred")),
        "{r}"
    );
    leaves_nothing(gw, &install, &procs, &before, "fixed-after");
    assert!(
        locks(&install, RUN_LOCK).is_empty(),
        "every Worker's cleanup was verified and its run lock deleted"
    );
}

/// AC-13: a Host cancel and an EOF during `g-open`'s calls end the run cooperatively: no response to the run, no task process
/// left, no run lock and no residue.
#[test]
#[ignore = "Native: owner instruction only (m2-run-code AC-13, R15)"]
fn cooperative_ends_during_an_open_call() {
    let install = native_warm("native-g-coop");
    for eof in [false, true] {
        assert!(
            locks(&install, MAIN_LOCK).is_empty(),
            "a cleanup-uncertain lock exists: owner recovery first"
        );
        let before = snapshot(&install, "coop-before").expect("snapshot");
        let procs = processes().expect("blocked: the process query failed");
        let mut gw = gateway(&install);
        let id = gw.start_run(&fixture("relay", "g-open"));
        // Finding 4: cancel or close only after process presence of this sample's synth and Worker (a proxy for the
        // slow call, not proof of its send), else the sample is blocked.
        if !wait_slow_in_flight(gw.child.id(), &procs) {
            gw.close(BACKSTOP + Duration::from_secs(5));
            panic!("blocked: the slow call was not observed in flight in time");
        }
        if eof {
            gw.close(BACKSTOP + Duration::from_secs(5));
        } else {
            gw.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}));
            gw.send(json!({"jsonrpc": "2.0", "id": 99, "method": "tools/list", "params": {}}));
            assert_eq!(
                gw.recv(BACKSTOP + Duration::from_secs(5))["id"],
                99,
                "no response to the cancelled run"
            );
            gw.close(CLOSE);
        }
        assert!(task_processes_gone(&procs, Duration::from_secs(10)));
        assert!(locks(&install, RUN_LOCK).is_empty());
        assert!(unchanged(&install, &before, "coop-after"), "residue");
    }
}

/// long-parallel-runs S9: the first Native check of the lock fix. The warm-up is one `run_code` that completes, so its
/// container passed the check at Ready; then two sessions on one install start at the same time and both complete,
/// although each may find the other's run lock.
#[test]
#[ignore = "Native: owner instruction only (long-parallel-runs S9)"]
fn two_sessions_starting_together_both_complete() {
    let install = native_warm("native-g-two");
    assert!(
        locks(&install, MAIN_LOCK).is_empty(),
        "a cleanup-uncertain lock exists: owner recovery first"
    );
    let before = snapshot(&install, "two-before").expect("snapshot");
    let procs = processes().expect("blocked: the process query failed");
    let mut sessions = [gateway(&install), gateway(&install)];
    let code = fixture("relay", "g-echo");
    // Both Gateways are initialized already, so the two starts begin together.
    let ids = [sessions[0].start_run(&code), sessions[1].start_run(&code)];
    // Without two run locks at once, a pass would not show that a start goes on beside another's lock.
    let overlapped = observe_exit(|| locks(&install, RUN_LOCK).len() == 2, PREPARATION);
    for (gw, id) in sessions.iter().zip(ids) {
        let r = gw.recv(BACKSTOP + Duration::from_secs(5));
        assert_eq!(r["id"], json!(id));
        assert!(completed(&r["result"]), "{r}");
    }
    for gw in sessions {
        gw.close(CLOSE);
    }
    assert!(
        overlapped,
        "blocked: the two runs were not observed to overlap"
    );
    assert!(task_processes_gone(&procs, Duration::from_secs(10)));
    assert!(locks(&install, MAIN_LOCK).is_empty());
    assert!(locks(&install, PROCESSES).is_empty());
    assert!(unchanged(&install, &before, "two-after"), "residue");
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

/// What the sample's Gateway holds when it is killed.
#[derive(Clone, Copy, PartialEq)]
enum Load {
    /// One `g-open` in its calls.
    One,
    /// Eight `g-open` in one Worker.
    Eight,
    /// A Ready Worker without a script.
    Idle,
}

/// One kill sample under the R15 guard (long-parallel-runs S11 `g-killed`): refuse if any lock exists; wait for the
/// core's run lock within the preparation bound, tie its owner identity to this Gateway's core and wait for the load
/// to be in place (else blocked, nothing killed); write the guard synchronously before the kill (else kill nothing,
/// CleanupFailed); after a core kill, the run's core-loss result is verified and the original Gateway closed within a
/// bound; once every task process is gone the sample removes its own guard, and the next start must succeed and leave
/// nothing of the killed run ([`next_start`]). Only a sample that does not match is appended to the main lock.
fn kill_sample(n: u32, how: Kill, load: Load) {
    let mut shared = KILL_INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    if shared.is_none() {
        let left = earlier_kill_roots();
        assert!(
            left.is_empty(),
            "a kill-sample root of an earlier run remains: owner recovery first: {left:?}"
        );
    }
    let install = shared.get_or_insert_with(|| native_warm("native-g-kill"));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| kill_body(install, n, how, load)));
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

/// The `Install` the kill samples share while one of them leaves state for the owner (see `kill_sample`). The
/// mutex also keeps the samples of one process one after another.
static KILL_INSTALL: Mutex<Option<Install>> = Mutex::new(None);

fn kill_body(install: &Install, n: u32, how: Kill, load: Load) {
    assert!(
        locks(install, MAIN_LOCK).is_empty(),
        "a cleanup-uncertain lock exists: owner recovery first"
    );
    // The next start's `run-code` makes one mock call, which this file alone allows (run-code spec section 4).
    std::fs::write(
        state_dir(install).join("mock-broker.json"),
        r#"{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"}]}"#,
    )
    .expect("blocked: the allow file could not be written");
    let before = snapshot(install, "kill-before")
        .filter(complete)
        .expect("snapshot before; sample blocked");
    let procs = processes().expect("blocked: the process query failed");
    let mut gw = gateway(install);
    if load != Load::One {
        // The Worker is Ready, so every script of the load goes to it.
        let r = gw.run(&fixture("relay", "g-echo"));
        assert!(completed(&r), "blocked: the run before the load: {r}");
    }
    let scripts = match load {
        Load::One => 1,
        Load::Eight => 8,
        Load::Idle => 0,
    };
    let open = fixture("relay", "g-open");
    let ids: Vec<u64> = (0..scripts).map(|_| gw.start_run(&open)).collect();
    let until = Instant::now() + PREPARATION;
    let run_lock = loop {
        if let Some(name) = locks(install, RUN_LOCK).into_iter().next() {
            break name;
        }
        if Instant::now() > until {
            gw.close(BACKSTOP + Duration::from_secs(5));
            panic!("blocked: no run lock within the preparation bound; nothing was killed");
        }
        thread::sleep(Duration::from_millis(100));
    };
    let pid = gw.child.id();
    let core = core_of(pid);
    if core.is_none() || lock_owner(install, &run_lock) != core {
        gw.close(BACKSTOP + Duration::from_secs(5));
        panic!("blocked: the run lock is not tied to this sample's core; nothing was killed");
    }
    let (core, _) = core.unwrap();
    // The run lock exists before the launcher does; a kill in mid-run needs the Worker and its scripts' calls.
    let loaded = match load {
        Load::One => wait_slow_in_flight(pid, &procs),
        Load::Eight => {
            // Past the 10 s of g-open's first call: no run has ended, and one Worker holds all eight. That is evidence
            // by place and process, not by received calls: synth records none.
            thread::sleep(Duration::from_secs(12));
            workers(pid, &procs).len() == 1 && gw.all_running()
        }
        Load::Idle => workers(pid, &procs).len() == 1,
    };
    if !loaded {
        gw.close(BACKSTOP + Duration::from_secs(5));
        panic!("blocked: the load was not observed in time; nothing was killed");
    }
    if load == Load::Eight {
        eprintln!(
            "g-killed, eight scripts: loaded by place and process (one Worker, no response), not by calls synth received"
        );
    }
    if write_guard(&runs(install), n).is_err() {
        gw.close(BACKSTOP + Duration::from_secs(5));
        panic!("CleanupFailed: the guard could not be written; nothing was killed");
    }
    match how {
        Kill::Gateway => taskkill(pid, false),
        Kill::Core => {
            taskkill(core, false);
            // R8: the core's loss ends the run with CleanupFailed; then the original Gateway closes within a bound.
            let r = gw.recv(BACKSTOP + Duration::from_secs(5));
            assert_eq!(r["id"], json!(ids[0]), "{r}");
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
    // Reap the Gateway only once its exit is established; otherwise end this sample's own child, still bounded.
    if !gone {
        let _ = gw.child.kill();
    }
    let reaped = exited_within(&mut gw.child, Duration::from_secs(5));
    if matches!(how, Kill::EofThenTree) {
        eprintln!(
            "R15 pair (a) outcome: {}",
            if runs(install).join(&run_lock).exists() {
                "Gateway death"
            } else {
                "cooperative end"
            }
        );
    }
    // R15: a killed run's directory, when the core did not remove it, holds only its deny list.
    let id = &run_lock[RUN_LOCK.len()..];
    let run_dir = runs(install).join(id);
    let there = |name: &str| matches!(runs(install).join(name).try_exists(), Ok(true));
    let processes_file = format!("processes.{id}");
    let verdict = if !gone {
        Err("a task process outlived the kill".to_owned())
    } else if !reaped {
        Err("the sample's Gateway exit is unproven".to_owned())
    } else if !left_for_the_next_start(how, there(&run_lock), there(&processes_file)) {
        Err("the run ended before the kill".to_owned())
    } else if !matches!(run_dir.try_exists(), Ok(false)) && !holds_only_deny_list(&run_dir) {
        Err("the killed run's directory holds more than its deny list".to_owned())
    } else {
        // Whatever ends the next start early is a sample that does not match, so it is caught, not passed on.
        panic::catch_unwind(AssertUnwindSafe(|| {
            // The guard has done its work, and it would refuse the start that has to succeed.
            std::fs::remove_file(runs(install).join(format!("{MAIN_LOCK}.ng-ctl-{n}"))).unwrap();
            next_start(install, &before, &procs, &run_lock)
        }))
        .unwrap_or_else(|_| Err("the next start was not observed (see the panic above)".to_owned()))
    };
    if let Err(why) = settle_sample(&runs(install), n, verdict) {
        // The root keeps what this sample left for the owner.
        install.root.uncertain.fetch_add(1, Ordering::SeqCst);
        panic!("{why}");
    }
}

/// The sample's own guard (R15): while it exists every start on this root is refused.
fn write_guard(runs: &Path, n: u32) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(runs.join(format!("{MAIN_LOCK}.ng-ctl-{n}")))?;
    f.write_all(format!("ng-ctl-{n}\tUnknown\n").as_bytes())?;
    f.sync_all()
}

/// Whether a kill left its run to the next start: the run lock and the processes file are both there. A run that ended
/// by itself leaves neither, and every check after the next start would pass on nothing. An EOF before the tree kill
/// may end the run cooperatively.
fn left_for_the_next_start(how: Kill, lock: bool, processes: bool) -> bool {
    matches!(how, Kill::EofThenTree) || (lock && processes)
}

/// long-parallel-runs S11 `g-killed`: the next start on the same root succeeds without an owner step, and nothing of
/// the killed run is left: not its run lock, processes file or run directory, no process, and no difference from the
/// residue snapshot taken before the kill.
fn next_start(
    install: &Install,
    before: &Value,
    procs: &BTreeSet<(u32, String)>,
    run_lock: &str,
) -> Result<(), String> {
    let mut fresh = gateway(install);
    let r = fresh.run(&fixture("relay", "g-echo"));
    fresh.close(CLOSE);
    if !completed(&r) {
        return Err(format!("the next run_code did not complete: {r}"));
    }
    let echo = Command::new(core_path(&install.bin))
        .args(["run-code", "--code"])
        .arg(repo_root().join("crates/codemode-cli/tests/fixtures/run-code/echo.js"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    if !echo.status.success() {
        let out = String::from_utf8_lossy(&echo.stdout);
        return Err(format!("the next run-code did not complete: {out}"));
    }
    if !task_processes_gone(procs, Duration::from_secs(10)) {
        return Err("a task process of the next start still runs".to_owned());
    }
    let id = &run_lock[RUN_LOCK.len()..];
    for name in [run_lock, &format!("processes.{id}"), id] {
        if !matches!(runs(install).join(name).try_exists(), Ok(false)) {
            return Err(format!("{name} of the killed run is still there"));
        }
    }
    if unchanged(install, before, "kill-after") {
        Ok(())
    } else {
        Err("residue against the snapshot before the kill".to_owned())
    }
}

/// native-gate section 9 exception 1: only a sample that does not match adds a main lock line. When that line cannot
/// be written, the sample's guard is put back, so the root stays refused.
fn settle_sample(runs: &Path, n: u32, verdict: Result<(), String>) -> Result<(), String> {
    let why = match verdict {
        Ok(()) => return Ok(()),
        Err(why) => why,
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let folded = OpenOptions::new()
        .append(true)
        .create(true)
        .open(runs.join(MAIN_LOCK))
        .and_then(|mut f| {
            f.write_all(format!("ng-ctl-{n}\tUnknown\t{stamp}\n").as_bytes())?;
            f.sync_all()
        });
    if folded.is_err() {
        // Creation is refused when the guard was never removed: it is there either way.
        let _ = write_guard(runs, n);
        return Err(format!("CleanupFailed: the main lock append failed; {why}"));
    }
    Err(why)
}

#[test]
#[ignore = "Native kill sample: owner instruction only, one at a time (m2-run-code R15, long-parallel-runs S11)"]
fn gateway_killed_mid_run() {
    kill_sample(1, Kill::Gateway, Load::One);
}

#[test]
#[ignore = "Native kill sample: owner instruction only, one at a time (m2-run-code R15, long-parallel-runs S11)"]
fn core_killed_mid_run() {
    kill_sample(2, Kill::Core, Load::One);
}

#[test]
#[ignore = "Native kill sample: owner instruction only, one at a time (m2-run-code R15, long-parallel-runs S11)"]
fn host_eof_then_tree_termination() {
    kill_sample(3, Kill::EofThenTree, Load::One);
}

#[test]
#[ignore = "Native kill sample: owner instruction only, one at a time (m2-run-code R15, long-parallel-runs S11)"]
fn host_tree_termination_without_eof() {
    kill_sample(4, Kill::TreeWithoutEof, Load::One);
}

#[test]
#[ignore = "Native g-killed, eight scripts: owner instruction only, one at a time (long-parallel-runs S11)"]
fn g_killed_with_eight_scripts() {
    kill_sample(5, Kill::Gateway, Load::Eight);
}

#[test]
#[ignore = "Native g-killed, idle Worker: owner instruction only, one at a time (long-parallel-runs S11)"]
fn g_killed_with_an_idle_worker() {
    kill_sample(6, Kill::Gateway, Load::Idle);
}

/// long-parallel-runs S11 `g-shared`: eight scripts in one Worker, their calls answered together and crossed.
#[test]
#[ignore = "Native g-shared: owner instruction only (long-parallel-runs S11)"]
fn g_shared() {
    let (install, before, procs) = row("native-g-shared");
    let mut gw = gateway(&install);
    let code = fixture("relay", "g-shared");
    let ids: Vec<u64> = (0..8).map(|_| gw.start_run(&code)).collect();
    let results = gw.collect(&ids, SET_WAIT);
    own_tokens(&results, 8).unwrap();
    // A Worker stays after its runs, so a second one would still be seen.
    only_worker(gw.child.id(), &procs);
    assert_eq!(locks(&install, RUN_LOCK).len(), 1);
    leaves_nothing(gw, &install, &procs, &before, "shared-after");
    assert!(locks(&install, RUN_LOCK).is_empty());
}

/// long-parallel-runs S11 `g-shared-heap`: the mark ends one script and closes its Worker; the ceiling ends the Worker.
#[test]
#[ignore = "Native g-shared-heap: owner instruction only (long-parallel-runs S11)"]
fn g_shared_heap() {
    let (install, before, procs) = row("native-g-heap");
    let mut gw = gateway(&install);
    let pid = gw.child.id();
    // Each set joins a Ready Worker: one Worker takes all eight, and its identity is known before them.
    let ready = |gw: &mut Gw| {
        let r = gw.run(&fixture("relay", "g-echo"));
        assert!(completed(&r), "{r}");
        only_worker(pid, &procs)
    };
    let set = |gw: &mut Gw, one: &str, others: &str| {
        let (one, others) = (fixture("relay", one), fixture("relay", others));
        let mut ids = vec![gw.start_run(&one)];
        ids.extend((0..7).map(|_| gw.start_run(&others)));
        gw.collect(&ids, SET_WAIT)
    };

    ready(&mut gw);
    let results = set(&mut gw, "g-mark", "g-compute");
    mark_set(&results[0], &results[1..]).unwrap();
    // It takes no further script, so it ends with its last one, long before an idle Worker would. No Worker left also
    // shows that all eight were in it.
    assert!(
        within(QUERY, || workers(pid, &procs).is_empty()),
        "a Worker stayed"
    );
    assert!(
        within(QUERY, || locks(&install, RUN_LOCK).is_empty()),
        "its cleanup was not verified"
    );

    let second = ready(&mut gw);
    let results = set(&mut gw, "g-ceiling", "g-open");
    ceiling_set(&results[0], &results[1..]).unwrap();
    assert_ne!(ready(&mut gw), second, "the next run gets a new Worker");
    leaves_nothing(gw, &install, &procs, &before, "heap-after");
    assert!(locks(&install, RUN_LOCK).is_empty());
}

/// long-parallel-runs S11 `g-shared-end`: the Worker process is ended with the calls of eight runs open.
#[test]
#[ignore = "Native g-shared-end: owner instruction only (long-parallel-runs S11)"]
fn g_shared_end() {
    let (install, before, procs) = row("native-g-end");
    let mut gw = gateway(&install);
    let pid = gw.child.id();
    let r = gw.run(&fixture("relay", "g-echo"));
    assert!(completed(&r), "{r}");
    let first = only_worker(pid, &procs);
    let open = fixture("relay", "g-open");
    let ids: Vec<u64> = (0..8).map(|_| gw.start_run(&open)).collect();
    // The first Worker is full: these two start a second one.
    let others: Vec<u64> = (0..2).map(|_| gw.start_run(&open)).collect();
    assert!(
        within(PREPARATION, || workers(pid, &procs).len() == 2),
        "blocked: no second Worker; nothing was ended"
    );
    thread::sleep(Duration::from_secs(3));
    assert!(
        gw.all_running(),
        "blocked: a run ended before the Worker did"
    );
    taskkill(first.0, false);
    ended_with_calls_open(&gw.collect(&ids, SET_WAIT)).unwrap();
    for r in gw.collect(&others, SET_WAIT) {
        assert!(completed(&r), "{r}");
    }
    leaves_nothing(gw, &install, &procs, &before, "end-after");
    // The ended Worker's core lived, so it cleaned up and verified it.
    assert!(locks(&install, RUN_LOCK).is_empty());
}

/// `SystemTime` as a FILETIME, the unit of a process's creation time.
fn filetime(t: SystemTime) -> u64 {
    let since = t.duration_since(UNIX_EPOCH).unwrap();
    (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000
}

/// g-full's measured values (S11, for the README) into a new file under .local: every task process with its creation
/// after the first submission and its private and peak committed bytes, and when each result arrived. Taken after the
/// runs, while their Workers are idle.
fn record_sizes(sent: u64, results_ms: &[u128], others: &BTreeSet<(u32, String)>) {
    let script = "$ErrorActionPreference = 'Stop'; @(Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'codemode*' } | ForEach-Object { @{ name = $_.Name; pid = $_.ProcessId; created = $_.CreationDate.ToFileTimeUtc(); private_bytes = $_.PrivatePageCount; peak_commit_kib = $_.PeakPageFileUsage } }) | ConvertTo-Json -Compress";
    let mut cmd = Command::new("pwsh");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    let Bounded::Output(text) = bounded_output(cmd, QUERY) else {
        panic!("blocked: the sizes were not observed");
    };
    let mut processes: Vec<Value> = serde_json::from_str(&text).expect("blocked: the sizes query");
    // Another install's processes are not this row's.
    processes.retain(|p| {
        let key = (p["pid"].as_u64().unwrap() as u32, p["created"].to_string());
        !others.contains(&key)
    });
    for p in &mut processes {
        let created = p["created"].as_u64().unwrap();
        p["created_after_ms"] = json!((created as i64 - sent as i64) / 10_000);
    }
    let out = repo_root().join(format!(r".local\native-g\g-full-{}.json", sent));
    let body = json!({"results_after_ms": results_ms, "processes": processes});
    std::fs::write(out, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
}

/// long-parallel-runs S11 `g-full`: 64 scripts at once in 8 Workers.
#[test]
#[ignore = "Native g-full: owner instruction only, the last row (long-parallel-runs S11)"]
fn g_full() {
    let (install, before, procs) = row("native-g-full");
    let known = record_before(&install);
    let mut gw = Gw::start_capturing(&install.gateway());
    let code = fixture("relay", "g-full");
    let (sent, started) = (filetime(SystemTime::now()), Instant::now());
    let ids: Vec<u64> = (0..64)
        .map(|_| gw.start_run_with(json!({"code": code, "timeout_seconds": FULL_TIMEOUT})))
        .collect();
    let until = started + Duration::from_secs(FULL_TIMEOUT + 80);
    let (mut results, mut results_ms) = (Vec::new(), Vec::new());
    for _ in &ids {
        let r = gw.recv(until.saturating_duration_since(Instant::now()));
        results_ms.push(started.elapsed().as_millis());
        assert!(ids.iter().any(|id| r["id"] == json!(id)), "{r}");
        results.push(r["result"].clone());
    }
    own_tokens(&results, 64).unwrap();
    assert_eq!(workers(gw.child.id(), &procs).len(), 8);
    record_sizes(sent, &results_ms, &procs);
    // Every cleanup Verified: the record counts no other verdict, and only a verified one deletes a run lock.
    let (exit, stderr) = gw.close_stderr(CLOSE);
    assert!(
        record_is_final(exit.success(), &stderr),
        "blocked: the final record version is unproven ({exit})"
    );
    assert_eq!(
        record_of(&install, known.as_deref()).codes.cleanup_failed,
        0
    );
    assert!(locks(&install, RUN_LOCK).is_empty());
    no_residue(&install, &procs, &before, "full-after");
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
    json!({"at": "t", "mappings": [], "storage": [], "packages": ["p"], "families": [], "acno": ["a"],
        "acno_last_status": "0x8000001A", "acl": [{"path": ".", "sddl": "D:"}], "runs": ["r"],
        "procs": [], "read_errors": 0})
}

/// R15 (review C5): equal but incomplete snapshots are never clean, so they never permit deleting a guard.
#[test]
fn incomplete_snapshots_are_never_clean() {
    let good = synthetic_snapshot();
    assert!(clean(&good, &good, &[], || None));
    let incomplete: [fn(&mut Value); 6] = [
        |s| s["read_errors"] = json!(1),
        |s| drop(s.as_object_mut().unwrap().remove("families")),
        |s| drop(s.as_object_mut().unwrap().remove("runs")),
        |s| drop(s.as_object_mut().unwrap().remove("procs")),
        |s| s["acno"] = Value::Null,
        |s| s["acno_last_status"] = json!("0xC0000022"),
    ];
    for spoil in incomplete {
        let mut s = good.clone();
        spoil(&mut s);
        assert!(!clean(&s, &s, &[], || None), "{s}");
        assert!(!clean(&good, &s, &[], || None), "{s}");
    }
}

/// conformance section 3: the named-object group leaves out a removed entry, an addition that is gone 10 s later and an
/// entry of another app, and nothing else.
#[test]
fn named_objects_leave_out_only_what_section_3_names() {
    let mut before = synthetic_snapshot();
    before["mappings"] = json!([{"sid": "S-APP", "moniker": "app"}]);
    before["acno"] = json!(["a", "b"]);
    let with = |acno: Value| {
        let mut s = before.clone();
        s["acno"] = acno;
        s
    };
    let unasked = || -> Option<Value> { panic!("no second snapshot without an addition of ours") };
    assert!(clean(&before, &with(json!(["a"])), &[], unasked), "removed");
    let other = with(json!(["a", "b", "S-APP"]));
    assert!(clean(&before, &other, &[], unasked), "another app's");
    let ours = with(json!(["a", "b", "ours"]));
    assert!(
        clean(&before, &ours, &[], || Some(before.clone())),
        "gone later"
    );
    assert!(
        !clean(&before, &ours, &[], || Some(ours.clone())),
        "our lasting addition"
    );
    assert!(!clean(&before, &ours, &[], || None), "no second snapshot");
    let mut partial = before.clone();
    partial["read_errors"] = json!(1);
    assert!(
        !clean(&before, &ours, &[], || Some(partial)),
        "incomplete second snapshot"
    );
    // What is left out is counted by its rule.
    let mixed = with(json!(["a", "S-APP", "ours", "stays"]));
    assert_eq!(
        named_objects(&before, &mixed, || Some(with(json!(["a"])))),
        Some(LeftOut {
            removed: 1,
            gone_later: 2,
            other_app: 1
        })
    );
    assert!(
        !clean(&before, &mixed, &[], || Some(with(json!(["a", "stays"])))),
        "one of ours stays beside the left-out ones"
    );
}

/// An installed app's entries are no residue; anything that is not proven to be one stays residue.
#[test]
fn only_an_installed_apps_entries_are_left_out() {
    // Synthetic SIDs: APP stands for the one derived from the family name.
    const APP: &str = "S-APP";
    const NAME: &str = "Contoso.App_0123456789abc";
    fn push(s: &mut Value, group: &str, entry: Value) {
        s[group].as_array_mut().unwrap().push(entry);
    }
    fn add(s: &mut Value, sid: &str, moniker: &str) {
        push(s, "mappings", json!({"sid": sid, "moniker": moniker}));
        push(s, "storage", json!(moniker));
        push(s, "packages", json!(moniker));
    }
    let bare = synthetic_snapshot();
    let edit = |from: &Value, change: &dyn Fn(&mut Value)| {
        let mut s = from.clone();
        change(&mut s);
        s
    };
    let listed = edit(&bare, &|s| {
        push(s, "families", json!({"name": NAME, "sid": APP}))
    });
    let installed = edit(&listed, &|s| add(s, APP, NAME));
    let no_second =
        || -> Option<Value> { panic!("no second snapshot without an addition of ours") };

    assert!(clean(&bare, &installed, &[], no_second), "installed");
    assert!(clean(&installed, &bare, &[], no_second), "removed");
    let other_case = edit(&listed, &|s| {
        add(s, &APP.to_lowercase(), &NAME.to_uppercase())
    });
    assert!(clean(&bare, &other_case, &[], no_second), "another case");
    let unmapped = edit(&listed, &|s| push(s, "packages", json!(NAME)));
    assert!(clean(&bare, &unmapped, &[], no_second), "no mapping");
    assert!(clean(&bare, &listed, &[], no_second), "the list alone");
    let object = edit(&installed, &|s| push(s, "acno", json!(APP)));
    assert!(clean(&bare, &object, &[], no_second), "its named object");
    let by_sid = edit(&listed, &|s| push(s, "acno", json!(APP)));
    assert!(clean(&bare, &by_sid, &[], no_second), "by the SID alone");

    // Each of these stays residue, added and removed alike.
    let foreign = edit(&listed, &|s| {
        push(s, "mappings", json!({"sid": "S-OTHER", "moniker": NAME}))
    });
    let two = edit(&listed, &|s| {
        push(s, "mappings", json!({"sid": APP, "moniker": NAME}));
        push(s, "mappings", json!({"sid": "S-OTHER", "moniker": NAME}));
    });
    let residue = [
        (
            "a mapping of an installed name with another SID",
            &listed,
            foreign.clone(),
        ),
        (
            "an unknown moniker",
            &listed,
            edit(&listed, &|s| add(s, "S-RUN", "run")),
        ),
        (
            "no moniker",
            &listed,
            edit(&listed, &|s| {
                push(s, "mappings", json!({"sid": "S-RUN", "moniker": null}))
            }),
        ),
        (
            "our own beside an app",
            &bare,
            edit(&installed, &|s| add(s, "S-RUN", "run")),
        ),
        (
            "an installed name with another SID",
            &listed,
            edit(&listed, &|s| add(s, "S-OTHER", NAME)),
        ),
        (
            "storage beside another SID",
            &foreign,
            edit(&foreign, &|s| push(s, "storage", json!(NAME))),
        ),
        (
            "a package beside another SID",
            &foreign,
            edit(&foreign, &|s| push(s, "packages", json!(NAME))),
        ),
        (
            "one of two mappings has another SID",
            &two,
            edit(&two, &|s| push(s, "storage", json!(NAME))),
        ),
        (
            "a run directory named as a family",
            &listed,
            edit(&listed, &|s| push(s, "runs", json!(NAME))),
        ),
    ];
    for (why, from, to) in &residue {
        assert!(!clean(from, to, &[], || None), "{why}, added");
        assert!(!clean(to, from, &[], || None), "{why}, removed");
    }
    // An addition is judged by the list of `after`, a removal by that of `before`.
    let unlisted = edit(&bare, &|s| add(s, APP, NAME));
    assert!(
        !clean(&listed, &unlisted, &[], || None),
        "listed before only"
    );
    assert!(
        !clean(&unlisted, &listed, &[], || None),
        "listed after only"
    );
    let late = edit(&bare, &|s| push(s, "acno", json!(APP)));
    assert!(
        !clean(&listed, &late, &[], || Some(late.clone())),
        "a named object, listed before only"
    );
    // Our own named object stays residue beside an app's.
    let both = edit(&object, &|s| push(s, "acno", json!("S-RUN")));
    let stays = edit(&listed, &|s| push(s, "acno", json!("S-RUN")));
    assert_eq!(named_objects(&bare, &both, || Some(stays.clone())), None);
}

/// Every other group stays exactly equal, an addition and a removal alike.
#[test]
fn every_other_group_stays_exact() {
    let before = synthetic_snapshot();
    for group in ["mappings", "storage", "packages", "acl", "procs", "runs"] {
        let mut more = before.clone();
        more[group].as_array_mut().unwrap().push(json!("x"));
        assert!(!clean(&before, &more, &[], || None), "{group} added");
        assert!(!clean(&more, &before, &[], || None), "{group} removed");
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

/// R15 (finding 1): a record counts only when the one shared record file changed after the Gateway started; every
/// other case is an error.
#[test]
fn record_selection_needs_a_changed_valid_file() {
    let mut rec = Record::new(
        HOST,
        Mode::G,
        codemode_gateway::start::HintResult::Match,
        record::JobResult::Ok,
    );
    rec.time = Some("2026-12-22T03:04:05Z".to_owned());
    let dir = std::env::temp_dir().join("ng-record-selection");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let written = record::write_at(&dir, &rec, UNIX_EPOCH + Duration::from_secs(1), 5).unwrap();
    let bytes = std::fs::read(&written).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    // A file that did not exist before is taken; so is a changed one.
    assert!(pick_changed(None, Some(&bytes)).is_ok());
    assert!(pick_changed(Some(b"older"), Some(&bytes)).is_ok());
    // No file, an unchanged file (an older version is never taken) and an invalid file are errors.
    assert!(pick_changed(None, None).is_err());
    assert!(pick_changed(Some(&bytes), Some(&bytes)).is_err());
    assert!(pick_changed(Some(&bytes), None).is_err());
    assert!(pick_changed(Some(&bytes), Some(b"not a record")).is_err());
}

/// R15 (RR2-2): a new matching record is final only after a successful exit and a stderr without the failure line;
/// the exit status is a real one here (no process is started for the failing case's decision).
#[test]
fn a_record_is_final_only_after_a_clean_successful_exit() {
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
    assert_eq!(workers_of(&full, 5, &before), [(12, 40)]);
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

/// A synthetic Host result of a run in the Gateway's form.
#[cfg(test)]
fn result_of(status: &str, error: Option<&str>, value: Value) -> Value {
    let mut codemode = json!({"run": {"status": status, "cleanup": "deferred", "calls": []}});
    let mut r = json!({"structuredContent": {"value": value}});
    if let Some(error) = error {
        r["isError"] = json!(true);
        codemode["error"] = json!(error);
    }
    r["structuredContent"]["codemode"] = codemode;
    r
}

#[cfg(test)]
fn heap_result(kind: &str) -> Value {
    let mut r = result_of("failed", Some("ResourceLimitExceeded"), Value::Null);
    r["structuredContent"]["codemode"]["run"]["error"] = json!({"limit": {"kind": kind}});
    r
}

/// g-shared and g-full: one missing `met` or `own`, a repeated token, a failed run or a missing result fails.
#[test]
fn a_shared_set_needs_every_run_and_its_own_token() {
    let good = |token: u64| {
        result_of(
            "completed",
            None,
            json!({"token": token, "met": true, "own": true}),
        )
    };
    assert_eq!(own_tokens(&[good(1), good(2)], 2), Ok(()));
    assert!(own_tokens(&[good(1)], 2).is_err(), "one result is missing");
    assert!(
        own_tokens(&[good(1), good(1)], 2).is_err(),
        "one token twice"
    );
    for (key, spoilt) in [
        ("met", json!(false)),
        ("own", json!(false)),
        ("token", Value::Null),
    ] {
        let mut bad = good(2);
        bad["structuredContent"]["value"][key] = spoilt;
        assert!(own_tokens(&[good(1), bad], 2).is_err(), "{key}");
    }
    let mut unverified = good(2);
    unverified["structuredContent"]["codemode"]["run"]["status"] = json!("failed");
    assert!(own_tokens(&[good(1), unverified], 2).is_err());
}

/// g-shared-heap: the stopped script names `js_heap`, and each neighbour ends as its set says.
#[test]
fn heap_sets_need_the_named_end_of_every_script() {
    let value = result_of("completed", None, json!(499_999));
    let ended = result_of("failed", Some("WorkerTerminated"), Value::Null);
    let (heap, cpu) = (heap_result("js_heap"), heap_result("js_time"));
    let seven = |r: &Value| vec![r.clone(); 7];
    assert_eq!(mark_set(&heap, &seven(&value)), Ok(()));
    assert_eq!(ceiling_set(&heap, &seven(&ended)), Ok(()));
    assert!(mark_set(&cpu, &seven(&value)).is_err());
    assert!(ceiling_set(&cpu, &seven(&ended)).is_err());
    assert!(mark_set(&heap, &seven(&ended)).is_err());
    assert!(ceiling_set(&heap, &seven(&value)).is_err());
    assert!(mark_set(&heap, &seven(&value)[..6]).is_err());
    assert!(ceiling_set(&heap, &seven(&ended)[..6]).is_err());
}

/// g-shared-end: a run that ended before its second call was out, or that sent a call twice, is no sample.
#[test]
fn an_ended_worker_needs_every_second_call_open_and_sent_once() {
    let mut good = result_of("failed", Some("WorkerTerminated"), Value::Null);
    good["structuredContent"]["codemode"]["run"]["calls"] = json!([
        {"state": "response_received", "tool_sends": 1},
        {"state": "outcome_unknown", "tool_sends": 1},
    ]);
    let eight = vec![good.clone(); 8];
    assert_eq!(ended_with_calls_open(&eight), Ok(()));
    assert!(ended_with_calls_open(&eight[..7]).is_err());
    let spoilt: [fn(&mut Value); 4] = [
        |c| drop(c.as_array_mut().unwrap().pop()),
        |c| c[1]["state"] = json!("response_received"),
        |c| c[1]["tool_sends"] = json!(2),
        |c| c[0]["state"] = json!("outcome_unknown"),
    ];
    for spoil in spoilt {
        let mut set = eight.clone();
        spoil(&mut set[3]["structuredContent"]["codemode"]["run"]["calls"]);
        assert!(ended_with_calls_open(&set).is_err(), "{:?}", set[3]);
    }
}

/// A row that panics drops its `Gw`: the Gateway must get its session end and the time to stop its core and Worker, or
/// the end of the test process kills them and their state stays behind.
#[test]
fn a_dropped_gateway_is_closed_and_awaited() {
    let dir = std::env::temp_dir().join(format!("codemode-gw-drop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Stands in for the Gateway: it reads its stdin to the end, takes about a second to stop, then says that it did.
    let mut child = Command::new("cmd")
        .raw_arg(r#"/d /c "%SystemRoot%\System32\more.com >nul & ping -n 2 127.0.0.1 >nul & type nul >stopped""#)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take();
    drop(Gw {
        child,
        stdin,
        lines: mpsc::channel().1,
        stderr: None,
        next: 2,
        runs: None,
    });
    let stopped = dir.join("stopped").is_file();
    // The stand-in holds the directory while it runs.
    thread::sleep(Duration::from_secs(if stopped { 0 } else { 3 }));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(stopped, "dropped before the stand-in had stopped");
}

#[test]
fn lock_evidence_tells_who_lives_and_names_no_id() {
    let dir = std::env::temp_dir().join(format!("codemode-evidence-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    std::fs::write(
        dir.join(format!("{RUN_LOCK}{id}")),
        format!("{id}\tUnknown\t100\t41\t123457\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join(format!("{PROCESSES}{id}")),
        "launcher\t42\t200001\nworker\t43\t300001\n",
    )
    .unwrap();
    // The core and the Worker run, the times as CIM gives them; the launcher's ID now names a later process.
    let said = lock_evidence(&dir, Some(&[(41, 123460), (42, 900000), (43, 300000)]), 160);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        said,
        "lock evidence:\n core 1: lock written 60 s ago, core alive, launcher ended, worker alive"
    );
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

/// native-gate section 9 exception 1: a matching sample writes nothing; an unmatched one adds its line to the main
/// lock, and keeps its guard when that line cannot be written.
#[test]
fn only_an_unmatched_sample_adds_a_main_lock_line() {
    let dir = std::env::temp_dir().join(format!("ng-settle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join(MAIN_LOCK);
    assert_eq!(settle_sample(&dir, 1, Ok(())), Ok(()));
    assert!(!main.exists(), "a matching sample writes no line");
    let residue = || Err("residue".to_owned());
    assert_eq!(settle_sample(&dir, 2, residue()), residue());
    let line = std::fs::read_to_string(&main).unwrap();
    assert!(line.starts_with("ng-ctl-2\tUnknown\t") && line.ends_with('\n'));
    // A directory in the lock's place makes the append fail.
    std::fs::remove_file(&main).unwrap();
    std::fs::create_dir(&main).unwrap();
    assert!(settle_sample(&dir, 3, residue()).is_err());
    assert!(dir.join(format!("{MAIN_LOCK}.ng-ctl-3")).is_file());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// long-parallel-runs S11 `g-killed`: a kill counts only when the run lock and the processes file outlive it.
#[test]
fn a_run_that_ended_before_the_kill_is_no_sample() {
    for how in [Kill::Gateway, Kill::Core, Kill::TreeWithoutEof] {
        assert!(left_for_the_next_start(how, true, true));
        for (lock, processes) in [(false, false), (true, false), (false, true)] {
            assert!(!left_for_the_next_start(how, lock, processes));
        }
    }
    assert!(left_for_the_next_start(Kill::EofThenTree, false, false));
}

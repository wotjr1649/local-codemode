//! m2-run-code AC-12, AC-13 Native (spec R14, R15): the Release Gateway that Cargo built for this test, from the
//! repository root, relays to the Release core of the gate row with the owner-added profile `native-g`. Ignored:
//! `pre_row_refusal` runs only in the regate `cases` step; the rest only after `apply`, after this PC's support
//! conditions are rechecked and the smoke Worker ran, one test at a time with --exact.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codemode_gateway::run::core_path;
use codemode_gateway::start::HINT_VAR;
use serde_json::{Value, json};

const PROFILE: &str = "native-g";
const RUN_LOCK: &str = "cleanup-uncertain.relay-";
const MAIN_LOCK: &str = "cleanup-uncertain";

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

fn gateway() -> Gw {
    Gw::start(Path::new(env!("CARGO_BIN_EXE_codemode-gateway")), PROFILE)
}

fn runs() -> PathBuf {
    repo_root().join(r".local\runs")
}

/// Names in .local/runs starting with `prefix`. A failed enumeration (a missing directory included) or an unreadable
/// name panics: an unproven lock state never reads as no lock.
fn locks(prefix: &str) -> BTreeSet<String> {
    std::fs::read_dir(runs())
        .expect("blocked: .local/runs could not be enumerated")
        .map(|e| {
            e.ok()
                .and_then(|e| e.file_name().into_string().ok())
                .expect("blocked: a .local/runs entry could not be read")
        })
        .filter(|n| n.starts_with(prefix))
        .collect()
}

/// The reviewed read-only residue snapshot into a new file under .local; None when it fails.
fn snapshot(label: &str) -> Option<Value> {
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

/// Whether `after` equals `before` outside the time field, with `expected` the only new .local/runs entries (each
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

/// R14: before the row, a listed fixture is refused at probe with no Worker.
#[test]
#[ignore = "Native: regate cases step only (m2-run-code R14)"]
fn pre_row_refusal() {
    let mut gw = gateway();
    let r = gw.run(&fixture("relay", "g-echo"));
    assert_eq!(r["isError"], true, "{r}");
    let c = codemode(&r);
    assert_eq!(c["error"], "MissingCapability");
    assert_eq!(c["run"]["status"], "rejected");
    assert_eq!(c["run"]["error"]["stage"], "Probed");
    assert_eq!(c["run"]["calls"], json!([]));
    gw.close(Duration::from_secs(5));
}

/// AC-12: each R1 fixture through the Release Gateway, with the R1 table and R9 forms.
#[test]
#[ignore = "Native: after apply only (m2-run-code AC-12, R15)"]
fn fixed_fixtures_end_to_end() {
    let mut gw = gateway();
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
    let kinds: Vec<&Value> = r["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| &b["_meta"]["synth/block"])
        .collect();
    assert_eq!(
        kinds,
        ["text", "image", "audio", "resource_link", "resource"]
    );
    assert_eq!(r["content"][0]["text"], "synth blocks");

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

    let (value, calls) = ok(&gw.run(&fixture("relay", "g-discover")));
    assert_eq!(
        value,
        json!({"has_echo": true, "has_ts": true, "echoed": {"message": "found"}})
    );
    for c in &calls.as_array().unwrap()[..2] {
        assert_eq!(c["route"], "discovery");
        assert!(c["metadata_sends"].as_u64().unwrap() >= 1);
    }
    assert_eq!(
        (&calls[2]["route"], &calls[2]["tool_sends"]),
        (&json!("tool"), &json!(1))
    );

    let r = gw.run(&fixture("relay", "g-slow"));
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

    let r = gw.run(&fixture("run-code", "throw"));
    assert_eq!(codemode(&r)["error"], "RuntimeError");
    assert_eq!(
        (
            &codemode(&r)["run"]["status"],
            &codemode(&r)["run"]["cleanup"]
        ),
        (&json!("failed"), &json!("verified"))
    );

    let r = gw.run("1+1");
    assert_eq!(codemode(&r)["error"], "InvalidRequest");
    assert_eq!(codemode(&r)["run"]["cleanup"], "unknown");
    gw.close(Duration::from_secs(5));
    assert!(
        locks(RUN_LOCK).is_empty(),
        "every verified run deleted its run lock"
    );
}

/// AC-13: a Host cancel and an EOF during `g-slow` end the run cooperatively: no response to the run, no task process
/// left, no run lock and no residue.
#[test]
#[ignore = "Native: after apply only (m2-run-code AC-13, R15)"]
fn cooperative_ends_during_g_slow() {
    for eof in [false, true] {
        assert!(
            locks(MAIN_LOCK).is_empty(),
            "a cleanup-uncertain lock exists: owner recovery first"
        );
        let before = snapshot("coop-before").expect("snapshot");
        let procs = processes().expect("blocked: the process query failed");
        let mut gw = gateway();
        let id = gw.start_run(&fixture("relay", "g-slow"));
        thread::sleep(Duration::from_secs(1));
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
        assert!(locks(RUN_LOCK).is_empty());
        assert!(
            clean(&before, &snapshot("coop-after").expect("snapshot"), &[]),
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
fn lock_owner(name: &str) -> Option<(u32, u64)> {
    let text = std::fs::read_to_string(runs().join(name)).ok()?;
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
    assert!(
        locks(MAIN_LOCK).is_empty(),
        "a cleanup-uncertain lock exists: owner recovery first"
    );
    let before = snapshot("kill-before")
        .filter(complete)
        .expect("snapshot before; sample blocked");
    let procs = processes().expect("blocked: the process query failed");
    let mut gw = gateway();
    let id = gw.start_run(&fixture("relay", "g-slow"));
    let until = Instant::now() + Duration::from_secs(10);
    let run_lock = loop {
        if let Some(name) = locks(RUN_LOCK).into_iter().next() {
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
    if core.is_none() || lock_owner(&run_lock) != core {
        gw.close(Duration::from_secs(31));
        panic!("blocked: the run lock is not tied to this sample's core; nothing was killed");
    }
    let (core, _) = core.unwrap();
    let guard = format!("{MAIN_LOCK}.ng-ctl-{n}");
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(runs().join(&guard))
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
    let after = snapshot("kill-after");
    // R15: the killed core's run directory, holding only its deny list, is the one expected entry besides the locks.
    let run_dir = run_lock[RUN_LOCK.len()..].to_owned();
    let lock_kept = runs().join(&run_lock).exists();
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
        || (expected.contains(&run_dir) && !holds_only_deny_list(&runs().join(&run_dir)))
        || after.as_ref().is_none_or(|a| !clean(&before, a, &expected));
    // Reap the Gateway only once its exit is established; otherwise end this sample's own child, still bounded.
    if !gone {
        let _ = gw.child.kill();
    }
    let reaped = exited_within(&mut gw.child, Duration::from_secs(5));
    // The run lock refuses both paths before any Worker.
    let mut fresh = gateway();
    let r = fresh.run(&fixture("relay", "g-echo"));
    fresh.close(Duration::from_secs(5));
    let echo = Command::new(core_path(&repo_root()))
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
        .open(runs().join(MAIN_LOCK))
        .and_then(|mut f| {
            f.write_all(format!("ng-ctl-{n}\tUnknown\t{stamp}\n").as_bytes())?;
            f.sync_all()
        });
    assert!(
        folded.is_ok(),
        "CleanupFailed: the main lock append failed; every guard stays"
    );
    if !residue && reaped {
        std::fs::remove_file(runs().join(&guard)).unwrap();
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
        !expected.contains(&run_lock) || runs().join(&run_lock).is_file(),
        "the run lock stays for owner recovery"
    );
}

#[test]
#[ignore = "Native kill sample: after apply, owner recovery before each (m2-run-code R15)"]
fn gateway_killed_mid_run() {
    kill_sample(1, Kill::Gateway);
}

#[test]
#[ignore = "Native kill sample: after apply, owner recovery before each (m2-run-code R15)"]
fn core_killed_mid_run() {
    kill_sample(2, Kill::Core);
}

#[test]
#[ignore = "Native kill sample: after apply, owner recovery before each (m2-run-code R15)"]
fn host_eof_then_tree_termination() {
    kill_sample(3, Kill::EofThenTree);
}

#[test]
#[ignore = "Native kill sample: after apply, owner recovery before each (m2-run-code R15)"]
fn host_tree_termination_without_eof() {
    kill_sample(4, Kill::TreeWithoutEof);
}

/// R15: the expected new .local/runs entries after a kill sample. Only pair (a) may end cooperatively, and then only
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

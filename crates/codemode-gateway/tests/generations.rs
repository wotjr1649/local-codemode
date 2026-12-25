//! AC-6: every approved golden vector (tests/vectors, README sections 3 and 7) run against the in-process Gateway.
//! The vector set and each file's SHA-256 are checked against README section 7 before any vector is parsed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration};
use codemode_gateway::downstream::{Downstream, Launch, Pipes};
use codemode_gateway::guard::{Answer, HostGuard, HostHandle, SessionEnd};
use codemode_gateway::job::{FakeJob, JobError, JobProvider, UncontainedJob};
use codemode_gateway::record::{JobResult, Record, Revision};
use codemode_gateway::run::{Core, CoreLaunch};
use codemode_gateway::server::{Gateway, Sink, guard_answer};
use codemode_gateway::settings::Mode;
use codemode_gateway::start::HintResult;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, SimplexStream,
    duplex, split,
};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use synth::*;

const MIB: usize = 1024 * 1024;
/// Every wait of a case is bounded by this (longer than the 40 s request deadline).
const WAIT: Duration = Duration::from_secs(60);

// ------------------------------------------------------------------ approved set

fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.chunks(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for (k, wi) in K.iter().zip(w) {
            let [a, b, c, d, e, f, g, hh] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (x, y) in h.iter_mut().zip(v) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[test]
fn sha256_known_answers() {
    assert_eq!(
        sha256(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

fn vectors_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors")
}

/// README section 7: vector path to SHA-256.
fn approved() -> BTreeMap<String, String> {
    let readme = std::fs::read_to_string(vectors_dir().join("README.md")).unwrap();
    let section = readme.split("\n## 7.").nth(1).expect("README section 7");
    let section = section.split("\n## ").next().unwrap();
    section
        .lines()
        .filter_map(
            |l| match l.split('|').map(str::trim).collect::<Vec<_>>()[..] {
                ["", path, hash, ""] if path.ends_with(".json`") => Some((
                    path.trim_matches('`').to_owned(),
                    hash.trim_matches('`').to_owned(),
                )),
                _ => None,
            },
        )
        .collect()
}

/// One read of every file under tests/vectors except the README, the learn
/// vectors and the session vectors (their own approved tables and SHA-256 checks live in support/learn_fake.rs and
/// support/session_fake.rs), keyed "<folder>/<file>".
fn read_files() -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![vectors_dir()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                let own = ["learn", "session"];
                if !own.iter().any(|name| path == vectors_dir().join(name)) {
                    dirs.push(path);
                }
                continue;
            }
            let rel = path.strip_prefix(vectors_dir()).unwrap();
            let rel = rel.to_str().unwrap().replace('\\', "/");
            if rel != "README.md" {
                files.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// Checks the set and every hash and returns the same buffers it hashed, so a case parses exactly checked bytes.
fn check(
    approved: &BTreeMap<String, String>,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let listed: BTreeSet<&String> = approved.keys().collect();
    let found: BTreeSet<&String> = files.keys().collect();
    if listed.is_empty() || found != listed {
        return Err(format!(
            "missing {:?}, not approved {:?}",
            listed.difference(&found).collect::<Vec<_>>(),
            found.difference(&listed).collect::<Vec<_>>()
        ));
    }
    for (path, want) in approved {
        if sha256(&files[path]) != *want {
            return Err(format!("{path}: SHA-256 differs from README section 7"));
        }
    }
    Ok(files)
}

/// The verified snapshot; panics unless the set and every hash match README section 7. Vectors are parsed only from
/// these buffers, never read again.
fn verified() -> &'static BTreeMap<String, Vec<u8>> {
    static SET: OnceLock<Result<BTreeMap<String, Vec<u8>>, String>> = OnceLock::new();
    match SET.get_or_init(|| check(&approved(), read_files())) {
        Ok(snapshot) => snapshot,
        Err(e) => panic!("vector set rejected: {e}"),
    }
}

#[test]
fn vector_set_matches_readme_section_7() {
    assert_eq!(verified().len(), 26);
}

#[test]
fn a_changed_buffer_fails_and_cases_parse_the_hashed_bytes() {
    let approved = approved();
    let snapshot = verified();
    // Every buffer a case parses is one whose hash matched.
    for (path, bytes) in snapshot {
        assert_eq!(sha256(bytes), approved[path], "{path}");
    }
    let mut changed = snapshot.clone();
    changed.values_mut().next().unwrap().push(b' ');
    assert!(check(&approved, changed).is_err());
    let mut extra = snapshot.clone();
    extra.insert("2026-07-28/extra.json".into(), b"{}".to_vec());
    assert!(check(&approved, extra).is_err());
}

// ------------------------------------------------------------------ vector values

/// Replaces every {"$repeat": [text, n]} with the repeated text.
fn expand(v: &mut Value) {
    match v {
        Value::Object(m) if m.len() == 1 && m.contains_key("$repeat") => {
            let r = &m["$repeat"];
            let text = r[0]
                .as_str()
                .unwrap()
                .repeat(r[1].as_u64().unwrap() as usize);
            *v = Value::String(text);
        }
        Value::Object(m) => m.values_mut().for_each(expand),
        Value::Array(a) => a.iter_mut().for_each(expand),
        _ => {}
    }
}

/// The value with every string "$id" replaced by the id of the downstream request being answered.
fn with_id(v: &Value, id: &Value) -> Value {
    match v {
        Value::String(s) if s == "$id" => id.clone(),
        Value::Object(m) => {
            Value::Object(m.iter().map(|(k, x)| (k.clone(), with_id(x, id))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| with_id(x, id)).collect()),
        _ => v.clone(),
    }
}

/// A short rendering for failure messages: long strings and long output cut.
fn short(v: &Value) -> String {
    fn cut(v: &Value) -> Value {
        match v {
            Value::String(s) if s.chars().count() > 200 => Value::String(format!(
                "{}...<{} chars>",
                s.chars().take(40).collect::<String>(),
                s.chars().count()
            )),
            Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), cut(x))).collect()),
            Value::Array(a) => Value::Array(a.iter().map(cut).collect()),
            _ => v.clone(),
        }
    }
    let s = cut(v).to_string();
    if s.chars().count() > 700 {
        format!("{}...", s.chars().take(700).collect::<String>())
    } else {
        s
    }
}

// ------------------------------------------------------------------ downstream peers

/// The scripted peer of README section 3; `done` counts, per method, the messages whose lines are all written, and
/// `tasks` holds each peer task so the case can join it.
fn scripted(on: Value, done: Arc<Mutex<HashMap<String, u64>>>, tasks: Tasks) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        let (ours, theirs) = duplex(8 * MIB);
        let (on, done) = (on.clone(), done.clone());
        let task = tokio::spawn(async move {
            let (r, mut w) = split(theirs);
            let mut lines = BufReader::new(r).lines();
            let mut seen: HashMap<String, usize> = HashMap::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                let method = m["method"].as_str().unwrap_or_default().to_owned();
                let n = {
                    let c = seen.entry(method.clone()).or_default();
                    *c += 1;
                    *c
                };
                let script = on[&method][n - 1].as_array().cloned().unwrap_or_default();
                for l in script {
                    if let Some(ms) = l.get("$delay_ms").and_then(Value::as_u64) {
                        sleep(Duration::from_millis(ms)).await;
                        continue;
                    }
                    if l.get("$close").is_some() {
                        *done.lock().unwrap().entry(method).or_default() += 1;
                        return;
                    }
                    let text = match l.get("$raw").and_then(Value::as_str) {
                        Some(raw) => raw.to_owned(),
                        None => with_id(&l, &m["id"]).to_string(),
                    };
                    if w.write_all(format!("{text}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
                *done.lock().unwrap().entry(method).or_default() += 1;
            }
        });
        tasks.lock().unwrap().push(task);
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }))
}

/// `"$outcome"` replaced by the last tool_result outcome (README section 3).
fn with_outcome(frame: &Value, outcome: &Value) -> Value {
    match frame {
        Value::String(s) if s == "$outcome" => outcome.clone(),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), with_outcome(v, outcome)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(|v| with_outcome(v, outcome)).collect()),
        v => v.clone(),
    }
}

/// The scripted core of README section 3: the n-th start runs the n-th script; a step that fails is a problem.
fn scripted_core(scripts: Value, tasks: Tasks, problems: Arc<Mutex<Vec<String>>>) -> CoreLaunch {
    let starts = Arc::new(Mutex::new(0usize));
    CoreLaunch::Pipes(Box::new(move || {
        let script = {
            let mut n = starts.lock().unwrap();
            *n += 1;
            scripts[*n - 1].as_array().cloned().unwrap_or_default()
        };
        let (gateway_in, mut from_gateway) = duplex(8 * MIB);
        let (mut to_gateway, gateway_out) = duplex(8 * MIB);
        let problems = problems.clone();
        // The scripted process exits when its script ends.
        let (exit, exited) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _exit = exit;
            let mut outcome = Value::Null;
            for step in script {
                if let Some(frame) = step.get("write") {
                    let body = serde_json::to_vec(&with_outcome(frame, &outcome)).unwrap();
                    let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
                    bytes.extend_from_slice(&body);
                    if to_gateway.write_all(&bytes).await.is_err() {
                        return;
                    }
                    continue;
                }
                let want = step["read"].as_str().unwrap_or_default();
                let mut header = [0u8; 4];
                let mut frame = None;
                if let Ok(Ok(_)) = timeout(WAIT, from_gateway.read_exact(&mut header)).await {
                    let mut body = vec![0; u32::from_be_bytes(header) as usize];
                    if from_gateway.read_exact(&mut body).await.is_ok() {
                        frame = serde_json::from_slice::<Value>(&body).ok();
                    }
                }
                match frame {
                    Some(f) if f["type"] == want => {
                        if want == "tool_result" {
                            outcome = f["outcome"].clone();
                            if let Some(expected) = step.get("outcome")
                                && outcome != *expected
                            {
                                problems.lock().unwrap().push(format!(
                                    "core: tool_result\n  expected {}\n  actual   {}",
                                    short(expected),
                                    short(&outcome)
                                ));
                            }
                        }
                    }
                    f => {
                        problems.lock().unwrap().push(format!(
                            "core: expected a {want} frame, got {}",
                            f.as_ref().map_or_else(|| "nothing".to_owned(), short)
                        ));
                        return;
                    }
                }
            }
        });
        tasks.lock().unwrap().push(task);
        Ok(Core {
            output: Box::new(gateway_out),
            input: Box::new(gateway_in),
            terminate: Box::new(|| {}),
            exit: Box::pin(async move {
                let _ = exited.await;
                true
            }),
        })
    }))
}

#[path = "support/common.rs"]
mod common;
#[path = "support/legacy.rs"]
mod legacy;
#[path = "support/synth.rs"]
mod synth;

// ------------------------------------------------------------------ one case

type Lines = Arc<Mutex<Vec<Result<Value, String>>>>;
type Tasks = Arc<Mutex<Vec<JoinHandle<()>>>>;

async fn read_all(r: DuplexStream, out: Lines) -> std::io::Result<()> {
    let mut lines = BufReader::new(r).lines();
    while let Some(l) = lines.next_line().await? {
        out.lock()
            .unwrap()
            .push(serde_json::from_str(&l).map_err(|_| l));
    }
    Ok(())
}

fn has_response(out: &Lines, id: &Value) -> bool {
    out.lock()
        .unwrap()
        .iter()
        .any(|l| matches!(l, Ok(v) if v.get("method").is_none() && v.get("id") == Some(id)))
}

async fn until_for(wait: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + wait;
    while !f() {
        if Instant::now() >= end {
            return false;
        }
        sleep(Duration::from_millis(10)).await;
    }
    true
}

async fn until(f: impl FnMut() -> bool) -> bool {
    until_for(WAIT, f).await
}

/// One Host session and the tasks the test owns; dropping it stops them on every path.
struct Session {
    host_in: Option<DuplexStream>,
    /// Host bytes written, newlines included.
    sent: u64,
    guard: HostHandle,
    serve: JoinHandle<SessionEnd>,
    reader: JoinHandle<std::io::Result<()>>,
    out: Lines,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.serve.abort();
        self.reader.abort();
    }
}

impl Session {
    /// Starts the guard on fresh Host pipes; `serve` gets the guard and runs the session.
    fn start<F>(answer: Answer, serve: impl FnOnce(HostGuard) -> F) -> Self
    where
        F: Future<Output = SessionEnd> + Send + 'static,
    {
        let (host_in, guard_in) = duplex(8 * MIB);
        let (guard_out, host_out) = duplex(8 * MIB);
        let guard = HostGuard::spawn(guard_in, guard_out, answer);
        let handle = guard.handle.clone();
        let out: Lines = Arc::default();
        Self {
            host_in: Some(host_in),
            sent: 0,
            guard: handle,
            serve: tokio::spawn(serve(guard)),
            reader: tokio::spawn(read_all(host_out, out.clone())),
            out,
        }
    }

    /// Writes one Host message as its compact JSON line.
    async fn send(&mut self, message: &Value) -> bool {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        let Some(host_in) = self.host_in.as_mut() else {
            return false;
        };
        let ok = matches!(timeout(WAIT, host_in.write_all(&line)).await, Ok(Ok(())));
        if ok {
            self.sent += line.len() as u64;
        }
        ok
    }

    /// README section 3's end of a case: the guard settles (every line handled, every work request including cancelled
    /// and waiting ones at its terminal disposition, every queued line written), then Host EOF, the session's end and
    /// the output's EOF, each bounded by `wait`. Any boundary not reached, a failed serve task or a read error is a problem.
    async fn finish(&mut self, wait: Duration) -> Vec<String> {
        let mut problems = Vec::new();
        let (guard, sent) = (self.guard.clone(), self.sent);
        if !until_for(wait, || guard.settled(sent)).await {
            problems.push(format!(
                "the Gateway did not settle within {wait:?} before Host EOF"
            ));
        }
        if let Some(mut host_in) = self.host_in.take() {
            let _ = host_in.shutdown().await;
        }
        match timeout(wait, &mut self.serve).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => problems.push(format!("the serve task failed: {e}")),
            Err(_) => problems.push("the session did not end after Host EOF".into()),
        }
        match timeout(wait, &mut self.reader).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => problems.push(format!("Host output read error: {e}")),
            Ok(Err(e)) => problems.push(format!("the output reader failed: {e}")),
            Err(_) => problems.push("Host output did not reach EOF".into()),
        }
        problems
    }
}

fn counter(ds: &Downstream, method: &str) -> u64 {
    let c = ds.counters();
    match method {
        "tools/list" => &c.tools_list,
        "tools/call" => &c.tools_call,
        "notifications/cancelled" => &c.cancelled,
        other => panic!("no downstream counter for {other}"),
    }
    .load(Ordering::Relaxed)
}

async fn run_vector(rel: &'static str) {
    let mut v: Value = serde_json::from_slice(&verified()[rel]).unwrap();
    expand(&mut v);
    assert_eq!(v["host_revision"].as_str(), rel.split('/').next());
    let done: Arc<Mutex<HashMap<String, u64>>> = Arc::default();
    let tasks: Tasks = Arc::default();
    let mut synth = None;
    let mut command = None;
    let launch = match v["synth"]["kind"].as_str() {
        Some("scripted") => scripted(v["synth"]["on"].clone(), done.clone(), tasks.clone()),
        kind => {
            let s = Synth::new(&format!("gen-{}", rel.replace(['/', '.'], "-")));
            let launch = match kind {
                Some("normal") => {
                    command = Some(s.command());
                    s.launch()
                }
                Some("legacy-only") => s.legacy_launch(),
                k => panic!("synth {k:?}"),
            };
            synth = Some(s);
            launch
        }
    };
    let core_problems: Arc<Mutex<Vec<String>>> = Arc::default();
    let core = match v.get("core") {
        Some(scripts) => scripted_core(scripts.clone(), tasks.clone(), core_problems.clone()),
        None => CoreLaunch::unavailable(),
    };
    // The case runs as its own task so that synth is cleaned up and peer tasks stopped even when it panics.
    let case = tokio::spawn(run_case(v, launch, core, done, command)).await;
    let peers: Vec<JoinHandle<()>> = tasks.lock().unwrap().drain(..).collect();
    let mut stuck = 0;
    for mut peer in peers {
        if timeout(WAIT, &mut peer).await.is_err() {
            peer.abort();
            stuck += 1;
        }
    }
    // Legacy children are ended either way; the root goes only for a case that settled with its normal child's exit
    // confirmed. The cleanup runs as its own task so that its failure never hides the case's own.
    let may_go = root_may_go(&case);
    let cleanup = synth.map(|s| {
        if may_go {
            tokio::spawn(s.remove())
        } else {
            tokio::spawn(s.keep())
        }
    });
    let cleanup_failed = match cleanup {
        Some(task) => task.await.err(),
        None => None,
    };
    let mut problems = match case {
        Ok((problems, _)) => problems,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(e) => vec![format!("the case task failed: {e}")],
    };
    if let Some(e) = cleanup_failed {
        problems.push(format!("test root cleanup failed: {e}"));
    }
    if stuck > 0 {
        problems.push(format!("{stuck} scripted peer task(s) did not end"));
    }
    problems.extend(core_problems.lock().unwrap().drain(..));
    assert!(
        problems.is_empty(),
        "{rel}: {} problem(s)\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// A case's cleanup is certain only when it reached every boundary of its end (`finished` holds none of their
/// problems) and the normal synth child's exit is confirmed.
fn case_settled(finished: &[String], exit_settled: bool) -> bool {
    finished.is_empty() && exit_settled
}

/// Whether the test root may be deleted: the case joined and reported itself settled. A case that panicked or
/// failed to join has no result, never a settled one.
fn root_may_go(case: &Result<(Vec<String>, bool), tokio::task::JoinError>) -> bool {
    matches!(case, Ok((_, true)))
}

impl Synth {
    /// The other branch of the root decision: legacy children are still ended, the root is kept and the case fails.
    async fn keep(self) {
        let unobserved = self.end_children().await;
        panic!(
            "the case or the normal synth child exit is not settled; the test root is kept \
             ({unobserved} legacy child exit(s) unobserved)"
        );
    }
}

/// The version 3 registration of a profile's `servers` (p4-server-registry S13): each a stdio entry with its `allow`,
/// whose command is `command` (the synth copy's absolute path, for a synth the Gateway starts from its entry) or else
/// the server ID, which only the in-memory seams start.
fn registration(servers: &Value, command: Option<&str>) -> Registration {
    common::registered(Value::Object(
        servers
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let id = s["server_id"].as_str().unwrap();
                let allow: Vec<&str> = s["allow"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap())
                    .collect();
                (
                    id.to_owned(),
                    common::stdio(command.unwrap_or(id), Some(&allow)),
                )
            })
            .collect(),
    ))
}

/// The problems of the vector comparison, and whether the case is settled ([`case_settled`]).
async fn run_case(
    v: Value,
    launch: Launch,
    core: CoreLaunch,
    done: Arc<Mutex<HashMap<String, u64>>>,
    command: Option<String>,
) -> (Vec<String>, bool) {
    let profile = &v["profile"];
    let mode = match profile["mode"].as_str() {
        Some("G") => Mode::G,
        Some("H") => Mode::H,
        m => panic!("mode {m:?}"),
    };
    // The Host a case plays is in its messages: the principal is the mode alone (p4-server-registry S2).
    assert!(
        matches!(profile["host"].as_str(), Some("claude-code" | "codex")),
        "host {}",
        profile["host"]
    );
    assert_eq!(profile["record"], false, "no record file is written");
    let registration = registration(&profile["servers"], command.as_deref());
    let principal = Principal { mode };
    let job: Arc<dyn JobProvider + Send + Sync> = match v["conditions"]["job"].as_str() {
        None => Arc::new(FakeJob(Ok(()))),
        Some("fails") => Arc::new(FakeJob(Err(JobError::Create))),
        Some("child-membership-fails") => Arc::new(UncontainedJob),
        Some(c) => panic!("condition {c}"),
    };
    let ds = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        job,
        launch,
    ));
    let job_result = if ds.job_in_place() {
        JobResult::Ok
    } else {
        JobResult::Failed
    };
    let sink = Sink::new(Record::new(
        "vector",
        mode,
        HintResult::Unverified,
        job_result,
    ));
    let gateway = Gateway::with_core(registration, principal, ds.clone(), sink.clone(), core);
    let mut s = Session::start(guard_answer(principal, sink.clone()), |guard| {
        gateway.serve(guard)
    });
    let mut problems = Vec::new();
    // The first Host message follows the end of the first collection sweep (README section 3, server-scale S5), so
    // no search races it.
    if timeout(WAIT, ds.swept()).await.is_err() {
        problems.push(format!("the first sweep did not end within {WAIT:?}"));
    }

    for step in v["host"].as_array().unwrap() {
        if let Some(after) = step["after"].as_str() {
            let parts: Vec<&str> = after.splitn(3, ':').collect();
            let held = match parts[..] {
                ["downstream", method, n] => {
                    let n: u64 = n.parse().unwrap();
                    until(|| counter(&ds, method) >= n).await
                }
                ["script", method, n] => {
                    let n: u64 = n.parse().unwrap();
                    until(|| done.lock().unwrap().get(method).copied().unwrap_or(0) >= n).await
                }
                ["response", id] => {
                    let id = id
                        .parse::<u64>()
                        .map_or_else(|_| Value::from(id), Value::from);
                    until(|| has_response(&s.out, &id)).await
                }
                _ => panic!("condition {after}"),
            };
            if !held {
                problems.push(format!("condition {after} did not hold within {WAIT:?}"));
            }
        }
        if !s.send(&step["send"]).await {
            problems.push(format!("Host write failed: {}", short(&step["send"])));
            break;
        }
    }

    let expected = &v["expected"];
    let want = expected["responses"].as_array().unwrap();
    if !until(|| want.iter().all(|r| has_response(&s.out, &r["id"]))).await {
        problems.push(format!(
            "not every expected response arrived within {WAIT:?}"
        ));
    }
    // Owed downstream cancels go out before the Host input closes; a shortfall is reported by the comparison below.
    let sends = &expected["downstream_sends"];
    until(|| {
        ["tools/list", "tools/call", "notifications/cancelled"]
            .iter()
            .all(|m| sends[*m].as_u64().is_none_or(|n| counter(&ds, m) >= n))
    })
    .await;
    let effects = expected["effects"].as_array().cloned().unwrap_or_default();
    if !until(|| effects.iter().all(|e| sink.call_state(&e["id"]).is_some())).await {
        problems.push(format!(
            "a pinned effect had no terminal state within {WAIT:?}"
        ));
    }
    let finished = s.finish(WAIT).await;
    ds.shutdown().await;
    let settled = case_settled(&finished, ds.exit_settled());
    problems.extend(finished);
    let mut record = sink.snapshot();
    record.synth_revision = ds
        .negotiated()
        .map_or(Revision::None, |r| Revision::from_negotiated(r.as_str()));
    record.late_replies = ds.late();

    // Responses: exactly one per expected id, JSON-equal; nothing else on the Host output.
    let lines = s.out.lock().unwrap().clone();
    let no_response: Vec<Value> = expected["no_response"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut by_id: Vec<(Value, Vec<Value>)> = Vec::new();
    for line in &lines {
        match line {
            Err(raw) => problems.push(format!(
                "unparsable Host line: {}",
                short(&Value::from(raw.as_str()))
            )),
            Ok(m) if m.get("method").is_some() || m.get("id").is_none() => {
                problems.push(format!("Gateway-to-Host message: {}", short(m)))
            }
            Ok(m) => match by_id.iter_mut().find(|(id, _)| *id == m["id"]) {
                Some((_, all)) => all.push(m.clone()),
                None => by_id.push((m["id"].clone(), vec![m.clone()])),
            },
        }
    }
    for w in want {
        match by_id.iter().find(|(id, _)| *id == w["id"]) {
            None => problems.push(format!(
                "id {}: no response; expected {}",
                short(&w["id"]),
                short(w)
            )),
            Some((_, all)) if all.len() > 1 => {
                problems.push(format!("id {}: {} responses", short(&w["id"]), all.len()))
            }
            Some((_, all)) if all[0] != *w => problems.push(format!(
                "id {}:\n  expected {}\n  actual   {}",
                short(&w["id"]),
                short(w),
                short(&all[0])
            )),
            _ => {}
        }
    }
    for (id, all) in &by_id {
        if !want.iter().any(|w| w["id"] == *id) {
            let what = if no_response.contains(id) {
                "no_response id answered"
            } else {
                "unlisted response"
            };
            problems.push(format!("{what}: {}", short(&all[0])));
        }
    }

    // Counters and record fields; null is "not compared".
    for m in ["tools/list", "tools/call", "notifications/cancelled"] {
        if let Some(n) = sends[m].as_u64()
            && counter(&ds, m) != n
        {
            problems.push(format!(
                "downstream {m}: expected {n}, actual {}",
                counter(&ds, m)
            ));
        }
    }
    if let Some(n) = expected["synth_starts"].as_u64()
        && ds.synth_starts() != n
    {
        problems.push(format!(
            "synth_starts: expected {n}, actual {}",
            ds.synth_starts()
        ));
    }
    let rec = &expected["record"];
    let actual = [
        ("host_revision", Value::from(record.host_revision.as_str())),
        (
            "synth_revision",
            Value::from(record.synth_revision.as_str()),
        ),
        ("late_replies", Value::from(record.late_replies)),
        (
            "unexpressible_tools",
            Value::from(record.unexpressible_tools),
        ),
    ];
    for (field, got) in actual {
        if !rec[field].is_null() && rec[field] != got {
            problems.push(format!(
                "record.{field}: expected {}, actual {got}",
                rec[field]
            ));
        }
    }
    // Effects through the Gateway's in-process terminal-state seam (README section 3), never from missing output.
    for effect in expected["effects"].as_array().into_iter().flatten() {
        let got = sink.call_state(&effect["id"]);
        if got != effect["call_state"].as_str() {
            problems.push(format!(
                "effects id {}: expected {}, actual {got:?}",
                short(&effect["id"]),
                effect["call_state"]
            ));
        }
    }

    (problems, settled)
}

// ------------------------------------------------------------------ harness regressions

/// A guard answer for sessions with a scripted stand-in for rmcp.
fn refuse_all() -> Answer {
    Arc::new(|_, m: &Value| {
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": "refused"}}))
            .unwrap()
    })
}

async fn next_line(lines: &mut tokio::io::Lines<BufReader<ReadHalf<SimplexStream>>>) -> Value {
    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
}

#[tokio::test]
async fn the_drain_boundary_keeps_a_queued_forbidden_line() {
    let mut s = Session::start(refuse_all(), |g| async move {
        let mut lines = BufReader::new(g.rmcp_input).lines();
        let mut w = g.rmcp_output;
        let ping = next_line(&mut lines).await;
        // A forbidden notification, then the expected response.
        w.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{}}\n")
            .await
            .unwrap();
        let reply = json!({"jsonrpc": "2.0", "id": ping["id"], "result": {}});
        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        g.handle.wait_end().await
    });
    assert!(
        s.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
            .await
    );
    assert!(until(|| has_response(&s.out, &json!(1))).await);
    assert_eq!(s.finish(WAIT).await, Vec::<String>::new());
    let lines = s.out.lock().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|l| matches!(l, Ok(v) if v["method"] == "notifications/message")),
        "the forbidden line was drained, not lost: {lines:?}"
    );
}

#[tokio::test]
async fn a_serve_panic_after_the_last_expected_response_fails_the_case() {
    let (go, panic_now) = tokio::sync::oneshot::channel::<()>();
    let mut s = Session::start(refuse_all(), |g| async move {
        let mut lines = BufReader::new(g.rmcp_input).lines();
        let mut w = g.rmcp_output;
        let ping = next_line(&mut lines).await;
        let reply = json!({"jsonrpc": "2.0", "id": ping["id"], "result": {}});
        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        let _ = panic_now.await;
        panic!("synthetic serve panic");
    });
    assert!(
        s.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
            .await
    );
    assert!(until(|| has_response(&s.out, &json!(1))).await);
    go.send(()).unwrap();
    let problems = s.finish(WAIT).await;
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("the serve task failed")),
        "{problems:?}"
    );
}

#[tokio::test]
async fn an_unfinished_cancelled_request_blocks_the_drain_boundary() {
    let call = |id: u64| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "echo"}});
    let cancel = |id: u64| json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}});
    // The stand-in for rmcp takes requests and cancels but never ends a handler or answers. It records the id each
    // request reached it under: its handler's end is acknowledged under that id and no other.
    let received = Arc::new(Mutex::new(Vec::<Value>::new()));
    let record = received.clone();
    let mut s = Session::start(refuse_all(), |g| async move {
        let mut lines = BufReader::new(g.rmcp_input).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let m: Value = serde_json::from_str(&line).unwrap();
            if m["method"] == "tools/call" {
                record.lock().unwrap().push(m["id"].clone());
            }
        }
        g.handle.wait_end().await
    });
    for m in [call(1), call(2), cancel(1)] {
        assert!(s.send(&m).await);
    }
    // 1 is cancelled but its handler never ends, so 2 is still waiting: neither is terminal.
    assert!(!until_for(Duration::from_millis(500), || s.guard.settled(s.sent)).await);
    // Control: once 1's handler ends, 2 starts; cancelled and ended in turn, the guard settles.
    assert!(until(|| !received.lock().unwrap().is_empty()).await);
    let first = received.lock().unwrap()[0].clone();
    s.guard.handler_ended(&first);
    assert!(until(|| received.lock().unwrap().len() == 2).await);
    let second = received.lock().unwrap()[1].clone();
    assert!(s.send(&cancel(2)).await);
    sleep(Duration::from_millis(100)).await;
    assert!(!s.guard.settled(s.sent));
    s.guard.handler_ended(&second);
    assert!(until(|| s.guard.settled(s.sent)).await);
    // With 3 left cancelled and unfinished, the case's end reports the boundary it did not reach.
    for m in [call(3), cancel(3)] {
        assert!(s.send(&m).await);
    }
    let problems = s.finish(Duration::from_millis(500)).await;
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("the Gateway did not settle")),
        "{problems:?}"
    );
}

/// Q1-R1 controls: the cleanup decision of a case. Every input is supplied; nothing here starts a process.
#[test]
fn a_case_is_settled_only_with_every_boundary_reached_and_the_normal_exit_confirmed() {
    assert!(case_settled(&[], true));
    assert!(!case_settled(&[], false), "an unconfirmed exit");
    let failed = ["the serve task failed: synthetic".to_owned()];
    assert!(!case_settled(&failed, true), "a boundary not reached");
    assert!(!case_settled(&failed, false));
}

#[tokio::test]
async fn the_root_goes_only_for_a_joined_settled_case() {
    enum End {
        Settled,
        Unsettled,
        Panics,
    }
    async fn ended(end: End) -> (Vec<String>, bool) {
        match end {
            // Ordinary comparison problems are separate from cleanup certainty.
            End::Settled => (vec!["a comparison problem".to_owned()], true),
            End::Unsettled => (Vec::new(), false),
            End::Panics => panic!("synthetic case panic"),
        }
    }
    assert!(root_may_go(&tokio::spawn(ended(End::Settled)).await));
    assert!(!root_may_go(&tokio::spawn(ended(End::Unsettled)).await));
    assert!(
        !root_may_go(&tokio::spawn(ended(End::Panics)).await),
        "a case panic leaves no result"
    );
    let cancelled = tokio::spawn(std::future::pending::<(Vec<String>, bool)>());
    cancelled.abort();
    assert!(
        !root_may_go(&cancelled.await),
        "a case that failed to join leaves no result"
    );
}

/// The kept branch of the decision ends the case without deleting the root; the removal branch then deletes it.
#[tokio::test]
async fn an_unsettled_case_keeps_its_test_root() {
    let roots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
    std::fs::create_dir_all(&roots).unwrap();
    let root = roots.join(format!("gen-keep-{}", std::process::id()));
    std::fs::create_dir(&root).expect("a new test root");
    let synth = || Synth {
        dir: root.clone(),
        children: Arc::default(),
    };
    let kept = tokio::spawn(synth().keep()).await;
    assert!(kept.is_err_and(|e| e.is_panic()), "the case fails");
    assert!(root.is_dir(), "the root is kept");
    synth().remove().await;
    assert!(!root.try_exists().unwrap(), "the removal branch deletes it");
}

macro_rules! vectors {
    ($($name:ident => $path:literal,)*) => {
        $(
            #[tokio::test]
            async fn $name() {
                run_vector($path).await;
            }
        )*
    };
}

/// Vectors whose scripted peer outlasts the 40 s request deadline: the paused clock makes that wait free. A scripted
/// peer is in memory only, so nothing here waits for a process.
macro_rules! paused_vectors {
    ($($name:ident => $path:literal,)*) => {
        $(
            #[tokio::test(start_paused = true)]
            async fn $name() {
                run_vector($path).await;
            }
        )*
    };
}

vectors! {
    v25_g_discovery => "2025-11-25/g-discovery.json",
    v25_g_display_and_closed => "2025-11-25/g-display-and-closed.json",
    v25_g_no_servers => "2025-11-25/g-no-servers.json",
    v25_g_run_code => "2025-11-25/g-run-code.json",
    v25_g_run_code_legacy_synth => "2025-11-25/g-run-code-legacy-synth.json",
    v25_h_legacy_synth => "2025-11-25/h-legacy-synth.json",
    v25_h_modern_synth => "2025-11-25/h-modern-synth.json",
    v25_h_unexpressible_and_null => "2025-11-25/h-unexpressible-and-null.json",
    v25_initialize_identity_mismatch => "2025-11-25/initialize-identity-mismatch.json",
    v25_initialize_identity_missing => "2025-11-25/initialize-identity-missing.json",
    v25_initialize_proposes_2026 => "2025-11-25/initialize-proposes-2026.json",
    v25_initialize_third_revision => "2025-11-25/initialize-third-revision.json",
    v26_g_list_downstream_error => "2026-07-28/g-list-downstream-error.json",
    v26_g_run_code => "2026-07-28/g-run-code.json",
    v26_g_run_code_legacy_synth => "2026-07-28/g-run-code-legacy-synth.json",
    v26_h_admission_and_cancel => "2026-07-28/h-admission-and-cancel.json",
    v26_h_child_job_membership => "2026-07-28/h-child-job-membership.json",
    v26_h_empty_allow => "2026-07-28/h-empty-allow.json",
    v26_h_inline_legacy_synth => "2026-07-28/h-inline-legacy-synth.json",
    v26_h_job_unavailable => "2026-07-28/h-job-unavailable.json",
    v26_h_legacy_scripted_peer => "2026-07-28/h-legacy-scripted-peer.json",
    v26_h_modern_synth => "2026-07-28/h-modern-synth.json",
    v26_h_negotiation_third_revision => "2026-07-28/h-negotiation-third-revision.json",
    v26_lifecycle_discover => "2026-07-28/lifecycle-discover.json",
}

paused_vectors! {
    v25_h_deadline_and_list_changed => "2025-11-25/h-deadline-and-list-changed.json",
    v26_h_scripted_replies => "2026-07-28/h-scripted-replies.json",
}

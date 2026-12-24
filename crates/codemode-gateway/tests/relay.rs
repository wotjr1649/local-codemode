//! long-parallel-runs S7: the relay 3 vectors (codemode-protocol, tests/vectors/relay-v3) through the Gateway's run
//! driver (`run::run`) and pool with a scripted core peer; the pool's verdict log gives the Gateway's verdict on each
//! core frame. The vector set and each file's SHA-256 are checked against its README before any vector is parsed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use codemode_gateway::broker::Principal;
use codemode_gateway::downstream::{Downstream, Launch};
use codemode_gateway::job::FakeJob;
use codemode_gateway::pool::{Pool, SCRIPTS_PER_WORKER, WORKERS_PER_SESSION};
use codemode_gateway::result::RUN_KEY;
use codemode_gateway::run::{self, Core, CoreLaunch, Env, RunCtl, Stop};
use codemode_gateway::settings::Mode;
use codemode_gateway::tools::RunArgs;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use common::*;

const LONG: Duration = Duration::from_secs(60);

// ------------------------------------------------------------------ the scripted core peer

/// The core's ends of one relay: it reads the Gateway's frames and writes its own. The process "exits" when the peer
/// is dropped or when the Gateway terminates it.
struct Peer {
    from_gateway: DuplexStream,
    to_gateway: DuplexStream,
    _exit: oneshot::Sender<()>,
}

/// Every core the Gateway starts and its terminations through the "child handle".
struct Cores {
    rx: mpsc::UnboundedReceiver<Peer>,
    killed: Arc<AtomicU32>,
}

fn cores() -> (CoreLaunch, Cores) {
    let (tx, rx) = mpsc::unbounded_channel();
    let killed = Arc::new(AtomicU32::new(0));
    let k = killed.clone();
    let launch = CoreLaunch::Pipes(Box::new(move || {
        let (gateway_in, from_gateway) = duplex(8 * MIB);
        let (to_gateway, gateway_out) = duplex(8 * MIB);
        let (exit, exited) = oneshot::channel();
        let _ = tx.send(Peer {
            from_gateway,
            to_gateway,
            _exit: exit,
        });
        let k = k.clone();
        let kill = Arc::new(Notify::new());
        let killed = kill.clone();
        Ok(Core {
            output: Box::new(gateway_out),
            input: Box::new(gateway_in),
            terminate: Box::new(move || {
                k.fetch_add(1, Ordering::SeqCst);
                kill.notify_one();
            }),
            exit: Box::pin(async move {
                tokio::select! {
                    _ = exited => {}
                    () = killed.notified() => {}
                }
                true
            }),
        })
    }));
    (launch, Cores { rx, killed })
}

impl Cores {
    async fn next(&mut self) -> Peer {
        timeout(LONG, self.rx.recv()).await.unwrap().unwrap()
    }

    fn killed(&self) -> u32 {
        self.killed.load(Ordering::SeqCst)
    }
}

impl Peer {
    async fn raw(&mut self, body: &[u8]) {
        let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(body);
        self.to_gateway.write_all(&bytes).await.unwrap();
    }

    async fn send(&mut self, v: &Value) {
        self.raw(&serde_json::to_vec(v).unwrap()).await;
    }

    /// A frame header declaring `len` bytes, with no body.
    async fn header(&mut self, len: u32) {
        self.to_gateway.write_all(&len.to_be_bytes()).await.unwrap();
    }

    /// The Gateway's next frame; None at the end of its output.
    async fn recv(&mut self) -> Option<Value> {
        let mut header = [0u8; 4];
        timeout(LONG, self.from_gateway.read_exact(&mut header))
            .await
            .expect("a Gateway frame or EOF")
            .ok()?;
        let mut body = vec![0; u32::from_be_bytes(header) as usize];
        self.from_gateway.read_exact(&mut body).await.ok()?;
        Some(serde_json::from_slice(&body).unwrap())
    }
}

// ------------------------------------------------------------------ the approved set

/// The relay 3 contract, read where the Core owns it.
fn relay_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../codemode-protocol/tests/vectors/relay-v3")
}

/// README "Hashes": file name to SHA-256.
fn approved() -> BTreeMap<String, String> {
    let readme = std::fs::read_to_string(relay_dir().join("README.md")).unwrap();
    let section = readme.split("\n## Hashes").nth(1).expect("README Hashes");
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

/// Every vector's bytes, once; panics unless the set and each hash match the README.
fn verified() -> BTreeMap<String, Vec<u8>> {
    let files: BTreeMap<String, Vec<u8>> = std::fs::read_dir(relay_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|path| path.extension().is_some_and(|x| x == "json"))
        .map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            (name, std::fs::read(&path).unwrap())
        })
        .collect();
    let found: BTreeMap<String, String> =
        files.iter().map(|(k, v)| (k.clone(), sha256(v))).collect();
    let approved = approved();
    assert!(!approved.is_empty(), "no hash in the README");
    assert_eq!(found, approved, "relay vectors differ from the README");
    files
}

/// SHA-256 as lowercase hex (the copy in generations.rs; no hashing dependency is approved).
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
fn sha256_known_answer() {
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

// ------------------------------------------------------------------ the scripted synth

/// Waits past every frame a vector expects: the answer of a call no `tool_result` is listed for.
const UNLISTED: Duration = Duration::from_secs(5);

/// echo answers with its `message`; the calls a vector lists a `tool_result` for answer in that order.
fn synth(order: Vec<String>) -> Launch {
    scripted_delayed(move |m| match m["method"].as_str() {
        Some("tools/list") => vec![(
            Duration::ZERO,
            tools_reply(
                m,
                &json!([{"name": "echo", "inputSchema": {"type": "object",
                    "properties": {"message": {"type": "string"}}}}]),
            ),
        )],
        Some("tools/call") => {
            let text = m["params"]["arguments"]["message"].as_str().unwrap();
            let delay = order
                .iter()
                .position(|t| t == text)
                .map_or(UNLISTED, |at| Duration::from_millis(10 * (at as u64 + 1)));
            vec![(
                delay,
                reply(m, json!({"content": [{"type": "text", "text": text}]})),
            )]
        }
        _ => vec![],
    })
}

// ------------------------------------------------------------------ the vectors

/// `{"$repeat": [s, n]}` is the string `s` repeated `n` times.
fn expand(v: &Value) -> Value {
    match v {
        Value::Object(o) if o.len() == 1 && o.contains_key("$repeat") => {
            let r = &o["$repeat"];
            json!(
                r[0].as_str()
                    .unwrap()
                    .repeat(r[1].as_u64().unwrap() as usize)
            )
        }
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), expand(v))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(expand).collect()),
        v => v.clone(),
    }
}

/// The frames in the order the peer plays them: a `run` the core ignores crossed its `closing`, so it is read before
/// that frame is sent; other ignored frames crossed a `result` and may never be written.
fn playable(frames: &[Value]) -> Vec<&Value> {
    let mut out: Vec<&Value> = Vec::new();
    for f in frames {
        let ignored = f["core"] == "ignored";
        if ignored && f["json"]["type"] == "run" {
            let at = out.iter().rposition(|f| f["json"]["type"] == "closing");
            out.insert(at.unwrap_or(out.len()), f);
        } else if !ignored && f["gateway_side"] != "none" {
            out.push(f);
        }
    }
    out
}

/// Waits until the Gateway has read the core frames sent so far.
async fn read_by_gateway(pool: &Pool, sent: usize) {
    timeout(LONG, async {
        while pool.verdicts().len() < sent {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the Gateway reads each core frame");
}

/// One vector through `run::run`: one run per `host` entry, the core peer writes the core frames, the Gateway's frames
/// are read and compared in order (skipping `gateway_side: none`, comparing `written` for `replaced`), then the verdict
/// on each core frame and each Host result are checked. A run the core gave back must reach the next core.
async fn play(name: &str, v: &Value) {
    let allow: Vec<&str> = v["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let frames = v["frames"].as_array().unwrap();
    let results: Vec<String> = frames
        .iter()
        .filter(|f| f["json"]["type"] == "tool_result" && f["core"] == "accept")
        .map(|f| {
            let text = &f["json"]["outcome"]["result"]["content"][0]["text"];
            text.as_str().unwrap().to_owned()
        })
        .collect();
    let (launch, mut cores) = cores();
    let registration = registration(&allow);
    let principal = Principal { mode: Mode::G };
    let downstream = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        Arc::new(FakeJob(Ok(()))),
        synth(results),
    ));
    let pool = Arc::new(Pool::new(launch));
    let mut ctls = Vec::new();
    let mut runs: Vec<Option<JoinHandle<_>>> = Vec::new();
    for host in v["host"].as_array().unwrap() {
        let env = Env {
            registration: registration.clone(),
            principal,
            downstream: downstream.clone(),
            core: pool.clone(),
        };
        let mut args = RunArgs::from(host["code"].as_str().unwrap());
        args.input = host.get("input").cloned();
        if let Some(t) = host["timeout_seconds"].as_u64() {
            args.timeout_seconds = t;
        }
        let ctl = Arc::new(RunCtl::default());
        ctls.push(ctl.clone());
        runs.push(Some(tokio::spawn(run::run(
            env,
            args,
            false,
            json!(1),
            ctl,
        ))));
        // Each run is submitted before the next: `host[i]` becomes relay run `i`.
        tokio::task::yield_now().await;
    }
    let mut core = cores.next().await;
    let mut verdicts = Vec::new();
    for (i, f) in playable(frames).into_iter().enumerate() {
        if f["from"] == "core" {
            if let Some(j) = f.get("json") {
                core.send(&expand(j)).await;
            } else if let Some(raw) = f["raw"].as_str() {
                core.raw(raw.as_bytes()).await;
            } else {
                core.header(f["declared"].as_u64().unwrap() as u32).await;
            }
            verdicts.push(f["gateway"].as_str().unwrap());
            continue;
        }
        let written = match f["gateway_side"].as_str() {
            Some("replaced") => &f["written"],
            _ => &f["json"],
        };
        // The Host's side of a frame the Gateway writes on its own account.
        if written["type"] == "cancel" && written["reason"] == "user" {
            read_by_gateway(&pool, verdicts.len()).await;
            ctls[written["run"].as_u64().unwrap() as usize].stop(Stop::User);
        }
        if written["type"] == "stop" && written["reason"] == "shutdown" {
            read_by_gateway(&pool, verdicts.len()).await;
            pool.stop(Instant::now() + Duration::from_secs(5));
            for ctl in &ctls {
                ctl.stop(Stop::Shutdown);
            }
        }
        assert_eq!(core.recv().await, Some(expand(written)), "{name} frame {i}");
    }
    read_by_gateway(&pool, verdicts.len()).await;
    assert_eq!(pool.verdicts(), verdicts, "{name}: core frame verdicts");
    // A terminated core the vector has the Gateway write nothing to gets no byte at all.
    if v["expected"]["terminated"] == true && frames.iter().all(|f| f["from"] != "gateway") {
        assert_eq!(core.recv().await, None, "{name}: nothing is written");
    }
    drop(core);
    let expected = v["expected"]["runs"].as_array().unwrap();
    for (i, e) in expected.iter().enumerate() {
        if e["requeued"] == true {
            continue;
        }
        let run = runs[i].take().unwrap();
        let r = json!({"result": timeout(LONG, run).await.unwrap().unwrap()});
        match e["host_error"].as_str() {
            Some(code) => assert_eq!(gateway_error(&r).0, code, "{name} run {i}: {r}"),
            None => assert!(r["result"].get("isError").is_none(), "{name} run {i}: {r}"),
        }
        // short-tool-text S3: a good run keeps its `run` object in `_meta`, any other shows it.
        let has_run = r["result"]["_meta"].get(RUN_KEY).is_some()
            || r["result"]["structuredContent"]["codemode"]
                .get("run")
                .is_some();
        assert_eq!(has_run, e["run"] == true, "{name} run {i}: {r}");
    }
    assert_eq!(
        cores.killed() == 1,
        v["expected"]["terminated"] == true,
        "{name}"
    );
    // A run this core gave back, or never took, waits for another core and is written there.
    let waiting: Vec<usize> = runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.is_some())
        .map(|(i, _)| i)
        .collect();
    if waiting.is_empty() {
        return;
    }
    let mut next = cores.next().await;
    next.send(&json!({"type": "hello", "relay_version": 3, "ipc_version": 3}))
        .await;
    assert_eq!(next.recv().await.unwrap()["type"], "open", "{name}");
    next.send(&json!({"type": "ready"})).await;
    for (number, i) in waiting.into_iter().enumerate() {
        let run = next.recv().await.unwrap();
        assert_eq!(
            (&run["type"], &run["run"], &run["code"]),
            (&json!("run"), &json!(number), &v["host"][i]["code"]),
            "{name}: the run given back"
        );
        next.send(&json!({"type": "started", "run": number})).await;
        next.send(&json!({"type": "result", "run": number, "execution": {
            "run_id": "0".repeat(32), "status": "completed", "output": {"value": 1, "content": []},
            "error": null, "cleanup": "deferred", "calls": []}}))
            .await;
        let done = runs[i].take().unwrap();
        let out = timeout(LONG, done).await.unwrap().unwrap();
        assert_ne!(out.is_error, Some(true), "{name} run {i}");
    }
}

/// Every relay 3 vector, pre-run and active, against the Gateway.
#[tokio::test(start_paused = true)]
async fn relay_vectors_match_the_gateway() {
    let mut played = 0;
    for (name, bytes) in verified() {
        if name == "limits.json" {
            continue;
        }
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        play(&name, &v).await;
        played += 1;
    }
    assert_eq!(played, 21);
}

/// S4: the two numbers, held to the shared vector.
#[test]
fn the_limits_match_the_shared_vector() {
    let limits: Value = serde_json::from_slice(&verified()["limits.json"]).unwrap();
    assert_eq!(
        (
            &limits["scripts_per_worker"],
            &limits["workers_per_session"]
        ),
        (&json!(SCRIPTS_PER_WORKER), &json!(WORKERS_PER_SESSION))
    );
}

/// S6, as the vector README asks: a time outside 1 to 3600 s is refused and nothing is sent to a core.
#[tokio::test(start_paused = true)]
async fn a_timeout_outside_the_bounds_starts_nothing() {
    for timeout_seconds in [0, 3601] {
        let (launch, mut cores) = cores();
        let registration = registration(&["echo"]);
        let principal = Principal { mode: Mode::G };
        let env = Env {
            downstream: Arc::new(Downstream::new(
                registration.clone(),
                principal,
                Arc::new(FakeJob(Ok(()))),
                synth(Vec::new()),
            )),
            registration,
            principal,
            core: Arc::new(Pool::new(launch)),
        };
        let mut args = RunArgs::from("g");
        args.timeout_seconds = timeout_seconds;
        let out = run::run(env, args, false, json!(1), Arc::new(RunCtl::default())).await;
        let out = json!({"result": out});
        assert_eq!(gateway_error(&out).0, "InvalidRequest", "{out}");
        assert!(cores.rx.try_recv().is_err(), "no core was started");
    }
}

#[path = "support/common.rs"]
mod common;

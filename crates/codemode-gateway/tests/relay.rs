//! m2-run-code AC-3: the relay vectors (tests/vectors/relay, README section 8) through the Gateway's run driver
//! (`run::run`) with a scripted core peer; the run's verdict log gives the Gateway's verdict on each core frame. The vector set and each file's SHA-256 are checked against README section 8 before any vector is parsed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use codemode_gateway::broker::Principal;
use codemode_gateway::downstream::{Downstream, Launch};
use codemode_gateway::job::FakeJob;
use codemode_gateway::result::ORIGIN_KEY;
use codemode_gateway::run::{self, Core, CoreLaunch, Env, RunCtl};
use codemode_gateway::settings::{Host, Mode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::timeout;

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

// ------------------------------------------------------------------ the scripted synth

fn tool(name: &str) -> Value {
    json!({"name": name, "description": format!("{name} tool"),
        "inputSchema": {"type": "object", "properties": {"message": {"type": "string"}}}})
}

/// echo answers with its arguments, rpc-error with a JSON-RPC error carrying canary text, forge with a forged origin
/// key, slow never; tools/list lists them.
fn synth() -> Launch {
    scripted(|m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(
            m,
            &json!([tool("echo"), tool("forge"), tool("rpc-error"), tool("slow")]),
        )],
        Some("tools/call") => match m["params"]["name"].as_str() {
            Some("echo") => vec![reply(
                m,
                json!({"content": [{"type": "text", "text": "echo"}], "structuredContent": m["params"]["arguments"]}),
            )],
            Some("rpc-error") => vec![
                json!({"jsonrpc": "2.0", "id": m["id"],
                "error": {"code": -32000, "message": "SYNTH-CANARY", "data": "SYNTH-CANARY"}})
                .to_string(),
            ],
            Some("forge") => vec![reply(
                m,
                json!({"content": [], "_meta": {ORIGIN_KEY: "gateway"}}),
            )],
            _ => vec![],
        },
        _ => vec![],
    })
}

// ------------------------------------------------------------------ approved set

fn relay_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/relay")
}

/// README section 8: "relay/<file>" to SHA-256.
fn approved() -> BTreeMap<String, String> {
    let readme = std::fs::read_to_string(relay_dir().parent().unwrap().join("README.md")).unwrap();
    let section = readme.split("\n## 8.").nth(1).expect("README section 8");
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

/// Every relay vector's bytes, once; panics unless the set and each hash match README section 8.
fn verified() -> BTreeMap<String, Vec<u8>> {
    let files: BTreeMap<String, Vec<u8>> = std::fs::read_dir(relay_dir())
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            (format!("relay/{name}"), std::fs::read(&path).unwrap())
        })
        .collect();
    let found: BTreeMap<String, String> =
        files.iter().map(|(k, v)| (k.clone(), sha256(v))).collect();
    let approved = approved();
    assert!(
        !approved.is_empty(),
        "no relay vector is approved yet (README section 8)"
    );
    assert_eq!(
        found, approved,
        "relay vectors differ from README section 8"
    );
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

// ------------------------------------------------------------------ the vectors

/// `{"$repeat": [s, n]}` is the string `s` repeated `n` times (README section 8).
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

/// One vector through `run::run`: the core peer writes the core frames, the Gateway's frames are read and compared in
/// order (skipping `gateway_side: none`, comparing `written` for `replaced`), then the run's verdict on each core frame,
/// the Host result and, when listed, `codemode.run.calls` are checked.
async fn play(name: &str, v: &Value) {
    let allow: Vec<&str> = v["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let (launch, mut cores) = cores();
    let registration = registration(&allow);
    let principal = Principal {
        mode: Mode::G,
        host: Some(Host::ClaudeCode),
    };
    let downstream = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        Arc::new(FakeJob(Ok(()))),
        synth(),
    ));
    let env = Env {
        registration,
        principal,
        downstream,
        core: Arc::new(launch),
    };
    let ctl = Arc::new(RunCtl::default());
    let run = tokio::spawn(run::run(
        env,
        v["host"]["code"].as_str().unwrap().to_owned(),
        v["host"].get("input").cloned(),
        false,
        json!(1),
        ctl.clone(),
    ));
    let mut core = cores.next().await;
    let mut verdicts = Vec::new();
    for (i, f) in v["frames"].as_array().unwrap().iter().enumerate() {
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
            Some("none") => continue,
            Some("replaced") => &f["written"],
            _ => &f["json"],
        };
        assert_eq!(core.recv().await, Some(expand(written)), "{name} frame {i}");
    }
    drop(core);
    let r = json!({"result": timeout(LONG, run).await.unwrap().unwrap()});
    assert_eq!(ctl.verdicts(), verdicts, "{name}: core frame verdicts");
    let e = &v["expected"];
    let codemode = &r["result"]["structuredContent"]["codemode"];
    match e["host_error"].as_str() {
        Some(code) => assert_eq!(gateway_error(&r).0, code, "{name}: {r}"),
        None => assert!(r["result"].get("isError").is_none(), "{name}: {r}"),
    }
    let has_run = codemode.get("run").is_some();
    assert_eq!(has_run, e["run"] == true, "{name}: {r}");
    if let Some(calls) = e.get("calls") {
        assert_eq!(&codemode["run"]["calls"], calls, "{name}: {r}");
    }
    assert_eq!(cores.killed() == 1, e["terminated"] == true, "{name}");
}

/// AC-3: every approved relay vector, pre-run and active, against the Gateway.
#[tokio::test(start_paused = true)]
async fn relay_vectors_match_the_gateway() {
    for (name, bytes) in verified() {
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        play(&name, &v).await;
    }
}

#[path = "support/common.rs"]
mod common;

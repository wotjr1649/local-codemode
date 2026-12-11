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

use harness::*;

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
        host: Host::ClaudeCode,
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

mod harness {
    // The harness of modes.rs, budgets.rs and results.rs with a core launch (m2-run-code R2) and the R8 session end.
    #![allow(dead_code)]

    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use codemode_gateway::broker::{Principal, Registration};
    use codemode_gateway::downstream::{Downstream, Launch, Pipes, SYNTH_EXE};
    use codemode_gateway::guard::{HostGuard, SessionEnd};
    use codemode_gateway::job::{FakeJob, JobError};
    use codemode_gateway::record::{JobResult, Record};
    use codemode_gateway::result::ORIGIN_KEY;
    use codemode_gateway::run::CoreLaunch;
    use codemode_gateway::server::{Gateway, Sink, guard_answer};
    use codemode_gateway::settings::{Host, Mode, ServerEntry, Settings};
    use codemode_gateway::start::HintResult;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split};
    use tokio::process::{Child, Command};
    use tokio::task::JoinHandle;
    use tokio::time::{sleep, timeout};

    pub const MIB: usize = 1024 * 1024;
    pub const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
    pub const META_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
    pub const META_INFO: &str = "io.modelcontextprotocol/clientInfo";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Rev {
        Legacy,
        Modern,
    }

    pub fn registration_of(servers: &[(&str, &[&str])]) -> Registration {
        Registration::from_settings(&Settings {
            profiles: BTreeMap::new(),
            servers: servers
                .iter()
                .map(|(id, allow)| ServerEntry {
                    server_id: (*id).into(),
                    allow: allow.iter().map(|t| (*t).into()).collect(),
                })
                .collect(),
        })
    }

    pub fn registration(allow: &[&str]) -> Registration {
        registration_of(&[("synth", allow)])
    }

    // ------------------------------------------------------------- downstream peers

    /// A copy of the built synth under target/gateway/test-roots/<case>/, laid out as AC-10.
    pub struct Synth {
        pub dir: PathBuf,
        children: Arc<Mutex<Vec<Child>>>,
    }

    impl Synth {
        pub fn new(case: &str) -> Self {
            let gateway = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway");
            let built = gateway.join("x86_64-pc-windows-msvc/debug").join(SYNTH_EXE);
            assert!(
                built.is_file(),
                "build the workspace first: {built:?} is missing"
            );
            let root = std::fs::canonicalize(&gateway)
                .unwrap()
                .join("test-roots")
                .join(case);
            let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
            let _ = std::fs::remove_dir_all(&root);
            let dir = root.join("target/gateway/x86_64-pc-windows-msvc/debug");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::create_dir_all(root.join(".local/config")).unwrap();
            std::fs::write(root.join("Cargo.toml"), "").unwrap();
            std::fs::copy(&built, dir.join(SYNTH_EXE)).unwrap();
            Self {
                dir,
                children: Arc::default(),
            }
        }

        /// synth started by the Gateway as in serve.
        pub fn launch(&self) -> Launch {
            Launch::Exe(self.dir.clone())
        }

        /// synth started with --legacy-only, which only tests use.
        pub fn legacy_launch(&self) -> Launch {
            let exe = self.dir.join(SYNTH_EXE);
            let children = self.children.clone();
            Launch::Pipes(Box::new(move || {
                let mut child = Command::new(&exe)
                    .arg("--legacy-only")
                    .current_dir(exe.parent().unwrap())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()?;
                let (Some(out), Some(input)) = (child.stdout.take(), child.stdin.take()) else {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                };
                children.lock().unwrap().push(child);
                Ok::<Pipes, std::io::Error>((Box::new(out), Box::new(input)))
            }))
        }

        /// Ends any synth this test started and removes the test root.
        pub async fn remove(self) {
            let children: Vec<Child> = self.children.lock().unwrap().drain(..).collect();
            for mut c in children {
                let _ = c.start_kill();
                let _ = timeout(Duration::from_secs(2), c.wait()).await;
            }
            let root = self.dir.ancestors().nth(4).unwrap().to_path_buf();
            for _ in 0..40 {
                if std::fs::remove_dir_all(&root).is_ok() || !root.exists() {
                    return;
                }
                sleep(Duration::from_millis(50)).await;
            }
        }
    }

    /// A scripted 2025-11-25 peer over in-memory pipes: refuses server/discover, answers initialize, then hands every
    /// other message to `on`, which returns raw lines to write.
    pub fn scripted(on: impl Fn(&Value) -> Vec<String> + Send + Sync + Clone + 'static) -> Launch {
        Launch::Pipes(Box::new(move || {
            let (ours, theirs) = duplex(4 * MIB);
            let on = on.clone();
            tokio::spawn(async move {
                let (r, mut w) = split(theirs);
                let mut lines = BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let m: Value = serde_json::from_str(&line).unwrap();
                    let id = m["id"].clone();
                    let out = match m["method"].as_str() {
                        Some("server/discover") => vec![json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}).to_string()],
                        Some("initialize") => vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                            "serverInfo": {"name": "scripted", "version": "1"}}}).to_string()],
                        Some("notifications/initialized") => vec![],
                        _ => on(&m),
                    };
                    for l in out {
                        if w.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                            return;
                        }
                    }
                }
            });
            let (r, w) = split(ours);
            Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
        }))
    }

    pub fn reply(m: &Value, result: Value) -> String {
        json!({"jsonrpc": "2.0", "id": m["id"], "result": result}).to_string()
    }

    /// A scripted tools/list answer listing `tools` (full tool objects).
    pub fn tools_reply(m: &Value, tools: &Value) -> String {
        reply(m, json!({"tools": tools}))
    }

    // ------------------------------------------------------------------ Host side

    pub struct Session {
        pub ds: Arc<Downstream>,
        pub sink: Arc<Sink>,
        pub rev: Rev,
        pub name: String,
        pub to: DuplexStream,
        from: BufReader<DuplexStream>,
        pub serve: JoinHandle<SessionEnd>,
        next: u64,
    }

    /// A Gateway session with nothing sent yet; the client name is the Host's expected one.
    pub fn raw(
        mode: Mode,
        host: Host,
        rev: Rev,
        registration: Registration,
        launch: Launch,
        core: CoreLaunch,
        job: Result<(), JobError>,
    ) -> Session {
        let principal = Principal { mode, host };
        let ds = Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(job)),
            launch,
        ));
        let sink = Sink::new(Record::new(
            "test",
            mode,
            HintResult::Unverified,
            JobResult::Ok,
        ));
        let (host_in, guard_in) = duplex(4 * MIB);
        let (guard_out, host_out) = duplex(4 * MIB);
        let guard = HostGuard::spawn(guard_in, guard_out, guard_answer(principal, sink.clone()));
        let gateway = Gateway::with_core(registration, principal, ds.clone(), sink.clone(), core);
        // The tail of server::run: an active run is stopped and waited for before synth goes (R8).
        let downstream = ds.clone();
        let serve = tokio::spawn(async move {
            let end = gateway.clone().serve(guard).await;
            gateway.end_run().await;
            downstream.shutdown().await;
            end
        });
        let name = match host {
            Host::ClaudeCode => "claude-code",
            Host::Codex => "codex-mcp-client",
        };
        Session {
            ds,
            sink,
            rev,
            name: name.into(),
            to: host_in,
            from: BufReader::new(host_out),
            serve,
            next: 1,
        }
    }

    /// A Claude Code session, initialized when the revision is 2025-11-25.
    pub async fn session(
        mode: Mode,
        rev: Rev,
        registration: Registration,
        launch: Launch,
        core: CoreLaunch,
    ) -> Session {
        let mut s = raw(
            mode,
            Host::ClaudeCode,
            rev,
            registration,
            launch,
            core,
            Ok(()),
        );
        if rev == Rev::Legacy {
            let name = s.name.clone();
            let r = s
                .initialize(json!({"name": name, "version": "1.0.0"}))
                .await;
            assert_eq!(r["result"]["protocolVersion"], "2025-11-25", "{r}");
        }
        s
    }

    impl Session {
        pub async fn send(&mut self, v: &Value) {
            let mut line = serde_json::to_vec(v).unwrap();
            line.push(b'\n');
            self.to.write_all(&line).await.unwrap();
        }

        /// The next line from the Gateway, as text.
        pub async fn recv_line(&mut self) -> String {
            let mut line = String::new();
            timeout(Duration::from_secs(15), self.from.read_line(&mut line))
                .await
                .expect("a Gateway line within 15 s")
                .unwrap();
            line
        }

        pub async fn recv(&mut self) -> Value {
            serde_json::from_str(&self.recv_line().await).unwrap()
        }

        /// True when no line arrives within `wait`.
        pub async fn silent(&mut self, wait: Duration) -> bool {
            let mut line = String::new();
            timeout(wait, self.from.read_line(&mut line)).await.is_err()
        }

        pub fn id(&mut self) -> u64 {
            self.next += 1;
            self.next
        }

        /// Request `_meta` of a 2026-07-28 request with this session's client name.
        pub fn meta(&self) -> Value {
            json!({META_VERSION: "2026-07-28", META_CAPS: {}, META_INFO: {"name": self.name, "version": "1.0.0"}})
        }

        pub async fn initialize(&mut self, client_info: Value) -> Value {
            let id = self.id();
            let mut params = json!({"protocolVersion": "2025-11-25", "capabilities": {}});
            if !client_info.is_null() {
                params["clientInfo"] = client_info;
            }
            self.send(
                &json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": params}),
            )
            .await;
            let r = self.recv().await;
            if r.get("result").is_some() {
                self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                    .await;
            }
            r
        }

        /// One request with explicit params (a modern request's `_meta` must be in them); returns its response.
        pub async fn request_raw(&mut self, method: &str, params: Value) -> Value {
            let id = self.id();
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await;
            let r = self.recv().await;
            assert_eq!(r["id"], json!(id), "{r}");
            r
        }

        /// One request; a 2026-07-28 session adds its `_meta`.
        pub async fn request(&mut self, method: &str, mut params: Value) -> Value {
            if self.rev == Rev::Modern {
                params["_meta"] = self.meta();
            }
            self.request_raw(method, params).await
        }

        pub async fn list(&mut self) -> Value {
            self.request("tools/list", json!({})).await
        }

        /// Sends a tools/call without waiting; returns its id.
        pub async fn start_call(&mut self, name: &str, args: Value) -> u64 {
            let id = self.id();
            let mut params = json!({"name": name, "arguments": args});
            if self.rev == Rev::Modern {
                params["_meta"] = self.meta();
            }
            self.send(
                &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
            )
            .await;
            id
        }

        /// The next line within `wait`, or None.
        pub async fn recv_within(&mut self, wait: Duration) -> Option<Value> {
            let mut line = String::new();
            match timeout(wait, self.from.read_line(&mut line)).await {
                Ok(Ok(n)) if n > 0 => Some(serde_json::from_str(&line).unwrap()),
                _ => None,
            }
        }

        pub async fn call(&mut self, name: &str, args: Value) -> Value {
            self.request("tools/call", json!({"name": name, "arguments": args}))
                .await
        }

        /// Names in a tools/list response.
        pub async fn names(&mut self) -> Vec<String> {
            let r = self.list().await;
            r["result"]["tools"]
                .as_array()
                .unwrap_or_else(|| panic!("{r}"))
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect()
        }

        pub fn starts(&self) -> u64 {
            self.ds.synth_starts()
        }

        /// Downstream tools/list, tools/call and cancel counts.
        pub fn sent(&self) -> [u64; 3] {
            let c = self.ds.counters();
            [&c.tools_list, &c.tools_call, &c.cancelled]
                .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
        }

        /// Every downstream message sent, of any method (negotiation included).
        pub fn all_sent(&self) -> u64 {
            let c = self.ds.counters();
            [&c.tools_list, &c.tools_call, &c.cancelled, &c.other]
                .map(|a| a.load(std::sync::atomic::Ordering::Relaxed))
                .iter()
                .sum()
        }

        pub fn record(&self) -> Record {
            self.sink.record.lock().unwrap().clone()
        }

        /// Ends the session: Host EOF, synth shut down.
        pub async fn close(mut self) {
            let _ = self.to.shutdown().await;
            let _ = timeout(Duration::from_secs(3), &mut self.serve).await;
            self.ds.shutdown().await;
        }
    }

    /// (error, call_state) of a Gateway-originated result response; asserts the R8 shape.
    pub fn gateway_error(response: &Value) -> (String, Option<String>) {
        let r = &response["result"];
        assert_eq!(r["isError"], true, "{response}");
        assert_eq!(r["_meta"], json!({ORIGIN_KEY: "gateway"}), "{response}");
        assert_eq!(r["content"].as_array().map(Vec::len), Some(1), "{response}");
        let c = &r["structuredContent"]["codemode"];
        (
            c["error"]
                .as_str()
                .unwrap_or_else(|| panic!("{response}"))
                .to_owned(),
            c["call_state"].as_str().map(str::to_owned),
        )
    }

    pub fn is_state(response: &Value, error: &str, state: Option<&str>) -> bool {
        gateway_error(response) == (error.to_owned(), state.map(str::to_owned))
    }

    /// A response without its id, to compare responses of different requests.
    pub fn body(response: &Value) -> Value {
        let mut v = response.clone();
        v.as_object_mut().unwrap().remove("id");
        v
    }
}

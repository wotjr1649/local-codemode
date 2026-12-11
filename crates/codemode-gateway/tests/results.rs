//! AC-6 rows that need no golden vectors: JSON-equal pass-through, R8 error shapes and states, one downstream send
//! per call with no follow-up, late replies, unexpressible definitions, cache hints and no stale metadata, and canary
//! strings kept out of Gateway output and records.

use std::time::Duration;

use codemode_gateway::settings::Mode;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use harness::*;

/// synth's fixed `blocks` content (synth/src/tools.rs `blocks_json`).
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

const ALL: &[&str] = &[
    "blocks",
    "fail",
    "rpc-error",
    "scalar",
    "forge",
    "input-required",
    "task",
    "medium",
    "echo",
];

#[tokio::test]
async fn synth_results_in_four_revision_combinations() {
    let synth = Synth::new("results-combinations");
    for legacy_synth in [false, true] {
        for rev in [Rev::Legacy, Rev::Modern] {
            let launch = if legacy_synth {
                synth.legacy_launch()
            } else {
                synth.launch()
            };
            let mut h = session(Mode::H, rev, registration(ALL), launch).await;
            let modern = rev == Rev::Modern;
            let mut expected = json!({"content": blocks(), "isError": false});
            if modern {
                expected["resultType"] = json!("complete");
            }
            assert_eq!(
                h.call("synth__blocks", json!({})).await["result"],
                expected,
                "{rev:?} {legacy_synth}"
            );
            let mut fail =
                json!({"content": [{"type": "text", "text": "synth fail"}], "isError": true});
            if modern {
                fail["resultType"] = json!("complete");
            }
            assert_eq!(h.call("synth__fail", json!({})).await["result"], fail);
            let medium = h.call("synth__medium", json!({})).await;
            assert_eq!(
                medium["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::len),
                Some(200_000)
            );

            let mut lines = Vec::new();
            for code in [-32000, -32002] {
                let r = h.call("synth__rpc-error", json!({"code": code})).await;
                let mapped = if code == -32002 && modern {
                    -32602
                } else {
                    code
                };
                assert_eq!(
                    r["error"],
                    json!({"code": mapped, "message": "downstream error",
                    "data": {"codemode": {"error": "DownstreamError", "call_state": "response_received"}}}),
                    "{r}"
                );
                lines.push(r.to_string());
            }
            let scalar = h.call("synth__scalar", json!({})).await;
            if legacy_synth {
                // synth's own SDK already moved the number into a text block for its 2025-11-25 peer.
                assert!(
                    scalar["result"].get("structuredContent").is_none(),
                    "{scalar}"
                );
                assert_eq!(scalar["result"]["content"][0]["text"], "42");
            } else if modern {
                assert_eq!(scalar["result"]["structuredContent"], 42);
            } else {
                assert!(
                    is_state(&scalar, "UnsupportedFeature", Some("response_received")),
                    "{scalar}"
                );
            }
            let forge = h.call("synth__forge", json!({})).await;
            assert!(
                is_state(&forge, "ProtocolError", Some("response_received")),
                "{forge}"
            );
            let calls = h.sent()[1];
            let input = h.call("synth__input-required", json!({})).await;
            let task = h.call("synth__task", json!({})).await;
            if legacy_synth {
                // Under --legacy-only both are fixed tool errors, passed on as such.
                for r in [&input, &task] {
                    assert_eq!(r["result"]["isError"], true, "{r}");
                    assert!(r["result"].get("_meta").is_none());
                }
            } else {
                assert!(
                    is_state(&input, "UnsupportedFeature", Some("response_received")),
                    "{input}"
                );
                // rmcp refuses a task reply to a client that declared no tasks: a downstream JSON-RPC error.
                assert_eq!(task["error"]["code"], -32021, "{task}");
                assert_eq!(task["error"]["message"], "downstream error");
            }
            assert_eq!(
                h.sent()[1],
                calls + 2,
                "one send per call, no follow-up or poll"
            );
            lines.extend([input.to_string(), task.to_string()]);
            for l in &lines {
                assert!(!l.contains("CANARY"), "{l}");
            }
            let record = format!("{:?}", h.record());
            assert!(!record.contains("CANARY"), "{record}");
            assert_eq!(
                h.record().codes.downstream_error,
                if legacy_synth { 2 } else { 3 }
            );
            h.close().await;
        }
    }
    synth.remove().await;
}

fn peer_replying(result: Value) -> codemode_gateway::downstream::Launch {
    scripted(move |m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(
            m,
            &json!([{"name": "echo", "inputSchema": {"type": "object"}}]),
        )],
        _ => vec![reply(m, result.clone())],
    })
}

#[tokio::test]
async fn unsupported_complete_replies_are_received() {
    let task = json!({"resultType": "task", "taskId": "t", "status": "working",
        "createdAt": "2026-01-01T00:00:00Z", "lastUpdatedAt": "2026-01-01T00:00:00Z"});
    for result in [task, json!(5), json!({"content": [{"type": "hologram"}]})] {
        let mut h = session(
            Mode::H,
            Rev::Modern,
            registration(&["echo"]),
            peer_replying(result.clone()),
        )
        .await;
        let r = h.call("synth__echo", json!({})).await;
        assert!(
            is_state(&r, "UnsupportedFeature", Some("response_received")),
            "{result}: {r}"
        );
        assert_eq!(h.sent(), [0, 1, 0], "one send, no follow-up or cancel");
        h.close().await;
    }
}

#[tokio::test]
async fn null_and_absent_fields() {
    let null = json!({"content": [], "structuredContent": null, "_meta": {"k": null}});
    let mut modern = session(
        Mode::H,
        Rev::Modern,
        registration(&["echo"]),
        peer_replying(null.clone()),
    )
    .await;
    assert_eq!(
        modern.call("synth__echo", json!({})).await["result"],
        json!({"content": [], "structuredContent": null, "_meta": {"k": null}, "resultType": "complete"})
    );
    modern.close().await;
    let mut legacy = session(
        Mode::H,
        Rev::Legacy,
        registration(&["echo"]),
        peer_replying(null),
    )
    .await;
    let r = legacy.call("synth__echo", json!({})).await;
    assert!(
        is_state(&r, "UnsupportedFeature", Some("response_received")),
        "{r}"
    );
    legacy.close().await;
    let mut absent = session(
        Mode::H,
        Rev::Legacy,
        registration(&["echo"]),
        peer_replying(json!({"content": []})),
    )
    .await;
    assert_eq!(
        absent.call("synth__echo", json!({})).await["result"],
        json!({"content": []})
    );
    absent.close().await;
}

#[tokio::test]
async fn unexpressible_definitions_are_left_out_and_counted() {
    let peer = || {
        scripted(|m| match m["method"].as_str() {
            Some("tools/list") => vec![tools_reply(
                m,
                &json!([
                    {"name": "echo", "inputSchema": {"type": "object"}, "outputSchema": {"type": "object"}},
                    {"name": "arr", "inputSchema": {"type": "object"}, "outputSchema": {"type": "array"}},
                ]),
            )],
            _ => vec![reply(
                m,
                json!({"content": [{"type": "text", "text": "ok"}]}),
            )],
        })
    };
    let reg = || registration(&["echo", "arr"]);
    let mut legacy = session(Mode::H, Rev::Legacy, reg(), peer()).await;
    assert_eq!(legacy.names().await, ["synth__echo"]);
    assert_eq!(legacy.sink.snapshot().unexpressible_tools, 1);
    // A direct call is decided like any other; no metadata is kept for it.
    let lists = legacy.sent()[0];
    assert_eq!(
        legacy.call("synth__arr", json!({})).await["result"]["content"][0]["text"],
        "ok"
    );
    assert_eq!(legacy.sent()[0], lists);
    legacy.close().await;
    let mut modern = session(Mode::H, Rev::Modern, reg(), peer()).await;
    let r = modern.list().await;
    assert_eq!(
        r["result"]["tools"][1]["outputSchema"],
        json!({"type": "array"})
    );
    modern.close().await;
    let mut g = session(Mode::G, Rev::Legacy, reg(), peer()).await;
    let def = g
        .call(
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "arr"}),
        )
        .await;
    assert_eq!(
        def["result"]["structuredContent"]["output_schema"],
        json!({"type": "array"})
    );
    g.close().await;
}

#[tokio::test]
async fn host_cancel_then_late_reply() {
    // "slow" is answered only after its cancel arrives, so that reply is late.
    let peer = scripted(
        |m| match (m["method"].as_str(), m["params"]["name"].as_str()) {
            (Some("tools/call"), Some("slow")) => vec![],
            (Some("notifications/cancelled"), _) => vec![
                json!({"jsonrpc": "2.0", "id": m["params"]["requestId"],
            "result": {"content": [{"type": "text", "text": "SYNTH-CANARY-LATE"}]}})
                .to_string(),
            ],
            (Some("tools/list"), _) => vec![tools_reply(m, &json!([]))],
            _ => vec![reply(
                m,
                json!({"content": [{"type": "text", "text": "ok"}]}),
            )],
        },
    );
    let mut h = session(Mode::H, Rev::Modern, registration(&["slow", "echo"]), peer).await;
    let id = h.id();
    let meta = h.meta();
    h.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "synth__slow", "arguments": {}, "_meta": meta}}))
        .await;
    let end = Instant::now() + Duration::from_secs(5);
    while h.sent()[1] == 0 {
        assert!(Instant::now() < end);
        sleep(Duration::from_millis(20)).await;
    }
    h.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}})).await;
    while h.ds.late() == 0 {
        assert!(Instant::now() < end, "the late reply");
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(h.sent(), [0, 1, 1]);
    // The cancelled request gets no response, and its slot is free again.
    let next = h.call("synth__echo", json!({})).await;
    assert_eq!(next["result"]["content"][0]["text"], "ok", "{next}");
    assert!(h.silent(Duration::from_millis(200)).await);
    h.close().await;
}

#[tokio::test]
async fn hints_ignored_and_no_stale_metadata_after_close() {
    let synth = Synth::new("results-stale");
    let mut h = session(
        Mode::H,
        Rev::Modern,
        registration(&["echo"]),
        synth.launch(),
    )
    .await;
    let first = h.list().await;
    assert_eq!(first["result"]["ttlMs"], 0);
    h.list().await;
    assert_eq!(
        h.sent()[0],
        2,
        "the second list is sent again despite synth's 3,600 s hint"
    );
    h.ds.shutdown().await;
    let after = h.list().await;
    assert_eq!(
        after["error"]["data"],
        json!({"codemode": {"error": "ServerUnavailable"}}),
        "{after}"
    );
    assert_eq!(h.sent()[0], 2);
    h.close().await;
    let mut g = session(
        Mode::G,
        Rev::Legacy,
        registration(&["echo"]),
        synth.launch(),
    )
    .await;
    assert_eq!(g.call("search_tools", json!({"query": "echo"})).await["result"]["structuredContent"]["items"]
        .as_array().map(Vec::len), Some(1));
    g.ds.shutdown().await;
    let r = g.call("search_tools", json!({"query": "echo"})).await;
    assert!(is_state(&r, "ServerUnavailable", None), "{r}");
    g.close().await;
    synth.remove().await;
}

mod harness {
    // The same harness opens modes.rs, budgets.rs and results.rs; each file uses a part of it.
    #![allow(dead_code)]

    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use codemode_gateway::broker::{Principal, Registration};
    use codemode_gateway::downstream::{Downstream, Launch, Pipes, SYNTH_EXE};
    use codemode_gateway::guard::{HostGuard, SessionEnd};
    use codemode_gateway::job::FakeJob;
    use codemode_gateway::record::{JobResult, Record};
    use codemode_gateway::result::ORIGIN_KEY;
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
        to: DuplexStream,
        from: BufReader<DuplexStream>,
        serve: JoinHandle<SessionEnd>,
        next: u64,
    }

    /// A Gateway session with nothing sent yet; the client name is the Host's expected one.
    pub fn raw(
        mode: Mode,
        host: Host,
        rev: Rev,
        registration: Registration,
        launch: Launch,
    ) -> Session {
        let principal = Principal { mode, host };
        let ds = Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(Ok(()))),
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
        let gateway = Gateway::new(registration, principal, ds.clone(), sink.clone());
        let serve = tokio::spawn(gateway.serve(guard));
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
    ) -> Session {
        let mut s = raw(mode, Host::ClaudeCode, rev, registration, launch);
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

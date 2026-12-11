//! AC-5 rows that go through the server routes: the request deadline with its late reply, the downstream receive
//! cap, `MetadataChanged`, the outside-request window, the Host input cap, the 32 downstream messages, the output cap
//! and the guard's own answers in the R4 and R8 shapes.

use std::time::Duration;

use codemode_gateway::broker::Principal;
use codemode_gateway::budget::INPUT_CAP;
use codemode_gateway::guard::{Refusal, SynthClose};
use codemode_gateway::record::{JobResult, Record, Revision};
use codemode_gateway::server::{
    CLIENT_INFO_KEY, IDENTITY_REFUSED, INVALID_ARGUMENTS, Sink, guard_answer,
};
use codemode_gateway::settings::{Host, Mode};
use codemode_gateway::start::HintResult;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use harness::*;

async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn slow_times_out_and_is_cancelled_downstream() {
    let synth = Synth::new("budgets-slow");
    let mut h = session(
        Mode::H,
        Rev::Modern,
        registration(&["slow", "echo"]),
        synth.launch(),
    )
    .await;
    h.call("synth__echo", json!({})).await;
    let started = Instant::now();
    let r = h.call("synth__slow", json!({})).await;
    let took = started.elapsed();
    assert!(is_state(&r, "Timeout", Some("outcome_unknown")), "{r}");
    assert!(
        took >= Duration::from_millis(4_900) && took < Duration::from_secs(6),
        "{took:?}"
    );
    // rmcp in synth drops the reply of a cancelled request, so no late reply follows here; results.rs covers a
    // late reply with a scripted peer.
    assert_eq!(h.sent(), [0, 2, 1], "one call each, one cancel, no retry");
    assert_eq!(
        h.call("synth__echo", json!({"a": 1})).await["result"]["structuredContent"],
        json!({"a": 1})
    );
    assert_eq!(h.starts(), 1);
    h.close().await;
    synth.remove().await;
}

#[tokio::test]
async fn receive_cap_and_metadata_changed() {
    // One session per row: what synth sends after an ended request is charged to the outside-request window.
    let synth = Synth::new("budgets-receive");
    let allow = ["big", "notify", "notify-during"];
    let rows = [
        ("synth__big", json!({}), "ResourceLimitExceeded"),
        (
            "synth__notify-during",
            json!({"bytes": 1024 * 1024}),
            "ResourceLimitExceeded",
        ),
        ("synth__notify", json!({}), "MetadataChanged"),
        ("synth__notify-during", json!({"bytes": 1000}), ""),
    ];
    for (name, args, code) in rows {
        let mut h = session(Mode::H, Rev::Legacy, registration(&allow), synth.launch()).await;
        h.list().await;
        let lists = h.sent()[0];
        let r = h.call(name, args.clone()).await;
        if code.is_empty() {
            assert_eq!(r["result"]["structuredContent"], args);
        } else {
            assert!(is_state(&r, code, Some("outcome_unknown")), "{name}: {r}");
        }
        assert_eq!(
            h.sent()[0],
            lists,
            "nothing is fetched again inside the request"
        );
        // A deadline or limit after send start on an open connection owes exactly one cancel.
        let cancels = u64::from(!code.is_empty());
        wait_for("the owed cancel", || h.sent()[2] >= cancels).await;
        sleep(Duration::from_millis(200)).await;
        assert_eq!(h.sent()[1..], [1, cancels], "{name}");
        assert_eq!(h.ds.closed(), None);
        h.close().await;
    }
    synth.remove().await;
}

#[tokio::test]
async fn outside_request_window_thirty_two_and_thirty_three() {
    let synth = Synth::new("budgets-outside");
    for (count, closes) in [(32, false), (33, true)] {
        let mut h = session(
            Mode::H,
            Rev::Modern,
            registration(&["notify-after", "echo"]),
            synth.launch(),
        )
        .await;
        // The first request starts synth, so its notifications fall in the connection's first window.
        let r = h.call("synth__notify-after", json!({"count": count})).await;
        assert_eq!(r["result"]["structuredContent"], json!({"count": count}));
        if closes {
            wait_for("the closed latch", || h.ds.closed().is_some()).await;
            assert_eq!(h.ds.closed(), Some(SynthClose::OutsideWindow));
            let next = h.call("synth__echo", json!({})).await;
            assert!(
                is_state(&next, "ServerUnavailable", Some("not_dispatched")),
                "{next}"
            );
        } else {
            sleep(Duration::from_millis(500)).await;
            assert_eq!(h.ds.closed(), None);
            assert_eq!(
                h.call("synth__echo", json!({})).await["result"]["structuredContent"],
                json!({})
            );
        }
        assert_eq!(h.starts(), 1, "never restarted");
        h.close().await;
    }
    synth.remove().await;
}

fn echo_peer() -> codemode_gateway::downstream::Launch {
    scripted(|m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(
            m,
            &json!([{"name": "echo", "inputSchema": {"type": "object"}}]),
        )],
        _ => vec![reply(
            m,
            json!({"content": [{"type": "text", "text": "ok"}]}),
        )],
    })
}

#[tokio::test]
async fn host_input_cap_is_the_whole_work_line() {
    for mode in [Mode::H, Mode::G] {
        let mut s = session(mode, Rev::Modern, registration(&["echo"]), echo_peer()).await;
        let name = if mode == Mode::H {
            "synth__echo"
        } else {
            "run_code"
        };
        let meta = s.meta();
        // A tools/call line of exactly `len` bytes, newline excluded; the envelope and metadata count too.
        let call = |id: u64, len: usize| {
            let at = |pad: usize| {
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": {"name": name, "arguments": {"a": "x".repeat(pad)}, "_meta": meta}})
            };
            let v = at(len - at(0).to_string().len());
            assert_eq!(v.to_string().len(), len);
            v
        };
        let state = (mode == Mode::H).then_some("not_dispatched");
        s.send(&call(1001, INPUT_CAP + 1)).await;
        let over = s.recv().await;
        assert_eq!(over["id"], 1001);
        assert!(is_state(&over, "ResourceLimitExceeded", state), "{over}");
        assert_eq!(over["result"]["resultType"], "complete");
        assert_eq!((s.starts(), s.all_sent()), (0, 0));
        s.send(&call(1002, INPUT_CAP)).await;
        let exact = s.recv().await;
        match mode {
            Mode::H => assert_eq!(exact["result"]["content"][0]["text"], "ok"),
            // run_code wants a code string: the cap passed, then the arguments were checked.
            Mode::G => assert!(is_state(&exact, "InvalidRequest", None)),
        }
        // A tools/list has no tool-result form: the fixed Gateway JSON-RPC error.
        let list = json!({"jsonrpc": "2.0", "id": 1003, "method": "tools/list",
            "params": {"_meta": meta, "cursor": "c".repeat(INPUT_CAP)}});
        s.send(&list).await;
        let r = s.recv().await;
        assert_eq!(
            (r["error"]["code"].clone(), r["error"]["data"].clone()),
            (
                json!(-32000),
                json!({"codemode": {"error": "ResourceLimitExceeded"}})
            ),
            "{r}"
        );
        assert_eq!(s.record().codes.resource_limit_exceeded, 2);
        s.close().await;
    }
}

/// A peer that pages each tools/list walk: the page after cursor "p{n}" offers "p{n+1}" until `pages` pages.
fn paging_peer(pages: u64) -> codemode_gateway::downstream::Launch {
    scripted(move |m| {
        let n = m["params"]["cursor"]
            .as_str()
            .and_then(|c| c.strip_prefix('p'))
            .and_then(|c| c.parse::<u64>().ok())
            .unwrap_or(0)
            + 1;
        let mut result = json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]});
        if n < pages {
            result["nextCursor"] = json!(format!("p{n}"));
        }
        vec![reply(m, result)]
    })
}

fn items(r: &Value) -> usize {
    r["result"]["structuredContent"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .len()
}

#[tokio::test]
async fn thirty_two_downstream_messages_per_request_cold_and_warm() {
    let search = json!({"query": "echo"});
    // Cold: the legacy negotiation (server/discover, initialize, notifications/initialized) is part of the 32.
    let mut cold = session(
        Mode::G,
        Rev::Legacy,
        registration(&["echo"]),
        paging_peer(29),
    )
    .await;
    assert_eq!(items(&cold.call("search_tools", search.clone()).await), 1);
    assert_eq!((cold.sent()[0], cold.all_sent()), (29, 32));
    cold.close().await;
    // 32 pages are over the budget cold and within it warm; 33 are over it warm too. The 33rd message is never sent.
    for (pages, warm_fits) in [(32, true), (33, false)] {
        let mut s = session(
            Mode::G,
            Rev::Legacy,
            registration(&["echo"]),
            paging_peer(pages),
        )
        .await;
        let r = s.call("search_tools", search.clone()).await;
        assert!(is_state(&r, "ResourceLimitExceeded", None), "{r}");
        assert_eq!(s.all_sent(), 32);
        let r = s.call("search_tools", search.clone()).await;
        if warm_fits {
            assert_eq!(items(&r), 1);
        } else {
            assert!(is_state(&r, "ResourceLimitExceeded", None), "{r}");
        }
        assert_eq!(s.all_sent(), 64, "{pages} pages");
        s.close().await;
    }
}

#[tokio::test]
async fn oversized_result_becomes_resource_limit_exceeded() {
    // A 600,000-byte schema arrives within the receive cap, but its definition (structuredContent plus the same JSON
    // as text) exceeds the output cap.
    let peer = scripted(|m| {
        let schema = json!({"type": "object", "description": "s".repeat(600_000)});
        vec![tools_reply(
            m,
            &json!([{"name": "echo", "inputSchema": schema}]),
        )]
    });
    let mut g = session(Mode::G, Rev::Modern, registration(&["echo"]), peer).await;
    let r = g
        .call(
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "echo"}),
        )
        .await;
    assert!(is_state(&r, "ResourceLimitExceeded", None), "{r}");
    g.close().await;
}

#[test]
fn guard_answers_have_the_r4_and_r8_shapes() {
    let sink = Sink::new(Record::new("p", Mode::H, HintResult::Match, JobResult::Ok));
    let line = |mode, why, message: &Value| -> Value {
        let principal = Principal {
            mode,
            host: Host::ClaudeCode,
        };
        serde_json::from_slice(&guard_answer(principal, sink.clone())(why, message)).unwrap()
    };
    let call = |name: &str| json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": name, "arguments": "SECRET-INPUT"}});
    let list = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"});
    // R8: Busy is the Gateway JSON-RPC error on every route; only an H call carries not_dispatched.
    let busy = |data: Value| {
        json!({"jsonrpc": "2.0", "id": 9, "error": {"code": -32000,
        "message": "The Gateway is busy; try again later.", "data": {"codemode": data}}})
    };
    let h_call = busy(json!({"error": "Busy", "call_state": "not_dispatched"}));
    let other = busy(json!({"error": "Busy"}));
    let mut inline = call("synth__echo");
    inline["params"]["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    assert_eq!(line(Mode::H, Refusal::Busy, &call("synth__echo")), h_call);
    assert_eq!(line(Mode::H, Refusal::Busy, &inline), h_call);
    assert_eq!(line(Mode::H, Refusal::Busy, &list), other);
    sink.record.lock().unwrap().host_revision = Revision::V20260728;
    for name in ["search_tools", "get_tool_definition", "run_code"] {
        assert_eq!(line(Mode::G, Refusal::Busy, &call(name)), other, "{name}");
    }
    assert_eq!(line(Mode::G, Refusal::Busy, &list), other);
    // The input cap: R8's not_dispatched result for an H call, none in G, the JSON-RPC error for a list.
    let big = line(Mode::H, Refusal::InputTooLarge, &call("synth__echo"));
    assert!(is_state(
        &big,
        "ResourceLimitExceeded",
        Some("not_dispatched")
    ));
    let big = line(Mode::G, Refusal::InputTooLarge, &call("search_tools"));
    assert!(is_state(&big, "ResourceLimitExceeded", None));
    let big_list = line(Mode::H, Refusal::InputTooLarge, &list);
    assert_eq!(
        big_list["error"]["data"],
        json!({"codemode": {"error": "ResourceLimitExceeded"}})
    );
    // Malformed input (R4): G's own tools in G get InvalidRequest; any other name, H and tools/list get -32602.
    assert!(is_state(
        &line(Mode::G, Refusal::Invalid, &call("search_tools")),
        "InvalidRequest",
        None
    ));
    let invalid = json!({"code": -32602, "message": INVALID_ARGUMENTS});
    for (mode, message) in [
        (Mode::G, call("synth__echo")),
        (Mode::G, call("nope")),
        (Mode::H, call("search_tools")),
        (Mode::H, call("synth__echo")),
        (Mode::H, list.clone()),
    ] {
        assert_eq!(line(mode, Refusal::Invalid, &message)["error"], invalid);
    }
    // A contradictory or malformed identity is refused first, whatever the guard's reason (R3).
    for info in [
        json!({"name": "SECRET-other", "version": "1"}),
        json!({"name": "claude-code"}),
    ] {
        let mut wrong = call("search_tools");
        wrong["params"]["_meta"] = json!({CLIENT_INFO_KEY: info});
        for why in [Refusal::Busy, Refusal::Invalid, Refusal::InputTooLarge] {
            for mode in [Mode::G, Mode::H] {
                let r = line(mode, why, &wrong);
                assert_eq!(
                    r["error"],
                    json!({"code": -32602, "message": IDENTITY_REFUSED})
                );
                assert!(!r.to_string().contains("SECRET"), "{r}");
            }
        }
    }
    let record = sink.record.lock().unwrap().clone();
    assert_eq!(
        (
            record.codes.busy,
            record.codes.resource_limit_exceeded,
            record.codes.invalid_request,
            record.methods.tools_call,
            record.methods.tools_list,
        ),
        (7, 3, 1, 5 + 2 + 1 + 4 + 12, 4)
    );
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

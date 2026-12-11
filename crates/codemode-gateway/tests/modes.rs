//! AC-3 (modes, profiles, Host identity), AC-4 (the R4 denial table through the server routes) and AC-7 (`run_code`).
//! Host requests are raw JSON-RPC lines through the I/O guard; downstream is the built synth or a scripted peer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codemode_gateway::downstream::Launch;
use codemode_gateway::record::HostCategory;
use codemode_gateway::server::IDENTITY_REFUSED;
use codemode_gateway::settings::{Host, Mode};
use serde_json::{Value, json};

use harness::*;

fn never_started(opened: Arc<AtomicU64>) -> Launch {
    Launch::Pipes(Box::new(move || {
        opened.fetch_add(1, Ordering::Relaxed);
        Err(std::io::ErrorKind::Unsupported.into())
    }))
}

#[tokio::test]
async fn g_lists_three_tools_and_h_only_allowed_ones() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let opened = Arc::new(AtomicU64::new(0));
        let mut g = session(
            Mode::G,
            rev,
            registration(&["echo"]),
            never_started(opened.clone()),
        )
        .await;
        assert_eq!(
            g.names().await,
            ["search_tools", "get_tool_definition", "run_code"]
        );
        assert_eq!((g.starts(), opened.load(Ordering::Relaxed)), (0, 0));
        g.close().await;
    }
    let synth = Synth::new("modes-h-list");
    for rev in [Rev::Legacy, Rev::Modern] {
        let mut h = session(
            Mode::H,
            rev,
            registration(&["annotated", "echo"]),
            synth.launch(),
        )
        .await;
        let r = h.list().await;
        let tools = r["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["synth__echo", "synth__annotated"]);
        for t in tools {
            assert!(
                t.get("annotations").is_none(),
                "annotations are not forwarded: {t}"
            );
            assert_eq!(t["inputSchema"]["type"], "object");
        }
        // synth offers a 3,600 s TTL; the Host gets the most conservative hints of its revision.
        match rev {
            Rev::Modern => assert_eq!(
                (&r["result"]["ttlMs"], &r["result"]["cacheScope"]),
                (&json!(0), &json!("private"))
            ),
            Rev::Legacy => assert!(
                r["result"].get("ttlMs").is_none() && r["result"].get("cacheScope").is_none()
            ),
        }
        assert_eq!(
            h.call("search_tools", json!({"query": "e"})).await["error"]["message"],
            "unknown tool"
        );
        h.close().await;
    }
    synth.remove().await;
}

#[tokio::test]
async fn capabilities_revisions_and_unrouted_methods() {
    let mut s = raw(
        Mode::G,
        Host::ClaudeCode,
        Rev::Legacy,
        registration(&[]),
        never_started(Arc::default()),
    );
    // An initialize proposing another revision is answered with a supported one.
    let id = s.id();
    s.send(&json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
        "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "1"}}}))
        .await;
    let init = s.recv().await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        init["result"]["capabilities"],
        json!({"tools": {"listChanged": false}})
    );
    for method in ["resources/list", "prompts/list", "completion/complete"] {
        assert_eq!(
            s.request_raw(method, json!({})).await["error"]["code"],
            -32601,
            "{method}"
        );
    }
    s.close().await;

    let mut m = raw(
        Mode::H,
        Host::Codex,
        Rev::Modern,
        registration(&[]),
        never_started(Arc::default()),
    );
    let meta = m.meta();
    let d = m
        .request_raw("server/discover", json!({"_meta": meta}))
        .await;
    assert_eq!(
        d["result"]["supportedVersions"],
        json!(["2026-07-28", "2025-11-25"])
    );
    assert_eq!(
        d["result"]["capabilities"],
        json!({"tools": {"listChanged": false}})
    );
    let mut other = m.meta();
    other["io.modelcontextprotocol/protocolVersion"] = json!("2025-06-18");
    let refused = m.request_raw("tools/list", json!({"_meta": other})).await;
    assert!(refused.get("error").is_some(), "{refused}");
    m.close().await;
}

#[tokio::test]
async fn identity_rows_for_both_hosts_and_revisions() {
    for (host, good, bad) in [
        (Host::ClaudeCode, "claude-code", "codex-mcp-client"),
        (Host::Codex, "codex-mcp-client", "claude-code"),
    ] {
        let start = |rev| {
            raw(
                Mode::G,
                host,
                rev,
                registration(&[]),
                never_started(Arc::default()),
            )
        };
        // 2025-11-25: the identity arrives in initialize, where it is required.
        let mut s = start(Rev::Legacy);
        assert_eq!(
            s.initialize(json!({"name": good, "version": "2.0.1"}))
                .await["result"]["protocolVersion"],
            "2025-11-25"
        );
        assert_eq!(s.names().await.len(), 3);
        assert_eq!(s.record().host, HostCategory::from(host));
        assert_eq!(s.record().client_version, "2.0.1");
        s.close().await;
        let mut s = start(Rev::Legacy);
        let r = s.initialize(json!({"name": bad, "version": "1"})).await;
        assert_eq!(r["error"]["message"], IDENTITY_REFUSED, "{r}");
        assert!(
            !r.to_string().contains(bad),
            "the refusal does not echo the name"
        );
        s.close().await;
        let mut s = start(Rev::Legacy);
        assert!(
            s.initialize(Value::Null).await.get("error").is_some(),
            "missing where required"
        );
        s.close().await;

        // 2026-07-28: every request carries its own identity, which may be absent.
        let mut s = start(Rev::Modern);
        let with = |name: Value| json!({"_meta": {META_VERSION: "2026-07-28", META_CAPS: {}, META_INFO: name}});
        let ok = with(json!({"name": good, "version": "1"}));
        let wrong = with(json!({"name": bad, "version": "1"}));
        let malformed = with(json!({"name": 5}));
        assert!(
            s.request_raw("tools/list", ok.clone())
                .await
                .get("result")
                .is_some()
        );
        // A later contradictory request is refused even after an accepted one.
        assert_eq!(
            s.request_raw("tools/list", wrong.clone()).await["error"]["message"],
            IDENTITY_REFUSED
        );
        assert_eq!(
            s.request_raw(
                "tools/call",
                json!({"name": "run_code", "arguments": {"code": ""},
            "_meta": wrong["_meta"]})
            )
            .await["error"]["message"],
            IDENTITY_REFUSED
        );
        assert_eq!(
            s.request_raw("tools/list", malformed).await["error"]["message"],
            IDENTITY_REFUSED
        );
        // The mode never changes: the same profile still serves G.
        assert_eq!(
            s.request_raw("tools/list", ok).await["result"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        s.close().await;

        let mut s = start(Rev::Modern);
        assert_eq!(
            s.request_raw("tools/list", wrong).await["error"]["message"],
            IDENTITY_REFUSED,
            "first request"
        );
        let absent = json!({"_meta": {META_VERSION: "2026-07-28", META_CAPS: {}}});
        assert!(
            s.request_raw("tools/list", absent)
                .await
                .get("result")
                .is_some(),
            "absent: UNVERIFIED"
        );
        assert_eq!(s.record().host, HostCategory::Absent);
        let no_caps = json!({"_meta": {META_VERSION: "2026-07-28", META_INFO: {"name": good, "version": "1"}}});
        assert!(
            s.request_raw("tools/list", no_caps)
                .await
                .get("error")
                .is_some(),
            "required metadata missing"
        );
        s.close().await;
    }
}

/// The 15-tool catalog as a scripted peer would list it.
fn catalog_peer() -> Launch {
    scripted(|m| match m["method"].as_str() {
        Some("tools/list") => {
            let tools: Vec<Value> = ["echo", "annotated", "blocks", "fail", "rpc-error"]
                .iter()
                .map(|t| json!({"name": t, "description": format!("{t} tool"), "inputSchema": {"type": "object"}}))
                .collect();
            vec![tools_reply(m, &Value::Array(tools))]
        }
        _ => vec![reply(
            m,
            json!({"content": [{"type": "text", "text": "ok"}]}),
        )],
    })
}

#[tokio::test]
async fn denial_is_indistinguishable_on_every_route() {
    // No servers and an empty allow list authorize nothing and start nothing.
    for reg in [registration_of(&[]), registration(&[])] {
        let opened = Arc::new(AtomicU64::new(0));
        let mut g = session(
            Mode::G,
            Rev::Modern,
            reg.clone(),
            never_started(opened.clone()),
        )
        .await;
        let search = g.call("search_tools", json!({"query": "e"})).await;
        assert_eq!(search["result"]["structuredContent"], json!({"items": []}));
        let def = g
            .call(
                "get_tool_definition",
                json!({"server_id": "synth", "tool_id": "echo"}),
            )
            .await;
        assert!(is_state(&def, "AuthorizationDenied", None));
        g.close().await;
        let mut h = session(Mode::H, Rev::Legacy, reg, never_started(opened.clone())).await;
        assert!(h.names().await.is_empty());
        assert_eq!(
            h.call("synth__echo", json!({})).await["error"],
            json!({"code": -32602, "message": "unknown tool"})
        );
        assert_eq!(
            (h.starts(), opened.load(Ordering::Relaxed), h.sent()),
            (0, 0, [0; 3])
        );
        h.close().await;
    }

    let mut g = session(
        Mode::G,
        Rev::Modern,
        registration(&["echo", "blocks"]),
        catalog_peer(),
    )
    .await;
    let items = g.call("search_tools", json!({"query": "o"})).await["result"]["structuredContent"]
        ["items"]
        .clone();
    let ids: Vec<_> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["tool_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["blocks", "echo"],
        "only allowed tools, ordered by tool_id"
    );
    let denied = [
        json!({"server_id": "synth", "tool_id": "fail"}),
        json!({"server_id": "synth", "tool_id": "nope"}),
        json!({"server_id": "other", "tool_id": "echo"}),
    ];
    let mut bodies = Vec::new();
    for args in denied {
        bodies.push(body(&g.call("get_tool_definition", args).await));
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
    assert!(is_state(&json!(bodies[0]), "AuthorizationDenied", None));
    // A synth name in G is an unknown tool.
    assert_eq!(
        g.call("synth__echo", json!({})).await["error"]["message"],
        "unknown tool"
    );
    let found = g
        .call(
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "echo"}),
        )
        .await;
    // m2-run-code R7: the definition carries its TS declaration.
    assert_eq!(
        found["result"]["structuredContent"],
        json!({"server_id": "synth", "tool_id": "echo", "description": "echo tool", "input_schema": {"type": "object"},
            "ts": "/**\n * echo tool\n */\ntype Input = {};"})
    );
    assert_eq!(
        found["result"]["content"][0]["text"],
        found["result"]["structuredContent"].to_string()
    );
    g.close().await;

    let mut h = session(
        Mode::H,
        Rev::Modern,
        registration(&["echo"]),
        catalog_peer(),
    )
    .await;
    assert_eq!(h.names().await, ["synth__echo"]);
    let mut bodies = Vec::new();
    for name in [
        "synth__fail",
        "synth__nope",
        "other__echo",
        "echo",
        "search_tools",
        "synth__",
    ] {
        bodies.push(body(&h.call(name, json!({})).await));
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
    assert_eq!(
        bodies[0]["error"],
        json!({"code": -32602, "message": "unknown tool"})
    );
    assert_eq!(h.sent()[1], 0, "no downstream call for a refused name");
    assert_eq!(
        h.call("synth__echo", json!({})).await["result"]["content"][0]["text"],
        "ok"
    );
    h.close().await;
}

#[tokio::test]
async fn malformed_arguments_are_answered_without_echo() {
    for mode in [Mode::G, Mode::H] {
        for rev in [Rev::Legacy, Rev::Modern] {
            let opened = Arc::new(AtomicU64::new(0));
            let mut s = session(
                mode,
                rev,
                registration(&["echo"]),
                never_started(opened.clone()),
            )
            .await;
            let mut bodies = Vec::new();
            for name in ["synth__echo", "synth__nope", "search_tools", "nope"] {
                for args in [json!("SECRET-INPUT"), json!(["SECRET-INPUT"]), Value::Null] {
                    let r = s.call(name, args).await;
                    assert!(!r.to_string().contains("SECRET"), "{r}");
                    bodies.push(body(&r));
                }
            }
            // R4: G's own tools in G answer with InvalidRequest; any other name, and every name in H, with -32602.
            let invalid = json!({"jsonrpc": "2.0", "error": {"code": -32602, "message": "invalid arguments"}});
            for (i, b) in bodies.iter().enumerate() {
                if mode == Mode::G && (6..9).contains(&i) {
                    assert!(is_state(b, "InvalidRequest", None), "{b}");
                    let complete = b["result"].get("resultType").cloned();
                    let want = (rev == Rev::Modern).then(|| json!("complete"));
                    assert_eq!(complete, want);
                } else {
                    assert_eq!(*b, invalid, "row {i}");
                }
            }
            if rev == Rev::Modern {
                // A present per-request identity is still checked first.
                let mut meta = s.meta();
                meta["io.modelcontextprotocol/clientInfo"] =
                    json!({"name": "other", "version": "1"});
                let r = s
                    .request_raw(
                        "tools/call",
                        json!({"name": "synth__echo", "arguments": 1, "_meta": meta}),
                    )
                    .await;
                assert_eq!(r["error"]["message"], IDENTITY_REFUSED, "{r}");
            }
            let rec = s.record();
            let calls = if rev == Rev::Modern { 13 } else { 12 };
            assert_eq!(rec.methods.tools_call, calls);
            let invalid = if mode == Mode::G { 3 } else { 0 };
            assert_eq!(rec.codes.invalid_request, invalid);
            assert_eq!(
                (s.starts(), opened.load(Ordering::Relaxed), s.sent()),
                (0, 0, [0; 3])
            );
            s.close().await;
        }
    }
}

#[tokio::test]
async fn ping_is_method_not_found_only_in_2026_07_28() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let mut s = session(Mode::H, rev, registration(&["echo"]), catalog_peer()).await;
        // Before and after the first work request, which selects rmcp's 2026-07-28 lifecycle.
        for _ in 0..2 {
            let r = s.request("ping", json!({})).await;
            let want = if rev == Rev::Modern {
                json!({"jsonrpc": "2.0", "error": {"code": -32601, "message": "Method not found"}})
            } else {
                json!({"jsonrpc": "2.0", "result": {}})
            };
            assert_eq!(body(&r), want);
            s.list().await;
        }
        s.close().await;
    }
}

#[tokio::test]
async fn absent_arguments_are_an_empty_object_and_null_is_invalid() {
    let peer = || {
        scripted(|m| match m["method"].as_str() {
            Some("tools/list") => vec![tools_reply(
                m,
                &json!([{"name": "echo", "inputSchema": {"type": "object"}}]),
            )],
            _ => vec![reply(
                m,
                json!({"content": [], "structuredContent": {"seen": m["params"]["arguments"]}}),
            )],
        })
    };
    for mode in [Mode::G, Mode::H] {
        for rev in [Rev::Legacy, Rev::Modern] {
            let mut s = session(mode, rev, registration(&["echo"]), peer()).await;
            let names: &[&str] = if mode == Mode::G {
                &["search_tools", "get_tool_definition", "run_code"]
            } else {
                &["synth__echo"]
            };
            for name in names {
                let absent = s.request("tools/call", json!({"name": name})).await;
                let empty = s.call(name, json!({})).await;
                assert_eq!(body(&absent), body(&empty), "{name}");
                let null = s.call(name, Value::Null).await;
                if mode == Mode::G {
                    assert!(is_state(&null, "InvalidRequest", None), "{null}");
                } else {
                    assert_eq!(
                        body(&null),
                        json!({"jsonrpc": "2.0", "error": {"code": -32602, "message": "invalid arguments"}})
                    );
                    // Downstream sees {} for absent arguments.
                    assert_eq!(
                        absent["result"]["structuredContent"]["seen"],
                        json!({}),
                        "{absent}"
                    );
                }
            }
            s.close().await;
        }
    }
}

#[tokio::test]
async fn identity_is_checked_before_the_guards_busy() {
    // "slow" holds the only active slot; 32 requests wait; then every slot is taken.
    let peer = scripted(|m| match m["params"]["name"].as_str() {
        Some("slow") => vec![],
        _ => vec![tools_reply(m, &json!([]))],
    });
    let mut h = session(Mode::H, Rev::Modern, registration(&["slow"]), peer).await;
    let meta = h.meta();
    let mut wrong = meta.clone();
    wrong[META_INFO] = json!({"name": "other", "version": "1"});
    let call = |id: u64, meta: &Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "synth__slow", "arguments": {}, "_meta": meta}})
    };
    for id in 100..133 {
        h.send(&call(id, &meta)).await;
    }
    h.send(&call(133, &wrong)).await;
    let refused = h.recv().await;
    assert_eq!(refused["id"], 133);
    assert_eq!(refused["error"]["message"], IDENTITY_REFUSED, "{refused}");
    assert!(!refused.to_string().contains("other"));
    h.send(&call(134, &meta)).await;
    let busy = h.recv().await;
    assert_eq!(busy["id"], 134);
    assert_eq!(
        (busy["error"]["code"].clone(), busy["error"]["data"].clone()),
        (
            json!(-32000),
            json!({"codemode": {"error": "Busy", "call_state": "not_dispatched"}})
        ),
        "{busy}"
    );
    h.close().await;
}

/// m2-run-code R9: the Gateway checks come first; with no core to start the run is refused before any downstream
/// send (the relay itself is covered in run_code.rs).
#[tokio::test]
async fn run_code_checks_input_and_needs_a_core() {
    let mut g = session(
        Mode::G,
        Rev::Legacy,
        registration(&["echo"]),
        catalog_peer(),
    )
    .await;
    let run = |code: Value| json!({"code": code, "input": {"a": [1]}});
    assert!(is_state(
        &g.call("run_code", run(json!("1+1"))).await,
        "VerificationFailed",
        None
    ));
    assert_eq!((g.starts(), g.sent()), (0, [0; 3]));
    g.call("search_tools", json!({"query": "echo"})).await;
    assert_eq!((g.starts(), g.sent()), (1, [1, 0, 0]));
    assert!(is_state(
        &g.call("run_code", run(json!("1+1"))).await,
        "VerificationFailed",
        None
    ));
    assert!(is_state(
        &g.call("run_code", run(json!(5))).await,
        "InvalidRequest",
        None
    ));
    assert!(is_state(
        &g.call("run_code", json!({})).await,
        "InvalidRequest",
        None
    ));
    assert_eq!(
        (g.starts(), g.sent()),
        (1, [1, 0, 0]),
        "run_code sends nothing downstream"
    );
    g.close().await;
}

#[tokio::test]
async fn search_pages_matches_and_rejects_bad_input() {
    let ids: Vec<String> = (0..25).map(|i| format!("t{i:02}")).collect();
    let allow: Vec<&str> = ids.iter().map(String::as_str).collect();
    let listed = ids.clone();
    let peer = scripted(move |m| {
        let mut tools: Vec<Value> = listed
            .iter()
            .rev()
            .map(|t| json!({"name": t, "description": "plain", "inputSchema": {"type": "object"}}))
            .collect();
        tools[0]["title"] = json!("Alpha\u{1b}[31m Tool");
        tools[1]["description"] = json!("x".repeat(2000));
        vec![tools_reply(m, &Value::Array(tools))]
    });
    let mut g = session(Mode::G, Rev::Modern, registration(&allow), peer).await;
    let first =
        g.call("search_tools", json!({"query": "T"})).await["result"]["structuredContent"].clone();
    let page: Vec<_> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["tool_id"].clone())
        .collect();
    assert_eq!(page, ids[..20].iter().map(|s| json!(s)).collect::<Vec<_>>());
    assert_eq!(first["next_cursor"], "20");
    let second = g
        .call("search_tools", json!({"query": "t", "cursor": "20"}))
        .await["result"]["structuredContent"]
        .clone();
    assert_eq!(second["items"].as_array().unwrap().len(), 5);
    assert!(second.get("next_cursor").is_none());
    // Every search fetches the list again: no metadata cache across requests.
    assert_eq!(g.sent()[0], 2);
    let alpha =
        g.call("search_tools", json!({"query": "ALPHA"})).await["result"]["structuredContent"]
            .clone();
    assert_eq!(
        alpha["items"],
        json!([{"server_id": "synth", "tool_id": "t24", "title": "Alpha[31m Tool", "description": "plain"}])
    );
    let long = g.call("search_tools", json!({"query": "t23"})).await["result"]["structuredContent"]
        ["items"][0]["description"]
        .clone();
    assert_eq!(long.as_str().unwrap().chars().count(), 1024);
    let sent = g.sent();
    for bad in [
        json!({"query": ""}),
        json!({"query": "q".repeat(257)}),
        json!({"query": 5}),
        json!({"query": "t", "cursor": "10"}),
        json!({"query": "t", "cursor": 20}),
        json!({"query": "t", "extra": 1}),
        json!({}),
    ] {
        assert!(
            is_state(
                &g.call("search_tools", bad.clone()).await,
                "InvalidRequest",
                None
            ),
            "{bad}"
        );
    }
    assert!(is_state(
        &g.call("get_tool_definition", json!({"server_id": "synth"}))
            .await,
        "InvalidRequest",
        None
    ));
    assert_eq!(g.sent(), sent, "malformed input sends nothing");
    assert!(
        g.call("search_tools", json!({"query": "q".repeat(256)}))
            .await["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    g.close().await;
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

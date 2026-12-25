//! AC-3 (modes and Host identity), AC-4 (the R4 denial table through the server routes) and AC-7 (`run_code`).
//! Host requests are raw JSON-RPC lines through the I/O guard; downstream is the built synth or a scripted peer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codemode_gateway::downstream::Launch;
use codemode_gateway::record::HostCategory;
use codemode_gateway::settings::{Host, Mode};
use codemode_gateway::tools::{NO_HIT_HINT, SEARCH_USAGE};
use serde_json::{Value, json};

use common::*;
use harness::*;
use synth::*;

fn never_started(opened: Arc<AtomicU64>) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        opened.fetch_add(1, Ordering::Relaxed);
        Err(std::io::ErrorKind::Unsupported.into())
    }))
}

#[tokio::test]
async fn g_lists_run_code_and_h_only_allowed_ones() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let opened = Arc::new(AtomicU64::new(0));
        let mut g = session(
            Mode::G,
            rev,
            registration(&["echo"]),
            never_started(opened.clone()),
        )
        .await;
        assert_eq!(g.names().await, ["run_code"]);
        // The one start is the link's background start at session start (p4-server-registry S7); the G listing
        // starts nothing.
        g.settled().await;
        assert_eq!((g.starts(), opened.load(Ordering::Relaxed)), (1, 1));
        // short-tool-text S11: the two Host-side names are unknown tools, with valid and with absent arguments.
        let unknown = json!({"code": -32602, "message": "unknown tool"});
        for (name, args) in [
            ("search_tools", json!({"query": "e"})),
            (
                "get_tool_definition",
                json!({"server_id": "synth", "tool_id": "echo"}),
            ),
        ] {
            assert_eq!(g.call(name, args).await["error"], unknown, "{name}");
            let absent = g.request("tools/call", json!({"name": name})).await;
            assert_eq!(absent["error"], unknown, "{name}");
        }
        assert_eq!(g.names().await, ["run_code"], "a later list");
        assert_eq!(
            (g.starts(), opened.load(Ordering::Relaxed), g.sent()),
            (1, 1, [0; 3])
        );
        g.close().await;
    }
    let synth = Synth::new("modes-h-list");
    for rev in [Rev::Legacy, Rev::Modern] {
        let mut h = session(
            Mode::H,
            rev,
            synth.registration(&["annotated", "echo"]),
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
    // server-scale S6: H tells the Host when its published set changes.
    assert_eq!(
        d["result"]["capabilities"],
        json!({"tools": {"listChanged": true}})
    );
    let mut other = m.meta();
    other["io.modelcontextprotocol/protocolVersion"] = json!("2025-06-18");
    let refused = m.request_raw("tools/list", json!({"_meta": other})).await;
    assert!(refused.get("error").is_some(), "{refused}");
    m.close().await;
}

/// server-instructions S3: both revisions carry the same G instructions; H carries none.
#[tokio::test]
async fn instructions_are_g_only_and_equal_in_both_revisions() {
    let start = |mode, rev| {
        raw(
            mode,
            Host::Codex,
            rev,
            registration(&["echo"]),
            never_started(Arc::default()),
        )
    };
    let mut legacy = start(Mode::G, Rev::Legacy);
    let init = legacy
        .initialize(json!({"name": "codex-mcp-client", "version": "1"}))
        .await;
    legacy.close().await;
    let text = init["result"]["instructions"].as_str().unwrap_or_default();
    assert!(
        text.ends_with("\nRegistered servers (server_id): synth"),
        "{init}"
    );
    for (mode, want) in [(Mode::G, Some(text)), (Mode::H, None)] {
        let mut modern = start(mode, Rev::Modern);
        let meta = modern.meta();
        let d = modern
            .request_raw("server/discover", json!({"_meta": meta}))
            .await;
        assert!(d.get("result").is_some(), "{d}");
        assert_eq!(d["result"]["instructions"].as_str(), want, "{mode:?}");
        modern.close().await;
    }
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
        assert_eq!(s.names().await.len(), 1);
        assert_eq!(s.record().host, HostCategory::from(host));
        assert_eq!(s.record().client_version, "2.0.1");
        s.close().await;
        // A version 3 start expects no client name (p4-server-registry S9): the other Host's name is accepted.
        let mut s = start(Rev::Legacy);
        let r = s.initialize(json!({"name": bad, "version": "1"})).await;
        assert_eq!(r["result"]["protocolVersion"], "2025-11-25", "{r}");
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
        // A later other or malformed name refuses nothing either (p4-server-registry S9).
        assert!(
            s.request_raw("tools/list", wrong.clone())
                .await
                .get("result")
                .is_some()
        );
        let run = s
            .request_raw(
                "tools/call",
                json!({"name": "run_code", "arguments": {"code": ""},
            "_meta": wrong["_meta"]}),
            )
            .await;
        assert!(run.get("result").is_some(), "{run}");
        assert!(
            s.request_raw("tools/list", malformed)
                .await
                .get("result")
                .is_some()
        );
        // The mode never changes: the session still serves G.
        assert_eq!(
            s.request_raw("tools/list", ok).await["result"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        s.close().await;

        let mut s = start(Rev::Modern);
        let absent = json!({"_meta": {META_VERSION: "2026-07-28", META_CAPS: {}}});
        assert!(
            s.request_raw("tools/list", absent)
                .await
                .get("result")
                .is_some(),
            "absent: UNVERIFIED"
        );
        assert_eq!(s.record().host, HostCategory::Absent);
        assert!(
            s.request_raw("tools/list", wrong)
                .await
                .get("result")
                .is_some(),
            "another Host's name"
        );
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
        let mut g = calling_session(
            Mode::G,
            Rev::Modern,
            reg.clone(),
            never_started(opened.clone()),
        )
        .await;
        let search = g.discover("search_tools", json!({"query": "e"})).await;
        assert_eq!(
            search["result"]["structuredContent"],
            json!({"items": [], "hint": NO_HIT_HINT})
        );
        let def = g
            .discover(
                "get_tool_definition",
                json!({"server_id": "synth", "tool_id": "echo"}),
            )
            .await;
        assert!(is_state(&def, "AuthorizationDenied", None));
        assert_eq!(opened.load(Ordering::Relaxed), 0);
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

    let mut g = calling_session(
        Mode::G,
        Rev::Modern,
        registration(&["echo", "blocks"]),
        catalog_peer(),
    )
    .await;
    // A search leaves out a link that is still starting (p4-server-registry S7).
    g.settled().await;
    let items = g.discover("search_tools", json!({"query": "o"})).await["result"]
        ["structuredContent"]["items"]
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
        bodies.push(body(&g.discover("get_tool_definition", args).await));
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
    assert!(is_state(&json!(bodies[0]), "AuthorizationDenied", None));
    // A synth name in G is an unknown tool, as the two Host-side discovery names are.
    for name in ["synth__echo", "search_tools", "get_tool_definition"] {
        assert_eq!(
            g.call(name, json!({})).await["error"],
            json!({"code": -32602, "message": "unknown tool"}),
            "{name}"
        );
    }
    let found = g
        .discover(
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
            for name in [
                "synth__echo",
                "synth__nope",
                "run_code",
                "nope",
                "search_tools",
                "get_tool_definition",
            ] {
                for args in [json!("SECRET-INPUT"), json!(["SECRET-INPUT"]), Value::Null] {
                    let r = s.call(name, args).await;
                    assert!(!r.to_string().contains("SECRET"), "{r}");
                    bodies.push(body(&r));
                }
            }
            // R4: G's own tool in G answers with InvalidRequest; any other name, and every name in H, with -32602.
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
                // A present per-request identity refuses nothing (p4-server-registry S9): the arguments are.
                let mut meta = s.meta();
                meta["io.modelcontextprotocol/clientInfo"] =
                    json!({"name": "other", "version": "1"});
                let r = s
                    .request_raw(
                        "tools/call",
                        json!({"name": "synth__echo", "arguments": 1, "_meta": meta}),
                    )
                    .await;
                assert_eq!(body(&r), invalid, "{r}");
            }
            let rec = s.record();
            let calls = if rev == Rev::Modern { 19 } else { 18 };
            assert_eq!(rec.methods.tools_call, calls);
            let invalid = if mode == Mode::G { 3 } else { 0 };
            assert_eq!(rec.codes.invalid_request, invalid);
            // The one start is the link's background start (p4-server-registry S7); nothing here sent anything.
            s.settled().await;
            assert_eq!(
                (s.starts(), opened.load(Ordering::Relaxed), s.sent()),
                (1, 1, [0; 3])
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
                &["run_code"]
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
            if mode == Mode::G {
                for name in ["search_tools", "get_tool_definition"] {
                    let absent = s.request("tools/call", json!({"name": name})).await;
                    let empty = s.call(name, json!({})).await;
                    assert_eq!(body(&absent), body(&empty), "{name}");
                    assert_eq!(absent["error"]["message"], "unknown tool", "{name}");
                    let null = s.call(name, Value::Null).await;
                    assert_eq!(null["error"]["message"], "invalid arguments", "{name}");
                }
            }
            s.close().await;
        }
    }
}

/// A version 3 start expects no client name (p4-server-registry S9): a request with another name meets the guard's
/// Busy like any other.
#[tokio::test]
async fn another_identity_is_busy_like_any_request() {
    // "slow" holds every direct place; 32 requests wait; then every slot is taken.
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
    let full = 100 + codemode_gateway::guard::DIRECT_PLACES as u64 + 32;
    for id in 100..full {
        h.send(&call(id, &meta)).await;
    }
    h.send(&call(full, &wrong)).await;
    let refused = h.recv().await;
    assert_eq!(refused["id"], full);
    assert!(!refused.to_string().contains("other"));
    h.send(&call(full + 1, &meta)).await;
    let busy = h.recv().await;
    assert_eq!(busy["id"], full + 1);
    for r in [refused, busy] {
        assert_eq!(
            (r["error"]["code"].clone(), r["error"]["data"].clone()),
            (
                json!(-32000),
                json!({"codemode": {"error": "Busy", "call_state": "not_dispatched"}})
            ),
            "{r}"
        );
    }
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
    // The one start is the link's background start (p4-server-registry S7), which the counts below must not race.
    g.settled().await;
    let run = |code: Value| json!({"code": code, "input": {"a": [1]}});
    assert!(is_state(
        &g.call("run_code", run(json!("1+1"))).await,
        "VerificationFailed",
        None
    ));
    assert_eq!((g.starts(), g.sent()), (1, [0; 3]));
    // short-tool-text S11: a Host-side discovery name starts and sends nothing.
    let old = g.call("search_tools", json!({"query": "echo"})).await;
    assert_eq!(old["error"]["message"], "unknown tool");
    assert_eq!((g.starts(), g.sent()), (1, [0, 0, 0]));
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
        (1, [0, 0, 0]),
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
    let mut g = calling_session(Mode::G, Rev::Modern, registration(&allow), peer).await;
    // A search leaves out a link that is still starting (p4-server-registry S7).
    g.settled().await;
    let first =
        g.discover("search_tools", json!({"query": "T"})).await["result"]["structuredContent"]
            .clone();
    let page: Vec<_> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["tool_id"].clone())
        .collect();
    assert_eq!(page, ids[..20].iter().map(|s| json!(s)).collect::<Vec<_>>());
    assert_eq!(first["next_cursor"], "20");
    assert_eq!(
        first["items"][0],
        json!({"server_id": "synth", "tool_id": "t00", "description": "plain", "ts": "type Input = {};"})
    );
    let second = g
        .discover("search_tools", json!({"query": "t", "cursor": "20"}))
        .await["result"]["structuredContent"]
        .clone();
    assert_eq!(second["items"].as_array().unwrap().len(), 5);
    assert!(second.get("next_cursor").is_none());
    // Searches read the catalog the sweep filled and send nothing (server-scale S6).
    assert_eq!(g.sent()[0], 0);
    let alpha =
        g.discover("search_tools", json!({"query": "ALPHA"})).await["result"]["structuredContent"]
            .clone();
    assert_eq!(
        alpha["items"],
        json!([{"server_id": "synth", "tool_id": "t24", "title": "Alpha[31m Tool", "description": "plain",
            "ts": "type Input = {};"}])
    );
    let long = g.discover("search_tools", json!({"query": "t23"})).await["result"]["structuredContent"]
        ["items"][0]["description"]
        .clone();
    assert_eq!(long.as_str().unwrap().chars().count(), 1024);
    // The final page holds the remaining items exactly, the titled one last.
    assert_eq!(
        second["items"][0],
        json!({"server_id": "synth", "tool_id": "t20", "description": "plain", "ts": "type Input = {};"})
    );
    assert_eq!(second["items"][4], alpha["items"][0]);
    // A match by description alone pages like any other: 24 of the 25 descriptions are "plain".
    let plain =
        g.discover("search_tools", json!({"query": "PLAIN"})).await["result"]["structuredContent"]
            .clone();
    assert_eq!(plain["items"].as_array().unwrap().len(), 20);
    assert_eq!(plain["next_cursor"], "20");
    let rest = g
        .discover("search_tools", json!({"query": "plain", "cursor": "20"}))
        .await["result"]["structuredContent"]
        .clone();
    assert_eq!(rest["items"].as_array().unwrap().len(), 4);
    assert!(rest.get("next_cursor").is_none());
    let sent = g.sent();
    for bad in [
        json!({"query": "q".repeat(257)}),
        json!({"query": 5}),
        json!({"query": "t", "cursor": "10"}),
        json!({"query": "t", "cursor": 20}),
        json!({"query": "t", "extra": 1}),
        json!({}),
    ] {
        let refused = g.discover("search_tools", bad.clone()).await;
        assert!(is_state(&refused, "InvalidRequest", None), "{bad}");
        assert_eq!(
            refused["result"]["structuredContent"]["codemode"]["message"], SEARCH_USAGE,
            "{bad}"
        );
    }
    assert!(is_state(
        &g.discover("get_tool_definition", json!({"server_id": "synth"}))
            .await,
        "InvalidRequest",
        None
    ));
    assert_eq!(g.sent(), sent, "malformed input sends nothing");
    assert!(
        g.discover("search_tools", json!({"query": "q".repeat(256)}))
            .await["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    g.close().await;
}

/// The close check both session harnesses share: a task that joined is Ok; a held one and a failed one are not.
#[tokio::test(start_paused = true)]
async fn serve_end_check_separates_joined_held_and_failed_tasks() {
    let mut joined = tokio::spawn(async { 7_u8 });
    let joined_out = close::serve_ended(&mut joined).await;
    // A task held past the bound: its outcome is taken, then it is released and observed before anything is asserted.
    let (release, hold) = tokio::sync::oneshot::channel::<()>();
    let mut held = tokio::spawn(async move {
        let _ = hold.await;
        9_u8
    });
    let held_out = close::serve_ended(&mut held).await;
    let _ = release.send(());
    let held_end = held.await;
    let mut failed = tokio::spawn(std::future::pending::<u8>());
    failed.abort();
    let failed_out = close::serve_ended(&mut failed).await;
    assert_eq!(joined_out, Ok(7));
    assert_eq!(
        held_out,
        Err("the Gateway serve task did not end within 3 s".to_owned())
    );
    assert_eq!(held_end.unwrap(), 9);
    assert!(
        failed_out
            .as_ref()
            .is_err_and(|e| e.starts_with("the Gateway serve task failed to join")),
        "{failed_out:?}"
    );
}

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/synth.rs"]
mod synth;

impl Session {
    /// Names in a tools/list response.
    async fn names(&mut self) -> Vec<String> {
        let r = self.list().await;
        r["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{r}"))
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn starts(&self) -> u64 {
        self.ds.synth_starts()
    }
}

/// A response without its id, to compare responses of different requests.
fn body(response: &Value) -> Value {
    let mut v = response.clone();
    v.as_object_mut().unwrap().remove("id");
    v
}

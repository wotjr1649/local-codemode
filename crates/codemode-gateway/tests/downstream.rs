//! R6 downstream connection: Job gate, authorization before any start or send, send counters, revision checks,
//! the disabled SDK list cache, the closed latch and restarts, request limits and late replies. Peers are test-local
//! rmcp servers or scripted JSON-RPC peers over in-memory pipes; the built synth executable is registered by its
//! absolute path, and by its bare name over `PATH` in the built Gateway (p4-server-registry S5, S13).

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codemode_gateway::broker::{Principal, Target};
use codemode_gateway::downstream::{
    Downstream, Environment, Launch, Pipes, RequestScope, SYNTH_EXE, SendError, View,
};
use codemode_gateway::guard::{Reply, SynthClose};
use codemode_gateway::job::{FakeJob, JobError, UncontainedJob};
use codemode_gateway::settings::Mode;
use codemode_gateway::start::HINT_VAR;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode,
    InputRequiredResult, JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};

#[path = "support/common.rs"]
mod common;
use common::registration;
#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[allow(dead_code)]
#[path = "support/bounded.rs"]
mod bounded;
use bounded::ChildOwner;
#[path = "support/install.rs"]
mod install;
use install::Install;

const PRINCIPAL: Principal = Principal { mode: Mode::H };

fn server() -> Target {
    Target::Server("synth".into())
}

fn tool(name: &str) -> Target {
    Target::Tool("synth".into(), name.into())
}

fn params(name: &str) -> CallToolRequestParams {
    CallToolRequestParams::new(name.to_owned())
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

/// A launch that serves one in-memory peer and counts how often it was opened.
fn pipes_launch(
    opened: Arc<AtomicU64>,
    serve: impl Fn(tokio::io::DuplexStream) + Send + Sync + 'static,
) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        opened.fetch_add(1, Ordering::Relaxed);
        let (ours, theirs) = duplex(4 * 1024 * 1024);
        serve(theirs);
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }))
}

// ------------------------------------------------------------ rmcp test peer

#[derive(Clone, Copy)]
struct Peer {
    versions: &'static [ProtocolVersion],
}

const BOTH: &[ProtocolVersion] = &[ProtocolVersion::V_2025_11_25, ProtocolVersion::V_2026_07_28];

impl ServerHandler for Peer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(self.versions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = Tool::new("echo", "echo", Arc::new(JsonObject::new()));
        Ok(ListToolsResult::with_all_items(vec![tool]).with_ttl_ms(3_600_000))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match &*request.name {
            "rpc-error" => Err(ErrorData::new(ErrorCode(-32000), "SYNTH-CANARY-RPC", None)),
            "input-required" => Ok(InputRequiredResult::from_request_state("s").into()),
            _ => Ok(CallToolResult::success(vec![ContentBlock::text("ok")]).into()),
        }
    }
}

fn rmcp_peer(
    versions: &'static [ProtocolVersion],
) -> impl Fn(tokio::io::DuplexStream) + Send + Sync {
    move |io| {
        tokio::spawn(async move {
            if let Ok(s) = (Peer { versions }).serve(split(io)).await {
                let _ = s.waiting().await;
            }
        });
    }
}

// --------------------------------------------------------- scripted JSON-RPC peer

/// A legacy peer: refuses server/discover with -32601, answers initialize with `revision`, then hands every other
/// message to `on`, which returns raw lines to write (an empty line string ends the peer).
fn scripted(
    revision: &'static str,
    on: impl Fn(&Value) -> Vec<String> + Send + Sync + Clone + 'static,
) -> impl Fn(tokio::io::DuplexStream) + Send + Sync {
    move |io| {
        let on = on.clone();
        tokio::spawn(async move {
            let (r, mut w) = split(io);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let id = m["id"].clone();
                let out = match m["method"].as_str() {
                    Some("server/discover") => vec![json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}).to_string()],
                    Some("initialize") => vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": revision, "capabilities": {"tools": {}},
                        "serverInfo": {"name": "scripted", "version": "1"}}}).to_string()],
                    Some("notifications/initialized") => vec![],
                    _ => on(&m),
                };
                for l in out {
                    if l.is_empty() {
                        return;
                    }
                    if w.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
            }
        });
    }
}

fn reply(m: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": m["id"], "result": result}).to_string()
}

fn tools_reply(m: &Value) -> String {
    reply(
        m,
        json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}),
    )
}

fn ok_call(m: &Value) -> String {
    reply(m, json!({"content": [{"type": "text", "text": "ok"}]}))
}

// -------------------------------------------------------------------- tests

#[tokio::test]
async fn no_job_means_no_start_and_server_unavailable() {
    let opened = Arc::new(AtomicU64::new(0));
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Err(JobError::Assign))),
        pipes_launch(opened.clone(), rmcp_peer(BOTH)),
    );
    let scope = ds.begin(soon());
    assert_eq!(
        scope.list_tools(&server(), None).await.unwrap_err(),
        SendError::Unavailable
    );
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ServerUnavailable", "not_dispatched")
    );
    assert_eq!((ds.synth_starts(), opened.load(Ordering::Relaxed)), (0, 0));
}

#[tokio::test]
async fn denied_targets_start_and_send_nothing() {
    for allow in [&[][..], &["fail"][..]] {
        let opened = Arc::new(AtomicU64::new(0));
        let ds = Downstream::new(
            registration(allow),
            PRINCIPAL,
            Arc::new(FakeJob(Ok(()))),
            pipes_launch(opened.clone(), rmcp_peer(BOTH)),
        );
        let scope = ds.begin(soon());
        let refusals = [
            scope.list_tools(&tool("echo"), None).await.err(),
            scope.call_tool(&tool("echo"), params("echo")).await.err(),
            scope.call_tool(&server(), params("echo")).await.err(),
            scope.call_tool(&tool("fail"), params("echo")).await.err(),
            scope
                .call_tool(&Target::Tool("other".into(), "echo".into()), params("echo"))
                .await
                .err(),
            scope
                .list_tools(&Target::Server("other".into()), None)
                .await
                .err(),
        ];
        let empty_allow = allow.is_empty();
        for (i, r) in refusals.iter().enumerate() {
            // With "fail" allowed, list_tools(server) is allowed but the first entry uses a Tool target.
            assert_eq!(
                r.as_ref(),
                Some(&SendError::Denied),
                "case {i}, allow {allow:?}"
            );
        }
        if empty_allow {
            assert_eq!(
                scope.list_tools(&server(), None).await.unwrap_err(),
                SendError::Denied
            );
        }
        assert_eq!((ds.synth_starts(), opened.load(Ordering::Relaxed)), (0, 0));
        let c = ds.counters();
        assert_eq!(
            [&c.tools_list, &c.tools_call, &c.cancelled, &c.other]
                .map(|a| a.load(Ordering::Relaxed)),
            [0; 4]
        );
    }
}

#[tokio::test]
async fn modern_peer_no_cache_and_variants() {
    let opened = Arc::new(AtomicU64::new(0));
    let ds = Downstream::new(
        registration(&["echo", "rpc-error", "input-required"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(opened.clone(), rmcp_peer(BOTH)),
    );
    let scope = ds.begin(soon());
    let first = scope.list_tools(&server(), None).await.unwrap();
    assert_eq!(first.ttl_ms, Some(3_600_000), "the peer offered a long TTL");
    assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2026_07_28));
    scope.list_tools(&server(), None).await.unwrap();
    assert_eq!(
        ds.counters().tools_list.load(Ordering::Relaxed),
        2,
        "the second list is sent again"
    );
    assert!(matches!(
        scope.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
    assert!(matches!(
        scope
            .call_tool(&tool("input-required"), params("input-required"))
            .await,
        Ok(CallToolResponse::InputRequired(_))
    ));
    let err = scope
        .call_tool(&tool("rpc-error"), params("rpc-error"))
        .await
        .unwrap_err();
    assert!(matches!(&err, SendError::Rpc(e) if e.code == ErrorCode(-32000)));
    assert!(matches!(scope.reply(), Some(Reply { error: true, .. })));
    assert_eq!(
        (err.code(), err.call_state()),
        ("DownstreamError", "response_received")
    );
    let c = ds.counters();
    assert_eq!(c.tools_call.load(Ordering::Relaxed), 3);
    // The scope's count is every message it sent; the negotiation (server/discover) belongs to the link's start,
    // which is charged to no request (p4-server-registry S7).
    let other = c.other.load(Ordering::Relaxed);
    assert!(other >= 1, "server/discover counts as other");
    assert_eq!(u64::from(scope.sent()), all_sent(&ds) - other);
    assert_eq!((ds.synth_starts(), opened.load(Ordering::Relaxed)), (1, 1));
}

#[tokio::test]
async fn legacy_peer_falls_back_to_2025_11_25() {
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| match m["method"].as_str() {
                Some("tools/list") => vec![tools_reply(m)],
                _ => vec![ok_call(m)],
            }),
        ),
    );
    let scope = ds.begin(soon());
    assert_eq!(
        scope.list_tools(&server(), None).await.unwrap().tools.len(),
        1
    );
    assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2025_11_25));
    assert!(matches!(
        scope.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
}

/// A revision outside every one rmcp 3.13 defines is a negotiation refusal that closes the link for the process (S5;
/// the older defined revisions negotiate, `downstream.rs` `older_stdio_revisions_negotiate`).
#[tokio::test]
async fn other_revision_is_refused_and_latched() {
    let opened = Arc::new(AtomicU64::new(0));
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            opened.clone(),
            scripted("2024-10-07", |m| vec![tools_reply(m)]),
        ),
    );
    let scope = ds.begin(soon());
    let err = scope.list_tools(&server(), None).await.unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ProtocolError", "not_dispatched")
    );
    assert_eq!(ds.closed(), Some(SynthClose::Negotiation));
    assert_eq!(
        scope.list_tools(&server(), None).await.unwrap_err(),
        SendError::Unavailable
    );
    assert_eq!(ds.counters().tools_list.load(Ordering::Relaxed), 0);
    assert_eq!((ds.synth_starts(), opened.load(Ordering::Relaxed)), (1, 1));
}

/// An exit closes the link until a later request starts it again (S7): nothing is re-sent on the new connection.
#[tokio::test]
async fn an_exited_connection_restarts_for_a_later_request() {
    let opened = Arc::new(AtomicU64::new(0));
    // The peer exits on its first tools/call.
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            opened.clone(),
            scripted("2025-11-25", |m| match m["method"].as_str() {
                Some("tools/list") => vec![tools_reply(m)],
                _ => vec![String::new()],
            }),
        ),
    );
    let scope = ds.begin(soon());
    scope.list_tools(&server(), None).await.unwrap();
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ServerUnavailable", "outcome_unknown")
    );
    assert_eq!(ds.closed(), Some(SynthClose::Exited));
    drop(scope);
    let scope = ds.begin(soon());
    assert_eq!(
        scope.list_tools(&server(), None).await.unwrap().tools.len(),
        1
    );
    assert_eq!(ds.closed(), None);
    assert_eq!((ds.synth_starts(), opened.load(Ordering::Relaxed)), (2, 2));
    assert_eq!(
        ds.counters().tools_call.load(Ordering::Relaxed),
        1,
        "no call is re-sent"
    );
}

#[tokio::test]
async fn synth_request_closes_and_ends_the_call() {
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| match m["method"].as_str() {
                Some("tools/list") => vec![tools_reply(m)],
                _ => vec![
                    json!({"jsonrpc": "2.0", "id": "s1", "method": "ping"}).to_string(),
                    ok_call(m),
                ],
            }),
        ),
    );
    let scope = ds.begin(soon());
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(err, SendError::Closed);
    assert_eq!(ds.closed(), Some(SynthClose::SynthRequest));
}

#[tokio::test]
async fn deadline_cancels_and_the_late_reply_is_discarded() {
    // "slow" is answered only after its cancel arrives: that reply is late.
    let ds = Downstream::new(
        registration(&["echo", "slow"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| {
                match (m["method"].as_str(), m["params"]["name"].as_str()) {
        (Some("tools/call"), Some("slow")) => vec![],
        (Some("notifications/cancelled"), _) => vec![json!({"jsonrpc": "2.0", "id": m["params"]["requestId"], "result": {"content": []}}).to_string()],
        _ => vec![ok_call(m)],
    }
            }),
        ),
    );
    let scope = ds.begin(Instant::now() + Duration::from_millis(800));
    let err = scope
        .call_tool(&tool("slow"), params("slow"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("Timeout", "outcome_unknown")
    );
    drop(scope);
    let deadline = Instant::now() + Duration::from_secs(3);
    while ds.late() == 0 && Instant::now() < deadline {
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(ds.counters().cancelled.load(Ordering::Relaxed), 1);
    assert_eq!(ds.late(), 1);
    let scope = ds.begin(soon());
    assert!(matches!(
        scope.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
    let err = ds
        .begin(Instant::now())
        .list_tools(&server(), None)
        .await
        .unwrap_err();
    assert_eq!(err, SendError::Timeout { dispatched: false });
}

/// A log notification padded with `pad` bytes of data.
fn note(pad: usize) -> String {
    json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "d".repeat(pad)}}).to_string()
}

#[tokio::test]
async fn receive_trip_after_send_cancels_once_and_the_reply_is_late() {
    // R8: notifications push "slow" past its receive budget while the reply is withheld until the cancel.
    let ds = Downstream::new(
        registration(&["echo", "slow"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| {
                match (m["method"].as_str(), m["params"]["name"].as_str()) {
                    (Some("tools/call"), Some("slow")) => vec![note(600_000), note(600_000)],
                    (Some("notifications/cancelled"), _) => vec![json!({"jsonrpc": "2.0", "id": m["params"]["requestId"], "result": {"content": []}}).to_string()],
                    _ => vec![ok_call(m)],
                }
            }),
        ),
    );
    let scope = ds.begin(soon());
    let err = scope
        .call_tool(&tool("slow"), params("slow"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ResourceLimitExceeded", "outcome_unknown")
    );
    drop(scope);
    let deadline = Instant::now() + Duration::from_secs(3);
    while ds.late() == 0 && Instant::now() < deadline {
        sleep(Duration::from_millis(20)).await;
    }
    let c = ds.counters();
    // One call, no retry, exactly one cancel, and only the reply is late.
    assert_eq!(
        (
            c.tools_call.load(Ordering::Relaxed),
            c.cancelled.load(Ordering::Relaxed),
            ds.late()
        ),
        (1, 1, 1)
    );
    assert_eq!(ds.closed(), None);
    let scope = ds.begin(soon());
    assert!(matches!(
        scope.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
}

/// A call whose reply is preceded by a log notification padded so the request receives exactly `total` bytes.
fn receive_exactly(total: usize) -> impl Fn(&Value) -> Vec<String> + Send + Sync + Clone {
    move |m: &Value| {
        if m["method"] == "tools/list" {
            return vec![tools_reply(m)];
        }
        let answer = ok_call(m);
        let base = json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": ""}}).to_string();
        let pad = total - answer.len() - 1 - base.len() - 1;
        let note = json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": "d".repeat(pad)}}).to_string();
        vec![note, answer]
    }
}

#[tokio::test]
async fn receive_cap_boundary() {
    for (total, ok) in [(1024 * 1024, true), (1024 * 1024 + 1, false)] {
        let ds = Downstream::new(
            registration(&["echo"]),
            PRINCIPAL,
            Arc::new(FakeJob(Ok(()))),
            pipes_launch(
                Arc::default(),
                scripted("2025-11-25", receive_exactly(total)),
            ),
        );
        // Start the connection in its own scope so only the call's bytes count below.
        let warmup = ds.begin(soon());
        warmup.list_tools(&server(), None).await.unwrap();
        drop(warmup);
        let scope = ds.begin(soon());
        let r = scope.call_tool(&tool("echo"), params("echo")).await;
        if ok {
            assert!(matches!(r, Ok(CallToolResponse::Complete(_))), "{r:?}");
            assert_eq!(scope.received(), total as u64);
        } else {
            let err = r.unwrap_err();
            assert_eq!(
                (err.code(), err.call_state()),
                ("ResourceLimitExceeded", "outcome_unknown")
            );
        }
        // The reply that crosses the cap is complete, so only the owed cancel shows the call was abandoned.
        let cancels = u64::from(!ok);
        let deadline = Instant::now() + Duration::from_secs(3);
        while ds.counters().cancelled.load(Ordering::Relaxed) < cancels && Instant::now() < deadline
        {
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(ds.counters().cancelled.load(Ordering::Relaxed), cancels);
        assert_eq!(ds.closed(), None);
    }
}

/// long-parallel-runs S3: a reply far over the line cap, its id written last, fails its own call. The open call of
/// another run and the next call of the same scope succeed; a second reply to the id is late.
#[tokio::test]
async fn an_oversized_reply_fails_only_its_own_call() {
    let open: Arc<Mutex<(Option<Value>, Option<Value>)>> = Arc::default();
    let ds = Downstream::new(
        registration(&["echo", "big", "hold"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", move |m| {
                let name = m["params"]["name"].as_str();
                match (m["method"].as_str(), name) {
                    (Some("tools/call"), Some("hold" | "big")) => {
                        let mut open = open.lock().unwrap();
                        if name == Some("big") {
                            open.0 = Some(m.clone());
                        } else {
                            open.1 = Some(m.clone());
                        }
                        let (Some(big), Some(hold)) = (&open.0, &open.1) else {
                            return vec![];
                        };
                        let text = "b".repeat(2 * 1024 * 1024);
                        vec![
                            format!(
                                r#"{{"result":{{"content":[{{"type":"text","text":"{text}"}}]}},"jsonrpc":"2.0","id":{}}}"#,
                                big["id"]
                            ),
                            ok_call(big),
                            ok_call(hold),
                        ]
                    }
                    (Some("notifications/cancelled"), _) => vec![],
                    (Some("tools/list"), _) => vec![tools_reply(m)],
                    _ => vec![ok_call(m)],
                }
            }),
        ),
    );
    let warmup = ds.begin(soon());
    warmup.list_tools(&server(), None).await.unwrap();
    drop(warmup);
    let (held, big) = (ds.begin(soon()), ds.begin(soon()));
    let hold_target = tool("hold");
    let big_target = tool("big");
    let (one, two) = tokio::join!(
        held.call_tool(&hold_target, params("hold")),
        big.call_tool(&big_target, params("big")),
    );
    assert!(matches!(one, Ok(CallToolResponse::Complete(_))), "{one:?}");
    let err = two.unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ResourceLimitExceeded", "outcome_unknown")
    );
    assert!(matches!(
        big.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
    let c = ds.counters();
    let deadline = Instant::now() + Duration::from_secs(3);
    while c.cancelled.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        sleep(Duration::from_millis(20)).await;
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        (c.cancelled.load(Ordering::Relaxed), ds.late(), ds.closed()),
        (1, 1, None)
    );
}

#[tokio::test]
async fn over_cap_complete_reply_cancels_once_on_an_open_connection() {
    let ds = Downstream::new(
        registration(&["echo", "big"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| {
                match (m["method"].as_str(), m["params"]["name"].as_str()) {
                    (Some("tools/call"), Some("big")) => vec![reply(
                        m,
                        json!({"content": [{"type": "text", "text": "b".repeat(1024 * 1024 + 1024)}]}),
                    )],
                    (Some("notifications/cancelled"), _) => vec![],
                    (Some("tools/list"), _) => vec![tools_reply(m)],
                    _ => vec![ok_call(m)],
                }
            }),
        ),
    );
    let warmup = ds.begin(soon());
    warmup.list_tools(&server(), None).await.unwrap();
    drop(warmup);
    let scope = ds.begin(soon());
    let err = scope
        .call_tool(&tool("big"), params("big"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ResourceLimitExceeded", "outcome_unknown")
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while ds.counters().cancelled.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        sleep(Duration::from_millis(20)).await;
    }
    sleep(Duration::from_millis(200)).await;
    let c = ds.counters();
    // One call and one cancel, both paid by the call's own scope, and no retry.
    assert_eq!(
        (
            c.tools_call.load(Ordering::Relaxed),
            c.cancelled.load(Ordering::Relaxed),
            scope.sent()
        ),
        (1, 1, 2)
    );
    assert_eq!(ds.closed(), None);
    // long-parallel-runs S3: the refused reply costs its call alone; the same scope calls again.
    assert!(matches!(
        scope.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
    assert_eq!(scope.sent(), 3);
    drop(scope);
    let next = ds.begin(soon());
    assert!(matches!(
        next.call_tool(&tool("echo"), params("echo")).await,
        Ok(CallToolResponse::Complete(_))
    ));
    assert_eq!(next.sent(), 1);
    assert_eq!(c.cancelled.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn list_changed_during_a_request_is_metadata_changed() {
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| match m["method"].as_str() {
                Some("tools/list") => vec![tools_reply(m)],
                _ => vec![
                    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
                        .to_string(),
                ],
            }),
        ),
    );
    let scope = ds.begin(soon());
    scope.list_tools(&server(), None).await.unwrap();
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("MetadataChanged", "outcome_unknown")
    );
    assert_eq!(
        ds.counters().tools_list.load(Ordering::Relaxed),
        1,
        "nothing is fetched again"
    );
}

/// Every message the send function sent, of any method.
fn all_sent(ds: &Downstream) -> u64 {
    let c = ds.counters();
    [&c.tools_list, &c.tools_call, &c.cancelled, &c.other]
        .map(|a| a.load(Ordering::Relaxed))
        .iter()
        .sum()
}

#[tokio::test]
async fn thirty_two_messages_per_request_cold_and_warm() {
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| vec![tools_reply(m)]),
        ),
    );
    let over = |e: SendError| (e.code(), e.call_state());
    // Cold: the negotiation (server/discover, initialize, notifications/initialized) belongs to the link's start, which
    // is charged to no request (p4-server-registry S7), so 32 lists fit.
    let scope = ds.begin(soon());
    let mut lists = 0;
    let err = loop {
        match scope.list_tools(&server(), None).await {
            Ok(_) => lists += 1,
            Err(e) => break e,
        }
    };
    assert_eq!(over(err), ("ResourceLimitExceeded", "not_dispatched"));
    let negotiation = ds.counters().other.load(Ordering::Relaxed);
    assert_eq!(negotiation, 3);
    assert_eq!((scope.sent(), all_sent(&ds)), (32, 32 + negotiation));
    assert_eq!(lists, 32);
    drop(scope);
    // Warm: 32 lists, then the 33rd is refused without a send.
    let scope = ds.begin(soon());
    for _ in 0..32 {
        scope.list_tools(&server(), None).await.unwrap();
    }
    let err = scope.list_tools(&server(), None).await.unwrap_err();
    assert_eq!(over(err), ("ResourceLimitExceeded", "not_dispatched"));
    assert_eq!((scope.sent(), all_sent(&ds)), (32, 64 + negotiation));
    drop(scope);
    ds.begin(soon()).list_tools(&server(), None).await.unwrap();
}

#[tokio::test]
async fn a_call_at_the_boundary_is_refused_and_a_timed_out_call_sends_its_cancel() {
    // Lists are answered; "slow" never is.
    let ds = Downstream::new(
        registration(&["echo", "slow"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| {
                match (m["method"].as_str(), m["params"]["name"].as_str()) {
                    (Some("tools/list"), _) => vec![tools_reply(m)],
                    (Some("tools/call"), Some("slow")) => vec![],
                    _ => vec![ok_call(m)],
                }
            }),
        ),
    );
    ds.begin(soon()).list_tools(&server(), None).await.unwrap();
    // Warm, 31 messages sent: one left is no room for a call and its cancellation.
    let scope = ds.begin(soon());
    for _ in 0..31 {
        scope.list_tools(&server(), None).await.unwrap();
    }
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("ResourceLimitExceeded", "not_dispatched")
    );
    assert_eq!(ds.counters().tools_call.load(Ordering::Relaxed), 0);
    drop(scope);
    // 30 sent: the call goes out, times out, and its cancellation is the 32nd message.
    let scope = ds.begin(Instant::now() + Duration::from_millis(1_500));
    for _ in 0..30 {
        scope.list_tools(&server(), None).await.unwrap();
    }
    let err = scope
        .call_tool(&tool("slow"), params("slow"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("Timeout", "outcome_unknown")
    );
    let end = Instant::now() + Duration::from_secs(3);
    while ds.counters().cancelled.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < end, "the cancellation is sent");
        sleep(Duration::from_millis(20)).await;
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(scope.sent(), 32);
    assert_eq!(ds.counters().cancelled.load(Ordering::Relaxed), 1);
    // The only message ever withheld is the second of the explicit and the SDK's cancel for the same call.
    assert!(ds.counters().withheld.load(Ordering::Relaxed) <= 1);
}

/// A legacy peer over pipes holding `buf` bytes that negotiates and then never reads again.
fn stalled_launch(buf: usize, opened: Arc<AtomicU64>) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        opened.fetch_add(1, Ordering::Relaxed);
        let (ours, theirs) = duplex(buf);
        tokio::spawn(async move {
            let (r, mut w) = split(theirs);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let out = match m["method"].as_str() {
                    Some("server/discover") => {
                        json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "Method not found"}})
                    }
                    Some("initialize") => json!({"jsonrpc": "2.0", "id": m["id"], "result": {
                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "stalled", "version": "1"}}}),
                    _ => break,
                };
                w.write_all(format!("{out}\n").as_bytes()).await.unwrap();
            }
            // Keep both pipe ends open without reading.
            std::future::pending::<()>().await;
        });
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }))
}

#[tokio::test]
async fn stalled_downstream_writes_latch_the_connection() {
    let opened = Arc::new(AtomicU64::new(0));
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        stalled_launch(16 * 1024, opened.clone()),
    );
    let mut args = JsonObject::new();
    args.insert("pad".into(), json!("p".repeat(6 * 1024)));
    let mut outcomes = Vec::new();
    for _ in 0..6 {
        let scope = ds.begin(Instant::now() + Duration::from_millis(600));
        let mut p = params("echo");
        p.arguments = Some(args.clone());
        let started = Instant::now();
        let err = scope.call_tool(&tool("echo"), p).await.unwrap_err();
        outcomes.push((err, started.elapsed()));
    }
    // The third call's write stalls past its deadline: the connection is closed and latched, and the client with
    // the sends queued in it is ended. Later calls are refused at once, so nothing accumulates across timeouts.
    assert_eq!(ds.closed(), Some(SynthClose::WriteStalled));
    let timeouts: Vec<_> = outcomes.iter().take(3).map(|(e, _)| e.clone()).collect();
    assert_eq!(timeouts, vec![SendError::Timeout { dispatched: true }; 3]);
    for (err, took) in &outcomes[3..] {
        assert_eq!(*err, SendError::Unavailable);
        assert!(*took < Duration::from_millis(100), "{took:?}");
    }
    assert_eq!(ds.counters().tools_call.load(Ordering::Relaxed), 3);
    assert_eq!((ds.synth_starts(), opened.load(Ordering::Relaxed)), (1, 1));
}

fn reply_call(result: Value) -> Downstream {
    Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", move |m| match m["method"].as_str() {
                Some("tools/list") => vec![tools_reply(m)],
                _ => vec![reply(m, result.clone())],
            }),
        ),
    )
}

#[tokio::test]
async fn undecodable_complete_reply_is_received() {
    let ds = reply_call(json!(5));
    let scope = ds.begin(Instant::now() + Duration::from_secs(2));
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("UnsupportedFeature", "response_received"),
        "{err:?}"
    );
    let raw = reply(&json!({"id": 1}), json!(5)).len();
    assert_eq!(
        scope.reply(),
        Some(Reply {
            error: false,
            bytes: raw
        })
    );
}

#[tokio::test]
async fn task_reply_is_received_and_not_complete() {
    use rmcp::model::{CreateTaskResult, Task, TaskStatus};
    let task = Task::new(
        "t",
        TaskStatus::Working,
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00Z",
    );
    let ds = reply_call(serde_json::to_value(CreateTaskResult::new(task)).unwrap());
    let scope = ds.begin(Instant::now() + Duration::from_secs(2));
    let r = scope.call_tool(&tool("echo"), params("echo")).await;
    // The variant reaches the caller unchanged; presenting it as UnsupportedFeature is result handling.
    assert!(matches!(r, Ok(CallToolResponse::Task(_))), "{r:?}");
    assert!(matches!(scope.reply(), Some(Reply { error: false, .. })));
}

#[tokio::test]
async fn reply_evidence_is_per_send() {
    let ds = reply_call(json!({"content": []}));
    let scope = ds.begin(soon());
    scope.list_tools(&server(), None).await.unwrap();
    assert!(scope.reply().is_some());
    // A send that times out with no reply leaves no evidence from the previous one.
    let slow = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        pipes_launch(
            Arc::default(),
            scripted("2025-11-25", |m| match m["method"].as_str() {
                Some("tools/list") => vec![tools_reply(m)],
                _ => vec![],
            }),
        ),
    );
    let scope = slow.begin(Instant::now() + Duration::from_millis(800));
    scope.list_tools(&server(), None).await.unwrap();
    let err = scope
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code(), err.call_state()),
        ("Timeout", "outcome_unknown")
    );
    assert_eq!(scope.reply(), None);
}

// ------------------------------------------------------------ real synth process

/// target/gateway/test-roots/<case>/, a plain directory holding a copy of the built synth executable, and `synth`
/// registered by the copy's absolute path with `allow`.
fn test_root(case: &str, allow: &[&str]) -> (PathBuf, codemode_gateway::broker::Registration) {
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
    std::fs::create_dir_all(&root).unwrap();
    std::fs::copy(&built, root.join(SYNTH_EXE)).unwrap();
    let command = root.join(SYNTH_EXE).to_str().unwrap().to_owned();
    let registration =
        common::registered(serde_json::json!({"synth": common::stdio(&command, Some(allow))}));
    (root, registration)
}

#[tokio::test]
async fn a_child_outside_the_job_is_killed_and_never_used() {
    let (dir, registration) = test_root("downstream-uncontained", &["echo"]);
    let ds = Downstream::new(
        registration,
        PRINCIPAL,
        Arc::new(UncontainedJob),
        Launch::Registry(Environment::read(None)),
    );
    assert!(ds.job_in_place());
    let err = ds
        .begin(soon())
        .call_tool(&tool("echo"), params("echo"))
        .await
        .unwrap_err();
    assert_eq!(err, SendError::Unavailable);
    assert_eq!(
        (err.code(), err.call_state()),
        ("ServerUnavailable", "not_dispatched")
    );
    assert_eq!(ds.synth_starts(), 1);
    assert_eq!(ds.closed(), Some(SynthClose::Exited));
    let c = ds.counters();
    let sent = || {
        [&c.tools_list, &c.tools_call, &c.cancelled, &c.other].map(|a| a.load(Ordering::Relaxed))
    };
    assert_eq!(sent(), [0; 4]);
    // A failed start may start again for a later request, at most three starts per process (S7); every child is
    // refused before it runs, and nothing is ever sent.
    for starts in [2, 3, 3] {
        assert_eq!(
            ds.begin(soon())
                .list_tools(&server(), None)
                .await
                .unwrap_err(),
            SendError::Unavailable
        );
        assert_eq!(ds.synth_starts(), starts);
    }
    assert_eq!(sent(), [0; 4]);
    ds.shutdown().await;
    timeout(Duration::from_secs(2), async {
        while std::fs::remove_file(dir.join(SYNTH_EXE)).is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("synth exited");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn real_synth_starts_once_and_shutdown_ends_it() {
    let (dir, registration) = test_root("downstream-real-synth", &["echo"]);
    let ds = Downstream::new(
        registration,
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        Launch::Registry(Environment::read(None)),
    );
    let scope = ds.begin(soon());
    let list = scope.list_tools(&server(), None).await.unwrap();
    assert_eq!(list.tools.len(), 16);
    assert_eq!(ds.negotiated(), Some(ProtocolVersion::V_2026_07_28));
    let mut p = params("echo");
    p.arguments = Some(serde_json::from_value(json!({"a": 1})).unwrap());
    let CallToolResponse::Complete(done) = scope.call_tool(&tool("echo"), p).await.unwrap() else {
        panic!("echo completes");
    };
    assert_eq!(done.structured_content, Some(json!({"a": 1})));
    drop(scope);
    let start = Instant::now();
    ds.shutdown().await;
    assert!(start.elapsed() < Duration::from_millis(1_500));
    assert_eq!(
        ds.begin(soon())
            .list_tools(&server(), None)
            .await
            .unwrap_err(),
        SendError::Unavailable
    );
    assert_eq!(ds.synth_starts(), 1);
    // Windows keeps a running image locked, so removal proves the process is gone.
    timeout(Duration::from_secs(2), async {
        while std::fs::remove_file(dir.join(SYNTH_EXE)).is_err() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("synth exited");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The built Gateway with its own copy of synth in a private root, registered by its absolute path and by its bare name
/// over the absolute `PATH` entries the Gateway is given (S5, S13): in mode H it lists and calls `synth__echo`, and
/// ends with its child at the end of input.
#[test]
fn the_built_gateway_starts_synth_by_absolute_path_and_by_bare_name() {
    let install = Install::new("downstream-registered-synth");
    let bin = PathBuf::from(install.synth()).parent().unwrap().to_owned();
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let path = std::env::join_paths([bin, system]).unwrap();
    for command in [install.synth(), "codemode-synth-server".to_owned()] {
        let settings = serde_json::json!({"version": 3, "mode": "H",
            "servers": {"synth": common::stdio(&command, Some(&["echo"]))}});
        install.write_settings(settings.to_string());
        let mut child = ChildOwner(
            install
                .command(&["serve"])
                .env_remove(HINT_VAR)
                .env("PATH", &path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut stdin = child.stdin.take().unwrap();
        let (tx, lines) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in StdBufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        let mut send = |v: Value| {
            writeln!(stdin, "{v}").unwrap();
            stdin.flush().unwrap();
        };
        let recv = || -> Value {
            let line = lines
                .recv_timeout(Duration::from_secs(10))
                .expect("a response in time");
            serde_json::from_str(&line).unwrap()
        };
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "claude-code", "version": "2.0.0"}}}),
        );
        let init = recv();
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25", "{init}");
        send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let list = recv();
        assert_eq!(
            list["result"]["tools"][0]["name"], "synth__echo",
            "{command}: {list}"
        );
        assert_eq!(list["result"]["tools"].as_array().map(Vec::len), Some(1));
        send(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"a": 1}}}));
        let echo = recv();
        assert_eq!(
            echo["result"]["structuredContent"],
            json!({"a": 1}),
            "{echo}"
        );
        drop(stdin);
        let status = child
            .wait_until(std::time::Instant::now() + Duration::from_secs(5))
            .expect("the Gateway exits at the end of input");
        assert_eq!(status.code(), Some(0));
    }
}

// ------------------------------------------- several open requests per link (long-parallel-runs S3, S4 (b), (e))

/// A scripted peer the test drives by hand: the handshake is answered here, every later message of every server
/// arrives on `seen`, and `reply` writes a line back (an empty line ends that server's peer).
struct Manual {
    seen: mpsc::UnboundedReceiver<(String, Value)>,
    out: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
}

impl Manual {
    async fn next(&mut self) -> Value {
        self.seen.recv().await.expect("a message").1
    }

    /// The next two messages, keyed by the `who` argument of each call.
    async fn pair(&mut self) -> [Value; 2] {
        let mut two = [self.next().await, self.next().await];
        two.sort_by_key(|m| who(m).to_owned());
        two
    }

    fn send(&self, line: String) {
        self.out.lock().unwrap()["synth"].send(line).unwrap();
    }

    /// Answers call `m` with its own `who`.
    fn answer(&self, m: &Value) {
        self.send(reply(
            m,
            json!({"content": [{"type": "text", "text": who(m)}]}),
        ));
    }

    /// No message arrives for a second: nothing else was sent.
    async fn quiet(&mut self) {
        assert!(
            timeout(Duration::from_secs(1), self.seen.recv())
                .await
                .is_err(),
            "nothing more was sent"
        );
    }
}

fn who(m: &Value) -> &str {
    m["params"]["arguments"]["who"].as_str().unwrap_or_default()
}

fn manual_launch() -> (Launch, Manual) {
    let (seen_tx, seen) = mpsc::unbounded_channel();
    let out: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>> = Arc::default();
    let writers = out.clone();
    let launch = Launch::Pipes(Box::new(move |server: &str| {
        let (ours, theirs) = duplex(4 * 1024 * 1024);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        writers
            .lock()
            .unwrap()
            .insert(server.to_owned(), tx.clone());
        let seen = seen_tx.clone();
        let server = server.to_owned();
        tokio::spawn(async move {
            let (r, mut w) = split(theirs);
            let writer = tokio::spawn(async move {
                while let Some(line) = rx.recv().await {
                    if line.is_empty() || w.write_all(format!("{line}\n").as_bytes()).await.is_err()
                    {
                        let _ = w.shutdown().await;
                        return;
                    }
                }
            });
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let id = m["id"].clone();
                match m["method"].as_str() {
                    Some("server/discover") => tx.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}).to_string()).unwrap(),
                    Some("initialize") => tx.send(json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "manual", "version": "1"}}}).to_string()).unwrap(),
                    Some("notifications/initialized") => {}
                    _ => {
                        let _ = seen.send((server.clone(), m));
                    }
                }
                if writer.is_finished() {
                    break;
                }
            }
        });
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }));
    (launch, Manual { seen, out })
}

/// The `synth` link over a hand-driven peer, with the entry's `parallel` setting.
fn manual(parallel: bool) -> (Downstream, Manual) {
    let mut entry = common::stdio("synth", Some(&["echo"]));
    entry["parallel"] = json!(parallel);
    let (launch, peer) = manual_launch();
    let ds = Downstream::new(
        common::registered(json!({ "synth": entry })),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        launch,
    );
    (ds, peer)
}

fn call_as(who: &str) -> CallToolRequestParams {
    let mut p = params("echo");
    p.arguments = json!({ "who": who }).as_object().cloned();
    p
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// Starts `work` `ms` later, so that two callers reach the link in a fixed order.
async fn after<T>(ms: u64, work: impl std::future::Future<Output = T>) -> T {
    sleep(Duration::from_millis(ms)).await;
    work.await
}

fn text(out: Result<CallToolResponse, SendError>) -> String {
    match out {
        Ok(CallToolResponse::Complete(result)) => serde_json::to_value(result).unwrap()["content"]
            [0]["text"]
            .as_str()
            .unwrap()
            .to_owned(),
        other => panic!("not a complete result: {other:?}"),
    }
}

fn outcome(out: Result<CallToolResponse, SendError>) -> (&'static str, &'static str) {
    let err = out.expect_err("a failed call");
    (err.code(), err.call_state())
}

/// Each reply reaches the request that owns its wire id, whichever request joined last and in whatever order.
#[tokio::test(start_paused = true)]
async fn crossed_replies_reach_their_own_requests() {
    let (ds, mut peer) = manual(true);
    let (a, b) = (ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let driver = async {
        let [first, second] = peer.pair().await;
        peer.answer(&second);
        peer.answer(&first);
    };
    let (one, two, ()) = tokio::join!(
        a.call_tool(&target, call_as("a")),
        b.call_tool(&target, call_as("b")),
        driver
    );
    assert_eq!((text(one).as_str(), text(two).as_str()), ("a", "b"));
    assert_eq!(ds.late(), 0);
}

/// Two calls of one request are open at once, each with its own decision and receipt: a link that then closes gives
/// each call its own outcome.
#[tokio::test(start_paused = true)]
async fn two_calls_of_one_request_keep_their_own_receipts_when_the_link_closes() {
    let (ds, mut peer) = manual(true);
    let scope = ds.begin(far());
    let target = tool("echo");
    let first_receipt = scope.relay();
    let first = scope.call_tool(&target, call_as("1"));
    let second_receipt = scope.relay();
    let second = scope.call_tool(&target, call_as("2"));
    let driver = async {
        let [_, two] = peer.pair().await;
        peer.answer(&two);
        peer.send(String::new());
    };
    let (first, second, ()) = tokio::join!(first, second, driver);
    assert_eq!(outcome(first), ("ServerUnavailable", "outcome_unknown"));
    assert_eq!(text(second), "2");
    assert_eq!(first_receipt.state(), "outcome_unknown");
    assert_eq!(second_receipt.state(), "response_received");
    assert_eq!(ds.counters().tools_call.load(Ordering::Relaxed), 2);
}

/// A reply to an id nobody holds, and a second reply to an answered one, reach nobody and keep the link.
#[tokio::test(start_paused = true)]
async fn an_unknown_or_repeated_reply_reaches_nobody() {
    let (ds, mut peer) = manual(true);
    let (a, b) = (ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let driver = async {
        let [first, second] = peer.pair().await;
        peer.send(json!({"jsonrpc": "2.0", "id": 999, "result": {"content": []}}).to_string());
        peer.answer(&first);
        peer.answer(&first);
        peer.answer(&second);
    };
    let (one, two, ()) = tokio::join!(
        a.call_tool(&target, call_as("a")),
        b.call_tool(&target, call_as("b")),
        driver
    );
    assert_eq!((text(one).as_str(), text(two).as_str()), ("a", "b"));
    assert_eq!((ds.late(), ds.closed()), (2, None));
}

/// A slow call holds no other call of the server, and cancelling it sends one cancellation for it alone.
#[tokio::test(start_paused = true)]
async fn cancelling_one_call_leaves_the_others() {
    let (ds, mut peer) = manual(true);
    let scope = ds.begin(far());
    let target = tool("echo");
    let mut slow = Box::pin(scope.call_tool(&target, call_as("1")));
    let mut fast = std::pin::pin!(scope.call_tool(&target, call_as("2")));
    let [one, two] = tokio::select! {
        _ = &mut slow => panic!("unanswered"),
        _ = &mut fast => panic!("unanswered"),
        two = peer.pair() => two,
    };
    drop(slow);
    let driver = async {
        let cancel = peer.next().await;
        assert_eq!(cancel["method"], "notifications/cancelled");
        assert_eq!(cancel["params"]["requestId"], one["id"]);
        peer.answer(&one);
        peer.answer(&two);
        peer.quiet().await;
    };
    let (out, ()) = tokio::join!(fast, driver);
    assert_eq!(text(out), "2");
    assert_eq!((ds.late(), ds.closed()), (1, None));
}

/// A `tools/list_changed` is charged to every request with a call open on the link, and ends all of their calls;
/// a request with none open is not touched.
#[tokio::test(start_paused = true)]
async fn a_notification_reaches_every_request_with_a_call_open() {
    let (ds, mut peer) = manual(true);
    let (a, b, idle) = (ds.begin(far()), ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let (out, ()) = tokio::join!(idle.call_tool(&target, call_as("idle")), async {
        let m = peer.next().await;
        peer.answer(&m);
    });
    assert_eq!(text(out), "idle");
    let before = idle.received();
    let started = Instant::now();
    let driver = async {
        for _ in 0..3 {
            peer.next().await;
        }
        peer.send(
            json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}).to_string(),
        );
    };
    let (one, two, three, ()) = tokio::join!(
        a.call_tool(&target, call_as("1")),
        a.call_tool(&target, call_as("2")),
        b.call_tool(&target, call_as("3")),
        driver
    );
    for out in [one, two, three] {
        assert_eq!(outcome(out), ("MetadataChanged", "outcome_unknown"));
    }
    assert!(started.elapsed() < Duration::from_secs(5), "no call waited");
    assert!(a.received() > 0 && b.received() > 0);
    assert_eq!(idle.received(), before);
}

/// `"parallel": false`: one request in flight on the link, first come first served across requests.
#[tokio::test(start_paused = true)]
async fn parallel_false_sends_one_at_a_time_in_arrival_order() {
    let (ds, mut peer) = manual(false);
    let (a, b, c) = (ds.begin(far()), ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let synth = server();
    let driver = async {
        for expected in ["a", "b"] {
            let m = peer.next().await;
            assert_eq!(who(&m), expected);
            peer.quiet().await;
            peer.answer(&m);
        }
        let list = peer.next().await;
        assert_eq!(list["method"], "tools/list");
        peer.quiet().await;
        peer.send(tools_reply(&list));
    };
    let (one, two, three, ()) = tokio::join!(
        a.call_tool(&target, call_as("a")),
        after(1, b.call_tool(&target, call_as("b"))),
        after(2, c.list_tools(&synth, None)),
        driver
    );
    assert_eq!((text(one).as_str(), text(two).as_str()), ("a", "b"));
    assert_eq!(three.unwrap().tools.len(), 1);
}

/// long-parallel-runs S3: a refused reply ends its operation, so the turn of a `"parallel": false` link is free.
#[tokio::test(start_paused = true)]
async fn a_refused_reply_frees_the_turn_of_a_one_at_a_time_server() {
    let (ds, mut peer) = manual(false);
    let (a, b) = (ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let driver = async {
        let first = peer.next().await;
        peer.quiet().await;
        let text = "a".repeat(2 * 1024 * 1024);
        peer.send(reply(
            &first,
            json!({"content": [{"type": "text", "text": text}]}),
        ));
        assert_eq!(peer.next().await["method"], "notifications/cancelled");
        let second = peer.next().await;
        peer.answer(&second);
    };
    let (one, two, ()) = tokio::join!(
        a.call_tool(&target, call_as("a")),
        after(1, b.call_tool(&target, call_as("b"))),
        driver
    );
    assert_eq!(outcome(one), ("ResourceLimitExceeded", "outcome_unknown"));
    assert_eq!(text(two), "b");
}

/// long-parallel-runs S4: a collection step ignores runs, so it may meet a `"parallel": false` server held by a long
/// call. It does not wait for the turn, sends nothing and leaves the entry busy, not failed; a later sweep lists it.
#[tokio::test(start_paused = true)]
async fn a_collection_step_does_not_wait_for_a_busy_one_at_a_time_server() {
    let (ds, mut peer) = manual(false);
    let a = ds.begin(far());
    let target = tool("echo");
    let driver = async {
        let held = peer.next().await;
        assert_eq!(who(&held), "a");
        let start = Instant::now();
        ds.sweep().await;
        assert_eq!(start.elapsed(), Duration::ZERO, "no wait for the turn");
        assert!(matches!(ds.view("synth"), View::Failed("Busy")));
        peer.quiet().await;
        peer.answer(&held);
    };
    let (one, ()) = tokio::join!(a.call_tool(&target, call_as("a")), driver);
    assert_eq!(text(one), "a");
    let listed = async {
        let list = peer.next().await;
        assert_eq!(list["method"], "tools/list");
        peer.send(tools_reply(&list));
    };
    tokio::join!(ds.sweep(), listed);
    assert!(matches!(ds.view("synth"), View::Ready(..)));
}

/// A queued call whose owner stops, by its deadline or an abandonment, was never sent; the queue behind it goes on.
#[tokio::test(start_paused = true)]
async fn a_queued_call_whose_owner_stops_is_not_dispatched() {
    let (ds, mut peer) = manual(false);
    let (a, late, cancelled) = (
        ds.begin(far()),
        ds.begin(Instant::now() + Duration::from_secs(2)),
        ds.begin(far()),
    );
    let d = ds.begin(far());
    let target = tool("echo");
    let driver = async {
        let first = peer.next().await;
        sleep(Duration::from_secs(3)).await;
        assert_eq!(cancelled.abandon(), "not_dispatched");
        sleep(Duration::from_secs(1)).await;
        peer.answer(&first);
        let next = peer.next().await;
        assert_eq!(who(&next), "d");
        peer.answer(&next);
        peer.quiet().await;
    };
    let (one, two, three, four, ()) = tokio::join!(
        a.call_tool(&target, call_as("a")),
        after(1, late.call_tool(&target, call_as("late"))),
        after(2, cancelled.call_tool(&target, call_as("cancelled"))),
        after(3, d.call_tool(&target, call_as("d"))),
        driver
    );
    assert_eq!(text(one), "a");
    assert_eq!(two.unwrap_err(), SendError::Timeout { dispatched: false });
    assert_eq!(outcome(three).1, "not_dispatched");
    assert_eq!(text(four), "d");
    assert_eq!(ds.counters().tools_call.load(Ordering::Relaxed), 2);
}

/// A link that closes ends the open call as `outcome_unknown` and the queued one as `not_dispatched`, with no
/// restart for the queued one.
#[tokio::test(start_paused = true)]
async fn a_closed_link_does_not_restart_for_a_queued_call() {
    let (ds, mut peer) = manual(false);
    let (a, b) = (ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let driver = async {
        peer.next().await;
        sleep(Duration::from_millis(10)).await;
        peer.send(String::new());
    };
    let (one, two, ()) = tokio::join!(
        a.call_tool(&target, call_as("a")),
        after(1, b.call_tool(&target, call_as("b"))),
        driver
    );
    assert_eq!(outcome(one), ("ServerUnavailable", "outcome_unknown"));
    assert_eq!(outcome(two), ("ServerUnavailable", "not_dispatched"));
    assert_eq!(ds.synth_starts(), 1);
}

/// A line not fully handed over 5 s after its first poll closes the link: every open call on it ends then, not at its
/// own deadline.
#[tokio::test(start_paused = true)]
async fn a_stalled_line_closes_the_link_after_five_seconds() {
    let ds = Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        stalled_launch(16 * 1024, Arc::default()),
    );
    let (a, b) = (ds.begin(far()), ds.begin(far()));
    let target = tool("echo");
    let mut big = params("echo");
    big.arguments = json!({"pad": "p".repeat(64 * 1024)}).as_object().cloned();
    let started = Instant::now();
    let (one, two) = tokio::join!(
        a.call_tool(&target, big),
        after(1_000, b.call_tool(&target, call_as("b")))
    );
    assert_eq!(ds.closed(), Some(SynthClose::WriteStalled));
    assert_eq!(outcome(one).1, "outcome_unknown");
    assert_eq!(outcome(two).1, "not_dispatched");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(5) && took < Duration::from_secs(11),
        "{took:?}"
    );
}

/// Eight links plus one server, each server answering every call.
fn nine_servers() -> (Downstream, Vec<String>) {
    let ids: Vec<String> = (1..=9).map(|n| format!("s{n}")).collect();
    let servers: Vec<(&str, &[&str])> = ids.iter().map(|id| (id.as_str(), &["echo"][..])).collect();
    let ds = Downstream::new(
        common::registration_of(&servers),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        common::scripted(|m| match who(m) {
            "hold" => vec![],
            _ => vec![ok_call(m)],
        }),
    );
    (ds, ids)
}

async fn call_on(scope: &RequestScope<'_>, id: &str) -> Result<CallToolResponse, SendError> {
    // A later use gets a later time.
    sleep(Duration::from_millis(1)).await;
    scope
        .call_tool(&Target::Tool(id.into(), "echo".into()), call_as("x"))
        .await
}

/// A link that another live request has used is not an eviction candidate, even for a request that used it too.
#[tokio::test(start_paused = true)]
async fn a_link_another_live_request_used_is_not_evicted() {
    let (ds, ids) = nine_servers();
    let (a, b) = (ds.begin(far()), ds.begin(far()));
    call_on(&a, &ids[0]).await.unwrap();
    for id in &ids {
        call_on(&b, id).await.unwrap();
    }
    assert_eq!((ds.synth_starts(), ds.live()), (9, 8));
    // The least recently used link is the first one, which the other request used: the second made room.
    call_on(&a, &ids[0]).await.unwrap();
    assert_eq!(ds.synth_starts(), 9, "the shared link stayed open");
    call_on(&b, &ids[1]).await.unwrap();
    assert_eq!(ds.synth_starts(), 10, "the second link had been stopped");
}

/// The link cap counts a link with calls of two owners once, and no link with an open call is stopped.
#[tokio::test(start_paused = true)]
async fn links_with_open_calls_of_two_requests_hold_their_places() {
    let (ds, ids) = nine_servers();
    let (a, b, c) = (ds.begin(far()), ds.begin(far()), ds.begin(far()));
    let targets: Vec<Target> = ids[..8]
        .iter()
        .map(|id| Target::Tool(id.clone(), "echo".into()))
        .collect();
    let mut held = Vec::new();
    for (at, target) in targets.iter().enumerate() {
        if at < 4 {
            held.push(Box::pin(a.call_tool(target, call_as("hold"))));
        }
        held.push(Box::pin(b.call_tool(target, call_as("hold"))));
    }
    let holding = std::future::poll_fn(|cx| {
        for call in &mut held {
            assert!(std::future::Future::poll(call.as_mut(), cx).is_pending());
        }
        std::task::Poll::<()>::Pending
    });
    tokio::select! {
        () = holding => unreachable!(),
        out = async {
            sleep(Duration::from_secs(1)).await;
            assert_eq!(ds.live(), 8);
            call_on(&c, &ids[8]).await
        } => assert_eq!(out.unwrap_err(), SendError::Busy),
    }
    assert_eq!(ds.live(), 8);
}

/// The wire ids stay in order: the SDK takes a request's id before it queues the line, and a discovery fetch spends
/// cooperative budget before that, so without care another task's later id could be queued first.
#[tokio::test]
async fn concurrent_requests_reach_the_wire_in_id_order() {
    let ds = Arc::new(Downstream::new(
        registration(&["echo"]),
        PRINCIPAL,
        Arc::new(FakeJob(Ok(()))),
        common::scripted(|m| match m["method"].as_str() {
            Some("tools/list") => vec![tools_reply(m)],
            _ => vec![ok_call(m)],
        }),
    ));
    ds.begin(far())
        .call_tool(&tool("echo"), call_as("warm"))
        .await
        .unwrap();
    for spent in 0..=130 {
        let lists = ds.clone();
        let first = tokio::spawn(async move {
            // Uses up part of the task's cooperative budget, so that the SDK's channel send has to yield.
            for _ in 0..spent {
                tokio::task::consume_budget().await;
            }
            let scope = lists.begin(far());
            scope.list_tools(&server(), None).await.map(|_| ())
        });
        let calls = ds.clone();
        let second = tokio::spawn(async move {
            let scope = calls.begin(far());
            let target = tool("echo");
            scope.call_tool(&target, call_as("x")).await.map(|_| ())
        });
        assert_eq!(first.await.unwrap(), Ok(()), "{spent}");
        assert_eq!(second.await.unwrap(), Ok(()), "{spent}");
        // The mirror case: the calling task has spent its budget, and another task's list takes a later id.
        let calls = ds.clone();
        let first = tokio::spawn(async move {
            for _ in 0..spent {
                tokio::task::consume_budget().await;
            }
            let scope = calls.begin(far());
            let target = tool("echo");
            scope.call_tool(&target, call_as("x")).await.map(|_| ())
        });
        let lists = ds.clone();
        let second = tokio::spawn(async move {
            let scope = lists.begin(far());
            scope.list_tools(&server(), None).await.map(|_| ())
        });
        assert_eq!(first.await.unwrap(), Ok(()), "call {spent}");
        assert_eq!(second.await.unwrap(), Ok(()), "call {spent}");
    }
}

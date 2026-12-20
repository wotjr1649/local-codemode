//! R6 downstream connection: Job gate, authorization before any start or send, send counters, revision checks,
//! the disabled SDK list cache, the closed latch and restarts, request limits and late replies. Peers are test-local
//! rmcp servers or scripted JSON-RPC peers over in-memory pipes; the built synth executable is registered by its
//! absolute path, and by its bare name over `PATH` in the built Gateway (p4-server-registry S5, S13).

use std::borrow::Cow;
use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use codemode_gateway::broker::{Principal, Target};
use codemode_gateway::downstream::{Downstream, Environment, Launch, Pipes, SYNTH_EXE, SendError};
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

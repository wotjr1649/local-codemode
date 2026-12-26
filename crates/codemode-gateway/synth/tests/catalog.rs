//! In-process tests of the R6 catalog over tokio::io::duplex, with an rmcp client fixed to each revision.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use codemode_synth_server::{LIST_TTL_MS, Options, Synth, parse_args, serve, tools};
use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt, RoleClient, ServerHandler, ServiceError,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
        Implementation, ProtocolVersion,
    },
    service::{NotificationContext, RunningService},
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const STEP: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq)]
enum Rev {
    Legacy,
    Modern,
}

#[derive(Clone, Default)]
struct Client {
    logs: Arc<Mutex<Vec<Value>>>,
    list_changed: Arc<AtomicUsize>,
}

impl Client {
    fn log_count(&self) -> usize {
        self.logs.lock().unwrap().len()
    }

    fn log_bytes(&self) -> usize {
        let logs = self.logs.lock().unwrap();
        logs.iter().map(|v| v.as_str().map_or(0, str::len)).sum()
    }
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_tasks().build(),
            Implementation::new("synth-test", "0.0.0"),
        )
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    #[expect(deprecated, reason = "synth's log notifications are under test")]
    async fn on_logging_message(
        &self,
        params: rmcp::model::LoggingMessageNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.logs.lock().unwrap().push(params.data);
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.list_changed.fetch_add(1, Ordering::SeqCst);
    }
}

type Session = RunningService<RoleClient, Client>;

fn lifecycle(rev: Rev) -> ClientLifecycleMode {
    match rev {
        Rev::Legacy => ClientLifecycleMode::Initialize,
        Rev::Modern => ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    }
}

fn legacy(legacy_only: bool) -> Options {
    Options {
        legacy_only,
        ..Options::default()
    }
}

/// Starts synth through the binary's own entry point on one end of a duplex pipe.
fn start_server(options: Options) -> tokio::io::DuplexStream {
    let (server_io, client_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let (read, write) = tokio::io::split(server_io);
        if let Ok(server) = serve(options, read, write).await {
            let _ = server.waiting().await;
        }
    });
    client_io
}

async fn try_connect(
    legacy_only: bool,
    lifecycle: ClientLifecycleMode,
) -> (Result<Session, String>, Client) {
    let client_io = start_server(legacy(legacy_only));
    let handler = Client::default();
    let start = handler
        .clone()
        .serve_with_lifecycle(client_io, lifecycle)
        .await;
    (start.map_err(|e| e.to_string()), handler)
}

async fn connect(legacy_only: bool, rev: Rev) -> (Session, Client) {
    let (session, handler) = tokio::time::timeout(STEP, try_connect(legacy_only, lifecycle(rev)))
        .await
        .expect("connect within the step limit");
    let session = session.expect("client starts");
    let expected = match rev {
        Rev::Legacy => ProtocolVersion::V_2025_11_25,
        Rev::Modern => ProtocolVersion::V_2026_07_28,
    };
    assert_eq!(session.peer_info().unwrap().protocol_version, expected);
    (session, handler)
}

async fn call(
    session: &Session,
    name: &str,
    args: Value,
) -> Result<CallToolResponse, ServiceError> {
    let Value::Object(args) = args else {
        panic!("arguments must be an object")
    };
    let params = CallToolRequestParams::new(name.to_owned()).with_arguments(args);
    tokio::time::timeout(STEP, session.call_tool_once(params))
        .await
        .expect("answer within the step limit")
}

async fn complete(session: &Session, name: &str, args: Value) -> CallToolResult {
    match call(session, name, args)
        .await
        .expect("tools/call succeeds")
    {
        CallToolResponse::Complete(result) => result,
        other => panic!("{name}: expected a complete result, got {other:?}"),
    }
}

fn texts(result: &CallToolResult) -> Vec<&str> {
    result
        .content
        .iter()
        .map(|b| b.as_text().unwrap().text.as_str())
        .collect()
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + STEP;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_echo(result: &CallToolResult, args: &Value) {
    assert_eq!(result.is_error, Some(false));
    assert_eq!(texts(result), [args.to_string()]);
    assert_eq!(result.structured_content.as_ref(), Some(args));
}

async fn check_catalog(rev: Rev) {
    let (session, client) = connect(false, rev).await;

    let list = tokio::time::timeout(STEP, session.list_tools(None))
        .await
        .unwrap()
        .unwrap();
    let names: Vec<_> = list.tools.iter().map(|t| t.name.as_ref()).collect();
    let ids: Vec<_> = tools::CATALOG.iter().map(|&(id, _)| id).collect();
    assert_eq!(names, ids);
    for tool in &list.tools {
        let read_only = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
        assert_eq!(
            read_only,
            (tool.name == "annotated").then_some(true),
            "{}",
            tool.name
        );
    }
    // 2025-11-25 defines no cache hint fields, so rmcp leaves them out there.
    let ttl = (rev == Rev::Modern).then_some(LIST_TTL_MS);
    assert_eq!(list.ttl_ms, ttl);

    let args = json!({"a": 1, "nested": {"b": [true, null]}});
    assert_echo(&complete(&session, "echo", args.clone()).await, &args);
    assert_echo(&complete(&session, "annotated", args.clone()).await, &args);
    assert_echo(&complete(&session, "echo", json!({})).await, &json!({}));

    let blocks = complete(&session, "blocks", json!({})).await;
    assert_eq!(
        serde_json::to_value(&blocks.content).unwrap(),
        tools::blocks_json()
    );
    assert_eq!(blocks.is_error, Some(false));

    let fail = complete(&session, "fail", json!({})).await;
    assert_eq!(fail.is_error, Some(true));
    assert_eq!(texts(&fail), [tools::FAIL_TEXT]);

    check_rpc_error(&session).await;

    let scalar = complete(&session, "scalar", json!({})).await;
    assert_eq!(texts(&scalar), [tools::SCALAR_VALUE.to_string()]);
    match rev {
        Rev::Modern => assert_eq!(scalar.structured_content, Some(json!(tools::SCALAR_VALUE))),
        // rmcp's server keeps 2025-11-25 results schema-valid: a non-object structuredContent is
        // dropped, and the text block already holds the value.
        Rev::Legacy => assert_eq!(scalar.structured_content, None),
    }

    let big = complete(&session, "big", json!({})).await;
    assert_eq!(
        texts(&big).iter().map(|t| t.len()).collect::<Vec<_>>(),
        [1024 * 1024 + 1]
    );
    let medium = complete(&session, "medium", json!({})).await;
    let medium = texts(&medium);
    assert_eq!(medium.len(), 1);
    assert_eq!(medium[0].len(), 200_000);
    assert!(medium[0].is_ascii());

    let notify_args = json!({"n": 1});
    assert_echo(
        &complete(&session, "notify", notify_args.clone()).await,
        &notify_args,
    );
    wait_until("tools/list_changed", || {
        client.list_changed.load(Ordering::SeqCst) == 1
    })
    .await;

    for bytes in [0, 200_000, tools::NOTIFY_DURING_MAX_BYTES] {
        let before = client.log_bytes();
        let args = json!({"bytes": bytes});
        assert_echo(
            &complete(&session, "notify-during", args.clone()).await,
            &args,
        );
        let want = before + bytes as usize;
        wait_until("notify-during logs", || client.log_bytes() == want).await;
    }

    let before = client.log_count();
    let args = json!({"count": 3});
    assert_echo(
        &complete(&session, "notify-after", args.clone()).await,
        &args,
    );
    assert_eq!(
        client.log_count(),
        before,
        "notify-after logs before its answer"
    );
    wait_until("notify-after logs", || client.log_count() == before + 3).await;

    let forge = complete(&session, "forge", json!({})).await;
    let origin = forge
        .meta
        .as_ref()
        .and_then(|m| m.get(tools::ORIGIN_META_KEY));
    assert_eq!(origin, Some(&json!("gateway")));

    check_reply_variants(&session, rev).await;
    check_argument_errors(&session).await;
    session.cancel().await.unwrap();
}

async fn check_reply_variants(session: &Session, rev: Rev) {
    let input = call(session, "input-required", json!({})).await.unwrap();
    let task = call(session, "task", json!({})).await.unwrap();
    match rev {
        Rev::Modern => {
            let CallToolResponse::InputRequired(input) = input else {
                panic!("input-required: expected an additional-input reply, got {input:?}")
            };
            assert_eq!(
                input.request_state.as_deref(),
                Some(tools::INPUT_REQUIRED_STATE)
            );
            let CallToolResponse::Task(task) = task else {
                panic!("task: expected a task reply, got {task:?}")
            };
            assert_eq!(task.task.task_id, tools::TASK_ID);
        }
        Rev::Legacy => {
            for response in [input, task] {
                let CallToolResponse::Complete(result) = response else {
                    panic!("expected a fixed tool error, got {response:?}")
                };
                assert_eq!(result.is_error, Some(true));
                assert_eq!(texts(&result), [tools::LEGACY_UNAVAILABLE_TEXT]);
            }
        }
    }
}

/// rpc-error with each code; the client sees the code as it was on the wire, under either revision.
async fn check_rpc_error(session: &Session) {
    // rmcp rewrites -32002 to -32602 for 2026-07-28 peers only in shape_result_for_protocol_version,
    // which a tools/call handler error skips (the `?` at rmcp handler/server.rs:306), so -32002
    // reaches the wire unchanged under both revisions.
    let cases = [
        (json!({}), tools::RPC_ERROR_CODE),
        (
            json!({"code": tools::RPC_ERROR_CODE}),
            tools::RPC_ERROR_CODE,
        ),
        (
            json!({"code": tools::RPC_ERROR_ALT_CODE}),
            tools::RPC_ERROR_ALT_CODE,
        ),
    ];
    for (args, wire_code) in cases {
        match call(session, "rpc-error", args.clone()).await {
            Err(ServiceError::McpError(error)) => {
                assert_eq!(error.code.0, wire_code, "rpc-error {args}");
                assert_eq!(error.message, tools::RPC_ERROR_MESSAGE);
                assert!(error.message.contains("SYNTH-CANARY-RPC"));
            }
            other => panic!("rpc-error {args}: expected a JSON-RPC error, got {other:?}"),
        }
    }
}

async fn check_argument_errors(session: &Session) {
    let max = tools::NOTIFY_DURING_MAX_BYTES;
    let cases = [
        ("fail", json!({"x": 1})),
        ("blocks", json!({"x": null})),
        ("task", json!({"x": 1})),
        ("notify-during", json!({})),
        ("notify-during", json!({"bytes": -1})),
        ("notify-during", json!({"bytes": "1"})),
        ("notify-during", json!({"bytes": 1.5})),
        ("notify-during", json!({"bytes": max + 1})),
        ("notify-during", json!({"bytes": 1, "x": 1})),
        ("notify-after", json!({"count": 0})),
        ("notify-after", json!({"count": 65})),
        ("notify-after", json!({"count": [1]})),
        ("rpc-error", json!({"x": 1})),
        ("rpc-error", json!({"code": -32001})),
        ("rpc-error", json!({"code": "-32002"})),
        ("rpc-error", json!({"code": null})),
        ("rpc-error", json!({"code": -32002, "x": 1})),
    ];
    for (name, args) in cases {
        let result = complete(session, name, args.clone()).await;
        assert_eq!(result.is_error, Some(true), "{name} {args}");
        assert_eq!(
            texts(&result),
            [tools::ARGUMENT_ERROR_TEXT],
            "{name} {args}"
        );
    }
    assert!(matches!(
        call(session, "no-such-tool", json!({})).await,
        Err(ServiceError::McpError(_))
    ));
}

#[tokio::test]
async fn catalog_under_2025_11_25() {
    check_catalog(Rev::Legacy).await;
}

#[tokio::test]
async fn catalog_under_2026_07_28() {
    check_catalog(Rev::Modern).await;
}

#[tokio::test]
async fn legacy_only_serves_2025_11_25_alone() {
    let (session, _client) = connect(true, Rev::Legacy).await;
    check_reply_variants(&session, Rev::Legacy).await;
    check_rpc_error(&session).await;
    let list = session.list_tools(None).await.unwrap();
    assert_eq!(list.tools.len(), tools::CATALOG.len());
    session.cancel().await.unwrap();

    let (refused, _client) = tokio::time::timeout(STEP, try_connect(true, lifecycle(Rev::Modern)))
        .await
        .expect("refusal within the step limit");
    assert!(
        refused.is_err(),
        "a 2026-07-28 client must not start against --legacy-only"
    );
}

#[tokio::test]
async fn legacy_only_auto_client_falls_back_to_2025_11_25() {
    let auto = ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::V_2025_11_25),
    };
    let (session, _client) = tokio::time::timeout(STEP, try_connect(true, auto))
        .await
        .expect("connect within the step limit");
    let session = session.expect("an Auto client starts against --legacy-only");
    assert_eq!(
        session.peer_info().unwrap().protocol_version,
        ProtocolVersion::V_2025_11_25
    );
    let args = json!({"auto": true});
    assert_echo(&complete(&session, "echo", args.clone()).await, &args);
    session.cancel().await.unwrap();
}

/// Sends raw lines and returns one parsed reply per line.
async fn raw_exchange(legacy_only: bool, lines: &[Value]) -> Vec<Value> {
    let (read, mut write) = tokio::io::split(start_server(legacy(legacy_only)));
    let mut read = BufReader::new(read).lines();
    let mut replies = Vec::new();
    for line in lines {
        write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let reply = tokio::time::timeout(STEP, read.next_line())
            .await
            .expect("a reply within the step limit")
            .unwrap()
            .expect("a reply line");
        replies.push(serde_json::from_str(&reply).unwrap());
    }
    replies
}

fn discover(id: u32, meta: bool) -> Value {
    let mut request = json!({"jsonrpc": "2.0", "id": id, "method": "server/discover"});
    if meta {
        request["params"] = json!({"_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {"name": "raw", "version": "0"},
        }});
    }
    request
}

#[tokio::test]
async fn legacy_only_answers_discover_with_method_not_found() {
    let replies = raw_exchange(true, &[discover(1, true), discover(2, false)]).await;
    for (reply, id) in replies.iter().zip([1, 2]) {
        assert_eq!(reply["id"], json!(id), "{reply}");
        assert_eq!(reply["error"]["code"], json!(-32601), "{reply}");
        assert!(reply.get("result").is_none(), "{reply}");
    }
}

#[tokio::test]
async fn without_legacy_only_discover_is_answered() {
    let replies = raw_exchange(false, &[discover(1, true)]).await;
    let versions = &replies[0]["result"]["supportedVersions"];
    assert_eq!(
        versions,
        &json!(["2025-11-25", "2026-07-28"]),
        "{}",
        replies[0]
    );
}

#[tokio::test]
async fn rpc_error_alt_code_on_the_raw_2026_07_28_wire() {
    let mut call = discover(1, true);
    call["method"] = json!("tools/call");
    call["params"]["name"] = json!("rpc-error");
    call["params"]["arguments"] = json!({"code": tools::RPC_ERROR_ALT_CODE});
    let replies = raw_exchange(false, &[call]).await;
    assert_eq!(
        replies[0]["error"]["code"],
        json!(tools::RPC_ERROR_ALT_CODE),
        "{}",
        replies[0]
    );
}

#[test]
fn supported_revisions_replace_the_sdk_default() {
    let both = [ProtocolVersion::V_2025_11_25, ProtocolVersion::V_2026_07_28];
    assert_eq!(
        ServerHandler::supported_protocol_versions(&Synth::new(false)).as_ref(),
        both
    );
    assert_eq!(
        ServerHandler::supported_protocol_versions(&Synth::new(true)).as_ref(),
        [ProtocolVersion::V_2025_11_25]
    );
}

#[test]
fn arguments() {
    assert_eq!(parse_args::<&str>(&[]), Some(Options::default()));
    assert_eq!(parse_args(&["--legacy-only"]), Some(legacy(true)));
    assert_eq!(parse_args(&["--legacy-only", "--legacy-only"]), None);
    let held_out = Options {
        held_out: true,
        ..Options::default()
    };
    assert_eq!(parse_args(&["--held-out"]), Some(held_out));
    assert_eq!(parse_args(&["--held-out", "--held-out"]), None);
    assert_eq!(parse_args(&["--other"]), None);
    assert_eq!(parse_args(&["--LEGACY-ONLY"]), None);

    let delayed = |legacy_only, ms| {
        Some(Options {
            legacy_only,
            delay: Duration::from_millis(ms),
            ..Options::default()
        })
    };
    assert_eq!(parse_args(&["--delay-ms", "0"]), delayed(false, 0));
    assert_eq!(parse_args(&["--delay-ms", "5000"]), delayed(false, 5000));
    assert_eq!(
        parse_args(&["--delay-ms", "1", "--legacy-only"]),
        delayed(true, 1)
    );
    assert_eq!(
        parse_args(&["--legacy-only", "--delay-ms", "1"]),
        delayed(true, 1)
    );
    for bad in [
        &["--delay-ms"][..],
        &["--delay-ms", "5001"],
        &["--delay-ms", "-1"],
        &["--delay-ms", "1.5"],
        &["--delay-ms", "--legacy-only"],
        &["--delay-ms=1"],
        &["--delay-ms", "1", "--delay-ms", "1"],
    ] {
        assert_eq!(parse_args(bad), None, "{bad:?}");
    }

    let shifted = |shift| {
        Some(Options {
            shift,
            ..Options::default()
        })
    };
    assert_eq!(parse_args(&["--shift", "0"]), shifted(0));
    assert_eq!(parse_args(&["--shift", "7"]), shifted(7));
    for bad in [
        &["--shift"][..],
        &["--shift", "8"],
        &["--shift", "-1"],
        &["--shift", "1", "--shift", "1"],
    ] {
        assert_eq!(parse_args(bad), None, "{bad:?}");
    }
}

#[tokio::test]
async fn delayed_calls_each_wait_and_overlap() {
    const DELAY: Duration = Duration::from_millis(500);
    let client_io = start_server(Options {
        delay: DELAY,
        ..Options::default()
    });
    let session = tokio::time::timeout(
        STEP,
        Client::default().serve_with_lifecycle(client_io, lifecycle(Rev::Modern)),
    )
    .await
    .expect("connect within the step limit")
    .expect("client starts");

    let start = Instant::now();
    complete(&session, "echo", json!({})).await;
    assert!(start.elapsed() >= DELAY);

    let start = Instant::now();
    tokio::join!(
        complete(&session, "echo", json!({})),
        complete(&session, "echo", json!({})),
        complete(&session, "echo", json!({})),
        complete(&session, "echo", json!({})),
    );
    let elapsed = start.elapsed();
    assert!(elapsed >= DELAY && elapsed < DELAY * 4, "{elapsed:?}");
    session.cancel().await.unwrap();
}

#[tokio::test]
async fn slow_answers_after_seven_seconds() {
    let (session, _client) = connect(false, Rev::Modern).await;
    let start = Instant::now();
    let result = complete(&session, "slow", json!({})).await;
    assert!(start.elapsed() >= tools::SLOW_DELAY);
    assert_eq!(result.is_error, Some(false));
    session.cancel().await.unwrap();
}

/// A raw 2026-07-28 `slow` call.
fn slow(id: u32, arguments: Value) -> Value {
    let mut call = discover(id, true);
    call["method"] = json!("tools/call");
    call["params"]["name"] = json!("slow");
    call["params"]["arguments"] = arguments;
    call
}

/// long-parallel-runs S11: `meet` n holds calls until n of them wait and then answers them newest first, so that a
/// client's calls overlap and their replies cross. The order is read on the wire.
#[tokio::test]
async fn slow_meet_waits_for_all_and_answers_newest_first() {
    let (read, mut write) = tokio::io::split(start_server(Options::default()));
    let mut read = BufReader::new(read).lines();
    for id in 1..=64 {
        if id == 64 {
            let early = tokio::time::timeout(Duration::from_millis(200), read.next_line()).await;
            assert!(early.is_err(), "answered before all 64 wait: {early:?}");
        }
        let line = format!("{}\n", slow(id, json!({"meet": 64, "ms": 3_600_000})));
        write.write_all(line.as_bytes()).await.unwrap();
    }
    for id in (1..=64).rev() {
        let line = tokio::time::timeout(STEP, read.next_line())
            .await
            .expect("a reply within the step limit")
            .unwrap()
            .expect("a reply line");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], json!(id), "{reply}");
        assert_eq!(
            reply["result"]["content"][0]["text"], "slow done",
            "{reply}"
        );
    }
}

#[tokio::test]
async fn a_cancelled_meet_call_leaves_the_count_at_once() {
    let (read, mut write) = tokio::io::split(start_server(Options::default()));
    let mut read = BufReader::new(read).lines();
    let cancel =
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}});
    for line in [
        slow(1, json!({"meet": 2, "ms": 60_000})),
        cancel,
        slow(2, json!({"meet": 2, "ms": 200})),
    ] {
        write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
    // The cancelled call gets no reply, and the next one finds nobody to meet.
    let line = tokio::time::timeout(STEP, read.next_line())
        .await
        .expect("a reply within the step limit")
        .unwrap()
        .expect("a reply line");
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], json!(2), "{reply}");
    assert_eq!(
        reply["result"]["content"][0]["text"],
        tools::MEET_TIMEOUT_TEXT,
        "{reply}"
    );
}

#[tokio::test]
async fn slow_takes_a_wait_and_a_meeting_that_times_out_leaves_the_count() {
    let (session, _client) = connect(false, Rev::Modern).await;
    let start = Instant::now();
    let result = complete(&session, "slow", json!({"ms": 50})).await;
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(50) && elapsed < tools::SLOW_DELAY);
    assert_eq!(texts(&result), ["slow done"]);

    // Alone, a meeting call answers after its wait with a tool error, and it no longer counts for the next one.
    for _ in 0..2 {
        let alone = complete(&session, "slow", json!({"meet": 2, "ms": 50})).await;
        assert_eq!(alone.is_error, Some(true));
        assert_eq!(texts(&alone), [tools::MEET_TIMEOUT_TEXT]);
    }
    // Calls meet only calls that ask for the same number.
    let (two, three) = tokio::join!(
        complete(&session, "slow", json!({"meet": 2, "ms": 100})),
        complete(&session, "slow", json!({"meet": 3, "ms": 100})),
    );
    assert_eq!((two.is_error, three.is_error), (Some(true), Some(true)));

    for bad in [
        json!({"ms": 0}),
        json!({"ms": 3_600_001}),
        json!({"ms": "5"}),
        json!({"meet": 1}),
        json!({"meet": 65}),
        json!({"ms": 5, "x": 1}),
    ] {
        let refused = complete(&session, "slow", bad.clone()).await;
        assert_eq!(texts(&refused), [tools::ARGUMENT_ERROR_TEXT], "{bad}");
    }
    session.cancel().await.unwrap();
}

#[tokio::test]
async fn dataset_pages_are_fixed() {
    // Pinned independently of the formulas: the categories and amounts of ids 1-200 in order.
    const CATEGORIES: &str = "dcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcbadcba";
    const AMOUNTS: [i64; 200] = [
        38, 75, 15, 52, 89, 29, 66, 6, 43, 80, 20, 57, 94, 34, 71, 11, 48, 85, 25, 62, 2, 39, 76,
        16, 53, 90, 30, 67, 7, 44, 81, 21, 58, 95, 35, 72, 12, 49, 86, 26, 63, 3, 40, 77, 17, 54,
        91, 31, 68, 8, 45, 82, 22, 59, 96, 36, 73, 13, 50, 87, 27, 64, 4, 41, 78, 18, 55, 92, 32,
        69, 9, 46, 83, 23, 60, 97, 37, 74, 14, 51, 88, 28, 65, 5, 42, 79, 19, 56, 93, 33, 70, 10,
        47, 84, 24, 61, 1, 38, 75, 15, 52, 89, 29, 66, 6, 43, 80, 20, 57, 94, 34, 71, 11, 48, 85,
        25, 62, 2, 39, 76, 16, 53, 90, 30, 67, 7, 44, 81, 21, 58, 95, 35, 72, 12, 49, 86, 26, 63,
        3, 40, 77, 17, 54, 91, 31, 68, 8, 45, 82, 22, 59, 96, 36, 73, 13, 50, 87, 27, 64, 4, 41,
        78, 18, 55, 92, 32, 69, 9, 46, 83, 23, 60, 97, 37, 74, 14, 51, 88, 28, 65, 5, 42, 79, 19,
        56, 93, 33, 70, 10, 47, 84, 24, 61, 1, 38, 75, 15, 52, 89, 29,
    ];
    for rev in [Rev::Legacy, Rev::Modern] {
        let (session, _) = connect(false, rev).await;
        let mut sums = std::collections::BTreeMap::new();
        let mut a_on_page_1 = 0;
        for page in 1..=4_i64 {
            let result = complete(&session, "dataset", json!({"page": page})).await;
            let data = result
                .structured_content
                .clone()
                .expect("structuredContent");
            assert_eq!(texts(&result), vec![data.to_string().as_str()]);
            assert_eq!(data["page"], json!(page));
            let records = data["records"].as_array().unwrap();
            assert_eq!(records.len(), 50);
            for (i, r) in records.iter().enumerate() {
                let id = (page - 1) * 50 + i as i64 + 1;
                let k = (id - 1) as usize;
                let category = &CATEGORIES[k..=k];
                assert_eq!(
                    r,
                    &json!({"id": id, "category": category, "amount": AMOUNTS[k]})
                );
                if page == 1 && category == "a" {
                    a_on_page_1 += 1;
                }
                *sums.entry(category.to_owned()).or_insert(0) += AMOUNTS[k];
            }
        }
        // The answers of the perf-effect-proof tasks T1, T3 and T4.
        assert_eq!(AMOUNTS[40], 63);
        let pinned = [("a", 2413), ("b", 2503), ("c", 2496), ("d", 2392)];
        assert_eq!(sums, pinned.map(|(c, s)| (c.to_owned(), s)).into());
        assert_eq!(a_on_page_1, 12);
        let default = complete(&session, "dataset", json!({})).await;
        assert_eq!(default.structured_content, Some(tools::dataset_page(1, 0)));
        for bad in [
            json!({"page": 0}),
            json!({"page": 5}),
            json!({"page": 1, "x": 1}),
        ] {
            let refused = complete(&session, "dataset", bad).await;
            assert_eq!(refused.is_error, Some(true));
        }
        session.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn dataset_shift_gives_each_instance_other_records() {
    // The category-b sums behind the perf-effect-proof task T7: shifts 0 to 3 are its servers s1 to s4.
    let mut total = 0;
    for (shift, sum) in [(0, 2503), (1, 2553), (2, 2506), (3, 2459)] {
        let client_io = start_server(Options {
            shift,
            ..Options::default()
        });
        let session = tokio::time::timeout(
            STEP,
            Client::default().serve_with_lifecycle(client_io, lifecycle(Rev::Modern)),
        )
        .await
        .expect("connect within the step limit")
        .expect("client starts");
        let mut b = 0;
        for page in 1..=4_i64 {
            let result = complete(&session, "dataset", json!({"page": page})).await;
            let data = result.structured_content.expect("structuredContent");
            b += data["records"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|record| record["category"] == "b")
                .map(|record| record["amount"].as_i64().unwrap())
                .sum::<i64>();
        }
        assert_eq!(b, sum, "shift {shift}");
        total += b;
        session.cancel().await.unwrap();
    }
    assert_eq!(total, 10021);
}

/// next-measurement S2: the memo, pinned apart from the server's copy.
const MEMO: &str = "Planning memo, week 14. The quarterly review moves from Thursday to Friday because the main room is being repainted. Coffee will be served in the small kitchen, not in the lobby. Mira asks everyone to send their slides by Wednesday noon. Facilities will lock the north door at six every evening this week. Last week we agreed that Dana would present the budget, since she prepared most of it. Dana has since been asked to join the client visit, which falls on the same Friday, so she cannot present. In that case the budget goes to whoever joined the team most recently, as the team decided in January. Of the current members, Dana joined in 2021, Mira in 2022, Tomas in 2023, Lena in February of this year and Arjun in May of this year. Lena will still chair the session. Parking passes are at the front desk. Please do not book the main room for the following Monday.";

async fn connect_held_out(rev: Rev) -> Session {
    let client_io = start_server(Options {
        held_out: true,
        ..Options::default()
    });
    tokio::time::timeout(
        STEP,
        Client::default().serve_with_lifecycle(client_io, lifecycle(rev)),
    )
    .await
    .expect("connect within the step limit")
    .expect("client starts")
}

/// The object of a successful result, which its one text block holds too.
async fn object(session: &Session, name: &str, args: Value) -> Value {
    let result = complete(session, name, args).await;
    assert_eq!(result.is_error, Some(false), "{name}: {:?}", texts(&result));
    let value = result
        .structured_content
        .clone()
        .expect("structuredContent");
    assert_eq!(texts(&result), [value.to_string()]);
    value
}

async fn error_text(session: &Session, name: &str, args: Value) -> String {
    let result = complete(session, name, args).await;
    assert_eq!(result.is_error, Some(true), "{name}");
    texts(&result).concat()
}

#[tokio::test]
async fn held_out_adds_four_tools_after_the_default_catalog() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let (plain, _) = connect(false, rev).await;
        let default = plain.list_tools(None).await.unwrap().tools;
        assert_eq!(default.len(), 16);
        let held = connect_held_out(rev).await;
        let all = held.list_tools(None).await.unwrap().tools;
        assert_eq!(all.len(), 20);
        assert_eq!(all[..16], default[..]);
        let added: Vec<_> = all[16..]
            .iter()
            .map(|t| (t.name.as_ref(), t.description.as_deref().unwrap()))
            .collect();
        assert_eq!(
            added,
            [
                (
                    "inventory",
                    "Returns how many units of an item are in stock."
                ),
                (
                    "step",
                    "Applies step n to this server's running code and returns the new code."
                ),
                (
                    "put",
                    "Stores a value under a key once and returns a receipt."
                ),
                ("memo", "Returns this week's planning memo as text."),
            ]
        );
        // No answer of next-measurement S2 or S3 stands in a description.
        for tool in &all {
            let description = tool.description.as_deref().unwrap();
            for answer in [
                "63", "2503", "10021", "235", "5602", "20022", "front", "500500",
            ] {
                assert!(!description.contains(answer), "{}: {answer}", tool.name);
            }
        }
        // Without the option the four names are unknown tools.
        for name in ["inventory", "step", "put", "memo"] {
            let Err(ServiceError::McpError(error)) = call(&plain, name, json!({})).await else {
                panic!("{name} answered without --held-out")
            };
            assert_eq!(error.code.0, -32602, "{name}");
        }
        plain.cancel().await.unwrap();
        held.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn held_out_tools_give_the_answers_of_their_tasks() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let session = connect_held_out(rev).await;
        assert_eq!(
            object(&session, "inventory", json!({"item": "NB-5685"})).await,
            json!({"item": "NB-5685", "count": 235})
        );

        // One by one, steps 1, 4 and 5 end at the answer of H2.
        for (n, code) in [(1, 3148), (4, 7899), (5, 5602)] {
            assert_eq!(
                object(&session, "step", json!({"n": n})).await,
                json!({"n": n, "code": code})
            );
        }

        for (key, value, receipt) in [("slug", 11, 6836), ("hare", 15, 6513), ("mink", 10, 6673)] {
            assert_eq!(
                object(&session, "put", json!({"key": key, "value": value})).await,
                json!({"key": key, "receipt": receipt})
            );
        }
        assert_eq!(6836 + 6513 + 6673, 20022);
        assert_eq!(
            error_text(&session, "put", json!({"key": "puma", "value": 62})).await,
            tools::PUT_QUOTA_TEXT
        );
        assert_eq!(
            error_text(&session, "put", json!({"key": "slug", "value": 11})).await,
            tools::PUT_STORED_TEXT
        );
        // The refused value stored nothing, and 25 is still within the quota.
        assert_eq!(
            object(&session, "put", json!({"key": "puma", "value": 25})).await,
            json!({"key": "puma", "receipt": 6830})
        );

        let memo = complete(&session, "memo", json!({})).await;
        assert_eq!(texts(&memo), [MEMO]);
        assert!(MEMO[MEMO.len() * 3 / 4..].contains("Parking passes are at the front desk."));
        assert_eq!(memo.is_error, Some(false));
        assert_eq!(memo.structured_content, None);

        for (name, bad) in [
            ("inventory", json!({})),
            ("inventory", json!({"item": ""})),
            ("inventory", json!({"item": "x".repeat(33)})),
            ("step", json!({"n": 0})),
            ("step", json!({"n": 10})),
            ("put", json!({"key": "North", "value": 1})),
            ("put", json!({"key": "a".repeat(17), "value": 1})),
            ("put", json!({"key": "a", "value": 101})),
            ("put", json!({"key": "a"})),
            ("memo", json!({"x": 1})),
        ] {
            assert_eq!(
                error_text(&session, name, bad.clone()).await,
                tools::ARGUMENT_ERROR_TEXT,
                "{name} {bad}"
            );
        }
        session.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn steps_called_together_finish_in_reverse_order() {
    let session = connect_held_out(Rev::Modern).await;
    let (one, four, five) = tokio::join!(
        object(&session, "step", json!({"n": 1})),
        object(&session, "step", json!({"n": 4})),
        object(&session, "step", json!({"n": 5})),
    );
    assert_eq!(five, json!({"n": 5, "code": 3216}));
    assert_ne!(one["code"], four["code"]);
    session.cancel().await.unwrap();
}

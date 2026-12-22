//! m2-run-code AC-3, AC-4, AC-6–AC-8, AC-13: `run_code` through the Gateway with a scripted core peer (in-memory relay
//! pipes), a scripted synth and the paused Tokio clock. Every script string is self-written and fixed here; the core
//! peer plays the core's side of the relay frames of spec R3.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration};
use codemode_gateway::downstream::{Downstream, Launch};
use codemode_gateway::guard::SessionEnd;
use codemode_gateway::job::{FakeJob, JobError};
use codemode_gateway::record::Record;
use codemode_gateway::result::ORIGIN_KEY;
use codemode_gateway::run::{self, Core, CoreLaunch, Env, RunCtl};
use codemode_gateway::server;
use codemode_gateway::settings::{Host, Mode};
use codemode_gateway::start::HintResult;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream,
    ReadBuf, duplex,
};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

use common::*;
use harness::*;

const RUN_ID: &str = "0123456789abcdef0123456789abcdef";
const LONG: Duration = Duration::from_secs(60);

// ------------------------------------------------------------------ the scripted core peer

/// The core's ends of one relay: it reads the Gateway's frames and writes its own. The process "exits" when the peer
/// is dropped, after its result, or when the Gateway terminates it; closing `to_gateway` alone is stdout EOF.
struct Peer {
    from_gateway: DuplexStream,
    to_gateway: DuplexStream,
    exit: Option<oneshot::Sender<bool>>,
    /// Reports the release of the Gateway's reader adapter over this core's stdout: its drop, the last step of the
    /// reader's settlement.
    settled: Option<oneshot::Receiver<()>>,
}

/// Every core the Gateway starts, its starts and its terminations through the "child handle".
struct Cores {
    rx: mpsc::UnboundedReceiver<Peer>,
    starts: Arc<AtomicU32>,
    killed: Arc<AtomicU32>,
    /// Bytes the core's stdin adapter has accepted from the Gateway so far, over every core started.
    accepted: Arc<AtomicUsize>,
}

/// The core's stdin as the Gateway writes it: every write result is passed through unchanged, and the bytes the buffer
/// accepted are counted, so a test observes the handed-off prefix at the adapter instead of assuming it.
struct Counted {
    inner: DuplexStream,
    accepted: Arc<AtomicUsize>,
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &polled {
            self.accepted.fetch_add(*n, Ordering::SeqCst);
        }
        polled
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The core's stdout as the Gateway reads it: reads pass through unchanged, and the adapter's drop (what the reader's
/// settlement ends with) is reported, so a test observes the release instead of assuming it.
struct Watched {
    inner: DuplexStream,
    gone: Option<oneshot::Sender<()>>,
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if let Some(gone) = self.gone.take() {
            let _ = gone.send(());
        }
    }
}

/// Waits, within a bound, until the Gateway's reader has let go of a core's stdout adapter. Another core is started
/// only after this: the reader's slot admits no start while the earlier read is unresolved.
async fn released(settled: oneshot::Receiver<()>) {
    timeout(LONG, settled)
        .await
        .expect("the reader released the core's stdout within the bound")
        .expect("the adapter's drop was reported");
}

fn cores() -> (CoreLaunch, Cores) {
    cores_with(8 * MIB)
}

/// Cores whose stdin buffer holds `buffer` bytes; a peer that stops reading blocks the Gateway's writes past it.
fn cores_with(buffer: usize) -> (CoreLaunch, Cores) {
    let (tx, rx) = mpsc::unbounded_channel();
    let starts = Arc::new(AtomicU32::new(0));
    let killed = Arc::new(AtomicU32::new(0));
    let accepted = Arc::new(AtomicUsize::new(0));
    let (s, k, taken) = (starts.clone(), killed.clone(), accepted.clone());
    let launch = CoreLaunch::Pipes(Box::new(move || {
        s.fetch_add(1, Ordering::SeqCst);
        let (gateway_in, from_gateway) = duplex(buffer);
        let (to_gateway, gateway_out) = duplex(8 * MIB);
        let (exit, exited) = oneshot::channel();
        let (gone, settled) = oneshot::channel();
        let _ = tx.send(Peer {
            from_gateway,
            to_gateway,
            exit: Some(exit),
            settled: Some(settled),
        });
        let k = k.clone();
        let kill = Arc::new(Notify::new());
        let killed = kill.clone();
        Ok(Core {
            output: Box::new(Watched {
                inner: gateway_out,
                gone: Some(gone),
            }),
            input: Box::new(Counted {
                inner: gateway_in,
                accepted: taken.clone(),
            }),
            terminate: Box::new(move || {
                k.fetch_add(1, Ordering::SeqCst);
                kill.notify_one();
            }),
            // The peer gone is the process's exit; `false` sent is a failed exit observation.
            exit: Box::pin(async move {
                tokio::select! {
                    seen = exited => seen.unwrap_or(true),
                    () = killed.notified() => true,
                }
            }),
        })
    }));
    (
        launch,
        Cores {
            rx,
            starts,
            killed,
            accepted,
        },
    )
}

impl Cores {
    async fn next(&mut self) -> Peer {
        timeout(LONG, self.rx.recv()).await.unwrap().unwrap()
    }

    fn starts(&self) -> u32 {
        self.starts.load(Ordering::SeqCst)
    }

    fn killed(&self) -> u32 {
        self.killed.load(Ordering::SeqCst)
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// Waits, within a bound, until the Gateway has handed `bytes` to the core's stdin buffer.
    async fn handed_off(&self, bytes: usize) {
        for _ in 0..50 {
            if self.accepted() >= bytes {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!(
            "the Gateway handed off only {} bytes of run",
            self.accepted()
        );
    }
}

impl Peer {
    /// The exit observation fails (a wait error or a lost observer): no proof of exit.
    /// The modeled process exit closes its stdout (an exited core has no writer left), and the Gateway's reader is then
    /// observed, by the adapter's own drop within a bound, to have let go of it. A held-open stdout stays a negative
    /// control; every positive that follows a run with another start waits for this first.
    async fn exited(&mut self) {
        self.to_gateway = duplex(1).0;
        let settled = self.take_settled();
        released(settled).await;
    }

    /// The reader's release signal, for a peer that is dropped (its exit) before the Gateway's answer is read.
    fn take_settled(&mut self) -> oneshot::Receiver<()> {
        self.settled
            .take()
            .expect("the release signal is taken once")
    }

    fn observer_fails(&mut self) {
        if let Some(exit) = self.exit.take() {
            let _ = exit.send(false);
        }
    }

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

    async fn hello(&mut self) {
        self.send(&json!({"type": "hello", "relay_version": 2, "ipc_version": 2}))
            .await;
    }

    /// hello, then the Gateway's run frame.
    async fn open(&mut self) -> Value {
        self.hello().await;
        let run = self.recv().await.expect("run");
        assert_eq!(run["type"], "run", "{run}");
        run
    }

    async fn started(&mut self) {
        self.send(&json!({"type": "started"})).await;
    }

    async fn call(&mut self, call_id: u64, server: &str, tool: &str, args: Value) -> Value {
        self.send(&json!({"type": "tool_call", "call_id": call_id, "server_id": server, "tool_id": tool, "arguments": args}))
            .await;
        let r = self.recv().await.expect("tool_result");
        assert_eq!(
            (&r["type"], &r["call_id"]),
            (&json!("tool_result"), &json!(call_id)),
            "{r}"
        );
        r["outcome"].clone()
    }

    /// The result frame, after which the core exits.
    async fn result(&mut self, execution: Value) {
        self.send(&json!({"type": "result", "execution": execution}))
            .await;
        self.exit = None;
    }
}

fn execution(status: &str, output: Value, error: Value, cleanup: &str, calls: Value) -> Value {
    json!({"run_id": RUN_ID, "status": status, "output": output, "error": error, "cleanup": cleanup, "calls": calls})
}

fn completed(value: Value, content: Value, calls: Value) -> Value {
    execution(
        "completed",
        json!({"value": value, "content": content}),
        Value::Null,
        "verified",
        calls,
    )
}

fn call_entry(call_id: u64, state: &str) -> Value {
    json!({"call_id": call_id, "state": state, "rpc_error_code": null, "error": null})
}

fn error(code: &str, stage: &str) -> Value {
    json!({"code": code, "stage": stage, "message": "m"})
}

fn gw_body(code: &str) -> Value {
    json!({"code": code, "stage": "Running", "message": codemode_gateway::result::message(
        codemode_gateway::record::Code::from_name(code).unwrap())})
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

async fn g(rev: Rev, allow: &[&str], core: CoreLaunch) -> Session {
    session(Mode::G, rev, registration(allow), synth(), core).await
}

fn result_of(r: &Value) -> Value {
    let mut v = r["result"].clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("resultType");
    }
    v
}

// ------------------------------------------------------------------ results (R9)

/// AC-4, AC-6, AC-7: the run frame (code, input, the announced pairs fixed from the settings plus the reserved pairs),
/// one forwarded call and the R9 success form with the merged ledger, on both Host revisions.
#[tokio::test(start_paused = true)]
async fn a_completed_run_returns_its_value_and_run_object() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let (launch, mut cores) = cores();
        let mut s = g(rev, &["echo"], launch).await;
        let id = s
            .start_call("run_code", json!({"code": "g", "input": {"a": [1]}}))
            .await;
        let mut core = cores.next().await;
        let run = core.open().await;
        assert_eq!(
            run,
            json!({"type": "run", "relay_version": 2, "code": "g", "input": {"a": [1]}, "announced": [
                {"server_id": "synth", "tool_id": "echo"},
                {"server_id": "__codemode__", "tool_id": "search_tools"},
                {"server_id": "__codemode__", "tool_id": "get_tool_definition"}]})
        );
        core.started().await;
        let outcome = core
            .call(0, "synth", "echo", json!({"message": "synthetic"}))
            .await;
        assert_eq!(
            outcome,
            json!({"status": "response_received", "result": {
                "content": [{"type": "text", "text": "echo"}], "structuredContent": {"message": "synthetic"}}})
        );
        core.result(completed(
            json!({"b": 1, "a": "x"}),
            json!([]),
            json!([call_entry(0, "response_received")]),
        ))
        .await;
        let r = s.recv().await;
        assert_eq!(r["id"], json!(id));
        let mut want = json!({
            "content": [{"type": "text", "text": "{\"a\":\"x\",\"b\":1}"}],
            "structuredContent": {"value": {"a": "x", "b": 1}, "codemode": {"run": {
                "run_id": RUN_ID, "status": "completed", "cleanup": "verified",
                "calls": [{"call_id": 0, "state": "response_received", "route": "tool", "server_id": "synth",
                    "tool_id": "echo", "metadata_sends": 0, "tool_sends": 1, "downstream_state": "response_received"}]}}},
            "_meta": {ORIGIN_KEY: "gateway"},
        });
        if rev == Rev::Modern {
            want["resultType"] = json!("complete");
        }
        assert_eq!(r["result"], want, "{rev:?}");
        core.exited().await;
        // No input in the request means no input in run.
        s.start_call("run_code", json!({"code": "h"})).await;
        let mut core = cores.next().await;
        let run = core.open().await;
        assert!(run.get("input").is_none(), "{run}");
        core.result(completed(json!(null), json!([]), json!([])))
            .await;
        assert_eq!(
            s.recv().await["result"]["structuredContent"]["value"],
            Value::Null
        );
        assert_eq!((cores.starts(), cores.killed()), (2, 0));
        s.close().await;
    }
}

/// AC-6, AC-7: explicit content blocks are the Host content; every other ExecutionResult is the failure form with the
/// code (error.code, else Timeout or Cancelled), the run object and no output.
#[tokio::test(start_paused = true)]
async fn explicit_blocks_and_every_failure_form() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Modern, &["echo"], launch).await;
    let blocks = json!([{"type": "text", "text": "t", "_meta": {"k": null}},
        {"type": "image", "data": "AAAA", "mimeType": "image/png"}]);
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.result(completed(Value::Null, blocks.clone(), json!([])))
        .await;
    let r = s.recv().await;
    assert_eq!(r["result"]["content"], blocks);
    assert!(r["result"].get("isError").is_none());
    core.exited().await;
    let limit = json!({"kind": "code_bytes", "observed": 65537});
    let rows = [
        (
            execution(
                "rejected",
                Value::Null,
                json!({"code": "InvalidRequest", "stage": "Validated", "message": "m", "limit": limit}),
                "unknown",
                json!([]),
            ),
            "InvalidRequest",
        ),
        (
            execution(
                "rejected",
                Value::Null,
                error("MissingCapability", "Probed"),
                "unknown",
                json!([]),
            ),
            "MissingCapability",
        ),
        (
            execution(
                "timed_out",
                Value::Null,
                Value::Null,
                "verified",
                json!([call_entry(0, "cancel_requested")]),
            ),
            "Timeout",
        ),
        (
            execution("cancelled", Value::Null, Value::Null, "verified", json!([])),
            "Cancelled",
        ),
        (
            execution(
                "failed",
                Value::Null,
                error("RuntimeError", "Running"),
                "verified",
                json!([]),
            ),
            "RuntimeError",
        ),
        (
            execution(
                "failed",
                Value::Null,
                error("CleanupFailed", "Reaped"),
                "failed",
                json!([]),
            ),
            "CleanupFailed",
        ),
        (
            execution(
                "failed",
                Value::Null,
                json!({"code": "ResourceLimitExceeded", "stage": "Running", "message": "m",
            "limit": {"kind": "bridge_bytes", "observed": 1048600}}),
                "verified",
                json!([]),
            ),
            "ResourceLimitExceeded",
        ),
    ];
    for (exec, code) in rows {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.result(exec.clone()).await;
        let r = s.recv().await;
        assert_eq!(gateway_error(&r), (code.to_owned(), None), "{r}");
        let codemode = &r["result"]["structuredContent"]["codemode"];
        assert!(r["result"]["structuredContent"].get("value").is_none());
        assert_eq!(codemode["run"]["status"], exec["status"]);
        assert_eq!(
            codemode["run"].get("error"),
            exec.get("error").filter(|e| !e.is_null())
        );
        // The core's limit stays in run.error; the Gateway adds no codemode.limit of its own.
        assert!(codemode.get("limit").is_none(), "{r}");
        core.exited().await;
    }
    let rec = s.record();
    assert_eq!(
        (
            rec.codes.missing_capability,
            rec.codes.cancelled,
            rec.codes.runtime_error
        ),
        (1, 1, 1)
    );
    s.close().await;
}

/// AC-7: a completed run whose Host response would pass 1 MiB is ResourceLimitExceeded with the Gateway's
/// host_response_bytes, the same run and no value; run.error stays absent.
#[tokio::test(start_paused = true)]
async fn a_response_over_the_cap_has_host_response_bytes() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &[], launch).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.result(completed(json!("v".repeat(MIB)), json!([]), json!([])))
        .await;
    let r = s.recv().await;
    assert_eq!(gateway_error(&r).0, "ResourceLimitExceeded");
    let codemode = &r["result"]["structuredContent"]["codemode"];
    assert_eq!(codemode["limit"]["kind"], "host_response_bytes");
    assert!(codemode["limit"]["observed"].as_u64().unwrap() > MIB as u64);
    assert_eq!(codemode["run"]["status"], "completed");
    assert!(codemode["run"].get("error").is_none());
    assert!(r["result"]["structuredContent"].get("value").is_none());
    s.close().await;
}

/// R9: the Gateway checks come before any core: the schema, then the self-Job.
#[tokio::test(start_paused = true)]
async fn gateway_checks_come_before_any_core() {
    let (launch, cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    for args in [
        json!({"code": 1}),
        json!({}),
        json!({"code": "g", "x": 1}),
        json!({"code": "g", "timeout_seconds": 3601}),
    ] {
        assert!(is_state(
            &s.call("run_code", args).await,
            "InvalidRequest",
            None
        ));
    }
    s.close().await;
    let (launch, nojob) = self::cores();
    let mut s = raw(
        Mode::G,
        Host::ClaudeCode,
        Rev::Modern,
        registration(&["echo"]),
        synth(),
        launch,
        Err(JobError::Assign),
    );
    assert!(is_state(
        &s.call("run_code", json!({"code": "g"})).await,
        "PolicyNotEnforceable",
        None
    ));
    assert_eq!((cores.starts(), nojob.starts()), (0, 0));
    s.close().await;
}

// ------------------------------------------------------------------ phases (R3)

/// AC-3: every pre-run fault terminates the core through its handle, gives VerificationFailed without a run object,
/// and the Gateway writes no run frame.
#[tokio::test(start_paused = true)]
async fn pre_run_faults_terminate_the_core() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let hellos: [&[u8]; 7] = [
        br#"{"type":"hello","ipc_version":2}"#,
        br#"{"type":"hello","relay_version":3,"ipc_version":2}"#,
        br#"{"type":"hello","relay_version":"2","ipc_version":2}"#,
        br#"{"type":"hello","relay_version":2,"ipc_version":2,"x":1}"#,
        br#"{"type":"hello","relay_version":2,"relay_version":2,"ipc_version":2}"#,
        br#"{"type":"started"}"#,
        b"{",
    ];
    let mut n = 0;
    for hello in hellos {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.raw(hello).await;
        pre_run_refused(&mut s, &mut core).await;
        n += 1;
        assert_eq!(cores.killed(), n);
        core.exited().await;
    }
    // An oversize header, core exit before hello, and no hello within the 10 s preparation bound.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.header(1024 * 1024 + 64 * 1024 + 1).await;
    pre_run_refused(&mut s, &mut core).await;
    core.exited().await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.to_gateway = duplex(1).0;
    pre_run_refused(&mut s, &mut core).await;
    core.exited().await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    pre_run_refused(&mut s, &mut core).await;
    assert_eq!(t0.elapsed(), Duration::from_secs(10));
    assert_eq!(cores.killed(), n + 3);
    assert_eq!(s.sent(), [0; 3]);
    s.close().await;
}

async fn pre_run_refused(s: &mut Session, core: &mut Peer) {
    let r = s.recv().await;
    assert!(is_state(&r, "VerificationFailed", None), "{r}");
    assert!(
        r["result"]["structuredContent"]["codemode"]
            .get("run")
            .is_none()
    );
    assert_eq!(core.recv().await, None, "no run frame");
}

/// AC-3: active-phase faults are recorded, cancel{violation} goes once, later frames are drained and no tool_call is
/// answered; the core is never terminated before the backstop. With a result the Host result is VerificationFailed with
/// the run object, without one VerificationFailed alone.
#[tokio::test(start_paused = true)]
async fn active_faults_cancel_drain_and_never_terminate() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Modern, &["echo", "slow"], launch).await;
    let violation = json!({"type": "cancel", "reason": "violation"});
    // A malformed frame, then more frames drained, then a well-formed result.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.raw(b"not json").await;
    assert_eq!(core.recv().await, Some(violation.clone()));
    core.raw(b"{}").await;
    core.started().await;
    core.send(&json!({"type": "tool_call", "call_id": 0, "server_id": "synth", "tool_id": "echo", "arguments": {}}))
        .await;
    core.result(execution(
        "failed",
        Value::Null,
        error("VerificationFailed", "Running"),
        "verified",
        json!([call_entry(0, "outcome_unknown")]),
    ))
    .await;
    let r = s.recv().await;
    assert_eq!(gateway_error(&r).0, "VerificationFailed");
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["run"]["cleanup"],
        "verified"
    );
    assert_eq!(
        core.recv().await,
        None,
        "no tool_result and no second cancel"
    );
    assert_eq!(s.sent(), [0; 3]);
    core.exited().await;
    // Order faults, each followed by the core's exit: VerificationFailed without a run object.
    let tool_call = |id: u64| json!({"type": "tool_call", "call_id": id, "server_id": "synth", "tool_id": "echo", "arguments": {}});
    let faults: Vec<Vec<Value>> = vec![
        vec![tool_call(0)],
        vec![json!({"type": "started"}), json!({"type": "started"})],
        vec![json!({"type": "hello", "relay_version": 2, "ipc_version": 2})],
    ];
    for frames in faults {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        for f in &frames {
            core.send(f).await;
        }
        assert_eq!(core.recv().await, Some(violation.clone()), "{frames:?}");
        let settled = core.take_settled();
        drop(core);
        let r = s.recv().await;
        assert!(is_state(&r, "VerificationFailed", None), "{r}");
        assert!(
            r["result"]["structuredContent"]["codemode"]
                .get("run")
                .is_none()
        );
        released(settled).await;
    }
    // A call_id that does not increase, an oversize frame after started, and a second call in flight.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.call(1, "synth", "nope", json!({})).await;
    core.send(&tool_call(1)).await;
    assert_eq!(core.recv().await, Some(violation.clone()));
    let settled = core.take_settled();
    drop(core);
    assert!(is_state(&s.recv().await, "VerificationFailed", None));
    released(settled).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.header(1024 * 1024 + 64 * 1024 + 1).await;
    assert_eq!(core.recv().await, Some(violation.clone()));
    let settled = core.take_settled();
    drop(core);
    assert!(is_state(&s.recv().await, "VerificationFailed", None));
    released(settled).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.send(&json!({"type": "tool_call", "call_id": 0, "server_id": "synth", "tool_id": "slow", "arguments": {}}))
        .await;
    core.send(&tool_call(1)).await;
    assert_eq!(core.recv().await, Some(violation));
    core.result(execution(
        "failed",
        Value::Null,
        error("VerificationFailed", "Running"),
        "verified",
        json!([]),
    ))
    .await;
    assert_eq!(gateway_error(&s.recv().await).0, "VerificationFailed");
    assert_eq!(
        cores.killed(),
        0,
        "no active-phase fault terminates the core"
    );
    s.close().await;
}

// ------------------------------------------------------------------ dispatch (R6)

/// AC-4: forged pairs outside the allow list and unknown reserved names go through decide and are not_dispatched
/// AuthorizationDenied with no downstream send; a call the core refused has route none.
#[tokio::test(start_paused = true)]
async fn forged_and_reserved_calls_are_denied_with_no_send() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let denied = json!({"status": "not_dispatched", "error": gw_body("AuthorizationDenied")});
    for (i, (server, tool)) in [
        ("synth", "blocks"),
        ("other", "echo"),
        ("__codemode__", "run_code"),
        ("synth", "nope"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            core.call(i as u64 + 1, server, tool, json!({})).await,
            denied,
            "{server}/{tool}"
        );
    }
    let calls: Vec<Value> = (0..5).map(|i| call_entry(i, "not_dispatched")).collect();
    core.result(completed(json!(1), json!([]), json!(calls)))
        .await;
    let r = s.recv().await;
    let calls = &r["result"]["structuredContent"]["codemode"]["run"]["calls"];
    assert_eq!(
        calls[0],
        json!({"call_id": 0, "state": "not_dispatched", "route": "none", "metadata_sends": 0, "tool_sends": 0})
    );
    assert_eq!(calls[1]["route"], "tool");
    assert_eq!(calls[1]["downstream_state"], "not_dispatched");
    assert_eq!(calls[3]["route"], "discovery");
    assert!(calls[3].get("downstream_state").is_none());
    // The one start is the background start at serve start (p4-server-registry S7); a denied call starts nothing.
    assert_eq!((s.starts(), s.sent()), (1, [0; 3]));
    s.close().await;
}

/// server-scale S1, S7 (acceptance 8): with 64 servers allowing 64 tools each, the run frame announces all 4,098 pairs;
/// a run finds a tool of the last-registered server by search and calls it, and is denied a tool outside the
/// registration with no send.
#[tokio::test(start_paused = true)]
async fn a_run_reaches_the_last_of_64_servers() {
    let mut allow = vec!["echo".to_owned()];
    allow.extend((1..64).map(|i| format!("t{i:02}")));
    let allow: Vec<&str> = allow.iter().map(String::as_str).collect();
    let ids: Vec<String> = (0..64).map(|i| format!("s{i:02}")).collect();
    let servers: Vec<(&str, &[&str])> = ids.iter().map(|id| (id.as_str(), &allow[..])).collect();
    let (launch, mut cores) = cores();
    let mut s = session(
        Mode::G,
        Rev::Legacy,
        registration_of(&servers),
        synth(),
        launch,
    )
    .await;
    s.settled().await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    let run = core.open().await;
    assert_eq!(run["announced"].as_array().unwrap().len(), 4098);
    core.started().await;
    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    let mut call_id = 0;
    loop {
        let mut args = json!({"query": "echo"});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let outcome = core
            .call(call_id, "__codemode__", "search_tools", args)
            .await;
        call_id += 1;
        let page = &outcome["result"]["structuredContent"];
        found.extend(
            page["items"]
                .as_array()
                .unwrap_or_else(|| panic!("a search page: {outcome}"))
                .iter()
                .map(|i| i["server_id"].as_str().unwrap().to_owned()),
        );
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!(found, ids, "every server's echo, in server order");
    let before = s.sent();
    let echo = core
        .call(call_id, "s63", "echo", json!({"message": "hi"}))
        .await;
    assert_eq!(echo["status"], "response_received", "{echo}");
    let denied = json!({"status": "not_dispatched", "error": gw_body("AuthorizationDenied")});
    assert_eq!(
        core.call(call_id + 1, "s63", "forge", json!({})).await,
        denied
    );
    assert_eq!(
        core.call(call_id + 2, "s64", "echo", json!({})).await,
        denied
    );
    assert_eq!(
        s.sent()[1],
        before[1] + 1,
        "the one call went out; the denied ones sent nothing"
    );
    let mut calls: Vec<Value> = (0..=call_id)
        .map(|i| call_entry(i, "response_received"))
        .collect();
    calls.extend((call_id + 1..call_id + 3).map(|i| call_entry(i, "not_dispatched")));
    core.result(completed(json!(0), json!([]), json!(calls)))
        .await;
    let r = s.recv().await;
    let ledger = &r["result"]["structuredContent"]["codemode"]["run"]["calls"];
    assert_eq!(ledger[call_id as usize]["route"], "tool", "{r}");
    assert_eq!(
        ledger[call_id as usize]["downstream_state"],
        "response_received"
    );
    s.close().await;
}

/// AC-6, AC-4: in-code search and definition (with ts) equal the Host result minus resultType, a denied describe is
/// the Host isError result (returned, not thrown), and discovery sends count as metadata sends.
#[tokio::test(start_paused = true)]
async fn in_code_discovery_equals_the_host_result() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let (launch, mut cores) = cores();
        let mut s = g(rev, &["echo", "slow"], launch).await;
        // A search leaves out a link still starting (p4-server-registry S7).
        s.settled().await;
        let ops = [
            ("search_tools", json!({"query": "o"})),
            (
                "get_tool_definition",
                json!({"server_id": "synth", "tool_id": "echo"}),
            ),
            (
                "get_tool_definition",
                json!({"server_id": "synth", "tool_id": "forge"}),
            ),
            ("search_tools", json!({"query": ""})),
        ];
        let mut host = Vec::new();
        for (name, args) in &ops {
            host.push(result_of(&s.call(name, args.clone()).await));
        }
        assert!(
            host[1]["structuredContent"]["ts"]
                .as_str()
                .unwrap()
                .contains("type Input")
        );
        let before = s.sent();
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        for (i, (name, args)) in ops.iter().enumerate() {
            let outcome = core
                .call(i as u64, "__codemode__", name, args.clone())
                .await;
            assert_eq!(
                outcome,
                json!({"status": "response_received", "result": host[i]}),
                "{rev:?} {name}"
            );
        }
        let calls: Vec<Value> = (0..4).map(|i| call_entry(i, "response_received")).collect();
        core.result(completed(json!(0), json!([]), json!(calls)))
            .await;
        let r = s.recv().await;
        let calls = &r["result"]["structuredContent"]["codemode"]["run"]["calls"];
        let sends: Vec<(Value, Value)> = calls
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["metadata_sends"].clone(), c["tool_sends"].clone()))
            .collect();
        assert_eq!(
            sends,
            [
                (json!(0), json!(0)),
                (json!(1), json!(0)),
                (json!(0), json!(0)),
                (json!(0), json!(0))
            ]
        );
        assert!(
            calls
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["route"] == "discovery")
        );
        assert_eq!(
            s.sent(),
            [before[0] + 1, 0, 0],
            "the definition's list; searches send nothing"
        );
        s.close().await;
    }
}

/// AC-7 describe_metadata_failure_after_send: a downstream failure after the tools/list send is the Gateway isError
/// result with its code on the Host and in-code alike, with the send counted.
#[tokio::test(start_paused = true)]
async fn describe_metadata_failure_after_send() {
    let failing = scripted(|m| {
        match m["method"].as_str() {
        Some("tools/list") => vec![json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": "SYNTH-CANARY"}}).to_string()],
        _ => vec![],
    }
    });
    let (launch, mut cores) = cores();
    let mut s = session(
        Mode::G,
        Rev::Legacy,
        registration(&["echo"]),
        failing,
        launch,
    )
    .await;
    let args = json!({"server_id": "synth", "tool_id": "echo"});
    let host = result_of(&s.call("get_tool_definition", args.clone()).await);
    assert_eq!(
        host["structuredContent"],
        json!({"codemode": {"error": "DownstreamError"}})
    );
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let outcome = core
        .call(0, "__codemode__", "get_tool_definition", args)
        .await;
    assert_eq!(
        outcome,
        json!({"status": "response_received", "result": host})
    );
    assert!(!outcome.to_string().contains("CANARY"));
    core.result(completed(
        json!(0),
        json!([]),
        json!([call_entry(0, "response_received")]),
    ))
    .await;
    let r = s.recv().await;
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["run"]["calls"][0]["metadata_sends"],
        1
    );
    s.close().await;
}

/// p4-server-registry S8 (review R2): an in-code search counts what it left out in the session's record once, as a Host
/// discovery does: the failing server under its code and the allowed tool that cannot be projected.
#[tokio::test(start_paused = true)]
async fn an_in_code_search_records_what_it_left_out() {
    let launch = scripted_by(|server, m| {
        match (server, m["method"].as_str()) {
        ("a", Some("tools/list")) => vec![tools_reply(
            m,
            &json!([tool("echo"), {"name": "bad", "inputSchema": {"type": "array"}}]),
        )],
        ("b", Some("tools/list")) => vec![
            json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": "failing"}})
                .to_string(),
        ],
        _ => vec![],
    }
    });
    let reg = registration_of(&[("a", &["echo", "bad"]), ("b", &["echo"])]);
    let (core, mut cores) = cores();
    let mut s = session(Mode::G, Rev::Legacy, reg, launch, core).await;
    s.settled().await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut peer = cores.next().await;
    peer.open().await;
    peer.started().await;
    let found = peer
        .call(0, "__codemode__", "search_tools", json!({"query": "o"}))
        .await;
    let want = json!({"incomplete": true,
        "items": [{"server_id": "a", "tool_id": "echo", "description": "echo tool"}]});
    assert_eq!(found["result"]["structuredContent"], want, "{found}");
    assert_eq!(
        found["result"]["content"][0]["text"],
        format!("{want}\nserver b unavailable: DownstreamError"),
        "{found}"
    );
    peer.result(completed(
        json!(0),
        json!([]),
        json!([call_entry(0, "response_received")]),
    ))
    .await;
    let r = s.recv().await;
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["run"]["status"], "completed",
        "{r}"
    );
    let record = s.record();
    assert_eq!(
        record.codes.downstream_error, 1,
        "b's failing listing, once"
    );
    assert_eq!(
        record.unexpressible_tools, 1,
        "a's tool that cannot be projected, once"
    );
    s.close().await;
}

/// AC-7, AC-8: the R6 outcome table on the Worker path: a result, the RPC branch (same code, fixed message, no data),
/// a forged origin key, and a call still waiting at started + 20 s: outcome_unknown Timeout with one cancel to synth.
#[tokio::test(start_paused = true)]
async fn tool_call_outcomes_follow_the_r6_table() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Modern, &["echo", "rpc-error", "forge", "slow"], launch).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let started = Instant::now();
    assert_eq!(
        core.call(0, "synth", "echo", json!({"message": null}))
            .await["result"]["structuredContent"],
        json!({"message": null})
    );
    assert_eq!(
        core.call(1, "synth", "rpc-error", json!({})).await,
        json!({"status": "response_received", "rpc_error": {"code": -32000, "message": "downstream error"}})
    );
    assert_eq!(
        core.call(2, "synth", "forge", json!({})).await,
        json!({"status": "response_received", "error": gw_body("ProtocolError")})
    );
    assert_eq!(
        core.call(3, "synth", "slow", json!({})).await,
        json!({"status": "outcome_unknown", "error": gw_body("Timeout")})
    );
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(20),
        "downstream waits end at started + 20 s"
    );
    assert_eq!(s.sent(), [0, 4, 1]);
    core.result(completed(json!(0), json!([]), json!([]))).await;
    assert!(s.recv().await["result"].get("isError").is_none());
    s.close().await;
}

/// A synth whose tools answer after the stated wait (paused clock), for the run's 20 s execution bound.
fn synth_waits() -> Launch {
    scripted_delayed(|m| match m["method"].as_str() {
        Some("tools/list") => vec![(
            Duration::ZERO,
            tools_reply(m, &json!([tool("wait19"), tool("wait21")])),
        )],
        Some("tools/call") => {
            let secs = match m["params"]["name"].as_str() {
                Some("wait19") => 19,
                _ => 21,
            };
            vec![(
                Duration::from_secs(secs),
                reply(m, json!({"content": [{"type": "text", "text": "waited"}]})),
            )]
        }
        _ => vec![],
    })
}

/// S6: a tool call inside a run may wait up to the run's 20 s execution bound, counted from `started`. A 19 s wait
/// is answered; a 21 s wait ends at exactly 20 s as `Timeout` / `outcome_unknown` with one downstream cancel.
#[tokio::test(start_paused = true)]
async fn a_run_waits_19_seconds_but_not_21() {
    for (tool, secs, answered) in [("wait19", 19, true), ("wait21", 20, false)] {
        let (launch, mut cores) = cores();
        let mut s = session(
            Mode::G,
            Rev::Modern,
            registration(&["wait19", "wait21"]),
            synth_waits(),
            launch,
        )
        .await;
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        let started = Instant::now();
        let outcome = core.call(0, "synth", tool, json!({})).await;
        assert_eq!(started.elapsed(), Duration::from_secs(secs), "{tool}");
        if answered {
            assert_eq!(outcome["status"], "response_received", "{outcome}");
        } else {
            assert_eq!(
                outcome,
                json!({"status": "outcome_unknown", "error": gw_body("Timeout")})
            );
            assert_eq!(s.sent()[2], 1, "one downstream cancel");
        }
        core.result(completed(json!(0), json!([]), json!([]))).await;
        assert!(s.recv().await["result"].get("isError").is_none());
        s.close().await;
    }
}

/// S6: the stages of the longest `run_code` request, on the paused clock. Run B's line completes at 1.9 s from its first
/// byte, waits 4.9 s for the slot run A holds until 6.8 s, then its core never answers: the 41 s backstop ends it at
/// 47.8 s from its first byte (at most 53, and within Codex's 60 s default) and 45.9 s from its complete line (at most 51).
#[tokio::test(start_paused = true)]
async fn late_input_boundary() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Modern, &["echo"], launch).await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "a"})).await;
    let mut a = cores.next().await;
    a.open().await;
    a.started().await;
    let (b, line) = s.call_line("run_code", json!({"code": "b"}));
    let cut = line.len() / 2;
    s.write_raw(&line[..cut]).await;
    sleep_until(t0 + Duration::from_millis(1_900)).await;
    s.write_raw(&line[cut..]).await;
    let complete = Instant::now();
    sleep_until(t0 + Duration::from_millis(6_800)).await;
    a.result(completed(json!(0), json!([]), json!([]))).await;
    a.exited().await;
    assert!(s.recv().await["result"].get("isError").is_none());
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let r = s.recv_within(LONG).await.expect("a result by the backstop");
    assert_eq!(r["id"], json!(b), "{r}");
    assert!(is_state(&r, "CleanupFailed", None), "{r}");
    assert_eq!(
        t0.elapsed(),
        Duration::from_millis(47_800),
        "1.9 + 4.9 admission + 41 s"
    );
    assert!(t0.elapsed() <= Duration::from_secs(53));
    assert!(
        complete.elapsed() <= Duration::from_secs(51),
        "{:?}",
        complete.elapsed()
    );
    assert_eq!(cores.killed(), 1);
    s.close().await;
}

/// L1 (m2-followups R2): a complete reply the core cannot carry (non-base64 media, nesting past 29 containers) ends its
/// own call `response_received` `UnsupportedFeature` with no result relayed; the run continues, reaches its result and
/// sees no cancel or violation. Depth 29 is relayed. The core side of the bound is the relay test
/// `result_depth_boundary_matches_the_gateway_validator` in `codemode-cli`.
#[tokio::test(start_paused = true)]
async fn a_reply_the_core_cannot_carry_ends_its_call_unsupported() {
    let nested = |containers: usize| (0..containers).fold(json!(0), |v, _| json!([v]));
    let synth = scripted(move |m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(
            m,
            &json!([
                tool("echo"),
                tool("bad-image"),
                tool("bad-audio"),
                tool("depth-29"),
                tool("depth-30"),
                tool("depth-60")
            ]),
        )],
        Some("tools/call") => {
            let result = match m["params"]["name"].as_str() {
                Some("bad-image") => {
                    json!({"content": [{"type": "image", "data": "not base64!", "mimeType": "image/png"}]})
                }
                Some("bad-audio") => {
                    json!({"content": [{"type": "audio", "data": "AAA", "mimeType": "audio/wav"}]})
                }
                Some("depth-29") => json!({"content": [], "structuredContent": nested(28)}),
                Some("depth-30") => json!({"content": [], "structuredContent": nested(29)}),
                Some("depth-60") => json!({"content": [], "structuredContent": nested(59)}),
                _ => json!({"content": [{"type": "text", "text": "echo"}]}),
            };
            vec![reply(m, result)]
        }
        _ => vec![],
    });
    let allow = [
        "echo",
        "bad-image",
        "bad-audio",
        "depth-29",
        "depth-30",
        "depth-60",
    ];
    let (launch, mut cores) = cores();
    let mut s = session(Mode::G, Rev::Modern, registration(&allow), synth, launch).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let refused = json!({"status": "response_received", "error": gw_body("UnsupportedFeature")});
    for (id, name) in [(0, "bad-image"), (1, "bad-audio")] {
        assert_eq!(
            core.call(id, "synth", name, json!({})).await,
            refused,
            "{name}"
        );
    }
    let deep = core.call(2, "synth", "depth-29", json!({})).await;
    assert_eq!(deep["status"], "response_received", "{deep}");
    assert_eq!(deep["result"]["structuredContent"], nested(28));
    for (id, name) in [(3, "depth-30"), (4, "depth-60")] {
        assert_eq!(
            core.call(id, "synth", name, json!({})).await,
            refused,
            "{name}"
        );
    }
    let after = core.call(5, "synth", "echo", json!({})).await;
    assert_eq!(
        after["result"]["content"][0]["text"], "echo",
        "the run continues"
    );
    let calls: Vec<Value> = (0..6)
        .map(|id| call_entry(id, "response_received"))
        .collect();
    core.result(completed(json!(0), json!([]), json!(calls)))
        .await;
    let r = s.recv().await;
    assert!(r["result"].get("isError").is_none(), "{r}");
    for (id, call) in r["result"]["structuredContent"]["codemode"]["run"]["calls"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        assert_eq!(call["downstream_state"], "response_received", "call {id}");
    }
    assert_eq!(cores.killed(), 0, "no violation, no termination");
    assert_eq!(core.recv().await, None, "no cancel frame");
    s.close().await;
}

/// AC-7, AC-8: discovery send exhaustion (endless pagination) and receive overflow give the same Gateway result with
/// codemode.limit on the Host and in-code; the sends made stay at most 32. A definition reads the live listing (a search
/// reads only the catalog, server-scale S6), so it is the route that meets both limits.
#[tokio::test(start_paused = true)]
async fn discovery_limits_are_equal_on_the_host_and_in_code() {
    let definition = json!({"server_id": "synth", "tool_id": "echo"});
    let paging = scripted(|m| match m["method"].as_str() {
        Some("tools/list") => vec![reply(
            m,
            json!({"tools": [tool("pad")], "nextCursor": "more"}),
        )],
        _ => vec![],
    });
    let (launch, mut cores) = cores();
    let mut s = session(
        Mode::G,
        Rev::Legacy,
        registration(&["echo"]),
        paging,
        launch,
    )
    .await;
    // A search leaves out a link still starting (p4-server-registry S7).
    s.settled().await;
    let host = result_of(&s.call("get_tool_definition", definition.clone()).await);
    assert_eq!(
        host["structuredContent"],
        json!({"codemode": {"error": "ResourceLimitExceeded", "limit": {"kind": "downstream_sends", "observed": 33}}})
    );
    let host_sends = s.sent()[0];
    assert!(host_sends <= 32);
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    assert_eq!(
        core.call(0, "__codemode__", "get_tool_definition", definition.clone())
            .await,
        json!({"status": "response_received", "result": host})
    );
    assert!(s.sent()[0] - host_sends <= 32);
    core.result(completed(json!(0), json!([]), json!([]))).await;
    s.recv().await;
    s.close().await;

    let big = scripted(|m| match m["method"].as_str() {
        Some("tools/list") => vec![reply(
            m,
            json!({"tools": [{"name": "echo", "description": "d".repeat(MIB + 10), "inputSchema": {"type": "object"}}]}),
        )],
        _ => vec![],
    });
    let (launch, mut cores) = self::cores();
    let mut s = session(Mode::G, Rev::Legacy, registration(&["echo"]), big, launch).await;
    s.settled().await;
    let host = result_of(&s.call("get_tool_definition", definition.clone()).await);
    let limit = &host["structuredContent"]["codemode"]["limit"];
    assert_eq!(limit["kind"], "downstream_receive_bytes");
    assert!(limit["observed"].as_u64().unwrap() > MIB as u64);
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let outcome = core
        .call(0, "__codemode__", "get_tool_definition", definition.clone())
        .await;
    assert_eq!(
        outcome["result"]["structuredContent"]["codemode"]["limit"]["kind"],
        "downstream_receive_bytes"
    );
    assert_eq!(
        outcome["result"]["structuredContent"]["codemode"]["error"],
        "ResourceLimitExceeded"
    );
    core.result(completed(json!(0), json!([]), json!([]))).await;
    s.recv().await;
    s.close().await;
}

// ------------------------------------------------------------------ lifecycle (R8, R10)

/// AC-13: a Host cancel during an in-flight downstream call sends the synth cancel, then cancel{user}; the request
/// gets no response, and the slot is freed only after the core's result.
#[tokio::test(start_paused = true)]
async fn host_cancel_sends_cancel_user_and_waits_for_the_result() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["slow"], launch).await;
    let id = s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.send(&json!({"type": "tool_call", "call_id": 0, "server_id": "synth", "tool_id": "slow", "arguments": {}}))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}})).await;
    assert_eq!(
        core.recv().await,
        Some(json!({"type": "cancel", "reason": "user"}))
    );
    assert_eq!(s.sent()[2], 1, "the in-flight call's cancel went to synth");
    // A request sent now waits for the slot.
    let list = s.id();
    s.send(&json!({"jsonrpc": "2.0", "id": list, "method": "tools/list", "params": {}}))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    core.result(execution(
        "cancelled",
        Value::Null,
        Value::Null,
        "verified",
        json!([call_entry(0, "cancel_requested")]),
    ))
    .await;
    let r = s.recv().await;
    assert_eq!(
        r["id"],
        json!(list),
        "no response to the cancelled run_code: {r}"
    );
    assert_eq!(s.record().codes.cancelled, 1);
    s.close().await;
}

/// Mode G for claude-code, no records, the scripted synth registered with `echo` allowed.
const SETTINGS: &str = r#"{"version":3,"hosts":{"claude-code":{"mode":"G"}},"record":false,"servers":{"synth":{"transport":"stdio","command":"synth","allow":["echo"]}}}"#;

/// One server::run session in G with a scripted core; the test plays the Host on the returned pipes.
fn served(
    core: CoreLaunch,
) -> (
    tokio::task::JoinHandle<Record>,
    DuplexStream,
    BufReader<DuplexStream>,
) {
    let (task, to, from) = served_with(core, std::future::pending());
    (tokio::spawn(async move { task.await.unwrap().1 }), to, from)
}

/// `served` with a console-event seam; the task gives how the session ended and the final record.
fn served_with(
    core: CoreLaunch,
    console: impl std::future::Future<Output = ()> + Send + 'static,
) -> (
    tokio::task::JoinHandle<(SessionEnd, Record)>,
    DuplexStream,
    BufReader<DuplexStream>,
) {
    let (host_in, guard_in) = duplex(4 * MIB);
    let (guard_out, host_out) = duplex(4 * MIB);
    let task = tokio::spawn(async move {
        let config = select(SETTINGS, Some(Host::ClaudeCode), None)
            .unwrap_or_else(|r| panic!("{}", r.line()));
        let profile = config.profile();
        let (end, record, _) = server::run(
            Registration::from(config.registry(|_| None)),
            "cc-g",
            profile,
            HintResult::Unverified,
            Arc::new(FakeJob(Ok(()))),
            synth(),
            core,
            None,
            guard_in,
            guard_out,
            console,
        )
        .await;
        (end, record)
    });
    (task, host_in, BufReader::new(host_out))
}

async fn line(to: &mut DuplexStream, v: Value) {
    to.write_all(format!("{v}\n").as_bytes()).await.unwrap();
}

/// Initializes a 2025-11-25 session and sends run_code (id 2); returns T0.
async fn start_run(to: &mut DuplexStream, from: &mut BufReader<DuplexStream>) -> Instant {
    line(to, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25",
        "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "1.0.0"}}})).await;
    let mut l = String::new();
    from.read_line(&mut l).await.unwrap();
    line(
        to,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    let t0 = Instant::now();
    line(to, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "run_code", "arguments": {"code": "g"}}})).await;
    t0
}

/// Every remaining Host output line; none may answer the run.
async fn rest(from: &mut BufReader<DuplexStream>) -> Vec<Value> {
    let mut lines = Vec::new();
    let mut l = String::new();
    while timeout(LONG, from.read_line(&mut l))
        .await
        .is_ok_and(|n| n.is_ok_and(|n| n > 0))
    {
        lines.push(serde_json::from_str(&l).unwrap());
        l.clear();
    }
    lines
}

/// C10 (R8): a cooperative console event ends the session through the same control as Host EOF: the active run gets
/// cancel{shutdown}, its result is waited for and discarded, and the session ends as a console end.
#[tokio::test(start_paused = true)]
async fn a_console_event_ends_the_session_like_eof() {
    let (launch, mut cores) = cores();
    let (signal, console) = oneshot::channel::<()>();
    let (task, mut to, mut from) = served_with(launch, async {
        let _ = console.await;
    });
    start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    signal.send(()).unwrap();
    assert_eq!(
        core.recv().await,
        Some(json!({"type": "cancel", "reason": "shutdown"}))
    );
    core.result(execution(
        "cancelled",
        Value::Null,
        Value::Null,
        "verified",
        json!([]),
    ))
    .await;
    let (end, _) = timeout(LONG, task).await.unwrap().unwrap();
    assert_eq!(end, SessionEnd::Console);
    assert_eq!(cores.killed(), 0, "a cooperative end, not a termination");
    drop(to);
    assert!(
        rest(&mut from).await.iter().all(|r| r["id"] != 2),
        "no response to the run"
    );
}

/// AC-8 timelines with the paused clock (spec AC-8): each session-ending event during a run sends cancel{shutdown},
/// waits for the result (or the backstop) and then ends within 5 s, with no response to the run.
#[tokio::test(start_paused = true)]
async fn session_end_timelines() {
    let cancel = |r: &str| Some(json!({"type": "cancel", "reason": r}));
    // (a) No started by T0 + 10 s: cancel{deadline}; the core's timed_out result reaches the Host.
    let (launch, mut cores) = cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    assert_eq!(core.recv().await, cancel("deadline"));
    assert_eq!(t0.elapsed(), Duration::from_secs(10));
    core.result(execution(
        "timed_out",
        Value::Null,
        json!({"code": "ResourceLimitExceeded", "stage": "Prepared",
        "message": "m", "limit": {"kind": "prepare_time", "observed": 10000}}),
        "verified",
        json!([]),
    ))
    .await;
    let mut l = String::new();
    from.read_line(&mut l).await.unwrap();
    let r: Value = serde_json::from_str(&l).unwrap();
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["run"]["error"]["limit"]["kind"],
        "prepare_time"
    );
    drop(to);
    assert!(rest(&mut from).await.is_empty());
    task.await.unwrap();

    // (b) EOF at T0 + 9 s, started at T0 + 9.5 s, result at T0 + 20 s: accepted, then the session ends.
    // (c) EOF at T0 + 12 s during inspection, result at T0 + 40.5 s.
    for (eof, started, result) in [(9_000, Some(9_500), 20_000), (12_000, Some(1_000), 40_500)] {
        let (launch, mut cores) = self::cores();
        let (task, mut to, mut from) = served(launch);
        let t0 = start_run(&mut to, &mut from).await;
        let mut core = cores.next().await;
        core.open().await;
        let ms = |n: u64| t0 + Duration::from_millis(n);
        if let Some(s) = started.filter(|s| *s < eof) {
            sleep_until(ms(s)).await;
            core.started().await;
        }
        sleep_until(ms(eof)).await;
        to.shutdown().await.unwrap();
        assert_eq!(core.recv().await, cancel("shutdown"));
        if let Some(s) = started.filter(|s| *s > eof) {
            sleep_until(ms(s)).await;
            core.started().await;
        }
        sleep_until(ms(result)).await;
        core.result(execution(
            "cancelled",
            Value::Null,
            Value::Null,
            "verified",
            json!([]),
        ))
        .await;
        let record = timeout(LONG, task).await.unwrap().unwrap();
        let ended = t0.elapsed();
        assert!(
            ended >= Duration::from_millis(result)
                && ended <= Duration::from_millis(result + 5_000),
            "{ended:?}"
        );
        assert!(rest(&mut from).await.iter().all(|r| r["id"] != json!(2)));
        assert_eq!(record.codes.cancelled, 1);
        assert_eq!(cores.killed(), 0);
    }

    // (d) The same with no result: the core is terminated at T0 + 41 s, CleanupFailed, then the session ends.
    let (launch, mut cores) = self::cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    sleep_until(t0 + Duration::from_secs(12)).await;
    to.shutdown().await.unwrap();
    assert_eq!(core.recv().await, cancel("shutdown"));
    sleep_until(t0 + Duration::from_millis(40_999)).await;
    assert_eq!(cores.killed(), 0, "no termination before the backstop");
    sleep_until(t0 + Duration::from_millis(41_001)).await;
    assert_eq!(cores.killed(), 1, "terminated at T0 + 41 s");
    let record = timeout(LONG, task).await.unwrap().unwrap();
    let ended = t0.elapsed();
    assert!(
        ended >= Duration::from_secs(41) && ended <= Duration::from_secs(46),
        "{ended:?}"
    );
    assert_eq!((cores.killed(), record.codes.cleanup_failed), (1, 1));
    assert!(rest(&mut from).await.iter().all(|r| r["id"] != json!(2)));

    // (e) A guard fatal error (a Host response object) takes the same sequence.
    let (launch, mut cores) = self::cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    sleep_until(t0 + Duration::from_secs(3)).await;
    line(&mut to, json!({"jsonrpc": "2.0", "id": 99, "result": {}})).await;
    assert_eq!(core.recv().await, cancel("shutdown"));
    sleep_until(t0 + Duration::from_secs(8)).await;
    core.result(execution(
        "cancelled",
        Value::Null,
        Value::Null,
        "verified",
        json!([]),
    ))
    .await;
    let record = timeout(LONG, task).await.unwrap().unwrap();
    assert!(t0.elapsed() <= Duration::from_secs(13));
    assert_eq!((cores.killed(), record.codes.cancelled), (0, 1));
}

/// S6: Host EOF during a run, the latest the backstop allows: the session ends no later than (T0 + 41 s - event) + 5 s,
/// at most 46 s from T0, and the silent core is terminated at the 41 s backstop (paused clock).
#[tokio::test(start_paused = true)]
async fn shutdown_during_a_run_ends_within_46_seconds() {
    let (launch, mut cores) = cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    sleep_until(t0 + Duration::from_millis(40_900)).await;
    to.shutdown().await.unwrap();
    assert_eq!(
        core.recv().await,
        Some(json!({"type": "cancel", "reason": "shutdown"}))
    );
    let record = timeout(LONG, task).await.unwrap().unwrap();
    let ended = t0.elapsed();
    assert!(
        ended >= Duration::from_secs(41) && ended <= Duration::from_secs(46),
        "{ended:?}: the event at 40.9 s allows 5.1 s more at most"
    );
    assert_eq!((cores.killed(), record.codes.cleanup_failed), (1, 1));
}

/// AC-8: without a result the backstop ends a run at T0 + 41 s with CleanupFailed and no run object, terminating the
/// core; the active phase sends no earlier termination.
#[tokio::test(start_paused = true)]
async fn the_backstop_ends_a_silent_core() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let r = s.recv_within(LONG).await.unwrap();
    assert_eq!(t0.elapsed(), Duration::from_secs(41));
    assert!(is_state(&r, "CleanupFailed", None), "{r}");
    assert!(
        r["result"]["structuredContent"]["codemode"]
            .get("run")
            .is_none()
    );
    assert_eq!(cores.killed(), 1);
    // The terminated core's exit closes its stdout; its reader is released before another core starts.
    core.exited().await;
    // Core exit in the active phase without a result is CleanupFailed too, with no termination.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    let settled = core.take_settled();
    drop(core);
    assert!(is_state(&s.recv().await, "CleanupFailed", None));
    assert_eq!(cores.killed(), 1);
    released(settled).await;
    s.close().await;
}

/// C8, C11 (R3): the run keeps the core's `ipc_version` as run-local diagnostic state (compared with nothing; a
/// different value is accepted) and logs its verdict on each core frame it reads.
#[tokio::test(start_paused = true)]
async fn the_run_keeps_ipc_version_and_frame_verdicts() {
    let (launch, mut cores) = cores();
    let registration = registration(&["echo"]);
    let principal = Principal { mode: Mode::G };
    let env = Env {
        downstream: Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(Ok(()))),
            synth(),
        )),
        registration,
        principal,
        core: Arc::new(launch),
    };
    let ctl = Arc::new(RunCtl::default());
    let run = tokio::spawn(run::run(env, "g".into(), false, json!(1), ctl.clone()));
    let mut core = cores.next().await;
    core.send(&json!({"type": "hello", "relay_version": 2, "ipc_version": 7}))
        .await;
    core.recv().await.unwrap();
    core.started().await;
    core.send(&json!({"type": "started"})).await;
    assert_eq!(
        core.recv().await,
        Some(json!({"type": "cancel", "reason": "violation"}))
    );
    core.result(completed(json!(1), json!([]), json!([]))).await;
    drop(core);
    run.await.unwrap();
    assert_eq!(ctl.ipc_version(), Some(7));
    assert_eq!(ctl.verdicts(), ["accept", "accept", "violation", "accept"]);
}

// ------------------------------------------------------------------ review regressions (S3 review C1, C3, C4, C9)

/// C1 (R6 ledger): a sent tool call that the core's own stop overtakes keeps its route, IDs and sends and becomes
/// `outcome_unknown`, with no retry and no synthetic `tool_result`.
#[tokio::test(start_paused = true)]
async fn an_overtaken_call_keeps_its_ledger() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["slow"], launch).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.send(&json!({"type": "tool_call", "call_id": 0, "server_id": "synth", "tool_id": "slow", "arguments": {}}))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.sent()[1], 1, "the call was sent");
    core.result(execution(
        "timed_out",
        Value::Null,
        Value::Null,
        "verified",
        json!([call_entry(0, "cancel_requested")]),
    ))
    .await;
    let r = s.recv().await;
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["run"]["calls"][0],
        json!({"call_id": 0, "state": "cancel_requested", "route": "tool", "server_id": "synth", "tool_id": "slow",
            "metadata_sends": 0, "tool_sends": 1, "downstream_state": "outcome_unknown"})
    );
    assert_eq!(s.sent()[1], 1, "no retry");
    assert_eq!(core.recv().await, None, "no synthetic tool_result");
    s.close().await;
}

/// C3 (R8): a core that stops reading its stdin cannot hold the run past the original backstop.
#[tokio::test(start_paused = true)]
async fn a_core_that_stops_reading_meets_the_original_backstop() {
    let (launch, mut cores) = cores_with(64);
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.hello().await;
    // m3 R6: a frame read before the first run byte is handed off is a pre-run fault (the core is terminated at
    // once). This control is about a core that stops reading after it accepted a prefix of run, so the prefix is
    // observed at the stdin adapter first: the 64-byte buffer takes exactly its capacity and then blocks.
    cores.handed_off(64).await;
    assert_eq!(cores.accepted(), 64, "the real backpressure of the buffer");
    core.started().await;
    for call_id in 0..4 {
        core.send(&json!({"type": "tool_call", "call_id": call_id, "server_id": "synth", "tool_id": "nope", "arguments": {}}))
            .await;
    }
    let r = s.recv_within(LONG).await.expect("a result by the backstop");
    assert_eq!(t0.elapsed(), Duration::from_secs(41));
    assert!(is_state(&r, "CleanupFailed", None), "{r}");
    assert_eq!(cores.killed(), 1);
    s.close().await;
}

/// m3 R6 read-ahead, both Host revisions: a frame the core writes right behind its hello, before the Gateway handed
/// off any run byte, is a pre-run fault decided when it was read (the core is terminated, never receives a run
/// frame); a call before started behind a fully handed-off run is a violation with exactly one cancel and no
/// termination. The receiving core and the termination counter are observed.
#[tokio::test(start_paused = true)]
async fn early_frames_are_decided_when_they_are_read_on_both_revisions() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let (launch, mut cores) = cores();
        let mut s = g(rev, &["echo"], launch).await;
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.hello().await;
        core.started().await;
        pre_run_refused(&mut s, &mut core).await;
        assert_eq!(cores.killed(), 1, "the pre-run fault terminates the core");
        core.exited().await;
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.send(&json!({"type": "tool_call", "call_id": 0, "server_id": "synth", "tool_id": "echo", "arguments": {}}))
            .await;
        assert_eq!(
            core.recv().await,
            Some(json!({"type": "cancel", "reason": "violation"}))
        );
        let settled = core.take_settled();
        drop(core);
        let r = s.recv().await;
        assert!(is_state(&r, "VerificationFailed", None), "{r}");
        assert_eq!(cores.killed(), 1, "an active violation never terminates");
        released(settled).await;
        assert_eq!(s.sent(), [0; 3], "no downstream send");
        s.close().await;
    }
}

/// C4 (R8, R10): closed stdout is not process exit. Without a result the run waits for exit and terminates the core at
/// the backstop; after a result it still waits for exit, and a core that never exits is terminated there.
#[tokio::test(start_paused = true)]
async fn closed_stdout_is_not_process_exit() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.to_gateway = duplex(1).0;
    let r = s.recv_within(LONG).await.unwrap();
    assert_eq!(t0.elapsed(), Duration::from_secs(41));
    assert!(is_state(&r, "CleanupFailed", None), "{r}");
    assert_eq!(cores.killed(), 1);
    let settled = core.take_settled();
    drop(core);
    released(settled).await;

    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.send(&json!({"type": "result", "execution": completed(json!(1), json!([]), json!([]))}))
        .await;
    core.to_gateway = duplex(1).0;
    let r = s.recv_within(LONG).await.unwrap();
    assert_eq!(t0.elapsed(), Duration::from_secs(41));
    assert_eq!(gateway_error(&r).0, "CleanupFailed", "{r}");
    assert_eq!(cores.killed(), 2);
    s.close().await;
}

/// C9 (R3, R4): a result outside the closed ErrorBody and content rules is a violation: cancel{violation}, drained, and
/// the later well-formed result gives VerificationFailed.
#[tokio::test(start_paused = true)]
async fn malformed_results_are_violations() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let failed = |e: Value| execution("failed", Value::Null, e, "verified", json!([]));
    let limit = |code: &str, kind: &str, observed: u64| json!({"code": code, "stage": "Running", "message": "m", "limit": {"kind": kind, "observed": observed}});
    let bad = [
        failed(limit("ResourceLimitExceeded", "nope", 1)),
        failed(limit("AuthorizationDenied", "bridge_bytes", 1)),
        failed(limit("ResourceLimitExceeded", "code_bytes", 1)),
        failed(limit("ResourceLimitExceeded", "bridge_bytes", 1 << 53)),
        failed(json!({"code": "Nope", "stage": "Running", "message": "m"})),
        failed(json!({"code": "RuntimeError", "stage": "Later", "message": "m"})),
        failed(json!({"code": "RuntimeError", "stage": "Running", "message": "m".repeat(1025)})),
        execution(
            "failed",
            Value::Null,
            Value::Null,
            "verified",
            json!([{"call_id": 0, "state": "not_dispatched", "rpc_error_code": null, "error": limit("AuthorizationDenied", "downstream_sends", 33)}]),
        ),
        completed(
            json!(null),
            json!([{"type": "image", "data": "not base64", "mimeType": "image/png"}]),
            json!([]),
        ),
        completed(json!(null), json!([{"type": "video"}]), json!([])),
        // Missing members (review RR1-C9): checked, never indexed.
        failed(
            json!({"code": "ResourceLimitExceeded", "stage": "Running", "message": "m", "limit": {"observed": 1}}),
        ),
        failed(
            json!({"code": "ResourceLimitExceeded", "stage": "Running", "message": "m", "limit": {"kind": "bridge_bytes"}}),
        ),
        completed(
            json!(null),
            json!([{"type": "image", "mimeType": "image/png"}]),
            json!([]),
        ),
        completed(
            json!(null),
            json!([{"type": "audio", "mimeType": "audio/wav"}]),
            json!([]),
        ),
        completed(json!(null), json!([{"type": "text"}]), json!([])),
    ];
    for bad in bad {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        core.send(&json!({"type": "result", "execution": bad}))
            .await;
        assert_eq!(
            core.recv().await,
            Some(json!({"type": "cancel", "reason": "violation"})),
            "{bad}"
        );
        core.result(completed(json!(1), json!([]), json!([]))).await;
        let r = s.recv().await;
        assert_eq!(gateway_error(&r).0, "VerificationFailed", "{bad}");
    }
    s.close().await;
}

/// RR1-C9 (R3, R8): a malformed result with a missing member and a concurrent session end: one cancel{violation}, the
/// drain, then the well-formed result ends the run within the backstop and the session ends with no run response.
#[tokio::test(start_paused = true)]
async fn a_malformed_result_during_session_end_completes() {
    let (launch, mut cores) = cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.send(&json!({"type": "result", "execution": execution("failed", Value::Null,
        json!({"code": "ResourceLimitExceeded", "stage": "Running", "message": "m", "limit": {"observed": 1}}),
        "verified", json!([]))}))
        .await;
    assert_eq!(
        core.recv().await,
        Some(json!({"type": "cancel", "reason": "violation"}))
    );
    to.shutdown().await.unwrap();
    core.result(completed(json!(1), json!([]), json!([]))).await;
    assert_eq!(core.recv().await, None, "one cancel only");
    timeout(LONG, task).await.unwrap().unwrap();
    assert!(t0.elapsed() < Duration::from_secs(41));
    assert_eq!(cores.killed(), 0);
    assert!(
        rest(&mut from).await.iter().all(|r| r["id"] != 2),
        "no response to the run"
    );
}

/// RR1-C4, RR2-C4 (R8, R10): a failed exit observation is no proof of exit and no reason to kill early: the core is
/// terminated at the original backstop and the run gives CleanupFailed.
#[tokio::test(start_paused = true)]
async fn a_failed_exit_observation_is_not_exit() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.send(&json!({"type": "result", "execution": completed(json!(1), json!([]), json!([]))}))
        .await;
    core.observer_fails();
    core.to_gateway = duplex(1).0;
    let r = s.recv_within(LONG).await.unwrap();
    assert_eq!(
        t0.elapsed(),
        Duration::from_secs(41),
        "terminated at the original deadline"
    );
    assert_eq!(gateway_error(&r).0, "CleanupFailed", "{r}");
    assert_eq!(cores.killed(), 1);
    s.close().await;
}

#[path = "support/close.rs"]
mod close;
#[path = "support/common.rs"]
mod common;
#[path = "support/relay_harness.rs"]
mod harness;

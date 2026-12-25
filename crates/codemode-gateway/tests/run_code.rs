//! m2-run-code AC-3, AC-4, AC-6–AC-8, AC-13: `run_code` through the Gateway with a scripted core peer (in-memory relay
//! pipes), a scripted synth and the paused Tokio clock. Every script string is self-written and fixed here; the core
//! peer plays the core's side of the relay frames of spec R3.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use codemode_gateway::broker::{Principal, Registration};
use codemode_gateway::downstream::{Downstream, Launch};
use codemode_gateway::guard::SessionEnd;
use codemode_gateway::job::{FakeJob, JobError};
use codemode_gateway::pool::Pool;
use codemode_gateway::record::Record;
use codemode_gateway::result::{ORIGIN_KEY, RUN_KEY};
use codemode_gateway::run::{self, Core, CoreLaunch, Env, RunCtl};
use codemode_gateway::server;
use codemode_gateway::settings::{Host, Mode};
use codemode_gateway::start::HintResult;
use codemode_gateway::tools::SEARCH_USAGE;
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
const LONG: Duration = Duration::from_secs(90);
/// long-parallel-runs S6.
const SESSION_END: Duration = Duration::from_secs(16);

// ------------------------------------------------------------------ the scripted core peer

/// The core's ends of one relay: it reads the Gateway's frames and writes its own. The process "exits" when the peer
/// is dropped, after its `ended`, or when the Gateway terminates it; closing `to_gateway` alone is stdout EOF.
struct Peer {
    /// The run the frames this peer writes speak of: the last one it received.
    run: u64,
    from_gateway: DuplexStream,
    to_gateway: DuplexStream,
    exit: Option<oneshot::Sender<bool>>,
    /// The kill does not confirm the exit: only `exit` does.
    unkillable: Arc<AtomicBool>,
    /// Reports the release of the Gateway's reader adapter over this core's stdout: its drop, the last step of the
    /// reader's settlement.
    settled: Option<oneshot::Receiver<()>>,
    /// While held, the Gateway's flush of this core's stdin stays pending.
    flush: Hold,
}

/// Every core the Gateway starts, its starts and its terminations through the "child handle".
struct Cores {
    rx: mpsc::UnboundedReceiver<Peer>,
    starts: Arc<AtomicU32>,
    killed: Arc<AtomicU32>,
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

/// The core's stdin as the Gateway writes it: the peer gets the bytes at once, the flush waits while held, as a pipe
/// write that is not done does.
struct Stdin {
    inner: DuplexStream,
    flush: Hold,
}

impl AsyncWrite for Stdin {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.flush.failed.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        if self.flush.held.load(Ordering::SeqCst) {
            *self.flush.waker.lock().unwrap() = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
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
    let (s, k) = (starts.clone(), killed.clone());
    let launch = CoreLaunch::Pipes(Box::new(move || {
        s.fetch_add(1, Ordering::SeqCst);
        let (gateway_in, from_gateway) = duplex(buffer);
        let (to_gateway, gateway_out) = duplex(8 * MIB);
        let (exit, exited) = oneshot::channel();
        let (gone, settled) = oneshot::channel();
        let unkillable = Arc::new(AtomicBool::new(false));
        let stubborn = unkillable.clone();
        let flush = Hold::default();
        let stdin = Stdin {
            inner: gateway_in,
            flush: flush.clone(),
        };
        let _ = tx.send(Peer {
            run: 0,
            from_gateway,
            to_gateway,
            exit: Some(exit),
            unkillable,
            settled: Some(settled),
            flush,
        });
        let k = k.clone();
        let kill = Arc::new(Notify::new());
        let killed = kill.clone();
        Ok(Core {
            output: Box::new(Watched {
                inner: gateway_out,
                gone: Some(gone),
            }),
            input: Box::new(stdin),
            terminate: Box::new(move || {
                k.fetch_add(1, Ordering::SeqCst);
                kill.notify_one();
            }),
            // The peer gone is the process's exit; `false` sent is a failed exit observation.
            exit: Box::pin(async move {
                let mut exited = exited;
                tokio::select! {
                    seen = &mut exited => return seen.unwrap_or(true),
                    () = killed.notified() => {}
                }
                !stubborn.load(Ordering::SeqCst) || exited.await.unwrap_or(true)
            }),
        })
    }));
    (launch, Cores { rx, starts, killed })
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
}

impl Peer {
    /// The modeled process exit closes its stdout (an exited core has no writer left), and the Gateway's reader is then
    /// observed, by the adapter's own drop within a bound, to have let go of it.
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

    /// The exit observation fails (a wait error or a lost observer): no proof of exit.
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
        self.send(&json!({"type": "hello", "relay_version": 3, "ipc_version": 2}))
            .await;
    }

    /// hello, the Gateway's `open` frame (returned), then ready.
    async fn ready(&mut self) -> Value {
        self.hello().await;
        let open = self.recv().await.expect("open");
        assert_eq!(open["type"], "open", "{open}");
        self.send(&json!({"type": "ready"})).await;
        open
    }

    /// A ready core's first `run` frame.
    async fn open(&mut self) -> Value {
        self.ready().await;
        self.next_run().await
    }

    async fn next_run(&mut self) -> Value {
        let run = self.recv().await.expect("run");
        assert_eq!(run["type"], "run", "{run}");
        self.run = run["run"].as_u64().unwrap();
        run
    }

    async fn started(&mut self) {
        self.send(&json!({"type": "started", "run": self.run}))
            .await;
    }

    async fn tool_call(&mut self, call_id: u64, server: &str, tool: &str, args: Value) {
        self.send(
            &json!({"type": "tool_call", "run": self.run, "call_id": call_id, "server_id": server,
            "tool_id": tool, "arguments": args}),
        )
        .await;
    }

    async fn call(&mut self, call_id: u64, server: &str, tool: &str, args: Value) -> Value {
        self.tool_call(call_id, server, tool, args).await;
        let r = self.recv().await.expect("tool_result");
        assert_eq!(
            (&r["type"], &r["run"], &r["call_id"]),
            (&json!("tool_result"), &json!(self.run), &json!(call_id)),
            "{r}"
        );
        r["outcome"].clone()
    }

    async fn result(&mut self, execution: Value) {
        self.send(&json!({"type": "result", "run": self.run, "execution": execution}))
            .await;
    }

    /// The core's last frame, after which it exits.
    async fn ended(&mut self) {
        self.send(&json!({"type": "ended", "cleanup": "verified", "error": null}))
            .await;
        self.exit = None;
    }

    /// The Gateway said `stop` with `violation`: nothing else follows it.
    async fn violated(&mut self) {
        assert_eq!(
            self.recv().await,
            Some(json!({"type": "stop", "reason": "violation"}))
        );
    }
}

fn execution(status: &str, output: Value, error: Value, calls: Value) -> Value {
    json!({"run_id": RUN_ID, "status": status, "output": output, "error": error, "cleanup": "deferred", "calls": calls})
}

fn completed(value: Value, content: Value, calls: Value) -> Value {
    execution(
        "completed",
        json!({"value": value, "content": content}),
        Value::Null,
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

fn has_run(response: &Value) -> bool {
    response["result"]["structuredContent"]["codemode"]
        .get("run")
        .is_some()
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

// ------------------------------------------------------------------ results (R9)

/// AC-4, AC-6, AC-7, long-parallel-runs S7: the `open` frame (the announced pairs fixed from the settings plus the
/// reserved pairs), the `run` frame, one forwarded call and the R9 success form with the merged ledger, on both Host
/// revisions; the next run goes to the same core.
#[tokio::test(start_paused = true)]
async fn a_completed_run_returns_its_value_and_run_object() {
    for rev in [Rev::Legacy, Rev::Modern] {
        let (launch, mut cores) = cores();
        let mut s = g(rev, &["echo"], launch).await;
        let id = s
            .start_call("run_code", json!({"code": "g", "input": {"a": [1]}}))
            .await;
        let mut core = cores.next().await;
        let open = core.ready().await;
        assert_eq!(
            open,
            json!({"type": "open", "relay_version": 3, "announced": [
                {"server_id": "synth", "tool_id": "echo"},
                {"server_id": "__codemode__", "tool_id": "search_tools"},
                {"server_id": "__codemode__", "tool_id": "get_tool_definition"}]})
        );
        assert_eq!(
            core.next_run().await,
            json!({"type": "run", "run": 0, "code": "g", "input": {"a": [1]}, "timeout_seconds": 120})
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
            "content": [{"type": "text", "text": "{\"value\":{\"a\":\"x\",\"b\":1}}"}],
            "structuredContent": {"value": {"a": "x", "b": 1}},
            "_meta": {ORIGIN_KEY: "gateway", RUN_KEY: {
                "run_id": RUN_ID, "status": "completed", "cleanup": "deferred",
                "calls": [{"call_id": 0, "state": "response_received", "route": "tool", "server_id": "synth",
                    "tool_id": "echo", "metadata_sends": 0, "tool_sends": 1, "downstream_state": "response_received"}]}},
        });
        if rev == Rev::Modern {
            want["resultType"] = json!("complete");
        }
        assert_eq!(r["result"], want, "{rev:?}");
        // No input in the request means no input in run; the ready core takes it.
        s.start_call("run_code", json!({"code": "h"})).await;
        let run = core.next_run().await;
        assert!(run.get("input").is_none(), "{run}");
        assert_eq!(run["run"], 1);
        core.result(completed(json!(null), json!([]), json!([])))
            .await;
        assert_eq!(
            s.recv().await["result"]["structuredContent"]["value"],
            Value::Null
        );
        assert_eq!((cores.starts(), cores.killed()), (1, 0));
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
    let limit = json!({"kind": "code_bytes", "observed": 65537});
    let rows = [
        (
            execution(
                "rejected",
                Value::Null,
                json!({"code": "InvalidRequest", "stage": "Validated", "message": "m", "limit": limit}),
                json!([]),
            ),
            "InvalidRequest",
        ),
        (
            execution(
                "rejected",
                Value::Null,
                error("MissingCapability", "Probed"),
                json!([]),
            ),
            "MissingCapability",
        ),
        (
            execution(
                "timed_out",
                Value::Null,
                Value::Null,
                json!([call_entry(0, "cancel_requested")]),
            ),
            "Timeout",
        ),
        (
            execution("cancelled", Value::Null, Value::Null, json!([])),
            "Cancelled",
        ),
        (
            execution(
                "failed",
                Value::Null,
                error("RuntimeError", "Running"),
                json!([]),
            ),
            "RuntimeError",
        ),
        (
            execution(
                "failed",
                Value::Null,
                error("CleanupFailed", "Reaped"),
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
                json!([]),
            ),
            "ResourceLimitExceeded",
        ),
    ];
    for (exec, code) in rows {
        s.start_call("run_code", json!({"code": "g"})).await;
        core.next_run().await;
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
    }
    assert_eq!(cores.starts(), 1);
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
        json!({"code": "g", "timeout_seconds": 0}),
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

// ------------------------------------------------------------------ phases (relay 3)

/// AC-3: every fault before `ready` terminates the core through its handle, gives VerificationFailed without a run
/// object, and the Gateway writes no run frame.
#[tokio::test(start_paused = true)]
async fn pre_run_faults_terminate_the_core() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let hellos: [&[u8]; 8] = [
        br#"{"type":"hello","ipc_version":2}"#,
        br#"{"type":"hello","relay_version":2,"ipc_version":2}"#,
        br#"{"type":"hello","relay_version":"3","ipc_version":2}"#,
        br#"{"type":"hello","relay_version":3,"ipc_version":2,"x":1}"#,
        br#"{"type":"hello","relay_version":3,"relay_version":3,"ipc_version":2}"#,
        br#"{"type":"ready"}"#,
        br#"{"type":"started","run":0}"#,
        b"{",
    ];
    let mut n = 0;
    for hello in hellos {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.raw(hello).await;
        pre_run_refused(&mut s, &mut core, false).await;
        n += 1;
        assert_eq!(cores.killed(), n);
        core.exited().await;
    }
    // A frame right behind a good hello, before `ready`.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.hello().await;
    core.started().await;
    pre_run_refused(&mut s, &mut core, true).await;
    core.exited().await;
    // An oversize header, core exit before hello, and no `ready` within the 32 s preparation bound.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.header(1024 * 1024 + 64 * 1024 + 1).await;
    pre_run_refused(&mut s, &mut core, false).await;
    core.exited().await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.to_gateway = duplex(1).0;
    pre_run_refused(&mut s, &mut core, false).await;
    core.exited().await;
    for hello in [false, true] {
        let killed = cores.killed();
        let t0 = Instant::now();
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        if hello {
            core.hello().await;
        }
        pre_run_refused(&mut s, &mut core, hello).await;
        assert_eq!(t0.elapsed(), Duration::from_secs(32));
        assert_eq!(cores.killed(), killed + 1);
        core.exited().await;
    }
    assert_eq!(s.sent(), [0; 3]);
    s.close().await;
}

async fn pre_run_refused(s: &mut Session, core: &mut Peer, opened: bool) {
    let r = s.recv().await;
    assert!(is_state(&r, "VerificationFailed", None), "{r}");
    assert!(!has_run(&r), "{r}");
    while let Some(frame) = core.recv().await {
        // `open` answers a good hello; before one, nothing is written.
        assert!(opened && frame["type"] == "open", "not expected: {frame}");
    }
}

/// long-parallel-runs S7: a fault of a ready core's frames gets `stop` `violation` once, later frames are drained and
/// no `tool_call` is answered; every run of that core without a result fails with VerificationFailed, and a failed
/// result it still writes is that run's account.
#[tokio::test(start_paused = true)]
async fn active_faults_stop_the_core_and_fail_its_runs() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Modern, &["echo", "slow"], launch).await;
    // A malformed frame, then more frames drained, then a well-formed failed result.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.raw(b"not json").await;
    core.violated().await;
    core.raw(b"{}").await;
    core.started().await;
    core.tool_call(0, "synth", "echo", json!({})).await;
    core.result(execution(
        "failed",
        Value::Null,
        error("VerificationFailed", "Running"),
        json!([call_entry(0, "outcome_unknown")]),
    ))
    .await;
    let settled = core.take_settled();
    // The core ends and stays readable on its stdin: what the Gateway wrote after its one stop would show here.
    core.to_gateway = duplex(1).0;
    let _ = core
        .exit
        .take()
        .expect("the exit is reported once")
        .send(true);
    assert_eq!(core.recv().await, None, "no tool_result and no second stop");
    drop(core);
    let r = s.recv().await;
    assert_eq!(gateway_error(&r).0, "VerificationFailed");
    assert_eq!(
        r["result"]["structuredContent"]["codemode"]["run"]["calls"][0]["state"],
        "outcome_unknown"
    );
    assert_eq!(s.sent(), [0; 3]);
    released(settled).await;
    // Order faults.
    let call = |run: u64, id: u64| json!({"type": "tool_call", "run": run, "call_id": id, "server_id": "synth", "tool_id": "echo", "arguments": {}});
    let started = json!({"type": "started", "run": 0});
    let faults: Vec<Vec<Value>> = vec![
        vec![call(0, 0)],
        vec![started.clone(), started.clone()],
        vec![json!({"type": "started", "run": 1})],
        vec![json!({"type": "hello", "relay_version": 3, "ipc_version": 2})],
        vec![json!({"type": "ready"})],
        vec![started.clone(), call(0, 1)],
        vec![started.clone(), call(1, 0)],
        vec![
            json!({"type": "result", "run": 1, "execution": completed(json!(1), json!([]), json!([]))}),
        ],
        vec![json!({"type": "ended", "cleanup": "verified", "error": null})],
    ];
    for frames in faults {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        for f in &frames {
            core.send(f).await;
        }
        core.violated().await;
        let settled = core.take_settled();
        drop(core);
        let r = s.recv().await;
        assert_eq!(gateway_error(&r).0, "VerificationFailed", "{frames:?} {r}");
        released(settled).await;
    }
    // An oversize frame.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.header(1024 * 1024 + 64 * 1024 + 1).await;
    core.violated().await;
    let settled = core.take_settled();
    drop(core);
    assert_eq!(gateway_error(&s.recv().await).0, "VerificationFailed");
    released(settled).await;
    assert_eq!(cores.killed(), 0, "each core exited by itself");
    // A core that stays after `stop` is terminated.
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.raw(b"{}").await;
    core.violated().await;
    assert_eq!(gateway_error(&s.recv().await).0, "VerificationFailed");
    assert_eq!(cores.killed(), 1);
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
            core.call(i as u64, server, tool, json!({})).await,
            denied,
            "{server}/{tool}"
        );
    }
    // The fifth entry is a call the core refused by itself: the Gateway never saw it.
    let calls: Vec<Value> = (0..5).map(|i| call_entry(i, "not_dispatched")).collect();
    core.result(completed(json!(1), json!([]), json!(calls)))
        .await;
    let r = s.recv().await;
    let calls = &r["result"]["structuredContent"]["codemode"]["run"]["calls"];
    assert_eq!(
        calls[4],
        json!({"call_id": 4, "state": "not_dispatched", "route": "none", "metadata_sends": 0, "tool_sends": 0})
    );
    assert_eq!(calls[0]["route"], "tool");
    assert_eq!(calls[0]["downstream_state"], "not_dispatched");
    assert_eq!(calls[2]["route"], "discovery");
    assert!(calls[2].get("downstream_state").is_none());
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
    let open = core.ready().await;
    assert_eq!(open["announced"].as_array().unwrap().len(), 4098);
    core.next_run().await;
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

/// short-tool-text S6, S10, S11: in-code search and definition give the §10.4 results, a search naming its failed and
/// its pending server in `incomplete` and giving each item's declaration; a denied describe is the isError result
/// (returned, not thrown), and discovery sends count as metadata sends.
#[tokio::test(start_paused = true)]
async fn in_code_discovery_gives_the_defined_result() {
    // `broken` fails its listing and `wait` never answers it.
    let launch = || {
        scripted_by(|server, m| {
            match (server, m["method"].as_str()) {
            ("synth", Some("tools/list")) => vec![tools_reply(
                m,
                &json!([tool("echo"), tool("forge"), tool("slow")]),
            )],
            ("broken", Some("tools/list")) => vec![
                json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": "failing"}})
                    .to_string(),
            ],
            _ => vec![],
        }
        })
    };
    let found = |value: Value| {
        json!({"content": [{"type": "text", "text": value.to_string()}], "isError": false,
            "structuredContent": value})
    };
    let refused = |code: &str| {
        let message = codemode_gateway::result::message(
            codemode_gateway::record::Code::from_name(code).unwrap(),
        );
        json!({"content": [{"type": "text", "text": message}], "isError": true,
            "structuredContent": {"codemode": {"error": code}}, "_meta": {ORIGIN_KEY: "gateway"}})
    };
    let usage = json!({"codemode": {"error": "InvalidRequest", "message": SEARCH_USAGE}});
    let search_refused = json!({"content": [{"type": "text", "text": usage.to_string()}], "isError": true,
        "structuredContent": usage, "_meta": {ORIGIN_KEY: "gateway"}});
    let ts = "type Input = { \"message\"?: string };";
    let item = |name: &str| json!({"server_id": "synth", "tool_id": name, "description": format!("{name} tool"), "ts": ts});
    let page = found(json!({"items": [item("echo"), item("slow")],
        "incomplete": {"broken": "unavailable: DownstreamError", "wait": "pending"}}));
    let definition = found(
        json!({"server_id": "synth", "tool_id": "echo", "description": "echo tool",
        "input_schema": {"type": "object", "properties": {"message": {"type": "string"}}},
        "ts": format!("/**\n * echo tool\n */\n{ts}")}),
    );
    let ops = [
        ("search_tools", json!({"query": "o"}), page.clone()),
        (
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "echo"}),
            definition,
        ),
        (
            "get_tool_definition",
            json!({"server_id": "synth", "tool_id": "forge"}),
            refused("AuthorizationDenied"),
        ),
        (
            "search_tools",
            json!({"query": "q".repeat(257)}),
            search_refused,
        ),
        ("search_tools", json!({"query": ""}), page.clone()),
        ("search_tools", json!({"query": "synth o"}), page),
    ];
    for rev in [Rev::Legacy, Rev::Modern] {
        let (core_launch, mut cores) = cores();
        let registration = registration_of(&[
            ("broken", &["echo"]),
            ("synth", &["echo", "slow"]),
            ("wait", &["echo"]),
        ]);
        let mut s = session(Mode::G, rev, registration, launch(), core_launch).await;
        // The sweep has passed the two first servers and waits for the third's list.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let before = s.sent();
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        for (i, (name, args, want)) in ops.iter().enumerate() {
            let outcome = core
                .call(i as u64, "__codemode__", name, args.clone())
                .await;
            assert_eq!(
                outcome,
                json!({"status": "response_received", "result": want}),
                "{rev:?} {name}"
            );
        }
        let calls: Vec<Value> = (0..6).map(|i| call_entry(i, "response_received")).collect();
        core.result(completed(json!(0), json!([]), json!(calls)))
            .await;
        let r = s.recv().await;
        let calls = &r["result"]["_meta"][RUN_KEY]["calls"];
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
                (json!(0), json!(0)),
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
/// result with its code, with the send counted.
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
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let outcome = core
        .call(0, "__codemode__", "get_tool_definition", args)
        .await;
    let message =
        codemode_gateway::result::message(codemode_gateway::record::Code::DownstreamError);
    assert_eq!(
        outcome,
        json!({"status": "response_received", "result": {"content": [{"type": "text", "text": message}],
            "isError": true, "structuredContent": {"codemode": {"error": "DownstreamError"}},
            "_meta": {ORIGIN_KEY: "gateway"}}})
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
        r["result"]["_meta"][RUN_KEY]["calls"][0]["metadata_sends"],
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
    let want = json!({"incomplete": {"b": "unavailable: DownstreamError"},
        "items": [{"server_id": "a", "tool_id": "echo", "description": "echo tool",
            "ts": "type Input = { \"message\"?: string };"}]});
    assert_eq!(found["result"]["structuredContent"], want, "{found}");
    assert_eq!(
        found["result"]["content"][0]["text"],
        want.to_string(),
        "{found}"
    );
    peer.result(completed(
        json!(0),
        json!([]),
        json!([call_entry(0, "response_received")]),
    ))
    .await;
    let r = s.recv().await;
    assert_eq!(r["result"]["_meta"][RUN_KEY]["status"], "completed", "{r}");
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
    s.start_call("run_code", json!({"code": "g", "timeout_seconds": 20}))
        .await;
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
/// short-tool-text AC7, through the parse of the downstream line: a 16-digit fraction reaches the Host result as the
/// server wrote it, and a text that says more than its sibling shows stays beside it.
#[tokio::test(start_paused = true)]
async fn numbers_of_a_downstream_reply_reach_the_host_as_written() {
    // The tool; its structuredContent and its text block as the server writes them; whether the text leaves.
    const ROWS: [(&str, &str, &str, bool); 6] = [
        (
            "roundtrip",
            r#"{"n":0.9149486631096431}"#,
            r#"{"n":0.9149486631096431}"#,
            true,
        ),
        (
            "long",
            r#"{"n":0.1000000000000000001}"#,
            r#"{"n":0.1000000000000000001}"#,
            false,
        ),
        (
            "rounding",
            r#"{"n":1.0000000000000001}"#,
            r#"{"n":1.0000000000000001}"#,
            false,
        ),
        (
            "integer",
            r#"{"n":18446744073709551617}"#,
            r#"{"n":18446744073709551617}"#,
            false,
        ),
        (
            "escaped",
            r#"{"s":"\"","n":0.1000000000000000001}"#,
            r#"{"s":"\"","n":0.1000000000000000001}"#,
            false,
        ),
        ("duplicate", r#"{"n":2}"#, r#"{"n":1,"n":2}"#, false),
    ];
    let block = |text: &str| json!({"type": "text", "text": text});
    let synth = scripted(move |m| {
        match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(m, &json!(ROWS.map(|row| tool(row.0))))],
        Some("tools/call") => ROWS
            .iter()
            .filter(|row| m["params"]["name"] == row.0)
            .map(|&(_, structured, text, _)| {
                // Written by hand: a reply built as a Value would not keep the server's digits.
                format!(
                    r#"{{"jsonrpc":"2.0","id":{},"result":{{"content":[{}],"structuredContent":{structured}}}}}"#,
                    m["id"],
                    block(text)
                )
            })
            .collect(),
        _ => vec![],
    }
    });
    let allow = ROWS.map(|row| row.0);
    let (launch, mut cores) = cores();
    let mut s = session(Mode::G, Rev::Modern, registration(&allow), synth, launch).await;
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let (mut replies, mut calls) = (Vec::new(), Vec::new());
    for (id, row) in (0..).zip(ROWS) {
        let outcome = core.call(id, "synth", row.0, json!({})).await;
        replies.push(outcome["result"].clone());
        calls.push(call_entry(id, "response_received"));
    }
    core.result(completed(json!(replies), json!([]), json!(calls)))
        .await;
    let line = s.recv_line().await;
    let sent = r#""structuredContent":{"n":0.9149486631096431}"#;
    assert!(line.contains(sent), "{line}");
    let r: Value = serde_json::from_str(&line).unwrap();
    let value = &r["result"]["structuredContent"]["value"];
    let wrong: Vec<&str> = ROWS
        .iter()
        .enumerate()
        .filter(|&(i, &(_, _, text, leaves))| {
            let want = if leaves {
                json!([])
            } else {
                json!([block(text)])
            };
            value[i]["content"] != want
        })
        .map(|(_, row)| row.0)
        .collect();
    assert_eq!(wrong, Vec::<&str>::new(), "{line}");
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
        s.start_call("run_code", json!({"code": "g", "timeout_seconds": 20}))
            .await;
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
    for (id, call) in r["result"]["_meta"][RUN_KEY]["calls"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        assert_eq!(call["downstream_state"], "response_received", "call {id}");
    }
    assert_eq!(cores.killed(), 0, "no violation, no termination");
    s.start_call("run_code", json!({"code": "g"})).await;
    core.next_run().await; // no cancel frame came before it
    s.close().await;
}

/// AC-7, AC-8: discovery send exhaustion (endless pagination) and receive overflow give the Gateway result with
/// codemode.limit; the sends made stay within the run's 160. A definition reads the live listing (a search reads only
/// the catalog, server-scale S6), so it is the route that meets both limits.
#[tokio::test(start_paused = true)]
async fn discovery_limits_in_code() {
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
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    // A run has its own send budget (long-parallel-runs S2).
    let message =
        codemode_gateway::result::message(codemode_gateway::record::Code::ResourceLimitExceeded);
    let want = json!({"content": [{"type": "text", "text": message}], "isError": true,
        "structuredContent": {"codemode": {"error": "ResourceLimitExceeded",
            "limit": {"kind": "downstream_sends", "observed": 161}}},
        "_meta": {ORIGIN_KEY: "gateway"}});
    assert_eq!(
        core.call(0, "__codemode__", "get_tool_definition", definition.clone())
            .await,
        json!({"status": "response_received", "result": want})
    );
    core.result(completed(
        json!(0),
        json!([]),
        json!([call_entry(0, "response_received")]),
    ))
    .await;
    // Counted per call: catalog collection lists beside a run (long-parallel-runs S4).
    let r = s.recv().await;
    let call = &r["result"]["_meta"][RUN_KEY]["calls"][0];
    assert!(call["metadata_sends"].as_u64().unwrap() <= 160, "{r}");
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
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    let outcome = core
        .call(0, "__codemode__", "get_tool_definition", definition.clone())
        .await;
    let limit = &outcome["result"]["structuredContent"]["codemode"]["limit"];
    assert_eq!(limit["kind"], "downstream_receive_bytes");
    assert!(limit["observed"].as_u64().unwrap() > MIB as u64);
    assert_eq!(
        outcome["result"]["structuredContent"]["codemode"]["error"],
        "ResourceLimitExceeded"
    );
    core.result(completed(json!(0), json!([]), json!([]))).await;
    s.recv().await;
    s.close().await;
}

// ------------------------------------------------------------------ lifecycle

/// AC-13, long-parallel-runs S4: a Host cancel during an in-flight downstream call sends the synth cancel and one
/// `cancel` of that run; the request gets no response, and no other request waits for the run's result.
#[tokio::test(start_paused = true)]
async fn host_cancel_sends_cancel_user_for_its_run() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["slow"], launch).await;
    let id = s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.tool_call(0, "synth", "slow", json!({})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}})).await;
    assert_eq!(
        core.recv().await,
        Some(json!({"type": "cancel", "run": 0, "reason": "user"}))
    );
    assert_eq!(s.sent()[2], 1, "the in-flight call's cancel went to synth");
    let list = s.id();
    s.send(&json!({"jsonrpc": "2.0", "id": list, "method": "tools/list", "params": {}}))
        .await;
    assert_eq!(s.recv().await["id"], json!(list));
    core.result(execution(
        "cancelled",
        Value::Null,
        Value::Null,
        json!([call_entry(0, "cancel_requested")]),
    ))
    .await;
    // The next run goes to the same core, and nothing answered the cancelled one.
    let next = s.start_call("run_code", json!({"code": "h"})).await;
    core.next_run().await;
    core.result(completed(json!(1), json!([]), json!([]))).await;
    assert_eq!(s.recv().await["id"], json!(next));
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
    start_run_for(to, from, 120).await
}

async fn start_run_for(
    to: &mut DuplexStream,
    from: &mut BufReader<DuplexStream>,
    timeout_seconds: u64,
) -> Instant {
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
    line(to, run_line(2, timeout_seconds)).await;
    t0
}

fn run_line(id: u64, timeout_seconds: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "run_code",
        "arguments": {"code": "g", "timeout_seconds": timeout_seconds}}})
}

fn stop_frame(reason: &str) -> Value {
    json!({"type": "stop", "reason": reason})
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

/// R8, S4: a console event ends the session through the same control as Host EOF: each core gets `stop` `shutdown`
/// at once, its `ended` is waited for, and the run gets no response.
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
        Some(json!({"type": "stop", "reason": "shutdown"}))
    );
    core.ended().await;
    let (end, record) = timeout(LONG, task).await.unwrap().unwrap();
    assert_eq!(end, SessionEnd::Console);
    assert_eq!((cores.killed(), record.codes.cancelled), (0, 1));
    drop(to);
    assert!(
        rest(&mut from).await.iter().all(|r| r["id"] != 2),
        "no response to the run"
    );
}

/// long-parallel-runs S6: a session-ending event stops every core and ends the session within 16 s, with no response
/// to a run. A core that answers `ended` after the 11 s its cleanup may take is not killed; a silent one is (the old
/// scenario (d)), and its run is then a cleanup failure and not a cancel.
#[tokio::test(start_paused = true)]
async fn session_end_stops_the_cores_within_sixteen_seconds() {
    for (host_error, silent) in [(false, false), (false, true), (true, true)] {
        let (launch, mut cores) = cores();
        let (task, mut to, mut from) = served(launch);
        let t0 = start_run(&mut to, &mut from).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        sleep_until(t0 + Duration::from_secs(40)).await;
        let signal = Instant::now();
        if host_error {
            line(&mut to, json!({"jsonrpc": "2.0", "id": 99, "result": {}})).await;
        } else {
            to.shutdown().await.unwrap();
        }
        assert_eq!(core.recv().await, Some(stop_frame("shutdown")));
        assert_eq!(signal.elapsed(), Duration::ZERO, "stop goes at once");
        if silent {
            sleep_until(signal + Duration::from_millis(11_999)).await;
            assert_eq!(cores.killed(), 0, "not before its cleanup time");
            sleep_until(signal + Duration::from_millis(12_001)).await;
            assert_eq!(cores.killed(), 1);
        } else {
            sleep_until(signal + Duration::from_secs(11)).await;
            core.ended().await;
        }
        let record = timeout(LONG, task).await.unwrap().unwrap();
        assert!(signal.elapsed() <= SESSION_END, "{:?}", signal.elapsed());
        assert_eq!(cores.killed(), u32::from(silent));
        assert_eq!(
            (record.codes.cancelled, record.codes.cleanup_failed),
            (u64::from(!silent), u64::from(silent))
        );
        assert!(rest(&mut from).await.iter().all(|r| r["id"] != json!(2)));
    }
}

/// S6, S5: with 64 runs open, or with runs waiting for a Worker that is still starting, each core gets `stop` and its
/// cleanup time and the runs are cancelled. A core that was never told to open has no Worker and is killed at once.
#[tokio::test(start_paused = true)]
async fn session_end_with_every_place_taken_or_runs_waiting() {
    for waiting in [0u32, 8] {
        let (launch, mut cores) = cores();
        let (task, mut to, mut from) = served(launch);
        start_run(&mut to, &mut from).await;
        for id in 3..66 {
            line(&mut to, run_line(id, 120)).await;
        }
        let mut open = Vec::new();
        for _ in 0..8 - waiting / 8 {
            let mut core = cores.next().await;
            core.ready().await;
            scripts(&mut core, 8).await;
            for run in 0..8 {
                core.run = run;
                core.started().await;
            }
            open.push(core);
        }
        let _starting = match waiting {
            0 => None,
            _ => Some(cores.next().await),
        };
        tokio::time::sleep(Duration::from_secs(1)).await;
        let signal = Instant::now();
        to.shutdown().await.unwrap();
        for core in &mut open {
            assert_eq!(core.recv().await, Some(stop_frame("shutdown")));
        }
        assert_eq!(signal.elapsed(), Duration::ZERO, "every core at once");
        sleep_until(signal + Duration::from_secs(11)).await;
        for core in &mut open {
            core.ended().await;
        }
        let record = timeout(LONG, task).await.unwrap().unwrap();
        assert!(signal.elapsed() <= SESSION_END, "{:?}", signal.elapsed());
        assert_eq!(cores.killed(), waiting / 8, "{waiting}");
        assert_eq!(
            (record.codes.cancelled, record.codes.cleanup_failed),
            (64, 0),
            "{waiting}"
        );
    }
}

/// S6: a core 31 s into its start gets the session's bound, not the rest of its preparation, beside an idle core.
#[tokio::test(start_paused = true)]
async fn session_end_gives_a_starting_and_an_idle_core_their_cleanup() {
    let (launch, mut cores) = cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    for id in 3..11 {
        line(&mut to, run_line(id, 120)).await;
    }
    let mut idle = cores.next().await;
    idle.ready().await;
    let mut starting = cores.next().await;
    starting.hello().await;
    assert_eq!(starting.recv().await.expect("open")["type"], "open");
    scripts(&mut idle, 8).await;
    for run in 0..9 {
        if run == 8 {
            idle.next_run().await;
        }
        idle.run = run;
        idle.started().await;
        idle.result(completed(json!(run), json!([]), json!([])))
            .await;
    }
    let mut answered = String::new();
    for _ in 0..9 {
        from.read_line(&mut answered).await.unwrap();
    }
    sleep_until(t0 + Duration::from_secs(31)).await;
    let signal = Instant::now();
    to.shutdown().await.unwrap();
    for core in [&mut idle, &mut starting] {
        assert_eq!(core.recv().await, Some(stop_frame("shutdown")));
    }
    sleep_until(signal + Duration::from_secs(11)).await;
    idle.ended().await;
    starting
        .send(&json!({"type": "ended", "cleanup": "verified",
            "error": error("WorkerTerminated", "Bootstrapping")}))
        .await;
    starting.exit = None;
    let record = timeout(LONG, task).await.unwrap().unwrap();
    assert!(signal.elapsed() <= SESSION_END, "{:?}", signal.elapsed());
    assert_eq!(cores.killed(), 0);
    assert_eq!(
        (record.codes.cancelled, record.codes.cleanup_failed),
        (0, 0)
    );
}

/// S6: the backstop of a run (10 s to `started`, T + 10 s, `cancel` + 10 s) does not cut the cleanup of a session end.
#[tokio::test(start_paused = true)]
async fn a_runs_backstop_does_not_cut_the_cleanup_of_a_session_end() {
    for (started, cancelled) in [(false, false), (true, false), (false, true), (true, true)] {
        let (launch, mut cores) = cores();
        let (task, mut to, mut from) = served(launch);
        let t0 = start_run_for(&mut to, &mut from, 1).await;
        let mut core = cores.next().await;
        core.open().await;
        if started {
            core.started().await;
        }
        if cancelled {
            sleep_until(t0 + Duration::from_secs(3)).await;
            line(
                &mut to,
                json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                "params": {"requestId": 2}}),
            )
            .await;
            assert_eq!(core.recv().await.expect("cancel")["type"], "cancel");
        }
        sleep_until(t0 + Duration::from_secs(8)).await;
        let signal = Instant::now();
        to.shutdown().await.unwrap();
        assert_eq!(core.recv().await, Some(stop_frame("shutdown")));
        sleep_until(signal + Duration::from_secs(11)).await;
        assert_eq!(cores.killed(), 0, "{started} {cancelled}");
        core.ended().await;
        let record = timeout(LONG, task).await.unwrap().unwrap();
        assert_eq!(record.codes.cleanup_failed, 0, "{started} {cancelled}");
    }
}

/// S6: a Host that goes without a word and a core that neither answers nor lets its exit be confirmed do not hold the
/// Gateway past the bound, and the record still says what happened.
#[tokio::test(start_paused = true)]
async fn session_end_ends_in_time_when_the_host_and_a_core_are_gone_silent() {
    let (launch, mut cores) = cores();
    let (task, mut to, mut from) = served(launch);
    start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.unkillable.store(true, Ordering::SeqCst);
    core.open().await;
    core.started().await;
    let signal = Instant::now();
    drop((to, from));
    let record = timeout(LONG, task).await.unwrap().unwrap();
    assert!(signal.elapsed() <= SESSION_END, "{:?}", signal.elapsed());
    assert_eq!(cores.killed(), 1);
    assert_eq!(
        (record.codes.cancelled, record.codes.cleanup_failed),
        (0, 1)
    );
}

/// S5: the verdict of a Worker's end stays in the counters: once for a core whose runs had their results, and as each
/// open run's own code, never as a cancel.
#[tokio::test(start_paused = true)]
async fn a_cleanup_that_was_not_verified_reaches_the_record() {
    for (verdict, open, counted) in [
        ("verified", false, 0),
        ("failed", false, 1),
        ("unknown", false, 1),
        ("failed", true, 1),
    ] {
        let (launch, mut cores) = cores();
        let (task, mut to, mut from) = served(launch);
        start_run(&mut to, &mut from).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        let ended = json!({"type": "ended", "cleanup": verdict, "error": null});
        if open {
            to.shutdown().await.unwrap();
            assert_eq!(core.recv().await, Some(stop_frame("shutdown")));
        } else {
            core.result(completed(json!(1), json!([]), json!([]))).await;
            let mut answered = String::new();
            from.read_line(&mut answered).await.unwrap();
            // The run succeeds with no claim about the Worker's end.
            let answered: Value = serde_json::from_str(&answered).unwrap();
            assert!(answered["result"].get("isError").is_none(), "{answered}");
            assert_eq!(answered["result"]["_meta"][RUN_KEY]["cleanup"], "deferred");
            core.send(&json!({"type": "closing", "reason": "age"}))
                .await;
        }
        core.send(&ended).await;
        core.exit = None;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = to.shutdown().await;
        let record = timeout(LONG, task).await.unwrap().unwrap();
        assert_eq!(
            (record.codes.cancelled, record.codes.cleanup_failed),
            (0, counted),
            "{verdict} {open}"
        );
    }
}

/// S6: a violating core gets the time of its cleanup, and so does one whose stdin no longer takes frames.
#[tokio::test(start_paused = true)]
async fn a_violating_or_deaf_core_gets_its_cleanup_time() {
    for deaf in [false, true] {
        let (launch, mut cores) = cores();
        let mut s = g(Rev::Legacy, &["echo"], launch).await;
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        if deaf {
            core.from_gateway = duplex(1).0;
            core.tool_call(0, "synth", "echo", json!({})).await;
        } else {
            core.started().await;
            core.violated().await;
        }
        tokio::time::sleep(Duration::from_secs(11)).await;
        assert_eq!(cores.killed(), 0, "deaf {deaf}");
        if deaf {
            core.result(execution("failed", Value::Null, Value::Null, json!([])))
                .await;
            core.send(&json!({"type": "closing", "reason": "failed"}))
                .await;
        }
        core.ended().await;
        s.recv().await;
        assert_eq!(cores.killed(), 0, "deaf {deaf}");
        s.close().await;
    }
}

/// S6: at T = 1, the default and 3600 a run's backstops are 10 s from `run` to `started`, the script's time plus 10 s
/// from `started`, and 10 s after its `cancel`, which never moves the end later; past one the core is broken: it is
/// terminated and its run fails with CleanupFailed. A downstream call ends with the script's time.
#[tokio::test(start_paused = true)]
async fn the_backstops_break_a_silent_core() {
    for timeout_seconds in [Some(1u64), None, Some(3600)] {
        let t = timeout_seconds.unwrap_or(120);
        let secs = Duration::from_secs;
        let half = Duration::from_millis(500);
        // Whether `started` came, when the Host cancels and when the core is broken.
        for (started, cancel, after) in [
            (false, None, secs(10)),
            (true, None, secs(t + 10)),
            (true, Some(half), secs(10) + half),
            (true, Some(secs(t + 5)), secs(t + 10)),
        ] {
            let case = format!("T {t}, started {started}, cancel {cancel:?}");
            let (launch, mut cores) = cores();
            let mut s = g(Rev::Legacy, &["slow"], launch).await;
            let t0 = Instant::now();
            let mut args = json!({"code": "g"});
            if let Some(t) = timeout_seconds {
                args["timeout_seconds"] = json!(t);
            }
            let id = s.start_call("run_code", args).await;
            let mut core = cores.next().await;
            assert_eq!(core.open().await["timeout_seconds"], t, "{case}");
            if started {
                core.started().await;
            }
            if let Some(at) = cancel {
                sleep_until(t0 + at).await;
                s.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}))
                    .await;
            } else if started {
                core.tool_call(0, "synth", "slow", json!({})).await;
                sleep_until(t0 + secs(t) - half).await;
                let result = core.recv().await.expect("tool_result");
                let outcome = &result["outcome"];
                assert_eq!(outcome["status"], "outcome_unknown", "{case}: {outcome}");
                assert_eq!(t0.elapsed(), secs(t), "{case}: the script's time");
            }
            sleep_until(t0 + after - Duration::from_millis(1)).await;
            assert_eq!(cores.killed(), 0, "{case}");
            sleep_until(t0 + after + Duration::from_millis(1)).await;
            assert_eq!(cores.killed(), 1, "{case}");
            if cancel.is_none() {
                let r = s.recv().await;
                assert!(is_state(&r, "CleanupFailed", None), "{case}: {r}");
                let run = &r["result"]["structuredContent"]["codemode"]["run"];
                assert_eq!(
                    (&run["status"], &run["cleanup"]),
                    (&json!("failed"), &json!("unknown"))
                );
            }
            s.close().await;
        }
    }
}

/// S5: a core that exits or closes its stdout fails its runs at once, their sent calls `outcome_unknown`; one that does
/// not exit is terminated after the drain bound. A result already received stands.
#[tokio::test(start_paused = true)]
async fn a_dead_core_fails_its_runs_at_once() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["slow"], launch).await;
    let t0 = Instant::now();
    s.start_call("run_code", json!({"code": "g"})).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.tool_call(0, "synth", "slow", json!({})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    core.to_gateway = duplex(1).0;
    let r = s.recv().await;
    assert_eq!(t0.elapsed(), Duration::from_millis(100));
    assert_eq!(gateway_error(&r).0, "CleanupFailed", "{r}");
    let call = &r["result"]["structuredContent"]["codemode"]["run"]["calls"][0];
    assert_eq!(
        (&call["state"], &call["tool_sends"]),
        (&json!("outcome_unknown"), &json!(1)),
        "{r}"
    );
    // The drain leaves a core the time of its cleanup (S6).
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(cores.killed(), 0, "not killed in its cleanup");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!((cores.killed(), s.sent()[1]), (1, 1), "no retry");

    for observer_fails in [false, true] {
        let killed = cores.killed();
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.result(completed(json!(1), json!([]), json!([]))).await;
        if observer_fails {
            core.observer_fails();
        }
        core.to_gateway = duplex(1).0;
        let r = s.recv().await;
        assert_eq!(r["result"]["structuredContent"]["value"], 1, "{r}");
        tokio::time::sleep(Duration::from_secs(13)).await;
        assert_eq!(
            cores.killed(),
            killed + 1,
            "closed stdout is not process exit"
        );
    }
    s.close().await;
}

/// C8, C11: the pool keeps the core's `ipc_version` as diagnostic state (compared with nothing; a different value is
/// accepted) and logs its verdict on each core frame it reads.
#[tokio::test(start_paused = true)]
async fn the_pool_keeps_ipc_version_and_frame_verdicts() {
    let (launch, mut cores) = cores();
    let registration = registration(&["echo"]);
    let principal = Principal { mode: Mode::G };
    let pool = Arc::new(Pool::new(launch));
    let env = Env {
        downstream: Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(Ok(()))),
            synth(),
        )),
        registration,
        principal,
        core: pool.clone(),
    };
    let ctl = Arc::new(RunCtl::default());
    let run = tokio::spawn(run::run(env, "g".into(), false, json!(1), ctl));
    let mut core = cores.next().await;
    core.send(&json!({"type": "hello", "relay_version": 3, "ipc_version": 7}))
        .await;
    core.recv().await.unwrap();
    core.send(&json!({"type": "ready"})).await;
    core.next_run().await;
    core.started().await;
    core.started().await;
    core.violated().await;
    core.result(execution("failed", Value::Null, Value::Null, json!([])))
        .await;
    drop(core);
    run.await.unwrap();
    assert_eq!(pool.ipc_version(), Some(7));
    assert_eq!(
        pool.verdicts(),
        ["accept", "accept", "accept", "violation", "accept"]
    );
}

// ------------------------------------------------------------------ review regressions (S3 review C1, C3, C9)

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
    core.tool_call(0, "synth", "slow", json!({})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.sent()[1], 1, "the call was sent");
    core.result(execution(
        "timed_out",
        Value::Null,
        Value::Null,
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
    s.start_call("run_code", json!({"code": "g"})).await;
    core.next_run().await; // no synthetic tool_result came before it
    s.close().await;
}

/// C3 (R8): a core that stops reading its stdin cannot hold a run past its backstop: before `ready` the preparation
/// bound, after the `run` frame's first byte the 10 s to `started`.
#[tokio::test(start_paused = true)]
async fn a_core_that_stops_reading_meets_a_backstop() {
    for (ready, after) in [(false, 32), (true, 10)] {
        let (launch, mut cores) = cores_with(64);
        let mut s = g(Rev::Legacy, &["echo"], launch).await;
        let t0 = Instant::now();
        s.start_call("run_code", json!({"code": "g".repeat(100)}))
            .await;
        let mut core = cores.next().await;
        if ready {
            core.ready().await;
        } else {
            core.hello().await;
        }
        let r = s.recv_within(LONG).await.expect("a result by the backstop");
        assert_eq!(t0.elapsed(), Duration::from_secs(after), "{r}");
        assert_eq!(has_run(&r), ready, "{r}");
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(cores.killed(), 1);
        s.close().await;
    }
}

/// C9 (R3, R4): a result outside the closed ErrorBody and content rules is a violation: cancel{violation}, drained, and
/// the later well-formed result gives VerificationFailed.
#[tokio::test(start_paused = true)]
async fn malformed_results_are_violations() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["echo"], launch).await;
    let failed = |e: Value| execution("failed", Value::Null, e, json!([]));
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
        // long-parallel-runs S7: a Worker that lives on reports no verified cleanup.
        json!({"run_id": RUN_ID, "status": "completed", "output": {"value": 1, "content": []}, "error": null,
            "cleanup": "verified", "calls": []}),
    ];
    for bad in bad {
        s.start_call("run_code", json!({"code": "g"})).await;
        let mut core = cores.next().await;
        core.open().await;
        core.started().await;
        core.result(bad.clone()).await;
        core.violated().await;
        core.result(completed(json!(1), json!([]), json!([]))).await;
        drop(core);
        let r = s.recv().await;
        assert_eq!(gateway_error(&r).0, "VerificationFailed", "{bad}");
    }
    s.close().await;
}

/// RR1-C9 (R3, R8): a malformed result with a missing member and a concurrent session end: one `stop`, the drain, and
/// the session ends with no run response.
#[tokio::test(start_paused = true)]
async fn a_malformed_result_during_session_end_completes() {
    let (launch, mut cores) = cores();
    let (task, mut to, mut from) = served(launch);
    let t0 = start_run(&mut to, &mut from).await;
    let mut core = cores.next().await;
    core.open().await;
    core.started().await;
    core.result(execution("failed", Value::Null,
        json!({"code": "ResourceLimitExceeded", "stage": "Running", "message": "m", "limit": {"observed": 1}}),
        json!([])))
    .await;
    core.violated().await;
    to.shutdown().await.unwrap();
    core.result(completed(json!(1), json!([]), json!([]))).await;
    core.exit = None;
    core.to_gateway = duplex(1).0;
    assert_eq!(core.recv().await, None, "one stop only");
    timeout(LONG, task).await.unwrap().unwrap();
    assert!(t0.elapsed() <= Duration::from_secs(5));
    assert_eq!(cores.killed(), 0);
    assert!(
        rest(&mut from).await.iter().all(|r| r["id"] != 2),
        "no response to the run"
    );
}

// ------------------------------------------------------------------ places and Workers (long-parallel-runs S4)

/// While `held`, the run's task hears and times nothing, or a core's flush stays pending.
#[derive(Clone, Default)]
struct Hold {
    held: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
    /// A core's flush fails from now on.
    failed: Arc<AtomicBool>,
}

impl Hold {
    fn hold(&self) {
        self.held.store(true, Ordering::SeqCst);
    }

    fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::SeqCst);
        self.release();
    }
}

struct Places {
    env: Env,
    cores: Cores,
}

type Answer = tokio::task::JoinHandle<rmcp::model::CallToolResult>;

fn places_with(allow: &[&str], synth: Launch) -> Places {
    let (launch, cores) = cores();
    let registration = registration(allow);
    let principal = Principal { mode: Mode::G };
    let env = Env {
        downstream: Arc::new(Downstream::new(
            registration.clone(),
            principal,
            Arc::new(FakeJob(Ok(()))),
            synth,
        )),
        registration,
        principal,
        core: Arc::new(Pool::new(launch)),
    };
    Places { env, cores }
}

fn places() -> Places {
    places_with(&["echo", "slow"], synth())
}

impl Places {
    /// Sends one run into the pool, without the guard's admission, and lets it reach the queue.
    async fn start(&self, code: &str) -> (Arc<RunCtl>, Answer) {
        let env = Env {
            downstream: self.env.downstream.clone(),
            registration: self.env.registration.clone(),
            principal: self.env.principal,
            core: self.env.core.clone(),
        };
        let ctl = Arc::new(RunCtl::default());
        let mut args = codemode_gateway::tools::RunArgs::from(code);
        args.timeout_seconds = 3600;
        let answer = tokio::spawn(run::run(env, args, false, json!(1), ctl.clone()));
        tokio::time::sleep(Duration::from_millis(1)).await;
        (ctl, answer)
    }

    /// As [`Self::start`], with a handle that keeps the run's task from being polled.
    async fn start_held(&self, code: &str) -> (Arc<RunCtl>, Answer, Hold) {
        let env = Env {
            downstream: self.env.downstream.clone(),
            registration: self.env.registration.clone(),
            principal: self.env.principal,
            core: self.env.core.clone(),
        };
        let ctl = Arc::new(RunCtl::default());
        let mut args = codemode_gateway::tools::RunArgs::from(code);
        args.timeout_seconds = 3600;
        let hold = Hold::default();
        let shared = hold.clone();
        let mut run = Box::pin(run::run(env, args, false, json!(1), ctl.clone()));
        let answer = tokio::spawn(std::future::poll_fn(move |cx| {
            if shared.held.load(Ordering::SeqCst) {
                *shared.waker.lock().unwrap() = Some(cx.waker().clone());
                return Poll::Pending;
            }
            run.as_mut().poll(cx)
        }));
        tokio::time::sleep(Duration::from_millis(1)).await;
        (ctl, answer, hold)
    }

    /// Eight ready cores, each with eight started runs of the 64 that wait.
    async fn full(&mut self) -> Vec<Peer> {
        let mut open = Vec::new();
        for _ in 0..8 {
            let mut core = self.cores.next().await;
            core.ready().await;
            scripts(&mut core, 8).await;
            for run in 0..8 {
                core.run = run;
                core.started().await;
            }
            open.push(core);
        }
        open
    }

    async fn start_many(&self, from: usize, to: usize) -> Vec<(Arc<RunCtl>, Answer)> {
        let mut runs = Vec::new();
        for i in from..to {
            runs.push(self.start(&format!("r{i}")).await);
        }
        runs
    }
}

/// The next `count` `run` frames of a ready core, by their scripts.
async fn scripts(core: &mut Peer, count: usize) -> Vec<String> {
    let mut codes = Vec::new();
    for _ in 0..count {
        let run = core.next_run().await;
        codes.push(run["code"].as_str().unwrap().to_owned());
    }
    codes
}

fn named(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|i| format!("r{i}")).collect()
}

/// Nothing more reaches the core.
async fn no_frame(core: &mut Peer) {
    let mut byte = [0u8; 1];
    assert!(
        timeout(
            Duration::from_secs(1),
            core.from_gateway.read_exact(&mut byte)
        )
        .await
        .is_err(),
        "a further frame"
    );
}

/// The Host result of a run as JSON.
async fn answer(run: Answer) -> Value {
    let result = timeout(LONG, run).await.expect("an answer").unwrap();
    serde_json::to_value(result).unwrap()
}

fn said(r: &Value) -> &str {
    r["content"][0]["text"].as_str().unwrap_or_default()
}

fn code_of(r: &Value) -> &str {
    r["structuredContent"]["codemode"]["error"]
        .as_str()
        .unwrap_or_default()
}

async fn finish(core: &mut Peer, run: u64, value: &str) {
    core.run = run;
    core.started().await;
    core.result(completed(json!(value), json!([]), json!([])))
        .await;
}

/// S4: the first run starts one Worker and eight wait for it in arrival order; the ninth starts a second, and never
/// more than two start at once.
#[tokio::test(start_paused = true)]
async fn workers_start_as_the_waiting_runs_need_them() {
    let mut p = places();
    let _first = p.start_many(0, 8).await;
    assert_eq!(p.cores.starts(), 1);
    let _ninth = p.start_many(8, 9).await;
    assert_eq!(p.cores.starts(), 2);
    let _more = p.start_many(9, 40).await;
    assert_eq!(p.cores.starts(), 2, "never three starting");

    let mut first = p.cores.next().await;
    first.ready().await;
    assert_eq!(scripts(&mut first, 8).await, named(0..8));
    no_frame(&mut first).await;
    assert_eq!(p.cores.starts(), 3, "a start was freed");
    let mut second = p.cores.next().await;
    second.ready().await;
    assert_eq!(scripts(&mut second, 8).await, named(8..16));
    assert_eq!(p.cores.starts(), 4);
}

/// A Ready core that has answered its first run.
async fn warm(p: &mut Places) -> Peer {
    let _first = p.start("r0").await;
    let mut core = p.cores.next().await;
    core.open().await;
    core.started().await;
    core.result(completed(json!(0), json!([]), json!([]))).await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    core
}

/// S4: a pipe write is pending for a moment, and the runs of that moment still fill the warm Worker first.
#[tokio::test(start_paused = true)]
async fn a_burst_to_a_warm_worker_starts_one_only_past_its_places() {
    let mut p = places();
    let mut first = warm(&mut p).await;
    first.flush.hold();
    let _eight = p.start_many(1, 9).await;
    assert_eq!(p.cores.starts(), 1, "eight fit the warm Worker");
    let _ninth = p.start_many(9, 10).await;
    assert_eq!(p.cores.starts(), 2);
    first.flush.release();
    assert_eq!(scripts(&mut first, 8).await, named(1..9));
    let mut second = p.cores.next().await;
    second.ready().await;
    assert_eq!(scripts(&mut second, 1).await, named(9..10));
    assert_eq!(p.cores.starts(), 2, "exactly one more");
}

/// S4 (d): the places of a core whose writer stays stuck, or failed, count no more, so a waiting run gets a new Worker:
/// after one second at the latest, also when nothing else happens.
#[tokio::test(start_paused = true)]
async fn a_stuck_or_failed_writer_gives_its_places_up() {
    for fails in [false, true] {
        let mut p = places();
        let mut first = warm(&mut p).await;
        first.flush.hold();
        let t0 = Instant::now();
        let _runs = p.start_many(1, 3).await;
        assert_eq!(scripts(&mut first, 1).await, named(1..2));
        assert_eq!(p.cores.starts(), 1);
        if fails {
            first.flush.fail();
        }
        let mut second = p.cores.next().await;
        let waited = t0.elapsed();
        let second_of = Duration::from_secs(1);
        assert_eq!(waited >= second_of, !fails, "{waited:?}");
        assert!(
            waited < second_of + Duration::from_millis(100),
            "{waited:?}"
        );
        second.ready().await;
        assert_eq!(scripts(&mut second, 1).await, named(2..3));
    }
}

/// S4: a failed start answers the eight oldest waiting runs with its error; the others wait for the next Worker.
#[tokio::test(start_paused = true)]
async fn a_failed_start_answers_the_eight_oldest_waiting_runs() {
    let mut p = places();
    let mut runs = p.start_many(0, 10).await;
    let mut first = p.cores.next().await;
    first.hello().await;
    first.recv().await.expect("open");
    first
        .send(&json!({"type": "ended", "cleanup": "verified",
            "error": {"code": "MissingCapability", "stage": "Probed", "message": "missing capability"}}))
        .await;
    let rest = runs.split_off(8);
    for (_, run) in runs {
        let r = answer(run).await;
        assert_eq!(code_of(&r), "MissingCapability", "{r}");
    }
    let mut second = p.cores.next().await;
    second.ready().await;
    assert_eq!(scripts(&mut second, 2).await, named(8..10));
    drop(rest);
}

/// S4: a run a `closing` core gives back goes to the head of the queue and is sent once more.
#[tokio::test(start_paused = true)]
async fn a_run_given_back_goes_to_the_head_of_the_queue() {
    let mut p = places();
    let mut runs = p.start_many(0, 1).await;
    let mut first = p.cores.next().await;
    first.open().await;
    runs.extend(p.start_many(1, 8).await);
    scripts(&mut first, 7).await;
    runs.extend(p.start_many(8, 9).await);
    // r0 to r6 have started and stay; r7 has not, and r8 waits for a place.
    for run in 0..7 {
        first.run = run;
        first.started().await;
    }
    first
        .send(&json!({"type": "closing", "reason": "age"}))
        .await;
    let mut second = p.cores.next().await;
    second.ready().await;
    assert_eq!(scripts(&mut second, 2).await, ["r7", "r8"]);
    no_frame(&mut second).await;
}

/// S4: a run given back waits only within its 60 s; then it gets `Busy` and no Worker receives it.
#[tokio::test(start_paused = true)]
async fn a_run_given_back_is_not_sent_after_its_sixty_seconds() {
    let mut p = places();
    let t0 = Instant::now();
    let (_ctl, run) = p.start("r0").await;
    let mut first = p.cores.next().await;
    sleep_until(t0 + Duration::from_secs(31)).await;
    first.open().await;
    sleep_until(t0 + Duration::from_secs(40)).await;
    first
        .send(&json!({"type": "closing", "reason": "failed"}))
        .await;
    let mut second = p.cores.next().await;
    let r = answer(run).await;
    assert_eq!(t0.elapsed(), Duration::from_secs(60));
    assert_eq!(said(&r), codemode_gateway::pool::BUSY_NONE, "{r}");
    second.ready().await;
    no_frame(&mut second).await;
}

/// S4, S5: a run with `started` and an open call stays on its closing core and is never sent again, also when that
/// core dies: its call is then `outcome_unknown`.
#[tokio::test(start_paused = true)]
async fn a_started_run_is_never_sent_again() {
    let mut p = places();
    let (_ctl, run) = p.start("r0").await;
    let mut core = p.cores.next().await;
    core.open().await;
    core.started().await;
    core.tool_call(0, "synth", "slow", json!({})).await;
    core.send(&json!({"type": "closing", "reason": "age"}))
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(p.cores.starts(), 1);
    drop(core);
    let r = answer(run).await;
    assert_eq!(code_of(&r), "CleanupFailed", "{r}");
    let call = &r["structuredContent"]["codemode"]["run"]["calls"][0];
    assert_eq!(call["state"], "outcome_unknown", "{r}");
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(p.cores.starts(), 1, "no further Worker for it");
}

/// S5, S7: a core that dies, or that breaks the order of one run, fails its own runs only.
#[tokio::test(start_paused = true)]
async fn a_bad_core_fails_only_its_own_runs() {
    for broken_order in [false, true] {
        let mut p = places();
        let mut runs = p.start_many(0, 9).await;
        let mut first = p.cores.next().await;
        first.ready().await;
        scripts(&mut first, 8).await;
        let mut second = p.cores.next().await;
        second.open().await;
        let other = runs.split_off(8);
        let expected = if broken_order {
            // A call of a run this core never got.
            first.run = 8;
            first.tool_call(0, "synth", "echo", json!({})).await;
            first.violated().await;
            first.ended().await;
            "VerificationFailed"
        } else {
            drop(first);
            "CleanupFailed"
        };
        for (_, run) in runs {
            let r = answer(run).await;
            assert_eq!(code_of(&r), expected, "{broken_order}: {r}");
        }
        // The other core is told nothing: no cancel and no stop.
        no_frame(&mut second).await;
        finish(&mut second, 0, "r8").await;
        for (_, run) in other {
            let r = answer(run).await;
            assert_eq!(r["structuredContent"]["value"], "r8", "{broken_order}: {r}");
        }
    }
}

/// S7: each run of a core gets its own result, in whatever order they end.
#[tokio::test(start_paused = true)]
async fn a_run_gets_only_its_own_result() {
    let mut p = places();
    let runs = p.start_many(0, 8).await;
    let mut core = p.cores.next().await;
    core.ready().await;
    let codes = scripts(&mut core, 8).await;
    for run in (0..8).rev() {
        finish(&mut core, run, &codes[run as usize]).await;
    }
    for (i, (_, run)) in runs.into_iter().enumerate() {
        let r = answer(run).await;
        assert_eq!(r["structuredContent"]["value"], format!("r{i}"), "{r}");
    }
}

/// S4: a cancelled waiting run leaves the queue at once and no Worker receives it.
#[tokio::test(start_paused = true)]
async fn a_cancelled_waiting_run_leaves_the_queue_at_once() {
    let mut p = places();
    let mut runs = p.start_many(0, 3).await;
    let (ctl, run) = runs.remove(1);
    let t0 = Instant::now();
    ctl.stop(run::Stop::User);
    let r = answer(run).await;
    assert_eq!(code_of(&r), "Cancelled", "{r}");
    assert_eq!(t0.elapsed(), Duration::ZERO);
    let mut core = p.cores.next().await;
    core.ready().await;
    assert_eq!(scripts(&mut core, 2).await, ["r0", "r2"]);
    no_frame(&mut core).await;
}

/// S4: with eight Workers that only finish older scripts, a waiting run gets the text that says so after 60 s.
#[tokio::test(start_paused = true)]
async fn eight_closing_workers_make_a_waiting_run_busy() {
    let mut p = places();
    let mut kept = Vec::new();
    for i in 0..8 {
        let run = p.start(&format!("r{i}")).await;
        let mut core = p.cores.next().await;
        core.open().await;
        core.started().await;
        core.send(&json!({"type": "closing", "reason": "age"}))
            .await;
        tokio::time::sleep(Duration::from_millis(1)).await;
        kept.push((core, run));
    }
    let t0 = Instant::now();
    let (_ctl, late) = p.start("r8").await;
    let r = answer(late).await;
    assert_eq!(t0.elapsed(), Duration::from_secs(60));
    assert_eq!(said(&r), codemode_gateway::pool::BUSY_WORKERS, "{r}");
    assert_eq!(p.cores.starts(), 8, "never a ninth Worker");
}

/// S7: a `tool_result` that would pass 3 MiB for its run ends that run only: it gets a `cancel`, the Host the limit
/// of a full bridge, and the other run of the Worker goes on.
#[tokio::test(start_paused = true)]
async fn a_tool_result_over_the_run_total_ends_that_run_only() {
    // Discovery reads memory, so it is not held by the receive cap: twenty long entries make one large result.
    let tools: Vec<String> = (0..20).map(|i| format!("t{i:02}")).collect();
    let listed: Vec<Value> = tools
        .iter()
        .map(|name| {
            json!({"name": name, "title": "\"".repeat(1024), "description": "\"".repeat(1024),
                "inputSchema": {"type": "object"}})
        })
        .collect();
    let synth = scripted(move |m| match m["method"].as_str() {
        Some("tools/list") => vec![tools_reply(m, &json!(listed))],
        _ => vec![],
    });
    let allow: Vec<&str> = tools.iter().map(String::as_str).collect();
    let mut p = places_with(&allow, synth);
    p.env.downstream.sweep().await;
    let mut runs = p.start_many(0, 2).await;
    let mut core = p.cores.next().await;
    core.ready().await;
    scripts(&mut core, 2).await;
    core.run = 0;
    core.started().await;
    let mut calls = Vec::new();
    let mut total = 0;
    loop {
        let call_id = calls.len() as u64;
        core.tool_call(
            call_id,
            "__codemode__",
            "search_tools",
            json!({"query": "t"}),
        )
        .await;
        let frame = core.recv().await.expect("a frame");
        calls.push(call_entry(call_id, "response_received"));
        if frame["type"] != "tool_result" {
            assert_eq!(frame, json!({"type": "cancel", "run": 0, "reason": "user"}));
            break;
        }
        total += frame.to_string().len();
        assert!(total < 3 * MIB, "{total}");
    }
    assert!(total > 2 * MIB, "{total}");
    core.result(execution(
        "cancelled",
        Value::Null,
        Value::Null,
        json!(calls),
    ))
    .await;
    let other = runs.split_off(1);
    for (_, run) in runs {
        let r = answer(run).await;
        assert_eq!(code_of(&r), "ResourceLimitExceeded", "{r}");
        assert_eq!(
            r["structuredContent"]["codemode"]["limit"]["kind"], "bridge_bytes",
            "{r}"
        );
    }
    finish(&mut core, 1, "r1").await;
    for (_, run) in other {
        let r = answer(run).await;
        assert_eq!(r["structuredContent"]["value"], "r1", "{r}");
    }
}

/// S4: with 64 runs open, the 65th run waits 60 s for a place and gets the `Busy` that says all are taken, and one
/// that sees a place free in time starts.
#[tokio::test(start_paused = true)]
async fn a_65th_run_waits_60_seconds_for_a_place() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Legacy, &["slow"], launch).await;
    let args = json!({"code": "g", "timeout_seconds": 3600});
    let mut ids = Vec::new();
    for _ in 0..64 {
        ids.push(s.start_call("run_code", args.clone()).await);
    }
    let mut open = Vec::new();
    for _ in 0..8 {
        let mut core = cores.next().await;
        core.ready().await;
        scripts(&mut core, 8).await;
        for run in 0..8 {
            core.run = run;
            core.started().await;
            core.tool_call(0, "synth", "slow", json!({})).await;
        }
        open.push(core);
    }
    let t0 = Instant::now();
    let refused = s.start_call("run_code", args.clone()).await;
    let r = s.recv_within(LONG).await.expect("an answer");
    assert_eq!(r["id"], json!(refused));
    assert_eq!(t0.elapsed(), Duration::from_secs(60));
    assert_eq!(
        r["error"]["message"],
        codemode_gateway::pool::BUSY_PLACES,
        "{r}"
    );

    s.start_call("run_code", args).await;
    no_frame(&mut open[0]).await;
    let first = &mut open[0];
    first.run = 0;
    first
        .result(completed(
            json!(null),
            json!([]),
            json!([call_entry(0, "outcome_unknown")]),
        ))
        .await;
    let r = s.recv().await;
    assert_eq!(r["id"], json!(ids[0]), "{r}");
    let next = first.next_run().await;
    assert_eq!(next["run"], 8, "{next}");
    assert_eq!(cores.starts(), 8);
    s.close().await;
}

/// S6: the stages of the longest `run_code` request, on the paused clock. Run B's line completes at 1.9 s from its first
/// byte, gets a place at 61 s, its core says `started` 9 s later and then nothing more: the backstop ends it at 3,680 s
/// from its first byte, inside the plugin entry's tool time limit of 3,720 s.
#[tokio::test(start_paused = true)]
async fn late_input_boundary() {
    let (launch, mut cores) = cores();
    let mut s = g(Rev::Modern, &["echo"], launch).await;
    let t0 = Instant::now();
    let at = |secs: u64| t0 + Duration::from_secs(secs);
    for _ in 0..64 {
        s.start_call("run_code", json!({"code": "a", "timeout_seconds": 3600}))
            .await;
    }
    let mut open = Vec::new();
    for _ in 0..8 {
        let mut core = cores.next().await;
        core.ready().await;
        scripts(&mut core, 8).await;
        for run in 0..8 {
            core.run = run;
            core.started().await;
        }
        open.push(core);
    }
    let (b, line) = s.call_line("run_code", json!({"code": "b", "timeout_seconds": 3600}));
    let cut = line.len() / 2;
    s.write_raw(&line[..cut]).await;
    sleep_until(t0 + Duration::from_millis(1_900)).await;
    s.write_raw(&line[cut..]).await;
    let complete = Instant::now();
    sleep_until(at(61)).await;
    open[0].run = 0;
    open[0]
        .result(completed(json!("a"), json!([]), json!([])))
        .await;
    s.recv().await;
    let next = open[0].next_run().await;
    assert_eq!(next["code"], "b", "{next}");
    // Every other run ends, so that only B's own backstop is left.
    for (i, core) in open.iter_mut().enumerate() {
        for run in u64::from(i == 0)..8 {
            core.run = run;
            core.result(completed(json!("a"), json!([]), json!([])))
                .await;
            s.recv().await;
        }
    }
    sleep_until(at(70)).await;
    open[0].run = 8;
    open[0].started().await;
    sleep_until(at(3_679)).await;
    assert_eq!(cores.killed(), 0);
    let r = s.recv().await;
    assert_eq!(r["id"], json!(b), "{r}");
    assert!(is_state(&r, "CleanupFailed", None), "{r}");
    assert_eq!(t0.elapsed(), Duration::from_secs(3_680));
    assert!(t0.elapsed() <= Duration::from_secs(3_720));
    assert!(complete.elapsed() <= Duration::from_secs(3_718));
    assert_eq!(cores.killed(), 1);
    s.close().await;
}

/// S4 (b), (c): eight calls of one run are open at once, and each reply goes back under its own `call_id`.
#[tokio::test(start_paused = true)]
async fn eight_calls_of_a_run_are_open_at_once() {
    let synth = scripted_delayed(|m| match m["method"].as_str() {
        Some("tools/list") => vec![(Duration::ZERO, tools_reply(m, &json!([tool("echo")])))],
        Some("tools/call") => {
            let text = m["params"]["arguments"]["message"].as_str().unwrap();
            // Later calls answer first.
            let wait = 80 - 10 * text.parse::<u64>().unwrap();
            let done = json!({"content": [{"type": "text", "text": text}]});
            vec![(Duration::from_millis(wait), reply(m, done))]
        }
        _ => vec![],
    });
    let mut p = places_with(&["echo"], synth);
    let (_ctl, run) = p.start("r0").await;
    let mut core = p.cores.next().await;
    core.open().await;
    core.started().await;
    let t0 = Instant::now();
    for call_id in 0..8 {
        core.tool_call(
            call_id,
            "synth",
            "echo",
            json!({"message": call_id.to_string()}),
        )
        .await;
    }
    let mut seen = Vec::new();
    for _ in 0..8 {
        let r = core.recv().await.expect("tool_result");
        let call_id = r["call_id"].as_u64().unwrap();
        assert_eq!(
            r["outcome"]["result"]["content"][0]["text"],
            call_id.to_string(),
            "{r}"
        );
        seen.push(call_id);
    }
    assert_eq!(seen, [7, 6, 5, 4, 3, 2, 1, 0]);
    // One after another they would take 360 ms.
    assert!(
        t0.elapsed() <= Duration::from_millis(100),
        "{:?}",
        t0.elapsed()
    );
    let calls: Vec<Value> = (0..8).map(|i| call_entry(i, "response_received")).collect();
    core.result(completed(json!(1), json!([]), json!(calls)))
        .await;
    assert_eq!(answer(run).await["structuredContent"]["value"], 1);
}

/// S4: a run given back after its 60 s is not sent, although another Worker has a free place.
#[tokio::test(start_paused = true)]
async fn a_run_given_back_late_is_not_sent_to_a_free_place() {
    let mut p = places();
    let t0 = Instant::now();
    let _running = p.start_many(0, 64).await;
    let mut open = p.full().await;
    let (_ctl, waiting) = p.start("late").await;
    // Its place comes at 55 s, so it is sent; a second one frees at 57 s.
    for (at, core) in [(55, 0), (57, 1)] {
        sleep_until(t0 + Duration::from_secs(at)).await;
        open[core].run = 0;
        open[core]
            .result(completed(json!("done"), json!([]), json!([])))
            .await;
        if core == 0 {
            assert_eq!(scripts(&mut open[0], 1).await, ["late"]);
        }
    }
    sleep_until(t0 + Duration::from_secs(62)).await;
    open[0]
        .send(&json!({"type": "closing", "reason": "age"}))
        .await;
    let r = answer(waiting).await;
    assert_eq!(code_of(&r), "Busy", "{r}");
    assert_eq!(t0.elapsed(), Duration::from_secs(62));
    no_frame(&mut open[1]).await;
}

/// S4: a cancel that crosses `closing` answers the run at once: the given-back run does not wait for a place.
#[tokio::test(start_paused = true)]
async fn a_cancel_that_crosses_closing_answers_at_once() {
    let mut p = places();
    let (ctl, run) = p.start("r0").await;
    let mut core = p.cores.next().await;
    core.open().await;
    let t0 = Instant::now();
    core.send(&json!({"type": "closing", "reason": "age"}))
        .await;
    ctl.stop(run::Stop::User);
    let r = answer(run).await;
    assert_eq!(code_of(&r), "Cancelled", "{r}");
    assert_eq!(t0.elapsed(), Duration::ZERO);
}

/// S4: the 60 s timer runs before the run's task has heard that its run was sent; a core that gives the run back later
/// finds no timer left, and the run is answered all the same.
#[tokio::test(start_paused = true)]
async fn a_run_given_back_after_its_timer_is_answered_at_once() {
    let mut p = places();
    let t0 = Instant::now();
    let _running = p.start_many(0, 64).await;
    let mut open = p.full().await;
    let (_ctl, waiting, hold) = p.start_held("late").await;
    sleep_until(t0 + Duration::from_secs(59)).await;
    hold.hold();
    open[0].run = 0;
    open[0]
        .result(completed(json!("done"), json!([]), json!([])))
        .await;
    assert_eq!(scripts(&mut open[0], 1).await, ["late"]);
    sleep_until(t0 + Duration::from_secs(61)).await;
    hold.release();
    sleep_until(t0 + Duration::from_secs(62)).await;
    open[0]
        .send(&json!({"type": "closing", "reason": "age"}))
        .await;
    let r = answer(waiting).await;
    assert_eq!(said(&r), codemode_gateway::pool::BUSY_WORKERS, "{r}");
    assert_eq!(t0.elapsed(), Duration::from_secs(62));
}

/// A slot whose core exit was never confirmed gets no further core; the other seven serve.
#[tokio::test(start_paused = true)]
async fn a_slot_whose_exit_is_unconfirmed_is_not_used_again() {
    let mut p = places();
    let (_ctl, first) = p.start("first").await;
    let mut lost = p.cores.next().await;
    lost.open().await;
    lost.observer_fails();
    drop(lost);
    assert_eq!(code_of(&answer(first).await), "CleanupFailed");

    let mut runs = p.start_many(0, 64).await;
    let mut open = Vec::new();
    for _ in 0..7 {
        let mut core = p.cores.next().await;
        core.ready().await;
        scripts(&mut core, 8).await;
        for run in 0..8 {
            core.run = run;
            core.started().await;
        }
        open.push(core);
    }
    for (_, run) in runs.split_off(56) {
        let r = answer(run).await;
        assert_eq!(said(&r), codemode_gateway::pool::BUSY_WORKERS, "{r}");
    }
    assert_eq!(p.cores.starts(), 8);
}

/// A core whose exit is confirmed only after the Gateway stopped waiting gives its place back then, and not before.
#[tokio::test(start_paused = true)]
async fn a_slot_is_used_again_once_its_exit_is_confirmed_late() {
    let mut p = places();
    let (_ctl, first) = p.start("first").await;
    let mut late = p.cores.next().await;
    late.unkillable.store(true, Ordering::SeqCst);
    late.open().await;
    late.to_gateway = duplex(1).0;
    assert_eq!(code_of(&answer(first).await), "CleanupFailed");
    // Its drain and the kill's observation pass.
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(p.cores.killed(), 1);

    let _runs = p.start_many(0, 64).await;
    let mut open = Vec::new();
    for _ in 0..7 {
        let mut core = p.cores.next().await;
        core.ready().await;
        scripts(&mut core, 8).await;
        for run in 0..8 {
            core.run = run;
            core.started().await;
        }
        open.push(core);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(p.cores.starts(), 8, "no core in an unconfirmed place");
    let _ = late.exit.take().expect("the exit signal").send(true);
    let mut eighth = p.cores.next().await;
    eighth.ready().await;
    assert_eq!(scripts(&mut eighth, 8).await, named(56..64));
}

#[path = "support/common.rs"]
mod common;
#[path = "support/relay_harness.rs"]
mod harness;

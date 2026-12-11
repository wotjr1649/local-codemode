//! R7 I/O guard: the Gateway's own code between each pipe and rmcp.
//!
//! Host pipe: framing, the message-class table, admission (1 active + 32 waiting), the control window and the
//! single stdout writer. Synth pipe: framing, reply matching, late replies, the outside-request window and the one
//! send function every downstream message passes, where each request's message budget and write deadline apply. rmcp only sees lines the guard passed on, through in-memory
//! pipes of at most [`PIPE_CAP`] bytes each way.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{ClientJsonRpcMessage, ClientRequest, Implementation, JsonRpcMessage};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, SimplexStream,
    WriteHalf, simplex,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

const MIB: usize = 1024 * 1024;
/// Longest accepted line on either pipe, newline excluded.
pub const LINE_CAP: usize = MIB + 4 * 1024;
/// Capacity of each in-memory pipe between the guard and rmcp.
pub const PIPE_CAP: usize = LINE_CAP;
/// Longest response line the writer passes to the Host.
pub const RESPONSE_CAP: usize = MIB;
pub const HOST_LINE_DEADLINE: Duration = Duration::from_secs(10);
pub const SYNTH_LINE_DEADLINE: Duration = Duration::from_secs(5);
pub const WAITING_SLOTS: usize = 32;
pub const WAIT_LIMIT: Duration = Duration::from_secs(5);
pub const OUTPUT_QUEUE: usize = 40;
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
pub const WINDOW: Duration = Duration::from_secs(5);
pub const WINDOW_MESSAGES: u32 = 32;
pub const WINDOW_BYTES: u64 = MIB as u64;
/// Cumulative bytes received from synth while one request is active.
pub const REQUEST_RECEIVE_CAP: u64 = MIB as u64;
/// Downstream messages one request may send, counted at the send boundary: negotiation and cancellations included.
pub const REQUEST_MESSAGES: u32 = 32;
/// Request `_meta` key carrying [`RequestReceive::serial`] from the Gateway's own downstream requests to the send
/// boundary, which removes it before synth sees the line.
pub const SCOPE_KEY: &str = "io.github.wotjr1649.local-codemode/scope";
/// The Host input cap: the bytes of one Host work line, newline excluded.
pub const INPUT_CAP: usize = MIB;
/// Outside-request notifications the synth guard may hold before writing them into the pipe to rmcp.
pub const OUTSIDE_QUEUE: usize = 32;
/// Lines admitted from synth and not yet written toward rmcp; a full queue stops reading synth.
const FORWARD_SLOTS: usize = 64;

/// A framing violation on either pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Violation {
    Oversize,
    Incomplete,
    Unparsable,
    NotJsonRpc,
}

/// One JSON-RPC message as the guard classifies it.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Request { id: Value, method: String },
    Notification { method: String },
    Response { id: Value },
}

/// Parses one line as exactly one JSON-RPC 2.0 message (no batches, ids are strings or numbers).
pub fn classify(line: &[u8]) -> Result<(Message, Value), Violation> {
    let value: Value = serde_json::from_slice(line).map_err(|_| Violation::Unparsable)?;
    let obj = value.as_object().ok_or(Violation::NotJsonRpc)?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Violation::NotJsonRpc);
    }
    let id = obj.get("id").filter(|i| i.is_string() || i.is_number());
    let message = match (obj.get("method"), id) {
        (Some(Value::String(m)), Some(id)) => Message::Request {
            id: id.clone(),
            method: m.clone(),
        },
        (Some(Value::String(m)), None) if !obj.contains_key("id") => {
            Message::Notification { method: m.clone() }
        }
        (None, Some(id)) if obj.contains_key("result") != obj.contains_key("error") => {
            Message::Response { id: id.clone() }
        }
        _ => return Err(Violation::NotJsonRpc),
    };
    Ok((message, value))
}

enum Read {
    Line(Vec<u8>),
    Eof,
    Bad(Violation),
}

/// Reads one line of at most `cap` bytes. `count` sees every received byte before any parsing; with a
/// `limit`, the line must complete within it from its first byte. Not cancellation safe: callers drop the reader.
async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    cap: usize,
    limit: Option<Duration>,
    mut count: impl FnMut(usize),
) -> Read {
    let mut line = Vec::new();
    let mut started: Option<Option<Instant>> = None;
    loop {
        let filled = match started {
            Some(Some(deadline)) => match timeout_at(deadline, reader.fill_buf()).await {
                Ok(r) => r,
                Err(_) => return Read::Bad(Violation::Incomplete),
            },
            _ => reader.fill_buf().await,
        };
        let buf = match filled {
            Ok(buf) if !buf.is_empty() => buf,
            _ if started.is_none() => return Read::Eof,
            _ => return Read::Bad(Violation::Incomplete),
        };
        if started.is_none() {
            started = Some(limit.map(|l| Instant::now() + l));
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        count(take);
        let content = if done { take - 1 } else { take };
        if line.len() + content > cap {
            return Read::Bad(Violation::Oversize);
        }
        line.extend_from_slice(&buf[..content]);
        reader.consume(take);
        if done {
            return Read::Line(line);
        }
    }
}

async fn write_line<W: AsyncWrite + Unpin>(w: &mut W, line: &[u8]) -> std::io::Result<()> {
    w.write_all(line).await?;
    w.write_all(b"\n").await?;
    w.flush().await
}

/// Fixed windows of [`WINDOW`] counted from the guard's start.
#[derive(Debug)]
struct Window {
    origin: Instant,
    index: u128,
    messages: u32,
    bytes: u64,
}

impl Window {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            index: 0,
            messages: 0,
            bytes: 0,
        }
    }

    /// Charges one message; false when the window is exceeded.
    fn charge(&mut self, bytes: usize) -> bool {
        let index = self.origin.elapsed().as_nanos() / WINDOW.as_nanos();
        if index != self.index {
            self.index = index;
            self.messages = 0;
            self.bytes = 0;
        }
        self.messages += 1;
        self.bytes += bytes as u64;
        self.messages <= WINDOW_MESSAGES && self.bytes <= WINDOW_BYTES
    }
}

/// An in-memory pipe toward rmcp and the guard's end of it.
fn pipe() -> (ReadHalf<SimplexStream>, WriteHalf<SimplexStream>) {
    simplex(PIPE_CAP)
}

// ---------------------------------------------------------------- Host pipe

/// Why the Host session ended; the caller takes the R6 shutdown path for every value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    Eof,
    Framing(Violation),
    HostResponse,
    ControlWindow,
    WriteBlocked,
    OutputTooLarge,
    RmcpClosed,
    /// A cooperative console event (Ctrl-C, Ctrl-Break) to the Gateway (m2-run-code R8).
    Console,
}

/// Why the guard answers a work request, or a malformed control request, itself; rmcp never sees that request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No free slot on arrival, or a waiting request that could not start within [`WAIT_LIMIT`].
    Busy,
    /// rmcp would not decode the line as its method's request (see [`well_formed`] and [`control_well_formed`]).
    Invalid,
    /// The line is over [`INPUT_CAP`].
    InputTooLarge,
    /// An `initialize` whose required `clientInfo` is missing or malformed, which rmcp would misread (R3).
    Identity,
}

/// Builds the guard's own answer line to a work request from the reason and the complete Host message; its R3, R4 and
/// R8 shape is the caller's.
pub type Answer = Arc<dyn Fn(Refusal, &Value) -> Vec<u8> + Send + Sync>;

/// Whether rmcp decodes the line as the typed request of its work method, so that a handler runs and answers it,
/// and its raw params have the protocol's shape. A failed decode would get an SDK error carrying decoder text, or a
/// null-id error that no slot can be matched to; the raw check catches what rmcp would silently read as absent.
pub fn well_formed(line: &[u8], message: &Value) -> bool {
    raw_params(message)
        && matches!(
            serde_json::from_slice::<ClientJsonRpcMessage>(line),
            Ok(JsonRpcMessage::Request(r))
                if matches!(r.request, ClientRequest::ListToolsRequest(_) | ClientRequest::CallToolRequest(_))
        )
}

/// Whether rmcp's transport decodes the control line as a request (typed, or its custom fallback), so that rmcp answers
/// with the request's ID. Otherwise it would answer with a null ID that no open control request can be matched to.
pub fn control_well_formed(line: &[u8], message: &Value) -> bool {
    let raw = match message.get("params") {
        None => true,
        Some(Value::Object(p)) => p.get("_meta").is_none_or(Value::is_object),
        Some(_) => false,
    };
    raw && matches!(
        serde_json::from_slice::<ClientJsonRpcMessage>(line),
        Ok(JsonRpcMessage::Request(_))
    )
}

/// Optional params members rmcp drops when null or of another type (a flattened optional, a defaulted `_meta`) must
/// be absent or of their own type; tools/list params themselves are absent or an object.
fn raw_params(message: &Value) -> bool {
    let list = message.get("method").and_then(Value::as_str) == Some("tools/list");
    match message.get("params") {
        None => list,
        Some(Value::Object(p)) => {
            let ok = |key: &str, shape: fn(&Value) -> bool| p.get(key).is_none_or(shape);
            ok("_meta", Value::is_object)
                && if list {
                    ok("cursor", Value::is_string)
                } else {
                    ok("arguments", Value::is_object)
                        && ok("inputResponses", Value::is_object)
                        && ok("requestState", Value::is_string)
                }
        }
        Some(_) => false,
    }
}

/// Observations for tests and records.
#[derive(Debug, Default)]
pub struct HostStats {
    pub received_bytes: AtomicU64,
    pub busy: AtomicU64,
    pub method_not_found: AtomicU64,
    pub invalid_calls: AtomicU64,
    pub too_large: AtomicU64,
    pub identity: AtomicU64,
    pub dropped: AtomicU64,
    pub peak_waiting: AtomicU64,
}

#[derive(Debug)]
struct Slot {
    id: Value,
    cancelled: bool,
    freed: bool,
}

struct HostShared {
    end: watch::Sender<Option<SessionEnd>>,
    active: Mutex<Option<Slot>>,
    slot_freed: Notify,
    stats: HostStats,
    /// For [`HostHandle::settled`]: Host bytes framed, frames framed and fully handled, the waiting count after the
    /// last handled frame, control requests passed to rmcp and not yet answered, and lines queued for the writer.
    framed_bytes: AtomicU64,
    frames_in: AtomicU64,
    frames_done: AtomicU64,
    waiting: AtomicUsize,
    open_control: Mutex<Vec<Value>>,
    out_pending: AtomicUsize,
}

impl HostShared {
    fn end(&self, why: SessionEnd) {
        self.end.send_if_modified(|e| {
            let first = e.is_none();
            if first {
                *e = Some(why);
            }
            first
        });
    }

    fn free_if(&self, id: &Value, need_cancelled: bool) {
        let mut active = self.active.lock().unwrap();
        if let Some(slot) = active.as_mut()
            && slot.id == *id
            && (slot.cancelled || !need_cancelled)
        {
            slot.freed = true;
            self.slot_freed.notify_one();
        }
    }
}

/// The caller's handle on a running Host guard.
#[derive(Clone)]
pub struct HostHandle {
    shared: Arc<HostShared>,
}

impl HostHandle {
    /// Called by the request handler when it has ended. rmcp writes no response for a cancelled request, so
    /// this is what frees a cancelled active slot; an uncancelled one is freed when its response is written.
    pub fn handler_ended(&self, id: &Value) {
        self.shared.free_if(id, true);
    }

    pub fn stats(&self) -> &HostStats {
        &self.shared.stats
    }

    /// Whether the guard is at rest after `host_bytes` bytes of Host input (lines with their newlines): every line
    /// framed and handled, no work active or waiting (a cancelled one counts until its handler has ended), every
    /// control request rmcp got answered and every queued line written. An in-process observation seam for tests.
    pub fn settled(&self, host_bytes: u64) -> bool {
        let s = &self.shared;
        s.framed_bytes.load(Ordering::SeqCst) >= host_bytes
            && s.frames_in.load(Ordering::SeqCst) == s.frames_done.load(Ordering::SeqCst)
            && s.waiting.load(Ordering::SeqCst) == 0
            && s.active.lock().unwrap().as_ref().is_none_or(|a| a.freed)
            && s.open_control.lock().unwrap().is_empty()
            && s.out_pending.load(Ordering::SeqCst) == 0
    }

    /// The session end, once the guard has decided one.
    pub fn ended(&self) -> Option<SessionEnd> {
        *self.shared.end.borrow()
    }

    /// Ends the session from outside the guard (a console event, R8); the first end recorded wins.
    pub fn end(&self, why: SessionEnd) {
        self.shared.end(why);
    }

    /// Waits for the session end.
    pub async fn wait_end(&self) -> SessionEnd {
        let mut rx = self.shared.end.subscribe();
        let end = rx.wait_for(Option::is_some).await;
        end.map(|e| e.unwrap_or(SessionEnd::RmcpClosed))
            .unwrap_or(SessionEnd::RmcpClosed)
    }
}

/// The Host guard's pipes toward rmcp: rmcp reads `rmcp_input` and writes `rmcp_output`.
pub struct HostGuard {
    pub rmcp_input: ReadHalf<SimplexStream>,
    pub rmcp_output: WriteHalf<SimplexStream>,
    pub handle: HostHandle,
}

struct Out {
    line: Vec<u8>,
    id: Option<Value>,
}

/// The output queue's sender, counting each line until the writer has handled it.
#[derive(Clone)]
struct OutTx {
    tx: mpsc::Sender<Out>,
    shared: Arc<HostShared>,
}

impl OutTx {
    async fn send(&self, out: Out) -> Result<(), mpsc::error::SendError<Out>> {
        self.shared.out_pending.fetch_add(1, Ordering::SeqCst);
        let sent = self.tx.send(out).await;
        if sent.is_err() {
            self.shared.out_pending.fetch_sub(1, Ordering::SeqCst);
        }
        sent
    }

    fn capacity(&self) -> usize {
        self.tx.capacity()
    }

    async fn reserve(&self) {
        let _ = self.tx.reserve().await;
    }
}

struct Waiting {
    id: Value,
    line: Vec<u8>,
    accepted: Instant,
    refusal: Option<Refusal>,
}

impl HostGuard {
    /// Starts the Host guard on the Host's input and output (stdin and stdout in `serve`).
    pub fn spawn<R, W>(input: R, output: W, answer: Answer) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let shared = Arc::new(HostShared {
            end: watch::channel(None).0,
            active: Mutex::new(None),
            slot_freed: Notify::new(),
            stats: HostStats::default(),
            framed_bytes: AtomicU64::new(0),
            frames_in: AtomicU64::new(0),
            frames_done: AtomicU64::new(0),
            waiting: AtomicUsize::new(0),
            open_control: Mutex::new(Vec::new()),
            out_pending: AtomicUsize::new(0),
        });
        let (rmcp_input, to_rmcp) = pipe();
        let (from_rmcp, rmcp_output) = pipe();
        let (frame_tx, frame_rx) = mpsc::channel(1);
        let (out_tx, out_rx) = mpsc::channel(OUTPUT_QUEUE);
        let out_tx = OutTx {
            tx: out_tx,
            shared: shared.clone(),
        };
        tokio::spawn(host_framer(shared.clone(), input, frame_tx));
        tokio::spawn(host_dispatch(
            shared.clone(),
            frame_rx,
            to_rmcp,
            out_tx.clone(),
            answer,
        ));
        tokio::spawn(host_responses(shared.clone(), from_rmcp, out_tx));
        tokio::spawn(host_writer(shared.clone(), output, out_rx));
        Self {
            rmcp_input,
            rmcp_output,
            handle: HostHandle { shared },
        }
    }
}

async fn host_framer<R: AsyncRead + Unpin>(
    shared: Arc<HostShared>,
    input: R,
    frames: mpsc::Sender<(Message, Value, Vec<u8>)>,
) {
    let mut reader = BufReader::new(input);
    loop {
        let read = read_line(&mut reader, LINE_CAP, Some(HOST_LINE_DEADLINE), |n| {
            shared
                .stats
                .received_bytes
                .fetch_add(n as u64, Ordering::Relaxed);
        })
        .await;
        let line = match read {
            Read::Line(line) => line,
            Read::Eof => return shared.end(SessionEnd::Eof),
            Read::Bad(v) => return shared.end(SessionEnd::Framing(v)),
        };
        match classify(&line) {
            Ok((m, v)) => {
                shared.frames_in.fetch_add(1, Ordering::SeqCst);
                shared
                    .framed_bytes
                    .fetch_add(line.len() as u64 + 1, Ordering::SeqCst);
                if frames.send((m, v, line)).await.is_err() {
                    return;
                }
            }
            Err(v) => return shared.end(SessionEnd::Framing(v)),
        }
    }
}

fn method_is(value: &Value, method: &str) -> bool {
    value.get("method").and_then(Value::as_str) == Some(method)
}

/// rmcp's refusal of missing or malformed required 2026-07-28 request metadata, replaced by the Gateway's own with the
/// key names (a fixed set) in lexicographic order; rmcp's text is never passed on.
fn own_meta_refusal(value: &Value) -> Option<Vec<u8>> {
    const REFUSAL: &str = "request _meta is missing or has malformed required fields: ";
    const KEYS: [&str; 2] = [
        "io.modelcontextprotocol/clientCapabilities",
        "io.modelcontextprotocol/protocolVersion",
    ];
    let listed = value
        .pointer("/error/message")?
        .as_str()?
        .strip_prefix(REFUSAL)?;
    let names: Vec<&str> = KEYS
        .into_iter()
        .filter(|k| listed.split(", ").any(|n| n == *k))
        .collect();
    let message = format!("{REFUSAL}{}", names.join(", "));
    serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": value["id"], "error": {"code": -32602, "message": message}})).ok()
}

fn inline_2026(value: &Value) -> bool {
    value
        .pointer("/params/_meta")
        .and_then(|m| m.get(crate::server::PROTOCOL_VERSION_KEY))
        .is_some_and(|v| v == "2026-07-28")
}

fn method_not_found(id: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32601, "message": "Method not found"}
    }))
    .unwrap_or_default()
}

/// The guard's own answer to a work request; it frees no slot, as the request never held one.
fn refusal(shared: &HostShared, answer: &Answer, why: Refusal, message: &Value) -> Out {
    let stats = &shared.stats;
    match why {
        Refusal::Busy => &stats.busy,
        Refusal::Invalid => &stats.invalid_calls,
        Refusal::InputTooLarge => &stats.too_large,
        Refusal::Identity => &stats.identity,
    }
    .fetch_add(1, Ordering::Relaxed);
    Out {
        line: answer(why, message),
        id: None,
    }
}

/// Makes a work request the active one and passes it to rmcp.
async fn start(
    shared: &HostShared,
    to_rmcp: &mut WriteHalf<SimplexStream>,
    id: Value,
    line: &[u8],
) -> bool {
    *shared.active.lock().unwrap() = Some(Slot {
        id,
        cancelled: false,
        freed: false,
    });
    let ok = write_line(to_rmcp, line).await.is_ok();
    if !ok {
        shared.end(SessionEnd::RmcpClosed);
    }
    ok
}

async fn host_dispatch(
    shared: Arc<HostShared>,
    mut frames: mpsc::Receiver<(Message, Value, Vec<u8>)>,
    mut to_rmcp: WriteHalf<SimplexStream>,
    out: OutTx,
    answer: Answer,
) {
    let mut waiting: VecDeque<Waiting> = VecDeque::new();
    let mut took_frame = false;
    let mut window = Window::new();
    let refuse_waiting = |w: Waiting, why: Refusal| {
        let message = serde_json::from_slice(&w.line).unwrap_or(Value::Null);
        refusal(&shared, &answer, why, &message)
    };
    loop {
        // Free a finished active slot, then start the oldest waiting request. One past its wait limit gets Busy and a
        // refused one the guard's answer, decided here so neither reaches rmcp; then the next one is tried.
        loop {
            let next = {
                let mut active = shared.active.lock().unwrap();
                if active.as_ref().is_some_and(|s| s.freed) {
                    *active = None;
                }
                if active.is_some() {
                    None
                } else {
                    waiting.pop_front()
                }
            };
            let Some(w) = next else { break };
            let why = if Instant::now() >= w.accepted + WAIT_LIMIT {
                Some(Refusal::Busy)
            } else {
                w.refusal
            };
            match why {
                None => {
                    if !start(&shared, &mut to_rmcp, w.id, &w.line).await {
                        return;
                    }
                    break;
                }
                Some(why) => {
                    if out.send(refuse_waiting(w, why)).await.is_err() {
                        return;
                    }
                }
            }
        }
        if shared.end.borrow().is_some() {
            return;
        }
        // Published after the frame's effects and any promotion, so a settled observer sees them first.
        shared.waiting.store(waiting.len(), Ordering::SeqCst);
        if std::mem::take(&mut took_frame) {
            shared.frames_done.fetch_add(1, Ordering::SeqCst);
        }
        let expiry = waiting.front().map(|w| w.accepted + WAIT_LIMIT);
        let has_room = out.capacity() > 0;
        tokio::select! {
            biased;
            _ = shared.slot_freed.notified() => {}
            _ = async { sleep_until(expiry.unwrap_or_else(Instant::now)).await }, if expiry.is_some() => {
                if let Some(w) = waiting.pop_front()
                    && out.send(refuse_waiting(w, Refusal::Busy)).await.is_err()
                {
                    return;
                }
            }
            // A full output queue stops stdin reading until there is room again.
            _ = out.reserve(), if !has_room => {}
            frame = frames.recv(), if has_room => {
                let Some((message, value, line)) = frame else { return };
                took_frame = true;
                let bytes = line.len();
                let mut control = || {
                    let ok = window.charge(bytes);
                    if !ok {
                        shared.end(SessionEnd::ControlWindow);
                    }
                    ok
                };
                // R7 keeps the request and notification sets apart.
                let passed = match &message {
                    Message::Request { method, .. } => {
                        matches!(method.as_str(), "initialize" | "ping" | "server/discover")
                    }
                    Message::Notification { method } => method == "notifications/initialized",
                    Message::Response { .. } => false,
                };
                match message {
                    // Every work request goes through admission, also one the guard will refuse when its turn comes.
                    Message::Request { id, method } if method == "tools/list" || method == "tools/call" => {
                        let why = if line.len() > INPUT_CAP {
                            Some(Refusal::InputTooLarge)
                        } else if !well_formed(&line, &value) {
                            Some(Refusal::Invalid)
                        } else {
                            None
                        };
                        let idle = shared.active.lock().unwrap().is_none() && waiting.is_empty();
                        match (idle, why) {
                            (true, None) => {
                                if !start(&shared, &mut to_rmcp, id, &line).await {
                                    return;
                                }
                            }
                            (false, _) if waiting.len() < WAITING_SLOTS => {
                                waiting.push_back(Waiting { id, line, accepted: Instant::now(), refusal: why });
                                shared.stats.peak_waiting.fetch_max(waiting.len() as u64, Ordering::Relaxed);
                            }
                            (idle, why) => {
                                let why = if idle { why.unwrap_or(Refusal::Busy) } else { Refusal::Busy };
                                if out.send(refusal(&shared, &answer, why, &value)).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    Message::Request { .. }
                        if method_is(&value, "initialize")
                            && value
                                .pointer("/params/clientInfo")
                                .is_none_or(|info| serde_json::from_value::<Implementation>(info.clone()).is_err()) =>
                    {
                        if !control() {
                            return;
                        }
                        if out.send(refusal(&shared, &answer, Refusal::Identity, &value)).await.is_err() {
                            return;
                        }
                    }
                    // 2026-07-28 has no ping; before the first lifecycle request rmcp would still answer one with {}.
                    Message::Request { id, method } if method == "ping" && inline_2026(&value) => {
                        if !control() {
                            return;
                        }
                        shared.stats.method_not_found.fetch_add(1, Ordering::Relaxed);
                        if out.send(Out { line: method_not_found(&id), id: None }).await.is_err() {
                            return;
                        }
                    }
                    Message::Request { .. } if passed && !control_well_formed(&line, &value) => {
                        if !control() {
                            return;
                        }
                        if out.send(refusal(&shared, &answer, Refusal::Invalid, &value)).await.is_err() {
                            return;
                        }
                    }
                    _ if passed => {
                        if !control() {
                            return;
                        }
                        if let Message::Request { id, .. } = &message {
                            let mut open = shared.open_control.lock().unwrap();
                            // As many unanswered control requests as one window admits; one more ends the session.
                            if open.len() >= WINDOW_MESSAGES as usize {
                                drop(open);
                                return shared.end(SessionEnd::ControlWindow);
                            }
                            open.push(id.clone());
                        }
                        if write_line(&mut to_rmcp, &line).await.is_err() {
                            return shared.end(SessionEnd::RmcpClosed);
                        }
                    }
                    Message::Notification { method } if method == "notifications/cancelled" => {
                        if !control() {
                            return;
                        }
                        let Some(target) = value.pointer("/params/requestId").filter(|t| !t.is_null()).cloned() else {
                            // No request to cancel: dropped in both revisions.
                            shared.stats.dropped.fetch_add(1, Ordering::Relaxed);
                            continue;
                        };
                        if let Some(i) = waiting.iter().position(|w| w.id == target) {
                            waiting.remove(i);
                            continue;
                        }
                        let pass = {
                            let mut active = shared.active.lock().unwrap();
                            match active.as_mut() {
                                Some(slot) if slot.id == target && !slot.cancelled => {
                                    slot.cancelled = true;
                                    true
                                }
                                _ => false,
                            }
                        };
                        if pass && write_line(&mut to_rmcp, &line).await.is_err() {
                            return shared.end(SessionEnd::RmcpClosed);
                        }
                    }
                    Message::Request { id, .. } => {
                        if !control() {
                            return;
                        }
                        shared.stats.method_not_found.fetch_add(1, Ordering::Relaxed);
                        if out.send(Out { line: method_not_found(&id), id: None }).await.is_err() {
                            return;
                        }
                    }
                    Message::Notification { .. } => {
                        if !control() {
                            return;
                        }
                        shared.stats.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    Message::Response { .. } => return shared.end(SessionEnd::HostResponse),
                }
            }
        }
    }
}

async fn host_responses(shared: Arc<HostShared>, from_rmcp: ReadHalf<SimplexStream>, out: OutTx) {
    let mut reader = BufReader::new(from_rmcp);
    loop {
        let line = match read_line(&mut reader, RESPONSE_CAP, None, |_| {}).await {
            Read::Line(line) => line,
            Read::Bad(Violation::Oversize) => return shared.end(SessionEnd::OutputTooLarge),
            Read::Eof | Read::Bad(_) => return shared.end(SessionEnd::RmcpClosed),
        };
        let (line, id) = match classify(&line) {
            Ok((Message::Response { id }, value)) => {
                (own_meta_refusal(&value).unwrap_or(line), Some(id))
            }
            _ => (line, None),
        };
        let answered = id.clone();
        if out.send(Out { line, id }).await.is_err() {
            return;
        }
        if let Some(id) = answered {
            let mut open = shared.open_control.lock().unwrap();
            if let Some(i) = open.iter().position(|o| *o == id) {
                open.remove(i);
            }
        }
    }
}

async fn host_writer<W: AsyncWrite + Unpin>(
    shared: Arc<HostShared>,
    mut output: W,
    mut queue: mpsc::Receiver<Out>,
) {
    let mut end = shared.end.subscribe();
    loop {
        // The writer stops, closing the Host output, as soon as the session has ended.
        let next = tokio::select! {
            biased;
            _ = end.wait_for(Option::is_some) => return,
            next = queue.recv() => next,
        };
        let Some(out) = next else { return };
        if out.line.len() > RESPONSE_CAP {
            return shared.end(SessionEnd::OutputTooLarge);
        }
        if !matches!(
            timeout(WRITE_DEADLINE, write_line(&mut output, &out.line)).await,
            Ok(Ok(()))
        ) {
            return shared.end(SessionEnd::WriteBlocked);
        }
        if let Some(id) = out.id {
            shared.free_if(&id, false);
        }
        shared.out_pending.fetch_sub(1, Ordering::SeqCst);
    }
}

// --------------------------------------------------------------- synth pipe

/// Why the synth connection closed; once closed it stays closed for the process (R6 closed latch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthClose {
    Framing(Violation),
    SynthRequest,
    OutsideWindow,
    OutsideQueue,
    Exited,
    Negotiation,
    Shutdown,
    /// A write to synth did not finish by its deadline; a partly written line cannot be taken back.
    WriteStalled,
}

/// Downstream messages per method, counted by the send function at send start, and the messages it never sent.
#[derive(Debug, Default)]
pub struct SendCounters {
    pub tools_list: AtomicU64,
    pub tools_call: AtomicU64,
    pub cancelled: AtomicU64,
    pub other: AtomicU64,
    pub withheld: AtomicU64,
}

/// One request's downstream accounting: its deadline, the messages sent for it, every byte received from synth for it
/// and whether tools/list_changed arrived meanwhile.
#[derive(Debug)]
pub struct RequestReceive {
    pub bytes: AtomicU64,
    pub list_changed: AtomicBool,
    /// Narrowed only, never extended ([`Self::narrow`]).
    deadline: Mutex<Instant>,
    /// Messages sent for this request at the send boundary, negotiation and cancellations included.
    messages: AtomicU32,
    /// Requests among them: the guard's evidence that a call reached send start.
    requests: AtomicU32,
    /// tools/call requests among them.
    calls: AtomicU32,
    /// Messages held back for the cancellation of each tools/call of this request still in flight.
    reserved: AtomicU32,
    /// Identifies this request's own downstream requests at the send boundary ([`SCOPE_KEY`]).
    serial: u64,
    ended: AtomicBool,
    /// The Host cancelled this request ([`SynthState::abandon`]).
    abandoned: AtomicBool,
    /// A message was withheld because [`REQUEST_MESSAGES`] were spent.
    over_budget: AtomicBool,
    wake: Notify,
    /// The id of the request most recently sent in this scope, and the raw evidence of its reply.
    current: Mutex<Option<String>>,
    reply: Mutex<Option<Reply>>,
}

/// The guard's raw view of a complete reply to the current call, decided before any SDK decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// A JSON-RPC error rather than a result.
    pub error: bool,
    /// The reply line's length, newline excluded.
    pub bytes: usize,
}

impl RequestReceive {
    fn new(deadline: Instant, serial: u64) -> Self {
        Self {
            serial,
            ended: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            list_changed: AtomicBool::new(false),
            deadline: Mutex::new(deadline),
            messages: AtomicU32::new(0),
            requests: AtomicU32::new(0),
            calls: AtomicU32::new(0),
            reserved: AtomicU32::new(0),
            over_budget: AtomicBool::new(false),
            wake: Notify::new(),
            current: Mutex::new(None),
            reply: Mutex::new(None),
        }
    }

    pub fn deadline(&self) -> Instant {
        *self.deadline.lock().unwrap()
    }

    /// Moves the deadline earlier, never later (m2-run-code R8: a run's scope narrows to `started` + 5 s).
    pub fn narrow(&self, deadline: Instant) {
        let mut d = self.deadline.lock().unwrap();
        *d = (*d).min(deadline);
    }

    /// The value of [`SCOPE_KEY`] that marks this request's downstream requests.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// Messages sent for this request at the send boundary.
    pub fn messages(&self) -> u32 {
        self.messages.load(Ordering::Relaxed)
    }

    /// Requests sent for this request at the send boundary.
    pub fn requests(&self) -> u32 {
        self.requests.load(Ordering::Relaxed)
    }

    /// tools/call requests sent for this request at the send boundary.
    pub fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }

    /// Messages this request may still send, the reserved cancellations excluded.
    pub fn room(&self) -> u32 {
        REQUEST_MESSAGES.saturating_sub(self.messages() + self.reserved.load(Ordering::Relaxed))
    }

    pub fn abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Relaxed)
    }

    pub fn over_budget(&self) -> bool {
        self.over_budget.load(Ordering::Relaxed)
    }

    fn charge(&self, bytes: usize) {
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        if self.over_cap() {
            self.wake.notify_one();
        }
    }

    /// The reply of the request most recently sent in this scope, once a complete line with its id arrived.
    pub fn reply(&self) -> Option<Reply> {
        *self.reply.lock().unwrap()
    }

    pub fn over_cap(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) > REQUEST_RECEIVE_CAP
    }

    pub fn tripped(&self) -> bool {
        self.over_cap() || self.list_changed.load(Ordering::Relaxed) || self.over_budget()
    }

    /// Resolves once the receive cap is exceeded, the tool list changed or the message budget is spent.
    pub async fn wait_tripped(&self) {
        while !self.tripped() {
            self.wake.notified().await;
        }
    }
}

/// State shared by the synth guard and its owner; lives for the whole process.
#[derive(Debug)]
pub struct SynthState {
    pub sent: SendCounters,
    pub late: AtomicU64,
    pub received_bytes: AtomicU64,
    /// Outside-request notifications in the guard's queue, not yet written into the pipe to rmcp.
    pub held_outside: AtomicUsize,
    closed: watch::Sender<Option<SynthClose>>,
    /// Requests sent and not yet answered or cancelled: the request scope that sent each, and whether it holds a
    /// reserved message for its cancellation.
    in_flight: Mutex<HashMap<String, (Arc<RequestReceive>, bool)>>,
    request: Mutex<Option<Arc<RequestReceive>>>,
    /// Requests not yet ended, by serial: the only owners a tagged downstream request can have.
    scopes: Mutex<HashMap<u64, Arc<RequestReceive>>>,
    serials: AtomicU64,
    /// The request that started the connection, which owns the SDK's untagged negotiation messages.
    negotiator: Mutex<Option<Arc<RequestReceive>>>,
    window: Mutex<Window>,
}

impl SynthState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sent: SendCounters::default(),
            late: AtomicU64::new(0),
            received_bytes: AtomicU64::new(0),
            held_outside: AtomicUsize::new(0),
            closed: watch::channel(None).0,
            in_flight: Mutex::new(HashMap::new()),
            request: Mutex::new(None),
            scopes: Mutex::new(HashMap::new()),
            serials: AtomicU64::new(0),
            negotiator: Mutex::new(None),
            window: Mutex::new(Window::new()),
        })
    }

    /// Closes the connection (first reason wins); the guard stops both directions and rmcp sees end of input.
    pub fn close(&self, why: SynthClose) {
        self.closed.send_if_modified(|c| {
            let first = c.is_none();
            if first {
                *c = Some(why);
            }
            first
        });
    }

    pub fn closed(&self) -> Option<SynthClose> {
        *self.closed.borrow()
    }

    pub fn watch_closed(&self) -> watch::Receiver<Option<SynthClose>> {
        self.closed.subscribe()
    }

    /// Makes a request the active one, with its deadline, until [`Self::end_request`].
    pub fn begin_request(&self, deadline: Instant) -> Arc<RequestReceive> {
        let serial = self.serials.fetch_add(1, Ordering::Relaxed);
        let receive = Arc::new(RequestReceive::new(deadline, serial));
        self.scopes.lock().unwrap().insert(serial, receive.clone());
        *self.request.lock().unwrap() = Some(receive.clone());
        receive
    }

    /// Ends a request: a downstream message of it the SDK still had queued is withheld when it reaches the guard.
    pub fn end_request(&self, receive: &RequestReceive) {
        receive.ended.store(true, Ordering::Relaxed);
        self.scopes.lock().unwrap().remove(&receive.serial);
        let mut active = self.request.lock().unwrap();
        if active.as_ref().is_some_and(|a| a.serial == receive.serial) {
            *active = None;
        }
    }

    /// Marks `receive` abandoned by the Host's cancellation and returns its R8 `call_state`, decided in the same
    /// in_flight section as send start and reply acceptance: a call whose complete reply was accepted before is
    /// `response_received`, one sent and not yet answered `outcome_unknown`, and with no call sent `not_dispatched`.
    /// Its later downstream lines (except cancellations) are withheld and later replies discarded.
    pub fn abandon(&self, receive: &RequestReceive) -> &'static str {
        let _flight = self.in_flight.lock().unwrap();
        receive.abandoned.store(true, Ordering::Relaxed);
        if receive.calls() == 0 {
            crate::result::NOT_DISPATCHED
        } else if receive.reply().is_some() {
            crate::result::RESPONSE_RECEIVED
        } else {
            crate::result::OUTCOME_UNKNOWN
        }
    }

    /// The id of a tools/call of `receive` still in flight, whose cancellation it owes after a deadline or limit.
    pub fn owed_cancel(&self, receive: &RequestReceive) -> Option<Value> {
        self.in_flight
            .lock()
            .unwrap()
            .iter()
            .find(|(_, (owner, reserved))| *reserved && owner.serial == receive.serial)
            .and_then(|(key, _)| serde_json::from_str(key).ok())
    }

    /// Makes `receive` the owner of the connection's negotiation messages, which the SDK sends untagged.
    pub fn set_negotiator(&self, receive: &Arc<RequestReceive>) {
        *self.negotiator.lock().unwrap() = Some(receive.clone());
    }

    fn active(&self) -> Option<Arc<RequestReceive>> {
        self.request.lock().unwrap().clone()
    }

    fn charge_outside(&self, bytes: usize) -> bool {
        self.window.lock().unwrap().charge(bytes)
    }

    /// The one send function: every message to synth passes here at send start. A message belongs to the active request,
    /// a cancellation to the request that sent the cancelled call; it is charged to that request's
    /// [`REQUEST_MESSAGES`] and counted per method. Each tools/call in flight holds one of them for its cancellation. A message outside any request, over the budget, or (except a
    /// cancellation) past its request's deadline or limit is withheld: never sent. A request's id becomes the in-flight
    /// id a reply must match. `None` for a line that is not one JSON-RPC message.
    fn send(&self, line: &[u8]) -> Option<Outbound> {
        let (message, mut value) = classify(line).ok()?;
        let tag = value
            .pointer_mut("/params/_meta")
            .and_then(Value::as_object_mut)
            .and_then(|meta| meta.remove(SCOPE_KEY));
        if tag.is_some() {
            strip_empty(&mut value);
        }
        let cancel = matches!(&message, Message::Notification { method } if method == "notifications/cancelled");
        // One in_flight section orders this send against reply acceptance and against `abandon`.
        let mut flight = self.in_flight.lock().unwrap();
        let (owner, reserved) = if cancel {
            let target = value.pointer("/params/requestId").map(Value::to_string);
            match target.and_then(|t| flight.remove(&t)) {
                Some((owner, reserved)) => (Some(owner), reserved),
                None => (None, false),
            }
        } else if let Some(tag) = &tag {
            // The request's own scope, never the one active now: an ended request's queued line is withheld.
            let owner = tag
                .as_u64()
                .and_then(|s| self.scopes.lock().unwrap().get(&s).cloned());
            (owner, false)
        } else {
            let owner = self.negotiator.lock().unwrap().clone();
            (owner.filter(|o| !o.ended.load(Ordering::Relaxed)), false)
        };
        let call = matches!(&message, Message::Request { method, .. } if method == "tools/call");
        let now = Instant::now();
        let charged = owner.filter(|o| {
            let ended = !cancel && (now >= o.deadline() || o.tripped() || o.abandoned());
            // A tools/call needs room for itself and its possible cancellation, which then always fits.
            let fits = reserved || o.room() >= if call { 2 } else { 1 };
            if !ended && !fits {
                o.over_budget.store(true, Ordering::Relaxed);
                o.wake.notify_one();
            }
            !ended && fits
        });
        let Some(owner) = charged else {
            self.sent.withheld.fetch_add(1, Ordering::Relaxed);
            return Some(Outbound::Withhold);
        };
        // Only this task sends; a reply may release a reservation meanwhile, which only adds room.
        owner.messages.fetch_add(1, Ordering::Relaxed);
        if reserved {
            owner.reserved.fetch_sub(1, Ordering::Relaxed);
        }
        let c = &self.sent;
        match message {
            Message::Request { id, method } => {
                let key = id.to_string();
                *owner.current.lock().unwrap() = Some(key.clone());
                *owner.reply.lock().unwrap() = None;
                owner.requests.fetch_add(1, Ordering::Relaxed);
                if call {
                    owner.reserved.fetch_add(1, Ordering::Relaxed);
                    owner.calls.fetch_add(1, Ordering::Relaxed);
                }
                flight.insert(key, (owner.clone(), call));
                match method.as_str() {
                    "tools/list" => &c.tools_list,
                    "tools/call" => &c.tools_call,
                    _ => &c.other,
                }
            }
            _ if cancel => &c.cancelled,
            _ => &c.other,
        }
        .fetch_add(1, Ordering::Relaxed);
        // A cancellation usually follows its request's deadline; it gets a bounded write of its own.
        let deadline = if cancel {
            now + WRITE_DEADLINE
        } else {
            owner.deadline()
        };
        let line = match tag {
            Some(_) => serde_json::to_vec(&value).ok()?,
            None => line.to_vec(),
        };
        Some(Outbound::Write(deadline, line))
    }
}

/// Removes the `_meta` and `params` objects the tag removal left empty, so synth sees what the SDK wrote.
fn strip_empty(value: &mut Value) {
    let Some(params) = value.get_mut("params").and_then(Value::as_object_mut) else {
        return;
    };
    if params
        .get("_meta")
        .is_some_and(|m| m.as_object().is_some_and(|m| m.is_empty()))
    {
        params.remove("_meta");
    }
    if params.is_empty()
        && let Some(v) = value.as_object_mut()
    {
        v.remove("params");
    }
}

/// What the send function decided for one line rmcp wrote.
enum Outbound {
    /// Write this line to synth by this deadline.
    Write(Instant, Vec<u8>),
    Withhold,
}

/// The synth guard's pipes toward the rmcp client: rmcp reads `rmcp_input` and writes `rmcp_output`.
pub struct SynthPipes {
    pub rmcp_input: ReadHalf<SimplexStream>,
    pub rmcp_output: WriteHalf<SimplexStream>,
}

/// Starts the synth guard between synth's stdout/stdin and rmcp.
pub fn spawn_synth_guard<R, W>(state: Arc<SynthState>, from_synth: R, to_synth: W) -> SynthPipes
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (rmcp_input, to_rmcp) = pipe();
    let (from_rmcp, rmcp_output) = pipe();
    let (queue_tx, queue_rx) = mpsc::channel(FORWARD_SLOTS);
    tokio::spawn(synth_inbound(state.clone(), from_synth, queue_tx));
    tokio::spawn(synth_forward(state.clone(), queue_rx, to_rmcp));
    tokio::spawn(synth_outbound(state, from_rmcp, to_synth));
    SynthPipes {
        rmcp_input,
        rmcp_output,
    }
}

/// A line passed on toward rmcp; `outside` marks an outside-request notification held in the guard's queue.
type Forward = (Vec<u8>, bool);

async fn synth_inbound<R: AsyncRead + Unpin>(
    state: Arc<SynthState>,
    from_synth: R,
    queue: mpsc::Sender<Forward>,
) {
    if let Some(why) = synth_inbound_lines(&state, from_synth, &queue).await {
        state.close(why);
    }
    // On end of input the forwarder drains what was admitted, then closes the connection as Exited.
}

async fn synth_inbound_lines<R: AsyncRead + Unpin>(
    state: &SynthState,
    from_synth: R,
    queue: &mpsc::Sender<Forward>,
) -> Option<SynthClose> {
    let mut reader = BufReader::new(from_synth);
    let mut closed = state.watch_closed();
    loop {
        let read = tokio::select! {
            r = read_line(&mut reader, LINE_CAP, Some(SYNTH_LINE_DEADLINE), |n| {
                state.received_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }) => r,
            _ = closed.wait_for(Option::is_some) => return None,
        };
        let line = match read {
            Read::Line(line) => line,
            Read::Eof => return None,
            Read::Bad(v) => return Some(SynthClose::Framing(v)),
        };
        let (message, value) = match classify(&line) {
            Ok(m) => m,
            Err(v) => return Some(SynthClose::Framing(v)),
        };
        let mut outside = false;
        // Every byte was counted on arrival; the line is attributed to a request only once its id is known, so a late
        // reply never charges, trips or completes the request active now. The newline counts too.
        let bytes = line.len() + 1;
        match message {
            Message::Response { id } => {
                let key = id.to_string();
                // One in_flight section decides acceptance, ordered against send start and `abandon`. Only an accepted
                // completion releases the id and its reserved cancellation. A reply to a request past its deadline or
                // limit, or abandoned, is discarded and the call's owed cancellation stays for the send boundary.
                let discarded = {
                    let mut flight = state.in_flight.lock().unwrap();
                    let entry = flight.get(&key).cloned();
                    let active = state
                        .active()
                        .filter(|a| entry.as_ref().is_some_and(|(o, _)| Arc::ptr_eq(o, a)));
                    if let Some(r) = &active {
                        r.charge(bytes);
                    }
                    let accepted = active.clone().filter(|r| {
                        Instant::now() < r.deadline() && !r.tripped() && !r.abandoned()
                    });
                    match accepted {
                        Some(r) => {
                            if let Some((_, true)) = flight.remove(&key) {
                                r.reserved.fetch_sub(1, Ordering::Relaxed);
                            }
                            if r.current.lock().unwrap().as_deref() == Some(key.as_str()) {
                                *r.reply.lock().unwrap() = Some(Reply {
                                    error: value.get("error").is_some(),
                                    bytes: line.len(),
                                });
                            }
                            None
                        }
                        None => {
                            if let Some((_, false)) = entry {
                                flight.remove(&key);
                            }
                            Some(active.is_some())
                        }
                    }
                };
                if let Some(charged) = discarded {
                    state.late.fetch_add(1, Ordering::Relaxed);
                    // Late or unknown: never completes or changes another request.
                    if !charged && !state.charge_outside(line.len()) {
                        return Some(SynthClose::OutsideWindow);
                    }
                    continue;
                }
            }
            Message::Notification { method } => match state.active() {
                Some(r) => {
                    r.charge(bytes);
                    if method == "notifications/tools/list_changed" {
                        r.list_changed.store(true, Ordering::Relaxed);
                        r.wake.notify_one();
                    }
                }
                None => {
                    if !state.charge_outside(line.len()) {
                        return Some(SynthClose::OutsideWindow);
                    }
                    if state.held_outside.load(Ordering::Relaxed) >= OUTSIDE_QUEUE {
                        return Some(SynthClose::OutsideQueue);
                    }
                    state.held_outside.fetch_add(1, Ordering::Relaxed);
                    outside = true;
                }
            },
            Message::Request { .. } => return Some(SynthClose::SynthRequest),
        }
        let queued = tokio::select! {
            r = queue.send((line, outside)) => r.is_ok(),
            _ = closed.wait_for(Option::is_some) => return None,
        };
        if !queued {
            return None;
        }
    }
}

/// Writes admitted lines into the pipe to rmcp; the guard's ownership of a line ends when it is written there.
async fn synth_forward(
    state: Arc<SynthState>,
    mut queue: mpsc::Receiver<Forward>,
    mut to_rmcp: WriteHalf<SimplexStream>,
) {
    let mut closed = state.watch_closed();
    loop {
        let next = tokio::select! {
            biased;
            _ = closed.wait_for(Option::is_some) => break,
            next = queue.recv() => next,
        };
        let Some((line, outside)) = next else {
            state.close(SynthClose::Exited);
            break;
        };
        let written = tokio::select! {
            biased;
            _ = closed.wait_for(Option::is_some) => break,
            r = write_line(&mut to_rmcp, &line) => r.is_ok(),
        };
        if outside {
            state.held_outside.fetch_sub(1, Ordering::Relaxed);
        }
        if !written {
            state.close(SynthClose::Exited);
            break;
        }
    }
    // Dropping a simplex half does not end the other one; rmcp needs end of input to fail in-flight requests.
    let _ = to_rmcp.shutdown().await;
}

async fn synth_outbound<W: AsyncWrite + Unpin>(
    state: Arc<SynthState>,
    from_rmcp: ReadHalf<SimplexStream>,
    mut to_synth: W,
) {
    let mut reader = BufReader::new(from_rmcp);
    let mut closed = state.watch_closed();
    loop {
        let read = tokio::select! {
            r = read_line(&mut reader, LINE_CAP, None, |_| {}) => r,
            _ = closed.wait_for(Option::is_some) => return,
        };
        let Read::Line(line) = read else {
            return state.close(SynthClose::Shutdown);
        };
        let (deadline, line) = match state.send(&line) {
            Some(Outbound::Write(deadline, line)) => (deadline, line),
            Some(Outbound::Withhold) => continue,
            None => return state.close(SynthClose::Shutdown),
        };
        let written = tokio::select! {
            r = timeout_at(deadline, write_line(&mut to_synth, &line)) => r,
            _ = closed.wait_for(Option::is_some) => return,
        };
        match written {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return state.close(SynthClose::Exited),
            // Closing releases every send queued behind this one: the owner tears down the client and synth.
            Err(_) => return state.close(SynthClose::WriteStalled),
        }
    }
}

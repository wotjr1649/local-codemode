//! R7 I/O guard: the Gateway's own code between each pipe and rmcp.
//!
//! Host pipe: framing, the message-class table, admission (1 active + 32 waiting), the control window and the
//! single stdout writer. Synth pipe: framing, reply matching, late replies, the outside-request window and the one
//! send function every downstream message passes. rmcp only sees lines the guard passed on, through in-memory
//! pipes of at most [`PIPE_CAP`] bytes each way.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
}

/// Builds the guard's own `Busy` answer line for a work request (id, method); its shape is R8's, owned by the caller.
pub type BusyAnswer = Arc<dyn Fn(&Value, &str) -> Vec<u8> + Send + Sync>;

/// Builds the guard's own answer line to a malformed tools/call from its id and the whole message.
pub type InvalidAnswer = Arc<dyn Fn(&Value, &Value) -> Vec<u8> + Send + Sync>;

/// A tools/call rmcp would refuse itself (echoing parts of the input): params not an object, a name that is not a
/// string, or arguments present and not an object.
pub fn malformed_call(message: &Value) -> bool {
    match message.get("params") {
        Some(Value::Object(p)) => {
            !p.get("name").is_some_and(Value::is_string)
                || p.get("arguments").is_some_and(|a| !a.is_object())
        }
        _ => true,
    }
}

/// Observations for tests and records.
#[derive(Debug, Default)]
pub struct HostStats {
    pub received_bytes: AtomicU64,
    pub busy: AtomicU64,
    pub method_not_found: AtomicU64,
    pub invalid_calls: AtomicU64,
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

    /// The session end, once the guard has decided one.
    pub fn ended(&self) -> Option<SessionEnd> {
        *self.shared.end.borrow()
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

struct Waiting {
    id: Value,
    method: String,
    line: Vec<u8>,
    accepted: Instant,
}

impl HostGuard {
    /// Starts the Host guard on the Host's input and output (stdin and stdout in `serve`).
    pub fn spawn<R, W>(input: R, output: W, busy: BusyAnswer, invalid: InvalidAnswer) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let shared = Arc::new(HostShared {
            end: watch::channel(None).0,
            active: Mutex::new(None),
            slot_freed: Notify::new(),
            stats: HostStats::default(),
        });
        let (rmcp_input, to_rmcp) = pipe();
        let (from_rmcp, rmcp_output) = pipe();
        let (frame_tx, frame_rx) = mpsc::channel(1);
        let (out_tx, out_rx) = mpsc::channel(OUTPUT_QUEUE);
        tokio::spawn(host_framer(shared.clone(), input, frame_tx));
        tokio::spawn(host_dispatch(
            shared.clone(),
            frame_rx,
            to_rmcp,
            out_tx.clone(),
            busy,
            invalid,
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
                if frames.send((m, v, line)).await.is_err() {
                    return;
                }
            }
            Err(v) => return shared.end(SessionEnd::Framing(v)),
        }
    }
}

fn method_not_found(id: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32601, "message": "Method not found"}
    }))
    .unwrap_or_default()
}

async fn host_dispatch(
    shared: Arc<HostShared>,
    mut frames: mpsc::Receiver<(Message, Value, Vec<u8>)>,
    mut to_rmcp: WriteHalf<SimplexStream>,
    out: mpsc::Sender<Out>,
    busy: BusyAnswer,
    invalid: InvalidAnswer,
) {
    let mut waiting: VecDeque<Waiting> = VecDeque::new();
    let mut window = Window::new();
    let answer = |line: Vec<u8>, id: Value| Out { line, id: Some(id) };
    loop {
        // Free a finished active slot and promote the oldest waiting request.
        let promote = {
            let mut active = shared.active.lock().unwrap();
            if active.as_ref().is_some_and(|s| s.freed) {
                *active = None;
            }
            if active.is_none()
                && let Some(next) = waiting.pop_front()
            {
                *active = Some(Slot {
                    id: next.id,
                    cancelled: false,
                    freed: false,
                });
                Some(next.line)
            } else {
                None
            }
        };
        if let Some(line) = promote
            && write_line(&mut to_rmcp, &line).await.is_err()
        {
            return shared.end(SessionEnd::RmcpClosed);
        }
        if shared.end.borrow().is_some() {
            return;
        }
        let expiry = waiting.front().map(|w| w.accepted + WAIT_LIMIT);
        let has_room = out.capacity() > 0;
        tokio::select! {
            biased;
            _ = shared.slot_freed.notified() => {}
            _ = async { sleep_until(expiry.unwrap_or_else(Instant::now)).await }, if expiry.is_some() => {
                if let Some(w) = waiting.pop_front() {
                    shared.stats.busy.fetch_add(1, Ordering::Relaxed);
                    if out.send(answer(busy(&w.id, &w.method), w.id)).await.is_err() {
                        return;
                    }
                }
            }
            // A full output queue stops stdin reading until there is room again.
            _ = out.reserve(), if !has_room => {}
            frame = frames.recv(), if has_room => {
                let Some((message, value, line)) = frame else { return };
                let bytes = line.len();
                let mut control = || {
                    let ok = window.charge(bytes);
                    if !ok {
                        shared.end(SessionEnd::ControlWindow);
                    }
                    ok
                };
                match message {
                    // Answered here like a -32601: never passed to rmcp, no admission slot.
                    Message::Request { id, method } if method == "tools/call" && malformed_call(&value) => {
                        if !control() {
                            return;
                        }
                        shared.stats.invalid_calls.fetch_add(1, Ordering::Relaxed);
                        if out.send(answer(invalid(&id, &value), id)).await.is_err() {
                            return;
                        }
                    }
                    Message::Request { id, method } if method == "tools/list" || method == "tools/call" => {
                        let start_now = shared.active.lock().unwrap().is_none() && waiting.is_empty();
                        if start_now {
                            *shared.active.lock().unwrap() = Some(Slot { id, cancelled: false, freed: false });
                            if write_line(&mut to_rmcp, &line).await.is_err() {
                                return shared.end(SessionEnd::RmcpClosed);
                            }
                        } else if waiting.len() < WAITING_SLOTS {
                            waiting.push_back(Waiting { id, method, line, accepted: Instant::now() });
                            shared.stats.peak_waiting.fetch_max(waiting.len() as u64, Ordering::Relaxed);
                        } else {
                            shared.stats.busy.fetch_add(1, Ordering::Relaxed);
                            if out.send(answer(busy(&id, &method), id)).await.is_err() {
                                return;
                            }
                        }
                    }
                    Message::Request { method, .. } | Message::Notification { method }
                        if matches!(method.as_str(), "initialize" | "ping" | "server/discover" | "notifications/initialized") =>
                    {
                        if !control() {
                            return;
                        }
                        if write_line(&mut to_rmcp, &line).await.is_err() {
                            return shared.end(SessionEnd::RmcpClosed);
                        }
                    }
                    Message::Notification { method } if method == "notifications/cancelled" => {
                        if !control() {
                            return;
                        }
                        let target = value.pointer("/params/requestId").cloned().unwrap_or(Value::Null);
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
                        if out.send(answer(method_not_found(&id), id)).await.is_err() {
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

async fn host_responses(
    shared: Arc<HostShared>,
    from_rmcp: ReadHalf<SimplexStream>,
    out: mpsc::Sender<Out>,
) {
    let mut reader = BufReader::new(from_rmcp);
    loop {
        let line = match read_line(&mut reader, RESPONSE_CAP, None, |_| {}).await {
            Read::Line(line) => line,
            Read::Bad(Violation::Oversize) => return shared.end(SessionEnd::OutputTooLarge),
            Read::Eof | Read::Bad(_) => return shared.end(SessionEnd::RmcpClosed),
        };
        let id = match classify(&line) {
            Ok((Message::Response { id }, _)) => Some(id),
            _ => None,
        };
        if out.send(Out { line, id }).await.is_err() {
            return;
        }
    }
}

async fn host_writer<W: AsyncWrite + Unpin>(
    shared: Arc<HostShared>,
    mut output: W,
    mut queue: mpsc::Receiver<Out>,
) {
    while let Some(out) = queue.recv().await {
        if shared.end.borrow().is_some() {
            return;
        }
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
}

/// Downstream messages per method, counted by the send function at send start.
#[derive(Debug, Default)]
pub struct SendCounters {
    pub tools_list: AtomicU64,
    pub tools_call: AtomicU64,
    pub cancelled: AtomicU64,
    pub other: AtomicU64,
}

/// Receive accounting of the active request: every byte from synth while it is active, and whether
/// tools/list_changed arrived meanwhile.
#[derive(Debug, Default)]
pub struct RequestReceive {
    pub bytes: AtomicU64,
    pub list_changed: AtomicBool,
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
    /// The reply of the request most recently sent in this scope, once a complete line with its id arrived.
    pub fn reply(&self) -> Option<Reply> {
        *self.reply.lock().unwrap()
    }

    pub fn over_cap(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) > REQUEST_RECEIVE_CAP
    }

    pub fn tripped(&self) -> bool {
        self.over_cap() || self.list_changed.load(Ordering::Relaxed)
    }

    /// Resolves once the receive cap is exceeded or the tool list changed.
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
    in_flight: Mutex<HashSet<String>>,
    request: Mutex<Option<Arc<RequestReceive>>>,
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
            in_flight: Mutex::new(HashSet::new()),
            request: Mutex::new(None),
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

    /// Makes a request the active one for receive accounting until [`Self::end_request`].
    pub fn begin_request(&self) -> Arc<RequestReceive> {
        let receive = Arc::new(RequestReceive::default());
        *self.request.lock().unwrap() = Some(receive.clone());
        receive
    }

    pub fn end_request(&self) {
        *self.request.lock().unwrap() = None;
    }

    fn active(&self) -> Option<Arc<RequestReceive>> {
        self.request.lock().unwrap().clone()
    }

    fn charge_bytes(&self, n: usize) {
        self.received_bytes.fetch_add(n as u64, Ordering::Relaxed);
        if let Some(r) = self.active() {
            r.bytes.fetch_add(n as u64, Ordering::Relaxed);
            if r.over_cap() {
                r.wake.notify_one();
            }
        }
    }

    fn charge_outside(&self, bytes: usize) -> bool {
        self.window.lock().unwrap().charge(bytes)
    }

    /// The one send function: every message to synth passes here at send start, where it is counted per method
    /// and its request id becomes the in-flight id a reply must match.
    fn send(&self, line: &[u8]) -> bool {
        let Ok((message, value)) = classify(line) else {
            return false;
        };
        let c = &self.sent;
        match message {
            Message::Request { id, method } => {
                self.in_flight.lock().unwrap().insert(id.to_string());
                if let Some(r) = self.active() {
                    *r.current.lock().unwrap() = Some(id.to_string());
                    *r.reply.lock().unwrap() = None;
                }
                match method.as_str() {
                    "tools/list" => &c.tools_list,
                    "tools/call" => &c.tools_call,
                    _ => &c.other,
                }
            }
            Message::Notification { method } if method == "notifications/cancelled" => {
                if let Some(id) = value.pointer("/params/requestId") {
                    self.in_flight.lock().unwrap().remove(&id.to_string());
                }
                &c.cancelled
            }
            _ => &c.other,
        }
        .fetch_add(1, Ordering::Relaxed);
        true
    }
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
            r = read_line(&mut reader, LINE_CAP, Some(SYNTH_LINE_DEADLINE), |n| state.charge_bytes(n)) => r,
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
        match message {
            Message::Response { id } => {
                let key = id.to_string();
                if !state.in_flight.lock().unwrap().remove(&key) {
                    // Late or unknown: never completes or changes another request.
                    state.late.fetch_add(1, Ordering::Relaxed);
                    if !state.charge_outside(line.len()) {
                        return Some(SynthClose::OutsideWindow);
                    }
                    continue;
                }
                if let Some(r) = state.active()
                    && r.current.lock().unwrap().as_deref() == Some(key.as_str())
                {
                    *r.reply.lock().unwrap() = Some(Reply {
                        error: value.get("error").is_some(),
                        bytes: line.len(),
                    });
                }
            }
            Message::Notification { method } => match state.active() {
                Some(r) => {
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
        if !state.send(&line) {
            return state.close(SynthClose::Shutdown);
        }
        let written = tokio::select! {
            r = write_line(&mut to_synth, &line) => r.is_ok(),
            _ = closed.wait_for(Option::is_some) => return,
        };
        if !written {
            return state.close(SynthClose::Exited);
        }
    }
}

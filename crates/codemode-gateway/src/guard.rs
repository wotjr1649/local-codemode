//! R7 I/O guard: the Gateway's own code between each pipe and rmcp.
//!
//! Host pipe: framing, the message-class table, admission (places by class and one waiting queue), the control window and the
//! single stdout writer. Synth pipe: framing, reply matching, late replies, the outside-request window and the one
//! send function every downstream message passes, where each request's message budget and write deadline apply. rmcp only sees lines the guard passed on, through in-memory
//! pipes of at most [`PIPE_CAP`] bytes each way.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use rmcp::model::{
    ClientJsonRpcMessage, ClientRequest, Implementation, JsonRpcMessage, ProtocolVersion,
};

use crate::broker::{Permit, Principal};
use crate::downstream::STDIO_REVISIONS;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf,
    SimplexStream, WriteHalf, simplex,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

const MIB: usize = 1024 * 1024;
/// Longest accepted line on either pipe, newline excluded.
pub const LINE_CAP: usize = MIB + 4 * 1024;
/// long-parallel-runs S3: a server's line over [`LINE_CAP`] is read and dropped up to this many bytes.
pub const DROP_CAP: usize = 16 * MIB;
/// Capacity of each in-memory pipe between the guard and rmcp.
pub const PIPE_CAP: usize = LINE_CAP;
/// Longest response line the writer passes to the Host.
pub const RESPONSE_CAP: usize = MIB;
pub const HOST_LINE_DEADLINE: Duration = Duration::from_secs(2);
pub const SYNTH_LINE_DEADLINE: Duration = Duration::from_secs(5);
pub const WAITING_SLOTS: usize = 32;
/// long-parallel-runs S4: requests active at once, by class. A run waits for its place as long as it waits for a
/// Worker; any other request [`WAIT_LIMIT`].
pub const RUN_PLACES: usize = crate::pool::SCRIPTS_PER_WORKER * crate::pool::WORKERS_PER_SESSION;
pub const DIRECT_PLACES: usize = 4;
pub const READ_PLACES: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// `run_code`.
    Run,
    /// H Broker-direct calls and the session's first `tools/list`, which reach downstream servers; also the default
    /// for a name no other class takes.
    Direct,
    /// A later `tools/list`: it reads memory only.
    Read,
}

impl Place {
    fn places(self) -> usize {
        match self {
            Self::Run => RUN_PLACES,
            Self::Direct => DIRECT_PLACES,
            Self::Read => READ_PLACES,
        }
    }

    fn wait(self) -> Duration {
        match self {
            Self::Run => crate::pool::WORKER_WAIT,
            Self::Direct | Self::Read => WAIT_LIMIT,
        }
    }

    /// The class of a work request; `listed` says an earlier `tools/list` was admitted to the queue.
    fn of(method: &str, value: &Value, listed: bool) -> Self {
        if method == "tools/list" {
            return if listed { Self::Read } else { Self::Direct };
        }
        match value.pointer("/params/name").and_then(Value::as_str) {
            Some(crate::tools::RUN_CODE) => Self::Run,
            _ => Self::Direct,
        }
    }
}
pub const WAIT_LIMIT: Duration = Duration::from_secs(5);
pub const OUTPUT_QUEUE: usize = 40;
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// The id namespace the guard makes up for the SDK. A Host may use an id inside it like any other (nothing is refused):
/// such an id is always remapped to a fresh SDK serial, so a Host-chosen id (work or control) can never occupy an
/// SDK id the guard hands out, and every SDK id in the namespace is one the guard made up.
const RESERVED_PREFIX: &str = "codemode-gw-";
pub const WINDOW: Duration = Duration::from_secs(5);
pub const WINDOW_MESSAGES: u32 = 32;
pub const WINDOW_BYTES: u64 = MIB as u64;
/// Cumulative bytes received from synth while one request is active.
pub const REQUEST_RECEIVE_CAP: u64 = MIB as u64;
/// Downstream messages one request may send, counted at the send boundary: negotiation and cancellations included.
pub const REQUEST_MESSAGES: u32 = 32;
/// long-parallel-runs S2: a run's own, since each of its 128 calls uses at least one.
pub const RUN_MESSAGES: u32 = 160;
/// Request `_meta` key carrying [`RequestReceive::serial`] from the Gateway's own downstream requests to the send
/// boundary, which removes it before synth sees the line.
pub const SCOPE_KEY: &str = "io.github.wotjr1649.local-codemode/scope";
/// Request `_meta` key carrying the bounded internal serial of the one operation a decision was issued for, beside
/// [`SCOPE_KEY`]; the send boundary removes it too.
pub(crate) const OP_KEY: &str = "io.github.wotjr1649.local-codemode/op";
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
    classify_wire(line, false)
}

fn classify_wire(line: &[u8], exact: bool) -> Result<(Message, Value), Violation> {
    let value: Value = if exact {
        crate::settings::strict_json(line).ok_or(Violation::Unparsable)?
    } else {
        serde_json::from_slice(line).map_err(|_| Violation::Unparsable)?
    };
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
    /// long-parallel-runs S3: a reply over the cap, read to its newline and not kept: its id and its bytes read.
    Dropped {
        id: u64,
        bytes: usize,
    },
}

/// long-parallel-runs S3: which request a line over the cap answers, read byte by byte with no copy of the line. It
/// checks only what decides that: an object that closes at the newline, one top-level `id`, no top-level `method`
/// and no escape in a top-level key. The line is never parsed, so nothing else about it changes which call it answers.
#[derive(Default)]
struct IdScan {
    opened: bool,
    /// Open brackets of either kind; 0 after the object closed.
    depth: usize,
    string: bool,
    escaped: bool,
    /// The current depth-1 string: its first bytes, its length and whether it holds a backslash.
    text: [u8; 6],
    len: usize,
    backslash: bool,
    /// A depth-1 string has just closed: a `:` makes it a top-level key.
    key: bool,
    id: ScanId,
}

#[derive(Clone, Copy, Default)]
enum ScanId {
    #[default]
    None,
    /// `"id":` was read.
    Expected,
    Digits(u64),
    /// Whitespace ended the digits.
    Ended(u64),
    Done(u64),
}

impl IdScan {
    /// False at the first byte that breaks the rule.
    fn feed(&mut self, bytes: &[u8]) -> bool {
        bytes.iter().all(|&b| self.byte(b))
    }

    /// The id, once the whole line was fed.
    fn id(&self) -> Option<u64> {
        match self.id {
            ScanId::Done(id) if self.depth == 0 => Some(id),
            _ => None,
        }
    }

    fn byte(&mut self, b: u8) -> bool {
        if !self.opened {
            self.opened = true;
            self.depth = 1;
            return b == b'{';
        }
        let space = matches!(b, b' ' | b'\t' | b'\r');
        if self.depth == 0 {
            return space;
        }
        if self.string {
            if self.escaped {
                self.escaped = false;
            } else if b == b'\\' {
                self.escaped = true;
                self.backslash = true;
            } else if b == b'"' {
                self.string = false;
                self.key = self.depth == 1;
                return true;
            }
            if self.depth == 1 {
                if let Some(slot) = self.text.get_mut(self.len) {
                    *slot = b;
                }
                self.len += 1;
            }
            return true;
        }
        if space {
            if let ScanId::Digits(n) = self.id {
                self.id = ScanId::Ended(n);
            }
            return true;
        }
        let key = std::mem::take(&mut self.key);
        let digit = b.is_ascii_digit().then(|| u64::from(b.wrapping_sub(b'0')));
        match (self.id, digit) {
            (ScanId::Expected, Some(d)) => self.id = ScanId::Digits(d),
            (ScanId::Expected, None) => return false,
            // No leading zero, and within u64.
            (ScanId::Digits(n), Some(d)) => {
                match n.checked_mul(10).and_then(|m| m.checked_add(d)) {
                    Some(m) if n != 0 => self.id = ScanId::Digits(m),
                    _ => return false,
                }
            }
            (ScanId::Digits(n) | ScanId::Ended(n), _) => {
                if !matches!(b, b',' | b'}' | b']') {
                    return false;
                }
                self.id = ScanId::Done(n);
            }
            _ => {}
        }
        match b {
            b'"' => {
                self.string = true;
                if self.depth == 1 {
                    self.len = 0;
                    self.backslash = false;
                }
            }
            b'{' | b'[' => self.depth += 1,
            b'}' | b']' => self.depth -= 1,
            b':' if key => {
                if self.backslash {
                    return false;
                }
                match self.text.get(..self.len) {
                    Some(b"id") if matches!(self.id, ScanId::None) => self.id = ScanId::Expected,
                    Some(b"id" | b"method") => return false,
                    _ => {}
                }
            }
            _ => {}
        }
        true
    }
}

/// Reads one line of at most `cap` bytes. `count` sees every received byte before any parsing; with a
/// `limit`, the line must complete within it from its first byte. With `drop_long`, a longer line that may be a
/// reply is scanned to its newline within [`DROP_CAP`] instead. Not cancellation safe: callers drop the reader.
async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    cap: usize,
    drop_long: bool,
    limit: Option<Duration>,
    mut count: impl FnMut(usize),
) -> Read {
    let mut line = Vec::new();
    // Once the line passed the cap: its scan and its bytes so far.
    let mut dropped: Option<(IdScan, usize)> = None;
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
        if dropped.is_none() && line.len() + content > cap {
            let mut scan = IdScan::default();
            if !drop_long || !scan.feed(&line) {
                return Read::Bad(Violation::Oversize);
            }
            dropped = Some((scan, line.len()));
            line = Vec::new();
        }
        match &mut dropped {
            None => line.extend_from_slice(&buf[..content]),
            Some((scan, len)) => {
                *len += content;
                if *len > DROP_CAP || !scan.feed(&buf[..content]) {
                    return Read::Bad(Violation::Oversize);
                }
            }
        }
        reader.consume(take);
        if done {
            return match dropped {
                None => Read::Line(line),
                Some((scan, len)) => {
                    scan.id()
                        .map_or(Read::Bad(Violation::Oversize), |id| Read::Dropped {
                            id,
                            bytes: len + 1,
                        })
                }
            };
        }
    }
}

/// The first Host line under the guard's own framing limits (at most [`LINE_CAP`] bytes, complete within
/// [`HOST_LINE_DEADLINE`] of its first byte), read before the session exists so the Host can be taken from its client
/// identity (S2). A completed line is handed back in front of the rest of `input`, so the guard reads the same stream.
/// A line that is over the cap, late (no newline within the limit), cut by EOF or absent is None and stays the
/// guard's terminal framing refusal: the bytes read are replayed once and then the stream ends, so the guard ends the
/// session at once (Oversize, Incomplete, or Eof for no byte) and never starts a fresh 2 s receipt from a partial line
/// or recovers from bytes that arrive later.
pub async fn first_line<R: AsyncRead + Unpin>(
    mut input: R,
) -> (
    Option<Vec<u8>>,
    tokio::io::Chain<std::io::Cursor<Vec<u8>>, tokio::io::Take<R>>,
) {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut deadline = None;
    let line = loop {
        if let Some(end) = seen.iter().position(|&b| b == b'\n') {
            break (end <= LINE_CAP).then(|| seen[..end].to_vec());
        }
        if seen.len() > LINE_CAP {
            break None;
        }
        let read = match deadline {
            Some(end) => timeout_at(end, input.read(&mut chunk)).await,
            None => Ok(input.read(&mut chunk).await),
        };
        match read {
            Ok(Ok(n)) if n > 0 => {
                deadline.get_or_insert_with(|| Instant::now() + HOST_LINE_DEADLINE);
                seen.extend_from_slice(&chunk[..n]);
            }
            _ => break None,
        }
    };
    let rest = if line.is_some() { u64::MAX } else { 0 };
    (line, std::io::Cursor::new(seen).chain(input.take(rest)))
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
    /// The waiting queue was full on arrival, or a waiting request could not start within its class's wait.
    Busy,
    /// A `run_code` that found no place within its 60 s.
    Places,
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

/// Why a prepared success is replaced, before its first byte, by the classified error that came first (R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trip {
    /// The tool list changed.
    MetadataChanged,
    /// The receive cap or the message budget was reached.
    Limit,
    /// The downstream binding was lost while a discovery result awaited publication.
    Unavailable,
}

/// The whole replacement line (no delimiter) of a prepared success, built by the handler that prepared it.
pub(crate) type Replace = Arc<dyn Fn(Trip) -> Vec<u8> + Send + Sync>;

/// The connections a discovery result took its metadata from (p4-server-registry S8): the close of any of them before
/// the result's first byte replaces the whole result ([`RequestBudget::trip_for`]). A connection the discovery did not
/// list on, or one lost while its listing across servers still built the result, is not in it. Empty for a delivered
/// tool reply. A result built from catalog entries (server-scale S6) is bound to each entry's server instead.
pub(crate) type Binding = Vec<BindingEntry>;

/// What one part of a discovery result took its metadata from.
#[derive(Clone, Debug)]
pub(crate) enum BindingEntry {
    /// A connection the result listed on live: its close before the first byte loses the result.
    Live(std::sync::Weak<SynthState>),
    /// A catalog entry: its server's `tools/list_changed` count, and the count its listing saw. A notification beyond
    /// it, on any connection of that server, replaces the result; a close (a normal stop included) loses nothing.
    Listed(Arc<AtomicU64>, u64),
}

/// server-scale S4: what a prepared reply carries that only its delivery spends. Dropped without
/// [`Delivery::delivered`] (the reply was replaced, suppressed or dropped), it is given back.
pub(crate) trait Delivery: Send + Sync {
    fn delivered(&self);
}

/// One admission of a work request. Its `serial` is its own bounded identity: nothing queued for the Host is ever
/// matched to a slot by the reusable Host id alone. It retires once, when both halves are settled.
struct Slot {
    class: Place,
    /// When the Host's request was accepted, before any wait for this place.
    accepted: Instant,
    /// The Host's id: what the Host sees on the reply and in its cancel.
    id: Value,
    /// The id the SDK sees: the Host's own unless a retired admission the SDK may still answer carried it.
    sdk: Value,
    serial: u64,
    cancelled: bool,
    /// Retired: both halves settled. The dispatcher then admits the next request.
    freed: bool,
    /// The first positive byte of this admission's reply was handed to the Host output.
    committed: bool,
    /// The handler of this very request began (rmcp ran one) and ended.
    began: bool,
    /// The handler half: the handler ended, or the reply was rmcp's own rejection and no handler exists.
    handler_done: bool,
    /// A reply of rmcp was bound to this admission (at most one).
    replied: bool,
    /// The output half: the reply was written, suppressed or dropped, or none can still be committed.
    settled: bool,
    request: Option<Arc<RequestBudget>>,
    /// A prepared success a tools change or cap trip replaces before its first byte.
    replace: Option<Replace>,
    /// The binding of a prepared discovery success: the close of any of its connections replaces it too.
    binding: Binding,
    /// The first classified replacement, chosen once and kept for every later poll before the first byte.
    chosen: Option<Vec<u8>>,
    /// Spent when the prepared reply's first byte is handed off; dropped (given back) otherwise.
    delivery: Option<Box<dyn Delivery>>,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slot")
            .field("serial", &self.serial)
            .field("cancelled", &self.cancelled)
            .field("freed", &self.freed)
            .field("committed", &self.committed)
            .finish_non_exhaustive()
    }
}

struct HostShared {
    exact: bool,
    order: Arc<Mutex<()>>,
    end: watch::Sender<Option<SessionEnd>>,
    /// Bumped when the active request is cancelled: it wakes a blocked synth writer.
    revoked: watch::Sender<u64>,
    /// The admitted requests; a freed one is removed before the next promotion.
    active: Mutex<Vec<Slot>>,
    /// Direct requests that wait: a collection step holds no place while one does.
    direct_waiting: AtomicUsize,
    /// The instant the first session end was accepted, published under the order together with its reason: whoever
    /// sees the reason sees this instant, whatever watcher or consumer has or has not run.
    ended_at: std::sync::OnceLock<Instant>,
    slot_freed: Notify,
    stats: HostStats,
    /// The acknowledgement of the one `initialize` passed to the SDK, so that its refusal can be waited for until the
    /// writer has handled it (see [`HostHandle::initialize_published`]).
    init: Mutex<InitAck>,
    /// For [`HostHandle::settled`]: Host bytes framed, frames framed and fully handled, the waiting count after the
    /// last handled frame, control requests passed to rmcp and not yet answered, and lines queued for the writer.
    framed_bytes: AtomicU64,
    frames_in: AtomicU64,
    frames_done: AtomicU64,
    waiting: AtomicUsize,
    /// Control requests passed to the SDK and unanswered: the id the SDK knows and the Host's own.
    open_control: Mutex<Vec<(Value, Value)>>,
    out_pending: AtomicUsize,
    /// Work admissions so far: the next slot's serial.
    admitted: AtomicU64,
    /// Set for good at the first retirement of an admission the SDK has not answered: from then on every request is
    /// sent under an id made up by the guard and never used twice, so no late reply or callback of an earlier
    /// obligation can meet a later one. Before it nothing is rewritten.
    internal: AtomicBool,
    /// Counter of the SDK ids the guard makes up (never reused).
    fresh: AtomicU64,
    /// server-scale S5: a collection step holds a direct place ([`Gate::try_hold`]).
    held: AtomicBool,
}

/// The sender (with the SDK id its reply will carry) until that reply is queued, then only the receiver.
#[derive(Default)]
struct InitAck {
    ack: Option<(Value, oneshot::Sender<()>)>,
    done: Option<oneshot::Receiver<()>>,
}

impl HostShared {
    /// Registers the acknowledgement of an `initialize` passed to the SDK under `sdk` (the first one only).
    fn expect_init(&self, sdk: &Value) {
        let mut init = self.init.lock().unwrap();
        if init.ack.is_none() && init.done.is_none() {
            let (tx, rx) = oneshot::channel();
            init.ack = Some((sdk.clone(), tx));
            init.done = Some(rx);
        }
    }

    /// The acknowledgement sender when `id` is the reply to that `initialize`.
    fn take_init_ack(&self, id: &Value) -> Option<oneshot::Sender<()>> {
        let mut init = self.init.lock().unwrap();
        if init.ack.as_ref().is_some_and(|(sdk, _)| sdk == id) {
            return init.ack.take().map(|(_, tx)| tx);
        }
        None
    }

    fn end(&self, why: SessionEnd) {
        let _gate = self.order.lock().unwrap();
        let at = Instant::now();
        let first = self.end.send_if_modified(|e| {
            let first = e.is_none();
            if first {
                let _ = self.ended_at.set(at);
                *e = Some(why);
            }
            first
        });
        // The loss of authority is stamped by the end itself, with the instant that was published with the reason.
        if first {
            for slot in self.active.lock().unwrap().iter() {
                if let Some(request) = &slot.request {
                    request.stamp(at);
                    request.mark_end(EndCause::Session);
                }
            }
        }
    }

    /// Retires the slot once, when both halves are settled: the handler ended (or never existed) and the output was
    /// written, suppressed or can never be committed. The caller holds the `active` lock that proves `slot`.
    fn retire(&self, slot: &mut Slot) {
        if slot.settled && slot.handler_done && !slot.freed {
            slot.freed = true;
            if !slot.replied {
                self.internal.store(true, Ordering::SeqCst);
            }
            self.slot_freed.notify_one();
        }
    }

    /// The id the SDK is given for a new request with this Host id, decided before anything is sent: the Host's own
    /// until the first retirement of an unanswered admission, then an id made up here that is never used twice. A
    /// Host id inside the guard's namespace is remapped even before that switch. None when the serial is exhausted:
    /// the counter is checked, never wraps and never hands an id out twice.
    fn sdk_id(&self, host: &Value) -> Option<Value> {
        if !self.internal.load(Ordering::SeqCst) && !reserved(host) {
            return Some(host.clone());
        }
        let serial = self
            .fresh
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_add(1))
            .ok()?
            + 1;
        Some(json!(format!("{RESERVED_PREFIX}{serial}")))
    }

    /// The owner of one reply rmcp wrote, decided now, in the order of the Host's own acceptance, and carried with the
    /// line to the writer; None for a reply nothing owns (it is dropped, never written). A control reply is matched by
    /// its open control request, a work reply only to an active admission with its id that has not been answered, so a
    /// stale reply of an earlier request never takes a later admission that reuses its id.
    fn bind_reply(&self, id: &Value) -> Option<(Owner, Option<Value>)> {
        let _gate = self.order.lock().unwrap_or_else(|e| e.into_inner());
        if self.end.borrow().is_some() {
            return None;
        }
        if let Some((_, host)) = self
            .open_control
            .lock()
            .unwrap()
            .iter()
            .find(|(sdk, _)| sdk == id)
        {
            return Some((Owner::Control, (host != id).then(|| host.clone())));
        }
        let mut active = self.active.lock().unwrap();
        if let Some(slot) = active
            .iter_mut()
            .find(|s| s.sdk == *id && !s.freed && !s.replied)
        {
            slot.replied = true;
            // A reply from a request whose handler never began is the SDK's own rejection: its handler half ends with it.
            if !slot.began {
                slot.handler_done = true;
            }
            if slot.cancelled {
                slot.settled = true;
                self.retire(slot);
                return None;
            }
            // The Host sees its own id, whatever the SDK was given.
            let host = (slot.sdk != slot.id).then(|| slot.id.clone());
            return Some((Owner::Work(slot.serial), host));
        }
        // A late reply of a retired admission: its id is never used again, so nothing is bound to it.
        None
    }

    /// The last point before a line's first byte at which the Host guard can still withhold it, taken under the
    /// order gate together with the adapter poll that follows. False: suppress the line (the admission ended, was
    /// cancelled or retired). A prepared success a tools change or cap trip beat is replaced in `line`.
    fn claim(&self, owner: &Owner, line: &mut Vec<u8>) -> bool {
        let Owner::Work(serial) = owner else {
            return true;
        };
        let mut active = self.active.lock().unwrap();
        let Some(slot) = active
            .iter_mut()
            .find(|s| s.serial == *serial && !s.freed && !s.cancelled)
        else {
            return false;
        };
        // The first classified replacement stands: a later cause changes neither the error nor its detail.
        if slot.chosen.is_none()
            && let Some(replace) = &slot.replace
            && let Some(trip) = slot
                .request
                .as_ref()
                .and_then(|r| r.trip_for(&slot.binding))
        {
            slot.chosen = Some(replace(trip));
            // The prepared reply will not go out.
            slot.delivery = None;
        }
        if let Some(chosen) = &slot.chosen {
            *line = chosen.clone();
            line.push(b'\n');
        }
        true
    }

    /// The first positive byte of a reply was handed off: it is committed, and nothing later replaces it.
    fn commit(&self, owner: &Owner) {
        if let Owner::Work(serial) = owner
            && let Some(slot) = self
                .active
                .lock()
                .unwrap()
                .iter_mut()
                .find(|s| s.serial == *serial)
        {
            slot.committed = true;
            if let Some(delivery) = slot.delivery.take() {
                delivery.delivered();
            }
        }
    }

    /// The reply's disposition is final (written and flushed, suppressed or dropped): the output half is settled.
    fn settle_output(&self, owner: &Owner) {
        if let Owner::Work(serial) = owner
            && let Some(slot) = self
                .active
                .lock()
                .unwrap()
                .iter_mut()
                .find(|s| s.serial == *serial)
        {
            slot.settled = true;
            self.retire(slot);
        }
    }

    /// The requests whose reply is still unpublished, their handler's scope ended or not: a tools change that arrives
    /// now still reaches them.
    fn awaiting(&self) -> Vec<Arc<RequestBudget>> {
        self.active
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.freed && !s.cancelled && !s.committed)
            .filter_map(|s| s.request.clone())
            .collect()
    }
}

/// Who a queued Host output line belongs to, decided when its line was read from rmcp.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Owner {
    /// The one reply of the work admission with this serial.
    Work(u64),
    /// The reply to an open control request.
    Control,
    /// The guard's own answer, or an rmcp line no request owns (a notification, an error without an id).
    Guard,
}

/// The caller's handle on a running Host guard.
#[derive(Clone)]
pub struct HostHandle {
    shared: Arc<HostShared>,
}

impl HostHandle {
    /// Called by the request handler when it begins, in the Host's own order: the admission this very callback was
    /// scheduled for. Returns its entry ticket and the Host's id, or none when the callback must do no work and
    /// take no scope: its admission was cancelled before it entered, the session ended, or no such admission is
    /// active (an earlier admission's callback). Whatever the answer, a callback that did run is the handler half of
    /// its own admission and still ends it with [`Self::handler_ended`].
    pub fn handler_began(&self, id: &Value) -> Option<(u64, Value)> {
        let _gate = self.shared.order.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = self.shared.active.lock().unwrap();
        let slot = active.iter_mut().find(|s| s.sdk == *id && !s.freed)?;
        slot.began = true;
        if slot.cancelled || self.shared.end.borrow().is_some() {
            return None;
        }
        Some((slot.serial, slot.id.clone()))
    }

    /// Called by the request handler when it has ended: the handler half of the admission is settled. rmcp writes
    /// no response for a cancelled request, so with its output half settled by the cancellation this frees the slot;
    /// an uncancelled one is freed when its response has been written.
    ///
    /// This is the seam of a stand-in SDK that runs no handler of its own. It names the admission by the SDK's id
    /// alone, as the Gateway's own handlers do through [`Self::handler_exit`]: the id the SDK actually received for
    /// the request. A Host id, or the id of an earlier admission that a later one reuses, completes nothing.
    pub fn handler_ended(&self, id: &Value) {
        if let Some(slot) = self
            .shared
            .active
            .lock()
            .unwrap()
            .iter_mut()
            .find(|s| !s.freed && s.sdk == *id)
        {
            slot.handler_done = true;
            self.shared.retire(slot);
        }
    }

    /// The Gateway handler callback's end, whatever it did: it names the admission by the SDK's id alone, so a callback
    /// of an earlier admission (whose id is never used again) ends nothing of a later one.
    pub(crate) fn handler_exit(&self, id: &Value) {
        if let Some(slot) = self
            .shared
            .active
            .lock()
            .unwrap()
            .iter_mut()
            .find(|s| s.sdk == *id && !s.freed)
        {
            slot.handler_done = true;
            self.shared.retire(slot);
        }
    }

    /// Prepares the replacement of the active request's success: if a tools change or a cap trip is accepted, or a
    /// connection of `binding` closes, before the reply's first byte, `replace` builds the classified line that goes
    /// instead.
    pub(crate) fn prepare_replacement(&self, id: &Value, replace: Replace, binding: Binding) {
        if let Some(slot) = self
            .shared
            .active
            .lock()
            .unwrap()
            .iter_mut()
            .find(|s| s.sdk == *id && !s.freed && !s.replied)
        {
            slot.replace = Some(replace);
            slot.binding = binding;
        }
    }

    /// Hands the active request's prepared reply `delivery`, spent with its first byte (server-scale S4); with no such
    /// reply pending it is dropped, and so given back.
    pub(crate) fn deliver_with(&self, id: &Value, delivery: Box<dyn Delivery>) {
        if let Some(slot) = self
            .shared
            .active
            .lock()
            .unwrap()
            .iter_mut()
            .find(|s| s.sdk == *id && !s.freed && !s.replied)
        {
            slot.delivery = Some(delivery);
        }
    }

    /// When the Host's request of admission `ticket` was accepted.
    pub(crate) fn accepted(&self, ticket: u64) -> Option<Instant> {
        let active = self.shared.active.lock().unwrap();
        active
            .iter()
            .find(|s| s.serial == ticket)
            .map(|s| s.accepted)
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
            && s.active.lock().unwrap().iter().all(|a| a.freed)
            && s.open_control.lock().unwrap().is_empty()
            && s.out_pending.load(Ordering::SeqCst) == 0
    }

    /// The session end, once the guard has decided one.
    pub fn ended(&self) -> Option<SessionEnd> {
        *self.shared.end.borrow()
    }

    /// The instant the first session end was accepted (the guard's own acceptance, not a later observation of it).
    pub fn ended_at(&self) -> Option<Instant> {
        self.shared.ended_at.get().copied()
    }

    /// Ends the session from outside the guard (a console event, R8); the first end recorded wins.
    pub fn end(&self, why: SessionEnd) {
        self.shared.end(why);
    }

    /// Waits until the writer has handled the reply to the SDK's refused `initialize` (written and flushed, or
    /// suppressed). A session end accepted meanwhile stops the wait, as does the writer's own stop or one write
    /// deadline; no other line is waited for. Returns at once when no `initialize` was registered or this was called
    /// before.
    pub(crate) async fn initialize_published(&self) {
        let done = self.shared.init.lock().unwrap().done.take();
        let Some(done) = done else { return };
        let mut end = self.shared.end.subscribe();
        let _ = timeout(WRITE_DEADLINE, async {
            tokio::select! {
                _ = done => {}
                _ = end.wait_for(Option::is_some) => {}
            }
        })
        .await;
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
    owner: Owner,
    /// Fired once the writer has handled the line (written and flushed, or suppressed); dropped unfired when the
    /// writer stops first.
    done: Option<oneshot::Sender<()>>,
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
    class: Place,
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
        Self::for_policy(input, output, answer, false)
    }

    pub(crate) fn for_policy<R, W>(input: R, output: W, answer: Answer, exact: bool) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let shared = Arc::new(HostShared {
            exact,
            order: Arc::default(),
            end: watch::channel(None).0,
            revoked: watch::channel(0).0,
            active: Mutex::default(),
            ended_at: std::sync::OnceLock::new(),
            slot_freed: Notify::new(),
            stats: HostStats::default(),
            init: Mutex::new(InitAck::default()),
            framed_bytes: AtomicU64::new(0),
            frames_in: AtomicU64::new(0),
            frames_done: AtomicU64::new(0),
            waiting: AtomicUsize::new(0),
            direct_waiting: AtomicUsize::new(0),
            open_control: Mutex::new(Vec::new()),
            out_pending: AtomicUsize::new(0),
            admitted: AtomicU64::new(0),
            internal: AtomicBool::new(false),
            fresh: AtomicU64::new(0),
            held: AtomicBool::new(false),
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
        let read = read_line(
            &mut reader,
            LINE_CAP,
            false,
            Some(HOST_LINE_DEADLINE),
            |n| {
                shared
                    .stats
                    .received_bytes
                    .fetch_add(n as u64, Ordering::Relaxed);
            },
        )
        .await;
        let line = match read {
            Read::Line(line) => line,
            Read::Eof => return shared.end(SessionEnd::Eof),
            Read::Bad(v) => return shared.end(SessionEnd::Framing(v)),
            // The Host's lines are never scanned and dropped.
            Read::Dropped { .. } => return shared.end(SessionEnd::Framing(Violation::Oversize)),
        };
        match classify_wire(&line, shared.exact) {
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

/// The line rmcp gets in place of a `server/discover` result that names only older revisions we speak: what a server of
/// those revisions answers. rmcp would end the start on the result itself; after this line it sends `initialize`.
fn older_only(value: &Value) -> Option<Vec<u8>> {
    let named = value.pointer("/result/supportedVersions")?.as_array()?;
    let has = |r: &ProtocolVersion| named.iter().any(|v| v.as_str() == Some(r.as_str()));
    let [modern, older @ ..] = &STDIO_REVISIONS;
    (!has(modern) && older.iter().any(has)).then(|| method_not_found(&value["id"]))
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
        Refusal::Busy | Refusal::Places => &stats.busy,
        Refusal::Invalid => &stats.invalid_calls,
        Refusal::InputTooLarge => &stats.too_large,
        Refusal::Identity => &stats.identity,
    }
    .fetch_add(1, Ordering::Relaxed);
    Out {
        line: answer(why, message),
        owner: Owner::Guard,
        done: None,
    }
}

/// Whether `class` has a free place; a collection step holds one of the direct ones.
fn room(active: &[Slot], class: Place, held: bool) -> bool {
    let taken = active
        .iter()
        .filter(|s| s.class == class && !s.freed)
        .count();
    taken + usize::from(held && class == Place::Direct) < class.places()
}

/// What a request of `class` that found no place in time is told.
fn busy(class: Place) -> Refusal {
    match class {
        Place::Run => Refusal::Places,
        Place::Direct | Place::Read => Refusal::Busy,
    }
}

/// Makes a work request active and passes it to rmcp.
async fn start(
    shared: &HostShared,
    to_rmcp: &mut WriteHalf<SimplexStream>,
    id: Value,
    line: &[u8],
    class: Place,
    accepted: Instant,
) -> bool {
    let serial = shared.admitted.fetch_add(1, Ordering::SeqCst) + 1;
    // Bound before anything is sent: the SDK's id for this very admission.
    let Some(sdk) = shared.sdk_id(&id) else {
        // No SDK serial is left: nothing more can be told apart safely.
        shared.end(SessionEnd::RmcpClosed);
        return false;
    };
    let wire = if sdk == id {
        line.to_vec()
    } else {
        with_id(line, &sdk)
    };
    shared.active.lock().unwrap().push(Slot {
        class,
        accepted,
        id,
        sdk,
        serial,
        cancelled: false,
        freed: false,
        committed: false,
        began: false,
        handler_done: false,
        replied: false,
        settled: false,
        request: None,
        replace: None,
        binding: Vec::new(),
        chosen: None,
        delivery: None,
    });
    let ok = write_line(to_rmcp, &wire).await.is_ok();
    if !ok {
        shared.end(SessionEnd::RmcpClosed);
    }
    ok
}

/// Whether a Host id lies in the namespace the guard makes up SDK ids in.
fn reserved(id: &Value) -> bool {
    id.as_str().is_some_and(|s| s.starts_with(RESERVED_PREFIX))
}

/// The line with its top-level `id` replaced; unchanged when it is not a JSON object.
fn with_id(line: &[u8], id: &Value) -> Vec<u8> {
    match serde_json::from_slice::<Value>(line) {
        Ok(mut value) if value.is_object() => {
            value["id"] = id.clone();
            serde_json::to_vec(&value).unwrap_or_else(|_| line.to_vec())
        }
        _ => line.to_vec(),
    }
}

async fn host_dispatch(
    shared: Arc<HostShared>,
    frames: mpsc::Receiver<(Message, Value, Vec<u8>)>,
    mut to_rmcp: WriteHalf<SimplexStream>,
    out: OutTx,
    answer: Answer,
) {
    host_dispatch_loop(shared, frames, &mut to_rmcp, out, answer).await;
    // Dropping a simplex half does not end the other one; rmcp needs end of input once the session is over.
    let _ = to_rmcp.shutdown().await;
}

async fn host_dispatch_loop(
    shared: Arc<HostShared>,
    mut frames: mpsc::Receiver<(Message, Value, Vec<u8>)>,
    to_rmcp: &mut WriteHalf<SimplexStream>,
    out: OutTx,
    answer: Answer,
) {
    let mut waiting: VecDeque<Waiting> = VecDeque::new();
    let mut took_frame = false;
    let mut listed = false;
    let mut window = Window::new();
    let refuse_waiting = |w: Waiting, why: Refusal| {
        let message = serde_json::from_slice(&w.line).unwrap_or(Value::Null);
        refusal(&shared, &answer, why, &message)
    };
    // An id already outstanding (the active admission, a waiting request or an open control request) would make
    // the owner of its reply ambiguous: such a request is refused instead of admitted.
    let outstanding = |id: &Value, waiting: &VecDeque<Waiting>| {
        shared
            .active
            .lock()
            .unwrap()
            .iter()
            .any(|s| !s.freed && s.id == *id)
            || waiting.iter().any(|w| w.id == *id)
            || shared
                .open_control
                .lock()
                .unwrap()
                .iter()
                .any(|(_, host)| host == id)
    };
    loop {
        // Free the finished places, then start every waiting request whose class has one, oldest first. One past its
        // wait limit gets Busy and a refused one the guard's answer, decided here so neither reaches rmcp.
        loop {
            let next = {
                let mut active = shared.active.lock().unwrap();
                active.retain(|s| !s.freed);
                let held = shared.held.load(Ordering::SeqCst);
                waiting
                    .iter()
                    .position(|w| room(&active, w.class, held))
                    .and_then(|at| waiting.remove(at))
            };
            let Some(w) = next else { break };
            let why = if Instant::now() >= w.accepted + w.class.wait() {
                Some(busy(w.class))
            } else {
                w.refusal
            };
            match why {
                None => {
                    if !start(&shared, to_rmcp, w.id, &w.line, w.class, w.accepted).await {
                        return;
                    }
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
        let direct = waiting.iter().filter(|w| w.class == Place::Direct).count();
        shared.direct_waiting.store(direct, Ordering::SeqCst);
        if std::mem::take(&mut took_frame) {
            shared.frames_done.fetch_add(1, Ordering::SeqCst);
        }
        let expiry = waiting.iter().map(|w| w.accepted + w.class.wait()).min();
        let has_room = out.capacity() > 0;
        tokio::select! {
            biased;
            _ = shared.slot_freed.notified() => {}
            _ = async { sleep_until(expiry.unwrap_or_else(Instant::now)).await }, if expiry.is_some() => {
                let now = Instant::now();
                if let Some(w) = waiting
                    .iter()
                    .position(|w| now >= w.accepted + w.class.wait())
                    .and_then(|at| waiting.remove(at))
                {
                    let why = busy(w.class);
                    if out.send(refuse_waiting(w, why)).await.is_err() {
                        return;
                    }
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
                        } else if !well_formed(&line, &value) || outstanding(&id, &waiting) {
                            Some(Refusal::Invalid)
                        } else {
                            None
                        };
                        let class = Place::of(&method, &value, listed);
                        listed |= method == "tools/list" && why.is_none();
                        // Free only when nothing of its class already waits.
                        let free = {
                            let active = shared.active.lock().unwrap();
                            room(&active, class, shared.held.load(Ordering::SeqCst))
                                && waiting.iter().all(|w| w.class != class)
                        };
                        match (free, why) {
                            (true, None) => {
                                if !start(&shared, to_rmcp, id, &line, class, Instant::now()).await {
                                    return;
                                }
                            }
                            (false, _) if waiting.len() < WAITING_SLOTS => {
                                waiting.push_back(Waiting { class, id, line, accepted: Instant::now(), refusal: why });
                                shared.stats.peak_waiting.fetch_max(waiting.len() as u64, Ordering::Relaxed);
                            }
                            (free, why) => {
                                let why = if free { why.unwrap_or(Refusal::Busy) } else { Refusal::Busy };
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
                        if out.send(Out { line: method_not_found(&id), owner: Owner::Guard, done: None }).await.is_err() {
                            return;
                        }
                    }
                    Message::Request { id, .. } if passed && (!control_well_formed(&line, &value) || outstanding(&id, &waiting)) => {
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
                        let mut wire = line;
                        if let Message::Request { id, .. } = &message {
                            let Some(sdk) = shared.sdk_id(id) else {
                                return shared.end(SessionEnd::RmcpClosed);
                            };
                            if method_is(&value, "initialize") {
                                shared.expect_init(&sdk);
                            }
                            let mut open = shared.open_control.lock().unwrap();
                            // As many unanswered control requests as one window admits; one more ends the session.
                            if open.len() >= WINDOW_MESSAGES as usize {
                                drop(open);
                                return shared.end(SessionEnd::ControlWindow);
                            }
                            if sdk != *id {
                                wire = with_id(&wire, &sdk);
                            }
                            open.push((sdk, id.clone()));
                        }
                        if write_line(to_rmcp, &wire).await.is_err() {
                            return shared.end(SessionEnd::RmcpClosed);
                        }
                    }
                    // A cancel that takes back a waiting or active request is not charged to the control window: there is
                    // at most one per request, and a Host may cancel more runs at once than one window admits.
                    Message::Notification { method } if method == "notifications/cancelled" => {
                        let Some(target) = value.pointer("/params/requestId").filter(|t| !t.is_null()).cloned() else {
                            if !control() {
                                return;
                            }
                            // No request to cancel: dropped in both revisions.
                            shared.stats.dropped.fetch_add(1, Ordering::Relaxed);
                            continue;
                        };
                        if let Some(i) = waiting.iter().position(|w| w.id == target) {
                            waiting.remove(i);
                            continue;
                        }
                        // A cancel after the reply's first byte is a completed-request cancel and changes nothing. Before
                        // it the reply is suppressed. A handler that has already ended leaves rmcp exactly one reply to
                        // write, which the writer then suppresses: the cancel is not passed on, and the slot waits for
                        // that reply, so a stale reply can never meet a later admission that reuses the id.
                        let (pass, forward, sdk) = {
                            let _gate=shared.order.lock().unwrap();
                            let mut active = shared.active.lock().unwrap();
                            let found = active.iter_mut().find(|s| {
                                s.id == target && !s.cancelled && !s.freed && !s.committed
                            });
                            match found {
                                Some(slot) => {
                                    slot.cancelled = true;
                                    // The loss of authority is stamped by the cancellation itself.
                                    if let Some(request) = &slot.request {
                                        let at = Instant::now();
                                        request.stamp(at);
                                        request.mark_end(EndCause::User);
                                    }
                                    let answered = slot.replied || (slot.began && slot.handler_done);
                                    if !answered {
                                        // No reply can still be committed: the output half ends with the cancellation.
                                        slot.settled = true;
                                        shared.retire(slot);
                                    }
                                    (true, !answered, (slot.sdk != slot.id).then(|| slot.sdk.clone()))
                                }
                                _ => (false, false, None),
                            }
                        };
                        if pass {
                            shared.revoked.send_modify(|v| *v = v.wrapping_add(1));
                        } else if !control() {
                            return;
                        }
                        // The SDK knows the request under its own id, which the cancel must name.
                        let wire = match sdk {
                            Some(sdk) => {
                                let mut value = value.clone();
                                value["params"]["requestId"] = sdk;
                                serde_json::to_vec(&value).unwrap_or(line)
                            }
                            None => line,
                        };
                        if forward && write_line(to_rmcp, &wire).await.is_err() {
                            return shared.end(SessionEnd::RmcpClosed);
                        }
                    }
                    Message::Request { id, .. } => {
                        if !control() {
                            return;
                        }
                        shared.stats.method_not_found.fetch_add(1, Ordering::Relaxed);
                        if out.send(Out { line: method_not_found(&id), owner: Owner::Guard, done: None }).await.is_err() {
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
        let line = match read_line(&mut reader, RESPONSE_CAP, false, None, |_| {}).await {
            Read::Line(line) => line,
            Read::Bad(Violation::Oversize) => return shared.end(SessionEnd::OutputTooLarge),
            Read::Eof | Read::Bad(_) | Read::Dropped { .. } => {
                return shared.end(SessionEnd::RmcpClosed);
            }
        };
        let (line, owner, answered) = match classify(&line) {
            Ok((Message::Response { id }, value)) => {
                let line = own_meta_refusal(&value).unwrap_or(line);
                match shared.bind_reply(&id) {
                    Some((owner, host)) => {
                        let line = host.map_or(line.clone(), |host| with_id(&line, &host));
                        (line, owner, Some(id))
                    }
                    // A reply no admission or open control request owns (its request was cancelled and retired, the
                    // session ended) is never written: a Host id alone grants no ownership.
                    None => {
                        shared.stats.dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                }
            }
            _ => (line, Owner::Guard, None),
        };
        let control = owner == Owner::Control;
        // Only the reply to the registered initialize carries an acknowledgement.
        let done = match (&owner, &answered) {
            (Owner::Control, Some(id)) => shared.take_init_ack(id),
            _ => None,
        };
        let queued = Out { line, owner, done };
        if out.send(queued).await.is_err() {
            return;
        }
        if control && let Some(id) = answered {
            let mut open = shared.open_control.lock().unwrap();
            if let Some(i) = open.iter().position(|(sdk, _)| *sdk == id) {
                open.remove(i);
            }
        }
    }
}

/// How one queued line's publication ended.
enum Published {
    /// Every byte was handed off and its flush observed.
    Done,
    /// Withheld before its first byte: its admission ended, was cancelled or retired.
    Suppressed,
    /// The session ended: no further byte goes out, whatever was handed off stays.
    Ended,
    /// A write or flush failed.
    Failed,
}

type Moved = Pin<Box<dyn Future<Output = HostWatch> + Send>>;

/// Hands one line (with its delimiter) to the Host output. Until its first positive handoff the line is checked at
/// every poll, together with the adapter poll and the progress update under the Host's order gate: a cancellation
/// or the session's end accepted first withholds it, a prepared success that a tools change or cap trip beat is
/// replaced, and the first positive byte commits it. After that only the session's end stops it (no splice, no
/// replacement). The flush of handed-off bytes is observed to its end.
async fn publish<W: AsyncWrite + Unpin>(
    shared: &HostShared,
    output: &mut W,
    out: &Out,
) -> Published {
    let mut buf = Vec::with_capacity(out.line.len() + 1);
    buf.extend_from_slice(&out.line);
    buf.push(b'\n');
    let mut off = 0usize;
    let mut moved: Moved = Box::pin(
        HostWatch {
            revoked: shared.revoked.subscribe(),
            end: shared.end.subscribe(),
        }
        .changed(),
    );
    let handed = poll_fn(|cx| {
        // A parked write looks again when a cancellation is accepted or the session ends.
        while let Poll::Ready(next) = moved.as_mut().poll(cx) {
            moved = Box::pin(next.changed());
        }
        loop {
            if off == buf.len() {
                return Poll::Ready(Published::Done);
            }
            let _gate = shared.order.lock().unwrap_or_else(|e| e.into_inner());
            if shared.end.borrow().is_some() {
                return Poll::Ready(Published::Ended);
            }
            if off == 0 && !shared.claim(&out.owner, &mut buf) {
                return Poll::Ready(Published::Suppressed);
            }
            match Pin::new(&mut *output).poll_write(cx, &buf[off..]) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Ok(n)) if n > 0 => {
                    if off == 0 {
                        shared.commit(&out.owner);
                    }
                    off += n;
                }
                Poll::Ready(_) => return Poll::Ready(Published::Failed),
            }
        }
    })
    .await;
    if !matches!(handed, Published::Done) {
        return handed;
    }
    let flushed = poll_fn(|cx| {
        while let Poll::Ready(next) = moved.as_mut().poll(cx) {
            moved = Box::pin(next.changed());
        }
        if shared.end.borrow().is_some() {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut *output).poll_flush(cx)
    })
    .await;
    if flushed.is_ok() {
        Published::Done
    } else {
        Published::Failed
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
        let Some(mut out) = next else { return };
        if out.line.len() > RESPONSE_CAP {
            return shared.end(SessionEnd::OutputTooLarge);
        }
        match timeout(WRITE_DEADLINE, publish(&shared, &mut output, &out)).await {
            Ok(Published::Done | Published::Suppressed) => {}
            Ok(Published::Ended) => return,
            Ok(Published::Failed) | Err(_) => return shared.end(SessionEnd::WriteBlocked),
        }
        shared.settle_output(&out.owner);
        shared.out_pending.fetch_sub(1, Ordering::SeqCst);
        if let Some(done) = out.done.take() {
            let _ = done.send(());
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
    /// The peer ended or never started: its output ended, its start failed, or a remote `server/discover` got no
    /// reply. A link closed this way may start again (S7).
    Exited,
    Negotiation,
    Shutdown,
    /// A write to synth did not finish by its deadline, or lost its owner after a prefix was handed off; a partly
    /// written line cannot be taken back.
    WriteStalled,
    /// The remote transport latched the binding: a violation of its closed HTTP contract.
    Transport,
    /// server-scale S3: the Gateway stopped the link normally (idle, eviction or collection cleanup), with nothing in
    /// flight. Not a failure: a later need starts the link again.
    Stopped,
}

/// What the remote transport may do at the point of a resume GET (P4b S4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Continue {
    /// The GET may be written; one of the request's messages is spent.
    Go,
    /// The request's messages are used up: no GET is written.
    Spent,
    /// Nobody waits any more (the request, its connection or its owner ended or reached a limit or its deadline).
    Gone,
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

/// What one downstream work message must be: the decoded invocation, arguments or cursor included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    List {
        cursor: Option<String>,
    },
    /// `arguments` is the normalized object: an absent member is {}.
    Call {
        name: String,
        arguments: Value,
    },
}

/// The bounded, immutable subject of one single-use decision ([`Permit`]): the exact next work message of one
/// scope, bound to the policy's principal, the connection generation, the scope serial and the relay call. Built
/// from the authorized invocation, and again from the SDK's actual line at the writer. No wire value supplies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    work: Work,
    principal: Principal,
    scope: u64,
    generation: u64,
    /// The operation's own serial: a queued line of an older operation of the same scope never matches it.
    op: u64,
}

/// One downstream call's own receipt: whether its send started and the raw evidence of its complete reply. It is
/// bound to the wire id at the first nonempty poll and outlives the SDK future and its scope entry.
#[derive(Debug, Default)]
pub struct Receipt {
    started: AtomicBool,
    /// When send start happened (server-scale S3: a send is a use of its link from then).
    started_at: std::sync::OnceLock<Instant>,
    reply: Mutex<Option<Reply>>,
    /// The remote transport ended this operation with no reply (connect, handshake or I/O failure).
    failed: AtomicBool,
    /// long-parallel-runs S3: the bytes read of a reply refused for its size; the operation ends with no reply.
    refused: std::sync::OnceLock<u64>,
    failed_wake: Notify,
}

impl Receipt {
    /// A receipt whose send started, for tests of what a started send changes.
    #[cfg(test)]
    pub(crate) fn started_for_test() -> Self {
        Self {
            started: AtomicBool::new(true),
            started_at: std::sync::OnceLock::from(Instant::now()),
            ..Self::default()
        }
    }

    /// When this call's send started, if it did.
    pub fn started_at(&self) -> Option<Instant> {
        self.started_at.get().copied()
    }

    /// The first nonempty write poll of this call's line was made (`10 send start).
    pub fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// Resolves once this operation ended with no reply: the remote transport reports it, or its reply was refused.
    pub(crate) async fn wait_failed(&self) {
        while !self.failed.load(Ordering::Acquire) && self.refused.get().is_none() {
            self.failed_wake.notified().await;
        }
    }

    pub(crate) fn refused(&self) -> Option<u64> {
        self.refused.get().copied()
    }

    /// long-parallel-runs S3: the reply is refused for its size, `bytes` of it read.
    fn refuse(&self, bytes: u64) {
        let _ = self.refused.set(bytes);
        self.failed_wake.notify_one();
    }

    /// The complete reply the guard accepted for exactly this call.
    pub fn reply(&self) -> Option<Reply> {
        *self.reply.lock().unwrap()
    }

    /// The R8 `call_state` this receipt alone decides.
    pub fn state(&self) -> &'static str {
        if self.reply().is_some() {
            crate::result::RESPONSE_RECEIVED
        } else if self.started() {
            crate::result::OUTCOME_UNKNOWN
        } else {
            crate::result::NOT_DISPATCHED
        }
    }
}

/// An issued decision with the receipt its message will be bound to.
#[derive(Debug)]
struct Pending {
    permit: Permit<Ticket>,
    receipt: Arc<Receipt>,
}

/// One downstream request sent and not yet answered or cancelled.
#[derive(Clone, Debug)]
struct Flight {
    owner: Arc<RequestReceive>,
    /// It holds one message for its cancellation (a tools/call).
    reserved: bool,
    /// A tools/list or tools/call, not a request of the connection's start.
    work: bool,
    receipt: Arc<Receipt>,
    /// Its whole line was handed to the adapter: only then can a reply or a cancel refer to it.
    handed: bool,
    /// When the obligation to cancel it first arose (its owner lost authority, a deadline or limit was reached, its
    /// consumer was dropped): the start of the one drain and cancel window. Recorded at the event, not when the writer
    /// later notices it.
    owed_at: Option<Instant>,
    /// The operation serial of its decision, for a work line.
    op: Option<u64>,
}

impl Flight {
    /// The instant the obligation to cancel this call arose, if it has: the earliest of its own record, its owner's
    /// recorded loss, and its owner's deadline (the original absolute time, even when seen late). A loss with no
    /// record (observed only now) is stamped `now`.
    fn loss(&self, now: Instant) -> Option<Instant> {
        let owner = &self.owner;
        let mut at = [self.owed_at, owner.lost_at()].into_iter().flatten().min();
        if now >= owner.deadline() {
            at = at.min(Some(owner.deadline())).or(Some(owner.deadline()));
        }
        if at.is_none() && (!owner.owner_live() || owner.tripped()) {
            at = Some(now);
        }
        at
    }
}

/// What ended a request first, as accepted under the order gate: a Host cancel or the session's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndCause {
    User,
    Session,
}

/// One request's downstream budget, shared by its scope on every link (p4-server-registry S7): the deadline, the
/// messages sent for it and the bytes received for it on any link, the trip conditions, and the request's own standing
/// (its Host admission, the loss of its authority, the run's first end). A send on any link spends from the same
/// [`REQUEST_MESSAGES`] and the first link to trip trips the request. Every link's [`RequestReceive`] references it, and
/// every link of a downstream decides under the one order gate held here, so a check and a charge on one link are
/// ordered with every stop, receipt and trip on the others.
#[derive(Debug)]
pub struct RequestBudget {
    pub(crate) order: Arc<Mutex<()>>,
    host: Option<std::sync::Weak<HostShared>>,
    /// h-first-list S1: the request a first-list step budget belongs to: its authority (admission, a Host cancel, the
    /// session end) bounds every send of the step, while the step counts its own sends and received bytes.
    parent: Option<Arc<RequestBudget>>,
    /// server-scale S5: a background collection step's budget: its sends are not recorded.
    uncounted: AtomicBool,
    pub bytes: AtomicU64,
    pub list_changed: AtomicBool,
    /// Narrowed only, never extended ([`Self::narrow`]).
    deadline: Mutex<Instant>,
    /// Messages sent for this request at the send boundary of every link, negotiation and cancellations included.
    messages: AtomicU32,
    /// The total `messages` may reach: [`REQUEST_MESSAGES`], [`RUN_MESSAGES`] for a run, or less for a collection step
    /// ([`Self::cap_sends`]).
    sends_cap: AtomicU32,
    /// Requests among them: the guard's evidence that a call reached send start.
    requests: AtomicU32,
    /// tools/call requests among them.
    calls: AtomicU32,
    /// Messages held back for the cancellation of each tools/call of this request still in flight.
    reserved: AtomicU32,
    /// The request's scopes were ended together ([`Self::end`]).
    ended: AtomicBool,
    /// The Host cancelled this request ([`SynthState::abandon`]).
    abandoned: AtomicBool,
    /// A message was withheld because [`REQUEST_MESSAGES`] were spent.
    over_budget: AtomicBool,
    /// A writer refused a message that did not match its decision: no later send of this request goes out.
    refused: AtomicBool,
    wake: Notify,
    /// The receipt of the relay call this request is serving.
    relay: Mutex<Option<Arc<Receipt>>>,
    /// A request that relays calls keeps each operation's receipt until that call's result is published
    /// (long-parallel-runs S3, gateway §12.9): the operation stays open, so a change or cap trip still reaches it.
    relayed: AtomicBool,
    held: Mutex<Vec<Arc<Receipt>>>,
    /// When this request first lost the authority to keep its calls open (stop, Host cancel or end, a tools change, the
    /// receive cap, the message budget, a refusal): recorded by the event itself, once, for every link.
    lost: std::sync::OnceLock<Instant>,
    /// The first event that ended this request (a Host cancel or end, or the run's own stop).
    first_end: std::sync::OnceLock<EndCause>,
    /// A remote transport met a raw size cap of its own ([`SynthState::remote_limit`]): counted like the receive cap.
    remote_limit: AtomicBool,
    /// This request's scope on each link it used: a request-wide event wakes each of their writers.
    links: Mutex<Vec<std::sync::Weak<RequestReceive>>>,
    /// Every link connection this request joined, kept after its scope there ended: only their close can lose a
    /// binding its metadata came from ([`SynthState::close`]).
    connections: Mutex<Vec<std::sync::Weak<SynthState>>>,
    /// Moved with every wake of the links' writers: a request still waiting for a link to start looks again.
    moved: watch::Sender<u64>,
}

/// One request's scope on one link: the single-use decision for its next work message on that connection, the receipt
/// of the request most recently sent there and the remote transport's failures. It references the request-wide
/// [`RequestBudget`] and dereferences to it.
#[derive(Debug)]
pub struct RequestReceive {
    budget: Arc<RequestBudget>,
    /// The link connection this scope belongs to.
    state: std::sync::Weak<SynthState>,
    /// Identifies this scope's own downstream requests at the link's send boundary ([`SCOPE_KEY`]).
    serial: u64,
    /// This scope ended on its link ([`SynthState::end_request`]).
    ended: AtomicBool,
    /// The id of the request most recently sent in this scope, and the raw evidence of its reply.
    current: Mutex<Option<String>>,
    reply: Mutex<Option<Reply>>,
    /// The single-use decision of each operation whose line is not yet written, by operation serial.
    pending: Mutex<BTreeMap<u64, Pending>>,
    /// The operations issued and not yet settled, by serial: one is open while anybody still holds its receipt (its
    /// consumer, or a relayed result not yet published), whether or not a reply arrived.
    open: Mutex<BTreeMap<u64, std::sync::Weak<Receipt>>>,
    /// One past the highest operation serial issued for this scope (0: none): older serials are stale.
    issued: AtomicU64,
    /// The request's tools/call count when this scope's most recent call started (0: none): the link with the
    /// highest one holds the request's most recent call.
    last_call: AtomicU32,
    /// The link's writer wake: a transition of this request reaches the writer directly.
    epoch: Arc<watch::Sender<u64>>,
}

impl std::ops::Deref for RequestReceive {
    type Target = RequestBudget;

    fn deref(&self) -> &RequestBudget {
        &self.budget
    }
}

/// The guard's raw view of a complete reply to the current call, decided before any SDK decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// A JSON-RPC error rather than a result.
    pub error: bool,
    /// The reply line's length, newline excluded.
    pub bytes: usize,
}

impl RequestBudget {
    fn new(
        deadline: Instant,
        order: Arc<Mutex<()>>,
        host: Option<std::sync::Weak<HostShared>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            order,
            host,
            parent: None,
            bytes: AtomicU64::new(0),
            list_changed: AtomicBool::new(false),
            uncounted: AtomicBool::new(false),
            deadline: Mutex::new(deadline),
            messages: AtomicU32::new(0),
            sends_cap: AtomicU32::new(REQUEST_MESSAGES),
            requests: AtomicU32::new(0),
            calls: AtomicU32::new(0),
            reserved: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
            over_budget: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            wake: Notify::new(),
            relay: Mutex::new(None),
            relayed: AtomicBool::new(false),
            held: Mutex::default(),
            lost: std::sync::OnceLock::new(),
            first_end: std::sync::OnceLock::new(),
            remote_limit: AtomicBool::new(false),
            links: Mutex::new(Vec::new()),
            connections: Mutex::new(Vec::new()),
            moved: watch::channel(0).0,
        })
    }

    /// A request's budget bound to the Host's active admission, with the order gate held: with `ticket` only to the
    /// admission it names (any other gets a budget born abandoned, so nothing it starts can be sent and it owns
    /// nothing), without one to the active admission that has no request yet.
    fn bound(
        deadline: Instant,
        order: &Arc<Mutex<()>>,
        host: Option<std::sync::Weak<HostShared>>,
        ticket: Option<u64>,
    ) -> Arc<Self> {
        let budget = Self::new(deadline, order.clone(), host);
        if let Some(host) = budget.host.as_ref().and_then(std::sync::Weak::upgrade) {
            let mut active = host.active.lock().unwrap();
            let slot = active.iter_mut().find(|s| {
                !s.freed
                    && s.request.is_none()
                    && ticket.is_none_or(|t| s.serial == t && !s.cancelled)
            });
            match slot {
                Some(slot) => slot.request = Some(budget.clone()),
                None if ticket.is_some() => budget.abandoned.store(true, Ordering::Relaxed),
                None => {}
            }
        }
        budget
    }

    /// The request this budget belongs to: a first-list step's is its list.
    fn root(&self) -> &Self {
        self.parent.as_deref().map_or(self, Self::root)
    }

    // A Host cancellation is authoritative at guard acceptance. An SDK watcher
    // need not have run yet. The pointer comparison binds this particular slot.
    pub(crate) fn owner_live(&self) -> bool {
        !self.ended.load(Ordering::Acquire)
            && !self.abandoned()
            && self.host_live()
            && self.parent.as_ref().is_none_or(|p| p.owner_live())
    }

    /// h-first-list S1: a step of the first H list: its own counters and caps (the caller narrows its sends), the
    /// list's authority, never past the list's deadline; its sends are recorded as its list's (gateway §10.11).
    pub(crate) fn step(parent: &Arc<Self>, deadline: Instant) -> Arc<Self> {
        let mut budget = Self::new(deadline.min(parent.deadline()), parent.order.clone(), None);
        let this = Arc::get_mut(&mut budget).expect("a fresh budget");
        this.parent = Some(parent.clone());
        this.uncounted = AtomicBool::new(parent.uncounted.load(Ordering::Relaxed));
        budget
    }

    /// This request's Host guard signals, subscribed now: a writer parked in adapter I/O wakes on the Host's own
    /// acceptance of a cancel or the session's end, with no other signal added.
    pub(crate) fn host_watch(&self) -> Option<HostWatch> {
        if let Some(parent) = &self.parent {
            return parent.host_watch();
        }
        let host = self.host.as_ref()?.upgrade()?;
        Some(HostWatch {
            revoked: host.revoked.subscribe(),
            end: host.end.subscribe(),
        })
    }

    /// The Host's ownership of this request alone: the session runs and this very slot is neither freed nor cancelled.
    /// It does not read this request's own retirement (a stop or an abandonment), which is a separate decision.
    pub(crate) fn host_live(&self) -> bool {
        self.host.as_ref().is_none_or(|weak| {
            weak.upgrade().is_some_and(|host| {
                let running = host.end.borrow().is_none();
                running
                    && host.active.lock().unwrap().iter().any(|slot| {
                        !slot.freed
                            && !slot.cancelled
                            && slot
                                .request
                                .as_deref()
                                .is_some_and(|r| std::ptr::eq(r, self))
                    })
            })
        })
    }

    /// The request's scopes ended together: nothing of it is sent or accepted any more.
    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::Release);
    }

    /// Whether this request joined the connection of `state`.
    pub(crate) fn joined(&self, state: &SynthState) -> bool {
        self.connections
            .lock()
            .unwrap()
            .iter()
            .any(|joined| std::ptr::eq(joined.as_ptr(), state))
    }

    /// This request's scope on each link it used, as they stand.
    fn scopes(&self) -> Vec<Arc<RequestReceive>> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .collect()
    }

    /// Records, once, the instant of the event that made this request's open calls owe a cancellation.
    pub(crate) fn stamp(&self, at: Instant) {
        if self.lost.set(at).is_ok() {
            self.wake_writers();
        }
    }

    fn lost_at(&self) -> Option<Instant> {
        self.lost.get().copied()
    }

    /// Records, once and under the order gate, the first event that ended the request.
    pub(crate) fn mark_end(&self, cause: EndCause) {
        let _ = self.first_end.set(cause);
    }

    pub(crate) fn first_cause(&self) -> Option<EndCause> {
        self.first_end.get().copied()
    }

    /// Wakes the writer of every link this request used, which then rechecks every owner, and a request still waiting
    /// for a link to start. Never blocks.
    pub(crate) fn wake_writers(&self) {
        for scope in self.scopes() {
            scope.epoch.send_modify(|v| *v = v.wrapping_add(1));
        }
        self.moved.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Moves with every [`Self::wake_writers`].
    pub(crate) fn watch_moved(&self) -> watch::Receiver<u64> {
        // A step's owner moves with its list.
        self.parent
            .as_ref()
            .map_or_else(|| self.moved.subscribe(), |p| p.watch_moved())
    }

    pub fn deadline(&self) -> Instant {
        *self.deadline.lock().unwrap()
    }

    /// Moves the deadline earlier, never later (m2-run-code R8: a run's scope narrows to `started` + 5 s).
    pub fn narrow(&self, deadline: Instant) {
        let mut d = self.deadline.lock().unwrap();
        *d = (*d).min(deadline);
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
        self.sends_cap
            .load(Ordering::Relaxed)
            .saturating_sub(self.messages() + self.reserved.load(Ordering::Relaxed))
    }

    /// server-scale S5: narrows the messages this request may send in total to `cap` (never above
    /// [`REQUEST_MESSAGES`]); a collection step's own allowance, enforced at the send boundary like the budget.
    pub(crate) fn cap_sends(&self, cap: u32) {
        self.sends_cap
            .store(cap.min(RUN_MESSAGES), Ordering::Relaxed);
    }

    pub(crate) fn sends_cap(&self) -> u32 {
        self.root().sends_cap.load(Ordering::Relaxed)
    }

    pub fn abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Relaxed)
    }

    pub fn over_budget(&self) -> bool {
        self.over_budget.load(Ordering::Relaxed)
    }

    /// A writer refused a message of this request that did not match its decision.
    pub fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    fn refuse(&self) {
        self.stamp(Instant::now());
        self.refused.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }

    fn charge(&self, bytes: usize) {
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        if self.over_cap() {
            self.stamp(Instant::now());
            self.wake.notify_waiters();
        }
    }

    pub fn over_cap(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) > REQUEST_RECEIVE_CAP
            || self.remote_limit.load(Ordering::Acquire)
    }

    pub fn tripped(&self) -> bool {
        self.over_cap()
            || self.list_changed.load(Ordering::Relaxed)
            || self.over_budget()
            || self.refused()
    }

    /// The classified error that replaces a prepared success before its first byte: a tools change first, then a
    /// limit (the existing priority). A refusal replaces nothing.
    pub(crate) fn trip(&self) -> Option<Trip> {
        if self.list_changed.load(Ordering::Relaxed) {
            Some(Trip::MetadataChanged)
        } else if self.over_cap() || self.over_budget() {
            Some(Trip::Limit)
        } else {
            None
        }
    }

    /// [`Self::trip`], and for a discovery result also the loss of a connection of its `binding`: read under the order
    /// gate with the first positive handoff, so a close (latched under the same gate) is ordered with it.
    pub(crate) fn trip_for(&self, binding: &[BindingEntry]) -> Option<Trip> {
        self.trip().or_else(|| {
            binding.iter().find_map(|entry| match entry {
                BindingEntry::Live(state) => state
                    .upgrade()
                    .is_none_or(|state| state.closed().is_some())
                    .then_some(Trip::Unavailable),
                BindingEntry::Listed(count, seen) => {
                    (count.load(Ordering::SeqCst) != *seen).then_some(Trip::MetadataChanged)
                }
            })
        })
    }

    /// The work deadline has passed with no tools change or cap trip, which rank above it, to report instead.
    pub(crate) fn expired(&self) -> bool {
        self.trip().is_none() && self.read_clock() >= self.deadline()
    }

    /// The instant the preparation check reads: the clock, or in a test the next scripted read, so that "the reply
    /// was in time, the check found it late" is a controlled before/after pair and never a race against a timer.
    fn read_clock(&self) -> Instant {
        #[cfg(test)]
        if let Some(at) = test_clock::next() {
            return at;
        }
        Instant::now()
    }

    /// Resolves once the receive cap is exceeded, the tool list changed, the message budget is spent or a message
    /// was refused.
    pub async fn wait_tripped(&self) {
        loop {
            // Every waiting operation of the request wakes: registered before the check, so no trip is missed.
            let mut woken = std::pin::pin!(self.wake.notified());
            woken.as_mut().enable();
            if self.tripped() {
                return;
            }
            woken.await;
        }
    }

    /// Starts a relay call of this request: the receipt returned here is that of its next tools/call.
    pub(crate) fn bind_relay(&self) -> Arc<Receipt> {
        let receipt = Arc::new(Receipt::default());
        *self.relay.lock().unwrap() = Some(receipt.clone());
        self.relayed.store(true, Ordering::Relaxed);
        receipt
    }

    /// The receipts of the operations made for the relay call whose result is now queued: whoever writes that
    /// result holds them until its last byte is out.
    pub(crate) fn take_held(&self) -> Vec<Arc<Receipt>> {
        std::mem::take(&mut *self.held.lock().unwrap())
    }

    /// Takes the relay call's receipt for the one operation that serves it.
    pub(crate) fn take_relay(&self) -> Option<Arc<Receipt>> {
        self.relay.lock().unwrap().take()
    }

    /// The Host cancelled this request, or the relay retires it, under the order gate `held` proves: abandoned on
    /// every link ([`SynthState::abandon`]), with the R8 `call_state` of the link that holds its most recent tool call
    /// (`not_dispatched` with none). `None` when `held` is some other gate: nothing was done. The caller wakes the
    /// writers ([`Self::wake_writers`]) once the gate is released.
    pub(crate) fn abandon_ordered(&self, held: &Ordered<'_>) -> Option<&'static str> {
        if !Arc::ptr_eq(held.gate, &self.order) {
            return None;
        }
        self.abandoned.store(true, Ordering::Relaxed);
        let mut latest = (0, crate::result::NOT_DISPATCHED);
        for scope in self.scopes() {
            if let Some(state) = scope.state.upgrade() {
                let call_state = state.abandon_under_gate(&scope);
                let last = scope.last_call.load(Ordering::Relaxed);
                if last > latest.0 {
                    latest = (last, call_state);
                }
            }
        }
        Some(latest.1)
    }

    /// The run was stopped: no further message of this request is sent or accepted on any link, and the unused
    /// decision of each of its scopes is retired. Called by the stop request under the order gate; it stamps the loss
    /// at the stop and wakes every writer itself, so nothing else has to notice it.
    pub(crate) fn stop(&self, cause: EndCause) {
        let at = Instant::now();
        self.mark_end(cause);
        self.stamp(at);
        self.abandoned.store(true, Ordering::Release);
        for scope in self.scopes() {
            scope.retire();
        }
        self.wake.notify_waiters();
        self.wake_writers();
    }

    /// The operation serial of an unused decision of this request on any link.
    #[cfg(test)]
    pub(crate) fn pending_op(&self) -> Option<u64> {
        self.scopes().iter().find_map(|scope| scope.pending_op())
    }
}

impl RequestReceive {
    /// This request's scope on the link of `state`, registered with the budget so that its writer is woken.
    fn new(budget: Arc<RequestBudget>, serial: u64, state: &Arc<SynthState>) -> Arc<Self> {
        let receive = Arc::new(Self {
            budget,
            state: Arc::downgrade(state),
            serial,
            ended: AtomicBool::new(false),
            current: Mutex::new(None),
            reply: Mutex::new(None),
            pending: Mutex::new(BTreeMap::new()),
            open: Mutex::default(),
            issued: AtomicU64::new(0),
            last_call: AtomicU32::new(0),
            epoch: state.epoch.clone(),
        });
        let mut links = receive.budget.links.lock().unwrap();
        links.retain(|link| link.strong_count() > 0);
        links.push(Arc::downgrade(&receive));
        drop(links);
        receive
            .budget
            .connections
            .lock()
            .unwrap()
            .push(Arc::downgrade(state));
        receive
    }

    /// The request-wide budget this scope references.
    #[cfg(test)]
    pub(crate) fn budget(&self) -> &Arc<RequestBudget> {
        &self.budget
    }

    /// The request's authority, and this scope not ended on its link.
    pub(crate) fn owner_live(&self) -> bool {
        !self.ended.load(Ordering::Acquire) && self.budget.owner_live()
    }

    /// The value of [`SCOPE_KEY`] that marks this scope's downstream requests.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// The reply of the request most recently sent in this scope, once a complete line with its id arrived.
    pub fn reply(&self) -> Option<Reply> {
        *self.reply.lock().unwrap()
    }

    /// Retires every unused decision (termination). Called under the order gate or with no gate needed; never takes
    /// it.
    pub(crate) fn retire(&self) {
        self.pending.lock().unwrap().clear();
    }

    /// The newest operation with an unused decision.
    #[cfg(test)]
    pub(crate) fn pending_op(&self) -> Option<u64> {
        self.pending.lock().unwrap().keys().next_back().copied()
    }
}

/// The ordered startup messages the Gateway may send: at most two `server/discover` (one version retry), then one
/// legacy `initialize`, then one `notifications/initialized`. Nothing repeats and nothing follows once startup is done.
#[derive(Debug, Default)]
struct Handshake {
    discovers: u8,
    initialize: bool,
    initialized: bool,
    done: bool,
}

impl Handshake {
    fn startup(method: &str) -> bool {
        matches!(
            method,
            "server/discover" | "initialize" | "notifications/initialized"
        )
    }

    /// Whether a `server/discover` was sent and nothing after it.
    fn discovering(&self) -> bool {
        self.discovers > 0 && !self.initialize && !self.done
    }

    fn admit(&mut self, method: &str) -> bool {
        if self.done {
            return false;
        }
        match method {
            "server/discover" if !self.initialize && self.discovers < 2 => {
                self.discovers += 1;
                true
            }
            "initialize" if !self.initialize => {
                self.initialize = true;
                true
            }
            "notifications/initialized" if self.initialize && !self.initialized => {
                self.initialized = true;
                true
            }
            _ => false,
        }
    }
}

/// One Host request's order gate, held. It is the proof the `*_ordered` steps take: a caller that holds the gate
/// hands over this token instead of a second lock attempt (the gate is not reentrant).
pub(crate) struct Ordered<'a> {
    gate: &'a Arc<Mutex<()>>,
    _held: std::sync::MutexGuard<'a, ()>,
}

impl<'a> Ordered<'a> {
    /// Takes the gate, blocking. A poisoned gate is used as is: it guards no data.
    pub(crate) fn take(gate: &'a Arc<Mutex<()>>) -> Self {
        Self {
            gate,
            _held: gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        }
    }
}

/// The Host guard's own movement signals (a cancellation, the session's end) for a writer that must look at its
/// owner's authority again when either moves.
pub(crate) struct HostWatch {
    revoked: watch::Receiver<u64>,
    end: watch::Receiver<Option<SessionEnd>>,
}

impl HostWatch {
    /// Resolves when either signal moved since it was last seen, returning the watch for the next wait. A closed
    /// sender never resolves again and again.
    pub(crate) async fn changed(mut self) -> Self {
        async fn one<T>(rx: &mut watch::Receiver<T>) {
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        tokio::select! {
            () = one(&mut self.revoked) => {}
            () = one(&mut self.end) => {}
        }
        self
    }
}

/// The Host guard's wake sources for a blocked synth writer.
#[derive(Debug)]
struct HostWake {
    revoked: watch::Receiver<u64>,
    end: watch::Receiver<Option<SessionEnd>>,
}

/// The order gate and the Host attachment that every link of one downstream shares (p4-server-registry S7): every
/// link decides under the one gate, so a request's budget is checked and charged in one order on all of them.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    order: std::sync::OnceLock<Arc<Mutex<()>>>,
    host: std::sync::OnceLock<std::sync::Weak<HostShared>>,
}

/// server-scale S5: the direct place held by a collection step; dropping it frees the place for a Host request.
pub(crate) struct Hold(Arc<HostShared>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.held.store(false, Ordering::SeqCst);
        self.0.slot_freed.notify_one();
    }
}

impl Gate {
    /// server-scale S5, long-parallel-runs S4: takes one direct place for a collection step, only when a place is free,
    /// no direct request waits and no Host frame is being handled; runs and memory reads are ignored. `Ok(None)`: no Host is attached, so there is nothing to hold.
    /// `Err(ended)`: the Host is busy, or (`true`) its session ended, so no slot will ever free.
    pub(crate) fn try_hold(&self) -> Result<Option<Hold>, bool> {
        let Some(weak) = self.host.get() else {
            return Ok(None);
        };
        let shared = weak.upgrade().ok_or(true)?;
        if shared.end.borrow().is_some() {
            return Err(true);
        }
        let active = shared.active.lock().unwrap();
        let idle = room(&active, Place::Direct, false)
            && shared.direct_waiting.load(Ordering::SeqCst) == 0
            && shared.frames_in.load(Ordering::SeqCst) == shared.frames_done.load(Ordering::SeqCst);
        if !idle || shared.held.swap(true, Ordering::SeqCst) {
            return Err(false);
        }
        drop(active);
        Ok(Some(Hold(shared)))
    }

    pub(crate) fn order(&self) -> &Arc<Mutex<()>> {
        self.order.get_or_init(Arc::default)
    }

    /// Binds the gate to the Host guard's order and session, once and before anything used the gate.
    pub(crate) fn attach(&self, host: &HostHandle) -> bool {
        self.order.set(host.shared.order.clone()).is_ok()
            && self.host.set(Arc::downgrade(&host.shared)).is_ok()
    }

    /// A request's budget, bound under the gate to the Host's active admission ([`RequestBudget::bound`]).
    pub(crate) fn begin(&self, deadline: Instant, ticket: Option<u64>) -> Arc<RequestBudget> {
        let order = self.order();
        let _gate = order.lock().unwrap();
        RequestBudget::bound(deadline, order, self.host.get().cloned(), ticket)
    }

    /// A budget no Host admission owns: a link's background start (S7), charged to no request.
    pub(crate) fn unbound(&self, deadline: Instant) -> Arc<RequestBudget> {
        RequestBudget::new(deadline, self.order().clone(), None)
    }

    /// server-scale S5: the budget of a background collection step: owned by no Host admission and not recorded.
    pub(crate) fn collection(&self, deadline: Instant) -> Arc<RequestBudget> {
        let budget = self.unbound(deadline);
        budget.uncounted.store(true, Ordering::Relaxed);
        budget
    }
}

/// State shared by one link connection's guard and its owner: a restart of the link starts a fresh one.
#[derive(Debug)]
pub struct SynthState {
    /// The order gate and Host attachment, shared with the downstream's other links.
    gate: Arc<Gate>,
    host_wake: std::sync::OnceLock<HostWake>,
    exact: bool,
    /// A remote downstream: the transport, not the pipe write, reports send start ([`Self::remote_started`]).
    remote: bool,
    /// The Gateway's own state: every work message needs a matching decision. Only `Downstream` builds one; a
    /// state from [`Self::new`] guards pipes in tests that carry no policy.
    principal: Option<Principal>,
    /// Shared by every link of a downstream: the record counts the downstream as a whole.
    pub sent: Arc<SendCounters>,
    pub late: AtomicU64,
    pub received_bytes: AtomicU64,
    /// Outside-request notifications in the guard's queue, not yet written into the pipe to rmcp.
    pub held_outside: AtomicUsize,
    closed: watch::Sender<Option<SynthClose>>,
    /// Bumped whenever an owner may have lost authority: it wakes a blocked writer, which then rechecks.
    epoch: Arc<watch::Sender<u64>>,
    /// Requests sent and not yet answered or cancelled.
    in_flight: Mutex<HashMap<String, Flight>>,
    /// server-scale S5: the server's `tools/list_changed` count, shared by every connection of its link, and the
    /// catalog's wake for each notification.
    catalog: std::sync::OnceLock<(Arc<AtomicU64>, Arc<Notify>)>,
    /// Requests not yet ended, by serial: the only owners a tagged downstream request can have.
    scopes: Mutex<HashMap<u64, Arc<RequestReceive>>>,
    serials: AtomicU64,
    /// The next operation serial a decision is issued under.
    ops: AtomicU64,
    /// Connections the guard was started for: the decision's generation.
    generation: AtomicU64,
    /// The highest request id bound to the wire so far.
    last_id: Mutex<Option<u64>>,
    handshake: Mutex<Handshake>,
    /// The request that started the connection, which owns the SDK's untagged negotiation messages.
    negotiator: Mutex<Option<std::sync::Weak<RequestReceive>>>,
    window: Mutex<Window>,
    /// Test only, inactive unless a test sets it: holds the forwarder after acceptance and before a line is written
    /// toward rmcp, or the writer before a line's first poll. It never decides an outcome.
    #[cfg(test)]
    pub(crate) hold: TestHold,
}

/// The two test-only holds of [`SynthState`]; both are released by default.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TestHold {
    pub(crate) forward: watch::Sender<bool>,
    pub(crate) writer: watch::Sender<bool>,
    /// Items the reader has admitted to the writer's queue (a line, an end or a violation), counted after admission.
    pub(crate) admitted: std::sync::atomic::AtomicUsize,
    /// Lines the forwarder has taken off its queue (counted before the forward gate is consulted).
    pub(crate) forward_entered: std::sync::atomic::AtomicUsize,
    /// A passive schedule gate in the idle writer, between its scan for an owed cancellation and the wait for work.
    pub(crate) scan: watch::Sender<bool>,
    /// Times the idle writer reached that gate.
    pub(crate) scan_entered: std::sync::atomic::AtomicUsize,
    /// Lines whose delivery has begun, counted before the writer gate is consulted (just before the first poll).
    pub(crate) writer_entered: std::sync::atomic::AtomicUsize,
    /// A passive gate in the idle writer after it took an item from the reader and before its second owed scan.
    pub(crate) post_read: watch::Sender<bool>,
    /// Times the writer reached that gate.
    pub(crate) post_read_entered: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl Default for TestHold {
    fn default() -> Self {
        Self {
            forward: watch::channel(false).0,
            writer: watch::channel(false).0,
            admitted: std::sync::atomic::AtomicUsize::new(0),
            forward_entered: std::sync::atomic::AtomicUsize::new(0),
            scan: watch::channel(false).0,
            scan_entered: std::sync::atomic::AtomicUsize::new(0),
            writer_entered: std::sync::atomic::AtomicUsize::new(0),
            post_read: watch::channel(false).0,
            post_read_entered: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[cfg(test)]
impl TestHold {
    /// Resolves at once unless `gate` is held, then when it is released.
    async fn released(gate: &watch::Sender<bool>) {
        let mut rx = gate.subscribe();
        let held = *rx.borrow_and_update();
        if held {
            let _ = rx.wait_for(|held| !*held).await;
        }
    }
}

impl SynthState {
    pub fn new() -> Arc<Self> {
        Self::build(false, None, false, Arc::default(), Arc::default())
    }

    #[cfg(test)]
    pub(crate) fn for_policy(exact: bool, principal: Principal) -> Arc<Self> {
        Self::build(
            exact,
            Some(principal),
            false,
            Arc::default(),
            Arc::default(),
        )
    }

    /// One link connection's state (always an exact policy), deciding under the downstream's shared `gate`, counting
    /// into its shared `sent` and listening to the Host guard it is attached to, if any. A remote link's send start
    /// comes from the transport's own report, because the line is written into the transport's pipe long before any
    /// byte is sent to the network.
    pub(crate) fn for_link(
        remote: bool,
        principal: Principal,
        gate: Arc<Gate>,
        sent: Arc<SendCounters>,
    ) -> Arc<Self> {
        let state = Self::build(true, Some(principal), remote, gate, sent);
        state.listen();
        state
    }

    fn build(
        exact: bool,
        principal: Option<Principal>,
        remote: bool,
        gate: Arc<Gate>,
        sent: Arc<SendCounters>,
    ) -> Arc<Self> {
        Arc::new(Self {
            gate,
            host_wake: Default::default(),
            exact,
            remote,
            principal,
            sent,
            late: AtomicU64::new(0),
            received_bytes: AtomicU64::new(0),
            held_outside: AtomicUsize::new(0),
            closed: watch::channel(None).0,
            epoch: Arc::new(watch::channel(0).0),
            in_flight: Mutex::new(HashMap::new()),
            catalog: std::sync::OnceLock::new(),
            scopes: Mutex::new(HashMap::new()),
            serials: AtomicU64::new(0),
            ops: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            last_id: Mutex::new(None),
            handshake: Mutex::new(Handshake::default()),
            negotiator: Mutex::new(None),
            window: Mutex::new(Window::new()),
            #[cfg(test)]
            hold: TestHold::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn attach(&self, host: &HostHandle) -> bool {
        self.gate.attach(host) && self.listen()
    }

    /// Subscribes the blocked writer's wake to the Host guard the gate is attached to, once.
    pub(crate) fn listen(&self) -> bool {
        self.gate
            .host
            .get()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|host| {
                self.host_wake
                    .set(HostWake {
                        revoked: host.revoked.subscribe(),
                        end: host.end.subscribe(),
                    })
                    .is_ok()
            })
    }

    fn order(&self) -> &Arc<Mutex<()>> {
        self.gate.order()
    }

    /// The request whose reply the Host guard has not yet published, its scope already ended: a tools change that
    /// arrives now still invalidates that pending publication.
    fn awaiting(&self) -> Vec<Arc<RequestBudget>> {
        let host = self.gate.host.get().and_then(std::sync::Weak::upgrade);
        host.map(|h| h.awaiting()).unwrap_or_default()
    }

    /// Moves whenever an owner may have lost authority or its deadline moved.
    pub(crate) fn watch_epoch(&self) -> watch::Receiver<u64> {
        self.epoch.subscribe()
    }

    /// Tells a blocked writer to recheck its owner's authority.
    pub(crate) fn revoke(&self) {
        self.epoch.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// The connection generation a decision binds to.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Closes the connection (first reason wins); the guard stops both directions and rmcp sees end of input. The
    /// latch is ordered with acceptance, handoff and every other decision; the first close releases every
    /// reservation exactly once (the sent messages stay charged). Takes the order gate: call it with no gate held.
    pub fn close(&self, why: SynthClose) {
        let _gate = self.order().lock().unwrap();
        self.latch(why);
    }

    /// [`Self::close`] with the order gate held. True when this was the first reason.
    fn latch(&self, why: SynthClose) -> bool {
        let first = self.closed.send_if_modified(|c| {
            let first = c.is_none();
            if first {
                *c = Some(why);
            }
            first
        });
        if first {
            // The latch itself, in the close's own order, is the loss of every unpublished discovery result whose
            // binding holds this connection (RequestBudget::trip_for, p4-server-registry S8); a scope whose request
            // here is unanswered fails that request instead.
            for (_, f) in self.in_flight.lock().unwrap().drain() {
                if f.reserved {
                    f.owner.reserved.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
        first
    }

    pub fn closed(&self) -> Option<SynthClose> {
        *self.closed.borrow()
    }

    /// server-scale S5: how many `tools/list_changed` notifications this connection has delivered.
    /// server-scale S5: the server's list-change count this connection's `tools/list_changed` notifications add to,
    /// and the catalog's wake for each.
    pub(crate) fn wake_catalog(&self, count: Arc<AtomicU64>, wake: Arc<Notify>) {
        let _ = self.catalog.set((count, wake));
    }

    /// server-scale S3: no downstream request of this connection is in flight.
    pub(crate) fn flight_idle(&self) -> bool {
        self.in_flight.lock().unwrap().is_empty()
    }

    pub fn watch_closed(&self) -> watch::Receiver<Option<SynthClose>> {
        self.closed.subscribe()
    }

    /// A request with its deadline and its scope on this connection, until [`Self::end_request`].
    pub fn begin_request(self: &Arc<Self>, deadline: Instant) -> Arc<RequestReceive> {
        let _gate = self.order().lock().unwrap();
        let budget =
            RequestBudget::bound(deadline, self.order(), self.gate.host.get().cloned(), None);
        self.join_held(budget)
    }

    /// As [`Self::begin_request`] for the handler admitted under `ticket` (the Host guard's own entry ticket of
    /// that admission): the scope binds only to that very admission. A ticket that is not the active, uncancelled,
    /// unclaimed admission (a delayed callback, an async start that lost its admission) gets a scope that is born
    /// abandoned, so nothing it starts can be sent and it owns nothing.
    pub fn begin_request_for(
        self: &Arc<Self>,
        deadline: Instant,
        ticket: u64,
    ) -> Arc<RequestReceive> {
        let _gate = self.order().lock().unwrap();
        let budget = RequestBudget::bound(
            deadline,
            self.order(),
            self.gate.host.get().cloned(),
            Some(ticket),
        );
        self.join_held(budget)
    }

    /// This connection's scope of the request that owns `budget` (S7), until [`Self::end_request`]. Takes the order gate: call it with no gate held.
    pub(crate) fn join(self: &Arc<Self>, budget: &Arc<RequestBudget>) -> Arc<RequestReceive> {
        let _gate = self.order().lock().unwrap();
        self.join_held(budget.clone())
    }

    fn join_held(self: &Arc<Self>, budget: Arc<RequestBudget>) -> Arc<RequestReceive> {
        let serial = self.serials.fetch_add(1, Ordering::Relaxed);
        let receive = RequestReceive::new(budget, serial, self);
        self.scopes.lock().unwrap().insert(serial, receive.clone());
        receive
    }

    /// Ends a request: a downstream message of it the SDK still had queued is withheld when it reaches the guard,
    /// and its unused decision is retired.
    pub fn end_request(&self, receive: &RequestReceive) {
        {
            let _gate = self.order().lock().unwrap();
            receive.ended.store(true, Ordering::Release);
            receive.budget.end();
            receive.retire();
            mark_owed(&mut self.in_flight.lock().unwrap(), receive);
            self.scopes.lock().unwrap().remove(&receive.serial);
        }
        self.revoke();
    }

    /// Whether any request still refers to this connection: a scope or a joined-connection entry besides the start's own
    /// negotiator scope, which the state keeps for itself (two weak references while it is not ended).
    pub(crate) fn requests_refer(this: &Arc<Self>) -> bool {
        let own = this
            .negotiator
            .lock()
            .unwrap()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_some_and(|n| !n.ended.load(Ordering::Acquire));
        Arc::weak_count(this) > if own { 2 } else { 0 }
    }

    /// Marks `receive` abandoned by the Host's cancellation and returns its R8 `call_state`, decided in the same
    /// in_flight section as send start and reply acceptance: a call whose complete reply was accepted before is
    /// `response_received`, one sent and not yet answered `outcome_unknown`, and with no call sent `not_dispatched`.
    /// Its later downstream lines (except cancellations) are withheld and later replies discarded. Takes the order gate
    /// itself: call it with no gate held (a caller that holds it uses [`RequestBudget::abandon_ordered`]).
    pub fn abandon(&self, receive: &RequestReceive) -> &'static str {
        let state = {
            let _gate = Ordered::take(self.order());
            self.abandon_under_gate(receive)
        };
        self.revoke();
        state
    }

    fn abandon_under_gate(&self, receive: &RequestReceive) -> &'static str {
        let mut flight = self.in_flight.lock().unwrap();
        receive.abandoned.store(true, Ordering::Relaxed);
        receive.retire();
        mark_owed(&mut flight, receive);
        if receive.last_call.load(Ordering::Relaxed) == 0 {
            crate::result::NOT_DISPATCHED
        } else if receive.reply().is_some() {
            crate::result::RESPONSE_RECEIVED
        } else {
            crate::result::OUTCOME_UNKNOWN
        }
    }

    /// The consumer of operation `op` is gone (its guard was dropped, however it ended). An unused decision is
    /// retired; a call of that operation still unanswered owes its cancellation from this instant, and an unanswered
    /// metadata request of it is retired. Takes the order gate: call it with no gate held.
    pub(crate) fn retire_op(&self, owner: &RequestReceive, op: u64) {
        let _gate = self.order().lock().unwrap();
        if owner.pending.lock().unwrap().remove(&op).is_some() {
            owner.open.lock().unwrap().remove(&op);
            return;
        }
        let now = Instant::now();
        let mut flight = self.in_flight.lock().unwrap();
        let ours = |f: &Flight| std::ptr::eq(&*f.owner, owner) && f.op == Some(op);
        let before = flight.len();
        flight.retain(|_, f| f.reserved || !ours(f));
        let mut changed = flight.len() != before;
        // A cancelled operation is open no more; an answered one stays open for whoever still holds its receipt.
        if changed || flight.values().any(ours) {
            owner.open.lock().unwrap().remove(&op);
        }
        for f in flight.values_mut().filter(|f| ours(f)) {
            changed |= f.owed_at.is_none();
            f.owed_at.get_or_insert(now);
        }
        drop(flight);
        // A writer that has nothing to look at again is not woken.
        if changed {
            self.revoke();
        }
    }

    /// The id of a tools/call of the request owning `budget` still in flight on this connection, whose cancellation
    /// it owes after a deadline or limit.
    pub fn owed_cancel(&self, budget: &RequestBudget) -> Option<Value> {
        self.in_flight
            .lock()
            .unwrap()
            .iter()
            .find(|(_, f)| f.reserved && std::ptr::eq(Arc::as_ptr(&f.owner.budget), budget))
            .and_then(|(key, _)| serde_json::from_str(key).ok())
    }

    /// Makes `receive` the owner of the connection's negotiation messages, which the SDK sends untagged.
    pub fn set_negotiator(&self, receive: &Arc<RequestReceive>) {
        *self.negotiator.lock().unwrap() = Some(Arc::downgrade(receive));
    }

    /// long-parallel-runs S3: the requests with an operation open on this connection: one issued and not yet settled,
    /// or a message sent (a negotiation's too) and neither answered nor cancelled. Read under the order gate.
    fn open_owners(&self) -> Vec<Arc<RequestReceive>> {
        let sent: HashSet<*const RequestReceive> = self
            .in_flight
            .lock()
            .unwrap()
            .values()
            .filter(|f| f.owed_at.is_none())
            .map(|f| Arc::as_ptr(&f.owner))
            .collect();
        self.scopes
            .lock()
            .unwrap()
            .values()
            .filter(|scope| {
                sent.contains(&Arc::as_ptr(scope))
                    || scope
                        .open
                        .lock()
                        .unwrap()
                        .values()
                        .any(|receipt| receipt.strong_count() > 0)
            })
            .cloned()
            .collect()
    }

    /// server-scale S3, long-parallel-runs S4 (e): latches a normal stop, only when nothing is open or about to be
    /// sent and no live request other than `own` uses the connection. Decided under the order gate, so a request
    /// either joined first, and keeps the connection, or finds it closed. True when this call stopped it.
    pub(crate) fn stop_unused(&self, own: Option<&RequestBudget>) -> bool {
        let _gate = self.order().lock().unwrap();
        let negotiator = self.negotiator.lock().unwrap().clone();
        let used = !self.flight_idle()
            || self.scopes.lock().unwrap().values().any(|scope| {
                !scope.pending.lock().unwrap().is_empty()
                    || (!negotiator
                        .as_ref()
                        .is_some_and(|n| std::ptr::eq(n.as_ptr(), Arc::as_ptr(scope)))
                        && !own.is_some_and(|own| std::ptr::eq(own.root(), scope.budget.root())))
            });
        !used && self.latch(SynthClose::Stopped)
    }

    fn charge_outside(&self, bytes: usize) -> bool {
        self.window.lock().unwrap().charge(bytes)
    }

    /// Issues the single-use decision for one operation of `owner`: the authorized `work` on the connection
    /// generation the caller saw, with `receipt` when the relay call already holds one. It is refused for a dead or
    /// tripped owner, a closed connection, or a generation that
    /// is no longer the current one. The decisions of the scope's other operations stay.
    pub(crate) fn issue_with(
        &self,
        owner: &Arc<RequestReceive>,
        work: Work,
        seen: u64,
        receipt: Option<Arc<Receipt>>,
    ) -> Option<(Arc<Receipt>, u64)> {
        let principal = self.principal?;
        let _gate = self.order().lock().unwrap();
        if !owner.owner_live() || owner.tripped() || self.closed().is_some() {
            return None;
        }
        let op = self.ops.fetch_add(1, Ordering::Relaxed);
        let ticket = |generation| Ticket {
            work: work.clone(),
            principal,
            scope: owner.serial,
            generation,
            op,
        };
        let permit = Permit::issue(ticket(seen), Some(&ticket(self.generation())))?;
        let receipt = receipt.unwrap_or_default();
        owner.issued.store(op + 1, Ordering::Release);
        owner
            .open
            .lock()
            .unwrap()
            .insert(op, Arc::downgrade(&receipt));
        if owner.budget.relayed.load(Ordering::Relaxed) {
            owner.budget.held.lock().unwrap().push(receipt.clone());
        }
        owner.pending.lock().unwrap().insert(
            op,
            Pending {
                permit,
                receipt: receipt.clone(),
            },
        );
        Some((receipt, op))
    }

    /// [`Self::issue_with`] for a call whose relay receipt, if any, is still the request's to take.
    #[cfg(test)]
    pub(crate) fn issue(
        &self,
        owner: &Arc<RequestReceive>,
        work: Work,
        seen: u64,
    ) -> Option<(Arc<Receipt>, u64)> {
        let receipt = match work {
            Work::Call { .. } => owner.take_relay(),
            Work::List { .. } => None,
        };
        self.issue_with(owner, work, seen, receipt)
    }

    /// Parses one line rmcp wrote and prepares the complete bounded frame: the tag removed, the delimiter added.
    /// Nothing is decided or charged here. `None` for a line that is not one JSON-RPC message.
    fn prepare(&self, raw: &[u8]) -> Option<Line> {
        let (message, mut value) = classify_wire(raw, self.exact).ok()?;
        let (tag, op) = value
            .pointer_mut("/params/_meta")
            .and_then(Value::as_object_mut)
            .map_or((None, None), |meta| {
                (meta.remove(SCOPE_KEY), meta.remove(OP_KEY))
            });
        let tagged = tag.is_some() || op.is_some();
        if tagged {
            strip_empty(&mut value);
        }
        let mut bytes = if tagged {
            serde_json::to_vec(&value).ok()?
        } else {
            raw.to_vec()
        };
        bytes.push(b'\n');
        if bytes.len() > LINE_CAP + 1 {
            return None;
        }
        let class = match message {
            Message::Request { id, method } => Class::Request {
                actual: work_of(&method, &value),
                call: method == "tools/call",
                id,
                method,
            },
            Message::Notification { method } if method == "notifications/cancelled" => {
                Class::Cancel {
                    target: value.pointer("/params/requestId").map(Value::to_string),
                }
            }
            Message::Notification { method } => Class::Other { method },
            Message::Response { .. } => Class::Other {
                method: String::new(),
            },
        };
        Some(Line {
            bytes,
            offset: 0,
            tag: match tag {
                None => Tag::None,
                Some(t) => t.as_u64().map_or(Tag::Bad, |scope| {
                    Tag::Scope(scope, op.as_ref().and_then(Value::as_u64))
                }),
            },
            class,
            bound: None,
            polled: None,
        })
    }

    /// The last point at which the Gateway can still withhold a line: checks the owner, the decision and the budget,
    /// charges the send once and binds the wire id. Called under the order lock together with the first nonempty
    /// poll, so a stop, an invalidation or an acceptance cannot fall between the check and the poll.
    fn bind(&self, line: &Line) -> Result<Bound, Refused> {
        let now = Instant::now();
        let mut flight = self.in_flight.lock().unwrap();
        if let Class::Cancel { target } = &line.class {
            // Only a call fully handed off can be cancelled; a duplicate, unknown or completed target is suppressed.
            let found = target.as_ref().and_then(|t| {
                flight
                    .get(t)
                    .filter(|f| f.handed)
                    .cloned()
                    .map(|f| (t.clone(), f))
            });
            let Some((target, f)) = found else {
                return Err(Refused::Quiet);
            };
            flight.remove(&target);
            // One absolute window from the instant the obligation arose (a candidate with no recorded event starts it
            // now), checked here, at the last boundary before the first poll: an expired cancellation is never polled.
            let window = f.loss(now).unwrap_or(now) + WRITE_DEADLINE;
            if now >= window {
                if f.reserved {
                    f.owner.reserved.fetch_sub(1, Ordering::Relaxed);
                    return Err(Refused::Expired);
                }
                return Err(Refused::Quiet);
            }
            if !f.reserved && f.owner.room() < 1 {
                f.owner.stamp(now);
                f.owner.over_budget.store(true, Ordering::Relaxed);
                f.owner.wake.notify_waiters();
                return Err(Refused::Quiet);
            }
            f.owner.messages.fetch_add(1, Ordering::Relaxed);
            if f.reserved {
                f.owner.reserved.fetch_sub(1, Ordering::Relaxed);
            }
            self.sent.cancelled.fetch_add(1, Ordering::Relaxed);
            return Ok(Bound {
                owner: f.owner,
                key: None,
                cancel: true,
                window,
            });
        }
        let owner = match line.tag {
            Tag::Scope(serial, _) => self.scopes.lock().unwrap().get(&serial).cloned(),
            Tag::Bad => None,
            Tag::None => self
                .negotiator
                .lock()
                .unwrap()
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .filter(|o| !o.ended.load(Ordering::Relaxed)),
        };
        let Some(owner) = owner else {
            return Err(Refused::Quiet);
        };
        let call = matches!(line.class, Class::Request { call: true, .. });
        let live = owner.owner_live() && now < owner.deadline() && !owner.tripped();
        // A tools/call needs room for itself and its possible cancellation, which then always fits.
        let fits = owner.room() >= if call { 2 } else { 1 };
        if live && !fits {
            owner.stamp(now);
            owner.over_budget.store(true, Ordering::Relaxed);
            owner.wake.notify_waiters();
        }
        if !(live && fits) {
            return Err(Refused::Quiet);
        }
        let mut receipt = Arc::new(Receipt::default());
        if let Some(principal) = self.principal {
            match (&line.class, line.tag) {
                (
                    Class::Request {
                        actual: Some(work), ..
                    },
                    Tag::Scope(scope, op),
                ) => {
                    let Some(op) = op else {
                        owner.refuse();
                        return Err(Refused::Mismatch);
                    };
                    let actual = Ticket {
                        work: work.clone(),
                        principal,
                        scope,
                        generation: self.generation(),
                        op,
                    };
                    let pending = owner.pending.lock().unwrap().remove(&op);
                    // A line of an operation this scope already issued (retired or consumed) never takes another
                    // operation's decision; an operation never issued for it is refused.
                    if pending.is_none() && op < owner.issued.load(Ordering::Acquire) {
                        return Err(Refused::Quiet);
                    }
                    let Some(bound) =
                        pending.and_then(|p| p.permit.consume(Some(&actual)).then_some(p.receipt))
                    else {
                        owner.refuse();
                        return Err(Refused::Mismatch);
                    };
                    receipt = bound;
                    // Work follows startup: the SDK has no further untagged message to send.
                    self.handshake.lock().unwrap().done = true;
                }
                (Class::Request { method, .. } | Class::Other { method }, Tag::None)
                    if Handshake::startup(method) =>
                {
                    if !self.handshake.lock().unwrap().admit(method) {
                        owner.refuse();
                        return Err(Refused::Handshake);
                    }
                }
                _ => {
                    owner.refuse();
                    return Err(Refused::Mismatch);
                }
            }
            if let Class::Request { id, .. } = &line.class {
                // The SDK's id provider counts up from zero on one atomic: an id that is not a number above every
                // bound one is stale or forged. No history is kept beyond the highest.
                let mut last = self.last_id.lock().unwrap();
                match id.as_u64() {
                    Some(n) if last.is_none_or(|l| n > l) => *last = Some(n),
                    _ => {
                        owner.refuse();
                        return Err(Refused::Mismatch);
                    }
                }
            }
        }
        // Only this task sends; a reply may release a reservation meanwhile, which only adds room.
        owner.messages.fetch_add(1, Ordering::Relaxed);
        let c = &self.sent;
        let key = match &line.class {
            Class::Request { id, method, .. } => {
                let key = id.to_string();
                *owner.current.lock().unwrap() = Some(key.clone());
                *owner.reply.lock().unwrap() = None;
                if call {
                    owner.reserved.fetch_add(1, Ordering::Relaxed);
                }
                if !self.remote {
                    Self::mark_started(&owner, call, &receipt);
                }
                flight.insert(
                    key.clone(),
                    Flight {
                        owner: owner.clone(),
                        reserved: call,
                        work: matches!(method.as_str(), "tools/list" | "tools/call"),
                        receipt,
                        handed: false,
                        owed_at: None,
                        op: match line.tag {
                            Tag::Scope(_, op) => op,
                            _ => None,
                        },
                    },
                );
                if !owner.uncounted.load(Ordering::Relaxed) {
                    match method.as_str() {
                        "tools/list" => &c.tools_list,
                        "tools/call" => &c.tools_call,
                        _ => &c.other,
                    }
                    .fetch_add(1, Ordering::Relaxed);
                }
                Some(key)
            }
            _ => {
                if !owner.uncounted.load(Ordering::Relaxed) {
                    c.other.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
        };
        Ok(Bound {
            owner,
            key,
            cancel: false,
            window: now,
        })
    }

    /// Send start of one request: counted for its owner and recorded in its receipt (the order the pipe path always
    /// had: counters, then the receipt).
    fn mark_started(owner: &RequestReceive, call: bool, receipt: &Receipt) {
        owner.requests.fetch_add(1, Ordering::Relaxed);
        if call {
            let calls = owner.calls.fetch_add(1, Ordering::Relaxed) + 1;
            owner.last_call.store(calls, Ordering::Relaxed);
        }
        let _ = receipt.started_at.set(Instant::now());
        receipt.started.store(true, Ordering::Release);
    }

    /// The remote transport is about to give the first byte of request `key` to the network writer: send start, as
    /// the first nonempty poll is for a pipe. Decided under the order gate, like a pipe's first poll: true (and
    /// recorded) only for a request the connection still holds whose owner is live now; false means write nothing.
    pub(crate) fn remote_started(&self, key: &str) -> bool {
        let _gate = self.order().lock().unwrap();
        if self.closed().is_some() {
            return false;
        }
        match self.in_flight.lock().unwrap().get(key) {
            Some(f)
                if f.owner.owner_live()
                    && !f.owner.tripped()
                    && Instant::now() < f.owner.deadline() =>
            {
                Self::mark_started(&f.owner, f.reserved, &f.receipt);
                true
            }
            _ => false,
        }
    }

    /// The remote transport is about to write a resume GET for request `key` (P4b S4). Decided under the order gate, like
    /// [`Self::remote_started`] but with no send start, count or receipt of its own: the request, its connection and
    /// its owner must still be held and live with no cancellation, limit or deadline reached. A GET spends one of
    /// the request's messages like any other send, and none is left to spend after they are used up (the reserved
    /// cancellation stays reserved).
    pub(crate) fn remote_continue(&self, key: &str) -> Continue {
        let _gate = self.order().lock().unwrap();
        if self.closed().is_some() {
            return Continue::Gone;
        }
        let now = Instant::now();
        match self.in_flight.lock().unwrap().get(key) {
            Some(f)
                if f.owner.owner_live()
                    && !f.owner.tripped()
                    && f.owed_at.is_none()
                    && now < f.owner.deadline() =>
            {
                if f.owner.room() < 1 {
                    // The same refusal as a send with no room (§10.7): the request ends over its budget.
                    f.owner.stamp(now);
                    f.owner.over_budget.store(true, Ordering::Relaxed);
                    f.owner.wake.notify_waiters();
                    return Continue::Spent;
                }
                f.owner.messages.fetch_add(1, Ordering::Relaxed);
                Continue::Go
            }
            _ => Continue::Gone,
        }
    }

    /// long-parallel-runs S3: the remote transport refused the reply of request `key` over a size cap.
    pub(crate) fn remote_refused(&self, key: &str, bytes: u64) {
        if let Some(f) = self.in_flight.lock().unwrap().get(key) {
            f.receipt.refuse(bytes);
        }
    }

    /// The remote transport ended request `key` with no reply and no violation (connect, handshake or I/O failure):
    /// only that operation sees it, and the connection stays usable.
    pub(crate) fn remote_failed(&self, key: &str) {
        let failed = self
            .in_flight
            .lock()
            .unwrap()
            .get(key)
            .map(|f| f.receipt.clone());
        if let Some(receipt) = failed {
            receipt.failed.store(true, Ordering::Release);
            receipt.failed_wake.notify_one();
        }
    }

    /// Resolves when nobody waits for request `key` any more: its flight is gone, or its owner ended, lost the Host's
    /// authority, tripped a limit or reached its deadline. Only a call owes the guard's cancellation line, so this is
    /// what ends the transport's connection for a request that owes none (a list page). It owns no timer of its own
    /// beyond the owner's deadline.
    pub(crate) async fn remote_lost(&self, key: &str) {
        let Some(owner) = self
            .in_flight
            .lock()
            .unwrap()
            .get(key)
            .map(|f| f.owner.clone())
        else {
            return;
        };
        let mut epoch = self.epoch.subscribe();
        let mut host = owner.host_watch();
        loop {
            let waited = owner.owner_live()
                && !owner.tripped()
                && Instant::now() < owner.deadline()
                && self.in_flight.lock().unwrap().contains_key(key);
            if !waited {
                return;
            }
            tokio::select! {
                _ = epoch.changed() => {}
                _ = sleep_until(owner.deadline()) => {}
                _ = async {
                    match host.as_mut() {
                        Some(h) => {
                            tokio::select! {
                                _ = h.revoked.changed() => {}
                                _ = h.end.changed() => {}
                            }
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
            }
        }
    }

    /// The remote transport met a raw size cap while receiving the reply of request `key`: the same limit the guard
    /// applies to a pipe, reported before the connection closes.
    pub(crate) fn remote_limit(&self, key: &str) {
        let owner = self
            .in_flight
            .lock()
            .unwrap()
            .get(key)
            .map(|f| f.owner.clone());
        if let Some(owner) = owner {
            owner.remote_limit.store(true, Ordering::Release);
            owner.stamp(Instant::now());
            owner.wake.notify_waiters();
        }
    }

    /// One step of handing `line` to the adapter, ordered with every other decision about its owner. A nonempty
    /// poll is made only for an owner that is live now; a positive count advances the offset once; a pending poll adds
    /// nothing. The first poll is send start.
    fn step<W: AsyncWrite + Unpin>(
        &self,
        w: &mut W,
        cx: &mut Context<'_>,
        line: &mut Line,
    ) -> Poll<Step> {
        let _gate = self.order().lock().unwrap();
        if self.closed().is_some() {
            return Poll::Ready(Step::Closed(None));
        }
        if line.bound.is_none() {
            match self.bind(line) {
                Ok(bound) => line.bound = Some(bound),
                Err(why) => {
                    self.sent.withheld.fetch_add(1, Ordering::Relaxed);
                    return Poll::Ready(Step::Withheld(match why {
                        Refused::Handshake => Some(SynthClose::Negotiation),
                        Refused::Expired => Some(SynthClose::WriteStalled),
                        Refused::Quiet | Refused::Mismatch => None,
                    }));
                }
            }
        } else if !line
            .bound
            .as_ref()
            .is_some_and(|b| b.live() && !self.op_lost(b))
        {
            return Poll::Ready(self.lose(line));
        }
        line.polled.get_or_insert_with(Instant::now);
        match Pin::new(&mut *w).poll_write(cx, &line.bytes[line.offset..]) {
            Poll::Pending => Poll::Pending,
            // A zero completion on a nonempty buffer or an error: no refund, no replay, no cancel.
            Poll::Ready(Ok(0) | Err(_)) => Poll::Ready(self.broken(line)),
            Poll::Ready(Ok(n)) => {
                line.offset += n;
                if line.offset < line.bytes.len() {
                    return Poll::Ready(Step::Progress);
                }
                if let Some(key) = line.bound.as_ref().and_then(|b| b.key.as_ref())
                    && let Some(f) = self.in_flight.lock().unwrap().get_mut(key)
                {
                    f.handed = true;
                }
                Poll::Ready(Step::Full)
            }
        }
    }

    /// The one cancellation this guard owes next: a call whose whole line was handed off and is unanswered, once the
    /// obligation to cancel it has arisen: its owner lost authority (abandoned, ended, stopped, or its Host request
    /// cancelled or ended), its deadline passed, a tools change or limit tripped it, or its consumer was dropped.
    /// The obligation carries the instant of that event (a deadline keeps its own original time even when seen late),
    /// recorded here at the latest. It is the original reservation's own candidate, written through the same send
    /// boundary as the SDK's, which the boundary then treats as a duplicate. Only a state with a policy drives it;
    /// `None` once the connection is closed. It also retires the unanswered metadata requests of owners that are gone.
    fn owed_line(&self) -> Option<Line> {
        self.owed_scan().0
    }

    /// The scan of `owed_line` and, from the same instant and the same section, the earliest deadline of a fully
    /// handed-off, unanswered call whose obligation has not arisen at that instant. A deadline that passes after the
    /// scan is therefore still a future instant of this scan: a writer that waits on it wakes at once, so the
    /// obligation never depends on another task's wake.
    fn owed_scan(&self) -> (Option<Line>, Option<Instant>) {
        if self.principal.is_none() {
            return (None, None);
        }
        let _gate = self.order().lock().unwrap();
        if self.closed().is_some() {
            return (None, None);
        }
        let now = Instant::now();
        let mut flight = self.in_flight.lock().unwrap();
        flight.retain(|_, f| f.reserved || f.owner.owner_live());
        let mut horizon: Option<Instant> = None;
        let mut owed: Option<(u64, String)> = None;
        for (key, f) in flight.iter_mut().filter(|(_, f)| f.handed && f.reserved) {
            match f.loss(now) {
                Some(at) => {
                    f.owed_at = Some(f.owed_at.map_or(at, |o| o.min(at)));
                    let n = key.parse::<u64>().unwrap_or(u64::MAX);
                    if owed.as_ref().is_none_or(|(m, _)| n < *m) {
                        owed = Some((n, key.clone()));
                    }
                }
                None => {
                    let d = f.owner.deadline();
                    horizon = Some(horizon.map_or(d, |h| h.min(d)));
                }
            }
        }
        let Some((_, key)) = owed else {
            return (None, horizon);
        };
        let Ok(target) = serde_json::from_str::<Value>(&key) else {
            return (None, horizon);
        };
        let Ok(mut bytes) = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": target},
        })) else {
            return (None, horizon);
        };
        bytes.push(b'\n');
        (
            Some(Line {
                bytes,
                offset: 0,
                tag: Tag::None,
                class: Class::Cancel { target: Some(key) },
                bound: None,
                polled: None,
            }),
            None,
        )
    }

    /// One snapshot for a writer that is busy with another line or a flush: the end of the earliest window of an
    /// owed, unwritten cancellation, and the earliest deadline of a call whose obligation has not arisen at that same
    /// instant. Both come from one reading of the clock, so a deadline that passes later is still ahead of this
    /// snapshot and its timer fires at once; an obligation that arose is bounded by its original window.
    fn owed_clock(&self) -> (Option<Instant>, Option<Instant>) {
        if self.principal.is_none() {
            return (None, None);
        }
        let now = Instant::now();
        let flight = self.in_flight.lock().unwrap();
        let (mut expiry, mut horizon): (Option<Instant>, Option<Instant>) = (None, None);
        for f in flight.values().filter(|f| f.handed && f.reserved) {
            match f.loss(now) {
                Some(at) => {
                    let end = at + WRITE_DEADLINE;
                    expiry = Some(expiry.map_or(end, |e| e.min(end)));
                }
                None => {
                    let d = f.owner.deadline();
                    horizon = Some(horizon.map_or(d, |h| h.min(d)));
                }
            }
        }
        (expiry, horizon)
    }

    /// When a waiting writer must look at `line` again: its owner's deadline, or a cancellation's own window.
    fn horizon(&self, line: &Line) -> Instant {
        if let Some(bound) = &line.bound {
            return bound.horizon();
        }
        let owner = match line.tag {
            Tag::Scope(serial, _) => self.scopes.lock().unwrap().get(&serial).cloned(),
            Tag::None => self
                .negotiator
                .lock()
                .unwrap()
                .as_ref()
                .and_then(std::sync::Weak::upgrade),
            Tag::Bad => None,
        };
        owner.map_or_else(|| Instant::now() + WRITE_DEADLINE, |o| o.deadline())
    }

    /// Whether the exact operation this line is bound to has lost its consumer (or its flight is otherwise gone)
    /// while its scope may still be live. Read under the same order as the poll: a flight is removed only by a
    /// terminal path, and `owed_at` is set only by a loss of authority or of the consumer, so a line still being
    /// written whose flight is missing or marked has nothing left to be written for.
    fn op_lost(&self, bound: &Bound) -> bool {
        if bound.cancel {
            return false;
        }
        let Some(key) = &bound.key else {
            return false;
        };
        self.in_flight
            .lock()
            .unwrap()
            .get(key)
            .is_none_or(|f| f.owed_at.is_some())
    }

    /// Owner lost before the whole line was handed off. With zero handoff proved (only pending polls) the line is
    /// discarded and its id retired: the send charge stays, the reservation is released once, no cancel is owed. After a
    /// positive prefix, or for a cancellation, the transport is closed.
    fn lose(&self, line: &Line) -> Step {
        let Some(bound) = &line.bound else {
            return Step::Withheld(None);
        };
        let mut flight = self.in_flight.lock().unwrap();
        if let Some(key) = &bound.key
            && let Some(f) = flight.remove(key)
            && f.reserved
        {
            bound.owner.reserved.fetch_sub(1, Ordering::Relaxed);
        }
        if line.offset == 0 && !bound.cancel {
            Step::Discarded
        } else {
            Step::Closed(Some(SynthClose::WriteStalled))
        }
    }

    /// A write failed or completed with zero bytes: the transport closes and the reservation is retired once.
    fn broken(&self, line: &Line) -> Step {
        if let Some(bound) = &line.bound
            && let Some(key) = &bound.key
            && let Some(f) = self.in_flight.lock().unwrap().remove(key)
            && f.reserved
        {
            bound.owner.reserved.fetch_sub(1, Ordering::Relaxed);
        }
        Step::Closed(Some(SynthClose::Exited))
    }
}

/// Records, once, the moment `owner` was seen to have lost authority over its flights.
fn mark_owed(flight: &mut HashMap<String, Flight>, owner: &RequestReceive) {
    let now = Instant::now();
    owner.stamp(now);
    // An unanswered metadata request of an owner that is gone has nothing left to wait for; its late reply is
    // rejected as unknown, exactly as before. Only a tool call keeps its flight: it carries a cancellation.
    flight.retain(|_, f| f.reserved || !std::ptr::eq(&*f.owner, owner));
    for f in flight.values_mut() {
        if std::ptr::eq(&*f.owner, owner) {
            f.owed_at.get_or_insert(now);
        }
    }
}

/// How a line is addressed.
#[derive(Clone, Copy, Debug)]
enum Tag {
    /// Untagged: the SDK's own startup message.
    None,
    /// The scope serial and the operation serial of the decision the line was queued under.
    Scope(u64, Option<u64>),
    /// A tag that is not a scope serial.
    Bad,
}

#[derive(Debug)]
enum Class {
    Request {
        id: Value,
        method: String,
        call: bool,
        actual: Option<Work>,
    },
    Cancel {
        target: Option<String>,
    },
    Other {
        method: String,
    },
}

/// What the first nonempty poll bound a line to.
struct Bound {
    owner: Arc<RequestReceive>,
    key: Option<String>,
    cancel: bool,
    /// A cancellation's own bounded write window.
    window: Instant,
}

impl Bound {
    /// Whether the line may still be handed off: its owner is live and within its deadline and limits; a
    /// cancellation only needs its own window.
    fn live(&self) -> bool {
        if self.cancel {
            Instant::now() < self.window
        } else {
            self.owner.owner_live()
                && Instant::now() < self.owner.deadline()
                && !self.owner.tripped()
        }
    }

    /// When a waiting writer must look again.
    fn horizon(&self) -> Instant {
        if self.cancel {
            self.window
        } else {
            self.owner.deadline()
        }
    }
}

/// One complete line being handed to synth: the immutable bytes and the saved offset.
struct Line {
    bytes: Vec<u8>,
    offset: usize,
    tag: Tag,
    class: Class,
    bound: Option<Bound>,
    /// When the line's first poll was made.
    polled: Option<Instant>,
}

enum Refused {
    /// An owner that is not live, a withheld budget, a duplicate or unknown cancel target.
    Quiet,
    /// The line does not match the single-use decision, or its id is stale.
    Mismatch,
    /// A startup message out of order.
    Handshake,
    /// A cancellation whose original window ended before its first poll: never polled, the connection closes.
    Expired,
}

enum Step {
    Progress,
    Full,
    /// Never polled; the reason to close the connection, if any.
    Withheld(Option<SynthClose>),
    /// Zero handoff proved after pending polls only; the connection stays usable.
    Discarded,
    /// Stop writing; close with the reason unless the connection is already closed.
    Closed(Option<SynthClose>),
}

/// The decoded work a downstream line carries: its method, arguments or cursor.
fn work_of(method: &str, value: &Value) -> Option<Work> {
    let params = value.get("params");
    match method {
        "tools/list" => Some(Work::List {
            cursor: params
                .and_then(|p| p.get("cursor"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        }),
        "tools/call" => {
            let params = params?;
            let name = params.get("name")?.as_str()?.to_owned();
            let arguments = match params.get("arguments") {
                None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
                Some(a) => a.clone(),
            };
            Some(Work::Call { name, arguments })
        }
        _ => None,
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
    state.generation.fetch_add(1, Ordering::AcqRel);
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
            r = read_line(&mut reader, LINE_CAP, true, Some(SYNTH_LINE_DEADLINE), |n| {
                state.received_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }) => r,
            _ = closed.wait_for(Option::is_some) => return None,
        };
        // `instead`: what rmcp gets for this line once it is accepted.
        let mut instead = None;
        // `bytes`: the line as read, newline included. A dropped line has no content left: its `line` stays empty.
        let (line, bytes, dropped, message, error) = match read {
            Read::Line(line) => match classify_wire(&line, state.exact) {
                Ok((message, value)) => {
                    // Only an answer is replaced. An HTTP link decides on its own discover answers (remote.rs).
                    if matches!(message, Message::Response { .. })
                        && !state.remote
                        && state.handshake.lock().unwrap().discovering()
                    {
                        instead = older_only(&value);
                    }
                    let (bytes, error) = (line.len() + 1, value.get("error").is_some());
                    (line, bytes, false, message, error)
                }
                Err(v) => return Some(SynthClose::Framing(v)),
            },
            Read::Dropped { id, bytes } => {
                let message = Message::Response { id: id.into() };
                (Vec::new(), bytes, true, message, false)
            }
            Read::Eof => return None,
            Read::Bad(v) => return Some(SynthClose::Framing(v)),
        };
        let mut outside = false;
        // Every byte was counted on arrival; the line is attributed to a request only once its id is known, so a late
        // reply never charges, trips or completes the request active now.
        match message {
            Message::Response { id } => {
                let key = id.to_string();
                let refused;
                // One order and in_flight section decides acceptance, ordered against send start, handoff, retirement
                // and `abandon`. Only an accepted completion of a fully handed off request releases the id and its
                // reserved cancellation. A reply to a request past its deadline or limit, or abandoned, is discarded and
                // the call's owed cancellation stays for the send boundary. The receipt is recorded before the line is
                // forwarded to the SDK.
                let discarded = {
                    let _gate = state.order().lock().unwrap();
                    let mut flight = state.in_flight.lock().unwrap();
                    // long-parallel-runs S3: the reply to a start request is never dropped.
                    if dropped && flight.get(&key).is_some_and(|f| !f.work) {
                        return Some(SynthClose::Framing(Violation::Oversize));
                    }
                    let entry = flight.get(&key).filter(|f| f.handed).cloned();
                    // long-parallel-runs S3: a reply belongs to the owner of its wire id while that scope has not
                    // ended, whichever other requests use the connection.
                    let owner = entry
                        .as_ref()
                        .map(|f| f.owner.clone())
                        .filter(|o| !o.ended.load(Ordering::Acquire));
                    // The owner's authority is decided here, in this one section: the Host slot, its cancellation and the
                    // session end, the scope's own end, abandonment and stop, and the closed latch. A reply after any
                    // of them is late, whether or not the SDK side has noticed yet.
                    // A call whose own consumer was lost (its flight carries the loss) is late too, though its scope may
                    // be live: its reply never changes the receipt or the owed cancellation.
                    let live = |r: &Arc<RequestReceive>| {
                        Instant::now() < r.deadline()
                            && !r.tripped()
                            && r.owner_live()
                            && state.closed().is_none()
                            && entry.as_ref().is_some_and(|f| f.owed_at.is_none())
                    };
                    // long-parallel-runs S3: a reply over the receive cap by itself ends its own operation and is
                    // charged to nobody.
                    refused = bytes as u64 > REQUEST_RECEIVE_CAP
                        && entry.as_ref().is_some_and(|f| f.work)
                        && owner.as_ref().is_some_and(live);
                    if let Some(r) = &owner
                        && !refused
                        && !dropped
                    {
                        r.charge(bytes);
                        if r.tripped() {
                            state.revoke();
                        }
                    }
                    let accepted = owner.clone().filter(live);
                    match accepted {
                        // The operation is retired at once: a second reply is late, and a call owes its one
                        // cancellation.
                        Some(_) if refused => {
                            if let Some(f) = flight.get_mut(&key) {
                                f.receipt.refuse(bytes as u64);
                                if f.reserved {
                                    f.owed_at = Some(Instant::now());
                                } else {
                                    flight.remove(&key);
                                }
                            }
                            None
                        }
                        Some(r) => {
                            if let Some(f) = flight.remove(&key) {
                                if f.reserved {
                                    r.reserved.fetch_sub(1, Ordering::Relaxed);
                                }
                                let reply = Reply {
                                    error,
                                    bytes: line.len(),
                                };
                                *f.receipt.reply.lock().unwrap() = Some(reply);
                                if r.current.lock().unwrap().as_deref() == Some(key.as_str()) {
                                    *r.reply.lock().unwrap() = Some(reply);
                                }
                            }
                            None
                        }
                        None => {
                            if entry.as_ref().is_some_and(|f| !f.reserved) {
                                flight.remove(&key);
                            }
                            Some(owner.is_some())
                        }
                    }
                };
                if refused {
                    // The writer looks for the owed cancellation.
                    state.revoke();
                    continue;
                }
                if let Some(charged) = discarded {
                    state.late.fetch_add(1, Ordering::Relaxed);
                    // Late or unknown: never completes or changes another request.
                    let fits = if dropped {
                        // S3: a dropped line costs one message, whatever its size and whether its owner lives.
                        state.charge_outside(0)
                    } else {
                        charged || state.charge_outside(line.len())
                    };
                    if !fits {
                        return Some(SynthClose::OutsideWindow);
                    }
                    continue;
                }
            }
            Message::Notification { method } => {
                let list_changed = method == "notifications/tools/list_changed";
                // Invalidation is ordered with the writer's decision and first poll.
                let open = {
                    let _gate = state.order().lock().unwrap();
                    if list_changed {
                        // server-scale S5, S6: the catalog drops this server's entry, and a prepared result bound to
                        // its listing sees the count move before its first byte.
                        if let Some((count, wake)) = state.catalog.get() {
                            count.fetch_add(1, Ordering::SeqCst);
                            wake.notify_one();
                        }
                    }
                    // long-parallel-runs S3: charged to every request with an operation open here, and a tools change
                    // ends each of them.
                    let open = state.open_owners();
                    for r in &open {
                        r.charge(bytes);
                        if list_changed {
                            r.stamp(Instant::now());
                            r.list_changed.store(true, Ordering::Relaxed);
                        }
                    }
                    // A reply that joined this connection may still wait for its first byte: only that publication is
                    // invalidated, never one that did not use this link (S8). Nothing is charged to it.
                    for r in state.awaiting() {
                        if list_changed && r.joined(state) {
                            r.stamp(Instant::now());
                            r.list_changed.store(true, Ordering::Relaxed);
                            r.wake.notify_waiters();
                        }
                    }
                    open
                };
                if open.is_empty() {
                    if !state.charge_outside(line.len()) {
                        return Some(SynthClose::OutsideWindow);
                    }
                    if state.held_outside.load(Ordering::Relaxed) >= OUTSIDE_QUEUE {
                        return Some(SynthClose::OutsideQueue);
                    }
                    state.held_outside.fetch_add(1, Ordering::Relaxed);
                    outside = true;
                }
                for r in open {
                    if list_changed {
                        r.wake.notify_waiters();
                    }
                    if r.tripped() {
                        state.revoke();
                    }
                }
            }
            Message::Request { .. } => return Some(SynthClose::SynthRequest),
        }
        let line = instead.unwrap_or(line);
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
        #[cfg(test)]
        {
            state.hold.forward_entered.fetch_add(1, Ordering::SeqCst);
            tokio::select! {
                biased;
                _ = closed.wait_for(Option::is_some) => break,
                () = TestHold::released(&state.hold.forward) => {}
            }
        }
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

/// Wakes for a blocked synth writer: its own epoch (invalidation, abandonment, a narrowed deadline, a scope's end)
/// and the Host guard's cancellation epoch and session end.
struct Wake {
    own: watch::Receiver<u64>,
    host: Option<(watch::Receiver<u64>, watch::Receiver<Option<SessionEnd>>)>,
}

impl Wake {
    fn new(state: &SynthState) -> Self {
        Self {
            own: state.epoch.subscribe(),
            host: state
                .host_wake
                .get()
                .map(|h| (h.revoked.clone(), h.end.clone())),
        }
    }

    /// Resolves when an owner may have lost authority. A dropped sender never resolves it again and again.
    async fn revoked(&mut self) {
        async fn one<T>(rx: &mut watch::Receiver<T>) {
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        let Self { own, host } = self;
        match host {
            Some((revoked, end)) => tokio::select! {
                () = one(own) => {}
                () = one(revoked) => {}
                () = one(end) => {}
            },
            None => one(own).await,
        }
    }
}

/// Observes the flush of the adapter that already accepted a positive prefix of \`line\` the writer will never finish.
/// Nothing is written: no remaining work byte, no cancellation, no second frame. The original adapter stays owned by
/// the writer until its flush settles or the bound ends; dropping it is not an observation.
async fn observe_prefix<W: AsyncWrite + Unpin>(to_synth: &mut W, line: &Line) {
    if line.offset == 0 || line.offset >= line.bytes.len() {
        return;
    }
    let flush = poll_fn(|cx| Pin::new(&mut *to_synth).poll_flush(cx));
    let _ = timeout(WRITE_DEADLINE, flush).await;
}

/// Hands one complete line to the adapter and observes its flush. \`false\` when the writer must stop: the
/// connection is closed or already was. A line withheld or discarded with zero handoff leaves it usable. A
/// cancellation that is owed and whose own window ends while this line holds the writer closes the connection at that
/// original time. When the connection closes inside a line that was positively begun, the original adapter's flush is
/// still observed, bounded, before the writer lets it go.
async fn deliver<W: AsyncWrite + Unpin>(
    state: &SynthState,
    to_synth: &mut W,
    mut line: Line,
    closed: &mut watch::Receiver<Option<SynthClose>>,
    wake: &mut Wake,
) -> bool {
    #[cfg(test)]
    {
        state.hold.writer_entered.fetch_add(1, Ordering::SeqCst);
        tokio::select! {
            biased;
            _ = closed.wait_for(Option::is_some) => return false,
            () = TestHold::released(&state.hold.writer) => {}
        }
    }
    loop {
        // A cancellation line is checked against its own window by the send boundary, before its first poll.
        let own = line.bound.is_none() && matches!(line.class, Class::Cancel { .. });
        let (owed, owed_horizon) = state.owed_clock();
        if !own && owed.is_some_and(|end| Instant::now() >= end) {
            state.close(SynthClose::WriteStalled);
            observe_prefix(to_synth, &line).await;
            return false;
        }
        // long-parallel-runs S3: a stdio line not fully handed over in time would hold every other request of the
        // link. A remote link's line only goes into the transport's own pipe.
        let stall =
            (!state.remote).then(|| line.polled.unwrap_or_else(Instant::now) + WRITE_DEADLINE);
        if line.polled.is_some() && stall.is_some_and(|end| Instant::now() >= end) {
            state.close(SynthClose::WriteStalled);
            observe_prefix(to_synth, &line).await;
            return false;
        }
        let stop = owed.map_or_else(|| state.horizon(&line), |end| end.min(state.horizon(&line)));
        let stop = stall.map_or(stop, |end| end.min(stop));
        let until = owed_horizon.map_or(stop, |h| h.min(stop));
        let step = tokio::select! {
            biased;
            () = async { let _ = closed.wait_for(Option::is_some).await; } => {
                observe_prefix(to_synth, &line).await;
                return false;
            }
            step = poll_fn(|cx| state.step(&mut *to_synth, cx, &mut line)) => step,
            () = wake.revoked() => continue,
            () = sleep_until(until) => continue,
        };
        match step {
            Step::Progress => {}
            Step::Full => break,
            Step::Discarded => return true,
            Step::Withheld(why) | Step::Closed(why) => {
                let keep = matches!(step, Step::Withheld(None));
                if let Some(why) = why {
                    state.close(why);
                }
                // A failed or zero write is not an accepted prefix still in flight.
                if why != Some(SynthClose::Exited) {
                    observe_prefix(to_synth, &line).await;
                }
                return keep;
            }
        }
    }
    // The line was handed off whole. The adapter's flush is observed on its own, bounded by its own window and by the
    // window of any cancellation that becomes owed meanwhile.
    let end = match &line.bound {
        Some(b) if b.cancel => b.window,
        _ => Instant::now() + WRITE_DEADLINE,
    };
    let flush = poll_fn(|cx| Pin::new(&mut *to_synth).poll_flush(cx));
    tokio::pin!(flush);
    let flushed = loop {
        let (owed, owed_horizon) = state.owed_clock();
        let stop = owed.map_or(end, |owed| owed.min(end));
        let until = owed_horizon.map_or(stop, |h| h.min(stop));
        tokio::select! {
            biased;
            () = async { let _ = closed.wait_for(Option::is_some).await; } => break None,
            r = &mut flush => break Some(Some(r)),
            () = wake.revoked() => {}
            () = sleep_until(until) => {
                if Instant::now() >= stop {
                    break Some(None);
                }
            }
        }
    };
    match flushed {
        // The connection closed: nothing new is accepted, but the adapter's flush of the line already handed off
        // stays observed on this same writer until it settles or its window ends.
        None => {
            let _ = timeout_at(end, &mut flush).await;
            false
        }
        Some(Some(Ok(()))) => true,
        // Closing releases every send queued behind this one: the owner tears down the client and synth.
        Some(None) => {
            state.close(SynthClose::WriteStalled);
            false
        }
        Some(Some(Err(_))) => {
            state.close(SynthClose::Exited);
            false
        }
    }
}

/// Reads rmcp's lines for the writer, one at a time. The writer takes a line off the queue only after it has finished
/// with the one before; an end or a violation travels the queue in order, so a line before it is still written.
async fn synth_read(
    state: Arc<SynthState>,
    from_rmcp: ReadHalf<SimplexStream>,
    queue: mpsc::Sender<Read>,
) {
    let mut reader = BufReader::new(from_rmcp);
    let mut closed = state.watch_closed();
    loop {
        let read = tokio::select! {
            r = read_line(&mut reader, LINE_CAP, false, None, |_| {}) => r,
            _ = closed.wait_for(Option::is_some) => return,
        };
        let more = matches!(read, Read::Line(_));
        if queue.send(read).await.is_err() {
            return;
        }
        #[cfg(test)]
        state.hold.admitted.fetch_add(1, Ordering::SeqCst);
        if !more {
            return;
        }
    }
}

async fn synth_outbound<W: AsyncWrite + Unpin>(
    state: Arc<SynthState>,
    from_rmcp: ReadHalf<SimplexStream>,
    mut to_synth: W,
) {
    let mut closed = state.watch_closed();
    let mut wake = Wake::new(&state);
    let (queue, mut lines) = mpsc::channel(1);
    tokio::spawn(synth_read(state.clone(), from_rmcp, queue));
    // A line the SDK had ready when an owed cancellation took the writer: kept, never dropped or reread.
    let mut held: Option<Read> = None;
    loop {
        // A cancellation the guard owes is written first, at a complete-frame boundary, ahead of later SDK work and of
        // the end of the SDK's input; the SDK's own candidate for it is then a duplicate.
        let (owed, horizon) = state.owed_scan();
        if let Some(owed) = owed {
            if !deliver(&state, &mut to_synth, owed, &mut closed, &mut wake).await {
                return;
            }
            continue;
        }
        let read = match held.take() {
            Some(read) => read,
            None => {
                // A passive test gate between the scan above and the wait below; it adds no wake and no decision.
                #[cfg(test)]
                {
                    state.hold.scan_entered.fetch_add(1, Ordering::SeqCst);
                    tokio::select! {
                        biased;
                        _ = closed.wait_for(Option::is_some) => return,
                        () = TestHold::released(&state.hold.scan) => {}
                    }
                }
                let read = tokio::select! {
                    biased;
                    _ = closed.wait_for(Option::is_some) => return,
                    read = lines.recv() => match read {
                        Some(read) => read,
                        None => return state.close(SynthClose::Shutdown),
                    },
                    () = wake.revoked() => continue,
                    () = sleep_until(horizon.unwrap_or_else(Instant::now)), if horizon.is_some() => continue,
                };
                // A passive test gate between taking the item and the second owed scan below.
                #[cfg(test)]
                {
                    state.hold.post_read_entered.fetch_add(1, Ordering::SeqCst);
                    tokio::select! {
                        biased;
                        _ = closed.wait_for(Option::is_some) => return,
                        () = TestHold::released(&state.hold.post_read) => {}
                    }
                }
                read
            }
        };
        // What was obligated while this item waited comes first; the item itself waits for the next boundary.
        if let Some(owed) = state.owed_line() {
            held = Some(read);
            if !deliver(&state, &mut to_synth, owed, &mut closed, &mut wake).await {
                return;
            }
            continue;
        }
        let line = match read {
            Read::Line(raw) => {
                let Some(line) = state.prepare(&raw) else {
                    return state.close(SynthClose::Shutdown);
                };
                line
            }
            _ => return state.close(SynthClose::Shutdown),
        };
        if !deliver(&state, &mut to_synth, line, &mut closed, &mut wake).await {
            return;
        }
    }
}

/// Test only: scripted reads of the clock by the preparation check ([`RequestReceive::expired`]) on the current
/// thread. Nothing reads it in production (it is compiled out).
#[cfg(test)]
pub(crate) mod test_clock {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use tokio::time::Instant;

    thread_local! {
        static READS: RefCell<VecDeque<Instant>> = const { RefCell::new(VecDeque::new()) };
    }

    /// Queues the reads the next preparation checks will see, in order.
    pub(crate) fn script(reads: impl IntoIterator<Item = Instant>) {
        READS.with(|r| r.borrow_mut().extend(reads));
    }

    pub(super) fn next() -> Option<Instant> {
        READS.with(|r| r.borrow_mut().pop_front())
    }

    /// The scripted reads no check has consumed yet.
    pub(crate) fn left() -> usize {
        READS.with(|r| r.borrow().len())
    }

    pub(crate) fn clear() {
        READS.with(|r| r.borrow_mut().clear());
    }
}

/// Test only: the guard state of the newest [`crate::downstream::Downstream`] built on this thread, so an in-crate test
/// that drives a whole Host session (which builds its own Downstream) can reach the private holds of that guard.
/// Nothing reads it in production (it is compiled out).
#[cfg(test)]
pub(crate) mod test_tap {
    use std::cell::RefCell;
    use std::sync::Arc;

    use super::SynthState;

    thread_local! {
        static LAST: RefCell<Option<Arc<SynthState>>> = const { RefCell::new(None) };
    }

    pub(crate) fn publish(state: &Arc<SynthState>) {
        LAST.with(|last| *last.borrow_mut() = Some(state.clone()));
    }

    pub(crate) fn last() -> Option<Arc<SynthState>> {
        LAST.with(|last| last.borrow().clone())
    }

    pub(crate) fn clear() {
        LAST.with(|last| *last.borrow_mut() = None);
    }
}

#[cfg(test)]
mod tests {
    //! The synth writer against a cooperative adapter that does exactly what each nonempty poll is scripted to do:
    //! pending, a positive prefix, zero, or an error, with a flush that can be held. The decision and the writer
    //! are the production ones; only the adapter is scripted.

    use std::io;
    use std::task::Waker;

    use tokio::io::{DuplexStream, duplex};

    use super::*;
    use crate::settings::Mode;

    fn scanned(parts: &[&[u8]]) -> Option<u64> {
        let mut scan = IdScan::default();
        parts
            .iter()
            .all(|part| scan.feed(part))
            .then(|| scan.id())
            .flatten()
    }

    /// long-parallel-runs S3: the id of a dropped line, whatever its order and spacing, and every break of the rule.
    #[test]
    fn the_id_scan_names_only_an_unambiguous_reply() {
        for (line, id) in [
            (r#"{"id":7,"jsonrpc":"2.0","result":{}}"#, 7),
            (r#"{"result":{},"jsonrpc":"2.0","id":7}"#, 7),
            ("{ \"id\" :\t0 , \"result\" : {} }\r ", 0),
            (
                r#"{"result":{"id":1,"a":[{"id":2,"method":"x"}]},"id":7}"#,
                7,
            ),
            (r#"{"result":"\"id\":1,\\","id":7,"x":"id"}"#, 7),
            (r#"{"result":{"a\\":"method"},"id":7}"#, 7),
            (
                r#"{"x":"method","id":18446744073709551615}"#,
                18_446_744_073_709_551_615,
            ),
        ] {
            let bytes: Vec<&[u8]> = line.as_bytes().chunks(1).collect();
            assert_eq!(scanned(&[line.as_bytes()]), Some(id), "{line}");
            assert_eq!(scanned(&bytes), Some(id), "{line}");
        }
        for line in [
            r#"{"result":{}}"#,
            r#"{"id":1,"id":1}"#,
            r#"{"id":1,"method":"ping"}"#,
            r#"{"method" : "notifications/message","params":{}}"#,
            r#"{"id":1,"m\u0065thod":"ping"}"#,
            r#"{"\u0069d":1,"id":1}"#,
            r#"{"id":"1"}"#,
            r#"{"id":-1}"#,
            r#"{"id":1.0}"#,
            r#"{"id":1e3}"#,
            r#"{"id":01}"#,
            r#"{"id":1 2}"#,
            r#"{"id":null}"#,
            r#"{"id":{}}"#,
            r#"{"id":}"#,
            r#"{"id":18446744073709551616}"#,
            r#" {"id":1}"#,
            r#"[{"id":1}]"#,
            r#"{"id":1}x"#,
            r#"{"id":1}}"#,
            r#"{"id":1"#,
            r#"{"id":1,"a":"}"#,
            r#"{"id":1,"a":{}"#,
        ] {
            assert_eq!(scanned(&[line.as_bytes()]), None, "{line}");
        }
    }

    /// Reply-like lines from a fixed seed: any key order, spacing, nesting and escapes.
    struct Lines(u64);

    impl Lines {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }

        fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
            of[self.below(of.len() as u64) as usize]
        }

        fn space(&mut self) -> &'static str {
            self.pick(&["", "", "", " ", "\t", "\r", "  "])
        }

        fn string(&mut self) -> String {
            let pieces = [
                "id", "method", "a", "\\\"", "\\\\", "{", "}", "[", "]", ":", ",", " ", "\\u0069d",
                "é",
            ];
            let text: String = (0..self.below(4)).map(|_| self.pick(&pieces)).collect();
            format!("\"{text}\"")
        }

        fn value(&mut self, depth: u32) -> String {
            match self.below(if depth < 3 { 5 } else { 3 }) {
                0 => self
                    .pick(&[
                        "0",
                        "7",
                        "42",
                        "-1",
                        "1.5",
                        "1e3",
                        "18446744073709551615",
                        "18446744073709551616",
                    ])
                    .to_owned(),
                1 => self.string(),
                2 => self.pick(&["true", "false", "null"]).to_owned(),
                3 => self.object(depth + 1).0,
                _ => {
                    let items: Vec<String> =
                        (0..self.below(3)).map(|_| self.value(depth + 1)).collect();
                    format!("[{}{}]", self.space(), items.join(","))
                }
            }
        }

        /// An object's text and its members as written.
        fn object(&mut self, depth: u32) -> (String, Vec<(&'static str, String)>) {
            let keys = [
                "id",
                "id",
                "jsonrpc",
                "result",
                "error",
                "a",
                "method",
                "\\u0069d",
                "m\\u0065thod",
            ];
            let members: Vec<(&str, String)> = (0..self.below(5))
                .map(|_| {
                    let key = self.pick(&keys);
                    let value = if key == "id" && self.below(4) != 0 {
                        self.below(1000).to_string()
                    } else {
                        self.value(depth)
                    };
                    (key, value)
                })
                .collect();
            let body: Vec<String> = members
                .iter()
                .map(|(key, value)| {
                    let (a, b, c, d) = (self.space(), self.space(), self.space(), self.space());
                    format!("{a}\"{key}\"{b}:{c}{value}{d}")
                })
                .collect();
            (format!("{{{}}}", body.join(",")), members)
        }
    }

    /// long-parallel-runs S3: against the normal parser. Whenever the scan names an id, the parser reads the same id
    /// and no method, and the scan names one exactly when the members written allow it, at every split point.
    #[test]
    fn the_id_scan_agrees_with_the_parser_on_generated_replies() {
        let mut lines = Lines(0x9e37_79b9_7f4a_7c15);
        let mut named = 0;
        for _ in 0..5000 {
            let (mut line, members) = lines.object(0);
            line.push_str(lines.space());
            let ids: Vec<&String> = members
                .iter()
                .filter(|(key, _)| *key == "id")
                .map(|(_, value)| value)
                .collect();
            let plain = members
                .iter()
                .all(|(key, _)| !key.contains('\\') && *key != "method");
            let expected = match ids[..] {
                [id] if plain => id.parse::<u64>().ok(),
                _ => None,
            };
            let bytes = line.as_bytes();
            assert_eq!(scanned(&[bytes]), expected, "{line}");
            for at in 0..=bytes.len() {
                assert_eq!(scanned(&[&bytes[..at], &bytes[at..]]), expected, "{line}");
            }
            let parsed: Value = serde_json::from_str(&line).expect("a generated line is JSON");
            if let Some(id) = expected {
                named += 1;
                assert_eq!(parsed["id"].as_u64(), Some(id), "{line}");
                assert!(parsed.get("method").is_none(), "{line}");
            }
        }
        assert!(named > 300, "{named} lines named an id");
    }

    /// long-parallel-runs S4: a collection step takes a direct place and ignores runs.
    #[tokio::test(start_paused = true)]
    async fn a_collection_step_takes_a_direct_place_and_ignores_runs() {
        let (mut host_in, guard_in) = duplex(1 << 20);
        let (guard_out, _host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
        let gate = Arc::new(Gate::default());
        assert!(gate.attach(&guard.handle));
        let call = |id: u64, name: &str| {
            line(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": name, "arguments": {}}}))
        };
        for id in 0..RUN_PLACES as u64 {
            let run = call(id, crate::tools::RUN_CODE);
            host_in.write_all(&run).await.unwrap();
        }
        for id in 100..100 + DIRECT_PLACES as u64 - 1 {
            let direct = call(id, "synth__echo");
            host_in.write_all(&direct).await.unwrap();
        }
        settle().await;
        let step = gate.try_hold();
        assert!(matches!(step, Ok(Some(_))), "one direct place is free");
        drop(step);
        let fourth = call(200, "synth__echo");
        host_in.write_all(&fourth).await.unwrap();
        settle().await;
        assert!(matches!(gate.try_hold(), Err(false)), "no direct place");
    }

    /// L-F1: the first end publishes its instant with its reason, under the order, whatever consumer or watcher has
    /// or has not run: the instant is the guard's acceptance, a later end changes neither, and nothing polled the
    /// watch in between.
    #[tokio::test(start_paused = true)]
    async fn the_first_session_end_publishes_its_instant_with_its_reason() {
        let (_host_in, guard_in) = duplex(1 << 16);
        let (guard_out, _host_out) = duplex(1 << 16);
        let answer: Answer = Arc::new(|_, _| b"{}\n".to_vec());
        let handle = HostGuard::spawn(guard_in, guard_out, answer).handle;
        assert_eq!((handle.ended(), handle.ended_at()), (None, None));
        let accepted = Instant::now();
        handle.end(SessionEnd::Eof);
        tokio::time::sleep(Duration::from_secs(3)).await;
        handle.end(SessionEnd::Console);
        assert_eq!(handle.ended(), Some(SessionEnd::Eof), "the first reason");
        assert_eq!(
            handle.ended_at(),
            Some(accepted),
            "the first acceptance, not a later look at it"
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum Act {
        Take(usize),
        Zero,
        Fail,
    }

    #[derive(Default)]
    struct Ctl {
        script: VecDeque<Act>,
        taken: Vec<u8>,
        polls: usize,
        hold_flush: bool,
        fail_flush: bool,
        flushes: usize,
        write_waker: Option<Waker>,
        flush_waker: Option<Waker>,
        /// The buffer of the last poll that returned pending: the same buffer polled again is a re-poll of that
        /// operation (a stale wake), not a new attempt.
        pending_buf: Option<Vec<u8>>,
        fresh: usize,
        repolls: usize,
        flush_polls: usize,
    }

    /// An empty script is a pending adapter.
    #[derive(Clone, Default)]
    struct Adapter(Arc<Mutex<Ctl>>);

    impl Adapter {
        fn push(&self, acts: &[Act]) {
            let mut c = self.0.lock().unwrap();
            c.script.extend(acts.iter().copied());
            if let Some(w) = c.write_waker.take() {
                w.wake();
            }
        }

        /// The held flush now fails.
        fn fail_flush(&self) {
            let mut c = self.0.lock().unwrap();
            c.fail_flush = true;
            if let Some(w) = c.flush_waker.take() {
                w.wake();
            }
        }

        fn hold_flush(&self, hold: bool) {
            let mut c = self.0.lock().unwrap();
            c.hold_flush = hold;
            if !hold && let Some(w) = c.flush_waker.take() {
                w.wake();
            }
        }

        fn polls(&self) -> usize {
            self.0.lock().unwrap().polls
        }

        /// Nonempty polls that were not a repeat of a pending poll of the same buffer: first attempts, and the
        /// continuation of a positive prefix.
        fn fresh(&self) -> usize {
            self.0.lock().unwrap().fresh
        }

        /// Nonempty polls that repeated the pending poll of the same buffer (stale wakes, timer wakes).
        fn repolls(&self) -> usize {
            self.0.lock().unwrap().repolls
        }

        /// Every poll of the flush, pending or ready.
        fn flush_polls(&self) -> usize {
            self.0.lock().unwrap().flush_polls
        }

        fn flushes(&self) -> usize {
            self.0.lock().unwrap().flushes
        }

        fn taken(&self) -> Vec<u8> {
            self.0.lock().unwrap().taken.clone()
        }

        /// The complete lines the adapter took, parsed.
        fn sent(&self) -> Vec<Value> {
            let bytes = self.taken();
            let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
            lines.pop();
            lines
                .into_iter()
                .map(|l| serde_json::from_slice(l).unwrap())
                .collect()
        }
    }

    impl AsyncWrite for Adapter {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let mut c = self.0.lock().unwrap();
            if !buf.is_empty() {
                c.polls += 1;
                if c.pending_buf.as_deref() == Some(buf) {
                    c.repolls += 1;
                } else {
                    c.fresh += 1;
                }
                c.pending_buf = None;
            }
            match c.script.pop_front() {
                None => {
                    c.write_waker = Some(cx.waker().clone());
                    c.pending_buf = (!buf.is_empty()).then(|| buf.to_vec());
                    Poll::Pending
                }
                Some(Act::Take(n)) => {
                    let n = n.min(buf.len());
                    c.taken.extend_from_slice(&buf[..n]);
                    Poll::Ready(Ok(n))
                }
                Some(Act::Zero) => Poll::Ready(Ok(0)),
                Some(Act::Fail) => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let mut c = self.0.lock().unwrap();
            c.flush_polls += 1;
            if c.fail_flush {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            if c.hold_flush {
                c.flush_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            c.flushes += 1;
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct Rig {
        state: Arc<SynthState>,
        adapter: Adapter,
        rmcp_out: WriteHalf<SimplexStream>,
        rmcp_in: ReadHalf<SimplexStream>,
        synth_out: DuplexStream,
    }

    fn rig() -> Rig {
        rig_for(None)
    }

    /// A rig whose state is attached to a Host guard before its writer starts, as in a real session.
    fn rig_for(host: Option<&HostHandle>) -> Rig {
        start_rig(cold_state(host))
    }

    /// The guard state with no connection yet (generation 0): a scope can begin on it, as before a lazy first
    /// acquisition starts the connection.
    fn cold_state(host: Option<&HostHandle>) -> Arc<SynthState> {
        let state = SynthState::for_policy(true, Principal { mode: Mode::H });
        if let Some(host) = host {
            assert!(state.attach(host));
        }
        state
    }

    /// The lazy start of the one connection over a cold state: the generation becomes 1.
    fn start_rig(state: Arc<SynthState>) -> Rig {
        let (synth_out, from_synth) = duplex(1 << 20);
        let adapter = Adapter::default();
        let pipes = spawn_synth_guard(state.clone(), from_synth, adapter.clone());
        Rig {
            state,
            adapter,
            rmcp_out: pipes.rmcp_output,
            rmcp_in: pipes.rmcp_input,
            synth_out,
        }
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    /// Lets every task run until nothing else can: virtual time moves only when all are idle.
    async fn settle() {
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn call_work(args: &Value) -> Work {
        Work::Call {
            name: "echo".to_owned(),
            arguments: args.clone(),
        }
    }

    /// One SDK line of a tools/call carrying its scope tag and the serial of the decision currently issued for it (the
    /// SDK's tag of the operation it was queued for); a scope with no decision carries a serial never issued.
    fn call_line(owner: &RequestReceive, id: Value, args: &Value) -> Vec<u8> {
        queued_line(
            owner.serial(),
            owner.pending_op().unwrap_or(u64::MAX),
            id,
            args,
        )
    }

    /// One SDK line of a tools/call queued for the operation `op` of `scope`.
    fn queued_line(scope: u64, op: u64, id: Value, args: &Value) -> Vec<u8> {
        line(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "echo", "arguments": args, "_meta": {SCOPE_KEY: scope, OP_KEY: op}}}))
    }

    fn line(v: Value) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&v).unwrap();
        bytes.push(b'\n');
        bytes
    }

    fn untagged(id: Option<u64>, method: &str) -> Vec<u8> {
        let mut v = json!({"jsonrpc": "2.0", "method": method});
        if let Some(id) = id {
            v["id"] = json!(id);
        }
        line(v)
    }

    fn cancel_line(id: u64) -> Vec<u8> {
        line(
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}),
        )
    }

    async fn put(r: &mut Rig, bytes: Vec<u8>) {
        r.rmcp_out.write_all(&bytes).await.unwrap();
    }

    fn issue(r: &Rig, owner: &Arc<RequestReceive>, args: &Value) -> Arc<Receipt> {
        r.state
            .issue(owner, call_work(args), r.state.generation())
            .expect("a decision")
            .0
    }

    fn reply_line(id: u64) -> Vec<u8> {
        line(json!({"jsonrpc": "2.0", "id": id, "result": {"content": []}}))
    }

    const ALL: usize = usize::MAX;

    fn synthetic() -> Value {
        json!({"message": "synthetic"})
    }

    #[tokio::test(start_paused = true)]
    async fn writer_pending_only_zero_handoff_is_retired_on_stop() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        let receipt = issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(7), &synthetic())).await;
        settle().await;
        // The first nonempty poll is send start even though it was pending: one charge, one reservation.
        assert_eq!(r.adapter.polls(), 1);
        assert_eq!(r.state.sent.tools_call.load(Ordering::Relaxed), 1);
        assert_eq!(
            (owner.calls(), owner.requests(), owner.room()),
            (1, 1, REQUEST_MESSAGES - 2)
        );
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert!(r.adapter.taken().is_empty());
        // The owner stops: the blocked writer wakes, proves zero handoff and retires the id.
        r.state.end_request(&owner);
        settle().await;
        assert_eq!(r.adapter.polls(), 1, "no poll for a stopped owner");
        assert_eq!(r.state.owed_cancel(&owner), None);
        assert_eq!(
            owner.room(),
            REQUEST_MESSAGES - 1,
            "the charge stays, the reservation is released once"
        );
        assert_eq!(r.state.closed(), None, "the transport stays usable");
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        // A later queued copy and a cancel for an id never handed off are withheld.
        put(&mut r, call_line(&owner, json!(8), &synthetic())).await;
        put(&mut r, cancel_line(7)).await;
        settle().await;
        let c = &r.state.sent;
        assert_eq!(
            [&c.tools_call, &c.cancelled, &c.withheld].map(|n| n.load(Ordering::Relaxed)),
            [1, 0, 2]
        );
        assert_eq!(r.adapter.polls(), 1);
        // A fresh scope with a fresh decision is served on the same connection.
        let next = r.state.begin_request(far());
        issue(&r, &next, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&next, json!(9), &synthetic())).await;
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(9));
        assert!(
            sent[0]["params"].get("_meta").is_none(),
            "the tag never reaches synth"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn writer_deadline_with_zero_handoff_discards_the_line() {
        let mut r = rig();
        let owner = r
            .state
            .begin_request(Instant::now() + Duration::from_secs(1));
        issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(1), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.polls(), 1);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(r.adapter.polls(), 1);
        assert!(r.adapter.taken().is_empty());
        assert_eq!(r.state.owed_cancel(&owner), None);
        assert_eq!(r.state.closed(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn writer_prefix_then_pending_closes_on_a_lost_owner() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        issue(&r, &owner, &synthetic());
        r.adapter.push(&[Act::Take(5)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        // One positive poll smaller than the line, then a pending poll: still partial.
        assert_eq!(r.adapter.polls(), 2);
        assert_eq!(r.adapter.taken().len(), 5);
        assert_eq!(r.state.abandon(&owner), crate::result::OUTCOME_UNKNOWN);
        settle().await;
        assert_eq!(r.state.closed(), Some(SynthClose::WriteStalled));
        assert_eq!(r.adapter.taken().len(), 5, "the rest is withheld");
        assert_eq!(r.adapter.polls(), 2);
        assert_eq!(r.state.owed_cancel(&owner), None);
        assert_eq!(owner.room(), REQUEST_MESSAGES - 1);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn writer_continues_a_short_write_under_one_charge() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        let receipt = issue(&r, &owner, &synthetic());
        r.adapter.push(&[Act::Take(5), Act::Take(ALL)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.polls(), 2);
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(3));
        assert_eq!(owner.messages(), 1, "one charge however many polls");
        assert_eq!(owner.room(), REQUEST_MESSAGES - 2, "one reservation");
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(r.adapter.flushes(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn writer_zero_completion_and_error_close_without_retry() {
        for act in [Act::Zero, Act::Fail] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            issue(&r, &owner, &synthetic());
            r.adapter.push(&[act]);
            put(&mut r, call_line(&owner, json!(1), &synthetic())).await;
            settle().await;
            assert_eq!(r.state.closed(), Some(SynthClose::Exited), "{act:?}");
            assert_eq!(r.adapter.polls(), 1, "no retry");
            assert_eq!(r.state.sent.tools_call.load(Ordering::Relaxed), 1);
            assert_eq!(
                owner.room(),
                REQUEST_MESSAGES - 1,
                "the reservation is retired once"
            );
            assert_eq!(r.state.owed_cancel(&owner), None);
            assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn writer_accepts_a_reply_before_the_flush_completes() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        let receipt = issue(&r, &owner, &synthetic());
        r.adapter.hold_flush(true);
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        // The whole line was handed off; the flush is still pending.
        assert_eq!(r.adapter.sent().len(), 1);
        assert_eq!(r.adapter.flushes(), 0);
        assert_eq!(r.state.owed_cancel(&owner), Some(json!(3)));
        // A complete reply to that id is accepted on its own, before the SDK sees it.
        r.synth_out.write_all(&reply_line(3)).await.unwrap();
        settle().await;
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        let accepted = receipt.reply().expect("the receipt");
        assert!(!accepted.error);
        assert_eq!(r.state.owed_cancel(&owner), None);
        // The flush completes afterwards.
        r.adapter.hold_flush(false);
        settle().await;
        assert_eq!(r.adapter.flushes(), 1);
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        let mut forwarded = String::new();
        let mut reader = BufReader::new(&mut r.rmcp_in);
        timeout(Duration::from_secs(1), reader.read_line(&mut forwarded))
            .await
            .unwrap()
            .unwrap();
        assert!(forwarded.contains("\"id\":3"));
    }

    #[tokio::test(start_paused = true)]
    async fn writer_keeps_a_receipt_when_the_flush_fails() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        let receipt = issue(&r, &owner, &synthetic());
        r.adapter.hold_flush(true);
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        r.synth_out.write_all(&reply_line(3)).await.unwrap();
        settle().await;
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        // The held flush fails after the receipt: the transport closes, the receipt and the sent line stand.
        r.adapter.fail_flush();
        settle().await;
        assert_eq!(r.state.closed(), Some(SynthClose::Exited));
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        assert_eq!(r.adapter.sent().len(), 1);
        assert_eq!(r.adapter.polls(), 1, "no replay");
    }

    /// The one owed cancel is ordered after a pending flush. The guard drives that cancel itself (it is the local
    /// candidate), so every SDK copy of it is a duplicate the send boundary withholds: the two-copy row requires
    /// exactly two withheld, the one-copy row exactly one, and both exactly one cancel, one charge and the same
    /// bytes. The original two-copy row is kept; its earlier expectation of one withheld counted the local drive as
    /// one of the two SDK lines (it is not an SDK line), which no longer holds with an autonomous sender.
    #[tokio::test(start_paused = true)]
    async fn writer_orders_the_one_cancel_after_a_pending_flush() {
        for copies in [2usize, 1] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            issue(&r, &owner, &synthetic());
            r.adapter.hold_flush(true);
            r.adapter.push(&[Act::Take(ALL)]);
            put(&mut r, call_line(&owner, json!(4), &synthetic())).await;
            settle().await;
            let call_bytes = r.adapter.taken();
            assert_eq!(r.state.abandon(&owner), crate::result::OUTCOME_UNKNOWN);
            // The SDK's best-effort copies and the local obligation race for the same target.
            for _ in 0..copies {
                put(&mut r, cancel_line(4)).await;
            }
            r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
            settle().await;
            assert_eq!(
                r.adapter.taken(),
                call_bytes,
                "{copies}: no cancel behind a pending flush"
            );
            r.adapter.hold_flush(false);
            settle().await;
            let sent = r.adapter.sent();
            assert_eq!(sent.len(), 2, "{copies}: the call and exactly one cancel");
            assert_eq!(sent[1]["method"], "notifications/cancelled");
            assert_eq!(sent[1]["params"]["requestId"], json!(4));
            let mut expected = call_bytes.clone();
            expected.extend_from_slice(
                br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}"#,
            );
            expected.push(b'\n');
            assert_eq!(
                r.adapter.taken(),
                expected,
                "{copies}: exact bytes, nothing before or after the release"
            );
            let c = &r.state.sent;
            assert_eq!(
                [&c.tools_call, &c.cancelled, &c.withheld].map(|n| n.load(Ordering::Relaxed)),
                [1, 1, copies as u64],
                "{copies}: one call, one cancel, every SDK copy withheld"
            );
            assert_eq!(
                owner.room(),
                REQUEST_MESSAGES - 2,
                "{copies}: no further charge"
            );
            assert_eq!(r.adapter.fresh(), 2, "{copies}: no retry");
            assert_eq!(r.state.closed(), None, "{copies}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn writer_refuses_a_message_that_is_not_its_decision() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        let receipt = issue(&r, &owner, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(
            &mut r,
            call_line(&owner, json!(1), &json!({"message": "found"})),
        )
        .await;
        settle().await;
        assert_eq!(r.adapter.polls(), 0, "refused before any poll");
        assert!(owner.refused());
        assert_eq!(r.state.sent.tools_call.load(Ordering::Relaxed), 0);
        assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 1);
        assert_eq!(receipt.state(), crate::result::NOT_DISPATCHED);
        assert_eq!(r.state.closed(), None);
        // The scope sends nothing else and gets no new decision.
        assert!(
            r.state
                .issue(&owner, call_work(&synthetic()), r.state.generation())
                .is_none()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn writer_decision_is_single_use_and_a_peer_marker_is_no_authority() {
        let mut r = rig();
        // A tag with no decision behind it.
        let bare = r.state.begin_request(far());
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        put(&mut r, call_line(&bare, json!(1), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.polls(), 0);
        assert!(bare.refused());
        // One decision serves one message.
        let owner = r.state.begin_request(far());
        issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(2), &synthetic())).await;
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.polls(), 1);
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(2));
        assert_eq!(r.state.sent.tools_call.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn writer_refuses_stale_and_non_numeric_ids() {
        let mut r = rig();
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        for (id, sent) in [
            (json!(5), true),
            (json!(5), false),
            (json!(4), false),
            (json!("x"), false),
            (json!(6), true),
        ] {
            let owner = r.state.begin_request(far());
            issue(&r, &owner, &synthetic());
            put(&mut r, call_line(&owner, id.clone(), &synthetic())).await;
            settle().await;
            assert_eq!(owner.refused(), !sent, "{id}");
            assert_eq!(owner.requests(), u32::from(sent), "{id}");
        }
        assert_eq!(r.adapter.polls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn writer_startup_messages_follow_their_order_once() {
        // The legacy sequence, then work, is admitted; a repeat or a late startup message closes the connection.
        let mut r = rig();
        let owner = r.state.begin_request(far());
        r.state.set_negotiator(&owner);
        r.adapter.push(&[Act::Take(ALL); 4]);
        put(&mut r, untagged(Some(0), "server/discover")).await;
        put(&mut r, untagged(Some(1), "initialize")).await;
        put(&mut r, untagged(None, "notifications/initialized")).await;
        issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(2), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 4);
        assert_eq!(r.state.closed(), None);
        put(&mut r, untagged(Some(3), "initialize")).await;
        settle().await;
        assert_eq!(r.state.closed(), Some(SynthClose::Negotiation));
        assert_eq!(r.adapter.polls(), 4);

        for early in ["notifications/initialized", "tools/list"] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            r.state.set_negotiator(&owner);
            r.adapter.push(&[Act::Take(ALL)]);
            put(
                &mut r,
                untagged(early.contains("tools").then_some(0), early),
            )
            .await;
            settle().await;
            assert_eq!(r.adapter.polls(), 0, "{early}");
        }
        // A third discover is one more than a version retry.
        let mut r = rig();
        let owner = r.state.begin_request(far());
        r.state.set_negotiator(&owner);
        r.adapter.push(&[Act::Take(ALL); 3]);
        for id in 0..3 {
            put(&mut r, untagged(Some(id), "server/discover")).await;
        }
        settle().await;
        assert_eq!(r.adapter.polls(), 2);
        assert_eq!(r.state.closed(), Some(SynthClose::Negotiation));
    }

    #[tokio::test(start_paused = true)]
    async fn writer_receipts_are_per_call_and_survive_abandonment() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        // Call 0 is answered.
        let first = owner.bind_relay();
        issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(1), &synthetic())).await;
        settle().await;
        r.synth_out.write_all(&reply_line(1)).await.unwrap();
        settle().await;
        assert_eq!(first.state(), crate::result::RESPONSE_RECEIVED);
        // Call 1 starts and is never answered; the scope's latest-send evidence is reset, call 0's receipt is not.
        let second = owner.bind_relay();
        issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(2), &synthetic())).await;
        settle().await;
        assert_eq!(second.state(), crate::result::OUTCOME_UNKNOWN);
        assert!(owner.reply().is_none());
        assert_eq!(first.state(), crate::result::RESPONSE_RECEIVED);
        // A call that never reached send start stays not dispatched, and abandoning keeps every receipt.
        let third = owner.bind_relay();
        r.state.abandon(&owner);
        assert_eq!(third.state(), crate::result::NOT_DISPATCHED);
        assert_eq!(second.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(first.state(), crate::result::RESPONSE_RECEIVED);
    }

    /// long-parallel-runs S4 (b): issuing a decision voids no other; each is consumed by its own operation's line,
    /// once, and each receipt is that operation's own.
    #[tokio::test(start_paused = true)]
    async fn two_unused_decisions_are_each_consumed_once() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        r.adapter
            .push(&[Act::Take(ALL), Act::Take(ALL), Act::Take(ALL)]);
        let first = issue(&r, &owner, &synthetic());
        let first_op = owner.pending_op().unwrap();
        let second = issue(&r, &owner, &synthetic());
        let second_op = owner.pending_op().unwrap();
        for (op, id) in [(first_op, 1), (second_op, 2), (first_op, 3)] {
            put(
                &mut r,
                queued_line(owner.serial(), op, json!(id), &synthetic()),
            )
            .await;
            settle().await;
        }
        let sent = r.adapter.sent();
        assert_eq!(
            sent.iter().map(|v| v["id"].clone()).collect::<Vec<_>>(),
            [json!(1), json!(2)],
            "a consumed decision serves no second line"
        );
        assert!(!owner.tripped(), "the repeated line is only withheld");
        r.synth_out.write_all(&reply_line(2)).await.unwrap();
        settle().await;
        assert_eq!(second.state(), crate::result::RESPONSE_RECEIVED);
        assert_eq!(first.state(), crate::result::OUTCOME_UNKNOWN);
    }

    /// long-parallel-runs S3: a line that is stopped after part of it went out closes the connection, which ends the
    /// other open call as unknown.
    #[tokio::test(start_paused = true)]
    async fn a_half_written_stopped_line_ends_every_open_call() {
        let mut r = rig();
        let other = r.state.begin_request(far());
        let stopping = r
            .state
            .begin_request(Instant::now() + Duration::from_secs(1));
        r.adapter.push(&[Act::Take(ALL), Act::Take(10)]);
        let receipt = issue(&r, &other, &synthetic());
        put(&mut r, call_line(&other, json!(1), &synthetic())).await;
        settle().await;
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        let half = issue(&r, &stopping, &synthetic());
        put(&mut r, call_line(&stopping, json!(2), &synthetic())).await;
        settle().await;
        assert_eq!(r.state.closed(), None, "the second line is half out");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(
            r.state.closed().is_some(),
            "the stopped half line closed it"
        );
        assert_eq!(half.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert!(
            r.state.flight_idle(),
            "no call of the connection stays open"
        );
        r.synth_out.write_all(&reply_line(1)).await.ok();
        settle().await;
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
    }

    #[tokio::test(start_paused = true)]
    async fn writer_refuses_a_decision_on_a_stale_generation() {
        let r = rig();
        let owner = r.state.begin_request(far());
        let stale = r.state.generation() + 1;
        assert!(
            r.state
                .issue(&owner, call_work(&synthetic()), stale)
                .is_none()
        );
    }
    // ------------------------------------------------------------------ B2 controls (characterization)
    //
    // Each control states the required outcome. Where the current draft is known to differ, the test says so; the
    // lead runs them before the production fixes. Controls marked "positive" hold on the draft as well.

    /// A Host guard in front of the rig, so the active slot, its cancellation and the session end are real.
    struct HostRig {
        rig: Rig,
        host_in: DuplexStream,
        handle: HostHandle,
        // Kept alive: dropping either rmcp end would end the session.
        _rmcp_in: ReadHalf<SimplexStream>,
        _rmcp_out: WriteHalf<SimplexStream>,
        _host_out: DuplexStream,
    }

    fn quiet_answer() -> Answer {
        Arc::new(|_, _| b"{}\n".to_vec())
    }

    /// One Host tools/call (id 1) becomes the active slot, and a request scope binds to it.
    async fn host_rig() -> (HostRig, Arc<RequestReceive>) {
        let (host_in, guard_in) = duplex(1 << 20);
        let (guard_out, host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
        let rig = rig_for(Some(&guard.handle));
        let mut h = HostRig {
            rig,
            host_in,
            handle: guard.handle,
            _rmcp_in: guard.rmcp_input,
            _rmcp_out: guard.rmcp_output,
            _host_out: host_out,
        };
        let call = line(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"message": "synthetic"}}}));
        h.host_in.write_all(&call).await.unwrap();
        settle().await;
        let owner = h.rig.state.begin_request(far());
        assert!(owner.owner_live(), "the scope is bound to the active slot");
        (h, owner)
    }

    fn host_cancel() -> Vec<u8> {
        line(
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}),
        )
    }

    /// Issues the decision and hands the whole line (wire id 3) to the adapter, flush held, so the call is fully
    /// handed off and unanswered.
    async fn handed_off(r: &mut Rig, owner: &Arc<RequestReceive>) -> Arc<Receipt> {
        let receipt = issue(r, owner, &synthetic());
        r.adapter.hold_flush(true);
        r.adapter.push(&[Act::Take(ALL)]);
        put(r, call_line(owner, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1, "an independent positive handoff");
        assert_eq!(r.state.owed_cancel(owner), Some(json!(3)));
        receipt
    }

    #[derive(Clone, Copy, Debug)]
    enum Stop {
        HostCancel,
        HostEnd,
        Closed,
    }

    async fn stop(h: &mut HostRig, how: Stop) {
        match how {
            Stop::HostCancel => h.host_in.write_all(&host_cancel()).await.unwrap(),
            Stop::HostEnd => h.handle.end(SessionEnd::Eof),
            Stop::Closed => h.rig.state.close(SynthClose::Exited),
        }
        settle().await;
    }

    /// B2-F1. The Host stopped (cancelled the slot, ended the session) or the connection was closed first, and the
    /// SDK-side stop handling has deliberately not run (no abandon, no end_request). A complete raw reply that arrives
    /// afterwards is late: the receipt stays outcome_unknown, the reply is counted late and the owed cancellation
    /// stays. Expected on the current draft: HostCancel and HostEnd accept the reply (response_received).
    #[tokio::test(start_paused = true)]
    async fn controls_f1_reply_after_an_ordered_stop_is_late() {
        for how in [Stop::HostCancel, Stop::HostEnd, Stop::Closed] {
            let (mut h, owner) = host_rig().await;
            let receipt = handed_off(&mut h.rig, &owner).await;
            stop(&mut h, how).await;
            let injected = h.rig.synth_out.write_all(&reply_line(3)).await;
            // A closed connection stops reading, so its peer may refuse the write: that is evidence of the closure,
            // not of a parsed late reply. The two Host stops keep the input open, and the reply must reach the guard.
            match how {
                Stop::Closed => {}
                Stop::HostCancel | Stop::HostEnd => injected.expect("the input stays open"),
            }
            settle().await;
            assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{how:?}");
            assert!(receipt.reply().is_none(), "{how:?}");
            assert!(owner.reply().is_none(), "{how:?}");
            let late = h.rig.state.late.load(Ordering::Relaxed);
            match how {
                // Counted late, and the owed cancellation stays (the held flush is ahead of it).
                Stop::HostCancel | Stop::HostEnd => {
                    assert_eq!(late, 1, "{how:?}");
                    assert_eq!(h.rig.state.owed_cancel(&owner), Some(json!(3)), "{how:?}");
                }
                // The close released the reservation once and no reply was parsed after it.
                Stop::Closed => {
                    assert_eq!(late, 0, "{how:?}");
                    assert_eq!(h.rig.state.owed_cancel(&owner), None, "{how:?}");
                    assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{how:?}");
                }
            }
        }
    }

    /// B2-F1, the other order (positive). A complete reply accepted before the Host stops stays received through the
    /// stop and through the later SDK-side handling.
    #[tokio::test(start_paused = true)]
    async fn controls_f1_reply_before_an_ordered_stop_stays_received() {
        for how in [Stop::HostCancel, Stop::HostEnd, Stop::Closed] {
            let (mut h, owner) = host_rig().await;
            let receipt = handed_off(&mut h.rig, &owner).await;
            h.rig.synth_out.write_all(&reply_line(3)).await.unwrap();
            settle().await;
            assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED, "{how:?}");
            stop(&mut h, how).await;
            assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED, "{how:?}");
            assert_eq!(h.rig.state.owed_cancel(&owner), None, "{how:?}");
            // The SDK-side handling that runs later changes nothing.
            assert_eq!(
                h.rig.state.abandon(&owner),
                crate::result::RESPONSE_RECEIVED,
                "{how:?}"
            );
            assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED, "{how:?}");
            assert_eq!(h.rig.state.late.load(Ordering::Relaxed), 0, "{how:?}");
        }
    }

    /// B2-F3. A queued line of an earlier operation never consumes a later operation's decision in the same scope.
    /// The writer is busy with another scope's line, so the old line is queued unread. Its consumer is dropped
    /// (the decision retired) and an identical operation is decided before the old line is processed. Required: the
    /// old line is withheld with zero handoff, the later receipt is untouched, and the later line is then sent under
    /// its own receipt. Expected on the current draft: the old line takes the later decision and is sent.
    #[tokio::test(start_paused = true)]
    async fn controls_f3_an_old_queued_line_cannot_take_a_later_decision() {
        let mut r = rig();
        let blocker = r.state.begin_request(far());
        issue(&r, &blocker, &synthetic());
        put(&mut r, call_line(&blocker, json!(1), &synthetic())).await;
        settle().await;
        assert_eq!(
            r.adapter.polls(),
            1,
            "the writer is busy with the blocker's line"
        );

        let owner = r.state.begin_request(far());
        let first = owner.bind_relay();
        issue(&r, &owner, &synthetic());
        put(&mut r, call_line(&owner, json!(2), &synthetic())).await;
        // The first operation's consumer goes away before its line is polled; an identical one is decided.
        owner.retire();
        let second = owner.bind_relay();
        issue(&r, &owner, &synthetic());
        settle().await;
        assert_eq!(r.adapter.polls(), 1, "still the blocker's line");

        // The blocker ends; the old line is processed next.
        r.state.end_request(&blocker);
        settle().await;
        assert_eq!(r.adapter.polls(), 1, "the old line was never polled");
        assert!(!second.started(), "the later operation has not started");
        assert_eq!(first.state(), crate::result::NOT_DISPATCHED);
        assert_eq!(second.state(), crate::result::NOT_DISPATCHED);
        assert_eq!(owner.requests(), 0);

        // The later operation's own line is sent under its own receipt.
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], json!(3));
        assert!(second.started());
        assert_eq!(second.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(first.state(), crate::result::NOT_DISPATCHED);
    }

    /// B2-F6. A full handoff whose SDK consumer is gone, so the SDK never enqueues its best-effort cancel: the guard
    /// still drives the one owed cancellation, once. A later SDK candidate for the same id is withheld. Expected on
    /// the current draft: nothing is written until an SDK line arrives, so the first assertion fails.
    #[tokio::test(start_paused = true)]
    async fn controls_f6_a_lost_sdk_consumer_still_drives_the_owed_cancel() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        handed_off(&mut r, &owner).await;
        r.adapter.hold_flush(false);
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        assert_eq!(r.state.abandon(&owner), crate::result::OUTCOME_UNKNOWN);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(
            sent.len(),
            2,
            "the call and the owed cancel, with no SDK line"
        );
        assert_eq!(sent[1]["method"], "notifications/cancelled");
        assert_eq!(sent[1]["params"]["requestId"], json!(3));
        // The SDK's own candidate arrives later and is a duplicate.
        put(&mut r, cancel_line(3)).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 2);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.adapter.polls(), 2, "no retry");
        assert_eq!(r.state.closed(), None);
    }

    /// B2-F6. One absolute window covers the flush of a call and its cancellation. The flush is held for most of the
    /// window, then released; the cancel write never completes. The connection must close by the end of the original
    /// window (not a fresh one), with the cancel polled once and no retry. Expected on the current draft: the cancel
    /// gets a fresh window, so the connection is still open after the original one.
    #[tokio::test(start_paused = true)]
    async fn controls_f6_flush_and_cancel_share_one_window() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        handed_off(&mut r, &owner).await;
        let handed = Instant::now();
        let call_bytes = r.adapter.taken().len();
        assert_eq!(r.state.abandon(&owner), crate::result::OUTCOME_UNKNOWN);
        tokio::time::sleep(WRITE_DEADLINE - Duration::from_secs(1)).await;
        assert_eq!(r.state.closed(), None, "inside the window");
        // The flush completes late in the window; the cancel is then written and never completes.
        r.adapter.hold_flush(false);
        put(&mut r, cancel_line(3)).await;
        // The original window ends at one fixed instant from the loss of authority, not later.
        tokio::time::sleep_until(handed + WRITE_DEADLINE - Duration::from_millis(200)).await;
        assert_eq!(r.state.closed(), None, "still inside the original window");
        assert_eq!(r.adapter.fresh(), 2, "the call and the one cancel attempt");
        tokio::time::sleep_until(handed + WRITE_DEADLINE + Duration::from_millis(200)).await;
        assert_eq!(r.state.closed(), Some(SynthClose::WriteStalled));
        // Wake polls of the one pending cancel are re-polls, not charged attempts or handed-off bytes: one first
        // attempt for the call and one for the cancel, no offset advance for the cancel, one charge and no retry.
        assert_eq!(
            r.adapter.fresh(),
            2,
            "one call attempt and one cancel attempt"
        );
        assert_eq!(
            r.adapter.taken().len(),
            call_bytes,
            "no cancel byte was taken"
        );
        assert_eq!(r.adapter.sent().len(), 1);
        assert_eq!(
            r.adapter.polls(),
            r.adapter.fresh() + r.adapter.repolls(),
            "every poll is a first attempt or a re-poll of a pending one"
        );
        assert_eq!(
            r.state.sent.cancelled.load(Ordering::Relaxed),
            1,
            "one charge"
        );
        let polls = r.adapter.polls();
        tokio::time::sleep(WRITE_DEADLINE).await;
        assert_eq!(
            r.adapter.polls(),
            polls,
            "nothing is polled after the close"
        );
        assert_eq!(owner.room(), REQUEST_MESSAGES - 2, "released once");
    }

    /// B2-F7. Closing the connection retires every reservation exactly once, whatever the write had reached:
    /// fully handed off with the flush pending, pending-only, or a prefix. The charge of the sent message stays.
    /// Expected on the current draft: the reservation stays held after the close.
    #[tokio::test(start_paused = true)]
    async fn controls_f7_close_releases_every_reservation_once() {
        for reach in ["full", "pending", "prefix"] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            issue(&r, &owner, &synthetic());
            match reach {
                "full" => {
                    r.adapter.hold_flush(true);
                    r.adapter.push(&[Act::Take(ALL)]);
                }
                "prefix" => r.adapter.push(&[Act::Take(5)]),
                _ => {}
            }
            put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
            settle().await;
            assert_eq!(
                owner.room(),
                REQUEST_MESSAGES - 2,
                "{reach}: charged and reserved"
            );
            r.state.close(SynthClose::Exited);
            settle().await;
            assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{reach}: released once");
            assert_eq!(r.state.owed_cancel(&owner), None, "{reach}");
            r.state.close(SynthClose::Exited);
            settle().await;
            assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{reach}: not twice");
            assert_eq!(owner.messages(), 1, "{reach}: the charge stays");
        }
    }

    /// B2-F7. After the connection closes, the original adapter is still observed through its pending flush, then
    /// released when the flush completes; if it never completes, the observation ends at the bounded window. The
    /// strong count of the adapter's shared state stands for ownership: the rig and the writer each hold one.
    /// Expected on the current draft: the writer drops the adapter at the close, so the first count is 1.
    #[tokio::test(start_paused = true)]
    async fn controls_f7_a_closed_binding_keeps_observing_the_pending_flush() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        handed_off(&mut r, &owner).await;
        r.state.close(SynthClose::Exited);
        settle().await;
        assert_eq!(
            Arc::strong_count(&r.adapter.0),
            2,
            "still observed after the close"
        );
        assert_eq!(r.adapter.flushes(), 0);
        r.adapter.hold_flush(false);
        settle().await;
        assert_eq!(
            r.adapter.flushes(),
            1,
            "the original flush completed under observation"
        );
        assert_eq!(Arc::strong_count(&r.adapter.0), 1, "released after it");

        // A flush that never completes is observed only for the bounded window.
        let mut r = rig();
        let owner = r.state.begin_request(far());
        handed_off(&mut r, &owner).await;
        r.state.close(SynthClose::Exited);
        tokio::time::sleep(WRITE_DEADLINE + Duration::from_secs(1)).await;
        assert_eq!(Arc::strong_count(&r.adapter.0), 1, "released at the bound");
        assert_eq!(r.adapter.polls(), 1, "no new write after the close");
    }
    /// B2-F2 at the writer, the stop the run's own control requests (`RequestReceive::stop` under the order gate, as
    /// `RunCtl::stop` does it): whatever the line had reached, nothing more of this scope is handed off and no later
    /// reply is accepted. Queued and pending-only lines are discarded with the connection kept; a prefix closes it;
    /// a fully handed-off call keeps its one owed cancel, which the guard then writes itself.
    #[tokio::test(start_paused = true)]
    async fn controls_f2_run_stop_retires_every_reach() {
        for reach in ["queued", "pending", "prefix", "full"] {
            let mut r = rig();
            let blocker = r.state.begin_request(far());
            if reach == "queued" {
                issue(&r, &blocker, &synthetic());
                put(&mut r, call_line(&blocker, json!(1), &synthetic())).await;
                settle().await;
            }
            let owner = r.state.begin_request(far());
            let receipt = issue(&r, &owner, &synthetic());
            match reach {
                "prefix" => r.adapter.push(&[Act::Take(5)]),
                "full" => {
                    r.adapter.hold_flush(true);
                    r.adapter.push(&[Act::Take(ALL)]);
                }
                _ => {}
            }
            let id = if reach == "queued" { 2 } else { 3 };
            put(&mut r, call_line(&owner, json!(id), &synthetic())).await;
            settle().await;
            {
                let _gate = r.state.order().lock().unwrap();
                owner.stop(EndCause::User);
            }
            r.state.revoke();
            if reach == "queued" {
                r.state.end_request(&blocker);
            }
            settle().await;
            let sent = &r.state.sent;
            match reach {
                "queued" => {
                    assert_eq!(
                        r.adapter.polls(),
                        1,
                        "only the blocker's line was ever polled"
                    );
                    assert_eq!(sent.withheld.load(Ordering::Relaxed), 1, "{reach}");
                    assert_eq!(receipt.state(), crate::result::NOT_DISPATCHED, "{reach}");
                    assert_eq!(owner.requests(), 0, "{reach}");
                    assert_eq!(r.state.closed(), None, "{reach}");
                }
                "pending" => {
                    assert_eq!(r.adapter.polls(), 1, "{reach}: no poll after the stop");
                    assert_eq!(r.state.closed(), None, "{reach}");
                    assert_eq!(r.state.owed_cancel(&owner), None, "{reach}");
                    assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{reach}");
                }
                "prefix" => {
                    assert_eq!(r.state.closed(), Some(SynthClose::WriteStalled), "{reach}");
                    assert_eq!(
                        r.adapter.taken().len(),
                        5,
                        "{reach}: nothing follows the prefix"
                    );
                    assert_eq!(r.adapter.polls(), 2, "{reach}");
                }
                _ => {
                    assert_eq!(r.adapter.sent().len(), 1, "{reach}");
                    // A reply after the stop is late and never rewrites the receipt.
                    r.synth_out.write_all(&reply_line(3)).await.unwrap();
                    settle().await;
                    assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{reach}");
                    assert_eq!(r.state.late.load(Ordering::Relaxed), 1, "{reach}");
                    r.adapter.hold_flush(false);
                    r.adapter.push(&[Act::Take(ALL)]);
                    settle().await;
                    let sent = r.adapter.sent();
                    assert_eq!(sent.len(), 2, "{reach}: the call and its one cancel");
                    assert_eq!(sent[1]["method"], "notifications/cancelled", "{reach}");
                    assert_eq!(r.state.closed(), None, "{reach}");
                }
            }
        }
    }

    /// B2-F4, deterministic order at the acceptance section. A reply accepted before the event keeps its receipt
    /// whatever the event (a tools change, or bytes past the receive cap) does to the request afterwards; a reply that
    /// arrives after the event is late and leaves its receipt unknown with the cancellation still owed. Both orders are
    /// established by the single inbound reader, not by SDK scheduling.
    /// The raw orders of a complete reply and an event (a tools change, or a 1 MiB notification past the receive cap)
    /// for one handed-off call, with their original exact inputs. Reply first: the receipt stays received, nothing is
    /// owed, nothing is late. Event first: the receipt stays unknown, the reply is late, and the one owed cancel is
    /// checked at a controlled boundary before it is committed (the private writer gate holds the cancel's delivery,
    /// before its binding and first poll), then once released as one committed attempt with its immutable bytes and
    /// target, and separately after the commit as a duplicate candidate. A precommit assertion cannot be required
    /// of an ungated writer: with the writer free, the autonomous drive may already have bound and written the one
    /// cancel by the time any observer looks, and the obligation then correctly reads as None.
    #[tokio::test(start_paused = true)]
    async fn controls_f4_acceptance_orders_against_an_event() {
        let event = |kind: &str| match kind {
            "list" => line(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})),
            _ => line(json!({"jsonrpc": "2.0", "method": "notifications/message",
                "params": {"pad": "p".repeat(MIB)}})),
        };
        for kind in ["list", "cap"] {
            for reply_first in [true, false] {
                let mut r = rig();
                let owner = r.state.begin_request(far());
                let receipt = issue(&r, &owner, &synthetic());
                r.adapter.push(&[Act::Take(ALL)]);
                put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
                settle().await;
                assert_eq!(r.adapter.sent().len(), 1, "{kind}: the call is out");
                let call_bytes = r.adapter.taken();
                if !reply_first {
                    r.state.hold.writer.send_replace(true);
                }
                let mut wire = Vec::new();
                if reply_first {
                    wire.extend(reply_line(3));
                    wire.extend(event(kind));
                } else {
                    wire.extend(event(kind));
                    wire.extend(reply_line(3));
                }
                r.synth_out.write_all(&wire).await.unwrap();
                settle().await;
                assert!(owner.tripped(), "{kind}");
                if reply_first {
                    assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED, "{kind}");
                    assert_eq!(r.state.owed_cancel(&owner), None, "{kind}");
                    assert_eq!(r.state.late.load(Ordering::Relaxed), 0, "{kind}");
                    assert_eq!(
                        r.state.abandon(&owner),
                        crate::result::RESPONSE_RECEIVED,
                        "{kind}"
                    );
                    continue;
                }
                // The controlled boundary: the cancel is owed and not yet bound; the reply is already classified.
                assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{kind}");
                assert_eq!(
                    r.state.late.load(Ordering::Relaxed),
                    1,
                    "{kind}: the reply was classified late before the cancel was committed"
                );
                assert_eq!(
                    r.state.owed_cancel(&owner),
                    Some(json!(3)),
                    "{kind}: the obligation is outstanding at the boundary"
                );
                assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0, "{kind}");
                assert_eq!(r.adapter.taken(), call_bytes, "{kind}: nothing written yet");
                assert_eq!(r.adapter.fresh(), 1, "{kind}: no poll of the cancel yet");
                // Release the writer: one committed attempt.
                r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
                r.state.hold.writer.send_replace(false);
                settle().await;
                let mut expected = call_bytes.clone();
                expected.extend_from_slice(
                    br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#,
                );
                expected.push(b'\n');
                assert_eq!(
                    r.adapter.taken(),
                    expected,
                    "{kind}: immutable bytes and target"
                );
                assert_eq!(r.adapter.fresh(), 2, "{kind}: one attempt");
                assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1, "{kind}");
                assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 0, "{kind}");
                assert_eq!(r.state.owed_cancel(&owner), None, "{kind}: consumed once");
                assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{kind}");
                assert_eq!(r.state.late.load(Ordering::Relaxed), 1, "{kind}");
                assert_eq!(owner.room(), REQUEST_MESSAGES - 2, "{kind}: released once");
                // After the commit, separately: an SDK copy of the same cancel is a duplicate.
                put(&mut r, cancel_line(3)).await;
                settle().await;
                assert_eq!(r.adapter.taken(), expected, "{kind}: no duplicate byte");
                assert_eq!(r.adapter.fresh(), 2, "{kind}: no duplicate attempt");
                assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1, "{kind}");
                assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 1, "{kind}");
                assert_eq!(owner.room(), REQUEST_MESSAGES - 2, "{kind}");
            }
        }
    }
    // ---------------------------------------------------------------------------------------------------------
    // B2 R1 controls. Test-only characterization of the findings of the first product re-review. Every test below
    // uses the production writer and guard state with the scripted adapter; none adds a wake, revoke or abandon that
    // the production path does not itself send. Expected on the unchanged draft is stated at each test.
    // ---------------------------------------------------------------------------------------------------------

    fn list_work() -> Work {
        Work::List { cursor: None }
    }

    /// One SDK line of a tools/list queued for the operation `op` of `scope`.
    fn list_line(scope: u64, op: u64, id: u64) -> Vec<u8> {
        line(json!({"jsonrpc": "2.0", "id": id, "method": "tools/list",
            "params": {"_meta": {SCOPE_KEY: scope, OP_KEY: op}}}))
    }

    fn is_cancel(v: &Value, id: u64) -> bool {
        v["method"] == "notifications/cancelled" && v["params"]["requestId"] == json!(id)
    }

    /// The events that end a live owner's call without the owner losing authority.
    #[derive(Clone, Copy, Debug)]
    enum Event {
        Deadline,
        List,
        Cap,
        ConsumerLoss,
    }

    /// Waits, bounded, until the guard has accepted an event for `owner` and returns the instant it recorded for it.
    async fn accepted(owner: &RequestReceive) -> Instant {
        for _ in 0..200 {
            if let Some(at) = owner.lost_at() {
                return at;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("the guard never accepted the event");
    }

    /// Waits, bounded, until the reader has admitted `n` items in all to the writer's queue.
    async fn admitted(r: &Rig, n: usize) {
        for _ in 0..200 {
            if r.state.hold.admitted.load(Ordering::SeqCst) >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!(
            "the reader never admitted item {n}: admitted={} closed={:?} flights={}",
            r.state.hold.admitted.load(Ordering::SeqCst),
            r.state.closed(),
            r.state.in_flight.lock().unwrap().len()
        );
    }

    /// Waits, bounded, until a delivery has begun since `since` (the writer is at its gate, before a first poll).
    async fn writer_entered_after(r: &Rig, since: usize) {
        for _ in 0..200 {
            if r.state.hold.writer_entered.load(Ordering::SeqCst) > since {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!(
            "no delivery began: entered={} since={since} closed={:?}",
            r.state.hold.writer_entered.load(Ordering::SeqCst),
            r.state.closed()
        );
    }

    /// Fires `event` for a live owner whose call (operation `op`) is fully handed off, and returns the instant
    /// it happened (for the deadline, the deadline itself).
    async fn fire(
        r: &mut Rig,
        owner: &Arc<RequestReceive>,
        event: Event,
        op: u64,
        deadline: Instant,
    ) -> Instant {
        match event {
            Event::Deadline => {
                tokio::time::sleep_until(deadline + Duration::from_millis(10)).await;
                deadline
            }
            // The instant returned is the guard's own record of the accepted event (not a pre-write approximation).
            Event::List => {
                let list =
                    line(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
                r.synth_out.write_all(&list).await.unwrap();
                accepted(owner).await
            }
            Event::Cap => {
                let pad = line(json!({"jsonrpc": "2.0", "method": "notifications/message",
                    "params": {"pad": "p".repeat(MIB)}}));
                r.synth_out.write_all(&pad).await.unwrap();
                accepted(owner).await
            }
            // What the dropped bound operation guard does (downstream.rs Token::drop): retire its operation.
            Event::ConsumerLoss => {
                let at = Instant::now();
                r.state.retire_op(owner, op);
                at
            }
        }
    }

    /// B2-R1-F1. A live policy scope whose tools/call is fully handed off and unanswered, with no SDK notification
    /// and the SDK pipe still open, meets an event that ends the call but not the owner's authority. The guard must
    /// write its one owed cancellation by itself, once, within the window that starts at the event. Two sub-cases:
    /// the adapter takes the cancel (also with the flush of the call held across the event), and the adapter never
    /// takes it, which must close the connection as a stalled write exactly one window after the event and
    /// release the reservation once. No test-side revoke or abandon follows the event.
    async fn live_owner_event_owes_one_cancel(event: Event) {
        for held in [false, true] {
            let mut r = rig();
            let start = Instant::now();
            let deadline = start + Duration::from_secs(3);
            let owner = r.state.begin_request(deadline);
            let receipt = issue(&r, &owner, &synthetic());
            let op = owner.pending_op().expect("the decision");
            r.adapter.hold_flush(held);
            r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
            put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
            settle().await;
            assert_eq!(
                r.adapter.sent().len(),
                1,
                "{event:?} held={held}: handed off"
            );
            assert!(owner.owner_live(), "{event:?} held={held}");
            fire(&mut r, &owner, event, op, deadline).await;
            settle().await;
            assert!(
                owner.owner_live(),
                "{event:?} held={held}: the owner keeps its authority"
            );
            if held {
                assert_eq!(
                    r.adapter.sent().len(),
                    1,
                    "{event:?}: the held flush is still ahead of any cancel"
                );
                tokio::time::sleep(Duration::from_secs(1)).await;
                r.adapter.hold_flush(false);
                settle().await;
            }
            let sent = r.adapter.sent();
            assert_eq!(
                sent.len(),
                2,
                "{event:?} held={held}: the call and the one owed cancel, with no SDK line"
            );
            assert!(is_cancel(&sent[1], 3), "{event:?} held={held}");
            assert_eq!(
                r.state.sent.cancelled.load(Ordering::Relaxed),
                1,
                "{event:?}"
            );
            assert_eq!(r.adapter.fresh(), 2, "{event:?} held={held}: no retry");
            assert_eq!(r.state.closed(), None, "{event:?} held={held}");
            assert_eq!(r.state.owed_cancel(&owner), None, "{event:?} held={held}");
            assert_eq!(owner.room(), REQUEST_MESSAGES - 2, "{event:?} held={held}");
            assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{event:?}");
        }

        // The adapter never takes the cancel: a classified terminal loss at the end of the original window.
        let mut r = rig();
        let deadline = Instant::now() + Duration::from_secs(3);
        let owner = r.state.begin_request(deadline);
        issue(&r, &owner, &synthetic());
        let op = owner.pending_op().expect("the decision");
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        let call_bytes = r.adapter.taken().len();
        let at = fire(&mut r, &owner, event, op, deadline).await;
        tokio::time::sleep_until(at + WRITE_DEADLINE - Duration::from_millis(200)).await;
        assert_eq!(r.state.closed(), None, "{event:?}: inside the window");
        assert_eq!(r.adapter.fresh(), 2, "{event:?}: one attempt at the cancel");
        tokio::time::sleep_until(at + WRITE_DEADLINE + Duration::from_millis(200)).await;
        assert_eq!(
            r.state.closed(),
            Some(SynthClose::WriteStalled),
            "{event:?}: closed one window after the event"
        );
        assert_eq!(
            r.adapter.taken().len(),
            call_bytes,
            "{event:?}: nothing taken"
        );
        assert_eq!(r.adapter.fresh(), 2, "{event:?}: no retry");
        assert_eq!(r.state.owed_cancel(&owner), None, "{event:?}");
        assert_eq!(
            owner.room(),
            REQUEST_MESSAGES - 2,
            "{event:?}: released once"
        );
    }

    /// B2-R1-F1, deadline expiry alone. Expected on the unchanged draft: no cancel is ever written (the second
    /// assertion of the first sub-case).
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f1_deadline_expiry_drives_one_owned_cancel() {
        live_owner_event_owes_one_cancel(Event::Deadline).await;
    }

    /// B2-R1-F1, an ordered tools/list_changed. Expected on the unchanged draft: no cancel is written.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f1_list_change_drives_one_owned_cancel() {
        live_owner_event_owes_one_cancel(Event::List).await;
    }

    /// B2-R1-F1, the receive cap tripped by one more small-ish line. Expected on the unchanged draft: no cancel.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f1_receive_cap_drives_one_owned_cancel() {
        live_owner_event_owes_one_cancel(Event::Cap).await;
    }

    /// B2-R1-F1, exact consumer loss after the bind (the drop of the operation's guard retires its operation).
    /// Expected on the unchanged draft: no cancel, because nothing observes the loss of a bound operation.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f1_consumer_loss_drives_one_owned_cancel() {
        live_owner_event_owes_one_cancel(Event::ConsumerLoss).await;
    }

    /// B2-R1-F1, positive. A reply accepted before the event owes no cancellation, whatever the event is. Expected
    /// on the unchanged draft: passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f1_an_accepted_reply_owes_no_cancel() {
        for event in [
            Event::Deadline,
            Event::List,
            Event::Cap,
            Event::ConsumerLoss,
        ] {
            let mut r = rig();
            let deadline = Instant::now() + Duration::from_secs(3);
            let owner = r.state.begin_request(deadline);
            let receipt = issue(&r, &owner, &synthetic());
            let op = owner.pending_op().expect("the decision");
            r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
            put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
            settle().await;
            r.synth_out.write_all(&reply_line(3)).await.unwrap();
            settle().await;
            assert_eq!(
                receipt.state(),
                crate::result::RESPONSE_RECEIVED,
                "{event:?}"
            );
            fire(&mut r, &owner, event, op, deadline).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(r.adapter.sent().len(), 1, "{event:?}: no cancel");
            assert_eq!(
                r.state.sent.cancelled.load(Ordering::Relaxed),
                0,
                "{event:?}"
            );
            assert_eq!(r.adapter.fresh(), 1, "{event:?}");
            assert_eq!(r.state.owed_cancel(&owner), None, "{event:?}");
            assert_eq!(r.state.closed(), None, "{event:?}");
        }
    }

    /// B2-R1-F2. The call of A is fully handed off with its flush held; A is abandoned, so its cancel is owed. A
    /// ready tools/call of another live scope B is already queued from the SDK when the flush is released. The owed
    /// cancel is written first, then B's call. Expected on the unchanged draft: B's call is written first, so the
    /// second written line is not the cancel.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f2_ready_work_cannot_overtake_an_owed_cancel() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        handed_off(&mut r, &a).await;
        let b = r.state.begin_request(far());
        issue(&r, &b, &synthetic());
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        put(&mut r, call_line(&b, json!(4), &synthetic())).await;
        // B's ready line is admitted to the writer's queue (the reader's own signal), not merely given time.
        admitted(&r, 2).await;
        assert_eq!(r.adapter.sent().len(), 1, "still behind the held flush");
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        r.adapter.hold_flush(false);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 3, "the call, the owed cancel and B's call");
        assert!(
            is_cancel(&sent[1], 3),
            "the owed cancel comes before later work"
        );
        assert_eq!(sent[2]["id"], json!(4));
        assert_eq!(r.adapter.fresh(), 3, "no retry and no further send");
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 0);
        assert_eq!(r.state.closed(), None);
    }

    /// B2-R1-F2. The same owed cancel, with the SDK's input ending (queued EOF) before the flush is released: the
    /// deliverable cancel is written before the writer closes as Shutdown. Expected on the unchanged draft: the
    /// writer closes first, so only the call was written.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f2_queued_sdk_eof_does_not_discard_an_owed_cancel() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        handed_off(&mut r, &a).await;
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        r.rmcp_out.shutdown().await.unwrap();
        // The end of the SDK's input is admitted to the writer's queue (the call line was the first item).
        admitted(&r, 2).await;
        assert_eq!(r.state.closed(), None, "the EOF is queued behind the flush");
        r.adapter.push(&[Act::Take(ALL)]);
        r.adapter.hold_flush(false);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 2, "the cancel is written before the close");
        assert!(is_cancel(&sent[1], 3));
        assert_eq!(r.adapter.fresh(), 2, "no retry and no further send");
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.state.closed(), Some(SynthClose::Shutdown));
    }

    /// B2-R1-F2 with R1C-F1, contention. The cancel of A is owed while B's line occupies the writer (pending, nothing
    /// handed off). The cancel keeps its original absolute window even though B is a different pending operation:
    /// the connection closes as a stalled write exactly one window after A lost authority, B is never written and
    /// nothing is polled after the close. Replaces the earlier scenario, which wrongly let B finish after the window.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f2_an_expired_cancel_closes_at_its_original_window_under_contention() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1, "A's call is fully handed off");
        let b = r.state.begin_request(far());
        issue(&r, &b, &synthetic());
        put(&mut r, call_line(&b, json!(4), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.fresh(), 2, "A's call and B's first attempt");
        let taken = r.adapter.taken();
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        let lost = a.lost_at().expect("the guard's own record of the loss");
        tokio::time::sleep_until(lost + WRITE_DEADLINE - Duration::from_millis(200)).await;
        assert_eq!(r.state.closed(), None, "inside A's window");
        tokio::time::sleep_until(lost + WRITE_DEADLINE + Duration::from_millis(200)).await;
        assert_eq!(
            r.state.closed(),
            Some(SynthClose::WriteStalled),
            "closed one window after A's loss, while B is still pending"
        );
        // The adapter now takes everything; nothing more is polled or written.
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        settle().await;
        assert_eq!(r.adapter.taken(), taken, "neither B nor a late cancel");
        assert_eq!(r.adapter.fresh(), 2, "no poll after the close");
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
        assert_eq!(r.state.owed_cancel(&a), None);
    }

    /// B2-R1-F2 with R1C-F1, focused. A cancel whose original window ended before its first poll gets zero polls even
    /// with an adapter that would take every byte at once, and its reservation is released exactly once. The
    /// writer is held (the private writer gate) at the start of the cancel's delivery while the window runs out.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f2_an_expired_cancel_gets_no_first_poll() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1, "A's call is fully handed off");
        assert_eq!(a.room(), REQUEST_MESSAGES - 2);
        r.state.hold.writer.send_replace(true);
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        let lost = a.lost_at().expect("the guard's own record of the loss");
        settle().await;
        tokio::time::sleep_until(lost + WRITE_DEADLINE + Duration::from_secs(1)).await;
        assert_eq!(r.state.closed(), None, "the held writer has not looked yet");
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        r.state.hold.writer.send_replace(false);
        settle().await;
        assert_eq!(r.adapter.fresh(), 1, "the expired cancel was never polled");
        assert_eq!(r.adapter.polls(), 1);
        assert_eq!(r.adapter.sent().len(), 1, "no late cancel byte");
        assert_eq!(r.state.closed(), Some(SynthClose::WriteStalled));
        assert_eq!(
            r.state.sent.cancelled.load(Ordering::Relaxed),
            0,
            "no cancel was charged as sent"
        );
        assert_eq!(
            a.room(),
            REQUEST_MESSAGES - 1,
            "the reservation was released once; the call's charge stays"
        );
        assert_eq!(r.state.owed_cancel(&a), None);
    }

    /// B2-R1-F2, positives. A cancel inside its window is written once and the SDK's own candidate for it is
    /// suppressed; a normally completed reply suppresses an obsolete candidate before any poll. Expected on the
    /// unchanged draft: passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f2_a_cancel_inside_its_window_is_written_once() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        handed_off(&mut r, &a).await;
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        put(&mut r, cancel_line(3)).await;
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        r.adapter.hold_flush(false);
        settle().await;
        put(&mut r, cancel_line(3)).await;
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 2, "the call and one cancel");
        assert!(is_cancel(&sent[1], 3));
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.adapter.fresh(), 2, "the duplicate was never polled");
        assert_eq!(r.state.closed(), None);

        let mut r = rig();
        let a = r.state.begin_request(far());
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        issue(&r, &a, &synthetic());
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        r.synth_out.write_all(&reply_line(3)).await.unwrap();
        settle().await;
        put(&mut r, cancel_line(3)).await;
        settle().await;
        assert_eq!(
            r.adapter.sent().len(),
            1,
            "an obsolete candidate is withheld"
        );
        assert_eq!(r.adapter.fresh(), 1);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
    }

    /// How the flush of a stopped prefix settles.
    #[derive(Clone, Copy, Debug)]
    enum Flush {
        Completes,
        Fails,
        NeverSettles,
    }

    /// B2-R1-F3. A positive prefix of a call is handed to the adapter and the next write is pending. When the
    /// writer then stops (`stop`), it submits no more work and no cancel, but keeps observing the original adapter's
    /// flush alone, bounded: the adapter stays owned until the flush completes or fails or the bound ends. Expected
    /// on the unchanged draft: the writer drops the adapter at the stop, so it is no longer owned and its flush is
    /// never polled.
    async fn prefix_observation(stop: &str) {
        for flush in [Flush::Completes, Flush::Fails, Flush::NeverSettles] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            issue(&r, &owner, &synthetic());
            r.adapter.hold_flush(true);
            r.adapter.push(&[Act::Take(5)]);
            put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
            settle().await;
            assert_eq!(
                r.adapter.taken().len(),
                5,
                "{stop} {flush:?}: a positive prefix"
            );
            assert_eq!(r.adapter.flush_polls(), 0, "{stop} {flush:?}");
            let (polls, taken) = (r.adapter.polls(), r.adapter.taken());
            match stop {
                "close" => r.state.close(SynthClose::Exited),
                _ => {
                    assert_eq!(r.state.abandon(&owner), crate::result::OUTCOME_UNKNOWN);
                }
            }
            let stopped = Instant::now();
            settle().await;
            assert_eq!(
                Arc::strong_count(&r.adapter.0),
                2,
                "{stop} {flush:?}: the original adapter is still observed"
            );
            assert!(
                r.adapter.flush_polls() >= 1,
                "{stop} {flush:?}: its flush is polled"
            );
            assert_eq!(
                r.adapter.polls(),
                polls,
                "{stop} {flush:?}: no more write polls"
            );
            assert_eq!(r.adapter.taken(), taken, "{stop} {flush:?}: no more bytes");
            match flush {
                Flush::Completes => {
                    r.adapter.hold_flush(false);
                    settle().await;
                    assert_eq!(r.adapter.flushes(), 1, "{stop}: completion observed");
                }
                Flush::Fails => {
                    let before = r.adapter.flush_polls();
                    r.adapter.fail_flush();
                    settle().await;
                    assert_eq!(r.adapter.flushes(), 0, "{stop}: no completion");
                    assert!(
                        r.adapter.flush_polls() > before,
                        "{stop}: the ready error was itself polled, not merely a dropped observer"
                    );
                }
                Flush::NeverSettles => {
                    tokio::time::sleep_until(stopped + WRITE_DEADLINE - Duration::from_millis(500))
                        .await;
                    assert_eq!(
                        Arc::strong_count(&r.adapter.0),
                        2,
                        "{stop}: observed inside the bound"
                    );
                    tokio::time::sleep_until(stopped + WRITE_DEADLINE + Duration::from_secs(1))
                        .await;
                }
            }
            assert_eq!(
                Arc::strong_count(&r.adapter.0),
                1,
                "{stop} {flush:?}: released when observation ended"
            );
            assert_eq!(
                r.adapter.polls(),
                polls,
                "{stop} {flush:?}: still no write poll"
            );
            assert_eq!(r.adapter.taken(), taken, "{stop} {flush:?}");
        }
    }

    /// B2-R1-F3, an external close after a positive prefix.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f3_prefix_then_pending_keeps_observing_after_an_external_close() {
        prefix_observation("close").await;
    }

    /// B2-R1-F3, the loss of the original owner after a positive prefix.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f3_prefix_then_pending_keeps_observing_after_owner_loss() {
        prefix_observation("owner").await;
    }

    /// B2-R1-F4. The consumer of a handed-off, unanswered list request is lost (its operation guard is dropped), with
    /// no SDK cancel and no reply. That request's flight is retired on that operation's own terminal path; new work
    /// of another scope is then served on the same connection, the old request's late reply is rejected as unknown
    /// and transfers no receipt, and no cancellation is ever written for a metadata request.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f4_a_retired_list_flight_rejects_its_late_reply_before_the_close() {
        let mut r = rig();
        let s = r.state.begin_request(far());
        let (_, op) = r
            .state
            .issue(&s, list_work(), r.state.generation())
            .expect("a decision");
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, list_line(s.serial(), op, 20)).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1, "the list request is handed off");
        assert_eq!(r.state.in_flight.lock().unwrap().len(), 1);
        r.state.retire_op(&s, op);
        assert_eq!(
            r.state.in_flight.lock().unwrap().len(),
            0,
            "retired on its operation's terminal path"
        );
        let b = r.state.begin_request(far());
        let receipt = issue(&r, &b, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&b, json!(21), &synthetic())).await;
        settle().await;
        assert_eq!(
            r.adapter.sent().len(),
            2,
            "new work follows on the connection"
        );
        r.synth_out.write_all(&reply_line(20)).await.unwrap();
        settle().await;
        assert_eq!(
            r.state.late.load(Ordering::Relaxed),
            1,
            "the old id is late"
        );
        assert!(b.reply().is_none(), "no receipt transferred");
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(b.bytes.load(Ordering::Relaxed), 0, "no cost transferred");
        r.synth_out.write_all(&reply_line(21)).await.unwrap();
        settle().await;
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
        assert_eq!(r.state.closed(), None);
    }

    /// B2-R1-F4. Several list-only requests on one usable connection receive no reply and no successful SDK
    /// cancellation, and end. Their flights and owners must not be retained for the connection's lifetime: the
    /// guard keeps only the flight of a different, live tools/call (a reserved cancellation is not a list flight),
    /// the ended owners are released, a later request is served, and the old late replies transfer no receipt,
    /// cost or authority to it. Expected on the unchanged draft: one flight and one owner per ended list request
    /// remain.
    #[tokio::test(start_paused = true)]
    async fn controls_r1_f4_ended_metadata_scopes_do_not_retain_flights() {
        let mut r = rig();
        // A live call whose flight is a real reserved cancellation obligation and must stay.
        let keeper = r.state.begin_request(far());
        issue(&r, &keeper, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&keeper, json!(1), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1);
        let mut weak = Vec::new();
        for i in 0..6u64 {
            let scope = r.state.begin_request(far());
            let (_, op) = r
                .state
                .issue(&scope, list_work(), r.state.generation())
                .expect("a decision");
            r.adapter.push(&[Act::Take(ALL)]);
            put(&mut r, list_line(scope.serial(), op, 2 + i)).await;
            settle().await;
            weak.push(Arc::downgrade(&scope));
            r.state.end_request(&scope);
        }
        settle().await;
        assert_eq!(r.adapter.sent().len(), 7, "every list request was sent");
        // Only the live call's reserved flight remains, and no ended owner is kept alive by one.
        assert_eq!(
            r.state.in_flight.lock().unwrap().len(),
            1,
            "only the reserved tool flight"
        );
        assert!(
            weak.iter().all(|w| w.upgrade().is_none()),
            "no ended list owner is retained"
        );
        assert_eq!(r.state.owed_cancel(&keeper), Some(json!(1)));

        // A later allowed request is served; the old late replies transfer nothing to it.
        let scope = r.state.begin_request(far());
        let (receipt, op) = r
            .state
            .issue(&scope, list_work(), r.state.generation())
            .expect("a decision");
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, list_line(scope.serial(), op, 8)).await;
        settle().await;
        let mut late = Vec::new();
        for id in 2..8 {
            late.extend(reply_line(id));
        }
        r.synth_out.write_all(&late).await.unwrap();
        settle().await;
        assert_eq!(r.state.late.load(Ordering::Relaxed), 6, "six late replies");
        assert!(scope.reply().is_none(), "no receipt transferred");
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(
            scope.bytes.load(Ordering::Relaxed),
            0,
            "no cost transferred"
        );
        assert_eq!(scope.room(), REQUEST_MESSAGES - 1);
        r.synth_out.write_all(&reply_line(8)).await.unwrap();
        settle().await;
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        assert!(scope.reply().is_some());
        assert_eq!(r.state.in_flight.lock().unwrap().len(), 1);

        // The terminal close then releases the reserved call once and leaves nothing.
        r.state.close(SynthClose::Exited);
        settle().await;
        assert!(r.state.in_flight.lock().unwrap().is_empty());
        assert_eq!(keeper.room(), REQUEST_MESSAGES - 1);
    }

    // ---------------------------------------------------------------------------------------------------------
    // B2 R2 controls. Test-only characterization of the second product re-review. Nothing below changes production
    // behavior; the only additions to production source are passive cfg(test) observations and schedule gates
    // (TestHold: `forward_entered`, `scan`, `scan_entered`). Expected outcomes on the product-fix-2 bytes are stated
    // at each test; a stated failure is the defect a control exists to show, not a waived assertion.
    // ---------------------------------------------------------------------------------------------------------

    /// A decision of `kind` ("call" or "list") for `owner` and the SDK line queued for it with wire id `id`.
    fn op_line(
        r: &Rig,
        owner: &Arc<RequestReceive>,
        kind: &str,
        id: u64,
    ) -> (Arc<Receipt>, u64, Vec<u8>) {
        if kind == "call" {
            let receipt = issue(r, owner, &synthetic());
            let op = owner.pending_op().expect("a decision");
            (receipt, op, call_line(owner, json!(id), &synthetic()))
        } else {
            let (receipt, op) = r
                .state
                .issue(owner, list_work(), r.state.generation())
                .expect("a decision");
            (receipt, op, list_line(owner.serial(), op, id))
        }
    }

    /// Waits, bounded, until the guard has classified `n` replies as late.
    async fn late_at_least(r: &Rig, n: u64) {
        for _ in 0..200 {
            if r.state.late.load(Ordering::Relaxed) >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!(
            "late reply {n} was not classified in the bound: late={} closed={:?} flights={} admitted={}",
            r.state.late.load(Ordering::Relaxed),
            r.state.closed(),
            r.state.in_flight.lock().unwrap().len(),
            r.state.hold.admitted.load(Ordering::SeqCst)
        );
    }

    /// B2-R2-F1, zero handoff. The consumer of one operation (the bound operation guard, `retire_op`) is lost while
    /// its scope stays live and untripped, and its line holds the writer in a pending write that handed nothing off.
    /// This is neither a Host or task cancellation nor an end of the scope. Required: no further handoff of that line
    /// even once the adapter can take bytes, the charge kept and any reservation released once, the scope and the
    /// connection healthy, and fresh work of the same scope served. Both tools/call and tools/list. Expected on the
    /// product-fix-2 bytes: the writer keeps the line (its scope is live), so the lost operation's bytes are taken
    /// once the adapter is writable.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f1_a_lost_operation_with_a_pending_zero_line_hands_off_nothing() {
        for kind in ["call", "list"] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            let (receipt, op, bytes) = op_line(&r, &owner, kind, 3);
            put(&mut r, bytes).await;
            settle().await;
            assert_eq!(r.adapter.fresh(), 1, "{kind}: one first attempt, pending");
            assert!(r.adapter.taken().is_empty(), "{kind}");
            assert!(owner.owner_live() && !owner.tripped(), "{kind}");
            r.state.retire_op(&owner, op);
            settle().await;
            // The adapter becomes writable only after the loss.
            r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
            settle().await;
            assert!(
                r.adapter.taken().is_empty(),
                "{kind}: no byte of a lost operation"
            );
            assert_eq!(r.adapter.fresh(), 1, "{kind}: no further attempt");
            assert!(owner.owner_live() && !owner.tripped(), "{kind}: still live");
            assert_eq!(owner.messages(), 1, "{kind}: the charge stays");
            assert_eq!(
                owner.room(),
                REQUEST_MESSAGES - 1,
                "{kind}: any reservation released once"
            );
            assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{kind}");
            assert_eq!(r.state.closed(), None, "{kind}");
            assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0, "{kind}");
            // Healthy: a fresh decision of the same scope is served.
            let (_, _, again) = op_line(&r, &owner, kind, 4);
            put(&mut r, again).await;
            settle().await;
            let sent = r.adapter.sent();
            assert_eq!(sent.len(), 1, "{kind}: only the fresh work");
            assert_eq!(sent[0]["id"], json!(4), "{kind}");
        }
    }

    /// B2-R2-F1, positive prefix. The same loss after a positive prefix with the next write pending: the binding
    /// closes as a stalled write, nothing further of that line (or any cancel) is submitted, and the original adapter's
    /// flush is still observed alone until it completes, fails or its bound ends, then released. Both operations.
    /// Expected on the product-fix-2 bytes: the writer keeps writing the lost line, so the connection stays open and the
    /// remainder is taken once the adapter is writable.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f1_a_lost_operation_after_a_prefix_closes_and_observes_the_prefix() {
        for kind in ["call", "list"] {
            for flush in [Flush::Completes, Flush::Fails, Flush::NeverSettles] {
                let mut r = rig();
                let owner = r.state.begin_request(far());
                let (_, op, bytes) = op_line(&r, &owner, kind, 3);
                r.adapter.hold_flush(true);
                r.adapter.push(&[Act::Take(5)]);
                put(&mut r, bytes).await;
                settle().await;
                assert_eq!(r.adapter.taken().len(), 5, "{kind} {flush:?}");
                assert_eq!(r.adapter.flush_polls(), 0, "{kind} {flush:?}");
                let (polls, taken) = (r.adapter.polls(), r.adapter.taken());
                assert!(owner.owner_live(), "{kind} {flush:?}");
                r.state.retire_op(&owner, op);
                let stopped = Instant::now();
                settle().await;
                assert_eq!(
                    r.state.closed(),
                    Some(SynthClose::WriteStalled),
                    "{kind} {flush:?}: the binding closes"
                );
                r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
                settle().await;
                assert_eq!(r.adapter.polls(), polls, "{kind} {flush:?}: no write poll");
                assert_eq!(
                    r.adapter.taken(),
                    taken,
                    "{kind} {flush:?}: no further byte"
                );
                assert_eq!(
                    Arc::strong_count(&r.adapter.0),
                    2,
                    "{kind} {flush:?}: the original adapter is still observed"
                );
                assert!(r.adapter.flush_polls() >= 1, "{kind} {flush:?}");
                match flush {
                    Flush::Completes => {
                        r.adapter.hold_flush(false);
                        settle().await;
                        assert_eq!(r.adapter.flushes(), 1, "{kind}: completion observed");
                    }
                    Flush::Fails => {
                        let before = r.adapter.flush_polls();
                        r.adapter.fail_flush();
                        settle().await;
                        assert!(r.adapter.flush_polls() > before, "{kind}: error polled");
                    }
                    Flush::NeverSettles => {
                        tokio::time::sleep_until(
                            stopped + WRITE_DEADLINE - Duration::from_millis(500),
                        )
                        .await;
                        assert_eq!(Arc::strong_count(&r.adapter.0), 2, "{kind}: inside bound");
                        tokio::time::sleep_until(stopped + WRITE_DEADLINE + Duration::from_secs(1))
                            .await;
                    }
                }
                assert_eq!(
                    Arc::strong_count(&r.adapter.0),
                    1,
                    "{kind} {flush:?}: released when observation ended"
                );
                assert_eq!(r.adapter.polls(), polls, "{kind} {flush:?}");
                assert_eq!(r.adapter.taken(), taken, "{kind} {flush:?}");
                assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{kind} {flush:?}: once");
                assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
            }
        }
    }

    /// B2-R2-F1, fully handed off with its flush held, consumer lost first. The matching raw reply arrives after the
    /// loss and before the flush is released. The guard must classify it late (observed by its own late counter,
    /// before the release), leave the receipt unknown, keep the one owed cancel and write exactly it after the
    /// flush. A metadata operation has no cancel: its late reply is just rejected. Expected on the product-fix-2 bytes
    /// for the call: the reply is accepted (the scope is live), the receipt becomes received and the obligation is
    /// erased, so no late count and no cancel.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f1_a_reply_after_operation_loss_is_late_and_the_cancel_stays() {
        for kind in ["call", "list"] {
            let mut r = rig();
            let owner = r.state.begin_request(far());
            let (receipt, op, bytes) = op_line(&r, &owner, kind, 3);
            r.adapter.hold_flush(true);
            r.adapter
                .push(&[Act::Take(ALL), Act::Take(ALL), Act::Take(ALL)]);
            put(&mut r, bytes).await;
            settle().await;
            assert_eq!(r.adapter.sent().len(), 1, "{kind}: handed off, flush held");
            r.state.retire_op(&owner, op);
            r.synth_out.write_all(&reply_line(3)).await.unwrap();
            late_at_least(&r, 1).await;
            // Before the flush is released.
            assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{kind}");
            assert!(owner.reply().is_none(), "{kind}");
            assert_eq!(
                r.adapter.sent().len(),
                1,
                "{kind}: nothing yet behind the flush"
            );
            if kind == "call" {
                assert_eq!(r.state.owed_cancel(&owner), Some(json!(3)));
                assert_eq!(owner.room(), REQUEST_MESSAGES - 2, "reservation still held");
            } else {
                assert_eq!(r.state.in_flight.lock().unwrap().len(), 0);
            }
            r.adapter.hold_flush(false);
            settle().await;
            let sent = r.adapter.sent();
            if kind == "call" {
                assert_eq!(sent.len(), 2, "the call and exactly one cancel");
                assert!(is_cancel(&sent[1], 3));
                assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
                assert_eq!(
                    owner.room(),
                    REQUEST_MESSAGES - 2,
                    "released once, cancel charged"
                );
                assert_eq!(r.state.owed_cancel(&owner), None);
            } else {
                assert_eq!(sent.len(), 1, "a metadata request is never cancelled");
                assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
                assert_eq!(owner.room(), REQUEST_MESSAGES - 1);
            }
            assert_eq!(r.state.late.load(Ordering::Relaxed), 1, "{kind}");
            assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{kind}");
            assert_eq!(r.state.closed(), None, "{kind}");
            // Later authorized work of the same scope is served before any closure.
            let (_, _, again) = op_line(&r, &owner, kind, 4);
            put(&mut r, again).await;
            settle().await;
            let sent = r.adapter.sent();
            assert_eq!(sent.last().unwrap()["id"], json!(4), "{kind}");
        }
    }

    /// B2-R2-F1, reverse order. The reply is accepted by the guard before the consumer is lost (flush held): the
    /// receipt stays received, no cancel is owed or written, and the later loss changes nothing. Expected on the
    /// product-fix-2 bytes: passes.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f1_a_reply_accepted_before_operation_loss_stays_received() {
        let mut r = rig();
        let owner = r.state.begin_request(far());
        let (receipt, op, bytes) = op_line(&r, &owner, "call", 3);
        r.adapter.hold_flush(true);
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        put(&mut r, bytes).await;
        settle().await;
        r.synth_out.write_all(&reply_line(3)).await.unwrap();
        for _ in 0..200 {
            if receipt.state() == crate::result::RESPONSE_RECEIVED {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        r.state.retire_op(&owner, op);
        r.adapter.hold_flush(false);
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1, "no cancel");
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
        assert_eq!(r.state.late.load(Ordering::Relaxed), 0);
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED);
        assert_eq!(r.state.owed_cancel(&owner), None);
        assert_eq!(r.state.closed(), None);
    }

    /// B2-R2-F1, correlation. Within one scope operation A (id 2) is lost while operation B (id 3) of the same scope
    /// stays live; a prior scope's call (id 1) was ended earlier. Replies to id 1 and id 2 are late and give B
    /// nothing, the reply to id 3 is B's own receipt only, the lost operation owes exactly its one cancel, and a
    /// later same-scope operation (id 4) is served before any closure. Exact accounting is asserted for both scopes.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_f1_a_lost_operation_does_not_touch_a_sibling_or_a_prior_owner() {
        let mut r = rig();
        r.adapter.push(&[Act::Take(ALL); 8]);
        let old = r.state.begin_request(far());
        let (old_receipt, _, bytes) = op_line(&r, &old, "call", 1);
        put(&mut r, bytes).await;
        settle().await;
        r.state.end_request(&old);
        settle().await;
        let owner = r.state.begin_request(far());
        let (receipt_a, op_a, bytes) = op_line(&r, &owner, "call", 2);
        put(&mut r, bytes).await;
        settle().await;
        let (receipt_b, _, bytes) = op_line(&r, &owner, "call", 3);
        put(&mut r, bytes).await;
        settle().await;
        assert_eq!(
            r.adapter.sent().len(),
            4,
            "call 1, cancel 1, call 2, call 3"
        );
        r.state.retire_op(&owner, op_a);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(
            sent.len(),
            5,
            "exactly one more line: the lost operation's cancel"
        );
        assert!(is_cancel(&sent[4], 2));
        let mut late = Vec::new();
        late.extend(reply_line(1));
        late.extend(reply_line(2));
        r.synth_out.write_all(&late).await.unwrap();
        late_at_least(&r, 2).await;
        assert!(
            owner.reply().is_none(),
            "no late reply is this scope's receipt"
        );
        assert_eq!(receipt_a.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(receipt_b.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(old_receipt.state(), crate::result::OUTCOME_UNKNOWN);
        r.synth_out.write_all(&reply_line(3)).await.unwrap();
        for _ in 0..200 {
            if receipt_b.state() == crate::result::RESPONSE_RECEIVED {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            receipt_b.state(),
            crate::result::RESPONSE_RECEIVED,
            "B's own reply"
        );
        assert_eq!(
            receipt_a.state(),
            crate::result::OUTCOME_UNKNOWN,
            "A stays unknown"
        );
        assert_eq!(r.state.late.load(Ordering::Relaxed), 2);
        let (_, _, bytes) = op_line(&r, &owner, "call", 4);
        put(&mut r, bytes).await;
        settle().await;
        assert_eq!(r.adapter.sent().last().unwrap()["id"], json!(4));
        assert_eq!(r.state.closed(), None);
        assert_eq!(
            r.state.sent.cancelled.load(Ordering::Relaxed),
            2,
            "one cancel per lost call: the prior scope's and A's"
        );
        // Messages: calls 2, 3, 4 and A's cancel; reservation of id 4 only.
        assert_eq!(owner.messages(), 4);
        assert_eq!(owner.room(), REQUEST_MESSAGES - 5);
        assert_eq!(old.room(), REQUEST_MESSAGES - 2, "call 1 and its cancel");
    }

    /// B2-R2 clock control, the idle boundary. A fully handed-off live operation is left with no SDK activity.
    /// The writer is parked, by a passive private gate with an entered acknowledgement, between its scan for an owed
    /// cancellation (none yet) and the wait for work; real paused time then crosses the operation's deadline
    /// while it is parked, and the gate is released. The gate only makes that boundary reproducible: the real clock
    /// can cross a deadline at the same point during ordinary synchronous instructions, lock acquisition or
    /// scheduling on a current-thread runtime, with no gate. The one wake given before the gate (a precondition that
    /// makes the writer revisit its scan, before the deadline) is the only one; no revoke, notify or other wake is
    /// given after time has crossed. The one owed cancel must be written (the deadline wake must not depend on
    /// another task). Expected on the product-fix-2 bytes: no cancel, because the horizon was computed after the
    /// deadline and a past deadline was filtered out, leaving the writer waiting for SDK activity that never comes.
    /// With the horizon taken from the scan's own instant, the timer is already due on release and fires at once.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_clock_a_deadline_between_the_scan_and_the_idle_wait_still_drives_the_cancel()
     {
        let mut r = rig();
        let deadline = Instant::now() + Duration::from_secs(3);
        let owner = r.state.begin_request(deadline);
        issue(&r, &owner, &synthetic());
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        put(&mut r, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(r.adapter.sent().len(), 1);
        let entered = r.state.hold.scan_entered.load(Ordering::SeqCst);
        // Park the writer at the gate: the gate and one wake before it, then no wake of any kind.
        r.state.hold.scan.send_replace(true);
        r.state.revoke();
        for _ in 0..200 {
            if r.state.hold.scan_entered.load(Ordering::SeqCst) > entered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            r.state.hold.scan_entered.load(Ordering::SeqCst) > entered,
            "the writer reached the gate"
        );
        assert!(Instant::now() < deadline, "the scan found nothing owed");
        tokio::time::sleep_until(deadline + Duration::from_millis(10)).await;
        assert_eq!(r.adapter.sent().len(), 1, "parked: nothing written");
        r.state.hold.scan.send_replace(false);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 2, "the call and the one cancel");
        assert!(is_cancel(&sent[1], 3));
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.adapter.fresh(), 2);
        assert_eq!(r.state.closed(), None);
    }

    /// B2-R2 clock control, a distinct operation's own blocking adapter. A's deadline passes while B's line is a
    /// pending zero-handoff write; no wake is given. A's cancel never gains precedence behind B's pending line (it
    /// is not polled), and B's line, not handed over five seconds after its first poll, closes the connection
    /// (long-parallel-runs S3), which is before A's own window ends.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_clock_a_pending_distinct_line_stalls_the_link_before_the_original_window_ends()
     {
        let mut r = rig();
        let deadline = Instant::now() + Duration::from_secs(3);
        let a = r.state.begin_request(deadline);
        issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        let taken = r.adapter.taken();
        let b = r.state.begin_request(far());
        issue(&r, &b, &synthetic());
        let first_poll = Instant::now();
        put(&mut r, call_line(&b, json!(4), &synthetic())).await;
        settle().await;
        assert_eq!(
            r.adapter.fresh(),
            2,
            "A's call and B's pending first attempt"
        );
        tokio::time::sleep_until(deadline + Duration::from_millis(100)).await;
        assert_eq!(r.adapter.taken(), taken);
        assert_eq!(r.adapter.fresh(), 2, "no cancel behind B's pending line");
        assert_eq!(r.state.closed(), None);
        tokio::time::sleep_until(first_poll + WRITE_DEADLINE - Duration::from_millis(200)).await;
        assert_eq!(r.state.closed(), None, "inside B's write window");
        tokio::time::sleep_until(first_poll + WRITE_DEADLINE + Duration::from_millis(200)).await;
        assert_eq!(r.state.closed(), Some(SynthClose::WriteStalled));
        assert_eq!(r.adapter.fresh(), 2);
        assert_eq!(r.adapter.taken(), taken);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 0);
    }

    /// B2-R2 clock control, a pending flush of another operation. A's deadline passes while B's fully handed-off
    /// line holds the writer in a pending flush. Nothing is written behind that flush; once the flush completes the
    /// cancel is written once, after B's whole line, with no wake given other than the flush's own completion.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_clock_a_deadline_behind_a_pending_flush_writes_the_cancel_after_it() {
        let mut r = rig();
        let deadline = Instant::now() + Duration::from_secs(3);
        let a = r.state.begin_request(deadline);
        issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        let b = r.state.begin_request(far());
        issue(&r, &b, &synthetic());
        r.adapter.hold_flush(true);
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        put(&mut r, call_line(&b, json!(4), &synthetic())).await;
        settle().await;
        assert_eq!(
            r.adapter.sent().len(),
            2,
            "A's call and B's call, flush held"
        );
        tokio::time::sleep_until(deadline + Duration::from_millis(500)).await;
        assert_eq!(
            r.adapter.sent().len(),
            2,
            "nothing behind B's pending flush"
        );
        assert_eq!(r.state.closed(), None);
        r.adapter.hold_flush(false);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[1]["id"], json!(4));
        assert!(is_cancel(&sent[2], 3));
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 0);
        assert_eq!(r.adapter.fresh(), 3);
    }

    /// B2-R2 clock control, the last controllable instant. B's line is admitted by the reader (its admission counter),
    /// taken by the writer and parked (the private writer gate, with its entered acknowledgement) immediately before
    /// its first write poll while A's deadline passes. This control asserts only invariants that
    /// hold whichever of the two lines the writer takes first: B's line is written whole and exactly once, A's cancel
    /// exactly once and never inside B's bytes (every written line parses), no further charge and no withheld
    /// candidate. The order itself is deliberately not asserted: R6 requires the owner of each work line to be
    /// rechecked at its own last boundary and forbids a cancel behind a partial line; it does not rank an admitted
    /// work line against another owner's newly owed cancel.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_clock_a_deadline_before_an_admitted_lines_first_poll_splices_nothing() {
        let mut r = rig();
        let deadline = Instant::now() + Duration::from_secs(3);
        let a = r.state.begin_request(deadline);
        issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        let b = r.state.begin_request(far());
        issue(&r, &b, &synthetic());
        let entered = r.state.hold.writer_entered.load(Ordering::SeqCst);
        r.state.hold.writer.send_replace(true);
        put(&mut r, call_line(&b, json!(4), &synthetic())).await;
        // The acknowledgements: A's call and B's line were admitted, and B's delivery has begun and is parked.
        admitted(&r, 2).await;
        writer_entered_after(&r, entered).await;
        assert_eq!(r.adapter.fresh(), 1, "B has not been polled");
        tokio::time::sleep_until(deadline + Duration::from_millis(10)).await;
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        r.state.hold.writer.send_replace(false);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 3, "A's call, B's call, A's cancel, each whole");
        assert_eq!(sent.iter().filter(|v| is_cancel(v, 3)).count(), 1);
        assert_eq!(sent.iter().filter(|v| v["id"] == json!(4)).count(), 1);
        assert_eq!(r.adapter.fresh(), 3);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 0);
        assert_eq!(a.room(), REQUEST_MESSAGES - 2);
        assert_eq!(b.room(), REQUEST_MESSAGES - 2);
        assert_eq!(r.state.closed(), None);
    }

    /// B2-R2 clock control, the saved item. The writer takes B's line from the reader and is parked (private gate, with
    /// an entered acknowledgement) after that read and before its second owed scan; an obligation then arises (A is
    /// abandoned). On release the second scan finds it, B's item is saved and the cancel is written first, then
    /// the saved B line is written whole once, with no second pass through the gate. This is the branch in which a
    /// cancel precedes already-selected work by construction (the R1 ready-work rule); the previous control leaves the
    /// order open for a line that is already in delivery.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_clock_a_selected_item_is_saved_while_an_owed_cancel_is_written() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        let b = r.state.begin_request(far());
        issue(&r, &b, &synthetic());
        let entered = r.state.hold.post_read_entered.load(Ordering::SeqCst);
        r.state.hold.post_read.send_replace(true);
        put(&mut r, call_line(&b, json!(4), &synthetic())).await;
        for _ in 0..200 {
            if r.state.hold.post_read_entered.load(Ordering::SeqCst) > entered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            r.state.hold.post_read_entered.load(Ordering::SeqCst),
            entered + 1,
            "B was taken from the reader and the writer is parked before its second scan"
        );
        assert_eq!(r.adapter.sent().len(), 1, "nothing of B yet");
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        r.adapter.push(&[Act::Take(ALL), Act::Take(ALL)]);
        r.state.hold.post_read.send_replace(false);
        settle().await;
        let sent = r.adapter.sent();
        assert_eq!(sent.len(), 3, "A's call, A's cancel, B's call");
        assert!(is_cancel(&sent[1], 3), "the owed cancel is first");
        assert_eq!(sent[2]["id"], json!(4), "the saved B line, whole");
        assert_eq!(r.adapter.fresh(), 3);
        assert_eq!(r.state.sent.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(r.state.sent.withheld.load(Ordering::Relaxed), 0);
        assert_eq!(
            r.state.hold.post_read_entered.load(Ordering::SeqCst),
            entered + 1,
            "the saved item did not pass the gate a second time"
        );
        assert_eq!(r.state.closed(), None);
    }

    /// B2-R2 item 3. An expired cancel closes the connection after it has released its reservation. A consumer that is
    /// waiting on the close (and on nothing else) observes a state that is already settled when it wakes: the
    /// reservation released once, the receipt unchanged, nothing owed. It is given no second wake. The lock order
    /// between this path and a Host end is not observable from a private unit control; it is a static review point.
    #[tokio::test(start_paused = true)]
    async fn controls_r2_item3_an_expired_cancel_close_is_seen_settled_by_its_waiter() {
        let mut r = rig();
        let a = r.state.begin_request(far());
        let receipt = issue(&r, &a, &synthetic());
        r.adapter.push(&[Act::Take(ALL)]);
        put(&mut r, call_line(&a, json!(3), &synthetic())).await;
        settle().await;
        r.state.hold.writer.send_replace(true);
        assert_eq!(r.state.abandon(&a), crate::result::OUTCOME_UNKNOWN);
        let lost = a.lost_at().expect("the guard's own record");
        settle().await;
        tokio::time::sleep_until(lost + WRITE_DEADLINE + Duration::from_secs(1)).await;
        let mut closed = r.state.watch_closed();
        r.adapter.push(&[Act::Take(ALL)]);
        r.state.hold.writer.send_replace(false);
        let seen = timeout(Duration::from_secs(1), closed.wait_for(Option::is_some))
            .await
            .expect("the close was signalled")
            .map(|c| *c)
            .expect("a closed latch");
        assert_eq!(seen, Some(SynthClose::WriteStalled));
        assert_eq!(
            a.room(),
            REQUEST_MESSAGES - 1,
            "released before the close is seen"
        );
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(r.state.owed_cancel(&a), None);
        assert_eq!(r.adapter.fresh(), 1, "the expired cancel was never polled");
    }

    struct HeldHost {
        rig: Rig,
        host_in: DuplexStream,
        handle: HostHandle,
        host_out: Adapter,
        rmcp_out: WriteHalf<SimplexStream>,
        _rmcp_in: ReadHalf<SimplexStream>,
    }

    /// As [host_rig], with the Host output a scripted adapter that takes nothing until told to: a prepared reply is
    /// held at byte zero.
    async fn held_host_rig() -> (HeldHost, Arc<RequestReceive>) {
        held_host_rig_with(false).await
    }

    /// As [held_host_rig]; `cold` begins the request's scope before the connection exists and starts the connection
    /// afterwards (the generation moves from 0 to 1 under the scope), as the handler's lazy first acquisition does.
    async fn held_host_rig_with(cold: bool) -> (HeldHost, Arc<RequestReceive>) {
        let (host_in, guard_in) = duplex(1 << 20);
        let host_out = Adapter::default();
        let guard = HostGuard::for_policy(guard_in, host_out.clone(), quiet_answer(), true);
        let mut host_in = host_in;
        let state = cold_state(Some(&guard.handle));
        let call = line(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "synth__echo", "arguments": {"message": "synthetic"}}}));
        let (rig, owner) = if cold {
            host_in.write_all(&call).await.unwrap();
            settle().await;
            let owner = state.begin_request(far());
            assert_eq!(
                state.generation(),
                0,
                "the scope begins before any connection"
            );
            (start_rig(state), owner)
        } else {
            let rig = start_rig(state);
            host_in.write_all(&call).await.unwrap();
            settle().await;
            let owner = rig.state.begin_request(far());
            (rig, owner)
        };
        assert_eq!(rig.state.generation(), 1, "one connection, started");
        assert!(owner.owner_live(), "the scope is bound to the active slot");
        let h = HeldHost {
            rig,
            host_in,
            handle: guard.handle,
            host_out,
            rmcp_out: guard.rmcp_output,
            _rmcp_in: guard.rmcp_input,
        };
        (h, owner)
    }

    #[derive(Clone, Copy, Debug)]
    enum Cause {
        ListChange,
        Cap,
    }

    fn cause(owner: &RequestReceive, c: Cause) {
        match c {
            Cause::ListChange => owner.list_changed.store(true, Ordering::SeqCst),
            Cause::Cap => owner.bytes.store(REQUEST_RECEIVE_CAP + 1, Ordering::SeqCst),
        }
    }

    /// The handler's scope has ended and its prepared success waits for publication; `registered` is the
    /// replacement a handler registers for a replaceable success (`Some(discovery)`: a discovery's binding is the rig's
    /// connection it listed on, a delivered tool reply has none), or none for a result that is already final. `before` causes are accepted before the SDK completes the reply; the writer then holds the
    /// queued line at byte zero, which is observed (a pending poll with nothing taken) before the function returns.
    async fn prepared(
        h: &mut HeldHost,
        owner: &Arc<RequestReceive>,
        registered: Option<bool>,
        before: &[Cause],
    ) {
        h.rig.state.end_request(owner);
        if let Some(discovery) = registered {
            let binding = if discovery {
                vec![BindingEntry::Live(Arc::downgrade(&h.rig.state))]
            } else {
                Vec::new()
            };
            h.handle.prepare_replacement(
                &json!(1),
                Arc::new(|trip| {
                    format!(r#"{{"jsonrpc":"2.0","id":1,"classified":"{trip:?}"}}"#).into_bytes()
                }),
                binding,
            );
        }
        for c in before {
            cause(owner, *c);
        }
        h.rmcp_out.write_all(&reply_line(1)).await.unwrap();
        settle().await;
        assert!(
            h.host_out.polls() >= 1,
            "the writer reached the queued line"
        );
        assert!(h.host_out.taken().is_empty(), "held at byte zero");
    }

    /// B3B-F3 with RR1-F1. A prepared metadata success waits at byte zero; the actual guarded synth binding closes.
    /// A discovery success is replaced by its transport-loss error; a delivered tool reply and an already classified
    /// line are published unchanged on the closed binding. Run warm (the connection is up when the scope begins) and
    /// cold (the scope begins before the connection exists, and the lazy first acquisition starts it afterwards).
    #[tokio::test(start_paused = true)]
    async fn controls_b3b_prepared_discovery_success_is_discarded_when_the_binding_closes_before_byte_one()
     {
        for (cold, (case, registered, classified)) in [false, true].into_iter().flat_map(|cold| {
            [
                ("discovery", Some(true), Some("Unavailable")),
                ("delivered tool reply", Some(false), None),
                ("already classified", None, None),
            ]
            .map(move |c| (cold, c))
        }) {
            let case = format!("cold={cold} {case}");
            let (mut h, owner) = held_host_rig_with(cold).await;
            prepared(&mut h, &owner, registered, &[]).await;
            h.rig.state.close(SynthClose::Exited);
            assert_eq!(h.rig.state.closed(), Some(SynthClose::Exited), "{case}");
            h.host_out.push(&[Act::Take(ALL)]);
            settle().await;
            let sent = h.host_out.sent();
            assert_eq!(sent.len(), 1, "{case}");
            assert_eq!(sent[0]["id"], json!(1), "{case}");
            match classified {
                Some(name) => assert_eq!(sent[0]["classified"], json!(name), "{case}"),
                None => assert_eq!(sent[0]["result"], json!({"content": []}), "{case}"),
            }
            assert_eq!(h.handle.ended(), None, "{case}");
        }
    }

    /// B3B-F4. The first classified Host replacement is frozen: a later cause, accepted after a pending poll that
    /// took nothing, changes neither the error nor its detail. Same-poll causes keep the tools-change priority; a
    /// cause accepted only after the pending poll still applies to the unclassified success; a cancel before the first
    /// byte suppresses; a committed prefix is never replaced.
    #[tokio::test(start_paused = true)]
    async fn controls_b3b_the_first_classified_host_replacement_is_frozen_across_pending_polls() {
        for (case, before, after, expect) in [
            (
                "limit then list change",
                &[Cause::Cap][..],
                &[Cause::ListChange][..],
                "Limit",
            ),
            (
                "list change then limit",
                &[Cause::ListChange][..],
                &[Cause::Cap][..],
                "MetadataChanged",
            ),
            (
                "simultaneous",
                &[Cause::Cap, Cause::ListChange][..],
                &[][..],
                "MetadataChanged",
            ),
            (
                "only after the pending poll",
                &[][..],
                &[Cause::Cap][..],
                "Limit",
            ),
        ] {
            let (mut h, owner) = held_host_rig().await;
            prepared(&mut h, &owner, Some(false), before).await;
            for c in after {
                cause(&owner, *c);
            }
            h.host_out.push(&[Act::Take(ALL)]);
            settle().await;
            let sent = h.host_out.sent();
            assert_eq!(sent.len(), 1, "{case}");
            assert_eq!(sent[0]["classified"], json!(expect), "{case}");
        }
        // A cancel accepted before the first byte suppresses the unsent line.
        let (mut h, owner) = held_host_rig().await;
        prepared(&mut h, &owner, Some(false), &[Cause::Cap]).await;
        h.host_in.write_all(&host_cancel()).await.unwrap();
        settle().await;
        h.host_out.push(&[Act::Take(ALL)]);
        settle().await;
        assert!(
            h.host_out.taken().is_empty(),
            "nothing of a cancelled reply"
        );
        // A committed prefix is final: a cause accepted after it replaces nothing.
        let (mut h, owner) = held_host_rig().await;
        prepared(&mut h, &owner, Some(false), &[]).await;
        h.host_out.push(&[Act::Take(3)]);
        settle().await;
        assert_eq!(h.host_out.taken().len(), 3);
        cause(&owner, Cause::ListChange);
        h.host_out.push(&[Act::Take(ALL)]);
        settle().await;
        let sent = h.host_out.sent();
        assert_eq!(
            (sent.len(), sent[0]["result"].clone()),
            (1, json!({"content": []}))
        );
    }

    /// B3B-F5, the B2 overlap. A real Host guard ends while a selected SDK item (the live owner's second call) is held
    /// after its read and the owed cancel of its first call is pending: the cancel's one window expires, the connection
    /// closes once, the selected item is never written and the cancel is never retried.
    #[tokio::test(start_paused = true)]
    async fn controls_b3b_host_end_while_a_selected_item_is_held_and_the_owed_cancel_expires() {
        let (mut h, owner) = host_rig().await;
        let receipt = issue(&h.rig, &owner, &synthetic());
        h.rig.adapter.push(&[Act::Take(ALL)]);
        put(&mut h.rig, call_line(&owner, json!(3), &synthetic())).await;
        settle().await;
        assert_eq!(
            h.rig.adapter.sent().len(),
            1,
            "the call is handed off whole"
        );
        // The selected SDK item is a second call of A's own scope, issued through the same admission path while A is
        // still live and permitted (the Host's active slot is bound to A, so no other scope could be). A keeps its
        // first call's independent receipt and cancel obligation.
        assert!(owner.owner_live());
        issue(&h.rig, &owner, &synthetic());
        let entered = h.rig.state.hold.post_read_entered.load(Ordering::SeqCst);
        h.rig.state.hold.post_read.send_replace(true);
        put(&mut h.rig, call_line(&owner, json!(4), &synthetic())).await;
        for _ in 0..200 {
            if h.rig.state.hold.post_read_entered.load(Ordering::SeqCst) > entered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            h.rig.state.hold.post_read_entered.load(Ordering::SeqCst),
            entered + 1,
            "the second call was taken from the reader and the writer is parked after its read"
        );
        stop(&mut h, Stop::HostEnd).await;
        assert_eq!(h.handle.ended(), Some(SessionEnd::Eof));
        let lost = owner
            .lost_at()
            .expect("the guard's own record of the Host end");
        assert_eq!(h.rig.state.owed_cancel(&owner), Some(json!(3)));
        tokio::time::sleep_until(lost + WRITE_DEADLINE + Duration::from_secs(1)).await;
        h.rig.state.hold.post_read.send_replace(false);
        let mut closed = h.rig.state.watch_closed();
        let seen = timeout(Duration::from_secs(1), closed.wait_for(Option::is_some))
            .await
            .expect("the close was signalled")
            .map(|c| *c)
            .expect("a closed latch");
        assert_eq!(seen, Some(SynthClose::WriteStalled));
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN);
        assert_eq!(
            owner.room(),
            REQUEST_MESSAGES - 1,
            "the reservation is released once"
        );
        assert_eq!(h.rig.state.owed_cancel(&owner), None);
        let sent = h.rig.adapter.sent();
        assert_eq!(
            sent.len(),
            1,
            "neither the selected item nor the expired cancel was written"
        );
        assert_eq!(h.rig.adapter.fresh(), 1, "no retry");
        assert_eq!(h.rig.state.sent.cancelled.load(Ordering::Relaxed), 0);
    }

    /// The next line rmcp is given, or an empty string at its end of input, within a bound.
    async fn one_line(r: &mut tokio::io::BufReader<ReadHalf<SimplexStream>>) -> String {
        let mut got = String::new();
        timeout(
            Duration::from_secs(3),
            tokio::io::AsyncBufReadExt::read_line(r, &mut got),
        )
        .await
        .expect("a line or the end in time")
        .unwrap();
        got
    }

    /// The reply to the SDK's refused `initialize` (after which `serve` waits for it) is published before that wait ends.
    /// A session end accepted first stops the wait, and the reply is then never written.
    #[tokio::test]
    async fn the_refused_initializes_reply_is_published_unless_the_session_ended_first() {
        for ended_first in [false, true] {
            let (mut host_in, guard_in) = duplex(1 << 20);
            let (guard_out, host_out) = duplex(1 << 20);
            let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
            let mut rmcp_in = tokio::io::BufReader::new(guard.rmcp_input);
            let mut rmcp_out = guard.rmcp_output;
            let init = line(
                json!({"jsonrpc": "2.0", "id": 7, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "synthetic", "version": "1"}}}),
            );
            host_in.write_all(&init).await.unwrap();
            let got: Value = serde_json::from_str(&one_line(&mut rmcp_in).await).unwrap();
            assert_eq!(got["id"], json!(7));
            if ended_first {
                guard.handle.end(SessionEnd::Console);
            }
            let refused =
                json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32602, "message": "refused"}});
            rmcp_out.write_all(&line(refused)).await.unwrap();
            timeout(Duration::from_secs(3), guard.handle.initialize_published())
                .await
                .expect("the wait ends with the reply's publication or the session end");
            let mut host_out = tokio::io::BufReader::new(host_out);
            let mut first = String::new();
            let read = timeout(Duration::from_secs(3), host_out.read_line(&mut first));
            read.await.expect("a line or the end in time").unwrap();
            if ended_first {
                assert_eq!(guard.handle.ended(), Some(SessionEnd::Console));
                assert!(first.is_empty(), "nothing is written after the session end");
            } else {
                let got: Value =
                    serde_json::from_str(&first).expect("the refusal was published first");
                assert_eq!(got["id"], json!(7));
                assert_eq!(
                    guard.handle.ended(),
                    None,
                    "the wait itself ends no session"
                );
                let mut more = String::new();
                let next = timeout(Duration::ZERO, host_out.read_line(&mut more)).await;
                assert!(next.is_err(), "nothing else was written");
            }
        }
    }

    /// The guard's SDK id serial is checked: the last serial is handed out once, and the next admission or control
    /// request that needs one ends the session instead of wrapping or reusing an id. Nothing is sent after it.
    #[tokio::test]
    async fn the_guards_sdk_id_serial_is_checked_and_never_wraps() {
        let (mut host_in, guard_in) = duplex(1 << 20);
        let (guard_out, _host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
        let mut rmcp_in = tokio::io::BufReader::new(guard.rmcp_input);
        guard
            .handle
            .shared
            .fresh
            .store(u64::MAX - 2, Ordering::SeqCst);
        // The second to last serial, then the last one, each for a Host id inside the namespace.
        for (host, want) in [("codemode-gw-0", u64::MAX - 1), ("codemode-gw-1", u64::MAX)] {
            let call = line(json!({"jsonrpc": "2.0", "id": host, "method": "ping"}));
            host_in.write_all(&call).await.unwrap();
            let got: Value = serde_json::from_str(&one_line(&mut rmcp_in).await).unwrap();
            assert_eq!(got["id"], json!(format!("codemode-gw-{want}")));
        }
        // No serial is left: the next request that needs one ends the session and reaches rmcp as nothing.
        let call = line(json!({"jsonrpc": "2.0", "id": "codemode-gw-2", "method": "ping"}));
        host_in.write_all(&call).await.unwrap();
        let ended = timeout(Duration::from_secs(3), guard.handle.wait_end())
            .await
            .expect("the guard ends the session");
        assert_eq!(ended, SessionEnd::RmcpClosed);
        assert!(
            one_line(&mut rmcp_in).await.is_empty(),
            "nothing was sent with a reused or wrapped id"
        );
        assert_eq!(
            guard.handle.shared.fresh.load(Ordering::SeqCst),
            u64::MAX,
            "no wrap"
        );
    }

    /// No real entry, end or scope path falls back to the Host's text: a callback that names the Host id of an
    /// admission (whose SDK id is another one) enters nothing and ends nothing; only the SDK's own id does, and the
    /// entry hands back the Host id with the ticket the scope is bound to.
    #[tokio::test]
    async fn no_entry_or_end_path_falls_back_to_the_hosts_id() {
        let (mut host_in, guard_in) = duplex(1 << 20);
        let (guard_out, _host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
        let mut rmcp_in = tokio::io::BufReader::new(guard.rmcp_input);
        let call = line(
            json!({"jsonrpc": "2.0", "id": "codemode-gw-9", "method": "tools/call",
            "params": {"name": "echo"}}),
        );
        host_in.write_all(&call).await.unwrap();
        let got: Value = serde_json::from_str(&one_line(&mut rmcp_in).await).unwrap();
        let sdk = got["id"].clone();
        assert_ne!(sdk, json!("codemode-gw-9"), "remapped");
        let handle = guard.handle;
        assert!(handle.handler_began(&json!("codemode-gw-9")).is_none());
        handle.handler_exit(&json!("codemode-gw-9"));
        // The public stand-in seam is SDK-only as well: the Host's text completes nothing.
        handle.handler_ended(&json!("codemode-gw-9"));
        let done = |h: &HostHandle| {
            h.shared
                .active
                .lock()
                .unwrap()
                .first()
                .map(|s| (s.began, s.handler_done))
        };
        assert_eq!(
            done(&handle),
            Some((false, false)),
            "the Host's text entered and ended nothing"
        );
        let (ticket, host) = handle.handler_began(&sdk).expect("the SDK's own id enters");
        assert_eq!(host, json!("codemode-gw-9"));
        assert_eq!(done(&handle), Some((true, false)));
        assert_eq!(
            handle
                .shared
                .active
                .lock()
                .unwrap()
                .first()
                .map(|s| s.serial),
            Some(ticket),
            "the ticket names the active admission"
        );
        handle.handler_exit(&sdk);
        assert_eq!(done(&handle), Some((true, true)));
    }

    /// RR1-F2. After an unanswered retirement the Host reuses its id while the earlier use's SDK id is still a callback
    /// that may arrive: the public completion seam names the SDK's id alone, so that old id (and the Host's text) leaves
    /// both handler flags of the current use unchanged and the next admission stays blocked behind it; the current
    /// use's own SDK id ends it, once.
    #[tokio::test]
    async fn controls_rr1_f2_an_old_sdk_completion_after_host_id_reuse_leaves_the_current_use_unchanged()
     {
        let (mut host_in, guard_in) = duplex(1 << 20);
        let (guard_out, _host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
        let mut rmcp_in = tokio::io::BufReader::new(guard.rmcp_input);
        let handle = guard.handle;
        let call = |id: u64| {
            line(
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "echo"}}),
            )
        };
        let parsed = |line: String| -> Value { serde_json::from_str(&line).unwrap() };
        let flags = |h: &HostHandle| {
            h.shared
                .active
                .lock()
                .unwrap()
                .iter()
                .map(|s| (s.began, s.handler_done))
                .collect::<Vec<_>>()
        };
        host_in.write_all(&call(1)).await.unwrap();
        let old = parsed(one_line(&mut rmcp_in).await)["id"].clone();
        assert_eq!(old, json!(1), "raw until the first unanswered retirement");
        host_in.write_all(&host_cancel()).await.unwrap();
        assert_eq!(
            parsed(one_line(&mut rmcp_in).await)["method"],
            json!("notifications/cancelled")
        );
        handle.handler_ended(&old);
        // The same Host id again; three more fill the class's four places and another request is queued behind them.
        host_in.write_all(&call(1)).await.unwrap();
        let current = parsed(one_line(&mut rmcp_in).await)["id"].clone();
        assert_ne!(current, old);
        for id in [11, 12, 13] {
            host_in.write_all(&call(id)).await.unwrap();
            assert_eq!(
                parsed(one_line(&mut rmcp_in).await)["method"],
                json!("tools/call")
            );
        }
        host_in.write_all(&call(2)).await.unwrap();
        assert_eq!(flags(&handle), [(false, false); 4]);
        handle.handler_ended(&old);
        handle.handler_ended(&json!(1));
        assert_eq!(
            flags(&handle),
            [(false, false); 4],
            "the old SDK id and the Host's text complete nothing of the current use"
        );
        host_in.write_all(&host_cancel()).await.unwrap();
        let c = parsed(one_line(&mut rmcp_in).await);
        assert_eq!(c["params"]["requestId"], current);
        handle.handler_ended(&old);
        assert!(
            timeout(Duration::from_millis(300), one_line(&mut rmcp_in))
                .await
                .is_err(),
            "the next admission stays blocked behind the current use's handler"
        );
        handle.handler_ended(&current);
        let two = parsed(one_line(&mut rmcp_in).await);
        assert_eq!(two["method"], json!("tools/call"));
        assert!(
            [&json!(1), &json!(11), &json!(12), &json!(13)]
                .iter()
                .all(|id| two["id"] != **id),
            "the queued request took the freed place"
        );
        handle.handler_ended(&current);
        handle.handler_ended(&old);
        assert_eq!(
            flags(&handle),
            [(false, false); 4],
            "a repeat of the finished use's completion ends nothing of the next"
        );
    }

    /// S11 D6: a trip while a remote request is in flight wakes the request's one trip waiter, whether it or the
    /// transport's loss wait began first; the loss wait ends through the writer wake and never takes the trip's one
    /// permit, which would leave the request waiting until its deadline.
    #[tokio::test(start_paused = true)]
    async fn d6_remote_lost_has_no_second_trip_waiter() {
        /// Polls `wait` once, so it is waiting from this point on.
        async fn enlist<F: Future<Output = ()> + Unpin>(wait: &mut F) {
            std::future::poll_fn(|cx| {
                assert!(Pin::new(&mut *wait).poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        for lost_first in [true, false, true, false] {
            let state = SynthState::for_link(
                true,
                Principal { mode: Mode::H },
                Arc::default(),
                Arc::default(),
            );
            let mut r = start_rig(state);
            let owner = r.state.begin_request(far());
            issue(&r, &owner, &synthetic());
            put(&mut r, call_line(&owner, json!(1), &synthetic())).await;
            settle().await;
            assert!(
                r.state.in_flight.lock().unwrap().contains_key("1"),
                "{lost_first}: in flight"
            );
            let mut lost = Box::pin(r.state.remote_lost("1"));
            let mut tripped = Box::pin(owner.wait_tripped());
            if lost_first {
                enlist(&mut lost).await;
                enlist(&mut tripped).await;
            } else {
                enlist(&mut tripped).await;
                enlist(&mut lost).await;
            }
            let changed = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
            r.synth_out.write_all(&line(changed)).await.unwrap();
            assert!(
                timeout(Duration::from_secs(1), &mut tripped).await.is_ok(),
                "{lost_first}: the request's one waiter ends it, before its deadline"
            );
            assert!(
                timeout(Duration::from_secs(1), &mut lost).await.is_ok(),
                "{lost_first}: the loss wait ends through the writer wake"
            );
            assert!(owner.tripped() && owner.owner_live(), "{lost_first}");
        }
    }

    /// S8 (review F7): a tools/list_changed from an idle link invalidates the Host's unpublished reply only when that
    /// request joined the link. Links A and B share the gate and the waiting request joined only A: B's change leaves
    /// it untouched, A's trips it as MetadataChanged, neither change closes its link, and a next request lists again
    /// on A.
    #[tokio::test(start_paused = true)]
    async fn an_idle_link_list_change_reaches_only_a_waiting_request_that_joined_it() {
        let (mut host_in, guard_in) = duplex(1 << 20);
        let (guard_out, _host_out) = duplex(1 << 20);
        let guard = HostGuard::for_policy(guard_in, guard_out, quiet_answer(), true);
        let gate = Arc::new(Gate::default());
        assert!(gate.attach(&guard.handle));
        let link = || {
            start_rig(SynthState::for_link(
                false,
                Principal { mode: Mode::H },
                gate.clone(),
                Arc::default(),
            ))
        };
        let (mut a, mut b) = (link(), link());
        let list = line(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
        host_in.write_all(&list).await.unwrap();
        settle().await;
        let waiting = gate.begin(far(), None);
        assert!(waiting.owner_live(), "bound to the Host's request");
        // The handler's scope used only A and ended: its reply awaits publication.
        let on_a = a.state.join(&waiting);
        a.state.end_request(&on_a);
        let changed = line(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
        b.synth_out.write_all(&changed).await.unwrap();
        settle().await;
        // The binding of the reply it prepared: the one connection it listed on.
        let binding = vec![BindingEntry::Live(Arc::downgrade(&a.state))];
        assert_eq!(
            waiting.trip_for(&binding),
            None,
            "B never served the request"
        );
        a.synth_out.write_all(&changed).await.unwrap();
        settle().await;
        assert_eq!(waiting.trip_for(&binding), Some(Trip::MetadataChanged));
        assert_eq!(
            (a.state.closed(), b.state.closed()),
            (None, None),
            "both links stay open"
        );
        // The next request lists again on the intact link A.
        let next = gate.unbound(far());
        let owner = a.state.join(&next);
        let (receipt, op) = a
            .state
            .issue(&owner, list_work(), a.state.generation())
            .expect("a decision");
        a.adapter.push(&[Act::Take(ALL)]);
        put(&mut a, list_line(owner.serial(), op, 7)).await;
        settle().await;
        assert_eq!(a.adapter.sent().len(), 1, "the list request is handed off");
        let listed = line(json!({"jsonrpc": "2.0", "id": 7, "result": {"tools": []}}));
        a.synth_out.write_all(&listed).await.unwrap();
        settle().await;
        assert!(receipt.reply().is_some(), "its reply is accepted");
        assert_eq!(next.trip_for(&binding), None);
    }
}

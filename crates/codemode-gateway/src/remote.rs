//! The remote peer of the `learn` downstream (m4-learn-readonly L4, L7).
//!
//! rmcp sees only the guard's pipes, as for synth. This module sits on the far end of those pipes: it reads the lines
//! the guard released and performs one HTTP/1.1 POST per line over a fresh TLS connection, one in flight, in order.
//! It is not a decider: a line outside the closed set (L2's three methods and the four compiled call tuples) is a
//! violation that latches the binding and is never sent. It owns no timer: the guard's deadline and owed
//! cancellation are what abort an operation, and a cancellation line for the in-flight request is consumed here as
//! that abort and never sent. Nothing in a request comes from line content except the body itself.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::net::ToSocketAddrs;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, simplex,
};
use tokio::sync::{mpsc, watch};

use crate::broker::{Grant, LEARN_FETCH, LEARN_SEARCH};
use crate::downstream::Pipes;
use crate::guard::{LINE_CAP, PIPE_CAP, SynthClose, SynthState};
use crate::settings::LEARN_ID;

/// The one origin of M4: compiled, never read from a file or a line.
pub const HOST: &str = "learn.microsoft.com";
const PORT: u16 = 443;
const PATH: &str = "/api/mcp";
/// The only revision spoken; the `MCP-Protocol-Version` header and rmcp's Discover lifecycle both carry it.
const REVISION: &str = "2026-07-28";
const HEAD_CAP: usize = 16 * 1024;
const ERROR_BODY_CAP: usize = 64 * 1024;
/// Raw bytes read per request: head, framing, bodies and everything discarded.
const RAW_CAP: usize = 1024 * 1024 + HEAD_CAP + ERROR_BODY_CAP;
const MAX_ADDRESSES: usize = 4;
/// More lines than the guard could ever release at once: a peer that exceeds it is not the guard.
const QUEUE_CAP: usize = 64;

/// A connected byte stream: TLS in production, an in-memory pipe in tests.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

type Dial = Pin<Box<dyn Future<Output = io::Result<Box<dyn Stream>>> + Send>>;

/// How a fresh connection is made. The production one is crate-private and chosen by `Downstream` for a learn
/// registration; anything else is a caller-supplied stand-in behind the same guard.
#[derive(Clone)]
pub struct Connector(Arc<dyn Fn() -> Dial + Send + Sync>);

impl Connector {
    pub fn new<F, Fut>(open: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = io::Result<Box<dyn Stream>>> + Send + 'static,
    {
        Self(Arc::new(move || Box::pin(open())))
    }

    pub(crate) fn learn() -> Self {
        Self::new(dial_learn)
    }

    fn dial(&self) -> Dial {
        (self.0)()
    }
}

/// What the transport tells the connection it serves. `SynthState` is the production implementation.
pub(crate) trait Report: Send + Sync {
    /// The first request byte is about to be given to the network writer. False: the request is no longer wanted
    /// (the binding closed, its owner ended, tripped or reached its deadline), and nothing may be written.
    fn started(&self, key: &str) -> bool;
    /// The request ended with no reply and no violation; the connection stays usable.
    fn failed(&self, key: &str);
    /// A raw size cap ended the request.
    fn limit(&self, key: &str);
    fn close(&self, why: SynthClose);
    fn watch(&self) -> watch::Receiver<Option<SynthClose>>;
    /// Resolves when nobody waits for request `key` any more: its owner ended, was cancelled, tripped a limit or
    /// reached its deadline. The guard owes a cancellation line only for a call, so this is what aborts a list.
    fn lost<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}

impl Report for SynthState {
    fn started(&self, key: &str) -> bool {
        self.remote_started(key)
    }
    fn failed(&self, key: &str) {
        self.remote_failed(key);
    }
    fn limit(&self, key: &str) {
        self.remote_limit(key);
    }
    fn close(&self, why: SynthClose) {
        SynthState::close(self, why);
    }
    fn watch(&self) -> watch::Receiver<Option<SynthClose>> {
        self.watch_closed()
    }
    fn lost<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.remote_lost(key))
    }
}

/// Starts the peer and returns the pipes the guard reads replies from and writes released lines to.
pub(crate) fn spawn(report: Arc<dyn Report>, connector: Connector) -> Pipes {
    let (guard_in, remote_out) = simplex(PIPE_CAP);
    let (remote_in, guard_out) = simplex(PIPE_CAP);
    let (lines_tx, lines) = mpsc::channel(8);
    let (out, out_rx) = mpsc::channel(4);
    tokio::spawn(read_lines(remote_in, lines_tx));
    tokio::spawn(write_lines(remote_out, out_rx));
    tokio::spawn(
        Peer {
            report,
            connector,
            lines,
            out,
            queue: VecDeque::new(),
            discovers: 0,
        }
        .run(),
    );
    (Box::new(guard_in), Box::new(guard_out))
}

/// The guard's lines, one per LF, without it. Ends at end of input, an unterminated or oversize line, or when the
/// peer no longer listens.
async fn read_lines<R: AsyncRead + Unpin>(input: R, tx: mpsc::Sender<Vec<u8>>) {
    let mut input = BufReader::new(input);
    loop {
        let mut line = Vec::new();
        let mut limited = (&mut input).take(LINE_CAP as u64 + 2);
        let n = tokio::select! {
            _ = tx.closed() => return,
            n = limited.read_until(b'\n', &mut line) => n,
        };
        if n.unwrap_or(0) == 0 || line.pop() != Some(b'\n') {
            return;
        }
        if tx.send(line).await.is_err() {
            return;
        }
    }
}

/// Complete lines to the guard, each written whole; end of input is signaled by a shutdown.
async fn write_lines<W: AsyncWrite + Unpin>(mut out: W, mut rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(line) = rx.recv().await {
        if out.write_all(&line).await.is_err() || out.flush().await.is_err() {
            return;
        }
    }
    let _ = out.shutdown().await;
}

/// One admitted request: its id key (as the guard keys it), the closed header facts and the body.
struct Request {
    key: String,
    id: Value,
    method: &'static str,
    name: Option<&'static str>,
    body: Vec<u8>,
}

enum Item {
    Request(Request),
    /// A cancellation line and the key of the request it names.
    Cancel(String),
}

enum Why {
    Violation,
    /// The refused second `server/discover`.
    Negotiation,
}

const DISCOVER: &str = "server/discover";

/// Admits a line only when it is one the Broker could have released: one of three methods and, for a call, one of
/// the four compiled tuples; or a cancellation notification. Everything else is a violation.
fn admit(line: &[u8], discovers: &mut u8) -> Result<Item, Why> {
    let value: Value = serde_json::from_slice(line).map_err(|_| Why::Violation)?;
    let obj = value.as_object().ok_or(Why::Violation)?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Why::Violation);
    }
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .ok_or(Why::Violation)?;
    let Some(id) = obj.get("id") else {
        // The only notification that is ever consumed; none is ever sent.
        let target = value.pointer("/params/requestId");
        return match (method, target) {
            ("notifications/cancelled", Some(t)) if t.is_string() || t.is_number() => {
                Ok(Item::Cancel(t.to_string()))
            }
            _ => Err(Why::Violation),
        };
    };
    if !(id.is_string() || id.is_number()) {
        return Err(Why::Violation);
    }
    let (method, name) = match method {
        DISCOVER => {
            *discovers += 1;
            if *discovers > 1 {
                return Err(Why::Negotiation);
            }
            (DISCOVER, None)
        }
        "tools/list" => ("tools/list", None),
        "tools/call" => {
            let params = value.get("params").ok_or(Why::Violation)?;
            let tool = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or(Why::Violation)?;
            let args = match params.get("arguments") {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(a)) => a.clone(),
                Some(_) => return Err(Why::Violation),
            };
            let name = match Grant::call(LEARN_ID, tool, &args) {
                Some(Grant::LearnSearch) => LEARN_SEARCH,
                Some(_) => LEARN_FETCH,
                None => return Err(Why::Violation),
            };
            ("tools/call", Some(name))
        }
        _ => return Err(Why::Violation),
    };
    Ok(Item::Request(Request {
        key: id.to_string(),
        id: id.clone(),
        method,
        name,
        body: line.to_vec(),
    }))
}

impl Request {
    /// The whole request as it leaves: the closed head, built from constants and the admitted method and tool name
    /// only, then the released line unchanged.
    fn bytes(&self) -> Vec<u8> {
        let mut out = format!(
            "POST {PATH} HTTP/1.1\r\nHost: {HOST}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nAccept-Encoding: identity\r\n\
             Connection: close\r\nContent-Length: {}\r\nMCP-Protocol-Version: {REVISION}\r\n\
             Mcp-Method: {}\r\n",
            self.body.len(),
            self.method
        );
        if let Some(name) = self.name {
            out.push_str(&format!("Mcp-Name: {name}\r\n"));
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

enum Fail {
    /// Connect, TLS, reset, EOF or a write error: only this request ends.
    Io,
    /// A framing, size or protocol violation: the binding closes.
    Violation,
    /// A raw cap: the request ends as a limit and the binding closes.
    Limit,
}

enum Done {
    Reply,
    /// The guard no longer wants the request: nothing was written, nothing is reported, the connection is dropped.
    Abort,
}

struct Peer {
    report: Arc<dyn Report>,
    connector: Connector,
    lines: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Vec<u8>>,
    queue: VecDeque<Request>,
    discovers: u8,
}

impl Peer {
    async fn run(mut self) {
        let mut closed = self.report.watch();
        loop {
            let Some(req) = self.queue.pop_front() else {
                let line = tokio::select! {
                    _ = closed.wait_for(Option::is_some) => return,
                    line = self.lines.recv() => match line {
                        Some(line) => line,
                        None => return,
                    },
                };
                if self.take(&line).is_err() {
                    return;
                }
                continue;
            };
            if !self.operate(req).await {
                return;
            }
        }
    }

    /// Takes one line of the guard: a request joins the queue, a cancellation removes the request it names from the
    /// queue and is returned for the in-flight check. Err: the binding was closed, nothing more happens.
    fn take(&mut self, line: &[u8]) -> Result<Option<String>, ()> {
        match admit(line, &mut self.discovers) {
            Ok(Item::Request(req)) if self.queue.len() < QUEUE_CAP => {
                self.queue.push_back(req);
                Ok(None)
            }
            Ok(Item::Cancel(key)) => {
                self.queue.retain(|r| r.key != key);
                Ok(Some(key))
            }
            Err(Why::Negotiation) => {
                self.report.close(SynthClose::Negotiation);
                Err(())
            }
            Ok(Item::Request(_)) | Err(Why::Violation) => {
                self.report.close(SynthClose::Transport);
                Err(())
            }
        }
    }

    /// One request, racing the guard's later lines and its close. False ends the peer.
    async fn operate(&mut self, req: Request) -> bool {
        let report = self.report.clone();
        let connector = self.connector.clone();
        let out = self.out.clone();
        let mut closed = report.watch();
        let exchange = exchange(&*report, &connector, &out, &req);
        tokio::pin!(exchange);
        loop {
            tokio::select! {
                biased;
                _ = closed.wait_for(Option::is_some) => return false,
                // Nobody waits any more: abort (or never start) without a report; the connection is dropped.
                _ = report.lost(&req.key) => return true,
                done = &mut exchange => return self.finish(&req, done),
                line = self.lines.recv() => match line {
                    None => return false,
                    Some(line) => match self.take(&line) {
                        Err(()) => return false,
                        // The abort: dropping the exchange drops its connection.
                        Ok(Some(key)) if key == req.key => return true,
                        Ok(_) => {}
                    },
                },
            }
        }
    }

    fn finish(&self, req: &Request, done: Result<Done, Fail>) -> bool {
        match done {
            Ok(Done::Reply | Done::Abort) => true,
            // A failed `server/discover` leaves no negotiated binding: the start ends with the binding.
            Err(Fail::Io) if req.method == DISCOVER => {
                self.report.close(SynthClose::Transport);
                false
            }
            Err(Fail::Io) => {
                self.report.failed(&req.key);
                true
            }
            Err(Fail::Violation) => {
                self.report.close(SynthClose::Transport);
                false
            }
            Err(Fail::Limit) => {
                self.report.limit(&req.key);
                self.report.close(SynthClose::Transport);
                false
            }
        }
    }
}

/// One POST on a fresh connection, the reply handed to the guard line by line. The connection is dropped when it
/// returns; no byte after the matching reply is read.
async fn exchange(
    report: &dyn Report,
    connector: &Connector,
    out: &mpsc::Sender<Vec<u8>>,
    req: &Request,
) -> Result<Done, Fail> {
    let mut io = connector.dial().await.map_err(|_| Fail::Io)?;
    if !report.started(&req.key) {
        return Ok(Done::Abort);
    }
    io.write_all(&req.bytes()).await.map_err(|_| Fail::Io)?;
    io.flush().await.map_err(|_| Fail::Io)?;
    let mut wire = Wire {
        io,
        buf: Vec::new(),
        total: 0,
    };
    let head = parse_head(&wire.head().await?)?;
    let mut body = Body::new(&head);
    let hand = |line: Vec<u8>| async { out.send(to_line(line)).await.map_err(|_| Fail::Violation) };
    match head.status {
        200 => {}
        100..=199 | 300..=399 => return Err(Fail::Violation),
        _ => {
            // An error status is acceptable only as a JSON-RPC error for this request (for example -32022).
            let raw = body.collect(&mut wire, ERROR_BODY_CAP).await?;
            return match serde_json::from_slice::<Value>(&raw) {
                Ok(v)
                    if v.get("error").is_some()
                        && v.get("method").is_none()
                        && v.get("id") == Some(&req.id) =>
                {
                    hand(raw).await?;
                    Ok(Done::Reply)
                }
                _ => Err(Fail::Violation),
            };
        }
    }
    match head.media.as_deref() {
        Some("application/json") => {
            if matches!(body.framing, Framing::Close) {
                return Err(Fail::Violation);
            }
            let raw = body.collect(&mut wire, LINE_CAP).await?;
            match kind(&raw, &req.id) {
                Kind::Final => {
                    hand(raw).await?;
                    Ok(Done::Reply)
                }
                _ => Err(Fail::Violation),
            }
        }
        Some("text/event-stream") => {
            let mut sse = Sse::default();
            while let Some(piece) = body.next(&mut wire).await? {
                for event in sse.push(&piece)? {
                    match kind(&event, &req.id) {
                        Kind::Notification => hand(event).await?,
                        Kind::Final => {
                            hand(event).await?;
                            return Ok(Done::Reply);
                        }
                        Kind::Bad => return Err(Fail::Violation),
                    }
                }
            }
            // The stream ended with no final reply.
            Err(Fail::Io)
        }
        _ => Err(Fail::Violation),
    }
}

/// The guard's line for a reply: CR and LF bytes become spaces (in valid JSON they are insignificant whitespace),
/// one LF follows. Bytes are never re-encoded.
fn to_line(mut raw: Vec<u8>) -> Vec<u8> {
    for b in &mut raw {
        if *b == b'\r' || *b == b'\n' {
            *b = b' ';
        }
    }
    raw.push(b'\n');
    raw
}

enum Kind {
    Notification,
    Final,
    /// Not JSON (invalid UTF-8 included), a server request, another id, or not an object: the operation ends and
    /// the binding closes, and nothing is handed to the guard.
    Bad,
}

fn kind(raw: &[u8], id: &Value) -> Kind {
    let Ok(value) = serde_json::from_slice::<Value>(raw) else {
        return Kind::Bad;
    };
    let Some(obj) = value.as_object() else {
        return Kind::Bad;
    };
    match (obj.get("method"), obj.get("id")) {
        (Some(_), None) => Kind::Notification,
        (None, Some(found)) if found == id => Kind::Final,
        _ => Kind::Bad,
    }
}

/// Bytes read from the connection, every one counted before any parsing.
struct Wire<S> {
    io: S,
    buf: Vec<u8>,
    total: usize,
}

impl<S: AsyncRead + Unpin> Wire<S> {
    async fn fill(&mut self) -> Result<(), Fail> {
        let mut chunk = [0u8; 8192];
        let n = self.io.read(&mut chunk).await.map_err(|_| Fail::Io)?;
        if n == 0 {
            return Err(Fail::Io);
        }
        self.total += n;
        if self.total > RAW_CAP {
            return Err(Fail::Limit);
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    /// The head through its blank line, at most [`HEAD_CAP`] bytes.
    async fn head(&mut self) -> Result<Vec<u8>, Fail> {
        loop {
            if let Some(i) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                if i + 4 > HEAD_CAP {
                    return Err(Fail::Limit);
                }
                return Ok(self.buf.drain(..i + 4).collect());
            }
            if self.buf.len() >= HEAD_CAP {
                return Err(Fail::Limit);
            }
            self.fill().await?;
        }
    }

    /// Up to `max` buffered or newly read bytes, at least one.
    async fn take(&mut self, max: usize) -> Result<Vec<u8>, Fail> {
        if self.buf.is_empty() {
            self.fill().await?;
        }
        let n = max.min(self.buf.len());
        Ok(self.buf.drain(..n).collect())
    }

    /// One CRLF-terminated line of at most `cap` bytes, without its terminator. A line waits for its terminator: only
    /// `cap` bytes plus a whole CRLF without one is a violation, so a read that ends between CR and LF is no violation.
    async fn crlf_line(&mut self, cap: usize) -> Result<Vec<u8>, Fail> {
        loop {
            if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                let mut line: Vec<u8> = self.buf.drain(..i + 2).collect();
                line.truncate(i);
                return Ok(line);
            }
            if self.buf.len() >= cap + 2 {
                return Err(Fail::Violation);
            }
            self.fill().await?;
        }
    }
}

struct Head {
    status: u16,
    media: Option<String>,
    length: Option<u64>,
    chunked: bool,
}

/// The status line and the four headers that matter; any ambiguity is a violation. Other headers (Set-Cookie,
/// Location, Retry-After, WWW-Authenticate...) are ignored: nothing is stored, followed or retried.
fn parse_head(raw: &[u8]) -> Result<Head, Fail> {
    let text = std::str::from_utf8(raw).map_err(|_| Fail::Violation)?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.strip_prefix("HTTP/1.1 "))
        .filter(|s| s.len() == 3 || s.as_bytes().get(3) == Some(&b' '))
        .and_then(|s| s.get(..3))
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(Fail::Violation)?;
    let mut head = Head {
        status,
        media: None,
        length: None,
        chunked: false,
    };
    for line in lines.take_while(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').ok_or(Fail::Violation)?;
        if name.is_empty() || name.bytes().any(|b| b <= b' ' || b == 0x7f) {
            return Err(Fail::Violation);
        }
        let value = value.trim_matches([' ', '\t']);
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                if head.length.is_some()
                    || value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(Fail::Violation);
                }
                head.length = Some(value.parse().map_err(|_| Fail::Violation)?);
            }
            "transfer-encoding" => {
                if head.chunked || !value.eq_ignore_ascii_case("chunked") {
                    return Err(Fail::Violation);
                }
                head.chunked = true;
            }
            "content-encoding" if !value.eq_ignore_ascii_case("identity") => {
                return Err(Fail::Violation);
            }
            "content-type" => {
                if head.media.is_some() {
                    return Err(Fail::Violation);
                }
                let media = value.split(';').next().unwrap_or("").trim();
                head.media = Some(media.to_ascii_lowercase());
            }
            _ => {}
        }
    }
    if head.chunked && head.length.is_some() {
        return Err(Fail::Violation);
    }
    Ok(head)
}

enum Framing {
    Length(u64),
    Chunked { left: u64, last: bool },
    Close,
}

struct Body {
    framing: Framing,
}

impl Body {
    fn new(head: &Head) -> Self {
        Self {
            framing: match (head.length, head.chunked) {
                (Some(n), _) => Framing::Length(n),
                (None, true) => Framing::Chunked {
                    left: 0,
                    last: false,
                },
                (None, false) => Framing::Close,
            },
        }
    }

    /// The next piece of body bytes, or None at its end. Premature end of a framed body is an I/O failure.
    async fn next<S: AsyncRead + Unpin>(
        &mut self,
        wire: &mut Wire<S>,
    ) -> Result<Option<Vec<u8>>, Fail> {
        match &mut self.framing {
            Framing::Length(0) => Ok(None),
            Framing::Length(left) => {
                let piece = wire.take((*left).min(8192) as usize).await?;
                *left -= piece.len() as u64;
                Ok(Some(piece))
            }
            Framing::Close => match wire.take(8192).await {
                Ok(piece) => Ok(Some(piece)),
                // End of the connection is the end of a close-delimited body.
                Err(Fail::Io) => Ok(None),
                Err(other) => Err(other),
            },
            Framing::Chunked { left, last } => {
                if *last {
                    return Ok(None);
                }
                if *left == 0 {
                    let size = wire.crlf_line(64).await?;
                    let size = std::str::from_utf8(&size)
                        .ok()
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 8
                                && s.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                        .and_then(|s| u64::from_str_radix(s, 16).ok())
                        .ok_or(Fail::Violation)?;
                    if size == 0 {
                        // The last chunk ends the body; trailers are never read.
                        *last = true;
                        return Ok(None);
                    }
                    *left = size;
                }
                let piece = wire.take((*left).min(8192) as usize).await?;
                *left -= piece.len() as u64;
                if *left == 0 && !wire.crlf_line(0).await?.is_empty() {
                    return Err(Fail::Violation);
                }
                Ok(Some(piece))
            }
        }
    }

    /// The whole body, at most `cap` bytes; a declared length over the cap is refused before any byte is read.
    async fn collect<S: AsyncRead + Unpin>(
        &mut self,
        wire: &mut Wire<S>,
        cap: usize,
    ) -> Result<Vec<u8>, Fail> {
        if matches!(self.framing, Framing::Length(n) if n > cap as u64) {
            return Err(Fail::Limit);
        }
        let mut all = Vec::new();
        while let Some(piece) = self.next(wire).await? {
            if all.len() + piece.len() > cap {
                return Err(Fail::Limit);
            }
            all.extend_from_slice(&piece);
        }
        if all.is_empty() {
            return Err(Fail::Violation);
        }
        Ok(all)
    }
}

/// Server-sent events: only `data` fields count; `id`, `event`, `retry` and comments are discarded. An event is
/// its data lines joined by LF, and an event with no data is not dispatched; one event is at most [`LINE_CAP`] bytes.
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    has_data: bool,
    after_cr: bool,
}

impl Sse {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, Fail> {
        let mut events = Vec::new();
        for &b in bytes {
            if b == b'\n' && self.after_cr {
                self.after_cr = false;
                continue;
            }
            self.after_cr = b == b'\r';
            if b != b'\n' && b != b'\r' {
                self.line.push(b);
                // Room for the field name and one space; the event's own data is capped below.
                if self.line.len() > LINE_CAP + 6 {
                    return Err(Fail::Limit);
                }
                continue;
            }
            let line = std::mem::take(&mut self.line);
            if line.is_empty() {
                self.has_data = false;
                let data = std::mem::take(&mut self.data);
                if !data.is_empty() {
                    events.push(data);
                }
                continue;
            }
            let (field, value) = match line.iter().position(|&c| c == b':') {
                Some(i) => (&line[..i], &line[i + 1..]),
                None => (&line[..], &line[line.len()..]),
            };
            if field == b"data" {
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.has_data = true;
                self.data
                    .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                if self.data.len() > LINE_CAP {
                    return Err(Fail::Limit);
                }
            }
        }
        Ok(events)
    }
}

/// The production dial: the exact host's resolved addresses in order (at most four), TCP then TLS 1.3 to the exact
/// name. No proxy, no environment, no redirect. A TCP failure moves to the next address; a TLS failure ends it.
async fn dial_learn() -> io::Result<Box<dyn Stream>> {
    let addrs = tokio::task::spawn_blocking(|| {
        (HOST, PORT)
            .to_socket_addrs()
            .map(|a| a.take(MAX_ADDRESSES).collect::<Vec<_>>())
    })
    .await
    .map_err(io::Error::other)??;
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    let mut tcp = None;
    for addr in addrs {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last = e,
        }
    }
    let tcp = tcp.ok_or(last)?;
    let name = rustls::pki_types::ServerName::try_from(HOST)
        .map_err(io::Error::other)?
        .to_owned();
    let tls = tokio_rustls::TlsConnector::from(tls_config()?)
        .connect(name, tcp)
        .await?;
    Ok(Box::new(tls))
}

/// The crypto provider. Its constructor is deprecated for lacking post-quantum key exchange, which this fixed
/// read-only peer does not require; the builder below pins the protocol version and verification itself.
#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// The roots `tls_config` trusts: the locked webpki-roots anchors.
pub(crate) fn root_store() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots
}

/// TLS 1.3 only, the pinned root set, the compiled name, no client authentication, no ALPN, no resumption and no
/// early data.
pub(crate) fn tls_config() -> io::Result<Arc<rustls::ClientConfig>> {
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(root_store())
        .with_no_client_auth();
    config.resumption = rustls::client::Resumption::disabled();
    config.alpn_protocols = Vec::new();
    config.enable_early_data = false;
    config.enable_sni = true;
    Ok(Arc::new(config))
}

/// A scripted peer behind the same seam the production connector uses, for this module's tests and the downstream's.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::time::Duration;

    use tokio::io::{DuplexStream, duplex};

    use super::*;

    pub(crate) enum Script {
        /// Reads the whole request, writes these bytes, closes.
        Reply(Vec<u8>),
        /// Reads the whole request, writes these bytes, then holds the connection until the client drops it.
        Hold(Vec<u8>),
        /// Reads the whole request and answers with the bytes this builds from the request body (its JSON).
        Answer(Box<dyn FnOnce(Value) -> Vec<u8> + Send>),
        /// Reads the whole request and closes with nothing.
        Close,
        /// The dial itself fails.
        Refuse,
    }

    pub(crate) struct Server {
        /// The raw bytes of every request, in order.
        pub(crate) log: Arc<Mutex<Vec<Vec<u8>>>>,
        pub(crate) dials: Arc<AtomicUsize>,
        /// Held connections the client has dropped.
        pub(crate) dropped: Arc<AtomicUsize>,
    }

    pub(crate) fn scripted(script: Vec<Script>) -> (Connector, Server) {
        scripted_with(script, 64 * 1024)
    }

    /// Like [`scripted`], with the in-memory pipe of each connection holding `capacity` bytes: with 1, every read of
    /// the Gateway sees at most one byte, so a read boundary falls inside every token of a reply.
    pub(crate) fn scripted_with(script: Vec<Script>, capacity: usize) -> (Connector, Server) {
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        let server = Server {
            log: Arc::default(),
            dials: Arc::default(),
            dropped: Arc::default(),
        };
        let (log, dials, dropped) = (
            server.log.clone(),
            server.dials.clone(),
            server.dropped.clone(),
        );
        let connector = Connector::new(move || {
            dials.fetch_add(1, Ordering::SeqCst);
            let step = script.lock().unwrap().pop_front();
            let (log, dropped) = (log.clone(), dropped.clone());
            async move {
                match step {
                    None | Some(Script::Refuse) => Err(io::ErrorKind::ConnectionRefused.into()),
                    Some(step) => {
                        let (client, io) = duplex(capacity);
                        tokio::spawn(serve(io, step, log, dropped));
                        Ok(Box::new(client) as Box<dyn Stream>)
                    }
                }
            }
        });
        (connector, server)
    }

    fn head_len(raw: &[u8]) -> usize {
        raw.windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(0, |i| i + 4)
    }

    /// A 200 JSON reply to the request it answers: `result` under the request's own id.
    pub(crate) fn answer(result: Value) -> Script {
        Script::Answer(Box::new(move |req| {
            let body = serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "result": result})
                .to_string();
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes()
        }))
    }

    /// An event stream: each of `before` as its own event, then the result under the request's own id.
    pub(crate) fn answer_stream(before: Vec<Value>, result: Value) -> Script {
        Script::Answer(Box::new(move |req| {
            let mut body = String::new();
            for event in before {
                body.push_str(&format!("data: {event}\n\n"));
            }
            let reply = serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "result": result});
            body.push_str(&format!("data: {reply}\n\n"));
            format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{body}").into_bytes()
        }))
    }

    /// A JSON-RPC error under the request's own id, with the given HTTP status line.
    pub(crate) fn answer_error(status: &str, error: Value) -> Script {
        let status = status.to_owned();
        Script::Answer(Box::new(move |req| {
            let body =
                serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "error": error}).to_string();
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes()
        }))
    }

    async fn serve(
        mut io: DuplexStream,
        step: Script,
        log: Arc<Mutex<Vec<Vec<u8>>>>,
        dropped: Arc<AtomicUsize>,
    ) {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..i]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                break i + 4 + len;
            }
            match io.read(&mut chunk).await {
                Ok(n) if n > 0 => raw.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        };
        while raw.len() < end {
            match io.read(&mut chunk).await {
                Ok(n) if n > 0 => raw.extend_from_slice(&chunk[..n]),
                _ => return,
            }
        }
        log.lock().unwrap().push(raw.clone());
        match step {
            Script::Answer(build) => {
                let body = serde_json::from_slice(&raw[head_len(&raw)..]).unwrap_or(Value::Null);
                let _ = io.write_all(&build(body)).await;
                let _ = io.shutdown().await;
            }
            Script::Reply(bytes) => {
                let _ = io.write_all(&bytes).await;
                let _ = io.shutdown().await;
            }
            Script::Hold(bytes) => {
                let _ = io.write_all(&bytes).await;
                while matches!(io.read(&mut chunk).await, Ok(n) if n > 0) {}
                dropped.fetch_add(1, Ordering::SeqCst);
            }
            Script::Close | Script::Refuse => {}
        }
    }

    /// What the transport reported, in order, as text.
    pub(crate) struct Recorder {
        events: Mutex<Vec<String>>,
        closed: watch::Sender<Option<SynthClose>>,
        count: watch::Sender<usize>,
        /// Makes `started` answer false, as the guard does for a request nobody waits for.
        pub(crate) refuse: std::sync::atomic::AtomicBool,
    }

    impl Recorder {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::default(),
                closed: watch::channel(None).0,
                count: watch::channel(0).0,
                refuse: Default::default(),
            })
        }

        fn push(&self, event: String) {
            let mut events = self.events.lock().unwrap();
            events.push(event);
            self.count.send_replace(events.len());
        }

        pub(crate) fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }

        /// Waits until `n` events were reported.
        pub(crate) async fn wait(&self, n: usize) {
            let mut rx = self.count.subscribe();
            let _ = tokio::time::timeout(Duration::from_secs(30), rx.wait_for(|c| *c >= n)).await;
        }
    }

    impl Report for Recorder {
        fn started(&self, key: &str) -> bool {
            self.push(format!("started {key}"));
            !self.refuse.load(Ordering::SeqCst)
        }
        fn failed(&self, key: &str) {
            self.push(format!("failed {key}"));
        }
        fn limit(&self, key: &str) {
            self.push(format!("limit {key}"));
        }
        fn close(&self, why: SynthClose) {
            if self
                .closed
                .send_if_modified(|c| c.is_none() && c.replace(why).is_none())
            {
                self.push(format!("close {why:?}"));
            }
        }
        fn watch(&self) -> watch::Receiver<Option<SynthClose>> {
            self.closed.subscribe()
        }
        fn lost<'a>(&'a self, _key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(std::future::pending())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use tokio::time::timeout;

    use super::testing::{Recorder, Script, Server, scripted_with};
    use super::*;
    use crate::broker::{LEARN_QUERY, LEARN_URLS};

    type Reader = BufReader<Box<dyn AsyncRead + Send + Unpin>>;

    struct Rig {
        writer: Box<dyn AsyncWrite + Send + Unpin>,
        reader: Reader,
        rec: Arc<Recorder>,
        server: Server,
    }

    fn rig(script: Vec<Script>) -> Rig {
        rig_with(script, 64 * 1024)
    }

    fn rig_with(script: Vec<Script>, capacity: usize) -> Rig {
        let (connector, server) = scripted_with(script, capacity);
        let rec = Recorder::new();
        let (reader, writer) = spawn(rec.clone(), connector);
        Rig {
            writer,
            reader: BufReader::new(reader),
            rec,
            server,
        }
    }

    impl Rig {
        async fn send(&mut self, line: &str) {
            self.writer.write_all(line.as_bytes()).await.unwrap();
            self.writer.write_all(b"\n").await.unwrap();
            self.writer.flush().await.unwrap();
        }

        /// The next line the peer hands the guard, or None at end of input or after five (paused) seconds.
        async fn line(&mut self) -> Option<String> {
            next_line(&mut self.reader).await
        }

        fn requests(&self) -> Vec<String> {
            let log = self.server.log.lock().unwrap();
            log.iter()
                .map(|r| String::from_utf8_lossy(r).into_owned())
                .collect()
        }

        fn dials(&self) -> usize {
            self.server.dials.load(Ordering::SeqCst)
        }
    }

    async fn next_line(reader: &mut Reader) -> Option<String> {
        let mut line = String::new();
        match timeout(Duration::from_secs(5), reader.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 => Some(line),
            _ => None,
        }
    }

    fn call(id: u64) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"microsoft_docs_search","arguments":{{"query":"{LEARN_QUERY}"}}}}}}"#
        )
    }

    fn fetch(id: u64, url: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"microsoft_docs_fetch","arguments":{{"url":"{url}"}}}}}}"#
        )
    }

    fn list(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/list"}}"#)
    }

    fn discover(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"server/discover"}}"#)
    }

    fn cancel(id: u64) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
        )
    }

    fn result(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"tools":[]}}}}"#)
    }

    fn http(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\n");
        for h in headers {
            out.push_str(h);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        let mut out = out.into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn json_reply(body: &str) -> Vec<u8> {
        let len = format!("Content-Length: {}", body.len());
        http(
            "200 OK",
            &["Content-Type: application/json", &len],
            body.as_bytes(),
        )
    }

    fn sse_reply(events: &str) -> Vec<u8> {
        http(
            "200 OK",
            &["Content-Type: text/event-stream"],
            events.as_bytes(),
        )
    }

    fn close_events(rig: &Rig) -> Vec<String> {
        rig.rec.events()
    }

    #[tokio::test(start_paused = true)]
    async fn the_request_is_the_closed_head_and_the_released_line() {
        let mut rig = rig(vec![
            Script::Reply(json_reply(&result(1))),
            Script::Reply(json_reply(&result(2))),
            Script::Reply(json_reply(&result(3))),
        ]);
        for (id, line) in [(1, discover(1)), (2, list(2)), (3, call(3))] {
            rig.send(&line).await;
            assert_eq!(rig.line().await, Some(format!("{}\n", result(id))));
        }
        let head = |method: &str, name: Option<&str>, body: &str| {
            let name = name
                .map(|n| format!("Mcp-Name: {n}\r\n"))
                .unwrap_or_default();
            format!(
                "POST /api/mcp HTTP/1.1\r\nHost: learn.microsoft.com\r\nContent-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\nAccept-Encoding: identity\r\n\
                 Connection: close\r\nContent-Length: {}\r\nMCP-Protocol-Version: 2026-07-28\r\n\
                 Mcp-Method: {method}\r\n{name}\r\n{body}",
                body.len()
            )
        };
        assert_eq!(
            rig.requests(),
            [
                head("server/discover", None, &discover(1)),
                head("tools/list", None, &list(2)),
                head("tools/call", Some("microsoft_docs_search"), &call(3)),
            ]
        );
        assert_eq!(rig.rec.events(), ["started 1", "started 2", "started 3"]);
        assert_eq!(rig.dials(), 3, "one fresh connection per request");
    }

    #[tokio::test(start_paused = true)]
    async fn every_compiled_tuple_is_admitted_with_its_own_tool_name() {
        let mut rig = rig(vec![
            Script::Reply(json_reply(&result(1))),
            Script::Reply(json_reply(&result(2))),
            Script::Reply(json_reply(&result(3))),
            Script::Reply(json_reply(&result(4))),
        ]);
        rig.send(&call(1)).await;
        for (i, url) in LEARN_URLS.iter().enumerate() {
            assert!(rig.line().await.is_some());
            rig.send(&fetch(i as u64 + 2, url)).await;
        }
        assert!(rig.line().await.is_some());
        let names: Vec<_> = rig
            .requests()
            .iter()
            .map(|r| {
                r.lines()
                    .find(|l| l.starts_with("Mcp-Name"))
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            names,
            [
                "Mcp-Name: microsoft_docs_search",
                "Mcp-Name: microsoft_docs_fetch",
                "Mcp-Name: microsoft_docs_fetch",
                "Mcp-Name: microsoft_docs_fetch"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_pretty_printed_json_reply_becomes_one_line_with_spaces() {
        let body = "{\r\n  \"jsonrpc\": \"2.0\",\r\n  \"id\": 1,\r\n  \"result\": {}\n}";
        let mut rig = rig(vec![Script::Reply(json_reply(body))]);
        rig.send(&list(1)).await;
        assert_eq!(
            rig.line().await,
            Some("{    \"jsonrpc\": \"2.0\",    \"id\": 1,    \"result\": {} }\n".to_owned())
        );
        assert_eq!(
            rig.line().await,
            None,
            "a reply is never split into several lines"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_chunked_json_reply_is_reassembled() {
        let body = result(1);
        let (a, b) = body.split_at(10);
        let chunked = format!("{:x}\r\n{a}\r\n{:x}\r\n{b}\r\n0\r\n\r\n", a.len(), b.len());
        let mut rig = rig(vec![Script::Reply(http(
            "200 OK",
            &[
                "Content-Type: application/json; charset=utf-8",
                "Transfer-Encoding: chunked",
            ],
            chunked.as_bytes(),
        ))]);
        rig.send(&list(1)).await;
        assert_eq!(rig.line().await, Some(format!("{body}\n")));
    }

    #[tokio::test(start_paused = true)]
    async fn an_event_stream_hands_notifications_then_the_reply_and_stops() {
        let note = r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}"#;
        let events = format!(
            ": comment\r\nid: 9\r\nevent: message\r\nretry: 5\r\n\r\ndata: {note}\r\n\r\n\
             data: {{\"jsonrpc\":\"2.0\",\r\ndata: \"id\":1,\r\ndata: \"result\":{{}}}}\r\n\r\n\
             data: {}\r\n\r\n",
            result(1)
        );
        let mut rig = rig(vec![Script::Reply(sse_reply(&events))]);
        rig.send(&list(1)).await;
        assert_eq!(rig.line().await, Some(format!("{note}\n")));
        assert_eq!(
            rig.line().await,
            Some("{\"jsonrpc\":\"2.0\", \"id\":1, \"result\":{}}\n".to_owned())
        );
        assert_eq!(
            rig.line().await,
            None,
            "bytes after the matching reply are never handed over"
        );
        assert_eq!(rig.rec.events(), ["started 1"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_status_with_a_matching_jsonrpc_error_is_the_reply() {
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"m","data":{"supported":["2026-07-28"]}}}"#;
        let len = format!("Content-Length: {}", body.len());
        let mut rig = rig(vec![Script::Reply(http(
            "400 Bad Request",
            &[
                "Content-Type: application/json",
                &len,
                "Set-Cookie: a=b",
                "Retry-After: 1",
            ],
            body.as_bytes(),
        ))]);
        rig.send(&discover(1)).await;
        assert_eq!(rig.line().await, Some(format!("{body}\n")));
        assert_eq!(
            rig.rec.events(),
            ["started 1"],
            "no latch, no retry, nothing stored"
        );
        assert_eq!(rig.dials(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn violations_latch_the_binding_and_nothing_follows() {
        let json = |extra: &[&str], body: &str| {
            let len = format!("Content-Length: {}", body.len());
            let mut headers = vec!["Content-Type: application/json", len.as_str()];
            headers.extend_from_slice(extra);
            http("200 OK", &headers, body.as_bytes())
        };
        let server_request = format!(
            "data: {{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"sampling/createMessage\"}}\r\n\r\ndata: {}\r\n\r\n",
            result(1)
        );
        let replies: Vec<(&str, Vec<u8>)> = vec![
            (
                "301",
                http(
                    "301 Moved Permanently",
                    &["Location: https://example.test/", "Content-Length: 0"],
                    b"",
                ),
            ),
            (
                "307",
                http(
                    "307 Temporary Redirect",
                    &["Location: /x", "Content-Length: 0"],
                    b"",
                ),
            ),
            (
                "308",
                http(
                    "308 Permanent Redirect",
                    &["Location: /x", "Content-Length: 0"],
                    b"",
                ),
            ),
            ("100", http("100 Continue", &[], b"")),
            ("gzip", json(&["Content-Encoding: gzip"], &result(1))),
            (
                "html",
                http(
                    "200 OK",
                    &["Content-Type: text/html", "Content-Length: 2"],
                    b"{}",
                ),
            ),
            ("no type", http("200 OK", &["Content-Length: 2"], b"{}")),
            ("foreign id", json(&[], &result(2))),
            (
                "notification only",
                json(&[], r#"{"jsonrpc":"2.0","method":"notifications/x"}"#),
            ),
            ("server request", sse_reply(&server_request)),
            (
                "close-delimited json",
                http(
                    "200 OK",
                    &["Content-Type: application/json"],
                    result(1).as_bytes(),
                ),
            ),
            (
                "404 html",
                http(
                    "404 Not Found",
                    &["Content-Type: text/html", "Content-Length: 5"],
                    b"<h1>x",
                ),
            ),
            (
                "401",
                http(
                    "401 Unauthorized",
                    &["WWW-Authenticate: Bearer", "Content-Length: 0"],
                    b"",
                ),
            ),
            (
                "429",
                http(
                    "429 Too Many Requests",
                    &["Retry-After: 1", "Content-Length: 0"],
                    b"",
                ),
            ),
            (
                "503",
                http("503 Service Unavailable", &["Content-Length: 0"], b""),
            ),
            ("202", http("202 Accepted", &["Content-Length: 0"], b"")),
            (
                "http 1.0",
                b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
                    .to_vec(),
            ),
            (
                "two framings",
                http(
                    "200 OK",
                    &[
                        "Content-Type: application/json",
                        "Content-Length: 2",
                        "Transfer-Encoding: chunked",
                    ],
                    b"{}",
                ),
            ),
            (
                "two lengths",
                http(
                    "200 OK",
                    &[
                        "Content-Type: application/json",
                        "Content-Length: 2",
                        "Content-Length: 2",
                    ],
                    b"{}",
                ),
            ),
            (
                "bad chunk size",
                http(
                    "200 OK",
                    &[
                        "Content-Type: application/json",
                        "Transfer-Encoding: chunked",
                    ],
                    b"zz\r\n{}\r\n0\r\n\r\n",
                ),
            ),
            ("error body of another id", {
                let body = r#"{"jsonrpc":"2.0","id":9,"error":{"code":-1,"message":"m"}}"#;
                let len = format!("Content-Length: {}", body.len());
                http("500 Internal Server Error", &[&len], body.as_bytes())
            }),
        ];
        for (name, reply) in replies {
            let mut rig = rig(vec![Script::Reply(reply)]);
            rig.send(&list(1)).await;
            assert_eq!(rig.line().await, None, "{name}: nothing reaches the guard");
            assert_eq!(
                close_events(&rig),
                ["started 1", "close Transport"],
                "{name}"
            );
            assert_eq!(rig.dials(), 1, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_priming_event_before_the_reply_changes_nothing() {
        let events = format!(
            "id: 1\r\nretry: 5\r\ndata:\r\n\r\nid: 2\r\n\r\ndata\r\n\r\ndata: {}\r\n\r\n",
            result(1)
        );
        let mut rig = rig(vec![
            Script::Reply(sse_reply(&events)),
            Script::Reply(json_reply(&result(2))),
        ]);
        rig.send(&list(1)).await;
        assert_eq!(
            rig.line().await,
            Some(format!("{}\n", result(1))),
            "only the reply is handed over"
        );
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events(), ["started 1"], "the binding stays open");
        rig.send(&list(2)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(2))));
        assert_eq!(rig.dials(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_json_body_that_does_not_parse_is_a_violation_and_never_repaired() {
        let bodies: [(&str, Vec<u8>); 2] = [
            (
                "raw LF inside a string",
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"a\":\"x\ny\"}}".to_vec(),
            ),
            (
                "invalid UTF-8",
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"a\":\"\xff\"}}".to_vec(),
            ),
        ];
        for (name, body) in bodies {
            let len = format!("Content-Length: {}", body.len());
            let mut rig = rig(vec![Script::Reply(http(
                "200 OK",
                &["Content-Type: application/json", &len],
                &body,
            ))]);
            rig.send(&list(1)).await;
            assert_eq!(rig.line().await, None, "{name}: nothing reaches the guard");
            assert_eq!(
                close_events(&rig),
                ["started 1", "close Transport"],
                "{name}"
            );
            assert_eq!(rig.dials(), 1, "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_event_split_inside_a_string_is_a_violation_and_never_repaired() {
        let events =
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"a\":\"x\r\ndata: y\"}}\r\n\r\n";
        let mut rig = rig(vec![Script::Reply(sse_reply(events))]);
        rig.send(&list(1)).await;
        assert_eq!(rig.line().await, None, "nothing reaches the guard");
        assert_eq!(close_events(&rig), ["started 1", "close Transport"]);
        assert_eq!(rig.dials(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_connect_failure_ends_only_its_request_and_a_discover_failure_ends_the_binding() {
        let mut rig = rig(vec![Script::Refuse, Script::Reply(json_reply(&result(2)))]);
        rig.send(&list(1)).await;
        rig.rec.wait(1).await;
        assert_eq!(
            rig.rec.events(),
            ["failed 1"],
            "no byte was sent, so no start is reported"
        );
        rig.send(&list(2)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(2))));
        assert_eq!(rig.rec.events(), ["failed 1", "started 2"]);
        assert_eq!(rig.dials(), 2, "a later request opens a new connection");

        let mut rig = self::rig(vec![Script::Refuse]);
        rig.send(&discover(1)).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events(), ["close Transport"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_the_guard_no_longer_wants_is_never_written_and_the_peer_goes_on() {
        let mut rig = rig(vec![
            Script::Reply(json_reply(&result(1))),
            Script::Reply(json_reply(&result(2))),
        ]);
        rig.rec.refuse.store(true, Ordering::SeqCst);
        rig.send(&list(1)).await;
        rig.rec.wait(1).await;
        tokio::task::yield_now().await;
        assert!(rig.requests().is_empty(), "no byte was written");
        assert_eq!(rig.rec.events(), ["started 1"], "no failure, no close");
        rig.rec.refuse.store(false, Ordering::SeqCst);
        rig.send(&list(2)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(2))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reset_after_the_request_is_an_unknown_outcome_and_is_never_replayed() {
        let mut rig = rig(vec![Script::Close, Script::Reply(json_reply(&result(2)))]);
        rig.send(&call(1)).await;
        rig.rec.wait(2).await;
        assert_eq!(rig.rec.events(), ["started 1", "failed 1"]);
        assert_eq!(rig.dials(), 1, "one request, no second POST");
        assert_eq!(rig.requests().len(), 1);
        // The binding stays usable for a new, separately released request.
        rig.send(&list(2)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(2))));
    }

    #[tokio::test(start_paused = true)]
    async fn the_cancel_line_for_the_in_flight_request_is_the_abort_and_is_never_sent() {
        let mut rig = rig(vec![
            Script::Hold(Vec::new()),
            Script::Reply(json_reply(&result(4))),
        ]);
        rig.send(&list(1)).await;
        rig.rec.wait(1).await;
        // A cancel for another id is discarded; the request stays in flight.
        rig.send(&cancel(99)).await;
        tokio::task::yield_now().await;
        assert_eq!(rig.server.dropped.load(Ordering::SeqCst), 0);
        rig.send(&list(2)).await;
        rig.send(&cancel(2)).await;
        rig.send(&cancel(1)).await;
        // Bounded: the paused clock advances only when every task is idle.
        for _ in 0..1000 {
            if rig.server.dropped.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            rig.server.dropped.load(Ordering::SeqCst),
            1,
            "the connection was dropped once"
        );
        assert_eq!(
            rig.rec.events(),
            ["started 1"],
            "an abort is not a failure and not a latch"
        );
        assert_eq!(
            rig.requests().len(),
            1,
            "the queued request that was cancelled was never sent"
        );
        // A cancel with nothing in flight, then a new request on a new connection.
        rig.send(&cancel(1)).await;
        rig.send(&list(4)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(4))));
        let ids: Vec<_> = rig
            .requests()
            .iter()
            .map(|r| r.contains("\"id\":4"))
            .collect();
        assert_eq!(ids, [false, true], "no cancel was ever POSTed");
        assert_eq!(rig.rec.events(), ["started 1", "started 4"]);
    }

    #[tokio::test(start_paused = true)]
    async fn requests_run_one_at_a_time_in_order() {
        let mut rig = rig(vec![
            Script::Reply(json_reply(&result(1))),
            Script::Reply(json_reply(&result(2))),
            Script::Reply(json_reply(&result(3))),
        ]);
        for id in 1..=3 {
            rig.send(&list(id)).await;
        }
        for id in 1..=3 {
            assert_eq!(rig.line().await, Some(format!("{}\n", result(id))));
        }
        assert_eq!(rig.rec.events(), ["started 1", "started 2", "started 3"]);
    }

    #[tokio::test(start_paused = true)]
    async fn lines_the_broker_never_releases_are_never_sent_and_latch_the_binding() {
        let url = LEARN_URLS[0];
        let lines = [
            ("other method", r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#.to_owned()),
            ("initialize", r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_owned()),
            ("ping", r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_owned()),
            ("other tool", r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"microsoft_code_sample_search","arguments":{"query":"System.Byte.MaxValue Field"}}}"#.to_owned()),
            ("other query", call(1).replace(LEARN_QUERY, "something else")),
            ("extra argument", call(1).replace(r#"{"query""#, r#"{"limit":1,"query""#)),
            ("no arguments", r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"microsoft_docs_search"}}"#.to_owned()),
            ("arguments not an object", r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"microsoft_docs_search","arguments":[]}}"#.to_owned()),
            ("other url", fetch(1, &format!("{url}#x"))),
            ("other host", fetch(1, &url.replace("learn.microsoft.com", "example.com"))),
            ("search value as url", fetch(1, LEARN_QUERY)),
            ("initialized", r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned()),
            ("progress", r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#.to_owned()),
            ("cancel without id", r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{}}"#.to_owned()),
            ("a response", r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_owned()),
            ("null id", r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#.to_owned()),
            ("no version", r#"{"id":1,"method":"tools/list"}"#.to_owned()),
            ("not json", "not json".to_owned()),
            ("array", "[]".to_owned()),
        ];
        for (name, line) in lines {
            let mut rig = rig(vec![Script::Reply(json_reply(&result(1)))]);
            rig.send(&line).await;
            assert_eq!(rig.line().await, None, "{name}");
            assert_eq!(rig.rec.events(), ["close Transport"], "{name}");
            assert_eq!(
                rig.dials(),
                0,
                "{name}: nothing was dialed, so nothing was sent"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_discover_is_refused_before_any_byte() {
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"m","data":{"supported":["2026-07-28"]}}}"#;
        let len = format!("Content-Length: {}", body.len());
        let mut rig = rig(vec![
            Script::Reply(http(
                "400 Bad Request",
                &["Content-Type: application/json", &len],
                body.as_bytes(),
            )),
            Script::Reply(json_reply(&result(2))),
        ]);
        rig.send(&discover(1)).await;
        assert!(rig.line().await.is_some());
        rig.send(&discover(2)).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events(), ["started 1", "close Negotiation"]);
        assert_eq!(rig.dials(), 1);
        assert_eq!(rig.requests().len(), 1);
    }

    /// A JSON object of exactly `len` bytes, a valid reply for `id`.
    fn padded_reply(id: u64, len: usize) -> String {
        let base = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"p":""}}}}"#);
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"p":"{}"}}}}"#,
            "a".repeat(len - base.len())
        );
        assert_eq!(body.len(), len);
        body
    }

    /// Every reply that passes, replayed with one byte per read: where the reads end must not decide the outcome (a
    /// CRLF, a chunk size, a head or an SSE terminator split across reads).
    #[tokio::test(start_paused = true)]
    async fn every_passing_reply_is_the_same_when_read_one_byte_at_a_time() {
        let chunked = |parts: &[&str]| {
            let mut body = String::new();
            for p in parts {
                body.push_str(&format!("{:x}\r\n{p}\r\n", p.len()));
            }
            body.push_str("0\r\n\r\n");
            http(
                "200 OK",
                &[
                    "Content-Type: application/json; charset=utf-8",
                    "Transfer-Encoding: chunked",
                ],
                body.as_bytes(),
            )
        };
        let note = r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}"#;
        let error = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"m","data":{"supported":["2026-07-28"]}}}"#;
        let error_len = format!("Content-Length: {}", error.len());
        let pretty = "{\r\n  \"jsonrpc\": \"2.0\",\r\n  \"id\": 1,\r\n  \"result\": {}\n}";
        let body = result(1);
        let (a, b) = body.split_at(10);
        let at_cap_head = {
            let len = format!("Content-Length: {}", body.len());
            let fixed = http(
                "200 OK",
                &["Content-Type: application/json", &len, "X-Pad: "],
                b"",
            )
            .len();
            let pad = format!("X-Pad: {}", "p".repeat(HEAD_CAP - fixed));
            http(
                "200 OK",
                &["Content-Type: application/json", &len, &pad],
                body.as_bytes(),
            )
        };
        let at_cap_error = {
            let base = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":""}}"#;
            let body = format!(
                r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-1,"message":"{}"}}}}"#,
                "m".repeat(ERROR_BODY_CAP - base.len())
            );
            let len = format!("Content-Length: {}", body.len());
            http("500 Internal Server Error", &[&len], body.as_bytes())
        };
        let replies: Vec<(&str, Vec<u8>)> = vec![
            ("json", json_reply(&body)),
            ("pretty json", json_reply(pretty)),
            ("chunked", chunked(&[a, b])),
            (
                "chunked, one byte chunks",
                chunked(&body.split("").filter(|s| !s.is_empty()).collect::<Vec<_>>()),
            ),
            (
                "sse crlf",
                sse_reply(&format!("data: {note}\r\n\r\ndata: {body}\r\n\r\n")),
            ),
            (
                "sse lf",
                sse_reply(&format!(": c\nid: 1\n\ndata: {note}\n\ndata: {body}\n\n")),
            ),
            (
                "sse cr",
                sse_reply(&format!("data: {note}\r\rdata: {body}\r\r")),
            ),
            (
                "sse split data lines",
                sse_reply(
                    "data: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":1,\r\ndata: \"result\":{}}\r\n\r\n",
                ),
            ),
            (
                "error status",
                http(
                    "400 Bad Request",
                    &[
                        "Content-Type: application/json",
                        &error_len,
                        "Set-Cookie: a=b",
                    ],
                    error.as_bytes(),
                ),
            ),
            ("head at its cap", at_cap_head),
            ("error body at its cap", at_cap_error),
            // The LINE_CAP-sized JSON and SSE replies are covered whole by the raw-cap test; read size does not change a cap.
        ];
        for (name, reply) in replies {
            let mut seen = Vec::new();
            for capacity in [64 * 1024, 1] {
                let mut rig = rig_with(vec![Script::Reply(reply.clone())], capacity);
                rig.send(&list(1)).await;
                let mut lines = Vec::new();
                while let Some(line) = rig.line().await {
                    lines.push(line);
                }
                seen.push((lines, rig.rec.events()));
            }
            assert!(
                !seen[0].0.is_empty(),
                "{name}: the whole-reply read hands a line"
            );
            assert_eq!(seen[0].1, ["started 1"], "{name}");
            assert_eq!(seen[0], seen[1], "{name}: one byte per read");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn each_raw_cap_passes_at_its_size_and_is_a_limit_one_over() {
        // JSON body: LINE_CAP passes, one more byte is a limit.
        for (extra, passes) in [(0, true), (1, false)] {
            let body = padded_reply(1, LINE_CAP + extra);
            let mut rig = rig(vec![Script::Reply(json_reply(&body))]);
            rig.send(&list(1)).await;
            if passes {
                assert_eq!(rig.line().await.map(|l| l.len()), Some(LINE_CAP + 1));
                assert_eq!(rig.rec.events(), ["started 1"]);
            } else {
                assert_eq!(rig.line().await, None);
                assert_eq!(
                    rig.rec.events(),
                    ["started 1", "limit 1", "close Transport"]
                );
            }
        }
        // One SSE event: its data is capped the same way.
        for (extra, passes) in [(0, true), (1, false)] {
            let body = padded_reply(1, LINE_CAP + extra);
            let mut rig = rig(vec![Script::Reply(sse_reply(&format!("data: {body}\n\n")))]);
            rig.send(&list(1)).await;
            if passes {
                assert_eq!(rig.line().await.map(|l| l.len()), Some(LINE_CAP + 1));
            } else {
                assert_eq!(rig.line().await, None);
                assert_eq!(
                    rig.rec.events(),
                    ["started 1", "limit 1", "close Transport"]
                );
            }
        }
        // Head: exactly 16 KiB passes, one more byte is a limit.
        for (extra, passes) in [(0, true), (1, false)] {
            let body = result(1);
            let fixed = http(
                "200 OK",
                &[
                    "Content-Type: application/json",
                    &format!("Content-Length: {}", body.len()),
                    "X-Pad: ",
                ],
                b"",
            )
            .len();
            let pad = "p".repeat(HEAD_CAP + extra - fixed);
            let pad = format!("X-Pad: {pad}");
            let len = format!("Content-Length: {}", body.len());
            let mut rig = rig(vec![Script::Reply(http(
                "200 OK",
                &["Content-Type: application/json", &len, &pad],
                body.as_bytes(),
            ))]);
            rig.send(&list(1)).await;
            if passes {
                assert!(rig.line().await.is_some(), "head at its cap");
            } else {
                assert_eq!(rig.line().await, None);
                assert_eq!(
                    rig.rec.events(),
                    ["started 1", "limit 1", "close Transport"]
                );
            }
        }
        // Error body: 64 KiB passes, one more byte is a limit.
        for (extra, passes) in [(0, true), (1, false)] {
            let body = {
                let base = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":""}}"#;
                format!(
                    r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":-1,"message":"{}"}}}}"#,
                    "m".repeat(ERROR_BODY_CAP + extra - base.len())
                )
            };
            assert_eq!(body.len(), ERROR_BODY_CAP + extra);
            let len = format!("Content-Length: {}", body.len());
            let mut rig = rig(vec![Script::Reply(http(
                "500 Internal Server Error",
                &[&len],
                body.as_bytes(),
            ))]);
            rig.send(&list(1)).await;
            if passes {
                assert!(rig.line().await.is_some(), "error body at its cap");
            } else {
                assert_eq!(rig.line().await, None);
                assert_eq!(
                    rig.rec.events(),
                    ["started 1", "limit 1", "close Transport"]
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_raw_total_per_request_is_capped_while_the_stream_flows() {
        // Notification events of 60 KiB each, past the raw total, with no reply: the Gateway stops reading.
        let note = |n: usize| {
            format!(
                r#"{{"jsonrpc":"2.0","method":"notifications/message","params":{{"n":{n},"p":"{}"}}}}"#,
                "a".repeat(60 * 1024)
            )
        };
        let events: String = (0..24).map(|n| format!("data: {}\n\n", note(n))).collect();
        let mut rig = rig(vec![Script::Reply(sse_reply(&events))]);
        rig.send(&list(1)).await;
        let mut lines = 0;
        while rig.line().await.is_some() {
            lines += 1;
        }
        assert!(
            lines > 10 && lines < 24,
            "read until the total cap: {lines}"
        );
        assert_eq!(
            rig.rec.events(),
            ["started 1", "limit 1", "close Transport"]
        );
    }

    fn client_hello() -> Vec<u8> {
        let name = rustls::pki_types::ServerName::try_from(HOST)
            .unwrap()
            .to_owned();
        let mut conn = rustls::ClientConnection::new(tls_config().unwrap(), name).unwrap();
        let mut bytes = Vec::new();
        while conn.wants_write() {
            conn.write_tls(&mut bytes).unwrap();
        }
        bytes
    }

    /// The extensions of a ClientHello record as (type, data).
    fn extensions(hello: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let u16at = |b: &[u8], i: usize| usize::from(u16::from_be_bytes([b[i], b[i + 1]]));
        assert_eq!(hello[0], 22, "a handshake record");
        let mut i = 5 + 4 + 2 + 32; // record header, handshake header, version, random
        i += 1 + usize::from(hello[i]); // session id
        i += 2 + u16at(hello, i); // cipher suites
        i += 1 + usize::from(hello[i]); // compression
        let end = i + 2 + u16at(hello, i);
        i += 2;
        let mut out = Vec::new();
        while i < end {
            let (kind, len) = (u16at(hello, i) as u16, u16at(hello, i + 2));
            out.push((kind, hello[i + 4..i + 4 + len].to_vec()));
            i += 4 + len;
        }
        out
    }

    #[test]
    fn the_tls_client_hello_is_tls13_only_with_the_compiled_name_and_nothing_resumable() {
        let hello = client_hello();
        let exts = extensions(&hello);
        let get = |kind: u16| {
            exts.iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, d)| d.clone())
        };
        // supported_versions: one entry, TLS 1.3.
        assert_eq!(get(43), Some(vec![2, 0x03, 0x04]));
        // server_name: exactly the compiled host.
        let expected: Vec<u8> = [
            &[0u8, (HOST.len() + 3) as u8, 0, 0, HOST.len() as u8][..],
            HOST.as_bytes(),
        ]
        .concat();
        assert_eq!(get(0), Some(expected));
        // No ALPN, no early data, no pre-shared key (no resumption), no session ticket request.
        for (kind, what) in [
            (16, "alpn"),
            (42, "early_data"),
            (41, "pre_shared_key"),
            (35, "session_ticket"),
        ] {
            assert_eq!(get(kind), None, "{what}");
        }
        // The configuration itself: early data off, SNI on, no ALPN, resumption disabled, no key log, no client
        // authentication.
        let config = tls_config().unwrap();
        assert!(!config.enable_early_data, "early data");
        assert!(config.enable_sni, "sni");
        assert!(config.alpn_protocols.is_empty(), "alpn");
        assert_eq!(
            format!("{:?}", config.resumption),
            format!("{:?}", rustls::client::Resumption::disabled()),
            "resumption"
        );
        assert!(!config.key_log.will_log("CLIENT_RANDOM"), "key log");
        assert!(!config.client_auth_cert_resolver.has_certs(), "client auth");
        // A drift detector of the locked webpki-roots crate: its count and hash are what the lock gave when this
        // test was written, not independently reviewed values.
        let roots = root_store().roots;
        let suite = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
        let hash = suite.tls13().unwrap().common.hash_provider;
        let mut all = Vec::new();
        for anchor in &roots {
            for part in [
                anchor.subject.as_ref(),
                anchor.subject_public_key_info.as_ref(),
                anchor
                    .name_constraints
                    .as_ref()
                    .map_or(&[][..], |n| n.as_ref()),
            ] {
                all.extend_from_slice(&(part.len() as u32).to_be_bytes());
                all.extend_from_slice(part);
            }
        }
        let digest: String = hash
            .hash(&all)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            (roots.len(), digest.as_str()),
            (PINNED_ROOTS, PINNED_ROOT_HASH)
        );
    }

    /// The root set of the locked webpki-roots as observed when this test was written: its count and a SHA-256 over
    /// each anchor's subject, public key info and name constraints (each length-prefixed). They detect a change of
    /// the locked crate; they are not reviewed values.
    const PINNED_ROOTS: usize = 112;
    const PINNED_ROOT_HASH: &str =
        "0038f823e42a733e48ab423dd30675452126f4a570c4c530f4f738620d2a6e15";
}

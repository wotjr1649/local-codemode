//! The peer of a registered HTTP server (p4-server-registry S6; m4-learn-readonly L4, L7).
//!
//! rmcp sees only the guard's pipes, as for synth. This module sits on the far end of those pipes: it reads the lines
//! the guard released and performs one HTTP/1.1 POST per line over a fresh connection to the entry's endpoint (TLS
//! for `https`, plain TCP to a loopback address for `http`), the open ones at the same time. It is not a decider: a line
//! outside the closed set (three methods, a call's tool name of the grammar, a cancellation) is a violation that
//! latches the binding and is never sent; the authority is the guard's single-use decision. It owns no deadline: the
//! guard's deadline and owed cancellation are what abort an operation, and a cancellation line for the in-flight
//! request is consumed here as that abort and never sent. Nothing in a request comes from line content except the
//! body, its method and a call's tool name.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, simplex,
};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{sleep, timeout};

use crate::downstream::Pipes;
use crate::guard::{Continue, LINE_CAP, PIPE_CAP, SynthClose, SynthState};
use crate::settings::{self, Secret};

/// The modern revision: the `MCP-Protocol-Version` header of a modern request carries it. A legacy link negotiates
/// one of three older ones through `initialize` (P4b S1).
const REVISION: &str = "2026-07-28";
const HEAD_CAP: usize = 16 * 1024;
const ERROR_BODY_CAP: usize = 64 * 1024;
/// Raw bytes read per request: head, framing, bodies and everything discarded.
const RAW_CAP: usize = 1024 * 1024 + HEAD_CAP + ERROR_BODY_CAP;
const MAX_ADDRESSES: usize = 4;
/// How long a connection attempt is given before the next address starts beside it (S1).
const NEXT_ADDRESS: Duration = Duration::from_millis(250);
/// More open requests than the guard could ever release at once: a peer that exceeds it is not the guard.
const OPEN_CAP: usize = 1024;

/// A connected byte stream: TLS or loopback TCP in production, an in-memory pipe in tests.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

type Dial = Pin<Box<dyn Future<Output = io::Result<Box<dyn Stream>>> + Send>>;

/// The endpoint of a registered HTTP server (S6): where each POST connects and what its head names. The URL, query
/// included, and the header values are values (S4): this type has no `Debug` or `Display`, and they are written
/// only into a request's head.
pub(crate) struct Endpoint {
    tls: bool,
    /// As the URL writes it: a DNS name, or for `http` one of the loopback names (`[::1]` in its brackets).
    host: String,
    port: u16,
    /// The path and the optional `?query`.
    target: String,
    /// The entry's resolved headers in lower-cased name order.
    headers: Vec<(String, Secret)>,
}

impl Endpoint {
    /// The endpoint of a registered entry: its URL, which the registry validated at load (S6), and its headers. None
    /// for a URL that does not split into the S6 parts, an `http` host other than the loopback names, or a header
    /// whose reference did not resolve (S4).
    pub(crate) fn new(url: &Secret, headers: &[(String, settings::Value)]) -> Option<Self> {
        let url = url.expose();
        let (tls, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
            (Some(rest), _) => (true, rest),
            (_, Some(rest)) => (false, rest),
            _ => return None,
        };
        let (authority, target) = rest.split_at(rest.find('/')?);
        // The port follows the last `:` that is not inside an IPv6 literal's brackets.
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, Some(port)),
            _ => (authority, None),
        };
        let port = match port {
            Some(port) => port.parse::<u16>().ok().filter(|p| *p != 0)?,
            None if tls => 443,
            None => 80,
        };
        if host.is_empty() || (!tls && !["127.0.0.1", "[::1]", "localhost"].contains(&host)) {
            return None;
        }
        let mut headers = headers
            .iter()
            .map(|(name, value)| match value {
                settings::Value::Literal(value) => Some((name.clone(), value.clone())),
                settings::Value::Ref(_) => None,
            })
            .collect::<Option<Vec<_>>>()?;
        headers.sort_by_key(|(name, _)| name.to_ascii_lowercase());
        Some(Self {
            tls,
            host: host.to_owned(),
            port,
            target: target.to_owned(),
            headers,
        })
    }

    /// The `Host` value: the host, with `:port` when the port is not the scheme's default.
    fn authority(&self) -> String {
        if self.port == if self.tls { 443 } else { 80 } {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// How a fresh connection is made. The production one is crate-private and chosen by `Downstream` for a registered
/// HTTP entry; anything else is a caller-supplied stand-in behind the same guard.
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

    /// The production connector of a registered HTTP server: each dial resolves and connects to `endpoint` (S6).
    pub(crate) fn to(endpoint: Arc<Endpoint>) -> Self {
        Self::new(move || dial(endpoint.clone(), system_resolve))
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
    /// A size cap ended this one work request with `bytes` of its reply read; the link stays open.
    fn refused(&self, key: &str, bytes: usize);
    fn close(&self, why: SynthClose);
    fn watch(&self) -> watch::Receiver<Option<SynthClose>>;
    /// Resolves when nobody waits for request `key` any more: its owner ended, was cancelled, tripped a limit or
    /// reached its deadline. The guard owes a cancellation line only for a call, so this is what aborts a list.
    fn lost<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    /// A resume GET of request `key` is about to be written (P4b S4): asked under the guard's order gate, and one of
    /// the request's sends is spent when it may go.
    fn resume(&self, key: &str) -> Continue;
    /// A request that carried a session ID got HTTP 404 (P4b S5): the connection closes, and the link may start
    /// again without that start being counted.
    fn session_lost(&self);
    /// How the start's last POST, the initialized notification, ended (P4b S3), or that the negotiated revision is
    /// not accepted.
    fn started_up(&self, outcome: StartUp);
}

/// The start-completion signal of an HTTP link that negotiated through `initialize` (P4b S3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartUp {
    Pending,
    /// The initialized notification got 202, or 200 with no body.
    Opened,
    /// It got anything else, or the connection ended: a failed start.
    Failed,
    /// The `initialize` reply named a revision the link does not accept: a negotiation refusal.
    Refused,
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
    fn refused(&self, key: &str, bytes: usize) {
        self.remote_refused(key, bytes as u64);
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
    fn resume(&self, key: &str) -> Continue {
        self.remote_continue(key)
    }
    fn session_lost(&self) {
        SynthState::close(self, SynthClose::Exited);
    }
    fn started_up(&self, _outcome: StartUp) {}
}

/// Starts the peer of `endpoint` and returns the pipes the guard reads replies from and writes released lines to.
pub(crate) fn spawn(
    report: Arc<dyn Report>,
    endpoint: Arc<Endpoint>,
    connector: Connector,
) -> Pipes {
    let (guard_in, remote_out) = simplex(PIPE_CAP);
    let (remote_in, guard_out) = simplex(PIPE_CAP);
    let (lines_tx, lines) = mpsc::channel(8);
    let (out, out_rx) = mpsc::channel(4);
    tokio::spawn(read_lines(remote_in, lines_tx));
    tokio::spawn(write_lines(remote_out, out_rx));
    tokio::spawn(
        Peer {
            report,
            endpoint,
            connector,
            lines,
            out,
            conn: Arc::default(),
            open: JoinSet::new(),
            aborts: HashMap::new(),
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
    /// A call's tool name, of the grammar [`tool_name`] checks.
    name: Option<String>,
    body: Vec<u8>,
}

enum Item {
    Request(Request),
    /// A cancellation line and the key of the request it names.
    Cancel(String),
}

enum Why {
    Violation,
    /// The refused second `server/discover` or `initialize`.
    Negotiation,
    /// An `initialize` with no legacy signal before it (P4b S1): a failed start, never sent.
    Early,
}

const DISCOVER: &str = "server/discover";
const INITIALIZE: &str = "initialize";
const INITIALIZED: &str = "notifications/initialized";

/// The modern JSON-RPC error codes of the 2026-07-28 error table that a modern server answers `server/discover` with:
/// unsupported version, missing client capability and header mismatch (rmcp's table is the same three). Any other code
/// is no modern rejection.
const MODERN_CODES: [i64; 3] = [-32022, -32021, -32020];

/// A legacy revision an HTTP link accepts after `initialize` (P4b S1).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    V20250326,
    V20250618,
    V20251125,
}

impl Era {
    fn parse(version: &str) -> Option<Self> {
        match version {
            "2025-03-26" => Some(Self::V20250326),
            "2025-06-18" => Some(Self::V20250618),
            "2025-11-25" => Some(Self::V20251125),
            _ => None,
        }
    }

    /// The `MCP-Protocol-Version` value: none for 2025-03-26.
    fn header(self) -> Option<&'static str> {
        match self {
            Self::V20250326 => None,
            Self::V20250618 => Some("2025-06-18"),
            Self::V20251125 => Some("2025-11-25"),
        }
    }
}

/// A value read from the server that is never printed: a session ID or a resume cursor.
#[derive(Clone)]
struct Opaque(String);

impl std::fmt::Debug for Opaque {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opaque")
    }
}

/// What the peer has learned on this link's connection (P4b S1 to S3), shared by its task and its exchange.
#[derive(Default)]
struct Conn {
    discovers: u8,
    /// A legacy signal of S1 arrived: an `initialize` may be sent.
    legacy: bool,
    initialize: bool,
    /// The negotiated legacy revision, once the `initialize` reply was complete and its revision accepted.
    era: Option<Era>,
    /// The `initialize` reply named a revision the link does not accept: nothing more is sent.
    refused: bool,
    initialized: bool,
    session: Option<Opaque>,
}

/// How the head of one request is made (P4b S2).
enum Shape<'a> {
    /// `server/discover` and, on a modern link, every request: the head of §13.4.
    Modern,
    /// The `initialize` POST: no version and no session header.
    Initialize,
    /// A request after the legacy negotiation.
    Legacy {
        era: Era,
        session: Option<&'a Opaque>,
    },
}

/// S6: a tool name a call may carry, `[A-Za-z0-9_.-]{1,128}`.
pub(crate) fn tool_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Admits a line only when its form is one the Broker could have released (S6): one of three methods and, for a call,
/// a tool name of the grammar with absent, null or object arguments; or a cancellation notification; on a link in the
/// legacy era also `initialize` and `notifications/initialized` in their order (P4b S3). Everything else is a
/// violation. Which call goes out is the guard's single-use decision, never this check.
fn admit(line: &[u8], conn: &mut Conn) -> Result<Item, Why> {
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
        // The only notifications that are ever consumed or sent.
        let target = value.pointer("/params/requestId");
        return match (method, target) {
            ("notifications/cancelled", Some(t)) if t.is_string() || t.is_number() => {
                Ok(Item::Cancel(t.to_string()))
            }
            (INITIALIZED, _) if (conn.era.is_some() || conn.refused) && !conn.initialized => {
                conn.initialized = true;
                Ok(Item::Request(Request {
                    key: String::new(),
                    id: Value::Null,
                    method: INITIALIZED,
                    name: None,
                    body: line.to_vec(),
                }))
            }
            _ => Err(Why::Violation),
        };
    };
    if !(id.is_string() || id.is_number()) {
        return Err(Why::Violation);
    }
    let (method, name) = match method {
        DISCOVER => {
            conn.discovers += 1;
            if conn.discovers > 1 {
                return Err(Why::Negotiation);
            }
            (DISCOVER, None)
        }
        INITIALIZE => {
            if conn.initialize {
                return Err(Why::Negotiation);
            }
            if !conn.legacy {
                return Err(Why::Early);
            }
            conn.initialize = true;
            (INITIALIZE, None)
        }
        "tools/list" => ("tools/list", None),
        "tools/call" => {
            let params = value.get("params").ok_or(Why::Violation)?;
            let tool = params
                .get("name")
                .and_then(Value::as_str)
                .filter(|tool| tool_name(tool))
                .ok_or(Why::Violation)?;
            if !matches!(
                params.get("arguments"),
                None | Some(Value::Null | Value::Object(_))
            ) {
                return Err(Why::Violation);
            }
            ("tools/call", Some(tool.to_owned()))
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
    /// A work request: a list or a call.
    fn work(&self) -> bool {
        matches!(self.method, "tools/list" | "tools/call")
    }

    /// The shape of this request's head on the connection as it stands.
    fn shape<'a>(&self, conn: &'a Conn) -> Shape<'a> {
        match (self.method, conn.era) {
            (DISCOVER, _) => Shape::Modern,
            (INITIALIZE, _) => Shape::Initialize,
            (_, Some(era)) => Shape::Legacy {
                era,
                session: conn.session.as_ref(),
            },
            (_, None) => Shape::Modern,
        }
    }

    /// The whole request on a modern link as it leaves (S6): the closed head, built from the endpoint, constants and
    /// the admitted method and tool name only, then the entry's headers in lower-cased name order, then the released
    /// line unchanged.
    #[cfg(test)]
    fn bytes(&self, endpoint: &Endpoint) -> Vec<u8> {
        self.bytes_as(endpoint, &Shape::Modern)
    }

    fn bytes_as(&self, endpoint: &Endpoint, shape: &Shape<'_>) -> Vec<u8> {
        let mut out = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nAccept-Encoding: identity\r\n\
             Connection: close\r\nContent-Length: {}\r\n",
            endpoint.target,
            endpoint.authority(),
            self.body.len(),
        );
        match shape {
            Shape::Modern => {
                out.push_str(&format!(
                    "MCP-Protocol-Version: {REVISION}\r\nMcp-Method: {}\r\n",
                    self.method
                ));
                if let Some(name) = &self.name {
                    out.push_str(&format!("Mcp-Name: {name}\r\n"));
                }
            }
            Shape::Initialize => {}
            Shape::Legacy { era, session } => legacy_headers(&mut out, *era, *session),
        }
        for (name, value) in &endpoint.headers {
            out.push_str(&format!("{name}: {}\r\n", value.expose()));
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

/// The version and session headers of a legacy head (P4b S2).
fn legacy_headers(out: &mut String, era: Era, session: Option<&Opaque>) {
    if let Some(version) = era.header() {
        out.push_str(&format!("MCP-Protocol-Version: {version}\r\n"));
    }
    if let Some(session) = session {
        out.push_str(&format!("Mcp-Session-Id: {}\r\n", session.0));
    }
}

/// The resume GET of P4b S4: the legacy head, `Accept: text/event-stream`, the cursor, no body. None when the head
/// would pass the head cap.
fn get_bytes(
    endpoint: &Endpoint,
    era: Era,
    session: Option<&Opaque>,
    cursor: &Opaque,
) -> Option<Vec<u8>> {
    let mut out = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\nAccept-Encoding: identity\r\n\
         Connection: close\r\n",
        endpoint.target,
        endpoint.authority(),
    );
    legacy_headers(&mut out, era, session);
    out.push_str(&format!("Last-Event-ID: {}\r\n", cursor.0));
    for (name, value) in &endpoint.headers {
        out.push_str(&format!("{name}: {}\r\n", value.expose()));
    }
    out.push_str("\r\n");
    (out.len() <= HEAD_CAP).then(|| out.into_bytes())
}

enum Fail {
    /// No reply and no violation: connect, the loopback check, TLS, reset, EOF, a write error, or an error status
    /// whose body is no JSON-RPC error for the request (S11 D4). Only this request ends.
    Io,
    /// A framing, size or protocol violation: the binding closes.
    Violation,
    /// A size cap, with the bytes read: a work request ends alone as a refused reply, a start request closes the
    /// binding.
    Limit(usize),
    /// HTTP 404 to a request that carried a session ID (P4b S5): the request ends and the link may start again.
    SessionLoss,
}

enum Done {
    Reply,
    /// The guard no longer wants the request: nothing was written, nothing is reported, the connection is dropped.
    Abort,
}

struct Peer {
    report: Arc<dyn Report>,
    endpoint: Arc<Endpoint>,
    connector: Connector,
    lines: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Vec<u8>>,
    conn: Arc<Mutex<Conn>>,
    /// One task per open request, each with its own connection; dropping it drops them all. False ends the peer.
    open: JoinSet<(String, bool)>,
    aborts: HashMap<String, AbortHandle>,
}

impl Peer {
    async fn run(mut self) {
        let mut closed = self.report.watch();
        loop {
            tokio::select! {
                biased;
                _ = closed.wait_for(Option::is_some) => return,
                Some(done) = self.open.join_next() => match done {
                    Ok((key, true)) => {
                        self.aborts.remove(&key);
                    }
                    Err(e) if e.is_cancelled() => {}
                    Ok((_, false)) | Err(_) => return,
                },
                line = self.lines.recv() => match line {
                    None => return,
                    Some(line) => {
                        if self.take(&line).is_err() {
                            return;
                        }
                    }
                },
            }
        }
    }

    /// Takes one line of the guard: a request starts at once on its own connection, a cancellation aborts the request
    /// it names, which drops that connection alone. Err: the binding was closed, nothing more happens.
    fn take(&mut self, line: &[u8]) -> Result<(), ()> {
        let admitted = admit(line, &mut self.conn.lock().unwrap());
        match admitted {
            Ok(Item::Request(req)) if self.open.len() < OPEN_CAP => {
                let key = req.key.clone();
                let abort = self.open.spawn(operate(
                    self.report.clone(),
                    self.endpoint.clone(),
                    self.connector.clone(),
                    self.out.clone(),
                    self.conn.clone(),
                    req,
                ));
                self.aborts.insert(key, abort);
                Ok(())
            }
            Ok(Item::Cancel(key)) => {
                if let Some(abort) = self.aborts.remove(&key) {
                    abort.abort();
                }
                Ok(())
            }
            Err(Why::Negotiation) => {
                self.report.close(SynthClose::Negotiation);
                Err(())
            }
            // The SDK's unconfirmed fallback: a failed start that ends the connection as an exit does.
            Err(Why::Early) => {
                self.report.close(SynthClose::Exited);
                Err(())
            }
            Ok(Item::Request(_)) | Err(Why::Violation) => {
                self.report.close(SynthClose::Transport);
                Err(())
            }
        }
    }
}

/// One request to its end: its key, and false when it closed the binding.
async fn operate(
    report: Arc<dyn Report>,
    endpoint: Arc<Endpoint>,
    connector: Connector,
    out: mpsc::Sender<Vec<u8>>,
    conn: Arc<Mutex<Conn>>,
    req: Request,
) -> (String, bool) {
    let go_on = {
        let exchange = exchange(&*report, &endpoint, &connector, &out, &conn, &req);
        // The initialized notification is no request: nobody waits for it by key.
        let lost = async {
            if req.key.is_empty() {
                std::future::pending::<()>().await;
            } else {
                report.lost(&req.key).await;
            }
        };
        tokio::select! {
            biased;
            // Nobody waits any more: abort (or never start) without a report; the connection is dropped.
            () = lost => true,
            done = exchange => finish(&*report, &req, done),
        }
    };
    (req.key, go_on)
}

fn finish(report: &dyn Report, req: &Request, done: Result<Done, Fail>) -> bool {
    // Only a request of the start reports the start's completion.
    let started = |outcome: StartUp| {
        if req.method == INITIALIZED {
            report.started_up(outcome);
        }
    };
    match done {
        Ok(Done::Reply) => {
            started(StartUp::Opened);
            true
        }
        Ok(Done::Abort) => true,
        // A failed start request leaves no negotiated binding: a failed start (S7), which ends the connection as an
        // exit does, so a later request may start the link again.
        Err(Fail::Io) if matches!(req.method, DISCOVER | INITIALIZE | INITIALIZED) => {
            started(StartUp::Failed);
            report.close(SynthClose::Exited);
            false
        }
        Err(Fail::Io) => {
            report.failed(&req.key);
            true
        }
        Err(Fail::SessionLoss) => {
            report.session_lost();
            false
        }
        Err(Fail::Violation) => {
            report.close(SynthClose::Transport);
            false
        }
        Err(Fail::Limit(read)) if req.work() => {
            // long-parallel-runs S3: the request has its own connection, so its cap is no reason to latch the binding.
            report.refused(&req.key, read);
            true
        }
        Err(Fail::Limit(_)) => {
            report.limit(&req.key);
            report.close(SynthClose::Transport);
            false
        }
    }
}

/// The correlated JSON-RPC error of a reply and its code, if it is one.
fn error_code(raw: &[u8], id: &Value) -> Option<i64> {
    let value: Value = serde_json::from_slice(raw).ok()?;
    let obj = value.as_object()?;
    if obj.get("id") != Some(id) || obj.contains_key("method") {
        return None;
    }
    obj.get("error")?.get("code")?.as_i64()
}

/// The one line the Gateway makes for a legacy signal (P4b S1): fixed text, never server text.
fn method_not_found(id: &Value) -> Vec<u8> {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32601,"message":"Method not found"}}}}"#
    )
    .into_bytes()
}

/// One request on fresh connections, the reply handed to the guard line by line. The connection is dropped when it
/// returns; no byte after the matching reply is read.
async fn exchange(
    report: &dyn Report,
    endpoint: &Endpoint,
    connector: &Connector,
    out: &mpsc::Sender<Vec<u8>>,
    conn: &Mutex<Conn>,
    req: &Request,
) -> Result<Done, Fail> {
    Exchange {
        report,
        endpoint,
        connector,
        out,
        conn,
        req,
    }
    .run()
    .await
}

struct Exchange<'a> {
    report: &'a dyn Report,
    endpoint: &'a Endpoint,
    connector: &'a Connector,
    out: &'a mpsc::Sender<Vec<u8>>,
    conn: &'a Mutex<Conn>,
    req: &'a Request,
}

impl Exchange<'_> {
    async fn hand(&self, line: Vec<u8>) -> Result<(), Fail> {
        self.out
            .send(to_line(line))
            .await
            .map_err(|_| Fail::Violation)
    }

    async fn run(&self) -> Result<Done, Fail> {
        let req = self.req;
        let (bytes, era, session) = {
            let conn = self.conn.lock().unwrap();
            if req.method == INITIALIZED && conn.refused {
                // The refused revision: nothing more is sent, and the start is already reported refused.
                return Ok(Done::Abort);
            }
            let shape = req.shape(&conn);
            (
                req.bytes_as(self.endpoint, &shape),
                conn.era,
                conn.session.clone(),
            )
        };
        let mut io = self.connector.dial().await.map_err(|_| Fail::Io)?;
        // The initialized notification has no request to start for the guard.
        if !req.key.is_empty() && !self.report.started(&req.key) {
            return Ok(Done::Abort);
        }
        io.write_all(&bytes).await.map_err(|_| Fail::Io)?;
        io.flush().await.map_err(|_| Fail::Io)?;
        let mut wire = Wire::new(io, 0);
        let head = parse_head(&wire.head().await?)?;
        let mut body = Body::new(&head);
        // P4b S5: a 404 to a request that carried a session ID ends the session.
        if head.status == 404 && session.is_some() && req.work() {
            return Err(Fail::SessionLoss);
        }
        match req.method {
            DISCOVER => return self.discover(&head, &mut body, &mut wire).await,
            INITIALIZED => return self.initialized(&head, &mut body, &mut wire).await,
            _ => {}
        }
        match head.status {
            200 => {}
            100..=199 | 300..=399 => return Err(Fail::Violation),
            _ => {
                // S11 D4: an error body is read under its own framing and may be of any media type. Only a JSON-RPC
                // error for this request (for example -32022) is a reply; any other body ends only this request.
                if matches!(body.framing, Framing::Close) {
                    return Err(Fail::Violation);
                }
                let raw = body.collect(&mut wire, ERROR_BODY_CAP).await?;
                let json = head.media.as_deref() == Some("application/json");
                return match serde_json::from_slice::<Value>(&raw) {
                    Ok(v)
                        if json
                            && v.get("error").is_some()
                            && v.get("method").is_none()
                            && v.get("id") == Some(&req.id) =>
                    {
                        self.hand(raw).await?;
                        Ok(Done::Reply)
                    }
                    _ => Err(Fail::Io),
                };
            }
        }
        // The session ID is read from the `initialize` reply only (P4b S2).
        let assigned = if req.method == INITIALIZE {
            head.session_id()?
        } else {
            None
        };
        match head.media.as_deref() {
            Some("application/json") => {
                if matches!(body.framing, Framing::Close) {
                    return Err(Fail::Violation);
                }
                let raw = body.collect(&mut wire, LINE_CAP).await?;
                match kind(&raw, &req.id) {
                    Kind::Final => {
                        self.note_initialize(&raw, assigned);
                        self.hand(raw).await?;
                        Ok(Done::Reply)
                    }
                    _ => Err(Fail::Violation),
                }
            }
            Some("text/event-stream") => {
                self.stream(wire, body, assigned, era.zip(Some(session.as_ref())))
                    .await
            }
            _ => Err(Fail::Violation),
        }
    }

    /// The `initialize` reply is complete: its revision and the session ID it assigned.
    fn note_initialize(&self, raw: &[u8], assigned: Option<Opaque>) {
        if self.req.method != INITIALIZE {
            return;
        }
        let version = serde_json::from_slice::<Value>(raw).ok().and_then(|v| {
            v.pointer("/result/protocolVersion")?
                .as_str()
                .map(str::to_owned)
        });
        let Some(version) = version else { return };
        let mut conn = self.conn.lock().unwrap();
        match Era::parse(&version) {
            Some(era) => {
                conn.era = Some(era);
                conn.session = assigned;
            }
            None => {
                conn.refused = true;
                drop(conn);
                self.report.started_up(StartUp::Refused);
            }
        }
    }

    /// An SSE reply, and after a cut the resume GETs of P4b S4 for a work request in the legacy era.
    async fn stream(
        &self,
        mut wire: Wire<Box<dyn Stream>>,
        mut body: Body,
        assigned: Option<Opaque>,
        legacy: Option<(Era, Option<&Opaque>)>,
    ) -> Result<Done, Fail> {
        let req = self.req;
        let mut sse = Sse::default();
        loop {
            loop {
                let piece = match body.next(&mut wire).await {
                    Ok(Some(piece)) => piece,
                    // The body ended, or the transport was cut or reset inside it (no violation, no cap): the
                    // stream is cut either way.
                    Ok(None) | Err(Fail::Io) => break,
                    Err(other) => return Err(other),
                };
                for event in sse.push(&piece).map_err(|()| Fail::Limit(wire.total))? {
                    match kind(&event, &req.id) {
                        Kind::Notification => self.hand(event).await?,
                        Kind::Final => {
                            self.note_initialize(&event, assigned.clone());
                            self.hand(event).await?;
                            return Ok(Done::Reply);
                        }
                        Kind::Bad => return Err(Fail::Violation),
                    }
                }
            }
            // The stream ended with no final reply: only a work request after the legacy negotiation resumes.
            let (Some((era, session)), true) = (legacy, req.work()) else {
                return Err(Fail::Io);
            };
            let Some(cursor) = sse.cursor() else {
                return Err(Fail::Io);
            };
            let Some(get) = get_bytes(self.endpoint, era, session, &cursor) else {
                return Err(Fail::Io);
            };
            sleep(Duration::from_millis(sse.retry())).await;
            let mut io = self.connector.dial().await.map_err(|_| Fail::Io)?;
            match self.report.resume(&req.key) {
                Continue::Go => {}
                Continue::Gone => return Ok(Done::Abort),
                // The guard recorded the budget trip: the request ends over its budget, with nothing more to report.
                Continue::Spent => return Ok(Done::Abort),
            }
            io.write_all(&get).await.map_err(|_| Fail::Io)?;
            io.flush().await.map_err(|_| Fail::Io)?;
            // The raw count runs on across connections.
            wire = Wire::new(io, wire.total);
            let head = parse_head(&wire.head().await?)?;
            match head.status {
                200 => {}
                404 if session.is_some() => return Err(Fail::SessionLoss),
                100..=199 | 300..=399 => return Err(Fail::Violation),
                _ => return Err(Fail::Io),
            }
            if head.media.as_deref() != Some("text/event-stream") {
                return Err(Fail::Io);
            }
            body = Body::new(&head);
            sse = sse.resumed();
        }
    }

    /// The reply of the `server/discover` POST (P4b S1): a modern result as before; a modern rejection for the SDK; a
    /// legacy signal as one made line; anything else a failed start.
    async fn discover(
        &self,
        head: &Head,
        body: &mut Body,
        wire: &mut Wire<Box<dyn Stream>>,
    ) -> Result<Done, Fail> {
        let req = self.req;
        let legacy = || async {
            self.conn.lock().unwrap().legacy = true;
            self.hand(method_not_found(&req.id)).await?;
            Ok(Done::Reply)
        };
        // One complete reply: a result goes to the SDK, an error by its code.
        let reply = |raw: Vec<u8>| async {
            match error_code(&raw, &req.id) {
                None => {
                    self.hand(raw).await?;
                    Ok(Done::Reply)
                }
                Some(code) if MODERN_CODES.contains(&code) => {
                    self.hand(raw).await?;
                    Ok(Done::Reply)
                }
                Some(-32601) => legacy().await,
                Some(_) => Err(Fail::Io),
            }
        };
        match head.status {
            100..=199 | 300..=399 => Err(Fail::Violation),
            200 => match head.media.as_deref() {
                Some("application/json") => {
                    if matches!(body.framing, Framing::Close) {
                        return Err(Fail::Violation);
                    }
                    let raw = body.collect(wire, LINE_CAP).await?;
                    match kind(&raw, &req.id) {
                        Kind::Final => reply(raw).await,
                        _ => Err(Fail::Violation),
                    }
                }
                Some("text/event-stream") => {
                    let mut sse = Sse::default();
                    while let Some(piece) = body.next(wire).await? {
                        for event in sse.push(&piece).map_err(|()| Fail::Limit(wire.total))? {
                            match kind(&event, &req.id) {
                                Kind::Notification => self.hand(event).await?,
                                Kind::Final => return reply(event).await,
                                Kind::Bad => return Err(Fail::Violation),
                            }
                        }
                    }
                    Err(Fail::Io)
                }
                _ => Err(Fail::Violation),
            },
            status => {
                if matches!(body.framing, Framing::Close) {
                    return Err(Fail::Violation);
                }
                let raw = body.collect(wire, ERROR_BODY_CAP).await?;
                let json = head.media.as_deref() == Some("application/json");
                let modern = json
                    && error_code(&raw, &req.id).is_some_and(|code| MODERN_CODES.contains(&code));
                match (modern, status) {
                    (true, _) => {
                        self.hand(raw).await?;
                        Ok(Done::Reply)
                    }
                    // 400 and 405 with anything but a modern rejection: the server does not know the method.
                    (false, 400 | 405) => legacy().await,
                    (false, _) => Err(Fail::Io),
                }
            }
        }
    }

    /// The reply of the `notifications/initialized` POST: 202, or 200, with no body (P4b S3).
    async fn initialized(
        &self,
        head: &Head,
        body: &mut Body,
        wire: &mut Wire<Box<dyn Stream>>,
    ) -> Result<Done, Fail> {
        if !matches!(head.status, 200 | 202) {
            return Err(Fail::Io);
        }
        let raw = body.collect(wire, ERROR_BODY_CAP).await?;
        if raw.is_empty() {
            Ok(Done::Reply)
        } else {
            Err(Fail::Io)
        }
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

/// Bytes read from the connection, every one counted before any parsing. A resume GET's connection goes on counting
/// from the raw bytes the earlier connections of the request read.
struct Wire<S> {
    io: S,
    buf: Vec<u8>,
    total: usize,
}

impl<S: AsyncRead + Unpin> Wire<S> {
    fn new(io: S, total: usize) -> Self {
        Self {
            io,
            buf: Vec::new(),
            total,
        }
    }

    async fn fill(&mut self) -> Result<(), Fail> {
        let mut chunk = [0u8; 8192];
        let n = self.io.read(&mut chunk).await.map_err(|_| Fail::Io)?;
        if n == 0 {
            return Err(Fail::Io);
        }
        self.total += n;
        if self.total > RAW_CAP {
            return Err(Fail::Limit(self.total));
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    /// The head through its blank line, at most [`HEAD_CAP`] bytes.
    async fn head(&mut self) -> Result<Vec<u8>, Fail> {
        loop {
            if let Some(i) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                if i + 4 > HEAD_CAP {
                    return Err(Fail::Limit(self.total));
                }
                return Ok(self.buf.drain(..i + 4).collect());
            }
            if self.buf.len() >= HEAD_CAP {
                return Err(Fail::Limit(self.total));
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

    /// One CRLF-terminated line of at most `cap` bytes, without its terminator. A line longer than `cap` is a violation
    /// even when its terminator is already buffered (S11 D5). A line waits for its terminator: only `cap` bytes plus a
    /// whole CRLF without one is a violation, so a read that ends between CR and LF is no violation.
    async fn crlf_line(&mut self, cap: usize) -> Result<Vec<u8>, Fail> {
        loop {
            if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                if i > cap {
                    return Err(Fail::Violation);
                }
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
    /// Every `Mcp-Session-Id` value of the head, in order (read only from an `initialize` reply).
    sessions: Vec<String>,
}

impl Head {
    /// The session ID an `initialize` reply assigns: none when the header is absent; a violation for a duplicate
    /// header, an empty value or a value that is not visible ASCII (0x21 to 0x7E). No other length limit than the head's.
    fn session_id(&self) -> Result<Option<Opaque>, Fail> {
        match self.sessions.as_slice() {
            [] => Ok(None),
            [id] if !id.is_empty() && id.bytes().all(|b| (0x21..=0x7e).contains(&b)) => {
                Ok(Some(Opaque(id.clone())))
            }
            _ => Err(Fail::Violation),
        }
    }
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
        sessions: Vec::new(),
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
            "mcp-session-id" => head.sessions.push(value.to_owned()),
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
                if *left == 0 {
                    // The chunk's own CRLF: an empty line, anything longer is a violation.
                    wire.crlf_line(0).await?;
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
            return Err(Fail::Limit(wire.total));
        }
        let mut all = Vec::new();
        while let Some(piece) = self.next(wire).await? {
            if all.len() + piece.len() > cap {
                return Err(Fail::Limit(wire.total));
            }
            all.extend_from_slice(&piece);
        }
        Ok(all)
    }
}

/// Server-sent events: `data` fields make events; `id` and `retry` are read for the resume of P4b S4 and never
/// executed; `event` and comments are discarded. An event is its data lines joined by LF, and an event with no data
/// (a priming event) is not dispatched; one event is at most [`LINE_CAP`] bytes.
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    has_data: bool,
    after_cr: bool,
    /// The last `id`: usable only when every byte is visible ASCII; an empty or unusable one clears it.
    cursor: Option<Opaque>,
    /// The last valid `retry`, in milliseconds.
    retry: Option<u64>,
}

/// The wait before a resume GET when the stream named no valid `retry`.
const RETRY_DEFAULT_MS: u64 = 1000;

impl Sse {
    /// The cursor of the next resume GET.
    fn cursor(&self) -> Option<Opaque> {
        self.cursor.clone()
    }

    /// The wait before the next resume GET, in milliseconds.
    fn retry(&self) -> u64 {
        self.retry.unwrap_or(RETRY_DEFAULT_MS)
    }

    /// A fresh parser for the next connection of the same request: the cursor and the retry time go on.
    fn resumed(self) -> Self {
        Self {
            cursor: self.cursor,
            retry: self.retry,
            ..Self::default()
        }
    }

    /// Err: a field line or an event over its cap.
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, ()> {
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
                    return Err(());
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
            if field == b"id" {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                self.cursor = (!value.is_empty()
                    && value.iter().all(|b| (0x21..=0x7e).contains(b)))
                .then(|| Opaque(String::from_utf8_lossy(value).into_owned()));
            } else if field == b"retry" {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                let digits = !value.is_empty() && value.iter().all(u8::is_ascii_digit);
                if let (true, Ok(ms)) = (digits, String::from_utf8_lossy(value).parse::<u64>()) {
                    self.retry = Some(ms);
                }
            } else if field == b"data" {
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.has_data = true;
                self.data
                    .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                if self.data.len() > LINE_CAP {
                    return Err(());
                }
            }
        }
        Ok(events)
    }
}

/// A resolver: every address it answers for a host name and port, in its order.
type Resolve = fn(&str, u16) -> io::Result<Vec<SocketAddr>>;

/// The system resolver, for the one name it is given.
fn system_resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok((host, port).to_socket_addrs()?.collect())
}

/// The addresses one dial tries (S6): at most [`MAX_ADDRESSES`] of the answer, in order. For `http` every address
/// of the answer must be loopback (`127.0.0.0/8` or `::1`), or the dial fails before any connection.
fn addresses(tls: bool, answer: Vec<SocketAddr>) -> io::Result<Vec<SocketAddr>> {
    if !tls && !answer.iter().all(|a| a.ip().is_loopback()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(answer.into_iter().take(MAX_ADDRESSES).collect())
}

/// The stream of the first of `answer`'s addresses that `connect` reaches (S1). The first starts at once, the next
/// after [`NEXT_ADDRESS`] without a connection or as soon as an attempt fails, so an address that never answers does
/// not use up the request's deadline. Started attempts go on; the ones that did not win are dropped, on return or with
/// the caller's future, before any byte or TLS. When all fail, the last error is returned.
async fn connect_any<S, F>(
    tls: bool,
    answer: Vec<SocketAddr>,
    connect: impl Fn(SocketAddr) -> F,
) -> io::Result<S>
where
    S: Send + 'static,
    F: Future<Output = io::Result<S>> + Send + 'static,
{
    let mut rest = addresses(tls, answer)?.into_iter();
    let mut attempts = JoinSet::new();
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    loop {
        if let Some(addr) = rest.next() {
            attempts.spawn(connect(addr));
        }
        let done = if rest.len() > 0 {
            match timeout(NEXT_ADDRESS, attempts.join_next()).await {
                Ok(done) => done,
                Err(_) => continue,
            }
        } else {
            attempts.join_next().await
        };
        match done {
            Some(Ok(Ok(stream))) => return Ok(stream),
            Some(Ok(Err(e))) => last = e,
            Some(Err(e)) => last = io::Error::other(e),
            None => return Err(last),
        }
    }
}

/// The production dial: the entry's host resolved by `resolve`, one TCP connection to the first of its addresses that
/// answers ([`connect_any`]) then, for `https`, TLS 1.3 to the exact name; `http` stays plain TCP to a loopback
/// address. No proxy, no environment, no redirect. A TLS failure ends it: no other address is tried.
async fn dial(endpoint: Arc<Endpoint>, resolve: Resolve) -> io::Result<Box<dyn Stream>> {
    // The TLS name first: a host it refuses is never resolved or connected.
    let server_name = if endpoint.tls {
        Some(
            rustls::pki_types::ServerName::try_from(endpoint.host.as_str())
                .map_err(io::Error::other)?
                .to_owned(),
        )
    } else {
        None
    };
    // An IPv6 literal is resolved without its brackets.
    let name = endpoint
        .host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = endpoint.port;
    let answer = tokio::task::spawn_blocking(move || resolve(&name, port))
        .await
        .map_err(io::Error::other)??;
    let tcp = connect_any(endpoint.tls, answer, tokio::net::TcpStream::connect).await?;
    let Some(name) = server_name else {
        return Ok(Box::new(tcp));
    };
    let tls = tokio_rustls::TlsConnector::from(tls_config()?)
        .connect(name, tcp)
        .await?;
    Ok(Box::new(tls))
}

/// The crypto provider. Its constructor is deprecated for lacking post-quantum key exchange, a residual D-16 accepts;
/// the builder below pins the protocol version and verification itself.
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

/// TLS 1.3 only, the pinned root set, the entry's name, no client authentication, no ALPN, no resumption and no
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

    /// The URL of the Learn entry of S10, the registered endpoint of these tests.
    pub(crate) const LEARN_URL: &str = "https://learn.microsoft.com/api/mcp";

    /// The endpoint of a registered entry with no headers.
    pub(crate) fn endpoint(url: &str) -> Arc<Endpoint> {
        Arc::new(Endpoint::new(&Secret::test(url), &[]).expect("an endpoint"))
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
        let script = Arc::new(Mutex::new(std::collections::VecDeque::from(script)));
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
        /// Makes `resume` answer `Gone`, as the guard does once the request, its connection or its owner has ended.
        pub(crate) gone: std::sync::atomic::AtomicBool,
    }

    impl Recorder {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::default(),
                closed: watch::channel(None).0,
                count: watch::channel(0).0,
                refuse: Default::default(),
                gone: Default::default(),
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
        fn refused(&self, key: &str, _bytes: usize) {
            self.push(format!("refused {key}"));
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
        fn resume(&self, key: &str) -> Continue {
            self.push(format!("resume {key}"));
            if self.gone.load(Ordering::SeqCst) {
                Continue::Gone
            } else {
                Continue::Go
            }
        }
        fn session_lost(&self) {
            self.push("session lost".to_owned());
            self.close(SynthClose::Exited);
        }
        fn started_up(&self, outcome: StartUp) {
            self.push(format!("started up {outcome:?}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::time::timeout;

    use super::testing::{LEARN_URL, Recorder, Script, Server, endpoint, scripted, scripted_with};
    use super::*;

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
        let (reader, writer) = spawn(rec.clone(), endpoint(LEARN_URL), connector);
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
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"microsoft_docs_search","arguments":{{"query":"System.Byte.MaxValue Field"}}}}}}"#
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
        assert_eq!(
            rig.rec.events(),
            ["close Exited"],
            "a failed start (S7): the connection ends as an exit does"
        );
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
        assert_eq!(rig.requests().len(), 1, "no cancel was ever POSTed");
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
    async fn requests_run_at_the_same_time_each_on_its_own_connection() {
        let mut rig = rig(vec![
            Script::Hold(Vec::new()),
            Script::Reply(json_reply(&result(2))),
            Script::Reply(json_reply(&result(3))),
        ]);
        for id in 1..=3 {
            rig.send(&list(id)).await;
        }
        // The unanswered first request holds neither of the others.
        for id in 2..=3 {
            assert_eq!(rig.line().await, Some(format!("{}\n", result(id))));
        }
        assert_eq!(rig.rec.events(), ["started 1", "started 2", "started 3"]);
        assert_eq!(rig.dials(), 3);
        // A cancel aborts only the request it names.
        assert_eq!(rig.server.dropped.load(Ordering::SeqCst), 0);
        rig.send(&cancel(1)).await;
        for _ in 0..1000 {
            if rig.server.dropped.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(rig.server.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(rig.rec.events(), ["started 1", "started 2", "started 3"]);
    }

    #[tokio::test(start_paused = true)]
    async fn lines_the_broker_never_releases_are_never_sent_and_latch_the_binding() {
        let lines = [
            ("other method", r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#.to_owned()),
            ("ping", r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_owned()),
            ("arguments not an object", r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"microsoft_docs_search","arguments":[]}}"#.to_owned()),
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

    /// P4b S1: an `initialize` with no legacy signal before it (the SDK's fallback after 10 s) is no violation: nothing is
    /// dialed, and the connection ends as an exit does.
    #[tokio::test(start_paused = true)]
    async fn an_initialize_without_a_legacy_signal_is_a_failed_start_with_no_byte() {
        let mut rig = rig(vec![Script::Reply(json_reply(&result(1)))]);
        rig.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events(), ["close Exited"]);
        assert_eq!(rig.dials(), 0);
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
            http(
                "500 Internal Server Error",
                &["Content-Type: application/json", &len],
                body.as_bytes(),
            )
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
            let mut rig = rig(vec![
                Script::Reply(json_reply(&body)),
                Script::Reply(json_reply(&result(2))),
            ]);
            rig.send(&list(1)).await;
            if passes {
                assert_eq!(rig.line().await.map(|l| l.len()), Some(LINE_CAP + 1));
                assert_eq!(rig.rec.events(), ["started 1"]);
            } else {
                assert_eq!(rig.line().await, None);
                assert_eq!(rig.rec.events(), ["started 1", "refused 1"]);
                rig.send(&list(2)).await;
                assert_eq!(rig.line().await, Some(format!("{}\n", result(2))));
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
                assert_eq!(rig.rec.events(), ["started 1", "refused 1"]);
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
                assert_eq!(rig.rec.events(), ["started 1", "refused 1"]);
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
                &["Content-Type: application/json", &len],
                body.as_bytes(),
            ))]);
            rig.send(&list(1)).await;
            if passes {
                assert!(rig.line().await.is_some(), "error body at its cap");
            } else {
                assert_eq!(rig.line().await, None);
                assert_eq!(rig.rec.events(), ["started 1", "refused 1"]);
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
        assert_eq!(rig.rec.events(), ["started 1", "refused 1"]);
    }

    // ---- the registered peer (p4-server-registry S6, S11 D4, D5) ----

    fn literal(value: &str) -> settings::Value {
        settings::Value::Literal(Secret::test(value))
    }

    /// The admitted request of one line.
    fn admitted(line: &[u8], discovers: &mut u8) -> Request {
        let mut conn = Conn {
            discovers: *discovers,
            ..Conn::default()
        };
        let admitted = admit(line, &mut conn);
        *discovers = conn.discovers;
        match admitted {
            Ok(Item::Request(req)) => req,
            _ => panic!("an admitted request"),
        }
    }

    /// S6: the endpoint of each registered URL form the registry accepts at load (its refusals of the character
    /// grammar are the settings rows): the scheme, the `Host` value, the port and the request target. An `http`
    /// host other than the loopback names, or a form that does not split, has no endpoint.
    #[test]
    fn url_grammar_rows() {
        type Parts = (bool, &'static str, u16, &'static str);
        let rows: Vec<(&str, Option<Parts>)> = vec![
            (
                LEARN_URL,
                Some((true, "learn.microsoft.com", 443, "/api/mcp")),
            ),
            (
                "https://example.com:8443/mcp/v1?key=v%20a&x=1?y",
                Some((true, "example.com:8443", 8443, "/mcp/v1?key=v%20a&x=1?y")),
            ),
            (
                "https://example.com:443/",
                Some((true, "example.com", 443, "/")),
            ),
            (
                "http://127.0.0.1:3000/",
                Some((false, "127.0.0.1:3000", 3000, "/")),
            ),
            ("http://[::1]/mcp", Some((false, "[::1]", 80, "/mcp"))),
            (
                "http://[::1]:8080/mcp?q",
                Some((false, "[::1]:8080", 8080, "/mcp?q")),
            ),
            (
                "http://localhost:80/x",
                Some((false, "localhost", 80, "/x")),
            ),
            ("ftp://example.com/", None),
            ("https://example.com", None),
            ("https://example.com:0/", None),
            ("https://example.com:65536/", None),
            ("https://example.com:x/", None),
            ("http://example.com/", None),
            ("http://127.0.0.2/", None),
            ("http://[::2]/", None),
        ];
        for (url, expected) in rows {
            let seen = Endpoint::new(&Secret::test(url), &[])
                .map(|e| (e.tls, e.authority(), e.port, e.target.clone()));
            let expected = expected
                .map(|(tls, host, port, target)| (tls, host.to_owned(), port, target.to_owned()));
            assert_eq!(seen, expected, "{url}");
        }
    }

    /// S6: the entry's headers follow `Mcp-Name` (or `Mcp-Method`) in lower-cased name order, one
    /// `Name: value` line each with the name as registered. An entry with a header whose reference did not resolve has
    /// no endpoint (S4). Names and values outside the grammar are refused at load (the settings rows).
    #[test]
    fn header_rows() {
        let headers = [
            ("X-Zeta".to_owned(), literal("z")),
            ("authorization".to_owned(), literal("Bearer t")),
            ("X-api-Key".to_owned(), literal("k 1")),
        ];
        let ep = Endpoint::new(&Secret::test(LEARN_URL), &headers).unwrap();
        let lines = "authorization: Bearer t\r\nX-api-Key: k 1\r\nX-Zeta: z\r\n\r\n";
        for (line, last) in [
            (call(1), "Mcp-Name: microsoft_docs_search\r\n"),
            (list(2), "Mcp-Method: tools/list\r\n"),
        ] {
            let bytes = String::from_utf8(admitted(line.as_bytes(), &mut 0).bytes(&ep)).unwrap();
            assert!(bytes.ends_with(&format!("{last}{lines}{line}")), "{bytes}");
        }
        let unresolved = [
            ("X-A".to_owned(), literal("a")),
            ("X-K".to_owned(), settings::Value::Ref("K".to_owned())),
        ];
        assert!(Endpoint::new(&Secret::test(LEARN_URL), &unresolved).is_none());
    }

    /// S6: the requests of the Learn entry (no headers) equal the golden vectors byte for byte, and an entry with a
    /// non-default port, a query and headers has every part of the head in its fixed order.
    #[test]
    fn registered_request_bytes() {
        let learn = endpoint(LEARN_URL);
        let vectors: [&[u8]; 6] = [
            include_bytes!("../tests/vectors/learn/request/1-discover.http"),
            include_bytes!("../tests/vectors/learn/request/2-list.http"),
            include_bytes!("../tests/vectors/learn/request/3-search.http"),
            include_bytes!("../tests/vectors/learn/request/4-fetch-byte.http"),
            include_bytes!("../tests/vectors/learn/request/5-fetch-int16.http"),
            include_bytes!("../tests/vectors/learn/request/6-fetch-uint16.http"),
        ];
        let mut discovers = 0;
        for (i, vector) in vectors.into_iter().enumerate() {
            let body = vector.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let req = admitted(&vector[body..], &mut discovers);
            assert_eq!(req.bytes(&learn), vector, "vector {}", i + 1);
        }
        let ep = Endpoint::new(
            &Secret::test("https://example.com:8443/mcp?k=v"),
            &[
                ("X-B".to_owned(), literal("2")),
                ("x-a".to_owned(), literal("1")),
            ],
        )
        .unwrap();
        let line = call(7);
        assert_eq!(
            String::from_utf8(admitted(line.as_bytes(), &mut 0).bytes(&ep)).unwrap(),
            format!(
                "POST /mcp?k=v HTTP/1.1\r\nHost: example.com:8443\r\nContent-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\nAccept-Encoding: identity\r\n\
                 Connection: close\r\nContent-Length: {}\r\nMCP-Protocol-Version: 2026-07-28\r\n\
                 Mcp-Method: tools/call\r\nMcp-Name: microsoft_docs_search\r\nx-a: 1\r\nX-B: 2\r\n\r\n{line}",
                line.len()
            )
        );
        let v6 = endpoint("http://[::1]:3000/");
        let bytes = String::from_utf8(admitted(list(1).as_bytes(), &mut 0).bytes(&v6)).unwrap();
        assert!(
            bytes.starts_with("POST / HTTP/1.1\r\nHost: [::1]:3000\r\n"),
            "{bytes}"
        );
    }

    /// S6: `http` connects only when every address of the resolver's answer is loopback (`127.0.0.0/8` or `::1`);
    /// `https` tries at most the first four addresses of any answer. A non-loopback answer fails the dial before any
    /// connection: a request ends with no byte sent (not dispatched), and the start's `server/discover` is a failed
    /// start. No test address is ever connected.
    #[tokio::test(start_paused = true)]
    async fn loopback_http_rows() {
        let rows: Vec<(bool, Vec<&str>, Option<usize>)> = vec![
            (false, vec!["127.0.0.1:80"], Some(1)),
            (false, vec!["[::1]:80", "127.0.0.1:80"], Some(2)),
            (false, vec!["127.255.255.254:80"], Some(1)),
            (false, vec!["127.0.0.1:80", "192.0.2.1:80"], None),
            (false, vec!["[::ffff:127.0.0.1]:80"], None),
            (false, vec!["0.0.0.0:80"], None),
            (
                true,
                vec![
                    "192.0.2.1:443",
                    "192.0.2.2:443",
                    "192.0.2.3:443",
                    "192.0.2.4:443",
                    "192.0.2.5:443",
                ],
                Some(4),
            ),
        ];
        for (tls, answer, expected) in rows {
            let answer: Vec<SocketAddr> = answer.iter().map(|a| a.parse().unwrap()).collect();
            let seen = addresses(tls, answer.clone()).ok();
            assert_eq!(
                seen,
                expected.map(|n| answer[..n].to_vec()),
                "{tls} {answer:?}"
            );
        }
        /// A `localhost` answer that is not loopback.
        fn not_loopback(_: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
            Ok(vec![SocketAddr::from(([0, 0, 0, 0], port))])
        }
        let local = endpoint("http://localhost:3000/mcp");
        let refused = dial(local.clone(), not_loopback)
            .await
            .err()
            .map(|e| e.kind());
        assert_eq!(refused, Some(io::ErrorKind::PermissionDenied));
        for (line, events) in [(list(1), "failed 1"), (discover(1), "close Exited")] {
            let connector = {
                let local = local.clone();
                Connector::new(move || dial(local.clone(), not_loopback))
            };
            let rec = Recorder::new();
            let (_reader, mut writer) = spawn(rec.clone(), local.clone(), connector);
            writer
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
            writer.flush().await.unwrap();
            rec.wait(1).await;
            assert_eq!(rec.events(), [events], "{line}: no byte was sent");
        }
    }

    /// What one scripted connection attempt does: nothing ever, or after so many milliseconds connect or fail.
    #[derive(Clone, Copy)]
    enum Attempt {
        Silent,
        Connects(u64),
        Fails(u64, io::ErrorKind),
    }

    /// An attempt still running or not yet dropped.
    struct Alive(Arc<AtomicUsize>);

    impl Drop for Alive {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// What a dial over a scripted connector did: how it ended (None: the caller's deadline of 5 s passed), when each
    /// attempt started as (index of the address, milliseconds), and when the dial ended.
    struct Raced {
        end: Option<Result<usize, io::ErrorKind>>,
        starts: Vec<(usize, u64)>,
        at: u64,
    }

    /// [`connect_any`] over `answer`, the attempt to its n-th address doing `script[n]`. No attempt may survive it.
    async fn race(tls: bool, answer: &[SocketAddr], script: &[Attempt]) -> Raced {
        let begun = tokio::time::Instant::now();
        let ms = move || begun.elapsed().as_millis() as u64;
        let starts = Arc::new(Mutex::new(Vec::new()));
        let alive = Arc::new(AtomicUsize::new(0));
        let connect = |addr: SocketAddr| {
            let n = answer.iter().position(|a| *a == addr).unwrap();
            starts.lock().unwrap().push((n, ms()));
            alive.fetch_add(1, Ordering::SeqCst);
            let (guard, step) = (Alive(alive.clone()), script[n]);
            async move {
                let _guard = guard;
                match step {
                    Attempt::Silent => std::future::pending().await,
                    Attempt::Connects(after) => {
                        tokio::time::sleep(Duration::from_millis(after)).await;
                        Ok(n)
                    }
                    Attempt::Fails(after, kind) => {
                        tokio::time::sleep(Duration::from_millis(after)).await;
                        Err(io::Error::from(kind))
                    }
                }
            }
        };
        let dial = connect_any(tls, answer.to_vec(), connect);
        let end = timeout(Duration::from_secs(5), dial).await.ok();
        let at = ms();
        // An aborted attempt is dropped when the runtime next turns to it.
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(
            alive.load(Ordering::SeqCst),
            0,
            "an attempt outlived the dial"
        );
        let starts = starts.lock().unwrap().clone();
        Raced {
            end: end.map(|r| r.map_err(|e| e.kind())),
            starts,
            at,
        }
    }

    fn documentation_addresses(n: u8) -> Vec<SocketAddr> {
        (1..=n)
            .map(|host| SocketAddr::from(([192, 0, 2, host], 443)))
            .collect()
    }

    /// S1: an address that does not answer costs 250 ms, not the whole deadline.
    #[tokio::test(start_paused = true)]
    async fn a_silent_first_address_gives_way_after_250_ms() {
        let raced = race(
            true,
            &documentation_addresses(2),
            &[Attempt::Silent, Attempt::Connects(0)],
        )
        .await;
        assert_eq!(raced.end, Some(Ok(1)));
        assert_eq!(raced.starts, [(0, 0), (1, 250)]);
        assert_eq!(raced.at, 250);
    }

    /// S1: a failed attempt starts the next one at once; an attempt already started goes on and can still win.
    #[tokio::test(start_paused = true)]
    async fn a_failure_starts_the_next_address_and_a_slow_one_goes_on() {
        let refused = io::ErrorKind::ConnectionRefused;
        let raced = race(
            true,
            &documentation_addresses(2),
            &[Attempt::Fails(10, refused), Attempt::Connects(0)],
        )
        .await;
        assert_eq!(raced.end, Some(Ok(1)));
        assert_eq!(raced.starts, [(0, 0), (1, 10)]);
        let raced = race(
            true,
            &documentation_addresses(2),
            &[Attempt::Connects(400), Attempt::Silent],
        )
        .await;
        assert_eq!(raced.end, Some(Ok(0)));
        assert_eq!(raced.starts, [(0, 0), (1, 250)]);
        assert_eq!(raced.at, 400);
    }

    /// S1: when every attempt fails, the error is that of the one that failed last.
    #[tokio::test(start_paused = true)]
    async fn all_failing_addresses_give_the_last_error() {
        let raced = race(
            true,
            &documentation_addresses(3),
            &[
                Attempt::Fails(900, io::ErrorKind::TimedOut),
                Attempt::Fails(0, io::ErrorKind::ConnectionRefused),
                Attempt::Fails(0, io::ErrorKind::ConnectionReset),
            ],
        )
        .await;
        assert_eq!(raced.end, Some(Err(io::ErrorKind::TimedOut)));
        assert_eq!(raced.starts, [(0, 0), (1, 250), (2, 250)]);
        assert_eq!(raced.at, 900);
    }

    /// S1: silent addresses are left to the caller's deadline, and no fifth connection is ever started.
    #[tokio::test(start_paused = true)]
    async fn silent_addresses_wait_for_the_callers_deadline() {
        let raced = race(true, &documentation_addresses(5), &[Attempt::Silent; 5]).await;
        assert_eq!(raced.end, None);
        assert_eq!(raced.starts, [(0, 0), (1, 250), (2, 500), (3, 750)]);
    }

    /// S1: an `http` answer with one address that is not loopback starts no connection, not even the loopback one.
    #[tokio::test(start_paused = true)]
    async fn a_mixed_http_answer_starts_nothing() {
        let mixed = [
            SocketAddr::from(([127, 0, 0, 1], 80)),
            SocketAddr::from(([192, 0, 2, 1], 80)),
        ];
        let raced = race(false, &mixed, &[Attempt::Connects(0); 2]).await;
        assert_eq!(raced.end, Some(Err(io::ErrorKind::PermissionDenied)));
        assert_eq!(raced.starts, []);
    }

    /// S6: a call of any tool name of the grammar, with absent, null or object arguments, goes out under its own
    /// `Mcp-Name`; a malformed name or arguments of another type is a violation and is never sent.
    #[tokio::test(start_paused = true)]
    async fn any_listed_tool_is_admitted() {
        let long = "a".repeat(128);
        let calls = [
            (
                "microsoft_docs_search",
                r#","arguments":{"query":"System.Byte.MaxValue Field"}"#,
            ),
            (
                "microsoft_docs_fetch",
                r#","arguments":{"url":"https://example.com/","extra":1}"#,
            ),
            ("microsoft_code_sample_search", ""),
            ("Notes.Search-v2_x", r#","arguments":null"#),
            (long.as_str(), r#","arguments":{}"#),
        ];
        let mut rig = rig((1..=5)
            .map(|id| Script::Reply(json_reply(&result(id))))
            .collect());
        for (id, (name, args)) in (1u64..).zip(calls) {
            rig.send(&format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}"{args}}}}}"#
            ))
            .await;
            assert_eq!(
                rig.line().await,
                Some(format!("{}\n", result(id))),
                "{name}"
            );
        }
        let names: Vec<String> = rig
            .requests()
            .iter()
            .map(|r| {
                r.lines()
                    .find(|l| l.starts_with("Mcp-Name"))
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(names, calls.map(|(name, _)| format!("Mcp-Name: {name}")));
        let refused = [
            ("empty name", r#"{"name":""}"#.to_owned()),
            ("129 bytes", format!(r#"{{"name":"{}"}}"#, "a".repeat(129))),
            ("space", r#"{"name":"a b"}"#.to_owned()),
            ("slash", r#"{"name":"a/b"}"#.to_owned()),
            ("colon", r#"{"name":"a:b"}"#.to_owned()),
            ("CRLF", r#"{"name":"a\r\nX-Injected: 1"}"#.to_owned()),
            ("not ASCII", r#"{"name":"t\u00e9"}"#.to_owned()),
            ("not a string", r#"{"name":1}"#.to_owned()),
            ("no name", r#"{"arguments":{}}"#.to_owned()),
            (
                "arguments an array",
                r#"{"name":"a","arguments":[]}"#.to_owned(),
            ),
            (
                "arguments a string",
                r#"{"name":"a","arguments":"x"}"#.to_owned(),
            ),
            (
                "arguments a number",
                r#"{"name":"a","arguments":1}"#.to_owned(),
            ),
        ];
        for (what, params) in refused {
            let mut rig = self::rig(vec![Script::Reply(json_reply(&result(1)))]);
            rig.send(&format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{params}}}"#
            ))
            .await;
            assert_eq!(rig.line().await, None, "{what}");
            assert_eq!(rig.rec.events(), ["close Transport"], "{what}");
            assert_eq!(rig.dials(), 0, "{what}: never sent");
        }
    }

    /// S6: which call goes out is the guard's single-use decision. Behind the real guard, the call it released reaches
    /// this peer and goes out; a call it did not release is withheld, never reaches the peer and is never sent.
    #[tokio::test(start_paused = true)]
    async fn an_unreleased_line_is_not_sent() {
        use crate::broker::Principal;
        use crate::guard::{OP_KEY, SCOPE_KEY, SendCounters, Work, spawn_synth_guard};
        use crate::settings::Mode;

        let sent = Arc::new(SendCounters::default());
        let state = SynthState::for_link(
            true,
            Principal { mode: Mode::H },
            Arc::default(),
            sent.clone(),
        );
        let (connector, server) = scripted(vec![
            Script::Reply(json_reply(&result(1))),
            Script::Reply(json_reply(&result(2))),
        ]);
        let (from_peer, to_peer) = spawn(state.clone(), endpoint(LEARN_URL), connector);
        let mut pipes = spawn_synth_guard(state.clone(), from_peer, to_peer);
        let owner = state.begin_request(tokio::time::Instant::now() + Duration::from_secs(60));
        let line = |id: u64, op: u64| {
            let mut line = serde_json::to_vec(&serde_json::json!({"jsonrpc": "2.0", "id": id,
                "method": "tools/call", "params": {"name": "any_tool", "arguments": {},
                "_meta": {SCOPE_KEY: owner.serial(), OP_KEY: op}}}))
            .unwrap();
            line.push(b'\n');
            line
        };
        let work = Work::Call {
            name: "any_tool".to_owned(),
            arguments: serde_json::json!({}),
        };
        let (_, op) = state
            .issue(&owner, work, state.generation())
            .expect("a decision");
        pipes.rmcp_output.write_all(&line(1, op)).await.unwrap();
        for _ in 0..1000 {
            if !server.log.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let released = String::from_utf8_lossy(&server.log.lock().unwrap()[0]).into_owned();
        assert!(released.contains("Mcp-Name: any_tool\r\n"), "{released}");
        // A second call of the same tool with no decision issued for it.
        pipes
            .rmcp_output
            .write_all(&line(2, u64::MAX))
            .await
            .unwrap();
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            sent.withheld.load(Ordering::Relaxed),
            1,
            "the guard withheld it"
        );
        assert_eq!(
            server.dials.load(Ordering::SeqCst),
            1,
            "nothing more was dialed"
        );
        assert_eq!(server.log.lock().unwrap().len(), 1, "nothing more was sent");
    }

    /// S11 D4: a close-delimited error body (no `Content-Length`, not chunked) is a violation, whatever it holds.
    #[tokio::test(start_paused = true)]
    async fn d4_close_delimited_error_body_is_a_violation() {
        let error = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"m"}}"#;
        let replies = [
            (
                "json error",
                http(
                    "400 Bad Request",
                    &["Content-Type: application/json"],
                    error.as_bytes(),
                ),
            ),
            (
                "html",
                http(
                    "500 Internal Server Error",
                    &["Content-Type: text/html"],
                    b"<h1>x",
                ),
            ),
            ("empty", http("503 Service Unavailable", &[], b"")),
        ];
        for (name, reply) in replies {
            let mut rig = rig(vec![Script::Reply(reply)]);
            rig.send(&list(1)).await;
            assert_eq!(rig.line().await, None, "{name}: nothing reaches the guard");
            assert_eq!(rig.rec.events(), ["started 1", "close Transport"], "{name}");
        }
    }

    /// S11 D4: an error body of any media type within its cap that is no JSON-RPC error for the request ends only that
    /// request with no reply, and the binding stays open for the next one.
    #[tokio::test(start_paused = true)]
    async fn d4_non_json_error_body_fails_only_the_request() {
        let error = |id: u64| {
            format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-1,"message":"m"}}}}"#)
        };
        let framed = |status: &str, media: Option<&str>, body: &str| {
            let len = format!("Content-Length: {}", body.len());
            let mut headers = vec![len];
            headers.extend(media.map(|m| format!("Content-Type: {m}")));
            let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
            http(status, &headers, body.as_bytes())
        };
        let replies = [
            (
                "404 html",
                framed("404 Not Found", Some("text/html"), "<h1>x"),
            ),
            (
                "500 text",
                framed("500 Internal Server Error", Some("text/plain"), "oops"),
            ),
            ("401 empty", framed("401 Unauthorized", None, "")),
            ("429 empty", framed("429 Too Many Requests", None, "")),
            ("503 empty", framed("503 Service Unavailable", None, "")),
            ("202 empty", framed("202 Accepted", None, "")),
            (
                "another id",
                framed(
                    "500 Internal Server Error",
                    Some("application/json"),
                    &error(9),
                ),
            ),
            (
                "no media type",
                framed("500 Internal Server Error", None, &error(1)),
            ),
            (
                "text media type",
                framed("400 Bad Request", Some("text/plain"), &error(1)),
            ),
            (
                "no id",
                framed(
                    "400 Bad Request",
                    Some("application/json"),
                    r#"{"error":"bad"}"#,
                ),
            ),
            (
                "chunked html",
                http(
                    "502 Bad Gateway",
                    &["Content-Type: text/html", "Transfer-Encoding: chunked"],
                    b"5\r\n<h1>x\r\n0\r\n\r\n",
                ),
            ),
        ];
        for (name, reply) in replies {
            let mut rig = rig(vec![
                Script::Reply(reply),
                Script::Reply(json_reply(&result(2))),
            ]);
            rig.send(&list(1)).await;
            rig.rec.wait(2).await;
            assert_eq!(
                rig.rec.events(),
                ["started 1", "failed 1"],
                "{name}: no reply"
            );
            rig.send(&list(2)).await;
            assert_eq!(
                rig.line().await,
                Some(format!("{}\n", result(2))),
                "{name}: still open"
            );
            assert_eq!(
                rig.rec.events(),
                ["started 1", "failed 1", "started 2"],
                "{name}"
            );
        }
    }

    /// S11 D4: an error body over its 64 KiB cap, declared or read, is a limit and never truncated.
    #[tokio::test(start_paused = true)]
    async fn d4_over_cap_error_body_is_a_limit() {
        let declared = http(
            "500 Internal Server Error",
            &[
                "Content-Type: application/json",
                &format!("Content-Length: {}", ERROR_BODY_CAP + 1),
            ],
            &vec![b' '; ERROR_BODY_CAP + 1],
        );
        let mut chunked = Vec::new();
        for size in [ERROR_BODY_CAP, 1] {
            chunked.extend_from_slice(format!("{size:x}\r\n").as_bytes());
            chunked.resize(chunked.len() + size, b' ');
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let read = http(
            "500 Internal Server Error",
            &[
                "Content-Type: application/json",
                "Transfer-Encoding: chunked",
            ],
            &chunked,
        );
        for (name, reply) in [("declared", declared), ("read", read)] {
            let mut rig = rig(vec![Script::Reply(reply)]);
            rig.send(&list(1)).await;
            assert_eq!(rig.line().await, None, "{name}: nothing reaches the guard");
            assert_eq!(rig.rec.events(), ["started 1", "refused 1"], "{name}");
        }
    }

    /// S11 D5: a line over its cap is refused even when its CRLF is already buffered; a line within the cap whose CRLF
    /// is split across reads is accepted.
    #[tokio::test]
    async fn d5_crlf_line_over_cap_is_refused() {
        let mut over = Wire {
            io: &b""[..],
            buf: b"12345\r\nrest".to_vec(),
            total: 0,
        };
        assert!(matches!(over.crlf_line(4).await, Err(Fail::Violation)));
        let mut split = Wire {
            io: &b"\nrest"[..],
            buf: b"1234\r".to_vec(),
            total: 0,
        };
        assert_eq!(split.crlf_line(4).await.ok(), Some(b"1234".to_vec()));
        assert_eq!(split.buf, b"rest");
    }

    /// The host of the Learn entry.
    const HOST: &str = "learn.microsoft.com";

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
    fn the_tls_client_hello_is_tls13_only_with_the_entry_name_and_nothing_resumable() {
        let hello = client_hello();
        let exts = extensions(&hello);
        let get = |kind: u16| {
            exts.iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, d)| d.clone())
        };
        // supported_versions: one entry, TLS 1.3.
        assert_eq!(get(43), Some(vec![2, 0x03, 0x04]));
        // server_name: exactly the entry's host.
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

    // ---- P4b: the session peer (S1 to S5) ----

    fn initialize(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"initialize","params":{{}}}}"#)
    }

    const INITIALIZED_LINE: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

    fn init_result(id: u64, version: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":"{version}","capabilities":{{}},"serverInfo":{{"name":"s","version":"1"}}}}}}"#
        )
    }

    fn init_reply(id: u64, version: &str, session: &[&str]) -> Vec<u8> {
        let body = init_result(id, version);
        let len = format!("Content-Length: {}", body.len());
        let ids: Vec<String> = session
            .iter()
            .map(|s| format!("Mcp-Session-Id: {s}"))
            .collect();
        let mut headers = vec!["Content-Type: application/json", len.as_str()];
        headers.extend(ids.iter().map(String::as_str));
        http("200 OK", &headers, body.as_bytes())
    }

    fn accepted() -> Vec<u8> {
        http("202 Accepted", &["Content-Length: 0"], b"")
    }

    /// A rig whose discover (id 1) was answered with a legacy signal.
    async fn legacy_rig(mut script: Vec<Script>) -> Rig {
        script.insert(
            0,
            Script::Reply(http("405 Method Not Allowed", &["Content-Length: 0"], b"")),
        );
        let mut rig = rig(script);
        rig.send(&discover(1)).await;
        assert_eq!(rig.line().await, Some(format!("{MADE}\n")));
        rig
    }

    /// The one line the peer makes for a legacy signal: fixed text.
    const MADE: &str =
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}"#;

    #[tokio::test(start_paused = true)]
    async fn the_made_line_has_fixed_text_whatever_the_server_said() {
        let body =
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"SERVER-TEXT-CANARY"}}"#;
        let len = format!("Content-Length: {}", body.len());
        let mut rig = rig(vec![Script::Reply(http(
            "400 Bad Request",
            &["Content-Type: application/json", &len],
            body.as_bytes(),
        ))]);
        rig.send(&discover(1)).await;
        assert_eq!(rig.line().await, Some(format!("{MADE}\n")));
    }

    #[tokio::test(start_paused = true)]
    async fn initialize_and_initialized_are_admitted_once() {
        let mut rig = legacy_rig(vec![
            Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
            Script::Reply(accepted()),
        ])
        .await;
        rig.send(&initialize(2)).await;
        assert_eq!(
            rig.line().await,
            Some(format!("{}\n", init_result(2, "2025-11-25")))
        );
        rig.send(INITIALIZED_LINE).await;
        rig.rec.wait(3).await;
        assert_eq!(
            rig.rec.events(),
            ["started 1", "started 2", "started up Opened"]
        );
        // A second initialize is a negotiation refusal before any byte.
        rig.send(&initialize(3)).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.dials(), 3);
        assert_eq!(rig.rec.events().last().unwrap(), "close Negotiation");
    }

    #[tokio::test(start_paused = true)]
    async fn initialized_before_the_initialize_reply_is_a_violation() {
        let mut rig = legacy_rig(vec![Script::Reply(init_reply(2, "2025-11-25", &[]))]).await;
        rig.send(INITIALIZED_LINE).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events().last().unwrap(), "close Transport");
        assert_eq!(rig.dials(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_revision_sends_no_initialized() {
        let mut rig =
            legacy_rig(vec![Script::Reply(init_reply(2, "2024-11-05", &["sid-1"]))]).await;
        rig.send(&initialize(2)).await;
        let _ = rig.line().await;
        rig.send(INITIALIZED_LINE).await;
        rig.rec.wait(4).await;
        assert_eq!(rig.dials(), 2, "no initialized POST");
        assert!(rig.rec.events().contains(&"started up Refused".to_owned()));
        assert!(!rig.rec.events().contains(&"started up Opened".to_owned()));
    }

    #[test]
    fn opaque_values_are_never_printed() {
        let secret = Opaque("sess-canary-1".to_owned());
        assert!(!format!("{secret:?}").contains("canary"));
        let head = Head {
            status: 200,
            media: None,
            length: None,
            chunked: false,
            sessions: vec!["sess-canary-1".to_owned()],
        };
        assert!(head.session_id().is_ok());
    }

    #[test]
    fn session_id_rows() {
        let head = |sessions: &[&str]| Head {
            status: 200,
            media: None,
            length: None,
            chunked: false,
            sessions: sessions.iter().map(|s| (*s).to_owned()).collect(),
        };
        assert!(matches!(head(&[]).session_id(), Ok(None)));
        assert!(matches!(head(&["a"]).session_id(), Ok(Some(_))));
        assert!(matches!(
            head(&[&"x".repeat(300)]).session_id(),
            Ok(Some(_))
        ));
        for bad in [vec![""], vec!["a b"], vec!["a\u{e9}"], vec!["a", "a"]] {
            assert!(head(&bad).session_id().is_err(), "{bad:?}");
        }
    }

    fn cursor_of(stream: &str) -> (Option<String>, u64) {
        let mut sse = Sse::default();
        assert!(sse.push(stream.as_bytes()).is_ok());
        (sse.cursor().map(|c| c.0), sse.retry())
    }

    #[test]
    fn resume_cursor_rows() {
        assert_eq!(cursor_of("id: 7\ndata:\n\n").0.as_deref(), Some("7"));
        assert_eq!(cursor_of("id:7\n\n").0.as_deref(), Some("7"));
        // The last id wins; an empty one clears; an unusable one leaves none.
        assert_eq!(cursor_of("id: 7\nid: 8\n\n").0.as_deref(), Some("8"));
        assert_eq!(cursor_of("id: 7\nid:\n\n").0, None);
        assert_eq!(cursor_of("id: a b\n\n").0, None);
        assert_eq!(cursor_of("id: 7\nid: a b\n\n").0, None);
        assert_eq!(cursor_of("id: a\u{0}b\n\n").0, None);
        assert_eq!(cursor_of("id: \u{e9}\n\n").0, None);
        // retry: digits only and in range; the last valid one stands; else 1 s.
        assert_eq!(cursor_of("data:\n\n").1, 1000);
        assert_eq!(cursor_of("retry: 250\n\n").1, 250);
        assert_eq!(cursor_of("retry: 0\n\n").1, 0);
        assert_eq!(cursor_of("retry: 250\nretry: x\n\n").1, 250);
        assert_eq!(cursor_of("retry: -5\n\n").1, 1000);
        assert_eq!(cursor_of("retry: 99999999999999999999999\n\n").1, 1000);
        assert_eq!(cursor_of("retry: 1.5\n\n").1, 1000);
    }

    #[test]
    fn the_resume_head_is_bounded_and_carries_what_s2_names() {
        let ep = endpoint(LEARN_URL);
        let cursor = Opaque("7".to_owned());
        let sid = Opaque("s".to_owned());
        let get = String::from_utf8(get_bytes(&ep, Era::V20250618, Some(&sid), &cursor).unwrap())
            .unwrap();
        assert_eq!(
            get,
            "GET /api/mcp HTTP/1.1\r\nHost: learn.microsoft.com\r\nAccept: text/event-stream\r\n\
             Accept-Encoding: identity\r\nConnection: close\r\nMCP-Protocol-Version: 2025-06-18\r\n\
             Mcp-Session-Id: s\r\nLast-Event-ID: 7\r\n\r\n"
        );
        let long = Opaque("a".repeat(HEAD_CAP));
        assert!(get_bytes(&ep, Era::V20250618, Some(&sid), &long).is_none());
    }

    /// A start request over a cap still ends the link: there is no binding to keep (long-parallel-runs S3).
    #[tokio::test(start_paused = true)]
    async fn a_start_request_over_a_cap_still_latches() {
        let body = padded_reply(1, LINE_CAP + 1);
        let mut rig = rig(vec![Script::Reply(json_reply(&body))]);
        rig.send(&discover(1)).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(
            rig.rec.events(),
            ["started 1", "limit 1", "close Transport"]
        );

        let body = padded_reply(2, LINE_CAP + 1);
        let mut rig = legacy_rig(vec![Script::Reply(json_reply(&body))]).await;
        rig.send(&initialize(2)).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events().last().unwrap(), "close Transport");
    }

    /// RAW_CAP counts the POST and every resume GET together: it is not reset when the connection changes.
    #[tokio::test(start_paused = true)]
    async fn the_raw_cap_runs_across_resume_connections() {
        let comment = format!(": {}\n", "x".repeat(400 * 1024));
        let cut = |id: u32| sse_reply(&format!("{comment}id: {id}\nretry: 0\ndata:\n\n"));
        let mut rig = legacy_rig(vec![
            Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
            Script::Reply(accepted()),
            Script::Reply(cut(1)),
            Script::Reply(cut(2)),
            Script::Reply(cut(3)),
            Script::Reply(cut(4)),
        ])
        .await;
        rig.send(&initialize(2)).await;
        let _ = rig.line().await;
        rig.send(INITIALIZED_LINE).await;
        rig.rec.wait(3).await;
        rig.send(&call(5)).await;
        assert_eq!(rig.line().await, None);
        let events = rig.rec.events();
        assert!(events.contains(&"resume 5".to_owned()), "{events:?}");
        assert_eq!(events.last().unwrap(), "refused 5", "{events:?}");
        assert!(
            rig.dials() < 8,
            "the cap ended it before the sixth connection"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_404_to_a_get_with_a_session_is_a_session_loss() {
        let mut rig = legacy_rig(vec![
            Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
            Script::Reply(accepted()),
            Script::Reply(sse_reply("id: 1\nretry: 0\ndata:\n\n")),
            Script::Reply(http("404 Not Found", &["Content-Length: 0"], b"")),
        ])
        .await;
        rig.send(&initialize(2)).await;
        let _ = rig.line().await;
        rig.send(INITIALIZED_LINE).await;
        rig.rec.wait(3).await;
        rig.send(&call(5)).await;
        assert_eq!(rig.line().await, None);
        let events = rig.rec.events();
        assert!(events.contains(&"session lost".to_owned()), "{events:?}");
        assert_eq!(events.last().unwrap(), "close Exited");
    }

    // ---- P4b: resume, violations in a resumed stream, session ID sizes ----

    /// Initializes a legacy rig whose scripts start with the `initialize` reply and the 202 (three events at the end).
    async fn open_link(rig: &mut Rig) {
        rig.send(&initialize(2)).await;
        assert!(rig.line().await.is_some());
        rig.send(INITIALIZED_LINE).await;
        rig.rec.wait(3).await;
    }

    fn gets(rig: &Rig) -> usize {
        rig.requests()
            .iter()
            .filter(|r| r.starts_with("GET "))
            .count()
    }

    /// S4: a cancel while the peer waits out `retry` (at 2 s of 60 s, and one millisecond before the GET would go) ends the
    /// request with no GET, no report and no close; the peer goes on with the next request.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_during_the_resume_wait_sends_no_get() {
        for (retry, cancel_at) in [
            (60_000u64, Duration::from_secs(2)),
            (5_000, Duration::from_millis(4_999)),
        ] {
            let mut rig = legacy_rig(vec![
                Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
                Script::Reply(accepted()),
                Script::Reply(sse_reply(&format!("id: 1\nretry: {retry}\ndata:\n\n"))),
                Script::Reply(json_reply(&result(6))),
            ])
            .await;
            open_link(&mut rig).await;
            rig.send(&call(5)).await;
            tokio::time::sleep(cancel_at).await;
            assert_eq!(rig.dials(), 4, "the POST's connection only");
            rig.send(&cancel(5)).await;
            tokio::time::sleep(Duration::from_secs(120)).await;
            assert_eq!(gets(&rig), 0);
            assert_eq!(rig.dials(), 4, "no connection for a GET after the cancel");
            let events = rig.rec.events();
            assert_eq!(events.last().unwrap(), "started 5", "{events:?}");
            // The peer goes on: the next request is served on the open binding.
            rig.send(&list(6)).await;
            assert_eq!(rig.line().await, Some(format!("{}\n", result(6))));
        }
    }

    /// S4: the guard's answer immediately before the GET decides: once it says the request is gone, nothing is
    /// written, nothing is reported and the binding stays open.
    #[tokio::test(start_paused = true)]
    async fn a_resume_the_guard_no_longer_wants_is_never_written() {
        let mut rig = legacy_rig(vec![
            Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
            Script::Reply(accepted()),
            Script::Reply(sse_reply("id: 1\nretry: 0\ndata:\n\n")),
            Script::Reply(sse_reply("data: {}\n\n")),
            Script::Reply(json_reply(&result(6))),
        ])
        .await;
        open_link(&mut rig).await;
        rig.rec.gone.store(true, Ordering::SeqCst);
        rig.send(&call(5)).await;
        rig.rec.wait(4).await;
        assert_eq!(rig.rec.events().last().unwrap(), "resume 5");
        assert_eq!(gets(&rig), 0, "the GET was never written");
        rig.rec.gone.store(false, Ordering::SeqCst);
        rig.send(&list(6)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(6))));
    }

    /// S4: a JSON-RPC request or a JSON array inside a resumed stream is a violation that closes the binding.
    #[tokio::test(start_paused = true)]
    async fn a_server_request_or_an_array_in_a_resumed_stream_is_a_violation() {
        for (name, event) in [
            (
                "server request",
                r#"{"jsonrpc":"2.0","id":99,"method":"sampling/createMessage"}"#,
            ),
            ("array", r#"[{"jsonrpc":"2.0","id":5,"result":{}}]"#),
        ] {
            let mut rig = legacy_rig(vec![
                Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
                Script::Reply(accepted()),
                Script::Reply(sse_reply("id: 1\nretry: 0\ndata:\n\n")),
                Script::Reply(sse_reply(&format!("data: {event}\n\n"))),
            ])
            .await;
            open_link(&mut rig).await;
            rig.send(&call(5)).await;
            assert_eq!(rig.line().await, None, "{name}");
            let events = rig.rec.events();
            assert_eq!(
                events.last().unwrap(),
                "close Transport",
                "{name}: {events:?}"
            );
            assert_eq!(gets(&rig), 1, "{name}");
        }
    }

    /// S4: 2026-07-28 has no resume: a stream cut before the reply ends only its request, with no second connection.
    #[tokio::test(start_paused = true)]
    async fn a_cut_modern_stream_has_no_resume() {
        let mut rig = rig(vec![
            Script::Reply(sse_reply("id: 7\nretry: 0\ndata:\n\n")),
            Script::Reply(sse_reply("data: {}\n\n")),
        ]);
        rig.send(&call(5)).await;
        rig.rec.wait(2).await;
        assert_eq!(rig.rec.events(), ["started 5", "failed 5"]);
        assert_eq!(rig.dials(), 1);
    }

    /// S2: an ID that fits the reply head is used whatever its length; one that pushes the head over the 16 KiB cap is a
    /// violation of the head, never a truncated or partial ID.
    #[tokio::test(start_paused = true)]
    async fn session_ids_are_bounded_only_by_the_head_cap() {
        let long = "a".repeat(15_000);
        let mut rig = legacy_rig(vec![
            Script::Reply(init_reply(2, "2025-11-25", &[long.as_str()])),
            Script::Reply(accepted()),
            Script::Reply(json_reply(&result(5))),
        ])
        .await;
        open_link(&mut rig).await;
        rig.send(&list(5)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(5))));
        let sent = rig.requests();
        assert!(
            sent.last()
                .unwrap()
                .contains(&format!("Mcp-Session-Id: {long}\r\n"))
        );
        let over = "a".repeat(17_000);
        let mut rig = legacy_rig(vec![Script::Reply(init_reply(
            2,
            "2025-11-25",
            &[over.as_str()],
        ))])
        .await;
        rig.send(&initialize(2)).await;
        assert_eq!(rig.line().await, None);
        assert_eq!(rig.rec.events().last().unwrap(), "close Transport");
    }

    /// S4: a stream cut inside a framed body (a chunked body with no last chunk, a body shorter than its
    /// `Content-Length`) with a usable cursor is resumed like a close-delimited one, on the POST and on each GET: one POST,
    /// two GETs, the final reply. A framing violation or a missing cursor is not resumed.
    #[tokio::test(start_paused = true)]
    async fn a_framed_stream_cut_mid_body_is_resumed() {
        let chunked_cut = |events: &str| {
            let mut body = format!("{:x}\r\n{events}\r\n", events.len()).into_bytes();
            body.extend_from_slice(b"");
            http(
                "200 OK",
                &[
                    "Content-Type: text/event-stream",
                    "Transfer-Encoding: chunked",
                ],
                &body,
            )
        };
        let length_cut = |events: &str| {
            http(
                "200 OK",
                &["Content-Type: text/event-stream", "Content-Length: 4000"],
                events.as_bytes(),
            )
        };
        let mut rig = legacy_rig(vec![
            Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
            Script::Reply(accepted()),
            Script::Reply(chunked_cut("id: 1\nretry: 0\ndata:\n\n")),
            Script::Reply(length_cut("id: 2\nretry: 0\n\n")),
            Script::Reply(sse_reply(&format!("data: {}\n\n", result(5)))),
        ])
        .await;
        open_link(&mut rig).await;
        rig.send(&call(5)).await;
        assert_eq!(rig.line().await, Some(format!("{}\n", result(5))));
        assert_eq!(gets(&rig), 2);
        let posts = rig
            .requests()
            .iter()
            .filter(|r| r.starts_with("POST ") && r.contains("tools/call"))
            .count();
        assert_eq!(posts, 1, "the POST is never re-sent");
        let sent = rig.requests();
        assert!(
            sent[4].contains("Last-Event-ID: 1\r\n") && sent[5].contains("Last-Event-ID: 2\r\n")
        );
        // No cursor, and a framing violation, are not resumed.
        let bad_chunk = http(
            "200 OK",
            &[
                "Content-Type: text/event-stream",
                "Transfer-Encoding: chunked",
            ],
            b"zz\r\nid: 1\r\n",
        );
        for (name, first, closes) in [
            ("no cursor", chunked_cut("data:\n\n"), false),
            ("bad chunk size", bad_chunk, true),
        ] {
            let mut rig = legacy_rig(vec![
                Script::Reply(init_reply(2, "2025-11-25", &["sid-1"])),
                Script::Reply(accepted()),
                Script::Reply(first),
                Script::Reply(sse_reply(&format!("data: {}\n\n", result(5)))),
            ])
            .await;
            open_link(&mut rig).await;
            rig.send(&call(5)).await;
            rig.rec.wait(5).await;
            assert_eq!(gets(&rig), 0, "{name}");
            let events = rig.rec.events();
            assert_eq!(
                events.last().unwrap(),
                if closes {
                    "close Transport"
                } else {
                    "failed 5"
                },
                "{name}: {events:?}"
            );
        }
    }
}

//! The script host that a Codex App Server connects to (`codex.code_mode.v1.CodeModeHost`). Each session of the app has
//! Workers of its own, each script belongs to the session that sent it and runs once, and a script reaches only the
//! tools sent with it. Every tool call goes back through the same session, where the app decides it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use h2::RecvStream;
use h2::server::SendResponse;
use http::Request;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::grpc::{self, Answer, Bytes, Gone, Status};
use super::proto::{Complete, Execute, Fields, Message, Tool, texts};
use crate::exec::{self, Backlog, Cell, Engine, Item, Outcome, Said, Scripts, Shown, Waiting};

const SERVICE: &str = "/codex.code_mode.v1.CodeModeHost/";
/// The protocol's bound on an ID.
const MAX_ID: usize = 256;
/// Sessions one App Server may hold open, scripts one session may hold whose end nobody asked for, and scripts it may
/// run in all: their IDs are remembered, so that none runs twice.
const MAX_SESSIONS: usize = 256;
const MAX_CELLS: usize = 256;
const MAX_SCRIPTS: usize = 16 * 1024;
/// The protocol's default for a look at a script.
const YIELD: u64 = 10_000;
/// How long the Workers of a closed session may take to end by themselves.
const CLOSE: Duration = Duration::from_secs(15);

const NO_SESSION: Status = Status(5, "no such session");

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The sessions of one App Server.
pub struct Host {
    engine: Arc<Engine>,
    sessions: Mutex<HashMap<String, Arc<Open>>>,
    /// What the App Server sent and is still used.
    received: Arc<Backlog>,
    answered: AtomicU64,
}

/// A message on its way to the app, with the invocation it makes.
type Told = Waiting<(Message, Option<String>)>;

struct Open {
    id: String,
    scripts: Arc<Scripts>,
    /// The session's event stream. It ends when the last of these goes.
    events: Mutex<Option<mpsc::UnboundedSender<Told>>>,
    calls: Mutex<Calls>,
    /// The scripts by their cell IDs, each with its execution ID.
    cells: Mutex<HashMap<String, (Cell, String)>>,
    /// Every execution ID ever used here, as two hashes under keys of this session.
    used: Mutex<HashSet<[u64; 2]>>,
    keys: [RandomState; 2],
    /// Calls the app has not answered: the script and its call number.
    invocations: Mutex<HashMap<String, (Cell, u64)>>,
    waits: Mutex<Waits>,
    serial: AtomicU64,
    longest: Option<u64>,
}

/// The one subscription to a session's tool calls, and the calls made before it is there.
#[derive(Default)]
struct Calls {
    to: Option<mpsc::UnboundedSender<Told>>,
    early: VecDeque<Told>,
    /// No call is taken any more.
    over: bool,
}

/// Requests on their own streams can overtake each other, so a word about a look may come before the look.
#[derive(Default)]
struct Waits {
    /// Each wait, kept after its answer until the next one of its script: it can still be cancelled then.
    known: HashMap<String, Watch>,
    cancelled: HashSet<String>,
    /// Looks, by wait or execution ID, that are to end as soon as they come.
    early: HashSet<String>,
}

struct Watch {
    cell: String,
    script: Cell,
    done: bool,
}

/// Remembers an ID that may never come: the oldest of these are of no use any more.
fn remember(ids: &mut HashSet<String>, id: String) {
    if ids.len() >= MAX_CELLS {
        ids.clear();
    }
    ids.insert(id);
}

/// Unique, not secret: only the verified App Server is ever read.
pub fn unique() -> u64 {
    RandomState::new().hash_one(0_u8)
}

/// An ID in the form of a UUID, as the protocol asks for a call or a notification.
fn uuid(serial: u64) -> String {
    let (a, b) = (unique(), unique());
    format!(
        "{:08x}-{:04x}-8{:03x}-8{:03x}-{:012x}",
        a as u32,
        (a >> 32) as u16,
        (a >> 48) & 0xFFF,
        b & 0xFFF,
        ((b >> 12) << 24 | serial & 0xFF_FFFF) & 0xFFFF_FFFF_FFFF
    )
}

fn id(text: &str) -> Result<(), Status> {
    if text.is_empty() || text.len() > MAX_ID {
        return Err(Status(3, "an ID is empty or too long"));
    }
    Ok(())
}

impl Host {
    pub fn new(engine: Arc<Engine>) -> Arc<Self> {
        Arc::new(Self {
            engine,
            sessions: Mutex::default(),
            received: Arc::default(),
            answered: AtomicU64::new(0),
        })
    }

    /// How many calls of scripts that run here got the app's answer.
    pub fn answered(&self) -> u64 {
        self.answered.load(Ordering::Relaxed)
    }

    /// Serves one connection of the App Server until it ends. Its open sessions end with it.
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(self: Arc<Self>, io: S) {
        let Some(mut connection) = grpc::open(io).await else {
            return;
        };
        // Dropped with the connection: what still answers it has nobody to answer.
        let mut requests = JoinSet::new();
        loop {
            tokio::select! {
                next = connection.accept() => match next {
                    Some(Ok((request, respond))) => {
                        requests.spawn(self.clone().answer(request, respond));
                    }
                    _ => return,
                },
                Some(_) = requests.join_next() => {}
            }
        }
    }

    /// Ends every session, for the App Server's own end.
    pub async fn close(&self) {
        let all: Vec<_> = lock(&self.sessions).drain().map(|(_, open)| open).collect();
        let mut ends = JoinSet::new();
        for open in all {
            ends.spawn(async move { open.end().await });
        }
        while ends.join_next().await.is_some() {}
    }

    fn session(&self, id: &str) -> Result<Arc<Open>, Status> {
        lock(&self.sessions).get(id).cloned().ok_or(NO_SESSION)
    }

    async fn end(&self, id: &str) {
        let open = lock(&self.sessions).remove(id);
        if let Some(open) = open {
            open.end().await;
        }
    }

    async fn answer(self: Arc<Self>, request: Request<RecvStream>, respond: SendResponse<Bytes>) {
        let method = request
            .uri()
            .path()
            .strip_prefix(SERVICE)
            .unwrap_or("")
            .to_owned();
        let received = match grpc::read(request, &self.received).await {
            Ok(received) => received,
            Err(status) => return grpc::refuse(respond, status),
        };
        let message = &received.item[..];
        let done = match &*method {
            "OpenSession" => return self.open(message, respond).await,
            "SubscribeToToolCalls" => return self.subscribe(message, respond).await,
            "Execute" => {
                // The script's own copy lives on; a long look must not keep the request too.
                let request = Execute::read(message);
                drop(received);
                return self.execute(request, respond).await;
            }
            "Wait" => return self.wait(message, respond).await,
            "Terminate" => return self.terminate(message, respond).await,
            "CompleteToolCall" => self.complete(message),
            "CloseSession" => match texts(message, [1]) {
                Ok([id]) => {
                    self.end(&id).await;
                    Ok(Message::default())
                }
                Err(bad) => Err(bad.into()),
            },
            "YieldObservation" => self.yield_now(message),
            "CancelWait" => self.cancel_wait(message),
            "AcknowledgeNotification" => Ok(Message::default()),
            _ => Err(Status(12, "not implemented")),
        };
        finish(respond, done).await;
    }

    async fn open(&self, message: &[u8], respond: SendResponse<Bytes>) {
        let limits = || -> Result<_, Status> {
            let (mut beat, mut longest) = (0, None);
            let mut fields = Fields(message);
            while let Some((number, field)) = fields.field()? {
                match number {
                    1 => {
                        let mut limits = Fields(field.bytes()?);
                        while let Some((number, field)) = limits.field()? {
                            if number == 1 {
                                longest = Some(field.number()?);
                            }
                        }
                    }
                    5 => beat = field.number()?,
                    _ => {}
                }
            }
            Ok((beat, longest))
        };
        let (beat, longest) = match limits() {
            Ok(limits) => limits,
            Err(status) => return grpc::refuse(respond, status),
        };
        let id = format!("{:016x}{:016x}", unique(), unique());
        let (events, heard) = mpsc::unbounded_channel();
        let opened = Message::default().text(1, &id);
        let open = Arc::new(Open {
            id: id.clone(),
            scripts: self.engine.session(),
            events: Mutex::new(Some(events)),
            calls: Mutex::default(),
            cells: Mutex::default(),
            used: Mutex::default(),
            keys: [RandomState::new(), RandomState::new()],
            invocations: Mutex::default(),
            waits: Mutex::default(),
            serial: AtomicU64::new(0),
            longest,
        });
        {
            let mut sessions = lock(&self.sessions);
            if sessions.len() >= MAX_SESSIONS {
                return grpc::refuse(respond, Status(8, "too many open sessions"));
            }
            sessions.insert(id.clone(), open.clone());
        }
        open.say(1, &opened);
        // The stream is the session's lease: without it no script goes on. The guard also acts when the connection's
        // end drops this task.
        let _lease = Lease {
            host: self,
            id: &id,
        };
        let heartbeat = Message::default().message(6, &Message::default());
        stream(&open, respond, heard, beat, heartbeat).await;
    }

    async fn subscribe(&self, message: &[u8], respond: SendResponse<Bytes>) {
        let read = || -> Result<_, Status> {
            let (mut id, mut beat, mut filtered) = (String::new(), 0, false);
            let mut fields = Fields(message);
            while let Some((number, field)) = fields.field()? {
                match number {
                    1 => id = field.text()?,
                    2 => filtered = true,
                    4 => beat = field.number()?,
                    _ => {}
                }
            }
            if filtered {
                return Err(Status(12, "a filtered subscription is not implemented"));
            }
            let open = self.session(&id)?;
            let (to, heard) = mpsc::unbounded_channel();
            let mut calls = lock(&open.calls);
            if calls.over {
                return Err(NO_SESSION);
            }
            if calls.to.is_some() {
                return Err(Status(9, "the session has a subscription"));
            }
            for call in std::mem::take(&mut calls.early) {
                let _ = to.send(call);
            }
            calls.to = Some(to);
            drop(calls);
            Ok((open, id, beat, heard))
        };
        match read() {
            Ok((open, id, beat, heard)) => {
                // Without its subscription a session can answer no call.
                let _lease = Lease {
                    host: self,
                    id: &id,
                };
                let heartbeat = Message::default()
                    .text(1, &id)
                    .message(11, &Message::default());
                stream(&open, respond, heard, beat, heartbeat).await;
            }
            Err(status) => grpc::refuse(respond, status),
        }
    }

    async fn execute(
        &self,
        request: Result<Execute, super::proto::Malformed>,
        respond: SendResponse<Bytes>,
    ) {
        let received = Instant::now();
        let begun = request.map_err(Status::from).and_then(|request| {
            let open = self.session(&request.session)?;
            let cell = open.begin(&request)?;
            Ok((open, request.execution, request.yield_ms, cell))
        });
        let (open, execution, yield_ms, (cell, started)) = match begun {
            Ok(begun) => begun,
            Err(status) => return grpc::refuse(respond, status),
        };
        let Ok(mut answer) = Answer::start(respond) else {
            return;
        };
        let start = Message::default().text(1, &execution).text(2, &cell);
        let sent = answer.send(&Message::default().message(1, &start)).await;
        if sent.is_err() {
            return open.missed(sent);
        }
        let end =
            |outcome: &Outcome| Message::default().message(2, &shape(&cell, outcome, received));
        let script = match started {
            Ok(script) => script,
            Err(why) => {
                // Nothing runs: the script's end is the reason.
                let end = end(&Outcome::Completed(Vec::new(), Some(why)));
                let sent = answer.send(&end).await;
                if sent.is_ok() {
                    answer.finish(grpc::OK);
                }
                return open.missed(sent);
            }
        };
        let early = lock(&open.waits).early.remove(&execution);
        let within = open.within(if early { Some(0) } else { yield_ms });
        let shown = tokio::select! {
            biased;
            () = answer.given_up() => return,
            shown = script.look(execution, within) => shown,
        };
        let sent = answer.send(&end(&shown.outcome)).await;
        if sent.is_ok() {
            answer.finish(grpc::OK);
        }
        open.settle(shown, sent);
    }

    async fn wait(&self, message: &[u8], respond: SendResponse<Bytes>) {
        let received = Instant::now();
        let read = || -> Result<_, Status> {
            let [session, cell, wait] = texts(message, [1, 2, 3])?;
            let mut within = None;
            let mut fields = Fields(message);
            while let Some((number, field)) = fields.field()? {
                if number == 4 {
                    within = Some(field.number()?);
                }
            }
            id(&wait)?;
            let open = self.session(&session)?;
            let script = open.script(&cell);
            let mut waits = lock(&open.waits);
            if waits.cancelled.remove(&wait) {
                return Err(Status(1, "the wait was cancelled"));
            }
            if waits.early.remove(&wait) {
                within = None;
            }
            if let Some(script) = script.clone() {
                waits
                    .known
                    .retain(|_, watch| !(watch.script.gone() || watch.done && watch.cell == cell));
                let watch = Watch {
                    cell: cell.clone(),
                    script,
                    done: false,
                };
                waits.known.insert(wait.clone(), watch);
            }
            drop(waits);
            Ok((open, cell, wait, script, within.unwrap_or(0)))
        };
        let (open, cell, wait, script, within) = match read() {
            Ok(read) => read,
            Err(status) => return grpc::refuse(respond, status),
        };
        let Some(script) = script else {
            let missing = waited(&cell, &Outcome::Missing, received);
            return finish(respond, missing).await;
        };
        let _watching = Watching(&open, &wait);
        let mut respond = respond;
        let shown = tokio::select! {
            biased;
            _ = std::future::poll_fn(|cx| respond.poll_reset(cx)) => return,
            shown = script.look(wait.clone(), open.within(Some(within))) => shown,
        };
        match waited(&cell, &shown.outcome, received) {
            Ok(message) => {
                let sent = grpc::reply(respond, &message).await;
                open.settle(shown, sent);
            }
            Err(status) => grpc::refuse(respond, status),
        }
    }

    async fn terminate(&self, message: &[u8], respond: SendResponse<Bytes>) {
        let received = Instant::now();
        let read = || -> Result<_, Status> {
            let [session, cell] = texts(message, [1, 2])?;
            let open = self.session(&session)?;
            let script = open.script(&cell);
            Ok((open, cell, script))
        };
        let (open, cell, script) = match read() {
            Ok(read) => read,
            Err(status) => return grpc::refuse(respond, status),
        };
        let Some(script) = script else {
            let missing = waited(&cell, &Outcome::Missing, received);
            return finish(respond, missing).await;
        };
        let shown = script.terminate().await;
        if let Ok(message) = waited(&cell, &shown.outcome, received) {
            let sent = grpc::reply(respond, &message).await;
            open.settle(shown, sent);
        }
    }

    fn complete(&self, message: &[u8]) -> Result<Message, Status> {
        let done = Complete::read(message)?;
        let open = self.session(&done.session)?;
        let answer = done.answer.ok_or(Status(3, "the call has no outcome"))?;
        // An answer that crossed the script's end finds no call: that is no fault of the app.
        let call = lock(&open.invocations).remove(&done.invocation);
        if let Some((script, call)) = call {
            self.answered.fetch_add(1, Ordering::Relaxed);
            script.answer(call, answer);
        }
        Ok(Message::default())
    }

    fn yield_now(&self, message: &[u8]) -> Result<Message, Status> {
        let [session, execution, wait] = texts(message, [1, 2, 3])?;
        let open = self.session(&session)?;
        // Held for the whole: the look must find either its script told or its ID here.
        let mut waits = lock(&open.waits);
        let (script, look, is_past) = if execution.is_empty() {
            let script = waits.known.get(&wait).map(|watch| watch.script.clone());
            (script, wait, false)
        } else {
            let is_past = lock(&open.used).contains(&open.print(&execution));
            let cells = lock(&open.cells);
            let script = cells.values().find(|(_, own)| *own == execution);
            (script.map(|(script, _)| script.clone()), execution, is_past)
        };
        id(&look)?;
        match script {
            Some(script) => script.yield_now(look),
            None if is_past => {}
            None => remember(&mut waits.early, look),
        }
        Ok(Message::default())
    }

    fn cancel_wait(&self, message: &[u8]) -> Result<Message, Status> {
        let [session, wait] = texts(message, [1, 2])?;
        id(&wait)?;
        let open = self.session(&session)?;
        let mut waits = lock(&open.waits);
        match waits.known.remove(&wait) {
            Some(watch) => watch.script.forget(wait),
            None => remember(&mut waits.cancelled, wait),
        }
        Ok(Message::default())
    }
}

/// Answers a request whose answer nobody waits to have again.
async fn finish(respond: SendResponse<Bytes>, done: Result<Message, Status>) {
    match done {
        Ok(message) => drop(grpc::reply(respond, &message).await),
        Err(status) => grpc::refuse(respond, status),
    }
}

/// Marks a wait as answered, however its request ends.
struct Watching<'a>(&'a Open, &'a str);

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        if let Some(watch) = lock(&self.0.waits).known.get_mut(self.1) {
            watch.done = true;
        }
    }
}

/// Ends the session when the stream it lives by goes, by any route.
struct Lease<'a> {
    host: &'a Host,
    id: &'a str,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let open = lock(&self.host.sessions).remove(self.id);
        if let Some(open) = open {
            open.leave();
            tokio::spawn(async move { open.end().await });
        }
    }
}

impl Open {
    fn say(self: &Arc<Self>, event: u64, message: &Message) {
        let told = self.told(Message::default().message(event, message), None);
        if let (Some(events), Some(told)) = (&*lock(&self.events), told) {
            let _ = events.send(told);
        }
    }

    /// Counts a message until it is read. An app that lets too much wait loses the session.
    fn told(self: &Arc<Self>, message: Message, call: Option<String>) -> Option<Told> {
        let size = message.0.len() + 512;
        let told = self.scripts.unread().admit((message, call), size);
        if told.is_none() {
            self.give_up();
        }
        told
    }

    /// Ends the session from here. The app notices by its streams and opens another.
    fn give_up(self: &Arc<Self>) {
        self.leave();
        let open = self.clone();
        tokio::spawn(async move { open.end().await });
    }

    /// Settles what a look returned once its sending came to an end.
    fn settle(self: &Arc<Self>, shown: Shown, sent: Result<(), Gone>) {
        if sent.is_ok() {
            drop(shown.arrived());
        }
        self.missed(sent);
    }

    /// An App Server that does not read loses the session.
    fn missed(self: &Arc<Self>, sent: Result<(), Gone>) {
        if sent == Err(Gone::Stalled) {
            self.give_up();
        }
    }

    /// Whether the app may still be asked for this call.
    fn is_wanted(&self, invocation: &str) -> bool {
        let invocations = lock(&self.invocations);
        let call = invocations.get(invocation);
        call.is_some_and(|(script, _)| !script.is_over())
    }

    fn script(&self, cell: &str) -> Option<Cell> {
        lock(&self.cells)
            .get(cell)
            .map(|(script, _)| script.clone())
    }

    fn print(&self, execution: &str) -> [u64; 2] {
        self.keys.each_ref().map(|key| key.hash_one(execution))
    }

    /// Nothing more is told to the app or asked of it: its streams end.
    fn leave(&self) {
        self.scripts.shut();
        lock(&self.events).take();
        let mut calls = lock(&self.calls);
        calls.over = true;
        calls.to = None;
        calls.early.clear();
        drop(calls);
        lock(&self.invocations).clear();
    }

    async fn end(&self) {
        self.scripts.close(Instant::now() + CLOSE).await;
        self.leave();
        lock(&self.cells).clear();
        lock(&self.waits).known.clear();
    }

    fn within(&self, asked: Option<u64>) -> Duration {
        let asked = asked.unwrap_or(YIELD).min(self.longest.unwrap_or(u64::MAX));
        // No script runs longer than an hour, so no look needs to.
        Duration::from_millis(asked.min(3_600_000))
    }

    /// Starts the script of a request under a new cell ID. The inner error is the script's end: nothing runs.
    #[allow(clippy::type_complexity)]
    fn begin(
        self: &Arc<Self>,
        request: &Execute,
    ) -> Result<(String, Result<Cell, String>), Status> {
        id(&request.execution)?;
        id(&request.call)?;
        if request.revision {
            return Err(Status(3, "this host keeps no tool list between scripts"));
        }
        let cell = (self.serial.fetch_add(1, Ordering::Relaxed) + 1).to_string();
        let mut cells = lock(&self.cells);
        cells.retain(|_, (script, _)| !script.gone());
        if cells.len() >= MAX_CELLS {
            return Err(Status(8, "too many scripts whose end was not asked for"));
        }
        let mut used = lock(&self.used);
        let print = self.print(&request.execution);
        if used.contains(&print) {
            return Err(Status(6, "the execution ID was used before"));
        }
        if used.len() >= MAX_SCRIPTS {
            // The app opens another session for its next script.
            self.give_up();
            return Err(Status(8, "this session ran as many scripts as one may"));
        }
        used.insert(print);
        drop(used);
        let tools = request.tools.iter();
        let tools = exec::named(tools.map(|tool| (&*tool.name, &*tool.description)));
        let say = self.voice(request, cell.clone());
        let started = self.scripts.start(&request.source, &tools, say);
        match &started {
            Ok(script) => {
                cells.insert(cell.clone(), (script.clone(), request.execution.clone()));
            }
            Err(_) => self.say(5, &closed(&request.execution, &cell, 0)),
        }
        Ok((cell, started))
    }

    /// Tells the app what a script says, under the names of its request.
    fn voice(self: &Arc<Self>, request: &Execute, cell: String) -> exec::Say {
        // Weak: a script must not keep its closed session.
        let open = Arc::downgrade(self);
        let execution = request.execution.clone();
        let call_id = request.call.clone();
        let own = request.tools.iter().map(|tool| Tool {
            name: String::new(),
            description: String::new(),
            tool: tool.tool.clone(),
            namespace: tool.namespace.clone(),
            kind: tool.kind,
        });
        let tools: Vec<Tool> = own.collect();
        let sent: Mutex<HashMap<u64, String>> = Mutex::default();
        Arc::new(move |said| {
            let Some(open) = open.upgrade() else {
                return;
            };
            match said {
                Said::Call { call, tool, input } => {
                    let invocation = uuid(call);
                    // The script is in the map before its Worker can call: `begin` holds the map until then.
                    let Some(script) = open.script(&cell) else {
                        return;
                    };
                    lock(&open.invocations).insert(invocation.clone(), (script, call));
                    lock(&sent).insert(call, invocation.clone());
                    let tool = &tools[tool];
                    let mut name = Message::default().text(1, &tool.tool);
                    if let Some(namespace) = &tool.namespace {
                        name = name.text(2, namespace);
                    }
                    let mut message = Message::default()
                        .text(1, &open.id)
                        .text(2, &execution)
                        .text(3, &cell)
                        .text(4, &invocation)
                        .text(5, &format!("{cell}-{call}"))
                        .message(6, &name)
                        .number(7, tool.kind);
                    if let Some(input) = input {
                        message = message.text(8, &input);
                    }
                    let Some(told) = open.told(message.number(9, call), Some(invocation)) else {
                        return;
                    };
                    let mut calls = lock(&open.calls);
                    match &calls.to {
                        Some(to) => drop(to.send(told)),
                        None if calls.over => {}
                        None => calls.early.push_back(told),
                    }
                }
                Said::Dropped { call } => {
                    if let Some(invocation) = lock(&sent).remove(&call)
                        && lock(&open.invocations).remove(&invocation).is_some()
                    {
                        open.say(2, &Message::default().text(1, &invocation));
                    }
                }
                Said::Notify(text) => {
                    let message = Message::default()
                        .text(1, &uuid(0))
                        .text(2, &execution)
                        .text(3, &cell)
                        .text(4, &call_id)
                        .text(5, &text);
                    open.say(3, &message);
                }
                Said::Closed { calls } => open.say(5, &closed(&execution, &cell, calls)),
            }
        })
    }
}

fn closed(execution: &str, cell: &str, calls: u64) -> Message {
    Message::default()
        .text(1, execution)
        .text(2, cell)
        .number(3, calls)
}

/// Sends messages as they come until there are no more or the client gives up. A call whose script ended meanwhile is
/// left out. `beat` seconds of silence send a heartbeat; 0 sends none.
async fn stream(
    open: &Open,
    respond: SendResponse<Bytes>,
    mut messages: mpsc::UnboundedReceiver<Told>,
    beat: u64,
    heartbeat: Message,
) {
    let Ok(mut answer) = Answer::start(respond) else {
        return;
    };
    let quiet = Duration::from_secs(if beat == 0 { u64::from(u32::MAX) } else { beat });
    loop {
        let told = tokio::select! {
            biased;
            () = answer.given_up() => return,
            told = messages.recv() => match told {
                Some(told) => Some(told),
                None => return answer.finish(grpc::OK),
            },
            () = tokio::time::sleep(quiet) => None,
        };
        let sent = match told.as_ref().map(|told| &told.item) {
            Some((message, Some(call))) => answer.send_if(message, || open.is_wanted(call)).await,
            Some((message, None)) => answer.send(message).await,
            None => answer.send(&heartbeat).await,
        };
        if sent.is_err() {
            return;
        }
    }
}

/// An `ExecutionOutcome`.
fn shape(cell: &str, outcome: &Outcome, received: Instant) -> Message {
    let (items, field, end) = match outcome {
        Outcome::Yielded(items) => (&items[..], 3, Message::default()),
        Outcome::Terminated(items) => (&items[..], 4, Message::default()),
        Outcome::Completed(items, error) => {
            let end = Message::default();
            (
                &items[..],
                5,
                match error {
                    Some(error) => end.text(1, error),
                    None => end,
                },
            )
        }
        Outcome::Missing | Outcome::Watched => {
            let why = format!("exec cell {cell} not found");
            (&[][..], 5, Message::default().text(1, &why))
        }
    };
    let mut message = Message::default().text(1, cell);
    for item in items {
        let item = match item {
            Item::Text(text) => Message::default().message(1, &Message::default().text(1, text)),
            Item::Audio(url) => Message::default().message(3, &Message::default().text(1, url)),
            Item::Image { url, detail } => {
                let detail = ["auto", "low", "high", "original"]
                    .iter()
                    .position(|name| Some(*name) == detail.as_deref());
                let mut image = Message::default().text(1, url);
                if let Some(detail) = detail {
                    image = image.number(2, detail as u64 + 1);
                }
                Message::default().message(2, &image)
            }
        };
        message = message.message(2, &item);
    }
    let took = u64::try_from(received.elapsed().as_nanos()).unwrap_or(u64::MAX);
    message.message(field, &end).number(6, took)
}

/// A `WaitResponse`.
fn waited(cell: &str, outcome: &Outcome, received: Instant) -> Result<Message, Status> {
    let state = match outcome {
        Outcome::Watched => return Err(Status(9, "the script already has an observer")),
        Outcome::Missing => 2,
        _ => 1,
    };
    Ok(Message::default().message(state, &shape(cell, outcome, received)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::proto::Field;
    use crate::exec::testing::{Peer, engine};
    use h2::client::{ResponseFuture, SendRequest};
    use serde_json::json;

    /// The app's end of a connection.
    struct Client(SendRequest<Bytes>);

    async fn connect(host: &Arc<Host>) -> Client {
        connect_with(host, &h2::client::Builder::new()).await
    }

    async fn connect_with(host: &Arc<Host>, builder: &h2::client::Builder) -> Client {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        tokio::spawn(host.clone().serve(theirs));
        let (send, connection) = builder.handshake::<_, Bytes>(ours).await.unwrap();
        tokio::spawn(connection);
        Client(send)
    }

    /// The answer to one request: its messages, then its status.
    struct Reply {
        body: Option<RecvStream>,
        kept: Vec<u8>,
        status: Option<String>,
    }

    impl Client {
        fn send(&mut self, method: &str, message: &Message) -> ResponseFuture {
            let request = Request::post(format!("http://127.0.0.1{SERVICE}{method}"))
                .header("content-type", "application/grpc")
                .body(())
                .unwrap();
            let (response, mut body) = self.0.send_request(request, false).unwrap();
            let mut frame = vec![0];
            frame.extend_from_slice(&(message.0.len() as u32).to_be_bytes());
            frame.extend_from_slice(&message.0);
            body.send_data(Bytes::new(frame), true).unwrap();
            response
        }

        async fn ask(&mut self, method: &str, message: &Message) -> Reply {
            let response = self.send(method, message).await.unwrap();
            let status = response.headers().get("grpc-status");
            let status = status.map(|s| s.to_str().unwrap().to_owned());
            Reply {
                body: Some(response.into_body()),
                kept: Vec::new(),
                status,
            }
        }
    }

    impl Reply {
        /// The next message, or None at the end, when `status` is set.
        async fn next(&mut self) -> Option<Vec<u8>> {
            loop {
                if let Some(head) = self.kept.first_chunk::<5>() {
                    let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
                    if self.kept.len() >= 5 + size {
                        let rest = self.kept.split_off(5 + size);
                        return Some(std::mem::replace(&mut self.kept, rest).split_off(5));
                    }
                }
                let body = self.body.as_mut()?;
                match body.data().await {
                    Some(Ok(chunk)) => {
                        let _ = body.flow_control().release_capacity(chunk.len());
                        self.kept.extend_from_slice(&chunk);
                    }
                    _ => {
                        if let Ok(Some(trailers)) = body.trailers().await {
                            self.status = Some(trailers["grpc-status"].to_str().unwrap().into());
                        }
                        self.body = None;
                        return None;
                    }
                }
            }
        }

        async fn only(mut self) -> (Vec<u8>, String) {
            let message = self.next().await.unwrap_or_default();
            while self.next().await.is_some() {}
            (message, self.status.unwrap_or_default())
        }
    }

    /// The inner message of field `wanted`.
    fn inner(message: &[u8], wanted: u64) -> Option<Vec<u8>> {
        let mut fields = Fields(message);
        while let Some((number, field)) = fields.field().unwrap() {
            if number == wanted {
                return Some(field.bytes().unwrap().to_vec());
            }
        }
        None
    }

    fn number(message: &[u8], wanted: u64) -> Option<u64> {
        let mut fields = Fields(message);
        while let Some((number, field)) = fields.field().unwrap() {
            if number == wanted
                && let Field::Number(value) = field
            {
                return Some(value);
            }
        }
        None
    }

    fn text(message: &[u8], wanted: u64) -> String {
        texts(message, [wanted]).unwrap()[0].clone()
    }

    struct Session {
        id: String,
        events: Reply,
        calls: Reply,
    }

    async fn session(client: &mut Client) -> Session {
        let mut events = client.ask("OpenSession", &Message::default()).await;
        let opened = inner(&events.next().await.unwrap(), 1).unwrap();
        let id = text(&opened, 1);
        let calls = client
            .ask("SubscribeToToolCalls", &Message::default().text(1, &id))
            .await;
        Session { id, events, calls }
    }

    fn execute(session: &str, execution: &str) -> Message {
        let tool = |name: &str, tool: &str, namespace: Option<&str>, kind: u64| {
            let mut both = Message::default().text(1, tool);
            if let Some(namespace) = namespace {
                both = both.text(2, namespace);
            }
            Message::default()
                .text(1, name)
                .message(2, &both)
                .text(3, "")
                .number(4, kind)
        };
        Message::default()
            .text(1, session)
            .text(2, execution)
            .text(3, "call-1")
            .text(4, "text(1)")
            .message(5, &tool("apply_patch", "apply_patch", None, 2))
            .message(
                5,
                &tool("mcp__files__read-x", "read-x", Some("mcp__files"), 1),
            )
            .number(6, 60_000)
    }

    /// Runs a script up to its first call, of tool `tool`.
    async fn calling(
        client: &mut Client,
        session: &mut Session,
        peers: &mut mpsc::UnboundedReceiver<Peer>,
        tool: u64,
    ) -> (Reply, Peer, Vec<u8>) {
        let mut run = client.ask("Execute", &execute(&session.id, "e-1")).await;
        let started = inner(&run.next().await.unwrap(), 1).unwrap();
        assert_eq!(
            (text(&started, 1), text(&started, 2)),
            ("e-1".into(), "1".into())
        );
        let mut core = peers.recv().await.unwrap();
        core.open().await;
        core.call(0, 0, json!({"t": tool, "a": "\"x\"", "o": [{"t": "one"}]}))
            .await;
        let call = session.calls.next().await.unwrap();
        (run, core, call)
    }

    #[tokio::test]
    async fn a_script_calls_the_apps_tool_and_ends_with_its_output() {
        let (engine, mut peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let mut open = session(&mut client).await;
        let mut other = session(&mut client).await;
        assert_ne!(open.id, other.id);
        let (mut run, mut core, call) = calling(&mut client, &mut open, &mut peers, 1).await;
        assert_eq!(host.answered(), 0, "a script that only started is no proof");
        let texts = texts(&call, [1, 2, 3, 5, 8]).unwrap();
        assert_eq!(
            texts,
            [&*open.id, "e-1", "1", "1-1", "\"x\""].map(str::to_owned)
        );
        let name = inner(&call, 6).unwrap();
        assert_eq!(
            (text(&name, 1), text(&name, 2)),
            ("read-x".into(), "mcp__files".into())
        );
        assert_eq!((number(&call, 7), number(&call, 9)), (Some(1), Some(1)));
        let invocation = text(&call, 4);
        assert_eq!(
            invocation.split('-').map(str::len).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        // Another session's name on the answer reaches nothing.
        let done = Message::default().text(1, "\"wrong\"");
        let wrong = Message::default()
            .text(1, &other.id)
            .text(2, &invocation)
            .message(3, &done);
        assert_eq!(
            client.ask("CompleteToolCall", &wrong).await.only().await.1,
            "0"
        );
        let done = Message::default().text(1, "{\"v\":1}");
        let right = Message::default()
            .text(1, &open.id)
            .text(2, &invocation)
            .message(3, &done);
        assert_eq!(
            client.ask("CompleteToolCall", &right).await.only().await.1,
            "0"
        );
        assert_eq!(core.answer().await, (0, json!({"v": {"v": 1}})));
        assert_eq!(host.answered(), 1);
        core.call(0, 1, json!({"n": "note"})).await;
        core.call(0, 2, json!({"d": 1, "o": [{"i": "data:x", "q": "high"}]}))
            .await;
        let note = inner(&open.events.next().await.unwrap(), 3).unwrap();
        assert_eq!(
            (text(&note, 4), text(&note, 5)),
            ("call-1".into(), "note".into())
        );
        let closed = inner(&open.events.next().await.unwrap(), 5).unwrap();
        assert_eq!(
            (text(&closed, 1), text(&closed, 2), number(&closed, 3)),
            ("e-1".into(), "1".into(), Some(1))
        );
        let outcome = inner(&run.next().await.unwrap(), 2).unwrap();
        assert_eq!(text(&outcome, 1), "1");
        assert_eq!(inner(&outcome, 5), Some(Vec::new()), "completed, no error");
        let mut fields = Fields(&outcome);
        let mut items = Vec::new();
        while let Some((at, field)) = fields.field().unwrap() {
            if at == 2 {
                items.push(field.bytes().unwrap().to_vec());
            }
        }
        assert_eq!(text(&inner(&items[0], 1).unwrap(), 1), "one");
        let image = inner(&items[1], 2).unwrap();
        assert_eq!(
            (text(&image, 1), number(&image, 2)),
            ("data:x".into(), Some(3))
        );
        assert!(run.next().await.is_none());
        assert_eq!(run.status.as_deref(), Some("0"));
        // Its end was handed out: the cell is unknown now, and its execution ID stays used.
        let wait = Message::default()
            .text(1, &open.id)
            .text(2, "1")
            .text(3, "w")
            .number(4, 1);
        let (message, status) = client.ask("Wait", &wait).await.only().await;
        assert!(status == "0" && inner(&message, 2).is_some(), "missing");
        assert_eq!(
            client
                .ask("Execute", &execute(&open.id, "e-1"))
                .await
                .only()
                .await
                .1,
            "6"
        );
        let _ = &mut other;
    }

    #[tokio::test]
    async fn a_script_yields_is_waited_for_and_is_terminated() {
        let (engine, mut peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let mut open = session(&mut client).await;
        let (mut run, mut core, call) = calling(&mut client, &mut open, &mut peers, 0).await;
        assert_eq!(
            inner(&call, 6).and_then(|name| inner(&name, 2)),
            None,
            "no namespace"
        );
        let early = Message::default().text(1, &open.id).text(2, "e-1");
        assert_eq!(
            client.ask("YieldObservation", &early).await.only().await.1,
            "0"
        );
        let outcome = inner(&run.next().await.unwrap(), 2).unwrap();
        assert!(inner(&outcome, 3).is_some(), "yielded");
        let wait = |id: &str, ms| {
            Message::default()
                .text(1, &open.id)
                .text(2, "1")
                .text(3, id)
                .number(4, ms)
        };
        let (message, _) = client.ask("Wait", &wait("w1", 1)).await.only().await;
        assert!(
            inner(&inner(&message, 1).unwrap(), 3).is_some(),
            "yielded again"
        );
        // A word about a look can overtake it.
        let early = Message::default().text(1, &open.id).text(3, "w0");
        assert_eq!(
            client.ask("YieldObservation", &early).await.only().await.1,
            "0"
        );
        let (message, _) = client.ask("Wait", &wait("w0", 60_000)).await.only().await;
        assert!(inner(&inner(&message, 1).unwrap(), 3).is_some(), "at once");
        // An answer that the app gave up as it came is there for the next wait, once.
        core.call(0, 1, json!({"o": [{"t": "two"}]})).await;
        let output = |message: Vec<u8>| {
            let item = inner(&inner(&message, 1).unwrap(), 2)?;
            Some(text(&inner(&item, 1).unwrap(), 1))
        };
        let (message, _) = client.ask("Wait", &wait("w4", 50)).await.only().await;
        assert_eq!(output(message).as_deref(), Some("two"));
        let cancel = |id: &str| Message::default().text(1, &open.id).text(2, id);
        client.ask("CancelWait", &cancel("w4")).await.only().await;
        let (message, _) = client.ask("Wait", &wait("w5", 1)).await.only().await;
        assert_eq!(output(message).as_deref(), Some("two"));
        let (message, _) = client.ask("Wait", &wait("w6", 1)).await.only().await;
        assert_eq!(output(message), None);
        // A wait given up leaves the script to the next one; one cancelled before it came is refused.
        drop(client.send("Wait", &wait("w2", 60_000)));
        assert_eq!(
            client.ask("CancelWait", &cancel("w2")).await.only().await.1,
            "0"
        );
        assert_eq!(
            client.ask("CancelWait", &cancel("w3")).await.only().await.1,
            "0"
        );
        assert_eq!(client.ask("Wait", &wait("w3", 1)).await.only().await.1, "1");
        let end = Message::default().text(1, &open.id).text(2, "1");
        let (message, _) = client.ask("Terminate", &end).await.only().await;
        assert!(
            inner(&inner(&message, 1).unwrap(), 4).is_some(),
            "terminated"
        );
        let dropped = inner(&open.events.next().await.unwrap(), 2).unwrap();
        assert_eq!(text(&dropped, 1), text(&call, 4));
        assert!(
            inner(&open.events.next().await.unwrap(), 5).is_some(),
            "closed"
        );
        while core.read().await["type"] != "cancel" {}
    }

    #[tokio::test]
    async fn a_session_ends_with_its_lease_and_takes_its_script_along() {
        let (engine, mut peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let mut open = session(&mut client).await;
        let mut kept = session(&mut client).await;
        let (run, mut core, _call) = calling(&mut client, &mut open, &mut peers, 0).await;
        let id = open.id.clone();
        drop(open);
        drop(run);
        assert_eq!(core.read().await["type"], "stop", "its Worker ends");
        assert_eq!(
            client
                .ask("Execute", &execute(&id, "e-2"))
                .await
                .only()
                .await
                .1,
            "5"
        );
        // The other session of the same connection goes on, until it is closed or the connection goes.
        let mut run = client.ask("Execute", &execute(&kept.id, "e-1")).await;
        assert!(inner(&run.next().await.unwrap(), 1).is_some());
        let close = Message::default().text(1, &kept.id);
        assert_eq!(client.ask("CloseSession", &close).await.only().await.1, "0");
        assert!(
            inner(&kept.events.next().await.unwrap(), 5).is_some(),
            "closed"
        );
        assert!(kept.events.next().await.is_none());
        let last = session(&mut client).await;
        assert_eq!(lock(&host.sessions).len(), 1);
        drop((last, client));
        for _ in 0..1000 {
            if lock(&host.sessions).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the connection's end left a session");
    }

    #[tokio::test]
    async fn a_call_still_on_its_way_is_not_made_after_its_script_ended() {
        let (engine, mut peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let mut events = client.ask("OpenSession", &Message::default()).await;
        let id = text(&inner(&events.next().await.unwrap(), 1).unwrap(), 1);
        let open = host.session(&id).unwrap();
        let mut run = client.ask("Execute", &execute(&id, "e-1")).await;
        run.next().await.unwrap();
        let mut core = peers.recv().await.unwrap();
        core.open().await;
        core.call(0, 0, json!({"t": 0})).await;
        // Nobody reads the calls yet, so this one waits.
        while lock(&open.calls).early.is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let end = Message::default().text(1, &id).text(2, "1");
        client.ask("Terminate", &end).await.only().await;
        let subscription = Message::default().text(1, &id);
        let mut calls = client.ask("SubscribeToToolCalls", &subscription).await;
        client.ask("CloseSession", &subscription).await.only().await;
        assert_eq!(calls.next().await, None);
        assert_eq!(calls.status.as_deref(), Some("0"));
    }

    #[tokio::test]
    async fn a_call_that_waits_for_room_is_not_made_after_its_script_ended() {
        let (engine, mut peers) = engine();
        let host = Host::new(engine);
        // The whole connection has room, a single stream only for the start of the first call.
        let mut builder = h2::client::Builder::new();
        builder
            .initial_window_size(64 * 1024)
            .initial_connection_window_size(16 * 1024 * 1024);
        let mut client = connect_with(&host, &builder).await;
        let mut open = session(&mut client).await;
        let mut run = client.ask("Execute", &execute(&open.id, "e-1")).await;
        run.next().await.unwrap();
        let mut core = peers.recv().await.unwrap();
        core.open().await;
        let large = json!({"t": 0, "a": "x".repeat(100 * 1024)});
        core.call(0, 0, large).await;
        core.call(0, 1, json!({"t": 0})).await;
        let held = host.session(&open.id).unwrap();
        while lock(&held.invocations).len() < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let end = Message::default().text(1, &open.id).text(2, "1");
        client.ask("Terminate", &end).await.only().await;
        let close = Message::default().text(1, &open.id);
        client.ask("CloseSession", &close).await.only().await;
        let first = open.calls.next().await.unwrap();
        assert_eq!(number(&first, 9), Some(1));
        assert_eq!(open.calls.next().await, None, "the second was not sent");
        assert_eq!(open.calls.status.as_deref(), Some("0"));
    }

    #[tokio::test]
    async fn a_session_that_ran_its_last_script_ends_so_that_the_app_opens_another() {
        let (engine, _peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let mut open = session(&mut client).await;
        let held = host.session(&open.id).unwrap();
        lock(&held.used).extend((0..MAX_SCRIPTS as u64).map(|at| [at, 0]));
        let last = client.ask("Execute", &execute(&open.id, "e-1")).await;
        assert_eq!(last.only().await.1, "8");
        assert_eq!(open.events.next().await, None);
        while host.session(&open.id).is_ok() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_does_not_take_the_start_of_a_script_loses_the_session() {
        let (engine, _peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let open = session(&mut client).await;
        let mut builder = h2::client::Builder::new();
        builder.initial_window_size(0);
        let mut deaf = connect_with(&host, &builder).await;
        let _unread = deaf.send("Execute", &execute(&open.id, "e-1"));
        tokio::time::sleep(Duration::from_secs(50)).await;
        assert!(host.session(&open.id).is_ok());
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert!(host.session(&open.id).is_err());
    }

    #[tokio::test]
    async fn an_app_that_does_not_read_loses_the_session_and_nothing_more_waits() {
        let (engine, _peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let open = session(&mut client).await;
        let held = host.session(&open.id).unwrap();
        let large = Message::default().text(1, &"x".repeat(48 * 1024 * 1024));
        for _ in 0..4 {
            held.say(3, &large);
        }
        assert!(lock(&held.events).is_none() && lock(&held.calls).over);
        assert!(held.scripts.start("1", &[], Arc::new(|_| {})).is_err());
    }

    #[tokio::test]
    async fn requests_that_are_not_of_the_protocol_start_nothing() {
        let (engine, mut peers) = engine();
        let host = Host::new(engine);
        let mut client = connect(&host).await;
        let open = session(&mut client).await;
        for (method, message, status) in [
            ("GetProcessMetrics", Message::default(), "12"),
            ("Nothing", Message::default(), "12"),
            ("Execute", Message(vec![0xFF]), "3"),
            ("Execute", execute("unknown", "e"), "5"),
            ("Execute", execute(&open.id, ""), "3"),
            ("Execute", execute(&open.id, "r").number(8, 1), "3"),
            (
                "SubscribeToToolCalls",
                Message::default().text(1, &open.id),
                "9",
            ),
        ] {
            let (_, got) = client.ask(method, &message).await.only().await;
            assert_eq!(got, status, "{method}");
        }
        assert!(peers.try_recv().is_err(), "no Worker was started");
        let request = Request::get(format!("http://127.0.0.1{SERVICE}Execute"))
            .body(())
            .unwrap();
        let (response, _) = client.0.send_request(request, true).unwrap();
        assert_eq!(response.await.unwrap().headers()["grpc-status"], "3");
    }
}

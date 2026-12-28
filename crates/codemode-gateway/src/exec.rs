//! Scripts of an app's own script tool, run in the session's Workers. The Worker is told of one relay pair only; which
//! app tool a call names is a number in the list the app sent with that script, looked up here and nowhere else. The
//! app decides every call: this module only carries it out and the answer back.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};

use crate::broker::{Principal, Registration};
use crate::downstream::{Downstream, Launch};
use crate::job::JobProvider;
use crate::pool::{self, Event, Job, Key, Pool, Reply, Session};
use crate::result;
use crate::run::{CoreLaunch, RunCtl, START_BOUND, Stop};
use crate::settings::Mode;

const PRELUDE: &str = include_str!("exec/prelude.js");
/// The one pair a Worker of these sessions may call.
const PAIR: (&str, &str) = ("app", "call");
/// The whole code of a run (ipc-protocol §3).
const MAX_CODE: usize = 64 * 1024;
/// The longest a script may run (run-code §3).
const SCRIPT_SECONDS: u64 = 3600;
/// After its yield is due, how long a script has to hand over what it wrote since its last output call.
const HAND_OVER: Duration = Duration::from_millis(250);
/// How long after it was sent the app may still say that it gave up what a look returned.
const UNSURE: Duration = Duration::from_secs(10);
/// After its last call, how long a script has to end by itself before it is cancelled.
const LINGER: Duration = Duration::from_millis(1500);
/// The JSON text of one answer: with its escapes and envelope it stays inside one relay frame.
const MAX_ANSWER: usize = 1000 * 1024;
/// All frames to one script, with room for its own `run` frame, its small answers and its cancel.
const MAX_ANSWERS: u64 = pool::MAX_TOTAL - 256 * 1024;
/// Stored values of one session, keys included: they reach a script in one answer.
const MAX_STORED: usize = 512 * 1024;
/// The catalog in one answer; longer descriptions are shortened to fit.
const MAX_CATALOG: usize = 384 * 1024;
/// Media kept outside the Workers for one session.
const MAX_MEDIA: usize = 64 * 1024 * 1024;
/// The media of one observation, under the app's 64 MiB message limit.
const MAX_SHOWN: usize = 48 * 1024 * 1024;
/// A shorter media string goes to the script as it is.
const SMALL_MEDIA: usize = 16 * 1024;
const MEDIA: &str = "codemode-media-";
/// What may wait for one session's app to read it, and for all of them together.
const MAX_WAITING: usize = 128 * 1024 * 1024;
const MAX_WAITING_ALL: usize = 512 * 1024 * 1024;
/// Sessions with Workers at the same time in one process, each with its own block of core slots.
pub const SESSIONS: usize = crate::spawn::CORES / pool::WORKERS_PER_SESSION;

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One tool of a script, as the script sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub description: String,
}

/// The name a script calls a tool by: every character JavaScript does not take in a name becomes `_`.
pub fn identifier(name: &str) -> String {
    let fits = |(i, c): (usize, char)| {
        c == '_' || c == '$' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
    };
    let out: String = name
        .chars()
        .enumerate()
        .map(|(i, c)| if fits((i, c)) { c } else { '_' })
        .collect();
    if out.is_empty() { "_".into() } else { out }
}

/// The tools under the names a script calls them by. Names that JavaScript cannot tell apart get a number each, and none
/// keeps the bare name: a script must not reach another tool than it means.
pub fn named<'a>(tools: impl Iterator<Item = (&'a str, &'a str)> + Clone) -> Vec<Tool> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (name, _) in tools.clone() {
        *seen.entry(identifier(name)).or_default() += 1;
    }
    let mut taken: BTreeSet<String> = seen.keys().cloned().collect();
    tools
        .map(|(own, about)| {
            let name = identifier(own);
            if seen[&name] == 1 {
                let description = about.to_owned();
                return Tool { name, description };
            }
            let mut at = 1;
            while !taken.insert(format!("{name}_{at}")) {
                at += 1;
            }
            Tool {
                name: format!("{name}_{at}"),
                description: format!("{own}: {about}"),
            }
        })
        .collect()
}

/// The bytes that wait for an app to read them. An app that stops reading must not fill this process.
pub struct Backlog {
    bytes: AtomicUsize,
    max: usize,
    all: Option<Arc<Backlog>>,
}

/// The bound of a process.
impl Default for Backlog {
    fn default() -> Self {
        Self {
            bytes: AtomicUsize::new(0),
            max: MAX_WAITING_ALL,
            all: None,
        }
    }
}

impl Backlog {
    /// The bound of one session within it.
    pub fn part(self: &Arc<Self>) -> Arc<Self> {
        Arc::new(Self {
            bytes: AtomicUsize::new(0),
            max: MAX_WAITING,
            all: Some(self.clone()),
        })
    }

    fn add(&self, size: usize) -> bool {
        let fits = |held: usize| held.checked_add(size).filter(|held| *held <= self.max);
        let order = Ordering::Relaxed;
        if self.bytes.try_update(order, order, fits).is_err() {
            return false;
        }
        if self.all.as_ref().is_some_and(|all| !all.add(size)) {
            self.bytes.fetch_sub(size, order);
            return false;
        }
        true
    }

    fn sub(&self, size: usize) {
        self.bytes.fetch_sub(size, Ordering::Relaxed);
        if let Some(all) = &self.all {
            all.sub(size);
        }
    }

    /// Counts `item` until the returned value goes; None when it does not fit any more.
    pub fn admit<T>(self: &Arc<Self>, item: T, size: usize) -> Option<Waiting<T>> {
        let of = self.clone();
        self.add(size).then(|| Waiting { item, size, of })
    }
}

/// Something counted in a [`Backlog`].
pub struct Waiting<T> {
    pub item: T,
    size: usize,
    of: Arc<Backlog>,
}

impl<T> Waiting<T> {
    /// Counts `more` bytes for it too; false when they do not fit.
    pub fn grow(&mut self, more: usize) -> bool {
        let fits = self.of.add(more);
        if fits {
            self.size += more;
        }
        fits
    }
}

impl<T> Drop for Waiting<T> {
    fn drop(&mut self) {
        self.of.sub(self.size);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Text(String),
    Image { url: String, detail: Option<String> },
    Audio(String),
}

/// What one look at a script returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Yielded(Vec<Item>),
    Terminated(Vec<Item>),
    /// The script ended, with the text of its error if it failed.
    Completed(Vec<Item>, Option<String>),
    /// Its end was already handed out.
    Missing,
    /// Another look at it is still open.
    Watched,
}

/// What a script says to its app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// Call number `call` of the script (from 1): tool `tool` of the script's list, with its input as JSON text.
    Call {
        call: u64,
        tool: usize,
        input: Option<String>,
    },
    /// The script no longer waits for the call: the app may stop it.
    Dropped {
        call: u64,
    },
    Notify(String),
    /// The script ended after this many calls; it makes no more.
    Closed {
        calls: u64,
    },
}

pub type Say = Arc<dyn Fn(Said) + Send + Sync>;

type Tell = oneshot::Sender<(Outcome, Option<Waiting<()>>)>;

enum Ask {
    Look {
        id: String,
        within: Duration,
        reply: Tell,
    },
    Yield(String),
    Arrived(String),
    Forget(String),
    Terminate(Tell),
    Answer(u64, Result<String, String>),
}

/// Whether calls of a script may still be passed on. It closes before anything else happens at an end.
struct Gate {
    over: AtomicBool,
    ctl: Arc<RunCtl>,
    session: Arc<Shared>,
}

impl Gate {
    fn is_over(&self) -> bool {
        self.over.load(Ordering::Acquire)
            || self.ctl.is_lost()
            || self.session.closed.load(Ordering::Acquire)
    }
}

/// What a look returned. Dropped before [`Self::arrived`], by whatever way, its output waits for the next look.
pub struct Shown {
    pub outcome: Outcome,
    held: Option<Waiting<()>>,
    look: Looking,
}

struct Looking {
    asks: mpsc::UnboundedSender<Ask>,
    id: Option<String>,
}

impl Drop for Looking {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.asks.send(Ask::Forget(id));
        }
    }
}

impl Shown {
    /// The outcome was sent. Its bytes stay counted while the returned value lives.
    pub fn arrived(mut self) -> Option<Waiting<()>> {
        if let Some(id) = self.look.id.take() {
            let _ = self.look.asks.send(Ask::Arrived(id));
        }
        self.held
    }
}

/// The app's hold on one script.
#[derive(Clone)]
pub struct Cell {
    asks: mpsc::UnboundedSender<Ask>,
    gate: Arc<Gate>,
}

impl Cell {
    async fn ask(&self, id: String, ask: impl FnOnce(Tell) -> Ask) -> Shown {
        let mut look = Looking {
            asks: self.asks.clone(),
            id: Some(id),
        };
        let (reply, answer) = oneshot::channel();
        let _ = self.asks.send(ask(reply));
        let (outcome, held) = answer.await.unwrap_or((Outcome::Missing, None));
        if matches!(outcome, Outcome::Missing | Outcome::Watched) {
            // It got nothing that could go back.
            look.id = None;
        }
        Shown {
            outcome,
            held,
            look,
        }
    }

    /// Waits until the script ends, gives way or `within` has passed. `id` names this look for [`Self::yield_now`] and
    /// [`Self::forget`].
    pub async fn look(&self, id: String, within: Duration) -> Shown {
        self.ask(id.clone(), |reply| Ask::Look { id, within, reply })
            .await
    }

    /// Ends the look `id` now, also when it has not come yet.
    pub fn yield_now(&self, id: String) {
        let _ = self.asks.send(Ask::Yield(id));
    }

    /// The app gave up the look `id`, or what it returned: its output waits for the next one.
    pub fn forget(&self, id: String) {
        let _ = self.asks.send(Ask::Forget(id));
    }

    /// Ends the script. No call of it is passed on after this.
    pub async fn terminate(&self) -> Shown {
        self.gate.over.store(true, Ordering::Release);
        self.ask(String::new(), Ask::Terminate).await
    }

    /// The app's answer to a call: the output as JSON text, or why there is none.
    pub fn answer(&self, call: u64, answer: Result<String, String>) {
        let _ = self.asks.send(Ask::Answer(call, answer));
    }

    /// Whether no call of the script may reach the app any more, one on its way there included.
    pub fn is_over(&self) -> bool {
        self.gate.is_over()
    }

    /// Whether the script's end was handed out and its Worker is done with it.
    pub fn gone(&self) -> bool {
        self.asks.is_closed()
    }
}

// ------------------------------------------------------------------ sessions and their Workers

/// The blocks of core slots of this process. A session holds one from its first script; a session whose Workers are all
/// gone can lose it to another and takes a new one with its next script.
#[derive(Default)]
pub struct Blocks(Mutex<[Option<Weak<Pool>>; SESSIONS]>);

impl Blocks {
    fn take(&self, launch: &Arc<CoreLaunch>) -> Option<Arc<Pool>> {
        let mut blocks = lock(&self.0);
        let free = |block: &Option<Weak<Pool>>| {
            block
                .as_ref()
                .and_then(Weak::upgrade)
                .is_none_or(|pool| pool.retire())
        };
        let at = blocks.iter().position(free)?;
        let pool = Arc::new(Pool::shared(launch.clone(), at * pool::WORKERS_PER_SESSION));
        blocks[at] = Some(Arc::downgrade(&pool));
        Some(pool)
    }
}

/// What every session of one process shares.
pub struct Engine {
    launch: Arc<CoreLaunch>,
    blocks: Blocks,
    downstream: Arc<Downstream>,
    unread: Arc<Backlog>,
}

impl Engine {
    /// `job` must already hold this process, so that no Worker outlives it.
    pub fn new(launch: CoreLaunch, job: Arc<dyn JobProvider + Send + Sync>) -> Arc<Self> {
        // No registered server: the only pair of these Workers never reaches the downstream.
        let nothing = Launch::Pipes(Box::new(|_| Err(std::io::ErrorKind::NotFound.into())));
        let downstream = Downstream::new(
            Registration::default(),
            Principal { mode: Mode::G },
            job,
            nothing,
        );
        Arc::new(Self {
            launch: Arc::new(launch),
            blocks: Blocks::default(),
            downstream: Arc::new(downstream),
            unread: Arc::default(),
        })
    }

    pub fn session(self: &Arc<Self>) -> Arc<Scripts> {
        Arc::new(Scripts {
            engine: self.clone(),
            pool: Mutex::new(None),
            shared: Arc::new(Shared {
                unread: self.unread.part(),
                ..Shared::default()
            }),
        })
    }
}

/// One open session of an app: its Workers, the values its scripts stored and the media they pass on.
pub struct Scripts {
    engine: Arc<Engine>,
    pool: Mutex<Option<Arc<Pool>>>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    /// No script starts and no call is passed on any more.
    closed: AtomicBool,
    unread: Arc<Backlog>,
    stored: Mutex<BTreeMap<String, String>>,
    media: Mutex<Media>,
}

impl Scripts {
    /// Starts a script. An error means that nothing was started.
    pub fn start(&self, source: &str, tools: &[Tool], say: Say) -> Result<Cell, String> {
        let code = compose(source, tools)?;
        let pool = {
            let mut held = lock(&self.pool);
            if self.shared.closed.load(Ordering::Acquire) {
                return Err("The session is closed.".into());
            }
            match held.as_ref().filter(|pool| !pool.retired()) {
                Some(pool) => pool.clone(),
                None => {
                    let pool = self.engine.blocks.take(&self.engine.launch).ok_or(
                        "Busy: too many sessions run scripts at the same time. Nothing was started.",
                    )?;
                    *held = Some(pool.clone());
                    pool
                }
            }
        };
        let (events, heard) = mpsc::unbounded_channel();
        let ctl = Arc::new(RunCtl::default());
        let accepted = Instant::now();
        let session = Session {
            downstream: self.engine.downstream.clone(),
            announced: Arc::new(vec![(PAIR.0.into(), PAIR.1.into())]),
            order: Arc::default(),
        };
        let job = Job {
            code,
            input: None,
            timeout_seconds: SCRIPT_SECONDS,
            ctl: ctl.clone(),
            events,
        };
        let key = pool.submit(session, accepted, job);
        let of = (pool, key, ctl);
        Ok(Run::follow(
            of,
            say,
            self.shared.clone(),
            catalog(tools),
            heard,
        ))
    }

    /// What waits for this session's app to read it.
    pub fn unread(&self) -> &Arc<Backlog> {
        &self.shared.unread
    }

    /// From now on no script starts and no call is passed on; [`Self::close`] ends what runs.
    pub fn shut(&self) {
        self.shared.closed.store(true, Ordering::Release);
    }

    /// Ends every script and Worker of the session, at the latest at `deadline`. No script starts after this.
    pub async fn close(&self, deadline: Instant) {
        let pool = {
            let held = lock(&self.pool);
            self.shut();
            held.clone()
        };
        if let Some(pool) = pool {
            pool.stop(deadline);
            pool.stopped(deadline + crate::spawn::CLEANUP_WAIT).await;
        }
    }
}

impl Drop for Scripts {
    fn drop(&mut self) {
        self.shut();
        if let Some(pool) = lock(&self.pool).take() {
            pool.stop(Instant::now());
        }
    }
}

/// The code of the run: the globals on the script's own first line, then the script, then its end.
fn compose(source: &str, tools: &[Tool]) -> Result<String, String> {
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let names = serde_json::to_string(&names).map_err(|e| e.to_string())?;
    // The catalog and the stored values cost an answer, so only a script that names one of them waits for it.
    let load = source.contains("ALL_TOOLS") || source.contains("load");
    let mut code: String = PRELUDE
        .lines()
        .filter(|line| !line.starts_with("//"))
        .collect();
    code.push_str(&format!("({names},{load});let __end;try{{"));
    let own = code.len();
    code.push_str(source);
    code.push_str("\n}catch(e){if(e!==__codemode.stop)__end=[e]}await __codemode.done(__end);0");
    if code.len() > MAX_CODE {
        return Err(format!(
            "The script is too long: {} bytes, and with this tool list at most {} fit. Nothing was started.",
            source.len(),
            MAX_CODE.saturating_sub(own + 80)
        ));
    }
    Ok(code)
}

// ------------------------------------------------------------------ media

/// Images and sounds stay outside the Worker, whose frames they would not fit: a script gets a short name in place of
/// the data and hands that on.
#[derive(Default)]
struct Media {
    serial: u64,
    bytes: usize,
    kept: HashMap<u64, String>,
    oldest: VecDeque<u64>,
}

impl Media {
    /// Puts names in place of the long media strings of a tool's output.
    fn shorten(&mut self, value: &mut Value) {
        match value {
            Value::Array(all) => all.iter_mut().for_each(|v| self.shorten(v)),
            Value::Object(all) => {
                for (key, v) in all {
                    match v {
                        Value::String(text) if text.len() > SMALL_MEDIA => {
                            let named = matches!(
                                &**key,
                                "data" | "image_url" | "audio_url" | "blob" | "url"
                            );
                            let at = text.find(";base64,").map(|i| i + ";base64,".len());
                            let at = match at {
                                Some(at) if text.starts_with("data:") && at < 256 => at,
                                _ => 0,
                            };
                            // Base64 only: the name can then be taken back inside any JSON text.
                            let plain = |b: u8| b.is_ascii_alphanumeric() || b"+/=-_".contains(&b);
                            if named && text.as_bytes()[at..].iter().all(|b| plain(*b)) {
                                let data = text.split_off(at);
                                text.push_str(&self.keep(data));
                            }
                        }
                        _ => self.shorten(v),
                    }
                }
            }
            _ => {}
        }
    }

    fn keep(&mut self, data: String) -> String {
        self.serial += 1;
        self.bytes += data.len();
        self.kept.insert(self.serial, data);
        self.oldest.push_back(self.serial);
        while self.bytes > MAX_MEDIA
            && let Some(old) = self.oldest.pop_front()
        {
            self.bytes -= self.kept.remove(&old).map_or(0, |data| data.len());
        }
        format!("{MEDIA}{};", self.serial)
    }

    /// How long [`Self::restore`] makes the text, at most.
    fn size(&self, text: &str) -> usize {
        let names = text.split(MEDIA).skip(1);
        let data = names.filter_map(|name| self.kept.get(&name.split(';').next()?.parse().ok()?));
        text.len() + data.map(|data| data.len()).sum::<usize>()
    }

    /// The text with every name replaced by its data; None when the data is no longer kept or the whole is over `max`.
    fn restore(&self, text: &str, max: usize) -> Option<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(MEDIA) {
            let (before, name) = rest.split_at(at);
            out.push_str(before);
            let name = &name[MEDIA.len()..];
            let end = name.find(';')?;
            let data = self.kept.get(&name[..end].parse().ok()?)?;
            if out.len() + data.len() > max {
                return None;
            }
            out.push_str(data);
            rest = &name[end + 1..];
        }
        out.push_str(rest);
        (out.len() <= max).then_some(out)
    }
}

// ------------------------------------------------------------------ one script

struct Look {
    id: String,
    until: Instant,
    reply: Tell,
}

/// What the last look returned, kept until it is sure that the app has it.
struct Given {
    id: String,
    items: Vec<Item>,
    end: Option<End>,
    /// Set once it was sent.
    until: Option<Instant>,
}

enum End {
    Completed(Option<String>),
    Terminated,
}

struct Run {
    pool: Arc<Pool>,
    key: Key,
    ctl: Arc<RunCtl>,
    say: Say,
    gate: Arc<Gate>,
    /// `ALL_TOOLS`: a call names a tool by its place here.
    tools: Vec<Value>,
    accepted: Instant,
    /// The bound of the present stage, as for `run_code`: a wait for a Worker, a start, a script.
    backstop: Option<Instant>,
    sent: bool,
    /// Output not yet handed out.
    items: Vec<Item>,
    /// The Worker call that waits until its output is wanted.
    held: Option<u64>,
    /// Worker calls that wait for the app, by call number (from 1, in the order they were passed on).
    open: BTreeSet<(u64, u64)>,
    calls: u64,
    /// Bytes of the answers given so far.
    answered: u64,
    look: Option<Look>,
    hand_over: Option<Instant>,
    end: Option<End>,
    /// The end was given to the app.
    handed: bool,
    given: Option<Given>,
    /// A look that was asked to end before it came.
    early: Option<String>,
    linger: Option<Instant>,
}

impl Run {
    /// Follows a submitted run in a task of its own. `events` is what the pool says about it.
    fn follow(
        (pool, key, ctl): (Arc<Pool>, Key, Arc<RunCtl>),
        say: Say,
        session: Arc<Shared>,
        tools: Vec<Value>,
        events: mpsc::UnboundedReceiver<Event>,
    ) -> Cell {
        let (tx, asks) = mpsc::unbounded_channel();
        let gate = Arc::new(Gate {
            over: AtomicBool::new(false),
            ctl: ctl.clone(),
            session,
        });
        let run = Self {
            pool,
            key,
            ctl,
            say,
            gate: gate.clone(),
            tools,
            accepted: key.0,
            backstop: Some(key.0 + pool::WORKER_WAIT),
            sent: false,
            items: Vec::new(),
            held: None,
            open: BTreeSet::new(),
            calls: 0,
            answered: 0,
            look: None,
            hand_over: None,
            end: None,
            handed: false,
            given: None,
            early: None,
            linger: None,
        };
        tokio::spawn(run.drive(events, asks));
        Cell { asks: tx, gate }
    }

    async fn drive(
        mut self,
        mut events: mpsc::UnboundedReceiver<Event>,
        mut asks: mpsc::UnboundedReceiver<Ask>,
    ) {
        // The run is on no Worker any more.
        let mut over = false;
        // The app dropped the script: it can neither look nor answer.
        let mut left = false;
        while !(over && (left || self.handed && self.given.is_none())) {
            let next = [
                self.backstop,
                self.linger,
                self.hand_over,
                self.look.as_ref().map(|look| look.until),
                self.given.as_ref().and_then(|given| given.until),
            ];
            let next = next.into_iter().flatten().min();
            tokio::select! {
                // The app first: a call that came before its cancel is not passed on after it.
                biased;
                ask = asks.recv(), if !left => match ask {
                    Some(ask) => self.ask(ask),
                    None => {
                        left = true;
                        self.look = None;
                        self.given = None;
                        if !self.ended() {
                            self.finish(End::Terminated);
                            self.cancel();
                        }
                    }
                },
                event = events.recv(), if !over => over = self.event(event),
                () = sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => self.time(),
            }
        }
    }

    fn time(&mut self) {
        let now = Instant::now();
        let due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if due(self.backstop) {
            self.backstop = None;
            if self.sent {
                self.pool.break_core(self.key);
            } else {
                let busy = self.pool.busy();
                self.pool.withdraw(self.key);
                self.finish(End::Completed(Some(busy.into())));
            }
        }
        if due(self.given.as_ref().and_then(|given| given.until)) {
            self.given = None;
        }
        if due(self.linger) {
            self.linger = None;
            self.cancel();
        }
        if due(self.hand_over) {
            self.give_way();
        } else if self.hand_over.is_none() && due(self.look.as_ref().map(|look| look.until)) {
            self.want_output();
        }
    }

    /// The look is due: a script that holds output back is asked for it first.
    fn want_output(&mut self) {
        if let Some(look) = &mut self.look {
            look.until = Instant::now() + Duration::from_secs(3600);
        }
        match self.held.take() {
            Some(call) => {
                self.relay(call, &json!({}));
                self.hand_over = Some(Instant::now() + HAND_OVER);
            }
            None => self.give_way(),
        }
    }

    fn give_way(&mut self) {
        self.hand_over = None;
        if let Some(look) = self.look.take() {
            self.give(look, None);
        }
    }

    /// Hands out the output so far, and the end if there is one.
    fn give(&mut self, look: Look, end: Option<End>) {
        let given = std::mem::take(&mut self.items);
        let media = lock(&self.gate.session.media);
        // Counted before it is made, and twice: it is sent as a copy.
        let size = size(&given, &media) * 2 + 512;
        let held = self.gate.session.unread.admit((), size);
        let items = if held.is_some() {
            show(&given, &media)
        } else {
            vec![Item::Text(
                "[The output was left out: too much waits for the app to read it.]".into(),
            )]
        };
        let outcome = match &end {
            None => Outcome::Yielded(items),
            Some(End::Terminated) => Outcome::Terminated(items),
            Some(End::Completed(error)) => Outcome::Completed(items, error.clone()),
        };
        drop(media);
        self.handed = end.is_some();
        self.given = Some(Given {
            id: look.id,
            items: given,
            end,
            until: None,
        });
        // Without a receiver its `Forget` is on the way here.
        let _ = look.reply.send((outcome, held));
    }

    /// The app does not have what the last look returned: it waits for the next one.
    fn take_back(&mut self) {
        if let Some(mut given) = self.given.take() {
            given.items.append(&mut self.items);
            self.items = given.items;
            if given.end.is_some() {
                self.end = given.end;
                self.handed = false;
            }
            self.hand_out();
        }
    }

    fn ask(&mut self, ask: Ask) {
        match ask {
            Ask::Look { id, within, reply } => {
                // An app looks again only once it has the last answer or has given it up.
                self.given.take_if(|given| given.until.is_some());
                if self.handed || self.look.is_some() || self.given.is_some() {
                    let outcome = if self.look.is_some() || self.given.is_some() {
                        Outcome::Watched
                    } else {
                        Outcome::Missing
                    };
                    let _ = reply.send((outcome, None));
                    return;
                }
                let early = self.early.take_if(|early| *early == id).is_some();
                let until = Instant::now() + if early { Duration::ZERO } else { within };
                self.look = Some(Look { id, until, reply });
                self.hand_out();
            }
            Ask::Yield(id) => {
                if self.look.as_ref().is_none_or(|look| look.id != id) {
                    self.early = Some(id);
                } else if self.hand_over.is_none() {
                    self.want_output();
                }
            }
            Ask::Arrived(id) => {
                if let Some(given) = self.given.as_mut().filter(|given| given.id == id) {
                    given.until = Some(Instant::now() + UNSURE);
                }
            }
            Ask::Forget(id) => {
                if self.look.as_ref().is_some_and(|look| look.id == id) {
                    self.look = None;
                    self.hand_over = None;
                } else if self.given.as_ref().is_some_and(|given| given.id == id) {
                    self.take_back();
                }
            }
            Ask::Terminate(reply) => {
                // The output goes to who ended the script, not to who watched it.
                if let Some(look) = self.look.take() {
                    let _ = look.reply.send((Outcome::Terminated(Vec::new()), None));
                }
                if self.handed {
                    // The end is with a look, or on its way there and comes back if that fails.
                    let _ = reply.send((Outcome::Missing, None));
                    return;
                }
                if !self.ended() {
                    self.finish(End::Terminated);
                    self.cancel();
                }
                let (id, until) = (String::new(), Instant::now());
                self.look = Some(Look { id, until, reply });
                self.hand_out();
            }
            Ask::Answer(call, answer) => {
                let Some(&(call, at)) = self.open.iter().find(|(open, _)| *open == call) else {
                    return;
                };
                self.open.remove(&(call, at));
                let answer = self.shape(answer);
                self.relay(at, &answer);
            }
        }
    }

    /// The app's answer as the script reads it.
    fn shape(&mut self, answer: Result<String, String>) -> Value {
        let answer = answer.and_then(|text| {
            let mut value = serde_json::from_str(&text)
                .map_err(|_| "The app's answer is not valid JSON.".to_owned())?;
            if text.len() > SMALL_MEDIA {
                lock(&self.gate.session.media).shorten(&mut value);
            }
            Ok(value)
        });
        let shaped = match answer {
            Ok(value) => json!({ "v": value }),
            Err(why) => json!({ "e": cut(&why, 64 * 1024) }),
        };
        // The answer travels as JSON text inside JSON: its quotes and controls count twice.
        let size = serde_json::to_string(&shaped.to_string()).map_or(usize::MAX, |s| s.len());
        if size > MAX_ANSWER {
            return json!({"e": format!(
                "The call finished, but its result is too large for a script ({size} bytes, at most {MAX_ANSWER}). Do \
                 not repeat it for this reason if it changed something. Ask for less: filter, page or limit the result."
            )});
        }
        if self.answered + size as u64 > MAX_ANSWERS {
            return json!({"e": "The call finished, but this script has received as much as one script may (about 3 MiB). \
                Do not repeat it for this reason if it changed something. Continue in another script."});
        }
        shaped
    }

    /// Answers a Worker call.
    fn relay(&mut self, call_id: u64, answer: &Value) {
        let text = answer.to_string();
        self.answered += serde_json::to_string(&text).map_or(0, |s| s.len()) as u64 + 256;
        let outcome = json!({"status": "response_received",
            "result": {"content": [], "structuredContent": {"j": text}}});
        let reply = Reply {
            call_id,
            outcome,
            alt: None,
            held: Vec::new(),
        };
        self.pool.tool_result(self.key, reply);
    }

    /// One event of the pool. True once the run is on no Worker any more.
    fn event(&mut self, event: Option<Event>) -> bool {
        let failed = match event {
            Some(Event::Sent(at)) => {
                self.sent = true;
                self.backstop = Some(at + START_BOUND);
                return false;
            }
            Some(Event::Requeued) => {
                self.sent = false;
                self.backstop = Some(self.accepted + pool::WORKER_WAIT);
                return false;
            }
            Some(Event::Started(at)) => {
                self.backstop = Some(at + Duration::from_secs(SCRIPT_SECONDS) + START_BOUND);
                return false;
            }
            Some(Event::Violated) => {
                self.fail("The isolated Worker broke its protocol and was ended.");
                return false;
            }
            Some(Event::Call {
                call_id,
                server_id,
                tool_id,
                arguments,
            }) => {
                if self.ended() {
                    self.relay(call_id, &json!({}));
                } else if (server_id.as_str(), tool_id.as_str()) != PAIR
                    || self.call(call_id, arguments).is_none()
                {
                    self.relay(
                        call_id,
                        &json!({"e": "This call is not part of the script's tools."}),
                    );
                }
                return false;
            }
            Some(Event::Result(execution)) => execution["error"]["message"]
                .as_str()
                .unwrap_or(
                    "The script ended without handing over its output; it may be over 1 MiB.",
                )
                .to_owned(),
            Some(Event::Ended { code, .. }) => result::message(code).to_owned(),
            None => "The isolated Worker was lost.".to_owned(),
        };
        self.backstop = None;
        self.linger = None;
        self.fail(&failed);
        true
    }

    fn fail(&mut self, why: &str) {
        if !self.ended() {
            self.finish(End::Completed(Some(why.into())));
        }
    }

    /// One call of the script; None when it has no valid form.
    fn call(&mut self, call_id: u64, mut m: Map<String, Value>) -> Option<()> {
        let output = m.remove("o");
        let wrote = output.is_some();
        if let Some(items) = output {
            for item in items.as_array()? {
                self.items.push(read_item(item)?);
            }
        }
        if let Some(tool) = m.get("t") {
            let tool = usize::try_from(tool.as_u64()?).ok()?;
            self.tools.get(tool)?;
            if self.gate.is_over() {
                self.relay(call_id, &json!({}));
                return Some(());
            }
            let input = match m.remove("a") {
                None => None,
                Some(Value::String(text)) => Some(text),
                Some(_) => return None,
            };
            let input = match input {
                Some(text) if text.contains(MEDIA) => {
                    let whole = lock(&self.gate.session.media).restore(&text, MAX_SHOWN);
                    let Some(whole) = whole else {
                        self.relay(call_id, &json!({"e": "The input names an image or sound that is too large or no \
                            longer kept. Nothing was called."}));
                        return Some(());
                    };
                    Some(whole)
                }
                input => input,
            };
            self.calls += 1;
            self.open.insert((self.calls, call_id));
            (self.say)(Said::Call {
                call: self.calls,
                tool,
                input,
            });
        } else if m.contains_key("d") {
            let error = m.remove("e").and_then(|e| e.as_str().map(str::to_owned));
            let kept = self.keep(m.remove("w"));
            self.relay(call_id, &json!({}));
            self.linger = Some(Instant::now() + LINGER);
            self.finish(End::Completed(error.or(kept.err())));
        } else if let Some(text) = m.get("n") {
            (self.say)(Said::Notify(text.as_str()?.to_owned()));
            self.relay(call_id, &json!({}));
        } else if m.contains_key("s") {
            let stored = lock(&self.gate.session.stored).clone();
            self.relay(
                call_id,
                &json!({"v": {"all": self.tools, "stored": stored}}),
            );
        } else if m.contains_key("y") {
            self.relay(call_id, &json!({}));
            self.give_way();
        } else if wrote {
            if let Some(before) = self.held.replace(call_id) {
                self.relay(before, &json!({}));
            }
            // What a due look waited for. The call is held like any other until the next one.
            if self.hand_over.is_some() {
                self.give_way();
            }
        } else {
            return None;
        }
        Some(())
    }

    /// Keeps what the script stored, all of it or nothing.
    fn keep(&self, writes: Option<Value>) -> Result<(), String> {
        let Some(Value::Object(writes)) = writes else {
            return Ok(());
        };
        let mut stored = lock(&self.gate.session.stored);
        let mut next = stored.clone();
        for (key, value) in writes {
            if let Value::String(value) = value {
                next.insert(key, value);
            }
        }
        if next.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > MAX_STORED {
            return Err(format!(
                "The stored values are over the {MAX_STORED} bytes one session may keep; none of this script were kept."
            ));
        }
        *stored = next;
        Ok(())
    }

    /// The script is over for the app: no call of it is passed on after this, and those still open are dropped.
    fn finish(&mut self, end: End) {
        self.gate.over.store(true, Ordering::Release);
        self.end = Some(end);
        self.hand_over = None;
        for (call, at) in std::mem::take(&mut self.open) {
            (self.say)(Said::Dropped { call });
            self.relay(at, &json!({}));
        }
        if let Some(at) = self.held.take() {
            self.relay(at, &json!({}));
        }
        (self.say)(Said::Closed { calls: self.calls });
        self.hand_out();
    }

    fn cancel(&mut self) {
        self.ctl.stop(Stop::User);
        self.pool.cancel(self.key, "user");
    }

    /// Gives the end to the open look, once.
    fn hand_out(&mut self) {
        if self.end.is_some()
            && let Some(look) = self.look.take()
        {
            let end = self.end.take();
            self.give(look, end);
        }
    }

    fn ended(&self) -> bool {
        self.handed || self.end.is_some()
    }
}

/// The most that [`show`] makes of this output.
fn size(items: &[Item], media: &Media) -> usize {
    let (mut texts, mut shown) = (0, 0);
    for item in items {
        match item {
            Item::Text(text) => texts += text.len(),
            Item::Image { url, .. } | Item::Audio(url) => shown += media.size(url),
        }
    }
    texts + shown.min(MAX_SHOWN)
}

/// Output as the app gets it, with its media.
fn show(items: &[Item], media: &Media) -> Vec<Item> {
    let mut room = MAX_SHOWN;
    let mut open = |url: &str| match media.restore(url, room) {
        Some(url) => {
            room -= url.len();
            Ok(url)
        }
        None => Err(Item::Text(
            "[An image or sound was left out: it is too large or no longer kept.]".into(),
        )),
    };
    let show = |item: &Item| match item {
        Item::Text(text) => Item::Text(text.clone()),
        Item::Image { url, detail } => {
            let detail = detail.clone();
            open(url).map_or_else(|note| note, |url| Item::Image { url, detail })
        }
        Item::Audio(url) => open(url).map_or_else(|note| note, Item::Audio),
    };
    items.iter().map(show).collect()
}

fn read_item(item: &Value) -> Option<Item> {
    let text = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
    if let Some(url) = text("i") {
        let detail = text("q");
        return Some(Item::Image { url, detail });
    }
    text("a")
        .map(Item::Audio)
        .or_else(|| text("t").map(Item::Text))
}

/// `ALL_TOOLS`, its descriptions shortened evenly when the whole is too much for one answer.
fn catalog(tools: &[Tool]) -> Vec<Value> {
    let whole: usize = tools
        .iter()
        .map(|t| t.name.len() + t.description.len() + 32)
        .sum();
    let most = if whole > MAX_CATALOG {
        MAX_CATALOG / 2 / tools.len()
    } else {
        usize::MAX
    };
    tools
        .iter()
        .map(|t| json!({"name": t.name, "description": cut(&t.description, most)}))
        .collect()
}

/// At most `most` bytes of the text, cut between characters.
fn cut(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

/// The core's end of the pipes, for tests of what runs on these sessions.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::job::FakeJob;
    use crate::run::Core;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::sync::watch;

    /// Its process exits when this goes or when it is terminated.
    pub(crate) struct Peer(DuplexStream, watch::Sender<bool>);

    impl Drop for Peer {
        fn drop(&mut self) {
            self.1.send_replace(true);
        }
    }

    /// An engine whose cores are the peers received here.
    pub(crate) fn engine() -> (Arc<Engine>, mpsc::UnboundedReceiver<Peer>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let launch = CoreLaunch::Pipes(Box::new(move || {
            let (ours, theirs) = tokio::io::duplex(1 << 22);
            let (output, input) = tokio::io::split(ours);
            let (exit, mut exited) = watch::channel(false);
            let killed = exit.clone();
            let _ = tx.send(Peer(theirs, exit));
            Ok(Core {
                output: Box::new(output),
                input: Box::new(input),
                terminate: Box::new(move || {
                    killed.send_replace(true);
                }),
                exit: Box::pin(async move { exited.wait_for(|exited| *exited).await.is_ok() }),
            })
        }));
        (Engine::new(launch, Arc::new(FakeJob(Ok(())))), rx)
    }

    impl Peer {
        pub(crate) async fn send(&mut self, frame: Value) {
            let _ = self.0.write_all(&pool::wire(&frame)).await;
        }

        pub(crate) async fn read(&mut self) -> Value {
            let size = self.0.read_u32().await.unwrap() as usize;
            let mut frame = vec![0; size];
            self.0.read_exact(&mut frame).await.unwrap();
            serde_json::from_slice(&frame).unwrap()
        }

        /// Opens the Worker, takes its first run and starts it.
        pub(crate) async fn open(&mut self) -> Value {
            self.send(
                json!({"type": "hello", "relay_version": pool::RELAY_VERSION, "ipc_version": 1}),
            )
            .await;
            let open = self.read().await;
            assert_eq!(
                open["announced"],
                json!([{"server_id": "app", "tool_id": "call"}])
            );
            self.send(json!({"type": "ready"})).await;
            self.run().await
        }

        pub(crate) async fn run(&mut self) -> Value {
            let run = self.read().await;
            assert_eq!(run["type"], "run");
            self.send(json!({"type": "started", "run": run["run"]}))
                .await;
            run
        }

        pub(crate) async fn call(&mut self, run: u64, call_id: u64, arguments: Value) {
            self.send(
                json!({"type": "tool_call", "run": run, "call_id": call_id, "server_id": "app",
                "tool_id": "call", "arguments": arguments}),
            )
            .await;
        }

        /// The next answer: its call and the text's JSON.
        pub(crate) async fn answer(&mut self) -> (u64, Value) {
            let frame = self.read().await;
            assert_eq!(frame["type"], "tool_result", "{frame}");
            let text = frame["outcome"]["result"]["structuredContent"]["j"]
                .as_str()
                .unwrap();
            (
                frame["call_id"].as_u64().unwrap(),
                serde_json::from_str(text).unwrap(),
            )
        }

        pub(crate) async fn result(&mut self, run: u64) {
            self.send(json!({"type": "result", "run": run, "execution": {"run_id": "r", "status": "completed",
                "output": {"value": 0, "content": []}, "error": null, "cleanup": "deferred", "calls": []}}))
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Peer, engine};
    use super::*;
    use crate::record::Code;

    fn tools() -> Vec<Tool> {
        ["exec_command", "mcp__a__b"]
            .map(|name| Tool {
                name: name.into(),
                description: format!("about {name}"),
            })
            .into()
    }

    fn listen() -> (Say, mpsc::UnboundedReceiver<Said>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(move |said| drop(tx.send(said))), rx)
    }

    const LONG: Duration = Duration::from_secs(600);

    /// A look whose outcome reaches the app.
    async fn arrived(cell: &Cell, id: &str, within: Duration) -> Outcome {
        let shown = cell.look(id.into(), within).await;
        let outcome = shown.outcome.clone();
        drop(shown.arrived());
        outcome
    }

    async fn started(
        scripts: &Scripts,
        peers: &mut mpsc::UnboundedReceiver<Peer>,
    ) -> (Cell, mpsc::UnboundedReceiver<Said>, Peer) {
        let (say, said) = listen();
        let cell = scripts.start("text(1)", &tools(), say).unwrap();
        let mut core = peers.recv().await.unwrap();
        core.open().await;
        (cell, said, core)
    }

    #[test]
    fn a_tool_name_becomes_the_name_a_script_can_use() {
        assert_eq!(identifier("exec_command"), "exec_command");
        assert_eq!(identifier("mcp__a-b.c/d"), "mcp__a_b_c_d");
        assert_eq!(identifier("9lives"), "_lives");
        assert_eq!(identifier(""), "_");
    }

    #[test]
    fn a_script_stays_on_its_own_lines_and_under_the_code_limit() {
        let code = compose("a\nb", &tools()).unwrap();
        assert_eq!(code.lines().count(), 3);
        assert!(code.lines().next().unwrap().ends_with("try{a"));
        assert!(code.contains(r#"(["exec_command","mcp__a__b"],false);"#));
        assert!(compose("ALL_TOOLS", &tools()).unwrap().contains(",true);"));
        assert!(compose(&"x".repeat(MAX_CODE), &tools()).is_err());
    }

    #[tokio::test]
    async fn a_call_goes_to_the_app_by_its_number_and_its_answer_comes_back() {
        let (engine, mut peers) = engine();
        let scripts = engine.session();
        let (cell, mut said, mut core) = started(&scripts, &mut peers).await;
        core.call(0, 0, json!({"t": 1, "a": "{\"q\":1}", "o": [{"t": "one"}]}))
            .await;
        assert_eq!(
            said.recv().await,
            Some(Said::Call {
                call: 1,
                tool: 1,
                input: Some("{\"q\":1}".into())
            })
        );
        // A number outside the list, and a call that is none of the known forms, reach nobody.
        core.call(0, 1, json!({"t": 2})).await;
        core.call(0, 2, json!({"x": 1})).await;
        for call in [1, 2] {
            let (at, answer) = core.answer().await;
            assert!(at == call && answer["e"].is_string(), "{answer}");
        }
        cell.answer(1, Ok("{\"r\":[1]}".into()));
        assert_eq!(core.answer().await, (0, json!({"v": {"r": [1]}})));
        // A second answer to the same call changes nothing.
        cell.answer(1, Err("late".into()));
        core.call(0, 3, json!({"t": 0})).await;
        assert_eq!(
            said.recv().await,
            Some(Said::Call {
                call: 2,
                tool: 0,
                input: None
            })
        );
        cell.answer(2, Err("refused".into()));
        assert_eq!(core.answer().await, (3, json!({"e": "refused"})));
        core.call(
            0,
            4,
            json!({"d": 1, "o": [{"t": "two"}], "e": "Error: x", "w": {"k": "1"}}),
        )
        .await;
        let items = vec![Item::Text("one".into()), Item::Text("two".into())];
        let outcome = cell.look("a".into(), LONG).await;
        let end = Outcome::Completed(items, Some("Error: x".into()));
        assert_eq!(outcome.outcome, end);
        assert_eq!(said.recv().await, Some(Said::Closed { calls: 2 }));
        // The end is handed out again only when it did not arrive or was given up right after. On its way nothing else
        // takes it.
        assert_eq!(cell.look("x".into(), LONG).await.outcome, Outcome::Watched);
        assert_eq!(cell.terminate().await.outcome, Outcome::Missing);
        drop(outcome);
        assert_eq!(arrived(&cell, "b", LONG).await, end);
        cell.forget("b".into());
        assert_eq!(arrived(&cell, "c", LONG).await, end);
        assert_eq!(arrived(&cell, "d", LONG).await, Outcome::Missing);
        assert_eq!(core.answer().await, (4, json!({})));
        core.result(0).await;
        // The next script of the session finds what this one stored; another session does not.
        let (say, _said) = listen();
        let _next = scripts.start("load('k')", &tools(), say).unwrap();
        core.run().await;
        core.call(1, 0, json!({"s": 1})).await;
        let (_, answer) = core.answer().await;
        assert_eq!(answer["v"]["stored"], json!({"k": "1"}));
        assert_eq!(
            answer["v"]["all"][1],
            json!({"name": "mcp__a__b", "description": "about mcp__a__b"})
        );
        let other = engine.session();
        let (_cell, _said, mut core) = started(&other, &mut peers).await;
        core.call(0, 0, json!({"s": 1})).await;
        assert_eq!(core.answer().await.1["v"]["stored"], json!({}));
    }

    #[tokio::test(start_paused = true)]
    async fn a_look_asks_for_output_held_back_and_a_second_look_waits_its_turn() {
        let (engine, mut peers) = engine();
        let scripts = engine.session();
        let (cell, _said, mut core) = started(&scripts, &mut peers).await;
        core.call(0, 0, json!({"o": [{"t": "one"}]})).await;
        let look = tokio::spawn({
            let cell = cell.clone();
            async move { arrived(&cell, "a", Duration::from_secs(10)).await }
        });
        tokio::task::yield_now().await;
        assert_eq!(arrived(&cell, "b", LONG).await, Outcome::Watched);
        assert_eq!(core.answer().await, (0, json!({})));
        core.call(0, 1, json!({"o": [{"t": "two"}]})).await;
        let items = vec![Item::Text("one".into()), Item::Text("two".into())];
        assert_eq!(look.await.unwrap(), Outcome::Yielded(items.clone()));
        // What did not arrive comes with the next look, before what is new.
        cell.forget("a".into());
        core.call(0, 2, json!({"o": [{"t": "three"}]})).await;
        assert_eq!(core.answer().await, (1, json!({})));
        // However long its sending takes, and by whatever way it fails.
        let look = cell.look("c".into(), Duration::from_secs(1)).await;
        let three = Outcome::Yielded([items, vec![Item::Text("three".into())]].concat());
        assert_eq!(look.outcome, three);
        tokio::time::sleep(UNSURE * 3).await;
        drop(look);
        assert_eq!(arrived(&cell, "f", Duration::from_secs(1)).await, three);
        tokio::time::sleep(UNSURE * 3).await;
        cell.forget("f".into());
        // Nothing new: the look ends all the same. An early yield too, also one that overtook its look.
        cell.yield_now("e".into());
        let look = arrived(&cell, "e", LONG).await;
        assert_eq!(look, Outcome::Yielded(Vec::new()));
        let look = tokio::spawn({
            let cell = cell.clone();
            async move { arrived(&cell, "d", LONG).await }
        });
        tokio::task::yield_now().await;
        cell.yield_now("other".into());
        cell.yield_now("d".into());
        assert_eq!(look.await.unwrap(), Outcome::Yielded(Vec::new()));
    }

    #[tokio::test]
    async fn a_call_that_waits_beside_a_cancel_or_the_workers_end_is_not_passed_on() {
        let lost = Event::Ended {
            code: Code::CleanupFailed,
            limit: None,
            execution: None,
        };
        for end in [None, Some(lost), Some(Event::Violated)] {
            let (engine, _peers) = engine();
            let (tx, events) = mpsc::unbounded_channel();
            let (say, mut said) = listen();
            let pool = engine.blocks.take(&engine.launch).unwrap();
            let ctl = Arc::<RunCtl>::default();
            let of = (pool, (Instant::now(), 0), ctl.clone());
            let cell = Run::follow(of, say, Arc::default(), catalog(&tools()), events);
            // One thread: the script's task runs only at the next await, and finds both.
            let Value::Object(arguments) = json!({"t": 0, "o": [{"t": "one"}]}) else {
                unreachable!()
            };
            let call = Event::Call {
                call_id: 0,
                server_id: PAIR.0.into(),
                tool_id: PAIR.1.into(),
                arguments,
            };
            tx.send(call).unwrap();
            if let Some(end) = end {
                // As the pool does it.
                ctl.lose();
                tx.send(end).unwrap();
                let outcome = arrived(&cell, "a", LONG).await;
                assert!(matches!(outcome, Outcome::Completed(items, Some(_)) if items.len() == 1));
            } else {
                let outcome = cell.terminate().await.outcome.clone();
                assert_eq!(outcome, Outcome::Terminated(Vec::new()));
            }
            assert!(cell.is_over());
            assert_eq!(said.recv().await, Some(Said::Closed { calls: 0 }));
        }
    }

    #[test]
    fn tools_that_a_script_cannot_tell_apart_get_a_number_each() {
        let tools = [
            ("a-b", "one"),
            ("a_b", "two"),
            ("a_b_1", "three"),
            ("c", "four"),
        ];
        let named = named(tools.into_iter());
        let names: Vec<_> = named.iter().map(|tool| &*tool.name).collect();
        assert_eq!(names, ["a_b_2", "a_b_3", "a_b_1", "c"]);
        assert_eq!(named[0].description, "a-b: one");
        assert_eq!(named[2].description, "three");
    }

    #[test]
    fn what_waits_for_an_app_is_bounded_for_a_session_and_for_all() {
        let whole = Arc::<Backlog>::default();
        let parts = [(); 5].map(|()| whole.part());
        let mut first = parts[0].admit((), MAX_WAITING - 1).unwrap();
        assert!(first.grow(1) && !first.grow(1));
        let held: Vec<_> = parts[1..]
            .iter()
            .filter_map(|p| p.admit((), MAX_WAITING))
            .collect();
        assert_eq!(held.len(), 3, "the fourth does not fit into the whole");
        assert_eq!(parts[4].bytes.load(Ordering::Relaxed), 0);
        drop((first, held));
        assert_eq!(whole.bytes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn an_ended_script_passes_on_no_call_and_drops_the_open_ones() {
        let (engine, mut peers) = engine();
        let scripts = engine.session();
        let (cell, mut said, mut core) = started(&scripts, &mut peers).await;
        core.call(0, 0, json!({"t": 0, "o": [{"t": "one"}]})).await;
        assert!(matches!(
            said.recv().await,
            Some(Said::Call { call: 1, .. })
        ));
        let shown = cell.terminate().await;
        let one = Outcome::Terminated(vec![Item::Text("one".into())]);
        assert_eq!(shown.outcome, one);
        drop(shown.arrived());
        core.call(0, 1, json!({"t": 0})).await;
        assert_eq!(said.recv().await, Some(Said::Dropped { call: 1 }));
        assert_eq!(said.recv().await, Some(Said::Closed { calls: 1 }));
        assert_eq!(cell.terminate().await.outcome, Outcome::Missing);
        assert_eq!(core.read().await["type"], "cancel");
        core.result(0).await;
        assert_eq!(said.recv().await, None, "nothing after the end");
    }

    #[tokio::test]
    async fn a_lost_worker_and_a_closed_session_end_the_script() {
        let (engine, mut peers) = engine();
        let scripts = engine.session();
        let (cell, mut said, mut core) = started(&scripts, &mut peers).await;
        core.call(0, 0, json!({"t": 0})).await;
        assert!(matches!(
            said.recv().await,
            Some(Said::Call { call: 1, .. })
        ));
        drop(core);
        let outcome = arrived(&cell, "a", LONG).await;
        assert!(
            matches!(&outcome, Outcome::Completed(items, Some(_)) if items.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(said.recv().await, Some(Said::Dropped { call: 1 }));
        let (say, _said) = listen();
        let next = scripts.start("1", &tools(), say).unwrap();
        scripts.close(Instant::now()).await;
        assert!(matches!(
            arrived(&next, "a", LONG).await,
            Outcome::Completed(_, Some(_))
        ));
        let (say, _said) = listen();
        assert!(scripts.start("1", &tools(), say).is_err());
    }

    #[tokio::test]
    async fn every_block_of_slots_is_given_once_and_comes_back_when_it_is_empty() {
        let (engine, mut peers) = engine();
        let mut held = Vec::new();
        for _ in 0..SESSIONS {
            let scripts = engine.session();
            let (say, _) = listen();
            scripts.start("1", &tools(), say).unwrap();
            held.push(scripts);
        }
        let more = engine.session();
        let (say, _) = listen();
        assert!(more.start("1", &tools(), say).is_err(), "all in use");
        held[0].close(Instant::now()).await;
        let (say, _) = listen();
        assert!(more.start("1", &tools(), say).is_ok());
        assert!(peers.recv().await.is_some());
    }

    #[test]
    fn media_stays_outside_the_script_and_comes_back_whole() {
        let mut media = Media::default();
        let data = "QUJD".repeat(8 * 1024);
        let url = format!("data:image/png;base64,{data}");
        let mut value = json!({"content": [{"type": "image", "data": data, "mimeType": "image/png"}],
            "image_url": url, "text": data, "data": format!("{data} \"")});
        let whole = value.clone();
        media.shorten(&mut value);
        assert_eq!(value["text"], whole["text"], "only under a media key");
        assert_eq!(value["data"], whole["data"], "only base64");
        assert!(
            value["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,codemode-media-")
        );
        assert!(value["content"][0]["data"].as_str().unwrap().len() < 32);
        let back = media.restore(&value.to_string(), 1 << 20).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&back).unwrap(), whole);
        assert_eq!(
            media.restore(&value.to_string(), 1000),
            None,
            "over the room"
        );
        assert_eq!(
            media.restore("codemode-media-99;", 1000),
            None,
            "never kept"
        );
        assert_eq!(media.restore("plain", 5).as_deref(), Some("plain"));
        for _ in 0..3 {
            media.keep("A".repeat(MAX_MEDIA / 2));
        }
        assert!(media.bytes <= MAX_MEDIA && media.kept.len() <= 2);
    }
}

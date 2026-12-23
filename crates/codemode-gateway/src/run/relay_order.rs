use super::tests::{
    Recipient, core_downstream, downstream_revision, downstream_with, echo_params, echo_target,
    recipient_revision, reply_for, warm,
};
use super::*;
use crate::guard::{Answer, HostGuard, HostHandle, Reply, SessionEnd, SynthClose, SynthState};
use crate::job::FakeJob;
use crate::pool::seam::{RESERVE, Reads, frame, reader};
use crate::pool::{WORKER_WAIT, WORKERS_PER_SESSION};
use crate::server::Gateway;
use crate::settings::{Host, Mode};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::task::{Context, Waker};
use tokio::io::{AsyncWriteExt, DuplexStream, ReadHalf, SimplexStream, WriteHalf, duplex};

#[derive(Default)]
struct Taken {
    script: VecDeque<usize>,
    open: bool,
    flush_held: bool,
    bytes: Vec<u8>,
    polls: u32,
    flush_polls: u32,
    flushed: u32,
    waker: Option<Waker>,
    flush_waker: Option<Waker>,
    dropped: bool,
    fail: bool,
    /// Every flush completes with an error.
    flush_fail: bool,
    /// The write after this many bytes unwinds, as a defective adapter might.
    panic_after: Option<usize>,
    /// The next write takes all but this many of the bytes it is offered.
    leave: Option<usize>,
}

fn wake(waker: Option<Waker>) {
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// The test's control of one adapter.
#[derive(Clone, Default)]
struct Adapter(Arc<Mutex<Taken>>);

impl Adapter {
    fn with<R>(&self, f: impl FnOnce(&mut Taken) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }

    fn script(&self, take: &[usize]) {
        let waker = self.with(|t| {
            t.script.extend(take.iter().copied());
            t.waker.take()
        });
        wake(waker);
    }

    fn open(&self) {
        let waker = self.with(|t| {
            t.open = true;
            t.waker.take()
        });
        wake(waker);
    }

    /// The next write takes all but its last `keep` bytes, then the adapter holds.
    fn leave_last(&self, keep: usize) {
        let waker = self.with(|t| {
            t.leave = Some(keep);
            t.waker.take()
        });
        wake(waker);
    }

    /// Every later write fails.
    fn fail(&self) {
        let waker = self.with(|t| {
            t.fail = true;
            t.waker.take()
        });
        wake(waker);
    }

    /// Every later flush fails.
    fn fail_flush(&self) {
        let waker = self.with(|t| {
            t.flush_fail = true;
            t.flush_waker.take()
        });
        wake(waker);
    }

    /// The write after `taken` bytes unwinds.
    fn panic_after(&self, taken: usize) {
        self.with(|t| t.panic_after = Some(taken));
    }

    fn hold_flush(&self, held: bool) {
        let waker = self.with(|t| {
            t.flush_held = held;
            if held { None } else { t.flush_waker.take() }
        });
        wake(waker);
    }

    fn bytes(&self) -> Vec<u8> {
        self.with(|t| t.bytes.clone())
    }

    fn len(&self) -> usize {
        self.with(|t| t.bytes.len())
    }

    fn polls(&self) -> u32 {
        self.with(|t| t.polls)
    }

    fn flush_polls(&self) -> u32 {
        self.with(|t| t.flush_polls)
    }

    fn flushed(&self) -> u32 {
        self.with(|t| t.flushed)
    }

    /// Forgets what was taken, so that a test counts from here.
    fn reset(&self) {
        self.with(|t| {
            t.bytes.clear();
            (t.polls, t.flush_polls, t.flushed) = (0, 0, 0);
        });
    }

    fn dropped(&self) -> bool {
        self.with(|t| t.dropped)
    }
}

/// What the writer owns: dropping it is the request for closure.
struct Handle(Adapter);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.with(|t| t.dropped = true);
    }
}

impl AsyncWrite for Handle {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let unwind = self.0.with(|t| {
            t.polls += 1;
            t.panic_after == Some(t.bytes.len())
        });
        assert!(!unwind, "synthetic adapter unwind");
        self.0.with(|t| {
            if t.fail {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            if let Some(keep) = t.leave
                && buf.len() > keep
            {
                t.leave = None;
                let n = buf.len() - keep;
                t.bytes.extend_from_slice(&buf[..n]);
                return Poll::Ready(Ok(n));
            }
            match t.script.pop_front().or(t.open.then_some(usize::MAX)) {
                None => {
                    t.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
                Some(n) => {
                    let n = n.min(buf.len());
                    t.bytes.extend_from_slice(&buf[..n]);
                    Poll::Ready(Ok(n))
                }
            }
        })
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.with(|t| {
            t.flush_polls += 1;
            if t.flush_held {
                t.flush_waker = Some(cx.waker().clone());
                Poll::Pending
            } else if t.flush_fail {
                Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
            } else {
                t.flushed += 1;
                Poll::Ready(Ok(()))
            }
        })
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..500 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("not reached: {what}");
}

/// The adapter took exactly this many bytes.
async fn taken(a: &Adapter, len: usize) {
    let a = a.clone();
    until("the bytes were taken", move || a.len() == len).await;
}

const RUN_SECONDS: u64 = 120;

fn run_frame(run: u64) -> Vec<u8> {
    frame(&json!({"type": "run", "run": run, "code": "g", "timeout_seconds": RUN_SECONDS}))
}

fn result_frame(run: u64, call_id: u64, outcome: &Value) -> Vec<u8> {
    frame(&json!({"type": "tool_result", "run": run, "call_id": call_id, "outcome": outcome}))
}

fn received() -> Value {
    json!({"status": RESPONSE_RECEIVED})
}

fn cancel_frame(run: u64, reason: &str) -> Vec<u8> {
    frame(&json!({"type": "cancel", "run": run, "reason": reason}))
}

fn stop_frame(reason: &str) -> Vec<u8> {
    frame(&json!({"type": "stop", "reason": reason}))
}

fn hello() -> Value {
    json!({"type": "hello", "relay_version": 3, "ipc_version": 2})
}

fn started(run: u64) -> Value {
    json!({"type": "started", "run": run})
}

fn call(run: u64, id: u64) -> Value {
    json!({"type": "tool_call", "run": run, "call_id": id, "server_id": "synth", "tool_id": "echo",
        "arguments": {}})
}

fn terminal(run: u64) -> Value {
    json!({"type": "result", "run": run, "execution": {"run_id": "r", "status": "failed", "output": null,
        "error": null, "cleanup": "deferred", "calls": []}})
}

/// The frames of a core's stdin in order (a four-byte length and a JSON body each), and the bytes they used. A
/// frame the adapter has only partly taken is not counted.
fn complete_frames(bytes: &[u8]) -> (Vec<Value>, usize) {
    let (mut at, mut frames) = (0, Vec::new());
    while at + 4 <= bytes.len() {
        let n =
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        if at + 4 + n > bytes.len() {
            break;
        }
        frames.push(serde_json::from_slice(&bytes[at + 4..at + 4 + n]).expect("a JSON frame"));
        at += 4 + n;
    }
    (frames, at)
}

/// The types of the frames the core's stdin took, every byte accounted for.
fn took(a: &Adapter) -> Vec<String> {
    let bytes = a.bytes();
    let (frames, used) = complete_frames(&bytes);
    assert_eq!(used, bytes.len(), "no partial frame was left");
    kinds(&frames)
}

// ---------------------------------------------------------------- a supervised core over scripted ends

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waits {
    /// Confirms the exit once the termination request reached it.
    Confirms,
    /// As [Waits::Confirms], but only [LATE] after the request, inside the observer's bound.
    Late,
    /// Never observed.
    Never,
    /// Not observed in the bound; the retention sees the exit once the log says so.
    Stays,
    /// The observation itself fails at once.
    Fails,
    /// Exits on its own once the log says so (or when killed): a natural exit, whenever the test chooses.
    Natural,
}

/// How late [Waits::Late] confirms the exit after the termination request.
const LATE: Duration = Duration::from_millis(500);

/// A supervised child whose every fact is logged in order.
struct Probe {
    waits: Waits,
    killed: bool,
    log: Log,
}

impl Supervised for Probe {
    async fn wait(&mut self) -> bool {
        self.log.lock().unwrap().push("wait");
        match self.waits {
            Waits::Fails => false,
            Waits::Confirms if self.killed => true,
            Waits::Late if self.killed => {
                tokio::time::sleep(LATE).await;
                true
            }
            Waits::Never | Waits::Stays | Waits::Confirms | Waits::Late => {
                std::future::pending::<bool>().await
            }
            Waits::Natural => loop {
                if self.killed || self.log.lock().unwrap().contains(&"exits") {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            },
        }
    }

    fn start_kill(&mut self) {
        self.killed = true;
        self.log.lock().unwrap().push("kill");
    }

    fn retain(self) -> impl Future<Output = bool> + Send + 'static {
        self.log.lock().unwrap().push("retain");
        async move {
            if self.waits != Waits::Stays {
                return false;
            }
            while !self.log.lock().unwrap().contains(&"exits") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            true
        }
    }
}

type Log = Arc<Mutex<Vec<&'static str>>>;

fn supervised(waits: Waits) -> (Arc<Notify>, oneshot::Receiver<bool>, Log) {
    let log: Log = Arc::default();
    let request = Arc::new(Notify::new());
    let (exited, exit) = oneshot::channel();
    tokio::spawn(supervise(
        Probe {
            waits,
            killed: false,
            log: log.clone(),
        },
        request.clone(),
        exited,
    ));
    (request, exit, log)
}

fn count(log: &Log, what: &str) -> usize {
    log.lock().unwrap().iter().filter(|e| **e == what).count()
}

/// A read failure the test causes at a moment of its choosing.
#[derive(Default)]
struct Trip {
    failed: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Trip {
    fn fail(&self) {
        self.failed.store(true, Ordering::SeqCst);
        wake(self.waker.lock().unwrap().take());
    }
}

/// The core's stdout, which fails its next read once tripped and says when the Gateway let go of it.
struct Faulty {
    inner: DuplexStream,
    trip: Arc<Trip>,
    released: Arc<AtomicBool>,
}

impl AsyncRead for Faulty {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.trip.failed.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        *this.trip.waker.lock().unwrap() = Some(cx.waker().clone());
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl Drop for Faulty {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

/// One started core as the test holds it: the production observer (`supervised_core`) around a [Probe], its stdin an
/// [Adapter] that takes nothing until told to, its stdout the test's to write, end or fail.
struct CoreEnd {
    a: Adapter,
    out: Option<DuplexStream>,
    trip: Arc<Trip>,
    released: Arc<AtomicBool>,
    log: Log,
}

struct Cores {
    rx: mpsc::UnboundedReceiver<CoreEnd>,
    starts: Arc<AtomicUsize>,
}

fn cores(waits: Waits) -> (CoreLaunch, Cores) {
    cores_with(waits, |_| {})
}

/// `prepare` sets each core's adapter before the Gateway holds it.
fn cores_with(
    waits: Waits,
    prepare: impl Fn(&Adapter) + Send + Sync + 'static,
) -> (CoreLaunch, Cores) {
    let (tx, rx) = mpsc::unbounded_channel();
    let starts = Arc::new(AtomicUsize::new(0));
    let counted = starts.clone();
    let launch = CoreLaunch::Pipes(Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        let (out, gateway_out) = duplex(64 * 1024);
        let end = CoreEnd {
            a: Adapter::default(),
            out: Some(out),
            trip: Arc::default(),
            released: Arc::default(),
            log: Arc::default(),
        };
        prepare(&end.a);
        let core = supervised_core(
            Probe {
                waits,
                killed: false,
                log: end.log.clone(),
            },
            Box::new(Faulty {
                inner: gateway_out,
                trip: end.trip.clone(),
                released: end.released.clone(),
            }),
            Box::new(Handle(end.a.clone())),
        );
        let _ = tx.send(end);
        Ok(core)
    }));
    (launch, Cores { rx, starts })
}

impl Cores {
    async fn next(&mut self) -> CoreEnd {
        timeout(Duration::from_secs(5), self.rx.recv())
            .await
            .expect("a core starts within the bound")
            .expect("the launch is alive")
    }

    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
}

impl CoreEnd {
    async fn raw(&mut self, bytes: &[u8]) {
        let out = self.out.as_mut().expect("an open stdout");
        out.write_all(bytes).await.unwrap();
    }

    async fn send(&mut self, body: Value) {
        self.raw(&frame(&body)).await;
    }

    /// hello, the Gateway's `open` taken whole and flushed, then ready. What the adapter took is forgotten.
    async fn ready(&mut self) {
        self.send(hello()).await;
        self.a.script(&[usize::MAX]);
        let a = self.a.clone();
        until("the open frame was flushed", move || a.flushed() >= 1).await;
        assert_eq!(took(&self.a), ["open"]);
        self.a.reset();
        self.send(json!({"type": "ready"})).await;
    }

    fn kills(&self) -> usize {
        count(&self.log, "kill")
    }

    /// The process exits on its own ([Waits::Natural]).
    fn exits(&self) {
        self.log.lock().unwrap().push("exits");
    }
}

// ---------------------------------------------------------------- the pool's own link task, a run's consumer held

/// One run as its consumer holds it: it hears the events and acts on none.
struct Placed {
    ctl: Arc<RunCtl>,
    owner: Arc<RequestBudget>,
    key: Key,
    events: mpsc::UnboundedReceiver<Event>,
}

impl Placed {
    async fn event(&mut self) -> Event {
        timeout(Duration::from_secs(120), self.events.recv())
            .await
            .expect("an event within the bound")
            .expect("the run is not forgotten")
    }

    /// The event that ends the run with no result, after whatever came before it.
    async fn ended(&mut self) -> (Code, Option<(&'static str, u64)>, Option<Value>) {
        loop {
            match self.event().await {
                Event::Ended {
                    code,
                    limit,
                    execution,
                } => return (code, limit, execution),
                Event::Result(_) => panic!("a result ended the run"),
                _ => {}
            }
        }
    }

    /// The names of the events that came and were not looked at yet.
    fn heard(&mut self) -> Vec<&'static str> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .map(|event| match event {
                Event::Sent(_) => "sent",
                Event::Requeued => "requeued",
                Event::Violated => "violated",
                Event::Started(_) => "started",
                Event::Call { .. } => "call",
                Event::Result(_) => "result",
                Event::Ended { .. } => "ended",
            })
            .collect()
    }

    /// The run's stop as its own task passes it on: accepted in the Host's order, then told to the pool.
    fn stop(&self, pool: &Pool, why: Stop) {
        self.ctl.stop(why);
        let reason = match why {
            Stop::User => "user",
            Stop::Shutdown => "shutdown",
        };
        pool.cancel(self.key, reason);
    }
}

/// A real pool whose first core and first run (number 0) the test holds.
struct Wired {
    pool: Arc<Pool>,
    session: Session,
    synth: Arc<SynthState>,
    cores: Cores,
    core: CoreEnd,
    a: Adapter,
    run: Placed,
    /// The verdicts there were when the run frame was first offered.
    base: usize,
}

fn place(pool: &Arc<Pool>, session: &Session, owner: Arc<RequestBudget>) -> Placed {
    let ctl = Arc::new(RunCtl::default());
    assert!(ctl.order.set(session.order.clone()).is_ok());
    assert!(ctl.owner.set(owner.clone()).is_ok());
    let (tx, events) = mpsc::unbounded_channel();
    let job = crate::pool::Job {
        code: "g".into(),
        input: None,
        timeout_seconds: RUN_SECONDS,
        ctl: ctl.clone(),
        events: tx,
    };
    let key = pool.submit(session.clone(), Instant::now(), job);
    Placed {
        ctl,
        owner,
        key,
        events,
    }
}

/// A started core with one waiting run over the caller's own downstream and scope: nothing was said yet.
async fn booted_over(ds: Arc<Downstream>, owner: Arc<RequestBudget>, waits: Waits) -> Wired {
    let (launch, mut cores) = cores(waits);
    let pool = Arc::new(Pool::new(launch));
    let session = Session {
        downstream: ds,
        announced: Arc::default(),
        order: owner.order.clone(),
    };
    let run = place(&pool, &session, owner);
    let core = cores.next().await;
    Wired {
        a: core.a.clone(),
        pool,
        session,
        synth: SynthState::new(),
        cores,
        core,
        run,
        base: 0,
    }
}

async fn booted() -> Wired {
    let synth = SynthState::new();
    let owner = synth
        .begin_request(Instant::now() + BACKSTOP)
        .budget()
        .clone();
    let ds = Arc::new(core_downstream(Arc::new(FakeJob(Ok(())))));
    let mut w = booted_over(ds, owner, Waits::Confirms).await;
    w.synth = synth;
    w
}

/// The core is ready and run 0 is offered to an adapter that takes nothing yet.
async fn wired() -> Wired {
    let mut w = booted().await;
    w.offered().await;
    w
}

/// As [wired], and the whole run frame was handed off and flushed.
async fn whole() -> Wired {
    let mut w = wired().await;
    w.whole().await;
    w
}

/// As [whole], and the core said started.
async fn active() -> Wired {
    let mut w = whole().await;
    w.say(started(0)).await;
    w
}

impl Wired {
    async fn offered(&mut self) {
        self.core.ready().await;
        let a = self.a.clone();
        until("the run frame was offered", move || a.polls() >= 1).await;
        self.base = self.pool.verdicts().len();
    }

    async fn whole(&mut self) {
        self.a.script(&[usize::MAX]);
        let a = self.a.clone();
        until("the run frame was flushed", move || a.flushed() >= 1).await;
        assert_eq!(self.a.bytes(), run_frame(0));
    }

    /// The verdicts on the frames after ready, once there are `n`.
    async fn verdicts(&self, n: usize) -> Vec<&'static str> {
        let (pool, all) = (self.pool.clone(), self.base + n);
        until("the frames were decided", move || {
            pool.verdicts().len() >= all
        })
        .await;
        self.pool.verdicts().split_off(self.base)
    }

    /// One core frame, and its verdict.
    async fn verdict(&mut self, body: Value) -> &'static str {
        let before = self.pool.verdicts().len() - self.base;
        self.core.send(body).await;
        self.verdicts(before + 1).await[before]
    }

    /// One core frame the Gateway accepts.
    async fn say(&mut self, body: Value) {
        assert_eq!(self.verdict(body.clone()).await, "accept", "{body}");
    }

    /// Another run over the same session.
    fn another(&self) -> Placed {
        let owner = self.synth.begin_request(Instant::now() + BACKSTOP);
        place(&self.pool, &self.session, owner.budget().clone())
    }

    /// The consumer's answer to a call of run 0.
    fn answer(&self, call_id: u64) {
        self.reply(call_id, received(), None);
    }

    fn reply(&self, call_id: u64, outcome: Value, alt: Option<Alt>) {
        let held = Vec::new();
        self.pool.tool_result(
            self.run.key,
            crate::pool::Reply {
                call_id,
                outcome,
                alt,
                held,
            },
        );
    }

    /// The core closes its stdout: its task lets go of both ends, and the session's end leaves no core behind.
    async fn finish(&mut self) {
        self.a.open();
        self.core.out = None;
        let a = self.a.clone();
        until("the adapter was dropped", move || a.dropped()).await;
        let end = Instant::now() + PRERUN_END;
        self.pool.stop(end);
        self.pool.stopped(end + PRERUN_END).await;
        assert_eq!(self.pool.cores(), [], "no core is left");
        assert!(
            self.core.released.load(Ordering::SeqCst),
            "the reader let go of the core's stdout"
        );
    }
}

fn alt_for(owner: &Arc<RequestBudget>) -> Alt {
    Alt {
        tool: true,
        owner: owner.clone(),
        binding: Vec::new(),
        restart: None,
    }
}

/// A termination request, one bounded observation: an exit confirmed in it is the answer and nothing is retained.
#[tokio::test(start_paused = true)]
async fn an_exit_confirmed_after_the_request_is_not_retained() {
    let (request, exit, log) = supervised(Waits::Confirms);
    request.notify_one();
    assert_eq!(exit.await, Ok(true));
    assert_eq!((count(&log, "kill"), count(&log, "retain")), (1, 0));
}

/// An exit not confirmed within the one bound (`CLEANUP_WAIT`) is retained for its kind, and the retention is in
/// place before the answer is sent: whoever has the answer sees the next start refused.
#[tokio::test(start_paused = true)]
async fn an_exit_not_confirmed_in_the_bound_is_retained_before_the_answer() {
    let (request, exit, log) = supervised(Waits::Never);
    request.notify_one();
    assert_eq!(exit.await, Ok(false));
    assert_eq!(
        (count(&log, "kill"), count(&log, "retain")),
        (1, 1),
        "one request, and the child already retained when the answer arrived"
    );
}

/// A retained child's exit is the answer once it shows, so the place is not given up for good.
#[tokio::test(start_paused = true)]
async fn a_retained_exit_confirmed_later_is_answered_then() {
    let (request, mut exit, log) = supervised(Waits::Stays);
    request.notify_one();
    let early = tokio::time::timeout(Duration::from_secs(60), &mut exit).await;
    assert!(early.is_err(), "no answer while unconfirmed: {early:?}");
    assert_eq!((count(&log, "kill"), count(&log, "retain")), (1, 1));
    log.lock().unwrap().push("exits");
    assert_eq!(exit.await, Ok(true));
}

/// A failed observation alone kills nothing; a later request kills once and retains a child still unconfirmed.
#[tokio::test(start_paused = true)]
async fn a_failed_observation_is_retained_only_after_the_request_could_not_confirm() {
    let (request, exit, log) = supervised(Waits::Fails);
    assert_eq!(exit.await, Ok(false));
    assert_eq!((count(&log, "kill"), count(&log, "retain")), (0, 0));
    request.notify_one();
    for _ in 0..100 {
        if count(&log, "retain") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!((count(&log, "kill"), count(&log, "retain")), (1, 1));
}

// ---------------------------------------------------------------- what replaces a prepared result, and the direction cap

/// The wire length of a result frame of run 0 with no padding.
fn base(call_id: u64) -> usize {
    result_frame(0, call_id, &json!({"pad": ""})).len()
}

/// An outcome whose result frame has exactly `wire` bytes on the wire.
fn padded(call_id: u64, wire: usize) -> Value {
    json!({"pad": "x".repeat(wire - base(call_id))})
}

/// Wire lengths that add up to `room`, none over the frame cap.
fn chunks(room: u64) -> Vec<usize> {
    let most = MAX_FRAME as u64 + 4;
    let n = room.div_ceil(most);
    (0..n)
        .map(|i| (room / n + u64::from(i < room % n)) as usize)
        .collect()
}

/// An active run with `calls` open calls and a willing adapter, whose results so far bring its direction to `used`
/// bytes; the next call to answer.
async fn spent(used: u64, calls: u64) -> (Wired, u64) {
    let mut w = active().await;
    for id in 0..calls {
        w.say(call(0, id)).await;
    }
    w.a.open();
    let sizes = chunks(used - w.a.len() as u64);
    for (id, size) in (0..).zip(&sizes) {
        w.reply(id, padded(id, *size), None);
    }
    taken(&w.a, used as usize).await;
    w.run.heard();
    (w, sizes.len() as u64)
}

/// The prepared result is replaced once, whichever poll first sees the trip, however the handoff is split, and
/// the byte accounting follows the frame that is actually written: what is left takes exactly the rest and no more.
#[tokio::test(start_paused = true)]
async fn a_trip_swaps_the_prepared_result_once_at_any_poll_and_keeps_the_accounting() {
    for (trip, when) in [
        (crate::guard::Trip::MetadataChanged, "before_first_poll"),
        (crate::guard::Trip::MetadataChanged, "while_pending"),
        (crate::guard::Trip::Limit, "before_first_poll"),
        (crate::guard::Trip::Limit, "while_pending"),
    ] {
        let mut w = active().await;
        for id in 0..5 {
            w.say(call(0, id)).await;
        }
        let run_len = w.a.len();
        let set = |owner: &RequestBudget| match trip {
            crate::guard::Trip::MetadataChanged => owner.list_changed.store(true, Ordering::SeqCst),
            crate::guard::Trip::Limit => owner
                .bytes
                .store(crate::guard::REQUEST_RECEIVE_CAP + 1, Ordering::SeqCst),
            crate::guard::Trip::Unavailable => {
                unreachable!("a binding's loss, not the owner's")
            }
        };
        if when == "before_first_poll" {
            set(&w.run.owner);
        }
        // The writer's poll count before the result exists: the baseline the parked poll is measured against.
        let polls = w.a.polls();
        w.reply(0, padded(0, 512 * 1024), Some(alt_for(&w.run.owner)));
        if when == "while_pending" {
            // The first poll finds nothing to take and parks (observed); the trip is accepted while it is parked.
            let a = w.a.clone();
            until("the writer parked at the result", move || a.polls() > polls).await;
            set(&w.run.owner);
        }
        // Built once the trip is set: the limit frame names what the owner then shows (receive bytes or sends).
        let expected = result_frame(0, 0, &alt_for(&w.run.owner).outcome(trip));
        // Three bytes, then a pause, then the rest: the frame does not change size between polls.
        w.a.script(&[3]);
        taken(&w.a, run_len + 3).await;
        w.a.open();
        taken(&w.a, run_len + expected.len()).await;
        assert_eq!(&w.a.bytes()[run_len..], &expected[..], "{trip:?} {when}");

        // Had the replaced frame been counted, half a MiB of these would not fit.
        let room = MAX_TOTAL - RESERVE - w.a.len() as u64;
        let sizes = chunks(room);
        for (id, size) in (1..).zip(&sizes) {
            w.reply(id, padded(id, *size), None);
        }
        taken(&w.a, (MAX_TOTAL - RESERVE) as usize).await;
        assert!(!w.run.heard().contains(&"ended"), "{trip:?} {when}");
        let next = 1 + sizes.len() as u64;
        w.reply(next, padded(next, base(next)), None);
        let (code, limit, _) = w.run.ended().await;
        assert_eq!(
            (code, limit.map(|l| l.0)),
            (Code::ResourceLimitExceeded, Some("bridge_bytes")),
            "{trip:?} {when}: the direction was full"
        );
        w.finish().await;
    }
}

/// B3B-F3 on the relay. A lost binding replaces only a still unwritten discovery result; a delivered tool result
/// is written as it is.
#[tokio::test(start_paused = true)]
async fn a_lost_binding_replaces_only_an_unwritten_discovery_result_in_the_relay() {
    for (tool, replaced) in [(false, true), (true, false)] {
        let mut w = active().await;
        w.say(call(0, 0)).await;
        let run_len = w.a.len();
        // The call listed on a connection that closed before its result's first byte.
        let lost = SynthState::new();
        lost.close(SynthClose::Exited);
        let alt = Alt {
            tool,
            binding: vec![crate::guard::BindingEntry::Live(Arc::downgrade(&lost))],
            ..alt_for(&w.run.owner)
        };
        let expected = if replaced {
            result_frame(0, 0, &alt.outcome(crate::guard::Trip::Unavailable))
        } else {
            result_frame(0, 0, &received())
        };
        w.reply(0, received(), Some(alt));
        w.a.open();
        taken(&w.a, run_len + expected.len()).await;
        assert_eq!(&w.a.bytes()[run_len..], &expected[..], "tool={tool}");
        w.finish().await;
    }
}

/// RR1-F1 on the relay. The binding is the real downstream's, lost by its actual close with nothing set by the test.
/// Cold: the scope begins before any connection exists (its first metadata fetch starts it lazily, and it began
/// under the generation before that start); warm: the connection is up before the scope begins. A discovery result
/// still unwritten when the binding closes is replaced by the transport-loss frame in both; a delivered tool result
/// is written as it is in both.
#[tokio::test(start_paused = true)]
async fn a_close_after_a_cold_or_warm_acquisition_replaces_only_an_unwritten_discovery_result_in_the_relay()
 {
    for cold in [true, false] {
        for (tool, replaced) in [(false, true), (true, false)] {
            let tag = format!("cold={cold} tool={tool}");
            let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 1)]));
            let ds = Arc::new(ds);
            if !cold {
                warm(&ds).await;
            }
            let scope = ds.begin(Instant::now() + Duration::from_secs(60));
            assert_eq!(ds.guard().generation(), u64::from(!cold), "{tag}");
            scope
                .list_tools(&Target::Server("synth".into()), None)
                .await
                .expect("the metadata acquisition");
            assert_eq!(ds.guard().generation(), 1, "{tag}: one connection");
            // The acquisition's binding: the one connection it listed on.
            let binding = scope.binding();
            assert_eq!(binding.len(), 1, "{tag}");
            assert!(
                scope.owner().trip_for(&binding).is_none(),
                "{tag}: the binding is still open"
            );
            let mut w = real_wired(&ds, &scope).await;
            w.say(call(0, 0)).await;
            let run_len = w.a.len();
            let alt = Alt {
                tool,
                binding: binding.clone(),
                ..alt_for(scope.owner())
            };
            let expected = if replaced {
                result_frame(0, 0, &alt.outcome(crate::guard::Trip::Unavailable))
            } else {
                result_frame(0, 0, &received())
            };
            // The writer parks at the queued result (nothing taken yet): only then does the binding close.
            let polls = w.a.polls();
            w.reply(0, received(), Some(alt));
            let a = w.a.clone();
            until("the writer parked at the result", move || a.polls() > polls).await;
            ds.shutdown().await;
            assert_eq!(ds.closed(), Some(SynthClose::Shutdown), "{tag}");
            assert_eq!(
                scope.owner().trip_for(&binding),
                Some(crate::guard::Trip::Unavailable),
                "{tag}: the close itself is the binding's loss"
            );
            w.a.open();
            taken(&w.a, run_len + expected.len()).await;
            assert_eq!(&w.a.bytes()[run_len..], &expected[..], "{tag}");
            w.finish().await;
            drop(scope);
            probe.settled().await;
        }
    }
}

/// The run ended for its core's direction alone: the limit is named, one cancel follows what was written, and the core
/// goes on with another run.
async fn only_its_run_ended(mut w: Wired, written: usize) {
    let (code, limit, _) = w.run.ended().await;
    assert_eq!(code, Code::ResourceLimitExceeded);
    let (kind, observed) = limit.expect("the limit is named");
    assert_eq!(kind, "bridge_bytes");
    assert!(observed > 0);
    assert!(
        w.run.owner.abandoned(),
        "the run's authority ended with that frame, before its task looked"
    );
    let cancel = cancel_frame(0, "user");
    taken(&w.a, written + cancel.len()).await;
    assert!(
        w.a.bytes().ends_with(&cancel),
        "the cancel is the last frame"
    );
    assert!(
        w.a.len() as u64 <= MAX_TOTAL,
        "the direction never passes its cap"
    );
    let mut next = w.another();
    taken(&w.a, written + cancel.len() + run_frame(1).len()).await;
    assert!(
        w.a.bytes().ends_with(&run_frame(1)),
        "one cancel, no recursion"
    );
    assert_eq!(next.heard(), ["sent"], "the core takes the next run");
    assert_eq!(w.cores.starts(), 1);
    assert!(!w.pool.verdicts().contains(&"violation"));
    w.finish().await;
}

/// A replacement that would not fit the direction's total is never written, and neither is a byte of the result it
/// replaced. The run alone ends (relay 3, reading 8), with one cancel.
#[tokio::test(start_paused = true)]
async fn a_trip_frame_that_would_exceed_the_total_ends_its_run_and_is_not_written() {
    let original = result_frame(0, 3, &json!({})).len() as u64;
    let used = MAX_TOTAL - RESERVE - original;
    let (w, next) = spent(used, 4).await;
    assert_eq!(next, 3);
    w.run.owner.list_changed.store(true, Ordering::SeqCst);
    w.reply(next, json!({}), Some(alt_for(&w.run.owner)));
    only_its_run_ended(w, used as usize).await;
}

/// Results may fill the direction to the byte, less what is kept for the cancel: the longest one still fits it.
#[tokio::test(start_paused = true)]
async fn a_cancel_that_exactly_fits_the_total_is_handed_off() {
    let used = MAX_TOTAL - RESERVE;
    let (mut w, _) = spent(used, 4).await;
    assert!(w.run.heard().is_empty(), "nothing was refused");
    w.run.stop(&w.pool, Stop::Shutdown);
    let cancel = cancel_frame(0, "shutdown");
    taken(&w.a, used as usize + cancel.len()).await;
    assert!(
        w.a.bytes().ends_with(&cancel),
        "the cancel is the last frame"
    );
    let longest = ["user", "deadline", "shutdown", "violation"]
        .map(|reason| cancel_frame(u64::MAX, reason).len() as u64);
    assert!(longest.iter().all(|len| *len <= RESERVE), "{longest:?}");
    w.finish().await;
}

/// A result the cap refuses is never written, to the byte; the run ends with its one cancel, which still fits.
#[tokio::test(start_paused = true)]
async fn a_result_over_the_total_is_refused_and_ends_its_run_with_one_cancel() {
    let last = base(3) as u64;
    let used = MAX_TOTAL - RESERVE - last + 1;
    let (w, next) = spent(used, 4).await;
    assert_eq!(next, 3);
    w.reply(next, padded(next, last as usize), None);
    only_its_run_ended(w, used as usize).await;
}

/// A body exactly at the frame cap is handed off; one byte over is refused and ends its run.
#[tokio::test(start_paused = true)]
async fn a_frame_over_the_frame_cap_is_refused_and_one_at_the_cap_is_not() {
    let mut w = active().await;
    for id in 0..2 {
        w.say(call(0, id)).await;
    }
    let run_len = w.a.len();
    w.a.open();
    let at_cap = MAX_FRAME + 4;
    w.reply(0, padded(0, at_cap), None);
    taken(&w.a, run_len + at_cap).await;
    assert!(!w.run.heard().contains(&"ended"));
    w.reply(1, padded(1, at_cap + 1), None);
    only_its_run_ended(w, run_len + at_cap).await;
}

/// server-scale S7: the largest arguments the Gateway admits make a `run` frame inside its cap, whole on the wire;
/// one byte more is refused before a run exists.
#[tokio::test(start_paused = true)]
async fn a_run_frame_over_its_cap_is_refused_and_one_at_the_cap_is_not() {
    let args = |extra: usize| -> JsonObject {
        let mut args = json!({"code": "g", "input": "", "timeout_seconds": 3600});
        let bare = serde_json::to_vec(&args).unwrap().len();
        args["input"] = json!("x".repeat(crate::budget::INPUT_CAP - bare + extra));
        serde_json::from_value(args).unwrap()
    };
    assert!(!crate::budget::input_fits(Some(&args(1))));
    assert!(crate::budget::input_fits(Some(&args(0))));
    let parsed = tools::run_code_args(&args(0)).expect("valid arguments");
    let expected = frame(
        &json!({"type": "run", "run": 0, "code": "g", "timeout_seconds": 3600,
        "input": parsed.input}),
    );
    assert!(expected.len() - 4 <= MAX_RUN_FRAME);
    let mut d = driven_with(parsed, Waits::Confirms).await;
    d.core.ready().await;
    d.a.open();
    taken(&d.a, expected.len()).await;
    assert!(d.a.bytes() == expected, "the whole run frame, once");
}

// ---------------------------------------------------------------- stops, violations and results at the writer

/// Before the first run byte a stop discards the frame for good: no poll after it, no cancel, no byte.
#[tokio::test(start_paused = true)]
async fn a_stop_at_zero_handoff_discards_the_run_frame() {
    let mut w = wired().await;
    let polls = w.a.polls();
    w.run.stop(&w.pool, Stop::User);
    assert_eq!(w.run.ended().await.0, Code::Cancelled);
    w.a.open();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        (w.a.len(), w.a.polls()),
        (0, polls),
        "no byte and no later poll"
    );
    assert_eq!(w.pool.cores(), [(0, false)], "nothing is left pending");
    let mut next = w.another();
    taken(&w.a, run_frame(0).len()).await;
    assert_eq!(next.heard(), ["sent"], "its place is free");
    assert_eq!(w.cores.starts(), 1);
    w.finish().await;
}

/// After a prefix a stop never splices a cancel into the frame: the started frame is written whole (S7), is flushed
/// once, and the one cancel follows it.
#[tokio::test(start_paused = true)]
async fn a_stop_after_a_prefix_completes_the_frame_before_its_one_cancel() {
    let mut w = wired().await;
    w.a.script(&[1]);
    taken(&w.a, 1).await;
    w.run.stop(&w.pool, Stop::User);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), run_frame(0)[..1], "nothing behind the prefix");
    // The rest of the frame, and only then the cancel.
    w.a.hold_flush(true);
    w.a.open();
    taken(&w.a, run_frame(0).len()).await;
    assert_eq!(w.a.bytes(), run_frame(0), "the frame's own remainder");
    w.a.hold_flush(false);
    let both = [run_frame(0), cancel_frame(0, "user")].concat();
    taken(&w.a, both.len()).await;
    w.run.stop(&w.pool, Stop::User);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), both, "run, then exactly one cancel");
    assert_eq!(w.a.flushed(), 2, "one flush for each frame");
    w.finish().await;
}

/// After a full handoff the pending flush completes first, and only then the one cancel is polled.
#[tokio::test(start_paused = true)]
async fn a_stop_after_the_full_frame_waits_for_the_flush_then_cancels() {
    let mut w = wired().await;
    w.a.hold_flush(true);
    w.a.open();
    let a = w.a.clone();
    until("the pending flush", move || a.flush_polls() >= 1).await;
    let (polls, before) = (w.a.polls(), w.a.flush_polls());
    w.run.stop(&w.pool, Stop::User);
    let a = w.a.clone();
    until("the stop reached the writer", move || {
        a.flush_polls() > before
    })
    .await;
    assert_eq!(
        (w.a.polls(), w.a.bytes()),
        (polls, run_frame(0)),
        "no cancel poll or byte while the flush is pending"
    );
    assert_eq!(
        w.pool.cores(),
        [(1, true)],
        "the writer waits inside its flush and is not settled"
    );
    w.a.hold_flush(false);
    let both = [run_frame(0), cancel_frame(0, "user")].concat();
    taken(&w.a, both.len()).await;
    assert_eq!(w.a.bytes(), both, "run, then exactly one cancel");
    w.finish().await;
}

/// An active run whose first result has one byte handed off; the length of what was taken.
async fn partial_result() -> (Wired, usize) {
    let mut w = active().await;
    w.say(call(0, 0)).await;
    w.a.script(&[1]);
    w.answer(0);
    let prefix = run_frame(0).len() + 1;
    taken(&w.a, prefix).await;
    (w, prefix)
}

/// A violation finishes the immutable first result that was already started, then its one stop.
#[tokio::test(start_paused = true)]
async fn a_violation_finishes_a_started_result_before_its_stop() {
    let (mut w, _) = partial_result().await;
    assert_eq!(w.verdict(json!({"type": "ready"})).await, "violation");
    w.a.open();
    let all = [
        run_frame(0),
        result_frame(0, 0, &received()),
        stop_frame("violation"),
    ]
    .concat();
    taken(&w.a, all.len()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), all, "run, the whole first result, the stop");
    w.finish().await;
}

/// A drain that fails while a violation finishes the started result leaves no stop: nothing follows the broken frame,
/// and the adapter is dropped.
#[tokio::test(start_paused = true)]
async fn a_failed_drain_after_a_violation_sends_no_stop() {
    let (mut w, prefix) = partial_result().await;
    assert_eq!(w.verdict(json!({"type": "ready"})).await, "violation");
    w.a.fail();
    let a = w.a.clone();
    until("the adapter was dropped", move || a.dropped()).await;
    assert_eq!(w.a.len(), prefix, "no byte after the failed write");
    assert_eq!(w.run.ended().await.0, Code::VerificationFailed);
    w.finish().await;
}

/// An unpublished first result is discarded by a violation, and so is one its run answers before it has heard of the
/// violation: the stop follows the full run and nothing follows the stop (relay 3, reading 5).
#[tokio::test(start_paused = true)]
async fn a_violation_discards_an_unstarted_result() {
    let mut w = wired().await;
    w.a.script(&[usize::MAX]);
    w.a.hold_flush(true);
    let a = w.a.clone();
    until("the run flush", move || a.flush_polls() >= 1).await;
    w.say(started(0)).await;
    for id in 0..2 {
        w.say(call(0, id)).await;
    }
    w.answer(0);
    assert_eq!(w.verdict(json!({"type": "ready"})).await, "violation");
    w.a.open();
    w.a.hold_flush(false);
    let all = [run_frame(0), stop_frame("violation")].concat();
    taken(&w.a, all.len()).await;
    w.answer(1);
    w.run.stop(&w.pool, Stop::User);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), all, "no result was ever handed off");
    w.finish().await;
}

/// Nothing follows the session end's `stop` (relay 3, reading 5), though the run has not heard of the end yet: neither a
/// result its consumer still answers, nor work for a call that crossed the stop.
#[tokio::test(start_paused = true)]
async fn nothing_follows_the_session_ends_stop() {
    let mut w = active().await;
    w.say(call(0, 0)).await;
    w.a.open();
    w.pool.stop(Instant::now() + PRERUN_CORE_WAIT);
    let all = [run_frame(0), stop_frame("shutdown")].concat();
    taken(&w.a, all.len()).await;
    assert!(w.run.ctl.live(), "the run was not stopped itself");
    w.run.heard();
    w.answer(0);
    w.say(call(0, 1)).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), all, "nothing behind the stop");
    assert!(w.run.heard().is_empty(), "nothing to answer");
    w.finish().await;
}

/// A terminal result completes a result already started (S7: a frame is written whole), and no other result and no
/// cancel of its run follows.
#[tokio::test(start_paused = true)]
async fn a_terminal_result_completes_the_started_result_and_withholds_any_cancel() {
    let (mut w, _) = partial_result().await;
    w.say(call(0, 1)).await;
    w.answer(1);
    w.say(terminal(0)).await;
    w.run.stop(&w.pool, Stop::User);
    w.a.open();
    let all = [run_frame(0), result_frame(0, 0, &received())].concat();
    taken(&w.a, all.len()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), all, "no later byte");
    w.finish().await;
}

// ---------------------------------------------------------------- what the link decides at ingress, the consumer held

/// A frame behind the hello, before ready, is a pre-run fault decided at ingress: the core is ended, the waiting run
/// gets the failed start and no byte of a run is ever offered.
#[tokio::test(start_paused = true)]
async fn an_early_started_is_a_pre_run_fault_decided_before_the_consumer_acts() {
    let mut w = booted().await;
    w.a.open();
    w.core.send(hello()).await;
    let a = w.a.clone();
    until("the open frame was flushed", move || a.flushed() == 1).await;
    w.core.send(started(0)).await;
    assert_eq!(w.run.ended().await.0, Code::VerificationFailed);
    assert_eq!(w.pool.verdicts(), ["accept", "fault"]);
    assert_eq!(took(&w.a), ["open"], "no byte of a run");
    assert_eq!(
        (w.core.kills(), w.cores.starts()),
        (1, 1),
        "ended, not retried"
    );
    w.finish().await;
}

/// A call before the first started, with the run fully handed off, is a violation latched at ingress: one stop
/// follows the run, and its consumer gets no call.
#[tokio::test(start_paused = true)]
async fn a_call_before_started_is_a_violation_decided_at_ingress() {
    let mut w = whole().await;
    assert_eq!(w.verdict(call(0, 0)).await, "violation");
    assert!(
        w.run.owner.abandoned(),
        "the run lost its authority with it"
    );
    w.a.open();
    let all = [run_frame(0), stop_frame("violation")].concat();
    taken(&w.a, all.len()).await;
    assert_eq!(w.a.bytes(), all);
    assert_eq!(w.run.heard(), ["sent", "violated"], "no call to answer");
    w.finish().await;
}

/// The same early started over a partial run is a violation, not a pre-run fault: the frame is completed (S7) and only
/// the stop follows it.
#[tokio::test(start_paused = true)]
async fn an_early_started_over_a_partial_run_is_a_violation_not_a_fault() {
    let mut w = wired().await;
    w.a.script(&[1]);
    taken(&w.a, 1).await;
    assert_eq!(w.verdict(started(0)).await, "violation");
    assert_eq!(w.a.bytes(), run_frame(0)[..1], "only the prefix so far");
    w.a.open();
    let all = [run_frame(0), stop_frame("violation")].concat();
    taken(&w.a, all.len()).await;
    assert_eq!(w.a.bytes(), all);
    assert_eq!(w.run.heard(), ["sent", "violated"], "never started");
    assert_eq!(w.run.ended().await.0, Code::VerificationFailed);
    w.finish().await;
}

/// A call out of its order while the first result is partly handed off is a violation latched at ingress: a repeated
/// ID, a skipped one, and a ninth while the place of the first is still taken. The run loses its authority then, and the
/// started result is finished before the one stop.
#[tokio::test(start_paused = true)]
async fn a_call_out_of_order_is_a_violation_at_ingress_while_the_first_result_is_partial() {
    for (open, bad) in [(1, 0), (1, 2), (8, 8)] {
        let label = format!("{open} open, then call {bad}");
        let mut w = active().await;
        for id in 0..open {
            w.say(call(0, id)).await;
        }
        w.a.script(&[1]);
        w.answer(0);
        taken(&w.a, run_frame(0).len() + 1).await;
        assert!(!w.run.owner.abandoned(), "{label}");
        assert_eq!(w.verdict(call(0, bad)).await, "violation", "{label}");
        assert!(w.run.owner.abandoned(), "{label}: retired at ingress");
        w.a.open();
        let all = [
            run_frame(0),
            result_frame(0, 0, &received()),
            stop_frame("violation"),
        ]
        .concat();
        taken(&w.a, all.len()).await;
        assert_eq!(
            w.a.bytes(),
            all,
            "{label}: the whole first result, the stop"
        );
        w.finish().await;
    }
}

/// An actual stop after the violation, before the last result byte, adds nothing to the drain: the started frame and
/// the one stop, no cancel.
#[tokio::test(start_paused = true)]
async fn an_actual_stop_after_a_violation_adds_nothing_to_the_drain() {
    let (mut w, prefix) = partial_result().await;
    assert_eq!(w.verdict(call(0, 7)).await, "violation");
    w.run.stop(&w.pool, Stop::User);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.len(), prefix);
    w.a.open();
    let all = [
        run_frame(0),
        result_frame(0, 0, &received()),
        stop_frame("violation"),
    ]
    .concat();
    taken(&w.a, all.len()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), all);
    w.finish().await;

    // An adapter that stays blocked: the drain ends at its bound, and nothing more is written.
    let (mut w, prefix) = partial_result().await;
    assert_eq!(w.verdict(call(0, 7)).await, "violation");
    let bound = Instant::now() + PRERUN_CORE_WAIT;
    w.run.stop(&w.pool, Stop::User);
    tokio::time::sleep_until(bound - Duration::from_millis(100)).await;
    assert!(!w.a.dropped(), "still drained");
    tokio::time::sleep_until(bound + Duration::from_millis(100)).await;
    assert!(w.a.dropped(), "bounded");
    assert_eq!(w.a.len(), prefix);
    w.finish().await;
}

/// A terminal result is decided at ingress, whatever the held consumer does next: the run loses its authority, its
/// place is free, the started result is completed and nothing else of the run is written; the next run is.
#[tokio::test(start_paused = true)]
async fn a_terminal_result_is_decided_at_ingress_before_the_consumer_acts() {
    let (mut w, _) = partial_result().await;
    w.say(call(0, 1)).await;
    w.say(terminal(0)).await;
    assert!(w.run.owner.abandoned(), "retired at ingress");
    assert_eq!(w.pool.cores(), [(0, true)], "its place is free");
    w.answer(1);
    w.a.open();
    let a = w.a.clone();
    until("the writer settled", move || a.flushed() == 2).await;
    let mut next = w.another();
    let all = [run_frame(0), result_frame(0, 0, &received()), run_frame(1)].concat();
    taken(&w.a, all.len()).await;
    assert_eq!(
        w.a.bytes(),
        all,
        "no later byte and no cancel of the first run"
    );
    assert_eq!(next.heard(), ["sent"]);
    w.finish().await;
}

/// The guard's acceptance of the Host's cancel for the run's request, before any handler has passed it on.
fn host_accepts(owner: &RequestBudget) {
    let _gate = owner.order.lock().unwrap();
    owner.stop(EndCause::User);
}

/// The Host's accepted cancellation or end is read at the first poll: no byte of a run goes out after it, even
/// though no stop has reached the run yet.
#[tokio::test(start_paused = true)]
async fn a_host_acceptance_before_the_first_poll_discards_the_run_frame() {
    let mut w = booted().await;
    host_accepts(&w.run.owner);
    w.core.ready().await;
    // The writer itself took the frame and refused it, before any stop or cleanup supplied another reason.
    assert_eq!(w.run.ended().await.0, Code::Cancelled);
    assert!(
        w.run.ctl.stop.borrow().is_none(),
        "no stop has been supplied"
    );
    w.a.open();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!((w.a.len(), w.a.polls()), (0, 0), "no poll and no byte");
    w.finish().await;
}

/// The same acceptance during a partial run: the frame is completed (S7), and no result follows it, though the
/// consumer has not heard of the stop.
#[tokio::test(start_paused = true)]
async fn a_host_acceptance_during_a_partial_run_completes_it_and_withholds_every_result() {
    let mut w = wired().await;
    w.a.script(&[1]);
    taken(&w.a, 1).await;
    host_accepts(&w.run.owner);
    w.a.open();
    taken(&w.a, run_frame(0).len()).await;
    w.say(started(0)).await;
    w.say(call(0, 0)).await;
    w.answer(0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), run_frame(0), "the run frame alone");
    w.finish().await;
}

/// The run's stop, taken in the Host's own order, reaches the writer before any watcher has passed it on: a stop before
/// the first byte discards the frame for good, and one behind a prefix withholds everything after that frame.
#[tokio::test(start_paused = true)]
async fn a_stop_in_the_hosts_order_reaches_the_writer_before_any_watcher() {
    let mut w = wired().await;
    let polls = w.a.polls();
    w.run.ctl.stop(Stop::Shutdown);
    w.a.open();
    assert_eq!(w.run.ended().await.0, Code::Cancelled);
    assert_eq!(
        (w.a.len(), w.a.polls()),
        (0, polls),
        "no byte and no later poll"
    );
    w.finish().await;

    let (mut w, _) = partial_result().await;
    w.say(call(0, 1)).await;
    w.run.ctl.stop(Stop::User);
    w.answer(1);
    w.a.open();
    let all = [run_frame(0), result_frame(0, 0, &received())].concat();
    taken(&w.a, all.len()).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w.a.bytes(), all, "the started frame alone");
    w.finish().await;
}

/// A run frame that stays blocked behind a prefix is given up at the bound from its first byte to `started` (S6): the
/// core is broken, its input is closed and the remainder is never written, though the adapter becomes willing.
#[tokio::test(start_paused = true)]
async fn the_start_bound_withholds_a_blocked_run_remainder() {
    let mut d = driven(Waits::Confirms).await;
    d.offered().await;
    d.a.script(&[1]);
    taken(&d.a, 1).await;
    let sent = Instant::now();
    tokio::time::sleep_until(sent + START_BOUND - Duration::from_millis(50)).await;
    assert!(!d.a.dropped(), "still inside the bound");
    let result = d.ended().await;
    assert_eq!(code_of(&result).as_deref(), Some("CleanupFailed"));
    assert!(Instant::now() <= sent + START_BOUND + Duration::from_millis(100));
    assert!(d.a.dropped(), "the writer closed");
    d.a.open();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!((d.a.len(), d.core.kills()), (1, 1), "only the prefix");
}

/// With eight calls open the next one is valid from the last byte of the first result, while that result's flush is
/// still pending: the place is free at the byte, not at the flush.
#[tokio::test(start_paused = true)]
async fn the_next_call_is_valid_from_the_last_result_byte_before_its_flush() {
    let mut w = active().await;
    for id in 0..8 {
        w.say(call(0, id)).await;
    }
    w.a.hold_flush(true);
    w.a.open();
    w.answer(0);
    let all = [run_frame(0), result_frame(0, 0, &received())].concat();
    taken(&w.a, all.len()).await;
    assert_eq!(w.a.flushed(), 1, "only the run's flush completed");
    w.say(call(0, 8)).await;
    assert!(!w.run.owner.abandoned());
    let calls = w.run.heard().iter().filter(|e| **e == "call").count();
    assert_eq!(calls, 9, "the ninth is there to be answered");
    w.a.hold_flush(false);
    w.finish().await;
}

/// After the result's flush failed the next call is valid but unanswered: the place freed at the last result byte
/// does not admit work for a core that can no longer be told its outcome.
#[tokio::test(start_paused = true)]
async fn a_call_after_a_failed_result_flush_is_valid_but_not_answered() {
    let mut w = active().await;
    w.say(call(0, 0)).await;
    w.a.hold_flush(true);
    w.a.open();
    w.answer(0);
    let all = [run_frame(0), result_frame(0, 0, &received())].concat();
    taken(&w.a, all.len()).await;
    w.run.heard();
    w.a.fail_flush();
    w.a.hold_flush(false);
    let a = w.a.clone();
    until("the flush failed", move || a.dropped()).await;
    w.say(call(0, 1)).await;
    assert!(w.run.heard().is_empty(), "nothing to answer");
    w.finish().await;
}

/// A call that crossed the cancel is valid but unanswered, not a violation.
#[tokio::test(start_paused = true)]
async fn a_call_that_crossed_the_cancel_is_valid_but_not_answered() {
    let mut w = active().await;
    w.run.heard();
    w.run.stop(&w.pool, Stop::User);
    w.say(call(0, 0)).await;
    assert!(w.run.heard().is_empty(), "nothing to answer");
    w.a.open();
    let all = [run_frame(0), cancel_frame(0, "user")].concat();
    taken(&w.a, all.len()).await;
    assert_eq!(w.a.bytes(), all, "run, then exactly one cancel");
    w.finish().await;
}

/// An oversize header is decided when it is read, before anything of it is taken in: a fault before ready, a violation
/// after.
#[tokio::test(start_paused = true)]
async fn an_oversize_header_is_decided_at_ingress() {
    let over = (MAX_FRAME as u32 + 1).to_be_bytes();
    let mut w = booted().await;
    w.core.raw(&over).await;
    assert_eq!(w.run.ended().await.0, Code::VerificationFailed);
    assert_eq!(w.pool.verdicts(), ["fault"]);
    assert_eq!(w.a.polls(), 0, "nothing was offered");
    w.finish().await;

    let mut w = whole().await;
    w.core.raw(&over).await;
    assert_eq!(w.verdicts(1).await, ["violation"]);
    w.a.open();
    let all = [run_frame(0), stop_frame("violation")].concat();
    taken(&w.a, all.len()).await;
    assert_eq!(w.a.bytes(), all);
    w.finish().await;
}

// ------------------------------------------------ invalid inputs by phase (O-F2, O-F3), the consumer held

/// How far the core had come when the input arrived: it had not said ready, or how much of the run frame the writer
/// had handed off.
#[derive(Clone, Copy, Debug)]
enum Phase {
    Start,
    Zero,
    Partial,
    Full,
}

/// How an input was cut short: a partial header then the end, a whole header with a partial body then the end,
/// a failed read between frames, a failed read inside a body.
#[derive(Clone, Copy, Debug)]
enum Cut {
    Header,
    Body,
    Read,
    ReadInBody,
}

/// A core brought to `phase`, the consumer held.
async fn at(phase: Phase) -> Wired {
    match phase {
        Phase::Start => booted().await,
        Phase::Zero => wired().await,
        Phase::Partial => {
            let w = wired().await;
            w.a.script(&[1]);
            taken(&w.a, 1).await;
            w
        }
        Phase::Full => whole().await,
    }
}

async fn cut(w: &mut Wired, how: Cut) {
    let mut part = 10u32.to_be_bytes().to_vec();
    part.extend_from_slice(b"abc");
    match how {
        Cut::Header => {
            w.core.raw(&[0, 0]).await;
            w.core.out = None;
        }
        Cut::Body => {
            w.core.raw(&part).await;
            w.core.out = None;
        }
        Cut::Read => w.core.trip.fail(),
        Cut::ReadInBody => {
            w.core.raw(&part).await;
            tokio::time::sleep(Duration::from_millis(1)).await;
            w.core.trip.fail();
        }
    }
}

/// An invalid input is decided as it is seen: a fault before ready, a violation after it, each effective before the
/// held consumer acts. After it the frame already started is completed, one stop follows and nothing else does.
async fn invalid_is_decided_at_ingress(phase: Phase, how: Cut) {
    let label = format!("{phase:?} {how:?}");
    let mut w = at(phase).await;
    cut(&mut w, how).await;
    if matches!(phase, Phase::Start) {
        assert_eq!(w.run.ended().await.0, Code::VerificationFailed, "{label}");
        assert_eq!(w.pool.verdicts(), ["fault"], "{label}");
        w.a.open();
        w.finish().await;
        assert_eq!(
            (w.a.len(), w.a.polls()),
            (0, 0),
            "{label}: no byte and no poll"
        );
        return;
    }
    assert_eq!(w.verdicts(1).await, ["violation"], "{label}");
    let sent = !matches!(phase, Phase::Zero);
    assert_eq!(
        w.run.owner.abandoned(),
        sent,
        "{label}: an unsent run is not touched"
    );
    w.a.open();
    let stop = stop_frame("violation");
    let all = if sent {
        [run_frame(0), stop].concat()
    } else {
        stop
    };
    taken(&w.a, all.len()).await;
    assert_eq!(w.a.bytes(), all, "{label}: what was started, then one stop");
    assert_eq!(
        w.pool.verdicts()[w.base..],
        ["violation"],
        "{label}: the stream's end follows the decision and decides nothing"
    );
    if sent {
        assert_eq!(w.run.ended().await.0, Code::VerificationFailed, "{label}");
    } else {
        // Nothing of it was sent, so it waits for another core.
        w.core.out = None;
        w.cores.next().await;
        assert_eq!(w.run.heard(), ["requeued"], "{label}");
    }
    w.finish().await;
}

/// O-F3: a truncated header, a header with a truncated body and a failed read are invalid inputs, not a clean
/// end, before ready and at zero, partial and full handoff alike.
#[tokio::test(start_paused = true)]
async fn an_interrupted_frame_is_an_invalid_input_in_every_phase() {
    for phase in [Phase::Start, Phase::Zero, Phase::Partial, Phase::Full] {
        for how in [Cut::Header, Cut::Body, Cut::Read, Cut::ReadInBody] {
            invalid_is_decided_at_ingress(phase, how).await;
        }
    }
}

/// O-F3 control: the stream ending exactly between two frames is a clean end. It is no violation and is not taken for
/// the process's exit; since no result can come any more, the run is answered and the core is given its drain to exit
/// before it is terminated.
#[tokio::test(start_paused = true)]
async fn a_clean_end_between_frames_is_no_violation_and_no_exit() {
    for phase in [Phase::Partial, Phase::Full] {
        let mut w = at(phase).await;
        let end = Instant::now();
        w.core.out = None;
        assert_eq!(w.run.ended().await.0, Code::CleanupFailed, "{phase:?}");
        assert_eq!(
            w.pool.verdicts().len(),
            w.base,
            "{phase:?}: nothing was decided"
        );
        assert!(w.a.dropped(), "{phase:?}: the input is closed");
        assert!(
            w.a.bytes() == run_frame(0)[..w.a.len()],
            "{phase:?}: nothing followed"
        );
        assert_eq!(
            w.pool.cores().len(),
            1,
            "{phase:?}: the exit was not observed"
        );
        assert_eq!(w.core.kills(), 0, "{phase:?}: not terminated yet");
        tokio::time::sleep_until(end + PRERUN_CORE_WAIT + Duration::from_millis(50)).await;
        assert_eq!(
            w.core.kills(),
            1,
            "{phase:?}: one termination after the drain"
        );
        assert_eq!(w.pool.cores(), [], "{phase:?}");
        w.finish().await;
    }
}

/// O-F2: a terminal result before the run frame is fully handed off is out of order, decided at ingress with the
/// consumer held: no run with that number exists at zero, and none has received its frame at a prefix.
#[tokio::test(start_paused = true)]
async fn a_terminal_result_before_the_run_is_complete_is_invalid_at_ingress() {
    for phase in [Phase::Zero, Phase::Partial] {
        let mut w = at(phase).await;
        assert_eq!(w.verdict(terminal(0)).await, "violation", "{phase:?}");
        assert!(
            !w.run.heard().contains(&"result"),
            "{phase:?}: not a result"
        );
        w.a.open();
        let stop = stop_frame("violation");
        let all = match phase {
            Phase::Zero => stop,
            _ => [run_frame(0), stop].concat(),
        };
        taken(&w.a, all.len()).await;
        assert_eq!(w.a.bytes(), all, "{phase:?}: no byte of an unsent run");
        w.finish().await;
    }
}

/// O-F2: a rejection after the whole run frame was handed off is a valid terminal even though no `started` came:
/// no violation, no cancel, everything not yet handed off withheld.
#[tokio::test(start_paused = true)]
async fn a_terminal_result_after_the_whole_run_is_a_valid_rejection_without_started() {
    let mut w = whole().await;
    w.say(terminal(0)).await;
    assert_eq!(w.run.heard(), ["sent", "result"]);
    w.answer(0);
    w.run.stop(&w.pool, Stop::User);
    w.a.open();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        w.a.bytes(),
        run_frame(0),
        "no cancel and nothing after the run"
    );
    w.finish().await;
}

/// O-F2: an out-of-order call and the terminal result keep their arrival order. A violation first stays the violation
/// when the terminal follows, whose failed result is only the run's account; a terminal first stays the run's result
/// when the later call is the violation.
#[tokio::test(start_paused = true)]
async fn a_terminal_result_and_a_second_call_are_decided_in_arrival_order() {
    let mut w = active().await;
    w.say(call(0, 0)).await;
    assert_eq!(w.verdict(call(0, 0)).await, "violation");
    w.say(terminal(0)).await;
    assert!(w.run.owner.abandoned());
    w.core.out = None;
    let (code, _, execution) = w.run.ended().await;
    assert_eq!(code, Code::VerificationFailed, "the violation stands");
    assert_eq!(execution.expect("the core's account")["run_id"], "r");
    w.finish().await;

    let mut w = active().await;
    w.say(call(0, 0)).await;
    w.say(terminal(0)).await;
    assert_eq!(w.verdict(call(0, 1)).await, "violation");
    w.finish().await;
    assert_eq!(
        w.run.heard(),
        ["sent", "started", "call", "result"],
        "the result stands and nothing follows it"
    );
}

// ------------------------------------------------ the first call under the real guard (O-F1), the consumer held

#[derive(Clone, Copy, Debug)]
enum Arrival {
    Terminal,
    BadCall,
}

/// The decision the arrival takes at ingress.
async fn bring(w: &mut Wired, arrival: Arrival) {
    let (body, verdict) = match arrival {
        Arrival::Terminal => (terminal(0), "accept"),
        Arrival::BadCall => (call(0, 0), "violation"),
    };
    assert_eq!(w.verdict(body).await, verdict, "{arrival:?}");
}

/// An active run whose order, owner and downstream are the real ones, its consumer held.
async fn real_wired(ds: &Arc<Downstream>, scope: &RequestScope<'_>) -> Wired {
    let mut w = booted_over(ds.clone(), scope.owner().clone(), Waits::Confirms).await;
    w.offered().await;
    w.whole().await;
    w.say(started(0)).await;
    w
}

/// Polls the pending downstream operation (what the run loop's consumer would do), bounded, until `cond`.
async fn drive<F: Future + Unpin>(call: &mut F, cond: impl Fn() -> bool) -> Option<F::Output> {
    for _ in 0..300 {
        tokio::select! {
            biased;
            r = &mut *call => return Some(r),
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        if cond() {
            return None;
        }
    }
    panic!("the condition was not reached in the bound");
}

/// O-F1, no reply before the event. The first downstream tool call is genuinely unanswered by the recipient when
/// the terminal result or a call out of order is accepted at ingress, with the run-loop consumer held and the pending
/// call not polled. The real guard shows the retirement at once: the scope is abandoned, the cancellation is
/// owed, a later reply is discarded (late) and no further work of the scope is handed off.
#[tokio::test(start_paused = true)]
async fn an_event_retires_an_unanswered_first_tool_call_in_the_hosts_order() {
    for event in [Arrival::Terminal, Arrival::BadCall] {
        let seen: Arc<Mutex<Option<Value>>> = Arc::default();
        let capture = seen.clone();
        let (ds, probe) = downstream_with(Box::new(move |m| {
            *capture.lock().unwrap() = Some(m.clone());
            vec![]
        }));
        let ds = Arc::new(ds);
        warm(&ds).await;
        let scope = ds.begin(Instant::now() + BACKSTOP);
        let mut w = real_wired(&ds, &scope).await;
        w.say(call(0, 0)).await;
        let receipt = scope.relay();
        let target = echo_target();
        let mut first = Box::pin(scope.call_tool(&target, echo_params()));
        let calls = probe.calls.clone();
        assert!(
            drive(&mut first, move || calls.load(Ordering::SeqCst) == 1)
                .await
                .is_none(),
            "{event:?}: the recipient has the call and does not answer it"
        );
        assert!(!scope.owner().abandoned(), "{event:?}: not retired before");
        assert!(receipt.reply().is_none(), "{event:?}");

        // C-F4: a controlled barrier before commitment. The guard's writer is held at the entry of each delivery, so
        // the cancellation the event owes is built and queued but cannot commit (and leave the in-flight table) until
        // it is released. The counters give the exact ledger around it.
        let counters = ds.counters();
        let (calls_before, cancels_before) = (
            counters.tools_call.load(Ordering::SeqCst),
            counters.cancelled.load(Ordering::SeqCst),
        );
        let entered = ds.guard().hold.writer_entered.load(Ordering::SeqCst);
        ds.guard().hold.writer.send_replace(true);
        bring(&mut w, event).await;
        // The pending call has not been polled since: only the ingress decision acted.
        assert!(scope.owner().abandoned(), "{event:?}: retired at ingress");
        let held = ds.clone();
        until(
            "the writer holds the owed cancellation at the barrier",
            move || held.guard().hold.writer_entered.load(Ordering::SeqCst) > entered,
        )
        .await;
        assert!(
            ds.guard().owed_cancel(scope.owner()).is_some(),
            "{event:?}: owed and uncommitted while the barrier holds"
        );
        assert_eq!(
            (
                probe.cancels.load(Ordering::SeqCst),
                counters.cancelled.load(Ordering::SeqCst)
            ),
            (0, cancels_before),
            "{event:?}: nothing was sent behind the barrier"
        );

        // While it is owed: the later reply is classified late, the receipt and effect state are unchanged and no
        // further work is accepted or sent.
        let id = seen
            .lock()
            .unwrap()
            .clone()
            .expect("the recipient saw the call");
        probe.inject.send(reply_for(&id, 4)).await.unwrap();
        let late = ds.clone();
        until("the later reply was classified", move || late.late() == 1).await;
        assert!(receipt.reply().is_none(), "{event:?}: no receipt");
        assert!(scope.reply().is_none(), "{event:?}");
        assert_eq!(
            receipt.state(),
            crate::result::OUTCOME_UNKNOWN,
            "{event:?}: the later reply replaced nothing"
        );
        let again = scope.call_tool(&target, echo_params()).await;
        assert!(again.is_err(), "{event:?}: no further work is accepted");
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            1,
            "{event:?}: none sent"
        );
        assert!(
            ds.guard().owed_cancel(scope.owner()).is_some(),
            "{event:?}: still owed after all of that"
        );

        // Released: the one cancellation is sent, observed by the independent recipient, and no longer owed.
        ds.guard().hold.writer.send_replace(false);
        let cancels = probe.cancels.clone();
        until("the owed cancellation reached the recipient", move || {
            cancels.load(Ordering::SeqCst) == 1
        })
        .await;
        assert!(
            ds.guard().owed_cancel(scope.owner()).is_none(),
            "{event:?}: committed, no longer owed"
        );
        drop(first);
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            (
                probe.calls.load(Ordering::SeqCst),
                probe.cancels.load(Ordering::SeqCst),
                ds.late(),
                receipt.state(),
            ),
            (1, 1, 1, crate::result::OUTCOME_UNKNOWN),
            "{event:?}: one send, one cancellation, one late reply, effect unknown"
        );
        assert_eq!(
            (
                counters.tools_call.load(Ordering::SeqCst) - calls_before,
                counters.cancelled.load(Ordering::SeqCst) - cancels_before,
            ),
            (0, 1),
            "{event:?}: the ledger gained exactly the one cancellation"
        );
        w.finish().await;
        drop(scope);
        ds.shutdown().await;
        probe.settled().await;
    }
}

/// O-F1, reply before the event. A complete reply the guard accepted earlier stays the receipt when the event
/// retires the scope: the state stays `response_received`, and nothing replaces it later.
#[tokio::test(start_paused = true)]
async fn an_earlier_accepted_reply_survives_the_event() {
    for event in [Arrival::Terminal, Arrival::BadCall] {
        let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 4)]));
        let ds = Arc::new(ds);
        warm(&ds).await;
        let scope = ds.begin(Instant::now() + BACKSTOP);
        let mut w = real_wired(&ds, &scope).await;
        w.say(call(0, 0)).await;
        let receipt = scope.relay();
        let target = echo_target();
        let mut first = Box::pin(scope.call_tool(&target, echo_params()));
        let answered = drive(&mut first, || false).await;
        assert!(
            matches!(answered, Some(Ok(_))),
            "{event:?}: the reply was accepted before the event"
        );
        assert!(receipt.reply().is_some(), "{event:?}");

        bring(&mut w, event).await;
        assert!(scope.owner().abandoned(), "{event:?}");
        assert_eq!(
            receipt.state(),
            RESPONSE_RECEIVED,
            "{event:?}: the earlier receipt is kept"
        );
        assert!(receipt.reply().is_some(), "{event:?}");
        w.finish().await;
        drop(first);
        drop(scope);
        ds.shutdown().await;
        probe.settled().await;
    }
}

/// O-F1, a discovery operation that is genuinely unresolved: its decision is issued and the guard writer's first
/// poll is held, so nothing was sent. The event retires it in the same order: when the writer is released it
/// refuses, and no discovery send is ever counted.
#[tokio::test(start_paused = true)]
async fn an_event_retires_an_unsent_first_discovery_operation() {
    for event in [Arrival::Terminal, Arrival::BadCall] {
        let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 4)]));
        let ds = Arc::new(ds);
        warm(&ds).await;
        let lists = ds.counters().tools_list.load(Ordering::Relaxed);
        ds.guard().hold.writer.send_replace(true);
        let scope = ds.begin(Instant::now() + BACKSTOP);
        let mut w = real_wired(&ds, &scope).await;
        w.say(call(0, 0)).await;
        let target = Target::Server("synth".into());
        let mut first = Box::pin(scope.list_tools(&target, None));
        let owner = scope.owner().clone();
        assert!(
            drive(&mut first, move || owner.pending_op().is_some())
                .await
                .is_none(),
            "{event:?}: the decision is issued and the writer is held"
        );
        assert_eq!(scope.owner().requests(), 0, "{event:?}: nothing was sent");

        bring(&mut w, event).await;
        assert!(scope.owner().abandoned(), "{event:?}");
        assert!(
            scope.owner().pending_op().is_none(),
            "{event:?}: the unused decision was retired by the event"
        );
        ds.guard().hold.writer.send_replace(false);
        let result = first.await;
        assert!(result.is_err(), "{event:?}: the retired operation fails");
        assert_eq!(
            ds.counters().tools_list.load(Ordering::Relaxed),
            lists,
            "{event:?}: no discovery was sent after the event"
        );
        assert_eq!(scope.owner().requests(), 0, "{event:?}");
        w.finish().await;
        drop(scope);
        ds.shutdown().await;
        probe.settled().await;
    }
}

// ------------------------------------------------ the Host's own acceptance, observed on the real guard (O-F4)

/// A real Host guard in front of a real downstream: the run's scope is bound to the Host's active request, and the
/// Host's cancel or session end is accepted by the actual guard, not supplied as a flag.
struct HostSide {
    handle: HostHandle,
    host_in: DuplexStream,
    _rmcp: (ReadHalf<SimplexStream>, WriteHalf<SimplexStream>),
    _host_out: DuplexStream,
}

async fn host_side(ds: &Downstream, exact: bool) -> HostSide {
    let (mut host_in, guard_in) = duplex(1 << 20);
    let (guard_out, host_out) = duplex(1 << 20);
    let answer: Answer = Arc::new(|_, _| b"{}\n".to_vec());
    let guard = HostGuard::for_policy(guard_in, guard_out, answer, exact);
    assert!(ds.attach(&guard.handle), "the downstream is bound once");
    let mut line = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "synth__echo", "arguments": {"message": "synthetic"}}}))
    .unwrap();
    line.push(b'\n');
    host_in.write_all(&line).await.unwrap();
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    HostSide {
        handle: guard.handle,
        host_in,
        _rmcp: (guard.rmcp_input, guard.rmcp_output),
        _host_out: host_out,
    }
}

#[derive(Clone, Copy, Debug)]
enum Accept {
    Cancel,
    End,
}

/// The Host's stop reaches the actual guard; returns once the guard itself shows the request no longer live.
async fn accept(host: &mut HostSide, owner: &Arc<RequestBudget>, how: Accept) {
    match how {
        Accept::Cancel => {
            let mut line = serde_json::to_vec(&json!({"jsonrpc": "2.0",
                "method": "notifications/cancelled", "params": {"requestId": 1}}))
            .unwrap();
            line.push(b'\n');
            host.host_in.write_all(&line).await.unwrap();
        }
        Accept::End => host.handle.end(SessionEnd::Eof),
    }
    let owner = owner.clone();
    until("the guard accepted the Host's stop", move || {
        !owner.host_live()
    })
    .await;
}

/// A run over a real Host's guard and a real downstream: its liveness is the guard's own, and no stop or cleanup is
/// supplied by the test before the observation.
#[tokio::test(start_paused = true)]
async fn the_guards_acceptance_withholds_the_run_frame_before_its_first_poll() {
    for exact in [false, true] {
        for how in [Accept::Cancel, Accept::End] {
            let (ds, probe) = downstream_with(Box::new(|_| vec![]));
            let ds = Arc::new(ds);
            let mut host = host_side(&ds, exact).await;
            let scope = ds.begin(Instant::now() + BACKSTOP);
            assert!(scope.owner().host_live(), "bound to the active request");
            let mut w = booted_over(ds.clone(), scope.owner().clone(), Waits::Confirms).await;
            accept(&mut host, scope.owner(), how).await;
            w.core.ready().await;
            w.a.open();
            // The writer itself refuses the frame over an adapter that would take everything.
            assert_eq!(w.run.ended().await.0, Code::Cancelled, "{exact} {how:?}");
            assert!(
                w.run.ctl.stop.borrow().is_none(),
                "{exact} {how:?}: no stop"
            );
            assert_eq!(
                (w.a.len(), w.a.polls()),
                (0, 0),
                "{exact} {how:?}: no poll and no byte"
            );
            w.finish().await;
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }
}

/// O-F4, inside the run frame. The writer is parked in its adapter after a positive prefix; the guard accepts the
/// Host's stop. The frame is completed once the adapter takes it (S7), and from then on nothing of the run is written:
/// a result its consumer still answers is refused by the writer itself.
#[tokio::test(start_paused = true)]
async fn the_guards_acceptance_inside_the_run_frame_completes_it_and_withholds_every_result() {
    for exact in [false, true] {
        for how in [Accept::Cancel, Accept::End] {
            let (ds, probe) = downstream_with(Box::new(|_| vec![]));
            let ds = Arc::new(ds);
            let mut host = host_side(&ds, exact).await;
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = booted_over(ds.clone(), scope.owner().clone(), Waits::Confirms).await;
            w.offered().await;
            w.a.script(&[1]);
            taken(&w.a, 1).await;
            accept(&mut host, scope.owner(), how).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(
                w.a.bytes(),
                run_frame(0)[..1],
                "{exact} {how:?}: the prefix"
            );
            assert_eq!(w.pool.cores(), [(1, true)], "{exact} {how:?}: parked");
            w.a.open();
            taken(&w.a, run_frame(0).len()).await;
            let a = w.a.clone();
            until("the frame was flushed", move || a.flushed() >= 1).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(w.pool.cores(), [(1, false)], "{exact} {how:?}: settled");
            w.say(started(0)).await;
            w.say(call(0, 0)).await;
            w.answer(0);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(w.a.bytes(), run_frame(0), "{exact} {how:?}: no result");
            assert!(w.run.ctl.stop.borrow().is_none(), "{exact} {how:?}");
            w.finish().await;
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }
}

/// O-F4, inside an ordinary result and inside a violation's drain. The guard accepts the Host's stop after a
/// positive prefix of the first result: that frame is completed (S7), the next prepared result is withheld in both, and
/// only the violation's own stop may follow.
#[tokio::test(start_paused = true)]
async fn the_guards_acceptance_ends_an_ordinary_and_a_violation_result_drain() {
    for violation in [false, true] {
        for how in [Accept::Cancel, Accept::End] {
            let label = format!("{violation} {how:?}");
            let (ds, probe) = downstream_with(Box::new(|_| vec![]));
            let ds = Arc::new(ds);
            let mut host = host_side(&ds, true).await;
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = real_wired(&ds, &scope).await;
            for id in 0..2 {
                w.say(call(0, id)).await;
            }
            w.a.script(&[1]);
            w.answer(0);
            taken(&w.a, run_frame(0).len() + 1).await;
            w.answer(1);
            if violation {
                assert_eq!(w.verdict(call(0, 0)).await, "violation", "{label}");
            }
            accept(&mut host, scope.owner(), how).await;
            w.a.open();
            let mut all = [run_frame(0), result_frame(0, 0, &received())].concat();
            if violation {
                all.extend(stop_frame("violation"));
            }
            taken(&w.a, all.len()).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(w.a.bytes(), all, "{label}: no second result and no cancel");
            assert!(w.run.ctl.stop.borrow().is_none(), "{label}");
            w.finish().await;
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }
}

/// O-F4, after the last controllable handoff. Every byte of the run frame is handed off and its flush is pending;
/// the guard accepts the Host's stop. Nothing is withheld, the flush is still awaited, and the core settles only when
/// the adapter's flush completes.
#[tokio::test(start_paused = true)]
async fn the_guards_acceptance_after_the_last_byte_leaves_the_flush_to_complete() {
    for how in [Accept::Cancel, Accept::End] {
        let (ds, probe) = downstream_with(Box::new(|_| vec![]));
        let ds = Arc::new(ds);
        let mut host = host_side(&ds, true).await;
        let scope = ds.begin(Instant::now() + BACKSTOP);
        let mut w = booted_over(ds.clone(), scope.owner().clone(), Waits::Confirms).await;
        w.offered().await;
        w.a.script(&[usize::MAX]);
        w.a.hold_flush(true);
        let a = w.a.clone();
        until("the run flush is pending", move || a.flush_polls() >= 1).await;
        accept(&mut host, scope.owner(), how).await;
        assert_eq!(
            w.pool.cores(),
            [(1, true)],
            "{how:?}: still inside the flush"
        );
        assert_eq!(
            w.a.bytes(),
            run_frame(0),
            "{how:?}: every byte was handed off"
        );
        assert!(!w.a.dropped(), "{how:?}");
        w.a.hold_flush(false);
        let pool = w.pool.clone();
        until("the writer settled", move || pool.cores() == [(1, false)]).await;
        assert_eq!(
            w.a.bytes(),
            run_frame(0),
            "{how:?}: nothing else was written"
        );
        w.finish().await;
        drop(scope);
        ds.shutdown().await;
        probe.settled().await;
    }
}

// ------------------------------------------------ the writer's settlement (P-F3, P-F4; S4 d)

/// A flush that never completes leaves the writer unsettled until its run's bound, where the core is broken: no other
/// run is written to it meanwhile, and a later success settles nothing.
#[tokio::test(start_paused = true)]
async fn a_flush_that_never_completes_is_unsettled_until_its_runs_bound() {
    let mut d = driven(Waits::Confirms).await;
    d.offered().await;
    d.a.script(&[usize::MAX]);
    d.a.hold_flush(true);
    let a = d.a.clone();
    until("the run flush", move || a.flush_polls() >= 1).await;
    let sent = Instant::now();
    d.a.open();
    let second = d.again();
    let mut other = d.cores.next().await;
    tokio::time::sleep_until(sent + START_BOUND - Duration::from_millis(50)).await;
    assert_eq!(
        d.pool.cores()[0],
        (1, true),
        "inside the flush before the bound"
    );
    assert!(!d.a.dropped(), "the adapter is held until the bound");
    assert_eq!(took(&d.a), ["run"], "no other run was written behind it");
    let result = d.ended().await;
    assert_eq!(code_of(&result).as_deref(), Some("CleanupFailed"));
    assert_eq!((d.a.dropped(), d.core.kills()), (true, 1));
    d.a.hold_flush(false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(took(&d.a), ["run"], "a late success settles nothing");
    other.a.open();
    other.ready().await;
    taken(&other.a, run_frame(0).len()).await;
    second.abort();
}

/// A flush that fails is no settlement: the adapter is dropped, the core takes no other run and ends within its drain,
/// and its run fails.
#[tokio::test(start_paused = true)]
async fn a_flush_error_is_never_a_settlement() {
    let mut w = wired().await;
    w.a.fail_flush();
    w.a.open();
    let a = w.a.clone();
    until("the adapter was dropped", move || a.dropped()).await;
    assert_eq!(w.pool.cores(), [(1, true)], "unsettled for good");
    let mut next = w.another();
    let mut other = w.cores.next().await;
    assert_eq!(w.run.ended().await.0, Code::CleanupFailed);
    other.ready().await;
    other.a.open();
    taken(&other.a, run_frame(0).len()).await;
    assert_eq!(next.heard(), ["sent"], "never given to the failed one");
    assert_eq!(took(&w.a), ["run"]);
    w.finish().await;
}

/// A core leaves the pool only once its adapter is gone: no observer sees its place free with the adapter alive.
#[tokio::test(start_paused = true)]
async fn an_ended_core_is_gone_only_after_its_adapter_is_dropped() {
    let mut w = whole().await;
    w.core.out = None;
    let (pool, a) = (w.pool.clone(), w.a.clone());
    until(
        "the core left the pool or let go of its adapter",
        move || a.dropped() || pool.cores().is_empty(),
    )
    .await;
    assert!(w.a.dropped(), "the adapter was dropped first");
    w.finish().await;
}

/// A link task that unwinds in its adapter leaves nothing behind: the adapter goes with it, the process is asked to end,
/// its run ends with no result and its place is free for another core.
#[tokio::test(start_paused = true)]
async fn a_writer_that_unwinds_is_lost_and_not_settled() {
    let mut w = wired().await;
    // Behind the first byte, which alone is handed off under the order gate.
    w.a.script(&[1]);
    w.a.panic_after(1);
    let a = w.a.clone();
    until("the adapter was dropped", move || a.dropped()).await;
    let lost = timeout(Duration::from_secs(1), async {
        while w.run.events.recv().await.is_some() {}
    });
    assert!(lost.await.is_ok(), "nothing holds the run any more");
    assert_eq!(w.pool.cores(), [], "its place is free");
    let core = w.core.log.clone();
    until("the core was asked to end", move || {
        count(&core, "kill") == 1
    })
    .await;
    w.another();
    w.cores.next().await;
    assert_eq!(w.cores.starts(), 2);
    w.finish().await;
}

/// The same for a start that unwinds before a core exists: the waiting run gets the failed start.
#[tokio::test(start_paused = true)]
async fn a_core_start_that_unwinds_answers_its_run() {
    let result = run(
        env_over(CoreLaunch::PanicsBeforeStart, false),
        "1".into(),
        false,
        json!(1),
        Arc::default(),
    )
    .await;
    assert_eq!(code_of(&result).as_deref(), Some("VerificationFailed"));
}

/// A core broken behind a positive prefix gets no further byte: the frame is not completed, nothing is spliced in, no
/// flush of the part is asked for, and what the adapter accepts later is nothing.
#[tokio::test(start_paused = true)]
async fn an_interrupted_prefix_gets_no_further_byte_once_the_core_is_broken() {
    let mut w = wired().await;
    w.a.script(&[1]);
    taken(&w.a, 1).await;
    let flushes = w.a.flush_polls();
    w.run.stop(&w.pool, Stop::User);
    w.pool.break_core(w.run.key);
    assert_eq!(w.run.ended().await.0, Code::CleanupFailed);
    assert!(w.a.dropped());
    w.a.open();
    w.finish().await;
    assert_eq!(w.a.bytes(), run_frame(0)[..1], "nothing was spliced in");
    assert_eq!(w.a.flush_polls(), flushes);
}

// ------------------------------------------------ admission of the next run (P-F3, P-F4; S4 d)

fn code_of(result: &CallToolResult) -> Option<String> {
    result
        .structured_content
        .as_ref()
        .and_then(|s| s["codemode"]["error"].as_str())
        .map(str::to_owned)
}

fn text_of(result: &CallToolResult) -> String {
    serde_json::to_value(&result.content).unwrap()[0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Where the first run leaves the writer of its core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    Settled,
    /// The first poll of a frame is pending.
    Pending,
    /// A frame is partly taken.
    Partial,
    /// A frame is whole and its flush pending.
    Flushing,
}

/// S4 (d): only a core whose writer has settled takes another run. Any other gets none, whatever time passes; the run
/// waits for another core instead.
#[tokio::test(start_paused = true)]
async fn only_a_settled_writer_admits_another_run_to_its_core() {
    for left in [Left::Settled, Left::Pending, Left::Partial, Left::Flushing] {
        let mut w = wired().await;
        match left {
            Left::Settled => w.whole().await,
            Left::Pending => {}
            Left::Partial => {
                w.a.script(&[1]);
                taken(&w.a, 1).await;
            }
            Left::Flushing => {
                w.a.script(&[usize::MAX]);
                w.a.hold_flush(true);
                let a = w.a.clone();
                until("the flush is pending", move || a.flush_polls() >= 1).await;
            }
        }
        let mut next = w.another();
        if left == Left::Settled {
            w.a.open();
            taken(&w.a, run_frame(0).len() + run_frame(1).len()).await;
            assert_eq!((next.heard(), w.cores.starts()), (vec!["sent"], 1));
        } else {
            let mut other = w.cores.next().await;
            tokio::time::sleep(PREPARATION / 2).await;
            assert_eq!(w.pool.cores()[0], (1, true), "{left:?}: unsettled");
            assert!(next.heard().is_empty(), "{left:?}: still waiting");
            other.ready().await;
            other.a.open();
            taken(&other.a, run_frame(0).len()).await;
            assert_eq!(next.heard(), ["sent"], "{left:?}: the other core has it");
            assert!(w.a.len() <= run_frame(0).len(), "{left:?}");
        }
        w.finish().await;
    }
}

/// An unsettled writer is waited for as an event, not a count of scheduling turns: the run is admitted when the writer
/// settles, whenever that is.
#[tokio::test(start_paused = true)]
async fn a_running_earlier_writer_is_awaited_until_it_ends() {
    let mut w = wired().await;
    w.a.hold_flush(true);
    w.a.open();
    let a = w.a.clone();
    until("the flush is pending", move || a.flush_polls() >= 1).await;
    let mut next = w.another();
    // Another core starts for it and is not ready.
    let _other = w.cores.next().await;
    tokio::time::sleep(PREPARATION / 2).await;
    assert!(next.heard().is_empty(), "still waiting for the writer");
    w.a.hold_flush(false);
    let both = [run_frame(0), run_frame(1)].concat();
    taken(&w.a, both.len()).await;
    assert_eq!(w.a.bytes(), both, "admitted by the event");
    assert_eq!(next.heard(), ["sent"]);
    w.finish().await;
}

/// The wait for a settled writer is bounded by the run's own 60 s and by its stop; neither hands the run to a core whose
/// writer is unsettled.
#[tokio::test(start_paused = true)]
async fn the_wait_for_a_running_writer_is_bounded_by_the_deadline_and_the_stop() {
    for stop in [false, true] {
        // Every core says ready, but the flush of its `open` never completes.
        let (launch, mut cores) = cores_with(Waits::Confirms, |a| {
            a.hold_flush(true);
            a.open();
        });
        let at = Instant::now();
        let ctl = Arc::new(RunCtl::default());
        let task = tokio::spawn(run(
            env_over(launch, false),
            "1".into(),
            false,
            json!(1),
            ctl.clone(),
        ));
        let mut ready = Vec::new();
        for _ in 0..WORKERS_PER_SESSION {
            let mut core = cores.next().await;
            core.send(hello()).await;
            let a = core.a.clone();
            until("the open frame was taken", move || a.len() > 0).await;
            core.send(json!({"type": "ready"})).await;
            ready.push(core);
        }
        // Each core after the first starts only when the one before it gave its places up.
        let mut stopped = at;
        if stop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            stopped = Instant::now();
            ctl.stop(Stop::User);
        }
        let result = task.await.expect("the run ends");
        let waited = Instant::now().saturating_duration_since(at);
        if stop {
            assert_eq!(code_of(&result).as_deref(), Some("Cancelled"));
            let after = Instant::now().saturating_duration_since(stopped);
            assert!(after < Duration::from_secs(1), "{after:?}");
        } else {
            assert_eq!(code_of(&result).as_deref(), Some("Busy"));
            assert_eq!(text_of(&result), crate::pool::BUSY_WORKERS);
            assert!(waited >= WORKER_WAIT, "{waited:?}");
            assert!(
                waited < WORKER_WAIT + Duration::from_millis(100),
                "{waited:?}"
            );
        }
        for core in &ready {
            assert_eq!(took(&core.a), ["open"], "no run was handed to it");
        }
    }
}

/// One run through `run` itself over the scripted cores of its pool: the production loop, link and observer.
struct Driven {
    task: Option<tokio::task::JoinHandle<CallToolResult>>,
    ctl: Arc<RunCtl>,
    pool: Arc<Pool>,
    ds: Arc<Downstream>,
    registration: Registration,
    cores: Cores,
    core: CoreEnd,
    a: Adapter,
    /// Its acceptance.
    start: Instant,
}

async fn driven(waits: Waits) -> Driven {
    driven_with("g".into(), waits).await
}

async fn driven_with(args: RunArgs, waits: Waits) -> Driven {
    let (launch, cores) = cores(waits);
    driven_over(env_over(launch, false), cores, args, false).await
}

/// The first core has started and has said nothing yet.
async fn driven_over(env: Env, mut cores: Cores, args: RunArgs, modern: bool) -> Driven {
    let ctl = Arc::new(RunCtl::default());
    let (pool, ds) = (env.core.clone(), env.downstream.clone());
    let registration = env.registration.clone();
    let start = Instant::now();
    let task = tokio::spawn(run(env, args, modern, json!(1), ctl.clone()));
    let core = cores.next().await;
    let watching = core.log.clone();
    until("the observer is watching the child", move || {
        count(&watching, "wait") >= 1
    })
    .await;
    Driven {
        task: Some(task),
        ctl,
        pool,
        ds,
        registration,
        a: core.a.clone(),
        cores,
        core,
        start,
    }
}

impl Driven {
    fn owner(&self) -> Arc<RequestBudget> {
        self.ctl.owner.get().expect("the run's owner").clone()
    }

    /// The core is ready and the run frame is offered to an adapter that takes nothing.
    async fn offered(&mut self) {
        self.core.ready().await;
        let a = self.a.clone();
        until("the run frame was offered", move || a.polls() >= 1).await;
    }

    /// The whole run frame was taken and flushed, and the core said started; the instant it did.
    async fn active(&mut self) -> Instant {
        self.offered().await;
        self.a.script(&[usize::MAX]);
        let a = self.a.clone();
        until("the run frame was flushed", move || a.flushed() >= 1).await;
        assert_eq!(took(&self.a), ["run"]);
        let at = Instant::now();
        self.core.send(started(0)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        at
    }

    /// Another run of the same session.
    fn again(&self) -> tokio::task::JoinHandle<CallToolResult> {
        let env = Env {
            registration: self.registration.clone(),
            principal: principal_g(),
            downstream: self.ds.clone(),
            core: self.pool.clone(),
        };
        tokio::spawn(run(env, "g".into(), false, json!(2), Arc::default()))
    }

    fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }

    /// The run's result, whenever it comes.
    async fn ended(&mut self) -> CallToolResult {
        let task = self.task.take().expect("the run's task");
        timeout(BACKSTOP, task)
            .await
            .expect("the run ends")
            .expect("the run does not panic")
    }

    /// The run's task is lost.
    async fn lose(&mut self) {
        let task = self.task.take().expect("the run's task");
        task.abort();
        assert!(task.await.expect_err("the task is gone").is_cancelled());
    }

    /// The session's end as [Gateway::end_run_by] makes it, for an end accepted at `event`.
    fn session_ends(&self, event: Instant) {
        self.pool.stop(event + PRERUN_CORE_WAIT);
        self.ctl.stop(Stop::Shutdown);
    }
}

fn principal_g() -> Principal {
    Principal { mode: Mode::G }
}

/// The registration of one settings version: the v1 compatibility list, or an exact v2 selection whose profile is
/// the principal's. The Host revision (`modern`) and the mode are separate axes of their own.
fn registration(_v2: bool) -> Registration {
    // Interim (p4-server-registry task 1): both policy formats are the one registration now.
    Registration::default()
}

fn env_over(launch: CoreLaunch, v2: bool) -> Env {
    Env {
        registration: registration(v2),
        principal: principal_g(),
        downstream: Arc::new(core_downstream(Arc::new(FakeJob(Ok(()))))),
        core: Arc::new(Pool::new(launch)),
    }
}

// ------------------------------------------------ pre-run termination and its exit observation (P-F5)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    /// A session end before any frame of the core.
    ShutdownBeforeHello,
    /// A Host cancel before any frame of the core.
    CancelBeforeHello,
    /// No frame by the preparation deadline.
    ExpiryBeforeHello,
    /// A first frame that is not a valid hello.
    BadHello,
    /// A valid hello, then `started` before ready.
    EarlyStarted,
    /// A ready core, the run frame at zero handoff (nothing pending is accepted), then a session end.
    ShutdownAtZero,
    CancelAtZero,
    /// The same, ended by the run's own 60 s.
    ExpiryAtZero,
}

impl Ending {
    fn at_zero(self) -> bool {
        matches!(
            self,
            Self::ShutdownAtZero | Self::CancelAtZero | Self::ExpiryAtZero
        )
    }
}

/// One pre-run ending, timed from its actual event. A run that a stop or its own 60 s ends is answered at once: it only
/// waited, and its core (which belongs to the session) is left alone unless the session ends. A core that fails before
/// ready is terminated at once, and the run gets that answer when its exit answered, or at the observer's bound. No case
/// borrows an active run's backstop. Starts, termination requests and retentions are counted independently.
async fn prerun_case(ending: Ending, modern: bool, v2: bool, waits: Waits) {
    let label = format!("{ending:?} modern={modern} v2={v2} {waits:?}");
    let tick = Duration::from_millis(100);
    let (launch, cores) = cores(waits);
    let mut d = driven_over(env_over(launch, v2), cores, "g".into(), modern).await;
    if ending.at_zero() {
        d.offered().await;
    }
    let mut event = Instant::now();
    match ending {
        Ending::ShutdownBeforeHello | Ending::ShutdownAtZero => d.session_ends(event),
        Ending::CancelBeforeHello | Ending::CancelAtZero => d.ctl.stop(Stop::User),
        Ending::ExpiryBeforeHello => event = d.start + PREPARATION,
        Ending::ExpiryAtZero => event = d.start + WORKER_WAIT,
        Ending::BadHello => d.core.send(started(0)).await,
        Ending::EarlyStarted => {
            d.core.send(hello()).await;
            d.core.send(started(0)).await;
        }
    }
    let result = d.ended().await;
    let took = Instant::now()
        .checked_duration_since(event)
        .unwrap_or_else(|| panic!("{label}: ended before its event"));
    let failed_start = matches!(
        ending,
        Ending::ExpiryBeforeHello | Ending::BadHello | Ending::EarlyStarted
    );
    let lo = match waits {
        Waits::Late if failed_start => LATE,
        Waits::Never if failed_start => PRERUN_CORE_WAIT.min(spawn::CLEANUP_WAIT),
        _ => Duration::ZERO,
    };
    assert!(
        took >= lo && took <= lo + tick,
        "{label}: ended {took:?} after"
    );
    let expected = match ending {
        Ending::ExpiryAtZero => "Busy",
        _ if failed_start => "VerificationFailed",
        _ => "Cancelled",
    };
    assert_eq!(code_of(&result).as_deref(), Some(expected), "{label}");

    // The core: terminated for the session's end and for its own failure, and for nothing else.
    let shutdown = matches!(ending, Ending::ShutdownBeforeHello | Ending::ShutdownAtZero);
    if shutdown {
        d.pool.stopped(event + PRERUN_END).await;
        assert!(d.pool.cores().is_empty(), "{label}: gone inside the bound");
        assert!(
            Instant::now() <= event + PRERUN_CORE_WAIT * 2 + tick,
            "{label}: not the whole of it"
        );
    }
    tokio::time::sleep(spawn::CLEANUP_WAIT + tick).await;
    let ended = shutdown || failed_start;
    assert_eq!(
        (d.cores.starts(), d.core.kills(), d.pool.cores().len()),
        (1, usize::from(ended), usize::from(!ended)),
        "{label}: one creation, at most one request"
    );
    assert_eq!(
        count(&d.core.log, "retain"),
        usize::from(ended && matches!(waits, Waits::Never | Waits::Fails)),
        "{label}: retained unless the exit was confirmed"
    );
    assert_eq!(d.a.len(), 0, "{label}: no byte of the run");
}

/// C-F3: a pre-run ending is bounded from its own event, never by the backstop of an active run, whatever the exit
/// observation does: answered at once, failed, late, or never. Both Host revisions and both registration versions, with
/// the real reason and accounting.
#[tokio::test(start_paused = true)]
async fn a_pre_run_ending_is_bounded_from_its_event_not_by_the_active_backstop() {
    for ending in [
        Ending::ShutdownBeforeHello,
        Ending::CancelBeforeHello,
        Ending::ExpiryBeforeHello,
        Ending::BadHello,
        Ending::EarlyStarted,
        Ending::ShutdownAtZero,
        Ending::CancelAtZero,
        Ending::ExpiryAtZero,
    ] {
        for modern in [false, true] {
            for v2 in [false, true] {
                for waits in [Waits::Confirms, Waits::Fails, Waits::Late, Waits::Never] {
                    prerun_case(ending, modern, v2, waits).await;
                }
            }
        }
    }
}

/// A failed writer does not cost its run a result the core can still write: the core is read on. With none, the
/// unanswered cancel's backstop, which comes before the drain ends, makes the run a cleanup failure; the core takes no
/// other run meanwhile.
#[tokio::test(start_paused = true)]
async fn a_failed_writer_reads_its_core_on_until_the_cancel_backstop() {
    for (modern, answered) in [(false, false), (true, false), (false, true), (true, true)] {
        let label = format!("modern={modern} answered={answered}");
        let (launch, cores) = cores(Waits::Confirms);
        let mut d = driven_over(env_over(launch, false), cores, "g".into(), modern).await;
        d.active().await;
        // The cancel's write fails.
        d.a.fail();
        d.ctl.stop(Stop::User);
        let a = d.a.clone();
        until("the writer failed", move || a.dropped()).await;
        let failed = Instant::now();
        tokio::time::sleep(PRERUN_CORE_WAIT / 2).await;
        assert!(d.running(), "{label}: still active");
        assert_eq!(
            d.core.kills(),
            0,
            "{label}: not terminated before the drain ended"
        );
        assert!(
            d.pool.cores()[0].1,
            "{label}: a failed writer is never settled"
        );
        if answered {
            d.core.send(terminal(0)).await;
        }
        let result = d.ended().await;
        if answered {
            let run = &result.structured_content.as_ref().unwrap()["codemode"]["run"];
            assert_eq!(run["run_id"], "r", "{label}: the core's own result");
        } else {
            assert_eq!(
                code_of(&result).as_deref(),
                Some("CleanupFailed"),
                "{label}"
            );
            // The failure was seen up to one poll of the test after it happened. The unanswered cancel's own backstop
            // (S6) comes before the core's drain does.
            let drained = Instant::now() + Duration::from_millis(1) - failed;
            assert!(drained >= START_BOUND, "{label}: {drained:?}");
        }
        d.pool.stopped(failed + PRERUN_END).await;
        assert_eq!((d.core.kills(), d.pool.cores().len()), (1, 0), "{label}");
    }
}

// ------------------------------------------------ the owed cancel and the one absolute bound (C-F2)

/// C-F2, a control: the cancel is owed after the run's own time has passed and is still handed off positively and
/// flushed, because the later bound has not come. The two deadlines stay distinct.
#[tokio::test(start_paused = true)]
async fn a_cancel_owed_after_the_work_deadline_is_still_handed_off_before_the_bound() {
    let mut d = driven(Waits::Confirms).await;
    let at = d.active().await;
    tokio::time::sleep_until(at + Duration::from_secs(RUN_SECONDS + 1)).await;
    assert!(d.running(), "the run's own time does not end it");
    d.a.open();
    d.ctl.stop(Stop::User);
    let all = [run_frame(0), cancel_frame(0, "user")].concat();
    taken(&d.a, all.len()).await;
    assert_eq!(
        (d.a.bytes(), d.a.flushed()),
        (all, 2),
        "the run, then the one cancel"
    );
    d.core.send(terminal(0)).await;
    d.ended().await;
}

/// C-F2: a cancel whose first poll is pending is given up at the bound of the cancel (S6). An adapter that becomes
/// willing afterwards takes nothing.
#[tokio::test(start_paused = true)]
async fn a_cancel_with_a_pending_first_poll_ends_at_the_bound_and_a_late_adapter_gets_nothing() {
    let mut d = driven(Waits::Confirms).await;
    d.active().await;
    let before = d.a.polls();
    let bound = Instant::now() + START_BOUND;
    d.ctl.stop(Stop::User);
    let a = d.a.clone();
    until("the cancel was offered and is pending", move || {
        a.polls() > before
    })
    .await;
    tokio::time::sleep_until(bound - Duration::from_millis(10)).await;
    let polls = d.a.polls();
    assert!(
        !d.a.dropped() && d.running(),
        "still waiting inside its bound"
    );
    assert_eq!(d.core.kills(), 0);
    tokio::time::sleep_until(bound + Duration::from_millis(10)).await;
    assert!(d.a.dropped(), "the writer ended at the bound");
    assert_eq!(d.core.kills(), 1, "the core is broken");
    d.a.open();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        (d.a.bytes(), d.a.polls()),
        (run_frame(0), polls),
        "released too late: not a byte and not a poll"
    );
    let result = d.ended().await;
    assert_eq!(code_of(&result).as_deref(), Some("CleanupFailed"));
}

/// C-F2: a positive prefix of the cancel then pending is never completed or followed at the bound, no flush of the part
/// is asked for, and a later release of the write changes nothing.
#[tokio::test(start_paused = true)]
async fn a_cancel_prefix_is_not_completed_at_the_bound() {
    let mut d = driven(Waits::Confirms).await;
    d.active().await;
    d.a.script(&[1]);
    let flushes = d.a.flush_polls();
    let bound = Instant::now() + START_BOUND;
    d.ctl.stop(Stop::User);
    taken(&d.a, run_frame(0).len() + 1).await;
    assert_eq!(d.pool.cores(), [(1, true)]);
    tokio::time::sleep_until(bound + Duration::from_millis(10)).await;
    assert!(d.a.dropped());
    let expected = [run_frame(0), cancel_frame(0, "user")[..1].to_vec()].concat();
    d.a.open();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(d.a.bytes(), expected, "nothing followed");
    assert_eq!(d.a.flush_polls(), flushes);
    let result = d.ended().await;
    assert_eq!(code_of(&result).as_deref(), Some("CleanupFailed"));
}

/// C-F2: a cancel handed off in full whose flush is pending is unsettled up to the bound, where the core is broken; a
/// later flush completion changes nothing.
#[tokio::test(start_paused = true)]
async fn a_cancel_pending_in_its_flush_is_unsettled_until_the_bound() {
    let mut d = driven(Waits::Confirms).await;
    d.active().await;
    d.a.script(&[usize::MAX]);
    d.a.hold_flush(true);
    let before = d.a.flush_polls();
    let bound = Instant::now() + START_BOUND;
    d.ctl.stop(Stop::User);
    let a = d.a.clone();
    until("the cancel's flush is pending", move || {
        a.flush_polls() > before
    })
    .await;
    tokio::time::sleep_until(bound - Duration::from_millis(10)).await;
    assert_eq!(d.pool.cores(), [(1, true)], "unsettled");
    tokio::time::sleep_until(bound + Duration::from_millis(10)).await;
    assert!(d.a.dropped());
    assert_eq!(d.pool.cores(), [], "gone, never settled");
    d.a.hold_flush(false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        d.a.bytes(),
        [run_frame(0), cancel_frame(0, "user")].concat(),
        "the whole cancel, nothing else"
    );
    assert_eq!(d.a.flushed(), 1, "a late success settles nothing");
    let result = d.ended().await;
    assert_eq!(code_of(&result).as_deref(), Some("CleanupFailed"));
}

/// C-F2: a cancel decided at the run's bound itself is never submitted, though the adapter would take it at once: no
/// byte and no poll.
#[tokio::test(start_paused = true)]
async fn a_cancel_decided_at_the_bound_is_not_submitted_to_a_willing_adapter() {
    let mut d = driven(Waits::Confirms).await;
    let at = d.active().await;
    d.a.open();
    let polls = d.a.polls();
    tokio::time::sleep_until(at + Duration::from_secs(RUN_SECONDS) + START_BOUND).await;
    d.ctl.stop(Stop::User);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        (d.a.bytes(), d.a.polls()),
        (run_frame(0), polls),
        "no byte and no poll at or after the bound"
    );
    let result = d.ended().await;
    assert_eq!(code_of(&result).as_deref(), Some("CleanupFailed"));
}

/// The bound of a cancel holds without the run's task: a run its direction's cap ended is answered at once, and a core that
/// then leaves its cancel unanswered is still broken at the bound.
#[tokio::test(start_paused = true)]
async fn a_cancel_nobody_waits_for_still_has_its_bound() {
    let mut w = active().await;
    w.say(call(0, 0)).await;
    w.a.open();
    w.reply(0, padded(0, MAX_FRAME + 5), None);
    assert_eq!(w.run.ended().await.0, Code::ResourceLimitExceeded);
    let bound = Instant::now() + START_BOUND;
    assert_eq!(w.pool.cores(), [(1, false)], "the core still holds it");
    tokio::time::sleep_until(bound - Duration::from_millis(50)).await;
    assert_eq!(w.core.kills(), 0);
    tokio::time::sleep_until(bound + Duration::from_millis(50)).await;
    assert_eq!((w.core.kills(), w.pool.cores().len()), (1, 0));
    w.finish().await;
}

// ------------------------------------------------ the observer around a started core (C-F1, C-F3)

/// L-F2: a run whose task is lost before any run byte takes its frame with it: nothing of it is ever written, and its
/// core, which it did not own, goes on. One lost after the first positive handoff has its frame completed and one cancel
/// written; a core that does not answer the cancel is broken at the bound, with one kill, one bounded observation and the
/// retention of a child whose exit stayed unconfirmed. An observer that failed first does not move that up.
#[tokio::test(start_paused = true)]
async fn a_dropped_run_leaves_its_core_to_an_observer_that_secures_it() {
    for phase in 0..3 {
        for waits in [Waits::Confirms, Waits::Never, Waits::Fails] {
            let label = format!("phase={phase} {waits:?}");
            let mut d = driven(waits).await;
            match phase {
                0 => {}
                1 => d.offered().await,
                _ => {
                    d.active().await;
                }
            }
            tokio::time::sleep(PRERUN_END).await;
            assert!(d.running(), "{label}: the run is still going");
            assert_eq!(d.core.kills(), 0, "{label}: no kill before the loss");
            let bound = Instant::now() + START_BOUND;
            d.lose().await;
            d.a.open();
            tokio::time::sleep_until(bound - Duration::from_millis(1)).await;
            assert_eq!(d.core.kills(), 0, "{label}: no early kill");
            if phase < 2 {
                assert_eq!(d.a.len(), 0, "{label}: no byte of the lost run");
                assert_eq!(d.pool.cores().len(), 1, "{label}");
                continue;
            }
            assert_eq!(took(&d.a), ["run", "cancel"], "{label}: its one cancel");
            tokio::time::sleep_until(bound + Duration::from_millis(50)).await;
            assert_eq!(d.core.kills(), 1, "{label}: one kill at the bound");
            assert!(d.a.dropped(), "{label}: the input was closed");
            tokio::time::sleep(spawn::CLEANUP_WAIT * 2).await;
            assert_eq!(d.core.kills(), 1, "{label}: one kill in all");
            assert_eq!(
                count(&d.core.log, "retain"),
                usize::from(waits != Waits::Confirms),
                "{label}: retained unless the exit was confirmed"
            );
        }
    }
}

/// A stop that reached the run before its core start is a `Cancelled` run, counted as such (R11), not a failed
/// verification: nothing is started for it.
#[tokio::test(start_paused = true)]
async fn a_stop_before_the_core_start_is_cancelled_and_counted_so() {
    let (launch, cores) = cores(Waits::Confirms);
    let ctl = Arc::new(RunCtl::default());
    ctl.stop(Stop::User);
    let result = run(env_over(launch, false), "g".into(), false, json!(1), ctl).await;
    assert_eq!(code_of(&result).as_deref(), Some("Cancelled"));
    assert_eq!(cores.starts(), 0);

    assert_eq!(
        result::result_code(&result),
        Some(Code::Cancelled),
        "so counted"
    );

    // Through the handler: the Host's cancel comes while the run waits for its core.
    let mut s = served(Waits::Confirms).await;
    s.start().await;
    s.host.cancel(s.host.next - 1).await;
    let sink = s.sink.clone();
    until("the run was counted", move || {
        sink.snapshot().codes != Default::default()
    })
    .await;
    let codes = s.sink.snapshot().codes;
    assert_eq!((codes.cancelled, codes.verification_failed), (1, 0));
}

/// The guard accepted a Host cancel during the start, before the handler relayed it to `RunCtl::stop`: the start
/// boundary refuses on the guard's own state, and the run is still `Cancelled`.
#[tokio::test(start_paused = true)]
async fn a_guard_accepted_end_during_the_core_start_is_cancelled_and_counted_so() {
    let ctl = Arc::new(RunCtl::default());
    let seen = ctl.clone();
    let (launch, cores) = cores(Waits::Confirms);
    let CoreLaunch::Pipes(open) = launch else {
        unreachable!("the scripted cores are in-memory pipes");
    };
    // Runs under the start boundary's order gate, so the end is accepted without `RunCtl::stop`.
    let launch = CoreLaunch::Pipes(Box::new(move || {
        seen.owner
            .get()
            .expect("the run's owner")
            .stop(EndCause::User);
        open()
    }));
    let env = env_over(launch, false);
    let result = run(env, "g".into(), false, json!(1), ctl.clone()).await;
    assert!(
        ctl.stop.borrow().is_none(),
        "the handler never relayed the cancel"
    );
    assert_eq!(code_of(&result).as_deref(), Some("Cancelled"));
    assert_eq!(
        result::result_code(&result),
        Some(Code::Cancelled),
        "so counted"
    );
    assert_eq!(cores.starts(), 1);
}

/// One poll of a run, as its own task would make it.
async fn step<F: Future<Output = CallToolResult>>(run: &mut Pin<Box<F>>) -> Option<CallToolResult> {
    std::future::poll_fn(|cx| match run.as_mut().poll(cx) {
        Poll::Ready(result) => Poll::Ready(Some(result)),
        Poll::Pending => Poll::Ready(None),
    })
    .await
}

/// A rejection result decided before `started` is returned even when the bound for `started` has already passed: the
/// elapsed bound neither starves the result nor breaks the core, which has answered. The run future is polled by hand, so
/// the result is decided and the bound has passed before its next poll.
#[tokio::test(start_paused = true)]
async fn a_terminal_result_past_the_preparation_time_is_returned_not_starved() {
    let (launch, mut cores) = cores(Waits::Confirms);
    let env = env_over(launch, false);
    let pool = env.core.clone();
    let mut run = Box::pin(run(env, "g".into(), false, json!(1), Arc::default()));
    assert!(step(&mut run).await.is_none(), "the run waits for its core");
    let mut core = cores.next().await;
    core.ready().await;
    core.a.open();
    taken(&core.a, run_frame(0).len()).await;
    assert!(step(&mut run).await.is_none(), "the run has not ended");
    core.send(terminal(0)).await;
    // While the run is not polled, its result is decided and its timer fires.
    tokio::time::sleep(START_BOUND + Duration::from_secs(1)).await;
    let mut ended = None;
    for _ in 0..20 {
        ended = step(&mut run).await;
        if ended.is_some() {
            break;
        }
        tokio::time::advance(Duration::from_millis(1)).await;
    }
    let result = ended.expect("the run ends");
    assert_eq!(
        result
            .structured_content
            .as_ref()
            .map(|s| &s["codemode"]["run"]["run_id"]),
        Some(&json!("r")),
        "the result is the core's own"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!((core.kills(), pool.cores()), (0, vec![(0, false)]));
}

/// C-F1 and C-F3: a session end before hello over a real observer answers the waiting run at once and secures its core
/// within the observer's own bound, never the active backstop: one kill, and the retention of a child whose exit stayed
/// unconfirmed, also behind an observer that had already failed.
#[tokio::test(start_paused = true)]
async fn a_pre_run_shutdown_is_answered_within_the_observers_bound_and_the_child_is_secured() {
    for modern in [false, true] {
        for waits in [Waits::Confirms, Waits::Never, Waits::Fails] {
            let label = format!("modern={modern} {waits:?}");
            let (launch, cores) = cores(waits);
            let mut d = driven_over(env_over(launch, false), cores, "g".into(), modern).await;
            let event = Instant::now();
            d.session_ends(event);
            let result = d.ended().await;
            assert_eq!(code_of(&result).as_deref(), Some("Cancelled"), "{label}");
            assert_eq!(Instant::now(), event, "{label}: answered at once");
            d.pool.stopped(event + PRERUN_END).await;
            let took = Instant::now().saturating_duration_since(event);
            let bound = spawn::CLEANUP_WAIT + Duration::from_millis(100);
            assert!(took <= bound, "{label}: gone after {took:?}");
            tokio::time::sleep(spawn::CLEANUP_WAIT * 2).await;
            assert_eq!(d.core.kills(), 1, "{label}: one kill");
            assert_eq!(
                count(&d.core.log, "retain"),
                usize::from(waits != Waits::Confirms),
                "{label}: retained unless the exit was confirmed"
            );
        }
    }
}

/// C-F1: an active run is not ended early by an observer that failed first (or one that never answers): no kill
/// before the run's own backstop, then one termination request, the retention of the unconfirmed child by the
/// observer, and `CleanupFailed`. Both Host revisions.
#[tokio::test(start_paused = true)]
async fn an_active_run_is_not_ended_early_by_an_observer_that_failed_first() {
    for modern in [false, true] {
        for waits in [Waits::Fails, Waits::Never] {
            let label = format!("modern={modern} {waits:?}");
            let (launch, cores) = cores(waits);
            let mut d = driven_over(env_over(launch, false), cores, "g".into(), modern).await;
            let at = d.active().await;
            let backstop = at + Duration::from_secs(RUN_SECONDS) + START_BOUND;
            tokio::time::sleep_until(backstop - Duration::from_secs(1)).await;
            assert!(d.running(), "{label}: still active before the backstop");
            assert_eq!(d.core.kills(), 0, "{label}: no early kill");
            tokio::time::sleep_until(backstop + Duration::from_millis(50)).await;
            let result = d.ended().await;
            assert_eq!(
                code_of(&result).as_deref(),
                Some("CleanupFailed"),
                "{label}"
            );
            tokio::time::sleep(spawn::CLEANUP_WAIT + Duration::from_millis(200)).await;
            assert_eq!(
                (d.core.kills(), count(&d.core.log, "retain")),
                (1, 1),
                "{label}: one request at the backstop, the child retained"
            );
        }
    }
}

// ------------------------------------------------ the session's end over the real server (L-F1, O-F1)

fn session_sink() -> Arc<crate::server::Sink> {
    crate::server::Sink::new(crate::record::Record::new(
        "session",
        Mode::G,
        crate::start::HintResult::Unverified,
        crate::record::JobResult::Ok,
    ))
}

/// A Gateway over scripted cores that serves a real session: the run starts through the handler's own path and the
/// session end is accepted by the actual guard. The session's end (`end_run_by`, `shut_down`) is the test's to call.
struct Served {
    gateway: Gateway,
    ds: Arc<Downstream>,
    host: HostWire,
    handle: HostHandle,
    sink: Arc<crate::server::Sink>,
    cores: Cores,
}

/// A run the session's handler started, and its core.
struct Live {
    ctl: Arc<RunCtl>,
    core: CoreEnd,
    a: Adapter,
}

async fn served(waits: Waits) -> Served {
    let ds = Arc::new(core_downstream(Arc::new(FakeJob(Ok(())))));
    let (launch, cores) = cores(waits);
    served_over(ds, launch, cores).await
}

async fn served_over(ds: Arc<Downstream>, launch: CoreLaunch, cores: Cores) -> Served {
    let sink = session_sink();
    let gateway = Gateway::with_core(
        registration(false),
        principal_g(),
        ds.clone(),
        sink.clone(),
        launch,
    );
    let (host_in, guard_in) = duplex(1 << 20);
    let (guard_out, host_out) = duplex(1 << 20);
    let answer = crate::server::guard_answer(principal_g(), sink.clone());
    let guard = HostGuard::for_policy(guard_in, guard_out, answer, false);
    let handle = guard.handle.clone();
    tokio::spawn(gateway.clone().serve(guard));
    let mut host = HostWire {
        to: host_in,
        from: tokio::io::BufReader::new(host_out),
        next: 1,
        sent: 0,
        modern: false,
    };
    host.ready().await;
    Served {
        gateway,
        ds,
        host,
        handle,
        sink,
        cores,
    }
}

/// The control and the pool of the run that began last on this test's thread.
fn last_run() -> (Arc<RunCtl>, Arc<Pool>) {
    super::RUNS.with(|r| r.borrow().last().cloned().expect("a run began"))
}

impl Served {
    async fn start(&mut self) -> Live {
        self.host.start_call("run_code", json!({"code": "g"})).await;
        let core = self.cores.next().await;
        let (ctl, _) = last_run();
        Live {
            ctl,
            a: core.a.clone(),
            core,
        }
    }

    /// The session's end, accepted now by the guard; its instant.
    fn end(&self) -> Instant {
        let event = Instant::now();
        self.handle.end(SessionEnd::Eof);
        assert_eq!(
            self.handle.ended_at(),
            Some(event),
            "the instant is published with the reason"
        );
        event
    }
}

impl Live {
    async fn offered(&mut self) {
        self.core.ready().await;
        let a = self.a.clone();
        until("the run frame was offered", move || a.polls() >= 1).await;
    }

    async fn active(&mut self) {
        self.offered().await;
        self.a.open();
        let a = self.a.clone();
        until("the run frame was flushed", move || a.flushed() >= 1).await;
        self.core.send(started(0)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// L-F1: the clock of a session end is the guard's own acceptance, published with the reason under the order, not the
/// later instant at which the shutdown looks. The look is held for a short and for a long time over a ready core that
/// ignores its stop: it is terminated at the bound counted from the accepted end, or at once when that has passed.
#[tokio::test(start_paused = true)]
async fn a_delayed_watcher_does_not_move_the_pre_run_clock() {
    for delay in [Duration::from_millis(300), Duration::from_secs(3)] {
        let label = format!("watcher delayed {delay:?}");
        let mut s = served(Waits::Never).await;
        let mut r = s.start().await;
        r.offered().await;
        let event = s.end();
        tokio::time::sleep(delay).await;
        assert_eq!(r.core.kills(), 0, "{label}: nothing has watched the end");
        let gateway = s.gateway.clone();
        let ending = tokio::spawn(async move { gateway.end_run_by(event).await });
        let expected = event + delay.max(PRERUN_CORE_WAIT);
        tokio::time::sleep_until(expected - Duration::from_millis(1)).await;
        assert_eq!(r.core.kills(), 0, "{label}: not before its bound");
        tokio::time::sleep_until(expected + Duration::from_millis(100)).await;
        assert_eq!(r.core.kills(), 1, "{label}: counted from the accepted end");
        let deadline = ending.await.expect("the wait ends");
        assert_eq!(
            deadline,
            event + PRERUN_END,
            "{label}: the one absolute end"
        );
        assert_eq!(
            (s.cores.starts(), r.core.kills()),
            (1, 1),
            "{label}: one creation, one request"
        );
        assert_eq!(r.a.len(), 0, "{label}: no byte of the run");
    }
}

/// L-F1: an end of the core's stream before any frame is the event at the instant it was seen, not the preparation
/// deadline: a core that closed its stdout after one second and whose exit is never observed ends the run at the
/// core's wait from that instant.
#[tokio::test(start_paused = true)]
async fn an_earlier_end_of_the_stream_is_the_event_not_the_preparation_deadline() {
    let tick = Duration::from_millis(100);
    let mut d = driven(Waits::Never).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let eof = Instant::now();
    d.core.out = None;
    let result = d.ended().await;
    let ended = Instant::now();
    // A core that was never ready is killed at once, with no time for a cleanup: a later start judges what it left.
    assert!(
        ended >= eof + spawn::CLEANUP_WAIT && ended <= eof + spawn::CLEANUP_WAIT + tick,
        "ended {:?} after the end of the stream",
        ended.saturating_duration_since(eof)
    );
    assert!(
        ended < d.start + PREPARATION,
        "the preparation deadline was borrowed"
    );
    assert_eq!(code_of(&result).as_deref(), Some("VerificationFailed"));
    assert_eq!((d.cores.starts(), d.core.kills()), (1, 1));
}

/// O-F1: the cause of the first ending event is taken in the order the real guard accepted it. The Host's cancel and the
/// session end are accepted in both orders over an active run whose watcher is held; the watcher then asks for the other
/// reason. The first accepted cause names the one cancel on the wire; the later acceptance changes nothing.
#[tokio::test(start_paused = true)]
async fn the_first_accepted_cause_names_the_cancel_in_both_orders() {
    for (first, second, cause, want, reason, later) in [
        (
            Accept::Cancel,
            Accept::End,
            EndCause::User,
            Stop::User,
            "user",
            Stop::Shutdown,
        ),
        (
            Accept::End,
            Accept::Cancel,
            EndCause::Session,
            Stop::Shutdown,
            "shutdown",
            Stop::User,
        ),
    ] {
        let label = format!("{first:?} then {second:?}");
        let (launch, cores) = cores(Waits::Confirms);
        let env = env_over(launch, false);
        let mut host = host_side(&env.downstream, false).await;
        let mut d = driven_over(env, cores, "g".into(), false).await;
        d.active().await;
        d.a.open();
        let owner = d.owner();
        assert_eq!(owner.first_cause(), None, "{label}");
        accept(&mut host, &owner, first).await;
        assert_eq!(owner.first_cause(), Some(cause), "{label}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        accept(&mut host, &owner, second).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(
            d.ctl.stop.borrow().is_none(),
            "{label}: the watcher is held"
        );
        assert_eq!(
            owner.first_cause(),
            Some(cause),
            "{label}: a later acceptance changes nothing"
        );
        assert_eq!(took(&d.a), ["run"], "{label}: no cancel yet");
        // The watcher finally acts, with the other reason.
        d.ctl.stop(later);
        assert_eq!(
            *d.ctl.stop.borrow(),
            Some(want),
            "{label}: the first cause wins"
        );
        let all = [run_frame(0), cancel_frame(0, reason)].concat();
        taken(&d.a, all.len()).await;
        d.ctl.stop(later);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            d.a.bytes(),
            all,
            "{label}: one cancel, with the first cause's reason"
        );
        d.core.send(terminal(0)).await;
        d.ended().await;
    }
}

/// O-F1: an earlier pre-run ending (the end of the core's stream, or an invalid first frame) is acted on when the link
/// saw it, even when the Host's stop reaches a run consumer that has not yet looked at it. The run future is polled by
/// hand: not at all between the ending and the stop. The core is terminated from the earlier event, and the stopped run
/// ends at once, with nothing left to wait for.
#[tokio::test(start_paused = true)]
async fn an_earlier_pre_run_ending_stays_the_event_when_a_stop_meets_a_held_consumer() {
    let tick = Duration::from_millis(100);
    for fault in [false, true] {
        let label = if fault {
            "an invalid first frame"
        } else {
            "the end of the stream"
        };
        let (launch, mut cores) = cores(Waits::Never);
        let ctl = Arc::new(RunCtl::default());
        let env = env_over(launch, false);
        let pool = env.core.clone();
        let mut held = Box::pin(run(env, "g".into(), false, json!(1), ctl.clone()));
        assert!(step(&mut held).await.is_none(), "{label}");
        let mut core = cores.next().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        if fault {
            core.send(json!({"type": "nonsense"})).await;
        } else {
            core.out = None;
        }
        // Only the link runs; the consumer is not polled.
        tokio::time::sleep(tick).await;
        assert_eq!(core.kills(), 1, "{label}: terminated when the link saw it");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(pool.cores(), [], "{label}: the core was given up by then");
        ctl.stop(Stop::Shutdown);
        let stopped = Instant::now();
        let mut result = None;
        for _ in 0..400 {
            result = step(&mut held).await;
            if result.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ended = Instant::now();
        let result = result.expect("the run ends");
        assert_eq!(code_of(&result).as_deref(), Some("Cancelled"), "{label}");
        assert!(
            ended <= stopped + tick,
            "{label}: ended {:?} after the stop",
            ended.saturating_duration_since(stopped)
        );
        assert_eq!((cores.starts(), core.kills()), (1, 1), "{label}");
    }
}

/// L-F1: the first ending event's cause is taken once, and the shutdown's one absolute end is five seconds from the
/// event (S6), whatever the run was doing and however late the shutdown looks: no run, however long its script may still
/// take, moves it.
#[tokio::test(start_paused = true)]
async fn the_first_ending_event_sets_the_cause_and_the_shutdown_deadline() {
    for is_active in [false, true] {
        for late in [Duration::ZERO, Duration::from_secs(1), PRERUN_END * 2] {
            let label = format!("active={is_active} late={late:?}");
            let mut s = served(Waits::Never).await;
            let mut r = s.start().await;
            if is_active {
                r.active().await;
            } else {
                r.offered().await;
            }
            let owner = r.ctl.owner.get().expect("the run's owner").clone();
            assert_eq!(owner.first_cause(), None, "{label}");
            let event = s.end();
            tokio::time::sleep(late).await;
            let deadline = s.gateway.end_run_by(event).await;
            assert_eq!(deadline, event + PRERUN_END, "{label}");
            assert!(
                Instant::now() <= deadline.max(event + late) + Duration::from_millis(1),
                "{label}: nothing is waited for past it"
            );
            owner.mark_end(EndCause::User);
            assert_eq!(
                owner.first_cause(),
                Some(EndCause::Session),
                "{label}: the first cause, once"
            );
        }
    }
}

// ------------------------------------------------ the core's reader belongs to its owner (L-F3)

/// L-F3: the core's stdout reader ends when its owner is lost, in every wait it can be in, while the source stays
/// open and silent: partway through a header, through a body, with the queue full, and in the drain after an
/// oversize frame. Only the task is observed to settle (within a bound, the peer held open throughout).
#[tokio::test(start_paused = true)]
async fn a_lost_owner_ends_the_reader_while_the_source_stays_open() {
    for phase in ["empty", "header", "body", "queue", "oversize"] {
        let (mut peer, source) = duplex(64 * 1024);
        let (reads, body) = reader(Box::new(source));
        let task = tokio::spawn(body);
        match phase {
            "empty" => {}
            "header" => peer.write_all(&[0, 0]).await.unwrap(),
            "body" => {
                peer.write_all(&100u32.to_be_bytes()).await.unwrap();
                peer.write_all(&[b'x'; 10]).await.unwrap();
            }
            "queue" => {
                for _ in 0..2 {
                    peer.write_all(&frame(&hello())).await.unwrap();
                }
            }
            _ => {
                peer.write_all(&((MAX_FRAME as u32) + 1).to_be_bytes())
                    .await
                    .unwrap();
                peer.write_all(&[0u8; 100]).await.unwrap();
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "{phase}: parked while owned");
        drop(reads);
        timeout(Duration::from_secs(1), task)
            .await
            .unwrap_or_else(|_| panic!("{phase}: the reader outlived its owner"))
            .expect("the reader does not panic");
        drop(peer);
    }
}

/// L-F3: a reader whose owner is still there ends on the stream's own end and says so; one cut short says that first.
#[tokio::test(start_paused = true)]
async fn a_reader_that_sees_the_end_of_its_stream_records_that() {
    for (bytes, first) in [(&[][..], "end"), (&[0, 0][..], "broken")] {
        let (mut peer, source) = duplex(1024);
        let (mut reads, body) = reader(Box::new(source));
        let task = tokio::spawn(body);
        peer.write_all(bytes).await.unwrap();
        drop(peer);
        assert_eq!(reads.next().await, Some(first));
        if first == "broken" {
            assert_eq!(reads.next().await, Some("end"));
        }
        assert_eq!(reads.next().await, None);
        task.await.expect("the reader ends");
    }
}

/// A source whose reads are held: it delivers its prefix, then stays pending for good.
#[derive(Default)]
struct Held {
    prefix: VecDeque<u8>,
    polls: usize,
    dropped: bool,
}

struct HeldRead(Arc<Mutex<Held>>);

impl AsyncRead for HeldRead {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut held = self.0.lock().unwrap();
        held.polls += 1;
        if held.prefix.is_empty() {
            return Poll::Pending;
        }
        let n = held.prefix.len().min(buf.remaining());
        let bytes: Vec<u8> = held.prefix.drain(..n).collect();
        buf.put_slice(&bytes);
        Poll::Ready(Ok(()))
    }
}

impl Drop for HeldRead {
    fn drop(&mut self) {
        self.0.lock().unwrap().dropped = true;
    }
}

/// O-F4: a lost owner lets go of the source at once, in every wait the read can be in (a header, a body, the drain after
/// an oversize frame): the pending read goes with it, is not polled again, and keeps no later core from starting (S4
/// latches a core's writer, not its reader).
#[tokio::test(start_paused = true)]
async fn a_lost_owner_lets_go_of_its_pending_read_at_once() {
    for phase in ["header", "body", "drain"] {
        let held = Arc::new(Mutex::new(Held::default()));
        {
            let mut h = held.lock().unwrap();
            match phase {
                "header" => h.prefix.extend([0u8, 0]),
                "body" => {
                    h.prefix.extend(100u32.to_be_bytes());
                    h.prefix.extend([b'x'; 10]);
                }
                _ => {
                    h.prefix.extend(((MAX_FRAME as u32) + 1).to_be_bytes());
                    h.prefix.extend([0u8; 100]);
                }
            }
        }
        let (reads, body) = reader(Box::new(HeldRead(held.clone())));
        let task = tokio::spawn(body);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let polls = held.lock().unwrap().polls;
        assert!(polls > 0, "{phase}: reading");
        assert!(!held.lock().unwrap().dropped, "{phase}");
        let lost = Instant::now();
        drop(reads);
        task.await.expect("the reader does not panic");
        assert_eq!(Instant::now(), lost, "{phase}: at once");
        let held = held.lock().unwrap();
        assert!(held.dropped, "{phase}: the source went with it");
        assert!(
            held.polls <= polls + 1,
            "{phase}: no read was started for nobody"
        );
    }
}

/// A source that delivers its prefix in one read and, in that very poll, loses its owner: the loss then falls between
/// two raw reads, with no attempt of the next one outstanding. Once its prefix is gone it stays pending and is never
/// woken.
struct LosesOwner {
    prefix: Vec<u8>,
    owner: Arc<Mutex<Option<Reads>>>,
    polls: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

impl AsyncRead for LosesOwner {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.polls.fetch_add(1, Ordering::SeqCst);
        if this.prefix.is_empty() {
            return Poll::Pending;
        }
        let n = this.prefix.len().min(buf.remaining());
        let bytes: Vec<u8> = this.prefix.drain(..n).collect();
        buf.put_slice(&bytes);
        drop(this.owner.lock().unwrap().take());
        Poll::Ready(Ok(()))
    }
}

impl Drop for LosesOwner {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

/// R2-F1: an owner lost between two raw reads (before the reader's first poll, between the chunks of a header, between
/// the header and the body, or at the hand-off of an oversize header) releases the source at once: the reader ends and
/// attempts no further read of it.
#[tokio::test(start_paused = true)]
async fn a_loss_before_any_attempt_releases_the_source_at_once() {
    for phase in [
        "never polled",
        "between header chunks",
        "between header and body",
        "oversize hand-off",
    ] {
        let owner = Arc::new(Mutex::new(None));
        let polls = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let prefix: Vec<u8> = match phase {
            "never polled" => Vec::new(),
            "between header chunks" => vec![0, 0],
            "between header and body" => 10u32.to_be_bytes().to_vec(),
            _ => ((MAX_FRAME as u32) + 1).to_be_bytes().to_vec(),
        };
        let (reads, body) = reader(Box::new(LosesOwner {
            prefix,
            owner: owner.clone(),
            polls: polls.clone(),
            dropped: dropped.clone(),
        }));
        // The owner may be gone before the reader task is first polled.
        *owner.lock().unwrap() = (phase != "never polled").then_some(reads);
        let lost = Instant::now();
        timeout(Duration::from_secs(1), tokio::spawn(body))
            .await
            .unwrap_or_else(|_| panic!("{phase}: the task outlived its owner"))
            .expect("the reader does not panic");
        assert_eq!(Instant::now(), lost, "{phase}: at once");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            usize::from(phase != "never polled"),
            "{phase}: no read after the loss"
        );
        assert!(
            dropped.load(Ordering::SeqCst),
            "{phase}: the source is released at once"
        );
    }
}

/// R2-F2: at an empty header position a failed read is not a clean end. Before the hello both are a failed start, but
/// only the failed read is a fault. With a first bridge call outstanding behind a held consumer the failed read is the
/// violation that retires the call and hands off one stop after the run; the clean end is no violation and writes
/// nothing. Neither terminates the core before its drain.
#[tokio::test(start_paused = true)]
async fn a_failed_read_at_an_empty_header_is_not_a_clean_end() {
    for failed in [true, false] {
        let label = if failed { "failed read" } else { "clean end" };
        let mut w = booted().await;
        if failed {
            w.core.trip.fail();
        } else {
            w.core.out = None;
        }
        assert_eq!(w.run.ended().await.0, Code::VerificationFailed, "{label}");
        let expected: &[&str] = if failed { &["fault"] } else { &[] };
        assert_eq!(w.pool.verdicts(), expected, "{label} before any frame");
        w.finish().await;

        let mut w = active().await;
        w.say(call(0, 0)).await;
        if failed {
            w.core.trip.fail();
            assert_eq!(w.verdicts(3).await[2], "violation", "{label}");
            assert!(
                w.run.owner.abandoned(),
                "{label}: the outstanding first call lost its authority"
            );
            w.a.open();
            let all = [run_frame(0), stop_frame("violation")].concat();
            taken(&w.a, all.len()).await;
            assert_eq!(
                w.a.bytes(),
                all,
                "{label}: the run, then one stop and nothing else"
            );
            assert_eq!(w.run.ended().await.0, Code::VerificationFailed, "{label}");
        } else {
            w.core.out = None;
            assert_eq!(w.run.ended().await.0, Code::CleanupFailed, "{label}");
            assert_eq!(
                w.pool.verdicts().len(),
                w.base + 2,
                "{label}: only the two frames were decided"
            );
            assert_eq!(w.a.bytes(), run_frame(0), "{label}: nothing follows it");
        }
        assert_eq!(w.core.kills(), 0, "{label}: not terminated early");
        w.finish().await;
    }
}

/// What the run loop's ledger insertions recorded on this test's thread (see [SETTLED]).
fn ledger_seen() -> Vec<(u64, Value, bool)> {
    super::SETTLED.with(|s| s.borrow().clone())
}

/// The one tool call's ledger entry, as the run loop inserted it.
fn the_entry(seen: &[(u64, Value, bool)], state: &str, reply: bool, label: &str) {
    assert_eq!(seen.len(), 1, "{label}: one entry for the one call");
    let (call_id, entry, had_reply) = &seen[0];
    assert_eq!(*call_id, 0, "{label}");
    assert_eq!(entry["route"], "tool", "{label}");
    assert_eq!(entry["server_id"], "synth", "{label}");
    assert_eq!(entry["tool_id"], "echo", "{label}");
    assert_eq!(entry["tool_sends"], 1, "{label}: the one send");
    assert_eq!(entry["metadata_sends"], 0, "{label}");
    assert_eq!(entry["downstream_state"], state, "{label}");
    assert_eq!(*had_reply, reply, "{label}: the receipt's reply");
}

/// An active run over a downstream that permits the synthetic echo, its adapter willing.
async fn driven_on(ds: Arc<Downstream>, waits: Waits, modern: bool) -> Driven {
    let (launch, cores) = cores(waits);
    let env = Env {
        registration: Registration::listed(&[("synth", &["echo"])]),
        principal: principal_g(),
        downstream: ds,
        core: Arc::new(Pool::new(launch)),
    };
    let mut d = driven_over(env, cores, "g".into(), modern).await;
    d.active().await;
    d.a.open();
    d
}

/// The frames the core's stdin holds, once there are `n`.
async fn frames_on(a: &Adapter, n: usize) -> Vec<Value> {
    let seen = a.clone();
    until("the frames were written", move || {
        complete_frames(&seen.bytes()).0.len() == n
    })
    .await;
    complete_frames(&a.bytes()).0
}

#[derive(Clone, Copy, Debug)]
enum Close {
    ReadError,
    CleanEnd,
}

/// RD-F4, the real run loop: a failed read and a clean end at an empty header, in `run` itself over a core
/// the test writes to, the real guarded downstream with the controlled recipient, the actual dispatch, `Open`
/// and its ledger insertion (seen through the cfg(test) capture [SETTLED]), the actual relay bytes the core's stdin took,
/// and the termination observed through the supervised child's kill log. The first call is pending at the recipient, or
/// was answered before the ending.
///
/// Both ends mean that no result of the run can come any more (S6): a pending call is abandoned (one cancellation to the
/// recipient; its entry is the receipt's `outcome_unknown` and a later reply, classified late, replaces nothing and is
/// relayed to nobody), an answered call keeps its own entry. A failed read is the ordered violation: one stop follows
/// the run on the wire and the run fails verification. A clean end writes nothing, and the run is a failed cleanup.
/// Either way the core is given its drain before the one termination.
#[tokio::test(start_paused = true)]
async fn a_real_run_tells_a_read_error_from_a_clean_end_with_a_first_call_pending_or_answered() {
    let tick = Duration::from_millis(200);
    for received in [false, true] {
        for close in [Close::ReadError, Close::CleanEnd] {
            let label = format!("received={received} {close:?}");
            super::SETTLED.with(|s| s.borrow_mut().clear());
            let seen: Arc<Mutex<Option<Value>>> = Arc::default();
            let capture = seen.clone();
            let (ds, probe) = downstream_with(Box::new(move |m| {
                *capture.lock().unwrap() = Some(m.clone());
                if received {
                    vec![reply_for(m, 4)]
                } else {
                    vec![]
                }
            }));
            warm(&ds).await;
            let ds = Arc::new(ds);
            let mut d = driven_on(ds.clone(), Waits::Never, false).await;
            d.core.send(call(0, 0)).await;
            let calls = probe.calls.clone();
            until("the recipient has the call", move || {
                calls.load(Ordering::SeqCst) == 1
            })
            .await;
            let mut wire = vec!["run"];
            if received {
                wire.push("tool_result");
                frames_on(&d.a, 2).await;
                the_entry(&ledger_seen(), RESPONSE_RECEIVED, true, &label);
            } else {
                tokio::time::sleep(tick).await;
                assert!(ledger_seen().is_empty(), "{label}: the call is still open");
            }
            assert_eq!(took(&d.a), wire, "{label}");

            let ended_at = Instant::now();
            let (code, bound) = match close {
                Close::ReadError => {
                    d.core.trip.fail();
                    wire.push("stop");
                    let frames = frames_on(&d.a, wire.len()).await;
                    assert_eq!(
                        frames.last().unwrap()["reason"],
                        "violation",
                        "{label}: the ordered violation's stop"
                    );
                    ("VerificationFailed", PRERUN_CORE_WAIT)
                }
                Close::CleanEnd => {
                    d.core.out = None;
                    ("CleanupFailed", PRERUN_CORE_WAIT)
                }
            };
            let result = d.ended().await;
            assert!(
                Instant::now() <= ended_at + tick,
                "{label}: answered when no result can come"
            );
            assert_eq!(code_of(&result).as_deref(), Some(code), "{label}");
            if received {
                assert_eq!(
                    (probe.cancels.load(Ordering::SeqCst), ds.late()),
                    (0, 0),
                    "{label}: the answered call is not cancelled"
                );
                the_entry(&ledger_seen(), RESPONSE_RECEIVED, true, &label);
            } else {
                let unknown = crate::result::OUTCOME_UNKNOWN;
                let cancels = probe.cancels.clone();
                until(
                    "the abandoned call's cancellation reached the recipient",
                    move || cancels.load(Ordering::SeqCst) == 1,
                )
                .await;
                the_entry(&ledger_seen(), unknown, false, &label);
                let id = seen
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("the recipient saw the call");
                probe.inject.send(reply_for(&id, 4)).await.unwrap();
                let late = ds.clone();
                until("the later reply was classified", move || late.late() == 1).await;
                tokio::time::sleep(tick).await;
                the_entry(&ledger_seen(), unknown, false, &label);
            }
            assert_eq!(took(&d.a), wire, "{label}: nothing more was relayed");
            assert_eq!(
                probe.calls.load(Ordering::SeqCst),
                1,
                "{label}: no further work was sent"
            );
            assert!(d.a.dropped(), "{label}: the core's stdin was closed");

            // The core's drain alone ends it: no kill before it, one request by its end.
            tokio::time::sleep_until(ended_at + PRERUN_CORE_WAIT - Duration::from_millis(1)).await;
            assert_eq!(d.core.kills(), 0, "{label}: no early kill");
            tokio::time::sleep_until(ended_at + bound + tick).await;
            assert_eq!(d.core.kills(), 1, "{label}: one kill by the bound");
            assert_eq!(ledger_seen().len(), 1, "{label}: still the one entry");
            ds.shutdown().await;
            probe.settled().await;
        }
    }
}

/// B3B-F5, the real run loop. The recipient answers in time; the check that prepares the outcome for the core then
/// reads the clock past the work deadline. The check is controlled, not timed: the scripted read pair (in time /
/// past the deadline) is consumed by the very preparation check of [run], the other facts are independent
/// observations: the recipient's call count, the frames the core's stdin took, the per-call ledger insertion
/// (through the cfg(test) capture [SETTLED]) and the guard's own receipt. Both Host revisions, both Host policies
/// and both routes. A tool result prepared past the deadline is a Timeout that keeps its received state; one
/// prepared in time is the recipient's result; neither sends or cancels anything more.
#[tokio::test(start_paused = true)]
async fn a_real_run_prepares_past_the_work_deadline_as_a_timeout_and_keeps_the_calls_ledger() {
    for modern in [false, true] {
        for exact in [false, true] {
            for tool in [true, false] {
                for late in [false, true] {
                    let label = format!("modern={modern} exact={exact} tool={tool} late={late}");
                    super::SETTLED.with(|s| s.borrow_mut().clear());
                    crate::guard::test_clock::clear();
                    let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 4)]));
                    let ds = Arc::new(ds);
                    // No warm-up: the Host guard must attach before any scope begins, and the call prepares and
                    // starts the one connection itself. A search reads the cold catalog (server-scale S6) and so
                    // has a result without any send.
                    let host = host_side(&ds, exact).await;
                    let mut d = driven_on(ds.clone(), Waits::Never, modern).await;
                    // The one scripted read the call's preparation check will make.
                    let now = Instant::now();
                    crate::guard::test_clock::script([if late {
                        now + Duration::from_secs(24 * 3600)
                    } else {
                        now
                    }]);
                    d.core
                        .send(if tool {
                            call(0, 0)
                        } else {
                            json!({"type": "tool_call", "run": 0, "call_id": 0,
                                "server_id": RESERVED_ID, "tool_id": "search_tools",
                                "arguments": {"query": "echo"}})
                        })
                        .await;
                    let frames = frames_on(&d.a, 2).await;
                    assert_eq!(took(&d.a), ["run", "tool_result"], "{label}");
                    assert_eq!(
                        crate::guard::test_clock::left(),
                        0,
                        "{label}: the preparation check consumed the scripted read"
                    );
                    let outcome = &frames[1]["outcome"];
                    assert_eq!(frames[1]["call_id"], 0, "{label}");
                    assert_eq!(
                        outcome.to_string().contains("Timeout"),
                        late,
                        "{label}: {outcome}"
                    );
                    if tool {
                        assert_eq!(outcome["status"], RESPONSE_RECEIVED, "{label}");
                        assert_eq!(outcome.get("error").is_some(), late, "{label}");
                        assert_eq!(outcome.get("result").is_some(), !late, "{label}");
                    }
                    // The per-call ledger entry: one, for this call, the receipt's own state.
                    let seen = ledger_seen();
                    assert_eq!(seen.len(), 1, "{label}: one entry");
                    let (call_id, entry, had_reply) = &seen[0];
                    assert_eq!(*call_id, 0, "{label}");
                    assert_eq!(
                        entry["route"],
                        if tool { "tool" } else { "discovery" },
                        "{label}"
                    );
                    assert_eq!(entry["tool_sends"], u64::from(tool), "{label}");
                    assert_eq!(
                        entry["metadata_sends"], 0,
                        "{label}: a search sends nothing"
                    );
                    if tool {
                        assert_eq!(entry["downstream_state"], RESPONSE_RECEIVED, "{label}");
                        assert!(*had_reply, "{label}: the receipt holds the reply");
                    } else {
                        assert!(entry.get("downstream_state").is_none(), "{label}");
                    }
                    assert_eq!(
                        (
                            probe.calls.load(Ordering::SeqCst),
                            probe.cancels.load(Ordering::SeqCst)
                        ),
                        (usize::from(tool), 0),
                        "{label}: no further send, no cancellation"
                    );
                    d.core.send(terminal(0)).await;
                    d.ended().await;
                    assert_eq!(ledger_seen().len(), 1, "{label}: still the one entry");
                    drop(host);
                    ds.shutdown().await;
                    probe.settled().await;
                }
            }
        }
    }
}

/// RD-F4: a failed read and a clean end at an empty header, over the real guarded downstream, the controlled
/// synthetic recipient and the authoritative receipt, with the first bridge call genuinely pending at the recipient
/// or already answered, the consumer held. Either way no result can come any more, so the scope is retired with the ending
/// itself: a pending call is cancelled at the recipient once, its later reply is late and replaces nothing, an answered
/// call keeps its receipt, and no further work is accepted. Only the failed read is a violation and is told so by one
/// stop; a clean end writes nothing. Neither asks for the core's termination before its drain.
#[tokio::test(start_paused = true)]
async fn a_read_error_and_a_clean_end_differ_on_a_pending_and_a_received_first_call() {
    for received in [false, true] {
        for close in [Close::ReadError, Close::CleanEnd] {
            let label = format!("received={received} {close:?}");
            let seen: Arc<Mutex<Option<Value>>> = Arc::default();
            let capture = seen.clone();
            let (ds, probe) = downstream_with(Box::new(move |m| {
                *capture.lock().unwrap() = Some(m.clone());
                if received {
                    vec![reply_for(m, 4)]
                } else {
                    vec![]
                }
            }));
            let ds = Arc::new(ds);
            warm(&ds).await;
            let counters = ds.counters();
            let (calls_before, cancels_before) = (
                counters.tools_call.load(Ordering::SeqCst),
                counters.cancelled.load(Ordering::SeqCst),
            );
            let scope = ds.begin(Instant::now() + BACKSTOP);
            let mut w = real_wired(&ds, &scope).await;
            w.say(call(0, 0)).await;
            let receipt = scope.relay();
            let target = echo_target();
            let mut first = Box::pin(scope.call_tool(&target, echo_params()));
            if received {
                assert!(
                    matches!(drive(&mut first, || false).await, Some(Ok(_))),
                    "{label}: the reply was accepted before the ending"
                );
                assert!(receipt.reply().is_some(), "{label}");
            } else {
                let calls = probe.calls.clone();
                assert!(
                    drive(&mut first, move || calls.load(Ordering::SeqCst) == 1)
                        .await
                        .is_none(),
                    "{label}: the recipient has the call and does not answer it"
                );
            }
            assert!(!scope.owner().abandoned(), "{label}: not retired before");
            let decided = w.pool.verdicts().len();
            match close {
                Close::ReadError => {
                    w.core.trip.fail();
                    let pool = w.pool.clone();
                    until("the violation", move || pool.verdicts().len() > decided).await;
                    assert_eq!(w.pool.verdicts()[decided..], ["violation"], "{label}");
                }
                Close::CleanEnd => {
                    w.core.out = None;
                    let a = w.a.clone();
                    until("the clean end", move || a.dropped()).await;
                    assert_eq!(w.pool.verdicts().len(), decided, "{label}: nothing decided");
                }
            }
            // The pending call has not been polled since: only the ending itself acted.
            assert!(
                scope.owner().abandoned(),
                "{label}: retired with the ending"
            );
            if received {
                assert_eq!(receipt.state(), RESPONSE_RECEIVED, "{label}");
                assert!(receipt.reply().is_some(), "{label}: the original receipt");
            } else {
                let cancels = probe.cancels.clone();
                until("the owed cancellation reached the recipient", move || {
                    cancels.load(Ordering::SeqCst) == 1
                })
                .await;
                let id = seen
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("the recipient saw the call");
                probe.inject.send(reply_for(&id, 4)).await.unwrap();
                let late = ds.clone();
                until("the later reply was classified", move || late.late() == 1).await;
                assert!(receipt.reply().is_none(), "{label}: no receipt");
                assert_eq!(
                    receipt.state(),
                    crate::result::OUTCOME_UNKNOWN,
                    "{label}: the later reply replaced nothing"
                );
            }
            assert!(
                scope.call_tool(&target, echo_params()).await.is_err(),
                "{label}: no further work is accepted"
            );
            w.a.open();
            let all = match close {
                Close::ReadError => [run_frame(0), stop_frame("violation")].concat(),
                Close::CleanEnd => run_frame(0),
            };
            taken(&w.a, all.len()).await;
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(w.a.bytes(), all, "{label}: nothing else is handed off");
            assert_eq!(
                (
                    probe.calls.load(Ordering::SeqCst),
                    probe.cancels.load(Ordering::SeqCst),
                    counters.tools_call.load(Ordering::SeqCst) - calls_before,
                    counters.cancelled.load(Ordering::SeqCst) - cancels_before,
                ),
                (1, usize::from(!received), 1, u64::from(!received)),
                "{label}: the recipient's and the guard's aggregate send counters"
            );
            assert_eq!(
                w.core.kills(),
                0,
                "{label}: no termination of the core was asked"
            );
            drop(first);
            w.finish().await;
            drop(scope);
            ds.shutdown().await;
            probe.settled().await;
        }
    }
}

/// O-F3: a run lost after its first positive handoff leaves its core to the core's own link, which settles it on its own:
/// a natural exit, whenever it comes, settles it at once and asks for no kill; an exit that never comes is settled by the
/// one bounded termination at the bound of the lost run's cancel. A lost requester ends the core in neither case.
#[tokio::test(start_paused = true)]
async fn the_lifecycle_owner_settles_a_lost_active_run_by_a_natural_exit_or_the_bounded_termination()
 {
    let tick = Duration::from_millis(100);
    for waits in [Waits::Natural, Waits::Never] {
        let label = format!("{waits:?}");
        let mut d = driven(waits).await;
        d.active().await;
        d.a.open();
        let bound = Instant::now() + START_BOUND;
        d.lose().await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(took(&d.a), ["run", "cancel"], "{label}");
        assert_eq!(
            d.pool.cores(),
            [(1, false)],
            "{label}: a lost requester is no end of the core"
        );
        assert_eq!(d.core.kills(), 0, "{label}: nothing is killed early");
        if waits == Waits::Natural {
            d.core.exits();
            d.core.out = None;
            tokio::time::sleep(tick).await;
            assert_eq!(d.pool.cores(), [], "{label}: settled when it exited");
            tokio::time::sleep_until(bound + Duration::from_secs(2)).await;
            assert_eq!(
                (d.core.kills(), count(&d.core.log, "retain")),
                (0, 0),
                "{label}: a confirmed exit asks for no termination"
            );
        } else {
            tokio::time::sleep_until(bound - tick).await;
            assert_eq!(d.core.kills(), 0, "{label}");
            assert_eq!(d.pool.cores().len(), 1, "{label}: still held");
            tokio::time::sleep_until(bound + spawn::CLEANUP_WAIT + tick * 2).await;
            assert_eq!(
                (d.core.kills(), count(&d.core.log, "retain")),
                (1, 1),
                "{label}: one request at the bound, the unconfirmed child retained"
            );
            assert_eq!(
                d.pool.cores(),
                [],
                "{label}: settled by the bounded observation"
            );
        }
    }
}

/// O-F3: a run lost at the first write, in each order. A pending first write, a positive prefix and a held flush
/// are lost. A pending first write that later becomes willing never receives a byte after the loss, and its core goes on.
/// From the first positive byte on the run is owed its cancel, and a core whose writer cannot take it is terminated at the
/// cancel's bound and not before.
#[tokio::test(start_paused = true)]
async fn a_loss_at_the_first_write_is_decided_by_whether_a_byte_was_handed_off() {
    let tick = Duration::from_millis(100);
    for case in ["pending first write", "positive prefix", "held flush"] {
        let mut d = driven(Waits::Never).await;
        d.offered().await;
        match case {
            "pending first write" => {}
            "positive prefix" => d.a.script(&[1]),
            _ => {
                d.a.hold_flush(true);
                d.a.open();
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let sent = d.a.len();
        let is_active = case != "pending first write";
        assert_eq!(sent > 0, is_active, "{case}");
        let bound = Instant::now() + START_BOUND;
        d.lose().await;
        if !is_active {
            d.a.open();
        }
        tokio::time::sleep_until(bound - tick).await;
        assert_eq!(d.core.kills(), 0, "{case}: kept to the cancel's bound");
        assert_eq!(d.a.len(), sent, "{case}: no byte after the loss");
        tokio::time::sleep_until(bound + tick).await;
        assert_eq!(
            d.core.kills(),
            usize::from(is_active),
            "{case}: one request at the bound, none for a run that was never sent"
        );
    }
}

/// O-F2 (deterministic, no OS thread): the production shutdown sequence itself ([crate::server::shut_down], the very
/// code of the session's end) over a real session, a run started through the handler's path and an unconfirmed
/// core. The record writer's two ends are test-owned (no thread to race the virtual clock): initiation of the
/// final record is observed as an event on its channel, and its answer is held or given by the test. An active
/// core that never exits and a held record: the core gets exactly one termination, at its bound from the event and not
/// before, the final record is initiated, the record wait ends with the final flush interval still
/// reserved, and the whole ends inside the one absolute deadline, five seconds from the accepted end (S6). An earlier end
/// of the core's stream with a late watcher: the same five seconds; with a
/// watcher so late that the budget has expired: the final record is still initiated and
/// nothing is waited for. The virtual sleeps only advance the test's own clock; no real thread is involved.
#[tokio::test(start_paused = true)]
async fn the_production_shutdown_sequence_keeps_one_absolute_end() {
    let tick = Duration::from_millis(100);
    for (case, late) in [
        ("active core, held record", 0u64),
        ("earlier end, late watcher", 2),
        ("earlier end, expired budget", PRERUN_END.as_secs()),
    ] {
        let is_active = case.starts_with("active");
        let mut s = served(Waits::Never).await;
        let mut r = s.start().await;
        if is_active {
            r.active().await;
        } else {
            tokio::time::sleep(Duration::from_secs(1)).await;
            r.core.out = None;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let event = s.end();
        // The watcher's late look: nothing has asked the core to stop yet.
        tokio::time::sleep(Duration::from_secs(late)).await;
        let (last, final_version) = std::sync::mpsc::channel();
        let (answer, published) = oneshot::channel::<bool>();
        let mut answer = Some(answer);
        let record_of = {
            let sink = s.sink.clone();
            move || sink.snapshot()
        };
        let begun = Instant::now();
        let chain = crate::server::shut_down(
            &s.gateway,
            &s.ds,
            event,
            Some((last, published)),
            &record_of,
        );
        tokio::pin!(chain);
        let (mut asked, mut killed) = (None, None);
        let (_, _, deadline) = loop {
            tokio::select! {
                out = &mut chain => break out,
                () = tokio::time::sleep(Duration::from_millis(10)) => {
                    if killed.is_none() && r.core.kills() == 1 {
                        killed = Some(Instant::now());
                    }
                    if asked.is_none() && final_version.try_recv().is_ok() {
                        asked = Some(Instant::now());
                        // The held record is never answered; the others are answered once it was asked for.
                        if !is_active {
                            let _ = answer.take().map(|a| a.send(true));
                        }
                    }
                }
            }
        };
        let finished = Instant::now();
        let initiated = asked.is_some() || final_version.try_recv().is_ok();
        assert!(initiated, "{case}: the final record was initiated");
        assert_eq!(
            deadline,
            event + PRERUN_END,
            "{case}: counted from the accepted end, whatever the core does"
        );
        assert!(
            finished <= deadline.max(begun) + tick,
            "{case}: ended {:?} past the one absolute deadline",
            finished.saturating_duration_since(deadline)
        );
        assert_eq!(r.core.kills(), 1, "{case}: one termination of the core");
        if is_active {
            let killed = killed.expect("the termination was seen");
            assert!(
                killed >= event + PRERUN_CORE_WAIT && killed <= event + PRERUN_CORE_WAIT + tick,
                "{case}: the active core's bound"
            );
            assert!(
                finished + FLUSH_WAIT <= deadline + tick,
                "{case}: the final flush interval was reserved"
            );
        }
        if late == PRERUN_END.as_secs() {
            assert!(begun >= deadline, "{case}: the budget had already expired");
            assert!(finished <= begun + tick, "{case}: nothing was waited for");
        }
        drop(answer);
    }
}

/// The bound of every real wait on an OS thread. A thread's progress is observed only by such a bounded wait on
/// its own report, never by advancing the virtual clock to guess at it.
const REAL: Duration = Duration::from_secs(5);

/// Signals on drop: handed to a thread's closure, it reports that the thread released it, which is its end.
struct Ends(std::sync::mpsc::Sender<()>);

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// What the test holds of the record writer's and the flush's threads. Dropping it releases every held gate and
/// then observes the writer thread's end within a bound, also while a failed assertion unwinds, so no held thread
/// is left behind and nothing is joined without a bounded observation first.
struct Gates {
    prior: Option<std::sync::mpsc::Sender<()>>,
    flush: Option<std::sync::mpsc::Sender<()>>,
    writer_ended: Option<std::sync::mpsc::Receiver<()>>,
    flush_ended: Option<std::sync::mpsc::Receiver<()>>,
}

impl Gates {
    fn writer_ended(&mut self) {
        if let Some(ended) = self.writer_ended.take() {
            assert!(
                ended.recv_timeout(REAL).is_ok(),
                "the record writer thread ended"
            );
        }
    }

    /// Releases the flush gate and then observes the flush callback's end within a bound.
    fn flush_ended(&mut self) {
        drop(self.flush.take());
        if let Some(ended) = self.flush_ended.take() {
            assert!(
                ended.recv_timeout(REAL).is_ok(),
                "the flush thread ended once released"
            );
        }
    }
}

impl Drop for Gates {
    /// Every gate is released first, then each thread's end is observed within a bound; nothing here panics, so
    /// the first assertion failure of an unwinding test is the one reported.
    fn drop(&mut self) {
        drop(self.prior.take());
        drop(self.flush.take());
        for ended in [self.writer_ended.take(), self.flush_ended.take()]
            .into_iter()
            .flatten()
        {
            let _ = ended.recv_timeout(REAL);
        }
    }
}

/// RD-F3: a fixture that unwinds on its first failed assertion still releases its held flush thread and observes
/// that thread's end before it is gone, and the first failure is the one reported. The thread is fixed and finite.
/// It reports twice, in order: first on the channel the teardown owns (whether that report found its receiver still
/// alive is recorded), then on a second channel the test owns. Only a positive bounded receive of the second report
/// permits the join; an unconfirmed completion fails without joining, and no flag set before a report stands for it.
#[test]
fn an_unwinding_fixture_releases_and_observes_its_held_threads() {
    let delivered = Arc::new(AtomicBool::new(false));
    let record = delivered.clone();
    let (hold, gate) = std::sync::mpsc::channel::<()>();
    let (ended_tx, ended) = std::sync::mpsc::channel::<()>();
    let (done_tx, done) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _ = gate.recv_timeout(REAL);
        record.store(ended_tx.send(()).is_ok(), Ordering::SeqCst);
        let _ = done_tx.send(());
    });
    let gates = Gates {
        prior: None,
        flush: Some(hold),
        writer_ended: None,
        flush_ended: Some(ended),
    };
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _gates = gates;
        panic!("the first failed assertion");
    }));
    let payload = failed.expect_err("the fixture unwound");
    assert_eq!(
        payload.downcast_ref::<&str>().copied(),
        Some("the first failed assertion"),
        "the teardown added no failure of its own"
    );
    assert!(
        done.recv_timeout(REAL).is_ok(),
        "the held flush thread reported its end within the bound"
    );
    assert!(
        delivered.load(Ordering::SeqCst),
        "its first report reached the teardown's receiver, which was still observing it"
    );
    thread.join().expect("the flush thread ended");
}

#[derive(Clone, Copy, Debug)]
enum Chain {
    /// An active core that never exits, a synth that never exits, a prior record publication held on the
    /// writer's thread and a flush that does not end in time.
    Slow,
    /// The core's stream ended early and the watcher looked late: a synth that exits at once, a prior publication
    /// the test ends once the final version is initiated, and a flush that ends at once.
    EarlyEnd,
    /// The budget had expired when the first look came: every stage is initiated and none is waited for.
    Expired,
}

/// R2-F4: the whole shutdown chain over the production code of every stage: the run's end, synth's termination
/// (through a cfg(test) stand-in observed by the very absolute wait the production child uses), the real record
/// writer thread with a prior publication held in progress while the final version is initiated, and the real final
/// flush wait (the virtual interval left becomes the real deadline once, at the clock boundary). Each stage's
/// initiation and disposition is asserted. The OS threads are observed only by bounded real waits on their own
/// reports; the virtual clock is never advanced to infer one, and every held gate is released on unwind.
#[tokio::test(start_paused = true)]
async fn the_full_shutdown_chain_initiates_and_bounds_every_stage() {
    let tick = Duration::from_millis(100);
    for (case, late) in [
        (Chain::Slow, 0u64),
        (Chain::EarlyEnd, 2),
        (Chain::Expired, PRERUN_END.as_secs()),
    ] {
        let mut s = served(Waits::Never).await;
        let mut r = s.start().await;
        match case {
            Chain::Slow => r.active().await,
            _ => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                r.core.out = None;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        let stand = crate::downstream::StandIn::new(matches!(case, Chain::EarlyEnd));
        s.ds.install_stand_in(stand.clone());

        // The real record writer. A prior publication is held in progress on its thread before the chain starts,
        // and the final version is observably distinct from it.
        let (entered_tx, entered) = std::sync::mpsc::channel::<u64>();
        let (prior, gate) = std::sync::mpsc::channel::<()>();
        let (ended_tx, writer_ended) = std::sync::mpsc::channel::<()>();
        let ends = Ends(ended_tx);
        let publish: crate::server::Publish = Box::new(move |record| {
            let _held = &ends;
            let version = record.unexpressible_tools;
            let _ = entered_tx.send(version);
            if version == 1 {
                let _ = gate.recv_timeout(REAL);
            }
            true
        });
        let mut gates = Gates {
            prior: Some(prior),
            flush: None,
            writer_ended: Some(writer_ended),
            flush_ended: None,
        };
        let sink = s.sink.clone();
        let baseline = sink.snapshot();
        let (last, published) =
            crate::server::spawn_writer(publish, baseline, move || sink.snapshot());
        s.sink.record.lock().unwrap().unexpressible_tools = 1;
        assert_eq!(
            entered.recv_timeout(REAL),
            Ok(1),
            "{case:?}: the prior publication is in progress"
        );
        s.sink.record.lock().unwrap().unexpressible_tools = 2;

        let event = s.end();
        // The watcher's late look: nothing has asked the run to stop yet.
        tokio::time::sleep(Duration::from_secs(late)).await;
        let initiated = Arc::new(AtomicBool::new(false));
        let record_of = {
            let (sink, flag) = (s.sink.clone(), initiated.clone());
            move || {
                flag.store(true, Ordering::SeqCst);
                sink.snapshot()
            }
        };
        let begun = Instant::now();
        let chain = crate::server::shut_down(
            &s.gateway,
            &s.ds,
            event,
            Some((last, published)),
            &record_of,
        );
        tokio::pin!(chain);
        let mut coordinated = false;
        let (record, line, deadline) = loop {
            tokio::select! {
                out = &mut chain => break out,
                () = tokio::time::sleep(Duration::from_millis(10)) => {
                    if initiated.load(Ordering::SeqCst) && !coordinated {
                        coordinated = true;
                        if matches!(case, Chain::EarlyEnd) {
                            // Real, bounded waits only: the prior publication ends, the writer takes the final
                            // version and publishes it, and the thread ends, all before the clock moves again.
                            drop(gates.prior.take());
                            assert_eq!(
                                entered.recv_timeout(REAL),
                                Ok(2),
                                "{case:?}: the final version entered the writer"
                            );
                            gates.writer_ended();
                        }
                    }
                }
            }
        };
        let finished = Instant::now();

        // The run's end and the core's termination.
        assert_eq!(r.core.kills(), 1, "{case:?}: one termination of the core");
        assert!(
            finished <= deadline + tick,
            "{case:?}: ended {:?} past the one absolute deadline",
            finished.saturating_duration_since(deadline)
        );
        // Synth's termination: initiated once whatever time was left, observed within its own limit.
        assert_eq!(
            stand.kills(),
            1,
            "{case:?}: synth's termination was initiated once"
        );
        let (seen_from, seen_to, exited) = stand.observed().expect("synth was observed");
        assert!(
            seen_to.saturating_duration_since(seen_from) <= KILL_WAIT,
            "{case:?}: synth was observed past its own limit"
        );
        let reserve = deadline
            .checked_sub(RECORD_WAIT + FLUSH_WAIT)
            .unwrap_or(seen_from);
        assert!(
            seen_to <= reserve.max(seen_from) + tick,
            "{case:?}: synth's observation took the time reserved for the stages after it"
        );
        // The final record: initiated, distinct from the prior one.
        assert!(
            initiated.load(Ordering::SeqCst),
            "{case:?}: the final record was initiated"
        );
        assert_eq!(record.unexpressible_tools, 2, "{case:?}: the final version");
        match case {
            Chain::Slow => {
                assert!(!exited, "{case:?}: a slow synth was not seen to exit");
                assert!(
                    finished >= event + PRERUN_CORE_WAIT,
                    "{case:?}: the silent core's wait"
                );
                assert_eq!(
                    deadline,
                    event + PRERUN_END,
                    "{case:?}: the active core does not move the end"
                );
                assert!(
                    finished + FLUSH_WAIT <= deadline + tick,
                    "{case:?}: the final flush interval was reserved"
                );
            }
            Chain::EarlyEnd => {
                assert!(exited, "{case:?}: a prompt synth was seen to exit");
                assert_eq!(seen_to, seen_from, "{case:?}: nothing was waited for");
                assert_eq!(
                    deadline,
                    event + PRERUN_END,
                    "{case:?}: counted from the accepted end"
                );
                assert!(
                    line.is_none(),
                    "{case:?}: the final version was published in time"
                );
            }
            Chain::Expired => {
                assert!(
                    begun >= deadline,
                    "{case:?}: the budget had already expired"
                );
                assert!(finished <= begun + tick, "{case:?}: nothing was waited for");
                assert!(
                    !exited,
                    "{case:?}: an expired budget leaves nothing to observe"
                );
                assert_eq!(seen_to, seen_from, "{case:?}: nothing was waited for");
            }
        }
        if !matches!(case, Chain::EarlyEnd) {
            assert_eq!(
                entered.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty),
                "{case:?}: the final version was not published while the prior one was held"
            );
        }

        // The final flush: the virtual interval left is converted once into a real deadline.
        let remaining = deadline.saturating_duration_since(Instant::now());
        let std_deadline = std::time::Instant::now() + remaining;
        let (flush_in, flush_entered) = std::sync::mpsc::channel::<()>();
        let (hold, flush_gate) = std::sync::mpsc::channel::<()>();
        let (flush_out, flush_ended) = std::sync::mpsc::channel::<()>();
        // The teardown owns the flush's end before the callback exists; the slow rows hold its gate, and the
        // prompt row releases it before the real flush path starts.
        gates.flush_ended = Some(flush_ended);
        if matches!(case, Chain::EarlyEnd) {
            drop(hold);
        } else {
            gates.flush = Some(hold);
        }
        let started = std::time::Instant::now();
        let in_time = crate::server::flush_within(Some(std_deadline), move || {
            let _ = flush_in.send(());
            let _ = flush_gate.recv_timeout(REAL);
            let _ = flush_out.send(());
        });
        let waited = started.elapsed();
        assert_eq!(
            flush_entered.recv_timeout(REAL),
            Ok(()),
            "{case:?}: the final flush was initiated whatever time was left"
        );
        assert_eq!(
            in_time,
            matches!(case, Chain::EarlyEnd),
            "{case:?}: the flush's disposition"
        );
        if matches!(case, Chain::Expired) {
            assert!(
                waited < FLUSH_WAIT,
                "{case:?}: an expired budget waits for nothing"
            );
        }
        gates.flush_ended();

        // The held prior publication ends last; the writer then publishes the final version and ends.
        if !matches!(case, Chain::EarlyEnd) {
            drop(gates.prior.take());
            assert_eq!(
                entered.recv_timeout(REAL),
                Ok(2),
                "{case:?}: the final version was published once the prior one ended"
            );
            gates.writer_ended();
        }
        drop(gates);
    }
}

/// O-F3, through the session end: a run task that failed after its core's first positive handoff leaves that core in the
/// pool, so [Gateway::end_run_by] still waits for it: until a natural exit, or the bounded termination (S6). A following
/// request offered in between is served beside the failed run (S4) and can neither retire nor stop the core.
#[tokio::test(start_paused = true)]
async fn a_failed_run_tasks_core_stays_registered_until_it_is_settled() {
    let tick = Duration::from_millis(100);
    for waits in [Waits::Natural, Waits::Never] {
        let label = format!("{waits:?}");
        let ds = Arc::new(core_downstream(Arc::new(FakeJob(Ok(())))));
        let (launch_core, mut cores) = cores(waits);
        let gateway = Gateway::with_core(
            registration(false),
            principal_g(),
            ds,
            session_sink(),
            launch_core,
        );
        let launch = |gateway: &Gateway| {
            let ctl = Arc::new(RunCtl::default());
            gateway.launch_run(&ctl, "g".into(), false, json!(1))
        };
        let task = launch(&gateway);
        let core = cores.next().await;
        let (ctl, pool) = last_run();
        let mut r = Live {
            ctl,
            a: core.a.clone(),
            core,
        };
        r.active().await;
        task.abort();
        assert!(task.await.expect_err("the task is gone").is_cancelled());
        let next = launch(&gateway);
        frames_on(&r.a, 3).await;
        assert_eq!(took(&r.a), ["run", "cancel", "run"], "{label}");
        assert_eq!(
            (cores.starts(), pool.cores()),
            (1, vec![(2, false)]),
            "{label}: the failed run keeps its place"
        );
        next.abort();
        let _ = next.await;
        frames_on(&r.a, 4).await;
        assert_eq!(pool.cores(), [(2, false)], "{label}: nothing was retired");
        let event = Instant::now();
        let ending = tokio::spawn(async move { gateway.end_run_by(event).await });
        tokio::time::sleep(PRERUN_CORE_WAIT / 2).await;
        assert!(
            !ending.is_finished(),
            "{label}: the session end waits for the core"
        );
        assert_eq!(took(&r.a).last().unwrap(), "stop", "{label}");
        assert_eq!(r.core.kills(), 0, "{label}: nothing is killed early");
        if waits == Waits::Natural {
            r.core.exits();
            r.core.out = None;
            tokio::time::sleep(tick).await;
            assert!(ending.is_finished(), "{label}: ended with the natural exit");
            assert_eq!(r.core.kills(), 0, "{label}");
        } else {
            tokio::time::sleep_until(event + PRERUN_CORE_WAIT + tick).await;
            assert_eq!(r.core.kills(), 1, "{label}: one bounded termination");
        }
        let deadline = ending.await.expect("the wait ends");
        assert_eq!(
            deadline,
            event + PRERUN_END,
            "{label}: the one absolute end"
        );
        assert_eq!(pool.cores(), [], "{label}");
    }
}

/// A core that is only awaited (its output ended) does not outlast the session's end either: the bound of its drain gives
/// way to the session's.
#[tokio::test(start_paused = true)]
async fn a_draining_core_is_terminated_at_the_session_ends_bound() {
    let mut w = whole().await;
    w.a.open();
    assert_eq!(w.verdict(json!({"type": "ready"})).await, "violation");
    w.core.out = None;
    assert_eq!(w.run.ended().await.0, Code::VerificationFailed);
    tokio::time::sleep(PRERUN_CORE_WAIT / 2).await;
    assert_eq!(w.core.kills(), 0, "a violating core has its drain");
    let event = Instant::now();
    let sooner = event + PRERUN_CORE_WAIT / 4;
    w.pool.stop(sooner);
    w.pool.stopped(event + PRERUN_END).await;
    assert_eq!((w.core.kills(), w.pool.cores()), (1, Vec::new()));
    assert!(Instant::now() <= sooner + Duration::from_millis(100));
}

/// O-F3: a run task that ends before its first poll (aborted) or with no core ever created (a fixed test-only panic
/// before the start, outside the order gate) settles its own record and frees the registration, so the next
/// request is admitted and the session's end waits for nothing. A task that did create a core is the case above.
#[tokio::test(start_paused = true)]
async fn a_task_that_never_owned_a_core_settles_its_record_and_frees_the_registration() {
    let ctl = Arc::new(RunCtl::default());
    let settle = SettleOnDrop(ctl.clone());
    let task = tokio::spawn(async move {
        let _settle = settle;
        std::future::pending::<()>().await;
    });
    task.abort();
    let failed = task.await.expect_err("the task was cancelled");
    assert!(failed.is_cancelled(), "a cancellation, not an unwind");
    assert!(ctl.is_done(), "the task's own guard settled the record");

    let mut s = served(Waits::Confirms).await;
    PANICS.set(true);
    s.host.start_call("run_code", json!({"code": "g"})).await;
    let answer = s.host.recv_within(Duration::from_secs(5)).await;
    PANICS.set(false);
    let answer = answer.expect("the failed run is answered").to_string();
    assert!(answer.contains("VerificationFailed"), "{answer}");
    assert_eq!(s.cores.starts(), 0, "no core was created for it");
    let mut r = s.start().await;
    r.active().await;
    assert_eq!(s.cores.starts(), 1, "the next request is admitted");
    r.core.send(terminal(0)).await;
    let done = r.ctl.clone();
    until("the next run ended", move || done.is_done()).await;
    r.core.exits();
    r.core.out = None;
    let event = s.end();
    s.gateway.end_run_by(event).await;
    assert!(
        Instant::now() <= event + PRERUN_CORE_WAIT + Duration::from_millis(100),
        "the failed run's registration is not waited for"
    );
}

// ------------------------------------------------ the admission axes

/// A launch that starts nothing, its attempts counted.
fn admission() -> (Env, Arc<AtomicUsize>) {
    let starts = Arc::new(AtomicUsize::new(0));
    let counted = starts.clone();
    let launch = CoreLaunch::Pipes(Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Err(io::ErrorKind::Unsupported.into())
    }));
    (env_over(launch, false), starts)
}

/// The Host revision, the registration settings version and the mode are separate axes. Only a Gateway mode
/// principal reaches a core start (no grant is consulted); every other combination is denied before any core is
/// created, for both Host revisions.
#[tokio::test(start_paused = true)]
async fn the_three_axes_decide_admission_before_any_core_start() {
    for modern in [false, true] {
        for v2 in [false, true] {
            for mode in [Mode::G, Mode::H] {
                let label = format!("modern={modern} v2={v2} mode={mode:?}");
                let (mut env, starts) = admission();
                env.principal = Principal { mode };
                env.registration = registration(v2);
                let allowed = mode == Mode::G;
                let result = run(
                    env,
                    "1".into(),
                    modern,
                    json!(1),
                    Arc::new(RunCtl::default()),
                )
                .await;
                assert_eq!(
                    starts.load(Ordering::SeqCst),
                    usize::from(allowed),
                    "{label}"
                );
                let expected = if allowed {
                    "VerificationFailed"
                } else {
                    "AuthorizationDenied"
                };
                assert_eq!(code_of(&result).as_deref(), Some(expected), "{label}");
            }
        }
    }
}

// ------------------------------------------------ F7-RR2-F1: a Host stop at a partial relay result keeps the ledger

// The public selector controls_rr2_f7_relay_host_stop_by_phase (tests/authorization.rs) stops a real session's run
// through the Host's own cancel or end of input while the first relay result is held at the core adapter, but a
// stopped run presents no run object and the public API shows no ledger. This private selector is its pair: the same
// events through the same actual guard, Gateway handler and run loop, with the ledger observed through the cfg(test)
// captures [SETTLED] (each insertion) and [LEDGER_END] (the loop's own ledger when it ended). Its core is the
// supervised fake of [cores]; its recipient is the scripted one of either generation ([recipient_revision]),
// so the selector loops route x policy format x Host revision x peer generation x hold phase x Host event, the 96
// rows of the public selector's two partial phases (cold downstream start: no warm-up call is made).

/// The relayed routes: the tool and the two reserved discovery tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Tool,
    Search,
    Definition,
}

impl Route {
    const ALL: [Route; 3] = [Route::Tool, Route::Search, Route::Definition];

    fn discovery(self) -> bool {
        self != Route::Tool
    }

    /// The ids the ledger names for this route's call.
    fn ids(self) -> (&'static str, &'static str) {
        match self {
            Route::Tool => ("synth", "echo"),
            Route::Search => (RESERVED_ID, SEARCH_TOOLS),
            Route::Definition => (RESERVED_ID, GET_TOOL_DEFINITION),
        }
    }

    /// The core's frame for call 0 of this route; the permitted synthetic argument of both policy formats.
    fn frame(self) -> Value {
        let (server_id, tool_id) = self.ids();
        let arguments = match self {
            Route::Tool => json!({"message": "synthetic"}),
            Route::Search => json!({"query": "o"}),
            Route::Definition => json!({"server_id": "synth", "tool_id": "echo"}),
        };
        json!({"type": "tool_call", "run": 0, "call_id": 0, "server_id": server_id, "tool_id": tool_id,
            "arguments": arguments})
    }

    /// The downstream requests this route's call sends: a search reads the catalog only (server-scale S6).
    fn sends(self) -> usize {
        usize::from(self != Route::Search)
    }

    /// The recipient's own count of this route's downstream requests.
    fn recipient(self, probe: &Recipient) -> usize {
        if self.discovery() {
            probe.lists.load(Ordering::SeqCst)
        } else {
            probe.calls.load(Ordering::SeqCst)
        }
    }
}

/// How much of the first result the core adapter had taken when the Host stopped the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// One byte.
    First,
    /// Every byte but the last.
    AllButLast,
}

/// The Host's end of one real session through the guard's pipes.
struct HostWire {
    to: DuplexStream,
    from: tokio::io::BufReader<DuplexStream>,
    next: u64,
    sent: u64,
    modern: bool,
}

impl HostWire {
    fn meta() -> Value {
        json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": {
                "name": crate::start::expected_client_name(Host::Codex), "version": "1.0.0"}})
    }

    async fn send(&mut self, v: Value) {
        let mut line = serde_json::to_vec(&v).unwrap();
        line.push(b'\n');
        self.sent += line.len() as u64;
        timeout(Duration::from_secs(15), self.to.write_all(&line))
            .await
            .expect("a Host write in time")
            .expect("an open Gateway input");
    }

    /// The next Gateway line within `wait`, or None (nothing came, or the stream ended).
    async fn recv_within(&mut self, wait: Duration) -> Option<Value> {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        match timeout(wait, self.from.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 => Some(serde_json::from_str(&line).expect("one JSON line")),
            _ => None,
        }
    }

    /// The 2025-11-25 handshake; nothing for 2026-07-28.
    async fn ready(&mut self) {
        if self.modern {
            return;
        }
        let id = self.next;
        self.next += 1;
        self.send(
            json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": crate::start::expected_client_name(Host::Codex),
                "version": "1.0.0"}}}),
        )
        .await;
        let answer = self.recv_within(Duration::from_secs(15)).await;
        assert!(
            answer.is_some_and(|r| r.get("result").is_some()),
            "the handshake is accepted"
        );
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
    }

    /// A tools/call without waiting for its answer; its id.
    async fn start_call(&mut self, name: &str, arguments: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut params = json!({"name": name, "arguments": arguments});
        if self.modern {
            params["_meta"] = Self::meta();
        }
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}))
            .await;
        id
    }

    async fn cancel(&mut self, id: u64) {
        self.send(
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": id}}),
        )
        .await;
    }

    async fn start_ping(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut request = json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
        if self.modern {
            request["params"] = json!({"_meta": Self::meta()});
        }
        self.send(request).await;
        id
    }

    /// The end of the Host's input.
    async fn end_input(&mut self) {
        self.to.shutdown().await.expect("the Host input closes");
    }
}

/// The G registration of one policy format that permits the run and the synthetic echo.
fn relay_registration(_v2: bool) -> Registration {
    // Interim (p4-server-registry task 1): both policy formats are the one registration now.
    Registration::listed(&[("synth", &["echo"])])
}

/// The one call's ledger entry as the run loop inserted it, by route: its identity, the sends made since dispatch
/// (list requests for a discovery, tool calls for a tool) and, for a tool only, the receipt's state and reply.
fn route_entry(route: Route, seen: &[(u64, Value, bool)], label: &str) {
    assert_eq!(seen.len(), 1, "{label}: one entry for the one call");
    let (call_id, entry, had_reply) = &seen[0];
    let (server_id, tool_id) = route.ids();
    assert_eq!(*call_id, 0, "{label}");
    assert_eq!(
        entry["route"],
        if route.discovery() {
            "discovery"
        } else {
            "tool"
        },
        "{label}"
    );
    assert_eq!(entry["server_id"], server_id, "{label}");
    assert_eq!(entry["tool_id"], tool_id, "{label}");
    assert_eq!(
        entry["metadata_sends"],
        u64::from(route == Route::Definition),
        "{label}"
    );
    assert_eq!(
        entry["tool_sends"],
        u64::from(!route.discovery()),
        "{label}"
    );
    if route.discovery() {
        assert!(entry.get("downstream_state").is_none(), "{label}");
    } else {
        assert_eq!(entry["downstream_state"], RESPONSE_RECEIVED, "{label}");
        assert!(*had_reply, "{label}: the receipt holds the reply");
    }
}

/// One cell: a real session whose run has its first relay result held at the core adapter after a prefix, the
/// Host's cancel or end of input accepted by the actual guard before anything is released, then the release. The
/// ledger entry of the call is seen before the stop and is the same after it and in the loop's own final ledger;
/// the started frame is written whole (S7) and followed only by the run's one cancel, or by the core's stop when the
/// session ended, the recipient got nothing new, the silent core is terminated only at the bound of either (S6) and the
/// Host receives no response of the stopped run.
async fn host_stop_ledger_cell(
    route: Route,
    v2: bool,
    modern: bool,
    down_modern: bool,
    hold: Hold,
    event: Accept,
) {
    let label =
        format!("{route:?} v2={v2} modern={modern} peer_modern={down_modern} {hold:?} {event:?}");
    super::SETTLED.with(|s| s.borrow_mut().clear());
    super::LEDGER_END.with(|l| *l.borrow_mut() = None);
    let (launch, probe) = recipient_revision(Box::new(|m| vec![reply_for(m, 4)]), down_modern);
    let registration = relay_registration(v2);
    let principal = Principal { mode: Mode::G };
    let ds = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        Arc::new(FakeJob(Ok(()))),
        launch,
    ));
    let sink = session_sink();
    let (core, mut cores) = cores(Waits::Never);
    let (host_in, guard_in) = duplex(1 << 20);
    let (guard_out, host_out) = duplex(1 << 20);
    let guard = HostGuard::for_policy(
        guard_in,
        guard_out,
        crate::server::guard_answer(principal, sink.clone()),
        v2,
    );
    let handle = guard.handle.clone();
    let gateway =
        crate::server::Gateway::with_core(registration, principal, ds.clone(), sink, core);
    let host = HostWire {
        to: host_in,
        from: tokio::io::BufReader::new(host_out),
        next: 1,
        sent: 0,
        modern,
    };
    // The production order of a session: serve, then the shutdown stop of an active run.
    let (serving, ended_by) = (gateway.clone(), handle.clone());
    let session = async move {
        let end = serving.clone().serve(guard).await;
        let _ = serving
            .end_run_by(ended_by.ended_at().unwrap_or_else(Instant::now))
            .await;
        end
    };
    let script = async {
        let mut host = host;
        host.ready().await;
        ds.swept().await;
        probe.after_collection();
        let run_id = host.start_call("run_code", json!({"code": "1+1"})).await;
        let mut core = cores.next().await;
        let (ctl, _) = last_run();
        core.ready().await;
        let input = core.a.clone();
        input.script(&[usize::MAX]);
        let flushed = input.clone();
        until("the run frame was flushed", move || flushed.flushed() >= 1).await;
        let run_len = input.len();
        match hold {
            Hold::First => input.script(&[1]),
            Hold::AllButLast => input.leave_last(1),
        }
        core.send(started(0)).await;
        core.send(route.frame()).await;
        let taken = input.clone();
        until("a positive prefix of the result", move || {
            taken.len() > run_len
        })
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let offset = input.len();
        let partial = offset - run_len;
        assert!(
            partial > usize::from(hold == Hold::AllButLast),
            "{label}: the held prefix is positive and, for all but the last byte, more than one"
        );
        assert!(
            hold == Hold::AllButLast || partial == 1,
            "{label}: the first hold is one byte"
        );
        assert_eq!(
            route.recipient(&probe),
            route.sends(),
            "{label}: the recipient's one request, none for a search"
        );
        // The recipient's own view of the negotiation: the generation the Gateway actually chose.
        let negotiated = (
            probe.discovers.load(Ordering::SeqCst),
            probe.initializes.load(Ordering::SeqCst),
        );
        assert_eq!(
            negotiated,
            match (route.sends(), down_modern) {
                (0, _) => (0, 0),
                (_, true) => (1, 0),
                _ => (1, 1),
            },
            "{label}: the negotiated peer generation"
        );
        let before = ledger_seen();
        route_entry(route, &before, &label);
        assert!(
            super::LEDGER_END.with(|l| l.borrow().is_none()),
            "{label}: the loop is still running"
        );
        // The Host's event, accepted before anything is released. Not input buffering: the guard's own
        // acceptance (the run scope no longer sees a live Host) and the run's stop acceptance (the one stop the
        // handler or the shutdown order recorded). A cancel's sentinel lines are answered only once the
        // stopped request has ended.
        let owner = ctl.owner.get().expect("the run's scope").clone();
        let mut sentinels = None;
        let accepted = Instant::now();
        match event {
            Accept::Cancel => {
                host.send(
                    json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                    "params": {"requestId": run_id}}),
                )
                .await;
                let a = host.start_ping().await;
                let b = host.start_ping().await;
                sentinels = Some((a, b));
            }
            Accept::End => host.end_input().await,
        }
        let (live, stopped) = (owner.clone(), ctl.clone());
        until(
            "the guard and the run accepted the Host's stop",
            move || !live.host_live() && stopped.stop.borrow().is_some(),
        )
        .await;
        if matches!(event, Accept::End) {
            assert!(
                handle.ended().is_some(),
                "{label}: the guard accepted the end"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        input.open();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let frames = complete_frames(&input.bytes()).0;
        assert_eq!(frames[1]["call_id"], 0, "{label}");
        let (last, reason) = match event {
            Accept::Cancel => ("cancel", "user"),
            Accept::End => ("stop", "shutdown"),
        };
        assert_eq!(
            took(&input),
            ["run", "tool_result", last],
            "{label}: the started frame whole, then only the end"
        );
        assert_eq!(frames[2]["reason"], reason, "{label}");
        assert!(!input.dropped(), "{label}: the core still has its bound");
        assert!(
            ledger_seen() == before,
            "{label}: the call's entry and receipt are unchanged by the stop"
        );
        assert_eq!(
            route.recipient(&probe),
            route.sends(),
            "{label}: nothing was sent after the stop"
        );
        assert_eq!(
            probe.cancels.load(Ordering::SeqCst),
            0,
            "{label}: no cancellation reached the recipient after its reply"
        );
        // The bound of the cancel, or of the session's end, alone ends the core.
        let bound = accepted
            + match event {
                Accept::Cancel => START_BOUND,
                Accept::End => PRERUN_CORE_WAIT,
            };
        tokio::time::sleep_until(bound - Duration::from_millis(1)).await;
        assert_eq!(core.kills(), 0, "{label}: no early kill");
        tokio::time::sleep_until(bound + Duration::from_millis(100)).await;
        assert_eq!(core.kills(), 1, "{label}: one kill at the bound");
        assert!(input.dropped(), "{label}: the relay input was closed");
        // The silent core's run ends with the observation of that kill.
        let done = ctl.clone();
        until("the run ended", move || done.is_done()).await;
        assert_eq!(
            took(&input),
            ["run", "tool_result", last],
            "{label}: nothing followed"
        );
        // The run's own ledger when its loop ended: the same one entry.
        let ended = super::LEDGER_END
            .with(|l| l.borrow().clone())
            .expect("the run loop ended");
        assert!(
            ended.len() == 1 && ended.get(&0) == Some(&before[0].1),
            "{label}: the loop's final ledger is the same entry"
        );
        assert!(ledger_seen() == before, "{label}: still the one entry");
        // The Host never receives a response of the stopped run.
        if let Some((a, b)) = sentinels {
            let mut got = Vec::new();
            for _ in 0..2 {
                let answer = host.recv_within(Duration::from_secs(5)).await;
                got.push(answer.expect("a sentinel answer")["id"].as_u64().unwrap());
            }
            got.sort_unstable();
            assert_eq!(
                got,
                [a, b],
                "{label}: the Host's first answers are the sentinels'"
            );
        }
        assert!(
            host.recv_within(Duration::from_secs(2)).await.is_none(),
            "{label}: the stopped run produced a response"
        );
        if matches!(event, Accept::Cancel) {
            host.end_input().await;
        }
    };
    let (end, ()) = tokio::join!(session, script);
    assert!(
        end == SessionEnd::Eof,
        "{label}: the session ended at the Host's end"
    );
    ds.shutdown().await;
    probe.settled().await;
}

/// F7-RR2-F1, the private pair of controls_rr2_f7_relay_host_stop_by_phase: per route (tool, search, definition),
/// policy format, Host revision, recipient generation, hold of the first result (a prefix, all but the last byte)
/// and Host event (cancel, end of input), 96 cells: the 96 partial Host-stop rows of the public selector. The
/// recipient's negotiated generation is read from the recipient's own message counts, not from the choice.
#[tokio::test(start_paused = true)]
async fn controls_rr2_f7_relay_host_stop_ledger_by_phase() {
    for route in Route::ALL {
        for v2 in [false, true] {
            for modern in [false, true] {
                for down_modern in [false, true] {
                    for hold in [Hold::First, Hold::AllButLast] {
                        for event in [Accept::Cancel, Accept::End] {
                            host_stop_ledger_cell(route, v2, modern, down_modern, hold, event)
                                .await;
                        }
                    }
                }
            }
        }
    }
}

// ------------------------------------------------ B4: the physical pipe controls (N10-10/11)
//
// The production wrapper (spawn::wrap_real, the one a started child's pipes go through) over anonymous
// pipes: the Gateway's ends are Tokio's real ChildStdin and ChildStdout; the test's ends are std pipe ends owned
// by threads of their own that read or write with blocking calls. No child exists. Nothing here uses the paused
// clock: real pipe I/O completes on real threads, which a virtual clock would race. Every wait is a bounded poll of
// an independent observation, never a sleep standing in for one (the two short windows used for NEGATIVE
// assertions are named where they occur and prove only what they say).
//
// Ownership of every fixture actor (checked by the guards below, on success and on unwind):
// - each thread keeps its handle in an [Owned], which is joined only after the thread's own completion flag was
//   observed (a join on an unfinished thread could block the test for good) and is otherwise detached with a fixed
//   diagnostic, never silently;
// - the opposing endpoint of every blocked wait is released first: the reader gate and the feeder queue are closed
//   by the guards, so a Gateway write that is blocked on a full pipe fails, and a Gateway read that is blocked on
//   an empty pipe ends;
// - the run task is aborted on unwind. A BLOCKING std read on a pipe whose writer is a live Tokio adapter cannot be
//   interrupted from outside; on an unwinding exit it is released only when the runtime drops that adapter, which
//   the bounded wait of the guard reports as "not observed finished" if it has not happened by then;
// - the scripted recipient of a cell has its result owner registered from the cell's first line, before the launch
//   that creates its task. The downstream is released on every exit of the cell so the recipient ends by itself,
//   and its return, panic or cancellation is read once by that owner (see [own_result]).

use crate::downstream::{Launch, Pipes};
use std::io::{Read, Write};
use std::os::windows::io::OwnedHandle;
use std::rc::Rc;
use tokio::process::ChildStdin;

/// The longest any one real-time observation may take.
const PIPE_WAIT: Duration = Duration::from_secs(10);
/// How long the supervisor lets the actors of one cell settle, runtime running, before it reports them unobserved.
const SETTLE_WAIT: Duration = Duration::from_secs(5);
const TAKING_CAP: usize = 4 * 1024 * 1024;

async fn pipe_wait(what: &str, cond: impl Fn() -> bool) {
    let end = std::time::Instant::now() + PIPE_WAIT;
    while !cond() {
        assert!(std::time::Instant::now() < end, "not observed: {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// A mutex taken only to measure or to release a fixture's own resources: a lock that a failed assertion poisoned is
/// recovered and used as it is. That never turns a lost observation into a success: the body's own failure is what
/// the supervisor propagates first, and a cleanup that could not run is counted in the [Ledger].
fn relock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A fixture thread: its completion flag (set by its own last act, an unwind included) and its handle.
struct Owned {
    done: Arc<AtomicBool>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Set when the thread was not cleanly reclaimed: its join reported a panic, or it was detached unobserved.
    lost: AtomicBool,
    /// Set when its join reported a panic (a detached thread is lost but did not report one).
    panicked: AtomicBool,
}

impl Owned {
    fn spawn(body: impl FnOnce() + Send + 'static) -> Self {
        Self::try_spawn(body).expect("spawn a fixture thread")
    }

    /// As [Self::spawn], handing a refused thread creation back instead of panicking.
    fn try_spawn(body: impl FnOnce() + Send + 'static) -> io::Result<Self> {
        struct Finish(Arc<AtomicBool>);
        impl Drop for Finish {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let done = Arc::new(AtomicBool::new(false));
        let finish = Finish(done.clone());
        let handle = std::thread::Builder::new().spawn(move || {
            let _finish = finish;
            body();
        })?;
        Ok(Self {
            done,
            handle: Mutex::new(Some(handle)),
            lost: AtomicBool::new(false),
            panicked: AtomicBool::new(false),
        })
    }
}

/// What every fixture actor with a thread offers: its completion observed, and its handle reclaimed only after.
trait Threaded {
    fn owned(&self) -> &OnceLock<Owned>;

    /// A thread that was never started has nothing to observe.
    fn finished(&self) -> bool {
        self.owned()
            .get()
            .is_none_or(|o| o.done.load(Ordering::SeqCst))
    }

    /// Its join reported a panic.
    fn panicked(&self) -> bool {
        self.owned()
            .get()
            .is_some_and(|o| o.panicked.load(Ordering::SeqCst))
    }

    /// Waits (bounded) for the completion flag, then joins and reads the join's outcome: a thread that panicked
    /// is not a clean completion. After the bound the handle is dropped, detaching the thread (a join on an
    /// unfinished thread could block for good), and the thread stays marked as lost. A false result means "not
    /// observed finished cleanly"; once lost, always lost.
    fn reclaim(&self, bound: Duration) -> bool {
        let end = std::time::Instant::now() + bound;
        while !self.finished() {
            if std::time::Instant::now() >= end {
                if let Some(o) = self.owned().get() {
                    drop(relock(&o.handle).take());
                    o.lost.store(true, Ordering::SeqCst);
                }
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let Some(o) = self.owned().get() else {
            return true;
        };
        let handle = relock(&o.handle).take();
        if let Some(handle) = handle
            && handle.join().is_err()
        {
            o.panicked.store(true, Ordering::SeqCst);
            o.lost.store(true, Ordering::SeqCst);
        }
        !o.lost.load(Ordering::SeqCst)
    }
}

// The supervisor. Every actor of a cell registers at creation, on the test's thread: how to release its opposing
// endpoint or gate, its thread, its task. A cell body runs as a task of its own, so a panic in it is a join result
// here and not an unwind through destructors that would have to wait while the runtime they need stands still.
// The supervisor then releases every endpoint and gate (each release is its own failure boundary, taken out of the
// registry before it runs), lets the runtime run (cancellations are polled, an aborted run drops its adapters),
// observes each thread and task finish within one absolute bound, READS every join result (a task's through the
// handle the supervisor itself owns from the task's creation, a thread's through its join), classifies it (returned,
// aborted on purpose, panicked, cancelled by nobody) and only then propagates the first failure: the body's own.
#[derive(Default)]
struct Actors {
    releases: Vec<Rc<dyn Fn()>>,
    threads: Vec<Arc<dyn Threaded>>,
    tasks: Vec<Rc<TaskSlot>>,
    /// The lifecycle owners of a cell's pools: each is also a thread above; its result record is read after it.
    lifecycles: Vec<Arc<Lifecycle>>,
}

thread_local! {
    static ACTORS: std::cell::RefCell<Actors> = const {
        std::cell::RefCell::new(Actors {
            releases: Vec::new(),
            threads: Vec::new(),
            tasks: Vec::new(),
            lifecycles: Vec::new(),
        })
    };
}

fn register_release(release: impl Fn() + 'static) {
    ACTORS.with(|a| a.borrow_mut().releases.push(Rc::new(release)));
}

fn register_thread(thread: Arc<dyn Threaded>) {
    ACTORS.with(|a| a.borrow_mut().threads.push(thread));
}

/// Registers a lifecycle owner: its idempotent release (abort the gate, set `abandon`), its thread, and the reader
/// of its result record.
fn register_lifecycle(life: Arc<Lifecycle>) {
    let released = life.clone();
    register_release(move || released.abandon());
    register_thread(life.clone());
    ACTORS.with(|a| a.borrow_mut().lifecycles.push(life));
}

/// How a registered task ended, as its own join result said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskEnd {
    /// It returned.
    Returned,
    /// It was cancelled after the supervisor, or its owner, aborted it on purpose.
    Aborted,
    /// It panicked.
    Panicked,
    /// It was cancelled although nothing of the fixture aborted it (a runtime going away): lost evidence.
    Cancelled,
    /// A late-bound slot with nothing left to read: its task was never launched, or its own owner already read the
    /// result. Never a statement about a task that did exist and was not read.
    Absent,
}

/// One spawned task, owned by the supervisor from its creation to the reading of its result. Only [Self::settle]
/// polls the handle, and only once the task has finished, so nothing is polled twice and nothing is detached.
struct TaskSlot {
    handle: std::cell::RefCell<Option<tokio::task::JoinHandle<()>>>,
    end: std::cell::Cell<Option<TaskEnd>>,
    aborted: std::cell::Cell<bool>,
    /// False for a task that is waited for and never aborted: it is what releases a blocked actor.
    abortable: bool,
    /// For a task its launcher creates later: where the launcher stores the handle. The slot adopts it from there
    /// and is then its only reader.
    late: Option<Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>>,
}

impl TaskSlot {
    fn track(handle: tokio::task::JoinHandle<()>, abortable: bool) -> Rc<Self> {
        let slot = Rc::new(Self {
            handle: std::cell::RefCell::new(Some(handle)),
            end: std::cell::Cell::new(None),
            aborted: std::cell::Cell::new(false),
            abortable,
            late: None,
        });
        ACTORS.with(|a| a.borrow_mut().tasks.push(slot.clone()));
        slot
    }

    /// Registers, before the task exists, the owner of a task that a launcher will store in `source` later. From
    /// this call the cell's supervisor reads the result, so a cell that fails before, during or after that launch
    /// still has one reader of it. A launch that never happens leaves [TaskEnd::Absent], which is clean.
    fn late(source: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>, abortable: bool) -> Rc<Self> {
        let slot = Rc::new(Self {
            handle: std::cell::RefCell::new(None),
            end: std::cell::Cell::new(None),
            aborted: std::cell::Cell::new(false),
            abortable,
            late: Some(source),
        });
        ACTORS.with(|a| a.borrow_mut().tasks.push(slot.clone()));
        slot
    }

    /// A late-bound slot takes the stored handle once it exists; nothing else polls it from then on.
    fn adopt(&self) {
        if let Some(source) = &self.late {
            let mut slot = self.handle.borrow_mut();
            if slot.is_none() && self.end.get().is_none() {
                *slot = relock(source).take();
            }
        }
    }

    /// Aborts an unfinished task that may be aborted; repeated calls change nothing, and a finished task keeps its
    /// own result.
    fn abort(&self) {
        if self.abortable {
            self.cancel();
        }
    }

    /// Aborts an unfinished task whatever its role, and remembers that the abort was ours.
    fn cancel(&self) {
        self.adopt();
        if let Some(handle) = self.handle.borrow().as_ref()
            && !handle.is_finished()
        {
            self.aborted.set(true);
            handle.abort();
        }
    }

    /// The join result of a finished task, read once without waiting; None while it still runs.
    fn settle(&self) -> Option<TaskEnd> {
        if let Some(end) = self.end.get() {
            return Some(end);
        }
        self.adopt();
        let mut slot = self.handle.borrow_mut();
        let Some(handle) = slot.as_mut() else {
            return self.late.as_ref().map(|_| TaskEnd::Absent);
        };
        if !handle.is_finished() {
            return None;
        }
        let mut cx = Context::from_waker(Waker::noop());
        let end = match std::future::Future::poll(Pin::new(handle), &mut cx) {
            Poll::Ready(Ok(())) => TaskEnd::Returned,
            Poll::Ready(Err(e)) if e.is_panic() => TaskEnd::Panicked,
            Poll::Ready(Err(_)) if self.aborted.get() => TaskEnd::Aborted,
            Poll::Ready(Err(_)) => TaskEnd::Cancelled,
            Poll::Pending => return None,
        };
        *slot = None;
        self.end.set(Some(end));
        Some(end)
    }
}

/// The body's view of a task the supervisor owns: it may wait for the task's own end (through the one reader of the
/// handle) and abort it on purpose. Dropped, it aborts the task, an unwind included; the supervisor still reads the
/// result.
struct Tracked(Rc<TaskSlot>);

impl Tracked {
    fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(TaskSlot::track(handle, true))
    }

    /// The task's own end within the bound; None if it did not end in time.
    async fn wait(&self, bound: Duration) -> Option<TaskEnd> {
        let end = std::time::Instant::now() + bound;
        loop {
            if let Some(ended) = self.0.settle() {
                return Some(ended);
            }
            if std::time::Instant::now() >= end {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A tally whose held flush observation is released by the supervisor on every exit.
fn new_tally() -> Arc<Mutex<Tally>> {
    let tally: Arc<Mutex<Tally>> = Arc::default();
    let released = tally.clone();
    register_release(move || release_flush(&released));
    tally
}

/// What the supervisor read. Every field is a count of something that was NOT a clean, observed end: a lost
/// observation is reported, never converted into a success.
#[derive(Debug, Default, PartialEq, Eq)]
struct Ledger {
    /// Release callbacks that panicked (each was isolated, and every other release still ran).
    releases_failed: usize,
    /// Threads whose join reported a panic.
    threads_panicked: usize,
    /// Threads that did not finish within the bound and were detached.
    threads_unobserved: usize,
    tasks_panicked: usize,
    /// Tasks cancelled although nothing aborted them, or aborted although they must not be.
    tasks_unexpected: usize,
    /// Tasks that had not finished at the end of the bound (they are aborted then, never silently detached).
    tasks_unfinished: usize,
    /// Tasks the fixture aborted on purpose, which is expected and not a failure.
    tasks_aborted: usize,
    /// Adverse facts of the pools' lifecycle records (a startup failure, a worker whose exit was not confirmed,
    /// unequal starts and stops, a latched handle failure, unbalanced handles, an expired control job, an unobserved
    /// peer or prefill, a missing record). A normal thread return with an adverse record is therefore not clean.
    pool_unclean: usize,
}

impl Ledger {
    fn clean(&self) -> bool {
        self.releases_failed
            + self.threads_panicked
            + self.threads_unobserved
            + self.tasks_panicked
            + self.tasks_unexpected
            + self.tasks_unfinished
            + self.pool_unclean
            == 0
    }
}

/// What one supervised pipe cell ended in: the body's panic payload, if any, what the supervisor read of every
/// actor, and whether all of them were observed finished cleanly.
struct PipeCompletion {
    panic: Option<Box<dyn std::any::Any + Send>>,
    ledger: Ledger,
    settled: bool,
}

async fn observe_pipe_cell(body: impl Future<Output = ()> + 'static) -> PipeCompletion {
    observe_pipe_cell_within(body, SETTLE_WAIT).await
}

/// As [observe_pipe_cell] with the one absolute bound of the settlement given (a deterministic control of the
/// bound itself needs a short one).
async fn observe_pipe_cell_within(
    body: impl Future<Output = ()> + 'static,
    settle: Duration,
) -> PipeCompletion {
    ACTORS.with(|a| *a.borrow_mut() = Actors::default());
    let local = tokio::task::LocalSet::new();
    let joined = local
        .run_until(async { tokio::task::spawn_local(body).await })
        .await;
    let panic = match joined {
        Ok(()) => None,
        Err(e) if e.is_panic() => Some(e.into_panic()),
        Err(e) => panic!("the cell body ended abnormally: {e}"),
    };
    let end = std::time::Instant::now() + settle;
    let mut failed = std::collections::BTreeSet::new();
    loop {
        // Whatever was registered so far, also while the cleanup itself runs: the registry is read afresh and its
        // borrow ends before any release is called, so a release may register or drop an actor.
        let (releases, threads, tasks) = ACTORS.with(|a| {
            let a = a.borrow();
            (a.releases.clone(), a.threads.clone(), a.tasks.clone())
        });
        // Releasing is idempotent and repeated: an endpoint may only become releasable after another actor ended.
        // A release that panicked is isolated, counted once and not called again; every other one still runs.
        for (n, release) in releases.iter().enumerate() {
            if failed.contains(&n) {
                continue;
            }
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (**release)())).is_err() {
                failed.insert(n);
            }
        }
        for task in &tasks {
            task.abort();
        }
        let done =
            threads.iter().all(|t| t.finished()) && tasks.iter().all(|t| t.settle().is_some());
        if done || std::time::Instant::now() >= end {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let (threads, tasks) = ACTORS.with(|a| {
        let a = a.borrow();
        (a.threads.clone(), a.tasks.clone())
    });
    let mut ledger = Ledger {
        releases_failed: failed.len(),
        ..Ledger::default()
    };
    // No short circuit: each thread's own join outcome and each task's own join result is read.
    for thread in &threads {
        if !thread.reclaim(Duration::ZERO) {
            if thread.panicked() {
                ledger.threads_panicked += 1;
            } else {
                ledger.threads_unobserved += 1;
            }
        }
    }
    for task in &tasks {
        match task.settle() {
            None => {
                ledger.tasks_unfinished += 1;
                task.cancel();
            }
            Some(TaskEnd::Returned | TaskEnd::Absent) => {}
            Some(TaskEnd::Aborted) if task.abortable => ledger.tasks_aborted += 1,
            Some(TaskEnd::Panicked) => ledger.tasks_panicked += 1,
            Some(TaskEnd::Aborted | TaskEnd::Cancelled) => ledger.tasks_unexpected += 1,
        }
    }
    // Read once, after the thread's own reclaim above: a normal return does not hide an adverse record.
    for life in ACTORS.with(|a| a.borrow().lifecycles.clone()) {
        ledger.pool_unclean += life.unclean();
    }
    let settled = ledger.clean();
    PipeCompletion {
        panic,
        ledger,
        settled,
    }
}

/// Runs one cell under the supervisor and propagates the first failure after every actor was settled.
async fn run_pipe_cell(body: impl Future<Output = ()> + 'static) {
    let outcome = observe_pipe_cell(body).await;
    if !outcome.settled {
        eprintln!(
            "fixture actors not observed finished cleanly: {:?} (aborted on purpose: {})",
            outcome.ledger, outcome.ledger.tasks_aborted
        );
    }
    if let Some(payload) = outcome.panic {
        std::panic::resume_unwind(payload);
    }
    assert!(outcome.settled, "a fixture actor was not observed finished");
}

/// Shuts a synth connection down on every exit, so a peer blocked in a read ends: a destructor cannot await, so
/// the shutdown runs as a task the supervisor owns, waits for and never aborts, and whose result it reads.
struct CloseOnDrop(Arc<Downstream>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let ds = self.0.clone();
        TaskSlot::track(tokio::spawn(async move { ds.shutdown().await }), false);
    }
}

/// Puts the scripted recipient's result under the cell's supervisor from the cell's first line, before the first
/// fallible warm-up and before the launch creates the task. The slot is the only reader of that task from its
/// creation (nothing else polls it unless `Recipient::settled` itself consumed it on the normal path), it is waited
/// for and never aborted (the downstream's release is what ends it), and a task that never ran is clean.
fn own_result(recipient: &Recipient) {
    TaskSlot::late(recipient.task_source(), false);
}

/// Measurement of the real ChildStdin's calls; the adapter underneath is the production one. Everything is
/// passed through. A flush observation can be HELD at a barrier: the real flush completes inside the adapter, and
/// this wrapper keeps reporting pending until the test releases it (a controlled barrier at flush observation).
#[derive(Clone, Default)]
struct Tally {
    /// Every write poll, those that were pending and those that failed.
    write_attempts: u32,
    write_pending: u32,
    write_failed: u32,
    /// Bytes the adapter accepted: the positive offset of everything handed off.
    accepted: usize,
    /// Every flush poll, the really pending ones, the completed ones, the failed ones.
    flush_attempts: u32,
    pending: u32,
    flushed: u32,
    flush_failed: u32,
    hold_flush: bool,
    /// Bytes were handed off and the adapter's flush of them has not completed (a flush completed inside the adapter
    /// clears it, also while its observation is held).
    due: bool,
    /// Completed flushes whose observation was held.
    held: u32,
    waker: Option<Waker>,
    dropped: bool,
}

/// Holds the observation of the next flush. A peer can answer the warm request before its flush ends, and holding that
/// late one instead would leave the test waiting.
async fn hold_next_flush(tally: &Arc<Mutex<Tally>>) {
    let seen = tally.clone();
    pipe_wait("the warm request's flush ended", move || !relock(&seen).due).await;
    relock(tally).hold_flush = true;
}

fn release_flush(tally: &Arc<Mutex<Tally>>) {
    let waker = {
        let mut t = relock(tally);
        t.hold_flush = false;
        t.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// The bytes the adapter accepted, read without a guard that outlives the call: an assertion over this value
/// cannot poison the tally it was read from.
fn accepted_of(tally: &Arc<Mutex<Tally>>) -> usize {
    relock(tally).accepted
}

struct Counting {
    inner: ChildStdin,
    tally: Arc<Mutex<Tally>>,
}

impl AsyncWrite for Counting {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let ready = Pin::new(&mut self.inner).poll_write(cx, buf);
        let mut t = relock(&self.tally);
        t.write_attempts += 1;
        match &ready {
            Poll::Ready(Ok(n)) => {
                t.accepted += n;
                if *n > 0 {
                    t.due = true;
                }
            }
            Poll::Ready(Err(_)) => t.write_failed += 1,
            Poll::Pending => t.write_pending += 1,
        }
        ready
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let ready = Pin::new(&mut self.inner).poll_flush(cx);
        let mut t = relock(&self.tally);
        t.flush_attempts += 1;
        match ready {
            Poll::Ready(Ok(())) if t.hold_flush => {
                t.held += 1;
                t.due = false;
                t.waker = Some(cx.waker().clone());
                Poll::Pending
            }
            Poll::Ready(Ok(())) => {
                t.flushed += 1;
                t.due = false;
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => {
                t.flush_failed += 1;
                Poll::Ready(Err(e))
            }
            Poll::Pending => {
                t.pending += 1;
                Poll::Pending
            }
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Drop for Counting {
    fn drop(&mut self) {
        relock(&self.tally).dropped = true;
    }
}

/// The independent reader of one pipe, on a thread of its own: the bytes it took in order, and how it ended. It
/// reads only once released (the delayed read); a gated thread that is told to quit ends and drops its end, which
/// is how a blocked Gateway write learns the reader closed. A clean end is a zero-length read; a read error and
/// a capture that would pass the cap (nothing of that chunk is accepted) are separate, fatal outcomes.
#[derive(Default)]
struct Taking {
    bytes: Mutex<Vec<u8>>,
    go: AtomicBool,
    quit: AtomicBool,
    eof: AtomicBool,
    broke: AtomicBool,
    overflow: AtomicBool,
    thread: OnceLock<Owned>,
}

impl Threaded for Taking {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

impl Taking {
    fn start(mut reader: std::io::PipeReader, open: bool) -> Arc<Self> {
        let me = Arc::new(Self::default());
        me.go.store(open, Ordering::SeqCst);
        let state = me.clone();
        let owned = Owned::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                while !state.go.load(Ordering::SeqCst) {
                    if state.quit.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        state.eof.store(true, Ordering::SeqCst);
                        return;
                    }
                    Ok(n) => {
                        let mut bytes = state.bytes.lock().unwrap();
                        if bytes.len() + n > TAKING_CAP {
                            state.overflow.store(true, Ordering::SeqCst);
                            return;
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    Err(_) => {
                        state.broke.store(true, Ordering::SeqCst);
                        return;
                    }
                }
                if state.quit.load(Ordering::SeqCst) {
                    return;
                }
            }
        });
        let _ = me.thread.set(owned);
        let released = me.clone();
        register_release(move || {
            released.quit.store(true, Ordering::SeqCst);
            released.go.store(true, Ordering::SeqCst);
        });
        register_thread(me.clone());
        me
    }

    fn release(&self) {
        self.go.store(true, Ordering::SeqCst);
    }

    fn bytes(&self) -> Vec<u8> {
        self.bytes.lock().unwrap().clone()
    }

    /// The whole frames it took, the bytes they used and the bytes it took.
    fn frames(&self) -> (Vec<Value>, usize, usize) {
        let bytes = self.bytes();
        let (frames, used) = complete_frames(&bytes);
        (frames, used, bytes.len())
    }

    /// The whole newline-delimited JSON lines it took, the bytes they used and the bytes it took.
    fn lines(&self) -> (Vec<Value>, usize, usize) {
        let bytes = self.bytes();
        let (mut at, mut lines) = (0, Vec::new());
        while let Some(n) = bytes[at..].iter().position(|b| *b == b'\n') {
            lines.push(serde_json::from_slice(&bytes[at..at + n]).expect("a JSON line"));
            at += n + 1;
        }
        (lines, at, bytes.len())
    }

    /// Ended cleanly: a zero-length read, no read error, no overflow.
    fn clean(&self) -> bool {
        self.eof.load(Ordering::SeqCst)
            && !self.broke.load(Ordering::SeqCst)
            && !self.overflow.load(Ordering::SeqCst)
    }
}

/// Signals the reader to close on every exit; the supervisor observes its end (a destructor cannot wait while
/// the runtime that may have to drop the opposing endpoint stands still).
struct Release(Arc<Taking>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.quit.store(true, Ordering::SeqCst);
    }
}

fn kinds(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .map(|f| f["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The test's writer into the core's stdout, owned by a thread of its own with a queue: a test never blocks in a
/// pipe write, whatever the Gateway is doing. Closing the queue ends the thread and the pipe's writing end.
struct Feeder {
    queue: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    pushed: AtomicUsize,
    written: AtomicUsize,
    failed: AtomicBool,
    thread: OnceLock<Owned>,
}

impl Threaded for Feeder {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

impl Feeder {
    fn start(mut writer: std::io::PipeWriter) -> Arc<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let me = Arc::new(Self {
            queue: Mutex::new(Some(tx)),
            pushed: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
            thread: OnceLock::new(),
        });
        let state = me.clone();
        let owned = Owned::spawn(move || {
            for bytes in rx {
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    state.failed.store(true, Ordering::SeqCst);
                    return;
                }
                state.written.fetch_add(1, Ordering::SeqCst);
            }
        });
        let _ = me.thread.set(owned);
        let released = me.clone();
        register_release(move || released.close());
        register_thread(me.clone());
        me
    }

    /// Queues one frame; its ordinal.
    fn push(&self, frame: &Value) -> usize {
        let n = self.pushed.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(queue) = self.queue.lock().unwrap().as_ref() {
            let _ = queue.send(crate::pool::seam::frame(frame));
        }
        n
    }

    fn close(&self) {
        drop(relock(&self.queue).take());
    }
}

/// A core over real pipes: its stdin is read by [Taking], its stdout is written by [Feeder].
struct PipedCore {
    taking: Arc<Taking>,
    feeder: Arc<Feeder>,
    tally: Arc<Mutex<Tally>>,
    launch: Option<CoreLaunch>,
    _release: Release,
}

impl PipedCore {
    fn new(log: Log, reading: bool) -> Self {
        let (to_core_r, to_core_w) = std::io::pipe().expect("an anonymous pipe");
        let (from_core_r, from_core_w) = std::io::pipe().expect("an anonymous pipe");
        let (stdin, stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(to_core_w), OwnedHandle::from(from_core_r))
                .expect("the production wrapper");
        let tally = new_tally();
        let ends = Mutex::new(Some((
            stdout,
            Counting {
                inner: stdin,
                tally: tally.clone(),
            },
        )));
        let launch = CoreLaunch::Pipes(Box::new(move || {
            let (output, input) = ends
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| io::Error::other("one core"))?;
            Ok(supervised_core(
                Probe {
                    waits: Waits::Natural,
                    killed: false,
                    log: log.clone(),
                },
                Box::new(output),
                Box::new(input),
            ))
        }));
        let taking = Taking::start(to_core_r, reading);
        Self {
            feeder: Feeder::start(from_core_w),
            tally,
            launch: Some(launch),
            _release: Release(taking.clone()),
            taking,
        }
    }

    fn launch(&mut self) -> CoreLaunch {
        self.launch.take().expect("one launch")
    }

    fn tally(&self) -> Tally {
        self.tally.lock().unwrap().clone()
    }

    /// One frame written to the core's stdout, observed written by the feeder thread.
    async fn send(&self, frame: Value) {
        let n = self.feeder.push(&frame);
        let feeder = self.feeder.clone();
        pipe_wait("a core frame was written to its pipe", move || {
            feeder.written.load(Ordering::SeqCst) >= n || feeder.failed.load(Ordering::SeqCst)
        })
        .await;
        assert!(
            !self.feeder.failed.load(Ordering::SeqCst),
            "the core's stdout pipe closed under a frame"
        );
    }

    /// As [Self::send] for a core whose reader the Gateway may already have closed: queued, nothing asserted.
    fn send_lossy(&self, frame: Value) {
        self.feeder.push(&frame);
    }

    fn end_stdout(&self) {
        self.feeder.close();
    }

    /// The end of a cell on its regular path: both of the test's threads are observed finished, within the bound,
    /// and reclaimed. The reader is released first so a gated one drains to the end of the stream.
    async fn finish(&self) {
        self.feeder.close();
        self.taking.release();
        let (reader, feeder) = (self.taking.clone(), self.feeder.clone());
        pipe_wait("the independent reader thread finished", move || {
            reader.finished()
        })
        .await;
        pipe_wait("the feeder thread finished", move || feeder.finished()).await;
        assert!(
            self.taking.reclaim(Duration::ZERO) && self.feeder.reclaim(Duration::ZERO),
            "a fixture thread was reclaimed after its completion"
        );
    }
}

impl Drop for PipedCore {
    fn drop(&mut self) {
        self.feeder.close();
    }
}

#[derive(Clone, Copy, Debug)]
enum Pressure {
    /// Small frames, the reader reading: every effect is buffered, flushed and read.
    Buffered,
    /// A frame larger than the pipe, the reader gated: the whole frame is handed off, the flush is really pending,
    /// and a stop owes its cancel only after that flush.
    StopAtFlush,
    /// As above, then the delayed read is released with no stop: the flush completes and nothing else is owed.
    DelayedRead,
    /// The reader reads at once, but the OBSERVATION of the flush is held at a barrier: the reply is received and
    /// read independently before the flush is observed; a stop, the owed cancel's order, an admission refusal
    /// while unsettled and the positive restoration after settlement are checked around the barrier.
    HeldFlush,
    /// As StopAtFlush, then the reader closes: the flush fails.
    ReaderClosed,
}

/// The pool's one core and whether its writer is unsettled, as a condition to wait for.
fn writer_is(pool: &Arc<Pool>, unsettled: bool) -> impl Fn() -> bool + use<> {
    let pool = pool.clone();
    move || {
        let cores = pool.cores();
        cores.len() == 1 && cores[0].1 == unsettled
    }
}

fn again(pool: &Arc<Pool>, ds: &Arc<Downstream>, v2: bool, id: u64) -> Started {
    let env = Env {
        registration: relay_registration(v2),
        principal: principal_g(),
        downstream: ds.clone(),
        core: pool.clone(),
    };
    Box::pin(run(env, "1".into(), false, json!(id), Arc::default()))
}

type Started = Pin<Box<dyn Future<Output = CallToolResult> + Send>>;

/// Another run is not given to the core whose writer has not positively settled (S4 d): it asks for another core, which
/// this pool cannot start.
async fn refused_run(pool: &Arc<Pool>, ds: &Arc<Downstream>, label: &str, v2: bool) {
    let result = again(pool, ds, v2, 2).await;
    assert_eq!(
        code_of(&result).as_deref(),
        Some("VerificationFailed"),
        "{label}: refused while the writer is unsettled"
    );
}

/// After a positive settlement the next run is given to the same core and its run frame is read in full: the refusal was
/// not permanent.
async fn restored_run(
    pool: &Arc<Pool>,
    core: &PipedCore,
    ds: &Arc<Downstream>,
    label: &str,
    v2: bool,
) {
    pipe_wait("the writer settled positively", writer_is(pool, false)).await;
    let next = again(pool, ds, v2, 3);
    let task = Tracked::new(tokio::spawn(async move {
        let _ = next.await;
    }));
    let before = core.taking.frames().0.len();
    let reader = core.taking.clone();
    pipe_wait("the restored run frame was read", move || {
        reader.frames().0.len() > before
    })
    .await;
    let (frames, used, total) = core.taking.frames();
    assert_eq!(
        kinds(&frames)[before..],
        ["run"],
        "{label}: the restored run"
    );
    assert_eq!(frames[before]["run"], 1, "{label}: on the same core");
    assert_eq!(used, total, "{label}: no partial frame");
    core.send(started(1)).await;
    core.send(terminal(1)).await;
    assert_eq!(
        task.wait(PIPE_WAIT).await,
        Some(TaskEnd::Returned),
        "{label}: the restored run returned inside the bound, no panic"
    );
}

/// Every relay cell, per recipient generation (the Host-side stream pressure is the cell; the recipient's
/// generation changes what the production relay is waiting on, independently).
async fn pipe_relay_cell(pressure: Pressure) {
    for v2 in [false, true] {
        for modern in [false, true] {
            pipe_relay_cell_with(pressure, modern, v2).await;
        }
    }
}

/// The core's call frame: the v1 list permits any arguments (kept as the earlier cells had them); the exact v2
/// policy permits only the synthetic echo's one argument.
fn relay_call(v2: bool, id: u64) -> Value {
    if v2 {
        json!({"type": "tool_call", "run": 0, "call_id": id, "server_id": "synth",
            "tool_id": "echo", "arguments": {"message": "synthetic"}})
    } else {
        call(0, id)
    }
}

async fn pipe_relay_cell_with(pressure: Pressure, modern: bool, v2: bool) {
    let label = format!("{pressure:?} modern={modern} v2={v2}");
    let big = !matches!(pressure, Pressure::Buffered);
    let reading = !matches!(
        pressure,
        Pressure::StopAtFlush | Pressure::DelayedRead | Pressure::ReaderClosed
    );
    let text = if big { 64 * 1024 } else { 4 };
    let mut closed = Closed::start(matches!(pressure, Pressure::ReaderClosed)).await;
    super::SETTLED.with(|s| s.borrow_mut().clear());
    // The exact policy format runs the same physical path: the G profile with the run and the synthetic echo. The
    // recipient's large result is scripted; the request itself stays the small permitted one.
    let (ds, probe) = if v2 {
        let (launch, probe) =
            recipient_revision(Box::new(move |m| vec![reply_for(m, text)]), modern);
        let ds = Downstream::new(
            relay_registration(true),
            principal_g(),
            Arc::new(FakeJob(Ok(()))),
            launch,
        );
        (ds, probe)
    } else {
        downstream_revision(Box::new(move |m| vec![reply_for(m, text)]), modern)
    };
    own_result(&probe);
    let ds = Arc::new(ds);
    // The downstream is released on every exit of the cell, so a recipient blocked on its pipe ends.
    let _close = CloseOnDrop(ds.clone());
    warm(&ds).await;
    let log: Log = Arc::default();
    let mut core = PipedCore::new(log.clone(), reading);
    let pool = Arc::new(Pool::new(Closed::core(&closed, core.launch())));
    let env = Env {
        registration: relay_registration(v2),
        principal: principal_g(),
        downstream: ds.clone(),
        core: pool.clone(),
    };
    let ctl = Arc::new(RunCtl::default());
    let run_ctl = ctl.clone();
    let task = Tracked::new(tokio::spawn(async move {
        let _ = run(env, "1".into(), false, json!(1), run_ctl).await;
    }));
    let watching = log.clone();
    pipe_wait("the observer is watching the child", move || {
        count(&watching, "wait") >= 1
    })
    .await;
    core.send(hello()).await;
    let flushed = core.tally.clone();
    pipe_wait("the open frame was flushed by the real stdin", move || {
        flushed.lock().unwrap().flushed >= 1
    })
    .await;
    core.send(json!({"type": "ready"})).await;
    // The run frame went through the real stdin and its flush completed: the core may now start.
    let flushed = core.tally.clone();
    pipe_wait("the run frame was flushed by the real stdin", move || {
        flushed.lock().unwrap().flushed >= 2
    })
    .await;
    if matches!(pressure, Pressure::HeldFlush) {
        core.tally.lock().unwrap().hold_flush = true;
    }
    // Closed variant only: the run frame's flush was observed above, so the result frame is the first routed write.
    if let Some(closed) = closed.as_mut() {
        let (done, quit) = (core.taking.clone(), core.taking.clone());
        closed
            .hold(
                &core.tally,
                move || done.finished(),
                move || quit.quit.store(true, Ordering::SeqCst),
            )
            .await;
    }
    core.send(started(0)).await;
    core.send(relay_call(v2, 0)).await;
    let calls = probe.calls.clone();
    pipe_wait("the recipient has the call", move || {
        calls.load(Ordering::SeqCst) == 1
    })
    .await;
    match pressure {
        Pressure::Buffered => {
            let reader = core.taking.clone();
            pipe_wait("the result reached the independent reader", move || {
                reader.frames().0.len() == 3
            })
            .await;
            let (frames, used, total) = core.taking.frames();
            assert_eq!(kinds(&frames), ["open", "run", "tool_result"], "{label}");
            assert_eq!(used, total, "{label}: no partial frame");
            assert_eq!(frames[2]["call_id"], 0, "{label}");
            let flushed = core.tally.clone();
            pipe_wait("the result's flush completed", move || {
                flushed.lock().unwrap().flushed >= 3
            })
            .await;
            let t = core.tally();
            assert_eq!(
                t.accepted, total,
                "{label}: the positive offset equals the bytes the reader took"
            );
            assert!(
                t.write_attempts >= 3 && t.write_failed == 0 && t.flush_failed == 0,
                "{label}: attempts reached the adapter and none failed"
            );
            assert!(
                t.write_attempts > t.write_pending
                    && t.flush_attempts == t.flushed + t.pending + t.held + t.flush_failed,
                "{label}: the wrapper's own counts are consistent"
            );
            route_entry(Route::Tool, &ledger_seen(), &label);
        }
        Pressure::HeldFlush => {
            let reader = core.taking.clone();
            pipe_wait("the reader independently received the result", move || {
                reader.frames().0.len() == 3
            })
            .await;
            pipe_wait(
                "the writer waits at the held flush observation",
                writer_is(&pool, true),
            )
            .await;
            let flush = core.tally.clone();
            pipe_wait("the result's flush observation is held", move || {
                flush.lock().unwrap().held >= 1
            })
            .await;
            let (frames, used, total) = core.taking.frames();
            assert_eq!(kinds(&frames), ["open", "run", "tool_result"], "{label}");
            assert_eq!(used, total, "{label}: no partial frame");
            let held = core.tally();
            assert!(
                held.held >= 1 && held.flushed == 2,
                "{label}: the result's flush observation is held, only the earlier frames' were observed"
            );
            assert_eq!(
                held.accepted, total,
                "{label}: everything handed off was read before the flush was observed"
            );
            // The reply was received and its ledger entry made before this flush was observed.
            route_entry(Route::Tool, &ledger_seen(), &label);
            ctl.stop(Stop::User);
            let stopped = ctl.clone();
            pipe_wait("the stop was accepted", move || {
                stopped.stop.borrow().is_some()
            })
            .await;
            // Admission while the writer is unsettled (pending refusal).
            refused_run(&pool, &ds, &label, v2).await;
            // A negative window: no cancel is handed off while the flush observation is held. The positive
            // order is the release below.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(
                core.tally().accepted,
                held.accepted,
                "{label}: the owed cancel waits for the flush observation"
            );
            release_flush(&core.tally);
            let reader = core.taking.clone();
            pipe_wait("the cancel followed the flushed result", move || {
                reader.frames().0.len() == 4
            })
            .await;
            let (frames, used, total) = core.taking.frames();
            assert_eq!(
                kinds(&frames),
                ["open", "run", "tool_result", "cancel"],
                "{label}"
            );
            assert_eq!(frames[3]["reason"], "user", "{label}");
            assert_eq!(used, total, "{label}: no partial frame");
            assert_eq!(
                core.tally().accepted,
                total,
                "{label}: offset equals bytes read"
            );
            // Positive restoration after positive settlement, apart from the refusal above.
            restored_run(&pool, &core, &ds, &label, v2).await;
        }
        Pressure::StopAtFlush | Pressure::DelayedRead | Pressure::ReaderClosed => {
            let (parked, taken) = (writer_is(&pool, true), core.tally.clone());
            pipe_wait("the writer is parked in the real flush", move || {
                let t = taken.lock().unwrap();
                t.accepted > text && t.pending >= 1 && parked()
            })
            .await;
            let held = core.tally();
            assert!(
                held.pending >= 1 && held.flushed >= 2,
                "{label}: a real pending flush after the run frame's completed one"
            );
            assert!(
                held.write_attempts >= 3 && held.write_failed == 0,
                "{label}: the write attempts reached the adapter"
            );
            assert!(
                held.accepted > text,
                "{label}: the whole result frame was handed off"
            );
            assert_eq!(
                core.taking.bytes().len(),
                0,
                "{label}: the gated reader took nothing"
            );
            // The reply was received and its ledger entry made before this flush was observed.
            route_entry(Route::Tool, &ledger_seen(), &label);
            match pressure {
                Pressure::StopAtFlush => {
                    ctl.stop(Stop::User);
                    let stopped = ctl.clone();
                    pipe_wait("the stop was accepted", move || {
                        stopped.stop.borrow().is_some()
                    })
                    .await;
                    // A negative window: nothing more is handed off while the flush is pending. The positive
                    // release below is what shows the order.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    assert_eq!(
                        core.tally().accepted,
                        held.accepted,
                        "{label}: the owed cancel waits for the flush"
                    );
                    core.taking.release();
                    let reader = core.taking.clone();
                    pipe_wait("the cancel followed the flushed result", move || {
                        reader.frames().0.len() == 4
                    })
                    .await;
                    let (frames, used, total) = core.taking.frames();
                    assert_eq!(
                        kinds(&frames),
                        ["open", "run", "tool_result", "cancel"],
                        "{label}"
                    );
                    assert_eq!(frames[3]["reason"], "user", "{label}");
                    assert_eq!(used, total, "{label}: no partial frame");
                    assert_eq!(
                        core.tally().accepted,
                        total,
                        "{label}: the positive offset equals the bytes the reader took"
                    );
                }
                Pressure::DelayedRead => {
                    core.taking.release();
                    let reader = core.taking.clone();
                    pipe_wait("the delayed read took the result", move || {
                        reader.frames().0.len() == 3
                    })
                    .await;
                    pipe_wait(
                        "the flush completed and the writer went idle",
                        writer_is(&pool, false),
                    )
                    .await;
                    let (frames, used, total) = core.taking.frames();
                    assert_eq!(kinds(&frames), ["open", "run", "tool_result"], "{label}");
                    assert_eq!(used, total, "{label}: no partial frame");
                    assert_eq!(
                        core.tally().accepted,
                        total,
                        "{label}: the positive offset equals the bytes the reader took"
                    );
                }
                _ => {
                    if let Some(closed) = &closed {
                        let took_nothing = core.taking.bytes().is_empty();
                        closed.queued(&label, &core.tally, took_nothing).await;
                    }
                    core.taking.quit.store(true, Ordering::SeqCst);
                    if let Some(closed) = &closed {
                        closed.taking_closed(&label, &core.taking).await;
                    }
                    let failed = core.tally.clone();
                    pipe_wait("the writer observed the closed reader", move || {
                        let t = failed.lock().unwrap();
                        t.write_failed + t.flush_failed >= 1
                    })
                    .await;
                    let after = core.tally();
                    assert!(
                        after.write_failed + after.flush_failed >= 1,
                        "{label}: the adapter reported the failure"
                    );
                    core.send_lossy(relay_call(v2, 1));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    assert_eq!(
                        core.tally().accepted,
                        after.accepted,
                        "{label}: no later work was handed off"
                    );
                    assert_eq!(core.taking.bytes().len(), 0, "{label}");
                    // The channel is unusable: another run is never given to it. This is the
                    // refusal after a FAILED writer, apart from the one at a pending flush.
                    assert!(!writer_is(&pool, false)(), "{label}: never settled");
                    refused_run(&pool, &ds, &label, v2).await;
                }
            }
        }
    }
    if !matches!(pressure, Pressure::ReaderClosed) {
        pipe_wait("the writer settled positively", writer_is(&pool, false)).await;
    }
    // The core ends the run; the Gateway's stdin end closing is the reader's observable end of stream.
    core.send_lossy(terminal(0));
    log.lock().unwrap().push("exits");
    core.end_stdout();
    match task.wait(PIPE_WAIT).await {
        Some(TaskEnd::Returned) => {}
        Some(end) => panic!("{label}: the run task ended as {end:?}, not as a return"),
        None => panic!("{label}: the run did not end in the bound"),
    }
    if matches!(pressure, Pressure::ReaderClosed) {
        assert!(
            !writer_is(&pool, false)(),
            "{label}: a failed writer stays failed"
        );
        // The reader closed itself, so its end is not an end of stream; the feeder's queue closes.
        core.feeder.close();
        let reader = core.taking.clone();
        pipe_wait("the closed reader thread finished", move || {
            reader.finished()
        })
        .await;
    } else {
        core.finish().await;
        assert!(core.taking.clean(), "{label}: a clean end of the stream");
        let closed = core.tally.clone();
        pipe_wait("the Gateway released its end", move || {
            closed.lock().unwrap().dropped
        })
        .await;
    }
    let entries = ledger_seen().len();
    assert_eq!(entries, 1, "{label}: still the one entry");
    ds.shutdown().await;
    probe.settled().await;
    if let Some(closed) = &closed {
        closed.finish(&label).await;
    }
}

#[tokio::test]
async fn controls_b4_pipes_relay_buffered_effects_and_eof() {
    run_pipe_cell(pipe_relay_cell(Pressure::Buffered)).await;
}

#[tokio::test]
async fn controls_b4_pipes_relay_pending_flush_then_stop() {
    run_pipe_cell(pipe_relay_cell(Pressure::StopAtFlush)).await;
}

#[tokio::test]
async fn controls_b4_pipes_relay_delayed_read_completes_the_flush() {
    run_pipe_cell(pipe_relay_cell(Pressure::DelayedRead)).await;
}

#[tokio::test]
#[ignore = "held under B-4 (conformance 8.3.1)"]
async fn controls_b4_pipes_relay_reader_closed_at_pending_flush() {
    run_pipe_cell(pipe_relay_cell(Pressure::ReaderClosed)).await;
}

#[tokio::test]
async fn controls_b4_pipes_relay_held_flush_observation_stop_refusal_and_restoration() {
    run_pipe_cell(pipe_relay_cell(Pressure::HeldFlush)).await;
}

// ---- the production Host output over a real pipe

/// The H profile's registration of one policy format over the synthetic echo: the v1 list, or the exact v2 selection
/// that grants only the synthetic echo (its one permitted argument is the one the cells send).
fn h_registration(_v2: bool) -> Registration {
    // Interim (p4-server-registry task 1): both policy formats are the one registration now.
    Registration::listed(&[("synth", &["echo"])])
}

/// The Gateway's Host output through the production wrapper over a real pipe (the actual host_writer of the real
/// guard, the Gateway serve loop, the production answer): a 64 KiB answer larger than the Host reader takes, the
/// reader gated. The adapter underneath is the one the Gateway really uses; the offsets below are THAT adapter's.
/// Host input is in memory (a few bytes). The executable's own stdout is not observed here (its internal offsets
/// are not exposed): the executable tests in tests/authorization.rs observe only what the Host thread received.
/// One Host-output cell, per policy format, Host revision and recipient generation. A modern Host (2026-07-28)
/// sends only the request, with its per-request envelope; a legacy Host (2025-11-25) first completes the handshake
/// (initialize, its answer observed flushed, then the initialized notification) and sends the request without an
/// envelope. The legacy Host's answer to initialize is a small line whose flush completes although the Host reader
/// is gated, so the Host's input and the Gateway's output are accounted distinctly per revision (1 line in, 1 line
/// out for the modern Host; 3 lines in, 2 lines out for the legacy one). The request is always the small permitted
/// one: the large part is the recipient's scripted 64 KiB result, which the adapter hands off whole.
async fn host_pipe_cell(close: bool, v2: bool, legacy: bool, modern_peer: bool) {
    let label = format!("close={close} v2={v2} legacy_host={legacy} peer_modern={modern_peer}");
    let mut device = Closed::start(close).await;
    let (launch, probe) =
        recipient_revision(Box::new(|m| vec![reply_for(m, 64 * 1024)]), modern_peer);
    own_result(&probe);
    let registration = h_registration(v2);
    let principal = Principal { mode: Mode::H };
    let ds = Arc::new(Downstream::new(
        registration.clone(),
        principal,
        Arc::new(FakeJob(Ok(()))),
        launch,
    ));
    // The downstream is released on every exit of the cell, so a recipient blocked on its pipe ends.
    let _close = CloseOnDrop(ds.clone());
    let sink = crate::server::Sink::new(crate::record::Record::new(
        "session",
        Mode::H,
        crate::start::HintResult::Unverified,
        crate::record::JobResult::Ok,
    ));
    let (to_host_r, to_host_w) = std::io::pipe().expect("an anonymous pipe");
    let (idle_r, idle_w) = std::io::pipe().expect("an anonymous pipe");
    let (stdin, idle_out) =
        crate::spawn::wrap_real(OwnedHandle::from(to_host_w), OwnedHandle::from(idle_r))
            .expect("the production wrapper");
    let tally = new_tally();
    let output = Counting {
        inner: stdin,
        tally: tally.clone(),
    };
    let taking = Taking::start(to_host_r, false);
    let _release = Release(taking.clone());
    // The unused read half of the wrapper and its far end stay open until the cell ends.
    let _idle = (idle_out, idle_w);
    let (mut host_in, guard_in) = duplex(1 << 20);
    let answer = crate::server::guard_answer(principal, sink.clone());
    let exact = v2;
    let guard = match &device {
        Some(device) => HostGuard::for_policy(guard_in, device.wrap(output), answer, exact),
        None => HostGuard::for_policy(guard_in, output, answer, exact),
    };
    let handle = guard.handle.clone();
    let gateway = crate::server::Gateway::with_core(
        registration,
        principal,
        ds.clone(),
        sink,
        CoreLaunch::unavailable(),
    );
    let (serving, ended_by) = (gateway.clone(), handle.clone());
    let session = async move {
        let end = serving.clone().serve(guard).await;
        let _ = serving
            .end_run_by(ended_by.ended_at().unwrap_or_else(Instant::now))
            .await;
        end
    };
    // The Host's input lines, the Gateway's output lines and the id of the Host's call.
    let (input_lines, output_lines, call_id) = if legacy {
        (3usize, 2usize, 2u64)
    } else {
        (1, 1, 1)
    };
    let script = async {
        let mut sent = 0usize;
        if legacy {
            let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": crate::start::expected_client_name(Host::Codex),
                    "version": "1.0.0"}}});
            host_in
                .write_all(format!("{initialize}\n").as_bytes())
                .await
                .expect("an open Gateway input");
            sent += 1;
            // The Host continues only once the Gateway's answer was handed off and its flush completed (the
            // Host reader is gated: the small answer does not need it).
            let answered = tally.clone();
            pipe_wait("the initialize answer was flushed", move || {
                relock(&answered).flushed >= 1
            })
            .await;
            let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            host_in
                .write_all(format!("{initialized}\n").as_bytes())
                .await
                .expect("an open Gateway input");
            sent += 1;
        }
        // Closed variant only: the legacy handshake answer's flush was observed above (a modern Host has no earlier
        // Host write, its baseline is zero), so the answer line is the first routed write.
        if let Some(device) = device.as_mut() {
            let (done, quit) = (taking.clone(), taking.clone());
            device
                .hold(
                    &tally,
                    move || done.finished(),
                    move || quit.quit.store(true, Ordering::SeqCst),
                )
                .await;
        }
        ds.swept().await;
        probe.after_collection();
        let mut params = json!({
            "name": "synth__echo", "arguments": {"message": "synthetic"}});
        if !legacy {
            params["_meta"] = HostWire::meta();
        }
        let request =
            json!({"jsonrpc": "2.0", "id": call_id, "method": "tools/call", "params": params});
        host_in
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("an open Gateway input");
        sent += 1;
        assert_eq!(sent, input_lines, "{label}: the Host's input lines");
        let calls = probe.calls.clone();
        pipe_wait("the recipient has the call", move || {
            calls.load(Ordering::SeqCst) == 1
        })
        .await;
        // The recipient's own view of the negotiation: the generation the Gateway actually chose.
        assert_eq!(
            (
                probe.discovers.load(Ordering::SeqCst),
                probe.initializes.load(Ordering::SeqCst)
            ),
            if modern_peer { (1, 0) } else { (1, 1) },
            "{label}: the negotiated peer generation"
        );
        let pending = tally.clone();
        pipe_wait("the Host output is pending in the real flush", move || {
            let t = relock(&pending);
            t.accepted >= 64 * 1024 && t.pending >= 1
        })
        .await;
        let held = relock(&tally).clone();
        assert!(
            held.write_attempts >= 1 && held.flushed == u32::from(legacy) && held.write_failed == 0,
            "{label}: the whole answer was handed off; only the legacy handshake answer was flushed"
        );
        assert_eq!(
            taking.bytes().len(),
            0,
            "{label}: the gated Host read nothing"
        );
        if close {
            if let Some(device) = &device {
                device
                    .queued(&label, &tally, taking.bytes().is_empty())
                    .await;
            }
            taking.quit.store(true, Ordering::SeqCst);
            if let Some(device) = &device {
                device.taking_closed(&label, &taking).await;
            }
            let ended = handle.clone();
            pipe_wait("the session ended on the failed Host write", move || {
                ended.ended().is_some()
            })
            .await;
            let t = relock(&tally).clone();
            assert!(
                t.write_failed + t.flush_failed >= 1,
                "{label}: the adapter reported the failure"
            );
        } else {
            taking.release();
            let reader = taking.clone();
            pipe_wait("the Host took the whole answer line", move || {
                reader.lines().0.len() == output_lines
            })
            .await;
            let (lines, used, total) = taking.lines();
            if legacy {
                assert!(
                    lines[0]["id"] == 1 && lines[0].get("result").is_some(),
                    "{label}: the legacy Host's first line is the initialize answer"
                );
            }
            let answer = &lines[output_lines - 1];
            assert_eq!(answer["id"], call_id, "{label}: the answer to the call");
            assert!(
                answer.get("result").is_some() && total > 64 * 1024,
                "{label}: the whole 64 KiB answer"
            );
            assert_eq!(used, total, "{label}: no partial line");
            let done = tally.clone();
            pipe_wait("the flush completed", move || {
                relock(&done).flushed > u32::from(legacy)
            })
            .await;
            assert_eq!(
                accepted_of(&tally),
                total,
                "{label}: the offset equals the bytes the Host read"
            );
            // The Host's end of input ends the session.
            drop(host_in);
        }
    };
    let (end, ()) = tokio::join!(session, script);
    if close {
        assert_eq!(end, SessionEnd::WriteBlocked, "{label}");
    } else {
        assert_eq!(end, SessionEnd::Eof, "{label}");
        let reader = taking.clone();
        pipe_wait("the Host saw the end of the output", move || {
            reader.eof.load(Ordering::SeqCst)
        })
        .await;
        assert!(taking.clean(), "{label}: a clean end of the stream");
    }
    let closed = tally.clone();
    pipe_wait("the Gateway released the Host output", move || {
        relock(&closed).dropped
    })
    .await;
    let reader = taking.clone();
    pipe_wait("the Host reader thread finished", move || reader.finished()).await;
    ds.shutdown().await;
    probe.settled().await;
    if let Some(device) = &device {
        device.finish(&label).await;
    }
}

/// Every policy format, Host revision and recipient generation of one Host-output cell.
async fn host_pipe_cells(close: bool) {
    for v2 in [false, true] {
        for legacy in [false, true] {
            for modern_peer in [false, true] {
                host_pipe_cell(close, v2, legacy, modern_peer).await;
            }
        }
    }
}

#[tokio::test]
async fn controls_b4_pipes_host_output_pending_flush_then_delayed_read() {
    run_pipe_cell(host_pipe_cells(false)).await;
}

#[tokio::test]
#[ignore = "held under B-4 (conformance 8.3.1)"]
async fn controls_b4_pipes_host_output_reader_closed_at_pending_flush() {
    run_pipe_cell(host_pipe_cells(true)).await;
}

// ---- the synth connection over real pipes

/// How a peer's read loop ended, as the thread itself saw it. A panic is never here: it is the join outcome, which
/// the supervisor reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// A zero-length read: the Gateway's end of the pipe closed cleanly.
    Eof,
    /// A read error.
    ReadError,
    /// The test's explicit close, seen while the peer waited behind its gate.
    Quit,
    /// A line that is not JSON.
    Unparsable,
    /// A reply that could not be written or flushed.
    WriteFailed,
}

/// The scripted recipient on real pipes: a thread of its own reads lines and answers; after its first tools/list
/// answer it waits to be released (or told to quit) before reading again when it gates. It keeps every line it
/// parsed, counts the replies it itself finished writing, and keeps how its loop ended. A muted peer records a
/// call and does not answer it. Either generation: the 2026-07-28 peer answers server/discover and marks every
/// result complete, the 2025-11-25 peer refuses discover and answers initialize.
struct PipePeer {
    lines: Mutex<Vec<Value>>,
    waiting: AtomicBool,
    go: AtomicBool,
    quit: AtomicBool,
    mute: AtomicBool,
    /// Replies to a tools/call whose write and flush this thread completed.
    replied: AtomicUsize,
    /// The length (newline excluded) of the last such reply.
    reply_len: AtomicUsize,
    /// The bytes of every line the loop read (newline included): what a test compares with an adapter's handoff.
    received: AtomicUsize,
    /// The length of a fixed test-only transport prefix the loop consumes as raw bytes, outside MCP framing, once
    /// it is released and before it reads a line again; 0 for none.
    prefix_len: AtomicUsize,
    /// The bytes of that prefix it consumed, and whether they were exactly the fixed ones.
    prefix_taken: AtomicUsize,
    prefix_ok: AtomicBool,
    end: Mutex<Option<End>>,
    gates: bool,
    modern: bool,
    thread: OnceLock<Owned>,
}

impl Threaded for PipePeer {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

impl PipePeer {
    fn new(gates: bool) -> Arc<Self> {
        Self::generation(gates, false)
    }

    /// A peer of either generation, registered with the supervisor at creation: its gate and its close are
    /// released on every exit, and its thread, once the Gateway starts it, is observed finished.
    fn generation(gates: bool, modern: bool) -> Arc<Self> {
        let peer = Arc::new(Self {
            lines: Mutex::default(),
            waiting: AtomicBool::new(false),
            go: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            mute: AtomicBool::new(false),
            replied: AtomicUsize::new(0),
            reply_len: AtomicUsize::new(0),
            received: AtomicUsize::new(0),
            prefix_len: AtomicUsize::new(0),
            prefix_taken: AtomicUsize::new(0),
            prefix_ok: AtomicBool::new(false),
            end: Mutex::new(None),
            gates,
            modern,
            thread: OnceLock::new(),
        });
        let released = peer.clone();
        register_release(move || {
            released.quit.store(true, Ordering::SeqCst);
            released.go.store(true, Ordering::SeqCst);
        });
        register_thread(peer.clone());
        peer
    }

    /// The peer thread's whole loop; how it ended.
    fn serve(&self, to_peer_r: std::io::PipeReader, from_peer_w: std::io::PipeWriter) -> End {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(to_peer_r);
        let mut writer = from_peer_w;
        let mut gated = false;
        loop {
            if gated {
                while !self.go.load(Ordering::SeqCst) {
                    if self.quit.load(Ordering::SeqCst) {
                        return End::Quit;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                gated = false;
                // A fixed transport prefix, if the test loaded one, is taken whole through the same buffered reader
                // and checked before the next line, so the framing that follows starts at the right byte.
                let want = self.prefix_len.swap(0, Ordering::SeqCst);
                if want > 0 {
                    let mut taken = vec![0u8; want];
                    if reader.read_exact(&mut taken).is_err() {
                        return End::ReadError;
                    }
                    self.prefix_ok
                        .store(taken == prefill_bytes(), Ordering::SeqCst);
                    self.prefix_taken.store(want, Ordering::SeqCst);
                }
            }
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => return End::Eof,
                Err(_) => return End::ReadError,
                Ok(n) => {
                    self.received.fetch_add(n, Ordering::SeqCst);
                }
            }
            let Ok(m) = serde_json::from_str::<Value>(&line) else {
                return End::Unparsable;
            };
            self.lines.lock().unwrap().push(m.clone());
            let id = m["id"].clone();
            let mut call = false;
            let out = match m["method"].as_str() {
                Some("server/discover") if self.modern => Some(
                    json!({"jsonrpc": "2.0", "id": id, "result": {
                        "resultType": "complete",
                        "supportedVersions": ["2026-07-28", "2025-11-25"],
                        "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
                        "_meta": {"io.modelcontextprotocol/serverInfo":
                            {"name": "scripted", "version": "1"}}}})
                    .to_string(),
                ),
                Some("server/discover") => Some(
                    json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32601, "message": "Method not found"}})
                    .to_string(),
                ),
                Some("initialize") => Some(
                    json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "scripted", "version": "1"}}})
                    .to_string(),
                ),
                Some("tools/list") => {
                    gated = self.gates;
                    let mut result = json!({
                        "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]});
                    if self.modern {
                        result["resultType"] = json!("complete");
                        result["ttlMs"] = json!(0);
                        result["cacheScope"] = json!("private");
                    }
                    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
                }
                Some("tools/call") if self.mute.load(Ordering::SeqCst) => None,
                Some("tools/call") => {
                    call = true;
                    let mut v: Value = serde_json::from_str(&reply_for(&m, 4)).expect("a reply");
                    if self.modern {
                        v["result"]["resultType"] = json!("complete");
                    }
                    Some(v.to_string())
                }
                _ => None,
            };
            if let Some(out) = out {
                if writeln!(writer, "{out}")
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    return End::WriteFailed;
                }
                if call {
                    // The length first: the count is what a test waits on.
                    self.reply_len.store(out.len(), Ordering::SeqCst);
                    self.replied.fetch_add(1, Ordering::SeqCst);
                }
            }
            if gated {
                self.waiting.store(true, Ordering::SeqCst);
            }
        }
    }

    fn end(&self) -> Option<End> {
        *self.end.lock().unwrap()
    }

    fn lines(&self) -> Vec<Value> {
        self.lines.lock().unwrap().clone()
    }

    /// The thread has ended, and how: a loop's own end, never a panic (that is the join's).
    fn assert_end(&self, expected: End, label: &str) {
        assert!(self.finished(), "{label}: the peer thread finished");
        assert_eq!(
            self.end(),
            Some(expected),
            "{label}: how the peer's loop ended"
        );
        assert!(
            self.reclaim(Duration::ZERO),
            "{label}: the peer thread's join outcome is a clean return"
        );
    }
}

fn pipe_recipient(peer: Arc<PipePeer>, tally: Arc<Mutex<Tally>>) -> Launch {
    pipe_recipient_counted(peer, tally, Arc::default())
}

/// As [pipe_recipient], with an independent count of how often the connection was launched: a relaunch would be a
/// second call of this closure, whatever the Gateway's own counters say.
fn pipe_recipient_counted(
    peer: Arc<PipePeer>,
    tally: Arc<Mutex<Tally>>,
    launches: Arc<AtomicUsize>,
) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        launches.fetch_add(1, Ordering::SeqCst);
        let (to_peer_r, to_peer_w) = std::io::pipe()?;
        let (from_peer_r, from_peer_w) = std::io::pipe()?;
        let (stdin, stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(to_peer_w), OwnedHandle::from(from_peer_r))?;
        let state = peer.clone();
        let owned = Owned::spawn(move || {
            let end = state.serve(to_peer_r, from_peer_w);
            *state.end.lock().unwrap() = Some(end);
        });
        let _ = peer.thread.set(owned);
        Ok::<Pipes, io::Error>((
            Box::new(stdout),
            Box::new(Counting {
                inner: stdin,
                tally: tally.clone(),
            }),
        ))
    }))
}

/// The fixed bytes of the transport prefill: letters only, so they are never a newline or a JSON frame.
fn prefill_bytes() -> Vec<u8> {
    (0..PREFILL).map(|i| b'a' + (i % 26) as u8).collect()
}

/// The test's one-shot writer of the transport prefill, a thread of its own (the blocking pipe write stays off the
/// executor): it owns a duplicate of the launch pipe's writing end, writes [PREFILL] bytes once, counts what the
/// pipe accepted and closes the duplicate itself before it reports completion. Registered with the supervisor at
/// creation: a duplicate it never started is dropped on every exit, and its thread is observed finished and its
/// join outcome read like any other. A write blocked on a full pipe ends when the reader consumes or closes.
struct Prefill {
    writer: Mutex<Option<std::io::PipeWriter>>,
    /// Duplicates made at launch.
    offered: AtomicUsize,
    /// Bytes the pipe accepted from the prefill, as they were accepted.
    written: AtomicUsize,
    failed: AtomicBool,
    /// The duplicate was dropped (the thread's own last act on its pipe).
    closed: AtomicBool,
    thread: OnceLock<Owned>,
}

impl Threaded for Prefill {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

impl Prefill {
    fn new() -> Arc<Self> {
        let me = Arc::new(Self {
            writer: Mutex::new(None),
            offered: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            thread: OnceLock::new(),
        });
        let released = me.clone();
        register_release(move || drop(relock(&released.writer).take()));
        register_thread(me.clone());
        me
    }

    /// The launch hands over its duplicate, made before the production wrapper took the original.
    fn offer(&self, writer: std::io::PipeWriter) {
        self.offered.fetch_add(1, Ordering::SeqCst);
        *relock(&self.writer) = Some(writer);
    }

    /// Starts the one write; false if there is no duplicate to write through.
    fn start(self: &Arc<Self>) -> bool {
        let Some(mut writer) = relock(&self.writer).take() else {
            return false;
        };
        let state = self.clone();
        let owned = Owned::spawn(move || {
            let bytes = prefill_bytes();
            let mut at = 0;
            while at < bytes.len() {
                match writer.write(&bytes[at..]) {
                    Ok(n) if n > 0 => {
                        at += n;
                        state.written.store(at, Ordering::SeqCst);
                    }
                    _ => {
                        state.failed.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
            drop(writer);
            state.closed.store(true, Ordering::SeqCst);
        });
        let _ = self.thread.set(owned);
        true
    }
}

/// As [pipe_recipient_counted], with the launch's writing end duplicated for a [Prefill] before the production
/// wrapper takes the original. Nothing else differs: the wrapper, the adapter and the peer are the same.
fn pipe_recipient_prefilled(
    peer: Arc<PipePeer>,
    tally: Arc<Mutex<Tally>>,
    launches: Arc<AtomicUsize>,
    prefill: Arc<Prefill>,
) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        launches.fetch_add(1, Ordering::SeqCst);
        let (to_peer_r, to_peer_w) = std::io::pipe()?;
        let (from_peer_r, from_peer_w) = std::io::pipe()?;
        prefill.offer(to_peer_w.try_clone()?);
        let (stdin, stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(to_peer_w), OwnedHandle::from(from_peer_r))?;
        let state = peer.clone();
        let owned = Owned::spawn(move || {
            let end = state.serve(to_peer_r, from_peer_w);
            *state.end.lock().unwrap() = Some(end);
        });
        let _ = peer.thread.set(owned);
        Ok::<Pipes, io::Error>((
            Box::new(stdout),
            Box::new(Counting {
                inner: stdin,
                tally: tally.clone(),
            }),
        ))
    }))
}

/// The downstream of an H session over the synthetic echo, in one policy format.
fn synth_downstream(launch: Launch, v2: bool) -> Downstream {
    Downstream::new(
        h_registration(v2),
        Principal { mode: Mode::H },
        Arc::new(FakeJob(Ok(()))),
        launch,
    )
}

/// The scope deadline of an overlapping probe: its own parameter, the only time a probe is given.
const PROBE: Duration = Duration::from_millis(300);

/// One synth-boundary cell: the guard's writer over a real ChildStdin to a peer that is not reading, a line larger
/// than the pipe, then either the peer is released (the delayed read completes the call) or it closes (the call
/// fails and the peer never parsed the line). Per peer generation, independently.
async fn pipe_synth_cell(release: bool, modern: bool) {
    let label = format!("release={release} modern={modern}");
    let mut closed = Closed::start(!release).await;
    let peer = PipePeer::generation(true, modern);
    let tally = new_tally();
    // v1 only: the exact v2 policy permits the synthetic echo's one argument and nothing larger, so the 8 KiB line
    // that makes REAL pipe pressure below is refused there; see synth_held_before_acceptance for the v2 cell.
    let ds = Arc::new(synth_downstream(
        Closed::launch(&closed, pipe_recipient(peer.clone(), tally.clone())),
        false,
    ));
    let _close = CloseOnDrop(ds.clone());
    warm(&ds).await;
    let waiting = peer.clone();
    pipe_wait(
        "the peer answered the list and stopped reading",
        move || waiting.waiting.load(Ordering::SeqCst),
    )
    .await;
    if closed.is_some() {
        // Closed variant only: the negotiation writes are settled before the baseline, as in the v2 cell.
        let (owed, received_by) = (tally.clone(), peer.clone());
        pipe_wait(
            "every negotiation byte was received and its flush completed",
            move || {
                let t = relock(&owed);
                !t.due && t.accepted == received_by.received.load(Ordering::SeqCst)
            },
        )
        .await;
    }
    let parsed = peer.lines().len();
    let base = tally.lock().unwrap().clone();
    if let Some(closed) = closed.as_mut() {
        let (done, quit) = (peer.clone(), peer.clone());
        closed
            .hold(
                &tally,
                move || done.finished(),
                move || quit.quit.store(true, Ordering::SeqCst),
            )
            .await;
    }
    let scope = ds.begin(Instant::now() + Duration::from_secs(30));
    let target = echo_target();
    let mut params = echo_params();
    params.arguments = Some(
        json!({"message": "m".repeat(8192)})
            .as_object()
            .unwrap()
            .clone(),
    );
    let call = scope.call_tool(&target, params);
    let control = async {
        let held = tally.clone();
        let (before, pending) = (base.accepted, base.pending);
        pipe_wait(
            "the line was handed off with its flush really pending",
            move || {
                let t = held.lock().unwrap();
                t.accepted >= before + 8192 && t.pending > pending
            },
        )
        .await;
        assert_eq!(
            peer.lines().len(),
            parsed,
            "{label}: the peer parsed nothing yet"
        );
        if release {
            peer.go.store(true, Ordering::SeqCst);
        } else {
            // The negotiation was settled before the baseline, so the baseline's accepted is what the peer received.
            if let Some(closed) = &closed {
                let took_nothing = peer.received.load(Ordering::SeqCst) == base.accepted;
                closed.queued(&label, &tally, took_nothing).await;
            }
            peer.quit.store(true, Ordering::SeqCst);
            if let Some(closed) = &closed {
                closed
                    .peer_closed(&label, &peer, base.accepted, parsed)
                    .await;
            }
        }
    };
    let (result, ()) = tokio::join!(call, control);
    if release {
        // The call ends on the peer's reply; the writer observes the line's flush on its own task, so the tally is
        // copied only once that flush is counted (or the bound fails the cell).
        pipe_wait("the call's flush was observed", || {
            tally.lock().unwrap().flushed > base.flushed
        })
        .await;
    } else {
        pipe_wait("the adapter counted a write or flush failure", || {
            let t = tally.lock().unwrap();
            t.write_failed + t.flush_failed > base.write_failed + base.flush_failed
        })
        .await;
    }
    let lines = peer.lines();
    let t = tally.lock().unwrap().clone();
    assert!(
        t.write_attempts > base.write_attempts,
        "{label}: the write reached the adapter"
    );
    if release {
        assert!(
            result.is_ok(),
            "{label}: the delayed read completed the call"
        );
        let last = lines.last().expect("a parsed line");
        assert_eq!(last["method"], "tools/call", "{label}");
        assert_eq!(
            last["params"]["arguments"]["message"]
                .as_str()
                .map(str::len),
            Some(8192),
            "{label}: the whole line was parsed independently"
        );
        assert!(t.flushed > base.flushed, "{label}: the flush completed");
    } else {
        assert!(result.is_err(), "{label}: a closed reader fails the call");
        assert_eq!(
            lines.len(),
            parsed,
            "{label}: the closed peer parsed no further line"
        );
        assert!(
            t.write_failed + t.flush_failed > base.write_failed + base.flush_failed,
            "{label}: the adapter reported the failure"
        );
    }
    drop(scope);
    ds.shutdown().await;
    // The Gateway's ends are gone: the peer's blocking read ends and the thread is observed finished.
    let finished = peer.clone();
    pipe_wait("the peer thread finished", move || finished.finished()).await;
    // A released peer ends on the Gateway's clean close; a closed one ended by its own explicit close.
    peer.assert_end(if release { End::Eof } else { End::Quit }, &label);
    if let Some(closed) = &closed {
        closed.finish(&label).await;
    }
}

#[tokio::test]
async fn controls_b4_pipes_synth_delayed_read_completes() {
    run_pipe_cell(async {
        for modern in [false, true] {
            pipe_synth_cell(true, modern).await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "held under B-4 (conformance 8.3.1)"]
async fn controls_b4_pipes_synth_reader_closed_before_the_line_is_read() {
    run_pipe_cell(async {
        for modern in [false, true] {
            pipe_synth_cell(false, modern).await;
        }
    })
    .await;
}

// ---- the v2 synth connection under a bounded, preloaded transport load
//
// The exact v2 policy permits the synthetic echo's one small argument and nothing larger, so the 8 KiB line of
// [pipe_synth_cell] is refused there and the permitted request cannot fill a pipe by itself. These two cells load
// the SAME anonymous pipe out of band instead: one fixed, bounded prefill of [PREFILL] bytes through a duplicate of
// the pipe's writing end that is made before the production wrapper takes the original, then the real v2
// registration, the real production wrapper and the unchanged permitted echo_params. The size is a hypothesis
// (an anonymous pipe's default buffer), never a proof: what is observed is the order of events. The prefill is
// transport load only: no protocol parser of the Gateway sees it, the permitted request is not padded, and the
// peer consumes exactly those bytes at its byte layer, outside MCP framing, before it reads a line again.

/// The fixed size of the prefill, in bytes.
const PREFILL: usize = 4096;

/// The one short window of a NEGATIVE assertion in the pressure cells: for this long the real flush must stay
/// incomplete and the gated peer must read nothing. It proves only that; the pressure itself is the conjunction of
/// the positive observations around it, never this time alone.
const STALL: Duration = Duration::from_millis(250);

/// One v2 pressure cell per peer generation, independently: warm the connection and observe the negotiation
/// writes settled and the peer gated behind its list answer; load the pipe once with the fixed prefill and observe
/// the writer complete, close its duplicate and be reclaimed while the Gateway has moved nothing; then the real
/// permitted call. Its line is handed off with the flush really pending and the peer's byte layer, the Gateway's
/// counts and the flush are checked unchanged; only then the peer is released (it consumes exactly the prefill,
/// parses the one call and answers, and the flush completes) or closed while gated (the call fails with the
/// adapter's own failure and no call was parsed). An early successful flush is lost evidence, never a pass.
async fn pipe_synth_v2_pressure_cell(release: bool, modern: bool) {
    let label = format!("v2 release={release} modern={modern}");
    let mut closed = Closed::start(!release).await;
    let peer = PipePeer::generation(true, modern);
    let tally = new_tally();
    let launches = Arc::new(AtomicUsize::new(0));
    let prefill = Prefill::new();
    let ds = Arc::new(synth_downstream(
        Closed::launch(
            &closed,
            pipe_recipient_prefilled(
                peer.clone(),
                tally.clone(),
                launches.clone(),
                prefill.clone(),
            ),
        ),
        true,
    ));
    let _close = CloseOnDrop(ds.clone());
    warm(&ds).await;
    assert_eq!(
        launches.load(Ordering::SeqCst),
        1,
        "{label}: one independent start"
    );
    assert_eq!(
        prefill.offered.load(Ordering::SeqCst),
        1,
        "{label}: one duplicate, made before the wrapper took the original"
    );
    let waiting = peer.clone();
    pipe_wait(
        "the peer answered the list and stopped reading",
        move || waiting.waiting.load(Ordering::SeqCst),
    )
    .await;
    // The negotiation writes are settled: every byte handed off was independently received and no flush is owed,
    // so a flush seen completing later is the call's own.
    let (owed, received_by) = (tally.clone(), peer.clone());
    pipe_wait(
        "every negotiation byte was received and its flush completed",
        move || {
            let t = relock(&owed);
            !t.due && t.accepted == received_by.received.load(Ordering::SeqCst)
        },
    )
    .await;
    let base = relock(&tally).clone();
    let parsed = peer.lines().len();
    let received = peer.received.load(Ordering::SeqCst);
    assert_eq!(base.accepted, received, "{label}: the byte layers agree");
    // The one prefill, completed and closed before the real call: no overlap and no duplicate kept alive.
    peer.prefix_len.store(PREFILL, Ordering::SeqCst);
    assert!(prefill.start(), "{label}: the duplicate was available");
    let loading = prefill.clone();
    pipe_wait(
        "the prefill writer completed and closed its duplicate",
        move || loading.closed.load(Ordering::SeqCst),
    )
    .await;
    assert!(
        !prefill.failed.load(Ordering::SeqCst),
        "{label}: the prefill write did not fail"
    );
    assert_eq!(
        prefill.written.load(Ordering::SeqCst),
        PREFILL,
        "{label}: the pipe accepted exactly the fixed prefill"
    );
    let ended = prefill.clone();
    pipe_wait("the prefill thread finished", move || ended.finished()).await;
    assert!(
        prefill.reclaim(Duration::ZERO),
        "{label}: the prefill thread's join outcome is a clean return"
    );
    {
        let t = relock(&tally);
        assert_eq!(
            (t.accepted, t.write_attempts, t.due),
            (base.accepted, base.write_attempts, false),
            "{label}: the prefill went around the Gateway's adapter"
        );
    }
    assert_eq!(peer.lines().len(), parsed, "{label}: nothing was parsed");
    assert_eq!(
        peer.received.load(Ordering::SeqCst),
        received,
        "{label}: the gated peer read nothing"
    );
    assert_eq!(peer.prefix_taken.load(Ordering::SeqCst), 0, "{label}");
    // Closed variant only: the target's write is queued behind the held worker, so it executes only after the
    // reader's closure is observed; the earlier negotiation flush was observed complete above.
    if let Some(closed) = closed.as_mut() {
        let (done, quit) = (peer.clone(), peer.clone());
        closed
            .hold(
                &tally,
                move || done.finished(),
                move || quit.quit.store(true, Ordering::SeqCst),
            )
            .await;
    }
    // The real permitted call, unchanged.
    let scope = ds.begin(Instant::now() + Duration::from_secs(30));
    let target = echo_target();
    let call = scope.call_tool(&target, echo_params());
    let control = async {
        let (held, before) = (tally.clone(), base.clone());
        pipe_wait(
            "the line was handed off with its flush really pending",
            move || {
                let t = relock(&held);
                t.accepted > before.accepted && t.due && t.pending > before.pending
            },
        )
        .await;
        // A first Pending alone is only the scheduling of a blocking write: the flush must stay incomplete, with
        // the peer gated, through the whole window, and only the release or the close below may end that.
        tokio::time::sleep(STALL).await;
        let t = relock(&tally).clone();
        assert!(
            t.due && t.flushed == base.flushed && t.flush_failed == 0 && t.write_failed == 0,
            "{label}: pressure not established: the flush ended before the release"
        );
        assert_eq!(
            peer.lines().len(),
            parsed,
            "{label}: the peer parsed nothing yet"
        );
        assert_eq!(
            peer.received.load(Ordering::SeqCst),
            received,
            "{label}: the peer received none of the call"
        );
        assert_eq!(
            peer.prefix_taken.load(Ordering::SeqCst),
            0,
            "{label}: the prefill is not consumed yet"
        );
        assert!(
            !peer.finished() && peer.end().is_none(),
            "{label}: the peer is still gated"
        );
        if release {
            peer.go.store(true, Ordering::SeqCst);
        } else {
            if let Some(closed) = &closed {
                let took_nothing = peer.received.load(Ordering::SeqCst) == received;
                closed.queued(&label, &tally, took_nothing).await;
            }
            peer.quit.store(true, Ordering::SeqCst);
            let closing = peer.clone();
            pipe_wait("the gated peer closed its end", move || closing.finished()).await;
            assert_eq!(
                peer.end(),
                Some(End::Quit),
                "{label}: it closed while gated"
            );
            assert_eq!(peer.lines().len(), parsed, "{label}: no call was parsed");
            assert_eq!(
                peer.prefix_taken.load(Ordering::SeqCst),
                0,
                "{label}: the closed peer consumed none of the prefill"
            );
            if let Some(closed) = &closed {
                closed.peer_closed(&label, &peer, received, parsed).await;
            }
        }
    };
    let (result, ()) = tokio::join!(call, control);
    if release {
        assert!(
            result.is_ok(),
            "{label}: the delayed read completed the call"
        );
        let (ending, started) = (tally.clone(), base.clone());
        pipe_wait("the real flush completed after the release", move || {
            let t = relock(&ending);
            t.flushed > started.flushed && !t.due
        })
        .await;
        let t = relock(&tally).clone();
        assert!(
            t.write_attempts > base.write_attempts && t.accepted > base.accepted,
            "{label}: the write reached the adapter"
        );
        assert_eq!(
            t.write_failed + t.flush_failed,
            0,
            "{label}: no adapter failure"
        );
        assert_eq!(
            peer.received.load(Ordering::SeqCst),
            t.accepted,
            "{label}: every byte handed off was received"
        );
        assert_eq!(
            peer.prefix_taken.load(Ordering::SeqCst),
            PREFILL,
            "{label}: the prefill was consumed whole before the next line"
        );
        assert!(
            peer.prefix_ok.load(Ordering::SeqCst),
            "{label}: the consumed prefill was exactly the fixed bytes"
        );
        let lines = peer.lines();
        assert_eq!(lines.len(), parsed + 1, "{label}: one call, no replay");
        let last = lines.last().expect("a parsed line");
        assert_eq!(last["method"], "tools/call", "{label}");
        assert_eq!(last["params"]["name"], "echo", "{label}");
        assert_eq!(
            last["params"]["arguments"],
            json!({"message": "synthetic"}),
            "{label}: the permitted request, unpadded"
        );
        assert_eq!(
            ds.counters().cancelled.load(Ordering::Relaxed),
            0,
            "{label}: an answered call owes no cancel"
        );
    } else {
        assert!(result.is_err(), "{label}: a closed reader fails the call");
        pipe_wait("the adapter counted a write or flush failure", || {
            let t = relock(&tally);
            t.write_failed + t.flush_failed > base.write_failed + base.flush_failed
        })
        .await;
        let t = relock(&tally).clone();
        assert!(
            t.write_attempts > base.write_attempts && t.accepted > base.accepted,
            "{label}: the write reached the adapter"
        );
        assert!(
            t.write_failed + t.flush_failed > base.write_failed + base.flush_failed,
            "{label}: the adapter reported the failure"
        );
        assert_eq!(
            peer.lines().len(),
            parsed,
            "{label}: the closed peer parsed no call"
        );
        assert_eq!(
            peer.received.load(Ordering::SeqCst),
            received,
            "{label}: none of the call was received"
        );
    }
    drop(scope);
    ds.shutdown().await;
    let finished = peer.clone();
    pipe_wait("the peer thread finished", move || finished.finished()).await;
    // A released peer ends on the Gateway's clean close (no duplicate kept the pipe open); a closed one by its own close.
    peer.assert_end(if release { End::Eof } else { End::Quit }, &label);
    assert!(
        prefill.finished() && prefill.closed.load(Ordering::SeqCst),
        "{label}: the prefill actor is gone"
    );
    assert_eq!(launches.load(Ordering::SeqCst), 1, "{label}: no relaunch");
    if let Some(closed) = &closed {
        closed.finish(&label).await;
    }
}

#[tokio::test]
#[ignore = "held under B-4 (conformance 8.3.1)"]
async fn controls_b4_pipes_v2_synth_delayed_read() {
    run_pipe_cell(async {
        for modern in [false, true] {
            pipe_synth_v2_pressure_cell(true, modern).await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "held under B-4 (conformance 8.3.1)"]
async fn controls_b4_pipes_v2_synth_reader_closed() {
    run_pipe_cell(async {
        for modern in [false, true] {
            pipe_synth_v2_pressure_cell(false, modern).await;
        }
    })
    .await;
}

/// A peer that reads at once: it independently receives and parses the call and replies while the Gateway's flush
/// OBSERVATION is held at the barrier (the real flush completed inside the adapter). Before the barrier is
/// released, two independent observations are made: the peer's own acknowledgement that its reply was completely
/// written, and the guard's raw receipt of exactly that operation (the receipt bound to this call, its reply
/// length equal to the length the peer itself wrote), while the flush observation is still withheld; only then
/// the release, and the settlement is checked separately. The SDK's completion is not required to wait for the flush.
async fn synth_reply_before_flush(modern: bool, v2: bool) {
    let label = format!("modern={modern} v2={v2}");
    let peer = PipePeer::generation(false, modern);
    let tally = new_tally();
    let ds = Arc::new(synth_downstream(
        pipe_recipient(peer.clone(), tally.clone()),
        v2,
    ));
    let _close = CloseOnDrop(ds.clone());
    warm(&ds).await;
    let parsed = peer.lines().len();
    hold_next_flush(&tally).await;
    let base = relock(&tally).clone();
    let scope = ds.begin(Instant::now() + Duration::from_secs(30));
    let receipt = scope.relay();
    let target = echo_target();
    let call = scope.call_tool(&target, echo_params());
    let control = async {
        let seen = peer.clone();
        let held = tally.clone();
        pipe_wait(
            "the peer parsed the call while the flush observation is held",
            move || seen.lines().len() > parsed && held.lock().unwrap().held >= 1,
        )
        .await;
        let last = peer.lines().last().cloned().expect("a line");
        assert_eq!(
            last["method"], "tools/call",
            "{label}: the independent receipt"
        );
        // The peer's own acknowledgement of a completed reply write.
        let replying = peer.clone();
        pipe_wait("the peer completed its reply write", move || {
            replying.replied.load(Ordering::SeqCst) >= 1
        })
        .await;
        let written = peer.reply_len.load(Ordering::SeqCst);
        // The guard's raw receipt of exactly this operation, while the flush observation is still withheld.
        let bound = receipt.clone();
        pipe_wait(
            "the guard accepted the reply of exactly this operation",
            move || bound.reply().is_some(),
        )
        .await;
        assert_eq!(
            receipt.reply(),
            Some(Reply {
                error: false,
                bytes: written
            }),
            "{label}: the receipt matches the reply the peer wrote"
        );
        assert_eq!(receipt.state(), crate::result::RESPONSE_RECEIVED, "{label}");
        assert_eq!(
            scope.reply(),
            receipt.reply(),
            "{label}: the scope's view agrees"
        );
        let t = tally.lock().unwrap().clone();
        assert_eq!(
            t.flushed, base.flushed,
            "{label}: the flush observation is still withheld at the receipt"
        );
        assert!(
            t.accepted > base.accepted,
            "{label}: the line was handed off"
        );
        release_flush(&tally);
    };
    let (result, ()) = tokio::join!(call, control);
    assert!(
        result.is_ok(),
        "{label}: the call completed after the release"
    );
    // The release only wakes the held flush; its completion is polled separately, so wait for it before the snapshot.
    let flushed = tally.clone();
    let before = base.flushed;
    pipe_wait("the flush was observed after the release", move || {
        flushed.lock().unwrap().flushed > before
    })
    .await;
    assert!(
        tally.lock().unwrap().flushed > base.flushed,
        "{label}: the flush was observed after the release"
    );
    assert_eq!(
        ds.counters().cancelled.load(Ordering::Relaxed),
        0,
        "{label}: an answered call owes no cancel"
    );
    drop(scope);
    ds.shutdown().await;
    let finished = peer.clone();
    pipe_wait("the peer thread finished", move || finished.finished()).await;
    peer.assert_end(End::Eof, &label);
}

#[tokio::test]
async fn controls_b4_pipes_synth_reply_before_the_flush_is_observed() {
    run_pipe_cell(async {
        for v2 in [false, true] {
            for modern in [false, true] {
                synth_reply_before_flush(modern, v2).await;
            }
        }
    })
    .await;
}

/// The Gateway's own counts of what it sent: list, call, cancel, other, withheld.
fn sent_counts(ds: &Downstream) -> [u64; 5] {
    let c = ds.counters();
    [
        &c.tools_list,
        &c.tools_call,
        &c.cancelled,
        &c.other,
        &c.withheld,
    ]
    .map(|n| n.load(Ordering::Relaxed))
}

/// The legal small-request counterpart of [pipe_synth_cell] for BOTH policy formats. The exact (v2) policy permits
/// the synthetic echo's one argument and nothing larger, so a v2 request cannot be inflated to the 8 KiB line that
/// makes real pipe pressure there, and no grant or padding is added to make it: the physical-pressure cell stays v1
/// only and its v2 counterpart is not produced (BLOCKED, not inferred). This cell is a DIFFERENT observation
/// class: the small line sits whole in the pipe and its flush really completes inside the adapter, while the
/// wrapper holds the OBSERVATION of that flush at a barrier. The peer is gated, so the observation is held BEFORE
/// the peer accepts the line (it parsed and answered nothing, the guard has no receipt); the peer is then
/// released and accepts (parses and answers) while the observation is still held; only then the barrier is
/// released and the settlement is checked. No OS buffer pressure is claimed.
async fn synth_held_before_acceptance(modern: bool, v2: bool) {
    let label = format!("modern={modern} v2={v2}");
    let peer = PipePeer::generation(true, modern);
    let tally = new_tally();
    let ds = Arc::new(synth_downstream(
        pipe_recipient(peer.clone(), tally.clone()),
        v2,
    ));
    let _close = CloseOnDrop(ds.clone());
    warm(&ds).await;
    let waiting = peer.clone();
    pipe_wait(
        "the peer answered the list and stopped reading",
        move || waiting.waiting.load(Ordering::SeqCst),
    )
    .await;
    let parsed = peer.lines().len();
    hold_next_flush(&tally).await;
    let base = relock(&tally).clone();
    let scope = ds.begin(Instant::now() + Duration::from_secs(30));
    let receipt = scope.relay();
    let target = echo_target();
    let call = scope.call_tool(&target, echo_params());
    let control = async {
        let held = tally.clone();
        let before = base.accepted;
        pipe_wait(
            "the line was handed off and its flush observation is held",
            move || {
                let t = relock(&held);
                t.accepted > before && t.held >= 1
            },
        )
        .await;
        assert_eq!(
            peer.lines().len(),
            parsed,
            "{label}: the gated peer has not accepted the line"
        );
        assert_eq!(
            peer.replied.load(Ordering::SeqCst),
            0,
            "{label}: no reply was written"
        );
        assert!(
            receipt.reply().is_none(),
            "{label}: the guard has no reply receipt yet"
        );
        assert_eq!(
            relock(&tally).flushed,
            base.flushed,
            "{label}: the flush observation is withheld"
        );
        // The peer accepts now: it parses the call and completes its reply, still before the observation.
        peer.go.store(true, Ordering::SeqCst);
        let seen = peer.clone();
        pipe_wait("the peer accepted the line", move || {
            seen.lines().len() > parsed
        })
        .await;
        assert_eq!(
            peer.lines().last().expect("a line")["method"],
            "tools/call",
            "{label}: the line the peer accepted"
        );
        let replying = peer.clone();
        pipe_wait("the peer completed its reply write", move || {
            replying.replied.load(Ordering::SeqCst) >= 1
        })
        .await;
        let written = peer.reply_len.load(Ordering::SeqCst);
        let bound = receipt.clone();
        pipe_wait(
            "the guard accepted the reply of exactly this operation",
            move || bound.reply().is_some(),
        )
        .await;
        assert_eq!(
            receipt.reply(),
            Some(Reply {
                error: false,
                bytes: written
            }),
            "{label}: the receipt matches the reply the peer wrote"
        );
        assert_eq!(
            relock(&tally).flushed,
            base.flushed,
            "{label}: the observation is still withheld after the peer accepted"
        );
        release_flush(&tally);
    };
    let (result, ()) = tokio::join!(call, control);
    assert!(
        result.is_ok(),
        "{label}: the call completed after the release"
    );
    // The release only wakes the held flush; its completion is polled separately, so wait for it before the snapshot.
    let flushed = tally.clone();
    let before = base.flushed;
    pipe_wait("the flush was observed after the release", move || {
        relock(&flushed).flushed > before
    })
    .await;
    assert!(
        relock(&tally).flushed > base.flushed,
        "{label}: the flush was observed after the release"
    );
    assert_eq!(
        ds.counters().cancelled.load(Ordering::Relaxed),
        0,
        "{label}: an answered call owes no cancel"
    );
    drop(scope);
    ds.shutdown().await;
    let finished = peer.clone();
    pipe_wait("the peer thread finished", move || finished.finished()).await;
    peer.assert_end(End::Eof, &label);
    let methods: Vec<String> = peer.lines()[parsed..]
        .iter()
        .map(|l| l["method"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(methods, ["tools/call"], "{label}: one call, no replay");
}

#[tokio::test]
async fn controls_b4_pipes_synth_held_flush_before_peer_acceptance() {
    run_pipe_cell(async {
        for v2 in [false, true] {
            for modern in [false, true] {
                synth_held_before_acceptance(modern, v2).await;
            }
        }
    })
    .await;
}

/// A line the peer fully received, no reply, and the call's owner lost (the Host cancelled) while the flush
/// observation is held. Production windows decide every expectation: the lost call's one cancellation is owed
/// once the flush is observed, inside WRITE_DEADLINE of the loss; overlapping work is not handed off meanwhile
/// (its zero-handoff line is discarded at its own deadline). In the window the release settles it: exactly one
/// notifications/cancelled follows the call at the peer, the bytes handed off are exactly the call and that
/// cancel, nothing is replayed, and a later permitted call is served on the same connection. Past the window the
/// transport closes (WriteStalled) and no cancel and no replay ever reaches the peer.
async fn synth_stop_cell(modern: bool, in_window: bool, v2: bool) {
    let label = format!("modern={modern} in_window={in_window} v2={v2}");
    let peer = PipePeer::generation(false, modern);
    peer.mute.store(true, Ordering::SeqCst);
    let tally = new_tally();
    let launches = Arc::new(AtomicUsize::new(0));
    let ds = Arc::new(synth_downstream(
        pipe_recipient_counted(peer.clone(), tally.clone(), launches.clone()),
        v2,
    ));
    let _close = CloseOnDrop(ds.clone());
    warm(&ds).await;
    let parsed = peer.lines().len();
    hold_next_flush(&tally).await;
    let scope = ds.begin(Instant::now() + Duration::from_secs(30));
    let receipt = scope.relay();
    let target = echo_target();
    let (drop_call, dropped) = tokio::sync::oneshot::channel::<()>();
    let call = async {
        tokio::select! {
            result = scope.call_tool(&target, echo_params()) => Some(result),
            _ = dropped => None,
        }
    };
    let control = async {
        let seen = peer.clone();
        let held = tally.clone();
        pipe_wait(
            "the peer parsed the whole call while the flush observation is held",
            move || seen.lines().len() > parsed && held.lock().unwrap().held >= 1,
        )
        .await;
        let handed = tally.lock().unwrap().accepted;
        let id = peer.lines().last().expect("a line")["id"].clone();
        assert_eq!(
            peer.lines().last().unwrap()["method"],
            "tools/call",
            "{label}"
        );
        assert!(
            receipt.started() && receipt.reply().is_none(),
            "{label}: sent, no reply receipt"
        );
        assert_eq!(receipt.state(), crate::result::OUTCOME_UNKNOWN, "{label}");
        assert_eq!(
            peer.replied.load(Ordering::SeqCst),
            0,
            "{label}: no reply was written"
        );
        // The stop: the Host's cancellation, then the call's future is dropped as the handler's would be.
        assert_eq!(scope.abandon(), crate::result::OUTCOME_UNKNOWN, "{label}");
        drop_call.send(()).ok();
        // Overlapping work while the earlier operation is unsettled: nothing is handed off for it.
        let other = ds.begin(Instant::now() + PROBE);
        let probe = other.relay();
        let refused = other.call_tool(&target, echo_params()).await;
        assert!(
            refused.is_err(),
            "{label}: overlapping work does not complete"
        );
        assert!(
            !probe.started() && probe.state() == crate::result::NOT_DISPATCHED,
            "{label}: the overlapping call was never dispatched"
        );
        drop(other);
        assert_eq!(
            peer.lines().len(),
            parsed + 1,
            "{label}: nothing further reached the peer"
        );
        assert_eq!(
            accepted_of(&tally),
            handed,
            "{label}: no byte was handed off behind the unobserved flush"
        );
        let c = ds.counters();
        assert_eq!(
            [&c.tools_call, &c.cancelled].map(|n| n.load(Ordering::Relaxed)),
            [1, 0],
            "{label}: one call sent, the owed cancel not yet written"
        );
        if in_window {
            release_flush(&tally);
            let cancelled = peer.clone();
            pipe_wait("the peer received the one owed cancel", move || {
                cancelled.lines().len() >= parsed + 2
            })
            .await;
            let lines = peer.lines();
            assert_eq!(
                lines[parsed]["method"], "tools/call",
                "{label}: the call first"
            );
            assert_eq!(
                lines[parsed + 1]["method"],
                "notifications/cancelled",
                "{label}: the cancel after it"
            );
            assert_eq!(
                lines[parsed + 1]["params"]["requestId"],
                id,
                "{label}: for that call"
            );
            let mut expected = format!(
                r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
            )
            .into_bytes();
            expected.push(b'\n');
            assert_eq!(
                accepted_of(&tally),
                handed + expected.len(),
                "{label}: the bytes handed off are the call and exactly one cancel"
            );
            assert_eq!(
                [&c.tools_call, &c.cancelled].map(|n| n.load(Ordering::Relaxed)),
                [1, 1],
                "{label}: one call, one cancel"
            );
            assert_eq!(ds.closed(), None, "{label}: the connection stays usable");
        } else {
            pipe_wait("the window ended and the transport closed", || {
                ds.closed() == Some(SynthClose::WriteStalled)
            })
            .await;
            release_flush(&tally);
            assert_eq!(
                accepted_of(&tally),
                handed,
                "{label}: no byte beyond the one call line was handed off"
            );
            // The closed binding stays closed: one real, authorized request in a new scope is refused with the
            // fixed ServerUnavailable / not_dispatched. Nothing is started, launched, sent, written or read for
            // it, nothing is replayed and no second peer exists. What the Gateway counts (starts, sends) and what
            // the fixture counts on its own (launches, the peer's lines, the adapter's polls and bytes) are both
            // compared, so a relaunch could not hide behind either one.
            let before = (
                ds.synth_starts(),
                launches.load(Ordering::SeqCst),
                peer.lines().len(),
                relock(&tally).clone(),
                sent_counts(&ds),
            );
            let again = ds.begin(Instant::now() + Duration::from_secs(5));
            let receipt = again.relay();
            let refused = again.call_tool(&target, echo_params()).await;
            let error = refused.err();
            assert_eq!(
                error.as_ref().map(|e| (e.code(), e.call_state())),
                Some(("ServerUnavailable", "not_dispatched")),
                "{label}: a request on the closed binding is refused with the fixed outcome"
            );
            assert!(
                !receipt.started() && receipt.state() == crate::result::NOT_DISPATCHED,
                "{label}: the refused request was never dispatched"
            );
            drop(again);
            assert_eq!(
                ds.closed(),
                Some(SynthClose::WriteStalled),
                "{label}: the binding stays closed for the same reason"
            );
            let after = relock(&tally).clone();
            assert_eq!(
                (
                    ds.synth_starts(),
                    launches.load(Ordering::SeqCst),
                    peer.lines().len(),
                    sent_counts(&ds),
                ),
                (before.0, before.1, before.2, before.4),
                "{label}: no start, launch, peer line or counted send for the refused request"
            );
            assert_eq!(
                (
                    after.accepted,
                    after.write_attempts,
                    after.flush_attempts,
                    after.dropped,
                ),
                (
                    before.3.accepted,
                    before.3.write_attempts,
                    before.3.flush_attempts,
                    before.3.dropped,
                ),
                "{label}: the adapter saw no further poll or byte"
            );
            assert_eq!(
                launches.load(Ordering::SeqCst),
                1,
                "{label}: the one peer ever launched is the first one"
            );
        }
    };
    let (result, ()) = tokio::join!(call, control);
    assert!(
        result.is_none(),
        "{label}: the stopped call did not complete"
    );
    if in_window {
        // Settled: a later permitted call is served on the same connection and answered.
        peer.mute.store(false, Ordering::SeqCst);
        let next = ds.begin(Instant::now() + Duration::from_secs(30));
        let served = next.call_tool(&target, echo_params()).await;
        assert!(
            served.is_ok(),
            "{label}: a permitted call after the settlement"
        );
        assert_eq!(peer.replied.load(Ordering::SeqCst), 1, "{label}");
        drop(next);
    }
    drop(scope);
    ds.shutdown().await;
    let finished = peer.clone();
    pipe_wait("the peer thread finished", move || finished.finished()).await;
    // The stream is complete now: everything the Gateway ever wrote was read before the clean end.
    peer.assert_end(End::Eof, &label);
    let lines = peer.lines();
    let methods: Vec<&str> = lines[parsed..]
        .iter()
        .map(|l| l["method"].as_str().unwrap_or_default())
        .collect();
    if in_window {
        assert_eq!(
            methods,
            ["tools/call", "notifications/cancelled", "tools/call"],
            "{label}: the call, its one cancel, then the later call; no replay"
        );
    } else {
        assert_eq!(
            methods,
            ["tools/call"],
            "{label}: past the window no cancel and no replay reached the peer"
        );
    }
}

#[tokio::test]
async fn controls_b4_pipes_synth_stop_at_held_flush_orders_the_one_cancel() {
    run_pipe_cell(async {
        for v2 in [false, true] {
            for modern in [false, true] {
                synth_stop_cell(modern, true, v2).await;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn controls_b4_pipes_synth_stop_past_the_window_closes_without_replay() {
    run_pipe_cell(async {
        for v2 in [false, true] {
            for modern in [false, true] {
                synth_stop_cell(modern, false, v2).await;
            }
        }
    })
    .await;
}

/// The supervisor itself, deterministically and without any OS failure: a synthetic panic inside a cell body after
/// each stage of its setup (a gated reader alone; a whole piped core; a peer never started) is a join result,
/// and every actor created so far is released, observed finished and joined cleanly by the supervisor, with the
/// runtime running.
#[tokio::test]
async fn controls_b4_pipes_supervisor_settles_a_failed_cell() {
    for stage in 0..3u8 {
        let kept: Arc<Mutex<Vec<Arc<dyn Threaded>>>> = Arc::default();
        let shared = kept.clone();
        let outcome = observe_pipe_cell(async move {
            let (reader, _writer) = std::io::pipe().expect("an anonymous pipe");
            shared.lock().unwrap().push(Taking::start(reader, false));
            if stage == 0 {
                panic!("synthetic cell failure");
            }
            if stage == 1 {
                let log: Log = Arc::default();
                let core = PipedCore::new(log, false);
                shared.lock().unwrap().push(core.taking.clone());
                shared.lock().unwrap().push(core.feeder.clone());
                panic!("synthetic cell failure");
            }
            shared.lock().unwrap().push(PipePeer::new(true));
            panic!("synthetic cell failure");
        })
        .await;
        assert!(
            outcome.panic.is_some(),
            "stage {stage}: the body's failure is carried"
        );
        assert!(
            outcome.settled,
            "stage {stage}: every actor was observed settled"
        );
        for thread in kept.lock().unwrap().iter() {
            assert!(thread.finished(), "stage {stage}: an actor finished");
            assert!(
                thread.reclaim(Duration::ZERO),
                "stage {stage}: joined cleanly"
            );
        }
    }
}

fn payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default()
}

/// A thread of the supervisor's own controls: it runs a body that the test scripts (no OS, no external input).
struct Scripted {
    thread: OnceLock<Owned>,
}

impl Threaded for Scripted {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

fn scripted(body: impl FnOnce() + Send + 'static) -> Arc<Scripted> {
    let me = Arc::new(Scripted {
        thread: OnceLock::new(),
    });
    let _ = me.thread.set(Owned::spawn(body));
    register_thread(me.clone());
    me
}

/// A failed assertion that holds the tally's lock poisons it. The cleanup must still release the held flush
/// observation (a poisoned lock is recovered to release an owned resource, never to report success), a release that
/// itself panics is isolated and counted while every later release still runs, and the first failure, the body's own
/// failed assertion, is what the cell propagates. Deterministic: no OS failure, no external input.
#[tokio::test]
async fn controls_b4_pipes_supervisor_survives_a_poisoned_tally_and_a_failed_release() {
    let kept: Arc<Mutex<Vec<Arc<Mutex<Tally>>>>> = Arc::default();
    let later = Rc::new(std::cell::Cell::new(false));
    let (shared, flag) = (kept.clone(), later.clone());
    let outcome = observe_pipe_cell(async move {
        let tally = new_tally();
        shared.lock().unwrap().push(tally.clone());
        // Registered after the tally's release and before one that must still run.
        register_release(|| panic!("synthetic release failure"));
        register_release(move || flag.set(true));
        relock(&tally).hold_flush = true;
        assert_eq!(
            tally.lock().unwrap().accepted,
            1,
            "synthetic failed assertion under the lock"
        );
    })
    .await;
    let payload = outcome
        .panic
        .as_ref()
        .expect("the body's failure is carried");
    assert!(
        payload_text(payload.as_ref()).contains("synthetic failed assertion under the lock"),
        "the first failure is the body's own assertion, not a cleanup failure"
    );
    let tally = kept.lock().unwrap()[0].clone();
    assert!(
        tally.is_poisoned(),
        "the failed assertion poisoned the tally"
    );
    assert!(
        !relock(&tally).hold_flush,
        "the held flush observation was released although the lock was poisoned"
    );
    assert!(later.get(), "a release after the failed one still ran");
    assert_eq!(
        outcome.ledger,
        Ledger {
            releases_failed: 1,
            ..Ledger::default()
        },
        "the failed release is reported, nothing else"
    );
    assert!(
        !outcome.settled,
        "a failed release is not a clean settlement"
    );
}

/// Every task's own join result is read and classified: returned, aborted on purpose, panicked (an ordinary task and
/// a finishing one alike), cancelled by nobody, and still unfinished at the bound (reported, then aborted, never
/// silently detached). Only the first two are clean. Deterministic: no OS failure.
#[tokio::test]
async fn controls_b4_pipes_supervisor_reads_every_task_result() {
    let cases: [(u8, Ledger, bool); 7] = [
        (0, Ledger::default(), true),
        (
            1,
            Ledger {
                tasks_aborted: 1,
                ..Ledger::default()
            },
            true,
        ),
        (
            2,
            Ledger {
                tasks_panicked: 1,
                ..Ledger::default()
            },
            false,
        ),
        (
            3,
            Ledger {
                tasks_panicked: 1,
                ..Ledger::default()
            },
            false,
        ),
        (4, Ledger::default(), true),
        (
            5,
            Ledger {
                tasks_unfinished: 1,
                ..Ledger::default()
            },
            false,
        ),
        (
            6,
            Ledger {
                tasks_unexpected: 1,
                ..Ledger::default()
            },
            false,
        ),
    ];
    for (case, expected, clean) in cases {
        let body = async move {
            match case {
                // Returns, and the body reads that through the supervisor's one reader of the handle.
                0 => {
                    let task = Tracked::new(tokio::spawn(async {}));
                    assert_eq!(task.wait(PIPE_WAIT).await, Some(TaskEnd::Returned));
                }
                // Never ends by itself: the supervisor aborts it on purpose when the body is done.
                1 => {
                    let _ = Tracked::new(tokio::spawn(std::future::pending::<()>()));
                }
                // Panics; the body reads the panic as a panic, not as an abort.
                2 => {
                    let task = Tracked::new(tokio::spawn(async { panic!("synthetic task panic") }));
                    assert_eq!(task.wait(PIPE_WAIT).await, Some(TaskEnd::Panicked));
                }
                // A finishing task (the shutdown kind: waited for, never aborted) that panics.
                3 => {
                    TaskSlot::track(
                        tokio::spawn(async { panic!("synthetic shutdown panic") }),
                        false,
                    );
                }
                4 => {
                    TaskSlot::track(tokio::spawn(async {}), false);
                }
                // A finishing task that never ends is not aborted before the bound.
                5 => {
                    TaskSlot::track(tokio::spawn(std::future::pending::<()>()), false);
                }
                // Cancelled by something that is not the fixture: lost evidence, not an abort on purpose.
                _ => {
                    let handle = tokio::spawn(std::future::pending::<()>());
                    let outside = handle.abort_handle();
                    // Not abortable by the supervisor, so nothing of the fixture can have cancelled it.
                    TaskSlot::track(handle, false);
                    outside.abort();
                }
            }
        };
        let bound = if case == 5 {
            Duration::from_millis(150)
        } else {
            SETTLE_WAIT
        };
        let outcome = observe_pipe_cell_within(body, bound).await;
        assert!(
            outcome.panic.is_none(),
            "case {case}: the body did not fail"
        );
        assert_eq!(outcome.ledger, expected, "case {case}: what was read");
        assert_eq!(outcome.settled, clean, "case {case}: settled only if clean");
    }
}

/// The thread side of the ledger: a thread that panics is a join result and neither a clean end nor an intentional
/// one; a thread that ends on its release is clean; a thread that is never released is detached at the bound,
/// reported as unobserved (and then freed by the test); and the body's own failure stays the propagated first one
/// next to a thread panic and a task panic. Deterministic: no OS failure.
#[tokio::test]
async fn controls_b4_pipes_supervisor_reads_every_thread_result() {
    // A thread that panics.
    let outcome = observe_pipe_cell(async {
        scripted(|| panic!("synthetic thread panic"));
    })
    .await;
    assert!(outcome.panic.is_none());
    assert_eq!(
        outcome.ledger,
        Ledger {
            threads_panicked: 1,
            ..Ledger::default()
        },
        "a thread panic is read from its join"
    );
    assert!(!outcome.settled);
    // A thread that ends on its release.
    let outcome = observe_pipe_cell(async {
        let go = Arc::new(AtomicBool::new(false));
        let waiting = go.clone();
        scripted(move || {
            while !waiting.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        register_release(move || go.store(true, Ordering::SeqCst));
    })
    .await;
    assert_eq!(
        outcome.ledger,
        Ledger::default(),
        "released and joined cleanly"
    );
    assert!(outcome.settled);
    // A thread that is never released: detached at the bound, reported, then freed.
    let stop = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let (waiting, flag) = (stop.clone(), ended.clone());
    let outcome = observe_pipe_cell_within(
        async move {
            scripted(move || {
                while !waiting.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                flag.store(true, Ordering::SeqCst);
            });
        },
        Duration::from_millis(150),
    )
    .await;
    stop.store(true, Ordering::SeqCst);
    assert_eq!(
        outcome.ledger,
        Ledger {
            threads_unobserved: 1,
            ..Ledger::default()
        },
        "a missing end is not a completion"
    );
    assert!(!outcome.settled);
    let freed = ended.clone();
    pipe_wait("the detached control thread ended", move || {
        freed.load(Ordering::SeqCst)
    })
    .await;
    // The body's own failure stays first, next to a thread panic and a task panic.
    let outcome = observe_pipe_cell(async {
        scripted(|| panic!("synthetic thread panic"));
        TaskSlot::track(
            tokio::spawn(async { panic!("synthetic task panic") }),
            false,
        );
        panic!("synthetic first failure");
    })
    .await;
    let payload = outcome
        .panic
        .as_ref()
        .expect("the body's failure is carried");
    assert_eq!(
        payload_text(payload.as_ref()),
        "synthetic first failure",
        "the first failure is the body's"
    );
    assert_eq!(
        outcome.ledger,
        Ledger {
            threads_panicked: 1,
            tasks_panicked: 1,
            ..Ledger::default()
        },
        "the later failures are reported, not lost"
    );
    assert!(!outcome.settled);
}

/// F1. A pipe cell that fails AFTER its scripted recipient really started: the supervisor registered the owner of
/// the recipient's result before any launch, the cell's own failure is propagated first, the downstream is released
/// so the recipient ends by itself, and the supervisor reads that as a return (never as an abort). Deterministic: no
/// OS failure, no external input.
#[tokio::test]
async fn controls_b4_pipes_supervisor_reads_a_started_recipient_after_a_failed_cell() {
    type Source = Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>;
    let seen: Arc<Mutex<Option<Source>>> = Arc::default();
    let shared = seen.clone();
    let outcome = observe_pipe_cell(async move {
        let (ds, probe) = downstream_revision(Box::new(|m| vec![reply_for(m, 4)]), false);
        own_result(&probe);
        let source = probe.task_source();
        // Registered before the launch: one owner exists and no recipient task does yet.
        assert_eq!(
            ACTORS.with(|a| a.borrow().tasks.len()),
            1,
            "the result owner exists before the launch"
        );
        assert!(
            relock(&source).is_none(),
            "no recipient task exists before the launch"
        );
        let ds = Arc::new(ds);
        let _close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        assert!(
            relock(&source).is_some(),
            "the recipient really started (its task exists)"
        );
        assert_eq!(
            probe.lists.load(Ordering::SeqCst),
            1,
            "the recipient answered the warm-up list"
        );
        *shared.lock().unwrap() = Some(source);
        panic!("synthetic failure after the recipient started");
    })
    .await;
    let payload = outcome
        .panic
        .as_ref()
        .expect("the body's failure is carried");
    assert_eq!(
        payload_text(payload.as_ref()),
        "synthetic failure after the recipient started",
        "the first failure is the body's own"
    );
    assert_eq!(
        outcome.ledger,
        Ledger::default(),
        "the recipient returned by itself after the release; nothing was aborted or lost"
    );
    assert!(outcome.settled, "every actor was observed finished");
    let source = seen.lock().unwrap().clone().expect("the body ran");
    assert!(
        relock(&source).is_none(),
        "the supervisor's slot took the recipient's handle and read its result"
    );
}

/// F1. The scripted recipient itself fails (it panics while handling the call). That is a join result the
/// supervisor reads and reports as a panic, with the downstream released; if the body also fails, the body's own
/// failure stays the first one. Deterministic: no OS failure.
#[tokio::test]
async fn controls_b4_pipes_supervisor_reads_a_recipient_that_failed_itself() {
    for body_fails in [false, true] {
        let outcome = observe_pipe_cell(async move {
            let (ds, probe) =
                downstream_revision(Box::new(|_| panic!("synthetic recipient failure")), false);
            own_result(&probe);
            let source = probe.task_source();
            let ds = Arc::new(ds);
            let _close = CloseOnDrop(ds.clone());
            warm(&ds).await;
            let scope = ds.begin(Instant::now() + Duration::from_secs(5));
            let target = echo_target();
            // The recipient panics on this call and its connection ends; what the call itself returns is not
            // the point of this control.
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                scope.call_tool(&target, echo_params()),
            )
            .await;
            pipe_wait("the recipient task ended", move || {
                relock(&source)
                    .as_ref()
                    .is_some_and(tokio::task::JoinHandle::is_finished)
            })
            .await;
            if body_fails {
                panic!("synthetic first failure");
            }
        })
        .await;
        match (&outcome.panic, body_fails) {
            (None, false) => {}
            (Some(payload), true) => assert_eq!(
                payload_text(payload.as_ref()),
                "synthetic first failure",
                "the first failure is the body's"
            ),
            _ => {
                panic!("body_fails={body_fails}: the body's own result was not carried exactly")
            }
        }
        assert_eq!(
            outcome.ledger,
            Ledger {
                tasks_panicked: 1,
                ..Ledger::default()
            },
            "body_fails={body_fails}: the recipient's own panic is read, nothing else"
        );
        assert!(
            !outcome.settled,
            "body_fails={body_fails}: a panicked actor is not a clean settlement"
        );
    }
}

/// F1. The late-bound result owner, case by case: never launched, returned, panicked, cancelled by nobody (not an
/// abort on purpose), never ending inside the bound (reported, then aborted) and already read by its own owner.
/// Only the first, second and last are clean. Deterministic: no OS failure.
#[tokio::test]
async fn controls_b4_pipes_supervisor_reads_a_late_task_result() {
    let cases: [(u8, Ledger, bool); 6] = [
        (0, Ledger::default(), true),
        (1, Ledger::default(), true),
        (
            2,
            Ledger {
                tasks_panicked: 1,
                ..Ledger::default()
            },
            false,
        ),
        (
            3,
            Ledger {
                tasks_unexpected: 1,
                ..Ledger::default()
            },
            false,
        ),
        (
            4,
            Ledger {
                tasks_unfinished: 1,
                ..Ledger::default()
            },
            false,
        ),
        (5, Ledger::default(), true),
    ];
    for (case, expected, clean) in cases {
        let source: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::default();
        let stored = source.clone();
        let body = async move {
            TaskSlot::late(stored.clone(), false);
            match case {
                // The launch never happens.
                0 => {}
                1 => *relock(&stored) = Some(tokio::spawn(async {})),
                2 => {
                    *relock(&stored) =
                        Some(tokio::spawn(async { panic!("synthetic late task panic") }));
                }
                // Cancelled from outside the fixture: lost evidence, never an abort on purpose.
                3 => {
                    let handle = tokio::spawn(std::future::pending::<()>());
                    let outside = handle.abort_handle();
                    *relock(&stored) = Some(handle);
                    outside.abort();
                }
                4 => *relock(&stored) = Some(tokio::spawn(std::future::pending::<()>())),
                // Its own owner took and read it before the supervisor looked.
                _ => {
                    *relock(&stored) = Some(tokio::spawn(async {}));
                    let own = relock(&stored).take().expect("the stored task");
                    own.await.expect("read by its own owner");
                }
            }
        };
        let bound = if case == 4 {
            Duration::from_millis(150)
        } else {
            SETTLE_WAIT
        };
        let outcome = observe_pipe_cell_within(body, bound).await;
        assert!(
            outcome.panic.is_none(),
            "case {case}: the body did not fail"
        );
        assert_eq!(outcome.ledger, expected, "case {case}: what was read");
        assert_eq!(outcome.settled, clean, "case {case}: settled only if clean");
        assert!(
            relock(&source).is_none(),
            "case {case}: nothing is left unread in the launcher's store"
        );
    }
}

/// F1. The recipient's own bounded wait: a task that does not settle is aborted and the cell fails, and the aborted
/// handle is handed back unread, so a supervisor reads a cancellation and never a return. Virtual time, no I/O.
#[tokio::test(start_paused = true)]
async fn controls_b4_pipes_recipient_settled_hands_back_an_unread_timeout() {
    let (_launch, probe) = recipient_revision(Box::new(|m| vec![reply_for(m, 4)]), false);
    let source = probe.task_source();
    *relock(&source) = Some(tokio::spawn(std::future::pending::<()>()));
    let waiting = tokio::spawn(probe.settled());
    let joined = waiting.await;
    assert!(
        joined.is_err_and(|e| e.is_panic()),
        "a recipient that does not settle fails the cell"
    );
    let handle = relock(&source)
        .take()
        .expect("the aborted task was handed back unread");
    let end = handle.await;
    assert!(
        end.is_err_and(|e| e.is_cancelled()),
        "the handed-back task reads as cancelled, not as returned"
    );
}

// ------------------------------------------------------------------------------------------------------------
// The scoped pressure observation (docs/changes/m3-pressure-observation) and its closure amendment
// (docs/changes/m3-pipe-closure). Test-only and supplemental: the two
// preloaded v2 selectors above stay unchanged ordering controls, and nothing here edits a production path.
//
// One dedicated single-worker runtime (the Pool) is built, kept and finally shut down by a lifecycle thread that
// the supervisor owns from the cell's first line. Only the one target write of the permitted call is routed to it,
// from inside one synchronous poll of the observer wrapper. While the sample window is open the wrapper never calls
// the inner adapter, so no second job can exist. The native flag of that one worker is then sampled on the test's own
// thread. A positive flag alone proves nothing: it counts only with every fact of the vector, and the single
// verdict rule below refuses everything else.
//
// A selector can reach a Candidate at most: every fact that the selector itself observed holds. ESTABLISHED is the
// verdict of the recorded run set (the capability, unloaded and loaded selectors of one revision), made by the
// ledger and the independent review; no code here claims it.

use crate::guard::WRITE_DEADLINE;
use crate::spawn::testing::{
    Counts, RAW_ABANDONED, RAW_FAILED, RAW_SIGNALED, RAW_TIMEOUT, Sample, Wait, Worker,
    wait_from_raw,
};
use std::sync::atomic::AtomicU32;

/// The lifecycle thread's own absolute serving cap, after which it tears itself down.
const SERVE_CAP: Duration = Duration::from_secs(60);
/// The sample tick on the test's own thread.
const TICK: Duration = Duration::from_millis(2);
/// The first positive sample must come within this long of the window's opening.
const FIRST_POSITIVE: Duration = Duration::from_secs(2);
/// The gate hold cap from the window's opening: the release or close happens before it, or the gate is aborted.
const HOLD_CAP: Duration = Duration::from_millis(2500);
/// The scope the permitted call is given, and the least of it that must remain when the window opens.
const CALL_SCOPE: Duration = Duration::from_secs(30);
const SCOPE_MARGIN: Duration = Duration::from_secs(15);
/// The absolute cap of a Gate control job, and the bound within which its plan releases an occupying job.
const GATE_CAP: Duration = Duration::from_secs(3);
const PLAN_RELEASE: Duration = Duration::from_millis(1500);
/// The fixed own line of the capability control.
const CAPABILITY_LINE: usize = 256;
const SHARDED_QUEUE: &str = "TOKIO_UNSTABLE_SHARDED_BLOCKING_QUEUE";

/// The sharded blocking queue changes which worker takes a job, so the cells refuse to start under it.
fn sharded_queue(value: Option<std::ffi::OsString>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

// ---------------------------------------------------------------- the Pool: ledger, worker identity, route

/// The only jobs the Pool is ever given. A job that is not one of these cannot exist by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    /// A fixed job without I/O that returns at once: it starts the one worker.
    Warm,
    /// The routed write of the permitted call. Its start can be shown only by the sample vector.
    Target,
    /// Controls only: a fixed job without I/O that waits for its release flag or its own cap.
    Gate,
    /// Controls only: a bounded blocking read on an own empty pipe.
    Foreign,
    /// Controls only: the one bounded own write of the capability control.
    Capability,
}

struct Job {
    kind: JobKind,
    started: AtomicBool,
    finished: AtomicBool,
    /// A control job that ended by its own cap, early, late or without an observed peer disposition: void.
    expired: AtomicBool,
    release: AtomicBool,
    /// The job's own write failed (the reader was gone).
    failed: AtomicBool,
    /// That failure was of kind BrokenPipe, and no other kind.
    broken_pipe: AtomicBool,
    /// When the job's body began; the planned release is bounded from here.
    started_at: Mutex<Option<std::time::Instant>>,
    /// The release found the target's peer endpoint drained or closed already.
    peer_done: AtomicBool,
    /// How the target's peer endpoint looked to the job itself at the instant it gave the worker back (read by the
    /// job's own thread through its witness): the actual order of the endpoint's end and the worker's release.
    freed: Mutex<Option<bool>>,
    witness_fn: Mutex<Option<Box<dyn Fn() -> bool + Send>>>,
}

impl Job {
    fn new(kind: JobKind) -> Self {
        Self {
            kind,
            started: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            release: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            broken_pipe: AtomicBool::new(false),
            started_at: Mutex::new(None),
            peer_done: AtomicBool::new(false),
            freed: Mutex::new(None),
            witness_fn: Mutex::new(None),
        }
    }

    /// What the job's own thread reads of the peer endpoint at the instant it gives the worker back.
    fn witness(&self, seen: impl Fn() -> bool + Send + 'static) {
        *relock(&self.witness_fn) = Some(Box::new(seen));
    }

    /// Called by the job's own thread as it gives the worker back.
    fn free(&self) {
        let seen = relock(&self.witness_fn).as_ref().map(|w| w());
        *relock(&self.freed) = seen;
    }

    /// The plan's release of an occupying control job. Only an observed disposition releases it: the target's peer
    /// endpoint was observed drained or closed first (the caller says so). A release later than the planned bound
    /// from the job's own start voids the control but still happens, because the disposition exists. An unobserved
    /// disposition never releases: the control is void and the job stays held until its own cap or the end of its
    /// pipe. Returns whether the job was released.
    fn plan_release(&self, peer_done: bool) -> bool {
        let in_time = relock(&self.started_at).is_some_and(|at| at.elapsed() <= PLAN_RELEASE);
        if !in_time || !peer_done {
            self.expired.store(true, Ordering::SeqCst);
        }
        self.peer_done.store(peer_done, Ordering::SeqCst);
        if peer_done {
            self.release.store(true, Ordering::SeqCst);
        }
        peer_done
    }
}

/// What the start and stop callbacks and the ledger say about the Pool's workers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Identity {
    /// No worker was started.
    Missing,
    /// Exactly one worker, not stopped.
    #[default]
    One,
    /// A second worker started with none stopped.
    Two,
    /// The one worker stopped.
    Stopped,
    /// A worker stopped and another started.
    Replaced,
}

impl Identity {
    /// The refusal this identity stands for; the one worker that is still running has none.
    fn reason(self) -> Option<Reason> {
        match self {
            Identity::One => None,
            Identity::Missing => Some(Reason::NoWorker),
            Identity::Two => Some(Reason::TwoWorkers),
            Identity::Stopped => Some(Reason::WorkerStopped),
            Identity::Replaced => Some(Reason::WorkerReplaced),
        }
    }
}

#[derive(Default)]
struct PoolShared {
    counts: Arc<Counts>,
    /// The retained duplicates, the first being the worker the cell samples; a second start adds to the list.
    workers: Mutex<Vec<Arc<Worker>>>,
    starts: AtomicU32,
    stops: AtomicU32,
    /// A failed or unexpected handle operation or wait. Set once, never cleared: a later success cannot erase it.
    latch: AtomicBool,
    /// A zero-duration wait saw the retained worker exited while sampling.
    stopped_seen: AtomicBool,
    enters: AtomicU32,
    ledger: Mutex<Vec<Arc<Job>>>,
    /// Seam: the start callback behaves as if the duplication failed.
    callback_fails: AtomicBool,
}

impl PoolShared {
    fn on_start(&self) {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let captured = if self.callback_fails.load(Ordering::SeqCst) {
            None
        } else {
            Worker::capture(&self.counts)
        };
        match captured {
            Some(worker) => relock(&self.workers).push(Arc::new(worker)),
            None => self.latch.store(true, Ordering::SeqCst),
        }
    }

    fn on_stop(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }

    fn primary(&self) -> Option<Arc<Worker>> {
        relock(&self.workers).first().cloned()
    }

    fn jobs(&self) -> Vec<Arc<Job>> {
        relock(&self.ledger).clone()
    }

    /// Every native wait goes through here: a failed or unexpected result latches the handle protocol for good,
    /// whoever asked (a sample, an exit, a replacement check) and whatever the caller does with the result.
    fn note_wait(&self, got: Wait) -> Wait {
        if matches!(got, Wait::Failed | Wait::Unexpected) {
            self.latch.store(true, Ordering::SeqCst);
        }
        got
    }

    fn identity(&self) -> Identity {
        let (starts, stops) = (
            self.starts.load(Ordering::SeqCst),
            self.stops.load(Ordering::SeqCst),
        );
        if starts == 0 {
            Identity::Missing
        } else if starts >= 2 {
            if stops >= 1 {
                Identity::Replaced
            } else {
                Identity::Two
            }
        } else if stops >= 1 || self.stopped_seen.load(Ordering::SeqCst) {
            Identity::Stopped
        } else {
            Identity::One
        }
    }
}

/// The restricted handle that leaves the lifecycle thread: the one synchronous enter of the routed write and the
/// ledger submissions, and nothing else.
#[derive(Clone)]
struct RouteHandle {
    handle: tokio::runtime::Handle,
    shared: Arc<PoolShared>,
}

impl RouteHandle {
    /// Runs one poll with the Pool's runtime as the thread's context and drops the guard before returning, so the
    /// guard never crosses an await. The adapter's write job is submitted to the Pool from inside it.
    fn enter<R>(&self, poll: impl FnOnce() -> R) -> R {
        self.shared.enters.fetch_add(1, Ordering::SeqCst);
        relock(&self.shared.ledger).push(Arc::new(Job::new(JobKind::Target)));
        let guard = self.handle.enter();
        let out = poll();
        drop(guard);
        out
    }

    /// Puts a ledger entry in the Pool and submits its fixed body. The entry exists before the job can run.
    fn submit(&self, kind: JobKind, body: impl FnOnce(&Job) + Send + 'static) -> Arc<Job> {
        let job = Arc::new(Job::new(kind));
        relock(&self.shared.ledger).push(job.clone());
        let mine = job.clone();
        drop(self.handle.spawn_blocking(move || {
            *relock(&mine.started_at) = Some(std::time::Instant::now());
            mine.started.store(true, Ordering::SeqCst);
            body(&mine);
            mine.finished.store(true, Ordering::SeqCst);
        }));
        job
    }

    fn warm(&self) -> Arc<Job> {
        self.submit(JobKind::Warm, |_| {})
    }

    /// Holds the worker until its release or its own cap; a job that ended by the cap is expired.
    fn gate_job(&self, cap: Duration) -> Arc<Job> {
        self.submit(JobKind::Gate, move |job| {
            let end = std::time::Instant::now() + cap;
            while !job.release.load(Ordering::SeqCst) {
                if std::time::Instant::now() >= end {
                    job.expired.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            job.free();
        })
    }

    /// A blocked own read on an own empty pipe; closing that pipe's writing end ends it.
    fn foreign_job(&self, mut reader: std::io::PipeReader) -> Arc<Job> {
        self.submit(JobKind::Foreign, move |job| {
            let mut one = [0u8; 1];
            let _ = reader.read(&mut one);
            job.free();
            if !job.release.load(Ordering::SeqCst) {
                job.expired.store(true, Ordering::SeqCst);
            }
        })
    }

    /// The capability control's one fixed own write; it drops its writer when it ends.
    fn capability_job(&self, mut writer: std::io::PipeWriter) -> Arc<Job> {
        self.submit(JobKind::Capability, move |job| {
            if let Err(e) = writer.write_all(&[b'c'; CAPABILITY_LINE]) {
                let closed = e.kind() == io::ErrorKind::BrokenPipe;
                job.failed.store(true, Ordering::SeqCst);
                job.broken_pipe.store(closed, Ordering::SeqCst);
            }
        })
    }
}

/// Whether the target's peer endpoint is closed or draining: the thread ended, or it took the whole fixed prefill.
fn peer_gone(peer: &PipePeer) -> bool {
    peer.finished() || peer.prefix_taken.load(Ordering::SeqCst) == PREFILL
}

/// The all-exit release of an occupying control job, registered with the supervisor. The callback itself arranges
/// the disposition of the target's peer endpoint (the close), observes it independently through the probe, and only
/// then releases the job and the foreign pipe's writing end. An observation that is not made releases nothing: after
/// the peer bound the control is void and adverse, and the job stays held until its own cap or until the test closes
/// its own pipe end. It never blocks: the supervisor calls it again on every pass.
fn hold_release(
    job: Arc<Job>,
    pipe: Arc<Mutex<Option<std::io::PipeWriter>>>,
    arrange: impl Fn() + 'static,
    probe: impl Fn() -> bool + 'static,
) -> impl Fn() {
    let first = std::cell::Cell::new(None::<std::time::Instant>);
    move || {
        if job.release.load(Ordering::SeqCst) {
            return;
        }
        let since = first.get().unwrap_or_else(|| {
            let now = std::time::Instant::now();
            first.set(Some(now));
            arrange();
            now
        });
        if probe() {
            job.plan_release(true);
            drop(relock(&pipe).take());
        } else if since.elapsed() >= Bounds::STANDARD.peer {
            job.plan_release(false);
        }
    }
}

// ---------------------------------------------------------------- the lifecycle owner

/// Seams that make one startup or teardown step fail. All default to a real, clean run.
#[derive(Clone, Copy, Default)]
struct Inject {
    spawn_fails: bool,
    build_fails: bool,
    build_panics: bool,
    callback_fails: bool,
    sharded: bool,
    /// The lifecycle thread waits before publishing the route until the test opens the barrier (or tears down).
    held_publication: bool,
    /// Replaces the native exit wait of every worker (a failed or unexpected wait).
    exit_wait: Option<Wait>,
}

/// The three teardown bounds of R10.
#[derive(Clone, Copy)]
struct Bounds {
    peer: Duration,
    shutdown: Duration,
    exit: Duration,
}

impl Bounds {
    const STANDARD: Bounds = Bounds {
        peer: Duration::from_millis(500),
        shutdown: Duration::from_secs(2),
        exit: Duration::from_secs(1),
    };
}

/// What the lifecycle thread stored as its last act.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LifecycleRecord {
    startup_failed: bool,
    queue_variant: bool,
    shutdown_returned: bool,
    workers: usize,
    /// Workers whose native exit wait said Signaled.
    signaled: usize,
    starts: u32,
    stops: u32,
    /// Control jobs that ended by their own cap, early or late.
    expired: usize,
    latch: bool,
    opened: usize,
    closed: usize,
    /// The peer and prefill actors were observed finished before the runtime's shutdown.
    observed: bool,
}

impl LifecycleRecord {
    fn failed_start(queue_variant: bool) -> Self {
        Self {
            startup_failed: true,
            queue_variant,
            observed: true,
            ..Self::default()
        }
    }

    /// The closed count of adverse facts: a normal return with an adverse record is not clean.
    fn unclean(&self) -> usize {
        usize::from(self.startup_failed)
            + (self.workers - self.signaled)
            + usize::from(self.starts != self.stops)
            + usize::from(self.latch)
            + usize::from(self.opened != self.closed)
            + self.expired
            + usize::from(!self.observed)
    }
}

/// The signals of the lifecycle thread, behind one mutex and one condition variable.
#[derive(Default)]
struct Signals {
    /// The published route; set once by the lifecycle thread.
    route: Option<RouteHandle>,
    /// The publication barrier is open (it is unless the test holds it).
    open: bool,
    teardown: bool,
    /// The owner was dropped or the supervisor released: the thread tears down by itself.
    abandon: bool,
}

/// The record that owns the Pool's whole life. It holds no resource itself; the thread it describes owns the runtime.
struct Lifecycle {
    shared: Arc<PoolShared>,
    signals: Mutex<Signals>,
    wake: std::sync::Condvar,
    /// The runtime's shutdown has begun (set just before the call).
    begun: AtomicBool,
    watched: Mutex<Vec<Box<dyn Fn() -> bool + Send>>>,
    record: Mutex<Option<LifecycleRecord>>,
    thread: OnceLock<Owned>,
}

impl Threaded for Lifecycle {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

/// The caller's owning reference to a lifecycle. The registry and the thread hold plain references of their own, so
/// the drop of this one is a signal that does not depend on the last reference going away.
struct Owner(Arc<Lifecycle>);

impl Owner {
    /// A reference that only observes: it never signals when dropped.
    fn observer(&self) -> Arc<Lifecycle> {
        self.0.clone()
    }
}

impl std::ops::Deref for Owner {
    type Target = Lifecycle;

    fn deref(&self) -> &Lifecycle {
        &self.0
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

impl Lifecycle {
    /// The first act of a cell: the record exists and is registered with the supervisor (its release, its thread
    /// slot, its result reader) before any runtime, handle, wrapper, job or launch exists. Only then is the thread
    /// started. A refused thread creation is recorded at once; nothing exists that needs release.
    fn start(inject: Inject, bounds: Bounds, keep_alive: Duration) -> Owner {
        let shared = Arc::new(PoolShared::default());
        shared
            .callback_fails
            .store(inject.callback_fails, Ordering::SeqCst);
        let life = Arc::new(Self {
            shared,
            signals: Mutex::new(Signals {
                open: !inject.held_publication,
                ..Signals::default()
            }),
            wake: std::sync::Condvar::new(),
            begun: AtomicBool::new(false),
            watched: Mutex::default(),
            record: Mutex::new(None),
            thread: OnceLock::new(),
        });
        register_lifecycle(life.clone());
        let body = life.clone();
        let started = if inject.spawn_fails {
            Err(io::Error::other("injected thread creation failure"))
        } else {
            Owned::try_spawn(move || run_lifecycle(&body, inject, bounds, keep_alive))
        };
        match started {
            Ok(owned) => {
                let _ = life.thread.set(owned);
            }
            Err(_) => *relock(&life.record) = Some(LifecycleRecord::failed_start(false)),
        }
        Owner(life)
    }

    /// Changes the signals under the lock and wakes the lifecycle thread after it.
    fn signal(&self, change: impl FnOnce(&mut Signals)) {
        change(&mut relock(&self.signals));
        self.wake.notify_all();
    }

    fn abandon(&self) {
        self.signal(|s| s.abandon = true);
    }

    fn request_teardown(&self) {
        self.signal(|s| s.teardown = true);
    }

    fn open_publication(&self) {
        self.signal(|s| s.open = true);
    }

    /// An actor whose end the teardown observes before the runtime's shutdown (the peer and the prefill).
    fn watch(&self, observed: impl Fn() -> bool + Send + 'static) {
        relock(&self.watched).push(Box::new(observed));
    }

    fn record(&self) -> Option<LifecycleRecord> {
        relock(&self.record).clone()
    }

    /// A missing record counts as one adverse fact.
    fn unclean(&self) -> usize {
        self.record().map_or(1, |r| r.unclean())
    }

    /// The route once the thread published it. None if the thread ended without publishing one (a startup
    /// failure, or a teardown before the barrier opened) or if two seconds passed. It polls in ticks and never
    /// blocks the executor.
    async fn published(&self) -> Option<RouteHandle> {
        let end = std::time::Instant::now() + FIRST_POSITIVE;
        loop {
            if let Some(route) = relock(&self.signals).route.clone() {
                return Some(route);
            }
            if self.record().is_some() || std::time::Instant::now() >= end {
                return None;
            }
            tokio::time::sleep(TICK).await;
        }
    }

    /// The record once the thread finished (it stores it as its last act); None if it did not within the bound.
    async fn settled(&self, bound: Duration) -> Option<LifecycleRecord> {
        let end = std::time::Instant::now() + bound;
        while !self.finished() {
            if std::time::Instant::now() >= end {
                return None;
            }
            tokio::time::sleep(TICK).await;
        }
        self.record()
    }
}

fn build_pool(
    shared: &Arc<PoolShared>,
    inject: Inject,
    keep_alive: Duration,
) -> io::Result<tokio::runtime::Runtime> {
    if inject.build_fails {
        return Err(io::Error::other("injected runtime build failure"));
    }
    assert!(!inject.build_panics, "injected startup panic");
    let (started, stopped) = (shared.clone(), shared.clone());
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .thread_keep_alive(keep_alive)
        .on_thread_start(move || started.on_start())
        .on_thread_stop(move || stopped.on_stop())
        .build()
}

/// The result of one worker's native exit wait: only Signaled is an exit. Timeout is an unconfirmed exit, and a
/// failed or unexpected wait latches the handle protocol; no other source ever stands in for it.
fn exit_outcome(shared: &PoolShared, got: Wait) -> bool {
    shared.note_wait(got) == Wait::Signaled
}

/// Waits on the signals until they change or the instant passes.
fn pause<'a>(
    wake: &std::sync::Condvar,
    state: std::sync::MutexGuard<'a, Signals>,
    until: std::time::Instant,
) -> std::sync::MutexGuard<'a, Signals> {
    let left = until.saturating_duration_since(std::time::Instant::now());
    wake.wait_timeout(state, left)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .0
}

/// The lifecycle thread: a plain OS thread outside any runtime context that owns the runtime for its whole life.
/// It serves until a teardown command, abandon or its own cap, then tears down on the same thread: the peer and
/// prefill observed, the runtime's shutdown (never evidence of exit), the native exit wait of every worker, the
/// handle accounting, and last the record.
fn run_lifecycle(life: &Lifecycle, inject: Inject, bounds: Bounds, keep_alive: Duration) {
    let shared = &life.shared;
    if inject.sharded || sharded_queue(std::env::var_os(SHARDED_QUEUE)) {
        *relock(&life.record) = Some(LifecycleRecord::failed_start(true));
        return;
    }
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        build_pool(shared, inject, keep_alive)
    }));
    let Ok(Ok(runtime)) = built else {
        *relock(&life.record) = Some(LifecycleRecord::failed_start(false));
        return;
    };
    let serving = std::time::Instant::now() + SERVE_CAP;
    {
        let mut state = relock(&life.signals);
        // The barrier, then the publication of the restricted route, then serving until a stop signal or the cap.
        while !(state.open || state.teardown || state.abandon)
            && std::time::Instant::now() < serving
        {
            state = pause(&life.wake, state, serving);
        }
        if state.open {
            state.route = Some(RouteHandle {
                handle: runtime.handle().clone(),
                shared: shared.clone(),
            });
        }
        while !(state.teardown || state.abandon) && std::time::Instant::now() < serving {
            state = pause(&life.wake, state, serving);
        }
    }
    // The actors have no signal of their own to wait on, so they are observed in ticks within the bound.
    let observed_all = || relock(&life.watched).iter().all(|seen| seen());
    let waiting = std::time::Instant::now() + bounds.peer;
    while !observed_all() && std::time::Instant::now() < waiting {
        std::thread::sleep(Duration::from_millis(1));
    }
    let observed = observed_all();
    life.begun.store(true, Ordering::SeqCst);
    runtime.shutdown_timeout(bounds.shutdown);
    let workers = std::mem::take(&mut *relock(&shared.workers));
    let exit_ms = u32::try_from(bounds.exit.as_millis()).unwrap_or(u32::MAX - 1);
    let mut signaled = 0;
    for worker in &workers {
        let got = inject.exit_wait.unwrap_or_else(|| worker.wait(exit_ms));
        signaled += usize::from(exit_outcome(shared, got));
    }
    let count = workers.len();
    drop(workers);
    let record = LifecycleRecord {
        startup_failed: false,
        queue_variant: false,
        shutdown_returned: true,
        workers: count,
        signaled,
        starts: shared.starts.load(Ordering::SeqCst),
        stops: shared.stops.load(Ordering::SeqCst),
        expired: shared
            .jobs()
            .iter()
            .filter(|j| j.expired.load(Ordering::SeqCst))
            .count(),
        latch: shared.latch.load(Ordering::SeqCst),
        opened: shared.counts.opened(),
        closed: shared.counts.closed(),
        observed,
    };
    *relock(&life.record) = Some(record);
}

// ---------------------------------------------------------------- the single verdict rule

/// Why a cell is not a candidate. Each reason is produced by some row of the controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    QueueVariant,
    StartupFailed,
    HandleProtocol,
    SimulatedSource,
    RouteNotEntered,
    NotTheTargetLine,
    NoWorker,
    TwoWorkers,
    WorkerStopped,
    WorkerReplaced,
    ControlExpired,
    UnaccountedJob,
    ForeignIo,
    SampleError,
    NoPositiveSample,
    CapabilityMissing,
    ContrastMissing,
    DeadlineBeforeRelease,
    TerminalMismatch,
    StaleFlag,
    TeardownUnclean,
}

impl Reason {
    /// The observer refused an observation that a naive flag oracle would accept; every other reason is evidence missing.
    fn refuses(self) -> bool {
        matches!(
            self,
            Reason::SimulatedSource
                | Reason::TwoWorkers
                | Reason::WorkerStopped
                | Reason::WorkerReplaced
                | Reason::UnaccountedJob
                | Reason::ForeignIo
        )
    }
}

/// What one selector can say. A Candidate is every fact the selector itself observed holding; ESTABLISHED is the
/// verdict of the recorded run set and belongs to the ledger and the review, so no code here produces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ruling {
    Candidate,
    Rejected(Reason),
    Blocked(Reason),
}

impl Ruling {
    /// The ruling a first reason stands for.
    fn of(why: Reason) -> Self {
        if why.refuses() {
            Ruling::Rejected(why)
        } else {
            Ruling::Blocked(why)
        }
    }
}

/// What a cell must show besides the absence of every problem. Each needs its own observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// A loaded cell: a span of two valid native positives.
    Loaded,
    /// The loaded shapes of the capability control: the same span, named as the capability when it is missing.
    Capability,
    /// An unloaded window: valid negatives and no positive at all (the contrast).
    Quiet,
}

/// The problems of one cell, each true when it holds. There is no affirmative field: what a cell must show is
/// read from its [Sampled] record, whose positives only the native probe can make.
#[derive(Clone, Copy, Debug)]
struct Facts {
    queue_variant: bool,
    startup_failed: bool,
    latch: bool,
    simulated: bool,
    route_pending: bool,
    not_target: bool,
    identity: Identity,
    expired: bool,
    unaccounted: bool,
    foreign: bool,
    sample_error: bool,
    deadline: bool,
    terminal_mismatch: bool,
    stale: bool,
    unclean: bool,
}

impl Facts {
    /// No problem observed. It is not a verdict: with no evidence the rule still refuses it.
    const NO_PROBLEM: Facts = Facts {
        queue_variant: false,
        startup_failed: false,
        latch: false,
        simulated: false,
        route_pending: false,
        not_target: false,
        identity: Identity::One,
        expired: false,
        unaccounted: false,
        foreign: false,
        sample_error: false,
        deadline: false,
        terminal_mismatch: false,
        stale: false,
        unclean: false,
    };
}

/// The first reason that applies, in the fixed order of the rule.
fn first_reason(f: &Facts, role: Role, sampled: &Sampled) -> Option<Reason> {
    // A passed cap, a late action or a missed scope margin is a deadline, in every role; otherwise the evidence the
    // role needs must be there.
    let late = f.deadline || sampled.deadline;
    let missing = match role {
        Role::Loaded => (!sampled.spanned() && !late).then_some(Reason::NoPositiveSample),
        Role::Capability => (!sampled.spanned() && !late).then_some(Reason::CapabilityMissing),
        Role::Quiet => (!sampled.quiet() && !late).then_some(Reason::ContrastMissing),
    };
    [
        f.queue_variant.then_some(Reason::QueueVariant),
        f.startup_failed.then_some(Reason::StartupFailed),
        f.latch.then_some(Reason::HandleProtocol),
        f.simulated.then_some(Reason::SimulatedSource),
        f.route_pending.then_some(Reason::RouteNotEntered),
        f.not_target.then_some(Reason::NotTheTargetLine),
        f.identity.reason(),
        f.expired.then_some(Reason::ControlExpired),
        f.unaccounted.then_some(Reason::UnaccountedJob),
        f.foreign.then_some(Reason::ForeignIo),
        f.sample_error.then_some(Reason::SampleError),
        missing,
        late.then_some(Reason::DeadlineBeforeRelease),
        f.terminal_mismatch.then_some(Reason::TerminalMismatch),
        f.stale.then_some(Reason::StaleFlag),
        f.unclean.then_some(Reason::TeardownUnclean),
    ]
    .into_iter()
    .flatten()
    .next()
}

/// The one rule: the first reason that applies, in this fixed order, is the reported one; later facts never
/// replace it. A positive taken while any reason before the sample facts applies is an invalid positive and never
/// evidence. Only a window with its evidence and no problem is a candidate, and only a record with a native look
/// behind it and no scripted one is evidence: any other record is refused as a simulated source, however favourable.
fn rule(f: &Facts, role: Role, sampled: &Sampled) -> Ruling {
    match first_reason(f, role, sampled) {
        None if !sampled.native() => Ruling::Rejected(Reason::SimulatedSource),
        None => Ruling::Candidate,
        Some(why) => Ruling::of(why),
    }
}

/// A failed or stopped native wait names its reason; only Timeout reads a live worker.
fn observe_wait(shared: &PoolShared, wait: Wait) -> Option<Reason> {
    match shared.note_wait(wait) {
        Wait::Timeout => None,
        Wait::Signaled => {
            shared.stopped_seen.store(true, Ordering::SeqCst);
            Some(Reason::WorkerStopped)
        }
        Wait::Failed | Wait::Unexpected => Some(Reason::HandleProtocol),
    }
}

/// What the ledger shows against the one positive shape: Warm finished, then the one expected job. A Foreign entry
/// is not an unaccounted job; it is named apart.
fn ledger_reason(jobs: &[Arc<Job>], expected: JobKind) -> Option<Reason> {
    if jobs.iter().any(|j| j.expired.load(Ordering::SeqCst)) {
        return Some(Reason::ControlExpired);
    }
    let kinds: Vec<JobKind> = jobs
        .iter()
        .map(|j| j.kind)
        .filter(|k| *k != JobKind::Foreign)
        .collect();
    let warm_done = jobs
        .first()
        .is_some_and(|j| j.kind == JobKind::Warm && j.finished.load(Ordering::SeqCst));
    if kinds != [JobKind::Warm, expected] || !warm_done {
        return Some(Reason::UnaccountedJob);
    }
    jobs.iter()
        .any(|j| j.kind == JobKind::Foreign)
        .then_some(Reason::ForeignIo)
}

/// The problems the Pool's own record and the cell's samples show.
fn pool_facts(
    shared: &PoolShared,
    sampled: &Sampled,
    expected: JobKind,
    terminal_ok: Option<bool>,
) -> Facts {
    let ledger = ledger_reason(&shared.jobs(), expected);
    Facts {
        latch: shared.latch.load(Ordering::SeqCst),
        simulated: sampled.simulated,
        identity: shared.identity(),
        expired: ledger == Some(Reason::ControlExpired),
        unaccounted: ledger == Some(Reason::UnaccountedJob),
        foreign: ledger == Some(Reason::ForeignIo),
        sample_error: sampled.sample_error,
        deadline: sampled.deadline,
        // A required terminal fact is the independent checks and a live sample after the end. A live positive is
        // the stale flag, not a missing sample: it stays distinct, so the stale reason can be reported.
        terminal_mismatch: terminal_ok
            .is_some_and(|ok| !ok || sampled.terminal == Terminal::Untaken),
        stale: sampled.terminal == Terminal::Positive,
        // A close or disposition that was not observed is an unobserved actor.
        unclean: sampled.unobserved,
        ..Facts::NO_PROBLEM
    }
}

/// Adds what the observer gate recorded: the route, the target line and the scope margin at the window's opening.
fn with_gate(mut facts: Facts, gate: &Mutex<GateState>) -> Facts {
    let g = relock(gate);
    facts.route_pending = g.route_pending;
    facts.not_target = g.not_target;
    // A margin missed at the opening, or a first release after the original hold cap, is a deadline.
    facts.deadline |= g.margin_missed || g.late_release;
    facts
}

/// Adds what the lifecycle thread's own record shows; a missing record is an adverse fact.
fn apply_record(facts: &mut Facts, record: Option<&LifecycleRecord>) {
    facts.startup_failed |= record.is_some_and(|r| r.startup_failed);
    facts.queue_variant |= record.is_some_and(|r| r.queue_variant);
    facts.latch |= record.is_some_and(|r| r.latch);
    facts.unclean |= record.is_none_or(|r| r.unclean() > 0);
}

// ---------------------------------------------------------------- the sample window

/// The fact vector around one sample: the first reason that applies to it, whether every other fact holds, and the
/// raw numbers, so that a sample counts only if the vector is identical immediately before and after it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Vector {
    reason: Option<Reason>,
    counts: bool,
    parts: Vec<usize>,
}

/// One query of the retained worker with the zero-duration waits taken immediately before and after it, and
/// whether the worker was read live both times. The source of every sample: the native worker, or a typed script.
struct Looker {
    shared: Arc<PoolShared>,
    query: Box<dyn Fn() -> Sample>,
    wait: Box<dyn Fn(u32) -> Wait>,
    /// The source is the native worker and its native waits. A typed script is never one.
    native: bool,
}

struct Looked {
    sample: Sample,
    live: bool,
    native: bool,
}

impl Looker {
    /// None if the Pool holds no retained worker handle: the handle protocol failed or it was closed already.
    fn native(shared: &Arc<PoolShared>) -> Option<Self> {
        let worker = shared.primary()?;
        let waiter = worker.clone();
        Some(Self {
            shared: shared.clone(),
            query: Box::new(move || worker.sample()),
            wait: Box::new(move |millis| waiter.wait(millis)),
            native: true,
        })
    }

    fn look(&self) -> Looked {
        let before = observe_wait(&self.shared, (self.wait)(0)).is_none();
        let sample = (self.query)();
        let after = observe_wait(&self.shared, (self.wait)(0)).is_none();
        Looked {
            sample,
            live: before && after,
            native: self.native,
        }
    }
}

/// How the sample after the terminal action went. Only a live, valid negative counts as one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Terminal {
    #[default]
    Untaken,
    Negative,
    Positive,
}

/// What a sample loop saw. The offsets are from the window's opening, which the gate recorded in the one
/// synchronous poll that handed the target off; no clock is ever restarted.
#[derive(Default)]
struct Sampled {
    first: Option<Duration>,
    last: Option<Duration>,
    positives: usize,
    negatives: usize,
    /// The first reason a positive was taken under: it is recorded and never evidence.
    invalid_positive: Option<Reason>,
    sample_error: bool,
    simulated: bool,
    /// A valid negative after the first positive: the flag did not hold across the window.
    broken: bool,
    /// No valid positive within the first-positive bound.
    late_first: bool,
    /// The hold cap, the scope margin or the release time was missed.
    deadline: bool,
    /// Samples whose vector changed around them, that were not live, or that ended after the window.
    discarded: usize,
    terminal: Terminal,
    /// Looks taken at the native worker. Evidence needs at least one, and none from a script.
    native_looks: usize,
    /// A look came from a typed script: the record is never evidence.
    synthetic: bool,
    /// The close or disposition of the target's peer endpoint was not observed where the plan needed it.
    unobserved: bool,
}

/// No offset, count or time is shown: only closed facts.
impl std::fmt::Debug for Sampled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sampled")
            .field("spanned", &self.spanned())
            .field("quiet", &self.quiet())
            .field("any_positive", &(self.positives > 0))
            .field("invalid_positive", &self.invalid_positive)
            .field("sample_error", &self.sample_error)
            .field("simulated", &self.simulated)
            .field("broken", &self.broken)
            .field("late_first", &self.late_first)
            .field("deadline", &self.deadline)
            .field("terminal", &self.terminal)
            .field("native", &self.native())
            .field("synthetic", &self.synthetic)
            .field("unobserved", &self.unobserved)
            .finish()
    }
}

impl Sampled {
    /// An API failure, a simulated source and the provenance of the look are recorded before any eligibility check,
    /// so no later favourable sample and no discarded vector can hide them.
    fn note(&mut self, looked: &Looked) {
        if looked.native {
            self.native_looks += 1;
        } else {
            self.synthetic = true;
        }
        match looked.sample {
            Sample::Error => self.sample_error = true,
            Sample::Simulated => self.simulated = true,
            Sample::Positive(_) | Sample::Negative => {}
        }
    }

    /// Whether the record stands on native looks alone.
    fn native(&self) -> bool {
        self.native_looks > 0 && !self.synthetic
    }

    fn take(&mut self, at: Duration, sample: Sample, reason: Option<Reason>) {
        match sample {
            Sample::Error | Sample::Simulated => {}
            Sample::Positive(_) => match reason {
                Some(why) => {
                    self.invalid_positive.get_or_insert(why);
                }
                None if self.first.is_none() && at > FIRST_POSITIVE => self.late_first = true,
                None => {
                    self.first.get_or_insert(at);
                    self.last = Some(at);
                    self.positives += 1;
                }
            },
            Sample::Negative => {
                if reason.is_none() {
                    self.negatives += 1;
                    self.broken |= self.first.is_some();
                }
            }
        }
    }

    /// The release or close action is taken now: a window not finished by the hold cap earns no credit.
    fn acted(&mut self, open: std::time::Instant) {
        if open.elapsed() > HOLD_CAP {
            self.deadline = true;
        }
    }

    /// The sample after the terminal action: a live negative is the required one, a live positive is stale, and
    /// anything else (a failed query, a worker not read live) is no terminal sample at all.
    fn end(&mut self, looked: Looked) {
        self.note(&looked);
        self.terminal = match looked.sample {
            Sample::Negative if looked.live => Terminal::Negative,
            Sample::Positive(_) if looked.live => Terminal::Positive,
            _ => Terminal::Untaken,
        };
    }

    /// Two valid positives at least [STALL] apart with no valid negative between them, all inside the caps. No wait
    /// is evidence.
    fn spanned(&self) -> bool {
        !self.broken
            && !self.deadline
            && !self.late_first
            && !self.sample_error
            && !self.simulated
            && !self.synthetic
            && self
                .first
                .zip(self.last)
                .is_some_and(|(first, last)| last.saturating_sub(first) >= STALL)
    }

    /// Valid negatives and no positive of any kind: the unloaded contrast.
    fn quiet(&self) -> bool {
        self.positives == 0
            && self.invalid_positive.is_none()
            && self.negatives > 0
            && !self.sample_error
            && !self.simulated
            && !self.synthetic
    }

    fn done(&self) -> bool {
        self.spanned()
            || self.sample_error
            || self.simulated
            || self.broken
            || self.late_first
            || self.deadline
    }
}

/// One sample step on the window's clock: the vector before, the query with its waits, the vector after. The
/// query's outcome is noted first; a sample counts only if the worker was live, the vector held and it ended
/// inside the limit. The offset is taken after the query returned, so a slow query is never credited.
fn observe_step(
    out: &mut Sampled,
    looker: &Looker,
    vector: &dyn Fn() -> Vector,
    open: std::time::Instant,
    limit: Duration,
) {
    let before = vector();
    let looked = looker.look();
    let at = open.elapsed();
    out.note(&looked);
    if at > limit || !looked.live || !before.counts || before != vector() {
        out.discarded += 1;
        return;
    }
    out.take(at, looked.sample, before.reason);
}

/// The loaded sample loop on the test's own thread: the first valid positive within two seconds of the window's
/// opening, then the last one at least [STALL] later, with the gate's hold cap above both. It returns at once after
/// the last positive, so the caller acts with no await between.
async fn sample_loaded(
    looker: &Looker,
    vector: &dyn Fn() -> Vector,
    open: std::time::Instant,
) -> Sampled {
    let mut out = Sampled::default();
    while !out.done() {
        tokio::time::sleep(TICK).await;
        let waited = open.elapsed();
        if waited > HOLD_CAP {
            out.deadline = true;
            break;
        }
        if out.first.is_none() && waited > FIRST_POSITIVE {
            out.late_first = true;
            break;
        }
        observe_step(&mut out, looker, vector, open, HOLD_CAP);
    }
    out
}

/// A fixed window of samples from the window's opening (the unloaded control and the queued controls). A sample
/// that ends after the window proves nothing about it.
async fn sample_for(
    looker: &Looker,
    vector: &dyn Fn() -> Vector,
    open: std::time::Instant,
    window: Duration,
) -> Sampled {
    let mut out = Sampled::default();
    while open.elapsed() < window && !out.sample_error && !out.simulated {
        tokio::time::sleep(TICK).await;
        observe_step(&mut out, looker, vector, open, window);
    }
    out
}

/// Three consecutive live negative samples, 2 ms apart, before the load: anything else is the typed refusal.
async fn baseline(looker: &Looker) -> Result<(), Reason> {
    for _ in 0..3 {
        tokio::time::sleep(TICK).await;
        let looked = looker.look();
        match looked.sample {
            _ if !looked.live => {
                return Err(looker
                    .shared
                    .identity()
                    .reason()
                    .unwrap_or(Reason::HandleProtocol));
            }
            Sample::Negative if !looked.native => return Err(Reason::SimulatedSource),
            Sample::Negative => {}
            Sample::Error => return Err(Reason::SampleError),
            Sample::Simulated => return Err(Reason::SimulatedSource),
            Sample::Positive(_) => return Err(Reason::StaleFlag),
        }
    }
    Ok(())
}

/// Waits (bounded) for an independent observation; false if it was not made. Never a sleep standing in for one.
async fn observed_within(bound: Duration, cond: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + bound;
    while !cond() {
        if std::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(TICK).await;
    }
    true
}

// ---------------------------------------------------------------- the observer wrapper and its gate

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GatePhase {
    /// Everything passes through to the inner adapter.
    #[default]
    Pass,
    /// The next nonempty write poll is the target.
    Armed,
    /// The sample window: no poll reaches the inner adapter.
    Window,
    Released,
}

/// How the first flush result of the target line ended, as a closed category (C1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlushKind {
    /// The adapter completed the write and its flush.
    Completed,
    /// The actual target's own deferred I/O error, of Rust kind BrokenPipe.
    BrokenPipe,
    /// Any other error: it can never stand in for the closed pipe.
    Other,
}

/// The first flush result that reached the inner adapter after the handoff, as the wrapper saw it, with the
/// adapter's own counts at that instant: C1 is judged on this record, before any later cleanup can add to it.
#[derive(Clone)]
struct FlushEnd {
    at: std::time::Instant,
    kind: FlushKind,
    tally: Tally,
    /// Shutdown polls that returned from the inner adapter between the handoff and this result.
    shutdowns: u32,
}

#[derive(Default)]
struct GateState {
    phase: GatePhase,
    /// One waker per method: write, flush, shutdown.
    wakers: [Option<Waker>; 3],
    /// The pendings this gate inserted, per method. They are never pressure evidence.
    inserted: [u32; 3],
    /// The accepted count of the one routed write, if it returned ready with the whole line.
    handoff: Option<usize>,
    /// When the one synchronous poll that handed the target off returned: the origin of every window deadline.
    opened: Option<std::time::Instant>,
    /// When the call's scope ends, and whether less than the margin of it remained at the window's opening.
    scope_end: Option<std::time::Instant>,
    margin_missed: bool,
    route_pending: bool,
    not_target: bool,
    aborted: bool,
    dropped: bool,
    /// When the gate was first released (an abort included), read under the lock: the first instant is kept.
    released_at: Option<std::time::Instant>,
    /// The first release came after the original hold cap from the opening: it is an abort, never a success.
    late_release: bool,
    /// Shutdown polls that returned from the inner adapter after the handoff.
    shutdowns: u32,
    /// The first flush result after the handoff: the target line's own, once [eligible] accepts it.
    flushed: Option<FlushEnd>,
}

impl GateState {
    /// The one place a release is recorded. The first instant is retained; a release later than the exact hold cap
    /// after the recorded opening is late, and a late release is classified as an abort.
    fn record_release(&mut self, now: std::time::Instant, abort: bool) {
        self.phase = GatePhase::Released;
        let first = *self.released_at.get_or_insert(now);
        self.late_release |= self
            .opened
            .is_some_and(|open| first.saturating_duration_since(open) > HOLD_CAP);
        self.aborted |= abort || self.late_release;
    }
}

fn arm_gate(gate: &Mutex<GateState>, scope_end: std::time::Instant) {
    let mut state = relock(gate);
    if state.phase == GatePhase::Pass {
        state.phase = GatePhase::Armed;
        state.scope_end = Some(scope_end);
    }
}

/// Opens the gate. The wakers are taken under the lock and woken after it, so none is lost and none woken twice.
fn release_gate(gate: &Mutex<GateState>, abort: bool) {
    let wakers: Vec<Waker> = {
        let mut state = relock(gate);
        state.record_release(std::time::Instant::now(), abort);
        state.wakers.iter_mut().filter_map(Option::take).collect()
    };
    for waker in wakers {
        waker.wake();
    }
}

/// The origin of the window, once the target was handed off; None if no window ever opened.
fn window_open(gate: &Mutex<GateState>) -> Option<std::time::Instant> {
    relock(gate).opened
}

/// One complete LF-terminated line whose JSON is a tools/call of the given name and arguments.
fn call_line(name: &str, arguments: Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}}))
    .expect("a JSON line");
    line.push(b'\n');
    line
}

/// One complete LF-terminated line whose JSON is the unchanged permitted echo call.
fn is_target_line(buf: &[u8]) -> bool {
    let Some((last, line)) = buf.split_last() else {
        return false;
    };
    if *last != b'\n' || line.contains(&b'\n') {
        return false;
    }
    serde_json::from_slice::<Value>(line).is_ok_and(|m| {
        m["method"] == "tools/call"
            && m["params"]["name"] == "echo"
            && m["params"]["arguments"] == json!({"message": "synthetic"})
    })
}

/// The counting wrapper behind a gate. Only the first nonempty write poll after arming is routed to the Pool, inside
/// one synchronous enter; from the return of that poll until the release no poll reaches the inner adapter, so a
/// write that has been handed off can never be advanced or followed by a second job.
struct Observed {
    inner: Counting,
    gate: Arc<Mutex<GateState>>,
    route: RouteHandle,
}

impl Observed {
    /// Whether the window holds this poll: it then stores its waker and reports a pending of the gate's own.
    fn hold(&self, cx: &mut Context<'_>, slot: usize) -> bool {
        let mut state = relock(&self.gate);
        if state.phase != GatePhase::Window {
            return false;
        }
        state.inserted[slot] += 1;
        state.wakers[slot] = Some(cx.waker().clone());
        true
    }

    /// Keeps the first flush result after the handoff (C1) with the adapter's counts at that instant. The result
    /// itself is passed on unchanged by the caller and no poll is added.
    fn note_flush(&self, result: &io::Result<()>) {
        let at = std::time::Instant::now();
        let tally = relock(&self.inner.tally).clone();
        let mut state = relock(&self.gate);
        if state.handoff.is_none() || state.flushed.is_some() {
            return;
        }
        let kind = match result {
            Ok(()) => FlushKind::Completed,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => FlushKind::BrokenPipe,
            Err(_) => FlushKind::Other,
        };
        let shutdowns = state.shutdowns;
        state.flushed = Some(FlushEnd {
            at,
            kind,
            tally,
            shutdowns,
        });
    }
}

impl AsyncWrite for Observed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.hold(cx, 0) {
            return Poll::Pending;
        }
        let routed = {
            let mut state = relock(&self.gate);
            if state.phase == GatePhase::Armed && !buf.is_empty() {
                let target = is_target_line(buf);
                if !target {
                    state.not_target = true;
                    state.phase = GatePhase::Pass;
                }
                target
            } else {
                false
            }
        };
        let this = &mut *self;
        if !routed {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        }
        let ready = this
            .route
            .enter(|| Pin::new(&mut this.inner).poll_write(cx, buf));
        let now = std::time::Instant::now();
        let mut state = relock(&this.gate);
        match &ready {
            Poll::Ready(Ok(n)) if *n == buf.len() => {
                state.handoff = Some(*n);
                state.opened = Some(now);
                state.margin_missed = state
                    .scope_end
                    .is_none_or(|end| end.saturating_duration_since(now) < SCOPE_MARGIN);
                state.phase = GatePhase::Window;
            }
            _ => {
                state.route_pending = true;
                state.phase = GatePhase::Pass;
            }
        }
        ready
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.hold(cx, 1) {
            return Poll::Pending;
        }
        let ready = Pin::new(&mut self.inner).poll_flush(cx);
        if let Poll::Ready(result) = &ready {
            self.note_flush(result);
        }
        ready
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.hold(cx, 2) {
            return Poll::Pending;
        }
        let ready = Pin::new(&mut self.inner).poll_shutdown(cx);
        if ready.is_ready() {
            let mut state = relock(&self.gate);
            if state.handoff.is_some() {
                state.shutdowns += 1;
            }
        }
        ready
    }
}

impl Drop for Observed {
    fn drop(&mut self) {
        // Not a poll: it is allowed on the abort path and only recorded.
        relock(&self.gate).dropped = true;
    }
}

/// As [pipe_recipient_prefilled], with the production wrapper behind the observer gate, and the prefill optional.
/// The wrapper, the adapter and the peer are the same; only the gate, the one routed poll and a passive record of
/// the first flush and shutdown results are added (the inner results pass through unchanged).
fn pipe_recipient_observed(
    peer: Arc<PipePeer>,
    tally: Arc<Mutex<Tally>>,
    launches: Arc<AtomicUsize>,
    prefill: Option<Arc<Prefill>>,
    gate: Arc<Mutex<GateState>>,
    route: RouteHandle,
) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        launches.fetch_add(1, Ordering::SeqCst);
        let (to_peer_r, to_peer_w) = std::io::pipe()?;
        let (from_peer_r, from_peer_w) = std::io::pipe()?;
        if let Some(prefill) = &prefill {
            prefill.offer(to_peer_w.try_clone()?);
        }
        let (stdin, stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(to_peer_w), OwnedHandle::from(from_peer_r))?;
        let state = peer.clone();
        let owned = Owned::spawn(move || {
            let end = state.serve(to_peer_r, from_peer_w);
            *state.end.lock().unwrap() = Some(end);
        });
        let _ = peer.thread.set(owned);
        Ok::<Pipes, io::Error>((
            Box::new(stdout),
            Box::new(Observed {
                inner: Counting {
                    inner: stdin,
                    tally: tally.clone(),
                },
                gate: gate.clone(),
                route: route.clone(),
            }),
        ))
    }))
}

// ---------------------------------------------------------------- the closed-reader order device (closed-order)

/// The arm of one routed write: set only after the earlier handoffs' flushes were observed complete. The first
/// non-empty write poll after it is the target; the counts of that one poll are kept for the pre-closure facts.
#[derive(Default)]
struct Arm {
    armed: AtomicBool,
    offered: AtomicUsize,
    taken: AtomicUsize,
}

/// The passive routing wrapper of a closed variant over the unchanged adapter: only the armed poll runs inside one
/// `route.enter`, so its write job lands on the Pool behind the gate. Every other poll passes through unchanged,
/// with no inserted pending, hold or extra poll.
struct Routed<W> {
    inner: W,
    arm: Arc<Arm>,
    route: RouteHandle,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Routed<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if buf.is_empty() || !this.arm.armed.swap(false, Ordering::SeqCst) {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        }
        this.arm.offered.store(buf.len(), Ordering::SeqCst);
        let ready = this
            .route
            .enter(|| Pin::new(&mut this.inner).poll_write(cx, buf));
        if let Poll::Ready(Ok(n)) = &ready {
            this.arm.taken.store(*n, Ordering::SeqCst);
        }
        ready
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The Pool, route and gate of one closed variant (only the closed variants of the four held closure controls
/// have one): the target's one write is queued behind a held worker, and the reader's closure is observed before
/// the worker is given back, so the write executes only after a verified closure.
struct Closed {
    life: Owner,
    route: RouteHandle,
    arm: Arc<Arm>,
    /// The adapter's counts when the target was armed.
    base: Tally,
    gate: Option<Arc<Job>>,
}

impl Closed {
    /// The lifecycle owner first (registered with the supervisor), then the published route and the finished warm
    /// job. A variant that is not closed gets None and runs as before.
    async fn start(on: bool) -> Option<Self> {
        if !on {
            return None;
        }
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let route = life.published().await.expect("the Pool started");
        let warmed = route.warm();
        pipe_wait("the Pool's warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        Some(Self {
            life,
            route,
            arm: Arc::default(),
            base: Tally::default(),
            gate: None,
        })
    }

    fn wrap<W>(&self, inner: W) -> Routed<W> {
        Routed {
            inner,
            arm: self.arm.clone(),
            route: self.route.clone(),
        }
    }

    /// The launch with its adapter behind the routing wrapper.
    fn launch(closed: &Option<Self>, launch: Launch) -> Launch {
        let Some(closed) = closed else {
            return launch;
        };
        let Launch::Pipes(open) = launch else {
            panic!("a pipe launch");
        };
        let (arm, route) = (closed.arm.clone(), closed.route.clone());
        Launch::Pipes(Box::new(move |id: &str| {
            let (output, inner) = open(id)?;
            let input: Box<dyn AsyncWrite + Send + Unpin> = Box::new(Routed {
                inner,
                arm: arm.clone(),
                route: route.clone(),
            });
            Ok::<Pipes, io::Error>((output, input))
        }))
    }

    /// As [Self::launch] for the core's stdin.
    fn core(closed: &Option<Self>, launch: CoreLaunch) -> CoreLaunch {
        let Some(closed) = closed else {
            return launch;
        };
        let CoreLaunch::Pipes(open) = launch else {
            panic!("a pipe launch");
        };
        let (arm, route) = (closed.arm.clone(), closed.route.clone());
        CoreLaunch::Pipes(Box::new(move || {
            let mut core = open()?;
            core.input = Box::new(Routed {
                inner: core.input,
                arm: arm.clone(),
                route: route.clone(),
            });
            Ok::<Core, io::Error>(core)
        }))
    }

    /// After the earlier flushes were observed complete: the baseline is taken, the reader's end is watched, one
    /// gate job occupies the only worker and is observed started (its release opens only once the reader's end is
    /// observed), and only then the target is armed.
    async fn hold(
        &mut self,
        tally: &Mutex<Tally>,
        finished: impl Fn() -> bool + Clone + Send + 'static,
        close: impl Fn() + 'static,
    ) {
        self.base = relock(tally).clone();
        self.life.watch(finished.clone());
        let gate = self.route.gate_job(GATE_CAP);
        register_release(hold_release(gate.clone(), Arc::default(), close, finished));
        let started = gate.clone();
        pipe_wait("the occupying job started", move || {
            started.started.load(Ordering::SeqCst)
        })
        .await;
        self.arm.armed.store(true, Ordering::SeqCst);
        self.gate = Some(gate);
    }

    /// The facts before the closure, each named; a missing one fails the selector and nothing is completed or
    /// retried. `took_nothing` is the cell's own observation of its reader.
    async fn queued(&self, label: &str, tally: &Mutex<Tally>, took_nothing: bool) {
        pipe_wait("the adapter's own pending rose above the baseline", || {
            relock(tally).pending > self.base.pending
        })
        .await;
        let t = relock(tally).clone();
        let base = &self.base;
        let (offered, taken) = (
            self.arm.offered.load(Ordering::SeqCst),
            self.arm.taken.load(Ordering::SeqCst),
        );
        let gate = self.gate.as_ref().expect("the gate job");
        let kinds: Vec<JobKind> = self.life.shared.jobs().iter().map(|j| j.kind).collect();
        let failed = unmet(vec![
            (
                self.life.shared.enters.load(Ordering::SeqCst) == 1,
                "one routed enter",
            ),
            (
                kinds == [JobKind::Warm, JobKind::Gate, JobKind::Target],
                "only the warm job, the gate and the routed target",
            ),
            (
                taken > 0 && taken == offered,
                "the routed count is the whole line or frame",
            ),
            (
                t.accepted == base.accepted + taken,
                "accepted rose by exactly that count",
            ),
            (t.due, "the flush is owed"),
            (t.flushed == base.flushed, "no flush completed"),
            (t.write_failed + t.flush_failed == 0, "no counted failure"),
            (took_nothing, "the reader took nothing"),
            (
                gate.started.load(Ordering::SeqCst) && !gate.finished.load(Ordering::SeqCst),
                "the gate job started and unfinished",
            ),
        ]);
        assert!(
            failed.is_empty(),
            "{label}: before the closure, unmet: {failed:?}"
        );
    }

    /// A `PipePeer` reader after the close request: finished, its own end, nothing received, parsed or taken.
    async fn peer_closed(&self, label: &str, peer: &PipePeer, received: usize, parsed: usize) {
        pipe_wait("the closed reader finished", || peer.finished()).await;
        self.release(
            label,
            vec![
                (peer.finished(), "the reader finished"),
                (peer.end() == Some(End::Quit), "the reader's end is Quit"),
                (
                    peer.received.load(Ordering::SeqCst) == received,
                    "the reader received nothing",
                ),
                (peer.lines().len() == parsed, "the reader parsed no line"),
                (
                    peer.prefix_taken.load(Ordering::SeqCst) == 0,
                    "the reader took no prefill",
                ),
            ],
        );
    }

    /// A `Taking` reader after the close request: finished, never released to read, nothing taken, no end event.
    async fn taking_closed(&self, label: &str, taking: &Taking) {
        pipe_wait("the closed reader finished", || taking.finished()).await;
        self.release(
            label,
            vec![
                (taking.finished(), "the reader finished"),
                (
                    !taking.go.load(Ordering::SeqCst),
                    "the reader was never released to read",
                ),
                (taking.bytes().is_empty(), "the reader took nothing"),
                (
                    !taking.eof.load(Ordering::SeqCst)
                        && !taking.broke.load(Ordering::SeqCst)
                        && !taking.overflow.load(Ordering::SeqCst),
                    "the reader saw no eof, read error or overflow",
                ),
            ],
        );
    }

    /// Only observed closure facts release the gate; a release after PLAN_RELEASE voids the control and fails.
    fn release(&self, label: &str, facts: Vec<(bool, &'static str)>) {
        let failed = unmet(facts);
        assert!(
            failed.is_empty(),
            "{label}: closure not observed, unmet: {failed:?}"
        );
        let gate = self.gate.as_ref().expect("the gate job");
        gate.plan_release(true);
        assert!(
            !gate.expired.load(Ordering::SeqCst),
            "{label}: the gate was released after PLAN_RELEASE"
        );
    }

    /// The normal path's teardown, asserted as the p6 busy-worker control does. A failing path asserts nothing
    /// further: the supervisor folds the Pool's record into its ledger and the first failure propagates.
    async fn finish(&self, label: &str) {
        self.life.request_teardown();
        let record = self.life.settled(PIPE_WAIT).await.expect("a Pool record");
        assert_eq!(
            (record.workers, record.signaled, record.starts, record.stops),
            (1, 1, 1, 1),
            "{label}: the Pool's one worker"
        );
        assert_eq!(
            record.unclean(),
            0,
            "{label}: the Pool's record: {record:?}"
        );
        let gate = self.gate.as_ref().expect("the gate job");
        assert!(
            gate.finished.load(Ordering::SeqCst) && !gate.expired.load(Ordering::SeqCst),
            "{label}: the gate job ended by its release"
        );
    }
}

// ---------------------------------------------------------------- the cells' shared rig and vector

/// The facts one cell reads around a sample.
struct WindowCx<'a> {
    shared: &'a PoolShared,
    gate: &'a Mutex<GateState>,
    tally: &'a Mutex<Tally>,
    base: &'a Tally,
    prefill: Option<&'a Prefill>,
    /// The gated recipient's own counters: the bytes it received so far, and whether it is still open and has
    /// taken and parsed nothing of the call.
    recipient: &'a dyn Fn() -> (usize, bool),
}

/// The fact vector of R7 for a cell with the real adapter: the first reason that applies, in the order of the
/// verdict rule, and whether every other fact holds (the target was handed off whole and nothing else moved).
fn window_vector(cx: &WindowCx<'_>) -> Vector {
    let (route_pending, not_target, handoff) = {
        let g = relock(cx.gate);
        (g.route_pending, g.not_target, g.handoff)
    };
    let enters = cx.shared.enters.load(Ordering::SeqCst);
    let jobs = cx.shared.jobs();
    let t = relock(cx.tally).clone();
    let reason = if cx.shared.latch.load(Ordering::SeqCst) {
        Some(Reason::HandleProtocol)
    } else if route_pending || enters != 1 {
        Some(Reason::RouteNotEntered)
    } else if not_target {
        Some(Reason::NotTheTargetLine)
    } else {
        cx.shared
            .identity()
            .reason()
            .or_else(|| ledger_reason(&jobs, JobKind::Target))
    };
    let (received, quiet) = (cx.recipient)();
    let counts = handoff.is_some_and(|n| t.accepted == cx.base.accepted + n)
        && t.write_attempts == cx.base.write_attempts + 1
        && t.flush_attempts == cx.base.flush_attempts
        && t.due
        && quiet
        && cx
            .prefill
            .is_none_or(|p| p.finished() && p.closed.load(Ordering::SeqCst));
    let mut parts = vec![
        cx.shared.starts.load(Ordering::SeqCst) as usize,
        cx.shared.stops.load(Ordering::SeqCst) as usize,
        enters as usize,
        t.write_attempts as usize,
        t.flush_attempts as usize,
        t.accepted,
        received,
    ];
    parts.extend(jobs.iter().map(|j| {
        usize::from(j.started.load(Ordering::SeqCst))
            | (usize::from(j.finished.load(Ordering::SeqCst)) << 1)
            | (usize::from(j.expired.load(Ordering::SeqCst)) << 2)
    }));
    Vector {
        reason,
        counts,
        parts,
    }
}

/// The longest a cell waits for the permitted call once its window is over. A call queued behind an occupying job
/// that an unobserved disposition keeps held ends here, not at its own scope. It never decides the observer gate:
/// that is aborted at its own absolute cap, before any wait for a close confirmation.
const CALL_BOUND: Duration = Duration::from_secs(8);

/// How the permitted call ended inside [CALL_BOUND].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallEnd {
    Succeeded,
    /// The closed-channel failure: the connection closed after the send started.
    Closed,
    /// Any other error.
    Refused,
    /// Still pending at the bound.
    Pending,
}

/// The bounded call's end and the instant its own bound began: the origin of [CALL_BOUND] for the clock check of C1.
struct Called {
    begun: std::time::Instant,
    end: CallEnd,
}

/// The call, bounded: how it ended and when its bound began.
async fn bounded<T>(call: impl Future<Output = Result<T, SendError>>) -> Called {
    let begun = std::time::Instant::now();
    let end = match tokio::time::timeout(CALL_BOUND, call).await {
        Err(_) => CallEnd::Pending,
        Ok(Ok(_)) => CallEnd::Succeeded,
        Ok(Err(SendError::Closed)) => CallEnd::Closed,
        Ok(Err(_)) => CallEnd::Refused,
    };
    Called { begun, end }
}

/// C1: the kind of the target line's own terminal flush result, only if that result is eligible, judged on what was
/// recorded at the result itself. None blocks the claim: the result is absent, late, shared with another write,
/// completed flush or shutdown, or unrelated to the closed pipe. A pending poll is never a result.
fn eligible(gate: &GateState, base: &Tally, begun: std::time::Instant) -> Option<FlushKind> {
    let (end, handoff, opened) = (gate.flushed.as_ref()?, gate.handoff?, gate.opened?);
    let t = &end.tally;
    let (flushed, failed) = if end.kind == FlushKind::Completed {
        (1, 0)
    } else {
        (0, 1)
    };
    let alone = t.write_attempts == base.write_attempts + 1
        && t.accepted == base.accepted + handoff
        && t.write_failed == base.write_failed
        && t.flushed == base.flushed + flushed
        && t.flush_failed == base.flush_failed + failed
        && end.shutdowns == 0;
    // Strictly before both clocks, and neither was restarted by the gate's release or the peer's close.
    let in_time = end.at < opened + WRITE_DEADLINE && end.at < begun + CALL_BOUND;
    (alone && in_time && end.kind != FlushKind::Other).then_some(end.kind)
}

/// The call ended with the closed-channel failure and the first close of the connection was the peer's exit: a
/// timeout, a refusal, a shutdown or a stalled write never counts as the peer closing without a reply.
fn closed_call(end: CallEnd, first_close: Option<SynthClose>) -> bool {
    end == CallEnd::Closed && first_close == Some(SynthClose::Exited)
}

/// The categories of the normal Foreign cell's closed-before-execution proof (C3): closed facts only, never a
/// payload, identity, count or time. They are kept apart from the pressure rejection, which they never feed.
#[derive(Clone, Copy)]
struct Closure {
    /// Foreign had started and had not finished at every sample and when the peer's end was observed.
    held: bool,
    /// Before anything was released the peer had ended with Quit and had neither read, taken, received nor parsed.
    quit_unread: bool,
    /// Foreign's own witness saw the closed peer, not a drained one, and it ended by its release in time.
    quit_release: bool,
    /// The lifecycle recorded one worker start and one stop.
    one_start_stop: bool,
    /// The ledger holds exactly one Target entry; that entry's own started and finished flags prove nothing.
    one_target: bool,
    /// The eligible result of the target's own flush.
    flush: Option<FlushKind>,
    /// The call failed because the connection closed.
    call_closed: bool,
}

fn closure_checks(c: &Closure) -> Vec<(bool, &'static str)> {
    vec![
        (
            c.held,
            "Foreign was started and unfinished at every sample and when the peer's end was observed",
        ),
        (
            c.quit_unread,
            "the peer ended with Quit before the release and read, took, received and parsed nothing",
        ),
        (
            c.quit_release,
            "Foreign's own witness saw the closed peer, not a drained one, and it ended by its release",
        ),
        (
            c.one_start_stop,
            "the lifecycle recorded one worker start and one stop",
        ),
        (c.one_target, "the ledger holds exactly one Target entry"),
        (
            c.flush == Some(FlushKind::BrokenPipe),
            "the target's own terminal flush result was BrokenPipe",
        ),
        (
            c.call_closed,
            "the call failed within its bound because the connection closed",
        ),
    ]
}

/// The terminal predicate of the loaded reader-closed cell (C4), beyond its original ownership checks: the call
/// failed because the peer closed without a reply, and exactly one C1 outcome occurred, the attributable
/// BrokenPipe or a positive local completion. Neither permits a successful call.
fn closed_ending(
    call: CallEnd,
    first_close: Option<SynthClose>,
    flush: Option<FlushKind>,
    replies: usize,
) -> Vec<(bool, &'static str)> {
    vec![
        (
            closed_call(call, first_close),
            "the call failed within its bound because the peer closed without replying",
        ),
        (replies == 0, "the peer gave no reply"),
        (
            matches!(flush, Some(FlushKind::BrokenPipe | FlushKind::Completed)),
            "the target's own flush gave exactly one eligible result: BrokenPipe or a completed write",
        ),
    ]
}

/// The call's end and the target's own flush result, as a cell captured them for the PC1 result line.
type Ended = (CallEnd, Option<FlushKind>);

/// The p4 or p9 result line of one revision (PC1): closed categories only, and None for anything but the closed
/// call with an eligible flush category (BrokenPipe, or a completed write where the selector allows it).
fn pc1_closed_line(
    key: &str,
    modern: bool,
    (call, flush): Ended,
    completed_ok: bool,
) -> Option<String> {
    let flush = match flush? {
        FlushKind::BrokenPipe => "broken-pipe",
        FlushKind::Completed if completed_ok => "completed",
        _ => return None,
    };
    (call == CallEnd::Closed)
        .then(|| format!("pc1 {key} modern={modern} call=closed flush={flush}"))
}

/// The two lines of a selector, one per revision in the order false, true: a missing or extra revision, or an
/// ending outside the grammar, fails the test and no line is written.
fn pc1_closed_lines(
    key: &str,
    seen: &Mutex<Vec<(bool, Ended)>>,
    completed_ok: bool,
) -> Vec<String> {
    let seen = relock(seen);
    assert_eq!(
        seen.iter().map(|(modern, _)| *modern).collect::<Vec<_>>(),
        [false, true],
        "{key}: one ending per revision"
    );
    seen.iter()
        .map(|&(modern, ended)| {
            pc1_closed_line(key, modern, ended, completed_ok)
                .unwrap_or_else(|| panic!("{key} modern={modern}: no closed ending {ended:?}"))
        })
        .collect()
}

/// Writes the PC1 result lines straight to the existing stderr stream, which libtest's output capture does not
/// intercept. Called only after the selector's cell and its supervised cleanup returned and every verdict held; a
/// write failure fails the test.
fn pc1_emit(lines: &[String]) {
    use std::io::Write as _;
    let mut err = std::io::stderr().lock();
    for line in lines {
        writeln!(err, "{line}").expect("a PC1 result line was written");
    }
    err.flush().expect("the PC1 result lines were flushed");
}

/// What the cell may do to the target's recipient: each a single synchronous act, and the observation of its end.
struct Acts<'a> {
    /// The gated recipient starts reading.
    release: &'a dyn Fn(),
    /// The gated recipient closes its end.
    close: &'a dyn Fn(),
    /// The close was observed.
    closed: &'a dyn Fn() -> bool,
}

/// The abort of a window. The observer gate and an occupying job are separate transitions: the recipient is asked
/// to close first and the gate is aborted at once, before any wait for the close to be confirmed, so no failure ever
/// leaves it in the window. The confirmation is then awaited within the peer bound and returned; a missing one is
/// the caller's recorded miss, and it never decides the gate.
async fn abort_window(gate: &Mutex<GateState>, acts: &Acts<'_>) -> bool {
    (acts.close)();
    release_gate(gate, true);
    observed_within(Bounds::STANDARD.peer, || (acts.closed)()).await
}

/// The close after the last positive. The recipient is asked to close and its close is awaited only inside what is
/// left of the hold cap, counted from the window's own opening, and never longer than the peer bound. A missing confirmation is a deadline and a recorded
/// miss, and the gate is aborted then: it is never kept past its cap, whatever the occupying job still does.
async fn close_in_budget(
    gate: &Mutex<GateState>,
    acts: &Acts<'_>,
    open: std::time::Instant,
    sampled: &mut Sampled,
) {
    (acts.close)();
    // Inside what is left of the hold cap and no longer than the peer bound, so the abort still comes before the cap.
    let left = HOLD_CAP
        .saturating_sub(open.elapsed())
        .min(Bounds::STANDARD.peer);
    let closed = observed_within(left, || (acts.closed)()).await;
    sampled.acted(open);
    sampled.deadline |= !closed;
    sampled.unobserved |= !closed;
    release_gate(gate, !sampled.spanned());
}

/// The loaded window, shared by the Gateway cells and the Gateway-free histories. The clock is the gate's own
/// record of the handoff; the first, the span, the hold cap and the scope margin are all enforced against it
/// before the one action. A delayed observer therefore never gets a fresh period. After the last positive the
/// recipient is released (the delayed read) or closed (and observed closed within the cap), with no await between
/// the last positive and the act; anything else aborts.
async fn loaded_window(
    gate: &Mutex<GateState>,
    looker: &Looker,
    vector: &dyn Fn() -> Vector,
    acts: &Acts<'_>,
    release: bool,
) -> Sampled {
    let Some(open) = window_open(gate) else {
        return Sampled {
            unobserved: !abort_window(gate, acts).await,
            ..Sampled::default()
        };
    };
    let mut sampled = if relock(gate).margin_missed {
        Sampled {
            deadline: true,
            ..Sampled::default()
        }
    } else {
        sample_loaded(looker, vector, open).await
    };
    sampled.acted(open);
    if sampled.spanned() && release {
        (acts.release)();
        release_gate(gate, false);
    } else if sampled.spanned() {
        close_in_budget(gate, acts, open, &mut sampled).await;
    } else {
        sampled.unobserved |= !abort_window(gate, acts).await;
    }
    sampled
}

/// Tears the cell's Pool down and applies the verdict rule to the finished facts. The sampled handle is dropped
/// first, so the handle accounting can balance.
async fn conclude(
    life: Owner,
    looker: Looker,
    mut facts: Facts,
    role: Role,
    sampled: &Sampled,
) -> (Ruling, Facts, Option<LifecycleRecord>) {
    drop(looker);
    life.request_teardown();
    let record = life.settled(PIPE_WAIT).await;
    apply_record(&mut facts, record.as_ref());
    (rule(&facts, role, sampled), facts, record)
}

fn unmet(checks: Vec<(bool, &'static str)>) -> Vec<&'static str> {
    checks
        .into_iter()
        .filter(|(held, _)| !held)
        .map(|(_, what)| what)
        .collect()
}

/// One real-adapter cell before its target: the lifecycle owner first, then every actor, the warmed connection, the
/// started worker, the optional prefill, and a negative idle baseline. Nothing is routed yet.
struct PressureRig {
    life: Owner,
    route: RouteHandle,
    looker: Looker,
    peer: Arc<PipePeer>,
    tally: Arc<Mutex<Tally>>,
    launches: Arc<AtomicUsize>,
    prefill: Option<Arc<Prefill>>,
    gate: Arc<Mutex<GateState>>,
    ds: Arc<Downstream>,
    _close: CloseOnDrop,
    base: Tally,
    parsed: usize,
    received: usize,
}

impl PressureRig {
    async fn new(label: &str, modern: bool, loaded: bool) -> Result<Self, Reason> {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let gate: Arc<Mutex<GateState>> = Arc::default();
        let released = gate.clone();
        register_release(move || release_gate(&released, true));
        let peer = PipePeer::generation(true, modern);
        let tally = new_tally();
        let launches = Arc::new(AtomicUsize::new(0));
        let prefill = loaded.then(Prefill::new);
        let watching = peer.clone();
        life.watch(move || watching.finished());
        if let Some(p) = &prefill {
            let watching = p.clone();
            life.watch(move || watching.finished());
        }
        let Some(route) = life.published().await else {
            return Err(if life.record().is_some_and(|r| r.queue_variant) {
                Reason::QueueVariant
            } else {
                Reason::StartupFailed
            });
        };
        let ds = Arc::new(synth_downstream(
            pipe_recipient_observed(
                peer.clone(),
                tally.clone(),
                launches.clone(),
                prefill.clone(),
                gate.clone(),
                route.clone(),
            ),
            true,
        ));
        let close = CloseOnDrop(ds.clone());
        warm(&ds).await;
        assert_eq!(
            launches.load(Ordering::SeqCst),
            1,
            "{label}: one independent start"
        );
        let waiting = peer.clone();
        pipe_wait(
            "the peer answered the list and stopped reading",
            move || waiting.waiting.load(Ordering::SeqCst),
        )
        .await;
        // The negotiation writes are settled: every byte handed off was independently received and no flush is owed.
        let (owed, received_by) = (tally.clone(), peer.clone());
        pipe_wait(
            "every negotiation byte was received and its flush completed",
            move || {
                let t = relock(&owed);
                !t.due && t.accepted == received_by.received.load(Ordering::SeqCst)
            },
        )
        .await;
        let base = relock(&tally).clone();
        let parsed = peer.lines().len();
        let received = peer.received.load(Ordering::SeqCst);
        assert_eq!(base.accepted, received, "{label}: the byte layers agree");
        // The one worker starts on a job with no I/O, and its handle is held by its own start callback.
        let warmed = route.warm();
        let shared = life.shared.clone();
        pipe_wait(
            "the Pool's one worker started and finished the warm job",
            move || warmed.finished.load(Ordering::SeqCst) && shared.primary().is_some(),
        )
        .await;
        let Some(looker) = Looker::native(&life.shared) else {
            return Err(Reason::HandleProtocol);
        };
        // One worker that finished the warm job and has not stopped.
        if let Some(why) = life.shared.identity().reason() {
            return Err(why);
        }
        if let Some(prefill) = &prefill {
            // The one prefill, completed and closed before the real call: no overlap and no duplicate kept alive.
            peer.prefix_len.store(PREFILL, Ordering::SeqCst);
            assert!(prefill.start(), "{label}: the duplicate was available");
            let loading = prefill.clone();
            pipe_wait(
                "the prefill writer completed and closed its duplicate",
                move || loading.closed.load(Ordering::SeqCst),
            )
            .await;
            assert!(
                !prefill.failed.load(Ordering::SeqCst)
                    && prefill.written.load(Ordering::SeqCst) == PREFILL,
                "{label}: the pipe accepted exactly the fixed prefill"
            );
            let ended = prefill.clone();
            pipe_wait("the prefill thread finished", move || ended.finished()).await;
            assert!(
                prefill.reclaim(Duration::ZERO),
                "{label}: the prefill thread's join outcome is a clean return"
            );
            {
                let t = relock(&tally);
                assert_eq!(
                    (t.accepted, t.write_attempts, t.due),
                    (base.accepted, base.write_attempts, false),
                    "{label}: the prefill went around the Gateway's adapter"
                );
            }
            assert_eq!(peer.lines().len(), parsed, "{label}: nothing was parsed");
            assert_eq!(
                peer.received.load(Ordering::SeqCst),
                received,
                "{label}: the gated peer read nothing"
            );
        }
        baseline(&looker).await?;
        Ok(Self {
            life,
            route,
            looker,
            peer,
            tally,
            launches,
            prefill,
            gate,
            ds,
            _close: close,
            base,
            parsed,
            received,
        })
    }

    /// The vector of the window as this rig's recipient sees it.
    fn vector(&self) -> Vector {
        let recipient = || {
            let received = self.peer.received.load(Ordering::SeqCst);
            let quiet = received == self.received
                && self.peer.lines().len() == self.parsed
                && self.peer.prefix_taken.load(Ordering::SeqCst) == 0
                && !self.peer.finished()
                && self.peer.end().is_none();
            (received, quiet)
        };
        window_vector(&WindowCx {
            shared: &self.life.shared,
            gate: &self.gate,
            tally: &self.tally,
            base: &self.base,
            prefill: self.prefill.as_deref(),
            recipient: &recipient,
        })
    }

    /// The Gateway's own close, then the peer's and the prefill's ends and the wrapper's, as the cell planned them.
    /// The gate is aborted only on a plan that aborts it.
    async fn closing(&self, peer_ends: End, aborted: bool) -> Vec<(bool, &'static str)> {
        self.ds.shutdown().await;
        let ended = observed_within(PIPE_WAIT, || self.peer.finished()).await;
        // The wrapper's drop is the writer task's own last act after the close or the failure: observed, not assumed.
        let dropped = observed_within(PIPE_WAIT, || relock(&self.gate).dropped).await;
        let was_aborted = relock(&self.gate).aborted;
        vec![
            (
                ended && self.peer.end() == Some(peer_ends),
                "the peer ended as the cell planned",
            ),
            (
                self.prefill
                    .as_ref()
                    .is_none_or(|p| p.finished() && p.closed.load(Ordering::SeqCst)),
                "the prefill actor is gone",
            ),
            (
                self.launches.load(Ordering::SeqCst) == 1,
                "one launch, no relaunch",
            ),
            (
                dropped && was_aborted == aborted,
                "the wrapper was dropped by the Gateway's close and the gate was aborted only as planned",
            ),
        ]
    }
}

// ---------------------------------------------------------------- the loaded cells

/// One loaded cell for one peer generation: the real adapter, the existing prefill and unchanged permitted call.
/// The target write is routed to the Pool; the gate keeps the inner adapter untouched while the worker's flag is
/// sampled; only after the last positive the peer is released (the delayed read) or closed (the reader closed), and
/// the independently observed terminal outcome follows, then one more sample of the same worker.
async fn observed_cell(release: bool, modern: bool) -> Option<Ended> {
    let label = format!("pressure release={release} modern={modern}");
    let rig = PressureRig::new(&label, modern, true)
        .await
        .unwrap_or_else(|why| panic!("{label}: BLOCKED({why:?})"));
    arm_gate(&rig.gate, std::time::Instant::now() + CALL_SCOPE);
    let scope = rig.ds.begin(Instant::now() + CALL_SCOPE);
    let target = echo_target();
    let call = bounded(scope.call_tool(&target, echo_params()));
    let control = async {
        let gate = rig.gate.clone();
        pipe_wait("the routed write returned", move || {
            relock(&gate).phase != GatePhase::Armed
        })
        .await;
        let go = || rig.peer.go.store(true, Ordering::SeqCst);
        let quit = || rig.peer.quit.store(true, Ordering::SeqCst);
        let closed = || rig.peer.finished();
        let acts = Acts {
            release: &go,
            close: &quit,
            closed: &closed,
        };
        let vector = || rig.vector();
        loaded_window(&rig.gate, &rig.looker, &vector, &acts, release).await
    };
    let (result, mut sampled) = tokio::join!(call, control);
    let mut checks: Vec<(bool, &'static str)> = Vec::new();
    let mut ended = None;
    if sampled.spanned() && release {
        let (ending, started) = (rig.tally.clone(), rig.base.clone());
        let flushed = observed_within(PIPE_WAIT, move || {
            let t = relock(&ending);
            t.flushed > started.flushed && !t.due
        })
        .await;
        let t = relock(&rig.tally).clone();
        let lines = rig.peer.lines();
        checks.extend([
            (
                result.end == CallEnd::Succeeded,
                "the delayed read completed the call",
            ),
            (flushed, "the real flush completed after the release"),
            (
                t.write_attempts > rig.base.write_attempts && t.accepted > rig.base.accepted,
                "the write reached the adapter",
            ),
            (t.write_failed + t.flush_failed == 0, "no adapter failure"),
            (
                rig.peer.received.load(Ordering::SeqCst) == t.accepted,
                "every byte handed off was received",
            ),
            (
                rig.peer.prefix_taken.load(Ordering::SeqCst) == PREFILL
                    && rig.peer.prefix_ok.load(Ordering::SeqCst),
                "the exact prefill was consumed whole before the next line",
            ),
            (lines.len() == rig.parsed + 1, "one call, no replay"),
            (
                lines.last().is_some_and(|l| {
                    l["method"] == "tools/call"
                        && l["params"]["name"] == "echo"
                        && l["params"]["arguments"] == json!({"message": "synthetic"})
                }),
                "the permitted request, unpadded",
            ),
            (
                rig.ds.counters().cancelled.load(Ordering::Relaxed) == 0,
                "an answered call owes no cancel",
            ),
        ]);
        sampled.end(rig.looker.look());
    } else if sampled.spanned() {
        // The target's own flush result is awaited before the scope or the rig can end it (C1, C4).
        observed_within(PIPE_WAIT, || relock(&rig.gate).flushed.is_some()).await;
        let flush = eligible(&relock(&rig.gate), &rig.base, result.begun);
        ended = Some((result.end, flush));
        let t = relock(&rig.tally).clone();
        checks.extend(closed_ending(
            result.end,
            rig.ds.closed(),
            flush,
            rig.peer.replied.load(Ordering::SeqCst),
        ));
        checks.extend([
            (
                t.write_attempts > rig.base.write_attempts && t.accepted > rig.base.accepted,
                "the write reached the adapter",
            ),
            (rig.peer.lines().len() == rig.parsed, "no call was parsed"),
            (
                rig.peer.received.load(Ordering::SeqCst) == rig.received,
                "none of the call was received",
            ),
            (
                rig.peer.prefix_taken.load(Ordering::SeqCst) == 0,
                "none of the prefill was consumed",
            ),
        ]);
        sampled.end(rig.looker.look());
    }
    drop(scope);
    checks.extend(
        rig.closing(if release { End::Eof } else { End::Quit }, false)
            .await,
    );
    let failed = unmet(checks);
    let facts = with_gate(
        pool_facts(
            &rig.life.shared,
            &sampled,
            JobKind::Target,
            Some(failed.is_empty()),
        ),
        &rig.gate,
    );
    let PressureRig { life, looker, .. } = rig;
    let (ruling, facts, record) = conclude(life, looker, facts, Role::Loaded, &sampled).await;
    assert_eq!(
        ruling,
        Ruling::Candidate,
        "{label}: {facts:?}; sampled {sampled:?}; unmet terminal facts {failed:?}; record {record:?}"
    );
    assert!(
        record.is_some_and(|r| r.shutdown_returned),
        "{label}: the Pool's lifecycle thread stored its record"
    );
    ended
}

#[tokio::test]
async fn controls_b4_pressure_v2_observed_delayed_read() {
    run_pipe_cell(async {
        for modern in [false, true] {
            observed_cell(true, modern).await;
        }
    })
    .await;
}

#[tokio::test]
async fn controls_b4_pressure_v2_observed_reader_closed() {
    let seen: Arc<Mutex<Vec<(bool, Ended)>>> = Arc::default();
    let sink = seen.clone();
    run_pipe_cell(async move {
        for modern in [false, true] {
            let ended = observed_cell(false, modern).await;
            relock(&sink).push((modern, ended.expect("the closed ending was captured")));
        }
    })
    .await;
    pc1_emit(&pc1_closed_lines("p9", &seen, true));
}

// ---------------------------------------------------------------- the unloaded contrast

/// The same cell without the prefill: the routed write completes at once, so the window shows no positive sample;
/// the gate then opens, the write and the flush complete while the peer is still gated and has received nothing,
/// and only then the peer is released and the full call, reply and EOF follow.
async fn unloaded_cell(modern: bool) {
    let label = format!("unloaded modern={modern}");
    let rig = PressureRig::new(&label, modern, false)
        .await
        .unwrap_or_else(|why| panic!("{label}: BLOCKED({why:?})"));
    arm_gate(&rig.gate, std::time::Instant::now() + CALL_SCOPE);
    let scope = rig.ds.begin(Instant::now() + CALL_SCOPE);
    let target = echo_target();
    let call = bounded(scope.call_tool(&target, echo_params()));
    let control = async {
        let gate = rig.gate.clone();
        pipe_wait("the routed write returned", move || {
            relock(&gate).phase != GatePhase::Armed
        })
        .await;
        let mut sampled = Sampled::default();
        let mut completed_gated = false;
        if let Some(open) = window_open(&rig.gate) {
            let vector = || rig.vector();
            sampled = sample_for(&rig.looker, &vector, open, STALL).await;
            sampled.acted(open);
            release_gate(&rig.gate, sampled.deadline);
            let (ending, started) = (rig.tally.clone(), rig.base.clone());
            completed_gated = observed_within(PIPE_WAIT, move || {
                let t = relock(&ending);
                t.flushed > started.flushed && !t.due
            })
            .await
                && rig.peer.received.load(Ordering::SeqCst) == rig.received
                && rig.peer.lines().len() == rig.parsed
                && !rig.peer.finished();
        } else {
            release_gate(&rig.gate, true);
        }
        rig.peer.go.store(true, Ordering::SeqCst);
        (sampled, completed_gated)
    };
    let (result, (mut sampled, completed_gated)) = tokio::join!(call, control);
    let lines = rig.peer.lines();
    let t = relock(&rig.tally).clone();
    let mut checks = vec![
        (
            completed_gated,
            "write and flush completed while the peer was gated",
        ),
        (
            result.end == CallEnd::Succeeded,
            "the full call completed after the release",
        ),
        (
            rig.peer.replied.load(Ordering::SeqCst) == 1,
            "the peer answered the one call",
        ),
        (
            rig.peer.received.load(Ordering::SeqCst) == t.accepted,
            "every byte handed off was received",
        ),
        (lines.len() == rig.parsed + 1, "one call, no replay"),
    ];
    sampled.end(rig.looker.look());
    drop(scope);
    checks.extend(rig.closing(End::Eof, false).await);
    let failed = unmet(checks);
    let facts = with_gate(
        pool_facts(
            &rig.life.shared,
            &sampled,
            JobKind::Target,
            Some(failed.is_empty()),
        ),
        &rig.gate,
    );
    let PressureRig { life, looker, .. } = rig;
    let (ruling, facts, record) = conclude(life, looker, facts, Role::Quiet, &sampled).await;
    assert_eq!(
        ruling,
        Ruling::Candidate,
        "{label}: {facts:?}; sampled {sampled:?}; unmet facts {failed:?}; record {record:?}"
    );
}

#[tokio::test]
async fn controls_b4_pressure_v2_unloaded_gated() {
    run_pipe_cell(async {
        for modern in [false, true] {
            unloaded_cell(modern).await;
        }
    })
    .await;
}

// ---------------------------------------------------------------- the queued-target controls

/// How a queued control ends: the full window and the planned ending, or an abort at once or during sampling.
/// Every plan closes or drains the target's peer endpoint first and only then releases the occupying job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    Normal,
    AbortAtHandoff,
    AbortSampling,
}

/// A loaded cell in which a deliberately held job occupies the only worker before the target is routed, so the
/// target is accepted but queued. The poll history, the accepted count, the owed flush and the occupying job are
/// asserted from what the unchanged gate exposes (never an inserted pending), the verdict is the typed rejection
/// whatever the sample says, and the cell then ends in the order of R8. A queued job is never assumed to be
/// discarded: the target's peer endpoint is drained or closed, and that is observed, before the occupying job is
/// released, on every exit.
async fn queued_cell(foreign: bool, modern: bool, plan: Plan) -> Option<Ended> {
    let label = format!("queued foreign={foreign} modern={modern} plan={plan:?}");
    let rig = PressureRig::new(&label, modern, true)
        .await
        .unwrap_or_else(|why| panic!("{label}: BLOCKED({why:?})"));
    let own_end: Arc<Mutex<Option<std::io::PipeWriter>>> = Arc::default();
    let held = if foreign {
        let (reader, writer) = std::io::pipe().expect("an own pipe");
        *relock(&own_end) = Some(writer);
        rig.route.foreign_job(reader)
    } else {
        rig.route.gate_job(GATE_CAP)
    };
    let (arranging, probing, witnessing) = (rig.peer.clone(), rig.peer.clone(), rig.peer.clone());
    held.witness(move || peer_gone(&witnessing));
    register_release(hold_release(
        held.clone(),
        own_end.clone(),
        move || arranging.quit.store(true, Ordering::SeqCst),
        move || peer_gone(&probing),
    ));
    let started = held.clone();
    pipe_wait("the occupying job started", move || {
        started.started.load(Ordering::SeqCst)
    })
    .await;
    arm_gate(&rig.gate, std::time::Instant::now() + CALL_SCOPE);
    let scope = rig.ds.begin(Instant::now() + CALL_SCOPE);
    let target = echo_target();
    let call = bounded(scope.call_tool(&target, echo_params()));
    let closes = foreign || plan != Plan::Normal;
    let unfinished =
        || held.started.load(Ordering::SeqCst) && !held.finished.load(Ordering::SeqCst);
    let held_through = std::cell::Cell::new(true);
    let control = async {
        let gate = rig.gate.clone();
        pipe_wait("the routed write returned", move || {
            relock(&gate).phase != GatePhase::Armed
        })
        .await;
        let mut sampled = Sampled::default();
        let mut checks: Vec<(bool, &'static str)> = Vec::new();
        if let Some(open) = window_open(&rig.gate) {
            let observe = match plan {
                Plan::Normal => STALL,
                Plan::AbortAtHandoff => Duration::ZERO,
                Plan::AbortSampling => Duration::from_millis(50),
            };
            let vector = || {
                held_through.set(held_through.get() && unfinished());
                rig.vector()
            };
            sampled = sample_for(&rig.looker, &vector, open, observe).await;
            sampled.acted(open);
            let t = relock(&rig.tally).clone();
            let (handoff, inserted) = {
                let g = relock(&rig.gate);
                (g.handoff, g.inserted)
            };
            checks.extend([
                (
                    held.started.load(Ordering::SeqCst) && !held.finished.load(Ordering::SeqCst),
                    "the occupying job held the only worker through the window",
                ),
                (
                    handoff.is_some_and(|n| t.accepted == rig.base.accepted + n),
                    "the accepted count rose by the whole line",
                ),
                (t.due, "the flush is owed"),
                (
                    t.write_attempts == rig.base.write_attempts + 1
                        && t.flush_attempts == rig.base.flush_attempts,
                    "one routed inner write poll and no inner poll after it",
                ),
                (
                    t.pending == rig.base.pending && t.flushed == rig.base.flushed,
                    "no real flush observation",
                ),
                (
                    plan != Plan::Normal || inserted[1] >= 1,
                    "the gate's own pendings are counted apart",
                ),
                (
                    rig.peer.lines().len() == rig.parsed
                        && rig.peer.received.load(Ordering::SeqCst) == rig.received
                        && rig.peer.prefix_taken.load(Ordering::SeqCst) == 0,
                    "the gated peer received nothing of the call",
                ),
            ]);
        }
        // The peer's disposition is arranged first (closed, or draining). The observer gate and the occupying job are
        // separate transitions: an aborting plan aborts the gate at once; the normal plan releases it within the
        // remaining hold budget of its own opening and aborts it on a missing confirmation (a recorded miss). Only an
        // observed disposition releases the occupying job and the foreign pipe's end.
        let peer = rig.peer.clone();
        if closes {
            peer.quit.store(true, Ordering::SeqCst);
        } else {
            peer.go.store(true, Ordering::SeqCst);
        }
        let seen = || {
            if closes {
                peer.finished()
            } else {
                peer.prefix_taken.load(Ordering::SeqCst) == PREFILL
            }
        };
        let mut disposed;
        if plan == Plan::Normal {
            let left = window_open(&rig.gate).map_or(Duration::ZERO, |open| {
                HOLD_CAP.saturating_sub(open.elapsed())
            });
            disposed = observed_within(left, &seen).await;
            release_gate(&rig.gate, !disposed);
            sampled.unobserved |= !disposed;
            if !disposed {
                disposed = observed_within(PIPE_WAIT, &seen).await;
            }
        } else {
            release_gate(&rig.gate, true);
            disposed = observed_within(PIPE_WAIT, &seen).await;
        }
        // The peer's end and Foreign as they stood when the end was observed, before anything is released (C3).
        let quit_unread = peer.end() == Some(End::Quit)
            && peer.prefix_taken.load(Ordering::SeqCst) == 0
            && peer.received.load(Ordering::SeqCst) == rig.received
            && peer.lines().len() == rig.parsed;
        let still_held = unfinished();
        checks.push((
            disposed,
            "the peer was observed closed or draining before the release",
        ));
        if held.plan_release(disposed) {
            drop(relock(&own_end).take());
        } else {
            sampled.unobserved = true;
        }
        (sampled, checks, (quit_unread, still_held))
    };
    let (result, (mut sampled, mut checks, (quit_unread, still_held))) =
        tokio::join!(call, control);
    let t = relock(&rig.tally).clone();
    if closes {
        let (adapter, started) = (rig.tally.clone(), rig.base.clone());
        let failed = observed_within(PIPE_WAIT, move || {
            let t = relock(&adapter);
            t.write_failed + t.flush_failed > started.write_failed + started.flush_failed
        })
        .await;
        checks.extend([
            (
                matches!(result.end, CallEnd::Closed | CallEnd::Refused),
                "the queued target failed once its reader was gone",
            ),
            (failed, "the adapter reported its own failure"),
            (rig.peer.lines().len() == rig.parsed, "no call was parsed"),
        ]);
    } else {
        let (ending, started) = (rig.tally.clone(), rig.base.clone());
        let flushed = observed_within(PIPE_WAIT, move || {
            let t = relock(&ending);
            t.flushed > started.flushed && !t.due
        })
        .await;
        checks.extend([
            (
                result.end == CallEnd::Succeeded,
                "the queued target completed after the release",
            ),
            (flushed, "the flush completed after the release"),
            (t.write_failed + t.flush_failed == 0, "no adapter failure"),
            (
                rig.peer.lines().len() == rig.parsed + 1,
                "the full call reached the peer",
            ),
            (
                rig.peer.received.load(Ordering::SeqCst) == t.accepted,
                "every byte handed off was received",
            ),
            (
                rig.peer.replied.load(Ordering::SeqCst) == 1,
                "the peer answered the one call",
            ),
        ]);
    }
    let mut closure = None;
    let mut ended = None;
    if foreign && plan == Plan::Normal {
        checks.push((
            sampled.invalid_positive == Some(Reason::ForeignIo),
            "the foreign read showed a positive that was refused as invalid",
        ));
        // C3: the closed-before-execution facts. The target's own flush result is awaited before the scope or the
        // rig can end it, and none of this feeds the rejection above.
        observed_within(PIPE_WAIT, || relock(&rig.gate).flushed.is_some()).await;
        let flush = eligible(&relock(&rig.gate), &rig.base, result.begun);
        let jobs = rig.life.shared.jobs();
        let targets = jobs.iter().filter(|j| j.kind == JobKind::Target).count();
        ended = Some((result.end, flush));
        closure = Some(Closure {
            held: held_through.get() && still_held,
            quit_unread,
            quit_release: *relock(&held.freed) == Some(true)
                && rig.peer.prefix_taken.load(Ordering::SeqCst) == 0
                && held.finished.load(Ordering::SeqCst)
                && !held.expired.load(Ordering::SeqCst),
            // Set once the lifecycle's record exists.
            one_start_stop: false,
            one_target: targets == 1,
            flush,
            call_closed: closed_call(result.end, rig.ds.closed()),
        });
    }
    checks.extend([
        (
            held.finished.load(Ordering::SeqCst) && !held.expired.load(Ordering::SeqCst),
            "the occupying job ended by its release, in time",
        ),
        (
            held.peer_done.load(Ordering::SeqCst),
            "the occupying job was released only after the peer's disposition was observed",
        ),
        (
            *relock(&held.freed) == Some(true),
            "the job itself saw the peer endpoint closed or draining at the instant it freed the worker",
        ),
    ]);
    sampled.end(rig.looker.look());
    checks.push((
        sampled.terminal == Terminal::Negative,
        "the flag is negative after the end",
    ));
    drop(scope);
    checks.extend(
        rig.closing(
            if closes { End::Quit } else { End::Eof },
            plan != Plan::Normal,
        )
        .await,
    );
    let failed = unmet(checks);
    let facts = with_gate(
        pool_facts(&rig.life.shared, &sampled, JobKind::Target, None),
        &rig.gate,
    );
    let PressureRig { life, looker, .. } = rig;
    let (ruling, facts, record) = conclude(life, looker, facts, Role::Loaded, &sampled).await;
    let expected = if foreign {
        Reason::ForeignIo
    } else {
        Reason::UnaccountedJob
    };
    assert_eq!(
        ruling,
        Ruling::Rejected(expected),
        "{label}: {facts:?}; sampled {sampled:?}"
    );
    let one_start_stop = record.as_ref().map(|r| (r.starts, r.stops)) == Some((1, 1));
    assert!(
        failed.is_empty() && !facts.unclean && one_start_stop,
        "{label}: unmet facts {failed:?}; clean teardown with one worker: {}",
        !facts.unclean
    );
    // The normal Foreign cell's closed-before-execution facts are asserted apart from its rejection (C3).
    if let Some(mut closure) = closure {
        closure.one_start_stop = one_start_stop;
        let missing = unmet(closure_checks(&closure));
        assert!(
            missing.is_empty(),
            "{label}: unmet closed-before-execution facts {missing:?}"
        );
    }
    ended
}

#[tokio::test]
async fn controls_b4_pressure_probe_rejects_unstarted() {
    run_pipe_cell(async {
        for modern in [false, true] {
            queued_cell(false, modern, Plan::Normal).await;
        }
        // An abort at once and one during sampling: the peer is still closed first and observed.
        queued_cell(false, true, Plan::AbortAtHandoff).await;
        queued_cell(false, false, Plan::AbortSampling).await;
    })
    .await;
}

#[tokio::test]
async fn controls_b4_pressure_probe_rejects_foreign_io() {
    let seen: Arc<Mutex<Vec<(bool, Ended)>>> = Arc::default();
    let sink = seen.clone();
    run_pipe_cell(async move {
        for modern in [false, true] {
            let ended = queued_cell(true, modern, Plan::Normal).await;
            relock(&sink).push((modern, ended.expect("the normal cell captured its ending")));
        }
        queued_cell(true, false, Plan::AbortAtHandoff).await;
        queued_cell(true, true, Plan::AbortSampling).await;
    })
    .await;
    pc1_emit(&pc1_closed_lines("p4", &seen, false));
}

/// The worker exits by its keep-alive and is natively confirmed exited, then the routed write starts a second
/// worker: the identity is replaced, both handles are waited on and closed, and the verdict is the rejection. Every
/// wait here goes through the latch, so a failed one could not pass unseen.
#[tokio::test]
async fn controls_b4_pressure_probe_rejects_replaced_worker() {
    run_pipe_cell(async {
        let life = Lifecycle::start(
            Inject::default(),
            Bounds::STANDARD,
            Duration::from_millis(50),
        );
        let route = life.published().await.expect("the Pool started");
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        let first = life.shared.primary().expect("the first worker's handle");
        let (watched, shared) = (first.clone(), life.shared.clone());
        pipe_wait(
            "the first worker exited and its native exit was confirmed",
            move || shared.note_wait(watched.wait(0)) == Wait::Signaled,
        )
        .await;
        let (read_end, write_end) = std::io::pipe().expect("an own pipe");
        let (out_read, _out_write) = std::io::pipe().expect("an own pipe");
        let (mut stdin, _stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(write_end), OwnedHandle::from(out_read))
                .expect("the production pipe wrapper");
        let mut cx = Context::from_waker(Waker::noop());
        let polled = route.enter(|| Pin::new(&mut stdin).poll_write(&mut cx, &[b'x'; 64]));
        assert!(
            matches!(polled, Poll::Ready(Ok(64))),
            "the handoff was ready"
        );
        let shared = life.shared.clone();
        pipe_wait("the routed write started a second worker", move || {
            shared.starts.load(Ordering::SeqCst) == 2
        })
        .await;
        let sampled = Sampled::default();
        let facts = pool_facts(&life.shared, &sampled, JobKind::Target, None);
        assert_eq!(
            rule(&facts, Role::Loaded, &sampled),
            Ruling::Rejected(Reason::WorkerReplaced),
            "the replaced worker is refused"
        );
        assert_eq!(
            ledger_reason(&life.shared.jobs(), JobKind::Target),
            None,
            "the ledger itself is exactly Warm, then Target"
        );
        std::future::poll_fn(|cx| Pin::new(&mut stdin).poll_flush(cx))
            .await
            .expect("the one flush");
        drop(first);
        life.request_teardown();
        let record = life.settled(PIPE_WAIT).await.expect("a record");
        assert_eq!(
            (record.workers, record.signaled, record.starts, record.stops),
            (2, 2, 2, 2),
            "both workers were natively confirmed exited"
        );
        assert_eq!(
            (record.opened, record.closed, record.latch, record.unclean()),
            (2, 2, false, 0),
            "both handles were accounted for and closed, and no wait failed"
        );
        drop(read_end);
    })
    .await;
}

// ---------------------------------------------------------------- the capability control

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// Loaded, then the reader drains.
    Drained,
    /// Loaded, then the reader closes.
    Closed,
    /// No prefill: the same write completes.
    Unloaded,
}

/// The fact vector of the capability cell, which has no Gateway and no target: Warm finished, then the one
/// Capability job, on the one worker, with the gated reader having taken nothing; a loaded write is unfinished.
fn capability_vector(shared: &PoolShared, job: &Job, taking: &Taking, loaded: bool) -> Vector {
    let reason = if shared.latch.load(Ordering::SeqCst) {
        Some(Reason::HandleProtocol)
    } else {
        shared
            .identity()
            .reason()
            .or_else(|| ledger_reason(&shared.jobs(), JobKind::Capability))
    };
    let finished = job.finished.load(Ordering::SeqCst);
    let bytes = taking.bytes().len();
    Vector {
        reason,
        counts: bytes == 0 && (!loaded || !finished),
        parts: vec![
            shared.starts.load(Ordering::SeqCst) as usize,
            shared.stops.load(Ordering::SeqCst) as usize,
            usize::from(finished),
            bytes,
        ],
    }
}

/// What the end of one capability shape was observed to be.
#[derive(Clone, Copy)]
struct CapEnding {
    /// The write had finished while the reader was still gated, before its release or close.
    finished_gated: bool,
    finished: bool,
    failed: bool,
    /// The failure was of kind BrokenPipe and no other kind.
    broken_pipe: bool,
    /// The bytes the independent reader took, and whether it ended on a clean end of stream.
    captured: usize,
    clean_eof: bool,
    /// The reader's own close was observed.
    reader_closed: bool,
    /// The reader never attempted a read: its gate was never opened before it ended.
    unread: bool,
    /// The reader ended on a read error or an overflow.
    read_failed: bool,
}

/// What each shape must have shown at its end, besides the sampled flag. An unloaded write that finishes only after
/// the reader's release, and a short or failed capture, fail here.
fn ending_checks(shape: Shape, e: &CapEnding) -> Vec<(bool, &'static str)> {
    match shape {
        Shape::Drained => vec![
            (
                !e.finished_gated,
                "the loaded write was unfinished while the reader was gated",
            ),
            (
                e.finished && !e.failed,
                "the write completed once the reader drained",
            ),
            (
                e.captured == PREFILL + CAPABILITY_LINE,
                "the reader took exactly the fixed bytes",
            ),
            (e.clean_eof, "the reader ended on a clean end of stream"),
        ],
        Shape::Closed => vec![
            (
                !e.finished_gated,
                "the loaded write was unfinished while the reader was gated",
            ),
            (
                e.reader_closed && e.unread,
                "the reader ended by the intentional close and never attempted a read",
            ),
            (
                e.captured == 0 && !e.clean_eof && !e.read_failed,
                "the reader took nothing and showed no clean end or read failure in place of the close",
            ),
            (
                e.finished && e.failed == e.broken_pipe,
                "the write returned its whole input or BrokenPipe and nothing else",
            ),
        ],
        Shape::Unloaded => vec![
            (
                e.finished_gated && !e.failed,
                "the unloaded write completed while the reader was still gated",
            ),
            (
                e.captured == CAPABILITY_LINE,
                "the reader took exactly the fixed line",
            ),
            (e.clean_eof, "the reader ended on a clean end of stream"),
        ],
    }
}

/// The p1 result line (PC1): the closed category of the write job's return, local completion or BrokenPipe, and
/// None for anything else.
fn pc1_write_line(e: &CapEnding) -> Option<String> {
    let write = match (e.finished, e.failed, e.broken_pipe) {
        (true, false, false) => "completed",
        (true, true, true) => "broken-pipe",
        _ => return None,
    };
    Some(format!("pc1 p1 write={write}"))
}

/// One own cell of R8 on a Pool worker, with an own pipe pair and a gated own reader: the idle baseline, the load
/// (the existing 4096-byte prefill) and then one own write of a fixed 256-byte line. A loaded write must show the
/// first and the last positive, 250 ms apart, with the reader gated and the write unfinished, then end as drained
/// or failed with a negative sample afterwards; the unloaded write finishes while the reader is still gated, with
/// no positive. The verdict is the one rule, with the capability role (loaded) or the contrast role (unloaded).
async fn capability_cell(shape: Shape) -> (Ruling, Vec<&'static str>, Option<CapEnding>) {
    let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
    let Some(route) = life.published().await else {
        return (Ruling::Blocked(Reason::StartupFailed), Vec::new(), None);
    };
    let (reader, writer) = std::io::pipe().expect("an own pipe");
    let taking = Taking::start(reader, false);
    let watching = taking.clone();
    life.watch(move || watching.finished());
    let loaded = shape != Shape::Unloaded;
    let prefill = Prefill::new();
    let watching = prefill.clone();
    life.watch(move || watching.finished());
    let warmed = route.warm();
    pipe_wait("the warm job finished", move || {
        warmed.finished.load(Ordering::SeqCst)
    })
    .await;
    let Some(looker) = Looker::native(&life.shared) else {
        return (Ruling::Blocked(Reason::HandleProtocol), Vec::new(), None);
    };
    if loaded {
        prefill.offer(writer.try_clone().expect("a duplicate"));
        assert!(prefill.start(), "the duplicate was available");
        let loading = prefill.clone();
        pipe_wait(
            "the prefill completed and closed its duplicate",
            move || loading.closed.load(Ordering::SeqCst),
        )
        .await;
        assert_eq!(prefill.written.load(Ordering::SeqCst), PREFILL);
    }
    if let Err(why) = baseline(&looker).await {
        return (Ruling::Blocked(why), Vec::new(), None);
    }
    let open = std::time::Instant::now();
    let job = route.capability_job(writer);
    let vector = || capability_vector(&life.shared, &job, &taking, loaded);
    let mut sampled = if loaded {
        sample_loaded(&looker, &vector, open).await
    } else {
        sample_for(&looker, &vector, open, STALL).await
    };
    sampled.acted(open);
    // The reader's act comes only now, and the write's state at this instant is what it was while sampled.
    let finished_gated = job.finished.load(Ordering::SeqCst);
    let reader_closed = if shape == Shape::Closed {
        taking.quit.store(true, Ordering::SeqCst);
        observed_within(PIPE_WAIT, || taking.finished()).await
    } else {
        taking.release();
        observed_within(PIPE_WAIT, || taking.finished()).await;
        false
    };
    let finished = observed_within(PIPE_WAIT, || job.finished.load(Ordering::SeqCst)).await;
    let ending = CapEnding {
        finished_gated,
        finished,
        failed: job.failed.load(Ordering::SeqCst),
        broken_pipe: job.broken_pipe.load(Ordering::SeqCst),
        captured: taking.bytes().len(),
        clean_eof: taking.clean(),
        reader_closed,
        // The reader's gate opens only on a release, and the supervisor's own comes after this body.
        unread: !taking.go.load(Ordering::SeqCst),
        read_failed: taking.broke.load(Ordering::SeqCst) || taking.overflow.load(Ordering::SeqCst),
    };
    sampled.end(looker.look());
    let failed = unmet(ending_checks(shape, &ending));
    let role = if loaded {
        Role::Capability
    } else {
        Role::Quiet
    };
    let facts = pool_facts(
        &life.shared,
        &sampled,
        JobKind::Capability,
        Some(failed.is_empty()),
    );
    let (ruling, _, _) = conclude(life, looker, facts, role, &sampled).await;
    (ruling, failed, Some(ending))
}

#[tokio::test]
async fn controls_b4_pressure_probe_capability() {
    let seen: Arc<Mutex<Option<CapEnding>>> = Arc::default();
    let sink = seen.clone();
    run_pipe_cell(async move {
        for shape in [Shape::Drained, Shape::Closed, Shape::Unloaded] {
            let (ruling, unmet, ending) = capability_cell(shape).await;
            assert_eq!(
                ruling,
                Ruling::Candidate,
                "capability {shape:?}: unmet {unmet:?}"
            );
            if shape == Shape::Closed {
                *relock(&sink) = ending;
            }
        }
    })
    .await;
    // The checks of an ending themselves, with typed endings: each shape passes its own good ending and fails the
    // named bad one.
    let drained = CapEnding {
        finished_gated: false,
        finished: true,
        failed: false,
        broken_pipe: false,
        captured: PREFILL + CAPABILITY_LINE,
        clean_eof: true,
        reader_closed: false,
        unread: false,
        read_failed: false,
    };
    // The two good Closed endings: the job returned its whole input, or the closed peer's BrokenPipe.
    let local = CapEnding {
        captured: 0,
        clean_eof: false,
        reader_closed: true,
        unread: true,
        ..drained
    };
    let closed = CapEnding {
        failed: true,
        broken_pipe: true,
        ..local
    };
    let unloaded = CapEnding {
        finished_gated: true,
        captured: CAPABILITY_LINE,
        ..drained
    };
    for (shape, good) in [
        (Shape::Drained, drained),
        (Shape::Closed, local),
        (Shape::Closed, closed),
        (Shape::Unloaded, unloaded),
    ] {
        assert!(unmet(ending_checks(shape, &good)).is_empty(), "{shape:?}");
    }
    // An unloaded write that completes only after the release, a short or failed capture, and a loaded write that
    // finished while the reader was gated all fail.
    let late = CapEnding {
        finished_gated: false,
        ..unloaded
    };
    assert!(!unmet(ending_checks(Shape::Unloaded, &late)).is_empty());
    let short = CapEnding {
        captured: PREFILL + CAPABILITY_LINE - 1,
        ..drained
    };
    assert!(!unmet(ending_checks(Shape::Drained, &short)).is_empty());
    let broken = CapEnding {
        clean_eof: false,
        ..drained
    };
    assert!(!unmet(ending_checks(Shape::Drained, &broken)).is_empty());
    let early = CapEnding {
        finished_gated: true,
        ..drained
    };
    assert!(!unmet(ending_checks(Shape::Drained, &early)).is_empty());
    let open_reader = CapEnding {
        reader_closed: false,
        ..closed
    };
    assert!(!unmet(ending_checks(Shape::Closed, &open_reader)).is_empty());
    // A Closed ending that is not one of the two good ones is refused, whatever else holds.
    for (what, bad) in [
        (
            "an unfinished job",
            CapEnding {
                finished: false,
                ..local
            },
        ),
        (
            "an error that is not BrokenPipe",
            CapEnding {
                failed: true,
                ..local
            },
        ),
        (
            "a BrokenPipe without a failure",
            CapEnding {
                broken_pipe: true,
                ..local
            },
        ),
        (
            "a reader that attempted a read",
            CapEnding {
                unread: false,
                ..closed
            },
        ),
        (
            "a clean end in place of the close",
            CapEnding {
                clean_eof: true,
                ..closed
            },
        ),
        (
            "a read error or an overflow",
            CapEnding {
                read_failed: true,
                ..closed
            },
        ),
        (
            "captured bytes",
            CapEnding {
                captured: 1,
                ..closed
            },
        ),
        (
            "a write finished while the reader was gated",
            CapEnding {
                finished_gated: true,
                ..closed
            },
        ),
    ] {
        assert!(
            !unmet(ending_checks(Shape::Closed, &bad)).is_empty(),
            "{what}"
        );
    }
    // The p1 result line maps only the two good job categories, and nothing else gets a line.
    assert_eq!(
        pc1_write_line(&local).as_deref(),
        Some("pc1 p1 write=completed")
    );
    assert_eq!(
        pc1_write_line(&closed).as_deref(),
        Some("pc1 p1 write=broken-pipe")
    );
    for bad in [
        CapEnding {
            finished: false,
            ..local
        },
        CapEnding {
            failed: true,
            ..local
        },
        CapEnding {
            broken_pipe: true,
            ..local
        },
    ] {
        assert!(pc1_write_line(&bad).is_none());
    }
    // The line comes last: after the cell, its settlement and every table.
    let line = relock(&seen).as_ref().and_then(pc1_write_line);
    pc1_emit(&[line.expect("the Closed shape ended in a closed category")]);
}

// ---------------------------------------------------------------- the fail-closed seam

/// The two facts sets merged: every problem of either stays, and the first identity problem is kept.
fn merge(a: Facts, b: Facts) -> Facts {
    Facts {
        queue_variant: a.queue_variant || b.queue_variant,
        startup_failed: a.startup_failed || b.startup_failed,
        latch: a.latch || b.latch,
        simulated: a.simulated || b.simulated,
        route_pending: a.route_pending || b.route_pending,
        not_target: a.not_target || b.not_target,
        identity: if a.identity == Identity::One {
            b.identity
        } else {
            a.identity
        },
        expired: a.expired || b.expired,
        unaccounted: a.unaccounted || b.unaccounted,
        foreign: a.foreign || b.foreign,
        sample_error: a.sample_error || b.sample_error,
        deadline: a.deadline || b.deadline,
        terminal_mismatch: a.terminal_mismatch || b.terminal_mismatch,
        stale: a.stale || b.stale,
        unclean: a.unclean || b.unclean,
    }
}

/// A Pool's shared record as the protocol leaves it after the one routed write: one worker started, the warm job
/// finished and the target in the ledger. No native object exists in it.
fn routed_pool() -> Arc<PoolShared> {
    let shared = Arc::new(PoolShared::default());
    shared.starts.store(1, Ordering::SeqCst);
    for kind in [JobKind::Warm, JobKind::Target] {
        let job = Arc::new(Job::new(kind));
        job.finished.store(kind == JobKind::Warm, Ordering::SeqCst);
        relock(&shared.ledger).push(job);
    }
    shared
}

/// A looker over typed outcomes and no native call: the queries and the raw wait results are taken in order. A
/// script can make an error, a negative or a Simulated sample, never a positive, and it is never native: whatever it
/// shows is refused as evidence. An exhausted script supplies nothing favourable: a Simulated sample and an
/// unexpected wait, so running out of script is itself an adverse, visible fact.
fn typed_looker(shared: &Arc<PoolShared>, queries: Vec<Sample>, raws: Vec<u32>) -> Looker {
    let queries = std::cell::RefCell::new(std::collections::VecDeque::from(queries));
    let raws = std::cell::RefCell::new(std::collections::VecDeque::from(raws));
    Looker {
        shared: shared.clone(),
        query: Box::new(move || {
            queries
                .borrow_mut()
                .pop_front()
                .unwrap_or(Sample::Simulated)
        }),
        wait: Box::new(move |_| {
            wait_from_raw(raws.borrow_mut().pop_front().unwrap_or(RAW_ABANDONED))
        }),
        native: false,
    }
}

/// Successful scripted waits: every one reads a live worker.
fn live_waits(steps: usize) -> Vec<u32> {
    vec![RAW_TIMEOUT; steps * 2]
}

fn clear_vector() -> Vector {
    Vector {
        reason: None,
        counts: true,
        parts: Vec::new(),
    }
}

/// Steps of a window over a looker, against a window that opened now.
fn seam_window(looker: &Looker, steps: usize, vector: &dyn Fn() -> Vector) -> Sampled {
    let mut out = Sampled::default();
    let open = std::time::Instant::now();
    for _ in 0..steps {
        observe_step(&mut out, looker, vector, open, HOLD_CAP);
    }
    out
}

/// A table input, not an observation: typed negatives with no look behind them. It lets the table of the rule be
/// read row by row; the rule itself refuses such a record as evidence.
fn table_negatives() -> Sampled {
    let mut out = Sampled::default();
    for _ in 0..3 {
        out.take(Duration::ZERO, Sample::Negative, None);
    }
    out
}

/// A table input, not an observation: a span of two valid positives, written as a record with no look behind it.
/// Only the native probe can make a positive, so this is the one way the table can be read for a loaded role.
fn table_span() -> Sampled {
    Sampled {
        first: Some(Duration::ZERO),
        last: Some(STALL),
        positives: 2,
        ..Sampled::default()
    }
}

/// The seam over the probe and its facts, with no native call at all: every injection is a typed outcome driven
/// through the same protocol-to-facts and verdict path the cells use (the looker's waits and queries, the latch, the
/// ledger, the gate, the records, the one rule). Each yields its named refusal in the order of the rule, the
/// handle-protocol latch survives later successes, a failed query survives later good samples, and a simulated
/// source never makes a positive. Nothing here is an observation: every source is a typed script or a table input,
/// and the rule refuses each of them as evidence, so no result below is a candidate. The native positive itself, and
/// with it the invalid positives under each precedence reason, appears only in the cells that run the real probe
/// (the capability control and the rejections).
#[tokio::test]
async fn controls_b4_pressure_probe_fails_closed() {
    // The raw native results map to the four waits; nothing else is a wait outcome.
    for (raw, expected) in [
        (RAW_SIGNALED, Wait::Signaled),
        (RAW_TIMEOUT, Wait::Timeout),
        (RAW_FAILED, Wait::Failed),
        (RAW_ABANDONED, Wait::Unexpected),
        (RAW_TIMEOUT + 1, Wait::Unexpected),
    ] {
        assert_eq!(wait_from_raw(raw), expected, "a raw native wait result");
    }
    // The table of the rule. These are rule-table results and not observations: with no problem and the evidence a
    // role needs, no reason applies; the rule itself still refuses a record with no native look behind it.
    let clear = Facts::NO_PROBLEM;
    let negatives = table_negatives();
    let span = table_span();
    assert!(negatives.quiet() && !negatives.spanned() && span.spanned() && !span.quiet());
    assert_eq!(first_reason(&clear, Role::Quiet, &negatives), None);
    for role in [Role::Loaded, Role::Capability] {
        assert_eq!(first_reason(&clear, role, &span), None);
        assert_eq!(
            rule(&clear, role, &span),
            Ruling::Rejected(Reason::SimulatedSource),
            "a span with no native look behind it is never evidence"
        );
    }
    assert_eq!(
        rule(&clear, Role::Quiet, &negatives),
        Ruling::Rejected(Reason::SimulatedSource),
        "negatives with no native look behind them are never evidence"
    );
    let rows = [
        (
            Facts {
                queue_variant: true,
                ..clear
            },
            Ruling::Blocked(Reason::QueueVariant),
        ),
        (
            Facts {
                startup_failed: true,
                ..clear
            },
            Ruling::Blocked(Reason::StartupFailed),
        ),
        (
            Facts {
                latch: true,
                ..clear
            },
            Ruling::Blocked(Reason::HandleProtocol),
        ),
        (
            Facts {
                simulated: true,
                ..clear
            },
            Ruling::Rejected(Reason::SimulatedSource),
        ),
        (
            Facts {
                route_pending: true,
                ..clear
            },
            Ruling::Blocked(Reason::RouteNotEntered),
        ),
        (
            Facts {
                not_target: true,
                ..clear
            },
            Ruling::Blocked(Reason::NotTheTargetLine),
        ),
        (
            Facts {
                identity: Identity::Missing,
                ..clear
            },
            Ruling::Blocked(Reason::NoWorker),
        ),
        (
            Facts {
                identity: Identity::Two,
                ..clear
            },
            Ruling::Rejected(Reason::TwoWorkers),
        ),
        (
            Facts {
                identity: Identity::Stopped,
                ..clear
            },
            Ruling::Rejected(Reason::WorkerStopped),
        ),
        (
            Facts {
                identity: Identity::Replaced,
                ..clear
            },
            Ruling::Rejected(Reason::WorkerReplaced),
        ),
        (
            Facts {
                expired: true,
                ..clear
            },
            Ruling::Blocked(Reason::ControlExpired),
        ),
        (
            Facts {
                unaccounted: true,
                ..clear
            },
            Ruling::Rejected(Reason::UnaccountedJob),
        ),
        (
            Facts {
                foreign: true,
                ..clear
            },
            Ruling::Rejected(Reason::ForeignIo),
        ),
        (
            Facts {
                sample_error: true,
                ..clear
            },
            Ruling::Blocked(Reason::SampleError),
        ),
        (
            Facts {
                deadline: true,
                ..clear
            },
            Ruling::Blocked(Reason::DeadlineBeforeRelease),
        ),
        (
            Facts {
                terminal_mismatch: true,
                ..clear
            },
            Ruling::Blocked(Reason::TerminalMismatch),
        ),
        (
            Facts {
                stale: true,
                ..clear
            },
            Ruling::Blocked(Reason::StaleFlag),
        ),
        (
            Facts {
                unclean: true,
                ..clear
            },
            Ruling::Blocked(Reason::TeardownUnclean),
        ),
    ];
    // Each row, and every pair of rows: the earlier row is the reported one, in every role that has its evidence.
    for (facts, expected) in &rows {
        assert_eq!(rule(facts, Role::Quiet, &negatives), *expected, "{facts:?}");
        assert_eq!(rule(facts, Role::Loaded, &span), *expected, "{facts:?}");
    }
    for (i, (early, expected)) in rows.iter().enumerate() {
        for (late, _) in &rows[i + 1..] {
            assert_eq!(
                rule(&merge(*early, *late), Role::Quiet, &negatives),
                *expected,
                "{early:?} against {late:?}"
            );
        }
    }
    // What each role needs, and that negatives alone never make a loaded or capability role.
    let none = Sampled::default();
    for (role, why) in [
        (Role::Loaded, Reason::NoPositiveSample),
        (Role::Capability, Reason::CapabilityMissing),
    ] {
        assert_eq!(rule(&clear, role, &none), Ruling::Blocked(why));
        assert_eq!(rule(&clear, role, &negatives), Ruling::Blocked(why));
    }
    assert_eq!(
        rule(&clear, Role::Quiet, &none),
        Ruling::Blocked(Reason::ContrastMissing)
    );
    // The deadline is the reason in every role when the cap passed, the action was late or the scope margin was
    // missed, also with no evidence at all (an empty contrast record is not a missing contrast then). Earlier
    // handle, route and query failures stay primary.
    let past = std::time::Instant::now()
        .checked_sub(HOLD_CAP + Duration::from_secs(1))
        .expect("a clock that has run for seconds");
    let mut late = table_negatives();
    late.acted(past);
    let mut empty = Sampled::default();
    empty.acted(past);
    for role in [Role::Loaded, Role::Capability, Role::Quiet] {
        for record in [&late, &empty] {
            assert_eq!(
                rule(&clear, role, record),
                Ruling::Blocked(Reason::DeadlineBeforeRelease),
                "{role:?}"
            );
        }
        let margin = Facts {
            deadline: true,
            ..clear
        };
        assert_eq!(
            rule(&margin, role, &none),
            Ruling::Blocked(Reason::DeadlineBeforeRelease),
            "{role:?}: a missed scope margin with no evidence"
        );
        let failed = Facts {
            sample_error: true,
            deadline: true,
            ..clear
        };
        assert_eq!(
            rule(&failed, role, &empty),
            Ruling::Blocked(Reason::SampleError),
            "{role:?}: a failed query stays primary"
        );
    }
    // The terminal sample through the conversion the cells use. A live positive with the independent terminal checks
    // passed is the stale flag and not a missing sample; failed checks or no live sample at all is the mismatch.
    let span_fn: fn() -> Sampled = table_span;
    let negatives_fn: fn() -> Sampled = table_negatives;
    for (role, base, terminal, checks, expected) in [
        (
            Role::Loaded,
            span_fn,
            Terminal::Positive,
            true,
            Some(Reason::StaleFlag),
        ),
        (
            Role::Loaded,
            span_fn,
            Terminal::Positive,
            false,
            Some(Reason::TerminalMismatch),
        ),
        (
            Role::Loaded,
            span_fn,
            Terminal::Untaken,
            true,
            Some(Reason::TerminalMismatch),
        ),
        (Role::Loaded, span_fn, Terminal::Negative, true, None),
        (
            Role::Quiet,
            negatives_fn,
            Terminal::Positive,
            true,
            Some(Reason::StaleFlag),
        ),
        (
            Role::Quiet,
            negatives_fn,
            Terminal::Untaken,
            true,
            Some(Reason::TerminalMismatch),
        ),
        (Role::Quiet, negatives_fn, Terminal::Negative, true, None),
    ] {
        let sampled = Sampled { terminal, ..base() };
        let facts = pool_facts(&routed_pool(), &sampled, JobKind::Target, Some(checks));
        assert_eq!(
            first_reason(&facts, role, &sampled),
            expected,
            "{role:?} {terminal:?} checks {checks}"
        );
    }
    // The same path, from typed protocol outcomes: a Pool record, a looker, the window, the facts, the rule.
    let verdict = |pool: &Arc<PoolShared>, role: Role, sampled: &Sampled| {
        rule(
            &pool_facts(pool, sampled, JobKind::Target, None),
            role,
            sampled,
        )
    };
    // A failed query is a sample error, alone and under a vector that changed around every sample.
    let pool = routed_pool();
    let looker = typed_looker(
        &pool,
        vec![Sample::Error, Sample::Negative, Sample::Negative],
        live_waits(3),
    );
    let seen = seam_window(&looker, 3, &clear_vector);
    assert!(seen.sample_error && seen.negatives == 2 && seen.positives == 0 && seen.synthetic);
    assert_eq!(
        verdict(&pool, Role::Loaded, &seen),
        Ruling::Blocked(Reason::SampleError)
    );
    let steps = std::cell::Cell::new(0usize);
    let moving = || {
        steps.set(steps.get() + 1);
        Vector {
            reason: None,
            counts: true,
            parts: vec![steps.get()],
        }
    };
    let pool = routed_pool();
    let looker = typed_looker(
        &pool,
        vec![Sample::Error, Sample::Negative, Sample::Negative],
        live_waits(3),
    );
    let seen = seam_window(&looker, 3, &moving);
    assert!(seen.discarded == 3 && seen.negatives == 0 && seen.sample_error);
    assert_eq!(
        verdict(&pool, Role::Loaded, &seen),
        Ruling::Blocked(Reason::SampleError),
        "an error under a changed vector survives the discard"
    );
    // One record over every look of a cell: an error under a vector that changes, and then only good samples, or
    // good samples and then an error. No later sample repairs it, in any role.
    for (script, first_moves) in [
        (
            vec![
                Sample::Error,
                Sample::Negative,
                Sample::Negative,
                Sample::Negative,
            ],
            true,
        ),
        (
            vec![Sample::Negative, Sample::Negative, Sample::Error],
            false,
        ),
    ] {
        let pool = routed_pool();
        let looker = typed_looker(&pool, script, live_waits(4));
        let mut one = Sampled::default();
        let open = std::time::Instant::now();
        for step in 0..3 {
            if first_moves && step == 0 {
                observe_step(&mut one, &looker, &moving, open, HOLD_CAP);
            } else {
                observe_step(&mut one, &looker, &clear_vector, open, HOLD_CAP);
            }
        }
        assert!(one.sample_error && !one.quiet() && !one.spanned());
        for role in [Role::Loaded, Role::Capability, Role::Quiet] {
            assert_eq!(
                verdict(&pool, role, &one),
                Ruling::Blocked(Reason::SampleError),
                "{role:?}: a later good sample does not repair a failed query"
            );
        }
    }
    // A negative taken under an invalid vector proves nothing.
    let mut under = Sampled::default();
    under.take(Duration::ZERO, Sample::Negative, Some(Reason::ForeignIo));
    assert!(under.negatives == 0 && !under.broken && !under.quiet());
    // The waits before and after a query: failed or unexpected latches for good, signaled is a stopped worker, and
    // a failed one outranks a stopped one. Every script is padded with successful waits, which cannot clear it.
    for (raws, expected, latched) in [
        (
            vec![RAW_FAILED],
            Ruling::Blocked(Reason::HandleProtocol),
            true,
        ),
        (
            vec![RAW_TIMEOUT, RAW_ABANDONED],
            Ruling::Blocked(Reason::HandleProtocol),
            true,
        ),
        (
            vec![RAW_SIGNALED, RAW_FAILED],
            Ruling::Blocked(Reason::HandleProtocol),
            true,
        ),
        (
            vec![RAW_SIGNALED],
            Ruling::Rejected(Reason::WorkerStopped),
            false,
        ),
        (
            vec![RAW_TIMEOUT, RAW_SIGNALED],
            Ruling::Rejected(Reason::WorkerStopped),
            false,
        ),
    ] {
        let pool = routed_pool();
        let looker = typed_looker(
            &pool,
            vec![Sample::Negative; 4],
            [raws, live_waits(4)].concat(),
        );
        let seen = seam_window(&looker, 4, &clear_vector);
        assert_eq!(verdict(&pool, Role::Loaded, &seen), expected);
        assert_eq!(
            pool.latch.load(Ordering::SeqCst),
            latched,
            "a later successful wait cannot clear the latch"
        );
        assert!(
            seen.discarded > 0,
            "a sample of a worker not read live is no sample"
        );
    }
    // The worker identity, from the start and stop counts.
    for (starts, stops, expected) in [
        (0, 0, Ruling::Blocked(Reason::NoWorker)),
        (2, 0, Ruling::Rejected(Reason::TwoWorkers)),
        (1, 1, Ruling::Rejected(Reason::WorkerStopped)),
        (2, 1, Ruling::Rejected(Reason::WorkerReplaced)),
    ] {
        let pool = routed_pool();
        pool.starts.store(starts, Ordering::SeqCst);
        pool.stops.store(stops, Ordering::SeqCst);
        assert_eq!(verdict(&pool, Role::Loaded, &Sampled::default()), expected);
    }
    // The ledger: an expired control job, an unfinished warm job, an extra job and a foreign read.
    let pool = routed_pool();
    pool.jobs()[0].expired.store(true, Ordering::SeqCst);
    assert_eq!(
        verdict(&pool, Role::Loaded, &Sampled::default()),
        Ruling::Blocked(Reason::ControlExpired)
    );
    let pool = routed_pool();
    pool.jobs()[0].finished.store(false, Ordering::SeqCst);
    assert_eq!(
        verdict(&pool, Role::Loaded, &Sampled::default()),
        Ruling::Rejected(Reason::UnaccountedJob)
    );
    for (kind, expected) in [
        (JobKind::Gate, Reason::UnaccountedJob),
        (JobKind::Foreign, Reason::ForeignIo),
    ] {
        let pool = routed_pool();
        relock(&pool.ledger).insert(1, Arc::new(Job::new(kind)));
        assert_eq!(
            verdict(&pool, Role::Loaded, &Sampled::default()),
            Ruling::Rejected(expected)
        );
    }
    // The gate: the route was not entered, the line was not the target, the scope margin was missed (with and
    // without any evidence).
    for (gate, role, record, expected) in [
        (
            GateState {
                route_pending: true,
                ..GateState::default()
            },
            Role::Loaded,
            table_negatives(),
            Ruling::Blocked(Reason::RouteNotEntered),
        ),
        (
            GateState {
                not_target: true,
                ..GateState::default()
            },
            Role::Loaded,
            table_negatives(),
            Ruling::Blocked(Reason::NotTheTargetLine),
        ),
        (
            GateState {
                margin_missed: true,
                ..GateState::default()
            },
            Role::Quiet,
            table_negatives(),
            Ruling::Blocked(Reason::DeadlineBeforeRelease),
        ),
        (
            GateState {
                margin_missed: true,
                ..GateState::default()
            },
            Role::Quiet,
            Sampled::default(),
            Ruling::Blocked(Reason::DeadlineBeforeRelease),
        ),
    ] {
        let pool = routed_pool();
        let facts = with_gate(
            pool_facts(&pool, &record, JobKind::Target, None),
            &Mutex::new(gate),
        );
        assert_eq!(rule(&facts, role, &record), expected);
    }
    // The release: the recorded opening and the FIRST actual release decide, at the exact hold cap. Just inside and
    // exactly on the cap are in time; one millisecond past it is a deadline and an abort. A query or handle failure
    // stays primary. The records are table inputs, so an in-time release is still refused as a simulated source.
    let t0 = std::time::Instant::now();
    let released = |after: Duration, abort: bool| {
        let mut state = GateState {
            opened: Some(t0),
            ..GateState::default()
        };
        state.record_release(t0 + after, abort);
        state
    };
    for (after, late) in [
        (Duration::ZERO, false),
        (HOLD_CAP - Duration::from_millis(1), false),
        (HOLD_CAP, false),
        (HOLD_CAP + Duration::from_millis(1), true),
        (HOLD_CAP * 2, true),
    ] {
        let state = released(after, false);
        assert_eq!(
            (state.late_release, state.aborted, state.released_at),
            (late, late, Some(t0 + after)),
            "{after:?}"
        );
        for (role, record) in [
            (Role::Loaded, table_span()),
            (Role::Quiet, table_negatives()),
        ] {
            let base = || {
                with_gate(
                    pool_facts(&routed_pool(), &record, JobKind::Target, None),
                    &Mutex::new(released(after, false)),
                )
            };
            let facts = base();
            assert_eq!(facts.deadline, late, "{role:?} {after:?}");
            assert_eq!(
                rule(&facts, role, &record),
                if late {
                    Ruling::Blocked(Reason::DeadlineBeforeRelease)
                } else {
                    Ruling::Rejected(Reason::SimulatedSource)
                },
                "{role:?} {after:?}"
            );
            for (broken, why) in [
                (
                    Facts {
                        sample_error: true,
                        ..base()
                    },
                    Reason::SampleError,
                ),
                (
                    Facts {
                        latch: true,
                        ..base()
                    },
                    Reason::HandleProtocol,
                ),
            ] {
                assert_eq!(
                    first_reason(&broken, role, &record),
                    Some(why),
                    "{role:?} {after:?}: the earlier failure stays primary"
                );
            }
        }
    }
    // The first release is kept: a later call neither moves the instant nor clears a late classification, and a
    // release before any opening is never late.
    let mut state = released(HOLD_CAP + Duration::from_millis(1), false);
    state.record_release(t0, false);
    assert_eq!(
        (state.late_release, state.aborted, state.released_at),
        (true, true, Some(t0 + HOLD_CAP + Duration::from_millis(1)))
    );
    let mut state = GateState::default();
    state.record_release(t0 + HOLD_CAP * 4, false);
    assert!(!state.late_release && !state.aborted);
    // A simulated sample is refused in every role, with every other fact favourable, and makes no positive.
    let pool = routed_pool();
    let looker = typed_looker(&pool, vec![Sample::Simulated; 3], live_waits(3));
    let seen = seam_window(&looker, 3, &clear_vector);
    assert!(seen.simulated && seen.positives == 0 && !seen.spanned());
    for role in [Role::Loaded, Role::Capability, Role::Quiet] {
        assert_eq!(
            verdict(&pool, role, &seen),
            Ruling::Rejected(Reason::SimulatedSource)
        );
    }
    // A favourable script: all-negative samples, successful waits, a favourable Pool and a favourable terminal
    // ending, in every role. It is synthetic, so it is never evidence and never a candidate; its record shows no
    // contrast and no span.
    let pool = routed_pool();
    let looker = typed_looker(&pool, vec![Sample::Negative; 6], live_waits(6));
    let mut seen = seam_window(&looker, 3, &clear_vector);
    seen.end(looker.look());
    assert!(seen.synthetic && !seen.native() && seen.negatives == 3);
    assert_eq!(seen.terminal, Terminal::Negative);
    for (role, why) in [
        (Role::Loaded, Reason::NoPositiveSample),
        (Role::Capability, Reason::CapabilityMissing),
        (Role::Quiet, Reason::ContrastMissing),
    ] {
        let facts = pool_facts(&pool, &seen, JobKind::Target, Some(true));
        assert_eq!(
            rule(&facts, role, &seen),
            Ruling::Blocked(why),
            "{role:?}: a scripted source is refused as evidence"
        );
    }
    // An exhausted script supplies nothing favourable: it is a simulated sample and an unexpected wait.
    let pool = routed_pool();
    let looker = typed_looker(&pool, vec![], vec![]);
    let seen = seam_window(&looker, 3, &clear_vector);
    assert!(seen.simulated && seen.negatives == 0 && pool.latch.load(Ordering::SeqCst));
    for role in [Role::Loaded, Role::Capability, Role::Quiet] {
        assert_eq!(
            verdict(&pool, role, &seen),
            Ruling::Blocked(Reason::HandleProtocol),
            "{role:?}"
        );
    }
    // The terminal sample: only a live sample is one; an error, a failed wait and a missing sample are not.
    for (looked, terminal, mismatch, sample_error, simulated) in [
        (
            Looked {
                sample: Sample::Negative,
                live: true,
                native: false,
            },
            Terminal::Negative,
            false,
            false,
            false,
        ),
        (
            Looked {
                sample: Sample::Negative,
                live: false,
                native: false,
            },
            Terminal::Untaken,
            true,
            false,
            false,
        ),
        (
            Looked {
                sample: Sample::Error,
                live: true,
                native: false,
            },
            Terminal::Untaken,
            true,
            true,
            false,
        ),
        (
            Looked {
                sample: Sample::Simulated,
                live: true,
                native: false,
            },
            Terminal::Untaken,
            true,
            false,
            true,
        ),
    ] {
        let mut sampled = Sampled::default();
        sampled.end(looked);
        let facts = pool_facts(&routed_pool(), &sampled, JobKind::Target, Some(true));
        assert_eq!(sampled.terminal, terminal);
        assert_eq!(
            (
                facts.terminal_mismatch,
                facts.stale,
                facts.sample_error,
                facts.simulated
            ),
            (mismatch, false, sample_error, simulated)
        );
    }
    // The lifecycle records: a startup failure, the queue variant, a missing record and a latched wait.
    let latched = LifecycleRecord {
        latch: true,
        observed: true,
        shutdown_returned: true,
        ..LifecycleRecord::default()
    };
    let clean = LifecycleRecord {
        observed: true,
        shutdown_returned: true,
        ..LifecycleRecord::default()
    };
    for (record, expected) in [
        (
            Some(LifecycleRecord::failed_start(false)),
            Ruling::Blocked(Reason::StartupFailed),
        ),
        (
            Some(LifecycleRecord::failed_start(true)),
            Ruling::Blocked(Reason::QueueVariant),
        ),
        (None, Ruling::Blocked(Reason::TeardownUnclean)),
        (Some(latched), Ruling::Blocked(Reason::HandleProtocol)),
    ] {
        let mut facts = Facts::NO_PROBLEM;
        apply_record(&mut facts, record.as_ref());
        assert_eq!(rule(&facts, Role::Quiet, &negatives), expected);
    }
    let mut facts = Facts::NO_PROBLEM;
    apply_record(&mut facts, Some(&clean));
    assert_eq!(
        first_reason(&facts, Role::Quiet, &negatives),
        None,
        "a clean record is no reason; it is not evidence"
    );
    // The exit wait: only Signaled is an exit; failed and unexpected latch; Timeout is unconfirmed; the latch stays.
    let pool = PoolShared::default();
    assert!(exit_outcome(&pool, Wait::Signaled) && !pool.latch.load(Ordering::SeqCst));
    assert!(!exit_outcome(&pool, Wait::Timeout) && !pool.latch.load(Ordering::SeqCst));
    assert!(!exit_outcome(&pool, Wait::Failed) && pool.latch.load(Ordering::SeqCst));
    assert!(exit_outcome(&pool, Wait::Signaled) && pool.latch.load(Ordering::SeqCst));
    let pool = PoolShared::default();
    assert!(!exit_outcome(&pool, Wait::Unexpected) && pool.latch.load(Ordering::SeqCst));
    // A start callback whose duplication fails latches, opens nothing and keeps no handle; with no retained
    // handle a looker cannot exist, so a handle can never be used after it closed.
    let pool = Arc::new(PoolShared::default());
    pool.callback_fails.store(true, Ordering::SeqCst);
    pool.on_start();
    assert!(pool.latch.load(Ordering::SeqCst) && pool.primary().is_none());
    assert_eq!(
        pool.counts.opened(),
        0,
        "no handle was opened by a failed callback"
    );
    assert!(Looker::native(&pool).is_none());
    // The idle baseline refuses a failed query, a simulation, a failed wait, a stopped worker, an exhausted script
    // and an all-negative script (a script is never a native baseline).
    for (queries, raws, expected) in [
        (vec![Sample::Error], live_waits(1), Err(Reason::SampleError)),
        (
            vec![Sample::Simulated],
            live_waits(1),
            Err(Reason::SimulatedSource),
        ),
        (vec![], vec![RAW_FAILED], Err(Reason::HandleProtocol)),
        (vec![], vec![RAW_SIGNALED], Err(Reason::WorkerStopped)),
        (vec![], vec![], Err(Reason::HandleProtocol)),
        (
            vec![Sample::Negative; 3],
            live_waits(3),
            Err(Reason::SimulatedSource),
        ),
    ] {
        let pool = routed_pool();
        assert_eq!(
            baseline(&typed_looker(&pool, queries, raws)).await,
            expected
        );
    }
    // The sharded queue variable.
    for (value, refused) in [
        (None, false),
        (Some(""), false),
        (Some("0"), false),
        (Some("1"), true),
        (Some("true"), true),
    ] {
        assert_eq!(sharded_queue(value.map(Into::into)), refused, "{value:?}");
    }
    // Only the exact permitted call is the target line.
    assert!(is_target_line(&call_line(
        "echo",
        json!({"message": "synthetic"})
    )));
    assert!(!is_target_line(&call_line(
        "echo",
        json!({"message": "synthetic", "pad": "x"})
    )));
    assert!(!is_target_line(&call_line(
        "other",
        json!({"message": "synthetic"})
    )));
    let mut unterminated = call_line("echo", json!({"message": "synthetic"}));
    unterminated.pop();
    assert!(!is_target_line(&unterminated));
    let double = [
        call_line("echo", json!({"message": "synthetic"})),
        call_line("echo", json!({"message": "synthetic"})),
    ]
    .concat();
    assert!(!is_target_line(&double));
    assert!(!is_target_line(b""));
    // The release record of an occupying job: only an observed disposition releases it, a late one still does and
    // voids the control, an unobserved one releases nothing. The resource-bearing release, with both real job kinds
    // under the supervisor's callback, is the teardown selector's.
    let job = Job::new(JobKind::Gate);
    *relock(&job.started_at) = Some(std::time::Instant::now());
    assert!(!job.plan_release(false));
    assert!(job.expired.load(Ordering::SeqCst) && !job.release.load(Ordering::SeqCst));
    let job = Job::new(JobKind::Gate);
    assert!(job.plan_release(true));
    assert!(
        job.expired.load(Ordering::SeqCst) && job.release.load(Ordering::SeqCst),
        "a job that never started cannot be released in time, but the observed disposition releases it"
    );
    let job = Job::new(JobKind::Gate);
    *relock(&job.started_at) = Some(std::time::Instant::now());
    assert!(job.plan_release(true));
    assert!(!job.expired.load(Ordering::SeqCst) && job.peer_done.load(Ordering::SeqCst));
    // What the job saw of the peer when it gave the worker back: nothing without a witness.
    let job = Job::new(JobKind::Gate);
    job.free();
    assert_eq!(*relock(&job.freed), None);
    job.witness(|| true);
    job.free();
    assert_eq!(*relock(&job.freed), Some(true));
    // C1 and C5: the eligible result and the terminal predicates of the closed cells, as pure functions of the
    // recorded categories with no live I/O. Every named case below must be refused.
    let t0 = std::time::Instant::now();
    let base = Tally::default();
    let line = 64;
    let ended = |kind: FlushKind| FlushEnd {
        at: t0 + Duration::from_millis(10),
        kind,
        tally: Tally {
            write_attempts: 1,
            accepted: line,
            flushed: u32::from(kind == FlushKind::Completed),
            flush_failed: u32::from(kind != FlushKind::Completed),
            ..Tally::default()
        },
        shutdowns: 0,
    };
    let gate = |flushed: Option<FlushEnd>| GateState {
        handoff: Some(line),
        opened: Some(t0),
        flushed,
        ..GateState::default()
    };
    let altered = |kind: FlushKind, change: &dyn Fn(&mut FlushEnd)| {
        let mut end = ended(kind);
        change(&mut end);
        gate(Some(end))
    };
    for kind in [FlushKind::BrokenPipe, FlushKind::Completed] {
        assert_eq!(
            eligible(&gate(Some(ended(kind))), &base, t0),
            Some(kind),
            "{kind:?}"
        );
    }
    let broken = FlushKind::BrokenPipe;
    for (what, bad) in [
        ("an unrelated failure", gate(Some(ended(FlushKind::Other)))),
        ("no result", gate(None)),
        (
            "a close before the full handoff",
            GateState {
                handoff: None,
                ..gate(Some(ended(broken)))
            },
        ),
        (
            "no recorded opening",
            GateState {
                opened: None,
                ..gate(Some(ended(broken)))
            },
        ),
        (
            "a partial handoff",
            GateState {
                handoff: Some(line - 1),
                ..gate(Some(ended(broken)))
            },
        ),
        (
            "a shutdown result before it",
            altered(broken, &|e: &mut FlushEnd| e.shutdowns = 1),
        ),
        (
            "a second write",
            altered(broken, &|e: &mut FlushEnd| e.tally.write_attempts = 2),
        ),
        (
            "a failed write",
            altered(broken, &|e: &mut FlushEnd| e.tally.write_failed = 1),
        ),
        (
            "more bytes accepted",
            altered(broken, &|e: &mut FlushEnd| e.tally.accepted += 1),
        ),
        (
            "an intervening completed flush",
            altered(broken, &|e: &mut FlushEnd| e.tally.flushed = 1),
        ),
        (
            "a failure at the write deadline",
            altered(broken, &|e: &mut FlushEnd| e.at = t0 + WRITE_DEADLINE),
        ),
        (
            "a failure at the call bound",
            GateState {
                opened: Some(t0 + Duration::from_secs(4)),
                ..altered(broken, &|e: &mut FlushEnd| e.at = t0 + CALL_BOUND)
            },
        ),
    ] {
        assert_eq!(eligible(&bad, &base, t0), None, "{what}");
    }
    // Only the peer's own exit as the first close makes the closed-channel failure the peer's close.
    for (end, first, expected) in [
        (CallEnd::Closed, Some(SynthClose::Exited), true),
        (CallEnd::Closed, Some(SynthClose::Shutdown), false),
        (CallEnd::Closed, Some(SynthClose::WriteStalled), false),
        (CallEnd::Closed, None, false),
        (CallEnd::Succeeded, Some(SynthClose::Exited), false),
        (CallEnd::Refused, Some(SynthClose::Exited), false),
        (CallEnd::Pending, Some(SynthClose::Exited), false),
    ] {
        assert_eq!(closed_call(end, first), expected, "{end:?} {first:?}");
    }
    // The normal Foreign cell's terminal predicate: it refuses each missing fact whatever the rejection said.
    let good = Closure {
        held: true,
        quit_unread: true,
        quit_release: true,
        one_start_stop: true,
        one_target: true,
        flush: Some(broken),
        call_closed: true,
    };
    assert!(unmet(closure_checks(&good)).is_empty());
    for (what, bad) in [
        (
            "a Foreign that finished early or never held",
            Closure {
                held: false,
                ..good
            },
        ),
        (
            "an unplanned close, a read, a delivery or an open reader",
            Closure {
                quit_unread: false,
                ..good
            },
        ),
        (
            "a drained peer in place of the Quit",
            Closure {
                quit_release: false,
                ..good
            },
        ),
        (
            "a second or missing worker start or stop",
            Closure {
                one_start_stop: false,
                ..good
            },
        ),
        (
            "a second or missing Target entry",
            Closure {
                one_target: false,
                ..good
            },
        ),
        (
            "no eligible flush result with the rejection still correct",
            Closure {
                flush: None,
                ..good
            },
        ),
        (
            "a local completion in place of the target's own error",
            Closure {
                flush: Some(FlushKind::Completed),
                ..good
            },
        ),
        (
            "a call that did not fail on the closed connection",
            Closure {
                call_closed: false,
                ..good
            },
        ),
    ] {
        assert!(!unmet(closure_checks(&bad)).is_empty(), "{what}");
    }
    // The loaded reader-closed cell's terminal predicate: exactly one eligible outcome, and a failed call.
    for (flush, expected) in [
        (Some(broken), true),
        (Some(FlushKind::Completed), true),
        (Some(FlushKind::Other), false),
        (None, false),
    ] {
        let checks = closed_ending(CallEnd::Closed, Some(SynthClose::Exited), flush, 0);
        assert_eq!(unmet(checks).is_empty(), expected, "{flush:?}");
    }
    for (what, call, first, replies) in [
        (
            "a successful call after nonreceipt",
            CallEnd::Succeeded,
            Some(SynthClose::Exited),
            0,
        ),
        (
            "a deadline only",
            CallEnd::Pending,
            Some(SynthClose::Exited),
            0,
        ),
        (
            "another refusal",
            CallEnd::Refused,
            Some(SynthClose::Exited),
            0,
        ),
        (
            "a shutdown or an unplanned close",
            CallEnd::Closed,
            Some(SynthClose::Shutdown),
            0,
        ),
        ("a reply", CallEnd::Closed, Some(SynthClose::Exited), 1),
    ] {
        let checks = closed_ending(call, first, Some(broken), replies);
        assert!(!unmet(checks).is_empty(), "{what}");
    }
    // The p4 and p9 result lines: the closed call with an eligible flush category, and nothing else gets a line.
    for (key, modern, ended, completed_ok, expected) in [
        (
            "p4",
            false,
            (CallEnd::Closed, Some(broken)),
            false,
            Some("pc1 p4 modern=false call=closed flush=broken-pipe"),
        ),
        (
            "p4",
            true,
            (CallEnd::Closed, Some(broken)),
            false,
            Some("pc1 p4 modern=true call=closed flush=broken-pipe"),
        ),
        (
            "p9",
            false,
            (CallEnd::Closed, Some(FlushKind::Completed)),
            true,
            Some("pc1 p9 modern=false call=closed flush=completed"),
        ),
        (
            "p9",
            true,
            (CallEnd::Closed, Some(broken)),
            true,
            Some("pc1 p9 modern=true call=closed flush=broken-pipe"),
        ),
        (
            "p4",
            false,
            (CallEnd::Closed, Some(FlushKind::Completed)),
            false,
            None,
        ),
        (
            "p9",
            false,
            (CallEnd::Closed, Some(FlushKind::Other)),
            true,
            None,
        ),
        ("p9", false, (CallEnd::Closed, None), true, None),
        ("p9", true, (CallEnd::Succeeded, Some(broken)), true, None),
        ("p9", true, (CallEnd::Pending, Some(broken)), true, None),
        ("p9", true, (CallEnd::Refused, Some(broken)), true, None),
    ] {
        assert_eq!(
            pc1_closed_line(key, modern, ended, completed_ok).as_deref(),
            expected,
            "{key} {modern} {ended:?}"
        );
    }
}

// ---------------------------------------------------------------- the teardown paths

/// Runs one body under a supervisor of its own and hands back what the body returned and what the supervisor read
/// of its actors.
async fn under_supervisor<T: 'static>(
    body: impl Future<Output = T> + 'static,
) -> (Option<T>, PipeCompletion) {
    let stored: Arc<Mutex<Option<T>>> = Arc::default();
    let slot = stored.clone();
    let completion = observe_pipe_cell(async move {
        let made = body.await;
        *relock(&slot) = Some(made);
    })
    .await;
    let made = relock(&stored).take();
    (made, completion)
}

/// The query of the retained worker replaced by a failure: the waits stay native and the sample is an error.
fn failing_looker(shared: &Arc<PoolShared>) -> Looker {
    let waiter = shared.primary().expect("the retained worker");
    Looker {
        shared: shared.clone(),
        query: Box::new(|| Sample::Error),
        wait: Box::new(move |millis| waiter.wait(millis)),
        native: true,
    }
}

/// The native query, but the one numbered query takes this long: an observer delayed inside the window.
fn lagged(shared: &Arc<PoolShared>, which: usize, delay: Duration) -> Looker {
    let worker = shared.primary().expect("the retained worker");
    let waiter = worker.clone();
    let calls = std::cell::Cell::new(0usize);
    Looker {
        shared: shared.clone(),
        query: Box::new(move || {
            let n = calls.get();
            calls.set(n + 1);
            if n == which {
                std::thread::sleep(delay);
            }
            worker.sample()
        }),
        wait: Box::new(move |millis| waiter.wait(millis)),
        native: true,
    }
}

/// The Gateway-free window: an own pipe pair, a gated own reader, the existing prefill (optional, one fixed write),
/// and the observer wrapper that the cell itself polls as the writer task would. It is the actual resource state of
/// an open window (a wrapper, a routed write, a gate, a peer, a prefill) without a Gateway, as the teardown selector
/// needs. No second load exists: the target line is the only other write the rig makes.
struct Bare {
    life: Owner,
    route: RouteHandle,
    looker: Looker,
    taking: Arc<Taking>,
    prefill: Option<Arc<Prefill>>,
    gate: Arc<Mutex<GateState>>,
    tally: Arc<Mutex<Tally>>,
    base: Tally,
    writer: Observed,
    /// The reply pipe's two ends, held only so that neither closes.
    _keep: Box<dyn std::any::Any>,
}

impl Bare {
    async fn new(loaded: bool) -> Result<Self, Reason> {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let gate: Arc<Mutex<GateState>> = Arc::default();
        let released = gate.clone();
        register_release(move || release_gate(&released, true));
        let (read_end, write_end) = std::io::pipe().expect("an own pipe");
        let (out_read, out_write) = std::io::pipe().expect("an own pipe");
        let taking = Taking::start(read_end, false);
        let watching = taking.clone();
        life.watch(move || watching.finished());
        let prefill = loaded.then(Prefill::new);
        if let Some(p) = &prefill {
            let watching = p.clone();
            life.watch(move || watching.finished());
            p.offer(write_end.try_clone().expect("a duplicate"));
        }
        let Some(route) = life.published().await else {
            return Err(Reason::StartupFailed);
        };
        let warmed = route.warm();
        let shared = life.shared.clone();
        pipe_wait(
            "the Pool's one worker started and finished the warm job",
            move || warmed.finished.load(Ordering::SeqCst) && shared.primary().is_some(),
        )
        .await;
        let Some(looker) = Looker::native(&life.shared) else {
            return Err(Reason::HandleProtocol);
        };
        if let Some(p) = &prefill {
            assert!(p.start(), "the duplicate was available");
            let loading = p.clone();
            pipe_wait(
                "the prefill completed and closed its duplicate",
                move || loading.closed.load(Ordering::SeqCst),
            )
            .await;
            assert_eq!(p.written.load(Ordering::SeqCst), PREFILL);
        }
        let (stdin, stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(write_end), OwnedHandle::from(out_read))
                .expect("the production pipe wrapper");
        let tally = new_tally();
        let base = relock(&tally).clone();
        let writer = Observed {
            inner: Counting {
                inner: stdin,
                tally: tally.clone(),
            },
            gate: gate.clone(),
            route: route.clone(),
        };
        Ok(Self {
            life,
            route,
            looker,
            taking,
            prefill,
            gate,
            tally,
            base,
            writer,
            _keep: Box::new((stdout, out_write)),
        })
    }

    /// The arming fact this rig can check: an idle baseline of three consecutive live negative samples.
    async fn arm(&self) -> Result<(), Reason> {
        baseline(&self.looker).await
    }

    fn poll_line(&mut self, line: &[u8]) -> Poll<io::Result<usize>> {
        let mut cx = Context::from_waker(Waker::noop());
        Pin::new(&mut self.writer).poll_write(&mut cx, line)
    }

    fn vector(&self) -> Vector {
        let recipient = || {
            let received = self.taking.bytes().len();
            (received, received == 0 && !self.taking.finished())
        };
        window_vector(&WindowCx {
            shared: &self.life.shared,
            gate: &self.gate,
            tally: &self.tally,
            base: &self.base,
            prefill: self.prefill.as_deref(),
            recipient: &recipient,
        })
    }

    /// The loaded window of the shared driver, with the gated own reader as the recipient. `died` (`PeerDies` only)
    /// receives the passive finished observation of the reader, read in the close action before its quit request and
    /// the gate's release; a path that never closes leaves it untouched, so it stays unobserved.
    async fn window(&self, release: bool, died: Option<&AtomicBool>) -> Sampled {
        let go = || self.taking.release();
        let quit = || {
            if let Some(seen) = died {
                seen.store(self.taking.finished(), Ordering::SeqCst);
            }
            self.taking.quit.store(true, Ordering::SeqCst);
        };
        let closed = || self.taking.finished();
        let acts = Acts {
            release: &go,
            close: &quit,
            closed: &closed,
        };
        let vector = || self.vector();
        loaded_window(&self.gate, &self.looker, &vector, &acts, release).await
    }

    /// The window of the unloaded contrast, with the one abort and the reader's close. The gate is aborted at once;
    /// an unobserved close is carried in the record.
    async fn contrast_window(&self) -> Sampled {
        let Some(open) = window_open(&self.gate) else {
            return Sampled::default();
        };
        let vector = || self.vector();
        let mut sampled = sample_for(&self.looker, &vector, open, STALL).await;
        sampled.acted(open);
        self.taking.quit.store(true, Ordering::SeqCst);
        release_gate(&self.gate, true);
        let closed = observed_within(Bounds::STANDARD.peer, || self.taking.finished()).await;
        sampled.unobserved |= !closed;
        sampled
    }

    /// Ends the cell. The flush of the wrapper runs first (the gate was released or never closed) and its result is
    /// part of the history. A history that did not close the reader itself closes it after the flush. The wrapper is
    /// dropped, the Pool is torn down and the verdict rule is applied to what the cell saw; a failure that stopped
    /// the history before its window (the first reason) is the ruling.
    /// `begun` is the instant taken before the target poll, if any; with it, [eligible] judges the flush result
    /// recorded at the result itself.
    async fn finish(
        mut self,
        role: Role,
        sampled: &Sampled,
        first: Option<Reason>,
        begun: Option<std::time::Instant>,
        peer_died: bool,
    ) -> HistoryEnd {
        let flushed = {
            let writer = &mut self.writer;
            tokio::time::timeout(
                PIPE_WAIT,
                std::future::poll_fn(|cx| Pin::new(&mut *writer).poll_flush(cx)),
            )
            .await
        };
        self.taking.quit.store(true, Ordering::SeqCst);
        let peer_closed = observed_within(PIPE_WAIT, || self.taking.finished()).await;
        let adapter_failed = {
            let t = relock(&self.tally);
            t.write_failed + t.flush_failed > self.base.write_failed + self.base.flush_failed
        };
        let local = begun.and_then(|at| eligible(&relock(&self.gate), &self.base, at));
        let facts = with_gate(
            pool_facts(&self.life.shared, sampled, JobKind::Target, None),
            &self.gate,
        );
        let prefill_gone = self
            .prefill
            .as_ref()
            .is_none_or(|p| p.finished() && p.closed.load(Ordering::SeqCst));
        let Bare {
            life,
            looker,
            gate,
            writer,
            ..
        } = self;
        drop(writer);
        let (aborted, gate_dropped, opened, phase) = {
            let g = relock(&gate);
            (g.aborted, g.dropped, g.opened.is_some(), g.phase)
        };
        let (ruling, _, record) = conclude(life, looker, facts, role, sampled).await;
        HistoryEnd {
            ruling: first.map_or(ruling, Ruling::of),
            record,
            aborted,
            gate_dropped,
            peer_closed,
            prefill_gone,
            flush_returned: flushed.is_ok(),
            adapter_failed,
            local,
            opened,
            phase,
            peer_died,
        }
    }
}

/// What one Gateway-free failure history ended in, read before the supervisor's own release.
struct HistoryEnd {
    ruling: Ruling,
    record: Option<LifecycleRecord>,
    aborted: bool,
    gate_dropped: bool,
    peer_closed: bool,
    prefill_gone: bool,
    /// The wrapper's flush returned within the bound.
    flush_returned: bool,
    /// The adapter itself reported a failure of its write or flush.
    adapter_failed: bool,
    /// The kind of the target's own first flush result after the handoff, only if [eligible] accepts it.
    local: Option<FlushKind>,
    /// The routed write was handed off whole and a window opened.
    opened: bool,
    phase: GatePhase,
    /// `PeerDies`: the reader was observed finished in the close action, before the abort's quit and release.
    peer_died: bool,
}

/// The failure histories of the R10 table that open (or fail to open) a window.
#[derive(Clone, Copy, Debug)]
enum History {
    /// Arming, then a write that is not the permitted line: the gate is never closed.
    NotTarget,
    /// An arming fact is false (the idle baseline fails): the gate is never armed or closed.
    ArmingFails,
    /// The routed write returns pending behind an earlier write job held in the Pool.
    RoutePending,
    /// The routed write returns the adapter's own failure: the reader is gone and the earlier write already failed.
    RouteError,
    /// The flag query fails.
    SampleError,
    /// An unloaded window shows no positive in two seconds.
    NoPositive,
    /// The observer is delayed past the first-positive bound.
    LateObserver,
    /// The observer is delayed past the hold cap after a first sample.
    HoldCap,
    /// The observer is delayed past the unloaded window.
    UnloadedDelayed,
    /// The gated reader closes unexpectedly inside the window.
    PeerDies,
    /// The close is asked for and really happens, but its observation is never made, with the call's flush pending.
    CloseUnobserved,
}

/// What a history must end in.
struct Expect {
    ruling: Ruling,
    aborted: bool,
    adapter_failed: bool,
    opened: bool,
    phase: GatePhase,
}

impl History {
    fn expect(self) -> Expect {
        let (ruling, aborted, adapter_failed, opened, phase) = match self {
            History::NotTarget => (
                Reason::NotTheTargetLine,
                false,
                false,
                false,
                GatePhase::Pass,
            ),
            History::ArmingFails => (Reason::SampleError, false, false, false, GatePhase::Pass),
            History::RoutePending => (
                Reason::RouteNotEntered,
                true,
                true,
                false,
                GatePhase::Released,
            ),
            History::RouteError => (
                Reason::RouteNotEntered,
                true,
                true,
                false,
                GatePhase::Released,
            ),
            History::SampleError => (Reason::SampleError, true, true, true, GatePhase::Released),
            History::NoPositive => (
                Reason::NoPositiveSample,
                true,
                false,
                true,
                GatePhase::Released,
            ),
            History::LateObserver => (
                Reason::NoPositiveSample,
                true,
                true,
                true,
                GatePhase::Released,
            ),
            History::HoldCap => (
                Reason::DeadlineBeforeRelease,
                true,
                true,
                true,
                GatePhase::Released,
            ),
            History::UnloadedDelayed => (
                Reason::ContrastMissing,
                true,
                false,
                true,
                GatePhase::Released,
            ),
            History::PeerDies => (
                Reason::NoPositiveSample,
                true,
                true,
                true,
                GatePhase::Released,
            ),
            History::CloseUnobserved => (
                Reason::DeadlineBeforeRelease,
                true,
                true,
                true,
                GatePhase::Released,
            ),
        };
        Expect {
            ruling: Ruling::Blocked(ruling),
            aborted,
            adapter_failed,
            opened,
            phase,
        }
    }
}

/// The adapter-outcome predicate of the teardown loop. The five in-flight abort histories accept only the target's
/// own attributed outcome: its completed write with a successful flush, or its `BrokenPipe`; an absent error never
/// stands in for a completion. Every other history keeps the exact equality with its expectation, ignoring `local`.
fn adapter_outcome_ok(
    history: History,
    local: Option<FlushKind>,
    adapter_failed: bool,
    expected: bool,
) -> bool {
    match history {
        History::SampleError
        | History::LateObserver
        | History::HoldCap
        | History::PeerDies
        | History::CloseUnobserved => matches!(
            (local, adapter_failed),
            (Some(FlushKind::Completed), false) | (Some(FlushKind::BrokenPipe), true)
        ),
        _ => adapter_failed == expected,
    }
}

async fn bare_history(history: History) -> HistoryEnd {
    let loaded = matches!(
        history,
        History::SampleError
            | History::LateObserver
            | History::HoldCap
            | History::PeerDies
            | History::CloseUnobserved
    );
    let mut bare = Bare::new(loaded)
        .await
        .unwrap_or_else(|why| panic!("{history:?}: BLOCKED({why:?})"));
    let target = call_line("echo", json!({"message": "synthetic"}));
    let scope_end = std::time::Instant::now() + CALL_SCOPE;
    if !matches!(history, History::ArmingFails) {
        bare.arm()
            .await
            .unwrap_or_else(|why| panic!("{history:?}: the idle baseline failed ({why:?})"));
    }
    let mut first = None;
    // The call start stand-in of C1 for the five in-flight abort histories, taken just before the target poll.
    let mut begun = None;
    // `PeerDies`: the reader's death observed in the window's close action; false while unobserved.
    let died = AtomicBool::new(false);
    let (role, sampled) = match history {
        History::NotTarget => {
            arm_gate(&bare.gate, scope_end);
            let polled = bare.poll_line(b"not the permitted line\n");
            assert!(
                matches!(polled, Poll::Ready(Ok(_))),
                "the write passed through"
            );
            (Role::Loaded, Sampled::default())
        }
        History::ArmingFails => {
            // The baseline query fails: the cell stops before it arms, so the gate is never closed.
            bare.looker = failing_looker(&bare.life.shared);
            first = bare.arm().await.err();
            assert_eq!(first, Some(Reason::SampleError), "the arming fact failed");
            (Role::Loaded, Sampled::default())
        }
        History::RoutePending => {
            let hold = bare.route.gate_job(GATE_CAP);
            let started = hold.clone();
            pipe_wait("the occupying job started", move || {
                started.started.load(Ordering::SeqCst)
            })
            .await;
            // An earlier write job waits behind it in the Pool, so the routed write finds the adapter busy.
            let mut cx = Context::from_waker(Waker::noop());
            let earlier = bare
                .route
                .enter(|| Pin::new(&mut bare.writer).poll_write(&mut cx, b"earlier\n"));
            assert!(
                matches!(earlier, Poll::Ready(Ok(_))),
                "the earlier write was queued"
            );
            arm_gate(&bare.gate, scope_end);
            let polled = bare.poll_line(&target);
            assert!(
                matches!(polled, Poll::Pending),
                "the routed write was not accepted"
            );
            // The peer is closed first and observed; only then the occupying job; the gate is aborted.
            bare.taking.quit.store(true, Ordering::SeqCst);
            let taking = bare.taking.clone();
            let closed = observed_within(PIPE_WAIT, move || taking.finished()).await;
            assert!(
                hold.plan_release(closed),
                "the peer's close was observed before the occupying job was released"
            );
            release_gate(&bare.gate, true);
            (Role::Loaded, Sampled::default())
        }
        History::RouteError => {
            // The reader is gone first. The earlier write runs inside the Pool and fails there; a marker job queued
            // behind it in the single worker finishes only after it, which is how its end is observed. The routed
            // write then collects that failure from the adapter: a returned error, not a pending.
            bare.taking.quit.store(true, Ordering::SeqCst);
            let taking = bare.taking.clone();
            assert!(
                observed_within(PIPE_WAIT, move || taking.finished()).await,
                "the reader closed"
            );
            let mut cx = Context::from_waker(Waker::noop());
            let earlier = bare
                .route
                .enter(|| Pin::new(&mut bare.writer).poll_write(&mut cx, b"earlier\n"));
            assert!(
                matches!(earlier, Poll::Ready(Ok(_))),
                "the earlier write was accepted before its failure"
            );
            let marker = bare.route.warm();
            pipe_wait(
                "the marker job behind the earlier write finished",
                move || marker.finished.load(Ordering::SeqCst),
            )
            .await;
            arm_gate(&bare.gate, scope_end);
            let polled = bare.poll_line(&target);
            assert!(
                matches!(polled, Poll::Ready(Err(_))),
                "the routed write returned the adapter's own failure"
            );
            release_gate(&bare.gate, true);
            (Role::Loaded, Sampled::default())
        }
        History::CloseUnobserved => {
            arm_gate(&bare.gate, scope_end);
            begun = Some(std::time::Instant::now());
            let polled = bare.poll_line(&target);
            assert!(
                matches!(polled, Poll::Ready(Ok(n)) if n == target.len()),
                "the target was handed off whole"
            );
            assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
            let open = window_open(&bare.gate).expect("the window opened");
            // The call's flush is owed and pending behind the gate while it is in its window.
            let mut cx = Context::from_waker(Waker::noop());
            assert!(
                matches!(
                    Pin::new(&mut bare.writer).poll_flush(&mut cx),
                    Poll::Pending
                ),
                "the call's flush is pending in the window"
            );
            // The close is asked for and really happens; only its observation is withheld.
            let mut sampled = Sampled::default();
            {
                let go = || bare.taking.release();
                let quit = || bare.taking.quit.store(true, Ordering::SeqCst);
                let unseen = || false;
                let acts = Acts {
                    release: &go,
                    close: &quit,
                    closed: &unseen,
                };
                close_in_budget(&bare.gate, &acts, open, &mut sampled).await;
            }
            let (phase, aborted, released, late) = {
                let g = relock(&bare.gate);
                (g.phase, g.aborted, g.released_at, g.late_release)
            };
            assert!(
                phase == GatePhase::Released && aborted,
                "the gate was aborted, not kept in its window"
            );
            let held_for = released.expect("the gate's release was recorded") - open;
            assert!(
                held_for <= HOLD_CAP && !late,
                "the gate was released inside its exact hold cap from the opening, not at an outer bound"
            );
            assert!(
                sampled.deadline && sampled.unobserved && !sampled.spanned(),
                "the missing observation is a recorded deadline miss, never a success"
            );
            let seen = bare.taking.clone();
            assert!(
                observed_within(PIPE_WAIT, move || seen.finished()).await,
                "the close that was really made is seen independently of the withheld observation"
            );
            (Role::Loaded, sampled)
        }
        _ => {
            match history {
                History::SampleError => {
                    bare.looker = failing_looker(&bare.life.shared);
                }
                History::LateObserver => {
                    bare.looker = lagged(
                        &bare.life.shared,
                        0,
                        FIRST_POSITIVE + Duration::from_millis(100),
                    );
                }
                History::HoldCap => {
                    bare.looker =
                        lagged(&bare.life.shared, 1, HOLD_CAP + Duration::from_millis(100));
                }
                History::UnloadedDelayed => {
                    bare.looker = lagged(&bare.life.shared, 0, STALL + Duration::from_millis(150));
                }
                _ => {}
            }
            arm_gate(&bare.gate, scope_end);
            begun = Some(std::time::Instant::now());
            let polled = bare.poll_line(&target);
            assert!(
                matches!(polled, Poll::Ready(Ok(n)) if n == target.len()),
                "the target was handed off whole"
            );
            assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
            if matches!(history, History::PeerDies) {
                bare.taking.quit.store(true, Ordering::SeqCst);
            }
            if matches!(history, History::UnloadedDelayed) {
                (Role::Quiet, bare.contrast_window().await)
            } else {
                (
                    Role::Loaded,
                    bare.window(true, matches!(history, History::PeerDies).then_some(&died))
                        .await,
                )
            }
        }
    };
    bare.finish(role, &sampled, first, begun, died.load(Ordering::SeqCst))
        .await
}

/// The test-only seam of a stalled prefill (R10): the one fixed prefill write of one pipe, held after its thread
/// owns the writer and before the write completes, until the opposing reader's close is observed or the existing
/// bound passes. The hold is a deterministic stand-in and claims no pipe pressure: no second write, no second prefill
/// and no further load exist. After the hold the write happens (it fails if the reader really closed) and the
/// thread drops its own writer. Nothing but the reader's closure lifts the hold before the bound, as for a write
/// blocked on a full pipe; the supervisor's release only drops a writer that was never started.
struct StallPrefill {
    writer: Mutex<Option<std::io::PipeWriter>>,
    /// The thread owns the writer and holds.
    parked: AtomicBool,
    failed: AtomicBool,
    written: AtomicUsize,
    /// The hold ended by the bound, not by the reader's close.
    capped: AtomicBool,
    /// The writer was dropped (the thread's own last act on its pipe).
    closed: AtomicBool,
    thread: OnceLock<Owned>,
}

impl Threaded for StallPrefill {
    fn owned(&self) -> &OnceLock<Owned> {
        &self.thread
    }
}

impl StallPrefill {
    fn new(writer: std::io::PipeWriter) -> Arc<Self> {
        let me = Arc::new(Self {
            writer: Mutex::new(Some(writer)),
            parked: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            written: AtomicUsize::new(0),
            capped: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            thread: OnceLock::new(),
        });
        let released = me.clone();
        register_release(move || drop(relock(&released.writer).take()));
        register_thread(me.clone());
        me
    }

    /// Starts the thread. The probe is the independent observation that the opposing reader's end is gone.
    fn start(self: &Arc<Self>, reader_gone: impl Fn() -> bool + Send + 'static) {
        let Some(mut writer) = relock(&self.writer).take() else {
            return;
        };
        let state = self.clone();
        let owned = Owned::spawn(move || {
            state.parked.store(true, Ordering::SeqCst);
            let end = std::time::Instant::now() + GATE_CAP;
            while !reader_gone() {
                if std::time::Instant::now() >= end {
                    state.capped.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            match writer.write_all(&prefill_bytes()) {
                Ok(()) => state.written.store(PREFILL, Ordering::SeqCst),
                Err(_) => state.failed.store(true, Ordering::SeqCst),
            }
            drop(writer);
            state.closed.store(true, Ordering::SeqCst);
        });
        let _ = self.thread.set(owned);
    }
}

/// The stalled prefill with its real opposing reader: closed first (the hold ends by the reader's closure, the write
/// fails, the writer ends) or left open at the teardown bound (the actor is unobserved and the record unclean, and
/// only the supervisor's release of the reader ends the hold afterwards).
async fn stalled_prefill(close_first: bool) -> (LifecycleRecord, Arc<StallPrefill>) {
    let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
    let route = life.published().await.expect("published");
    let (reader, writer) = std::io::pipe().expect("an own pipe");
    let taking = Taking::start(reader, false);
    let stall = StallPrefill::new(writer);
    let (watching_peer, watching_stall) = (taking.clone(), stall.clone());
    life.watch(move || watching_peer.finished());
    life.watch(move || watching_stall.finished());
    let warmed = route.warm();
    pipe_wait("the warm job finished", move || {
        warmed.finished.load(Ordering::SeqCst)
    })
    .await;
    let probe = taking.clone();
    stall.start(move || probe.finished());
    let parked = stall.clone();
    pipe_wait(
        "the stalled writer thread owns the writer and holds",
        move || parked.parked.load(Ordering::SeqCst),
    )
    .await;
    assert!(
        !stall.closed.load(Ordering::SeqCst),
        "the hold lasts while the reader is open"
    );
    if close_first {
        taking.quit.store(true, Ordering::SeqCst);
        let ended = stall.clone();
        pipe_wait("the held write ended after the reader closed", move || {
            ended.closed.load(Ordering::SeqCst)
        })
        .await;
    }
    life.request_teardown();
    let record = life.settled(PIPE_WAIT).await.expect("a record");
    (record, stall)
}

/// The queued target's end: its flush returns within the bound, with the adapter's own failure recorded.
async fn queued_failure(writer: &mut Observed, tally: &Mutex<Tally>, base: &Tally) -> bool {
    let flushed = tokio::time::timeout(
        PIPE_WAIT,
        std::future::poll_fn(|cx| Pin::new(&mut *writer).poll_flush(cx)),
    )
    .await;
    let t = relock(tally);
    matches!(flushed, Ok(Err(_)))
        && t.write_failed + t.flush_failed > base.write_failed + base.flush_failed
}

/// What the fallback cell keeps to read once the supervisor ended. The sampling handle is deliberately not among
/// it: it was finished with before the body returned. Only the negative Foreign hold keeps one independent worker
/// reference, to observe the same worker's native exit after the test's own cleanup.
struct Fallback {
    life: Owner,
    taking: Arc<Taking>,
    prefill: Option<Arc<Prefill>>,
    writer: Observed,
    tally: Arc<Mutex<Tally>>,
    base: Tally,
    held: Arc<Job>,
    own_end: Arc<Mutex<Option<std::io::PipeWriter>>>,
    kept: Option<Arc<Worker>>,
    /// The route, the gate and the reply pipe's two ends, kept alive as the cell had them.
    _alive: (RouteHandle, Arc<Mutex<GateState>>, Box<dyn std::any::Any>),
}

/// The supervisor's own callback while a real occupying job holds the Pool's only worker and the target write is
/// queued behind it: the body hands the target off and ends with no release, no close and no abort of its own. The
/// callback arranges the peer's close, and releases the held job (and a foreign pipe's end) only after it observed
/// that close. With the observation made to fail (the probe never sees the close, which really did happen), nothing
/// is released: the control is void, the Pool's record is unclean, and the job ends by its own cap (a gate job) or,
/// for a foreign read, when the test closes its own foreign writer after the actual disposition is known.
async fn fallback_cell(foreign: bool, observable: bool) {
    let label = format!("fallback foreign={foreign} observable={observable}");
    let (made, done) = under_supervisor(async move {
        let mut bare = Bare::new(true).await.expect("the rig");
        bare.arm().await.expect("the idle baseline");
        let own_end: Arc<Mutex<Option<std::io::PipeWriter>>> = Arc::default();
        let held = if foreign {
            let (reader, writer) = std::io::pipe().expect("an own pipe");
            *relock(&own_end) = Some(writer);
            bare.route.foreign_job(reader)
        } else {
            // A short cap in the unobserved variant, so the job ends before the Pool's shutdown bound.
            let cap = if observable {
                GATE_CAP
            } else {
                Duration::from_millis(1200)
            };
            bare.route.gate_job(cap)
        };
        let seen = bare.taking.clone();
        held.witness(move || seen.finished());
        let (arranging, probing) = (bare.taking.clone(), bare.taking.clone());
        register_release(hold_release(
            held.clone(),
            own_end.clone(),
            move || arranging.quit.store(true, Ordering::SeqCst),
            move || observable && probing.finished(),
        ));
        let started = held.clone();
        pipe_wait("the occupying job started", move || {
            started.started.load(Ordering::SeqCst)
        })
        .await;
        arm_gate(&bare.gate, std::time::Instant::now() + CALL_SCOPE);
        let target = call_line("echo", json!({"message": "synthetic"}));
        let polled = bare.poll_line(&target);
        assert!(
            matches!(polled, Poll::Ready(Ok(n)) if n == target.len()),
            "the target was handed off whole and queued behind the held job"
        );
        assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
        assert!(!held.finished.load(Ordering::SeqCst));
        // Only the negative Foreign hold keeps an independent worker reference past the supervisor.
        let kept = if foreign && !observable {
            Some(bare.life.shared.primary().expect("the worker's handle"))
        } else {
            None
        };
        // The sampling handle is finished with here, before the lifecycle's accounting.
        let Bare {
            life,
            route,
            looker,
            taking,
            prefill,
            gate,
            tally,
            base,
            writer,
            _keep,
        } = bare;
        drop(looker);
        Fallback {
            life,
            taking,
            prefill,
            writer,
            tally,
            base,
            held,
            own_end,
            kept,
            _alive: (route, gate, _keep),
        }
    })
    .await;
    let Fallback {
        life,
        taking,
        prefill,
        mut writer,
        tally,
        base,
        held,
        own_end,
        kept,
        _alive,
    } = made.expect("the body returned");
    assert!(done.panic.is_none(), "{label}");
    let record = life
        .record()
        .expect("the lifecycle thread stored its record");
    assert_eq!(done.ledger.pool_unclean, record.unclean(), "{label}");
    assert_eq!(
        (
            done.ledger.threads_panicked,
            done.ledger.threads_unobserved,
            done.ledger.releases_failed
        ),
        (0, 0, 0),
        "{label}"
    );
    assert!(
        taking.finished()
            && prefill
                .as_ref()
                .is_some_and(|p| p.finished() && p.closed.load(Ordering::SeqCst)),
        "{label}: the peer and the prefill ended"
    );
    if observable {
        assert!(
            held.release.load(Ordering::SeqCst)
                && held.peer_done.load(Ordering::SeqCst)
                && !held.expired.load(Ordering::SeqCst),
            "{label}: released by the callback after the observed close, in time"
        );
        assert_eq!(
            *relock(&held.freed),
            Some(true),
            "{label}: the job itself saw the peer endpoint closed at the instant it freed the worker"
        );
        assert!(
            (record.workers, record.signaled) == (1, 1)
                && record.opened == record.closed
                && record.unclean() == 0
                && done.settled,
            "{label}: a clean teardown, the worker's exit confirmed and the handles balanced"
        );
        assert!(
            queued_failure(&mut writer, &tally, &base).await,
            "{label}: the queued target failed with the adapter's own failure once its reader was gone"
        );
    } else {
        assert!(
            !held.release.load(Ordering::SeqCst)
                && held.expired.load(Ordering::SeqCst)
                && !held.peer_done.load(Ordering::SeqCst),
            "{label}: an unobserved disposition released nothing and voided the control"
        );
        assert!(
            !done.settled && record.unclean() >= 1,
            "{label}: the adverse record is the first failure"
        );
        if foreign {
            let kept = kept.expect("the negative Foreign hold keeps one worker reference");
            assert!(
                !held.finished.load(Ordering::SeqCst) && record.signaled == 0,
                "{label}: the held read kept the worker busy through the bound"
            );
            // The opposing reader's close is known independently (the peer actor ended). Only now the test closes
            // its own foreign writer; nothing else clears the registry.
            assert!(
                taking.finished(),
                "{label}: the actual disposition is known"
            );
            drop(relock(&own_end).take());
            assert!(
                observed_within(PIPE_WAIT, || held.finished.load(Ordering::SeqCst)).await,
                "{label}: the held read ended once its pipe end was closed"
            );
            assert!(
                queued_failure(&mut writer, &tally, &base).await,
                "{label}: the queued target failed with the adapter's own failure"
            );
            let shared = life.shared.clone();
            assert!(
                observed_within(Duration::from_secs(3), || {
                    shared.note_wait(kept.wait(0)) == Wait::Signaled
                })
                .await,
                "{label}: the same worker's native exit was observed after the cleanup"
            );
            drop(kept);
            assert_eq!(
                shared.counts.closed(),
                shared.counts.opened(),
                "{label}: the handles balance once the one retained reference is dropped"
            );
            // The earlier result stands: a later natural exit does not rewrite it.
            assert!(
                !done.settled
                    && done.ledger.pool_unclean == record.unclean()
                    && record.signaled == 0,
                "{label}: the initial adverse ledger is unchanged"
            );
        } else {
            assert!(
                held.finished.load(Ordering::SeqCst)
                    && (record.workers, record.signaled, record.expired) == (1, 1, 1),
                "{label}: the job ended by its own cap and the worker exited"
            );
        }
    }
}

/// What the panic history keeps to read after the supervisor ended: the lifecycle, the gate, the peer and the prefill.
type Probes = (
    Arc<Lifecycle>,
    Arc<Mutex<GateState>>,
    Arc<Taking>,
    Arc<Prefill>,
);

/// The failure and partial-construction paths of the R10 table, each with its own lifecycle owner and no Gateway.
/// A thread-owned handle is closed and a worker's native exit is confirmed, or the record and the supervisor's
/// closed counter say so; the body's own panic stays the cell failure.
#[tokio::test]
async fn controls_b4_pressure_probe_teardown_paths() {
    // Thread creation, runtime build and a startup panic: the owner exists first, nothing else was ever started.
    for (inject, queue) in [
        (
            Inject {
                spawn_fails: true,
                ..Inject::default()
            },
            false,
        ),
        (
            Inject {
                build_fails: true,
                ..Inject::default()
            },
            false,
        ),
        (
            Inject {
                build_panics: true,
                ..Inject::default()
            },
            false,
        ),
        (
            Inject {
                sharded: true,
                ..Inject::default()
            },
            true,
        ),
    ] {
        let (record, done) = under_supervisor(async move {
            let life = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
            assert!(life.published().await.is_none(), "no route is published");
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record of the failed start");
        assert!(record.startup_failed && record.queue_variant == queue && record.workers == 0);
        assert_eq!(
            done.ledger.pool_unclean, 1,
            "the startup failure is counted"
        );
        assert_eq!(
            (done.ledger.threads_panicked, done.ledger.threads_unobserved),
            (0, 0),
            "the thread was reclaimed"
        );
        assert!(done.panic.is_none() && !done.settled);
    }

    // The owner is dropped, with no abandon and no teardown request, before the route is published (the barrier
    // holds the publication back, so the order is the only one there is) and after it. The thread tears down by
    // itself, its record is clean, and the supervisor reads it.
    let (seen, done) = under_supervisor(async {
        let inject = Inject {
            held_publication: true,
            ..Inject::default()
        };
        let owner = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
        let observer = owner.observer();
        drop(owner);
        let record = observer.settled(PIPE_WAIT).await;
        (record, observer.published().await.is_some())
    })
    .await;
    let (record, published) = seen.expect("the body returned");
    let record = record.expect("a record");
    assert!(!published, "no route was ever published");
    assert!(record.shutdown_returned && record.workers == 0 && record.unclean() == 0);
    assert!(done.settled && done.ledger.pool_unclean == 0);
    let (record, done) = under_supervisor(async {
        let inject = Inject {
            held_publication: true,
            ..Inject::default()
        };
        let owner = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
        let observer = owner.observer();
        owner.open_publication();
        let route = owner.published().await.expect("published");
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        drop(route);
        drop(owner);
        observer.settled(PIPE_WAIT).await
    })
    .await;
    let record = record.flatten().expect("a record");
    assert_eq!(
        (record.workers, record.signaled, record.starts, record.stops),
        (1, 1, 1, 1)
    );
    assert_eq!((record.opened, record.closed, record.unclean()), (1, 1, 0));
    assert!(done.settled && done.ledger.pool_unclean == 0);

    // A failed duplication in the start callback: the first failure is kept, the exit cannot be confirmed.
    let (record, done) = under_supervisor(async {
        let inject = Inject {
            callback_fails: true,
            ..Inject::default()
        };
        let life = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
        let route = life.published().await.expect("published");
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        life.request_teardown();
        life.settled(PIPE_WAIT).await
    })
    .await;
    let record = record.flatten().expect("a record");
    assert!(record.latch && record.workers == 0 && record.unclean() > 0);
    assert_eq!(done.ledger.pool_unclean, record.unclean());
    let mut facts = Facts::NO_PROBLEM;
    apply_record(&mut facts, Some(&record));
    assert_eq!(
        rule(&facts, Role::Quiet, &table_negatives()),
        Ruling::Blocked(Reason::HandleProtocol)
    );

    // A failed, unexpected or timed-out native wait at exit: no fallback replaces it, and the latch is set once.
    for (wait, latched) in [
        (Wait::Failed, true),
        (Wait::Unexpected, true),
        (Wait::Timeout, false),
    ] {
        let (record, done) = under_supervisor(async move {
            let inject = Inject {
                exit_wait: Some(wait),
                ..Inject::default()
            };
            let life = Lifecycle::start(inject, Bounds::STANDARD, Duration::from_secs(60));
            let route = life.published().await.expect("published");
            let warmed = route.warm();
            pipe_wait("the warm job finished", move || {
                warmed.finished.load(Ordering::SeqCst)
            })
            .await;
            life.request_teardown();
            life.settled(PIPE_WAIT).await
        })
        .await;
        let record = record.flatten().expect("a record");
        assert_eq!(
            (record.workers, record.signaled, record.latch),
            (1, 0, latched),
            "{wait:?}"
        );
        assert!(record.unclean() > 0 && done.ledger.pool_unclean == record.unclean());
    }

    // A peer or prefill actor that is never observed finished: unclean, and the wait for it is bounded.
    let (record, done) = under_supervisor(async {
        let bounds = Bounds {
            peer: Duration::from_millis(100),
            ..Bounds::STANDARD
        };
        let life = Lifecycle::start(Inject::default(), bounds, Duration::from_secs(60));
        life.watch(|| false);
        life.published().await.expect("published");
        life.request_teardown();
        life.settled(PIPE_WAIT).await
    })
    .await;
    let record = record.flatten().expect("a record");
    assert!(!record.observed && record.unclean() == 1);
    assert_eq!(done.ledger.pool_unclean, 1);

    // A stalled prefill write: the one fixed prefill held after its thread owns the writer (a deterministic hold
    // that claims no pipe pressure), released only by the closure of its real opposing reader.
    let (ended, done) = under_supervisor(stalled_prefill(true)).await;
    let (record, stall) = ended.expect("the body returned");
    assert!(record.observed && record.unclean() == 0);
    assert!(
        stall.finished()
            && stall.closed.load(Ordering::SeqCst)
            && stall.failed.load(Ordering::SeqCst)
            && !stall.capped.load(Ordering::SeqCst)
            && stall.written.load(Ordering::SeqCst) == 0,
        "the reader's close ended the hold, the write failed and the writer ended"
    );
    assert!(done.settled && done.ledger.pool_unclean == 0);
    let (ended, done) = under_supervisor(stalled_prefill(false)).await;
    let (record, stall) = ended.expect("the body returned");
    assert!(!record.observed && record.unclean() >= 1);
    // The supervisor's release also lets the gated reader read, and it finds nothing while the held write is the
    // only writer: only the hold's own bound ends it, and the write that follows completes (the pipe is empty).
    assert!(
        stall.finished()
            && stall.closed.load(Ordering::SeqCst)
            && stall.capped.load(Ordering::SeqCst)
            && !stall.failed.load(Ordering::SeqCst)
            && stall.written.load(Ordering::SeqCst) == PREFILL,
        "the hold ended by its bound after the record, and the writer ended"
    );
    assert_eq!(done.ledger.pool_unclean, record.unclean());
    assert_eq!(
        (done.ledger.threads_unobserved, done.ledger.threads_panicked),
        (0, 0)
    );

    // An occupying control job that ends by its own cap: its history is void.
    let (record, done) = under_supervisor(async {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let route = life.published().await.expect("published");
        let gate = route.gate_job(Duration::from_millis(100));
        pipe_wait("the control job ended by its cap", {
            let gate = gate.clone();
            move || gate.expired.load(Ordering::SeqCst) && gate.finished.load(Ordering::SeqCst)
        })
        .await;
        life.request_teardown();
        life.settled(PIPE_WAIT).await
    })
    .await;
    let record = record.flatten().expect("a record");
    assert_eq!(record.expired, 1);
    assert_eq!(done.ledger.pool_unclean, record.unclean());
    assert!(!done.settled);
    let mut facts = Facts::NO_PROBLEM;
    facts.expired = true;
    assert_eq!(
        rule(&facts, Role::Quiet, &table_negatives()),
        Ruling::Blocked(Reason::ControlExpired)
    );

    // An occupying job released later than its planned bound from its own start: the control is void, and the
    // job is still released.
    let (record, done) = under_supervisor(async {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let route = life.published().await.expect("published");
        let gate = route.gate_job(GATE_CAP);
        let started = gate.clone();
        pipe_wait("the occupying job started", move || {
            started.started.load(Ordering::SeqCst)
        })
        .await;
        tokio::time::sleep(PLAN_RELEASE + Duration::from_millis(100)).await;
        gate.plan_release(true);
        let ended = gate.clone();
        pipe_wait("the late release took effect", move || {
            ended.finished.load(Ordering::SeqCst)
        })
        .await;
        life.request_teardown();
        life.settled(PIPE_WAIT).await
    })
    .await;
    let record = record.flatten().expect("a record");
    assert_eq!(record.expired, 1, "the late release voided the control");
    assert_eq!(done.ledger.pool_unclean, record.unclean());

    // A worker still busy at the bound: its exit is not confirmed (the bounds here are 100 ms), and the natural exit
    // is asserted separately after the occupying job ends by itself.
    let (record, done) = under_supervisor(async {
        let bounds = Bounds {
            peer: Duration::from_millis(100),
            shutdown: Duration::from_millis(100),
            exit: Duration::from_millis(100),
        };
        let life = Lifecycle::start(Inject::default(), bounds, Duration::from_secs(60));
        let route = life.published().await.expect("published");
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        let busy = route.gate_job(Duration::from_millis(900));
        let started = busy.clone();
        pipe_wait("the occupying job started", move || {
            started.started.load(Ordering::SeqCst)
        })
        .await;
        let kept = life.shared.primary().expect("the worker's handle");
        life.request_teardown();
        let record = life.settled(PIPE_WAIT).await.expect("a record");
        assert_eq!(
            (record.workers, record.signaled),
            (1, 0),
            "no exit was confirmed"
        );
        let shared = life.shared.clone();
        let ended = observed_within(Duration::from_secs(3), || {
            shared.note_wait(kept.wait(0)) == Wait::Signaled
        })
        .await;
        assert!(ended, "the worker exited by itself once the job ended");
        drop(kept);
        Some(record)
    })
    .await;
    let record = record.flatten().expect("a record");
    assert!(record.unclean() >= 1 && done.ledger.pool_unclean == record.unclean());

    // A busy worker with a queued target when the shutdown begins: the peer endpoint is closed first, the
    // occupying job is released after the shutdown began, and the queued target is expected to run and fail with the
    // adapter's own failure. No claim is made that it was discarded.
    let (record, done) = under_supervisor(async {
        let life = Lifecycle::start(Inject::default(), Bounds::STANDARD, Duration::from_secs(60));
        let route = life.published().await.expect("published");
        let warmed = route.warm();
        pipe_wait("the warm job finished", move || {
            warmed.finished.load(Ordering::SeqCst)
        })
        .await;
        let busy = route.gate_job(GATE_CAP);
        let started = busy.clone();
        pipe_wait("the occupying job started", move || {
            started.started.load(Ordering::SeqCst)
        })
        .await;
        let (read_end, write_end) = std::io::pipe().expect("an own pipe");
        let (out_read, _out_write) = std::io::pipe().expect("an own pipe");
        let (mut stdin, _stdout) =
            crate::spawn::wrap_real(OwnedHandle::from(write_end), OwnedHandle::from(out_read))
                .expect("the production pipe wrapper");
        let mut cx = Context::from_waker(Waker::noop());
        let polled = route.enter(|| Pin::new(&mut stdin).poll_write(&mut cx, b"queued\n"));
        assert!(
            matches!(polled, Poll::Ready(Ok(7))),
            "the handoff of the queued target was ready"
        );
        drop(read_end);
        life.request_teardown();
        let begun = life.observer();
        pipe_wait("the shutdown began", move || {
            begun.begun.load(Ordering::SeqCst)
        })
        .await;
        busy.plan_release(true);
        let failure = std::future::poll_fn(|cx| Pin::new(&mut stdin).poll_flush(cx)).await;
        assert!(failure.is_err(), "the adapter's own failure was observed");
        assert!(
            busy.finished.load(Ordering::SeqCst) && !busy.expired.load(Ordering::SeqCst),
            "the occupying job ended by its release"
        );
        life.settled(PIPE_WAIT).await
    })
    .await;
    let record = record.flatten().expect("a record");
    assert_eq!(
        (record.workers, record.signaled, record.starts, record.stops),
        (1, 1, 1, 1)
    );
    assert_eq!(record.unclean(), 0);
    assert!(done.settled);

    // The adapter-outcome predicate over the recorded local result and the adapter's failure, as a pure table with
    // no live I/O. The five in-flight abort histories accept only the target's own attributed completed write or
    // `BrokenPipe`; a missing error is not a completion. Every other history keeps the exact equality with its
    // expectation and ignores the local result.
    let five = [
        History::SampleError,
        History::LateObserver,
        History::HoldCap,
        History::PeerDies,
        History::CloseUnobserved,
    ];
    let kinds = [
        None,
        Some(FlushKind::Completed),
        Some(FlushKind::BrokenPipe),
        Some(FlushKind::Other),
    ];
    for (local, failed, accepted) in [
        (Some(FlushKind::Completed), false, true),
        (Some(FlushKind::BrokenPipe), true, true),
        (None, false, false),
        (None, true, false),
        (Some(FlushKind::Other), false, false),
        (Some(FlushKind::Other), true, false),
        (Some(FlushKind::Completed), true, false),
        (Some(FlushKind::BrokenPipe), false, false),
    ] {
        for history in five {
            assert_eq!(
                adapter_outcome_ok(history, local, failed, history.expect().adapter_failed),
                accepted,
                "{history:?}: {local:?} with adapter_failed {failed}"
            );
        }
    }
    for history in [
        History::NotTarget,
        History::ArmingFails,
        History::RoutePending,
        History::RouteError,
        History::NoPositive,
        History::UnloadedDelayed,
    ] {
        let expected = history.expect().adapter_failed;
        for local in kinds {
            for failed in [false, true] {
                assert_eq!(
                    adapter_outcome_ok(history, local, failed, expected),
                    failed == expected,
                    "{history:?}: {local:?} with adapter_failed {failed}"
                );
            }
        }
    }

    // The failure histories that open, or fail to open, a window with the observer wrapper, a routed write, a gate,
    // a peer and a prefill: each ends in its typed first failure, with the peer and prefill ended, the wrapper
    // dropped, the gate aborted only where the history aborts it, the flush's result returned, the worker's native
    // exit confirmed, the handles balanced and the supervisor's closed counter clean. The adapter's own failure is
    // observed where the history makes one; the five in-flight abort histories instead accept only the target's own
    // attributed outcome, a completed write with its flush or a `BrokenPipe`, since the OS decides which, and the
    // deterministic adapter-failure coverage stays in `RoutePending`, `RouteError` and the queued busy-worker cell.
    // `PeerDies` also requires its reader's death observed in the close action, before the abort's quit and release.
    for history in [
        History::NotTarget,
        History::ArmingFails,
        History::RoutePending,
        History::RouteError,
        History::SampleError,
        History::NoPositive,
        History::LateObserver,
        History::HoldCap,
        History::UnloadedDelayed,
        History::PeerDies,
        History::CloseUnobserved,
    ] {
        let expect = history.expect();
        let (end, done) = under_supervisor(bare_history(history)).await;
        let end = end.expect("the history ended");
        assert_eq!(end.ruling, expect.ruling, "{history:?}");
        assert!(
            end.peer_closed && end.prefill_gone && end.gate_dropped && end.flush_returned,
            "{history:?}: peer closed {}, prefill gone {}, wrapper dropped {}, flush returned {}",
            end.peer_closed,
            end.prefill_gone,
            end.gate_dropped,
            end.flush_returned
        );
        if matches!(history, History::PeerDies) {
            assert!(
                end.peer_died,
                "{history:?}: the reader's death was not observed before the abort"
            );
        }
        assert_eq!(
            (end.aborted, end.opened, end.phase),
            (expect.aborted, expect.opened, expect.phase),
            "{history:?}: the gate's history"
        );
        assert!(
            adapter_outcome_ok(
                history,
                end.local,
                end.adapter_failed,
                expect.adapter_failed
            ),
            "{history:?}: the adapter's own failure"
        );
        let record = end.record.expect("a record");
        assert!(
            record.workers == 1
                && record.signaled == 1
                && record.opened == record.closed
                && !record.latch
                && record.unclean() == 0,
            "{history:?}: the Pool ended clean with its one worker confirmed exited"
        );
        assert!(done.settled && done.ledger.pool_unclean == 0, "{history:?}");
    }

    // The supervisor's own callback with a real occupying job of each kind and the target queued behind it.
    for foreign in [false, true] {
        for observable in [true, false] {
            fallback_cell(foreign, observable).await;
        }
    }

    // A panic of the body inside an open window, with the wrapper, the routed write, the gate, the peer and the
    // prefill all alive: the supervisor releases, the lifecycle thread tears down, the panic stays the failure.
    let probes: Arc<Mutex<Option<Probes>>> = Arc::default();
    let slot = probes.clone();
    let done = observe_pipe_cell(async move {
        let mut bare = Bare::new(true).await.expect("the rig");
        bare.arm().await.expect("the idle baseline");
        *relock(&slot) = Some((
            bare.life.observer(),
            bare.gate.clone(),
            bare.taking.clone(),
            bare.prefill.clone().expect("loaded"),
        ));
        arm_gate(&bare.gate, std::time::Instant::now() + CALL_SCOPE);
        let target = call_line("echo", json!({"message": "synthetic"}));
        let polled = bare.poll_line(&target);
        assert!(matches!(polled, Poll::Ready(Ok(_))));
        assert_eq!(relock(&bare.gate).phase, GatePhase::Window);
        panic!("synthetic body failure inside the window");
    })
    .await;
    let payload = done
        .panic
        .expect("the body's own panic is the cell failure");
    assert!(
        payload
            .downcast_ref::<&str>()
            .is_some_and(|m| m.contains("synthetic body failure")),
        "the first failure is preserved"
    );
    let (life, gate, taking, prefill) = relock(&probes).take().expect("the rig was built");
    let record = life
        .record()
        .expect("the lifecycle thread stored its record");
    assert!(
        record.workers == 1 && record.signaled == 1 && record.opened == record.closed,
        "the worker's native exit was confirmed and the handles balanced"
    );
    assert_eq!(record.unclean(), 0);
    assert_eq!(done.ledger.pool_unclean, 0, "the teardown ran clean");
    {
        let g = relock(&gate);
        assert!(
            g.aborted && g.dropped,
            "the gate was aborted and the wrapper dropped"
        );
    }
    assert!(taking.finished(), "the peer thread ended");
    assert!(
        prefill.finished() && prefill.closed.load(Ordering::SeqCst),
        "the prefill ended and closed its duplicate"
    );
    assert_eq!(
        (done.ledger.threads_unobserved, done.ledger.threads_panicked),
        (0, 0)
    );
    assert!(done.settled);
}

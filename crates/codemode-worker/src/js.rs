//! P0 javascript payload: one script in a Runtime of its own on a thread of its own (long-parallel-runs spec S1, S2,
//! S8). Each run has one Runtime and Context with only the ECMAScript standard built-ins, one `tools` and one
//! `console`: no module loader and no file, network or process API. `tools` has `call`, the `search` and `describe`
//! aliases over the same native call (all three return a Promise), `wait` and `result`. `console` only keeps text for
//! the run's Result. The heap is the Worker's own allocator, the own time is the thread's CPU time, and the stack limit
//! is the engine's.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use codemode_protocol::{
    CallOutcome, Envelope, ErrorBody, ErrorCode, Json, Limit, LimitKind, Message, Output, RunId,
    Side, Stage, WireError, content_blocks, encode, encoded_len, limits, parse,
};
use rquickjs::context::intrinsic::{
    Date, Eval, Json as JsonIntrinsic, MapSet, Promise as PromiseIntrinsic, Proxy, RegExp,
    RegExpCompiler, TypedArrays, WeakRef,
};
use rquickjs::function::{Opt, Rest};
use rquickjs::object::{Accessor, Filter};
use rquickjs::promise::PromiseState;
use rquickjs::{Context, Ctx, Exception, Function, Object, Persistent, Promise, Runtime, Value};

use crate::heap::{Gauge, Heap};

/// ECMAScript 표준 내장만(Performance·DOMException은 넣지 않는다).
type Standard = (
    Date,
    Eval,
    RegExpCompiler,
    RegExp,
    JsonIntrinsic,
    Proxy,
    MapSet,
    TypedArrays,
    PromiseIntrinsic,
    WeakRef,
);

const TIME: Duration = Duration::from_millis(limits::JS_TIME_MS);

/// The reserved discovery server ID (m2-run-code spec R6).
const RESERVED: &str = "__codemode__";

/// The fields of a tool result, which the Promise of a call refuses to give: old code that reads a result without
/// `await` must fail loudly.
const RESULT_FIELDS: [&str; 3] = ["content", "structuredContent", "isError"];

const MAX_WAITS: usize = 4;
const MAX_WAIT_MS: f64 = 3_600_000.0;

/// One tool call of a script.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Call {
    pub server_id: String,
    pub tool_id: String,
    pub arguments: Json,
}

/// What reaches a waiting script.
#[derive(Debug)]
pub enum Incoming {
    Reply(u32, CallOutcome),
    Cancel,
}

/// The script's way out of its thread.
pub trait Link {
    /// Sends one ToolCall; its reply comes through `next`.
    fn send(&mut self, call_id: u32, call: Call);
    /// The next reply or Cancel; None once `until` has passed without one. Without `until` it waits.
    fn next(&mut self, until: Option<Instant>) -> Option<Incoming>;
}

/// What a script is run with.
pub struct Setup {
    pub run_id: RunId,
    /// Set from outside, so that a computing script stops at its next interrupt.
    pub cancel: Arc<AtomicBool>,
    /// The CPU time of the calling thread.
    pub cpu: Box<dyn Fn() -> Duration + Send>,
    /// Told the bytes held and asked when the script passes the heap ceiling; the thread then stays parked.
    pub over: Box<dyn Fn(usize) + Send>,
}

/// How a script ended. Its Runtime is closed by then.
#[derive(Debug)]
pub struct Ran {
    /// None: the run was cancelled, so only `Closed` is due.
    pub end: Option<Result<Output, ErrorBody>>,
    /// False after an engine or unclassified error, and after `js_heap` (what a stop at the mark leaves in the process
    /// is more than S8's R): the Worker takes no new script.
    pub reusable: bool,
}

/// Why a script has no output.
enum End {
    Cancelled,
    Error(ErrorBody),
    Engine(ErrorBody),
}

/// The objects `tools.result` made in this run, remembered by identity with the output each stands for.
#[derive(Default)]
struct Made<'js> {
    freeze: Option<Function<'js>>,
    results: Vec<(Object<'js>, Output)>,
}

/// Every engine value the native functions keep.
#[derive(Default)]
struct Script<'js> {
    made: Made<'js>,
    /// Calls not yet sent, in call order.
    queued: VecDeque<(u32, Call, Settle<'js>)>,
    open: BTreeMap<u32, Settle<'js>>,
    /// The pending `tools.wait`s, in the order they were made.
    waits: Vec<(Instant, Function<'js>)>,
    next_call: u32,
    /// The ToolCall frame bytes of the queued and sent calls, headers included, and the bytes of `console`.
    bytes: u64,
    /// A refusal that ends the run.
    refusal: Option<ErrorBody>,
    /// The console text, its lines joined by `\n`; None before the first line.
    console: Option<String>,
    /// Set when the completion value is taken: a console line written after that is dropped.
    sealed: bool,
    /// The engine's `String` and its "is an Error" test, taken before any script runs.
    format: Option<(Function<'js>, Function<'js>)>,
}

/// The resolve and reject functions of a call's Promise.
type Settle<'js> = (Function<'js>, Function<'js>);

/// The rejected Promises without a handler, each with its arrival number and reason.
type Rejections =
    Rc<RefCell<HashMap<Persistent<Value<'static>>, (u64, Persistent<Value<'static>>)>>>;

/// Empties what holds engine values when the engine scope ends: none may outlive the context through Rust state.
struct Clear<'js>(Rc<RefCell<Script<'js>>>, Rejections);

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        if let Ok(mut script) = self.0.try_borrow_mut() {
            *script = Script::default();
        }
        if let Ok(mut rejected) = self.1.try_borrow_mut() {
            rejected.clear();
        }
    }
}

/// What ends a script from outside its own code; the interrupt handler and the engine loop look at the same.
struct Flags {
    cancel: Arc<AtomicBool>,
    gauge: Rc<Gauge>,
    /// The CPU milliseconds at the interrupt that ended the script.
    timed: Cell<Option<u64>>,
    refused: Cell<bool>,
}

impl Flags {
    fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
            || self.refused.get()
            || self.timed.get().is_some()
            || self.gauge.marked().is_some()
    }
}

#[derive(Clone)]
struct Env<'js> {
    run_id: RunId,
    flags: Rc<Flags>,
    script: Rc<RefCell<Script<'js>>>,
    /// The engine's InternalError prototype.
    internal: Option<Object<'js>>,
}

impl<'js> Env<'js> {
    /// Ends the run with this refusal; the script cannot catch it.
    fn refuse(&self, refusal: ErrorBody) {
        self.script.borrow_mut().refusal = Some(refusal);
        self.flags.refused.set(true);
    }

    /// What has already ended the run, before any other verdict.
    fn check(&self) -> Result<(), End> {
        if self.flags.cancel.load(Ordering::Relaxed) {
            return Err(End::Cancelled);
        }
        if let Some(refusal) = self.script.borrow().refusal.clone() {
            return Err(End::Error(refusal));
        }
        if let Some(ms) = self.flags.timed.get() {
            let message = "engine time limit exceeded";
            return Err(End::Error(limited(message, LimitKind::JsTime, ms)));
        }
        if let Some(bytes) = self.flags.gauge.marked() {
            return Err(End::Error(heap_limit(bytes)));
        }
        Ok(())
    }

    /// The verdict of a failed engine step.
    fn failed(&self, ctx: &Ctx<'js>, e: rquickjs::Error) -> End {
        // Taken first: a pending exception must not stay behind a verdict.
        let thrown = matches!(e, rquickjs::Error::Exception).then(|| ctx.catch());
        match (self.check(), thrown) {
            (Err(end), _) => end,
            (Ok(()), Some(thrown)) => self.verdict(thrown),
            (Ok(()), None) => match e {
                rquickjs::Error::Allocation => End::Engine(heap_limit(self.flags.gauge.live())),
                _ => End::Engine(fail(ErrorCode::RuntimeError, "engine error")),
            },
        }
    }

    /// A thrown value or rejection reason that nothing handled. A value shaped like the engine's memory error is the
    /// engine's only with its own InternalError prototype and no own name: a script cannot see that constructor.
    fn verdict(&self, thrown: Value<'js>) -> End {
        let Some(error) = thrown.as_object().cloned().and_then(Exception::from_object) else {
            let message = "uncaught non-Error exception";
            return End::Error(fail(ErrorCode::RuntimeError, message));
        };
        let name: String = error.as_object().get("name").unwrap_or_default();
        let message = error.message().unwrap_or_default();
        let object = error.as_object();
        let engine = self.internal.as_ref().is_some_and(|proto| {
            object
                .get_prototype()
                .is_some_and(|p| p.as_value() == proto.as_value())
        }) && !object
            .own_keys::<String>(Filter::new().string())
            .any(|key| key.is_ok_and(|key| key == "name"));
        let verdict = fail(ErrorCode::RuntimeError, &format!("{name}: {message}"));
        // Reading the name or the message may have run script code.
        match self.check() {
            Err(end) => end,
            Ok(()) if engine && name == "InternalError" && message == "out of memory" => {
                End::Engine(heap_limit(self.flags.gauge.live()))
            }
            Ok(()) => End::Error(verdict),
        }
    }
}

/// Runs one script to its end. A panic is caught and ends the run as an engine error.
pub fn run(code: &str, link: &mut impl Link, setup: Setup) -> Ran {
    let gauge = Rc::new(Gauge::default());
    let ran = panic::catch_unwind(AssertUnwindSafe(|| {
        engine(code, link, setup, gauge.clone())
    }));
    let ran =
        ran.unwrap_or_else(|_| Err(End::Engine(fail(ErrorCode::RuntimeError, "engine panic"))));
    let (end, reusable) = match ran {
        Ok(output) => (Some(Ok(output)), true),
        // The cancel may have come after the mark was passed.
        Err(End::Cancelled) => (None, gauge.marked().is_none()),
        Err(End::Error(e)) => {
            let kept = e.limit.is_none_or(|limit| limit.kind != LimitKind::JsHeap);
            (Some(Err(e)), kept)
        }
        Err(End::Engine(e)) => (Some(Err(e)), false),
    };
    Ran { end, reusable }
}

/// The Runtime's life: built, the script driven to its end, dropped.
fn engine(code: &str, link: &mut impl Link, setup: Setup, gauge: Rc<Gauge>) -> Result<Output, End> {
    let Setup {
        run_id,
        cancel,
        cpu,
        over,
    } = setup;
    let begun = cpu();
    let heap = Heap::new(
        gauge.clone(),
        limits::JS_HEAP,
        limits::JS_HEAP_CEILING,
        over,
    );
    let refused = |what| End::Engine(fail(ErrorCode::ResourceLimitExceeded, what));
    // The engine's own memory limit stays off: the allocator enforces the mark and the ceiling.
    let rt = Runtime::new_with_alloc(heap).map_err(|_| refused("engine runtime"))?;
    rt.set_max_stack_size(limits::JS_STACK);
    let flags = Rc::new(Flags {
        cancel,
        gauge,
        timed: Cell::new(None),
        refused: Cell::new(false),
    });
    let watched = flags.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        if watched.stopping() {
            return true;
        }
        let used = cpu().saturating_sub(begun);
        let over = used >= TIME;
        if over {
            watched.timed.set(Some(observed(used.as_millis())));
        }
        over
    })));
    let rejected = Rejections::default();
    let seen = rejected.clone();
    let arrivals = Cell::new(0_u64);
    rt.set_host_promise_rejection_tracker(Some(Box::new(move |ctx, promise, reason, handled| {
        let key = Persistent::save(&ctx, promise);
        if handled {
            seen.borrow_mut().remove(&key);
        } else {
            arrivals.set(arrivals.get() + 1);
            let reason = Persistent::save(&ctx, reason);
            seen.borrow_mut().insert(key, (arrivals.get(), reason));
        }
    })));
    let cx = Context::custom::<Standard>(&rt).map_err(|_| refused("engine context"))?;
    cx.with(|ctx| {
        let script = Rc::new(RefCell::new(Script::default()));
        let _clear = Clear(script.clone(), rejected.clone());
        let mut env = Env {
            run_id,
            flags,
            script,
            internal: None,
        };
        env.internal = Some(install(&ctx, &env).map_err(|e| env.failed(&ctx, e))?);
        drive(&ctx, &env, &rejected, code, link)
    })
}

/// Jobs, sends and waits until nothing of the run is left (S1), then the completion value.
fn drive<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    rejected: &Rejections,
    code: &str,
    link: &mut impl Link,
) -> Result<Output, End> {
    let top = ctx.eval_promise(code).map_err(|e| env.failed(ctx, e))?;
    env.check()?;
    // The Promises the run waits on itself: their rejection is the script's error, not an unhandled one.
    let mut own = vec![top.as_value().clone()];
    let mut current: Promise<'js> = top.clone();
    let mut completion = None;
    let value = loop {
        if current.state() == PromiseState::Pending {
            match current.finish::<Value>() {
                Ok(_) | Err(rquickjs::Error::WouldBlock) => {}
                // A rejected script is judged below; any other error is a failed job.
                Err(e) if current.state() != PromiseState::Rejected => {
                    return Err(env.failed(ctx, e));
                }
                Err(_) => {
                    ctx.catch();
                }
            }
        }
        env.check()?;
        if current.state() == PromiseState::Rejected {
            return Err(script_error(ctx, env, &current, link));
        }
        if let Err(e) = ctx.drain_jobs() {
            let thrown = e.into_value(ctx).map_err(|e| env.failed(ctx, e))?;
            env.check()?;
            return Err(env.verdict(thrown));
        }
        env.check()?;
        if completion.is_none() && current.state() == PromiseState::Resolved {
            let read = || -> rquickjs::Result<Value<'js>> {
                let value = current
                    .result::<Value>()
                    .ok_or(rquickjs::Error::WouldBlock)??;
                // The top-level eval resolves to `{value}`.
                match (current == top, value.as_object()) {
                    (true, Some(wrapped)) => wrapped.get("value"),
                    _ => Ok(value),
                }
            };
            let value = read().map_err(|e| env.failed(ctx, e))?;
            if let Some(next) = value.as_promise() {
                current = next.clone();
                own.push(current.as_value().clone());
                continue;
            }
            completion = Some(value);
        }
        send(env, link);
        let until = {
            let script = env.script.borrow();
            if script.open.is_empty() && script.waits.is_empty() {
                match completion.take() {
                    Some(value) => break value,
                    None => {
                        let message = "the script waits for a Promise that nothing can settle";
                        return Err(End::Error(fail(ErrorCode::RuntimeError, message)));
                    }
                }
            }
            script.waits.iter().map(|(at, _)| *at).min()
        };
        let step = match link.next(until) {
            Some(Incoming::Reply(call_id, outcome)) => settle(ctx, env, call_id, outcome),
            Some(Incoming::Cancel) => return Err(End::Cancelled),
            None => fire(ctx, env),
        };
        step.map_err(|e| env.failed(ctx, e))?;
    };
    if let Some(reason) = unhandled(ctx, rejected, &own).map_err(|e| env.failed(ctx, e))? {
        return Err(env.verdict(reason));
    }
    // Serialized once; a call or wait made meanwhile is never sent.
    let output = output(ctx, env, value).map_err(|e| env.failed(ctx, e))?;
    env.check()?;
    output.ok_or_else(|| {
        let message = "result is not representable JSON";
        End::Error(fail(ErrorCode::RuntimeError, message))
    })
}

/// Sends the queued calls in call order while fewer than eight are open.
fn send(env: &Env<'_>, link: &mut impl Link) {
    let script = &mut *env.script.borrow_mut();
    while script.open.len() < limits::MAX_OPEN_CALLS {
        let Some((call_id, call, settle)) = script.queued.pop_front() else {
            break;
        };
        script.open.insert(call_id, settle);
        link.send(call_id, call);
    }
}

/// Settles a call's Promise with its outcome (the R5 table).
fn settle<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    call_id: u32,
    outcome: CallOutcome,
) -> rquickjs::Result<()> {
    let Some((resolve, reject)) = env.script.borrow_mut().open.remove(&call_id) else {
        return Ok(());
    };
    match reply(ctx, outcome) {
        Ok(value) => resolve.call((value,)),
        Err(rquickjs::Error::Exception) => reject.call((ctx.catch(),)),
        Err(e) => Err(e),
    }
}

/// Resolves the waits that are due, earliest first.
fn fire<'js>(_ctx: &Ctx<'js>, env: &Env<'js>) -> rquickjs::Result<()> {
    let now = Instant::now();
    let mut due = Vec::new();
    env.script.borrow_mut().waits.retain(|(at, resolve)| {
        let is_due = *at <= now;
        if is_due {
            due.push((*at, resolve.clone()));
        }
        !is_due
    });
    due.sort_by_key(|(at, _)| *at);
    for (_, resolve) in due {
        resolve.call::<_, ()>(())?;
    }
    Ok(())
}

/// The top-level rejection (S1): what is not sent is dropped, what was sent is waited for, and no script runs again.
fn script_error<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    rejected: &Promise<'js>,
    link: &mut impl Link,
) -> End {
    // `result` throws the reason of a rejected Promise.
    let _ = rejected.result::<Value>();
    let end = env.verdict(ctx.catch());
    {
        let script = &mut *env.script.borrow_mut();
        script.queued.clear();
        script.waits.clear();
    }
    while !env.script.borrow().open.is_empty() {
        match link.next(None) {
            Some(Incoming::Reply(call_id, _)) => {
                env.script.borrow_mut().open.remove(&call_id);
            }
            Some(Incoming::Cancel) | None => return End::Cancelled,
        }
    }
    end
}

/// The reason of the first rejected Promise that still has no handler.
fn unhandled<'js>(
    ctx: &Ctx<'js>,
    rejected: &Rejections,
    own: &[Value<'js>],
) -> rquickjs::Result<Option<Value<'js>>> {
    let mut left: Vec<_> = rejected.borrow_mut().drain().collect();
    left.sort_by_key(|(_, (arrival, _))| *arrival);
    for (promise, (_, reason)) in left {
        if !own.contains(&promise.restore(ctx)?) {
            return reason.restore(ctx).map(Some);
        }
    }
    Ok(None)
}

fn observed(n: u128) -> u64 {
    n.min(u128::from(Limit::MAX_OBSERVED)) as u64
}

/// The completion value as the Result output: a `tools.result` object by identity, any other value as JSON with no
/// content blocks, so no object turns into blocks by its shape. The run's console text, when there is any, is one text
/// block before them. None when the value is not representable JSON.
fn output<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    value: Value<'js>,
) -> rquickjs::Result<Option<Output>> {
    let console = {
        let script = &mut *env.script.borrow_mut();
        script.sealed = true;
        script.console.take().filter(|text| !text.is_empty())
    };
    let output = completion(ctx, env, value)?;
    Ok(output.map(|mut output| {
        let block = console.map(|text| {
            Json::Object(vec![
                ("type".to_owned(), Json::String("text".to_owned())),
                ("text".to_owned(), Json::String(text)),
            ])
        });
        output.content.splice(0..0, block);
        output
    }))
}

/// The completion value alone.
fn completion<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    value: Value<'js>,
) -> rquickjs::Result<Option<Output>> {
    // The borrow ends before serialization: a toJSON callback may reenter tools.result.
    let found = env
        .script
        .borrow()
        .made
        .results
        .iter()
        .find(|(o, _)| *o.as_value() == value)
        .map(|(_, output)| output.clone());
    if let Some(output) = found {
        return Ok(Some(output));
    }
    let value = match ctx.json_stringify(value)? {
        None => Json::Null,
        Some(text) => match tree(text) {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(None),
            Err(bytes) => {
                // The check behind this call takes it as the run's end.
                env.refuse(oversize(bytes));
                return Ok(None);
            }
        },
    };
    Ok(Some(Output {
        value,
        content: Vec::new(),
    }))
}

/// `console.log` and its four aliases (run-code §3): one line of the run's console text. It sends nothing. A line over
/// what the run's output has left ends the run.
fn console_line<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    args: Vec<Value<'js>>,
) -> rquickjs::Result<()> {
    let Some((string, is_error)) = env.script.borrow().format.clone() else {
        return Ok(());
    };
    // Formatted with no borrow held: a toJSON or a getter may reenter.
    let mut parts = Vec::with_capacity(args.len());
    for value in args {
        let (text, json): (rquickjs::String, bool) = match value.as_string() {
            Some(text) => (text.clone(), false),
            None if is_error.call((value.clone(),))? => (string.call((value,))?, false),
            None => match ctx.json_stringify(value.clone())? {
                Some(text) => (text, true),
                None => (string.call((value,))?, false),
            },
        };
        parts.push((text.to_cstring()?, json));
    }
    // Read in the engine, before anything is copied out.
    let line = parts.iter().map(|(text, _)| text.len()).sum::<usize>();
    let line = line + parts.len().saturating_sub(1);
    let mut script = env.script.borrow_mut();
    if env.flags.refused.get() || script.sealed {
        return Ok(());
    }
    let newline = usize::from(script.console.is_some());
    let total = script.bytes + (newline + line) as u64;
    if total + limits::RUN_END_RESERVE > limits::MAX_WORKER_OUTPUT {
        drop(script);
        env.refuse(oversize(total as usize));
        return Ok(());
    }
    let script = &mut *script;
    let console = script.console.get_or_insert_default();
    let before = console.len();
    if newline == 1 {
        console.push('\n');
    }
    for (i, (text, json)) in parts.iter().enumerate() {
        if i > 0 {
            console.push(' ');
        }
        let bytes = without_lone_surrogates(text.as_bytes());
        let text = std::str::from_utf8(&bytes)?;
        match json.then(|| without_copies(text)).flatten() {
            Some(kept) => console.push_str(&kept),
            None => console.push_str(text),
        }
    }
    script.bytes += (console.len() - before) as u64;
    Ok(())
}

/// The engine's bytes with each lone surrogate, as a cut emoji leaves, turned into U+FFFD. Both take three bytes, so
/// the length measured in the engine stands.
fn without_lone_surrogates(bytes: &[u8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    for i in 0..bytes.len().saturating_sub(2) {
        // In UTF-8 0xED leads only U+D000 to U+D7FF, whose second byte is below 0xA0.
        if bytes[i] == 0xED && bytes[i + 1] >= 0xA0 {
            bytes[i..i + 3].copy_from_slice("\u{FFFD}".as_bytes());
        }
    }
    bytes
}

/// A logged JSON text without its text copies of `structuredContent`; None when it holds none.
fn without_copies(text: &str) -> Option<String> {
    let mut value = parse(text.as_bytes()).ok()?;
    if !drop_copies(&mut value) {
        return None;
    }
    let mut out = String::new();
    print(&value, &mut out);
    Some(out)
}

/// The copy rule of the Host result (gateway §11.9) over the protocol's `Json`: takes out of `value` every text block
/// that repeats the non-null `structuredContent` beside its `content` array. An object is handled before what it
/// holds, so each comparison sees the sibling as returned. True when a block was taken out.
fn drop_copies(value: &mut Json) -> bool {
    let mut dropped = false;
    let mut open = vec![value];
    while let Some(value) = open.pop() {
        match value {
            Json::Array(items) => open.extend(items),
            Json::Object(pairs) => {
                let (mut structured, mut content) = (None, None);
                for (key, member) in pairs.iter_mut() {
                    match key.as_str() {
                        "structuredContent" => structured = Some(member),
                        "content" => content = Some(member),
                        _ => open.push(member),
                    }
                }
                if let (Some(Json::Array(blocks)), Some(structured)) =
                    (content.as_deref_mut(), structured.as_deref())
                    && *structured != Json::Null
                {
                    let held = blocks.len();
                    blocks.retain(|block| !is_copy(block, structured));
                    dropped |= blocks.len() != held;
                }
                open.extend(structured.into_iter().chain(content));
            }
            _ => {}
        }
    }
    dropped
}

/// Whether the block is a text that holds the same JSON as `structured`: member order and number literals as written.
fn is_copy(block: &Json, structured: &Json) -> bool {
    let Json::Object(pairs) = block else {
        return false;
    };
    pairs.len() == 2
        && pairs.iter().all(|(key, member)| match (&**key, member) {
            ("type", Json::String(kind)) => kind == "text",
            ("text", Json::String(text)) => {
                parse(text.as_bytes()).is_ok_and(|held| held == *structured)
            }
            _ => false,
        })
}

/// `value` as compact JSON, escaped as `JSON.stringify` escapes: the protocol's writer spells every control character
/// `\u00XX`, which would lengthen the kept text.
fn print(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Json::Number(literal) => out.push_str(literal),
        Json::String(text) => quote(text, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                print(item, out);
            }
            out.push(']');
        }
        Json::Object(pairs) => {
            out.push('{');
            for (i, (key, member)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(key, out);
                out.push(':');
                print(member, out);
            }
            out.push('}');
        }
    }
}

fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Adds the globals `tools` and `console` and removes the non-standard globals (queueMicrotask, InternalError). Returns the
/// engine's InternalError prototype (the verdict uses it to tell the engine's memory error apart).
fn install<'js>(ctx: &Ctx<'js>, env: &Env<'js>) -> rquickjs::Result<Object<'js>> {
    let tools = Object::new(ctx.clone())?;
    let native = env.clone();
    let tool_call = move |ctx: Ctx<'js>, server_id: String, tool_id: String, args: Value<'js>| {
        call(&ctx, &native, &server_id, &tool_id, args)
    };
    tools.set("call", Function::new(ctx.clone(), tool_call)?)?;
    let native = env.clone();
    let search = move |ctx: Ctx<'js>, query: Value<'js>, cursor: Opt<Value<'js>>| {
        let args = Object::new(ctx.clone())?;
        args.set("query", query)?;
        if let Some(cursor) = cursor.0.filter(|c| !c.is_undefined()) {
            args.set("cursor", cursor)?;
        }
        call(&ctx, &native, RESERVED, "search_tools", args.into_value())
    };
    tools.set("search", Function::new(ctx.clone(), search)?)?;
    let native = env.clone();
    let describe = move |ctx: Ctx<'js>, server_id: Value<'js>, tool_id: Value<'js>| {
        let args = Object::new(ctx.clone())?;
        args.set("server_id", server_id)?;
        args.set("tool_id", tool_id)?;
        call(
            &ctx,
            &native,
            RESERVED,
            "get_tool_definition",
            args.into_value(),
        )
    };
    tools.set("describe", Function::new(ctx.clone(), describe)?)?;
    let native = env.clone();
    let timer = move |ctx: Ctx<'js>, ms: Opt<Value<'js>>| wait(&ctx, &native, ms.0);
    tools.set("wait", Function::new(ctx.clone(), timer)?)?;
    let globals = ctx.globals();
    // Taken before any script runs, so a replaced Object.freeze changes nothing.
    env.script.borrow_mut().made.freeze = Some(globals.get::<_, Object>("Object")?.get("freeze")?);
    let native = env.clone();
    let make = move |ctx: Ctx<'js>, content: Value<'js>, structured: Opt<Value<'js>>| {
        result(&ctx, &native, content, structured.0)
    };
    tools.set("result", Function::new(ctx.clone(), make)?)?;
    globals.set("tools", tools)?;
    // Bound now, so a script that replaces `isPrototypeOf` changes nothing.
    let is_error =
        ctx.eval("Function.prototype.call.bind(Object.prototype.isPrototypeOf, Error.prototype)")?;
    env.script.borrow_mut().format = Some((globals.get("String")?, is_error));
    let native = env.clone();
    let line = move |ctx: Ctx<'js>, args: Rest<Value<'js>>| console_line(&ctx, &native, args.0);
    let line = Function::new(ctx.clone(), line)?;
    let console = Object::new(ctx.clone())?;
    for name in ["log", "info", "warn", "error", "debug"] {
        console.set(name, line.clone())?;
    }
    globals.set("console", console)?;
    globals.remove("queueMicrotask")?;
    let internal = globals
        .get::<_, Object>("InternalError")?
        .get("prototype")?;
    globals.remove("InternalError")?;
    Ok(internal)
}

/// The Promise of one call: a refusal rejects it, as does an exception thrown while the arguments are read.
fn call<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    server_id: &str,
    tool_id: &str,
    args: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let (promise, resolve, reject) = ctx.promise()?;
    for field in RESULT_FIELDS {
        let unawaited = |ctx: Ctx<'js>| -> rquickjs::Result<()> {
            let message = "tools.call returns a Promise; use await";
            Err(Exception::throw_type(&ctx, message))
        };
        promise.prop(field, Accessor::new_get(unawaited).enumerable())?;
    }
    match queue(
        ctx,
        env,
        server_id,
        tool_id,
        args,
        (resolve, reject.clone()),
    ) {
        Ok(()) => {}
        Err(rquickjs::Error::Exception) => {
            let thrown = ctx.catch();
            // An interrupt, or a refusal that ends the run, is not the script's to handle.
            if env.flags.stopping() {
                return Err(ctx.throw(thrown));
            }
            reject.call::<_, ()>((thrown,))?;
        }
        Err(e) => return Err(e),
    }
    Ok(promise.into_value())
}

/// The Worker-side checks of one call, then its place in the queue. It is sent once the job queue is empty.
fn queue<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    server_id: &str,
    tool_id: &str,
    args: Value<'js>,
    settle: Settle<'js>,
) -> rquickjs::Result<()> {
    // No ToolCall unless args is a plain object: not a Proxy, with the engine's Object.prototype or null as prototype.
    // The reference is a new empty object's prototype, so replacing the global Object does not move it; arrays and
    // functions fail on the prototype. A Proxy is refused first: its prototype lookup calls a trap, and a throwing
    // trap makes rquickjs panic.
    let base = Object::new(ctx.clone())?.get_prototype();
    let plain = !args.is_proxy()
        && args.as_object().is_some_and(|o| match o.get_prototype() {
            None => true,
            Some(p) => base.is_some_and(|b| b.as_value() == p.as_value()),
        });
    if !plain {
        return refused(ctx, "arguments must be a plain object");
    }
    let text = ctx.json_stringify(args)?;
    let arguments = match text.map_or(Ok(None), tree) {
        Ok(Some(arguments @ Json::Object(_))) => Ok(arguments),
        Ok(_) => return refused(ctx, "arguments are not a JSON object"),
        Err(bytes) => Err(bytes),
    };
    // Borrowed only now: reading the arguments may have made other calls.
    let (call_id, sent) = {
        let script = env.script.borrow();
        (script.next_call, script.bytes)
    };
    if call_id >= limits::MAX_TOOL_CALLS {
        let at = u64::from(call_id) + 1;
        let refusal = limited("tool call limit exceeded", LimitKind::ToolCalls, at);
        env.refuse(refusal.clone());
        return reply(ctx, CallOutcome::NotDispatched(refusal)).map(drop);
    }
    let over = |total| {
        let message = "tool call over the run's output limit";
        let refusal = limited(message, LimitKind::ArgumentBytes, total);
        reply(ctx, CallOutcome::NotDispatched(refusal)).map(drop)
    };
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(bytes) => return over(sent + bytes as u64),
    };
    let call = Call {
        server_id: server_id.to_owned(),
        tool_id: tool_id.to_owned(),
        arguments,
    };
    let (size, call) = match frame_len(&env.run_id, call_id, call) {
        Ok(sized) => sized,
        // An ID, depth or form the channel cannot carry: nothing is sent and no call_id is used.
        Err(_) => return refused(ctx, "tool call not encodable"),
    };
    // The same count and reserve as `WorkerRuns::send`, taken at the call: a queued call is already refused here.
    let total = sent + size;
    if total + limits::RUN_END_RESERVE > limits::MAX_WORKER_OUTPUT {
        return over(total);
    }
    let script = &mut *env.script.borrow_mut();
    script.queued.push_back((call_id, call, settle));
    script.next_call += 1;
    script.bytes = total;
    Ok(())
}

/// The bytes of this call's frame, header included, and the call again: the arguments are not copied to be measured.
/// Its `seq` is its `call_id`: a run sends only ToolCalls before its end. A frame over the size cap is still counted.
fn frame_len(run_id: &RunId, call_id: u32, call: Call) -> Result<(u64, Call), WireError> {
    let envelope = Envelope {
        run_id: run_id.clone(),
        seq: call_id,
        message: Message::ToolCall {
            call_id,
            server_id: call.server_id,
            tool_id: call.tool_id,
            arguments: call.arguments,
        },
    };
    let body = match encode(&envelope, Side::Worker) {
        Ok(frame) => frame.len(),
        Err(WireError::FrameTooLarge) => encoded_len(&envelope)?,
        Err(e) => return Err(e),
    };
    let Message::ToolCall {
        server_id,
        tool_id,
        arguments,
        ..
    } = envelope.message
    else {
        unreachable!("built above");
    };
    let call = Call {
        server_id,
        tool_id,
        arguments,
    };
    Ok((4 + body as u64, call))
}

/// A Worker-side refusal: no ToolCall is sent.
fn refused<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Result<()> {
    let refusal = fail(ErrorCode::InvalidRequest, message);
    reply(ctx, CallOutcome::NotDispatched(refusal)).map(drop)
}

/// `tools.wait(ms)`: a Promise that resolves `undefined` after ms. It sends nothing and is not a call.
fn wait<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    ms: Option<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let ms = ms
        .and_then(|ms| ms.as_number())
        .filter(|ms| ms.fract() == 0.0 && (0.0..=MAX_WAIT_MS).contains(ms));
    let Some(ms) = ms else {
        let message = "tools.wait takes an integer from 0 to 3600000";
        return Err(Exception::throw_range(ctx, message));
    };
    if env.script.borrow().waits.len() >= MAX_WAITS {
        let message = "at most 4 waits can be pending";
        return Err(Exception::throw_range(ctx, message));
    }
    let (promise, resolve, _) = ctx.promise()?;
    let at = Instant::now() + Duration::from_millis(ms as u64);
    env.script.borrow_mut().waits.push((at, resolve));
    Ok(promise.into_value())
}

/// `tools.result(content, structured)`: checks `content` against the closed block union (TypeError otherwise) and
/// returns a new frozen object, remembered by identity (m2-run-code spec R5).
fn result<'js>(
    ctx: &Ctx<'js>,
    env: &Env<'js>,
    content: Value<'js>,
    structured: Option<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let content = to_json(ctx, content)?
        .and_then(|c| content_blocks(&c).ok())
        .ok_or_else(|| {
            Exception::throw_type(
                ctx,
                "tools.result content must be an array of content blocks",
            )
        })?;
    let structured = match structured.filter(|s| !s.is_undefined()) {
        Some(s) => Some(to_json(ctx, s)?.ok_or_else(|| {
            Exception::throw_type(ctx, "tools.result structured value must be JSON")
        })?),
        None => None,
    };
    let object = Object::new(ctx.clone())?;
    object.set("content", js_value(ctx, &Json::Array(content.clone()))?)?;
    if let Some(structured) = &structured {
        object.set("structuredContent", js_value(ctx, structured)?)?;
    }
    let freeze = env.script.borrow().made.freeze.clone();
    if let Some(freeze) = freeze {
        freeze.call::<_, Value>((object.clone(),))?;
    }
    let output = Output {
        value: structured.unwrap_or(Json::Null),
        content,
    };
    env.script
        .borrow_mut()
        .made
        .results
        .push((object.clone(), output));
    Ok(object.into_value())
}

/// A JS value as strict JSON; None when it has no JSON form. A text no frame can carry is thrown, and the script may
/// catch it.
fn to_json<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<Option<Json>> {
    match ctx.json_stringify(value)?.map_or(Ok(None), tree) {
        Ok(json) => Ok(json),
        Err(bytes) => reply(ctx, CallOutcome::NotDispatched(oversize(bytes))).map(|_| None),
    }
}

/// A JSON text as strict JSON, None when it is none, or its length when it is over the frame cap. The length is read in
/// the engine: a tree takes some 50 times the text outside its heap, and a shared array makes a long text from a small
/// one.
fn tree(text: rquickjs::String<'_>) -> Result<Option<Json>, usize> {
    let Ok(text) = text.to_cstring().and_then(|text| text.validate()) else {
        return Ok(None);
    };
    match text.len() > limits::MAX_FRAME as usize {
        true => Err(text.len()),
        false => Ok(parse(text.as_bytes()).ok()),
    }
}

fn oversize(bytes: usize) -> ErrorBody {
    let bytes = observed(bytes as u128);
    limited("result not encodable", LimitKind::WorkerResultBytes, bytes)
}

fn js_value<'js>(ctx: &Ctx<'js>, json: &Json) -> rquickjs::Result<Value<'js>> {
    let bytes = json
        .to_bytes()
        .map_err(|_| Exception::throw_type(ctx, "value is not representable JSON"))?;
    ctx.json_parse(bytes)
}

/// The R5 table: a result is returned as the object it is (`_meta` and a null `structuredContent` included); every
/// other outcome is thrown.
fn reply<'js>(ctx: &Ctx<'js>, outcome: CallOutcome) -> rquickjs::Result<Value<'js>> {
    let (name, status, body) = match outcome {
        CallOutcome::Response(result) => return js_value(ctx, &result),
        CallOutcome::RpcError {
            code,
            message,
            data,
        } => {
            let detail = Object::new(ctx.clone())?;
            detail.set("rpc_code", code)?;
            detail.set("message", message.as_str())?;
            if let Some(data) = data {
                detail.set("data", js_value(ctx, &data)?)?;
            }
            let thrown = Thrown {
                name: "ToolCallError",
                status: "response_received",
                code: "RpcError",
                message: &message,
                limit: None,
            };
            return Err(thrown.throw(ctx, detail));
        }
        CallOutcome::NotDispatched(body) => ("ToolCallError", "not_dispatched", body),
        CallOutcome::ResponseError(body) => ("ToolCallError", "response_received", body),
        CallOutcome::OutcomeUnknown(body) => ("ToolCallOutcomeUnknown", "outcome_unknown", body),
    };
    let detail = Object::new(ctx.clone())?;
    detail.set("stage", body.stage.as_str())?;
    detail.set("message", body.message.as_str())?;
    let thrown = Thrown {
        name,
        status,
        code: body.code.as_str(),
        message: &body.message,
        limit: body.limit,
    };
    Err(thrown.throw(ctx, detail))
}

/// An Error with own `name`, `message`, `status`, `code`, `detail` and, with a limit, `limit` and `observed`.
struct Thrown<'a> {
    name: &'a str,
    status: &'a str,
    code: &'a str,
    message: &'a str,
    limit: Option<Limit>,
}

impl Thrown<'_> {
    fn throw<'js>(&self, ctx: &Ctx<'js>, detail: Object<'js>) -> rquickjs::Error {
        let built = Exception::from_message(ctx.clone(), self.message).and_then(|e| {
            let o = e.as_object();
            o.set("name", self.name)?;
            o.set("status", self.status)?;
            o.set("code", self.code)?;
            o.set("detail", detail)?;
            if let Some(limit) = self.limit {
                o.set("limit", limit.kind.as_str())?;
                o.set("observed", limit.observed as f64)?;
            }
            Ok(e)
        });
        match built {
            Ok(e) => e.throw(),
            Err(err) => err,
        }
    }
}

fn limited(message: &str, kind: LimitKind, observed: u64) -> ErrorBody {
    ErrorBody {
        limit: Some(Limit { kind, observed }),
        ..fail(ErrorCode::ResourceLimitExceeded, message)
    }
}

fn heap_limit(bytes: usize) -> ErrorBody {
    let bytes = observed(bytes as u128);
    limited("engine memory limit exceeded", LimitKind::JsHeap, bytes)
}

/// message는 1 KiB 안에서 문자 경계로 자른다.
fn fail(code: ErrorCode, message: &str) -> ErrorBody {
    let mut end = message.len().min(limits::MAX_ERROR_MESSAGE);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    ErrorBody {
        code,
        stage: Stage::Running,
        message: message[..end].to_owned(),
        limit: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu;
    use std::sync::mpsc;
    use std::thread;

    type Calls = Rc<RefCell<Vec<(String, String, Json)>>>;
    type Answer = Box<dyn FnMut(&Call) -> Option<CallOutcome>>;

    /// The Host's side of a script: records every call and answers it when the script next waits.
    pub(super) struct Fake {
        answer: Answer,
        pub calls: Calls,
        /// "send N" and "reply N", in order.
        pub log: Rc<RefCell<Vec<String>>>,
        replies: VecDeque<(u32, CallOutcome)>,
        pub newest_first: bool,
        /// False holds every reply back while a wait is pending.
        pub replies_first: bool,
        /// How long a reply takes.
        pub delay: Duration,
    }

    impl Fake {
        pub fn new(answer: impl FnMut(&Call) -> Option<CallOutcome> + 'static) -> Self {
            Fake {
                answer: Box::new(answer),
                calls: Calls::default(),
                log: Rc::default(),
                replies: VecDeque::new(),
                newest_first: false,
                replies_first: true,
                delay: Duration::ZERO,
            }
        }

        /// Answers every call with the arguments it was given.
        pub fn echo() -> Self {
            Fake::new(|call| Some(CallOutcome::Response(call.arguments.clone())))
        }

        pub fn tools(&self) -> Vec<String> {
            self.calls.borrow().iter().map(|c| c.1.clone()).collect()
        }
    }

    impl Link for Fake {
        fn send(&mut self, call_id: u32, call: Call) {
            self.log.borrow_mut().push(format!("send {call_id}"));
            if let Some(outcome) = (self.answer)(&call) {
                self.replies.push_back((call_id, outcome));
            }
            let entry = (call.server_id, call.tool_id, call.arguments);
            self.calls.borrow_mut().push(entry);
        }

        /// Nothing left to say and no timer: the core's deadline, a Cancel. So is a wait too long for a test.
        fn next(&mut self, until: Option<Instant>) -> Option<Incoming> {
            if (self.replies_first || until.is_none()) && !self.replies.is_empty() {
                thread::sleep(self.delay);
                let reply = match self.newest_first {
                    true => self.replies.pop_back(),
                    false => self.replies.pop_front(),
                };
                let (call_id, outcome) = reply.expect("checked");
                self.log.borrow_mut().push(format!("reply {call_id}"));
                return Some(Incoming::Reply(call_id, outcome));
            }
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            match left {
                Some(left) if left < Duration::from_secs(5) => {
                    thread::sleep(left);
                    None
                }
                _ => Some(Incoming::Cancel),
            }
        }
    }

    fn run_id() -> RunId {
        RunId::parse("0123456789abcdef0123456789abcdef").unwrap()
    }

    /// A script that already spent `used` of its own time when it starts.
    fn setup(used: Duration, over: Box<dyn Fn(usize) + Send>) -> Setup {
        let begun = AtomicBool::new(false);
        Setup {
            run_id: run_id(),
            cancel: Arc::default(),
            cpu: Box::new(move || match begun.swap(true, Ordering::Relaxed) {
                false => cpu::mine(),
                true => cpu::mine() + used,
            }),
            over,
        }
    }

    /// For scripts that must stay under the heap ceiling.
    fn under_the_ceiling() -> Box<dyn Fn(usize) + Send> {
        Box::new(|asked| {
            eprintln!("unexpectedly over the heap ceiling: {asked}");
            std::process::abort();
        })
    }

    pub(super) fn go(code: &str, fake: &mut Fake) -> Ran {
        super::run(code, fake, setup(NONE, under_the_ceiling()))
    }

    pub(super) const NONE: Duration = Duration::ZERO;

    /// Own time already spent, so that `left` of it remains.
    pub(super) fn all_but(left: Duration) -> Duration {
        TIME - left
    }

    /// The value of a run that made no content blocks.
    pub(super) fn value(ran: Ran) -> Result<Json, ErrorBody> {
        ran.end.expect("cancelled").map(|output| {
            assert!(output.content.is_empty(), "{output:?}");
            output.value
        })
    }

    pub(super) fn eval_after(code: &str, used: Duration) -> Result<Json, ErrorBody> {
        let mut none = Fake::new(|call| panic!("unexpected tool call {call:?}"));
        value(super::run(
            code,
            &mut none,
            setup(used, under_the_ceiling()),
        ))
    }

    pub(super) fn eval(code: &str) -> Result<Json, ErrorBody> {
        eval_after(code, NONE)
    }

    /// Every call gets `outcome`.
    fn answering(outcome: CallOutcome) -> Fake {
        Fake::new(move |_| Some(outcome.clone()))
    }

    pub(super) fn code_of<T: std::fmt::Debug>(result: Result<T, ErrorBody>) -> ErrorCode {
        result.unwrap_err().code
    }

    fn text(s: &str) -> Json {
        Json::String(s.to_owned())
    }

    fn json(s: &str) -> Json {
        parse(s.as_bytes()).unwrap()
    }

    fn empty_result() -> CallOutcome {
        CallOutcome::Response(json(r#"{"content":[]}"#))
    }

    fn denied() -> CallOutcome {
        CallOutcome::NotDispatched(body(
            ErrorCode::AuthorizationDenied,
            "tool not authorized",
            None,
        ))
    }

    fn failure(ran: Ran) -> (ErrorCode, String) {
        let error = value(ran).unwrap_err();
        (error.code, error.message)
    }

    fn limit_of(ran: Ran) -> Limit {
        let error = value(ran).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceLimitExceeded, "{error:?}");
        error.limit.expect("limit")
    }

    #[test]
    fn completion_value_is_serialized_and_undefined_is_null() {
        assert_eq!(
            eval("({a: [1, 'b', null]})"),
            Ok(json(r#"{"a":[1,"b",null]}"#))
        );
        assert_eq!(eval("undefined"), Ok(Json::Null));
    }

    #[test]
    fn unserializable_results_and_uncaught_exceptions_are_runtime_errors() {
        for code in ["10n", "throw new TypeError('x')", "throw 1", "(", "x = 1"] {
            assert_eq!(code_of(eval(code)), ErrorCode::RuntimeError, "{code}");
        }
    }

    /// S1: global async eval. A completion value that is a Promise is waited for like the script itself.
    #[test]
    fn top_level_await_works_and_there_is_no_top_level_return() {
        for code in [
            "const a = await 1; a + 1",
            "Promise.resolve(2)",
            "(async () => 2)()",
            "await (async () => Promise.resolve(2))()",
        ] {
            assert_eq!(eval(code), Ok(json("2")), "{code}");
        }
        assert_eq!(code_of(eval("return 1")), ErrorCode::RuntimeError);
        let mut fake = Fake::echo();
        let ran = go("tools.call('mock', 'echo', {a: 1})", &mut fake);
        assert_eq!(value(ran), Ok(json(r#"{"a":1}"#)));
    }

    #[test]
    fn call_search_and_describe_return_promises_and_result_stays_synchronous() {
        let code = "[tools.call('s', 't', {}), tools.search('q'), tools.describe('s', 't'), tools.result([])].map(p => p instanceof Promise)";
        let ran = go(code, &mut answering(empty_result()));
        assert_eq!(value(ran), Ok(json("[true,true,true,false]")));
    }

    /// m2-run-code spec R5: the result object holds exactly the fields present, `_meta` included.
    #[test]
    fn tool_call_sends_a_plain_object_and_returns_the_result_fields() {
        let text = r#"{"content":[{"type":"text","text":"t"}],"structuredContent":{"a":1},"_meta":{"m":1}}"#;
        let mut fake = answering(CallOutcome::Response(json(text)));
        let ran = go("await tools.call('mock', 'echo', {a: 1})", &mut fake);
        assert_eq!(value(ran), Ok(json(text)));
        assert_eq!(
            *fake.calls.borrow(),
            [("mock".to_owned(), "echo".to_owned(), json(r#"{"a":1}"#))]
        );
    }

    #[test]
    fn non_object_arguments_reject_with_invalid_request_without_a_tool_call() {
        let probe = "await Promise.all([1, [], 'x', null, () => 1, new Map(), new Date(0), Object.create({}), new (class C {})(), new Number(1), new Proxy({}, {getPrototypeOf() { throw 1; }}), new Proxy({a: 1}, {})].map(a => tools.call('mock', 'echo', a).then(() => 'sent', e => e.name + ':' + e.code)))";
        let expected = Json::Array(vec![text("ToolCallError:InvalidRequest"); 12]);
        assert_eq!(eval(probe), Ok(expected));
    }

    /// 리뷰 공백: revoked Proxy는 prototype 조회가 던지고 rquickjs가 panic하므로 ToolCall 전에 거부한다
    /// (`is_proxy` 검사가 보호한다).
    #[test]
    fn a_revoked_proxy_argument_is_refused_without_a_tool_call() {
        let probe = "const r = Proxy.revocable({}, {}); r.revoke(); try { await tools.call('mock', 'echo', r.proxy); 'sent' } catch (e) { e.name + ':' + e.code }";
        assert_eq!(eval(probe), Ok(text("ToolCallError:InvalidRequest")));
    }

    /// 리뷰 공백: 일반 객체 안의 Proxy나 던지는 getter는 직렬화에서 던진다. panic 없이 그 예외가 그대로 JS로 올라가
    /// 잡히거나(`catch`), 잡히지 않으면 RuntimeError가 되고, ToolCall은 가지 않는다(`json_stringify`의 `?`가 보호한다).
    #[test]
    fn serialization_exceptions_inside_plain_arguments_propagate_without_a_tool_call() {
        for args in [
            "{a: new Proxy({}, {ownKeys() { throw new RangeError('boom'); }})}",
            "{get a() { throw new RangeError('boom'); }}",
        ] {
            let caught = format!(
                "try {{ await tools.call('mock', 'echo', {args}); 'sent' }} catch (e) {{ e.name + ':' + e.message }}"
            );
            assert_eq!(eval(&caught), Ok(text("RangeError:boom")), "{args}");
            let ran = go(
                &format!("tools.call('mock', 'echo', {args}); 1"),
                &mut Fake::echo(),
            );
            assert_eq!(
                failure(ran),
                (ErrorCode::RuntimeError, "RangeError: boom".to_owned()),
                "{args}"
            );
        }
    }

    /// prototype이 null인 객체도 일반 객체이고, 스크립트가 전역 Object를 바꿔도 판정은 그대로다.
    #[test]
    fn null_prototype_objects_pass_and_a_replaced_global_object_changes_nothing() {
        let mut fake = answering(empty_result());
        let probe = "const o = Object.create(null); o.a = 1; await tools.call('mock', 'echo', o); globalThis.Object = function () {}; await tools.call('mock', 'echo', {b: 2}); 0";
        assert_eq!(value(go(probe, &mut fake)), Ok(json("0")));
        let sent: Vec<Json> = fake.calls.borrow().iter().map(|c| c.2.clone()).collect();
        assert_eq!(sent, [json(r#"{"a":1}"#), json(r#"{"b":2}"#)]);
    }

    #[test]
    fn refused_and_failed_calls_reject_with_tool_call_errors() {
        let denied = body(ErrorCode::AuthorizationDenied, "tool not authorized", None);
        let probe =
            "try { await tools.call('mock', 'x', {}); 'sent' } catch (e) { e.name + ':' + e.code }";
        for (outcome, want) in [
            (
                CallOutcome::NotDispatched(denied.clone()),
                "ToolCallError:AuthorizationDenied",
            ),
            (
                CallOutcome::OutcomeUnknown(denied),
                "ToolCallOutcomeUnknown:AuthorizationDenied",
            ),
            (
                CallOutcome::RpcError {
                    code: -32000,
                    message: "m".to_owned(),
                    data: None,
                },
                "ToolCallError:RpcError",
            ),
        ] {
            let ran = go(probe, &mut answering(outcome));
            assert_eq!(value(ran), Ok(text(want)));
        }
    }

    fn body(code: ErrorCode, message: &str, limit: Option<Limit>) -> ErrorBody {
        ErrorBody {
            code,
            stage: Stage::Running,
            message: message.to_owned(),
            limit,
        }
    }

    /// m2-run-code spec R5 error table: name, status, code and detail per outcome, plus limit and observed with a limit.
    #[test]
    fn thrown_errors_follow_the_r5_table() {
        let probe = "try { await tools.call('s', 't', {}); 'sent' } catch (e) { const own = ['name', 'message', 'status', 'code', 'detail'].every((k) => Object.prototype.hasOwnProperty.call(e, k)); [e instanceof Error && own, e.name, e.status, e.code, e.detail, e.limit, e.observed] }";
        let sends = Limit {
            kind: LimitKind::DownstreamSends,
            observed: 33,
        };
        for (outcome, want) in [
            (
                CallOutcome::NotDispatched(body(ErrorCode::AuthorizationDenied, "denied", None)),
                r#"[true,"ToolCallError","not_dispatched","AuthorizationDenied",{"stage":"Running","message":"denied"},null,null]"#,
            ),
            (
                CallOutcome::NotDispatched(body(
                    ErrorCode::ResourceLimitExceeded,
                    "sends",
                    Some(sends),
                )),
                r#"[true,"ToolCallError","not_dispatched","ResourceLimitExceeded",{"stage":"Running","message":"sends"},"downstream_sends",33]"#,
            ),
            (
                CallOutcome::RpcError {
                    code: -32000,
                    message: "downstream error".to_owned(),
                    data: None,
                },
                r#"[true,"ToolCallError","response_received","RpcError",{"rpc_code":-32000,"message":"downstream error"},null,null]"#,
            ),
            (
                CallOutcome::RpcError {
                    code: -32002,
                    message: "m".to_owned(),
                    data: Some(json(r#"{"x":null}"#)),
                },
                r#"[true,"ToolCallError","response_received","RpcError",{"rpc_code":-32002,"message":"m","data":{"x":null}},null,null]"#,
            ),
            (
                CallOutcome::ResponseError(body(ErrorCode::UnsupportedFeature, "task", None)),
                r#"[true,"ToolCallError","response_received","UnsupportedFeature",{"stage":"Running","message":"task"},null,null]"#,
            ),
            (
                CallOutcome::OutcomeUnknown(body(ErrorCode::Timeout, "late", None)),
                r#"[true,"ToolCallOutcomeUnknown","outcome_unknown","Timeout",{"stage":"Running","message":"late"},null,null]"#,
            ),
        ] {
            let ran = go(probe, &mut answering(outcome));
            assert_eq!(value(ran), Ok(json(want)), "{want}");
        }
    }

    /// A null structuredContent stays null and an absent one stays absent; an isError result is returned, not thrown.
    #[test]
    fn results_keep_null_and_absent_fields_apart() {
        let probe = "const r = await tools.call('s', 't', {}); [r, 'structuredContent' in r]";
        for (result, present) in [
            (
                r#"{"content":[],"structuredContent":null,"isError":true}"#,
                "true",
            ),
            (r#"{"content":[]}"#, "false"),
        ] {
            let ran = go(probe, &mut answering(CallOutcome::Response(json(result))));
            assert_eq!(value(ran), Ok(json(&format!("[{result},{present}]"))));
        }
    }

    /// m2-run-code spec R5: search and describe are the same native call with the reserved pairs; cursor is added
    /// only when it is not undefined, and the explicit call is identical.
    #[test]
    fn search_and_describe_are_aliases_of_the_reserved_calls() {
        let mut fake = answering(empty_result());
        let probe = "tools.search('echo'); tools.search('echo', undefined); tools.search('echo', '20'); tools.describe('synth', 'echo'); tools.call('__codemode__', 'search_tools', {query: 'echo'}); 0";
        assert_eq!(value(go(probe, &mut fake)), Ok(json("0")));
        let search = |args: &str| {
            (
                "__codemode__".to_owned(),
                "search_tools".to_owned(),
                json(args),
            )
        };
        assert_eq!(
            *fake.calls.borrow(),
            [
                search(r#"{"query":"echo"}"#),
                search(r#"{"query":"echo"}"#),
                search(r#"{"query":"echo","cursor":"20"}"#),
                (
                    "__codemode__".to_owned(),
                    "get_tool_definition".to_owned(),
                    json(r#"{"server_id":"synth","tool_id":"echo"}"#)
                ),
                search(r#"{"query":"echo"}"#),
            ]
        );
    }

    /// S1: what a job calls goes out after what the script called before the queue was empty; a script that fails
    /// before it first waits has sent nothing.
    #[test]
    fn calls_are_sent_in_call_order_once_the_job_queue_is_empty() {
        let mut fake = answering(empty_result());
        let code = "tools.call('s', 'a', {}); Promise.resolve().then(() => tools.call('s', 'c', {})); tools.call('s', 'b', {}); 0";
        assert_eq!(value(go(code, &mut fake)), Ok(json("0")));
        assert_eq!(fake.tools(), ["a", "b", "c"]);
        for code in [
            "tools.call('s', 't', {}); throw new Error('x')",
            "tools.call('s', 't', {}); null.x; await 0",
        ] {
            let mut fake = Fake::echo();
            assert_eq!(failure(go(code, &mut fake)).0, ErrorCode::RuntimeError);
            assert!(fake.calls.borrow().is_empty(), "{code}");
        }
    }

    #[test]
    fn replies_settle_their_own_calls_in_any_order() {
        let mut fake = Fake::echo();
        fake.newest_first = true;
        let code =
            "(await Promise.all([1, 2, 3].map(n => tools.call('s', 't', {n})))).map(r => r.n)";
        assert_eq!(value(go(code, &mut fake)), Ok(json("[1,2,3]")));
        assert_eq!(fake.log.borrow()[3..], ["reply 2", "reply 1", "reply 0"]);
    }

    /// S2: eight calls are open at once; the ninth goes when one of them has its result.
    #[test]
    fn a_ninth_call_waits_until_one_of_the_eight_has_its_result() {
        let mut fake = Fake::echo();
        let code = "(await Promise.all(Array.from({length: 10}, (_, n) => tools.call('s', 't', {n})))).length";
        assert_eq!(value(go(code, &mut fake)), Ok(json("10")));
        let mut want: Vec<String> = (0..8).map(|n| format!("send {n}")).collect();
        want.extend(["reply 0", "send 8", "reply 1", "send 9"].map(String::from));
        assert_eq!(fake.log.borrow()[..12], want);
    }

    /// S2: the 129th call is refused at the call and ends the run; what was only queued is never sent.
    #[test]
    fn the_129th_call_ends_the_run_and_sends_nothing_queued() {
        let many = "for (let i = 0; i < 1000; i++) tools.call('s', 't', {});";
        for code in [
            many.to_owned(),
            format!("try {{ {many} }} catch (e) {{}} 'on'"),
            format!("try {{ {many} }} catch (e) {{}} await tools.wait(1); 'on'"),
        ] {
            let mut fake = Fake::echo();
            let limit = limit_of(go(&code, &mut fake));
            assert_eq!((limit.kind, limit.observed), (LimitKind::ToolCalls, 129));
            assert!(fake.calls.borrow().is_empty(), "{code}");
        }
        let mut fake = Fake::echo();
        let code = "for (let i = 0; i < 129; i++) await tools.call('s', 't', {});";
        assert_eq!(limit_of(go(code, &mut fake)).kind, LimitKind::ToolCalls);
        assert_eq!(fake.calls.borrow().len(), 128);
    }

    /// m2-run-code spec R5: a ToolCall over 1 MiB is refused in the Worker with `argument_bytes`; nothing is sent or
    /// charged, and the script sees the limit detail.
    #[test]
    fn oversize_tool_call_is_refused_with_argument_bytes() {
        let code = "try { await tools.call('mock', 'echo', {a: 'x'.repeat(1 << 20)}); 'sent' } catch (e) { [e.name, e.status, e.code, e.limit, e.observed > 1048576] }";
        let want =
            r#"["ToolCallError","not_dispatched","ResourceLimitExceeded","argument_bytes",true]"#;
        assert_eq!(eval(code), Ok(json(want)));
    }

    /// S8: the frame cap is exact. A text of 1 MiB is parsed, and one byte more is refused by its length.
    #[test]
    fn a_text_of_the_frame_cap_is_taken_and_one_byte_more_is_refused() {
        // The JSON text of a string is two quotes longer than the string.
        let code = "[2, 1].map((short) => { try { tools.result([], 'x'.repeat((1 << 20) - short)); return 'taken' } catch (e) { return e.observed } })";
        assert_eq!(eval(code), Ok(json(r#"["taken",1048577]"#)));
    }

    /// S2: the frames of queued and sent calls together stay under the run's output cap; the call that would pass it
    /// is refused at the call, so the channel's own cap is never reached.
    #[test]
    fn queued_calls_count_against_the_run_output_limit() {
        let mut fake = answering(empty_result());
        let code = "const a = 'x'.repeat(100 * 1024); const r = await Promise.allSettled(Array.from({length: 12}, () => tools.call('s', 't', {a}))); [r.filter(x => x.status === 'fulfilled').length, r[10].reason.limit, r[10].reason.status, r[10].reason.observed > 1048576 - 8192]";
        let want = r#"[10,"argument_bytes","not_dispatched",true]"#;
        assert_eq!(value(go(code, &mut fake)), Ok(json(want)));
        // Ten frames: the ninth and tenth waited in the queue while the eleventh was refused.
        assert_eq!(fake.calls.borrow().len(), 10);
    }

    /// The value and content blocks of a completed run.
    fn logged(code: &str, fake: &mut Fake) -> (Json, Vec<Json>) {
        let output = go(code, fake).end.expect("cancelled").expect(code);
        (output.value, output.content)
    }

    fn block(s: &str) -> Json {
        Json::Object(vec![
            ("type".to_owned(), text("text")),
            ("text".to_owned(), text(s)),
        ])
    }

    /// script-console S1: the console text is one block before the content of the completion value.
    #[test]
    fn console_text_comes_first() {
        let run = |code: &str| logged(code, &mut Fake::echo());
        assert_eq!(
            run("console.log('a', {b: 1}); 2"),
            (json("2"), vec![block(r#"a {"b":1}"#)])
        );
        assert_eq!(run("console.log(1)"), (Json::Null, vec![block("1")]));
        assert_eq!(
            run(
                "console.log('one'); console.warn('two'); tools.result([{type: 'text', text: 't'}], {k: 1})"
            ),
            (json(r#"{"k":1}"#), vec![block("one\ntwo"), block("t")])
        );
        assert_eq!(run("2"), (json("2"), Vec::new()));
        // A line written while the completion value is serialized is dropped.
        let late = "({toJSON() { console.log('late'); return 1; }})";
        assert_eq!(
            run(&format!("console.log('kept'); {late}")),
            (json("1"), vec![block("kept")])
        );
        assert_eq!(run(late), (json("1"), Vec::new()));
    }

    #[test]
    fn console_formats_each_argument() {
        let run = |code: &str| logged(code, &mut Fake::echo());
        let code = "console.log('s', 1, {a: [1]}, undefined, null, Symbol('x'), new TypeError('m')); console.info(function f() { return 1; }); console.warn('w'); console.error(new RangeError('r')); console.debug(); ['info', 'warn', 'error', 'debug'].every(name => console[name] === console.log)";
        let lines = "s 1 {\"a\":[1]} undefined null Symbol(x) TypeError: m\nfunction f() { return 1; }\nw\nRangeError: r\n";
        assert_eq!(run(code), (json("true"), vec![block(lines)]));
        // Replaced globals change nothing.
        let code = "globalThis.String = null; Object.prototype.isPrototypeOf = () => false; console.log(new Error('m'), undefined); 1";
        assert_eq!(run(code), (json("1"), vec![block("Error: m undefined")]));
        // Half a surrogate pair is one U+FFFD; a whole pair and U+D7FF, which shares its lead byte, stay.
        let code = "console.log('a\\ud800b'); console.log('\\udfff', '\\ud83d\\ude00\\ud7ff'); 1";
        let lines = "a\u{FFFD}b\n\u{FFFD} \u{1F600}\u{D7FF}";
        assert_eq!(run(code), (json("1"), vec![block(lines)]));
        // A toJSON may log while its argument is formatted: its line comes first.
        let code = "console.log({toJSON() { console.log('in'); return 1; }}); 1";
        assert_eq!(run(code), (json("1"), vec![block("in\n1")]));
    }

    /// script-console S1: a logged reply loses its exact text copies of `structuredContent`; what the script reads stays.
    #[test]
    fn console_drops_text_copies() {
        let reply = |block: &str, structured: &str| {
            format!(
                r#"{{"content":[{{"type":"text","text":{block}}}],"structuredContent":{structured}}}"#
            )
        };
        let run = |answer: &str, code: &str| {
            logged(code, &mut answering(CallOutcome::Response(json(answer))))
        };
        let code = "const r = await tools.call('s', 't', {}); console.log(r); console.log([r]); r.content.length";
        let copy = reply(r#""{\"a\":1}""#, r#"{"a":1}"#);
        let bare = r#"{"content":[],"structuredContent":{"a":1}}"#;
        assert_eq!(
            run(&copy, code),
            (json("1"), vec![block(&format!("{bare}\n[{bare}]"))])
        );
        for kept in [
            reply(r#""{\"b\":2,\"a\":1}""#, r#"{"a":1,"b":2}"#),
            reply(r#""{\"a\":1.0}""#, r#"{"a":1}"#),
        ] {
            assert_eq!(
                run(&kept, code),
                (json("1"), vec![block(&format!("{kept}\n[{kept}]"))])
            );
        }
        // The rest of a reply that lost a copy is printed as `JSON.stringify` prints it.
        let odd = r#"{"content":[{"type":"text","text":"{\"a\":\"x\\ny\"}"},{"type":"text","text":"\"\\\u0001\b\t\n\f\r é"}],"structuredContent":{"a":"x\ny"}}"#;
        let code = "const r = await tools.call('s', 't', {}); console.log(r); JSON.stringify({content: [r.content[1]], structuredContent: r.structuredContent})";
        let (value, content) = run(odd, code);
        let Json::String(ref printed) = value else {
            panic!("{value:?}")
        };
        assert_eq!(content, [block(printed)]);
    }

    /// script-console S1: the text and the ToolCall frames share the run's output, and nothing is cut.
    #[test]
    fn console_over_the_output_ends_the_run() {
        let over = |code: &str| {
            let limit = limit_of(go(code, &mut answering(empty_result())));
            assert_eq!(limit.kind, LimitKind::WorkerResultBytes, "{code}");
            limit.observed
        };
        let caught = "try { console.log('x'.repeat(1 << 20)) } catch (e) { 'caught' }";
        assert_eq!(over(caught), 1 << 20);
        // The first refusal stands.
        let twice = format!("{caught}; console.log('y'.repeat(2 << 20))");
        assert_eq!(over(&twice), 1 << 20);
        let call = Call {
            server_id: "s".to_owned(),
            tool_id: "t".to_owned(),
            arguments: json("{}"),
        };
        let frame = frame_len(&run_id(), 0, call).expect("frame").0;
        let mixed = "await tools.call('s', 't', {}); console.log('a'.repeat(1000)); console.log('b', 'c'.repeat(1 << 20))";
        assert_eq!(over(mixed), frame + 1000 + 1 + (1 << 20) + 2);
        // The room is exact, and the newline between two lines is text too.
        let room = limits::MAX_WORKER_OUTPUT - limits::RUN_END_RESERVE;
        let filled = format!("console.log('x'.repeat({})); console.log()", room - 1);
        let (_, content) = logged(&filled, &mut Fake::echo());
        assert_eq!(
            content,
            [block(&format!("{}\n", "x".repeat(room as usize - 1)))]
        );
        assert_eq!(over(&format!("{filled}; console.log()")), room + 1);

        // A lone surrogate is kept as long as it was measured.
        let cut = format!("console.log('x'.repeat({}) + '\\ud800')", room - 3);
        let (_, content) = logged(&cut, &mut Fake::echo());
        let kept = format!("{}\u{FFFD}", "x".repeat(room as usize - 3));
        assert_eq!(content, [block(&kept)]);
        assert_eq!(over(&format!("{cut}; console.log()")), room + 1);

        let mut fake = Fake::echo();
        let many = "for (let i = 0; i < 200; i++) console.log(i); 1";
        assert_eq!(logged(many, &mut fake).0, json("1"));
        let full = format!(
            "console.log('x'.repeat({room})); try {{ await tools.call('s', 't', {{}}); 'sent' }} catch (e) {{ e.limit }}"
        );
        assert_eq!(logged(&full, &mut fake).0, text("argument_bytes"));
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn console_throws_what_formatting_throws() {
        let code = "const o = {}; o.self = o; const r = Proxy.revocable({}, {}); r.revoke(); const e = new Error(); e.toString = () => { throw new RangeError('boom'); }; const names = [o, 1n, r.proxy, e].map(v => { try { console.log('lost', v); return 'taken'; } catch (thrown) { return thrown.name; } }); console.log('b'); names";
        assert_eq!(
            logged(code, &mut Fake::echo()),
            (
                json(r#"["TypeError","TypeError","TypeError","RangeError"]"#),
                vec![block("b")]
            )
        );
        let ran = go("console.log(tools.call('s', 't', {}))", &mut Fake::echo());
        assert_eq!(
            failure(ran),
            (
                ErrorCode::RuntimeError,
                "TypeError: tools.call returns a Promise; use await".to_owned()
            )
        );
    }

    /// script-console S1: an output is disclosed only for a completed run.
    #[test]
    fn a_failed_run_shows_no_console_text() {
        let ran = go("console.log('a'); throw new Error('x')", &mut Fake::echo());
        assert_eq!(
            failure(ran),
            (ErrorCode::RuntimeError, "Error: x".to_owned())
        );
    }

    /// S1: old code that reads a result without `await` fails loudly.
    #[test]
    fn reading_a_result_without_await_is_a_type_error() {
        let want = text("TypeError:tools.call returns a Promise; use await");
        for read in [
            "tools.call('s', 't', {}).content",
            "tools.call('s', 't', {}).structuredContent",
            "tools.call('s', 't', {}).isError",
            "tools.search('q').content",
            "tools.describe('s', 't').structuredContent",
            "JSON.stringify(tools.call('s', 't', {}))",
        ] {
            let code = format!("try {{ {read}; 'read' }} catch (e) {{ e.name + ':' + e.message }}");
            let ran = go(&code, &mut answering(empty_result()));
            assert_eq!(value(ran), Ok(want.clone()), "{read}");
        }
        let ran = go("({p: tools.search('q')})", &mut answering(empty_result()));
        assert_eq!(
            failure(ran),
            (
                ErrorCode::RuntimeError,
                "TypeError: tools.call returns a Promise; use await".to_owned()
            )
        );
    }

    #[test]
    fn wait_resolves_undefined_after_its_time_and_sends_nothing() {
        let mut fake = Fake::echo();
        let begun = Instant::now();
        let code = "const order = []; const v = await tools.wait(0); await Promise.all([tools.wait(60).then(() => order.push('b')), tools.wait(10).then(() => order.push('a'))]); [v === undefined, order]";
        assert_eq!(value(go(code, &mut fake)), Ok(json(r#"[true,["a","b"]]"#)));
        assert!(begun.elapsed() >= Duration::from_millis(60));
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn wait_takes_an_integer_in_range_and_at_most_four_pending() {
        for bad in ["-1", "1.5", "3600001", "'1'", "", "NaN", "1n", "null"] {
            let code = format!("try {{ tools.wait({bad}); 'waits' }} catch (e) {{ e.name }}");
            assert_eq!(eval(&code), Ok(text("RangeError")), "{bad}");
        }
        let code = "const w = [1, 1, 1, 1].map(ms => tools.wait(ms)); let fifth = 'taken'; try { tools.wait(1) } catch (e) { fifth = e.name } await Promise.all(w); await tools.wait(0); fifth";
        assert_eq!(eval(code), Ok(text("RangeError")));
        // The longest wait is taken: only the Cancel ends it.
        let ran = go("await tools.wait(3600000)", &mut Fake::echo());
        assert!(ran.end.is_none() && ran.reusable, "{ran:?}");
    }

    /// S1 "End of a run" 1: calls and waits go on after the top-level Promise has resolved.
    #[test]
    fn a_run_ends_only_after_every_call_and_wait() {
        let mut fake = answering(empty_result());
        let code =
            "tools.call('s', 'a', {}); tools.wait(20).then(() => tools.call('s', 'b', {})); 7";
        assert_eq!(value(go(code, &mut fake)), Ok(json("7")));
        assert_eq!(fake.tools(), ["a", "b"]);
        assert_eq!(fake.log.borrow().len(), 4);
    }

    /// S1 "End of a run" 2: a failed write is never silent.
    #[test]
    fn a_rejection_nothing_handled_fails_the_run_with_the_first_reason() {
        let failed = |message: &str| (ErrorCode::RuntimeError, message.to_owned());
        for code in [
            "tools.call('s', 't', {}); 1",
            "await tools.wait(1); tools.call('s', 't', {}); 1",
        ] {
            let ran = go(code, &mut answering(denied()));
            assert_eq!(failure(ran), failed("ToolCallError: tool not authorized"));
        }
        let code = "Promise.reject(new Error('one')); Promise.reject(new Error('two')); 1";
        let ran = go(code, &mut Fake::echo());
        assert_eq!(failure(ran), failed("Error: one"));
        // A handler added later, even after a wait, takes it back.
        for code in [
            "const p = Promise.reject(new Error('x')); await 0; p.catch(() => {}); 1",
            "const p = tools.call('s', 't', {}); await tools.wait(10); try { await p } catch (e) {} 1",
        ] {
            let ran = go(code, &mut answering(denied()));
            assert_eq!(value(ran), Ok(json("1")), "{code}");
        }
    }

    /// S1 "Script error".
    #[test]
    fn a_script_error_drops_the_unsent_waits_for_the_sent_and_runs_nothing_more() {
        let mut fake = answering(empty_result());
        fake.replies_first = false;
        let code = "const a = tools.call('s', 'sent', {}); await tools.wait(0); a.then(() => tools.call('s', 'after', {})); tools.call('s', 'queued', {}); tools.wait(3600000); throw new Error('boom')";
        assert_eq!(
            failure(go(code, &mut fake)),
            (ErrorCode::RuntimeError, "Error: boom".to_owned())
        );
        assert_eq!(fake.tools(), ["sent"]);
        assert_eq!(*fake.log.borrow(), ["send 0", "reply 0"]);
    }

    #[test]
    fn a_promise_nothing_can_settle_fails_the_run() {
        let message = "the script waits for a Promise that nothing can settle";
        for code in ["await new Promise(() => {})", "new Promise(() => {})"] {
            let ran = go(code, &mut Fake::echo());
            assert_eq!(failure(ran), (ErrorCode::RuntimeError, message.to_owned()));
        }
    }

    /// S1 "End of a run" 3.
    #[test]
    fn a_call_or_wait_made_during_serialization_is_not_sent() {
        let mut fake = Fake::echo();
        let code = "({toJSON() { tools.call('s', 'late', {}); tools.wait(3600000); return 1; }})";
        assert_eq!(value(go(code, &mut fake)), Ok(json("1")));
        assert!(fake.calls.borrow().is_empty());
    }

    #[test]
    fn cancel_ends_a_computing_and_a_waiting_script() {
        let mut silent = Fake::new(|_| None);
        let ran = go("await tools.call('s', 't', {})", &mut silent);
        assert!(ran.end.is_none() && ran.reusable, "{ran:?}");
        let setup = setup(NONE, under_the_ceiling());
        let cancel = setup.cancel.clone();
        let stop = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel.store(true, Ordering::Relaxed);
        });
        let code = "for (;;) { try { for (;;) {} } catch (e) {} }";
        let ran = super::run(code, &mut Fake::echo(), setup);
        assert!(ran.end.is_none() && ran.reusable, "{ran:?}");
        stop.join().unwrap();
    }

    /// S8: the own time is the thread's CPU time, so a slow tool costs the script none of it.
    #[test]
    fn waiting_does_not_count_as_own_time() {
        let mut fake = answering(empty_result());
        fake.delay = Duration::from_millis(600);
        let code = "await tools.call('s', 't', {}); await tools.wait(600); let n = 0; for (let i = 0; i < 20000; i++) n += i; n";
        let left = all_but(Duration::from_millis(400));
        let ran = super::run(code, &mut fake, setup(left, under_the_ceiling()));
        assert_eq!(value(ran), Ok(json("199990000")));
    }

    /// S1: an engine limit ends the run at once, in a job and with calls still open; a script cannot catch it.
    #[test]
    fn own_time_over_the_limit_ends_the_run_wherever_the_script_is() {
        for code in [
            "for (;;) {}",
            "await null; for (;;) {}",
            "(async () => { for (;;) {} })().catch(() => {}); 'on'",
            "Promise.resolve().then(() => { for (;;) {} }).catch(() => {}); await tools.wait(1); 'on'",
            "for (;;) { try { for (;;) {} } catch (e) {} }",
            "tools.call('s', 't', {}); await tools.wait(0); for (;;) {}",
        ] {
            let mut fake = answering(empty_result());
            fake.replies_first = false;
            let left = all_but(Duration::from_millis(200));
            let ran = super::run(code, &mut fake, setup(left, under_the_ceiling()));
            assert!(ran.reusable);
            let limit = limit_of(ran);
            assert_eq!(limit.kind, LimitKind::JsTime, "{code}");
            assert!(
                (limits::JS_TIME_MS..limits::JS_TIME_MS + 2_000).contains(&limit.observed),
                "{limit:?}"
            );
            assert!(!fake.log.borrow().contains(&"reply 0".to_owned()), "{code}");
        }
    }

    /// S8: many small objects stop at the mark, the script cannot catch it, and the Worker takes no new script.
    #[test]
    fn many_small_objects_stop_at_the_mark_and_cannot_be_caught() {
        let grow = "const a = []; for (;;) a.push(new Array(64).fill(a.length));";
        for code in [
            grow.to_owned(),
            format!("try {{ {grow} }} catch (e) {{}} 'caught'"),
            format!("(async () => {{ {grow} }})().catch(() => {{}}); 'on'"),
        ] {
            let ran = go(&code, &mut Fake::echo());
            assert!(!ran.reusable);
            let limit = limit_of(ran);
            assert_eq!(limit.kind, LimitKind::JsHeap, "{code}");
            assert!(
                limit.observed > limits::JS_HEAP as u64
                    && limit.observed <= limits::JS_HEAP_CEILING as u64,
                "{limit:?}"
            );
        }
    }

    /// S8: an array grows by half, and the step over the mark stays under the ceiling, alone and beside other bytes.
    /// Eight at a time: the same steps, and a debug engine reaches the mark well inside `js_time`.
    #[test]
    fn an_array_that_grows_by_half_at_the_mark_is_stopped_by_it() {
        for beside in [0, 24, 48] {
            let code = format!(
                "const pad = new ArrayBuffer({beside} << 20); const a = []; for (;;) a.push(0, 0, 0, 0, 0, 0, 0, 0);"
            );
            let ran = go(&code, &mut Fake::echo());
            assert!(!ran.reusable);
            assert_eq!(limit_of(ran).kind, LimitKind::JsHeap, "{beside}");
        }
    }

    /// One built-in asks no interrupt: a script that passed the mark in it and ended still fails.
    #[test]
    fn a_script_that_ends_past_the_mark_still_fails() {
        let ran = go("'x'.repeat(80 << 20).length", &mut Fake::echo());
        assert!(!ran.reusable);
        assert_eq!(limit_of(ran).kind, LimitKind::JsHeap);
        assert_eq!(
            eval("new ArrayBuffer(48 << 20).byteLength"),
            Ok(json("50331648"))
        );
    }

    /// The cancel is judged before the mark, but what passing it left in the process stays.
    #[test]
    fn a_cancelled_script_past_the_mark_leaves_the_worker_not_reusable() {
        let setup = setup(NONE, under_the_ceiling());
        // The reply passes the mark as it becomes a value of the script, and the cancel has arrived by then.
        let cancel = setup.cancel.clone();
        let mut fake = Fake::new(move |_| {
            cancel.store(true, Ordering::Relaxed);
            Some(CallOutcome::Response(text(&"x".repeat(80 << 20))))
        });
        let code = "await tools.call('synth', 'echo', {})";
        let ran = super::run(code, &mut fake, setup);
        assert!(ran.end.is_none() && !ran.reusable, "{ran:?}");
    }

    /// S8: over the ceiling the allocator does not return; its thread stays parked. Returns what `over` was told.
    fn over_the_ceiling(code: &str) -> usize {
        let (told, asked) = mpsc::channel();
        let code = code.to_owned();
        thread::spawn(move || {
            let over = told.clone();
            let over = Box::new(move |asked| over.send(Some(asked)).unwrap());
            let _ = super::run(&code, &mut Fake::echo(), setup(NONE, over));
            let _ = told.send(None);
        });
        let first = asked.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(asked.recv_timeout(Duration::from_millis(100)).is_err());
        first.expect("the script went on past the ceiling")
    }

    #[test]
    fn one_request_or_a_fast_loop_past_the_ceiling_never_returns() {
        for code in [
            "try { 'x'.repeat(100 << 20) } catch (e) {} 'caught'",
            "new ArrayBuffer(1 << 30)",
            include_str!("../../codemode-cli/tests/fixtures/run-code/memory.js"),
        ] {
            assert!(over_the_ceiling(code) > limits::JS_HEAP_CEILING, "{code}");
        }
    }

    /// The Native rows of long-parallel-runs spec S11 run these; here synth is stood in for, without the meeting.
    #[test]
    fn the_shared_relay_fixtures_do_what_their_rows_expect() {
        let synth = || {
            Fake::new(|call| {
                let result =
                    Json::Object(vec![("structuredContent".into(), call.arguments.clone())]);
                Some(CallOutcome::Response(result))
            })
        };
        let value = |code: &str| {
            let ran = go(code, &mut synth());
            ran.end.unwrap().unwrap().value
        };
        macro_rules! fixture {
            ($name:literal) => {
                include_str!(concat!(
                    "../../codemode-cli/tests/fixtures/relay/",
                    $name,
                    ".js"
                ))
            };
        }
        for code in [fixture!("g-shared"), fixture!("g-full")] {
            let value = value(code);
            let Json::Object(fields) = &value else {
                panic!("{code}");
            };
            for name in ["met", "own"] {
                assert!(
                    fields.contains(&(name.into(), Json::Bool(true))),
                    "{name} {code}"
                );
            }
        }
        for code in [fixture!("g-compute"), fixture!("g-wait")] {
            assert_eq!(value(code), json("499999"));
        }
        assert_eq!(
            value(fixture!("g-open")),
            json(r#"{"structuredContent":{"ms":60000}}"#)
        );
        let ran = go(fixture!("g-mark"), &mut synth());
        assert!(!ran.reusable);
        assert_eq!(limit_of(ran).kind, LimitKind::JsHeap);
        assert!(over_the_ceiling(fixture!("g-ceiling")) > limits::JS_HEAP_CEILING);
    }

    /// A measurement for the owner, not a check: the engine heap of the script `tests/measure.rs` runs for R, to be
    /// taken from that test's process peak. `cargo test --release -p codemode-worker engine_heap -- --ignored
    /// --nocapture`, alone.
    #[test]
    #[ignore = "measurement"]
    fn engine_heap_of_a_full_bridge_and_result() {
        let room = limits::MAX_FRAME as usize - 16 * 1024;
        let list = |item: &str| {
            let items = vec![item; room / (item.len() + 1)].join(",");
            format!(r#"{{"content":[],"structuredContent":[{items}]}}"#)
        };
        let text = format!(
            r#"{{"content":[],"structuredContent":"{}"}}"#,
            "x".repeat(room)
        );
        let echo = "(await tools.call('s', 't', {})).structuredContent";
        for (shape, code, reply) in [
            ("numbers", echo, list("0")),
            ("objects", echo, list("{}")),
            ("string", echo, text),
            (
                "numbers as call arguments",
                "await tools.call('s', 't', {a: new Array(516000).fill(0)}); 1",
                r#"{"content":[]}"#.to_owned(),
            ),
        ] {
            crate::heap::PEAK.store(0, Ordering::Relaxed);
            let ran = go(code, &mut answering(CallOutcome::Response(json(&reply))));
            assert!(matches!(ran.end, Some(Ok(_))), "{shape}");
            let peak = crate::heap::PEAK.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
            println!("engine heap peak, {shape}: {peak:.2} MiB");
        }
    }

    /// S5: a caught panic is an engine error, so the Worker takes no new script.
    #[test]
    fn a_panic_ends_the_run_and_the_worker_takes_nothing_new() {
        struct Broken;
        impl Link for Broken {
            fn send(&mut self, _: u32, _: Call) {
                panic!("broken link");
            }
            fn next(&mut self, _: Option<Instant>) -> Option<Incoming> {
                None
            }
        }
        let ran = super::run(
            "tools.call('s', 't', {})",
            &mut Broken,
            setup(NONE, under_the_ceiling()),
        );
        assert!(!ran.reusable);
        assert_eq!(code_of(value(ran)), ErrorCode::RuntimeError);
    }

    /// m2-run-code spec R5: only the frozen object tools.result made becomes output content, with its structured
    /// value or null.
    #[test]
    fn tools_result_turns_into_content_by_identity() {
        let block = r#"{"type":"text","text":"a"}"#;
        for (code, value) in [
            (
                "tools.result([{type: 'text', text: 'a'}], {k: 1})",
                r#"{"k":1}"#,
            ),
            ("tools.result([{type: 'text', text: 'a'}])", "null"),
            ("tools.result([{type: 'text', text: 'a'}], null)", "null"),
        ] {
            let output = go(code, &mut Fake::echo()).end.unwrap().unwrap();
            assert_eq!(output.value, json(value), "{code}");
            assert_eq!(output.content, [json(block)], "{code}");
        }
        let probe = "const r = tools.result([], {k: 1}); [Object.isFrozen(r), r.content, r.structuredContent]";
        assert_eq!(eval(probe), Ok(json(r#"[true,[],{"k":1}]"#)));
    }

    /// AC-6: an object with the same enumerable properties as a tools.result value, built in JS or returned by a tool,
    /// stays plain JSON in value with no content blocks, as does a tools.result value nested in another value.
    #[test]
    fn ordinary_object_stays_json() {
        let shaped = r#"{"content":[{"type":"text","text":"a"}]}"#;
        assert_eq!(
            eval("({content: [{type: 'text', text: 'a'}]})"),
            Ok(json(shaped))
        );
        assert_eq!(
            eval("const r = tools.result([{type: 'text', text: 'a'}]); ({content: r.content})"),
            Ok(json(shaped))
        );
        assert_eq!(
            eval("[tools.result([{type: 'text', text: 'a'}])]"),
            Ok(json(&format!("[{shaped}]")))
        );
        let ran = go(
            "tools.call('s', 't', {})",
            &mut answering(CallOutcome::Response(json(shaped))),
        );
        assert_eq!(value(ran), Ok(json(shaped)));
    }

    /// Review F3: serialization that reenters tools.result keeps the completion value ordinary JSON, with no panic and
    /// no blocks by shape.
    #[test]
    fn serialization_reentering_tools_result_stays_json() {
        let code = "({toJSON() { tools.result([{type: 'text', text: 'a'}]); return {k: 1}; }})";
        let output = go(code, &mut Fake::echo()).end.unwrap().unwrap();
        assert_eq!(output.value, json(r#"{"k":1}"#));
        assert!(output.content.is_empty());
    }

    #[test]
    fn tools_result_refuses_content_outside_the_block_union_with_a_type_error() {
        for bad in [
            "[{type: 'nope'}]",
            "[{type: 'image', data: 'a-b_', mimeType: 'image/png'}]",
            "[{type: 'text'}]",
            "[1]",
            "{}",
            "undefined",
        ] {
            let probe = format!("try {{ tools.result({bad}); 'made' }} catch (e) {{ e.name }}");
            assert_eq!(eval(&probe), Ok(text("TypeError")), "{bad}");
        }
        let probe = "try { tools.result([], () => 1); 'made' } catch (e) { e.name }";
        assert_eq!(eval(probe), Ok(text("TypeError")));
    }

    /// The R1 relay fixtures against a fake Gateway that answers as spec R1 and R6 describe (engine only, not
    /// Native evidence; g-slow needs the real deadline and is left to Native G).
    #[test]
    fn relay_fixtures_reach_their_expected_values() {
        let gateway = || {
            |call: &Call| -> CallOutcome {
                let (s, t, a) = (&*call.server_id, &*call.tool_id, call.arguments.clone());
                let denied = || {
                    CallOutcome::NotDispatched(body(
                        ErrorCode::AuthorizationDenied,
                        "tool not authorized",
                        None,
                    ))
                };
                let data = |value: &str| {
                    let value = json(value);
                    let text = String::from_utf8(value.to_bytes().unwrap()).unwrap();
                    json(&format!(
                        r#"{{"content":[{{"type":"text","text":{}}}],"structuredContent":{}}}"#,
                        String::from_utf8(Json::String(text).to_bytes().unwrap()).unwrap(),
                        String::from_utf8(value.to_bytes().unwrap()).unwrap()
                    ))
                };
                match (s, t) {
                    ("synth", "echo") => CallOutcome::Response(data(
                        &String::from_utf8(a.to_bytes().unwrap()).unwrap(),
                    )),
                    ("synth", "blocks") => CallOutcome::Response(json(
                        r#"{"content":[{"type":"text","text":"t","annotations":{"priority":1}},{"type":"image","data":"AAAA","mimeType":"image/png"},{"type":"audio","data":"AA==","mimeType":"audio/wav"},{"type":"resource_link","uri":"synth://r","name":"r","_meta":{"m":1}},{"type":"resource","resource":{"uri":"synth://e","text":"e"}}]}"#,
                    )),
                    ("synth", "fail") => CallOutcome::Response(json(
                        r#"{"content":[{"type":"text","text":"failed"}],"isError":true}"#,
                    )),
                    ("synth", "rpc-error") => CallOutcome::RpcError {
                        code: -32000,
                        message: "downstream error".to_owned(),
                        data: None,
                    },
                    ("__codemode__", "search_tools") => CallOutcome::Response(data(
                        r#"{"items":[{"server_id":"synth","tool_id":"echo","description":"d"}]}"#,
                    )),
                    ("__codemode__", "get_tool_definition") => CallOutcome::Response(data(
                        r#"{"server_id":"synth","tool_id":"echo","description":"d","input_schema":{},"ts":"type Input = unknown;"}"#,
                    )),
                    _ => denied(),
                }
            }
        };
        let fixture = |name: &str| {
            let path = format!(
                "{}/../codemode-cli/tests/fixtures/relay/{name}.js",
                env!("CARGO_MANIFEST_DIR")
            );
            let code = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let answer = gateway();
            go(&code, &mut Fake::new(move |call| Some(answer(call))))
                .end
                .expect("cancelled")
        };
        let value = |name: &str| fixture(name).map(|o| (o.value, o.content.len()));
        assert_eq!(
            value("g-echo"),
            Ok((
                json(
                    r#"{"content":[{"type":"text","text":"{\"message\":\"synthetic\"}"}],"structuredContent":{"message":"synthetic"}}"#
                ),
                0
            ))
        );
        assert_eq!(value("g-blocks"), Ok((Json::Null, 5)));
        let refused = r#"["ToolCallError","not_dispatched","AuthorizationDenied"]"#;
        assert_eq!(
            value("g-deny"),
            Ok((
                json(&format!("[{refused},{refused},{refused},{refused}]")),
                0
            ))
        );
        assert_eq!(
            value("g-errors"),
            Ok((
                json(
                    r#"{"fail_is_error":true,"rpc":["ToolCallError","response_received","RpcError",-32000]}"#
                ),
                0
            ))
        );
        assert_eq!(
            value("g-discover"),
            Ok((
                json(r#"{"has_echo":true,"has_ts":true,"echoed":{"message":"found"}}"#),
                0
            ))
        );
    }

    /// C-17 fixture 6개를 엔진만으로 돌린다(Native 증거가 아니다). 통로는 Mock Broker처럼 mock/echo만 허용한다.
    #[test]
    fn run_code_fixtures_reach_their_expected_codes() {
        let broker = || {
            |call: &Call| match (&*call.server_id, &*call.tool_id) {
                ("mock", "echo") => {
                    let a = call.arguments.clone();
                    let echoed = Json::String(String::from_utf8(a.to_bytes().unwrap()).unwrap());
                    let block = Json::Object(vec![
                        ("type".to_owned(), text("text")),
                        ("text".to_owned(), echoed),
                    ]);
                    CallOutcome::Response(Json::Object(vec![
                        ("content".to_owned(), Json::Array(vec![block])),
                        ("structuredContent".to_owned(), a),
                    ]))
                }
                _ => CallOutcome::NotDispatched(ErrorBody {
                    code: ErrorCode::AuthorizationDenied,
                    stage: Stage::Running,
                    message: "tool not authorized".to_owned(),
                    limit: None,
                }),
            }
        };
        let fixture = |code: &str| {
            let answer = broker();
            let mut fake = Fake::new(move |call| Some(answer(call)));
            let used = all_but(Duration::from_millis(1_000));
            value(super::run(
                code,
                &mut fake,
                setup(used, under_the_ceiling()),
            ))
        };
        let echo = fixture(include_str!(
            "../../codemode-cli/tests/fixtures/run-code/echo.js"
        ));
        assert_eq!(
            echo,
            Ok(json(
                r#"{"content":[{"type":"text","text":"{\"message\":\"synthetic\"}"}],"structuredContent":{"message":"synthetic"}}"#
            ))
        );
        let deny = fixture(include_str!(
            "../../codemode-cli/tests/fixtures/run-code/deny.js"
        ));
        assert_eq!(deny, Ok(Json::Array(vec![text("AuthorizationDenied"); 3])));
        let surface = fixture(include_str!(
            "../../codemode-cli/tests/fixtures/run-code/surface.js"
        ));
        let Ok(Json::Object(ref probes)) = surface else {
            panic!("{surface:?}")
        };
        assert!(
            probes.len() >= 20 && probes.iter().all(|(_, v)| *v == text("undefined")),
            "{probes:?}"
        );
        for (code, want) in [
            (
                include_str!("../../codemode-cli/tests/fixtures/run-code/cpu.js"),
                ErrorCode::ResourceLimitExceeded,
            ),
            (
                include_str!("../../codemode-cli/tests/fixtures/run-code/throw.js"),
                ErrorCode::RuntimeError,
            ),
        ] {
            assert_eq!(code_of(fixture(code)), want, "{code}");
        }
    }

    /// 스크립트가 만든 "InternalError: out of memory" 모양의 값은 엔진 메모리 한도가 아니다.
    #[test]
    fn forged_out_of_memory_errors_are_runtime_errors() {
        for forged in [
            "throw {name: 'InternalError', message: 'out of memory'}",
            "const e = new Error('out of memory'); e.name = 'InternalError'; throw e",
            "throw new InternalError('out of memory')",
        ] {
            assert_eq!(code_of(eval(forged)), ErrorCode::RuntimeError, "{forged}");
        }
    }
}

/// spec §6 경계 fixture(C-20, 이름 필터 `js::edge`). 결과 코드는 하나로 고정이고 시험 프로세스가 살아 있어야 한다.
#[cfg(test)]
mod edge {
    use super::tests::{all_but, code_of, eval, eval_after};
    use super::*;

    #[test]
    fn deep_recursion_is_a_runtime_error() {
        assert_eq!(
            code_of(eval("function f(n) { return f(n + 1) + 1; } f(0)")),
            ErrorCode::RuntimeError
        );
    }

    /// stack 상한은 256 KiB다: 같은 스레드에서 엔진 기본값(1 MiB)으로 잰 재귀 깊이의 절반에도 못 미친다.
    #[test]
    fn recursion_depth_is_bounded_by_the_256_kib_stack() {
        let depth = "let d = 0; function f() { d++; f(); } try { f(); } catch (e) {} d";
        let Ok(Json::Number(ref ours)) = eval(depth) else {
            panic!("depth probe failed")
        };
        let ours: u64 = ours.parse().unwrap();
        let rt = Runtime::new().unwrap();
        rt.set_max_stack_size(4 * limits::JS_STACK);
        let cx = Context::custom::<Standard>(&rt).unwrap();
        let wide: u64 = cx.with(|ctx| ctx.eval(depth)).unwrap();
        assert!(ours > 0 && ours * 2 < wide, "{ours} vs {wide}");
    }

    #[test]
    fn huge_allocation_is_a_resource_limit() {
        assert_eq!(
            code_of(eval("'x'.repeat(80 << 20)")),
            ErrorCode::ResourceLimitExceeded
        );
    }

    #[test]
    fn catastrophic_regex_is_interrupted() {
        let used = all_but(Duration::from_millis(300));
        let regex = eval_after("/^(a+)+$/.test('a'.repeat(40) + 'b')", used);
        assert_eq!(code_of(regex), ErrorCode::ResourceLimitExceeded);
    }

    #[test]
    fn cyclic_serialization_is_a_runtime_error() {
        assert_eq!(
            code_of(eval("const o = {}; o.self = o; o")),
            ErrorCode::RuntimeError
        );
    }

    #[test]
    fn finite_exception_storm_completes() {
        let storm = "let n = 0; for (let i = 0; i < 100000; i++) { try { throw new Error('e' + i); } catch (e) { n++; } } n";
        assert_eq!(eval(storm), Ok(Json::Number("100000".to_owned())));
    }
}

/// P3 evidence (spec J5, name filter `generated`): reviewed fixed own strings through the engine in the test process;
/// no Worker process and no Native run.
#[cfg(test)]
mod generated {
    use super::tests::{code_of, eval};
    use super::*;

    /// The own property names of the global object: the ECMAScript names this engine defines (taken from its own
    /// list, then checked by hand against ECMAScript including Annex B `escape` and `unescape`) plus `tools` and
    /// `console`.
    const GLOBAL_NAMES: &[&str] = &[
        "AggregateError",
        "Array",
        "ArrayBuffer",
        "AsyncDisposableStack",
        "Atomics",
        "BigInt",
        "BigInt64Array",
        "BigUint64Array",
        "Boolean",
        "DataView",
        "Date",
        "DisposableStack",
        "Error",
        "EvalError",
        "FinalizationRegistry",
        "Float16Array",
        "Float32Array",
        "Float64Array",
        "Function",
        "Infinity",
        "Int16Array",
        "Int32Array",
        "Int8Array",
        "Iterator",
        "JSON",
        "Map",
        "Math",
        "NaN",
        "Number",
        "Object",
        "Promise",
        "Proxy",
        "RangeError",
        "ReferenceError",
        "Reflect",
        "RegExp",
        "Set",
        "SharedArrayBuffer",
        "String",
        "SuppressedError",
        "Symbol",
        "SyntaxError",
        "TypeError",
        "URIError",
        "Uint16Array",
        "Uint32Array",
        "Uint8Array",
        "Uint8ClampedArray",
        "WeakMap",
        "WeakRef",
        "WeakSet",
        "console",
        "decodeURI",
        "decodeURIComponent",
        "encodeURI",
        "encodeURIComponent",
        "escape",
        "eval",
        "globalThis",
        "isFinite",
        "isNaN",
        "parseFloat",
        "parseInt",
        "tools",
        "undefined",
        "unescape",
    ];

    fn text_of(code: &str) -> String {
        match eval(code) {
            Ok(Json::String(ref s)) => s.clone(),
            other => panic!("{code}: {other:?}"),
        }
    }

    #[test]
    fn global_names_are_the_standard_set_plus_tools_and_console() {
        let names = text_of("Object.getOwnPropertyNames(globalThis).sort().join('\\n')");
        let found: Vec<&str> = names.split('\n').collect();
        let unexpected: Vec<&&str> = found.iter().filter(|n| !GLOBAL_NAMES.contains(n)).collect();
        let missing: Vec<&&str> = GLOBAL_NAMES.iter().filter(|n| !found.contains(n)).collect();
        assert!(
            unexpected.is_empty() && missing.is_empty(),
            "unexpected global names {unexpected:?}, missing {missing:?}"
        );
    }

    /// No module loader exists, so a module name cannot be resolved or read.
    #[test]
    fn dynamic_import_fails() {
        assert_eq!(code_of(eval("import('x')")), ErrorCode::RuntimeError);
        assert_eq!(
            text_of("let r = 'none'; await import('x').catch(e => { r = e.name; }); r"),
            "ReferenceError"
        );
    }

    /// The expected code per source: a source the parser cannot take ends as a RuntimeError (a SyntaxError or the
    /// stack check), a legal one completes. Every case ends within the run deadline and the test process lives.
    #[test]
    fn hostile_source_ends_as_an_error() {
        let cases: [(&str, String, Option<ErrorCode>); 6] = [
            (
                "60000 nested (",
                "(".repeat(60_000),
                Some(ErrorCode::RuntimeError),
            ),
            (
                "60000 nested [",
                "[".repeat(60_000),
                Some(ErrorCode::RuntimeError),
            ),
            (
                "64 KiB string literal",
                format!("'{}'", "a".repeat(65_534)),
                None,
            ),
            (
                "64 KiB token",
                "a".repeat(65_536),
                Some(ErrorCode::RuntimeError),
            ),
            (
                "30000 nested regex groups",
                "new RegExp('('.repeat(30000) + ')'.repeat(30000))".to_owned(),
                Some(ErrorCode::RuntimeError),
            ),
            (
                "JSON.parse of 60000 nested [",
                "JSON.parse('['.repeat(60000) + ']'.repeat(60000))".to_owned(),
                Some(ErrorCode::RuntimeError),
            ),
        ];
        for (name, code, want) in cases {
            let started = Instant::now();
            let result = eval(&code);
            assert!(started.elapsed() < Duration::from_secs(5), "{name}");
            match want {
                Some(want) => assert_eq!(code_of(result), want, "{name}"),
                None => assert!(result.is_ok(), "{name}: {result:?}"),
            }
        }
    }

    #[test]
    fn engine_error_text_has_no_host_path() {
        let caught = |body: &str| {
            text_of(&format!(
                "try {{ {body} }} catch (e) {{ e.name + '|' + e.message + '|' + e.stack }}"
            ))
        };
        let texts = [
            caught("nope"),
            caught("null.x"),
            caught("eval('(')"),
            caught("function f() { f(); } f()"),
            eval("await new Promise(() => {})").unwrap_err().message,
            eval("'x'.repeat(80 << 20)").unwrap_err().message,
        ];
        for text in texts {
            let drive = text.as_bytes().windows(3).any(|w| {
                w[0].is_ascii_alphabetic() && w[1] == b':' && matches!(w[2], b'\\' | b'/')
            });
            assert!(!text.contains('\\') && !drive, "{text}");
        }
    }

    #[test]
    fn deep_completion_value_is_an_explicit_error() {
        let error = eval("let v = 1; for (let i = 0; i < 40; i++) v = [v]; v").unwrap_err();
        assert_eq!(error.code, ErrorCode::RuntimeError);
        assert_eq!(error.message, "result is not representable JSON");
    }

    #[test]
    fn promise_callbacks_run_before_the_result() {
        assert_eq!(
            eval(
                "globalThis.ran = 0; await Promise.resolve().then(() => { globalThis.ran = 1; }); globalThis.ran"
            ),
            Ok(Json::Number("1".to_owned()))
        );
    }

    /// The globals the Gateway puts before a script of an app's own script tool (its `exec/prelude.js`), in the real
    /// engine: `script` runs as the Gateway composes it, and the calls it made are returned as JSON text.
    fn app(
        script: &str,
        load: bool,
        mut tool: impl FnMut(&str) -> Option<String> + 'static,
    ) -> Vec<String> {
        let prelude: String = include_str!("../../codemode-gateway/src/exec/prelude.js")
            .lines()
            .filter(|line| !line.starts_with("//"))
            .collect();
        let code = format!(
            "{prelude}([\"echo\",\"other_tool\"],{load});let __end;try{{{script}\n}}catch(e){{if(e!==__codemode.stop)__end=[e]}}await __codemode.done(__end);0"
        );
        let mut fake = crate::js::tests::Fake::new(move |call| {
            assert_eq!((&*call.server_id, &*call.tool_id), ("app", "call"));
            let text = String::from_utf8(call.arguments.to_bytes().unwrap()).unwrap();
            let answer = if text.starts_with("{\"s\"") {
                r#"{"v":{"all":[{"name":"echo","description":"says it"}],"stored":{"kept":"[1,2]"}}}"#.to_owned()
            } else if text.contains("\"t\":") {
                tool(&text)?
            } else if text.starts_with("{\"o\"") {
                // An output call waits until its app looks, which it never does here.
                return None;
            } else {
                "{}".to_owned()
            };
            Some(CallOutcome::Response(Json::Object(vec![
                ("content".to_owned(), Json::Array(Vec::new())),
                (
                    "structuredContent".to_owned(),
                    Json::Object(vec![("j".to_owned(), Json::String(answer))]),
                ),
            ])))
        });
        let _ = crate::js::tests::go(&code, &mut fake);
        let calls = fake.calls.borrow();
        let args = calls
            .iter()
            .map(|c| String::from_utf8(c.2.to_bytes().unwrap()).unwrap());
        args.collect()
    }

    fn echo(text: &str) -> Option<String> {
        let _ = text;
        Some(r#"{"v":{"said":"hi"}}"#.to_owned())
    }

    #[test]
    fn an_app_script_has_the_globals_of_the_apps_own_tool() {
        let calls = app(
            "const r = await tools.echo({q: [1]}); text(r); text('a'); text(undefined); text(3); text(null);
             image('data:image/png;base64,AA==', 'low'); image({type: 'image', data: 'BB==', mimeType: 'image/gif'});
             audio({audio_url: 'data:audio/wav;base64,CC=='});
             generatedImage({image_url: 'data:image/png;base64,DD==', output_hint: 'saved'});
             store('k', {z: 1}); text(load('k').z); text(load('none')); text(typeof console);",
            false,
            echo,
        );
        assert_eq!(
            calls,
            [
                r#"{"t":0,"a":"{\"q\":[1]}"}"#,
                concat!(
                    r#"{"d":1,"w":{"k":"{\"z\":1}"},"o":[{"t":"{\"said\":\"hi\"}"},{"t":"a"},{"t":"undefined"},"#,
                    r#"{"t":"3"},{"t":"null"},{"i":"data:image/png;base64,AA==","q":"low"},"#,
                    r#"{"i":"data:image/gif;base64,BB=="},{"a":"data:audio/wav;base64,CC=="},"#,
                    r#"{"i":"data:image/png;base64,DD=="},{"t":"saved"},{"t":"1"},{"t":"undefined"},"#,
                    r#"{"t":"undefined"}]}"#
                ),
            ]
        );
    }

    #[test]
    fn an_app_script_reads_the_catalog_and_the_stored_values() {
        let calls = app(
            "text(ALL_TOOLS.map((t) => t.name + ':' + t.description).join()); text(load('kept')[1]);",
            true,
            echo,
        );
        assert_eq!(
            calls,
            [
                r#"{"s":1}"#,
                r#"{"d":1,"w":{},"o":[{"t":"echo:says it"},{"t":"2"}]}"#
            ]
        );
    }

    #[test]
    fn an_app_script_keeps_its_line_numbers_and_output_when_it_throws() {
        let calls = app("text('before');\n\nthrow new Error('boom')", false, echo);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].contains(r#""o":[{"t":"before"}]"#), "{calls:?}");
        assert!(
            calls[0].contains("Error: boom") && calls[0].contains(":3:"),
            "{calls:?}"
        );
        // A refused call is an error the script can read.
        let refused = app(
            "try { await tools.other_tool('x'); } catch (e) { text(e.message); }",
            false,
            |_| Some(r#"{"e":"the user said no"}"#.to_owned()),
        );
        assert!(
            refused[1].contains(r#"[{"t":"the user said no"}]"#),
            "{refused:?}"
        );
    }

    #[test]
    fn an_app_script_ends_at_exit_and_leaves_its_timers() {
        let calls = app(
            "setTimeout(() => text('late'), 60000);
             const dropped = setTimeout(() => text('never'), 1); clearTimeout(dropped);
             await new Promise((done) => setTimeout(done, 5)); text('one');
             await new Promise((done) => setTimeout(done, 20, 1));
             try { exit(); } catch {} text('after'); await tools.echo({});",
            false,
            echo,
        );
        let last = calls.last().unwrap();
        assert!(
            last.starts_with(r#"{"d":1"#) && !last.contains("\"e\""),
            "{calls:?}"
        );
        let said = calls.join("");
        assert!(said.contains("one") && !said.contains("late"), "{calls:?}");
        assert!(
            !said.contains("never") && !said.contains("after"),
            "{calls:?}"
        );
        assert!(!said.contains("\"t\":0"), "{calls:?}");
    }

    #[test]
    fn an_app_script_shows_output_early_and_makes_six_calls_at_once() {
        let calls = app(
            "text('first'); await tools.echo(); notify({a: 1}); text('x'); yield_control();
             await Promise.all(Array.from({length: 9}, (_, i) => tools.other_tool({i})));",
            false,
            echo,
        );
        assert_eq!(calls[0], r#"{"t":0,"o":[{"t":"first"}]}"#);
        assert_eq!(calls[1], r#"{"n":"{\"a\":1}"}"#);
        assert_eq!(calls[2], r#"{"y":1,"o":[{"t":"x"}]}"#);
        assert_eq!(calls.iter().filter(|c| c.contains("\"t\":1,")).count(), 9);
        // Output while a call is open goes out by itself, once.
        let held = app(
            "const r = tools.echo({}); text('a'); text('b'); await null; await null; text('c'); await r;",
            false,
            echo,
        );
        assert_eq!(held[1], r#"{"o":[{"t":"a"},{"t":"b"}]}"#);
        assert_eq!(held[2], r#"{"d":1,"w":{},"o":[{"t":"c"}]}"#);
    }
}

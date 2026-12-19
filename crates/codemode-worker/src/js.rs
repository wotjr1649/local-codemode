//! P0 javascript payload (run-code-slice spec §3). Each run has one Runtime and Context with only the ECMAScript
//! standard built-ins and one synchronous `tools`: no module loader and no file, network or process API, with engine
//! memory, stack and time limits. `tools` has `call`, the `search` and `describe` aliases over the same native call,
//! and `result` (m2-run-code spec R5).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use codemode_protocol::{
    CallOutcome, ErrorBody, ErrorCode, Json, Limit, LimitKind, Output, Stage, content_blocks,
    limits, parse,
};
use rquickjs::context::intrinsic::{
    Date, Eval, Json as JsonIntrinsic, MapSet, Promise, Proxy, RegExp, RegExpCompiler, TypedArrays,
    WeakRef,
};
use rquickjs::function::Opt;
use rquickjs::object::Filter;
use rquickjs::{Context, Ctx, Exception, Function, Object, Runtime, Value};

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
    Promise,
    WeakRef,
);

const TIME: Duration = Duration::from_millis(limits::JS_TIME_MS);

/// The reserved discovery server ID (m2-run-code spec R6).
const RESERVED: &str = "__codemode__";

/// The objects `tools.result` made in this run, remembered by identity with the output each stands for.
#[derive(Default)]
struct Made<'js> {
    freeze: Option<Function<'js>>,
    results: Vec<(Object<'js>, Output)>,
}

/// Empties [`Made`] when the engine scope ends: no engine value may outlive the context through a native closure.
struct Clear<'js>(Rc<RefCell<Made<'js>>>);

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        *self.0.borrow_mut() = Made::default();
    }
}

/// Runs code and returns its completion value as the Result output. call is the synchronous path behind `tools`;
/// started is when Start arrived (tests pass an earlier instant to bring the time limit forward).
pub fn run(
    code: &str,
    call: impl FnMut(&str, &str, Json) -> CallOutcome + 'static,
    started: Instant,
) -> Result<Output, ErrorBody> {
    run_with(code, call, started, Rc::new(Instant::now))
}

/// [`run`] with an injectable clock. The engine time limit counts the time since Start minus the time spent waiting
/// in the shared native bridge (`tools.call`, `tools.search`, `tools.describe`), so a script that waited for a slow
/// tool keeps its own execution time. Argument handling and result conversion are not deducted.
fn run_with(
    code: &str,
    call: impl FnMut(&str, &str, Json) -> CallOutcome + 'static,
    started: Instant,
    clock: Rc<dyn Fn() -> Instant>,
) -> Result<Output, ErrorBody> {
    let waited = Rc::new(Cell::new(Duration::ZERO));
    let call = {
        let (waited, clock) = (waited.clone(), clock.clone());
        let mut call = call;
        move |server: &str, tool: &str, args: Json| {
            let begin = clock();
            let outcome = call(server, tool, args);
            waited.set(waited.get() + clock().saturating_duration_since(begin));
            outcome
        }
    };
    let rt =
        Runtime::new().map_err(|_| fail(ErrorCode::ResourceLimitExceeded, "engine runtime"))?;
    rt.set_memory_limit(limits::JS_HEAP);
    rt.set_max_stack_size(limits::JS_STACK);
    // Milliseconds since Start at the first interrupt.
    let interrupted = Rc::new(Cell::new(None));
    let flag = interrupted.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        let elapsed = clock()
            .saturating_duration_since(started)
            .saturating_sub(waited.get());
        let over = elapsed >= TIME;
        if over && flag.get().is_none() {
            flag.set(Some(observed(elapsed.as_millis())));
        }
        over
    })));
    let cx = Context::custom::<Standard>(&rt)
        .map_err(|_| fail(ErrorCode::ResourceLimitExceeded, "engine context"))?;
    let result = cx.with(|ctx| {
        let made = Rc::new(RefCell::new(Made::default()));
        let _clear = Clear(made.clone());
        let mut internal = None;
        let value = install(&ctx, call, made.clone())
            .and_then(|proto| {
                internal = Some(proto);
                ctx.eval::<Value, _>(code)
            })
            .and_then(|value| output(&ctx, &made, value));
        match value {
            Ok(Some(output)) => Ok(output),
            Ok(None) => Err(fail(
                ErrorCode::RuntimeError,
                "result is not representable JSON",
            )),
            Err(e) => Err(classify(&ctx, e, interrupted.get(), internal.as_ref())),
        }
    });
    result.map_err(|mut e| {
        // The engine lock is free again only here: what is still allocated after unwinding is a lower bound of the
        // allocation at the failure, never the refused size.
        if let Some(limit) = e.limit.as_mut().filter(|l| l.kind == LimitKind::JsHeap) {
            limit.observed = observed(rt.memory_usage().malloc_size.max(0) as u128);
        }
        e
    })
}

fn observed(n: u128) -> u64 {
    n.min(u128::from(Limit::MAX_OBSERVED)) as u64
}

/// The completion value as the Result output: a `tools.result` object by identity, any other value as JSON with no
/// content blocks, so no object turns into blocks by its shape. None when the value is not representable JSON.
fn output<'js>(
    ctx: &Ctx<'js>,
    made: &RefCell<Made<'js>>,
    value: Value<'js>,
) -> rquickjs::Result<Option<Output>> {
    // The borrow ends before serialization: a toJSON callback may reenter tools.result.
    let found = made
        .borrow()
        .results
        .iter()
        .find(|(o, _)| *o.as_value() == value)
        .map(|(_, output)| output.clone());
    if let Some(output) = found {
        return Ok(Some(output));
    }
    // Promise jobs never run (J6): a Promise would serialize as an empty object, so it is an explicit error.
    if value.is_promise() {
        return Err(Exception::throw_type(
            ctx,
            "the completion value is a Promise; await and Promise jobs are not supported",
        ));
    }
    let value = match ctx.json_stringify(value)? {
        None => Json::Null,
        Some(text) => match text.to_string().ok().and_then(|t| parse(t.as_bytes()).ok()) {
            Some(value) => value,
            None => return Ok(None),
        },
    };
    Ok(Some(Output {
        value,
        content: Vec::new(),
    }))
}

/// Adds the one global `tools` and removes the non-standard globals (queueMicrotask, InternalError). Returns the
/// engine's InternalError prototype (classify uses it to tell the engine's memory error apart).
fn install<'js>(
    ctx: &Ctx<'js>,
    call: impl FnMut(&str, &str, Json) -> CallOutcome + 'static,
    made: Rc<RefCell<Made<'js>>>,
) -> rquickjs::Result<Object<'js>> {
    let call = Rc::new(RefCell::new(call));
    let tools = Object::new(ctx.clone())?;
    let native = call.clone();
    let tool_call = move |ctx: Ctx<'js>, server_id: String, tool_id: String, args: Value<'js>| {
        invoke(&ctx, &native, &server_id, &tool_id, args)
    };
    tools.set("call", Function::new(ctx.clone(), tool_call)?)?;
    let native = call.clone();
    let search = move |ctx: Ctx<'js>, query: Value<'js>, cursor: Opt<Value<'js>>| {
        let args = Object::new(ctx.clone())?;
        args.set("query", query)?;
        if let Some(cursor) = cursor.0.filter(|c| !c.is_undefined()) {
            args.set("cursor", cursor)?;
        }
        invoke(&ctx, &native, RESERVED, "search_tools", args.into_value())
    };
    tools.set("search", Function::new(ctx.clone(), search)?)?;
    let describe = move |ctx: Ctx<'js>, server_id: Value<'js>, tool_id: Value<'js>| {
        let args = Object::new(ctx.clone())?;
        args.set("server_id", server_id)?;
        args.set("tool_id", tool_id)?;
        invoke(
            &ctx,
            &call,
            RESERVED,
            "get_tool_definition",
            args.into_value(),
        )
    };
    tools.set("describe", Function::new(ctx.clone(), describe)?)?;
    let globals = ctx.globals();
    // Taken before any script runs, so a replaced Object.freeze changes nothing.
    made.borrow_mut().freeze = Some(globals.get::<_, Object>("Object")?.get("freeze")?);
    let make = move |ctx: Ctx<'js>, content: Value<'js>, structured: Opt<Value<'js>>| {
        result(&ctx, &made, content, structured.0)
    };
    tools.set("result", Function::new(ctx.clone(), make)?)?;
    globals.set("tools", tools)?;
    globals.remove("queueMicrotask")?;
    let internal = globals
        .get::<_, Object>("InternalError")?
        .get("prototype")?;
    globals.remove("InternalError")?;
    Ok(internal)
}

/// One native call: the Worker-side argument checks, then the bridge, then the R5 table.
fn invoke<'js>(
    ctx: &Ctx<'js>,
    call: &RefCell<impl FnMut(&str, &str, Json) -> CallOutcome>,
    server_id: &str,
    tool_id: &str,
    args: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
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
    let arguments = text
        .and_then(|text| text.to_string().ok())
        .and_then(|text| parse(text.as_bytes()).ok())
        .filter(|json| matches!(json, Json::Object(_)));
    let Some(arguments) = arguments else {
        return refused(ctx, "arguments are not a JSON object");
    };
    let outcome = (call.borrow_mut())(server_id, tool_id, arguments);
    reply(ctx, outcome)
}

/// A Worker-side refusal: no ToolCall is sent.
fn refused<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Result<Value<'js>> {
    reply(
        ctx,
        CallOutcome::NotDispatched(fail(ErrorCode::InvalidRequest, message)),
    )
}

/// `tools.result(content, structured)`: checks `content` against the closed block union (TypeError otherwise) and
/// returns a new frozen object, remembered by identity (m2-run-code spec R5).
fn result<'js>(
    ctx: &Ctx<'js>,
    made: &RefCell<Made<'js>>,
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
    let freeze = made.borrow().freeze.clone();
    if let Some(freeze) = freeze {
        freeze.call::<_, Value>((object.clone(),))?;
    }
    let output = Output {
        value: structured.unwrap_or(Json::Null),
        content,
    };
    made.borrow_mut().results.push((object.clone(), output));
    Ok(object.into_value())
}

/// A JS value as strict JSON; None when it has no JSON form.
fn to_json<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<Option<Json>> {
    Ok(ctx
        .json_stringify(value)?
        .and_then(|text| text.to_string().ok())
        .and_then(|text| parse(text.as_bytes()).ok()))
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

/// Engine time and memory limits are ResourceLimitExceeded (`js_time`, `js_heap`); any other uncaught exception is
/// RuntimeError.
fn classify<'js>(
    ctx: &Ctx<'js>,
    e: rquickjs::Error,
    interrupted: Option<u64>,
    internal: Option<&Object<'js>>,
) -> ErrorBody {
    if let Some(ms) = interrupted {
        return limited("engine time limit exceeded", LimitKind::JsTime, ms);
    }
    // run fills `observed` once the engine lock is free.
    let heap = || limited("engine memory limit exceeded", LimitKind::JsHeap, 0);
    if !matches!(e, rquickjs::Error::Exception) {
        return match e {
            rquickjs::Error::Allocation => heap(),
            _ => fail(ErrorCode::RuntimeError, "engine error"),
        };
    }
    let thrown = ctx.catch();
    let Some(error) = thrown.as_object().cloned().and_then(Exception::from_object) else {
        return fail(ErrorCode::RuntimeError, "uncaught non-Error exception");
    };
    let name: String = error.as_object().get("name").unwrap_or_default();
    let message = error.message().unwrap_or_default();
    // QuickJS-NG는 엔진 메모리 한도 초과를 InternalError "out of memory"로 던진다. 스크립트는 InternalError 생성자를
    // 볼 수 없으므로 엔진의 InternalError.prototype을 상속하고 name을 자기 속성으로 두지 않은 것만 엔진 값으로 본다.
    // shortcut: 엔진이 던진 다른 InternalError(예: "string too long")의 message를 바꿔 다시 던지면 여기를 통과한다.
    // 스크립트는 실제 할당으로도 같은 코드를 낼 수 있어 얻는 것이 없다. allocator hook이 허용되면 엔진 OOM 표식으로 바꾼다.
    let object = error.as_object();
    let engine = internal.is_some_and(|proto| {
        object
            .get_prototype()
            .is_some_and(|p| p.as_value() == proto.as_value())
    }) && !object
        .own_keys::<String>(Filter::new().string())
        .any(|key| key.is_ok_and(|key| key == "name"));
    if engine && name == "InternalError" && message == "out of memory" {
        return heap();
    }
    fail(ErrorCode::RuntimeError, &format!("{name}: {message}"))
}

fn limited(message: &str, kind: LimitKind, observed: u64) -> ErrorBody {
    ErrorBody {
        limit: Some(Limit { kind, observed }),
        ..fail(ErrorCode::ResourceLimitExceeded, message)
    }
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

    type Calls = Rc<RefCell<Vec<(String, String, Json)>>>;

    /// 호출을 기록하고 정해진 결과를 돌려주는 통로.
    fn recorder(
        outcome: CallOutcome,
    ) -> (Calls, impl FnMut(&str, &str, Json) -> CallOutcome + 'static) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let seen = calls.clone();
        let call = move |s: &str, t: &str, a: Json| {
            seen.borrow_mut().push((s.to_owned(), t.to_owned(), a));
            outcome.clone()
        };
        (calls, call)
    }

    pub(super) fn no_call() -> impl FnMut(&str, &str, Json) -> CallOutcome + 'static {
        |_: &str, _: &str, _: Json| panic!("unexpected tool call")
    }

    /// The completion value of a run that made no content blocks.
    pub(super) fn run(
        code: &str,
        call: impl FnMut(&str, &str, Json) -> CallOutcome + 'static,
        started: Instant,
    ) -> Result<Json, ErrorBody> {
        super::run(code, call, started).map(|output| {
            assert!(output.content.is_empty(), "{output:?}");
            output.value
        })
    }

    pub(super) fn eval(code: &str) -> Result<Json, ErrorBody> {
        run(code, no_call(), Instant::now())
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

    /// 시간 상한이 ms 뒤에 오도록 당긴 시작 시각.
    pub(super) fn started_ago(left: Duration) -> Instant {
        Instant::now().checked_sub(TIME - left).unwrap()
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
        assert_eq!(code_of(eval("10n")), ErrorCode::RuntimeError);
        assert_eq!(
            code_of(eval("throw new TypeError('x')")),
            ErrorCode::RuntimeError
        );
        assert_eq!(code_of(eval("throw 1")), ErrorCode::RuntimeError);
        assert_eq!(code_of(eval("(")), ErrorCode::RuntimeError);
    }

    /// m2-run-code spec R5: the result object holds exactly the fields present, `_meta` included.
    #[test]
    fn tool_call_sends_a_plain_object_and_returns_the_result_fields() {
        let text = r#"{"content":[{"type":"text","text":"t"}],"structuredContent":{"a":1},"_meta":{"m":1}}"#;
        let (calls, call) = recorder(CallOutcome::Response(json(text)));
        let value = run("tools.call('mock', 'echo', {a: 1})", call, Instant::now());
        assert_eq!(value, Ok(json(text)));
        assert_eq!(
            *calls.borrow(),
            [("mock".to_owned(), "echo".to_owned(), json(r#"{"a":1}"#))]
        );
    }

    #[test]
    fn non_object_arguments_throw_invalid_request_without_a_tool_call() {
        let probe = "[1, [], 'x', null, () => 1, new Map(), new Date(0), Object.create({}), new (class C {})(), new Number(1), new Proxy({}, {getPrototypeOf() { throw 1; }}), new Proxy({a: 1}, {})].map(a => { try { tools.call('mock', 'echo', a); return 'sent'; } catch (e) { return e.name + ':' + e.code; } })";
        let expected = Json::Array(vec![text("ToolCallError:InvalidRequest"); 12]);
        assert_eq!(run(probe, no_call(), Instant::now()), Ok(expected));
    }

    /// 리뷰 공백: revoked Proxy는 prototype 조회가 던지고 rquickjs가 panic하므로 ToolCall 전에 거부한다
    /// (`is_proxy` 검사가 보호한다).
    #[test]
    fn a_revoked_proxy_argument_is_refused_without_a_tool_call() {
        let (calls, call) = recorder(CallOutcome::Response(json(r#"{"content":[]}"#)));
        let probe = "const r = Proxy.revocable({}, {}); r.revoke(); try { tools.call('mock', 'echo', r.proxy); 'sent' } catch (e) { e.name + ':' + e.code }";
        assert_eq!(
            run(probe, call, Instant::now()),
            Ok(text("ToolCallError:InvalidRequest"))
        );
        assert!(calls.borrow().is_empty());
    }

    /// 리뷰 공백: 일반 객체 안의 Proxy나 던지는 getter는 직렬화에서 던진다. panic 없이 그 예외가 그대로 JS로 올라가
    /// 잡히거나(`catch`), 잡히지 않으면 RuntimeError가 되고, ToolCall은 가지 않는다(`json_stringify`의 `?`가 보호한다).
    #[test]
    fn serialization_exceptions_inside_plain_arguments_propagate_without_a_tool_call() {
        for args in [
            "{a: new Proxy({}, {ownKeys() { throw new RangeError('boom'); }})}",
            "{get a() { throw new RangeError('boom'); }}",
        ] {
            let (calls, call) = recorder(CallOutcome::Response(json(r#"{"content":[]}"#)));
            let caught = format!(
                "try {{ tools.call('mock', 'echo', {args}); 'sent' }} catch (e) {{ e.name + ':' + e.message }}"
            );
            assert_eq!(
                run(&caught, call, Instant::now()),
                Ok(text("RangeError:boom")),
                "{args}"
            );
            let (uncaught_calls, call) = recorder(CallOutcome::Response(json(r#"{"content":[]}"#)));
            let error = run(
                &format!("tools.call('mock', 'echo', {args})"),
                call,
                Instant::now(),
            )
            .unwrap_err();
            assert_eq!(
                (error.code, error.message.as_str()),
                (ErrorCode::RuntimeError, "RangeError: boom"),
                "{args}"
            );
            assert!(calls.borrow().is_empty() && uncaught_calls.borrow().is_empty());
        }
    }

    /// prototype이 null인 객체도 일반 객체이고, 스크립트가 전역 Object를 바꿔도 판정은 그대로다.
    #[test]
    fn null_prototype_objects_pass_and_a_replaced_global_object_changes_nothing() {
        let (calls, call) = recorder(CallOutcome::Response(json(r#"{"content":[]}"#)));
        let probe = "const o = Object.create(null); o.a = 1; tools.call('mock', 'echo', o); globalThis.Object = function () {}; tools.call('mock', 'echo', {b: 2}); 0";
        assert_eq!(
            run(probe, call, Instant::now()),
            Ok(Json::Number("0".into()))
        );
        let sent: Vec<Json> = calls.borrow().iter().map(|c| c.2.clone()).collect();
        assert_eq!(sent, [json(r#"{"a":1}"#), json(r#"{"b":2}"#)]);
    }

    #[test]
    fn refused_and_failed_calls_throw_tool_call_errors() {
        let denied = ErrorBody {
            code: ErrorCode::AuthorizationDenied,
            stage: Stage::Running,
            message: "tool not authorized".to_owned(),
            limit: None,
        };
        let probe =
            "try { tools.call('mock', 'x', {}); 'sent' } catch (e) { e.name + ':' + e.code }";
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
            let (_, call) = recorder(outcome);
            assert_eq!(run(probe, call, Instant::now()), Ok(text(want)));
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
        let probe = "try { tools.call('s', 't', {}); 'sent' } catch (e) { const own = ['name', 'message', 'status', 'code', 'detail'].every((k) => Object.prototype.hasOwnProperty.call(e, k)); [e instanceof Error && own, e.name, e.status, e.code, e.detail, e.limit, e.observed] }";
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
            let (_, call) = recorder(outcome);
            assert_eq!(run(probe, call, Instant::now()), Ok(json(want)), "{want}");
        }
    }

    /// A null structuredContent stays null and an absent one stays absent; an isError result is returned, not thrown.
    #[test]
    fn results_keep_null_and_absent_fields_apart() {
        let probe = "const r = tools.call('s', 't', {}); [r, 'structuredContent' in r]";
        for (result, present) in [
            (
                r#"{"content":[],"structuredContent":null,"isError":true}"#,
                "true",
            ),
            (r#"{"content":[]}"#, "false"),
        ] {
            let (_, call) = recorder(CallOutcome::Response(json(result)));
            let want = json(&format!("[{result},{present}]"));
            assert_eq!(run(probe, call, Instant::now()), Ok(want));
        }
    }

    /// m2-run-code spec R5: search and describe are the same native call with the reserved pairs; cursor is added
    /// only when it is not undefined, and the explicit call is identical.
    #[test]
    fn search_and_describe_are_aliases_of_the_reserved_calls() {
        let (calls, call) = recorder(CallOutcome::Response(json(r#"{"content":[]}"#)));
        let probe = "tools.search('echo'); tools.search('echo', undefined); tools.search('echo', '20'); tools.describe('synth', 'echo'); tools.call('__codemode__', 'search_tools', {query: 'echo'}); 0";
        assert_eq!(run(probe, call, Instant::now()), Ok(json("0")));
        let search = |args: &str| {
            (
                "__codemode__".to_owned(),
                "search_tools".to_owned(),
                json(args),
            )
        };
        assert_eq!(
            *calls.borrow(),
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
            let output = super::run(code, no_call(), Instant::now()).unwrap();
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
        let (_, call) = recorder(CallOutcome::Response(json(shaped)));
        assert_eq!(
            run("tools.call('s', 't', {})", call, Instant::now()),
            Ok(json(shaped))
        );
    }

    /// Review F3: serialization that reenters tools.result keeps the completion value ordinary JSON, with no panic and
    /// no blocks by shape.
    #[test]
    fn serialization_reentering_tools_result_stays_json() {
        let code = "({toJSON() { tools.result([{type: 'text', text: 'a'}]); return {k: 1}; }})";
        let output = super::run(code, no_call(), Instant::now()).unwrap();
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
            |s: &str, t: &str, a: Json| -> CallOutcome {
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
            super::run(&code, gateway(), Instant::now())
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
            |s: &str, t: &str, a: Json| match (s, t) {
                ("mock", "echo") => {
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
        let fixture = |code: &str| run(code, broker(), started_ago(Duration::from_millis(300)));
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
                include_str!("../../codemode-cli/tests/fixtures/run-code/memory.js"),
                ErrorCode::ResourceLimitExceeded,
            ),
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

    type Clock = Rc<dyn Fn() -> Instant>;

    /// A clock that runs ahead of the real one by the simulated bridge waits, and a call that "waits" `wait` per call.
    fn slow_calls(
        wait: Duration,
        outcome: CallOutcome,
    ) -> (Clock, impl FnMut(&str, &str, Json) -> CallOutcome + 'static) {
        let skew = Rc::new(Cell::new(Duration::ZERO));
        let seen = skew.clone();
        let clock: Rc<dyn Fn() -> Instant> = Rc::new(move || Instant::now() + skew.get());
        let call = move |_: &str, _: &str, _: Json| {
            seen.set(seen.get() + wait);
            outcome.clone()
        };
        (clock, call)
    }

    const WORK: &str = "let n = 0; for (let i = 0; i < 300000; i++) n += i; n";

    /// The engine time is the run's own time: bridge waits (call, search, describe; success or a caught tool error)
    /// are deducted, and a wait longer than the limit does not end the script.
    #[test]
    fn bridge_waits_do_not_count_as_engine_time() {
        let ok = CallOutcome::Response(json(r#"{"content":[]}"#));
        let denied = CallOutcome::NotDispatched(body(ErrorCode::AuthorizationDenied, "no", None));
        let probes = [
            format!("tools.call('s', 't', {{}}); {WORK}"),
            format!(
                "tools.search('q'); tools.describe('s', 't'); tools.call('s', 't', {{}}); {WORK}"
            ),
            format!("try {{ tools.call('s', 't', {{}}) }} catch (e) {{}} {WORK}"),
        ];
        for (probe, outcome) in probes.iter().zip([ok.clone(), ok, denied]) {
            let (clock, call) = slow_calls(Duration::from_secs(6), outcome);
            let result = run_with(probe, call, Instant::now(), clock);
            assert!(result.is_ok(), "{probe}: {result:?}");
        }
    }

    /// Waits mixed with work: only the script's own time counts, so own time over the limit in total still ends
    /// the run, whatever the waits were.
    #[test]
    fn own_time_over_the_limit_ends_the_run_despite_waits() {
        let ok = CallOutcome::Response(json(r#"{"content":[]}"#));
        let (clock, call) = slow_calls(Duration::from_secs(6), ok);
        // 3.8 s of own time are already spent when the first wait starts.
        let started = started_ago(Duration::from_millis(200));
        let probe = "tools.call('s', 't', {}); tools.search('q'); for (;;) {}";
        let error = run_with(probe, call, started, clock).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceLimitExceeded);
        let limit = error.limit.unwrap();
        assert_eq!(limit.kind, LimitKind::JsTime);
        // The 12 s of waits are not in the observed value.
        assert!(
            (limits::JS_TIME_MS..limits::JS_TIME_MS + 2_000).contains(&limit.observed),
            "{limit:?}"
        );
    }

    /// m2-run-code spec R4: the heap limit reports the bytes still allocated (a lower bound) and the time limit the
    /// milliseconds at the interrupt.
    #[test]
    fn memory_and_time_limits_are_resource_limits() {
        let heap =
            eval("const a = []; for (;;) a.push(new Array(4096).fill(a.length));").unwrap_err();
        assert_eq!(heap.code, ErrorCode::ResourceLimitExceeded);
        let limit = heap.limit.unwrap();
        assert_eq!(limit.kind, LimitKind::JsHeap);
        assert!(
            limit.observed > 0 && limit.observed <= limits::JS_HEAP as u64,
            "{limit:?}"
        );
        let started = started_ago(Duration::from_millis(200));
        let cpu = run("for (;;) {}", no_call(), started).unwrap_err();
        assert_eq!(cpu.code, ErrorCode::ResourceLimitExceeded);
        let limit = cpu.limit.unwrap();
        assert_eq!(limit.kind, LimitKind::JsTime);
        assert!(limit.observed >= limits::JS_TIME_MS, "{limit:?}");
        // 엔진 interrupt는 잡을 수 없다.
        let started = started_ago(Duration::from_millis(200));
        let caught = run(
            "for (;;) { try { for (;;) {} } catch (e) {} }",
            no_call(),
            started,
        );
        assert_eq!(code_of(caught), ErrorCode::ResourceLimitExceeded);
    }
}

/// spec §6 경계 fixture(C-20, 이름 필터 `js::edge`). 결과 코드는 하나로 고정이고 시험 프로세스가 살아 있어야 한다.
#[cfg(test)]
mod edge {
    use super::tests::{code_of, eval, no_call, run, started_ago};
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
            code_of(eval("'x'.repeat(1 << 27)")),
            ErrorCode::ResourceLimitExceeded
        );
    }

    #[test]
    fn catastrophic_regex_is_interrupted() {
        let started = started_ago(Duration::from_millis(300));
        let regex = run("/^(a+)+$/.test('a'.repeat(40) + 'b')", no_call(), started);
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
    /// list, then checked by hand against ECMAScript including Annex B `escape` and `unescape`) plus `tools`.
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

    const PROMISE_TEXT: &str =
        "TypeError: the completion value is a Promise; await and Promise jobs are not supported";

    fn text_of(code: &str) -> String {
        match eval(code) {
            Ok(Json::String(ref s)) => s.clone(),
            other => panic!("{code}: {other:?}"),
        }
    }

    #[test]
    fn global_names_are_the_standard_set_plus_tools() {
        let names = text_of("Object.getOwnPropertyNames(globalThis).sort().join('\\n')");
        let found: Vec<&str> = names.split('\n').collect();
        let unexpected: Vec<&&str> = found.iter().filter(|n| !GLOBAL_NAMES.contains(n)).collect();
        let missing: Vec<&&str> = GLOBAL_NAMES.iter().filter(|n| !found.contains(n)).collect();
        assert!(
            unexpected.is_empty() && missing.is_empty(),
            "unexpected global names {unexpected:?}, missing {missing:?}"
        );
    }

    #[test]
    fn dynamic_import_fails() {
        for code in ["import('x')", "(async () => 1)()", "Promise.resolve(1)"] {
            let error = eval(code).unwrap_err();
            assert_eq!(error.code, ErrorCode::RuntimeError, "{code}");
            assert_eq!(error.message, PROMISE_TEXT, "{code}");
        }
        // No module loader exists, so a module name cannot be resolved or read.
        assert_eq!(
            text_of(
                "let r = 'none'; try { import('x').catch(() => {}); } catch (e) { r = e.name; } r"
            ),
            "none"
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
            eval("Promise.resolve(1)").unwrap_err().message,
            eval("'x'.repeat(1 << 27)").unwrap_err().message,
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
    fn promise_callbacks_do_not_run() {
        assert_eq!(
            eval(
                "globalThis.ran = 0; Promise.resolve().then(() => { globalThis.ran = 1; }); globalThis.ran"
            ),
            Ok(Json::Number("0".to_owned()))
        );
    }
}

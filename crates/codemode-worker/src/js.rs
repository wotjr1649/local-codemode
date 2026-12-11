//! P0 javascript payload(run-code-slice spec §3). 실행마다 Runtime·Context 하나에 ECMAScript 표준 내장과 동기
//! `tools.call` 하나만 둔다. 모듈 로더·파일·네트워크·프로세스 API는 없고, 엔진 메모리·stack·시간 상한을 건다.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use codemode_protocol::{CallOutcome, ErrorBody, ErrorCode, Json, Stage, limits, parse};
use rquickjs::context::intrinsic::{
    Date, Eval, Json as JsonIntrinsic, MapSet, Promise, Proxy, RegExp, RegExpCompiler, TypedArrays,
    WeakRef,
};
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

/// code를 실행해 완료 값을 엔진 안 JSON 직렬화로 돌려준다. call은 `tools.call`의 동기 통로이고, started는 Start를
/// 받은 시각이다(시험은 과거 시각을 넣어 시간 상한을 당긴다).
pub fn run(
    code: &str,
    call: impl FnMut(&str, &str, Json) -> CallOutcome + 'static,
    started: Instant,
) -> Result<Json, ErrorBody> {
    let rt =
        Runtime::new().map_err(|_| fail(ErrorCode::ResourceLimitExceeded, "engine runtime"))?;
    rt.set_memory_limit(limits::JS_HEAP);
    rt.set_max_stack_size(limits::JS_STACK);
    let interrupted = Rc::new(Cell::new(false));
    let flag = interrupted.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        let over = started.elapsed() >= TIME;
        flag.set(flag.get() || over);
        over
    })));
    let cx = Context::custom::<Standard>(&rt)
        .map_err(|_| fail(ErrorCode::ResourceLimitExceeded, "engine context"))?;
    cx.with(|ctx| {
        let mut internal = None;
        let value = install(&ctx, call)
            .and_then(|proto| {
                internal = Some(proto);
                ctx.eval::<Value, _>(code)
            })
            .and_then(|value| ctx.json_stringify(value));
        match value {
            Ok(None) => Ok(Json::Null),
            Ok(Some(text)) => text
                .to_string()
                .ok()
                .and_then(|text| parse(text.as_bytes()).ok())
                .ok_or_else(|| fail(ErrorCode::RuntimeError, "result is not representable JSON")),
            Err(e) => Err(classify(&ctx, e, interrupted.get(), internal.as_ref())),
        }
    })
}

/// 전역에 `tools.call` 하나를 더하고 비표준 전역(queueMicrotask·InternalError)을 지운다. 엔진의 InternalError
/// prototype을 돌려준다(classify가 엔진이 던진 메모리 오류를 가린다).
fn install<'js>(
    ctx: &Ctx<'js>,
    call: impl FnMut(&str, &str, Json) -> CallOutcome + 'static,
) -> rquickjs::Result<Object<'js>> {
    let call = RefCell::new(call);
    let tool_call = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, server_id: String, tool_id: String, args: Value<'js>| {
            // 일반 객체(Proxy가 아니고 prototype이 엔진의 Object.prototype이거나 null)가 아니면 ToolCall을 보내지 않는다.
            // 기준은 새 빈 객체의 prototype이라 스크립트가 전역 Object를 바꿔도 흔들리지 않는다. 배열·함수는 prototype에서
            // 걸러진다. Proxy는 prototype 조회가 trap을 부르고, 던지는 trap이면 rquickjs가 panic하므로 먼저 거부한다.
            let base = Object::new(ctx.clone())?.get_prototype();
            let plain = !args.is_proxy()
                && args.as_object().is_some_and(|o| match o.get_prototype() {
                    None => true,
                    Some(p) => base.is_some_and(|b| b.as_value() == p.as_value()),
                });
            if !plain {
                return Err(tool_error(
                    &ctx,
                    "InvalidRequest",
                    "arguments must be a plain object",
                ));
            }
            let text = ctx.json_stringify(args)?;
            let arguments = text
                .and_then(|text| text.to_string().ok())
                .and_then(|text| parse(text.as_bytes()).ok())
                .filter(|json| matches!(json, Json::Object(_)));
            let Some(arguments) = arguments else {
                return Err(tool_error(
                    &ctx,
                    "InvalidRequest",
                    "arguments are not a JSON object",
                ));
            };
            let outcome = (call.borrow_mut())(&server_id, &tool_id, arguments);
            reply(&ctx, outcome)
        },
    )?;
    let tools = rquickjs::Object::new(ctx.clone())?;
    tools.set("call", tool_call)?;
    let globals = ctx.globals();
    globals.set("tools", tools)?;
    globals.remove("queueMicrotask")?;
    let internal = globals
        .get::<_, Object>("InternalError")?
        .get("prototype")?;
    globals.remove("InternalError")?;
    Ok(internal)
}

/// response_received는 McpToolResult 객체(content와 있으면 structuredContent·isError), 그 밖은 ToolCallError다.
fn reply<'js>(ctx: &Ctx<'js>, outcome: CallOutcome) -> rquickjs::Result<Value<'js>> {
    let (code, message) = match outcome {
        CallOutcome::Response(Json::Object(ref pairs)) => {
            let kept = pairs
                .iter()
                .filter(|(k, _)| matches!(k.as_str(), "content" | "structuredContent" | "isError"))
                .cloned()
                .collect();
            let bytes = Json::Object(kept)
                .to_bytes()
                .map_err(|_| tool_error(ctx, "InvalidRequest", "tool result"))?;
            return ctx.json_parse(bytes);
        }
        CallOutcome::Response(_) => ("InvalidRequest", "tool result".to_owned()),
        CallOutcome::RpcError { message, .. } => ("RpcError", message),
        CallOutcome::NotDispatched(body)
        | CallOutcome::OutcomeUnknown(body)
        | CallOutcome::ResponseError(body) => (body.code.as_str(), body.message),
    };
    Err(tool_error(ctx, code, &message))
}

/// name="ToolCallError", code=ErrorCode 이름 또는 "RpcError"인 Error를 던진다.
fn tool_error(ctx: &Ctx<'_>, code: &str, message: &str) -> rquickjs::Error {
    match Exception::from_message(ctx.clone(), message) {
        Ok(e) => {
            let set = e
                .as_object()
                .set("name", "ToolCallError")
                .and_then(|()| e.as_object().set("code", code));
            match set {
                Ok(()) => e.throw(),
                Err(err) => err,
            }
        }
        Err(err) => err,
    }
}

/// 엔진 시간·메모리 한도는 ResourceLimitExceeded, 그 밖의 잡히지 않은 예외는 RuntimeError다.
fn classify<'js>(
    ctx: &Ctx<'js>,
    e: rquickjs::Error,
    interrupted: bool,
    internal: Option<&Object<'js>>,
) -> ErrorBody {
    if interrupted {
        return fail(
            ErrorCode::ResourceLimitExceeded,
            "engine time limit exceeded",
        );
    }
    if !matches!(e, rquickjs::Error::Exception) {
        return match e {
            rquickjs::Error::Allocation => fail(
                ErrorCode::ResourceLimitExceeded,
                "engine memory limit exceeded",
            ),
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
        return fail(
            ErrorCode::ResourceLimitExceeded,
            "engine memory limit exceeded",
        );
    }
    fail(ErrorCode::RuntimeError, &format!("{name}: {message}"))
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

    pub(super) fn eval(code: &str) -> Result<Json, ErrorBody> {
        run(code, no_call(), Instant::now())
    }

    pub(super) fn code_of(result: Result<Json, ErrorBody>) -> ErrorCode {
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

    #[test]
    fn tool_call_sends_a_plain_object_and_returns_the_kept_result_fields() {
        let result = json(
            r#"{"content":[{"type":"text","text":"t"}],"structuredContent":{"a":1},"_meta":{"m":1}}"#,
        );
        let (calls, call) = recorder(CallOutcome::Response(result));
        let value = run("tools.call('mock', 'echo', {a: 1})", call, Instant::now());
        assert_eq!(
            value,
            Ok(json(
                r#"{"content":[{"type":"text","text":"t"}],"structuredContent":{"a":1}}"#
            ))
        );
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
                "ToolCallError:AuthorizationDenied",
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

    #[test]
    fn memory_and_time_limits_are_resource_limits() {
        assert_eq!(
            code_of(eval(
                "const a = []; for (;;) a.push(new Array(4096).fill(a.length));"
            )),
            ErrorCode::ResourceLimitExceeded
        );
        let started = started_ago(Duration::from_millis(200));
        let cpu = run("for (;;) {}", no_call(), started);
        assert_eq!(code_of(cpu), ErrorCode::ResourceLimitExceeded);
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
    use super::tests::{code_of, eval, no_call, started_ago};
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

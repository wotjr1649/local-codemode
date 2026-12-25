use super::*;
use crate::pool::seam;
use std::collections::VecDeque;
use std::task::{Context, Waker};

/// J11: a failed run's text block is its S4 message, the core's error line and the cleanup line, one line each;
/// structuredContent keeps the core's own error.
#[test]
fn failure_text_carries_the_core_error() {
    let text = |r: &CallToolResult| {
        let blocks = serde_json::to_value(&r.content).unwrap();
        assert_eq!(blocks.as_array().unwrap().len(), 1, "one block");
        blocks[0]["text"].as_str().unwrap().to_owned()
    };
    let failed = |error: Value, cleanup: &str| {
        let mut execution = json!({
            "run_id": "0123456789abcdef0123456789abcdef",
            "status": "failed",
            "output": null,
            "cleanup": cleanup,
            "calls": [],
        });
        if !error.is_null() {
            execution["error"] = error;
        }
        execution
    };
    let present = |execution: &Value| present(execution, &BTreeMap::new(), false, &json!(1));
    let fixed = result::message(Code::RuntimeError);
    let error =
        |message: Value| json!({"code": "RuntimeError", "stage": "Running", "message": message});

    // A Worker exception text, and a fixed core literal.
    let r = present(&failed(
        error(json!("TypeError: x is not a function")),
        "verified",
    ));
    assert_eq!(
        text(&r),
        format!(
            "{fixed}\nerror: RuntimeError at Running: TypeError: x is not a function\ncleanup: verified"
        )
    );
    let literal =
        json!({"code": "RuntimeError", "stage": "Running", "message": "result not encodable"});
    assert_eq!(
        text(&present(&failed(literal, "verified"))),
        format!("{fixed}\nerror: RuntimeError at Running: result not encodable\ncleanup: verified")
    );
    // No error (a timed-out run) leaves the error line out; an empty or absent message leaves its part out.
    let mut timed_out = failed(Value::Null, "verified");
    timed_out["status"] = json!("timed_out");
    assert_eq!(
        text(&present(&timed_out)),
        "The run passed timeout_seconds (default 120, at most 3600) and its result is lost.\ncleanup: verified"
    );
    for message in [json!(""), Value::Null] {
        assert_eq!(
            text(&present(&failed(error(message), "unknown"))),
            format!("{fixed}\nerror: RuntimeError at Running\ncleanup: unknown")
        );
    }
    // Control characters go; a newline and the Unicode line separators become spaces: one line each.
    let r = present(&failed(
        error(json!("a\nb\u{2028}c\u{2029}d\u{1}e\r\tf")),
        "verified",
    ));
    assert_eq!(
        text(&r),
        format!("{fixed}\nerror: RuntimeError at Running: a b c def\ncleanup: verified")
    );
    // Over 1 KiB: cut with the marker.
    let long = text(&present(&failed(
        error(json!("é".repeat(5000))),
        "verified",
    )));
    let line = long.lines().nth(1).unwrap();
    let cut = line
        .strip_prefix("error: RuntimeError at Running: ")
        .unwrap();
    assert_eq!(cut.chars().count(), tools::TEXT_CHARS);
    assert!(cut.ends_with(tools::TRUNCATED));
    // Where the Gateway overrides the core's verdict, the first line is the Gateway's and the rest the core's.
    let run = json!({"status": "completed", "cleanup": "verified",
            "error": {"code": "RuntimeError", "stage": "Running", "message": "m"}});
    for code in [
        Code::CleanupFailed,
        Code::VerificationFailed,
        Code::ResourceLimitExceeded,
    ] {
        let r = failure(code, run.clone(), None, false);
        assert_eq!(
            text(&r),
            format!(
                "{}\nerror: RuntimeError at Running: m\ncleanup: verified",
                result::message(code)
            )
        );
    }
    // structuredContent keeps the core's message exactly, and carries the text's first line as `message`.
    let raw = "x\ny\u{1}";
    let r = present(&failed(error(json!(raw)), "verified"));
    let structured = r.structured_content.as_ref().unwrap();
    assert_eq!(structured["codemode"]["run"]["error"]["message"], raw);
    assert_eq!(structured["codemode"]["message"], fixed);
    assert_eq!(structured["codemode"]["error"], "RuntimeError");
    assert_eq!(r.is_error, Some(true));
    assert!(r.meta.as_ref().unwrap().contains_key(ORIGIN_KEY));
    // A Gateway-owned result with no run object keeps its fixed text, and a completed run is unchanged.
    assert_eq!(
        text(&gateway(Code::Busy, false)),
        result::message(Code::Busy)
    );
    let done = json!({"run_id": "0123456789abcdef0123456789abcdef", "status": "completed",
            "output": {"value": 2, "content": []}, "cleanup": "verified", "calls": []});
    let r = present(&done);
    assert_eq!(r.is_error, None);
    assert_eq!(text(&r), r#"{"value":2}"#);
}

/// A core result of `status` whose calls are `calls`, numbered from 1.
fn execution_of(status: &str, output: Value, error: Value, calls: &[Value]) -> Value {
    let calls: Vec<Value> = (1..)
        .zip(calls)
        .map(|(id, call)| {
            let mut call = call.clone();
            call["call_id"] = json!(id);
            call
        })
        .collect();
    json!({"run_id": "0123456789abcdef0123456789abcdef", "status": status, "output": output, "error": error,
        "cleanup": "verified", "calls": calls})
}

/// The ledger of `calls` with the given `tool_sends`, numbered from 1.
fn ledger_of(sends: &[u64]) -> BTreeMap<u64, Value> {
    (1..)
        .zip(sends)
        .map(|(id, sends)| {
            let entry = json!({"route": "tool", "server_id": "synth", "tool_id": "echo", "metadata_sends": 0,
                "tool_sends": sends});
            (id, entry)
        })
        .collect()
}

fn text_of(r: &CallToolResult) -> String {
    let blocks = serde_json::to_value(&r.content).unwrap();
    assert_eq!(blocks.as_array().unwrap().len(), 1, "one block");
    blocks[0]["text"].as_str().unwrap().to_owned()
}

const CHECK: &str = "Calls with tool_sends 1 ran or may have run: check them before you run again.";
const REFUSED_TEXT: &str = "A tool call was refused: the tool is unknown or not allowed. Find the allowed tools with tools.search(query).";

fn refused_call() -> Value {
    json!({"state": "not_dispatched", "error": {"code": "AuthorizationDenied", "stage": "Running", "message": "m"}})
}

/// short-tool-text S3: a run whose calls all returned a result shows its value alone; the ledger goes to `_meta`.
#[test]
fn good_run_hides_the_ledger() {
    let received = json!({"state": "response_received"});
    let reply = json!({"content": [{"type": "text", "text": "no"}], "isError": true});
    for (calls, sends) in [(vec![], vec![]), (vec![received; 3], vec![1, 1, 1])] {
        let output = json!({"value": reply, "content": []});
        let execution = execution_of("completed", output, Value::Null, &calls);
        for cleanup in ["verified", "deferred"] {
            let mut execution = execution.clone();
            execution["cleanup"] = json!(cleanup);
            let ledger = ledger_of(&sends);
            let r = present(&execution, &ledger, false, &json!(1));
            assert_eq!(r.is_error, None);
            assert_eq!(r.structured_content, Some(json!({"value": reply})));
            assert_eq!(text_of(&r), json!({"value": reply}).to_string());
            assert_eq!(
                json!(r.meta),
                json!({ORIGIN_KEY: "gateway", result::RUN_KEY: run_object(&execution, &ledger)})
            );
        }
    }
}

/// short-tool-text S3, S4: a refused, failed or unknown call keeps the ledger visible, with a message only for a
/// refused call or an outcome that is not known.
#[test]
fn problem_runs_keep_the_ledger() {
    let unknown = json!({"state": "outcome_unknown"});
    let cancelled = json!({"state": "cancel_requested"});
    let rpc = json!({"state": "response_received", "rpc_error_code": -32000});
    let failed = json!({"state": "response_received", "error": {"code": "ProtocolError"}});
    let both = format!("{REFUSED_TEXT} {CHECK}");
    let rows: [(&[Value], Option<&str>); 6] = [
        (&[refused_call()], Some(REFUSED_TEXT)),
        (&[rpc], None),
        (&[failed], None),
        (std::slice::from_ref(&unknown), Some(CHECK)),
        (&[cancelled], Some(CHECK)),
        (&[refused_call(), unknown.clone()], Some(&both)),
    ];
    for (calls, message) in rows {
        let output = json!({"value": 1, "content": []});
        let execution = execution_of("completed", output, Value::Null, calls);
        let ledger = ledger_of(&[1, 1]);
        let r = present(&execution, &ledger, false, &json!(1));
        let mut want = json!({"value": 1, "codemode": {"run": run_object(&execution, &ledger)}});
        if let Some(message) = message {
            want["codemode"]["message"] = json!(message);
        }
        assert_eq!(r.is_error, None);
        assert_eq!(text_of(&r), want.to_string(), "{calls:?}");
        assert_eq!(r.structured_content, Some(want), "{calls:?}");
        assert_eq!(json!(r.meta), json!({ORIGIN_KEY: "gateway"}));
    }
}

/// short-tool-text S4: the first row that applies, else the code's message, then the closing sentence after a failed
/// run that sent a tool call; the failure text's first line is that message.
#[test]
fn failure_messages_follow_the_table() {
    let error = |code: &str, limit: Option<&str>, message: &str| {
        let mut error = json!({"code": code, "stage": "Running", "message": message});
        if let Some(kind) = limit {
            error["limit"] = json!({"kind": kind, "observed": 1});
        }
        error
    };
    let check = |r: CallToolResult, want: &str| {
        let structured = r.structured_content.as_ref().unwrap();
        assert_eq!(structured["codemode"]["message"], want);
        assert_eq!(text_of(&r).lines().next(), Some(want));
        assert_eq!(r.is_error, Some(true));
    };
    let timeout =
        "The run passed timeout_seconds (default 120, at most 3600) and its result is lost.";
    let calls_spent =
        "The run stopped at its 129th tool call (at most 128 a run): do the rest in a new run.";
    let too_large = "The result is over the 1 MiB limit and is lost. Return less: your answer and a short sample.";
    let replies = "The replies to this run's calls passed the run's limit together and the run stopped. Fetch less in one run.";
    let timers = "There are no timers in a run: use await tools.wait(ms).";
    let limited = result::message(Code::ResourceLimitExceeded);
    let runtime = result::message(Code::RuntimeError);
    let rows = [
        ("timed_out", Value::Null, timeout),
        (
            "failed",
            error("ResourceLimitExceeded", Some("tool_calls"), ""),
            calls_spent,
        ),
        (
            "failed",
            error("ResourceLimitExceeded", Some("worker_result_bytes"), ""),
            too_large,
        ),
        (
            "failed",
            error("ResourceLimitExceeded", Some("bridge_bytes"), ""),
            replies,
        ),
        (
            "failed",
            error(
                "RuntimeError",
                None,
                "ReferenceError: setTimeout is not defined",
            ),
            timers,
        ),
        ("failed", error("RuntimeError", None, "setInterval"), timers),
        (
            "failed",
            error("RuntimeError", None, "setImmediate"),
            timers,
        ),
        ("failed", error("RuntimeError", None, "boom"), runtime),
        (
            "failed",
            error("ResourceLimitExceeded", Some("heap_bytes"), "setTimeout"),
            limited,
        ),
    ];
    for (status, error, message) in rows {
        // Without a sent call the sentence is left out, with one it follows any message.
        for (calls, sends, closing) in [
            (vec![], vec![], false),
            (vec![json!({"state": "response_received"})], vec![1], true),
        ] {
            let execution = execution_of(status, Value::Null, error.clone(), &calls);
            let r = present(&execution, &ledger_of(&sends), false, &json!(1));
            let want = if closing {
                format!("{message} {CHECK}")
            } else {
                message.to_owned()
            };
            check(r, &want);
        }
    }
    // Two rows at once: the first one. The refused-call row comes last and needs no other.
    for (status, error, message) in [
        ("timed_out", Value::Null, timeout),
        (
            "failed",
            error("ResourceLimitExceeded", Some("tool_calls"), ""),
            calls_spent,
        ),
        ("failed", error("RuntimeError", None, "boom"), REFUSED_TEXT),
    ] {
        let execution = execution_of(status, Value::Null, error, &[refused_call()]);
        check(
            present(&execution, &ledger_of(&[0]), false, &json!(1)),
            message,
        );
    }
    // The Gateway's own limits: the relay's bridge total, and a response over the Host cap.
    let lost_run = lost(
        Code::ResourceLimitExceeded,
        Some(("bridge_bytes", 1)),
        None,
        &ledger_of(&[1]),
        true,
        false,
    );
    check(lost_run, &format!("{replies} {CHECK}"));
    let output = json!({"value": "v".repeat(RESPONSE_CAP), "content": []});
    let execution = execution_of("completed", output, Value::Null, &[]);
    let r = present(&execution, &BTreeMap::new(), false, &json!(1));
    let structured = r.structured_content.as_ref().unwrap();
    assert_eq!(
        structured["codemode"]["limit"]["kind"],
        result::HOST_RESPONSE_BYTES
    );
    assert!(structured.get("value").is_none());
    check(r, too_large);
}

/// short-tool-text S3: `tools.result` blocks go without `structuredContent`; a JSON block follows them only when
/// there is something besides them.
#[test]
fn explicit_content_reaches_the_host() {
    let blocks = json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]);
    let received = json!({"state": "response_received"});
    for (value, call, follows) in [
        (Value::Null, received.clone(), false),
        (json!(3), received, true),
        (Value::Null, refused_call(), true),
    ] {
        let output = json!({"value": value, "content": blocks});
        let execution = execution_of(
            "completed",
            output,
            Value::Null,
            std::slice::from_ref(&call),
        );
        let ledger = ledger_of(&[1]);
        let r = present(&execution, &ledger, false, &json!(1));
        assert_eq!(r.structured_content, None);
        assert_eq!(r.is_error, None);
        let mut want = blocks.as_array().unwrap().clone();
        if follows {
            let mut object = json!({"value": value});
            if call != json!({"state": "response_received"}) {
                object["codemode"] =
                    json!({"run": run_object(&execution, &ledger), "message": REFUSED_TEXT});
            }
            want.push(json!({"type": "text", "text": object.to_string()}));
        }
        assert_eq!(json!(r.content), Value::Array(want), "{value} {call}");
    }
}

/// short-tool-text S5: only a text block equal to its sibling `structuredContent` leaves the value.
#[test]
fn exact_copies_leave_the_value() {
    let copy = |text: &str| json!({"type": "text", "text": text});
    let same = copy(r#"{ "n": 1 }"#);
    let kept = [
        copy(r#"{"n":2}"#),
        copy("not JSON"),
        json!({"type": "text", "text": "{\"n\":1}", "annotations": {}}),
        json!({"type": "resource", "text": "{\"n\":1}"}),
    ];
    let mut blocks = vec![same.clone()];
    blocks.extend(kept.clone());
    blocks.push(same.clone());
    let reply = |content: Value, structured: Value| json!({"content": content, "structuredContent": structured, "isError": false});
    let inner = reply(json!([copy("[1]")]), json!([1]));
    let value = json!({
        "list": [reply(json!(blocks), json!({"n": 1}))],
        // The outer copy holds the sibling as the script returned it, its own inner copy included.
        "nested": reply(json!([copy(&inner.to_string())]), inner.clone()),
        "null": reply(json!([copy("null")]), Value::Null),
        "float": reply(json!([copy("1.0")]), json!(1)),
        "alone": {"content": [same.clone()]},
    });
    let want = json!({
        "list": [reply(json!(kept), json!({"n": 1}))],
        "nested": reply(json!([]), reply(json!([]), json!([1]))),
        "null": reply(json!([copy("null")]), Value::Null),
        "float": reply(json!([copy("1.0")]), json!(1)),
        "alone": {"content": [same]},
    });
    for content in [json!([]), json!([copy("block")])] {
        let explicit = content != json!([]);
        let output = json!({"value": value, "content": content});
        let execution = execution_of("completed", output, Value::Null, &[]);
        let r = present(&execution, &BTreeMap::new(), false, &json!(1));
        let shown = if explicit {
            let block = json!(r.content)[1]["text"].as_str().unwrap().to_owned();
            serde_json::from_str::<Value>(&block).unwrap()
        } else {
            r.structured_content.unwrap()
        };
        assert_eq!(shown, json!({"value": want}));
    }
    // The number check. `structuredContent` is what the text itself parses to, so a parse sees no difference.
    let leaves = [
        // Shortest forms as JavaScript and Python print them.
        "0.1",
        "0.30000000000000004",
        "0.9149486631096431",
        "100000000000000000000",
        "1e+21",
        "1e-7",
        "1e-07",
        "1e+16",
        "1.0",
        "1.7976931348623157e+308",
        // %.17g, a signed exponent with leading zeros, trailing zeros, subnormals, 2^53, -0.
        "0.10000000000000001",
        "0.29999999999999999",
        "1.5E+007",
        "1.5000000000000000000000",
        "5e-324",
        "4.9406564584124654e-324",
        "9007199254740992",
        "10000000000000000000000",
        "-0",
        "-0.0",
        // Numbers inside strings are not read.
        r#"{"s":"0.1000000000000000001 \" 0.1000000000000000001","n":1}"#,
    ];
    let stays = [
        "0.1000000000000000001",
        // 17 digits that read back to 1.0 without being its rounding.
        "1.0000000000000001",
        "9007199254740993",
        "18446744073709551615",
        "18446744073709551617",
        r#"{"s":"\"","n":0.1000000000000000001}"#,
        r#"{"s":"\\","n":0.1000000000000000001}"#,
        r#"{"n":1,"n":2}"#,
    ];
    let cases = leaves.map(|t| (t, true)).into_iter();
    for (text, leaves) in cases.chain(stays.map(|t| (t, false))) {
        let structured: Value = serde_json::from_str(text).unwrap();
        let mut value = reply(json!([copy(text)]), structured);
        drop_copies(&mut value);
        assert_eq!(value["content"] == json!([]), leaves, "{text}");
    }
}

/// The work deadline governs preparation: a prepared result found past it is a Timeout that keeps the received
/// state, unless a tools change or a cap trip (which rank above it) already applies.
#[tokio::test(start_paused = true)]
async fn a_result_prepared_past_the_work_deadline_is_a_timeout_that_keeps_the_receipt() {
    let owner =
        crate::guard::SynthState::new().begin_request(Instant::now() + Duration::from_secs(5));
    assert!(!owner.expired());
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(owner.expired());
    for (tool, key) in [(true, "error"), (false, "result")] {
        let outcome = timeout_outcome(tool);
        assert_eq!(outcome["status"], json!(RESPONSE_RECEIVED));
        assert!(
            outcome.get(key).is_some() && outcome.to_string().contains("Timeout"),
            "{outcome}"
        );
    }
    owner.list_changed.store(true, Ordering::SeqCst);
    assert!(!owner.expired(), "a tools change outranks the work timeout");
}

#[test]
fn only_a_received_result_the_gateway_did_not_classify_can_be_replaced() {
    let received = |body: Value| json!({"status": RESPONSE_RECEIVED, "result": body});
    let classified = received(json!({"_meta": {ORIGIN_KEY: "gateway"}}));
    let refused = json!({"status": RESPONSE_RECEIVED, "error": {"code": "Timeout"}});
    assert_eq!(
        [
            replaceable(&received(json!({"content": []}))),
            replaceable(&classified),
            replaceable(&refused),
            replaceable(&json!({"status": NOT_DISPATCHED})),
        ],
        [true, false, false, false]
    );
}

#[tokio::test]
async fn a_trip_frame_keeps_the_received_state_and_names_the_classified_code() {
    let owner = crate::guard::SynthState::new()
        .begin_request(Instant::now() + Duration::from_secs(60))
        .budget()
        .clone();
    for (tool, key) in [(true, "error"), (false, "result")] {
        let alt = Alt {
            tool,
            owner: owner.clone(),
            binding: Vec::new(),
            restart: None,
        };
        let outcome = alt.outcome(crate::guard::Trip::MetadataChanged);
        assert_eq!(outcome["status"], json!(RESPONSE_RECEIVED));
        assert!(outcome.get(key).is_some(), "{tool}: {outcome}");
        assert!(
            outcome.to_string().contains("MetadataChanged"),
            "{tool}: {outcome}"
        );
    }
}

/// A child whose exit observation fails; it counts the kills that reach it.
struct Unobservable(Arc<std::sync::atomic::AtomicU32>);

impl Supervised for Unobservable {
    async fn wait(&mut self) -> bool {
        false
    }

    fn start_kill(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A child whose exit observation unwinds (as a tokio wait can panic); it counts the kills that reach it.
struct Unwinding(Arc<std::sync::atomic::AtomicU32>);

impl Supervised for Unwinding {
    async fn wait(&mut self) -> bool {
        panic!("synthetic wait panic")
    }

    fn start_kill(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Review RR2-C4, RR3: after a failed exit observation, a returned failure or an unwind, the observer keeps the
/// child, reports no exit, does not kill for that alone, and a later termination request still reaches it.
#[tokio::test]
async fn termination_reaches_the_child_after_a_failed_observation() {
    let kills = Arc::new(std::sync::atomic::AtomicU32::new(0));
    failed_observation(Unobservable(kills.clone()), &kills).await;
    let kills = Arc::new(std::sync::atomic::AtomicU32::new(0));
    failed_observation(Unwinding(kills.clone()), &kills).await;
}

async fn failed_observation(
    child: impl Supervised + 'static,
    kills: &std::sync::atomic::AtomicU32,
) {
    let request = Arc::new(Notify::new());
    let (exited, exit) = oneshot::channel();
    tokio::spawn(supervise(child, request.clone(), exited));
    assert_eq!(exit.await, Ok(false));
    assert_eq!(
        kills.load(Ordering::SeqCst),
        0,
        "no kill for a failed observation alone"
    );
    request.notify_one();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(kills.load(Ordering::SeqCst), 1);
}

pub(super) fn core_downstream(job: Arc<dyn crate::job::JobProvider + Send + Sync>) -> Downstream {
    use crate::settings::Mode;
    Downstream::new(
        Registration::default(),
        Principal { mode: Mode::H },
        job,
        crate::downstream::Launch::Pipes(Box::new(
            |_: &str| Err(io::ErrorKind::Unsupported.into()),
        )),
    )
}

/// The caller's mapping of `CoreLaunch::start`: Job and resume failures are `Job`, anything else and an occupied
/// slot are `Failed`.
fn start_kind(launch: &CoreLaunch, downstream: &Downstream) -> &'static str {
    match launch.start(downstream) {
        Ok(_) => "started",
        Err(StartError::Job) => "job",
        Err(StartError::Failed) => "failed",
        Err(StartError::Refused) => "refused",
    }
}

/// AC-4, core caller: a failed start maps as before, the unreaped child stays in the core slot (membership
/// classified by whether the Job check passed), every later core start is refused before creation with
/// `Failed` (VerificationFailed), another observation or termination failure and a reap that times out leave it in
/// place, a caught unwind deposits it, and only a real termination observed signaled empties the slot.
#[test]
fn the_core_caller_keeps_an_unreaped_start_failure_in_its_slot() {
    use crate::job::{FakeJob, UncontainedJob};
    use crate::spawn::testing::{Fake, Observe, fixture, install};
    use crate::spawn::{Kind, occupied, reap};
    use std::rc::Rc;

    // The first Worker's slot, the one `CoreLaunch::start` takes.
    let core = Kind::Core(crate::spawn::Slot::new(0).expect("a slot"));
    let root = fixture("run-core-slot", "codemode.exe");
    let launch = CoreLaunch::Exe(root.to_path_buf());
    let (held, uncontained) = (
        core_downstream(Arc::new(FakeJob(Ok(())))),
        core_downstream(Arc::new(UncontainedJob)),
    );
    let reap_for_real = || {
        reap(Duration::from_secs(5));
        assert_eq!(
            occupied(core),
            None,
            "only a real termination observed signaled empties the slot"
        );
    };

    // A refused check whose exit is not observed: Job, the child in its slot, not proven.
    let fake = Rc::new(Fake::new(Observe::Never));
    let installed = install(fake.clone());
    assert_eq!(start_kind(&launch, &uncontained), "job");
    assert_eq!(occupied(core), Some(false));
    // Later starts are refused before anything is created, even with a Job that would hold the child.
    let wraps = fake.wraps();
    assert_eq!(start_kind(&launch, &held), "failed");
    assert_eq!(start_kind(&launch, &uncontained), "failed");
    assert_eq!(fake.wraps(), wraps, "nothing was created");
    // Another failed observation and a reap that times out leave it in place.
    reap(Duration::from_millis(50));
    reap(Duration::from_millis(50));
    assert_eq!(occupied(core), Some(false));
    drop(installed);
    reap_for_real();

    // A failure of the wrapper step before the check: not proven, mapped to Failed.
    let fake = Rc::new(Fake {
        fail_wrap: true,
        ..Fake::new(Observe::Never)
    });
    let installed = install(fake.clone());
    assert_eq!(start_kind(&launch, &held), "failed");
    assert_eq!(occupied(core), Some(false));
    drop(installed);
    reap_for_real();

    // A failed resume after a passing check: Job, membership proven.
    let fake = Rc::new(Fake {
        fail_resume: true,
        ..Fake::new(Observe::Never)
    });
    let installed = install(fake.clone());
    assert_eq!(start_kind(&launch, &held), "job");
    assert_eq!(occupied(core), Some(true));
    drop(installed);
    reap_for_real();

    // A caught unwind deposits the child too.
    let fake = Rc::new(Fake::new(Observe::Never));
    fake.panic_resume
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let installed = install(fake.clone());
    let caught =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| start_kind(&launch, &held)));
    assert!(caught.is_err());
    assert_eq!((fake.terminates(), occupied(core)), (1, Some(true)));
    drop(installed);
    reap_for_real();
}

/// `containers` arrays nested around one scalar.
fn nested(containers: usize) -> Value {
    (0..containers).fold(json!(0), |v, _| Value::Array(vec![v]))
}

/// Releases a value without recursion: dropping a deeply nested `Value` recurses once per level.
fn dismantle(v: Value) {
    let mut stack = vec![v];
    while let Some(mut value) = stack.pop() {
        match &mut value {
            Value::Array(items) => stack.append(items),
            Value::Object(members) => {
                stack.extend(std::mem::take(members).into_iter().map(|(_, c)| c));
            }
            _ => {}
        }
    }
}

/// R2 (L1): the validator is a pure mirror of the core's `tool_result` parser over raw JSON, unknown top-level
/// member included (rmcp's typed result cannot produce one on the integration path).
#[test]
fn the_result_validator_mirrors_the_core_parser() {
    let ok = [
        json!({"content": []}),
        json!({"content": [{"type": "text", "text": "t"}], "structuredContent": null, "isError": false, "_meta": {}}),
        json!({"content": [{"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "audio", "data": "QQ==", "mimeType": "audio/wav"}]}),
        json!({"content": [], "structuredContent": nested(28)}),
    ];
    for v in &ok {
        assert!(carriable_result(v), "{v}");
    }
    let bad = [
        json!([]),
        json!({}),
        json!({"content": [], "extra": 1}),
        json!({"content": [], "resultType": "complete"}),
        json!({"content": {}}),
        json!({"content": [], "isError": "no"}),
        json!({"content": [], "_meta": []}),
        json!({"content": [{"type": "image", "data": "not base64!", "mimeType": "image/png"}]}),
        json!({"content": [{"type": "audio", "data": "AAA", "mimeType": "audio/wav"}]}),
        json!({"content": [{"type": "resource", "resource": {"uri": "u", "text": "t", "blob": "b"}}]}),
        json!({"content": [{"type": "unknown"}]}),
    ];
    for v in &bad {
        assert!(!carriable_result(v), "{v}");
    }
}

/// R2 (L1): the bound is 29 containers with the result object as 1; the walk is iterative, so a nesting far past
/// the stack's reach is only refused. The core side is `result_depth_boundary_matches_the_gateway_validator`.
#[test]
fn the_result_validator_bounds_depth_at_29() {
    // Built by hand: `json!` serializes its operands recursively.
    let at = |containers| {
        let mut o = Map::new();
        o.insert("content".into(), json!([]));
        o.insert("structuredContent".into(), nested(containers));
        Value::Object(o)
    };
    assert!(carriable_result(&at(28)), "depth 29");
    assert!(!carriable_result(&at(29)), "depth 30");
    // Far past any recursion limit; evaluated and released iteratively before asserting, so a failure cannot
    // drop it recursively.
    let deepest = at(100_000);
    let carried = carriable_result(&deepest);
    dismantle(deepest);
    assert!(!carried);
    let wide: Vec<Value> = (0..1000).map(|_| nested(5)).collect();
    assert!(carriable_result(
        &json!({"content": [], "structuredContent": wide})
    ));
}

/// R2 (L1): the walk counts containers only (scalars, empty, mixed and wide shapes).
#[test]
fn the_depth_walk_counts_containers_only() {
    let arr = |v: Value| Value::Array(vec![v]);
    let obj = |v: Value| Value::Object(Map::from_iter([("k".to_string(), v)]));
    for s in [json!(null), json!(true), json!(1), json!("s")] {
        assert!(within_depth(&s, 0), "a scalar is no container");
        assert!(
            within_depth(&arr(s.clone()), 1),
            "a scalar leaf adds no depth"
        );
        assert!(!within_depth(&arr(s), 0));
    }
    for e in [json!([]), json!({})] {
        assert!(within_depth(&e, 1) && !within_depth(&e, 0));
        assert!(within_depth(&arr(e.clone()), 2) && !within_depth(&arr(e), 1));
    }
    let mixed = obj(arr(obj(json!("leaf"))));
    assert!(within_depth(&mixed, 3) && !within_depth(&mixed, 2));
    // Only the deepest sibling decides, wherever it sits (first, middle, last), in arrays and in objects.
    for at in [0, 4, 9] {
        let shape = |deepest: usize, object: bool| {
            let child = |i: usize| nested(if i == at { deepest } else { 1 });
            if object {
                Value::Object((0..10).map(|i| (format!("m{i}"), child(i))).collect())
            } else {
                Value::Array((0..10).map(child).collect())
            }
        };
        for object in [false, true] {
            assert!(
                within_depth(&shape(2, object), 3),
                "at {at}, object {object}"
            );
            assert!(
                !within_depth(&shape(3, object), 3),
                "at {at}, object {object}"
            );
        }
    }
}

/// A stdio entry `id` with `allow` as given (None: omitted).
fn entry(id: &str, allow: Option<&[String]>) -> crate::settings::ServerEntry {
    crate::settings::ServerEntry {
        id: id.to_owned(),
        transport: crate::settings::Transport::Stdio {
            command: id.to_owned(),
            args: Vec::new(),
            env: Vec::new(),
        },
        allow: allow.map(|a| a.iter().cloned().collect()),
        unresolved: false,
        keep_alive: false,
        parallel: true,
    }
}

/// S8, S16: the explicit pairs in server-ID order, then one `*` pair per server whose `allow` is omitted (whatever
/// it lists: the registration alone decides), then the two reserved pairs; within the core's 4,098 at the S1 limit.
#[test]
fn announce_uses_pairs_then_wildcards() {
    use crate::settings::Registry;
    let names = |n: &[&str]| -> Vec<String> { n.iter().map(|s| (*s).to_owned()).collect() };
    let pair = |s: &str, t: &str| (s.to_owned(), t.to_owned());
    let registration = Registration::from(Registry::new(vec![
        entry("zulu", None),
        entry("bravo", Some(&names(&["y", "x"]))),
        entry("none", Some(&[])),
        entry("alpha", None),
        entry("echo", Some(&names(&["t"]))),
    ]));
    assert_eq!(
        announced(&registration),
        [
            pair("bravo", "x"),
            pair("bravo", "y"),
            pair("echo", "t"),
            pair("alpha", "*"),
            pair("zulu", "*"),
            pair(RESERVED_ID, SEARCH_TOOLS),
            pair(RESERVED_ID, GET_TOOL_DEFINITION),
        ]
    );
    // server-scale S7: the most S1 admits, 64 servers with 64 entries each, is 4,098 pairs with the reserved ones.
    let pairs = announced(&largest());
    assert_eq!(pairs.len(), 4098);
    assert_eq!(pairs[4095].0, format!("{:0>32}", 63));
}

/// server-scale S1, S7: 64 servers with 32-byte IDs, each allowing 64 names that take 32 bytes once escaped: more
/// than any valid settings file of 64 KiB yields.
fn largest() -> Registration {
    Registration::from(crate::settings::Registry::new(
        (0..64)
            .map(|s| {
                let names: Vec<String> = (0..64)
                    .map(|t| format!("{}{t:02}", "\"".repeat(15)))
                    .collect();
                entry(&format!("{s:0>32}"), Some(&names))
            })
            .collect(),
    ))
}

/// server-scale S7: the frame that carries the largest announcement (`open` since relay 3) fits the cap it shares with
/// `run`, and would still fit it beside 1 MiB of code and input.
#[test]
fn the_largest_announcement_fits_the_run_frame() {
    let pairs: Vec<Value> = announced(&largest())
        .iter()
        .map(|(s, t)| json!({"server_id": s, "tool_id": t}))
        .collect();
    let open =
        seam::frame(&json!({"type": "open", "relay_version": RELAY_VERSION, "announced": pairs}));
    assert!(
        open.len() - 4 < 400 * 1024,
        "the announcement stays under 400 KiB: {}",
        open.len()
    );
    assert!(open.len() - 4 + 1024 * 1024 <= MAX_RUN_FRAME);
}

#[test]
fn hello_and_core_frames() {
    let decoded = seam::decoded;
    assert_eq!(
        decoded(br#"{"type":"hello","relay_version":3,"ipc_version":2}"#),
        Some(("hello", Some(2), None))
    );
    for bad in [
        &br#"{"type":"hello","ipc_version":2}"#[..],
        br#"{"type":"hello","relay_version":4,"ipc_version":2}"#,
        br#"{"type":"hello","relay_version":2,"ipc_version":2}"#,
        br#"{"type":"hello","relay_version":"3","ipc_version":2}"#,
        br#"{"type":"hello","relay_version":3,"ipc_version":2,"x":1}"#,
        br#"{"type":"hello","relay_version":3,"relay_version":3,"ipc_version":2}"#,
        br#"{"type":"ready","x":1}"#,
        br#"{"type":"started"}"#,
        br#"{"type":"started","run":-1}"#,
        br#"{"type":"started","run":"0"}"#,
        br#"{"type":"started","run":0,"x":1}"#,
        br#"{"type":"tool_call","run":0,"call_id":0,"server_id":"s","tool_id":"t","arguments":[]}"#,
        br#"{"type":"tool_call","call_id":0,"server_id":"s","tool_id":"t","arguments":{}}"#,
        br#"{"type":"closing","reason":"bored"}"#,
        br#"{"type":"ended","cleanup":"verified"}"#,
        br#"{"type":"ended","cleanup":"deferred","error":null}"#,
        br#"{"type":"open","relay_version":3,"announced":[]}"#,
        b"x",
    ] {
        assert_eq!(decoded(bad), None, "{}", String::from_utf8_lossy(bad));
    }
    assert_eq!(decoded(br#"{"type":"ready"}"#), Some(("ready", None, None)));
    assert_eq!(
        decoded(br#"{"type":"started","run":7}"#),
        Some(("started", Some(7), None))
    );
    assert_eq!(
            decoded(
                br#"{"type":"tool_call","run":1,"call_id":0,"server_id":"s","tool_id":"t","arguments":{}}"#
            ),
            Some(("tool_call", Some(1), None))
        );
    assert_eq!(
        decoded(br#"{"type":"closing","reason":"idle"}"#),
        Some(("closing", None, None))
    );
    assert_eq!(
        decoded(br#"{"type":"ended","cleanup":"verified","error":null}"#),
        Some(("ended", None, None))
    );
    assert_eq!(
            decoded(
                br#"{"type":"ended","cleanup":"unknown","error":{"code":"MissingCapability","stage":"Probed","message":"m"}}"#
            ),
            Some(("ended", None, Some(Code::MissingCapability)))
        );
    assert_eq!(
        decoded(br#"{"type":"ended","cleanup":"maybe","error":null}"#),
        None
    );
    let result = r#"{"type":"result","run":2,"execution":{"run_id":"r","status":"rejected","output":null,"error":{"code":"InvalidRequest","stage":"Validated","message":"m","limit":{"kind":"code_bytes","observed":65537}},"cleanup":"deferred","calls":[]}}"#;
    assert_eq!(decoded(result.as_bytes()), Some(("result", Some(2), None)));
    for (from, to) in [
        ("\"calls\":[]", "\"calls\":[],\"x\":0"),
        ("\"run\":2,", ""),
        // Only a core that keeps one Worker per run can say so (long-parallel-runs S5).
        ("deferred", "verified"),
        ("deferred", "maybe"),
    ] {
        assert_eq!(decoded(result.replace(from, to).as_bytes()), None, "{to}");
    }
}
// ---------------------------------------------------------------------------------------------------------
// B2 R1 controls. A scripted in-memory recipient and the production guard and SDK, with the test-only holds of
// the guard state; nothing here decides an outcome.
// ---------------------------------------------------------------------------------------------------------

use std::sync::atomic::AtomicUsize;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};

use crate::downstream::{Launch, Pipes};
use crate::guard::{
    OP_KEY, REQUEST_MESSAGES, REQUEST_RECEIVE_CAP, SCOPE_KEY, SynthClose, SynthState, Work,
    spawn_synth_guard,
};
use crate::job::FakeJob;
use crate::settings::Mode;

const ALL: usize = usize::MAX;

#[derive(Default)]
struct Taken {
    script: VecDeque<usize>,
    bytes: Vec<u8>,
    waker: Option<Waker>,
}

/// A synth-side adapter that takes what each nonempty poll is scripted to take (nothing scripted: pending).
#[derive(Clone, Default)]
struct Script(Arc<Mutex<Taken>>);

impl Script {
    fn push(&self, take: &[usize]) {
        let mut t = self.0.lock().unwrap();
        t.script.extend(take.iter().copied());
        if let Some(w) = t.waker.take() {
            w.wake();
        }
    }

    fn written(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap().bytes.clone();
        let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
        lines.pop();
        lines
            .into_iter()
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect()
    }

    fn len(&self) -> usize {
        self.0.lock().unwrap().bytes.len()
    }
}

impl AsyncWrite for Script {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut t = self.0.lock().unwrap();
        match t.script.pop_front() {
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
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn call_json(serial: u64, op: u64, id: u64) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "echo", "arguments": {"message": "synthetic"},
                "_meta": {SCOPE_KEY: serial, OP_KEY: op}}}))
    .unwrap();
    bytes.push(b'\n');
    bytes
}

fn echo() -> Work {
    Work::Call {
        name: "echo".to_owned(),
        arguments: json!({"message": "synthetic"}),
    }
}

async fn quiet() {
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// B2-R1-F5. The real `RunCtl::stop`, with no test-side revoke, abandon or other signal and with the run's own
/// watcher absent, must reach a blocked writer by itself while the owner is held open: a queued line is
/// withheld, a pending-only line is discarded with its reservation released, a positive prefix closes the
/// connection as a stalled write, and a fully handed-off call's owed cancel is written. The owner's deadline
/// does not move. Expected on the unchanged draft: the stop reaches only the owner's own notify, which the
/// blocked writer does not wait on, so pending-only keeps its reservation, the prefix keeps the connection
/// open and the full handoff writes no cancel.
#[tokio::test(start_paused = true)]
async fn controls_r1_f5_the_real_run_stop_wakes_a_blocked_writer() {
    for reach in ["queued", "pending", "prefix", "full"] {
        let state = SynthState::for_policy(true, Principal { mode: Mode::G });
        let adapter = Script::default();
        let (_synth_out, from_synth) = duplex(1 << 20);
        let mut pipes = spawn_synth_guard(state.clone(), from_synth, adapter.clone());
        let far = Instant::now() + Duration::from_secs(60);
        let blocker = state.begin_request(far);
        let owner = state.begin_request(far);
        let ctl = RunCtl::default();
        ctl.order.set(owner.order.clone()).unwrap();
        ctl.owner.set(owner.budget().clone()).unwrap();
        let deadline = owner.deadline();

        let id = if reach == "queued" { 2 } else { 1 };
        if reach == "queued" {
            let (_, op) = state.issue(&blocker, echo(), state.generation()).unwrap();
            pipes
                .rmcp_output
                .write_all(&call_json(blocker.serial(), op, 1))
                .await
                .unwrap();
            quiet().await;
        }
        match reach {
            "prefix" => adapter.push(&[5]),
            "full" => adapter.push(&[ALL, ALL]),
            _ => {}
        }
        let (receipt, op) = state.issue(&owner, echo(), state.generation()).unwrap();
        pipes
            .rmcp_output
            .write_all(&call_json(owner.serial(), op, id))
            .await
            .unwrap();
        quiet().await;
        let before = adapter.len();

        ctl.stop(Stop::User);
        quiet().await;

        assert_eq!(owner.deadline(), deadline, "{reach}: no deadline reset");
        assert!(!owner.owner_live(), "{reach}: the run's scope is stopped");
        match reach {
            "queued" => {
                assert_eq!(adapter.len(), 0, "{reach}: nothing was ever handed off");
                state.end_request(&blocker);
                quiet().await;
                assert_eq!(adapter.len(), 0, "{reach}: the stopped line is withheld");
                assert_eq!(receipt.state(), NOT_DISPATCHED, "{reach}");
                assert_eq!(state.closed(), None, "{reach}");
            }
            "pending" => {
                assert_eq!(state.closed(), None, "{reach}");
                assert_eq!(state.owed_cancel(&owner), None, "{reach}");
                assert_eq!(owner.room(), REQUEST_MESSAGES - 1, "{reach}: released");
            }
            "prefix" => {
                assert_eq!(
                    state.closed(),
                    Some(SynthClose::WriteStalled),
                    "{reach}: closed at the stop, not at a deadline"
                );
                assert_eq!(adapter.len(), before, "{reach}: nothing follows the prefix");
            }
            _ => {
                let written = adapter.written();
                assert_eq!(written.len(), 2, "{reach}: the call and its owed cancel");
                assert_eq!(written[1]["method"], "notifications/cancelled", "{reach}");
                assert_eq!(written[1]["params"]["requestId"], json!(1), "{reach}");
                assert_eq!(state.closed(), None, "{reach}");
            }
        }
    }
}

// ------------------------------------------------------------------------------- recipient and downstream

/// What the scripted recipient writes for a tools/call it receives.
pub(super) type OnCall = Box<dyn Fn(&Value) -> Vec<String> + Send + Sync>;

/// The longest line the scripted recipient may write: the receive cap and a small margin.
const RECIPIENT_LINE_MAX: usize = REQUEST_RECEIVE_CAP as usize + 64 * 1024;

pub(super) struct Recipient {
    pub(super) calls: Arc<AtomicUsize>,
    /// tools/list requests the recipient has received.
    pub(super) lists: Arc<AtomicUsize>,
    /// server/discover and initialize requests the recipient has received: its own view of the negotiation.
    pub(super) discovers: Arc<AtomicUsize>,
    pub(super) initializes: Arc<AtomicUsize>,
    /// Bounded: a test injects only a few fixed lines.
    pub(super) inject: mpsc::Sender<String>,
    /// notifications/cancelled lines the recipient has received.
    pub(super) cancels: Arc<AtomicUsize>,
    task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl Recipient {
    /// server-scale S5: the collection step at serve start listed once on its own connection, which it then
    /// stopped; the counts start again from zero for what the test itself causes.
    pub(super) fn after_collection(&self) {
        assert_eq!(
            self.lists.load(Ordering::SeqCst),
            1,
            "the collection step listed once"
        );
        for n in [
            &self.calls,
            &self.lists,
            &self.discovers,
            &self.initializes,
            &self.cancels,
        ] {
            n.store(0, Ordering::SeqCst);
        }
    }

    /// Ends the injection side and observes the recipient task settle within a bound; a task that does not is
    /// aborted (cleanup) and the test fails. Call it after the downstream's shutdown.
    pub(super) async fn settled(self) {
        drop(self.inject);
        let task = self.task.lock().unwrap().take();
        if let Some(mut task) = task {
            let abort = task.abort_handle();
            match tokio::time::timeout(Duration::from_secs(5), &mut task).await {
                Ok(joined) => joined.expect("the recipient task ended normally"),
                Err(_) => {
                    abort.abort();
                    // Handed back unread, so that a supervisor still reads how the aborted task ended. A
                    // test that has no supervisor simply drops it with the recipient, as before.
                    *self.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
                    panic!("the recipient task did not settle");
                }
            }
        }
    }

    /// Where the launch stores the recipient's task. A pipe cell's supervisor reads that result from here when
    /// the cell ended before [Self::settled] did; nothing else polls it meanwhile.
    pub(super) fn task_source(&self) -> Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> {
        self.task.clone()
    }
}

fn pad_line(size: usize) -> String {
    json!({"jsonrpc": "2.0", "method": "notifications/message",
            "params": {"pad": "p".repeat(size)}})
    .to_string()
}

fn list_changed_line() -> String {
    json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}).to_string()
}

pub(super) fn reply_for(m: &Value, text: usize) -> String {
    json!({"jsonrpc": "2.0", "id": m["id"], "result": {"content": [
            {"type": "text", "text": "r".repeat(text)}]}})
    .to_string()
}

/// A recipient speaking either generation: it hands each tools/call to `on_call` and writes any line a test
/// injects, in order with its own writes. The 2026-07-28 one answers server/discover, has no initialize and
/// marks every result complete (a list also carries its cache fields); the 2025-11-25 one refuses discover and
/// answers initialize. Either way the recipient counts the negotiation messages it itself received.
pub(super) fn recipient_revision(on_call: OnCall, modern: bool) -> (Launch, Recipient) {
    let calls = Arc::new(AtomicUsize::new(0));
    let discovers = Arc::new(AtomicUsize::new(0));
    let initializes = Arc::new(AtomicUsize::new(0));
    let lists = Arc::new(AtomicUsize::new(0));
    let cancels = Arc::new(AtomicUsize::new(0));
    let (inject, rx) = mpsc::channel::<String>(4);
    // Shared by the connections in turn: the collection step's at serve start, then the one a call starts.
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    let task = Arc::new(Mutex::new(None));
    let kept = task.clone();
    let counted = calls.clone();
    let lists_seen = lists.clone();
    let cancels_seen = cancels.clone();
    let (discovers_seen, initializes_seen) = (discovers.clone(), initializes.clone());
    let on_call = Arc::new(on_call);
    let launch = Launch::Pipes(Box::new(move |_: &str| {
        let (ours, theirs) = duplex(4 * 1024 * 1024);
        let inject = rx.clone();
        let (counted, on_call) = (counted.clone(), on_call.clone());
        let cancelled = cancels_seen.clone();
        let listed = lists_seen.clone();
        let (discovered, initialized) = (discovers_seen.clone(), initializes_seen.clone());
        let handle = tokio::spawn(async move {
            let (r, mut w) = split(theirs);
            let mut lines = BufReader::new(r).lines();
            loop {
                let out: Vec<String> = tokio::select! {
                    line = lines.next_line() => {
                        let Ok(Some(line)) = line else { return };
                        let m: Value = serde_json::from_str(&line).unwrap();
                        let id = m["id"].clone();
                        match m["method"].as_str() {
                            Some("server/discover") => {
                                discovered.fetch_add(1, Ordering::SeqCst);
                                if modern {
                                    vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                                        "resultType": "complete",
                                        "supportedVersions": ["2026-07-28", "2025-11-25"],
                                        "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
                                        "_meta": {"io.modelcontextprotocol/serverInfo":
                                            {"name": "scripted", "version": "1"}}}}).to_string()]
                                } else {
                                    vec![json!({"jsonrpc": "2.0", "id": id,
                                        "error": {"code": -32601, "message": "Method not found"}}).to_string()]
                                }
                            }
                            Some("initialize") => {
                                initialized.fetch_add(1, Ordering::SeqCst);
                                vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                                    "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                                    "serverInfo": {"name": "scripted", "version": "1"}}}).to_string()]
                            }
                            Some("tools/list") => {
                                listed.fetch_add(1, Ordering::SeqCst);
                                let mut result = json!({
                                    "tools": [{"name": "echo", "inputSchema": {"type": "object"}}]});
                                if modern {
                                    result["resultType"] = json!("complete");
                                    result["ttlMs"] = json!(0);
                                    result["cacheScope"] = json!("private");
                                }
                                vec![json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()]
                            }
                            Some("tools/call") => {
                                counted.fetch_add(1, Ordering::SeqCst);
                                let lines = on_call(&m);
                                if modern {
                                    lines
                                        .into_iter()
                                        .map(|raw| {
                                            let mut v: Value = serde_json::from_str(&raw).unwrap();
                                            if v.get("result").is_some() {
                                                v["result"]["resultType"] = json!("complete");
                                            }
                                            v.to_string()
                                        })
                                        .collect()
                                } else {
                                    lines
                                }
                            }
                            Some("notifications/cancelled") => {
                                cancelled.fetch_add(1, Ordering::SeqCst);
                                vec![]
                            }
                            _ => vec![],
                        }
                    }
                    Some(raw) = async { inject.lock().await.recv().await } => vec![raw],
                };
                for l in out {
                    assert!(l.len() <= RECIPIENT_LINE_MAX, "an oversized recipient line");
                    let bytes = format!("{l}\n");
                    let write = w.write_all(bytes.as_bytes());
                    if !matches!(
                        tokio::time::timeout(Duration::from_secs(5), write).await,
                        Ok(Ok(()))
                    ) {
                        return;
                    }
                }
            }
        });
        *kept.lock().unwrap() = Some(handle);
        let (r, w) = split(ours);
        Ok::<Pipes, io::Error>((Box::new(r), Box::new(w)))
    }));
    (
        launch,
        Recipient {
            calls,
            lists,
            discovers,
            initializes,
            inject,
            cancels,
            task,
        },
    )
}

/// A legacy recipient over a downstream: [`recipient_revision`] and the downstream of an H session around it.
pub(super) fn downstream_with(on_call: OnCall) -> (Downstream, Recipient) {
    downstream_revision(on_call, false)
}

/// [`downstream_with`] over a recipient of either generation ([`recipient_revision`]).
pub(super) fn downstream_revision(on_call: OnCall, modern: bool) -> (Downstream, Recipient) {
    let (launch, recipient) = recipient_revision(on_call, modern);
    let registration = Registration::listed(&[("synth", &["echo"])]);
    let downstream = Downstream::new(
        registration,
        Principal { mode: Mode::H },
        Arc::new(FakeJob(Ok(()))),
        launch,
    );
    (downstream, recipient)
}

/// Starts the one connection with a list request in its own scope, as a Host session would.
pub(super) async fn warm(ds: &Downstream) {
    let scope = ds.begin(Instant::now() + Duration::from_secs(5));
    scope
        .list_tools(&Target::Server("synth".into()), None)
        .await
        .expect("the warm-up list");
}

pub(super) fn echo_target() -> Target {
    Target::Tool("synth".into(), "echo".into())
}

pub(super) fn echo_params() -> CallToolRequestParams {
    let mut p = CallToolRequestParams::new("echo".to_owned());
    p.arguments = Some(json!({"message": "synthetic"}).as_object().unwrap().clone());
    p
}

/// The two presentations of one call's ending, as H and G produce them, as (code, call_state, limit kind).
fn presented(
    error: &SendError,
    scope: &RequestScope<'_>,
) -> Vec<(&'static str, String, Option<String>, Option<String>)> {
    let mut out = Vec::new();
    for modern in [false, true] {
        let r = result::present_call(Err(error.clone()), modern, &json!(7)).expect("a result");
        assert_eq!(r.is_error, Some(true), "H modern={modern}");
        let c = &r.structured_content.as_ref().expect("structured")["codemode"];
        out.push((
            "H",
            c["call_state"].as_str().expect("a call_state").to_owned(),
            c["error"].as_str().map(str::to_owned),
            None,
        ));
    }
    let (outcome, state) = tool_outcome(Err(error.clone()), scope);
    out.push((
        "G",
        state.to_owned(),
        outcome["error"]["code"].as_str().map(str::to_owned),
        outcome["error"]["limit"]["kind"]
            .as_str()
            .map(str::to_owned),
    ));
    assert_eq!(outcome["status"], json!(state), "G");
    out
}

/// B2-R1-C3 (reply first). The recipient writes its complete reply and then an event (a tools change, or bytes
/// past the receive cap) in one burst. The SDK's delivery is held after the guard's acceptance, so the guard has
/// accepted the reply and the event in that order before the SDK sees either. Required for both Host
/// presentations: the code follows the event and the state stays response_received. The held delivery decides
/// nothing; it is released only after the event is accepted. Expected on the unchanged draft: passes (the
/// receipt is per operation); it is the barrier the integration rows lack.
#[tokio::test(start_paused = true)]
async fn controls_r1_c3_a_reply_accepted_before_the_event_is_response_received() {
    for (kind, code, limit) in [
        ("list", "MetadataChanged", None),
        (
            "cap",
            "ResourceLimitExceeded",
            Some("downstream_receive_bytes"),
        ),
    ] {
        let (ds, probe) = downstream_with(Box::new(move |m| {
            let event = if kind == "list" {
                list_changed_line()
            } else {
                pad_line(16 * 1024)
            };
            // Most of the receive credit is spent by the reply itself, so the small event is what trips the cap.
            let text = if kind == "list" {
                8
            } else {
                REQUEST_RECEIVE_CAP as usize - 8 * 1024
            };
            vec![reply_for(m, text), event]
        }));
        warm(&ds).await;
        ds.guard().hold.forward.send_replace(true);
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let target = echo_target();
        let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
        let mut early = None;
        for _ in 0..300 {
            tokio::select! {
                biased;
                r = &mut call => { early = Some(r); break; }
                () = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if scope.reply().is_some() && scope.owner().tripped() {
                break;
            }
        }
        assert!(
            scope.reply().is_some() && scope.owner().tripped(),
            "{kind}: the guard accepted the reply and then the event"
        );
        let result = match early {
            Some(r) => r,
            None => call.await,
        };
        ds.guard().hold.forward.send_replace(false);
        let error = result.expect_err("the event ended the call before delivery");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1, "{kind}");
        assert_eq!(
            (error.code(), error.call_state()),
            (code, "response_received"),
            "{kind}: the code follows the event, the state the receipt"
        );
        for (route, state, error_code, kind_seen) in presented(&error, &scope) {
            assert_eq!(state, "response_received", "{kind} {route}");
            assert_eq!(error_code.as_deref(), Some(code), "{kind} {route}");
            if route == "G" {
                assert_eq!(kind_seen.as_deref(), limit, "{kind} {route}");
            }
        }
        ds.shutdown().await;
        probe.settled().await;
    }
}

/// B2-R1-C3 (event first). The event reaches the guard before the reply: the reply is late, the receipt stays
/// unknown and the state is outcome_unknown, for both presentations. The SDK's delivery is held after the
/// guard's acceptance, and the receipt is asserted only after the guard has itself classified the late reply (its
/// late counter), which is also the pre-SDK barrier of this ordering. Expected on the unchanged draft: passes.
#[tokio::test(start_paused = true)]
async fn controls_r1_c3_an_event_before_the_reply_leaves_the_outcome_unknown() {
    for (kind, code) in [
        ("list", "MetadataChanged"),
        ("cap", "ResourceLimitExceeded"),
    ] {
        let (ds, probe) = downstream_with(Box::new(move |m| {
            let event = if kind == "list" {
                list_changed_line()
            } else {
                pad_line(REQUEST_RECEIVE_CAP as usize)
            };
            vec![event, reply_for(m, 8)]
        }));
        warm(&ds).await;
        ds.guard().hold.forward.send_replace(true);
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let error = scope
            .call_tool(&echo_target(), echo_params())
            .await
            .expect_err("the event ended the call");
        // The barrier: the guard has accepted the event and classified the reply that followed it as late,
        // before the SDK was given anything.
        let mut classified = false;
        for _ in 0..300 {
            if ds.guard().late.load(Ordering::Relaxed) >= 1 {
                classified = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            classified,
            "{kind}: the late reply was not classified in the bound: late={} tripped={} reply_recorded={}",
            ds.guard().late.load(Ordering::Relaxed),
            scope.owner().tripped(),
            scope.reply().is_some()
        );
        assert!(scope.owner().tripped(), "{kind}: the event was accepted");
        ds.guard().hold.forward.send_replace(false);
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1, "{kind}");
        assert_eq!(
            (error.code(), error.call_state()),
            (code, "outcome_unknown"),
            "{kind}"
        );
        assert!(
            scope.reply().is_none(),
            "{kind}: the late reply is no receipt"
        );
        for (route, state, error_code, _) in presented(&error, &scope) {
            assert_eq!(state, "outcome_unknown", "{kind} {route}");
            assert_eq!(error_code.as_deref(), Some(code), "{kind} {route}");
        }
        ds.shutdown().await;
        probe.settled().await;
    }
}

/// B2-R1-C3 (positive). With no event, the delivered reply is the result for every presentation: the legacy and
/// the modern H wrapper and G's tool outcome, and the guard's receipt agrees. Expected on the unchanged draft:
/// passes.
#[tokio::test(start_paused = true)]
async fn controls_r1_c3_a_delivered_reply_is_the_result() {
    let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 8)]));
    warm(&ds).await;
    let scope = ds.begin(Instant::now() + Duration::from_secs(5));
    let reply = scope
        .call_tool(&echo_target(), echo_params())
        .await
        .expect("a result");
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    assert!(scope.reply().is_some());
    for modern in [false, true] {
        let h = result::present_call(Ok(reply.clone()), modern, &json!(7)).expect("a result");
        assert_ne!(h.is_error, Some(true), "H modern={modern}");
    }
    let (outcome, state) = tool_outcome(Ok(reply), &scope);
    assert_eq!(state, RESPONSE_RECEIVED, "G");
    assert_eq!(outcome["status"], json!(RESPONSE_RECEIVED), "G");
    assert!(outcome.get("result").is_some(), "G carries the result");
    assert!(outcome.get("error").is_none(), "G");
    ds.shutdown().await;
    probe.settled().await;
}

/// server-scale S4 (acceptance 5): the Worker path hands a run's script the `restarted` key a result carries.
#[tokio::test(start_paused = true)]
async fn a_run_receives_the_restarted_key() {
    let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 8)]));
    let scope = ds.begin(Instant::now() + Duration::from_secs(5));
    let mut r = CallToolResult::success(Vec::new());
    r.meta = Some(serde_json::from_value(json!({crate::result::RESTARTED_KEY: true})).unwrap());
    let (outcome, state) = tool_outcome(Ok(CallToolResponse::Complete(r)), &scope);
    assert_eq!(state, RESPONSE_RECEIVED);
    assert_eq!(
        outcome["result"]["_meta"],
        json!({crate::result::RESTARTED_KEY: true})
    );
    drop(scope);
    ds.shutdown().await;
    probe.settled().await;
}

/// B2-R1-C2 (event before the first poll). The decision is issued and the writer's first poll is held, so the
/// call is not sent; a tools change is then accepted by the guard, and only then is the writer released. Required:
/// the guard never starts the send (its own counter, and the recipient's), and both presentations are
/// not_dispatched with the change's code. No sleep decides it: the hold, the issued decision and the accepted
/// event are each observed. Expected on the unchanged draft: passes.
#[tokio::test(start_paused = true)]
async fn controls_r1_c2_a_change_before_the_first_poll_is_not_dispatched() {
    let (ds, probe) = downstream_with(Box::new(|m| vec![reply_for(m, 8)]));
    warm(&ds).await;
    ds.guard().hold.writer.send_replace(true);
    let scope = ds.begin(Instant::now() + Duration::from_secs(5));
    let target = echo_target();
    let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
    let mut early = None;
    for _ in 0..300 {
        tokio::select! {
            biased;
            r = &mut call => { early = Some(r); break; }
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        if scope.owner().pending_op().is_some() {
            break;
        }
    }
    assert!(early.is_none(), "the call is waiting for the held writer");
    assert!(
        scope.owner().pending_op().is_some(),
        "the decision is issued"
    );
    assert_eq!(scope.owner().requests(), 0, "the first poll is not made");
    probe.inject.try_send(list_changed_line()).unwrap();
    for _ in 0..300 {
        if scope.owner().list_changed.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        scope.owner().list_changed.load(Ordering::SeqCst),
        "the guard accepted the change"
    );
    let result = call.await;
    ds.guard().hold.writer.send_replace(false);
    quiet().await;
    let error = result.expect_err("the change ended the call");
    assert_eq!(
        (error.code(), error.call_state()),
        ("MetadataChanged", "not_dispatched")
    );
    assert_eq!(
        scope.owner().requests(),
        0,
        "the guard never started the send"
    );
    assert_eq!(ds.guard().sent.tools_call.load(Ordering::Relaxed), 0);
    assert_eq!(
        probe.calls.load(Ordering::SeqCst),
        0,
        "nor did the recipient see one"
    );
    for (route, state, error_code, _) in presented(&error, &scope) {
        assert_eq!(state, "not_dispatched", "{route}");
        assert_eq!(error_code.as_deref(), Some("MetadataChanged"), "{route}");
    }
    ds.shutdown().await;
    probe.settled().await;
}

/// B2-R1-C2 (event after the first poll). The first poll is made and the recipient has the call, with no reply
/// scripted; the change is then accepted. Required: both presentations are outcome_unknown. The guard's own
/// send counter and the recipient's count are the independent measure of the send start. Expected on the
/// unchanged draft: passes.
#[tokio::test(start_paused = true)]
async fn controls_r1_c2_a_change_after_the_first_poll_is_outcome_unknown() {
    let (ds, probe) = downstream_with(Box::new(|_| vec![]));
    warm(&ds).await;
    let scope = ds.begin(Instant::now() + Duration::from_secs(5));
    let target = echo_target();
    let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
    let mut early = None;
    for _ in 0..300 {
        tokio::select! {
            biased;
            r = &mut call => { early = Some(r); break; }
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        if probe.calls.load(Ordering::SeqCst) == 1 {
            break;
        }
    }
    assert!(early.is_none(), "the call is unanswered");
    assert_eq!(
        probe.calls.load(Ordering::SeqCst),
        1,
        "the recipient has the call"
    );
    assert_eq!(scope.owner().requests(), 1, "the guard started the send");
    probe.inject.try_send(list_changed_line()).unwrap();
    let error = call.await.expect_err("the change ended the call");
    assert_eq!(
        (error.code(), error.call_state()),
        ("MetadataChanged", "outcome_unknown")
    );
    for (route, state, error_code, _) in presented(&error, &scope) {
        assert_eq!(state, "outcome_unknown", "{route}");
        assert_eq!(error_code.as_deref(), Some("MetadataChanged"), "{route}");
    }
    ds.shutdown().await;
    probe.settled().await;
}

// ---------------------------------------------------------------------------------------------------------
// B2 R2 controls (run-level). Private tests on the real Downstream, the production guard and the scripted
// recipient; none changes production behavior.
// ---------------------------------------------------------------------------------------------------------

/// B2-R2-F1 (real token). The consumer of a fully handed-off, unanswered call is dropped (the real operation
/// token's drop, by dropping the future) while its scope stays live and untripped: no Host or task cancellation
/// and no end of the scope. The recipient must receive exactly one cancellation, the scope is not stopped, and
/// later authorized work of the same scope is served. Expected on the product-fix-2 bytes: passes (the no-reply
/// variant the R1 controls had); the reply-after-loss and prefix defects are only reachable at the private
/// writer, see the guard R2 controls.
#[tokio::test(start_paused = true)]
async fn controls_r2_f1_a_dropped_call_under_a_live_scope_owes_one_cancel_and_the_scope_continues()
{
    let (ds, probe) = downstream_with(Box::new(|m| {
        if m["params"]["arguments"]["message"] == "again" {
            vec![reply_for(m, 8)]
        } else {
            vec![]
        }
    }));
    warm(&ds).await;
    let scope = ds.begin(Instant::now() + Duration::from_secs(30));
    let target = echo_target();
    let mut call = Box::pin(scope.call_tool(&target, echo_params()));
    for _ in 0..300 {
        tokio::select! {
            biased;
            _ = &mut call => panic!("the unanswered call ended"),
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        if probe.calls.load(Ordering::SeqCst) == 1 {
            break;
        }
    }
    assert_eq!(
        probe.calls.load(Ordering::SeqCst),
        1,
        "the recipient has the call"
    );
    assert_eq!(ds.guard().sent.tools_call.load(Ordering::Relaxed), 1);
    assert!(scope.owner().owner_live() && !scope.owner().tripped());
    drop(call);
    for _ in 0..300 {
        if probe.cancels.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    quiet().await;
    assert_eq!(
        probe.cancels.load(Ordering::SeqCst),
        1,
        "exactly one cancel"
    );
    assert_eq!(ds.guard().sent.cancelled.load(Ordering::Relaxed), 1);
    assert!(
        scope.owner().owner_live() && !scope.owner().tripped(),
        "the scope was not stopped"
    );
    let mut again = echo_params();
    again.arguments = Some(json!({"message": "again"}).as_object().unwrap().clone());
    scope
        .call_tool(&target, again)
        .await
        .expect("later work of the same scope is served");
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
    ds.shutdown().await;
    probe.settled().await;
}

/// The original raw input of the F4 rows: a small complete reply and then one notification of about 1 MiB (past
/// the receive cap), in that order, written together by the recipient. The SDK's delivery is held after the
/// guard's acceptance (the private forwarder gate). The barrier: the scope records the reply and the trip before
/// any success or error classification is claimed, and the bytes the guard actually received are past the cap.
/// A held forwarder gate asserts only that nothing was written toward the SDK from that point; it does not assert that
/// the SDK has read, or will read, anything. With `ack_forward` the forwarder's own acknowledgement (it took a line off its queue and is parked at the
/// gate) is also required before the gate is opened. A large trip BEFORE the reply is not this input (that is the
/// event-first control and is kept).
async fn small_reply_then_large_trip(ack_forward: bool) {
    let (ds, probe) = downstream_with(Box::new(|m| {
        vec![reply_for(m, 8), pad_line(REQUEST_RECEIVE_CAP as usize)]
    }));
    warm(&ds).await;
    ds.guard().hold.forward.send_replace(true);
    let entered = ds.guard().hold.forward_entered.load(Ordering::SeqCst);
    let scope = ds.begin(Instant::now() + Duration::from_secs(5));
    let target = echo_target();
    let mut call = std::pin::pin!(scope.call_tool(&target, echo_params()));
    let mut early = None;
    for _ in 0..300 {
        tokio::select! {
            biased;
            r = &mut call => { early = Some(r); break; }
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
        if scope.reply().is_some() && scope.owner().tripped() {
            break;
        }
    }
    let reply = scope.reply().expect("the guard accepted the reply");
    assert!(reply.bytes < 1024 && !reply.error, "a small complete reply");
    assert!(
        scope.owner().tripped(),
        "the guard accepted the trip after it"
    );
    assert!(
        scope.over_receive_cap(),
        "the bytes the guard actually received are past the cap"
    );
    if ack_forward {
        for _ in 0..300 {
            if ds.guard().hold.forward_entered.load(Ordering::SeqCst) > entered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            ds.guard().hold.forward_entered.load(Ordering::SeqCst) > entered,
            "the forwarder took the reply line and is parked before SDK delivery"
        );
    }
    let result = match early {
        Some(r) => r,
        None => call.await,
    };
    ds.guard().hold.forward.send_replace(false);
    let error = result.expect_err("the trip ended the call before delivery");
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        (error.code(), error.call_state()),
        ("ResourceLimitExceeded", "response_received")
    );
    for (route, state, error_code, kind_seen) in presented(&error, &scope) {
        assert_eq!(state, "response_received", "{route}");
        assert_eq!(
            error_code.as_deref(),
            Some("ResourceLimitExceeded"),
            "{route}"
        );
        if route == "G" {
            assert_eq!(kind_seen.as_deref(), Some("downstream_receive_bytes"));
        }
    }
    ds.shutdown().await;
    probe.settled().await;
}

/// B2-R2-F3, the guard accepts the small reply and the large trip, in that order, before any SDK delivery.
#[tokio::test(start_paused = true)]
async fn controls_r2_f3_a_small_reply_then_a_large_trip_is_response_received() {
    small_reply_then_large_trip(false).await;
}

/// B2-R2-F3, the same input, with the forwarder's acknowledgement that it took the reply before the gate opens.
#[tokio::test(start_paused = true)]
async fn controls_r2_f3_a_small_reply_then_a_large_trip_after_forward_acceptance() {
    small_reply_then_large_trip(true).await;
}

/// long-parallel-runs S3: a reply over 1 MiB, parsed or dropped unparsed, ends its own tool call. H names no limit;
/// G names the receive bytes read, the newline included; the scope's next call succeeds.
#[tokio::test(start_paused = true)]
async fn an_oversized_reply_names_its_bytes_in_g_and_leaves_the_scope_usable() {
    const MESSAGE: &str = "The tool server sent more than this call may receive and it was discarded. The call may \
                           have run. Ask for less: filter, page or limit the result.";
    for text in [1024 * 1024, 1024 * 1024 + 8 * 1024] {
        let line = Arc::new(AtomicUsize::new(0));
        let seen = line.clone();
        let (ds, probe) = downstream_with(Box::new(move |m| {
            let first = seen.load(Ordering::SeqCst) == 0;
            let reply = reply_for(m, if first { text } else { 8 });
            if first {
                seen.store(reply.len() + 1, Ordering::SeqCst);
            }
            vec![reply]
        }));
        warm(&ds).await;
        let scope = ds.begin(Instant::now() + Duration::from_secs(5));
        let error = scope
            .call_tool(&echo_target(), echo_params())
            .await
            .expect_err("the reply is over the cap");
        assert_eq!(
            (error.code(), error.call_state()),
            ("ResourceLimitExceeded", "outcome_unknown"),
            "{text}"
        );
        for modern in [false, true] {
            let h = result::present_call(Err(error.clone()), modern, &json!(7)).expect("a result");
            let h = serde_json::to_value(h).unwrap();
            assert_eq!(h["content"][0]["text"], json!(MESSAGE), "H");
            assert_eq!(h["structuredContent"]["codemode"]["limit"], Value::Null);
        }
        let (g, _) = tool_outcome(Err(error.clone()), &scope);
        assert_eq!(g["error"]["message"], json!(MESSAGE), "G");
        assert_eq!(
            g["error"]["limit"],
            json!({"kind": "downstream_receive_bytes", "observed": line.load(Ordering::SeqCst)}),
            "{text}"
        );
        scope
            .call_tool(&echo_target(), echo_params())
            .await
            .expect("later work of the same scope is served");
        assert!(!scope.over_receive_cap(), "{text}: nothing was charged");
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
        ds.shutdown().await;
        probe.settled().await;
    }
}

//! Relay version 3 (long-parallel-runs spec S7): the vectors under tests/vectors/relay-v3 through `relay::Order`, and
//! the order and bound rules that no vector holds. The vector set and hashes are checked against its README first.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;

use codemode_protocol::limits::{
    MAX_CODE, MAX_ERROR_MESSAGE, MAX_OPEN_CALLS, MAX_TOOL_CALLS, MAX_WORKER_OUTPUT,
    RUNS_PER_WORKER, WORKERS_PER_SESSION,
};
use codemode_protocol::relay::{
    CoreFrame, Delivery, GatewayFrame, MAX_FRAME, MAX_RUN_FRAME, Order, VERSION, result_frame,
};
use codemode_protocol::{FrameReader, Json, LimitKind, WireError, parse};

fn get<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    let Json::Object(pairs) = value else {
        return None;
    };
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn str_of<'a>(value: &'a Json, key: &str) -> Option<&'a str> {
    match get(value, key) {
        Some(Json::String(text)) => Some(text),
        _ => None,
    }
}

fn expand(value: &Json) -> Json {
    match value {
        Json::Object(p) if p.len() == 1 && p[0].0 == "$repeat" => match &p[0].1 {
            Json::Array(a) => match &a[..] {
                [Json::String(s), Json::Number(n)] => Json::String(s.repeat(n.parse().unwrap())),
                _ => panic!("$repeat"),
            },
            _ => panic!("$repeat"),
        },
        Json::Object(p) => Json::Object(p.iter().map(|(k, v)| (k.clone(), expand(v))).collect()),
        Json::Array(a) => Json::Array(a.iter().map(expand).collect()),
        v => v.clone(),
    }
}

/// The verified vectors by name: exactly the files and bytes the README lists.
fn vectors() -> BTreeMap<String, Json> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/relay-v3");
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
    let listed: BTreeMap<String, String> = readme
        .lines()
        .filter_map(
            |l| match l.split('|').map(str::trim).collect::<Vec<_>>()[..] {
                ["", file, hash, ""] if file.ends_with(".json`") => Some((
                    file.trim_matches('`').to_owned(),
                    hash.trim_matches('`').to_owned(),
                )),
                _ => None,
            },
        )
        .collect();
    let mut found = BTreeMap::new();
    let mut vectors = BTreeMap::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_str().unwrap().to_owned();
        if file == "README.md" {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        found.insert(file.clone(), sha256(&bytes));
        let name = file.strip_suffix(".json").unwrap().to_owned();
        vectors.insert(name, parse(&bytes).unwrap());
    }
    assert_eq!(found, listed, "relay v3 vectors differ from their README");
    vectors
}

#[test]
fn the_two_numbers_match_the_vector() {
    let limits = &vectors()["limits"];
    let number = |key| Some(Json::Number(key));
    assert_eq!(
        get(limits, "scripts_per_worker").cloned(),
        number(RUNS_PER_WORKER.to_string())
    );
    assert_eq!(
        get(limits, "workers_per_session").cloned(),
        number(WORKERS_PER_SESSION.to_string())
    );
}

/// The verdict on one frame, in the vectors' words.
fn verdict(order: &mut Order, ready: &mut bool, frame: &Json) -> String {
    let body = match (
        get(frame, "json"),
        str_of(frame, "raw"),
        get(frame, "declared"),
    ) {
        (Some(json), None, None) => expand(json).to_bytes().unwrap(),
        (None, Some(raw), None) => raw.as_bytes().to_vec(),
        (None, None, Some(Json::Number(n))) => {
            let header = n.parse::<u32>().unwrap().to_be_bytes();
            let mut reader = FrameReader::new(Cursor::new(header), MAX_FRAME, u64::MAX);
            assert_eq!(reader.read_frame(), Err(WireError::FrameTooLarge));
            return "violation".into();
        }
        _ => panic!("one body"),
    };
    if str_of(frame, "from") == Some("core") {
        match order.core(&body) {
            Ok(decoded) => {
                *ready |= decoded == CoreFrame::Ready;
                // What the core writes is exactly what its encoder gives.
                assert_eq!(decoded.to_json().to_bytes().unwrap(), body);
                "accept".into()
            }
            Err(_) if !*ready => "fault".into(),
            Err(_) => "violation".into(),
        }
    } else {
        match order.gateway(&body) {
            Ok(Delivery::Take(_)) => "accept".into(),
            Ok(Delivery::Drop) => "ignored".into(),
            Ok(Delivery::Reject(error)) => format!("rejected:{}", error.code.as_str()),
            Err(_) => "violation".into(),
        }
    }
}

#[test]
fn every_vector_keeps_the_order_it_states() {
    let vectors = vectors();
    for (name, vector) in vectors.iter().filter(|(name, _)| *name != "limits") {
        let Some(Json::Array(frames)) = get(vector, "frames") else {
            panic!("{name}: frames")
        };
        let (mut order, mut ready) = (Order::default(), false);
        // The calls an honest core wrote per run, which its `result` lists (S2).
        let (mut calls, mut honest) = (BTreeMap::<String, Vec<String>>::new(), true);
        for (i, frame) in frames.iter().enumerate() {
            let core = str_of(frame, "from") == Some("core");
            let want = str_of(frame, if core { "gateway" } else { "core" });
            let got = verdict(&mut order, &mut ready, frame);
            assert_eq!(Some(got.as_str()), want, "{name} frame {i}");
            honest &= !(core && got == "violation");
            if let Some(json) = get(frame, "json").filter(|_| core && honest) {
                let run = get(json, "run").map_or(String::new(), |n| format!("{n:?}"));
                match str_of(json, "type") {
                    Some("tool_call") => {
                        let call_id = format!("{:?}", get(json, "call_id").unwrap());
                        calls.entry(run).or_default().push(call_id);
                    }
                    Some("result") => {
                        let execution = get(json, "execution").unwrap();
                        let Some(Json::Array(listed)) = get(execution, "calls") else {
                            panic!("{name} frame {i}: calls")
                        };
                        let listed: Vec<String> = listed
                            .iter()
                            .map(|c| format!("{:?}", get(c, "call_id").unwrap()))
                            .collect();
                        let written = calls.remove(&run).unwrap_or_default();
                        assert_eq!(listed, written, "{name} frame {i}: calls");
                    }
                    _ => {}
                }
            }
            // What the Gateway really writes in place of a forged frame is taken by the core.
            if let Some(written) = get(frame, "written") {
                let written = written.to_bytes().unwrap();
                assert!(GatewayFrame::decode(&written).is_ok(), "{name} frame {i}");
            }
        }
        let expected = get(vector, "expected").unwrap();
        let (Some(Json::Array(runs)), Some(Json::Array(host))) =
            (get(expected, "runs"), get(vector, "host"))
        else {
            panic!("{name}: runs and host")
        };
        assert_eq!(runs.len(), host.len(), "{name}");
    }
}

fn core(order: &mut Order, frame: &str) -> Result<CoreFrame, WireError> {
    order.core(frame.as_bytes())
}

fn gateway(order: &mut Order, frame: &str) -> Result<Delivery, WireError> {
    order.gateway(frame.as_bytes())
}

const HELLO: &str = r#"{"type":"hello","relay_version":3,"ipc_version":3}"#;
const OPEN: &str = r#"{"type":"open","relay_version":3,"announced":[]}"#;
const READY: &str = r#"{"type":"ready"}"#;
const STARTED: &str = r#"{"type":"started","run":0}"#;
const CLOSING: &str = r#"{"type":"closing","reason":"idle"}"#;
const CANCEL: &str = r#"{"type":"cancel","run":0,"reason":"user"}"#;
const STOP: &str = r#"{"type":"stop","reason":"shutdown"}"#;
const ENDED: &str = r#"{"type":"ended","cleanup":"verified","error":null}"#;

fn run(n: u32, code: &str) -> String {
    format!(r#"{{"type":"run","run":{n},"code":"{code}","timeout_seconds":1}}"#)
}

fn result(n: u32, cleanup: &str) -> String {
    format!(
        r#"{{"type":"result","run":{n},"execution":{{"run_id":"{}","status":"completed","output":null,"error":null,"cleanup":"{cleanup}","calls":[]}}}}"#,
        "0".repeat(32)
    )
}

fn tool_call(call_id: u32, size: usize) -> String {
    format!(
        r#"{{"type":"tool_call","run":0,"call_id":{call_id},"server_id":"s","tool_id":"t","arguments":{{"a":"{}"}}}}"#,
        "x".repeat(size)
    )
}

/// A ready core with run 0 sent.
fn sent() -> Order {
    let mut o = Order::default();
    core(&mut o, HELLO).unwrap();
    gateway(&mut o, OPEN).unwrap();
    core(&mut o, READY).unwrap();
    gateway(&mut o, &run(0, "1")).unwrap();
    o
}

#[test]
fn frames_out_of_place_are_refused() {
    assert_eq!(VERSION, 3);
    let mut o = Order::default();
    assert!(core(&mut o, READY).is_err(), "before hello");
    assert!(gateway(&mut o, OPEN).is_err(), "before hello");
    core(&mut o, HELLO).unwrap();
    assert!(core(&mut o, HELLO).is_err(), "a second hello");
    assert!(gateway(&mut o, &run(0, "1")).is_err(), "before open");
    assert!(core(&mut o, READY).is_err(), "before open");
    gateway(&mut o, OPEN).unwrap();
    assert!(gateway(&mut o, OPEN).is_err(), "a second open");
    assert!(gateway(&mut o, &run(0, "1")).is_err(), "before ready");
    assert!(core(&mut o, CLOSING).is_err(), "before ready");
    core(&mut o, READY).unwrap();
    assert!(core(&mut o, READY).is_err());
    assert!(
        gateway(&mut o, &run(1, "1")).is_err(),
        "a skipped run number"
    );
    assert!(gateway(&mut o, CANCEL).is_err(), "a run never sent");

    let mut o = sent();
    assert!(gateway(&mut o, &run(0, "1")).is_err(), "a run number again");
    assert!(core(&mut o, &tool_call(0, 0)).is_err(), "before started");
    core(&mut o, STARTED).unwrap();
    assert!(core(&mut o, STARTED).is_err());
    gateway(&mut o, CANCEL).unwrap();
    assert!(gateway(&mut o, CANCEL).is_err(), "a second cancel");
    assert!(core(&mut o, ENDED).is_err(), "no closing");
    core(&mut o, CLOSING).unwrap();
    assert!(core(&mut o, CLOSING).is_err());
    assert!(core(&mut o, ENDED).is_err(), "a started run without result");
    core(&mut o, &result(0, "deferred")).unwrap();
    assert!(core(&mut o, &result(0, "deferred")).is_err());
    core(&mut o, ENDED).unwrap();
    assert!(core(&mut o, CLOSING).is_err(), "after ended");
    assert_eq!(gateway(&mut o, STOP), Ok(Delivery::Drop));
    assert!(gateway(&mut o, STOP).is_err(), "after stop");
}

/// A `cancel` names one of the four reasons; anything else is a violation of the Gateway.
#[test]
fn a_cancel_with_an_unknown_reason_is_refused() {
    let cancel = |reason: &str| {
        let frame = CANCEL.replace("user", reason);
        gateway(&mut sent(), &frame)
    };
    for reason in ["user", "deadline", "shutdown", "violation"] {
        assert!(cancel(reason).is_ok(), "{reason}");
    }
    assert!(cancel("later").is_err());
}

#[test]
fn a_result_says_deferred_and_a_refused_open_gets_no_ready() {
    let mut o = sent();
    core(&mut o, STARTED).unwrap();
    for cleanup in ["verified", "unknown", "failed"] {
        assert!(core(&mut o, &result(0, cleanup)).is_err(), "{cleanup}");
    }
    let mut o = Order::default();
    core(&mut o, HELLO).unwrap();
    let old = OPEN.replace(r#""relay_version":3"#, r#""relay_version":2"#);
    assert!(matches!(gateway(&mut o, &old), Ok(Delivery::Reject(_))));
    assert!(core(&mut o, READY).is_err());
    assert!(
        core(&mut o, ENDED).is_err(),
        "ended before ready needs the error"
    );
}

#[test]
fn a_core_takes_eight_runs_without_a_result() {
    let filled = || {
        let mut o = sent();
        for n in 1..RUNS_PER_WORKER as u32 {
            gateway(&mut o, &run(n, "1")).unwrap();
        }
        o
    };
    let ninth = run(RUNS_PER_WORKER as u32, "1");
    assert!(gateway(&mut filled(), &ninth).is_err());
    let mut o = filled();
    core(&mut o, STARTED).unwrap();
    core(&mut o, &result(0, "deferred")).unwrap();
    assert!(matches!(gateway(&mut o, &ninth), Ok(Delivery::Take(_))));
    // A run that crossed `closing` needs no place: it goes back.
    let mut o = filled();
    core(&mut o, CLOSING).unwrap();
    assert_eq!(gateway(&mut o, &ninth), Ok(Delivery::Drop));
}

#[test]
fn a_reply_to_a_call_open_at_the_result_is_dropped_once() {
    let mut o = sent();
    core(&mut o, STARTED).unwrap();
    for n in 0..MAX_OPEN_CALLS as u32 {
        core(&mut o, &tool_call(n, 0)).unwrap();
    }
    core(&mut o, &result(0, "deferred")).unwrap();
    let late = r#"{"type":"tool_result","run":0,"call_id":3,"outcome":{"status":"response_received","result":{"content":[]}}}"#;
    assert_eq!(gateway(&mut o, late), Ok(Delivery::Drop));
    assert!(gateway(&mut o, late).is_err());
}

#[test]
fn each_run_and_direction_has_its_own_total_and_frame_cap() {
    let mut o = sent();
    core(&mut o, STARTED).unwrap();
    // The result keeps its own room: what goes before it may use the rest of 3 MiB.
    core(&mut o, &tool_call(0, 1000 * 1024)).unwrap();
    assert_eq!(
        core(&mut o, &tool_call(1, 1000 * 1024)),
        Err(WireError::Limit("run direction"))
    );
    core(&mut o, &result(0, "deferred")).unwrap();

    let mut o = sent();
    core(&mut o, STARTED).unwrap();
    assert_eq!(
        core(&mut o, &tool_call(0, MAX_FRAME as usize)),
        Err(WireError::FrameTooLarge)
    );
    // Trailing space is part of the frame and of its length.
    let padded = |frame: String, len: usize| frame.clone() + &" ".repeat(len - frame.len());
    let large = padded(run(1, "1"), MAX_RUN_FRAME as usize);
    assert!(gateway(&mut o, &large).is_ok());
    let over = vec![b' '; MAX_RUN_FRAME as usize + 1];
    assert_eq!(o.gateway(&over), Err(WireError::FrameTooLarge));
    let cancel = padded(CANCEL.to_owned(), MAX_FRAME as usize + 1);
    assert_eq!(gateway(&mut o, &cancel), Err(WireError::FrameTooLarge));
}

/// The Gateway's `run`, `tool_result` and `cancel` frames of one run share its 3 MiB.
#[test]
fn what_the_gateway_sends_for_one_run_has_one_total() {
    let padded = |frame: String, len: u32| frame.clone() + &" ".repeat(len as usize - frame.len());
    let reply = |run: u32, call_id: u32| {
        let frame = format!(
            r#"{{"type":"tool_result","run":{run},"call_id":{call_id},"outcome":{{"status":"response_received","result":{{"content":[]}}}}}}"#
        );
        padded(frame, MAX_FRAME)
    };
    // Run 0 sent at the cap of a `run`, started, with two calls open and one of them answered.
    let answered = || {
        let mut o = Order::default();
        core(&mut o, HELLO).unwrap();
        gateway(&mut o, OPEN).unwrap();
        core(&mut o, READY).unwrap();
        gateway(&mut o, &padded(run(0, "1"), MAX_RUN_FRAME)).unwrap();
        core(&mut o, STARTED).unwrap();
        core(&mut o, &tool_call(0, 0)).unwrap();
        core(&mut o, &tool_call(1, 0)).unwrap();
        gateway(&mut o, &reply(0, 0)).unwrap();
        o
    };
    let over = Err(WireError::Limit("run direction"));
    let mut o = answered();
    // Another run has its own total.
    assert!(gateway(&mut o, &padded(run(1, "1"), MAX_RUN_FRAME)).is_ok());
    assert_eq!(gateway(&mut o, &reply(0, 1)), over);
    let cancel = padded(CANCEL.to_owned(), 400 * 1024);
    assert_eq!(gateway(&mut answered(), &cancel), over);
}

/// A `run` with the next number and bad content is answered alone and uses its number; a bad number is a violation.
#[test]
fn a_run_with_bad_content_is_rejected_and_a_bad_number_is_a_violation() {
    let long = "a".repeat(MAX_CODE + 1);
    let input = "b".repeat(1 << 20);
    let cases = [
        (
            r#""code":"1","timeout_seconds":1,"x":1"#.to_owned(),
            "VerificationFailed",
            None,
        ),
        (r#""code":"1""#.to_owned(), "VerificationFailed", None),
        (
            r#""timeout_seconds":1"#.to_owned(),
            "VerificationFailed",
            None,
        ),
        (
            r#""code":1,"timeout_seconds":1"#.to_owned(),
            "VerificationFailed",
            None,
        ),
        (
            r#""code":"1","timeout_seconds":0"#.to_owned(),
            "InvalidRequest",
            None,
        ),
        (
            r#""code":"1","timeout_seconds":3601"#.to_owned(),
            "InvalidRequest",
            None,
        ),
        (
            r#""code":"1","timeout_seconds":"1""#.to_owned(),
            "InvalidRequest",
            None,
        ),
        (
            format!(r#""code":"{long}","timeout_seconds":1"#),
            "InvalidRequest",
            Some((LimitKind::CodeBytes, MAX_CODE + 1)),
        ),
        (
            // The input's two quotes and the one byte of code count too.
            format!(r#""code":"1","input":"{input}","timeout_seconds":1"#),
            "InvalidRequest",
            Some((LimitKind::RequestBytes, (1 << 20) + 3)),
        ),
    ];
    for (content, code, limit) in cases {
        let mut o = sent();
        let frame = format!(r#"{{"type":"run","run":1,{content}}}"#);
        let Ok(Delivery::Reject(error)) = gateway(&mut o, &frame) else {
            panic!("{code} {limit:?}");
        };
        assert_eq!(error.code.as_str(), code);
        let got = error.limit.map(|l| (l.kind, l.observed as usize));
        assert_eq!(got, limit, "{code}");
        assert!(gateway(&mut o, &run(1, "1")).is_err(), "the number again");
    }
    let content = r#""code":"1","timeout_seconds":1"#;
    for number in ["", r#""run":"1","#, r#""run":-1,"#, r#""run":2,"#] {
        let frame = format!(r#"{{"type":"run",{number}{content}}}"#);
        assert!(gateway(&mut sent(), &frame).is_err(), "{number}");
    }
}

/// A run at its limits: an output of almost 1 MiB and every call failed with a message that grows six times in JSON.
fn execution(output: usize) -> Json {
    let message = "\\u0001".repeat(MAX_ERROR_MESSAGE);
    let calls: Vec<String> = (0..MAX_TOOL_CALLS)
        .map(|n| {
            format!(
                r#"{{"call_id":{n},"state":"response_received","rpc_error_code":-32602,"error":{{"code":"RemoteToolError","stage":"Running","message":"{message}"}}}}"#
            )
        })
        .collect();
    let value = "x".repeat(output);
    let text = format!(
        r#"{{"run_id":"{}","status":"completed","output":{{"value":"{value}","content":[]}},"error":null,"cleanup":"deferred","calls":[{}]}}"#,
        "0".repeat(32),
        calls.join(",")
    );
    parse(text.as_bytes()).unwrap()
}

#[test]
fn a_result_that_does_not_fit_drops_its_call_messages() {
    let large = execution(MAX_WORKER_OUTPUT as usize - 512);
    let whole = CoreFrame::Result {
        run: 0,
        execution: large.clone(),
    };
    assert!(whole.to_json().to_bytes().unwrap().len() > MAX_FRAME as usize);
    let bytes = result_frame(0, large.clone()).unwrap();
    let mut o = sent();
    core(&mut o, STARTED).unwrap();
    let Ok(CoreFrame::Result { execution: cut, .. }) = o.core(&bytes) else {
        panic!("the frame is taken")
    };
    assert_eq!(get(&cut, "output"), get(&large, "output"));
    let (Some(Json::Array(cut)), Some(Json::Array(calls))) =
        (get(&cut, "calls"), get(&large, "calls"))
    else {
        panic!("calls")
    };
    assert_eq!(cut.len(), calls.len());
    for (cut, call) in cut.iter().zip(calls) {
        for key in ["call_id", "state", "rpc_error_code"] {
            assert_eq!(get(cut, key), get(call, key), "{key}");
        }
        let (cut, error) = (get(cut, "error").unwrap(), get(call, "error").unwrap());
        assert_eq!(str_of(cut, "message"), Some(""));
        assert_eq!(get(cut, "code"), get(error, "code"));
        assert_eq!(get(cut, "stage"), get(error, "stage"));
    }
    // A result that fits keeps its messages.
    let small = execution(1);
    let small_frame = CoreFrame::Result {
        run: 0,
        execution: small.clone(),
    };
    assert_eq!(
        result_frame(0, small).unwrap(),
        small_frame.to_json().to_bytes().unwrap()
    );
}

/// SHA-256 as lowercase hex (the copy the Gateway vector tests use; no hashing dependency is approved).
fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.chunks(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for (k, wi) in K.iter().zip(w) {
            let [a, b, c, d, e, f, g, hh] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (x, y) in h.iter_mut().zip(v) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

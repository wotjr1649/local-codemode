//! Measurements for the Worker's commit limit (long-parallel-runs spec S8), outside MXC and not checks:
//! `cargo test --release -p codemode-worker --test measure -- --ignored --nocapture`. Each number is five fresh Workers.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{LazyLock, Mutex};

use codemode_protocol::{
    CallOutcome, Envelope, FrameReader, Json, Message, Payload, ProfileId, RunId, Side, decode,
    encode, limits, parse, write_frame,
};

const RUNS: usize = 5;
const MIB: f64 = 1024.0 * 1024.0;

struct Worker {
    child: Child,
    input: ChildStdin,
    output: FrameReader<ChildStdout>,
    next_run: u32,
}

impl Worker {
    fn new() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codemode-worker"))
            .arg("0".repeat(32))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let mut worker = Worker {
            child,
            input,
            output: FrameReader::new(output, limits::MAX_FRAME, u64::MAX),
            next_run: 0,
        };
        assert!(matches!(worker.next().message, Message::Hello { .. }));
        worker
    }

    fn send(&mut self, run_id: &RunId, seq: u32, message: Message) {
        let envelope = Envelope {
            run_id: run_id.clone(),
            seq,
            message,
        };
        let body = encode(&envelope, Side::Host).unwrap();
        write_frame(&mut self.input, &body, limits::MAX_FRAME).unwrap();
    }

    fn next(&mut self) -> Envelope {
        let frame = self.output.read_frame().unwrap().expect("the Worker ended");
        decode(&frame, Side::Worker).unwrap()
    }

    /// Runs one script, answering every call with `reply`, and returns its Result or Error in a few words.
    fn run(&mut self, code: &str, reply: &str) -> String {
        self.next_run += 1;
        let run_id = RunId::parse(&format!("{:032x}", self.next_run)).unwrap();
        let payload = Payload::Javascript {
            code: code.to_owned(),
            input: Json::Null,
        };
        let profile = ProfileId::P0;
        self.send(&run_id, 0, Message::Start { profile, payload });
        let (mut seq, mut end) = (1, String::new());
        loop {
            match self.next().message {
                Message::ToolCall { call_id, .. } => {
                    let outcome = CallOutcome::Response(parse(reply.as_bytes()).unwrap());
                    self.send(&run_id, seq, Message::ToolResult { call_id, outcome });
                    seq += 1;
                }
                Message::Result { output } => {
                    end = format!("result of {} bytes", output.value.to_bytes().unwrap().len());
                }
                // The Worker ends after its answer at the ceiling: no `Closed` follows.
                Message::Error(error) => {
                    end = format!("{:?}", error.limit.map(|limit| limit.kind));
                    if matches!(self.output.read_frame(), Ok(None)) {
                        return format!("{end}, Worker ended");
                    }
                    return end;
                }
                Message::Closed { .. } => return end,
                other => panic!("{other:?}"),
            }
        }
    }

    /// (private bytes, their peak) in MiB; None once the Worker has ended.
    fn memory(&mut self) -> Option<(f64, f64)> {
        let mut reader = READER.lock().unwrap();
        writeln!(reader.ids, "{}", self.child.id()).unwrap();
        let mut line = String::new();
        reader.answers.read_line(&mut line).unwrap();
        let mut numbers = line.split_whitespace().map(|n| n.parse::<f64>().ok());
        Some((numbers.next()?? / MIB, numbers.next()?? / MIB))
    }
}

/// One PowerShell that answers a process ID per line with that process's memory.
struct Reader {
    _shell: Child,
    ids: ChildStdin,
    answers: BufReader<ChildStdout>,
}

static READER: LazyLock<Mutex<Reader>> = LazyLock::new(|| {
    let script = "while ($id = [Console]::In.ReadLine()) { $p = Get-Process -Id $id -ErrorAction SilentlyContinue; \"$($p.PrivateMemorySize64) $($p.PeakPagedMemorySize64)\" }";
    let mut shell = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    Mutex::new(Reader {
        ids: shell.stdin.take().unwrap(),
        answers: BufReader::new(shell.stdout.take().unwrap()),
        _shell: shell,
    })
});

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn summary(label: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    let (median, max) = (values[values.len() / 2], values[values.len() - 1]);
    println!(
        "{label}: median {median:.2} MiB, max {max:.2} MiB, n={}",
        values.len()
    );
}

/// B: a Ready Worker without scripts, before its first and after a trivial one.
#[test]
#[ignore = "measurement"]
fn ready_worker() {
    let (mut fresh, mut used) = (Vec::new(), Vec::new());
    for _ in 0..RUNS {
        let mut worker = Worker::new();
        fresh.push(worker.memory().unwrap().0);
        worker.run("1", "null");
        used.push(worker.memory().unwrap().0);
    }
    summary("B, after Hello", fresh);
    summary("B, after one trivial script", used);
}

/// R: one script that receives a full bridge and returns a full result. The peak includes its engine heap.
#[test]
#[ignore = "measurement"]
fn full_bridge_and_full_result() {
    // Nearly 1 MiB of reply in shapes that decode large: short numbers, empty objects, one string.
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
    let shapes = [
        ("numbers", echo, list("0")),
        ("objects", echo, list("{}")),
        ("string", echo, text),
        // The two halves of the first case.
        (
            "numbers received only",
            "(await tools.call('s', 't', {})).structuredContent.length",
            list("0"),
        ),
        (
            "numbers returned only",
            "new Array(516000).fill(0)",
            "null".to_owned(),
        ),
        (
            "numbers as call arguments",
            "await tools.call('s', 't', {a: new Array(516000).fill(0)}); 1",
            r#"{"content":[]}"#.to_owned(),
        ),
    ];
    for (shape, code, reply) in shapes {
        let mut peaks = Vec::new();
        for _ in 0..RUNS {
            let mut worker = Worker::new();
            let (base, _) = worker.memory().unwrap();
            let end = worker.run(code, &reply);
            assert!(end.starts_with("result"), "{shape}: {end}");
            peaks.push(worker.memory().unwrap().1 - base);
        }
        summary(&format!("peak over B, {shape}"), peaks);
    }
}

/// An array that grows by half just below the mark, alone and beside other live memory.
#[test]
#[ignore = "measurement"]
fn array_growth_below_the_mark() {
    for padding in [0, 4, 8, 16, 24, 32, 40, 48] {
        let code = format!(
            "const pad = new ArrayBuffer({padding} << 20); const a = []; for (;;) a.push(0);"
        );
        let (mut peaks, mut end) = (Vec::new(), String::new());
        for _ in 0..RUNS {
            let mut worker = Worker::new();
            let (base, _) = worker.memory().unwrap();
            end = worker.run(&code, "null");
            if let Some((_, peak)) = worker.memory() {
                peaks.push(peak - base);
            }
        }
        match peaks.is_empty() {
            true => println!("array beside {padding} MiB: {end}"),
            false => summary(
                &format!("peak over B, array beside {padding} MiB ({end})"),
                peaks,
            ),
        }
    }
}

/// Private bytes after each of 200 stops at the mark in one Worker: what stays at some counts, and the most after any.
/// The core gives a stopped Worker no new script; the Worker still takes them, so this measures why.
#[test]
#[ignore = "measurement"]
fn memory_after_200_stops() {
    let scripts = [
        (
            "small objects",
            "const a = []; for (;;) a.push(new Array(64).fill(a.length));",
        ),
        (
            "strings",
            "const a = []; for (;;) a.push('x'.repeat(1000) + a.length);",
        ),
    ];
    for (shape, code) in scripts {
        let marks = [1, 10, 50, 100, 200];
        let mut after = vec![Vec::new(); marks.len()];
        let (mut most, mut high) = (Vec::new(), Vec::new());
        for _ in 0..RUNS {
            let mut worker = Worker::new();
            let (base, _) = worker.memory().unwrap();
            let (mut top, mut over) = (0.0_f64, 0);
            for stop in 1..=200 {
                assert_eq!(worker.run(code, "null"), "Some(JsHeap)");
                let now = worker.memory().unwrap().0 - base;
                (top, over) = (top.max(now), over + u32::from(now > 24.0));
                if let Some(at) = marks.iter().position(|mark| *mark == stop) {
                    after[at].push(now);
                }
            }
            most.push(top);
            high.push(f64::from(over));
        }
        for (mark, values) in marks.iter().zip(after) {
            summary(&format!("over B after {mark} stops, {shape}"), values);
        }
        summary(&format!("most over B after any stop, {shape}"), most);
        high.sort_by(f64::total_cmp);
        println!("stops out of 200 that left more than 24 MiB over B, {shape}: {high:?}");
    }
}

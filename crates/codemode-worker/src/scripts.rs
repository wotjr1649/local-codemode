//! The scripts of one Worker (long-parallel-runs spec S5, S7, S8). Each run has a thread with its own Runtime. The
//! calling thread alone takes the Host's frames and writes the Worker's, so the reader never waits for a script and one
//! gate per run (`WorkerRuns`) decides what may still be sent. Runtimes share nothing.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use codemode_protocol::{
    Envelope, ErrorBody, ErrorCode, FrameReader, HostInput, Limit, LimitKind, Message, Payload,
    ProfileId, RunId, Stage, WireError, WorkerRuns, encoded_len,
};

use crate::js::{self, Call, Incoming, Link, Ran, Setup};
use crate::{Served, body, cpu, send};

/// How often each script thread's CPU time is read.
const WATCH_EVERY: Duration = Duration::from_secs(1);

/// What the other threads tell the writing one.
enum Note {
    Input(Result<Option<Vec<u8>>, WireError>),
    Call(RunId, u32, Call),
    /// A script asked past the heap ceiling; its thread is parked for good.
    Ceiling(RunId, usize),
    Ended(RunId, Ran),
}

struct Script {
    inbox: Sender<Incoming>,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    /// The run is answered but its thread did not end: `js_time` by the watch, or parked at the heap ceiling.
    abandoned: bool,
}

/// A script thread's end of the channels.
struct Channel {
    run: RunId,
    notes: Sender<Note>,
    replies: Receiver<Incoming>,
}

impl Link for Channel {
    fn send(&mut self, call_id: u32, call: Call) {
        // The writer is gone only when the process ends.
        let _ = self.notes.send(Note::Call(self.run.clone(), call_id, call));
    }

    fn next(&mut self, until: Option<Instant>) -> Option<Incoming> {
        let Some(until) = until else {
            return Some(self.replies.recv().unwrap_or(Incoming::Cancel));
        };
        let left = until.saturating_duration_since(Instant::now());
        match self.replies.recv_timeout(left) {
            Ok(incoming) => Some(incoming),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Incoming::Cancel),
        }
    }
}

struct Scripts<'a, W> {
    out: &'a mut W,
    runs: WorkerRuns,
    scripts: BTreeMap<RunId, Script>,
    notes: Sender<Note>,
}

/// Serves the runs after the first Start until the input closes, or a script at the heap ceiling is the last one not
/// abandoned. `watch` is the CPU time at which a script that did not end is reported.
pub fn serve(
    mut reader: FrameReader<impl Read + Send + 'static>,
    out: &mut impl Write,
    runs: WorkerRuns,
    first: (RunId, ProfileId, Payload),
    watch: Duration,
) -> Result<Served, WireError> {
    let (notes, taken) = mpsc::channel();
    let input = notes.clone();
    thread::Builder::new()
        .name("input".to_owned())
        .spawn(move || {
            loop {
                let read = reader.read_frame();
                let last = !matches!(read, Ok(Some(_)));
                if input.send(Note::Input(read)).is_err() || last {
                    return;
                }
            }
        })
        .map_err(|e| WireError::Io(e.kind()))?;
    let mut worker = Scripts {
        out,
        runs,
        scripts: BTreeMap::new(),
        notes,
    };
    let (run, profile, payload) = first;
    worker.start(run, profile, payload)?;
    let every = watch.min(WATCH_EVERY);
    let mut watched = Instant::now();
    loop {
        match taken.recv_timeout(every.saturating_sub(watched.elapsed())) {
            Ok(Note::Input(read)) => match read? {
                Some(bytes) => worker.input(&bytes)?,
                // Scripts still running end with the process.
                None => return Ok(Served::Done),
            },
            Ok(Note::Call(run, call_id, call)) => worker.call(&run, call_id, call)?,
            Ok(Note::Ceiling(run, asked)) => {
                if !worker.ceiling(&run, asked)? {
                    return Ok(Served::Ceiling);
                }
            }
            Ok(Note::Ended(run, ran)) => worker.ended(&run, ran)?,
            Err(RecvTimeoutError::Timeout) => {}
            // `worker.notes` keeps the channel open.
            Err(RecvTimeoutError::Disconnected) => return Ok(Served::Done),
        }
        if watched.elapsed() >= every {
            watched = Instant::now();
            worker.watch(watch)?;
        }
    }
}

impl<W: Write> Scripts<'_, W> {
    /// Writes a run's message if its gate lets it pass. The outer error is the channel's, the inner one the gate's or a
    /// cap's, which changes nothing.
    fn put(&mut self, run: &RunId, message: Message) -> Result<Result<(), WireError>, WireError> {
        match self.runs.send(run, message) {
            Ok(frame) => send(self.out, &frame).map(Ok),
            Err(refused) => Ok(Err(refused)),
        }
    }

    fn input(&mut self, bytes: &[u8]) -> Result<(), WireError> {
        match self.runs.receive(bytes)? {
            HostInput::Start {
                run,
                profile,
                payload,
            } => self.start(run, profile, payload)?,
            HostInput::ToolResult {
                run,
                call_id,
                outcome,
            } => {
                if let Some(script) = self.scripts.get(&run) {
                    let _ = script.inbox.send(Incoming::Reply(call_id, outcome));
                }
            }
            HostInput::Cancel { run, .. } => self.cancel(&run),
            HostInput::Dropped => {}
        }
        Ok(())
    }

    /// A computing script sees the flag at its next interrupt, a waiting one the message.
    fn cancel(&self, run: &RunId) {
        if let Some(script) = self.scripts.get(run) {
            script.cancel.store(true, Ordering::Relaxed);
            let _ = script.inbox.send(Incoming::Cancel);
        }
    }

    fn start(&mut self, run: RunId, profile: ProfileId, payload: Payload) -> Result<(), WireError> {
        let code = match payload {
            Payload::Javascript { code, .. } if profile == ProfileId::P0 => code,
            Payload::Javascript { .. } => {
                let refused = "conformance runs compiled fixtures only";
                let refused = body(ErrorCode::InvalidRequest, Stage::Running, refused);
                return self.refuse(&run, refused, true);
            }
            // A compiled fixture has a Worker of its own.
            Payload::NativeFixture { .. } => {
                return Err(WireError::Order("fixture beside scripts"));
            }
        };
        let (inbox, replies) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut link = Channel {
            run: run.clone(),
            notes: self.notes.clone(),
            replies,
        };
        let (over, over_run) = (self.notes.clone(), run.clone());
        let setup = Setup {
            run_id: run.clone(),
            cancel: cancel.clone(),
            cpu: Box::new(cpu::mine),
            over: Box::new(move |asked| {
                let _ = over.send(Note::Ceiling(over_run.clone(), asked));
            }),
        };
        let spawned = thread::Builder::new()
            .name("script".to_owned())
            .spawn(move || {
                let ran = js::run(&code, &mut link, setup);
                let _ = link.notes.send(Note::Ended(link.run.clone(), ran));
            });
        match spawned {
            Ok(thread) => {
                let script = Script {
                    inbox,
                    cancel,
                    thread,
                    abandoned: false,
                };
                self.scripts.insert(run, script);
                Ok(())
            }
            Err(_) => {
                let refused = "script thread";
                let refused = body(ErrorCode::ResourceLimitExceeded, Stage::Running, refused);
                self.refuse(&run, refused, false)
            }
        }
    }

    /// The end of a run that never had a script.
    fn refuse(&mut self, run: &RunId, error: ErrorBody, reusable: bool) -> Result<(), WireError> {
        // A new run's gate is open and both frames fit it.
        self.put(run, Message::Error(error))??;
        self.put(run, Message::Closed { reusable })?
    }

    fn call(&mut self, run: &RunId, call_id: u32, call: Call) -> Result<(), WireError> {
        let message = Message::ToolCall {
            call_id,
            server_id: call.server_id,
            tool_id: call.tool_id,
            arguments: call.arguments,
        };
        match self.put(run, message)? {
            // A call that crossed the run's Cancel or the watch's answer is dropped.
            Ok(()) | Err(WireError::Order("message after end")) => {}
            // The last safety net behind the script's own count: only this run ends.
            Err(e) => {
                let error = body(e.code(), Stage::Running, &e.to_string());
                let _ = self.put(run, Message::Error(error))?;
                self.cancel(run);
            }
        }
        Ok(())
    }

    /// Reports `js_heap` for a script parked in the allocator, with no `Closed`. False when no other script is left to
    /// go on.
    fn ceiling(&mut self, run: &RunId, asked: usize) -> Result<bool, WireError> {
        let observed = (asked as u64).min(Limit::MAX_OBSERVED);
        let error = ErrorBody {
            limit: Some(Limit {
                kind: LimitKind::JsHeap,
                observed,
            }),
            ..body(
                ErrorCode::ResourceLimitExceeded,
                Stage::Running,
                "engine memory limit exceeded",
            )
        };
        // A Cancel may have closed the gate; the script is parked all the same.
        let _ = self.put(run, Message::Error(error))?;
        if let Some(script) = self.scripts.get_mut(run) {
            script.abandoned = true;
        }
        Ok(self.scripts.values().any(|script| !script.abandoned))
    }

    /// The script's Result or Error, then `Closed`: its Runtime is closed by now.
    fn ended(&mut self, run: &RunId, ran: Ran) -> Result<(), WireError> {
        let Some(script) = self.scripts.remove(run) else {
            return Ok(());
        };
        let message = ran.end.map(|end| match end {
            Ok(output) => Message::Result { output },
            Err(error) => Message::Error(error),
        });
        if let Some(message) = message {
            // Sized before it is sent: a refused frame is gone, and a second copy of a large result would cost its
            // memory again.
            let envelope = Envelope {
                run_id: run.clone(),
                seq: 0,
                message,
            };
            let bytes = encoded_len(&envelope).ok();
            if let Err(e) = self.put(run, envelope.message)?
                // Behind the watch's answer nothing but `Closed` passes.
                && e != WireError::Order("message after end")
            {
                // A Result over the frame cap or over what the run's calls left of its output.
                let sized = matches!(e, WireError::FrameTooLarge | WireError::Limit(_));
                let error = ErrorBody {
                    limit: bytes.filter(|_| sized).map(|bytes| Limit {
                        kind: LimitKind::WorkerResultBytes,
                        observed: bytes as u64,
                    }),
                    ..body(e.code(), Stage::Running, "result not encodable")
                };
                self.put(run, Message::Error(error))??;
            }
        }
        let reusable = ran.reusable && !script.abandoned;
        self.put(run, Message::Closed { reusable })?
    }

    /// Reports `js_time` for a script that did not end by `at` of CPU time, in a built-in the interrupt never reaches.
    /// Its thread is left alone and its Worker takes nothing new (S5).
    fn watch(&mut self, at: Duration) -> Result<(), WireError> {
        let over: Vec<(RunId, Duration)> = self
            .scripts
            .iter()
            .filter(|(_, script)| !script.abandoned)
            .filter_map(|(run, script)| Some((run.clone(), cpu::of(&script.thread)?)))
            .filter(|(_, used)| *used >= at)
            .collect();
        for (run, used) in over {
            let error = ErrorBody {
                limit: Some(Limit {
                    kind: LimitKind::JsTime,
                    observed: used.as_millis().min(u128::from(Limit::MAX_OBSERVED)) as u64,
                }),
                ..body(
                    ErrorCode::ResourceLimitExceeded,
                    Stage::Running,
                    "engine time limit exceeded",
                )
            };
            if self.put(&run, Message::Error(error))?.is_ok()
                && let Some(script) = self.scripts.get_mut(&run)
            {
                script.abandoned = true;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve as worker_serve;
    use codemode_protocol::{
        CallOutcome, CancelReason, Json, Output, Side, decode, encode, limits, parse, write_frame,
    };
    use std::io;

    /// The read end of a channel, in place of the pipe from the other side.
    struct Pipe(Receiver<Vec<u8>>, io::Cursor<Vec<u8>>);

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            while self.1.position() as usize == self.1.get_ref().len() {
                match self.0.recv_timeout(Duration::from_secs(60)) {
                    Ok(chunk) => self.1 = io::Cursor::new(chunk),
                    Err(RecvTimeoutError::Disconnected) => return Ok(0),
                    Err(RecvTimeoutError::Timeout) => return Err(io::ErrorKind::TimedOut.into()),
                }
            }
            self.1.read(buf)
        }
    }

    struct Tap(Sender<Vec<u8>>);

    impl Write for Tap {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.0.send(buf.to_vec());
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn id(n: u32) -> RunId {
        RunId::parse(&format!("{n:032x}")).unwrap()
    }

    fn host_frame(run: &RunId, seq: u32, message: Message) -> Vec<u8> {
        let envelope = Envelope {
            run_id: run.clone(),
            seq,
            message,
        };
        let mut wire = Vec::new();
        let body = encode(&envelope, Side::Host).unwrap();
        write_frame(&mut wire, &body, limits::MAX_FRAME).unwrap();
        wire
    }

    fn start_message(profile: ProfileId, code: &str) -> Message {
        let payload = Payload::Javascript {
            code: code.to_owned(),
            input: Json::Null,
        };
        Message::Start { profile, payload }
    }

    fn json(text: &str) -> Json {
        parse(text.as_bytes()).unwrap()
    }

    /// The Host end of a Worker on a thread of its own.
    struct Host {
        to: Sender<Vec<u8>>,
        from: FrameReader<Pipe>,
        worker: JoinHandle<Result<Served, WireError>>,
        sent: BTreeMap<RunId, u32>,
        got: BTreeMap<RunId, u32>,
    }

    impl Host {
        fn over(
            serve: impl FnOnce(Pipe, Tap) -> Result<Served, WireError> + Send + 'static,
        ) -> Self {
            let (to, input) = mpsc::channel();
            let (output, from) = mpsc::channel();
            let input = Pipe(input, io::Cursor::default());
            let worker = thread::spawn(move || serve(input, Tap(output)));
            let from = Pipe(from, io::Cursor::default());
            Host {
                to,
                from: FrameReader::new(from, limits::MAX_FRAME, u64::MAX),
                worker,
                sent: BTreeMap::new(),
                got: BTreeMap::new(),
            }
        }

        /// The Worker as `main` runs it, after its Hello.
        fn new() -> Self {
            let mut host = Host::over(|input, mut out| worker_serve(&id(0), input, &mut out));
            assert!(matches!(host.next(), (run, Message::Hello { .. }) if run == id(0)));
            host.got.clear();
            host
        }

        /// The script loop with a watch of its own, its first run already taken.
        fn watching(watch: Duration, code: &str) -> Self {
            let mut runs = WorkerRuns::default();
            let frame = host_frame(&id(1), 0, start_message(ProfileId::P0, code));
            let Ok(HostInput::Start {
                run,
                profile,
                payload,
            }) = runs.receive(&frame[4..])
            else {
                panic!("start");
            };
            let mut host = Host::over(move |input, mut out| {
                let reader = FrameReader::new(input, limits::MAX_FRAME, u64::MAX);
                super::serve(reader, &mut out, runs, (run, profile, payload), watch)
            });
            host.sent.insert(id(1), 1);
            host
        }

        fn send(&mut self, run: u32, message: Message) {
            let seq = self.sent.entry(id(run)).or_default();
            self.to.send(host_frame(&id(run), *seq, message)).unwrap();
            *seq += 1;
        }

        fn start(&mut self, run: u32, code: &str) {
            self.send(run, start_message(ProfileId::P0, code));
        }

        fn reply(&mut self, run: u32, call_id: u32, result: &str) {
            let outcome = CallOutcome::Response(json(result));
            self.send(run, Message::ToolResult { call_id, outcome });
        }

        fn cancel(&mut self, run: u32) {
            let reason = CancelReason::Deadline;
            self.send(run, Message::Cancel { reason });
        }

        /// The next Worker frame, with its run's `seq` checked.
        fn next(&mut self) -> (RunId, Message) {
            let bytes = self.from.read_frame().unwrap().expect("output closed");
            let envelope = decode(&bytes, Side::Worker).unwrap();
            let seq = self.got.entry(envelope.run_id.clone()).or_default();
            assert_eq!(envelope.seq, *seq, "{envelope:?}");
            *seq += 1;
            (envelope.run_id, envelope.message)
        }

        /// The next `n` messages by run.
        fn take(&mut self, n: usize) -> BTreeMap<RunId, Vec<Message>> {
            let mut by_run: BTreeMap<RunId, Vec<Message>> = BTreeMap::new();
            for _ in 0..n {
                let (run, message) = self.next();
                by_run.entry(run).or_default().push(message);
            }
            by_run
        }

        /// Closes the input, checks that the Worker wrote nothing more and returns how it ended.
        fn close(mut self) -> Result<Served, WireError> {
            drop(self.to);
            let served = self.worker.join().unwrap();
            assert_eq!(self.from.read_frame(), Ok(None));
            served
        }
    }

    fn result(value: &str) -> Message {
        let output = Output {
            value: json(value),
            content: Vec::new(),
        };
        Message::Result { output }
    }

    fn closed(reusable: bool) -> Message {
        Message::Closed { reusable }
    }

    fn limit_of(message: &Message) -> (ErrorCode, LimitKind, u64) {
        let Message::Error(error) = message else {
            panic!("{message:?}");
        };
        let limit = error.limit.expect("limit");
        (error.code, limit.kind, limit.observed)
    }

    /// run-code-slice spec §3: one ToolCall per call, and the script goes on only with that call's ToolResult.
    #[test]
    fn tool_call_waits_for_its_tool_result_over_the_channel() {
        let mut host = Host::new();
        host.start(
            1,
            "(await tools.call('mock', 'echo', {a: 1})).structuredContent.a + 1",
        );
        let (run, call) = host.next();
        assert_eq!(run, id(1));
        assert!(
            matches!(&call, Message::ToolCall { call_id: 0, server_id, tool_id, .. } if server_id == "mock" && tool_id == "echo"),
            "{call:?}"
        );
        host.reply(1, 0, r#"{"content":[],"structuredContent":{"a":41}}"#);
        assert_eq!(host.next(), (id(1), result("42")));
        assert_eq!(host.next(), (id(1), closed(true)));
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// S5: eight scripts at once, each with its own Runtime; replies reach their own run in any order.
    #[test]
    fn eight_runs_share_nothing_and_their_frames_interleave() {
        let mut host = Host::new();
        for n in 1..=8 {
            host.start(n, &format!("globalThis.x = (globalThis.x ?? 0) + 1; Array.prototype.n = (Array.prototype.n ?? 0) + 1; const r = await tools.call('m', 'e', {{n: {n}}}); [globalThis.x, [].n, r.structuredContent]"));
        }
        let calls = host.take(8);
        assert_eq!(calls.len(), 8);
        for n in (1..=8).rev() {
            host.reply(
                n,
                0,
                &format!(r#"{{"content":[],"structuredContent":{n}}}"#),
            );
        }
        let ends = host.take(16);
        for n in 1..=8 {
            assert_eq!(ends[&id(n)], [result(&format!("[1,1,{n}]")), closed(true)]);
        }
        assert_eq!(host.close(), Ok(Served::Done));
    }

    #[test]
    fn a_ninth_open_run_ends_the_worker() {
        let mut host = Host::new();
        for n in 1..=8 {
            host.start(n, "await tools.call('m', 'e', {})");
        }
        host.take(8);
        host.start(9, "1");
        assert_eq!(host.close(), Err(WireError::Order("open runs")));
    }

    /// S2, S5: a Cancel ends its own run only, computing or waiting. S7: what is late for an ended run is dropped.
    #[test]
    fn cancel_ends_one_run_and_late_frames_of_an_ended_run_are_dropped() {
        let mut host = Host::new();
        let waits = "await tools.call('m', 'e', {}); 1";
        host.start(1, waits);
        host.start(2, "for (;;) {}");
        host.start(3, waits);
        host.take(2);
        host.cancel(1);
        assert_eq!(host.next(), (id(1), closed(true)));
        host.cancel(2);
        assert_eq!(host.next(), (id(2), closed(true)));
        // Both cross the Closed above.
        host.reply(1, 0, r#"{"content":[]}"#);
        host.cancel(2);
        host.reply(3, 0, r#"{"content":[]}"#);
        assert_eq!(host.next(), (id(3), result("1")));
        assert_eq!(host.next(), (id(3), closed(true)));
        host.start(4, "2");
        assert_eq!(host.next(), (id(4), result("2")));
        assert_eq!(host.next(), (id(4), closed(true)));
        host.reply(5, 0, r#"{"content":[]}"#);
        assert_eq!(host.close(), Err(WireError::Order("unknown run")));
    }

    /// S5: an idle Worker, and one with waiting scripts, ends when its input closes.
    #[test]
    fn a_closed_input_ends_the_worker_with_scripts_still_waiting() {
        let mut host = Host::new();
        host.start(1, "await tools.wait(3600000)");
        host.start(2, "await tools.call('m', 'e', {})");
        host.take(1);
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// S8: a stop at the mark closes the Worker (`reusable` false); a neighbour goes on and ends normally.
    #[test]
    fn a_stop_at_the_mark_closes_the_worker_and_a_neighbour_still_ends_normally() {
        let mut host = Host::new();
        host.start(1, "(await tools.call('m', 'e', {})).structuredContent");
        host.take(1);
        host.start(
            2,
            "const a = []; for (;;) a.push(new Array(64).fill(a.length));",
        );
        let (run, stopped) = host.next();
        assert_eq!(run, id(2));
        let (code, kind, _) = limit_of(&stopped);
        assert_eq!(
            (code, kind),
            (ErrorCode::ResourceLimitExceeded, LimitKind::JsHeap)
        );
        assert_eq!(host.next(), (id(2), closed(false)));
        host.reply(1, 0, r#"{"content":[],"structuredContent":41}"#);
        assert_eq!(host.next(), (id(1), result("41")));
        assert_eq!(host.next(), (id(1), closed(true)));
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// A Result over the frame cap is that run's limit error.
    #[test]
    fn an_oversize_result_leaves_the_worker_usable() {
        let mut host = Host::new();
        host.start(1, "'x'.repeat(1 << 20)");
        let (_, refused) = host.next();
        let (code, kind, observed) = limit_of(&refused);
        assert_eq!(
            (code, kind),
            (
                ErrorCode::ResourceLimitExceeded,
                LimitKind::WorkerResultBytes
            )
        );
        assert!(observed > u64::from(limits::MAX_FRAME));
        assert_eq!(host.next(), (id(1), closed(true)));
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// A script that waits for one reply and returns its value.
    const NEIGHBOUR: &str = "(await tools.call('m', 'e', {})).structuredContent";
    const FORTY_ONE: &str = r#"{"content":[],"structuredContent":41}"#;

    /// S5: one request over the ceiling sends `js_heap` for its run alone, with no `Closed`; a neighbour with a call
    /// open goes on. The Worker ends at once only when no other script is left.
    #[test]
    fn a_script_at_the_ceiling_ends_the_worker_only_when_it_is_the_last() {
        const LARGE: &str = "try { new ArrayBuffer(1 << 30) } catch (e) {} 'caught'";
        let heap = |(run, error): (RunId, Message), n: u32| {
            assert_eq!(run, id(n));
            let (code, kind, observed) = limit_of(&error);
            assert_eq!(
                (code, kind),
                (ErrorCode::ResourceLimitExceeded, LimitKind::JsHeap)
            );
            assert!(observed >= 1 << 30);
        };
        let mut host = Host::new();
        host.start(1, NEIGHBOUR);
        host.take(1);
        host.start(2, LARGE);
        heap(host.next(), 2);
        host.reply(1, 0, FORTY_ONE);
        assert_eq!(host.next(), (id(1), result("41")));
        assert_eq!(host.next(), (id(1), closed(true)));
        assert_eq!(host.close(), Ok(Served::Done));

        let mut host = Host::new();
        host.start(2, LARGE);
        heap(host.next(), 2);
        assert_eq!(host.close(), Ok(Served::Ceiling));

        // The last one not abandoned: the other is parked already when this one follows it.
        let mut host = Host::new();
        host.start(1, &format!("await tools.call('m', 'e', {{}}); {LARGE}"));
        host.take(1);
        host.start(2, LARGE);
        heap(host.next(), 2);
        host.reply(1, 0, FORTY_ONE);
        heap(host.next(), 1);
        assert_eq!(host.close(), Ok(Served::Ceiling));
    }

    /// S11: the reply that comes after the ceiling, to the parked script's own call, changes nothing.
    #[test]
    fn a_reply_to_a_script_at_the_ceiling_changes_nothing() {
        let mut host = Host::new();
        host.start(1, NEIGHBOUR);
        host.take(1);
        host.start(
            2,
            "tools.call('m', 'e', {}); await tools.wait(1); new ArrayBuffer(1 << 30)",
        );
        assert!(matches!(host.next(), (run, Message::ToolCall { .. }) if run == id(2)));
        assert!(matches!(host.next(), (run, Message::Error(_)) if run == id(2)));
        host.reply(2, 0, FORTY_ONE);
        host.reply(1, 0, FORTY_ONE);
        assert_eq!(host.next(), (id(1), result("41")));
        assert_eq!(host.next(), (id(1), closed(true)));
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// The ceiling behind a Cancel: nothing is sent, and the parked script still counts as gone.
    #[test]
    fn a_cancelled_script_at_the_ceiling_is_abandoned_without_a_frame() {
        let mut out = Vec::new();
        let mut worker = opened(&mut out);
        for n in [1, 2] {
            let script = Script {
                inbox: mpsc::channel().0,
                cancel: Arc::default(),
                thread: thread::spawn(|| {}),
                abandoned: false,
            };
            worker.scripts.insert(id(n), script);
        }
        let reason = CancelReason::User;
        let cancel = host_frame(&id(1), 1, Message::Cancel { reason });
        worker.runs.receive(&cancel[4..]).unwrap();
        assert_eq!(worker.ceiling(&id(1), 1), Ok(true));
        assert!(worker.scripts[&id(1)].abandoned);
        worker.scripts.remove(&id(2));
        assert_eq!(worker.ceiling(&id(1), 1), Ok(false));
        assert!(out.is_empty());
    }

    /// S8: a shared array makes a text of 24 MiB from a small heap. Its length is checked before it is parsed, and the
    /// neighbour goes on.
    #[test]
    fn a_text_over_the_frame_cap_is_refused_by_its_length() {
        // One string shared by every element: `["x..","x..",...]`.
        const WIDE: &str = "const b = Array(1024).fill('x'.repeat(24 << 10));";
        const TEXT: u64 = 1024 * (24576 + 3) + 1;
        let mut host = Host::new();
        host.start(1, NEIGHBOUR);
        host.take(1);
        // The completion value: the run ends.
        host.start(2, &format!("{WIDE} b"));
        let (_, refused) = host.next();
        let (_, kind, observed) = limit_of(&refused);
        assert_eq!((kind, observed), (LimitKind::WorkerResultBytes, TEXT));
        assert_eq!(host.next(), (id(2), closed(true)));
        // The structured value and the content of tools.result: thrown, caught, and the run completes.
        host.start(
            3,
            &format!(
                "{WIDE} const f = (make) => {{ try {{ make() }} catch (e) \
                 {{ return [e.code, e.limit, e.observed] }} }}; \
                 [f(() => tools.result([], b)), f(() => tools.result(b))]"
            ),
        );
        // `content` is measured before its blocks are checked.
        let caught = format!(r#"["ResourceLimitExceeded","worker_result_bytes",{TEXT}]"#);
        let both = format!("[{caught},{caught}]");
        assert_eq!(host.next(), (id(3), result(&both)));
        assert_eq!(host.next(), (id(3), closed(true)));
        // Call arguments: refused at the call, so nothing is sent. Their text is `{"b":...}`, counted on top of the frame
        // of the call before it.
        host.start(
            4,
            &format!(
                "{WIDE} const sent = tools.call('m', 'e', {{}}); try {{ await tools.call('m', 'e', {{b}}) }} \
                 catch (e) {{ await sent; [e.limit, e.observed] }}"
            ),
        );
        let (run_id, message) = host.next();
        assert!(
            run_id == id(4) && matches!(message, Message::ToolCall { .. }),
            "{message:?}"
        );
        // Its bytes on the wire, the length header included.
        let envelope = Envelope {
            run_id,
            seq: 0,
            message,
        };
        let counted = 4 + encode(&envelope, Side::Worker).unwrap().len() as u64;
        host.reply(4, 0, FORTY_ONE);
        let refused = format!(r#"["argument_bytes",{}]"#, counted + TEXT + 6);
        assert_eq!(host.next(), (id(4), result(&refused)));
        assert_eq!(host.next(), (id(4), closed(true)));
        host.reply(1, 0, FORTY_ONE);
        assert_eq!(host.next(), (id(1), result("41")));
        assert_eq!(host.next(), (id(1), closed(true)));
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// S5, S8: a built-in that asks no interrupt. The watch reports `js_time` for that run alone while seven others go
    /// on, and when the built-in ends after that only `Closed` follows.
    #[test]
    fn one_stuck_script_is_reported_and_seven_others_are_right() {
        let mut host = Host::watching(Duration::from_millis(300), STUCK);
        for n in 2..=8 {
            host.start(n, "(await tools.call('m', 'e', {})).structuredContent");
        }
        let mut calls = 0;
        let mut stuck = Vec::new();
        while calls < 7 || stuck.is_empty() {
            match host.next() {
                (run, Message::ToolCall { .. }) if run != id(1) => calls += 1,
                (run, message) if run == id(1) => stuck.push(message),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(stuck.len(), 1);
        let (code, kind, observed) = limit_of(&stuck[0]);
        assert_eq!(
            (code, kind),
            (ErrorCode::ResourceLimitExceeded, LimitKind::JsTime)
        );
        assert!(observed >= 300, "{observed}");
        for n in 2..=8 {
            host.reply(
                n,
                0,
                &format!(r#"{{"content":[],"structuredContent":{n}}}"#),
            );
        }
        let ends = host.take(15);
        for n in 2..=8 {
            assert_eq!(ends[&id(n)], [result(&n.to_string()), closed(true)]);
        }
        assert_eq!(ends[&id(1)], [closed(false)]);
        assert_eq!(host.close(), Ok(Served::Done));
    }

    /// Some seconds in one native loop.
    const STUCK: &str = "Array.prototype.includes.call({length: 1 << 24}, 1); 'late'";

    /// Only a JavaScript run starts beside others, and only outside conformance (the channel refuses that payload too).
    #[test]
    fn conformance_javascript_and_a_fixture_beside_scripts_are_refused() {
        let mut out = Vec::new();
        let mut worker = opened(&mut out);
        let payload = Payload::Javascript {
            code: "1".to_owned(),
            input: Json::Null,
        };
        worker
            .start(id(1), ProfileId::Conformance, payload)
            .unwrap();
        let fixture = Payload::NativeFixture {
            fixture_id: "smoke".to_owned(),
            input: Json::Null,
        };
        assert_eq!(
            worker.start(id(2), ProfileId::P0, fixture),
            Err(WireError::Order("fixture beside scripts"))
        );
        assert!(worker.scripts.is_empty());
        let sent = messages(&out);
        assert!(
            matches!(&sent[..], [Message::Error(e), Message::Closed { reusable: true }] if e.code == ErrorCode::InvalidRequest),
            "{sent:?}"
        );
    }

    /// A writer whose run 1 is open, with no script behind it.
    fn opened(out: &mut Vec<u8>) -> Scripts<'_, Vec<u8>> {
        let mut runs = WorkerRuns::default();
        let frame = host_frame(&id(1), 0, start_message(ProfileId::P0, "1"));
        runs.receive(&frame[4..]).unwrap();
        Scripts {
            out,
            runs,
            scripts: BTreeMap::new(),
            notes: mpsc::channel().0,
        }
    }

    fn messages(out: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::new(out, limits::MAX_FRAME, u64::MAX);
        std::iter::from_fn(|| reader.read_frame().unwrap())
            .map(|frame| decode(&frame, Side::Worker).unwrap().message)
            .collect()
    }

    /// The channel's cap is only the last safety net behind the script's own count: its refusal is that run's Error.
    #[test]
    fn a_tool_call_the_gate_refuses_ends_its_run_only() {
        let mut out = Vec::new();
        let mut worker = opened(&mut out);
        // The script behind it waits for a reply to a call that was never written: only a Cancel ends it.
        let (inbox, replies) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let script = Script {
            inbox,
            cancel: cancel.clone(),
            thread: thread::spawn(|| {}),
            abandoned: false,
        };
        worker.scripts.insert(id(1), script);
        let big = Json::String("x".repeat(limits::MAX_FRAME as usize));
        let call = Call {
            server_id: "s".to_owned(),
            tool_id: "t".to_owned(),
            arguments: Json::Object(vec![("a".to_owned(), big)]),
        };
        worker.call(&id(1), 0, call).unwrap();
        assert!(matches!(replies.try_recv(), Ok(Incoming::Cancel)));
        assert!(cancel.load(Ordering::Relaxed));
        let sent = messages(&out);
        assert!(
            matches!(&sent[..], [Message::Error(e)] if e.code == ErrorCode::ResourceLimitExceeded),
            "{sent:?}"
        );
    }
}

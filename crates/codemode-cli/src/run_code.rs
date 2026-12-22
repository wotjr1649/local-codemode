//! `codemode run-code --code FILE`(run-code-slice spec §2): 검증 → 잠금·probe → 준비 → 생성 → Hello → Ready → Start
//! (javascript, input null) → Mock Broker 중계 → 회수 → ExecutionResult JSON 한 줄. exit 0은 completed이면서 cleanup
//! verified일 때뿐이다. 이 change의 검증에서 이 명령에 넣는 JS는 검토된 고정 fixture 6개뿐이다(plan C-17).

use std::fs::File;
use std::io::Read;
use std::process::ExitCode;

use codemode_protocol::{
    CallState, Cleanup, ErrorBody, ErrorCode, ExecutionResult, FrameReader, HostSession, Json,
    Payload, Profile, RunStatus, Side, Stage, decode, limits,
};
use std::path::PathBuf;

use codemode_sandbox::windows::{
    WindowsBackend, clean_stale_runs, new_run_id, redact_io, state_root,
};
use codemode_sandbox::{
    Backend, Broker, CleanupReport, IsolatedWorker, Policy, ProcessRecord, Sandbox, SandboxError,
};

use crate::broker::{MockBroker, Registration};
use crate::doctor::{obj, text};
use crate::latch;

pub fn run(path: &str) -> ExitCode {
    let Ok(run_id) = new_run_id() else {
        eprintln!("RuntimeError: system RNG unavailable");
        return ExitCode::FAILURE;
    };
    let mut session = HostSession::new(run_id, Profile::P0);
    let cleanup = execute(&mut session, path);
    let result = session.finish(cleanup);
    let ok = result.status == RunStatus::Completed && result.cleanup == Cleanup::Verified;
    match result_json(&result).to_bytes() {
        Ok(bytes) => println!("{}", String::from_utf8_lossy(&bytes)),
        Err(error) => {
            eprintln!("{error:?}");
            return ExitCode::FAILURE;
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// 실패는 session에 원인을 남긴다. Worker를 만들지 않았으면 cleanup은 unknown이다.
fn execute(session: &mut HostSession, path: &str) -> Cleanup {
    execute_on(session, path, state_root(), admitted, WindowsBackend::new)
}

/// Probed: the orphan cleanup runs once, then a blocking lock refuses before anything is created (K7, K8; the same code
/// as conformance).
pub(crate) fn admitted(session: &mut HostSession) -> bool {
    admit_on(
        session,
        latch::at_start(|| clean_stale_runs().map(|stale| stale.removed)),
    )
}

/// [`admitted`] over the blocking lock names it found; a seam for tests.
pub(crate) fn admit_on(session: &mut HostSession, found: Option<latch::Refusal>) -> bool {
    let Some(refusal) = found else {
        return true;
    };
    refused(
        session,
        ErrorCode::CleanupFailed,
        Stage::Probed,
        refusal.message(),
    );
    false
}

/// execute의 본문. root·잠금 확인·backend는 시험 seam이다(가짜 backend로 검증 실패 때 backend 호출 0회를 센다).
fn execute_on<B: Backend>(
    session: &mut HostSession,
    path: &str,
    root: Result<PathBuf, &'static str>,
    admit: impl FnOnce(&mut HostSession) -> bool,
    backend: impl FnOnce() -> B,
) -> Cleanup {
    // Validated: 코드(UTF-8, 64 KiB)와 등록 파일. 실패하면 Worker 없이 rejected다.
    let code = match read_code(path) {
        Ok(code) => code,
        Err(reason) => {
            return refused(session, ErrorCode::InvalidRequest, Stage::Validated, reason);
        }
    };
    let registration = root.and_then(|root| Registration::load(&root));
    let broker = match registration {
        Ok(registration) => MockBroker(registration),
        Err(reason) => {
            return refused(session, ErrorCode::InvalidRequest, Stage::Validated, reason);
        }
    };
    launch(session, code, Json::Null, broker, admit, backend, &mut ())
}

/// The relay-only steps of [`launch`] (m2-run-code spec R3, R10); the defaults are the `run-code` path.
pub(crate) trait Steps {
    /// The policy this path runs under.
    fn policy(&self) -> Policy {
        Policy::P0
    }
    /// Where the sandbox writes down the processes it creates; `run-code` keeps no such record.
    fn recorder(&mut self) -> Option<ProcessRecord> {
        None
    }
    /// The cleanup verdict of a Worker that may have existed: unless Verified, `run-code` keeps the main lock.
    fn unverified(&mut self, session: &mut HostSession, cleanup: Cleanup) {
        record_latch(session, cleanup);
    }
    /// After prepare, right before spawn: false stops there (the step recorded why).
    fn before_spawn(&mut self, _session: &mut HostSession) -> bool {
        true
    }
    /// After Ready, right before Start: false stops before Start (the step recorded why).
    fn before_start(&mut self, _session: &mut HostSession) -> bool {
        true
    }
    /// A stop cause recorded before Start: true when the step recorded the outcome itself at stage.
    fn stopped(&mut self, _session: &mut HostSession, _stage: Stage) -> bool {
        false
    }
    /// A sandbox refusal before Start: true when a stop cause decided the outcome instead.
    fn refused(&mut self, session: &mut HostSession, error: &SandboxError) -> bool {
        self.stopped(session, error.stage)
    }
    /// After the cleanup verdict and the existing lock rules (`unverified`, the CTRL_CLOSE close lock).
    fn settled(&mut self, _cleanup: Cleanup) {}
    /// A spawn refusal recorded when the sandbox proves that backend entry was not reached: no Worker creation was
    /// attempted. Only that proof calls it.
    fn entry_not_reached(&mut self) {}
}

impl Steps for () {}

/// The run path after validation (run-code §2), shared by `run-code` and `relay`: latch and probe, prepare, spawn,
/// Hello, Ready, Start through run_bridged, reap.
pub(crate) fn launch<B: Backend>(
    session: &mut HostSession,
    code: String,
    input: Json,
    mut broker: impl Broker,
    admit: impl FnOnce(&mut HostSession) -> bool,
    backend: impl FnOnce() -> B,
    steps: &mut impl Steps,
) -> Cleanup {
    if !admit(session) {
        return Cleanup::Unknown;
    }
    let mut sandbox = Sandbox::new(backend());
    let run_id = session.run_id().clone();
    let policy = steps.policy();
    let prepared = sandbox
        .probe(policy.required())
        .and_then(|caps| sandbox.prepare(caps, policy, run_id.clone()));
    let spawned = match prepared {
        Ok(_) if !steps.before_spawn(session) => return Cleanup::Unknown,
        Ok(prepared) => {
            if let Some(record) = steps.recorder() {
                sandbox.record_processes(record);
            }
            sandbox.spawn(prepared)
        }
        Err(e) => Err(e),
    };
    let mut worker = match spawned {
        Ok(worker) => worker,
        Err(e) => {
            // 생성이 backend에서 실패해 부분 회수를 모르면 잠금 대상이다(conformance와 같다).
            if matches!(
                e.code,
                ErrorCode::IsolationSetupFailed | ErrorCode::PolicyNotEnforceable
            ) && e.stage == Stage::Bootstrapping
            {
                steps.unverified(session, Cleanup::Unknown);
            }
            refuse_with(session, e, steps);
            // Only the sandbox's own flag proves that no Worker creation was attempted.
            if !sandbox.backend_entered() {
                steps.entry_not_reached();
            }
            return Cleanup::Unknown;
        }
    };
    let payload = start_payload(code, input);
    exchange(
        &mut sandbox,
        &mut worker,
        session,
        payload,
        &mut broker,
        steps,
    );
    let report = sandbox.terminate_and_collect(worker);
    steps.unverified(session, report.cleanup);
    let cleanup = settle(session, report);
    steps.settled(cleanup);
    cleanup
}

fn refuse_with(session: &mut HostSession, e: SandboxError, steps: &mut impl Steps) {
    if !steps.refused(session, &e) {
        refuse(session, e);
    }
}

/// 회수 뒤 처리(run-code-fixes spec §1). 잠금은 [`Steps::unverified`]가 이미 처리했다. probe 뒤 드라이브가 바뀌었으면
/// (목록을 다시 읽지 못한 경우 포함) 실행을 `VerificationFailed`로 실패시킨다. 위반은 잠금을 쓰지 않는다. 먼저 있던
/// 원인과 취소는 `fail`·`finish`가 그대로 우선한다.
fn settle(session: &mut HostSession, report: CleanupReport) -> Cleanup {
    if report.violation {
        session.fail(body(
            ErrorCode::VerificationFailed,
            Stage::Reaped,
            "drive set changed",
        ));
    }
    report.cleanup
}

/// Hello → Ready → run_bridged. 원인은 session에 남는다.
fn exchange<B: Backend>(
    sandbox: &mut Sandbox<B>,
    worker: &mut IsolatedWorker<B::Process>,
    session: &mut HostSession,
    payload: Payload,
    broker: &mut impl Broker,
    steps: &mut impl Steps,
) {
    let Some(mut reader) = sandbox.worker_output(worker) else {
        session.fail(body(
            ErrorCode::IsolationSetupFailed,
            Stage::Bootstrapping,
            "no worker output",
        ));
        return;
    };
    let one_deadline = steps.policy().one_preparation_deadline();
    if one_deadline {
        sandbox.wake_on_stop(worker);
    }
    // Under one deadline a read that ran out is the preparation deadline, not a Worker fault.
    let expired = || {
        one_deadline
            .then(|| sandbox.preparation_expired(worker).err())
            .flatten()
    };
    if !hello(&mut reader, session, steps, expired) {
        return;
    }
    let ready = match sandbox.verify_ready(worker) {
        Ok(ready) => ready,
        Err(e) => return refuse_with(session, e, steps),
    };
    if !steps.before_start(session) {
        return;
    }
    if let Err(e) = sandbox.run_bridged(ready, session, payload, &mut reader, broker) {
        refuse_with(session, e, steps);
    }
}

/// Worker Hello 하나를 받아 session에 넘긴다.
fn hello(
    reader: &mut FrameReader<impl Read>,
    session: &mut HostSession,
    steps: &mut impl Steps,
    expired: impl FnOnce() -> Option<SandboxError>,
) -> bool {
    let envelope = match reader.read_frame() {
        Ok(Some(bytes)) => decode(&bytes, Side::Worker),
        // A stop cause recorded while the read waited decides the status; Worker frame faults stay failures.
        Ok(None)
        | Err(codemode_protocol::WireError::Io(_) | codemode_protocol::WireError::Truncated)
            if steps.stopped(session, Stage::Bootstrapping) =>
        {
            return false;
        }
        Ok(None) => {
            session.eof();
            return false;
        }
        Err(e @ codemode_protocol::WireError::Io(std::io::ErrorKind::TimedOut)) => {
            match expired() {
                Some(refusal) => {
                    refuse_with(session, refusal, steps);
                    return false;
                }
                None => Err(e),
            }
        }
        Err(e) => Err(e),
    };
    match envelope {
        Ok(envelope) => session.receive(envelope).is_ok(),
        Err(e) => {
            session.fail(ErrorBody {
                limit: reader.limit(),
                ..body(e.code(), Stage::Bootstrapping, &e.to_string())
            });
            false
        }
    }
}

/// spec §2: the `run-code` Start input is always null; the relay passes the run's input, null when absent.
fn start_payload(code: String, input: Json) -> Payload {
    Payload::Javascript { code, input }
}

/// FILE은 UTF-8이고 64 KiB 이하여야 한다.
fn read_code(path: &str) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take(limits::MAX_CODE as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| "code file unreadable")?;
    validate(bytes)
}

fn validate(bytes: Vec<u8>) -> Result<String, &'static str> {
    if bytes.len() > limits::MAX_CODE {
        return Err("code over 64 KiB");
    }
    String::from_utf8(bytes).map_err(|_| "code is not UTF-8")
}

pub(crate) fn body(code: ErrorCode, stage: Stage, message: &str) -> ErrorBody {
    ErrorBody {
        code,
        stage,
        message: message.to_owned(),
        limit: None,
    }
}

fn refused(session: &mut HostSession, code: ErrorCode, stage: Stage, reason: &str) -> Cleanup {
    session.fail(body(code, stage, reason));
    Cleanup::Unknown
}

fn refuse(session: &mut HostSession, e: SandboxError) {
    session.fail(ErrorBody {
        limit: e.limit,
        ..body(e.code, e.stage, "sandbox refused")
    });
}

fn write_latch(id: &str, rank: &str) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(write) = tests::LATCH_SEAM.with(|seam| seam.borrow().clone()) {
        return write(id, rank);
    }
    latch::Dir::runs().and_then(|mut dir| latch::record(&mut dir, latch::LATCH, id, rank))
}

/// 회수가 Verified가 아니면 지속 잠금에 덧붙인다(plan §2-22 a). 쓰지 못하면 그 원인을 남긴다.
fn record_latch(session: &mut HostSession, cleanup: Cleanup) {
    let rank = match cleanup {
        Cleanup::Verified => return,
        Cleanup::Failed => "Failed",
        // A one-run Worker is never `deferred`; an unchecked end latches like an unknown one.
        Cleanup::Unknown | Cleanup::Deferred => "Unknown",
    };
    let id = session.run_id().as_str().to_owned();
    if let Err(e) = write_latch(&id, rank) {
        let message = format!("cleanup latch not written: {}", redact_io(&e));
        session.fail(body(ErrorCode::CleanupFailed, Stage::Reaped, &message));
    }
}

/// ExecutionResult(ipc-protocol §4): {run_id, status, output, error, cleanup, calls}; an error carries its `limit`
/// when it has one (m2-run-code spec R4).
pub(crate) fn result_json(result: &ExecutionResult) -> Json {
    let status = match result.status {
        RunStatus::Completed => "completed",
        RunStatus::Rejected => "rejected",
        RunStatus::Cancelled => "cancelled",
        RunStatus::TimedOut => "timed_out",
        RunStatus::Failed => "failed",
    };
    let cleanup = match result.cleanup {
        Cleanup::Verified => "verified",
        Cleanup::Failed => "failed",
        Cleanup::Unknown => "unknown",
        Cleanup::Deferred => "deferred",
    };
    let error = |e: &Option<ErrorBody>| {
        e.as_ref().map_or(Json::Null, |e| {
            let mut pairs = vec![
                ("code", text(e.code.as_str())),
                ("stage", text(e.stage.as_str())),
                ("message", text(e.message.as_str())),
            ];
            if let Some(limit) = e.limit {
                pairs.push((
                    "limit",
                    obj(vec![
                        ("kind", text(limit.kind.as_str())),
                        ("observed", Json::Number(limit.observed.to_string())),
                    ]),
                ));
            }
            obj(pairs)
        })
    };
    let output = result.output.as_ref().map_or(Json::Null, |o| {
        obj(vec![
            ("value", o.value.clone()),
            ("content", Json::Array(o.content.clone())),
        ])
    });
    let calls = result
        .calls
        .iter()
        .map(|c| {
            let state = match c.state {
                CallState::NotDispatched => "not_dispatched",
                CallState::Dispatched => "dispatched",
                CallState::ResponseReceived => "response_received",
                CallState::CancelRequested => "cancel_requested",
                CallState::OutcomeUnknown => "outcome_unknown",
            };
            obj(vec![
                ("call_id", Json::Number(c.call_id.to_string())),
                ("state", text(state)),
                (
                    "rpc_error_code",
                    c.rpc_error_code
                        .map_or(Json::Null, |n| Json::Number(n.to_string())),
                ),
                ("error", error(&c.error)),
            ])
        })
        .collect();
    obj(vec![
        ("run_id", text(result.run_id.as_str())),
        ("status", text(status)),
        ("output", output),
        ("error", error(&result.error)),
        ("cleanup", text(cleanup)),
        ("calls", Json::Array(calls)),
    ])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use codemode_protocol::{CancelReason, Envelope, Message, Output, RunId};

    type LatchWrite = std::rc::Rc<dyn Fn(&str, &str) -> std::io::Result<()>>;

    thread_local! {
        /// Routes the main-latch write of `record_latch` to a test store on this thread; None uses the real path.
        pub(crate) static LATCH_SEAM: std::cell::RefCell<Option<LatchWrite>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Sets the main-latch seam until the guard drops.
    pub(crate) struct LatchSeam;

    impl LatchSeam {
        pub(crate) fn route(write: LatchWrite) -> Self {
            LATCH_SEAM.with(|seam| *seam.borrow_mut() = Some(write));
            Self
        }
    }

    impl Drop for LatchSeam {
        fn drop(&mut self) {
            LATCH_SEAM.with(|seam| *seam.borrow_mut() = None);
        }
    }

    /// 입력 검증은 Sandbox를 만들기 전이라 실패하면 backend prepare·spawn에 닿지 않는다.
    #[test]
    fn code_must_be_utf8_and_at_most_64_kib() {
        assert_eq!(validate(b"1".to_vec()), Ok("1".to_owned()));
        assert!(validate(vec![b'a'; limits::MAX_CODE]).is_ok());
        assert_eq!(
            validate(vec![b'a'; limits::MAX_CODE + 1]),
            Err("code over 64 KiB")
        );
        assert_eq!(validate(vec![0xff, 0xfe]), Err("code is not UTF-8"));
    }

    /// backend 호출을 모두 센다. probe에 필요한 기능을 보고하지 않아 준비 전에 멈춘다.
    #[derive(Default)]
    pub(crate) struct Counts {
        pub(crate) calls: usize,
        pub(crate) prepares: usize,
        pub(crate) spawned: usize,
    }

    pub(crate) struct Counting(pub(crate) std::rc::Rc<std::cell::RefCell<Counts>>);

    impl Counting {
        fn tick(&self) {
            self.0.borrow_mut().calls += 1;
        }
    }

    impl Backend for Counting {
        type Process = ();
        type Output = std::io::Empty;

        fn now(&mut self) -> std::time::Duration {
            self.tick();
            std::time::Duration::ZERO
        }
        fn host_info(&mut self) -> codemode_sandbox::HostInfo {
            self.tick();
            codemode_sandbox::HostInfo {
                release: codemode_sandbox::WindowsRelease::H25H2,
                build: 26200,
                revision: 9278,
                arch: codemode_sandbox::Arch::X64,
            }
        }
        fn capabilities(&mut self) -> Vec<codemode_sandbox::Capability> {
            self.tick();
            Vec::new()
        }
        fn observe_probe(&mut self, _: bool) -> bool {
            self.tick();
            false
        }
        fn prepare(&mut self, _: &Policy, _: &RunId) -> Result<(), codemode_sandbox::Fault> {
            self.tick();
            self.0.borrow_mut().prepares += 1;
            Err(codemode_sandbox::Fault::NotEnforceable)
        }
        fn spawn_fixed_worker(
            &mut self,
            _: &Policy,
            _: &RunId,
        ) -> Result<(), codemode_sandbox::Fault> {
            self.tick();
            self.0.borrow_mut().spawned += 1;
            Err(codemode_sandbox::Fault::NotEnforceable)
        }
        fn observe(&mut self, _: &()) -> codemode_sandbox::Observation {
            self.tick();
            codemode_sandbox::Observation {
                alive: false,
                supervised: false,
                enforced: Vec::new(),
            }
        }
        fn take_output(&mut self, _: &mut ()) -> Option<std::io::Empty> {
            self.tick();
            None
        }
        fn deliver(
            &mut self,
            _: &mut (),
            _: &[u8],
            _: std::time::Duration,
        ) -> codemode_sandbox::RunOutcome {
            self.tick();
            codemode_sandbox::RunOutcome::WorkerTerminated
        }
        fn cancel(&mut self, _: &mut (), _: &[u8], _: std::time::Duration) -> Option<bool> {
            self.tick();
            None
        }
        fn terminate(&mut self, _: ()) -> codemode_sandbox::Reap {
            self.tick();
            codemode_sandbox::Reap::default()
        }
    }

    /// 실행 한 번의 결과와 backend 호출 수. 잠금 확인은 통과시킨다(실제 잠금 파일에 닿지 않는다).
    fn counted(path: &str, root: Result<PathBuf, &'static str>) -> (ExecutionResult, Counts) {
        let counts = std::rc::Rc::new(std::cell::RefCell::new(Counts::default()));
        let shared = counts.clone();
        let run_id = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let mut session = HostSession::new(run_id, Profile::P0);
        let cleanup = execute_on(&mut session, path, root, |_| true, move || Counting(shared));
        let result = session.finish(cleanup);
        (
            result,
            std::rc::Rc::try_unwrap(counts).ok().unwrap().into_inner(),
        )
    }

    /// plan T-5: 입력(코드)·등록 검증이 실패하면 backend는 한 번도 불리지 않는다(probe·prepare·spawn 0회).
    /// 통과하는 입력은 backend에 닿아 세기가 실제로 동작함을 함께 보인다.
    #[test]
    fn failed_validation_never_reaches_the_backend() {
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            r"\tests\fixtures\run-code\echo.js"
        );
        // 등록 파일이 없는 루트: 허용 목록이 비어 검증은 통과한다.
        let empty_root = || {
            Ok(PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                r"\tests\fixtures\run-code"
            )))
        };
        for (path, root) in [("", empty_root()), (fixture, Err("state root unavailable"))] {
            let (result, counts) = counted(path, root);
            assert_eq!(result.status, RunStatus::Rejected, "{path}");
            let error = result.error.unwrap();
            assert_eq!(
                (error.code, error.stage),
                (ErrorCode::InvalidRequest, Stage::Validated)
            );
            assert_eq!(
                (counts.calls, counts.prepares, counts.spawned),
                (0, 0, 0),
                "{path}"
            );
        }
        // AC-9: without the required capabilities the run is refused MissingCapability at Probed with no spawn.
        let (result, counts) = counted(fixture, empty_root());
        assert!(counts.calls > 0);
        assert_eq!(counts.spawned, 0);
        let error = result.error.unwrap();
        assert_eq!(
            (error.code, error.stage),
            (ErrorCode::MissingCapability, Stage::Probed)
        );
    }

    /// Hello·Ready·Start까지 진행한 세션(terminal Result는 시험이 고른다).
    fn running_session() -> HostSession {
        let run_id = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let mut session = HostSession::new(run_id.clone(), Profile::P0);
        let hello = Message::Hello {
            worker_build_id: "fixed-smoke-1".into(),
        };
        session
            .receive(Envelope {
                run_id,
                seq: 0,
                message: hello,
            })
            .unwrap();
        session.mark_ready().unwrap();
        session
            .start(start_payload("1".to_owned(), Json::Null))
            .unwrap();
        session
    }

    fn finished_with_result(session: &mut HostSession) {
        let result = Message::Result {
            output: Output {
                value: Json::Null,
                content: vec![],
            },
        };
        session
            .receive(Envelope {
                run_id: session.run_id().clone(),
                seq: 0,
                message: result,
            })
            .unwrap();
        session
            .receive(Envelope {
                run_id: session.run_id().clone(),
                seq: 1,
                message: Message::Closed { reusable: false },
            })
            .unwrap();
    }

    /// 회수는 Verified이므로 잠금은 쓰이지 않는다(실제 잠금 파일에 닿지 않는다).
    fn verified(violation: bool) -> CleanupReport {
        CleanupReport {
            cleanup: Cleanup::Verified,
            violation,
        }
    }

    /// run-code-fixes spec §1: 회수 뒤 드라이브 집합이 바뀌었으면 완료된 실행도 실패다. 출력은 없고 회수는 그대로 Verified다.
    #[test]
    fn a_drive_violation_fails_a_completed_run_without_output() {
        let mut session = running_session();
        finished_with_result(&mut session);
        let cleanup = settle(&mut session, verified(true));
        assert_eq!(cleanup, Cleanup::Verified);
        let result = session.finish(cleanup);
        assert_eq!(result.status, RunStatus::Failed);
        assert!(result.output.is_none());
        assert_eq!(result.cleanup, Cleanup::Verified);
        let error = result.error.unwrap();
        assert_eq!(
            (error.code, error.stage, error.message.as_str()),
            (
                ErrorCode::VerificationFailed,
                Stage::Reaped,
                "drive set changed"
            )
        );
    }

    #[test]
    fn without_a_drive_violation_the_completed_run_stays_completed() {
        let mut session = running_session();
        finished_with_result(&mut session);
        let cleanup = settle(&mut session, verified(false));
        let result = session.finish(cleanup);
        assert_eq!(result.status, RunStatus::Completed);
        assert!(result.output.is_some() && result.error.is_none());
    }

    /// 먼저 있던 원인은 그대로 남고, 취소가 있으면 결과 상태는 cancelled·timed_out이다(위반은 원인이 없을 때만 error가 된다).
    #[test]
    fn an_earlier_cause_or_a_cancel_wins_over_the_drive_violation() {
        let mut session = running_session();
        finished_with_result(&mut session);
        session.fail(body(
            ErrorCode::ResourceLimitExceeded,
            Stage::Running,
            "earlier",
        ));
        let cleanup = settle(&mut session, verified(true));
        let result = session.finish(cleanup);
        assert_eq!(result.status, RunStatus::Failed);
        let error = result.error.unwrap();
        assert_eq!(
            (error.code, error.message.as_str()),
            (ErrorCode::ResourceLimitExceeded, "earlier")
        );
        for (reason, status) in [
            (CancelReason::User, RunStatus::Cancelled),
            (CancelReason::Deadline, RunStatus::TimedOut),
        ] {
            let mut session = running_session();
            session.cancel(reason).unwrap();
            let cleanup = settle(&mut session, verified(true));
            let result = session.finish(cleanup);
            assert_eq!(result.status, status);
            assert!(result.output.is_none());
        }
    }

    #[test]
    fn start_payload_carries_code_and_input() {
        assert_eq!(
            start_payload("1".to_owned(), Json::Null),
            Payload::Javascript {
                code: "1".to_owned(),
                input: Json::Null
            }
        );
    }

    /// m2-run-code spec R4: a Hello read refused by a frame cap keeps the reader's limit detail.
    #[test]
    fn hello_over_the_frame_cap_keeps_its_limit() {
        let bytes = (limits::MAX_FRAME + 1).to_be_bytes();
        let mut reader = FrameReader::new(&bytes[..], limits::MAX_FRAME, limits::MAX_WORKER_OUTPUT);
        let run_id = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let mut session = HostSession::new(run_id, Profile::P0);
        assert!(!hello(&mut reader, &mut session, &mut (), || None));
        let error = session.finish(Cleanup::Unknown).error.unwrap();
        assert_eq!(error.stage, Stage::Bootstrapping);
        assert!(error.limit.is_some(), "{error:?}");
    }

    /// m2-run-code spec R4: a limit detail reaches the ExecutionResult JSON of a run error and a call error.
    #[test]
    fn result_json_carries_the_limit_detail() {
        let run_id = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let mut session = HostSession::new(run_id, Profile::P0);
        session.fail(ErrorBody {
            limit: Some(codemode_protocol::Limit {
                kind: codemode_protocol::LimitKind::CodeBytes,
                observed: 65537,
            }),
            ..body(
                ErrorCode::InvalidRequest,
                Stage::Validated,
                "code over 64 KiB",
            )
        });
        let result = session.finish(Cleanup::Unknown);
        assert_eq!(
            result_json(&result).to_bytes().unwrap(),
            br#"{"run_id":"0123456789abcdef0123456789abcdef","status":"rejected","output":null,"error":{"code":"InvalidRequest","stage":"Validated","message":"code over 64 KiB","limit":{"kind":"code_bytes","observed":65537}},"cleanup":"unknown","calls":[]}"#
        );
    }

    #[test]
    fn rejected_validation_is_reported_without_output_and_exits_nonzero() {
        let run_id = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let mut session = HostSession::new(run_id, Profile::P0);
        let cleanup = refused(
            &mut session,
            ErrorCode::InvalidRequest,
            Stage::Validated,
            "code is not UTF-8",
        );
        let result = session.finish(cleanup);
        assert_eq!(result.status, RunStatus::Rejected);
        assert_eq!(
            result_json(&result).to_bytes().unwrap(),
            br#"{"run_id":"0123456789abcdef0123456789abcdef","status":"rejected","output":null,"error":{"code":"InvalidRequest","stage":"Validated","message":"code is not UTF-8"},"cleanup":"unknown","calls":[]}"#
        );
    }
}

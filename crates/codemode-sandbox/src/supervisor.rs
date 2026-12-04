//! probe → prepare → spawn → verify_ready → run → terminate_and_collect 수명주기.
//! 상태 타입은 비공개 생성자만 가지므로 검증 단계를 건너뛰고 payload를 보낼 수 없다.

use std::time::Duration;

use codemode_protocol::{
    Cleanup, ErrorCode, FrameReader, HostSession, Payload, RunId, Stage, WireError, limits,
};

use crate::{Capability, HostInfo, Policy, SandboxError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// 요구 정책을 이 환경에서 강제할 수 없다.
    NotEnforceable,
    /// 정책 적용·생성 과정이 실패했다.
    SetupFailed,
}

/// Host 자신의 OS 관측. Worker의 Hello/Ready 메시지로 대체하지 않는다.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Observation {
    pub alive: bool,
    /// Host 감독(부모 사망 시 회수 경로)이 이 Worker에 실제로 결합돼 있다.
    pub supervised: bool,
    /// 이 Worker에 실제로 적용된 것을 Host가 확인한 기능.
    pub enforced: Vec<Capability>,
}

/// None은 관측 불가(unknown).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reap {
    pub process_gone: Option<bool>,
    pub resources_released: Option<bool>,
}

/// Worker 출력은 전용 채널에서 protocol FrameReader가 길이·누계 검사 후 읽는다. 여기서 버퍼링하지 않는다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunOutcome {
    Finished,
    TimedOut,
    WorkerTerminated,
}

/// Native adapter 경계. B-03의 MXC 구현과 테스트용 fake가 구현한다.
/// shortcut: 생성 실패 시 부분 생성물 회수와 PreparedSandbox/IsolatedWorker drop 시 회수는
/// 아직 계약에 없다. B-03 adapter에서 kill-on-close·자원 해제 결과를 Fault/Reap로 보고하도록 확장한다.
pub trait Backend {
    type Process;
    /// Worker 출력 전용 채널의 바이트 스트림.
    type Output: std::io::Read;

    /// 단조 시계.
    fn now(&mut self) -> Duration;
    fn host_info(&mut self) -> HostInfo;
    /// Native 계층이 실제로 강제할 수 있다고 확인한 기능.
    fn capabilities(&mut self) -> Vec<Capability>;
    fn prepare(&mut self, policy: &Policy) -> Result<(), Fault>;
    /// 고정 Worker 이미지만 payload 없이 생성한다. run_id는 Worker Hello의 귀속에만 쓴다.
    fn spawn_fixed_worker(
        &mut self,
        policy: &Policy,
        run_id: &RunId,
    ) -> Result<Self::Process, Fault>;
    fn observe(&mut self, process: &Self::Process) -> Observation;
    /// 출력 채널을 한 번만 넘긴다.
    fn take_output(&mut self, process: &mut Self::Process) -> Option<Self::Output>;
    /// 검증된 Start 프레임 하나를 전용 채널로 보내고 종료/deadline까지 감독한다.
    fn deliver(
        &mut self,
        process: &mut Self::Process,
        start_frame: &[u8],
        deadline: Duration,
    ) -> RunOutcome;
    fn terminate(&mut self, process: Self::Process) -> Reap;
}

#[derive(Debug)]
pub struct Capabilities {
    verified: Vec<Capability>,
    validated_at: Duration,
}

#[derive(Debug)]
pub struct PreparedSandbox {
    policy: Policy,
    validated_at: Duration,
    run_id: RunId,
}

#[derive(Debug)]
#[must_use = "terminate_and_collect로 회수해야 한다"]
pub struct IsolatedWorker<P> {
    process: P,
    policy: Policy,
    validated_at: Duration,
    /// 이 Worker가 속한 실행. run은 같은 run_id의 HostSession만 받는다.
    run_id: RunId,
    used: bool,
}

impl<P> IsolatedWorker<P> {
    /// Host 관측(Job 지표 등)을 위한 읽기 전용 접근. 수명주기 단계를 건너뛰는 경로는 주지 않는다.
    pub fn process(&self) -> &P {
        &self.process
    }
}

/// Host가 Ready를 확인한 Worker. run에 한 번만 넘길 수 있다.
#[derive(Debug)]
pub struct ReadyWorker<'w, P> {
    worker: &'w mut IsolatedWorker<P>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CleanupReport {
    pub cleanup: Cleanup,
}

pub struct Sandbox<B> {
    backend: B,
}

fn error(code: ErrorCode, stage: Stage) -> SandboxError {
    SandboxError { code, stage }
}

fn fault(fault: Fault, stage: Stage) -> SandboxError {
    match fault {
        Fault::NotEnforceable => error(ErrorCode::PolicyNotEnforceable, stage),
        Fault::SetupFailed => error(ErrorCode::IsolationSetupFailed, stage),
    }
}

impl<B: Backend> Sandbox<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// 지원 Host와 required 기능을 확인한다. 하나라도 없으면 Worker를 만들지 않는다.
    pub fn probe(&mut self, required: &[Capability]) -> Result<Capabilities, SandboxError> {
        let validated_at = self.backend.now();
        if !self.backend.host_info().is_supported() {
            return Err(error(ErrorCode::UnsupportedHost, Stage::Probed));
        }
        let available = self.backend.capabilities();
        if required.iter().any(|c| !available.contains(c)) {
            return Err(error(ErrorCode::MissingCapability, Stage::Probed));
        }
        Ok(Capabilities {
            verified: required.to_vec(),
            validated_at,
        })
    }

    /// probe가 정책의 필수 기능을 모두 확인하지 않았으면 거부한다.
    pub fn prepare(
        &mut self,
        capabilities: Capabilities,
        policy: Policy,
        run_id: RunId,
    ) -> Result<PreparedSandbox, SandboxError> {
        if policy
            .required()
            .iter()
            .any(|c| !capabilities.verified.contains(c))
        {
            return Err(error(ErrorCode::PolicyNotEnforceable, Stage::Prepared));
        }
        self.backend
            .prepare(&policy)
            .map_err(|f| fault(f, Stage::Prepared))?;
        Ok(PreparedSandbox {
            policy,
            validated_at: capabilities.validated_at,
            run_id,
        })
    }

    /// 준비 deadline이 지났으면 Worker를 만들지 않는다.
    pub fn spawn(
        &mut self,
        prepared: PreparedSandbox,
    ) -> Result<IsolatedWorker<B::Process>, SandboxError> {
        if self.prepare_expired(prepared.validated_at, prepared.policy) {
            return Err(error(
                ErrorCode::ResourceLimitExceeded,
                Stage::Bootstrapping,
            ));
        }
        let process = self
            .backend
            .spawn_fixed_worker(&prepared.policy, &prepared.run_id)
            .map_err(|f| fault(f, Stage::Bootstrapping))?;
        Ok(IsolatedWorker {
            process,
            policy: prepared.policy,
            validated_at: prepared.validated_at,
            run_id: prepared.run_id,
            used: false,
        })
    }

    fn prepare_expired(&mut self, validated_at: Duration, policy: Policy) -> bool {
        self.backend.now().saturating_sub(validated_at) > policy.deadlines().prepare
    }

    /// Worker Hello·결과를 읽을 FrameReader. 한 번만 받을 수 있고 길이·누계는 protocol이 검사한다.
    pub fn worker_output(
        &mut self,
        worker: &mut IsolatedWorker<B::Process>,
    ) -> Option<FrameReader<B::Output>> {
        let output = self.backend.take_output(&mut worker.process)?;
        Some(FrameReader::new(
            output,
            limits::MAX_FRAME,
            limits::MAX_WORKER_OUTPUT,
        ))
    }

    /// Host 관측으로 Ready를 확정한다. 정책의 모든 필수 기능이 이 Worker에 적용됐음을 관측해야 한다.
    pub fn verify_ready<'w>(
        &mut self,
        worker: &'w mut IsolatedWorker<B::Process>,
    ) -> Result<ReadyWorker<'w, B::Process>, SandboxError> {
        if worker.used {
            return Err(error(ErrorCode::VerificationFailed, Stage::Ready));
        }
        let seen = self.backend.observe(&worker.process);
        // 관측이 끝난 시점까지 준비 deadline 안이어야 한다.
        if self.prepare_expired(worker.validated_at, worker.policy) {
            return Err(error(ErrorCode::ResourceLimitExceeded, Stage::Ready));
        }
        if !seen.alive {
            return Err(error(ErrorCode::WorkerTerminated, Stage::Ready));
        }
        let all_enforced = worker
            .policy
            .required()
            .iter()
            .all(|c| seen.enforced.contains(c));
        if !seen.supervised || !all_enforced {
            return Err(error(ErrorCode::VerificationFailed, Stage::Ready));
        }
        Ok(ReadyWorker { worker })
    }

    /// Ready 확인된 Worker에 HostSession이 검증한 Start 하나만 전달한다. session은 Worker Hello를 이미
    /// 받은 상태여야 하며, 이 호출이 Host Ready를 확정한다. 실행 deadline은 전달 시점부터 따로 잰다.
    pub fn run(
        &mut self,
        ready: ReadyWorker<'_, B::Process>,
        session: &mut HostSession,
        payload: Payload,
    ) -> Result<RunOutcome, SandboxError> {
        if session.run_id() != &ready.worker.run_id {
            return Err(error(ErrorCode::VerificationFailed, Stage::Ready));
        }
        session
            .mark_ready()
            .map_err(|_| error(ErrorCode::VerificationFailed, Stage::Ready))?;
        let frame = session.start(payload).map_err(|e| {
            let code = match e {
                WireError::Limit(_) | WireError::FrameTooLarge => ErrorCode::ResourceLimitExceeded,
                _ => ErrorCode::InvalidRequest,
            };
            error(code, Stage::Ready)
        })?;
        let worker = ready.worker;
        worker.used = true;
        let deadline = worker.policy.deadlines().run;
        let started = self.backend.now();
        let outcome = self.backend.deliver(&mut worker.process, &frame, deadline);
        if self.backend.now().saturating_sub(started) > deadline {
            return Ok(RunOutcome::TimedOut);
        }
        Ok(outcome)
    }

    /// 종료 명령의 성공만 보지 않고 프로세스 소멸과 자원 회수 관측을 함께 요구한다.
    pub fn terminate_and_collect(&mut self, worker: IsolatedWorker<B::Process>) -> CleanupReport {
        let deadline = worker.policy.deadlines().reap;
        let started = self.backend.now();
        let reap = self.backend.terminate(worker.process);
        let late = self.backend.now().saturating_sub(started) > deadline;
        let cleanup = match (reap.process_gone, reap.resources_released) {
            _ if late => Cleanup::Failed,
            (Some(true), Some(true)) => Cleanup::Verified,
            (Some(false), _) | (_, Some(false)) => Cleanup::Failed,
            _ => Cleanup::Unknown,
        };
        CleanupReport { cleanup }
    }
}

//! probe → prepare → spawn → verify_ready → run → terminate_and_collect 수명주기.
//! 상태 타입은 비공개 생성자만 가지므로 검증 단계를 건너뛰고 payload를 보낼 수 없다.

use std::io::{self, Read};
use std::time::Duration;

use codemode_protocol::{
    CallOutcome, CancelReason, Cleanup, ErrorBody, ErrorCode, FrameReader, HostSession, Json,
    Limit, LimitKind, Message, NATIVE_FIXTURES, Payload, Profile, RunId, Side, Stage, WireError,
    decode, limits,
};

use crate::{Capability, HostInfo, Policy, SandboxError, admit};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// 요구 정책을 이 환경에서 강제할 수 없다.
    NotEnforceable,
    /// 정책 적용·생성 과정이 실패했다.
    SetupFailed,
    /// A created process could not be written down, so a later start could not prove that it has ended.
    NotRecorded,
}

/// The process a [`ProcessRecord`] call names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessRole {
    Launcher,
    Worker,
}

/// Writes down a created process (role, process ID, creation time) before anything is sent to it. False stops the
/// start.
pub type ProcessRecord = Box<dyn FnMut(ProcessRole, u32, u64) -> bool>;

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
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Reap {
    pub process_gone: Option<bool>,
    pub resources_released: Option<bool>,
    /// 회수 때 다시 본 실행 조건이 probe 때와 달랐다([D-4] 문자 드라이브 집합). 회수 성공과 별개인 위반이다.
    pub violation: bool,
    /// 정지 순서([`stop`])가 돌아온 Backend 시각. 회수 deadline은 이 시각으로 판정한다(spec §6).
    pub stopped_at: Duration,
    /// 정지 순서 뒤 (3)(4)·드라이브 종류 확인에 걸린 시간. [`CHECK_BUDGET`]을 넘으면 미확인이다.
    pub checks: Duration,
}

/// 정지 순서 뒤 확인의 별도 예산(spec §6, plan §2-22 e). 넘으면 읽지 못함과 같이 미확인이고 실패는 아니다.
pub const CHECK_BUDGET: Duration = Duration::from_secs(5);

/// Host가 시작한 모든 launcher·외부 Job·Worker 종료의 전용 종료 코드(spec §6). launcher 자체 실패 코드(1바이트
/// 값·panic·NTSTATUS)와 Worker fixture 종료 코드와 겹치지 않으므로, launcher가 이 코드로 끝났으면 Host가 끝낸 것이다.
pub const HOST_STOP_EXIT: u32 = 0xC0DE;

/// Cancel 유예(spec §6, plan §2-20 h): Cancel을 보낸 뒤 Worker의 자체 종료를 기다리는 시간. Cancel 시각부터 잰 회수
/// deadline 안에 있고, 정지 순서의 launcher 자체 종료 대기는 그 뒤 남은 시간의 절반이다.
pub const CANCEL_GRACE: Duration = Duration::from_secs(1);

/// Host가 보낸 Cancel의 기록(spec §9 `host.cancel`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CancelRecord {
    pub reason: CancelReason,
    /// Start를 보낸 뒤 Cancel을 보내기까지 걸린 시간.
    pub sent_at: Duration,
    /// 프레임을 쓰기 스레드에 넘겼다. 거짓이면 유예 없이 정지 순서로 간다.
    pub sent: bool,
    /// 유예 안에 Worker가 스스로 끝났다.
    pub self_exit: bool,
}

/// spec §6 정지 순서의 OS 단계. Windows adapter가 구현하고 C-04 가짜 backend가 흉내 낸다.
pub trait StopSteps {
    /// 단조 시계.
    fn now(&mut self) -> Duration;
    /// Worker를 먼저 끝낸다(Ready 뒤 Worker 전용 Job, 그 전 외부 Job 소속·생성 시각을 확인한 Worker 핸들). Host가
    /// 끝냈으면 Some(true), 이미 끝나 있어 아무것도 하지 않았으면 Some(false), 식별하지 못했거나 끝내지 못했으면 None.
    fn stop_worker(&mut self) -> Option<bool>;
    /// launcher의 종료를 timeout까지 기다린다. 끝났으면 종료 코드, 아니거나 읽지 못하면 None.
    fn wait_launcher(&mut self, timeout: Duration) -> Option<u32>;
    /// 외부 Job을 [`HOST_STOP_EXIT`]로 끝낸다. 기다리지 않는다.
    fn kill_outer(&mut self);
    /// timeout 안에 (외부 Job 빔, launcher 종료 신호, Worker 종료 신호)를 각각 기다려 본다. 관측 실패는 None이다.
    fn wait_gone(&mut self, timeout: Duration) -> [Option<bool>; 3];
    /// Worker 종료 코드. 아직 돌거나 읽지 못하면 None.
    fn worker_exit(&mut self) -> Option<u32>;
}

/// 정지 순서의 기록(spec §6, §9 회수 세부).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stopped {
    /// Worker를 식별해 먼저 끝냈다(이미 끝났으면 생략).
    pub worker_identified: bool,
    /// Host가 살아 있던 Worker를 끝냈다(plan §2-20 h `worker_stopped`). 이미 끝나 있었으면 거짓이다. 외부 Job 종료
    /// 기록인 external_stop과 다르다.
    pub worker_stopped: bool,
    /// 외부 Job 종료 전에 관측한 launcher 종료 코드. 기다리는 동안 끝나지 않았으면 None.
    pub self_exit: Option<u32>,
    /// launcher의 자체 종료를 확인하지 못하고 Host가 끝냈다: 회수 deadline 절반 안에 끝나지 않았거나, Host가 직접
    /// 끝냈거나(전용 종료 코드), Worker를 식별하지 못해 기다리지 않았다. 외부 Job을 끝내기 전에 정한다.
    pub external_stop: bool,
    pub outer_empty: Option<bool>,
    pub launcher_gone: Option<bool>,
    pub worker_gone: Option<bool>,
    /// 정지 순서가 끝난 뒤 읽은 Worker 종료 코드(spec §9 `host.worker_exit`). Host가 끝냈으면 [`HOST_STOP_EXIT`]다.
    pub worker_exit: Option<u32>,
    /// 전체 회수 deadline을 넘겼다.
    pub late: bool,
}

impl Stopped {
    /// spec §6 (1): launcher가 외부 종료 전에 스스로 exit 0. 스스로 비0이면 false, 외부 종료·모름은 None.
    pub fn launcher_clean(&self) -> Option<bool> {
        match self.self_exit {
            _ if self.external_stop => None,
            Some(code) => Some(code == 0),
            None => None,
        }
    }

    /// spec §6 (2): deadline 안에 외부 Job이 비고 두 프로세스 객체가 끝났다. deadline 초과는 false다.
    pub fn gone(&self) -> Option<bool> {
        if self.late {
            return Some(false);
        }
        rank(&[self.outer_empty, self.launcher_gone, self.worker_gone])
    }
}

/// spec §6 판정 순위: 하나라도 거짓이면 실패(false), 그 밖에 하나라도 모르면 미확인(None), 모두 참이면 true.
pub fn rank(conditions: &[Option<bool>]) -> Option<bool> {
    if conditions.contains(&Some(false)) {
        return Some(false);
    }
    conditions.iter().all(|c| *c == Some(true)).then_some(true)
}

/// spec §6 정지 순서: Worker를 먼저 끝내고, 회수 deadline 절반 안에서 launcher의 자체 종료를 기다린 뒤, 외부 종료
/// 사실을 기록하고 외부 Job을 끝내 남은 deadline 안에서 Job 빔과 두 프로세스 종료를 기다린다. Worker를 식별하지
/// 못했으면 기다리지 않고 바로 외부 종료한다. 감독 위반·출력 초과·취소·timeout·정상 종료가 모두 이 절차를 쓴다.
/// deadline은 남은 회수 시간이다: Cancel 경로는 Cancel 시각부터 잰 회수 deadline에서 유예로 쓴 시간을 뺀 값이다.
pub fn stop(steps: &mut impl StopSteps, deadline: Duration) -> Stopped {
    let started = steps.now();
    let first = steps.stop_worker();
    let worker_identified = first.is_some();
    let self_exit = if worker_identified {
        steps.wait_launcher(deadline / 2)
    } else {
        None
    };
    let external_stop = self_exit.is_none_or(|code| code == HOST_STOP_EXIT);
    steps.kill_outer();
    let left = deadline.saturating_sub(steps.now().saturating_sub(started));
    let [outer_empty, launcher_gone, worker_gone] = steps.wait_gone(left);
    // 정지 순서 전에는 응답 없는 Worker가 아직 살아 있어 종료 코드가 없다.
    let worker_exit = steps.worker_exit();
    let late = steps.now().saturating_sub(started) > deadline;
    Stopped {
        worker_identified,
        worker_stopped: first == Some(true),
        self_exit,
        external_stop,
        outer_empty,
        launcher_gone,
        worker_gone,
        worker_exit,
        late,
    }
}

/// child-deny-launcher-exit 관측 창(plan §2-23 g): 의도한 launcher kill 뒤 launcher 종료 시각부터 이만큼만 Worker
/// 종료를 관측하고 그 뒤에 정지 순서를 시작한다. Worker 종료 시각이 launcher 종료+이 값 안이어야 한다.
pub const LAUNCHER_EXIT_WINDOW: Duration = Duration::from_millis(250);

/// [`launcher_kill_window`]의 OS 단계. Windows adapter가 구현하고 C-04 가짜 backend가 흉내 낸다.
pub trait LauncherKill {
    /// 단조 시계.
    fn now(&mut self) -> Duration;
    /// Host가 launcher를 전용 종료 코드로 직접 끝낸다.
    fn kill_launcher(&mut self);
    /// timeout 안에 launcher 종료를 관측하면 그 시각(now 기준). 못 보면 None.
    fn wait_launcher(&mut self, timeout: Duration) -> Option<Duration>;
    /// at까지 관측만 한다.
    fn sleep_until(&mut self, at: Duration);
    /// 정지 순서의 첫 단계(Worker 정지)를 시작한다.
    fn stop_worker(&mut self);
}

/// plan §2-23 g: launcher를 끝내고 그 종료+[`LAUNCHER_EXIT_WINDOW`] 창(delay 안)이 끝날 때까지 관측만 한 뒤에야
/// 정지 순서를 시작한다. launcher 종료를 delay 안에 못 보면 delay 끝까지 기다린다.
pub fn launcher_kill_window(steps: &mut impl LauncherKill, delay: Duration) {
    let started = steps.now();
    steps.kill_launcher();
    let limit = started + delay;
    let end = steps
        .wait_launcher(delay)
        .map_or(limit, |exit| (exit + LAUNCHER_EXIT_WINDOW).min(limit));
    steps.sleep_until(end);
    steps.stop_worker();
}

/// 콘솔 제어 처리기가 보는 실행 상태(plan §2-26 a). 진행 중 실행이 없으면 idle이다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Worker 생성부터 Start 전달 전까지.
    Starting,
    /// Start를 보낸 뒤 감독·Cancel까지.
    Running,
    /// 정지 순서와 회수 확인.
    Reaping,
}

/// 콘솔 제어 신호로 멈춘 실행의 오류 코드(plan §2-26 a: 신호 뒤 새 Worker 없음, starting은 payload 전 중단).
pub const SIGNAL_ABORT: ErrorCode = ErrorCode::RuntimeError;

/// What the Host sees of a shared Worker now (long-parallel-runs spec S5). The default is "unreadable", which starts
/// nothing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Inspection {
    /// The drive letters differ from the probe's, or could not be read.
    pub drives_changed: bool,
    /// The outer Job holds exactly the launcher and the Worker, and both run.
    pub intact: Option<bool>,
    /// The Worker's user time, readable after its end too.
    pub user_time: Option<Duration>,
}

/// Worker 출력은 전용 채널에서 protocol FrameReader가 길이·누계 검사 후 읽는다. 여기서 버퍼링하지 않는다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunOutcome {
    Finished,
    /// 실행 deadline에 Host가 deadline Cancel을 보냈다.
    TimedOut,
    /// Host 취소(user Cancel)를 보냈다. 시험 정책 cancel-user만 실행 중 Host 취소 시각을 둔다.
    Cancelled,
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
    /// 이 Backend가 실행마다 Host 관측으로 확인하는 기능([D-4] 실행별 관측분)만.
    fn capabilities(&mut self) -> Vec<Capability>;
    /// Probe-stage observation (K4, K11, P2-11): lock the images and read the lettered drives. False refuses the
    /// probe for both policies. `tested_kinds_only` is true for the product probe: a lettered drive of a kind outside
    /// the compiled tested set also refuses; the conformance probe passes false and gathers the evidence instead.
    fn observe_probe(&mut self, tested_kinds_only: bool) -> bool;
    /// run_id는 Worker 생성 전 실행 디렉터리 확인(spec §5)에만 쓴다.
    fn prepare(&mut self, policy: &Policy, run_id: &RunId) -> Result<(), Fault>;
    /// Where this backend's next spawn writes down its processes.
    fn record_processes(&mut self, _record: ProcessRecord) {}
    /// The instant the preparation deadline counts from, on [`Backend::now`]'s clock.
    fn prepare_origin(&mut self) -> Duration {
        self.now()
    }
    /// Lets a blocked read of this Worker's output end on a stop request, before Start too.
    fn wake_on_stop(&mut self, _process: &mut Self::Process) {}
    /// 고정 Worker 이미지만 payload 없이 생성한다. run_id는 Worker Hello의 귀속에만 쓴다.
    fn spawn_fixed_worker(
        &mut self,
        policy: &Policy,
        run_id: &RunId,
    ) -> Result<Self::Process, Fault>;
    fn observe(&mut self, process: &Self::Process) -> Observation;
    /// 출력 채널을 한 번만 넘긴다.
    fn take_output(&mut self, process: &mut Self::Process) -> Option<Self::Output>;
    /// 검증된 Start 프레임 하나를 전용 채널로 보내고 종료/deadline까지 감독한다. start_frame은 길이 헤더 없는 프레임
    /// 본문이고 backend가 길이 헤더를 붙여 보낸다.
    fn deliver(
        &mut self,
        process: &mut Self::Process,
        start_frame: &[u8],
        deadline: Duration,
    ) -> RunOutcome;
    /// Start 뒤 열어 둔 입력 채널로 Cancel 프레임 하나를 보내고(길이 헤더는 backend가 붙인다) grace 안에서 Worker의
    /// 자체 종료를 기다린다. 보내지 못했으면 None, 보냈으면 유예 안 자체 종료 여부다. backend의 회수 deadline은 이
    /// 호출 시점부터 잰다(spec §6).
    fn cancel(
        &mut self,
        process: &mut Self::Process,
        cancel_frame: &[u8],
        grace: Duration,
    ) -> Option<bool>;
    fn terminate(&mut self, process: Self::Process) -> Reap;
    /// conformance 동시 2 프로필 전용: 검증된 Start 프레임을 보내기만 하고 감독은 [`Backend::supervise`]에 맡긴다.
    /// start_frame은 길이 헤더 없는 프레임 본문이고 backend가 길이 헤더를 붙여 보낸다. 지원하지 않는 backend는 false이며
    /// 그 실행은 감독 없이 남지 않도록 거부된다.
    fn send(
        &mut self,
        _process: &mut Self::Process,
        _start_frame: &[u8],
        _deadline: Duration,
    ) -> bool {
        false
    }
    /// send로 보낸 실행을 종료/deadline까지 감독한다.
    fn supervise(&mut self, _process: &mut Self::Process) -> RunOutcome {
        RunOutcome::WorkerTerminated
    }
    /// run-code-slice spec §5: send가 연 입력 채널로 프레임 하나(ToolResult)를 보낸다. Cancel과 같은 채널이며 길이
    /// 헤더는 backend가 붙인다. 지원하지 않거나 보내지 못했으면 false다.
    fn write(&mut self, _process: &mut Self::Process, _frame: &[u8]) -> bool {
        false
    }
    /// run-code-slice T-4: 이 Worker의 출력 읽기를 중계용으로 바꾼다. 막힌 읽기가 콘솔 제어 신호면 TimedOut, 출력
    /// 예산 위반이면 QuotaExceeded로 깬다(plan §2-26 a). fixture·conformance 읽기는 부르지 않아 예전 그대로다.
    fn bridge(&mut self, _process: &mut Self::Process) {}
    /// Shared Worker: opens the input channel that [`Backend::write`] uses, lets output reads run for `lifetime` from
    /// now and no longer wakes them on a stop request.
    fn serve(&mut self, _process: &mut Self::Process, _lifetime: Duration) -> bool {
        false
    }
    /// Shared Worker: see [`Inspection`].
    fn inspect(&mut self, _process: &Self::Process) -> Inspection {
        Inspection::default()
    }
    /// Shared Worker: closes its input and waits up to `grace` for it to exit by itself.
    fn close_input(&mut self, _process: &mut Self::Process, _grace: Duration) {}
    /// plan §2-26 a: 실행 상태 전이를 콘솔 제어 처리기와 같은 잠금 아래 기록한다. starting·running은 신호가 이미
    /// 있으면 들어가지 않고 거짓이다. 콘솔 처리기가 없는 backend(C-04 가짜 포함)는 늘 참이다.
    fn enter(&mut self, _run_id: &RunId, _phase: Phase) -> bool {
        true
    }
    /// 콘솔 제어 신호가 왔다. deliver·supervise의 대기는 신호에 깨어 TimedOut으로 돌아온다.
    fn signalled(&mut self) -> bool {
        false
    }
    /// 회수 판정을 마친 실행을 상태에서 뺀다. CTRL_CLOSE close 잠금은 Verified일 때만 지우고, 쓰지 못했으면 Failed다.
    fn reaped(&mut self, _run_id: &RunId, cleanup: Cleanup) -> Cleanup {
        cleanup
    }
    /// The output pump limit that woke a bridged read with QuotaExceeded or ended supervision: which stream crossed
    /// and its byte count (m2-run-code spec R4). None when no pump crossed.
    fn output_limit(&mut self, _process: &Self::Process) -> Option<Limit> {
        None
    }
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
    pub(crate) process: P,
    pub(crate) policy: Policy,
    validated_at: Duration,
    /// 이 Worker가 속한 실행. run은 같은 run_id의 HostSession만 받는다.
    pub(crate) run_id: RunId,
    pub(crate) used: bool,
    /// 보낸 Cancel의 기록과 보낸 시각(backend 시계). 회수 deadline은 그 시각부터 잰다.
    cancel: Option<(CancelRecord, Duration)>,
}

impl<P> IsolatedWorker<P> {
    /// Host 관측(Job 지표 등)을 위한 읽기 전용 접근. 수명주기 단계를 건너뛰는 경로는 주지 않는다.
    pub fn process(&self) -> &P {
        &self.process
    }

    /// Host가 보낸 Cancel의 기록. 보내지 않았으면 None.
    pub fn cancel_record(&self) -> Option<CancelRecord> {
        self.cancel.map(|(record, _)| record)
    }
}

/// conformance 동시 2 프로필에서 Start를 보냈지만 감독을 아직 마치지 않은 실행. [`Sandbox::finish_conformance`]로
/// 끝낸다. Worker를 빌려 쥐므로 감독을 마치기 전에는 회수할 수 없다.
#[derive(Debug)]
#[must_use = "finish_conformance로 감독을 마쳐야 한다"]
pub struct StartedRun<'w, P> {
    worker: &'w mut IsolatedWorker<P>,
    started: Duration,
    deadline: Duration,
}

/// Host가 Ready를 확인한 Worker. run에 한 번만 넘길 수 있다.
#[derive(Debug)]
pub struct ReadyWorker<'w, P> {
    worker: &'w mut IsolatedWorker<P>,
}

impl<P> ReadyWorker<'_, P> {
    /// Host 관측(단계 사건 등)을 위한 읽기 전용 접근.
    pub fn process(&self) -> &P {
        &self.worker.process
    }
}

/// [`Sandbox::run_bridged`]의 도구 호출 처리(run-code-slice spec §4). 인가 입력은 server_id·tool_id뿐이라 annotations·
/// 도구 출력·Worker 표시는 서명 수준에서 권한에 닿지 못한다.
pub trait Broker {
    /// True when `dispatch` forwards the call to a peer that may still answer not_dispatched (the relay broker); the
    /// Sandbox then marks the call forwarded instead of dispatched (m2-run-code spec R6).
    const FORWARDS: bool;
    fn authorize(&self, server_id: &str, tool_id: &str) -> bool;
    /// Runs an authorized call after `mark_dispatched` or `mark_forwarded`, given the remaining run time. None means
    /// a stop abandoned the call: no completion is recorded and the stop cause picks the Cancel path.
    fn dispatch(
        &mut self,
        server_id: &str,
        tool_id: &str,
        arguments: &Json,
        remaining: Duration,
    ) -> Option<CallOutcome>;
    /// The recorded R10 stop cause as the Worker Cancel reason, kept by the broker's precedence (violation overrides,
    /// otherwise the first cause). None means no cause: a console signal, then the own deadline, apply.
    fn stop_cause(&self) -> Option<CancelReason> {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CleanupReport {
    pub cleanup: Cleanup,
    pub violation: bool,
}

/// [D-4] 시험 정책 진입 자격. 시험 정책의 probe·prepare·run은 이 값을 요구한다. 필드가 비공개라 리터럴로 만들 수
/// 없고, `open`은 CLI `conformance` 진입점만 부른다(workspace §2: 공개 run_code·Gateway 경로에 두지 않는다).
/// shortcut: 같은 crate 밖의 호출을 컴파일러가 막지는 못한다. Gateway 같은 후속 의존자가 생기면 의존 검사(C-06류)와
/// 리뷰로 `open` 호출처를 conformance 진입점 하나로 유지하고, 필요하면 cargo feature로 옮긴다.
#[derive(Debug)]
pub struct ConformanceEntry(());

impl ConformanceEntry {
    pub fn open() -> Self {
        Self(())
    }
}

pub struct Sandbox<B> {
    backend: B,
    /// spawn 성공 뒤 terminate_and_collect 전까지 살아 있는 Worker 수. Policy::max_workers 이상이면 새 실행을
    /// 거부한다(ipc-protocol §3 동시 Worker 한도). 회수하지 않고 버린 Worker는 계속 센다(fail-closed).
    active: u32,
    /// 살아 있는 Worker들의 정책 한도 중 가장 작은 값. 동시 프로필이 P0·다른 fixture Worker 옆에 붙지 못하게 한다.
    cap: u32,
    /// 한 번이라도 회수가 Verified가 아니었으면 이 Sandbox는 새 실행을 CleanupFailed로 거부한다(spec §6).
    cleanup_uncertain: bool,
    /// Whether the last `spawn` reached the backend's `spawn_fixed_worker`, the first point at which a Worker may exist
    /// (m2-followups spec R3). Per call: false at its start, true right before that call.
    backend_entered: bool,
}

fn error(code: ErrorCode, stage: Stage) -> SandboxError {
    SandboxError {
        code,
        stage,
        limit: None,
    }
}

/// 실행 중 Host 쪽 원인. message는 고정 문구나 WireError 요약뿐이다.
pub(crate) fn running(code: ErrorCode, message: &str) -> ErrorBody {
    ErrorBody {
        code,
        stage: Stage::Running,
        message: message.to_owned(),
        limit: None,
    }
}

/// Records a stop cause in the session (m2-run-code spec R10), a violation's failure included, and returns the run
/// outcome it selects.
pub(crate) fn record_stop(session: &mut HostSession, reason: CancelReason) -> RunOutcome {
    session.stopped(reason);
    match reason {
        CancelReason::Deadline => RunOutcome::TimedOut,
        CancelReason::Violation => {
            session.fail(running(ErrorCode::VerificationFailed, "relay violation"));
            RunOutcome::Cancelled
        }
        _ => RunOutcome::Cancelled,
    }
}

/// A Worker output cap crossed (ipc-protocol §3), with the crossing detail when it is known.
fn output_exceeded(limit: Option<Limit>) -> ErrorBody {
    ErrorBody {
        limit,
        ..running(
            ErrorCode::ResourceLimitExceeded,
            "worker output budget exceeded",
        )
    }
}

fn fault(fault: Fault, stage: Stage) -> SandboxError {
    match fault {
        Fault::NotEnforceable => error(ErrorCode::PolicyNotEnforceable, stage),
        Fault::SetupFailed => error(ErrorCode::IsolationSetupFailed, stage),
        Fault::NotRecorded => error(ErrorCode::CleanupFailed, stage),
    }
}

impl<B: Backend> Sandbox<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            active: 0,
            cap: 1,
            cleanup_uncertain: false,
            backend_entered: false,
        }
    }

    /// True when the last `spawn` called the backend's `spawn_fixed_worker`. False proves that no Worker creation was
    /// attempted by that call; no other evidence (stage, code, stop cause) does.
    pub fn backend_entered(&self) -> bool {
        self.backend_entered
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// backend 설정(CLI `conformance`의 시험 정책 deny 목록 등)을 바꾼다. 감독 상태는 건드리지 않는다.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Checks the required capabilities (K4); a missing one means no Worker is created. The product probe does not check
    /// the host build (K5).
    pub fn probe(&mut self, required: &[Capability]) -> Result<Capabilities, SandboxError> {
        self.probe_with(required, false)
    }

    /// [D-4] 시험 정책 probe. CLI `conformance` 명령만 부른다. 실행별 관측 기능만 확인한다. 결과로는 P0를 준비할 수 없다.
    pub fn probe_conformance(
        &mut self,
        _entry: &ConformanceEntry,
    ) -> Result<Capabilities, SandboxError> {
        self.probe_with(&crate::policy::PER_RUN, true)
    }

    fn probe_with(
        &mut self,
        required: &[Capability],
        conformance: bool,
    ) -> Result<Capabilities, SandboxError> {
        // 회수가 불확실하면 이후 probe 거부가 case를 refused로 바꾸지 못하게 기능 확인보다 먼저 거부한다.
        if self.cleanup_uncertain {
            return Err(error(ErrorCode::CleanupFailed, Stage::Probed));
        }
        let validated_at = self.backend.prepare_origin();
        // K5: only the conformance probe checks the host build (E-02); the product probe leaves it to `doctor`.
        if conformance && !self.backend.host_info().is_supported() {
            return Err(error(ErrorCode::UnsupportedHost, Stage::Probed));
        }
        let observed = self.backend.capabilities();
        // The image lock and the drive observation run for both policies; the tested drive kinds bind the product probe.
        if !self.backend.observe_probe(!conformance) {
            return Err(error(ErrorCode::MissingCapability, Stage::Probed));
        }
        admit(true, &observed, required).map_err(|c| error(c, Stage::Probed))?;
        Ok(Capabilities {
            verified: required.to_vec(),
            validated_at,
        })
    }

    /// probe가 정책의 필수 기능을 모두 확인하지 않았으면 거부한다. 일반 경로는 시험 정책을 받지 않는다.
    pub fn prepare(
        &mut self,
        capabilities: Capabilities,
        policy: Policy,
        run_id: RunId,
    ) -> Result<PreparedSandbox, SandboxError> {
        if policy.fixture().is_some() {
            return Err(error(ErrorCode::PolicyNotEnforceable, Stage::Prepared));
        }
        self.prepare_with(capabilities, policy, run_id)
    }

    /// [D-4] 시험 정책의 유일한 진입점. CLI `conformance` 명령만 부른다. Gateway 등 다른 경로는 부르지 않는다. 컴파일된 fixture ID 하나에 묶인 시험 정책을 여기서만 만든다.
    /// 이 준비물로 만든 Worker는 run_conformance로 그 fixture만 실행할 수 있다.
    pub fn prepare_conformance(
        &mut self,
        _entry: &ConformanceEntry,
        capabilities: Capabilities,
        fixture: &str,
        run_id: RunId,
    ) -> Result<PreparedSandbox, SandboxError> {
        let Some(fixture) = NATIVE_FIXTURES.iter().find(|f| **f == fixture) else {
            return Err(error(ErrorCode::InvalidRequest, Stage::Prepared));
        };
        self.prepare_with(capabilities, Policy::conformance(fixture), run_id)
    }

    fn prepare_with(
        &mut self,
        capabilities: Capabilities,
        policy: Policy,
        run_id: RunId,
    ) -> Result<PreparedSandbox, SandboxError> {
        // 동시 Worker 한도는 정책·backend를 건드리기 전에 본다.
        self.admit_worker(&policy, Stage::Prepared)?;
        if policy
            .required()
            .iter()
            .any(|c| !capabilities.verified.contains(c))
        {
            return Err(error(ErrorCode::PolicyNotEnforceable, Stage::Prepared));
        }
        self.backend
            .prepare(&policy, &run_id)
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
        self.backend_entered = false;
        // 둘 이상 준비한 경우에도 살아 있는 Worker가 한도면 Worker를 만들기 전에 거부한다.
        self.admit_worker(&prepared.policy, Stage::Bootstrapping)?;
        self.prepare_expired(prepared.validated_at, prepared.policy, Stage::Bootstrapping)?;
        // plan §2-26 a: 콘솔 제어 신호 뒤에는 새 Worker를 만들지 않는다.
        if !self.backend.enter(&prepared.run_id, Phase::Starting) {
            return Err(error(SIGNAL_ABORT, Stage::Bootstrapping));
        }
        // Set before the call so that no error, unwind or later edit can leave a possible entry unmarked.
        self.backend_entered = true;
        let process = self
            .backend
            .spawn_fixed_worker(&prepared.policy, &prepared.run_id)
            .map_err(|f| {
                // 실패한 생성의 부분 회수 결과는 보이지 않으므로 회수를 불확실로 본다(fail-closed).
                self.cleanup_uncertain = true;
                self.backend.reaped(&prepared.run_id, Cleanup::Unknown);
                fault(f, Stage::Bootstrapping)
            })?;
        self.cap = match self.active {
            0 => prepared.policy.max_workers(),
            _ => self.cap.min(prepared.policy.max_workers()),
        };
        self.active += 1;
        Ok(IsolatedWorker {
            process,
            policy: prepared.policy,
            validated_at: prepared.validated_at,
            run_id: prepared.run_id,
            used: false,
            cancel: None,
        })
    }

    fn admit_worker(&self, policy: &Policy, stage: Stage) -> Result<(), SandboxError> {
        if self.cleanup_uncertain {
            return Err(error(ErrorCode::CleanupFailed, stage));
        }
        if self.active >= policy.max_workers() || (self.active > 0 && self.active >= self.cap) {
            return Err(error(ErrorCode::ResourceLimitExceeded, stage));
        }
        Ok(())
    }

    /// The preparation deadline, with the `prepare_time` detail in milliseconds since validation (m2-run-code spec R4).
    fn prepare_expired(
        &mut self,
        validated_at: Duration,
        policy: Policy,
        stage: Stage,
    ) -> Result<(), SandboxError> {
        let spent = self.backend.now().saturating_sub(validated_at);
        if spent <= policy.deadlines().prepare {
            return Ok(());
        }
        Err(SandboxError {
            limit: Some(Limit {
                kind: LimitKind::PrepareTime,
                observed: spent.as_millis().min(u128::from(Limit::MAX_OBSERVED)) as u64,
            }),
            ..error(ErrorCode::ResourceLimitExceeded, stage)
        })
    }

    /// See [`Backend::record_processes`].
    pub fn record_processes(&mut self, record: ProcessRecord) {
        self.backend.record_processes(record);
    }

    /// See [`Backend::wake_on_stop`].
    pub fn wake_on_stop(&mut self, worker: &mut IsolatedWorker<B::Process>) {
        self.backend.wake_on_stop(&mut worker.process);
    }

    /// The preparation deadline now, for a wait that ran out before Ready.
    pub fn preparation_expired(
        &mut self,
        worker: &IsolatedWorker<B::Process>,
    ) -> Result<(), SandboxError> {
        self.prepare_expired(worker.validated_at, worker.policy, Stage::Bootstrapping)
    }

    /// Worker Hello·결과를 읽을 FrameReader. 한 번만 받을 수 있고 길이·누계는 protocol이 검사한다.
    pub fn worker_output(
        &mut self,
        worker: &mut IsolatedWorker<B::Process>,
    ) -> Option<FrameReader<B::Output>> {
        let output = self.backend.take_output(&mut worker.process)?;
        // A shared Worker's output is bounded by its runs, each charged in its own session.
        let total = match worker.policy.shared() {
            true => u64::MAX,
            false => limits::MAX_WORKER_OUTPUT,
        };
        Some(FrameReader::new(output, limits::MAX_FRAME, total))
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
        self.prepare_expired(worker.validated_at, worker.policy, Stage::Ready)?;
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
    /// 시험 정책 Worker와 시험 세션은 받지 않는다.
    pub fn run(
        &mut self,
        ready: ReadyWorker<'_, B::Process>,
        session: &mut HostSession,
        payload: Payload,
    ) -> Result<RunOutcome, SandboxError> {
        if ready.worker.policy.fixture().is_some() || session.profile() == Profile::CONFORMANCE {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        }
        // A shared Worker has no total output cap of its own; only [`crate::SharedWorker`] charges its runs.
        if ready.worker.policy.shared() {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        }
        self.deliver_start(ready, session, payload)
    }

    /// run-code-slice spec §5: run과 같은 거부 조건으로 Start 하나를 보낸 뒤 실행 deadline까지 Worker 프레임을 읽어
    /// session에 넘긴다. ToolCall은 broker 인가를 거쳐 ToolResult로 답한다(거부는 `not_dispatched`·
    /// `AuthorizationDenied`). terminal 메시지·EOF 뒤에는 supervise로 종료를 기다린다. deadline·콘솔 신호는 기존 Cancel
    /// 경로로, 프로토콜 위반·쓰기 실패·감독 종료는 session에 원인을 남기고 정지 순서(회수)로 간다.
    pub fn run_bridged(
        &mut self,
        ready: ReadyWorker<'_, B::Process>,
        session: &mut HostSession,
        payload: Payload,
        frames: &mut FrameReader<impl Read>,
        broker: &mut impl Broker,
    ) -> Result<RunOutcome, SandboxError> {
        if ready.worker.policy.fixture().is_some()
            || ready.worker.policy.shared()
            || session.profile() == Profile::CONFORMANCE
        {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        }
        let (worker, frame) = Self::start_frame(ready, session, payload)?;
        if !self.backend.enter(&worker.run_id, Phase::Running) {
            return Err(error(SIGNAL_ABORT, Stage::Ready));
        }
        let deadline = worker.policy.deadlines().run;
        let started = self.backend.now();
        self.backend.bridge(&mut worker.process);
        let mut relay_failed = false;
        let mut outcome = if self.backend.send(&mut worker.process, &frame, deadline) {
            match self.relay(worker, session, frames, broker, started, deadline) {
                Some(outcome) => {
                    relay_failed = outcome == RunOutcome::WorkerTerminated;
                    outcome
                }
                // A Worker that ran a script ends when its input closes (long-parallel-runs spec S7).
                None => {
                    self.backend.close_input(&mut worker.process, CANCEL_GRACE);
                    self.backend.supervise(&mut worker.process)
                }
            }
        } else {
            RunOutcome::WorkerTerminated
        };
        if self.backend.now().saturating_sub(started) > deadline {
            outcome = RunOutcome::TimedOut;
        }
        // m2-run-code spec R10: a recorded relay cause, else a console signal (user), else the own deadline.
        let cause = broker
            .stop_cause()
            .or_else(|| self.backend.signalled().then_some(CancelReason::User));
        // A cause recorded as supervision returned on its own still decides the run. The Worker has ended, so no
        // Cancel frame is sent.
        let stopped = match (outcome, cause) {
            (RunOutcome::Finished | RunOutcome::WorkerTerminated, Some(reason)) => {
                Some(record_stop(session, reason))
            }
            _ => None,
        };
        if outcome == RunOutcome::WorkerTerminated {
            session.fail(match self.backend.output_limit(&worker.process) {
                Some(limit) => output_exceeded(Some(limit)),
                None => running(ErrorCode::WorkerTerminated, "worker stopped by supervision"),
            });
        }
        Ok(match stopped {
            Some(outcome) => outcome,
            None => self.cancel_if_due(worker, session, outcome, started, cause, !relay_failed),
        })
    }

    /// run_bridged의 중계. None은 terminal 메시지나 EOF까지 받았다는 뜻이다(감독이 종료를 기다린다). Some은 그 결과로
    /// 바로 끝낸다: TimedOut(deadline·신호)은 Cancel 경로, WorkerTerminated는 session에 원인을 남긴 위반이다.
    fn relay<Br: Broker>(
        &mut self,
        worker: &mut IsolatedWorker<B::Process>,
        session: &mut HostSession,
        frames: &mut FrameReader<impl Read>,
        broker: &mut Br,
        started: Duration,
        deadline: Duration,
    ) -> Option<RunOutcome> {
        loop {
            // backend의 출력은 실행 deadline까지만 기다린다(TimedOut).
            let read = frames.read_frame();
            if self.backend.signalled()
                || broker.stop_cause().is_some()
                || self.backend.now().saturating_sub(started) > deadline
                || read == Err(WireError::Io(io::ErrorKind::TimedOut))
            {
                return Some(RunOutcome::TimedOut);
            }
            let envelope = match read.map(|bytes| bytes.map(|b| decode(&b, Side::Worker))) {
                Ok(None) => {
                    session.eof();
                    return None;
                }
                Ok(Some(Ok(envelope))) => envelope,
                // 중계 읽기가 출력 예산 위반으로 깼다(Backend::bridge). 결과/진단 누계 초과는 즉시 실패다(ipc-protocol §3).
                Err(WireError::Io(io::ErrorKind::QuotaExceeded)) => {
                    session.fail(output_exceeded(self.backend.output_limit(&worker.process)));
                    return Some(RunOutcome::WorkerTerminated);
                }
                Ok(Some(Err(e))) | Err(e) => {
                    session.fail(ErrorBody {
                        limit: frames.limit(),
                        ..running(e.code(), &e.to_string())
                    });
                    return Some(RunOutcome::WorkerTerminated);
                }
            };
            let call = match &envelope.message {
                Message::ToolCall {
                    call_id,
                    server_id,
                    tool_id,
                    arguments,
                } => Some((
                    *call_id,
                    server_id.clone(),
                    tool_id.clone(),
                    arguments.clone(),
                )),
                _ => None,
            };
            // receive는 위반을 session에 기록한다. ToolCall이 아니면 terminal 메시지뿐이다(Hello 재전송 등은 위반).
            if session.receive(envelope).is_err() {
                return Some(RunOutcome::WorkerTerminated);
            }
            let Some((call_id, server_id, tool_id, arguments)) = call else {
                // A run ends with `Closed`, not with its Result or Error.
                if session.closed().is_some() {
                    return None;
                }
                continue;
            };
            let outcome = if !broker.authorize(&server_id, &tool_id) {
                CallOutcome::NotDispatched(running(
                    ErrorCode::AuthorizationDenied,
                    "tool not authorized",
                ))
            } else {
                let marked = if Br::FORWARDS {
                    session.mark_forwarded(call_id)
                } else {
                    session.mark_dispatched(call_id)
                };
                if marked.is_err() {
                    session.fail(running(ErrorCode::VerificationFailed, "dispatch refused"));
                    return Some(RunOutcome::WorkerTerminated);
                }
                let remaining = deadline.saturating_sub(self.backend.now().saturating_sub(started));
                match broker.dispatch(&server_id, &tool_id, &arguments, remaining) {
                    Some(outcome) => outcome,
                    // A stop abandoned the call: no completion is recorded.
                    None => return Some(RunOutcome::TimedOut),
                }
            };
            match session.tool_result(call_id, outcome) {
                Ok(Some(frame)) if self.backend.write(&mut worker.process, &frame) => {}
                Ok(_) => {
                    session.fail(running(
                        ErrorCode::WorkerTerminated,
                        "tool result not delivered",
                    ));
                    return Some(RunOutcome::WorkerTerminated);
                }
                // 브리지 누계 초과 등은 session이 이미 위반으로 기록했다. 첫 원인이 남는다.
                Err(e) => {
                    session.fail(running(e.code(), &e.to_string()));
                    return Some(RunOutcome::WorkerTerminated);
                }
            }
        }
    }

    /// [D-4] 시험 정책 Worker에 준비 때 고른 fixture 하나만 보낸다. CLI `conformance` 명령만 부른다. payload를 받지 않으므로 JavaScript나 다른
    /// fixture를 실을 수 없다. 세션은 Profile::CONFORMANCE여야 한다.
    pub fn run_conformance(
        &mut self,
        _entry: &ConformanceEntry,
        ready: ReadyWorker<'_, B::Process>,
        session: &mut HostSession,
        input: Json,
    ) -> Result<RunOutcome, SandboxError> {
        let Some(fixture) = ready.worker.policy.fixture() else {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        };
        if session.profile() != Profile::CONFORMANCE {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        }
        let payload = Payload::NativeFixture {
            fixture_id: fixture.to_owned(),
            input,
        };
        self.deliver_start(ready, session, payload)
    }

    /// [D-4] conformance 동시 2 프로필(plan §2-15) 전용: 준비 때 고른 fixture의 Start만 보내고 감독은
    /// [`Sandbox::finish_conformance`]로 미룬다. 그 사이 다른 Worker의 실행을 끝까지 돌릴 수 있다. 동시 프로필이 아닌
    /// Worker는 받지 않는다. CLI `conformance` 명령만 부른다.
    pub fn start_conformance<'w>(
        &mut self,
        _entry: &ConformanceEntry,
        ready: ReadyWorker<'w, B::Process>,
        session: &mut HostSession,
        input: Json,
    ) -> Result<StartedRun<'w, B::Process>, SandboxError> {
        let policy = ready.worker.policy;
        let Some(fixture) = policy.fixture() else {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        };
        if policy.max_workers() < 2 || session.profile() != Profile::CONFORMANCE {
            return Err(error(ErrorCode::InvalidRequest, Stage::Ready));
        }
        let payload = Payload::NativeFixture {
            fixture_id: fixture.to_owned(),
            input,
        };
        let (worker, frame) = Self::start_frame(ready, session, payload)?;
        // starting에서 신호를 받았으면 payload 전에 멈춘다.
        if !self.backend.enter(&worker.run_id, Phase::Running) {
            return Err(error(SIGNAL_ABORT, Stage::Ready));
        }
        let deadline = policy.deadlines().run;
        let started = self.backend.now();
        if !self.backend.send(&mut worker.process, &frame, deadline) {
            return Err(error(ErrorCode::PolicyNotEnforceable, Stage::Ready));
        }
        Ok(StartedRun {
            worker,
            started,
            deadline,
        })
    }

    /// start_conformance로 보낸 실행을 종료/deadline까지 감독한다. deadline은 Start를 보낸 시점부터 잰다. deadline에는
    /// 그 실행의 session으로 deadline Cancel을 보낸다(spec §6).
    pub fn finish_conformance(
        &mut self,
        run: StartedRun<'_, B::Process>,
        session: &mut HostSession,
    ) -> RunOutcome {
        let mut outcome = self.backend.supervise(&mut run.worker.process);
        if self.backend.now().saturating_sub(run.started) > run.deadline {
            outcome = RunOutcome::TimedOut;
        }
        // running에서 받은 신호는 기존 user Cancel 경로로 넘긴다(plan §2-26 a).
        let user = self.backend.signalled().then_some(CancelReason::User);
        self.cancel_if_due(run.worker, session, outcome, run.started, user, true)
    }

    /// Plan §2-20 h: on a stop (TimedOut) sends the session's one Cancel frame and waits for the Worker's own exit
    /// within the grace. The Cancel reason is the stop cause (m2-run-code spec R10), or deadline when none was
    /// recorded. The cause is recorded in the session even when no Cancel frame can be produced any more (after a
    /// terminal message), and a violation is recorded before the stop sequence. Supervision violations, output
    /// overruns, crashes and normal ends go straight to the stop sequence without a Cancel.
    fn cancel_if_due(
        &mut self,
        worker: &mut IsolatedWorker<B::Process>,
        session: &mut HostSession,
        outcome: RunOutcome,
        started: Duration,
        cause: Option<CancelReason>,
        // False after a relay failure: that Worker gets no Cancel and no grace.
        may_send: bool,
    ) -> RunOutcome {
        if outcome != RunOutcome::TimedOut {
            return outcome;
        }
        let reason = cause.unwrap_or(CancelReason::Deadline);
        let at = self.backend.now();
        let frame = may_send.then(|| session.cancel(reason).ok()).flatten();
        let self_exit = frame.and_then(|frame| {
            self.backend
                .cancel(&mut worker.process, &frame, CANCEL_GRACE)
        });
        let record = CancelRecord {
            reason,
            sent_at: at.saturating_sub(started),
            sent: self_exit.is_some(),
            self_exit: self_exit == Some(true),
        };
        worker.cancel = Some((record, at));
        record_stop(session, reason)
    }

    /// Ready 확정과 Start 프레임 생성. 성공하면 Worker를 사용됨으로 표시한다.
    fn start_frame<'w>(
        ready: ReadyWorker<'w, B::Process>,
        session: &mut HostSession,
        payload: Payload,
    ) -> Result<(&'w mut IsolatedWorker<B::Process>, Vec<u8>), SandboxError> {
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
        Ok((worker, frame))
    }

    fn deliver_start(
        &mut self,
        ready: ReadyWorker<'_, B::Process>,
        session: &mut HostSession,
        payload: Payload,
    ) -> Result<RunOutcome, SandboxError> {
        let (worker, frame) = Self::start_frame(ready, session, payload)?;
        // starting에서 신호를 받았으면 payload 전에 멈춘다(plan §2-26 a).
        if !self.backend.enter(&worker.run_id, Phase::Running) {
            return Err(error(SIGNAL_ABORT, Stage::Ready));
        }
        let deadline = worker.policy.deadlines().run;
        // cancel-user 시험 정책만 실행 deadline 전의 Host 취소 시각을 둔다.
        let user = worker
            .policy
            .user_cancel_after()
            .filter(|at| *at < deadline);
        let watch = user.unwrap_or(deadline);
        let started = self.backend.now();
        let mut outcome = self.backend.deliver(&mut worker.process, &frame, watch);
        if self.backend.now().saturating_sub(started) > watch {
            outcome = RunOutcome::TimedOut;
        }
        // running에서 받은 콘솔 제어 신호(대기가 깨어 TimedOut)는 기존 user Cancel 경로로 넘긴다(plan §2-26 a).
        let user = (user.is_some() || self.backend.signalled()).then_some(CancelReason::User);
        Ok(self.cancel_if_due(worker, session, outcome, started, user, true))
    }

    /// 종료 명령의 성공만 보지 않고 프로세스 소멸과 자원 회수 관측을 함께 요구한다.
    pub fn terminate_and_collect(&mut self, worker: IsolatedWorker<B::Process>) -> CleanupReport {
        let deadline = worker.policy.deadlines().reap;
        // Cancel을 보냈으면 회수 deadline은 그 시각부터 잰다(유예 포함, spec §6).
        let started = match worker.cancel {
            Some((record, at)) if record.sent => at,
            _ => self.backend.now(),
        };
        // reaping은 신호 뒤에도 들어가 회수를 계속한다.
        self.backend.enter(&worker.run_id, Phase::Reaping);
        let run_id = worker.run_id;
        let reap = self.backend.terminate(worker.process);
        self.active = self.active.saturating_sub(1);
        // 회수 deadline은 정지 순서가 돌아온 시점으로 판정한다. 그 뒤 확인의 소요 시간만으로 실패가 되지 않는다.
        let late = reap.stopped_at.saturating_sub(started) > deadline;
        let released = match reap.resources_released {
            Some(true) if reap.checks > CHECK_BUDGET => None,
            released => released,
        };
        let cleanup = match (reap.process_gone, released) {
            _ if late => Cleanup::Failed,
            (Some(true), Some(true)) => Cleanup::Verified,
            (Some(false), _) | (_, Some(false)) => Cleanup::Failed,
            _ => Cleanup::Unknown,
        };
        let cleanup = self.backend.reaped(&run_id, cleanup);
        if cleanup != Cleanup::Verified {
            self.cleanup_uncertain = true;
        }
        CleanupReport {
            cleanup,
            violation: reap.violation,
        }
    }
}

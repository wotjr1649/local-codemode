//! 정책·capability·수명주기 감독 계약(spec §2–5). Windows Native adapter는 `windows` 모듈의
//! Backend로 구현하며, 필수 기능을 확인하기 전에는 Worker를 만들지 않는다.

mod policy;
mod shared;
mod supervisor;
#[cfg(windows)]
pub mod windows;

pub use policy::{
    Arch, Capability, Deadlines, HINT_LATEST_UPDATE, HostInfo, Policy, Precheck,
    SHARED_COMMIT_BYTES, TableState, WindowsRelease, admit, credited,
};
pub use shared::{
    Command, Commands, Core, Inbox, SharedWorker, WORKER_AGE, WORKER_IDLE, WORKER_LIFE, inbox,
};
pub use supervisor::{
    Backend, Broker, CANCEL_GRACE, CHECK_BUDGET, CancelRecord, Capabilities, CleanupReport,
    ConformanceEntry, Fault, HOST_STOP_EXIT, Inspection, IsolatedWorker, LAUNCHER_EXIT_WINDOW,
    LauncherKill, Observation, Phase, PreparedSandbox, ProcessRecord, ProcessRole, ReadyWorker,
    Reap, RunOutcome, SIGNAL_ABORT, Sandbox, StartedRun, StopSteps, Stopped, launcher_kill_window,
    rank, stop,
};

use codemode_protocol::{ErrorCode, Limit, Stage};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SandboxError {
    pub code: ErrorCode,
    pub stage: Stage,
    /// The crossed cap (m2-run-code spec R4), such as `prepare_time`.
    pub limit: Option<Limit>,
}

pub fn unavailable_reason() -> ErrorCode {
    ErrorCode::MissingCapability
}

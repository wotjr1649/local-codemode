//! 정책·capability·수명주기 감독 계약(spec §2–5). 실제 Windows Native adapter는 B-03에서
//! Backend로 구현하며, 그 전에는 이 crate가 실행 기능을 제공하지 않는다.

mod policy;
mod supervisor;

pub use policy::{Arch, Capability, Deadlines, HostInfo, Policy, WindowsRelease};
pub use supervisor::{
    Backend, Capabilities, CleanupReport, Fault, IsolatedWorker, Observation, PreparedSandbox,
    ReadyWorker, Reap, RunOutcome, Sandbox,
};

use codemode_protocol::{ErrorCode, Stage};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SandboxError {
    pub code: ErrorCode,
    pub stage: Stage,
}

pub fn unavailable_reason() -> ErrorCode {
    ErrorCode::MissingCapability
}

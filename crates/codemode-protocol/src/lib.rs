//! 공유 IPC 계약(spec §5–7): 길이 프레임, 엄격 JSON, 닫힌 메시지 union, 순서 검증과
//! Host 전용 최종 결과. OS·SDK·MCP·인증·프로세스 실행에 의존하지 않는다.

pub mod codec;
pub mod message;
pub mod session;

pub use codec::{FrameReader, Json, WireError, parse, write_frame};
pub use message::{
    CallOutcome, CancelReason, Envelope, ErrorBody, Message, Output, Payload, ProfileId, RunId,
    Side, Stage, decode, encode,
};
pub use session::{
    CallReport, CallState, Cleanup, ExecutionResult, HostSession, Profile, RunStatus,
};

pub const PROTOCOL_VERSION: u32 = 1;

/// Worker에 컴파일된 native fixture ID(plan §7). conformance 진입점과 Worker는 이 목록 밖의 ID를 받지 않는다.
pub const NATIVE_FIXTURES: [&str; 7] = [
    "smoke",
    "file-canary",
    "network-loopback",
    "child-deny",
    "budget-memory",
    "budget-output",
    "cancel-timeout",
];

/// spec §6 P0 상한 중 protocol이 직접 집행하는 값. 실행 중 바꿀 수 없다.
pub mod limits {
    /// 한 프레임 본문. 코드+초기 데이터(Start)도 이 한도 안에 있다.
    pub const MAX_FRAME: u32 = 1024 * 1024;
    pub const MAX_DEPTH: usize = 32;
    pub const MAX_CODE: usize = 64 * 1024;
    /// Worker→Host 결과/진단 수신 누계(FrameReader 총량으로 집행).
    pub const MAX_WORKER_OUTPUT: u64 = 1024 * 1024;
    /// Host→Worker ToolResult 브리지 누계.
    pub const MAX_BRIDGE: usize = 1024 * 1024;
    pub const MAX_TOOL_CALLS: u32 = 32;
    pub const MAX_ASCII_ID: usize = 64;
    pub const MAX_MCP_ID: usize = 128;
    pub const MAX_ERROR_MESSAGE: usize = 1024;
}

/// spec §7의 닫힌 오류 목록.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    UnsupportedHost,
    MissingCapability,
    PolicyNotEnforceable,
    IsolationSetupFailed,
    VerificationFailed,
    ResourceLimitExceeded,
    WorkerTerminated,
    CleanupFailed,
    AuthorizationDenied,
    InvalidRequest,
    UnsupportedFeature,
    RuntimeError,
}

impl ErrorCode {
    const ALL: [Self; 12] = [
        Self::UnsupportedHost,
        Self::MissingCapability,
        Self::PolicyNotEnforceable,
        Self::IsolationSetupFailed,
        Self::VerificationFailed,
        Self::ResourceLimitExceeded,
        Self::WorkerTerminated,
        Self::CleanupFailed,
        Self::AuthorizationDenied,
        Self::InvalidRequest,
        Self::UnsupportedFeature,
        Self::RuntimeError,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedHost => "UnsupportedHost",
            Self::MissingCapability => "MissingCapability",
            Self::PolicyNotEnforceable => "PolicyNotEnforceable",
            Self::IsolationSetupFailed => "IsolationSetupFailed",
            Self::VerificationFailed => "VerificationFailed",
            Self::ResourceLimitExceeded => "ResourceLimitExceeded",
            Self::WorkerTerminated => "WorkerTerminated",
            Self::CleanupFailed => "CleanupFailed",
            Self::AuthorizationDenied => "AuthorizationDenied",
            Self::InvalidRequest => "InvalidRequest",
            Self::UnsupportedFeature => "UnsupportedFeature",
            Self::RuntimeError => "RuntimeError",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == name)
    }

    /// spec §7: Worker는 자신의 입력/Runtime/자원 실패만 보고할 수 있다.
    pub fn worker_may_send(self) -> bool {
        matches!(
            self,
            Self::InvalidRequest
                | Self::VerificationFailed
                | Self::ResourceLimitExceeded
                | Self::RuntimeError
        )
    }
}

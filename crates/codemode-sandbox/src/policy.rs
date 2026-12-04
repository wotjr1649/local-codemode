use std::time::Duration;

/// payload 전에 Native 계층이 실제로 강제해야 하는 기능(spec §4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    NativePsec,
    FileDefaultDeny,
    NetworkDeny,
    ChildProcessDeny,
    ProcessMemoryLimit,
    DedicatedIpcOnly,
    NoHandleInheritance,
    KillOnHostExit,
    /// 고정 이미지와 OS 필수 DLL만 안전한 경로에서 로딩한다(사용자 CWD/PATH 탐색 없음).
    SafeImageLoading,
}

static REQUIRED: [Capability; 9] = [
    Capability::NativePsec,
    Capability::FileDefaultDeny,
    Capability::NetworkDeny,
    Capability::ChildProcessDeny,
    Capability::ProcessMemoryLimit,
    Capability::DedicatedIpcOnly,
    Capability::NoHandleInheritance,
    Capability::KillOnHostExit,
    Capability::SafeImageLoading,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowsRelease {
    H24H2,
    H25H2,
    Other,
}

impl WindowsRelease {
    /// 릴리스 표기와 빌드 계열이 모두 맞아야 지원 후보다. 숫자만 보고 다른 릴리스를 받지 않는다.
    pub fn classify(build: u32, display_version: &str) -> Self {
        match (build, display_version) {
            (26100, "24H2") => Self::H24H2,
            (26200, "25H2") => Self::H25H2,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arch {
    X64,
    Arm64,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostInfo {
    pub release: WindowsRelease,
    pub build: u32,
    pub revision: u32,
    pub arch: Arch,
}

impl HostInfo {
    /// spec §3 하한(24H2 26100.9278, 25H2 26200.9278, x64). 릴리스와 빌드 계열이 일치해야 하며
    /// 숫자 대소만으로 다른 릴리스를 허용하지 않는다.
    /// shortcut: 에디션·보안 지원 수명주기·Host 버전 확인은 B-03 doctor에서 추가한다.
    pub fn is_supported(&self) -> bool {
        let build = match self.release {
            WindowsRelease::H24H2 => 26100,
            WindowsRelease::H25H2 => 26200,
            WindowsRelease::Other => return false,
        };
        self.arch == Arch::X64 && self.build == build && self.revision >= 9278
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Deadlines {
    pub prepare: Duration,
    pub run: Duration,
    pub reap: Duration,
}

/// P0 프로필. 값을 늘리거나 0/무제한으로 바꾸는 생성자를 제공하지 않는다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    _fixed: (),
}

impl Policy {
    pub const P0: Self = Self { _fixed: () };

    pub fn required(&self) -> &'static [Capability] {
        &REQUIRED
    }

    /// Windows process commit 상한. Working Set과 구분한다.
    pub fn process_memory_bytes(&self) -> u64 {
        128 * 1024 * 1024
    }

    pub fn max_processes(&self) -> u32 {
        1
    }

    /// 준비·실행·회수는 서로 다른 monotonic deadline이다. 한 단계가 일찍 끝나도 다른 단계는 늘지 않는다.
    pub fn deadlines(&self) -> Deadlines {
        Deadlines {
            prepare: Duration::from_secs(10),
            run: Duration::from_secs(5),
            reap: Duration::from_secs(5),
        }
    }
}

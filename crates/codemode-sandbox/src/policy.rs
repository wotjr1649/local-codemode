use std::time::Duration;

use codemode_protocol::ErrorCode;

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

impl Capability {
    /// A capability the Host observes on the OS on every run. The others are credited from MXC's PSEC and deny-path
    /// support and full conformance (K4), not observed per run.
    pub fn observed_per_run(self) -> bool {
        PER_RUN.contains(&self)
    }
}

/// [D-4] 실행별 관측: 두 Job의 구성·한도·계수 조회(자식·메모리·회수)와 GetProcessMitigationPolicy(이미지 로딩).
pub(crate) static PER_RUN: [Capability; 4] = [
    Capability::ChildProcessDeny,
    Capability::ProcessMemoryLimit,
    Capability::KillOnHostExit,
    Capability::SafeImageLoading,
];

/// Capability credit (K4): a capability observed per run counts only when this run observed it; the other required
/// capabilities count whenever the per-run ones are observed, because MXC support is a condition of observing them.
pub fn credited(observed: &[Capability]) -> Vec<Capability> {
    REQUIRED
        .iter()
        .copied()
        .filter(|c| !c.observed_per_run() || observed.contains(c))
        .collect()
}

/// The probe verdict (K4). `doctor` and `Sandbox::probe` use the same one; `supported` is the host-build condition of
/// the caller (the product probe passes true and leaves the build to `doctor`, K5).
pub fn admit(
    supported: bool,
    observed: &[Capability],
    required: &[Capability],
) -> Result<(), ErrorCode> {
    if !supported {
        return Err(ErrorCode::UnsupportedHost);
    }
    let available = credited(observed);
    if required.iter().any(|c| !available.contains(c)) {
        return Err(ErrorCode::MissingCapability);
    }
    Ok(())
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
    H26H2,
    Other,
}

impl WindowsRelease {
    /// 릴리스 표기와 빌드 계열이 모두 맞아야 지원 후보다. 숫자만 보고 다른 릴리스를 받지 않는다.
    pub fn classify(build: u32, display_version: &str) -> Self {
        match (build, display_version) {
            (26100, "24H2") => Self::H24H2,
            (26200, "25H2") => Self::H25H2,
            (26300, "26H2") => Self::H26H2,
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
    /// native-gate spec §2 하한(24H2 26100.9278, 25H2 26200.9278, 26H2 26300.9550, x64). 릴리스와 빌드 계열이
    /// 일치해야 하며 숫자 대소만으로 다른 릴리스를 허용하지 않는다. 에디션은 판정 입력이 아니다(실측 속성).
    /// 보안 업데이트 상태는 실행 시 검사가 아니라 지원표 행의 속성이다.
    pub fn is_supported(&self) -> bool {
        let (build, floor) = match self.release {
            WindowsRelease::H24H2 => (26100, 9278),
            WindowsRelease::H25H2 => (26200, 9278),
            WindowsRelease::H26H2 => (26300, 9550),
            WindowsRelease::Other => return false,
        };
        self.arch == Arch::X64 && self.build == build && self.revision >= floor
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Deadlines {
    pub prepare: Duration,
    pub run: Duration,
    pub reap: Duration,
}

/// P0 프로필. 값을 늘리거나 0/무제한으로 바꾸는 생성자를 제공하지 않는다.
/// [D-4] 시험 정책은 같은 타입이지만 공개 생성자가 없다. `Sandbox::prepare_conformance`만 컴파일된 fixture ID로
/// 만들며, 자원 상한·deadline·Job 한도·PSEC 요청은 P0와 같고 필수 기능만 실행별 관측분으로 줄어든다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    /// 시험 정책이면 이 정책으로 실행할 수 있는 유일한 fixture.
    fixture: Option<&'static str>,
}

impl Policy {
    pub const P0: Self = Self { fixture: None };

    pub(crate) fn conformance(fixture: &'static str) -> Self {
        Self {
            fixture: Some(fixture),
        }
    }

    pub(crate) fn fixture(&self) -> Option<&'static str> {
        self.fixture
    }

    /// child-deny-launcher-exit 시험 정책에서만, Host가 launcher를 먼저 끝낸 뒤 외부 Job 종료를 늦추는 시간(plan-5
    /// B-03b 6). 제품 Host 동작이 아니며 `Sandbox::prepare_conformance`의 그 fixture로만 도달한다.
    pub fn launcher_exit_delay(&self) -> Option<Duration> {
        (self.fixture == Some("child-deny-launcher-exit")).then_some(Duration::from_secs(1))
    }

    /// cancel-user 시험 정책에서만, Start 뒤 Host가 user Cancel을 보내는 시각(plan §2-20 h). 제품 Host 취소 API가 아니며
    /// `Sandbox::prepare_conformance`의 그 fixture로만 도달한다.
    pub fn user_cancel_after(&self) -> Option<Duration> {
        (self.fixture == Some("cancel-user")).then_some(Duration::from_secs(1))
    }

    /// spec §4: file-canary 시험 정책에서만 `<root>\runs\RUN_ID\ro`를 readonly로 다시 연다. PSEC 요청의 유일한 차이다.
    pub(crate) fn readonly_test(&self) -> bool {
        self.fixture == Some("file-canary")
    }

    /// P0는 9개 모두, 시험 정책은 실행별 관측 기능만 Ready 전에 확인한다. 조합 관문 기능은 시험 대상이다.
    pub fn required(&self) -> &'static [Capability] {
        match self.fixture {
            None => &REQUIRED,
            Some(_) => &PER_RUN,
        }
    }

    /// Windows process commit 상한. Working Set과 구분한다.
    pub fn process_memory_bytes(&self) -> u64 {
        128 * 1024 * 1024
    }

    pub fn max_processes(&self) -> u32 {
        1
    }

    /// Sandbox당 동시에 살아 있는 Worker 수(ipc-protocol §3 P0 표). conformance 전용 동시 2 프로필(plan §2-15)은
    /// concurrent-isolation의 두 fixture에서만 2이며, 다른 상한은 P0와 같다.
    pub fn max_workers(&self) -> u32 {
        match self.fixture {
            Some("hold" | "cross-open") => 2,
            _ => 1,
        }
    }

    /// 준비·실행·회수는 서로 다른 monotonic deadline이다. 한 단계가 일찍 끝나도 다른 단계는 늘지 않는다.
    pub fn deadlines(&self) -> Deadlines {
        Deadlines {
            prepare: Duration::from_secs(10),
            run: Duration::from_secs(20),
            reap: Duration::from_secs(5),
        }
    }
}

//! Windows Native adapter(B-03). 현재는 OS·MXC 관측과 probe만 있다. 외부 Job·launcher·Worker
//! 생성이 구현되기 전이므로 어떤 capability도 확인하지 않으며, Sandbox::probe가 payload 전에 거부한다.
#![allow(unsafe_code)]

use std::convert::Infallible;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};

use crate::{
    Arch, Backend, Capability, Fault, HostInfo, Observation, Policy, Reap, RunOutcome,
    WindowsRelease,
};

const VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// doctor가 보고하는 OS 관측. 값이 하나라도 없으면 release는 Other다.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostFacts {
    pub info: HostInfo,
    pub display_version: Option<String>,
    pub edition: Option<String>,
}

/// MXC probe 요약. 컨테이너를 만들지 않는다.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MxcFacts {
    pub psec_api_present: bool,
    pub deny_paths: bool,
    pub tier: Option<&'static str>,
    pub error: Option<String>,
}

/// shortcut: 빌드 번호는 레지스트리 값이다. RtlGetVersion 대조는 B-04 환경 재확인에서 추가한다.
pub fn host_facts() -> HostFacts {
    let build = reg_string("CurrentBuildNumber").and_then(|s| s.parse().ok());
    let revision = reg_dword("UBR");
    let display_version = reg_string("DisplayVersion");
    let info = match (build, revision, display_version.as_deref()) {
        (Some(build), Some(revision), Some(display)) => HostInfo {
            release: WindowsRelease::classify(build, display),
            build,
            revision,
            arch: native_arch(),
        },
        _ => HostInfo {
            release: WindowsRelease::Other,
            build: 0,
            revision: 0,
            arch: Arch::Other,
        },
    };
    HostFacts {
        info,
        display_version,
        edition: reg_string("EditionID"),
    }
}

pub fn mxc_facts() -> MxcFacts {
    match mxc_sdk::v1::probe(None) {
        Ok(out) => MxcFacts {
            psec_api_present: out.probes.base_container_api_present,
            deny_paths: out.probes.base_container_supports_deny_paths,
            tier: out.tier,
            error: out.error,
        },
        Err(error) => MxcFacts {
            psec_api_present: false,
            deny_paths: false,
            tier: None,
            error: Some(error.to_string()),
        },
    }
}

/// 생성 단계는 아직 없으므로 Process는 만들 수 없는 타입이다.
pub struct WindowsBackend {
    started: Instant,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for WindowsBackend {
    type Process = Infallible;

    fn now(&mut self) -> Duration {
        self.started.elapsed()
    }

    fn host_info(&mut self) -> HostInfo {
        host_facts().info
    }

    fn capabilities(&mut self) -> Vec<Capability> {
        Vec::new()
    }

    fn prepare(&mut self, _policy: &Policy) -> Result<(), Fault> {
        Err(Fault::NotEnforceable)
    }

    fn spawn_fixed_worker(&mut self, _policy: &Policy) -> Result<Infallible, Fault> {
        Err(Fault::NotEnforceable)
    }

    fn observe(&mut self, process: &Infallible) -> Observation {
        match *process {}
    }

    fn deliver(
        &mut self,
        process: &mut Infallible,
        _frame: &[u8],
        _deadline: Duration,
    ) -> RunOutcome {
        match *process {}
    }

    fn terminate(&mut self, process: Infallible) -> Reap {
        match process {}
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn reg_dword(name: &str) -> Option<u32> {
    let (key, value) = (wide(VERSION_KEY), wide(name));
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: 고정 HKLM 키의 DWORD 값을 크기를 알려 준 지역 변수로 읽는다.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut data).cast(),
            &mut size,
        )
    };
    (status == ERROR_SUCCESS).then_some(data)
}

fn reg_string(name: &str) -> Option<String> {
    let (key, value) = (wide(VERSION_KEY), wide(name));
    let mut buf = [0u16; 128];
    let mut size = size_of_val(&buf) as u32;
    // SAFETY: 고정 HKLM 키의 문자열을 크기를 알려 준 지역 버퍼로 읽는다. 버퍼가 작으면 실패한다.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    // size는 끝의 NUL을 포함한 바이트 수다.
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    String::from_utf16(&buf[..len]).ok()
}

/// 실제 기계 아키텍처. x64 이미지가 ARM64에서 에뮬레이션되면 Arm64다.
fn native_arch() -> Arch {
    let (mut process, mut native) = (0u16, 0u16);
    // SAFETY: 현재 프로세스 의사 핸들과 지역 출력 변수만 넘긴다.
    let ok = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) };
    match (ok != 0, native) {
        (true, IMAGE_FILE_MACHINE_AMD64) => Arch::X64,
        (true, IMAGE_FILE_MACHINE_ARM64) => Arch::Arm64,
        _ => Arch::Other,
    }
}

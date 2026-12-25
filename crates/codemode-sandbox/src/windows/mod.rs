//! Windows Native adapter(B-03, spec §5). Host가 실행마다 외부 Job과 Worker 전용 Job을 만들고, 그 안의
//! launcher가 SDK로 Worker를 만든다. Ready는 Host 자신의 OS 관측으로만 확정하며 모든 실패는 거부다.
#![allow(unsafe_code)]

mod canary;
mod child;
pub mod control;
pub mod demote;
mod gate;
mod grants;
mod job;
pub mod launcher;
mod layout;
mod policy;
mod process;
mod runs;
mod volumes;

pub use canary::{IpcCanary, RegistryCanary, UncCanary, open_event_control, open_process_control};
pub use child::{Bounds, Cause, Ran, run_bounded, system_dir};
pub use gate::{ProbeFacts, TESTED_DRIVE_KINDS, hex, sha256};
pub use grants::{
    GrantScan, MAX_DEPTH, MAX_KEYS, MAX_SERVICES, SERVICE_TOTAL, TOTAL, USER_SID,
    capability_grants, redact_user_sids,
};
pub use layout::{
    DISPLACED, DeleteHandle, INSTALL_DIR_NAME, Placement, STATE_DIR_NAME, canonical_path, hold_dir,
    hold_own_version_dir, is_inside, local_app_data, open_for_delete, placement_of, profile,
    replace_file,
};
pub use policy::{
    APP_WRITABLE_DIRS, DENY_LIST_FILE, GRANTED_CANARY, HOSTS_ENTRY, JUNCTION, LISTED_DENY_ENTRY,
    LONG_GRANTED_CANARY, PROTECTED_CANARY, SHARED_ACL_CANARY, SubtreeScan, VOLUME_JUNCTION,
    container_aces, create_app_writable_dir, create_granted_canary, create_junction,
    create_protected_canary, create_shared_acl_canary, create_volume_junction, dacl_entries,
    file_canary_deny_list, image_container_entries, reopened_roots, restrict_app_writable_dir,
    scan_failure, state_root_clear, state_root_ok, subtree_dacl_scan, subtree_dacl_scan_until,
    subtree_scan_dir, windows_dir, worker_image,
};
pub use process::{
    HandleEntry, HandleProbe, TokenDetail, agentic_capability_sid, observe_process,
    process_image_name, process_parents, process_state, stop_recorded,
};
pub use runs::{
    RunDir, StaleRuns, clean_ended_run, clean_stale_runs, clean_stale_synthetic, create_run_dir,
    create_synthetic_dir, remove_dir_if_empty,
};
pub use volumes::{
    SyntheticParent, TEMP_LABEL, VolumeFacts, short_path, synthetic_parents_now, volume_device,
    volume_facts, volume_guid_path,
};

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{Cleanup, Limit, LimitKind, RunId, limits};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_READ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::SystemInformation::{
    GlobalMemoryStatusEx, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};

use crate::{
    Arch, Backend, Capability, Fault, HostInfo, Inspection, LAUNCHER_EXIT_WINDOW, LauncherKill,
    Observation, Phase, Policy, ProcessRecord, ProcessRole, Reap, RunOutcome, StopSteps, Stopped,
    WindowsRelease, launcher_kill_window, rank, stop,
};
use job::{Job, Limits};

const VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
/// PSEC가 만드는 AppContainer 프로필의 HKCU 기록(spec §6 (4)). Host는 읽기만 한다.
const APP_CONTAINER_KEY: &str =
    r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer";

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
    /// SDK probe 오류의 가린 요약 코드. 원문은 담지 않는다(spec §7).
    pub error: Option<&'static str>,
}

/// 출력용 SDK 오류 요약 코드.
pub const SDK_ERROR: &str = "sdk-error";

/// SDK 오류 원문(정책 실패 상세의 경로·자원 이름 포함 가능)은 Host·CLI·doctor·conformance 출력과 IPC `ErrorBody`로
/// 보내지 않는다(spec §7). 원문은 launcher의 실행별 진단 파일에만 가고 출력에는 이 닫힌 코드만 쓴다.
pub fn redact_sdk_error(_raw: &str) -> &'static str {
    SDK_ERROR
}

/// OS·I/O 오류의 가린 요약: OS 오류 번호 또는 오류 종류. `io::Error::other`의 문자열처럼 상세가 든 원문은 쓰지 않는다.
pub fn redact_io(e: &io::Error) -> String {
    e.raw_os_error().map_or_else(
        || format!("io-error:{:?}", e.kind()),
        |c| format!("os-error:{c}"),
    )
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
            error: out.error.as_deref().map(redact_sdk_error),
        },
        Err(_) => MxcFacts {
            psec_api_present: false,
            deny_paths: false,
            tier: None,
            error: Some(SDK_ERROR),
        },
    }
}

/// The install directory (K1): the canonical parent directory of the running image, verbatim prefix dropped. It comes
/// from the process image path only, never from an environment variable, the working directory or a project file.
pub fn install_dir() -> Result<PathBuf, &'static str> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let exe = process::image_path(unsafe { GetCurrentProcess() })
        .map_err(|_| "current image path unavailable")?;
    install_dir_of(&exe)
}

/// The canonical form of an existing path, with the verbatim prefix of a drive path dropped.
fn canonical(path: &std::path::Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).ok()?;
    // std returns the verbatim form; drop the prefix for a drive path so later joins stay plain.
    Some(
        match canonical.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
            _ => canonical,
        },
    )
}

fn install_dir_of(exe: &std::path::Path) -> Result<PathBuf, &'static str> {
    canonical(exe)
        .ok_or("image path cannot be canonicalized")?
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or("image has no directory")
}

/// The two Known Folders the state root rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folder {
    LocalAppData,
    Profile,
}

const KNOWN_FOLDER_UNAVAILABLE: &str = "known folder unavailable";

/// The state root (K1). An install directory named as a version `X.Y.Z` directly in
/// `<LocalAppData>\local-codemode\bin` has the state root `<Profile>\.local-codemode`, both Known Folders and never
/// the environment; a Known Folder that cannot be read there refuses. Any other install directory keeps the path rule:
/// its parent when its final name is `bin` (ASCII case-insensitive), else the directory itself.
fn state_root_of(
    install: &std::path::Path,
    folder: impl Fn(Folder) -> Option<PathBuf>,
) -> Result<PathBuf, &'static str> {
    let name = install.file_name().and_then(|n| n.to_str());
    if name.is_some_and(is_version) {
        let la = folder(Folder::LocalAppData).ok_or(KNOWN_FOLDER_UNAVAILABLE)?;
        let bin = canonical(&la.join("local-codemode").join("bin"));
        let parent = install.parent().and_then(std::path::Path::to_str);
        if let (Some(bin), Some(parent)) =
            (bin.as_deref().and_then(std::path::Path::to_str), parent)
            && bin.eq_ignore_ascii_case(parent)
        {
            let profile = folder(Folder::Profile).ok_or(KNOWN_FOLDER_UNAVAILABLE)?;
            return Ok(profile.join(".local-codemode"));
        }
    }
    let bin = name.is_some_and(|n| n.eq_ignore_ascii_case("bin"));
    Ok(match install.parent() {
        Some(parent) if bin => parent.to_path_buf(),
        _ => install.to_path_buf(),
    })
}

/// A version `X.Y.Z`: three decimal parts, none with a leading zero except `0` itself.
pub fn is_version(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
        })
}

/// A Known Folder path from `SHGetKnownFolderPath` with `KF_FLAG_DEFAULT_PATH` and no token; None when it cannot be read.
fn known_folder(folder: Folder) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, KF_FLAG_DEFAULT_PATH, SHGetKnownFolderPath,
    };
    let id = match folder {
        Folder::LocalAppData => &FOLDERID_LocalAppData,
        Folder::Profile => &FOLDERID_Profile,
    };
    // SAFETY: the returned string is read up to its terminator only on success, and freed once with CoTaskMemFree
    // whether the call succeeded or not, as the API requires.
    unsafe {
        let mut p = std::ptr::null_mut();
        // KF_FLAG_DEFAULT_PATH: the default location below the profile. With KF_FLAG_DEFAULT the stored LocalAppData value
        // (%USERPROFILE%\AppData\Local) is expanded from this process's environment, so USERPROFILE would choose the root.
        let hr = SHGetKnownFolderPath(
            id,
            KF_FLAG_DEFAULT_PATH as u32,
            std::ptr::null_mut(),
            &mut p,
        );
        let path = (hr >= 0 && !p.is_null()).then(|| {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
                p, n,
            )))
        });
        CoTaskMemFree(p as *const _);
        path
    }
}

/// The state root of the running image: run directories, locks and other state live below it (K2).
pub fn state_root() -> Result<PathBuf, &'static str> {
    state_root_of(&install_dir()?, known_folder)
}

/// 감독 대기 간격. 출력 예산 위반 표시를 이 간격으로 확인한다.
const POLL: Duration = Duration::from_millis(20);
/// The read size of the Worker output pumps.
const PUMP_CHUNK: usize = 16 * 1024;

/// Host가 발급하는 128비트 OS 난수 run ID(spec §6.1).
pub fn new_run_id() -> io::Result<RunId> {
    let mut bytes = [0u8; 16];
    // SAFETY: 길이를 알려 준 지역 버퍼를 시스템 기본 RNG로 채운다.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other("system RNG failed"));
    }
    Ok(RunId::from_bytes(bytes))
}

/// 지금 남은 commit 여유(바이트). budget case의 사전 검사용이다(plan §7).
pub fn available_commit() -> io::Result<u64> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: dwLength를 채운 지역 구조체만 넘긴다.
    check(unsafe { GlobalMemoryStatusEx(&mut status) })?;
    Ok(status.ullAvailPageFile)
}

pub struct WindowsBackend {
    started: Instant,
    /// prepare가 만든 (외부 Job, Worker 전용 Job). spawn이 가져간다.
    jobs: Option<(Job, Job)>,
    /// The CLI and Worker images locked at probe; spawn takes them and holds them until the reap.
    images: Option<gate::Images>,
    probe: Option<ProbeFacts>,
    /// probe 때 MXC가 PSEC와 deny 경로 지원을 보고했다.
    mxc_ok: bool,
    /// 단계 사건을 stderr에 쓴다(conformance 전용, lifecycle-fault).
    stages: bool,
    /// 마지막 회수의 세부(conformance 보고용).
    last_reap: Option<ReapDetail>,
    /// 시험 정책의 deny 목록: 같은 conformance 호출이 Worker 생성 전에 한 하위 트리 검사에서 온다(plan §2-23 a).
    test_deny: Option<Vec<String>>,
    /// The P0 deny list of this run's scan (K6); spawn takes it.
    deny: Option<Vec<String>>,
    /// Conformance only: hash both images when locking them (K10, K11). The product path never hashes.
    hash_images: bool,
    /// The time the probe began (`now()` of this backend); the P0 scan deadline is this plus the preparation deadline.
    probe_at: Option<Duration>,
    /// The preparation deadline counts from the caller's instant (`started`) instead of the probe.
    counts_from_start: bool,
    record: Option<ProcessRecord>,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            jobs: None,
            images: None,
            probe: None,
            mxc_ok: false,
            stages: false,
            last_reap: None,
            test_deny: None,
            deny: None,
            hash_images: false,
            probe_at: None,
            counts_from_start: false,
            record: None,
        }
    }

    /// A product backend whose preparation deadline counts from `at`, so a wait before the probe (an earlier run's
    /// process still ending) does not move the core's deadline past the caller's.
    pub fn counting_from(at: Instant) -> Self {
        Self {
            started: at,
            counts_from_start: true,
            ..Self::new()
        }
    }

    /// CLI `conformance` 전용: 생성·Ready 단계 사건을 stderr에 고정 형식으로 쓴다. 실행 동작은 new와 같다.
    pub fn conformance() -> Self {
        Self {
            stages: true,
            hash_images: true,
            ..Self::new()
        }
    }

    /// 마지막 probe의 관측(이미지 해시·문자 드라이브). probe 전이면 None.
    pub fn probe_facts(&self) -> Option<&ProbeFacts> {
        self.probe.as_ref()
    }

    /// 마지막 회수(terminate)의 정지 순서 기록과 spec §6 네 조건. 회수 전이면 None.
    pub fn last_reap(&self) -> Option<&ReapDetail> {
        self.last_reap.as_ref()
    }

    /// CLI `conformance` 전용: 시험 정책 Worker의 deny 목록(plan §2-23 a·b). P0는 이 목록을 쓰지 않는다.
    pub fn set_test_deny_list(&mut self, list: Vec<String>) {
        self.test_deny = Some(list);
    }

    /// set_test_deny_list로 정한 시험 정책 목록(file-canary 추가 항목 전).
    pub fn test_deny_list(&self) -> Option<&[String]> {
        self.test_deny.as_deref()
    }
}

/// 회수 세부(spec §9 conformance 실행 보고).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReapDetail {
    pub stopped: Stopped,
    /// 정지 순서 뒤 읽은 launcher 종료 코드. Host가 끝냈으면 [`crate::HOST_STOP_EXIT`]다.
    pub launcher_exit: Option<u32>,
    /// spec §6 회수 네 조건: (1) launcher 자체 exit 0, (2) 외부 Job 빔·두 프로세스 소멸, (3) Worker AppContainer
    /// SID의 ACE 없음, (4) AppContainer 키 없음. None은 관측하지 못했거나 판정할 수 없다.
    pub released: [Option<bool>; 4],
    /// 정지 순서 뒤 (3)(4)·드라이브 종류 확인에 걸린 시간(spec §6 별도 예산 5초, 보고용).
    pub checks: Duration,
}

/// Ready 하위 검사 결과(spec §9). None은 평가하지 않았다.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReadyChecks {
    pub alive: Option<bool>,
    pub image: Option<bool>,
    pub token: Option<bool>,
    pub mitigation: Option<bool>,
    pub attached: Option<bool>,
    pub supervised: Option<bool>,
}

/// 생존·이미지·토큰·완화는 서로 독립으로 모두 평가하고, Worker 전용 Job 연결은 넷이 모두 성립할 때만, 감독 확인은
/// 연결됐을 때만 한다(spec §6, §9).
fn ready_checks(
    pre: [&dyn Fn() -> bool; 4],
    attach: impl FnOnce() -> bool,
    supervised: impl FnOnce() -> bool,
) -> ReadyChecks {
    let [alive, image, token, mitigation] = pre.map(|check| check());
    let attached = (alive && image && token && mitigation).then(attach);
    let supervised = (attached == Some(true)).then(supervised);
    ReadyChecks {
        alive: Some(alive),
        image: Some(image),
        token: Some(token),
        mitigation: Some(mitigation),
        attached,
        supervised,
    }
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// 한 실행의 launcher·Worker와 두 Job. drop하면 kill-on-close로 Job 안의 프로세스가 모두 끝난다.
pub struct WindowsWorker {
    outer: Job,
    worker_job: Job,
    launcher: OwnedHandle,
    launcher_pid: u32,
    worker: OwnedHandle,
    worker_pid: u32,
    /// Worker 핸들을 열 때 읽은 생성 시각. Ready 전 Worker 정지에서 같은 프로세스인지 다시 확인한다(spec §6).
    worker_created: u64,
    run_id: RunId,
    stdin: Option<File>,
    stdout: Option<WorkerOutput>,
    /// WorkerOutput 읽기 deadline. spawn이 준비 deadline으로, deliver가 실행 deadline으로 정한다.
    read_until: Arc<Mutex<Instant>>,
    /// The first stdout or stderr pump to cross its budget records the stream and its byte count (m2-run-code spec R4).
    violated: Arc<OnceLock<Limit>>,
    /// run_bridged 중계 중이다. 이때만 WorkerOutput 읽기가 신호·위반에 깬다(Backend::bridge).
    bridged: Arc<AtomicBool>,
    /// A stop request ends a blocked read before Start too (Backend::wake_on_stop).
    stop_wakes: Arc<AtomicBool>,
    /// Product policy: the containers named before the spawn; None when a read failed.
    seen_before: Option<SeenContainers>,
    policy: Policy,
    /// launcher 생성 전에 잠근 이미지. 회수(drop)까지 쥔다.
    images: gate::Images,
    /// probe 때의 문자 드라이브(루트, 종류). 회수 때 다시 읽어 대조한다.
    drives: Vec<(String, &'static str)>,
    /// Ready 관측에서 읽은 Worker 토큰 집합(보고용).
    token: OnceCell<Vec<String>>,
    mxc_ok: bool,
    /// launcher stderr 첫 줄로 받은, 실제로 deniedPaths에 넣은 루트. 형식이 틀리면 None.
    denied: Arc<OnceLock<Option<Vec<String>>>>,
    /// 지금까지 받은 launcher stderr(진단) 바이트 수.
    diag: Arc<AtomicU64>,
    stages: bool,
    /// 감독이 정지 순서의 첫 단계(Worker 정지)를 이미 했으면 그 결과([`StopSteps::stop_worker`] 형식). 회수가
    /// 나머지 단계를 잇는다.
    first_stop: Option<Option<bool>>,
    /// Start 뒤 열어 둔 Worker stdin 쓰기 스레드의 송신자(plan §2-20 h). 회수(drop) 때 닫힌다.
    input: Option<mpsc::Sender<Vec<u8>>>,
    /// Cancel을 보낸 시각. 회수 deadline은 그때부터 잰다(spec §6).
    cancelled_at: Option<Instant>,
    launcher_handles: [u64; 3],
    /// send가 정한 실행 deadline 시각과 그때의 진단 바이트 수. supervise가 쓴다.
    run_until: Option<(Instant, u64)>,
    /// Ready 관측에서 읽은 Worker 토큰의 (AppContainer SID, 세션 ID). concurrent-isolation 보고·대조용.
    container: OnceCell<(String, u32)>,
    /// Ready 관측에서 읽은 Worker 토큰의 AppContainer 여부.
    is_app_container: OnceCell<bool>,
    /// Ready 관측의 하위 검사 결과(보고용).
    checks: OnceCell<ReadyChecks>,
    /// Ready 관측에서 읽은 Worker 토큰 판정의 하위 항목(진단 보고용).
    token_detail: OnceCell<TokenDetail>,
    /// 생성 전 HKCU AppContainer 하위 키 이름. 읽지 못했으면 None이다(spec §6 (4)).
    keys_before: Option<AppContainerKeys>,
    /// Ready 때 읽은 `Mappings\<SID>`의 Moniker 값(소문자). Some(None)은 항목·값 없음, 비어 있으면 읽지 못했다.
    moniker: OnceCell<Option<String>>,
    /// 이 실행의 목록 파일과 이 실행이 만든 실행 디렉터리 핸들. 회수(drop) 때 지운다.
    _list_file: ListFile,
}

/// 이 실행의 목록 파일(plan §2-23 h). drop하면 파일을 지우고, 실행 디렉터리를 이 실행이 만들었으면 만들 때 연 핸들로
/// 비었을 때만 함께 지운다(plan §2-24). launcher가 공유 삭제 없이 열고 있는 동안에는 지워지지 않으므로 launcher가 끝난
/// 뒤(회수·생성 실패)에 drop한다.
struct ListFile {
    path: Option<PathBuf>,
    /// The launcher's diagnostic file; set under the product policy only, because the conformance harness collects it
    /// first.
    diagnostic: Option<PathBuf>,
    run_dir: Option<RunDir>,
}

impl ListFile {
    fn new(run_id: &RunId, run_dir: Option<RunDir>, product: bool) -> Self {
        let diagnostic = state_root()
            .ok()
            .filter(|_| product)
            .map(|root| launcher::diagnostic_path(&root, run_id));
        Self {
            path: policy::deny_list_path(run_id).ok(),
            diagnostic,
            run_dir,
        }
    }
}

impl Drop for ListFile {
    fn drop(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        if reclaim_run_dir(path, self.diagnostic.as_deref(), self.run_dir.take()) {
            // A failed write changes nothing (as `emit_stage`).
            let _ = io::stderr().write_all(DIAGNOSTIC_LEFT_LINE.as_bytes());
        }
    }
}

/// The one fixed stderr line when the owned run could not delete the launcher's diagnostic file: no path, run ID, SID or
/// OS message. The run directory then stays and `doctor` counts it.
const DIAGNOSTIC_LEFT_LINE: &str = "codemode-diagnostic launcher-diagnostic-not-removed\n";

/// The drop sequence of [`ListFile`]: the list file, then (product policy) the diagnostic file, then the run directory
/// through the handle that created it (it fails while anything is left). True when the diagnostic file exists and could not be
/// deleted; one that is not there is the usual case.
fn reclaim_run_dir(
    list: &std::path::Path,
    diagnostic: Option<&std::path::Path>,
    run_dir: Option<RunDir>,
) -> bool {
    let _ = std::fs::remove_file(list);
    let left = diagnostic.is_some_and(
        |file| matches!(std::fs::remove_file(file), Err(e) if e.kind() != io::ErrorKind::NotFound),
    );
    if let Some(dir) = run_dir {
        let _ = dir.remove();
    }
    left
}

/// 실행 뒤 회수 전에 Host가 직접 읽은 Job 지표. None은 관측 실패다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobMetrics {
    /// 외부 Job 누적 프로세스 수(launcher 포함).
    pub outer_total_processes: Option<u32>,
    pub worker_total_processes: Option<u32>,
    /// 외부 Job 안 프로세스 하나의 최대 commit(바이트).
    pub peak_process_commit: Option<u64>,
    /// Readable after the Worker's end too, which shows whether its CPU limit ended it.
    pub worker_user_time: Option<Duration>,
}

impl WindowsWorker {
    pub fn job_metrics(&self) -> JobMetrics {
        JobMetrics {
            outer_total_processes: self.outer.accounting().ok().map(|(total, _)| total),
            worker_total_processes: self.worker_job.accounting().ok().map(|(total, _)| total),
            peak_process_commit: self.outer.peak_process_memory().ok().map(|p| p as u64),
            worker_user_time: process::user_time(&self.worker).ok(),
        }
    }

    /// Ready 관측에서 읽은 Worker 토큰 그룹·권한 집합(속성 포함, 로그온 SID 제외). 읽지 못했으면 None.
    pub fn worker_token(&self) -> Option<&[String]> {
        self.token.get().map(Vec::as_slice)
    }

    /// Worker PID(concurrent-isolation의 교차 시도 대상).
    pub fn worker_pid(&self) -> u32 {
        self.worker_pid
    }

    /// Ready 하위 검사 결과. Ready 관측 전이면 None.
    pub fn ready_checks(&self) -> Option<ReadyChecks> {
        self.checks.get().copied()
    }

    /// Worker 토큰 판정의 하위 항목. Host·Worker 토큰을 읽지 못했거나 Ready 관측 전이면 None.
    pub fn token_detail(&self) -> Option<&TokenDetail> {
        self.token_detail.get()
    }

    /// Ready 관측에서 읽은 Worker 토큰의 AppContainer 여부. 읽지 못했으면 None.
    pub fn is_app_container(&self) -> Option<bool> {
        self.is_app_container.get().copied()
    }

    /// 정지 순서의 Windows 단계.
    fn halt(&self) -> Halt<'_> {
        Halt {
            started: Instant::now(),
            outer: &self.outer,
            worker_job: &self.worker_job,
            launcher: &self.launcher,
            worker: Some((&self.worker, self.worker_created)),
            first_stop: self.first_stop,
        }
    }

    /// 정지 순서의 첫 단계(Worker 정지)를 바로 한다. 나머지는 회수가 잇는다(spec §6). 첫 결과만 기록한다.
    fn stop_worker_now(&mut self) {
        let stopped = self.halt().stop_worker();
        self.first_stop.get_or_insert(stopped);
    }

    /// Ready 관측에서 읽은 Worker의 (AppContainer SID, 세션 ID). 읽지 못했으면 None.
    pub fn app_container(&self) -> Option<(&str, u32)> {
        self.container
            .get()
            .map(|(sid, session)| (sid.as_str(), *session))
    }

    /// launcher가 상속받은 pipe 끝 3개의 핸들 값(ipc-handles 입력).
    pub fn launcher_handles(&self) -> [u64; 3] {
        self.launcher_handles
    }

    /// plan §2-27 b: Ready 직후 launcher 핸들 표 snapshot.
    pub fn launcher_handle_snapshot(&self) -> io::Result<Vec<HandleEntry>> {
        process::handle_snapshot(&self.launcher)
    }

    /// plan §2-27 b: 실행 중 다른 스레드가 Worker 핸들 표를 뜨도록, 기존 Worker 핸들(PROCESS_QUERY_INFORMATION)을
    /// 같은 권한으로 복제한다.
    pub fn handle_probe(&self) -> io::Result<HandleProbe> {
        Ok(HandleProbe(self.worker.try_clone()?))
    }

    /// 둘 다 끝났고 Worker 종료 시각이 launcher 종료+[`LAUNCHER_EXIT_WINDOW`] 안인가(child-deny-launcher-exit의 Host
    /// 관측, plan §2-23 g). 아직 돌거나 시각을 읽지 못하면 None.
    pub fn worker_exit_within_window(&self) -> Option<bool> {
        if process::running(&self.launcher) || process::running(&self.worker) {
            return None;
        }
        match (
            process::exit_time(&self.launcher),
            process::exit_time(&self.worker),
        ) {
            (Ok(launcher), Ok(worker)) => Some(within_window(launcher, worker)),
            _ => None,
        }
    }

    /// conformance Host의 단계 사건 한 줄(lifecycle-fault). WindowsBackend::conformance의 실행만 쓴다.
    pub fn stage(&self, name: &str) {
        emit_stage(
            self.stages,
            name,
            &self.run_id,
            &[
                ("launcher", &self.launcher, self.launcher_pid),
                ("worker", &self.worker, self.worker_pid),
            ],
        );
    }
}

/// lifecycle-fault 단계 사건(plan-5 B-03b 6). 독립 controller가 이 줄을 읽고 Host를 끝낸다.
pub const STAGES: [&str; 5] = [
    "launcher-created",
    "worker-in-outer-job",
    "hello-received",
    "worker-job-attached",
    "ready",
];

const STAGE_PREFIX: &str = "codemode-stage ";

/// `codemode-stage NAME run=RUN_ID ROLE=PID@CREATED ...` 한 줄. CREATED는 FILETIME 생성 시각이며 읽지 못했으면 0이다.
/// run ID·PID·생성 시각 밖의 값은 싣지 않는다. controller가 run ID로 표본 잠금 이름을 정한다(plan §2-22 a).
pub fn stage_line(name: &str, run_id: &RunId, procs: &[(&str, u32, u64)]) -> String {
    let procs: Vec<String> = procs
        .iter()
        .map(|(role, pid, created)| format!("{role}={pid}@{created}"))
        .collect();
    format!(
        "{STAGE_PREFIX}{name} run={} {}\n",
        run_id.as_str(),
        procs.join(" ")
    )
}

/// 단계 사건 (단계, run ID, [(PID, 생성 시각)]).
pub type StageEvent = (&'static str, RunId, Vec<(u32, u64)>);

/// stage_line의 역. 단계가 STAGES 밖이거나 형식이 틀리면 None이다.
pub fn parse_stage_line(line: &str) -> Option<StageEvent> {
    let mut parts = line.trim_end().strip_prefix(STAGE_PREFIX)?.split(' ');
    let name = parts.next()?;
    let stage = STAGES.into_iter().find(|s| *s == name)?;
    let run_id = RunId::parse(parts.next()?.strip_prefix("run=")?).ok()?;
    let procs = parts
        .map(|part| {
            let (role, rest) = part.split_once('=')?;
            let (pid, created) = rest.split_once('@')?;
            matches!(role, "launcher" | "worker").then_some(())?;
            Some((pid.parse().ok()?, created.parse().ok()?))
        })
        .collect::<Option<Vec<_>>>()?;
    (!procs.is_empty()).then_some((stage, run_id, procs))
}

fn emit_stage(on: bool, name: &str, run_id: &RunId, procs: &[(&str, &OwnedHandle, u32)]) {
    if !on {
        return;
    }
    let procs: Vec<(&str, u32, u64)> = procs
        .iter()
        .map(|(role, handle, pid)| (*role, *pid, process::created(handle).unwrap_or(0)))
        .collect();
    // 진단 출력이 실패해도 실행은 바뀌지 않는다.
    let _ = io::stderr().write_all(stage_line(name, run_id, &procs).as_bytes());
}

/// Worker 미식별 진단의 사유(run-code-fixes spec §3). 닫힌 목록이다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Why {
    /// 준비 deadline 안에 식별하지 못했다.
    Timeout,
    /// launcher가 종료 코드 3이 아닌 코드로 끝났다.
    LauncherExit,
    /// 외부 Job PID 목록을 못 읽었거나 기대 모양이 아니다.
    Pids,
    /// Worker 핸들 열기·Job 소속·생성 시각 확인이 실패했다.
    Handle,
}

/// launcher의 거부 루트 줄(`FirstLine`)의 상태.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DeniedRoots {
    Seen,
    Invalid,
    Absent,
}

impl DeniedRoots {
    fn of(seen: Option<&Option<Vec<String>>>) -> Self {
        match seen {
            Some(Some(_)) => Self::Seen,
            Some(None) => Self::Invalid,
            None => Self::Absent,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LauncherState {
    Running,
    Exited(u32),
}

/// 식별 실패(`Fault::SetupFailed`) 때 Host가 정지 전에 모은 상태. 진단에만 쓰고 판정·오류·잠금에는 쓰지 않는다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Unidentified {
    why: Why,
    denied_roots: DeniedRoots,
    launcher: LauncherState,
    /// launcher 생성부터 상태를 모을 때까지 밀리초.
    waited_ms: u64,
}

/// `codemode-diagnostic worker-unidentified ...` 한 줄. 닫힌 목록·정수·run ID밖의 값(경로·계정·SID·SDK 문구)은 싣지 않는다.
fn worker_unidentified_line(run_id: &RunId, state: &Unidentified) -> String {
    let why = match state.why {
        Why::Timeout => "timeout",
        Why::LauncherExit => "launcher_exit",
        Why::Pids => "pids",
        Why::Handle => "handle",
    };
    let denied_roots = match state.denied_roots {
        DeniedRoots::Seen => "seen",
        DeniedRoots::Invalid => "invalid",
        DeniedRoots::Absent => "absent",
    };
    let launcher = match state.launcher {
        LauncherState::Running => "running".to_owned(),
        LauncherState::Exited(code) => format!("exited:{code}"),
    };
    format!(
        "codemode-diagnostic worker-unidentified run={} why={why} denied_roots={denied_roots} launcher={launcher} waited_ms={}\n",
        run_id.as_str(),
        state.waited_ms
    )
}

fn emit_unidentified(out: &mut impl Write, run_id: &RunId, state: &Unidentified) {
    // 진단 출력이 실패해도 실행은 바뀌지 않는다(emit_stage와 같다).
    let _ = out.write_all(worker_unidentified_line(run_id, state).as_bytes());
}

/// Backend 스레드가 계속 비운 Worker stdout. 결과가 pipe를 막지 않으므로 run이 deliver에서 기다려도
/// 교착이 없다. 배출이 끝나면 EOF이고, 현재 단계 deadline까지 아무것도 오지 않으면 TimedOut이다.
pub struct WorkerOutput {
    rx: mpsc::Receiver<Vec<u8>>,
    until: Arc<Mutex<Instant>>,
    chunk: Vec<u8>,
    pos: usize,
    /// 기다림을 POLL마다 끊어 보는 깨움 조건([`output_wake`]).
    wake: Box<dyn Fn() -> Option<io::ErrorKind> + Send>,
}

/// 중계(bridged) 읽기만 콘솔 제어 신호(TimedOut)·출력 예산 위반(QuotaExceeded)에 깬다(plan §2-26 a). 그 밖의 읽기는
/// 예전처럼 EOF나 단계 deadline까지 읽는다(conformance harness 동결).
fn output_wake(
    violated: Arc<OnceLock<Limit>>,
    bridged: Arc<AtomicBool>,
    stop_wakes: Arc<AtomicBool>,
    signalled: impl Fn() -> bool + Send + 'static,
) -> Box<dyn Fn() -> Option<io::ErrorKind> + Send> {
    Box::new(move || {
        let bridged = bridged.load(Ordering::SeqCst);
        if bridged && violated.get().is_some() {
            Some(io::ErrorKind::QuotaExceeded)
        } else if (bridged || stop_wakes.load(Ordering::SeqCst)) && signalled() {
            Some(io::ErrorKind::TimedOut)
        } else {
            None
        }
    })
}

impl Read for WorkerOutput {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.chunk.len() && !out.is_empty() {
            // 기다리는 사이 deliver가 deadline을 실행 단계로 옮겼을 수 있으므로 매번 다시 읽는다.
            let left = self.deadline().saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left.min(POLL)) {
                Ok(chunk) => (self.chunk, self.pos) = (chunk, 0),
                // 예산 초과 drain은 위반을 표시한 뒤 송신 쪽을 닫는다. EOF 전에 깨움 조건을 한 번 본다.
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return (self.wake)().map_or(Ok(0), |kind| Err(kind.into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(kind) = (self.wake)() {
                        return Err(kind.into());
                    }
                    if Instant::now() < self.deadline() {
                        continue;
                    }
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
        }
        let n = out.len().min(self.chunk.len() - self.pos);
        out[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl WorkerOutput {
    fn deadline(&self) -> Instant {
        *self.until.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Backend for WindowsBackend {
    type Process = WindowsWorker;
    type Output = WorkerOutput;

    fn now(&mut self) -> Duration {
        self.started.elapsed()
    }

    fn host_info(&mut self) -> HostInfo {
        host_facts().info
    }

    /// When MXC reports PSEC and deny-path support, reports the capabilities that `observe` checks on every run (K4, K5).
    /// The host build is no longer checked here: `doctor` and the conformance probe do that.
    fn capabilities(&mut self) -> Vec<Capability> {
        self.probe_at = Some(self.prepare_origin());
        let mxc = mxc_facts();
        self.mxc_ok = mxc.psec_api_present && mxc.deny_paths;
        if self.mxc_ok {
            crate::policy::PER_RUN.to_vec()
        } else {
            Vec::new()
        }
    }

    fn observe_probe(&mut self, tested_kinds_only: bool) -> bool {
        let (facts, images) = gate::probe(self.hash_images);
        let kinds_ok =
            !tested_kinds_only || gate::drive_kinds_ok(&facts.drives, TESTED_DRIVE_KINDS);
        (self.probe, self.images) = (Some(facts), images);
        // A failed image lock, an unreadable drive list or an untested drive kind refuses the probe (K4, K11, P2-11).
        self.images.is_some() && kinds_ok
    }

    fn prepare(&mut self, policy: &Policy, run_id: &RunId) -> Result<(), Fault> {
        // probe가 이미지를 잠그지 못했으면 Job도 만들지 않는다.
        if self.images.is_none() {
            return Err(Fault::SetupFailed);
        }
        // K3: the state root must not be a reopened path or inside one. Checked before a run directory, a lock or a
        // file is created.
        if !policy::state_root_ok() {
            return Err(Fault::NotEnforceable);
        }
        // spec §5·plan §2-23 c: 실행 디렉터리(없으면 그것이 상속할 상위)가 앱 패키지 그룹·ALL RESTRICTED·capability SID에
        // 허용을 주면 Worker를 만들지 않는다. 아무것도 만들기 전이라 회수 잠금 대상이 아니다.
        if policy::run_dir_grants_ok(run_id, policy.readonly_test()).is_err() {
            return Err(Fault::NotEnforceable);
        }
        // K6: P0 scans the reopened roots now and uses the resulting deny list; an incomplete scan refuses. The scan
        // deadline is the probe time plus the preparation deadline, the instant `prepare_expired` checks at spawn.
        self.deny = None;
        if policy.fixture().is_none() {
            let probe_at = self.probe_at.ok_or(Fault::SetupFailed)?;
            let until = self.started + probe_at + policy.deadlines().prepare;
            self.deny = Some(scan_verdict(policy::subtree_dacl_scan_until(Some(until)))?);
        }
        let outer = Job::create(Limits::outer(policy)).map_err(|_| Fault::SetupFailed)?;
        let worker = Job::create(Limits::worker_only(policy)).map_err(|_| Fault::SetupFailed)?;
        self.jobs = Some((outer, worker));
        Ok(())
    }

    fn spawn_fixed_worker(
        &mut self,
        policy: &Policy,
        run_id: &RunId,
    ) -> Result<WindowsWorker, Fault> {
        let (outer, worker_job) = self.jobs.take().ok_or(Fault::SetupFailed)?;
        let images = self.images.take().ok_or(Fault::SetupFailed)?;
        let drives = self
            .probe
            .as_ref()
            .ok_or(Fault::SetupFailed)?
            .drives
            .clone();
        let deadlines = policy.deadlines();
        // plan §2-23 h: deny 목록을 launcher 생성 전에 보호된 소유자 전용 파일로 쓰고 그 SHA-256만 넘긴다. 목록이
        // 없거나 쓰지 못하면 넣지 못한 것이므로 PolicyNotEnforceable이다.
        let list = match policy.fixture() {
            // plan §2-23 b: only file-canary (the readonly test) adds hosts and the `ro` deny lines.
            Some(_) if policy.readonly_test() => {
                self.test_deny.clone().map(policy::file_canary_deny_list)
            }
            Some(_) => self.test_deny.clone(),
            None => self.deny.take(),
        };
        let written = list
            .ok_or_else(|| io::Error::other("no deny list"))
            .and_then(|list| policy::write_deny_list(run_id, &list, policy.readonly_test()));
        // plan §2-24: 실행 디렉터리 핸들을 얻지 못한 경우도 여기서 launcher 전에 거부한다.
        let Ok((list_sha256, run_dir)) = written else {
            return Err(Fault::NotEnforceable);
        };
        let list_file = ListFile::new(run_id, run_dir, policy.fixture().is_none());
        // spec §6 (4): 생성 전 AppContainer 하위 키 이름을 읽어 둔다(읽기만 한다).
        let keys_before = app_container_keys().ok();
        // Read before the spawn: a container this run gets must be one that nothing here names yet.
        let seen_before = policy
            .fixture()
            .is_none()
            .then(|| seen_containers(keys_before.as_ref()))
            .flatten();
        // 실패하면 외부 Job을 끝내고 비었는지 기다린다. 핸들 drop의 kill-on-close가 마지막 방어다.
        let Ok(launcher) = launcher::start(&outer, run_id, &list_sha256, policy.readonly_test())
        else {
            let _ = outer.terminate();
            let _ = outer.wait_empty(Instant::now() + deadlines.reap);
            return Err(Fault::SetupFailed);
        };
        let launched = Instant::now();
        let launcher_entry = ("launcher", &launcher.process, launcher.pid);
        emit_stage(self.stages, "launcher-created", run_id, &[launcher_entry]);
        if !record(
            &mut self.record,
            ProcessRole::Launcher,
            &launcher.process,
            launcher.pid,
        ) {
            let _ = outer.terminate();
            let _ = outer.wait_empty(Instant::now() + deadlines.reap);
            return Err(Fault::NotRecorded);
        }
        // 결과·진단은 spec §6에 따라 각각 1 MiB 예산이다. 넘치면 위반이다.
        let violated = Arc::new(OnceLock::new());
        let bridged = Arc::new(AtomicBool::new(false));
        let budget = limits::MAX_WORKER_OUTPUT;
        let (out, flag) = (launcher.stdout, violated.clone());
        let stdout = LimitKind::WorkerStdoutBytes;
        let rx = if policy.shared() {
            let (tx, rx) = mpsc::sync_channel(limits::MAX_UNDECODED / PUMP_CHUNK);
            thread::spawn(move || forward(out, &tx));
            rx
        } else {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || drain(out, budget, stdout, Some(tx), &flag, &AtomicU64::new(0)));
            rx
        };
        // shortcut: 진단 내용은 버리고 양만 센다. 가린 진단 보존은 3차 조각에서 붙인다.
        let denied = Arc::new(OnceLock::new());
        let err = FirstLine {
            inner: launcher.stderr,
            line: Vec::new(),
            seen: denied.clone(),
        };
        let diag = Arc::new(AtomicU64::new(0));
        let (flag, count) = (violated.clone(), diag.clone());
        let stderr = LimitKind::WorkerStderrBytes;
        thread::spawn(move || drain(err, budget, stderr, None, &flag, &count));
        let until = match self.probe_at.filter(|_| policy.one_preparation_deadline()) {
            Some(probe_at) => self.started + probe_at + deadlines.prepare,
            None => Instant::now() + deadlines.prepare,
        };
        let read_until = Arc::new(Mutex::new(until));
        // run-code and conformance keep their waits.
        let stopped = || policy.one_preparation_deadline() && control::stop_requested();
        let found =
            find_worker(&outer, &launcher.process, launcher.pid, until, stopped).and_then(|pid| {
                // PID 재사용을 막으려고 연 핸들이 외부 Job 안인지 다시 보고 생성 시각을 기록한다.
                let unheld = (Fault::SetupFailed, Some(Why::Handle));
                let worker = process::open(pid).map_err(|_| unheld)?;
                match (outer.contains(raw(&worker)), process::created(&worker)) {
                    (Ok(true), Ok(created)) => Ok((worker, pid, created)),
                    _ => Err(unheld),
                }
            });
        let (worker, worker_pid, worker_created) = match found {
            Ok(found) => found,
            Err((fault, why)) => {
                // run-code-fixes spec §3: 상태는 정지 전에 모으고 줄은 정지 뒤에 낸다. launcher가 종료 코드 3으로
                // 끝난 NotEnforceable은 대개 launcher 진단 파일이 있으므로 내지 않는다.
                // A stop is no identification failure, so it has no line.
                let state = why
                    .filter(|_| matches!(fault, Fault::SetupFailed))
                    .map(|why| Unidentified {
                        why,
                        denied_roots: DeniedRoots::of(denied.get()),
                        launcher: process::exit_code(&launcher.process)
                            .map_or(LauncherState::Running, LauncherState::Exited),
                        waited_ms: u64::try_from(launched.elapsed().as_millis())
                            .unwrap_or(u64::MAX),
                    });
                // Worker를 식별하지 못했으므로 바로 외부 종료로 넘어간다(spec §6, 회수 미확인).
                let mut halt = Halt {
                    started: Instant::now(),
                    outer: &outer,
                    worker_job: &worker_job,
                    launcher: &launcher.process,
                    worker: None,
                    first_stop: None,
                };
                stop(&mut halt, deadlines.reap);
                if let Some(state) = state {
                    emit_unidentified(&mut io::stderr(), run_id, &state);
                }
                return Err(fault);
            }
        };
        let worker_entry = ("worker", &worker, worker_pid);
        emit_stage(
            self.stages,
            "worker-in-outer-job",
            run_id,
            &[launcher_entry, worker_entry],
        );
        if !record(&mut self.record, ProcessRole::Worker, &worker, worker_pid) {
            stop(
                &mut Halt {
                    started: Instant::now(),
                    outer: &outer,
                    worker_job: &worker_job,
                    launcher: &launcher.process,
                    worker: Some((&worker, worker_created)),
                    first_stop: None,
                },
                deadlines.reap,
            );
            return Err(Fault::NotRecorded);
        }
        let stop_wakes = Arc::new(AtomicBool::new(false));
        Ok(WindowsWorker {
            outer,
            worker_job,
            launcher: launcher.process,
            launcher_pid: launcher.pid,
            worker,
            worker_pid,
            worker_created,
            run_id: run_id.clone(),
            stdin: Some(launcher.stdin),
            stdout: Some(WorkerOutput {
                rx,
                until: read_until.clone(),
                chunk: Vec::new(),
                pos: 0,
                wake: output_wake(
                    violated.clone(),
                    bridged.clone(),
                    stop_wakes.clone(),
                    control::stop_requested,
                ),
            }),
            read_until,
            bridged,
            stop_wakes,
            seen_before,
            violated,
            policy: *policy,
            images,
            drives,
            token: OnceCell::new(),
            mxc_ok: self.mxc_ok,
            denied,
            diag,
            stages: self.stages,
            first_stop: None,
            input: None,
            cancelled_at: None,
            launcher_handles: launcher.handles,
            run_until: None,
            container: OnceCell::new(),
            is_app_container: OnceCell::new(),
            checks: OnceCell::new(),
            token_detail: OnceCell::new(),
            keys_before,
            moniker: OnceCell::new(),
            _list_file: list_file,
        })
    }

    fn record_processes(&mut self, record: ProcessRecord) {
        self.record = Some(record);
    }

    fn prepare_origin(&mut self) -> Duration {
        if self.counts_from_start {
            Duration::ZERO
        } else {
            self.started.elapsed()
        }
    }

    fn wake_on_stop(&mut self, p: &mut WindowsWorker) {
        p.stop_wakes.store(true, Ordering::SeqCst);
    }

    /// spec §5 Ready 관측. 호출자는 먼저 worker_output으로 Worker Hello를 받아야 한다(3차 조각에서 연결).
    /// Worker 전용 Job 연결은 Worker가 이미지 로딩 완화를 적용한 것을 관측한 뒤에만 한다. 완화는 Worker의 main이
    /// 돌았다는 뜻이고, SDK는 자체 Job 연결 뒤에 재개하므로 중첩 순서가 SDK Job 아래가 된다.
    /// 이 실행에서 실제로 확인한 것만 enforced에 넣는다. 조합 관문 기능은 P0 행의 Worker 토큰 집합이 같을 때만 넣는다.
    fn observe(&mut self, p: &WindowsWorker) -> Observation {
        let outer_limits = Limits::outer(&p.policy);
        // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
        let host = process::token_facts(unsafe { GetCurrentProcess() });
        let worker_token = process::token_facts(raw(&p.worker));
        if let Ok(t) = &worker_token {
            let _ = p.token.set(t.gate_set());
            let _ = p.is_app_container.set(t.app_container);
        }
        if let Ok(container) = process::container(raw(&p.worker)) {
            // spec §6 (4): Mappings\<SID>의 Moniker를 Ready 때 읽어 둔다. 읽지 못하면 비워 둔다.
            if let Ok(moniker) = app_container_moniker(&container.0) {
                let _ = p.moniker.set(moniker);
            }
            let _ = p.container.set(container);
        }
        // spec §3: 허용할 capability SID는 실행마다 이름에서 계산한다. 실패하면 토큰 검사가 거부한다.
        let capability = process::agentic_capability_sid().ok();
        if let (Ok(host), Ok(t)) = (&host, &worker_token) {
            let _ = p
                .token_detail
                .set(t.detail(&host.user, capability.as_deref()));
        }
        let token_ok = host.is_ok_and(|host| {
            worker_token
                .as_ref()
                .is_ok_and(|t| t.acceptable(&host.user, capability.as_deref()))
        });
        // 경로와 함께 파일 ID가 launcher 생성 전에 잠가 해시한 이미지와 같아야 한다(D-4).
        let image_ok = || {
            policy::worker_image().is_ok_and(|expected| {
                process::image_path(raw(&p.worker)).is_ok_and(|a| {
                    process::same_path(&a, &expected)
                        && gate::path_file_id(&a).is_ok_and(|id| id == p.images.worker.id)
                })
            })
        };
        // shortcut: AppContainer Worker를 Host가 중첩 Job에 넣을 수 있는지는 B-04에서 실측한다.
        let attach = || {
            let attached = p.worker_job.assign(raw(&p.worker)).is_ok();
            if attached {
                p.stage("worker-job-attached");
            }
            attached
        };
        let supervised = || {
            process::running(&p.launcher)
                && p.violated.get().is_none()
                && p.outer
                    .pids()
                    .is_ok_and(|pids| worker_in(&pids, p.launcher_pid) == Some(p.worker_pid))
                // 연결 전 구간의 추가 생성을 누적 수로 탐지한다.
                && p.outer.accounting().is_ok_and(|(total, active)| {
                    total == outer_limits.active_processes && active == total
                })
                && p.worker_job.contains(raw(&p.worker)).unwrap_or(false)
                && p.outer.limits().is_ok_and(|l| l == outer_limits)
                && p.worker_job
                    .limits()
                    .is_ok_and(|l| l == Limits::worker_only(&p.policy))
                // launcher가 실제로 거부한 루트가 probe 때의 문자 드라이브와 같아야 한다(D-4).
                && denied_roots(p).is_some_and(|roots| same_roots(roots, &p.drives))
        };
        let checks = ready_checks(
            [
                &|| process::running(&p.worker),
                &image_ok,
                &|| token_ok,
                &|| process::image_load_policy(raw(&p.worker)).is_ok_and(process::image_load_ok),
            ],
            attach,
            supervised,
        );
        let _ = p.checks.set(checks);
        let supervised = ready_supervised(
            &checks,
            &p.policy,
            p.seen_before.as_ref(),
            p.container.get().map(|(sid, _)| sid.as_str()),
            p.moniker.get().map(Option::as_deref),
            &p.run_id,
            &mut io::stderr(),
        );
        let enforced = credit(&p.policy, supervised, p.mxc_ok);
        Observation {
            alive: checks.alive == Some(true),
            supervised,
            enforced,
        }
    }

    fn take_output(&mut self, process: &mut WindowsWorker) -> Option<WorkerOutput> {
        process.stdout.take()
    }

    fn deliver(&mut self, p: &mut WindowsWorker, frame: &[u8], deadline: Duration) -> RunOutcome {
        if !self.send(p, frame, deadline) {
            return RunOutcome::WorkerTerminated;
        }
        self.supervise(p)
    }

    fn send(&mut self, p: &mut WindowsWorker, frame: &[u8], deadline: Duration) -> bool {
        let Some(frame) = wire_bytes(frame) else {
            return false;
        };
        let diag_before = p.diag.load(Ordering::SeqCst);
        let Some(tx) = open_input(p) else {
            return false;
        };
        if tx.send(frame).is_err() {
            return false;
        }
        p.input = Some(tx);
        let until = Instant::now() + deadline;
        hold_output(&p.read_until, until);
        p.run_until = Some((until, diag_before));
        true
    }

    fn supervise(&mut self, p: &mut WindowsWorker) -> RunOutcome {
        let Some((until, diag_before)) = p.run_until else {
            return RunOutcome::WorkerTerminated;
        };
        if let Some(delay) = p.policy.launcher_exit_delay() {
            return launcher_exit(p, until, delay, diag_before);
        }
        let outcome = loop {
            if p.violated.get().is_some() {
                break RunOutcome::WorkerTerminated;
            }
            // plan §2-26 a: 콘솔 제어 신호면 deadline과 같이 돌아오고 supervisor가 user Cancel 경로로 넘긴다.
            // A relay stop request (m2-run-code spec R10) returns the same way; the supervisor picks its cause.
            if control::stop_requested() {
                return RunOutcome::TimedOut;
            }
            let slice = until.saturating_duration_since(Instant::now()).min(POLL);
            match process::wait_first([&p.worker, &p.launcher], slice) {
                Ok(Some(0)) if launcher_outlived(p) => return RunOutcome::Finished,
                Ok(None) if Instant::now() < until => {}
                Ok(None) => return RunOutcome::TimedOut,
                // launcher가 Worker보다 먼저 끝났거나 순서가 모호하거나 감시가 실패했다.
                _ => break RunOutcome::WorkerTerminated,
            }
        };
        // 위반이므로 정지 순서(Worker 먼저)를 바로 시작한다. 나머지 단계는 회수가 잇는다(spec §6).
        p.stop_worker_now();
        outcome
    }

    fn bridge(&mut self, p: &mut WindowsWorker) {
        p.bridged.store(true, Ordering::SeqCst);
    }

    fn serve(&mut self, p: &mut WindowsWorker, lifetime: Duration) -> bool {
        p.input = open_input(p);
        // A shared Worker's supervisor sees a stop request itself; a woken read would look like the Worker's end.
        p.stop_wakes.store(false, Ordering::SeqCst);
        hold_output(&p.read_until, Instant::now() + lifetime);
        p.input.is_some()
    }

    fn inspect(&mut self, p: &WindowsWorker) -> Inspection {
        let intact = p.outer.pids().ok().map(|pids| {
            worker_in(&pids, p.launcher_pid) == Some(p.worker_pid)
                && process::running(&p.launcher)
                && process::running(&p.worker)
        });
        Inspection {
            drives_changed: drives_changed(&p.drives, gate::drive_types()),
            intact,
            user_time: process::user_time(&p.worker).ok(),
        }
    }

    fn close_input(&mut self, p: &mut WindowsWorker, grace: Duration) {
        // The writer thread drops stdin when its sender goes; a Worker that does not leave is stopped by the reap.
        p.input = None;
        let _ = control::wait(raw(&p.worker), grace);
    }

    fn write(&mut self, p: &mut WindowsWorker, frame: &[u8]) -> bool {
        wire_bytes(frame)
            .and_then(|wire| p.input.as_ref()?.send(wire).ok())
            .is_some()
    }

    /// plan §2-20 h: 열린 stdin으로 Cancel 하나를 보내고 유예 안에서 Worker 종료를 기다린다. 감독이 이미 Worker를
    /// 정지했으면 그 종료는 자체 종료가 아니다.
    fn cancel(&mut self, p: &mut WindowsWorker, frame: &[u8], grace: Duration) -> Option<bool> {
        let wire = wire_bytes(frame)?;
        let bridged = p.bridged.load(Ordering::SeqCst);
        pass_cancel(&mut p.input, bridged, wire, || {
            p.cancelled_at = Some(Instant::now());
            self_exited(p.first_stop, || {
                control::wait(raw(&p.worker), grace).unwrap_or(false)
            })
        })
    }

    /// spec §6 정지 순서와 자원 회수 판정. 실행 디렉터리의 ACE는 harness가 그 디렉터리를 지우기 전인 여기서 본다.
    /// Cancel을 보냈으면 정지 순서에는 Cancel 시각부터 잰 회수 deadline의 남은 시간만 준다.
    fn enter(&mut self, run_id: &RunId, phase: Phase) -> bool {
        control::enter(run_id, phase)
    }

    fn signalled(&mut self) -> bool {
        control::signalled()
    }

    fn reaped(&mut self, run_id: &RunId, cleanup: Cleanup) -> Cleanup {
        control::reaped(run_id, cleanup)
    }

    fn output_limit(&mut self, p: &WindowsWorker) -> Option<Limit> {
        p.violated.get().copied()
    }

    fn terminate(&mut self, p: WindowsWorker) -> Reap {
        let spent = p.cancelled_at.map_or(Duration::ZERO, |at| at.elapsed());
        // 회수 뒤에도 출력이 닫힐 때까지(Cancel 시각부터 잰 회수 deadline 안) WorkerOutput을 읽을 수 있게 한다. 실행
        // deadline에 멈춘 읽기는 아직 pump가 넘기지 않은 Worker 프레임을 놓친다(plan §2-20 h frames_after_cancel).
        hold_output(
            &p.read_until,
            p.cancelled_at.unwrap_or_else(Instant::now) + p.policy.deadlines().reap,
        );
        let stopped = stop(
            &mut p.halt(),
            p.policy.deadlines().reap.saturating_sub(spent),
        );
        let stopped_at = self.now();
        let sid = p.container.get().map(|(sid, _)| sid.as_str());
        let aces = sid.and_then(|sid| {
            ace_paths(&p.run_id).map(|[dir, image, run]| {
                [(dir, false), (image, false), (run, true)]
                    .map(|(path, absent_ok)| policy::has_sid_ace(&path, sid, absent_ok))
            })
        });
        let moniker = p.moniker.get().map(Option::as_deref);
        // After reclamation this run's keys are opened by name; enumeration serves only the `Storage` name difference.
        let keys = keys_released(
            sid,
            moniker,
            p.keys_before.as_ref(),
            key_exists,
            || subkeys("Storage"),
            mapping_monikers,
        );
        let released = released(&stopped, aces_released(aces), keys);
        // 열거 뒤에 붙은 드라이브는 deny 목록에 없으므로 probe 때와 다르면 위반이다(D-4). 읽지 못해도 위반이다.
        let violation = drives_changed(&p.drives, gate::drive_types());
        let checks = self.now().saturating_sub(stopped_at);
        self.last_reap = Some(ReapDetail {
            stopped,
            launcher_exit: process::exit_code(&p.launcher),
            released,
            checks,
        });
        Reap {
            process_gone: released[1],
            resources_released: rank(&[released[0], released[2], released[3]]),
            violation,
            stopped_at,
            checks,
        }
    }
}

/// Takes the Worker's stdin for a writer thread and returns its sender, so that a full pipe never keeps the supervising
/// thread past a deadline; ending the Job ends the write. The same thread sends Start, ToolResult and Cancel
/// (run-code-slice spec §5, plan §2-20 h), and stdin closes when the sender goes.
fn open_input(p: &mut WindowsWorker) -> Option<mpsc::Sender<Vec<u8>>> {
    let mut stdin = p.stdin.take()?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for frame in rx {
            if stdin.write_all(&frame).is_err() {
                break;
            }
        }
    });
    Some(tx)
}

/// Writes the one Cancel, then waits for the Worker's own exit; None when it could not be written. A Worker that ran a
/// script (`bridged`) leaves only when its input closes, so that happens in between (long-parallel-runs spec S7).
fn pass_cancel(
    input: &mut Option<mpsc::Sender<Vec<u8>>>,
    bridged: bool,
    cancel: Vec<u8>,
    wait: impl FnOnce() -> bool,
) -> Option<bool> {
    input.as_ref()?.send(cancel).ok()?;
    if bridged {
        // The writer thread still writes what it was given, then drops stdin.
        *input = None;
    }
    Some(wait())
}

/// Cancel 유예 안 자체 종료 여부. 감독이 이미 정지 순서의 Worker 정지를 했으면(first_stop) 그 종료는 Host가 한
/// 것이므로 기다리지 않고 거짓이다.
fn self_exited(first_stop: Option<Option<bool>>, exited: impl FnOnce() -> bool) -> bool {
    first_stop.is_none() && exited()
}

/// WorkerOutput 읽기 deadline을 until로 바꾼다. 같은 Arc를 쥔 reader의 다음 읽기부터 적용된다.
fn hold_output(read_until: &Mutex<Instant>, until: Instant) {
    *read_until.lock().unwrap_or_else(|e| e.into_inner()) = until;
}

/// Capability credit (K4). Only when every supervision observation held and MXC reported PSEC and deny-path support at
/// probe is anything credited: the nine required capabilities for the P0 policy, the per-run four for the conformance
/// policy. The token set is observed against the fixed allow lists in `supervised`, not compared with a row.
fn credit(policy: &Policy, supervised: bool, mxc_ok: bool) -> Vec<Capability> {
    if supervised && mxc_ok {
        policy.required().to_vec()
    } else {
        Vec::new()
    }
}

/// K6: a scan that did not finish (over a cap, past the deadline, an unlistable top-level root, an underivable capability
/// SID) refuses with no partial list; a complete scan gives the deny list whatever number of entries it lists.
fn scan_verdict(scan: io::Result<SubtreeScan>) -> Result<Vec<String>, Fault> {
    scan.map(|scan| scan.deny_list())
        .map_err(|_| Fault::NotEnforceable)
}

/// launcher가 보고한 거부 루트와 probe 때 문자 드라이브 루트가 집합으로 같다.
fn same_roots(denied: &[String], probe: &[(String, &'static str)]) -> bool {
    let mut a: Vec<&str> = denied.iter().map(String::as_str).collect();
    let mut b: Vec<&str> = probe.iter().map(|(root, _)| root.as_str()).collect();
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

/// 회수 때 다시 읽은 (루트, 종류) 집합이 probe 때와 다르거나 읽지 못했다.
fn drives_changed(
    probe: &[(String, &'static str)],
    now: io::Result<Vec<(String, &'static str)>>,
) -> bool {
    now.map_or(true, |mut now| {
        let mut probe = probe.to_vec();
        probe.sort_unstable();
        now.sort_unstable();
        now != probe
    })
}

/// launcher의 거부 루트 줄을 준비 deadline까지 기다린다. 오지 않거나 형식이 틀리면 None.
fn denied_roots(p: &WindowsWorker) -> Option<&Vec<String>> {
    let until = *p.read_until.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(seen) = p.denied.get() {
            return seen.as_ref();
        }
        if Instant::now() >= until {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// launcher stderr의 첫 줄(고정 형식 진단)만 상한 안에서 떼어 해석하고, 바이트는 그대로 흘려보낸다.
struct FirstLine<R> {
    inner: R,
    line: Vec<u8>,
    seen: Arc<OnceLock<Option<Vec<String>>>>,
}

impl<R: Read> Read for FirstLine<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if self.seen.get().is_none() {
            let end = buf[..n].iter().position(|&b| b == b'\n');
            self.line.extend_from_slice(&buf[..end.unwrap_or(n)]);
            if end.is_some() || n == 0 || self.line.len() > launcher::DENIED_LINE_MAX {
                let parsed = end.and_then(|_| launcher::parse_denied_line(&self.line));
                let _ = self.seen.set(parsed);
            }
        }
        Ok(n)
    }
}

/// child-deny-launcher-exit(시험 정책 전용, plan §2-23 g). Worker가 Start를 받아 stderr에 쓰기 시작하면
/// launcher를 끝내고, launcher 종료+[`LAUNCHER_EXIT_WINDOW`] 창(delay 안)이 끝날 때까지 관측만 한 뒤 정지 순서를
/// 시작한다. SDK Job이 launcher와 함께 Worker를 끝내야 한다(Worker가 launcher보다 오래 살 수 없음). launcher가 먼저
/// 끝났으므로 결과는 위반이다.
fn launcher_exit(
    p: &mut WindowsWorker,
    until: Instant,
    delay: Duration,
    diag_before: u64,
) -> RunOutcome {
    while p.diag.load(Ordering::SeqCst) == diag_before {
        if Instant::now() >= until {
            p.stop_worker_now();
            return RunOutcome::TimedOut;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // Host가 launcher를 전용 종료 코드로 직접 끝낸다. 정지 순서는 이를 외부 종료로 기록하고 회수는 미확인이다(spec §6).
    launcher_kill_window(
        &mut KillWindow {
            started: Instant::now(),
            p,
        },
        delay,
    );
    RunOutcome::WorkerTerminated
}

/// FILETIME(100 ns) 종료 시각: Worker가 launcher 종료+[`LAUNCHER_EXIT_WINDOW`] 안에 끝났다(경계 포함).
fn within_window(launcher: u64, worker: u64) -> bool {
    worker <= launcher.saturating_add(LAUNCHER_EXIT_WINDOW.as_nanos() as u64 / 100)
}

/// [`launcher_kill_window`]의 Windows 단계.
struct KillWindow<'a> {
    started: Instant,
    p: &'a mut WindowsWorker,
}

impl LauncherKill for KillWindow<'_> {
    fn now(&mut self) -> Duration {
        self.started.elapsed()
    }

    fn kill_launcher(&mut self) {
        let _ = process::terminate(&self.p.launcher);
    }

    fn wait_launcher(&mut self, timeout: Duration) -> Option<Duration> {
        process::wait(&self.p.launcher, timeout)
            .ok()?
            .then(|| self.started.elapsed())
    }

    fn sleep_until(&mut self, at: Duration) {
        thread::sleep(at.saturating_sub(self.started.elapsed()));
    }

    fn stop_worker(&mut self) {
        self.p.stop_worker_now();
    }
}

/// Worker가 끝났을 때 launcher가 아직 살아 있거나 분명히 더 늦게 끝났다. 같은 시각이면 모호하므로 아니다.
fn launcher_outlived(p: &WindowsWorker) -> bool {
    process::running(&p.launcher)
        || matches!(
            (process::exit_time(&p.worker), process::exit_time(&p.launcher)),
            (Ok(worker), Ok(launcher)) if launcher > worker
        )
}

/// Drains the pipe to its end through a fixed buffer, counting the bytes; it keeps draining after the receiver is gone
/// so the Worker never blocks. Over the budget it records the violation and stops: `kind` (the stream) and the bytes
/// counted, including the crossing chunk; the first pump to cross wins.
/// The stdout pump of a shared Worker: no total budget, because each run has its own, but a full queue makes the Worker
/// wait. After the reader has gone it reads on to the end, so that the launcher can exit.
fn forward(mut from: impl Read, sink: &mpsc::SyncSender<Vec<u8>>) {
    let mut buf = [0u8; PUMP_CHUNK];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        let _ = sink.send(buf[..n].to_vec());
    }
}

fn drain(
    mut from: impl Read,
    budget: u64,
    kind: LimitKind,
    sink: Option<mpsc::Sender<Vec<u8>>>,
    violated: &OnceLock<Limit>,
    total: &AtomicU64,
) {
    let mut buf = [0u8; PUMP_CHUNK];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        let observed = total.fetch_add(n as u64, Ordering::SeqCst) + n as u64;
        if observed > budget {
            let _ = violated.set(Limit { kind, observed });
            return;
        }
        if let Some(tx) = &sink {
            let _ = tx.send(buf[..n].to_vec());
        }
    }
}

/// spec §6 정지 순서의 Windows 단계. worker는 외부 Job 소속을 확인해 연 핸들과 그때 읽은 생성 시각이다.
struct Halt<'a> {
    started: Instant,
    outer: &'a Job,
    worker_job: &'a Job,
    launcher: &'a OwnedHandle,
    worker: Option<(&'a OwnedHandle, u64)>,
    /// 감독이 이미 Worker 정지를 했으면 그 결과.
    first_stop: Option<Option<bool>>,
}

impl StopSteps for Halt<'_> {
    fn now(&mut self) -> Duration {
        self.started.elapsed()
    }

    fn stop_worker(&mut self) -> Option<bool> {
        if let Some(done) = self.first_stop {
            return done;
        }
        let (worker, created) = self.worker?;
        if !process::running(worker) {
            return Some(false);
        }
        // Ready 뒤에는 Host 소유 Worker 전용 Job으로 끝낸다.
        if self.worker_job.contains(raw(worker)).unwrap_or(false) {
            return self.worker_job.terminate().is_ok().then_some(true);
        }
        // 그 전에는 외부 Job 소속과 생성 시각을 다시 확인한 Host의 Worker 핸들로만 끝낸다.
        (self.outer.contains(raw(worker)).unwrap_or(false)
            && process::created(worker).is_ok_and(|c| c == created)
            && process::terminate(worker).is_ok())
        .then_some(true)
    }

    fn wait_launcher(&mut self, timeout: Duration) -> Option<u32> {
        control::wait(raw(self.launcher), timeout)
            .ok()?
            .then(|| process::exit_code(self.launcher))?
    }

    fn kill_outer(&mut self) {
        // 실패하면 아래 Job 빔 관측이 실패로 드러난다.
        let _ = self.outer.terminate();
    }

    /// 0 ms 조회가 아니라 남은 deadline까지 Job 빔과 두 프로세스 객체 신호를 각각 기다린다.
    fn wait_gone(&mut self, timeout: Duration) -> [Option<bool>; 3] {
        let until = Instant::now() + timeout;
        let left = || until.saturating_duration_since(Instant::now());
        // plan §2-26 a: 정지 순서 대기는 신호 event에도 깨고 회수를 계속한다.
        let launcher = control::wait(raw(self.launcher), left()).ok();
        let worker = self
            .worker
            .and_then(|(w, _)| control::wait(raw(w), left()).ok());
        [self.outer.wait_empty(until), launcher, worker]
    }

    fn worker_exit(&mut self) -> Option<u32> {
        self.worker.and_then(|(w, _)| process::exit_code(w))
    }
}

/// Writes down one created process; true when there is nowhere to write it.
fn record(
    record: &mut Option<ProcessRecord>,
    role: ProcessRole,
    process: &OwnedHandle,
    pid: u32,
) -> bool {
    record.as_mut().is_none_or(|record| {
        process::created(process).is_ok_and(|created| record(role, pid, created))
    })
}

/// What names a container before the spawn: SIDs from `Mappings` and the image access lists, names from `Storage`
/// (all lowercase).
#[derive(Debug)]
struct SeenContainers {
    sids: BTreeSet<String>,
    names: BTreeSet<String>,
}

fn seen_containers(keys: Option<&AppContainerKeys>) -> Option<SeenContainers> {
    let keys = keys?;
    let image = policy::worker_image().ok()?;
    let mut sids = keys.mappings.clone();
    for path in [image.parent()?, image.as_path()] {
        sids.extend(policy::app_container_sids(path).ok()?);
    }
    Some(SeenContainers {
        sids,
        names: keys.storage.clone(),
    })
}

/// Windows chooses the container and no document promises a new one each time; leftovers are harmless only for a SID
/// and a name that nothing named before. An unread list, SID or name is not fresh.
fn fresh_container(
    seen: Option<&SeenContainers>,
    sid: Option<&str>,
    name: Option<Option<&str>>,
) -> bool {
    let (Some(seen), Some(sid), Some(Some(name))) = (seen, sid, name) else {
        return false;
    };
    !seen.sids.contains(&sid.to_ascii_lowercase())
        && !seen.names.contains(&name.to_ascii_lowercase())
}

/// The supervision verdict at Ready. The product policy also needs a container never seen here (conformance fixtures
/// keep their frozen checks); one that is not fresh is named on `out`, apart from a failed supervision check.
fn ready_supervised(
    checks: &ReadyChecks,
    policy: &Policy,
    seen: Option<&SeenContainers>,
    sid: Option<&str>,
    name: Option<Option<&str>>,
    run_id: &RunId,
    out: &mut impl Write,
) -> bool {
    if checks.supervised != Some(true) {
        return false;
    }
    let fresh = policy.fixture().is_some() || fresh_container(seen, sid, name);
    if !fresh {
        // A failed write changes nothing (as `emit_stage`).
        let line = format!(
            "codemode-diagnostic container-not-fresh run={}\n",
            run_id.as_str()
        );
        let _ = out.write_all(line.as_bytes());
    }
    fresh
}

/// spec §6 회수 네 조건. (3)·(4)는 Worker AppContainer SID의 ACE와 AppContainer 키 관측이다.
fn released(stopped: &Stopped, aces: Option<bool>, keys: Option<bool>) -> [Option<bool>; 4] {
    [stopped.launcher_clean(), stopped.gone(), aces, keys]
}

/// spec §6 (3): 경로별 "ACE 있음" 관측. SID를 모르면(None) 판정할 수 없고, 남은 ACE는 실패, 읽지 못한 경로는 미확인이다.
fn aces_released(found: Option<[io::Result<bool>; 3]>) -> Option<bool> {
    rank(&found?.map(|has| has.ok().map(|has| !has)))
}

/// The paths of (3): the image directory, the Worker image and this run's `<root>\runs\RUN_ID`; None when unresolved.
fn ace_paths(run_id: &RunId) -> Option<[PathBuf; 3]> {
    let image = policy::worker_image().ok()?;
    let dir = image.parent()?.to_path_buf();
    let run = state_root().ok()?.join("runs").join(run_id.as_str());
    Some([dir, image, run])
}

/// HKCU AppContainer `Mappings`(SID 이름)·`Storage`(moniker 이름) 하위 키 이름(소문자).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct AppContainerKeys {
    mappings: BTreeSet<String>,
    storage: BTreeSet<String>,
}

/// spec §6 (4). `moniker` is the `Moniker` of `Mappings\<SID>` read at Ready (Some(None): no entry; None: unread). A key
/// that existed before creation may not be this run's, so it is unconfirmed; one left after reclamation is a failure.
/// The keys are opened by name (`exists`), because a concurrent delete shifts the enumeration index and could skip this
/// run's key. Without a `Mappings` entry, a new `Storage` name cannot be tied to the run's SID: it is ignored only when
/// the `Mappings` key of another SID carries it as its `Moniker`, and is unconfirmed otherwise.
fn keys_released(
    sid: Option<&str>,
    moniker: Option<Option<&str>>,
    before: Option<&AppContainerKeys>,
    exists: impl Fn(&str, &str) -> io::Result<bool>,
    storage_now: impl FnOnce() -> io::Result<BTreeSet<String>>,
    mappings_now: impl FnOnce() -> io::Result<Vec<(String, Option<String>)>>,
) -> Option<bool> {
    let (sid, moniker, before) = (sid?.to_ascii_lowercase(), moniker?, before?);
    if before.mappings.contains(&sid) || moniker.is_some_and(|m| before.storage.contains(m)) {
        return None;
    }
    let storage_left = match moniker {
        Some(m) => exists("Storage", m).ok(),
        None => match storage_now() {
            Ok(now) if now.is_subset(&before.storage) => Some(false),
            Ok(now) => mappings_now().ok().and_then(|mappings| {
                let another_apps = |name: &String| {
                    mappings
                        .iter()
                        .any(|(other, m)| *other != sid && m.as_ref() == Some(name))
                };
                now.difference(&before.storage)
                    .all(another_apps)
                    .then_some(false)
            }),
            Err(_) => None,
        },
    };
    let mapping_left = exists("Mappings", &sid).ok();
    rank(&[mapping_left.map(|l| !l), storage_left.map(|l| !l)])
}

/// Every `Mappings` key (lowercase SID) with its `Moniker`. One unreadable key fails the whole read.
fn mapping_monikers() -> io::Result<Vec<(String, Option<String>)>> {
    subkeys("Mappings")?
        .into_iter()
        .map(|sid| app_container_moniker(&sid).map(|moniker| (sid, moniker)))
        .collect()
}

/// 회수 뒤 `APP_CONTAINER_KEY\parent\name`을 직접 연다. 읽기만 한다.
fn key_exists(parent: &str, name: &str) -> io::Result<bool> {
    // 다른 키를 가리키게 되는 이름은 판정하지 않는다.
    if name.is_empty() || name.contains('\\') {
        return Err(io::Error::from_raw_os_error(ERROR_INVALID_DATA as i32));
    }
    let path = wide(&format!(r"{APP_CONTAINER_KEY}\{parent}\{name}"));
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: NUL로 끝나는 이름과 지역 출력 변수만 넘긴다. 읽기 권한만 연다.
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut key) };
    if status == ERROR_SUCCESS {
        // SAFETY: 위에서 연 키를 한 번만 닫는다.
        unsafe { RegCloseKey(key) };
    }
    key_presence(status)
}

/// RegOpenKeyExW 결과: 성공은 있음, ERROR_FILE_NOT_FOUND만 없음이고 그 밖의 오류는 미확인이다.
fn key_presence(status: u32) -> io::Result<bool> {
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// lifecycle-fault controller(plan §2-20 f, spec §6 (4)): HKCU AppContainer `Mappings`·`Storage` 하위 키 이름(소문자).
pub fn app_container_names() -> io::Result<(BTreeSet<String>, BTreeSet<String>)> {
    app_container_keys().map(|k| (k.mappings, k.storage))
}

fn app_container_keys() -> io::Result<AppContainerKeys> {
    Ok(AppContainerKeys {
        mappings: subkeys("Mappings")?,
        storage: subkeys("Storage")?,
    })
}

/// `APP_CONTAINER_KEY\name`의 하위 키 이름(소문자). 키가 없으면 빈 집합이다. 읽기만 한다.
fn subkeys(name: &str) -> io::Result<BTreeSet<String>> {
    hkcu_subkeys(&format!(r"{APP_CONTAINER_KEY}\{name}"))
}

/// 이전 실행이 남긴 HKCU 시험 키(`Software\local-codemode-test\*`, plan §2-22 a 고아 보고). 읽기만 한다.
pub fn registry_test_keys() -> io::Result<BTreeSet<String>> {
    hkcu_subkeys(codemode_protocol::REGISTRY_TEST_PARENT)
}

/// HKCU `path`의 하위 키 이름(소문자). 키가 없으면 빈 집합이다. 읽기만 한다.
fn hkcu_subkeys(path: &str) -> io::Result<BTreeSet<String>> {
    let path = wide(path);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: NUL로 끝나는 고정 이름과 지역 출력 변수만 넘긴다. 하위 키 열거 권한만 연다.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            KEY_ENUMERATE_SUB_KEYS,
            &mut key,
        )
    };
    match status {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND => return Ok(BTreeSet::new()),
        code => return Err(io::Error::from_raw_os_error(code as i32)),
    }
    let mut names = BTreeSet::new();
    let result = (0..).try_for_each(|i| {
        // 레지스트리 키 이름은 최대 255자다.
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: 위에서 연 키와 길이를 알려 준 지역 버퍼만 넘긴다. 나머지 출력은 null이다.
        let status = unsafe {
            RegEnumKeyExW(
                key,
                i,
                buf.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        match status {
            ERROR_SUCCESS => {
                let name = String::from_utf16_lossy(&buf[..len as usize]);
                names.insert(name.to_ascii_lowercase());
                Ok(())
            }
            ERROR_NO_MORE_ITEMS => Err(None),
            code => Err(Some(io::Error::from_raw_os_error(code as i32))),
        }
    });
    // SAFETY: 위에서 연 키를 한 번만 닫는다.
    unsafe { RegCloseKey(key) };
    match result {
        Err(Some(e)) => Err(e),
        _ => Ok(names),
    }
}

/// `Mappings\<SID>`의 Moniker 값(소문자). 키나 값이 없으면 None.
pub fn app_container_moniker(sid: &str) -> io::Result<Option<String>> {
    match reg_sz(
        HKEY_CURRENT_USER,
        &format!(r"{APP_CONTAINER_KEY}\Mappings\{sid}"),
        "Moniker",
    ) {
        Ok(moniker) => Ok(Some(moniker.to_ascii_lowercase())),
        Err(ERROR_FILE_NOT_FOUND) => Ok(None),
        Err(code) => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// launcher 말고 외부 Job에 들어온 유일한 프로세스를 Worker로 본다. PID가 보이는 시점은 SDK가 Worker를 정지
/// 상태로 만든 직후일 수 있으므로 여기서는 핸들만 열고 Worker 전용 Job 연결은 Ready 관측에서 한다.
fn find_worker(
    outer: &Job,
    launcher: &OwnedHandle,
    launcher_pid: u32,
    until: Instant,
    stopped: impl Fn() -> bool,
) -> Result<u32, (Fault, Option<Why>)> {
    loop {
        if stopped() {
            return Err((Fault::SetupFailed, None));
        }
        if let Some(code) = process::exit_code(launcher) {
            let fault = if code == u32::from(launcher::EXIT_NOT_ENFORCEABLE) {
                Fault::NotEnforceable
            } else {
                Fault::SetupFailed
            };
            return Err((fault, Some(Why::LauncherExit)));
        }
        let unlisted = (Fault::SetupFailed, Some(Why::Pids));
        let pids = outer.pids().map_err(|_| unlisted)?;
        if pids != [launcher_pid] {
            return worker_in(&pids, launcher_pid).ok_or(unlisted);
        }
        if Instant::now() >= until {
            return Err((Fault::SetupFailed, Some(Why::Timeout)));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// 외부 Job 목록이 정확히 {launcher, 다른 하나}일 때 그 하나.
fn worker_in(pids: &[u32], launcher: u32) -> Option<u32> {
    match *pids {
        [a, b] if a == launcher && b != launcher => Some(b),
        [a, b] if b == launcher && a != launcher => Some(a),
        _ => None,
    }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle()
}

fn check(ok: windows_sys::core::BOOL) -> io::Result<()> {
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// null이면 마지막 OS 오류, 아니면 유일 소유 핸들.
fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 호출자가 방금 OS에서 받은, 다른 소유자가 없는 유효 핸들이다.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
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
    reg_sz(HKEY_LOCAL_MACHINE, VERSION_KEY, name).ok()
}

/// root\key의 문자열 값 name. 실패하면 Win32 오류 코드다.
fn reg_sz(root: HKEY, key: &str, name: &str) -> Result<String, u32> {
    let (key, value) = (wide(key), wide(name));
    let mut buf = [0u16; 512];
    let mut size = size_of_val(&buf) as u32;
    // SAFETY: 고정 형식 키의 문자열을 크기를 알려 준 지역 버퍼로 읽는다. 버퍼가 작으면 실패한다.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status);
    }
    // size는 끝의 NUL을 포함한 바이트 수다.
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    String::from_utf16(&buf[..len]).map_err(|_| ERROR_INVALID_DATA)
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

/// Worker stdin으로 보낼 바이트. Worker는 길이 헤더가 붙은 프레임만 읽는다.
fn wire_bytes(frame: &[u8]) -> Option<Vec<u8>> {
    let mut wire = Vec::with_capacity(4 + frame.len());
    codemode_protocol::write_frame(&mut wire, frame, limits::MAX_FRAME).ok()?;
    Some(wire)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory of its own under the temp directory (never the state root), removed with its content at the end.
    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// S7: the owned run's drop sequence on a test directory with a real run directory handle. The product policy also
    /// removes the launcher's diagnostic file before the directory; conformance leaves it (and so the directory) to its
    /// harness; a diagnostic that cannot be deleted is reported and the directory stays.
    #[test]
    fn the_owned_run_drop_removes_the_diagnostic_under_the_product_policy_only() {
        use std::fs;
        use std::os::windows::fs::OpenOptionsExt;
        let id = new_run_id().unwrap();
        let scratch =
            Scratch(std::env::temp_dir().join(format!("codemode-reclaim-{}", id.as_str())));
        fs::create_dir_all(&scratch.0).unwrap();
        let run = scratch.0.join(id.as_str());
        let (list, diag) = (
            run.join("deny-list.txt"),
            run.join("launcher-diagnostic.txt"),
        );
        let make = |with_diag: bool| {
            let held = runs::create_synthetic_dir(&scratch.0, &id).unwrap();
            fs::write(&list, b"x\n").unwrap();
            if with_diag {
                fs::write(&diag, b"x\n").unwrap();
            }
            held
        };

        // Product, the launcher failed and left its diagnostic: both files and the directory go.
        assert!(!reclaim_run_dir(&list, Some(&diag), Some(make(true))));
        assert!(!run.exists());
        // Product, the usual run without a diagnostic: nothing to report.
        assert!(!reclaim_run_dir(&list, Some(&diag), Some(make(false))));
        assert!(!run.exists());
        // Conformance: the harness collects the diagnostic, so it stays and the directory fails to go.
        assert!(!reclaim_run_dir(&list, None, Some(make(true))));
        assert!(diag.exists() && run.exists() && !list.exists());
        fs::remove_file(&diag).unwrap();
        fs::remove_dir(&run).unwrap();
        // Product, a diagnostic that cannot be deleted (held open without delete sharing): reported, directory kept.
        let held = make(true);
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x3)
            .open(&diag)
            .unwrap();
        assert!(reclaim_run_dir(&list, Some(&diag), Some(held)));
        assert!(diag.exists() && run.exists() && !list.exists());
        drop(hold);
        // The line is fixed: no path, run ID, SID or OS message.
        assert!(DIAGNOSTIC_LEFT_LINE.ends_with('\n'));
        assert!(!DIAGNOSTIC_LEFT_LINE.contains(['\\', ':', '=']));
        assert!(!DIAGNOSTIC_LEFT_LINE.contains("S-1-"));
    }

    /// plan §2-23 g: Worker 종료 시각은 launcher 종료+250 ms까지(경계 포함)만 창 안이다. 먼저 끝난 Worker도 창 안이다.
    #[test]
    fn the_launcher_exit_window_is_250_ms_inclusive() {
        let launcher = 1_000_000_000u64;
        assert!(within_window(launcher, launcher - 1));
        assert!(within_window(launcher, launcher + 2_500_000));
        assert!(!within_window(launcher, launcher + 2_500_001));
    }

    /// B-04 timeout-ignore: Worker 종료 코드는 정지 순서가 Worker를 끝낸 뒤 읽는다. 정지 전에 읽으면(예전 순서)
    /// 응답 없는 Worker가 아직 살아 있어 None이다. 이미 스스로 끝난 Worker는 자기 코드를 그대로 낸다.
    #[test]
    fn the_worker_exit_is_read_after_the_stop_order_ends_the_worker() {
        struct Steps(Option<u32>);
        impl StopSteps for Steps {
            fn now(&mut self) -> Duration {
                Duration::ZERO
            }
            fn stop_worker(&mut self) -> Option<bool> {
                let alive = self.0.is_none();
                self.0.get_or_insert(crate::HOST_STOP_EXIT);
                Some(alive)
            }
            fn wait_launcher(&mut self, _: Duration) -> Option<u32> {
                Some(0)
            }
            fn kill_outer(&mut self) {}
            fn wait_gone(&mut self, _: Duration) -> [Option<bool>; 3] {
                [Some(true); 3]
            }
            fn worker_exit(&mut self) -> Option<u32> {
                self.0
            }
        }
        let reap = Duration::from_secs(5);
        let ignored = stop(&mut Steps(None), reap);
        assert!(ignored.worker_stopped);
        assert_eq!(ignored.worker_exit, Some(crate::HOST_STOP_EXIT));
        let cooperative = stop(&mut Steps(Some(16)), reap);
        assert!(!cooperative.worker_stopped);
        assert_eq!(cooperative.worker_exit, Some(16));
    }

    /// plan §2-20 h: 감독이 이미 Worker를 정지했으면(stop_worker_now) Cancel 유예의 종료는 자체 종료가 아니다.
    #[test]
    fn a_worker_stopped_by_supervision_is_not_a_self_exit() {
        for first_stop in [Some(Some(true)), Some(Some(false)), Some(None)] {
            assert!(
                !self_exited(first_stop, || panic!("must not wait")),
                "{first_stop:?}"
            );
        }
        assert!(self_exited(None, || true));
        assert!(!self_exited(None, || false));
    }

    /// plan §2-20 h: 실행 deadline이 지난 뒤 pump가 넘긴 Worker 프레임은 회수 때 늘린 deadline 안에서 출력이 닫힐
    /// 때까지 읽힌다. 늘리지 않으면(예전 동작) 그 프레임을 놓치고 시간 초과다.
    #[test]
    fn frames_forwarded_after_the_run_deadline_are_read_once_the_output_is_held() {
        let late = || {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                let mut wire = Vec::new();
                codemode_protocol::write_frame(&mut wire, b"{}", 16).unwrap();
                let _ = tx.send(wire);
            });
            let output = output(rx, Duration::ZERO);
            let until = output.until.clone();
            (codemode_protocol::FrameReader::new(output, 16, 1024), until)
        };
        let (mut old, _) = late();
        assert_eq!(
            old.read_frame(),
            Err(codemode_protocol::WireError::Io(io::ErrorKind::TimedOut))
        );
        let (mut held, until) = late();
        hold_output(&until, Instant::now() + Duration::from_secs(5));
        assert_eq!(held.read_frame(), Ok(Some(b"{}".to_vec())));
        assert_eq!(held.read_frame(), Ok(None));
    }

    #[test]
    fn capabilities_report_only_per_run_observations() {
        for c in [
            Capability::NativePsec,
            Capability::FileDefaultDeny,
            Capability::NetworkDeny,
            Capability::DedicatedIpcOnly,
            Capability::NoHandleInheritance,
        ] {
            assert!(!crate::policy::PER_RUN.contains(&c), "{c:?}");
        }
        // Nothing observed per run credits none of the per-run four; the four observed credit all nine.
        assert!(crate::credited(&[]).iter().all(|c| !c.observed_per_run()));
        assert_eq!(crate::credited(&crate::policy::PER_RUN).len(), 9);
    }

    fn set(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn credit_needs_supervision_and_mxc_and_follows_the_policy() {
        let conformance = Policy::conformance("smoke");
        // Supervision and MXC support credit the policy's required set: nine for P0, the per-run four otherwise.
        assert_eq!(credit(&Policy::P0, true, true), Policy::P0.required());
        assert_eq!(credit(&Policy::P0, true, true).len(), 9);
        assert_eq!(
            credit(&conformance, true, true),
            crate::policy::PER_RUN.to_vec()
        );
        // Without MXC PSEC and deny-path support or with a broken supervision observation nothing is credited.
        for policy in [Policy::P0, conformance] {
            assert!(credit(&policy, true, false).is_empty());
            assert!(credit(&policy, false, true).is_empty());
        }
    }

    #[test]
    fn scan_verdict_rows() {
        let one = SubtreeScan {
            modifiable_entries: vec![("readonly0\\a".to_owned(), "x".to_owned())],
            ..SubtreeScan::default()
        };
        // A complete scan gives its deny list, however many entries it lists; an empty list is still complete.
        assert_eq!(scan_verdict(Ok(one)), Ok(vec!["readonly0\\a".to_owned()]));
        assert_eq!(scan_verdict(Ok(SubtreeScan::default())), Ok(Vec::new()));
        // Every incomplete outcome refuses: over the entry or depth cap, past the deadline, an unlistable top-level
        // root, an underivable capability SID.
        for error in [
            io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "subtree larger than the scan limit",
            ),
            io::Error::new(
                io::ErrorKind::QuotaExceeded,
                "subtree deeper than the scan limit",
            ),
            io::Error::new(io::ErrorKind::TimedOut, "subtree scan over budget"),
            io::Error::from_raw_os_error(5),
            io::Error::new(
                io::ErrorKind::Unsupported,
                "capability SID cannot be derived",
            ),
        ] {
            assert_eq!(scan_verdict(Err(error)), Err(Fault::NotEnforceable));
        }
    }

    #[test]
    fn state_root_clear_rows() {
        let reopened = [r"C:\t\bin".to_owned(), r"C:\Windows\System32".to_owned()];
        let clear = |root: &str| policy::state_root_clear(std::path::Path::new(root), &reopened);
        // The root of an install directory named bin is its parent: clear.
        assert!(clear(r"C:\t"));
        // A sibling directory is clear.
        assert!(clear(r"C:\t\state"));
        assert!(clear(r"C:\t\bin2"));
        // Equal to the install directory, below it, equal to System32 or below it (ASCII case-insensitive): refused.
        assert!(!clear(r"C:\t\bin"));
        assert!(!clear(r"C:\T\BIN"));
        assert!(!clear(r"C:\t\bin\state"));
        assert!(!clear(r"C:\Windows\System32"));
        assert!(!clear(r"c:\windows\system32\drivers"));
        // A root above a reopened path is not inside it.
        assert!(clear(r"C:\Windows"));
    }

    #[test]
    fn state_root_rows() {
        for (install, root) in [
            (r"C:\t\bin", r"C:\t"),
            (r"C:\t\BIN", r"C:\t"),
            (r"C:\t\bin\bin", r"C:\t\bin"),
            (r"C:\t\other", r"C:\t\other"),
        ] {
            let root_of = state_root_of(std::path::Path::new(install), known_folder).unwrap();
            assert_eq!(root_of, std::path::Path::new(root), "{install}");
        }
        // The running test image is a real file: its install directory is its canonical parent without the verbatim prefix.
        let dir = install_dir().unwrap();
        assert!(dir.is_absolute() && !dir.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(
            state_root().unwrap(),
            state_root_of(&dir, known_folder).unwrap()
        );
    }

    #[test]
    fn installed_version_directory_uses_the_profile_state_root() {
        for v in ["0.3.0", "10.20.30", "0.0.0"] {
            assert!(is_version(v), "{v}");
        }
        for v in [
            "0.3", "0.3.0.1", "01.0.0", "0.03.0", "0.3.a", "0..0", "v0.3.0", "", "current",
        ] {
            assert!(!is_version(v), "{v}");
        }
        let t = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-roots/sandbox-known-folders");
        let _ = std::fs::remove_dir_all(&t);
        let la = t.join("la");
        let bin = la.join("local-codemode").join("bin");
        let other = t.join("elsewhere").join("0.3.0");
        std::fs::create_dir_all(bin.join("0.3.0")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let bin = canonical(&bin).unwrap();
        let other = canonical(&other).unwrap();
        let v = bin.join("0.3.0");
        let profile = t.join("home");
        let both = |f: Folder| {
            Some(if f == Folder::LocalAppData {
                la.clone()
            } else {
                profile.clone()
            })
        };
        let s = profile.join(".local-codemode");
        assert_eq!(state_root_of(&v, both).unwrap(), s);
        let upper = PathBuf::from(v.to_str().unwrap().to_ascii_uppercase());
        assert_eq!(state_root_of(&upper, both).unwrap(), s);
        assert_eq!(state_root_of(&other, both).unwrap(), other);
        assert_eq!(
            state_root_of(&bin.join("current"), both).unwrap(),
            bin.join("current")
        );
        assert_eq!(state_root_of(&v, |_| None), Err(KNOWN_FOLDER_UNAVAILABLE));
        let no_profile = |f: Folder| (f == Folder::LocalAppData).then(|| la.clone());
        assert_eq!(state_root_of(&v, no_profile), Err(KNOWN_FOLDER_UNAVAILABLE));
        assert_eq!(state_root_of(&other, no_profile).unwrap(), other);
        assert!(known_folder(Folder::LocalAppData).is_some_and(|p| p.is_absolute()));
        assert!(known_folder(Folder::Profile).is_some_and(|p| p.is_absolute()));
        std::fs::remove_dir_all(&t).unwrap();
    }

    /// S9: no environment input chooses the root. The case runs itself again as a child process whose `LOCALAPPDATA`
    /// (and, when asked, `USERPROFILE`) name decoy directories, so the shared test process never changes its own
    /// environment. The decoy tree has the installed shape; a root that followed the variables would call it installed.
    fn environment_decoy(test: &str, override_profile: bool) {
        const INNER: &str = "CODEMODE_TEST_ENV_INNER";
        const EXPECT_LA: &str = "CODEMODE_TEST_EXPECT_LA";
        const EXPECT_PROFILE: &str = "CODEMODE_TEST_EXPECT_PROFILE";
        const EXPECT_ROOT: &str = "CODEMODE_TEST_EXPECT_ROOT";
        if std::env::var_os(INNER).is_some() {
            let (la, profile) = (
                known_folder(Folder::LocalAppData).unwrap(),
                known_folder(Folder::Profile).unwrap(),
            );
            let decoy_la = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
            // The Known Folders and the running image's root are the outer process's, not the overridden variables.
            assert_eq!(PathBuf::from(std::env::var_os(EXPECT_LA).unwrap()), la);
            assert_eq!(
                PathBuf::from(std::env::var_os(EXPECT_PROFILE).unwrap()),
                profile
            );
            assert_ne!(decoy_la, la);
            assert_eq!(
                state_root().unwrap(),
                PathBuf::from(std::env::var_os(EXPECT_ROOT).unwrap())
            );
            let bin = decoy_la.join("local-codemode").join("bin");
            let v = bin.join("0.3.0");
            assert!(v.is_dir());
            assert_eq!(state_root_of(&v, known_folder).unwrap(), v);
            assert_eq!(
                state_root_of(&bin, known_folder).unwrap(),
                decoy_la.join("local-codemode")
            );
            println!("env-inner-ran");
            return;
        }
        let (la, profile) = (
            known_folder(Folder::LocalAppData).unwrap(),
            known_folder(Folder::Profile).unwrap(),
        );
        let t = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-roots")
            .join(format!("sandbox-{test}"));
        let _ = std::fs::remove_dir_all(&t);
        let decoy_la = t.join("decoy-la");
        let decoy_profile = t.join("decoy-home");
        std::fs::create_dir_all(decoy_la.join("local-codemode").join("bin").join("0.3.0")).unwrap();
        // A decoy profile with the default `AppData\Local` below it, so a lookup that expands `USERPROFILE` succeeds.
        std::fs::create_dir_all(decoy_profile.join("AppData").join("Local")).unwrap();
        let decoy_la = canonical(&decoy_la).unwrap();
        let decoy_profile = canonical(&decoy_profile).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        // The module path of this test, without the crate name, is the libtest filter of the child.
        let name = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
        child
            .args([
                "--exact",
                &name,
                "--include-ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(INNER, "1")
            .env(EXPECT_LA, &la)
            .env(EXPECT_PROFILE, &profile)
            .env(EXPECT_ROOT, state_root().unwrap())
            .env("LOCALAPPDATA", &decoy_la);
        if override_profile {
            child.env("USERPROFILE", &decoy_profile);
        }
        let out = child.output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = std::fs::remove_dir_all(&t);
        assert!(out.status.success(), "{text}");
        // A filter that matched nothing would also exit 0; the sentinel proves the inner assertions ran.
        assert!(
            text.contains("env-inner-ran") && text.contains("1 passed"),
            "{text}"
        );
    }

    #[test]
    fn the_local_app_data_variable_does_not_choose_the_root() {
        environment_decoy(
            "the_local_app_data_variable_does_not_choose_the_root",
            false,
        );
    }

    #[test]
    fn the_user_profile_variable_does_not_choose_the_root() {
        environment_decoy("the_user_profile_variable_does_not_choose_the_root", true);
    }

    /// S9 side by side, the core's half: a core in `bin\0.3.0` resolves its Worker beside itself, and the shared state
    /// root is the same for both versions, whichever one the pointer names.
    #[test]
    fn an_old_core_resolves_its_worker_beside_itself_after_the_pointer_moves() {
        let t = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-roots/sandbox-side-by-side");
        let _ = std::fs::remove_dir_all(&t);
        let la = t.join("la");
        let bin = la.join("local-codemode").join("bin");
        for v in ["0.3.0", "0.3.1"] {
            std::fs::create_dir_all(bin.join(v)).unwrap();
            for exe in ["codemode.exe", policy::WORKER_IMAGE] {
                std::fs::write(bin.join(v).join(exe), "").unwrap();
            }
        }
        std::fs::write(bin.join("current"), "0.3.1").unwrap();
        let profile = t.join("home");
        let both = |f: Folder| {
            Some(if f == Folder::LocalAppData {
                la.clone()
            } else {
                profile.clone()
            })
        };
        let bin = canonical(&bin).unwrap();
        let s = profile.join(".local-codemode");
        for v in ["0.3.0", "0.3.1"] {
            let install = install_dir_of(&bin.join(v).join("codemode.exe")).unwrap();
            assert_eq!(install, bin.join(v));
            assert_eq!(
                install.join(policy::WORKER_IMAGE),
                bin.join(v).join("codemode-worker.exe")
            );
            assert_eq!(state_root_of(&install, both).unwrap(), s);
        }
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn denied_roots_and_reap_drives_compare_as_sets() {
        let probe = vec![
            (r"C:\".to_owned(), "fixed"),
            (r"E:\".to_owned(), "removable"),
        ];
        assert!(same_roots(&set(&[r"E:\", r"C:\"]), &probe));
        // probe 때 있던 E:가 launcher 열거 때 빠졌다.
        assert!(!same_roots(&set(&[r"C:\"]), &probe));
        assert!(!same_roots(&set(&[r"C:\", r"E:\", r"F:\"]), &probe));
        assert!(!drives_changed(
            &probe,
            Ok(probe.iter().rev().cloned().collect())
        ));
        let retyped = vec![(r"C:\".to_owned(), "fixed"), (r"E:\".to_owned(), "remote")];
        assert!(drives_changed(&probe, Ok(retyped)));
        assert!(drives_changed(&probe, Ok(probe[..1].to_vec())));
        assert!(drives_changed(&probe, Err(io::Error::other("unreadable"))));
    }

    #[test]
    fn first_stderr_line_is_parsed_once_and_bytes_pass_through() {
        let read = |bytes: &[u8]| {
            let seen = Arc::new(OnceLock::new());
            let mut r = FirstLine {
                inner: bytes,
                line: Vec::new(),
                seen: seen.clone(),
            };
            let mut out = Vec::new();
            r.read_to_end(&mut out).unwrap();
            assert_eq!(out, bytes);
            seen.get().cloned()
        };
        let line = launcher::denied_line(&set(&[r"C:\", r"D:\"]));
        let with_tail = format!("{line}worker diag\ncodemode-launcher denied-roots Z:\\\n");
        assert_eq!(
            read(with_tail.as_bytes()),
            Some(Some(set(&[r"C:\", r"D:\"])))
        );
        // 줄바꿈 없이 끝났거나 형식이 틀리거나 상한을 넘으면 None.
        assert_eq!(read(line.trim_end().as_bytes()), Some(None));
        assert_eq!(read(b"VerificationFailed: x\n"), Some(None));
        assert_eq!(read(&[b'x'; 4096]), Some(None));
    }

    #[test]
    fn conformance_and_p0_share_psec_request_and_job_limits() {
        let conformance = Policy::conformance("smoke");
        assert_eq!(Limits::outer(&conformance), Limits::outer(&Policy::P0));
        assert_eq!(
            Limits::worker_only(&conformance),
            Limits::worker_only(&Policy::P0)
        );
        assert_eq!(conformance.deadlines(), Policy::P0.deadlines());
        // PSEC 요청의 정책 입력은 readonly_test와 목록 파일 줄뿐이다(launcher 인자는 run ID·목록 해시·그 표시). 같은
        // 목록이면 같은 Release의 두 정책 요청은 file-canary의 readonly 시험 경로 하나만 다를 수 있다(spec §4).
        let listed = [
            r"readonly0\x.dll".to_owned(),
            r"readonly1\drivers".to_owned(),
        ];
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let test = r"D:\r\runs\0123456789abcdef0123456789abcdef\ro";
        let build = |policy: &Policy| {
            policy::request(
                std::path::Path::new(r"D:\app\bin\codemode-worker.exe"),
                std::path::Path::new(r"C:\Windows"),
                vec![r"C:\".to_owned(), r"D:\".to_owned()],
                &run,
                policy.readonly_test().then_some(test),
                &listed,
            )
            .unwrap()
        };
        let p0 = build(&Policy::P0);
        assert!(!Policy::P0.readonly_test());
        // plan §2-23 a·h: 목록 줄은 루트 거부 뒤에 그 순서대로 deny된다.
        assert_eq!(
            p0.filesystem.as_ref().unwrap().denied_paths,
            [
                r"C:\",
                r"D:\",
                r"D:\app\bin\x.dll",
                r"C:\Windows\System32\drivers"
            ]
        );
        for fixture in codemode_protocol::NATIVE_FIXTURES {
            let mut request = build(&Policy::conformance(fixture));
            let fs = request.filesystem.as_mut().unwrap();
            if fixture == "file-canary" {
                assert_eq!(fs.readonly_paths.pop().as_deref(), Some(test));
            }
            assert_eq!(format!("{request:?}"), format!("{p0:?}"), "{fixture}");
        }
    }

    /// plan §2-13: launcher 실패 줄이 Host의 stderr 첫 줄 해석을 통과해도 상세가 남지 않고, 출력용 요약에는 원문이 없다.
    #[test]
    fn sdk_and_os_error_detail_does_not_reach_host_output() {
        let marker = r"C:\Users\synthetic-marker-5b1e\denied\policy-path";
        let detail = format!("policy failure: cannot deny {marker}");
        let line = launcher::report(launcher::Failure::Spawn, &detail, |_| Ok(()));
        let seen = Arc::new(OnceLock::new());
        let mut host = FirstLine {
            inner: line.as_bytes(),
            line: Vec::new(),
            seen: seen.clone(),
        };
        let mut relayed = Vec::new();
        host.read_to_end(&mut relayed).unwrap();
        // Host는 첫 줄이 denied-roots가 아니면 버리고(None) Ready를 거부한다. 읽은 값 어디에도 marker가 없다.
        assert_eq!(seen.get().cloned(), Some(None));
        assert!(!String::from_utf8_lossy(&relayed).contains(marker));
        assert!(!redact_sdk_error(&detail).contains(marker));
        for e in [
            io::Error::other(marker),
            io::Error::other(detail.as_str()),
            io::Error::from_raw_os_error(5),
            io::Error::from(io::ErrorKind::NotFound),
        ] {
            assert!(!redact_io(&e).contains(marker), "{e:?}");
        }
        assert_eq!(redact_io(&io::Error::from_raw_os_error(5)), "os-error:5");
        assert_eq!(redact_io(&io::Error::other("x")), "io-error:Other");
    }

    #[test]
    fn stage_lines_round_trip_and_reject_other_shapes() {
        const RUN: &str = "0123456789abcdef0123456789abcdef";
        let run = RunId::parse(RUN).unwrap();
        let line = stage_line(
            "worker-in-outer-job",
            &run,
            &[("launcher", 10, 7), ("worker", 20, 9)],
        );
        assert_eq!(
            line,
            format!("codemode-stage worker-in-outer-job run={RUN} launcher=10@7 worker=20@9\n")
        );
        assert_eq!(
            parse_stage_line(&line),
            Some(("worker-in-outer-job", run.clone(), vec![(10, 7), (20, 9)]))
        );
        for bad in [
            format!("codemode-stage unknown run={RUN} launcher=1@2"),
            format!("codemode-stage ready run={RUN}"),
            format!("codemode-stage ready run={RUN} launcher=1"),
            format!("codemode-stage ready run={RUN} helper=1@2"),
            format!("codemode-stage ready run={RUN} launcher=x@2"),
            // plan §2-22 a: run ID가 없거나 형식이 틀리면 controller가 표본 잠금 이름을 정할 수 없다.
            "codemode-stage ready launcher=1@2".to_owned(),
            "codemode-stage ready run=xyz launcher=1@2".to_owned(),
            format!("stage ready run={RUN} launcher=1@2"),
            "codemode-launcher denied-roots C:\\".to_owned(),
        ] {
            assert_eq!(parse_stage_line(&bad), None, "{bad}");
        }
        assert!(
            STAGES
                .iter()
                .all(|s| parse_stage_line(&stage_line(s, &run, &[("worker", 1, 2)])).is_some())
        );
    }

    /// plan §2-15: conformance 전용 동시 2 프로필은 concurrent-isolation의 두 fixture에서 Gateway 동시 Worker 수만 2로
    /// 둔다. 나머지 상한·deadline·Job 한도는 P0와 같고 P0와 다른 fixture는 1이다.
    #[test]
    fn only_the_concurrent_profile_allows_two_workers() {
        assert_eq!(Policy::P0.max_workers(), 1);
        for fixture in codemode_protocol::NATIVE_FIXTURES {
            let policy = Policy::conformance(fixture);
            let two = matches!(fixture, "hold" | "cross-open");
            assert_eq!(policy.max_workers(), if two { 2 } else { 1 }, "{fixture}");
            // long-parallel-runs spec S11: `budget-memory` must reach the limit of a shared Worker.
            let memory = match fixture {
                "budget-memory" => crate::SHARED_COMMIT_BYTES,
                _ => Policy::P0.process_memory_bytes(),
            };
            assert_eq!(policy.process_memory_bytes(), memory, "{fixture}");
            assert_eq!(policy.max_processes(), Policy::P0.max_processes());
            assert_eq!(policy.deadlines(), Policy::P0.deadlines());
            let outer = Limits {
                process_memory: memory as usize,
                ..Limits::outer(&Policy::P0)
            };
            assert_eq!(Limits::outer(&policy), outer, "{fixture}");
        }
    }

    #[test]
    fn launcher_exit_delay_and_readonly_test_belong_to_one_fixture_each() {
        assert_eq!(Policy::P0.launcher_exit_delay(), None);
        for fixture in codemode_protocol::NATIVE_FIXTURES {
            let policy = Policy::conformance(fixture);
            let delayed = fixture == "child-deny-launcher-exit";
            assert_eq!(policy.launcher_exit_delay().is_some(), delayed, "{fixture}");
            assert_eq!(
                policy.readonly_test(),
                fixture == "file-canary",
                "{fixture}"
            );
        }
    }

    const STDOUT: LimitKind = LimitKind::WorkerStdoutBytes;

    #[test]
    fn drain_forwards_within_budget_and_flags_overflow() {
        let (tx, rx) = mpsc::channel();
        let flag = OnceLock::new();
        let total = AtomicU64::new(0);
        drain(&b"hello world"[..], 11, STDOUT, Some(tx), &flag, &total);
        assert_eq!(total.load(Ordering::SeqCst), 11);
        let mut out = output(rx, Duration::from_secs(5));
        let mut got = Vec::new();
        out.read_to_end(&mut got).unwrap();
        assert_eq!((got.as_slice(), flag.get()), (&b"hello world"[..], None));
        drain(
            &b"hello world"[..],
            10,
            STDOUT,
            None,
            &flag,
            &AtomicU64::new(0),
        );
        assert!(flag.get().is_some());
    }

    /// m2-run-code spec R4: each pump keeps its byte counter, and the violation names the stream that crossed and the
    /// bytes counted including the crossing chunk (a lower bound of what the Worker wrote). The first crossing wins.
    #[test]
    fn drain_counts_stream() {
        /// Reads in fixed chunks, as a pipe might deliver them.
        struct Chunks(Vec<&'static [u8]>);
        impl Read for Chunks {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let chunk = self.0.remove(0);
                buf[..chunk.len()].copy_from_slice(chunk);
                Ok(chunk.len())
            }
        }
        let flag = OnceLock::new();
        let (out, err) = (AtomicU64::new(0), AtomicU64::new(0));
        drain(Chunks(vec![b"1234", b"5678"]), 6, STDOUT, None, &flag, &out);
        assert_eq!(out.load(Ordering::SeqCst), 8);
        let stdout = Limit {
            kind: LimitKind::WorkerStdoutBytes,
            observed: 8,
        };
        assert_eq!(flag.get(), Some(&stdout));
        let stderr = LimitKind::WorkerStderrBytes;
        drain(Chunks(vec![b"abc", b"def"]), 4, stderr, None, &flag, &err);
        assert_eq!(err.load(Ordering::SeqCst), 6);
        assert_eq!(flag.get(), Some(&stdout), "the first crossing is kept");
        let flag = OnceLock::new();
        drain(
            Chunks(vec![b"abc", b"def"]),
            4,
            stderr,
            None,
            &flag,
            &AtomicU64::new(0),
        );
        assert_eq!(
            flag.get(),
            Some(&Limit {
                kind: stderr,
                observed: 6
            })
        );
    }

    /// A shared Worker's stdout has no total budget: a full queue makes the pump wait, and a reader that left lets the
    /// pump read to the end.
    #[test]
    fn a_full_queue_makes_the_shared_pump_wait() {
        let total = 3 * PUMP_CHUNK;
        let (tx, rx) = mpsc::sync_channel(1);
        let pump = thread::spawn(move || forward(io::Cursor::new(vec![7u8; total]), &tx));
        thread::sleep(Duration::from_millis(100));
        assert!(!pump.is_finished(), "the queue held more than one chunk");
        assert_eq!(rx.iter().map(|chunk| chunk.len()).sum::<usize>(), total);
        pump.join().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);
        let mut from = io::Cursor::new(vec![7u8; total]);
        forward(&mut from, &tx);
        assert_eq!(from.position(), total as u64);
    }

    fn output(rx: mpsc::Receiver<Vec<u8>>, wait: Duration) -> WorkerOutput {
        WorkerOutput {
            rx,
            until: Arc::new(Mutex::new(Instant::now() + wait)),
            chunk: Vec::new(),
            pos: 0,
            wake: Box::new(|| None),
        }
    }

    /// S6: before Start a stop request ends a blocked Hello read at once; an output overflow there ends it as before.
    #[test]
    fn a_stop_wakes_a_read_before_start_when_asked() {
        let (_tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut out = output(rx, Duration::from_secs(30));
        let started = Instant::now();
        let crossed = Arc::new(OnceLock::from(Limit {
            kind: STDOUT,
            observed: 1,
        }));
        let flag = |on| Arc::new(AtomicBool::new(on));
        out.wake = output_wake(crossed, flag(false), flag(true), || true);
        let err = out.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// plan §2-26 a: 중계 중이면 실행 deadline까지 막힌 읽기도 콘솔 제어 신호(TimedOut)나 출력 예산
    /// 위반(QuotaExceeded)이 오면 POLL 안팎에 깨어난다.
    #[test]
    fn blocked_worker_output_wakes_on_signal_or_violation() {
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::QuotaExceeded] {
            let (_tx, rx) = mpsc::channel::<Vec<u8>>();
            let mut out = output(rx, Duration::from_secs(3));
            let started = Instant::now();
            let (violated, signal) = (Arc::new(OnceLock::new()), Arc::new(AtomicBool::new(false)));
            let (raised, crossed) = (signal.clone(), violated.clone());
            let seen = signal.clone();
            let bridged = Arc::new(AtomicBool::new(true));
            let off = Arc::new(AtomicBool::new(false));
            out.wake = output_wake(violated, bridged, off, move || seen.load(Ordering::SeqCst));
            let raise = thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                if kind == io::ErrorKind::TimedOut {
                    raised.store(true, Ordering::SeqCst);
                } else {
                    let _ = crossed.set(Limit {
                        kind: STDOUT,
                        observed: 1,
                    });
                }
            });
            let err = out.read(&mut [0u8; 4]).unwrap_err();
            raise.join().unwrap();
            assert_eq!(err.kind(), kind);
            assert!(
                started.elapsed() < Duration::from_millis(50) + 10 * POLL,
                "{:?}",
                started.elapsed()
            );
        }
    }

    /// 실제 `drain`과 실제 `WorkerOutput`을 잇는다(plan §2-26 a). drain은 예산 초과를 표시한 뒤에야 송신 쪽을 닫으므로
    /// 막힌 읽기는 끊긴 채널(Disconnected)을 보기 전에 위반을 볼 수 있어야 한다. 끊긴 채널에서도 깨움을 먼저 본다.
    /// drain은 읽기가 막힌 뒤에 끝나도록 늦춰 돌린다.
    fn drained(
        budget: u64,
        bridged: bool,
    ) -> (
        WorkerOutput,
        Arc<OnceLock<Limit>>,
        Arc<AtomicBool>,
        thread::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel();
        let (violated, signal) = (Arc::new(OnceLock::new()), Arc::new(AtomicBool::new(false)));
        let mut out = output(rx, Duration::from_secs(3));
        let seen = signal.clone();
        out.wake = output_wake(
            violated.clone(),
            Arc::new(AtomicBool::new(bridged)),
            Arc::new(AtomicBool::new(false)),
            move || seen.load(Ordering::SeqCst),
        );
        let flag = violated.clone();
        let done = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drain(
                &b"hello world"[..],
                budget,
                STDOUT,
                Some(tx),
                &flag,
                &AtomicU64::new(0),
            );
        });
        (out, violated, signal, done)
    }

    #[test]
    fn bridged_read_sees_quota_exceeded_when_drain_overflows_and_closes_the_channel() {
        let (mut out, violated, _signal, done) = drained(5, true);
        let err = out.read(&mut [0u8; 4]).unwrap_err();
        done.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::QuotaExceeded);
        assert!(violated.get().is_some());
    }

    /// 동결된 conformance harness: 중계가 아닌 읽기는 예산을 넘겨 채널이 끊겨도 신호가 있어도 예전처럼 EOF다.
    #[test]
    fn unbridged_read_stays_eof_when_drain_overflows() {
        let (mut out, violated, signal, done) = drained(5, false);
        signal.store(true, Ordering::SeqCst);
        let mut got = Vec::new();
        assert_eq!(out.read_to_end(&mut got).map_err(|e| e.kind()), Ok(0));
        done.join().unwrap();
        assert!(violated.get().is_some());
    }

    /// 위반 없이 배출이 끝나도(채널이 끊겨도) 중계 읽기는 신호가 있으면 EOF 대신 TimedOut이다. 남은 바이트를 먼저 읽는다.
    #[test]
    fn bridged_read_with_a_signal_sees_timed_out_after_a_clean_drain() {
        let (mut out, violated, signal, done) = drained(100, true);
        let mut got = [0u8; 32];
        assert_eq!(out.read(&mut got).unwrap(), 11);
        done.join().unwrap();
        signal.store(true, Ordering::SeqCst);
        let err = out.read(&mut got).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(violated.get().is_none());
    }

    /// long-parallel-runs spec S7: a Worker that ran a script leaves only when its input closes, so a cancelled bridged
    /// run closes it after the Cancel and before the grace wait. A fixture Worker's input stays open.
    #[test]
    fn a_cancelled_bridged_run_closes_the_input_before_the_grace_wait() {
        for bridged in [true, false] {
            let (tx, rx) = mpsc::channel();
            let mut input = Some(tx);
            let exited = pass_cancel(&mut input, bridged, b"cancel".to_vec(), || {
                assert_eq!(rx.try_recv(), Ok(b"cancel".to_vec()));
                let then = match bridged {
                    true => mpsc::TryRecvError::Disconnected,
                    false => mpsc::TryRecvError::Empty,
                };
                assert_eq!(rx.try_recv(), Err(then), "bridged {bridged}");
                true
            });
            assert_eq!(exited, Some(true));
        }
    }

    const UNIDENTIFIED_RUN: &str = "0123456789abcdef0123456789abcdef";

    fn unidentified(why: Why, denied_roots: DeniedRoots, launcher: LauncherState) -> Unidentified {
        Unidentified {
            why,
            denied_roots,
            launcher,
            waited_ms: 10_000,
        }
    }

    /// run-code-fixes spec §3: 한 줄, 닫힌 목록·정수·run ID뿐이다.
    #[test]
    fn the_unidentified_line_is_one_closed_format_line() {
        let run_id = RunId::parse(UNIDENTIFIED_RUN).unwrap();
        let line = worker_unidentified_line(
            &run_id,
            &unidentified(Why::Timeout, DeniedRoots::Seen, LauncherState::Running),
        );
        assert_eq!(
            line,
            format!(
                "codemode-diagnostic worker-unidentified run={UNIDENTIFIED_RUN} why=timeout denied_roots=seen launcher=running waited_ms=10000\n"
            )
        );
        let exited = worker_unidentified_line(
            &run_id,
            &unidentified(
                Why::LauncherExit,
                DeniedRoots::Absent,
                LauncherState::Exited(1),
            ),
        );
        assert!(exited.contains(" why=launcher_exit denied_roots=absent launcher=exited:1 "));
        for (why, name) in [
            (Why::Timeout, "timeout"),
            (Why::LauncherExit, "launcher_exit"),
            (Why::Pids, "pids"),
            (Why::Handle, "handle"),
        ] {
            for (roots, seen) in [
                (DeniedRoots::Seen, "seen"),
                (DeniedRoots::Invalid, "invalid"),
                (DeniedRoots::Absent, "absent"),
            ] {
                for launcher in [LauncherState::Running, LauncherState::Exited(u32::MAX)] {
                    let line =
                        worker_unidentified_line(&run_id, &unidentified(why, roots, launcher));
                    let fields: Vec<&str> = line.strip_suffix('\n').unwrap().split(' ').collect();
                    assert_eq!(fields.len(), 7, "{line}");
                    assert_eq!(
                        &fields[..3],
                        [
                            "codemode-diagnostic",
                            "worker-unidentified",
                            &format!("run={UNIDENTIFIED_RUN}")
                        ]
                    );
                    assert_eq!(fields[3], format!("why={name}"));
                    assert_eq!(fields[4], format!("denied_roots={seen}"));
                    let code = fields[5].strip_prefix("launcher=").unwrap();
                    assert!(
                        code == "running"
                            || code
                                .strip_prefix("exited:")
                                .is_some_and(|n| n.parse::<u32>().is_ok()),
                        "{line}"
                    );
                    assert_eq!(fields[6], "waited_ms=10000");
                    assert!(line.matches('\n').count() == 1, "{line}");
                    // 경로 구분자·드라이브 문자·SID 접두는 없다.
                    assert!(
                        !line.contains(['\\', '/'])
                            && !line.contains("S-1-")
                            && !line.contains(":\\"),
                        "{line}"
                    );
                }
            }
        }
    }

    /// 쓰기는 한 번의 write_all이고, 쓰기가 실패해도(닫힌 stderr 등) panic 없이 끝난다.
    #[test]
    fn emitting_the_unidentified_line_writes_it_once_and_ignores_write_errors() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        struct Zero;
        impl Write for Zero {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Ok(0)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let run_id = RunId::parse(UNIDENTIFIED_RUN).unwrap();
        let state = unidentified(Why::Handle, DeniedRoots::Invalid, LauncherState::Exited(3));
        let mut out = Vec::new();
        emit_unidentified(&mut out, &run_id, &state);
        assert_eq!(out, worker_unidentified_line(&run_id, &state).into_bytes());
        emit_unidentified(&mut Broken, &run_id, &state);
        emit_unidentified(&mut Zero, &run_id, &state);
    }

    /// launcher가 보낸 거부 루트 줄의 상태: 아직 없으면 absent, 해석 못 한 채 끝났으면 invalid, 해석됐으면 seen이다.
    #[test]
    fn denied_roots_state_follows_the_first_line_result() {
        assert_eq!(DeniedRoots::of(None), DeniedRoots::Absent);
        assert_eq!(DeniedRoots::of(Some(&None)), DeniedRoots::Invalid);
        assert_eq!(
            DeniedRoots::of(Some(&Some(vec!["C:\\".to_owned()]))),
            DeniedRoots::Seen
        );
    }

    /// 동결된 conformance harness: 중계가 아닌 읽기는 신호·위반이 서 있어도 POLL보다 긴 틈을 넘어 EOF까지 읽는다.
    #[test]
    fn unbridged_worker_output_reads_to_eof_despite_signal_or_violation() {
        let (tx, rx) = mpsc::channel();
        let mut out = output(rx, Duration::from_secs(3));
        let crossed = Arc::new(OnceLock::from(Limit {
            kind: STDOUT,
            observed: 1,
        }));
        let off = || Arc::new(AtomicBool::new(false));
        out.wake = output_wake(crossed, off(), off(), || true);
        let feed = thread::spawn(move || {
            thread::sleep(5 * POLL);
            tx.send(b"late".to_vec()).unwrap();
        });
        let mut got = Vec::new();
        let read = out.read_to_end(&mut got);
        feed.join().unwrap();
        assert_eq!(
            (read.map_err(|e| e.kind()), got.as_slice()),
            (Ok(4), &b"late"[..])
        );
    }

    #[test]
    fn start_frame_reaches_the_worker_reader_intact() {
        // B-04 smoke 회귀: Host가 길이 헤더 없이 본문만 보내면 Worker가 FrameTooLarge로 거부했다.
        let body = br#"{"version":1,"kind":"start"}"#;
        let wire = wire_bytes(body).unwrap();
        let mut reader =
            codemode_protocol::FrameReader::new(wire.as_slice(), limits::MAX_FRAME, u64::MAX);
        assert_eq!(reader.read_frame(), Ok(Some(body.to_vec())));
        assert_eq!(reader.read_frame(), Ok(None));
    }

    #[test]
    fn silent_worker_output_times_out() {
        let (_tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut out = output(rx, Duration::from_millis(30));
        let err = out.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    /// plan §2-19 d: 생존·이미지·토큰·완화는 서로 독립으로 모두 평가하고 연결은 넷이 성립할 때만 한다.
    #[test]
    fn ready_checks_evaluate_all_four_and_attach_only_when_all_hold() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let yes = || {
            calls.set(calls.get() + 1);
            true
        };
        let no = || {
            calls.set(calls.get() + 1);
            false
        };
        let attached = Cell::new(false);
        // 토큰이 실패해도 이미지·완화 결과가 채워지고 연결·감독은 평가하지 않는다.
        let checks = ready_checks(
            [&yes, &yes, &no, &yes],
            || {
                attached.set(true);
                true
            },
            || unreachable!(),
        );
        assert_eq!(calls.get(), 4);
        assert!(!attached.get());
        assert_eq!(
            checks,
            ReadyChecks {
                alive: Some(true),
                image: Some(true),
                token: Some(false),
                mitigation: Some(true),
                attached: None,
                supervised: None,
            }
        );
        // 생존이 거짓이어도 나머지를 평가한다.
        calls.set(0);
        let checks = ready_checks([&no, &no, &yes, &no], || unreachable!(), || unreachable!());
        assert_eq!(calls.get(), 4);
        assert_eq!(
            (checks.image, checks.token, checks.mitigation),
            (Some(false), Some(true), Some(false))
        );
        // 연결이 실패하면 감독은 평가하지 않고, 연결되면 감독까지 본다.
        let checks = ready_checks([&yes, &yes, &yes, &yes], || false, || unreachable!());
        assert_eq!((checks.attached, checks.supervised), (Some(false), None));
        let checks = ready_checks([&yes, &yes, &yes, &yes], || true, || true);
        assert_eq!(
            (checks.attached, checks.supervised),
            (Some(true), Some(true))
        );
    }

    fn keys(mappings: &[&str], storage: &[&str]) -> AppContainerKeys {
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect();
        AppContainerKeys {
            mappings: set(mappings),
            storage: set(storage),
        }
    }

    /// 회수 뒤 키 상태를 after로 흉내 낸 (4) 판정. after가 None이면 회수 뒤 키를 열지 못한다(접근 거부).
    fn keys_with(
        sid: Option<&str>,
        moniker: Option<Option<&str>>,
        before: Option<&AppContainerKeys>,
        after: Option<&AppContainerKeys>,
    ) -> Option<bool> {
        let denied = || io::Error::from_raw_os_error(5);
        let exists = |parent: &str, name: &str| {
            let k = after.ok_or_else(denied)?;
            Ok(match parent {
                "Mappings" => k.mappings.contains(name),
                _ => k.storage.contains(name),
            })
        };
        keys_released(
            sid,
            moniker,
            before,
            exists,
            || after.map(|k| k.storage.clone()).ok_or_else(denied),
            || Ok(Vec::new()),
        )
    }

    /// A run without a `Mappings` entry at Ready: a new `Storage` name is ignored only when a `Mappings` key of another
    /// SID carries it.
    #[test]
    fn a_new_storage_key_is_ignored_only_when_another_app_maps_it() {
        const SID: &str = "S-1-15-2-1-2-3";
        let before = keys(&[], &["old"]);
        type Mappings = io::Result<Vec<(String, Option<String>)>>;
        let mapped = |sid: &str, moniker: &str| (sid.to_owned(), Some(moniker.to_owned()));
        let judged = |new: &[&str], own_left: bool, mappings: Mappings| {
            let now = keys(&[], new).storage;
            keys_released(
                Some(SID),
                Some(None),
                Some(&before),
                |_, _| Ok(own_left),
                || Ok(now),
                || mappings,
            )
        };
        let other = || Ok(vec![mapped("s-1-15-2-9", "app")]);
        assert_eq!(judged(&["old", "app"], false, other()), Some(true));
        assert_eq!(judged(&["app"], true, other()), Some(false));
        assert_eq!(judged(&["app", "unmapped"], false, other()), None);
        assert_eq!(judged(&["unmapped"], false, other()), None);
        let own = Ok(vec![mapped("s-1-15-2-1-2-3", "app")]);
        assert_eq!(judged(&["app"], false, own), None);
        let no_moniker = Ok(vec![("s-1-15-2-9".to_owned(), None)]);
        assert_eq!(judged(&["app"], false, no_moniker), None);
        let unreadable = Err(io::Error::from_raw_os_error(5));
        assert_eq!(judged(&["app"], false, unreadable), None);
        // Without a new name the mappings are not read.
        let unread = keys_released(
            Some(SID),
            Some(None),
            Some(&before),
            |_, _| Ok(false),
            || Ok(before.storage.clone()),
            || panic!("no new name"),
        );
        assert_eq!(unread, Some(true));
    }

    /// 리뷰 4: 회수 뒤 키는 직접 열어 보고, 없음(ERROR_FILE_NOT_FOUND) 말고 여는 오류는 Unknown이다. 남은 키가
    /// 보이면 다른 쪽 오류와 무관하게 Failed다.
    #[test]
    fn app_container_key_open_errors_other_than_not_found_are_unknown() {
        assert!(key_presence(ERROR_SUCCESS).unwrap());
        assert!(!key_presence(ERROR_FILE_NOT_FOUND).unwrap());
        for code in [5, 3, ERROR_INVALID_DATA] {
            assert!(key_presence(code).is_err(), "{code}");
        }
        assert!(key_exists("Storage", r"a\b").is_err());
        assert!(key_exists("Storage", "").is_err());
        let before = keys(&[], &[]);
        let sid = Some("S-1-15-2-1-2-3");
        let open = |mapping: u32, storage: u32| {
            keys_released(
                sid,
                Some(Some("mon")),
                Some(&before),
                |parent, _| {
                    key_presence(if parent == "Mappings" {
                        mapping
                    } else {
                        storage
                    })
                },
                || panic!("no enumeration when the moniker is known"),
                || panic!("no enumeration when the moniker is known"),
            )
        };
        assert_eq!(open(ERROR_FILE_NOT_FOUND, ERROR_FILE_NOT_FOUND), Some(true));
        assert_eq!(open(5, ERROR_FILE_NOT_FOUND), None);
        assert_eq!(open(ERROR_FILE_NOT_FOUND, 5), None);
        assert_eq!(open(ERROR_SUCCESS, 5), Some(false));
        assert_eq!(open(5, ERROR_SUCCESS), Some(false));
        // Moniker가 없으면 Storage만 열거(이름 집합 차이)로 보고, Mappings는 여전히 직접 연다.
        let fallback = |mapping: u32, now: io::Result<BTreeSet<String>>| {
            keys_released(
                sid,
                Some(None),
                Some(&before),
                |_, _| key_presence(mapping),
                || now,
                || panic!("no new name"),
            )
        };
        assert_eq!(
            fallback(ERROR_FILE_NOT_FOUND, Ok(BTreeSet::new())),
            Some(true)
        );
        assert_eq!(fallback(5, Ok(BTreeSet::new())), None);
        assert_eq!(
            fallback(ERROR_FILE_NOT_FOUND, Err(io::Error::from_raw_os_error(5))),
            None
        );
    }

    /// plan §2-19 c: spec §6 네 조건과 판정 순위. 거짓이 하나라도 있으면 Failed, 그 밖에 모름이 있으면 Unknown.
    #[test]
    fn resources_released_ranks_failed_before_unknown() {
        const SID: &str = "S-1-15-2-1-2-3";
        let sid = Some(SID);
        let clean = Stopped {
            worker_identified: true,
            worker_stopped: true,
            self_exit: Some(0),
            external_stop: false,
            outer_empty: Some(true),
            launcher_gone: Some(true),
            worker_gone: Some(true),
            worker_exit: Some(0),
            late: false,
        };
        let before = keys(&["s-1-15-2-9"], &["other"]);
        let after = keys(&["s-1-15-2-9"], &["other"]);
        let ok_keys = keys_with(sid, Some(Some("mon")), Some(&before), Some(&after));
        let ok_aces = aces_released(Some([Ok(false), Ok(false), Ok(false)]));
        assert_eq!((ok_keys, ok_aces), (Some(true), Some(true)));
        let reap = |stopped: &Stopped, aces, keys| {
            let r = released(stopped, aces, keys);
            (r[1], rank(&[r[0], r[2], r[3]]))
        };
        let cleanup = |stopped: &Stopped, aces, keys| match reap(stopped, aces, keys) {
            (Some(true), Some(true)) => "verified",
            (Some(false), _) | (_, Some(false)) => "failed",
            _ => "unknown",
        };
        assert_eq!(cleanup(&clean, ok_aces, ok_keys), "verified");
        // Unknown: 외부 종료(절반 초과), Host의 launcher 직접 종료, Worker 미식별, SID 없음, 키 선존재, 읽기 실패.
        let external = Stopped {
            self_exit: None,
            external_stop: true,
            ..clean
        };
        let host_kill = Stopped {
            self_exit: Some(crate::HOST_STOP_EXIT),
            external_stop: true,
            ..clean
        };
        let unidentified = Stopped {
            worker_identified: false,
            self_exit: None,
            external_stop: true,
            worker_gone: None,
            ..clean
        };
        for s in [&external, &host_kill, &unidentified] {
            assert_eq!(cleanup(s, ok_aces, ok_keys), "unknown", "{s:?}");
        }
        assert_eq!(
            keys_with(None, Some(Some("mon")), Some(&before), Some(&after)),
            None
        );
        assert_eq!(aces_released(None), None);
        let preexisting = keys(&["s-1-15-2-1-2-3"], &[]);
        assert_eq!(
            keys_with(
                sid,
                Some(Some("mon")),
                Some(&preexisting),
                Some(&preexisting)
            ),
            None
        );
        let mon_before = keys(&[], &["mon"]);
        assert_eq!(
            keys_with(sid, Some(Some("mon")), Some(&mon_before), Some(&mon_before)),
            None
        );
        assert_eq!(keys_with(sid, None, Some(&before), Some(&after)), None);
        assert_eq!(keys_with(sid, Some(Some("mon")), None, Some(&after)), None);
        assert_eq!(keys_with(sid, Some(Some("mon")), Some(&before), None), None);
        let unreadable = aces_released(Some([
            Ok(false),
            Err(io::Error::from_raw_os_error(5)),
            Ok(false),
        ]));
        assert_eq!(unreadable, None);
        assert_eq!(cleanup(&clean, None, ok_keys), "unknown");
        assert_eq!(cleanup(&clean, ok_aces, None), "unknown");
        // Failed: launcher 자체 비0 종료, 남은 Storage\<moniker>, 남은 Mappings\<SID>, 남은 ACE, Job 미비움, deadline 초과.
        let self_fail = Stopped {
            self_exit: Some(3),
            ..clean
        };
        assert_eq!(cleanup(&self_fail, ok_aces, ok_keys), "failed");
        let storage_left = keys(&["s-1-15-2-9"], &["other", "mon"]);
        let left = keys_with(sid, Some(Some("mon")), Some(&before), Some(&storage_left));
        assert_eq!(left, Some(false));
        let mapping_left = keys(&["s-1-15-2-9", "s-1-15-2-1-2-3"], &["other"]);
        assert_eq!(
            keys_with(sid, Some(Some("mon")), Some(&before), Some(&mapping_left)),
            Some(false)
        );
        // Mappings 항목이 없었으면 Storage 이름 집합 차이로 본다. 새 Storage 키는 SID에 묶을 수 없으므로 실패가 아니라
        // 미확인이다(spec §6 (4), plan §2-19 c 주). 남은 Mappings\<SID>는 여전히 실패다.
        assert_eq!(
            keys_with(sid, Some(None), Some(&before), Some(&after)),
            Some(true)
        );
        assert_eq!(
            keys_with(sid, Some(None), Some(&before), Some(&storage_left)),
            None
        );
        let both_left = keys(&["s-1-15-2-9", "s-1-15-2-1-2-3"], &["other", "mon"]);
        assert_eq!(
            keys_with(sid, Some(None), Some(&before), Some(&both_left)),
            Some(false)
        );
        let ace_left = aces_released(Some([
            Ok(false),
            Err(io::Error::from_raw_os_error(5)),
            Ok(true),
        ]));
        assert_eq!(ace_left, Some(false));
        let not_empty = Stopped {
            outer_empty: Some(false),
            ..clean
        };
        let late = Stopped {
            late: true,
            ..clean
        };
        for (s, aces, keys) in [
            (&clean, ok_aces, left),
            (&clean, ace_left, ok_keys),
            (&not_empty, ok_aces, ok_keys),
            (&late, ok_aces, ok_keys),
            // 실패는 미확인보다 앞선다.
            (&external, ok_aces, left),
            (&host_kill, ace_left, None),
        ] {
            assert_eq!(cleanup(s, aces, keys), "failed", "{s:?} {aces:?} {keys:?}");
        }
    }

    #[test]
    fn worker_is_the_only_other_pid_in_the_outer_job() {
        assert_eq!(worker_in(&[10, 20], 10), Some(20));
        assert_eq!(worker_in(&[20, 10], 10), Some(20));
        for pids in [&[10][..], &[10, 10], &[20, 30], &[10, 20, 30], &[]] {
            assert_eq!(worker_in(pids, 10), None, "{pids:?}");
        }
    }

    /// S9: a Worker whose container SID or name was named before the spawn, or whose evidence could not be read, is not
    /// fresh (and so gets no Start).
    #[test]
    fn a_container_seen_before_or_unread_evidence_is_not_fresh() {
        let seen = SeenContainers {
            sids: ["s-1-15-2-1-2-3-4-5-6-7".to_owned()].into(),
            names: ["used.name".to_owned()].into(),
        };
        let (new_sid, new_name) = ("S-1-15-2-9-9-9-9-9-9-9", "new.name");
        let fresh = |sid, name| fresh_container(Some(&seen), sid, name);
        assert!(fresh(Some(new_sid), Some(Some(new_name))));
        for (case, sid, name) in [
            (
                "sid seen",
                Some("S-1-15-2-1-2-3-4-5-6-7"),
                Some(Some(new_name)),
            ),
            ("name seen", Some(new_sid), Some(Some("Used.Name"))),
            ("sid unread", None, Some(Some(new_name))),
            ("name unread", Some(new_sid), None),
            ("no name", Some(new_sid), Some(None)),
        ] {
            assert!(!fresh(sid, name), "{case}");
        }
        assert!(
            !fresh_container(None, Some(new_sid), Some(Some(new_name))),
            "unreadable list"
        );
    }

    /// S9: the verdict observe returns refuses a container that is not fresh, and only that cause writes the line.
    #[test]
    fn a_container_that_is_not_fresh_fails_supervision_and_is_named() {
        let seen = SeenContainers {
            sids: ["s-1-15-2-1-2-3-4-5-6-7".to_owned()].into(),
            names: BTreeSet::new(),
        };
        let run_id = RunId::parse(UNIDENTIFIED_RUN).unwrap();
        let verdict = |supervised: bool, policy: &Policy, sid: &str| {
            let checks = ready_checks(
                [&|| true, &|| true, &|| true, &|| true],
                || true,
                || supervised,
            );
            let mut out = Vec::new();
            let name = Some(Some("new.name"));
            let fresh = ready_supervised(
                &checks,
                policy,
                Some(&seen),
                Some(sid),
                name,
                &run_id,
                &mut out,
            );
            (fresh, String::from_utf8(out).unwrap())
        };
        let (old, new) = ("S-1-15-2-1-2-3-4-5-6-7", "S-1-15-2-9-9-9-9-9-9-9");
        let line = format!("codemode-diagnostic container-not-fresh run={UNIDENTIFIED_RUN}\n");
        assert_eq!(verdict(true, &Policy::SHARED, new), (true, String::new()));
        assert_eq!(verdict(true, &Policy::SHARED, old), (false, line.clone()));
        assert_eq!(verdict(true, &Policy::P0, old), (false, line));
        let fixture = Policy::conformance("smoke");
        assert_eq!(verdict(true, &fixture, old), (true, String::new()));
        // A failed supervision check is its own cause.
        assert_eq!(verdict(false, &Policy::SHARED, old), (false, String::new()));
    }

    /// S9: a stop ends the identification wait; it is no identification failure, so it carries no reason.
    #[test]
    fn a_stop_ends_the_wait_for_the_worker() {
        let outer = Job::create(Limits::outer(&Policy::P0)).unwrap();
        let launcher = process::open(std::process::id()).unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        assert_eq!(
            find_worker(&outer, &launcher, std::process::id(), until, || true),
            Err((Fault::SetupFailed, None))
        );
    }
}

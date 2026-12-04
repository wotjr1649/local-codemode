//! Windows Native adapter(B-03, spec §5). Host가 실행마다 외부 Job과 Worker 전용 Job을 만들고, 그 안의
//! launcher가 SDK로 Worker를 만든다. Ready는 Host 자신의 OS 관측으로만 확정하며 모든 실패는 거부다.
#![allow(unsafe_code)]

mod job;
pub mod launcher;
mod policy;
mod process;

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use codemode_protocol::{RunId, limits};

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::SystemInformation::{
    GlobalMemoryStatusEx, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};

use crate::{
    Arch, Backend, Capability, Fault, HostInfo, Observation, Policy, Reap, RunOutcome,
    WindowsRelease,
};
use job::{Job, Limits};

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

/// 이 Backend가 실행마다 Host 관측으로 확인할 수 있는 기능. 나머지 필수 기능(FileDefaultDeny·DedicatedIpcOnly·
/// NoHandleInheritance)은 probe에서 MissingCapability로 거부되어 Job·launcher를 만들기 전에 멈춘다.
/// shortcut: 세 기능의 실행별 관측 근거는 B-04 실측으로 정한다.
const OBSERVABLE: [Capability; 6] = [
    Capability::NativePsec,
    Capability::NetworkDeny,
    Capability::ChildProcessDeny,
    Capability::ProcessMemoryLimit,
    Capability::KillOnHostExit,
    Capability::SafeImageLoading,
];

/// 감독 대기 간격. 출력 예산 위반 표시를 이 간격으로 확인한다.
const POLL: Duration = Duration::from_millis(20);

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
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            jobs: None,
        }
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
    stdin: Option<File>,
    stdout: Option<WorkerOutput>,
    /// WorkerOutput 읽기 deadline. spawn이 준비 deadline으로, deliver가 실행 deadline으로 정한다.
    read_until: Arc<Mutex<Instant>>,
    /// stdout·stderr 배출 스레드가 예산 초과를 표시한다.
    violated: Arc<AtomicBool>,
    policy: Policy,
}

/// 실행 뒤 회수 전에 Host가 직접 읽은 Job 지표. None은 관측 실패다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobMetrics {
    /// 외부 Job 누적 프로세스 수(launcher 포함).
    pub outer_total_processes: Option<u32>,
    pub worker_total_processes: Option<u32>,
    /// 외부 Job 안 프로세스 하나의 최대 commit(바이트).
    pub peak_process_commit: Option<u64>,
}

impl WindowsWorker {
    pub fn job_metrics(&self) -> JobMetrics {
        JobMetrics {
            outer_total_processes: self.outer.accounting().ok().map(|(total, _)| total),
            worker_total_processes: self.worker_job.accounting().ok().map(|(total, _)| total),
            peak_process_commit: self.outer.peak_process_memory().ok().map(|p| p as u64),
        }
    }
}

/// Backend 스레드가 계속 비운 Worker stdout. 결과가 pipe를 막지 않으므로 run이 deliver에서 기다려도
/// 교착이 없다. 배출이 끝나면 EOF이고, 현재 단계 deadline까지 아무것도 오지 않으면 TimedOut이다.
pub struct WorkerOutput {
    rx: mpsc::Receiver<Vec<u8>>,
    until: Arc<Mutex<Instant>>,
    chunk: Vec<u8>,
    pos: usize,
}

impl Read for WorkerOutput {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.chunk.len() && !out.is_empty() {
            // 기다리는 사이 deliver가 deadline을 실행 단계로 옮겼을 수 있으므로 매번 다시 읽는다.
            let left = self.deadline().saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(chunk) => (self.chunk, self.pos) = (chunk, 0),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < self.deadline() => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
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

    /// 지원 Host이고 MXC가 PSEC와 deny 경로 지원을 보고할 때 실행별로 관측 가능한 기능만 보고한다.
    fn capabilities(&mut self) -> Vec<Capability> {
        let mxc = mxc_facts();
        if host_facts().info.is_supported() && mxc.psec_api_present && mxc.deny_paths {
            OBSERVABLE.to_vec()
        } else {
            Vec::new()
        }
    }

    fn prepare(&mut self, policy: &Policy) -> Result<(), Fault> {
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
        let deadlines = policy.deadlines();
        // 실패하면 외부 Job을 끝내고 비었는지 기다린다. 핸들 drop의 kill-on-close가 마지막 방어다.
        let fail = |fault| {
            let _ = outer.terminate_and_wait(deadlines.reap);
            fault
        };
        let launcher = launcher::start(&outer, run_id).map_err(|_| fail(Fault::SetupFailed))?;
        // 결과·진단은 spec §6에 따라 각각 1 MiB 예산이다. 넘치면 위반이다.
        let violated = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let budget = limits::MAX_WORKER_OUTPUT;
        let (out, flag) = (launcher.stdout, violated.clone());
        thread::spawn(move || drain(out, budget, Some(tx), &flag));
        // shortcut: 진단 내용은 버리고 양만 센다. 가린 진단 보존은 3차 조각에서 붙인다.
        let (err, flag) = (launcher.stderr, violated.clone());
        thread::spawn(move || drain(err, budget, None, &flag));
        let until = Instant::now() + deadlines.prepare;
        let read_until = Arc::new(Mutex::new(until));
        let found = find_worker(&outer, &launcher.process, launcher.pid, until).and_then(|pid| {
            // PID 재사용을 막으려고 연 핸들이 외부 Job 안인지 다시 본다.
            let worker = process::open(pid).map_err(|_| Fault::SetupFailed)?;
            match outer.contains(raw(&worker)) {
                Ok(true) => Ok((worker, pid)),
                _ => Err(Fault::SetupFailed),
            }
        });
        let (worker, worker_pid) = found.map_err(fail)?;
        Ok(WindowsWorker {
            outer,
            worker_job,
            launcher: launcher.process,
            launcher_pid: launcher.pid,
            worker,
            worker_pid,
            stdin: Some(launcher.stdin),
            stdout: Some(WorkerOutput {
                rx,
                until: read_until.clone(),
                chunk: Vec::new(),
                pos: 0,
            }),
            read_until,
            violated,
            policy: *policy,
        })
    }

    /// spec §5 Ready 관측. 호출자는 먼저 worker_output으로 Worker Hello를 받아야 한다(3차 조각에서 연결).
    /// Worker 전용 Job 연결은 Worker가 이미지 로딩 완화를 적용한 것을 관측한 뒤에만 한다. 완화는 Worker의 main이
    /// 돌았다는 뜻이고, SDK는 자체 Job 연결 뒤에 재개하므로 중첩 순서가 SDK Job 아래가 된다.
    /// 이 실행에서 실제로 확인한 것만 enforced에 넣는다.
    fn observe(&mut self, p: &WindowsWorker) -> Observation {
        let alive = process::running(&p.worker);
        let outer_limits = Limits::outer(&p.policy);
        // shortcut: 이미지 식별은 경로뿐이다. spec §4의 배포 이미지 해시 확인은 B-04 Release provenance와 함께 붙인다.
        let image_ok = policy::worker_image().is_ok_and(|expected| {
            process::image_path(raw(&p.worker)).is_ok_and(|a| process::same_path(&a, &expected))
        });
        // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
        let host = process::token_facts(unsafe { GetCurrentProcess() });
        let token_ok = host.is_ok_and(|host| {
            process::token_facts(raw(&p.worker)).is_ok_and(|t| t.acceptable(&host.user))
        });
        // shortcut: AppContainer Worker를 Host가 중첩 Job에 넣을 수 있는지는 B-04에서 실측한다.
        let mitigated = alive
            && image_ok
            && token_ok
            && process::image_load_policy(raw(&p.worker)).is_ok_and(process::image_load_ok);
        let attached = mitigated && p.worker_job.assign(raw(&p.worker)).is_ok();
        let supervised = attached
            && process::running(&p.launcher)
            && !p.violated.load(Ordering::SeqCst)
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
                .is_ok_and(|l| l == Limits::worker_only(&p.policy));
        let mut enforced = Vec::new();
        if supervised {
            // 토큰은 AppContainer 속성만 증명한다(D-1). 네트워크는 capability SID 0개로만 본다.
            enforced.extend([
                Capability::ChildProcessDeny,
                Capability::ProcessMemoryLimit,
                Capability::KillOnHostExit,
                Capability::NativePsec,
                Capability::NetworkDeny,
                Capability::SafeImageLoading,
            ]);
        }
        Observation {
            alive,
            supervised,
            enforced,
        }
    }

    fn take_output(&mut self, process: &mut WindowsWorker) -> Option<WorkerOutput> {
        process.stdout.take()
    }

    fn deliver(&mut self, p: &mut WindowsWorker, frame: &[u8], deadline: Duration) -> RunOutcome {
        let Some(mut stdin) = p.stdin.take() else {
            return RunOutcome::WorkerTerminated;
        };
        let frame = frame.to_vec();
        // pipe가 가득 차도 감독이 deadline을 넘기지 않도록 쓰기는 따로 한다. Job 종료 시 쓰기도 끝난다.
        // shortcut: Start 뒤 stdin을 닫는다. Cancel·ToolResult 전송은 3차 조각 이후에 붙인다.
        thread::spawn(move || stdin.write_all(&frame));
        let until = Instant::now() + deadline;
        *p.read_until.lock().unwrap_or_else(|e| e.into_inner()) = until;
        let outcome = loop {
            if p.violated.load(Ordering::SeqCst) {
                break RunOutcome::WorkerTerminated;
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
        // 위반이므로 외부 Job을 바로 끝낸다.
        let _ = p.outer.terminate_and_wait(p.policy.deadlines().reap);
        outcome
    }

    fn terminate(&mut self, p: WindowsWorker) -> Reap {
        // 스스로 끝난 launcher의 종료 코드는 Job 종료 전에 읽어 둔다.
        let launcher_exit = process::exit_code(&p.launcher);
        let empty = p.outer.terminate_and_wait(p.policy.deadlines().reap).ok();
        let process_gone = empty.map(|empty| {
            empty
                && process::exit_code(&p.launcher).is_some()
                && process::exit_code(&p.worker).is_some()
        });
        // launcher가 비정상 종료했으면 그 안의 PSEC 환경·SDK Job 정리가 돌지 않았다.
        // shortcut: 정상 경로의 PSEC 환경·SDK Job 회수는 Host가 관측할 수단이 아직 없어 Unknown이다. B-04에서 정한다.
        let resources_released = match launcher_exit {
            Some(code) if code != 0 => Some(false),
            _ => None,
        };
        Reap {
            process_gone,
            resources_released,
        }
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

/// 고정 버퍼로 pipe를 끝까지 비우며 양을 센다. 예산을 넘기면 위반을 표시하고 멈춘다. 받는 쪽이 없어져도
/// Worker가 막히지 않도록 계속 비운다.
fn drain(
    mut from: impl Read,
    budget: u64,
    sink: Option<mpsc::Sender<Vec<u8>>>,
    violated: &AtomicBool,
) {
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    while let Ok(n @ 1..) = from.read(&mut buf) {
        total += n as u64;
        if total > budget {
            violated.store(true, Ordering::SeqCst);
            return;
        }
        if let Some(tx) = &sink {
            let _ = tx.send(buf[..n].to_vec());
        }
    }
}

/// launcher 말고 외부 Job에 들어온 유일한 프로세스를 Worker로 본다. PID가 보이는 시점은 SDK가 Worker를 정지
/// 상태로 만든 직후일 수 있으므로 여기서는 핸들만 열고 Worker 전용 Job 연결은 Ready 관측에서 한다.
fn find_worker(
    outer: &Job,
    launcher: &OwnedHandle,
    launcher_pid: u32,
    until: Instant,
) -> Result<u32, Fault> {
    loop {
        if let Some(code) = process::exit_code(launcher) {
            return Err(if code == u32::from(launcher::EXIT_NOT_ENFORCEABLE) {
                Fault::NotEnforceable
            } else {
                Fault::SetupFailed
            });
        }
        let pids = outer.pids().map_err(|_| Fault::SetupFailed)?;
        if pids != [launcher_pid] {
            return worker_in(&pids, launcher_pid).ok_or(Fault::SetupFailed);
        }
        if Instant::now() >= until {
            return Err(Fault::SetupFailed);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_never_claim_what_observe_cannot_verify() {
        for c in [
            Capability::FileDefaultDeny,
            Capability::DedicatedIpcOnly,
            Capability::NoHandleInheritance,
        ] {
            assert!(!OBSERVABLE.contains(&c), "{c:?}");
        }
    }

    #[test]
    fn drain_forwards_within_budget_and_flags_overflow() {
        let (tx, rx) = mpsc::channel();
        let flag = AtomicBool::new(false);
        drain(&b"hello world"[..], 11, Some(tx), &flag);
        let mut out = output(rx, Duration::from_secs(5));
        let mut got = Vec::new();
        out.read_to_end(&mut got).unwrap();
        assert_eq!(
            (got.as_slice(), flag.load(Ordering::SeqCst)),
            (&b"hello world"[..], false)
        );
        drain(&b"hello world"[..], 10, None, &flag);
        assert!(flag.load(Ordering::SeqCst));
    }

    fn output(rx: mpsc::Receiver<Vec<u8>>, wait: Duration) -> WorkerOutput {
        WorkerOutput {
            rx,
            until: Arc::new(Mutex::new(Instant::now() + wait)),
            chunk: Vec::new(),
            pos: 0,
        }
    }

    #[test]
    fn silent_worker_output_times_out() {
        let (_tx, rx) = mpsc::channel::<Vec<u8>>();
        let mut out = output(rx, Duration::from_millis(30));
        let err = out.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn worker_is_the_only_other_pid_in_the_outer_job() {
        assert_eq!(worker_in(&[10, 20], 10), Some(20));
        assert_eq!(worker_in(&[20, 10], 10), Some(20));
        for pids in [&[10][..], &[10, 10], &[20, 30], &[10, 20, 30], &[]] {
            assert_eq!(worker_in(pids, 10), None, "{pids:?}");
        }
    }
}

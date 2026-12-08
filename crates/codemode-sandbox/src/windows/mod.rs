//! Windows Native adapter(B-03, spec §5). Host가 실행마다 외부 Job과 Worker 전용 Job을 만들고, 그 안의
//! launcher가 SDK로 Worker를 만든다. Ready는 Host 자신의 OS 관측으로만 확정하며 모든 실패는 거부다.
#![allow(unsafe_code)]

mod canary;
mod gate;
mod job;
pub mod launcher;
mod policy;
mod process;

pub use canary::{IpcCanary, RegistryCanary, open_event_control, open_process_control};
pub use gate::{Key, ProbeFacts, repo_root};
pub use policy::{
    APP_WRITABLE_DIRS, SHARED_ACL_CANARY, SubtreeScan, create_app_writable_dir,
    create_shared_acl_canary, restrict_app_writable_dir, subtree_dacl_scan, worker_image,
};

use std::cell::OnceCell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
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
    /// probe(gate_row)가 잠근 CLI·Worker 이미지. spawn이 가져가 회수 때까지 쥔다.
    images: Option<gate::Images>,
    /// probe에서 일치한 관문 인정표 행. P0 Worker의 Ready 대조에 쓴다.
    row: Option<gate::Row>,
    probe: Option<ProbeFacts>,
    /// probe 때 MXC가 PSEC와 deny 경로 지원을 보고했다.
    mxc_ok: bool,
    /// 단계 사건을 stderr에 쓴다(conformance 전용, lifecycle-fault).
    stages: bool,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            jobs: None,
            images: None,
            row: None,
            probe: None,
            mxc_ok: false,
            stages: false,
        }
    }

    /// CLI `conformance` 전용: 생성·Ready 단계 사건을 stderr에 고정 형식으로 쓴다. 실행 동작은 new와 같다.
    pub fn conformance() -> Self {
        Self {
            stages: true,
            ..Self::new()
        }
    }

    /// 마지막 probe의 관측(키·이미지 해시·문자 드라이브·인정표 판정). probe 전이면 None.
    pub fn probe_facts(&self) -> Option<&ProbeFacts> {
        self.probe.as_ref()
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
    /// launcher 생성 전에 잠근 이미지. 회수(drop)까지 쥔다.
    images: gate::Images,
    /// probe 때의 문자 드라이브(루트, 종류). 회수 때 다시 읽어 대조한다.
    drives: Vec<(String, &'static str)>,
    /// P0이면 대조할 행. 시험 정책은 None.
    row: Option<gate::Row>,
    /// Ready 관측에서 읽은 Worker 토큰 집합(보고용).
    token: OnceCell<Vec<String>>,
    mxc_ok: bool,
    /// launcher stderr 첫 줄로 받은, 실제로 deniedPaths에 넣은 루트. 형식이 틀리면 None.
    denied: Arc<OnceLock<Option<Vec<String>>>>,
    /// 지금까지 받은 launcher stderr(진단) 바이트 수.
    diag: Arc<AtomicU64>,
    stages: bool,
    /// child-deny-launcher-exit에서 Host가 launcher를 일부러 끝냈다.
    launcher_killed: bool,
    launcher_handles: [u64; 3],
    /// send가 정한 실행 deadline 시각과 그때의 진단 바이트 수. supervise가 쓴다.
    run_until: Option<(Instant, u64)>,
    /// Ready 관측에서 읽은 Worker 토큰의 (AppContainer SID, 세션 ID). concurrent-isolation 보고·대조용.
    container: OnceCell<(String, u32)>,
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

    /// Ready 관측에서 읽은 Worker 토큰 그룹·권한 집합(속성 포함, 로그온 SID 제외). 읽지 못했으면 None.
    pub fn worker_token(&self) -> Option<&[String]> {
        self.token.get().map(Vec::as_slice)
    }

    /// 끝난 Worker의 종료 코드. 아직 돌거나 읽지 못하면 None.
    pub fn worker_exit(&self) -> Option<u32> {
        process::exit_code(&self.worker)
    }

    /// Worker PID(concurrent-isolation의 교차 시도 대상).
    pub fn worker_pid(&self) -> u32 {
        self.worker_pid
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

    /// 둘 다 끝났고 launcher가 Worker보다 분명히 먼저 끝났는가(child-deny-launcher-exit의 Host 관측). 아직 돌거나
    /// 시각을 읽지 못하면 None.
    pub fn launcher_exited_first(&self) -> Option<bool> {
        if process::running(&self.launcher) || process::running(&self.worker) {
            return None;
        }
        match (
            process::exit_time(&self.launcher),
            process::exit_time(&self.worker),
        ) {
            (Ok(launcher), Ok(worker)) => Some(launcher < worker),
            _ => None,
        }
    }

    /// conformance Host의 단계 사건 한 줄(lifecycle-fault). WindowsBackend::conformance의 실행만 쓴다.
    pub fn stage(&self, name: &str) {
        emit_stage(
            self.stages,
            name,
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

/// `codemode-stage NAME ROLE=PID@CREATED ...` 한 줄. CREATED는 FILETIME 생성 시각이며 읽지 못했으면 0이다.
/// PID와 생성 시각 밖의 값은 싣지 않는다.
pub fn stage_line(name: &str, procs: &[(&str, u32, u64)]) -> String {
    let procs: Vec<String> = procs
        .iter()
        .map(|(role, pid, created)| format!("{role}={pid}@{created}"))
        .collect();
    format!("{STAGE_PREFIX}{name} {}\n", procs.join(" "))
}

/// stage_line의 역. 단계가 STAGES 밖이거나 형식이 틀리면 None이다. (단계, [(PID, 생성 시각)]).
pub fn parse_stage_line(line: &str) -> Option<(&'static str, Vec<(u32, u64)>)> {
    let mut parts = line.trim_end().strip_prefix(STAGE_PREFIX)?.split(' ');
    let name = parts.next()?;
    let stage = STAGES.into_iter().find(|s| *s == name)?;
    let procs = parts
        .map(|part| {
            let (role, rest) = part.split_once('=')?;
            let (pid, created) = rest.split_once('@')?;
            matches!(role, "launcher" | "worker").then_some(())?;
            Some((pid.parse().ok()?, created.parse().ok()?))
        })
        .collect::<Option<Vec<_>>>()?;
    (!procs.is_empty()).then_some((stage, procs))
}

fn emit_stage(on: bool, name: &str, procs: &[(&str, &OwnedHandle, u32)]) {
    if !on {
        return;
    }
    let procs: Vec<(&str, u32, u64)> = procs
        .iter()
        .map(|(role, handle, pid)| (*role, *pid, process::created(handle).unwrap_or(0)))
        .collect();
    // 진단 출력이 실패해도 실행은 바뀌지 않는다.
    let _ = io::stderr().write_all(stage_line(name, &procs).as_bytes());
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

    /// 지원 Host이고 MXC가 PSEC와 deny 경로 지원을 보고할 때 observe가 실행마다 확인하는 기능만 보고한다(D-4).
    /// PSEC 적용·파일·네트워크 차단·전용 IPC·핸들 미상속은 여기서 보고하지 않고 관문 인정표 행으로만 인정한다.
    fn capabilities(&mut self) -> Vec<Capability> {
        let mxc = mxc_facts();
        self.mxc_ok = mxc.psec_api_present && mxc.deny_paths;
        if host_facts().info.is_supported() && self.mxc_ok {
            crate::policy::PER_RUN.to_vec()
        } else {
            Vec::new()
        }
    }

    fn gate_row(&mut self) -> Option<bool> {
        let (facts, images, row) = gate::probe(&host_facts());
        (self.probe, self.images, self.row) = (Some(facts), images, row);
        // 이미지를 잠그지 못했거나 드라이브를 읽지 못했으면 두 정책 모두 probe에서 거부한다(D-4).
        self.images.as_ref()?;
        Some(self.row.is_some())
    }

    fn prepare(&mut self, policy: &Policy) -> Result<(), Fault> {
        // probe가 이미지를 잠그지 못했으면 Job도 만들지 않는다.
        if self.images.is_none() {
            return Err(Fault::SetupFailed);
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
        // 시험 정책은 행을 쓰지 않는다. P0는 probe에서 행이 일치해야 여기까지 온다.
        let row = self.row.clone().filter(|_| policy.fixture().is_none());
        let deadlines = policy.deadlines();
        // 실패하면 외부 Job을 끝내고 비었는지 기다린다. 핸들 drop의 kill-on-close가 마지막 방어다.
        let fail = |fault| {
            let _ = outer.terminate_and_wait(deadlines.reap);
            fault
        };
        let launcher = launcher::start(&outer, run_id, policy.readonly_test())
            .map_err(|_| fail(Fault::SetupFailed))?;
        let launcher_entry = ("launcher", &launcher.process, launcher.pid);
        emit_stage(self.stages, "launcher-created", &[launcher_entry]);
        // 결과·진단은 spec §6에 따라 각각 1 MiB 예산이다. 넘치면 위반이다.
        let violated = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let budget = limits::MAX_WORKER_OUTPUT;
        let (out, flag) = (launcher.stdout, violated.clone());
        thread::spawn(move || drain(out, budget, Some(tx), &flag, &AtomicU64::new(0)));
        // shortcut: 진단 내용은 버리고 양만 센다. 가린 진단 보존은 3차 조각에서 붙인다.
        let denied = Arc::new(OnceLock::new());
        let err = FirstLine {
            inner: launcher.stderr,
            line: Vec::new(),
            seen: denied.clone(),
        };
        let diag = Arc::new(AtomicU64::new(0));
        let (flag, count) = (violated.clone(), diag.clone());
        thread::spawn(move || drain(err, budget, None, &flag, &count));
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
        let worker_entry = ("worker", &worker, worker_pid);
        emit_stage(
            self.stages,
            "worker-in-outer-job",
            &[launcher_entry, worker_entry],
        );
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
            images,
            drives,
            row,
            token: OnceCell::new(),
            mxc_ok: self.mxc_ok,
            denied,
            diag,
            stages: self.stages,
            launcher_killed: false,
            launcher_handles: launcher.handles,
            run_until: None,
            container: OnceCell::new(),
        })
    }

    /// spec §5 Ready 관측. 호출자는 먼저 worker_output으로 Worker Hello를 받아야 한다(3차 조각에서 연결).
    /// Worker 전용 Job 연결은 Worker가 이미지 로딩 완화를 적용한 것을 관측한 뒤에만 한다. 완화는 Worker의 main이
    /// 돌았다는 뜻이고, SDK는 자체 Job 연결 뒤에 재개하므로 중첩 순서가 SDK Job 아래가 된다.
    /// 이 실행에서 실제로 확인한 것만 enforced에 넣는다. 조합 관문 기능은 P0 행의 Worker 토큰 집합이 같을 때만 넣는다.
    fn observe(&mut self, p: &WindowsWorker) -> Observation {
        let alive = process::running(&p.worker);
        let outer_limits = Limits::outer(&p.policy);
        // 경로와 함께 파일 ID가 launcher 생성 전에 잠가 해시한 이미지와 같아야 한다(D-4).
        let image_ok = policy::worker_image().is_ok_and(|expected| {
            process::image_path(raw(&p.worker)).is_ok_and(|a| {
                process::same_path(&a, &expected)
                    && gate::path_file_id(&a).is_ok_and(|id| id == p.images.worker.id)
            })
        });
        // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
        let host = process::token_facts(unsafe { GetCurrentProcess() });
        let worker_token = process::token_facts(raw(&p.worker));
        if let Ok(t) = &worker_token {
            let _ = p.token.set(t.gate_set());
        }
        if let Ok(container) = process::container(raw(&p.worker)) {
            let _ = p.container.set(container);
        }
        let token_ok = host.is_ok_and(|host| {
            worker_token
                .as_ref()
                .is_ok_and(|t| t.acceptable(&host.user))
        });
        // shortcut: AppContainer Worker를 Host가 중첩 Job에 넣을 수 있는지는 B-04에서 실측한다.
        let mitigated = alive
            && image_ok
            && token_ok
            && process::image_load_policy(raw(&p.worker)).is_ok_and(process::image_load_ok);
        let attached = mitigated && p.worker_job.assign(raw(&p.worker)).is_ok();
        if attached {
            p.stage("worker-job-attached");
        }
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
                .is_ok_and(|l| l == Limits::worker_only(&p.policy))
            // launcher가 실제로 거부한 루트가 probe 때의 문자 드라이브와 같아야 한다(D-4).
            && denied_roots(p).is_some_and(|roots| same_roots(roots, &p.drives));
        let enforced = credit(
            supervised,
            p.row.as_ref().map(|row| row.worker_token.as_slice()),
            p.token.get().map(Vec::as_slice),
            p.mxc_ok,
        );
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
        if !self.send(p, frame, deadline) {
            return RunOutcome::WorkerTerminated;
        }
        self.supervise(p)
    }

    fn send(&mut self, p: &mut WindowsWorker, frame: &[u8], deadline: Duration) -> bool {
        let Some(mut stdin) = p.stdin.take() else {
            return false;
        };
        let frame = frame.to_vec();
        let diag_before = p.diag.load(Ordering::SeqCst);
        // pipe가 가득 차도 감독이 deadline을 넘기지 않도록 쓰기는 따로 한다. Job 종료 시 쓰기도 끝난다.
        // shortcut: Start 뒤 stdin을 닫는다. Cancel·ToolResult 전송은 3차 조각 이후에 붙인다.
        thread::spawn(move || stdin.write_all(&frame));
        let until = Instant::now() + deadline;
        *p.read_until.lock().unwrap_or_else(|e| e.into_inner()) = until;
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
            // 일부러 끝낸 launcher는 SDK 정리를 돌리지 못했으므로 회수를 알 수 없다.
            _ if p.launcher_killed => None,
            Some(code) if code != 0 => Some(false),
            _ => None,
        };
        // 열거 뒤에 붙은 드라이브는 deny 목록에 없으므로 probe 때와 다르면 위반이다(D-4). 읽지 못해도 위반이다.
        let violation = drives_changed(&p.drives, gate::drive_types());
        Reap {
            process_gone,
            resources_released,
            violation,
        }
    }
}

/// [D-4] 기능 인정. Host 감독 관측이 모두 성립하고 probe 때 MXC가 PSEC·deny 경로를 보고했어야 실행별 관측분을
/// 인정하고, 그 위에 P0 행의 Worker 토큰 집합이 이번 Worker와 같을 때만 조합 관문 기능까지 인정한다.
/// 토큰 관측만으로는 PSEC·차단·IPC·상속을 인정하지 않는다.
fn credit(
    supervised: bool,
    row_token: Option<&[String]>,
    token: Option<&[String]>,
    mxc_ok: bool,
) -> Vec<Capability> {
    match (supervised && mxc_ok, row_token, token) {
        (false, _, _) => Vec::new(),
        (true, Some(row), Some(seen)) if row == seen => Policy::P0.required().to_vec(),
        (true, _, _) => crate::policy::PER_RUN.to_vec(),
    }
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

/// child-deny-launcher-exit(시험 정책 전용, plan-5 B-03b 6). Worker가 Start를 받아 stderr에 쓰기 시작하면
/// launcher를 끝내고 외부 Job 종료를 delay만큼 늦춘다. 그 사이 Worker가 자식 생성을 한 번 시도하며, 외부 Job에는
/// 자리가 있으므로 Worker 전용 Job만 그것을 막을 수 있다. launcher가 먼저 끝났으므로 결과는 위반이다.
fn launcher_exit(
    p: &mut WindowsWorker,
    until: Instant,
    delay: Duration,
    diag_before: u64,
) -> RunOutcome {
    let reap = p.policy.deadlines().reap;
    while p.diag.load(Ordering::SeqCst) == diag_before {
        if Instant::now() >= until {
            let _ = p.outer.terminate_and_wait(reap);
            return RunOutcome::TimedOut;
        }
        thread::sleep(Duration::from_millis(10));
    }
    p.launcher_killed = process::terminate(&p.launcher).is_ok();
    thread::sleep(delay);
    let _ = p.outer.terminate_and_wait(reap);
    RunOutcome::WorkerTerminated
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
    total: &AtomicU64,
) {
    let mut buf = [0u8; 16 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        if total.fetch_add(n as u64, Ordering::SeqCst) + n as u64 > budget {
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
        // 행이 없으면 아무 기능도 P0에 인정되지 않는다.
        assert!(crate::credited(&crate::policy::PER_RUN, false).is_empty());
    }

    fn set(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn credit_needs_supervision_mxc_and_the_row_token_set() {
        let row = set(&["group:S-1-1-0:0x00000007"]);
        let other = set(&["group:S-1-1-0:0x00000003"]);
        let p0 = |c: &[Capability]| Policy::P0.required().iter().all(|r| c.contains(r));
        let per_run = crate::policy::PER_RUN.to_vec();
        // 일치: 9개 모두.
        assert!(p0(&credit(true, Some(&row), Some(&row), true)));
        // 토큰 불일치·토큰 미관측·행 없음: 실행별 관측분만이라 P0는 성립하지 않는다.
        for (row_token, token) in [
            (Some(row.as_slice()), Some(other.as_slice())),
            (Some(row.as_slice()), None),
            (None, Some(row.as_slice())),
        ] {
            let got = credit(true, row_token, token, true);
            assert_eq!(got, per_run, "{row_token:?} {token:?}");
            assert!(!p0(&got));
        }
        // MXC가 PSEC·deny 경로를 보고하지 않았거나 감독 관측이 깨졌으면 아무것도 인정하지 않는다.
        assert!(credit(true, Some(&row), Some(&row), false).is_empty());
        assert!(credit(false, Some(&row), Some(&row), true).is_empty());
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
        // PSEC 요청의 정책 입력은 readonly_test 하나뿐이다(launcher 인자는 run ID와 그 표시). 같은 Release의 두 정책
        // 요청은 file-canary의 readonly 시험 경로 하나만 다를 수 있다(spec §4).
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let test = r"D:\r\.local\runs\0123456789abcdef0123456789abcdef\ro";
        let build = |policy: &Policy| {
            policy::request(
                std::path::Path::new(r"D:\app\bin\codemode-worker.exe"),
                std::path::Path::new(r"C:\Windows"),
                vec![r"C:\".to_owned(), r"D:\".to_owned()],
                &run,
                policy.readonly_test().then_some(test),
            )
            .unwrap()
        };
        let p0 = build(&Policy::P0);
        assert!(!Policy::P0.readonly_test());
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
        let line = stage_line(
            "worker-in-outer-job",
            &[("launcher", 10, 7), ("worker", 20, 9)],
        );
        assert_eq!(
            line,
            "codemode-stage worker-in-outer-job launcher=10@7 worker=20@9\n"
        );
        assert_eq!(
            parse_stage_line(&line),
            Some(("worker-in-outer-job", vec![(10, 7), (20, 9)]))
        );
        for bad in [
            "codemode-stage unknown launcher=1@2",
            "codemode-stage ready",
            "codemode-stage ready launcher=1",
            "codemode-stage ready helper=1@2",
            "codemode-stage ready launcher=x@2",
            "stage ready launcher=1@2",
            "codemode-launcher denied-roots C:\\",
        ] {
            assert_eq!(parse_stage_line(bad), None, "{bad}");
        }
        assert!(
            STAGES
                .iter()
                .all(|s| parse_stage_line(&stage_line(s, &[("worker", 1, 2)])).is_some())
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
            assert_eq!(
                policy.process_memory_bytes(),
                Policy::P0.process_memory_bytes()
            );
            assert_eq!(policy.max_processes(), Policy::P0.max_processes());
            assert_eq!(policy.deadlines(), Policy::P0.deadlines());
            assert_eq!(
                Limits::outer(&policy),
                Limits::outer(&Policy::P0),
                "{fixture}"
            );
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

    #[test]
    fn drain_forwards_within_budget_and_flags_overflow() {
        let (tx, rx) = mpsc::channel();
        let flag = AtomicBool::new(false);
        let total = AtomicU64::new(0);
        drain(&b"hello world"[..], 11, Some(tx), &flag, &total);
        assert_eq!(total.load(Ordering::SeqCst), 11);
        let mut out = output(rx, Duration::from_secs(5));
        let mut got = Vec::new();
        out.read_to_end(&mut got).unwrap();
        assert_eq!(
            (got.as_slice(), flag.load(Ordering::SeqCst)),
            (&b"hello world"[..], false)
        );
        drain(&b"hello world"[..], 10, None, &flag, &AtomicU64::new(0));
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

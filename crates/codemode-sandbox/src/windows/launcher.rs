//! launcher(spec §1·§5·§6). Host 쪽은 외부 Job 안에 launcher를 만들고, launcher 쪽은 SDK로 Worker를 만든 뒤
//! stdin/stdout/stderr 바이트를 1:1로 중계한다. 프레임을 해석·변형하지 않으며 Worker보다 먼저 끝나지 않는다.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use mxc_sdk::v1::{SpawnOptions, WaitResult};
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
};

use super::job::Job;
use super::{check, owned, policy, process};
use crate::Policy;
use codemode_protocol::RunId;

/// Host만 쓰는 내부 모드 인자. 공개 사용법에 싣지 않는다.
pub const MODE: &str = "__codemode-launcher";

/// file-canary 시험 정책에서만 run ID 뒤에 붙는 인자. 경로를 싣지 않으며, launcher가 자기 이미지 위치와 run ID로
/// readonly 시험 경로를 정한다(spec §4).
pub const READONLY_TEST: &str = "readonly-test";

/// launcher가 PSEC·deny 경로 지원 부재나 정책상 거부로 Worker를 만들지 않았다.
pub const EXIT_NOT_ENFORCEABLE: u8 = 3;
/// 요청을 만드는 중 I/O·준비 오류가 났다. Host는 3 밖의 모든 코드를 SetupFailed로 본다.
const EXIT_SETUP_FAILED: u8 = 4;

/// launcher stderr 첫 줄: 실제로 deniedPaths에 넣은 루트. Host가 Ready에서 probe 때의 루트 집합과 대조한다(D-4).
const DENIED_PREFIX: &str = "codemode-launcher denied-roots ";
/// 첫 줄의 상한(문자 드라이브 26개를 충분히 담는다).
pub(super) const DENIED_LINE_MAX: usize = 256;

/// `codemode-launcher denied-roots C:\|D:\` 형식의 한 줄(끝에 줄바꿈).
pub(super) fn denied_line(roots: &[String]) -> String {
    format!("{DENIED_PREFIX}{}\n", roots.join("|"))
}

/// 줄바꿈을 뺀 첫 줄을 해석한다. 형식이 다르거나 루트가 `X:\` 꼴이 아니거나 비었으면 None.
pub(super) fn parse_denied_line(line: &[u8]) -> Option<Vec<String>> {
    if line.len() > DENIED_LINE_MAX {
        return None;
    }
    let roots = std::str::from_utf8(line)
        .ok()?
        .strip_prefix(DENIED_PREFIX)?;
    let roots: Vec<String> = roots.split('|').map(str::to_owned).collect();
    roots.iter().all(|r| is_root(r)).then_some(roots)
}

/// `X:\` 꼴의 문자 드라이브 루트. deniedPaths 중 이것만 denied-roots 줄에 싣는다(목록 항목은 싣지 않는다).
fn is_root(r: &str) -> bool {
    let b = r.as_bytes();
    b.len() == 3 && b[0].is_ascii_uppercase() && b[1] == b':' && b[2] == b'\\'
}

/// launcher가 stderr에 내는 실패 코드(닫힌 목록). 오류 상세는 이 줄에 싣지 않고 실행별 진단 파일로만 보낸다(spec §7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    NotEnforceable,
    RequestBuild,
    Spawn,
    Streams,
    Wait,
}

impl Failure {
    fn code(self) -> &'static str {
        match self {
            Self::NotEnforceable => "not-enforceable",
            Self::RequestBuild => "request-build-failed",
            Self::Spawn => "spawn-failed",
            Self::Streams => "streams-failed",
            Self::Wait => "wait-failed",
        }
    }
}

const ERROR_PREFIX: &str = "codemode-launcher error ";
/// 진단 파일 크기 상한. SDK 상세가 길어도 이 안에서 자른다.
const DIAGNOSTIC_MAX: usize = 4096;

/// `codemode-launcher error CODE` 한 줄(끝에 줄바꿈). 상세는 싣지 않는다.
pub(super) fn failure_line(failure: Failure) -> String {
    format!("{ERROR_PREFIX}{}\n", failure.code())
}

/// The name of the per-run diagnostic file in the run directory.
pub(super) const DIAGNOSTIC_FILE: &str = "launcher-diagnostic.txt";

/// The per-run diagnostic file `<root>/runs/RUN_ID/launcher-diagnostic.txt`. The conformance harness collects and removes
/// it; under the product policy the owned run's cleanup removes it.
pub(super) fn diagnostic_path(root: &Path, run_id: &RunId) -> PathBuf {
    root.join("runs")
        .join(run_id.as_str())
        .join(DIAGNOSTIC_FILE)
}

/// 상세를 기록하는 유일한 경로. 새 파일만 만들고(기존 파일을 덮지 않는다) 상한까지만 쓴다.
/// shortcut: `<root>/runs` 자체의 link·reparse 검사는 하지 않는다. conformance harness가 run 디렉터리를 만들 때 검사한다.
fn write_diagnostic(root: &Path, run_id: &RunId, detail: &str) -> io::Result<()> {
    let path = diagnostic_path(root, run_id);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut end = detail.len().min(DIAGNOSTIC_MAX);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(&detail.as_bytes()[..end])?;
    file.write_all(b"\n")
}

/// 실패를 기록한다. 상세는 `record`로만 가고 돌려주는 stderr 줄에는 코드만 있다.
pub(super) fn report(
    failure: Failure,
    detail: &str,
    record: impl FnOnce(&str) -> io::Result<()>,
) -> String {
    // 진단 기록이 실패해도 실패 처리는 바뀌지 않는다.
    let _ = record(detail);
    failure_line(failure)
}

/// 실패 코드 줄을 stderr에, 상세를 진단 파일에 쓰고 종료 코드를 돌려준다.
fn fail(run_id: &RunId, failure: Failure, detail: &str, exit: u8) -> ExitCode {
    let line = report(failure, detail, |d| {
        let root = super::state_root().map_err(io::Error::other)?;
        write_diagnostic(&root, run_id, d)
    });
    let mut diag = io::stderr();
    let _ = diag.write_all(line.as_bytes()).and_then(|()| diag.flush());
    ExitCode::from(exit)
}

/// 중계 버퍼 크기. 프레임 경계와 무관하다.
const RELAY_BUFFER: usize = 16 * 1024;

/// 상속 가능한 자식 쪽 pipe 끝이 있는 구간을 이 모듈의 생성끼리 직렬화한다.
/// shortcut: Host의 다른 std::process::Command 사용자는 이 잠금 밖이다. Gateway가 자식 프로세스를 만들게 되면
/// 같은 잠금으로 묶거나 HANDLE_LIST를 쓰게 한다.
static CREATE: Mutex<()> = Mutex::new(());

pub(super) struct Launcher {
    pub process: OwnedHandle,
    pub pid: u32,
    pub stdin: File,
    pub stdout: File,
    pub stderr: File,
    /// launcher가 상속받은 pipe 끝 3개의 핸들 값(상속은 값을 유지한다). ipc-handles 입력용이며 핸들은 이미 닫혔다.
    pub handles: [u64; 3],
}

/// 같은 attribute list의 JOB_LIST·HANDLE_LIST로 launcher를 외부 Job 안에서 만들고 pipe 3개만 상속한다.
/// list_sha256은 Host가 먼저 쓴 목록 파일의 SHA-256(hex)이며 새 인자는 이것 하나다(plan §2-23 h).
pub(super) fn start(
    outer: &Job,
    run_id: &RunId,
    list_sha256: &str,
    readonly_test: bool,
) -> io::Result<Launcher> {
    if !is_sha256(list_sha256) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let image = process::image_path(unsafe { GetCurrentProcess() })?;
    let dir = image
        .parent()
        .ok_or_else(|| io::Error::other("image has no directory"))?;
    let _serial = CREATE.lock().unwrap_or_else(|e| e.into_inner());
    let (stdin_read, stdin) = pipe()?;
    let (stdout, stdout_write) = pipe()?;
    let (stderr, stderr_write) = pipe()?;
    let child_ends = [stdin_read, stdout_write, stderr_write];
    for end in &child_ends {
        // SAFETY: 이 함수가 소유한 pipe 핸들의 상속 플래그만 켠다.
        check(unsafe {
            SetHandleInformation(
                end.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        })?;
    }
    let handles: [HANDLE; 3] = child_ends.each_ref().map(|h| h.as_raw_handle());
    let jobs = [outer.raw()];
    let mut attrs = AttributeList::new(2)?;
    attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
    attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;

    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        info.StartupInfo.hStdInput,
        info.StartupInfo.hStdOutput,
        info.StartupInfo.hStdError,
    ] = handles;
    info.lpAttributeList = attrs.ptr();

    let app = wide(image.as_os_str());
    let test = if readonly_test { READONLY_TEST } else { "" };
    let mut command: Vec<u16> = "\""
        .encode_utf16()
        .chain(image.as_os_str().encode_wide())
        .chain(
            format!("\" {MODE} {} {list_sha256} {test}", run_id.as_str())
                .trim_end()
                .encode_utf16(),
        )
        .chain(Some(0))
        .collect();
    let env = launcher_env(&policy::windows_dir()?);
    let cwd = wide(dir.as_os_str());
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: 모든 문자열은 NUL로 끝나는 지역 버퍼이고, attribute list와 그 값(jobs, handles)은 호출 뒤까지
    // 살아 있다. HANDLE_LIST 때문에 상속되는 핸들은 child_ends 3개뿐이다.
    check(unsafe {
        CreateProcessW(
            app.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            (&raw const info).cast(),
            &mut pi,
        )
    })?;
    // SAFETY: 성공한 CreateProcessW가 돌려준 두 핸들의 유일한 소유자가 된다.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    drop(child_ends);
    Ok(Launcher {
        process,
        pid: pi.dwProcessId,
        stdin: stdin.into(),
        stdout: stdout.into(),
        stderr: stderr.into(),
        handles: handles.map(|h| h as usize as u64),
    })
}

/// Host가 만드는 일반 자식 프로세스(plan §2-22 d: ipc-handles 비격리 대조 Worker, registry-process helper,
/// lifecycle-fault controller의 자식 Host). 생성 때부터 Host 소유 kill-on-close Job 안에 있고, drop하면 Job을 닫아
/// 그 안(자손 포함)의 프로세스가 모두 끝난다.
pub struct JobChild {
    job: Job,
    process: OwnedHandle,
    pid: u32,
    pub stdin: Option<File>,
    pub stdout: Option<File>,
    pub stderr: Option<File>,
}

impl JobChild {
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// 끝났으면 종료 코드. 돌고 있거나 읽지 못하면 None.
    pub fn try_wait(&self) -> Option<u32> {
        process::exit_code(&self.process)
    }

    /// timeout까지 기다린 뒤의 [`Self::try_wait`].
    pub fn wait(&self, timeout: Duration) -> Option<u32> {
        let _ = process::wait(&self.process, timeout);
        self.try_wait()
    }

    /// plan §2-27 b: 이 프로세스의 핸들 표 snapshot(ipc-handles 비격리 대조).
    pub fn handle_snapshot(&self) -> io::Result<Vec<super::HandleEntry>> {
        process::handle_snapshot(&self.process)
    }

    /// 이 프로세스 하나만 끝낸다. Job 안의 다른 프로세스는 Job을 닫을 때(drop)까지 건드리지 않는다.
    pub fn kill(&self) -> io::Result<()> {
        process::terminate(&self.process)
    }

    pub(super) fn job(&self) -> &Job {
        &self.job
    }

    pub(super) fn process(&self) -> &OwnedHandle {
        &self.process
    }
}

/// image를 args로, 생성 때부터 새 kill-on-close Job 안에서 만든다(`PROC_THREAD_ATTRIBUTE_JOB_LIST`). piped가 참인
/// 표준 스트림(stdin, stdout, stderr)만 pipe이고 나머지는 NUL이다. 환경·작업 디렉터리는 Host 것을 물려준다. 상속은
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`로 자식 쪽 표준 스트림 끝 3개와 inherit(이미 상속 가능한 핸들 값, 예: ipc-handles
/// 대조의 canary event)로만 제한한다. Job·속성 목록을 구성하지 못하면 아무것도 만들지 않고 오류다.
pub fn spawn_in_job(
    image: &Path,
    args: &[&str],
    piped: [bool; 3],
    inherit: &[u64],
) -> io::Result<JobChild> {
    spawn(image, args, piped, inherit, 0, None)
}

/// An installer child (install-layout S3 Children): stdin is NUL, stdout and stderr are pipes, it gets no console
/// window, and it starts in its image's directory; otherwise as [`spawn_in_job`].
pub(super) fn spawn_quiet(image: &Path, args: &[&str]) -> io::Result<JobChild> {
    spawn(
        image,
        args,
        [false, true, true],
        &[],
        CREATE_NO_WINDOW,
        image.parent(),
    )
}

/// [`spawn_in_job`] with extra creation flags and a working directory (None: the Host's).
fn spawn(
    image: &Path,
    args: &[&str],
    piped: [bool; 3],
    inherit: &[u64],
    flags: u32,
    cwd: Option<&Path>,
) -> io::Result<JobChild> {
    let job = Job::create(super::job::Limits::kill_on_close())?;
    let _serial = CREATE.lock().unwrap_or_else(|e| e.into_inner());
    // 자식 끝은 여기서 CreateProcessW 뒤 drop까지 잠깐 상속 가능하다. CREATE 잠금 아래의 호출자끼리만 막힌다(기존 동작, Job 닫기로 한정).
    let (host_ends, child_ends) = std_ends(piped)?;
    let jobs = [job.raw()];
    let handles = handle_list(&child_ends, inherit);
    let mut attrs = AttributeList::new(2)?;
    attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
    attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = child_ends[0].as_raw_handle();
    info.StartupInfo.hStdOutput = child_ends[1].as_raw_handle();
    info.StartupInfo.hStdError = child_ends[2].as_raw_handle();
    info.lpAttributeList = attrs.ptr();
    let app = wide(image.as_os_str());
    let mut command = command_line(image.as_os_str(), args);
    let cwd = cwd.map(|dir| wide(dir.as_os_str()));
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: the strings are NUL-terminated local buffers, and the attribute list and its values (jobs, handles)
    // outlive the call. The environment is the Host's; the working directory is cwd, else the Host's. Because of
    // HANDLE_LIST, only handles are inherited.
    check(unsafe {
        CreateProcessW(
            app.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | flags,
            null(),
            cwd.as_ref().map_or(null(), |c| c.as_ptr()),
            (&raw const info).cast(),
            &mut pi,
        )
    })?;
    // SAFETY: 성공한 CreateProcessW가 돌려준 두 핸들의 유일한 소유자가 된다.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    drop(child_ends);
    let [stdin, stdout, stderr] = host_ends;
    Ok(JobChild {
        job,
        process,
        pid: pi.dwProcessId,
        stdin,
        stdout,
        stderr,
    })
}

/// 자식 std 끝과 Host 쪽 끝. 자식 끝만 상속을 켜고 Host 쪽 pipe 끝은 상속되지 않는다. piped가 아닌 자리는 NUL이다.
fn std_ends(piped: [bool; 3]) -> io::Result<([Option<File>; 3], Vec<OwnedHandle>)> {
    let mut host_ends: [Option<File>; 3] = [None, None, None];
    let mut child_ends: Vec<OwnedHandle> = Vec::new();
    for (i, pipe_it) in piped.into_iter().enumerate() {
        let child_end = if pipe_it {
            let (read, write) = pipe()?;
            let (host, child) = if i == 0 { (write, read) } else { (read, write) };
            host_ends[i] = Some(host.into());
            child
        } else {
            OwnedHandle::from(OpenOptions::new().read(true).write(true).open("NUL")?)
        };
        // SAFETY: 이 함수가 소유한 자식 쪽 핸들의 상속 플래그만 켠다.
        check(unsafe {
            SetHandleInformation(
                child_end.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        })?;
        child_ends.push(child_end);
    }
    Ok((host_ends, child_ends))
}

/// 자식에 주는 `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`: 자식 std 끝 셋과 inherit뿐이다(plan §2-28).
fn handle_list(child_ends: &[OwnedHandle], inherit: &[u64]) -> Vec<HANDLE> {
    child_ends
        .iter()
        .map(|h| h.as_raw_handle())
        .chain(inherit.iter().map(|&v| v as usize as HANDLE))
        .collect()
}

/// `"image" arg ...` 명령줄(NUL 끝). 공백·따옴표가 있거나 빈 인자는 MSVC 규칙으로 따옴표로 감싼다.
fn command_line(image: &OsStr, args: &[&str]) -> Vec<u16> {
    let mut line: Vec<u16> = "\""
        .encode_utf16()
        .chain(image.encode_wide())
        .chain("\"".encode_utf16())
        .collect();
    for arg in args {
        line.push(u16::from(b' '));
        line.extend(quote(arg).encode_utf16());
    }
    line.push(0);
    line
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// 요청 구성 실패의 분류. 정책상 강제할 수 없는 거부(Unsupported: 재개방 경로 DACL, capability SID 계산 실패 등)는
/// PolicyNotEnforceable, 그 밖은 준비 실패다.
fn request_failure(e: &io::Error) -> (Failure, u8) {
    match e.kind() {
        io::ErrorKind::Unsupported => (Failure::NotEnforceable, EXIT_NOT_ENFORCEABLE),
        _ => (Failure::RequestBuild, EXIT_SETUP_FAILED),
    }
}

/// deniedPaths 중 문자 드라이브 루트만(목록 항목 제외).
fn denied_roots(paths: &[String]) -> Vec<String> {
    paths.iter().filter(|p| is_root(p)).cloned().collect()
}

/// 소문자 hex 64자.
fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// SDK 생성 오류의 분류(spec §5): SDK·PSEC가 정책(경로 수 상한 `RequestPathLimit` 포함)을 거부했으면 재시도 없이
/// PolicyNotEnforceable, 그 밖은 생성 실패다. 정책 거부는 policy_validation 코드, 정책 결과 상세, 또는
/// ERROR_ACCESS_DISABLED_BY_POLICY HRESULT로 드러난다.
fn spawn_failure(e: &mxc_sdk::v1::Error) -> (Failure, u8) {
    let details = e.details.as_deref().and_then(|d| d.as_object());
    let policy = e.code == mxc_sdk::v1::ErrorCode::PolicyValidation
        || e.native_code.as_deref() == Some("0x800704EC")
        || details.is_some_and(|d| {
            d.contains_key("policyFailures") || d.contains_key("policyResultUnavailable")
        });
    if policy {
        (Failure::NotEnforceable, EXIT_NOT_ENFORCEABLE)
    } else {
        (Failure::Spawn, 1)
    }
}

/// launcher 진입점. 인자는 Host가 발급한 run ID, 목록 파일 SHA-256, file-canary 시험 표시뿐이며 고정 Worker와 고정
/// 정책만 쓴다.
pub fn run(run_id: &str, list_sha256: &str, readonly_test: bool) -> ExitCode {
    let Ok(run_id) = RunId::parse(run_id) else {
        return ExitCode::from(EXIT_SETUP_FAILED);
    };
    let mxc = super::mxc_facts();
    if !(mxc.psec_api_present && mxc.deny_paths) {
        return ExitCode::from(EXIT_NOT_ENFORCEABLE);
    }
    // plan §2-23 h: 목록 파일을 한 번 열어 한 번 읽은 버퍼로 해시·파싱한다. 실패는 모두 정책상 강제할 수 없는 거부다.
    let listed = match policy::read_deny_list(&run_id, list_sha256) {
        Ok(listed) => listed,
        Err(e) => {
            let (failure, exit) = request_failure(&e);
            return fail(&run_id, failure, &e.to_string(), exit);
        }
    };
    // 거부 목록·이미지와 그 디렉터리의 DACL 확인을 포함한다.
    let request = match policy::worker_request(&run_id, readonly_test, &listed) {
        Ok(request) => request,
        Err(e) => {
            let (failure, exit) = request_failure(&e);
            return fail(&run_id, failure, &e.to_string(), exit);
        }
    };
    // 중계보다 먼저, 실제로 거부한 루트를 Host에 한 줄로 알린다. Host는 이 줄이 probe 때와 다르면 Ready를 거부한다.
    let denied = denied_roots(
        request
            .filesystem
            .as_ref()
            .map_or(&[][..], |f| f.denied_paths.as_slice()),
    );
    let mut diag = io::stderr();
    if diag
        .write_all(denied_line(&denied).as_bytes())
        .and_then(|()| diag.flush())
        .is_err()
    {
        return ExitCode::from(EXIT_SETUP_FAILED);
    }
    // 중계 스레드보다 먼저, 단일 스레드에서 SDK가 HANDLE_LIST로 pipe 3개만 상속시킨다.
    // SDK 오류 상세(정책 실패의 경로 포함 가능)는 진단 파일로만 보내고 stderr에는 코드만 낸다.
    let mut worker = match mxc_sdk::v1::spawn(request, SpawnOptions::default()) {
        Ok(worker) => worker,
        Err(e) => {
            let (failure, exit) = spawn_failure(&e);
            return fail(&run_id, failure, &e.to_string(), exit);
        }
    };
    let host = |h: std::os::windows::io::BorrowedHandle<'_>| h.try_clone_to_owned().map(File::from);
    let streams = (
        worker.take_stdin(),
        worker.take_stdout(),
        worker.take_stderr(),
        host(io::stdin().as_handle()),
        host(io::stdout().as_handle()),
        host(io::stderr().as_handle()),
    );
    let (Some(to_worker), Some(from_worker), Some(worker_err), Ok(input), Ok(output), Ok(diag)) =
        streams
    else {
        stop(&mut worker);
        return fail(&run_id, Failure::Streams, "stream setup incomplete", 1);
    };
    // Host stdin이 닫히면 Worker stdin도 닫는다. 이 스레드는 기다리지 않는다.
    thread::spawn(move || relay(input, to_worker));
    let out = thread::spawn(move || relay(from_worker, output));
    let err = thread::spawn(move || relay(worker_err, diag));
    let status = worker.wait();
    if !matches!(status, Ok(WaitResult::Exited(_))) {
        stop(&mut worker);
        return fail(&run_id, Failure::Wait, &format!("{status:?}"), 1);
    }
    let _ = (out.join(), err.join());
    ExitCode::SUCCESS
}

/// SDK Job을 끝내고 회수 deadline까지 Worker 종료를 기다린다. 그래도 남으면 Host가 launcher 조기 종료를
/// 위반으로 보고 외부 Job을 끝낸다.
fn stop(worker: &mut mxc_sdk::v1::MxcProcess) {
    let _ = worker.kill();
    let until = Instant::now() + Policy::P0.deadlines().reap;
    while matches!(worker.try_wait(), Ok(None)) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
}

/// 고정 크기 버퍼로 바이트를 그대로 옮긴다. 어느 쪽이든 닫히면 끝난다.
fn relay(mut from: impl Read, mut to: impl Write) {
    let mut buf = [0u8; RELAY_BUFFER];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        if to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err() {
            break;
        }
    }
}

/// 양쪽 모두 상속 불가인 익명 pipe (읽기, 쓰기).
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: 지역 출력 변수만 넘기며 보안 속성이 없어 상속되지 않는다.
    check(unsafe { CreatePipe(&mut read, &mut write, null(), 0) })?;
    Ok((owned(read)?, owned(write)?))
}

/// launcher의 명시 최소 환경(`SystemRoot` 하나). Host 환경·강등 표시는 넘기지 않는다(plan §2-25 b).
/// shortcut: SDK가 SystemRoot 밖에 필요로 하는 값은 B-04에서 확인한다.
fn launcher_env(windows: &Path) -> Vec<u16> {
    "SystemRoot="
        .encode_utf16()
        .chain(windows.as_os_str().encode_wide())
        .chain([0, 0])
        .collect()
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// 초기화된 attribute list. 값 슬라이스는 목록보다 오래 살아야 하므로 수명으로 묶는다.
pub(super) struct AttributeList<'a> {
    buf: Vec<usize>,
    _values: PhantomData<&'a [HANDLE]>,
}

impl<'a> AttributeList<'a> {
    pub(super) fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: 크기만 묻는 호출이며 ERROR_INSUFFICIENT_BUFFER 실패가 정상이다.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        let mut buf = vec![0usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: 받은 크기 이상의 정렬된 버퍼다.
        check(unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), count, 0, &mut size)
        })?;
        Ok(Self {
            buf,
            _values: PhantomData,
        })
    }

    pub(super) fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr().cast()
    }

    pub(super) fn set(&mut self, attribute: u32, values: &'a [HANDLE]) -> io::Result<()> {
        // SAFETY: 초기화된 목록에 'a 동안 유효한 값 배열의 주소와 크기를 기록한다.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.ptr(),
                0,
                attribute as usize,
                values.as_ptr().cast(),
                size_of_val(values),
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for AttributeList<'_> {
    fn drop(&mut self) {
        // SAFETY: new에서 초기화에 성공한 목록만 존재하며 한 번만 해제한다.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plan §2-28: 표본 Host처럼 셋 모두 pipe로 받으면 HANDLE_LIST는 정확히 stdin 읽기 끝·stdout 쓰기 끝·stderr 쓰기
    /// 끝이고(상속 켬), Host 쪽 끝은 상속되지 않는다. pipe만 쓰고 프로세스·파일은 만들지 않는다.
    #[test]
    fn piped_std_ends_are_exactly_the_three_child_ends() {
        use windows_sys::Win32::Foundation::GetHandleInformation;
        let inheritable = |h: HANDLE| {
            let mut flags = 0;
            // SAFETY: 이 시험이 소유한 열린 핸들의 플래그만 읽는다.
            assert_ne!(unsafe { GetHandleInformation(h, &mut flags) }, 0);
            flags & HANDLE_FLAG_INHERIT != 0
        };
        let (mut host, child) = std_ends([true; 3]).unwrap();
        let list = handle_list(&child, &[]);
        let raw: Vec<HANDLE> = child.iter().map(|h| h.as_raw_handle()).collect();
        assert_eq!(list, raw);
        assert!(list.iter().all(|&h| inheritable(h)));
        for end in host.iter() {
            assert!(!inheritable(end.as_ref().unwrap().as_raw_handle()));
        }
        // 방향: Host stdin 끝에 쓴 것은 자식 stdin 끝에서, 자식 stdout·stderr 끝에 쓴 것은 Host 쪽 끝에서 읽힌다.
        let mut byte = [0u8; 1];
        host[0].as_mut().unwrap().write_all(b"i").unwrap();
        File::from(child[0].try_clone().unwrap())
            .read_exact(&mut byte)
            .unwrap();
        assert_eq!(&byte, b"i");
        for (i, b) in [(1, b"o"), (2, b"e")] {
            File::from(child[i].try_clone().unwrap())
                .write_all(b)
                .unwrap();
            host[i].as_mut().unwrap().read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b);
        }
    }

    /// plan §2-22 d: 일반 자식의 명령줄은 고정 인자를 MSVC 규칙대로 하나씩 넘긴다(경로의 공백·따옴표 포함).
    #[test]
    fn job_child_arguments_are_quoted_one_by_one() {
        let line = command_line(
            OsStr::new(r"C:\a b\codemode.exe"),
            &["conformance", "x y", "", r#"a"b\"#],
        );
        let text = String::from_utf16(&line[..line.len() - 1]).unwrap();
        assert_eq!(
            text,
            r#""C:\a b\codemode.exe" conformance "x y" "" "a\"b\\""#
        );
        assert_eq!(line.last(), Some(&0));
    }

    /// plan §2-25 b: launcher 환경은 SystemRoot 하나뿐이고 강등 표시가 없다.
    #[test]
    fn launcher_env_is_system_root_only_without_the_demotion_marker() {
        let env = String::from_utf16(&launcher_env(Path::new(r"C:\Windows"))).unwrap();
        assert_eq!(env, "SystemRoot=C:\\Windows\0\0");
        assert!(!env.contains(super::super::demote::MARKER));
    }

    /// plan §2-13: 합성 경로 marker가 든 SDK 상세는 진단 sink로만 가고 stderr 줄에는 나타나지 않는다.
    #[test]
    fn failure_detail_reaches_only_the_diagnostic_sink() {
        let marker = r"C:\Users\synthetic-marker-5b1e\denied\policy-path";
        let detail = format!("policy failure: cannot deny {marker}");
        for failure in [
            Failure::NotEnforceable,
            Failure::RequestBuild,
            Failure::Spawn,
            Failure::Streams,
            Failure::Wait,
        ] {
            let mut recorded = None;
            let line = report(failure, &detail, |d| {
                recorded = Some(d.to_owned());
                Ok(())
            });
            assert!(!line.contains(marker), "{failure:?}");
            assert_eq!(line, failure_line(failure));
            assert!(line.starts_with(ERROR_PREFIX) && line.matches('\n').count() == 1);
            assert_eq!(recorded.as_deref(), Some(detail.as_str()));
            // 실패한 기록은 줄을 바꾸지 않는다.
            let failed = report(failure, &detail, |_| Err(io::Error::other(marker)));
            assert_eq!(failed, line);
            // 이 줄은 denied-roots 줄로 해석되지 않는다.
            assert_eq!(parse_denied_line(line.trim_end().as_bytes()), None);
        }
    }

    /// 리뷰 e: 최상위 DACL 검사의 거부(capability SID 계산 실패 포함)는 PolicyNotEnforceable 종료 코드다.
    #[test]
    fn unenforceable_request_maps_to_policy_not_enforceable() {
        let refused = io::Error::new(
            io::ErrorKind::Unsupported,
            "capability SID cannot be derived",
        );
        assert_eq!(
            request_failure(&refused),
            (Failure::NotEnforceable, EXIT_NOT_ENFORCEABLE)
        );
        let other = io::Error::from_raw_os_error(5);
        assert_eq!(
            request_failure(&other),
            (Failure::RequestBuild, EXIT_SETUP_FAILED)
        );
    }

    /// plan §2-23 h·spec §5: SDK·PSEC의 정책 거부(경로 수 상한 포함)는 재시도 없이 PolicyNotEnforceable 종료 코드다.
    #[test]
    fn sdk_policy_refusals_map_to_policy_not_enforceable() {
        use mxc_sdk::v1::{Error, ErrorCode};
        let policy = Error::new(ErrorCode::PolicyValidation, "path count");
        assert_eq!(
            spawn_failure(&policy),
            (Failure::NotEnforceable, EXIT_NOT_ENFORCEABLE)
        );
        let mut disabled = Error::new(ErrorCode::BackendError, "launch failed");
        disabled.native_code = Some("0x800704EC".into());
        assert_eq!(
            spawn_failure(&disabled),
            (Failure::NotEnforceable, EXIT_NOT_ENFORCEABLE)
        );
        let other = Error::new(ErrorCode::BackendError, "launch failed");
        assert_eq!(spawn_failure(&other), (Failure::Spawn, 1));
    }

    /// plan §2-23 h: 새 launcher 인자는 목록 파일 SHA-256(소문자 hex 64자) 하나이고, denied-roots 줄에는 목록 항목이
    /// 아니라 문자 드라이브 루트만 싣는다.
    #[test]
    fn list_hash_argument_and_denied_roots_line() {
        assert!(is_sha256(&"a1".repeat(32)));
        for bad in [
            "",
            "A1".repeat(32).as_str(),
            "a1".repeat(31).as_str(),
            "g".repeat(64).as_str(),
        ] {
            assert!(!is_sha256(bad), "{bad}");
        }
        let denied = [
            r"C:\",
            r"D:\",
            r"C:\Windows\System32\drivers",
            r"D:\app\x.dll",
        ]
        .map(String::from);
        assert_eq!(denied_roots(&denied), [r"C:\", r"D:\"]);
    }

    #[test]
    fn diagnostic_file_lives_under_the_run_directory() {
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let path = diagnostic_path(Path::new(r"D:\repo"), &run);
        assert_eq!(
            path,
            Path::new(r"D:\repo\runs\0123456789abcdef0123456789abcdef\launcher-diagnostic.txt")
        );
    }

    #[test]
    fn denied_line_round_trips_and_rejects_other_shapes() {
        let roots = vec![r"C:\".to_owned(), r"E:\".to_owned()];
        let line = denied_line(&roots);
        assert!(line.ends_with('\n'));
        let body = line.trim_end_matches('\n').as_bytes();
        assert_eq!(parse_denied_line(body), Some(roots));
        for bad in [
            "codemode-launcher denied-roots ",
            r"codemode-launcher denied-roots C:\|",
            r"codemode-launcher denied-roots c:\",
            r"codemode-launcher denied-roots C:\x",
            r"codemode-launcher denied-roots \\server\share\",
            r"other C:\",
        ] {
            assert_eq!(parse_denied_line(bad.as_bytes()), None, "{bad}");
        }
        let long = format!("{DENIED_PREFIX}{}", vec![r"C:\"; 100].join("|"));
        assert_eq!(parse_denied_line(long.as_bytes()), None);
    }
}

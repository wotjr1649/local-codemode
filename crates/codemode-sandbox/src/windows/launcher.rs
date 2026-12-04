//! launcher(spec §1·§5·§6). Host 쪽은 외부 Job 안에 launcher를 만들고, launcher 쪽은 SDK로 Worker를 만든 뒤
//! stdin/stdout/stderr 바이트를 1:1로 중계한다. 프레임을 해석·변형하지 않으며 Worker보다 먼저 끝나지 않는다.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use mxc_sdk::v1::{SpawnOptions, WaitResult};
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    UpdateProcThreadAttribute,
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
    let root = |r: &str| {
        let b = r.as_bytes();
        b.len() == 3 && b[0].is_ascii_uppercase() && b[1] == b':' && b[2] == b'\\'
    };
    let roots: Vec<String> = roots.split('|').map(str::to_owned).collect();
    roots.iter().all(|r| root(r)).then_some(roots)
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
pub(super) fn start(outer: &Job, run_id: &RunId, readonly_test: bool) -> io::Result<Launcher> {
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
            format!("\" {MODE} {} {test}", run_id.as_str())
                .trim_end()
                .encode_utf16(),
        )
        .chain(Some(0))
        .collect();
    // 명시 최소 환경. shortcut: SDK가 SystemRoot 밖에 필요로 하는 값은 B-04에서 확인한다.
    let mut env: Vec<u16> = "SystemRoot="
        .encode_utf16()
        .chain(policy::windows_dir()?.as_os_str().encode_wide())
        .collect();
    env.extend([0, 0]);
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

/// launcher 진입점. 인자는 Host가 발급한 run ID와 file-canary 시험 표시뿐이며 고정 Worker와 고정 정책만 쓴다.
pub fn run(run_id: &str, readonly_test: bool) -> ExitCode {
    let Ok(run_id) = RunId::parse(run_id) else {
        return ExitCode::from(EXIT_SETUP_FAILED);
    };
    let mxc = super::mxc_facts();
    if !(mxc.psec_api_present && mxc.deny_paths) {
        return ExitCode::from(EXIT_NOT_ENFORCEABLE);
    }
    // 거부 목록·이미지와 그 디렉터리의 DACL 확인을 포함한다.
    let request = match policy::worker_request(&run_id, readonly_test) {
        Ok(request) => request,
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            return ExitCode::from(EXIT_NOT_ENFORCEABLE);
        }
        Err(_) => return ExitCode::from(EXIT_SETUP_FAILED),
    };
    // 중계보다 먼저, 실제로 거부한 루트를 Host에 한 줄로 알린다. Host는 이 줄이 probe 때와 다르면 Ready를 거부한다.
    let denied = request
        .filesystem
        .as_ref()
        .map_or(&[][..], |f| f.denied_paths.as_slice());
    let mut diag = io::stderr();
    if diag
        .write_all(denied_line(denied).as_bytes())
        .and_then(|()| diag.flush())
        .is_err()
    {
        return ExitCode::from(EXIT_SETUP_FAILED);
    }
    // 중계 스레드보다 먼저, 단일 스레드에서 SDK가 HANDLE_LIST로 pipe 3개만 상속시킨다.
    let Ok(mut worker) = mxc_sdk::v1::spawn(request, SpawnOptions::default()) else {
        return ExitCode::FAILURE;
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
        return ExitCode::FAILURE;
    };
    // Host stdin이 닫히면 Worker stdin도 닫는다. 이 스레드는 기다리지 않는다.
    thread::spawn(move || relay(input, to_worker));
    let out = thread::spawn(move || relay(from_worker, output));
    let err = thread::spawn(move || relay(worker_err, diag));
    let status = worker.wait();
    if !matches!(status, Ok(WaitResult::Exited(_))) {
        stop(&mut worker);
        return ExitCode::FAILURE;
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

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// 초기화된 attribute list. 값 슬라이스는 목록보다 오래 살아야 하므로 수명으로 묶는다.
struct AttributeList<'a> {
    buf: Vec<usize>,
    _values: PhantomData<&'a [HANDLE]>,
}

impl<'a> AttributeList<'a> {
    fn new(count: u32) -> io::Result<Self> {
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

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr().cast()
    }

    fn set(&mut self, attribute: u32, values: &'a [HANDLE]) -> io::Result<()> {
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

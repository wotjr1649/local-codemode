//! 실행 디렉터리 `<root>\runs\RUN_ID`의 Host 핸들과 Host 사망 잔존 정리(plan §2-24, spec §6).
//!
//! Host는 실행 디렉터리를 한 호출로 만들며 열어 `DELETE`·공유 `READ|WRITE|DELETE`로 지울 때까지 쥔다. 정리는 공유
//! 없는 `DELETE` 열기로 후보를 여므로 살아 있는 Host의 디렉터리에서는 실패하고, 제품 목록 파일 하나만 남은 죽은
//! Host의 디렉터리만 엄격한 확인 뒤 지운다. 그 밖의 것은 남겨 orphans()가 보고한다.
//! A stale directory may also hold the launcher's diagnostic file, alone or beside the list file (see [`remove_stale`]).
#![allow(unsafe_code)]

use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use codemode_protocol::RunId;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES,
    ERROR_SHARING_VIOLATION, ERROR_SUCCESS, INVALID_HANDLE_VALUE, LocalFree, OBJ_CASE_INSENSITIVE,
    RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    FILE_STREAM_INFO, FileAttributeTagInfo, FileBasicInfo, FileDispositionInfo,
    FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileIdBothDirectoryInfo,
    FileIdBothDirectoryRestartInfo, FileStandardInfo, FileStreamInfo, GetFileInformationByHandleEx,
    OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::check;
use super::launcher::DIAGNOSTIC_FILE;
use super::policy::DENY_LIST_FILE;

/// Host 실행 디렉터리 핸들의 접근. `DELETE`를 쥐므로 정리 쪽의 공유 없는 `DELETE` 열기가 실패한다.
pub const RUN_DIR_ACCESS: u32 = DELETE | SYNCHRONIZE;
/// Host 자신의 다른 열기(목록 파일·canary·경로 삭제)는 그대로 되도록 읽기·쓰기·삭제를 공유한다.
pub const RUN_DIR_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// 정리 쪽 후보 디렉터리·파일 열기. 판정과 삭제는 이 핸들로 한다.
const CLEAN_ACCESS: u32 = DELETE | READ_CONTROL | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
/// 공유 0: 다른 핸들(살아 있는 Host의 실행 디렉터리 핸들 포함)이 있으면 열리지 않는다.
const CLEAN_SHARE: u32 = 0;

/// Host가 만들며 연 실행 디렉터리. 지울 때까지 쥔다.
pub struct RunDir(OwnedHandle);

impl RunDir {
    /// 쥔 핸들로, 비어 있지 않으면 실패하는 처분을 걸고 닫는다. 재귀하지 않는다.
    pub fn remove(self) -> io::Result<()> {
        dispose(self.0)
    }
}

/// Creates and opens `<root>\runs\RUN_ID` in one call (`NtCreateFile` `FILE_CREATE`, `FILE_DIRECTORY_FILE`); AlreadyExists
/// when it exists. `runs` is opened by its own handle, checked not to be a reparse point, and the name is created relative to it.
pub fn create_run_dir(run_id: &RunId) -> io::Result<RunDir> {
    let runs = open_runs_dir()?;
    if reparse(&runs)? {
        return Err(redirected());
    }
    nt_open(
        &runs,
        run_id.as_str(),
        RUN_DIR_ACCESS,
        RUN_DIR_SHARE,
        FILE_CREATE,
        FILE_DIRECTORY_FILE,
    )
    .map(RunDir)
}

/// plan §2-29 b: 다른 볼륨 합성 폴더 `parent\RUN_ID`를 [`create_run_dir`]처럼 한 호출로 만들며 연다(지울 때까지 쥐므로
/// 다른 Host의 시작 정리가 지우지 못한다). parent를 reparse를 따라가지 않고 열어 reparse가 아님을 확인한다.
pub fn create_synthetic_dir(parent: &Path, run_id: &RunId) -> io::Result<RunDir> {
    let dir = open_dir_path(parent)?;
    if reparse(&dir)? {
        return Err(redirected());
    }
    nt_open(
        &dir,
        run_id.as_str(),
        RUN_DIR_ACCESS,
        RUN_DIR_SHARE,
        FILE_CREATE,
        FILE_DIRECTORY_FILE,
    )
    .map(RunDir)
}

/// plan §2-29 b·§2-24: 합성 폴더 상위마다(없으면 건너뜀, reparse면 오류 → blocked) 죽은 Host가 남긴 빈 `RUN_ID` 폴더를
/// 공유 없는 `DELETE` 열기로 지우고(살아 있는 Host가 쥔 폴더는 열리지 않는다), 이 호출이 무엇을 지웠을 때만 비게 된 상위도 지운다. canary가 남은
/// 폴더는 지우지 않고 orphans()가 보고한다. 지운 `RUN_ID`를 상위별로 돌려준다.
pub fn clean_stale_synthetic(parents: &[&Path]) -> io::Result<Vec<(usize, String)>> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let user = super::process::token_facts(unsafe { GetCurrentProcess() })?.user;
    let mut fs = NtRuns { user };
    let mut removed = Vec::new();
    for (i, parent) in parents.iter().enumerate() {
        let dir = match open_dir_path(parent) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            opened => opened?,
        };
        if reparse(&dir)? {
            return Err(redirected());
        }
        let gone = clean_empty(&mut fs, &dir)?;
        drop(dir);
        if !gone.is_empty() {
            let _ = remove_dir_if_empty(parent);
        }
        removed.extend(gone.into_iter().map(|id| (i, id)));
    }
    Ok(removed)
}

/// parent 안의 `RUN_ID` 이름 디렉터리 중 reparse가 아니고 비어 있는 것만 지운다. 열 수 없거나(사용 중) 지우지 못하면 남긴다.
fn clean_empty<F: RunsFs>(fs: &mut F, parent: &F::Handle) -> io::Result<Vec<String>> {
    let mut removed = Vec::new();
    for name in fs.list(parent)? {
        if RunId::parse(&name).is_err() {
            continue;
        }
        let Ok(dir) = fs.open(parent, &name, true) else {
            continue;
        };
        if fs.reparse(&dir)? || !fs.list(&dir)?.is_empty() {
            continue;
        }
        if fs.delete(dir).is_ok() {
            removed.push(name);
        }
    }
    Ok(removed)
}

/// path가 reparse가 아닌 빈 디렉터리면 공유 없는 `DELETE` 열기로 지운다. 지웠는가. 사용 중·비어 있지 않음은 false다.
pub fn remove_dir_if_empty(path: &Path) -> io::Result<bool> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL로 끝나는 경로만 넘기고 상속되지 않는 핸들을 받는다. 공유 0이라 다른 핸들이 있으면 실패한다.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            CLEAN_ACCESS | FILE_LIST_DIRECTORY,
            CLEAN_SHARE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Ok(false);
    }
    let dir = super::owned(raw)?;
    if reparse(&dir)? || !names(&dir)?.is_empty() {
        return Ok(false);
    }
    dispose(dir).map(|()| true)
}

/// 만든 핸들은 쥐고, readonly 시험 정책에서 이미 있으면(file-canary 준비가 만들어 쥐고 있다) None, 그 밖의 실패(P0의
/// 이미 있는 RUN_ID 포함)는 그대로 돌려준다. 실패하면 호출자는 어떤 Worker보다 먼저 거부한다.
pub(super) fn held<T>(created: io::Result<T>, readonly_test: bool) -> io::Result<Option<T>> {
    match created {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if readonly_test && e.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(e),
    }
}

/// The outcome of the start cleanup: the run directories it removed and the names it could not remove (an open, a
/// check read or a deletion that failed). A directory kept because it is not a stale shape is in neither list.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct StaleRuns {
    pub removed: Vec<String>,
    pub failed: Vec<String>,
}

/// Host 시작 때 죽은 Host가 남긴 실행 디렉터리를 정리하고 지운 RUN_ID와 지우지 못한 이름을 돌려준다(plan §2-24).
/// `<root>\runs`가 reparse이거나 열거하지 못하면 오류(→ blocked)다. 남긴 디렉터리는 orphans()가 찾는다.
pub fn clean_stale_runs() -> io::Result<StaleRuns> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let user = super::process::token_facts(unsafe { GetCurrentProcess() })?.user;
    clean(&mut NtRuns { user })
}

/// The cleanup of one run directory whose core and recorded processes have all ended: the same shape and content rules,
/// except that a single-container entry on the directory no longer keeps it. True when it was removed.
pub fn clean_ended_run(run_id: &RunId) -> io::Result<bool> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let user = super::process::token_facts(unsafe { GetCurrentProcess() })?.user;
    let mut fs = NtRuns { user };
    let Some(runs) = fs.open_runs()? else {
        return Ok(false);
    };
    if fs.reparse(&runs)? {
        return Err(redirected());
    }
    remove_stale(&mut fs, &runs, run_id.as_str(), true)
}

/// Opens the state root by its own handle and `runs` relative to it. The caller checks `runs` for a reparse point.
fn open_runs_dir() -> io::Result<OwnedHandle> {
    // No link check applies to the state root (K1); `runs` is opened without following a link and the caller checks it.
    let root = open_dir_path(&super::state_root().map_err(io::Error::other)?)?;
    nt_open(
        &root,
        "runs",
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        RUN_DIR_SHARE,
        FILE_OPEN,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
    )
}

fn redirected() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "run directory is redirected")
}

/// 한 항목의 판정 근거(디렉터리는 링크 수·소유자를 쓰지 않는다).
#[derive(Clone, Copy, Debug)]
struct Facts {
    links: u32,
    /// 기본 데이터 스트림 밖의 이름 있는 스트림이 있다.
    named_streams: bool,
    owner_is_host: bool,
    /// DACL에 `S-1-15-2-*`·`S-1-15-3-*` ACE가 있다.
    app_ace: bool,
    /// One of those is not the SID of a single container (a package group or a capability).
    shared_ace: bool,
}

/// 정리가 쓰는 파일 시스템 연산. 단위 검사는 프로세스·파일 없이 이 trait로 갈래를 본다.
trait RunsFs {
    type Handle;
    /// `<root>\runs`를 자기 핸들로 연다. 없으면 None.
    fn open_runs(&mut self) -> io::Result<Option<Self::Handle>>;
    fn reparse(&mut self, h: &Self::Handle) -> io::Result<bool>;
    /// 숨김·시스템을 포함한 모든 항목 이름(`.`·`..` 제외).
    fn list(&mut self, dir: &Self::Handle) -> io::Result<Vec<String>>;
    /// parent 기준 name을 `DELETE`·공유 0으로, reparse를 따라가지 않고 연다. 실패는 사용 중이거나 읽지 못함이다.
    fn open(&mut self, parent: &Self::Handle, name: &str, dir: bool) -> io::Result<Self::Handle>;
    fn facts(&mut self, h: &Self::Handle) -> io::Result<Facts>;
    /// 비어 있지 않은 디렉터리면 실패하는 처분으로 지우고 핸들을 닫는다.
    fn delete(&mut self, h: Self::Handle) -> io::Result<()>;
}

fn clean<F: RunsFs>(fs: &mut F) -> io::Result<StaleRuns> {
    let Some(runs) = fs.open_runs()? else {
        return Ok(StaleRuns::default());
    };
    clean_in(fs, &runs)
}

/// [`clean`] over an opened `runs` handle (the seam the real file-system tests use).
fn clean_in<F: RunsFs>(fs: &mut F, runs: &F::Handle) -> io::Result<StaleRuns> {
    if fs.reparse(runs)? {
        return Err(redirected());
    }
    let mut out = StaleRuns::default();
    for name in fs.list(runs)? {
        // (i) RUN_ID 형식과 대소문자까지 같은 이름만 후보다. 잠금 이름(`cleanup-uncertain*`)은 아니다.
        if RunId::parse(&name).is_err() {
            continue;
        }
        // An error is reported, not dropped: the directory stays and the caller lists it.
        match remove_stale(fs, runs, &name, false) {
            Ok(true) => out.removed.push(name),
            Ok(false) => {}
            Err(_) => out.failed.push(name),
        }
    }
    Ok(out)
}

/// (ii)–(vi)를 모두 만족하면 파일을 먼저 지우고 쥔 디렉터리 핸들로 디렉터리를 지운다. 하나라도 아니면 아무것도 지우지 않는다.
/// The entries must be exactly one of {list file}, {launcher diagnostic} or both, and every file passes the per-file checks
/// before the first deletion. The files go in the order of the owned run's drop (list file, then diagnostic), so a Host
/// that died between the two deletions leaves a shape this accepts.
fn remove_stale<F: RunsFs>(
    fs: &mut F,
    runs: &F::Handle,
    name: &str,
    ended: bool,
) -> io::Result<bool> {
    // A live Host holds its run directory, so this open without sharing fails with a sharing violation: the directory
    // is in use, not stale, and is neither removed nor a failure.
    let dir = match fs.open(runs, name, true) {
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => return Ok(false),
        opened => opened?,
    };
    if fs.reparse(&dir)? {
        return Ok(false);
    }
    let entries = fs.list(&dir)?;
    let files: Vec<&String> = [DENY_LIST_FILE, DIAGNOSTIC_FILE]
        .iter()
        .filter_map(|want| entries.iter().find(|e| e.eq_ignore_ascii_case(want)))
        .collect();
    if files.is_empty() || files.len() != entries.len() {
        return Ok(false);
    }
    let mut held = Vec::new();
    for entry in files {
        let file = fs.open(&dir, entry, false)?;
        if fs.reparse(&file)? {
            return Ok(false);
        }
        held.push(file);
    }
    let d = fs.facts(&dir)?;
    // The caller proved that every process of this run has ended, so the entry of its one container names nothing that
    // can use it.
    let entry = if ended { d.shared_ace } else { d.app_ace };
    if entry || d.named_streams {
        return Ok(false);
    }
    for file in &held {
        let f = fs.facts(file)?;
        if f.app_ace || f.named_streams || f.links != 1 || !f.owner_is_host {
            return Ok(false);
        }
    }
    for file in held {
        fs.delete(file)?;
    }
    // 확인 뒤 생긴 항목이 있으면 여기서 실패하고 디렉터리는 남는다.
    fs.delete(dir)?;
    Ok(true)
}

/// 앱 패키지 그룹·ALL RESTRICTED·AppContainer SID(`S-1-15-2-*`)와 capability SID(`S-1-15-3-*`).
fn app_sid(sid: &str) -> bool {
    let sid = sid.to_ascii_uppercase();
    sid.starts_with("S-1-15-2-") || sid.starts_with("S-1-15-3-")
}

struct NtRuns {
    /// Host 사용자 SID 문자열.
    user: String,
}

impl RunsFs for NtRuns {
    type Handle = OwnedHandle;

    fn open_runs(&mut self) -> io::Result<Option<OwnedHandle>> {
        match open_runs_dir() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            opened => opened.map(Some),
        }
    }

    fn reparse(&mut self, h: &OwnedHandle) -> io::Result<bool> {
        reparse(h)
    }

    fn list(&mut self, dir: &OwnedHandle) -> io::Result<Vec<String>> {
        names(dir)
    }

    fn open(&mut self, parent: &OwnedHandle, name: &str, dir: bool) -> io::Result<OwnedHandle> {
        let (access, kind) = if dir {
            (CLEAN_ACCESS | FILE_LIST_DIRECTORY, FILE_DIRECTORY_FILE)
        } else {
            (CLEAN_ACCESS, FILE_NON_DIRECTORY_FILE)
        };
        nt_open(
            parent,
            name,
            access,
            CLEAN_SHARE,
            FILE_OPEN,
            kind | FILE_OPEN_REPARSE_POINT,
        )
    }

    fn facts(&mut self, h: &OwnedHandle) -> io::Result<Facts> {
        let standard: FILE_STANDARD_INFO = info(h, FileStandardInfo)?;
        let (owner, app_ace, shared_ace) = security(h)?;
        Ok(Facts {
            links: standard.NumberOfLinks,
            named_streams: named_streams(h)?,
            owner_is_host: owner.eq_ignore_ascii_case(&self.user),
            app_ace,
            shared_ace,
        })
    }

    fn delete(&mut self, h: OwnedHandle) -> io::Result<()> {
        dispose(h)
    }
}

/// 디렉터리를 경로로 연다(reparse를 따라가지 않음, 공유 읽기·쓰기·삭제). 열거·상대 열기의 기준 핸들이다.
fn open_dir_path(path: &Path) -> io::Result<OwnedHandle> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL로 끝나는 경로만 넘기고 상속되지 않는 핸들을 받는다.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            RUN_DIR_SHARE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    super::owned(raw)
}

/// root 기준 한 이름(구분자 없음)을 `NtCreateFile`로 연다. 동기 I/O 핸들이다.
fn nt_open(
    root: &OwnedHandle,
    name: &str,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
) -> io::Result<OwnedHandle> {
    if name.is_empty() || name.contains(['\\', '/', ':']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name: Vec<u16> = name.encode_utf16().collect();
    let bytes =
        u16::try_from(name.len() * 2).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let unicode = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.as_raw_handle(),
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let (mut raw, mut status_block) = (null_mut(), IO_STATUS_BLOCK::default());
    // SAFETY: 호출 동안 살아 있는 지역 이름·속성·상태 블록과 유효한 기준 핸들만 넘긴다. EA는 없다.
    let status = unsafe {
        NtCreateFile(
            &mut raw,
            access,
            &attributes,
            &mut status_block,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: 상태 값을 Win32 오류 코드로 바꾸기만 한다.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    super::owned(raw)
}

fn info<T: Default>(h: &OwnedHandle, class: i32) -> io::Result<T> {
    let mut out = T::default();
    // SAFETY: class에 맞는 크기의 지역 출력 구조체만 넘긴다.
    check(unsafe {
        GetFileInformationByHandleEx(
            h.as_raw_handle(),
            class,
            (&raw mut out).cast(),
            size_of::<T>() as u32,
        )
    })?;
    Ok(out)
}

fn reparse(h: &OwnedHandle) -> io::Result<bool> {
    let attributes = reparse_attributes(
        info::<FILE_ATTRIBUTE_TAG_INFO>(h, FileAttributeTagInfo).map(|t| t.FileAttributes),
        || info::<FILE_BASIC_INFO>(h, FileBasicInfo).map(|b| b.FileAttributes),
    )?;
    Ok(attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// exFAT·FAT는 FileAttributeTagInfo를 ERROR_INVALID_PARAMETER(87)로 거절한다(plan §2-29 b 실측). 그때만 같은 속성
/// 비트(FILE_ATTRIBUTE_REPARSE_POINT 포함)를 담은 FileBasicInfo로 읽고, 다른 오류는 그대로 돌려준다.
fn reparse_attributes(
    tag: io::Result<u32>,
    basic: impl FnOnce() -> io::Result<u32>,
) -> io::Result<u32> {
    match tag {
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => basic(),
        other => other,
    }
}

/// 정보 버퍼(8바이트 정렬, 64 KiB).
fn buffer() -> Vec<u64> {
    vec![0; 8192]
}

fn names(dir: &OwnedHandle) -> io::Result<Vec<String>> {
    match list_names(
        dir,
        [FileIdBothDirectoryRestartInfo, FileIdBothDirectoryInfo],
        id_entry,
    ) {
        Err(e) if listing_fallback(e.raw_os_error()) => list_names(
            dir,
            [FileFullDirectoryRestartInfo, FileFullDirectoryInfo],
            full_entry,
        ),
        listed => listed,
    }
}

/// plan §2-29 b: exFAT 등 FileIdBothDirectoryInfo를 지원하지 않는 파일 시스템(ERROR_INVALID_PARAMETER·ERROR_INVALID_FUNCTION)은
/// FileFullDirectoryInfo로 다시 연다. 그 밖의 오류는 그대로 실패다.
fn listing_fallback(code: Option<i32>) -> bool {
    code == Some(ERROR_INVALID_PARAMETER as i32) || code == Some(ERROR_INVALID_FUNCTION as i32)
}

/// [restart, 다음] 정보 클래스로 dir의 이름(`.`·`..` 제외)을 처음부터 끝까지 읽는다. entry는 항목 포인터에서 (NextEntryOffset,
/// 이름)을 읽는다.
fn list_names(
    dir: &OwnedHandle,
    classes: [i32; 2],
    entry: unsafe fn(*const u8) -> (u32, String),
) -> io::Result<Vec<String>> {
    let mut buf = buffer();
    let mut names = Vec::new();
    let mut class = classes[0];
    loop {
        // SAFETY: 크기를 알려 준 지역 버퍼만 넘긴다.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                class,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
            )
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(names);
            }
            return Err(e);
        }
        class = classes[1];
        let base = buf.as_ptr().cast::<u8>();
        let mut at = 0usize;
        loop {
            // SAFETY: 성공한 호출이 버퍼 안에 8바이트 정렬 항목을 NextEntryOffset으로 이어 채웠고, entry는 그 클래스의
            // 구조체로 읽는다.
            let (next, name) = unsafe { entry(base.add(at)) };
            if name != "." && name != ".." {
                names.push(name);
            }
            if next == 0 {
                break;
            }
            at += next as usize;
        }
    }
}

/// # Safety
/// entry는 FileIdBothDirectoryInfo 호출이 채운 항목이고, 이름은 FileName에서 FileNameLength바이트다.
unsafe fn id_entry(entry: *const u8) -> (u32, String) {
    // SAFETY: 호출자가 보장한다.
    unsafe {
        let info = entry.cast::<FILE_ID_BOTH_DIR_INFO>();
        let name = std::slice::from_raw_parts(
            entry
                .add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName))
                .cast::<u16>(),
            (*info).FileNameLength as usize / 2,
        );
        ((*info).NextEntryOffset, String::from_utf16_lossy(name))
    }
}

/// # Safety
/// entry는 FileFullDirectoryInfo 호출이 채운 항목이고, 이름은 FileName에서 FileNameLength바이트다.
unsafe fn full_entry(entry: *const u8) -> (u32, String) {
    // SAFETY: 호출자가 보장한다.
    unsafe {
        let info = entry.cast::<FILE_FULL_DIR_INFO>();
        let name = std::slice::from_raw_parts(
            entry
                .add(offset_of!(FILE_FULL_DIR_INFO, FileName))
                .cast::<u16>(),
            (*info).FileNameLength as usize / 2,
        );
        ((*info).NextEntryOffset, String::from_utf16_lossy(name))
    }
}

/// 기본 데이터 스트림(`::$DATA`) 밖의 스트림이 있는가. 디렉터리에 스트림이 없으면 ERROR_HANDLE_EOF다. 버퍼를 넘치면 오류다.
fn named_streams(h: &OwnedHandle) -> io::Result<bool> {
    let mut buf = buffer();
    // SAFETY: 크기를 알려 준 지역 버퍼만 넘긴다.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            h.as_raw_handle(),
            FileStreamInfo,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
        )
    };
    if ok == 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
            return Ok(false);
        }
        return Err(e);
    }
    let base = buf.as_ptr().cast::<u8>();
    let mut at = 0usize;
    loop {
        // SAFETY: 성공한 호출이 버퍼 안에 항목을 NextEntryOffset으로 이어 채웠고, 이름은 StreamName에서
        // StreamNameLength바이트다.
        let (next, name) = unsafe {
            let entry = base.add(at);
            let info = entry.cast::<FILE_STREAM_INFO>();
            let name = std::slice::from_raw_parts(
                entry
                    .add(offset_of!(FILE_STREAM_INFO, StreamName))
                    .cast::<u16>(),
                (*info).StreamNameLength as usize / 2,
            );
            ((*info).NextEntryOffset, String::from_utf16_lossy(name))
        };
        if name != "::$DATA" {
            return Ok(true);
        }
        if next == 0 {
            return Ok(false);
        }
        at += next as usize;
    }
}

/// 핸들의 (소유자 SID, DACL에 [`app_sid`] ACE가 있는가). null DACL과 해석하지 못한 ACE는 오류다.
fn security(h: &OwnedHandle) -> io::Result<(String, bool, bool)> {
    let (mut owner, mut dacl, mut sd): (PSID, *mut ACL, PSECURITY_DESCRIPTOR) =
        (null_mut(), null_mut(), null_mut());
    // SAFETY: READ_CONTROL로 연 유효 핸들과 지역 출력 변수만 넘긴다. sd는 아래에서 LocalFree로 해제한다.
    let status = unsafe {
        GetSecurityInfo(
            h.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: owner·dacl은 sd 안을 가리키고 sd는 아래에서야 해제한다.
    let owner = super::process::sid_string(owner);
    // SAFETY: 위와 같다.
    let aces = unsafe { super::policy::acl_aces(dacl) };
    // SAFETY: GetSecurityInfo가 LocalAlloc으로 준 기술자를 한 번만 해제한다.
    unsafe { LocalFree(sd) };
    let aces = aces?;
    let app = |(_, sid, _): &(u32, String, u32)| app_sid(sid);
    let shared = aces
        .iter()
        .filter(|ace| app(ace))
        .any(|(_, sid, _)| !super::policy::single_container_sid(sid));
    Ok((owner?, aces.iter().any(app), shared))
}

/// 핸들에 삭제 처분(`FileDispositionInfo`)을 걸고 닫는다. 비어 있지 않은 디렉터리는 여기서 실패한다.
fn dispose(h: OwnedHandle) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: DELETE로 연 유효 핸들과 지역 구조체만 넘긴다.
    check(unsafe {
        SetFileInformationByHandle(
            h.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef";
    const DENY: &str = DENY_LIST_FILE;
    const DIAG: &str = DIAGNOSTIC_FILE;

    /// plan §2-29 b 실측(2026-12-09): exFAT F:에서 FileAttributeTagInfo가 87로 실패해 합성 폴더를 만들지 못하고 빈 상위도
    /// 남았다. 87일 때만 FileBasicInfo 속성으로 판단하며(reparse 비트는 그대로 거부), 다른 오류는 그대로 실패다.
    /// plan §2-29 b: exFAT에서 빈 폴더 확인(names)이 FileIdBothDirectoryInfo로 실패하면(87·1) FileFullDirectoryInfo로 다시
    /// 읽고, 다른 오류(접근 거부 등)나 성공은 그대로다.
    #[test]
    fn directory_listing_falls_back_only_on_unsupported_class() {
        assert!(listing_fallback(Some(ERROR_INVALID_PARAMETER as i32)));
        assert!(listing_fallback(Some(ERROR_INVALID_FUNCTION as i32)));
        for code in [None, Some(5), Some(ERROR_NO_MORE_FILES as i32), Some(2)] {
            assert!(!listing_fallback(code), "{code:?}");
        }
    }

    #[test]
    fn reparse_check_falls_back_to_basic_info_only_on_invalid_parameter() {
        let invalid = || Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32));
        let plain = 0x10;
        assert_eq!(reparse_attributes(invalid(), || Ok(plain)).unwrap(), plain);
        let link = plain | FILE_ATTRIBUTE_REPARSE_POINT;
        assert_eq!(reparse_attributes(invalid(), || Ok(link)).unwrap(), link);
        assert_eq!(
            reparse_attributes(Ok(link), || unreachable!()).unwrap(),
            link
        );
        let denied = || Err(io::Error::from_raw_os_error(5));
        assert_eq!(
            reparse_attributes(denied(), || Ok(plain))
                .unwrap_err()
                .raw_os_error(),
            Some(5)
        );
        assert!(reparse_attributes(invalid(), invalid).is_err());
    }

    #[derive(Clone)]
    struct Node {
        dir: bool,
        entries: Vec<String>,
        reparse: bool,
        busy: bool,
        facts: Facts,
    }

    fn node(dir: bool, entries: &[&str]) -> Node {
        Node {
            dir,
            entries: entries.iter().map(|e| e.to_string()).collect(),
            reparse: false,
            busy: false,
            facts: Facts {
                links: 1,
                named_streams: false,
                owner_is_host: true,
                app_ace: false,
                shared_ace: false,
            },
        }
    }

    /// 경로 문자열을 핸들로 쓰는 가짜 파일 시스템. 지운 순서와 열거한 디렉터리를 기록한다.
    struct Mock {
        run: String,
        nodes: BTreeMap<String, Node>,
        runs_reparse: bool,
        listed: Vec<String>,
        deleted: Vec<String>,
        /// 파일을 지운 뒤 실행 디렉터리에 생기는 항목(확인 뒤 생긴 파일).
        late: Option<String>,
    }

    impl Mock {
        /// `runs\name` 디렉터리 하나와 그 안의 보통 파일들.
        fn with(name: &str, entries: &[&str]) -> Self {
            let run = format!(r"runs\{name}");
            let mut nodes = BTreeMap::from([("runs".to_owned(), node(true, &[name]))]);
            for e in entries {
                nodes.insert(format!(r"{run}\{e}"), node(false, &[]));
            }
            nodes.insert(run.clone(), node(true, entries));
            Self {
                run,
                nodes,
                runs_reparse: false,
                listed: Vec::new(),
                deleted: Vec::new(),
                late: None,
            }
        }

        /// 실행 디렉터리("")나 그 안 항목(rel)을 고친다.
        fn edit(mut self, rel: &str, f: impl FnOnce(&mut Node)) -> Self {
            let path = if rel.is_empty() {
                self.run.clone()
            } else {
                format!(r"{}\{rel}", self.run)
            };
            f(self.nodes.get_mut(&path).expect("node"));
            self
        }
    }

    impl RunsFs for Mock {
        type Handle = String;

        fn open_runs(&mut self) -> io::Result<Option<String>> {
            Ok(Some("runs".to_owned()))
        }

        fn reparse(&mut self, h: &String) -> io::Result<bool> {
            Ok(if h == "runs" {
                self.runs_reparse
            } else {
                self.nodes[h].reparse
            })
        }

        fn list(&mut self, dir: &String) -> io::Result<Vec<String>> {
            self.listed.push(dir.clone());
            Ok(self.nodes[dir].entries.clone())
        }

        fn open(&mut self, parent: &String, name: &str, dir: bool) -> io::Result<String> {
            let path = format!(r"{parent}\{name}");
            match self.nodes.get(&path) {
                Some(n) if !n.busy && n.dir == dir => Ok(path),
                Some(n) if n.busy => {
                    Err(io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION as i32))
                }
                _ => Err(io::ErrorKind::PermissionDenied.into()),
            }
        }

        fn facts(&mut self, h: &String) -> io::Result<Facts> {
            Ok(self.nodes[h].facts)
        }

        fn delete(&mut self, h: String) -> io::Result<()> {
            if !self.nodes[&h].entries.is_empty() {
                return Err(io::ErrorKind::DirectoryNotEmpty.into());
            }
            self.nodes.remove(&h);
            let (parent, leaf) = h.rsplit_once('\\').expect("parent");
            let parent = self.nodes.get_mut(parent).expect("parent node");
            parent.entries.retain(|e| e != leaf);
            parent.entries.extend(self.late.take());
            self.deleted.push(h);
            Ok(())
        }
    }

    /// plan §2-24: Host 핸들은 DELETE를 쥐고 읽기·쓰기·삭제를 공유한다. 정리 쪽 열기는 DELETE를 요구하고 아무것도
    /// 공유하지 않으므로 살아 있는 Host(자기 실행 디렉터리 포함)의 디렉터리에서 실패한다. 핸들을 얻지 못하면 오류이고
    /// 호출자는 어떤 Worker보다 먼저 거부한다.
    #[test]
    fn run_dir_handle_holds_delete_shares_all_and_a_failed_create_refuses() {
        assert_ne!(RUN_DIR_ACCESS & DELETE, 0);
        assert_eq!(
            RUN_DIR_SHARE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        );
        assert_ne!(CLEAN_ACCESS & DELETE, 0);
        assert_eq!(CLEAN_SHARE, 0);
        let exists = || Err::<(), _>(io::ErrorKind::AlreadyExists.into());
        for readonly_test in [false, true] {
            let denied = Err::<(), _>(io::ErrorKind::PermissionDenied.into());
            assert!(held(denied, readonly_test).is_err());
            assert!(matches!(held(Ok(()), readonly_test), Ok(Some(()))));
        }
        // 이미 있는 RUN_ID 디렉터리는 readonly 시험 정책(file-canary가 만들어 쥔다)에서만 받고 P0 등은 거부한다.
        assert!(matches!(held(exists(), true), Ok(None)));
        assert!(held(exists(), false).is_err());
    }

    fn outcome(removed: &[&str], failed: &[&str]) -> StaleRuns {
        let owned = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        StaleRuns {
            removed: owned(removed),
            failed: owned(failed),
        }
    }

    /// 모두 만족하면 파일을 먼저, 그다음 디렉터리를 지우고 보고한다. 파일 이름은 대소문자를 무시한다. S7: the shapes are
    /// {list file}, {diagnostic} and both, and both go in the order of the owned run's drop (list file, then diagnostic).
    #[test]
    fn a_stale_run_dir_is_removed_file_first_and_reported() {
        let shapes: [&[&str]; 5] = [
            &[DENY],
            &["DENY-LIST.TXT"],
            &[DIAG],
            &["Launcher-Diagnostic.TXT"],
            &[DIAG, DENY],
        ];
        for entries in shapes {
            let mut fs = Mock::with(ID, entries);
            assert_eq!(clean(&mut fs).unwrap(), outcome(&[ID], &[]), "{entries:?}");
            let mut want: Vec<String> = entries.iter().map(|e| format!(r"runs\{ID}\{e}")).collect();
            want.sort_by_key(|p| !p.to_ascii_lowercase().ends_with("deny-list.txt"));
            want.push(format!(r"runs\{ID}"));
            assert_eq!(fs.deleted, want, "{entries:?}");
        }
    }

    /// (i)–(vi) 갈래마다 아무것도 지우지 않고 디렉터리를 남긴다(orphans()가 찾는다).
    #[test]
    fn stale_run_dirs_failing_any_condition_are_kept() {
        let upper = ID.to_ascii_uppercase();
        let base = || Mock::with(ID, &[DENY]);
        let diag = || Mock::with(ID, &[DIAG]);
        let both = || Mock::with(ID, &[DENY, DIAG]);
        // The last column: the candidate could not be opened or read, so it is listed as failed, not silently dropped.
        let cases = [
            ("RUN_ID case", Mock::with(&upper, &[DENY]), false),
            (
                "cleanup latch",
                Mock::with("cleanup-uncertain", &[DENY]),
                false,
            ),
            (
                "sample latch",
                Mock::with("cleanup-uncertain.lf-ctl-1", &[DENY]),
                false,
            ),
            ("other name", Mock::with("not-a-run", &[DENY]), false),
            ("dir in use", base().edit("", |n| n.busy = true), false),
            ("file in use", base().edit(DENY, |n| n.busy = true), true),
            (
                "diagnostic dir in use",
                diag().edit("", |n| n.busy = true),
                false,
            ),
            (
                "diagnostic in use",
                diag().edit(DIAG, |n| n.busy = true),
                true,
            ),
            (
                "second file in use",
                both().edit(DIAG, |n| n.busy = true),
                true,
            ),
            (
                "hidden entry",
                Mock::with(ID, &[DENY, "desktop.ini"]),
                false,
            ),
            (
                "hidden entry beside the diagnostic",
                Mock::with(ID, &[DIAG, "desktop.ini"]),
                false,
            ),
            (
                "third entry",
                Mock::with(ID, &[DENY, DIAG, "desktop.ini"]),
                false,
            ),
            ("empty", Mock::with(ID, &[]), false),
            ("other name", Mock::with(ID, &["other.txt"]), false),
            ("list is a dir", base().edit(DENY, |n| n.dir = true), true),
            (
                "diagnostic is a dir",
                diag().edit(DIAG, |n| n.dir = true),
                true,
            ),
            (
                "dir ACE",
                base().edit("", |n| n.facts.app_ace = true),
                false,
            ),
            (
                "file ACE",
                base().edit(DENY, |n| n.facts.app_ace = true),
                false,
            ),
            (
                "diagnostic ACE",
                both().edit(DIAG, |n| n.facts.app_ace = true),
                false,
            ),
            ("dir reparse", base().edit("", |n| n.reparse = true), false),
            (
                "file reparse",
                base().edit(DENY, |n| n.reparse = true),
                false,
            ),
            (
                "diagnostic reparse",
                both().edit(DIAG, |n| n.reparse = true),
                false,
            ),
            ("two links", base().edit(DENY, |n| n.facts.links = 2), false),
            (
                "diagnostic two links",
                both().edit(DIAG, |n| n.facts.links = 2),
                false,
            ),
            (
                "file stream",
                base().edit(DENY, |n| n.facts.named_streams = true),
                false,
            ),
            (
                "diagnostic stream",
                diag().edit(DIAG, |n| n.facts.named_streams = true),
                false,
            ),
            (
                "dir stream",
                base().edit("", |n| n.facts.named_streams = true),
                false,
            ),
            (
                "other owner",
                base().edit(DENY, |n| n.facts.owner_is_host = false),
                false,
            ),
            (
                "diagnostic other owner",
                both().edit(DIAG, |n| n.facts.owner_is_host = false),
                false,
            ),
        ];
        for (why, mut fs, failed) in cases {
            let want = if failed {
                outcome(&[], &[ID])
            } else {
                StaleRuns::default()
            };
            assert_eq!(clean(&mut fs).unwrap(), want, "{why}");
            // Every check runs before the first deletion, so a refused second file leaves the first one too.
            assert!(fs.deleted.is_empty(), "{why}");
            assert!(fs.nodes.contains_key(&fs.run), "{why}");
        }
        assert!(app_sid("S-1-15-3-1024-1"));
        assert!(app_sid("s-1-15-2-1"));
        assert!(!app_sid("S-1-5-18"));
        assert!(!app_sid("S-1-15-21"));
    }

    /// plan §2-29 b: 합성 폴더 상위의 정리는 RUN_ID 이름의 빈 폴더만 지운다. canary가 남았거나 사용 중이거나 reparse거나
    /// 이름이 RUN_ID가 아니면 남긴다(orphans()가 찾는다).
    #[test]
    fn synthetic_cleanup_removes_only_empty_run_id_dirs() {
        let parent = "runs".to_owned();
        let mut fs = Mock::with(ID, &[]);
        assert_eq!(clean_empty(&mut fs, &parent).unwrap(), [ID]);
        assert_eq!(fs.deleted, [format!(r"runs\{ID}")]);
        let upper = ID.to_ascii_uppercase();
        let cases = [
            ("canary left", Mock::with(ID, &["canary.txt"])),
            ("granted left", Mock::with(ID, &["granted.txt"])),
            ("in use", Mock::with(ID, &[]).edit("", |n| n.busy = true)),
            (
                "reparse",
                Mock::with(ID, &[]).edit("", |n| n.reparse = true),
            ),
            ("not a run id", Mock::with("other", &[])),
            ("RUN_ID case", Mock::with(&upper, &[])),
        ];
        for (why, mut fs) in cases {
            assert!(clean_empty(&mut fs, &parent).unwrap().is_empty(), "{why}");
            assert!(fs.deleted.is_empty(), "{why}");
        }
    }

    /// `<root>\runs`가 reparse면 열거하지 않고 오류(→ blocked)다.
    #[test]
    fn a_reparse_runs_dir_is_not_enumerated() {
        let mut fs = Mock::with(ID, &[DENY]);
        fs.runs_reparse = true;
        assert!(clean(&mut fs).is_err());
        assert!(fs.listed.is_empty());
        assert!(fs.deleted.is_empty());
    }

    /// A file created after the checks makes the directory deletion fail: the directory stays, is listed as failed and is not
    /// reported as removed. Nothing recurses.
    #[test]
    fn a_file_created_after_the_checks_keeps_the_directory() {
        let mut fs = Mock::with(ID, &[DENY]);
        fs.late = Some("late.txt".to_owned());
        assert_eq!(clean(&mut fs).unwrap(), outcome(&[], &[ID]));
        assert_eq!(fs.deleted, [format!(r"runs\{ID}\{DENY}")]);
        assert_eq!(fs.nodes[&fs.run].entries, ["late.txt"]);
    }

    /// A directory of its own under the temp directory (never the state root), removed with its content at the end.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            let id = crate::windows::new_run_id().expect("run id");
            let path = std::env::temp_dir().join(format!("codemode-runs-test-{}", id.as_str()));
            std::fs::create_dir_all(path.join("runs")).expect("scratch");
            Self(path)
        }

        fn runs(&self) -> std::path::PathBuf {
            self.0.join("runs")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn real_fs() -> NtRuns {
        // SAFETY: the current process pseudo handle needs no closing.
        let user = crate::windows::process::token_facts(unsafe { GetCurrentProcess() })
            .expect("token")
            .user;
        NtRuns { user }
    }

    /// Makes the user the owner of the files this process creates, as for a real Host. An elevated process, such as a CI
    /// runner, gives them to the Administrators group instead.
    fn own_new_files() {
        use crate::windows::process::token_info;
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Security::{
            SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
            TokenOwner, TokenUser,
        };
        use windows_sys::Win32::System::Threading::OpenProcessToken;
        let mut raw = null_mut();
        let access = TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
        // SAFETY: the current process pseudo handle needs no closing, and the out pointer is a live local.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut raw) }).unwrap();
        // SAFETY: the call succeeded, so this is the only owner of the handle.
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let user = token_info(token.as_raw_handle(), TokenUser).unwrap();
        let owner = TOKEN_OWNER {
            // SAFETY: the aligned buffer was filled for TokenUser.
            Owner: unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid },
        };
        // SAFETY: the structure has the stated size, and the SID it points to lives in `user` for the whole call.
        check(unsafe {
            SetTokenInformation(
                token.as_raw_handle(),
                TokenOwner,
                (&raw const owner).cast(),
                size_of::<TOKEN_OWNER>() as u32,
            )
        })
        .unwrap();
    }

    /// The real handle-based cleanup on a test directory: the three stale shapes are removed with the files the drop sequence
    /// leaves; anything else is kept; a directory held by a live Host or a file held open is listed as failed.
    #[test]
    fn the_real_cleanup_removes_the_three_shapes_and_lists_what_it_cannot() {
        use std::fs;
        use std::os::windows::fs::OpenOptionsExt;
        own_new_files();
        let scratch = Scratch::new();
        let runs = scratch.runs();
        let id = |n: u8| format!("{n:032x}");
        let make = |n: u8, files: &[&str]| {
            let dir = runs.join(id(n));
            fs::create_dir(&dir).unwrap();
            for file in files {
                fs::write(dir.join(file), b"x\n").unwrap();
            }
            dir
        };
        for (n, files) in [(1, &[DENY][..]), (2, &[DIAG]), (3, &[DENY, DIAG])] {
            make(n, files);
        }
        let other = make(4, &[DENY, "other.txt"]);
        let empty = make(5, &[]);
        let handle = open_dir_path(&runs).unwrap();
        let mut fs_ = real_fs();
        let done = clean_in(&mut fs_, &handle).unwrap();
        assert_eq!(done, outcome(&[&id(1), &id(2), &id(3)], &[]));
        assert!(other.join(DENY).exists() && other.join("other.txt").exists());
        assert!(empty.exists());
        for n in 1..=3 {
            assert!(!runs.join(id(n)).exists(), "{n}");
        }

        // A live Host holds its run directory handle; a file held open without delete sharing cannot be opened.
        let held = create_synthetic_dir(&runs, &RunId::parse(&id(6)).unwrap()).unwrap();
        fs::write(runs.join(id(6)).join(DENY), b"x\n").unwrap();
        let busy = make(7, &[DIAG]);
        let hold = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(busy.join(DIAG))
            .unwrap();
        let done = clean_in(&mut fs_, &handle).unwrap();
        // The held directory is in use, not stale: neither removed nor failed.
        assert_eq!(done, outcome(&[], &[&id(7)]));
        assert!(runs.join(id(6)).join(DENY).exists() && busy.join(DIAG).exists());
        drop((held, hold));
        let done = clean_in(&mut fs_, &handle).unwrap();
        assert_eq!(done, outcome(&[&id(6), &id(7)], &[]));
        drop(handle);
    }

    /// S9: the cleanup of an ended run removes its directory although the entry of its one container is still on it; a
    /// package group or capability entry, a file entry and the other content rules keep it as before.
    #[test]
    fn an_ended_run_directory_is_not_kept_by_its_own_container_entry() {
        let container = |n: &mut Node| n.facts.app_ace = true;
        let shared = |n: &mut Node| {
            n.facts.app_ace = true;
            n.facts.shared_ace = true;
        };
        let base = || Mock::with(ID, &[DENY]);
        let removed = |mut fs: Mock, ended: bool| {
            remove_stale(&mut fs, &"runs".to_owned(), ID, ended).unwrap()
        };
        assert!(!removed(base().edit("", container), false));
        assert!(removed(base().edit("", container), true));
        assert!(!removed(base().edit("", shared), true));
        assert!(!removed(base().edit(DENY, container), true));
        assert!(!removed(
            Mock::with(ID, &[DENY, "other.txt"]).edit("", container),
            true
        ));
    }
}

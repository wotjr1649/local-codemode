//! 실행 디렉터리 `.local\runs\RUN_ID`의 Host 핸들과 Host 사망 잔존 정리(plan §2-24, spec §6).
//!
//! Host는 실행 디렉터리를 한 호출로 만들며 열어 `DELETE`·공유 `READ|WRITE|DELETE`로 지울 때까지 쥔다. 정리는 공유
//! 없는 `DELETE` 열기로 후보를 여므로 살아 있는 Host의 디렉터리에서는 실패하고, 제품 목록 파일 하나만 남은 죽은
//! Host의 디렉터리만 엄격한 확인 뒤 지운다. 그 밖의 것은 남겨 orphans()가 보고한다.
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
    ERROR_HANDLE_EOF, ERROR_NO_MORE_FILES, ERROR_SUCCESS, INVALID_HANDLE_VALUE, LocalFree,
    OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_STREAM_INFO,
    FileAttributeTagInfo, FileDispositionInfo, FileIdBothDirectoryInfo,
    FileIdBothDirectoryRestartInfo, FileStandardInfo, FileStreamInfo, GetFileInformationByHandleEx,
    OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::check;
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

/// `.local\runs\RUN_ID`를 한 호출(`NtCreateFile` `FILE_CREATE`·`FILE_DIRECTORY_FILE`)로 만들며 연다. 이미 있으면
/// AlreadyExists다. `.local\runs`는 자기 핸들로 열어 reparse가 아님을 확인하고 그 핸들 기준 이름으로 만든다.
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

/// 만든 핸들은 쥐고, readonly 시험 정책에서 이미 있으면(file-canary 준비가 만들어 쥐고 있다) None, 그 밖의 실패(P0의
/// 이미 있는 RUN_ID 포함)는 그대로 돌려준다. 실패하면 호출자는 어떤 Worker보다 먼저 거부한다.
pub(super) fn held<T>(created: io::Result<T>, readonly_test: bool) -> io::Result<Option<T>> {
    match created {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if readonly_test && e.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(e),
    }
}

/// Host 시작 때 죽은 Host가 남긴 실행 디렉터리를 정리하고 지운 RUN_ID를 돌려준다(plan §2-24). `.local`·`.local\runs`가
/// reparse이거나 열거하지 못하면 오류(→ blocked)다. 남긴 디렉터리는 orphans()가 찾는다.
pub fn clean_stale_runs() -> io::Result<Vec<String>> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let user = super::process::token_facts(unsafe { GetCurrentProcess() })?.user;
    clean(&mut NtRuns { user })
}

/// `.local`을 자기 핸들로(reparse를 따라가지 않고) 열어 reparse가 아님을 확인하고, `runs`를 그 핸들 기준으로 연다.
/// `runs`의 reparse 확인은 호출자가 이 핸들로 한다.
fn open_runs_dir() -> io::Result<OwnedHandle> {
    let root = super::gate::repo_root().map_err(io::Error::other)?;
    let local = open_dir_path(&root.join(".local"))?;
    if reparse(&local)? {
        return Err(redirected());
    }
    nt_open(
        &local,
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
}

/// 정리가 쓰는 파일 시스템 연산. 단위 검사는 프로세스·파일 없이 이 trait로 갈래를 본다.
trait RunsFs {
    type Handle;
    /// `.local\runs`를 자기 핸들로 연다. 없으면 None.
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

fn clean<F: RunsFs>(fs: &mut F) -> io::Result<Vec<String>> {
    let Some(runs) = fs.open_runs()? else {
        return Ok(Vec::new());
    };
    if fs.reparse(&runs)? {
        return Err(redirected());
    }
    let mut removed = Vec::new();
    for name in fs.list(&runs)? {
        // (i) RUN_ID 형식과 대소문자까지 같은 이름만 후보다. 잠금 이름(`cleanup-uncertain*`·`stale-gate-row`)은 아니다.
        if RunId::parse(&name).is_ok() && remove_stale(fs, &runs, &name).unwrap_or(false) {
            removed.push(name);
        }
    }
    Ok(removed)
}

/// (ii)–(vi)를 모두 만족하면 파일을 먼저 지우고 쥔 디렉터리 핸들로 디렉터리를 지운다. 하나라도 아니면 아무것도 지우지 않는다.
fn remove_stale<F: RunsFs>(fs: &mut F, runs: &F::Handle, name: &str) -> io::Result<bool> {
    let dir = fs.open(runs, name, true)?;
    if fs.reparse(&dir)? {
        return Ok(false);
    }
    let entries = fs.list(&dir)?;
    let [entry] = entries.as_slice() else {
        return Ok(false);
    };
    if !entry.eq_ignore_ascii_case(DENY_LIST_FILE) {
        return Ok(false);
    }
    let file = fs.open(&dir, entry, false)?;
    if fs.reparse(&file)? {
        return Ok(false);
    }
    let (d, f) = (fs.facts(&dir)?, fs.facts(&file)?);
    if d.app_ace || f.app_ace || d.named_streams || f.named_streams {
        return Ok(false);
    }
    if f.links != 1 || !f.owner_is_host {
        return Ok(false);
    }
    fs.delete(file)?;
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
        let (owner, app_ace) = security(h)?;
        Ok(Facts {
            links: standard.NumberOfLinks,
            named_streams: named_streams(h)?,
            owner_is_host: owner.eq_ignore_ascii_case(&self.user),
            app_ace,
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
    let tag: FILE_ATTRIBUTE_TAG_INFO = info(h, FileAttributeTagInfo)?;
    Ok(tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// 정보 버퍼(8바이트 정렬, 64 KiB).
fn buffer() -> Vec<u64> {
    vec![0; 8192]
}

fn names(dir: &OwnedHandle) -> io::Result<Vec<String>> {
    let mut buf = buffer();
    let mut names = Vec::new();
    let mut class = FileIdBothDirectoryRestartInfo;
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
        class = FileIdBothDirectoryInfo;
        let base = buf.as_ptr().cast::<u8>();
        let mut at = 0usize;
        loop {
            // SAFETY: 성공한 호출이 버퍼 안에 8바이트 정렬 항목을 NextEntryOffset으로 이어 채웠고, 이름은 FileName에서
            // FileNameLength바이트다.
            let (next, name) = unsafe {
                let entry = base.add(at);
                let info = entry.cast::<FILE_ID_BOTH_DIR_INFO>();
                let name = std::slice::from_raw_parts(
                    entry
                        .add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName))
                        .cast::<u16>(),
                    (*info).FileNameLength as usize / 2,
                );
                ((*info).NextEntryOffset, String::from_utf16_lossy(name))
            };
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
fn security(h: &OwnedHandle) -> io::Result<(String, bool)> {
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
    Ok((owner?, aces?.iter().any(|(_, sid, _)| app_sid(sid))))
}

/// 핸들에 삭제 처분(`FileDispositionInfo`)을 걸고 닫는다. 비어 있지 않은 디렉터리는 여기서 실패한다.
fn dispose(h: OwnedHandle) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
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

    /// 모두 만족하면 파일을 먼저, 그다음 디렉터리를 지우고 보고한다. 목록 파일 이름은 대소문자를 무시한다.
    #[test]
    fn a_stale_run_dir_is_removed_file_first_and_reported() {
        for entry in [DENY, "DENY-LIST.TXT"] {
            let mut fs = Mock::with(ID, &[entry]);
            assert_eq!(clean(&mut fs).unwrap(), [ID]);
            assert_eq!(
                fs.deleted,
                [format!(r"runs\{ID}\{entry}"), format!(r"runs\{ID}")]
            );
        }
    }

    /// (i)–(vi) 갈래마다 아무것도 지우지 않고 디렉터리를 남긴다(orphans()가 찾는다).
    #[test]
    fn stale_run_dirs_failing_any_condition_are_kept() {
        let upper = ID.to_ascii_uppercase();
        let base = || Mock::with(ID, &[DENY]);
        let cases = [
            ("RUN_ID case", Mock::with(&upper, &[DENY])),
            ("cleanup latch", Mock::with("cleanup-uncertain", &[DENY])),
            (
                "sample latch",
                Mock::with("cleanup-uncertain.lf-ctl-1", &[DENY]),
            ),
            ("stale latch", Mock::with("stale-gate-row", &[DENY])),
            ("dir in use", base().edit("", |n| n.busy = true)),
            ("file in use", base().edit(DENY, |n| n.busy = true)),
            ("hidden entry", Mock::with(ID, &[DENY, "desktop.ini"])),
            ("empty", Mock::with(ID, &[])),
            ("other name", Mock::with(ID, &["other.txt"])),
            ("list is a dir", base().edit(DENY, |n| n.dir = true)),
            ("dir ACE", base().edit("", |n| n.facts.app_ace = true)),
            ("file ACE", base().edit(DENY, |n| n.facts.app_ace = true)),
            ("dir reparse", base().edit("", |n| n.reparse = true)),
            ("file reparse", base().edit(DENY, |n| n.reparse = true)),
            ("two links", base().edit(DENY, |n| n.facts.links = 2)),
            (
                "file stream",
                base().edit(DENY, |n| n.facts.named_streams = true),
            ),
            (
                "dir stream",
                base().edit("", |n| n.facts.named_streams = true),
            ),
            (
                "other owner",
                base().edit(DENY, |n| n.facts.owner_is_host = false),
            ),
        ];
        for (why, mut fs) in cases {
            assert!(clean(&mut fs).unwrap().is_empty(), "{why}");
            assert!(fs.deleted.is_empty(), "{why}");
            assert!(fs.nodes.contains_key(&fs.run), "{why}");
        }
        assert!(app_sid("S-1-15-3-1024-1"));
        assert!(app_sid("s-1-15-2-1"));
        assert!(!app_sid("S-1-5-18"));
        assert!(!app_sid("S-1-15-21"));
    }

    /// `.local\runs`가 reparse면 열거하지 않고 오류(→ blocked)다.
    #[test]
    fn a_reparse_runs_dir_is_not_enumerated() {
        let mut fs = Mock::with(ID, &[DENY]);
        fs.runs_reparse = true;
        assert!(clean(&mut fs).is_err());
        assert!(fs.listed.is_empty());
        assert!(fs.deleted.is_empty());
    }

    /// 확인 뒤 생긴 파일이 있으면 비어 있지 않아 디렉터리 삭제가 실패하고 디렉터리가 남으며 보고하지 않는다. 재귀하지 않는다.
    #[test]
    fn a_file_created_after_the_checks_keeps_the_directory() {
        let mut fs = Mock::with(ID, &[DENY]);
        fs.late = Some("late.txt".to_owned());
        assert!(clean(&mut fs).unwrap().is_empty());
        assert_eq!(fs.deleted, [format!(r"runs\{ID}\{DENY}")]);
        assert_eq!(fs.nodes[&fs.run].entries, ["late.txt"]);
    }
}

//! Worker PSEC 요청(spec §4, D-2). 실행마다 고정 볼륨 루트를 모두 거부하고 Worker 이미지 디렉터리와
//! 로딩 경로만 읽기 전용으로 다시 연다. 프로세스 컨테이너만, capability 없음, 네트워크 전면 거부.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};

use mxc_sdk::v1::configs::ProcessContainerConfig;
use mxc_sdk::v1::{
    ContainerRequest, Containment, FilesystemPolicy, NetworkAction, NetworkEgressPolicy,
    NetworkIngressPolicy, NetworkPolicy, UiPolicy,
};
use windows_sys::Win32::Foundation::{
    ERROR_SUCCESS, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, GetLogicalDriveStringsW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, IO_REPARSE_TAG_MOUNT_POINT,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::check;
use codemode_protocol::{READONLY_TEST_DIR, RunId};

pub const WORKER_IMAGE: &str = "codemode-worker.exe";

/// ALL APPLICATION PACKAGES, ALL RESTRICTED APPLICATION PACKAGES.
const APP_PACKAGES: [&str; 2] = ["S-1-15-2-1", "S-1-15-2-2"];

/// 쓰기·추가·EA/속성 쓰기·하위 삭제·삭제·WRITE_DAC·WRITE_OWNER·GENERIC_ALL·GENERIC_WRITE.
const MODIFY_RIGHTS: u32 =
    0x2 | 0x4 | 0x10 | 0x40 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000 | 0x4000_0000;

/// 현재 실행 파일 옆의 고정 Worker 이미지(절대 경로).
pub fn worker_image() -> io::Result<PathBuf> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let own = super::process::image_path(unsafe { GetCurrentProcess() })?;
    Ok(own.with_file_name(WORKER_IMAGE))
}

/// 호출 시점의 OS 상태로 요청을 만든다. 조립할 수 없거나 다시 여는 이미지 디렉터리를 앱 패키지가 바꿀 수
/// 있으면 거부한다(D-2, D-3). readonly_test는 file-canary 시험 정책에서만 참이다(spec §4).
/// 정책상 강제할 수 없는 거부는 ErrorKind::Unsupported, 그 밖의 오류는 준비 실패다.
pub fn worker_request(run_id: &RunId, readonly_test: bool) -> io::Result<ContainerRequest> {
    let image = worker_image()?;
    let test = readonly_test
        .then(|| readonly_test_dir(run_id))
        .transpose()?;
    let test_str = match &test {
        Some(dir) => Some(
            dir.to_str()
                .ok_or_else(|| refuse("test path is not UTF-8"))?,
        ),
        None => None,
    };
    let request = request(&image, &windows_dir()?, volume_roots()?, run_id, test_str)
        .ok_or_else(|| refuse("worker request cannot be built"))?;
    // 다시 연 모든 경로(이미지 디렉터리·System32 등)와 Worker 이미지 파일의 최상위 DACL을 실행마다 본다(spec §4).
    // 하위 트리는 관문 때 subtree_dacl_scan으로 한 번 본다.
    let reopened = request.filesystem.iter().flat_map(|f| &f.readonly_paths);
    let paths = reopened.map(Path::new).chain([image.as_path()]);
    reopened_dacls_ok(
        paths,
        test.as_deref(),
        super::process::agentic_capability_sid(),
        dacl_aces,
    )?;
    Ok(request)
}

/// 최상위 DACL 검사(spec §5): 앱 패키지 그룹이나 §3 capability SID가 바꿀 수 있는 경로가 있으면 거부다. capability
/// SID를 계산하지 못하면 이 검사를 할 수 없으므로 정책상 강제할 수 없다(Unsupported → PolicyNotEnforceable).
fn reopened_dacls_ok<'a>(
    paths: impl Iterator<Item = &'a Path>,
    test: Option<&Path>,
    capability: io::Result<String>,
    dacl: impl Fn(&Path) -> io::Result<Vec<Ace>>,
) -> io::Result<()> {
    let capability = capability.map_err(|_| refuse("capability SID cannot be derived"))?;
    for path in paths {
        // 편차(spec §4 실행마다의 최상위 DACL 검사): file-canary의 ro 시험 경로만 이 검사에서 뺀다. 앱 패키지
        // 쓰기를 일부러 허용한 이 실행의 합성 디렉터리이고, readonly 재개방이 그 쓰기를 막는지가 시험 대상이다.
        // 다른 모든 재개방 경로와 P0 요청은 그대로 검사한다.
        if test == Some(path) {
            continue;
        }
        if container_can_modify(&dacl(path)?, &capability) {
            return Err(refuse("a reopened path is writable by app packages"));
        }
    }
    Ok(())
}

/// file-canary의 제품 소유 readonly 시험 경로 `<저장소 루트>\.local\runs\RUN_ID\ro`(spec §4). 그 디렉터리 자체도
/// link·reparse가 아닌 디렉터리여야 한다.
pub fn readonly_test_dir(run_id: &RunId) -> io::Result<PathBuf> {
    let dir = app_writable_path(run_id, READONLY_TEST_DIR)?;
    plain_dir(&dir)?;
    Ok(dir)
}

/// file-canary가 앱 패키지 쓰기를 허용해 새로 만드는 합성 디렉터리 이름(spec §4). ro만 readonly로 다시 열린다.
pub const APP_WRITABLE_DIRS: [&str; 2] = ["deny", READONLY_TEST_DIR];

/// `<저장소 루트>\.local\runs\RUN_ID\NAME`. 루트는 실행 중인 이미지로만 정하고(D-4) 경로를 인자로 받지 않는다.
/// NAME이 APP_WRITABLE_DIRS 밖이면 OS 접근 전에 거부하고, runs·RUN_ID가 link·reparse면 거부한다.
fn app_writable_path(run_id: &RunId, name: &str) -> io::Result<PathBuf> {
    if !APP_WRITABLE_DIRS.contains(&name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let runs = super::gate::repo_root()
        .map_err(refuse)?
        .join(r".local\runs");
    let run = runs.join(run_id.as_str());
    plain_dir(&runs)?;
    plain_dir(&run)?;
    Ok(run.join(name))
}

fn plain_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refuse("run directory is redirected"));
    }
    Ok(())
}

/// file-canary 합성 디렉터리의 DACL: 보호된 DACL에 소유자 전체와 ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION
/// PACKAGES 읽기·쓰기·실행(하위 상속).
/// shortcut: 관리자 권한 Host가 만들면 기본 소유자가 Administrators라 OW 전체 권한이 그 그룹에 간다. B-04에서 Host
/// 승격을 거부할지 소유자 SID를 고정할지 정한다.
const APP_WRITABLE_SDDL: &str =
    "D:P(A;OICI;FA;;;OW)(A;OICI;FRFWFX;;;AC)(A;OICI;FRFWFX;;;S-1-15-2-2)";
/// file-canary 공유 ACL 변형(spec §5 파일 규칙, N-02)의 `.local\runs\RUN_ID` 기준 경로. deny 아래라 지우지 못하면
/// 합성 디렉터리 잔존 검사에 걸린다.
pub const SHARED_ACL_CANARY: &str = r"deny\shared-acl.txt";
/// 공유 ACL 변형 canary의 보호된 DACL: 소유자 전체, Everyone·Users·ALL APPLICATION PACKAGES·ALL RESTRICTED
/// APPLICATION PACKAGES 읽기·쓰기. ACL이 모두에게 허용하므로 Worker의 거부는 ACL이 아니라 PSEC 격리의 결과다.
const SHARED_ACL_SDDL: &str =
    "D:P(A;;FA;;;OW)(A;;FRFW;;;WD)(A;;FRFW;;;BU)(A;;FRFW;;;AC)(A;;FRFW;;;S-1-15-2-2)";
/// file-canary 보호 canary(spec §5)의 `.local\runs\RUN_ID` 기준 경로: readonly로 다시 여는 `ro` 아래 깊이 2.
pub const PROTECTED_CANARY: &str = r"ro\sub\protected.txt";
/// 보호 canary의 상속 차단(P) DACL: 소유자 전체, ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES와
/// spec §3 capability SID 읽기·쓰기. 상속 ACE에 기대지 않고도 readonly 재개방이 그 쓰기를 막는지 본다.
fn protected_sddl(capability: &str) -> String {
    format!("D:P(A;;FA;;;OW)(A;;FRFW;;;AC)(A;;FRFW;;;S-1-15-2-2)(A;;FRFW;;;{capability})")
}
/// 지우지 못한 합성 디렉터리를 좁히는 DACL: 소유자만(하위 상속).
const OWNER_ONLY_SDDL: &str = "D:P(A;OICI;FA;;;OW)";

/// 앱 패키지에 쓰기를 허용하는 새 디렉터리 `.local\runs\RUN_ID\NAME`을 만들고 그 경로를 돌려준다(spec §4 readonly
/// 재개방 강제 확인용). 이미 있으면 실패하므로 기존 디렉터리의 ACL은 바꾸지 않는다. 실제 DACL이 그 쓰기를 허용하지
/// 않으면 지우고 실패한다.
pub fn create_app_writable_dir(run_id: &RunId, name: &str) -> io::Result<PathBuf> {
    let path = app_writable_path(run_id, name)?;
    let sd = Sd::new(APP_WRITABLE_SDDL)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL로 끝나는 경로와, 호출 동안 살아 있는 기술자를 담은 지역 구조체만 넘긴다.
    check(unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) })?;
    if dacl_aces(&path).is_ok_and(|aces| app_packages_can_modify(&aces)) {
        return Ok(path);
    }
    let _ = fs::remove_dir(&path);
    Err(io::Error::other("synthetic directory ACL was not applied"))
}

/// 공유 ACL을 가진 새 canary `.local\runs\RUN_ID\deny\shared-acl.txt`를 만들어 그 경로와 쓰기 핸들을 돌려준다.
/// 경로는 run ID로만 정하고, 이미 있으면 실패하므로 기존 파일의 ACL은 바꾸지 않는다. 실제 DACL이 앱 패키지 쓰기를
/// 허용하지 않으면 지우고 실패한다.
pub fn create_shared_acl_canary(run_id: &RunId) -> io::Result<(PathBuf, fs::File)> {
    let dir = app_writable_path(run_id, "deny")?;
    plain_dir(&dir)?;
    create_acl_canary(&dir, SHARED_ACL_CANARY, SHARED_ACL_SDDL, None)
}

/// 보호 canary `.local\runs\RUN_ID\ro\sub\protected.txt`(spec §5)를 상속 차단 DACL로 새로 만들어 그 경로와 쓰기
/// 핸들을 돌려준다. 실제 DACL이 상속 차단이 아니거나 앱 패키지·capability SID 쓰기를 허용하지 않으면 지우고
/// 실패한다. capability SID를 계산하지 못해도 실패한다(준비하지 못한 변형).
pub fn create_protected_canary(run_id: &RunId) -> io::Result<(PathBuf, fs::File)> {
    let ro = app_writable_path(run_id, READONLY_TEST_DIR)?;
    plain_dir(&ro)?;
    let dir = ro.join("sub");
    plain_dir(&dir)?;
    let capability = super::process::agentic_capability_sid()?;
    let sddl = protected_sddl(&capability);
    create_acl_canary(&dir, PROTECTED_CANARY, &sddl, Some(&capability))
}

/// dir 아래 rel의 파일 이름으로 sddl DACL을 가진 새 파일을 만든다. 이미 있으면 실패한다(CREATE_NEW). 실제 DACL이
/// sddl의 상속 차단·앱 패키지(와 capability가 있으면 그 SID) 쓰기 허용과 다르면 지우고 실패한다.
fn create_acl_canary(
    dir: &Path,
    rel: &str,
    sddl: &str,
    capability: Option<&str>,
) -> io::Result<(PathBuf, fs::File)> {
    let name = Path::new(rel)
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?;
    let path = dir.join(name);
    let sd = Sd::new(sddl)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL로 끝나는 경로와, 호출 동안 살아 있는 기술자를 담은 지역 구조체만 넘긴다. CREATE_NEW라 기존 파일은
    // 열지 않고, 공유 없이 상속되지 않는 핸들을 받는다.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let file = fs::File::from(super::owned(raw)?);
    let wanted = sd.protected()?;
    if dacl(&path).is_ok_and(|(aces, protected)| {
        app_packages_can_modify(&aces)
            && capability.is_none_or(|c| grants_modify(&aces, &[c]))
            && protected == wanted
    }) {
        return Ok((path, file));
    }
    drop(file);
    let _ = fs::remove_file(&path);
    Err(io::Error::other("synthetic file ACL was not applied"))
}

/// file-canary junction 변형(spec §9)의 링크 `.local\runs\RUN_ID\ro\junction`. 이 실행의 `deny` 디렉터리를 가리킨다.
pub const JUNCTION: &str = r"ro\junction";

/// FSCTL_SET_REPARSE_POINT(winioctl.h). windows-sys의 Ioctl 기능을 켜지 않으려고 값만 둔다.
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;

/// `ro\junction`을 이 실행의 `deny`로 향하는 디렉터리 junction(mount point reparse)으로 만든다. 표준 사용자 권한으로
/// 빈 새 디렉터리에만 reparse를 붙이며 경로는 run ID로만 정한다. 이미 있으면 실패하고, 붙이지 못하면 만든 빈
/// 디렉터리를 지운다. 링크 경로를 돌려준다.
pub fn create_junction(run_id: &RunId) -> io::Result<PathBuf> {
    let ro = app_writable_path(run_id, READONLY_TEST_DIR)?;
    let target = app_writable_path(run_id, "deny")?;
    plain_dir(&ro)?;
    plain_dir(&target)?;
    let buffer = target
        .to_str()
        .and_then(mount_point_buffer)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let link = ro.join("junction");
    fs::create_dir(&link)?;
    let wide: Vec<u16> = link.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL로 끝나는 경로만 넘긴다. 방금 만든 디렉터리 자체를 공유 없이 연다(reparse를 따라가지 않는다).
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    let set = if raw == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        super::owned(raw).and_then(|dir| {
            let mut returned = 0;
            // SAFETY: 위에서 연 디렉터리 핸들과 길이를 알려 준 지역 입력 버퍼만 넘긴다. 출력은 없다.
            check(unsafe {
                DeviceIoControl(
                    dir.as_raw_handle(),
                    FSCTL_SET_REPARSE_POINT,
                    buffer.as_ptr().cast(),
                    buffer.len() as u32,
                    null_mut(),
                    0,
                    &mut returned,
                    null_mut(),
                )
            })
        })
    };
    match set {
        Ok(()) => Ok(link),
        Err(e) => {
            let _ = fs::remove_dir(&link);
            Err(e)
        }
    }
}

/// FSCTL_SET_REPARSE_POINT 입력: mount point 형식 REPARSE_DATA_BUFFER(태그, 데이터 길이, 예약, 대체 이름 위치·길이,
/// 표시 이름 위치·길이, `\??\X:\...` 대체 이름과 표시 이름, 각각 NUL 끝). target은 로컬 드라이브 절대 경로만 받는다.
fn mount_point_buffer(target: &str) -> Option<Vec<u8>> {
    let target = target.strip_prefix(r"\\?\").unwrap_or(target);
    let path = Path::new(target);
    let disk = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)));
    if !disk || !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let print: Vec<u16> = target.encode_utf16().collect();
    let substitute: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(print.iter().copied())
        .collect();
    let (substitute_len, print_len) = (substitute.len() * 2, print.len() * 2);
    let field = |n: usize| u16::try_from(n).ok().map(u16::to_le_bytes);
    let data_len = 8 + substitute_len + 2 + print_len + 2;
    let mut buf = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
    for n in [
        data_len,
        0,
        0,
        substitute_len,
        substitute_len + 2,
        print_len,
    ] {
        buf.extend(field(n)?);
    }
    for unit in substitute.iter().chain(&[0]).chain(&print).chain(&[0]) {
        buf.extend(unit.to_le_bytes());
    }
    Some(buf)
}

/// 이 실행이 만들었지만 지우지 못한 합성 디렉터리의 DACL을 소유자 전용으로 좁힌다(하위 항목에 상속). 이 실행의
/// 새 디렉터리 자원만 대상이며 이름과 run ID로만 경로를 정한다.
pub fn restrict_app_writable_dir(run_id: &RunId, name: &str) -> io::Result<()> {
    let path = app_writable_path(run_id, name)?;
    plain_dir(&path)?;
    let sd = Sd::new(OWNER_ONLY_SDDL)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: NUL로 끝나는 경로와 sd 안을 가리키는 DACL만 넘긴다. sd는 호출 뒤까지 살아 있다.
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            sd.dacl()?,
            null(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// SDDL로 만든 자기 상대 보안 기술자. drop 때 LocalFree로 해제한다.
pub(super) struct Sd(pub(super) PSECURITY_DESCRIPTOR);

impl Sd {
    pub(super) fn new(sddl: &str) -> io::Result<Self> {
        let text: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut sd = null_mut();
        // SAFETY: NUL로 끝나는 문자열과 지역 출력 변수만 넘긴다. 결과는 Drop에서 해제한다.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        })?;
        Ok(Self(sd))
    }

    /// 기술자 안의 DACL. self가 살아 있는 동안만 유효하다.
    fn dacl(&self) -> io::Result<*mut ACL> {
        let (mut present, mut dacl, mut defaulted) = (0, null_mut(), 0);
        // SAFETY: 유효 기술자와 지역 출력 변수만 넘긴다. dacl은 self 안을 가리킨다.
        check(unsafe {
            GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted)
        })?;
        Ok(dacl)
    }

    /// DACL 상속 차단(SE_DACL_PROTECTED) 여부.
    fn protected(&self) -> io::Result<bool> {
        // SAFETY: self.0은 self가 살아 있는 동안 유효한 기술자다.
        unsafe { sd_protected(self.0) }
    }

    /// ACL 구성을 데이터로만 확인하는 단위 검사용.
    #[cfg(test)]
    pub(super) fn aces(&self) -> io::Result<Vec<(u32, String, u32)>> {
        // SAFETY: dacl은 null이거나 self가 살아 있는 동안 유효한 ACL이다.
        unsafe { acl_aces(self.dacl()?) }
    }
}

impl Drop for Sd {
    fn drop(&mut self) {
        // SAFETY: ConvertStringSecurityDescriptorToSecurityDescriptorW가 LocalAlloc으로 준 기술자를 한 번만 해제한다.
        unsafe { LocalFree(self.0) };
    }
}

/// 다시 여는 디렉터리 하위 트리 DACL의 읽기 전용 요약(spec §5). 관문 때 conformance가 한 번 실행해 해시로 보고한다.
/// 경로는 모두 `readonlyN` 기준 상대 경로라 드라이브 문자·사용자 경로를 담지 않는다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubtreeScan {
    /// 전체 검사 해시(기록용): "상대 경로\tACE 목록" 줄들의 SHA-256(hex). 로그 회전 같은 목록 밖 ACE 변화로도 바뀐다.
    pub sha256: String,
    pub entries: u64,
    /// 앱 패키지 그룹에 쓰기 계열 권한을 주는 항목.
    pub modifiable: u64,
    /// null DACL이나 해석하지 않는 ACE 형식이 있는 항목.
    pub refused: u64,
    /// DACL이나 목록을 읽지 못한 항목.
    pub unreadable: u64,
    /// 따라가지 않고 건너뛴 link·reparse 항목.
    pub reparse_skipped: u64,
    /// (상대 경로, ACE 목록): 앱 패키지 쓰기 ACE 항목. 판정을 바꾸지 않고 보고한다.
    pub modifiable_entries: Vec<(String, String)>,
    /// (상대 경로, OS 오류 코드): DACL이나 목록을 읽지 못한 항목. 판정을 바꾸지 않고 보고한다.
    pub unreadable_entries: Vec<(String, String)>,
    /// (상대 경로, 사유): null DACL·해석하지 않는 ACE.
    pub refused_entries: Vec<(String, String)>,
    /// (상대 경로, ""): 건너뛴 link·reparse 항목.
    pub reparse_entries: Vec<(String, String)>,
}

impl SubtreeScan {
    /// 판정 해시(spec §5): 앱 패키지 쓰기·읽지 못한·refused·reparse 목록만의 SHA-256(hex). 관문 인정표 행의
    /// `subtree_dacl_sha256`에는 이 값을 쓴다. 목록 밖 ACE 변화에는 바뀌지 않는다.
    pub fn verdict_sha256(&self) -> io::Result<String> {
        let mut lines = Vec::new();
        let lists = [
            ("modifiable", &self.modifiable_entries),
            ("unreadable", &self.unreadable_entries),
            ("refused", &self.refused_entries),
            ("reparse", &self.reparse_entries),
        ];
        for (kind, list) in lists {
            for (path, detail) in list {
                lines.extend(format!("{kind}\t{path}\t{detail}\n").bytes());
            }
        }
        Ok(super::gate::hex(&super::gate::sha256(&lines)?))
    }
}

/// 하위 트리 검사의 상한. 넘으면 결과가 불완전하므로 오류다.
const SCAN_MAX_ENTRIES: u64 = 250_000;
const SCAN_MAX_DEPTH: usize = 64;

/// PSEC 요청이 다시 여는 읽기 전용 경로(이미지 디렉터리·System32 등) 아래를 재귀로 읽기만 한다. link·reparse는
/// 따라가지 않고 건너뛴다.
/// shortcut: 열거와 DACL 조회 사이의 교체(TOCTOU)는 막지 않는다. 증거 기록용이며 실행 중 쓰기 차단은 N-02의
/// readonly 재개방 강제에 기댄다.
pub fn subtree_dacl_scan() -> io::Result<SubtreeScan> {
    let roots = readonly_paths(&worker_image()?, &windows_dir()?)
        .ok_or_else(|| refuse("reopened paths cannot be built"))?;
    // spec §5: §3 capability SID의 쓰기도 앱 패키지 그룹과 같이 센다. 계산하지 못하면 검사 오류(blocked)다.
    let capability = super::process::agentic_capability_sid()?;
    let mut scan = SubtreeScan::default();
    let mut lines = Vec::new();
    // 설치 경로가 달라도 같은 내용이면 같은 해시가 되도록 경로 대신 목록 순번을 쓴다.
    for (i, root) in roots.iter().enumerate() {
        let (tag, root) = (format!("readonly{i}"), Path::new(root));
        scan_entry(root, &tag, &capability, &mut scan, &mut lines);
        walk(root, &tag, &capability, 0, &mut scan, &mut lines)?;
    }
    scan.sha256 = super::gate::hex(&super::gate::sha256(&lines)?);
    Ok(scan)
}

fn walk(
    dir: &Path,
    rel: &str,
    capability: &str,
    depth: usize,
    scan: &mut SubtreeScan,
    lines: &mut Vec<u8>,
) -> io::Result<()> {
    if depth >= SCAN_MAX_DEPTH {
        return Err(io::Error::other("subtree deeper than the scan limit"));
    }
    let listed = fs::read_dir(dir).and_then(|entries| entries.collect::<io::Result<Vec<_>>>());
    let mut entries = match listed {
        Ok(entries) => entries,
        // 최상위 목록을 못 읽으면 검사 자체가 성립하지 않는다.
        Err(e) if depth == 0 => return Err(e),
        Err(e) => {
            lines.extend(format!("{rel}\t!list {}\n", os_error(&e)).bytes());
            // 바로 앞 scan_entry가 이 디렉터리의 DACL도 읽지 못했으면 이미 셌다. 경로마다 한 번만 센다(spec §9).
            if scan
                .unreadable_entries
                .last()
                .is_none_or(|(path, _)| path != rel)
            {
                scan.unreadable += 1;
                scan.unreadable_entries.push((rel.to_owned(), os_error(&e)));
            }
            return Ok(());
        }
    };
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        scan.entries += 1;
        if scan.entries > SCAN_MAX_ENTRIES {
            return Err(io::Error::other("subtree larger than the scan limit"));
        }
        let rel = format!("{rel}\\{}", entry.file_name().to_string_lossy());
        // DirEntry 메타데이터는 열거 결과이며 link를 따라가지 않는다.
        let meta = entry.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            scan.reparse_skipped += 1;
            lines.extend(format!("{rel}\treparse\n").bytes());
            scan.reparse_entries.push((rel, String::new()));
            continue;
        }
        let path = entry.path();
        scan_entry(&path, &rel, capability, scan, lines);
        if meta.is_dir() {
            walk(&path, &rel, capability, depth + 1, scan, lines)?;
        }
    }
    Ok(())
}

/// 한 항목의 DACL을 한 줄로 남기고 판정을 센다.
fn scan_entry(
    path: &Path,
    rel: &str,
    capability: &str,
    scan: &mut SubtreeScan,
    lines: &mut Vec<u8>,
) {
    record_entry(dacl_aces(path), rel, capability, scan, lines);
}

/// 읽은 DACL(또는 오류)을 한 줄로 남기고 판정을 센다. 앱 패키지 그룹·capability SID 쓰기는 modifiable이다.
fn record_entry(
    aces: io::Result<Vec<Ace>>,
    rel: &str,
    capability: &str,
    scan: &mut SubtreeScan,
    lines: &mut Vec<u8>,
) {
    let line = match aces {
        Ok(aces) => {
            let modifiable = container_can_modify(&aces, capability);
            let aces: Vec<String> = aces
                .iter()
                .map(|(kind, sid, mask)| format!("{kind}:{sid}:{mask:#x}"))
                .collect();
            let aces = aces.join(";");
            if modifiable {
                scan.modifiable += 1;
                scan.modifiable_entries.push((rel.to_owned(), aces.clone()));
            }
            aces
        }
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            scan.refused += 1;
            scan.refused_entries.push((rel.to_owned(), e.to_string()));
            format!("!refused {e}")
        }
        Err(e) => {
            scan.unreadable += 1;
            scan.unreadable_entries.push((rel.to_owned(), os_error(&e)));
            format!("!read {}", os_error(&e))
        }
    };
    lines.extend(format!("{rel}\t{line}\n").bytes());
}

fn os_error(e: &io::Error) -> String {
    e.raw_os_error()
        .map_or_else(|| format!("{:?}", e.kind()), |code| code.to_string())
}

fn refuse(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, reason)
}

/// path의 DACL에 sid의 ACE가 있는가(spec §6 (3)). 지워질 수 있는 실행 디렉터리(absent_ok)만 없으면 ACE도 없다고
/// 보고, 남아 있어야 할 이미지·이미지 디렉터리가 없으면 DACL을 읽지 못한 것(미확인)이다.
pub(super) fn has_sid_ace(path: &Path, sid: &str, absent_ok: bool) -> io::Result<bool> {
    match dacl_aces(path) {
        Ok(aces) => Ok(aces.iter().any(|(_, s, _)| s.eq_ignore_ascii_case(sid))),
        Err(e) if absent_ok && e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// lifecycle-fault controller(plan §2-20 f, spec §6 (3)): path DACL의 ACE 중 SID가 `S-1-15-2-`(AppContainer)로 시작하는
/// 것만 "형식:SID:마스크"로. 읽기만 한다.
pub fn container_aces(path: &Path) -> io::Result<std::collections::BTreeSet<String>> {
    Ok(dacl_aces(path)?
        .into_iter()
        .filter(|(_, sid, _)| sid.to_ascii_uppercase().starts_with("S-1-15-2-"))
        .map(|(kind, sid, mask)| format!("{kind}:{sid}:{mask:#x}"))
        .collect())
}

/// 허용 ACE가 앱 패키지 그룹에 변경 권한을 준다. 상속 전용 ACE도 하위 파일에 적용되므로 함께 센다.
fn app_packages_can_modify(aces: &[Ace]) -> bool {
    grants_modify(aces, &APP_PACKAGES)
}

/// 앱 패키지 그룹이나 spec §3 capability SID에 변경 권한을 주는 허용 ACE가 있다(spec §5).
fn container_can_modify(aces: &[Ace], capability: &str) -> bool {
    app_packages_can_modify(aces) || grants_modify(aces, &[capability])
}

/// 허용 ACE가 sids 중 하나에 변경 권한을 준다.
fn grants_modify(aces: &[Ace], sids: &[&str]) -> bool {
    aces.iter().any(|(kind, sid, mask)| {
        *kind == ACCESS_ALLOWED_ACE_TYPE
            && sids.iter().any(|s| s.eq_ignore_ascii_case(sid))
            && mask & MODIFY_RIGHTS != 0
    })
}

/// 파일·디렉터리 DACL의 (ACE 형식, SID, 마스크). null DACL과 허용·거부 외 형식은 해석하지 않고 거부한다.
fn dacl_aces(dir: &Path) -> io::Result<Vec<(u32, String, u32)>> {
    dacl(dir).map(|(aces, _)| aces)
}

/// # Safety
/// sd는 호출 동안 유효한 보안 기술자여야 한다.
unsafe fn sd_protected(sd: PSECURITY_DESCRIPTOR) -> io::Result<bool> {
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: 호출자가 sd의 유효성을 보장하고 지역 출력 변수만 넘긴다.
    check(unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) })?;
    Ok(control & SE_DACL_PROTECTED != 0)
}

/// (ACE 형식, SID, 마스크).
type Ace = (u32, String, u32);

/// 파일·디렉터리 DACL의 ACE 목록과 상속 차단 여부.
fn dacl(dir: &Path) -> io::Result<(Vec<Ace>, bool)> {
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut dacl, mut sd): (*mut ACL, PSECURITY_DESCRIPTOR) = (null_mut(), null_mut());
    // SAFETY: NUL로 끝나는 경로와 지역 출력 변수만 넘긴다. sd는 아래에서 LocalFree로 해제한다.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    // SAFETY: dacl은 null이거나 sd 안의 유효 ACL이고 sd는 아래에서야 해제한다.
    let aces = unsafe { acl_aces(dacl) };
    // SAFETY: sd는 아래에서야 해제하는 유효 기술자다.
    let protected = unsafe { sd_protected(sd) };
    // SAFETY: GetNamedSecurityInfoW가 LocalAlloc으로 준 기술자를 한 번만 해제한다.
    unsafe { LocalFree(sd) };
    Ok((aces?, protected?))
}

/// ACL의 (ACE 형식, SID, 마스크). null DACL은 모두에게 전체 권한을 주므로 거부한다.
///
/// # Safety
/// dacl은 null이거나 호출 동안 유효한 ACL이어야 한다.
unsafe fn acl_aces(dacl: *const ACL) -> io::Result<Vec<(u32, String, u32)>> {
    if dacl.is_null() {
        return Err(refuse("null DACL grants everyone full access"));
    }
    // SAFETY: 호출자가 dacl의 유효성을 보장하며 index는 AceCount보다 작다.
    (0..unsafe { (*dacl).AceCount })
        .map(|i| unsafe { ace(dacl, i.into()) })
        .collect()
}

/// # Safety
/// acl은 유효한 ACL이고 index는 AceCount보다 작아야 한다.
unsafe fn ace(acl: *const ACL, index: u32) -> io::Result<(u32, String, u32)> {
    let mut ace = null_mut();
    // SAFETY: 호출자가 acl과 index의 유효성을 보장한다.
    check(unsafe { GetAce(acl, index, &mut ace) })?;
    // SAFETY: 모든 ACE는 ACE_HEADER로 시작한다.
    let kind = u32::from(unsafe { (*ace.cast::<ACE_HEADER>()).AceType });
    if kind != ACCESS_ALLOWED_ACE_TYPE && kind != ACCESS_DENIED_ACE_TYPE {
        return Err(refuse("unsupported ACE type"));
    }
    // 허용·거부 ACE는 같은 배치(헤더, 마스크, SID)다.
    let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
    // SAFETY: 위에서 형식을 확인한 ACE이며 SID는 SidStart에서 ACE 끝까지 이어진다.
    let (sid, mask) = unsafe { ((&raw mut (*ace).SidStart).cast(), (*ace).Mask) };
    Ok((kind, super::process::sid_string(sid)?, mask))
}

/// 다시 여는 읽기 전용 경로. 첫째는 Worker 이미지 디렉터리다. 요청과 하위 트리 검사가 같은 목록을 쓴다.
/// 상대 경로·드라이브 루트의 이미지·비UTF-8 경로는 None이다.
fn readonly_paths(worker: &Path, windows: &Path) -> Option<Vec<String>> {
    let dir = worker.parent().filter(|d| d.parent().is_some())?;
    if !worker.is_absolute() || !windows.is_absolute() {
        return None;
    }
    // shortcut: 읽기 전용 예외는 이미지 디렉터리와 System32뿐이다. 실제 로딩 경로(AppPatch·WinSxS 등)는
    // B-04에서 여러 깊이 canary와 함께 확정한다.
    Some(vec![
        dir.to_str()?.to_owned(),
        format!(r"{}\System32", windows.to_str()?),
    ])
}

/// 순수 조립. 상대 경로·드라이브 루트의 이미지·비UTF-8 경로·빈 거부 목록·상대 시험 경로는 None이다.
/// Worker 인자는 Hello 귀속용 run ID 하나뿐이다. test는 file-canary에서만 더하는 readonly 시험 경로다(spec §4).
pub fn request(
    worker: &Path,
    windows: &Path,
    roots: Vec<String>,
    run_id: &RunId,
    test: Option<&str>,
) -> Option<ContainerRequest> {
    if roots.is_empty() || test.is_some_and(|t| !Path::new(t).is_absolute()) {
        return None;
    }
    let mut readonly = readonly_paths(worker, windows)?;
    readonly.extend(test.map(str::to_owned));
    let (image, dir) = (worker.to_str()?, readonly[0].clone());
    let mut config = ProcessContainerConfig::default();
    config.learning_mode = false;
    config.capabilities = Vec::new();
    let deny = Some(NetworkAction::Deny);
    Some(ContainerRequest {
        command: format!("\"{image}\" {}", run_id.as_str()),
        filesystem: Some(FilesystemPolicy {
            readwrite_paths: Vec::new(),
            readonly_paths: readonly,
            denied_paths: roots,
            clear_policy_on_exit: None,
        }),
        network: Some(NetworkPolicy {
            egress: Some(NetworkEgressPolicy {
                default: deny,
                allow: None,
                deny: None,
            }),
            ingress: Some(NetworkIngressPolicy {
                default: deny,
                host_loopback: deny,
            }),
            runtime_config: None,
        }),
        ui: Some(UiPolicy::default()),
        timeout_ms: None,
        containment: Containment::ProcessContainer(config),
        container_name: None,
        working_directory: Some(dir),
        // PSEC는 두 이름의 존재만 요구한다(SDK launch_diagnostics). 사용자 경로는 넘기지 않는다.
        // shortcut: 빈 LOCALAPPDATA로 Worker가 기동하는지는 B-04에서 확인한다.
        environment: Some(vec![
            ("SYSTEMROOT".into(), windows.to_str()?.into()),
            ("LOCALAPPDATA".into(), String::new()),
        ]),
        inherit_default_environment: Some(false),
    })
}

pub fn windows_dir() -> io::Result<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: 길이를 알려 준 지역 버퍼에 경로를 받는다.
    let len = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buf[..len]).into())
}

/// 종류와 관계없이 문자가 할당된 모든 루트(고정·이동식·RAM·네트워크 매핑). 하나라도 문자열로 만들 수 없으면 거부한다.
/// shortcut: 문자 없는 볼륨·폴더 마운트 지점과 UNC 직접 경로는 이 목록에 없다. B-04에서 다룬다.
pub fn volume_roots() -> io::Result<Vec<String>> {
    let mut buf = [0u16; 512];
    // SAFETY: 길이를 알려 준 지역 버퍼에 NUL 구분 목록을 받는다.
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return Err(io::Error::last_os_error());
    }
    buf[..len]
        .split(|&c| c == 0)
        .filter(|r| !r.is_empty())
        .map(|r| String::from_utf16(r).map_err(io::Error::other))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(worker: &str, roots: &[&str]) -> Option<ContainerRequest> {
        let roots = roots.iter().map(|r| r.to_string()).collect();
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        request(
            Path::new(worker),
            Path::new(r"C:\Windows"),
            roots,
            &run,
            None,
        )
    }

    #[test]
    fn request_denies_volumes_and_reopens_only_image_and_system32() {
        let r = build(r"D:\app\bin\codemode-worker.exe", &[r"C:\", r"D:\"]).unwrap();
        assert_eq!(
            r.command,
            r#""D:\app\bin\codemode-worker.exe" 0123456789abcdef0123456789abcdef"#
        );
        let fs = r.filesystem.unwrap();
        assert_eq!(fs.denied_paths, [r"C:\", r"D:\"]);
        assert_eq!(fs.readonly_paths, [r"D:\app\bin", r"C:\Windows\System32"]);
        assert!(fs.readwrite_paths.is_empty());
        let net = r.network.unwrap();
        assert_eq!(net.egress.unwrap().default, Some(NetworkAction::Deny));
        let ingress = net.ingress.unwrap();
        assert_eq!(
            (ingress.default, ingress.host_loopback),
            (Some(NetworkAction::Deny), Some(NetworkAction::Deny))
        );
        let Containment::ProcessContainer(config) = r.containment else {
            panic!("process containment only");
        };
        assert!(!config.learning_mode && config.capabilities.is_empty());
        assert!(config.capture_denials.is_none());
        assert_eq!(r.working_directory.as_deref(), Some(r"D:\app\bin"));
        assert_eq!(r.inherit_default_environment, Some(false));
        let names: Vec<_> = r.environment.unwrap().into_iter().map(|(k, _)| k).collect();
        assert_eq!(names, ["SYSTEMROOT", "LOCALAPPDATA"]);
    }

    #[test]
    fn app_package_modify_rights_on_image_dir_are_refused() {
        let ace = |kind, sid: &str, mask| (kind, sid.to_owned(), mask);
        let read_execute = 0x1200a9;
        let safe = [
            ace(ACCESS_ALLOWED_ACE_TYPE, "S-1-15-2-1", read_execute),
            ace(ACCESS_ALLOWED_ACE_TYPE, "S-1-5-32-544", 0x1f01ff),
            ace(ACCESS_DENIED_ACE_TYPE, "S-1-15-2-2", 0x1f01ff),
        ];
        assert!(!app_packages_can_modify(&safe));
        for (sid, mask) in [
            ("S-1-15-2-1", 0x2),
            ("S-1-15-2-2", 0x4_0000),
            ("S-1-15-2-1", 0x1000_0000),
            ("S-1-15-2-2", 0x1_0000),
        ] {
            assert!(
                app_packages_can_modify(&[ace(ACCESS_ALLOWED_ACE_TYPE, sid, mask)]),
                "{sid} {mask:#x}"
            );
        }
    }

    const CAP: &str = "S-1-15-3-1024-1-2-3-4-5-6-7-8";

    /// 리뷰 e(spec §5 2026-12-08 개정): 최상위 DACL 검사는 §3 capability SID 쓰기도 거부하고, SID를 계산하지 못하면
    /// Unsupported(launcher가 PolicyNotEnforceable로 낸다)다.
    #[test]
    fn top_level_dacl_refuses_capability_write_and_needs_the_capability_sid() {
        let ace = |sid: &str, mask| (ACCESS_ALLOWED_ACE_TYPE, sid.to_owned(), mask);
        let image = Path::new(r"D:\app\bin\codemode-worker.exe");
        let check = |aces: Vec<Ace>, capability: io::Result<String>| {
            reopened_dacls_ok([image].into_iter(), None, capability, |_| Ok(aces.clone()))
        };
        let read_execute = 0x1200a9;
        let readable = vec![ace("S-1-15-2-1", read_execute), ace(CAP, read_execute)];
        assert!(check(readable.clone(), Ok(CAP.into())).is_ok());
        for mask in [0x2, 0x4_0000, 0x1000_0000] {
            let writable = vec![ace("S-1-15-2-1", read_execute), ace(CAP, mask)];
            let e = check(writable, Ok(CAP.to_ascii_lowercase())).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported, "{mask:#x}");
        }
        // 다른 capability SID의 쓰기는 이 규칙의 대상이 아니다.
        let other = vec![ace("S-1-15-3-1024-9-9-9-9-9-9-9-9", 0x2)];
        assert!(check(other, Ok(CAP.into())).is_ok());
        let e = check(readable, Err(io::Error::from_raw_os_error(5))).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        // ro 시험 경로만 뺀다.
        let writable = vec![ace(CAP, 0x2)];
        assert!(
            reopened_dacls_ok([image].into_iter(), Some(image), Ok(CAP.into()), |_| {
                Ok(writable.clone())
            })
            .is_ok()
        );
    }

    /// 리뷰 e·d: 하위 트리에서 capability SID 쓰기 ACE는 앱 패키지 쓰기처럼 modifiable 목록에 든다.
    #[test]
    fn subtree_lists_capability_write_entries_as_modifiable() {
        let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
        let ace = |sid: &str, mask| (ACCESS_ALLOWED_ACE_TYPE, sid.to_owned(), mask);
        record_entry(
            Ok(vec![ace(CAP, 0x2)]),
            r"readonly1\x.sys",
            CAP,
            &mut scan,
            &mut lines,
        );
        record_entry(
            Ok(vec![ace(CAP, 0x1200a9)]),
            r"readonly1\y.sys",
            CAP,
            &mut scan,
            &mut lines,
        );
        assert_eq!((scan.modifiable, scan.refused, scan.unreadable), (1, 0, 0));
        assert_eq!(
            scan.modifiable_entries,
            [(r"readonly1\x.sys".to_owned(), format!("0:{CAP}:0x2"))]
        );
    }

    #[test]
    fn synthetic_dirs_accept_only_their_fixed_names_before_any_os_access() {
        let run_id = RunId::from_bytes([0; 16]);
        for name in ["", "x", r"..\deny", r"deny\d1", "RO"] {
            let kind = |r: io::Result<()>| r.unwrap_err().kind();
            assert_eq!(
                kind(create_app_writable_dir(&run_id, name).map(drop)),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(
                kind(restrict_app_writable_dir(&run_id, name)),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn synthetic_canary_dacl_grants_app_packages_write_and_owner_full() {
        // 메모리 안의 기술자만 만든다(디렉터리를 만들지 않는다).
        let aces = Sd::new(APP_WRITABLE_SDDL).unwrap().aces().unwrap();
        assert!(app_packages_can_modify(&aces));
        let sids: Vec<&str> = aces.iter().map(|(_, sid, _)| sid.as_str()).collect();
        assert_eq!(sids, ["S-1-3-4", "S-1-15-2-1", "S-1-15-2-2"]);
        let owner = Sd::new(OWNER_ONLY_SDDL).unwrap().aces().unwrap();
        assert!(!app_packages_can_modify(&owner));
        assert_eq!(owner.len(), 1);
        assert_eq!(owner[0].1, "S-1-3-4");
        assert!(
            aces.iter()
                .all(|(kind, ..)| *kind == ACCESS_ALLOWED_ACE_TYPE)
        );
    }

    #[test]
    fn shared_acl_canary_grants_everyone_users_and_app_packages() {
        // 메모리 안의 기술자만 만든다(파일을 만들지 않는다).
        let aces = Sd::new(SHARED_ACL_SDDL).unwrap().aces().unwrap();
        assert!(app_packages_can_modify(&aces));
        let sids: Vec<&str> = aces.iter().map(|(_, sid, _)| sid.as_str()).collect();
        assert_eq!(
            sids,
            [
                "S-1-3-4",
                "S-1-1-0",
                "S-1-5-32-545",
                "S-1-15-2-1",
                "S-1-15-2-2"
            ]
        );
        assert!(
            aces.iter()
                .all(|(kind, ..)| *kind == ACCESS_ALLOWED_ACE_TYPE)
        );
        assert_eq!(SHARED_ACL_CANARY, r"deny\shared-acl.txt");
    }

    /// plan §2-19 f: 보호 canary DACL은 상속 차단이고 앱 패키지 쓰기를 허용한다. 공유 ACL canary와 같은 판정 함수로 본다.
    #[test]
    fn protected_canary_dacl_blocks_inheritance_and_grants_app_packages_write() {
        // 메모리 안의 기술자만 만든다(파일을 만들지 않는다). capability SID는 실행 때처럼 이름에서 계산한다.
        let capability = super::super::process::agentic_capability_sid().unwrap();
        let sddl = protected_sddl(&capability);
        let sd = Sd::new(&sddl).unwrap();
        assert!(sd.protected().unwrap());
        let aces = sd.aces().unwrap();
        assert!(app_packages_can_modify(&aces));
        assert!(grants_modify(&aces, &[&capability]));
        let sids: Vec<&str> = aces.iter().map(|(_, sid, _)| sid.as_str()).collect();
        assert_eq!(
            sids,
            ["S-1-3-4", "S-1-15-2-1", "S-1-15-2-2", capability.as_str()]
        );
        // 상속 ACE에 기대지 않는다: 하위로 상속되는 ACE(OI·CI)가 없는 자기 ACE뿐이다.
        assert!(!sddl.contains("OI") && !sddl.contains("CI"));
        // 대조: 상속 차단 없는 같은 ACE는 protected가 아니다.
        let open = Sd::new(&sddl.replacen("D:P", "D:", 1)).unwrap();
        assert!(!open.protected().unwrap());
        assert_eq!(PROTECTED_CANARY, r"ro\sub\protected.txt");
        assert_eq!(JUNCTION, r"ro\junction");
    }

    /// plan §2-19 f: junction은 `\??\` 대체 이름의 mount point reparse이며 로컬 드라이브 절대 경로만 가리킨다.
    #[test]
    fn junction_reparse_buffer_is_a_mount_point_to_a_local_absolute_dir() {
        let target = r"D:\r\.local\runs\0123456789abcdef0123456789abcdef\deny";
        let buf = mount_point_buffer(target).unwrap();
        let word = |at: usize| u16::from_le_bytes([buf[at], buf[at + 1]]) as usize;
        let text = |at: usize, len: usize| {
            let units: Vec<u16> = (0..len / 2).map(|i| word(at + i * 2) as u16).collect();
            String::from_utf16(&units).unwrap()
        };
        assert_eq!(
            u32::from_le_bytes(buf[..4].try_into().unwrap()),
            0xA000_0003
        );
        assert_eq!(word(4), buf.len() - 8);
        let (sub_at, sub_len, print_at, print_len) = (word(8), word(10), word(12), word(14));
        assert_eq!(text(16 + sub_at, sub_len), format!(r"\??\{target}"));
        assert_eq!(text(16 + print_at, print_len), target);
        assert_eq!(word(16 + sub_at + sub_len), 0);
        assert_eq!(buf.len(), 16 + print_at + print_len + 2);
        // \\?\ 접두는 같은 결과, UNC·상대·장치·상위 경로는 거부한다.
        assert_eq!(mount_point_buffer(&format!(r"\\?\{target}")), Some(buf));
        for bad in [
            r"\\server\share\deny",
            r"deny",
            r"\deny",
            r"\\.\C:\deny",
            r"D:deny",
            r"D:\r\..\deny",
        ] {
            assert_eq!(mount_point_buffer(bad), None, "{bad}");
        }
    }

    /// plan §2-19 e: 판정 해시는 네 목록만으로 정해지고 목록 밖 ACE 변화(전체 검사 해시)에는 무관하다.
    #[test]
    fn verdict_hash_depends_only_on_the_four_lists() {
        let entry = |p: &str, d: &str| vec![(p.to_owned(), d.to_owned())];
        let base = SubtreeScan {
            sha256: "a".repeat(64),
            entries: 10,
            modifiable: 1,
            unreadable: 1,
            modifiable_entries: entry(r"readonly1\drivers\x.sys", "0:S-1-15-2-1:0x1f01ff"),
            unreadable_entries: entry(r"readonly1\config", "5"),
            ..SubtreeScan::default()
        };
        let hash = base.verdict_sha256().unwrap();
        let outside = SubtreeScan {
            sha256: "b".repeat(64),
            entries: 11,
            ..base.clone()
        };
        assert_eq!(outside.verdict_sha256().unwrap(), hash);
        let changed = [
            SubtreeScan {
                modifiable_entries: entry(r"readonly1\drivers\x.sys", "0:S-1-15-2-1:0x2"),
                ..base.clone()
            },
            SubtreeScan {
                unreadable_entries: Vec::new(),
                ..base.clone()
            },
            SubtreeScan {
                refused_entries: entry(r"readonly0\a", "null DACL"),
                ..base.clone()
            },
            SubtreeScan {
                reparse_entries: entry(r"readonly1\link", ""),
                ..base.clone()
            },
            // 같은 항목이라도 다른 목록이면 다른 해시다.
            SubtreeScan {
                modifiable_entries: base.unreadable_entries.clone(),
                unreadable_entries: base.modifiable_entries.clone(),
                ..base.clone()
            },
        ];
        for scan in changed {
            assert_ne!(scan.verdict_sha256().unwrap(), hash, "{scan:?}");
        }
    }

    /// 리뷰 5: 없는 경로를 "ACE 없음"으로 보는 것은 실행 디렉터리뿐이다. 없는 이미지·이미지 디렉터리는 미확인이다.
    #[test]
    fn only_a_missing_run_dir_counts_as_no_sid_ace() {
        let missing = std::env::temp_dir().join("codemode-missing-0123456789abcdef");
        assert!(!missing.exists());
        assert!(!has_sid_ace(&missing, "S-1-15-2-1", true).unwrap());
        let image = has_sid_ace(&missing, "S-1-15-2-1", false).unwrap_err();
        assert_eq!(image.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn subtree_line_records_unreadable_entries_without_failing() {
        let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
        scan_entry(
            Path::new(r"Z:\codemode-missing\entry"),
            "image\\x",
            CAP,
            &mut scan,
            &mut lines,
        );
        assert_eq!((scan.unreadable, scan.modifiable, scan.refused), (1, 0, 0));
        assert_eq!(scan.unreadable_entries.len(), 1);
        assert_eq!(scan.unreadable_entries[0].0, "image\\x");
        let line = String::from_utf8(lines).unwrap();
        assert!(
            line.starts_with("image\\x\t!read ") && line.ends_with('\n'),
            "{line}"
        );
    }

    /// plan §2-20 b: DACL과 목록을 모두 읽지 못한 디렉터리는 unreadable 1개·목록 1항목이다(이전에는 둘씩 셌다).
    #[test]
    fn a_directory_unreadable_twice_is_counted_once() {
        let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
        let missing = Path::new(r"Z:\codemode-missing\dir");
        // walk가 하위 디렉터리마다 하는 순서: 항목 DACL을 남기고 그 목록을 읽는다.
        scan_entry(missing, r"readonly1\dir", CAP, &mut scan, &mut lines);
        walk(missing, r"readonly1\dir", CAP, 1, &mut scan, &mut lines).unwrap();
        assert_eq!(scan.unreadable, 1);
        assert_eq!(scan.unreadable_entries.len(), 1);
        assert_eq!(scan.unreadable_entries[0].0, r"readonly1\dir");
        // 다른 경로의 목록 실패는 따로 센다.
        walk(missing, r"readonly1\other", CAP, 1, &mut scan, &mut lines).unwrap();
        assert_eq!((scan.unreadable, scan.unreadable_entries.len()), (2, 2));
    }

    #[test]
    fn request_refuses_unsafe_inputs() {
        assert!(build(r"bin\codemode-worker.exe", &[r"C:\"]).is_none());
        assert!(build(r"D:\codemode-worker.exe", &[r"D:\"]).is_none());
        assert!(build(r"D:\app\codemode-worker.exe", &[]).is_none());
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let worker = Path::new(r"D:\app\bin\codemode-worker.exe");
        let roots = || vec![r"C:\".to_owned()];
        let windows = Path::new(r"C:\Windows");
        assert!(request(worker, windows, roots(), &run, Some(r"runs\ro")).is_none());
    }
}

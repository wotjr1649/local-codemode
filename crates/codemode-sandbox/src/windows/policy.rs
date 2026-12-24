//! Worker PSEC request (spec §4, D-2). Every run denies every lettered volume root and reopens only the Worker image
//! directory and the loading paths read-only. A process container only, no capability, all network denied.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::time::Instant;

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
    FILE_GENERIC_WRITE, FILE_SHARE_READ, GetLogicalDriveStringsW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, IO_REPARSE_TAG_MOUNT_POINT,
};

use super::check;
use codemode_protocol::{READONLY_TEST_DIR, RunId};

pub const WORKER_IMAGE: &str = "codemode-worker.exe";

/// ALL APPLICATION PACKAGES, ALL RESTRICTED APPLICATION PACKAGES.
const APP_PACKAGES: [&str; 2] = ["S-1-15-2-1", "S-1-15-2-2"];

/// 쓰기·추가·EA/속성 쓰기·하위 삭제·삭제·WRITE_DAC·WRITE_OWNER·GENERIC_ALL·GENERIC_WRITE.
const MODIFY_RIGHTS: u32 =
    0x2 | 0x4 | 0x10 | 0x40 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000 | 0x4000_0000;

/// The fixed Worker image beside the running image: the canonical install directory plus the image name (K1).
pub fn worker_image() -> io::Result<PathBuf> {
    Ok(super::install_dir().map_err(refuse)?.join(WORKER_IMAGE))
}

/// 호출 시점의 OS 상태로 요청을 만든다. 조립할 수 없거나 다시 여는 이미지 디렉터리를 앱 패키지가 바꿀 수
/// 있으면 거부한다(D-2, D-3). readonly_test는 file-canary 시험 정책에서만 참이다(spec §4). listed는 Host가 넘긴
/// 목록 파일의 줄(plan §2-23 h)이며 루트 거부 뒤에 그 순서대로 `deniedPaths`에 더한다.
/// 정책상 강제할 수 없는 거부는 ErrorKind::Unsupported, 그 밖의 오류는 준비 실패다.
pub fn worker_request(
    run_id: &RunId,
    readonly_test: bool,
    listed: &[String],
) -> io::Result<ContainerRequest> {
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
    let request = request(
        &image,
        &windows_dir()?,
        volume_roots()?,
        run_id,
        test_str,
        listed,
    )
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

/// file-canary의 제품 소유 readonly 시험 경로 `<state root>\runs\RUN_ID\ro`(spec §4). 그 디렉터리 자체도
/// link·reparse가 아닌 디렉터리여야 한다.
pub fn readonly_test_dir(run_id: &RunId) -> io::Result<PathBuf> {
    let dir = app_writable_path(run_id, READONLY_TEST_DIR)?;
    plain_dir(&dir)?;
    Ok(dir)
}

/// file-canary가 앱 패키지 쓰기를 허용해 새로 만드는 합성 디렉터리 이름(spec §4). ro만 readonly로 다시 열린다.
pub const APP_WRITABLE_DIRS: [&str; 2] = ["deny", READONLY_TEST_DIR];

/// `<state root>\runs\RUN_ID\NAME`. 루트는 실행 중인 이미지로만 정하고(D-4) 경로를 인자로 받지 않는다.
/// NAME이 APP_WRITABLE_DIRS 밖이면 OS 접근 전에 거부하고, runs·RUN_ID가 link·reparse면 거부한다.
fn app_writable_path(run_id: &RunId, name: &str) -> io::Result<PathBuf> {
    if !APP_WRITABLE_DIRS.contains(&name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let runs = super::state_root().map_err(refuse)?.join("runs");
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
/// file-canary 공유 ACL 변형(spec §5 파일 규칙, N-02)의 `<root>\runs\RUN_ID` 기준 경로. deny 아래라 지우지 못하면
/// 합성 디렉터리 잔존 검사에 걸린다.
pub const SHARED_ACL_CANARY: &str = r"deny\shared-acl.txt";
/// 공유 ACL 변형 canary의 보호된 DACL: 소유자 전체, Everyone·Users·ALL APPLICATION PACKAGES·ALL RESTRICTED
/// APPLICATION PACKAGES 읽기·쓰기. ACL이 모두에게 허용하므로 Worker의 거부는 ACL이 아니라 PSEC 격리의 결과다.
const SHARED_ACL_SDDL: &str =
    "D:P(A;;FA;;;OW)(A;;FRFW;;;WD)(A;;FRFW;;;BU)(A;;FRFW;;;AC)(A;;FRFW;;;S-1-15-2-2)";
/// file-canary 보호 canary(spec §5)의 `<root>\runs\RUN_ID` 기준 경로: readonly로 다시 여는 `ro` 아래 깊이 2.
pub const PROTECTED_CANARY: &str = r"ro\sub\protected.txt";
/// 보호 canary의 상속 차단(P) DACL: 소유자 전체, ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES와
/// spec §3 capability SID 읽기·쓰기. 상속 ACE에 기대지 않고도 readonly 재개방이 그 쓰기를 막는지 본다.
fn protected_sddl(capability: &str) -> String {
    format!("D:P(A;;FA;;;OW)(A;;FRFW;;;AC)(A;;FRFW;;;S-1-15-2-2)(A;;FRFW;;;{capability})")
}
/// 지우지 못한 합성 디렉터리를 좁히는 DACL: 소유자만(하위 상속).
const OWNER_ONLY_SDDL: &str = "D:P(A;OICI;FA;;;OW)";
/// 제품 SDDL 상수(시험 canary 제외). spec §5에 따라 앱 패키지 그룹·ALL RESTRICTED·capability SID에 권한을 주지 않는다.
#[cfg(test)]
const PRODUCT_SDDL: [&str; 2] = [OWNER_ONLY_SDDL, LIST_FILE_SDDL];

/// 앱 패키지에 쓰기를 허용하는 새 디렉터리 `<root>\runs\RUN_ID\NAME`을 만들고 그 경로를 돌려준다(spec §4 readonly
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

/// 공유 ACL을 가진 새 canary `<root>\runs\RUN_ID\deny\shared-acl.txt`를 만들어 그 경로와 쓰기 핸들을 돌려준다.
/// 경로는 run ID로만 정하고, 이미 있으면 실패하므로 기존 파일의 ACL은 바꾸지 않는다. 실제 DACL이 앱 패키지 쓰기를
/// 허용하지 않으면 지우고 실패한다.
pub fn create_shared_acl_canary(run_id: &RunId) -> io::Result<(PathBuf, fs::File)> {
    let dir = app_writable_path(run_id, "deny")?;
    plain_dir(&dir)?;
    create_acl_canary(&dir, SHARED_ACL_CANARY, SHARED_ACL_SDDL, None)
}

/// Creates the protected canary `rel` below `<root>\runs\RUN_ID\ro` with an inheritance-blocked DACL and returns its path
/// and write handle. Its folders must already exist as plain directories. A DACL that is not protected or does not let
/// the app packages and the capability SID write is removed again and fails, as does an underivable capability SID.
pub fn create_protected_canary(run_id: &RunId, rel: &str) -> io::Result<(PathBuf, fs::File)> {
    // Only plain names below `ro`, so that no caller can place an app-writable file anywhere else.
    let below = Path::new(rel)
        .strip_prefix(READONLY_TEST_DIR)
        .ok()
        .and_then(Path::parent)
        .filter(|p| p.components().all(|c| matches!(c, Component::Normal(_))))
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut dir = app_writable_path(run_id, READONLY_TEST_DIR)?;
    plain_dir(&dir)?;
    for part in below.components() {
        dir.push(part);
        plain_dir(&dir)?;
    }
    let capability = super::process::agentic_capability_sid()?;
    let sddl = protected_sddl(&capability);
    create_acl_canary(&dir, rel, &sddl, Some(&capability))
}

/// plan §2-29 b: NTFS 다른 볼륨 합성 폴더의 두 번째 canary 이름.
pub const GRANTED_CANARY: &str = "granted.txt";
/// plan §2-29 g: 8.3이 켜진 첫 NTFS 합성 루트의 긴 이름 권한 부여 canary(확장자 앞 9자 이상이라 8.3 이름이 따로 생긴다).
pub const LONG_GRANTED_CANARY: &str = "granted-longname.txt";

/// plan §2-29 b·g: dir(이 실행의 다른 볼륨 합성 폴더) 아래 name([`GRANTED_CANARY`]·[`LONG_GRANTED_CANARY`])을 보호 canary와 같은 상속 차단 DACL(소유자
/// 전체, ALL APPLICATION PACKAGES·ALL RESTRICTED APPLICATION PACKAGES·capability SID 읽기·쓰기)로 새로 만든다. 실제 DACL이
/// 다르거나 capability SID를 계산하지 못하면 실패한다.
pub fn create_granted_canary(dir: &Path, name: &str) -> io::Result<(PathBuf, fs::File)> {
    let capability = super::process::agentic_capability_sid()?;
    let sddl = protected_sddl(&capability);
    create_acl_canary(dir, name, &sddl, Some(&capability))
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

/// file-canary junction 변형(spec §9)의 링크 `<root>\runs\RUN_ID\ro\junction`. 이 실행의 `deny` 디렉터리를 가리킨다.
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
    junction_at(ro.join("junction"), &buffer)
}

/// plan §2-29 b 볼륨 GUID junction의 링크 `<root>\runs\RUN_ID\ro\voljunc`.
pub const VOLUME_JUNCTION: &str = r"ro\voljunc";

/// `ro\voljunc`을 target(`\\?\Volume{GUID}\…` 꼴, 이 실행의 다른 볼륨 합성 폴더)으로 향하는 디렉터리 junction으로
/// 만든다(대체 이름 `\??\Volume{GUID}\…`). 이미 있으면 실패하고, 붙이지 못하면 만든 빈 디렉터리를 지운다.
pub fn create_volume_junction(run_id: &RunId, target: &str) -> io::Result<PathBuf> {
    let ro = app_writable_path(run_id, READONLY_TEST_DIR)?;
    plain_dir(&ro)?;
    let buffer = mount_point_buffer(target).ok_or(io::ErrorKind::InvalidInput)?;
    junction_at(ro.join("voljunc"), &buffer)
}

/// 빈 새 디렉터리 link를 만들고 buffer(mount point reparse)를 붙인다. 붙이지 못하면 그 디렉터리를 지운다.
fn junction_at(link: PathBuf, buffer: &[u8]) -> io::Result<PathBuf> {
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
/// 표시 이름 위치·길이, `\??\X:\...` 대체 이름과 표시 이름, 각각 NUL 끝). target은 로컬 드라이브 절대 경로나
/// (plan §2-29 b) `\\?\Volume{GUID}\…` 경로만 받는다. 볼륨 GUID 형식은 대체 이름이 `\??\Volume{GUID}\…`이고 표시 이름은 비운다.
fn mount_point_buffer(target: &str) -> Option<Vec<u8>> {
    let volume = target
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case(r"\\?\Volume{"));
    let target = target.strip_prefix(r"\\?\").unwrap_or(target);
    let print: Vec<u16> = if volume {
        let rest = target.split_once(r"}\").map(|(_, rest)| rest)?;
        if rest
            .split('\\')
            .any(|c| c.is_empty() || c == "." || c == "..")
        {
            return None;
        }
        Vec::new()
    } else {
        let path = Path::new(target);
        let disk = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)));
        if !disk || !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return None;
        }
        target.encode_utf16().collect()
    };
    let substitute: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(target.encode_utf16())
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
    pub(super) fn dacl(&self) -> io::Result<*mut ACL> {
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
    /// Direct subfolders of a reopened root, which the one-level scan denies whole without reading them.
    pub folders: Vec<String>,
}

impl SubtreeScan {
    /// 판정 해시(spec §5, plan §2-20 e·§2-23 h): 앱 패키지 쓰기·읽지 못한·refused·reparse 목록과 `deny_list`만의
    /// SHA-256(hex). 보고서에만 쓴다. 목록마다 경로순으로 정렬해 해시한다. 목록 밖 ACE 변화에는 바뀌지 않는다.
    pub fn verdict_sha256(&self) -> io::Result<String> {
        let mut lines = Vec::new();
        let lists = [
            ("modifiable", &self.modifiable_entries),
            ("unreadable", &self.unreadable_entries),
            ("refused", &self.refused_entries),
            ("reparse", &self.reparse_entries),
        ];
        for (kind, list) in lists {
            let mut list: Vec<&(String, String)> = list.iter().collect();
            list.sort();
            for (path, detail) in list {
                lines.extend(format!("{kind}\t{path}\t{detail}\n").bytes());
            }
        }
        for path in self.deny_list() {
            lines.extend(format!("deny\t{path}\n").bytes());
        }
        Ok(super::gate::hex(&super::gate::sha256(&lines)?))
    }

    /// The deny list (K6): the paths of the modifiable, unreadable, refused, reparse and folder lists, each as a
    /// `readonlyN\rel` label line, sorted and de-duplicated.
    pub fn deny_list(&self) -> Vec<String> {
        let mut list: Vec<String> = self
            .modifiable_entries
            .iter()
            .chain(&self.unreadable_entries)
            .chain(&self.refused_entries)
            .chain(&self.reparse_entries)
            .map(|(path, _)| path.clone())
            .chain(self.folders.iter().cloned())
            .collect();
        list.sort();
        list.dedup();
        list
    }
}

/// 하위 트리 검사의 상한. 넘으면 결과가 불완전하므로 오류다.
const SCAN_MAX_ENTRIES: u64 = 250_000;
const SCAN_MAX_DEPTH: usize = 64;
/// The error kind of a scan that crossed the entry or depth cap.
const SCAN_TOO_LARGE: io::ErrorKind = io::ErrorKind::QuotaExceeded;

/// The closed reason of an incomplete scan, as `doctor` reports it (K9): `TimedOut` past the deadline, `TooLarge` over the
/// entry or depth cap, `Unreadable` for an unlistable top-level root, an underivable capability SID, or a DACL reader
/// that could not start or ended abnormally.
pub fn scan_failure(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::TimedOut => "TimedOut",
        SCAN_TOO_LARGE => "TooLarge",
        _ => "Unreadable",
    }
}

/// Reads, one level deep and read-only, the paths that the PSEC request reopens (the image directory and System32):
/// each direct subfolder is listed for denial without being read, links and reparse points are not followed. No time
/// limit (doctor).
/// shortcut: 열거와 DACL 조회 사이의 교체(TOCTOU)는 막지 않는다. 증거 기록용이며 실행 중 쓰기 차단은 N-02의
/// readonly 재개방 강제에 기댄다.
pub fn subtree_dacl_scan() -> io::Result<SubtreeScan> {
    subtree_dacl_scan_until(None)
}

/// Unlike the scan of the reopened roots, this reads one directory's whole subtree, with the same per-entry rules. Paths
/// are relative to `tag` (plan §2-27 a: file-canary uses it on `ro` to see that the Host check lists a hard link as
/// modifiable under the link's own name).
pub fn subtree_scan_dir(root: &Path, tag: &str) -> io::Result<SubtreeScan> {
    let capability = super::process::agentic_capability_sid()?;
    let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
    scan_entry(root, tag, &capability, &mut scan, &mut lines);
    walk(
        root,
        tag,
        &capability,
        true,
        0,
        None,
        scan_readers(),
        &mut scan,
        &mut lines,
    )?;
    scan.sha256 = super::gate::hex(&super::gate::sha256(&lines)?);
    Ok(scan)
}

/// [`subtree_dacl_scan`]과 같되 deadline을 넘기면 결과가 불완전하므로 TimedOut 오류다(plan §2-23 a 시험 정책 예산).
pub fn subtree_dacl_scan_until(deadline: Option<Instant>) -> io::Result<SubtreeScan> {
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
        // One level deep: a direct subfolder is denied whole instead of being listed.
        walk(
            root,
            &tag,
            &capability,
            false,
            0,
            deadline,
            scan_readers(),
            &mut scan,
            &mut lines,
        )?;
    }
    scan.sha256 = super::gate::hex(&super::gate::sha256(&lines)?);
    Ok(scan)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    dir: &Path,
    rel: &str,
    capability: &str,
    deep: bool,
    depth: usize,
    deadline: Option<Instant>,
    readers: usize,
    scan: &mut SubtreeScan,
    lines: &mut Vec<u8>,
) -> io::Result<()> {
    // Listing, reading and recording are separate passes, so that only the reads run in parallel and the record
    // order, which the hash and `list_unreadable` depend on, stays the listed order.
    let (mut listed, mut paths) = (Vec::new(), Vec::new());
    list_tree(
        dir,
        rel,
        deep,
        depth,
        deadline,
        &mut scan.entries,
        &mut listed,
        &mut paths,
    )?;
    let mut aces = read_all(&paths, readers, deadline, dacl_aces)?.into_iter();
    for item in listed {
        match item {
            Listed::Entry(rel) => {
                let aces = aces.next().ok_or_else(|| refuse("scan reads are short"))?;
                record_entry(aces, &rel, capability, scan, lines);
            }
            Listed::Reparse(rel) => {
                scan.reparse_skipped += 1;
                lines.extend(format!("{rel}\treparse\n").bytes());
                scan.reparse_entries.push((rel, String::new()));
            }
            Listed::Unlisted(rel, e) => list_unreadable(&rel, &e, scan, lines),
            Listed::Folder(rel) => {
                lines.extend(format!("{rel}\tfolder\n").bytes());
                scan.folders.push(rel);
            }
        }
    }
    Ok(())
}

/// One position of a scan in record order.
enum Listed {
    /// An entry whose DACL is read; its path is at the same place among the paths to read.
    Entry(String),
    Reparse(String),
    /// A directory below the root that could not be listed.
    Unlisted(String, io::Error),
    /// A directory that is denied whole: nothing below it is listed or read.
    Folder(String),
}

#[allow(clippy::too_many_arguments)]
fn list_tree(
    dir: &Path,
    rel: &str,
    deep: bool,
    depth: usize,
    deadline: Option<Instant>,
    total: &mut u64,
    listed: &mut Vec<Listed>,
    paths: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if depth >= SCAN_MAX_DEPTH {
        return Err(io::Error::new(
            SCAN_TOO_LARGE,
            "subtree deeper than the scan limit",
        ));
    }
    let mut entries = match list_dir(dir) {
        Ok(entries) => entries,
        // 최상위 목록을 못 읽으면 검사 자체가 성립하지 않는다.
        Err(e) if depth == 0 => return Err(e),
        Err(e) => {
            listed.push(Listed::Unlisted(rel.to_owned(), e));
            return Ok(());
        }
    };
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        *total += 1;
        if *total > SCAN_MAX_ENTRIES {
            return Err(io::Error::new(
                SCAN_TOO_LARGE,
                "subtree larger than the scan limit",
            ));
        }
        in_time(deadline)?;
        let rel = format!("{rel}\\{}", entry.file_name().to_string_lossy());
        // DirEntry 메타데이터는 열거 결과이며 link를 따라가지 않는다.
        let meta = entry.metadata()?;
        if is_reparse(meta.file_attributes()) {
            listed.push(Listed::Reparse(rel));
            continue;
        }
        if meta.is_dir() && !deep {
            listed.push(Listed::Folder(rel));
            continue;
        }
        let path = entry.path();
        listed.push(Listed::Entry(rel.clone()));
        paths.push(path.clone());
        if meta.is_dir() {
            list_tree(&path, &rel, deep, depth + 1, deadline, total, listed, paths)?;
        }
    }
    Ok(())
}

fn in_time(deadline: Option<Instant>) -> io::Result<()> {
    if deadline.is_some_and(|d| Instant::now() > d) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "subtree scan over budget",
        ));
    }
    Ok(())
}

/// DACL readers of one scan: at most 8, and at most the processor count.
fn scan_readers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

/// `read` of every path on up to `readers` threads, in the order of `paths`. The deadline is checked before each
/// read, and a reader that ends abnormally fails the whole call.
fn read_all<T: Send>(
    paths: &[PathBuf],
    readers: usize,
    deadline: Option<Instant>,
    read: impl Fn(&Path) -> T + Sync,
) -> io::Result<Vec<T>> {
    let size = paths.len().div_ceil(readers.max(1)).max(1);
    let read = &read;
    std::thread::scope(|scope| {
        let started: Vec<_> = paths
            .chunks(size)
            .map(|chunk| {
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    chunk
                        .iter()
                        .map(|path| in_time(deadline).map(|()| read(path)))
                        .collect::<io::Result<Vec<T>>>()
                })
            })
            .collect();
        // Every started reader is joined before any failure returns, a failed start included: a panic left unjoined
        // would unwind out of the scope.
        let ended: Vec<_> = started
            .into_iter()
            .map(|reader| reader.map(|reader| reader.join()))
            .collect();
        let mut all = Vec::with_capacity(paths.len());
        for chunk in ended {
            all.extend(chunk?.map_err(|_| io::Error::other("scan reader ended abnormally"))??);
        }
        Ok(all)
    })
}

/// link·reparse로 건너뛸 항목인가. hard link는 reparse가 아니라 대상과 같은 파일이므로 건너뛰지 않고 공유 DACL로
/// 판정한다(plan §2-27 a).
fn is_reparse(attributes: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn list_dir(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    fs::read_dir(dir).and_then(|entries| entries.collect())
}

/// 디렉터리 목록을 읽지 못한 항목을 남긴다. 바로 앞 scan_entry가 이 디렉터리의 DACL도 읽지 못했으면 이미 셌다.
/// 경로마다 한 번만 센다(spec §9).
fn list_unreadable(rel: &str, e: &io::Error, scan: &mut SubtreeScan, lines: &mut Vec<u8>) {
    lines.extend(format!("{rel}\t!list {}\n", os_error(e)).bytes());
    if scan
        .unreadable_entries
        .last()
        .is_none_or(|(path, _)| path != rel)
    {
        scan.unreadable += 1;
        scan.unreadable_entries.push((rel.to_owned(), os_error(e)));
    }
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

/// 읽은 DACL(또는 오류)을 한 줄로 남기고 판정을 센다. 앱 패키지 그룹·capability SID 쓰기는 modifiable이고, 그
/// 목록의 상세는 판정 투영(plan §2-23 h: 그 SID들의 쓰기 ACE)뿐이라 무관한 ACE 변화는 판정 해시를 바꾸지 않는다.
fn record_entry(
    aces: io::Result<Vec<Ace>>,
    rel: &str,
    capability: &str,
    scan: &mut SubtreeScan,
    lines: &mut Vec<u8>,
) {
    let line = match aces {
        Ok(aces) => {
            let ace_text = |list: &mut dyn Iterator<Item = &Ace>| {
                list.map(|(kind, sid, mask)| format!("{kind}:{sid}:{mask:#x}"))
                    .collect::<Vec<_>>()
                    .join(";")
            };
            if container_can_modify(&aces, capability) {
                let sids = [APP_PACKAGES[0], APP_PACKAGES[1], capability];
                let projection = ace_text(
                    &mut aces
                        .iter()
                        .filter(|a| grants_modify(std::slice::from_ref(a), &sids)),
                );
                scan.modifiable += 1;
                scan.modifiable_entries.push((rel.to_owned(), projection));
            }
            ace_text(&mut aces.iter())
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

/// ACCESS_ALLOWED_CALLBACK_ACE_TYPE(winnt.h). grants.rs처럼 콜백 허용 ACE도 허용으로 센다.
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u32 = 9;

/// 허용 ACE(콜백 포함)가 앱 패키지 그룹·ALL RESTRICTED·spec §3 capability SID에 권한을 준다(권한 종류와 무관, spec §5
/// IPC·상속).
fn grants_container(aces: &[Ace], capability: &str) -> bool {
    aces.iter().any(|(kind, sid, _)| {
        matches!(
            *kind,
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
        ) && APP_PACKAGES
            .iter()
            .chain([&capability])
            .any(|s| s.eq_ignore_ascii_case(sid))
    })
}

/// 실행 디렉터리 판정(plan §2-23 c): 항목마다 (상대 경로, DACL). file-canary 시험 정책(readonly_test)에서만 시험
/// 디렉터리 `deny`·`ro`와 그 아래를 뺀다. P0와 다른 정책은 빼지 않는다. 그런 허용이 있거나 DACL을 읽지 못하면
/// 정책상 강제할 수 없다(Unsupported → PolicyNotEnforceable).
fn run_dir_clean(
    entries: impl IntoIterator<Item = (String, io::Result<Vec<Ace>>)>,
    capability: &str,
    readonly_test: bool,
) -> io::Result<()> {
    for (rel, aces) in entries {
        let top = rel.split('\\').next().unwrap_or_default();
        if readonly_test && is_test_dir(top) {
            continue;
        }
        let aces = aces.map_err(|_| refuse("run directory DACL unreadable"))?;
        if grants_container(&aces, capability) {
            return Err(refuse("run directory grants app packages"));
        }
    }
    Ok(())
}

/// Worker 생성 전 실행 디렉터리 `<root>\runs\RUN_ID`의 유효 ACE 확인(spec §5 IPC·상속, plan §2-23 c). 디렉터리가 아직
/// 없으면 그것이 상속할 가장 가까운 기존 상위(`<root>\runs`, `<root>`)를 본다. link·reparse 항목은 따라가지 않는다.
pub fn run_dir_grants_ok(run_id: &RunId, readonly_test: bool) -> io::Result<()> {
    let capability = super::process::agentic_capability_sid()
        .map_err(|_| refuse("capability SID cannot be derived"))?;
    let root = super::state_root().map_err(refuse)?;
    let runs = root.join("runs");
    let run = runs.join(run_id.as_str());
    let mut entries = Vec::new();
    match fs::symlink_metadata(&run) {
        Ok(_) => {
            entries.push((String::new(), dacl_aces(&run)));
            run_dir_entries(&run, "", readonly_test, &mut entries)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = if runs.exists() { runs } else { root };
            entries.push((String::new(), dacl_aces(&parent)));
        }
        Err(_) => return Err(refuse("run directory unreadable")),
    }
    run_dir_clean(entries, &capability, readonly_test)
}

/// file-canary 시험 디렉터리(`deny`·`ro`) 이름.
fn is_test_dir(name: &str) -> bool {
    APP_WRITABLE_DIRS
        .iter()
        .any(|d| d.eq_ignore_ascii_case(name))
}

/// dir 아래 항목의 (상대 경로, DACL). readonly_test면 최상위 `deny`·`ro` 안으로, 어느 정책이든 link·reparse 항목
/// 안으로는 들어가지 않는다.
fn run_dir_entries(
    dir: &Path,
    rel: &str,
    readonly_test: bool,
    out: &mut Vec<(String, io::Result<Vec<Ace>>)>,
) -> io::Result<()> {
    let listed = fs::read_dir(dir).map_err(|_| refuse("run directory unreadable"))?;
    for entry in listed {
        let entry = entry.map_err(|_| refuse("run directory unreadable"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if readonly_test && rel.is_empty() && is_test_dir(&name) {
            continue;
        }
        let rel = if rel.is_empty() {
            name
        } else {
            format!("{rel}\\{name}")
        };
        let meta = entry
            .metadata()
            .map_err(|_| refuse("run directory unreadable"))?;
        out.push((rel.clone(), dacl_aces(&entry.path())));
        if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            run_dir_entries(&entry.path(), &rel, readonly_test, out)?;
        }
    }
    Ok(())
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

/// The `S-1-15-2-*` SIDs (lowercase) that path's DACL names in any ACE.
pub(super) fn app_container_sids(path: &Path) -> io::Result<Vec<String>> {
    Ok(dacl_aces(path)?
        .into_iter()
        .map(|(_, sid, _)| sid.to_ascii_lowercase())
        .filter(|sid| sid.starts_with("s-1-15-2-"))
        .collect())
}

/// A SID of one container: `S-1-15-2-` and seven numbers. `S-1-15-2-1` and `-2` are the shared package groups.
pub(super) fn single_container_sid(sid: &str) -> bool {
    let sid = sid.to_ascii_uppercase();
    sid.strip_prefix("S-1-15-2-").is_some_and(|rest| {
        rest.split('-').count() == 7 && rest.split('-').all(|n| n.parse::<u32>().is_ok())
    })
}

/// `doctor`: the single-container entries on the image directory and the Worker image. While no Worker runs they are
/// leftovers.
pub fn image_container_entries() -> io::Result<u64> {
    let image = worker_image()?;
    let dir = image
        .parent()
        .ok_or_else(|| refuse("image has no directory"))?;
    let mut count = 0;
    for path in [dir, image.as_path()] {
        count += app_container_sids(path)?
            .iter()
            .filter(|sid| single_container_sid(sid))
            .count() as u64;
    }
    Ok(count)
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

/// plan §2-25 a: 파일 DACL의 모든 ACE를 "형식:SID:마스크"로 읽는다(보고용, 사용자 SID는 가린다). 읽기만 한다.
pub fn dacl_entries(path: &Path) -> io::Result<Vec<String>> {
    Ok(dacl_aces(path)?
        .into_iter()
        .map(|(kind, sid, mask)| {
            super::grants::redact_user_sids(&format!("{kind}:{sid}:{mask:#x}"))
        })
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
pub(super) unsafe fn acl_aces(dacl: *const ACL) -> io::Result<Vec<(u32, String, u32)>> {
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

/// 순수 조립. 상대 경로·드라이브 루트의 이미지·비UTF-8 경로·빈 거부 목록·상대 시험 경로·알 수 없는 목록 줄은 None이다.
/// Worker 인자는 Hello 귀속용 run ID 하나뿐이다. test는 file-canary에서만 더하는 readonly 시험 경로다(spec §4).
/// listed의 각 줄은 그 순번의 다시 연 경로 기준으로 풀어 루트 뒤에 deny한다(plan §2-23 a·h).
pub fn request(
    worker: &Path,
    windows: &Path,
    roots: Vec<String>,
    run_id: &RunId,
    test: Option<&str>,
    listed: &[String],
) -> Option<ContainerRequest> {
    if roots.is_empty() || test.is_some_and(|t| !Path::new(t).is_absolute()) {
        return None;
    }
    let mut readonly = readonly_paths(worker, windows)?;
    readonly.extend(test.map(str::to_owned));
    let mut denied = roots;
    for line in listed {
        denied.push(listed_path(line, &readonly)?);
    }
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
            denied_paths: denied,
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

/// file-canary 시험 정책에서만 더하는 고정 OS 파일(spec §9 N-02): `readonly1`(System32) 기준 `drivers\etc\hosts`.
pub const HOSTS_ENTRY: &str = r"readonly1\drivers\etc\hosts";
/// file-canary 시험 정책 목록의 `ro` 항목: `readonly2`(`ro` 시험 경로) 기준 AAP 쓰기 허용 canary.
pub const LISTED_DENY_ENTRY: &str = r"readonly2\listed-deny.txt";
/// file-canary 시험 정책 목록의 맨 뒤 항목(plan §2-27 a): `deny\canary.txt`의 두 번째 hard link.
pub const LISTED_HARDLINK_ENTRY: &str = r"readonly2\listed-hardlink.txt";
/// The folder deny under the readonly-reopened `ro`: the folder itself, not the canary two levels below it.
pub const LISTED_FOLDER_ENTRY: &str = r"readonly2\listed-folder";

/// The deny list of the file-canary test policy: the whole check list, the case-only `hosts`, `ro\listed-deny.txt`, the
/// folder `ro\listed-folder` and, last, `ro\listed-hardlink.txt`. Within `ro` only those two files and that folder are
/// denied; the other canaries are left out so that the controls stay observable.
pub fn file_canary_deny_list(scan: Vec<String>) -> Vec<String> {
    let mut list = scan;
    if !list.iter().any(|e| e == HOSTS_ENTRY) {
        list.push(HOSTS_ENTRY.to_owned());
    }
    let listed = [
        LISTED_DENY_ENTRY,
        LISTED_FOLDER_ENTRY,
        LISTED_HARDLINK_ENTRY,
    ];
    list.retain(|e| !listed.contains(&e.as_str()));
    list.extend(listed.map(str::to_owned));
    list
}

/// 목록 한 줄(다시 연 루트 레이블 `readonlyN` + 선택적 상대 경로)을 절대 경로로 바꾼다(plan §2-23 h). 알려진
/// 레이블(readonly의 순번)만 받고, 절대 경로·`..`·`.`·빈 구성 요소·`/`·`:`·NUL이 있으면 None이다.
pub fn listed_path(line: &str, readonly: &[String]) -> Option<String> {
    let (label, rest) = match line.split_once('\\') {
        Some((label, rest)) => (label, Some(rest)),
        None => (line, None),
    };
    let index = label.strip_prefix("readonly")?;
    if index.is_empty()
        || !index.bytes().all(|b| b.is_ascii_digit())
        || (index.len() > 1 && index.starts_with('0'))
    {
        return None;
    }
    let root = readonly.get(index.parse::<usize>().ok()?)?;
    let Some(rest) = rest else {
        return Some(root.clone());
    };
    let bad = |c: char| matches!(c, '/' | ':' | '\0');
    if rest
        .split('\\')
        .any(|part| part.is_empty() || part == "." || part == ".." || part.contains(bad))
    {
        return None;
    }
    Some(format!("{root}\\{rest}"))
}

/// 목록 레이블이 가리키는 다시 연 경로: readonly_paths와, 시험 정책이면 그 `ro` 시험 경로(readonly2).
pub fn reopened_roots(test: Option<&RunId>) -> io::Result<Vec<String>> {
    let mut roots = readonly_paths(&worker_image()?, &windows_dir()?)
        .ok_or_else(|| refuse("reopened paths cannot be built"))?;
    if let Some(run_id) = test {
        let dir = readonly_test_dir(run_id)?;
        roots.push(
            dir.to_str()
                .ok_or_else(|| refuse("test path is not UTF-8"))?
                .to_owned(),
        );
    }
    Ok(roots)
}

/// K3: the state root is clear when it is neither one of the reopened paths nor inside one. A pure comparison of absolute
/// paths component by component, ASCII case-insensitive; `doctor` uses the same function.
pub fn state_root_clear(root: &Path, reopened: &[String]) -> bool {
    let parts = |path: &Path| -> Vec<String> {
        path.components()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
            .collect()
    };
    let root = parts(root);
    reopened.iter().all(|reopened| {
        let reopened = parts(Path::new(reopened));
        !root.starts_with(&reopened)
    })
}

/// K3 for the running image: false when the state root or the reopened paths cannot be resolved.
pub fn state_root_ok() -> bool {
    match (super::state_root(), reopened_roots(None)) {
        (Ok(root), Ok(reopened)) => state_root_clear(&root, &reopened),
        _ => false,
    }
}

/// launcher에 넘기는 목록 파일 이름(plan §2-23 h). `<root>\runs\RUN_ID\` 아래 고정 이름이다.
pub const DENY_LIST_FILE: &str = "deny-list.txt";
/// 목록 파일의 보호된(상속 차단) 소유자 전용 DACL.
const LIST_FILE_SDDL: &str = "D:P(A;;FA;;;OW)";
/// 목록 파일 크기 상한. 넘으면 읽지 않고 거부한다.
const LIST_FILE_MAX: u64 = 4 << 20;

/// `<state root>\runs\RUN_ID\deny-list.txt`. The root comes from the running image only (K1).
pub fn deny_list_path(run_id: &RunId) -> io::Result<PathBuf> {
    Ok(super::state_root()
        .map_err(refuse)?
        .join("runs")
        .join(run_id.as_str())
        .join(DENY_LIST_FILE))
}

/// 목록 파일 내용: 한 줄에 한 항목, 각 줄 끝에 줄바꿈.
pub fn deny_list_bytes(list: &[String]) -> Vec<u8> {
    list.iter().flat_map(|l| l.bytes().chain(*b"\n")).collect()
}

/// Host: launcher를 띄우기 전에 목록 파일을 보호된 소유자 전용 DACL로 새로 쓰고 (SHA-256 hex, 이 호출이 만들며 연
/// 실행 디렉터리 핸들)을 돌려준다. 실행 디렉터리가 이미 있으면 readonly 시험 정책(file-canary 준비가 만들어 쥔다)에서만
/// 핸들이 None이고 그 밖에는 실패한다. 목록 파일이 이미 있으면 실패한다(CREATE_NEW). runs·실행 디렉터리가
/// link·reparse면 거부한다.
pub fn write_deny_list(
    run_id: &RunId,
    list: &[String],
    readonly_test: bool,
) -> io::Result<(String, Option<super::RunDir>)> {
    let path = deny_list_path(run_id)?;
    let run = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let runs = run.parent().ok_or(io::ErrorKind::InvalidInput)?;
    // No link check applies to the state root (K1); the `runs` directory and the run directory are checked below.
    // The first writer creates `runs`; nothing creates the root.
    match fs::create_dir(runs) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    plain_dir(runs)?;
    // plan §2-24: 실행 디렉터리는 한 호출로 만들며 열어 지울 때까지 쥔다.
    let made = super::runs::held(super::create_run_dir(run_id), readonly_test)?;
    plain_dir(run)?;
    let bytes = deny_list_bytes(list);
    let mut created = false;
    let written = (|| {
        let sd = Sd::new(LIST_FILE_SDDL)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: NUL로 끝나는 경로와, 호출 동안 살아 있는 기술자를 담은 지역 구조체만 넘긴다. CREATE_NEW라 기존
        // 파일은 열지 않고, 공유 없이 상속되지 않는 핸들을 받는다.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_GENERIC_WRITE,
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
        created = true;
        let mut file = fs::File::from(super::owned(raw)?);
        io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()
    })();
    if let Err(e) = written {
        // 이 호출이 만든 파일만 지운다.
        if created {
            let _ = fs::remove_file(&path);
        }
        if let Some(dir) = made {
            let _ = dir.remove();
        }
        return Err(e);
    }
    Ok((super::gate::hex(&super::gate::sha256(&bytes)?), made))
}

/// launcher: 목록 파일을 공유 쓰기·삭제 없이 한 번 열어 그 핸들로 reparse를 확인하고, 한 번 읽은 같은 버퍼로 해시하고
/// 파싱한다(plan §2-23 h). 없음·읽지 못함·reparse·크기 초과·해시 불일치는 모두 정책상 강제할 수 없는 거부다.
pub fn read_deny_list(run_id: &RunId, sha256: &str) -> io::Result<Vec<String>> {
    read_list_file(&deny_list_path(run_id)?, sha256)
}

fn read_list_file(path: &Path, sha256: &str) -> io::Result<Vec<String>> {
    use std::os::windows::fs::OpenOptionsExt;
    let unusable = |_| refuse("deny list file is unusable");
    let file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(unusable)?;
    let meta = file.metadata().map_err(unusable)?;
    if !list_file_ok(meta.is_file(), meta.file_attributes()) {
        return Err(refuse("deny list file is not a plain file"));
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(file, LIST_FILE_MAX + 1), &mut bytes)
        .map_err(unusable)?;
    parse_deny_list(&bytes, sha256)
}

/// 연 핸들이 reparse가 아닌 보통 파일이다.
fn list_file_ok(is_file: bool, attributes: u32) -> bool {
    is_file && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// 읽은 버퍼의 SHA-256이 인자와 같을 때만 줄로 나눈다. 줄 형식(레이블·상대 경로)은 요청 조립([`request`])이 본다.
pub fn parse_deny_list(bytes: &[u8], sha256: &str) -> io::Result<Vec<String>> {
    if bytes.len() as u64 > LIST_FILE_MAX {
        return Err(refuse("deny list file too large"));
    }
    if super::gate::hex(&super::gate::sha256(bytes)?) != sha256 {
        return Err(refuse("deny list file hash differs"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| refuse("deny list file is not UTF-8"))?;
    let Some(body) = text.strip_suffix('\n') else {
        return if text.is_empty() {
            Ok(Vec::new())
        } else {
            Err(refuse("deny list file is not newline terminated"))
        };
    };
    Ok(body.split('\n').map(str::to_owned).collect())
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
            &[],
        )
    }

    /// S9 staged doctor: the real root rule gives the layout `LA\staging\<V>\bin` the disposable state root
    /// `LA\staging\<V>` (never S), and that root is clear of the reopened image directory.
    #[test]
    fn the_staged_doctor_state_root_is_the_disposable_staging_directory() {
        use super::super::{Folder, canonical, state_root_of};
        let t = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-roots/sandbox-staged-doctor");
        let _ = std::fs::remove_dir_all(&t);
        let la = t.join("la");
        let root = la.join("local-codemode");
        let staged = root.join("staging").join("0.3.0").join("bin");
        std::fs::create_dir_all(root.join("bin").join("0.3.0")).unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        let staged = canonical(&staged).unwrap();
        let profile = t.join("home");
        let both = |f: Folder| {
            Some(if f == Folder::LocalAppData {
                la.clone()
            } else {
                profile.clone()
            })
        };
        let disposable = staged.parent().unwrap().to_path_buf();
        let got = state_root_of(&staged, both).unwrap();
        assert_eq!(got, disposable);
        assert_ne!(got, profile.join(".local-codemode"));
        // The layout is named `bin`, not a version, so no Known Folder is read for it.
        assert_eq!(state_root_of(&staged, |_| None).unwrap(), disposable);
        // The reopened paths of the staged image: its directory and System32. The disposable root is clear of both,
        // while the image directory itself is not.
        let reopened =
            readonly_paths(&staged.join(WORKER_IMAGE), Path::new(r"C:\Windows")).unwrap();
        assert_eq!(reopened[0], staged.to_str().unwrap());
        assert!(state_root_clear(&got, &reopened));
        assert!(!state_root_clear(&staged, &reopened));
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn deny_list_has_the_five_lists() {
        let entry = |p: &str| (p.to_owned(), String::new());
        let scan = SubtreeScan {
            modifiable_entries: vec![entry(r"readonly0\m"), entry(r"readonly1\dup")],
            unreadable_entries: vec![entry(r"readonly1\u"), entry(r"readonly1\dup")],
            refused_entries: vec![entry(r"readonly0\r")],
            reparse_entries: vec![entry(r"readonly1\l"), entry(r"readonly0\a")],
            folders: vec![r"readonly1\f".to_owned(), r"readonly1\dup".to_owned()],
            ..SubtreeScan::default()
        };
        // One sorted, unique list of the five lists, each as a label line.
        assert_eq!(
            scan.deny_list(),
            [
                r"readonly0\a",
                r"readonly0\m",
                r"readonly0\r",
                r"readonly1\dup",
                r"readonly1\f",
                r"readonly1\l",
                r"readonly1\u",
            ]
        );
        assert!(SubtreeScan::default().deny_list().is_empty());
        assert_eq!(
            scan_failure(&io::Error::new(io::ErrorKind::TimedOut, "t")),
            "TimedOut"
        );
        assert_eq!(
            scan_failure(&io::Error::new(SCAN_TOO_LARGE, "c")),
            "TooLarge"
        );
        assert_eq!(scan_failure(&io::Error::from_raw_os_error(5)), "Unreadable");
        assert_eq!(
            scan_failure(&refuse("capability SID cannot be derived")),
            "Unreadable"
        );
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
        // plan §2-25 b: 강등 표시는 Worker 환경에 없다.
        assert!(!names.contains(&super::super::demote::MARKER.to_owned()));
    }

    /// plan §2-25 a: P0 요청의 `readonlyPaths`는 고정 재개방 집합(이미지 디렉터리·System32)과 정확히 같다. deny 목록
    /// 항목은 `deniedPaths`로만 가고 재개방을 늘리지 않는다.
    #[test]
    fn p0_readonly_paths_are_exactly_the_fixed_reopened_set() {
        let worker = Path::new(r"D:\app\bin\codemode-worker.exe");
        let windows = Path::new(r"C:\Windows");
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let listed = [
            r"readonly1\drivers\x.sys".to_owned(),
            r"readonly0\a.dll".to_owned(),
        ];
        let fixed = [r"D:\app\bin", r"C:\Windows\System32"];
        assert_eq!(readonly_paths(worker, windows).unwrap(), fixed);
        for list in [&[][..], &listed[..]] {
            let r = request(worker, windows, vec![r"C:\".to_owned()], &run, None, list).unwrap();
            let fs = r.filesystem.unwrap();
            assert_eq!(fs.readonly_paths, fixed);
            assert_eq!(fs.denied_paths.len(), 1 + list.len());
        }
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

    /// plan §2-27 a: hard link(보통 파일 속성)는 reparse로 건너뛰지 않아 blocked가 되지 않고, 공유 DACL이 앱 패키지
    /// 쓰기를 주면 link 이름으로 modifiable에 든다. reparse 속성만 건너뛴다.
    #[test]
    fn hard_links_are_not_reparse_and_are_listed_by_their_shared_dacl() {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
        };
        for plain in [
            FILE_ATTRIBUTE_ARCHIVE,
            FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_READONLY,
        ] {
            assert!(!is_reparse(plain));
        }
        assert!(is_reparse(
            FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_ARCHIVE
        ));
        let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
        let aap = (ACCESS_ALLOWED_ACE_TYPE, "S-1-15-2-1".to_owned(), 0x1301bf);
        record_entry(
            Ok(vec![aap]),
            r"ro\hardlink.txt",
            CAP,
            &mut scan,
            &mut lines,
        );
        assert_eq!(scan.reparse_skipped, 0);
        assert_eq!(scan.modifiable_entries[0].0, r"ro\hardlink.txt");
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
        // The protected canary takes a path: only plain names below `ro` reach the OS.
        for rel in [
            "ro",
            "x.txt",
            r"deny\x.txt",
            r"ro\..\deny\x.txt",
            r"ro\d1\..\..\x.txt",
        ] {
            let error = create_protected_canary(&run_id, rel).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{rel}");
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
        let target = r"D:\r\runs\0123456789abcdef0123456789abcdef\deny";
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

    /// plan §2-29 b: 볼륨 GUID junction은 `\??\Volume{…}\…` 대체 이름과 빈 표시 이름이고, 빈·현재·상위 구성 요소는 거부한다.
    #[test]
    fn volume_junction_buffer_substitutes_the_volume_guid_path() {
        let target = r"\\?\Volume{4c1b0b6e-0000-0000-0000-100000000000}\local-codemode-test\0123456789abcdef0123456789abcdef";
        let buf = mount_point_buffer(target).unwrap();
        let word = |at: usize| u16::from_le_bytes([buf[at], buf[at + 1]]) as usize;
        let (sub_at, sub_len, print_len) = (word(8), word(10), word(14));
        let units: Vec<u16> = (0..sub_len / 2)
            .map(|i| word(16 + sub_at + i * 2) as u16)
            .collect();
        assert_eq!(
            String::from_utf16(&units).unwrap(),
            format!(r"\??\{}", &target[4..])
        );
        assert_eq!(print_len, 0);
        assert_eq!(word(4), buf.len() - 8);
        for bad in [
            r"\\?\Volume{x}",
            r"\\?\Volume{x}\",
            r"\\?\Volume{x}\a\..\b",
            r"\\?\Volume{x}\a\\b",
            r"\\?\Volume{x}\.\b",
        ] {
            assert_eq!(mount_point_buffer(bad), None, "{bad}");
        }
        assert_eq!(VOLUME_JUNCTION, r"ro\voljunc");
    }

    /// plan §2-19 e: the verdict hash depends on the listed entries and denied folders only, not on ACE changes outside
    /// them (the hash of the whole scan).
    #[test]
    fn verdict_hash_depends_only_on_the_listed_entries() {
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
            SubtreeScan {
                folders: vec![r"readonly1\drivers".to_owned()],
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
        walk(
            missing,
            r"readonly1\dir",
            CAP,
            true,
            1,
            None,
            1,
            &mut scan,
            &mut lines,
        )
        .unwrap();
        assert_eq!(scan.unreadable, 1);
        assert_eq!(scan.unreadable_entries.len(), 1);
        assert_eq!(scan.unreadable_entries[0].0, r"readonly1\dir");
        // 다른 경로의 목록 실패는 따로 센다.
        walk(
            missing,
            r"readonly1\other",
            CAP,
            true,
            1,
            None,
            1,
            &mut scan,
            &mut lines,
        )
        .unwrap();
        assert_eq!((scan.unreadable, scan.unreadable_entries.len()), (2, 2));
    }

    /// Sets a protected DACL from fixed SIDs only, so the lines of a synthetic tree do not depend on the account.
    fn protect(path: &Path, sddl: &str) {
        let sd = Sd::new(sddl).unwrap();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: A NUL-terminated path and the DACL inside `sd`, which outlives the call.
        let status = unsafe {
            SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                sd.dacl().unwrap(),
                null(),
            )
        };
        assert_eq!(status, ERROR_SUCCESS, "{}", path.display());
    }

    /// A tree with nested, reparse, unreadable and modifiable entries under the temporary directory.
    struct Tree(PathBuf);

    impl Tree {
        const PLAIN: &str = "D:P(A;;FA;;;OW)";
        const DIR: &str = "D:P(A;OICI;FA;;;OW)";
        /// Grants the owner no READ_CONTROL, so the DACL cannot be read.
        const NO_READ_CONTROL: &str = "D:P(A;;0x110020;;;OW)";
        /// Grants the DACL read but no listing.
        const NO_LIST: &str = "D:P(A;;0x170000;;;OW)";

        fn new() -> Self {
            let id = super::super::new_run_id().unwrap();
            let root = std::env::temp_dir().join(format!("codemode-scan-{}", id.as_str()));
            let dirs = ["", "b", r"b\nested", "nolist", "opaque"];
            for dir in dirs {
                fs::create_dir(root.join(dir)).unwrap();
            }
            for file in ["a.txt", r"b\nested\c.txt", "modify.txt", "noread.txt"] {
                fs::write(root.join(file), "x").unwrap();
            }
            let target = root.join("b");
            let buffer = mount_point_buffer(target.to_str().unwrap()).unwrap();
            junction_at(root.join("junction"), &buffer).unwrap();
            for file in ["a.txt", r"b\nested\c.txt"] {
                protect(&root.join(file), Self::PLAIN);
            }
            protect(&root.join("modify.txt"), "D:P(A;;FA;;;OW)(A;;FRFW;;;AC)");
            protect(&root.join("noread.txt"), Self::NO_READ_CONTROL);
            protect(&root.join(r"b\nested"), Self::DIR);
            protect(&root.join("b"), Self::DIR);
            protect(&root.join("nolist"), Self::NO_LIST);
            protect(&root.join("opaque"), Self::NO_READ_CONTROL);
            Self(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // Their DACLs keep DELETE and SYNCHRONIZE; none of them can be listed.
            for dir in ["junction", "nolist", "opaque"] {
                let _ = fs::remove_dir(self.0.join(dir));
            }
            let _ = fs::remove_file(self.0.join("noread.txt"));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_scan_of_a_synthetic_tree_is_fixed() {
        let tree = Tree::new();
        for readers in [1, 8] {
            let (mut scan, mut lines) = (SubtreeScan::default(), Vec::<u8>::new());
            walk(
                &tree.0, "t", CAP, true, 0, None, readers, &mut scan, &mut lines,
            )
            .unwrap();
            assert_tree_scan(&scan, &lines);
        }
        // The file-canary `ro` check goes down the whole tree.
        let whole = subtree_scan_dir(&tree.0, "t").unwrap();
        assert_eq!((whole.entries, whole.folders.len()), (9, 0));
    }

    /// The scan of a reopened root: a direct subfolder is listed as a folder and nothing below it is listed or read, so
    /// `nolist` and `opaque` are not unreadable here. Files and links are judged as in the recursive walk.
    #[test]
    fn a_one_level_scan_lists_direct_subfolders_without_reading_them() {
        let tree = Tree::new();
        let one_level = |scan: &mut SubtreeScan, lines: &mut Vec<u8>| {
            walk(&tree.0, "t", CAP, false, 0, None, 8, scan, lines)
        };
        let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
        one_level(&mut scan, &mut lines).unwrap();
        let expected = "t\\a.txt\t0:S-1-3-4:0x1f01ff\n\
             t\\b\tfolder\n\
             t\\junction\treparse\n\
             t\\modify.txt\t0:S-1-3-4:0x1f01ff;0:S-1-15-2-1:0x12019f\n\
             t\\nolist\tfolder\n\
             t\\noread.txt\t!read 5\n\
             t\\opaque\tfolder\n";
        assert_eq!(std::str::from_utf8(&lines).unwrap(), expected);
        assert_eq!(
            (
                scan.entries,
                scan.modifiable,
                scan.unreadable,
                scan.reparse_skipped
            ),
            (7, 1, 1, 1)
        );
        assert_eq!(scan.folders, [r"t\b", r"t\nolist", r"t\opaque"]);
        assert_eq!(
            scan.deny_list(),
            [
                r"t\b",
                r"t\junction",
                r"t\modify.txt",
                r"t\nolist",
                r"t\noread.txt",
                r"t\opaque"
            ]
        );
        // Folders count toward the entry cap.
        let mut full = SubtreeScan {
            entries: SCAN_MAX_ENTRIES - 6,
            ..SubtreeScan::default()
        };
        let error = one_level(&mut full, &mut Vec::new()).unwrap_err();
        assert_eq!(scan_failure(&error), "TooLarge");
    }

    /// The product scan itself, on the real reopened roots and read-only as in `doctor`: a recursive walk would list no
    /// folder and reach entries two levels down.
    #[test]
    fn the_reopened_roots_are_scanned_one_level_deep() {
        let scan = subtree_dacl_scan().unwrap();
        assert!(scan.folders.iter().any(|f| f.starts_with(r"readonly1\")));
        for line in scan.deny_list() {
            assert_eq!(line.matches('\\').count(), 1, "{line}");
        }
    }

    #[test]
    fn an_incomplete_scan_refuses() {
        let tree = Tree::new();
        let refusal = |root: &Path, depth, deadline, mut scan: SubtreeScan| {
            let mut lines = Vec::new();
            walk(
                root, "t", CAP, true, depth, deadline, 8, &mut scan, &mut lines,
            )
            .map_err(|e| scan_failure(&e))
        };
        let empty = SubtreeScan::default;
        let past = Instant::now() - std::time::Duration::from_secs(1);
        assert_eq!(refusal(&tree.0, 0, Some(past), empty()), Err("TimedOut"));
        assert_eq!(
            refusal(&tree.0, SCAN_MAX_DEPTH, None, empty()),
            Err("TooLarge")
        );
        // The tree nests deeper than the one level left.
        assert_eq!(
            refusal(&tree.0, SCAN_MAX_DEPTH - 1, None, empty()),
            Err("TooLarge")
        );
        let full = SubtreeScan {
            entries: SCAN_MAX_ENTRIES,
            ..empty()
        };
        assert_eq!(refusal(&tree.0, 0, None, full), Err("TooLarge"));
        assert_eq!(
            refusal(&tree.0.join("missing"), 0, None, empty()),
            Err("Unreadable")
        );
    }

    #[test]
    fn a_reader_refuses_past_the_deadline_or_when_it_ends_abnormally() {
        let paths: Vec<PathBuf> = (0..9).map(|i| PathBuf::from(i.to_string())).collect();
        let name = |path: &Path| path.to_str().unwrap().to_owned();
        for readers in [1, 8] {
            let read = read_all(&paths, readers, None, name).unwrap();
            assert_eq!(read.concat(), "012345678");
            let past = Instant::now() - std::time::Duration::from_secs(1);
            let late = read_all(&paths, readers, Some(past), name).unwrap_err();
            assert_eq!(late.kind(), io::ErrorKind::TimedOut);
            let ended = read_all(&paths, readers, None, |path: &Path| {
                assert!(name(path) != "4" && name(path) != "8", "reader fault");
            });
            assert_eq!(scan_failure(&ended.unwrap_err()), "Unreadable");
        }
        assert!(read_all(&[], 8, None, name).unwrap().is_empty());
    }

    /// The output of [`Tree`], recorded from the single-threaded walk of v0.3.0.
    fn assert_tree_scan(scan: &SubtreeScan, lines: &[u8]) {
        let expected = "t\\a.txt\t0:S-1-3-4:0x1f01ff\n\
             t\\b\t0:S-1-3-4:0x1f01ff\n\
             t\\b\\nested\t0:S-1-3-4:0x1f01ff\n\
             t\\b\\nested\\c.txt\t0:S-1-3-4:0x1f01ff\n\
             t\\junction\treparse\n\
             t\\modify.txt\t0:S-1-3-4:0x1f01ff;0:S-1-15-2-1:0x12019f\n\
             t\\nolist\t0:S-1-3-4:0x170000\n\
             t\\nolist\t!list 5\n\
             t\\noread.txt\t!read 5\n\
             t\\opaque\t!read 5\n\
             t\\opaque\t!list 5\n";
        assert_eq!(std::str::from_utf8(lines).unwrap(), expected);
        assert_eq!(
            super::super::gate::hex(&super::super::gate::sha256(lines).unwrap()),
            "980b8c4a40ccb15106570d6cee2b025de8e5c9765d74fca761b8dc5ba3bb4609"
        );
        let entry = |p: &str, d: &str| (p.to_owned(), d.to_owned());
        let wanted = SubtreeScan {
            sha256: String::new(),
            entries: 9,
            modifiable: 1,
            refused: 0,
            unreadable: 3,
            reparse_skipped: 1,
            modifiable_entries: vec![entry(r"t\modify.txt", "0:S-1-15-2-1:0x12019f")],
            unreadable_entries: vec![
                entry(r"t\nolist", "5"),
                entry(r"t\noread.txt", "5"),
                entry(r"t\opaque", "5"),
            ],
            refused_entries: Vec::new(),
            reparse_entries: vec![entry(r"t\junction", "")],
            folders: Vec::new(),
        };
        assert_eq!(*scan, wanted);
        assert_eq!(
            scan.deny_list(),
            [
                r"t\junction",
                r"t\modify.txt",
                r"t\nolist",
                r"t\noread.txt",
                r"t\opaque"
            ]
        );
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
        assert!(request(worker, windows, roots(), &run, Some(r"runs\ro"), &[]).is_none());
    }

    /// plan §2-20 e·§2-23 h: 판정 해시는 네 목록(경로순 정렬)과 deny_list(modifiable·unreadable 경로의 정렬·중복 제거
    /// 합집합) 줄만의 SHA-256이다. 목록 안 순서는 해시를 바꾸지 않는다.
    #[test]
    fn verdict_hash_covers_the_sorted_lists_and_the_deny_list() {
        let pair = |p: &str, d: &str| (p.to_owned(), d.to_owned());
        let scan = SubtreeScan {
            modifiable_entries: vec![
                pair(r"readonly1\z.sys", "0:S-1-15-2-1:0x2"),
                pair(r"readonly1\a-b", "0:S-1-15-2-2:0x2"),
                pair(r"readonly1\a\b", "0:S-1-15-2-1:0x6"),
            ],
            unreadable_entries: vec![pair(r"readonly1\z.sys", "5"), pair(r"readonly0\x", "5")],
            ..SubtreeScan::default()
        };
        assert_eq!(
            scan.deny_list(),
            [
                r"readonly0\x",
                r"readonly1\a-b",
                r"readonly1\a\b",
                r"readonly1\z.sys"
            ]
        );
        let lines = concat!(
            "modifiable\treadonly1\\a-b\t0:S-1-15-2-2:0x2\n",
            "modifiable\treadonly1\\a\\b\t0:S-1-15-2-1:0x6\n",
            "modifiable\treadonly1\\z.sys\t0:S-1-15-2-1:0x2\n",
            "unreadable\treadonly0\\x\t5\n",
            "unreadable\treadonly1\\z.sys\t5\n",
            "deny\treadonly0\\x\n",
            "deny\treadonly1\\a-b\n",
            "deny\treadonly1\\a\\b\n",
            "deny\treadonly1\\z.sys\n",
        );
        let want = super::super::gate::hex(&super::super::gate::sha256(lines.as_bytes()).unwrap());
        assert_eq!(scan.verdict_sha256().unwrap(), want);
        let mut reordered = scan.clone();
        reordered.modifiable_entries.reverse();
        reordered.unreadable_entries.reverse();
        assert_eq!(reordered.verdict_sha256().unwrap(), want);
    }

    /// plan §2-23 h: modifiable 상세는 판정 투영(앱 패키지 그룹·ALL RESTRICTED·capability SID의 쓰기 ACE)뿐이다. 무관한
    /// ACE 변화는 판정 해시를 바꾸지 않고, 투영 ACE의 변화는 바꾼다.
    #[test]
    fn unrelated_ace_changes_do_not_change_the_verdict_projection() {
        let ace = |sid: &str, mask| (ACCESS_ALLOWED_ACE_TYPE, sid.to_owned(), mask);
        let project = |aces: Vec<Ace>| {
            let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
            record_entry(Ok(aces), r"readonly1\x.sys", CAP, &mut scan, &mut lines);
            scan
        };
        let base = project(vec![ace("S-1-15-2-1", 0x2)]);
        let unrelated = project(vec![
            ace("S-1-5-18", 0x1f01ff),
            ace("S-1-15-2-1", 0x2),
            ace("S-1-15-2-2", 0x1200a9),
        ]);
        assert_eq!(unrelated.modifiable_entries, base.modifiable_entries);
        assert_eq!(
            unrelated.verdict_sha256().unwrap(),
            base.verdict_sha256().unwrap()
        );
        let wider = project(vec![ace("S-1-15-2-1", 0x2), ace(CAP, 0x4)]);
        assert_ne!(
            wider.verdict_sha256().unwrap(),
            base.verdict_sha256().unwrap()
        );
    }

    /// plan §2-23 h: 목록 줄은 알려진 레이블(다시 연 경로의 순번)과 상대 경로만 받는다.
    #[test]
    fn listed_paths_accept_only_known_labels_and_relative_paths() {
        let roots = [r"D:\app\bin".to_owned(), r"C:\Windows\System32".to_owned()];
        assert_eq!(
            listed_path("readonly0", &roots).as_deref(),
            Some(r"D:\app\bin")
        );
        assert_eq!(
            listed_path(r"readonly1\drivers\etc\hosts", &roots).as_deref(),
            Some(r"C:\Windows\System32\drivers\etc\hosts")
        );
        for bad in [
            r"C:\Windows\System32\x",
            r"\\?\C:\x",
            r"\x",
            r"readonly2\x",
            r"readonly9\x",
            r"readonly01\x",
            "readonly",
            r"readonlyX\x",
            r"Readonly1\x",
            r"readonly1\..\x",
            r"readonly1\.\x",
            r"readonly1\a\\b",
            r"readonly1\",
            "readonly1/x",
            r"readonly1\a:b",
            "readonly1\\a\0",
            "",
        ] {
            assert_eq!(listed_path(bad, &roots), None, "{bad}");
        }
        let with_test = [
            roots[0].clone(),
            roots[1].clone(),
            r"D:\r\runs\x\ro".to_owned(),
        ];
        assert_eq!(
            listed_path(LISTED_DENY_ENTRY, &with_test).as_deref(),
            Some(r"D:\r\runs\x\ro\listed-deny.txt")
        );
        assert_eq!(listed_path(LISTED_DENY_ENTRY, &roots), None);
    }

    /// plan §2-23 a·h: 요청은 루트 거부 뒤에 목록 줄을 그 순서대로 풀어 deny하고, 모르는 줄이 하나라도 있으면 만들지 않는다.
    #[test]
    fn request_denies_listed_entries_after_the_roots_in_order() {
        let run = RunId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let worker = Path::new(r"D:\app\bin\codemode-worker.exe");
        let windows = Path::new(r"C:\Windows");
        let roots = || vec![r"C:\".to_owned(), r"D:\".to_owned()];
        let listed = [r"readonly1\z".to_owned(), r"readonly0\a.dll".to_owned()];
        let request = request(worker, windows, roots(), &run, None, &listed).unwrap();
        assert_eq!(
            request.filesystem.unwrap().denied_paths,
            [
                r"C:\",
                r"D:\",
                r"C:\Windows\System32\z",
                r"D:\app\bin\a.dll"
            ]
        );
        for bad in [r"readonly2\x", r"C:\x", r"readonly1\..\x"] {
            let listed = [bad.to_owned()];
            assert!(
                super::request(worker, windows, roots(), &run, None, &listed).is_none(),
                "{bad}"
            );
        }
        let test = r"D:\r\runs\x\ro";
        let listed = [LISTED_DENY_ENTRY.to_owned()];
        let request = super::request(worker, windows, roots(), &run, Some(test), &listed).unwrap();
        assert_eq!(
            request
                .filesystem
                .unwrap()
                .denied_paths
                .last()
                .map(String::as_str),
            Some(r"D:\r\runs\x\ro\listed-deny.txt")
        );
    }

    /// plan §2-23 b·§2-27 a: the file-canary list is the scan list, hosts, `ro\listed-deny.txt`, the folder
    /// `ro\listed-folder` and, last, `ro\listed-hardlink.txt`; nothing else below `ro` is in it.
    #[test]
    fn file_canary_deny_list_appends_hosts_then_listed_deny_last() {
        let scan = vec![r"readonly0\a".to_owned(), r"readonly1\z".to_owned()];
        let list = file_canary_deny_list(scan.clone());
        assert_eq!(
            list,
            [
                r"readonly0\a",
                r"readonly1\z",
                HOSTS_ENTRY,
                LISTED_DENY_ENTRY,
                LISTED_FOLDER_ENTRY,
                LISTED_HARDLINK_ENTRY
            ]
        );
        assert_eq!(HOSTS_ENTRY, r"readonly1\drivers\etc\hosts");
        assert_eq!(LISTED_FOLDER_ENTRY, r"readonly2\listed-folder");
        assert_eq!(LISTED_DENY_ENTRY, r"readonly2\listed-deny.txt");
        assert_eq!(LISTED_HARDLINK_ENTRY, r"readonly2\listed-hardlink.txt");
        assert_eq!(
            list.iter().filter(|e| e.starts_with(r"readonly2\")).count(),
            3
        );
        let with_hosts = file_canary_deny_list(vec![HOSTS_ENTRY.to_owned()]);
        assert_eq!(
            with_hosts,
            [
                HOSTS_ENTRY,
                LISTED_DENY_ENTRY,
                LISTED_FOLDER_ENTRY,
                LISTED_HARDLINK_ENTRY
            ]
        );
        // An entry the scan already listed appears once, in this order at the end.
        let again = file_canary_deny_list(vec![
            LISTED_HARDLINK_ENTRY.to_owned(),
            LISTED_FOLDER_ENTRY.to_owned(),
            LISTED_DENY_ENTRY.to_owned(),
            r"readonly0\a".to_owned(),
        ]);
        assert_eq!(
            again,
            [
                r"readonly0\a",
                HOSTS_ENTRY,
                LISTED_DENY_ENTRY,
                LISTED_FOLDER_ENTRY,
                LISTED_HARDLINK_ENTRY
            ]
        );
        // readonly1은 System32다.
        let paths =
            readonly_paths(Path::new(r"D:\app\bin\w.exe"), Path::new(r"C:\Windows")).unwrap();
        assert_eq!(paths[1], r"C:\Windows\System32");
    }

    /// plan §2-23 h: 목록 파일은 한 번 읽은 버퍼의 해시가 인자와 같을 때만 줄로 나눈다. 다르거나 형식이 틀리면 정책상
    /// 강제할 수 없는 거부다. 파일 자체는 보통 파일이어야 하고 reparse·디렉터리는 거부다.
    #[test]
    fn deny_list_file_is_used_only_when_its_hash_matches() {
        let list = [r"readonly0\a".to_owned(), r"readonly1\b".to_owned()];
        let bytes = deny_list_bytes(&list);
        assert_eq!(bytes, b"readonly0\\a\nreadonly1\\b\n");
        let sha = super::super::gate::hex(&super::super::gate::sha256(&bytes).unwrap());
        assert_eq!(parse_deny_list(&bytes, &sha).unwrap(), list);
        let empty = super::super::gate::hex(&super::super::gate::sha256(b"").unwrap());
        assert!(parse_deny_list(b"", &empty).unwrap().is_empty());
        let unsupported =
            |r: io::Result<Vec<String>>| r.unwrap_err().kind() == io::ErrorKind::Unsupported;
        assert!(unsupported(parse_deny_list(&bytes, &empty)));
        assert!(unsupported(parse_deny_list(&bytes, &sha.to_uppercase())));
        for bad in [&b"readonly0\\a"[..], b"\xff\n"] {
            let sha = super::super::gate::hex(&super::super::gate::sha256(bad).unwrap());
            assert!(unsupported(parse_deny_list(bad, &sha)));
        }
        assert!(list_file_ok(true, 0));
        assert!(!list_file_ok(true, FILE_ATTRIBUTE_REPARSE_POINT));
        assert!(!list_file_ok(false, 0));
        // 없는 파일은 거부다(만들지 않고 연다).
        let missing = std::env::temp_dir()
            .join("codemode-missing-0123456789abcdef")
            .join(DENY_LIST_FILE);
        assert!(unsupported(read_list_file(&missing, &sha)));
        assert!(unsupported(read_list_file(&std::env::temp_dir(), &sha)));
    }

    /// 리뷰: 목록 파일을 쓰기 전 루트부터 실행 디렉터리까지 단계마다 보는 검사는 디렉터리가 아니거나 reparse인
    /// 경로를 거부한다. reparse는 Windows 기본 호환 링크가 있을 때만 확인한다(만들지 않는다).
    #[test]
    fn plain_dir_refuses_missing_files_and_reparse_points() {
        assert!(plain_dir(&std::env::temp_dir()).is_ok());
        assert!(plain_dir(Path::new(r"Z:\codemode-missing\runs")).is_err());
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            plain_dir(&exe).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let link = Path::new(r"C:\Documents and Settings");
        if fs::symlink_metadata(link)
            .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        {
            assert_eq!(
                plain_dir(link).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
    }

    /// plan §2-23 c: 제품 SDDL 상수(시험 canary 제외)는 앱 패키지 그룹·ALL RESTRICTED·capability SID(S-1-15-3-*)
    /// 등 어떤 AppContainer 계열 SID에도 권한을 주지 않는다.
    #[test]
    fn product_sddl_grants_nothing_to_app_containers() {
        for sddl in PRODUCT_SDDL {
            let aces = Sd::new(sddl).unwrap().aces().unwrap();
            assert!(!aces.is_empty(), "{sddl}");
            assert!(!grants_container(&aces, CAP), "{sddl}");
            assert!(
                aces.iter().all(|(_, sid, _)| !sid.starts_with("S-1-15-")),
                "{sddl}"
            );
        }
    }

    /// plan §2-23 c: 실행 디렉터리에 앱 패키지 그룹·ALL RESTRICTED·capability SID 허용(읽기만이어도, 콜백 허용 포함)이
    /// 있거나 DACL을 읽지 못하면 PolicyNotEnforceable(Unsupported)이고, file-canary 시험 정책에서만 `deny`·`ro`와 그
    /// 아래를 뺀다. 거부 ACE는 허용이 아니다.
    #[test]
    fn run_dir_grants_refuse_before_spawn() {
        let owner = || {
            Ok(vec![(
                ACCESS_ALLOWED_ACE_TYPE,
                "S-1-5-18".to_owned(),
                0x1f01ff,
            )])
        };
        let allow = |sid: &str| Ok(vec![(ACCESS_ALLOWED_ACE_TYPE, sid.to_owned(), 0x1200a9)]);
        let callback = |sid: &str| {
            Ok(vec![(
                ACCESS_ALLOWED_CALLBACK_ACE_TYPE,
                sid.to_owned(),
                0x1200a9,
            )])
        };
        for readonly_test in [false, true] {
            let clean = vec![(String::new(), owner()), ("x.txt".to_owned(), owner())];
            assert!(run_dir_clean(clean, CAP, readonly_test).is_ok());
            for sid in ["S-1-15-2-1", "s-1-15-2-2", CAP] {
                for rel in ["", "launcher-diagnostic.txt", r"sub\deny"] {
                    for aces in [allow(sid), callback(sid)] {
                        let err = run_dir_clean(vec![(rel.to_owned(), aces)], CAP, readonly_test)
                            .unwrap_err();
                        assert_eq!(err.kind(), io::ErrorKind::Unsupported, "{sid} {rel}");
                    }
                }
                // file-canary 시험 정책에서만 deny·ro와 그 아래를 뺀다. P0(readonly_test 거짓)는 빼지 않는다.
                for rel in [
                    "deny",
                    r"deny\shared-acl.txt",
                    "ro",
                    r"RO\sub\protected.txt",
                ] {
                    let judged =
                        run_dir_clean(vec![(rel.to_owned(), allow(sid))], CAP, readonly_test);
                    assert_eq!(judged.is_ok(), readonly_test, "{rel} {readonly_test}");
                }
            }
            let denied = Ok(vec![(
                ACCESS_DENIED_ACE_TYPE,
                "S-1-15-2-1".to_owned(),
                0x1f01ff,
            )]);
            assert!(run_dir_clean(vec![(String::new(), denied)], CAP, readonly_test).is_ok());
            let unreadable = Err(io::Error::from_raw_os_error(5));
            let err =
                run_dir_clean(vec![(String::new(), unreadable)], CAP, readonly_test).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }
    }

    /// S9: only the SID of one container counts as a leftover entry, not the two package groups or a capability.
    #[test]
    fn a_single_container_sid_has_seven_numbers_after_the_prefix() {
        assert!(single_container_sid("S-1-15-2-1-2-3-4-5-6-7"));
        assert!(single_container_sid("s-1-15-2-1-2-3-4-5-6-4294967295"));
        for other in [
            "S-1-15-2-1",
            "S-1-15-2-2",
            "S-1-15-3-1-2-3-4-5-6-7",
            "S-1-15-2-1-2-3-4-5-6",
            "S-1-15-2-1-2-3-4-5-6-7-8",
            "S-1-15-2-1-2-3-4-5-6-x",
        ] {
            assert!(!single_container_sid(other), "{other}");
        }
    }
}

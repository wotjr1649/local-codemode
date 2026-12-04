//! Worker PSEC 요청(spec §4, D-2). 실행마다 고정 볼륨 루트를 모두 거부하고 Worker 이미지 디렉터리와
//! 로딩 경로만 읽기 전용으로 다시 연다. 프로세스 컨테이너만, capability 없음, 네트워크 전면 거부.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use mxc_sdk::v1::configs::ProcessContainerConfig;
use mxc_sdk::v1::{
    ContainerRequest, Containment, FilesystemPolicy, NetworkAction, NetworkEgressPolicy,
    NetworkIngressPolicy, NetworkPolicy, UiPolicy,
};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, PSECURITY_DESCRIPTOR,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, GetLogicalDriveStringsW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::check;
use codemode_protocol::RunId;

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
/// 있으면 거부한다(D-2, D-3).
/// 정책상 강제할 수 없는 거부는 ErrorKind::Unsupported, 그 밖의 오류는 준비 실패다.
pub fn worker_request(run_id: &RunId) -> io::Result<ContainerRequest> {
    let image = worker_image()?;
    let request = request(&image, &windows_dir()?, volume_roots()?, run_id)
        .ok_or_else(|| refuse("worker request cannot be built"))?;
    // 다시 연 모든 경로(이미지 디렉터리·System32 등)와 Worker 이미지 파일의 최상위 DACL을 실행마다 본다(spec §4).
    // 하위 트리는 관문 때 subtree_dacl_scan으로 한 번 본다.
    let reopened = request.filesystem.iter().flat_map(|f| &f.readonly_paths);
    for path in reopened.map(Path::new).chain([image.as_path()]) {
        if app_packages_can_modify(&dacl_aces(path)?) {
            return Err(refuse("a reopened path is writable by app packages"));
        }
    }
    Ok(request)
}

/// 다시 여는 디렉터리 하위 트리 DACL의 읽기 전용 요약(spec §4). 관문 때 conformance가 한 번 실행해 해시로 보고한다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubtreeScan {
    /// 정렬한 "상대 경로\tACE 목록" 줄들의 SHA-256(hex). 설치 경로가 달라도 같은 내용이면 같다.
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
}

impl SubtreeScan {
    /// 읽지 못하거나 건너뛴 항목이 없다. 관문 인정표 행은 완전한 검사 결과만 근거로 삼는다(D-4).
    pub fn complete(&self) -> bool {
        self.unreadable == 0 && self.reparse_skipped == 0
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
    let mut scan = SubtreeScan::default();
    let mut lines = Vec::new();
    // 설치 경로가 달라도 같은 내용이면 같은 해시가 되도록 경로 대신 목록 순번을 쓴다.
    for (i, root) in roots.iter().enumerate() {
        let (tag, root) = (format!("readonly{i}"), Path::new(root));
        scan_entry(root, &tag, &mut scan, &mut lines);
        walk(root, &tag, 0, &mut scan, &mut lines)?;
    }
    scan.sha256 = super::gate::hex(&super::gate::sha256(&lines)?);
    Ok(scan)
}

fn walk(
    dir: &Path,
    rel: &str,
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
            scan.unreadable += 1;
            lines.extend(format!("{rel}\t!list {}\n", os_error(&e)).bytes());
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
            continue;
        }
        let path = entry.path();
        scan_entry(&path, &rel, scan, lines);
        if meta.is_dir() {
            walk(&path, &rel, depth + 1, scan, lines)?;
        }
    }
    Ok(())
}

/// 한 항목의 DACL을 한 줄로 남기고 판정을 센다.
fn scan_entry(path: &Path, rel: &str, scan: &mut SubtreeScan, lines: &mut Vec<u8>) {
    let line = match dacl_aces(path) {
        Ok(aces) => {
            if app_packages_can_modify(&aces) {
                scan.modifiable += 1;
            }
            let aces: Vec<String> = aces
                .iter()
                .map(|(kind, sid, mask)| format!("{kind}:{sid}:{mask:#x}"))
                .collect();
            aces.join(";")
        }
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            scan.refused += 1;
            format!("!refused {e}")
        }
        Err(e) => {
            scan.unreadable += 1;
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

/// 허용 ACE가 앱 패키지 그룹에 변경 권한을 준다. 상속 전용 ACE도 하위 파일에 적용되므로 함께 센다.
fn app_packages_can_modify(aces: &[(u32, String, u32)]) -> bool {
    aces.iter().any(|(kind, sid, mask)| {
        *kind == ACCESS_ALLOWED_ACE_TYPE
            && APP_PACKAGES.contains(&sid.as_str())
            && mask & MODIFY_RIGHTS != 0
    })
}

/// 파일·디렉터리 DACL의 (ACE 형식, SID, 마스크). null DACL과 허용·거부 외 형식은 해석하지 않고 거부한다.
fn dacl_aces(dir: &Path) -> io::Result<Vec<(u32, String, u32)>> {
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
    let aces = if dacl.is_null() {
        Err(refuse("null DACL grants everyone full access"))
    } else {
        // SAFETY: dacl은 sd 안의 유효 ACL이고 sd는 이 블록이 끝날 때까지 해제하지 않는다.
        (0..unsafe { (*dacl).AceCount })
            .map(|i| unsafe { ace(dacl, i.into()) })
            .collect()
    };
    // SAFETY: GetNamedSecurityInfoW가 LocalAlloc으로 준 기술자를 한 번만 해제한다.
    unsafe { LocalFree(sd) };
    aces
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

/// 순수 조립. 상대 경로·드라이브 루트의 이미지·비UTF-8 경로·빈 거부 목록은 None이다.
/// Worker 인자는 Hello 귀속용 run ID 하나뿐이다.
pub fn request(
    worker: &Path,
    windows: &Path,
    roots: Vec<String>,
    run_id: &RunId,
) -> Option<ContainerRequest> {
    if roots.is_empty() {
        return None;
    }
    let readonly = readonly_paths(worker, windows)?;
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
        request(Path::new(worker), Path::new(r"C:\Windows"), roots, &run)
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

    #[test]
    fn subtree_line_records_unreadable_entries_without_failing() {
        let (mut scan, mut lines) = (SubtreeScan::default(), Vec::new());
        scan_entry(
            Path::new(r"Z:\codemode-missing\entry"),
            "image\\x",
            &mut scan,
            &mut lines,
        );
        assert_eq!((scan.unreadable, scan.modifiable, scan.refused), (1, 0, 0));
        let line = String::from_utf8(lines).unwrap();
        assert!(
            line.starts_with("image\\x\t!read ") && line.ends_with('\n'),
            "{line}"
        );
    }

    #[test]
    fn request_refuses_unsafe_inputs() {
        assert!(build(r"bin\codemode-worker.exe", &[r"C:\"]).is_none());
        assert!(build(r"D:\codemode-worker.exe", &[r"D:\"]).is_none());
        assert!(build(r"D:\app\codemode-worker.exe", &[]).is_none());
    }
}

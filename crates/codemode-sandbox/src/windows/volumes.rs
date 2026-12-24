//! Read-only volume facts for the file-canary other-volume and alias variants (plan §2-29 b, the synthetic
//! conformance folder exception of spec §4). The synthetic parents are `X:\local-codemode-test` on each non-system
//! fixed or removable letter drive and, on the system drive, only `%LOCALAPPDATA%\Temp\local-codemode-test`. This
//! module creates and changes nothing.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use codemode_protocol::SYNTHETIC_DIR;
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetShortPathNameW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
    QueryDosDeviceW,
};
use windows_sys::Win32::System::SystemServices::{FILE_NAMED_STREAMS, FILE_PERSISTENT_ACLS};

use super::check;

/// GetDriveTypeW의 DRIVE_FIXED(WindowsProgramming 기능을 켜지 않으려고 값만 둔다).
pub const DRIVE_FIXED: u32 = 3;
/// DRIVE_REMOVABLE of GetDriveTypeW.
const DRIVE_REMOVABLE: u32 = 2;
/// 시스템 드라이브 합성 폴더의 보고 이름(사용자 경로를 싣지 않는다).
pub const TEMP_LABEL: &str = r"%LOCALAPPDATA%\Temp";

/// 합성 폴더 상위 하나: 보고 이름(`X:` 또는 [`TEMP_LABEL`]), 볼륨 루트(`X:\`), 상위 경로.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntheticParent {
    pub label: String,
    pub root: String,
    pub parent: PathBuf,
}

/// plan §2-29 b·g: the system drive's `%LOCALAPPDATA%\Temp\local-codemode-test` first, then `X:\local-codemode-test` for
/// each non-system fixed or removable drive of `drives` (root `X:\`, GetDriveTypeW value), by ascending letter. There
/// is no temp entry when local_app_data is not an absolute local drive path.
pub fn synthetic_parents(
    drives: &[(String, u32)],
    system_root: &str,
    local_app_data: Option<&Path>,
) -> Vec<SyntheticParent> {
    let system = drive_root(system_root);
    let mut out = Vec::new();
    if let Some((dir, root)) =
        local_app_data.and_then(|p| p.to_str().and_then(drive_root).map(|r| (p, r)))
    {
        out.push(SyntheticParent {
            label: TEMP_LABEL.to_owned(),
            root,
            parent: dir.join("Temp").join(SYNTHETIC_DIR),
        });
    }
    let mut others: Vec<SyntheticParent> = drives
        .iter()
        .filter(|(root, kind)| {
            matches!(*kind, DRIVE_FIXED | DRIVE_REMOVABLE)
                && drive_root(root).is_some()
                && drive_root(root) != system
        })
        .map(|(root, _)| SyntheticParent {
            label: root.trim_end_matches('\\').to_owned(),
            root: root.clone(),
            parent: Path::new(root).join(SYNTHETIC_DIR),
        })
        .collect();
    others.sort_by_key(|p| p.label.to_ascii_uppercase());
    out.extend(others);
    out
}

/// `X:\…` 꼴이면 대문자 루트 `X:\`.
fn drive_root(path: &str) -> Option<String> {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && &b[1..3] == br":\")
        .then(|| format!("{}:\\", char::from(b[0].to_ascii_uppercase())))
}

/// 지금 이 PC의 합성 폴더 상위([`synthetic_parents`]). 드라이브 목록·Windows 디렉터리를 읽지 못하면 오류다.
pub fn synthetic_parents_now() -> io::Result<Vec<SyntheticParent>> {
    let drives = super::policy::volume_roots()?
        .into_iter()
        .map(|root| {
            let wide = super::wide(&root);
            // SAFETY: NUL로 끝나는 루트 경로만 넘긴다.
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            (root, kind)
        })
        .collect::<Vec<_>>();
    let windows = super::policy::windows_dir()?;
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    Ok(synthetic_parents(
        &drives,
        &windows.to_string_lossy(),
        local.as_deref(),
    ))
}

/// 볼륨 사실(plan §2-29 b·g): 파일 시스템 이름, NTFS인가, 지속 ACL이 있는가(없으면 exFAT·FAT처럼 ACL 없는 볼륨),
/// 이름 있는 stream을 지원하는가(`FILE_NAMED_STREAMS`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeFacts {
    pub fs: String,
    pub ntfs: bool,
    pub acl: bool,
    pub streams: bool,
}

/// GetVolumeInformationW의 파일 시스템 이름과 플래그로 판별한다.
pub fn classify(fs: &str, flags: u32) -> VolumeFacts {
    VolumeFacts {
        fs: fs.to_owned(),
        ntfs: fs.eq_ignore_ascii_case("NTFS"),
        acl: flags & FILE_PERSISTENT_ACLS != 0,
        streams: flags & FILE_NAMED_STREAMS != 0,
    }
}

pub fn volume_facts(root: &str) -> io::Result<VolumeFacts> {
    let wide = super::wide(root);
    let (mut name, mut flags) = ([0u16; 64], 0u32);
    // SAFETY: NUL로 끝나는 루트와 길이를 알려 준 지역 버퍼·출력 변수만 넘긴다.
    check(unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    })?;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(classify(&String::from_utf16_lossy(&name[..len]), flags))
}

/// 루트 `X:\`의 볼륨 GUID 경로 `\\?\Volume{…}\`.
pub fn volume_guid_path(root: &str) -> io::Result<String> {
    let wide = super::wide(root);
    let mut buf = [0u16; 64];
    // SAFETY: NUL로 끝나는 루트와 길이를 알려 준 지역 버퍼만 넘긴다.
    check(unsafe {
        GetVolumeNameForVolumeMountPointW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    })?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16(&buf[..len]).map_err(io::Error::other)
}

/// 루트 `X:\`의 NT 장치 이름(예: `\Device\HarddiskVolume3`). 첫 대상만 쓴다.
pub fn volume_device(root: &str) -> io::Result<String> {
    let drive = super::wide(root.trim_end_matches('\\'));
    let mut buf = [0u16; 260];
    // SAFETY: NUL로 끝나는 드라이브 이름과 길이를 알려 준 지역 버퍼만 넘긴다.
    let len =
        unsafe { QueryDosDeviceW(drive.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let first = buf[..len].split(|&c| c == 0).next().unwrap_or_default();
    String::from_utf16(first).map_err(io::Error::other)
}

/// GetShortPathNameW 결과(8.3 이름이 없으면 같은 경로가 온다).
pub fn short_path(path: &Path) -> io::Result<String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: NUL로 끝나는 경로와 길이를 알려 준 지역 버퍼만 넘긴다.
    let len =
        unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buf[..len])
        .to_string_lossy()
        .into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// plan §2-29 b: each non-system fixed or removable letter drive gets a root synthetic folder; the system drive uses
    /// only LOCALAPPDATA\Temp. Network and CD drives get none. plan §2-29 g: the C: temp root first, then by letter.
    #[test]
    fn synthetic_parents_are_fixed_or_removable_non_system_roots_and_local_temp() {
        let drives: Vec<(String, u32)> = [
            ("F:\\", DRIVE_FIXED),
            ("C:\\", DRIVE_FIXED),
            ("E:\\", DRIVE_REMOVABLE),
            ("D:\\", DRIVE_FIXED),
            ("Z:\\", 4),
            ("G:\\", 5),
        ]
        .iter()
        .map(|(r, k)| (r.to_string(), *k))
        .collect();
        let local = Path::new(r"C:\Users\u\AppData\Local");
        let parents = synthetic_parents(&drives, r"c:\Windows", Some(local));
        let got: Vec<(&str, &str, PathBuf)> = parents
            .iter()
            .map(|p| (p.label.as_str(), p.root.as_str(), p.parent.clone()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    TEMP_LABEL,
                    "C:\\",
                    PathBuf::from(r"C:\Users\u\AppData\Local\Temp\local-codemode-test")
                ),
                ("D:", "D:\\", PathBuf::from(r"D:\local-codemode-test")),
                ("E:", "E:\\", PathBuf::from(r"E:\local-codemode-test")),
                ("F:", "F:\\", PathBuf::from(r"F:\local-codemode-test")),
            ]
        );
        assert_eq!(
            synthetic_parents(&drives, r"C:\Windows", Some(Path::new(r"\\srv\h"))).len(),
            3
        );
        assert_eq!(synthetic_parents(&drives, r"C:\Windows", None).len(), 3);
    }

    /// plan §2-29 b: NTFS 판별과 ACL 없는 볼륨(지속 ACL 플래그 없음) 판별.
    #[test]
    fn volumes_are_classified_by_name_and_persistent_acls() {
        assert_eq!(
            classify("NTFS", FILE_PERSISTENT_ACLS | FILE_NAMED_STREAMS | 0x2),
            VolumeFacts {
                fs: "NTFS".into(),
                ntfs: true,
                acl: true,
                streams: true
            }
        );
        let exfat = classify("exFAT", 0x2);
        assert!(!exfat.ntfs && !exfat.acl && !exfat.streams);
        let refs = classify("ReFS", FILE_PERSISTENT_ACLS);
        assert!(!refs.ntfs && refs.acl);
        assert!(!classify("FAT32", 0).acl);
    }
}

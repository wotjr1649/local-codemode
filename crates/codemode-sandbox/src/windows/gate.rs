//! Probe-stage observation of the product (K4, K11, P2-11): the image lock and the lettered drives with their kinds. The
//! product keeps no table and no latch; it hashes the images only when the conformance backend asks for it.
#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null;

use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::{check, policy, process, wide};

/// 해시할 이미지의 상한. 넘으면 잠금 실패다.
const IMAGE_MAX: u64 = 256 << 20;
/// GetDriveTypeW 값 순서의 이름.
const DRIVE_TYPES: [&str; 7] = [
    "unknown",
    "no_root_dir",
    "removable",
    "fixed",
    "remote",
    "cdrom",
    "ramdisk",
];

/// The drive kinds the last full conformance covered (P2-11). A product probe refuses when a lettered drive is of any
/// other kind; widening this set needs conformance evidence on that kind (native-gate §9, Volume limits).
pub const TESTED_DRIVE_KINDS: &[&str] = &["fixed"];

/// True when every lettered drive is of a kind in tested.
pub(super) fn drive_kinds_ok(drives: &[(String, &'static str)], tested: &[&str]) -> bool {
    drives.iter().all(|(_, kind)| tested.contains(kind))
}

/// probe 관측 요약(doctor·conformance 보고용). 값이 없으면 관측하지 못한 것이다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeFacts {
    /// Set only when the backend hashes the images (conformance, K10).
    pub cli_sha256: Option<String>,
    pub worker_sha256: Option<String>,
    /// (문자 드라이브 루트, 종류).
    pub drives: Vec<(String, &'static str)>,
}

/// (볼륨 일련번호, 128비트 파일 ID).
pub type FileId = (u64, [u8; 16]);

/// 공유 쓰기·삭제를 거부한 채 연 이미지. 회수 때까지 쥔다. sha256은 해시를 요청했을 때만 그 핸들로 계산한 값이다.
pub struct HeldImage {
    _file: File,
    pub sha256: Option<String>,
    pub id: FileId,
}

pub(super) struct Images {
    pub cli: HeldImage,
    pub worker: HeldImage,
}

/// probe 단계: CLI·Worker 이미지 잠금(hash가 참이면 해시도), 문자 드라이브 관측. 잠금이나 드라이브 관측이
/// 실패하면 이미지를 돌려주지 않으므로 어느 정책도 준비할 수 없다.
pub(super) fn probe(hash: bool) -> (ProbeFacts, Option<Images>) {
    let mut facts = ProbeFacts::default();
    let (Ok(images), Ok(drives)) = (open_images(hash), drive_types()) else {
        return (facts, None);
    };
    facts.cli_sha256 = images.cli.sha256.clone();
    facts.worker_sha256 = images.worker.sha256.clone();
    facts.drives = drives;
    (facts, Some(images))
}

/// launcher 이미지는 언제나 실행 중인 codemode.exe 자신이고 Worker는 그 옆의 고정 이미지다. 경로 인자는 없다.
fn open_images(hash: bool) -> io::Result<Images> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let cli = process::image_path(unsafe { GetCurrentProcess() })?;
    Ok(Images {
        cli: lock(&cli, hash)?,
        worker: lock(&policy::worker_image()?, hash)?,
    })
}

/// FILE_SHARE_WRITE·FILE_SHARE_DELETE 없이, link·reparse를 따라가지 않고 열어 잠근다. hash면 그 핸들로 해시한다.
fn lock(path: &Path, hash: bool) -> io::Result<HeldImage> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    plain_file(&file)?;
    let sha256 = if hash {
        let mut bytes = Vec::new();
        (&mut file).take(IMAGE_MAX + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > IMAGE_MAX {
            return Err(io::Error::other("image over the hash limit"));
        }
        Some(hex(&sha256(&bytes)?))
    } else {
        None
    };
    let id = file_id(&file)?;
    Ok(HeldImage {
        _file: file,
        sha256,
        id,
    })
}

fn plain_file(file: &File) -> io::Result<()> {
    let attributes = file.metadata()?.file_attributes();
    if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(io::Error::other("link, reparse point or directory"));
    }
    Ok(())
}

fn file_id(file: &File) -> io::Result<FileId> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: 열린 파일 핸들과 FileIdInfo 형식의 지역 출력 구조체를 크기와 함께 넘긴다.
    check(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    })?;
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

/// Ready: Worker 프로세스의 이미지 경로를 다시 열어(속성 읽기만, link를 따라가지 않음) 파일 ID를 읽는다.
pub(super) fn path_file_id(path: &Path) -> io::Result<FileId> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    plain_file(&file)?;
    file_id(&file)
}

/// CNG SHA-256. 새 crate 없이 OS 해시 API를 쓴다.
pub fn sha256(data: &[u8]) -> io::Result<[u8; 32]> {
    let len = u32::try_from(data.len()).map_err(io::Error::other)?;
    let mut out = [0u8; 32];
    // SAFETY: CNG 의사 알고리즘 핸들(Windows 10 이상)과 길이를 알려 준 입력·출력 버퍼만 넘긴다.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            data.as_ptr(),
            len,
            out.as_mut_ptr(),
            out.len() as u32,
        )
    };
    if status != 0 {
        return Err(io::Error::other("BCryptHash failed"));
    }
    Ok(out)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 종류와 관계없이 문자가 할당된 모든 루트와 그 종류.
pub fn drive_types() -> io::Result<Vec<(String, &'static str)>> {
    let roots = policy::volume_roots()?;
    Ok(roots
        .into_iter()
        .map(|root| {
            let path = wide(&root);
            // SAFETY: NUL로 끝나는 루트 경로만 넘긴다.
            let kind = unsafe { GetDriveTypeW(path.as_ptr()) } as usize;
            (root, DRIVE_TYPES.get(kind).copied().unwrap_or("unknown"))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cng_sha256_matches_known_digest() {
        assert_eq!(
            hex(&sha256(b"abc").unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn drive_kind_rows() {
        let drive = |letter: &str, kind: &'static str| (format!("{letter}:\\"), kind);
        let tested = ["fixed"];
        // No lettered drive, or only tested kinds, is fine.
        assert!(drive_kinds_ok(&[], &tested));
        assert!(drive_kinds_ok(
            &[drive("C", "fixed"), drive("D", "fixed")],
            &tested
        ));
        // One drive of any other kind refuses, whatever the others are.
        for kind in [
            "removable",
            "remote",
            "cdrom",
            "ramdisk",
            "unknown",
            "no_root_dir",
        ] {
            assert!(
                !drive_kinds_ok(&[drive("C", "fixed"), drive("E", kind)], &tested),
                "{kind}"
            );
        }
        // A wider set accepts exactly its kinds.
        let wider = ["fixed", "removable"];
        assert!(drive_kinds_ok(&[drive("E", "removable")], &wider));
        assert!(!drive_kinds_ok(&[drive("F", "remote")], &wider));
        // The compiled set is the kinds the last full conformance covered.
        assert_eq!(TESTED_DRIVE_KINDS, ["fixed"]);
    }
}

//! [D-4] 관문 인정표(`.local/config/gate-table.json`)의 읽기 전용 loader와 probe 단계 관측(이미지 잠금·해시,
//! 문자 드라이브). 제품은 표를 만들거나 고치지 않는다. 표가 없으면 행이 없는 것이 정상이며 P0는 거부된다.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null;

use codemode_protocol::{Json, parse};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::{HostFacts, check, policy, process, wide};
use crate::Arch;

const TABLE_MAX: u64 = 64 * 1024;
/// 해시할 이미지의 상한. 넘으면 잠금 실패다.
const IMAGE_MAX: u64 = 256 << 20;
/// 행은 같은 키로 N-01–N-09가 모두 PASS일 때만 쓴다(spec §11).
const GATES: [&str; 9] = [
    "N-01", "N-02", "N-03", "N-04", "N-05", "N-06", "N-07", "N-08", "N-09",
];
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
/// 기록용 Host 토큰 종류(TokenElevationType). 키에 넣지 않는다(D-1).
/// plan §2-25 b: 강등한 자식 Host는 "demoted"로 기록만 한다(키 밖, D-1).
const TOKEN_KINDS: [&str; 4] = ["default", "full", "limited", "demoted"];

/// 행의 키(D-4): Release 산출물 해시와 OS 릴리스·전체 빌드·CPU 아키텍처. 에디션은 키가 아니라 행의 기록 속성이다
/// (native-gate intent §5, D-6).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Key {
    pub cli_sha256: String,
    pub worker_sha256: String,
    pub release: String,
    pub build: u32,
    pub revision: u32,
    pub arch: String,
}

/// 실행 시 대조에 쓰는 행 내용. 기록용 필드(관문 ledger·증거 해시·Host 토큰 종류·상위 Job·승인 일시)는 형식만
/// 검사하고 보관하지 않는다. 하위 트리 해시 `subtree_dacl_sha256`은 전체 검사 해시가 아니라
/// [`super::SubtreeScan::verdict_sha256`] 판정 해시다(spec §5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub key: Key,
    /// 정렬한 문자 드라이브 종류 집합.
    pub drive_types: Vec<String>,
    /// 정렬한 Worker 토큰 그룹·권한 집합(TokenFacts::gate_set 형식).
    pub worker_token: Vec<String>,
    /// 하위 트리 판정 해시(hex).
    pub subtree_dacl_sha256: String,
    /// 판정 해시의 입력인 `deny_list`(plan §2-23 h): `readonly0`·`readonly1` 레이블 기준 줄, 정렬·중복 없음.
    pub deny_list: Vec<String>,
}

/// 지속 잠금 `.local/runs/stale-gate-row`(plan §2-23 a·h). 있으면(파일·디렉터리·reparse·읽지 못함) 행이 없는
/// 것과 같고 P0는 `MissingCapability`다. 덧붙이기만 하며 소유자만 지운다.
pub const STALE_LATCH: &str = "stale-gate-row";

fn stale_latch_path() -> Result<PathBuf, &'static str> {
    Ok(repo_root()?.join(r".local\runs").join(STALE_LATCH))
}

/// 잠금이 있는가. 위치를 정하지 못하거나 상태를 읽지 못해도 있는 것으로 본다.
pub fn stale_latched() -> bool {
    stale_latch_path().map_or(true, |path| stale_present(&fs::symlink_metadata(path)))
}

/// 없음(NotFound)만 거짓이다. 파일·디렉터리·reparse·그 밖의 오류는 모두 있음이다.
fn stale_present(meta: &io::Result<fs::Metadata>) -> bool {
    !matches!(meta, Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// 덧붙일 한 줄: 행 키·행 판정 해시·새 판정 해시·시각만 담는다(경로·SID 없음).
pub fn stale_line(key: &Key, row: &str, fresh: &str, unix_secs: u64) -> String {
    format!(
        "{}:{}:{}:{}.{}:{}\t{row}\t{fresh}\t{unix_secs}\n",
        key.cli_sha256, key.worker_sha256, key.release, key.build, key.revision, key.arch
    )
}

/// 잠금 파일 끝에 text를 덧붙인다. 없으면 만들고, 디렉터리·reparse면 쓰지 않고 오류다. 재시도하지 않는다.
pub fn append_stale(text: &str) -> io::Result<()> {
    let path = stale_latch_path().map_err(io::Error::other)?;
    if let Some(runs) = path.parent() {
        fs::create_dir_all(runs)?;
    }
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let meta = file.metadata()?;
    if meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("stale latch is not a plain file"));
    }
    io::Write::write_all(&mut file, text.as_bytes())?;
    file.sync_all()
}

/// probe 관측 요약(doctor·conformance 보고용). 값이 없으면 관측하지 못한 것이다.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeFacts {
    pub cli_sha256: Option<String>,
    pub worker_sha256: Option<String>,
    pub key: Option<Key>,
    /// (문자 드라이브 루트, 종류).
    pub drives: Vec<(String, &'static str)>,
    pub table_sha256: Option<String>,
    pub row_matched: bool,
    /// 행을 쓸 수 없는 이유. 일치하면 None.
    pub reason: Option<&'static str>,
}

/// (볼륨 일련번호, 128비트 파일 ID).
pub type FileId = (u64, [u8; 16]);

/// 공유 쓰기·삭제를 거부한 채 연 이미지와 그 핸들로 계산한 SHA-256. 회수 때까지 쥔다.
pub struct HeldImage {
    _file: File,
    pub sha256: String,
    pub id: FileId,
}

pub(super) struct Images {
    pub cli: HeldImage,
    pub worker: HeldImage,
}

/// probe 단계: CLI·Worker 이미지 잠금과 해시, 문자 드라이브 관측, 인정표 행 대조. 잠금이나 드라이브 관측이
/// 실패하면 이미지를 돌려주지 않으므로 어느 정책도 준비할 수 없다.
pub(super) fn probe(host: &HostFacts) -> (ProbeFacts, Option<Images>, Option<Row>) {
    let mut facts = ProbeFacts::default();
    let (images, drives) = match (open_images(), drive_types()) {
        (Ok(images), Ok(drives)) => (images, drives),
        (Err(_), _) => {
            facts.reason = Some("images could not be locked and hashed");
            return (facts, None, None);
        }
        (_, Err(_)) => {
            facts.reason = Some("lettered drives could not be read");
            return (facts, None, None);
        }
    };
    facts.cli_sha256 = Some(images.cli.sha256.clone());
    facts.worker_sha256 = Some(images.worker.sha256.clone());
    facts.key = key(host, &images);
    let types: Vec<&str> = drives.iter().map(|(_, kind)| *kind).collect();
    facts.drives = drives;
    // plan §2-23 h (3): 지속 잠금이 있으면 유효한 행이 없을 때와 같다(MissingCapability).
    let row = if stale_latched() {
        Err("stale gate row latch present")
    } else {
        Ok(())
    };
    let row = row.and_then(|()| load_table()).and_then(|(sha, bytes)| {
        facts.table_sha256 = Some(sha);
        let rows = parse_table(&bytes)?;
        let key = facts.key.as_ref().ok_or("host key unavailable")?;
        find(&rows, key, &types).cloned()
    });
    match row {
        Ok(row) => {
            facts.row_matched = true;
            (facts, Some(images), Some(row))
        }
        Err(why) => {
            facts.reason = Some(why);
            (facts, Some(images), None)
        }
    }
}

fn key(host: &HostFacts, images: &Images) -> Option<Key> {
    let arch = match host.info.arch {
        Arch::X64 => "x64",
        Arch::Arm64 => "arm64",
        Arch::Other => return None,
    };
    Some(Key {
        cli_sha256: images.cli.sha256.clone(),
        worker_sha256: images.worker.sha256.clone(),
        release: host.display_version.clone()?,
        build: host.info.build,
        revision: host.info.revision,
        arch: arch.into(),
    })
}

/// launcher 이미지는 언제나 실행 중인 codemode.exe 자신이고 Worker는 그 옆의 고정 이미지다. 경로 인자는 없다.
fn open_images() -> io::Result<Images> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let cli = process::image_path(unsafe { GetCurrentProcess() })?;
    Ok(Images {
        cli: lock(&cli)?,
        worker: lock(&policy::worker_image()?)?,
    })
}

/// FILE_SHARE_WRITE·FILE_SHARE_DELETE 없이, link·reparse를 따라가지 않고 열어 그 핸들로 해시한다.
fn lock(path: &Path) -> io::Result<HeldImage> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    plain_file(&file)?;
    let mut bytes = Vec::new();
    (&mut file).take(IMAGE_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > IMAGE_MAX {
        return Err(io::Error::other("image over the hash limit"));
    }
    let sha256 = hex(&sha256(&bytes)?);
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

/// 저장소 루트는 실행 중인 codemode.exe의 canonical 경로로만 정한다(D-4). cwd·환경 변수·프로젝트 내용을 쓰지
/// 않으며 실행 파일 경로와 `.local`의 어느 구성 요소든 link·reparse면 거부한다. 인정표와 conformance 실행
/// 디렉터리(`.local/runs`)가 같은 규칙을 쓴다.
pub fn repo_root() -> Result<PathBuf, &'static str> {
    // SAFETY: 현재 프로세스 의사 핸들은 닫을 필요가 없다.
    let exe = process::image_path(unsafe { GetCurrentProcess() })
        .map_err(|_| "current image path unavailable")?;
    let root = release_root(&exe)
        .ok_or("codemode.exe is not in <root>\\target\\x86_64-pc-windows-msvc\\release")?;
    let canonical = fs::canonicalize(&exe).map_err(|_| "image path cannot be canonicalized")?;
    let same = match (canonical.to_str(), exe.to_str()) {
        (Some(c), Some(e)) => c
            .strip_prefix(r"\\?\")
            .is_some_and(|c| c.eq_ignore_ascii_case(e)),
        _ => false,
    };
    if !same {
        return Err("image path is not canonical");
    }
    let local = root.join(".local");
    if !root.join("Cargo.toml").is_file() || !local.is_dir() {
        return Err("repository root lacks Cargo.toml or .local");
    }
    for part in exe.ancestors().chain([local.as_path()]) {
        match reparse(part) {
            Ok(false) => {}
            Ok(true) => return Err("link or reparse point in the repository path"),
            Err(_) => return Err("repository path unreadable"),
        }
    }
    Ok(root.to_path_buf())
}

/// 경로 자체가 link·reparse인가(따라가지 않는다).
fn reparse(path: &Path) -> io::Result<bool> {
    let m = fs::symlink_metadata(path)?;
    Ok(m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

fn table_path() -> Result<PathBuf, &'static str> {
    let config = repo_root()?.join(r".local\config");
    match reparse(&config) {
        Ok(false) => Ok(config.join("gate-table.json")),
        Ok(true) => Err("link or reparse point in the gate table path"),
        // 설정 디렉터리가 없으면 표가 없는 것이다.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err("gate table absent"),
        Err(_) => Err("gate table path unreadable"),
    }
}

/// <root>\target\x86_64-pc-windows-msvc\release\codemode.exe의 <root>.
fn release_root(exe: &Path) -> Option<&Path> {
    let mut part = exe;
    for name in [
        "codemode.exe",
        "release",
        "x86_64-pc-windows-msvc",
        "target",
    ] {
        if part.file_name()? != OsStr::new(name) {
            return None;
        }
        part = part.parent()?;
    }
    Some(part).filter(|root| root.is_absolute())
}

/// 표 SHA-256(hex)과 바이트. 표가 없으면 Err("gate table absent")다.
fn load_table() -> Result<(String, Vec<u8>), &'static str> {
    let path = table_path()?;
    let opened = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err("gate table absent"),
        Err(_) => return Err("gate table unreadable"),
    };
    plain_file(&file).map_err(|_| "gate table is a link, reparse point or directory")?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(TABLE_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "gate table unreadable")?;
    if bytes.len() as u64 > TABLE_MAX {
        return Err("gate table over 64 KiB");
    }
    let sha = sha256(&bytes).map_err(|_| "SHA-256 unavailable")?;
    Ok((hex(&sha), bytes))
}

/// schema 1. 모든 필드가 필수이고 알 수 없는 필드는 거부한다. 같은 키의 행이 둘이면 표 전체를 거부한다.
pub fn parse_table(bytes: &[u8]) -> Result<Vec<Row>, &'static str> {
    let root = parse(bytes).map_err(|_| "gate table is not strict JSON")?;
    let [version, rows] = exact(&root, ["version", "rows"]).ok_or("gate table schema")?;
    if *version != Json::Number("1".into()) {
        return Err("gate table version");
    }
    let Json::Array(rows) = rows else {
        return Err("gate table schema");
    };
    let rows: Vec<Row> = rows
        .iter()
        .map(row)
        .collect::<Option<_>>()
        .ok_or("gate table row schema")?;
    if rows
        .iter()
        .enumerate()
        .any(|(i, r)| rows[..i].iter().any(|o| o.key == r.key))
    {
        return Err("gate table has two rows for one key");
    }
    Ok(rows)
}

/// 현재 키와 정확히 같은 행이고, 현재 문자 드라이브 종류가 모두 그 행의 집합 안이다.
pub fn find<'a>(rows: &'a [Row], key: &Key, drive_types: &[&str]) -> Result<&'a Row, &'static str> {
    let row = rows
        .iter()
        .find(|r| r.key == *key)
        .ok_or("no row for this key")?;
    if drive_types
        .iter()
        .all(|t| row.drive_types.iter().any(|d| d == t))
    {
        Ok(row)
    } else {
        Err("lettered drive types outside the row")
    }
}

fn row(value: &Json) -> Option<Row> {
    let [
        key,
        edition,
        drives,
        token,
        subtree,
        deny_list,
        gates,
        kinds,
        parent,
        approved,
    ] = exact(
        value,
        [
            "key",
            "edition",
            "drive_types",
            "worker_token",
            "subtree_dacl_sha256",
            "deny_list",
            "gates",
            "host_token_kinds",
            "parent_job",
            "approved_at",
        ],
    )?;
    let [cli, worker, release, build, revision, arch] = exact(
        key,
        [
            "cli_sha256",
            "worker_sha256",
            "release",
            "build",
            "revision",
            "arch",
        ],
    )?;
    let key = Key {
        cli_sha256: sha(cli)?,
        worker_sha256: sha(worker)?,
        release: label(release)?,
        build: uint(build)?,
        revision: uint(revision)?,
        arch: label(arch).filter(|a| a == "x64" || a == "arm64")?,
    };
    let Json::Array(gates) = gates else {
        return None;
    };
    let gate_ok = |(entry, id): (&Json, &str)| {
        exact(entry, ["gate", "ledger", "evidence_sha256"]).is_some_and(|[gate, ledger, hash]| {
            *gate == Json::String(id.into()) && label(ledger).is_some() && sha(hash).is_some()
        })
    };
    let recorded = label(edition).is_some()
        && gates.len() == GATES.len()
        && gates.iter().zip(GATES).all(gate_ok)
        && sha(subtree).is_some()
        && set(kinds, |k| TOKEN_KINDS.contains(&k)).is_some_and(|k| !k.is_empty())
        && matches!(parent, Json::Bool(_))
        && label(approved).is_some();
    if !recorded {
        return None;
    }
    Some(Row {
        key,
        drive_types: set(drives, |d| DRIVE_TYPES.contains(&d)).filter(|d| !d.is_empty())?,
        worker_token: set(token, token_entry)?,
        subtree_dacl_sha256: sha(subtree)?,
        deny_list: deny_list_value(deny_list)?,
    })
}

/// 행의 `deny_list`: 정렬·중복 없는 문자열 배열이고, 줄마다 P0가 다시 여는 두 루트(`readonly0`·`readonly1`)
/// 레이블 기준이어야 한다(절대 경로·`..`·모르는 레이블은 거부).
fn deny_list_value(value: &Json) -> Option<Vec<String>> {
    let Json::Array(items) = value else {
        return None;
    };
    let roots = ["readonly0".to_owned(), "readonly1".to_owned()];
    let list: Vec<String> = items
        .iter()
        .map(|item| match item {
            Json::String(s) if policy::listed_path(s, &roots).is_some() => Some(s.clone()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    list.windows(2).all(|w| w[0] < w[1]).then_some(list)
}

static NULL: Json = Json::Null;

/// key가 정확히 keys인 객체의 값들.
fn exact<'a, const N: usize>(value: &'a Json, keys: [&str; N]) -> Option<[&'a Json; N]> {
    let Json::Object(pairs) = value else {
        return None;
    };
    if pairs.len() != N {
        return None;
    }
    let mut out = [&NULL; N];
    for (slot, key) in out.iter_mut().zip(keys) {
        *slot = pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)?;
    }
    Some(out)
}

fn sha(value: &Json) -> Option<String> {
    match value {
        Json::String(s)
            if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Some(s.clone())
        }
        _ => None,
    }
}

/// 1–64바이트 ASCII 표기.
fn label(value: &Json) -> Option<String> {
    match value {
        Json::String(s)
            if (1..=64).contains(&s.len())
                && s.bytes().all(|b| b == b' ' || b.is_ascii_graphic()) =>
        {
            Some(s.clone())
        }
        _ => None,
    }
}

fn uint(value: &Json) -> Option<u32> {
    match value {
        Json::Number(n) if n.bytes().all(|b| b.is_ascii_digit()) => n.parse().ok(),
        _ => None,
    }
}

/// 중복 없는 문자열 집합(정렬).
fn set(value: &Json, ok: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let Json::Array(items) = value else {
        return None;
    };
    let mut out: Vec<String> = items
        .iter()
        .map(|item| match item {
            Json::String(s) if ok(s) => Some(s.clone()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    out.sort();
    out.windows(2).all(|w| w[0] != w[1]).then_some(out)
}

/// `group:SID:0xATTR`, `privilege:NAME:0xATTR` 또는 `capability:S-1-15-3-…:0xATTR`(속성은 8자리 hex). 셋 다
/// [`super::process::TokenFacts::gate_set`]이 내는 형식이다(spec §3: 행 토큰 집합에 capability도 든다).
fn token_entry(entry: &str) -> bool {
    let body = entry
        .strip_prefix("group:S-1-")
        .or_else(|| entry.strip_prefix("privilege:Se"))
        .or_else(|| entry.strip_prefix("capability:S-1-15-3-"));
    let attrs = entry.rsplit_once(":0x").map(|(_, a)| a);
    entry.len() <= 256
        && body.is_some_and(|b| b.bytes().all(|c| c.is_ascii_graphic()))
        && attrs.is_some_and(|a| {
            a.len() == 8 && a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const H1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    fn table(edit: impl Fn(&mut String)) -> Vec<u8> {
        let gates: Vec<String> = GATES
            .iter()
            .map(|g| {
                format!(r#"{{"gate":"{g}","ledger":"status B-06 {g}","evidence_sha256":"{H1}"}}"#)
            })
            .collect();
        let mut text = format!(
            r#"{{"version":1,"rows":[{{"key":{{"cli_sha256":"{H1}","worker_sha256":"{H2}","release":"25H2","build":26200,"revision":9300,"arch":"x64"}},"edition":"Professional","drive_types":["fixed","removable"],"worker_token":["group:S-1-1-0:0x00000007","privilege:SeChangeNotifyPrivilege:0x00000003"],"subtree_dacl_sha256":"{H2}","deny_list":["readonly1\\config","readonly1\\drivers\\x.sys"],"gates":[{}],"host_token_kinds":["default","full"],"parent_job":false,"approved_at":"2026-12-04T10:00:00+09:00"}}]}}"#,
            gates.join(",")
        );
        edit(&mut text);
        text.into_bytes()
    }

    fn current() -> Key {
        Key {
            cli_sha256: H1.into(),
            worker_sha256: H2.into(),
            release: "25H2".into(),
            build: 26200,
            revision: 9300,
            arch: "x64".into(),
        }
    }

    #[test]
    fn valid_row_matches_exact_key_and_drive_type_subset() {
        let rows = parse_table(&table(|_| {})).unwrap();
        let row = find(&rows, &current(), &["fixed"]).unwrap();
        assert_eq!(
            row.worker_token,
            [
                "group:S-1-1-0:0x00000007",
                "privilege:SeChangeNotifyPrivilege:0x00000003"
            ]
        );
        assert_eq!(
            find(&rows, &current(), &["fixed", "remote"]).unwrap_err(),
            "lettered drive types outside the row"
        );
        // UBR가 하나만 달라도 다른 키다.
        let next = Key {
            revision: 9301,
            ..current()
        };
        assert_eq!(
            find(&rows, &next, &["fixed"]).unwrap_err(),
            "no row for this key"
        );
        assert_eq!(
            find(&[], &current(), &[]).unwrap_err(),
            "no row for this key"
        );
    }

    /// m2-followups AC-5: the revision is a full u32 end to end (parse, exact match, stale line); no digit is cut,
    /// padded or re-formatted, and a value above u32::MAX is refused.
    #[test]
    fn five_digit_revisions_round_trip_exactly() {
        for revision in [9999u32, 10000, 54321] {
            let rows = parse_table(&table(|t| {
                *t = t.replacen(
                    r#""revision":9300"#,
                    &format!(r#""revision":{revision}"#),
                    1,
                )
            }))
            .unwrap();
            let key = Key {
                revision,
                ..current()
            };
            assert_eq!(rows[0].key, key);
            assert!(find(&rows, &key, &["fixed"]).is_ok(), "{revision}");
            for other in [revision + 1, revision / 10] {
                let key = Key {
                    revision: other,
                    ..current()
                };
                assert_eq!(
                    find(&rows, &key, &["fixed"]).unwrap_err(),
                    "no row for this key",
                    "{revision} vs {other}"
                );
            }
            assert_eq!(
                stale_line(&key, "r", "f", 7),
                format!("{H1}:{H2}:25H2:26200.{revision}:x64\tr\tf\t7\n")
            );
        }
        for bad in [
            "4294967296",
            "99999999999999999999",
            "-1",
            "10000.0",
            "+10000",
        ] {
            let table = table(|t| {
                *t = t.replacen(r#""revision":9300"#, &format!(r#""revision":{bad}"#), 1)
            });
            assert!(parse_table(&table).is_err(), "{bad}");
        }
        let max = table(|t| *t = t.replacen("9300", "4294967295", 1));
        assert_eq!(parse_table(&max).unwrap()[0].key.revision, u32::MAX);
    }

    /// plan §2-14: 에디션은 키가 아니라 기록 속성이다. 값이 달라도 대조는 같고, 키 안의 edition은 schema 위반이다.
    #[test]
    fn edition_is_a_recorded_attribute_not_a_key() {
        let enterprise = table(|t| {
            *t = t.replacen(
                r#""edition":"Professional""#,
                r#""edition":"Enterprise""#,
                1,
            )
        });
        let rows = parse_table(&enterprise).unwrap();
        assert!(find(&rows, &current(), &["fixed"]).is_ok());
        let in_key = table(|t| {
            *t = t.replacen(r#""edition":"Professional","#, "", 1).replacen(
                r#""release":"25H2""#,
                r#""edition":"Professional","release":"25H2""#,
                1,
            )
        });
        assert_eq!(parse_table(&in_key).unwrap_err(), "gate table row schema");
        let missing = table(|t| *t = t.replacen(r#""edition":"Professional","#, "", 1));
        assert_eq!(parse_table(&missing).unwrap_err(), "gate table row schema");
    }

    #[test]
    fn schema_drift_unknown_fields_and_duplicates_are_refused() {
        let cases = [
            (r#""version":1"#, r#""version":2"#, "gate table version"),
            (
                r#""version":1,"#,
                r#""version":1,"extra":0,"#,
                "gate table schema",
            ),
            (
                r#""parent_job":false"#,
                r#""parent_job":false,"note":"x""#,
                "gate table row schema",
            ),
            (
                r#""arch":"x64""#,
                r#""arch":"x86""#,
                "gate table row schema",
            ),
            (
                r#""build":26200"#,
                r#""build":"26200""#,
                "gate table row schema",
            ),
            (
                r#""gate":"N-09""#,
                r#""gate":"N-10""#,
                "gate table row schema",
            ),
            (
                r#""drive_types":["fixed","removable"]"#,
                r#""drive_types":["fixed","fixed"]"#,
                "gate table row schema",
            ),
            (
                r#""drive_types":["fixed","removable"]"#,
                r#""drive_types":[]"#,
                "gate table row schema",
            ),
            (
                r#""host_token_kinds":["default","full"]"#,
                r#""host_token_kinds":["admin"]"#,
                "gate table row schema",
            ),
            (r#"0x00000007""#, r#"7""#, "gate table row schema"),
            (r#"0x00000007""#, r#"0x0000000A""#, "gate table row schema"),
            (
                r#""approved_at":"2026-12-04T10:00:00+09:00""#,
                r#""approved_at":"""#,
                "gate table row schema",
            ),
        ];
        for (from, to, why) in cases {
            let bad = table(|t| *t = t.replacen(from, to, 1));
            assert_ne!(bad, table(|_| {}), "{from}");
            assert_eq!(parse_table(&bad).unwrap_err(), why, "{to}");
        }
        let short = table(|t| {
            *t = t.replacen(
                &format!(
                    r#",{{"gate":"N-09","ledger":"status B-06 N-09","evidence_sha256":"{H1}"}}"#
                ),
                "",
                1,
            )
        });
        assert_eq!(parse_table(&short).unwrap_err(), "gate table row schema");
        let twice = table(|t| {
            let row = &t[t.find(r#"{"key""#).unwrap()..t.rfind("]}").unwrap()];
            *t = t.replacen(row, &format!("{row},{row}"), 1);
        });
        assert_eq!(
            parse_table(&twice).unwrap_err(),
            "gate table has two rows for one key"
        );
        assert_eq!(
            parse_table(b"{").unwrap_err(),
            "gate table is not strict JSON"
        );
        assert_eq!(parse_table(br#"{"version":1,"rows":[]}"#).unwrap(), []);
    }

    /// plan §2-23 h (2): 행 parser는 정확히 새 키 `deny_list`만 더 받는다. 값은 정렬·중복 없는 P0 레이블(`readonly0`·
    /// `readonly1`) 기준 줄이고 판정 해시와 함께 보관한다.
    #[test]
    fn deny_list_is_the_only_new_row_key_and_is_validated() {
        let rows = parse_table(&table(|_| {})).unwrap();
        assert_eq!(rows[0].subtree_dacl_sha256, H2);
        assert_eq!(
            rows[0].deny_list,
            [r"readonly1\config", r"readonly1\drivers\x.sys"]
        );
        let list = r#""deny_list":["readonly1\\config","readonly1\\drivers\\x.sys"]"#;
        let empty = table(|t| *t = t.replacen(list, r#""deny_list":[]"#, 1));
        assert!(parse_table(&empty).unwrap()[0].deny_list.is_empty());
        for to in [
            "",
            r#""deny_list":["readonly1\\drivers\\x.sys","readonly1\\config"]"#,
            r#""deny_list":["readonly1\\config","readonly1\\config"]"#,
            r#""deny_list":["C:\\Windows\\System32\\config"]"#,
            r#""deny_list":["readonly1\\..\\config"]"#,
            r#""deny_list":["readonly2\\listed-deny.txt"]"#,
            r#""deny_list":"readonly1\\config""#,
            r#""deny_list":[1]"#,
        ] {
            let bad = table(|t| {
                *t = if to.is_empty() {
                    t.replacen(&format!("{list},"), "", 1)
                } else {
                    t.replacen(list, to, 1)
                }
            });
            assert_ne!(bad, table(|_| {}), "{to}");
            assert_eq!(
                parse_table(&bad).unwrap_err(),
                "gate table row schema",
                "{to}"
            );
        }
        let extra = table(|t| *t = t.replacen(list, &format!(r#"{list},"deny_extra":[]"#), 1));
        assert_eq!(parse_table(&extra).unwrap_err(), "gate table row schema");
    }

    /// plan §2-23 a·h: stale-gate-row는 없음(NotFound)일 때만 없는 것이다. 파일·디렉터리·읽지 못함은 있음이다. 줄에는
    /// 행 키·두 해시·시각만 있다.
    #[test]
    fn stale_latch_presence_and_line_follow_the_cleanup_latch_rule() {
        assert!(!stale_present(&Err(io::ErrorKind::NotFound.into())));
        assert!(stale_present(&Err(io::ErrorKind::PermissionDenied.into())));
        assert!(stale_present(&Err(io::Error::from_raw_os_error(5))));
        assert!(stale_present(&fs::symlink_metadata(std::env::temp_dir())));
        assert_eq!(STALE_LATCH, "stale-gate-row");
        let line = stale_line(&current(), "r", "f", 7);
        assert_eq!(line, format!("{H1}:{H2}:25H2:26200.9300:x64\tr\tf\t7\n"));
    }

    #[test]
    fn demoted_host_token_kind_is_recorded_outside_the_key() {
        let base = parse_table(&table(|_| {})).unwrap();
        for kinds in [
            r#"["demoted"]"#,
            r#"["default","demoted","full","limited"]"#,
        ] {
            let demoted = parse_table(&table(|t| {
                *t = t.replacen(r#"["default","full"]"#, kinds, 1);
            }))
            .unwrap();
            // 종류는 기록만 하며 Key·Row 어디에도 들어가지 않는다.
            assert_eq!(demoted.len(), 1);
            assert!(demoted[0].key == base[0].key, "{kinds}");
        }
        assert_eq!(TOKEN_KINDS, ["default", "full", "limited", "demoted"]);
    }

    /// 첫 실제 행(2026-12-09): loader는 런타임이 내는 값을 그대로 받아야 한다. gate_set(capability 포함)·문자 드라이브
    /// 종류·하위 트리 검사 deny_list(공백·`%`·`{}` 이름, 512개)로 만든 행이 64 KiB 안에서 parse_table·find·Ready 토큰
    /// 대조를 통과하고, 토큰 항목 하나만 달라도 대조에서 떨어진다.
    #[test]
    fn a_row_built_from_runtime_values_loads_and_matches_the_ready_token_set() {
        use super::super::credit;
        use super::super::policy::SubtreeScan;
        use super::super::process::TokenFacts;
        use crate::Policy;
        let token = TokenFacts {
            app_container: true,
            capabilities: 1,
            capability_sids: vec![(
                "S-1-15-3-1024-1065365936-1281604716-3511738428-1654721687-432734479-3232135806-4053264122-3456934681".into(),
                4,
            )],
            groups: vec![
                ("S-1-1-0".into(), 7),
                ("S-1-5-5-0-123456".into(), 0xC000_0007),
                ("S-1-15-2-1".into(), 7),
                ("S-1-16-4096".into(), 0x60),
            ],
            privileges: vec![("SeChangeNotifyPrivilege".into(), 3)],
            ..TokenFacts::default()
        };
        let seen = token.gate_set();
        assert!(seen.iter().any(|e| e.starts_with("capability:S-1-15-3-")));
        let mut modifiable: Vec<(String, String)> = (0..508)
            .map(|i| {
                (
                    format!(r"readonly1\winevt\Logs\Microsoft-Windows-Intel-SST-OED%4IntcOED_ETW_Telemetry-{i:03}.evtx"),
                    String::new(),
                )
            })
            .collect();
        modifiable.push((
            r"readonly1\winevt\Logs\Intel-SST-OED%4IntcOED_ETW_Telemetry.evtx".into(),
            String::new(),
        ));
        modifiable.push((
            r"readonly1\SMI\Store\Machine\SCHEMA.DAT{2ad838c8-6b0c-11f0-9a3e-000d3a1b2c3d}.TM.blf"
                .into(),
            String::new(),
        ));
        let scan = SubtreeScan {
            modifiable_entries: modifiable,
            unreadable_entries: vec![
                (r"readonly0\Program Files (x86)\a b".into(), "5".into()),
                (r"readonly1\Tasks\x".into(), "5".into()),
            ],
            ..SubtreeScan::default()
        };
        let deny = scan.deny_list();
        assert_eq!(deny.len(), 512);
        let strings =
            |v: &[String]| Json::Array(v.iter().map(|s| Json::String(s.clone())).collect());
        let gates: Vec<Json> = GATES
            .iter()
            .map(|g| {
                Json::Object(vec![
                    ("gate".into(), Json::String((*g).into())),
                    ("ledger".into(), Json::String(format!("B-06 {g} PASS"))),
                    ("evidence_sha256".into(), Json::String(H1.into())),
                ])
            })
            .collect();
        let build = |token: &[String]| {
            let key = Json::Object(vec![
                ("cli_sha256".into(), Json::String(H1.into())),
                ("worker_sha256".into(), Json::String(H2.into())),
                ("release".into(), Json::String("25H2".into())),
                ("build".into(), Json::Number("26200".into())),
                ("revision".into(), Json::Number("9300".into())),
                ("arch".into(), Json::String("x64".into())),
            ]);
            let row = Json::Object(vec![
                ("key".into(), key),
                ("edition".into(), Json::String("Professional".into())),
                (
                    "drive_types".into(),
                    strings(&["fixed".into(), "removable".into()]),
                ),
                ("worker_token".into(), strings(token)),
                (
                    "subtree_dacl_sha256".into(),
                    Json::String(scan.verdict_sha256().unwrap()),
                ),
                ("deny_list".into(), strings(&deny)),
                ("gates".into(), Json::Array(gates.clone())),
                (
                    "host_token_kinds".into(),
                    strings(&["demoted".into(), "limited".into()]),
                ),
                ("parent_job".into(), Json::Bool(true)),
                (
                    "approved_at".into(),
                    Json::String("2026-12-09T15:00:00+09:00".into()),
                ),
            ]);
            Json::Object(vec![
                ("version".into(), Json::Number("1".into())),
                ("rows".into(), Json::Array(vec![row])),
            ])
            .to_bytes()
            .unwrap()
        };
        let bytes = build(&seen);
        assert!(
            (40_000..TABLE_MAX as usize).contains(&bytes.len()),
            "{}",
            bytes.len()
        );
        let rows = parse_table(&bytes).unwrap();
        let row = find(&rows, &current(), &["fixed"]).unwrap();
        assert_eq!(row.deny_list, deny);
        assert_eq!(row.subtree_dacl_sha256, scan.verdict_sha256().unwrap());
        assert_eq!(
            credit(true, Some(&row.worker_token), Some(&seen), true),
            Policy::P0.required()
        );
        // 행의 토큰 항목 하나(capability 속성)만 달라도 Ready 대조는 P0를 인정하지 않는다.
        let other: Vec<String> = seen
            .iter()
            .map(|e| e.replace(":0x00000004", ":0x00000006"))
            .collect();
        assert_ne!(other, seen);
        let rows = parse_table(&build(&other)).unwrap();
        assert_eq!(
            credit(true, Some(&rows[0].worker_token), Some(&seen), true),
            crate::policy::PER_RUN
        );
        // 모르는 종류의 토큰 항목은 여전히 schema 위반이다.
        let unknown: Vec<String> = seen
            .iter()
            .map(|e| e.replace("capability:S-1-15-3-", "capability:S-1-5-"))
            .collect();
        assert_eq!(
            parse_table(&build(&unknown)).unwrap_err(),
            "gate table row schema"
        );
    }

    #[test]
    fn table_root_comes_only_from_the_release_image_path() {
        let exe = Path::new(r"D:\repo\target\x86_64-pc-windows-msvc\release\codemode.exe");
        assert_eq!(release_root(exe), Some(Path::new(r"D:\repo")));
        for other in [
            r"D:\repo\target\x86_64-pc-windows-msvc\debug\codemode.exe",
            r"D:\repo\target\release\codemode.exe",
            r"D:\repo\target\x86_64-pc-windows-msvc\release\codemode-worker.exe",
            r"target\x86_64-pc-windows-msvc\release\codemode.exe",
        ] {
            assert_eq!(release_root(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn cng_sha256_matches_known_digest() {
        assert_eq!(
            hex(&sha256(b"abc").unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

//! File steps of the installer: the lock, the v0.2.0 members, the pointer, the hash check and the non-following tree
//! removal. Nothing here follows a link: a link is never opened as its target, never deleted, and is reported.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use codemode_sandbox::windows::{hex, is_version, redact_io, replace_file, sha256};

use super::manifest::{EXES, MAX_FILE_BYTES};
use super::{BUSY, ERROR, REFUSED, Stop, Target};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const ERROR_SHARING_VIOLATION: i32 = 32;

/// The README's one-time steps for a v0.2.0 install (S3).
const LEGACY_LINE: &str = "a v0.2.0 install was found in %LOCALAPPDATA%\\local-codemode; follow the one-time steps in the README (close Host sessions, copy settings.json to ~/.local-codemode, run the v0.2.0 install.ps1 -Action Uninstall -Purge), then run codemode install again; nothing was changed";

/// The v0.2.0 members of `LA` (S3); also one of the three executables directly in `LA\bin`.
const LEGACY_MEMBERS: [&str; 8] = [
    "install.ps1",
    "install.ps1.old",
    "install.ps1.new",
    "expected-version",
    "bin.old",
    "records",
    "runs",
    "settings.json",
];

pub fn canonical(path: &Path) -> Option<PathBuf> {
    codemode_sandbox::windows::canonical_path(path)
}

/// True for symbolic links, junctions and every other reparse point.
pub fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// The entry's own metadata (a link is not followed); None when it does not exist.
pub fn entry(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The names in a directory; empty when it does not exist.
pub fn names(dir: &Path) -> io::Result<Vec<String>> {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names = Vec::new();
    for item in read {
        names.push(item?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn io_stop(id: &'static str, e: &io::Error) -> Stop {
    Stop::new(ERROR, id, redact_io(e))
}

/// `LA` must be a plain directory when it exists.
pub fn check_root(la: &Path) -> Result<bool, Stop> {
    match entry(la).map_err(|e| io_stop("root_unreadable", &e))? {
        None => Ok(false),
        Some(meta) if is_link(&meta) => {
            Err(Stop::new(ERROR, "reparse_refused", "the install folder"))
        }
        Some(meta) if !meta.is_dir() => Err(Stop::new(ERROR, "root_not_directory", "")),
        Some(_) => Ok(true),
    }
}

/// The members of `LA` this installer writes through must not be links (checked under the lock, before any change).
pub fn refuse_links(la: &Path) -> Result<(), Stop> {
    for name in ["bin", "staging", "install.lock", super::guard::NAME] {
        let meta = entry(&la.join(name)).map_err(|e| io_stop("root_unreadable", &e))?;
        if meta.is_some_and(|m| is_link(&m)) {
            return Err(Stop::new(ERROR, "reparse_refused", name));
        }
    }
    Ok(())
}

/// S3: exit 3 when `LA` holds any v0.2.0 member; reads only.
pub fn refuse_legacy(la: &Path) -> Result<(), Stop> {
    if !check_root(la)? {
        return Ok(());
    }
    let top = names(la).map_err(|e| io_stop("root_unreadable", &e))?;
    let bin = la.join("bin");
    let flat = match entry(&bin).map_err(|e| io_stop("root_unreadable", &e))? {
        Some(meta) if meta.is_dir() && !is_link(&meta) => {
            names(&bin).map_err(|e| io_stop("root_unreadable", &e))?
        }
        _ => Vec::new(),
    };
    let legacy = top
        .iter()
        .any(|n| LEGACY_MEMBERS.iter().any(|m| m.eq_ignore_ascii_case(n)))
        || flat
            .iter()
            .any(|n| EXES.iter().any(|e| e.eq_ignore_ascii_case(n)));
    if legacy {
        return Err(Stop::new(REFUSED, "v0.2.0_install_found", LEGACY_LINE));
    }
    Ok(())
}

/// `LA\install.lock`, opened without sharing and held by the returned file; another holder is exit 4. Creates `LA`.
pub fn lock(la: &Path) -> Result<File, Stop> {
    fs::create_dir_all(la).map_err(|e| io_stop("root_unwritable", &e))?;
    let path = la.join("install.lock");
    if entry(&path)
        .map_err(|e| io_stop("lock_failed", &e))?
        .is_some_and(|m| is_link(&m) || !m.is_file())
    {
        return Err(Stop::new(ERROR, "reparse_refused", "install.lock"));
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&path)
        .map_err(|e| match e.raw_os_error() {
            Some(ERROR_SHARING_VIOLATION) => Stop::new(
                BUSY,
                "busy",
                "another codemode install, update or uninstall runs",
            ),
            _ => io_stop("lock_failed", &e),
        })
}

/// The version `bin\current` names: a regular file that is not a link, at most 16 bytes, exactly a version in ASCII.
pub fn read_pointer(bin: &Path) -> Option<String> {
    let path = bin.join("current");
    let meta = entry(&path).ok()??;
    if is_link(&meta) || !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .ok()?
        .take(17)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    (text.len() <= 16 && is_version(&text)).then_some(text)
}

/// The pointer step: `bin\current.tmp` (ASCII version, no line end, no BOM, flushed), then one write-through rename over
/// `bin\current`.
pub fn write_pointer(bin: &Path, version: &str) -> io::Result<()> {
    let tmp = bin.join("current.tmp");
    if let Some(meta) = entry(&tmp)? {
        if is_link(&meta) || !meta.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::remove_file(&tmp)?;
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    file.write_all(version.as_bytes())?;
    file.sync_all()?;
    drop(file);
    replace_file(&tmp, &bin.join("current")).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// The lowercase hex SHA-256 of a regular file of at most [`MAX_FILE_BYTES`]; None when it is larger.
pub fn file_sha256(path: &Path) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(None);
    }
    Ok(Some(hex(&sha256(&bytes)?)))
}

/// What a version directory holds compared with a target.
#[derive(Debug, Eq, PartialEq)]
pub enum Held {
    Absent,
    /// Exactly the three regular files with the target's hashes.
    Same,
    Other,
}

pub fn version_dir(dir: &Path, target: &Target) -> io::Result<Held> {
    let Some(meta) = entry(dir)? else {
        return Ok(Held::Absent);
    };
    if is_link(&meta) || !meta.is_dir() || !only_executables(dir)? || names(dir)?.len() != 3 {
        return Ok(Held::Other);
    }
    for asset in &target.assets {
        if file_sha256(&dir.join(asset.name))?.as_deref() != Some(asset.sha256.as_str()) {
            return Ok(Held::Other);
        }
    }
    Ok(Held::Same)
}

/// True when every entry of `dir` is one of the three executables as a regular file that is not a link.
pub fn only_executables(dir: &Path) -> io::Result<bool> {
    for name in names(dir)? {
        let meta = fs::symlink_metadata(dir.join(&name))?;
        if !EXES.contains(&name.as_str()) || is_link(&meta) || !meta.is_file() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes a file or a tree bottom-up without following links. A link (and so the directory holding it) is kept, and
/// every entry that stays is added to `kept` as a path relative to `base`. True when `path` is gone.
pub fn remove_tree(path: &Path, base: &Path, kept: &mut Vec<String>) -> bool {
    let meta = match entry(path) {
        Ok(None) => return true,
        Ok(Some(meta)) => meta,
        Err(_) => {
            kept.push(relative(path, base));
            return false;
        }
    };
    if is_link(&meta) {
        kept.push(relative(path, base));
        return false;
    }
    let removed = if meta.is_dir() {
        let mut all = true;
        match names(path) {
            Ok(names) => {
                for name in names {
                    all &= remove_tree(&path.join(name), base, kept);
                }
            }
            Err(_) => all = false,
        }
        all && fs::remove_dir(path).is_ok()
    } else {
        if meta.permissions().readonly() {
            let mut writable = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            writable.set_readonly(false);
            let _ = fs::set_permissions(path, writable);
        }
        fs::remove_file(path).is_ok()
    };
    if !removed && !kept.iter().any(|k| is_under(k, &relative(path, base))) {
        kept.push(relative(path, base));
    }
    removed
}

/// True when `inner` is `outer` or below it (relative report paths).
fn is_under(inner: &str, outer: &str) -> bool {
    inner == outer || inner.starts_with(&format!("{outer}\\"))
}

/// The report form of a path: relative to `base` when below it, else the final name only.
pub fn relative(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty())
        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Milliseconds since the Unix epoch, for the `sweep-<ms>` and `codemode-uninstall-<ms>.exe` names.
pub fn millis(now: std::time::SystemTime) -> u128 {
    now.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// The first free name `<dir>\<prefix><ms><suffix>`, counting up from the given milliseconds.
pub fn free_name(dir: &Path, prefix: &str, ms: u128, suffix: &str) -> PathBuf {
    (ms..)
        .map(|n| dir.join(format!("{prefix}{n}{suffix}")))
        .find(|p| matches!(entry(p), Ok(None)))
        .unwrap_or_else(|| dir.join(format!("{prefix}{ms}{suffix}")))
}

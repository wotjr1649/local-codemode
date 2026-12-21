//! Install layout primitives (install-layout S3, S4): the Known Folder roots, the placement rule of an image with its
//! held version directory, the unit rename of a version directory and the pointer replace. Paths are canonical with
//! the verbatim prefix of a drive path dropped, as the state root rule has them.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileRenameInfo, GetFileInformationByHandle, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    MoveFileExW, OPEN_EXISTING, SYNCHRONIZE, SetFileInformationByHandle,
};

use super::{Folder, KNOWN_FOLDER_UNAVAILABLE, canonical, check, install_dir, known_folder, owned};

/// The install root name below the Known Folder LocalAppData.
pub const INSTALL_DIR_NAME: &str = "local-codemode";
/// The state root name below the Known Folder Profile.
pub const STATE_DIR_NAME: &str = ".local-codemode";

/// The refusal of a serving or image-starting command whose image lies under the install root but not directly in a
/// version directory, or whose version directory cannot be held (S4).
pub const DISPLACED: &str = "image not in an installed version directory";

/// The Known Folder LocalAppData (`SHGetKnownFolderPath`, never the environment); None when it cannot be read.
pub fn local_app_data() -> Option<PathBuf> {
    known_folder(Folder::LocalAppData)
}

/// The Known Folder Profile; None when it cannot be read.
pub fn profile() -> Option<PathBuf> {
    known_folder(Folder::Profile)
}

/// The canonical form of an existing path, the verbatim prefix of a drive path dropped; None when it does not exist.
pub fn canonical_path(path: &Path) -> Option<PathBuf> {
    canonical(path)
}

/// True when `path` lies strictly below `dir` (ASCII case-insensitive, both in the same canonical form).
pub fn is_inside(path: &Path, dir: &Path) -> bool {
    let (Some(path), Some(dir)) = (path.to_str(), dir.to_str()) else {
        return false;
    };
    let dir = dir.trim_end_matches('\\');
    path.len() > dir.len() + 1
        && path.as_bytes()[dir.len()] == b'\\'
        && path[..dir.len()].eq_ignore_ascii_case(dir)
}

/// Where an image directory lies relative to the install root `LA`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Placement {
    /// Not under `LA` (tests, conformance roots): unaffected.
    Outside,
    /// Directly in `LA\bin\<V>\`.
    Installed,
    /// Under `LA` anywhere else: a staging or swept directory, or `LA` itself.
    Displaced,
}

/// The placement of the canonical image directory `install`; `la` is the canonical `LA`, None when it does not exist.
pub fn placement_of(install: &Path, la: Option<&Path>) -> Placement {
    let Some(la) = la else {
        return Placement::Outside;
    };
    let same = |a: &Path, b: &Path| matches!((a.to_str(), b.to_str()), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
    if !same(install, la) && !is_inside(install, la) {
        return Placement::Outside;
    }
    let versioned = install
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(super::is_version);
    match install.parent() {
        Some(parent) if versioned && same(parent, &la.join("bin")) => Placement::Installed,
        _ => Placement::Displaced,
    }
}

/// S4: for `codemode relay` and `run-code`, before settings or policy are read. An installed image holds its version
/// directory for as long as the returned handle lives, so a sweep or uninstall cannot rename it; a displaced image
/// refuses; an image outside the install root holds nothing.
pub fn hold_own_version_dir() -> Result<Option<File>, &'static str> {
    let install = install_dir()?;
    let la = local_app_data().ok_or(KNOWN_FOLDER_UNAVAILABLE)?;
    match placement_of(&install, canonical(&la.join(INSTALL_DIR_NAME)).as_deref()) {
        Placement::Outside => Ok(None),
        Placement::Displaced => Err(DISPLACED),
        Placement::Installed => hold_dir(&install).map(Some).map_err(|_| DISPLACED),
    }
}

/// Opens a directory, not through a link, with a handle that shares read and write but not delete. While it lives, an
/// open with delete access, and so a rename or a delete of the directory, fails with a sharing violation.
pub fn hold_dir(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    let attributes = file.metadata()?.file_attributes();
    plain_dir(attributes).then_some(file).ok_or_else(not_plain)
}

fn plain_dir(attributes: u32) -> bool {
    attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

fn not_plain() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a plain directory")
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// A version directory opened with delete access for the S4 unit rename.
pub struct DeleteHandle(OwnedHandle);

/// Opens a plain directory (not a link) with delete access. The open fails while any other handle to it lacks delete
/// sharing, as a held version directory does; while this handle lives, such a hold cannot be taken.
pub fn open_for_delete(dir: &Path) -> io::Result<DeleteHandle> {
    let path = wide(dir);
    // SAFETY: a NUL-terminated path and no security attributes; the handle is not inheritable.
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let handle = owned(raw)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: a valid handle and a local output structure.
    check(unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) })?;
    plain_dir(info.dwFileAttributes)
        .then_some(DeleteHandle(handle))
        .ok_or_else(not_plain)
}

impl DeleteHandle {
    /// Renames the opened directory to the absolute path `to` on the same volume, never replacing an existing entry.
    pub fn rename_to(&self, to: &Path) -> io::Result<()> {
        let name: Vec<u16> = to.as_os_str().encode_wide().collect();
        let header = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let size = header + (name.len() + 1) * 2;
        // u64 cells keep the structure aligned; the zeroed tail is the terminator.
        let mut buf = vec![0u64; size.div_ceil(8)];
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: the buffer is aligned, zeroed (ReplaceIfExists false, no root directory) and holds the header plus
        // the name and its terminator.
        unsafe {
            (*info).FileNameLength = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (&raw mut (*info).FileName).cast::<u16>(),
                name.len(),
            );
        }
        // SAFETY: a valid handle with delete access and a buffer of the given size.
        check(unsafe {
            SetFileInformationByHandle(
                self.0.as_raw_handle(),
                FileRenameInfo,
                buf.as_ptr().cast(),
                size as u32,
            )
        })
    }
}

/// Replaces `to` with `from` in one rename (`MoveFileExW` replace, write-through), as the pointer step needs.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    // SAFETY: two NUL-terminated paths.
    check(unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(case: &str) -> PathBuf {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-roots");
        std::fs::create_dir_all(&base).unwrap();
        let t = canonical(&base)
            .unwrap()
            .join(format!("sandbox-layout-{case}"));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(&t).unwrap();
        t
    }

    #[test]
    fn placement_rows() {
        let la = Path::new(r"C:\u\la\local-codemode");
        for (install, want) in [
            (r"C:\u\la\local-codemode\bin\0.3.0", Placement::Installed),
            (r"C:\U\LA\LOCAL-CODEMODE\BIN\0.3.0", Placement::Installed),
            (r"C:\u\la\local-codemode\bin\current", Placement::Displaced),
            (r"C:\u\la\local-codemode\bin", Placement::Displaced),
            (r"C:\u\la\local-codemode", Placement::Displaced),
            (
                r"C:\u\la\local-codemode\staging\0.3.0\bin",
                Placement::Displaced,
            ),
            (
                r"C:\u\la\local-codemode\staging\sweep-1\0.3.0",
                Placement::Displaced,
            ),
            (r"C:\u\la\local-codemode\bin\0.3.0\x", Placement::Displaced),
            (r"C:\u\la\local-codemode2\bin\0.3.0", Placement::Outside),
            (r"C:\u\la\bin\0.3.0", Placement::Outside),
            (r"D:\t\bin", Placement::Outside),
        ] {
            assert_eq!(
                placement_of(Path::new(install), Some(la)),
                want,
                "{install}"
            );
        }
        let installed = Path::new(r"C:\u\la\local-codemode\bin\0.3.0");
        assert_eq!(placement_of(installed, None), Placement::Outside);
        assert!(is_inside(Path::new(r"C:\a\b"), Path::new(r"C:\A")));
        assert!(!is_inside(Path::new(r"C:\ab"), Path::new(r"C:\a")));
        assert!(!is_inside(Path::new(r"C:\a"), Path::new(r"C:\a")));
        // The running test image lies outside the real install root, so it holds nothing.
        assert!(matches!(hold_own_version_dir(), Ok(None)));
    }

    /// S4: a held version directory blocks the delete open and every rename; once released, the unit renames.
    #[test]
    fn a_held_directory_blocks_the_unit_rename() {
        let t = root("hold");
        let dir = t.join("0.3.0");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("codemode.exe"), b"x").unwrap();
        let hold = hold_dir(&dir).unwrap();
        let sharing = |e: io::Error| e.raw_os_error() == Some(32);
        assert!(open_for_delete(&dir).err().is_some_and(sharing));
        assert!(std::fs::rename(&dir, t.join("moved")).is_err());
        // A second hold (the relay beside its Gateway) shares the directory.
        let second = hold_dir(&dir).unwrap();
        drop((hold, second));
        let unit = open_for_delete(&dir).unwrap();
        // While the unit is open for delete, a new hold cannot be taken.
        assert!(hold_dir(&dir).err().is_some_and(sharing));
        let to = t.join("sweep-1");
        unit.rename_to(&to).unwrap();
        drop(unit);
        assert!(!dir.exists() && to.join("codemode.exe").is_file());
        // A file is not a plain directory.
        assert!(open_for_delete(&to.join("codemode.exe")).is_err());
        assert!(hold_dir(&to.join("codemode.exe")).is_err());
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn replace_writes_the_new_pointer() {
        let t = root("replace");
        let (tmp, current) = (t.join("current.tmp"), t.join("current"));
        std::fs::write(&current, b"0.2.9").unwrap();
        std::fs::write(&tmp, b"0.3.0").unwrap();
        replace_file(&tmp, &current).unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"0.3.0");
        assert!(!tmp.exists());
        assert!(replace_file(&tmp, &current).is_err());
        std::fs::remove_dir_all(&t).unwrap();
    }
}

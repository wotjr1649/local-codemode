//! The install directory (I1) and the state root (I2), both computed from the canonical path of the running executable.

use std::fs::{self, Metadata};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::start::StartError;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// True for symbolic links, junctions and every other reparse point.
pub fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// The canonical form of an existing path, with the verbatim prefix of a drive path dropped.
fn canonical(path: &Path) -> Option<PathBuf> {
    let canon = fs::canonicalize(path).ok()?;
    // std returns the verbatim form; drop the prefix for a drive path so later joins stay plain.
    Some(match canon.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => canon,
    })
}

/// The canonical parent directory of `exe`, with the verbatim prefix of a drive path dropped. No file is looked for
/// in it or above it.
pub fn install_dir_of(exe: &Path) -> Result<PathBuf, StartError> {
    canonical(exe)
        .ok_or(StartError::InstallDir)?
        .parent()
        .map(Path::to_path_buf)
        .ok_or(StartError::InstallDir)
}

/// The install directory of the running executable (I1).
pub fn install_dir_from_current_exe() -> Result<PathBuf, StartError> {
    install_dir_of(&std::env::current_exe().map_err(|_| StartError::InstallDir)?)
}

/// The two Known Folders the state root rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    LocalAppData,
    Profile,
}

/// The installed case, written once for the state root and the pointer: the `bin` directory (the parent of
/// `install`) when `install` is named as a version `X.Y.Z` directly in `<LocalAppData>\local-codemode\bin`
/// (ASCII case-insensitive), else None. A Known Folder that cannot be read for a version-named directory refuses.
fn installed_bin(
    install: &Path,
    folder: &impl Fn(Folder) -> Option<PathBuf>,
) -> Result<Option<PathBuf>, StartError> {
    if !install
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_version)
    {
        return Ok(None);
    }
    let la = folder(Folder::LocalAppData).ok_or(StartError::InstallDir)?;
    let bin = canonical(&la.join("local-codemode").join("bin"));
    let parent = install.parent();
    Ok(match (bin.as_deref().and_then(Path::to_str), parent) {
        (Some(bin), Some(parent))
            if parent.to_str().is_some_and(|p| bin.eq_ignore_ascii_case(p)) =>
        {
            Some(parent.to_path_buf())
        }
        _ => None,
    })
}

/// The state root (I2). An install directory named as a version `X.Y.Z` directly in
/// `<LocalAppData>\local-codemode\bin` has the state root `<Profile>\.local-codemode`, both Known Folders and never
/// the environment; a Known Folder that cannot be read there refuses. Any other install directory keeps the path rule:
/// its parent when its final name is `bin` (ASCII case-insensitive), else the directory itself.
pub fn state_root(install: &Path) -> Result<PathBuf, StartError> {
    state_root_with(install, known_folder)
}

fn state_root_with(
    install: &Path,
    folder: impl Fn(Folder) -> Option<PathBuf>,
) -> Result<PathBuf, StartError> {
    if installed_bin(install, &folder)?.is_some() {
        let profile = folder(Folder::Profile).ok_or(StartError::InstallDir)?;
        return Ok(profile.join(".local-codemode"));
    }
    let name = install.file_name().and_then(|n| n.to_str());
    let bin = name.is_some_and(|n| n.eq_ignore_ascii_case("bin"));
    Ok(match install.parent() {
        Some(parent) if bin => parent.to_path_buf(),
        _ => install.to_path_buf(),
    })
}

/// The version named by the pointer file `bin\current`, only in the installed case (see [`state_root`]); None when
/// not installed, when a Known Folder cannot be read, or when the file is absent or invalid. Valid is: a regular
/// file that is not a link, at most 16 bytes, exactly a version in ASCII (no line end, no BOM).
pub fn pointer(install: &Path) -> Option<String> {
    pointer_with(install, known_folder)
}

fn pointer_with(install: &Path, folder: impl Fn(Folder) -> Option<PathBuf>) -> Option<String> {
    use std::io::Read;
    let path = installed_bin(install, &folder).ok()??.join("current");
    let meta = fs::symlink_metadata(&path).ok()?;
    if is_link(&meta) || !meta.is_file() {
        return None;
    }
    // One byte over the cap proves oversize without trusting the file length.
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(17)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    (text.len() <= 16 && is_version(&text)).then_some(text)
}

/// A version `X.Y.Z`: three decimal parts, none with a leading zero except `0` itself.
pub fn is_version(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
        })
}

/// A Known Folder path from `SHGetKnownFolderPath` with default flags and no token; None when it cannot be read.
#[allow(unsafe_code)]
fn known_folder(folder: Folder) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };
    let id = match folder {
        Folder::LocalAppData => &FOLDERID_LocalAppData,
        Folder::Profile => &FOLDERID_Profile,
    };
    // SAFETY: on success the returned string is read up to its terminator and then freed once with CoTaskMemFree. A
    // failed call's output is discarded by the wrapper; that path refuses, so it can leak at most one string.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = std::ffi::OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0 as *const _));
        Some(path.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestRoot(PathBuf);
    impl TestRoot {
        fn new(case: &str) -> Self {
            let base =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
            fs::create_dir_all(&base).unwrap();
            let base = PathBuf::from(
                fs::canonicalize(&base)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .trim_start_matches(r"\\?\"),
            );
            let p = base.join(format!("root-{case}"));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TestRoot(p)
        }
    }
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn state_root_rows() {
        let t = Path::new(r"C:\t");
        for (install, root) in [
            (r"C:\t\bin", r"C:\t"),
            (r"C:\t\BIN", r"C:\t"),
            (r"C:\t\Bin", r"C:\t"),
            (r"C:\t\bin\bin", r"C:\t\bin"),
            (r"C:\t\other", r"C:\t\other"),
            (r"C:\t\bin2", r"C:\t\bin2"),
            (r"C:\t\xbin", r"C:\t\xbin"),
        ] {
            assert_eq!(
                state_root(Path::new(install)).unwrap(),
                Path::new(root),
                "{install}"
            );
        }
        assert_eq!(state_root(&t.join("bin")).unwrap(), t);
    }

    #[test]
    fn version_names() {
        for v in ["0.3.0", "1.0.0", "10.20.30", "0.0.0"] {
            assert!(is_version(v), "{v}");
        }
        for v in [
            "0.3", "0.3.0.1", "01.0.0", "0.03.0", "0.3.a", "0..0", ".0.0", "0.3.0 ", "v0.3.0", "",
            "current",
        ] {
            assert!(!is_version(v), "{v}");
        }
    }

    #[test]
    fn installed_version_directory_uses_the_profile_state_root() {
        let t = TestRoot::new("known-folders");
        let la = t.0.join("la");
        let bin = la.join("local-codemode").join("bin");
        let v = bin.join("0.3.0");
        let other = t.0.join("elsewhere").join("0.3.0");
        fs::create_dir_all(&v).unwrap();
        fs::create_dir_all(&other).unwrap();
        let profile = t.0.join("home");
        let both = |f: Folder| {
            Some(if f == Folder::LocalAppData {
                la.clone()
            } else {
                profile.clone()
            })
        };
        let s = profile.join(".local-codemode");
        assert_eq!(state_root_with(&v, both).unwrap(), s);
        // The comparison is ASCII case-insensitive.
        let upper = PathBuf::from(v.to_str().unwrap().to_ascii_uppercase());
        assert_eq!(state_root_with(&upper, both).unwrap(), s);
        // Not a version name, or not directly in the installed bin: the path rule.
        let cur = bin.join("current");
        fs::create_dir_all(&cur).unwrap();
        assert_eq!(state_root_with(&cur, both).unwrap(), cur);
        assert_eq!(
            state_root_with(&bin, both).unwrap(),
            la.join("local-codemode")
        );
        assert_eq!(state_root_with(&other, both).unwrap(), other);
        // A missing installed bin is not the installed case.
        let none = |f: Folder| {
            Some(if f == Folder::LocalAppData {
                t.0.join("no-la")
            } else {
                profile.clone()
            })
        };
        assert_eq!(state_root_with(&v, none).unwrap(), v);
        // A Known Folder that cannot be read refuses for a version directory; no other source is tried.
        assert_eq!(state_root_with(&v, |_| None), Err(StartError::InstallDir));
        let no_profile = |f: Folder| (f == Folder::LocalAppData).then(|| la.clone());
        assert_eq!(state_root_with(&v, no_profile), Err(StartError::InstallDir));
        assert_eq!(state_root_with(&other, no_profile).unwrap(), other);
        // The real lookup reads both folders.
        assert!(known_folder(Folder::LocalAppData).is_some_and(|p| p.is_absolute()));
        assert!(known_folder(Folder::Profile).is_some_and(|p| p.is_absolute()));
    }

    #[test]
    fn pointer_is_read_only_in_the_installed_case() {
        let t = TestRoot::new("pointer");
        let la = t.0.join("la");
        let bin = la.join("local-codemode").join("bin");
        let v = bin.join("0.3.0");
        let other = t.0.join("elsewhere").join("0.3.0");
        let flat = t.0.join("flat").join("bin");
        for dir in [&v, &other, &flat] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.parent().unwrap().join("current"), "9.9.9").unwrap();
        }
        let profile = t.0.join("home");
        let both = |f: Folder| {
            Some(if f == Folder::LocalAppData {
                la.clone()
            } else {
                profile.clone()
            })
        };
        assert_eq!(pointer_with(&v, both).as_deref(), Some("9.9.9"));
        // The comparison is ASCII case-insensitive, as for the state root.
        let upper = PathBuf::from(v.to_str().unwrap().to_ascii_uppercase());
        assert_eq!(pointer_with(&upper, both).as_deref(), Some("9.9.9"));
        // Not installed: no pointer is read, whatever a `current` file beside the directory says.
        assert_eq!(pointer_with(&other, both), None);
        assert_eq!(pointer_with(&flat, both), None);
        assert_eq!(pointer_with(&bin, both), None);
        // A Known Folder that cannot be read gives none, and so does one without an installed bin.
        assert_eq!(pointer_with(&v, |_| None), None);
        assert_eq!(
            pointer_with(&v, |f| (f == Folder::Profile).then(|| profile.clone())),
            None
        );
        let none = |f: Folder| (f == Folder::LocalAppData).then(|| t.0.join("no-la"));
        assert_eq!(pointer_with(&v, none), None);
        // The file: exactly a version, at most 16 bytes, no line end, no BOM, not a link or directory.
        let current = bin.join("current");
        for (bytes, want) in [
            (&b"0.3.0"[..], Some("0.3.0")),
            (b"10.20.30", Some("10.20.30")),
            (b"0.3.0\n", None),
            (b"0.3.0\r\n", None),
            (b"0.3.0 ", None),
            (b"0.3", None),
            (b"0.3.0.1", None),
            (b"01.3.0", None),
            (b"v0.3.0", None),
            (b"\xEF\xBB\xBF0.3.0", None),
            (b"0.3.0\nextra", None),
            (b"", None),
            (b"1234567.1234567.123", None),
            (b"\xFF\xFE", None),
        ] {
            fs::write(&current, bytes).unwrap();
            assert_eq!(pointer_with(&v, both).as_deref(), want, "{bytes:?}");
        }
        fs::remove_file(&current).unwrap();
        assert_eq!(pointer_with(&v, both), None, "absent");
        fs::create_dir(&current).unwrap();
        assert_eq!(pointer_with(&v, both), None, "a directory");
    }

    #[test]
    fn install_dir_is_the_exe_parent() {
        let t = TestRoot::new("install-dir");
        let dir = t.0.join("any name");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("gw.exe");
        fs::write(&exe, "").unwrap();
        assert_eq!(install_dir_of(&exe).unwrap(), dir);
        assert_eq!(
            install_dir_of(&dir.join("missing.exe")),
            Err(StartError::InstallDir)
        );
        let current = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let parent = current.parent().unwrap().to_str().unwrap().to_owned();
        assert_eq!(
            install_dir_from_current_exe().unwrap().to_str().unwrap(),
            parent.trim_start_matches(r"\\?\")
        );
    }

    #[test]
    fn no_marker_is_read() {
        // A directory with neither `Cargo.toml` nor `.local`, whatever its name, is an install directory.
        let t = TestRoot::new("no-marker");
        for name in ["bin", "target", "x86_64-pc-windows-msvc"] {
            let dir = t.0.join(name);
            fs::create_dir_all(&dir).unwrap();
            let exe = dir.join("gw.exe");
            fs::write(&exe, "").unwrap();
            assert_eq!(install_dir_of(&exe).unwrap(), dir);
        }
        assert!(!t.0.join("Cargo.toml").exists() && !t.0.join(".local").exists());
    }
}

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

/// The canonical parent directory of `exe`, with the verbatim prefix of a drive path dropped. No file is looked for
/// in it or above it.
pub fn install_dir_of(exe: &Path) -> Result<PathBuf, StartError> {
    let canon = fs::canonicalize(exe).map_err(|_| StartError::InstallDir)?;
    // std returns the verbatim form; drop the prefix for a drive path so later joins stay plain.
    let plain = match canon.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => canon,
    };
    plain
        .parent()
        .map(Path::to_path_buf)
        .ok_or(StartError::InstallDir)
}

/// The install directory of the running executable (I1).
pub fn install_dir_from_current_exe() -> Result<PathBuf, StartError> {
    install_dir_of(&std::env::current_exe().map_err(|_| StartError::InstallDir)?)
}

/// The state root (I2): the parent of the install directory when its final name is `bin` (ASCII case-insensitive),
/// else the install directory itself. A pure function of the path: no lookup, environment or file access.
pub fn state_root(install: &Path) -> PathBuf {
    let bin = install
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"));
    match install.parent() {
        Some(parent) if bin => parent.to_path_buf(),
        _ => install.to_path_buf(),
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
            assert_eq!(state_root(Path::new(install)), Path::new(root), "{install}");
        }
        assert_eq!(state_root(&t.join("bin")), t);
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

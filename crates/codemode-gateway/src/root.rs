//! R2 root: the repository root, found only from the canonical path of the running executable.

use std::fs::{self, Metadata};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::start::StartError;

const TRIPLE: &str = "x86_64-pc-windows-msvc";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// True for symbolic links, junctions and every other reparse point.
pub fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn name_is(p: Option<&Path>, want: &[&str]) -> bool {
    p.and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .is_some_and(|n| want.iter().any(|w| n.eq_ignore_ascii_case(w)))
}

/// Refuses when the path itself or any named ancestor is a link or reparse point (or cannot be read).
pub fn refuse_links(path: &Path) -> Result<(), StartError> {
    for p in path.ancestors().filter(|p| p.file_name().is_some()) {
        let meta = fs::symlink_metadata(p).map_err(|_| StartError::RootLayout)?;
        if is_link(&meta) {
            return Err(StartError::RootLink);
        }
    }
    Ok(())
}

/// Checks that exe is `<root>\target\gateway\x86_64-pc-windows-msvc\(release|debug)\<exe>` with
/// `Cargo.toml` and `.local` in <root>, and that no part of the path is a link; returns <root>.
pub fn root_from_exe(exe: &Path) -> Result<PathBuf, StartError> {
    let profile = exe.parent();
    let triple = profile.and_then(Path::parent);
    let gateway = triple.and_then(Path::parent);
    let target = gateway.and_then(Path::parent);
    let root = target.and_then(Path::parent);
    let (Some(root), true) = (
        root,
        name_is(profile, &["release", "debug"])
            && name_is(triple, &[TRIPLE])
            && name_is(gateway, &["gateway"])
            && name_is(target, &["target"]),
    ) else {
        return Err(StartError::RootLayout);
    };
    refuse_links(exe)?;
    let marker = |name: &str, dir: bool| -> Result<(), StartError> {
        let meta = fs::symlink_metadata(root.join(name)).map_err(|_| StartError::RootLayout)?;
        if is_link(&meta) {
            return Err(StartError::RootLink);
        }
        if (dir && meta.is_dir()) || (!dir && meta.is_file()) {
            Ok(())
        } else {
            Err(StartError::RootLayout)
        }
    };
    marker("Cargo.toml", false)?;
    marker(".local", true)?;
    Ok(root.to_path_buf())
}

/// The root for the running executable: canonical path, no link on the raw or canonical path.
pub fn root_from_current_exe() -> Result<PathBuf, StartError> {
    let raw = std::env::current_exe().map_err(|_| StartError::RootLayout)?;
    refuse_links(&raw)?;
    let canon = fs::canonicalize(&raw).map_err(|_| StartError::RootLayout)?;
    // std returns the verbatim form; drop the prefix for a drive path so later joins stay plain.
    let plain = match canon.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => canon,
    };
    root_from_exe(&plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct TestRoot(PathBuf);
    impl TestRoot {
        fn new(case: &str) -> Self {
            let base =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
            fs::create_dir_all(&base).unwrap();
            // mklink needs a plain backslash path, so resolve the base and drop the verbatim prefix.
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
        fn exe_dir(&self, profile: &str) -> PathBuf {
            self.0
                .join("target")
                .join("gateway")
                .join(TRIPLE)
                .join(profile)
        }
        /// A complete valid root; returns the exe path.
        fn full(&self, profile: &str) -> PathBuf {
            let d = self.exe_dir(profile);
            fs::create_dir_all(&d).unwrap();
            fs::write(self.0.join("Cargo.toml"), "").unwrap();
            fs::create_dir_all(self.0.join(".local")).unwrap();
            let exe = d.join("gw.exe");
            fs::write(&exe, "").unwrap();
            exe
        }
    }
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn junction(link: &Path, target: &Path) {
        let out = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "junction creation failed");
    }

    #[test]
    fn accepts_release_and_debug() {
        for p in ["release", "debug"] {
            let t = TestRoot::new(&format!("ok-{p}"));
            let exe = t.full(p);
            assert_eq!(root_from_exe(&exe).unwrap(), t.0);
        }
    }

    #[test]
    fn refuses_wrong_layout() {
        let t = TestRoot::new("layout");
        for (profile, ok) in [("profile", false), ("Release", true)] {
            let exe = t.full(profile);
            assert_eq!(root_from_exe(&exe).is_ok(), ok, "{profile}");
        }
        // Wrong triple, wrong "gateway" and "target" names, and a path with no root above it.
        let t2 = TestRoot::new("layout2");
        t2.full("debug");
        let base = &t2.0;
        for bad in [
            base.join("target/gateway/other/debug/gw.exe"),
            base.join("target/gw/x86_64-pc-windows-msvc/debug/gw.exe"),
            base.join("tgt/gateway/x86_64-pc-windows-msvc/debug/gw.exe"),
            base.join("gw.exe"),
            PathBuf::from("gw.exe"),
        ] {
            assert_eq!(root_from_exe(&bad), Err(StartError::RootLayout), "{bad:?}");
        }
    }

    #[test]
    fn refuses_missing_markers_and_exe() {
        let t = TestRoot::new("markers");
        let exe = t.full("debug");
        fs::remove_file(t.0.join("Cargo.toml")).unwrap();
        assert_eq!(root_from_exe(&exe), Err(StartError::RootLayout));
        fs::write(t.0.join("Cargo.toml"), "").unwrap();
        fs::remove_dir(t.0.join(".local")).unwrap();
        assert_eq!(root_from_exe(&exe), Err(StartError::RootLayout));
        fs::write(t.0.join(".local"), "").unwrap(); // a file is not the directory
        assert_eq!(root_from_exe(&exe), Err(StartError::RootLayout));
        fs::remove_file(t.0.join(".local")).unwrap();
        fs::create_dir(t.0.join(".local")).unwrap();
        fs::remove_file(&exe).unwrap();
        assert_eq!(root_from_exe(&exe), Err(StartError::RootLayout));
    }

    #[test]
    fn refuses_junction_on_the_path() {
        let t = TestRoot::new("junction");
        let exe = t.full("debug");
        // The exe directory is replaced by a junction to a real copy elsewhere.
        let real = t.0.join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("gw.exe"), "").unwrap();
        let dir = exe.parent().unwrap().to_path_buf();
        fs::remove_dir_all(&dir).unwrap();
        junction(&dir, &real);
        assert_eq!(root_from_exe(&exe), Err(StartError::RootLink));
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn refuses_junction_marker() {
        let t = TestRoot::new("junction-marker");
        let exe = t.full("debug");
        let real = t.0.join("real-local");
        fs::create_dir_all(&real).unwrap();
        fs::remove_dir(t.0.join(".local")).unwrap();
        junction(&t.0.join(".local"), &real);
        assert_eq!(root_from_exe(&exe), Err(StartError::RootLink));
        fs::remove_dir(t.0.join(".local")).unwrap();
    }

    #[test]
    fn current_exe_of_the_test_binary_is_not_a_root() {
        // Test binaries live under target/gateway/.../deps, so the layout rule refuses them.
        assert_eq!(root_from_current_exe(), Err(StartError::RootLayout));
    }
}

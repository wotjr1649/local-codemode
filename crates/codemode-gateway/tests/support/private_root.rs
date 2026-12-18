//! A short-lived private directory for settings and child fixtures only.
use super::HoldDirectory;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Keep the parent pinned through cleanup, including on early return and unwind.
pub struct PrivateRoot {
    /// Actors (a child, a reader thread) whose exit or completion is not positively observed. While it is nonzero the
    /// root is never removed, on a regular or an unwinding exit: the default for every caller that never raises it is
    /// the old behavior.
    pub uncertain: Arc<AtomicUsize>,
    path: PathBuf,
    hold: Option<HoldDirectory>,
    _parent: HoldDirectory,
}

impl PrivateRoot {
    pub fn new(name: &str) -> Self {
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let base =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("private local directory"));
        let parent = HoldDirectory::open(&base).expect("private fixture parent");
        let path = base.join(format!("codemode-fixture-{}-{name}", std::process::id()));
        fs::create_dir(&path).expect("new fixture directory");
        let mut root = Self {
            uncertain: Arc::default(),
            path,
            hold: None,
            _parent: parent,
        };
        root.hold = Some(HoldDirectory::open(&root.path).expect("private fixture root"));
        root
    }
}

impl std::ops::Deref for PrivateRoot {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for PrivateRoot {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateRoot {
    fn drop(&mut self) {
        if self.uncertain.load(Ordering::SeqCst) != 0 {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"fixture root preserved: an actor was not observed to finish\n",
            );
            return;
        }
        let verified = self.hold.take().is_some();
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let result = if verified {
                fs::remove_dir_all(&self.path)
            } else {
                fs::remove_dir(&self.path)
            };
            match result {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                Err(_) if std::thread::panicking() => {
                    let _ = std::io::Write::write_all(
                        &mut std::io::stderr(),
                        b"fixture cleanup incomplete\n",
                    );
                    return;
                }
                Err(_) => panic!("private fixture cleanup failed"),
            }
        }
    }
}

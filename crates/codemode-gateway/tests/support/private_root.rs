//! A short-lived private directory for settings and child fixtures only.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A unique directory under the local application data directory, removed on drop (early return and unwind included).
pub struct PrivateRoot {
    /// Actors (a child, a reader thread) whose exit or completion is not positively observed. While it is nonzero the
    /// root is never removed, on a regular or an unwinding exit: the default for every caller that never raises it is
    /// the old behavior.
    pub uncertain: Arc<AtomicUsize>,
    path: PathBuf,
}

impl PrivateRoot {
    pub fn new(name: &str) -> Self {
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let base =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("private local directory"));
        let path = base.join(format!("codemode-fixture-{}-{name}", std::process::id()));
        fs::create_dir(&path).expect("new fixture directory");
        Self {
            uncertain: Arc::default(),
            path,
        }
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

impl PrivateRoot {
    /// Whether `<root>\runs` holds a `cleanup-uncertain*` name or any entry that is not a plain file (a run
    /// directory, a link). A lock the product left is never deleted by a test; an unreadable `runs` counts as holding.
    pub fn holds_product_state(&self) -> bool {
        let mut entries = match fs::read_dir(self.path.join("runs")) {
            Ok(entries) => entries,
            Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
        };
        entries.any(|entry| match entry {
            Err(_) => true,
            Ok(e) => {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                name.starts_with("cleanup-uncertain")
                    || !e.file_type().is_ok_and(|kind| kind.is_file())
            }
        })
    }
}

impl Drop for PrivateRoot {
    fn drop(&mut self) {
        if self.holds_product_state() {
            let _ = writeln!(
                std::io::stderr(),
                "fixture root preserved: a lock or run directory remains: {}",
                self.path.display()
            );
            return;
        }
        if self.uncertain.load(Ordering::SeqCst) != 0 {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"fixture root preserved: an actor was not observed to finish\n",
            );
            return;
        }
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match fs::remove_dir_all(&self.path) {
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

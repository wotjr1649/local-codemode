//! The copy of the built synth under target/gateway/test-roots/ that in-process Gateway tests launch and remove.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codemode_gateway::downstream::{Launch, SYNTH_EXE};
use tokio::process::Child;
use tokio::time::{sleep, timeout};

/// A copy of the built synth under target/gateway/test-roots/<case>-<pid>/, laid out as AC-10.
pub struct Synth {
    pub dir: PathBuf,
    pub children: Arc<Mutex<Vec<Child>>>,
}

impl Synth {
    pub fn new(case: &str) -> Self {
        let gateway = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway");
        let built = gateway.join("x86_64-pc-windows-msvc/debug").join(SYNTH_EXE);
        assert!(
            built.is_file(),
            "build the workspace first: {built:?} is missing"
        );
        let roots = std::fs::canonicalize(&gateway).unwrap().join("test-roots");
        // A leaf of this process alone, created exclusively: an existing directory is never deleted or reused.
        let root = roots.join(format!("{case}-{}", std::process::id()));
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        std::fs::create_dir_all(root.parent().unwrap()).unwrap();
        std::fs::create_dir(&root).expect("a new test root");
        let dir = root.join("target/gateway/x86_64-pc-windows-msvc/debug");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join(".local/config")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        std::fs::copy(&built, dir.join(SYNTH_EXE)).unwrap();
        Self {
            dir,
            children: Arc::default(),
        }
    }

    /// synth started by the Gateway as in serve.
    pub fn launch(&self) -> Launch {
        Launch::Exe(self.dir.clone())
    }

    /// Ends every synth child this test launched itself and counts those whose exit was not observed. The normal
    /// child the Gateway starts is not among them (`Downstream::exit_settled`).
    pub async fn end_children(&self) -> usize {
        let children: Vec<Child> = self.children.lock().unwrap().drain(..).collect();
        let mut unobserved = 0;
        for mut c in children {
            let _ = c.start_kill();
            if !matches!(timeout(Duration::from_secs(2), c.wait()).await, Ok(Ok(_))) {
                unobserved += 1;
            }
        }
        unobserved
    }

    /// Ends any synth this test started and removes the test root, for a caller that already established the normal
    /// child's exit. A child whose exit is not observed keeps the root and fails the test, as does a root that cannot
    /// be removed.
    pub async fn remove(self) {
        let unobserved = self.end_children().await;
        assert_eq!(
            unobserved, 0,
            "a synth child exit was not observed; the test root is kept"
        );
        let root = self.dir.ancestors().nth(4).unwrap().to_path_buf();
        for _ in 0..40 {
            if std::fs::remove_dir_all(&root).is_ok() || matches!(root.try_exists(), Ok(false)) {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
        panic!("test root cleanup incomplete");
    }
}

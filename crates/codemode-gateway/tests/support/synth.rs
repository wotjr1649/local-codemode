//! The copy of the built synth under target/gateway/test-roots/ that in-process Gateway tests register by its absolute
//! path, launch and remove (p4-server-registry S13).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codemode_gateway::broker::Registration;
use codemode_gateway::downstream::{Environment, Launch, SYNTH_EXE};
use codemode_gateway::settings::Configuration;
use serde_json::json;
use tokio::process::Child;
use tokio::time::{sleep, timeout};

/// A copy of the built synth in a plain directory, target/gateway/test-roots/<case>-<pid>/.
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
        std::fs::copy(&built, root.join(SYNTH_EXE)).unwrap();
        Self {
            dir: root,
            children: Arc::default(),
        }
    }

    /// The absolute path of this copy, as a registered `command`.
    pub fn command(&self) -> String {
        self.dir.join(SYNTH_EXE).to_str().unwrap().to_owned()
    }

    /// `synth` registered by the absolute path of this copy with the explicit `allow`: a version 3 file in this test
    /// root, read by the real loader.
    pub fn registration(&self, allow: &[&str]) -> Registration {
        let file = json!({"version": 3, "servers": {"synth": {
            "transport": "stdio", "command": self.command(), "allow": allow}}});
        std::fs::write(self.dir.join("settings.json"), file.to_string()).unwrap();
        let config =
            Configuration::select(&self.dir, None, None).unwrap_or_else(|r| panic!("{}", r.line()));
        Registration::from(config.registry(|_| None))
    }

    /// Every registered server started from its entry by the Gateway, as in serve.
    pub fn launch(&self) -> Launch {
        Launch::Registry(Environment::read(None))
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
        let root = self.dir.clone();
        for _ in 0..40 {
            if std::fs::remove_dir_all(&root).is_ok() || matches!(root.try_exists(), Ok(false)) {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
        panic!("test root cleanup incomplete");
    }
}

//! An installed layout for the tests that start the built Gateway: a private root that is the state root and holds `bin\`
//! with copies of the built Gateway and synth. The Gateway computes its state root from its own executable path, so
//! no environment variable or build-kind check is needed, and no test reads or writes the real install or state. A
//! settings file registers the synth copy by its absolute path (p4-server-registry S13).
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::PrivateRoot;

pub const GATEWAY_EXE: &str = "codemode-gateway.exe";
pub const SYNTH_EXE: &str = "codemode-synth-server.exe";

pub struct Install {
    /// The state root: `settings.json` and `records\` live here.
    pub root: PrivateRoot,
    /// The install directory, `<root>\bin`.
    pub bin: PathBuf,
}

impl Install {
    pub fn new(case: &str) -> Self {
        let built = Path::new(env!("CARGO_BIN_EXE_codemode-gateway"));
        let synth = built.parent().unwrap().join(SYNTH_EXE);
        assert!(synth.is_file(), "build the locked Gateway workspace first");
        let root = PrivateRoot::new(case);
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        fs::copy(built, bin.join(GATEWAY_EXE)).unwrap();
        fs::copy(synth, bin.join(SYNTH_EXE)).unwrap();
        Self { root, bin }
    }

    pub fn settings_path(&self) -> PathBuf {
        self.root.join("settings.json")
    }

    pub fn write_settings(&self, bytes: impl AsRef<[u8]>) {
        fs::write(self.settings_path(), bytes).unwrap();
    }

    pub fn gateway(&self) -> PathBuf {
        self.bin.join(GATEWAY_EXE)
    }

    /// The root as the Gateway reports it: canonical, without the verbatim prefix.
    pub fn canonical_root(&self) -> PathBuf {
        let canon = fs::canonicalize(&*self.root).unwrap();
        PathBuf::from(canon.to_str().unwrap().trim_start_matches(r"\\?\"))
    }

    /// The absolute path of the synth copy in `bin`, as a registered `command`.
    pub fn synth(&self) -> String {
        self.canonical_root()
            .join("bin")
            .join(SYNTH_EXE)
            .to_str()
            .unwrap()
            .to_owned()
    }

    /// The scripted stand-in for the core (S9): the synth copy as `codemode.exe` answering `doctor --json` as `script`
    /// says (`print\n<reply>`, `hang` or `flood`), and a placeholder worker image. Neither is the real core or worker.
    pub fn stand_in_core(&self, script: &str) {
        fs::copy(self.bin.join(SYNTH_EXE), self.bin.join("codemode.exe")).unwrap();
        fs::write(self.bin.join("codemode-worker.exe"), b"placeholder").unwrap();
        fs::write(self.bin.join("stand-in-core.txt"), script).unwrap();
    }

    /// The Gateway copy with these arguments and a null stdin; the caller sets the other streams. The repository-key
    /// variable of a `--host claude-code` start is absent unless the caller sets it.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.gateway());
        command
            .args(args)
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::null());
        command
    }
}

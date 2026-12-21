//! The two seams of a run. [`Release`] is the network, provenance and child-process edge the next part fills in;
//! [`Machine`] is every other OS edge of this part (own image, clock, console). Tests replace both.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{ERROR, REFUSED, Stop, Target};

/// What a finished child left: its exit code and its capped output.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Child {
    pub exit: i32,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

/// Downloads, provenance and the child processes (S3 Network, Provenance, Children). An implementation keeps the
/// guard, Job and reap rules of S3 for every child and returns a [`Stop`] for any refusal; the caller checks every
/// hash, reads the staged doctor's reply and the setup exit code, and owns every file step.
pub trait Release {
    /// The version (the latest release when None) and its `SHA256SUMS` bytes.
    fn sums(&mut self, version: Option<&str>) -> Result<(String, Vec<u8>), Stop>;
    /// Writes the three executables of `target` into `dir` (`LA\staging\<V>\bin`), nothing else.
    fn fetch(&mut self, target: &Target, dir: &Path) -> Result<(), Stop>;
    /// Verifies the provenance of the staged files; without a verifier it says so on stdout and succeeds.
    fn provenance(&mut self, files: &[PathBuf]) -> Result<(), Stop>;
    /// Runs the staged `codemode.exe doctor --json`.
    fn staged_doctor(&mut self, core: &Path) -> Result<Child, Stop>;
    /// Runs `codemode-gateway.exe setup` of the placed version.
    fn setup(&mut self, gateway: &Path) -> Result<Child, Stop>;
}

/// The release edge of this build: none of it exists yet, so every step that needs it stops with exit 1.
pub struct Unavailable;

fn unavailable() -> Stop {
    Stop::new(
        ERROR,
        "not_available",
        "downloads and installer child processes are not part of this build",
    )
}

impl Release for Unavailable {
    fn sums(&mut self, _: Option<&str>) -> Result<(String, Vec<u8>), Stop> {
        Err(unavailable())
    }
    fn fetch(&mut self, _: &Target, _: &Path) -> Result<(), Stop> {
        Err(unavailable())
    }
    fn provenance(&mut self, _: &[PathBuf]) -> Result<(), Stop> {
        Err(unavailable())
    }
    fn staged_doctor(&mut self, _: &Path) -> Result<Child, Stop> {
        Err(unavailable())
    }
    fn setup(&mut self, _: &Path) -> Result<Child, Stop> {
        Err(unavailable())
    }
}

/// The OS edges of this part.
pub trait Machine {
    /// The canonical image of this process; None when it cannot be read.
    fn own_image(&self) -> Option<PathBuf>;
    fn now(&self) -> SystemTime;
    /// The in-process OS precheck (Windows 11 24H2 or later on x64); the probe is the staged doctor's.
    fn precheck(&mut self) -> Result<(), Stop>;
    /// Asks on the console; true only for `yes` or `y`.
    fn confirm(&mut self, prompt: &str) -> bool;
    /// One stdout line.
    fn say(&mut self, line: &str);
    /// One stderr line.
    fn warn(&mut self, line: &str);
}

/// The real machine.
pub struct Host;

impl Machine for Host {
    fn own_image(&self) -> Option<PathBuf> {
        super::files::canonical(&std::env::current_exe().ok()?)
    }

    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn precheck(&mut self) -> Result<(), Stop> {
        let refused = codemode_sandbox::windows::host_facts()
            .info
            .precheck()
            .err();
        match refused {
            None => Ok(()),
            Some(reason) => {
                self.warn("codemode: Windows 11 24H2 or later on x64 is required");
                Err(Stop::new(REFUSED, "os_refused", reason.name()))
            }
        }
    }

    fn confirm(&mut self, prompt: &str) -> bool {
        println!("{prompt}");
        let mut answer = String::new();
        let read = std::io::stdin().lock().read_line(&mut answer).is_ok();
        let answer = answer.trim();
        read && (answer.eq_ignore_ascii_case("yes") || answer.eq_ignore_ascii_case("y"))
    }

    fn say(&mut self, line: &str) {
        println!("{line}");
    }

    fn warn(&mut self, line: &str) {
        eprintln!("{line}");
    }
}

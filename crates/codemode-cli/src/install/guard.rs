//! The in-flight guard `LA\child-not-reaped` of every installer child (S3 Children). It is created (create-new,
//! flushed, holding this run's owner token) before a child starts and removed by its owner only after the child's tree
//! and pipes are confirmed finished. A guard that stays blocks every later run until the user deletes it.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{REFUSED, Stop};

pub const NAME: &str = "child-not-reaped";
const MARKER: &str = "local-codemode: a child process could not be confirmed stopped; close Host sessions or restart Windows, then delete this file.";
const NOT_REAPED: &str = "a child process could not be confirmed stopped; every file was left as it is; close Host sessions or restart Windows, then delete the file child-not-reaped in the install folder and run again";
const FAILED: &str = "the guard file child-not-reaped in the install folder could not be created or removed; every file was left as it is; delete that file if it exists, then run again";

pub fn not_reaped() -> Stop {
    Stop::new(REFUSED, "child_not_reaped", NOT_REAPED)
}

fn failed() -> Stop {
    Stop::new(REFUSED, "child_guard_failed", FAILED)
}

/// The stops after which no rollback runs: a child may still use what it was given.
pub fn keeps_files(stop: &Stop) -> bool {
    matches!(stop.id, "child_not_reaped" | "child_guard_failed")
}

/// Stops while an entry of any kind has the guard's name (an unreadable one counts as present).
pub fn refuse(la: &Path) -> Result<(), Stop> {
    match fs::symlink_metadata(la.join(NAME)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(not_reaped()),
    }
}

/// A guard this run created. Dropping it leaves the file; only [`Guard::remove`] deletes it.
#[must_use]
pub struct Guard {
    path: PathBuf,
    text: String,
}

impl Guard {
    /// Creates the guard; an existing entry is never opened or overwritten.
    pub fn create(la: &Path, owner: &str) -> Result<Self, Stop> {
        let path = la.join(NAME);
        let text = format!("{MARKER}\nowner {owner}\n");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)
            .map_err(|_| failed())?;
        if file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .is_err()
        {
            drop(file);
            // Only the file this call just created goes; one that stays only blocks the next run.
            let _ = fs::remove_file(&path);
            return Err(failed());
        }
        Ok(Self { path, text })
    }

    /// Deletes the guard while it is still this run's file; otherwise it stays and the run stops.
    pub fn remove(self) -> Result<(), Stop> {
        let ours = fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_file())
            && fs::read(&self.path).is_ok_and(|bytes| bytes == self.text.as_bytes());
        if ours && fs::remove_file(&self.path).is_ok() {
            Ok(())
        } else {
            Err(failed())
        }
    }
}

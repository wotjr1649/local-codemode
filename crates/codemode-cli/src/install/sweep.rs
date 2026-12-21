//! S4: after a successful install or update and at the start of an uninstall, remove what no process uses any more:
//! version directories other than the current one, `LA\staging\*` older than one hour and old uninstaller copies.
//! Failures are reported on stdout and never change the exit code.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use codemode_sandbox::windows::{DeleteHandle, is_version, open_for_delete};

use super::Machine;
use super::files::{
    entry, free_name, is_link, millis, names, only_executables, read_pointer, relative, remove_tree,
};

const STAGING_AGE: Duration = Duration::from_secs(3600);

/// Runs the sweep and returns its report lines.
pub fn run(la: &Path, m: &mut impl Machine) -> Vec<String> {
    let mut lines = Vec::new();
    versions(la, m, &mut lines);
    staging(la, m.now(), &mut lines);
    uninstallers(la, &mut lines);
    lines
}

/// The version-named entries of `LA\bin` other than the one the pointer names (all of them when it names none).
fn old_versions(bin: &Path) -> std::io::Result<Vec<String>> {
    let current = read_pointer(bin);
    Ok(names(bin)?
        .into_iter()
        .filter(|n| is_version(n) && current.as_deref() != Some(n.as_str()))
        .collect())
}

fn versions(la: &Path, m: &mut impl Machine, lines: &mut Vec<String>) {
    let bin = la.join("bin");
    if read_pointer(&bin).is_none() {
        // Without a valid pointer no version is known to be unused by new starts.
        return;
    }
    let Ok(old) = old_versions(&bin) else {
        lines.push(r"sweep: could not read bin".to_owned());
        return;
    };
    if old.is_empty() {
        return;
    }
    for name in old {
        let report = format!(r"bin\{name}");
        match remove_unit(la, &bin.join(&name), m.now()) {
            Ok(kept) if kept.is_empty() => lines.push(format!("sweep: removed {report}")),
            Ok(kept) => lines.extend(kept.iter().map(|k| format!("sweep: could not remove {k}"))),
            Err(reason) => lines.push(format!("sweep: kept {report} ({reason})")),
        }
    }
}

/// The reasons a version directory is kept by rule rather than because it is in use.
pub const LINK: &str = "a link or not a directory";
pub const UNEXPECTED: &str = "unexpected content";

/// One version directory as a unit (S4): kept when it is a link, holds anything but the three executables, or when its
/// open with delete access or the rename through that handle fails (a serving process holds it without delete
/// sharing; that is the only in-use test). Otherwise it is deleted in `LA\staging\sweep-<ms>`; the leftovers of
/// that deletion come back.
pub fn remove_unit(la: &Path, dir: &Path, now: SystemTime) -> Result<Vec<String>, &'static str> {
    let unit = open_unit(dir)?;
    move_out(la, unit, now)
}

/// The rule checks of a unit, then its open with delete access.
pub fn open_unit(dir: &Path) -> Result<DeleteHandle, &'static str> {
    let meta = entry(dir).ok().flatten().ok_or("unreadable")?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(LINK);
    }
    if !only_executables(dir).map_err(|_| "unreadable")? {
        return Err(UNEXPECTED);
    }
    open_for_delete(dir).map_err(|_| "in use")
}

/// Renames an opened unit through its handle to `LA\staging\sweep-<ms>`, then deletes it there.
pub fn move_out(
    la: &Path,
    unit: DeleteHandle,
    now: SystemTime,
) -> Result<Vec<String>, &'static str> {
    let staging = la.join("staging");
    fs::create_dir_all(&staging).map_err(|_| "staging unavailable")?;
    let to = free_name(&staging, "sweep-", millis(now), "");
    unit.rename_to(&to).map_err(|_| "in use")?;
    drop(unit);
    let mut kept = Vec::new();
    remove_tree(&to, la, &mut kept);
    Ok(kept)
}

fn staging(la: &Path, now: SystemTime, lines: &mut Vec<String>) {
    let staging = la.join("staging");
    let Ok(found) = names(&staging) else {
        lines.push(r"sweep: could not read staging".to_owned());
        return;
    };
    for name in found {
        let path = staging.join(&name);
        let Ok(Some(meta)) = entry(&path) else {
            continue;
        };
        let born = meta.created().or_else(|_| meta.modified()).unwrap_or(now);
        if now.duration_since(born).unwrap_or_default() < STAGING_AGE {
            continue;
        }
        let mut kept = Vec::new();
        if remove_tree(&path, la, &mut kept) {
            lines.push(format!("sweep: removed {}", relative(&path, la)));
        }
        lines.extend(kept.iter().map(|k| format!("sweep: could not remove {k}")));
    }
}

/// `codemode-uninstall-<digits>.exe`, ASCII case-insensitive.
pub fn is_uninstaller(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower
        .strip_prefix("codemode-uninstall-")
        .and_then(|rest| rest.strip_suffix(".exe"))
        .is_some_and(|ms| !ms.is_empty() && ms.bytes().all(|b| b.is_ascii_digit()))
}

/// An uninstaller copy: the name of [`is_uninstaller`] on a regular file that is not a link. Anything else with that
/// name cannot be a renamed image, so it is kept and never removed as a tree.
pub fn is_uninstaller_copy(la: &Path, name: &str) -> bool {
    is_uninstaller(name)
        && matches!(entry(&la.join(name)), Ok(Some(meta)) if !is_link(&meta) && meta.is_file())
}

fn uninstallers(la: &Path, lines: &mut Vec<String>) {
    for name in names(la).unwrap_or_default() {
        if !is_uninstaller(&name) {
            continue;
        }
        if !is_uninstaller_copy(la, &name) {
            lines.push(format!("sweep: kept {name} (not a regular file)"));
            continue;
        }
        let mut kept = Vec::new();
        if remove_tree(&la.join(&name), la, &mut kept) {
            lines.push(format!("sweep: removed {name}"));
        }
        lines.extend(kept.iter().map(|k| format!("sweep: could not remove {k}")));
    }
}

/// For `codemode doctor --json`: (kept versions, leftovers). Kept versions are the version directories other than the
/// current one; leftovers are the entries of `LA\staging` and the uninstaller copies. None when `LA` cannot be read;
/// deletes nothing.
pub fn counts(la: &Path) -> Option<(u64, u64)> {
    let versions = old_versions(&la.join("bin")).ok()?.len() as u64;
    let staging = names(&la.join("staging")).ok()?.len() as u64;
    let copies = names(la)
        .ok()?
        .iter()
        .filter(|n| is_uninstaller_copy(la, n))
        .count() as u64;
    Some((versions, staging + copies))
}

//! `codemode uninstall [--purge] [--yes]` (S3): under the lock, sweep, open every version directory with delete access
//! (refused while any is held by a serving process), then remove the pointer and every version directory. `--purge` also removes `S` and the other members of `LA` this
//! installer creates. Unknown members and links are kept and reported; nothing follows a link.

use std::fs;
use std::path::{Path, PathBuf};

use codemode_sandbox::windows::{DeleteHandle, is_inside, is_version, redact_io};

use super::files::{
    self, canonical, entry, free_name, is_link, millis, names, relative, remove_tree,
};
use super::sweep::{self, is_uninstaller_copy};
use super::{BUSY, ERROR, Machine, Roots, Stop, guard};

/// What stayed: rule-kept items (unknown members, links) do not fail the run; removal failures do.
#[derive(Default)]
struct Left {
    unknown: Vec<String>,
    failed: Vec<String>,
}

pub fn run(purge: bool, yes: bool, roots: &Roots, m: &mut impl Machine) -> Result<(), Stop> {
    let la = &roots.la;
    if !files::check_root(la)? {
        return absent(purge, yes, roots, m);
    }
    let lock = files::lock(la)?;
    files::refuse_links(la)?;
    guard::refuse(la)?;
    for line in sweep::run(la, m) {
        m.say(&line);
    }
    if purge && !confirmed(roots, yes, m) {
        return Err(Stop::new(ERROR, "purge_cancelled", "nothing was deleted"));
    }
    let mut left = Left::default();
    let units = open_versions(la, &mut left)?;
    let remaining = rename_self(la, m)?;
    remove_bin(la, units, m, &mut left);
    if purge {
        remove_state(&roots.state, &mut left);
        remove_members(la, remaining.as_deref(), &mut left);
        drop(lock);
        if fs::remove_file(la.join("install.lock")).is_err() {
            left.failed.push("install.lock".to_owned());
        }
        // Only an empty root goes; the remaining uninstaller copy keeps it.
        let _ = fs::remove_dir(la);
    }
    report(purge, roots, remaining.as_deref(), &left, m)
}

/// No `LA`: nothing to uninstall; `--purge` still removes `S`.
fn absent(purge: bool, yes: bool, roots: &Roots, m: &mut impl Machine) -> Result<(), Stop> {
    if !purge {
        m.say("local-codemode is not installed; nothing to do");
        return Ok(());
    }
    if !confirmed(roots, yes, m) {
        return Err(Stop::new(ERROR, "purge_cancelled", "nothing was deleted"));
    }
    let mut left = Left::default();
    remove_state(&roots.state, &mut left);
    report(true, roots, None, &left, m)
}

const BUSY_LINE: &str = "a version directory in bin is in use; close Host sessions, then run again; nothing was deleted";

/// Opens every version directory of `LA\bin` with delete access before anything is deleted. One that a serving process
/// holds fails to open: then every handle is closed and the run stops with exit 4. Links and directories with other
/// content are kept by rule and reported. This process does not hold its own directory, so it opens too.
fn open_versions(la: &Path, left: &mut Left) -> Result<Vec<(String, DeleteHandle)>, Stop> {
    let bin = la.join("bin");
    let found = names(&bin).map_err(|e| Stop::new(ERROR, "bin_unreadable", redact_io(&e)))?;
    let mut units = Vec::new();
    for name in found.into_iter().filter(|n| is_version(n)) {
        let report = relative(&bin.join(&name), la);
        match sweep::open_unit(&bin.join(&name)) {
            Ok(unit) => units.push((report, unit)),
            Err(reason @ (sweep::LINK | sweep::UNEXPECTED)) => {
                left.unknown.push(format!("{report} ({reason})"));
            }
            // Dropping the handles opened so far closes them; nothing was changed.
            Err(_) => return Err(Stop::new(BUSY, "busy", BUSY_LINE)),
        }
    }
    Ok(units)
}

fn confirmed(roots: &Roots, yes: bool, m: &mut impl Machine) -> bool {
    m.say("--purge permanently deletes these folders and everything in them, including settings and records:");
    m.say(&format!("  {}", roots.la.display()));
    m.say(&format!("  {}", roots.state.display()));
    yes || m.confirm("Type yes to delete them")
}

/// An image under `bin` renames itself out (renaming a running image is allowed, deleting it is not); the new path.
fn rename_self(la: &Path, m: &mut impl Machine) -> Result<Option<PathBuf>, Stop> {
    let (Some(own), Some(bin)) = (m.own_image(), canonical(&la.join("bin"))) else {
        return Ok(None);
    };
    if !is_inside(&own, &bin) {
        return Ok(None);
    }
    let to = free_name(la, "codemode-uninstall-", millis(m.now()), ".exe");
    fs::rename(&own, &to).map_err(|e| Stop::new(ERROR, "self_rename_failed", redact_io(&e)))?;
    Ok(Some(to))
}

/// The pointer, then every opened version directory; other entries of `bin` are kept and reported.
fn remove_bin(
    la: &Path,
    units: Vec<(String, DeleteHandle)>,
    m: &mut impl Machine,
    left: &mut Left,
) {
    let bin = la.join("bin");
    for name in names(&bin).unwrap_or_default() {
        let path = bin.join(&name);
        let report = relative(&path, la);
        if name == "current" || name == "current.tmp" {
            match entry(&path) {
                Ok(Some(meta)) if is_link(&meta) || !meta.is_file() => left.unknown.push(report),
                _ if fs::remove_file(&path).is_ok() => {}
                _ => left.failed.push(report),
            }
        } else if !is_version(&name) {
            left.unknown.push(report);
        }
    }
    for (report, unit) in units {
        match sweep::move_out(la, unit, m.now()) {
            Ok(kept) => left.failed.extend(kept),
            Err(reason) => left.failed.push(format!("{report} ({reason})")),
        }
    }
    let _ = fs::remove_dir(&bin);
}

fn remove_state(state: &Path, left: &mut Left) {
    let base = state.parent().unwrap_or(state);
    let mut kept = Vec::new();
    if remove_tree(state, base, &mut kept) {
        return;
    }
    // A link stays by rule; anything else that stayed is a failed removal.
    for item in kept {
        match entry(&base.join(&item)) {
            Ok(Some(meta)) if is_link(&meta) => left.unknown.push(item),
            _ => left.failed.push(item),
        }
    }
}

/// `--purge`: `staging` and older uninstaller copies go; the lock is the caller's; anything else is kept.
fn remove_members(la: &Path, remaining: Option<&Path>, left: &mut Left) {
    let own = remaining
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned());
    for name in names(la).unwrap_or_default() {
        let path = la.join(&name);
        if name.eq_ignore_ascii_case("install.lock") || own.as_deref() == Some(name.as_str()) {
            continue;
        }
        if name == "staging" || is_uninstaller_copy(la, &name) {
            let mut kept = Vec::new();
            remove_tree(&path, la, &mut kept);
            left.failed.extend(kept);
        } else if name != "bin" {
            left.unknown.push(name);
        }
    }
}

fn report(
    purge: bool,
    roots: &Roots,
    remaining: Option<&Path>,
    left: &Left,
    m: &mut impl Machine,
) -> Result<(), Stop> {
    for item in &left.unknown {
        m.say(&format!(
            "kept {item} (not created by the installer, or a link)"
        ));
    }
    for item in &left.failed {
        m.say(&format!("could not remove {item}"));
    }
    if let Some(file) = remaining {
        m.say(&format!(
            "one file remains: {}; delete it after this process exits (the next install also removes it)",
            file.display()
        ));
    }
    if !left.failed.is_empty() {
        return Err(Stop::new(
            ERROR,
            if purge {
                "purge_incomplete"
            } else {
                "uninstall_incomplete"
            },
            "",
        ));
    }
    let done = match (purge, remaining.is_some() || !left.unknown.is_empty()) {
        (false, _) => format!(
            "local-codemode uninstalled; settings, records and run directories in {} were kept (use --purge to remove them)",
            roots.state.display()
        ),
        (true, false) => "local-codemode purged".to_owned(),
        (true, true) => "local-codemode purged except the items listed above".to_owned(),
    };
    m.say(&done);
    Ok(())
}

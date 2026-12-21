//! `codemode install` and `update` (S3), all under `LA\install.lock`: the v0.2.0 check, the OS precheck, the target,
//! then either the pointer step alone (the version directory already holds the target) or staging, hash check,
//! provenance, staged doctor, placement, setup and the pointer step; then the S4 sweep. A failure before the pointer
//! step removes what this run staged or placed and leaves the previous pointer.

use std::fs;
use std::path::{Path, PathBuf};

use codemode_protocol::Json;
use codemode_sandbox::windows::{is_version, redact_io};

use super::args::Request;
use super::files::{self, Held};
use super::manifest::{self, EXES};
use super::{Child, ERROR, Machine, REFUSED, Release, Roots, Stop, Target, VERIFY, guard, sweep};

pub fn install(
    request: &Request,
    roots: &Roots,
    m: &mut impl Machine,
    r: &mut impl Release,
) -> Result<(), Stop> {
    let la = &roots.la;
    // Read-only first, so a v0.2.0 install is refused before the lock creates anything.
    files::refuse_legacy(la)?;
    let _lock = files::lock(la)?;
    files::refuse_legacy(la)?;
    files::refuse_links(la)?;
    guard::refuse(la)?;
    let bin = la.join("bin");
    if request.update && files::read_pointer(&bin).is_none() {
        return Err(Stop::new(
            ERROR,
            "not_installed",
            "run codemode install first",
        ));
    }
    m.precheck()?;
    let target = target(request, r)?;
    let version = target.version.clone();
    match files::version_dir(&bin.join(&version), &target)
        .map_err(|e| Stop::new(ERROR, "version_dir_unreadable", redact_io(&e)))?
    {
        Held::Same => {
            // setup is idempotent (it never overwrites settings), so it runs again here: a run stopped after
            // placement still gets its default settings.
            setup(
                &r.setup(&bin.join(&version).join("codemode-gateway.exe"))?,
                m,
            )?;
            point(&bin, &version)?;
            m.say(&format!(
                "local-codemode {version} is installed and current"
            ));
        }
        Held::Other => {
            return Err(Stop::new(
                ERROR,
                "version_dir_differs",
                format!(
                    r"bin\{version} holds other files; run codemode uninstall, then install again"
                ),
            ));
        }
        Held::Absent => {
            let mut undo = Undo::default();
            let placed = place(&target, request, la, m, r, &mut undo);
            if let Err(stop) = &placed
                && !guard::keeps_files(stop)
            {
                undo.run(la, m);
            }
            placed?;
            m.say(&format!("local-codemode {version} installed"));
        }
    }
    for line in sweep::run(la, m) {
        m.say(&line);
    }
    Ok(())
}

/// The target version and hashes: `--release-json`, else the release's `SHA256SUMS`.
fn target(request: &Request, r: &mut impl Release) -> Result<Target, Stop> {
    if let Some(path) = &request.release_json {
        return manifest::read_release_json(path);
    }
    let (version, sums) = r.sums(request.version.as_deref())?;
    let wanted = request.version.as_ref().is_none_or(|v| *v == version);
    if !is_version(&version) || !wanted {
        return Err(Stop::new(VERIFY, "sums_malformed", "version"));
    }
    manifest::from_sums(&version, &sums)
}

/// What this run created before the pointer step, removed again on failure.
#[derive(Default)]
struct Undo {
    staging: Option<PathBuf>,
    placed: Option<PathBuf>,
}

impl Undo {
    fn run(&self, la: &Path, m: &mut impl Machine) {
        let mut kept = Vec::new();
        for path in [&self.placed, &self.staging].into_iter().flatten() {
            files::remove_tree(path, la, &mut kept);
        }
        if !kept.is_empty() {
            m.warn(&format!(
                "codemode: rollback incomplete: {}",
                kept.join(", ")
            ));
        }
    }
}

fn place(
    target: &Target,
    request: &Request,
    la: &Path,
    m: &mut impl Machine,
    r: &mut impl Release,
    undo: &mut Undo,
) -> Result<(), Stop> {
    let version = &target.version;
    let staging = la.join("staging").join(version);
    clear_leftover(&staging, la)?;
    let staged = staging.join("bin");
    undo.staging = Some(staging.clone());
    fs::create_dir_all(&staged).map_err(|e| Stop::new(ERROR, "staging_failed", redact_io(&e)))?;
    r.fetch(target, &staged)?;
    check_hashes(&staged, target)?;
    if request.release_json.is_some() {
        // The plugin's release.json pins the three hashes, so it is the anchor and gh is not run (as the v0.2.0 script did).
        m.say("provenance: the hashes pinned by --release-json are the anchor; gh was not run");
    } else if request.no_provenance {
        m.say(
            "provenance NOT verified (--no-provenance given); only the SHA-256 hashes were checked",
        );
    } else {
        r.provenance(&EXES.map(|n| staged.join(n)), m)?;
    }
    os_check(&r.staged_doctor(&staged.join("codemode.exe"))?, m)?;
    let bin = la.join("bin");
    let dir = bin.join(version);
    fs::create_dir_all(&bin).map_err(|e| Stop::new(ERROR, "place_failed", redact_io(&e)))?;
    fs::rename(&staged, &dir).map_err(|e| Stop::new(ERROR, "place_failed", redact_io(&e)))?;
    undo.placed = Some(dir.clone());
    let mut kept = Vec::new();
    if files::remove_tree(&staging, la, &mut kept) {
        undo.staging = None;
    }
    for item in kept {
        m.say(&format!(
            "could not remove {item}; a later install removes it"
        ));
    }
    setup(&r.setup(&dir.join("codemode-gateway.exe"))?, m)?;
    point(&bin, version)?;
    undo.placed = None;
    Ok(())
}

/// An earlier failed run of the same version left its staging directory; it goes before this run stages.
fn clear_leftover(staging: &Path, la: &Path) -> Result<(), Stop> {
    let mut kept = Vec::new();
    if files::remove_tree(staging, la, &mut kept) {
        return Ok(());
    }
    Err(Stop::new(ERROR, "staging_in_use", kept.join(", ")))
}

/// Exactly the three executables as regular files, each within the cap and with its target hash.
fn check_hashes(staged: &Path, target: &Target) -> Result<(), Stop> {
    let mismatch = |name: &str| Stop::new(VERIFY, "hash_mismatch", name);
    let unreadable = |e: std::io::Error| Stop::new(ERROR, "staging_unreadable", redact_io(&e));
    if !files::only_executables(staged).map_err(unreadable)? {
        return Err(mismatch("unexpected file"));
    }
    for asset in &target.assets {
        let path = staged.join(asset.name);
        if !path.is_file() {
            return Err(mismatch(asset.name));
        }
        match files::file_sha256(&path).map_err(unreadable)? {
            None => return Err(Stop::new(VERIFY, "oversize", asset.name)),
            Some(hash) if hash == asset.sha256 => {}
            Some(_) => return Err(mismatch(asset.name)),
        }
    }
    Ok(())
}

fn point(bin: &Path, version: &str) -> Result<(), Stop> {
    files::write_pointer(bin, version)
        .map_err(|e| Stop::new(ERROR, "pointer_failed", redact_io(&e)))
}

/// The closed sets of the core's `osCheck` (the Gateway's `parse_os_check` uses the same ones).
const PRECHECKS: [&str; 3] = ["os_too_old", "arch_not_x64", "os_unreadable"];
const PROBES: [&str; 3] = ["ready", "skipped", "MissingCapability"];
const HINT: &str = "install_latest_cumulative_update";

/// One `osCheck` member: present, a string in its closed set, or null where allowed.
fn member<'a>(
    pairs: &'a [(String, Json)],
    key: &str,
    closed: &[&str],
    null_ok: bool,
) -> Option<Option<&'a str>> {
    match &pairs.iter().find(|(k, _)| k == key)?.1 {
        Json::Null if null_ok => Some(None),
        Json::String(s) if closed.contains(&s.as_str()) => Some(Some(s)),
        _ => None,
    }
}

/// The staged doctor's `osCheck` as today's installer reads it: no precheck refusal and probe `ready` (the full verdict
/// is not required). Its exit code is not read; no value of the reply is echoed.
fn os_check(child: &Child, m: &mut impl Machine) -> Result<(), Stop> {
    let os = codemode_protocol::parse(&child.out)
        .ok()
        .and_then(|json| match &json {
            Json::Object(pairs) => pairs
                .iter()
                .find(|(k, _)| k == "osCheck")
                .map(|(_, v)| v.clone()),
            _ => None,
        });
    let read = match &os {
        Some(Json::Object(pairs)) => member(pairs, "precheck", &PRECHECKS, true)
            .zip(member(pairs, "probe", &PROBES, false))
            .zip(member(pairs, "hint", &[HINT], true)),
        _ => None,
    };
    let Some(((precheck, probe), hint)) = read else {
        m.warn("codemode: the staged core could not be run or its reply could not be read; nothing was installed");
        return Err(Stop::new(REFUSED, "core_not_runnable", ""));
    };
    let probe = probe.unwrap_or_default();
    if precheck.is_none() && probe == "ready" {
        return Ok(());
    }
    let id = match precheck {
        Some(reason) => {
            m.warn("codemode: Windows 11 24H2 or later on x64 is required");
            reason
        }
        None => {
            m.warn("codemode: this PC did not pass the isolation support check");
            probe
        }
    };
    if hint.is_some() {
        m.warn("codemode: hint: install the latest Windows cumulative update, restart, and run the installer again");
    }
    Err(Stop::new(REFUSED, "os_refused", id))
}

/// The setup child's output (trimmed, at most 1000 characters) and exit: nonzero stops with that code when it is 1 to
/// 5, else 1.
fn setup(child: &Child, m: &mut impl Machine) -> Result<(), Stop> {
    for (bytes, out) in [(&child.out, true), (&child.err, false)] {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim();
        if !text.is_empty() && text.chars().count() <= 1000 {
            if out { m.say(text) } else { m.warn(text) }
        }
    }
    match child.exit {
        0 => Ok(()),
        code @ 1..=5 => Err(Stop::new(
            code as u8,
            "setup_failed",
            format!("exit {code}"),
        )),
        code => Err(Stop::new(ERROR, "setup_failed", format!("exit {code}"))),
    }
}

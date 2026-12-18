//! R10 doctor: one JSON object from injected inputs plus the historical observation from local records.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::record::{self, HostCategory, JobResult, Revision, mode_str};
use crate::root::is_link;
use crate::settings::Profile;
use crate::start::{HintResult, StartError};

/// Must equal the pinned rmcp version in Cargo.toml (checked by a test).
pub const RMCP_VERSION: &str = "3.13.0";
/// doctor reads at most this many of the newest record files by name.
pub const MAX_RECORD_FILES: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthCheck {
    Present,
    Missing,
    Link,
}

/// An executable (synth, or the core) present, a regular file and not a link or reparse point.
/// The R2 core executable under the root (m2-run-code R2): no link or reparse point anywhere on its canonical path.
pub fn check_core(root: &Path) -> SynthCheck {
    let exe = crate::run::core_path(root);
    match crate::root::refuse_links(&exe) {
        Err(StartError::RootLink) => SynthCheck::Link,
        Err(_) => SynthCheck::Missing,
        Ok(()) => check_synth(&exe),
    }
}

pub fn check_synth(path: &Path) -> SynthCheck {
    match fs::symlink_metadata(path) {
        Ok(m) if is_link(&m) => SynthCheck::Link,
        Ok(m) if m.is_file() => SynthCheck::Present,
        _ => SynthCheck::Missing,
    }
}

pub struct Inputs<'a> {
    pub root: Result<&'a Path, StartError>,
    pub settings: Result<(), StartError>,
    /// The requested profile's name and settings, when settings were valid and the profile exists.
    pub profile: Option<(&'a str, Profile)>,
    /// The R3 hint result; None when there is no profile.
    pub hint: Option<HintResult>,
    /// Whether a kill-on-close Job could be created and configured; doctor assigns no process to it.
    pub job_probe: JobResult,
    pub synth: SynthCheck,
    /// m2-run-code R11: the core executable at its R2 path, present and not a link (doctor starts no core).
    pub core: SynthCheck,
    pub supported_revisions: &'a [&'a str],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub host_revision: Revision,
    pub synth_revision: Revision,
    pub job: JobResult,
    /// ISO 8601 UTC, taken from the record file name.
    pub time: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub observation: Option<Observation>,
    pub invalid_records: usize,
}

/// "YYYYMMDDTHHMMSSmmmZ-<pid>.json" to "YYYY-MM-DDTHH:MM:SS.mmmZ"; None for any other name.
fn name_time(name: &str) -> Option<String> {
    let (t, rest) = name.split_once('-')?;
    let pid = rest.strip_suffix(".json")?;
    let b = t.as_bytes();
    let shape = b.len() == 19
        && b[8] == b'T'
        && b[18] == b'Z'
        && b[..8].iter().chain(&b[9..18]).all(u8::is_ascii_digit);
    (shape && !pid.is_empty() && pid.bytes().all(|c| c.is_ascii_digit())).then(|| {
        format!(
            "{}-{}-{}T{}:{}:{}.{}Z",
            &t[..4],
            &t[4..6],
            &t[6..8],
            &t[9..11],
            &t[11..13],
            &t[13..15],
            &t[15..18]
        )
    })
}

/// The newest valid record, among the 100 newest files by name, whose profile, Host and mode equal the
/// profile's and whose Host revision is not none. Every other file in the window that is not a valid record
/// is counted and never printed; a valid record of another profile is just skipped.
pub fn scan(root: &Path, name: &str, profile: &Profile) -> Scan {
    let dir = record::records_dir(root);
    let mut out = Scan::default();
    // Links or a missing directory mean nothing to read.
    let mut chain = root.to_path_buf();
    for part in record::RECORDS_CHAIN {
        chain.push(part);
        match fs::symlink_metadata(&chain) {
            Ok(m) if !is_link(&m) && m.is_dir() => {}
            _ => return out,
        }
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return out;
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable_by(|a, b| b.cmp(a));
    names.truncate(MAX_RECORD_FILES);
    let want_host = HostCategory::from(profile.host);
    for file in names {
        let rec = name_time(&file).and_then(|t| record::read(&dir.join(&file)).map(|r| (t, r)));
        let Some((time, r)) = rec else {
            out.invalid_records += 1;
            continue;
        };
        if out.observation.is_none()
            && r.profile == name
            && r.mode == profile.mode
            && r.host == want_host
            && r.host_revision != Revision::None
        {
            out.observation = Some(Observation {
                host_revision: r.host_revision,
                synth_revision: r.synth_revision,
                job: r.job,
                time,
            });
        }
    }
    out
}

const fn check_str(c: SynthCheck) -> &'static str {
    match c {
        SynthCheck::Present => "present",
        SynthCheck::Missing => "missing",
        SynthCheck::Link => "link",
    }
}

/// The R10 object for a v1 settings file. See [`build_for`].
pub fn build(i: &Inputs) -> Value {
    build_for(i, false)
}

/// The R10 object. It reads records only when the root is found and the profile resolved, and makes no
/// downstream connection. With a v2 policy (`exact`) the historical observation is never evidence for
/// it, so no record is read: the observation stays UNVERIFIED and no record is counted.
pub fn build_for(i: &Inputs, exact: bool) -> Value {
    let scan = match (&i.root, &i.profile) {
        (Ok(root), Some((name, p))) if !exact => scan(root, name, p),
        _ => Scan::default(),
    };
    let observation = match &scan.observation {
        Some(o) => json!({
            "status": "observed",
            "host_revision": o.host_revision.as_str(),
            "synth_revision": o.synth_revision.as_str(),
            "job": o.job.as_str(),
            "time": o.time,
        }),
        None => json!({"status": "UNVERIFIED"}),
    };
    json!({
        "root_found": i.root.is_ok(),
        "settings_valid": i.settings.is_ok(),
        "profile": i.profile.as_ref().map(|(n, p)| json!({
            "name": n,
            "mode": mode_str(p.mode),
            "host": HostCategory::from(p.host).as_str(),
        })),
        "hint": i.hint.map(HintResult::as_str),
        "job_probe": i.job_probe.as_str(),
        "synth": check_str(i.synth),
        "core": check_str(i.core),
        "rmcp_version": RMCP_VERSION,
        "supported_revisions": i.supported_revisions,
        "observation": observation,
        "invalid_records": scan.invalid_records,
    })
}

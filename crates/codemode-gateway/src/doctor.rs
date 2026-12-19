//! R10 doctor: one JSON object from injected inputs plus the historical observation from local records.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::record::{self, HostCategory, JobResult, Revision, mode_str};
use crate::root::is_link;
use crate::settings::{Host, Profile, Registry};
use crate::start::{HintResult, Refusal, StartError};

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

/// The R2 core executable in the install directory (m2-run-code R2): present, a regular file and not a link or
/// reparse point. Only its leaf is checked.
pub fn check_core(install: &Path) -> SynthCheck {
    match fs::symlink_metadata(crate::run::core_path(install)) {
        Ok(m) if is_link(&m) => SynthCheck::Link,
        Ok(m) if m.is_file() => SynthCheck::Present,
        _ => SynthCheck::Missing,
    }
}

pub struct Inputs<'a> {
    pub root: Result<&'a Path, StartError>,
    /// The settings refusal: its closed name and reason are reported only when the root resolved.
    pub settings: Result<(), Refusal>,
    /// The `--host` value; None for a profile start or without `--host`.
    pub host: Option<Host>,
    /// The requested profile's name and settings, when settings were valid and the profile exists.
    pub profile: Option<(&'a str, Profile)>,
    /// The R3 hint result; None when there is no profile.
    pub hint: Option<HintResult>,
    /// Whether a kill-on-close Job could be created and configured; doctor assigns no process to it.
    pub job_probe: JobResult,
    /// The effective registry of doctor's own start (S12), its references read only to count the unresolved ones;
    /// None without valid settings.
    pub registry: Option<&'a Registry>,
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
    /// The record's client category; set only when the profile has no Host (a version 3 start, I7).
    pub host: Option<HostCategory>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub observation: Option<Observation>,
    pub invalid_records: usize,
}

/// "YYYYMMDDTHHMMSSmmmZ-<pid>.json" to "YYYY-MM-DDTHH:MM:SS.mmmZ"; None for any other name.
pub(crate) fn name_time(name: &str) -> Option<String> {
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
/// profile's and whose Host revision is not none. A profile without a Host (version 3) matches on label and mode
/// only, whatever the record's client category. Every other file in the window that is not a valid record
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
    for file in names {
        let rec = name_time(&file).and_then(|t| record::read(&dir.join(&file)).map(|r| (t, r)));
        let Some((time, r)) = rec else {
            out.invalid_records += 1;
            continue;
        };
        if out.observation.is_none()
            && r.profile == name
            && r.mode == profile.mode
            && r.host_revision != Revision::None
        {
            out.observation = Some(Observation {
                host_revision: r.host_revision,
                synth_revision: r.synth_revision,
                job: r.job,
                time,
                host: Some(r.host),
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
        Some(o) => {
            let mut value = json!({
                "status": "observed",
                "host_revision": o.host_revision.as_str(),
                "synth_revision": o.synth_revision.as_str(),
                "job": o.job.as_str(),
                "time": o.time,
            });
            if let Some(host) = o.host {
                value["host"] = json!(host.as_str());
            }
            value
        }
        None => json!({"status": "UNVERIFIED"}),
    };
    // With no install directory the root is unknown and the file was not read: the settings members stay null.
    let settings_failure = i.settings.as_ref().err().filter(|_| i.root.is_ok());
    json!({
        "root_found": i.root.is_ok(),
        "root_error": i.root.as_ref().err().map(|e| e.name()),
        "settings_path": i.root.as_ref().ok().map(|r| r.join("settings.json").to_string_lossy().into_owned()),
        "settings_valid": i.settings.is_ok(),
        "settings_error": settings_failure.map(|r| r.error.name()),
        "settings_detail": settings_failure.and_then(|r| r.detail.as_deref()),
        "host": i.host.map(|h| HostCategory::from(h).as_str()),
        "mode": i.profile.as_ref().map(|(_, p)| mode_str(p.mode)),
        "nested_code_mode": i.hint == Some(HintResult::Contradiction),
        "hint": i.hint.map(HintResult::as_str),
        "job_probe": i.job_probe.as_str(),
        // Counts only (S12): no server ID, command, URL, argument or value.
        "servers": i.registry.map(|r| r.servers().len()),
        "servers_unresolved": i.registry.map(|r| r.servers().iter().filter(|s| s.unresolved).count()),
        "core": check_str(i.core),
        "rmcp_version": RMCP_VERSION,
        "supported_revisions": i.supported_revisions,
        "observation": observation,
        "invalid_records": scan.invalid_records,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::*;
    use crate::settings::Configuration;

    const CANARY: &str = "SYNTH-CANARY-DOCTOR";

    struct TestRoot(PathBuf);
    impl TestRoot {
        fn new(case: &str) -> Self {
            let base =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
            let p = base.join(format!("doctor-unit-{case}"));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TestRoot(p)
        }
    }
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// doctor's object for a root holding `text` (no file for None), as `main.rs` builds it for `--host` and its key
    /// source, every reference read from `var`.
    fn doctor(
        case: &str,
        text: Option<&str>,
        host: Option<Host>,
        source: Option<&str>,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Value {
        let t = TestRoot::new(case);
        if let Some(text) = text {
            fs::write(t.0.join("settings.json"), text).unwrap();
        }
        let settings = Configuration::select(&t.0, host, source.map(std::ffi::OsStr::new));
        let registry = settings.as_ref().ok().map(|c| c.registry(var));
        build(&Inputs {
            root: Ok(&t.0),
            settings: settings.as_ref().map(|_| ()).map_err(Clone::clone),
            host,
            profile: settings.as_ref().ok().map(|c| ("cc-g", c.profile())),
            hint: None,
            job_probe: JobResult::Ok,
            registry: registry.as_ref(),
            core: SynthCheck::Present,
            supported_revisions: &[],
        })
    }

    fn counts(v: &Value) -> (Value, Value) {
        (v["servers"].clone(), v["servers_unresolved"].clone())
    }

    #[test]
    fn server_counts_rows() {
        let none = |_: &str| None;
        // No file: the version 3 defaults are valid settings with no server.
        let v = doctor("no-file", None, None, None, none);
        assert_eq!(v["settings_valid"], true);
        assert_eq!(counts(&v), (json!(0), json!(0)));
        // An invalid file: no valid settings, so both counts are null.
        let v = doctor("invalid", Some(r#"{"version":3,"x":1}"#), None, None, none);
        assert_eq!(v["settings_valid"], false);
        assert_eq!(counts(&v), (Value::Null, Value::Null));
        // One reference resolves, one is absent: two servers, one unresolved, and nothing of them is printed.
        let file = format!(
            r#"{{"version":3,"servers":{{
                "srv-one":{{"transport":"stdio","command":"C:\\{CANARY}\\s.exe","args":["{CANARY}"],
                    "env":{{"A":{{"env":"DOCTOR_SET"}},"B":"{CANARY}"}}}},
                "srv-two":{{"transport":"http","url":"https://example.com/mcp?k={CANARY}",
                    "headers":{{"X-K":{{"env":"DOCTOR_ABSENT"}}}}}}}}}}"#
        );
        let var = |name: &str| (name == "DOCTOR_SET").then(|| OsString::from(CANARY));
        let v = doctor("unresolved", Some(&file), None, None, var);
        assert_eq!(counts(&v), (json!(2), json!(1)));
        let text = v.to_string();
        for banned in [
            CANARY,
            "DOCTOR_SET",
            "DOCTOR_ABSENT",
            "srv-",
            "X-K",
            "s.exe",
            "example.com",
        ] {
            assert!(!text.contains(banned), "{banned}");
        }
        // synth and profile are gone.
        let keys = v.as_object().unwrap();
        assert!(!keys.contains_key("synth") && !keys.contains_key("profile"));
    }

    #[test]
    fn codex_counts_follow_its_own_working_directory() {
        let file = r#"{"version":3,
            "servers":{"g":{"transport":"stdio","command":"g"}},
            "repositories":{"C:\\work\\app":{"servers":{
                "a":{"transport":"stdio","command":"a"},
                "b":{"transport":"stdio","command":"b","env":{"E":{"env":"DOCTOR_ABSENT"}}}}}}}"#;
        let none = |_: &str| None;
        let codex = Some(Host::Codex);
        let v = doctor(
            "codex-repo",
            Some(file),
            codex,
            Some(r"C:\work\app\sub"),
            none,
        );
        assert_eq!(counts(&v), (json!(3), json!(1)));
        let v = doctor(
            "codex-elsewhere",
            Some(file),
            codex,
            Some(r"C:\elsewhere"),
            none,
        );
        assert_eq!(counts(&v), (json!(1), json!(0)));
        // Without a repository key (no --host) the repository's servers are not counted either.
        let v = doctor("no-host", Some(file), None, Some(r"C:\work\app"), none);
        assert_eq!(counts(&v), (json!(1), json!(0)));
    }
}

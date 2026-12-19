//! AC-3 doctor rows (R10): newer other-profile record, no matching record, no-negotiation record,
//! malformed, oversized and reparse-point record files, the bounded newest-100 window, and the server counts of the
//! built Gateway's `doctor` (p4-server-registry S12).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codemode_gateway::doctor::{
    Inputs, OsCheck, RMCP_VERSION, SynthCheck, build, check_core, scan,
};
use codemode_gateway::record::{
    HostCategory, JobResult, Record, Revision, Writer, records_dir, write_at,
};
use codemode_gateway::run::core_path;
use codemode_gateway::settings::{Host, Mode, Profile, Registry};
use codemode_gateway::start::{HINT_VAR, HintResult, Refusal, StartError};
use serde_json::json;

#[path = "support/private_root.rs"]
mod private_root;
use private_root::PrivateRoot;
#[path = "support/bounded.rs"]
mod bounded;
#[path = "support/install.rs"]
mod install;
use install::Install;

struct TestRoot(PathBuf);
impl TestRoot {
    fn new(case: &str) -> Self {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
        fs::create_dir_all(&base).unwrap();
        // mklink needs a plain backslash path, so resolve the base and drop the verbatim prefix.
        let base = PathBuf::from(
            fs::canonicalize(&base)
                .unwrap()
                .to_str()
                .unwrap()
                .trim_start_matches(r"\\?\"),
        );
        let p = base.join(case);
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TestRoot(p)
    }
    fn runs(&self) -> PathBuf {
        records_dir(&self.0)
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(out.status.success(), "junction creation failed");
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

const CANARY: &str = "SYNTH-CANARY-RPC";

fn profile(mode: Mode) -> Profile {
    Profile { mode, record: true }
}

/// A valid record of the given profile with the Host revision negotiated (or not).
fn rec(name: &str, mode: Mode, host: HostCategory, host_rev: Revision) -> Record {
    let mut r = Record::new(name, mode, HintResult::Match, JobResult::Ok);
    r.host = host;
    r.host_revision = host_rev;
    r.synth_revision = Revision::V20251125;
    r
}

fn cc_g_matching() -> Record {
    rec(
        "cc-g",
        Mode::G,
        HostCategory::ClaudeCode,
        Revision::V20260728,
    )
}

fn scan_cc_g(t: &TestRoot) -> codemode_gateway::doctor::Scan {
    scan(&t.0, "cc-g", &profile(Mode::G))
}

#[test]
fn rmcp_constant_equals_the_pinned_version() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    assert!(manifest.contains(&format!("rmcp = {{ version = \"={RMCP_VERSION}\"")));
}

#[test]
fn a_version_3_profile_reads_any_client_category_and_reports_it() {
    let t = TestRoot::new("doctor-v3-scan");
    let mut older = rec("codex", Mode::G, HostCategory::Other, Revision::V20251125);
    older.job = JobResult::Ok;
    write_at(&t.0, &older, at(1_000), 1).unwrap();
    write_at(
        &t.0,
        &rec("codex", Mode::H, HostCategory::Codex, Revision::V20260728),
        at(2_000),
        2,
    )
    .unwrap();
    write_at(
        &t.0,
        &rec("other", Mode::G, HostCategory::Codex, Revision::V20260728),
        at(3_000),
        3,
    )
    .unwrap();
    // The newest record of the same label and mode, whatever its category; other labels and modes are skipped.
    let o = scan(&t.0, "codex", &profile(Mode::G)).observation.unwrap();
    assert_eq!(o.time, "1970-01-01T00:16:40.000Z");
    assert_eq!(o.host, Some(HostCategory::Other));
}

#[test]
fn newer_record_of_another_profile_is_skipped() {
    let t = TestRoot::new("doctor-other-profile");
    write_at(&t.0, &cc_g_matching(), at(1_000), 1).unwrap();
    // Newer records differ in label or mode: none may be reported.
    write_at(
        &t.0,
        &rec(
            "cx-h",
            Mode::G,
            HostCategory::ClaudeCode,
            Revision::V20251125,
        ),
        at(2_000),
        2,
    )
    .unwrap();
    write_at(
        &t.0,
        &rec(
            "cc-g",
            Mode::H,
            HostCategory::ClaudeCode,
            Revision::V20251125,
        ),
        at(3_000),
        3,
    )
    .unwrap();
    let s = scan_cc_g(&t);
    assert_eq!(s.invalid_records, 0);
    let o = s.observation.unwrap();
    assert_eq!(o.time, "1970-01-01T00:16:40.000Z");
    assert_eq!(o.host_revision, Revision::V20260728);
    assert_eq!(o.synth_revision, Revision::V20251125);
    assert_eq!(o.job, JobResult::Ok);
}

#[test]
fn newest_matching_record_wins() {
    let t = TestRoot::new("doctor-newest");
    write_at(&t.0, &cc_g_matching(), at(1_000), 1).unwrap();
    let mut newer = cc_g_matching();
    newer.host_revision = Revision::V20251125;
    newer.job = JobResult::Failed;
    write_at(&t.0, &newer, at(2_000), 2).unwrap();
    let o = scan_cc_g(&t).observation.unwrap();
    assert_eq!(o.host_revision, Revision::V20251125);
    assert_eq!(o.job, JobResult::Failed);
}

#[test]
fn no_matching_record_is_unverified() {
    let t = TestRoot::new("doctor-none");
    // No directory at all.
    assert_eq!(scan_cc_g(&t).observation, None);
    // Only a record of another profile.
    write_at(
        &t.0,
        &rec("cx-h", Mode::H, HostCategory::Codex, Revision::V20260728),
        at(1),
        1,
    )
    .unwrap();
    let s = scan_cc_g(&t);
    assert_eq!((s.observation, s.invalid_records), (None, 0));
}

#[test]
fn matching_record_without_negotiation_is_not_an_observation() {
    let t = TestRoot::new("doctor-no-negotiation");
    write_at(
        &t.0,
        &rec("cc-g", Mode::G, HostCategory::ClaudeCode, Revision::None),
        at(1),
        1,
    )
    .unwrap();
    let s = scan_cc_g(&t);
    assert_eq!((s.observation, s.invalid_records), (None, 0));
}

#[test]
fn bad_files_are_counted_and_never_printed() {
    let t = TestRoot::new("doctor-bad-files");
    let good_path = write_at(&t.0, &cc_g_matching(), at(1_000), 1).unwrap();
    let runs = t.runs();
    // Newer files that are not valid records, all carrying the canary where text can be stored.
    fs::write(
        runs.join("20990101T000000000Z-1.json"),
        format!("{{\"profile\":\"{CANARY}\""),
    )
    .unwrap();
    fs::write(
        runs.join("20990101T000000001Z-1.json"),
        format!("not json {CANARY}"),
    )
    .unwrap();
    fs::write(runs.join(format!("{CANARY}.json")), "{}").unwrap();
    fs::write(runs.join("20990101T000000002Z-1.json.tmp"), CANARY).unwrap();
    // Oversized: a valid record padded to one byte over the cap.
    let good = fs::read_to_string(&good_path).unwrap();
    let mut big = good.clone();
    big.push_str(&" ".repeat(16 * 1024 + 1 - big.len()));
    fs::write(runs.join("20990101T000000003Z-1.json"), big).unwrap();
    // A record with an extra field (not the exact schema).
    fs::write(
        runs.join("20990101T000000004Z-1.json"),
        good.replacen('{', &format!("{{\"extra\":\"{CANARY}\","), 1),
    )
    .unwrap();
    // A directory with a record-like name.
    fs::create_dir(runs.join("20990101T000000005Z-1.json")).unwrap();
    let s = scan_cc_g(&t);
    assert_eq!(s.invalid_records, 7);
    assert!(s.observation.is_some());
    // The whole doctor object carries no text from those files.
    let out = build(&Inputs {
        root: Ok(&t.0),
        settings: Ok(()),
        host: None,
        profile: Some(("cc-g", profile(Mode::G))),
        hint: Some(HintResult::Unverified),
        job_probe: JobResult::Ok,
        registry: None,
        core: SynthCheck::Present,
        worker: SynthCheck::Missing,
        expected_version: None,
        os: OsCheck::UNAVAILABLE,
        supported_revisions: &["2026-07-28", "2025-11-25"],
    })
    .to_string();
    assert!(!out.contains(CANARY));
    assert!(out.contains("\"invalid_records\":7"));
}

#[test]
fn reparse_point_record_files_are_skipped() {
    let t = TestRoot::new("doctor-reparse");
    let good_path = write_at(&t.0, &cc_g_matching(), at(1_000), 1).unwrap();
    let runs = t.runs();
    // A newer record name that is a junction to a directory.
    let target = t.0.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    junction(&runs.join("20990101T000000000Z-1.json"), &target);
    // A file symlink to a valid, matching record (needs a privilege, so only when it can be created).
    let link = runs.join("20990101T000000001Z-1.json");
    let linked = Command::new("cmd")
        .args(["/C", "mklink"])
        .arg(&link)
        .arg(&good_path)
        .output()
        .unwrap()
        .status
        .success();
    let s = scan_cc_g(&t);
    assert_eq!(s.invalid_records, if linked { 2 } else { 1 });
    // The older real record is the observation, never the linked copy.
    assert_eq!(s.observation.unwrap().time, "1970-01-01T00:16:40.000Z");
    fs::remove_dir(runs.join("20990101T000000000Z-1.json")).unwrap();
}

#[test]
fn a_linked_records_directory_reads_nothing() {
    let t = TestRoot::new("doctor-reparse-dir");
    write_at(&t.0, &cc_g_matching(), at(1_000), 1).unwrap();
    let real = t.0.join("real");
    fs::rename(t.runs(), &real).unwrap();
    junction(&t.runs(), &real);
    // The matching record is reachable through the junction, so only the link check can hide it.
    assert_eq!(fs::read_dir(t.runs()).unwrap().count(), 1);
    let s = scan_cc_g(&t);
    assert_eq!((s.observation, s.invalid_records), (None, 0));
    fs::remove_dir(t.runs()).unwrap();
}

#[test]
fn only_the_100_newest_files_by_name_are_read() {
    let t = TestRoot::new("doctor-window");
    write_at(&t.0, &cc_g_matching(), at(1), 1).unwrap(); // oldest, outside the window
    let runs = t.runs();
    for i in 0..100 {
        fs::write(runs.join(format!("20990101T{i:06}000Z-1.json")), "{}").unwrap();
    }
    let s = scan_cc_g(&t);
    assert_eq!(s.invalid_records, 100);
    assert_eq!(s.observation, None);
    // One file fewer in the window lets the matching record in.
    fs::remove_file(runs.join("20990101T000099000Z-1.json")).unwrap();
    let s = scan_cc_g(&t);
    assert_eq!(s.invalid_records, 99);
    assert!(s.observation.is_some());
}

#[test]
fn object_shape_and_unresolved_inputs() {
    let t = TestRoot::new("doctor-object");
    let mut r = cc_g_matching();
    r.synth_revision = Revision::None;
    write_at(&t.0, &r, at(1_000), 1).unwrap();
    let revs = ["2026-07-28", "2025-11-25"];
    let none_registered = Registry::default();
    let full = build(&Inputs {
        root: Ok(&t.0),
        settings: Ok(()),
        host: None,
        profile: Some(("cc-g", profile(Mode::G))),
        hint: Some(HintResult::Match),
        job_probe: JobResult::Failed,
        registry: Some(&none_registered),
        core: SynthCheck::Missing,
        worker: SynthCheck::Missing,
        expected_version: None,
        os: OsCheck::UNAVAILABLE,
        supported_revisions: &revs,
    });
    assert_eq!(
        full,
        serde_json::json!({
            "root_found": true,
            "root_error": null,
            "settings_path": t.0.join("settings.json").to_string_lossy(),
            "settings_valid": true,
            "settings_error": null,
            "settings_detail": null,
            "host": null,
            "mode": "G",
            "nested_code_mode": false,
            "hint": "match",
            "job_probe": "failed",
            "servers": 0,
            "servers_unresolved": 0,
            "core": "missing",
            "worker": "missing",
            "version": env!("CARGO_PKG_VERSION"),
            "expected_version": null,
            "os": {"precheck": null, "probe": "unavailable", "hint": null},
            "rmcp_version": RMCP_VERSION,
            "supported_revisions": ["2026-07-28", "2025-11-25"],
            "observation": {
                "status": "observed",
                "host_revision": "2026-07-28",
                "synth_revision": "none",
                "job": "ok",
                "time": "1970-01-01T00:16:40.000Z",
                "host": "claude-code"
            },
            "invalid_records": 0
        })
    );
    // Root refused, settings invalid and no profile: complete JSON, nothing read, UNVERIFIED.
    let none = build(&Inputs {
        root: Err(StartError::InstallDir),
        settings: Err(Refusal::settings(
            StartError::SettingsInvalid,
            "missing member at $.version",
        )),
        host: Some(Host::Codex),
        profile: None,
        hint: None,
        job_probe: JobResult::Ok,
        registry: None,
        core: SynthCheck::Link,
        worker: SynthCheck::Missing,
        expected_version: None,
        os: OsCheck::UNAVAILABLE,
        supported_revisions: &revs,
    });
    assert_eq!(none["root_found"], false);
    assert_eq!(none["root_error"], "InstallDir");
    assert_eq!(none["settings_valid"], false);
    // The root is unknown and the file was not read: no path, no settings error or reason.
    for member in [
        "settings_path",
        "settings_error",
        "settings_detail",
        "mode",
        "servers",
        "servers_unresolved",
    ] {
        assert!(none[member].is_null(), "{member}");
    }
    assert_eq!(none["host"], "codex");
    assert_eq!(none["nested_code_mode"], false);
    assert!(none["hint"].is_null());
    // With a resolved root the closed name and the reason are reported, and a missing Host entry stays null.
    let refused = build(&Inputs {
        root: Ok(&t.0),
        settings: Err(Refusal::settings(
            StartError::SettingsInvalid,
            "wrong type at $.mode",
        )),
        host: None,
        profile: None,
        hint: None,
        job_probe: JobResult::Ok,
        registry: None,
        core: SynthCheck::Present,
        worker: SynthCheck::Missing,
        expected_version: None,
        os: OsCheck::UNAVAILABLE,
        supported_revisions: &revs,
    });
    assert_eq!(refused["settings_valid"], false);
    assert_eq!(refused["settings_error"], "SettingsInvalid");
    assert_eq!(refused["settings_detail"], "wrong type at $.mode");
    assert_eq!(refused["root_error"], serde_json::Value::Null);
    // A version 3 start: no profile member, the mode shows, and the observation reads the record of any client category
    // and reports it.
    let v3 = build(&Inputs {
        root: Ok(&t.0),
        settings: Ok(()),
        host: Some(Host::Codex),
        profile: Some(("codex", profile(Mode::G))),
        hint: Some(HintResult::Contradiction),
        job_probe: JobResult::Ok,
        registry: Some(&none_registered),
        core: SynthCheck::Present,
        worker: SynthCheck::Missing,
        expected_version: None,
        os: OsCheck::UNAVAILABLE,
        supported_revisions: &revs,
    });
    let members = v3.as_object().unwrap();
    assert!(!members.contains_key("profile") && !members.contains_key("synth"));
    assert_eq!(
        (v3["mode"].as_str(), v3["host"].as_str()),
        (Some("G"), Some("codex"))
    );
    assert_eq!(v3["nested_code_mode"], true);
    assert_eq!(none["core"], "link");
    assert_eq!(none["observation"]["status"], "UNVERIFIED");
    assert_eq!(none["invalid_records"], 0);
}

#[test]
fn live_records_rewritten_under_their_names_keep_newest_by_name() {
    let t = TestRoot::new("doctor-live");
    let observed = |t: &TestRoot| {
        let o = scan_cc_g(t).observation.unwrap();
        (o.time, o.synth_revision)
    };
    // A live record: a session still running has published only its first version.
    let mut older = Writer::new(&t.0, 1);
    let mut first = cc_g_matching();
    first.synth_revision = Revision::None;
    older.publish_at(&first, at(1_000)).unwrap();
    assert_eq!(
        observed(&t),
        ("1970-01-01T00:16:40.000Z".into(), Revision::None)
    );

    // A same-name rewrite is read, and its time stays the first publication's.
    let mut later = cc_g_matching();
    later.synth_revision = Revision::V20260728;
    older.publish_at(&later, at(1_500)).unwrap();
    assert_eq!(
        observed(&t),
        ("1970-01-01T00:16:40.000Z".into(), Revision::V20260728)
    );

    // A newer session's record wins, also after the older session updates its own.
    let mut newer = Writer::new(&t.0, 2);
    newer.publish_at(&cc_g_matching(), at(2_000)).unwrap();
    let mut updated = later.clone();
    updated.synth_revision = Revision::None;
    older.publish_at(&updated, at(3_000)).unwrap();
    assert_eq!(
        observed(&t),
        ("1970-01-01T00:33:20.000Z".into(), Revision::V20251125)
    );
    assert_eq!(fs::read_dir(t.runs()).unwrap().count(), 2);
    assert_eq!(scan_cc_g(&t).invalid_records, 0);
}

#[test]
fn a_failed_first_attempt_does_not_fix_the_name() {
    let t = TestRoot::new("doctor-first-success-time");
    // The attempt at t=1000 is blocked by a temporary file that is not this writer's.
    let blocker = t.runs().join("19700101T001640000Z-1.json.tmp");
    fs::create_dir_all(t.runs()).unwrap();
    fs::write(&blocker, "not ours").unwrap();
    let mut w = Writer::new(&t.0, 1);
    let mut first = cc_g_matching();
    first.synth_revision = Revision::None;
    assert!(w.publish_at(&first, at(1_000)).is_err());
    fs::remove_file(&blocker).unwrap();
    // Another session publishes at t=2000, then the first succeeds at t=3000: its name carries t=3000.
    Writer::new(&t.0, 2)
        .publish_at(&cc_g_matching(), at(2_000))
        .unwrap();
    let p = w.publish_at(&first, at(3_000)).unwrap();
    assert_eq!(p, t.runs().join("19700101T005000000Z-1.json"));
    // A rewrite keeps that name.
    let mut later = cc_g_matching();
    later.synth_revision = Revision::V20260728;
    assert_eq!(w.publish_at(&later, at(4_000)).unwrap(), p);
    let o = scan_cc_g(&t).observation.unwrap();
    assert_eq!(
        (o.time.as_str(), o.synth_revision),
        ("1970-01-01T00:50:00.000Z", Revision::V20260728)
    );
    assert_eq!(fs::read_dir(t.runs()).unwrap().count(), 2);
}

/// m2-run-code R2: the core is `<install dir>\codemode.exe` and only its leaf is checked: none, a file, a directory
/// and a junction at the leaf.
#[test]
fn core_check_rows() {
    let t = TestRoot::new("doctor-core-rows");
    let exe = core_path(&t.0);
    assert_eq!(exe, t.0.join("codemode.exe"));
    assert_eq!(check_core(&t.0), SynthCheck::Missing);
    fs::write(&exe, b"synthetic").unwrap();
    assert_eq!(check_core(&t.0), SynthCheck::Present);
    fs::remove_file(&exe).unwrap();
    fs::create_dir(&exe).unwrap();
    assert_eq!(check_core(&t.0), SynthCheck::Missing);
    fs::remove_dir(&exe).unwrap();
    let real = t.0.join("elsewhere");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("x"), b"synthetic").unwrap();
    junction(&exe, &real);
    assert_eq!(check_core(&t.0), SynthCheck::Link);
    fs::remove_dir(&exe).unwrap();
}

/// The built Gateway's `doctor` with these arguments, run in `cwd` with `env` added: its one JSON line.
fn doctor_in(
    install: &Install,
    args: &[&str],
    cwd: &Path,
    env: &[(&str, &str)],
) -> serde_json::Value {
    let mut full = vec!["doctor"];
    full.extend_from_slice(args);
    let mut command = install.command(&full);
    command
        .current_dir(cwd)
        .env_remove(HINT_VAR)
        .envs(env.iter().copied());
    let out = bounded::run(
        &install.root,
        &mut command,
        Instant::now() + Duration::from_secs(15),
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    for banned in ["srv-", "CM_DOCTOR_ABSENT", "server.exe"] {
        assert!(!text.contains(banned), "{banned} in {text}");
    }
    serde_json::from_str(&text).unwrap()
}

/// p5-distribution S2: `doctor` counts a registered repository's servers by one key for every Host: a valid
/// `CLAUDE_PROJECT_DIR`, else the working directory. Counts only: no ID, path or value is printed.
#[test]
fn doctor_counts_the_servers_of_its_own_repository_key() {
    let install = Install::new("doctor-key");
    let root = install.canonical_root();
    let app = root.join("app");
    let sub = app.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let key = app.to_str().unwrap();
    let settings = json!({"version": 3,
        "servers": {"srv-g": {"transport": "stdio", "command": r"C:\tools\server.exe"}},
        "repositories": {key: {"servers": {
            "srv-a": {"transport": "stdio", "command": "srv-a"},
            "srv-b": {"transport": "stdio", "command": "srv-b", "env": {"TOKEN": {"env": "CM_DOCTOR_ABSENT"}}}}}}});
    install.write_settings(settings.to_string());
    let counts = |d: &serde_json::Value| (d["servers"].as_u64(), d["servers_unresolved"].as_u64());
    for cwd in [&app, &sub] {
        let d = doctor_in(&install, &["--host", "codex"], cwd, &[]);
        assert_eq!(d["settings_valid"], true);
        assert_eq!(counts(&d), (Some(3), Some(1)), "{cwd:?}");
        // The working directory is the key for every Host.
        for args in [&["--host", "claude-code"][..], &[]] {
            let d = doctor_in(&install, args, cwd, &[]);
            assert_eq!(counts(&d), (Some(3), Some(1)), "{args:?}");
        }
        // A valid CLAUDE_PROJECT_DIR wins over the working directory; an invalid one is ignored.
        let d = doctor_in(
            &install,
            &[],
            cwd,
            &[("CLAUDE_PROJECT_DIR", root.to_str().unwrap())],
        );
        assert_eq!(counts(&d), (Some(1), Some(0)));
        let d = doctor_in(
            &install,
            &[],
            cwd,
            &[("CLAUDE_PROJECT_DIR", "relative\\path")],
        );
        assert_eq!(counts(&d), (Some(3), Some(1)));
    }
    let elsewhere = doctor_in(&install, &["--host", "codex"], &root, &[]);
    assert_eq!(counts(&elsewhere), (Some(1), Some(0)));
    let project = doctor_in(
        &install,
        &["--host", "claude-code"],
        &root,
        &[("CLAUDE_PROJECT_DIR", key)],
    );
    assert_eq!(counts(&project), (Some(3), Some(1)));
}

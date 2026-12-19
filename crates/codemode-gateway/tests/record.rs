//! AC-3 record rows (R11): closed values, version validation, size cap, no raw strings, write failure.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codemode_gateway::record::{
    Code, CodeCounts, HostCategory, JobResult, Method, MethodCounts, Record, RecordError, Revision,
    WRITE_FAILED_LINE, Writer, client_version, failure_line, prune, read, records_dir,
    valid_version, write_at,
};
use codemode_gateway::settings::Mode;
use codemode_gateway::start::HintResult;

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

fn base() -> Record {
    Record::new("cc-g", Mode::G, HintResult::Unverified, JobResult::Ok)
}

fn parse(s: &str) -> Option<Record> {
    Record::parse(s.as_bytes())
}

#[test]
fn host_category_is_closed() {
    use HostCategory::*;
    for (raw, want) in [
        (None, Absent),
        (Some("claude-code"), ClaudeCode),
        (Some("codex-mcp-client"), Codex),
        (Some("Claude-Code"), Other),
        (Some("fake-client-ZZ"), Other),
        (Some(""), Other),
    ] {
        assert_eq!(HostCategory::from_client_name(raw), want, "{raw:?}");
    }
}

#[test]
fn version_validation() {
    let longest = format!("1{}", "a".repeat(31));
    for ok in [
        "1",
        "0.1.0",
        "2.1.3-rc.1+build5",
        "9aZ.+-",
        longest.as_str(),
    ] {
        assert!(valid_version(ok), "{ok}");
        assert_eq!(client_version(Some(ok)), ok);
    }
    let too_long = format!("1{}", "a".repeat(32));
    for bad in [
        "",
        "v1",
        "-1",
        ".1",
        "1 2",
        "1_2",
        "1/2",
        "1\n",
        "1é",
        "9 SYNTH-CANARY-RPC",
        too_long.as_str(),
    ] {
        assert!(!valid_version(bad), "{bad:?}");
        assert_eq!(client_version(Some(bad)), "invalid", "{bad:?}");
    }
    assert_eq!(client_version(None), "invalid");
}

#[test]
fn revision_method_and_code_are_closed() {
    assert_eq!(Revision::from_negotiated("2026-07-28"), Revision::V20260728);
    assert_eq!(Revision::from_negotiated("2025-11-25"), Revision::V20251125);
    for other in [
        "2025-06-18",
        "2025-03-26",
        "2024-11-05",
        "",
        "none",
        "SYNTH-CANARY-RPC",
    ] {
        assert_eq!(Revision::from_negotiated(other), Revision::None);
    }
    assert_eq!(Method::from_name("tools/call"), Method::ToolsCall);
    assert_eq!(Method::from_name("resources/list"), Method::Other);
    assert_eq!(Method::from_name("SYNTH-CANARY-RPC"), Method::Other);
    assert_eq!(Code::from_name("Busy"), Some(Code::Busy));
    assert_eq!(Code::from_name("busy"), None);
    assert_eq!(Code::from_name("SYNTH-CANARY-RPC"), None);
}

#[test]
fn written_record_round_trips_with_exact_fields() {
    let t = TestRoot::new("record-roundtrip");
    let mut r = base();
    r.set_client(Some("claude-code"), Some("2.1.3"));
    r.host_revision = Revision::V20260728;
    r.synth_revision = Revision::V20251125;
    r.job = JobResult::Failed;
    r.count_method(Method::Initialize);
    r.count_method(Method::from_name("tools/call"));
    r.count_method(Method::from_name("tools/call"));
    r.count_method(Method::from_name("x/unknown"));
    r.count_code(Code::from_name("Timeout").unwrap());
    r.count_late();
    r.unexpressible_tools = 3;
    let p = write_at(&t.0, &r, at(1_000_000_000), 4242).unwrap();
    assert_eq!(p, t.runs().join("20010909T014640000Z-4242.json"));
    assert!(!t.runs().join("20010909T014640000Z-4242.json.tmp").exists());
    assert_eq!(read(&p), Some(r.clone()));
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    let mut got: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    got.sort_unstable();
    let mut want = [
        "profile",
        "mode",
        "host",
        "client_version",
        "host_revision",
        "synth_revision",
        "hint",
        "job",
        "methods",
        "codes",
        "late_replies",
        "unexpressible_tools",
    ];
    want.sort_unstable();
    assert_eq!(got, want);
    assert_eq!(v["methods"]["tools/call"], 2);
    assert_eq!(v["methods"]["other"], 1);
    assert_eq!(v["codes"]["Timeout"], 1);
    assert_eq!(v["late_replies"], 1);
    assert_eq!(v["unexpressible_tools"], 3);
    assert_eq!(v["host_revision"], "2026-07-28");
    assert_eq!(v["hint"], "UNVERIFIED");
    // The default record is the all-none, all-zero closed form.
    assert_eq!(base().host_revision, Revision::None);
    assert_eq!(base().methods, MethodCounts::default());
    assert_eq!(base().codes, CodeCounts::default());
}

#[test]
fn an_older_downstream_revision_is_recorded_in_the_absent_form() {
    // S7: a revision outside the two record values (an older stdio revision a link accepts) keeps the schema.
    let t = TestRoot::new("record-older-revision");
    let mut r = base();
    r.synth_revision = Revision::from_negotiated("2025-06-18");
    let p = write_at(&t.0, &r, at(7), 1).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    assert_eq!(v["synth_revision"], "none");
    assert_eq!(read(&p).unwrap().synth_revision, Revision::None);
}

#[test]
fn canaries_and_raw_client_strings_never_reach_the_file() {
    let t = TestRoot::new("record-canary");
    let mut r = base();
    r.set_client(Some("fake-client-ZZ"), Some("9 SYNTH-CANARY-RPC"));
    r.count_method(Method::from_name("SYNTH-CANARY-RPC/method"));
    r.host_revision = Revision::from_negotiated("SYNTH-CANARY-RPC");
    let mut w = Writer::new(&t.0, 1);
    w.publish_at(&base(), at(5)).unwrap();
    // A later version goes through the same closed forms.
    let p = w.publish_at(&r, at(6)).unwrap();
    assert_eq!(p, t.runs().join("19700101T000005000Z-1.json"));
    let text = fs::read_to_string(&p).unwrap();
    for banned in ["SYNTH-CANARY-RPC", "fake-client-ZZ"] {
        assert!(!text.contains(banned), "{banned}");
    }
    let r = read(&p).unwrap();
    assert_eq!(r.host, HostCategory::Other);
    assert_eq!(r.client_version, "invalid");
    assert_eq!(r.host_revision, Revision::None);
    assert_eq!(r.methods.other, 1);
}

#[test]
fn write_refuses_an_invalid_public_field() {
    let t = TestRoot::new("record-invalid-field");
    let mut r = base();
    r.client_version = "SYNTH-CANARY-RPC".into();
    assert_eq!(write_at(&t.0, &r, at(1), 1), Err(RecordError::Invalid));
    let mut r = base();
    r.profile = "Bad Name".into();
    assert_eq!(write_at(&t.0, &r, at(1), 1), Err(RecordError::Invalid));
    assert!(!t.runs().exists());
}

#[test]
fn size_cap_is_16_kib_and_the_largest_record_fits() {
    let t = TestRoot::new("record-size");
    let mut r = base();
    r.profile = "p".repeat(32);
    r.client_version = format!("9{}", "a".repeat(31));
    r.methods = MethodCounts {
        initialize: u64::MAX,
        ping: u64::MAX,
        tools_list: u64::MAX,
        tools_call: u64::MAX,
        other: u64::MAX,
    };
    r.late_replies = u64::MAX;
    r.unexpressible_tools = u64::MAX;
    let mut w = Writer::new(&t.0, u32::MAX);
    w.publish_at(&base(), at(1)).unwrap();
    let p = w.publish_at(&r, at(1)).unwrap();
    assert!(fs::metadata(&p).unwrap().len() < 16 * 1024);
    assert_eq!(read(&p), Some(r));
    // A file one byte over the cap is not read, even when it is otherwise a valid record.
    let mut text = fs::read_to_string(&p).unwrap();
    text.push_str(&" ".repeat(16 * 1024 - text.len() + 1));
    assert_eq!(text.len(), 16 * 1024 + 1);
    let big = t.runs().join("big.json");
    fs::write(&big, &text).unwrap();
    assert_eq!(read(&big), None);
    // Exactly the cap still reads.
    fs::write(&big, &text[..16 * 1024]).unwrap();
    assert!(read(&big).is_some());
}

#[test]
fn strict_reader_rejects_schema_deviations() {
    let t = TestRoot::new("record-strict");
    let p = write_at(&t.0, &base(), at(1), 1).unwrap();
    let good = fs::read_to_string(&p).unwrap();
    assert!(parse(&good).is_some());
    let bad = [
        good.replace("\"profile\":\"cc-g\"", "\"profile\":\"CC\""),
        good.replace("\"mode\":\"G\"", "\"mode\":\"X\""),
        good.replace("\"host\":\"absent\"", "\"host\":\"nope\""),
        good.replace("\"hint\":\"UNVERIFIED\"", "\"hint\":\"maybe\""),
        good.replace("\"job\":\"ok\"", "\"job\":\"fine\""),
        good.replace(
            "\"host_revision\":\"none\"",
            "\"host_revision\":\"2020-01-01\"",
        ),
        good.replace(
            "\"client_version\":\"invalid\"",
            "\"client_version\":\"SYNTH-CANARY-RPC\"",
        ),
        good.replacen('{', "{\"extra\":1,", 1),
        good.replace(",\"late_replies\":0", ""),
        good.replace("\"late_replies\":0", "\"late_replies\":-1"),
        good.replace(",\"unexpressible_tools\":0", ""),
        good.replace("\"unexpressible_tools\":0", "\"unexpressible_tools\":\"0\""),
        good.replacen("\"ping\":0", "\"ping\":0,\"ping\":1", 1),
        good.replace("\"Busy\":0,", ""),
        format!("{good} x"),
        String::new(),
        "[]".into(),
    ];
    for (i, b) in bad.iter().enumerate() {
        assert!(parse(b).is_none(), "row {i}: {b}");
    }
}

#[test]
fn records_go_to_the_records_directory_of_the_state_root() {
    let t = TestRoot::new("record-location");
    let p = write_at(&t.0, &base(), at(1), 1).unwrap();
    assert_eq!(p.parent().unwrap(), t.0.join("records"));
    assert_eq!(p.parent().unwrap(), t.runs());
    // Nothing else is created in the root.
    assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);
}

#[test]
fn write_failures_return_an_error_and_leave_nothing() {
    // records is a regular file.
    let t = TestRoot::new("record-fail-records-file");
    fs::write(t.0.join("records"), "x").unwrap();
    assert_eq!(write_at(&t.0, &base(), at(1), 1), Err(RecordError::Io));

    // records is a junction: refused, and nothing is written through it.
    let t = TestRoot::new("record-fail-records-junction");
    let real = t.0.join("real");
    fs::create_dir_all(&real).unwrap();
    junction(&t.0.join("records"), &real);
    assert_eq!(write_at(&t.0, &base(), at(1), 1), Err(RecordError::Link));
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    fs::remove_dir(t.0.join("records")).unwrap();

    // The same name twice is refused, and the first file is kept.
    let t = TestRoot::new("record-fail-twice");
    let p = write_at(&t.0, &base(), at(1), 1).unwrap();
    let before = fs::read(&p).unwrap();
    assert_eq!(write_at(&t.0, &base(), at(1), 1), Err(RecordError::Io));
    assert_eq!(fs::read(&p).unwrap(), before);

    // A missing root fails: no directory can be created under it.
    assert_eq!(
        write_at(&t.0.join("missing"), &base(), at(1), 1),
        Err(RecordError::Io)
    );
    assert_eq!(WRITE_FAILED_LINE.lines().count(), 1);
}

#[test]
fn directory_is_created_when_absent() {
    let t = TestRoot::new("record-mkdir");
    assert!(!t.runs().exists());
    write_at(&t.0, &base(), at(1), 7).unwrap();
    assert!(t.runs().is_dir());
}

#[test]
fn writer_rewrites_its_own_file_keeps_the_last_good_version_and_recovers() {
    let t = TestRoot::new("record-versions");
    let mut w = Writer::new(&t.0, 9);
    let first = w.publish_at(&base(), at(1)).unwrap();
    let mut r = base();
    r.count_method(Method::Ping);
    // The name is fixed at the first publication: a later time does not rename the file.
    assert_eq!(w.publish_at(&r, at(2)).unwrap(), first);
    assert_eq!(read(&first), Some(r.clone()));

    // A temporary file this writer did not create blocks every attempt and is left alone.
    let blocker = t.runs().join(format!(
        "{}.tmp",
        first.file_name().unwrap().to_str().unwrap()
    ));
    fs::write(&blocker, "not ours").unwrap();
    let mut newer = r.clone();
    for _ in 0..3 {
        newer.count_method(Method::ToolsCall);
        assert_eq!(w.publish_at(&newer, at(3)), Err(RecordError::Io));
        assert_eq!(
            read(&first),
            Some(r.clone()),
            "the last good version is kept"
        );
    }
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "not ours");

    // Once the blocker is gone, the next version recovers under the same name.
    fs::remove_file(&blocker).unwrap();
    assert_eq!(w.publish_at(&newer, at(4)).unwrap(), first);
    assert_eq!(read(&first), Some(newer));
    assert_eq!(fs::read_dir(t.runs()).unwrap().count(), 1);

    // The failure line is handed out once per process.
    assert_eq!(failure_line(), Some(WRITE_FAILED_LINE));
    assert_eq!(failure_line(), None);
}

#[test]
fn rewrite_under_a_concurrent_read_handle_leaves_complete_json() {
    let t = TestRoot::new("record-concurrent-read");
    let mut w = Writer::new(&t.0, 3);
    let p = w.publish_at(&base(), at(1)).unwrap();
    let mut r = base();
    r.count_method(Method::Ping);
    // Opened as doctor opens it (the default sharing).
    let mut held = fs::File::open(&p).unwrap();
    let rewrite = w.publish_at(&r, at(1));
    assert!(read(&p).is_some_and(|got| got == r || got == base()));
    let mut seen = Vec::new();
    std::io::Read::read_to_end(&mut held, &mut seen).unwrap();
    assert_eq!(
        Record::parse(&seen),
        Some(base()),
        "the open handle reads the old version whole"
    );
    drop(held);
    if rewrite.is_err() {
        // The allowed failure path: the old version stays, and the next attempt recovers.
        assert_eq!(read(&p), Some(base()));
        assert_eq!(w.publish_at(&r, at(1)).unwrap(), p);
    }
    assert_eq!(read(&p), Some(r.clone()));
    r.count_method(Method::Ping);
    assert_eq!(w.publish_at(&r, at(1)).unwrap(), p);
    assert_eq!(read(&p), Some(r));
    assert_eq!(fs::read_dir(t.runs()).unwrap().count(), 1);
}

#[test]
fn a_target_substituted_after_the_first_publication_is_refused() {
    // A junction (reparse point) in place of the published file.
    let t = TestRoot::new("record-substituted-junction");
    let mut w = Writer::new(&t.0, 5);
    let p = w.publish_at(&base(), at(1)).unwrap();
    fs::remove_file(&p).unwrap();
    let real = t.0.join("real");
    fs::create_dir_all(&real).unwrap();
    junction(&p, &real);
    assert_eq!(w.publish_at(&base(), at(1)), Err(RecordError::Link));
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    assert!(
        fs::symlink_metadata(&p).is_ok(),
        "the junction is left in place"
    );
    fs::remove_dir(&p).unwrap();

    // A regular file this writer did not publish, and a missing one, are refused as well.
    let t = TestRoot::new("record-substituted-file");
    let mut w = Writer::new(&t.0, 6);
    let p = w.publish_at(&base(), at(1)).unwrap();
    fs::write(&p, "someone else's").unwrap();
    assert_eq!(w.publish_at(&base(), at(1)), Err(RecordError::Io));
    assert_eq!(fs::read_to_string(&p).unwrap(), "someone else's");
    fs::remove_file(&p).unwrap();
    assert_eq!(w.publish_at(&base(), at(1)), Err(RecordError::Io));
    assert!(!p.exists());
}

#[test]
fn a_failure_after_the_writer_created_its_temporary_file_removes_only_that_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TestRoot::new("record-own-tmp");
    let mut w = Writer::new(&t.0, 4);
    let p = w.publish_at(&base(), at(1)).unwrap();
    let tmp = t
        .runs()
        .join(format!("{}.tmp", p.file_name().unwrap().to_str().unwrap()));
    let mut r = base();
    r.count_method(Method::Ping);
    // A reader that shares only reading: the writer creates and fills its temporary file, then the rename fails.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&p)
        .unwrap();
    assert_eq!(w.publish_at(&r, at(2)), Err(RecordError::Io));
    assert!(!tmp.exists(), "the writer's own temporary file is removed");
    drop(held);
    assert_eq!(read(&p), Some(base()), "the last good version is kept");
    assert_eq!(w.publish_at(&r, at(3)).unwrap(), p);
    assert_eq!(read(&p), Some(r));
    assert_eq!(fs::read_dir(t.runs()).unwrap().count(), 1);
}

#[test]
fn prune_keeps_the_newest_100() {
    let t = TestRoot::new("record-prune");
    let dir = t.runs();
    // Missing directory: nothing happens.
    prune(&dir);
    assert!(!dir.exists());
    fs::create_dir_all(&dir).unwrap();
    let name = |i: u64| {
        format!(
            "19700101T{:02}{:02}{:02}000Z-{i}.json",
            i / 3600,
            i / 60 % 60,
            i % 60
        )
    };
    for i in 1..=105 {
        fs::write(dir.join(name(i)), "x").unwrap();
    }
    // Temporary files of an old and of a kept name, other names, a record-named directory and a link.
    fs::write(dir.join(format!("{}.tmp", name(2))), "x").unwrap();
    fs::write(dir.join(format!("{}.tmp", name(105))), "x").unwrap();
    let others = [
        "notes.txt",
        "20700101T000000000Z-1.json.bak",
        "X20700101T000000000Z-1.json",
    ];
    for other in others {
        fs::write(dir.join(other), "x").unwrap();
    }
    let elsewhere = t.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("keep.txt"), "x").unwrap();
    let linked = dir.join("19690101T000000000Z-1.json");
    junction(&linked, &elsewhere);
    let sub = dir.join("19680101T000000000Z-1.json");
    fs::create_dir(&sub).unwrap();

    prune(&dir);
    let left: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    // The 100 newest names (6..=105) and the newest name's temporary file remain; 1..=5 and the tmp of 2 are gone.
    for i in 1..=105 {
        assert_eq!(left.contains(&name(i)), i > 5, "{i}");
    }
    assert!(!left.contains(&format!("{}.tmp", name(2))));
    assert!(left.contains(&format!("{}.tmp", name(105))));
    for other in others {
        assert!(left.contains(&other.to_owned()), "{other}");
    }
    assert!(linked.exists() && sub.exists() && elsewhere.join("keep.txt").exists());
    // A second sweep changes nothing.
    prune(&dir);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), left.len());
    // A records path that is a link is not entered.
    let other = t.0.join("other-root");
    fs::create_dir_all(&other).unwrap();
    for i in 1..=101 {
        fs::write(other.join(name(i)), "x").unwrap();
    }
    let via = t.0.join("via");
    junction(&via, &other);
    prune(&via);
    assert_eq!(fs::read_dir(&other).unwrap().count(), 101);
    fs::remove_dir(&linked).unwrap();
    fs::remove_dir(&via).unwrap();
}

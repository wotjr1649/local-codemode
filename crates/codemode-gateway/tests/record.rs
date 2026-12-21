//! AC-3 record rows (R11): closed values, version validation, size cap, no raw strings, write failure.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codemode_gateway::record::{
    Code, CodeCounts, HostCategory, JobResult, Method, MethodCounts, Record, RecordError, Revision,
    WRITE_FAILED_LINE, Writer, client_version, failure_line, file_name, parse_file_name, read,
    records_dir, valid_version, write_at,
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

/// `r` as a reader returns it after a first publication at `secs`: the same record with its time.
fn timed(r: &Record, secs: u64) -> Record {
    let mut r = r.clone();
    r.time = Some(format!(
        "1970-01-01T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    ));
    r
}

fn untimed(r: Option<Record>) -> Option<Record> {
    r.map(|mut r| {
        r.time = None;
        r
    })
}

/// The names in the records directory, sorted.
fn names(t: &TestRoot) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(t.runs())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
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
    assert_eq!(p, t.runs().join("cc-g-G.json"));
    assert_eq!(names(&t), ["cc-g-G.json"], "no temporary file is left");
    let published = Record {
        time: Some("2001-09-09T01:46:40Z".into()),
        ..r.clone()
    };
    assert_eq!(read(&p), Some(published));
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
        "time",
    ];
    want.sort_unstable();
    assert_eq!(got, want);
    assert_eq!(v["methods"]["tools/call"], 2);
    assert_eq!(v["methods"]["other"], 1);
    assert_eq!(v["codes"]["Timeout"], 1);
    assert_eq!(v["late_replies"], 1);
    assert_eq!(v["unexpressible_tools"], 3);
    assert_eq!(v["time"], "2001-09-09T01:46:40Z");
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
    assert_eq!(p, t.runs().join("cc-g-G.json"));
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
    assert_eq!(read(&p), Some(timed(&r, 1)));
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
    // A real leap day and the last second of a day are exact forms too.
    for time in [
        "2024-02-29T23:59:59Z",
        "2000-02-29T00:00:00Z",
        "9999-12-31T23:59:59Z",
    ] {
        assert!(
            parse(&good.replace("1970-01-01T00:00:01Z", time)).is_some(),
            "{time}"
        );
    }
    for time in ["1900-02-29T00:00:00Z", "2023-02-29T00:00:00Z"] {
        assert!(
            parse(&good.replace("1970-01-01T00:00:01Z", time)).is_none(),
            "{time}"
        );
    }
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
        good.replace(",\"time\":\"1970-01-01T00:00:01Z\"", ""),
        good.replace("\"time\":\"1970-01-01T00:00:01Z\"", "\"time\":1"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01T00:00:01.000Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01 00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01T00:00:01+00:00"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01t00:00:01z"),
        good.replace("1970-01-01T00:00:01Z", "19700101T000001Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-13-01T00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-00-01T00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-02-29T00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-04-31T00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-00T00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01T24:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01T00:60:01Z"),
        good.replace("1970-01-01T00:00:01Z", "1970-01-01T00:00:60Z"),
        good.replace("1970-01-01T00:00:01Z", "+970-01-01T00:00:01Z"),
        good.replace("1970-01-01T00:00:01Z", ""),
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

    // A directory at the target name is refused, and nothing is left beside it.
    let t = TestRoot::new("record-fail-directory");
    fs::create_dir_all(t.runs().join("cc-g-G.json")).unwrap();
    assert_eq!(write_at(&t.0, &base(), at(1), 1), Err(RecordError::Io));
    assert_eq!(names(&t), ["cc-g-G.json"]);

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
fn writer_rewrites_the_file_keeps_its_first_time_and_ignores_foreign_temporary_files() {
    let t = TestRoot::new("record-versions");
    let mut w = Writer::new(&t.0, 9);
    let first = w.publish_at(&base(), at(1)).unwrap();
    let mut r = base();
    r.count_method(Method::Ping);
    // The file is named by label and mode, and its time stays the first publication's.
    assert_eq!(w.publish_at(&r, at(2)).unwrap(), first);
    assert_eq!(first, t.runs().join("cc-g-G.json"));
    assert_eq!(read(&first), Some(timed(&r, 1)));

    // Temporary files of other writers, even of this writer's own pid and the old fixed name, block nothing and are
    // left alone.
    let foreign = [
        "cc-g-G.json.tmp",
        "cc-g-G.json.9-0000000000000000.tmp",
        "cc-g-G.json.8-ffffffffffffffff.tmp",
    ];
    for name in foreign {
        fs::write(t.runs().join(name), "not ours").unwrap();
    }
    let mut newer = r.clone();
    for _ in 0..3 {
        newer.count_method(Method::ToolsCall);
        assert_eq!(w.publish_at(&newer, at(3)).unwrap(), first);
        assert_eq!(read(&first), Some(timed(&newer, 1)));
    }
    for name in foreign {
        assert_eq!(fs::read_to_string(t.runs().join(name)).unwrap(), "not ours");
    }
    assert_eq!(names(&t).len(), 1 + foreign.len());

    // The failure line is handed out once per process.
    assert_eq!(failure_line(), Some(WRITE_FAILED_LINE));
    assert_eq!(failure_line(), None);
}

#[test]
fn a_failed_first_attempt_does_not_fix_the_time() {
    let t = TestRoot::new("record-first-success-time");
    // The attempt at t=1 is blocked by a directory at the target name.
    let target = t.runs().join("cc-g-G.json");
    fs::create_dir_all(&target).unwrap();
    let mut w = Writer::new(&t.0, 1);
    assert_eq!(w.publish_at(&base(), at(1)), Err(RecordError::Io));
    fs::remove_dir(&target).unwrap();
    // The first success at t=3 fixes the time, a rewrite at t=4 keeps it.
    assert_eq!(w.publish_at(&base(), at(3)).unwrap(), target);
    assert_eq!(read(&target), Some(timed(&base(), 3)));
    let mut r = base();
    r.count_method(Method::Ping);
    w.publish_at(&r, at(4)).unwrap();
    assert_eq!(read(&target), Some(timed(&r, 3)));
}

#[test]
fn the_newest_write_of_a_label_and_mode_wins_whoever_wrote_before() {
    let t = TestRoot::new("record-newest-write");
    let p = Writer::new(&t.0, 1).publish_at(&base(), at(1000)).unwrap();
    // Another process of the same label and mode replaces the regular file and brings its own time.
    let mut r = base();
    r.count_method(Method::Ping);
    assert_eq!(Writer::new(&t.0, 2).publish_at(&r, at(2000)).unwrap(), p);
    assert_eq!(read(&p), Some(timed(&r, 2000)));
    // Any regular file at the target is replaced, a record or not.
    fs::write(&p, "someone else's").unwrap();
    assert_eq!(
        Writer::new(&t.0, 3).publish_at(&base(), at(3000)).unwrap(),
        p
    );
    assert_eq!(read(&p), Some(timed(&base(), 3000)));
    // Another label or mode is another file.
    let mut h = base();
    h.mode = Mode::H;
    let other = Writer::new(&t.0, 1).publish_at(&h, at(1)).unwrap();
    assert_eq!(other, t.runs().join("cc-g-H.json"));
    assert_eq!(names(&t), ["cc-g-G.json", "cc-g-H.json"]);
}

#[test]
fn concurrent_writers_of_one_file_leave_one_valid_record_and_no_temporary_file() {
    let t = TestRoot::new("record-concurrent-writers");
    let root = t.0.clone();
    let threads: Vec<_> = (1..=4_u32)
        .map(|pid| {
            let root = root.clone();
            std::thread::spawn(move || {
                let mut w = Writer::new(&root, pid);
                let mut r = base();
                let mut ok = 0;
                // A rename that meets another writer's replacement may fail; the next version is attempted again.
                for _ in 0..200 {
                    r.count_method(Method::Ping);
                    if w.publish_at(&r, at(u64::from(pid))).is_ok() {
                        ok += 1;
                    }
                    if ok == 20 {
                        break;
                    }
                }
                ok
            })
        })
        .collect();
    for thread in threads {
        assert!(thread.join().unwrap() > 0, "a writer never published");
    }
    assert_eq!(names(&t), ["cc-g-G.json"]);
    let got = read(&t.runs().join("cc-g-G.json")).unwrap();
    assert!((1..=4).any(|pid| got.time == timed(&base(), pid).time));
}

#[test]
fn file_names_follow_label_and_mode() {
    assert_eq!(file_name("claude-code", Mode::H), "claude-code-H.json");
    assert_eq!(file_name("default", Mode::G), "default-G.json");
    for (name, want) in [
        ("claude-code-H.json", Some(("claude-code", Mode::H))),
        ("codex-G.json", Some(("codex", Mode::G))),
        ("default-G.json", Some(("default", Mode::G))),
        ("cc-g-G.json", Some(("cc-g", Mode::G))),
        ("codex-X.json", None),
        ("codex-g.json", None),
        ("codex.json", None),
        ("-G.json", None),
        ("Codex-G.json", None),
        ("codex-G.json.tmp", None),
        ("codex-G.json.1-00000000000000aa.tmp", None),
        ("codex-G.json.bak", None),
        ("20260101T000000000Z-5.json", None),
        ("codex-G", None),
    ] {
        assert_eq!(parse_file_name(name), want, "{name}");
    }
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
    assert!(untimed(read(&p)).is_some_and(|got| got == r || got == base()));
    let mut seen = Vec::new();
    std::io::Read::read_to_end(&mut held, &mut seen).unwrap();
    assert_eq!(
        untimed(Record::parse(&seen)),
        Some(base()),
        "the open handle reads the old version whole"
    );
    drop(held);
    if rewrite.is_err() {
        // The allowed failure path: the old version stays, and the next attempt recovers.
        assert_eq!(read(&p), Some(timed(&base(), 1)));
        assert_eq!(w.publish_at(&r, at(1)).unwrap(), p);
    }
    assert_eq!(read(&p), Some(timed(&r, 1)));
    r.count_method(Method::Ping);
    assert_eq!(w.publish_at(&r, at(1)).unwrap(), p);
    assert_eq!(read(&p), Some(timed(&r, 1)));
    assert_eq!(names(&t).len(), 1);
}

#[test]
fn a_link_or_directory_target_is_refused_and_a_removed_one_is_recreated() {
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

    // A missing target is created again; a directory is refused and left alone.
    let t = TestRoot::new("record-substituted-file");
    let mut w = Writer::new(&t.0, 6);
    let p = w.publish_at(&base(), at(1)).unwrap();
    fs::remove_file(&p).unwrap();
    assert_eq!(w.publish_at(&base(), at(2)).unwrap(), p);
    assert_eq!(read(&p), Some(timed(&base(), 1)));
    fs::remove_file(&p).unwrap();
    fs::create_dir(&p).unwrap();
    assert_eq!(w.publish_at(&base(), at(3)), Err(RecordError::Io));
    assert!(p.is_dir() && fs::read_dir(&p).unwrap().count() == 0);
    assert_eq!(names(&t), ["cc-g-G.json"]);
}

#[test]
fn a_failure_after_the_writer_created_its_temporary_file_removes_only_that_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TestRoot::new("record-own-tmp");
    let mut w = Writer::new(&t.0, 4);
    let p = w.publish_at(&base(), at(1)).unwrap();
    let mut r = base();
    r.count_method(Method::Ping);
    // A reader that shares only reading: the writer creates and fills its temporary file, then the rename fails.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&p)
        .unwrap();
    fs::write(
        t.runs().join("cc-g-G.json.1-0000000000000001.tmp"),
        "foreign",
    )
    .unwrap();
    assert_eq!(w.publish_at(&r, at(2)), Err(RecordError::Io));
    assert_eq!(
        names(&t),
        ["cc-g-G.json", "cc-g-G.json.1-0000000000000001.tmp"],
        "only the writer's own temporary file is removed"
    );
    fs::remove_file(t.runs().join("cc-g-G.json.1-0000000000000001.tmp")).unwrap();
    drop(held);
    assert_eq!(
        read(&p),
        Some(timed(&base(), 1)),
        "the last good version is kept"
    );
    assert_eq!(w.publish_at(&r, at(3)).unwrap(), p);
    assert_eq!(read(&p), Some(timed(&r, 1)));
    assert_eq!(names(&t).len(), 1);
}

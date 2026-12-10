//! AC-3 record rows (R11): closed values, version validation, size cap, no raw strings, write failure.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use codemode_gateway::record::{
    Code, CodeCounts, HostCategory, JobResult, Method, MethodCounts, Record, RecordError, Revision,
    WRITE_FAILED_LINE, client_version, read, runs_dir, valid_version, write_at,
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
        fs::create_dir_all(p.join(".local")).unwrap();
        TestRoot(p)
    }
    fn runs(&self) -> PathBuf {
        runs_dir(&self.0)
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
    for other in ["2025-06-18", "", "none", "SYNTH-CANARY-RPC"] {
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
fn canaries_and_raw_client_strings_never_reach_the_file() {
    let t = TestRoot::new("record-canary");
    let mut r = base();
    r.set_client(Some("fake-client-ZZ"), Some("9 SYNTH-CANARY-RPC"));
    r.count_method(Method::from_name("SYNTH-CANARY-RPC/method"));
    r.host_revision = Revision::from_negotiated("SYNTH-CANARY-RPC");
    let p = write_at(&t.0, &r, at(5), 1).unwrap();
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
    let p = write_at(&t.0, &r, at(1), u32::MAX).unwrap();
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
fn write_failures_return_an_error_and_leave_nothing() {
    // .local/runs is a regular file.
    let t = TestRoot::new("record-fail-file");
    fs::write(t.0.join(".local").join("runs"), "x").unwrap();
    assert_eq!(write_at(&t.0, &base(), at(1), 1), Err(RecordError::Io));

    // .local/runs is a junction (reparse point): refused, and nothing is written through it.
    let t = TestRoot::new("record-fail-junction");
    let real = t.0.join("real");
    fs::create_dir_all(&real).unwrap();
    junction(&t.0.join(".local").join("runs"), &real);
    assert_eq!(write_at(&t.0, &base(), at(1), 1), Err(RecordError::Link));
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    fs::remove_dir(t.0.join(".local").join("runs")).unwrap();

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

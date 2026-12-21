//! Installer rows on test roots under `target\test-roots`: injected `LA` and `S`, a fake release edge and real
//! directory holds. No network, no real install or state, no child process except `mklink` for a junction row.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use codemode_sandbox::windows::{hex, hold_dir, sha256};

use super::args::{Command, Request, parse};
use super::manifest::{EXES, asset_url, parse_release_json, parse_sums};
use super::{Child, Machine, Release, Roots, Stop, Target, VERIFY, env, run, sweep};

mod children;

struct TestRoot {
    path: PathBuf,
    roots: Roots,
}

impl TestRoot {
    fn new(case: &str) -> Self {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-roots");
        fs::create_dir_all(&base).unwrap();
        let path = super::files::canonical(&base)
            .unwrap()
            .join(format!("cli-install-{case}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let roots = Roots {
            la: path.join("la").join("local-codemode"),
            state: path.join("home").join(".local-codemode"),
        };
        Self { path, roots }
    }

    fn la(&self, rel: &str) -> PathBuf {
        self.roots.la.join(rel)
    }

    /// Every path below `LA` and `S` with its bytes (None for a directory).
    fn tree(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        for root in [&self.roots.la, &self.roots.state] {
            walk(root, &self.path, &mut out);
        }
        out
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn walk(path: &Path, base: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    let rel = path
        .strip_prefix(base)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    if meta.is_dir() {
        out.insert(rel, None);
        for item in fs::read_dir(path).unwrap() {
            walk(&item.unwrap().path(), base, out);
        }
    } else {
        out.insert(rel, Some(fs::read(path).unwrap_or_default()));
    }
}

fn bytes_of(version: &str, name: &str) -> Vec<u8> {
    format!("{name} {version}").into_bytes()
}

fn sha(bytes: &[u8]) -> String {
    hex(&sha256(bytes).unwrap())
}

/// The plugin `release.json` of a version, url form, with the fake bytes' hashes.
fn release_json(version: &str) -> String {
    let entries: Vec<String> = EXES
        .iter()
        .map(|n| {
            format!(
                r#""{n}":{{"url":"{}","sha256":"{}"}}"#,
                asset_url(version, n),
                sha(&bytes_of(version, n))
            )
        })
        .collect();
    format!(
        r#"{{"version":"{version}","assets":{{{}}}}}"#,
        entries.join(",")
    )
}

fn sums(version: &str) -> Vec<u8> {
    EXES.iter()
        .map(|n| format!("{} *{n}\n", sha(&bytes_of(version, n))))
        .collect::<String>()
        .into_bytes()
}

const READY: &str = r#"{"version":"0.3.0","osCheck":{"precheck":null,"probe":"ready","hint":null},"verdict":"Ready"}"#;

struct FakeRelease {
    /// Overrides of the fetched bytes by name.
    tamper: BTreeMap<&'static str, Vec<u8>>,
    provenance: Result<(), Stop>,
    doctor: Child,
    setup: Child,
    calls: Vec<&'static str>,
}

impl Default for FakeRelease {
    fn default() -> Self {
        Self {
            tamper: BTreeMap::new(),
            provenance: Ok(()),
            doctor: Child {
                out: READY.as_bytes().to_vec(),
                ..Child::default()
            },
            setup: Child::default(),
            calls: Vec::new(),
        }
    }
}

impl Release for FakeRelease {
    fn sums(&mut self, version: Option<&str>) -> Result<(String, Vec<u8>), Stop> {
        self.calls.push("sums");
        let version = version.unwrap_or("0.3.0").to_owned();
        let bytes = sums(&version);
        Ok((version, bytes))
    }
    fn fetch(&mut self, target: &Target, dir: &Path) -> Result<(), Stop> {
        self.calls.push("fetch");
        for name in EXES {
            let bytes = self.tamper.get(name).cloned();
            fs::write(
                dir.join(name),
                bytes.unwrap_or_else(|| bytes_of(&target.version, name)),
            )
            .unwrap();
        }
        Ok(())
    }
    fn provenance(&mut self, files: &[PathBuf], _: &mut impl Machine) -> Result<(), Stop> {
        self.calls.push("provenance");
        assert!(files.iter().all(|f| f.is_file()));
        self.provenance.clone()
    }
    fn staged_doctor(&mut self, core: &Path) -> Result<Child, Stop> {
        self.calls.push("doctor");
        assert!(core.ends_with(r"bin\codemode.exe") && core.is_file());
        Ok(self.doctor.clone())
    }
    fn setup(&mut self, gateway: &Path) -> Result<Child, Stop> {
        self.calls.push("setup");
        assert!(gateway.is_file());
        Ok(self.setup.clone())
    }
}

struct FakeMachine {
    own_image: Option<PathBuf>,
    now: SystemTime,
    answer: bool,
    out: Vec<String>,
    err: Vec<String>,
}

impl Default for FakeMachine {
    fn default() -> Self {
        Self {
            own_image: None,
            now: SystemTime::now(),
            answer: false,
            out: Vec::new(),
            err: Vec::new(),
        }
    }
}

impl Machine for FakeMachine {
    fn own_image(&self) -> Option<PathBuf> {
        self.own_image.clone()
    }
    fn now(&self) -> SystemTime {
        self.now
    }
    fn precheck(&mut self) -> Result<(), Stop> {
        Ok(())
    }
    fn confirm(&mut self, _: &str) -> bool {
        self.answer
    }
    fn say(&mut self, line: &str) {
        self.out.push(line.to_owned());
    }
    fn warn(&mut self, line: &str) {
        self.err.push(line.to_owned());
    }
}

fn install_cmd(words: &[&str]) -> Command {
    parse(words).unwrap()
}

/// `codemode install --release-json <file>` of a version on the test root.
fn install(t: &TestRoot, version: &str, m: &mut FakeMachine, r: &mut FakeRelease) -> u8 {
    let file = t.path.join(format!("release-{version}.json"));
    fs::write(&file, release_json(version)).unwrap();
    let file = file.to_str().unwrap().to_owned();
    run(
        &install_cmd(&["install", "--release-json", &file]),
        &t.roots,
        m,
        r,
    )
}

/// A placed version directory with the fake bytes.
fn place(t: &TestRoot, version: &str) -> PathBuf {
    let dir = t.la(&format!(r"bin\{version}"));
    fs::create_dir_all(&dir).unwrap();
    for name in EXES {
        fs::write(dir.join(name), bytes_of(version, name)).unwrap();
    }
    dir
}

fn pointer(t: &TestRoot) -> Option<Vec<u8>> {
    fs::read(t.la(r"bin\current")).ok()
}

fn junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn command_forms() {
    let install = |r: Request| Some(Command::Install(r));
    assert_eq!(parse(&["install"]), install(Request::default()));
    assert_eq!(
        parse(&["install", "--no-provenance", "--version", "v0.3.0"]),
        install(Request {
            version: Some("0.3.0".into()),
            no_provenance: true,
            ..Request::default()
        })
    );
    assert_eq!(
        parse(&["install", "--release-json", r"C:\r.json"]),
        install(Request {
            release_json: Some(r"C:\r.json".into()),
            ..Request::default()
        })
    );
    assert_eq!(
        parse(&["update"]),
        install(Request {
            update: true,
            ..Request::default()
        })
    );
    for (words, purge, yes) in [
        (&["uninstall"][..], false, false),
        (&["uninstall", "--purge"], true, false),
        (&["uninstall", "--purge", "--yes"], true, true),
        (&["uninstall", "--yes", "--purge"], true, true),
    ] {
        assert_eq!(parse(words), Some(Command::Uninstall { purge, yes }));
    }
    for bad in [
        &["install", "--version", "0.3.0"][..],
        &["install", "--version", "v0.3"],
        &["install", "--version"],
        &["install", "--version", "v0.3.0", "--release-json", "x"],
        &["install", "--release-json", "x", "--version", "v0.3.0"],
        &["install", "--no-provenance", "--no-provenance"],
        &["install", "--purge"],
        &["update", "--no-provenance"],
        &["uninstall", "--yes"],
        &["uninstall", "--purge", "--purge"],
        &["uninstall", "x"],
        &["installs"],
        &[],
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
    let code = super::main(&["install", "--bogus"]);
    assert_eq!(code, std::process::ExitCode::from(2));
}

#[test]
fn local_app_data_rows() {
    let known = Path::new(r"C:\Users\u\AppData\Local");
    for good in [
        r"C:\Users\u\AppData\Local",
        r"c:\users\U\appdata\local\",
        r"C:/Users/u/AppData/Local",
        r"C:\Users\u\AppData\Local\.",
        r"C:\Users\u\AppData\x\..\Local",
    ] {
        assert_eq!(env::check(Some(good.as_ref()), known), Ok(()), "{good}");
    }
    for bad in [
        Some(r"C:\Users\u\AppData\Roaming"),
        Some(r"D:\Users\u\AppData\Local"),
        Some(r"AppData\Local"),
        Some(""),
        None,
    ] {
        let stop = env::check(bad.map(AsRef::as_ref), known).unwrap_err();
        assert_eq!(
            (stop.code, stop.id),
            (3, "local_app_data_mismatch"),
            "{bad:?}"
        );
        assert!(!stop.line().contains('\n') && stop.line().contains("Known Folder"));
    }
}

/// The doctor member on a test root: the closed item and the counts, read only.
#[test]
fn doctor_reports_the_check_and_the_counts() {
    let t = TestRoot::new("doctor");
    let known = t.roots.la.parent().unwrap();
    fs::create_dir_all(&t.roots.la).unwrap();
    // The image directory of an installed build; it need not exist for the placement check.
    let installed = t.la(r"bin\0.3.0");
    let json = |env: Option<&str>, known: Option<&Path>| {
        String::from_utf8(
            env::doctor_json_of(
                env.map(AsRef::as_ref),
                known,
                Some(&installed),
                super::sweep::counts,
            )
            .to_bytes()
            .unwrap(),
        )
        .unwrap()
    };
    let here = known.to_str().unwrap();
    assert_eq!(
        json(Some(here), Some(known)),
        r#"{"localAppData":"match","keptVersions":0,"leftovers":0}"#
    );
    assert_eq!(
        json(None, Some(known)),
        r#"{"localAppData":"mismatch","keptVersions":0,"leftovers":0}"#
    );
    assert_eq!(
        json(Some(here), None),
        r#"{"localAppData":"unreadable","keptVersions":null,"leftovers":null}"#
    );
    place(&t, "0.3.0");
    place(&t, "0.2.9");
    fs::write(t.la(r"bin\current"), b"0.3.0").unwrap();
    fs::create_dir_all(t.la(r"staging\hook-x")).unwrap();
    fs::write(t.la("codemode-uninstall-5.exe"), b"").unwrap();
    let before = t.tree();
    assert_eq!(
        json(Some(here), Some(known)),
        r#"{"localAppData":"match","keptVersions":1,"leftovers":2}"#
    );
    assert_eq!(t.tree(), before);

    // An image outside LA\bin\<V> (a disposable or test copy, or a staged one) never reads the install's inventory,
    // whatever the environment says; the environment check is still reported.
    let disposable = t.path.join(r"disposable\bin");
    fs::create_dir_all(&disposable).unwrap();
    for image in [
        Some(disposable.as_path()),
        Some(t.la(r"staging\hook-x").as_path()),
        Some(t.roots.la.as_path()),
        None,
    ] {
        for env in [Some(here), Some(disposable.to_str().unwrap()), None] {
            let report = env::doctor_json_of(env.map(AsRef::as_ref), Some(known), image, |_| {
                panic!("the inventory of the install was read")
            });
            let text = String::from_utf8(report.to_bytes().unwrap()).unwrap();
            assert!(
                text.ends_with(r#","keptVersions":null,"leftovers":null}"#),
                "{text}"
            );
        }
    }
    assert_eq!(t.tree(), before);
}

#[test]
fn an_uninstaller_name_on_a_directory_is_kept_by_sweep_and_purge() {
    let t = TestRoot::new("uninstaller-dir");
    place(&t, "0.3.0");
    fs::write(t.la(r"bin\current"), b"0.3.0").unwrap();
    let dir = t.la("codemode-uninstall-123.exe");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("keep.txt"), b"mine").unwrap();
    fs::write(t.la("codemode-uninstall-5.exe"), b"").unwrap();
    let mut m = FakeMachine::default();
    let lines = sweep::run(&t.roots.la, &mut m);
    assert!(
        lines.contains(&"sweep: kept codemode-uninstall-123.exe (not a regular file)".to_owned()),
        "{lines:?}"
    );
    assert!(lines.contains(&"sweep: removed codemode-uninstall-5.exe".to_owned()));
    assert_eq!(fs::read(dir.join("keep.txt")).unwrap(), b"mine");
    let yes = install_cmd(&["uninstall", "--purge", "--yes"]);
    let mut m = FakeMachine::default();
    assert_eq!(
        run(&yes, &t.roots, &mut m, &mut FakeRelease::default()),
        0,
        "{:?}",
        m.err
    );
    assert_eq!(fs::read(dir.join("keep.txt")).unwrap(), b"mine");
    assert!(
        m.out.contains(
            &"kept codemode-uninstall-123.exe (not created by the installer, or a link)".to_owned()
        ),
        "{:?}",
        m.out
    );
    assert!(!t.la("bin").exists());
}

#[test]
fn a_purge_that_cannot_remove_state_is_incomplete() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TestRoot::new("purge-held");
    fs::create_dir_all(&t.roots.state).unwrap();
    let settings = t.roots.state.join("settings.json");
    fs::write(&settings, b"{\"servers\":[]}").unwrap();
    let outside = t.path.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("x.txt"), b"x").unwrap();
    junction(&t.roots.state.join("link"), &outside);
    // Held without delete sharing: its removal fails.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&settings)
        .unwrap();
    let yes = install_cmd(&["uninstall", "--purge", "--yes"]);
    let mut m = FakeMachine::default();
    assert_eq!(run(&yes, &t.roots, &mut m, &mut FakeRelease::default()), 1);
    drop(held);
    assert!(
        m.err.contains(&"codemode: purge_incomplete".to_owned()),
        "{:?}",
        m.err
    );
    assert!(
        m.out
            .contains(&r"could not remove .local-codemode\settings.json".to_owned()),
        "{:?}",
        m.out
    );
    assert!(m.out.contains(
        &r"kept .local-codemode\link (not created by the installer, or a link)".to_owned()
    ));
    assert!(!m.out.iter().any(|l| l.contains("purged")));
    assert_eq!(fs::read(&settings).unwrap(), b"{\"servers\":[]}");
    assert_eq!(fs::read(outside.join("x.txt")).unwrap(), b"x");
    fs::remove_dir(t.roots.state.join("link")).unwrap();
}

#[test]
fn release_json_rows() {
    let good = release_json("0.3.0");
    let target = parse_release_json(good.as_bytes()).unwrap();
    assert_eq!(target.version, "0.3.0");
    assert_eq!(
        target.assets.iter().map(|a| a.name).collect::<Vec<_>>(),
        EXES
    );
    let path_form = r#"{"version":"0.3.0","assets":{"codemode-gateway.exe":{"path":"C:\\s\\codemode-gateway.exe","sha256":"HASH"},"codemode.exe":{"path":"C:\\s\\codemode.exe","sha256":"HASH"},"codemode-worker.exe":{"sha256":"HASH","path":"C:\\S\\codemode-worker.exe"}}}"#
        .replace("HASH", &"a".repeat(64));
    assert!(parse_release_json(path_form.as_bytes()).is_ok());
    let a64 = "a".repeat(64);
    let bad = [
        good.replace("0.3.0\",\"assets", "0.3\",\"assets"),
        good.replace(r#""version":"0.3.0","#, r#""version":"0.3.0","extra":1,"#),
        good.replace("codemode-worker.exe\":{", "install.ps1\":{"),
        good.replace("/v0.3.0/codemode.exe", "/v0.2.0/codemode.exe"),
        good.replace("https://github.com", "http://github.com"),
        good.replace(
            &sha(&bytes_of("0.3.0", "codemode.exe")),
            &a64.to_uppercase(),
        ),
        good.replace(&sha(&bytes_of("0.3.0", "codemode.exe")), &"a".repeat(63)),
        good.replace(r#""sha256""#, r#""sha256","x":1,"y""#),
        path_form.replace(r#"C:\\S\\codemode-worker"#, r#"C:\\t\\codemode-worker"#),
        path_form.replace(r#"C:\\s\\codemode.exe"#, r#"s\\codemode.exe"#),
        path_form.replacen(
            r#""path":"C:\\s\\codemode-gateway.exe""#,
            &format!(r#""url":"{}""#, asset_url("0.3.0", "codemode-gateway.exe")),
            1,
        ),
        format!("{good}{good}"),
        good.replace(r#"{"version""#, r#"{"version":"0.3.0","version""#),
    ];
    for (i, text) in bad.iter().enumerate() {
        let stop = parse_release_json(text.as_bytes()).unwrap_err();
        assert_eq!(
            (stop.code, stop.id),
            (VERIFY, "release_json_invalid"),
            "row {i}"
        );
    }
}

#[test]
fn sums_rows() {
    let good = sums("0.3.0");
    let hashes = parse_sums(&good).unwrap();
    assert_eq!(hashes[1], sha(&bytes_of("0.3.0", "codemode.exe")));
    let text = String::from_utf8(good.clone()).unwrap();
    assert!(parse_sums(text.replace('\n', "\r\n").as_bytes()).is_ok());
    assert!(parse_sums(text.trim_end().as_bytes()).is_ok());
    let line = text.lines().next().unwrap().to_owned();
    for (bytes, part) in [
        (Vec::new(), "empty"),
        (format!("{text}\u{e9}").into_bytes(), "characters"),
        (format!("{text}\0").into_bytes(), "characters"),
        (format!("{text}{line}\n").into_bytes(), "duplicate line"),
        (
            format!("{text}{} *install.ps1\n", "a".repeat(64)).into_bytes(),
            "extra line",
        ),
        (
            text.lines()
                .skip(1)
                .map(|l| format!("{l}\n"))
                .collect::<String>()
                .into_bytes(),
            "missing line",
        ),
        (text.replacen(" *", "  ", 1).into_bytes(), "line"),
        (text.to_uppercase().into_bytes(), "line"),
        (format!("{text}\n").into_bytes(), "line"),
        (format!(" {text}").into_bytes(), "line"),
    ] {
        let stop = parse_sums(&bytes).unwrap_err();
        assert_eq!(
            (stop.code, stop.id, stop.detail.as_str()),
            (VERIFY, "sums_malformed", part)
        );
    }
}

#[test]
fn a_fresh_install_places_the_version_and_points_to_it() {
    let t = TestRoot::new("fresh");
    fs::create_dir_all(&t.roots.state).unwrap();
    fs::write(t.roots.state.join("settings.json"), b"{\"mine\":1}").unwrap();
    let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
    assert_eq!(install(&t, "0.3.0", &mut m, &mut r), 0, "{:?}", m.err);
    // The hashes pinned by --release-json are the anchor: gh is not run.
    assert_eq!(r.calls, ["fetch", "doctor", "setup"]);
    assert!(
        m.out
            .iter()
            .any(|l| l.starts_with("provenance: the hashes pinned"))
    );
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.0"[..]));
    let mut bin = super::files::names(&t.la("bin")).unwrap();
    bin.sort();
    assert_eq!(bin, ["0.3.0", "current"]);
    assert_eq!(super::files::names(&t.la(r"bin\0.3.0")).unwrap().len(), 3);
    assert_eq!(
        fs::read(t.la(r"bin\0.3.0\codemode.exe")).unwrap(),
        bytes_of("0.3.0", "codemode.exe")
    );
    assert!(!t.la(r"staging\0.3.0").exists());
    assert_eq!(
        fs::read(t.roots.state.join("settings.json")).unwrap(),
        b"{\"mine\":1}"
    );
    assert!(m.out.iter().any(|l| l == "local-codemode 0.3.0 installed"));

    // The same version again: setup (idempotent), the pointer step and the sweep run; nothing is fetched.
    let mut r = FakeRelease::default();
    fs::write(t.la(r"bin\current"), b"0.2.9").unwrap();
    assert_eq!(install(&t, "0.3.0", &mut m, &mut r), 0);
    assert_eq!(r.calls, ["setup"]);
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.0"[..]));

    // A second version beside it; the first is swept once no serving process holds it.
    let mut r = FakeRelease::default();
    let hold = hold_dir(&t.la(r"bin\0.3.0")).unwrap();
    assert_eq!(install(&t, "0.3.1", &mut m, &mut r), 0);
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.1"[..]));
    assert!(
        t.la(r"bin\0.3.0").is_dir(),
        "a running Gateway keeps its version"
    );
    assert!(m.out.iter().any(|l| l == r"sweep: kept bin\0.3.0 (in use)"));
    drop(hold);
    let mut r = FakeRelease::default();
    assert_eq!(install(&t, "0.3.1", &mut m, &mut r), 0);
    assert!(!t.la(r"bin\0.3.0").exists());
    assert!(m.out.iter().any(|l| l == r"sweep: removed bin\0.3.0"));
}

#[test]
fn failures_before_the_pointer_keep_the_previous_one() {
    type Spoil = fn(&mut FakeRelease);
    let rows: [(Spoil, u8, &str); 8] = [
        (
            |r| {
                r.tamper.insert("codemode.exe", b"other".to_vec());
            },
            5,
            "hash_mismatch",
        ),
        (
            |r| {
                r.tamper.insert("codemode.exe", vec![0; 64 << 20 | 1]);
            },
            5,
            "oversize",
        ),
        (
            |r| r.provenance = Err(Stop::new(5, "provenance_failed", "codemode.exe")),
            5,
            "provenance_failed",
        ),
        (
            |r| {
                r.doctor.out =
                    br#"{"osCheck":{"precheck":"os_too_old","probe":"skipped","hint":null}}"#
                        .to_vec()
            },
            3,
            "os_refused",
        ),
        (
            |r| {
                r.doctor.out = br#"{"osCheck":{"precheck":null,"probe":"MissingCapability","hint":"install_latest_cumulative_update"}}"#.to_vec()
            },
            3,
            "os_refused",
        ),
        (
            |r| {
                r.doctor.out =
                    br#"{"osCheck":{"precheck":null,"probe":"Other","hint":null}}"#.to_vec()
            },
            3,
            "core_not_runnable",
        ),
        (|r| r.setup.exit = 4, 4, "setup_failed"),
        (|r| r.setup.exit = 9, 1, "setup_failed"),
    ];
    for (i, (spoil, code, id)) in rows.into_iter().enumerate() {
        let t = TestRoot::new(&format!("fail-{i}"));
        place(&t, "0.2.9");
        fs::write(t.la(r"bin\current"), b"0.2.9").unwrap();
        let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
        spoil(&mut r);
        // Provenance runs only on the release path, so that row installs by version.
        let got = if id == "provenance_failed" {
            let by_version = install_cmd(&["install", "--version", "v0.3.0"]);
            run(&by_version, &t.roots, &mut m, &mut r)
        } else {
            install(&t, "0.3.0", &mut m, &mut r)
        };
        assert_eq!(got, code, "row {i}: {:?}", m.err);
        assert!(
            m.err
                .last()
                .unwrap()
                .starts_with(&format!("codemode: {id}")),
            "row {i}: {:?}",
            m.err
        );
        assert_eq!(pointer(&t).as_deref(), Some(&b"0.2.9"[..]), "row {i}");
        let mut bin = super::files::names(&t.la("bin")).unwrap();
        bin.sort();
        assert_eq!(bin, ["0.2.9", "current"], "row {i}");
        assert!(
            super::files::names(&t.la("staging")).unwrap().is_empty(),
            "row {i}"
        );
    }
}

/// S9 staged doctor, the reader half: the installer accepts only `osCheck` with no precheck refusal and probe `ready`
/// (the full verdict is not required) and refuses every other shape, changing nothing.
#[test]
fn the_staged_doctor_reply_is_accepted_only_as_precheck_null_and_probe_ready() {
    let os = |precheck: &str, probe: &str, hint: &str| {
        format!(r#"{{"osCheck":{{"precheck":{precheck},"probe":{probe},"hint":{hint}}}}}"#)
    };
    // (reply, exit code, refusal identifier).
    let mut rows: Vec<(String, u8, &str)> = vec![
        (READY.to_owned(), 0, ""),
        (os("null", r#""ready""#, "null"), 0, ""),
        // The full verdict is not read.
        (
            r#"{"osCheck":{"precheck":null,"probe":"ready","hint":null},"verdict":"NotReady"}"#
                .to_owned(),
            0,
            "",
        ),
    ];
    // Every precheck refusal, whatever the probe; a null precheck with any other probe.
    for precheck in ["os_too_old", "arch_not_x64", "os_unreadable"] {
        for probe in ["ready", "skipped", "MissingCapability"] {
            rows.push((
                os(&format!("\"{precheck}\""), &format!("\"{probe}\""), "null"),
                3,
                "os_refused",
            ));
        }
    }
    for probe in ["skipped", "MissingCapability"] {
        rows.push((os("null", &format!("\"{probe}\""), "null"), 3, "os_refused"));
    }
    // A reply outside the closed forms cannot be read: refused as not runnable.
    for text in [
        "",
        "not json",
        "[]",
        "{}",
        r#"{"osCheck":null}"#,
        r#"{"osCheck":"ready"}"#,
        r#"{"osCheck":[]}"#,
        r#"{"osCheck":{}}"#,
        r#"{"osCheck":{"probe":"ready","hint":null}}"#,
        r#"{"osCheck":{"precheck":null,"hint":null}}"#,
        r#"{"osCheck":{"precheck":null,"probe":"ready"}}"#,
        r#"{"OsCheck":{"precheck":null,"probe":"ready","hint":null}}"#,
    ] {
        rows.push((text.to_owned(), 3, "core_not_runnable"));
    }
    for (precheck, probe, hint) in [
        ("null", "null", "null"),
        ("null", r#""Ready""#, "null"),
        ("null", r#""unavailable""#, "null"),
        ("null", "1", "null"),
        ("null", "true", "null"),
        (r#""""#, r#""ready""#, "null"),
        (r#""other""#, r#""ready""#, "null"),
        ("true", r#""ready""#, "null"),
        ("0", r#""ready""#, "null"),
        ("null", r#""ready""#, r#""other""#),
        ("null", r#""ready""#, "1"),
        ("null", r#""ready""#, "true"),
    ] {
        rows.push((os(precheck, probe, hint), 3, "core_not_runnable"));
    }
    for (i, (reply, code, id)) in rows.into_iter().enumerate() {
        let t = TestRoot::new(&format!("os-check-{i}"));
        place(&t, "0.2.9");
        fs::write(t.la(r"bin\current"), b"0.2.9").unwrap();
        let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
        r.doctor.out = reply.clone().into_bytes();
        assert_eq!(
            install(&t, "0.3.0", &mut m, &mut r),
            code,
            "row {i}: {reply}: {:?}",
            m.err
        );
        assert!(r.calls.contains(&"doctor"), "row {i}");
        let mut bin = super::files::names(&t.la("bin")).unwrap();
        bin.sort();
        if code == 0 {
            assert_eq!(
                pointer(&t).as_deref(),
                Some(&b"0.3.0"[..]),
                "row {i}: {reply}"
            );
            continue;
        }
        let last = m.err.last().unwrap();
        assert!(
            last.starts_with(&format!("codemode: {id}")),
            "row {i}: {reply}: {last}"
        );
        assert_eq!(
            pointer(&t).as_deref(),
            Some(&b"0.2.9"[..]),
            "row {i}: {reply}"
        );
        assert_eq!(bin, ["0.2.9", "current"], "row {i}: {reply}");
        assert!(
            super::files::names(&t.la("staging")).unwrap().is_empty(),
            "row {i}: {reply}"
        );
    }
}

#[test]
fn no_provenance_skips_the_verifier_and_update_reads_the_sums() {
    let t = TestRoot::new("update");
    let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
    let update = install_cmd(&["update"]);
    assert_eq!(run(&update, &t.roots, &mut m, &mut r), 1);
    assert!(m.err.last().unwrap().starts_with("codemode: not_installed"));
    assert!(r.calls.is_empty());
    let pinned = install_cmd(&["install", "--version", "v0.2.9", "--no-provenance"]);
    assert_eq!(run(&pinned, &t.roots, &mut m, &mut r), 0, "{:?}", m.err);
    assert_eq!(r.calls, ["sums", "fetch", "doctor", "setup"]);
    assert!(
        m.out
            .iter()
            .any(|l| l.starts_with("provenance NOT verified"))
    );
    let mut r = FakeRelease::default();
    assert_eq!(run(&update, &t.roots, &mut m, &mut r), 0, "{:?}", m.err);
    assert_eq!(r.calls, ["sums", "fetch", "provenance", "doctor", "setup"]);
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.0"[..]));
}

#[test]
fn a_v020_install_is_refused_without_change() {
    for (i, member) in [
        "install.ps1",
        "install.ps1.old",
        "install.ps1.new",
        "expected-version",
        "bin.old",
        "records",
        "runs",
        "settings.json",
        r"bin\codemode.exe",
        r"bin\CODEMODE-GATEWAY.EXE",
        r"bin\codemode-worker.exe",
    ]
    .into_iter()
    .enumerate()
    {
        let t = TestRoot::new(&format!("legacy-{i}"));
        let path = t.la(member);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"v0.2.0").unwrap();
        let before = t.tree();
        let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
        assert_eq!(install(&t, "0.3.0", &mut m, &mut r), 3, "{member}");
        assert!(m.err.last().unwrap().contains("README"), "{member}");
        assert_eq!(t.tree(), before, "{member}");
        assert!(r.calls.is_empty());
    }
}

#[test]
fn a_linked_member_is_refused() {
    let t = TestRoot::new("linked");
    let elsewhere = t.path.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(&t.roots.la).unwrap();
    junction(&t.la("bin"), &elsewhere);
    let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
    assert_eq!(install(&t, "0.3.0", &mut m, &mut r), 1);
    assert!(
        m.err
            .last()
            .unwrap()
            .starts_with("codemode: reparse_refused: bin")
    );
    assert_eq!(
        run(&install_cmd(&["uninstall"]), &t.roots, &mut m, &mut r),
        1
    );
    assert!(r.calls.is_empty() && super::files::names(&elsewhere).unwrap().is_empty());
    fs::remove_dir(t.la("bin")).unwrap();
}

#[test]
fn a_held_lock_is_busy() {
    let t = TestRoot::new("lock");
    let held = super::files::lock(&t.roots.la).unwrap();
    let (mut m, mut r) = (FakeMachine::default(), FakeRelease::default());
    assert_eq!(install(&t, "0.3.0", &mut m, &mut r), 4);
    assert_eq!(
        run(&install_cmd(&["uninstall"]), &t.roots, &mut m, &mut r),
        4
    );
    assert!(r.calls.is_empty() && !t.la("bin").exists());
    drop(held);
    assert_eq!(install(&t, "0.3.0", &mut m, &mut r), 0);
}

#[test]
fn the_sweep_removes_only_unused_units() {
    let t = TestRoot::new("sweep");
    for v in ["0.1.0", "0.2.0", "0.2.1", "0.2.2", "0.3.0"] {
        place(&t, v);
    }
    fs::write(t.la(r"bin\current"), b"0.3.0").unwrap();
    fs::write(t.la(r"bin\0.2.2\notes.txt"), b"x").unwrap();
    junction(&t.la(r"bin\0.2.3"), &t.la(r"bin\0.1.0"));
    fs::create_dir_all(t.la(r"staging\hook-a")).unwrap();
    fs::write(t.la(r"staging\hook-a\codemode.exe"), b"x").unwrap();
    fs::create_dir_all(t.la(r"staging\busy")).unwrap();
    let open = fs::OpenOptions::new();
    let busy = {
        use std::os::windows::fs::OpenOptionsExt;
        let mut o = open.clone();
        o.write(true).create(true).share_mode(0);
        o.open(t.la(r"staging\busy\f")).unwrap()
    };
    fs::write(t.la("codemode-uninstall-1.exe"), b"x").unwrap();
    fs::write(t.la("codemode-uninstall-x.exe"), b"x").unwrap();
    let hold = hold_dir(&t.la(r"bin\0.2.1")).unwrap();

    assert_eq!(sweep::counts(&t.roots.la), Some((5, 3)));
    // Without a valid pointer no version is swept; young staging entries stay; old uninstaller copies go.
    fs::write(t.la(r"bin\current"), b"none").unwrap();
    let mut m = FakeMachine::default();
    let lines = sweep::run(&t.roots.la, &mut m);
    assert_eq!(lines, ["sweep: removed codemode-uninstall-1.exe"]);
    assert!(t.la(r"staging\hook-a").exists());
    fs::write(t.la(r"bin\current"), b"0.3.0").unwrap();
    assert_eq!(sweep::counts(&t.roots.la), Some((5, 2)));
    let held = hold_dir(&t.la(r"bin\0.2.0")).unwrap();

    let mut m = FakeMachine {
        now: SystemTime::now() + Duration::from_secs(7200),
        ..FakeMachine::default()
    };
    let lines = sweep::run(&t.roots.la, &mut m);
    for want in [
        r"sweep: removed bin\0.1.0",
        r"sweep: kept bin\0.2.0 (in use)",
        r"sweep: kept bin\0.2.1 (in use)",
        r"sweep: kept bin\0.2.2 (unexpected content)",
        r"sweep: kept bin\0.2.3 (a link or not a directory)",
        r"sweep: removed staging\hook-a",
        r"sweep: could not remove staging\busy\f",
    ] {
        assert!(lines.iter().any(|l| l == want), "{want}: {lines:?}");
    }
    assert!(!t.la(r"bin\0.1.0").exists() && fs::symlink_metadata(t.la(r"bin\0.2.3")).is_ok());
    assert!(t.la("codemode-uninstall-x.exe").exists() && t.la(r"bin\0.3.0").is_dir());
    // Nothing of the removed unit stays in staging.
    let staging = super::files::names(&t.la("staging")).unwrap();
    assert_eq!(staging, ["busy"]);
    drop((hold, held, busy));
    fs::remove_dir(t.la(r"bin\0.2.3")).unwrap();
}

#[test]
fn uninstall_refuses_while_busy() {
    let t = TestRoot::new("busy");
    place(&t, "0.2.9");
    place(&t, "0.3.0");
    fs::write(t.la(r"bin\current"), b"0.2.9").unwrap();
    // A serving process holds 0.3.0; the sweep keeps it, and the uninstall opens 0.2.9 first, then fails on 0.3.0.
    let hold = hold_dir(&t.la(r"bin\0.3.0")).unwrap();
    let before = t.tree();
    for purge in [&["uninstall"][..], &["uninstall", "--purge", "--yes"]] {
        let mut m = FakeMachine::default();
        assert_eq!(
            run(
                &install_cmd(purge),
                &t.roots,
                &mut m,
                &mut FakeRelease::default()
            ),
            4
        );
        assert!(
            m.err.last().unwrap().contains("close Host sessions"),
            "{:?}",
            m.err
        );
        let mut after = t.tree();
        after.remove(&before_lock(&t));
        assert_eq!(after, before);
        // Every handle the refused run opened is closed again.
        drop(hold_dir(&t.la(r"bin\0.2.9")).unwrap());
    }
    drop(hold);
}

fn before_lock(t: &TestRoot) -> String {
    t.la("install.lock")
        .strip_prefix(&t.path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn uninstall_removes_the_versions_and_renames_itself() {
    let t = TestRoot::new("uninstall");
    let dir = place(&t, "0.3.0");
    place(&t, "0.2.9");
    fs::write(t.la(r"bin\current"), b"0.3.0").unwrap();
    fs::create_dir_all(&t.roots.state).unwrap();
    fs::write(t.roots.state.join("settings.json"), b"{}").unwrap();
    let mut m = FakeMachine {
        own_image: Some(dir.join("codemode.exe")),
        ..FakeMachine::default()
    };
    // The uninstalling process runs from bin and does not hold its own directory.
    assert_eq!(
        run(
            &install_cmd(&["uninstall"]),
            &t.roots,
            &mut m,
            &mut FakeRelease::default()
        ),
        0,
        "{:?}",
        m.err
    );
    assert!(!t.la("bin").exists());
    let mut left = super::files::names(&t.roots.la).unwrap();
    left.sort();
    assert_eq!(left.len(), 3, "{left:?}");
    assert!(
        left[0].starts_with("codemode-uninstall-")
            && left[1] == "install.lock"
            && left[2] == "staging"
    );
    assert!(t.roots.state.join("settings.json").is_file());
    assert!(m.out.iter().any(|l| l.starts_with("one file remains: ")));
    assert!(
        m.out
            .last()
            .unwrap()
            .starts_with("local-codemode uninstalled; settings")
    );
}

#[test]
fn purge_removes_state_and_members_and_keeps_unknown_ones() {
    let t = TestRoot::new("purge");
    let dir = place(&t, "0.3.0");
    fs::write(t.la(r"bin\current"), b"0.3.0").unwrap();
    fs::write(t.la("notes.txt"), b"mine").unwrap();
    fs::create_dir_all(t.la(r"staging\0.3.1\bin")).unwrap();
    fs::create_dir_all(t.roots.state.join("records")).unwrap();
    fs::write(t.roots.state.join("settings.json"), b"{}").unwrap();

    // Not confirmed: nothing is deleted.
    let before = t.tree();
    let purge = install_cmd(&["uninstall", "--purge"]);
    let mut m = FakeMachine::default();
    assert_eq!(
        run(&purge, &t.roots, &mut m, &mut FakeRelease::default()),
        1
    );
    assert!(
        m.out.iter().any(|l| l.contains(".local-codemode"))
            && m.out.iter().any(|l| l.ends_with("local-codemode"))
    );
    let mut after = t.tree();
    after.remove(&before_lock(&t));
    assert_eq!(after, before);

    let mut m = FakeMachine {
        own_image: Some(dir.join("codemode.exe")),
        ..FakeMachine::default()
    };
    let yes = install_cmd(&["uninstall", "--purge", "--yes"]);
    assert_eq!(
        run(&yes, &t.roots, &mut m, &mut FakeRelease::default()),
        0,
        "{:?}",
        m.err
    );
    assert!(!t.roots.state.exists());
    let mut left = super::files::names(&t.roots.la).unwrap();
    left.sort();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left[0].starts_with("codemode-uninstall-") && left[1] == "notes.txt");
    assert!(
        m.out
            .iter()
            .any(|l| l == "kept notes.txt (not created by the installer, or a link)")
    );
    assert_eq!(
        m.out.last().unwrap(),
        "local-codemode purged except the items listed above"
    );

    // Without LA, a purge still removes S.
    fs::remove_dir_all(&t.roots.la).unwrap();
    fs::create_dir_all(&t.roots.state).unwrap();
    let mut m = FakeMachine::default();
    assert_eq!(run(&yes, &t.roots, &mut m, &mut FakeRelease::default()), 0);
    assert!(!t.roots.state.exists() && !t.roots.la.exists());
    assert_eq!(m.out.last().unwrap(), "local-codemode purged");
}

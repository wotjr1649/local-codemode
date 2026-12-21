//! S3 Network, Provenance and Children rows: the request rules, the guard, and the release edge driven through a fake
//! spawner (decision rows, including the not-reaped and killed-installer rows of the v0.2.0 installer tests) and through
//! real bounded children of the `install_fixture` example (no network: the fixture answers from local files).

use std::io;
use std::time::Instant;

use codemode_sandbox::windows::{Bounds, Cause, Ran};

use super::super::guard::{self, Guard};
use super::super::net::{self, API_URL};
use super::super::online::{self, Online, Real, Spawn, Times};
use super::*;

const GUARD: &str = r"la\local-codemode\child-not-reaped";

fn times(deadline: Duration) -> Times {
    Times {
        curl: deadline,
        gh: deadline,
        doctor: deadline,
        setup: deadline,
        reap: Duration::from_secs(2),
    }
}

/// What a fake curl answers for one URL.
#[derive(Clone)]
enum Reply {
    Body(Vec<u8>),
    Redirect(u16, String),
    Ran(Ran),
    NotStarted,
}

struct Call {
    role: String,
    args: Vec<String>,
    guarded: bool,
}

/// A spawner that answers by role (the image's file name) and records every call with whether this run's guard was in
/// place during it.
struct FakeSpawn<'a> {
    la: PathBuf,
    routes: BTreeMap<String, Reply>,
    gh: Reply,
    doctor: Reply,
    setup: Reply,
    calls: Vec<Call>,
    hook: Box<dyn FnMut(&str) + 'a>,
}

fn exited(code: u32, out: &[u8]) -> Reply {
    Reply::Ran(Ran::Exited {
        code,
        out: out.to_vec(),
        err: Vec::new(),
    })
}

impl FakeSpawn<'_> {
    /// Answers for an online install of 0.3.0 with the fake bytes.
    fn new(t: &TestRoot) -> Self {
        let mut routes = BTreeMap::new();
        routes.insert(
            API_URL.to_owned(),
            Reply::Body(br#"{"tag_name":"v0.3.0","name":"x"}"#.to_vec()),
        );
        routes.insert(asset_url("0.3.0", "SHA256SUMS"), Reply::Body(sums("0.3.0")));
        for name in EXES {
            routes.insert(
                asset_url("0.3.0", name),
                Reply::Body(bytes_of("0.3.0", name)),
            );
        }
        Self {
            la: t.roots.la.clone(),
            routes,
            gh: exited(0, b""),
            doctor: exited(0, READY.as_bytes()),
            setup: exited(0, b""),
            calls: Vec::new(),
            hook: Box::new(|_| {}),
        }
    }

    fn roles(&self) -> Vec<&str> {
        self.calls.iter().map(|c| c.role.as_str()).collect()
    }
}

impl Spawn for &mut FakeSpawn<'_> {
    fn run(&mut self, image: &Path, args: &[&str], _: &Bounds) -> io::Result<Ran> {
        let role = image.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(self.la.join(guard::NAME)).unwrap_or_default();
        let guarded =
            text.starts_with("local-codemode: a child process") && text.contains("\nowner ");
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let reply = match role.as_str() {
            "curl.exe" => {
                let url = &args[args.len() - 1];
                self.routes
                    .get(url)
                    .cloned()
                    .unwrap_or(Reply::Ran(Ran::Exited {
                        code: 22,
                        out: Vec::new(),
                        err: b"404 ".to_vec(),
                    }))
            }
            "gh.exe" => self.gh.clone(),
            "codemode.exe" => self.doctor.clone(),
            _ => self.setup.clone(),
        };
        self.calls.push(Call {
            role: role.clone(),
            args,
            guarded,
        });
        (self.hook)(&role);
        match reply {
            Reply::Body(out) => Ok(Ran::Exited {
                code: 0,
                out,
                err: b"200 ".to_vec(),
            }),
            Reply::Redirect(code, location) => Ok(Ran::Exited {
                code: 0,
                out: b"moved".to_vec(),
                err: format!("{code} {location}").into_bytes(),
            }),
            Reply::Ran(ran) => Ok(ran),
            Reply::NotStarted => Err(io::ErrorKind::NotFound.into()),
        }
    }
}

/// Empty stand-ins for the curl and gh images (the fake spawner never starts them).
fn images(t: &TestRoot) -> (PathBuf, PathBuf) {
    let (curl, gh) = (t.path.join(r"sys\curl.exe"), t.path.join(r"gh\gh.exe"));
    for exe in [&curl, &gh] {
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(exe, b"").unwrap();
    }
    (curl, gh)
}

fn online<'s, 'a>(
    t: &TestRoot,
    spawn: &'s mut FakeSpawn<'a>,
    gh: bool,
) -> Online<&'s mut FakeSpawn<'a>> {
    let (curl, gh_image) = images(t);
    Online::with(
        &t.roots.la,
        Some(curl),
        gh.then_some(gh_image),
        times(Duration::from_secs(2)),
        spawn,
    )
}

/// One command on the test roots through the online edge.
fn online_run(t: &TestRoot, words: &[&str], m: &mut FakeMachine, spawn: &mut FakeSpawn<'_>) -> u8 {
    let mut edge = online(t, spawn, true);
    run(&install_cmd(words), &t.roots, m, &mut edge)
}

fn has(lines: &[String], part: &str) -> bool {
    lines.iter().any(|l| l.contains(part))
}

fn without_guard(mut tree: BTreeMap<String, Option<Vec<u8>>>) -> BTreeMap<String, Option<Vec<u8>>> {
    tree.remove(GUARD);
    tree
}

#[test]
fn curl_and_gh_arguments_pin_the_rules() {
    let args = net::curl_args("https://github.com/x");
    assert_eq!(
        args,
        [
            "-q",
            "--proto",
            "=https",
            "--max-redirs",
            "0",
            "-f",
            "-s",
            "--user-agent",
            "local-codemode-installer",
            "--max-filesize",
            "67108864",
            "--max-time",
            "300",
            "--write-out",
            "%{stderr}%{response_code} %header{location}",
            "--url",
            "https://github.com/x",
        ]
    );
    assert_eq!(
        online::gh_args(r"C:\s\codemode.exe"),
        [
            "attestation",
            "verify",
            r"C:\s\codemode.exe",
            "--repo",
            "wotjr1649/local-codemode",
            "--signer-workflow",
            "wotjr1649/local-codemode/.github/workflows/release.yml",
        ]
    );
}

#[test]
fn only_the_two_first_url_forms_are_requested() {
    assert!(net::first_url_ok(API_URL));
    for name in [
        "codemode-gateway.exe",
        "codemode.exe",
        "codemode-worker.exe",
        "SHA256SUMS",
    ] {
        assert!(net::first_url_ok(&asset_url("0.3.0", name)), "{name}");
    }
    let base = "https://github.com/wotjr1649/local-codemode/releases";
    for bad in [
        format!("{base}/download/v0.3.0/install.ps1"),
        format!("{base}/download/v0.3/codemode.exe"),
        format!("{base}/download/v0.3.0/codemode.exe?x=1"),
        format!("{base}/download/v0.3.0/sub/codemode.exe"),
        format!("{base}/latest"),
        "http://github.com/wotjr1649/local-codemode/releases/download/v0.3.0/codemode.exe"
            .to_owned(),
        "https://github.com/other/local-codemode/releases/download/v0.3.0/codemode.exe".to_owned(),
        format!("{API_URL}/"),
        String::new(),
    ] {
        assert!(!net::first_url_ok(&bad), "{bad}");
    }
}

#[test]
fn a_redirect_target_is_https_on_a_listed_host_only() {
    for ok in [
        "https://github.com/x",
        "https://objects.githubusercontent.com/a/b?c=d",
        "https://release-assets.githubusercontent.com/x",
        "https://github-releases.githubusercontent.com/x",
        "https://OBJECTS.githubusercontent.com/x",
        "https://github.com:443/x",
    ] {
        assert!(net::redirect_ok(ok), "{ok}");
    }
    for bad in [
        "",
        "http://github.com/x",
        "https://evil.example/x",
        "https://github.com.evil.example/x",
        "https://evilgithub.com/x",
        "https://user@github.com/x",
        "https://github.com:8443/x",
        "/relative/path",
        "relative",
        "//github.com/x",
        "https://",
        "ftp://github.com/x",
        "https://objects.githubusercontent.com./x",
        "file:///x",
        "https://github.com\\@evil.example/x",
        "https://github.com /x",
    ] {
        assert!(!net::redirect_ok(bad), "[{bad}]");
    }
}

#[test]
fn curl_reply_and_latest_tag() {
    assert_eq!(net::reply(b"302 https://x/y"), Some((302, "https://x/y")));
    assert_eq!(net::reply(b"200 "), Some((200, "")));
    for bad in [&b""[..], b"200", b"20 x", b"abc x", b"\xff\xfe x"] {
        assert_eq!(net::reply(bad), None);
    }
    assert_eq!(
        net::latest_version(br#"{"tag_name":"v1.20.3","assets":[]}"#).unwrap(),
        "1.20.3"
    );
    for bad in [
        &br#"{"tag_name":"1.2.3"}"#[..],
        br#"{"tag_name":"v1.2"}"#,
        br#"{"tag_name":7}"#,
        br#"{"name":"v1.2.3"}"#,
        br#"["v1.2.3"]"#,
        b"not json",
    ] {
        let stop = net::latest_version(bad).unwrap_err();
        assert_eq!((stop.code, stop.id), (1, "latest_unreadable"));
    }
}

#[test]
fn gh_is_taken_only_from_absolute_path_entries() {
    let t = TestRoot::new("gh-lookup");
    let (_, gh) = images(&t);
    let dir = gh.parent().unwrap();
    let path = std::env::join_paths([Path::new("gh"), Path::new("target"), dir]).unwrap();
    assert_eq!(online::find_gh(Some(path)), Some(gh.clone()));
    let path = std::env::join_paths([Path::new("gh"), &t.path.join("none")]).unwrap();
    assert_eq!(online::find_gh(Some(path)), None);
    assert_eq!(online::find_gh(None), None);
}

#[test]
fn the_guard_is_create_new_and_removed_only_while_it_is_ours() {
    let t = TestRoot::new("guard-unit");
    let la = &t.roots.la;
    let path = la.join(guard::NAME);
    // No root: nothing can be created.
    let stop = Guard::create(la, "a").err().unwrap();
    assert_eq!((stop.code, stop.id), (3, "child_guard_failed"));
    fs::create_dir_all(la).unwrap();
    guard::refuse(la).unwrap();
    let first = Guard::create(la, "1-2").unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        "local-codemode: a child process could not be confirmed stopped; close Host sessions or restart Windows, then delete this file.\nowner 1-2\n"
    );
    let stop = guard::refuse(la).unwrap_err();
    assert_eq!((stop.code, stop.id), (3, "child_not_reaped"));
    assert!(
        stop.line()
            .contains("delete the file child-not-reaped in the install folder")
    );
    assert_eq!(
        Guard::create(la, "other").err().unwrap().id,
        "child_guard_failed"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        text,
        "an existing guard is not taken over"
    );
    first.remove().unwrap();
    assert!(!path.exists());
    // A foreign file or a directory is never overwritten or removed.
    fs::write(&path, "precious").unwrap();
    assert_eq!(
        Guard::create(la, "x").err().unwrap().id,
        "child_guard_failed"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "precious");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(
        Guard::create(la, "x").err().unwrap().id,
        "child_guard_failed"
    );
    assert_eq!(guard::refuse(la).unwrap_err().id, "child_not_reaped");
    fs::remove_dir(&path).unwrap();
    // A guard whose text changed is not this run's any more: it stays and the run stops.
    let changed = Guard::create(la, "y").unwrap();
    fs::write(&path, "changed").unwrap();
    assert_eq!(changed.remove().unwrap_err().id, "child_guard_failed");
    assert_eq!(fs::read_to_string(&path).unwrap(), "changed");
}

#[test]
fn an_online_install_runs_every_child_inside_the_guard() {
    let t = TestRoot::new("online-install");
    let mut spawn = FakeSpawn::new(&t);
    let moved = "https://objects.githubusercontent.com/rel/gw?sig=1".to_owned();
    spawn.routes.insert(
        asset_url("0.3.0", "codemode-gateway.exe"),
        Reply::Redirect(302, moved.clone()),
    );
    spawn.routes.insert(
        moved.clone(),
        Reply::Body(bytes_of("0.3.0", "codemode-gateway.exe")),
    );
    let mut m = FakeMachine::default();
    assert_eq!(
        online_run(&t, &["install"], &mut m, &mut spawn),
        0,
        "{:?}",
        m.err
    );
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.0"[..]));
    assert_eq!(
        spawn.roles(),
        [
            "curl.exe",
            "curl.exe",
            "curl.exe",
            "curl.exe",
            "curl.exe",
            "curl.exe",
            "gh.exe",
            "gh.exe",
            "gh.exe",
            "codemode.exe",
            "codemode-gateway.exe"
        ]
    );
    assert!(
        spawn.calls.iter().all(|c| c.guarded),
        "the guard was in place during each child"
    );
    assert!(!t.la(guard::NAME).exists(), "a confirmed reap removed it");
    assert_eq!(spawn.calls[0].args, net::curl_args(API_URL));
    assert_eq!(spawn.calls[3].args, net::curl_args(&moved));
    let staged = t.la(r"staging\0.3.0\bin");
    for (call, name) in spawn.calls[6..9].iter().zip(EXES) {
        let file = staged.join(name);
        assert_eq!(call.args, online::gh_args(file.to_str().unwrap()));
    }
    // Without gh the two fixed lines say what was not verified.
    let t = TestRoot::new("online-no-gh");
    let mut spawn = FakeSpawn::new(&t);
    let mut m = FakeMachine::default();
    let mut edge = online(&t, &mut spawn, false);
    assert_eq!(
        run(&install_cmd(&["install"]), &t.roots, &mut m, &mut edge),
        0
    );
    assert!(has(
        &m.out,
        "provenance NOT verified: gh (GitHub CLI) was not found"
    ));
    assert!(has(
        &m.out,
        "gh attestation verify <file> --repo wotjr1649/local-codemode --signer-workflow wotjr1649/local-codemode/.github/workflows/release.yml"
    ));
    assert!(!spawn.roles().contains(&"gh.exe"));
}

#[test]
fn redirects_are_checked_before_each_request() {
    let t = TestRoot::new("online-redirects");
    for bad in [
        "https://evil.example/codemode-gateway.exe",
        "https://objects.githubusercontent.com.evil.example/x",
        "http://objects.githubusercontent.com/x",
        "/releases/x",
        "x/y",
        "",
        "https://",
        "https://user@objects.githubusercontent.com/x",
        "https://objects.githubusercontent.com:8443/x",
    ] {
        let mut spawn = FakeSpawn::new(&t);
        spawn
            .routes
            .insert(API_URL.to_owned(), Reply::Redirect(302, bad.to_owned()));
        spawn
            .routes
            .insert(bad.to_owned(), Reply::Body(b"{}".to_vec()));
        let mut m = FakeMachine::default();
        assert_eq!(
            online_run(&t, &["install"], &mut m, &mut spawn),
            5,
            "[{bad}]"
        );
        assert!(has(&m.err, "codemode: redirect_refused"));
        assert_eq!(spawn.calls.len(), 1, "[{bad}] only the first request");
        assert!(!t.la("bin").exists() && !t.la("staging").exists());
    }
    // Five redirects are followed; a sixth is refused before a seventh request; a loop ends the same way.
    let hops: Vec<String> = (1..=6)
        .map(|i| format!("https://objects.githubusercontent.com/hop{i}"))
        .collect();
    let sums_url = asset_url("0.3.0", "SHA256SUMS");
    let mut spawn = FakeSpawn::new(&t);
    spawn
        .routes
        .insert(sums_url.clone(), Reply::Redirect(302, hops[0].clone()));
    for pair in hops[..4].windows(2) {
        spawn
            .routes
            .insert(pair[0].clone(), Reply::Redirect(307, pair[1].clone()));
    }
    spawn
        .routes
        .insert(hops[4].clone(), Reply::Body(sums("0.3.0")));
    spawn
        .routes
        .insert(hops[3].clone(), Reply::Redirect(308, hops[4].clone()));
    let mut edge = online(&t, &mut spawn, true);
    assert_eq!(edge.sums(Some("0.3.0")).unwrap().1, sums("0.3.0"));
    drop(edge);
    assert_eq!(spawn.calls.len(), 6);
    spawn.calls.clear();
    spawn
        .routes
        .insert(hops[4].clone(), Reply::Redirect(301, hops[5].clone()));
    let mut edge = online(&t, &mut spawn, true);
    assert_eq!(edge.sums(Some("0.3.0")).unwrap_err().id, "redirect_refused");
    drop(edge);
    assert_eq!(spawn.calls.len(), 6, "six requests and no seventh");
    spawn.calls.clear();
    spawn
        .routes
        .insert(sums_url.clone(), Reply::Redirect(302, sums_url.clone()));
    let mut edge = online(&t, &mut spawn, true);
    assert_eq!(edge.sums(Some("0.3.0")).unwrap_err().code, 5);
    drop(edge);
    assert_eq!(spawn.calls.len(), 6);
}

#[test]
fn curl_outcomes_map_to_fixed_stops_and_release_the_guard() {
    let t = TestRoot::new("online-curl");
    fs::create_dir_all(&t.roots.la).unwrap();
    let sums_url = asset_url("0.3.0", "SHA256SUMS");
    let rows = [
        (Reply::Ran(Ran::Stopped(Cause::Overflow)), 5, "oversize"),
        (exited(63, b""), 5, "oversize"),
        (
            Reply::Ran(Ran::Stopped(Cause::Deadline)),
            1,
            "download_failed",
        ),
        (
            Reply::Ran(Ran::Stopped(Cause::Failed)),
            1,
            "download_failed",
        ),
        (exited(0, b"no status"), 1, "download_failed"),
        (
            Reply::Ran(Ran::Exited {
                code: 0,
                out: Vec::new(),
                err: b"500 ".to_vec(),
            }),
            1,
            "download_failed",
        ),
        (Reply::NotStarted, 1, "download_failed"),
    ];
    for (reply, code, id) in rows {
        let mut spawn = FakeSpawn::new(&t);
        spawn.routes.insert(sums_url.clone(), reply);
        let mut edge = online(&t, &mut spawn, true);
        let stop = edge.sums(Some("0.3.0")).unwrap_err();
        drop(edge);
        assert_eq!((stop.code, stop.id), (code, id));
        assert!(
            !t.la(guard::NAME).exists(),
            "{id}: the guard is removed after a confirmed end"
        );
    }
    // A missing route is curl's -f failure.
    let mut spawn = FakeSpawn::new(&t);
    spawn.routes.clear();
    let mut edge = online(&t, &mut spawn, true);
    assert_eq!(edge.sums(Some("0.3.0")).unwrap_err().id, "download_failed");
    drop(edge);
    // No curl.exe: exit 3 before any guard or child.
    for curl in [None, Some(t.path.join("missing.exe"))] {
        let mut spawn = FakeSpawn::new(&t);
        let mut edge = Online::with(
            &t.roots.la,
            curl,
            None,
            times(Duration::from_secs(2)),
            &mut spawn,
        );
        let stop = edge.sums(None).unwrap_err();
        drop(edge);
        assert_eq!((stop.code, stop.id), (3, "curl_missing"));
        assert!(spawn.calls.is_empty());
    }
}

#[test]
fn a_confirmed_end_of_any_child_removes_the_guard() {
    let failed = |code| exited(code, b"");
    let rows: [(&str, Reply, u8, &str); 5] = [
        ("gh", failed(1), 5, "provenance_failed"),
        ("gh", Reply::NotStarted, 5, "provenance_failed"),
        (
            "doctor",
            Reply::Ran(Ran::Stopped(Cause::Deadline)),
            3,
            "core_not_runnable",
        ),
        ("setup", failed(3), 3, "setup_failed"),
        (
            "setup",
            Reply::Ran(Ran::Stopped(Cause::Deadline)),
            1,
            "setup_failed",
        ),
    ];
    for (site, reply, code, id) in rows {
        let t = TestRoot::new("online-reaped");
        let mut spawn = FakeSpawn::new(&t);
        match site {
            "gh" => spawn.gh = reply,
            "doctor" => spawn.doctor = reply,
            _ => spawn.setup = reply,
        }
        let mut m = FakeMachine::default();
        assert_eq!(
            online_run(&t, &["install"], &mut m, &mut spawn),
            code,
            "{site} {id}"
        );
        assert!(
            has(&m.err, &format!("codemode: {id}")),
            "{site}: {:?}",
            m.err
        );
        assert!(spawn.calls.iter().all(|c| c.guarded));
        assert!(!t.la(guard::NAME).exists());
        assert!(
            pointer(&t).is_none() && !t.la("staging\\0.3.0").exists(),
            "{site}: rolled back"
        );
        if site == "gh" {
            assert!(has(
                &m.err,
                "to continue on the hashes alone, use --no-provenance"
            ));
        }
    }
}

/// Every later action stops at its start with exit 3 and leaves the tree byte-identical, and no child starts.
fn assert_guard_blocks_actions(t: &TestRoot) {
    let before = t.tree();
    assert!(before.contains_key(GUARD));
    for words in [
        &["install"][..],
        &["update"],
        &["install", "--release-json", r"C:\none.json"],
        &["uninstall"],
        &["uninstall", "--purge", "--yes"],
    ] {
        let mut spawn = FakeSpawn::new(t);
        let mut m = FakeMachine::default();
        assert_eq!(online_run(t, words, &mut m, &mut spawn), 3, "{words:?}");
        assert!(has(
            &m.err,
            "codemode: child_not_reaped: a child process could not be confirmed stopped"
        ));
        assert!(spawn.calls.is_empty(), "{words:?}");
        assert_eq!(t.tree(), before, "{words:?}");
    }
}

#[test]
fn setup_not_reaped_keeps_the_placed_tree_and_the_guard() {
    let t = TestRoot::new("not-reaped-setup");
    place(&t, "0.2.9");
    fs::write(t.la(r"bin\current"), "0.2.9").unwrap();
    let at_setup = std::cell::RefCell::new(None);
    let mut spawn = FakeSpawn::new(&t);
    spawn.setup = Reply::Ran(Ran::NotReaped);
    spawn.hook = Box::new(|role| {
        if role == "codemode-gateway.exe" {
            *at_setup.borrow_mut() = Some(t.tree());
        }
    });
    let mut m = FakeMachine::default();
    assert_eq!(
        online_run(&t, &["install", "--version", "v0.3.0"], &mut m, &mut spawn),
        3
    );
    drop(spawn);
    assert!(has(&m.err, "codemode: child_not_reaped"));
    assert!(!m.out.iter().chain(&m.err).any(|l| l.contains("LEAK")));
    let guard_text = fs::read_to_string(t.la(guard::NAME)).unwrap();
    assert!(
        guard_text.contains("\nowner "),
        "the guard of this run stays"
    );
    assert_eq!(
        without_guard(t.tree()),
        without_guard(at_setup.take().unwrap())
    );
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.2.9"[..]));
    assert!(t.la(r"bin\0.3.0\codemode.exe").is_file());
    assert_guard_blocks_actions(&t);
    // After the user deletes the guard, the next run completes on the kept files.
    fs::remove_file(t.la(guard::NAME)).unwrap();
    let mut spawn = FakeSpawn::new(&t);
    let mut m = FakeMachine::default();
    assert_eq!(
        online_run(&t, &["install", "--version", "v0.3.0"], &mut m, &mut spawn),
        0,
        "{:?}",
        m.err
    );
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.0"[..]));
}

#[test]
fn doctor_gh_and_curl_not_reaped_keep_staging_and_the_previous_install() {
    for site in ["doctor", "gh", "curl"] {
        let t = TestRoot::new("not-reaped-staging");
        let previous = place(&t, "0.2.9");
        fs::write(t.la(r"bin\current"), "0.2.9").unwrap();
        let mut spawn = FakeSpawn::new(&t);
        match site {
            "doctor" => spawn.doctor = Reply::Ran(Ran::NotReaped),
            "gh" => spawn.gh = Reply::Ran(Ran::NotReaped),
            _ => {
                spawn
                    .routes
                    .insert(API_URL.to_owned(), Reply::Ran(Ran::NotReaped));
            }
        }
        let mut m = FakeMachine::default();
        assert_eq!(online_run(&t, &["update"], &mut m, &mut spawn), 3, "{site}");
        assert!(has(&m.err, "codemode: child_not_reaped"), "{site}");
        assert!(t.la(guard::NAME).is_file(), "{site}");
        assert_eq!(pointer(&t).as_deref(), Some(&b"0.2.9"[..]));
        assert!(previous.join("codemode.exe").is_file() && !t.la(r"bin\0.3.0").exists());
        let staged = t.la(r"staging\0.3.0\bin");
        match site {
            "curl" => assert!(!t.la("staging").exists() && spawn.calls.len() == 1),
            _ => {
                for name in EXES {
                    assert!(staged.join(name).is_file(), "{site}: staging is kept");
                }
            }
        }
        if site == "gh" {
            assert_eq!(spawn.roles().iter().filter(|r| **r == "gh.exe").count(), 1);
        }
        drop(spawn);
        assert_guard_blocks_actions(&t);
        fs::remove_file(t.la(guard::NAME)).unwrap();
        let mut spawn = FakeSpawn::new(&t);
        let mut m = FakeMachine::default();
        assert_eq!(
            online_run(&t, &["update"], &mut m, &mut spawn),
            0,
            "{site}: {:?}",
            m.err
        );
        assert!(!t.la("staging\\0.3.0").exists());
    }
}

#[test]
fn a_guard_changed_during_a_child_stops_without_rollback() {
    let t = TestRoot::new("guard-changed");
    let la = t.roots.la.clone();
    let mut spawn = FakeSpawn::new(&t);
    spawn.hook = Box::new(move |role| {
        if role == "codemode.exe" {
            fs::write(la.join(guard::NAME), "changed").unwrap();
        }
    });
    let mut m = FakeMachine::default();
    assert_eq!(online_run(&t, &["install"], &mut m, &mut spawn), 3);
    assert!(has(
        &m.err,
        "codemode: child_guard_failed: the guard file child-not-reaped in the install folder could not be created or removed"
    ));
    assert_eq!(fs::read_to_string(t.la(guard::NAME)).unwrap(), "changed");
    assert!(
        t.la(r"staging\0.3.0\bin\codemode.exe").is_file(),
        "no rollback"
    );
    assert!(!spawn.roles().contains(&"codemode-gateway.exe"));
}

#[test]
fn a_killed_installer_leaves_its_guard_and_later_runs_stop() {
    let t = TestRoot::new("killed-installer");
    place(&t, "0.2.9");
    fs::write(t.la(r"bin\current"), "0.2.9").unwrap();
    fs::write(t.la("install.lock"), b"").unwrap();
    // The installer dies while its child runs: the guard is never removed (dropping it leaves the file).
    drop(Guard::create(&t.roots.la, "killed").unwrap());
    assert_guard_blocks_actions(&t);
    // A link with the guard's name is refused as a link, and nothing is deleted.
    fs::remove_file(t.la(guard::NAME)).unwrap();
    let outside = t.path.join("outside");
    fs::create_dir_all(&outside).unwrap();
    junction(&t.la(guard::NAME), &outside);
    let before = t.tree();
    let mut spawn = FakeSpawn::new(&t);
    let mut m = FakeMachine::default();
    assert_eq!(online_run(&t, &["install"], &mut m, &mut spawn), 1);
    assert!(has(&m.err, "codemode: reparse_refused: child-not-reaped"));
    assert_eq!(t.tree(), before);
    fs::remove_dir(t.la(guard::NAME)).unwrap();
}

/// The `install_fixture` example: `cargo test` builds it into `<profile>\examples`, an ancestor of this test binary.
fn fixture() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join(r"examples\install_fixture.exe"))
        .find(|path| path.is_file())
        .expect("the install_fixture example was not built (cargo test builds examples)")
}

/// Fixture copies as curl.exe and gh.exe with their routes, and fixture bytes as all three assets of 0.3.0.
fn real_edge(t: &TestRoot, gh_exit: u8, hang: bool, deadline: Duration) -> Online<Real> {
    let fixture = fixture();
    let (curl, gh) = (t.path.join(r"sys\curl.exe"), t.path.join(r"gh\gh.exe"));
    for exe in [&curl, &gh] {
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(&fixture, exe).unwrap();
    }
    fs::write(t.path.join(r"gh\gh-exit.txt"), gh_exit.to_string()).unwrap();
    let body = |name: &str, bytes: &[u8]| {
        let path = t.path.join("bodies").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let asset = fs::read(&fixture).unwrap();
    let hash = sha(&asset);
    let sums_text: String = EXES.iter().map(|n| format!("{hash} *{n}\n")).collect();
    let api = if hang {
        "hang".to_owned()
    } else {
        format!("200\t{}", body("api.json", br#"{"tag_name":"v0.3.0"}"#))
    };
    let moved = "https://release-assets.githubusercontent.com/x/gw?sig=1";
    let asset_body = body("asset.bin", &asset);
    let mut routes = vec![
        format!("{API_URL}\t{api}"),
        format!(
            "{}\t200\t{}",
            asset_url("0.3.0", "SHA256SUMS"),
            body("SHA256SUMS", sums_text.as_bytes())
        ),
        format!(
            "{}\t302\t{moved}",
            asset_url("0.3.0", "codemode-gateway.exe")
        ),
        format!("{moved}\t200\t{asset_body}"),
    ];
    for name in ["codemode.exe", "codemode-worker.exe"] {
        routes.push(format!("{}\t200\t{asset_body}", asset_url("0.3.0", name)));
    }
    fs::write(t.path.join(r"sys\routes.txt"), routes.join("\n")).unwrap();
    Online::with(&t.roots.la, Some(curl), Some(gh), times(deadline), Real)
}

#[test]
fn real_children_install_through_the_fixture() {
    let t = TestRoot::new("real-children");
    let mut edge = real_edge(&t, 0, false, Duration::from_secs(60));
    let mut m = FakeMachine::default();
    assert_eq!(
        run(&install_cmd(&["install"]), &t.roots, &mut m, &mut edge),
        0,
        "{:?}",
        m.err
    );
    assert_eq!(pointer(&t).as_deref(), Some(&b"0.3.0"[..]));
    assert!(!t.la(guard::NAME).exists() && !t.la("staging\\0.3.0").exists());
    let log = fs::read_to_string(t.path.join(r"sys\curl.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[0], net::curl_args(API_URL).join("\u{1f}"));
    let gh = fs::read_to_string(t.path.join(r"gh\gh.log")).unwrap();
    assert_eq!(gh.lines().count(), 3);
    assert!(
        gh.lines()
            .all(|l| l.starts_with("attestation\u{1f}verify\u{1f}"))
    );
    // A failing verifier stops the next install with exit 5 and its guard removed.
    let t = TestRoot::new("real-children-gh");
    let mut edge = real_edge(&t, 1, false, Duration::from_secs(60));
    let mut m = FakeMachine::default();
    assert_eq!(
        run(&install_cmd(&["install"]), &t.roots, &mut m, &mut edge),
        5
    );
    assert!(has(
        &m.err,
        "codemode: provenance_failed: codemode-gateway.exe"
    ));
    assert!(!t.la(guard::NAME).exists() && pointer(&t).is_none());
}

#[test]
fn a_hung_curl_is_stopped_reaped_and_unguarded() {
    let t = TestRoot::new("real-children-hang");
    let mut edge = real_edge(&t, 0, true, Duration::from_millis(800));
    let start = Instant::now();
    let mut m = FakeMachine::default();
    assert_eq!(
        run(&install_cmd(&["install"]), &t.roots, &mut m, &mut edge),
        1
    );
    assert!(has(&m.err, "codemode: download_failed: latest release"));
    assert!(!t.la(guard::NAME).exists());
    assert!(start.elapsed() < Duration::from_secs(20));
}

//! A test-only stand-in for the installer's children; it never runs in the product and makes no request. Its role is
//! its file name: `curl.exe` answers from `routes.txt` in its own directory (`URL<TAB>CODE<TAB>VALUE`: 200 sends
//! the file VALUE, 3xx sends Location VALUE, `hang` sleeps), `gh.exe` exits with the number in `gh-exit.txt`;
//! both append their arguments to `<role>.log`. `codemode.exe doctor --json` prints a ready report and
//! `codemode-gateway.exe setup` exits 0. `codemode.exe install --release-json <file>` stands in for the installer
//! the plugin hook downloads (see `scripts/ensure.tests.ps1`): its mode comes from `INSTALL_FIXTURE_MODE`, its roots
//! from `LOCALAPPDATA`, and it logs to `<LOCALAPPDATA>\fixture-installer.log` outside the install root.

use std::fs;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const READY: &str = r#"{"version":"0.3.0","osCheck":{"precheck":null,"probe":"ready","hint":null},"verdict":"Ready"}"#;

fn main() {
    let me = std::env::current_exe().expect("own image");
    let dir = me.parent().expect("own directory");
    let role = me
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match role.as_str() {
        "curl" => curl(dir, &args),
        "gh" => {
            log(dir, "gh", &args);
            let text = fs::read_to_string(dir.join("gh-exit.txt")).unwrap_or_default();
            text.trim().parse().unwrap_or(0)
        }
        "codemode" if args == ["doctor", "--json"] => {
            print!("{READY}");
            0
        }
        "codemode" if args.len() == 3 && args[0] == "install" && args[1] == "--release-json" => {
            hook_installer(&args[2])
        }
        "codemode" if args == ["sleep"] => {
            std::thread::sleep(Duration::from_secs(60));
            0
        }
        "codemode-gateway" if args == ["setup"] => 0,
        _ => 9,
    };
    std::process::exit(code);
}

/// The hook's bootstrap installer: every mode first takes `install.lock` exclusively (exit 4 when held). `hold` then
/// waits for `<LOCALAPPDATA>\fixture-release`; `orphan` leaves the guard and a descendant that keeps the output
/// pipes open, then exits 3; `guard` leaves the guard and exits 3 with its pipes closed; `fail` exits 1; the default
/// installs the version of the release file.
// The descendant of the `orphan` mode is deliberately never waited for: it must outlive this process.
#[allow(clippy::zombie_processes)]
fn hook_installer(release_json: &str) -> i32 {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"));
    let root = local.join("local-codemode");
    let mode = std::env::var("INSTALL_FIXTURE_MODE").unwrap_or_default();
    let note = |text: &str| {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(local.join("fixture-installer.log"))
            .expect("log");
        writeln!(file, "{text}").expect("log line");
    };
    note(&format!("start {mode}"));
    fs::create_dir_all(&root).expect("root");
    let Ok(lock) = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(root.join("install.lock"))
    else {
        note("exit 4");
        return 4;
    };
    let code = match mode.as_str() {
        "hold" => {
            let release = local.join("fixture-release");
            let end = Instant::now() + Duration::from_secs(120);
            while !release.exists() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            install_files(&root, release_json)
        }
        "guard" => {
            leave_guard(&root);
            3
        }
        "orphan" => {
            leave_guard(&root);
            let child = Command::new(std::env::current_exe().expect("own image"))
                .arg("sleep")
                .stdin(Stdio::null())
                .spawn()
                .expect("descendant");
            fs::write(local.join("fixture-orphan.pid"), child.id().to_string()).expect("pid");
            3
        }
        "fail" => 1,
        _ => install_files(&root, release_json),
    };
    drop(lock);
    note(&format!("exit {code}"));
    code
}

fn leave_guard(root: &Path) {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("child-not-reaped"))
        .expect("guard")
        .write_all(b"fixture")
        .expect("guard");
}

/// Three placeholder files in `bin\<V>` and the pointer, for the version the release file names.
fn install_files(root: &Path, release_json: &str) -> i32 {
    let Ok(text) = fs::read_to_string(release_json) else {
        return 1;
    };
    let version = text
        .split_once("\"version\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(version, _)| version.to_owned());
    let Some(version) = version else {
        return 1;
    };
    let dir = root.join("bin").join(&version);
    fs::create_dir_all(&dir).expect("version directory");
    for name in [
        "codemode-gateway.exe",
        "codemode.exe",
        "codemode-worker.exe",
    ] {
        fs::write(dir.join(name), b"placeholder").expect("placeholder");
    }
    fs::write(root.join("bin").join("current"), version).expect("pointer");
    0
}

fn log(dir: &Path, role: &str, args: &[String]) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{role}.log")))
        .expect("log");
    writeln!(file, "{}", args.join("\u{1f}")).expect("log line");
}

fn curl(dir: &Path, args: &[String]) -> i32 {
    log(dir, "curl", args);
    let url = args
        .iter()
        .position(|a| a == "--url")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    let routes = fs::read_to_string(dir.join("routes.txt")).unwrap_or_default();
    let route = routes.lines().find_map(|line| {
        let mut parts = line.splitn(3, '\t');
        (parts.next() == Some(url.as_str()))
            .then(|| (parts.next().unwrap_or(""), parts.next().unwrap_or("")))
    });
    match route {
        Some(("200", file)) => {
            let body = fs::read(file).expect("route body");
            std::io::stdout().write_all(&body).expect("body");
            eprint!("200 ");
            0
        }
        Some(("hang", _)) => {
            std::thread::sleep(Duration::from_secs(60));
            0
        }
        Some((code, location)) => {
            eprint!("{code} {location}");
            0
        }
        None => {
            eprint!("404 ");
            22
        }
    }
}

//! A test-only stand-in for the installer's children; it never runs in the product and makes no request. Its role is
//! its file name: `curl.exe` answers from `routes.txt` in its own directory (`URL<TAB>CODE<TAB>VALUE`: 200 sends
//! the file VALUE, 3xx sends Location VALUE, `hang` sleeps), `gh.exe` exits with the number in `gh-exit.txt`;
//! both append their arguments to `<role>.log`. `codemode.exe doctor --json` prints a ready report and
//! `codemode-gateway.exe setup` exits 0.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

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
        "codemode-gateway" if args == ["setup"] => 0,
        _ => 9,
    };
    std::process::exit(code);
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

//! A test-only child for the bounded runner of `windows::child`; it never runs in the product.
//! print OUT ERR CODE: writes OUT bytes 'o' and ERR bytes 'e', then exits with CODE.
//! sleep MS: sleeps. tree MS: starts `sleep MS`, which inherits this stdout, then exits.
//! hold FILE: writes "PID STDOUT-HANDLE" to FILE, then sleeps.

use std::io::Write;
use std::process::Command;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let number = |s: &str| s.parse::<u64>().unwrap_or(0);
    let me = std::env::current_exe().expect("own image");
    match words.as_slice() {
        ["print", out, err, code] => {
            let _ = std::io::stdout().write_all(&vec![b'o'; number(out) as usize]);
            let _ = std::io::stderr().write_all(&vec![b'e'; number(err) as usize]);
            std::process::exit(number(code) as i32);
        }
        ["sleep", ms] => std::thread::sleep(Duration::from_millis(number(ms))),
        ["tree", ms] => {
            let _ = Command::new(&me).args(["sleep", ms]).spawn();
        }
        ["hold", file] => {
            use std::os::windows::io::AsRawHandle;
            let handle = std::io::stdout().as_raw_handle() as usize;
            let text = format!("{} {handle}\n", std::process::id());
            std::fs::write(file, text).expect("note");
            std::thread::sleep(Duration::from_secs(60));
        }
        _ => std::process::exit(9),
    }
}

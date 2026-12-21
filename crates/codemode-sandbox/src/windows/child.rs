//! Bounded installer children (install-layout S3 Children). Each child runs in its own kill-on-close Job with one
//! deadline; afterwards its Job is terminated and, within the reap window, the Job must be empty and both pipes must
//! have ended. Anything not confirmed is [`Ran::NotReaped`], and the caller then leaves every file as it is.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::{launcher, process};

/// The limits of one child.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bounds {
    /// stdout bytes kept; more is [`Cause::Overflow`]. None discards stdout.
    pub out: Option<usize>,
    /// stderr bytes kept; the rest is dropped.
    pub err: usize,
    pub deadline: Duration,
    pub reap: Duration,
}

/// How a started child ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Ran {
    /// It exited within its deadline, both pipes ended and its Job is empty.
    Exited {
        code: u32,
        out: Vec<u8>,
        err: Vec<u8>,
    },
    /// Its tree was terminated and confirmed gone; none of its output is kept.
    Stopped(Cause),
    /// Its tree or a pipe was not confirmed finished within the reap window.
    NotReaped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cause {
    Deadline,
    Overflow,
    /// A pipe read or the exit code failed.
    Failed,
}

/// `%SystemRoot%\System32` as `GetSystemDirectoryW` reports it.
pub fn system_dir() -> io::Result<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: a local buffer of the given length receives the path.
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buf[..len]).into())
}

enum Event {
    /// A pipe ended: its kept bytes, or None after a read error.
    End(usize, Option<Vec<u8>>),
    Overflow,
}

/// Runs image with args inside a new kill-on-close Job (see [`launcher::spawn_quiet`]). An error means no child was
/// started; once it has started, every outcome is a [`Ran`].
pub fn run_bounded(image: &Path, args: &[&str], bounds: &Bounds) -> io::Result<Ran> {
    let mut child = launcher::spawn_quiet(image, args)?;
    let deadline = Instant::now() + bounds.deadline;
    let (tx, rx) = mpsc::channel();
    let out = bounds.out.map_or((0, false), |cap| (cap, true));
    read_capped(child.stdout.take(), 0, out, tx.clone());
    read_capped(child.stderr.take(), 1, (bounds.err, false), tx);
    let mut ends: [Option<Option<Vec<u8>>>; 2] = [None, None];
    let mut why = collect(&rx, &mut ends, deadline).err();
    let left = deadline.saturating_duration_since(Instant::now());
    if why.is_none() && !process::wait(child.process(), left).unwrap_or(false) {
        why = Some(Cause::Deadline);
    }
    // Terminating also ends descendants that outlived a normal exit; then the Job must be empty within the window.
    let _ = child.job().terminate();
    let until = Instant::now() + bounds.reap;
    if child.job().wait_empty(until) != Some(true) || collect(&rx, &mut ends, until).is_err() {
        return Ok(Ran::NotReaped);
    }
    let [Some(Some(out)), Some(Some(err))] = ends else {
        return Ok(Ran::NotReaped);
    };
    Ok(match (why, process::exit_code(child.process())) {
        (None, Some(code)) => Ran::Exited { code, out, err },
        (why, _) => Ran::Stopped(why.unwrap_or(Cause::Failed)),
    })
}

/// Waits until both pipes have ended or until; the first overflow, read error or timeout stops the wait.
fn collect(
    rx: &Receiver<Event>,
    ends: &mut [Option<Option<Vec<u8>>>; 2],
    until: Instant,
) -> Result<(), Cause> {
    while ends.iter().any(Option::is_none) {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Event::End(i, kept)) => {
                let failed = kept.is_none();
                ends[i] = Some(kept);
                if failed {
                    return Err(Cause::Failed);
                }
            }
            Ok(Event::Overflow) => return Err(Cause::Overflow),
            Err(_) => return Err(Cause::Deadline),
        }
    }
    Ok(())
}

/// Reads one pipe to its end on its own thread, keeping at most cap bytes. With fail set, the first byte past cap
/// reports an overflow; the pipe is still read to its end so the child never blocks on it.
fn read_capped(pipe: Option<File>, which: usize, (cap, fail): (usize, bool), tx: Sender<Event>) {
    thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            let _ = tx.send(Event::End(which, None));
            return;
        };
        let mut kept = Vec::new();
        let mut over = false;
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let room = cap - kept.len();
                    if n > room && fail && !over {
                        over = true;
                        let _ = tx.send(Event::Overflow);
                    }
                    if !over {
                        kept.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
                Err(_) => {
                    let _ = tx.send(Event::End(which, None));
                    return;
                }
            }
        }
        let _ = tx.send(Event::End(which, Some(kept)));
    });
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::windows::io::OwnedHandle;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE,
    };

    use super::*;

    /// The `child_fixture` example of this crate: `cargo test` builds it into `<profile>\examples`, and the profile
    /// directory is an ancestor of this test binary.
    fn fixture() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        exe.ancestors()
            .map(|dir| dir.join(r"examples\child_fixture.exe"))
            .find(|path| path.is_file())
            .expect("the child_fixture example was not built (cargo test builds examples)")
    }

    fn bounds(out: Option<usize>, deadline_ms: u64) -> Bounds {
        Bounds {
            out,
            err: 16,
            deadline: Duration::from_millis(deadline_ms),
            reap: Duration::from_secs(2),
        }
    }

    fn run(args: &[&str], bounds: &Bounds) -> Ran {
        run_bounded(&fixture(), args, bounds).unwrap()
    }

    #[test]
    fn the_system_directory_holds_curl() {
        let dir = system_dir().unwrap();
        let name = dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase();
        assert_eq!(name, "system32");
        assert!(dir.is_absolute() && dir.is_dir());
    }

    #[test]
    fn an_exit_keeps_capped_output_and_its_code() {
        let ran = run(&["print", "64", "40", "7"], &bounds(Some(64), 20_000));
        assert_eq!(
            ran,
            Ran::Exited {
                code: 7,
                out: vec![b'o'; 64],
                err: vec![b'e'; 16],
            }
        );
        let ran = run(&["print", "64", "0", "0"], &bounds(None, 20_000));
        assert!(matches!(ran, Ran::Exited { code: 0, ref out, .. } if out.is_empty()));
    }

    #[test]
    fn stdout_past_its_cap_stops_the_tree() {
        let ran = run(&["print", "65", "0", "0"], &bounds(Some(64), 20_000));
        assert_eq!(ran, Ran::Stopped(Cause::Overflow));
        let ran = run(&["print", "200000", "0", "0"], &bounds(Some(64), 20_000));
        assert_eq!(ran, Ran::Stopped(Cause::Overflow));
    }

    #[test]
    fn the_deadline_stops_the_child_and_its_descendants() {
        let start = Instant::now();
        assert_eq!(
            run(&["sleep", "60000"], &bounds(Some(64), 500)),
            Ran::Stopped(Cause::Deadline)
        );
        // A descendant holding the stdout pipe keeps the run open until the deadline ends the whole Job.
        assert_eq!(
            run(&["tree", "60000"], &bounds(Some(64), 500)),
            Ran::Stopped(Cause::Deadline)
        );
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn a_pipe_held_outside_the_job_is_not_reaped() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-roots/sandbox-child-hold");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let note = dir.join("hold.txt");
        let arg = note.to_str().unwrap().to_owned();
        let image = fixture();
        let runner =
            thread::spawn(move || run_bounded(&image, &["hold", &arg], &bounds(Some(64), 3000)));
        let start = Instant::now();
        let text = loop {
            match fs::read_to_string(&note) {
                Ok(text) if text.ends_with('\n') => break text,
                _ if start.elapsed() < Duration::from_secs(20) => {
                    thread::sleep(Duration::from_millis(20))
                }
                _ => panic!("the fixture did not write its note"),
            }
        };
        let mut parts = text.split_whitespace().map(|p| p.parse::<usize>().unwrap());
        let (pid, value) = (parts.next().unwrap() as u32, parts.next().unwrap());
        // SAFETY: a fresh handle to the fixture with duplicate access only; owned and closed below.
        let source =
            super::super::owned(unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) }).unwrap();
        let mut copy: HANDLE = null_mut();
        // SAFETY: duplicates the fixture's stdout write end into this process; the copy is owned below.
        let done = unsafe {
            DuplicateHandle(
                std::os::windows::io::AsRawHandle::as_raw_handle(&source),
                value as HANDLE,
                GetCurrentProcess(),
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(done, 0);
        let held: OwnedHandle = super::super::owned(copy).unwrap();
        assert_eq!(runner.join().unwrap().unwrap(), Ran::NotReaped);
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }
}

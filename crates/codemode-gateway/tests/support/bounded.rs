//! Bounded commands for non-interactive synthetic controls. File capture avoids
//! reader threads or an EOF dependency on copies of an inherited writer.
use std::fs::File;
use std::io::{Read, Seek};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::PrivateRoot;

pub struct ChildOwner(pub std::process::Child);

impl std::ops::Deref for ChildOwner {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ChildOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl ChildOwner {
    pub fn wait_until(&mut self, end: Instant) -> Option<std::process::ExitStatus> {
        while Instant::now() < end {
            match self.0.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for ChildOwner {
    fn drop(&mut self) {
        if let Ok(Some(_)) = self.0.try_wait() {
            return;
        }
        let kill = self.0.kill();
        if self
            .wait_until(Instant::now() + Duration::from_secs(3))
            .is_none()
        {
            let msg = if kill.is_ok() {
                b"test child exit unobserved\n".as_slice()
            } else {
                b"test child termination failed\n".as_slice()
            };
            let _ = std::io::Write::write_all(&mut std::io::stderr(), msg);
            if !std::thread::panicking() {
                panic!("test child cleanup incomplete");
            }
        }
    }
}

pub fn run(root: &PrivateRoot, command: &mut Command, end: Instant) -> Output {
    static ID: AtomicUsize = AtomicUsize::new(0);
    let capture = || {
        let no = ID.fetch_add(1, Ordering::Relaxed);
        File::create_new(root.join(format!("capture-{no}.tmp"))).expect("private bounded capture")
    };
    let stdout = capture();
    let stderr = capture();
    command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().unwrap())
        .stderr(stderr.try_clone().unwrap());
    assert!(Instant::now() < end);
    let mut child = ChildOwner(command.spawn().expect("start fixed test command"));
    // Raised until this child's exit is positively observed: any panic below preserves the root.
    root.uncertain.fetch_add(1, Ordering::SeqCst);
    let status = loop {
        assert!(
            Instant::now() < end,
            "test command did not exit within bound"
        );
        assert!(
            stdout.metadata().unwrap().len() <= 65536 && stderr.metadata().unwrap().len() <= 4096,
            "excess output"
        );
        if let Some(status) = child.0.try_wait().expect("observe test command") {
            root.uncertain.fetch_sub(1, Ordering::SeqCst);
            break status;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let read = |mut f: File, cap: u64| {
        f.rewind().unwrap();
        let mut out = Vec::new();
        f.take(cap + 1).read_to_end(&mut out).unwrap();
        assert!(
            Instant::now() < end && out.len() as u64 <= cap,
            "test output exceeded bound"
        );
        out
    };
    Output {
        status,
        stdout: read(stdout, 65536),
        stderr: read(stderr, 4096),
    }
}

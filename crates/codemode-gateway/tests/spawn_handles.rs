//! AC-4 (m2-followups L3): a child started through the shared spawn function inherits exactly its three standard
//! handles. Harness-free: the executable re-runs itself as a single-threaded probe ("--probe"). The parent plants
//! three pipe read ends, each pre-loaded with its own random token (A: inheritable, created here; B: an inheritable
//! duplicate of another pipe's read end; C: not inheritable), starts the probe through the shared function and, as the
//! control, through Tokio's default inheritance, and reads which tokens the probe can see at any handle value.
//!
//! The only unsafe code is the synthetic-handle setup (the inherit flag on this test's own pipe handles) and the one
//! test-local Kernel32 declaration of PeekNamedPipe, a read-only query that consumes nothing.
#![allow(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use codemode_gateway::spawn::{self, Failure, Kind, Slot, Spec};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;
use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};

/// The probe scans handle values 4, 8, ... up to this bound; every planted value must be below it.
const SCAN_END: usize = 0x4000;
/// One test case: it gets the shared runtime and reports why it failed.
type Case = fn(&tokio::runtime::Runtime) -> Result<(), String>;
/// The external cap on one probe run.
const CAP: Duration = Duration::from_secs(20);
/// The bound on observing an exit after a termination request on a failed run.
const CLEANUP: Duration = Duration::from_secs(3);

// Reviewed: one read-only query. It succeeds only on a pipe and consumes nothing; with no concurrent reader it
// cannot block on a synchronous handle.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn PeekNamedPipe(
        pipe: *mut c_void,
        buffer: *mut c_void,
        size: u32,
        read: *mut u32,
        available: *mut u32,
        left: *mut u32,
    ) -> i32;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--probe") => std::process::exit(probe(&args[2..])),
        // Synthetic misbehaviour, each with a finite self-limit: never answers; answers and then does not exit.
        Some("--probe-hang") => {
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(0);
        }
        Some("--probe-linger") => {
            let code = probe(&args[2..]);
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(code);
        }
        _ => {}
    }
    keep_received_handles();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cases: [(&str, Case); 8] = [
        ("control_spawn_leaks_a_and_b_but_not_c", control_leaks),
        (
            "core_style_child_sees_none_of_the_planted_handles",
            core_style,
        ),
        (
            "server_style_child_sees_none_of_the_planted_handles",
            server_style,
        ),
        ("a_refused_holds_check_runs_no_probe_code", refused_holds),
        ("a_missing_executable_creates_nothing", missing_executable),
        (
            "the_planted_handles_are_unchanged_afterwards",
            unchanged_afterwards,
        ),
        (
            "an_expired_shared_probe_is_terminated_and_observed_through_its_own_handle",
            shared_expiry,
        ),
        (
            "an_expired_control_probe_is_terminated_and_observed_through_its_own_handle",
            control_expiry,
        ),
    ];
    println!("running {} tests", cases.len());
    let mut failed = 0;
    for (name, case) in cases {
        match case(&runtime) {
            Ok(()) => println!("test {name} ... ok"),
            Err(why) => {
                failed += 1;
                println!("test {name} ... FAILED\n    {why}");
            }
        }
    }
    println!(
        "\ntest result: {}. {} passed; {failed} failed; 0 ignored",
        if failed == 0 { "ok" } else { "FAILED" },
        cases.len() - failed
    );
    std::process::exit(i32::from(failed != 0));
}

// ------------------------------------------------------------------ the probe (child side)

/// Single-threaded and in a fixed order: marker, one stdin line, the handle scan, the report, the stderr write.
fn probe(args: &[String]) -> i32 {
    let [marker, tokens @ ..] = args else {
        return 2;
    };
    if std::fs::write(marker, b"ran").is_err() {
        return 2;
    }
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return 2;
    }
    let mut report = String::new();
    for value in (4..=SCAN_END).step_by(4) {
        let mut buffer = [0u8; 32];
        let mut read = 0u32;
        // SAFETY: the buffer and the out pointer are live locals of the stated size; the call only reads a pipe's
        // pending bytes (it never consumes them) and fails for any other object or an invalid value.
        let ok = unsafe {
            PeekNamedPipe(
                value as *mut c_void,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            continue;
        }
        for (name, token) in ["A", "B", "C"].iter().zip(tokens) {
            if &buffer[..read as usize] == token.as_bytes() {
                report.push_str(&format!("found {name} {value}\n"));
            }
        }
    }
    let stderr_handle = io::stderr().as_raw_handle() as usize;
    let stderr_valid = stderr_handle != 0 && stderr_handle != usize::MAX;
    let stderr_ok = io::stderr().write_all(b"probe stderr\n").is_ok();
    let mut out = io::stdout().lock();
    let wrote = write!(
        out,
        "{report}stderr {}\necho {}\n",
        stderr_valid && stderr_ok,
        line.trim_end()
    )
    .and_then(|()| out.flush());
    i32::from(wrote.is_err())
}

// ------------------------------------------------------------------ the planted handles (parent side)

struct Planted {
    /// Keeps the pipes' write ends open so each read end holds its token.
    _writers: Vec<std::io::PipeWriter>,
    a: OwnedHandle,
    /// B's source read end (not inheritable) and its inheritable duplicate.
    _b_source: OwnedHandle,
    b: OwnedHandle,
    c: OwnedHandle,
    tokens: [String; 3],
}

fn token(tag: char) -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::process::id().into());
    format!("tok{:016x}{tag}", hasher.finish())
}

/// The control's default inheritance would also pass on what this process itself inherited. The probe's query blocks on
/// such a pipe while another process reads it, so the planted handles are the only ones left to inherit.
fn keep_received_handles() {
    for value in (4..=SCAN_END).step_by(4) {
        // SAFETY: only the inherit flag of whatever this process holds at the value; it fails for an unused value.
        let _ = unsafe {
            SetHandleInformation(
                HANDLE(value as *mut c_void),
                HANDLE_FLAG_INHERIT.0,
                HANDLE_FLAGS(0),
            )
        };
    }
}

fn make_inheritable(handle: &OwnedHandle) -> io::Result<()> {
    // SAFETY: only the inherit flag of a handle this test owns and keeps open for the whole call.
    unsafe {
        SetHandleInformation(
            HANDLE(handle.as_raw_handle()),
            HANDLE_FLAG_INHERIT.0,
            HANDLE_FLAG_INHERIT,
        )
    }
    .map_err(io::Error::from)
}

fn loaded_pipe(token: &str, writers: &mut Vec<std::io::PipeWriter>) -> io::Result<OwnedHandle> {
    let (read, mut write) = io::pipe()?;
    write.write_all(token.as_bytes())?;
    writers.push(write);
    Ok(OwnedHandle::from(read))
}

fn plant() -> Result<Planted, String> {
    let tokens = [token('A'), token('B'), token('C')];
    let mut writers = Vec::new();
    let go = |e: io::Error| format!("plant: {e}");
    let a = loaded_pipe(&tokens[0], &mut writers).map_err(go)?;
    make_inheritable(&a).map_err(go)?;
    let b_source = loaded_pipe(&tokens[1], &mut writers).map_err(go)?;
    let b = b_source.try_clone().map_err(go)?;
    make_inheritable(&b).map_err(go)?;
    let c = loaded_pipe(&tokens[2], &mut writers).map_err(go)?;
    let planted = Planted {
        _writers: writers,
        a,
        _b_source: b_source,
        b,
        c,
        tokens,
    };
    for (name, value) in planted.values() {
        if value >= SCAN_END {
            return Err(format!("planted {name} at {value} is outside the scan"));
        }
    }
    Ok(planted)
}

impl Planted {
    fn values(&self) -> [(&'static str, usize); 3] {
        [
            ("A", self.a.as_raw_handle() as usize),
            ("B", self.b.as_raw_handle() as usize),
            ("C", self.c.as_raw_handle() as usize),
        ]
    }
}

// ------------------------------------------------------------------ running the probe

struct Seen {
    /// (name, value) of each planted token the probe found.
    found: Vec<(String, usize)>,
    echoed: Option<String>,
    stderr_ok: bool,
}

fn parse(out: &str) -> Seen {
    let mut seen = Seen {
        found: Vec::new(),
        echoed: None,
        stderr_ok: false,
    };
    for line in out.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["found", name, value] => seen
                .found
                .push((name.to_owned(), value.parse().unwrap_or(0))),
            ["stderr", ok] => seen.stderr_ok = ok == "true",
            ["echo", ref rest @ ..] => seen.echoed = Some(rest.join(" ")),
            _ => {}
        }
    }
    seen
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("spawn_handles");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let marker = dir.join(name);
    let _ = std::fs::remove_file(&marker);
    marker
}

fn probe_args<'a>(mode: Mode, marker: &'a str, planted: &'a Planted) -> Vec<&'a str> {
    let mut args = vec![mode.flag(), marker];
    args.extend(planted.tokens.iter().map(String::as_str));
    args
}

/// What the probe child does: the normal exchange, never answering, or answering and then not exiting. The two
/// misbehaving modes are synthetic and exist only to expire the deadline of the parent's probe run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    /// Sleeps without reading stdin or writing anything.
    Hang,
    /// Answers like Normal, then sleeps instead of exiting.
    Linger,
}

impl Mode {
    fn flag(self) -> &'static str {
        match self {
            Self::Normal => "--probe",
            Self::Hang => "--probe-hang",
            Self::Linger => "--probe-linger",
        }
    }
}

/// A failed probe run. `ended` is true only when the child is known to be gone: there was none, or the
/// termination request through its own handle was followed by an observed exit within [`CLEANUP`].
struct Fail {
    why: String,
    ended: bool,
}

impl From<String> for Fail {
    fn from(why: String) -> Self {
        Self { why, ended: true }
    }
}

impl From<&str> for Fail {
    fn from(why: &str) -> Self {
        why.to_owned().into()
    }
}

impl From<Fail> for String {
    fn from(f: Fail) -> Self {
        format!("{} (child ended: {})", f.why, f.ended)
    }
}

/// Feeds the probe one line and reads its report up to the final `echo` line, before `deadline`. Nothing here waits
/// for the end of the stream, so a child that answers and then lingers is left to the caller's exit wait.
async fn exchange(
    deadline: Instant,
    mut stdin: impl tokio::io::AsyncWrite + Unpin,
    stdout: impl tokio::io::AsyncRead + Unpin,
) -> Result<String, String> {
    let io = async {
        stdin
            .write_all(b"hello\n")
            .await
            .map_err(|e| format!("stdin: {e}"))?;
        stdin.flush().await.map_err(|e| format!("stdin: {e}"))?;
        let mut lines = BufReader::new(stdout);
        let mut out = String::new();
        loop {
            let mut line = String::new();
            let n = lines
                .read_line(&mut line)
                .await
                .map_err(|e| format!("stdout: {e}"))?;
            if n == 0 {
                return Err("stdout ended before the echo line".to_owned());
            }
            out.push_str(&line);
            if line.starts_with("echo ") {
                return Ok(out);
            }
        }
    };
    tokio::time::timeout_at(deadline, io)
        .await
        .map_err(|_| "the probe's I/O passed its deadline".to_owned())?
}

/// Requests termination through the open handle, then observes the exit for at most [`CLEANUP`].
async fn end_shared(child: &mut spawn::Child) -> bool {
    child.start_kill();
    matches!(
        tokio::time::timeout(CLEANUP, child.wait()).await,
        Ok(Ok(()))
    )
}

async fn end_control(child: &mut tokio::process::Child) -> bool {
    let _ = child.start_kill();
    matches!(tokio::time::timeout(CLEANUP, child.wait()).await, Ok(Ok(_)))
}

async fn through_shared(
    kind: Kind,
    kill_on_drop: bool,
    holds: bool,
    mode: Mode,
    cap: Duration,
    marker: &Path,
    planted: &Planted,
) -> Result<Seen, Fail> {
    // One deadline per probe, created at its start: the I/O and the exit wait share what is left of it.
    let deadline = Instant::now() + cap;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let cwd = exe.parent().ok_or("no directory")?;
    let system_root = std::env::var_os("SystemRoot");
    let marker_text = marker.to_string_lossy().into_owned();
    let args = probe_args(mode, &marker_text, planted);
    let spec = Spec {
        exe: &exe,
        args: &args,
        cwd,
        system_root: system_root.as_deref(),
        env: &[],
        kill_on_drop,
    };
    let spawn::Spawned {
        mut child,
        stdin,
        stdout,
    } = spawn::start(kind, &spec, |_| holds).map_err(|f| format!("start refused: {f:?}"))?;
    let result = async {
        let out = exchange(deadline, stdin, stdout).await?;
        match tokio::time::timeout_at(deadline, child.wait()).await {
            Err(_) => Err("the probe did not exit before its deadline".to_owned()),
            Ok(Err(e)) => Err(format!("wait: {e}")),
            Ok(Ok(())) => Ok(out),
        }
    }
    .await;
    match result {
        Ok(out) => Ok(parse(&out)),
        // Success is not confirmed: the child may still run, and its handle is dropped only after this.
        Err(why) => Err(Fail {
            why,
            ended: end_shared(&mut child).await,
        }),
    }
}

async fn through_control(
    mode: Mode,
    cap: Duration,
    marker: &Path,
    planted: &Planted,
) -> Result<Seen, Fail> {
    let deadline = Instant::now() + cap;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let marker_text = marker.to_string_lossy().into_owned();
    let mut command = tokio::process::Command::new(exe);
    command
        .args(probe_args(mode, &marker_text, planted))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| format!("control spawn: {e}"))?;
    let (stdin, stdout) = (
        child.stdin.take().ok_or("no stdin")?,
        child.stdout.take().ok_or("no stdout")?,
    );
    let result = async {
        let out = exchange(deadline, stdin, stdout).await?;
        match tokio::time::timeout_at(deadline, child.wait()).await {
            Err(_) => Err("the control probe did not exit before its deadline".to_owned()),
            Ok(Err(e)) => Err(format!("wait: {e}")),
            Ok(Ok(_)) => Ok(out),
        }
    }
    .await;
    match result {
        Ok(out) => Ok(parse(&out)),
        Err(why) => Err(Fail {
            why,
            ended: end_control(&mut child).await,
        }),
    }
}

// ------------------------------------------------------------------ assertions

fn expect_leak(planted: &Planted, seen: &Seen) -> Result<(), String> {
    let values = planted.values();
    for (name, value) in &values[..2] {
        if !seen.found.iter().any(|(n, v)| n == name && v == value) {
            return Err(format!(
                "the control probe did not find {name} at its own value {value}: {:?}",
                seen.found
            ));
        }
    }
    if seen.found.iter().any(|(n, _)| n == "C") {
        return Err("the control probe found the non-inheritable C".into());
    }
    Ok(())
}

fn expect_clean(seen: &Seen, marker: &Path) -> Result<(), String> {
    if !seen.found.is_empty() {
        return Err(format!(
            "a planted token reached the child: {:?}",
            seen.found
        ));
    }
    if seen.echoed.as_deref() != Some("hello") {
        return Err(format!(
            "the stdin line did not round-trip: {:?}",
            seen.echoed
        ));
    }
    if !seen.stderr_ok {
        return Err("the stderr write failed".into());
    }
    if !marker.exists() {
        return Err("the probe's marker is missing: the child never ran".into());
    }
    Ok(())
}

fn control_leaks(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    let planted = plant()?;
    let marker = scratch("control-before");
    let seen = rt.block_on(through_control(Mode::Normal, CAP, &marker, &planted))?;
    expect_leak(&planted, &seen)
}

fn styled(
    rt: &tokio::runtime::Runtime,
    kind: Kind,
    kill_on_drop: bool,
    name: &str,
) -> Result<(), String> {
    let planted = plant()?;
    let marker = scratch(name);
    let seen = rt.block_on(through_shared(
        kind,
        kill_on_drop,
        true,
        Mode::Normal,
        CAP,
        &marker,
        &planted,
    ))?;
    expect_clean(&seen, &marker)?;
    match spawn::occupied(kind) {
        None => Ok(()),
        Some(_) => Err("a slot is occupied after a clean start".into()),
    }
}

fn core_slot() -> Slot {
    Slot::new(0).expect("core slot 0")
}

fn core_style(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    styled(rt, Kind::Core(core_slot()), false, "core-style")
}

fn server_style(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    let first = Slot::new(0).ok_or("no server slot")?;
    styled(rt, Kind::Server(first), true, "server-style")
}

fn refused_holds(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    let planted = plant()?;
    let marker = scratch("refused");
    match rt.block_on(through_shared(
        Kind::Core(core_slot()),
        false,
        false,
        Mode::Normal,
        CAP,
        &marker,
        &planted,
    )) {
        Err(f) if f.why == format!("start refused: {:?}", Failure::Job) => {}
        Err(f) => return Err(format!("unexpected outcome: {}", f.why)),
        Ok(_) => return Err("the start succeeded although holds refused".into()),
    }
    if marker.exists() {
        return Err("the refused child ran probe code".into());
    }
    // The signaled process object itself is asserted by the spawn.rs unit tests (it needs a handle this test must not
    // touch); here the slot stays empty, which the guard only allows after an observed exit.
    match spawn::occupied(Kind::Core(core_slot())) {
        None => Ok(()),
        Some(_) => Err("the slot is occupied after an observed exit".into()),
    }
}

fn missing_executable(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    let planted = plant()?;
    let exe = scratch("missing").with_extension("exe");
    let cwd = exe.parent().ok_or("no directory")?.to_owned();
    let spec = Spec {
        exe: &exe,
        args: &[],
        cwd: &cwd,
        system_root: None::<&std::ffi::OsStr>,
        env: &[],
        kill_on_drop: false,
    };
    let _runtime = rt.enter();
    let _ = &planted;
    match spawn::start(Kind::Core(core_slot()), &spec, |_| true) {
        Err(Failure::Failed) => {}
        Err(other) => return Err(format!("unexpected failure {other:?}")),
        Ok(_) => return Err("a missing executable started".into()),
    }
    match spawn::occupied(Kind::Core(core_slot())) {
        None => Ok(()),
        Some(_) => Err("the slot is occupied after a creation failure".into()),
    }
}

/// After every spawn above, the control child still finds A and B and not C: the shared function touched no flag.
fn unchanged_afterwards(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    let planted = plant()?;
    let marker = scratch("control-after");
    let before = planted.values();
    let seen = rt.block_on(async {
        let between = scratch("between");
        let shared = through_shared(
            Kind::Core(core_slot()),
            false,
            true,
            Mode::Normal,
            CAP,
            &between,
            &planted,
        )
        .await?;
        expect_clean(&shared, &between)?;
        through_control(Mode::Normal, CAP, &marker, &planted).await
    })?;
    if planted.values() != before {
        return Err("a planted handle value changed".into());
    }
    expect_leak(&planted, &seen)
}

/// T5-1: a probe that never answers (I/O deadline) and one that answers but does not exit (exit-wait deadline) each
/// end with the deadline error, one termination request through the run's own child handle and an observed exit within
/// CLEANUP; the child then no longer exists. Without the termination request the sleeping child outlives CLEANUP,
/// `ended` is false and this fails.
fn expiry(rt: &tokio::runtime::Runtime, shared: bool) -> Result<(), String> {
    for (mode, cap, branch) in [
        (
            Mode::Hang,
            Duration::from_secs(1),
            "I/O passed its deadline",
        ),
        (
            Mode::Linger,
            Duration::from_secs(3),
            "did not exit before its deadline",
        ),
    ] {
        let planted = plant()?;
        let marker = scratch(if shared {
            "expiry-shared"
        } else {
            "expiry-control"
        });
        let started = std::time::Instant::now();
        let outcome = rt.block_on(async {
            if shared {
                through_shared(
                    Kind::Core(core_slot()),
                    false,
                    true,
                    mode,
                    cap,
                    &marker,
                    &planted,
                )
                .await
                .map(|_| ())
            } else {
                through_control(mode, cap, &marker, &planted)
                    .await
                    .map(|_| ())
            }
        });
        let Err(fail) = outcome else {
            return Err("a probe that never finishes was reported as a success".into());
        };
        if !fail.why.contains(branch) {
            return Err(format!(
                "the wrong deadline branch ended the run: {}",
                fail.why
            ));
        }
        if !fail.ended {
            return Err(format!(
                "no exit was observed after the termination request: {}",
                fail.why
            ));
        }
        let elapsed = started.elapsed();
        if elapsed >= cap + CLEANUP + Duration::from_secs(5) {
            return Err(format!(
                "the run was not bounded by one deadline: {elapsed:?}"
            ));
        }
        if shared && spawn::occupied(Kind::Core(core_slot())).is_some() {
            return Err("a slot is occupied after a probe the test ended itself".into());
        }
    }
    Ok(())
}

fn shared_expiry(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    expiry(rt, true)
}

fn control_expiry(rt: &tokio::runtime::Runtime) -> Result<(), String> {
    expiry(rt, false)
}

//! R4 (m2-followups L3): the only place the Gateway creates a child process. Both children (the core and synth) are
//! started with a raw `CreateProcessW` whose `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` names exactly their three standard
//! handles, created suspended, checked against the Job, and resumed only when the check passes.
//!
//! The shape follows `codemode-sandbox` `windows/launcher.rs` (the pipe ends, the handle list, the attribute list,
//! the command line and its quoting, the creation mutex) and the child-side checks of `codemode-worker`
//! `mitigation.rs`; the Gateway cannot import them, so it re-implements them with the `windows` crate it already has.
//!
//! One process-wide mutex covers a whole start (it is held across no `await`) and owns the two startup slots: a child
//! whose exit could not be observed after a failed start stays in the slot of its kind until [`reap` sees its
//! process object signaled.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use tokio::process::{ChildStdin, ChildStdout};
use windows::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

/// The bound on the one synchronous observation of a failed start (the `KILL_WAIT` of synth's shutdown).
pub const CLEANUP_WAIT: Duration = Duration::from_secs(1);
/// The exit-detection latency of [`Child::wait`].
const POLL: Duration = Duration::from_millis(20);

/// Which child a start is for; each kind has one startup slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Core,
    Synth,
}

/// What to start. The environment is `SystemRoot` alone, or empty when it is `None`.
pub struct Spec<'a> {
    pub exe: &'a Path,
    pub args: &'a [&'a str],
    pub cwd: &'a Path,
    pub system_root: Option<&'a OsStr>,
    pub kill_on_drop: bool,
}

/// Why a start failed. The failed call never returns a [`Child`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The Job check refused the created child.
    Job,
    /// `ResumeThread` failed.
    Resume,
    /// Anything else, including a slot of this kind that is still occupied.
    Failed,
}

/// A started child: its process handle, the parent-side pipe ends and the process-handle owner.
pub struct Spawned {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
}

/// The owner of a child's process handle: the wait, the kill request and the drop of `tokio::process::Child` that the
/// Gateway used before. The exit code is never read.
pub struct Child {
    process: OwnedHandle,
    kill_on_drop: bool,
    /// Whether the Job check passed before the child was resumed (kept for the slot's terminal-state classification).
    proven: bool,
}

impl Child {
    pub fn raw_handle(&self) -> RawHandle {
        self.process.as_raw_handle()
    }

    /// Resolves `Ok` only when the process object is signaled (the exit is confirmed). It polls every 20 ms and spawns
    /// nothing, so dropping the future leaves nothing behind.
    pub async fn wait(&mut self) -> io::Result<()> {
        loop {
            match wait_raw(self.raw_handle(), 0) {
                WAIT_OBJECT_0 => return Ok(()),
                WAIT_TIMEOUT => tokio::time::sleep(POLL).await,
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }

    /// Requests termination (exit code 1, like Tokio's); the request is not an observation and its error is ignored.
    pub fn start_kill(&mut self) {
        let _ = terminate_raw(self.raw_handle());
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.kill_on_drop {
            let _ = terminate_raw(self.raw_handle());
        }
    }
}

fn wait_raw(process: RawHandle, millis: u32) -> windows::Win32::Foundation::WAIT_EVENT {
    // SAFETY: the handle is open for the call (the caller borrows it from an owner that outlives the call).
    unsafe { WaitForSingleObject(HANDLE(process), millis) }
}

fn terminate_raw(process: RawHandle) -> io::Result<()> {
    // SAFETY: the handle is open for the call; the exit code is a plain number.
    unsafe { TerminateProcess(HANDLE(process), 1) }.map_err(io::Error::from)
}

fn signaled(process: RawHandle, within: Duration) -> bool {
    let millis = u32::try_from(within.as_micros().div_ceil(1000)).unwrap_or(u32::MAX - 1);
    wait_raw(process, millis.min(u32::MAX - 1)) == WAIT_OBJECT_0
}

// ------------------------------------------------------------------ the Win32 seam of the failure cleanup

/// The calls a failed start and the reaper depend on, behind one trait so the unit tests can make each one fail.
pub(crate) trait Os {
    /// Wraps the parent-side pipe ends as Tokio's pipe types (the same blocking-pool wrapper `Command` pipes get).
    fn wrap(
        &self,
        stdin: OwnedHandle,
        stdout: OwnedHandle,
    ) -> io::Result<(ChildStdin, ChildStdout)>;
    fn resume(&self, thread: RawHandle) -> io::Result<()>;
    fn terminate(&self, process: RawHandle) -> io::Result<()>;
    /// Whether the process object is signaled within `within` of real time.
    fn observe(&self, process: RawHandle, within: Duration) -> bool;
}

struct Real;

impl Os for Real {
    fn wrap(
        &self,
        stdin: OwnedHandle,
        stdout: OwnedHandle,
    ) -> io::Result<(ChildStdin, ChildStdout)> {
        Ok((
            ChildStdin::from_std(std::process::ChildStdin::from(stdin))?,
            ChildStdout::from_std(std::process::ChildStdout::from(stdout))?,
        ))
    }

    fn resume(&self, thread: RawHandle) -> io::Result<()> {
        // SAFETY: the handle is the open primary-thread handle of a process this module created suspended.
        match unsafe { ResumeThread(HANDLE(thread)) } {
            // The previous suspend count of a freshly created suspended thread is exactly 1.
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("the thread is still suspended")),
        }
    }

    fn terminate(&self, process: RawHandle) -> io::Result<()> {
        terminate_raw(process)
    }

    fn observe(&self, process: RawHandle, within: Duration) -> bool {
        signaled(process, within)
    }
}

// ------------------------------------------------------------------ the slots and the start

/// The owner of an unreaped startup child, one fixed slot per kind (the Gateway has exactly these two kinds).
#[derive(Default)]
struct Slots {
    core: Option<Child>,
    synth: Option<Child>,
}

impl Slots {
    fn of(&mut self, kind: Kind) -> &mut Option<Child> {
        match kind {
            Kind::Core => &mut self.core,
            Kind::Synth => &mut self.synth,
        }
    }
}

fn lock(slots: &Mutex<Slots>) -> MutexGuard<'_, Slots> {
    // A poisoned lock is used as is: an unwind in a start leaves the slots as its guard deposited them.
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` with the Win32 seam and the slots of this process.
#[cfg(not(test))]
fn with_os<R>(f: impl FnOnce(&dyn Os, &Mutex<Slots>) -> R) -> R {
    static SLOTS: Mutex<Slots> = Mutex::new(Slots {
        core: None,
        synth: None,
    });
    f(&Real, &SLOTS)
}

// Unit tests get their own slots and Win32 seam per test thread, so parallel tests never share an owner.
#[cfg(test)]
thread_local!(static OS: std::cell::RefCell<Option<std::rc::Rc<dyn Os>>> = const { std::cell::RefCell::new(None) });

// The slots are borrowed for the call only, so no allocation is leaked. A slot still occupied when its thread ends is
// dropped there, which closes the handle but is not an observed exit: tests empty them with a real `reap`.
#[cfg(test)]
thread_local!(static SLOTS: Mutex<Slots> = const { Mutex::new(Slots { core: None, synth: None }) });

#[cfg(test)]
fn with_os<R>(f: impl FnOnce(&dyn Os, &Mutex<Slots>) -> R) -> R {
    let fake = OS.with(|o| o.borrow().clone());
    SLOTS.with(|slots| match fake {
        Some(os) => f(&*os, slots),
        None => f(&Real, slots),
    })
}

/// Whether the slot of `kind` holds an unreaped startup child, and if so whether its Job membership was proven (the Job
/// check passed before the failure) or not.
pub fn occupied(kind: Kind) -> Option<bool> {
    with_os(|_, slots| lock(slots).of(kind).as_ref().map(|c| c.proven))
}

/// Starts a child. `holds` is the Job check, run on the still-suspended process; only a child it accepts is resumed.
pub fn start(
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
) -> Result<Spawned, Failure> {
    with_os(|os, slots| start_with(os, slots, kind, spec, holds))
}

/// Requests termination of every occupied slot and observes the process objects against one deadline of `total` from
/// the call (the lock acquisition and each wait draw on the same budget); only a signaled object empties its slot.
pub fn reap(total: Duration) {
    with_os(|os, slots| reap_with(os, slots, total));
}

fn start_with(
    os: &dyn Os,
    slots: &Mutex<Slots>,
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
) -> Result<Spawned, Failure> {
    let mut held = lock(slots);
    let slot = held.of(kind);
    if slot.is_some() {
        return Err(Failure::Failed);
    }
    let ends = std_ends().map_err(|_| Failure::Failed)?;
    let (process, thread) = create(spec, &ends.child).map_err(|_| Failure::Failed)?;
    let (process_handle, thread_handle) = (process.as_raw_handle(), thread.as_raw_handle());
    // From here the guard owns the process, the thread and the wrapped ends through every return and unwind.
    let mut guard = Guard {
        os,
        slot,
        process: Some(process),
        _thread: thread,
        ends: None,
        kill_on_drop: spec.kill_on_drop,
        proven: false,
    };
    let StdEnds {
        stdin,
        stdout,
        child,
    } = ends;
    drop(child);
    guard.ends = Some(os.wrap(stdin, stdout).map_err(|_| Failure::Failed)?);
    if !holds(process_handle) {
        return Err(Failure::Job);
    }
    guard.proven = true;
    os.resume(thread_handle).map_err(|_| Failure::Resume)?;
    guard.finish().ok_or(Failure::Failed)
}

/// The owner of a created, not yet handed over child. Dropping it before `finish` (a refused check, a failed step or an
/// unwind) requests termination and observes the process object for at most [`CLEANUP_WAIT`]: an observed exit closes
/// the handles; otherwise the process handle moves into the slot of its kind, borrowed from the held lock.
struct Guard<'a> {
    os: &'a dyn Os,
    slot: &'a mut Option<Child>,
    process: Option<OwnedHandle>,
    /// Held open (and closed on drop) so the suspended primary thread's handle never outlives the guard.
    _thread: OwnedHandle,
    ends: Option<(ChildStdin, ChildStdout)>,
    kill_on_drop: bool,
    proven: bool,
}

impl Guard<'_> {
    fn finish(&mut self) -> Option<Spawned> {
        let (stdin, stdout) = self.ends.take()?;
        let process = self.process.take()?;
        Some(Spawned {
            child: Child {
                process,
                kill_on_drop: self.kill_on_drop,
                proven: true,
            },
            stdin,
            stdout,
        })
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let Some(process) = self.process.take() else {
            return;
        };
        let raw = process.as_raw_handle();
        let _ = self.os.terminate(raw);
        if self.os.observe(raw, CLEANUP_WAIT) {
            return;
        }
        // The slot is empty: a start refuses before creating anything when its kind is occupied.
        *self.slot = Some(Child {
            process,
            kill_on_drop: self.kill_on_drop,
            proven: self.proven,
        });
    }
}

fn reap_with(os: &dyn Os, slots: &Mutex<Slots>, total: Duration) {
    let deadline = Instant::now() + total;
    let mut held = loop {
        match slots.try_lock() {
            Ok(held) => break held,
            Err(TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return,
        }
    };
    let Slots { core, synth } = &mut *held;
    for child in [&mut *core, &mut *synth].into_iter().flatten() {
        let _ = os.terminate(child.raw_handle());
    }
    for slot in [core, synth] {
        let left = deadline.saturating_duration_since(Instant::now());
        if slot
            .as_ref()
            .is_some_and(|c| os.observe(c.raw_handle(), left))
        {
            *slot = None;
        }
    }
}

// ------------------------------------------------------------------ creation

/// The three standard-stream ends for the child and the two parent-side ends. Only the child-side ends are made
/// inheritable, and only after the pipes exist.
struct StdEnds {
    stdin: OwnedHandle,
    stdout: OwnedHandle,
    /// stdin read end, stdout write end, NUL for stderr, in the order of the handle list.
    child: [OwnedHandle; 3],
}

fn std_ends() -> io::Result<StdEnds> {
    // std's pipe is `CreatePipe` with no security attributes: neither end of either pipe is inheritable.
    let (stdin_read, stdin_write) = io::pipe()?;
    let (stdout_read, stdout_write) = io::pipe()?;
    let nul = OpenOptions::new().write(true).open("NUL")?;
    let child = [
        OwnedHandle::from(stdin_read),
        OwnedHandle::from(stdout_write),
        OwnedHandle::from(nul),
    ];
    for end in &child {
        // SAFETY: only the inherit flag of a handle this function owns and keeps open for the call.
        unsafe {
            SetHandleInformation(
                HANDLE(end.as_raw_handle()),
                HANDLE_FLAG_INHERIT.0,
                HANDLE_FLAG_INHERIT,
            )
        }?;
    }
    Ok(StdEnds {
        stdin: OwnedHandle::from(stdin_write),
        stdout: OwnedHandle::from(stdout_read),
        child,
    })
}

/// `CreateProcessW` suspended with the handle list holding exactly the three child-side ends.
fn create(spec: &Spec<'_>, child: &[OwnedHandle; 3]) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let handles: [HANDLE; 3] = child.each_ref().map(|h| HANDLE(h.as_raw_handle()));
    let mut attributes = AttributeList::handle_list(&handles)?;
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        info.StartupInfo.hStdInput,
        info.StartupInfo.hStdOutput,
        info.StartupInfo.hStdError,
    ] = handles;
    info.lpAttributeList = attributes.ptr();
    let app = wide(spec.exe.as_os_str());
    let mut command = command_line(spec.exe.as_os_str(), spec.args);
    let env = env_block(spec.system_root);
    let cwd = wide(spec.cwd.as_os_str());
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: every string is a NUL-terminated local buffer and the attribute list and its value array outlive the
    // call. The handle list is the only way the child inherits anything: exactly the three listed ends.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            Some(env.as_ptr().cast()),
            PCWSTR(cwd.as_ptr()),
            (&raw const info).cast(),
            &mut pi,
        )
    }?;
    // SAFETY: the successful call returned two handles that nothing else owns.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess.0),
            OwnedHandle::from_raw_handle(pi.hThread.0),
        )
    })
}

/// An initialized attribute list holding one `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`; the lifetime ties the value slice to
/// the list, and `DeleteProcThreadAttributeList` runs on drop.
struct AttributeList<'a> {
    buf: Vec<usize>,
    _values: PhantomData<&'a [HANDLE]>,
}

impl<'a> AttributeList<'a> {
    fn handle_list(values: &'a [HANDLE]) -> io::Result<Self> {
        let mut size = 0usize;
        // SAFETY: a sizing call; ERROR_INSUFFICIENT_BUFFER is its normal failure and the size is what matters.
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
        let mut buf = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        // SAFETY: an aligned buffer of at least the reported size.
        unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }?;
        let mut me = Self {
            buf,
            _values: PhantomData,
        };
        // SAFETY: the initialized list and a value array that outlives it (the lifetime `'a`).
        unsafe {
            UpdateProcThreadAttribute(
                me.ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(values.as_ptr().cast()),
                size_of_val(values),
                None,
                None,
            )
        }?;
        Ok(me)
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.buf.as_mut_ptr().cast())
    }
}

impl Drop for AttributeList<'_> {
    fn drop(&mut self) {
        // SAFETY: only an initialized list exists, and it is deleted once.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) }
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// `SystemRoot=<value>` or an empty block, each ended by the block's double NUL.
fn env_block(system_root: Option<&OsStr>) -> Vec<u16> {
    match system_root {
        Some(value) => "SystemRoot="
            .encode_utf16()
            .chain(value.encode_wide())
            .chain([0, 0])
            .collect(),
        None => vec![0, 0],
    }
}

/// `"exe" arg ...` (NUL ended): the path is always quoted, an argument by the MSVC rules.
fn command_line(exe: &OsStr, args: &[&str]) -> Vec<u16> {
    let mut line: Vec<u16> = "\""
        .encode_utf16()
        .chain(exe.encode_wide())
        .chain("\"".encode_utf16())
        .collect();
    for arg in args {
        line.push(u16::from(b' '));
        line.extend(quote(arg).encode_utf16());
    }
    line.push(0);
    line
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// The Win32 seam fake and fixtures shared by the unit tests of this module, run.rs and downstream.rs.
#[cfg(test)]
pub(crate) mod testing {
    use std::os::windows::io::BorrowedHandle;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    /// How the fake answers the bounded observation of an exit.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Observe {
        /// The real wait on the process object.
        Real,
        /// Never signaled, at once.
        Never,
        /// Never signaled, after sleeping the whole bound (a wait that times out).
        Stall,
    }

    /// Every call is real except what the fields make fail; each call is counted.
    pub struct Fake {
        pub fail_wrap: bool,
        pub fail_resume: bool,
        pub fail_terminate: bool,
        pub panic_resume: AtomicBool,
        pub observe: Observe,
        pub wraps: AtomicU32,
        pub terminates: AtomicU32,
        pub observed: Mutex<Vec<Duration>>,
        /// A duplicate of every process handle a termination was requested for, to read its state afterwards.
        pub seen: Mutex<Vec<OwnedHandle>>,
    }

    impl Fake {
        pub fn new(observe: Observe) -> Self {
            Self {
                fail_wrap: false,
                fail_resume: false,
                fail_terminate: false,
                panic_resume: AtomicBool::new(false),
                observe,
                wraps: AtomicU32::new(0),
                terminates: AtomicU32::new(0),
                observed: Mutex::default(),
                seen: Mutex::default(),
            }
        }

        pub fn wraps(&self) -> u32 {
            self.wraps.load(Ordering::SeqCst)
        }

        pub fn terminates(&self) -> u32 {
            self.terminates.load(Ordering::SeqCst)
        }

        pub fn observed(&self) -> Vec<Duration> {
            self.observed.lock().unwrap().clone()
        }

        /// Whether the process object of the nth terminated process is signaled right now.
        pub fn exited(&self, n: usize) -> bool {
            wait_raw(self.seen.lock().unwrap()[n].as_raw_handle(), 0) == WAIT_OBJECT_0
        }
    }

    impl Os for Fake {
        fn wrap(
            &self,
            stdin: OwnedHandle,
            stdout: OwnedHandle,
        ) -> io::Result<(ChildStdin, ChildStdout)> {
            self.wraps.fetch_add(1, Ordering::SeqCst);
            if self.fail_wrap {
                return Err(io::Error::other("synthetic wrap failure"));
            }
            Real.wrap(stdin, stdout)
        }

        fn resume(&self, thread: RawHandle) -> io::Result<()> {
            if self.panic_resume.swap(false, Ordering::SeqCst) {
                panic!("synthetic unwind between creation and handover");
            }
            if self.fail_resume {
                return Err(io::Error::other("synthetic resume failure"));
            }
            Real.resume(thread)
        }

        fn terminate(&self, process: RawHandle) -> io::Result<()> {
            self.terminates.fetch_add(1, Ordering::SeqCst);
            // SAFETY: the handle is open for the call (the caller owns it); the duplicate is a separate owner.
            let dup = unsafe { BorrowedHandle::borrow_raw(process) }.try_clone_to_owned()?;
            self.seen.lock().unwrap().push(dup);
            if self.fail_terminate {
                return Err(io::Error::other("synthetic termination failure"));
            }
            Real.terminate(process)
        }

        fn observe(&self, process: RawHandle, within: Duration) -> bool {
            self.observed.lock().unwrap().push(within);
            match self.observe {
                Observe::Real => Real.observe(process, within),
                Observe::Never => false,
                Observe::Stall => {
                    std::thread::sleep(within);
                    false
                }
            }
        }
    }

    /// Routes this thread's `start` and `reap` through the fake until dropped.
    pub struct Installed;

    pub fn install(fake: Rc<Fake>) -> Installed {
        OS.with(|o| *o.borrow_mut() = Some(fake));
        Installed
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            OS.with(|o| *o.borrow_mut() = None);
        }
    }

    /// A harmless real executable for a child that is created suspended and, in most tests, never runs.
    pub fn cmd_exe() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join(r"System32\cmd.exe")
    }

    /// target/gateway/test-roots/<case>/<rel>: a copy of `cmd.exe` laid out for a launch; returns the root.
    pub fn fixture(case: &str, rel: &str) -> PathBuf {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
        std::fs::create_dir_all(&base).unwrap();
        let root = std::fs::canonicalize(&base).unwrap().join(case);
        let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
        let _ = std::fs::remove_dir_all(&root);
        let exe = root.join(rel);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(root.join("Cargo.toml"), "").unwrap();
        std::fs::copy(cmd_exe(), exe).unwrap();
        root
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::BorrowedHandle;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::GetHandleInformation;

    use super::testing::{Fake, Observe, cmd_exe};
    use super::*;

    /// A suspended probe process that, once resumed, writes a marker file and exits.
    fn marker_args(marker: &Path) -> Vec<String> {
        vec![
            "/d".into(),
            "/s".into(),
            "/c".into(),
            format!("echo x>{}", marker.display()),
        ]
    }

    fn marker(name: &str) -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/gateway/test-roots/spawn-markers");
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        marker
    }

    /// Starts the marker probe through `os`; `holds` answers the Job check and records whether it was asked.
    fn start_probe(
        os: &dyn Os,
        slots: &Mutex<Slots>,
        kind: Kind,
        marker: &Path,
        holds: bool,
        asked: &AtomicBool,
    ) -> Result<Spawned, Failure> {
        let exe = cmd_exe();
        let args = marker_args(marker);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let root = std::env::var_os("SystemRoot");
        let spec = Spec {
            exe: &exe,
            args: &args,
            cwd: exe.parent().unwrap(),
            system_root: root.as_deref(),
            kill_on_drop: false,
        };
        start_with(os, slots, kind, &spec, |_| {
            asked.store(true, Ordering::SeqCst);
            holds
        })
    }

    fn occupied_in(slots: &Mutex<Slots>, kind: Kind) -> Option<bool> {
        lock(slots).of(kind).as_ref().map(|c| c.proven)
    }

    fn flags(handle: &OwnedHandle) -> u32 {
        let mut flags = 0;
        // SAFETY: an open handle this test owns and an out variable of the right type.
        unsafe { GetHandleInformation(HANDLE(handle.as_raw_handle()), &mut flags) }.unwrap();
        flags
    }

    /// Empties both slots with the real termination and observation (the tests' own cleanup).
    fn reap_for_real(slots: &Mutex<Slots>) {
        reap_with(&Real, slots, Duration::from_secs(5));
        assert!(
            occupied_in(slots, Kind::Core).is_none() && occupied_in(slots, Kind::Synth).is_none()
        );
    }

    /// Each thread borrows its own slots (no real child needed): live borrows of overlapping scopes differ, and a
    /// thread sees the same slots on every call.
    #[test]
    fn test_slots_are_per_thread_and_borrowed() {
        let addr = || with_os(|_, slots| std::ptr::from_ref(slots) as usize);
        with_os(|_, parent| {
            let parent_addr = std::ptr::from_ref(parent) as usize;
            let child_addr = std::thread::scope(|s| {
                s.spawn(|| {
                    let first = addr();
                    assert_eq!(first, addr());
                    assert!(occupied(Kind::Core).is_none() && occupied(Kind::Synth).is_none());
                    first
                })
                .join()
                .unwrap()
            });
            assert_ne!(parent_addr, child_addr);
            assert_eq!(parent_addr, addr());
        });
    }

    #[test]
    fn the_handle_list_is_exactly_the_three_child_ends_and_all_are_inheritable() {
        let ends = std_ends().unwrap();
        for end in &ends.child {
            assert_eq!(flags(end) & HANDLE_FLAG_INHERIT.0, 1);
        }
        for end in [&ends.stdin, &ends.stdout] {
            assert_eq!(flags(end) & HANDLE_FLAG_INHERIT.0, 0);
        }
        let handles: [HANDLE; 3] = ends.child.each_ref().map(|h| HANDLE(h.as_raw_handle()));
        let all: Vec<_> = [&ends.stdin, &ends.stdout]
            .into_iter()
            .chain(&ends.child)
            .map(AsRawHandle::as_raw_handle)
            .collect();
        assert_eq!(all.len(), 5);
        assert!(
            handles
                .iter()
                .all(|h| all.iter().filter(|a| **a == h.0).count() == 1)
        );
        // The attribute list accepts exactly those three values and is deleted on drop.
        drop(AttributeList::handle_list(&handles).unwrap());
    }

    #[test]
    fn the_environment_block_is_system_root_only_or_empty() {
        let block = |root: Option<&str>| env_block(root.map(OsStr::new));
        assert_eq!(
            String::from_utf16(&block(Some(r"C:\Windows"))).unwrap(),
            "SystemRoot=C:\\Windows\0\0"
        );
        assert_eq!(block(None), [0, 0]);
    }

    #[test]
    fn the_command_line_quotes_the_path_and_the_arguments() {
        let line = |exe: &str, args: &[&str]| {
            let mut line = command_line(OsStr::new(exe), args);
            assert_eq!(line.pop(), Some(0));
            String::from_utf16(&line).unwrap()
        };
        assert_eq!(line(r"C:\a b\x.exe", &["relay"]), r#""C:\a b\x.exe" relay"#);
        assert_eq!(
            line(r"C:\x.exe", &["a b", "", r#"q"q"#, r"t\"]),
            r#""C:\x.exe" "a b" "" "q\"q" t\"#
        );
        assert_eq!(line(r"C:\x.exe", &[]), r#""C:\x.exe""#);
    }

    #[tokio::test]
    async fn a_checked_child_is_resumed_and_its_exit_is_observed_by_wait() {
        let slots = Mutex::default();
        let marker = marker("resumed");
        let asked = AtomicBool::new(false);
        let mut spawned = start_probe(&Real, &slots, Kind::Core, &marker, true, &asked).unwrap();
        assert!(asked.load(Ordering::SeqCst));
        tokio::time::timeout(Duration::from_secs(10), spawned.child.wait())
            .await
            .expect("the probe exits")
            .unwrap();
        assert!(marker.exists(), "a held child runs");
        assert!(occupied_in(&slots, Kind::Core).is_none());
        let _ = std::fs::remove_file(marker);
    }

    /// AC-4: a refused check and a failed resume end the child before it runs, with the exit confirmed by the
    /// signaled process object, and the slot stays empty.
    #[test]
    fn a_refused_check_and_a_failed_resume_end_the_child_unrun() {
        for resume_fails in [false, true] {
            let slots = Mutex::default();
            let fake = Fake {
                fail_resume: resume_fails,
                ..Fake::new(Observe::Real)
            };
            let marker = marker(if resume_fails { "resume" } else { "refused" });
            let asked = AtomicBool::new(false);
            let err = start_probe(&fake, &slots, Kind::Core, &marker, resume_fails, &asked).err();
            assert_eq!(
                err,
                Some(if resume_fails {
                    Failure::Resume
                } else {
                    Failure::Job
                })
            );
            assert!(asked.load(Ordering::SeqCst));
            assert!(!marker.exists(), "non-execution");
            assert_eq!(fake.terminates(), 1);
            assert_eq!(fake.observed(), [CLEANUP_WAIT]);
            assert!(fake.exited(0), "the process object is signaled");
            assert!(occupied_in(&slots, Kind::Core).is_none());
        }
    }

    /// AC-4: a failure before the check (the wrapper step) is not assigned the proven case; a failure after a passing
    /// check is. The exit stays unobserved here, so the child sits in its slot.
    #[test]
    fn membership_is_classified_by_whether_the_check_passed() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_wrap: true,
            ..Fake::new(Observe::Never)
        };
        let asked = AtomicBool::new(false);
        let err = start_probe(&fake, &slots, Kind::Core, &marker("wrap"), true, &asked).err();
        assert_eq!(err, Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst), "the check never ran");
        assert_eq!(occupied_in(&slots, Kind::Core), Some(false), "not proven");

        let fake = Fake {
            fail_resume: true,
            ..Fake::new(Observe::Never)
        };
        let err = start_probe(
            &fake,
            &slots,
            Kind::Synth,
            &marker("proven"),
            true,
            &AtomicBool::new(false),
        )
        .err();
        assert_eq!(err, Some(Failure::Resume));
        assert_eq!(occupied_in(&slots, Kind::Synth), Some(true), "proven");
        reap_for_real(&slots);
    }

    /// AC-4: a failed termination and an unconfirmed exit leave the child in its slot with its termination
    /// authority; the failed call returns no Child; a kill request alone empties nothing.
    #[test]
    fn a_failed_termination_and_an_unconfirmed_exit_keep_the_child_in_its_slot() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let started = Instant::now();
        let outcome = start_probe(
            &fake,
            &slots,
            Kind::Core,
            &marker("term"),
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.err(), Some(Failure::Job));
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "the bounded observation really waited"
        );
        assert_eq!(
            occupied_in(&slots, Kind::Core),
            Some(false),
            "a refused check is not a proven member"
        );
        assert!(!fake.exited(0), "the process still exists");
        // Another failed termination and an unobserved wait still leave it in place.
        let never = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Never)
        };
        reap_with(&never, &slots, Duration::from_millis(100));
        assert!(occupied_in(&slots, Kind::Core).is_some());
        // A kill request that is not observed is not a collection.
        reap_with(
            &Fake::new(Observe::Never),
            &slots,
            Duration::from_millis(100),
        );
        assert!(occupied_in(&slots, Kind::Core).is_some());
        // Only a real termination observed signaled empties the slot.
        reap_for_real(&slots);
        assert!(fake.exited(0));
    }

    /// AC-4: the first failure closes the kind: a later start of that kind is refused before anything is created, and
    /// the other kind is unaffected.
    #[tokio::test]
    async fn an_occupied_kind_refuses_before_creation_and_the_other_kind_starts() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        let first = start_probe(
            &fake,
            &slots,
            Kind::Core,
            &marker("occ1"),
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(first.err(), Some(Failure::Job));
        assert_eq!(occupied_in(&slots, Kind::Core), Some(false));
        let (wraps, terminates) = (fake.wraps(), fake.terminates());
        let asked = AtomicBool::new(false);
        let second = start_probe(&fake, &slots, Kind::Core, &marker("occ2"), true, &asked);
        assert_eq!(second.err(), Some(Failure::Failed));
        assert!(
            !asked.load(Ordering::SeqCst),
            "no check ran: nothing was created"
        );
        assert_eq!((fake.wraps(), fake.terminates()), (wraps, terminates));
        let other = marker("occ3");
        let mut synth = start_probe(
            &Real,
            &slots,
            Kind::Synth,
            &other,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), synth.child.wait())
            .await
            .unwrap()
            .unwrap();
        reap_for_real(&slots);
    }

    /// AC-4: an unwind between creation and handover is caught as a failure: one termination request, one bounded
    /// observation, the child in its slot (membership proven: the check had passed), no probe code run; a poisoned
    /// lock is used as is.
    #[test]
    fn a_caught_unwind_leaves_one_request_one_observation_and_the_child_in_its_slot() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        fake.panic_resume.store(true, Ordering::SeqCst);
        let marker = marker("unwind");
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start_probe(
                &fake,
                &slots,
                Kind::Core,
                &marker,
                true,
                &AtomicBool::new(false),
            )
        }));
        assert!(caught.is_err());
        assert!(slots.is_poisoned());
        assert_eq!(fake.terminates(), 1);
        assert_eq!(fake.observed(), [CLEANUP_WAIT]);
        assert_eq!(occupied_in(&slots, Kind::Core), Some(true));
        assert!(!marker.exists());
        reap_for_real(&slots);
        assert!(fake.exited(0));
    }

    /// AC-4: reap works against one deadline however many slots are occupied; an unobserved request never counts.
    #[test]
    fn reap_uses_one_shared_deadline_for_both_slots() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        for kind in [Kind::Core, Kind::Synth] {
            let outcome = start_probe(
                &fake,
                &slots,
                kind,
                &marker("reap"),
                false,
                &AtomicBool::new(false),
            );
            assert_eq!(outcome.err(), Some(Failure::Job));
        }
        let stall = Fake::new(Observe::Stall);
        let started = Instant::now();
        reap_with(&stall, &slots, Duration::from_secs(1));
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
        assert!(
            elapsed < Duration::from_millis(1500),
            "one shared deadline, not one per slot: {elapsed:?}"
        );
        assert_eq!(stall.terminates(), 2);
        let waits = stall.observed();
        assert_eq!(waits.len(), 2);
        assert!(
            waits[1] < Duration::from_millis(100),
            "the second wait is the time left: {waits:?}"
        );
        assert!(
            occupied_in(&slots, Kind::Core).is_some() && occupied_in(&slots, Kind::Synth).is_some()
        );
        reap_for_real(&slots);
    }

    #[test]
    fn a_missing_executable_creates_nothing() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Real);
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-child.exe");
        let spec = Spec {
            exe: &exe,
            args: &[],
            cwd: exe.parent().unwrap(),
            system_root: None,
            kill_on_drop: false,
        };
        let asked = AtomicBool::new(false);
        let outcome = start_with(&fake, &slots, Kind::Core, &spec, |_| {
            asked.store(true, Ordering::SeqCst);
            true
        });
        assert_eq!(outcome.err(), Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst));
        assert_eq!((fake.wraps(), fake.terminates()), (0, 0));
        assert!(occupied_in(&slots, Kind::Core).is_none());
    }

    #[tokio::test]
    async fn start_kill_ends_a_running_child_and_a_dropped_child_is_killed_when_asked() {
        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let spec = |kill_on_drop| Spec {
            exe: &exe,
            args: &["/d", "/q"],
            cwd: exe.parent().unwrap(),
            system_root: root.as_deref(),
            kill_on_drop,
        };
        // cmd reads its stdin, which this test keeps open, so the child runs until it is killed.
        let mut running = start_with(&Real, &slots, Kind::Core, &spec(false), |_| true).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), running.child.wait())
                .await
                .is_err()
        );
        running.child.start_kill();
        tokio::time::timeout(Duration::from_secs(10), running.child.wait())
            .await
            .unwrap()
            .unwrap();

        let dropped = start_with(&Real, &slots, Kind::Core, &spec(true), |_| true).unwrap();
        // SAFETY: the handle is open while `dropped` lives; the duplicate is its own owner.
        let dup = unsafe { BorrowedHandle::borrow_raw(dropped.child.raw_handle()) }
            .try_clone_to_owned()
            .unwrap();
        drop(dropped.child);
        assert!(
            signaled(dup.as_raw_handle(), Duration::from_secs(10)),
            "kill_on_drop ended the child"
        );
    }
}

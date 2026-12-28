//! R4 (m2-followups L3): the only place the Gateway creates a child process. Every child (the core and each registered
//! stdio server, p4-server-registry S5) is started with a raw `CreateProcessW` whose `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` names exactly their three standard
//! handles, created suspended, checked against the Job, and resumed only when the check passes.
//!
//! The shape follows `codemode-sandbox` `windows/launcher.rs` (the pipe ends, the handle list, the attribute list,
//! the command line and its quoting, the creation mutex) and the child-side checks of `codemode-worker`
//! `mitigation.rs`; the Gateway cannot import them, so it re-implements them with the `windows` crate it already has.
//!
//! One process-wide mutex covers a whole start (it is held across no `await`) and owns the startup slots, the core's and
//! one per registered server: a child whose exit could not be observed after a failed start stays in the slot of its
//! kind until [`reap` sees its process object signaled. A server's child is also put, while suspended and after the
//! Job check, in its own nested kill-on-close Job, whose one handle its [`Child`] holds (S5).
#![allow(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use tokio::process::{ChildStdin, ChildStdout};
use windows::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

#[cfg(test)]
#[path = "../tests/support/private_root.rs"]
mod private_root;

/// The bound on the one synchronous observation of a failed start (the `KILL_WAIT` of synth's shutdown).
pub const CLEANUP_WAIT: Duration = Duration::from_secs(1);
/// The exit-detection latency of [`Child::wait`].
const POLL: Duration = Duration::from_millis(20);

/// The registered servers' startup slots: one per effective server, at most 64 (server-scale S1). A slot holds only an
/// unreaped startup child; how many links are live at once is bounded by the downstream (server-scale S2).
pub const SERVERS: usize = crate::settings::MAX_SERVERS;
/// The cores of one process: up to 32 sessions with eight Workers each. `serve` has one session, the servers of an app's
/// own script tool have several.
pub const CORES: usize = 32 * crate::pool::WORKERS_PER_SESSION;

/// A startup slot: a registered server's position in ID order among the effective servers, or a core's place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot(u8);

impl Slot {
    /// The slot of the server at `position`, or None past the last one.
    pub const fn new(position: usize) -> Option<Self> {
        if position < SERVERS {
            Some(Self(position as u8))
        } else {
            None
        }
    }

    /// The slot of the core at `position`, or None past the last one.
    pub const fn core(position: usize) -> Option<Self> {
        if position < CORES {
            Some(Self(position as u8))
        } else {
            None
        }
    }
}

/// Which child a start is for; each kind has one startup slot, and no slot is shared between servers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One Worker's core, by its place among the session's [`CORES`].
    Core(Slot),
    Server(Slot),
}

/// What to start. The environment is `SystemRoot` (when `Some`) and `env`, written by [`env_block`]; for the core it
/// is `SystemRoot` alone, or empty when that is `None`.
pub struct Spec<'a> {
    pub exe: &'a Path,
    pub args: &'a [&'a str],
    /// For a registered server, the directory of its resolved command ([`resolve`]), never the repository.
    pub cwd: &'a Path,
    pub system_root: Option<&'a OsStr>,
    /// A registered server's variables after `SystemRoot` (S5): the [`default_env`] entries, then its declared ones; a
    /// later name replaces an earlier one, compared case-insensitively. Empty for the core.
    pub env: &'a [(&'a str, &'a OsStr)],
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
    /// The child's kind is still reserved for it (see [`Slots::core_leased`]): from a successful start until its exit
    /// is confirmed by [`Child::wait`] or it is deposited by [`retain`]. A drop with the reservation unspent is neither.
    /// The core slot it holds.
    lease: Option<u8>,
    /// A server's own kill-on-close Job (S5), the only handle to it: closing it, with this owner, ends the child and
    /// every descendant. None for the core.
    job: Option<OwnedHandle>,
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
                WAIT_OBJECT_0 => {
                    self.release();
                    return Ok(());
                }
                WAIT_TIMEOUT => tokio::time::sleep(POLL).await,
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }

    /// server-scale S2: whether the process object is signaled right now. A look only: it confirms nothing, so the exit
    /// obligation stays with [`Self::wait`].
    pub fn exited(&self) -> bool {
        wait_raw(self.raw_handle(), 0) == WAIT_OBJECT_0
    }

    /// Requests termination (exit code 1, like Tokio's); the request is not an observation and its error is ignored.
    pub fn start_kill(&mut self) {
        let _ = terminate_raw(self.raw_handle());
    }

    /// Closes a server's own Job (S5): the child and every descendant end with it. The process handle stays, so the
    /// exit can still be observed.
    pub fn close_job(&mut self) {
        self.job.take();
    }

    /// The exit is confirmed (the process object is signaled): the only way besides [`retain`] that ends a reservation.
    fn release(&mut self) {
        if let Some(core) = self.lease.take() {
            with_os(|_, slots| lock(slots).core_leased[usize::from(core)] = false);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(core) = self.lease.take().map(usize::from) {
            // Dropped with its exit unconfirmed (an abandoned supervisor, a runtime that went away): neither a lost
            // handle nor a closed one is an exit. One termination request and one bounded observation; only an
            // observed exit frees the kind. Otherwise a duplicate of the process handle is deposited in the slot, so
            // the kind stays refused and a real reap can still observe it. If even that fails, the reservation stays
            // set for good: refusing is never wrong, assuming availability can be.
            let raw = self.raw_handle();
            with_os(|os, slots| {
                let _ = os.terminate(raw);
                if os.observe(raw, CLEANUP_WAIT) {
                    lock(slots).core_leased[core] = false;
                } else if let Ok(process) = self.process.try_clone() {
                    let mut held = lock(slots);
                    if held.core[core].is_none() {
                        held.core[core] = Some(Child {
                            process,
                            kill_on_drop: self.kill_on_drop,
                            proven: self.proven,
                            lease: None,
                            job: self.job.take(),
                        });
                        held.core_leased[core] = false;
                    }
                }
            });
        } else if self.kill_on_drop {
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

/// The production parent-side pipe wrapper over handles the caller made (the physical pipe controls use anonymous
/// pipes, so no child is needed): exactly what a started child's stdin and stdout become.
#[cfg(test)]
pub(crate) fn wrap_real(
    stdin: OwnedHandle,
    stdout: OwnedHandle,
) -> io::Result<(ChildStdin, ChildStdout)> {
    Real.wrap(stdin, stdout)
}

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

/// The owner of an unreaped startup child, one fixed slot per kind: one per core slot and one per server slot.
struct Slots {
    core: [Option<Child>; CORES],
    servers: [Option<Child>; SERVERS],
    /// A started core is supervised outside these slots. From the successful start (under this lock, before any later
    /// start can enter) until its exit is confirmed or it is deposited in `core`, this reservation refuses every other
    /// core start, so no moment leaves a possibly live core unowned. Never both set and `core` occupied.
    core_leased: [bool; CORES],
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            core: [const { None }; CORES],
            servers: [const { None }; SERVERS],
            core_leased: [false; CORES],
        }
    }
}

impl Slots {
    fn of(&mut self, kind: Kind) -> &mut Option<Child> {
        match kind {
            Kind::Core(slot) => &mut self.core[usize::from(slot.0)],
            Kind::Server(slot) => &mut self.servers[usize::from(slot.0)],
        }
    }

    fn leased(&self, kind: Kind) -> bool {
        matches!(kind, Kind::Core(slot) if self.core_leased[usize::from(slot.0)])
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
        core: [const { None }; CORES],
        servers: [const { None }; SERVERS],
        core_leased: [false; CORES],
    });
    f(&Real, &SLOTS)
}

// Unit tests get their own slots and Win32 seam per test thread, so parallel tests never share an owner.
#[cfg(test)]
thread_local!(static OS: std::cell::RefCell<Option<std::rc::Rc<dyn Os>>> = const { std::cell::RefCell::new(None) });

// The slots are borrowed for the call only, so no allocation is leaked. A slot still occupied when its thread ends is
// dropped there, which closes the handle but is not an observed exit: tests empty them with a real `reap`.
#[cfg(test)]
thread_local!(static SLOTS: Mutex<Slots> = const {
    Mutex::new(Slots { core: [const { None }; CORES], servers: [const { None }; SERVERS], core_leased: [false; CORES] })
});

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

/// Deposits a child whose exit was never confirmed into the slot of `kind`, so that no further start of that kind
/// is made beside it until a real termination of it is observed ([`reap`]). The deposit and the end of the child's
/// reservation are one step under the slots' lock. A start never creates beside an occupied slot or a reservation, so
/// the slot is empty here; if it were not, the handle is only closed and the reservation stays set.
pub(crate) fn retain(kind: Kind, child: Child) {
    with_os(|_, slots| retain_in(slots, kind, child));
}

fn retain_in(slots: &Mutex<Slots>, kind: Kind, mut child: Child) {
    let leased = child.lease.take();
    let mut held = lock(slots);
    if held.of(kind).is_none() {
        *held.of(kind) = Some(child);
        if let Some(core) = leased {
            held.core_leased[usize::from(core)] = false;
        }
    }
}

/// Resolves `true` once nothing of `kind` is left: a retained child is let go only when its process object is seen
/// signaled, and nothing else frees its slot before a session's end.
pub(crate) fn freed(kind: Kind) -> impl Future<Output = bool> + Send + 'static {
    let free = move || {
        with_os(|os, slots| {
            let mut held = lock(slots);
            let held_child = held.of(kind).as_ref();
            if held_child.is_some_and(|c| os.observe(c.raw_handle(), Duration::ZERO)) {
                *held.of(kind) = None;
            }
            held.of(kind).is_none() && !held.leased(kind)
        })
    };
    async move {
        while !free() {
            tokio::time::sleep(POLL).await;
        }
        true
    }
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
    guarded_start(
        os,
        slots,
        kind,
        spec,
        holds,
        &Boundary {
            order: &Mutex::new(()),
            valid: &|| true,
        },
        false,
    )
}

/// A child start has two separate effects, ordered with request termination.
/// The mutex spans a single synchronous OS effect and never an await.
pub(crate) struct Boundary<'a> {
    pub order: &'a Mutex<()>,
    pub valid: &'a dyn Fn() -> bool,
}

impl Boundary<'_> {
    pub(crate) fn enter<T>(&self, effect: impl FnOnce() -> T) -> Option<T> {
        let _gate = self.order.lock().ok()?;
        (self.valid)().then(effect)
    }
}

pub(crate) fn start_bound(
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
    boundary: &Boundary<'_>,
) -> Result<Spawned, Failure> {
    // A core is supervised outside the slots, so its kind stays reserved for it; a server's child is owned by its link.
    with_os(|os, slots| {
        guarded_start(
            os,
            slots,
            kind,
            spec,
            holds,
            boundary,
            matches!(kind, Kind::Core(_)),
        )
    })
}

fn guarded_start(
    os: &dyn Os,
    slots: &Mutex<Slots>,
    kind: Kind,
    spec: &Spec<'_>,
    holds: impl FnOnce(RawHandle) -> bool,
    boundary: &Boundary<'_>,
    lease: bool,
) -> Result<Spawned, Failure> {
    let mut held = lock(slots);
    // An occupied slot or a reservation of this kind refuses before anything is created.
    if held.of(kind).is_some() || held.leased(kind) {
        return Err(Failure::Failed);
    }
    let Slots {
        core,
        servers,
        core_leased,
    } = &mut *held;
    let (slot, leased) = match kind {
        Kind::Core(at) => {
            let at = usize::from(at.0);
            (&mut core[at], Some((&mut core_leased[at], at as u8)))
        }
        Kind::Server(slot) => (&mut servers[usize::from(slot.0)], None),
    };
    let ends = std_ends().map_err(|_| Failure::Failed)?;
    let (process, thread) = boundary
        .enter(|| create(spec, &ends.child))
        .ok_or(Failure::Failed)?
        .map_err(|_| Failure::Failed)?;
    let (process_handle, thread_handle) = (process.as_raw_handle(), thread.as_raw_handle());
    // From here the guard owns the process, the thread and the wrapped ends through every return and unwind.
    let mut guard = Guard {
        os,
        slot,
        leased: leased.filter(|_| lease),
        process: Some(process),
        _thread: thread,
        ends: None,
        kill_on_drop: spec.kill_on_drop,
        proven: false,
        job: None,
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
    // A server's child goes into its own Job while still suspended, after the self-Job check (S5).
    if let Kind::Server(_) = kind {
        guard.job = Some(nest(process_handle).map_err(|_| Failure::Job)?);
    }
    boundary
        .enter(|| os.resume(thread_handle))
        .ok_or(Failure::Failed)?
        .map_err(|_| Failure::Resume)?;
    guard.finish().ok_or(Failure::Failed)
}

/// The owner of a created, not yet handed over child. Dropping it before `finish` (a refused check, a failed step or an
/// unwind) requests termination and observes the process object for at most [`CLEANUP_WAIT`]: an observed exit closes
/// the handles; otherwise the process handle moves into the slot of its kind, borrowed from the held lock.
struct Guard<'a> {
    os: &'a dyn Os,
    slot: &'a mut Option<Child>,
    /// The kind's reservation, when this start takes one: set by `finish` under the same lock, never before.
    leased: Option<(&'a mut bool, u8)>,
    process: Option<OwnedHandle>,
    /// Held open (and closed on drop) so the suspended primary thread's handle never outlives the guard.
    _thread: OwnedHandle,
    ends: Option<(ChildStdin, ChildStdout)>,
    kill_on_drop: bool,
    proven: bool,
    /// A server's own Job once its child is assigned to it; it goes with the process handle.
    job: Option<OwnedHandle>,
}

impl Guard<'_> {
    fn finish(&mut self) -> Option<Spawned> {
        let (stdin, stdout) = self.ends.take()?;
        let process = self.process.take()?;
        let lease = self.leased.take().map(|(flag, core)| {
            *flag = true;
            core
        });
        Some(Spawned {
            child: Child {
                process,
                kill_on_drop: self.kill_on_drop,
                proven: true,
                lease,
                job: self.job.take(),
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
            lease: None,
            job: self.job.take(),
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
    let Slots { core, servers, .. } = &mut *held;
    for child in core.iter().chain(&*servers).flatten() {
        let _ = os.terminate(child.raw_handle());
    }
    for slot in core.iter_mut().chain(servers) {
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
    let (app, mut command) = invocation(spec).ok_or(io::ErrorKind::InvalidInput)?;
    let app = wide(app.as_os_str());
    let env = env_block(spec.system_root, spec.env);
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

/// Puts a created, still suspended child in a new Job nested in the self-Job: kill-on-close, no breakaway, no name and
/// no security attributes (so its one handle is not inheritable). The returned handle is the only one.
fn nest(process: RawHandle) -> io::Result<OwnedHandle> {
    // SAFETY: no security attributes and no name; a successful call returns a new handle nothing else owns, wrapped at
    // once so every later failure closes it.
    let job = unsafe { OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0) };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the Job handle is open; info is a live JOBOBJECT_EXTENDED_LIMIT_INFORMATION and the length its size.
    unsafe {
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }?;
    // SAFETY: both handles are open for the call (the process handle is the guard's).
    unsafe { AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(process)) }?;
    Ok(job)
}

/// The fixed default list of S5: the variables a registered server inherits when the Gateway's environment has them.
pub const DEFAULT_ENV: [&str; 18] = [
    "APPDATA",
    "COMSPEC",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "PATH",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "SYSTEMDRIVE",
    "TEMP",
    "TMP",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// The [`DEFAULT_ENV`] variables present in the Gateway's environment, each read once through `var` (the caller reads
/// them at start, S4); no other variable is read.
pub fn default_env(var: impl Fn(&str) -> Option<OsString>) -> Vec<(&'static str, OsString)> {
    DEFAULT_ENV
        .iter()
        .filter_map(|name| var(name).map(|value| (*name, value)))
        .collect()
}

/// The environment block (S5): `SystemRoot=<value>` when it is `Some`, then `entries`, a later entry replacing an
/// earlier one of the same name and an entry named `SystemRoot` dropped (the Gateway sets it), names compared
/// case-insensitively; the whole block sorted by name case-insensitively, each variable NUL ended and the block ended
/// by one more NUL (an empty block is two NULs).
fn env_block(system_root: Option<&OsStr>, entries: &[(&str, &OsStr)]) -> Vec<u16> {
    let mut vars: Vec<(&str, &OsStr)> = system_root
        .map(|value| ("SystemRoot", value))
        .into_iter()
        .collect();
    for &(name, value) in entries {
        if name.eq_ignore_ascii_case("SystemRoot") {
            continue;
        }
        match vars.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some(var) => *var = (name, value),
            None => vars.push((name, value)),
        }
    }
    let upper = |name: &str| {
        name.bytes()
            .map(|b| b.to_ascii_uppercase())
            .collect::<Vec<_>>()
    };
    vars.sort_by_key(|(name, _)| upper(name));
    let mut block = Vec::new();
    for (name, value) in vars {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// S5: a registered stdio server's executable, resolved once per start; the start's working directory is the result's
/// directory. An absolute `command` is used as written (it need not exist yet). A bare name is searched in the absolute
/// entries of `path` (the Gateway's `PATH`), in order, trying `.exe`, `.cmd` and `.bat` when the name has no extension
/// and the name itself otherwise; a relative entry, one with a `..` component and one equal to or under `cwd`
/// (the Gateway's working directory) or `repository` (the start's key) is skipped, and nothing else is searched. With
/// no known working directory no bare name resolves. The leaf is not checked for links or reparse points: anything
/// there that is not a directory is taken.
pub fn resolve(
    command: &str,
    path: Option<&OsStr>,
    cwd: Option<&Path>,
    repository: Option<&Path>,
) -> Option<PathBuf> {
    let name = Path::new(command);
    if name.is_absolute() {
        return Some(name.to_owned());
    }
    if name.file_name() != Some(OsStr::new(command)) {
        return None;
    }
    let cwd = cwd?;
    let extensions: &[&str] = if name.extension().is_some() {
        &[""]
    } else {
        &[".exe", ".cmd", ".bat"]
    };
    std::env::split_paths(path?)
        .filter(|entry| {
            entry.is_absolute()
                && !entry
                    .components()
                    .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
                && !within(entry, cwd)
                && !repository.is_some_and(|key| within(entry, key))
        })
        .find_map(|entry| {
            extensions
                .iter()
                .map(|ext| entry.join(format!("{command}{ext}")))
                .find(|candidate| std::fs::symlink_metadata(candidate).is_ok_and(|m| !m.is_dir()))
        })
}

/// Whether `entry` is `base` or under it, by whole components compared ASCII case-insensitively, a `\\?\` disk or UNC
/// prefix like its plain form. Nothing touches the file system (S3's compare).
fn within(entry: &Path, base: &Path) -> bool {
    let mut entry = entry.components();
    base.components()
        .all(|b| entry.next().is_some_and(|e| same(e, b)))
}

fn same(a: Component<'_>, b: Component<'_>) -> bool {
    if let (Component::Prefix(x), Component::Prefix(y)) = (a, b) {
        match (x.kind(), y.kind()) {
            (
                Prefix::Disk(c) | Prefix::VerbatimDisk(c),
                Prefix::Disk(d) | Prefix::VerbatimDisk(d),
            ) => {
                return c.eq_ignore_ascii_case(&d);
            }
            (
                Prefix::UNC(s, h) | Prefix::VerbatimUNC(s, h),
                Prefix::UNC(t, i) | Prefix::VerbatimUNC(t, i),
            ) => return s.eq_ignore_ascii_case(t) && h.eq_ignore_ascii_case(i),
            _ => {}
        }
    }
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The application name and the command line of a start (S5): a `.cmd` or `.bat` path (compared case-insensitively
/// after the trailing dots and spaces Windows reads away) runs as `%SystemRoot%\System32\cmd.exe` with [`shim_line`]
/// (None without an absolute `SystemRoot` or for a refused part); any other path runs directly, with [`command_line`].
fn invocation(spec: &Spec<'_>) -> Option<(PathBuf, Vec<u16>)> {
    let shim = spec.exe.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
        name.ends_with(".cmd") || name.ends_with(".bat")
    });
    if shim {
        let root = Path::new(spec.system_root?);
        if !root.is_absolute() {
            return None;
        }
        let line = shim_line(spec.exe.as_os_str(), spec.args)?;
        return Some((root.join(r"System32\cmd.exe"), line));
    }
    Some((
        spec.exe.to_owned(),
        command_line(spec.exe.as_os_str(), spec.args),
    ))
}

/// `cmd.exe /d /v:off /s /c ""<path>" "<arg>" ..."` (NUL ended), every part quoted; None when the path or an argument
/// holds `"`, `%`, CR, LF or NUL, which cmd would read as syntax inside the quotes.
fn shim_line(path: &OsStr, args: &[&str]) -> Option<Vec<u16>> {
    let parts = std::iter::once(path.encode_wide().collect::<Vec<_>>())
        .chain(args.iter().map(|arg| arg.encode_utf16().collect()));
    let mut line: Vec<u16> = "cmd.exe /d /v:off /s /c \"".encode_utf16().collect();
    for (i, part) in parts.enumerate() {
        if part
            .iter()
            .any(|c| [b'"', b'%', b'\r', b'\n', 0].map(u16::from).contains(c))
        {
            return None;
        }
        if i > 0 {
            line.push(u16::from(b' '));
        }
        line.push(u16::from(b'"'));
        line.extend(part);
        line.push(u16::from(b'"'));
    }
    line.extend([u16::from(b'"'), 0]);
    Some(line)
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
        pub resumes: AtomicU32,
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
                resumes: AtomicU32::new(0),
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
            self.resumes.fetch_add(1, Ordering::SeqCst);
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

    /// The fixed marker probes always disable AutoRun.
    pub fn cmd_exe() -> PathBuf {
        let root = PathBuf::from(env!("SystemRoot"));
        assert!(root.is_absolute());
        root.join(r"System32\cmd.exe")
    }

    /// A private copy of the fixed synth, even on a failed suspension control.
    pub fn fixture(case: &str, rel: &str) -> private_root::PrivateRoot {
        let root = private_root::PrivateRoot::new(case);
        let exe = root.join(rel);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        // The fixed workspace output, as tests/downstream.rs: a lib test executable's own directory is not the synth's.
        let synth = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/gateway/x86_64-pc-windows-msvc/debug")
            .join(crate::downstream::SYNTH_EXE);
        assert!(synth.is_file(), "build the locked Gateway workspace first");
        std::fs::copy(synth, exe).unwrap();
        root
    }

    // ------------------------------------------------------------------ the pending-I/O probe (m3-pressure-observation)

    // Test-only. Owner decision Q1 of docs/changes/m3-pressure-observation grants exactly these unsafe calls, and no
    // others, as one scoped exception: the worker-side duplication of its own thread handle, the pending-I/O flag
    // query on that duplicate, and the native wait on it. No feature, module, crate or dependency is added.

    use std::sync::Arc;

    use windows::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, WAIT_FAILED};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetThreadIOPendingFlag, THREAD_QUERY_INFORMATION,
        THREAD_SYNCHRONIZE,
    };
    use windows::core::BOOL;

    /// The duplicates one pool opened and closed; the two must be equal when the pool is torn down.
    #[derive(Default)]
    pub struct Counts {
        opened: std::sync::atomic::AtomicUsize,
        closed: std::sync::atomic::AtomicUsize,
    }

    impl Counts {
        pub fn opened(&self) -> usize {
            self.opened.load(Ordering::SeqCst)
        }

        pub fn closed(&self) -> usize {
            self.closed.load(Ordering::SeqCst)
        }
    }

    /// The raw result of one native wait, never a boolean: any value but the three expected ones is `Unexpected`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Wait {
        Signaled,
        Timeout,
        Failed,
        Unexpected,
    }

    /// Proof that a sample came from the native query. The field is private to this module, so no other code (a
    /// simulation included) can construct a positive.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Native(());

    /// One sample of the pending-I/O flag of the worker thread: it names no handle, request, operation or cause.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Sample {
        Positive(Native),
        Negative,
        Error,
        /// What a simulated source can produce; a verdict always refuses it.
        Simulated,
    }

    /// A duplicate of one blocking-pool worker's own thread handle (query and synchronize rights only, not
    /// inheritable). The handle is owned from its creation, so the drop of the last reference closes it exactly once and
    /// no query that holds a reference can overlap the close. The raw value never leaves this type.
    pub struct Worker {
        handle: OwnedHandle,
        counts: Arc<Counts>,
    }

    impl Worker {
        /// Runs on the worker thread itself (the pool's start callback). `None` is a failed or invalid duplication,
        /// which the caller latches as a handle-protocol failure; nothing here unwraps or panics on it.
        pub fn capture(counts: &Arc<Counts>) -> Option<Self> {
            let mut out = HANDLE(std::ptr::null_mut());
            // SAFETY: both pseudo handles are valid in the calling thread and process and are not stored; `out` is a
            // live local the call writes once; no inheritance, explicit access and no options (not same-access).
            let made = unsafe {
                let me = GetCurrentProcess();
                DuplicateHandle(
                    me,
                    GetCurrentThread(),
                    me,
                    &mut out,
                    THREAD_QUERY_INFORMATION.0 | THREAD_SYNCHRONIZE.0,
                    false,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            };
            if made.is_err() || out.is_invalid() {
                return None;
            }
            // SAFETY: the successful duplication returned a new handle that nothing else owns; it is wrapped at once.
            let handle = unsafe { OwnedHandle::from_raw_handle(out.0) };
            counts.opened.fetch_add(1, Ordering::SeqCst);
            Some(Self {
                handle,
                counts: counts.clone(),
            })
        }

        /// One pending-I/O flag query of the worker thread. A failed call is `Error`, never a negative.
        pub fn sample(&self) -> Sample {
            let mut pending = BOOL::default();
            // SAFETY: the handle is open while `self` lives and was made with query rights; `pending` is a valid out pointer.
            let queried = unsafe {
                GetThreadIOPendingFlag(HANDLE(self.handle.as_raw_handle()), &mut pending)
            };
            match queried {
                Ok(()) if pending.as_bool() => Sample::Positive(Native(())),
                Ok(()) => Sample::Negative,
                Err(_) => Sample::Error,
            }
        }

        /// The bounded native wait on the worker thread: `Signaled` is its exit, `Timeout` a live worker.
        pub fn wait(&self, millis: u32) -> Wait {
            wait_from_raw(wait_raw(self.handle.as_raw_handle(), millis).0)
        }
    }

    /// The raw native results the wait mapping names; the fourth, abandoned, is a value the mapping must not accept.
    pub const RAW_SIGNALED: u32 = WAIT_OBJECT_0.0;
    pub const RAW_TIMEOUT: u32 = WAIT_TIMEOUT.0;
    pub const RAW_FAILED: u32 = WAIT_FAILED.0;
    pub const RAW_ABANDONED: u32 = 0x80;

    /// The one mapping of a raw wait result, with no OS call, so a test can inject each raw value to it.
    pub fn wait_from_raw(raw: u32) -> Wait {
        if raw == RAW_SIGNALED {
            Wait::Signaled
        } else if raw == RAW_TIMEOUT {
            Wait::Timeout
        } else if raw == RAW_FAILED {
            Wait::Failed
        } else {
            Wait::Unexpected
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            // The owned handle closes right after this body, as the last field drop; the count is the reference's end.
            self.counts.closed.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::BorrowedHandle;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::GetHandleInformation;

    use super::testing::{Fake, Observe, cmd_exe};
    use super::*;

    const CORE: Kind = Kind::Core(Slot(0));

    /// The first registered server's slot (the slot of the former second kind in the tests below).
    const SERVER: Kind = Kind::Server(Slot::new(0).expect("eight server slots"));

    /// Whether every slot, the core's and each server's, is empty.
    fn all_empty(slots: &Mutex<Slots>) -> bool {
        let held = lock(slots);
        held.core.iter().all(Option::is_none) && held.servers.iter().all(Option::is_none)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn loss_of_scope_before_resume_is_supervised() {
        let dir = private_root::PrivateRoot::new("scope");
        let exe = dir.join("test.exe");
        // This test never resumes a process. Even in case of a regression the
        // copied test binary is limited to listing tests, with no test body run.
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let spec = Spec {
            exe: &exe,
            args: &["--list"],
            cwd: &dir,
            system_root: None,
            env: &[],
            kill_on_drop: true,
        };
        for phase in 0..2 {
            let fake = Fake::new(Observe::Real);
            let slots = Mutex::new(Slots::default());
            struct Reap<'a>(&'a Mutex<Slots>);
            impl Drop for Reap<'_> {
                fn drop(&mut self) {
                    reap_with(&Real, self.0, Duration::from_secs(5));
                    if occupied_in(self.0, SERVER).is_some() && !std::thread::panicking() {
                        panic!("unconfirmed test child exit");
                    }
                }
            }
            let _reap = Reap(&slots);
            let checks = std::cell::Cell::new(0);
            let allowed = || {
                let n = checks.get();
                checks.set(n + 1);
                n < phase
            };
            let result = guarded_start(
                &fake,
                &slots,
                SERVER,
                &spec,
                |_| true,
                &Boundary {
                    order: &Mutex::new(()),
                    valid: &allowed,
                },
                false,
            );
            assert!(matches!(result, Err(Failure::Failed)));
            assert_eq!(fake.wraps(), u32::from(phase > 0));
            assert_eq!(fake.terminates(), u32::from(phase > 0));
            assert_eq!(fake.resumes.load(Ordering::SeqCst), 0);
            if phase > 0 {
                assert_eq!(fake.observed(), [CLEANUP_WAIT]);
                assert!(fake.exited(0));
                assert!(occupied_in(&slots, SERVER).is_none());
                assert_eq!(checks.get(), 2);
            } else {
                // Refused at the creation boundary: no child exists.
                assert_eq!(checks.get(), 1);
            }
        }
        std::fs::remove_file(exe).unwrap();
    }

    std::thread_local! {
        /// Set by a [`Cleanup`] that could not confirm what it guarded (an unconfirmed exit, or missing evidence),
        /// before it reports. While it is set, no [`Marker`] of this test thread deletes its directory.
        static WITHHOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// How many [`Cleanup`] guards of this test thread have not finished their confirmation. A directory dropped
        /// while one is outstanding (a wrong declaration order, or a confirmation that itself unwound) is kept.
        static LIVE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// How many child registrations of this test thread are latched but not yet resolved: set before the fallible
        /// duplication, so a registration that fails (or unwinds) can never read as an empty, successful cleanup.
        static MISSING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// Whether a fixture directory dropped now must be kept: no cleanup has positively confirmed its children.
    fn withheld() -> bool {
        WITHHOLD.with(std::cell::Cell::get)
            || LIVE.with(std::cell::Cell::get) > 0
            || registration_pending()
    }

    fn registration_pending() -> bool {
        MISSING.with(std::cell::Cell::get) > 0
    }

    /// The one decision about a fixture directory, shared by [`Marker`] and by the controls that observe it with a
    /// fake destructor: dropped (deleted) only when nothing is withheld, otherwise kept, with a fixed diagnostic.
    fn release_or_keep<T>(item: T) {
        if withheld() {
            eprintln!("fixture directory kept: cleanup unconfirmed");
            std::mem::forget(item);
        } else {
            drop(item);
        }
    }

    /// Ends the withholding after a test made its own independent, positive observation of every guarded child and
    /// slot. Never part of the panic validator: matching an injected panic is no evidence about a cleanup.
    fn release_withheld() {
        WITHHOLD.with(|w| w.set(false));
        MISSING.with(|m| m.set(0));
    }

    /// A private fixture directory a child uses as its working directory. Its deletion follows the independently
    /// confirmed cleanup: after an unconfirmed one (also while unwinding) the directory is kept, with a fixed
    /// diagnostic, rather than removed as though the cleanup had succeeded.
    struct Marker(Option<private_root::PrivateRoot>);
    impl Marker {
        fn exists(&self) -> bool {
            self.join("started.marker").exists()
        }
    }
    impl std::ops::Deref for Marker {
        type Target = private_root::PrivateRoot;
        fn deref(&self) -> &private_root::PrivateRoot {
            self.0.as_ref().expect("a live fixture directory")
        }
    }
    impl Drop for Marker {
        fn drop(&mut self) {
            if let Some(root) = self.0.take() {
                release_or_keep(root);
            }
        }
    }
    fn marker(name: &str) -> Marker {
        Marker(Some(private_root::PrivateRoot::new(name)))
    }

    /// How the guard duplicates a process handle for its independent observation; tests replace it to force a failure.
    type Duplicate = fn(&OwnedHandle) -> io::Result<OwnedHandle>;

    /// Test-owned cleanup on every exit, an unwind included. Declare it after the slots it empties and after the
    /// fixture directory its children use as their working directory, so it drops before both. On drop it retains
    /// a duplicate of each occupied slot's process handle (and of each watched live child) before anything can empty
    /// a slot, requests real termination, and then requires two independent observations: both slots empty, and each
    /// retained duplicate signaled. A termination request or a dropped handle is not an observation, and a
    /// duplicate that could not be acquired is missing evidence, which fails: it is never counted as an observation.
    /// A failed confirmation panics with a fixed label, except while already unwinding, where it prints the label
    /// instead so the original panic is neither masked nor turned into an abort.
    struct Cleanup<'a> {
        slots: &'a Mutex<Slots>,
        watched: Vec<OwnedHandle>,
        duplicate: Duplicate,
    }

    impl<'a> Cleanup<'a> {
        fn new(slots: &'a Mutex<Slots>) -> Self {
            LIVE.with(|live| live.set(live.get() + 1));
            Self {
                slots,
                watched: Vec::new(),
                duplicate: |handle| handle.try_clone(),
            }
        }

        /// Retains a duplicate of a live child's process handle that is held outside the slots. The caller's
        /// child keeps the original handle until this returns. If no duplicate can be acquired, the original handle
        /// itself is used here, bounded, to end the child and observe its exit, and only then does this fail with a
        /// fixed label naming whether the exit was observed. Nothing is inferred from a closed pipe or a dropped
        /// handle.
        fn watch(&mut self, child: &Child) {
            // Latched before anything fallible: an unresolved registration is a missing observation even when the
            // watched and slotted sets are empty at the drop.
            MISSING.with(|m| m.set(m.get() + 1));
            match (self.duplicate)(&child.process) {
                Ok(dup) => {
                    self.watched.push(dup);
                    MISSING.with(|m| m.set(m.get().saturating_sub(1)));
                }
                Err(_) => {
                    let _ = terminate_raw(child.raw_handle());
                    if signaled(child.raw_handle(), Duration::from_secs(5)) {
                        // The process object itself was observed signaled: a positive observation.
                        MISSING.with(|m| m.set(m.get().saturating_sub(1)));
                        panic!("test child handle duplication failed (child ended)");
                    }
                    panic!("test child handle duplication failed (child exit unconfirmed)");
                }
            }
        }
    }

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let mut retained = std::mem::take(&mut self.watched);
            let mut evidence = true;
            {
                let held = lock(self.slots);
                for child in held.core.iter().chain(&held.servers).flatten() {
                    match (self.duplicate)(&child.process) {
                        Ok(dup) => retained.push(dup),
                        Err(_) => evidence = false,
                    }
                }
            }
            // The real reaper observes each slotted original handle itself before it clears a slot.
            reap_with(&Real, self.slots, Duration::from_secs(5));
            for dup in &retained {
                let _ = terminate_raw(dup.as_raw_handle());
            }
            let confirmed = !registration_pending()
                && all_empty(self.slots)
                && retained
                    .iter()
                    .all(|dup| signaled(dup.as_raw_handle(), Duration::from_secs(5)));
            let label = if !confirmed {
                "unconfirmed test child exit"
            } else if !evidence {
                "test child evidence unavailable"
            } else {
                // Positively confirmed: only now may the directories of the guarded children go.
                LIVE.with(|live| live.set(live.get().saturating_sub(1)));
                return;
            };
            // Before anything is reported: no directory is deleted on the strength of this cleanup.
            WITHHOLD.with(|w| w.set(true));
            LIVE.with(|live| live.set(live.get().saturating_sub(1)));
            if std::thread::panicking() {
                eprintln!("{label} during unwind");
            } else {
                panic!("{label}");
            }
        }
    }

    /// Requires a caught panic to be exactly the injected one; any other panic keeps unwinding.
    fn expect_injected(caught: std::thread::Result<()>, label: &str) {
        let payload = caught.expect_err("the injected failure unwinds");
        let text = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        if text != Some(label) {
            std::panic::resume_unwind(payload);
        }
    }

    /// O-F6: a directory goes only after a positively confirmed cleanup. An outstanding guard, an unconfirmed one and
    /// a confirmation that unwound all keep it; the injected-failure helper is the only thing that ends the withholding.
    #[test]
    fn a_fixture_directory_is_kept_until_its_cleanup_is_confirmed() {
        assert!(!withheld(), "nothing is outstanding at the start");
        let slots = Mutex::default();
        {
            let _cleanup = Cleanup::new(&slots);
            assert!(
                withheld(),
                "a guard that has not confirmed keeps the directories"
            );
        }
        assert!(!withheld(), "an empty, confirmed cleanup releases them");
        // A confirmation that fails with a live, unobservable child keeps them, also during the unwind.
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("keep-evidence");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                cleanup.duplicate = |_| Err(io::Error::other("injected duplication failure"));
                let outcome =
                    start_probe(&fake, &slots, CORE, &probe, false, &AtomicBool::new(false));
                assert_eq!(outcome.err(), Some(Failure::Job));
            }));
        assert!(
            withheld(),
            "the unconfirmed cleanup withholds the directory"
        );
        expect_injected(caught, "test child evidence unavailable");
        assert!(
            withheld(),
            "matching the injected label is no evidence: the withholding stays"
        );
        assert!(
            fake.exited(0),
            "the real process was independently observed to end"
        );
        assert!(
            occupied_in(&slots, CORE).is_none() && occupied_in(&slots, SERVER).is_none(),
            "and its slot is empty"
        );
        release_withheld();
        assert!(
            !withheld(),
            "only the test's own positive observations end it"
        );
    }

    /// O-F6, a cleanup that fails while an unrelated assertion unwinds: the validator accepts the original panic but
    /// the cleanup's own failure survives it. The directory is kept (observed through a fake destructor in the same
    /// decision path the real fixture directory uses), and goes only after the test's independent observations of
    /// the guarded child and slots.
    #[test]
    fn a_cleanup_failure_under_an_unrelated_panic_keeps_the_directory() {
        struct Deleted(std::sync::Arc<AtomicBool>);
        impl Drop for Deleted {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("keep-under-panic");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                cleanup.duplicate = |_| Err(io::Error::other("injected duplication failure"));
                let outcome =
                    start_probe(&fake, &slots, CORE, &probe, false, &AtomicBool::new(false));
                assert_eq!(outcome.err(), Some(Failure::Job));
                panic!("original failure");
            }));
        expect_injected(caught, "original failure");
        let gone = std::sync::Arc::new(AtomicBool::new(false));
        assert!(
            withheld(),
            "the cleanup's own failure survives the validator"
        );
        release_or_keep(Deleted(gone.clone()));
        assert!(!gone.load(Ordering::SeqCst), "kept, not deleted");
        assert!(
            occupied_in(&slots, CORE).is_none() && occupied_in(&slots, SERVER).is_none(),
            "the real reaper emptied the slots"
        );
        assert!(
            fake.exited(0),
            "the retained duplicate shows the real process signaled"
        );
        release_withheld();
        release_or_keep(Deleted(gone.clone()));
        assert!(
            gone.load(Ordering::SeqCst),
            "deleted after positive confirmation"
        );
    }

    /// Starts the marker probe through `os`; `holds` answers the Job check and records whether it was asked.
    fn start_probe(
        os: &dyn Os,
        slots: &Mutex<Slots>,
        kind: Kind,
        marker: &Marker,
        holds: bool,
        asked: &AtomicBool,
    ) -> Result<Spawned, Failure> {
        let exe = cmd_exe();
        let args = ["/d", "/s", "/c", "echo x>started.marker"];
        let root = std::env::var_os("SystemRoot");
        let spec = Spec {
            exe: &exe,
            args: &args,
            cwd: marker,
            system_root: root.as_deref(),
            env: &[],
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

    /// The marker probe started the way the production core start does: with its kind reserved for it.
    fn start_leased(
        os: &dyn Os,
        slots: &Mutex<Slots>,
        marker: &Marker,
    ) -> Result<Spawned, Failure> {
        let exe = cmd_exe();
        let args = ["/d", "/s", "/c", "echo x>started.marker"];
        let root = std::env::var_os("SystemRoot");
        let spec = Spec {
            exe: &exe,
            args: &args,
            cwd: marker,
            system_root: root.as_deref(),
            env: &[],
            kill_on_drop: false,
        };
        guarded_start(
            os,
            slots,
            CORE,
            &spec,
            |_| true,
            &Boundary {
                order: &Mutex::new(()),
                valid: &|| true,
            },
            true,
        )
    }

    fn leased_in(slots: &Mutex<Slots>) -> bool {
        lock(slots).core_leased[0]
    }

    /// C-F1: a started core keeps its kind reserved with no unowned moment. While its supervisor has not yet run (an
    /// initial failed observation, a deferred task) a second start is refused before anything is created; the
    /// supervisor's deposit of the unconfirmed child (the attempted handover) changes the owner, not the refusal; and
    /// only a real termination observed signaled opens the kind again. Creation, resume, termination, observation
    /// and refusal are counted independently. Starts the fixed marker probe (a fixture needing review before any
    /// run).
    #[test]
    fn a_started_core_keeps_its_kind_reserved_until_its_exit_is_observed() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Real);
        let first = marker("lease-first");
        let refused = marker("lease-refused");
        let refused_again = marker("lease-refused-again");
        let again = marker("lease-again");
        let mut cleanup = Cleanup::new(&slots);
        let started = start_leased(&fake, &slots, &first).expect("the first start");
        cleanup.watch(&started.child);
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (1, 1),
            "created once and resumed once"
        );
        assert_eq!(
            (occupied_in(&slots, CORE), leased_in(&slots)),
            (None, true),
            "handed over to its supervisor, the kind reserved in the same step"
        );

        // The supervisor has not run: a real second admission is refused, before anything exists.
        let err = start_leased(&fake, &slots, &refused).err();
        assert_eq!(err, Some(Failure::Failed), "refused before the handover");
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (1, 1),
            "nothing was created or resumed for it"
        );
        assert!(!refused.exists(), "the refused start never ran");

        // The attempted handover: the unconfirmed child is deposited, and the reservation ends in the same step.
        retain_in(&slots, CORE, started.child);
        assert_eq!(
            (occupied_in(&slots, CORE), leased_in(&slots)),
            (Some(true), false),
            "one owner at a time: the slot, not both"
        );
        let err = start_leased(&fake, &slots, &refused_again).err();
        assert_eq!(err, Some(Failure::Failed), "refused after the handover");
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (1, 1),
            "nothing was created or resumed for it either"
        );
        assert!(!refused_again.exists());
        assert_eq!(fake.terminates(), 0, "nothing requested a termination yet");

        // A real termination observed signaled opens the kind; only then is a start admitted again.
        reap_with(&fake, &slots, Duration::from_secs(5));
        assert_eq!(
            fake.terminates(),
            1,
            "one termination request, by the reaper"
        );
        assert_eq!(fake.observed().len(), 1, "one bounded observation");
        assert!(fake.exited(0), "the retained process object is signaled");
        assert_eq!(
            (occupied_in(&slots, CORE), leased_in(&slots)),
            (None, false),
            "emptied by the observed exit"
        );
        let next = start_leased(&fake, &slots, &again).expect("admitted again");
        cleanup.watch(&next.child);
        assert_eq!(
            (fake.wraps(), fake.resumes.load(Ordering::SeqCst)),
            (2, 2),
            "the re-admitted start created and resumed once more"
        );
        // Handed to the slot so the cleanup observes it and no reservation outlives the test.
        retain_in(&slots, CORE, next.child);
    }

    /// C-F1: a confirmed exit (the process object signaled, observed by the child's own wait) ends the reservation,
    /// and an exit that is only requested does not. The wait runs on a one-thread runtime; the production seam is the
    /// per-thread one. Starts the fixed marker probe.
    #[test]
    fn a_confirmed_exit_ends_the_reservation_and_a_request_alone_does_not() {
        let fake = std::rc::Rc::new(Fake::new(Observe::Real));
        let installed = super::testing::install(fake.clone());
        SLOTS.with(|slots| {
            // The private directories first, so they are dropped last: the cleanup that reaps the children, which
            // use them as their working directory, runs before either is removed, on every exit.
            let first = marker("lease-wait-first");
            let second = marker("lease-wait-second");
            let mut cleanup = Cleanup::new(slots);
            let mut started = start_leased(&*fake, slots, &first).expect("the first start");
            cleanup.watch(&started.child);
            started.child.start_kill();
            assert!(leased_in(slots), "a request alone ends nothing");
            assert_eq!(
                start_leased(&*fake, slots, &second).err(),
                Some(Failure::Failed),
                "still refused after the request"
            );
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            // Bounded: an exit that never shows fails here, with the cleanup still to run, not in an endless wait.
            // The timer is built inside the entered runtime, not before it.
            runtime
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(5), started.child.wait()).await
                })
                .expect("the exit was observed within its bound")
                .expect("the exit was observed");
            assert!(!leased_in(slots), "the confirmed exit ended it");
            let next = start_leased(&*fake, slots, &second).expect("admitted after the exit");
            cleanup.watch(&next.child);
            retain_in(slots, CORE, next.child);
        });
        drop(installed);
    }

    /// C-F1: a started core dropped without a confirmed exit is neither lost nor assumed gone. With its exit
    /// unobserved it is deposited in its slot (the kind stays refused until a real reap); with the exit observed in
    /// the one bounded observation the kind is open. Starts the fixed marker probe.
    #[test]
    fn a_dropped_core_is_deposited_unless_its_exit_is_observed() {
        for observe in [Observe::Never, Observe::Real] {
            let confirmed = observe == Observe::Real;
            let fake = std::rc::Rc::new(Fake::new(observe));
            let installed = super::testing::install(fake.clone());
            SLOTS.with(|slots| {
                // Declared before the cleanup, which must reap the children before either directory is removed.
                let first = marker("lease-drop-first");
                let second = marker("lease-drop-second");
                let mut cleanup = Cleanup::new(slots);
                let started = start_leased(&*fake, slots, &first).expect("the first start");
                cleanup.watch(&started.child);
                drop(started);
                assert_eq!(fake.terminates(), 1, "one termination request on drop");
                assert_eq!(
                    fake.observed(),
                    [CLEANUP_WAIT],
                    "one observation, bounded by the one cleanup limit"
                );
                if confirmed {
                    assert_eq!(
                        (occupied_in(slots, CORE), leased_in(slots)),
                        (None, false),
                        "an observed exit opens the kind"
                    );
                    let next = start_leased(&*fake, slots, &second).expect("admitted");
                    cleanup.watch(&next.child);
                    retain_in(slots, CORE, next.child);
                } else {
                    assert_eq!(
                        (occupied_in(slots, CORE), leased_in(slots)),
                        (Some(true), false),
                        "deposited, the reservation ended in the same step"
                    );
                    assert_eq!(
                        start_leased(&*fake, slots, &second).err(),
                        Some(Failure::Failed),
                        "refused"
                    );
                    assert!(!second.exists());
                }
            });
            drop(installed);
        }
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
        assert!(all_empty(slots));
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
                    assert!(occupied(CORE).is_none() && occupied(SERVER).is_none());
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
        let block = |root: Option<&str>| env_block(root.map(OsStr::new), &[]);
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
        let mut cleanup = Cleanup::new(&slots);
        let asked = AtomicBool::new(false);
        let mut spawned = start_probe(&Real, &slots, CORE, &marker, true, &asked).unwrap();
        cleanup.watch(&spawned.child);
        assert!(asked.load(Ordering::SeqCst));
        tokio::time::timeout(Duration::from_secs(10), spawned.child.wait())
            .await
            .expect("the probe exits")
            .unwrap();
        assert!(marker.exists(), "a held child runs");
        assert!(occupied_in(&slots, CORE).is_none());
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
            let _cleanup = Cleanup::new(&slots);
            let asked = AtomicBool::new(false);
            let err = start_probe(&fake, &slots, CORE, &marker, resume_fails, &asked).err();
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
            assert!(occupied_in(&slots, CORE).is_none());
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
        let first = marker("wrap");
        let second = marker("proven");
        let _cleanup = Cleanup::new(&slots);
        let err = start_probe(&fake, &slots, CORE, &first, true, &asked).err();
        assert_eq!(err, Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst), "the check never ran");
        assert_eq!(occupied_in(&slots, CORE), Some(false), "not proven");

        let fake = Fake {
            fail_resume: true,
            ..Fake::new(Observe::Never)
        };
        let err = start_probe(
            &fake,
            &slots,
            SERVER,
            &second,
            true,
            &AtomicBool::new(false),
        )
        .err();
        assert_eq!(err, Some(Failure::Resume));
        assert_eq!(occupied_in(&slots, SERVER), Some(true), "proven");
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
        let probe = marker("term");
        // The child stays live in its slot until the explicit reaper below; this guard ends it on an unwind too.
        let _cleanup = Cleanup::new(&slots);
        let started = Instant::now();
        let outcome = start_probe(&fake, &slots, CORE, &probe, false, &AtomicBool::new(false));
        assert_eq!(outcome.err(), Some(Failure::Job));
        assert!(
            started.elapsed() >= Duration::from_millis(900),
            "the bounded observation really waited"
        );
        assert_eq!(
            occupied_in(&slots, CORE),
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
        assert!(occupied_in(&slots, CORE).is_some());
        // A kill request that is not observed is not a collection.
        reap_with(
            &Fake::new(Observe::Never),
            &slots,
            Duration::from_millis(100),
        );
        assert!(occupied_in(&slots, CORE).is_some());
        // Only a real termination observed signaled empties the slot.
        reap_for_real(&slots);
        assert!(fake.exited(0));
    }

    /// The danger point of the failed-termination test: the live, suspended child sits in its slot because its
    /// termination failed, and an assertion then fails before the explicit reaper. The cleanup guard must end the
    /// child on that unwind. Observed after the unwind through the fake's own retained duplicate of the process
    /// handle (taken when termination was requested), apart from the guard's request: the slot is empty, the real
    /// process object is signaled, and the suspended child never ran. The caught panic must be the injected one.
    #[test]
    fn an_assertion_failure_with_a_stranded_child_is_cleaned_up_on_unwind() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("unwind-cleanup");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _cleanup = Cleanup::new(&slots);
                let outcome =
                    start_probe(&fake, &slots, CORE, &probe, false, &AtomicBool::new(false));
                assert_eq!(outcome.err(), Some(Failure::Job));
                // The control is only meaningful with the child live in its slot, as in the guarded test.
                assert_eq!(occupied_in(&slots, CORE), Some(false));
                assert!(!fake.exited(0), "the child is live at the danger point");
                panic!("injected assertion failure");
            }));
        expect_injected(caught, "injected assertion failure");
        assert!(
            occupied_in(&slots, CORE).is_none() && occupied_in(&slots, SERVER).is_none(),
            "the slots are empty after the unwind"
        );
        assert!(
            fake.exited(0),
            "the retained duplicate shows the real process signaled"
        );
        assert!(!probe.exists(), "the suspended child never ran");
    }

    /// The same unwind for a live child the test itself holds (outside the slots): the pipe ends and the test's own
    /// duplicate of the process handle outlive the unwind, so only the guard can end the child. The child is
    /// observed signaled through that duplicate. The caught panic must be the injected one.
    #[test]
    fn a_panic_with_a_live_child_held_by_the_test_is_cleaned_up_on_unwind() {
        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let keep = std::cell::RefCell::new(None);
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                let spec = Spec {
                    exe: &exe,
                    args: &["/d", "/q"],
                    cwd: exe.parent().unwrap(),
                    system_root: root.as_deref(),
                    env: &[],
                    kill_on_drop: false,
                };
                // cmd reads its stdin, which stays open past the unwind, so it runs until it is ended.
                let spawned = start_with(&Real, &slots, CORE, &spec, |_| true).unwrap();
                cleanup.watch(&spawned.child);
                let own = spawned.child.process.try_clone().unwrap();
                assert!(
                    !signaled(own.as_raw_handle(), Duration::from_millis(100)),
                    "the child is live at the danger point"
                );
                *keep.borrow_mut() = Some((own, spawned.stdin, spawned.stdout));
                panic!("injected failure with a live child");
            }));
        expect_injected(caught, "injected failure with a live child");
        let (own, _stdin, _stdout) = keep.take().expect("the retained handles");
        assert!(
            signaled(own.as_raw_handle(), Duration::from_secs(1)),
            "the live child was ended by the cleanup, not by closing its pipes"
        );
        assert!(occupied_in(&slots, CORE).is_none());
    }

    /// R1-F1: a duplicate of the process handle cannot be acquired for a live child held outside the slots, whose
    /// kill_on_drop is off. The caller's child still owns the original handle, so the guard must use it, bounded, to
    /// end the child and observe the exit, and only then fail with the fixed label that says the child ended. The
    /// duplication result is injected after a real registration supplied the test's own independent duplicate; that
    /// registration is the setup guard (it is disarmed only after the test's duplicate exists, and nothing fallible
    /// runs in between). The pipe ends stay open past the unwind, so a closed pipe cannot explain the exit. A wrong
    /// panic, an acquisition that did not fail, or an exit before the injection fails the test.
    #[test]
    fn a_failed_duplicate_for_a_live_child_outside_the_slots_ends_it_with_the_original_handle() {
        std::thread_local!(static PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let keep = std::cell::RefCell::new(None);
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                let spec = Spec {
                    exe: &exe,
                    args: &["/d", "/q"],
                    cwd: exe.parent().unwrap(),
                    system_root: root.as_deref(),
                    env: &[],
                    kill_on_drop: false,
                };
                let spawned = start_with(&Real, &slots, CORE, &spec, |_| true).unwrap();
                // Setup: the real registration guards the child until the injected failure.
                cleanup.watch(&spawned.child);
                let own = cleanup.watched[0].try_clone().unwrap();
                assert!(
                    !signaled(own.as_raw_handle(), Duration::from_millis(100)),
                    "the child is live before the injected failure"
                );
                *keep.borrow_mut() = Some((own, spawned.stdin, spawned.stdout));
                // From here the original handle is the only cleanup path.
                cleanup.watched.clear();
                cleanup.duplicate = |_| {
                    PENDING.with(|p| p.set(registration_pending()));
                    Err(io::Error::other("injected duplication failure"))
                };
                cleanup.watch(&spawned.child);
                panic!("the failed acquisition did not fail");
            }));
        expect_injected(caught, "test child handle duplication failed (child ended)");
        assert!(
            PENDING.with(std::cell::Cell::get),
            "the registration was latched before the fallible duplication"
        );
        assert!(
            !withheld(),
            "the child's exit was positively observed through its original handle"
        );
        let (own, _stdin, _stdout) = keep.take().expect("the retained handles");
        assert!(
            signaled(own.as_raw_handle(), Duration::from_secs(1)),
            "the child was ended through the original handle, with its pipes still open"
        );
        assert!(
            occupied_in(&slots, CORE).is_none() && occupied_in(&slots, SERVER).is_none(),
            "no side effect in the slots"
        );
    }

    /// R1-F1, slotted child: a duplicate that cannot be acquired is missing evidence, not a second observation. The
    /// real reaper still ends the slotted child through its original handle and empties the slot, and the guard
    /// then fails with the fixed evidence label instead of passing. Observed apart from the guard through the
    /// fake's own retained duplicate. The caught panic must be exactly that label.
    #[test]
    fn a_failed_duplicate_for_a_slotted_child_is_reported_and_never_counted_as_evidence() {
        let slots = Mutex::default();
        let fake = Fake {
            fail_terminate: true,
            ..Fake::new(Observe::Real)
        };
        let probe = marker("evidence");
        let caught: std::thread::Result<()> =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cleanup = Cleanup::new(&slots);
                cleanup.duplicate = |_| Err(io::Error::other("injected duplication failure"));
                let outcome =
                    start_probe(&fake, &slots, CORE, &probe, false, &AtomicBool::new(false));
                assert_eq!(outcome.err(), Some(Failure::Job));
                assert_eq!(occupied_in(&slots, CORE), Some(false));
                assert!(!fake.exited(0), "the child is live when the guard runs");
                // No panic here: the guard's own drop must fail with the evidence label.
            }));
        expect_injected(caught, "test child evidence unavailable");
        assert!(
            occupied_in(&slots, CORE).is_none() && occupied_in(&slots, SERVER).is_none(),
            "the real reaper still emptied the slots"
        );
        assert!(
            fake.exited(0),
            "the retained duplicate shows the real process signaled"
        );
        assert!(!probe.exists(), "the suspended child never ran");
        release_withheld();
    }

    /// AC-4: the first failure closes the kind: a later start of that kind is refused before anything is created, and
    /// the other kind is unaffected.
    #[tokio::test]
    async fn an_occupied_kind_refuses_before_creation_and_the_other_kind_starts() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        let initial = marker("occ1");
        let other = marker("occ3");
        let occ2 = marker("occ2");
        let mut cleanup = Cleanup::new(&slots);
        let first = start_probe(
            &fake,
            &slots,
            CORE,
            &initial,
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(first.err(), Some(Failure::Job));
        assert_eq!(occupied_in(&slots, CORE), Some(false));
        let (wraps, terminates) = (fake.wraps(), fake.terminates());
        let asked = AtomicBool::new(false);
        let second = start_probe(&fake, &slots, CORE, &occ2, true, &asked);
        assert_eq!(second.err(), Some(Failure::Failed));
        assert!(
            !asked.load(Ordering::SeqCst),
            "no check ran: nothing was created"
        );
        assert_eq!((fake.wraps(), fake.terminates()), (wraps, terminates));
        let mut synth =
            start_probe(&Real, &slots, SERVER, &other, true, &AtomicBool::new(false)).unwrap();
        cleanup.watch(&synth.child);
        tokio::time::timeout(Duration::from_secs(10), synth.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(other.exists());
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
        let _cleanup = Cleanup::new(&slots);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start_probe(&fake, &slots, CORE, &marker, true, &AtomicBool::new(false))
        }));
        assert!(caught.is_err());
        assert!(slots.is_poisoned());
        assert_eq!(fake.terminates(), 1);
        assert_eq!(fake.observed(), [CLEANUP_WAIT]);
        assert_eq!(occupied_in(&slots, CORE), Some(true));
        assert!(!marker.exists());
        reap_for_real(&slots);
        assert!(fake.exited(0));
    }

    /// AC-4: reap works against one deadline however many slots are occupied; an unobserved request never counts.
    #[test]
    fn reap_uses_one_shared_deadline_for_both_slots() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        let probe = marker("reap");
        let _cleanup = Cleanup::new(&slots);
        for kind in [CORE, SERVER] {
            let outcome = start_probe(&fake, &slots, kind, &probe, false, &AtomicBool::new(false));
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
        assert!(occupied_in(&slots, CORE).is_some() && occupied_in(&slots, SERVER).is_some());
        reap_for_real(&slots);
    }

    #[test]
    fn a_missing_executable_creates_nothing() {
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Real);
        let root = private_root::PrivateRoot::new("missing-exe");
        let exe = root.join("no-such-child.exe");
        let spec = Spec {
            exe: &exe,
            args: &[],
            cwd: exe.parent().unwrap(),
            system_root: None,
            env: &[],
            kill_on_drop: false,
        };
        let asked = AtomicBool::new(false);
        let outcome = start_with(&fake, &slots, CORE, &spec, |_| {
            asked.store(true, Ordering::SeqCst);
            true
        });
        assert_eq!(outcome.err(), Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst));
        assert_eq!((fake.wraps(), fake.terminates()), (0, 0));
        assert!(occupied_in(&slots, CORE).is_none());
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
            env: &[],
            kill_on_drop,
        };
        let mut cleanup = Cleanup::new(&slots);
        // cmd reads its stdin, which this test keeps open, so the child runs until it is killed.
        let mut running = start_with(&Real, &slots, CORE, &spec(false), |_| true).unwrap();
        cleanup.watch(&running.child);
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

        let dropped = start_with(&Real, &slots, CORE, &spec(true), |_| true).unwrap();
        cleanup.watch(&dropped.child);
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

    /// S5: the server environment is `SystemRoot`, the default-list variables the Gateway's environment has and the
    /// declared entries: a declared name replaces a default one, a redeclared `SystemRoot` is dropped, nothing outside the
    /// list is read or inherited, and the whole block is sorted by name case-insensitively (upper-case order, so
    /// `APPDATA` before `A_B`).
    #[test]
    fn environment_block_is_sorted_default_plus_declared() {
        // A synthetic Gateway environment, looked up case-insensitively as Windows does.
        let gateway = [
            ("APPDATA", r"C:\ad"),
            ("Path", r"C:\bin"),
            ("TEMP", r"C:\t"),
            ("ProgramFiles(x86)", r"C:\pf86"),
            ("windir", r"C:\W"),
            ("OUTSIDE_VAR", "outside"),
            ("SystemRoot", r"C:\W"),
        ];
        let looked = std::cell::RefCell::new(Vec::new());
        let defaults = default_env(|name| {
            looked.borrow_mut().push(name.to_owned());
            gateway
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| OsString::from(v))
        });
        assert_eq!(*looked.borrow(), DEFAULT_ENV, "the fixed list, each once");
        let names: Vec<_> = defaults.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            ["APPDATA", "PATH", "PROGRAMFILES(X86)", "TEMP", "WINDIR"]
        );
        let declared = [
            ("path", r"D:\own"),
            ("Zed", "z"),
            ("A_B", "x"),
            ("SYSTEMROOT", "redeclared"),
        ];
        let entries: Vec<(&str, &OsStr)> = defaults
            .iter()
            .map(|(n, v)| (*n, v.as_os_str()))
            .chain(declared.iter().map(|(n, v)| (*n, OsStr::new(v))))
            .collect();
        let block = env_block(Some(OsStr::new(r"C:\W")), &entries);
        assert_eq!(
            String::from_utf16(&block).unwrap(),
            "APPDATA=C:\\ad\0A_B=x\0path=D:\\own\0PROGRAMFILES(X86)=C:\\pf86\0SystemRoot=C:\\W\0\
             TEMP=C:\\t\0WINDIR=C:\\W\0Zed=z\0\0"
        );
    }

    /// S5: one startup slot per registered server beside the core's (eight, by position in ID order). An occupied slot
    /// refuses only its own server's start, before anything is created; another server's start runs; the reaper
    /// observes every occupied slot. Starts the fixed marker probe.
    #[tokio::test]
    async fn slots_are_per_server() {
        assert!(Slot::new(SERVERS - 1).is_some() && Slot::new(SERVERS).is_none());
        let last = Kind::Server(Slot::new(SERVERS - 1).unwrap());
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Never);
        let refused = marker("slot-refused");
        let again = marker("slot-again");
        let other = marker("slot-other");
        let other_refused = marker("slot-other-refused");
        let mut cleanup = Cleanup::new(&slots);
        let first = start_probe(
            &fake,
            &slots,
            SERVER,
            &refused,
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(first.err(), Some(Failure::Job));
        assert_eq!(occupied_in(&slots, SERVER), Some(false));
        let (wraps, terminates) = (fake.wraps(), fake.terminates());
        let asked = AtomicBool::new(false);
        let second = start_probe(&fake, &slots, SERVER, &again, true, &asked);
        assert_eq!(second.err(), Some(Failure::Failed), "its own slot refuses");
        assert!(!asked.load(Ordering::SeqCst), "nothing was created");
        assert_eq!((fake.wraps(), fake.terminates()), (wraps, terminates));
        assert!(!again.exists());
        assert!(occupied_in(&slots, CORE).is_none() && occupied_in(&slots, last).is_none());
        let mut started =
            start_probe(&Real, &slots, last, &other, true, &AtomicBool::new(false)).unwrap();
        cleanup.watch(&started.child);
        tokio::time::timeout(Duration::from_secs(10), started.child.wait())
            .await
            .expect("the probe exits")
            .unwrap();
        assert!(other.exists(), "another server's slot starts");
        // Two occupied server slots: one reap requests and observes both against its one bound.
        let outcome = start_probe(
            &fake,
            &slots,
            last,
            &other_refused,
            false,
            &AtomicBool::new(false),
        );
        assert_eq!(outcome.err(), Some(Failure::Job));
        assert_eq!(
            (occupied_in(&slots, SERVER), occupied_in(&slots, last)),
            (Some(false), Some(false))
        );
        let real = Fake::new(Observe::Real);
        reap_with(&real, &slots, Duration::from_secs(5));
        assert_eq!((real.terminates(), real.observed().len()), (2, 2));
        assert!(real.exited(0) && real.exited(1));
        assert!(all_empty(&slots));
    }

    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new(cmd_exe())
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "junction creation failed");
    }

    /// S5: an absolute command is used as written; a bare name is found only in the absolute PATH entries outside the
    /// working directory and the repository key, in entry order, trying .exe, .cmd and .bat (or the name itself when it
    /// has an extension); a link leaf is taken; nothing else is searched.
    #[test]
    fn path_resolution_rows() {
        let root = private_root::PrivateRoot::new("resolve");
        let dir = |rel: &str| {
            let d = root.join(rel);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let touch = |d: &Path, name: &str| std::fs::write(d.join(name), b"").unwrap();
        let (a, b, c) = (dir("a"), dir("b"), dir("c"));
        let (cwd, cwd_bin) = (dir("cwd"), dir(r"cwd\bin"));
        let (repo, repo_bin) = (dir("repo"), dir(r"repo\bin"));
        for d in [&cwd, &cwd_bin, &repo, &repo_bin] {
            touch(d, "tool.exe");
        }
        touch(&a, "tool.bat");
        for name in ["tool.exe", "tool.cmd", "tool.bat"] {
            touch(&b, name);
        }
        for name in ["only.bat", "only.cmd", "named.js"] {
            touch(&c, name);
        }
        dir(r"c\folder.exe");
        junction(&c.join("linked.exe"), &a);
        let find = |command: &str, entries: &[OsString]| {
            let path = std::env::join_paths(entries).unwrap();
            resolve(command, Some(&path), Some(&cwd), Some(&repo))
        };
        let os = |p: &Path| p.as_os_str().to_owned();

        // An absolute command, as written, without PATH, working directory or existence.
        assert_eq!(
            resolve(r"C:\nowhere\x.exe", None, None, None),
            Some(PathBuf::from(r"C:\nowhere\x.exe"))
        );
        // Entry order first, then .exe, .cmd, .bat; a name with an extension is tried as it is.
        assert_eq!(find("tool", &[os(&a), os(&b)]), Some(a.join("tool.bat")));
        assert_eq!(find("tool", &[os(&b)]), Some(b.join("tool.exe")));
        assert_eq!(find("only", &[os(&c)]), Some(c.join("only.cmd")));
        assert_eq!(find("tool.bat", &[os(&b)]), Some(b.join("tool.bat")));
        assert_eq!(find("named.js", &[os(&c)]), Some(c.join("named.js")));
        assert_eq!(
            find("named", &[os(&c)]),
            None,
            "no other extension is tried"
        );
        // The working directory and the repository key, equal or under, in other spellings, are skipped.
        let skipped = [
            OsString::from(cwd.to_str().unwrap().to_ascii_uppercase()),
            OsString::from(format!(r"{}\", cwd_bin.display())),
            os(&repo),
            OsString::from(format!(r"\\?\{}", repo_bin.display())),
        ];
        assert_eq!(find("tool", &skipped), None);
        let with_b: Vec<_> = skipped.iter().cloned().chain([os(&b)]).collect();
        assert_eq!(find("tool", &with_b), Some(b.join("tool.exe")));
        // A relative entry is skipped although the name exists under it from this test's working directory.
        assert!(
            Path::new(r"src\lib.rs").is_file(),
            "the control file exists"
        );
        assert_eq!(find("lib.rs", &[OsString::from("src")]), None);
        // An entry with a .. component is skipped.
        assert_eq!(find("tool", &[os(&b.join(r"..\b"))]), None);
        // Trailing dots and spaces are read away by Windows: such a name resolves as written (the load refuses it, S1).
        for name in ["only.cmd.", "ONLY.BAT.."] {
            assert_eq!(find(name, &[os(&c)]), Some(c.join(name)), "{name}");
        }
        assert_eq!(
            resolve(r"C:\t\x.cmd ", None, None, None),
            Some(PathBuf::from(r"C:\t\x.cmd "))
        );
        // A directory is not taken; a link leaf is (no link check on a registered command).
        assert_eq!(find("folder.exe", &[os(&c)]), None);
        assert_eq!(find("linked.exe", &[os(&c)]), Some(c.join("linked.exe")));
        // Missing names, no PATH, no working directory, and names that are not bare.
        assert_eq!(find("absent", &[os(&a), os(&b), os(&c)]), None);
        let path = std::env::join_paths([os(&b)]).unwrap();
        assert_eq!(resolve("tool", None, Some(&cwd), None), None);
        assert_eq!(resolve("tool", Some(&path), None, None), None);
        for name in [r"..\tool", r"b\tool", "C:tool", "..", "."] {
            assert_eq!(
                resolve(name, Some(&path), Some(&root), None),
                None,
                "{name}"
            );
        }
    }

    /// S5: a .cmd or .bat path runs as %SystemRoot%\System32\cmd.exe with the fixed line, every part quoted; a path or
    /// argument holding a double quote, %, CR, LF or NUL is refused before anything is created, with zero resumes.
    #[test]
    fn cmd_shim_command_line() {
        let text = |mut line: Vec<u16>| {
            assert_eq!(line.pop(), Some(0));
            String::from_utf16(&line).unwrap()
        };
        let line = |path: &str, args: &[&str]| shim_line(OsStr::new(path), args).map(text);
        assert_eq!(
            line(r"C:\p q\x.cmd", &["a b", "", "&|<>^!"]).as_deref(),
            Some(r#"cmd.exe /d /v:off /s /c ""C:\p q\x.cmd" "a b" "" "&|<>^!"""#)
        );
        assert_eq!(
            line(r"C:\x.bat", &[]).as_deref(),
            Some(r#"cmd.exe /d /v:off /s /c ""C:\x.bat"""#)
        );
        for bad in ["\"", "%", "\r", "\n", "\0"] {
            assert_eq!(line(r"C:\x.cmd", &[&format!("a{bad}b")]), None, "{bad:?}");
            assert_eq!(line(&format!(r"C:\a{bad}\x.cmd"), &[]), None, "{bad:?}");
        }
        // The application is the Gateway's own cmd.exe; the extension compares case-insensitively.
        let spec = |exe: &'static str, root: Option<&'static str>| Spec {
            exe: Path::new(exe),
            args: &["a"],
            cwd: Path::new(r"C:\p"),
            system_root: root.map(OsStr::new),
            env: &[],
            kill_on_drop: true,
        };
        let (app, cmd) = invocation(&spec(r"C:\p\X.CMD", Some(r"C:\Windows"))).unwrap();
        assert_eq!(app, Path::new(r"C:\Windows\System32\cmd.exe"));
        assert_eq!(text(cmd), r#"cmd.exe /d /v:off /s /c ""C:\p\X.CMD" "a"""#);
        // Trailing dots and spaces, which Windows reads away, still make a .cmd or .bat path a shim.
        for exe in [r"C:\p\x.cmd.", r"C:\p\X.BAT..", r"C:\t\x.cmd "] {
            let (app, _) = invocation(&spec(exe, Some(r"C:\Windows"))).unwrap();
            assert_eq!(app, Path::new(r"C:\Windows\System32\cmd.exe"), "{exe}");
        }
        assert!(invocation(&spec(r"C:\p\x.bat", None)).is_none());
        assert!(invocation(&spec(r"C:\p\x.bat", Some("Windows"))).is_none());
        let (app, direct) = invocation(&spec(r"C:\p\x.exe", None)).unwrap();
        assert_eq!(app, Path::new(r"C:\p\x.exe"));
        assert_eq!(text(direct), r#""C:\p\x.exe" a"#);
        // A refused line creates nothing and resumes nothing.
        let slots = Mutex::default();
        let fake = Fake::new(Observe::Real);
        let root = private_root::PrivateRoot::new("shim-refused");
        let exe = root.join("x.cmd");
        let system_root = std::env::var_os("SystemRoot");
        let refused = Spec {
            exe: &exe,
            args: &["100%"],
            cwd: &root,
            system_root: system_root.as_deref(),
            env: &[],
            kill_on_drop: true,
        };
        let asked = AtomicBool::new(false);
        let outcome = start_with(&fake, &slots, SERVER, &refused, |_| {
            asked.store(true, Ordering::SeqCst);
            true
        });
        assert_eq!(outcome.err(), Some(Failure::Failed));
        assert!(!asked.load(Ordering::SeqCst));
        assert_eq!(
            (
                fake.wraps(),
                fake.resumes.load(Ordering::SeqCst),
                fake.terminates()
            ),
            (0, 0, 0)
        );
        assert!(all_empty(&slots));
    }

    /// The process IDs a Job lists (at most 8).
    fn job_members(job: &OwnedHandle) -> Vec<u32> {
        use windows::Win32::System::JobObjects::{
            JobObjectBasicProcessIdList, QueryInformationJobObject,
        };
        // The layout of JOBOBJECT_BASIC_PROCESS_ID_LIST with room for 8 IDs.
        #[repr(C)]
        struct List {
            assigned: u32,
            listed: u32,
            ids: [usize; 8],
        }
        let mut list = List {
            assigned: 0,
            listed: 0,
            ids: [0; 8],
        };
        // SAFETY: the Job handle is open; the buffer is a live local of the stated size and the documented layout.
        unsafe {
            QueryInformationJobObject(
                Some(HANDLE(job.as_raw_handle())),
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                size_of::<List>() as u32,
                None,
            )
        }
        .unwrap();
        let listed = (list.listed as usize).min(list.ids.len());
        list.ids[..listed].iter().map(|id| *id as u32).collect()
    }

    /// S5: a server's child is put in its own kill-on-close Job while suspended, after the Job check; closing that
    /// Job's one handle (the link's close) ends the child and its grandchild, with the child's pipes still open and no
    /// termination requested. Starts the fixed cmd probe, whose child is a second cmd reading the still-open stdin; both
    /// are observed signaled through their own process handles.
    #[test]
    fn a_link_close_ends_the_grandchild() {
        use windows::Win32::System::JobObjects::IsProcessInJob;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };
        use windows::core::BOOL;

        let slots = Mutex::default();
        let exe = cmd_exe();
        let root = std::env::var_os("SystemRoot");
        let inner = format!("{} /d /q", exe.display());
        let args = ["/d", "/q", "/s", "/c", inner.as_str()];
        let mut cleanup = Cleanup::new(&slots);
        let spec = Spec {
            exe: &exe,
            args: &args,
            cwd: exe.parent().unwrap(),
            system_root: root.as_deref(),
            env: &[],
            kill_on_drop: false,
        };
        let mut spawned = start_with(&Real, &slots, SERVER, &spec, |_| true).unwrap();
        cleanup.watch(&spawned.child);
        let job = spawned
            .child
            .job
            .take()
            .expect("a server child has its own Job");
        let until = Instant::now() + Duration::from_secs(10);
        let ids = loop {
            let ids = job_members(&job);
            if ids.len() >= 2 || Instant::now() >= until {
                break ids;
            }
            std::thread::sleep(POLL);
        };
        assert_eq!(ids.len(), 2, "the child and its grandchild are in the Job");
        let members: Vec<OwnedHandle> = ids
            .iter()
            .map(|id| {
                // SAFETY: a fresh handle with query and synchronize rights only, owned at once.
                let handle = unsafe {
                    OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        *id,
                    )
                }
                .unwrap();
                // SAFETY: the successful call returned a handle nothing else owns.
                unsafe { OwnedHandle::from_raw_handle(handle.0) }
            })
            .collect();
        for member in &members {
            let mut held = BOOL::default();
            // SAFETY: both handles are open for the call and held is a valid out pointer.
            unsafe {
                IsProcessInJob(
                    HANDLE(member.as_raw_handle()),
                    Some(HANDLE(job.as_raw_handle())),
                    &mut held,
                )
            }
            .unwrap();
            assert!(held.as_bool(), "the opened process is the Job's member");
            assert!(!signaled(
                member.as_raw_handle(),
                Duration::from_millis(100)
            ));
        }
        drop(job);
        for member in &members {
            assert!(
                signaled(member.as_raw_handle(), Duration::from_secs(5)),
                "closing the link's Job ended the process"
            );
        }
        assert!(signaled(spawned.child.raw_handle(), Duration::ZERO));
        drop(spawned);
    }
}

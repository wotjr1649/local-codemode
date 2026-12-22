//! The CPU time (kernel and user) of one thread: a script's own time (long-parallel-runs spec S8), which waiting and
//! a busy PC do not count.
#![allow(unsafe_code)] // Two kernel32 reads; the Worker takes no dependency for them.

use std::thread::JoinHandle;
use std::time::Duration;

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::time::Duration;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn GetThreadTimes(
            thread: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    /// `thread` is a handle that stays open for the call, or the pseudo-handle of the caller.
    pub fn of(thread: *mut c_void) -> Option<Duration> {
        let mut times = [FileTime::default(); 4];
        let [creation, exit, kernel, user] = &mut times;
        // SAFETY: the handle is valid (see above) and the four places are live and writable.
        if unsafe { GetThreadTimes(thread, creation, exit, kernel, user) } == 0 {
            return None;
        }
        let ticks = |t: &FileTime| u64::from(t.high) << 32 | u64::from(t.low);
        // FILETIME counts 100 ns.
        Some(Duration::from_nanos((ticks(kernel) + ticks(user)) * 100))
    }

    pub fn current() -> *mut c_void {
        // SAFETY: takes nothing and returns the constant pseudo-handle.
        unsafe { GetCurrentThread() }
    }
}

/// The calling thread's CPU time so far.
#[cfg(windows)]
pub fn mine() -> Duration {
    os::of(os::current()).unwrap_or_default()
}

/// The CPU time of `thread`; None when Windows cannot say.
#[cfg(windows)]
pub fn of(thread: &JoinHandle<()>) -> Option<Duration> {
    use std::os::windows::io::AsRawHandle;
    os::of(thread.as_raw_handle())
}

// The product runs on Windows only; elsewhere the engine's own limit counts wall time and nothing is watched.
#[cfg(not(windows))]
pub fn mine() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

#[cfg(not(windows))]
pub fn of(_: &JoinHandle<()>) -> Option<Duration> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn counts_the_work_of_a_thread_and_not_its_waiting() {
        let (tell, told) = mpsc::channel();
        let (stop, stopped) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let before = mine();
            thread::sleep(Duration::from_millis(300));
            let asleep = mine() - before;
            let start = Instant::now();
            while mine() - before < Duration::from_millis(100) && start.elapsed().as_secs() < 30 {
                std::hint::black_box(0);
            }
            tell.send((asleep, mine())).unwrap();
            let _ = stopped.recv();
        });
        let (asleep, worked) = told.recv().unwrap();
        assert!(asleep < Duration::from_millis(100), "{asleep:?}");
        assert!(worked >= Duration::from_millis(100), "{worked:?}");
        // Another thread reads the same time through the handle.
        assert!(of(&worker).unwrap() >= worked);
        drop(stop);
        worker.join().unwrap();
    }
}

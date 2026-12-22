//! Host 콘솔 제어 처리기(plan §2-26 a, spec §6). 모든 Host(conformance·doctor, 상승 여부 무관)가 진입 때 설치한다.
//! 처리기는 실행 상태(idle·starting·running·reaping)와 같은 잠금 아래 플래그를 세우고 신호 event를 알리기만 한다. 유일한
//! 예외로 running·reaping에서 받은 CTRL_CLOSE는 플래그보다 먼저 그 실행의 close 잠금을 동기로 쓴다. 프로세스는 처리기가
//! 아니라 주 스레드가 안전 지점(진행 중 실행 없음)에서만 고정 코드로 끝내므로 잠금 덧붙이기·실행 디렉터리 정리·
//! deny-list.txt 쓰기 도중에 끝나지 않는다.
#![allow(unsafe_code)]

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::null;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use codemode_protocol::{Cleanup, RunId};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

use super::check;
use crate::Phase;

/// 신호 뒤 Host의 고정 종료 코드(STATUS_CONTROL_C_EXIT).
pub const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;
/// CTRL_CLOSE가 쓰는 별도 실행 잠금 접두사(`<root>/runs/cleanup-uncertain.close-<RUN_ID>`). 주 잠금 이름으로 시작하므로
/// 남아 있는 동안 모든 실행을 막는다. Host는 Verified 뒤에만 자기 것을 지운다.
pub const CLOSE_PREFIX: &str = "cleanup-uncertain.close-";
/// 처리하는 세 신호. 그 밖(로그오프·종료)은 다음 처리기·기본 동작에 넘긴다.
const HANDLED: [u32; 3] = [CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT];
/// reparse point 자체를 연다(따라가지 않는다).
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// 처리기와 주 스레드가 같은 잠금 아래 보는 상태.
#[derive(Debug)]
struct State {
    /// 진행 중 실행(run ID, 상태). 비어 있으면 idle이다.
    runs: Vec<(String, Phase)>,
    /// 처음 받은 신호.
    signal: Option<u32>,
    /// CTRL_CLOSE를 받았다(처음 신호가 아니어도).
    close_seen: bool,
    /// CTRL_CLOSE로 쓴 close 잠금(run ID, 썼음).
    close: Vec<(String, bool)>,
    /// 주 스레드가 안전 지점에서 끝내기로 했다. CTRL_CLOSE 처리기는 이때까지 막힌다.
    exiting: bool,
    /// Relay-stop flag (m2-run-code spec R10): refuses Starting and Running like a signal, but never exits the process.
    relay_stop: bool,
    /// The core's run lock covers every phase, so CTRL_CLOSE writes no close latch: a left one would block with no
    /// process alive.
    run_lock: bool,
}

impl State {
    const fn new() -> Self {
        Self {
            runs: Vec::new(),
            signal: None,
            close_seen: false,
            close: Vec::new(),
            exiting: false,
            relay_stop: false,
            run_lock: false,
        }
    }

    /// 처리기: 플래그만 세운다. running·reaping의 CTRL_CLOSE는 플래그보다 먼저 close 잠금을 쓴다. 참이면 처리기가 막힌다.
    fn signal(&mut self, kind: u32, write_close: &mut impl FnMut(&str) -> io::Result<()>) -> bool {
        if kind == CTRL_CLOSE_EVENT && !self.run_lock {
            self.close_seen = true;
            for (run, phase) in &self.runs {
                if *phase != Phase::Starting && !self.close.iter().any(|(r, _)| r == run) {
                    let written = write_close(run).is_ok();
                    self.close.push((run.clone(), written));
                }
            }
        }
        self.signal.get_or_insert(kind);
        kind == CTRL_CLOSE_EVENT
    }

    /// 상태 전이. starting·running은 신호가 이미 있으면 들어가지 않고 거짓이다(새 Worker 없음·payload 전 중단). 같은
    /// 잠금 아래라 전이 직전 신호는 여기서, 직후 신호는 그 상태의 처리로 갈린다. reaping은 늘 들어간다(회수 계속).
    fn enter(&mut self, run: &str, phase: Phase) -> bool {
        if phase != Phase::Reaping && (self.signal.is_some() || self.relay_stop) {
            return false;
        }
        match self.runs.iter_mut().find(|(r, _)| r == run) {
            Some(entry) => entry.1 = phase,
            None => self.runs.push((run.to_owned(), phase)),
        }
        true
    }

    /// plan §2-26 a: starting에서 받은 CTRL_CLOSE는 그때 close 잠금을 쓰지 않으므로, 그 실행이 reaping에 들어갈 때 아직
    /// 없으면 자리를 잡는다(쓰기 전 표시 false). 참이면 호출자가 상태 잠금 밖에서 쓴다. 자리가 있으면 처리기는 다시 쓰지 않는다.
    fn reserve_close(&mut self, run: &str) -> bool {
        let pending = self.close_seen
            && self.runs.iter().any(|(r, _)| r == run)
            && !self.close.iter().any(|(r, _)| r == run);
        if pending {
            self.close.push((run.to_owned(), false));
        }
        pending
    }

    fn close_written(&mut self, run: &str, written: bool) {
        if let Some(entry) = self.close.iter_mut().find(|(r, _)| r == run) {
            entry.1 = written;
        }
    }

    /// 회수 판정을 마친 실행을 뺀다. close 잠금을 쓰지 못했으면 Failed(CleanupFailed)이고, 썼으면 Verified일 때만
    /// 지울 이름을 돌려준다(그 밖에는 남아 막는다).
    fn reaped(&mut self, run: &str, cleanup: Cleanup) -> (Cleanup, Option<String>) {
        self.runs.retain(|(r, _)| r != run);
        let Some(i) = self.close.iter().position(|(r, _)| r == run) else {
            return (cleanup, None);
        };
        match (self.close.remove(i).1, cleanup) {
            (false, _) => (Cleanup::Failed, None),
            (true, Cleanup::Verified) => (cleanup, Some(close_name(run))),
            (true, _) => (cleanup, None),
        }
    }

    /// 안전 지점: 신호가 있고 진행 중 실행이 없다.
    fn idle_exit(&self) -> bool {
        self.signal.is_some() && self.runs.is_empty()
    }
}

struct Control {
    state: Mutex<State>,
    exit: Condvar,
}

impl Control {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State::new()),
            exit: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 처리기 본체. 세 신호 밖이면 거짓이다. CTRL_C·CTRL_BREAK는 플래그와 event만 세우고 바로 참이다. CTRL_CLOSE는
    /// 처리기가 돌아오면 프로세스가 끝나므로 주 스레드가 안전 지점에서 끝내기로 할 때까지(회수 끝 뒤) 막힌다.
    fn on_signal(
        &self,
        kind: u32,
        mut write_close: impl FnMut(&str) -> io::Result<()>,
        notify: impl FnOnce(),
    ) -> bool {
        if !HANDLED.contains(&kind) {
            return false;
        }
        let mut state = self.lock();
        let block = state.signal(kind, &mut write_close);
        notify();
        while block && !state.exiting {
            state = self.exit.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        true
    }

    /// 상태 전이. reaping에 들어갈 때 CTRL_CLOSE가 와 있고 그 실행의 close 잠금이 아직 없으면(starting 중 신호) 상태
    /// 잠금 밖에서 쓴다. 쓰지 못하면 회수는 Failed(CleanupFailed)다.
    fn enter(
        &self,
        run: &str,
        phase: Phase,
        write_close: impl FnOnce(&str) -> io::Result<()>,
    ) -> bool {
        let (entered, reserved) = {
            let mut state = self.lock();
            let entered = state.enter(run, phase);
            (entered, phase == Phase::Reaping && state.reserve_close(run))
        };
        if reserved {
            let written = write_close(run).is_ok();
            self.lock().close_written(run, written);
        }
        entered
    }

    fn cover_close(&self) {
        self.lock().run_lock = true;
    }

    /// Sets the relay-stop flag and wakes blocked waits, under the same lock as the console signal.
    fn request_cancel(&self, notify: impl FnOnce()) {
        let mut state = self.lock();
        state.relay_stop = true;
        notify();
    }

    fn stop_requested(&self) -> bool {
        let state = self.lock();
        state.signal.is_some() || state.relay_stop
    }

    /// 주 스레드 안전 지점. 끝내야 하면 막힌 처리기를 풀고 참이다.
    fn exit_now(&self) -> bool {
        let mut state = self.lock();
        if !state.idle_exit() {
            return false;
        }
        state.exiting = true;
        self.exit.notify_all();
        true
    }
}

static CONTROL: Control = Control::new();
/// 신호 event(수동 리셋). 정지 순서·감독 대기가 함께 기다린다.
static EVENT: OnceLock<OwnedHandle> = OnceLock::new();
/// close 잠금을 쓰는 `<root>/runs`. 설치 때 정하지 못하면 close 잠금 쓰기가 실패한다(CleanupFailed).
static RUNS: OnceLock<PathBuf> = OnceLock::new();

/// 처리기를 설치한다. Host 진입(강등 확인 뒤)에서 한 번 부른다.
pub fn install() -> io::Result<()> {
    // SAFETY: 이름 없는 수동 리셋 event를 만든다. 실패하면 null이다.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 성공한 호출이 돌려준 핸들의 유일한 소유자가 된다.
    let _ = EVENT.set(unsafe { OwnedHandle::from_raw_handle(event) });
    if let Ok(root) = super::state_root() {
        let _ = RUNS.set(root.join("runs"));
    }
    // SAFETY: 프로세스 수명 동안 유효한 함수 포인터를 등록한다.
    check(unsafe { SetConsoleCtrlHandler(Some(handler), 1) })
}

/// # Safety
/// 콘솔 제어 처리기로만 불린다.
unsafe extern "system" fn handler(kind: u32) -> windows_sys::core::BOOL {
    i32::from(CONTROL.on_signal(kind, write_close, set_event))
}

fn set_event() {
    if let Some(event) = EVENT.get() {
        // SAFETY: 프로세스 수명 동안 닫지 않는 event 핸들이다.
        unsafe { SetEvent(event.as_raw_handle()) };
    }
}

fn close_name(run: &str) -> String {
    format!("{CLOSE_PREFIX}{run}")
}

/// close 잠금을 동기로 쓴다(reparse를 따라가지 않는 보통 파일, run ID·순위·시각 한 줄).
fn write_close(run: &str) -> io::Result<()> {
    let dir = RUNS
        .get()
        .ok_or_else(|| io::Error::other("runs directory unknown"))?;
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.join(close_name(run)))?;
    let meta = file.metadata()?;
    if meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("close latch is not a plain file"));
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    file.write_all(format!("{run}\tUnknown\t{secs}\n").as_bytes())?;
    file.sync_all()
}

/// 상태 전이(Backend 훅). 거짓이면 신호가 이미 있어 들어가지 않았다.
pub fn enter(run: &RunId, phase: Phase) -> bool {
    CONTROL.enter(run.as_str(), phase, write_close)
}

/// The relay core's run lock stands for the close latch from here on. `run-code` and conformance never call this.
pub fn run_lock_covers_close() {
    CONTROL.cover_close();
}

/// A console signal arrived. Console only: a relay stop request does not count.
pub fn signalled() -> bool {
    CONTROL.lock().signal.is_some()
}

/// m2-run-code spec R10: the relay core asks the run to stop after recording its typed cause. New Workers and Start are
/// refused as after a console signal and blocked waits wake, while `signalled` and `exit_if_signalled` stay
/// console-only.
pub fn request_cancel() {
    CONTROL.request_cancel(set_event);
}

/// A console signal or a relay stop request is present; supervision and bridged reads wake on either.
pub fn stop_requested() -> bool {
    CONTROL.stop_requested()
}

/// 회수 판정 뒤(Backend 훅). close 잠금은 상태 잠금을 놓은 뒤에 지운다. 지우지 못하면 남아 막는다(fail-closed).
pub fn reaped(run: &RunId, cleanup: Cleanup) -> Cleanup {
    let (cleanup, remove) = CONTROL.lock().reaped(run.as_str(), cleanup);
    if let (Some(name), Some(dir)) = (remove, RUNS.get()) {
        let _ = std::fs::remove_file(dir.join(name));
    }
    cleanup
}

/// 주 스레드 안전 지점: 신호가 있고 진행 중 실행이 없으면 고정 코드로 끝낸다.
pub fn exit_if_signalled() {
    if CONTROL.exit_now() {
        std::process::exit(STATUS_CONTROL_C_EXIT as i32);
    }
}

/// 정지 순서·감독 대기: handle과 신호 event를 함께 기다린다. 신호에 깨면 회수를 계속하도록 남은 시간 동안 handle만 다시
/// 기다린다. timeout 안에 handle이 신호를 냈는지 돌려준다.
pub fn wait(handle: HANDLE, timeout: Duration) -> io::Result<bool> {
    let signal = EVENT.get().map(|e| e.as_raw_handle());
    wait_with(handle, signal, timeout).map(|(done, _)| done)
}

/// 감독용: 신호 event의 핸들(설치 전이면 None).
pub fn event() -> Option<HANDLE> {
    EVENT.get().map(|e| e.as_raw_handle())
}

/// (handle 신호, 신호 event에 깼음).
fn wait_with(
    handle: HANDLE,
    signal: Option<HANDLE>,
    timeout: Duration,
) -> io::Result<(bool, bool)> {
    let started = Instant::now();
    let ms = |d: Duration| d.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    let mut woke = false;
    if let Some(signal) = signal {
        let handles = [handle, signal];
        // SAFETY: 살아 있는 핸들 2개의 지역 배열을 유한 시간 기다린다.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms(timeout)) } {
            WAIT_OBJECT_0 => return Ok((true, false)),
            WAIT_TIMEOUT => return Ok((false, false)),
            r if r == WAIT_OBJECT_0 + 1 => woke = true,
            _ => return Err(io::Error::last_os_error()),
        }
    }
    let left = timeout.saturating_sub(started.elapsed());
    // SAFETY: 유효 핸들을 유한 시간 기다린다.
    match unsafe { WaitForSingleObject(handle, ms(left)) } {
        WAIT_OBJECT_0 => Ok((true, woke)),
        WAIT_TIMEOUT => Ok((false, woke)),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;

    /// 대기 가능한 수동 리셋 event(프로세스 핸들 대신 쓴다).
    pub(crate) struct Event(OwnedHandle);

    impl Event {
        pub(crate) fn new() -> Self {
            // SAFETY: 이름 없는 수동 리셋 event를 만든다.
            let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
            assert!(!raw.is_null());
            // SAFETY: 성공한 호출이 돌려준 핸들의 유일한 소유자가 된다.
            Self(unsafe { OwnedHandle::from_raw_handle(raw) })
        }
        pub(crate) fn raw(&self) -> HANDLE {
            self.0.as_raw_handle()
        }
        pub(crate) fn set(&self) {
            // SAFETY: 살아 있는 event 핸들이다.
            assert_ne!(unsafe { SetEvent(self.raw()) }, 0);
        }
    }

    const RUN: &str = "0123456789abcdef0123456789abcdef";

    fn no_write(_: &str) -> io::Result<()> {
        panic!("only CTRL_CLOSE in running or reaping writes a close latch")
    }

    /// plan §2-26 a: 처리기는 세 신호만 받고, 고정 종료 코드와 close 잠금 이름은 계약 값이다.
    #[test]
    fn handler_covers_three_signals_and_fixed_values() {
        assert_eq!(HANDLED, [CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT]);
        let control = Control::new();
        // 로그오프(5)·종료(6)는 다음 처리기로 넘긴다.
        for other in [5, 6] {
            assert!(!control.on_signal(other, no_write, || panic!("no event")));
        }
        assert!(!control.lock().idle_exit());
        assert_eq!(STATUS_CONTROL_C_EXIT, 0xC000_013A);
        assert_eq!(close_name(RUN), format!("cleanup-uncertain.close-{RUN}"));
        let _: unsafe extern "system" fn(u32) -> windows_sys::core::BOOL = handler;
    }

    /// CTRL_C·CTRL_BREAK는 어느 상태에서든 잠금 아래 플래그와 event만 세우고 바로 TRUE다. 처리기는 프로세스를 끝내지
    /// 않으며(잠금 덧붙이기·실행 디렉터리 정리·deny-list.txt 쓰기 중이어도), 진행 중 실행이 있는 동안 안전 지점도 아니다.
    #[test]
    fn ctrl_c_and_break_only_set_the_flag_and_return_at_once() {
        for kind in [CTRL_C_EVENT, CTRL_BREAK_EVENT] {
            for phase in [
                None,
                Some(Phase::Starting),
                Some(Phase::Running),
                Some(Phase::Reaping),
            ] {
                let control = Control::new();
                if let Some(phase) = phase {
                    assert!(control.lock().enter(RUN, phase));
                }
                let notified = AtomicUsize::new(0);
                let notify = || {
                    // 알림은 상태 잠금 아래에서 한다.
                    assert!(control.state.try_lock().is_err());
                    notified.fetch_add(1, Ordering::SeqCst);
                };
                assert!(control.on_signal(kind, no_write, notify));
                assert_eq!(notified.load(Ordering::SeqCst), 1);
                let state = control.lock();
                assert_eq!(state.signal, Some(kind));
                assert!(state.close.is_empty());
                assert_eq!(state.idle_exit(), phase.is_none(), "{phase:?}");
            }
        }
    }

    /// 상태별 처리와 경쟁: idle은 끝냄, 신호 뒤 starting(새 Worker)·running(payload) 전이는 거부, 전이 뒤 신호는 그 상태
    /// 처리(running은 supervisor가 user Cancel로 넘김), reaping은 늘 계속하고 회수가 끝난 뒤에야 안전 지점이다.
    #[test]
    fn phases_decide_what_the_main_thread_does() {
        let control = Control::new();
        // 전이 직전 신호: 새 Worker를 만들지 않는다.
        control.on_signal(CTRL_C_EVENT, no_write, || {});
        assert!(!control.lock().enter(RUN, Phase::Starting));
        assert!(control.exit_now());
        // 전이 직후 신호: starting은 payload 전에 멈춘다.
        let control = Control::new();
        assert!(control.lock().enter(RUN, Phase::Starting));
        control.on_signal(CTRL_C_EVENT, no_write, || {});
        assert!(!control.lock().enter(RUN, Phase::Running));
        assert!(!control.exit_now());
        // running 뒤 신호: 상태는 그대로이고 주 스레드는 신호를 보고 Cancel로 넘긴다.
        let control = Control::new();
        assert!(control.lock().enter(RUN, Phase::Starting));
        assert!(control.lock().enter(RUN, Phase::Running));
        control.on_signal(CTRL_BREAK_EVENT, no_write, || {});
        assert!(control.lock().signal.is_some());
        assert!(!control.exit_now());
        // reaping은 신호 뒤에도 들어가고, 회수가 끝나야 고정 코드로 끝낸다.
        assert!(control.lock().enter(RUN, Phase::Reaping));
        assert!(!control.exit_now());
        assert_eq!(
            control.lock().reaped(RUN, Cleanup::Unknown),
            (Cleanup::Unknown, None)
        );
        assert!(control.exit_now());
    }

    /// CTRL_CLOSE: running·reaping이면 처리기 스레드가 상태 잠금을 쥔 채 close 잠금을 먼저 쓰고, 주 스레드가 회수를 끝내
    /// 안전 지점에 올 때까지 돌아오지 않는다. close 잠금은 Verified 뒤에만 지우고, 쓰지 못했으면 CleanupFailed(Failed)다.
    #[test]
    fn ctrl_close_writes_the_close_latch_first_and_blocks_until_the_reap_ends() {
        for (phase, cleanup, write_ok) in [
            (Phase::Running, Cleanup::Verified, true),
            (Phase::Reaping, Cleanup::Unknown, true),
            (Phase::Running, Cleanup::Verified, false),
        ] {
            let control = Control::new();
            assert!(control.lock().enter(RUN, phase));
            let written = Mutex::new(Vec::new());
            let (tx, rx) = mpsc::channel();
            thread::scope(|s| {
                s.spawn(|| {
                    let write = |run: &str| {
                        // 상태 잠금을 놓기 전에 쓴다.
                        assert!(control.state.try_lock().is_err());
                        written.lock().unwrap().push(run.to_owned());
                        if write_ok {
                            Ok(())
                        } else {
                            Err(io::ErrorKind::PermissionDenied.into())
                        }
                    };
                    tx.send(control.on_signal(CTRL_CLOSE_EVENT, write, || {}))
                        .unwrap();
                });
                // 회수가 끝나기 전에는 돌아오지 않는다.
                assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
                assert_eq!(*written.lock().unwrap(), [RUN]);
                assert!(control.lock().enter(RUN, Phase::Reaping));
                assert!(!control.exit_now());
                let (got, remove) = control.lock().reaped(RUN, cleanup);
                match (write_ok, cleanup) {
                    (false, _) => assert_eq!((got, remove), (Cleanup::Failed, None)),
                    (true, Cleanup::Verified) => {
                        assert_eq!((got, remove), (Cleanup::Verified, Some(close_name(RUN))));
                    }
                    (true, _) => assert_eq!((got, remove), (cleanup, None)),
                }
                assert!(control.exit_now());
                assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
            });
        }
        // idle·starting의 CTRL_CLOSE는 close 잠금을 쓰지 않는다.
        for phase in [None, Some(Phase::Starting)] {
            let control = Control::new();
            if let Some(phase) = phase {
                control.lock().enter(RUN, phase);
            }
            let mut state = control.lock();
            assert!(state.signal(CTRL_CLOSE_EVENT, &mut no_write));
            assert!(state.close.is_empty());
        }
    }

    /// plan §2-26 a: starting(Worker 생성 뒤) 중 받은 CTRL_CLOSE는 그때 쓰지 않고, 주 스레드가 reaping에 들어갈 때 상태
    /// 잠금 밖에서 close 잠금을 쓴다. Verified 뒤에만 지우고 쓰기 실패는 Failed다. CTRL_C·이미 쓴 잠금은 다시 쓰지 않는다.
    #[test]
    fn ctrl_close_during_starting_writes_the_close_latch_on_entering_reaping() {
        for (write_ok, cleanup, expected) in [
            (
                true,
                Cleanup::Verified,
                (Cleanup::Verified, Some(close_name(RUN))),
            ),
            (true, Cleanup::Unknown, (Cleanup::Unknown, None)),
            (false, Cleanup::Verified, (Cleanup::Failed, None)),
        ] {
            let control = Control::new();
            assert!(control.lock().enter(RUN, Phase::Starting));
            assert!(control.lock().signal(CTRL_CLOSE_EVENT, &mut no_write));
            let mut writes = 0;
            assert!(control.enter(RUN, Phase::Reaping, |run| {
                // 상태 잠금 밖에서 쓴다.
                assert!(control.state.try_lock().is_ok());
                assert_eq!(run, RUN);
                writes += 1;
                if write_ok {
                    Ok(())
                } else {
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            }));
            assert_eq!(writes, 1);
            // 자리가 잡혔으므로 처리기가 다시 받아도 쓰지 않는다.
            assert!(control.lock().signal(CTRL_CLOSE_EVENT, &mut no_write));
            assert_eq!(control.lock().reaped(RUN, cleanup), expected);
        }
        // starting 중 CTRL_C 뒤 CTRL_CLOSE: 처음 신호가 아니어도 reaping 진입 때 쓴다.
        let control = Control::new();
        assert!(control.lock().enter(RUN, Phase::Starting));
        assert!(!control.lock().signal(CTRL_C_EVENT, &mut no_write));
        assert!(control.lock().signal(CTRL_CLOSE_EVENT, &mut no_write));
        let mut writes = 0;
        assert!(control.enter(RUN, Phase::Reaping, |_| {
            writes += 1;
            Ok(())
        }));
        assert_eq!(writes, 1);
        assert_eq!(
            control.lock().reaped(RUN, Cleanup::Verified),
            (Cleanup::Verified, Some(close_name(RUN)))
        );
        // CTRL_C, 또는 running에서 처리기가 이미 쓴 잠금은 reaping 진입 때 다시 쓰지 않는다.
        let control = Control::new();
        assert!(control.lock().enter(RUN, Phase::Starting));
        control.lock().signal(CTRL_C_EVENT, &mut no_write);
        assert!(control.enter(RUN, Phase::Reaping, no_write));
        let control = Control::new();
        assert!(control.lock().enter(RUN, Phase::Running));
        control
            .lock()
            .signal(CTRL_CLOSE_EVENT, &mut |_: &str| -> io::Result<()> {
                Ok(())
            });
        assert!(control.enter(RUN, Phase::Reaping, no_write));
        assert_eq!(
            control.lock().reaped(RUN, Cleanup::Verified),
            (Cleanup::Verified, Some(close_name(RUN)))
        );
    }

    /// long-parallel-runs S9: under a run lock CTRL_CLOSE writes no close latch in any phase, so none can be left
    /// behind, and the reap keeps its own verdict.
    #[test]
    fn ctrl_close_under_a_run_lock_writes_no_close_latch() {
        for phase in [Phase::Starting, Phase::Running, Phase::Reaping] {
            let control = Control::new();
            control.cover_close();
            assert!(control.lock().enter(RUN, phase));
            // The handler still blocks until the reap ends.
            assert!(control.lock().signal(CTRL_CLOSE_EVENT, &mut no_write));
            assert!(control.enter(RUN, Phase::Reaping, no_write));
            assert_eq!(
                control.lock().reaped(RUN, Cleanup::Unknown),
                (Cleanup::Unknown, None),
                "{phase:?}"
            );
            assert!(control.exit_now());
        }
    }

    /// m2-run-code spec R10: a relay stop request refuses Starting and Running exactly like a console signal and wakes
    /// waits, but leaves the console paths alone: it is not a signal and never makes an exit point.
    #[test]
    fn relay_stop_refuses_new_phases_but_stays_off_the_console_paths() {
        for phase in [Phase::Starting, Phase::Running] {
            let control = Control::new();
            let mut notified = 0;
            control.request_cancel(|| notified += 1);
            assert_eq!(notified, 1);
            assert!(control.stop_requested());
            assert!(!control.lock().enter(RUN, phase), "{phase:?}");
            assert!(control.lock().signal.is_none());
            assert!(!control.exit_now(), "no console exit without a signal");
            assert!(control.lock().enter(RUN, Phase::Reaping));
        }
        // Already running: the flag does not change the phase; the supervisor sees it and stops the run.
        let control = Control::new();
        assert!(control.lock().enter(RUN, Phase::Running));
        assert!(!control.stop_requested());
        control.request_cancel(|| {});
        assert!(control.stop_requested());
        assert!(!control.exit_now());
        // A console signal still exits at the safe point as before.
        let control = Control::new();
        control.request_cancel(|| {});
        control.on_signal(CTRL_C_EVENT, no_write, || {});
        assert!(control.exit_now());
    }

    /// 정지 순서 대기는 신호 event에 깨고, 회수를 계속하도록 남은 시간 동안 대상만 다시 기다린다.
    #[test]
    fn stop_order_waits_wake_on_the_signal_event() {
        let (target, signal) = (Event::new(), Event::new());
        signal.set();
        let started = Instant::now();
        let got = wait_with(target.raw(), Some(signal.raw()), Duration::from_millis(150)).unwrap();
        assert_eq!(got, (false, true));
        assert!(started.elapsed() >= Duration::from_millis(100));
        target.set();
        assert_eq!(
            wait_with(target.raw(), Some(signal.raw()), Duration::from_millis(150)).unwrap(),
            (true, false)
        );
        assert_eq!(
            wait_with(target.raw(), None, Duration::ZERO).unwrap(),
            (true, false)
        );
    }
}

//! 지속 회수 잠금(spec §9, plan §2-22 a). 회수가 Verified가 아닌 실행은 `<root>/runs/cleanup-uncertain`에 run ID·판정
//! 순위·시각 한 줄만 덧붙인다(덮어쓰지 않음, 경로·SID 없음). `cleanup-uncertain*` 이름이 하나라도 있으면(파일·디렉터리·
//! reparse·읽지 못함 모두) 모든 실행·conformance 호출은 Worker 생성 전 `CleanupFailed`로 거부하고 doctor가 보고한다.
//! 지우는 것은 소유자뿐이고 우회 플래그는 없다. 이름 붙은 예외는 둘이다: lifecycle-fault controller는 자기 표본 잠금만
//! 지우고, Host는 CTRL_CLOSE로 쓴 자기 실행의 `cleanup-uncertain.close-<RUN_ID>`를 Verified 뒤에만 지운다(plan §2-26 a,
//! sandbox `windows::control`).

use codemode_protocol::RunId;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 주 잠금 이름. 다른 잠금은 모두 이 이름으로 시작한다.
pub const LATCH: &str = "cleanup-uncertain";
/// lifecycle-fault 표본 잠금 접두사. 뒤에 RUN_ID나 `ctl-<표본 번호>`가 온다.
pub const SAMPLE_PREFIX: &str = "cleanup-uncertain.lf-";

/// The relay core's run lock (m2-run-code spec R10): `cleanup-uncertain.relay-<RUN_ID>`, written before spawn and
/// deleted only by its own core after a verified cleanup, otherwise only by the owner.
pub const RELAY_PREFIX: &str = "cleanup-uncertain.relay-";

/// The second file of a run lock, `processes.<RUN_ID>`: one line per process the core created. Its name is not a lock
/// name, so an older version ignores it and reads the lock as before.
pub const PROCESSES_PREFIX: &str = "processes.";

/// How long a start looks again while a recorded process of an ended core still runs.
pub const RUNNING_WAIT: Duration = Duration::from_secs(5);

/// The image names of the processes a run records; another name under a recorded process ID is a reused ID.
const OWN_IMAGES: [&str; 2] = ["codemode.exe", "codemode-worker.exe"];

/// reparse point 자체를 연다(따라가지 않는다).
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// 잠금 저장소. 실제는 `<root>/runs` 디렉터리([`Dir`]), C-12는 메모리 안 가짜다.
pub trait Store {
    /// 디렉터리 안의 모든 이름. 읽지 못하면 오류다.
    fn names(&self) -> io::Result<Vec<String>>;
    /// name 파일 끝에 text를 덧붙인다. 없으면 만들고, 디렉터리·reparse면 쓰지 않고 오류다.
    fn append(&mut self, name: &str, text: &str) -> io::Result<()>;
    fn read(&self, name: &str) -> io::Result<String>;
    fn remove(&mut self, name: &str) -> io::Result<()>;
}

/// 잠금 이름인가(대소문자 무시, Windows 이름 규칙).
pub fn is_latch(name: &str) -> bool {
    name.get(..LATCH.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(LATCH))
}

/// 거부 사유가 되는 잠금 이름들. 없으면 None이다. 목록을 읽지 못하면 있는 것으로 보고 그 사유를 담는다.
pub fn latched(store: &impl Store) -> Option<Vec<String>> {
    match store.names() {
        Ok(names) => {
            let found: Vec<String> = names.into_iter().filter(|n| is_latch(n)).collect();
            (!found.is_empty()).then_some(found)
        }
        Err(e) => Some(vec![format!("unreadable:{:?}", e.kind())]),
    }
}

/// The lock names in `<root>\runs` now (plan §2-22 a): every `cleanup-uncertain*` name blocks. An unresolved location counts
/// as a lock present. Conformance uses this rule; the relay and `run-code` admission uses [`admission`] (K7).
pub fn current() -> Option<Vec<String>> {
    Dir::runs().map_or_else(
        |e| Some(vec![format!("unreadable:{:?}", e.kind())]),
        |dir| latched(&dir),
    )
}

/// The relay lock names are `cleanup-uncertain.relay-<RUN_ID>`; the part after the prefix, any case of the prefix.
fn relay_run_id(name: &str) -> Option<&str> {
    let (prefix, rest) = (
        name.get(..RELAY_PREFIX.len())?,
        name.get(RELAY_PREFIX.len()..)?,
    );
    prefix.eq_ignore_ascii_case(RELAY_PREFIX).then_some(rest)
}

/// The judgement over the lock names (K7, K8; long-parallel-runs S9).
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Admission {
    pub blocking: Vec<String>,
    /// Locks of an ended core with a recorded process that still runs: they block, and a start looks again.
    pub running: Vec<String>,
    /// Locks of an older version to remove: the core has ended and the run directory is absent.
    pub release: Vec<String>,
    /// Locks whose core and every recorded process have ended: clean the run, then remove the lock and its second file.
    pub ended: Vec<String>,
}

/// Admission over the lock names. No new run while a process of an ended core's run may live: every
/// `cleanup-uncertain*` name blocks except a relay run lock whose core is live (it supervises its Worker), one whose
/// core and recorded processes have ended, and one without the second file whose core has ended and whose run directory
/// is absent (`dir_exists(run_id)` is `Ok(false)`). An unproven identity and an unreadable store block. Reading never
/// deletes anything.
pub fn admission(
    store: &impl Store,
    lookup: impl Fn(u32) -> io::Result<Option<u64>>,
    dir_exists: impl Fn(&str) -> io::Result<bool>,
) -> Admission {
    let mut out = Admission::default();
    for name in latched(store).unwrap_or_default() {
        let Some(run_id) = relay_run_id(&name) else {
            out.blocking.push(name);
            continue;
        };
        // Another session judges the same locks at once: one that is gone by now was removed, not left.
        let text = match store.read(&name) {
            Ok(text) => text,
            Err(_) if gone(store, &name) => continue,
            Err(_) => {
                out.blocking.push(name);
                continue;
            }
        };
        match relay_owner_state(run_id, &text, &lookup) {
            OwnerState::Live => {}
            OwnerState::Unproven => out.blocking.push(name),
            OwnerState::Ended => match store.read(&processes_name(run_id)) {
                Ok(records) => match recorded_state(&records, &lookup) {
                    OwnerState::Ended => out.ended.push(name),
                    OwnerState::Live => out.running.push(name),
                    OwnerState::Unproven => out.blocking.push(name),
                },
                Err(_) if gone(store, &name) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        && matches!(dir_exists(run_id), Ok(false)) =>
                {
                    out.release.push(name);
                }
                Err(_) => out.blocking.push(name),
            },
        }
    }
    out
}

fn gone(store: &impl Store, name: &str) -> bool {
    store
        .names()
        .is_ok_and(|names| !names.iter().any(|n| n == name))
}

/// The state of the recorded processes: Live when one still runs, Unproven when the file or a lookup cannot be read.
/// An unfinished last line only means that the process was not recorded, so nothing was sent to it.
fn recorded_state(text: &str, lookup: impl Fn(u32) -> io::Result<Option<u64>>) -> OwnerState {
    let mut state = OwnerState::Ended;
    for line in text
        .split_inclusive('\n')
        .filter_map(|l| l.strip_suffix('\n'))
    {
        let fields: Vec<&str> = line.split('\t').collect();
        let ["launcher" | "worker", pid, created] = fields.as_slice() else {
            return OwnerState::Unproven;
        };
        let (Ok(pid), Ok(created)) = (pid.parse::<u32>(), created.parse::<u64>()) else {
            return OwnerState::Unproven;
        };
        match lookup(pid) {
            Ok(Some(running)) if running == created => state = OwnerState::Live,
            Ok(_) => {}
            Err(_) => return OwnerState::Unproven,
        }
    }
    state
}

/// Why a start is refused.
#[derive(Debug, Eq, PartialEq)]
pub enum Refusal {
    Latched(Vec<String>),
    /// Only processes of ended cores are in the way; the next start looks again.
    StillRunning(Vec<String>),
}

impl Refusal {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Latched(_) => "cleanup latch present",
            Self::StillRunning(_) => "a process of an earlier run still runs",
        }
    }
}

/// The judgement of a Worker start and of each Start (K7, S9): the orphan cleanup runs once, then admission over the
/// store; the run of an ended lock is cleaned by `clean_ended` and the lock removed, then its second file. While only
/// recorded processes are in the way it looks again until `wait` has passed or a stop is requested. A failed cleanup
/// releases no lock of an older version: its directories are then not examinable. A lock whose removal fails stays and
/// blocks until the next start. None when nothing blocks.
pub fn admit_after_cleanup<S: Store>(
    store: &mut S,
    cleanup: impl FnOnce() -> io::Result<Vec<String>>,
    lookup: impl Fn(u32) -> io::Result<Option<u64>>,
    dir_exists: impl Fn(&str) -> io::Result<bool>,
    clean_ended: impl Fn(&str),
    wait: Duration,
    stopped: impl Fn() -> bool,
) -> Option<Refusal> {
    let cleaned = cleanup().is_ok();
    let exists = |run_id: &str| {
        if cleaned {
            dir_exists(run_id)
        } else {
            Err(io::Error::other("run directories not examinable"))
        }
    };
    let started = Instant::now();
    loop {
        let Admission {
            mut blocking,
            running,
            release,
            ended,
        } = admission(&*store, &lookup, exists);
        for name in ended {
            let Some(run_id) = relay_run_id(&name) else {
                continue;
            };
            clean_ended(run_id);
            if remove_lock(store, &name) {
                // A left second file blocks nothing.
                let _ = store.remove(&processes_name(run_id));
            } else {
                blocking.push(name);
            }
        }
        for name in release {
            if !remove_lock(store, &name) {
                blocking.push(name);
            }
        }
        if !blocking.is_empty() {
            blocking.extend(running);
            return Some(Refusal::Latched(blocking));
        }
        if running.is_empty() {
            return None;
        }
        if started.elapsed() >= wait || stopped() {
            return Some(Refusal::StillRunning(running));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The judgement before each Start (S9). Removing what ended cores left can take over 100 ms, which the deadlines of the
/// running scripts cannot wait for, so it only reads; a lock that would refuse the Start is worth one
/// `clean_and_judge`, whose verdict then stands.
pub fn judge_before_start<S: Store>(
    store: &mut S,
    lookup: impl Fn(u32) -> io::Result<Option<u64>>,
    dir_exists: impl Fn(&str) -> io::Result<bool>,
    clean_and_judge: impl FnOnce(&mut S) -> Option<Refusal>,
) -> Option<Refusal> {
    let Admission {
        blocking, running, ..
    } = admission(store, lookup, dir_exists);
    if !blocking.is_empty() {
        return clean_and_judge(store);
    }
    (!running.is_empty()).then_some(Refusal::StillRunning(running))
}

/// Removes a lock; one that another judge removed first counts as removed.
fn remove_lock(store: &mut impl Store, name: &str) -> bool {
    store.remove(name).is_ok() || gone(store, name)
}

/// `doctor`: the blocking names now, by the same rule and read only (K9). None when nothing blocks.
pub fn blocking() -> Option<Vec<String>> {
    match Dir::runs() {
        Err(e) => Some(vec![format!("unreadable:{:?}", e.kind())]),
        Ok(dir) => {
            let found = admission(&dir, running_since, |id| dir.run_dir_exists(id));
            let mut names = found.blocking;
            names.extend(found.running);
            (!names.is_empty()).then_some(names)
        }
    }
}

/// The start of `relay` and `run-code` on the real store (K7); see [`admit_after_cleanup`].
pub fn at_start(cleanup: impl FnOnce() -> io::Result<Vec<String>>) -> Option<Refusal> {
    match Dir::runs() {
        Err(e) => Some(Refusal::Latched(vec![format!("unreadable:{:?}", e.kind())])),
        Ok(mut dir) => judge(&mut dir, cleanup, RUNNING_WAIT),
    }
}

/// [`admit_after_cleanup`] with the facts of this machine.
pub fn judge(
    dir: &mut Dir,
    cleanup: impl FnOnce() -> io::Result<Vec<String>>,
    wait: Duration,
) -> Option<Refusal> {
    use codemode_sandbox::windows::{clean_ended_run, control};
    let probe = dir.clone();
    admit_after_cleanup(
        dir,
        cleanup,
        running_since,
        |id| probe.run_dir_exists(id),
        // A directory that cannot be removed stays for `doctor` to count.
        |id| {
            if let Ok(id) = RunId::parse(id) {
                let _ = clean_ended_run(&id);
            }
        },
        wait,
        control::stop_requested,
    )
}

/// [`judge_before_start`] with the facts of this machine.
pub fn before_start(
    dir: &mut Dir,
    cleanup: impl FnOnce() -> io::Result<Vec<String>>,
) -> Option<Refusal> {
    let probe = dir.clone();
    judge_before_start(
        dir,
        running_since,
        |id| probe.run_dir_exists(id),
        |dir| judge(dir, cleanup, Duration::ZERO),
    )
}

/// The creation time of the running process with pid; None when none of ours runs under that ID.
pub fn running_since(pid: u32) -> io::Result<Option<u64>> {
    unless_foreign(
        pid,
        opened_since,
        codemode_sandbox::windows::process_image_name,
    )
}

/// A reused process ID can belong to a process this user may not open. The process list still names its image, and an
/// image that is not ours means the recorded process has ended.
fn unless_foreign(
    pid: u32,
    open: impl FnOnce(u32) -> io::Result<Option<u64>>,
    image: impl FnOnce(u32) -> io::Result<Option<String>>,
) -> io::Result<Option<u64>> {
    match open(pid) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => match image(pid)? {
            Some(name) if !OWN_IMAGES.iter().any(|own| own.eq_ignore_ascii_case(&name)) => Ok(None),
            _ => Err(e),
        },
        other => other,
    }
}

fn opened_since(pid: u32) -> io::Result<Option<u64>> {
    use codemode_sandbox::windows::{observe_process, process_state};
    let Some(process) = observe_process(pid)? else {
        return Ok(None);
    };
    Ok(match process_state(&process)? {
        (created, None) => Some(created),
        (_, Some(_)) => None,
    })
}

pub fn processes_name(run_id: &str) -> String {
    format!("{PROCESSES_PREFIX}{run_id}")
}

/// Adds one created process to the second file of this run's lock; `Dir` syncs it before this returns.
pub fn record_process(
    store: &mut impl Store,
    run_id: &str,
    role: &str,
    pid: u32,
    created: u64,
) -> io::Result<()> {
    store.append(
        &processes_name(run_id),
        &format!("{role}\t{pid}\t{created}\n"),
    )
}

pub fn run_lock_name(run_id: &str) -> String {
    format!("{RELAY_PREFIX}{run_id}")
}

/// Writes the run lock with the writing core's bound identity: `RUN_ID\tUnknown\tTIME\tPID\tCREATION_TIME\n`, no
/// path, account or SID; `Dir` does not follow a reparse point and syncs the file.
pub fn write_run_lock(
    store: &mut impl Store,
    run_id: &str,
    pid: u32,
    created: u64,
) -> io::Result<()> {
    let line = format!("{run_id}\tUnknown\t{}\t{pid}\t{created}\n", now());
    store.append(&run_lock_name(run_id), &line)
}

/// The owner state doctor reports for a run lock (m2-run-code spec R10).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OwnerState {
    /// A process with the lock's process ID and creation time runs.
    Live,
    /// None does, and the lookup succeeded.
    Ended,
    /// A malformed or unreadable line, a lookup error, or anything else.
    Unproven,
}

impl OwnerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Ended => "ended",
            Self::Unproven => "unproven",
        }
    }
}

/// The owner state of the run lock of run_id with content text. lookup(pid) is the creation time of the running
/// process with that ID, None when none runs. Reading never deletes anything.
pub fn relay_owner_state(
    run_id: &str,
    text: &str,
    lookup: impl FnOnce(u32) -> io::Result<Option<u64>>,
) -> OwnerState {
    // The suffix must be a run ID before anything else is read or looked up; doctor keeps listing such a lock.
    if RunId::parse(run_id).is_err() {
        return OwnerState::Unproven;
    }
    let fields: Vec<&str> = text
        .strip_suffix('\n')
        .unwrap_or("\n")
        .split('\t')
        .collect();
    let [id, "Unknown", secs, pid, created] = fields.as_slice() else {
        return OwnerState::Unproven;
    };
    let (Ok(_), Ok(pid), Ok(created)) = (
        secs.parse::<u64>(),
        pid.parse::<u32>(),
        created.parse::<u64>(),
    ) else {
        return OwnerState::Unproven;
    };
    if *id != run_id {
        return OwnerState::Unproven;
    }
    match lookup(pid) {
        Ok(Some(running)) if running == created => OwnerState::Live,
        Ok(_) => OwnerState::Ended,
        Err(_) => OwnerState::Unproven,
    }
}

/// 덧붙일 한 줄: `ID\tRANK\tUNIX_SECONDS\n`. ID는 run ID(hex)나 `ctl-<n>`, RANK는 Failed·Unknown이다.
pub fn line(id: &str, rank: &str, unix_secs: u64) -> String {
    format!("{id}\t{rank}\t{unix_secs}\n")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn sample_name(id: &str) -> String {
    format!("{SAMPLE_PREFIX}{id}")
}

/// 회수가 Verified가 아닌 실행 하나를 잠금 name에 남긴다.
pub fn record(store: &mut impl Store, name: &str, id: &str, rank: &str) -> io::Result<()> {
    store.append(name, &line(id, rank, now()))
}

/// controller: 표본 잠금이 자기가 쓴 줄 그대로일 때만 지운다(Host가 덧붙였으면 그 Host의 잠금 규칙대로 남긴다).
pub fn release(store: &mut impl Store, name: &str, ours: &str) -> bool {
    store.read(name).is_ok_and(|text| text == ours) && store.remove(name).is_ok()
}

/// controller 끝: 남은 표본(id, 순위)을 주 잠금에 먼저 한 번에 덧붙이고, 그게 성공한 뒤에만 names(이 controller가 쓴
/// 표본 잠금만)를 지운다.
/// 덧붙이기에 실패하면 아무것도 지우지 않고 오류다. 지우지 못한 표본 잠금은 남아 계속 막는다.
pub fn fold(
    store: &mut impl Store,
    entries: &[(String, &str)],
    names: &[String],
) -> io::Result<()> {
    if entries.is_empty() && names.is_empty() {
        return Ok(());
    }
    let now = now();
    let text: String = entries
        .iter()
        .map(|(id, rank)| line(id, rank, now))
        .collect();
    store.append(LATCH, &text)?;
    for name in names {
        let _ = store.remove(name);
    }
    Ok(())
}

/// The `<state root>/runs` directory store.
#[derive(Clone)]
pub struct Dir(PathBuf);

impl Dir {
    pub fn runs() -> io::Result<Self> {
        let root = codemode_sandbox::windows::state_root().map_err(io::Error::other)?;
        Ok(Self(root.join("runs")))
    }

    /// Whether `<runs>\RUN_ID` exists (a link counts as existing). Any error other than not found is an error.
    fn run_dir_exists(&self, run_id: &str) -> io::Result<bool> {
        match fs::symlink_metadata(self.0.join(run_id)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The number of run directories present, for `doctor`: every entry except a lock name or a plain file, as the
    /// conformance orphan scan reads them (a link counts, it is not followed). A missing `runs` is none.
    pub fn run_dir_count(&self) -> io::Result<u64> {
        let entries = match fs::read_dir(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            entries => entries?,
        };
        let mut count = 0;
        for entry in entries {
            let entry = entry?;
            if !is_latch(&entry.file_name().to_string_lossy()) && !entry.file_type()?.is_file() {
                count += 1;
            }
        }
        Ok(count)
    }

    /// reparse를 따라가지 않고 열어 보통 파일인지 확인한다.
    fn open(&self, name: &str, options: &mut OpenOptions) -> io::Result<File> {
        let file = options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.0.join(name))?;
        let meta = file.metadata()?;
        if meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("latch is not a plain file"));
        }
        Ok(file)
    }
}

impl Store for Dir {
    fn names(&self) -> io::Result<Vec<String>> {
        match fs::read_dir(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            entries => entries?
                .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect(),
        }
    }

    fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
        fs::create_dir_all(&self.0)?;
        let mut file = self.open(name, OpenOptions::new().append(true).create(true))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()
    }

    fn read(&self, name: &str) -> io::Result<String> {
        let mut text = String::new();
        self.open(name, OpenOptions::new().read(true))?
            .read_to_string(&mut text)?;
        Ok(text)
    }

    fn remove(&mut self, name: &str) -> io::Result<()> {
        fs::remove_file(self.0.join(name))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// 메모리 안 저장소. dirs는 같은 이름의 디렉터리(쓰기 실패), fail은 모든 쓰기 실패, events는 쓰기·지우기 순서다.
    #[derive(Clone, Default)]
    pub struct Mem {
        pub files: BTreeMap<String, String>,
        pub dirs: Vec<String>,
        pub unreadable: bool,
        pub fail: bool,
        pub events: Vec<String>,
    }

    impl Store for Mem {
        fn names(&self) -> io::Result<Vec<String>> {
            if self.unreadable {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(self.files.keys().chain(&self.dirs).cloned().collect())
        }
        fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
            if self.fail || self.dirs.iter().any(|d| d == name) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.events.push(format!("append {name}"));
            self.files
                .entry(name.to_owned())
                .or_default()
                .push_str(text);
            Ok(())
        }
        fn read(&self, name: &str) -> io::Result<String> {
            self.files
                .get(name)
                .cloned()
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
        fn remove(&mut self, name: &str) -> io::Result<()> {
            self.events.push(format!("remove {name}"));
            self.files
                .remove(name)
                .map(drop)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }
    }

    const RUN: &str = "0123456789abcdef0123456789abcdef";

    const CORE: (u32, u64) = (10, 100);
    const LAUNCHER: (u32, u64) = (20, 200);
    const WORKER: (u32, u64) = (30, 300);
    const RECORDS: &str = "launcher\t20\t200\nworker\t30\t300\n";

    /// The run lock of RUN written by CORE, with the second file when records is Some.
    fn planted(records: Option<&str>) -> Mem {
        let mut mem = Mem::default();
        if let Some(records) = records {
            mem.files.insert(processes_name(RUN), records.to_owned());
        }
        write_run_lock(&mut mem, RUN, CORE.0, CORE.1).unwrap();
        mem.events.clear();
        mem
    }

    fn running(alive: &[(u32, u64)]) -> impl Fn(u32) -> io::Result<Option<u64>> + use<'_> {
        move |pid| Ok(alive.iter().find(|p| p.0 == pid).map(|p| p.1))
    }

    /// One judgement with no wait; the run directory of RUN is present when dir is true.
    fn judged<S: Store>(
        store: &mut S,
        lookup: impl Fn(u32) -> io::Result<Option<u64>>,
        dir: bool,
    ) -> Option<Refusal> {
        admit_after_cleanup(
            store,
            || Ok(Vec::new()),
            lookup,
            |_| Ok(dir),
            |_| {},
            Duration::ZERO,
            || false,
        )
    }

    /// S9: before a Start only a lock that would refuse it calls for the cleaning, whose verdict then stands.
    #[test]
    fn only_a_blocking_lock_cleans_before_a_start() {
        let judged = |mem: &mut Mem, alive: &[(u32, u64)], dir: bool, after: Option<Refusal>| {
            let mut cleaned = false;
            let found = judge_before_start(
                mem,
                running(alive),
                |_| Ok(dir),
                |_| {
                    cleaned = true;
                    after
                },
            );
            (found, cleaned)
        };
        // An ended lock of each kind: with the second file, and of an older version without its directory.
        for records in [Some("launcher\t40\t400\n"), None] {
            let mut mem = planted(records);
            assert_eq!(judged(&mut mem, &[], false, None), (None, false));
            assert_eq!(mem.files, planted(records).files);
        }
        let mut mem = planted(Some("launcher\t40\t400\n"));
        let still = Refusal::StillRunning(vec![run_lock_name(RUN)]);
        assert_eq!(
            judged(&mut mem, &[(40, 400)], false, None),
            (Some(still), false)
        );
        for after in [None, Some(lock_only())] {
            let found = judged(&mut planted(None), &[], true, after);
            let solved = found.0.is_none();
            assert_eq!(found, ((!solved).then(lock_only), true));
        }
    }

    fn lock_only() -> Refusal {
        Refusal::Latched(vec![run_lock_name(RUN)])
    }

    /// S9 row 1: a live core supervises its Worker, so its lock does not block, whatever its records say.
    #[test]
    fn a_live_core_does_not_block() {
        let mut mem = planted(Some(RECORDS));
        let before = mem.files.clone();
        assert_eq!(
            judged(&mut mem, running(&[CORE, LAUNCHER, WORKER]), true),
            None
        );
        assert_eq!(mem.files, before);
    }

    /// S9 row 2: core and every recorded process ended: the run is cleaned, then the lock and after it the second file
    /// are removed, also when the run directory stays.
    #[test]
    fn an_ended_run_is_cleaned_and_loses_its_lock_although_the_directory_stays() {
        let mut mem = planted(Some(RECORDS));
        let cleaned = std::cell::RefCell::new(Vec::new());
        let found = admit_after_cleanup(
            &mut mem,
            || Ok(Vec::new()),
            running(&[]),
            |_| Ok(true),
            |id| cleaned.borrow_mut().push(id.to_owned()),
            Duration::ZERO,
            || false,
        );
        assert_eq!(found, None);
        assert_eq!(*cleaned.borrow(), [RUN]);
        assert_eq!(
            mem.events,
            [
                format!("remove {}", run_lock_name(RUN)),
                format!("remove {}", processes_name(RUN)),
            ]
        );
        assert!(mem.files.is_empty());
    }

    /// S9 row 3: a recorded process that still runs refuses the start and keeps both files; a start looks again, so a
    /// process that ends late lets it go on, and a stop request ends the wait.
    #[test]
    fn a_running_process_blocks_until_it_ends() {
        let still = Refusal::StillRunning(vec![run_lock_name(RUN)]);
        assert_eq!(still.message(), "a process of an earlier run still runs");
        for alive in [LAUNCHER, WORKER] {
            let mut mem = planted(Some(RECORDS));
            assert_eq!(
                judged(&mut mem, running(&[alive]), false).as_ref(),
                Some(&still)
            );
            assert_eq!(mem.files.len(), 2);
        }
        let looks = std::cell::Cell::new(0);
        let ends_late = |pid| {
            if pid != WORKER.0 {
                return Ok(None);
            }
            looks.set(looks.get() + 1);
            Ok((looks.get() < 3).then_some(WORKER.1))
        };
        let wait = |stop: bool, lookup: &dyn Fn(u32) -> io::Result<Option<u64>>| {
            let mut mem = planted(Some(RECORDS));
            admit_after_cleanup(
                &mut mem,
                || Ok(Vec::new()),
                lookup,
                |_| Ok(false),
                |_| {},
                RUNNING_WAIT,
                || stop,
            )
        };
        assert_eq!(wait(false, &ends_late), None);
        assert_eq!(looks.get(), 3);
        let started = Instant::now();
        assert_eq!(wait(true, &running(&[WORKER])), Some(still));
        assert!(started.elapsed() < RUNNING_WAIT);
    }

    /// S9 row 4: an ID that exists but cannot be opened is an ended process only when the process list names an image
    /// that is not ours.
    #[test]
    fn an_access_denied_id_is_ended_only_under_a_foreign_image() {
        let denied = |_| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let named = |name: &'static str| move |_| Ok(Some(name.to_owned()));
        assert_eq!(
            unless_foreign(7, denied, named("svchost.exe")).unwrap(),
            None
        );
        // Our own gateway records no process, so its name is a reused ID too.
        assert_eq!(
            unless_foreign(7, denied, named("codemode-gateway.exe")).unwrap(),
            None
        );
        for ours in ["codemode.exe", "Codemode.EXE", "codemode-worker.exe"] {
            assert!(unless_foreign(7, denied, named(ours)).is_err(), "{ours}");
        }
        assert!(unless_foreign(7, denied, |_| Ok(None)).is_err());
        assert!(unless_foreign(7, denied, |_| Err(io::Error::other("list"))).is_err());
        let other = unless_foreign(
            7,
            |_| Err(io::Error::other("lookup")),
            |_| panic!("only an access-denied lookup reads the list"),
        );
        assert!(other.is_err());
        // The judgement uses the same rule for the core and for a recorded process.
        for (image, goes_on) in [("svchost.exe", true), ("codemode.exe", false)] {
            let mut mem = planted(Some(RECORDS));
            let lookup = |pid| unless_foreign(pid, denied, named(image));
            assert_eq!(
                judged(&mut mem, lookup, false).is_none(),
                goes_on,
                "{image}"
            );
        }
    }

    /// A process ID used again by another process is an ended process.
    #[test]
    fn a_reused_process_id_is_an_ended_process() {
        let mut mem = planted(Some(RECORDS));
        let reused = [(CORE.0, 1), (LAUNCHER.0, 2), (WORKER.0, 3)];
        assert_eq!(judged(&mut mem, running(&reused), false), None);
        assert!(mem.files.is_empty());
    }

    /// A store whose second file cannot be read.
    struct Unreadable(Mem);

    impl Store for Unreadable {
        fn names(&self) -> io::Result<Vec<String>> {
            self.0.names()
        }
        fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
            self.0.append(name, text)
        }
        fn read(&self, name: &str) -> io::Result<String> {
            if name.starts_with(PROCESSES_PREFIX) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.0.read(name)
        }
        fn remove(&mut self, name: &str) -> io::Result<()> {
            self.0.remove(name)
        }
    }

    /// S9 row 5: another lookup error, an unreadable or a malformed second file block; an unfinished last line only
    /// means that the process was not recorded.
    #[test]
    fn unreadable_records_block_and_an_unfinished_line_is_not_recorded() {
        for bad in [
            "\n",
            "garbage\n",
            "launcher\t20\n",
            "host\t20\t200\n",
            "launcher\t-1\t200\n",
            "worker\t30\tx\nlauncher\t20\t200\n",
        ] {
            let mut mem = planted(Some(bad));
            assert_eq!(
                judged(&mut mem, running(&[]), false),
                Some(lock_only()),
                "{bad:?}"
            );
            assert_eq!(mem.files.len(), 2, "{bad:?}");
        }
        let failing = |pid| match pid {
            10 => Ok(None),
            _ => Err(io::Error::other("lookup")),
        };
        let mut mem = planted(Some(RECORDS));
        assert_eq!(judged(&mut mem, failing, false), Some(lock_only()));
        let mut store = Unreadable(planted(Some(RECORDS)));
        assert_eq!(judged(&mut store, running(&[]), false), Some(lock_only()));
        for unfinished in ["laun", "launcher\t20\t2", "launcher\t20\t200\nworker\t30"] {
            let mut mem = planted(Some(unfinished));
            // The unrecorded process is not looked up, even when something runs under its ID.
            let alive: &[(u32, u64)] = if unfinished.contains('\n') {
                &[WORKER]
            } else {
                &[LAUNCHER, WORKER]
            };
            assert_eq!(
                judged(&mut mem, running(alive), false),
                None,
                "{unfinished:?}"
            );
        }
    }

    /// S9 row 6: a lock of v0.3.1 has no second file and keeps that version's rule.
    #[test]
    fn a_lock_without_the_second_file_keeps_the_old_rule() {
        let mut mem = planted(None);
        assert_eq!(judged(&mut mem, running(&[]), true), Some(lock_only()));
        assert_eq!(mem.files.len(), 1);
        assert_eq!(judged(&mut mem, running(&[]), false), None);
        assert!(mem.files.is_empty());
    }

    /// The store as a core leaves it when it ends before each of its writes: nothing is left that blocks for good.
    #[test]
    fn a_core_that_ends_before_each_write_does_not_block_for_good() {
        assert_eq!(judged(&mut Mem::default(), running(&[]), false), None);
        // Before the lock: a second file alone is not a lock name.
        let mut mem = Mem::default();
        mem.files.insert(processes_name(RUN), String::new());
        assert_eq!(judged(&mut mem, running(&[]), false), None);
        // Before the launcher line, during it, before the Worker line, during it and before the lock is removed.
        for (records, recorded) in [
            ("", &[][..]),
            ("launcher\t2", &[]),
            ("launcher\t20\t200\n", &[LAUNCHER]),
            ("launcher\t20\t200\nworker", &[LAUNCHER]),
            (RECORDS, &[LAUNCHER, WORKER]),
        ] {
            let mut mem = planted(Some(records));
            let alive = judged(&mut mem, running(recorded), true);
            assert_eq!(alive.is_some(), !recorded.is_empty(), "{records:?}");
            assert_eq!(judged(&mut mem, running(&[]), true), None, "{records:?}");
            assert!(mem.files.is_empty(), "{records:?}");
        }
    }

    /// Another judge that removes the lock and the second file just before the at-th access of this one.
    struct Crossed {
        mem: std::cell::RefCell<Mem>,
        accesses: std::cell::Cell<u32>,
        at: u32,
    }

    impl Crossed {
        fn step(&self) {
            self.accesses.set(self.accesses.get() + 1);
            if self.accesses.get() == self.at {
                self.mem.borrow_mut().files.clear();
            }
        }
    }

    impl Store for Crossed {
        fn names(&self) -> io::Result<Vec<String>> {
            self.mem.borrow().names()
        }
        fn append(&mut self, name: &str, text: &str) -> io::Result<()> {
            self.mem.borrow_mut().append(name, text)
        }
        fn read(&self, name: &str) -> io::Result<String> {
            self.step();
            self.mem.borrow().read(name)
        }
        fn remove(&mut self, name: &str) -> io::Result<()> {
            self.step();
            self.mem.borrow_mut().remove(name)
        }
    }

    /// Two judgements of one ended lock cross: what disappears during the judgement or before its removal counts as
    /// removed, so neither refuses its start. The accesses are: read lock, read second file, remove lock.
    #[test]
    fn two_judgements_that_cross_both_go_on() {
        for records in [Some(RECORDS), None] {
            for at in [1, 2, 3] {
                let mut store = Crossed {
                    mem: planted(records).into(),
                    accesses: Default::default(),
                    at,
                };
                assert_eq!(
                    judged(&mut store, running(&[]), false),
                    None,
                    "{at} {records:?}"
                );
                assert!(store.mem.borrow().files.is_empty());
            }
        }
    }

    /// S7: the doctor's run-directory count skips lock names and plain files, counts directories (leftover or not), and is
    /// zero for a missing `runs`. It runs on a directory of its own under the temp directory.
    #[test]
    fn the_run_directory_count_skips_locks_and_plain_files() {
        let root = std::env::temp_dir().join(format!(
            "codemode-latch-test-{}",
            codemode_sandbox::windows::new_run_id().unwrap().as_str()
        ));
        let dir = Dir(root.join("runs"));
        assert_eq!(dir.run_dir_count().unwrap(), 0);
        fs::create_dir_all(root.join("runs")).unwrap();
        assert_eq!(dir.run_dir_count().unwrap(), 0);
        fs::create_dir(root.join("runs").join(RUN)).unwrap();
        fs::write(
            root.join("runs").join(RUN).join("launcher-diagnostic.txt"),
            b"x",
        )
        .unwrap();
        fs::create_dir(root.join("runs").join("fedcba9876543210fedcba9876543210")).unwrap();
        fs::write(root.join("runs").join("stray.txt"), b"x").unwrap();
        for name in [LATCH, "cleanup-uncertain.lf-ctl-1", "Cleanup-Uncertain.x"] {
            fs::write(root.join("runs").join(name), b"x").unwrap();
        }
        fs::create_dir(root.join("runs").join("cleanup-uncertain.dir")).unwrap();
        assert_eq!(dir.run_dir_count().unwrap(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    /// 잠금 내용은 run ID·순위·시각뿐이고 덧붙이기만 한다.
    #[test]
    fn latch_lines_carry_no_path_or_sid_and_are_appended() {
        let mut store = Mem::default();
        record(&mut store, LATCH, RUN, "Unknown").unwrap();
        record(&mut store, LATCH, RUN, "Failed").unwrap();
        let text = &store.files[LATCH];
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        for (l, rank) in lines.iter().zip(["Unknown", "Failed"]) {
            let fields: Vec<&str> = l.split('\t').collect();
            assert_eq!(fields[..2], [RUN, rank]);
            assert!(fields[2].parse::<u64>().is_ok());
            assert!(
                !l.contains('\\') && !l.contains(':') && !l.contains("S-1-"),
                "{l}"
            );
        }
    }

    /// K7, K8: admission by owner state. Live and ended-with-no-directory relay locks do not block (the latter is
    /// released); everything else blocks, and reading deletes nothing.
    #[test]
    fn admission_by_owner_state() {
        const ENDED_FREE: &str = "1111111111111111111111111111111a";
        const ENDED_DIR: &str = "2222222222222222222222222222222b";
        const BAD_LINE: &str = "3333333333333333333333333333333c";
        const LOOKUP_ERROR: &str = "4444444444444444444444444444444d";
        let mut store = Mem::default();
        write_run_lock(&mut store, RUN, 10, 100).unwrap();
        write_run_lock(&mut store, ENDED_FREE, 20, 200).unwrap();
        write_run_lock(&mut store, ENDED_DIR, 21, 210).unwrap();
        write_run_lock(&mut store, LOOKUP_ERROR, 30, 300).unwrap();
        store.append(&run_lock_name(BAD_LINE), "garbage\n").unwrap();
        store
            .append("cleanup-uncertain.relay-bad", "garbage\n")
            .unwrap();
        for name in [
            LATCH.to_owned(),
            format!("cleanup-uncertain.close-{RUN}"),
            sample_name(RUN),
            "cleanup-uncertain.lf-ctl-3".to_owned(),
            "cleanup-uncertain.other".to_owned(),
        ] {
            store.append(&name, "x\n").unwrap();
        }
        let before = store.files.clone();
        let lookup = |pid: u32| match pid {
            10 => Ok(Some(100)),
            30 => Err(io::Error::other("lookup")),
            _ => Ok(None),
        };
        let found = admission(&store, lookup, |id| Ok(id == ENDED_DIR));
        let mut blocking = found.blocking;
        blocking.sort();
        let mut want: Vec<String> = [
            LATCH.to_owned(),
            format!("cleanup-uncertain.close-{RUN}"),
            sample_name(RUN),
            "cleanup-uncertain.lf-ctl-3".to_owned(),
            "cleanup-uncertain.other".to_owned(),
            run_lock_name(ENDED_DIR),
            run_lock_name(BAD_LINE),
            run_lock_name(LOOKUP_ERROR),
            "cleanup-uncertain.relay-bad".to_owned(),
        ]
        .into();
        want.sort();
        assert_eq!(blocking, want);
        assert_eq!(found.release, [run_lock_name(ENDED_FREE)]);
        assert_eq!(store.files, before);
        // A directory that cannot be examined keeps an ended lock blocking.
        let found = admission(&store, lookup, |_| Err(io::Error::other("examine")));
        assert!(found.release.is_empty());
        assert!(found.blocking.contains(&run_lock_name(ENDED_FREE)));
        // An unreadable store blocks.
        let unreadable = Mem {
            unreadable: true,
            ..Mem::default()
        };
        let found = admission(&unreadable, lookup, |_| Ok(false));
        assert_eq!(found.blocking.len(), 1);
        assert_eq!(
            admission(&Mem::default(), lookup, |_| Ok(false)),
            Admission::default()
        );
    }

    /// 주 잠금·표본 잠금·같은 이름의 디렉터리(reparse 포함)·읽지 못한 목록은 모두 막고, 다른 이름은 막지 않는다.
    #[test]
    fn any_latch_name_or_an_unreadable_list_blocks() {
        let mut store = Mem::default();
        store.files.insert("0123abcd".into(), String::new());
        assert_eq!(latched(&store), None);
        for name in [
            LATCH,
            "Cleanup-Uncertain",
            &sample_name(RUN),
            "cleanup-uncertain.lf-ctl-3",
        ] {
            let mut s = Mem::default();
            s.files.insert(name.to_owned(), String::new());
            assert_eq!(latched(&s), Some(vec![name.to_owned()]), "{name}");
        }
        let dir = Mem {
            dirs: vec![LATCH.to_owned()],
            ..Mem::default()
        };
        assert!(latched(&dir).is_some());
        let unreadable = Mem {
            unreadable: true,
            ..Mem::default()
        };
        assert!(latched(&unreadable).is_some());
        // 같은 이름의 디렉터리에는 쓰지 못한다(쓰기 실패는 호출자가 CleanupFailed로 끝낸다).
        let mut dir = dir;
        assert!(record(&mut dir, LATCH, RUN, "Unknown").is_err());
    }

    /// controller는 자기가 쓴 줄 그대로인 표본 잠금만 지운다.
    #[test]
    fn release_removes_only_an_unchanged_sample_latch() {
        let name = sample_name(RUN);
        let ours = line(RUN, "Unknown", 5);
        let mut store = Mem::default();
        store.append(&name, &ours).unwrap();
        assert!(release(&mut store, &name, &ours));
        assert!(store.files.is_empty());
        store.append(&name, &ours).unwrap();
        store.append(&name, &line(RUN, "Failed", 6)).unwrap();
        assert!(!release(&mut store, &name, &ours));
        assert!(store.files.contains_key(&name));
    }

    /// m2-run-code spec R10: the run lock carries the run ID, Unknown, a time, the process ID and creation time only,
    /// and blocks like every lock name.
    #[test]
    fn run_lock_line_holds_the_bound_identity_and_blocks() {
        let mut store = Mem::default();
        write_run_lock(&mut store, RUN, 1234, 5678).unwrap();
        let name = run_lock_name(RUN);
        assert_eq!(name, format!("cleanup-uncertain.relay-{RUN}"));
        let fields: Vec<&str> = store.files[&name].trim_end().split('\t').collect();
        assert_eq!(fields.len(), 5);
        assert_eq!(
            [fields[0], fields[1], fields[3], fields[4]],
            [RUN, "Unknown", "1234", "5678"]
        );
        assert_eq!(latched(&store), Some(vec![name]));
    }

    /// AC-13: an active or unproven owner is never reported ended; ended needs a successful lookup without that
    /// identity. The state is read only.
    #[test]
    fn relay_owner_state_needs_an_ended_identity() {
        let line = format!("{RUN}\tUnknown\t5\t1234\t5678\n");
        let running = |created| {
            move |pid: u32| -> io::Result<Option<u64>> {
                assert_eq!(pid, 1234);
                Ok(Some(created))
            }
        };
        assert_eq!(
            relay_owner_state(RUN, &line, running(5678)),
            OwnerState::Live
        );
        // The process ID was reused by another process.
        assert_eq!(relay_owner_state(RUN, &line, running(9)), OwnerState::Ended);
        assert_eq!(
            relay_owner_state(RUN, &line, |_| Ok(None)),
            OwnerState::Ended
        );
        let error = |_| Err(io::ErrorKind::PermissionDenied.into());
        assert_eq!(relay_owner_state(RUN, &line, error), OwnerState::Unproven);
        let never =
            |_: u32| -> io::Result<Option<u64>> { panic!("no lookup for a malformed line") };
        for bad in [
            String::new(),
            format!("{RUN}\tUnknown\t5\t1234\t5678"),
            format!("{RUN}\tUnknown\t5\t1234\n"),
            format!("{RUN}\tFailed\t5\t1234\t5678\n"),
            format!("{RUN}\tUnknown\tx\t1234\t5678\n"),
            format!("{RUN}\tUnknown\t5\t-1\t5678\n"),
            "ffffffffffffffffffffffffffffffff\tUnknown\t5\t1234\t5678\n".to_owned(),
            format!("{line}{line}"),
        ] {
            assert_eq!(
                relay_owner_state(RUN, &bad, never),
                OwnerState::Unproven,
                "{bad:?}"
            );
        }
    }

    /// Finding 1: a lock-name suffix that is not a run ID is unproven, and the lookup is never consulted, even for an
    /// otherwise valid line whose ID equals the suffix.
    #[test]
    fn relay_owner_state_refuses_a_malformed_suffix_before_lookup() {
        let calls = std::cell::Cell::new(0);
        for suffix in [
            "bad",
            "",
            &RUN[..31],
            &format!("{RUN}0"),
            &RUN.replace('a', "A"),
            &format!("{}g", &RUN[..31]),
        ] {
            let line = format!("{suffix}\tUnknown\t5\t1234\t5678\n");
            let counted = |_| {
                calls.set(calls.get() + 1);
                Ok(None)
            };
            assert_eq!(
                relay_owner_state(suffix, &line, counted),
                OwnerState::Unproven,
                "{suffix:?}"
            );
        }
        assert_eq!(calls.get(), 0);
    }

    /// 주 잠금 덧붙이기가 성공한 뒤에만 표본 잠금을 지운다. 실패하면 아무것도 지우지 않는다.
    #[test]
    fn fold_appends_before_it_removes_and_keeps_samples_on_failure() {
        let names = [sample_name(RUN), sample_name("ctl-2")];
        let entries = [(RUN.to_owned(), "Failed"), ("ctl-2".to_owned(), "Unknown")];
        let mut store = Mem::default();
        for n in &names {
            store.append(n, "x").unwrap();
        }
        store.events.clear();
        fold(&mut store, &entries, &names).unwrap();
        assert_eq!(
            store.events,
            [
                format!("append {LATCH}"),
                format!("remove {}", names[0]),
                format!("remove {}", names[1]),
            ]
        );
        assert_eq!(store.files[LATCH].lines().count(), 2);
        let mut failing = Mem::default();
        for n in &names {
            failing.append(n, "x").unwrap();
        }
        failing.fail = true;
        assert!(fold(&mut failing, &entries, &names).is_err());
        assert!(names.iter().all(|n| failing.files.contains_key(n)));
        assert!(!failing.files.contains_key(LATCH));
    }
}

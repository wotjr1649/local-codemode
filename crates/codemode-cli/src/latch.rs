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
use std::time::{SystemTime, UNIX_EPOCH};

/// 주 잠금 이름. 다른 잠금은 모두 이 이름으로 시작한다.
pub const LATCH: &str = "cleanup-uncertain";
/// lifecycle-fault 표본 잠금 접두사. 뒤에 RUN_ID나 `ctl-<표본 번호>`가 온다.
pub const SAMPLE_PREFIX: &str = "cleanup-uncertain.lf-";

/// The relay core's run lock (m2-run-code spec R10): `cleanup-uncertain.relay-<RUN_ID>`, written before spawn and
/// deleted only by its own core after a verified cleanup, otherwise only by the owner.
pub const RELAY_PREFIX: &str = "cleanup-uncertain.relay-";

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

/// The names that block admission and the ended relay locks to release (K7, K8).
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Admission {
    pub blocking: Vec<String>,
    pub release: Vec<String>,
}

/// Admission over the lock names (K7, K8). Every `cleanup-uncertain*` name blocks except a relay run lock: one whose
/// owner is live does not block; one whose owner is ended and whose run directory is absent (`dir_exists(run_id)` is
/// `Ok(false)`) is to be released and does not block; any other (an unproven owner, an ended owner with its directory
/// present or not examinable) blocks. An unreadable store blocks. Reading never deletes anything.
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
        let state = store.read(&name).map_or(OwnerState::Unproven, |text| {
            relay_owner_state(run_id, &text, &lookup)
        });
        match state {
            OwnerState::Live => {}
            OwnerState::Ended if matches!(dir_exists(run_id), Ok(false)) => out.release.push(name),
            OwnerState::Ended | OwnerState::Unproven => out.blocking.push(name),
        }
    }
    out
}

/// The start-of-run decision of `relay` and `run-code` (K7): the orphan cleanup runs once first, then admission over
/// the store, then the ended locks without a run directory are removed. A failed cleanup refuses nothing by itself and
/// releases nothing: the directories are then not examinable, so an ended lock stays blocking. A lock whose removal
/// fails stays and blocks until the next start. None when nothing blocks.
pub fn admit_after_cleanup<S: Store>(
    store: &mut S,
    cleanup: impl FnOnce() -> io::Result<Vec<String>>,
    lookup: impl Fn(u32) -> io::Result<Option<u64>>,
    dir_exists: impl Fn(&str) -> io::Result<bool>,
) -> Option<Vec<String>> {
    let cleaned = cleanup().is_ok();
    let exists = |run_id: &str| {
        if cleaned {
            dir_exists(run_id)
        } else {
            Err(io::Error::other("run directories not examinable"))
        }
    };
    let Admission {
        mut blocking,
        release,
    } = admission(&*store, lookup, exists);
    for name in release {
        if store.remove(&name).is_err() {
            blocking.push(name);
        }
    }
    (!blocking.is_empty()).then_some(blocking)
}

/// `doctor`: the blocking names now, by the same rule and read only (K9). None when nothing blocks.
pub fn blocking() -> Option<Vec<String>> {
    match Dir::runs() {
        Err(e) => Some(vec![format!("unreadable:{:?}", e.kind())]),
        Ok(dir) => {
            let found = admission(&dir, running_since, |id| dir.run_dir_exists(id)).blocking;
            (!found.is_empty()).then_some(found)
        }
    }
}

/// The start of `relay` and `run-code` on the real store (K7); see [`admit_after_cleanup`].
pub fn at_start(cleanup: impl FnOnce() -> io::Result<Vec<String>>) -> Option<Vec<String>> {
    match Dir::runs() {
        Err(e) => Some(vec![format!("unreadable:{:?}", e.kind())]),
        Ok(mut dir) => {
            let probe = Dir(dir.0.clone());
            admit_after_cleanup(&mut dir, cleanup, running_since, |id| {
                probe.run_dir_exists(id)
            })
        }
    }
}

/// The creation time of the running process with pid; None when none runs.
pub fn running_since(pid: u32) -> io::Result<Option<u64>> {
    use codemode_sandbox::windows::{observe_process, process_state};
    let Some(process) = observe_process(pid)? else {
        return Ok(None);
    };
    Ok(match process_state(&process)? {
        (created, None) => Some(created),
        (_, Some(_)) => None,
    })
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
    #[derive(Default)]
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

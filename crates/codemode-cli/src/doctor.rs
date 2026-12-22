//! C-08: OS·MXC 관측과 probe 판정만 출력한다. Worker를 만들지 않는다.
//! 종료 코드: 0 = 필수 기능 확인됨, 3 = payload 전 거부.

use std::process::ExitCode;

use codemode_protocol::Json;
use codemode_sandbox::Policy;

pub(crate) fn text(s: impl Into<String>) -> Json {
    Json::String(s.into())
}

fn opt(s: Option<impl Into<String>>) -> Json {
    s.map_or(Json::Null, text)
}

pub(crate) fn obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn names<T: std::fmt::Debug>(items: &[T]) -> Json {
    Json::Array(items.iter().map(|c| text(format!("{c:?}"))).collect())
}

fn emit(report: Json, ok: bool) -> ExitCode {
    match report.to_bytes() {
        Ok(bytes) => println!("{}", String::from_utf8_lossy(&bytes)),
        Err(error) => {
            eprintln!("{error:?}");
            return ExitCode::FAILURE;
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(3)
    }
}

#[cfg(windows)]
pub fn run() -> ExitCode {
    use codemode_sandbox::Backend;
    use codemode_sandbox::windows::{
        WindowsBackend, host_facts, mxc_facts, state_root, state_root_ok, subtree_dacl_scan_until,
    };

    let mut backend = WindowsBackend::new();
    // K6, K9: the deadline is the probe time plus the prepare deadline, as a run's scan has it.
    let started = std::time::Instant::now();
    let observed = backend.capabilities();
    // K4, K11, P2-11: the product probe's observation, the image lock and the compiled tested drive kinds.
    let probe_ok = backend.observe_probe(true);
    // K6, K9: the same read-only scan as a run does, with the same deadline.
    let scan = subtree_dacl_scan_until(Some(started + Policy::P0.deadlines().prepare));
    let took_ms = started.elapsed().as_millis();
    let seen = Seen {
        host: host_facts(),
        mxc: mxc_facts(),
        probe: backend.probe_facts().cloned(),
        observed,
        probe_ok,
        state_root: state_root().ok(),
        state_root_ok: state_root_ok(),
        scan,
        took_ms,
        blocking: crate::latch::blocking(),
        run_locks: crate::latch::Dir::runs().map_or(Json::Null, |store| {
            run_locks(&store, crate::latch::running_since)
        }),
        run_dirs: crate::latch::Dir::runs()
            .and_then(|store| store.run_dir_count())
            .ok(),
        image_entries: codemode_sandbox::windows::image_container_entries().ok(),
        install: crate::install::doctor_json(),
    };
    let (report, verdict) = report(&seen);
    emit(report, verdict.is_ok())
}

/// What one doctor run observed; the report and the verdict are pure functions of it.
#[cfg(windows)]
struct Seen {
    host: codemode_sandbox::windows::HostFacts,
    mxc: codemode_sandbox::windows::MxcFacts,
    probe: Option<codemode_sandbox::windows::ProbeFacts>,
    observed: Vec<codemode_sandbox::Capability>,
    /// The image lock held and every lettered drive is of a tested kind.
    probe_ok: bool,
    state_root: Option<std::path::PathBuf>,
    state_root_ok: bool,
    scan: std::io::Result<codemode_sandbox::windows::SubtreeScan>,
    took_ms: u128,
    /// The lock names that block admission (K7, K8); None when nothing blocks.
    blocking: Option<Vec<String>>,
    run_locks: Json,
    /// S7: the run directories present in `<state root>\runs` (None when they cannot be counted); a left one is the
    /// residue of a stale cleanup or of an owned run that could not delete the launcher diagnostic. Not part of the verdict.
    run_dirs: Option<u64>,
    /// long-parallel-runs S9: the single-container entries on the image directory and the Worker image (None when
    /// unreadable); leftovers only while no Worker runs. Not part of the verdict.
    image_entries: Option<u64>,
    /// install-layout S3, S4: the `LOCALAPPDATA` check as a closed item and the counts of kept versions and leftovers.
    /// Not part of the verdict; nothing is deleted.
    install: Json,
}

/// The report and the verdict (K9): Ready only when the host is supported, the required capabilities are credited,
/// every lettered drive kind is tested, no lock blocks, the state root is clear of the reopened paths and the scan
/// completed; otherwise the first failing closed code in that order.
#[cfg(windows)]
fn report(seen: &Seen) -> (Json, Result<(), codemode_protocol::ErrorCode>) {
    use codemode_protocol::ErrorCode;
    let required = Policy::P0.required();
    let credited = codemode_sandbox::credited(&seen.observed);
    let missing: Vec<_> = required.iter().filter(|c| !credited.contains(c)).collect();
    // S5: the precheck refuses first (UnsupportedHost); then the probe decides. The probe verdict reads only host and
    // probe facts, so a stale lock or a bad state root never reads as an unsupported OS.
    let precheck = seen.host.info.precheck();
    let probe = codemode_sandbox::admit(true, &seen.observed, required).and(
        seen.probe_ok
            .then_some(())
            .ok_or(ErrorCode::MissingCapability),
    );
    let verdict = precheck
        .map_err(|_| ErrorCode::UnsupportedHost)
        .and(probe)
        .and(match seen.blocking {
            Some(_) => Err(ErrorCode::CleanupFailed),
            None => Ok(()),
        })
        .and(
            (seen.state_root_ok && seen.scan.is_ok())
                .then_some(())
                .ok_or(ErrorCode::PolicyNotEnforceable),
        );
    let report = obj(vec![
        ("version", text(env!("CARGO_PKG_VERSION"))),
        ("host", host_json(&seen.host)),
        ("osCheck", os_check_json(&seen.host.info, probe)),
        ("mxc", mxc_json(&seen.mxc)),
        ("probe", probe_json(seen.probe.as_ref())),
        ("required", names(required)),
        ("observedPerRun", names(&seen.observed)),
        ("missing", names(&missing)),
        (
            "cleanupLatch",
            seen.blocking.clone().map_or(Json::Null, |found| {
                Json::Array(found.into_iter().map(text).collect())
            }),
        ),
        ("runLocks", seen.run_locks.clone()),
        (
            "runDirs",
            seen.run_dirs
                .map_or(Json::Null, |n| Json::Number(n.to_string())),
        ),
        (
            "imageContainerEntries",
            seen.image_entries
                .map_or(Json::Null, |n| Json::Number(n.to_string())),
        ),
        ("install", seen.install.clone()),
        (
            "stateRoot",
            opt(seen
                .state_root
                .as_ref()
                .map(|root| root.to_string_lossy().into_owned())),
        ),
        ("stateRootOk", Json::Bool(seen.state_root_ok)),
        ("denyScan", deny_scan_json(&seen.scan, seen.took_ms)),
        (
            "verdict",
            text(match &verdict {
                Ok(_) => "Ready".to_owned(),
                Err(code) => format!("{code:?}"),
            }),
        ),
    ]);
    (report, verdict)
}

/// S5: the closed OS check members. `probe` is `skipped` when the precheck refused (the probe is not consulted).
#[cfg(windows)]
fn os_check_json(
    info: &codemode_sandbox::HostInfo,
    probe: Result<(), codemode_protocol::ErrorCode>,
) -> Json {
    let precheck = info.precheck();
    let probe_name = match (&precheck, &probe) {
        (Err(_), _) => "skipped".to_owned(),
        (Ok(()), Ok(())) => "ready".to_owned(),
        (Ok(()), Err(code)) => format!("{code:?}"),
    };
    obj(vec![
        (
            "precheck",
            opt(precheck.err().map(codemode_sandbox::Precheck::name)),
        ),
        ("probe", text(probe_name)),
        ("hint", opt(info.hint(precheck.is_ok() && probe.is_err()))),
    ])
}

/// The K6 scan as the report shows it: counts and time when complete, else the closed reason.
#[cfg(windows)]
fn deny_scan_json(
    scan: &std::io::Result<codemode_sandbox::windows::SubtreeScan>,
    took_ms: u128,
) -> Json {
    let number = |n: u64| Json::Number(n.to_string());
    match scan {
        Ok(scan) => obj(vec![
            ("ok", Json::Bool(true)),
            ("entries", number(scan.entries)),
            ("denied", number(scan.deny_list().len() as u64)),
            ("reparse", number(scan.reparse_skipped)),
            ("took_ms", Json::Number(took_ms.to_string())),
        ]),
        Err(error) => obj(vec![
            ("ok", Json::Bool(false)),
            (
                "reason",
                text(codemode_sandbox::windows::scan_failure(error)),
            ),
        ]),
    }
}

/// m2-run-code spec R10: each relay run lock with its owner state (live, ended or unproven). Doctor only reads; it
/// never deletes a lock.
#[cfg(windows)]
fn run_locks(
    store: &impl crate::latch::Store,
    lookup: impl Fn(u32) -> std::io::Result<Option<u64>>,
) -> Json {
    use crate::latch::{OwnerState, RELAY_PREFIX, relay_owner_state};
    let Ok(names) = store.names() else {
        return Json::Null;
    };
    let locks = names.into_iter().filter_map(|name| {
        let prefix = name.get(..RELAY_PREFIX.len())?;
        let run_id = prefix
            .eq_ignore_ascii_case(RELAY_PREFIX)
            .then(|| name[RELAY_PREFIX.len()..].to_owned())?;
        let state = store.read(&name).map_or(OwnerState::Unproven, |t| {
            relay_owner_state(&run_id, &t, &lookup)
        });
        Some(obj(vec![
            ("name", text(name)),
            ("owner", text(state.as_str())),
        ]))
    });
    Json::Array(locks.collect())
}

/// MXC probe 요약. 오류는 가린 요약 코드만 싣는다(native-gate spec §7).
#[cfg(windows)]
pub(crate) fn mxc_json(mxc: &codemode_sandbox::windows::MxcFacts) -> Json {
    obj(vec![
        ("psecApiPresent", Json::Bool(mxc.psec_api_present)),
        ("denyPaths", Json::Bool(mxc.deny_paths)),
        ("tier", opt(mxc.tier)),
        ("error", opt(mxc.error)),
    ])
}

/// The report's "host" object: the revision is the registry DWORD printed as a plain decimal.
#[cfg(windows)]
pub(crate) fn host_json(host: &codemode_sandbox::windows::HostFacts) -> Json {
    obj(vec![
        ("release", text(format!("{:?}", host.info.release))),
        ("displayVersion", opt(host.display_version.clone())),
        ("build", Json::Number(host.info.build.to_string())),
        ("revision", Json::Number(host.info.revision.to_string())),
        ("arch", text(format!("{:?}", host.info.arch))),
        ("edition", opt(host.edition.clone())),
        ("supported", Json::Bool(host.info.precheck().is_ok())),
        ("table", text(host.info.table().name())),
    ])
}

/// The probe observation (K9): the lettered drives with their kinds, which the compiled tested set is checked against.
#[cfg(windows)]
pub(crate) fn probe_json(facts: Option<&codemode_sandbox::windows::ProbeFacts>) -> Json {
    let Some(f) = facts else {
        return Json::Null;
    };
    let drives = f
        .drives
        .iter()
        .map(|(root, kind)| obj(vec![("root", text(root.as_str())), ("type", text(*kind))]));
    let mut types: Vec<&str> = f.drives.iter().map(|(_, kind)| *kind).collect();
    types.sort_unstable();
    types.dedup();
    obj(vec![
        ("drives", Json::Array(drives.collect())),
        ("drive_types", names_of(&types)),
    ])
}

#[cfg(windows)]
fn names_of(items: &[&str]) -> Json {
    Json::Array(items.iter().map(|s| text(*s)).collect())
}

#[cfg(not(windows))]
pub fn run() -> ExitCode {
    let report = obj(vec![
        ("required", names(Policy::P0.required())),
        ("verdict", text("UnsupportedHost")),
    ]);
    emit(report, false)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use codemode_protocol::ErrorCode;
    use codemode_sandbox::windows::{HostFacts, MxcFacts, ProbeFacts, SubtreeScan};
    use codemode_sandbox::{Arch, Capability, HostInfo, WindowsRelease};

    /// AC-13: doctor reports each relay run lock's owner state and deletes nothing; other names are not listed.
    #[test]
    fn run_locks_report_owner_states_without_deleting() {
        use crate::latch::tests::Mem;
        use crate::latch::{Store, write_run_lock};
        let live = "0123456789abcdef0123456789abcdef";
        let ended = "fedcba9876543210fedcba9876543210";
        let mut store = Mem::default();
        write_run_lock(&mut store, live, 10, 100).unwrap();
        write_run_lock(&mut store, ended, 20, 200).unwrap();
        store
            .append("cleanup-uncertain.relay-bad", "garbage\n")
            .unwrap();
        // A valid line whose ID equals a suffix that is not a run ID: unproven, never ended.
        let upper = live.to_uppercase();
        write_run_lock(&mut store, &upper, 30, 300).unwrap();
        store.append("cleanup-uncertain", "x\n").unwrap();
        let before = store.files.clone();
        let report = run_locks(&store, |pid| match pid {
            10 => Ok(Some(100)),
            _ => Ok(None),
        });
        let want = format!(
            r#"[{{"name":"cleanup-uncertain.relay-{upper}","owner":"unproven"}},{{"name":"cleanup-uncertain.relay-{live}","owner":"live"}},{{"name":"cleanup-uncertain.relay-bad","owner":"unproven"}},{{"name":"cleanup-uncertain.relay-{ended}","owner":"ended"}}]"#
        );
        assert_eq!(String::from_utf8(report.to_bytes().unwrap()).unwrap(), want);
        assert_eq!(store.files, before);
    }

    /// m2-followups AC-5 (review F3): the real host serializer prints the revision exactly, next to the key object.
    #[test]
    fn the_report_host_prints_a_five_digit_revision_exactly() {
        use codemode_sandbox::windows::HostFacts;
        use codemode_sandbox::{Arch, HostInfo, WindowsRelease};
        for revision in [9999u32, 10000, 54321, u32::MAX] {
            let host = HostFacts {
                info: HostInfo {
                    release: WindowsRelease::H25H2,
                    build: 26200,
                    revision,
                    arch: Arch::X64,
                },
                display_version: Some("25H2".into()),
                edition: Some("Professional".into()),
            };
            let json = String::from_utf8(host_json(&host).to_bytes().unwrap()).unwrap();
            assert!(
                json.contains(&format!(
                    r#""build":26200,"revision":{revision},"arch":"X64""#
                )),
                "{json}"
            );
            assert!(
                json.contains(r#""displayVersion":"25H2""#)
                    && json.contains(r#""edition":"Professional""#)
            );
            assert!(json.contains(r#""supported":true"#), "{json}");
        }
    }

    fn info(release: WindowsRelease, build: u32, revision: u32, arch: Arch) -> HostFacts {
        HostFacts {
            info: HostInfo {
                release,
                build,
                revision,
                arch,
            },
            display_version: None,
            edition: None,
        }
    }

    /// S5: the report's host.supported is the precheck (build 26100 or later on x64) and host.table is the hint
    /// classification of the native-gate §2 rows; neither depends on the display version.
    #[test]
    fn host_support_rows() {
        let member = |h: &HostFacts, key: &str| {
            let json = String::from_utf8(host_json(h).to_bytes().unwrap()).unwrap();
            let at = json.find(&format!("\"{key}\":")).unwrap() + key.len() + 3;
            json[at..]
                .split([',', '}'])
                .next()
                .unwrap()
                .trim_matches('"')
                .to_owned()
        };
        for (release, build, floor) in [
            (WindowsRelease::H24H2, 26100, 9278),
            (WindowsRelease::H25H2, 26200, 9278),
            (WindowsRelease::H26H2, 26300, 9550),
        ] {
            let at = info(release, build, floor, Arch::X64);
            assert_eq!(member(&at, "supported"), "true", "{release:?}");
            assert_eq!(member(&at, "table"), "listed");
            // Below the table floor the precheck still passes: the probe decides, the table only hints.
            let below = info(release, build, floor - 1, Arch::X64);
            assert_eq!(member(&below, "supported"), "true", "{release:?}");
            assert_eq!(member(&below, "table"), "below_floor");
            for revision in [9999, 10000, 54321] {
                let host = info(release, build, revision.max(floor), Arch::X64);
                assert_eq!(member(&host, "supported"), "true", "{release:?} {revision}");
            }
            let arm = info(release, build, floor, Arch::Arm64);
            assert_eq!(member(&arm, "supported"), "false", "{release:?}");
        }
        // A later family passes the precheck and is only unlisted; below 26100 and an unread build do not pass.
        let later = info(WindowsRelease::Other, 26400, 60000, Arch::X64);
        assert_eq!(member(&later, "supported"), "true");
        assert_eq!(member(&later, "table"), "unlisted");
        let old = info(WindowsRelease::Other, 26099, 60000, Arch::X64);
        assert_eq!(member(&old, "supported"), "false");
        let none = info(WindowsRelease::Other, 0, 0, Arch::Other);
        assert_eq!(member(&none, "supported"), "false");
        assert_eq!(member(&none, "table"), "unlisted");
    }

    fn seen() -> Seen {
        Seen {
            host: info(WindowsRelease::H25H2, 26200, 9278, Arch::X64),
            mxc: MxcFacts {
                psec_api_present: true,
                deny_paths: true,
                tier: None,
                error: None,
            },
            probe: Some(ProbeFacts {
                drives: vec![(r"C:\".to_owned(), "fixed")],
                ..ProbeFacts::default()
            }),
            observed: vec![
                Capability::ChildProcessDeny,
                Capability::ProcessMemoryLimit,
                Capability::KillOnHostExit,
                Capability::SafeImageLoading,
            ],
            probe_ok: true,
            state_root: Some(std::path::PathBuf::from(r"C:\t")),
            state_root_ok: true,
            scan: Ok(SubtreeScan {
                entries: 7,
                reparse_skipped: 1,
                reparse_entries: vec![(r"readonly0\l".to_owned(), String::new())],
                modifiable_entries: vec![(r"readonly1\m".to_owned(), String::new())],
                ..SubtreeScan::default()
            }),
            took_ms: 12,
            blocking: None,
            run_locks: Json::Array(Vec::new()),
            run_dirs: Some(0),
            image_entries: Some(0),
            install: obj(vec![
                ("localAppData", text("match")),
                ("keptVersions", Json::Number("1".to_owned())),
                ("leftovers", Json::Number("0".to_owned())),
            ]),
        }
    }

    fn text_of(json: &Json) -> String {
        String::from_utf8(json.to_bytes().unwrap()).unwrap()
    }

    /// K9: the members of the report, the removed ones absent, and the verdict order of the first failing closed code.
    #[test]
    fn report_members() {
        let (json, verdict) = report(&seen());
        assert_eq!(verdict, Ok(()));
        let Json::Object(pairs) = &json else {
            panic!("{json:?}")
        };
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "version",
                "host",
                "osCheck",
                "mxc",
                "probe",
                "required",
                "observedPerRun",
                "missing",
                "cleanupLatch",
                "runLocks",
                "runDirs",
                "imageContainerEntries",
                "install",
                "stateRoot",
                "stateRootOk",
                "denyScan",
                "verdict"
            ]
        );
        let json = text_of(&json);
        for removed in [
            "staleGateRow",
            "subtreeRecheck",
            "key",
            "gate_table",
            "sha256",
            "reason\":null",
        ] {
            assert!(!json.contains(removed), "{removed}");
        }
        assert!(json.contains(r#""verdict":"Ready""#));
        assert!(json.contains(
            r#""runLocks":[],"runDirs":0,"imageContainerEntries":0,"install":{"localAppData":"match","keptVersions":1,"leftovers":0},"stateRoot":"C:\\t","stateRootOk":true"#
        ));
        // The count is not part of the verdict: leftover directories or an uncountable `runs` still read Ready.
        for run_dirs in [Some(3), None] {
            let mut s = seen();
            s.run_dirs = run_dirs;
            let (json, verdict) = report(&s);
            assert_eq!(verdict, Ok(()));
            let want = run_dirs.map_or("null".to_owned(), |n| n.to_string());
            assert!(text_of(&json).contains(&format!(r#""runDirs":{want},"#)));
        }
        // Leftover image entries are only reported.
        for entries in [Some(2), None] {
            let mut s = seen();
            s.image_entries = entries;
            let (json, verdict) = report(&s);
            assert_eq!(verdict, Ok(()));
            let want = entries.map_or("null".to_owned(), |n| n.to_string());
            assert!(text_of(&json).contains(&format!(r#""imageContainerEntries":{want},"#)));
        }
        assert!(
            json.contains(
                r#""denyScan":{"ok":true,"entries":7,"denied":2,"reparse":1,"took_ms":12}"#
            )
        );
        assert!(
            json.contains(r#""drives":[{"root":"C:\\","type":"fixed"}],"drive_types":["fixed"]"#)
        );

        // An unresolved state root is null and not ok; the scan reasons map to the closed names.
        let mut s = seen();
        s.state_root = None;
        s.state_root_ok = false;
        let (json, verdict) = report(&s);
        assert!(text_of(&json).contains(r#""stateRoot":null,"stateRootOk":false"#));
        assert_eq!(verdict, Err(ErrorCode::PolicyNotEnforceable));
        for (error, reason) in [
            (
                std::io::Error::from(std::io::ErrorKind::TimedOut),
                "TimedOut",
            ),
            (
                std::io::Error::from(std::io::ErrorKind::QuotaExceeded),
                "TooLarge",
            ),
            (std::io::Error::from_raw_os_error(5), "Unreadable"),
        ] {
            let mut s = seen();
            s.scan = Err(error);
            let (json, verdict) = report(&s);
            assert!(
                text_of(&json)
                    .contains(&format!(r#""denyScan":{{"ok":false,"reason":"{reason}"}}"#)),
                "{reason}"
            );
            assert_eq!(verdict, Err(ErrorCode::PolicyNotEnforceable));
        }

        // The first failing code: host, capabilities (or the probe observation), locks, then the state and the scan.
        let mut worst = seen();
        worst.host = info(WindowsRelease::Other, 0, 0, Arch::Other);
        worst.observed.clear();
        worst.probe_ok = false;
        worst.blocking = Some(vec!["cleanup-uncertain".to_owned()]);
        worst.state_root_ok = false;
        worst.scan = Err(std::io::ErrorKind::TimedOut.into());
        let code = |s: &Seen| report(s).1;
        assert_eq!(code(&worst), Err(ErrorCode::UnsupportedHost));
        worst.host = seen().host;
        assert_eq!(code(&worst), Err(ErrorCode::MissingCapability));
        worst.observed = seen().observed;
        assert_eq!(code(&worst), Err(ErrorCode::MissingCapability));
        worst.probe_ok = true;
        assert_eq!(code(&worst), Err(ErrorCode::CleanupFailed));
        worst.blocking = None;
        assert_eq!(code(&worst), Err(ErrorCode::PolicyNotEnforceable));
        let (json, _) = report(&worst);
        assert!(text_of(&json).contains(r#""cleanupLatch":null"#));

        // A tested-kind or image-lock refusal is a missing capability even when every capability is observed.
        let mut s = seen();
        s.probe_ok = false;
        assert_eq!(code(&s), Err(ErrorCode::MissingCapability));
    }

    /// S5: `osCheck` reads host and probe facts only: a refused probe carries the hint, a refused precheck skips the
    /// probe, and a stale lock or a bad state root leave it ready while the verdict refuses.
    #[test]
    fn os_check_rows() {
        let check = |s: &Seen| {
            let (json, verdict) = report(s);
            let Json::Object(pairs) = &json else { panic!() };
            let os = pairs
                .iter()
                .find(|(k, _)| k == "osCheck")
                .unwrap()
                .1
                .clone();
            (text_of(&os), verdict)
        };
        let ready = r#"{"precheck":null,"probe":"ready","hint":null}"#;
        assert_eq!(check(&seen()), (ready.to_owned(), Ok(())));

        let mut s = seen();
        s.observed.clear();
        assert_eq!(
            check(&s),
            (
                r#"{"precheck":null,"probe":"MissingCapability","hint":"install_latest_cumulative_update"}"#
                    .to_owned(),
                Err(ErrorCode::MissingCapability)
            )
        );
        let mut s = seen();
        s.probe_ok = false;
        assert_eq!(
            check(&s).0,
            check(&{
                let mut o = seen();
                o.observed.clear();
                o
            })
            .0
        );

        for refuse in [
            |s: &mut Seen| s.blocking = Some(vec!["cleanup-uncertain".to_owned()]),
            |s: &mut Seen| s.state_root_ok = false,
            |s: &mut Seen| s.scan = Err(std::io::ErrorKind::TimedOut.into()),
        ] {
            let mut s = seen();
            refuse(&mut s);
            let (os, verdict) = check(&s);
            assert_eq!(os, ready);
            assert!(verdict.is_err());
        }

        for (build, arch, name) in [
            (26099, Arch::X64, "os_too_old"),
            (26200, Arch::Arm64, "arch_not_x64"),
            (0, Arch::Other, "os_unreadable"),
        ] {
            let mut s = seen();
            s.host = info(WindowsRelease::Other, build, 99999, arch);
            assert_eq!(
                check(&s),
                (
                    format!(r#"{{"precheck":"{name}","probe":"skipped","hint":null}}"#),
                    Err(ErrorCode::UnsupportedHost)
                )
            );
        }
        // A listed family below its floor hints even when the probe is ready; the table never refuses.
        let mut s = seen();
        s.host = info(WindowsRelease::H25H2, 26200, 9277, Arch::X64);
        assert_eq!(
            check(&s),
            (
                r#"{"precheck":null,"probe":"ready","hint":"install_latest_cumulative_update"}"#
                    .to_owned(),
                Ok(())
            )
        );
    }
}

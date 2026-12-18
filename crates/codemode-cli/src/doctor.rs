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
    use codemode_sandbox::windows::{WindowsBackend, host_facts, mxc_facts};

    let host = host_facts();
    let mxc = mxc_facts();
    let required = Policy::P0.required();
    let mut backend = WindowsBackend::new();
    // D-4: 실행별 관측분과 관문 인정표 행을 함께 봐야 기능을 인정한다.
    let observed = backend.capabilities();
    let row = backend.gate_row();
    let probe = probe_json(backend.probe_facts());
    let credited = codemode_sandbox::credited(&observed, row == Some(true));
    let missing: Vec<_> = required.iter().filter(|c| !credited.contains(c)).collect();
    // Sandbox::probe와 같은 판정을 쓰되 이미지를 다시 잠가 해시하지 않는다.
    let supported = host.info.is_supported();
    let verdict = codemode_sandbox::admit(supported, &observed, row, required, true);
    let latch = crate::latch::current();
    let verdict = latch_verdict(verdict, latch.is_some());
    // plan §2-23 a·h: 행이 일치했으면 새 읽기 전용 하위 트리 검사의 판정 해시를 행과 비교하고, 다르면 stale-gate-row에
    // 한 번 덧붙인다(재시도 없음). 쓰지 못하면 비0으로 끝난다. 잠금이 이미 있으면 probe가 행을 쓰지 않는다.
    let stale = backend.row_verdict_sha256().map(|row| {
        let fresh = codemode_sandbox::windows::subtree_dacl_scan().and_then(|s| s.verdict_sha256());
        let key = backend.probe_facts().and_then(|f| f.key.clone());
        recheck(row, fresh, |row, fresh| {
            let key = key
                .as_ref()
                .ok_or_else(|| std::io::Error::other("no key"))?;
            let line = codemode_sandbox::windows::stale_line(key, row, fresh, crate::latch::now());
            codemode_sandbox::windows::append_stale(&line)
        })
    });
    let verdict = stale_verdict(verdict, stale.as_ref());
    let report = obj(vec![
        ("host", host_json(&host)),
        ("mxc", mxc_json(&mxc)),
        ("probe", probe),
        ("required", names(required)),
        ("observedPerRun", names(&observed)),
        ("missing", names(&missing)),
        (
            "cleanupLatch",
            latch.map_or(Json::Null, |found| {
                Json::Array(found.into_iter().map(text).collect())
            }),
        ),
        (
            "staleGateRow",
            Json::Bool(codemode_sandbox::windows::stale_latched()),
        ),
        ("subtreeRecheck", stale.map_or(Json::Null, |r| r.json())),
        (
            "runLocks",
            crate::latch::Dir::runs().map_or(Json::Null, |store| run_locks(&store, running_since)),
        ),
        (
            "verdict",
            text(match &verdict {
                Ok(_) => "Ready".to_owned(),
                Err(code) => format!("{code:?}"),
            }),
        ),
    ]);
    emit(report, verdict.is_ok())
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

/// The creation time of the running process with pid; None when none runs.
#[cfg(windows)]
fn running_since(pid: u32) -> std::io::Result<Option<u64>> {
    use codemode_sandbox::windows::{observe_process, process_state};
    let Some(process) = observe_process(pid)? else {
        return Ok(None);
    };
    Ok(match process_state(&process)? {
        (created, None) => Some(created),
        (_, Some(_)) => None,
    })
}

/// doctor의 행 재검사 결과(plan §2-23 a·h).
#[cfg(windows)]
#[derive(Debug, PartialEq)]
enum Recheck {
    /// 새 검사의 판정 해시가 행과 같다.
    Same,
    /// 새 검사가 실패해 비교하지 못했다(차이가 아니다).
    Unproven,
    /// 다르다. written은 stale-gate-row 덧붙이기 성공 여부다.
    Stale { written: bool },
}

#[cfg(windows)]
impl Recheck {
    fn json(&self) -> Json {
        match self {
            Recheck::Same => obj(vec![("same", Json::Bool(true))]),
            Recheck::Unproven => obj(vec![("same", Json::Null)]),
            Recheck::Stale { written } => obj(vec![
                ("same", Json::Bool(false)),
                ("stale_latch_written", Json::Bool(*written)),
                ("stale_latch_write_failed", Json::Bool(!written)),
            ]),
        }
    }
}

/// 차이가 있으면(잠금을 썼든 못 썼든) 이후 실행이 모두 거부되므로 MissingCapability로 비0 종료한다. 새 검사가 실패해
/// 비교하지 못했으면 행이 아직 맞는지 증명하지 못했으므로 Ready가 아니다(PolicyNotEnforceable, 잠금 없음).
#[cfg(windows)]
fn stale_verdict(
    verdict: Result<(), codemode_protocol::ErrorCode>,
    stale: Option<&Recheck>,
) -> Result<(), codemode_protocol::ErrorCode> {
    match stale {
        Some(Recheck::Stale { .. }) => Err(codemode_protocol::ErrorCode::MissingCapability),
        Some(Recheck::Unproven) => {
            verdict.and(Err(codemode_protocol::ErrorCode::PolicyNotEnforceable))
        }
        _ => verdict,
    }
}

/// 행 판정 해시와 새 검사 판정 해시를 비교한다. 다르면 append를 한 번만 부른다.
#[cfg(windows)]
fn recheck(
    row: &str,
    fresh: std::io::Result<String>,
    append: impl FnOnce(&str, &str) -> std::io::Result<()>,
) -> Recheck {
    match fresh {
        Ok(fresh) if fresh == row => Recheck::Same,
        Ok(fresh) => Recheck::Stale {
            written: append(row, &fresh).is_ok(),
        },
        Err(_) => Recheck::Unproven,
    }
}

/// plan §2-22 a: 회수 잠금이 있으면 모든 실행이 생성 전 CleanupFailed로 거부되므로 doctor도 그 판정을 보고한다.
#[cfg(windows)]
fn latch_verdict(
    verdict: Result<(), codemode_protocol::ErrorCode>,
    latched: bool,
) -> Result<(), codemode_protocol::ErrorCode> {
    if latched {
        Err(codemode_protocol::ErrorCode::CleanupFailed)
    } else {
        verdict
    }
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
        ("supported", Json::Bool(host.info.is_supported())),
    ])
}

/// probe 관측: 키(인정표 행 key와 같은 형식)·이미지 해시·문자 드라이브·표 SHA-256·행 일치와 불일치 이유.
#[cfg(windows)]
pub(crate) fn probe_json(facts: Option<&codemode_sandbox::windows::ProbeFacts>) -> Json {
    let Some(f) = facts else {
        return Json::Null;
    };
    let number = |n: u32| Json::Number(n.to_string());
    let key = f.key.as_ref().map_or(Json::Null, |k| {
        obj(vec![
            ("cli_sha256", text(k.cli_sha256.as_str())),
            ("worker_sha256", text(k.worker_sha256.as_str())),
            ("release", text(k.release.as_str())),
            ("build", number(k.build)),
            ("revision", number(k.revision)),
            ("arch", text(k.arch.as_str())),
        ])
    });
    let drives = f
        .drives
        .iter()
        .map(|(root, kind)| obj(vec![("root", text(root.as_str())), ("type", text(*kind))]));
    let mut types: Vec<&str> = f.drives.iter().map(|(_, kind)| *kind).collect();
    types.sort_unstable();
    types.dedup();
    obj(vec![
        ("key", key),
        ("cli_sha256", opt(f.cli_sha256.clone())),
        ("worker_sha256", opt(f.worker_sha256.clone())),
        ("drives", Json::Array(drives.collect())),
        ("drive_types", names_of(&types)),
        ("gate_table_sha256", opt(f.table_sha256.clone())),
        ("row_matched", Json::Bool(f.row_matched)),
        ("reason", opt(f.reason)),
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

    /// m2-followups AC-5: the key object of the doctor report (and of the conformance report that reuses it) prints
    /// the revision as a plain decimal of any length.
    #[test]
    fn the_report_key_prints_a_five_digit_revision_exactly() {
        use codemode_sandbox::windows::{Key, ProbeFacts};
        for revision in [9999u32, 10000, 54321] {
            let facts = ProbeFacts {
                key: Some(Key {
                    cli_sha256: "a".repeat(64),
                    worker_sha256: "b".repeat(64),
                    release: "25H2".into(),
                    build: 26200,
                    revision,
                    arch: "x64".into(),
                }),
                ..ProbeFacts::default()
            };
            let json = String::from_utf8(probe_json(Some(&facts)).to_bytes().unwrap()).unwrap();
            assert!(
                json.contains(&format!(
                    r#""build":26200,"revision":{revision},"arch":"x64""#
                )),
                "{revision}"
            );
        }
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

    /// plan §2-22 a: 잠금이 있으면 probe 판정과 무관하게 CleanupFailed다.
    #[test]
    fn a_cleanup_latch_turns_the_doctor_verdict_into_cleanup_failed() {
        assert_eq!(latch_verdict(Ok(()), true), Err(ErrorCode::CleanupFailed));
        assert_eq!(
            latch_verdict(Err(ErrorCode::UnsupportedHost), true),
            Err(ErrorCode::CleanupFailed)
        );
        assert_eq!(latch_verdict(Ok(()), false), Ok(()));
        assert_eq!(
            latch_verdict(Err(ErrorCode::MissingCapability), false),
            Err(ErrorCode::MissingCapability)
        );
    }

    /// plan §2-23 a·h: doctor는 새 검사 판정 해시가 행과 다르면 잠금을 한 번 덧붙이고(재시도 없음) 비0으로 끝난다.
    /// 쓰기 실패는 stale_latch_write_failed로 보고한다. 같거나 검사하지 못했으면 덧붙이지 않는다.
    #[test]
    fn a_doctor_recheck_mismatch_appends_the_stale_latch_once() {
        let mut calls = Vec::new();
        let same = recheck("h", Ok("h".into()), |_, _| {
            calls.push(());
            Ok(())
        });
        assert_eq!(same, Recheck::Same);
        let unproven = recheck("h", Err(std::io::Error::other("scan")), |_, _| {
            calls.push(());
            Ok(())
        });
        assert_eq!(unproven, Recheck::Unproven);
        assert!(calls.is_empty());
        let mut seen = Vec::new();
        let written = recheck("h", Ok("i".into()), |row, fresh| {
            seen.push((row.to_owned(), fresh.to_owned()));
            Ok(())
        });
        assert_eq!(written, Recheck::Stale { written: true });
        assert_eq!(seen, [("h".to_owned(), "i".to_owned())]);
        let mut tries = 0;
        let failed = recheck("h", Ok("i".into()), |_, _| {
            tries += 1;
            Err(std::io::Error::other("disk"))
        });
        assert_eq!(failed, Recheck::Stale { written: false });
        assert_eq!(tries, 1);
        let report = failed.json();
        assert_eq!(
            report.to_bytes().unwrap(),
            br#"{"same":false,"stale_latch_written":false,"stale_latch_write_failed":true}"#
        );
        for stale in [&failed, &written] {
            assert_eq!(
                stale_verdict(Ok(()), Some(stale)),
                Err(ErrorCode::MissingCapability)
            );
        }
        assert_eq!(stale_verdict(Ok(()), Some(&Recheck::Same)), Ok(()));
        // 리뷰: 재검사 실패는 Ready를 남기지 않는다(비0 종료). 이미 거부된 판정은 그대로 둔다.
        assert_eq!(
            stale_verdict(Ok(()), Some(&Recheck::Unproven)),
            Err(ErrorCode::PolicyNotEnforceable)
        );
        assert_eq!(
            stale_verdict(Err(ErrorCode::CleanupFailed), Some(&Recheck::Unproven)),
            Err(ErrorCode::CleanupFailed)
        );
        assert_eq!(stale_verdict(Ok(()), None), Ok(()));
    }
}

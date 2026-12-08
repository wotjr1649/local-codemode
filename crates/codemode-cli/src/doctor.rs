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
    let report = obj(vec![
        (
            "host",
            obj(vec![
                ("release", text(format!("{:?}", host.info.release))),
                ("displayVersion", opt(host.display_version)),
                ("build", Json::Number(host.info.build.to_string())),
                ("revision", Json::Number(host.info.revision.to_string())),
                ("arch", text(format!("{:?}", host.info.arch))),
                ("edition", opt(host.edition)),
                ("supported", Json::Bool(host.info.is_supported())),
            ]),
        ),
        ("mxc", mxc_json(&mxc)),
        ("probe", probe),
        ("required", names(required)),
        ("observedPerRun", names(&observed)),
        ("missing", names(&missing)),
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

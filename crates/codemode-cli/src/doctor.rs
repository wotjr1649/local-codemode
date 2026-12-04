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
    use codemode_sandbox::windows::{WindowsBackend, host_facts, mxc_facts};
    use codemode_sandbox::{Backend, Sandbox};

    let host = host_facts();
    let mxc = mxc_facts();
    let required = Policy::P0.required();
    let mut backend = WindowsBackend::new();
    let available = backend.capabilities();
    let missing: Vec<_> = required.iter().filter(|c| !available.contains(c)).collect();
    let verdict = Sandbox::new(backend).probe(required);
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
        (
            "mxc",
            obj(vec![
                ("psecApiPresent", Json::Bool(mxc.psec_api_present)),
                ("denyPaths", Json::Bool(mxc.deny_paths)),
                ("tier", opt(mxc.tier)),
                ("error", opt(mxc.error)),
            ]),
        ),
        ("required", names(required)),
        ("missing", names(&missing)),
        (
            "verdict",
            text(match &verdict {
                Ok(_) => "Ready".to_owned(),
                Err(error) => format!("{:?}", error.code),
            }),
        ),
    ]);
    emit(report, verdict.is_ok())
}

#[cfg(not(windows))]
pub fn run() -> ExitCode {
    let report = obj(vec![
        ("required", names(Policy::P0.required())),
        ("verdict", text("UnsupportedHost")),
    ]);
    emit(report, false)
}

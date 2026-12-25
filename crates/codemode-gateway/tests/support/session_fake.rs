//! The in-memory session server of P4b S9: scripted legacy-session behaviors for the connector seam of `remote.rs`,
//! built on the steps of `learn_fake.rs` (one step per dial, no socket, nothing leaves the process). It assigns, ignores
//! and expires (404) sessions, answers in JSON or SSE and answers as 2025-03-26, 2025-06-18, 2025-11-25 or 2026-07-28;
//! what a request carried is read back from the fake's own log.
//!
//! Request vectors under `tests/vectors/session/` are checked as a whole set against the owner-approved table below
//! before any read, like the Learn vectors.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{Value, json};

use super::learn_fake::{Step, head_of, sha256, vector as learn_vector};

/// A session ID no output may ever hold.
pub const CANARY: &str = "sess-canary-7c41d9e2";

/// The owner-approved session vectors and the SHA-256 of each.
const APPROVED: [(&str, &str); 8] = [
    (
        "README.md",
        "226d736113eb61c8e0749ee29e99e1ae5afd19c1dd1fc2fadee69b9a22c47bae",
    ),
    (
        "request/1-initialize.http",
        "aed6bcbb4bb675341e7f796c459359cf8e89d839e5e9b74a0e51fb21574154c8",
    ),
    (
        "request/2-initialized-2025-11-25.http",
        "f0a3eab9ac78fee861c60628162d6fe0cdda5e97716fc081b8f08de335700499",
    ),
    (
        "request/3-call-2025-11-25.http",
        "7c0b766c8cfe1c0c45598a50208f8d21cf24f6ea7ef12e81b71b1f495ddd4112",
    ),
    (
        "request/4-resume-get-2025-11-25.http",
        "d6f309996768c220c0f701096d85763a5d1d9bf79b40e11a06b081d999a23f43",
    ),
    (
        "request/5-list-2025-06-18-no-session.http",
        "0d325c66b8b07bb8bac0481276b4657d3180a67993bcb6c978460c38b559a7a4",
    ),
    (
        "request/6-initialized-2025-03-26.http",
        "038620714fe609e2af93305a40413f8c00636646c84490780465f988a224cbcd",
    ),
    (
        "request/7-call-2025-03-26.http",
        "affbc5608762416b936855f511d36600dcc4c1ce26d185b4bf7ff5e42d64bf96",
    ),
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/session")
}

fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("vector directory") {
        let path = entry.expect("vector entry").path();
        if path.is_dir() {
            walk(base, &path, out);
        } else {
            let rel = path.strip_prefix(base).unwrap().to_string_lossy();
            out.push(rel.replace('\\', "/"));
        }
    }
}

/// Checks the whole vector directory against [`APPROVED`] once: a changed, missing or unlisted file panics.
fn verify() {
    static CHECKED: OnceLock<()> = OnceLock::new();
    CHECKED.get_or_init(|| {
        let base = root();
        let mut found = Vec::new();
        walk(&base, &base, &mut found);
        found.sort();
        let mut listed: Vec<&str> = APPROVED.iter().map(|(f, _)| *f).collect();
        listed.sort_unstable();
        assert_eq!(
            found, listed,
            "the vector directory is not the approved set"
        );
        for (file, hash) in APPROVED {
            let bytes =
                std::fs::read(base.join(file)).unwrap_or_else(|e| panic!("vector {file}: {e}"));
            assert_eq!(
                sha256(&bytes),
                hash,
                "vector {file} differs from its approved hash"
            );
        }
    });
}

/// The bytes of one vector file, by path under `tests/vectors/session/`, after the directory check.
pub fn vector(rel: &str) -> Vec<u8> {
    verify();
    assert!(
        APPROVED.iter().any(|(f, _)| *f == rel),
        "{rel} is not an approved vector"
    );
    std::fs::read(root().join(rel)).unwrap_or_else(|e| panic!("vector {rel}: {e}"))
}

/// A complete JSON reply with `Content-Length`.
pub fn json_reply(status: &str, extra: &[&str], body: &str) -> Vec<u8> {
    let len = format!("Content-Length: {}", body.len());
    let mut headers = vec!["Content-Type: application/json", len.as_str()];
    headers.extend_from_slice(extra);
    let mut out = head_of(status, &headers);
    out.extend_from_slice(body.as_bytes());
    out
}

/// The 405 with no body that tells a client the server does not know `server/discover`.
pub fn legacy_405() -> Step {
    Step::Raw(head_of("405 Method Not Allowed", &["Content-Length: 0"]))
}

/// A bare status with no body.
pub fn status(line: &str) -> Step {
    Step::Raw(head_of(line, &["Content-Length: 0"]))
}

/// The answer to `initialize`: revision `version`, and `session` as the `Mcp-Session-Id` header lines to send.
pub fn init_reply(version: &str, session: &[&str]) -> Step {
    let version = version.to_owned();
    let headers: Vec<String> = session
        .iter()
        .map(|s| format!("Mcp-Session-Id: {s}"))
        .collect();
    Step::Answer(Box::new(move |req| {
        let body = json!({"jsonrpc": "2.0", "id": req["id"], "result": {
            "protocolVersion": version,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-session", "version": "1"}
        }})
        .to_string();
        let extra: Vec<&str> = headers.iter().map(String::as_str).collect();
        json_reply("200 OK", &extra, &body)
    }))
}

/// The three steps of a legacy start: the 405 to the discover, the `initialize` answer, the 202 to `initialized`.
pub fn start(version: &str, session: Option<&str>) -> Vec<Step> {
    let ids: Vec<&str> = session.into_iter().collect();
    vec![
        legacy_405(),
        init_reply(version, &ids),
        status("202 Accepted"),
    ]
}

/// An answer from a Learn rpc vector (`tools-list`, `call-text`) as one JSON reply.
pub fn rpc(name: &str) -> Step {
    let template = String::from_utf8(learn_vector(&format!("rpc/{name}.json"))).unwrap();
    Step::Answer(Box::new(move |req| {
        let body = template.replace("\"@id\"", &req["id"].to_string());
        json_reply("200 OK", &[], &body)
    }))
}

/// An SSE stream that carries `prefix` (raw event text) and then, for `name`, the final reply; it closes after it.
pub fn sse_final(prefix: &str, name: &str) -> Step {
    let template = String::from_utf8(learn_vector(&format!("rpc/{name}.json"))).unwrap();
    let prefix = prefix.to_owned();
    Step::Answer(Box::new(move |req| {
        let body = template.replace("\"@id\"", &req["id"].to_string());
        let value: Value = serde_json::from_str(&body).unwrap();
        let mut out = head_of("200 OK", &["Content-Type: text/event-stream"]);
        out.extend_from_slice(format!("{prefix}data: {value}\n\n").as_bytes());
        out
    }))
}

/// The id of the POST a resume answers: a GET carries no body, so the fake notes the id of the POST it was cut for.
pub type Ids = std::sync::Arc<std::sync::Mutex<Value>>;

/// A cut SSE stream (like [`sse_cut`]) that notes the id of the request it answers in `ids`.
pub fn cut_noting(events: &str, ids: &Ids) -> Step {
    let mut out = head_of("200 OK", &["Content-Type: text/event-stream"]);
    out.extend_from_slice(events.as_bytes());
    let ids = ids.clone();
    Step::Answer(Box::new(move |req| {
        *ids.lock().unwrap() = req["id"].clone();
        out
    }))
}

/// The SSE stream that finishes a resumed request: `prefix` and then the reply `name` under the id `cut_noting` noted.
pub fn resumed(ids: &Ids, prefix: &str, name: &str) -> Step {
    let template = String::from_utf8(learn_vector(&format!("rpc/{name}.json"))).unwrap();
    let (ids, prefix) = (ids.clone(), prefix.to_owned());
    Step::Answer(Box::new(move |_| {
        let id = ids.lock().unwrap().clone();
        let value: Value =
            serde_json::from_str(&template.replace("\"@id\"", &id.to_string())).unwrap();
        let mut out = head_of("200 OK", &["Content-Type: text/event-stream"]);
        out.extend_from_slice(format!("{prefix}data: {value}\n\n").as_bytes());
        out
    }))
}

/// An SSE stream of `events` that closes with no reply (a cut stream).
pub fn sse_cut(events: &str) -> Step {
    let mut out = head_of("200 OK", &["Content-Type: text/event-stream"]);
    out.extend_from_slice(events.as_bytes());
    Step::Raw(out)
}

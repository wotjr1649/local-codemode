//! The check of a Codex version before its App Server is used. One fixed script goes through the original App Server, with
//! a stand-in for the model on loopback: it has to run here, call a tool of the app and give the answer back. A version
//! that keeps scripts in its own engine, or speaks another protocol, is found out before a user's script is sent.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{TcpListener, TcpStream};

use super::host::{Host, unique};
use super::os;
use super::server::{attend, command};
use super::setup::Places;
use crate::exec::Engine;
use crate::job::{JobProvider, SelfJob};
use crate::run::CoreLaunch;

const LIMIT: Duration = Duration::from_secs(20);
/// One request of the App Server to the model; it holds the instructions and the tools.
const MAX_REQUEST: usize = 16 * 1024 * 1024;
const TOOL: &str = "local_codemode_check";
const CALL: &str = "call_local_codemode_check";

const FAILED: &str = "a test script did not run in local-codemode with this Codex version, so nothing was started; \
    run 'codemode-gateway codex start' to try again, or update local-codemode. Until then codex works without scripts";

/// Whether the version passed; false when `stop` came first.
pub async fn check(
    install: PathBuf,
    codex: &Path,
    places: &Places,
    stop: impl Future<Output = ()>,
) -> Result<bool, &'static str> {
    let home = places.check();
    // What cannot be deleted is not used either: the folder has to be a new one.
    let _ = fs::remove_dir_all(&home);
    let stopped = Cell::new(false);
    let stop = async {
        stop.await;
        stopped.set(true);
    };
    let passed = match fs::create_dir(&home) {
        Ok(()) => run(install, codex, places, &home, stop).await,
        Err(_) => None,
    };
    let _ = fs::remove_dir_all(&home);
    match passed {
        _ if stopped.get() => Ok(false),
        Some(true) => Ok(true),
        _ => Err(FAILED),
    }
}

/// The answer alone would also come from an engine of the app.
fn passes(answered: bool, here: u64) -> bool {
    answered && here == 1
}

async fn run(
    install: PathBuf,
    codex: &Path,
    places: &Places,
    home: &Path,
    stop: impl Future<Output = ()>,
) -> Option<bool> {
    let list: Value = serde_json::from_slice(&fs::read(places.scripts()).ok()?).ok()?;
    let slug = list["models"][0]["slug"].as_str()?;
    let (listener, address) = os::listen().ok()?;
    let (model, at) = os::listen().ok()?;
    let mut command = command(codex, "stdio://", address.port(), &places.scripts())?;
    // Nothing of the user's is read: neither a sign-in, a key nor another place of Codex's files.
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_uppercase();
        if upper.starts_with("CODEX_") || upper.starts_with("OPENAI_") {
            command.env_remove(name);
        }
    }
    command
        // Plugins would be fetched into the new home. A setting of the whole PC may name an exporter.
        .args(["-c", "features.plugins=false", "-c", "analytics.enabled=false"])
        .args(["-c", "otel.exporter=\"none\"", "-c", "otel.trace_exporter=\"none\""])
        .args(["-c", "otel.metrics_exporter=\"none\"", "-c", "model_provider=\"check\"", "-c"])
        .arg(format!(
            "model_providers.check={{name=\"check\",base_url=\"http://{at}/v1\",wire_api=\"responses\"}}"
        ))
        .current_dir(home)
        .env("CODEX_HOME", home)
        .env("NO_PROXY", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        // The discard port: a request that does not go to loopback fails at once.
        command.env(name, "http://127.0.0.1:9");
    }
    let mut child = command.spawn().ok()?;
    if !child.raw_handle().is_some_and(|child| SelfJob.holds(child)) {
        return None;
    }
    let (to, from) = (child.stdin.take()?, BufReader::new(child.stdout.take()?));
    let id = child.id()?;
    let host = Host::new(Engine::new(CoreLaunch::Exe(install), Arc::new(SelfJob)));
    let mut answered = false;
    let talk = async {
        let talk = talk(to, from, &model, id, slug, home);
        tokio::select! {
            said = tokio::time::timeout(LIMIT, talk) => answered = said.ok().flatten() == Some(true),
            () = stop => {}
        }
    };
    // It ends the child and waits for that, whatever ended the talk.
    attend(listener, address, child, host.clone(), talk).await;
    Some(passes(answered, host.answered()))
}

/// Plays the client and the model of one turn. Whether the model got what the app's tool said.
async fn talk(
    mut to: impl AsyncWrite + Unpin,
    from: impl AsyncBufRead + Unpin,
    model: &TcpListener,
    app: u32,
    slug: &str,
    home: &Path,
) -> Option<bool> {
    // Only the tool says it, so it is in no request before the script has run.
    let word = format!("{:016x}", unique());
    let requests = [
        json!({"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": "local-codemode", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}}}),
        json!({"id": 2, "method": "thread/start", "params": {
            "model": slug, "cwd": home, "approvalPolicy": "never", "sandbox": "read-only", "ephemeral": true,
            "dynamicTools": [{"type": "function", "name": TOOL, "description": "Check.",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}}]}}),
    ];
    send(&mut to, &requests[0]).await?;
    let mut lines = from.lines();
    let mut answered = false;
    loop {
        tokio::select! {
            accepted = model.accept() => {
                let (mut io, from) = accepted.ok()?;
                if os::owner(from, model.local_addr().ok()?) == Some(app) {
                    answered |= reply(&mut io, &word).await.unwrap_or(false);
                }
            }
            line = lines.next_line() => {
                let message: Value = serde_json::from_str(&line.ok()??).ok()?;
                match (message["id"].as_u64(), message["method"].as_str()) {
                    (Some(id), Some("item/tool/call")) if message["params"]["tool"] == TOOL => {
                        let said = json!([{"type": "inputText", "text": word}]);
                        send(&mut to, &json!({"id": id, "result": {"contentItems": said, "success": true}})).await?;
                    }
                    (Some(_), None) if message.get("result").is_none() => return None,
                    (Some(1), None) => {
                        send(&mut to, &json!({"method": "initialized"})).await?;
                        send(&mut to, &requests[1]).await?;
                    }
                    (Some(2), None) => {
                        let thread = &message["result"]["thread"]["id"];
                        let input = json!([{"type": "text", "text": "check"}]);
                        let params = json!({"threadId": thread, "input": input});
                        send(&mut to, &json!({"id": 3, "method": "turn/start", "params": params})).await?;
                    }
                    (None, Some("turn/completed")) => return Some(answered),
                    _ => {}
                }
            }
        }
    }
}

async fn send(to: &mut (impl AsyncWrite + Unpin), message: &Value) -> Option<()> {
    to.write_all(format!("{message}\n").as_bytes()).await.ok()?;
    to.flush().await.ok()
}

/// Answers one request to the model: the script first, then the end of the turn. Whether the request held `word`.
async fn reply(io: &mut TcpStream, word: &str) -> Option<bool> {
    let (is_turn, body) = tokio::time::timeout(Duration::from_secs(5), request(io))
        .await
        .ok()??;
    if !is_turn {
        let none = "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        io.write_all(none.as_bytes()).await.ok()?;
        return Some(false);
    }
    let item = if body.contains(CALL) {
        json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "done", "annotations": []}]})
    } else {
        json!({"type": "custom_tool_call", "id": "ctc_1", "call_id": CALL, "name": "exec", "status": "completed",
            "input": format!("text(JSON.stringify(await tools.{TOOL}({{}})))")})
    };
    let mut text = String::from(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
    );
    let response = |status: &str, output: &[&Value]| {
        json!({"id": "resp_1", "object": "response", "status": status, "output": output,
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}})
    };
    for event in [
        json!({"type": "response.created", "response": response("in_progress", &[])}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": response("completed", &[&item])}),
    ] {
        let name = event["type"].as_str().unwrap_or_default();
        text.push_str(&format!("event: {name}\ndata: {event}\n\n"));
    }
    io.write_all(text.as_bytes()).await.ok()?;
    // The app may have gone as soon as it had the last event.
    let _ = io.shutdown().await;
    Some(body.contains(word))
}

/// An HTTP/1.1 request with a length: whether it asks for a turn of the model, and its body.
async fn request(io: &mut TcpStream) -> Option<(bool, String)> {
    let mut io = BufReader::new(io);
    let (mut head, mut size) = (String::new(), 0);
    loop {
        let start = head.len();
        if (&mut io).take(64 * 1024).read_line(&mut head).await.ok()? == 0 || head.len() > 64 * 1024
        {
            return None;
        }
        let line = head[start..].trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            size = value
                .trim()
                .parse()
                .ok()
                .filter(|size| *size <= MAX_REQUEST)?;
        }
    }
    let mut body = vec![0; size];
    io.read_exact(&mut body).await.ok()?;
    let is_turn = head.starts_with("POST ") && head.lines().next()?.contains("/responses ");
    Some((is_turn, String::from_utf8(body).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The turn of an app: `tell` is whether it hands the script's output to the model.
    async fn turn(tell: bool) -> Option<bool> {
        let (model, at) = os::listen().unwrap();
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (from, to) = tokio::io::split(ours);
        let app = async move {
            let (from, mut to) = tokio::io::split(theirs);
            let mut lines = BufReader::new(from).lines();
            let post = async |body: String| {
                let mut io = TcpStream::connect(at).await.unwrap();
                let head = format!(
                    "POST /v1/responses HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                io.write_all((head + &body).as_bytes()).await.unwrap();
                let mut text = String::new();
                io.read_to_string(&mut text).await.unwrap();
                text
            };
            for reply in [json!({}), json!({"thread": {"id": "t"}}), json!({})] {
                let mut asked: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                if asked["method"] == "initialized" {
                    asked =
                        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                }
                send(&mut to, &json!({"id": asked["id"], "result": reply}))
                    .await
                    .unwrap();
            }
            let script = post("{}".into()).await;
            assert!(script.contains("custom_tool_call") && script.contains(TOOL));
            send(
                &mut to,
                &json!({"id": 0, "method": "item/tool/call", "params": {"tool": TOOL}}),
            )
            .await
            .unwrap();
            let said: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let word = said["result"]["contentItems"][0]["text"].as_str().unwrap();
            let end = post(format!("{CALL} {}", if tell { word } else { "" })).await;
            assert!(end.contains("output_text"));
            send(&mut to, &json!({"method": "turn/completed"}))
                .await
                .unwrap();
        };
        let id = std::process::id();
        let talk = talk(to, BufReader::new(from), &model, id, "m", Path::new("."));
        tokio::join!(talk, app).0
    }

    #[tokio::test]
    async fn only_a_script_whose_output_came_back_passes() {
        assert_eq!(turn(true).await, Some(true));
        assert_eq!(turn(false).await, Some(false));
    }

    #[test]
    fn a_call_that_did_not_come_from_here_does_not_pass() {
        assert!(passes(true, 1));
        assert!(!passes(true, 0) && !passes(false, 1) && !passes(true, 2));
    }

    #[tokio::test]
    async fn an_app_that_refuses_or_ends_does_not_pass() {
        let (model, _) = os::listen().unwrap();
        for said in ["{\"id\":1,\"error\":{}}\n", "no json\n", ""] {
            let talk = talk(
                tokio::io::sink(),
                said.as_bytes(),
                &model,
                0,
                "m",
                Path::new("."),
            );
            assert_eq!(talk.await, None, "{said}");
        }
    }
}

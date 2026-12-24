//! Scripted-peer, registration and reply helpers shared by every Gateway integration target that scripts a downstream.
//! A registration is always a version 3 file read by the real loader (p4-server-registry S1, S13).
#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use codemode_gateway::broker::Registration;
use codemode_gateway::downstream::{Launch, Pipes};
use codemode_gateway::result::ORIGIN_KEY;
use codemode_gateway::run::{Core, CoreLaunch};
use codemode_gateway::settings::{Configuration, Host};
use codemode_gateway::start::Refusal;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex, split};

pub const MIB: usize = 1024 * 1024;

/// A stdio entry of a version 3 file: `command` with `allow` (None: omitted, every tool the server lists).
pub fn stdio(command: &str, allow: Option<&[&str]>) -> Value {
    with_allow(json!({"transport": "stdio", "command": command}), allow)
}

/// An http entry of a version 3 file: `url` with `allow` (None: omitted).
pub fn http(url: &str, allow: Option<&[&str]>) -> Value {
    with_allow(json!({"transport": "http", "url": url}), allow)
}

fn with_allow(mut entry: Value, allow: Option<&[&str]>) -> Value {
    if let Some(allow) = allow {
        entry["allow"] = json!(allow);
    }
    entry
}

/// What the real loader (`Configuration::select`) makes of the settings file `text` for `--host` `host` and the
/// repository-key source `source`. The file lives in a fresh directory of this process under
/// target/gateway/test-roots/, removed again before this returns.
pub fn select(
    text: &str,
    host: Option<Host>,
    source: Option<&str>,
) -> Result<Configuration, Refusal> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let roots = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gateway/test-roots");
    std::fs::create_dir_all(&roots).unwrap();
    let dir = roots.join(format!(
        "settings-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).expect("a new settings directory");
    std::fs::write(dir.join("settings.json"), text).unwrap();
    let selected = Configuration::select(&dir, host, source.map(OsStr::new));
    std::fs::remove_dir_all(&dir).unwrap();
    selected
}

/// The registration of a version 3 file whose `servers` member is `servers`, through the real loader with no
/// repository key; each `{"env": NAME}` reference reads `var`.
pub fn registered_with(servers: Value, var: impl Fn(&str) -> Option<OsString>) -> Registration {
    let text = json!({"version": 3, "servers": servers}).to_string();
    let config = select(&text, None, None).unwrap_or_else(|r| panic!("{}", r.line()));
    Registration::from(config.registry(var))
}

/// As [`registered_with`], every reference unresolved.
pub fn registered(servers: Value) -> Registration {
    registered_with(servers, |_| None)
}

/// Each server a stdio entry named by its own ID (started only through a test seam) with its explicit `allow`.
pub fn registration_of(servers: &[(&str, &[&str])]) -> Registration {
    registered(Value::Object(
        servers
            .iter()
            .map(|(id, allow)| ((*id).to_owned(), stdio(id, Some(allow))))
            .collect(),
    ))
}

pub fn registration(allow: &[&str]) -> Registration {
    registration_of(&[("synth", allow)])
}

/// A scripted 2025-11-25 peer over in-memory pipes for every server: refuses server/discover, answers initialize, then
/// hands every other message to `on`, which returns raw lines to write.
pub fn scripted(on: impl Fn(&Value) -> Vec<String> + Send + Sync + Clone + 'static) -> Launch {
    scripted_by(move |_: &str, m: &Value| on(m))
}

/// As [`scripted`], with `on` also given the ID of the server whose connection the message came on.
pub fn scripted_by(
    on: impl Fn(&str, &Value) -> Vec<String> + Send + Sync + Clone + 'static,
) -> Launch {
    Launch::Pipes(Box::new(move |server: &str| {
        let (ours, theirs) = duplex(4 * MIB);
        let on = on.clone();
        let server = server.to_owned();
        tokio::spawn(async move {
            let (r, mut w) = split(theirs);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let id = m["id"].clone();
                let out = match m["method"].as_str() {
                    Some("server/discover") => vec![json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}).to_string()],
                    Some("initialize") => vec![json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "scripted", "version": "1"}}}).to_string()],
                    Some("notifications/initialized") => vec![],
                    _ => on(&server, &m),
                };
                for l in out {
                    if w.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
            }
        });
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }))
}

/// As [`scripted`], but a message other than the handshake gets its lines each after its own delay, in a task of
/// its own, so that a slow answer does not stop the peer from reading the cancel that follows. Meant for a paused
/// clock.
pub fn scripted_delayed(
    on: impl Fn(&Value) -> Vec<(std::time::Duration, String)> + Send + Sync + Clone + 'static,
) -> Launch {
    Launch::Pipes(Box::new(move |_: &str| {
        let (ours, theirs) = duplex(4 * MIB);
        let on = on.clone();
        tokio::spawn(async move {
            let (r, w) = split(theirs);
            let w = std::sync::Arc::new(tokio::sync::Mutex::new(w));
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let id = m["id"].clone();
                let out = match m["method"].as_str() {
                    Some("server/discover") => vec![(std::time::Duration::ZERO, json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}).to_string())],
                    Some("initialize") => vec![(std::time::Duration::ZERO, json!({"jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                        "serverInfo": {"name": "scripted", "version": "1"}}}).to_string())],
                    Some("notifications/initialized") => vec![],
                    _ => on(&m),
                };
                let w = w.clone();
                tokio::spawn(async move {
                    for (delay, l) in out {
                        tokio::time::sleep(delay).await;
                        if w.lock()
                            .await
                            .write_all(format!("{l}\n").as_bytes())
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                });
            }
        });
        let (r, w) = split(ours);
        Ok::<Pipes, std::io::Error>((Box::new(r), Box::new(w)))
    }))
}

/// The next relay frame of the Gateway; None at the end of its output.
async fn frame(r: &mut (impl AsyncReadExt + Unpin)) -> Option<Value> {
    let mut header = [0u8; 4];
    r.read_exact(&mut header).await.ok()?;
    let mut body = vec![0; u32::from_be_bytes(header) as usize];
    r.read_exact(&mut body).await.ok()?;
    Some(serde_json::from_slice(&body).unwrap())
}

async fn put(w: &mut (impl AsyncWriteExt + Unpin), v: Value) {
    let body = serde_json::to_vec(&v).unwrap();
    let _ = w.write_all(&(body.len() as u32).to_be_bytes()).await;
    let _ = w.write_all(&body).await;
}

/// A scripted core for tests of what a run can call: each run's `code` is a JSON list of
/// `[server_id, tool_id, arguments]`, which it calls in order. The run's value is the JSON text of their outcomes: a
/// string, so the Host result leaves it as it is.
pub fn calling_core() -> CoreLaunch {
    CoreLaunch::Pipes(Box::new(|| {
        let (gateway_in, mut from_gateway) = duplex(8 * MIB);
        let (mut to_gateway, gateway_out) = duplex(8 * MIB);
        let (exit, exited) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _exit = exit;
            put(
                &mut to_gateway,
                json!({"type": "hello", "relay_version": 3, "ipc_version": 2}),
            )
            .await;
            while let Some(f) = frame(&mut from_gateway).await {
                match f["type"].as_str() {
                    Some("open") => put(&mut to_gateway, json!({"type": "ready"})).await,
                    Some("run") => {
                        let run = f["run"].clone();
                        put(&mut to_gateway, json!({"type": "started", "run": run})).await;
                        let calls: Vec<(String, String, Value)> =
                            serde_json::from_str(f["code"].as_str().unwrap()).unwrap();
                        let (mut outcomes, mut entries) = (Vec::new(), Vec::new());
                        for (id, (server, tool, arguments)) in calls.into_iter().enumerate() {
                            let call = json!({"type": "tool_call", "run": run, "call_id": id,
                                "server_id": server, "tool_id": tool, "arguments": arguments});
                            put(&mut to_gateway, call).await;
                            let Some(mut answer) = frame(&mut from_gateway).await else {
                                return;
                            };
                            assert_eq!(answer["type"], "tool_result", "{answer}");
                            let outcome = answer["outcome"].take();
                            entries.push(json!({"call_id": id, "state": outcome["status"],
                                "rpc_error_code": null, "error": null}));
                            outcomes.push(outcome);
                        }
                        let execution = json!({"run_id": "0123456789abcdef0123456789abcdef", "status": "completed",
                            "output": {"value": Value::Array(outcomes).to_string(), "content": []},
                            "error": null, "cleanup": "deferred", "calls": entries});
                        put(
                            &mut to_gateway,
                            json!({"type": "result", "run": run, "execution": execution}),
                        )
                        .await;
                    }
                    Some("stop") => {
                        put(
                            &mut to_gateway,
                            json!({"type": "ended", "cleanup": "verified", "error": null}),
                        )
                        .await;
                        return;
                    }
                    _ => {}
                }
            }
        });
        Ok(Core {
            output: Box::new(gateway_out),
            input: Box::new(gateway_in),
            terminate: Box::new(|| {}),
            exit: Box::pin(async move {
                let _ = exited.await;
                true
            }),
        })
    }))
}

/// The `run_code` arguments that make [`calling_core`] call the one discovery operation `name` (short-tool-text S11).
pub fn discovery_run(name: &str, args: &Value) -> Value {
    json!({"code": json!([["__codemode__", name, args]]).to_string()})
}

/// The result of the first call of a [`calling_core`] run, held as a Host response holds a result.
pub fn first_outcome(response: &Value) -> Value {
    let text = response["result"]["structuredContent"]["value"]
        .as_str()
        .unwrap_or_else(|| panic!("{response}"));
    let mut outcomes: Value = serde_json::from_str(text).unwrap();
    json!({"result": outcomes[0]["result"].take()})
}

pub fn reply(m: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": m["id"], "result": result}).to_string()
}

/// A scripted tools/list answer listing `tools` (full tool objects).
pub fn tools_reply(m: &Value, tools: &Value) -> String {
    reply(m, json!({"tools": tools}))
}

/// (error, call_state) of a Gateway-originated result response; asserts the R8 shape.
pub fn gateway_error(response: &Value) -> (String, Option<String>) {
    let r = &response["result"];
    assert_eq!(r["isError"], true, "{response}");
    assert_eq!(r["_meta"], json!({ORIGIN_KEY: "gateway"}), "{response}");
    assert_eq!(r["content"].as_array().map(Vec::len), Some(1), "{response}");
    let c = &r["structuredContent"]["codemode"];
    (
        c["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{response}"))
            .to_owned(),
        c["call_state"].as_str().map(str::to_owned),
    )
}

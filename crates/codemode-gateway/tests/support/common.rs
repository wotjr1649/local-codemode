//! Scripted-peer, registration and reply helpers shared by every Gateway integration target that scripts a downstream.

use std::collections::BTreeMap;

use codemode_gateway::broker::Registration;
use codemode_gateway::downstream::{Launch, Pipes};
use codemode_gateway::result::ORIGIN_KEY;
use codemode_gateway::settings::{ServerEntry, Settings};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};

pub const MIB: usize = 1024 * 1024;

pub fn registration_of(servers: &[(&str, &[&str])]) -> Registration {
    Registration::from_settings(&Settings {
        profiles: BTreeMap::new(),
        servers: servers
            .iter()
            .map(|(id, allow)| ServerEntry {
                server_id: (*id).into(),
                allow: allow.iter().map(|t| (*t).into()).collect(),
            })
            .collect(),
    })
}

pub fn registration(allow: &[&str]) -> Registration {
    registration_of(&[("synth", allow)])
}

/// A scripted 2025-11-25 peer over in-memory pipes: refuses server/discover, answers initialize, then hands every
/// other message to `on`, which returns raw lines to write.
pub fn scripted(on: impl Fn(&Value) -> Vec<String> + Send + Sync + Clone + 'static) -> Launch {
    Launch::Pipes(Box::new(move || {
        let (ours, theirs) = duplex(4 * MIB);
        let on = on.clone();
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
                    _ => on(&m),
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

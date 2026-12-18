//! R2 settings: `<root>/.local/config/gateway.json`, strict v1 and v2 selection after common object proof.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use std::path::Path;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::broker::{Grant, Grants, Registration};
use crate::start::StartError;

pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;
pub const SERVER_ID: &str = "synth";
/// The one remote downstream of M4: its origin is compiled (`remote.rs`), never read from settings.
pub const LEARN_ID: &str = "learn";
/// m2-run-code R6: the reserved discovery server ID. Outside the name grammar, and refused by name as well.
pub const RESERVED_ID: &str = "__codemode__";
/// The R6 synth catalog; no other tool id can be allowed.
pub const TOOL_IDS: [&str; 15] = [
    "echo",
    "annotated",
    "blocks",
    "fail",
    "rpc-error",
    "scalar",
    "slow",
    "big",
    "medium",
    "notify",
    "notify-during",
    "notify-after",
    "forge",
    "input-required",
    "task",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    G,
    H,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    ClaudeCode,
    Codex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub mode: Mode,
    pub host: Host,
    pub record: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    pub server_id: String,
    pub allow: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub profiles: BTreeMap<String, Profile>,
    pub servers: Vec<ServerEntry>,
}

/// Names match `[a-z0-9-]{1,32}`.
pub fn valid_name(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

// serde_json keeps the last duplicate key, so duplicates are detected while building the Value.
const DUPLICATE: &str = "codemode duplicate json key";

struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StrictVisitor)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Strict;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Strict, E> {
        Ok(Strict(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Strict, E> {
        Ok(Strict(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Strict, E> {
        Ok(Strict(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Strict, E> {
        Ok(Strict(v.into()))
    }
    fn visit_str<E>(self, v: &str) -> Result<Strict, E> {
        Ok(Strict(v.into()))
    }
    fn visit_unit<E>(self) -> Result<Strict, E> {
        Ok(Strict(Value::Null))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Strict, A::Error> {
        let mut v = Vec::new();
        while let Some(Strict(x)) = seq.next_element()? {
            v.push(x);
        }
        Ok(Strict(Value::Array(v)))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Strict, A::Error> {
        let mut m = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if m.contains_key(&k) {
                return Err(de::Error::custom(DUPLICATE));
            }
            let Strict(v) = map.next_value()?;
            m.insert(k, v);
        }
        Ok(Strict(Value::Object(m)))
    }
}

/// An object with exactly the given keys (all required, none extra).
fn exact<'a>(v: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>, StartError> {
    match v.as_object() {
        Some(o) if o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)) => Ok(o),
        _ => Err(StartError::SettingsInvalid),
    }
}

fn string(v: &Value) -> Result<&str, StartError> {
    v.as_str().ok_or(StartError::SettingsInvalid)
}

fn profile(v: &Value) -> Result<Profile, StartError> {
    let o = exact(v, &["mode", "host", "record"])?;
    profile_fields(o)
}

fn profile_fields(o: &Map<String, Value>) -> Result<Profile, StartError> {
    let mode = match string(&o["mode"])? {
        "G" => Mode::G,
        "H" => Mode::H,
        _ => return Err(StartError::SettingsInvalid),
    };
    let host = match string(&o["host"])? {
        "claude-code" => Host::ClaudeCode,
        "codex" => Host::Codex,
        _ => return Err(StartError::SettingsInvalid),
    };
    let record = o["record"].as_bool().ok_or(StartError::SettingsInvalid)?;
    Ok(Profile { mode, host, record })
}

fn server(v: &Value) -> Result<ServerEntry, StartError> {
    let o = exact(v, &["server_id", "allow"])?;
    let server_id = string(&o["server_id"])?;
    if server_id == RESERVED_ID || server_id != SERVER_ID {
        return Err(StartError::SettingsInvalid);
    }
    let items = o["allow"].as_array().ok_or(StartError::SettingsInvalid)?;
    let mut seen = HashSet::new();
    let mut allow = Vec::with_capacity(items.len());
    for t in items {
        let t = string(t)?;
        if !TOOL_IDS.contains(&t) {
            return Err(StartError::SettingsInvalid);
        }
        if !seen.insert(t) {
            return Err(StartError::SettingsDuplicate);
        }
        allow.push(t.to_owned());
    }
    Ok(ServerEntry {
        server_id: server_id.to_owned(),
        allow,
    })
}

/// Strict JSON: one value, no duplicate key, no trailing data; None otherwise (also used for relay frames).
pub fn strict_json(bytes: &[u8]) -> Option<Value> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let Strict(v) = Strict::deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(v)
}

fn decode(bytes: &[u8]) -> Result<Value, StartError> {
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(StartError::SettingsTooLarge);
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let parsed = Strict::deserialize(&mut de).and_then(|s| de.end().map(|()| s));
    let Strict(root) = parsed.map_err(|e| {
        if e.to_string().contains(DUPLICATE) {
            StartError::SettingsDuplicate
        } else {
            StartError::SettingsMalformed
        }
    })?;

    Ok(root)
}

/// A parsed, fixed process snapshot. No v2 registration can be constructed from
/// a caller's JSON or a v1 server list.
pub struct Configuration {
    profiles: BTreeMap<String, Profile>,
    policy: Policy,
}

/// `Exact` holds the one registered downstream's ID with each profile's effective grants.
enum Policy {
    Legacy(Vec<ServerEntry>),
    Exact(&'static str, BTreeMap<String, Grants>),
}

/// Where a grant list sits decides which grants it may hold: `run-fixed` is local to G (never in a server or H list),
/// and a Learn grant is invalid in a G profile list.
#[derive(Clone, Copy)]
struct Allowed {
    run: bool,
    learn: bool,
}

fn grants(value: &Value, allowed: Allowed) -> Result<Grants, StartError> {
    let mut list = Grants::default();
    for item in value.as_array().ok_or(StartError::SettingsInvalid)? {
        let op = Grant::parse(string(item)?).ok_or(StartError::SettingsInvalid)?;
        if (!allowed.run && op == Grant::RunFixed) || (!allowed.learn && op.learn()) {
            return Err(StartError::SettingsInvalid);
        }
        if !list.insert(op) {
            return Err(StartError::SettingsDuplicate);
        }
    }
    Ok(list)
}

impl Configuration {
    pub fn load(root: &Path) -> Result<Self, StartError> {
        Self::load_between(root, |_| {})
    }

    /// The loader with its test seam: see `spawn::read_policy_between`. Only a proven snapshot is parsed.
    pub(crate) fn load_between(
        root: &Path,
        between: impl FnOnce(&mut crate::spawn::Pinned),
    ) -> Result<Self, StartError> {
        let path = root.join(".local").join("config").join("gateway.json");
        let bytes = crate::spawn::read_policy_between(&path, MAX_SETTINGS_BYTES, between)?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self, StartError> {
        let value = decode(bytes)?;
        match value.get("version").and_then(Value::as_u64) {
            Some(1) => {
                let s = Settings::legacy(&value)?;
                Ok(Self {
                    profiles: s.profiles,
                    policy: Policy::Legacy(s.servers),
                })
            }
            Some(2) => Self::exact_policy(&value),
            _ => Err(StartError::SettingsInvalid),
        }
    }

    fn exact_policy(value: &Value) -> Result<Self, StartError> {
        let o = exact(value, &["version", "user", "hosts", "profiles", "servers"])?;
        let layer = Allowed {
            run: true,
            learn: true,
        };
        let user = grants(&o["user"], layer)?;
        let hosts = exact(&o["hosts"], &["codex", "claude-code"])?;
        let codex = grants(&hosts["codex"], layer)?;
        let claude = grants(&hosts["claude-code"], layer)?;
        // A file registers one downstream: none (synth, no tool), `synth` or `learn`. A server list holds only the
        // grants of its own server.
        let (downstream, server) = match o["servers"]
            .as_array()
            .ok_or(StartError::SettingsInvalid)?
            .as_slice()
        {
            [] => (SERVER_ID, Grants::default()),
            [s] => {
                let item = exact(s, &["server_id", "allow"])?;
                let id = match string(&item["server_id"])? {
                    SERVER_ID => SERVER_ID,
                    LEARN_ID => LEARN_ID,
                    _ => return Err(StartError::SettingsInvalid),
                };
                let list = grants(
                    &item["allow"],
                    Allowed {
                        run: false,
                        learn: true,
                    },
                )?;
                if !list.only(id == LEARN_ID) {
                    return Err(StartError::SettingsInvalid);
                }
                (id, list)
            }
            _ => return Err(StartError::SettingsInvalid),
        };
        let entries = o["profiles"]
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or(StartError::SettingsInvalid)?;
        let mut profiles = BTreeMap::new();
        let mut selected = BTreeMap::new();
        for (name, entry) in entries {
            if !valid_name(name) {
                return Err(StartError::SettingsInvalid);
            }
            let obj = exact(entry, &["host", "mode", "record", "allow"])?;
            let p = profile_fields(obj)?;
            let host = match p.host {
                Host::Codex => codex,
                Host::ClaudeCode => claude,
            };
            // G: run-fixed and no Learn grant; H: Learn grants and no run-fixed.
            let access = grants(
                &obj["allow"],
                Allowed {
                    run: p.mode == Mode::G,
                    learn: p.mode == Mode::H,
                },
            )?;
            profiles.insert(name.clone(), p);
            selected.insert(name.clone(), user.effective(host, access, server, p.mode));
        }
        Ok(Self {
            profiles,
            policy: Policy::Exact(downstream, selected),
        })
    }

    pub fn profile(&self, name: &str) -> Result<&Profile, StartError> {
        self.profiles.get(name).ok_or(StartError::UnknownProfile)
    }

    pub fn registration(&self, name: &str) -> Result<Registration, StartError> {
        let p = *self.profile(name)?;
        match &self.policy {
            Policy::Legacy(s) => Ok(Registration::from_servers(s)),
            Policy::Exact(server, sets) => Ok(Registration::selected_for(
                server,
                name,
                p,
                *sets.get(name).ok_or(StartError::UnknownProfile)?,
            )),
        }
    }

    pub fn v2(&self) -> bool {
        matches!(&self.policy, Policy::Exact(..))
    }
}

impl Settings {
    /// Legacy library surface. Never translate an exact policy into a v1 list.
    pub fn parse(bytes: &[u8]) -> Result<Self, StartError> {
        Self::legacy(&decode(bytes)?)
    }

    fn legacy(root: &Value) -> Result<Self, StartError> {
        let o = exact(root, &["version", "profiles", "servers"])?;
        if o["version"].as_u64() != Some(1) {
            return Err(StartError::SettingsInvalid);
        }
        let mut profiles = BTreeMap::new();
        for (name, v) in o["profiles"]
            .as_object()
            .ok_or(StartError::SettingsInvalid)?
        {
            if !valid_name(name) {
                return Err(StartError::SettingsInvalid);
            }
            profiles.insert(name.clone(), profile(v)?);
        }
        let mut servers: Vec<ServerEntry> = Vec::new();
        for v in o["servers"].as_array().ok_or(StartError::SettingsInvalid)? {
            let s = server(v)?;
            if servers.iter().any(|e| e.server_id == s.server_id) {
                return Err(StartError::SettingsDuplicate);
            }
            servers.push(s);
        }
        Ok(Settings { profiles, servers })
    }

    pub fn load(root: &Path) -> Result<Self, StartError> {
        let loaded = Configuration::load(root)?;
        let Policy::Legacy(servers) = loaded.policy else {
            return Err(StartError::SettingsInvalid);
        };
        Ok(Self {
            profiles: loaded.profiles,
            servers,
        })
    }

    pub fn profile(&self, name: &str) -> Result<&Profile, StartError> {
        self.profiles.get(name).ok_or(StartError::UnknownProfile)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::broker::{Decision, Principal, Target, decide};

    const GRANTS: [&str; 4] = [
        "learn-search",
        "learn-fetch-byte",
        "learn-fetch-int16",
        "learn-fetch-uint16",
    ];

    fn file(server: Value, profiles: Value) -> Vec<u8> {
        json!({
            "version": 2,
            "user": GRANTS,
            "hosts": {"codex": GRANTS, "claude-code": GRANTS},
            "profiles": profiles,
            "servers": server,
        })
        .to_string()
        .into_bytes()
    }

    fn h_profile(allow: Value) -> Value {
        json!({"h": {"host": "codex", "mode": "H", "record": false, "allow": allow}})
    }

    fn learn_file() -> Vec<u8> {
        file(
            json!([{"server_id": "learn", "allow": GRANTS}]),
            h_profile(json!(GRANTS)),
        )
    }

    #[test]
    fn a_valid_learn_file_registers_the_two_tools_for_h() {
        let c = Configuration::parse(&learn_file()).unwrap();
        assert!(c.v2());
        let r = c.registration("h").unwrap();
        assert_eq!(
            r.pairs(),
            [
                ("learn".to_owned(), "microsoft_docs_search".to_owned()),
                ("learn".to_owned(), "microsoft_docs_fetch".to_owned())
            ]
        );
        assert_eq!(r.downstream_id(), LEARN_ID);
        assert!(r.learn() && r.v2());
        let p = Principal {
            mode: Mode::H,
            host: Host::Codex,
        };
        assert_eq!(
            decide(&r, &p, &Target::Server(LEARN_ID.to_owned())),
            Decision::Allow
        );
        assert_eq!(
            decide(&r, &p, &Target::Server(SERVER_ID.to_owned())),
            Decision::Deny
        );
    }

    #[test]
    fn a_learn_file_with_fewer_grants_registers_only_the_intersection() {
        let bytes = file(
            json!([{"server_id": "learn", "allow": ["learn-search", "learn-fetch-int16"]}]),
            h_profile(json!([
                "learn-search",
                "learn-fetch-byte",
                "learn-fetch-int16"
            ])),
        );
        let r = Configuration::parse(&bytes)
            .unwrap()
            .registration("h")
            .unwrap();
        let (queries, urls) = r.learn_values();
        assert_eq!(queries.len(), 1);
        assert_eq!(urls, [crate::broker::LEARN_URLS[1]]);
    }

    #[test]
    fn a_g_profile_in_a_learn_file_reaches_no_learn_tool() {
        let g = |allow: Value| {
            file(
                json!([{"server_id": "learn", "allow": GRANTS}]),
                json!({"g": {"host": "codex", "mode": "G", "record": false, "allow": allow}}),
            )
        };
        for allow in [json!([]), json!(["run-fixed"])] {
            let r = Configuration::parse(&g(allow))
                .unwrap()
                .registration("g")
                .unwrap();
            assert!(r.pairs().is_empty());
            let p = Principal {
                mode: Mode::G,
                host: Host::Codex,
            };
            assert_eq!(
                decide(&r, &p, &Target::Server(LEARN_ID.to_owned())),
                Decision::Deny
            );
        }
        // A Learn grant in a G profile list invalidates the file, one grant or all.
        for allow in [
            json!(["learn-search"]),
            json!(GRANTS),
            json!(["run-fixed", "learn-fetch-byte"]),
        ] {
            assert_eq!(
                Configuration::parse(&g(allow)).err(),
                Some(StartError::SettingsInvalid)
            );
        }
    }

    #[test]
    fn the_learn_file_refusals() {
        let ok = |v: Value| Configuration::parse(v.to_string().as_bytes()).err();
        let base = || serde_json::from_slice::<Value>(&learn_file()).unwrap();
        let with = |f: &dyn Fn(&mut Value)| {
            let mut v = base();
            f(&mut v);
            v
        };
        let invalid = Some(StartError::SettingsInvalid);
        // Any endpoint, URL, redirect, header, proxy or authentication member invalidates the file.
        for key in [
            "endpoint", "url", "redirect", "headers", "proxy", "auth", "origin", "host",
        ] {
            let in_entry = with(&|v| {
                v["servers"][0][key] = json!("https://learn.microsoft.com/api/mcp");
            });
            assert_eq!(ok(in_entry), invalid, "entry {key}");
            let at_top = with(&|v| {
                v[key] = json!("https://learn.microsoft.com/api/mcp");
            });
            assert_eq!(ok(at_top), invalid, "top {key}");
        }
        // An unknown grant, the sample search, and a name that is only close.
        for bad in ["learn-code-sample", "learn-fetch", "Learn-Search", "echo "] {
            let v = with(&|v| v["servers"][0]["allow"] = json!([bad]));
            assert_eq!(ok(v), invalid, "{bad}");
            let v = with(&|v| v["user"] = json!([bad]));
            assert_eq!(ok(v), invalid, "user {bad}");
        }
        // run-fixed is never a server or H grant; the server list may hold only Learn grants for learn.
        for bad in [
            json!(["run-fixed"]),
            json!(["echo-synthetic"]),
            json!(["slow-empty"]),
        ] {
            let v = with(&|v| v["servers"][0]["allow"] = bad.clone());
            assert_eq!(ok(v), invalid, "{bad}");
        }
        let v = with(&|v| v["profiles"]["h"]["allow"] = json!(["run-fixed"]));
        assert_eq!(ok(v), invalid);
        // Two servers: a file registers one downstream.
        let v = with(&|v| {
            v["servers"] = json!([
                {"server_id": "learn", "allow": GRANTS},
                {"server_id": "synth", "allow": []}
            ]);
        });
        assert_eq!(ok(v), invalid);
        let v = with(&|v| {
            v["servers"] = json!([
                {"server_id": "learn", "allow": GRANTS},
                {"server_id": "learn", "allow": GRANTS}
            ]);
        });
        assert_eq!(ok(v), invalid);
        // An unknown server ID, the reserved one, a case variant.
        for id in ["Learn", "learn ", "other", RESERVED_ID, ""] {
            let v = with(&|v| v["servers"][0]["server_id"] = json!(id));
            assert_eq!(ok(v), invalid, "{id:?}");
        }
        // A duplicate grant is a duplicate, not an invalid one.
        let v = with(&|v| v["servers"][0]["allow"] = json!(["learn-search", "learn-search"]));
        assert_eq!(ok(v), Some(StartError::SettingsDuplicate));
        let v = with(&|v| v["profiles"]["h"]["allow"] = json!(["learn-search", "learn-search"]));
        assert_eq!(ok(v), Some(StartError::SettingsDuplicate));
    }

    #[test]
    fn a_synth_server_cannot_hold_a_learn_grant_and_version_1_cannot_name_learn() {
        // The positive counterpart: the valid learn file and the valid v1 synth file start.
        assert!(Configuration::parse(&learn_file()).is_ok());
        let v1_synth = json!({"version": 1, "profiles": {}, "servers": [{"server_id": "synth", "allow": ["echo"]}]});
        assert!(Configuration::parse(v1_synth.to_string().as_bytes()).is_ok());
        let v = file(
            json!([{"server_id": "synth", "allow": ["learn-search"]}]),
            h_profile(json!(GRANTS)),
        );
        assert_eq!(
            Configuration::parse(&v).err(),
            Some(StartError::SettingsInvalid)
        );
        let v1 = |server: Value| {
            json!({"version": 1, "profiles": {}, "servers": [server]})
                .to_string()
                .into_bytes()
        };
        for tool in ["microsoft_docs_search", "learn-search", "echo"] {
            let bytes = v1(json!({"server_id": "learn", "allow": [tool]}));
            assert_eq!(
                Configuration::parse(&bytes).err(),
                Some(StartError::SettingsInvalid),
                "{tool}"
            );
            assert!(Settings::parse(&bytes).is_err());
        }
        let bytes = v1(json!({"server_id": "synth", "allow": ["learn-search"]}));
        assert!(Configuration::parse(&bytes).is_err());
    }

    #[test]
    fn the_synth_files_are_unchanged() {
        // Empty and one-entry synth lists, with and without Learn grants in the other layers.
        let synth = ["echo-synthetic", "echo-found", "slow-empty"];
        let with = |user: Value, server: Value| {
            json!({
                "version": 2,
                "user": user,
                "hosts": {"codex": synth, "claude-code": synth},
                "profiles": {"h": {"host": "codex", "mode": "H", "record": false, "allow": synth}},
                "servers": server,
            })
            .to_string()
            .into_bytes()
        };
        let r = Configuration::parse(&with(
            json!(synth),
            json!([{"server_id": "synth", "allow": synth}]),
        ))
        .unwrap()
        .registration("h")
        .unwrap();
        assert_eq!(
            r.pairs(),
            [
                ("synth".to_owned(), "echo".to_owned()),
                ("synth".to_owned(), "slow".to_owned())
            ]
        );
        assert!(!r.learn());
        assert_eq!(r.downstream_id(), SERVER_ID);
        // No server: the synth registration with no tool, as before.
        let r = Configuration::parse(&with(json!(synth), json!([])))
            .unwrap()
            .registration("h")
            .unwrap();
        assert!(r.pairs().is_empty() && !r.learn());
        // A Learn grant in the user list of a synth file is valid and reaches nothing.
        let mixed: Vec<&str> = synth.iter().copied().chain(["learn-search"]).collect();
        let r = Configuration::parse(&with(
            json!(mixed),
            json!([{"server_id": "synth", "allow": synth}]),
        ))
        .unwrap()
        .registration("h")
        .unwrap();
        assert_eq!(r.pairs().len(), 2);
        assert!(!r.learn());
    }
}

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

enum Policy {
    Legacy(Vec<ServerEntry>),
    Exact(BTreeMap<String, Grants>),
}

fn grants(value: &Value, allow_run: bool) -> Result<Grants, StartError> {
    let mut list = Grants::default();
    for item in value.as_array().ok_or(StartError::SettingsInvalid)? {
        let op = Grant::parse(string(item)?).ok_or(StartError::SettingsInvalid)?;
        if !allow_run && op == Grant::RunFixed {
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
        let user = grants(&o["user"], true)?;
        let hosts = exact(&o["hosts"], &["codex", "claude-code"])?;
        let codex = grants(&hosts["codex"], true)?;
        let claude = grants(&hosts["claude-code"], true)?;
        let server = match o["servers"]
            .as_array()
            .ok_or(StartError::SettingsInvalid)?
            .as_slice()
        {
            [] => Grants::default(),
            [s] => {
                let item = exact(s, &["server_id", "allow"])?;
                if string(&item["server_id"])? != SERVER_ID {
                    return Err(StartError::SettingsInvalid);
                }
                grants(&item["allow"], false)?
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
            let access = grants(&obj["allow"], p.mode == Mode::G)?;
            profiles.insert(name.clone(), p);
            selected.insert(name.clone(), user.effective(host, access, server, p.mode));
        }
        Ok(Self {
            profiles,
            policy: Policy::Exact(selected),
        })
    }

    pub fn profile(&self, name: &str) -> Result<&Profile, StartError> {
        self.profiles.get(name).ok_or(StartError::UnknownProfile)
    }

    pub fn registration(&self, name: &str) -> Result<Registration, StartError> {
        let p = *self.profile(name)?;
        match &self.policy {
            Policy::Legacy(s) => Ok(Registration::from_servers(s)),
            Policy::Exact(sets) => Ok(Registration::selected(
                name,
                p,
                *sets.get(name).ok_or(StartError::UnknownProfile)?,
            )),
        }
    }

    pub fn v2(&self) -> bool {
        matches!(&self.policy, Policy::Exact(_))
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

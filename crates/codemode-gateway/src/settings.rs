//! R2 settings: `<root>/.local/config/gateway.json`, strict version 1 schema.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::root::is_link;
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

impl Settings {
    pub fn parse(bytes: &[u8]) -> Result<Self, StartError> {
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

        let o = exact(&root, &["version", "profiles", "servers"])?;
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

    /// Reads the fixed file once; a missing file, link or reparse point on it or its directories is refused.
    pub fn load(root: &Path) -> Result<Self, StartError> {
        let local = root.join(".local");
        let config = local.join("config");
        let file = config.join("gateway.json");
        for p in [&local, &config, &file] {
            match fs::symlink_metadata(p) {
                Ok(m) if is_link(&m) => return Err(StartError::SettingsLink),
                Ok(_) => {}
                Err(_) => return Err(StartError::SettingsMissing),
            }
        }
        let f = fs::File::open(&file).map_err(|_| StartError::SettingsMissing)?;
        if !f
            .metadata()
            .map_err(|_| StartError::SettingsMissing)?
            .is_file()
        {
            return Err(StartError::SettingsMissing);
        }
        // One byte over the cap proves oversize without trusting the file length.
        let mut buf = Vec::new();
        f.take(MAX_SETTINGS_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|_| StartError::SettingsMissing)?;
        Self::parse(&buf)
    }

    pub fn profile(&self, name: &str) -> Result<&Profile, StartError> {
        self.profiles.get(name).ok_or(StartError::UnknownProfile)
    }
}

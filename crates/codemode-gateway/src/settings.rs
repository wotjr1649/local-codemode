//! R2 settings: `<state root>/settings.json`, strict v1 and v2 selection.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use std::path::Path;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

use crate::broker::{Grant, Grants, Registration};
use crate::start::{Refusal, Selector, StartError};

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
    /// The expected Host of a version 1 or 2 profile; a version 3 start has none (I8).
    pub host: Option<Host>,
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
    Ok(Profile {
        mode,
        host: Some(host),
        record,
    })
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
    decode_at(bytes).map_err(|r| r.error)
}

/// The strict decode with the reason of a refusal: a position is the parser's own line and column.
fn decode_at(bytes: &[u8]) -> Result<Value, Refusal> {
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(Refusal::settings(
            StartError::SettingsTooLarge,
            format!("file is larger than {MAX_SETTINGS_BYTES} bytes"),
        ));
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let parsed = Strict::deserialize(&mut de).and_then(|s| de.end().map(|()| s));
    let Strict(root) = parsed.map_err(|e| {
        let (line, column) = (e.line(), e.column());
        if e.to_string().contains(DUPLICATE) {
            Refusal::settings(
                StartError::SettingsDuplicate,
                format!("duplicate member at line {line} column {column}"),
            )
        } else {
            Refusal::settings(
                StartError::SettingsMalformed,
                format!("not valid JSON at line {line} column {column}"),
            )
        }
    })?;

    Ok(root)
}

/// A schema refusal of the version 3 forms, with a member path as its reason.
fn invalid(detail: impl Into<String>) -> Refusal {
    Refusal::settings(StartError::SettingsInvalid, detail)
}

const V3_HOSTS: [(&str, Host); 2] = [("claude-code", Host::ClaudeCode), ("codex", Host::Codex)];

/// An object at `path` whose members are all among `allowed`.
fn v3_object<'a>(
    value: &'a Value,
    path: &str,
    allowed: &[&str],
) -> Result<&'a Map<String, Value>, Refusal> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid(format!("wrong type at {path}")))?;
    if object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(format!("unknown member in {path}")));
    }
    Ok(object)
}

/// An optional mode member at `path`.
fn v3_mode(value: Option<&Value>, path: &str) -> Result<Option<Mode>, Refusal> {
    match value {
        None => Ok(None),
        Some(Value::String(s)) => match s.as_str() {
            "G" => Ok(Some(Mode::G)),
            "H" => Ok(Some(Mode::H)),
            _ => Err(invalid(format!("unsupported value at {path}"))),
        },
        Some(_) => Err(invalid(format!("wrong type at {path}"))),
    }
}

/// The integer version of a decoded file, or the refusal that names `$.version` (or `$` for a non-object).
fn version_of(value: &Value) -> Result<u8, Refusal> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("wrong type at $"))?;
    match object.get("version") {
        None => Err(invalid("missing member at $.version")),
        Some(Value::Number(n)) => match (n.as_u64(), n.is_i64() || n.is_u64()) {
            (Some(1), _) => Ok(1),
            (Some(2), _) => Ok(2),
            (Some(3), _) => Ok(3),
            (_, true) => Err(invalid("unsupported version at $.version")),
            _ => Err(invalid("wrong type at $.version")),
        },
        Some(_) => Err(invalid("wrong type at $.version")),
    }
}

/// A parsed, fixed process snapshot. No v2 registration can be constructed from
/// a caller's JSON or a v1 server list.
pub struct Configuration {
    profiles: BTreeMap<String, Profile>,
    policy: Policy,
    version: u8,
}

/// `Exact` holds the one registered downstream's ID with each profile's effective grants.
enum Policy {
    Legacy(Vec<ServerEntry>),
    Exact(&'static str, BTreeMap<String, Grants>),
}

/// Where a grant list sits decides which grants it may hold: a Learn grant is invalid in a G profile list.
#[derive(Clone, Copy)]
struct Allowed {
    learn: bool,
}

fn grants(value: &Value, allowed: Allowed) -> Result<Grants, StartError> {
    let mut list = Grants::default();
    for item in value.as_array().ok_or(StartError::SettingsInvalid)? {
        let op = Grant::parse(string(item)?).ok_or(StartError::SettingsInvalid)?;
        if !allowed.learn && op.learn() {
            return Err(StartError::SettingsInvalid);
        }
        if !list.insert(op) {
            return Err(StartError::SettingsDuplicate);
        }
    }
    Ok(list)
}

impl Configuration {
    /// The version 1 and 2 forms only, for the unit tests of their schemas.
    #[cfg(test)]
    fn parse(bytes: &[u8]) -> Result<Self, StartError> {
        let value = decode(bytes)?;
        match value.get("version").and_then(Value::as_u64) {
            Some(n @ (1 | 2)) => Self::profile_forms(&value, n as u8),
            _ => Err(StartError::SettingsInvalid),
        }
    }

    fn profile_forms(value: &Value, version: u8) -> Result<Self, StartError> {
        if version == 1 {
            let s = Settings::legacy(value)?;
            Ok(Self {
                profiles: s.profiles,
                policy: Policy::Legacy(s.servers),
                version,
            })
        } else {
            Self::exact_policy(value)
        }
    }

    /// The loader of the start (I5): reads `<root>/settings.json` once, or takes the version 3 defaults when there is
    /// no file (a profile start refuses then), and applies the selector. No owner, DACL, volume, link or file-ID
    /// check applies to the file or its directories.
    pub fn select(root: &Path, selector: &Selector) -> Result<Self, Refusal> {
        use std::io::Read;
        let file = match std::fs::File::open(root.join("settings.json")) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return match selector {
                    Selector::Profile(_) => {
                        Err(invalid("no file: --profile needs a version 1 or 2 file"))
                    }
                    Selector::Host(host) => {
                        Self::version_3(&json!({"version": 3}), selector, *host)
                    }
                };
            }
            Err(_) => return Err(unreadable()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_SETTINGS_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unreadable())?;
        // One leading UTF-8 byte-order mark is skipped; the cap counts the whole file.
        let json = if bytes.len() > MAX_SETTINGS_BYTES {
            &bytes[..]
        } else {
            bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)
        };
        Self::interpret(json, selector)
    }

    /// The version 1 and 2 loader surface of a profile start; only the error kind is returned.
    pub fn load(root: &Path) -> Result<Self, StartError> {
        Self::select(root, &Selector::Profile(String::new())).map_err(|r| r.error)
    }

    fn interpret(bytes: &[u8], selector: &Selector) -> Result<Self, Refusal> {
        let value = decode_at(bytes)?;
        let version = version_of(&value)?;
        match (version, selector) {
            (1 | 2, Selector::Host(_)) => Err(invalid(format!(
                "version {version} needs --profile at $.version"
            ))),
            (3, Selector::Profile(_)) => {
                Err(invalid("version 3 does not accept --profile at $.version"))
            }
            (3, Selector::Host(host)) => Self::version_3(&value, selector, *host),
            (_, _) => Self::profile_forms(&value, version).map_err(|e| {
                Refusal::settings(e, format!("schema mismatch for version {version}"))
            }),
        }
    }

    /// Version 3 (I4): `mode`, `hosts.<host>.mode` and `record`, all optional. The effective mode is the `--host`
    /// entry's, else `mode`, else G; the policy is the exact one with no downstream server and no grant (G reaches
    /// `run_code` by its mode alone).
    fn version_3(value: &Value, selector: &Selector, host: Option<Host>) -> Result<Self, Refusal> {
        let top = v3_object(value, "$", &["version", "mode", "hosts", "record"])?;
        let mode = v3_mode(top.get("mode"), "$.mode")?;
        let mut by_host = [None, None];
        if let Some(hosts) = top.get("hosts") {
            let hosts = v3_object(hosts, "$.hosts", &["claude-code", "codex"])?;
            for (slot, (key, _)) in by_host.iter_mut().zip(V3_HOSTS) {
                if let Some(entry) = hosts.get(key) {
                    let path = format!("$.hosts.{key}");
                    let entry = v3_object(entry, &path, &["mode"])?;
                    *slot = v3_mode(entry.get("mode"), &format!("{path}.mode"))?;
                }
            }
        }
        let record = match top.get("record") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(invalid("wrong type at $.record")),
        };
        let from_host = host.and_then(|h| {
            V3_HOSTS
                .iter()
                .position(|(_, known)| *known == h)
                .and_then(|i| by_host[i])
        });
        let effective = from_host.or(mode).unwrap_or(Mode::G);
        let grants = Grants::default();
        let label = selector.label().to_owned();
        let profile = Profile {
            mode: effective,
            host: None,
            record,
        };
        Ok(Self {
            profiles: BTreeMap::from([(label.clone(), profile)]),
            policy: Policy::Exact(SERVER_ID, BTreeMap::from([(label, grants)])),
            version: 3,
        })
    }

    fn exact_policy(value: &Value) -> Result<Self, StartError> {
        let o = exact(value, &["version", "user", "hosts", "profiles", "servers"])?;
        let layer = Allowed { learn: true };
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
                let list = grants(&item["allow"], Allowed { learn: true })?;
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
                Some(Host::Codex) => codex,
                _ => claude,
            };
            // G: no Learn grant; H: Learn grants.
            let access = grants(
                &obj["allow"],
                Allowed {
                    learn: p.mode == Mode::H,
                },
            )?;
            profiles.insert(name.clone(), p);
            selected.insert(name.clone(), user.effective(host, access, server, p.mode));
        }
        Ok(Self {
            profiles,
            policy: Policy::Exact(downstream, selected),
            version: 2,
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

    /// Whether the file is a version 2 policy (the historical observation is never evidence for it).
    pub fn v2(&self) -> bool {
        self.version == 2
    }

    pub fn version(&self) -> u8 {
        self.version
    }
}

fn unreadable() -> Refusal {
    Refusal::settings(StartError::SettingsUnreadable, "cannot read the file")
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
            host: Some(Host::Codex),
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
        let r = Configuration::parse(&g(json!([])))
            .unwrap()
            .registration("g")
            .unwrap();
        assert!(r.pairs().is_empty());
        let p = Principal {
            mode: Mode::G,
            host: Some(Host::Codex),
        };
        assert_eq!(
            decide(&r, &p, &Target::Server(LEARN_ID.to_owned())),
            Decision::Deny
        );
        // A Learn grant in a G profile list invalidates the file, one grant or all.
        for allow in [
            json!(["learn-search"]),
            json!(GRANTS),
            json!(["echo-synthetic", "learn-fetch-byte"]),
        ] {
            assert_eq!(
                Configuration::parse(&g(allow)).err(),
                Some(StartError::SettingsInvalid)
            );
        }
    }

    /// J2: the retired `run-fixed` token is an unknown grant in every list kind of a version 2 file.
    #[test]
    fn run_fixed_is_an_unknown_grant() {
        let with = |f: &dyn Fn(&mut Value)| {
            let mut v = serde_json::from_slice::<Value>(&learn_file()).unwrap();
            f(&mut v);
            Configuration::parse(v.to_string().as_bytes()).err()
        };
        let invalid = Some(StartError::SettingsInvalid);
        assert_eq!(with(&|_| {}), None);
        assert_eq!(with(&|v| v["user"] = json!(["run-fixed"])), invalid, "user");
        assert_eq!(
            with(&|v| v["hosts"]["codex"] = json!(["run-fixed"])),
            invalid,
            "host"
        );
        assert_eq!(
            with(&|v| v["profiles"]["h"]["allow"] = json!(["run-fixed"])),
            invalid,
            "H profile"
        );
        assert_eq!(
            with(&|v| {
                v["profiles"]["h"]["mode"] = json!("G");
                v["profiles"]["h"]["allow"] = json!(["run-fixed"]);
            }),
            invalid,
            "G profile"
        );
        assert_eq!(
            with(&|v| v["servers"][0]["allow"] = json!(["run-fixed"])),
            invalid,
            "server"
        );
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
        // The server list may hold only Learn grants for learn.
        for bad in [
            json!(["echo-synthetic"]),
            json!(["echo-found"]),
            json!(["slow-empty"]),
        ] {
            let v = with(&|v| v["servers"][0]["allow"] = bad.clone());
            assert_eq!(ok(v), invalid, "{bad}");
        }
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
        for learn in GRANTS {
            let v = file(
                json!([{"server_id": "synth", "allow": [learn]}]),
                h_profile(json!(GRANTS)),
            );
            assert_eq!(
                Configuration::parse(&v).err(),
                Some(StartError::SettingsInvalid),
                "{learn}"
            );
        }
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

    #[test]
    fn a_duplicate_member_carries_the_parsers_position() {
        let r = decode_at(b"{\"version\":3,\n \"mode\":\"G\",\"mode\":\"G\"}").unwrap_err();
        assert_eq!(r.error, StartError::SettingsDuplicate);
        let detail = r.detail.unwrap();
        let (line, column) = detail
            .strip_prefix("duplicate member at line ")
            .and_then(|s| s.split_once(" column "))
            .map(|(l, c)| (l.parse::<usize>().unwrap(), c.parse::<usize>().unwrap()))
            .expect("a position");
        assert_eq!(line, 2, "{detail}");
        assert!(column > 1, "{detail}");
    }

    fn v3(text: &str, host: Option<Host>) -> Result<Configuration, Refusal> {
        let selector = Selector::Host(host);
        Configuration::interpret(text.as_bytes(), &selector)
    }

    fn effective(text: &str, host: Option<Host>) -> (Mode, bool) {
        let c = v3(text, host).unwrap();
        let p = *c.profile(Selector::Host(host).label()).unwrap();
        assert_eq!(p.host, None);
        assert_eq!(c.version(), 3);
        (p.mode, p.record)
    }

    #[test]
    fn effective_mode_rows() {
        use Host::{ClaudeCode, Codex};
        let none = r#"{"version":3}"#;
        let h = r#"{"version":3,"mode":"H"}"#;
        let codex_g = r#"{"version":3,"mode":"H","hosts":{"codex":{"mode":"G"}}}"#;
        let both = r#"{"version":3,"hosts":{"claude-code":{"mode":"H"},"codex":{}}}"#;
        for (text, host, want) in [
            (none, None, Mode::G),
            (none, Some(Codex), Mode::G),
            (h, None, Mode::H),
            (h, Some(ClaudeCode), Mode::H),
            // A hosts entry applies only to its own Host and never without --host.
            (codex_g, Some(Codex), Mode::G),
            (codex_g, Some(ClaudeCode), Mode::H),
            (codex_g, None, Mode::H),
            (both, Some(ClaudeCode), Mode::H),
            (both, Some(Codex), Mode::G),
            (both, None, Mode::G),
        ] {
            assert_eq!(effective(text, host), (want, true), "{text} {host:?}");
        }
        // record defaults to true and can be turned off.
        assert!(effective(none, None).1);
        assert!(!effective(r#"{"version":3,"record":false}"#, None).1);
        assert!(effective(r#"{"version":3,"record":true}"#, None).1);
    }

    #[test]
    fn version_3_registers_the_exact_policy_with_no_downstream_server() {
        let g = v3(r#"{"version":3}"#, None).unwrap();
        let h = v3(r#"{"version":3,"mode":"H"}"#, None).unwrap();
        let (rg, rh) = (
            g.registration("default").unwrap(),
            h.registration("default").unwrap(),
        );
        assert!(rg.v2() && rh.v2() && !g.v2());
        assert!(rg.pairs().is_empty() && rh.pairs().is_empty());
        let (pg, ph) = (
            Principal {
                mode: Mode::G,
                host: None,
            },
            Principal {
                mode: Mode::H,
                host: None,
            },
        );
        assert_eq!(decide(&rg, &pg, &Target::Run), Decision::Allow);
        assert_eq!(decide(&rh, &ph, &Target::Run), Decision::Deny);
        assert_eq!(
            decide(&rg, &pg, &Target::Server(SERVER_ID.to_owned())),
            Decision::Deny
        );
    }

    #[test]
    fn every_invalid_version_3_form_names_its_path() {
        let rows: [(&str, &str); 22] = [
            ("[]", "wrong type at $"),
            ("3", "wrong type at $"),
            ("null", "wrong type at $"),
            ("{}", "missing member at $.version"),
            (r#"{"mode":"G"}"#, "missing member at $.version"),
            (r#"{"version":"3"}"#, "wrong type at $.version"),
            (r#"{"version":3.0}"#, "wrong type at $.version"),
            (r#"{"version":true}"#, "wrong type at $.version"),
            (r#"{"version":4}"#, "unsupported version at $.version"),
            (r#"{"version":0}"#, "unsupported version at $.version"),
            (r#"{"version":-3}"#, "unsupported version at $.version"),
            (r#"{"version":3,"x":1}"#, "unknown member in $"),
            (r#"{"version":3,"mode":"g"}"#, "unsupported value at $.mode"),
            (r#"{"version":3,"mode":1}"#, "wrong type at $.mode"),
            (r#"{"version":3,"hosts":[]}"#, "wrong type at $.hosts"),
            (
                r#"{"version":3,"hosts":{"x":{}}}"#,
                "unknown member in $.hosts",
            ),
            (
                r#"{"version":3,"hosts":{"codex":1}}"#,
                "wrong type at $.hosts.codex",
            ),
            (
                r#"{"version":3,"hosts":{"codex":{"x":1}}}"#,
                "unknown member in $.hosts.codex",
            ),
            (
                r#"{"version":3,"hosts":{"codex":{"mode":"X"}}}"#,
                "unsupported value at $.hosts.codex.mode",
            ),
            (
                r#"{"version":3,"hosts":{"claude-code":{"mode":false}}}"#,
                "wrong type at $.hosts.claude-code.mode",
            ),
            (r#"{"version":3,"record":"yes"}"#, "wrong type at $.record"),
            (r#"{"version":3,"record":null}"#, "wrong type at $.record"),
        ];
        for (text, detail) in rows {
            let r = v3(text, Some(Host::Codex)).err().unwrap();
            assert_eq!(r.error, StartError::SettingsInvalid, "{text}");
            assert_eq!(r.detail.as_deref(), Some(detail), "{text}");
        }
    }

    #[test]
    fn selector_and_version_must_agree() {
        let host = Selector::Host(None);
        let profile = Selector::Profile("session".into());
        let v1 = r#"{"version":1,"profiles":{},"servers":[]}"#;
        for (text, selector, detail) in [
            (v1, &host, "version 1 needs --profile at $.version"),
            (
                r#"{"version":2}"#,
                &host,
                "version 2 needs --profile at $.version",
            ),
            (
                r#"{"version":3}"#,
                &profile,
                "version 3 does not accept --profile at $.version",
            ),
            (
                r#"{"version":2}"#,
                &profile,
                "schema mismatch for version 2",
            ),
            (
                r#"{"version":1}"#,
                &profile,
                "schema mismatch for version 1",
            ),
        ] {
            let r = Configuration::interpret(text.as_bytes(), selector)
                .err()
                .unwrap();
            assert_eq!(r.error, StartError::SettingsInvalid, "{text}");
            assert_eq!(r.detail.as_deref(), Some(detail), "{text}");
        }
        assert!(Configuration::interpret(v1.as_bytes(), &profile).is_ok());
    }

    #[test]
    fn decode_reasons_carry_numbers_only() {
        let big = vec![b' '; MAX_SETTINGS_BYTES + 1];
        let r = decode_at(&big).unwrap_err();
        assert_eq!(
            (r.error, r.detail.as_deref()),
            (
                StartError::SettingsTooLarge,
                Some("file is larger than 65536 bytes")
            )
        );
        let r = decode_at(b"{\"version\": CANARY}").unwrap_err();
        assert_eq!(r.error, StartError::SettingsMalformed);
        let detail = r.detail.unwrap();
        assert!(
            detail.starts_with("not valid JSON at line 1 column "),
            "{detail}"
        );
        assert!(!detail.contains("CANARY"));
    }
}

//! R2 settings: `<state root>/settings.json`, strict version 3 with its server registry (p4-server-registry
//! S1-S4).

use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;

use std::path::Path;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value as Json, json};

use crate::start::{Refusal, StartError};

pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;
/// m2-run-code R6: the reserved discovery server ID. Outside the name grammar, and refused by name as well.
pub const RESERVED_ID: &str = "__codemode__";
/// S1: at most this many servers in the global scope plus any one repository's scope together.
pub const MAX_SERVERS: usize = 64;
/// server-scale S1: at most this many `keepAlive` servers over that same union, the live-link cap.
pub const MAX_KEEP_ALIVE: usize = 8;
/// S2: the first repository-key source; the working directory is the second.
pub const PROJECT_DIR_VAR: &str = "CLAUDE_PROJECT_DIR";
/// S1: the longest absolute `command` or repository key, in bytes.
const MAX_PATH_BYTES: usize = 260;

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
    pub record: bool,
}

/// A registry value: an `env` or header value, or an HTTP URL. Neither `Debug` nor any other output shows it
/// (S4); [`Secret::expose`] is the one way to read it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
impl Secret {
    /// A value of a test registry, as a loaded file would hold it.
    pub(crate) fn test(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}

/// An `env` entry or header value: a literal, or a reference to a variable of the Gateway's environment (S4).
#[derive(Clone, Debug)]
pub enum Value {
    Literal(Secret),
    Ref(String),
}

#[derive(Clone)]
pub enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, Value)>,
    },
    Http {
        url: Secret,
        headers: Vec<(String, Value)>,
    },
}

/// The kind only: no command, argument, name, URL or value.
impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stdio { .. } => "Stdio",
            Self::Http { .. } => "Http",
        })
    }
}

#[derive(Clone, Debug)]
pub struct ServerEntry {
    pub id: String,
    pub transport: Transport,
    /// None: every tool the server lists; an empty set: none (the server is registered but never started).
    pub allow: Option<BTreeSet<String>>,
    /// A value did not resolve or is not valid for its place (S4): the server stays registered and decided, and is
    /// unavailable at the point of use.
    pub unresolved: bool,
    /// server-scale S1: never stopped for idleness, eviction or collection cleanup.
    pub keep_alive: bool,
    /// long-parallel-runs S3: false allows one listing or call in flight on the server's link.
    pub parallel: bool,
}

/// The effective registered servers of a start, in ID order (S2, S3).
#[derive(Clone, Debug, Default)]
pub struct Registry {
    servers: Vec<ServerEntry>,
}

impl Registry {
    pub(crate) fn new(mut servers: Vec<ServerEntry>) -> Self {
        servers.sort_by(|a, b| a.id.cmp(&b.id));
        Self { servers }
    }

    pub fn servers(&self) -> &[ServerEntry] {
        &self.servers
    }

    pub fn get(&self, id: &str) -> Option<&ServerEntry> {
        self.servers.iter().find(|s| s.id == id)
    }

    /// The process snapshot (S4): every reference is read once from `var`. A reference to a variable that is absent,
    /// empty or not Unicode, and any value that is not valid for its place, marks only its own server unresolved.
    pub fn resolve(mut self, var: impl Fn(&str) -> Option<OsString>) -> Self {
        for server in &mut self.servers {
            let (values, valid) = match &mut server.transport {
                Transport::Stdio { env, .. } => (env, env_value as fn(&str) -> bool),
                Transport::Http { headers, .. } => (headers, header_value as fn(&str) -> bool),
            };
            for (_, value) in values {
                let resolved = match value {
                    Value::Literal(s) => valid(&s.0).then(|| s.clone()),
                    Value::Ref(name) => var(name)
                        .and_then(|v| v.into_string().ok())
                        .filter(|v| !v.is_empty() && valid(v))
                        .map(Secret),
                };
                match resolved {
                    Some(s) => *value = Value::Literal(s),
                    None => server.unresolved = true,
                }
            }
        }
        self
    }
}

/// An `env` value fits an environment block.
fn env_value(s: &str) -> bool {
    !s.contains('\0')
}

/// S6: 1-4096 bytes of printable ASCII and space.
fn header_value(s: &str) -> bool {
    (1..=4096).contains(&s.len()) && s.bytes().all(|b| (b' '..=b'~').contains(&b))
}

/// Names match `[a-z0-9-]{1,32}`.
pub fn valid_name(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

// serde_json keeps the last duplicate key, so duplicates are detected while building the Value.
const DUPLICATE: &str = "codemode duplicate json key";

struct Strict(Json);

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
        Ok(Strict(Json::Null))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Strict, A::Error> {
        let mut v = Vec::new();
        while let Some(Strict(x)) = seq.next_element()? {
            v.push(x);
        }
        Ok(Strict(Json::Array(v)))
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
        Ok(Strict(Json::Object(m)))
    }
}

/// Strict JSON: one value, no duplicate key, no trailing data; None otherwise (also used for relay frames).
pub fn strict_json(bytes: &[u8]) -> Option<Json> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let Strict(v) = Strict::deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some(v)
}

/// The strict decode with the reason of a refusal: a position is the parser's own line and column.
fn decode_at(bytes: &[u8]) -> Result<Json, Refusal> {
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
    value: &'a Json,
    path: &str,
    allowed: &[&str],
) -> Result<&'a Map<String, Json>, Refusal> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid(format!("wrong type at {path}")))?;
    if object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid(format!("unknown member in {path}")));
    }
    Ok(object)
}

/// An optional mode member at `path`.
fn v3_mode(value: Option<&Json>, path: &str) -> Result<Option<Mode>, Refusal> {
    match value {
        None => Ok(None),
        Some(Json::String(s)) => match s.as_str() {
            "G" => Ok(Some(Mode::G)),
            "H" => Ok(Some(Mode::H)),
            _ => Err(invalid(format!("unsupported value at {path}"))),
        },
        Some(_) => Err(invalid(format!("wrong type at {path}"))),
    }
}

/// Version 3 is the one schema; any other version is the refusal that names `$.version` (or `$` for a non-object).
fn version_of(value: &Json) -> Result<(), Refusal> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("wrong type at $"))?;
    match object.get("version") {
        None => Err(invalid("missing member at $.version")),
        Some(Json::Number(n)) => match (n.as_u64(), n.is_i64() || n.is_u64()) {
            (Some(3), _) => Ok(()),
            (_, true) => Err(invalid("unsupported version at $.version")),
            _ => Err(invalid("wrong type at $.version")),
        },
        Some(_) => Err(invalid("wrong type at $.version")),
    }
}

/// A drive letter, `:` and one or more `\<component>` parts, with no empty, `.` or `..` component, none of
/// `/ : * ? " < > |` and no last component ending in `.` or a space, which Windows reads away (S1 absolute `command`,
/// S3 repository key). The caller checks the byte cap.
fn canonical_path(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_alphabetic() || b[1] != b':' {
        return false;
    }
    let Some(rest) = s[2..].strip_prefix('\\') else {
        return false;
    };
    !rest.ends_with(['.', ' '])
        && rest.split('\\').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && !c.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
        })
}

/// S1: a bare `command` name, resolved at the start (S5); it does not end in `.` (so is neither `.` nor `..`), which
/// Windows reads away.
fn bare_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// Whether a `command` names a `.cmd` or `.bat` file (case-insensitive extension).
fn is_shim(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

/// `[A-Za-z_][A-Za-z0-9_]{0,127}`: an `env` name or a referenced variable.
fn env_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// S6: `[A-Za-z0-9-]{1,64}`, none of the names the request head owns.
fn header_name(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && ![
            "host",
            "connection",
            "transfer-encoding",
            "te",
            "upgrade",
            "expect",
            "cookie",
        ]
        .contains(&lower.as_str())
        && !["content-", "accept", "proxy-", "mcp-"]
            .iter()
            .any(|p| lower.starts_with(p))
}

/// S6 URL characters: letters, digits, `-._~!$&'()*+,;=:@/`, `%XX` and `extra`.
fn url_chars(s: &str, extra: &[u8]) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if !(b.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
            {
                return false;
            }
            i += 3;
        } else if b[i].is_ascii_alphanumeric()
            || b"-._~!$&'()*+,;=:@/".contains(&b[i])
            || extra.contains(&b[i])
        {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

/// S6: `https://` or `http://`, a host, an optional port, a path and an optional query. An `https` host is a DNS name
/// that is not an IP literal in any form a resolver reads (its last label is neither all digits nor `0x` and hex digits),
/// with labels of at most 63 bytes; an `http` host is a loopback name (its resolution is checked at the dial).
fn url_form(s: &str) -> bool {
    let (https, rest) = match (s.strip_prefix("https://"), s.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (_, Some(rest)) => (false, rest),
        _ => return false,
    };
    let (authority, target) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => match v6.split_once(']') {
            Some((inner, rest)) => (&authority[..inner.len() + 2], rest.strip_prefix(':')),
            None => return false,
        },
        None => match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    if authority.len() > host.len() + port.map_or(0, |p| p.len() + 1) {
        return false;
    }
    let port_ok = port.is_none_or(|p| {
        (1..=5).contains(&p.len())
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    });
    let host_ok = if https {
        let last = host.rsplit_once('.').map_or(host, |(_, l)| l);
        let hex = last.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("0x"))
            && last[2..].bytes().all(|b| b.is_ascii_hexdigit());
        host.len() <= 253
            && !last.bytes().all(|b| b.is_ascii_digit())
            && !hex
            && host.split('.').all(|l| {
                (1..=63).contains(&l.len())
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    } else {
        ["127.0.0.1", "[::1]", "localhost"].contains(&host)
    };
    port_ok
        && host_ok
        && path.starts_with('/')
        && url_chars(path, b"")
        && query.is_none_or(|q| url_chars(q, b"?"))
}

fn wrong_type(path: &str) -> Refusal {
    invalid(format!("wrong type at {path}"))
}

fn unsupported(path: &str) -> Refusal {
    invalid(format!("unsupported value at {path}"))
}

fn out_of_range(path: &str) -> Refusal {
    invalid(format!("value out of range at {path}"))
}

fn missing(path: &str) -> Refusal {
    invalid(format!("missing member at {path}"))
}

fn duplicate(path: &str) -> Refusal {
    Refusal::settings(
        StartError::SettingsDuplicate,
        format!("duplicate member at {path}"),
    )
}

/// An array of at most `max` strings at `path`.
fn strings<'a>(value: &'a Json, path: &str, max: usize) -> Result<Vec<&'a str>, Refusal> {
    let items = value.as_array().ok_or_else(|| wrong_type(path))?;
    let items = items
        .iter()
        .map(|v| v.as_str().ok_or_else(|| wrong_type(path)))
        .collect::<Result<Vec<_>, _>>()?;
    if items.len() > max {
        return Err(out_of_range(path));
    }
    Ok(items)
}

/// S1 `allow`: at most 64 distinct non-empty names of at most 128 bytes, no control character, not `*`.
fn allow(value: &Json, path: &str) -> Result<BTreeSet<String>, Refusal> {
    let mut set = BTreeSet::new();
    for tool in strings(value, path, 64)? {
        if tool.len() > 128 {
            return Err(out_of_range(path));
        }
        if tool.is_empty() || tool == "*" || tool.chars().any(char::is_control) {
            return Err(unsupported(path));
        }
        if !set.insert(tool.to_owned()) {
            return Err(duplicate(path));
        }
    }
    Ok(set)
}

/// S1 `command`: an absolute path of at most 260 bytes or a bare name.
fn command(value: &Json, path: &str) -> Result<String, Refusal> {
    let s = value.as_str().ok_or_else(|| wrong_type(path))?;
    if s.as_bytes().get(1) == Some(&b':') {
        if s.len() > MAX_PATH_BYTES {
            return Err(out_of_range(path));
        }
        if !canonical_path(s) {
            return Err(unsupported(path));
        }
    } else if !bare_name(s) {
        return Err(unsupported(path));
    }
    Ok(s.to_owned())
}

/// S1 `args`: at most 32 strings of at most 1024 bytes, no NUL; for a `.cmd` or `.bat` command no `"`, `%`, CR or LF.
fn args(value: &Json, path: &str, shim: bool) -> Result<Vec<String>, Refusal> {
    let items = strings(value, path, 32)?;
    for arg in &items {
        if arg.len() > 1024 {
            return Err(out_of_range(path));
        }
        if arg.contains('\0') || (shim && arg.contains(['"', '%', '\r', '\n'])) {
            return Err(unsupported(path));
        }
    }
    Ok(items.into_iter().map(str::to_owned).collect())
}

/// An `env` or header value at `path`: a string, or an object with exactly the member `env` naming a variable.
fn value(v: &Json, path: &str) -> Result<Value, Refusal> {
    match v {
        Json::String(s) => Ok(Value::Literal(Secret(s.clone()))),
        Json::Object(_) => {
            let o = v3_object(v, path, &["env"])?;
            let name_path = format!("{path}.env");
            let name = o.get("env").ok_or_else(|| missing(&name_path))?;
            let name = name.as_str().ok_or_else(|| wrong_type(&name_path))?;
            if !env_name(name) {
                return Err(unsupported(&name_path));
            }
            Ok(Value::Ref(name.to_owned()))
        }
        _ => Err(wrong_type(path)),
    }
}

/// S1 `env`: at most 16 entries; a name of the variable grammar that is not `SystemRoot`, unique case-insensitively
/// (an environment block compares names that way, S5).
fn env(v: &Json, path: &str) -> Result<Vec<(String, Value)>, Refusal> {
    let o = v.as_object().ok_or_else(|| wrong_type(path))?;
    if o.len() > 16 {
        return Err(out_of_range(path));
    }
    let entry = format!("{path}.*");
    let mut seen = HashSet::new();
    o.iter()
        .map(|(name, v)| {
            if !env_name(name) || name.eq_ignore_ascii_case("SystemRoot") {
                return Err(unsupported(&entry));
            }
            if !seen.insert(name.to_ascii_uppercase()) {
                return Err(duplicate(&entry));
            }
            Ok((name.clone(), value(v, &entry)?))
        })
        .collect()
}

/// S6 `headers`: at most 4 entries, names unique case-insensitively.
fn headers(v: &Json, path: &str) -> Result<Vec<(String, Value)>, Refusal> {
    let o = v.as_object().ok_or_else(|| wrong_type(path))?;
    if o.len() > 4 {
        return Err(out_of_range(path));
    }
    let entry = format!("{path}.*");
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (name, v) in o {
        if !header_name(name) {
            return Err(unsupported(&entry));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(duplicate(&entry));
        }
        out.push((name.clone(), value(v, &entry)?));
    }
    Ok(out)
}

/// One server entry at `path` (S1).
fn server(v: &Json, path: &str, id: &str) -> Result<ServerEntry, Refusal> {
    let o = v.as_object().ok_or_else(|| wrong_type(path))?;
    let transport_path = format!("{path}.transport");
    let stdio = match o.get("transport") {
        None => return Err(missing(&transport_path)),
        Some(Json::String(t)) if t == "stdio" => true,
        Some(Json::String(t)) if t == "http" => false,
        Some(Json::String(_)) => return Err(unsupported(&transport_path)),
        Some(_) => return Err(wrong_type(&transport_path)),
    };
    let members: &[&str] = if stdio {
        &[
            "transport",
            "allow",
            "keepAlive",
            "parallel",
            "command",
            "args",
            "env",
        ]
    } else {
        &[
            "transport",
            "allow",
            "keepAlive",
            "parallel",
            "url",
            "headers",
        ]
    };
    v3_object(v, path, members)?;
    let allow = match o.get("allow") {
        Some(a) => Some(allow(a, &format!("{path}.allow"))?),
        None => None,
    };
    let flag = |name: &str, default: bool| match o.get(name) {
        Some(Json::Bool(b)) => Ok(*b),
        Some(_) => Err(wrong_type(&format!("{path}.{name}"))),
        None => Ok(default),
    };
    let keep_alive = flag("keepAlive", false)?;
    let parallel = flag("parallel", true)?;
    let member = |name: &str| (o.get(name), format!("{path}.{name}"));
    let transport = if stdio {
        let (value, at) = member("command");
        let command = command(value.ok_or_else(|| missing(&at))?, &at)?;
        let args = match member("args") {
            (Some(value), at) => args(value, &at, is_shim(&command))?,
            (None, _) => Vec::new(),
        };
        let env = match member("env") {
            (Some(value), at) => env(value, &at)?,
            (None, _) => Vec::new(),
        };
        Transport::Stdio { command, args, env }
    } else {
        let (value, at) = member("url");
        let url = value
            .ok_or_else(|| missing(&at))?
            .as_str()
            .ok_or_else(|| wrong_type(&at))?;
        if url.len() > 2048 {
            return Err(out_of_range(&at));
        }
        if !url_form(url) {
            return Err(unsupported(&at));
        }
        let headers = match member("headers") {
            (Some(value), at) => headers(value, &at)?,
            (None, _) => Vec::new(),
        };
        Transport::Http {
            url: Secret(url.to_owned()),
            headers,
        }
    };
    Ok(ServerEntry {
        id: id.to_owned(),
        transport,
        allow,
        unresolved: false,
        keep_alive,
        parallel,
    })
}

/// One `servers` object at `path`; `ids` holds every server ID of the file, so an ID is unique across scopes.
fn servers(v: &Json, path: &str, ids: &mut HashSet<String>) -> Result<Vec<ServerEntry>, Refusal> {
    let o = v.as_object().ok_or_else(|| wrong_type(path))?;
    let entry = format!("{path}.*");
    let mut out = Vec::new();
    for (id, v) in o {
        if id == RESERVED_ID || !valid_name(id) {
            return Err(unsupported(&entry));
        }
        let server = server(v, &entry, id)?;
        if !ids.insert(id.clone()) {
            return Err(duplicate(&entry));
        }
        out.push(server);
    }
    Ok(out)
}

/// The `keepAlive` servers of a scope (server-scale S1).
fn kept(servers: &[ServerEntry]) -> usize {
    servers.iter().filter(|s| s.keep_alive).count()
}

/// The one key source of a start (S2), read once and the same for every Host: `CLAUDE_PROJECT_DIR` when it is a valid
/// key, else the working directory when that is, else none. No `roots/list`, project file, argument or tool output is
/// a source.
pub fn key_source(
    var: impl FnOnce(&str) -> Option<OsString>,
    cwd: impl FnOnce() -> Option<OsString>,
) -> Option<OsString> {
    let valid = |s: &OsString| repository_key(Some(s)).is_some();
    var(PROJECT_DIR_VAR)
        .filter(valid)
        .or_else(|| cwd().filter(valid))
}

/// The canonical repository key of a start (S3): `/` read as `\`, one `\\?\` prefix and one trailing `\` dropped; None
/// for a source that is absent or not Unicode, or one that is not canonical after that. Nothing touches the file
/// system.
pub fn repository_key(source: Option<&OsStr>) -> Option<String> {
    let mut key = source?.to_str()?.replace('/', "\\");
    if let Some(rest) = key.strip_prefix(r"\\?\") {
        key = rest.to_owned();
    }
    if key.ends_with('\\') {
        key.pop();
    }
    (key.len() <= MAX_PATH_BYTES && canonical_path(&key)).then_some(key)
}

/// Whether a repository entry's key equals the start's key or is a component prefix of it, comparing whole
/// components ASCII case-insensitively.
fn key_matches(entry: &str, start: &str) -> bool {
    let (e, s) = (entry.as_bytes(), start.as_bytes());
    s.len() >= e.len()
        && s[..e.len()].eq_ignore_ascii_case(e)
        && s.get(e.len()).is_none_or(|b| *b == b'\\')
}

/// A parsed, fixed process snapshot of a start: the effective profile and the effective registry (S3), its references
/// not yet read.
pub struct Configuration {
    profile: Profile,
    registry: Registry,
    /// The top-level `mode` and the `hosts` entries (claude-code, codex), kept so the mode can be frozen later, at the
    /// first client identity (S2).
    modes: (Option<Mode>, [Option<Mode>; 2]),
}

impl Configuration {
    /// The loader of the start (I5): reads `<root>/settings.json` once, or takes the version 3 defaults when there is
    /// no file. `host` is the `--host` value and `source` the one repository-key source `main.rs` read for it
    /// ([`key_source`]). No owner, DACL, volume, link or file-ID check applies to the file or its directories.
    pub fn select(
        root: &Path,
        host: Option<Host>,
        source: Option<&OsStr>,
    ) -> Result<Self, Refusal> {
        use std::io::Read;
        let file = match std::fs::File::open(root.join("settings.json")) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Self::version_3(&json!({"version": 3}), host, None);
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
        Self::interpret(json, host, source)
    }

    fn interpret(
        bytes: &[u8],
        host: Option<Host>,
        source: Option<&OsStr>,
    ) -> Result<Self, Refusal> {
        let value = decode_at(bytes)?;
        version_of(&value)?;
        Self::version_3(&value, host, source)
    }

    /// Version 3 (I4): `mode`, `hosts.<host>.mode`, `record`, `servers` and `repositories`, all optional. The effective
    /// mode is the `--host` entry's, else `mode`, else G. Every scope is validated; the effective set is `servers`
    /// plus the servers of the longest repository key that matches the start's key (S3).
    fn version_3(
        value: &Json,
        host: Option<Host>,
        source: Option<&OsStr>,
    ) -> Result<Self, Refusal> {
        let top = v3_object(
            value,
            "$",
            &[
                "version",
                "mode",
                "hosts",
                "record",
                "servers",
                "repositories",
            ],
        )?;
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
            Some(Json::Bool(b)) => *b,
            Some(_) => return Err(invalid("wrong type at $.record")),
        };
        Ok(Self {
            profile: Profile {
                mode: effective_mode(mode, &by_host, host),
                record,
            },
            registry: registry(top, repository_key(source).as_deref())?,
            modes: (mode, by_host),
        })
    }

    /// The profile of the Host the start was built for (the `--host` value).
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// The profile once the Host is known (S2): the `hosts` entry of `host`, else the top-level `mode`, else G.
    pub fn profile_for(&self, host: Option<Host>) -> Profile {
        Profile {
            mode: effective_mode(self.modes.0, &self.modes.1, host),
            record: self.profile.record,
        }
    }

    /// The registry snapshot of the start, every reference read once from `var` (S4).
    pub fn registry(&self, var: impl Fn(&str) -> Option<OsString>) -> Registry {
        self.registry.clone().resolve(var)
    }
}

/// The effective mode: the `hosts` entry of `host`, else the top-level `mode`, else G.
fn effective_mode(mode: Option<Mode>, by_host: &[Option<Mode>; 2], host: Option<Host>) -> Mode {
    let from_host = host.and_then(|h| {
        V3_HOSTS
            .iter()
            .position(|(_, known)| *known == h)
            .and_then(|i| by_host[i])
    });
    from_host.or(mode).unwrap_or(Mode::G)
}

/// S1 and S3: every scope validated, the limits checked for the global scope with each repository's, then the
/// effective set for `key`. A repository entry that does not match is otherwise inert.
fn registry(top: &Map<String, Json>, key: Option<&str>) -> Result<Registry, Refusal> {
    let mut ids = HashSet::new();
    let global = match top.get("servers") {
        Some(v) => servers(v, "$.servers", &mut ids)?,
        None => Vec::new(),
    };
    if global.len() > MAX_SERVERS || kept(&global) > MAX_KEEP_ALIVE {
        return Err(out_of_range("$.servers"));
    }
    let mut repositories = Vec::new();
    if let Some(v) = top.get("repositories") {
        let o = v.as_object().ok_or_else(|| wrong_type("$.repositories"))?;
        let mut keys = HashSet::new();
        for (repo, entry) in o {
            let path = "$.repositories.*";
            if repo.len() > MAX_PATH_BYTES {
                return Err(out_of_range(path));
            }
            if !canonical_path(repo) {
                return Err(unsupported(path));
            }
            if !keys.insert(repo.to_ascii_lowercase()) {
                return Err(duplicate(path));
            }
            let entry = v3_object(entry, path, &["servers"])?;
            let path = "$.repositories.*.servers";
            let list = servers(
                entry.get("servers").ok_or_else(|| missing(path))?,
                path,
                &mut ids,
            )?;
            if global.len() + list.len() > MAX_SERVERS
                || kept(&global) + kept(&list) > MAX_KEEP_ALIVE
            {
                return Err(out_of_range(path));
            }
            repositories.push((repo, list));
        }
    }
    let matched = key.and_then(|key| {
        repositories
            .into_iter()
            .filter(|(repo, _)| key_matches(repo, key))
            .max_by_key(|(repo, _)| repo.len())
    });
    let mut effective = global;
    effective.extend(matched.into_iter().flat_map(|(_, list)| list));
    Ok(Registry::new(effective))
}

fn unreadable() -> Refusal {
    Refusal::settings(StartError::SettingsUnreadable, "cannot read the file")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::os::windows::ffi::OsStringExt;

    use serde_json::json;

    use super::*;
    use crate::broker::{Decision, Principal, Registration, Target, decide};

    const CC: Option<Host> = Some(Host::ClaudeCode);
    const CX: Option<Host> = Some(Host::Codex);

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
        Configuration::interpret(text.as_bytes(), host, None)
    }

    /// The effective registry of a start at `source`, every reference unset.
    fn at(text: &str, host: Option<Host>, source: Option<&str>) -> Registry {
        Configuration::interpret(text.as_bytes(), host, source.map(OsStr::new))
            .unwrap()
            .registry(|_| None)
    }

    fn ids(r: &Registry) -> Vec<&str> {
        r.servers().iter().map(|s| s.id.as_str()).collect()
    }

    fn effective(text: &str, host: Option<Host>) -> (Mode, bool) {
        let p = v3(text, host).unwrap().profile();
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
            Registration::from(g.registry(|_| None)),
            Registration::from(h.registry(|_| None)),
        );
        assert!(rg.pairs().is_empty() && rh.pairs().is_empty());
        assert!(rg.registry().servers().is_empty() && rh.registry().servers().is_empty());
        let (pg, ph) = (Principal { mode: Mode::G }, Principal { mode: Mode::H });
        assert_eq!(decide(&rg, &pg, &Target::Run), Decision::Allow);
        assert_eq!(decide(&rh, &ph, &Target::Run), Decision::Deny);
        assert_eq!(
            decide(&rg, &pg, &Target::Server("synth".to_owned())),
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

    /// The example of S1 (synthetic) and every other documented form.
    #[test]
    fn registry_accepts_the_documented_forms() {
        let example = r#"{
            "version": 3,
            "servers": {
                "learn": {"transport": "http", "url": "https://learn.microsoft.com/api/mcp"}
            },
            "repositories": {
                "C:\\work\\app": {
                    "servers": {
                        "notes": {"transport": "stdio", "command": "C:\\tools\\notes\\server.exe",
                                  "args": ["--read-only"], "env": {"NOTES_TOKEN": {"env": "NOTES_TOKEN"}}, "allow": ["search"]}
                    }
                }
            }
        }"#;
        let r = at(example, CC, Some(r"C:\work\app"));
        assert_eq!(ids(&r), ["learn", "notes"]);
        let learn = r.get("learn").unwrap();
        let Transport::Http { url, headers } = &learn.transport else {
            panic!("learn is an http entry");
        };
        assert_eq!(url.expose(), "https://learn.microsoft.com/api/mcp");
        assert!(headers.is_empty() && learn.allow.is_none() && !learn.unresolved);
        let notes = r.get("notes").unwrap();
        assert_eq!(notes.allow, Some(BTreeSet::from(["search".to_owned()])));
        let Transport::Stdio { command, args, env } = &notes.transport else {
            panic!("notes is a stdio entry");
        };
        assert_eq!(command, r"C:\tools\notes\server.exe");
        assert_eq!(args, &["--read-only"]);
        assert!(
            matches!(env.as_slice(), [(name, Value::Ref(var))] if name == "NOTES_TOKEN" && var == "NOTES_TOKEN")
        );
        // Its variable is unset here: registered, and unresolved.
        assert!(notes.unresolved);
        // Without a key the repository scope is inert.
        assert_eq!(ids(&at(example, CC, None)), ["learn"]);
        // The key does not depend on a Host (S2).
        assert_eq!(
            ids(&at(example, None, Some(r"C:\work\app"))),
            ["learn", "notes"]
        );

        let forms = r#"{"version": 3, "servers": {
            "abs": {"transport": "stdio", "command": "c:\\Tools\\a b\\srv.exe", "allow": []},
            "bare": {"transport": "stdio", "command": "npx", "args": ["-y", "pkg@1", "%x%"],
                     "env": {"PATH_X": "literal", "_A1": {"env": "B"}}},
            "shim": {"transport": "stdio", "command": "tool.CMD", "args": ["plain", "x=y"]},
            "q": {"transport": "http", "url": "https://example.com:8443/mcp/v1?key=v%20a&x=1?y",
                  "headers": {"X-Api-Key": {"env": "K"}, "Authorization": "Bearer t"}, "allow": ["a", "b"]},
            "local": {"transport": "http", "url": "http://127.0.0.1:3000/"},
            "v6": {"transport": "http", "url": "http://[::1]/mcp"},
            "lh": {"transport": "http", "url": "http://localhost:80/x"}
        }}"#;
        let r = v3(forms, None)
            .unwrap()
            .registry(|name| ["B", "K"].contains(&name).then(|| OsString::from("v")));
        assert_eq!(ids(&r), ["abs", "bare", "lh", "local", "q", "shim", "v6"]);
        assert!(r.servers().iter().all(|s| !s.unresolved));
        let allow = |id: &str| r.get(id).unwrap().allow.clone();
        assert_eq!(allow("abs"), Some(BTreeSet::new()));
        assert_eq!(allow("bare"), None);
        assert_eq!(
            allow("q"),
            Some(BTreeSet::from(["a".to_owned(), "b".to_owned()]))
        );
        let Transport::Http { headers, .. } = &r.get("q").unwrap().transport else {
            panic!("q is an http entry");
        };
        let mut values: Vec<_> = headers
            .iter()
            .map(|(name, v)| match v {
                Value::Literal(s) => (name.as_str(), s.expose()),
                Value::Ref(_) => panic!("resolved"),
            })
            .collect();
        values.sort();
        assert_eq!(values, [("Authorization", "Bearer t"), ("X-Api-Key", "v")]);
        // A file without the new members keeps its meaning: no server.
        let plain = v3(r#"{"version":3,"mode":"H","record":false}"#, CC).unwrap();
        assert!(plain.registry(|_| None).servers().is_empty());
        assert_eq!(
            plain.profile(),
            Profile {
                mode: Mode::H,
                record: false
            }
        );
    }

    /// The refusal of a file whose one server entry is `entry`.
    fn server_refusal(entry: Json) -> Refusal {
        let text = json!({"version": 3, "servers": {"s": entry}}).to_string();
        v3(&text, CX).err().expect("refused")
    }

    #[test]
    fn every_invalid_registry_form_names_its_path() {
        let invalid = StartError::SettingsInvalid;
        let check = |r: Refusal, detail: &str, label: &str| {
            assert_eq!(r.error, invalid, "{label}");
            assert_eq!(r.detail.as_deref(), Some(detail), "{label}");
            assert!(!r.line().contains("CANARY"), "{label}");
        };
        // Whole files.
        for (text, detail) in [
            (r#"{"version":1}"#, "unsupported version at $.version"),
            (r#"{"version":2}"#, "unsupported version at $.version"),
            (r#"{"version":3,"servers":[]}"#, "wrong type at $.servers"),
            (
                r#"{"version":3,"repositories":[]}"#,
                "wrong type at $.repositories",
            ),
            (
                r#"{"version":3,"servers":{"s":1}}"#,
                "wrong type at $.servers.*",
            ),
            (
                r#"{"version":3,"repositories":{"C:\\r":1}}"#,
                "wrong type at $.repositories.*",
            ),
            (
                r#"{"version":3,"repositories":{"C:\\r":{}}}"#,
                "missing member at $.repositories.*.servers",
            ),
            (
                r#"{"version":3,"repositories":{"C:\\r":{"servers":{},"x":1}}}"#,
                "unknown member in $.repositories.*",
            ),
            (
                r#"{"version":3,"repositories":{"C:\\r":{"servers":[]}}}"#,
                "wrong type at $.repositories.*.servers",
            ),
            (
                r#"{"version":3,"repositories":{"C:\\r":{"servers":{"s":{}}}}}"#,
                "missing member at $.repositories.*.servers.*.transport",
            ),
        ] {
            check(v3(text, CX).err().unwrap(), detail, text);
        }
        // Bad server IDs and the reserved one.
        for id in ["CANARY", "a_b", "", &"a".repeat(33), "a.b", RESERVED_ID] {
            let text =
                json!({"version": 3, "servers": {id: {"transport": "stdio", "command": "a"}}});
            check(
                v3(&text.to_string(), CX).err().unwrap(),
                "unsupported value at $.servers.*",
                id,
            );
        }
        // Non-canonical repository keys and an over-long one.
        let long_key = format!("C:\\{}", "a".repeat(258));
        for (key, detail) in [
            ("CANARY", "unsupported value at $.repositories.*"),
            ("C:\\", "unsupported value at $.repositories.*"),
            ("C:", "unsupported value at $.repositories.*"),
            ("C:\\a\\", "unsupported value at $.repositories.*"),
            ("C:/a", "unsupported value at $.repositories.*"),
            ("C:\\a\\..\\b", "unsupported value at $.repositories.*"),
            ("\\\\?\\C:\\a", "unsupported value at $.repositories.*"),
            ("\\\\server\\share", "unsupported value at $.repositories.*"),
            (long_key.as_str(), "value out of range at $.repositories.*"),
        ] {
            let text = json!({"version": 3, "repositories": {key: {"servers": {}}}});
            check(v3(&text.to_string(), CX).err().unwrap(), detail, key);
        }
        let stdio = |extra: Json| {
            let mut entry = json!({"transport": "stdio", "command": "a"});
            for (k, v) in extra.as_object().unwrap() {
                entry[k] = v.clone();
            }
            entry
        };
        let http = |extra: Json| {
            let mut entry = json!({"transport": "http", "url": "https://example.com/"});
            for (k, v) in extra.as_object().unwrap() {
                entry[k] = v.clone();
            }
            entry
        };
        let many = |n: usize| (0..n).map(|i| format!("t{i}")).collect::<Vec<_>>();
        let pairs = |n: usize| {
            (0..n)
                .map(|i| (format!("N{i}"), json!("v")))
                .collect::<serde_json::Map<_, _>>()
        };
        let long_command = format!("C:\\{}", "a".repeat(258));
        let long_url = format!("https://example.com/{}", "a".repeat(2029));
        let rows: Vec<(Json, &str)> = vec![
            // The transport, unknown members and the other transport's members.
            (json!({}), "missing member at $.servers.*.transport"),
            (
                json!({"transport": 1}),
                "wrong type at $.servers.*.transport",
            ),
            (
                json!({"transport": "sse"}),
                "unsupported value at $.servers.*.transport",
            ),
            (
                stdio(json!({"x": "CANARY"})),
                "unknown member in $.servers.*",
            ),
            (
                stdio(json!({"url": "https://example.com/"})),
                "unknown member in $.servers.*",
            ),
            (
                stdio(json!({"headers": {}})),
                "unknown member in $.servers.*",
            ),
            (
                http(json!({"command": "a"})),
                "unknown member in $.servers.*",
            ),
            (http(json!({"args": []})), "unknown member in $.servers.*"),
            (http(json!({"env": {}})), "unknown member in $.servers.*"),
            // command.
            (
                json!({"transport": "stdio"}),
                "missing member at $.servers.*.command",
            ),
            (
                stdio(json!({"command": 1})),
                "wrong type at $.servers.*.command",
            ),
            (
                stdio(json!({"command": long_command})),
                "value out of range at $.servers.*.command",
            ),
            // keepAlive.
            (
                stdio(json!({"keepAlive": 1})),
                "wrong type at $.servers.*.keepAlive",
            ),
            (
                http(json!({"keepAlive": "yes"})),
                "wrong type at $.servers.*.keepAlive",
            ),
            // allow.
            (
                stdio(json!({"allow": "a"})),
                "wrong type at $.servers.*.allow",
            ),
            (
                stdio(json!({"allow": [1]})),
                "wrong type at $.servers.*.allow",
            ),
            (
                stdio(json!({"allow": ["*"]})),
                "unsupported value at $.servers.*.allow",
            ),
            (
                stdio(json!({"allow": [""]})),
                "unsupported value at $.servers.*.allow",
            ),
            (
                stdio(json!({"allow": ["CANARY\u{7}"]})),
                "unsupported value at $.servers.*.allow",
            ),
            (
                stdio(json!({"allow": many(65)})),
                "value out of range at $.servers.*.allow",
            ),
            (
                stdio(json!({"allow": ["a".repeat(129)]})),
                "value out of range at $.servers.*.allow",
            ),
            // args.
            (
                stdio(json!({"args": "CANARY"})),
                "wrong type at $.servers.*.args",
            ),
            (
                stdio(json!({"args": [1]})),
                "wrong type at $.servers.*.args",
            ),
            (
                stdio(json!({"args": many(33)})),
                "value out of range at $.servers.*.args",
            ),
            (
                stdio(json!({"args": ["a".repeat(1025)]})),
                "value out of range at $.servers.*.args",
            ),
            (
                stdio(json!({"args": ["CANARY\u{0}"]})),
                "unsupported value at $.servers.*.args",
            ),
            // env.
            (stdio(json!({"env": []})), "wrong type at $.servers.*.env"),
            (
                stdio(json!({"env": pairs(17)})),
                "value out of range at $.servers.*.env",
            ),
            (
                stdio(json!({"env": {"A": 1}})),
                "wrong type at $.servers.*.env.*",
            ),
            (
                stdio(json!({"env": {"A": ["CANARY"]}})),
                "wrong type at $.servers.*.env.*",
            ),
            (
                stdio(json!({"env": {"A": {"env": "B", "x": "CANARY"}}})),
                "unknown member in $.servers.*.env.*",
            ),
            (
                stdio(json!({"env": {"A": {}}})),
                "missing member at $.servers.*.env.*.env",
            ),
            (
                stdio(json!({"env": {"A": {"env": 1}}})),
                "wrong type at $.servers.*.env.*.env",
            ),
            (
                stdio(json!({"env": {"A": {"env": "CANARY-1"}}})),
                "unsupported value at $.servers.*.env.*.env",
            ),
            (
                stdio(json!({"env": {"A": {"env": "a".repeat(129)}}})),
                "unsupported value at $.servers.*.env.*.env",
            ),
            // url.
            (
                json!({"transport": "http"}),
                "missing member at $.servers.*.url",
            ),
            (http(json!({"url": 1})), "wrong type at $.servers.*.url"),
            (
                http(json!({"url": long_url})),
                "value out of range at $.servers.*.url",
            ),
            // headers.
            (
                http(json!({"headers": []})),
                "wrong type at $.servers.*.headers",
            ),
            (
                http(json!({"headers": pairs(5)})),
                "value out of range at $.servers.*.headers",
            ),
            (
                http(json!({"headers": {"X-A": 1}})),
                "wrong type at $.servers.*.headers.*",
            ),
            (
                http(json!({"headers": {"X-A": {"env": "CANARY-1"}}})),
                "unsupported value at $.servers.*.headers.*.env",
            ),
        ];
        for (entry, detail) in rows {
            let label = entry.to_string();
            check(server_refusal(entry), detail, &label);
        }
        // Non-canonical absolute commands and bad bare names.
        for command in [
            "C:\\",
            "C:",
            "C:\\a\\..\\b",
            "C:\\a\\.\\b",
            "C:\\a\\\\b",
            "C:\\a\\",
            "C:/a/b",
            "C:\\a*b",
            "C:\\a|b",
            "C:\\CANARY<",
            "1:\\a",
            "\\\\server\\share\\x.exe",
            "",
            ".",
            "..",
            "a b",
            "a\\b.exe",
            "a/b",
            "naïve",
            "CANARY:",
            &"a".repeat(65),
            // A trailing dot or space, which Windows reads away (a .cmd or .bat name would pass as another).
            "x.cmd.",
            "X.BAT..",
            "C:\\t\\x.cmd ",
        ] {
            check(
                server_refusal(stdio(json!({"command": command}))),
                "unsupported value at $.servers.*.command",
                command,
            );
        }
        // A .cmd or .bat command, absolute or bare, refuses quotes, percent signs and line breaks in its arguments.
        for command in ["x.cmd", "X.BAT", "C:\\t\\x.Cmd"] {
            for arg in ["CANARY\"", "%CANARY%", "a\rb", "a\nb"] {
                check(
                    server_refusal(stdio(json!({"command": command, "args": [arg]}))),
                    "unsupported value at $.servers.*.args",
                    command,
                );
            }
        }
        // env names: the grammar, and not SystemRoot in any case.
        for name in [
            "1A",
            "A-B",
            "",
            "CANARY-X",
            "SystemRoot",
            "SYSTEMROOT",
            &"a".repeat(129),
        ] {
            check(
                server_refusal(stdio(json!({"env": {name: "v"}}))),
                "unsupported value at $.servers.*.env.*",
                name,
            );
        }
        // URLs outside the S6 form.
        for url in [
            "ftp://CANARY/",
            "https://example.com",
            "https://CANARY@example.com/",
            "https://example.com/#CANARY",
            "https://example.com/a b",
            "https://example.com/a\"b",
            "https://example.com/%zz",
            "https://example.com/?a#b",
            "https://1.2.3.4/",
            "https://[::1]/",
            "https://exa_mple.com/",
            "https://example..com/",
            "https://.example.com/",
            "https://example.com:0/",
            "https://example.com:65536/",
            "https://example.com:/",
            "https://example.com:x/",
            // IPv4 literals in the forms a resolver reads, and a label over 63 bytes.
            "https://127.1/",
            "https://2130706433/",
            "https://0x7f000001/",
            "https://a.0X1F/",
            &format!("https://{}.example/", "a".repeat(64)),
            "HTTPS://example.com/",
            "http://example.com/",
            "http://127.0.0.2/",
            "http://[::1]x/",
            "http://[::2]/",
            " https://example.com/",
        ] {
            check(
                server_refusal(http(json!({"url": url}))),
                "unsupported value at $.servers.*.url",
                url,
            );
        }
        // The boundaries that stay DNS names: a 63-byte label, numeric and hex labels before a last label of letters.
        for url in [
            format!("https://{}.example/", "a".repeat(63)),
            "https://1.2.3.example/".to_owned(),
            "https://0x7f.example/".to_owned(),
        ] {
            let text = json!({"version": 3, "servers": {"s": http(json!({"url": url}))}});
            assert!(v3(&text.to_string(), CX).is_ok(), "{url}");
        }
        // Header names: the grammar and the names the request head owns.
        for name in [
            "Host",
            "content-type",
            "Content-Length",
            "Accept",
            "Accept-Language",
            "connection",
            "Transfer-Encoding",
            "TE",
            "upgrade",
            "expect",
            "proxy-authorization",
            "Cookie",
            "Mcp-Session-Id",
            "MCP-Protocol-Version",
            "a b",
            "",
            "CANARY_X",
            &"a".repeat(65),
        ] {
            check(
                server_refusal(http(json!({"headers": {name: "CANARY"}}))),
                "unsupported value at $.servers.*.headers.*",
                name,
            );
        }
    }

    /// Two declared `env` names equal case-insensitively refuse as a duplicate (one environment block variable).
    #[test]
    fn env_names_are_unique_case_insensitively() {
        let file = |env: Json| {
            json!({"version": 3, "servers": {"a": {"transport": "stdio", "command": "a", "env": env}}})
                .to_string()
        };
        let r = v3(&file(json!({"API_KEY": "1", "api_key": "2"})), CX)
            .err()
            .expect("refused");
        assert_eq!(r.error, StartError::SettingsDuplicate);
        assert_eq!(
            r.detail.as_deref(),
            Some("duplicate member at $.servers.*.env.*")
        );
        assert!(v3(&file(json!({"API_KEY": "1", "API_KEY2": "2"})), CX).is_ok());
    }

    #[test]
    fn ids_and_keys_are_unique() {
        let entry = json!({"transport": "stdio", "command": "a"});
        let refusal = |file: Json| v3(&file.to_string(), CX).err().expect("refused");
        let check = |r: Refusal, detail: &str| {
            assert_eq!(r.error, StartError::SettingsDuplicate, "{detail}");
            assert_eq!(r.detail.as_deref(), Some(detail));
        };
        // An ID in the global scope and a repository's, or in two repositories.
        check(
            refusal(json!({"version": 3, "servers": {"a": entry},
                "repositories": {"C:\\r": {"servers": {"a": entry}}}})),
            "duplicate member at $.repositories.*.servers.*",
        );
        check(
            refusal(json!({"version": 3, "repositories": {
                "C:\\r": {"servers": {"a": entry}}, "C:\\s": {"servers": {"a": entry}}}})),
            "duplicate member at $.repositories.*.servers.*",
        );
        // Two keys equal under the ASCII case-insensitive compare.
        check(
            refusal(json!({"version": 3, "repositories": {
                "C:\\Work\\App": {"servers": {}}, "c:\\work\\app": {"servers": {}}}})),
            "duplicate member at $.repositories.*",
        );
        // A repeated allow entry, and header names equal case-insensitively.
        check(
            refusal(
                json!({"version": 3, "servers": {"a": {"transport": "stdio", "command": "a",
                "allow": ["x", "y", "x"]}}}),
            ),
            "duplicate member at $.servers.*.allow",
        );
        check(
            refusal(json!({"version": 3, "servers": {"a": {"transport": "http",
                "url": "https://example.com/", "headers": {"X-A": "1", "x-a": "2"}}}})),
            "duplicate member at $.servers.*.headers.*",
        );
        // Distinct IDs, the same tool names on two servers and nested distinct keys are fine.
        let ok = json!({"version": 3,
            "servers": {"a": {"transport": "stdio", "command": "a", "allow": ["x"]}},
            "repositories": {
                "C:\\r": {"servers": {"b": {"transport": "stdio", "command": "b", "allow": ["x"]}}},
                "C:\\r\\s": {"servers": {"c": entry}},
                "C:\\r2": {"servers": {}}}});
        assert!(v3(&ok.to_string(), CX).is_ok());
    }

    #[test]
    fn registry_limits() {
        let stdio = |allow: Option<Vec<String>>| match allow {
            Some(a) => json!({"transport": "stdio", "command": "a", "allow": a}),
            None => json!({"transport": "stdio", "command": "a"}),
        };
        let names = |n: usize| (0..n).map(|i| format!("t{i}")).collect::<Vec<_>>();
        let scope = |prefix: &str, entries: Vec<Json>| {
            entries
                .into_iter()
                .enumerate()
                .map(|(i, e)| (format!("{prefix}{i}"), e))
                .collect::<serde_json::Map<_, _>>()
        };
        let file = |global: Vec<Json>, repo: Vec<Json>| {
            json!({"version": 3, "servers": scope("g", global),
                "repositories": {"C:\\r": {"servers": scope("r", repo)}}})
            .to_string()
        };
        let result = |text: String| {
            v3(&text, None)
                .map(|_| ())
                .map_err(|r| (r.error, r.detail.unwrap()))
        };
        let out = |path: &str| {
            Err((
                StartError::SettingsInvalid,
                format!("value out of range at {path}"),
            ))
        };
        let omitted = |n: usize| vec![stdio(None); n];
        // Servers: 64 in the global scope plus one repository's, whether or not that repository matches.
        assert_eq!(result(file(omitted(64), vec![])), Ok(()));
        assert_eq!(result(file(omitted(65), vec![])), out("$.servers"));
        assert_eq!(result(file(omitted(40), omitted(24))), Ok(()));
        assert_eq!(
            result(file(omitted(40), omitted(25))),
            out("$.repositories.*.servers")
        );
        assert_eq!(
            result(file(vec![], omitted(65))),
            out("$.repositories.*.servers")
        );
        // keepAlive: at most 8 over the same union, either transport.
        let kept = |n: usize| {
            (0..n)
                .map(|i| match i % 2 {
                    0 => json!({"transport": "stdio", "command": "a", "keepAlive": true}),
                    _ => json!({"transport": "http", "url": "https://example.com/", "keepAlive": true}),
                })
                .collect::<Vec<_>>()
        };
        let mut eight = kept(8);
        eight.push(json!({"transport": "stdio", "command": "a", "keepAlive": false}));
        assert_eq!(result(file(eight, vec![])), Ok(()));
        assert_eq!(result(file(kept(9), vec![])), out("$.servers"));
        assert_eq!(result(file(kept(5), kept(3))), Ok(()));
        assert_eq!(
            result(file(kept(5), kept(4))),
            out("$.repositories.*.servers")
        );
        // The announced count is no longer limited here: 64 servers with 64 allow entries each fit in 64 KiB.
        let full: Vec<Json> = (0..64).map(|_| stdio(Some(names(64)))).collect();
        let text = file(full, vec![]);
        assert!(text.len() <= MAX_SETTINGS_BYTES, "{}", text.len());
        assert_eq!(result(text), Ok(()));
    }

    #[test]
    fn repository_key_rows() {
        let key = |_host: Option<Host>, s: &str| repository_key(Some(OsStr::new(s)));
        let app = Some(r"C:\work\app".to_owned());
        for (host, source, want) in [
            (CC, r"C:\work\app", app.clone()),
            (CC, "C:/work/app", app.clone()),
            (CC, r"\\?\C:\work\app", app.clone()),
            (CC, r"C:\work\app\", app.clone()),
            (CC, "//?/C:/work/app/", app.clone()),
            (CX, r"C:\work\app", app.clone()),
            (CX, r"\\?\C:\work\app\", app.clone()),
            // Case is kept; the match compares it away.
            (CC, r"c:\Work\App", Some(r"c:\Work\App".to_owned())),
            // Lexical only: a path that does not exist is a key.
            (
                CC,
                r"C:\does\not\exist",
                Some(r"C:\does\not\exist".to_owned()),
            ),
            (CC, r"work\app", None),
            (CC, "", None),
            (CC, r"C:\", None),
            (CC, "C:", None),
            (CC, r"C:\work\app\\", None),
            (CC, r"\\?\UNC\server\share", None),
            (CC, r"\\server\share", None),
            (CC, r"C:\work\..\app", None),
            (CC, r"C:\work\.\app", None),
            (CC, r"C:\wo:rk", None),
            // The key no longer depends on a Host (S2).
            (None, r"C:\work\app", app.clone()),
        ] {
            assert_eq!(key(host, source), want, "{host:?} {source}");
        }
        assert_eq!(repository_key(None), None);
        let not_unicode =
            OsString::from_wide(&[u16::from(b'C'), u16::from(b':'), u16::from(b'\\'), 0xD800]);
        assert_eq!(repository_key(Some(&not_unicode)), None);
        assert_eq!(
            key(CC, &format!("C:\\{}", "a".repeat(257))).map(|k| k.len()),
            Some(260)
        );
        assert_eq!(key(CC, &format!("C:\\{}", "a".repeat(258))), None);

        // One order for every Host: a valid CLAUDE_PROJECT_DIR, else a valid working directory, else none.
        let var = |value: Option<&'static str>| {
            move |name: &str| {
                assert_eq!(name, PROJECT_DIR_VAR);
                value.map(OsString::from)
            }
        };
        let cwd = |value: Option<&'static str>| move || value.map(OsString::from);
        for (project, dir, want) in [
            (Some(r"C:\project"), Some(r"C:\cwd"), Some(r"C:\project")),
            (Some(r"C:\project"), None, Some(r"C:\project")),
            (Some("project"), Some(r"C:\cwd"), Some(r"C:\cwd")),
            (Some(r"C:\work\..\x"), Some(r"C:\cwd"), Some(r"C:\cwd")),
            (None, Some(r"C:\cwd"), Some(r"C:\cwd")),
            (Some("project"), Some("cwd"), None),
            (Some(r"C:\project"), Some("cwd"), Some(r"C:\project")),
            (None, None, None),
        ] {
            assert_eq!(
                key_source(var(project), cwd(dir)),
                want.map(OsString::from),
                "{project:?} {dir:?}"
            );
        }
    }

    /// S2: the Host selects only among entries the user wrote, and the mode follows the Host that is known at the
    /// first client identity; the registry and the key do not depend on it.
    #[test]
    fn host_rows() {
        let file = r#"{"version":3,"mode":"H","hosts":{"codex":{"mode":"G"}},
            "servers":{"g":{"transport":"stdio","command":"g"}}}"#;
        let cfg = Configuration::interpret(file.as_bytes(), None, None).unwrap();
        assert_eq!(cfg.profile().mode, Mode::H);
        for (host, want) in [(None, Mode::H), (CC, Mode::H), (CX, Mode::G)] {
            assert_eq!(cfg.profile_for(host).mode, want, "{host:?}");
            assert!(cfg.profile_for(host).record);
        }
        // An unknown name has no Host, so it gets the top-level mode and not another Host's entry.
        let only_cc = r#"{"version":3,"hosts":{"claude-code":{"mode":"H"}}}"#;
        let cfg = Configuration::interpret(only_cc.as_bytes(), None, None).unwrap();
        assert_eq!(cfg.profile_for(None).mode, Mode::G);
        assert_eq!(cfg.profile_for(CC).mode, Mode::H);
        assert_eq!(cfg.profile_for(CX).mode, Mode::G);
        // The construction-time Host fixes `profile()`; `profile_for` can still change it.
        let cfg = Configuration::interpret(only_cc.as_bytes(), CC, None).unwrap();
        assert_eq!(cfg.profile().mode, Mode::H);
        assert_eq!(cfg.profile_for(None).mode, Mode::G);
    }

    #[test]
    fn effective_set_rows() {
        let file = r#"{"version": 3,
            "servers": {"g": {"transport": "stdio", "command": "g"}},
            "repositories": {
                "C:\\work\\app": {"servers": {"app": {"transport": "stdio", "command": "a",
                    "env": {"A": {"env": "APP_VAR"}}}}},
                "C:\\work\\app\\sub": {"servers": {"sub": {"transport": "http", "url": "https://example.com/",
                    "headers": {"X-S": {"env": "SUB_VAR"}}}}},
                "C:\\other": {"servers": {"other": {"transport": "stdio", "command": "C:\\nowhere\\x.exe",
                    "env": {"O": {"env": "OTHER_VAR"}}}}}
            }}"#;
        for (host, source, want, vars) in [
            (
                CC,
                Some(r"C:\work\app"),
                &["app", "g"][..],
                &["APP_VAR"][..],
            ),
            (
                CC,
                Some(r"c:\WORK\APP"),
                &["app", "g"][..],
                &["APP_VAR"][..],
            ),
            (
                CC,
                Some(r"C:\work\app\deeper"),
                &["app", "g"][..],
                &["APP_VAR"][..],
            ),
            // The longest matching key wins alone.
            (
                CC,
                Some(r"C:\work\app\sub"),
                &["g", "sub"][..],
                &["SUB_VAR"][..],
            ),
            (
                CX,
                Some(r"C:\work\app\sub\x"),
                &["g", "sub"][..],
                &["SUB_VAR"][..],
            ),
            (
                CX,
                Some(r"C:\other"),
                &["g", "other"][..],
                &["OTHER_VAR"][..],
            ),
            // A component prefix only, and no match at all: global servers only, and nothing else is read.
            (CC, Some(r"C:\work\app2"), &["g"][..], &[][..]),
            (CC, Some(r"C:\work"), &["g"][..], &[][..]),
            (CC, Some(r"D:\work\app"), &["g"][..], &[][..]),
            (CC, None, &["g"][..], &[][..]),
            // The key never depends on a Host (S2).
            (
                None,
                Some(r"C:\work\app"),
                &["app", "g"][..],
                &["APP_VAR"][..],
            ),
        ] {
            let label = format!("{host:?} {source:?}");
            let read = RefCell::new(Vec::new());
            let r = Configuration::interpret(file.as_bytes(), host, source.map(OsStr::new))
                .unwrap()
                .registry(|name| {
                    read.borrow_mut().push(name.to_owned());
                    None
                });
            assert_eq!(ids(&r), want, "{label}");
            assert_eq!(*read.borrow(), vars, "{label}");
        }
    }

    #[test]
    fn registry_never_prints_a_value() {
        let canary = "CANARY-7f3a";
        let file = json!({"version": 3, "servers": {
            "s": {"transport": "stdio", "command": "C:\\CANARYDIR\\s.exe", "args": ["CANARY-ARG"],
                  "env": {"TOKEN": {"env": "CANARY_VAR"}, "LIT": "CANARY-LIT"}},
            "h": {"transport": "http", "url": "https://example.com/mcp?k=CANARY-Q",
                  "headers": {"Authorization": {"env": "CANARY_VAR"}, "X-Lit": "CANARY-H"}}
        }})
        .to_string();
        let r = v3(&file, None)
            .unwrap()
            .registry(|name| (name == "CANARY_VAR").then(|| OsString::from(canary)));
        assert!(r.servers().iter().all(|s| !s.unresolved));
        let Transport::Http { headers, .. } = &r.get("h").unwrap().transport else {
            panic!("h is an http entry");
        };
        assert!(headers.iter().any(
            |(name, v)| matches!(v, Value::Literal(v) if name == "Authorization" && v.expose() == canary)
        ));
        for text in [
            format!("{r:?}"),
            format!("{:?}", r.servers()),
            format!("{:?}", Registration::from(r.clone())),
            format!("{:?}", headers),
            format!("{:?}", Secret(canary.to_owned())),
        ] {
            assert!(!text.contains("CANARY"), "{text}");
        }
        // A refused file that holds the canary in its keys and values prints none of it.
        for bad in [
            json!({"version": 3, "servers": {"CANARY": {"transport": "stdio", "command": "a"}}}),
            json!({"version": 3, "servers": {"s": {"transport": "stdio", "command": "CANARY\\x"}}}),
            json!({"version": 3, "servers": {"s": {"transport": "stdio", "command": "a", "args": ["CANARY\u{0}"]}}}),
            json!({"version": 3, "servers": {"s": {"transport": "stdio", "command": "a", "env": {"CANARY-X": "CANARY"}}}}),
            json!({"version": 3, "servers": {"s": {"transport": "http", "url": "ftp://CANARY/"}}}),
            json!({"version": 3, "servers": {"s": {"transport": "http", "url": "https://example.com/",
                "headers": {"Cookie": "CANARY"}}}}),
            json!({"version": 3, "repositories": {"CANARY": {"servers": {}}}}),
            json!({"version": 3, "repositories": {"C:\\CANARY": {"servers": {"s": {"transport": "CANARY"}}}}}),
        ] {
            let line = v3(&bad.to_string(), CC).err().expect("refused").line();
            assert!(!line.contains("CANARY"), "{line}");
        }
    }

    fn unresolved(c: &Configuration, a: Option<OsString>, b: Option<OsString>) -> Vec<String> {
        c.registry(|name| match name {
            "A_VAR" => a.clone(),
            "B_VAR" => b.clone(),
            _ => None,
        })
        .servers()
        .iter()
        .filter(|s| s.unresolved)
        .map(|s| s.id.clone())
        .collect()
    }

    #[test]
    fn unresolved_reference_makes_one_server_unavailable() {
        let file = json!({"version": 3, "servers": {
            "a": {"transport": "stdio", "command": "a", "env": {"T": {"env": "A_VAR"}}},
            "b": {"transport": "http", "url": "https://example.com/", "headers": {"X-K": {"env": "B_VAR"}}},
            "c": {"transport": "stdio", "command": "c"},
            "d": {"transport": "http", "url": "https://example.com/", "headers": {"X-L": "bad\r\nvalue"}}
        }})
        .to_string();
        // The start does not refuse for any of these.
        let c = v3(&file, None).unwrap();
        let ok = || Some(OsString::from("v"));
        assert_eq!(
            unresolved(&c, ok(), ok()),
            ["d"],
            "an invalid literal header"
        );
        for bad in [
            None,
            Some(OsString::new()),
            Some(OsString::from_wide(&[0xD800])),
            Some(OsString::from("x\0y")),
        ] {
            assert_eq!(unresolved(&c, bad.clone(), ok()), ["a", "d"], "{bad:?}");
        }
        for bad in [
            None,
            Some(OsString::new()),
            Some(OsString::from("a\r\nb")),
            Some(OsString::from("é")),
            Some(OsString::from("x".repeat(4097))),
        ] {
            assert_eq!(unresolved(&c, ok(), bad.clone()), ["b", "d"], "{bad:?}");
        }
        assert_eq!(unresolved(&c, None, None), ["a", "b", "d"]);
        assert_eq!(
            unresolved(&c, Some(OsString::from("x".repeat(4096))), ok()),
            ["d"]
        );
        // Each stays registered and decided as before; its unavailability is decided at the point of use.
        let reg = Registration::from(c.registry(|_| None));
        let p = Principal { mode: Mode::H };
        for id in ["a", "b", "c", "d"] {
            assert_eq!(
                decide(&reg, &p, &Target::Server(id.to_owned())),
                Decision::Allow,
                "{id}"
            );
        }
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

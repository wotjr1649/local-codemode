//! The target version and its three hashes (S3): the plugin `release.json` (S2 shape) or the release's `SHA256SUMS`,
//! both read strictly. A malformed input is exit 5 and names a closed part, never a value of the file.

use std::io::Read;
use std::path::{Path, PathBuf};

use codemode_protocol::Json;
use codemode_sandbox::windows::is_version;

use super::{ERROR, Stop, VERIFY};

/// The three executables of a version directory, in this order everywhere.
pub const EXES: [&str; 3] = [
    "codemode-gateway.exe",
    "codemode.exe",
    "codemode-worker.exe",
];
/// The download and copy cap of one file.
pub const MAX_FILE_BYTES: u64 = 64 << 20;
const MAX_RELEASE_JSON: u64 = 1 << 20;
pub const REPOSITORY: &str = "wotjr1649/local-codemode";

/// Where one executable comes from: the fixed-form asset URL, or a local path (the smoke-copy form).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Source {
    Url(String),
    Path(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Asset {
    pub name: &'static str,
    pub source: Source,
    /// Lowercase hex SHA-256.
    pub sha256: String,
}

/// A version and its three assets in [`EXES`] order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub version: String,
    pub assets: Vec<Asset>,
}

/// The only asset URL form of a version.
pub fn asset_url(version: &str, name: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/v{version}/{name}")
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Reads `--release-json` with its size cap, then [`parse_release_json`].
pub fn read_release_json(path: &Path) -> Result<Target, Stop> {
    let file = std::fs::File::open(path).map_err(|_| {
        Stop::new(
            ERROR,
            "release_json_missing",
            "the --release-json file cannot be read",
        )
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_RELEASE_JSON + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| {
            Stop::new(
                ERROR,
                "release_json_missing",
                "the --release-json file cannot be read",
            )
        })?;
    if bytes.len() as u64 > MAX_RELEASE_JSON {
        return Err(invalid("too large"));
    }
    parse_release_json(&bytes)
}

fn invalid(part: impl Into<String>) -> Stop {
    Stop::new(VERIFY, "release_json_invalid", part)
}

/// The values of exactly these members of an object, in this order; None for any other shape.
fn exact<'a, const N: usize>(json: &'a Json, keys: [&str; N]) -> Option<[&'a Json; N]> {
    let Json::Object(pairs) = json else {
        return None;
    };
    if pairs.len() != N {
        return None;
    }
    static NULL: Json = Json::Null;
    let mut out = [&NULL; N];
    for (slot, key) in out.iter_mut().zip(keys) {
        *slot = &pairs.iter().find(|(k, _)| k == key)?.1;
    }
    Some(out)
}

fn string(json: &Json) -> Option<&str> {
    match json {
        Json::String(s) => Some(s),
        _ => None,
    }
}

/// S2: exactly `version` and `assets`; `assets` holds exactly the three executables, each with `url` (the fixed-form
/// asset URL of that version) or `path` (absolute, one directory for all three), never mixed, and `sha256`.
pub fn parse_release_json(bytes: &[u8]) -> Result<Target, Stop> {
    let json = codemode_protocol::parse(bytes).map_err(|_| invalid("not JSON"))?;
    let [version, assets] =
        exact(&json, ["version", "assets"]).ok_or_else(|| invalid("members"))?;
    let version = string(version)
        .filter(|v| is_version(v))
        .ok_or_else(|| invalid("version"))?;
    let entries = exact(assets, EXES).ok_or_else(|| invalid("assets"))?;
    let mut kind = None;
    let mut out = Vec::new();
    for (name, entry) in EXES.into_iter().zip(entries) {
        let field = if exact(entry, ["url", "sha256"]).is_some() {
            "url"
        } else {
            "path"
        };
        let [value, sha] =
            exact(entry, [field, "sha256"]).ok_or_else(|| invalid(format!("entry {name}")))?;
        if kind.replace(field).is_some_and(|k| k != field) {
            return Err(invalid("mixed url and path"));
        }
        let sha = string(sha)
            .filter(|s| is_sha256(s))
            .ok_or_else(|| invalid(format!("sha256 of {name}")))?;
        let value = string(value).ok_or_else(|| invalid(format!("{field} of {name}")))?;
        let source = if field == "url" {
            (value == asset_url(version, name))
                .then(|| Source::Url(value.to_owned()))
                .ok_or_else(|| invalid(format!("url of {name}")))?
        } else {
            Path::new(value)
                .is_absolute()
                .then(|| Source::Path(PathBuf::from(value)))
                .ok_or_else(|| invalid(format!("path of {name}")))?
        };
        out.push(Asset {
            name,
            source,
            sha256: sha.to_owned(),
        });
    }
    if !one_directory(&out) {
        return Err(invalid("path entries differ in directory"));
    }
    Ok(Target {
        version: version.to_owned(),
        assets: out,
    })
}

/// True unless path entries name more than one directory (ASCII case-insensitive).
fn one_directory(assets: &[Asset]) -> bool {
    let dirs: Vec<String> = assets
        .iter()
        .filter_map(|a| match &a.source {
            Source::Path(p) => Some(p.parent()?.to_string_lossy().to_ascii_lowercase()),
            Source::Url(_) => None,
        })
        .collect();
    dirs.windows(2).all(|w| w[0] == w[1])
}

fn malformed(part: &str) -> Stop {
    Stop::new(VERIFY, "sums_malformed", part)
}

/// The strict `SHA256SUMS` reader of the v0.2.0 installer, for the three executables: ASCII without NUL, lines
/// `<64 lowercase hex> *<name>` ended by LF or CRLF (the last line end optional), each executable exactly once and
/// nothing else. The hashes come back in [`EXES`] order.
pub fn parse_sums(bytes: &[u8]) -> Result<[String; 3], Stop> {
    if bytes.iter().any(|&b| b == 0 || b > 127) {
        return Err(malformed("characters"));
    }
    if bytes.is_empty() {
        return Err(malformed("empty"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| malformed("characters"))?;
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let mut found: [Option<String>; 3] = Default::default();
    for raw in lines {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let (hash, name) = line
            .split_once(" *")
            .filter(|(h, n)| is_sha256(h) && is_name(n))
            .ok_or_else(|| malformed("line"))?;
        let at = EXES
            .iter()
            .position(|e| *e == name)
            .ok_or_else(|| malformed("extra line"))?;
        if found[at].replace(hash.to_owned()).is_some() {
            return Err(malformed("duplicate line"));
        }
    }
    let [a, b, c] = found;
    match (a, b, c) {
        (Some(a), Some(b), Some(c)) => Ok([a, b, c]),
        _ => Err(malformed("missing line")),
    }
}

/// `[A-Za-z0-9._-]+`.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The target of a version read from its `SHA256SUMS`: the fixed-form asset URLs and the listed hashes.
pub fn from_sums(version: &str, bytes: &[u8]) -> Result<Target, Stop> {
    let hashes = parse_sums(bytes)?;
    Ok(Target {
        version: version.to_owned(),
        assets: EXES
            .into_iter()
            .zip(hashes)
            .map(|(name, sha256)| Asset {
                name,
                source: Source::Url(asset_url(version, name)),
                sha256,
            })
            .collect(),
    })
}

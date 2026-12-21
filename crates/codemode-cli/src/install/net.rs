//! The network rules of S3: the two first-URL forms, the redirect targets, the `curl.exe` arguments and its reply.

use codemode_protocol::Json;
use codemode_sandbox::windows::is_version;

use super::manifest::{EXES, MAX_FILE_BYTES, REPOSITORY, asset_url};
use super::{ERROR, Stop};

/// The latest-release API URL, the only first URL besides the asset URLs of one release.
pub const API_URL: &str = "https://api.github.com/repos/wotjr1649/local-codemode/releases/latest";
/// The GitHub asset hosts of today (v0.2.0 installer); `release-assets.githubusercontent.com` was observed for v0.1.1
/// and v0.2.0.
const HOSTS: [&str; 4] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];
pub const MAX_REDIRECTS: usize = 5;
const CLIENT: &str = "local-codemode-installer";
/// curl's own limit for one request, in seconds.
pub const CURL_SECONDS: u64 = 300;
/// The status and the raw `Location` header go to stderr; stdout carries only the body.
const WRITE_OUT: &str = "%{stderr}%{response_code} %header{location}";
/// curl's exit code for a body over `--max-filesize`.
pub const CURL_TOO_LARGE: u32 = 63;
pub const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];

/// The latest-release API URL, or exactly the asset URL of one version and one of its files.
pub fn first_url_ok(url: &str) -> bool {
    if url == API_URL {
        return true;
    }
    let prefix = format!("https://github.com/{REPOSITORY}/releases/download/v");
    let Some((version, name)) = url.strip_prefix(&prefix).and_then(|r| r.split_once('/')) else {
        return false;
    };
    is_version(version)
        && (EXES.contains(&name) || name == "SHA256SUMS")
        && url == asset_url(version, name)
}

/// An absolute https URL with no user info and the default port on a listed host. A relative or malformed target, or
/// one with characters curl and this check might read differently, is refused.
pub fn redirect_ok(location: &str) -> bool {
    if !location.bytes().all(|b| b.is_ascii_graphic()) || location.contains('\\') {
        return false;
    }
    let Some((scheme, rest)) = location.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    scheme.eq_ignore_ascii_case("https") && HOSTS.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// One request, never followed by curl itself.
pub fn curl_args(url: &str) -> Vec<String> {
    let cap = MAX_FILE_BYTES.to_string();
    let seconds = CURL_SECONDS.to_string();
    [
        "-q",
        "--proto",
        "=https",
        "--max-redirs",
        "0",
        "-f",
        "-s",
        "--user-agent",
        CLIENT,
        "--max-filesize",
        &cap,
        "--max-time",
        &seconds,
        "--write-out",
        WRITE_OUT,
        "--url",
        url,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The status code and `Location` value curl wrote to stderr.
pub fn reply(err: &[u8]) -> Option<(u16, &str)> {
    let (code, location) = std::str::from_utf8(err).ok()?.split_once(' ')?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((code.parse().ok()?, location.trim_end_matches(['\r', '\n'])))
}

/// The version of the latest-release answer: `tag_name` as `vX.Y.Z`.
pub fn latest_version(body: &[u8]) -> Result<String, Stop> {
    let unreadable = |detail| Stop::new(ERROR, "latest_unreadable", detail);
    let json =
        codemode_protocol::parse(body).map_err(|_| unreadable("the release answer is not JSON"))?;
    let tag = match &json {
        Json::Object(pairs) => pairs.iter().find(|(k, _)| k == "tag_name").map(|(_, v)| v),
        _ => None,
    };
    match tag {
        Some(Json::String(tag)) => tag
            .strip_prefix('v')
            .filter(|v| is_version(v))
            .map(str::to_owned)
            .ok_or_else(|| unreadable("no usable tag")),
        _ => Err(unreadable("no usable tag")),
    }
}

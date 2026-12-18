//! R11 local records: closed-value run records, published as versions of one file per process and read back strictly
//! by doctor.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::root::is_link;
use crate::settings::{Host, Mode, valid_name};
use crate::start::{HintResult, expected_client_name};

pub const MAX_RECORD_BYTES: usize = 16 * 1024;
pub const INVALID_VERSION: &str = "invalid";
/// The one stderr line a failed record write may print (R11); it never echoes a path or an OS message.
pub const WRITE_FAILED_LINE: &str = "codemode-gateway: could not write a run record version into the records directory of the state root; the last written version, if any, is kept";

static FAILURE_REPORTED: AtomicBool = AtomicBool::new(false);

/// [`WRITE_FAILED_LINE`] the first time this process asks, then None: a process prints it at most once (R11).
pub fn failure_line() -> Option<&'static str> {
    (!FAILURE_REPORTED.swap(true, Ordering::Relaxed)).then_some(WRITE_FAILED_LINE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCategory {
    ClaudeCode,
    Codex,
    Other,
    Absent,
}

impl HostCategory {
    /// Maps the raw client name from initialize (or None) to a closed value; the raw string is not kept.
    pub fn from_client_name(name: Option<&str>) -> Self {
        match name {
            None => Self::Absent,
            Some(n) if n == expected_client_name(Host::ClaudeCode) => Self::ClaudeCode,
            Some(n) if n == expected_client_name(Host::Codex) => Self::Codex,
            Some(_) => Self::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Other => "other",
            Self::Absent => "absent",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Self::ClaudeCode, Self::Codex, Self::Other, Self::Absent]
            .into_iter()
            .find(|c| c.as_str() == s)
    }
}

impl From<Host> for HostCategory {
    fn from(h: Host) -> Self {
        match h {
            Host::ClaudeCode => Self::ClaudeCode,
            Host::Codex => Self::Codex,
        }
    }
}

pub const fn mode_str(m: Mode) -> &'static str {
    match m {
        Mode::G => "G",
        Mode::H => "H",
    }
}

fn parse_mode(s: &str) -> Option<Mode> {
    match s {
        "G" => Some(Mode::G),
        "H" => Some(Mode::H),
        _ => None,
    }
}

fn parse_hint(s: &str) -> Option<HintResult> {
    [
        HintResult::Contradiction,
        HintResult::Match,
        HintResult::Unverified,
    ]
    .into_iter()
    .find(|h| h.as_str() == s)
}

/// A negotiated MCP revision: one of the two supported ones, or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revision {
    V20260728,
    V20251125,
    None,
}

impl Revision {
    /// Any string other than the two supported revisions maps to None.
    pub fn from_negotiated(s: &str) -> Self {
        [Self::V20260728, Self::V20251125]
            .into_iter()
            .find(|r| r.as_str() == s)
            .unwrap_or(Self::None)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V20260728 => "2026-07-28",
            Self::V20251125 => "2025-11-25",
            Self::None => "none",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Self::V20260728, Self::V20251125, Self::None]
            .into_iter()
            .find(|r| r.as_str() == s)
    }
}

/// Result of creating and configuring the kill-on-close Job (R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobResult {
    Ok,
    Failed,
}

impl JobResult {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [Self::Ok, Self::Failed]
            .into_iter()
            .find(|j| j.as_str() == s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Initialize,
    Ping,
    ToolsList,
    ToolsCall,
    Other,
}

impl Method {
    /// Any method name outside the four counted ones is Other; the raw name is not kept.
    pub fn from_name(s: &str) -> Self {
        match s {
            "initialize" => Self::Initialize,
            "ping" => Self::Ping,
            "tools/list" => Self::ToolsList,
            "tools/call" => Self::ToolsCall,
            _ => Self::Other,
        }
    }
}

/// The R8 error codes, plus the `run_code` codes of m2-run-code R9.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    InvalidRequest,
    AuthorizationDenied,
    Busy,
    Timeout,
    ResourceLimitExceeded,
    MetadataChanged,
    ServerUnavailable,
    ProtocolError,
    DownstreamError,
    UnsupportedFeature,
    UnsupportedHost,
    MissingCapability,
    PolicyNotEnforceable,
    IsolationSetupFailed,
    VerificationFailed,
    WorkerTerminated,
    CleanupFailed,
    RuntimeError,
    Cancelled,
}

impl Code {
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "InvalidRequest" => Self::InvalidRequest,
            "AuthorizationDenied" => Self::AuthorizationDenied,
            "Busy" => Self::Busy,
            "Timeout" => Self::Timeout,
            "ResourceLimitExceeded" => Self::ResourceLimitExceeded,
            "MetadataChanged" => Self::MetadataChanged,
            "ServerUnavailable" => Self::ServerUnavailable,
            "ProtocolError" => Self::ProtocolError,
            "DownstreamError" => Self::DownstreamError,
            "UnsupportedFeature" => Self::UnsupportedFeature,
            "UnsupportedHost" => Self::UnsupportedHost,
            "MissingCapability" => Self::MissingCapability,
            "PolicyNotEnforceable" => Self::PolicyNotEnforceable,
            "IsolationSetupFailed" => Self::IsolationSetupFailed,
            "VerificationFailed" => Self::VerificationFailed,
            "WorkerTerminated" => Self::WorkerTerminated,
            "CleanupFailed" => Self::CleanupFailed,
            "RuntimeError" => Self::RuntimeError,
            "Cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodCounts {
    pub initialize: u64,
    pub ping: u64,
    #[serde(rename = "tools/list")]
    pub tools_list: u64,
    #[serde(rename = "tools/call")]
    pub tools_call: u64,
    pub other: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct CodeCounts {
    pub invalid_request: u64,
    pub authorization_denied: u64,
    pub busy: u64,
    pub timeout: u64,
    pub resource_limit_exceeded: u64,
    pub metadata_changed: u64,
    pub server_unavailable: u64,
    pub protocol_error: u64,
    pub downstream_error: u64,
    pub unsupported_feature: u64,
    pub unsupported_host: u64,
    pub missing_capability: u64,
    pub policy_not_enforceable: u64,
    pub isolation_setup_failed: u64,
    pub verification_failed: u64,
    pub worker_terminated: u64,
    pub cleanup_failed: u64,
    pub runtime_error: u64,
    pub cancelled: u64,
}

/// Client version: kept only when it matches [0-9][0-9A-Za-z.+-]{0,31}.
pub fn valid_version(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_digit()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b'-'))
}

/// The stored form of a raw client version: itself when valid, else "invalid" (also when absent).
pub fn client_version(raw: Option<&str>) -> String {
    match raw {
        Some(v) if valid_version(v) => v.to_owned(),
        _ => INVALID_VERSION.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub profile: String,
    pub mode: Mode,
    pub host: HostCategory,
    pub client_version: String,
    pub host_revision: Revision,
    pub synth_revision: Revision,
    pub hint: HintResult,
    pub job: JobResult,
    pub methods: MethodCounts,
    pub codes: CodeCounts,
    pub late_replies: u64,
    /// Tools left out of an H tools/list because the Host revision cannot express them (R4).
    pub unexpressible_tools: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    profile: String,
    mode: String,
    host: String,
    client_version: String,
    host_revision: String,
    synth_revision: String,
    hint: String,
    job: String,
    methods: MethodCounts,
    codes: CodeCounts,
    late_replies: u64,
    unexpressible_tools: u64,
}

impl Record {
    /// A record with no client observed yet: Host absent, version invalid, both revisions none, zero counters.
    pub fn new(profile: &str, mode: Mode, hint: HintResult, job: JobResult) -> Self {
        Self {
            profile: profile.to_owned(),
            mode,
            host: HostCategory::Absent,
            client_version: INVALID_VERSION.to_owned(),
            host_revision: Revision::None,
            synth_revision: Revision::None,
            hint,
            job,
            methods: MethodCounts::default(),
            codes: CodeCounts::default(),
            late_replies: 0,
            unexpressible_tools: 0,
        }
    }

    /// Stores only the closed forms of the raw client name and version.
    pub fn set_client(&mut self, name: Option<&str>, version: Option<&str>) {
        self.host = HostCategory::from_client_name(name);
        self.client_version = client_version(version);
    }

    pub fn count_method(&mut self, m: Method) {
        let c = &mut self.methods;
        let n = match m {
            Method::Initialize => &mut c.initialize,
            Method::Ping => &mut c.ping,
            Method::ToolsList => &mut c.tools_list,
            Method::ToolsCall => &mut c.tools_call,
            Method::Other => &mut c.other,
        };
        *n = n.saturating_add(1);
    }

    pub fn count_code(&mut self, code: Code) {
        let c = &mut self.codes;
        let n = match code {
            Code::InvalidRequest => &mut c.invalid_request,
            Code::AuthorizationDenied => &mut c.authorization_denied,
            Code::Busy => &mut c.busy,
            Code::Timeout => &mut c.timeout,
            Code::ResourceLimitExceeded => &mut c.resource_limit_exceeded,
            Code::MetadataChanged => &mut c.metadata_changed,
            Code::ServerUnavailable => &mut c.server_unavailable,
            Code::ProtocolError => &mut c.protocol_error,
            Code::DownstreamError => &mut c.downstream_error,
            Code::UnsupportedFeature => &mut c.unsupported_feature,
            Code::UnsupportedHost => &mut c.unsupported_host,
            Code::MissingCapability => &mut c.missing_capability,
            Code::PolicyNotEnforceable => &mut c.policy_not_enforceable,
            Code::IsolationSetupFailed => &mut c.isolation_setup_failed,
            Code::VerificationFailed => &mut c.verification_failed,
            Code::WorkerTerminated => &mut c.worker_terminated,
            Code::CleanupFailed => &mut c.cleanup_failed,
            Code::RuntimeError => &mut c.runtime_error,
            Code::Cancelled => &mut c.cancelled,
        };
        *n = n.saturating_add(1);
    }

    pub fn count_late(&mut self) {
        self.late_replies = self.late_replies.saturating_add(1);
    }

    /// The two free-form fields are public, so writing re-checks them.
    fn is_valid(&self) -> bool {
        valid_name(&self.profile)
            && (self.client_version == INVALID_VERSION || valid_version(&self.client_version))
    }

    fn to_wire(&self) -> Wire {
        Wire {
            profile: self.profile.clone(),
            mode: mode_str(self.mode).into(),
            host: self.host.as_str().into(),
            client_version: self.client_version.clone(),
            host_revision: self.host_revision.as_str().into(),
            synth_revision: self.synth_revision.as_str().into(),
            hint: self.hint.as_str().into(),
            job: self.job.as_str().into(),
            methods: self.methods.clone(),
            codes: self.codes.clone(),
            late_replies: self.late_replies,
            unexpressible_tools: self.unexpressible_tools,
        }
    }

    /// Strict reader: exact schema (no unknown, missing or duplicate field, no trailing data), closed values only.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let w: Wire = serde_json::from_slice(bytes).ok()?;
        let r = Self {
            profile: w.profile,
            mode: parse_mode(&w.mode)?,
            host: HostCategory::parse(&w.host)?,
            client_version: w.client_version,
            host_revision: Revision::parse(&w.host_revision)?,
            synth_revision: Revision::parse(&w.synth_revision)?,
            hint: parse_hint(&w.hint)?,
            job: JobResult::parse(&w.job)?,
            methods: w.methods,
            codes: w.codes,
            late_replies: w.late_replies,
            unexpressible_tools: w.unexpressible_tools,
        };
        r.is_valid().then_some(r)
    }
}

/// The bytes of a regular file that is not a link or reparse point, when at most 16 KiB.
fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_link(&meta) || !meta.is_file() {
        return None;
    }
    // One byte over the cap proves oversize without trusting the file length.
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_RECORD_BYTES).then_some(buf)
}

/// Reads one record file: not a link or reparse point, a regular file, at most 16 KiB, exact schema.
pub fn read(path: &Path) -> Option<Record> {
    Record::parse(&read_capped(path)?)
}

/// The components under the state root of the record directory; each is checked for links where it is used.
pub const RECORDS_CHAIN: [&str; 1] = ["records"];

pub fn records_dir(root: &Path) -> PathBuf {
    RECORDS_CHAIN
        .iter()
        .fold(root.to_path_buf(), |p, c| p.join(c))
}

/// How many record files a start keeps (I9).
pub const KEPT_RECORD_FILES: usize = 100;

/// Keeps the newest [`KEPT_RECORD_FILES`] regular files of `dir` whose names match the record-name grammar of
/// `doctor::name_time` (ordered by name) and deletes the older ones with their `<name>.tmp`. Every deletion is best
/// effort. Other names, links and directories are neither counted nor touched, and a directory that is missing or is a
/// link is left alone.
pub fn prune(dir: &Path) {
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !is_link(&m)) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let plain_file =
        |path: &Path| fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_link(&m));
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| crate::doctor::name_time(n).is_some() && plain_file(&dir.join(n)))
        .collect();
    names.sort_unstable_by(|a, b| b.cmp(a));
    for name in names.iter().skip(KEPT_RECORD_FILES) {
        let _ = fs::remove_file(dir.join(name));
        let tmp = dir.join(format!("{name}.tmp"));
        if plain_file(&tmp) {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// A failed write; every cause maps to the same fixed stderr line, WRITE_FAILED_LINE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    Invalid,
    TooLarge,
    Link,
    Io,
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian (Hinnant's civil_from_days).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// "YYYYMMDDTHHMMSSmmmZ"; sorts by time as text.
fn stamp(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let (secs, ms) = (d.as_secs(), d.subsec_millis());
    let (y, mo, da) = civil(i64::try_from(secs / 86_400).unwrap_or(0));
    let s = secs % 86_400;
    format!(
        "{y:04}{mo:02}{da:02}T{:02}{:02}{:02}{ms:03}Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

/// One process's record file (R11). Its name, with its time, is fixed at the first successful publication; the first
/// publication requires the target to be absent, a later one the regular file holding exactly what this writer last
/// published. Every attempt rechecks the directory chain (created when absent) and the target for links and reparse
/// points, and a version appears by renaming a temporary file over the target, so a failure keeps the last good one.
#[derive(Debug)]
pub struct Writer {
    root: PathBuf,
    pid: u32,
    name: Option<String>,
    published: Option<Vec<u8>>,
}

impl Writer {
    pub fn new(root: &Path, pid: u32) -> Self {
        Self {
            root: root.to_path_buf(),
            pid,
            name: None,
            published: None,
        }
    }

    /// Publishes `rec` as the next version of this process's file.
    pub fn publish(&mut self, rec: &Record) -> Result<PathBuf, RecordError> {
        self.publish_at(rec, SystemTime::now())
    }

    /// publish with the time injected; `now` names the file only until a publication has succeeded.
    pub fn publish_at(&mut self, rec: &Record, now: SystemTime) -> Result<PathBuf, RecordError> {
        if !rec.is_valid() {
            return Err(RecordError::Invalid);
        }
        let body = serde_json::to_vec(&rec.to_wire()).map_err(|_| RecordError::Io)?;
        if body.len() > MAX_RECORD_BYTES {
            return Err(RecordError::TooLarge);
        }
        let mut dir = self.root.clone();
        for part in RECORDS_CHAIN {
            dir.push(part);
            match fs::symlink_metadata(&dir) {
                Ok(m) if is_link(&m) => return Err(RecordError::Link),
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(RecordError::Io),
                Err(_) => fs::create_dir(&dir).map_err(|_| RecordError::Io)?,
            }
        }
        // The name and its time become this writer's only with the first successful publication.
        let name = self
            .name
            .clone()
            .unwrap_or_else(|| format!("{}-{}.json", stamp(now), self.pid));
        let target = dir.join(&name);
        match (&self.published, fs::symlink_metadata(&target)) {
            (_, Ok(m)) if is_link(&m) => return Err(RecordError::Link),
            (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            (Some(last), Ok(m)) if m.is_file() && read_capped(&target).as_ref() == Some(last) => {}
            _ => return Err(RecordError::Io),
        }
        let tmp = dir.join(format!("{name}.tmp"));
        // An existing temporary file is not this attempt's, so it is left alone.
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|_| RecordError::Io)?;
        let written = f.write_all(&body).and_then(|()| f.sync_all());
        drop(f);
        if written.and_then(|()| fs::rename(&tmp, &target)).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err(RecordError::Io);
        }
        self.name = Some(name);
        self.published = Some(body);
        Ok(target)
    }
}

/// The first publication of a new writer with the time and pid injected: the file must not exist yet.
pub fn write_at(
    root: &Path,
    rec: &Record,
    now: SystemTime,
    pid: u32,
) -> Result<PathBuf, RecordError> {
    Writer::new(root, pid).publish_at(rec, now)
}

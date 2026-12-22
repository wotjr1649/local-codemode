//! Relay version 3 between the Gateway and one core, which serves one Worker (long-parallel-runs spec S7): the frames,
//! their bounds and their order. The vectors under tests/vectors/relay-v3 hold the same rules for the Gateway.

use std::collections::{BTreeMap, BTreeSet};

use crate::codec::{Json, WireError, parse};
use crate::message::{
    CallOutcome, CancelReason, ErrorBody, Limit, LimitKind, Pairs, RunId, Stage, as_str, as_u32,
    error_body, error_json, field, fields, mcp_id, num, obj, outcome_from, req, text,
};
use crate::session::Cleanup;
use crate::{ErrorCode, limits};

pub const VERSION: u32 = 3;
/// One frame; `open` and `run` may use [`MAX_RUN_FRAME`].
pub const MAX_FRAME: u32 = 1024 * 1024 + 64 * 1024;
/// Code and input, or the largest announcement a valid settings file yields.
pub const MAX_RUN_FRAME: u32 = 1024 * 1024 + 576 * 1024;
/// The frames of one run in one direction, headers included. Frames of no run are sent once and count nowhere.
pub const MAX_TOTAL: u64 = 3 * 1024 * 1024;
/// 64 servers with 64 `allow` entries each, and the two reserved pairs.
pub const MAX_ANNOUNCED: usize = 4098;
/// Code plus serialized input.
pub const MAX_REQUEST: usize = 1024 * 1024;

/// Why a core takes no new script (S5).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosingReason {
    /// An engine error, an unclassified error or a script stopped at its memory mark.
    Engine,
    /// A script did not react.
    Unresponsive,
    Age,
    Cpu,
    Idle,
    /// The Worker is ended at once.
    Failed,
}

impl ClosingReason {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Engine, "engine"),
        (Self::Unresponsive, "unresponsive"),
        (Self::Age, "age"),
        (Self::Cpu, "cpu"),
        (Self::Idle, "idle"),
        (Self::Failed, "failed"),
    ];
}

/// A core → Gateway frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CoreFrame {
    Hello {
        ipc_version: u32,
    },
    Ready,
    Started {
        run: u32,
    },
    ToolCall {
        run: u32,
        call_id: u32,
        server_id: String,
        tool_id: String,
        arguments: Json,
    },
    /// `execution` is the Host result object; its `cleanup` is `deferred`.
    Result {
        run: u32,
        execution: Json,
    },
    Closing {
        reason: ClosingReason,
    },
    /// `error` says why a core that never wrote `ready` ends, and is null otherwise.
    Ended {
        cleanup: Cleanup,
        error: Option<ErrorBody>,
    },
}

/// A Gateway → core frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GatewayFrame {
    Open {
        announced: Vec<(String, String)>,
    },
    Run {
        run: u32,
        code: String,
        input: Option<Json>,
        timeout_seconds: u32,
    },
    ToolResult {
        run: u32,
        call_id: u32,
        outcome: CallOutcome,
    },
    Cancel {
        run: u32,
        reason: CancelReason,
    },
    Stop {
        reason: CancelReason,
    },
}

/// Why a Gateway frame is not taken.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The core ends, and its runs only.
    Violation(WireError),
    /// An `open` (`run` None) or a `run` whose content is refused: the core answers with this error and goes on.
    Rejected { run: Option<u32>, error: ErrorBody },
}

impl From<WireError> for Refusal {
    fn from(error: WireError) -> Self {
        Self::Violation(error)
    }
}

fn number(pairs: &Pairs, key: &'static str) -> Result<u32, WireError> {
    as_u32(req(pairs, key)?, key)
}

fn cancel_reason(pairs: &Pairs) -> Result<CancelReason, WireError> {
    Ok(match as_str(req(pairs, "reason")?, "reason")? {
        "user" => CancelReason::User,
        "deadline" => CancelReason::Deadline,
        "shutdown" => CancelReason::Shutdown,
        "violation" => CancelReason::Violation,
        _ => return Err(WireError::Schema("reason")),
    })
}

fn kind_of(root: &Json) -> Result<&str, WireError> {
    match root {
        Json::Object(pairs) => as_str(req(pairs, "type")?, "type"),
        _ => Err(WireError::Schema("frame")),
    }
}

impl CoreFrame {
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let root = parse(bytes)?;
        let kind = kind_of(&root)?;
        let frame = |keys: &[&str]| fields(&root, "frame", keys, &[]);
        Ok(match kind {
            "hello" => {
                let p = frame(&["type", "relay_version", "ipc_version"])?;
                if number(p, "relay_version")? != VERSION {
                    return Err(WireError::Schema("relay_version"));
                }
                Self::Hello {
                    ipc_version: number(p, "ipc_version")?,
                }
            }
            "ready" => {
                frame(&["type"])?;
                Self::Ready
            }
            "started" => {
                let p = frame(&["type", "run"])?;
                Self::Started {
                    run: number(p, "run")?,
                }
            }
            "tool_call" => {
                let p = frame(&[
                    "type",
                    "run",
                    "call_id",
                    "server_id",
                    "tool_id",
                    "arguments",
                ])?;
                let arguments = req(p, "arguments")?;
                if !matches!(arguments, Json::Object(_)) {
                    return Err(WireError::Schema("arguments"));
                }
                Self::ToolCall {
                    run: number(p, "run")?,
                    call_id: number(p, "call_id")?,
                    server_id: mcp_id(req(p, "server_id")?, "server_id")?,
                    tool_id: mcp_id(req(p, "tool_id")?, "tool_id")?,
                    arguments: arguments.clone(),
                }
            }
            "result" => {
                let p = frame(&["type", "run", "execution"])?;
                let execution = req(p, "execution")?;
                let e = fields(
                    execution,
                    "execution",
                    &["run_id", "status", "output", "error", "cleanup", "calls"],
                    &[],
                )?;
                RunId::parse(as_str(req(e, "run_id")?, "run_id")?)?;
                let status = as_str(req(e, "status")?, "status")?;
                let statuses = ["completed", "rejected", "cancelled", "timed_out", "failed"];
                // No answer of a shared Worker waits for its cleanup (S5).
                if !statuses.contains(&status) || req(e, "cleanup")? != &text("deferred") {
                    return Err(WireError::Schema("execution"));
                }
                Self::Result {
                    run: number(p, "run")?,
                    execution: execution.clone(),
                }
            }
            "closing" => {
                let p = frame(&["type", "reason"])?;
                let name = as_str(req(p, "reason")?, "reason")?;
                let (reason, _) = ClosingReason::ALL
                    .into_iter()
                    .find(|(_, n)| *n == name)
                    .ok_or(WireError::Schema("reason"))?;
                Self::Closing { reason }
            }
            "ended" => {
                let p = frame(&["type", "cleanup", "error"])?;
                let cleanup = match as_str(req(p, "cleanup")?, "cleanup")? {
                    "verified" => Cleanup::Verified,
                    "failed" => Cleanup::Failed,
                    "unknown" => Cleanup::Unknown,
                    _ => return Err(WireError::Schema("cleanup")),
                };
                let error = match req(p, "error")? {
                    Json::Null => None,
                    error => Some(error_body(error)?),
                };
                Self::Ended { cleanup, error }
            }
            _ => return Err(WireError::Schema("type")),
        })
    }

    pub fn to_json(&self) -> Json {
        match self {
            Self::Hello { ipc_version } => obj(vec![
                ("type", text("hello")),
                ("relay_version", num(VERSION)),
                ("ipc_version", num(ipc_version)),
            ]),
            Self::Ready => obj(vec![("type", text("ready"))]),
            Self::Started { run } => obj(vec![("type", text("started")), ("run", num(run))]),
            Self::ToolCall {
                run,
                call_id,
                server_id,
                tool_id,
                arguments,
            } => obj(vec![
                ("type", text("tool_call")),
                ("run", num(run)),
                ("call_id", num(call_id)),
                ("server_id", text(server_id)),
                ("tool_id", text(tool_id)),
                ("arguments", arguments.clone()),
            ]),
            Self::Result { run, execution } => obj(vec![
                ("type", text("result")),
                ("run", num(run)),
                ("execution", execution.clone()),
            ]),
            Self::Closing { reason } => {
                let name = ClosingReason::ALL.iter().find(|(r, _)| r == reason);
                obj(vec![
                    ("type", text("closing")),
                    ("reason", text(name.map_or("failed", |(_, n)| n))),
                ])
            }
            Self::Ended { cleanup, error } => {
                let cleanup = match cleanup {
                    Cleanup::Verified => "verified",
                    Cleanup::Failed => "failed",
                    // `deferred` is no end of a Worker.
                    Cleanup::Unknown | Cleanup::Deferred => "unknown",
                };
                obj(vec![
                    ("type", text("ended")),
                    ("cleanup", text(cleanup)),
                    ("error", error.as_ref().map_or(Json::Null, error_json)),
                ])
            }
        }
    }
}

fn member<'a>(value: &'a mut Json, key: &str) -> Option<&'a mut Json> {
    match value {
        Json::Object(pairs) => pairs.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// The `result` frame of a run. When it does not fit one frame, the `message` of every error in `calls` is emptied: the
/// script already got each one in full.
pub fn result_frame(run: u32, execution: Json) -> Result<Vec<u8>, WireError> {
    let mut frame = CoreFrame::Result { run, execution };
    let mut bytes = frame.to_json().to_bytes()?;
    if bytes.len() > MAX_FRAME as usize {
        if let CoreFrame::Result { execution, .. } = &mut frame
            && let Some(Json::Array(calls)) = member(execution, "calls")
        {
            for call in calls {
                let error = member(call, "error");
                if let Some(message) = error.and_then(|error| member(error, "message")) {
                    *message = text("");
                }
            }
        }
        bytes = frame.to_json().to_bytes()?;
    }
    match bytes.len() > MAX_FRAME as usize {
        true => Err(WireError::FrameTooLarge),
        false => Ok(bytes),
    }
}

fn refused(run: Option<u32>, code: ErrorCode, message: &str, limit: Option<Limit>) -> Refusal {
    Refusal::Rejected {
        run,
        error: ErrorBody {
            code,
            stage: Stage::Validated,
            message: message.to_owned(),
            limit,
        },
    }
}

/// The announced pairs of an `open`: form, repeats, count and IDs, in that order.
fn announced(value: Option<&Json>) -> Result<Vec<(String, String)>, Refusal> {
    let form = || refused(None, ErrorCode::VerificationFailed, "announced form", None);
    let invalid = |message| refused(None, ErrorCode::InvalidRequest, message, None);
    let Some(Json::Array(entries)) = value else {
        return Err(form());
    };
    let mut pairs = Vec::new();
    let mut tools: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in entries {
        let Json::Object(p) = entry else {
            return Err(form());
        };
        let (Some(Json::String(server)), Some(Json::String(tool)), 2) =
            (field(p, "server_id"), field(p, "tool_id"), p.len())
        else {
            return Err(form());
        };
        // A server-wide pair (`tool_id` exactly `*`) beside any other pair of its server repeats it.
        let seen = tools.entry(server).or_default();
        if seen.contains("*") || (tool == "*" && !seen.is_empty()) || !seen.insert(tool) {
            return Err(invalid("announced pair repeated"));
        }
        pairs.push((server.clone(), tool.clone()));
    }
    if pairs.len() > MAX_ANNOUNCED {
        return Err(invalid("announced over 4,098 pairs"));
    }
    let id = |id: &str| {
        (1..=limits::MAX_MCP_ID).contains(&id.len()) && !id.chars().any(char::is_control)
    };
    // The reserved discovery server is never announced server-wide.
    if pairs
        .iter()
        .any(|(s, t)| s == "*" || (s == "__codemode__" && t == "*") || !id(s) || !id(t))
    {
        return Err(invalid("announced ID"));
    }
    Ok(pairs)
}

/// The content of a `run` whose number is known.
fn run_frame(run: u32, pairs: &Pairs) -> Result<GatewayFrame, Refusal> {
    let form = |message| refused(Some(run), ErrorCode::VerificationFailed, message, None);
    let invalid = |message, limit| refused(Some(run), ErrorCode::InvalidRequest, message, limit);
    let over = |kind, observed: usize| {
        Some(Limit {
            kind,
            observed: observed as u64,
        })
    };
    let known = ["type", "run", "code", "input", "timeout_seconds"];
    if pairs.iter().any(|(k, _)| !known.contains(&k.as_str())) {
        return Err(form("run form"));
    }
    let (Some(Json::String(code)), Some(timeout)) =
        (field(pairs, "code"), field(pairs, "timeout_seconds"))
    else {
        return Err(form("run form"));
    };
    let Some(timeout_seconds) = as_u32(timeout, "timeout_seconds")
        .ok()
        .filter(|t| limits::TIMEOUT_SECONDS.contains(t))
    else {
        return Err(invalid("timeout_seconds is not 1 to 3600", None));
    };
    if code.len() > limits::MAX_CODE {
        let limit = over(LimitKind::CodeBytes, code.len());
        return Err(invalid("code over 64 KiB", limit));
    }
    let input = field(pairs, "input").cloned();
    let input_len = match &input {
        Some(input) => input.to_bytes().map_err(|_| form("input"))?.len(),
        None => 0,
    };
    if code.len() + input_len > MAX_REQUEST {
        let limit = over(LimitKind::RequestBytes, code.len() + input_len);
        return Err(invalid("code and input over 1 MiB", limit));
    }
    Ok(GatewayFrame::Run {
        run,
        code: code.clone(),
        input,
        timeout_seconds,
    })
}

impl GatewayFrame {
    pub fn decode(bytes: &[u8]) -> Result<Self, Refusal> {
        let root = parse(bytes)?;
        let kind = kind_of(&root)?;
        let Json::Object(pairs) = &root else {
            return Err(WireError::Schema("frame").into());
        };
        let frame = |keys: &[&str]| fields(&root, "frame", keys, &[]);
        Ok(match kind {
            "open" => {
                if pairs.len() != 3 || field(pairs, "relay_version") != Some(&num(VERSION)) {
                    let message = "open form or relay_version";
                    return Err(refused(None, ErrorCode::VerificationFailed, message, None));
                }
                Self::Open {
                    announced: announced(field(pairs, "announced"))?,
                }
            }
            "run" => run_frame(number(pairs, "run")?, pairs)?,
            "tool_result" => {
                let p = frame(&["type", "run", "call_id", "outcome"])?;
                Self::ToolResult {
                    run: number(p, "run")?,
                    call_id: number(p, "call_id")?,
                    outcome: outcome_from(req(p, "outcome")?)?,
                }
            }
            "cancel" => {
                let p = frame(&["type", "run", "reason"])?;
                Self::Cancel {
                    run: number(p, "run")?,
                    reason: cancel_reason(p)?,
                }
            }
            "stop" => {
                let p = frame(&["type", "reason"])?;
                let reason = cancel_reason(p)?;
                if !matches!(reason, CancelReason::Shutdown | CancelReason::Violation) {
                    return Err(WireError::Schema("reason").into());
                }
                Self::Stop { reason }
            }
            _ => return Err(WireError::Schema("type").into()),
        })
    }
}

/// What the core does with a Gateway frame that keeps the order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Delivery {
    Take(GatewayFrame),
    /// It crossed a frame of the core: nothing to do. A dropped `run` goes back to the Gateway's queue.
    Drop,
    /// Answer an `open` with `ended`, a `run` with its `result`.
    Reject(ErrorBody),
}

#[derive(Default)]
struct Run {
    started: bool,
    answered: bool,
    cancelled: bool,
    next_call: u32,
    open: BTreeSet<u32>,
    /// Calls still open at the run's result: one late `tool_result` each.
    abandoned: BTreeSet<u32>,
    core_bytes: u64,
    gateway_bytes: u64,
}

/// The order of one relay, both directions. The core passes what it reads through [`Order::gateway`] and what it
/// writes through [`Order::core`].
#[derive(Default)]
pub struct Order {
    hello: bool,
    /// Set by `open`; false when its content was refused.
    opened: Option<bool>,
    ready: bool,
    closing: bool,
    stopped: bool,
    ended: bool,
    runs: Vec<Run>,
}

fn known(runs: &mut [Run], run: u32) -> Result<&mut Run, WireError> {
    runs.get_mut(run as usize)
        .ok_or(WireError::Order("unknown run"))
}

fn charge(total: &mut u64, len: usize, cap: u64) -> Result<(), WireError> {
    *total += 4 + len as u64;
    match *total > cap {
        true => Err(WireError::Limit("run direction")),
        false => Ok(()),
    }
}

impl Order {
    /// One core frame body. An error is a violation of the core.
    pub fn core(&mut self, bytes: &[u8]) -> Result<CoreFrame, WireError> {
        if bytes.len() > MAX_FRAME as usize {
            return Err(WireError::FrameTooLarge);
        }
        let frame = CoreFrame::decode(bytes)?;
        let hello = matches!(frame, CoreFrame::Hello { .. });
        if self.ended || hello == self.hello {
            return Err(WireError::Order("core frame"));
        }
        // What a run may use before its result, which keeps its own room.
        let before_result = MAX_TOTAL - 4 - u64::from(MAX_FRAME);
        match &frame {
            CoreFrame::Hello { .. } => self.hello = true,
            CoreFrame::Ready => {
                if self.opened != Some(true) || self.ready {
                    return Err(WireError::Order("ready"));
                }
                self.ready = true;
            }
            CoreFrame::Started { run } => {
                let run = known(&mut self.runs, *run)?;
                if self.closing || run.started || run.answered {
                    return Err(WireError::Order("started"));
                }
                charge(&mut run.core_bytes, bytes.len(), before_result)?;
                run.started = true;
            }
            CoreFrame::ToolCall { run, call_id, .. } => {
                let run = known(&mut self.runs, *run)?;
                if !run.started || run.answered {
                    return Err(WireError::Order("tool_call"));
                }
                if *call_id != run.next_call {
                    return Err(WireError::Order("call_id"));
                }
                if *call_id >= limits::MAX_TOOL_CALLS {
                    return Err(WireError::Limit("tool calls"));
                }
                if run.open.len() >= limits::MAX_OPEN_CALLS {
                    return Err(WireError::Order("open calls"));
                }
                charge(&mut run.core_bytes, bytes.len(), before_result)?;
                run.next_call += 1;
                run.open.insert(*call_id);
            }
            CoreFrame::Result { run, .. } => {
                let closing = self.closing;
                let run = known(&mut self.runs, *run)?;
                // A run not started when `closing` went out was given back.
                if run.answered || (closing && !run.started) {
                    return Err(WireError::Order("result"));
                }
                charge(&mut run.core_bytes, bytes.len(), MAX_TOTAL)?;
                run.answered = true;
                run.abandoned = std::mem::take(&mut run.open);
            }
            CoreFrame::Closing { .. } => {
                if !self.ready || self.closing {
                    return Err(WireError::Order("closing"));
                }
                self.closing = true;
            }
            CoreFrame::Ended { error, .. } => {
                // A Ready core says `closing` first, so a `run` that crosses its end is given back.
                let complete = match self.ready {
                    false => error.is_some(),
                    true => {
                        error.is_none()
                            && (self.stopped
                                || (self.closing
                                    && self.runs.iter().all(|r| r.answered || !r.started)))
                    }
                };
                if !complete {
                    return Err(WireError::Order("ended"));
                }
                self.ended = true;
            }
        }
        Ok(frame)
    }

    /// One Gateway frame body. An error is a violation of the Gateway.
    pub fn gateway(&mut self, bytes: &[u8]) -> Result<Delivery, WireError> {
        let len = bytes.len();
        if len > MAX_RUN_FRAME as usize {
            return Err(WireError::FrameTooLarge);
        }
        let decoded = GatewayFrame::decode(bytes);
        let large = matches!(
            decoded,
            Ok(GatewayFrame::Open { .. } | GatewayFrame::Run { .. })
                | Err(Refusal::Rejected { .. })
        );
        if !large && len > MAX_FRAME as usize {
            return Err(WireError::FrameTooLarge);
        }
        let opening = matches!(
            decoded,
            Ok(GatewayFrame::Open { .. }) | Err(Refusal::Rejected { run: None, .. })
        );
        // `open` is the first frame after `hello`, once.
        if self.stopped || !self.hello || opening == self.opened.is_some() {
            return Err(WireError::Order("gateway frame"));
        }
        let ended = self.ended;
        let closing = self.closing;
        let unless = |gone: bool, frame| match gone {
            true => Delivery::Drop,
            false => Delivery::Take(frame),
        };
        match decoded {
            Err(Refusal::Violation(error)) => Err(error),
            Err(Refusal::Rejected { run: None, error }) => {
                self.opened = Some(false);
                Ok(Delivery::Reject(error))
            }
            Err(Refusal::Rejected {
                run: Some(run),
                error,
            }) => self.run(run, len, Delivery::Reject(error)),
            Ok(frame) => match frame {
                GatewayFrame::Open { .. } => {
                    self.opened = Some(true);
                    Ok(Delivery::Take(frame))
                }
                GatewayFrame::Run { run, .. } => self.run(run, len, Delivery::Take(frame)),
                GatewayFrame::ToolResult { run, call_id, .. } => {
                    let run = known(&mut self.runs, run)?;
                    charge(&mut run.gateway_bytes, len, MAX_TOTAL)?;
                    if run.open.remove(&call_id) {
                        Ok(unless(ended, frame))
                    } else if run.abandoned.remove(&call_id) {
                        Ok(Delivery::Drop)
                    } else {
                        Err(WireError::Order("call_id"))
                    }
                }
                GatewayFrame::Cancel { run, .. } => {
                    let run = known(&mut self.runs, run)?;
                    charge(&mut run.gateway_bytes, len, MAX_TOTAL)?;
                    if std::mem::replace(&mut run.cancelled, true) {
                        return Err(WireError::Order("second cancel"));
                    }
                    let gone = ended || run.answered || (closing && !run.started);
                    Ok(unless(gone, frame))
                }
                GatewayFrame::Stop { .. } => {
                    self.stopped = true;
                    Ok(unless(ended, frame))
                }
            },
        }
    }

    fn run(&mut self, run: u32, len: usize, taken: Delivery) -> Result<Delivery, WireError> {
        if !self.ready || run as usize != self.runs.len() {
            return Err(WireError::Order("run"));
        }
        // S4: the core holds the first count. A run that crossed `closing` or `ended` needs no place.
        let gone = self.closing || self.ended;
        let waiting = self.runs.iter().filter(|r| !r.answered).count();
        if !gone && waiting >= limits::RUNS_PER_WORKER {
            return Err(WireError::Order("open runs"));
        }
        let mut entry = Run::default();
        charge(&mut entry.gateway_bytes, len, MAX_TOTAL)?;
        self.runs.push(entry);
        Ok(if gone { Delivery::Drop } else { taken })
    }
}

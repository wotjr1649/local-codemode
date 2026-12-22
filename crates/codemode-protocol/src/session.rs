//! Host 쪽 순서·귀속 검증과 Host 전용 최종 결과(spec §5–7).
//! 카운터(seq·call_id·브리지 바이트)는 단계가 바뀌어도 초기화하지 않는다.

use std::collections::BTreeMap;

use crate::codec::WireError;
use crate::message::{
    CallOutcome, CancelReason, Envelope, ErrorBody, Limit, LimitKind, Message, Output, Payload,
    ProfileId, RunId, Side, Stage, encode,
};
use crate::{ErrorCode, limits};

/// 실행 단계별 허용 범위. 값은 고정 상수로만 만든다.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Profile {
    tool_calls: u32,
    javascript: bool,
    /// Start에 싣는 profile_id.
    start: ProfileId,
}

impl Profile {
    /// Native M0: ToolCall과 JavaScript payload를 받지 않는다.
    pub const M0: Self = Self {
        tool_calls: 0,
        javascript: false,
        start: ProfileId::P0,
    };
    /// P0 상한 전체(도구 요청 128). JavaScript는 M1 이후 단계에서만 쓴다.
    pub const P0: Self = Self {
        tool_calls: limits::MAX_TOOL_CALLS,
        javascript: true,
        start: ProfileId::P0,
    };
    /// [D-4] 시험 정책: 컴파일된 fixture 하나만, 도구 호출 없음. Start profile_id는 "conformance"다.
    pub const CONFORMANCE: Self = Self {
        tool_calls: 0,
        javascript: false,
        start: ProfileId::Conformance,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunStatus {
    Completed,
    Rejected,
    Cancelled,
    TimedOut,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cleanup {
    /// The Worker lives on, or its end has not been checked yet (S5).
    Deferred,
    Verified,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallState {
    NotDispatched,
    Dispatched,
    ResponseReceived,
    CancelRequested,
    OutcomeUnknown,
}

/// 호출별 상태와 원격 오류 분류(JSON-RPC code)·가린 실패 정보.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallReport {
    pub call_id: u32,
    pub state: CallState,
    pub rpc_error_code: Option<i64>,
    pub error: Option<ErrorBody>,
}

/// Host만 만드는 최종 결과. wire에서 decode하는 경로가 없고 crate 밖에서 직접 만들 수 없다.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ExecutionResult {
    pub run_id: RunId,
    pub status: RunStatus,
    /// completed일 때(cleanup verified 또는 deferred)만 채운다.
    pub output: Option<Output>,
    /// 최초 실패 원인. 정리 결과는 cleanup에 따로 남는다.
    pub error: Option<ErrorBody>,
    pub cleanup: Cleanup,
    pub calls: Vec<CallReport>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    AwaitHello,
    AwaitReady,
    Ready,
    Running,
    Stopping,
    Closed,
}

impl Phase {
    fn stage(self) -> Stage {
        match self {
            Self::AwaitHello | Self::AwaitReady => Stage::Bootstrapping,
            Self::Ready => Stage::Ready,
            Self::Running => Stage::Running,
            Self::Stopping | Self::Closed => Stage::Stopping,
        }
    }
}

struct Call {
    state: CallState,
    /// Internal `forwarded` state (m2-run-code spec R6): dispatched to a relay that may still report not_dispatched.
    forwarded: bool,
    done: bool,
    rpc_error_code: Option<i64>,
    error: Option<ErrorBody>,
}

pub struct HostSession {
    run_id: RunId,
    profile: Profile,
    phase: Phase,
    rx_seq: u32,
    tx_seq: u32,
    next_call: u32,
    bridge_bytes: usize,
    calls: BTreeMap<u32, Call>,
    started: bool,
    terminal: bool,
    /// The `reusable` flag of the run's `Closed`, once it has arrived.
    reusable: Option<bool>,
    /// Worker output charged to this run; only a shared Worker counts it here.
    output_bytes: u64,
    violated: bool,
    rejected: bool,
    output: Option<Output>,
    cancel: Option<CancelReason>,
    /// A Cancel frame was produced; a run gets one at most.
    cancel_sent: bool,
    error: Option<ErrorBody>,
}

impl HostSession {
    pub fn new(run_id: RunId, profile: Profile) -> Self {
        Self {
            run_id,
            profile,
            phase: Phase::AwaitHello,
            rx_seq: 0,
            tx_seq: 0,
            next_call: 0,
            bridge_bytes: 0,
            calls: BTreeMap::new(),
            started: false,
            terminal: false,
            reusable: None,
            output_bytes: 0,
            violated: false,
            rejected: false,
            output: None,
            cancel: None,
            cancel_sent: false,
            error: None,
        }
    }

    /// A run of a shared Worker, whose Hello and Ready are the Worker's.
    pub(crate) fn opened(run_id: RunId, profile: Profile) -> Self {
        Self {
            phase: Phase::Ready,
            ..Self::new(run_id, profile)
        }
    }

    /// What still checks the frames that cross the run's answer: its counters and its end so far, no call or output.
    pub(crate) fn rest(&self) -> Self {
        Self {
            phase: self.phase,
            rx_seq: self.rx_seq,
            tx_seq: self.tx_seq,
            next_call: self.next_call,
            started: self.started,
            terminal: self.terminal,
            output_bytes: self.output_bytes,
            violated: self.violated,
            cancel: self.cancel,
            ..Self::new(self.run_id.clone(), self.profile)
        }
    }

    /// The `reusable` flag of the run's `Closed`; None while the run is open on the wire.
    pub fn closed(&self) -> Option<bool> {
        self.reusable
    }

    /// Counts one Worker frame of this run, header included, against the run's output cap.
    pub(crate) fn charge(&mut self, bytes: usize) -> Result<(), WireError> {
        self.output_bytes += bytes as u64;
        if self.output_bytes > limits::MAX_WORKER_OUTPUT {
            let error = WireError::Limit("run output");
            self.violate(error);
            return Err(error);
        }
        Ok(())
    }

    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Worker 채널에서 decode한 envelope를 받는다. 위반은 기록되고 이후 모든 Worker 메시지를 거부한다.
    pub fn receive(&mut self, envelope: Envelope) -> Result<(), WireError> {
        let result = self.accept(envelope);
        if let Err(e) = result {
            self.violate(e);
        }
        result
    }

    /// What a refused frame or an exceeded limit records.
    fn error_of(&self, e: WireError) -> ErrorBody {
        let stage = self.phase.stage();
        let limit = match e {
            WireError::Limit("tool calls") => {
                Some((LimitKind::ToolCalls, u64::from(self.next_call) + 1))
            }
            WireError::Limit("bridge bytes") => {
                Some((LimitKind::BridgeBytes, self.bridge_bytes as u64))
            }
            WireError::Limit("run output") => {
                Some((LimitKind::WorkerStdoutBytes, self.output_bytes))
            }
            _ => None,
        };
        ErrorBody {
            code: e.code(),
            stage,
            message: e.to_string(),
            limit: limit.map(|(kind, observed)| Limit { kind, observed }),
        }
    }

    /// The Worker broke a rule: nothing more is taken from it.
    fn violate(&mut self, e: WireError) {
        let body = self.error_of(e);
        self.error.get_or_insert(body);
        self.violated = true;
        self.stop();
    }

    fn stop(&mut self) {
        if self.phase != Phase::Closed {
            self.phase = Phase::Stopping;
        }
    }

    fn accept(&mut self, envelope: Envelope) -> Result<(), WireError> {
        if self.violated || self.reusable.is_some() || self.phase == Phase::Closed {
            return Err(WireError::Order("message after end"));
        }
        if envelope.run_id != self.run_id {
            return Err(WireError::Order("run_id"));
        }
        // Hello belongs to the Worker, not to a run: it takes no number of the run.
        if matches!(envelope.message, Message::Hello { .. }) {
            if self.phase != Phase::AwaitHello || envelope.seq != 0 {
                return Err(WireError::Order("unexpected message"));
            }
            self.phase = Phase::AwaitReady;
            return Ok(());
        }
        if envelope.seq != self.rx_seq {
            return Err(WireError::Order("seq"));
        }
        self.rx_seq = self.rx_seq.checked_add(1).ok_or(WireError::Order("seq"))?;
        if self.terminal && !matches!(envelope.message, Message::Closed { .. }) {
            return Err(WireError::Order("message after end"));
        }
        match envelope.message {
            Message::Closed { reusable } if self.started => {
                self.reusable = Some(reusable);
                self.stop();
            }
            Message::Error(body) if body.code.worker_may_send() => {
                self.error.get_or_insert(body);
                self.terminal = true;
                self.stop();
            }
            // Cancel과 경쟁해 이미 날아온 호출은 위반이 아니지만 순서·상한에는 포함하고, 전송하지 않고 버린다.
            // The same holds when the core stopped the run: the Worker has not heard of it yet.
            Message::ToolCall { call_id, .. } if self.started => {
                if self.profile.tool_calls == 0 {
                    return Err(WireError::Order("tool call in M0"));
                }
                if call_id != self.next_call {
                    return Err(WireError::Order("call_id"));
                }
                if call_id >= self.profile.tool_calls {
                    return Err(WireError::Limit("tool calls"));
                }
                if self.calls.values().filter(|call| !call.done).count() >= limits::MAX_OPEN_CALLS {
                    return Err(WireError::Order("open calls"));
                }
                if self.phase != Phase::Running {
                    self.next_call += 1;
                    return Ok(());
                }
                self.calls.insert(
                    call_id,
                    Call {
                        state: CallState::NotDispatched,
                        forwarded: false,
                        done: false,
                        rpc_error_code: None,
                        error: None,
                    },
                );
                self.next_call += 1;
            }
            Message::Result { output }
                if matches!(self.phase, Phase::Running | Phase::Stopping) =>
            {
                // 취소·Host 실패 뒤의 Result는 성공이 될 수 없으므로 활성 호출 검사는 Running에만 둔다.
                if self.phase == Phase::Running && self.calls.values().any(|call| !call.done) {
                    return Err(WireError::Order("result with active calls"));
                }
                self.output = Some(output);
                self.terminal = true;
                self.stop();
            }
            _ => return Err(WireError::Order("unexpected message")),
        }
        Ok(())
    }

    /// Host 자신의 OS 관찰로 Ready를 확정한 뒤 부른다. Worker Hello만으로는 Ready가 아니다.
    pub fn mark_ready(&mut self) -> Result<(), WireError> {
        if self.phase != Phase::AwaitReady || self.violated {
            return Err(WireError::Order("ready"));
        }
        self.phase = Phase::Ready;
        Ok(())
    }

    /// Ready 이후 한 번만 Start 프레임을 만든다. 실패하면 상태를 바꾸지 않는다.
    pub fn start(&mut self, payload: Payload) -> Result<Vec<u8>, WireError> {
        if self.phase != Phase::Ready || self.started {
            return Err(WireError::Order("start"));
        }
        if let Payload::Javascript { code, .. } = &payload {
            if !self.profile.javascript {
                return Err(WireError::Schema("javascript payload in M0"));
            }
            if code.len() > limits::MAX_CODE {
                return Err(WireError::Limit("code"));
            }
        }
        let frame = self.encode_next(Message::Start {
            profile: self.profile.start,
            payload,
        })?;
        self.tx_seq += 1;
        self.started = true;
        self.phase = Phase::Running;
        Ok(frame)
    }

    /// Broker가 실제 전송을 시작하기 직전에 부른다. 중지 단계에서는 새 전송을 허용하지 않는다.
    pub fn mark_dispatched(&mut self, call_id: u32) -> Result<(), WireError> {
        self.mark(call_id, false)
    }

    /// Called right before a forwarding Broker writes the call to its relay (m2-run-code spec R6). Unlike a dispatched
    /// call, a forwarded call may still complete as not_dispatched, which only the relay peer can know.
    pub fn mark_forwarded(&mut self, call_id: u32) -> Result<(), WireError> {
        self.mark(call_id, true)
    }

    fn mark(&mut self, call_id: u32, forwarded: bool) -> Result<(), WireError> {
        match self.calls.get_mut(&call_id) {
            Some(call)
                if self.phase == Phase::Running
                    && self.error.is_none()
                    && !call.done
                    && call.state == CallState::NotDispatched =>
            {
                call.state = CallState::Dispatched;
                call.forwarded = forwarded;
                Ok(())
            }
            _ => Err(WireError::Order("dispatch")),
        }
    }

    /// 호출 완료를 기록한다. 실행 중이면 Worker에 보낼 프레임을, 취소·종료 뒤의 늦은 결과면 None을 돌려준다.
    /// 프레임을 만들 수 없으면 상태를 바꾸지 않는다.
    pub fn tool_result(
        &mut self,
        call_id: u32,
        outcome: CallOutcome,
    ) -> Result<Option<Vec<u8>>, WireError> {
        let call = self
            .calls
            .get(&call_id)
            .ok_or(WireError::Order("unissued call"))?;
        if call.done {
            return Err(WireError::Order("duplicate completion"));
        }
        let undispatched = call.state == CallState::NotDispatched;
        let forwarded = call.forwarded;
        let (state, rpc_error_code, error) = match &outcome {
            CallOutcome::NotDispatched(_) if !undispatched && !forwarded => {
                return Err(WireError::Order("dispatched call reported not_dispatched"));
            }
            CallOutcome::OutcomeUnknown(_) if undispatched => {
                return Err(WireError::Order(
                    "undispatched call reported outcome_unknown",
                ));
            }
            CallOutcome::NotDispatched(body) => {
                (CallState::NotDispatched, None, Some(body.clone()))
            }
            CallOutcome::OutcomeUnknown(body) => {
                (CallState::OutcomeUnknown, None, Some(body.clone()))
            }
            CallOutcome::RpcError { code, .. } => (CallState::ResponseReceived, Some(*code), None),
            CallOutcome::Response(_) => (CallState::ResponseReceived, None, None),
            CallOutcome::ResponseError(body) => {
                (CallState::ResponseReceived, None, Some(body.clone()))
            }
        };
        let frame = if self.phase == Phase::Running {
            Some(self.encode_next(Message::ToolResult { call_id, outcome })?)
        } else {
            None
        };
        if let Some(call) = self.calls.get_mut(&call_id) {
            *call = Call {
                state,
                forwarded,
                done: true,
                rpc_error_code,
                error,
            };
        }
        let Some(frame) = frame else {
            return Ok(None);
        };
        self.bridge_bytes += 4 + frame.len();
        if self.bridge_bytes > limits::MAX_BRIDGE {
            // Tool output, not the Worker, filled the bridge: the run fails but stays open for its Cancel, and the
            // frame that is not sent takes no number.
            let error = WireError::Limit("bridge bytes");
            let body = self.error_of(error);
            self.error.get_or_insert(body);
            return Err(error);
        }
        self.tx_seq += 1;
        Ok(Some(frame))
    }

    /// 실행 전체 취소. 전송된 활성 호출은 cancel_requested가 된다.
    /// Also for a run the core stopped on its own, while the Worker has not answered it.
    pub fn cancel(&mut self, reason: CancelReason) -> Result<Vec<u8>, WireError> {
        let answerable = self.started && !self.terminal && !self.violated;
        let open = self.reusable.is_none() && self.phase != Phase::Closed;
        if !answerable || !open || self.cancel_sent {
            return Err(WireError::Order("cancel"));
        }
        let frame = self.encode_next(Message::Cancel { reason })?;
        self.tx_seq += 1;
        for call in self.calls.values_mut() {
            if !call.done && call.state == CallState::Dispatched {
                call.state = CallState::CancelRequested;
            }
        }
        self.cancel_sent = true;
        // An earlier cause still decides the status.
        self.stopped(reason);
        Ok(frame)
    }

    /// Records the run's stop cause (m2-run-code spec R10) when a Cancel frame can no longer be produced, such as after
    /// a terminal message or before Start. A cause recorded earlier, an earlier failure and the closed message
    /// acceptance are kept.
    pub fn stopped(&mut self, reason: CancelReason) {
        // m2-run-code spec R10: a violation overrides any earlier cause; otherwise the first cause stays.
        if reason == CancelReason::Violation {
            self.cancel = Some(reason);
        } else if self.error.is_none() {
            self.cancel.get_or_insert(reason);
        }
        self.stop();
    }

    /// Host 쪽 실패(probe·정책·감독 등). 다른 원인보다 먼저 일어났고 Start 전이면 rejected로 끝난다.
    pub fn fail(&mut self, error: ErrorBody) {
        if self.error.is_none() {
            self.rejected = !self.started;
            self.error = Some(error);
        }
        self.stop();
    }

    /// 채널 EOF. terminal 이전의 EOF는 성공으로 해석하지 않는다.
    pub fn eof(&mut self) {
        // 취소 뒤의 EOF는 Host가 요청한 종료이므로 새 원인이 아니다.
        if !self.terminal && self.cancel.is_none() {
            let stage = self.phase.stage();
            self.error.get_or_insert(ErrorBody {
                code: ErrorCode::WorkerTerminated,
                stage,
                message: "channel closed before a terminal message".to_owned(),
                limit: None,
            });
        }
        self.phase = Phase::Closed;
    }

    /// 다음 tx seq로 프레임을 만든다. 호출자가 성공한 뒤에만 tx_seq를 올린다.
    fn encode_next(&self, message: Message) -> Result<Vec<u8>, WireError> {
        if self.tx_seq == u32::MAX {
            return Err(WireError::Order("seq"));
        }
        let envelope = Envelope {
            run_id: self.run_id.clone(),
            seq: self.tx_seq,
            message,
        };
        encode(&envelope, Side::Host)
    }

    /// 회수 확인 결과를 받아 최종 결과를 만든다. 최초 실패 원인과 정리 결과를 따로 보존한다.
    pub fn finish(self, cleanup: Cleanup) -> ExecutionResult {
        let stage = self.phase.stage();
        let (status, error, output) = match (self.cancel, self.error, self.output) {
            (Some(CancelReason::Deadline), error, _) => (RunStatus::TimedOut, error, None),
            // m2-run-code spec R10: a violation stop fails the run with the recorded protocol cause.
            (Some(CancelReason::Violation), error, _) => (
                RunStatus::Failed,
                error.or_else(|| {
                    Some(host_error(
                        ErrorCode::VerificationFailed,
                        stage,
                        "relay violation",
                    ))
                }),
                None,
            ),
            (Some(_), error, _) => (RunStatus::Cancelled, error, None),
            (None, Some(error), _) if self.rejected => (RunStatus::Rejected, Some(error), None),
            (None, Some(error), _) => (RunStatus::Failed, Some(error), None),
            // Without `Closed` nothing says that the script's Runtime was closed.
            (None, None, Some(_)) if self.reusable.is_none() => (
                RunStatus::Failed,
                Some(host_error(
                    ErrorCode::WorkerTerminated,
                    stage,
                    "channel closed before Closed",
                )),
                None,
            ),
            (None, None, Some(output))
                if matches!(cleanup, Cleanup::Verified | Cleanup::Deferred) =>
            {
                (RunStatus::Completed, None, Some(output))
            }
            (None, None, Some(_)) => (
                RunStatus::Failed,
                Some(host_error(
                    ErrorCode::CleanupFailed,
                    Stage::Reaped,
                    "cleanup not verified",
                )),
                None,
            ),
            (None, None, None) => (
                RunStatus::Failed,
                Some(host_error(
                    ErrorCode::WorkerTerminated,
                    stage,
                    "no terminal message",
                )),
                None,
            ),
        };
        let calls = self
            .calls
            .into_iter()
            .map(|(call_id, call)| CallReport {
                call_id,
                state: match call.state {
                    CallState::Dispatched if !call.done => CallState::OutcomeUnknown,
                    state => state,
                },
                rpc_error_code: call.rpc_error_code,
                error: call.error,
            })
            .collect();
        ExecutionResult {
            run_id: self.run_id,
            status,
            output,
            error,
            cleanup,
            calls,
        }
    }
}

fn host_error(code: ErrorCode, stage: Stage, message: &str) -> ErrorBody {
    ErrorBody {
        code,
        stage,
        message: message.to_owned(),
        limit: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{Json, parse};

    const RUN: &str = "0123456789abcdef0123456789abcdef";

    /// A P0 session past Start whose Worker has issued call 0.
    fn issued() -> HostSession {
        let run_id = RunId::parse(RUN).unwrap();
        let mut s = HostSession::new(run_id.clone(), Profile::P0);
        let envelope = |seq, message| Envelope {
            run_id: run_id.clone(),
            seq,
            message,
        };
        let hello = Message::Hello {
            worker_build_id: "w".into(),
        };
        s.receive(envelope(0, hello)).unwrap();
        s.mark_ready().unwrap();
        let code = Payload::Javascript {
            code: "1".into(),
            input: Json::Null,
        };
        s.start(code).unwrap();
        let call = Message::ToolCall {
            call_id: 0,
            server_id: "srv".into(),
            tool_id: "read".into(),
            arguments: Json::Object(vec![]),
        };
        s.receive(envelope(0, call)).unwrap();
        s
    }

    fn body(code: ErrorCode) -> ErrorBody {
        host_error(code, Stage::Running, "x")
    }

    fn response() -> CallOutcome {
        CallOutcome::Response(parse(br#"{"content":[]}"#).unwrap())
    }

    #[test]
    fn forwarded_call_accepts_not_dispatched() {
        let mut s = issued();
        s.mark_forwarded(0).unwrap();
        let refused = CallOutcome::NotDispatched(body(ErrorCode::ServerUnavailable));
        assert!(s.tool_result(0, refused).unwrap().is_some());
        let call = &s.finish(Cleanup::Verified).calls[0];
        assert_eq!(call.state, CallState::NotDispatched);
        assert_eq!(
            call.error.as_ref().map(|e| e.code),
            Some(ErrorCode::ServerUnavailable)
        );
    }

    #[test]
    fn dispatched_call_still_rejects_not_dispatched() {
        let mut s = issued();
        s.mark_dispatched(0).unwrap();
        let refused = CallOutcome::NotDispatched(body(ErrorCode::AuthorizationDenied));
        assert_eq!(
            s.tool_result(0, refused),
            Err(WireError::Order("dispatched call reported not_dispatched"))
        );
        // The refusal leaves the call open; it still completes once.
        assert!(s.tool_result(0, response()).unwrap().is_some());
    }

    /// m2-run-code spec R6: the completion branches of a forwarded call, and a stop with and without a Worker Cancel.
    #[test]
    fn forwarded_call_follows_the_r6_transitions() {
        for (outcome, state) in [
            (response(), CallState::ResponseReceived),
            (
                CallOutcome::ResponseError(body(ErrorCode::ProtocolError)),
                CallState::ResponseReceived,
            ),
            (
                CallOutcome::OutcomeUnknown(body(ErrorCode::Timeout)),
                CallState::OutcomeUnknown,
            ),
        ] {
            let mut s = issued();
            s.mark_forwarded(0).unwrap();
            s.tool_result(0, outcome).unwrap();
            assert_eq!(s.finish(Cleanup::Verified).calls[0].state, state);
        }
        let mut s = issued();
        s.mark_forwarded(0).unwrap();
        s.cancel(CancelReason::User).unwrap();
        assert_eq!(
            s.finish(Cleanup::Verified).calls[0].state,
            CallState::CancelRequested
        );
        let mut s = issued();
        s.mark_forwarded(0).unwrap();
        s.eof();
        assert_eq!(
            s.finish(Cleanup::Verified).calls[0].state,
            CallState::OutcomeUnknown
        );
    }

    /// m2-run-code spec R10: a violation stop is `failed` with the recorded cause, never `cancelled`.
    #[test]
    fn violation_cancel_fails_with_the_recorded_cause() {
        let mut s = issued();
        s.cancel(CancelReason::Violation).unwrap();
        s.fail(body(ErrorCode::VerificationFailed));
        let result = s.finish(Cleanup::Verified);
        assert_eq!(result.status, RunStatus::Failed);
        assert_eq!(
            result.error.map(|e| e.code),
            Some(ErrorCode::VerificationFailed)
        );
    }
}

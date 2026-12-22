//! The order rules of one Worker's runs (ipc-protocol, long-parallel-runs spec S7), one type per side. The core keeps
//! a `HostSession` per run; the Worker keeps the numbers of its open runs.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::codec::WireError;
use crate::limits::{
    MAX_OPEN_CALLS, MAX_TOOL_CALLS, MAX_WORKER_OUTPUT, RUN_END_RESERVE, RUNS_PER_WORKER,
};
use crate::message::{
    CallOutcome, CancelReason, Envelope, Message, Payload, ProfileId, RunId, Side, decode, encode,
};
use crate::session::{HostSession, Profile};

/// A Worker frame the core refuses. It ends the Worker; `run` is the run that sent it, when known.
#[derive(Debug, Eq, PartialEq)]
pub struct Violation {
    pub run: Option<RunId>,
    pub error: WireError,
}

struct Slot {
    session: HostSession,
    /// The session was handed out before `Closed`; what stays only checks the frames that cross.
    answered: bool,
}

/// The runs of one Worker on the core side.
pub struct HostRuns {
    worker_id: RunId,
    hello: bool,
    runs: BTreeMap<RunId, Slot>,
    used: HashSet<RunId>,
}

impl HostRuns {
    pub fn new(worker_id: RunId) -> Self {
        Self {
            worker_id,
            hello: false,
            runs: BTreeMap::new(),
            used: HashSet::new(),
        }
    }

    /// Runs whose `Closed` has not arrived.
    pub fn open(&self) -> usize {
        self.runs
            .values()
            .filter(|slot| slot.session.closed().is_none())
            .count()
    }

    /// Opens a run and returns its Start frame. The caller has observed Ready.
    pub fn start(
        &mut self,
        run_id: RunId,
        profile: Profile,
        payload: Payload,
    ) -> Result<Vec<u8>, WireError> {
        if !self.hello {
            return Err(WireError::Order("start before Hello"));
        }
        if self.used.contains(&run_id) {
            return Err(WireError::Order("run opened twice"));
        }
        if self.open() >= RUNS_PER_WORKER {
            return Err(WireError::Order("open runs"));
        }
        let mut session = HostSession::opened(run_id.clone(), profile);
        let frame = session.start(payload)?;
        self.used.insert(run_id.clone());
        self.runs.insert(
            run_id,
            Slot {
                session,
                answered: false,
            },
        );
        Ok(frame)
    }

    /// One Worker frame body: Hello once, else a message of an open run, already recorded in its session.
    pub fn receive(&mut self, frame: &[u8]) -> Result<Envelope, Violation> {
        let unknown = |error| Violation { run: None, error };
        let envelope = decode(frame, Side::Worker).map_err(unknown)?;
        if matches!(envelope.message, Message::Hello { .. }) {
            if self.hello || envelope.run_id != self.worker_id || envelope.seq != 0 {
                return Err(unknown(WireError::Order("Hello")));
            }
            self.hello = true;
            return Ok(envelope);
        }
        let id = envelope.run_id.clone();
        let Some(slot) = self.runs.get_mut(&id) else {
            return Err(match self.used.contains(&id) {
                true => Violation {
                    run: Some(id),
                    error: WireError::Order("frame after Closed"),
                },
                false => unknown(WireError::Order("unknown run")),
            });
        };
        slot.session
            .charge(4 + frame.len())
            .and_then(|()| slot.session.receive(envelope.clone()))
            .map_err(|error| Violation {
                run: Some(id.clone()),
                error,
            })?;
        if slot.answered && slot.session.closed().is_some() {
            self.runs.remove(&id);
        }
        Ok(envelope)
    }

    pub fn session(&mut self, run_id: &RunId) -> Option<&mut HostSession> {
        let slot = self.runs.get_mut(run_id).filter(|slot| !slot.answered)?;
        Some(&mut slot.session)
    }

    /// Takes a run's session for its `finish`. Before `Closed` the run stays open for the frames that cross: it is
    /// answered, but its thread still counts in the Worker.
    pub fn answer(&mut self, run_id: &RunId) -> Option<HostSession> {
        let slot = self.runs.get_mut(run_id).filter(|slot| !slot.answered)?;
        if slot.session.closed().is_some() {
            return self.runs.remove(run_id).map(|slot| slot.session);
        }
        slot.answered = true;
        let rest = slot.session.rest();
        Some(std::mem::replace(&mut slot.session, rest))
    }
}

/// What the Worker's frame reader does with a Host frame.
#[derive(Debug, Eq, PartialEq)]
pub enum HostInput {
    Start {
        run: RunId,
        profile: ProfileId,
        payload: Payload,
    },
    ToolResult {
        run: RunId,
        call_id: u32,
        outcome: CallOutcome,
    },
    Cancel {
        run: RunId,
        reason: CancelReason,
    },
    /// A late frame of a run the Worker has ended.
    Dropped,
}

#[derive(Default)]
struct WorkerRun {
    rx_seq: u32,
    tx_seq: u32,
    next_call: u32,
    awaiting: BTreeSet<u32>,
    /// Frame bytes sent, headers included, as the core counts them.
    tx_bytes: u64,
    /// A Result, an Error or a Cancel: only `Closed` may still be sent. This is the run's send gate.
    done: bool,
}

/// The runs of the Worker: every Host frame passes `receive`, every frame of a run `send`.
#[derive(Default)]
pub struct WorkerRuns {
    runs: BTreeMap<RunId, WorkerRun>,
    ended: HashSet<RunId>,
}

impl WorkerRuns {
    /// One Host frame body. An error ends the Worker.
    pub fn receive(&mut self, frame: &[u8]) -> Result<HostInput, WireError> {
        let Envelope {
            run_id,
            seq,
            message,
        } = decode(frame, Side::Host)?;
        if let Message::Start { profile, payload } = message {
            if seq != 0 {
                return Err(WireError::Order("seq"));
            }
            if self.runs.contains_key(&run_id) || self.ended.contains(&run_id) {
                return Err(WireError::Order("run opened twice"));
            }
            if self.runs.len() >= RUNS_PER_WORKER {
                return Err(WireError::Order("open runs"));
            }
            let run = WorkerRun {
                rx_seq: 1,
                ..WorkerRun::default()
            };
            self.runs.insert(run_id.clone(), run);
            return Ok(HostInput::Start {
                run: run_id,
                profile,
                payload,
            });
        }
        let Some(run) = self.runs.get_mut(&run_id) else {
            return match (self.ended.contains(&run_id), message) {
                (true, Message::ToolResult { .. } | Message::Cancel { .. }) => {
                    Ok(HostInput::Dropped)
                }
                _ => Err(WireError::Order("unknown run")),
            };
        };
        if seq != run.rx_seq {
            return Err(WireError::Order("seq"));
        }
        run.rx_seq = run.rx_seq.checked_add(1).ok_or(WireError::Order("seq"))?;
        match message {
            Message::ToolResult { call_id, outcome } => {
                if !run.awaiting.remove(&call_id) {
                    return Err(WireError::Order("call_id"));
                }
                Ok(match run.done {
                    true => HostInput::Dropped,
                    false => HostInput::ToolResult {
                        run: run_id,
                        call_id,
                        outcome,
                    },
                })
            }
            Message::Cancel { reason } => {
                run.done = true;
                Ok(HostInput::Cancel {
                    run: run_id,
                    reason,
                })
            }
            _ => Err(WireError::Order("unexpected message")),
        }
    }

    /// The frame of a run's next message. A refused message changes nothing.
    pub fn send(&mut self, run_id: &RunId, message: Message) -> Result<Vec<u8>, WireError> {
        let run = self
            .runs
            .get_mut(run_id)
            .ok_or(WireError::Order("unknown run"))?;
        let closed = matches!(message, Message::Closed { .. });
        if run.done && !closed {
            return Err(WireError::Order("message after end"));
        }
        let mut call = None;
        match &message {
            Message::ToolCall { call_id, .. } => {
                if *call_id != run.next_call {
                    return Err(WireError::Order("call_id"));
                }
                if *call_id >= MAX_TOOL_CALLS {
                    return Err(WireError::Limit("tool calls"));
                }
                if run.awaiting.len() >= MAX_OPEN_CALLS {
                    return Err(WireError::Order("open calls"));
                }
                call = Some(*call_id);
            }
            Message::Result { .. } if !run.awaiting.is_empty() => {
                return Err(WireError::Order("result with active calls"));
            }
            _ => {}
        }
        let terminal = matches!(message, Message::Result { .. } | Message::Error(_));
        let envelope = Envelope {
            run_id: run_id.clone(),
            seq: run.tx_seq,
            message,
        };
        let frame = encode(&envelope, Side::Worker)?;
        // The core takes a run over its output cap for a violation that ends the Worker, so no run may get there.
        let used = run.tx_bytes + 4 + frame.len() as u64;
        let keep = match envelope.message {
            Message::Error(_) | Message::Closed { .. } => 0,
            _ => RUN_END_RESERVE,
        };
        if used + keep > MAX_WORKER_OUTPUT {
            return Err(WireError::Limit("run output"));
        }
        run.tx_bytes = used;
        run.tx_seq = run.tx_seq.checked_add(1).ok_or(WireError::Order("seq"))?;
        run.done |= terminal;
        if let Some(call_id) = call {
            run.awaiting.insert(call_id);
            run.next_call += 1;
        }
        if closed {
            self.runs.remove(run_id);
            self.ended.insert(run_id.clone());
        }
        Ok(frame)
    }
}

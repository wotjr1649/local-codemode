# Intent: M3 scoped pressure observation
Status: draft

## Problem

The M3 delayed-read and reader-closed rows for the real `ChildStdin` adapter (N10-10 and N10-11, see
[conformance §8.3](../../specs/conformance.md)) stay BLOCKED. The two preloaded v2 selectors only show the order
of events on a preloaded test pipe. An independent review (finding F1) established that a blocking write which was
queued but has not yet entered the OS can produce the same observations as a write held by the pipe, and a longer
wait cannot tell them apart. A later review of the feasibility note added four gaps: the unloaded positive control
must measure transport completion and not a full reply; a write job and the separate flush job must be told apart;
queued, started and foreign work must be told apart; and the new owners (a runtime, a worker, a native handle)
need result-bearing cleanup on every exit.

## Outcome

A reviewed design, documents only, for a test-only observer. Under fixed, bounded, own fixtures it can either
positively establish, before the reader is released or closed, that the original target write of the unchanged
permitted v2 call was running on one identified, exclusive worker with pending I/O while the pipe was preloaded and
the reader gated, with a loaded-versus-unloaded contrast and an independent clean or closed outcome, or it leaves
the row BLOCKED with a named reason. The design separates what it settles (completeness of the procedure) from what
only a later run can show (calibration of the thread flag on this pipe type, and runtime behavior). It claims no
kernel quota and no production scheduling property.

## Affected users and systems

The owner and reviewers of M3. Future Build touches only the Gateway workspace test code in the
`relay_order` test module of `crates/codemode-gateway/src/run.rs` and the existing `#[cfg(test)]` boundary of
`crates/codemode-gateway/src/spawn.rs`. No product code, Host, user, setting, Worker, Core, IPC or release image.

## Constraints

- Follow [AGENTS.md](../../../AGENTS.md) and the approved [M3 change](../m3-authorization/spec.md): all of its gates,
  limits, privacy rules and stop conditions remain. This change is supplemental and relaxes none of them.
- No production change, no new dependency or Cargo feature, no OS policy change, no Native start, no real MCP,
  no network, no diagnostic transmission. Every fixture is own, fixed and finite.
- The documents are a proposal and a **supplemental contract**: the approved M3 change stays byte-identical and is
  not rewritten for this change to be used. Approval authorizes no Windows call and no execution. Implementation
  starts only after the independent READY verdict and the owner's approval of the documents; if the owner's
  approval explicitly covers both the scope and the start of implementation, no second request is needed. The
  devflow gates, independent reviews, each commit approval and the execution conditions still apply, and no branch,
  commit or system action is taken automatically. Execution also waits for the independently isolated offline
  interval that the M3 evidence ledger still lists as unresolved. That interval is a development evidence condition and
  this fixture a supplementary experiment; neither is a product offline, login or remote-session policy.
- The repository is public: machine-specific measurements stay out of tracked files.

## Decisions

- The owner chose design review only after F1 (M3 evidence §62). Both preloaded selectors stay held and keep their
  label as ordering controls.
- Proposed for approval, not yet decided: one narrow test-only unsafe boundary (Q1 below); one dedicated
  single-worker runtime, built and owned by a lifecycle thread started first, used only to receive the one target
  write; a native thread-flag sample as a discriminator candidate, never as proof by itself; calibration before any
  claim; BLOCKED on any missing evidence. None of this asserts that any unsafe surface is approved.

## Open questions

Each is a separate single-select owner decision at approval time.

- Q1. Allow the test-only unsafe calls of R6 (worker-owned handle duplication, the pending-I/O flag query, a bounded
  exit wait) inside the existing `spawn.rs` boundary? Recommended: yes, exactly as specified, because there is no
  safe alternative discriminator within current authority.
  - If yes: this supplement becomes the scoped exception for that one probe, recorded in its own approval record. The
    approved M3 plan and spec are not edited; the workspace contract gets a short note at Build. Nothing broader is
    allowed: no new feature, module, crate, dependency or call, and the probe's code and fixtures are independently
    reviewed before the first calibration.
  - If no: the pressure rows stay BLOCKED, the two preloaded selectors stay ordering controls, and this change ends
    without implementation.
- Q2. Accept the narrowed claim of R1 (load-associated pending I/O on the identified worker that carried the
  original target write, in this instrumented arrangement) as the strongest claim this design can support, with the
  gate verdict still made through the ledger and independent review? Recommended: yes.
  - If yes: the ledger may record that wording for a row whose every control passed; it does not clear the row,
    the held selectors or M3 acceptance.
  - If no (exact pipe-quota attribution required): this design cannot observe it, the rows stay BLOCKED and the
    change ends without implementation.

## Acceptance criteria

These are future Build and Test obligations. Review of this document does not satisfy them.

- PO-AC-1. The native probe passes its own capability calibration on bounded own data: a positive for a blocked
  synchronous pipe write on the dedicated worker, and no positive for a completed write, before any product cell
  may count.
- PO-AC-2. Routing and attribution are exclusive: one worker, one routed target write, no other job, I/O or
  worker change in the sample window, and every violation is rejected by a named negative control, judged by the
  accepted count, the owed flush and true queue occupancy, never by an inserted Pending.
- PO-AC-3. Both loaded cells (delayed read and reader closed), for both peer revisions, obtain the positive samples
  while the peer is still gated, then the independently observed drained or closed terminal outcome.
- PO-AC-4. The unloaded gated control completes write and flush while the peer is gated, then the full call and reply.
- PO-AC-5. Every actor, the runtime and the native handle are torn down by a lifecycle owner started and registered
  before the runtime, with result-bearing supervision on all failure paths, native worker-exit confirmation and the
  first failure preserved.
- PO-AC-6. The M3 inputs, both preloaded selectors, production limits and privacy separation are unchanged, and
  every unrun or unmet condition is reported as NOT_RUN or BLOCKED. The full Gateway test suite stays held while
  the two preloaded selectors are held, until a separate ordering-only review and authority clear it; the root
  workspace suites do not include them.

## Scope, exclusions, dependencies and permissions

Only these three documents are proposed now. Future implementation is limited to the [plan](plan.md) and starts
only after the independent READY verdict and the owner's approval with decisions Q1 and Q2, including the start of
implementation if the owner's approval says so. Excluded:
any production or Worker change, a Job or scheduling assumption, a kernel-quota claim, a pipe-size change, a larger
request or prefill, new features, a second observation technique, and M3 acceptance. Depends on the pinned Tokio
1.54.1 and `windows` 0.101.0 sources already in the lock and on the M3 supervisor of `run.rs`.

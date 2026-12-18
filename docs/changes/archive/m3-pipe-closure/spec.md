# Spec: M3 pipe closure evidence
Status: draft

## Goal and precedence

This draft describes a prospective amendment to [M3 pressure observation](../m3-pressure-observation/spec.md).
The identifiers R1 through R12 and PO-AC-1 through PO-AC-6 refer to that contract. The [plan](plan.md)
maps p1 through p9 to the original exact selectors. Changes apply only to a new, separately approved set.

Retain R1's limited claim, the pinned R2 sources, R3 through R7, R10 and all R12 safeguards. Replace only
the stated closure predicates in R8 and R9, extend their controls and add L8 to R11. R7 still evaluates
terminal evidence with its original precedence. No terminal result alone establishes pressure. Preserve the
original stopped set under B-3. No retry or fallback is authorized by this document.

## Rules

### C1. Attribution at the result boundary (D1)

For the normal p4 Foreign cells and the p9 reader-closed cells, identify the original, unchanged permitted
target line on the real adapter. Use the same warmed connection, gate, peer and exclusive worker as before.
The only eligible error is the first failing result of the target line's own `poll_flush` observed in the R5
wrapper after gate release. A p9 success likewise needs that flush's positive completion.

Evaluate the following predicates **at the eligible result**, before later cleanup can add observations.

- Exactly one routed write poll since the base, with a full handoff. No other write, intervening completed
  flush or shutdown result between handoff and this result. A pending poll is not a completion.
- The result arrived strictly before both the writer's `WRITE_DEADLINE` measured from full handoff and the
  existing `CALL_BOUND` measured from call start. Do not restart either clock on gate release or peer close.
- For an error, the wrapper received the actual target's deferred I/O error with Rust kind `BrokenPipe`.
  A later write, shutdown, cancellation, unrelated failure or synthetic refusal cannot supply it.
  Interpret the kind under the pinned
  [Rust 1.100.1 Windows error mapping](https://github.com/rust-lang/rust/blob/1.100.1/library/std/src/sys/io/error/windows.rs).
- For successful completion, positively observe the target's own completed write and successful inner flush.
  Accepted bytes, zero error counts, dropped futures and inserted pending polls are insufficient.

Pass the inner results through unchanged. Do not introduce an extra poll to obtain evidence. If the result
cannot be bound uniquely, is absent or is late, block the claim. Independently finish all existing teardown
checks. A later error cannot erase the first failure or supply missing evidence.

### C2. R8 capability Closed, p1

Keep Drained, Closed and Unloaded in order. Drained and Unloaded retain every existing check. For Closed
keep the fixed 4096-byte prefill and the one 256-byte own `write_all` job. Require the loaded baseline,
first and last valid positive samples, unchanged gated observations and unfinished job at the gated check.
Only then request quit without opening the reader gate.

Require the sole reader to terminate by intentional close, with positive evidence that it never attempted
a read. Require zero captured bytes, no read error, no overflow, and no clean EOF in place of quit.
Prove these facts from the existing gate, reader path and observed exit. Zero bytes alone cannot establish
this. Require job completion within the existing bound, a valid negative post-sample and clean actor,
ledger, handle and teardown facts. Classify the job's own return as exactly one of the following.

| Result | Evidence |
| --- | --- |
| Local completion | The fixed job returned success for its entire input. No peer receipt follows from this. |
| Closed peer | The same job returned an actual I/O error of kind `BrokenPipe`. |

An unfinished job, `WriteZero`, any other error, panic, cancellation, deadline, missing or contradictory
outcome blocks the cell. This is a calibration without a Gateway call. It establishes neither a single OS
call nor a precise ordering between the handle drop and the write return.

### C3. R8 closed-before-execution proof, p4 Normal (D2 and D3)

Use `queued_cell(true, modern, Plan::Normal)` for **both** peer revisions. Require the existing positive
sample due to Foreign and the existing `REJECTED(ForeignIo)` pressure verdict. Independently assert the
following terminal evidence, even when the rejection reason matches.

1. Foreign started and remained unfinished at every sample and when the peer end was observed.
   The unchanged gate and poll history prove that the one target remained queued behind Foreign.
2. Observe the peer ending with `Quit` before `plan_release`. Require no entry into the gated read,
   zero prefix taken and no increment in received bytes or parsed calls through closure.
3. Require Foreign's own release witness under that Quit condition. The drain branch cannot count.
   Foreign did not expire or end early. The lifecycle recorded one worker start and one stop,
   and the ledger contains exactly one Target entry. The Target entry's own started and finished
   flags are not evidence of execution.
4. Only after closure may Foreign be released so that the queued target can execute. Require **the
   target's own terminal flush result** under C1, which must be `BrokenPipe`. Require a bounded
   unsuccessful call due to the closed connection, no replay, and the original native exit and
   settlement checks. No other submission or later error may stand in for that target.

If any fact is missing, the selector fails even with the expected rejection. This additional predicate
never feeds the pressure rejection itself. Keep p3's Gate/drain witness unchanged. Keep every p4 abort
plan and p6 busy-worker case mandatory as written. Neither aborts nor teardown-only cases count as this
proof. A queued target's error gives no credit for in-flight pressure or for the local outcome of p9.

### C4. R9 loaded reader-closed proof, p9

Keep p8 delayed read unchanged, including its exact request, receipt, reply, flush, no cancel and EOF.
For each p9 revision keep the original full handoff, load, real adapter, attribution, sampling window and
peer gate. Require the R7 evidence for `ESTABLISHED` before requesting closure and the complete R7 verdict
with terminal facts afterwards. Require each of the following.

- The peer exited with `Quit`, consumed no prefix, received no additional bytes, parsed no call and gave
  no reply. Use the peer's own counters, gate and observed exit. Require exactly one launch and no replay.
- The original call failed within its existing bound because the peer closed without replying. Positively
  distinguish connection loss or end of stream from timeout, unrelated cancellation or other refusal.
- Exactly one C1 outcome occurred, either the attributable `BrokenPipe` or positive local completion with
  successful inner flush and no error. Neither permits a successful application call.
- Require a negative post-close sample and all original ownership, exit and cleanup assertions.

The normal p4 proof is separately mandatory on the same revision. Do not borrow an outcome across cells.
An unresolved p9 terminal fact fails the selector under the R7 rule, including `TerminalMismatch` where
applicable. Missing evidence never counts as a successful completion.

### C5. Test-only evidence and negative controls

Record p1's result in the capability job, adapter results in the R5 pressure observer wrapper, and the
specific closed-channel outcome in a pressure-only bounded call helper. Existing booleans and aggregate
counts cannot encode these facts. Preserve the exact production write path. Do not edit `Counting`,
`Taking`, the production writer, or any fixture shared with the preloaded ordering tests or other M3
controls. If these boundaries are insufficient, leave the claim blocked. Private evidence uses closed
categories per selector and revision, never payloads, identities, raw error codes or Host diagnostics.

Keep the p1 ending table in p1. Replace its single good Closed case with both C2 outcomes and retain every
negative case. In p2 table-test the separate p4 and p9 terminal predicates as pure functions of recorded
categories, with no live I/O. Include the eligible outcomes and reject unfinished jobs, unknown or unrelated
errors, misattribution to shutdown or cancellation, deadline-only failure, unplanned close, close before full handoff,
unexpected read or delivery, open reader, successful call after nonreceipt, and missing p4 error even
when the pressure rejection is correct. Keep the original failure precedence, latch and seam cases.

### C6. R11 limitation L8

A write job sampled unfinished before peer closure may complete locally or fail. Neither result is
guaranteed. Local completion does not establish receipt. The proof does not order the actual handle drop
against the return, identify the exact OS call, measure pipe quota or generalize to production scheduling.
Keep L1 through L7.

## Acceptance criteria and assertions

Every original selector, cell and expected gate verdict remains mandatory. The changes below are limited
to the new set. The [M3 authorization criteria](../m3-authorization/spec.md) remain in force.

| Criterion | Required evidence in addition to the unchanged controls |
| --- | --- |
| PO-AC-1 | p1 with C2 replacing only its Closed ending and the C5 p1 table. |
| PO-AC-2 | p2 with C5, p3 unchanged, p4 with C3 for both revisions and all prior abort plans, p5 unchanged. |
| PO-AC-3 | p8 unchanged and p9 with C4, both requiring the original pressure evidence. C3 is separate required evidence. |
| PO-AC-4 | p7 unloaded contrast unchanged. |
| PO-AC-5 | p6 teardown controls unchanged. |
| PO-AC-6 | All preservation, full regression and independent review obligations unchanged. No excluded failing selectors. |

## Remaining conflict and holds

The preloaded v2 reader-closed ordering test and other relay, Host and synth closure controls still assert
an in-flight adapter failure. The proposed change does not guarantee that behavior. Their results,
expectations and holds are not reinterpreted. Neither group supplies evidence for the other. Keep both
preloaded ordering selectors, the full Gateway suite and PO-AC-6 held under B-4. Any change to these tests
needs separate scoped review, including ordering-only review of the two preloaded selectors.
No entry here permits a new trial, changes an earlier verdict or implies M3 acceptance.

# Intent: M3 B-4 order
Status: draft

## Problem

Two held closure controls read the adapter failure counters right after the call returns. The call error can
arrive before the writer's own flush result is observed, so a failure of the check cannot be told apart as
"too early" or "no error". Today one assertion message covers both. The
[pressure contract](../m3-pressure-observation/spec.md) holds these selectors under B-4, and the
[pipe closure change](../m3-pipe-closure/spec.md) keeps that hold and labels the closure controls OS-outcome
dependent (L8).

## Outcome

Make the check ordered, nothing more. In the closed branch of the two affected cells, wait with the existing
bounded observation helper `pipe_wait` for the same failure-counter predicate before the tally snapshot, then
run the original assertions unchanged.

- Affected selectors, relative to `run::relay_order::`: `controls_b4_pipes_v2_synth_reader_closed` and
  `controls_b4_pipes_synth_reader_closed_before_the_line_is_read`.
- The other held selectors (the preloaded delayed-read control, the relay and Host closure controls) have no
  ordering defect and are not edited.

## Affected users and systems

Maintainers of the Windows Gateway tests for M3 authorization rows N10-10 and N10-11. No change to what a Host,
caller, Worker or server may do or observe, and none to the [Gateway contract](../../specs/gateway.md),
permissions, payload, transport or IPC.

## Constraints and decisions

The scope is documentation only. Reasons are stated with each decision.

- **D1 (option 1): ordering only.** One existing `pipe_wait` with the identical predicate, closed branch only. A
  smaller change cannot remove the race, and a larger one (new helper, poll, field or output) adds evidence
  surface this problem does not need.
- **D2 (option 1): assertions stay verbatim.** The four closure assertions remain OS-outcome dependent. Whether
  the OS returns an error or completes a write locally after its reader closed (L8) is neither decided nor
  assumed here; a two-outcome replacement is a new claim and needs its own change.
- **Fixed form only.** The two edited selectors are interpreted only in their fixed form. Their present form
  still has the race and its failure would be uninterpretable.
- **Records stay immutable.** The authorization, pressure and pipe closure changes, their approvals and failure
  history are not edited; amendments live in this change. Do not reuse any earlier evidence, seal, comparison,
  review or authority for a candidate that contains the edit.
- **No new behaviour.** No product change, write, endpoint, load, delay, timeout, selector, dependency, monitor
  or evidence output; no removal, ignore or filtering of a test; no use of the pressure selectors p1-p9 or the
  calibration as a result for these selectors.

## Acceptance criteria

| Criterion | Required evidence |
| --- | --- |
| Order | In both cells the closed branch waits for the failure-counter predicate before the tally snapshot; every original assertion, message and later check is unchanged. |
| Isolation | The release execution path of both cells is unchanged in behaviour and order. The only added statement in each cell is one `pipe_wait` guarded to the closed case. The preloaded delayed-read selector's executed path, the production writers, `Counting`, `Taking`, `PipePeer`, `Prefill` and all other selectors are unchanged. |
| Honesty | A local completion or an absent error still fails the selector; the change cannot turn it into a pass. |
| Holds | All five held selectors, the unfiltered Gateway workspace test and PO-AC-6 stay held. The change releases none of them. |

## Scope, dependencies and permissions

- In scope: the two closed-branch waits in the Gateway test code, and the later record of the ordered check.
- Out of scope: everything listed under Constraints, the release of any hold, new execution and M3 acceptance.
- Depends on: the approved pressure and pipe closure changes (unchanged), the B-2 evidence condition of the
  pressure contract for any dependent execution, and the existing `pipe_wait` helper.
- Permissions: this change grants no Build, execution, hold release or acceptance authority. Each is a separate
  later owner decision.

## Open questions

None for this scope. Whether the closure controls can ever pass depends on the OS outcome (L8) and is not decided
here. Releasing their hold is a separate decision after Build, review, a re-seal and the B-2 condition.

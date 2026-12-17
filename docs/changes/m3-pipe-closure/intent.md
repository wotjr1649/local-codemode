# Intent: M3 pipe closure evidence
Status: draft

## Problem

A write that was unfinished while a reader was gated can return successfully even when the reader never
consumes the message. The [pressure contract](../m3-pressure-observation/spec.md) currently requires the
loaded calibration write to fail on close and the corresponding real adapter to report failure. Those are
stronger requirements than failure of a call that never received a reply.

The original calibration failed its Closed ending. The real reader-closed cell did not run. The old result,
its stop rule and all historical approvals stand. Nothing in this change converts an earlier result to a pass.

## Outcome

Separate two questions using existing fixtures.

- **A. In-flight closure.** What happened to the sampled write, what did the peer receive, and did the
  actual call fail because the peer closed without replying?
- **B. Closed before execution.** Does the real adapter report the error of a write that starts only
  after the intended reader has closed?

Require both in a fresh, independently reviewed set. This deliberately gives up the claim that the
in-flight write itself must fail. It permits a local completion only with the positive evidence in the
[spec](spec.md). A correct rejection of a misleading pressure sample cannot substitute for B.

## Affected users and systems

This concerns maintainers of the Windows Gateway tests for M3 authorization rows N10-10 and N10-11.
No change to what a Host, caller, Worker or server may do or observe. In particular, no change to the
[Gateway authorization contract](../../specs/gateway.md), permission checks, payload, transport or IPC.

## Constraints and decisions

The owner selected the A/B distinction and the three attribution clarifications in the spec as the basis
for these drafts. The scope here is documentation only. The existing independent pressure review, limits,
isolation, non-transmission, approved fixture boundaries and first-failure rules still apply.

- Reuse the normal Foreign control on both peer revisions. Do not add a write, endpoint, load, delay,
  native call, dependency, retry, or selector. Keep the adverse controls, abort paths and shared fixtures.
- Keep the original change records immutable. This proposal requires its own review and approval.
  Implementation, building, new evidence and any release of held tests require separate authority.
- Exclude settings, N-10 execution, real services and any change to operating system policy. They receive
  no acceptance credit from this change.

## Acceptance criteria

| Criterion | Required evidence |
| --- | --- |
| A | PO-AC-1 and PO-AC-3 retain the original loaded and unloaded contrasts, positive terminal facts and independent peer observations. |
| B | PO-AC-2 proves the queued target's own broken-pipe error on both revisions in addition to the required pressure rejection. |
| Integration | All PO-AC rows, negative cases, ordering holds, M3 authorization checks and unfiltered regression obligations remain accounted for. |

## Open questions

Can the pressure-only boundaries expose the exact error, completion, reader and call facts within the
unchanged deadlines? If not, keep the claim blocked. The older closed-reader controls retain their own
requirements. This change cannot settle their compatibility or grant M3 acceptance.

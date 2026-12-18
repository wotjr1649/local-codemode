# Intent: M3 closed-reader order for the four held closure controls
Status: draft

## Problem

The four held closure controls (`controls_b4_pipes_v2_synth_reader_closed`,
`controls_b4_pipes_synth_reader_closed_before_the_line_is_read`, `controls_b4_pipes_relay_reader_closed_at_pending_flush`,
`controls_b4_pipes_host_output_reader_closed_at_pending_flush`) assert the adapter's counted error for a write that is
already submitted when the reader closes. By L8 of the [pipe closure](../m3-pipe-closure/spec.md) such a write may
complete locally or fail, so the assertion bundles an OS-dependent claim with a claim that test order can fix. The
[b4-order](../m3-b4-order/spec.md) wait removed only the race.

## Outcome

Two separate claims, only the second kept by these four selectors:

- **A. Already executing write.** It may complete locally or fail (L8). The four selectors stop asserting it and imply
  nothing about whether the OS write was already running at closure.
- **B. Write executed after verified closure.** On each route (synth v2, synth v1 8 KiB, relay, Host output) the real
  adapter error and the route's own terminal result are asserted as before, with closure positively observed before the
  worker is given back.

## Affected users and systems

Test code in the pipe section of `crates/codemode-gateway/src/run.rs` and the test-only
[conformance §8.3.1](../../specs/conformance.md). No product code.

## Constraints

- Keep exactly these four selectors, their bytes and every error and post-failure assertion they already make. Only
  their order is made deterministic.
- Reuse what exists: the supervised one-worker Pool, `gate_job`, `RouteHandle::enter`, `hold_release`, `pipe_wait`. The
  Pool serves only the target's synchronous write submission.
- No new selector, test, load, sleep, delay, timeout, bound, privilege, external tool or production change. No pressure
  claim. p9 and the p4 C3 / busy-worker proofs stay separate and neither supplies the other.
- Approved documents and history stay immutable. Nothing here authorizes a build, an execution, a retry or a hold release.

## Decisions

- Owner: one joint minimal amendment for H2 to H5 only; H1 is not touched.
- Proposed (for review): the ordering device above is the minimum. A cell it cannot serve stays held as written; a
  two-outcome classification for these four is not adopted here (it would drop claim B and needs its own decision).

## Open questions

None.

## Acceptance criteria

- Each selector, by diff review, orders closure before the target's execution with the existing Pool and still makes its
  original error and post-failure assertions.
- The default and release behavior of the shared cells and factories, and every non-held selector, are unchanged.
- The documents state claims A and B, the per-cell applicability and what stays held.

## Scope, exclusions, dependencies and permissions

Out of scope: H1, the nine pressure selectors, `eligible`, production code, hold release, a fresh set, any run.
Depends on the approved [b4-order](../m3-b4-order/spec.md), [pipe closure](../m3-pipe-closure/spec.md) and
[peer death](../m3-peer-death/spec.md) changes. Git, Build, execution and hold release each need a separate owner decision.

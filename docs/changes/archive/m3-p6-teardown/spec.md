# Spec: M3 p6 teardown, attributed local outcome
Status: draft

## Goal

Make the four in-flight abort histories of p6 accept only an attributed outcome of their already submitted write,
as stated in the [intent](intent.md). It is a prospective amendment to the
[pressure](../m3-pressure-observation/spec.md) and [pipe closure](../m3-pipe-closure/spec.md) contracts for a new,
separately authorized set only. R1 to R12, C1 to C6 and the [B-4 order](../m3-b4-order/spec.md) rules are referenced,
not edited.

## Rules

### A1. Scope

The histories `SampleError`, `LateObserver`, `HoldCap` and `CloseUnobserved`, in the history loop of
`controls_b4_pressure_probe_teardown_paths`. Their ruling, `aborted`, `opened` and gate phase expectations stay
exactly as they are, and so do the loop's peer, prefill, wrapper, flush-return, Pool-record and settlement checks. Every one of these
evidence controls stays required for the four histories; the new predicate adds to them and replaces only the one
assertion named in A2. The rulings of all eleven histories are the earlier ones, unchanged.

### A2. The attributed outcome

For these four histories the assertion `adapter_failed == expect.adapter_failed` is replaced by one predicate over
the recorded result `local` (the `FlushKind` that `eligible` returned, or none) and `adapter_failed`:

| `local` | `adapter_failed` | Result |
|---|---|---|
| `Completed` | false | accepted: the target's own completed write and successful inner flush |
| `BrokenPipe` | true | accepted: the target's own deferred `BrokenPipe` |
| none, or any other pairing | any | the selector fails |

An absent error never stands in for a completion. `eligible` is reused unchanged and judges the first flush result
after the handoff at the result itself: one routed write with a full handoff, no other write, completed flush or
shutdown in between, strictly before the writer deadline from the handoff and the call bound from the call start,
with the kind `Completed` or `BrokenPipe`. `Other` is never accepted. Neither clock restarts on gate release or
peer close.

Which clock binds: `Bare` makes no call, so the call start of A3 is a stand-in. It precedes the opening instant, and
the call bound (`CALL_BOUND`, the bound of the SDK call in the pressure cells) is longer than the writer deadline
(`WRITE_DEADLINE`). The call bound therefore never binds here; the effective clock is the writer deadline from the
full handoff, and no reader may infer an exercised call bound. This is a new, bounded mandatory-failure mode: an
adapter result that reached the wrapper at or after that deadline fails the selector, where the old assertion counted
an error that arrived at any time up to the existing wait.

### A3. Evidence capture

- No new `Bare` field. `fallback_cell` (the protected busy-worker queued target) destructures `Bare` exhaustively, and
  `poll_line` is shared by it, by `NotTarget`, by `RouteError` and by the panic cell; none of them is edited.
- In `bare_history`, a local optional instant `begun` is taken immediately before each of the two target polls the four
  histories use (the `CloseUnobserved` arm and the generic arm). It is not the opening instant, not re-taken later and
  not a poll. It is passed to `Bare::finish` as one parameter; `finish` has the one caller `bare_history`.
- `Bare::finish` computes `local = eligible(gate, &self.base, begun)` from the gate record, where `self.base` is the
  snapshot `Bare::new` takes before any write. A later snapshot would make `eligible` always refuse, so none is
  taken. `HistoryEnd`, built only in `finish` and read only in the loop, gains the field `local`.
- A missing instant yields `local = None`, and for the four histories that fails the selector.
- The flush `eligible` reads is the first result after the handoff and is the one `finish` already polls: in
  `CloseUnobserved` the earlier flush poll is held by the gate and never reaches the inner adapter. No poll, call, write,
  byte, delay or timeout is added, and inner results pass through unchanged.
- The cell still fails if the flush did not return, as before.

### A4. Unchanged histories

`NotTarget`, `ArmingFails`, `RoutePending`, `RouteError`, `NoPositive`, `UnloadedDelayed` and `PeerDies` keep
`end.adapter_failed == expect.adapter_failed` and ignore `local`. The queued controls (the busy-worker queued
target in `fallback_cell`, `RoutePending`, `RouteError` and the p4 Foreign cell with its C3 proof) are not edited and
give no credit to the amended histories, nor the reverse.

### A5. `PeerDies`: considered, left untouched (proposed)

The only way found with existing controls to run its write after a confirmed reader close is to hold the worker with
an occupying control job (the `gate_job` and `plan_release` pattern of `RoutePending`) before the handoff, then
release it after the close is observed. By static reading this adds a Pool job and ledger entry, changes the worker
state the sampling and ruling depend on, and turns the target into a queued write: the coverage of `RoutePending` and
C3, not an unexpected death inside an open window. Closing the reader before the handoff is `RouteError` coverage.
Neither preserves all original coverage, so the history is untouched and keeps asserting an actual adapter failure.

Remaining risk, flagged as material: `PeerDies` closes the reader right after the handoff on the same loaded rig, so
it is exposed by construction to the same L8 outcome as the amended histories. It stops the selector whenever the OS
completes its write before the reader closes, and the chance of that in a fresh set is material, not remote. It is
the tenth of eleven histories, so it would stop the selector late. That is a legitimate result, gets no retry credit
and needs a separate owner decision, which the owner weighs before authorizing a fresh set. If Build finds an
adjustment, it must show each of: the reader dies unexpectedly after the full handoff inside the open window; no added
job, poll, write, byte, delay or privilege; the same ruling and sample validity; the same ledger; the same
actual-failure assertion; the same teardown checks. Otherwise it stops and returns to the owner.

### A6. Rejection controls

The existing eligible rejection controls of p2 (`controls_b4_pressure_probe_fails_closed`: deadline, call bound, second
write, failed write, shutdown, intervening flush, partial handoff, no result, unrelated failure) stay as they are and
are relied on, not copied or edited. p6 adds one pure table with no live I/O, before the history loop. It exercises the
same predicate the loop uses, over `local` (`None`, `Some(Completed)`, `Some(BrokenPipe)`, `Some(Other)`) and
`adapter_failed`:

- accepted, for the four histories only: `Completed` with false, `BrokenPipe` with true;
- refused: `None` with false (a missing error is not a completion), `None` with true (an unattributed failure),
  `Other` with either value, `Completed` with true, `BrokenPipe` with false;
- each unchanged history, `PeerDies` included, refused for a local-completion pairing where it expects an adapter
  failure, and accepted only by the exact `adapter_failed` equality it always had.

### A7. Coverage change and comment

For the four histories, "the adapter's own failure observed" becomes OS-dependent. This is an accepted coverage change.
Deterministic adapter-failure coverage remains in `RoutePending`, `RouteError` and the queued busy-worker cell. The
English comment above the history loop may be updated to say so; every assertion message stays verbatim.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Attributed outcomes only | `controls_b4_pressure_probe_teardown_paths` | the four histories | accepted only per A2 | accept a missing error, an `Other` kind or a late or shared result |
| Original ruling kept | same | each history | the ruling, gate tuple, peer, prefill, flush-return and Pool-record checks of the original | change or reword any of them |
| Unchanged histories | same | the seven others | exact `adapter_failed` equality | consult `local` |
| Rejection paths | same, one pure pairing table, plus the existing p2 tables | the A6 cases | each refused; two accepted pairings | live I/O, a new poll, call or byte, a copy of the p2 tables |
| No added surface | exact diff review | the Build diff | changes only in the p6 test section of `run.rs` and §8.3.1; no new `Bare` field | touch `Bare`'s fields, `fallback_cell`, `poll_line`, `Counting`, `Observed`, `Taking`, `Prefill`, production writers, shared fixtures or `eligible` |

## Contracts changed

[conformance §8.3.1](../../specs/conformance.md), only after Build is approved: one paragraph under the pipe closure
amendment. It states that this change amends p6 prospectively, for a new set only, and does not reinterpret the pipe
closure table row "p5, p6, p7, p8: unchanged" or PO-AC-5 ("p6 teardown controls unchanged"), which describe that set.
It states the attributed outcome of A2, the `PeerDies` exception and exposure, the unchanged holds, and repeats that a
local completion does not establish receipt (L8). No `docs/specs` file changes before then. The approved records stay
immutable.

## Preservation

Every approval, stop and failure result of earlier changes; the preloaded and analogous closure controls and their
holds; p1 to p5 and p7 to p9; the production writers and shared fixtures; the existing timeouts; and holds H1 through
H5, OV and the full-suite and full-regression holds. This amendment gives no pressure, retry or pass credit,
converts no earlier result and never implies M3 acceptance. A new set is allowed only on separate owner authority and
inherits no evidence, seal, comparison or review.

## Stop rules

Any need to weaken or reword an assertion, accept a second unattributed outcome, add a poll, call, write, byte, delay,
timeout, job or privilege, edit a shared fixture or the production path, change `eligible`, add a `Bare` field or edit
`fallback_cell` or `poll_line`, adjust `PeerDies` beyond A5, or reuse earlier evidence ends this change and returns to the owner.

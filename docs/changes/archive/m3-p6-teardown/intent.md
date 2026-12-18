# Intent: M3 p6 teardown, attributed local outcome
Status: draft

## Problem

The teardown selector `controls_b4_pressure_probe_teardown_paths` (p6 of the
[pipe closure](../m3-pipe-closure/spec.md) map) asserts that four in-flight abort histories end with an adapter
failure: `SampleError`, `LateObserver`, `HoldCap` and `CloseUnobserved`. In each, the target write is already
submitted to the Pool when the reader is closed. Limitation L8 says such a write may complete locally or fail, and
neither is guaranteed. The assertion therefore depends on an OS outcome, and the selector can stop on that assertion
although the typed ruling and every teardown control are correct. The maintainers of the M3 pressure controls need the
selector to accept a local completion only on direct evidence, never on a missing error.

## Outcome

For these four histories only, the selector accepts exactly one of two attributed outcomes of the already submitted
target write: its own completed write and successful flush, or its own `BrokenPipe`. Both are judged by the existing
`eligible` check at the result itself. A missing, late, shared or unrelated result still fails the selector. The
original failure ruling and every teardown and actual-failure control are unchanged.

## Affected users and systems

Test code in `crates/codemode-gateway/src/run.rs` (module `run::relay_order`) and the test-only evidence contract
in [conformance §8.3.1](../../specs/conformance.md). No product, Host, Worker, IPC or authorization contract.

## Constraints

- No assertion is weakened or removed. The ruling, gate history and teardown checks of each history stay verbatim.
- No added poll, call, write, byte, delay, timeout, privilege, dependency, selector or fixture. No product change and
  no unrelated change.
- Job submission is not proof of execution. Accepted bytes, zero error counts, dropped futures and inserted pendings
  are not evidence of a local completion (pipe closure C1).
- Queued-write controls stay exact: the busy-worker queued target (`fallback_cell`), `RoutePending`, `RouteError` and
  the p4 Foreign cell. `Bare` gets no new field and `poll_line` is not edited, so no protected control is touched.
- No new pressure or retry credit. This change converts no earlier result and replays no stopped set.
- Tracked text carries no private data, path, measurement, timestamp or result.

## Decisions

- Owner: take a separate amendment for the four in-flight abort histories, with direct evidence of a completed local
  write or of `BrokenPipe` only on a uniquely attributed, already submitted write; keep the original failure ruling
  and all teardown and actual-failure controls.
- Owner: `PeerDies` keeps its actual-failure assertion. An ordering-only adjustment may be considered only if all
  original coverage, including unexpected reader death, is preserved; otherwise the history is left untouched and the
  remaining risk is flagged.
- Proposed (design finding by static reading, for review): `PeerDies` is left untouched, see the
  [spec](spec.md) rule A5. It closes the reader right after the handoff on the same loaded rig, so it is exposed by
  construction to the same L8 outcome as the amended histories. The chance that a fresh set stops there is material,
  not remote. Such a stop is a legitimate result with no retry credit.
- Accepted coverage change: for the four histories "the adapter's own failure observed" becomes OS-dependent.
  Deterministic adapter-failure coverage remains in `RoutePending`, `RouteError` and the queued busy-worker cell.
- Allowed with it: the English comment above the history loop may be updated to say so. Assertion messages stay
  verbatim.

## Open questions

None for this scope. The `PeerDies` proposal awaits independent review. When a fresh set is authorized later, the
owner weighs the `PeerDies` exposure then; this draft decides nothing about it.

## Acceptance criteria

- Each of the four histories accepts only an attributed local completion or an attributed `BrokenPipe`, and fails on
  every other adapter outcome, including an absent error with no attributed completion.
- `PeerDies`, `RoutePending`, `RouteError`, `NotTarget`, `ArmingFails`, `NoPositive` and `UnloadedDelayed` keep
  their exact adapter expectation.
- Pure-table controls refuse each rejection path named in the [spec](spec.md).
- Earlier history rulings and every evidence control of the loop are unchanged, and no new `Bare` field exists.
- A diff review finds no change outside the p6 test section of `run.rs` and §8.3.1.

## Scope, exclusions, dependencies and permissions

- In scope, in the p6 test section of `run.rs` only: `bare_history` (a local call-start instant), the one `Bare::finish`
  parameter, the `HistoryEnd` field, the history loop predicate and its English comment, the pairing table, and the
  later §8.3.1 record.
- Not touched: the `Bare` struct and its exhaustive destructuring in `fallback_cell`, `poll_line`, `Bare::new`,
  `eligible` and the existing p2 rejection controls.
- Out of scope: the other selectors p1 to p5 and p7 to p9, the preloaded ordering and closure controls, `PeerDies`
  behaviour, any hold release, a fresh set, M3 acceptance.
- The holds H1 through H5, OV and the full-suite and full-regression holds, as the owner recorded them, stay untouched.
- Depends on the approved [pressure](../m3-pressure-observation/spec.md), [pipe closure](../m3-pipe-closure/spec.md)
  and [B-4 order](../m3-b4-order/spec.md) changes, unchanged, and on the existing `eligible` check.
- Permissions: the owner's currently authorized ordinary supervision applies to any later work, cited here by
  reference to the owner's own record. This draft restates and widens none of it and changes no earlier approval.
  Build, execution, a fresh run set and hold release each need a separate owner decision.

# Intent: M3 peer death, split claims
Status: draft

## Problem

The p6 selector asserts that `PeerDies` sees the adapter's own failure. The target write is already submitted when the
reader closes, so by L8 of the [pipe closure](../m3-pipe-closure/spec.md) it may complete locally or fail.
[m3-p6-teardown](../m3-p6-teardown/spec.md) A5 left it untouched. It bundles a deterministic claim (unexpected reader
death inside the window, with full teardown) and an OS-dependent one (the write's own failure).

## Outcome

`PeerDies` keeps the first claim whole. The second is accepted only as its own already captured, attributed `Completed`
or `BrokenPipe`, with the same tally pairing as the four histories of p6 A2.

## Affected users and systems

Test code in `run.rs` (p6 section) and the test-only [conformance §8.3.1](../../specs/conformance.md). No product code.

## Constraints

- Reuse current code: no new tooling, selector, tool, OS, adapter or I/O call, poll, write, byte, delay, timeout, job or
  control. The one existing passive `Taking::finished` check of [spec](spec.md) D2 is the only added read.
- A local completion never establishes receipt (L8). Approved documents and history stay immutable.
- Closure must be positively observed after the quit injection and before the observer's abort or release; see
  [spec](spec.md) D2.

## Decisions

- Owner: a prospective separate amendment splitting the claims; only the in-flight adapter-error requirement changes.
- Owner: the real error on execution after a verified close stays mandatory in p4 C3 and the p6 busy-worker queued
  control; no combination counts as the failure of the same write.

## Open questions

None.

## Acceptance criteria

- `PeerDies` accepts `Completed` with no adapter failure and `BrokenPipe` with one, and refuses every other pairing.
- Its ruling, gate history and teardown checks, and all other controls and holds (B4 included), are unchanged.
- A diff review finds changes only in the p6 predicate, its tables and comment, the D2 observation (`Bare::window`, its
  caller and `HistoryEnd`), and §8.3.1.

## Scope, exclusions, dependencies and permissions

Out of scope: the other ten histories, `eligible`, the `Bare` struct layout, `poll_line`, production code, hold
release, a fresh set. Only D2's test-only `Bare::window`, its caller and `HistoryEnd` plumbing may change.
Depends on the approved p6, pipe closure and B-4 order changes. Build, execution and hold release each need a separate
owner decision.

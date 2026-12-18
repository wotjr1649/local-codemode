# Spec: M3 peer death, split claims
Status: draft

## Goal

Split the two claims of `PeerDies` per the [intent](intent.md), as a prospective amendment of
[m3-p6-teardown](../m3-p6-teardown/spec.md) A4 and A5 for a new, separately authorized set only.

## Rules

- **D1 Retained.** `PeerDies` still requires unexpected reader death inside the existing window, its typed failure
  (`NoPositiveSample`), no receipt inference and every teardown check of the loop.
- **D2 Positive closure.** The test's close is its own `quit` request, and `abort_window` and `finish` request it
  again, and `abort_window` releases the gate before its close confirmation. So
  `sampled.unobserved` false, a requested quit and `peer_closed` read after `finish` or the abort are not a death
  in the window. Require a positive `Taking::finished` observation after the full handoff and the `PeerDies` quit
  injection and before the observer's abort or release. Permitted, test-only in the p6 section: that passive flag
  (already read by `Bare::vector`) checked in `Bare::window`'s close callback before its `quit` store and the gate
  release, with one flag from `bare_history` (the sole caller) saying whether the history is `PeerDies`, recorded in
  `HistoryEnd`; the `Bare` struct layout stays unchanged. No new I/O, OS API, job, polling loop, tally, tool, selector, delay or fixture change. Role, sample
  counts, the early close, the original cleanup and the actual-failure controls stay. An unobserved finish fails the
  selector, with no retry credit.
- **D3 Changed.** For `PeerDies` the `adapter_failed == expected` assertion becomes the p6 A2 predicate over its
  already captured `local` and `adapter_failed`: `Completed` with false, or `BrokenPipe` with true. A missing
  result, `Other` and any other pairing fail.
- **D4 Real error.** The error on execution after a verified close is proved only by p4 C3 and the busy-worker queued
  control, as written. They and `PeerDies` never supply each other's evidence.
- **D5 Stop and authorized edits.** Build may edit only: the `PeerDies` adapter-pairing assertion and message near
  `run.rs:19677` (now contradictory), moving `PeerDies` from the unchanged list into the amended histories (five),
  the D2 observation, their comment, and the matching `conformance` wording that says four. No other assertion is
  weakened. Any need to reword another assertion or add a poll, tool, OS, adapter or I/O call (the existing passive
  `finished` check excepted), write, byte, delay, timeout, job, control or
  privilege, or to change `eligible` or a shared fixture, returns to the owner.
- **D6 Supersession.** Prospectively, for a new set only, this supersedes the same-write error requirement of R10
  "Peer thread died" and the `PeerDies` exclusion in p6 A1, A4, A5, A6 and A7 (their four becomes five; A5 no longer
  applies; the existing A6 pairing table is extended, not copied). p4 C3 and the p6 busy-worker queued control stay
  separate and mandatory.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Attributed outcome | `controls_b4_pressure_probe_teardown_paths`, history loop and pure pairing table | `PeerDies`, the A2 pairings | two accepted, the rest refused | accept a missing error |
| Claim kept | same | `PeerDies` | D1 checks as before; the D2 positive observation, new | reword an assertion |
| Real error | same, C3 and busy-worker cells | unchanged | their own failure | count `PeerDies` as that proof |

## Contracts changed

[conformance §8.3.1](../../specs/conformance.md), only after Build is approved: the minimal edits to the teardown
amendment paragraph: the four in-flight histories become five (`PeerDies` added), "the other seven" becomes six, and the
`PeerDies` exception sentence is replaced by this split, the D2 observation and the unchanged hold and L8 statements.
No other paragraph or `docs/specs` file.

## Preservation

Approved documents, all other controls and every hold including B4. No pressure, retry or pass credit.

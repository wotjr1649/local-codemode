# Spec: M3 closed-reader order for the four held closure controls
Status: draft

## Goal

Replace, for a new and separately authorized set only, the same-write error requirement of the four held closure
controls per the [intent](intent.md). It adds to [b4-order](../m3-b4-order/spec.md) and amends no approved text.

## Rules

- **Z1 Claims.** A, an already executing write, may complete locally or fail (L8); the four selectors no longer assert
  it and imply nothing about the OS write state at closure. B, a write whose execution begins only after observed
  closure, must fail on each route with that route's own error. B is structural: the target job is queued behind a held
  worker and is not observed to start. No receipt, pressure, quota or production scheduling claim, and no pressure
  verdict (the pressure rules reject a gate-occupied Pool by design).
- **Z2 Order device (test-only, closed variants only).** Per cell revision: `Lifecycle::start` first (registered with the
  supervisor), the route published, the existing warm job finished if retained, the reader's `finished` watched, then one
  `gate_job(GATE_CAP)` observed started, then the target armed. The Pool runs only the warm job, that one gate and the one
  routed target job; no other job and no extra poll of the target's inner adapter. The adapter is the existing `Counting`
  over the production wrapper behind one passive routing wrapper: the first non-empty write poll after arming runs inside
  one `route.enter`; every other poll passes unchanged, with no inserted pending, hold or extra poll. The wrapper is wired
  through the test-only factories (`pipe_recipient`, `pipe_recipient_prefilled`, `PipedCore::new`, the H5 inline output) as an
  optional close-variant argument or a close-only construction; their default and release behavior stays as is.
- **Z2a Arming.** Routing is keyed on the arm flag and the first non-empty write poll after it, never on tally counts, so
  an earlier write (even with a nonzero pending count) is never routed. Arm only after the earlier handoffs' flushes were
  observed complete and the baseline taken: negotiation (`!due` and accepted equal to received, the observation H2
  already makes), the relay run frame (`flushed >= 1`), the legacy Host handshake answer (`flushed >= 1`); the
  non-legacy Host (H5) has no earlier Host write, so its baseline is zero. For H3 the
  same existing observation is made, in the closed variant only, before its baseline.
- **Z3 Before closure.** Positively observed: one enter; routed count equal to the whole line or frame; accepted
  raised by exactly that count; flush owed; the adapter's own pending above the settled baseline; no flush completed; no
  counted failure; the reader took nothing; the gate job started and unfinished. The cell's existing pre-close assertions
  stay. A missing fact fails the selector with its name; a partial handoff is never completed or retried.
- **Z4 Closure before release.** Tell the reader to close, then observe these facts for its type before
  `plan_release(true)`; no fact the type does not expose is asserted.
  `PipePeer` (H2, H3): finished, `end()` is `Quit`, and `received`, parsed lines and `prefix_taken` unchanged.
  `Taking` (H4, H5): finished, never released to read (`go` unset), `bytes()` empty, and no eof, read error or overflow.
  `hold_release` releases only after the reader's end is observed. Otherwise the gate ends void by its cap. A job that
  expires or is released after `PLAN_RELEASE` is void; each fails the selector. On an exit path the reader's own registered
  release may open it first, so no closure, non-receipt or error claim is made on any failure path.
- **Z5 Post-failure assertions (only those the cells already make).** After the release the job ended by its release, not
  its cap, and these run verbatim, none weakened or reworded.
  H2, H3: the call fails; the counted failure (the b4-order wait); the write reached the adapter; the peer parsed and
  received nothing; `End::Quit`; H2 also one launch. No later-work claim.
  H4: writer fate `Failed` with a counted failure; accepted unchanged after a later frame is offered; the gated reader took
  nothing; a second run refused; the failed fate kept.
  H5: session end `WriteBlocked` with a counted failure; the output released. No later-work claim.
  No error kind is added or harmonized; a local completion or an absent error still fails.
- **Z6 Teardown.** On the normal path the cell requests the Pool's teardown and asserts its record as the p6 busy-worker
  control does: workers, signaled, starts and stops equal to 1, 1, 1, 1, `unclean() == 0`, the gate job finished and not
  expired. On a body failure or panic the cell asserts nothing further: the existing supervisor registration (abandon,
  thread, record reader) folds the record into its ledger and reports it, and the first failure propagates. No new owner.
- **Z7 Timing.** STALL, the 200 ms windows, `PIPE_WAIT`, `WRITE_DEADLINE`, `GATE_CAP` and `PLAN_RELEASE` stay as they are. The
  gate starts after the last earlier flush and the release follows within `PLAN_RELEASE` of its own start. That span holds
  H2's verbatim STALL and, in H4 and H5, the recipient's 64 KiB round trip. Each writer's window outlasts the release
  (within `GATE_CAP`): synth, handoff plus `WRITE_DEADLINE`; relay, the run horizon; Host, `WRITE_DEADLINE` from the start of
  `publish`.
  A miss is a failed selector and returns to the owner; no bound is tuned.
- **Z8 Applicability (static reading; runtime unproven).**

| Cell | Reading |
|---|---|
| H2 `controls_b4_pipes_v2_synth_reader_closed` | Applicable: v2 synth cell, shared with H1; edits only in the closed branch. |
| H3 `controls_b4_pipes_synth_reader_closed_before_the_line_is_read` | Applicable: the 8 KiB line is not the `Observed` target line, so the passive wrapper is needed; edits only under `!release`. |
| H4 `controls_b4_pipes_relay_reader_closed_at_pending_flush` | Applicable if the 64 KiB frame is observed whole: `poll_hand` offers the whole frame to one write poll. |
| H5 `controls_b4_pipes_host_output_reader_closed_at_pending_flush` | Applicable if the 64 KiB line is observed whole: `publish` offers the whole line to one write poll. |

  A cell the device cannot serve within Z2 to Z7 is HOLD as written (no substitute claim).
- **Z9 Stop and authorized edits.** Build may edit only: the routing wrapper and its optional wiring in the factories above,
  the Pool setup and teardown, the Z2a, Z3, Z4 and Z6 checks, the closed-branch comments and the matching wording of §8.3.1.
  Any need to reword another assertion, add a poll, sleep, bound, selector, tool, privilege or output, to add a Pool job
  beyond Z2's warm job, one gate and one routed target, or to touch production code, `eligible`, a shared default or release
  path or H1, returns to the owner.
- **Z10 Supersession.** Prospectively, for a new set only, this supersedes the same-write in-flight error requirement and
  the "OS-outcome dependent (L8)" label of these four (b4-order O5). b4-order O1 to O4 (the wait stays), O6 and O7, p4 C3, the
  p6 busy-worker control, p9 and the pipe closure rules stay in force.

## Acceptance criteria and assertions

Checked by diff review of a future Build; execution needs its own authority.

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Order | the four selectors | the closed branch | Z2 to Z4 before the target executes | a Pool job beyond Z2, an extra target poll |
| Error kept | same | reader closed, gate released | each route's Z5 assertions, verbatim | accept a local completion or no error |
| Teardown | same | normal path | Z6 record asserted; on failure the supervisor reports it | a leaked worker or handle unreported |
| Separate claims | same | the documents | A relinquished, B asserted, p9 and C3 separate | a pressure or in-flight claim |
| Isolation | H1, release paths, factory defaults, non-held selectors | diff | no behavior change | any change to a default or release path |

## Contracts changed

[conformance §8.3.1](../../specs/conformance.md), only after Build is approved: the holds sentences that keep these four
"OS-outcome dependent (L8)" are replaced by this split and its fixed form. No other paragraph or `docs/specs` file.

## Preservation

Approved documents and results, H1, p1 to p9, the production writers, every hold including B4, and no inherited evidence
for the edited candidate. No pressure, retry, release or pass credit.

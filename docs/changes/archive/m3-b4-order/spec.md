# Spec: M3 B-4 order
Status: draft

## Goal and precedence

This draft orders two closed-reader checks so that their failure is interpretable. It amends nothing in the
[pressure](../m3-pressure-observation/spec.md) or [pipe closure](../m3-pipe-closure/spec.md) contracts. R12 B-4
and L8 are referenced, not edited. The [plan](plan.md) lists the files and gates.

## Rules

### O1. Edit sites (test code only, `crates/codemode-gateway/src/run.rs`)

1. `pipe_synth_v2_pressure_cell`, closed branch (the `else` of the release test), immediately before its tally
   snapshot that precedes the `write_failed + flush_failed` assertion. The release branch is not touched.
2. `pipe_synth_cell`, closed case only. Its `peer.lines()` read and tally snapshot follow the join and precede
   the release branch, so they are shared by both cases and by the non-held
   `controls_b4_pipes_synth_delayed_read_completes`. The one added statement is a `pipe_wait` guarded by
   `!release`, placed after the join and before both reads. If this cannot be done without altering the release
   execution path, stop and ask.

### O2. The wait

- One call of the existing `pipe_wait`, with the same predicate as the assertion it protects: the sum of
  `write_failed` and `flush_failed` on the tally is above the base taken before the call. No new helper, field,
  observer, poll, write, timeout or output. It runs after the join and before `drop(scope)` and `ds.shutdown()`.
- Then the original snapshot and every original assertion run exactly as before, with the same text. The
  predicate is not widened, a second outcome is not accepted, and nothing is added to the assertions.

### O3. What the wait can and cannot show (adopted conditions N1 and N2)

- N2. The production writer keeps polling the same flush after a close until its own end, the full handoff plus
  `WRITE_DEADLINE`; after that the adapter is dropped and nothing can appear. That window is the real bound.
  `PIPE_WAIT`, counted from the join, covers it and adds no further evidence.
- N1. If the wait fails, its message is the helper's "not observed" text. That result means no counted adapter
  error within the writer's window; it does not mean an ordering failure. The original assertion is then not
  reached in that row, and a reviewer reads the result as the actual outcome of the cell.
- The wait removes only the race. It cannot supply an error the OS did not return. Local completion, a stuck job
  and any other absence of error still fail the selector.

### O4. Fixed form only (adopted condition N3)

The two edited selectors run only in this change's fixed form. The relay and Host closure controls have no
ordering defect and would run unchanged. This is a rule about interpretation, not a release of any hold or an
authority to run.

### O5. Closure controls keep their label

The four closure controls (the two edited ones, relay and Host) are OS-outcome dependent (L8). Their assertions
are not edited here, only ordered for the two. A failure for lack of an error is a legitimate result, not a defect
to repair. No result of one group is evidence for another or for p1-p9.

### O6. Holds (unchanged)

The preloaded delayed-read selector, the two edited selectors, the relay and Host closure controls, the full
Gateway workspace test and PO-AC-6 stay held under B-4. The holds paragraph of
[conformance §8.3.1](../../specs/conformance.md) and rule C6 of the pipe closure change are not reinterpreted. A
new candidate inherits no evidence, seal, comparison, review or authority from an earlier one.

### O7. Where the change is recorded (adopted condition B1)

The ordered check and the continued hold are recorded only in this change's own spec and, after Build is approved,
in [conformance §8.3.1](../../specs/conformance.md). The approved pressure, authorization and pipe closure
records, including R12 B-4, stay unchanged. Until Build, no file under `docs/specs` changes.

## Acceptance criteria and assertions

Each criterion is checked by exact diff review of the future Build, not by an execution result. Execution evidence
needs its own authority.

| Criterion | Assertion |
| --- | --- |
| Order | Each edited cell has exactly one added `pipe_wait` before its tally snapshot, with the predicate of O2, in the closed case only. |
| Isolation (adopted condition B2) | The release execution path of each cell is unchanged in behaviour and order. In `pipe_synth_v2_pressure_cell` the added statement sits inside the closed branch; in `pipe_synth_cell` it is the one `!release`-guarded statement after the join and before both shared reads. No other byte of shared code, fixture or production writer changes. |
| Honesty | No assertion is removed, weakened or reworded; no second outcome, filter, ignore or longer timeout exists. |
| Holds | The hold list of O6 is unchanged in every document this change touches. |

## Preservation and contract impact

- Preserved: every approval, failure and stop result of the earlier changes, all shared fixtures, the production
  writers, `Counting`, `Taking`, `PipePeer`, `Prefill`, the other selectors and the existing timeouts.
- Contract impact: none on the Gateway, Host, Worker, IPC or authorization contracts. The test-only evidence
  contract gains only the ordered check of O1-O3 and the interpretation rule of O4.
- A result of the fixed form never converts an earlier result to a pass and never implies M3 acceptance.

## Stop rules

Any need to change an assertion, accept a second outcome, touch the production writers or another shared fixture,
add output, add an adapter poll or a diagnostic call, add time beyond the one existing `pipe_wait` bound, or reuse old
evidence ends this change and returns to the owner. The added wait reads only the tally and polls no adapter; in a
failing row it may lengthen the elapsed time, but only within that one existing bound.

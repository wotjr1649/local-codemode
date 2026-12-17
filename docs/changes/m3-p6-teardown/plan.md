# Plan: M3 p6 teardown, attributed local outcome
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for independent review. The current scope ends at documents.
This plan is not a command queue or an execution record, and approving the documents grants no Build or execution
authority.

## Files and order

### Now, documents only

1. Keep these three drafts together. Change no earlier change folder, approval, fixture or file under `docs/specs`.
2. Check relative links, language, whitespace and privacy, and that no other file changed because of this proposal.
3. Independent review of this exact text: rules A1 to A7, the `PeerDies` finding and exposure, and the stop rules. An
   earlier review of an earlier digest does not carry over; the corrected digest needs its own re-review.
4. Keep any approval record separate and later. Editing a bound document can invalidate an approval.

### Future gates, each separately authorized by the owner

1. **Git.** A dedicated non-default branch ending in `/m3-p6-teardown`; the dirty working tree holds other work and
   is preserved, nothing is staged by this change. Documents and their approval record are separate commits.
2. **Build.** Test code in `crates/codemode-gateway/src/run.rs` only, in the p6 section: a local optional `begun` in
   `bare_history` taken immediately before each of the two target polls of the four histories; one parameter of
   `Bare::finish` (its only caller is `bare_history`); `local` computed there with `self.base` from `Bare::new`; the
   `HistoryEnd` field (built only in `finish`, read only in the loop); the A2 predicate in the loop; the A6 pairing table;
   the updated English loop comment with assertion messages verbatim. No new `Bare` field, and no edit of
   `fallback_cell` (it destructures `Bare` exhaustively), `poll_line` or the p2 controls. Re-read the cited code first and
   grep every user of `Bare`, `poll_line` and `HistoryEnd`. Then the §8.3.1 paragraph, stating the prospective
   amendment of p6 for a new set only. Stop on any difference in the writers, `Counting`, `Observed`, `eligible` or the
   shared fixtures.
3. **Exact-diff review.** Static only: unchanged histories, unchanged assertions and messages, no added poll or call.
4. **New candidate.** Re-seal and recompare every input; nothing earlier carries over; never replay a stopped set.
5. **Execution.** Only on separate owner authority, under the owner's ordinary supervision and the approved stop rules,
   as a fresh set. The first failure stops, and no filter, ignore or removal is used.
6. **Hold release.** Separate. H1 through H5, OV and the full holds stay until then.

## Git

Base: the current feature branch; branch `<type>/m3-p6-teardown`, created only on owner request. Worktree: the
existing one; nothing is staged, committed or pushed by this draft.

## Inputs and conditions

The approved pressure, pipe closure and B-4 order records, the existing `eligible` check, and a fresh set as a
separate authority. No new crate, tool, feature or privilege.

## Commands and expected assertions

After a future Rust change, the three root and three Gateway workspace checks of [AGENTS.md](../../../AGENTS.md), each
exiting 0 and Native tests kept ignored. Fmt and clippy are static. The Gateway test command includes held selectors, so
it is not run unfiltered while the holds stand, and no test is removed, ignored or filtered to pass. The privacy hook is
never bypassed. Assertions are the criteria table of the [spec](spec.md), checked by exact diff review.

## CI

None configured; a generic green does not replace the evidence of the pressure and closure contracts. This change adds none.

## Risks

- `PeerDies` is exposed by construction to the same L8 outcome as the amended histories (it closes the reader right
  after the handoff on the same loaded rig). The chance that a fresh set stops there, as the tenth of eleven
  histories, is material, not remote. It is flagged, not fixed, earns no retry credit, and the owner weighs it before
  authorizing a set.
- A stricter true-side assertion: an adapter failure that is not an attributed `BrokenPipe` now fails. The reviewer
  checks that this is intended by A2.
- A new bounded mandatory-failure mode: a result at or after the writer deadline from the handoff now fails, where the
  old assertion counted an error up to the existing wait. The call bound never binds in this rig, so the writer deadline
  is the effective clock. By static budget the slowest history, `HoldCap`, has the smallest margin to it.
- Accepted coverage change (A7): adapter-failure observation of the four histories is OS-dependent; deterministic
  coverage stays in `RoutePending`, `RouteError` and the queued busy-worker cell.
- `Bare` is shared by other histories; the added instant must not alter their execution. Undo: revert the Build diff.
- An evidence set sealed before the edit is invalid for the edited candidate.

## Dependencies

The approved earlier changes and the owner's separate decisions for Git, Build, execution and hold release.

## Evidence links

Ignored locations by the [workspace contract](../../specs/workspace.md): `.local/`, `artifacts/m3-p6-teardown/verification.md`
and `.work/m3-p6-teardown.md`. Nothing from them is tracked.

## Decided

- Owner: the separate amendment, its scope of four histories, the attribution-only rule, and the retained ruling and
  controls (see the [intent](intent.md)).
- Owner: `PeerDies` keeps its actual failure; an ordering-only change only if all coverage survives.

## Rejected alternatives

- Accepting a missing error as a local completion: it claims what was not observed.
- Weakening the assertion to "either outcome": no attribution, and it hides a failed or foreign write.
- A new poll, probe or occupying job to order `PeerDies`: adds surface and changes its coverage (A5).
- Editing `eligible`, `Counting` or `Observed`: shared with other controls.
- A new `Bare` field for the call start: it breaks the exhaustive destructuring in the protected queued cell; a local in
  `bare_history` passed to `finish` needs no edit there.
- Copying the p2 eligible rejection cases into p6: they exist and stay relied on; p6 adds only the pairing table.
- Editing the earlier records or reusing earlier evidence: they are immutable.

Results go to the PR body or the report, never here.

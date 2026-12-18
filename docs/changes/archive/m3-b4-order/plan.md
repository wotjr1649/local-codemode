# Plan: M3 B-4 order
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for independent review. The current scope ends at documents.
This plan is not a command queue or an execution record, and approval of the documents grants no Build or
execution authority.

## Files and order

### Now, documents only

1. Keep these three drafts together. Do not change the earlier [pressure](../m3-pressure-observation/plan.md),
   [authorization](../m3-authorization/plan.md) or [pipe closure](../m3-pipe-closure/plan.md) changes, their
   approvals, failure history or fixtures, and do not touch `docs/specs`.
2. Check relative links, language, whitespace, privacy and that no existing file was changed by this proposal.
3. Obtain independent review of this exact text, including the ordering-only review that the pipe closure spec
   requires for these tests. Review confirms: two edit sites only; the wait precedes the snapshot; release paths
   unchanged; no assertion removed or weakened; the records of O7 untouched.
4. Keep the approval record separate and later. Editing a bound document, including its `Status:` line, can
   invalidate an approval.

### Future gates, each separately authorized by the owner

1. **Git.** A dedicated non-default branch. Separate, explicitly approved commits: first these documents, then
   only their approval record. Nothing is staged or committed by this document change.
2. **Build.** Exactly the two edits of O1, after re-reading the cited code. Stop on any difference in the
   writers, `Counting`, the cell structure or the shared fixtures. No new privilege, product change, timeout
   increase, I/O, poll or write. Only after Build is approved, record the ordered check and the continued hold in
   [conformance §8.3.1](../../specs/conformance.md) (O7); no `docs/specs` change before that.
3. **Exact-diff review.** Unchanged branches, the delayed-read path, shared fixture bytes, message texts and the
   wait placement before `drop(scope)` and shutdown. Static checks only; any later execution is separate.
4. **New candidate.** Re-seal and recompare every input after the edit. No earlier seal, comparison, review,
   receipt or result carries over; establish the new baseline before any use and never replay a stopped set.
5. **Execution.** Only on separate owner authority, with the approved isolation, no-transmission and stop rules.
   The two edited selectors run only in fixed form (O4); the first failure stops; no filter, ignore or removal;
   no p1-p9 result substituted.
6. **Hold release.** A separate decision after the above and after the B-2 condition of the pressure contract.
   The full Gateway suite and PO-AC-6 stay held until then.

## Conditions, commands and assertions

After any future Rust change, both workspaces owe the checks of [AGENTS.md](../../../AGENTS.md), each exiting 0,
with Native tests kept ignored. Static checks run no test body; test runs follow the execution gate above.

- Root workspace: `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`,
  `cargo test --locked --workspace --no-fail-fast`. The root workspace excludes the Gateway crate, so it does not
  include the held selectors; its checks stay required and unchanged.
- Gateway workspace (own lock and target, see the [workspace contract](../../specs/workspace.md)): the same three
  with `--manifest-path crates/codemode-gateway/Cargo.toml`, `--target x86_64-pc-windows-msvc` and
  `--target-dir target/gateway`. Its test command includes the held selectors, so it is not run unfiltered while
  the hold stands, and no selector is removed, ignored or filtered to make a suite pass.
- The pre-commit privacy hook is never bypassed.
- Assertions: the criteria table of the [spec](spec.md), checked by exact diff review.

## CI

CI is not configured, and a generic CI green does not replace the evidence of the pressure and closure contracts.
This change adds no CI.

## Risks

- The two edited cells still fail when the OS returns no error (L8). That is a legitimate result and not a defect.
- A wait failure message is easy to misread as an ordering defect; O3 fixes the reading.
- The shared reads in `pipe_synth_cell` make an unguarded edit change the release path; O1 requires the guard
  and a stop if it cannot be kept.
- An evidence set sealed before the edit becomes invalid for the edited candidate; O6 and the gate order forbid
  reuse.

## Dependencies

The approved pressure and pipe closure changes, the B-2 evidence condition for any dependent execution, and the
existing `pipe_wait` helper. No new crate, tool, feature or privilege.

## Evidence locations

Raw evidence, reviewed redacted summaries and progress notes stay in the ignored locations defined by the
[workspace contract](../../specs/workspace.md), outside tracked files. Tracked text carries no machine-specific
measurement, private name or path. Completion of this plan or of a static review is never recorded as a gate pass.

## Decisions and rejected alternatives

- Chosen: a single existing `pipe_wait`, closed branch only (D1), with assertions verbatim (D2). Reason: it removes
  the race without adding evidence surface or a claim.
- Rejected: a two-outcome assertion (new claim, own change); a longer timeout, a new bound, an added adapter poll or an extra diagnostic call (the one existing `pipe_wait` bound may add elapsed time in a failing row, and nothing beyond it); a
  wait in the release branch or for all branches (alters the preloaded paths); editing the relay or Host controls
  (no ordering defect); amending the approved pressure or pipe closure records (immutable; this change carries the
  amendment); filtering or ignoring a held test (forbidden by R12 B-4); reusing earlier evidence for the edited
  candidate (forbidden).

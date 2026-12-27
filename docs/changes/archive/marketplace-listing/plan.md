# Plan: List the plugin in the owner's marketplace
Status: draft

## Goal

Land the pinned-`release.json` release flow before the next release, and list that release in wotjr1649/marketplace only after the pass rule of next-measurement is met and the owner has accepted the result ([spec](spec.md)).

## Files and order

PR 1, after design approval and before the version commit A of the next release (spec R1, R6.2):

1. `.github/workflows/release.yml`: the `candidate` job's pin step and output `pinned`; the publish job's condition; the header comment (R1.4).
2. The pin step's fixture test (R1.4): its comparing lines, run unchanged in bash against the three fixtures; the outputs go into the PR before it merges.
3. `docs/specs/decisions.md`: the new decision amending D-18 (1), at the next free number at merge.
4. `docs/specs/workspace.md` §1: the release paragraph (R1).
5. `docs/specs/conformance.md` §10: the two-run rule and its evidence.

The next release (its own release change, not this folder): run 1, the pin PR B right after it, run 2 from B waiting at `release`, the tests on the shared bytes, the owner's checks, publication (R1.1 to R1.7, R6.3).

After the gate of R6.5 only:

6. wotjr1649/marketplace, on a branch: both catalogs and its README (R3); before-checks; push, PR and merge, each on the owner's approval; after-checks.
7. Closing PR here: delete `.claude-plugin/marketplace.json` (R2); `docs/specs/product.md` §5 rows 63 and 64 (R4); `crates/codemode-gateway/tests/plugins.rs` (delete `marketplace_lists_the_one_plugin`, drop the push in `no_drive_path_or_user_name`, module comment); README.md and README.ko.md (R5); `docs/specs/workspace.md` §1 (layout line, listing sentence); `docs/specs/decisions.md` (the listing decision, at the next free number at merge); archive this folder.

## Git

Base `origin/main` (f47a8ba); branch `feat/marketplace-listing`; worktree `.local/wt-listing`. Planned merge order: short-tool-text, lighter-start, then PR 1, all before the version commit A; PR 1 is rebased on `main` before it opens and needs nothing from the other two. PR 1 from this branch; the closing PR from a later branch off `main`. In wotjr1649/marketplace, one branch per listing change, pushed only on the owner's approval. No commit, stage or push without the owner.

## Inputs and conditions

- PR 1: none beyond the files above.
- The next release: both workspace versions V on A; run 1's `SHA256SUMS`; `git diff --name-only A B` and `A <run 2's commit>`; run 2's `pinned` line; the release tests' verdicts on the shared bytes.
- Listing: the published release V, its tag's peeled commit, its `SHA256SUMS`; the result of next-measurement, accepted by the owner; a catalog checkout and disposable Host homes under `.local/listing/`; the Claude Code and Codex versions recorded with the checks.

## Commands and expected assertions

- Every doc change: `git diff --check` exit 0; `pwsh -NoProfile -File scripts/privacy-check.ps1` exit 0.
- PR 1: the release.yml diff limited to R1.4 (`git diff --stat` and review); the fixture test prints `true`, `false`, `false` for the three fixtures; no Rust change, so no Cargo command.
- Next release: run 1's summary shows "release.json pins this candidate: no" and the publish job skipped; `git diff --name-only A B` prints only `plugins/local-codemode/release.json`; run 2 shows "yes" and waits at `release`. Before the approval: `git diff --name-only A <run 2's commit>` prints only `plugins/local-codemode/release.json`, run 2's `SHA256SUMS` equals run 1's (`cmp`), and every release test on the shared bytes passed.
- Listing, before: `claude plugin validate .claude-plugin/marketplace.json` exit 0; `claude plugin validate <tag checkout>/plugins/local-codemode` no error; the two catalogs' local-codemode fields equal (node); `git ls-remote` peeled tag equals `<sha>`, and at it both manifests and `release.json` name `<V>` with the published hashes.
- Listing, after: the remote install and update commands of R3 exit 0 in both disposable homes; files equal the tag tree; `codex plugin list` shows installed and enabled.
- Listing, owner-run after-check 4 on the owner's PC: remove the old id (plugin and marketplace) first, then install the new one; one local-codemode per Host; `doctor` version equals `expected_version`; one `run_code` call passes.
- Closing PR: the three Gateway workspace commands of AGENTS.md exit 0 (`plugins.rs` changes).
- Long or spawning commands (Host CLIs, Cargo) through `tether --timeout`.

## CI

None added. `release.yml` stays `workflow_dispatch` only and is first exercised by the next release's two runs; an optional branch run of PR 1's branch (ends before the publish job) needs the owner's approval. The required checks stay the local commands of AGENTS.md.

## Risks

- Run 2 does not reproduce run 1 (for example a runner image update between the runs): `pinned` false, no publication; B and run 2 follow run 1 directly, so the gap is minutes, not the days of testing; undo by reverting B and starting a new run 1.
- Run 2's wait at `release` may end before the tests do: a new run 2 from the same B builds the same bytes and is checked again (R1.5).
- From B to publication an install or update from `main` fails its download; B is reverted as soon as a test fails.
- The pin step reads the file through the API at `$GITHUB_SHA`; a read failure gives `false` and blocks publication, never the reverse.
- Disposable homes: if `CLAUDE_CONFIG_DIR` or `CODEX_HOME` does not isolate a check, the check stops before any install. No session is started in them except the owner-run steps, because the hook acts on the real install.
- Public catalog: an entry pushed may be cached or indexed after a revert; each push is owner-approved; rollback per R3.
- Not undoable: a published release and its tag (immutable), attestations, and catalog commits already fetched by users.

## Dependencies

The owner's approval of these documents; the next version's release change (run 1, pin PR, run 2); the change next-measurement, its pass rule and the owner's acceptance; owner approvals for every merge, release step, marketplace write and owner-run Host step.

## Evidence links

`artifacts/marketplace-listing/verification.md`; `.local/listing/` (catalog checkout, disposable homes, file hash lists).

## Decided

Owner, 2026-12-24 (chat): the listing in wotjr1649/marketplace in membaton's way ends this round; it comes last, after the next version's measurement (next-measurement) shows the effect; each write to that repository needs the owner's approval. Owner, 2026-12-24 (selection UI): the two-run order with the pin commit (spec R1); the own marketplace file is deleted after the listing is verified, with no move guide, since the owner is its only user (spec R2). Earlier: D-18 (the release flow), D-27 (the plugin entry per Host), D-28 (v0.5.0), product §5 (the v0.2.0 row "revisited before any marketplace listing").

## Rejected alternatives

- Way b, a second tag on the closing commit: the release tag would install the previous release (owner's choice of R1).
- membaton's exact release, which publishes the files built from commit A under a tag on the `release.json` commit B without a rebuild: D-18 publishes only what the run built and tested, and the attestation would name B as the source of bytes built from A.
- A test that the real `release.json` version equals the plugin version: false on every version commit A by design; the workflow's `pinned` check guards the tag instead.
- Keeping the own marketplace file beside the listing, or a move guide for its users: the owner is its only user (owner's choice of R2).
- Listing before the measurement: against the owner's order.
- The tests on run 1's bytes before B (the earlier order): a runner image change during the days of testing would make run 2 differ and void the tests.

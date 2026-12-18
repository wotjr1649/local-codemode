# Plan: M4 Learn live root
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for review and, after separate approvals, build the root fix and define the procedure of the new single live run as differences from the archived [plan](../archive/m4-learn-first-contact/plan.md). This draft ends at documents; approval grants no Build, commit, push or live call.

## Files and order

1. These three drafts (and, under Q1 = 2, the §13.10 sentence); link, language and privacy check; independent review; the owner approves the design.
2. On Build authority, in this order, all in `crates/codemode-gateway/tests/learn_live.rs`:
   1. Add the four include lines of spec LR1, and the shared builder (LR1).
   2. Add `learn_root_passes_doctor` (LR2); run it alone first.
   3. Move `learn_first_contact` onto the builder, remove the `test-roots` path and the exists check, add the `uncertain` raise and lower (LR3). The driver is not run.
   4. The three Gateway commands.
   5. Independent review of the diff and of the driver against the archived F2 list as amended by LR3; the owner approves the driver's new SHA-256.
3. Local commit on the owner's request only.
4. The live run is a later, separate authority; its procedure is *Run procedure* below.

Files: `crates/codemode-gateway/tests/learn_live.rs` (edited); under Q1 = 2 also `docs/specs/gateway.md` (one sentence, step 1). Nothing else: no `src/`, no `tests/support/`, no vector, no lock.

## Git

Base `16d91e8` (the closed first-contact change, PR #13); branch `fix/m4-learn-live-root`, documents only, nothing staged. Commit and push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Build and test use fixed synthetic inputs and run with `CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0` and `GIT_OPTIONAL_LOCKS=0` in the command process only. No network is used before the live run.
- The normal test and the driver start only the built Gateway copy inside a `PrivateRoot`; the normal test runs `doctor` only.
- The driver is never run before the live authority exists, and never without the marker file.

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). The three Gateway commands of [AGENTS.md](../../../AGENTS.md): exit 0, every `test result` line 0 failed, ignored count = base, normal count = base + 1.

- LR2: `cargo test --locked @gw --test learn_live -- learn_root_passes_doctor --exact` passes.
- LR1, LR3: `git diff <base> -- crates/codemode-gateway/src crates/codemode-gateway/tests/support crates/codemode-gateway/tests/vectors` empty; a search of `tests/learn_live.rs` for `test-roots`, `tools/call`, `Launch`, `env::var`.
- The test list shows `learn_first_contact` as ignored.

## Run procedure (only after the live authority exists)

Archived [Run procedure](../archive/m4-learn-first-contact/plan.md#run-procedure-only-after-the-live-authority-exists) steps 1 to 8 with these differences; no other step changes (spec LR4, LR5):

- Step 1: the new authority (LR5) and the six F4 records are in place for this run, the driver approval being the changed driver's new SHA-256.
- Step 2: unchanged; "the executable" is the cargo-built `codemode-gateway.exe` (the `CARGO_BIN_EXE` file), and the three commands' results now include `learn_root_passes_doctor`.
- Step 4: the single run captures stdout and stderr of the whole command to a file under `.local/`.
- Step 6: the Record content and the reply line are taken from that captured output; there is no Record file to copy.
- Step 7 (replaced): compute the built executable's SHA-256 again; it must equal step 2, else INCONCLUSIVE. Remove the marker. Search the captured output for the three `PrivateRoot` leftover lines (spec LR4); handle a leftover folder as in LR4. Run `tether --list` and a process check; report leftovers of this task, never stop foreign entries.

## Risks

- A live request cannot be recalled; the service sees what archived F6 lists.
- `doctor` and the in-process load prove the start conditions, but not three things: the runtime build, the Record publish under the private root (covered by the lifecycle tests for the same fixture, not by this one) and the network path. Another refusal before the `initialize` reply would still show only as exit 2 with stderr discarded: INCONCLUSIVE with zero traffic, and the next change would capture stderr.
- Hash identity rests on the built file being unchanged between steps 2 and 7 and on the driver's byte copy of it; the copy itself is never hashed.
- If the process dies abnormally, a `PrivateRoot` folder can remain in the per-user local directory; LR4 handles it by hand.
- `PrivateRoot` needs a private per-user local directory chain. On a PC where that proof fails, the normal test fails before any traffic (fail-closed).
- A normal-test root preserved by an unobserved `doctor` child (`codemode-fixture-<pid>-learn-doctor`) holds the Learn settings and an executable copy until removed by hand; it is never served by this change.
- `tests/relay_exe.rs` keeps the same latent placement defect until the regate (owner decision); this change does not touch it.
- Undo: revert the Build diff. No irreversible effect exists before the live run.

## Dependencies

Owner decisions: design approval, Build, the changed driver's SHA-256, the new live authority, commit and push. Entry condition: the branch is on top of the closed first-contact change (PR #13).

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/m4-learn-live-root/verification.md`, progress in `.work/m4-learn-live-root.md`, raw material in `.local/`. Not opened or created by this draft.

## Open owner questions

**Q1** (single choice). May the ordinary suite write the fixed Learn settings, beside a copy of the built Gateway, into its private fixture root and run only `doctor` on it, before any live authority?
1. **Yes, by reading (recommended):** §13.10's "trusted settings path" is the repository's `.local/config/gateway.json`; archived F3's sentence is amended in this change only; no contract text changes; LR2 as written.
2. **Yes, and say it in the contract:** as 1, plus this sentence appended to the second bullet of gateway §13.10: "A test fixture root that the ordinary suite starts only as `doctor` is not the trusted settings path."; "Contracts changed" lists it.
3. **No:** §13.10 and F3 stay literal; LR2 is dropped and `doctor` runs inside the ignored driver before `serve`, behind the marker, so the ordinary suite no longer proves the start (the rejected alternative becomes the design); LR2, its acceptance rows and the plan's Decided and Rejected alternatives are revised and reviewed again before design approval.

The archived Q1 (B) and Q2 (BLOCKED when the Release core is missing) stand.

## Decided

Owner (2026-12-18): the task quoted in the intent. Proposed here and approved with the design (the owner can overturn any at approval): the builder and the normal test live in the driver's own file, so the one reviewed and hashed file defines the root that the ordinary suite proves; `bounded::run` is reused for `doctor`; the in-process `learn()` assertion; no stderr capture; identity by two hashes of the built file instead of a hash of the vanishing copy.

## Rejected alternatives

- A support file plus a second test file for the shared builder: two more files to review and the driver's hash would no longer cover the root it runs on.
- Hashing the executable copy inside the test: needs a SHA-256 implementation (the existing ones are private to other test files) or a dependency, for a copy that is a byte copy of a file already hashed twice.
- Keeping the root under `target/gateway/test-roots/` and relaxing or bypassing the settings-origin check: weakens a product guard; forbidden.
- Capturing stderr now: no precondition requires it (spec LR5).
- Running `doctor` inside the live driver before the contact: the normal test already proves the same bytes on the same build, with no marker (unless Q1 = 3).
- Fixing `tests/relay_exe.rs` here: deferred to the regate by the owner.

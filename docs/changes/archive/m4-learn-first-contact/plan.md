# Plan: M4 Learn first contact
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for review and, after separate approvals, build the vector fix and the reviewed driver and define the exact first-contact procedure. This draft ends at documents; approval grants no Build, commit, push or live call.

## Files and order

1. These three drafts; link, language and privacy check; independent review; the owner answers Q1 and Q2 and approves the design.
2. On Build authority, in this order:
   1. Vectors (F7): the byte-minimal edit of the seven files. `learn_vectors_are_the_approved_set` then fails on exactly those seven hashes (the expected before-state). Compute the seven new SHA-256 values and show them to the owner; **Build waits for re-approval**, then edits the seven `APPROVED` entries and runs that check, the whole `learn` suite and the `remote.rs` unit tests (all pass with unchanged assertions).
   2. Driver (F2, F3): `crates/codemode-gateway/tests/learn_live.rs`, derived from `Gw` and `test_root` of tests/relay_exe.rs:35-115 and 123-152 without the core and synth parts (about 110 lines). Clippy clean; the test is listed as ignored; it is not run.
   3. Documents (F8): the conformance L-13 row.
   4. The three Gateway commands.
   5. Independent review of the whole diff and of the driver against the F2 list; the owner approves the driver's SHA-256.
3. Local commit on the owner's request only.
4. The live run is a later, separate authority; its procedure is *Run procedure* below.

Files: `crates/codemode-gateway/tests/learn_live.rs` (new), `tests/support/learn_fake.rs` (seven hash lines), the seven vector files under `tests/vectors/learn/`, conformance.md (L-13). No file of `src/`, the core crates, `synth` or the root workspace.

## Git

Base `5fc9f40` (main with PRs #9 to #12); design branch `design/m4-learn-first-contact`, documents only, nothing staged. The Build branch is created from the approved design commit and named by the owner. Commit and push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Build and test use fixed synthetic inputs and run with `CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0` and `GIT_OPTIONAL_LOCKS=0` in the command process only. No network is used before the live run.
- No `learn` settings file exists at the repository's trusted path at any time; the only one is the driver's, inside its isolated test root during the authorized run (F3).
- The driver is never run before the live authority exists, and never without the marker file (F2).

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). The three Gateway commands of [AGENTS.md](../../../AGENTS.md) (fmt check, clippy, test): exit 0, every `test result` line 0 failed, ignored count = base + 1.

- F7: `cargo test --locked @gw --test learn -- learn_vectors_are_the_approved_set --exact` (fails after the edit and before `APPROVED`, passes after re-approval); then `--test learn` as a whole and `--lib remote::`. Structure check of each of the seven files by parsing and by comparing with the base after removing the two members.
- F1, F2: `git diff <base> -- crates/codemode-gateway/src` empty; a search of `tests/learn_live.rs` for `tools/call`, `Launch`, `env::var`.
- Regression: both locks, core inputs and the other 41 vector files compare unchanged against the base (the root workspace commands are not required; no root input changes).

## Run procedure (only after the live authority exists)

1. Check that F4 items 1, 4, 5 (the authority, without the marker) and 6 are recorded; any gap ends the procedure as BLOCKED.
2. F4 item 3: the executable comes from the three green commands on the exact commit; record `git rev-parse HEAD` and the SHA-256 of the executable and of the driver.
3. F4 item 2: run C-08; the result is recorded, not interpreted beyond supported or not. Any F4 item that is not PASS ends the procedure as BLOCKED.
4. The owner (or the agent on the owner's explicit live authorization) places the marker file; then one run: `tether --timeout 120 -- cargo test --locked @gw --test learn_live -- --ignored --exact learn_first_contact --nocapture` with `CARGO_NET_OFFLINE=true`, its output captured to a file under `.local/`. The test starts the Gateway, which is the only network user.
5. Read the printed lines and give the verdict of F5. No second run, whatever the verdict.
6. Copy the Record file and the reply line into `.local/`; write the redacted summary (F6).
7. Record the SHA-256 of the executable copy in the test root (it must equal the one built at step 2, else the run is INCONCLUSIVE), then remove the marker and the one test-root folder (F3); run `tether --list` and a process check; report leftovers of this task, never stop foreign entries.
8. After a timeout or stop at any point: verify that the tree exited and what was sent; do not rerun.

## Risks

- A live request cannot be recalled; the service sees what F6 lists.
- Under B the page count of `tools/list` is not independently observable and the Gateway's caps are not independent evidence; the independent bound is the `tether` timeout and the owner's stop.
- A `ServerUnavailable` or `Timeout` does not separate a TLS, certificate or network failure from an HTTP-level refusal by the server (closed categories, §13.9); only the Record's downstream revision shows whether the discover leg succeeded. A repeat is a new owner decision.
- The marker is the only mechanical guard against an accidental `--ignored` run of the driver; it is removed after the run.
- Changed vectors must stay byte-minimal; a stray byte changes a hash and the approved-set check panics the whole suite, so the order of step 2.1 matters.
- C-08 needs the Release core; if it is missing the run is BLOCKED (Q2), not worked around.
- Undo: revert the Build diff. No irreversible effect exists before the live run.

## Dependencies

Owner decisions: Q1, Q2, design approval, Build, the seven re-approved hashes, the driver's SHA-256, the live authority, commit and push. Entry condition: main at `5fc9f40` (PRs #9 to #12 merged).

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/m4-learn-first-contact/verification.md`, progress in `.work/m4-learn-first-contact.md`, raw material in `.local/`. Not opened or created by this draft.

## Open owner questions

**Q1 Execution path of the first contact** (single choice):
1. **B, recommended: no product change.** The existing path sends `server/discover` then `tools/list`; the owner resets the limit to that. Size: one test file of about 110 lines, seven vector edits, seven hash lines, one contract sentence; production diff 0. Review: the driver and the vector diff. Risk: one more metadata request of the closed set, and a possible further page that cannot be counted from outside (bounded by 32 sends and five seconds).
2. **A: a minimal production command that sends exactly one `server/discover` and stops.** Size: `Command` variant and parsing in start.rs (about 15 lines), a `discover` function in main.rs (about 45), a small public method on `RequestScope` in downstream.rs (about 10), a fake-connector test that the log holds one `server/discover` and nothing else (about 80), edits to gateway §13.6 and §13.10, the L12 sentence ("a command name never selects the connector; only the verified registration does") and a conformance row; the isolated-root placement still needs fixed code of about 40 lines. Review: new production code that dials the network without a Host, beside `doctor`, which never connects (§13.6), and a changed reading of L12 and of the closed command set (start.rs:90-107). Risk: new permanent product surface for a one-time step; deleting it later is another change. Gain: one POST by construction (remote.rs:208-214), no pagination residual.

**Q2 If the Native recheck (C-08) cannot be completed** (Release core missing or `UnsupportedHost`):
1. **BLOCKED until the owner provides a supported state, recommended.** Literal reading of §13.10 and E-02.
2. The owner waives the recheck for this run, because an H run starts no Worker. This is a deviation that needs a recorded owner decision and an edit of §13.10.

## Decided

Owner (2026-12-18): the task quoted in the intent. Proposed here and approved with the design: one grant (`learn-search`); an isolated test root with `record` true instead of the repository's settings path; the marker file; the three-way verdict; evidence only in ignored places; the vector edit key order and values.

## If the owner chooses A

Spec rules F1 to F3 are replaced by the command's rules; F4 to F8 stay with these changes: the driver of F2 becomes a smaller fixed placement-and-launch step that spawns `codemode-gateway.exe discover --profile h` (the name is the owner's), F5's PASS reads the printed negotiated revision instead of the Record, F6's service view is one POST, and the Contracts changed list gains gateway §13.6 and §13.10, conformance L-12/L-13 and its new row. Re-draft before approval.

## Rejected alternatives

- A Host (Claude Code or Codex) launched with a Learn profile: changes Host configuration and is out of scope.
- Placing the settings file at the repository's own trusted path: every Host profile that points at the repository's executable would load a Learn file, and a v2 file holds one downstream.
- A flag, environment variable or test helper that selects the production connector: forbidden by L12.
- A driver that races EOF or a Host cancel against the second send to stop at one discover: nondeterministic, and a cancel after send start is `outcome_unknown`, not a clean limit.
- All four grants: a larger effective set, a larger catalog-mismatch surface and call authority the contact does not need.
- `doctor` as the probe: it never connects (§13.6).
- An external packet observer to count requests: needs privileges or drivers outside this change.

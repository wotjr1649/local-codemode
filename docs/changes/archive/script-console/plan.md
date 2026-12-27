# Plan: Console output and calls in one run
Status: draft

## Goal

Make spec S1 and the owner's S3 text with their tests, fixture, vectors and contract texts for v0.6.2, screen the candidate with models before the full conformance, and hand the release and next-measurement their changes.

## Files and order

1. `crates/codemode-worker/src/js.rs`: in `install`, the `console` object, its five methods one native function; formatting in the engine (`json_stringify`; a string as it is; an `Error` by `String`); each line's length read in the engine before it is copied out (as `tree` does), a line over the room refused through `env.refuse(oversize(..))` so the run ends uncaught; the kept text in `Script` (a new `console` field) and its bytes added to `Script::bytes`, which `call` already checks; the copy rule (`drop_copies` and `is_copy` written for the protocol's `Json`) on each JSON text that fits; in `output`, the text taken before the completion value is serialized (later lines dropped) and, when non-empty, put first in `Output.content` as one text block, for a `tools.result` object too. Tests in the file: AC1 to AC3 (spec), and the J5 test `generated::global_names_are_the_standard_set_plus_tools` renamed `..._plus_tools_and_console`, its allow-list gaining `console`.
2. `crates/codemode-cli/tests/fixtures/run-code/surface.js`: `"console"` leaves `names` (24 to 23); its comment stays.
3. Option A (owner, 2026-12-25; B and C rejected): the description in `crates/codemode-gateway/src/tools.rs` `g_tools()` and `run_code_description_is_the_spec_text`; vectors `2025-11-25/g-discovery.json`, `2025-11-25/g-no-servers.json` and `2026-07-28/g-list-downstream-error.json`, each new hash approved by the owner and recorded in `tests/vectors/README.md`. No other Gateway code: `run.rs` `completed` already takes any non-empty content as the explicit form.
4. Contract texts (spec, Contracts changed), README and README.ko.

## Commands and expected assertions

Through `tether --timeout 1800 --`, each must exit 0 (AGENTS.md): the three root workspace commands (the Worker changed), the three Gateway workspace commands (with step 3), then `git diff --check` and `scripts/privacy-check.ps1`. fmt prints nothing, clippy ends with "Finished" and no warning, every "test result" shows "0 failed", the Native conformance tests stay ignored, and the `js::edge` filter selects 5 or more tests (C-20).

## Model screen before the full conformance

Its own owner approval (the runs, the token cap, the Codex measurement home). It runs no Host code mode, so the measurement exception of AGENTS.md is not used: model-generated code runs only in the Worker through `run_code`.

- **Why.** fewer-retries' check passed while 2 of its 6 Codex direct runs lost a request to `console`: it counted only the two causes it fixed. This screen counts every failed `run_code` result, whatever its cause, and every split run.
- **When and bytes.** After the release workflow's run 1 for v0.6.2 ([D-31](../../../specs/decisions.md#d-31)) and before the table of [conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes), on the candidate artifact, whose hashes equal its `SHA256SUMS`. A FAIL costs a new candidate, not a conformance.
- **Where.** A root prepared as next-measurement's plan prepares one (hashes, core `doctor` `Ready`, smoke PASS; the PC's support conditions rechecked and the synthetic smoke Worker first). `s1` to `s8` as perf-effect-proof S5 (`sK` with `--shift K-1`), `s8` without `--held-out`, so that no run sees the held-out tools before the measurement's new tasks. Each Host in next-measurement S6's G configuration (Codex: the direct catalog and the plugin entry with `omit_tools_from` `["deferred"]`; Claude Code: the G arm file, `run_code` loaded first), with the pilot's Host versions, models and efforts, recorded. The real install and state are neither read nor written.
- **Runner.** The fewer-retries check runner (`.local/fewer-retries-check/tools`), reviewed again, with these tasks, Claude Code in the G configuration instead of the plugin route, and the counts below; its self-test covers each count.
- **Tasks**, new: no recorded run, no held-out tool; answers from perf-effect-proof S5's formulas (`amount = (id*37 + shift) % 97 + 1`, `category = ["a","b","c","d"][(id*3) % 4]`), checked on 2026-12-25; none is an answer of T1, T3, T7, H1 to H4, N1, the automatic-use test or fewer-retries' check; no other server (for K1), category, server or page set (for K2) or set of first records on any server (for K3) gives the same answer.
  - K1 (one call): `On the MCP server s6, the fixed records have an id, a category and an amount. What is the amount of the record with id 117 on page 3? Reply with only the number.` Correct: a `dataset` call on s6 with `page` 3, and 67.
  - K2 (four calls): `On the MCP server s7, what is the total amount of the category d records on all four pages of its fixed records? Reply with only the integer.` Correct: `dataset` calls on s7 for pages 1 to 4, and 2304.
  - K3 (three calls in a stated order): `On the MCP server s5, read page 4 of its fixed records, then page 2, then page 1, and reply with only the sum of the amounts of the first record of each of those pages.` Correct: `dataset` calls on s5 for pages 4, 2 and 1 in that call order (the order of their `call_id`s in the runs' ledgers; awaited one by one or made together alike, since calls are sent in call order), and 154 (63 + 49 + 42). Another order is a wrong run.
- **Cells and runs.** Codex 24 runs (8 of each task), Claude Code 12 (4 of each), each Host's order seeded and recorded; the Hosts may run side by side as next-measurement S7 allows. Stops: 900 s and 40 requests a run; a NOT_RUN, a deviation, or a run that takes the total over 1.2 million tokens stops the batch. Expected about 0.7 million: Codex about 17k, 27k and 24k a run of K1, K2 and K3 (as the pilot's T1, T3 and H2 runs), Claude Code about 13k.
- **Counted per run.** Correct: the answer, the named calls and a `run_code` call. Lost: at least one `run_code` result with `isError` true and a `codemode.error`, of any code and cause, read in the result the model received (the transcript). Split (K2 and K3): the task's `dataset` calls made in two or more `run_code` calls.
- **Pass rule, fixed before the first run.** PASS when every run is correct, at most 2 of 24 Codex runs and 1 of 12 Claude Code runs are lost, and at most 4 of 16 Codex runs and 2 of 8 Claude Code runs are split (S3 option A). Otherwise FAIL: no conformance on this candidate; the owner decides the next step. A batch stopped by a cap, a NOT_RUN or a deviation is no PASS.
- **What it can see.** With a true rate of lost runs of 43% (the pilot's 6 of 14) the Codex count passes with a probability below 0.001, with 20% 0.12, 10% 0.56, 5% 0.88, 2% 0.99; Claude Code's at 43% 0.01, 10% 0.66, 5% 0.88. Split runs pass at 50% with 0.04, 30% 0.45, 20% 0.80, 10% 0.98. A candidate with 5% lost and 10% split runs in each Host passes with about 0.74, one with 2% and 5% with 0.96. These take every run as correct (the recorded G runs of both Hosts have no wrong answer); a wrong run fails the screen on its own.
- **What it cannot see** (risks carried to the measurement, not screened): writes made together where their order matters (S3), since no synthetic tool outside the held-out set keeps state and the held-out tools stay unseen until the measurement; a one-call task whose server is not named (the new H1), since K1 to K3 name theirs; a search and a call put in one run without the input seen, beyond what K1 to K3 provoke; scripts large enough to meet the other run limits (S3); lost requests rarer than about 5% a run, which H1 needs (intent, chance). A PASS proves no rate.
- **Reported, no verdict.** Requests and total tokens per run; the runs that used `console` and whether their reply showed its text; failed results by code, with their reason redacted; split runs; the first script's form.
- **Records** in ignored `.local/script-console-screen/`; a redacted summary in `artifacts/script-console/verification.md`; no raw report printed whole.

## Release evidence (what differs from v0.6.1)

The release change decides; v0.6.1's rules apply as written ([D-34](../../../specs/decisions.md#d-34) (2), [D-33](../../../specs/decisions.md#d-33) (5)). What differs: the Worker's source changes (`js.rs`), so the C-12 and C-20 Worker tests and the relay rows (G) run on new code, whose fixtures do not log, so their expected results hold; `surface.js` changes, and C-17 stays NOT_RUN and listed as in v0.6.0 and v0.6.1; with A, three vector hashes, each approved by the owner, and the Host smoke reads the definition's real tokens (D-34 (6)). `js.rs`, `surface.js` and the Gateway are no input of the owner-run steps ([D-20](../../../specs/decisions.md#d-20) (1), [D-23](../../../specs/decisions.md#d-23) (1)), so those reuse v0.6.0's evidence as v0.6.1 did, unless the Rust version or a Windows feature update changed. The screen is no conformance row and stands for none.

## next-measurement (a later amendment, named only)

By its S2 the v0.6.1 pilot's results were read before this change, so its release becomes v0.6.2 and H1 to H4 are written anew after this change's screen passed, on the final texts, under its fixed conditions (the new H1 names neither server nor tool, and the words that say what the tool does are in the tool's description). The amendment also brings the chance table (intent) and the preconditions up to date; it gets its own approval, and applying it voids next-measurement's approval until the owner approves again. It is not drafted here.

## Git

Branch `feat/script-console` from `origin/main` (19baed6) in `.local/wt-console`. No commit, push or PR without the owner's request; the pre-commit privacy hook is never bypassed.

## Risks

- Console text is script-controlled, like `tools.result` content, and passes the Gateway the same way.
- A model that logs whole data pays for it as for returning it; a loop that logs ends at the run's 1 MiB output with `worker_result_bytes`, and a model that logs a large value and returns it may meet that limit sooner than before.
- A failed run drops its console text (an output is disclosed only for a completed run); a model that logs before an error sees only the error.
- The copy rule compares as written: a server whose text and `structuredContent` differ in member order or number spelling keeps its copy in console text, though the Host result drops it from a returned value.
- With A, a script that makes all its calls in one run may meet a run limit the text does not name (S3).
- A run ended by console text gets the fixed message of gateway §11.9 row 3, "The result is over the 1 MiB limit and is lost. Return less: your answer and a short sample.", which does not say to log less; it stays unchanged (rare, no text cost).
- The token rates are estimates; the Host smoke reads the real ones.
- H1 G/O stays near 0.98 by design (spec S4); a Codex verdict other than passed remains likely even with no lost request.

## Rejected alternatives

The nine ideas of spec S4, and no model screen before the conformance: a lost-request cause found only by the measurement costs a version and a set of held-out tasks.

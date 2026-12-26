# Plan: Next measurement
Status: draft

## Goal

Make the fewest harness changes of the [spec](spec.md) S8, record the hashes, then run, each after its own approval, the model-free comparison with v0.5.0 (S4), the pilots and the main measurements of the release in Codex and in Claude Code (S7), and judge each Host by S1.

## Files and order

1. Preconditions. Of the edits (items 2 to 6): the Codex v0.5.0 main measurement analysed and reported, met on 2026-12-24 (its tools are in `f47a8ba`, spec S8); approval of these documents and an implementation decision. Of the runs (items 8 to 13), in this order (spec S6): the v0.6.4 candidate exists as the release workflow's pinned run 2 (`pinned: true`, hashes equal to its `SHA256SUMS` and byte-equal to run 1), its `release` approval pending; full Native conformance, N-08 included, has passed on those bytes; the Host smoke has passed on them (run-code-v3 plan); script-console's model screen passed on the v0.6.2 candidate, and search-partial-match and run-code-v3 have none (spec S5); the result counts only when v0.6.4 is published with files of the same three hashes, else it is void (spec S6); short-tool-text's model-free Host check is recorded (it settles which loading key each Host ships); the automatic-use test has run on v0.6.0 (its own approval); the fifth H1 to H4 (spec S2) are approved and their task file is hashed.
2. `crates/codemode-gateway/synth/src/` and `synth/tests/catalog.rs`: `--held-out` and its four tools (spec S2, S8); `docs/specs/gateway.md` §10.6.
3. `bench/perf-effect/tasks.json`: H1 to H4 and N1 with their traces; `pilot.tasks`; `main` (`tasks`, `claim`, `looks`); `claudeDeny` against the recorded Claude Code version.
4. `bench/perf-effect/run.ps1`: s8 `--held-out`; `Order` reads `main.tasks` and `main.looks` (blocks of the last look, O in those of the first); a NOT_RUN stops the batch; SelfTest checks. `Reply-Fields` stays (spec S8).
5. `bench/perf-effect/codex.ps1`: Codex G `omit_tools_from`; `Check`'s expected sets for G (`run_code` the Gateway's only function); s8 `--held-out`; a NOT_RUN stops the batch; SelfTest.
6. `bench/perf-effect/parse.ps1`: the `Ratio-Of` fix; `Trace-Ok` for a task without a trace; `Summarize` by spec S1 and S3; SelfTest fixtures: passed, not passed, undecided by an interval and by a short cell, the per-task success difference beside each ratio, the computed base-context ratio, and the ratio "not available" where the other arm has no product group.
7. Run the commands below. Items 2 to 7 landed in 27b4461 for the first H1 to H4; after approval of the amendment of 2026-12-25 the redo of spec S8 (the rewritten H1 to H4, the tree-exit message, the empty JSON keys) is made in `.local/wt-measure` and the commands run again. For v0.6.2 the third H1 to H4, the classes and the rule by class (spec S8) are made in `.local/wt-measure2`, and the commands run again. For v0.6.3 the fourth H1 to H4 (spec S8) are made in `.local/wt-measure2`, and the commands run again. For v0.6.4 the fifth H1 to H4 (spec S8) are made there, and the parser SelfTest and the synthetic server's tests run again.
8. Before any run (no model call): prepare one root of the v0.6.4 candidate per Host, one for Claude Code and one for Codex (spec S7), both holding the same new synthetic server binary (equal hashes, else BLOCKED), each as perf-effect-proof S2 (hashes equal `SHA256SUMS`, core doctor `Ready`, smoke PASS); no v0.5.0 root is made, since item 9 is not repeated; record the release's texts, `_meta`, Codex key and call syntax, the task file hash and the synthetic server hash (spec S6) in `.local/next-measurement/`; read with `codex debug prompt-input` in the Codex G configuration whether the request offers `tool_search`, record it, and if `codex.ps1`'s G set differs, set that set and its SelfTest 'G as S11' to the record and run the SelfTest again before the harness hashes are recorded (spec S6, S8).
9. Model-free step (approval): `run.ps1 -Mode Latency` as it stands, with both roots in one session under `tether --timeout 3600`; reported are the session-first cell and the CPU per run of the N = 1 cell (spec S4); `tether --list` shows the tree ended. Ran on v0.6.1 on 2026-12-25; not repeated for v0.6.2, v0.6.3 or v0.6.4, whose reports give v0.6.1's rows as v0.6.1's (spec S4).
10. Codex pilot (approval): pre-run check with the loading check, 48 runs, report.
11. Claude Code pilot (approval): the same, 48 runs, report; it may run beside the Codex pilot (spec S7).
12. Codex main (approval, after both pilots' costs are known): blocks 1 to 15 of the six claim tasks (45 runs per task), look 1; blocks 16 to 30 (30 runs per task) and look 2 only if look 1 left the Host undecided, with their own approval. A NOT_RUN stops the batch; it goes on in the recorded order only on the owner's word, and no result of the stage is read in between (spec S1).
13. Claude Code main (approval): as item 12; it may run beside the Codex main, after both pilots ended (spec S7).
14. Results (approval): each Host by S1, S9's statements and limits, `artifacts/next-measurement/verification.md` (redacted); the owner's acceptance decides the listing gate (marketplace-listing R6 step 5).

## Cost

Taken from the v0.6.2 pilot and main (2026-12-25, both Hosts side by side, every run correct): the pilots and look 1 as they ran; look 2 at the main's G and Native cell means, 15 more runs each, and at two thirds of look 1's time (180 of 270 runs). v0.6.3 changes only what a search that matches no tool in full returns, and v0.6.4 only the `run_code` description; neither is counted. The v0.6.3 Codex main used 14.7 million tokens for both looks (450 runs). The conformance and the Host smoke before the pilots are not counted either. The main runs the six claim tasks; H4 and N1 run in the pilot only. (For v0.6.2 the cost was computed from the v0.6.1 pilot's cells; the v0.6.2 runs above replace that reckoning.)

| Host | Stage | Runs | Tokens | Time |
|---|---|---|---|---|
| Claude Code | pilot | 48 | 1.06 million | 24 min, with the pre-run checks |
| Claude Code | main, look 1 only | 270 | 6.7 million | 2.0 h |
| Claude Code | main, both looks | 450 | 11.2 million | 3.3 h |
| Codex | pilot | 48 | 1.53 million | 14 min |
| Codex | main, look 1 only | 270 | 10.3 million | 1.4 h |
| Codex | main, both looks | 450 | 15.0 million | 2.4 h |

No chance of a pass at look 1 is computed for v0.6.4 (spec S1). Side by side (spec S7) a stage takes about the longer Host's time and the tokens of both: the pilots about 24 minutes, 2.6 million tokens; look 1 about 2.0 h and 17.0 million; look 2, only for a Host that look 1 left undecided, about 1.3 h more in Claude Code (4.4 million) and 1.0 h in Codex (4.7 million), so both looks take about 3.3 h and 26.1 million when both Hosts go on. Codex's tokens are mostly cached input (83% in the v0.5.0 main). The model-free step is not run. Approval and waiting time are not included.

## Git

Items 2 to 6 landed from `.local/wt-next` (branch `feat/next-measurement`, 27b4461, merged). The amendment of 2026-12-25 and its redo of items 2 to 6 come from `.local/wt-measure`, branch `docs/next-measurement-061`, made from `origin/main` (f998bdc), in one PR after approval and an implementation decision. The v0.6.2 amendment and its harness changes come from `.local/wt-measure2`, branch `docs/next-measurement-062`, made from `origin/main` (19baed6, whose harness the v0.6.1 pilot used). The v0.6.3 amendment and its task changes come from the same worktree, branch `docs/next-measurement-063`, made from `origin/main` (eb06f19, whose harness the v0.6.2 pilot and main used). The v0.6.4 amendment and its task changes come from the same worktree, branch `docs/next-measurement-064`, made from `origin/main` (e05a45e; `bench/perf-effect` as the v0.6.3 pilot and main used it), in one PR before the run-code-v3 text and version PR. No commit, push or PR without the owner.

## Inputs and conditions

The v0.6.4 candidate's three executables and `SHA256SUMS` (pinned run 2), later checked against the published assets; the v0.5.0 assets for the model-free step; the Host versions current at the pilot, recorded and fixed per stage; the models and efforts of spec S6; the Codex home of perf-effect-proof S11, in which the owner signs in personally and of which nothing is read, printed or copied. Native support conditions are rechecked before the first Worker run of each session.

## Commands and expected assertions

Through `tether --timeout 1800 --`, each must exit 0 (AGENTS.md; Native conformance tests stay ignored):

```text
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
pwsh bench/perf-effect/run.ps1 -Mode SelfTest
pwsh bench/perf-effect/parse.ps1 -SelfTest
pwsh bench/perf-effect/codex.ps1 -Mode SelfTest
```

fmt prints nothing, clippy ends with "Finished" and no warning, every "test result" shows "0 failed", and each SelfTest prints no FAIL line. Then `git diff --check` and `scripts/privacy-check.ps1`. Before each model run the preflight of perf-effect-proof S8.4 passes and the loading check of spec S6 matches.

## CI

None for the harness; the local commands are the gate.

## Risks

- The pass chance is not computed for v0.6.2, v0.6.3 or v0.6.4: short-tool-text's reckoning (spec S1) was for v0.6.1 under the rule before the pilot, and the v0.6.1 pilot's ratios (2 runs a cell) put Codex's G/O on H1 and H2 above 1.0 before script-console. Not passed and undecided remain possible and are published as measured.
- The runs use the candidate before its publication: a withheld `release` approval, or published files with other hashes, voids the result (spec S6) and the runs are lost, as v0.6.3's were. No separate model screen runs on the v0.6.4 candidate. Before the pilot the Host smoke, with its required Claude Code C-1 session, meets the text and can show a description mismatch (spec S5); how a model does the tasks with it shows first in the pilot, which is read before the mains are approved (items 12 and 13).
- run-code-v3's text rests on small trials on tasks that name the tools, and it still split the ordered calls in three of four Codex runs (run-code-v3 intent); H2 judges such a split run only by its code.
- search-partial-match was made for the kind of miss the third H1 showed, and the fifth H1, like the fourth, has the same class of need (spec S9's limits); the earlier mains' ratios are no estimate for v0.6.4, and Codex can stay undecided for another reason.
- The estimates assume the runs behave as recorded apart from the calculated changes.
- Side by side the other Host's load lengthens wall time and latency and may stop a run by load (spec S7); each Host's stops stay its own, and a stage's results wait for both Hosts.
- A loading key that a Host refuses or ignores changes what is measured: the loading check stops the arm, and the pilot's first requests show it.
- A usage-limit or API error ends a run without a result: the batch stops and goes on later in the recorded order on the owner's word (spec S1), so such an error costs time, not the measurement.
- H2 and H3 punish a probing or repeated write; low success in every arm is a possible result and is reported, and the success verdict covers the claim tasks together.
- Host updates between the stages: versions fixed per stage, perf-effect-proof S2's restart rule.
- Other work on this PC during runs can shift wall and CPU time: recorded per run as in the v0.5.0 batches.
- Undo: revert the PR; delete the disposable roots and run folders this change made.

## Dependencies

The release v0.6.4 (short-tool-text, lighter-start, fewer-retries, script-console, search-partial-match, run-code-v3, marketplace-listing R6 order), its pinned candidate, full conformance and Host smoke, and script-console's model screen (passed on v0.6.2); short-tool-text's model-free Host check and its S10 and S11 (G lists `run_code` alone); marketplace-listing R6 step 5 (approved) says "the upper end of the interval below 1.0 on every task": that sentence is adjusted there, with its own approval, to the claim tasks and the class bounds of next-measurement S1 (below 1.05 on a one-call task, below 1.00 on a several-call task), and short-tool-text's Dependencies the same way in that design; the automatic-use test; owner approval of these documents (D1 to D4 decided on 2026-12-25), an implementation decision, each run, and any Git publication.

## Evidence links

Under `.local/spike-scan/.work/`: `report-main-claude-050.md` (the Claude Code v0.5.0 main), `report-pilot-8.md` (its pilot), `report-codex-pilot4.md` (the Codex v0.5.0 pilot), `report-main-codex-050.md` (the Codex v0.5.0 main), `opt-3-tokens.md` and `opt-7-short-text.md` (the token calculations), `opt-8-more-savings.md` with `opt-8-calc-onetool.mjs` (spec S1's chances, short-tool-text's reckoning), `report-auto-use.md` (the automatic-use test), `report-ledger-nm062.md` and `h1-062.out` (the v0.6.2 result and its H1 runs), `tasks-063.mjs` and `tasks-064.mjs` (the draws of the fourth and fifth H1 to H4, spec S2), `report-measure-064.md`. Records under `.local/c-perf/` `main-050`, `pilot-050`, `codex-pilot-050` and `codex-main-050`. Results go to `.local/next-measurement/` and `artifacts/next-measurement/verification.md`, never here.

## Decided

Owner, 2026-12-24 (chat): fewer runs from the next measurement on; it takes too long. Owner, 2026-12-24: below 1.0 against direct MCP and against the Host's own code mode, each on its own, in Claude Code and in Codex, with the listing depending on it; less CPU time, waiting and time to the answer than v0.5.0; use of the Gateway by the model itself (intent Decisions). The texts of short-tool-text are final (2026-12-24). Owner, 2026-12-25 (selection UI): D1 looks at 15 and 30 runs per cell; D2 CPU time, waiting and time to the answer reported only, not a condition; D3 T1, T3, T7, H1, H2 and H3 carry the claim, H4 reported (pilot only); D4 the larger base context computed only. Amendment of 2026-12-25 (approved the same day): v0.6.1 with fewer-retries and the rewritten H1 to H4; the two Hosts' pilots, and then their mains, may run side by side (spec S7). Owner, 2026-12-25 (selection UI): the amendment's cut of Claude Code's O to 5 runs on T1, T3 and T7 is withdrawn; O runs 15 times on every claim task in both Hosts (intent Decisions). Owner, 2026-12-25 (UI and chat, v0.6.2 amendment): speed; the release is v0.6.2 with script-console; the measurement runs on its candidate before the conformance and the publication and counts only when files with the same three hashes are published; the third H1 to H4 are written now and used only if the model screen passes; the pass rule by class with the rule before the pilot beside it (`.work/next-measurement-062.md`); the model-free step is not repeated. Owner, 2026-12-26 (UI): search-partial-match approved and v0.6.3 implemented; by spec S1 the new attempt is v0.6.3 with a fourth H1 to H4, the rule, classes, bounds, looks, arms and conditions unchanged and both Hosts side by side. Owner, 2026-12-26 (run-code-v3 design approved): the release is v0.6.4 with the V3 description; it is measured with a fifth H1 to H4 on the pinned run 2 bytes after full Native conformance and the Host smoke; arms, looks, bounds and success rule unchanged. v0.6.3 passed in both Hosts and is void for a release, not published (N-08 BLOCKED).

## Rejected alternatives

- Keeping non-inferiority at 1.10 with a Bonferroni superiority step: not the owner's rule.
- A correction over the 12 comparisons of a Host: the joint claim is an intersection-union test, whose level is that of each comparison; a correction would only lower the chance of passing.
- Each held-out task of short-tool-text's list: spec S2 names the four that test a risk of the new texts and why the others are left out.
- A measured filler condition for the base context: spec S3 (owner, D4).
- The model-free rows of spec S4 as a condition of the listing: the owner chose reported only (D2).
- T1, T3 and T7 alone carrying the claim, with H1 to H3 reported: the owner chose the six (D3).
- N1 in the main measurement or as a rate of needless use: its first-request tokens are fixed by the configuration, and the rate under default tools is the automatic-use test's.
- An interval on model wall time across the v0.5.0 and the new batches: spec S4.
- H4 in the main: no decision depends on it; it stays in the pilot, reported only.
- Calling a single comparison below 1.0 in a Host that did not pass (a corrected interval): the listing reads only each Host's result.
- Repeating the model-free step for v0.6.2, v0.6.3 or v0.6.4: no rule requires it (D2, reported only), and v0.6.1's rows are labelled as such.
- A one-call bound from an observed ratio: the 1.05 comes from a request's size (spec S1).
- The model-free cells that lighter-start's own measurement covers (the latency cells of S8.1, the scan time, the footprint runs): not reported here; `Latency` runs unchanged.
- Changing `Reply-Fields`: in `Latency` it reads only failed replies, which keep `codemode.run`.
- Repeating a NOT_RUN once after the last block (perf-effect-proof S8.4): a usage limit would make the repeats NOT_RUN too and leave cells short for a reason unrelated to the product.
Main plans weighed for D1, per Host (the owner chose the looks at 15 and 30; the chances and Codex costs in this list were estimated before the Codex main, from its pilot, and are superseded by spec S1 and the cost above):
- 20 per cell and one look at 2.5%: 360 runs, Claude Code 9.4 million tokens and 3.2 h, Codex 14.4 million and 1.9 h; chance 0.49 to 0.66 (Claude Code) and 0.12 to 0.19 (Codex).
- 70 per cell: 960 runs, Claude Code 25.8 million tokens and 8.5 h, Codex 32.8 million and 4.8 h; chance 0.93 to 0.99 (Claude Code) and 0.57 to 0.75 (Codex); too long for the owner.
- Looks at 20 and 40: 360 or 600 runs (Claude Code 3.2 or 5.3 h, Codex 1.9 or 3.1 h); chance 0.73 to 0.88 (Claude Code) and 0.24 to 0.40 (Codex); about a third more runs than the chosen looks for a modest gain.
- Fewer claim tasks, such as without T7 (looks at 15 and 30): 225 or 375 runs, Codex 6.0 or 10.0 million tokens and 1.0 or 1.7 h; chance about the same, but many calls across several servers would no longer be tested.
- Several runs at once in one Host: tokens unchanged in total (only the split between cache reads and cache writes moves, so the price changes), but CPU time, wall time and latency would be confounded by the other runs and would have to come from a small sequential part; the runner would need parallel panes and stops, and usage limits are reached sooner.
- A paired or blocked analysis: the records do not support it; within the blocks of the v0.5.0 Claude Code main, G's and Native's log tokens correlate 0.14, 0.03 and 0.27 on T1, T3 and T7 (20 blocks), so pairing removes almost no spread; the Codex main was not examined for this.
- perf-effect-proof S8.3's rule from the pilot: its pooled spread follows the low-spread cells (the v0.5.0 Claude Code pilot gave s = 0.0558 and n = 20, while G's spread on T3 in the main was 0.207 on the log scale).
- Claude Code's O at 5 runs on T1, T3 and T7 (in the amendment of 2026-12-25, withdrawn by the owner the same day): the success verdict pools the claim tasks, so fewer O runs on three of them would weight the tasks unequally between G and O.
- The two Hosts one after the other, as approved before the amendment of 2026-12-25: about 2 h longer to look 1 and 3 h to look 2, for wall times free of the other Host's load, which no verdict uses.

# Plan: Performance and effect proof
Status: draft

## Goal

Run the steps of the [spec](spec.md), each after its own approval: latency without a model on v0.3.1 now, then, on the release of the next version (v0.4.0), the latency run on both releases with CPU time and memory, and, on v0.5.0, the release whose Gateway instructions, G tool texts and search were changed after the v0.4.1 pilots, the pilots and the main measurements. The `dataset` tool and the harness of the earlier revision are already on `main`.

## Files and order

Part A, all that step 1 needs:

1. `crates/codemode-gateway/synth/src/` and `synth/tests/catalog.rs`: `--delay-ms` (S5); `docs/specs/gateway.md` §10.6.
2. `bench/perf-effect/run.ps1`: a `Latency` mode (S8.1), reusing the stdio client of the tool-count preflight with its 10 s reply wait raised as S8.1 and a failed iteration in place of ending the run, and a `SelfTest` mode, with no Host, model or Worker, that checks on fixed values that nearest rank takes the 15th and 29th of 30, that the same seed gives the same order, and the paired differences. `Prepare` and `Gate` are used as they are.
3. Step 1 "before" (approval): `Prepare` with the v0.3.1 assets, the smoke, `Latency` under `tether --timeout 3600`, then `tether --list`. The synthetic server binary and the script are kept, with their hashes, for the "after" run.

Part B, after the next version is released: items 4 and 4a on v0.4.0, which stay its record; items 10 and 11 on v0.5.0:

4. Step 1 "after" (approval): a root for the next version, the smoke, `Latency` with the parallel cell added and CPU per run, and, where the call syntax changed, the code adapted to it; both roots in one `Latency` session (S8.1); then one footprint run of S8.1 per release.
4a. `bench/perf-effect/run.ps1`, in the PR of item 4's tool or right after it: the Job accounting helper, CPU per run in `Latency`, and in `Concurrency` Job membership, CPU time and peak fields, phases, the round's code in the warm-up and the 10 s idle tail.
5. Synthetic server: `--shift` and its test; `gateway.md` §10.6 and §6.
6. `bench/perf-effect/tasks.json`: add T7 (prompt, 10021, four servers with pages 1 to 4); pilot tasks T1, T3, T7 with 2 repetitions, main by the S8.3 rule; extend `claudeDeny` to the recorded version's tools. The other tasks and the Codex keys stay.
7. `bench/perf-effect/run.ps1`:
   - Check the settings format, tool names and launch against v0.5.0's contracts.
   - `Batch` records the Claude Code version, model and effort; each run checks them.
   - A new mode writes the seeded block order for the pilot (18) and the main measurement (60 + 6n, n from the pilot rows by the S8.3 rule); runs take rows from it.
   - Arm files and launch: `--model`, `--effort`, the S3 environment, `ToolSearch` allowed in every arm, `Poll` in Native, `--shift` per server in both the Host file and the Gateway settings.
   - The pre-run check becomes once per arm and batch with arm-file hashes; end-of-run detection must not end a Native session while code results are still pending.
   - Launch through `-Mode Contain` (S3); the `Sample` mode takes its membership from that Job's process list every 100 ms instead of the parent walk, keeps a handle per process, records commit and working set per sample and CPU time and both peaks at the end; the runner takes one accounting snapshot when it sends the prompt.
8. `bench/perf-effect/parse.ps1`: allow `ToolSearch` (all arms) and `Poll` (Native), both deviations to it today, and `searchTools` and `describeTool` (Native); audit the virtual entries of calls inside code without counting them as model requests; add total tokens; mark a model mismatch invalid and an API or rate-limit error NOT_RUN; a new summary mode computes S9; `Resources` reports per group (S7) task and startup CPU time, peak sums, per-process peaks, the short-lived remainder and the Job's peak commit; the summary mode adds the superiority step of S9 (the interval of S9 at 95% and 99.375%), CPU time, memory, turns and wall time ratios without a verdict, and the O to Native ratios.
9. Self-tests of part B:
   - `parse.ps1 -SelfTest`, new fixtures: `ToolSearch` in O is no deviation; `Poll` in Native; T7 with 16 pages succeeds and with one missing fails; model mismatch; API error; summary rows giving supported, refuted and undecided; resources with a short-lived process and the four groups; summary rows giving superiority supported, non-inferiority supported with superiority not shown, 60/60 against 60/60 (non-inferior, not shown) and 58/60 against 60/60 (undecided); CPU and memory rows without a verdict field. The existing fixtures still pass.
   - `run.ps1 -Mode SelfTest` also checks: per arm the generated allow, deny, environment and `--shift` values; the order holds each cell 2 times, or 20 (O) and n (G, Native) times, and repeats for the same seed; n from fixed pilot spreads by the S8.3 rule (20, 70 and a value between); the Job and own-time arithmetic, phase tagging, peak and per-group sums, the group mapping and the `Contain` argument pass-through.
10. Pilot on v0.5.0 (approval): 18 runs; report the cost, s and n of S8.3 and the main estimate. The pilots on v0.4.0 (2026-12-23) and v0.4.1 (2026-12-24) stay on record and are not pooled (S8.2).
11. Main measurement on v0.5.0 (approval, after the cost is known): 60 + 6n runs (S8.3) and the analysis.
12. Results change (approval): S10 results and architecture comparison, candidate dispositions.

Part C, the Codex batch (S11, own approval):

13. `bench/perf-effect/codex.ps1` (new; `tasks.json`, `run.ps1` and `parse.ps1` stay byte-identical, because Claude Code's batch uses them): modes `Catalog`, `Check`, `Run`, `Parse` and `SelfTest` per S11. It reuses `run.ps1 -Mode Prepare` and `-Mode Contain`, and the task file read-only. The catalog source is the account's list in `<codex-home>`. The order file comes from `run.ps1`'s order mode with a seed of its own. `Parse` writes `row.json` in the shape that `parse.ps1 -Summary -Order` reads, so S9 is computed by the existing summary.
14. Fixtures `bench/perf-effect/fixtures/codex-*`: O T3 with `tool_search`; Native T3 with `exec` and nested `mcp_tool_call`; a shell item (deviation); a refused `exec` attempt in O (counted, the run goes on); a reroute (invalid); a rate limit (NOT_RUN); a repeated `TokenCount` (one turn); a resource-tool call (counted, allowed); memory rows with the code-mode host.
15. Owner: sign-in in `<codex-home>`, never a copy from another home; nothing of the sign-in is read, printed or copied, and `codex login status` is its only check. After the last Codex run, once the rollouts are copied and `tether --list` shows no Codex process: `codex logout` with the same CODEX_HOME, `codex login status` shows no login, then delete the folder.
16. Codex pre-run check and pilot on v0.5.0 (approval), before the main measurements: 18 runs; report cost, s and n. The Codex pilots on v0.4.0 and v0.4.1, the stopped batch of 4 runs and the candidate trials stay on record and are not pooled (S8.2).
17. Codex main measurement on v0.5.0 (approval, after its pilot cost is known), one after the other with item 11, never overlapping.
18. Results change: a separate Codex section; after the Claude Code main measurement, remove the unused old Codex paths and keys.

## Git

Base `main`; this revision on `docs/perf-effect-proof-0.3.1`. Tasks 1 and 2 land in one PR after design approval and an implementation decision; tasks 5 to 9 in a later PR with their own implementation decision.

## Inputs and conditions

Step 1 "before": the published v0.3.1 assets and `SHA256SUMS`. Part B: the released v0.4.0 (items 4 and 4a) and v0.5.0 (the model runs; published 2026-12-24T08:35Z, tag on a45ce10), each with its assets and `SHA256SUMS`, its tool descriptions, for v0.5.0 also its instructions, and call syntax, and the Claude Code version, model and effort recorded at the batch. Native support conditions rechecked before the first Worker run of each session (S2). Part C: codex-cli 0.180.0 at its recorded path, the account's model list in `<codex-home>` with its hash, model gpt-6.1-sol, effort high, and the released v0.5.0 assets for G.

## Commands and expected assertions

- Gateway workspace fmt, clippy and test of AGENTS.md: exit 0 (each synth change).
- `pwsh bench/perf-effect/run.ps1 -Mode SelfTest`: exit 0; in part B also `pwsh bench/perf-effect/parse.ps1 -SelfTest`: exit 0.
- `pwsh bench/perf-effect/codex.ps1 -Mode SelfTest`: exit 0 (part C).
- `run.ps1 -Mode Prepare`: executable hashes equal `SHA256SUMS`; core doctor exit 0 with state root `<root>` and `Ready`; the synthetic server lists 16 tools.
- Conformance `smoke` in the C-09 form on the disposable copies: PASS, before the first Worker run of each release.
- S3 pre-run check per arm and batch: as S3, else that arm is BLOCKED.
- Footprint: `tether --timeout 420 -- pwsh bench/perf-effect/run.ps1 -Mode Concurrency -Root <root> -Out <new dir> -Parallel 1 -Repeat 10`, once per release (about 3 min each); exit 0 with no lock left.

## CI

No CI for the harness; the Gateway workspace checks and the self-tests run locally.

## Risks

- A new release (v0.4.0, then v0.5.0 for the model runs) may change the call syntax, settings or tool names: recorded at its release and checked before the runs on it.
- Claude Code's code mode is experimental and may change its tools between versions: the version is fixed per stage and an unlisted tool is a deviation.
- Model cost: bounded by the pilot, the estimate and the main approval.
- Native runs model code outside the Worker: limited by the AGENTS.md exception conditions and S3; any deviation stops the batch.
- An undecided verdict is a likely outcome near the margins; more repetitions need a new approval and are not added to data already judged.
- Superiority is likely shown only for large differences (S9); undecided and not shown are expected outcomes and are published as such.
- The S3 wrapper and the harness Job add two small processes to the tree: their CPU time is left out and their commit, the same in every arm, stays in the tree's peak; the Job has no limits and no breakaway, and the product already runs inside `tether`'s Job (gateway §11.2).
- Codex's catalog keys and default code mode are undocumented and may change: version pinned, BLOCKED on change (S11).
- Codex's default tool timeout (60 s in the documentation): `tool_timeout_sec=3720` per server, as the plugin entry.
- gpt-6.1-sol's instructions name `functions.exec`, which O and G do not offer: refused attempts are counted and reported, and the bias is a named limit (S11).
- Undo: revert the PRs; delete the disposable roots.

## Dependencies

Step 1 "before": design approval, an implementation decision for part A and the run approval; only v0.3.1. Part B: the release of v0.4.0, which includes its own change for parallel calls and the run limit, for the "after" run, and v0.5.0, released on 2026-12-24 (tag on a45ce10), for the pilot and the main measurement; an implementation decision; one approval each for the "after" run, the pilot and the main measurement. Part C: the approval of S11, the owner's sign-in in `<codex-home>` and the released v0.5.0.

## Evidence links

`.local/c-perf/` (capture, research notes, runs), `artifacts/perf-effect-proof/verification.md`.

## Decided

Owner, 2026-12-22 (UI): Claude Code first; latency without a model, then 18 pilot runs, then 180 runs only after the pilot cost is known; Codex waits; every run has its own approval; step 1 on v0.3.1 and again on the next version; pilot and main on the next version; parallel calls and a longer run limit decided without a measurement first. Still holding from 2026-12-20: the claim target, synthetic servers first, pilot before the main runs, the scoped AGENTS.md exception (PR #36), the harness tracked in `bench/perf-effect/`, publication after owner review (PR #37).

Owner, 2026-12-24 (UI): CPU time and memory measured and compared with Native too; tokens and success judged for non-inferiority, then superiority, criteria fixed before the runs; results where local-codemode is worse published too; a Bonferroni correction over the eight superiority tests; the number of main runs by the S8.3 rule, at most 70 per G and Native cell (180 to 480 runs, replacing the fixed 180), the main measurement approved separately after the pilot's cost is known; a superiority over Host code mode published only as the measured result on its task and axis with the statement that the mixed-session loss was not measured; CPU time, memory, wall time and latency without a verdict.

Owner, 2026-12-24 (UI), on the Codex batch, after the first pilots and after the v0.4.1 pilots: see [intent Decisions](intent.md#decisions).

## Rejected alternatives

- Running cmcp, Skarn, Bifrost or Cloudflare here: forbidden third-party code; compared from documentation.
- Real MCP servers in this stage: owner chose synthetic first.
- Reading Gateway records for latency: records hold counts only.
- T7 on instances with identical data: a model that notices can answer from one server, so tokens and success would not measure 16 calls.
- The `slow` tool for the wait cost: 16 calls of 7 s exceed the execution limit of v0.3.1.

# Plan: Performance and effect proof
Status: draft

## Goal

Run the steps of the [spec](spec.md), each after its own approval: latency without a model on v0.3.1 now, then, on the release of the next version, the same latency run, the pilot and the main measurement. The `dataset` tool and the harness of the earlier revision are already on `main`.

## Files and order

Part A, all that step 1 needs:

1. `crates/codemode-gateway/synth/src/` and `synth/tests/catalog.rs`: `--delay-ms` (S5); `docs/specs/gateway.md` §10.6.
2. `bench/perf-effect/run.ps1`: a `Latency` mode (S8.1), reusing the stdio client of the tool-count preflight with its 10 s reply wait raised as S8.1 and a failed iteration in place of ending the run, and a `SelfTest` mode, with no Host, model or Worker, that checks on fixed values that nearest rank takes the 15th and 29th of 30, that the same seed gives the same order, and the paired differences. `Prepare` and `Gate` are used as they are.
3. Step 1 "before" (approval): `Prepare` with the v0.3.1 assets, the smoke, `Latency` under `tether --timeout 3600`, then `tether --list`. The synthetic server binary and the script are kept, with their hashes, for the "after" run.

Part B, after the next version is released:

4. Step 1 "after" (approval): a root for the next version, the smoke, `Latency` with the parallel cell added and, where the call syntax changed, the code adapted to it; the v0.3.1 root again in the same session.
5. Synthetic server: `--shift` and its test; `gateway.md` §10.6 and §6.
6. `bench/perf-effect/tasks.json`: add T7 (prompt, 10021, four servers with pages 1 to 4); pilot tasks T1, T3, T7 with 2 repetitions, main 20; extend `claudeDeny` to the recorded version's tools. The other tasks and the Codex keys stay.
7. `bench/perf-effect/run.ps1`:
   - Check the settings format, tool names and launch against the next version's contracts.
   - `Batch` records the Claude Code version, model and effort; each run checks them.
   - A new mode writes the seeded block order for the pilot (18) and the main measurement (180); runs take rows from it.
   - Arm files and launch: `--model`, `--effort`, the S3 environment, `ToolSearch` allowed in every arm, `Poll` in Native, `--shift` per server in both the Host file and the Gateway settings.
   - The pre-run check becomes once per arm and batch with arm-file hashes; end-of-run detection must not end a Native session while code results are still pending.
8. `bench/perf-effect/parse.ps1`: allow `ToolSearch` (all arms) and `Poll` (Native), both deviations to it today; add total tokens; mark a model mismatch invalid and an API or rate-limit error NOT_RUN; a new summary mode computes S9.
9. Self-tests of part B:
   - `parse.ps1 -SelfTest`, new fixtures: `ToolSearch` in O is no deviation; `Poll` in Native; T7 with 16 pages succeeds and with one missing fails; model mismatch; API error; summary rows giving supported, refuted and undecided. The existing fixtures still pass.
   - `run.ps1 -Mode SelfTest` also checks: per arm the generated allow, deny, environment and `--shift` values; the order holds each cell 2 or 20 times and repeats for the same seed.
10. Pilot (approval): 18 runs; report the cost and the main estimate.
11. Main measurement (approval, after the cost is known): 180 runs and the analysis.
12. Results change (approval): S10 results and architecture comparison, candidate dispositions.

## Git

Base `main`; this revision on `docs/perf-effect-proof-0.3.1`. Tasks 1 and 2 land in one PR after design approval and an implementation decision; tasks 5 to 9 in a later PR with their own implementation decision.

## Inputs and conditions

Step 1 "before": the published v0.3.1 assets and `SHA256SUMS`. Part B: the released next version with its assets and `SHA256SUMS`, its tool description and call syntax, and the Claude Code version, model and effort recorded at the batch. Native support conditions rechecked before the first Worker run of each session (S2).

## Commands and expected assertions

- Gateway workspace fmt, clippy and test of AGENTS.md: exit 0 (each synth change).
- `pwsh bench/perf-effect/run.ps1 -Mode SelfTest`: exit 0; in part B also `pwsh bench/perf-effect/parse.ps1 -SelfTest`: exit 0.
- `run.ps1 -Mode Prepare`: executable hashes equal `SHA256SUMS`; core doctor exit 0 with state root `<root>` and `Ready`; the synthetic server lists 16 tools.
- Conformance `smoke` in the C-09 form on the disposable copies: PASS, before the first Worker run of each release.
- S3 pre-run check per arm and batch: as S3, else that arm is BLOCKED.

## CI

No CI for the harness; the Gateway workspace checks and the self-tests run locally.

## Risks

- The next version may change the call syntax, settings or tool names: recorded at its release and checked before part B runs.
- Claude Code's code mode is experimental and may change its tools between versions: the version is fixed per stage and an unlisted tool is a deviation.
- Model cost: bounded by the pilot, the estimate and the main approval.
- Native runs model code outside the Worker: limited by the AGENTS.md exception conditions and S3; any deviation stops the batch.
- An undecided verdict is a likely outcome near the margins; more repetitions need a new approval and are not added to data already judged.
- Undo: revert the PRs; delete the disposable roots.

## Dependencies

Step 1 "before": design approval, an implementation decision for part A and the run approval; only v0.3.1. Part B: the release of the next version, which includes its own change for parallel calls and the run limit; an implementation decision; one approval each for the "after" run, the pilot and the main measurement.

## Evidence links

`.local/c-perf/` (capture, research notes, runs), `artifacts/perf-effect-proof/verification.md`.

## Decided

Owner, 2026-12-22 (UI): Claude Code first; latency without a model, then 18 pilot runs, then 180 runs only after the pilot cost is known; Codex waits; every run has its own approval; step 1 on v0.3.1 and again on the next version; pilot and main on the next version; parallel calls and a longer run limit decided without a measurement first. Still holding from 2026-12-20: the claim target, synthetic servers first, pilot before the main runs, the scoped AGENTS.md exception (PR #36), the harness tracked in `bench/perf-effect/`, publication after owner review (PR #37).

## Rejected alternatives

- Running cmcp, Skarn, Bifrost or Cloudflare here: forbidden third-party code; compared from documentation.
- Real MCP servers in this stage: owner chose synthetic first.
- Reading Gateway records for latency: records hold counts only.
- T7 on instances with identical data: a model that notices can answer from one server, so tokens and success would not measure 16 calls.
- The `slow` tool for the wait cost: 16 calls of 7 s exceed the execution limit of v0.3.1.

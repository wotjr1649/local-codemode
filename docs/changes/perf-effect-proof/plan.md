# Plan: Performance and effect proof

## Goal

Build the measurement of the [spec](spec.md), run its pilot after approval, then the full runs after the revised spec is approved.

## Files and order

1. `crates/codemode-gateway/synth/src/tools.rs` and `synth/tests/catalog.rs`: the `dataset` tool and its pinned test; `docs/specs/gateway.md` §10.6 catalog row and §6 procedure.
2. `bench/perf-effect/tasks.json` (prompts, expected answers, checkers), `bench/perf-effect/run.ps1` (S2 disposable root and preflight, S3 per-arm Host configuration and pre-run check, Codex runs under `tether`, arrival stamps, sampler), `bench/perf-effect/parse.ps1` (transcript and event parsing with usage once per message ID, S6 answer and trace checks, S7 metrics table). Claude Code arms run under `tether` in a dedicated herdr pane. The runner starts the session, sends the fixed prompt after the lead's pre-run check, watches the request count and samples.
3. Pilot (separate owner approval): the S8 matrix; evidence to `.local/c-perf/runs/`, summary to `artifacts/perf-effect-proof/verification.md`.
4. Spec revision with numbers (approval), full runs (approval), analysis.
5. Results change (separate approval): S10 results and architecture comparison, candidate dispositions.
6. After the server-scale release: a spec revision for larger scales and its runs (separate approvals).

## Git

Base `main`; branch `docs/perf-effect-proof`. Tasks 1-2 land in one PR after design approval and an implementation decision; tasks 3-5 follow their own approvals.

## Inputs and conditions

Published v0.1.1 assets and `SHA256SUMS`; Claude Code and Codex versions at run time; owner-chosen models; Native support conditions rechecked before the first G run (S2).

## Commands and expected assertions

- Gateway workspace fmt, clippy and test of AGENTS.md: exit 0 (synth change).
- `run.ps1 -Preflight`: executable hashes equal `SHA256SUMS`; `<root>\bin\codemode.exe doctor --json` exits 0 with state root `<root>` and verdict `Ready`; every synthetic server answers `tools/list` with 16 tools; the generated Host configurations name only the arm's servers.
- Conformance `smoke` in the C-09 form on the disposable copies: PASS, before the first G run.
- `parse.ps1` on its fixture transcript (several entries per message ID): tokens and requests counted once per ID; on a recorded pilot run, one row per run with every S7 metric or "not available".
- S3 pre-run check per Host, arm and scale: configuration as S3, else that arm is BLOCKED; `parse.ps1` post-run audit on its fixture: an out-of-set call or attempt is reported as a deviation.

## CI

No CI for the harness; the Gateway workspace checks run locally after the synth change.

## Risks

- Host behavior differs between interactive and exec runs: recorded per arm; Claude Code arms all interactive for comparability.
- Model cost: bounded by the pilot and the approved budget; each run batch needs approval.
- A Host's code mode runs model code outside the Worker: limited by the AGENTS.md exception conditions and the S3 preflight; any deviation stops the batch.
- A Host flag does not behave as documented: the S3 pre-run check or the post-run audit shows it; the arm is BLOCKED and the batch stops.
- Undo: revert the PR; delete the disposable roots.

## Dependencies

Design approval, an implementation decision, the pilot approval, the revised-spec approval and the run approvals; the owner's model choices.

## Evidence links

`.local/c-perf/` (capture, research notes, runs), `artifacts/perf-effect-proof/verification.md`.

## Decided

Owner, 2026-12-20 (UI): claim target, synthetic servers first, pilot before numbers, the scoped AGENTS.md exception (PR #36); harness tracked in `bench/perf-effect/`; the synthetic `dataset` tool added; one fixed model per Host (the Host defaults at run time, recorded); pilot as spec S8; after the design audit, scale at most 8 servers on v0.1.1 with larger scales after the server-scale change, and aggregated results published with their conditions after owner review (PR #37).

## Rejected alternatives

- Running cmcp, Skarn, Bifrost or Cloudflare here: forbidden third-party code; compared from documentation.
- Real MCP servers in this stage: owner chose synthetic first.
- Reading Gateway records for latency: records hold counts only.

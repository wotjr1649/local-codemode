# Plan: Gateway run loop maintenance
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for review. Scope ends at documents; approval grants no Build,
commit or push authority.

## Files and order

1. These three drafts; check links, language and privacy. 2. Owner approval of the design. 3. Later, on owner
authority, in this order: G4 marker and the §8.3.1 edit; each of G1 to G3 as its failing test, then its fix. Files:
`crates/codemode-gateway/src/run.rs`, `crates/codemode-gateway/src/server.rs`, `crates/codemode-gateway/tests/authorization.rs`
(only the `send_order` `BeforeStart` expectation of G3), `docs/specs/conformance.md`.

## Git

Base `bacf4a7`, branch `maint/gateway-run-loop` (exists). Nothing is staged; commit and push only on owner request. An
independent review of the whole diff precedes any commit.

## Inputs and conditions

Existing test seams only (`PanicsBeforeStart`, the fake-core harness `probe_launch_over`, `served_over` and the session harness). No new crate, tool or privilege. The
root workspace is untouched, so no root command runs. Before the first build the lead copies the existing Gateway Debug outputs
(`target/gateway/x86_64-pc-windows-msvc/debug/`) to `.local/gateway-run-loop/debug-before/` with a SHA-256 list of
the test executables, or records that none exist; the copy is never tracked and only the owner deletes it.

## Commands and expected assertions

Run the three Gateway commands of [AGENTS.md](../../../AGENTS.md) (`fmt --check`, `clippy -D warnings`,
`test --workspace`), each through `tether --timeout SEC -- <cmd>` attached, with a timeout of about twice the expected
duration (a run over 10 minutes goes to the host background with `--log`). `CARGO_NET_OFFLINE=true`,
`RUSTUP_AUTO_INSTALL=0` and `GIT_OPTIONAL_LOCKS=0` are set in the command process only, never in the session or a
config. Expected: each exits 0; every `test result` line shows 0 failed; ignored is 14 in total: 5 in the `codemode-gateway`
library unit tests (exactly the five G4 selectors, listed by name), 7 in `native_g`, 2 in `relay_exe`; 0 elsewhere; the three new tests pass; no test removed or filtered. Each failing-first run selects only its new test with `--exact`, under the same tether and environment, and must fail on
its assertion (G1: `CleanupFailed`), not by timeout; it is recorded as the expected failure, never as a pass.

## CI

None configured.

## Risks

G1: a halted run no longer times out by the preparation deadline, which is intended because the halt already decided
the outcome. Inside the loop the only halt that is not a decision is the Terminal of a classified result
(`run.rs:1403`); the `BACKSTOP` arm is unconditional, so every run still ends. G3 reads `ctl.stop` and the guard's first
accepted cause after the failure, so a stop that arrives just after an unrelated start failure reads as `Cancelled`;
that is the Host's own order. G4 leaves the five selectors unrun, so the suite no longer exercises them until the hold is lifted. Undo: revert
the Build diff.

## Dependencies

The owner's separate decisions for design approval, Build, commit and push.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md) only: a redacted summary and hashes in the
change's `verification.md`, progress in `.work/`.

## Decided

Owner: one lightweight change, the four items, design approval before code.

## Rejected alternatives

- Resetting the deadline in `classify` or setting `decided` on Terminal: touches a shared decision path.
- Filtering the five selectors on the command line: leaves the hold on paper.

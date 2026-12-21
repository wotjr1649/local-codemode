# Plan: Scale the server registry by live resources

## Goal

Implement the [spec](spec.md) in the Gateway and the core relay, update the contracts, and prepare the v0.2.0 release under its own approval.

## Files and order

1. Settings (`crates/codemode-gateway/src/settings.rs`, `tests/settings.rs`): S1 limits and `keepAlive`.
2. Live links, start on need, stops, the capacity refusal and the start bound (`src/spawn.rs`, `src/downstream.rs`, `src/remote.rs`, `src/run.rs` for the relayed mapping, a test clock seam; `tests/downstream.rs`, `tests/lifecycle.rs`, `tests/spawn_handles.rs`, `tests/learn.rs`): S2, S3.
3. State-loss signal (`src/result.rs`, `src/downstream.rs`, `tests/results.rs`): S4.
4. Catalog, sweeps and steps (`src/tools.rs` or a new `src/catalog.rs`, `src/guard.rs` for the internal requester; tests; `tests/record.rs` and `tests/doctor.rs` confirm the record schema is unchanged): S5.
5. Discovery and H publication from the catalog, the first H list's own collection and `listChanged` (`src/tools.rs`, `src/server.rs`; `tests/modes.rs`, `tests/session.rs`, `tests/authorization.rs`): S6, including a check of how rmcp 3.13 lets a server send `tools/list_changed` under each revision.
6. Relay limits (`crates/codemode-cli/src/relay.rs` and its tests in the core workspace; `crates/codemode-gateway/src/run.rs`, `tests/run_code.rs`): S7.
7. Contracts: gateway.md, product.md, run-code.md, README.md and README.ko.md as the spec lists.
8. Release v0.2.0 (separate owner approval), then the perf-effect-proof scale revision (its own approvals).

## Git

Branch `docs/server-scale` for the documents; implementation on a task branch from the approved design. Commits, push, PR, merge and the release only on owner decisions; approval.json is committed alone.

## Inputs and conditions

Synthetic servers only (`codemode-synth-server` copies under each test's own root); no real MCP server, no Native run beyond the existing ignored conformance tests, and no access to the real install or state root.

## Commands and expected assertions

The AGENTS.md commands for both workspaces, each exiting 0; every "test result: ok." line shows "0 failed"; Native conformance tests stay ignored. New tests map to acceptance criteria 1–8.

## Risks

- Background collection and admission: a step must never delay a Host request past the admission wait; acceptance 6 checks it.
- Timing tests: idle and grace times run on a test clock, never real 30-minute waits.
- `tools/list_changed` toward the Host differs by revision; the residual is recorded where a revision allows no notification.
- The run frame grows; the core and the Gateway must ship together (S7).

## Dependencies

No new crate. rmcp 3.13 and the existing dependency set.

## Decided

The intent's decisions and the owner decisions of 2026-12-20 recorded in the spec (collection cleanup, eviction of a request's own idle links, R-07 and product §5).

## Rejected alternatives

A per-run subset of servers (changes the `run_code` input), one announced pair per server (weakens the core's comparison), catalog persistence across sessions (later change), long-running work (`long-calls`), settings-tunable live caps.

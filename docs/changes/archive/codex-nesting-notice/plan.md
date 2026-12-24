# Plan: Tell Codex users that run_code runs inside exec by default
Status: draft

## Goal

Build and check the [spec](spec.md) in the PR and release of [server-instructions](../server-instructions/plan.md), v0.4.1.

## Files and order

1. `crates/codemode-gateway/src/doctor.rs`: the `nested_code_mode` member of spec S1.
2. `crates/codemode-gateway/tests/doctor.rs`: `none` and `v3` assert `"UNVERIFIED"`, and one new `build` with host claude-code asserts `true`; `crates/codemode-gateway/tests/install.rs`: the two assertions of `version_3_warns_and_observes` (spec table).
3. `docs/specs/gateway.md`: §1, §10.10 and §11.11 (spec S3).
4. `README.md` and `README.ko.md`: the items of spec S2.

## Git

Same branch and worktree as server-instructions: `fix/server-instructions` in `.local/wt-instr`, base `origin/main` 38902df. The build starts when the build of server-instructions is done. One PR holds both changes; the two touch different text (§10.4, `server.rs`, `tools.rs` and vectors there; doctor, §1, §10.10, §11.11 and the READMEs here). One release, v0.4.1, carries both; its version change and release steps are the release's own.

## Inputs and conditions

The approved README texts of spec S2 (the Korean one to the letter); the tested lines (`.local/spike-scan/.work/nest-short/snippet.ps1`); Codex rust-v0.180.0 source, read only.

## Commands and expected assertions

- The three root commands and the three Gateway workspace commands of AGENTS.md: each exits 0, no warning, every test result with 0 failed.
- The README code lines, without their five-space indent, equal the tested lines byte for byte, in both READMEs.
- No model turn, no Host smoke and no owner Codex home or configuration: `tests/install.rs` already runs the built doctor.

## CI

No CI runs on a PR in this repository; the commands above are run locally before the PR. No new job.

## Risks

- Codex may change its default, the catalog fields or `debug models`; the README names the version it was checked with and says `tool_mode` is undocumented.
- The file is static: new models and later model-list changes do not arrive until it is made again; the README says so.
- A user whose `config.toml` already sets `model_catalog_json` would get a duplicate key, which is not valid TOML; step 2 therefore says to replace that line (the new file is made from the list Codex reads now).
- Undo: revert the PR.

## Dependencies

The owner's design approval; the build of server-instructions done; the v0.4.1 release (decided: one release with server-instructions).

## Evidence links

`.local/spike-scan/.work/proposal-nesting.md` and `report-nesting.md`; `.local/spike-scan/.work/nest-check/` and `nest-short/` (scratch homes, no owner home); `.local/spike-scan/.work/cx-tool-check/src` (Codex rust-v0.180.0, sparse, read only).

## Decided

Owner, 2026-12-24 (UI): v0.4.1 says this in README.md, README.ko.md and doctor, with no change of behaviour; `"UNVERIFIED"` with `--host codex`; the shorter README text, the Korean one to the letter; one PR and one release with server-instructions, built after it.

## Rejected alternatives

- doctor `null`, or `false` kept with the README alone: `null` has no precedent for an unverified item, and `false` stays a false negative.
- doctor reading Codex's configuration or reporting `true`: outside what §10.10 lets it read, and it cannot see a user's catalog file.
- A stderr sentence from doctor: more surface; the README carries the words.
- Steps that edit `config.toml` themselves: replaced by the shorter approved text.
- Folding this into server-instructions: its intent and design were approved with the nesting out of scope.
- Codex `features.code_mode.direct_only_tool_namespaces`: mode X, on hold (gateway §1), untested; `mcp_servers.<id>.omit_tools_from`: only hides tools and is not offered for plugin servers.

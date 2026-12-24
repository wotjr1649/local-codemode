# Plan: Fewer requests before run_code
Status: draft

## Goal

Make the texts of [spec](spec.md) S1 and S2 and the search rule of S4, with their tests, vectors and contract text, for the version that also carries removable-drives.

## Files and order

1. `crates/codemode-gateway/src/tools.rs`: `INSTRUCTIONS` (S1); the three descriptions in `g_tools()` (S2); in `search`, split the lowercased query with `split_whitespace` and keep a tool when every word is in the lowercased server ID, tool_id, title or description (S4). Tests in the same file: update `instructions_are_the_spec_text` (310), `instructions_keep_every_id_at_the_limits` (2,454; first line 247), `run_code_description_is_the_spec_text`; add `discovery_descriptions_are_the_spec_text` (exact texts, the three names in the first line, no `run` or `code` in the two other descriptions) and `search_matches_server_id_and_every_word` (spec AC5).
2. `crates/codemode-gateway/tests/run_code.rs` `in_code_discovery_equals_the_host_result`: add the op `search_tools` {"query": "synth o"} and count five calls.
3. Vectors: the new texts in `2025-11-25/` `g-discovery`, `g-display-and-closed`, `g-no-servers`, `g-run-code`, `g-run-code-legacy-synth`, `initialize-identity-mismatch`, `initialize-proposes-2026`, `initialize-third-revision` and `2026-07-28/g-list-downstream-error`; append to `2025-11-25/g-discovery` one `search_tools` step {"query": "synth echo"} expecting the items of its "echo" step. Vectors README: the coverage row and §7 hashes, after the owner approves them.
4. `docs/specs/gateway.md` §10.4 and `docs/specs/decisions.md` as spec Contracts changed (after removable-drives' D-25, which another agent is adding now).
5. Run the commands below; a test whose expected items grow under S4 is updated and named in the PR, and none may lose an item.

## Git

Branch `feat/removable-drives` in the worktree `.local/wt-instr`, base `main` 3e780db; it carries removable-drives and this change for one version (owner, 2026-12-24). Do not edit `docs/changes/removable-drives`. No commit, push or PR without the owner.

## Inputs and conditions

The v0.4.1 sources; Codex 0.180.0 behaviour as read for server-instructions; the recorded queries of the v0.4.1 trial and pilots (Evidence links). No build or run before approval.

## Commands and expected assertions

Through `tether --timeout 1800 --`, each must exit 0 (AGENTS.md; Native conformance tests stay ignored):

```text
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

fmt prints nothing, clippy ends with "Finished" and no warning, every "test result" shows "0 failed". The root workspace commands run too, since the branch carries removable-drives.

## CI

None on a pull request (`.github/workflows` holds only `release.yml`, by `workflow_dispatch`); the local commands are the gate.

## Risks

- Findability: a Host could rank the tools differently and lose the first-query hit; S3 keeps every recorded query word and the name ranking, and the new pilots record the first query of every G run. Undo: revert.
- The model may still call `search_tools` first; the effect is an estimate until the new pilots.
- CPU: a search of many words scans the catalog once per word (S4); no new limit (limits unchanged); if a later measurement shows it matters, a word limit is a separate owner decision.
- The other agent edits `decisions.md` on the same branch now: add the entry after D-25 has landed and use the next free number.

## Dependencies

- removable-drives (same branch and version), its approval and stick test; the release change and its version number.
- For the lead, perf-effect-proof in its own revision: the new version as the "next version" of S8, its executable hashes, `run_code` description, instructions and call syntax recorded before any run; the disclosure that this change was designed from the v0.4.1 pilots, beside their numbers; the v0.4.1 trial and pilots of both Hosts kept and not pooled, with s and n fixed again from the new pilots; the Claude Code main measurement on v0.4.1 recorded as stopped before its first run; Host versions, model and effort fixed for all arms, or every arm run again.

## Evidence links

`.local/spike-scan/.work/report-codex-why.md`, `report-trial-041.md`, `report-codex-pilot3.md`, `report-pilot-7.md` (under `.local/spike-scan/.work/`); `.local/c-perf/runs/codex-pilot-041b/`.

## Decided

Owner, 2026-12-24 (UI): A and F, not B to E; one version with removable-drives; new pilots and main measurements of both Hosts on it.

## Rejected alternatives

- Tool names or signatures in the instructions (D): server text in a trusted place, against D-24 (1) and D-14 (4).
- Definitions in search results (C): larger results in every Host; after S1, rarely needed.
- A hint to return only the result (B): the closest fit to the benchmark tasks.
- Changing the Host's deferral: Host settings stay as they are (D-24 (2)).
- A whitespace-only query refused: it would lose results that query finds today.

Results go to the PR body or the report, never here.

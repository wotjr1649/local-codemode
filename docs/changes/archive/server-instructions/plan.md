# Plan: The Gateway tells the Host what it is for
Status: draft

## Goal

Build and check the [spec](spec.md), then hand the release that carries it to the new pilots of perf-effect-proof.

## Files and order

1. `crates/codemode-gateway/src/tools.rs`: the fixed first line as a constant and `pub fn instructions(registration: &Registration, principal: &Principal) -> Option<String>`: `None` in H; in G the first line, plus the S1 second line over the registry's servers for which `decide(.., Target::Server(id))` allows. Unit tests of the spec table (eight servers exactly; none; `[]` and unresolved; H; 64 IDs of 32 characters).
2. `crates/codemode-gateway/src/server.rs` `get_info`: `.with_instructions(..)` when `instructions` gives text (`ServerConfig` is rmcp 3.13.0's `InitializeResult`); `initialize` and `discover` already take `get_info`.
3. `crates/codemode-gateway/tests/modes.rs`: G `initialize` 2025-11-25 and G `server/discover` 2026-07-28 carry equal `instructions`; H `server/discover` has none.
4. Vectors: add `instructions` to the expected initialize result of the eight 2025-11-25 G vectors that hold one: `g-discovery`, `g-display-and-closed`, `g-no-servers` (first line alone), `g-run-code`, `g-run-code-legacy-synth`, `initialize-identity-mismatch`, `initialize-proposes-2026`, `initialize-third-revision`. No H or 2026-07-28 vector holds a G initialize or discover result. The README: the D03 row and, after owner approval, the new hashes in §7. If v0.4.1 changes the version, the `serverInfo` version of the same vectors changes in that release's change; one approval round can cover both.
5. `docs/specs/gateway.md` §10.4: the bullet of the spec.
6. Model-free Codex check (approval; it starts the built Gateway, no Worker, and through its collection sweep may start the eight synthetic servers): a disposable root with the built executables and the S11 settings, a scratch `CODEX_HOME` that is not the owner's, `codex --no-daemon <S11 G arm arguments> debug prompt-input` under `tether`. Record whether the deferred namespace entry of `mcp__codemode` reads the first line, and the SHA-256 and byte count of that message, not its text. If the command needs a sign-in, the check is BLOCKED and reported; the owner's home is not used.
7. Claude Code: the S3 pre-run check of perf-effect-proof, without a model, records whether `/mcp` or `/context` shows the instructions; it is information, not a gate.
8. The new pilots of both Hosts, each with its own approval, after perf-effect-proof names the release (task 9) and that release exists.
9. Not edited here, for perf-effect-proof's own revision: the texts that tie its model runs to v0.4.0 or to "the next version" and must name the release with this change:
   - spec Goal: "every model run (S8.2, S8.3) measures the next version" (its "(v0.4.0)" names the latency "after" release, which stays);
   - spec S2, the releases bullet: "the next version for the "after", the pilot and the main measurement" (the "after" stays on v0.4.0, the pilot and main move), and the recording of hashes, description and call syntax "when the next version is released";
   - spec S8.2 and S8.3 headings "(next version, ...)"; spec S9: "on the next version (v0.4.0)";
   - spec S11 (on `perf/codex-batch`, not committed) names no version itself and follows S2, S8.2 to S8.4 and S9;
   - plan Goal, the Part B heading and items 10 and 11, Inputs "Part B: the released next version", Inputs "Part C: ... the v0.4.0 assets for G", Dependencies "Part C: ... the released v0.4.0";
   - intent Outcome: "the pilot and the main measurement run on the next version only"; Scope: "the pilot and the main measurement depend on the release of the next version".
   These stay, as records of the latency step run on v0.4.0: spec S8.1 ("in v0.4.0", "v0.4.0's `run_code`", "On v0.4.0", "v0.4.0's runtime cleanup"), plan item 4, intent Outcome on the 16 serial calls, and every Decided line.

## Git

Base `origin/main` 38902df, branch `fix/server-instructions`, worktree `.local/wt-instr`. Tasks 1 to 5 and these documents in one PR after design approval and an implementation decision; the release is its own question.

## Inputs and conditions

rmcp =3.13.0 (`InitializeResult::with_instructions`; `DiscoverResult::from_server_info` copies `instructions`). Codex rust-v0.180.0 source, read only, at the paths named in the intent and spec S6. Claude Code's MCP documentation as read on 2026-12-24 (server instructions loaded at session start, cut after 4,096 characters by default). Task 6: codex-cli 0.180.0 at a recorded path and a scratch home.

## Commands and expected assertions

- The three root commands and the three Gateway workspace commands of AGENTS.md: each exits 0, no warning, every test result with 0 failed.
- `tests/generations.rs` passes only with the approved hashes; before approval the changed vectors are not read.
- Task 6: `tether --timeout 120 -- codex ... debug prompt-input` exits 0 and the `mcp__codemode` entry carries the first line; `tether --list` shows the tree gone.

## CI

No CI runs on a PR in this repository; the commands above are run locally before the PR. No new job.

## Risks

- The model may still search for a downstream tool word only, or ignore the namespace line: only the pilot shows the effect, and the text is harmless if it does not help.
- Every G session's context grows by the text (226 characters with 8 servers; Claude Code at session start, Codex in the namespace line and in the loaded namespace description); it counts in G's tokens like any other part of the product.
- In default Codex it may make the nested call of `run_code` from `exec` more frequent (spec S6); not measured, excluded from claims.
- A Host that cuts below 2,370 characters drops trailing IDs.
- `search_tools` matches tool_id, title and description, not server IDs: a model that puts an ID into its query gets no items. Existing behavior, not changed here; a follow-up only if the pilot shows it.
- Undo: revert the PR; the vectors return to their recorded hashes.

## Dependencies

Design approval; an implementation decision; the owner's approval of the eight new vector hashes; the run approval of task 6; the release decision (v0.4.1, separate); perf-effect-proof's revision of the texts of task 9 and its approvals before the pilots.

## Evidence links

`.local/spike-scan/.work/cx-tool-check/src` (Codex rust-v0.180.0, sparse, read only); the first Codex pilot's records named by perf-effect-proof; `.local/spike-scan/.work/report-instr-design.md`.

## Decided

Owner, 2026-12-24 (UI): fix this first, then measure again with new pilots of both Hosts and then the main runs; design first, shown to the owner before anything is built; the release of v0.4.1 is a separate question.

## Rejected alternatives

- Downstream tool names or descriptions in the text: untrusted server text in a trusted place; also changes with every listing.
- New descriptions for the three tools: contract text, pinned and measured, and not needed since both Hosts read the instructions.
- Codex `direct_only_tool_namespaces` for `mcp__codemode` (tools loaded up front and kept out of `exec`): that is mode X, on hold (gateway §1), a Host setting, and no help for Claude Code.
- A cap with an omission marker: the settings limits keep the text at 2,370 characters, under both Hosts' limits.
- Instructions in H: not seen failing, not measured, other words needed.
- Every registered server, `allow: []` included: more than `search_tools` shows.

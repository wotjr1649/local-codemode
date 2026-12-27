# Plan: Partial matches in tool search
Status: draft

## Goal

Make spec S1 to S6 with AC1 to AC8 written failing first, update the contract, decisions and READMEs for v0.6.3, and hand the next measurement its rule; no other behaviour changes.

## Files and order

1. Preconditions: the owner's answers to intent's open questions and approval of these documents.
2. `crates/codemode-gateway/src/tools.rs`, tests first: AC1 to AC7 as new tests beside `hint_only_when_nothing_matches`, with a test constant for P next to `HINT`; AC8 changes one case of `search_matches_server_id_and_every_word`. Run them and see AC1, AC2, AC3, AC5, AC7 and AC8 fail on v0.6.2 (AC4 and AC6 pin what stays, so they pass before and after).
3. `tools.rs`, code: a constant `PARTIAL_HINT` (P) beside `NO_HIT_HINT`; in `search`, the distinct words once before the loop; per tool its count instead of `all`, keeping `(count, Hit)` for count ≥ 1 (and every tool when n = 0); after the loop, the tools with count n are `hits` as today; when there are none, n ≥ 1 and `incomplete` is empty, the tie class of the highest count becomes `hits` when it has 1 to `PAGE` tools and the result gets P, else H as today. Per-server sorting and `page` are unchanged. Comments say why (S1, S3).
4. `docs/specs/gateway.md` §10.4: the sentence of spec "Contracts changed".
5. `docs/specs/decisions.md`: D-36 (below).
6. Version 0.6.3 as the v0.6.2 version commit did (both `Cargo.toml`, both `Cargo.lock`, the release workflow, the test fakes, the version-bearing vectors and their README hashes, the plugin manifests), each new hash shown to and approved by the owner; README.md and README.ko.md: an "Upgrading to v0.6.3" line (a search with words that no tool holds all of returns the tools that hold the most of them, marked, when no server is missing and at most 20 tie; mode H unchanged; update the plugin and restart the Host sessions). The closed-changes list is the release change's.

### D-36 (draft row)

> 2026-12-xx, owner decision for v0.6.3: a `tools.search` with words that no allowed tool holds all of, with no `incomplete` member, returns the tools that hold the most distinct words of the query when at least one is found and at most 20 tie, on one page with the hint "No tool has every word of the query; these tools have the most of its words."; otherwise the no-hit hint as before. A query some tool matches, an empty query and a search with `incomplete` answer as in v0.6.2. Only allowed tools in `ready` entries count; nothing new is disclosed; no new limit. This amends [D-33](../../../specs/decisions.md#d-33) (3) and reverses part of a rejected alternative of fewer-retries ("every tool when nothing matches"). Reason: in the v0.6.2 main measurement 3 of 15 Codex G runs of H1 put a data word in the query, got the no-hit hint and lost a request, which left H1 G/O undecided. The `run_code` description, the instructions and mode H are unchanged. No effect is claimed before the next measurement. | [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode); design: [search-partial-match](spec.md)

## Commands and expected assertions

The three Gateway commands of AGENTS.md (`cargo fmt`, `cargo clippy`, `cargo test` with the Gateway manifest, target and target directory), run under `tether`, each exiting 0, every "test result" line with 0 failed. The root workspace's three commands only if the version change touches it (it does: the root `Cargo.toml` and `Cargo.lock`), each exiting 0. The failing-first run of step 2 is recorded with its failing test names in `.work/search-partial-match.md`.

## Release evidence

The release change decides; v0.6.2's rules apply. This is a Gateway-only change: no Worker, sandbox, relay or drive input changes, so the owner-run steps reuse their earlier evidence as v0.6.1 and v0.6.2 did, unless the Rust version or a Windows feature update changed, and the USB stick test is not run (owner, 2026-12-25). The Host smoke runs as before.

## The measurement that follows (named only)

A new change, with its own approval, written after this one is approved and before any run of v0.6.3: by next-measurement S1's listing gate a new attempt is a new version with new held-out tasks. Same pass rule (S1), same rounds (look 1 after 15 blocks, look 2 after 15 more for an undecided Host), both Hosts run at once as for v0.6.2. The new tasks are written without reference to H1's wording or this change's tests, and neither these documents nor that change states task answers. The same Gateway behaviour serves both Hosts.

## Git

Branch `docs/search-partial-match` from `origin/main` (7d783d9) in `.local/wt-console`, documents only. The implementation gets its own branch after approval. No commit, push or PR without the owner's request; the pre-commit privacy hook is never bypassed.

## Risks

- A partial answer can name a tool that does not do what the missing word asked; P says only that the answer is partial, so a model may still call it. The result of that call shows it, at the cost of a request, as H costs today.
- A weak word can return up to 20 unrelated tools where H was about 30 tokens; bounded by one page (S4).
- The next attempt may still leave Codex undecided for other causes; the estimate of intent is no claim, and the new tasks may show other misses.
- Without a model screen before the measurement, a regression in how models read P is found only by the measurement; a screen would need its own approval and must not use the measured tasks.
- Partial answers are off for a whole process while one registered server stays `failed` or `Busy` (spec S3): every search then carries `incomplete`, and a missed word costs a request as in v0.6.2.
- The CPU of a search can rise by up to the number of distinct words for queries that miss early; the worst case is today's (S5).

## Rejected alternatives

Those of spec S7; a change of the `run_code` description (costs every request); paging a partial set (adds a second answer kind to the cursor rule for answers that weak words dominate).

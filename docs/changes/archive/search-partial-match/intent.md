# Intent: Partial matches in tool search
Status: draft

## Problem

The v0.6.2 main measurement ([next-measurement](../../next-measurement/spec.md) S1, 15 runs per cell, look 1) left Codex undecided on one comparison: Claude Code passed 12 of 12 comparisons, Codex 11 of 12. Codex H1 against direct calls (O) is R = 1.0517, 98% interval 0.9605 to 1.1515, bound 1.05.

- 12 of the 15 Codex G runs of H1 took two `run_code` calls, a search and a call (about 15,690 total tokens, 0.99 of O). The other 3 put the item code the task names into the search query (`<item code> <tool_id> <one word of its description>`, the two words in either order), got no item and the no-hit hint of [fewer-retries](../fewer-retries/spec.md) S3, searched again with one word, then called: three calls, about 21,100 tokens (1.33 of O). The tool held every other word of the query.
- Look 2 cannot pass this Host: even with no such miss in its 15 more runs, the best upper bound is about 1.0625 (O at its 15 runs, S1), above 1.05 (`.local/spike-scan/.work/report-ledger-nm062.md`). By S1 a new attempt is a new version with new held-out tasks.
- The no-hit hint did its job (each run searched again correctly), but the request it costs is the whole loss. The hint cannot save the request; only the first answer can.

Per-run calls: `.local/spike-scan/.work/h1-062.out` (H1, H2). Code: `crates/codemode-gateway/src/tools.rs` `async fn search`. Contract: [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode).

## Outcome

When no allowed tool holds every word of a query, `tools.search` returns the tools that hold the most of its words instead of nothing, marked as such, so a word that names data rather than the tool (an ID, a date, a value) no longer costs a request. A query that some tool matches in full answers exactly as today, byte for byte. Both Hosts get the same behaviour; the `run_code` description does not change.

## Affected users and systems

The Gateway's in-code `tools.search` in mode G, both Hosts. Mode H, `tools.describe`, `tools.call`, the Worker, the sandbox, the IPC and the relay are unchanged.

## Constraints

- Byte-for-byte: a query with no word, a query some tool matches in full, and a search with an `incomplete` member answer as in v0.6.2.
- Only allowed tools in `ready` catalog entries count; the same sanitized fields; nothing new is disclosed (gateway §10.4 denial table).
- No new limit unless needed; the answer stays within today's page size.
- Not tuned to the measured task: the rule is general and its tests use synthetic tools and words only.
- This reverses part of one rejected alternative of fewer-retries, spec line 63 ("Any-word matching, ranking, or every tool when nothing matches: they change what a query means; S3's hint is enough for the recorded cases"): the v0.6.2 measurement is new evidence that the hint is not enough, and the change touches only the answer that today is the hint, so a query that matches keeps its meaning.

## Decisions

Settled in the [spec](spec.md) S1 to S6 with reasons: the best match is the tie class of the most distinct words, at most one page; a partial answer carries its own `hint`; with `incomplete` nothing changes; no new limit.

## Open questions

1. Version (owner): this change ships as v0.6.3 and v0.6.2 stays unpublished (recommended: the measurement rule needs a new version, and v0.6.2 alone adds nothing a user needs before v0.6.3), or v0.6.2 is published on its own first.
2. The partial hint text (owner): "No tool has every word of the query; these tools have the most of its words." (recommended, spec S2), or none (no text cost, but the model cannot tell a partial answer from a full one).

## Expected effect (estimate, no claim)

Had the 3 missed Codex H1 runs taken two calls, the cell's mean would have been about 0.99 of O, and with no bimodal runs its interval would be far narrower (the two-call runs differed by a few tokens). Each partial answer costs its hint, about 27 tokens in Claude Code and 16 in Codex (scaled from fewer-retries' 87-character estimate), only in that result and the requests that carry it. A full-match search costs nothing more. No effect is claimed before the next measurement, which uses new held-out tasks.

## Acceptance criteria

Spec AC1 to AC8 pass as tests written failing first; every existing test and golden vector passes unchanged except the one named in spec AC8 and the version-bearing vectors of the release; the three Gateway commands of AGENTS.md exit 0.

## Scope, exclusions, dependencies and permissions

- In: `crates/codemode-gateway/src/tools.rs` (search and its tests), [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode), a [decisions](../../../specs/decisions.md) row, README.md and README.ko.md upgrade lines, the version 0.6.3.
- Out: the `run_code` description, `tools.describe`, mode H, the Worker, ranking across tie classes, stemming or fuzzy matching, the measurement itself (its own change and approval).
- Depends on: the owner's answers to the open questions and approval of these documents. No real MCP server, no Native run, no publication is authorized by this draft.

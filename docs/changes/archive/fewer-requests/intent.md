# Intent: Fewer requests before run_code
Status: draft

## Problem

In the Codex pilot of [perf-effect-proof](../../perf-effect-proof/intent.md) on v0.4.1 (codex-cli 0.180.0, gpt-6.1-sol, high), a G run made 5 to 8 model requests where Native made 3 or 4, and every extra request carries the whole context again. Beyond the one `tool_search` that Codex needs to load a deferred MCP tool, the extra requests come from our own fixed text: the Gateway's instructions, the only text of ours that Codex shows before a tool is loaded, name `search_tools` and `get_tool_definition` first ("search_tools and get_tool_definition find their tools"), so the model loads them first, in pieces, and calls them as Host operations before `run_code`. That `tools.search` and `tools.describe` work inside the code is said only in the `run_code` description, which the model sees after loading `run_code`. In one run the query "s1 dataset" found nothing, because `search_tools` matches the whole query as one substring of tool_id, title or description and never the server ID, which cost another request.

## Outcome

- The instructions and the `run_code` description say that `run_code` alone is enough and that `tools.search`, `tools.describe` and `tools.call` work inside it; `search_tools` and `get_tool_definition` are described as their Host-side forms, for a look before writing a script ([spec](spec.md) S1, S2).
- `search_tools` and `tools.search` match the server ID too, and a query of several words matches when each word is found ([spec](spec.md) S4).
- The tools stay as findable as in v0.4.1, where Codex found the Gateway on the first `tool_search` in 12 of 12 G runs and Claude Code by one `select:` query in 6 of 6 ([spec](spec.md) S3).

## Affected users and systems

Mode G sessions in both Hosts: the instructions, the three G tool descriptions and the search rule in `crates/codemode-gateway/src/tools.rs`; [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode); [decisions](../../../specs/decisions.md) (D-24 (1) amended); the golden vectors that pin these texts. Mode H is unchanged.

## Constraints

- No text from a server, repository or tool output in the instructions or descriptions (AGENTS.md Boundaries; D-24 (1)); facts only, no instruction to prefer the Gateway over other tools.
- The first line is at most 250 characters with no line break (Codex shows only that); the server ID line stays as it is.
- True for every setting in mode G, and for both Hosts. No word of the benchmark tasks.
- The search limits (query 1 to 256 characters, 20 items a page, cursor) and the result order stay; a query that finds a tool today still finds it.
- No isolation, Broker, budget or Host setting change. Documents only until approved; no build or run now.

## Decisions

Owner, 2026-12-24 (UI): take candidates A (texts) and F (search rule) of the v0.4.1 analysis, not B (a hint to return only the result), C (definitions in search results), D (tool names in the instructions) or E (a shorter call ledger); release A and F with [removable-drives](../removable-drives/intent.md) as one version; then new pilots and main measurements of both Hosts on that version.

Proposed with this design: the exact texts of spec S1 and S2; a query of whitespace only matches every allowed tool (spec S4), so that no query loses a result; no new limit for the number of words.

## Open questions

None.

## Acceptance criteria

- AC1: in mode G the instructions are exactly the text of spec S1: first line 247 ASCII characters with no line break, naming `run_code`, `search_tools`, `get_tool_definition`, `tools.search`, `tools.describe` and `tools.call`; the server ID line unchanged; none in H.
- AC2: the three G tool descriptions are exactly the texts of spec S2.
- AC3: the findability rules of spec S3 hold: the three tool names are unchanged and in the first line, and no description but `run_code`'s holds `run` or `code`.
- AC4: none of the four texts holds a benchmark task word (spec S3).
- AC5: on the Host path and in code, "s1 dataset" finds `dataset` of `s1`, word order does not matter, a server ID alone finds that server's allowed tools, a word found nowhere gives no item, results keep their order and paging.
- AC6: every query that finds a tool under the v0.4.1 rule still finds it; a denied or unknown tool is never found.
- AC7: only the vectors named in the plan change; every other vector keeps its hash, and sends and starts stay the same.
- AC8: no effect is claimed before the new pilots; the v0.4.1 pilots stay on record and are not pooled.

## Scope, exclusions, dependencies and permissions

In: the texts, the search rule, their tests, vectors, gateway §10.4 and a decisions entry. Out: candidates B to E; mode H; Host settings; the measurement documents, which change in their own perf-effect-proof revision (plan Dependencies). Depends on the removable-drives change for the release. Building, the vector hashes, the release and every model run need the owner's approval.

# Intent: The Gateway tells the Host what it is for
Status: draft

## Problem

In the first Codex pilot of [perf-effect-proof](../../perf-effect-proof/intent.md) (spec S11, codex-cli 0.180.0), 2 of the 6 G runs (T3, T1) gave a wrong answer because the model never found the Gateway's tools: its `tool_search` queries ("+s1 dataset", "mcp__codemode", "dataset") came back empty and it gave up. 3 of the 4 right G runs also began with empty searches. `run_code` itself did not fail.

Codex defers MCP tools and lists the Gateway to the model only as "Deferred tool namespaces: - mcp__codemode", with no description. Read from the rust-v0.180.0 source: the namespace description is the server's `instructions` from the initialize result (`codex-mcp/src/rmcp_client.rs` lines 1189 and 1448); the model sees its first line, at most 250 characters (`core/src/context/world_state/tools.rs`); and the whole text joins the search text of every tool of that server (`core/src/tools/handlers/mcp.rs` line 773), over which `tool_search` ranks with BM25. The Gateway sends no instructions (`crates/codemode-gateway/src/server.rs` `get_info`), and its three tool descriptions name no server. So in O and Native the server names s1 to s8 are in the search text (as server names), while in G no word of them is, and a query naming a server finds nothing.

## Outcome

- In mode G the Gateway's initialize and `server/discover` results carry instructions: a first line that says what the Gateway is, that the user's MCP servers are reached through it and that `run_code` calls them, then the IDs of the servers this process may use ([spec](spec.md) S1, S2).
- Codex then shows "mcp__codemode: <that first line>", and a query naming a registered server matches the Gateway's three tools; Claude Code loads the text at session start.
- The pilots of both Hosts are run again on the release that carries it. The first pilot stays on record as it was, with its two wrong answers.

## Affected users and systems

The Gateway's initialize (2025-11-25) and `server/discover` (2026-07-28) results in mode G; the golden vectors that pin them; [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode); the model context of every G session in both Hosts (226 characters with 8 servers); the version that perf-effect-proof names for its model runs (listed in the spec, edited by its own revision).

## Constraints

- Facts only: no praise and no instruction to prefer the Gateway over other tools.
- Only names from the user's settings. Nothing a server sends (tool names, titles, descriptions, its own instructions) goes in: that is untrusted text, and the instructions are a trusted place (AGENTS.md Boundaries; gateway §10.4).
- Never more names than `search_tools` could show the same process.
- `initialize` and `server/discover` stay as fast as now and start no server.
- The descriptions of `search_tools`, `get_tool_definition` and `run_code` are contract text and stay unchanged.
- No model turn, Gateway or Worker start, or Host configuration change without owner approval.

## Decisions

Owner, 2026-12-24 (UI): fix this first, then measure again (new pilots of both Hosts, then the main runs); this change is designed first and the owner sees the design before anything is built; the release of v0.4.1 is a separate question.

Proposed, for the owner with this design: mode G only, H unchanged (spec S3); no cap of the Gateway's own, since the settings limits keep the text under both Hosts' limits (spec S4); the three tool descriptions unchanged (spec S5).

## Open questions

None beyond the proposals above.

## Acceptance criteria

1. A G `initialize` (2025-11-25) and a G `server/discover` (2026-07-28) carry the spec S1 text for the start's servers, byte for byte; an H session carries no instructions.
2. The text names exactly the servers that `decide(Server(id))` allows, in ID order, and holds no text from a server.
3. 64 server IDs of 32 characters give one text of at most 2,370 characters with every ID; the first line is 163 characters on its own line.
4. Building the text sends nothing downstream and starts nothing: the changed vectors keep their `downstream_sends` and `synth_starts`.
5. Tool lists and descriptions, capabilities, `serverInfo` and every vector other than the eight named in the plan stay byte for byte.
6. Without a model, `codex debug prompt-input` of codex-cli 0.180.0 lists `mcp__codemode` with the first line.
7. No effect on task success is claimed before the new pilot.

## Scope, exclusions, dependencies and permissions

In: the instructions text, its unit tests, the changed vectors, gateway §10.4, the model-free Codex check. Out: `search_tools` matching server IDs, modes H and X, the nesting of `run_code` in default Codex, Host configuration, the release and its version, the edits of perf-effect-proof (listed in the spec), any model run. Needs owner authority for the design approval, the implementation decision, the new vector hashes, the model-free Codex check (it starts the built Gateway and the synthetic servers) and each pilot.

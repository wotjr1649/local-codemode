# Intent: Fewer tokens per use
Status: draft

## Problem

The records of v0.5.0 in both Hosts (the Claude Code pilot and main measurement, the Codex trial and pilot; codex-cli 0.180.0, Claude Code 2.1.358) show seven costs of our own that a G run pays and O and Native do not, and on some tasks G used more tokens than O or Native:

- Both Hosts defer MCP tools, so every G run makes one Host search request before `run_code` (Claude Code `ToolSearch`, Codex `tool_search`), each carrying the whole context again (about 5k tokens on these tasks).
- The `run_code` description does not say what `tools.call` returns. In 38 of 66 Claude Code sessions the first script returned raw replies to learn their shape and a second run did the work.
- Every result carries the run's call ledger (about 165 characters a call), also when nothing went wrong.
- Scripts return downstream replies whose text block repeats their `structuredContent` (in the Codex T3 runs 52% of the raw reply characters were such copies).
- When a result has `structuredContent`, both Hosts give the model only its JSON: in Claude Code (2.1.357 and 2.1.358) all 120 recorded `run_code` results were exactly that JSON, with neither the text block nor `_meta`; Codex does the same by its source and in one recorded failure. So what we put only in the text block never reaches the model: the fixed first line of a failure, the `pending` and `unavailable` lines of `search_tools`, and the blocks a script returns with `tools.result`.
- In the Codex main measurement every G run that searched in a run of its own then described in another run (T1 27, T3 67 and T7 57 of 70 each), one request more each time, where the Host's code mode gives a tool's name and declaration in one result (opt-8).
- Two Host tools, `search_tools` and `get_tool_definition`, do from the Host what `tools.search` and `tools.describe` do in a run. No Codex G run and 2 of 60 Claude Code G runs used them, Codex carries their definitions in every request once `run_code` loads up front (about 0.9 KB of 1,883 bytes), and the Hosts show them differently (deferred in Claude Code, loaded in Codex).

Some of what the long description says is needed only when something fails, and the failure results do not say it.

The owner asked on 2026-12-24 that a model use the Gateway by itself, without the prompt naming it. The first line of the instructions (D-26) says how to use the tools, not when, and S200 begins with "Runs JavaScript", which says nothing of the registered servers and reads like a general code runner.

## Outcome

- `run_code` is loaded with the first request in both Hosts and its description is the short fixed text S200 ([spec](spec.md) S1, S2).
- The first line of the instructions says when to use `run_code`: a task that needs data or an action of a server the user registered, also when no server is named, and not work that needs none ([spec](spec.md) S1).
- A failed run says in its result what the model needs to go on, in six cases with a specific text, and, when a call ran or may have run, that those calls need checking before a new run ([spec](spec.md) S4).
- A run whose calls all returned a result shows the model its value only; the ledger stays visible whenever a call was refused, failed or has an unknown outcome ([spec](spec.md) S3).
- Nothing reaches the model twice ([spec](spec.md) S5), and everything a result holds for the model is where both Hosts show it ([spec](spec.md) S6).
- The README says what a session that never uses the Gateway pays and how to avoid it ([spec](spec.md) S7).
- Mode G lists `run_code` alone, so both Hosts show the same one tool from the first request; a call of `search_tools` or `get_tool_definition` gets the unknown-tool error, and `tools.search` and `tools.describe` stay in a run ([spec](spec.md) S11).
- Each `tools.search` item carries the tool's declaration in a short form of at most 1 KiB, so that a model that searched can call without a describe run ([spec](spec.md) S10).

## Affected users and systems

Mode G sessions in both Hosts: `crates/codemode-gateway` (`src/tools.rs`, `src/ts.rs`, `src/run.rs`, `src/server.rs`, `src/guard.rs`), the Codex plugin manifest `plugins/local-codemode/.codex-plugin/plugin.json`, their tests and golden vectors, [gateway](../../../specs/gateway.md) §1, §3, §10.4, §10.6, §10.8, §11.4, §11.6, §11.7 and §11.9, [conformance](../../../specs/conformance.md) N10-05, [workspace](../../../specs/workspace.md) §1, [decisions](../../../specs/decisions.md), README.md and README.ko.md. Mode H, the core, the Worker, the IPC, the reserved in-code route names and Claude Code's `.mcp.json` do not change; other plugins and MCP servers registered with a Host are not involved.

## Constraints

- Fixed product text only: nothing from a server, repository or tool output goes into a description, instruction or message, and nothing grants or widens a permission (AGENTS.md Boundaries; D-24 (1)).
- A tool's reply reaches the script unchanged (gateway §11.5); the Host/in-code parity of discovery results stays (gateway §11.6).
- No new setting or option; the product changes no Host setting; no hook adds text.
- This change touches no core or Worker source and not the root `Cargo.lock`; the judgement on the owner-run steps ([D-20](../../../specs/decisions.md#d-20), [D-23](../../../specs/decisions.md#d-23)) for the version is the release change's.
- No word of the benchmark tasks in any new text (fewer-requests S3).
- The first line of the instructions stays one line of at most 250 characters (Codex shows no more of a deferred server), names `run_code`, `tools.search`, `tools.describe` and `tools.call`, and invites no use that needs no registered server.
- Documents only until approved. Nothing is built or run now; the Codex main measurement on this PC stays undisturbed and unseen.

## Decisions

Owner, 2026-12-24 (UI and chat), all for the next version: (1) `run_code` is visible from the first request in both Hosts with the short text S200; the other two tools stay behind the Host's search where the Host allows it. (2) Details come only in the error that needs them, never with every request; the six error texts are improved. (3) The ledger of a run that ended without a problem is not shown to the model. (4) Nothing is sent twice. Goal: total tokens below 1.0 times direct MCP and the Host's own code mode on every task, the upper end of the interval included. A hook that puts the text in was examined and is not used. Owner, 2026-12-24: a model should use the Gateway by itself, without the prompt naming it; the automatic-use test runs on this version's candidate. Owner, 2026-12-24 (selection UI): the final texts are the instructions' first line (which amends D-26 (1)), the `run_code` description of 332 characters and the closing sentence on calls that ran or may have run, as spec S1 and S4 give them; Codex's `omit_tools_from` is `["deferred"]`. Owner, 2026-12-24 (UI): the model-free Host check of [plan](plan.md) step 1 runs right after the Codex main measurement, before these documents are approved; it ran on 2026-12-24 and both keys stay ([spec](spec.md) S2). Owner, 2026-12-25 (selection UI): every item of `tools.search` and `search_tools` carries the tool's TS declaration, with a cap per item ([spec](spec.md) S10); this amends D-14 (4). Owner, 2026-12-25 (selection UI): `search_tools` and `get_tool_definition` leave mode G's tools/list and call routes entirely; `tools.search` and `tools.describe` in a run stay as they are, with S10; mode H is unchanged; no plugin key for it ([spec](spec.md) S11). Reason: both Hosts must behave the same, and the installer already refuses a PC that cannot run `run_code` (its OS check before placement), so the two Host tools give nothing. This replaces the last clause of (1) above and the Host-side forms of D-26 (1). Accepted by the lead, and shown to the owner at approval: the search form without the JSDoc block and the marker text (S10).

Proposed with this design: the advertised schema of S1 (without `input` and `minimum`, both still handled as today); the good-run ledger in `_meta` (S3); exact text copies removed at the Host result only, never at the script (S5); no structuredContent beside `tools.result` blocks (S3); `tools.search` replies whose text block holds the same JSON as `structuredContent`, and failure text blocks that keep their three lines with the S4 message first (S3, S6); the six texts and their order (S4); the search form of `ts` without the JSDoc block that repeats the item's description, the 1,024-byte cap and its marker text (S10).

## Open questions

None.

## Expected effect (estimate, no claim)

Recomputed with spec S10 and S11 from the v0.5.0 main runs (Claude Code 180, Codex 480; opt-8), with the sizes of plan step 1: Claude Code `run_code` 224 tokens, less about 24 for the two names that leave its deferred list; Codex 1,883 bytes for the three tools of that time, about 1.0 KB without the other two (spec S7), taken as about 240 tokens less about 50 for the deferred list it leaves, so 190 a request in place of 390 (260 gives the same chance). Assumed: each run behaves as recorded except that the search request goes and, with S10, a run that searched in a run of its own skips its describe run; the ledger and copy rules of spec S3 and S5; S200's last sentence changes nothing. Chance to pass: next-measurement's two looks (15 and 30 runs a cell) by resampling these runs, T1, T3 and T7 only; its held-out tasks can only lower it.

| Host | G/O T1 · T3 · T7 | G/Native T1 · T3 · T7 | Chance to pass (at the first look) |
|---|---|---|---|
| Claude Code | 0.620 · 0.834 · 0.677 | 0.394 · 0.604 · 0.708 | about 1.0 (0.74) |
| Codex | 0.743 · 0.591 · 0.178 | 0.826 · 0.721 · 0.700 | 0.99 (0.91) |
| Codex, if half of those runs still describe | 0.791 · 0.637 · 0.192 | 0.879 · 0.779 · 0.755 | 0.87 (0.48) |
| Codex without S10 | 0.836 · 0.705 · 0.198 | 0.929 · 0.861 · 0.778 | 0.50 (0.12) |

S11 takes about 0.6k, 0.8k and 0.8k tokens off a Codex G run of T1, T3 and T7 and about 0.05k to 0.07k off a Claude Code run; with the two tools kept, Codex's chance was 0.97 (0.85). S10 does not change Claude Code's T tasks, whose recorded first scripts already described and called together.

## Acceptance criteria

- AC1: in mode G the first line of the instructions, the `run_code` description and its input schema are exactly the texts of spec S1, and `run_code`, the only G tool, carries the `_meta` key `anthropic/alwaysLoad`; the server ID line is unchanged; mode H sends no instructions and is unchanged.
- AC2: the Codex plugin entry carries `omit_tools_from` `["deferred"]`; Claude Code's `.mcp.json` is unchanged.
- AC3: plan step 1 recorded, for each Host, whether `run_code` is in the first request without a search; a key that step 1 refutes is not shipped (spec S2). Recorded on 2026-12-24: both keys kept.
- AC4: after a good run the model-visible part is `{"value": V}` only and the ledger is in `_meta` (spec S3).
- AC5: after a run with a refused, failed or unknown call, and after a failed run, `codemode.run` is visible; a failed run carries `codemode.message` by the table of spec S4, with its closing sentence where S4 says, and its text block keeps three lines with that message first.
- AC6: blocks returned with `tools.result` reach the model in both Hosts (spec S3, S6).
- AC7: exact text copies leave the value at the Host result only; the script gets every reply unchanged; nothing else is removed (spec S5).
- AC8: a `tools.search` reply names pending and unavailable servers inside its JSON (spec S6).
- AC9: the Host smoke shows what each Host gave the model for the four result forms (plan, Host smoke).
- AC10: README.md and README.ko.md state the cost of an unused session and how to avoid it (spec S7).
- AC11: only the vectors named in the plan change, each new hash approved by the owner; this change touches no core or Worker source and not the root `Cargo.lock`.
- AC12: no effect is claimed before the next measurement, whose needs are handed to its own change, next-measurement (plan Dependencies).
- AC13: every `tools.search` item carries `ts` in the search form and cap of spec S10; matching, order, paging, `incomplete` and sends stay as they are.
- AC14: mode G lists `run_code` alone in both revisions; a G call of `search_tools` or `get_tool_definition` gets JSON-RPC `-32602` "unknown tool" with no catalog read, link start or send; in-code discovery and mode H keep their behaviour, an H `search_tools` call now admitted in the Direct class (spec S11).

## Scope, exclusions, dependencies and permissions

In: the texts, the loading keys, the `run_code` Host result, the search JSON and its declarations, the removal of the two Host discovery tools from mode G, their tests and vectors, the contract texts, a decisions entry and the README sentences. Out: the server ID line of the instructions; renaming the reserved in-code route IDs; a per-server purpose in the settings; mode H; the core, Worker and IPC; in-code `tools.describe` returning `ts` only (opt-3 e1) and replies changed before the script (opt-3 e3); the full definition or the description block in search results; a plugin key that hides tools; a SessionStart hook; mode X; the next measurement, which is its own change (next-measurement). Building, the Host check, the vector hashes, the Host smoke, the release and every model run need the owner's approval.

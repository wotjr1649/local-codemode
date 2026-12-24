# Spec: The Gateway tells the Host what it is for
Status: draft

## Goal

In mode G the Gateway sends MCP server instructions that say what it is and name the user's servers it reaches, so that a Host which defers MCP tools can find the Gateway's tools by a server name ([intent](intent.md)).

## Rules

### S1. The text

In mode G, `instructions` is exactly:

```text
local-codemode gateway to the MCP servers the user registered: search_tools and get_tool_definition find their tools, and JavaScript passed to run_code calls them.
Registered servers (server_id): <id>, <id>, ...
```

- The first line is fixed: 163 ASCII characters, no line break inside, so a Host that shows only a first line (Codex: at most 250 characters) shows it whole.
- The second line follows one line feed when at least one server qualifies (S2): `Registered servers (server_id): `, then the IDs in ID order (the registry's order), separated by `, `. With no qualifying server the text is the first line alone. No line feed at the end.
- With the eight synthetic servers of perf-effect-proof the Host receives `"local-codemode gateway to the MCP servers the user registered: search_tools and get_tool_definition find their tools, and JavaScript passed to run_code calls them.\nRegistered servers (server_id): s1, s2, s3, s4, s5, s6, s7, s8"` (226 characters).
- Nothing else goes in: no tool name, title, description, `serverInfo` or instructions of a server, no catalog state (pending, failed), no count, no command, argument, URL, environment or header value, path, Host name or version.

### S2. Which names

- Exactly the servers of the start's registry snapshot that the decision of [gateway §10.5](../../../specs/gateway.md#105-broker-decision) allows as `Server(id)`: effective (the global servers plus the matched repository's) and with an `allow` other than `[]`. A server with an unresolved reference stays, as `search_tools` names it in its `pending` or `unavailable` lines; a server with `allow: []` is left out, as `search_tools` skips it. So the text never names a server that `search_tools` could not name in the same process.
- IDs come only from the user settings file and match `[a-z0-9-]{1,32}` ([gateway §10.2](../../../specs/gateway.md#102-settings-profiles-and-registration)): no space, line break, quote or punctuation other than `-`. An ID can spell words (`ignore-rules`), but only the user writes it, with the trust of the command line it registers; no repository file, server, tool output or Worker can add or change one.

### S3. When and where

- Mode G only. Mode H sends no instructions, as today: each H tool is listed under `<server_id>__<tool_id>` with the server's own description, H was not seen failing and is not measured, and its text would need other words (no `run_code`). Mode X does not exist (gateway §1, on hold).
- The text is built from the registration and the effective mode, both fixed before the Gateway is built: with `--host` from its value, without it from the first client identity, read before the session is built ([gateway §10.3](../../../specs/gateway.md#103-start-mode-hints-and-host-identity)); the text itself names no Host. `get_info` carries it, so `initialize` (2025-11-25, `InitializeResult.instructions`) and `server/discover` (2026-07-28, `DiscoverResult.instructions`, which rmcp 3.13.0 copies from `get_info`) carry the same bytes. A 2026-07-28 Host that never sends `server/discover` gets no instructions; that revision has no other place for them.
- Building it reads no file, starts no link, reads no catalog, waits for nothing and sends nothing; `initialize` and `server/discover` keep their sends and starts.
- Settings changed while the process runs: the text describes the snapshot this process serves, like every Broker decision ([gateway §12.2](../../../specs/gateway.md#122-settings-origin-and-format-selection): editing the file does not change a running snapshot). The new set shows from the next Gateway process, a new Host session.

### S4. Size

At most 64 servers with IDs of at most 32 bytes: the text is at most 163 + 1 + 32 + 64 × 32 + 63 × 2 = 2,370 ASCII characters. Claude Code's current documentation (MCP page, read 2026-12-24) loads server instructions at session start and cuts them after 4,096 characters by default (`CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH` changes that). Codex 0.180.0 shows the first line up to 250 characters and puts the whole text into the search text and the namespace description (bounded at 512 KiB). No ID is ever left out, so there is no cap or omission marker of the Gateway's own. A Host that cuts shorter (earlier Claude Code versions were reported to cut at 2,048 characters) loses only trailing IDs; the first line comes first.

### S5. Tool descriptions

`search_tools`, `get_tool_definition` and `run_code` keep their descriptions. Codex puts the instructions into the search text of each of the three tools and Claude Code loads them at session start, so the server names reach both Hosts without changing contract text that the J3 test and the vectors pin and that the measurements record.

### S6. Default Codex

In default Codex (`code_mode_only`), MCP tools are nested in `exec`. Read from the same source: `exec`'s description gives each namespace whose nested tools it lists a header `## mcp__codemode` followed by the whole instructions (`code-mode-protocol/src/description.rs`), and `tools.tool_search` inside `exec` ranks over the same search text (`core/src/tools/handlers/tool_search.rs`, `search_code_mode`). So there too the model reads that `run_code` calls the user's servers, and it calls `run_code` from inside `exec`: the nesting that gateway §1 excludes from claims. The text neither makes nor removes that nesting; it may make it more frequent. The nesting question is not part of this change.

### S7. Claims

The change is likely to help the G arm find its tools; that is not proven until the new pilot. A search by a downstream tool word alone (`dataset`) still matches none of the three tools, by design: tool names are server text. The first pilot stays on record unchanged.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC1, AC2: text and names | `src/tools.rs` unit tests | registrations: s1 to s8; none; one `allow: []` and one unresolved; mode H | the S1 text with the IDs of S2 in ID order; the first line alone; the `[]` server left out, the unresolved one kept; H gives none | a server name from a listing, a value, a Host name |
| AC1: both revisions | `tests/modes.rs` | G `initialize` 2025-11-25, G `server/discover` 2026-07-28, H `server/discover` | equal `instructions` in both G results; none in H | a difference between the revisions |
| AC3: size | `src/tools.rs` unit test | 64 IDs of 32 characters | at most 2,370 characters, every ID present, first line 163 characters with no line break | an omitted ID, a cut |
| AC4, AC5: vectors | `tests/generations.rs` | the eight changed vectors (plan) and all others | only `instructions` added to the G initialize results; `downstream_sends`, `synth_starts` and every other vector unchanged | a test reading a vector before its hash is approved |
| AC6: Codex sees it | model-free check (plan task 6) | codex-cli 0.180.0 `debug prompt-input`, G arm of S11, scratch home | `mcp__codemode` listed with the first line; hash and bytes recorded | a model turn; the owner's Codex home or configuration |
| AC7: no claim | review of the results | the new pilot | effect stated only from the new pilot, first pilot kept | a claim from this design or from the model-free check |

## Contracts changed

[gateway §10.4](../../../specs/gateway.md#104-tools-per-mode) gets one bullet. In `docs/specs/gateway.md`, insert it after the `run_code` item of the G tool list and before the bullet "H lists one tool per tool that is allowed":

```text
- Server instructions (G only): the `initialize` result (2025-11-25) and the `server/discover` result (2026-07-28)
  carry `instructions`, built at start from the registry snapshot and the mode with no read, start or send: the first
  line
  "local-codemode gateway to the MCP servers the user registered: search_tools and get_tool_definition find their tools, and JavaScript passed to run_code calls them."
  and, when at least one effective server has an `allow` other than `[]` (the §10.5 decision allows `Server(id)`),
  a line feed and "Registered servers (server_id): " followed by those server IDs in ID order, separated by ", ".
  Nothing else goes in: no tool name, title, description or other text from a server, no catalog state, value, path or
  Host name. With at most 64 IDs of at most 32 bytes the text is at most 2,370 ASCII characters, and no ID is left out.
  It describes the running snapshot; a settings change shows from the next process (§12.2). H sends no instructions.
```

The vectors README (`crates/codemode-gateway/tests/vectors/README.md`): the D03 row names `instructions` in G next to the Gateway identity, and §7 gets the new hashes once the owner approves them.

## Preservation

Tool lists, the three descriptions, capabilities, `serverInfo`, the negotiated revisions, the H results and every send and start stay as they are: the unchanged vectors keep their hashes, and the changed ones differ only by the added `instructions` member. The Broker decision and its inputs do not change.

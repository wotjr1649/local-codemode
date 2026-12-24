# Spec: Fewer requests before run_code
Status: draft

## Goal

The Gateway's fixed texts send the model to `run_code` first, and `search_tools` finds a tool by server ID and by several words, so that a G run needs fewer requests before its code runs ([intent](intent.md)).

## Rules

### S1. Instructions

In mode G, `instructions` is exactly the first line below, then, as now, one line feed and `Registered servers (server_id): ` with the allowed server IDs in ID order, separated by `, `, when there is at least one (gateway §10.4):

```text
local-codemode gateway to the MCP servers the user registered: run_code alone is enough; in its JavaScript, tools.search, tools.describe and tools.call find and call their tools. search_tools and get_tool_definition do the first two from the Host.
```

247 ASCII characters, no line break. With the eight servers of perf-effect-proof the text is 310 characters (226 now); at the settings limits (64 IDs of 32 bytes) at most 2,454 (2,370 now), under Claude Code's 4,096 and Codex's 250 for the first line. Mode H sends none.

### S2. Tool descriptions

`search_tools`:

```text
Searches the allowed tools; a tool matches when each word of the query is in its server_id, tool_id, title or description (case-insensitive); 20 at a time. The Host-side form of tools.search, for a look before writing a script.
```

`get_tool_definition`:

```text
Returns the definition of one allowed tool, with its TS declaration. The Host-side form of tools.describe, for a look before writing a script.
```

`run_code`: the first two sentences of today's text are replaced by the first three below; the rest, from "All three return Promises;", is unchanged:

```text
Runs JavaScript in an isolated Worker with no file, network or process access; this tool alone finds and calls the allowed tools. Each call gets a fresh JavaScript runtime. In one run, tools.search(query) and tools.describe(server_id, tool_id) find them and await tools.call(server_id, tool_id, args) calls them.
```

| Text | Old | New | Removed words and what is lost |
|---|---|---|---|
| Instructions, first line | "local-codemode gateway to the MCP servers the user registered: search_tools and get_tool_definition find their tools, and JavaScript passed to run_code calls them." (163 B) | S1 (247 B) | "search_tools and get_tool_definition find their tools": the two tools lose the first place, which is the point, and the verb "find" for them. "JavaScript passed to run_code calls them": "passed to" (the `code` argument says it). |
| `run_code` | "Runs JavaScript in an isolated Worker with no file, network or process access. Each call gets a fresh JavaScript runtime. Call allowed tools with await tools.call(server_id, tool_id, args); tools.search(query) and tools.describe(server_id, tool_id) discover them. …" (814 B in all) | S2 (863 B) | "Call allowed tools with": nothing ("allowed" moves to the first sentence). "discover": the word (no recorded query used it). |
| `search_tools` | "Searches the allowed tools by tool_id, title and description (case-insensitive), 20 per page." (93 B) | S2 (227 B) | "20 per page": the word "page", a benchmark task word; `cursor` and `next_cursor` keep paging. |
| `get_tool_definition` | "Returns the definition of one allowed tool." (43 B) | S2 (142 B) | None. |

### S3. Findability and wording rules

- Codex defers MCP tools: the model sees the namespace `mcp__codemode` with the first line of the instructions, and `tool_search` ranks each tool with BM25 over its search text, which holds the whole instructions besides the tool's own text (read from rust-v0.180.0 in [server-instructions](../server-instructions/intent.md)). On v0.4.1 every G run found the Gateway on its first query, 12 of 12 (six trial and six pilot runs), and every recorded query used only `mcp__codemode` and the tool names `search_tools`, `get_tool_definition` and `run_code`, which the first line named. Claude Code found the tools by one `select:` query of the three names in 6 of 6 runs.
- So: the three tool names and the server name `codemode` do not change; the first line names all three tools; and `run` and `code` appear in no description but `run_code`'s, so that the recorded follow-up query `+mcp__codemode run_code` with limit 1 still ranks `run_code` first (the instructions add the same words to all three tools).
- No word of the benchmark tasks: none of the four texts contains `dataset`, `page`, `record`, `amount`, `category`, `sum`, `integer` or `reply`.
- Every statement holds for every setting in mode G and in both Hosts: the in-code calls reach the same helpers under the same decision as the Host operations (gateway §11.6), so `run_code` alone can do whatever the other two do; with no allowed server it finds nothing either way.

### S4. Search rule

One rule for `search_tools` and `tools.search`, which runs the same `tools.rs` `search` helper (gateway §11.6):

- The query is lowercased and split at Unicode whitespace into words. A tool matches when every word is a substring of at least one of its server ID, tool_id, sanitized title or sanitized description, each lowercased; different words may be found in different fields, in any order. A query of whitespace only has no word and matches every tool.
- Unchanged: only allowed tools in `ready` entries of the effective servers; ordered by server ID, then tool_id; 20 a page; `cursor`; query 1 to 256 characters; the `incomplete` lines; no send and no start.
- "s1 dataset" finds `dataset` of `s1`: `s1` in the server ID, `dataset` in the tool_id.
- Preservation: when the lowercased query is a substring of a lowercased field today, each of its words is a substring of the query and so of that field; every tool found today is still found. Tools are only added (by server ID or by words apart), so a tool may move to a later page.
- Cost: a tool is dropped at its first word not found; at worst one pass over the catalog text per word, at most 128 words over the catalog cap (8,192 tools, 16 MiB), where the old rule made one pass. No new limit.

### S5. Isolation and trust

None changes. The texts are fixed strings in the Gateway binary and hold no text from a server, repository or tool output; the second line keeps only the user's IDs (D-24 (1)). The search reads what it reads today plus the server ID, which only the user's settings set; it filters the same allowed set through the unchanged decision, sends nothing and starts nothing, and a denied or unknown tool stays absent for every query, so there is no new existence signal. The Worker, IPC, Broker, budgets and Host settings do not change.

### S6. Claims

The change comes from the v0.4.1 pilots; their numbers stay on record as they are. The expected effect (one or two fewer requests per G run) is an estimate from those records, not a claim; any effect is stated only from the new pilots and main measurements. In default Codex (`code_mode_only`) `exec`'s description holds the whole instructions, so the text may make the nesting of D-24 (2) more frequent; that question is not part of this change.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC1 | `src/tools.rs` `instructions_are_the_spec_text`, `instructions_keep_every_id_at_the_limits` | s1 to s8; none; 64 IDs of 32 bytes; mode H | S1 exactly, 310 characters; first line alone; at most 2,454 with every ID, first line 247 characters, no line break; none in H | a server's text |
| AC2 | `src/tools.rs` `run_code_description_is_the_spec_text`, new `discovery_descriptions_are_the_spec_text` | `g_tools()` | the three S2 texts exactly | another change of a schema |
| AC3, AC4 | `discovery_descriptions_are_the_spec_text`; review | the four texts | three names in the first line; no `run` or `code` in the two other descriptions; no S3 task word | a renamed tool |
| AC5 | new `src/tools.rs` `search_matches_server_id_and_every_word` | servers `s1`, `s2`, each with `dataset` and `echo`; queries "s1 dataset", "dataset s1", "S1", "s1 nothing", " " | (s1, dataset) for each of the first two; both tools of s1; none; all four, by server, then tool | a tool of a server that is not allowed |
| AC5 | `tests/run_code.rs` `in_code_discovery_equals_the_host_result` | added op `search_tools` "synth o" | in-code result equals the Host result, in both revisions | a difference |
| AC6 | existing `src/tools.rs`, `tests/modes.rs`, `tests/authorization.rs`, `tests/run_code.rs` search tests; S4 proof | their queries | the items they expect today, or more | a lost item; a denied tool |
| AC7 | `tests/generations.rs` | the vectors of the plan and all others | only the texts and the appended search step differ; other hashes, `downstream_sends` and `synth_starts` unchanged | a vector read before its hash is approved |
| AC8 | review of the results | the new pilots | effect stated only from them; v0.4.1 pilots unpooled | a claim from this design |

## Contracts changed

- [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode): the `search_tools` item gets `described as "<S2 text>"` and the S4 rule in place of "case-insensitive substring match over tool_id, title and description"; the `get_tool_definition` item gets `described as "<S2 text>"`; the `run_code` description is the S2 text; the instructions bullet gets the S1 first line and 2,454 in place of 2,370. §11.6 needs no change: both paths already run the one helper and must return the same result.
- [decisions](../../../specs/decisions.md): a new entry after D-25 (D-26 unless taken): "2026-12-24, owner decisions for fewer requests before `run_code`. (1) In mode G the first line of the server instructions says that `run_code` alone is enough, with `tools.search`, `tools.describe` and `tools.call` inside it, and the descriptions of `search_tools` and `get_tool_definition` call them its Host-side forms; this amends [D-24](../../../specs/decisions.md#d-24) (1), and the instructions still hold no text from a server. (2) `search_tools` and `tools.search` also match the server ID, and a query of several words matches when each word is found. (3) Released with removable drives as one version; the v0.4.1 pilots stay on record, unpooled, and no effect is claimed before the new pilots." Contract location: gateway §10.4; design: fewer-requests.
- Vectors README (`crates/codemode-gateway/tests/vectors/README.md`): the coverage row "G `search_tools`: match by tool_id, title, description" names the server ID and the words and adds the appended step; §7 gets the new hashes once the owner approves them.

## Preservation

Tool names, input schemas, the H mode, the server ID line, the search order, paging and limits, every send and start, the Broker decision and the Worker stay as they are: the unchanged vectors keep their hashes, the changed ones differ only by the texts and one appended step, and the existing search tests keep their expected items (S4 preservation).

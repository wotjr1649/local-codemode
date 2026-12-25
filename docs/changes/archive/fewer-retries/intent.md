# Intent: Fewer failed attempts in run_code
Status: draft

## Problem

The automatic-use test of v0.6.0 (2026-12-25; one synthetic server; Codex CLI 0.180.0 with gpt-6.1-sol and its default code mode, which nests `run_code` in `exec`; Claude Code 2.1.358 with claude-opus-5-6; six runs per Host of the two tasks that need the server) shows failed attempts of our own inside `run_code` (`.local/spike-scan/.work/report-codex-requests.md`):

- Top-level `return`: the first script of every Codex run used it and failed with `SyntaxError: return not in a function` (6 of 6, one request each, about 7.3k tokens). The v0.5.0 description said "there is no top-level return"; short-tool-text left it to the engine's error (its S1 table). In the 210 Codex G runs of the v0.5.0 main (direct mode, that sentence present) no script had a SyntaxError.
- `tools.search` forms: since short-tool-text no text gives its signature (the instructions name it, the description does not, and mode G lost the `search_tools` schema). Codex passed an object 13 times (10 with `query`, 3 of them also with `limit`; `{search}`, `{q}` and `{}`), `tools.search(server, words)` twice and `tools.search('')` 6 times (in 6 of 6 runs), each refused with the generic "The arguments do not match the tool's input rules.": 21 requests, about 179k tokens. An empty query is refused although whitespace lists every tool.
- Empty results: a query word missing from the tool's text gives `items: []` and nothing else (16 Codex and 6 Claude Code requests; partly the test's wording).
- The shape of a search result: one Claude Code script read it as an array (`TypeError`, one request).
- `tools.describe` with one argument: three Claude Code scripts, each inside a batch with `catch`; no request lost.

Codex lost 48 of 66 requests (about 431k of 563k tokens), Claude Code 7 of 25 (about 188k of 661k). next-measurement's Codex G cell runs in direct mode (perf-effect-proof S11); these causes are inside the script and do not depend on `exec`, and one more request on Codex T1 (about 6.1k tokens) moves G/Native by about +0.29 against a predicted 0.826.

## Outcome

- The `run_code` description says that there is no top-level return and how `tools.search` is called and answers ([spec](spec.md) S1).
- An empty query lists every tool, as whitespace does (S2).
- A refused search says how to call it; a search with words that finds nothing says what to try (S3).
- A small model check on the candidate shows the failures gone before the full conformance runs ([plan](plan.md)).
- v0.6.1 is what next-measurement measures, after its own amendment (plan; draft diff).
- The release's USB stick test runs only when drive-related inputs changed; v0.6.1 names v0.6.0's run (spec S5).

## Affected users and systems

Mode G in both Hosts: `crates/codemode-gateway/src/tools.rs` (the description and `search`), its tests and golden vectors, [gateway](../../../specs/gateway.md) §10.4 and §11.6, [conformance](../../../specs/conformance.md) §10 (the P5-10 row and the reuse sentence after the S11 rule), [decisions](../../../specs/decisions.md) (a new row). Unchanged: the core, the Worker, the IPC, [run-code](../../../specs/run-code.md) §3, the instructions, mode H, the plugins and the README (the release change adds its upgrade line).

## Constraints

- The owner's aims: total tokens below 1.0 against both baselines; no usage text in every request that is not needed; the same behaviour in Claude Code and Codex; no over-design, over-checking or over-building.
- Fixed product text only: nothing from a server, repository or tool output enters a text, and nothing grants or widens a permission (D-24 (1)).
- A form is accepted only when its meaning is unambiguous.
- No core or Worker source and no root `Cargo.lock` change here; the version, the release and the judgement on the owner-run steps are the release change's.
- No benchmark task word in a new text besides the API's own names (`items`, `next_cursor`).
- next-measurement S2: a text change after the automatic-use test needs a new version and new held-out tasks; its approved files are not edited here (`.local/spike-scan/.work/next-measurement-061.diff.md` is a draft for its own approval).
- Documents only until approved; no build, Host, model or Native run.

## Decisions

Owner, 2026-12-25 (selection UI): fix first, then measure. Shown: two sentences back in the description, guidance on refused and empty searches, about 30 tokens more per request, a new version with its tests and its own approvals.

Owner, 2026-12-25 (messages): the USB stick test is skipped for v0.6.1, and as a standing rule it runs only when drive-related code changes (spec S5; amends D-25 (3)).

Owner, 2026-12-25 (selection UI): this design approved with its implementation, namely the choice per cause and the exact texts (spec S0 to S3), the empty query as a query with no word, the refusal's text block as the JSON of its `structuredContent`, the condition of the hint, the model check and its pass rule (plan), what counts as a drive input (spec S5), and the D-33 text (spec, Contracts changed). O1: the model check has three cells, 18 runs, and its runs get their own approval. O2: the automatic-use test is not repeated for v0.6.1; the use where no server is needed, the plugin route and the hook and canary stay v0.6.0 results, which next-measurement's limits then say.

## Open questions

None; O1 and O2 were decided on 2026-12-25 (Decisions).

## Expected effect (estimate, no claim)

Every request carries about 31 more tokens in Claude Code and 17 in Codex (spec S1). short-tool-text's reckoning of next-measurement's chances took 190 tokens a Codex request and found the same chance at 260; with this change it is about 207. The failed requests that go away are not counted: no direct-mode record has them. The model check gives counts, not a rate.

## Acceptance criteria

- AC1: in mode G the `run_code` description is exactly spec S1's text in both revisions; everything else of the definition, the instructions and mode H are unchanged.
- AC2: `tools.search('')` returns what `tools.search(' ')` returns.
- AC3: each refused `tools.search` is `InvalidRequest` with spec S3's message, in `codemode.message` and in a text block of the same JSON, with no send; every other `InvalidRequest` keeps the code's message.
- AC4: a search with at least one word, no hit and no `incomplete` server carries spec S3's `hint`; no other search does.
- AC5: only the tests and vectors named in the plan change, each new vector hash approved by the owner; no core, Worker or root lock change.
- AC6: the model check ran on the candidate with its pass rule fixed before the first run and passed, before the full conformance; its result is in `artifacts/fewer-retries/verification.md` (redacted).
- AC7: no effect is claimed before the next measurement.
- AC8: conformance §10 (P5-10 and the reuse sentence) and the decisions row carry spec S5; the v0.6.1 record has P5-10 NOT_RUN with v0.6.0's reference and `removable` stays in the set.

## Scope, exclusions, dependencies and permissions

In: the description, the empty query, the two search texts, their tests and vectors, the contract texts and a decisions row, the model check, the drive-kinds rule (spec S5) and a note on the conformance runner (plan). Out: accepting a top-level `return`, an object or a server as `tools.search` arguments, `tools.describe`'s signature, other matching rules (spec S4); the version, the release and the README upgrade line (the release change); next-measurement's own amendment. Building, the vector hashes, the model check, the release and every model run need the owner's approval.

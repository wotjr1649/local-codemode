# Spec: Fewer failed attempts in run_code
Status: draft

## Goal

A script does not fail on a top-level `return` or on the form of `tools.search`, and an empty or refused search tells the model what to do, at about 31 tokens a request in Claude Code and 17 in Codex; and the release's USB stick test runs only when drive-related inputs changed ([intent](intent.md)).

## Rules

### S0. Choice per cause

a: text in the description (price in every request); b: guidance only in the result that failed (price only there, one request still lost); c: the product accepts the form (no text, no lost request). Evidence: the six need runs per Host of the v0.6.0 automatic-use test (intent).

| Cause | Lost requests (Codex · Claude Code) | Choice | Why |
|---|---|---|---|
| Top-level `return` | 6 · 0 | a | b loses the request anyway (every Codex run fixed it on the next request by itself); c is ambiguous (S4) |
| An object as `tools.search`'s argument | 13 · 0 | a, then b | c is ambiguous (10 objects carried `query`, 3 of them also `limit`; the others were `{search}`, `{q}` and `{}`) and needs the Worker or a nested input form (S4) |
| `tools.search(server, words)` | 2 · 0 | a, then b | the second argument is the cursor; reading words there is ambiguous |
| `tools.search('')` | 6 · 0 (Claude Code tried it inside batches) | c | unambiguous: a query with no word already matches every tool; Gateway only |
| Empty result | 16 · 6 | b | c (any-word matching, everything on no match) changes what a query means |
| Unknown shape of a search result | 0 · 1 | a | the same sentence as the search form, no extra text |
| `tools.describe` with one argument | 0 · 0 | none | no request lost; the engine's error names the argument count; the search item's `ts` makes describe rarely needed |

The evidence is thin: 3 runs per task, one server with one tool, Codex with code mode on, a prompt word missing from the tool's text. It shows that each cause exists, not how often it occurs in the measurement's cells.

### S1. The `run_code` description

In mode G `tools/list` gives `run_code` with exactly this description (417 ASCII characters, 85 more than now; both revisions):

```text
Runs JavaScript over the registered MCP servers' tools; returns the last expression (no top-level return). await tools.call(server_id, tool_id, args) gives {content, structuredContent, isError}; isError is not thrown. await tools.search('word') gives {structuredContent: {items}}. Calls run in parallel, at most 128 a run: await writes one by one. Return your answer and a short sample, not all data, in the same run.
```

- Added: " (no top-level return)" (22 bytes) and " await tools.search('word') gives {structuredContent: {items}}." (63 bytes). Estimate, at short-tool-text S1's rates (14 tokens in Claude Code and 8 in Codex for its 39 bytes naming the servers): about 31 tokens a request in Claude Code and 17 in Codex; braces may cost more, so the Host smoke reads the real number.
- `'word'` shows one string argument and suggests one word, the form that finds a tool when other words of the task are missing from its text; `{structuredContent: {items}}` shows where the items are, in the form of the `tools.call` sentence, and `await` shows that the call is a promise.
- Unchanged: the name, the input schema, `_meta`, the instructions (whose first line names `tools.search` and `tools.describe`), mode H.

### S2. An empty query

`tools.search(query, cursor)` takes a `query` of 0 to 256 characters (now 1 to 256). A query with no word, empty or whitespace only, matches every tool, as whitespace does now; paging, order, `incomplete` and sends are unchanged. A missing `query` stays `InvalidRequest`.

### S3. Guidance in search results

- **Refused search.** Every refusal of `tools.search` (a `query` that is not a string or is over 256 characters, a bad `cursor`, an unknown member, a cursor past the matched set) is the Gateway `isError` result `InvalidRequest` with `structuredContent` `{"codemode": {"error": "InvalidRequest", "message": M}}` and one text block holding the same JSON, as a search reply does (D-29 (6)), so that a script that returns the whole reply shows M once (short-tool-text S5). M, exactly (123 ASCII characters; estimate about 44 tokens in Claude Code and 25 in Codex, only in that result):

```text
Use tools.search(query) with one string of at most 256 characters; a second argument may only be a next_cursor it returned.
```

  `tools.describe` refusals and every other `InvalidRequest` keep the code's fixed message.
- **What the model sees.** Both texts reach the model only when the script returns the reply or its `structuredContent`, as every recorded script did. A script that returns only `structuredContent.items` shows no hint, and on a refusal it gets `undefined` or a `TypeError` without M; the plan counts what the model received.
- **Empty result.** A search whose query has at least one word, that matches no tool and has no `incomplete` member, adds `"hint": H` to its `structuredContent` (and so to its text block). With a server pending or unavailable the tool may be there, so no hint. H, exactly (87 ASCII characters; estimate about 31 tokens in Claude Code and 18 in Codex, only in that result):

```text
No tool has every word of the query: search fewer or other words, or '' for every tool.
```

### S4. Left out, and what accepting the form would change

- **A top-level `return` that works.** The Worker evaluates the script with `ctx.eval_promise` (strict global async eval; `crates/codemode-worker/src/js.rs` `drive`), and run-code §3 says "there is no top-level `return`" and "Its completion value is the result". Accepting `return` means a second evaluation form, the script as an async function body: always (then a trailing expression is no longer the result, which breaks every script written today) or only after the engine refuses with "return not in a function" (a match on QuickJS's message text, which may change with rquickjs). Either way a script with a `return` in one branch and a trailing expression gets two meanings, so it is refused. It would change the core (Worker source, not only its version), run-code §3 and README; it adds no capability (the same runtime, globals and limits; the parse runs before any call, so nothing is sent twice). For conformance it adds little that a release does not run anyway (B-04 and the relay rows run on every release's bytes; the source-level rows with the Worker among their inputs run again; C-19 holds while rquickjs is unchanged; the files of conformance §5 that trigger the owner-run steps do not include `js.rs`).
- **Object or server arguments of `tools.search`.** The Worker alias (`js.rs` `search`) sends `{query, cursor}` as given and adds no check of its own (run-code §3); accepting `{query: …}` needs a Worker change or a nested input form at the Gateway, and the recorded objects carried members whose meaning (`limit`) the Gateway would ignore. Refused, with S1 and S3.
- **`tools.describe`'s signature in the description**: no request was lost; a text would cost every request.
- **Any-word matching, ranking, or every tool when nothing matches**: they change what a query means; S3's hint is enough for the recorded cases.
- **Not ours**: Codex's `exec` nesting, its `ALL_TOOLS` listing and the hand sums of a second `exec` (the G cell runs in direct mode); the test's denied Glob and its prompt word.

### S5. The USB stick test (P5-10)

Owner, 2026-12-25: the stick test is skipped for v0.6.1, and it runs only when drive-related code changes. Conformance §10's P5-10 row says so, by the pattern of the owner-run steps of [conformance §5](../../../specs/conformance.md#5-n-08-observer) and [D-20](../../../specs/decisions.md#d-20) (1).

- **Drive inputs** (read on `origin/main` c0bceb3): the code that lists the drives and builds the deny list or `probe.drives`: `volume_roots` in `crates/codemode-sandbox/src/windows/policy.rs` (`GetLogicalDriveStringsW`, the roots put in `deniedPaths`), `drive_types`, `drive_kinds_ok` and `TESTED_DRIVE_KINDS` in `gate.rs` (the probe's letters and kinds), `drives_changed`, `same_roots` and `denied_roots` in `windows/mod.rs` (the Ready comparison and the 1 s watch) and `denied_roots` in `launcher.rs`; the harness's volume cases: `volumes.rs` (`synthetic_parents`, the volume facts), the other-volume code of `file-canary` in `crates/codemode-cli/src/conformance.rs` and its fixture `file_canary` in `crates/codemode-worker/src/native_fixture.rs`; an external dependency that enforces the deny list or that this code calls (`mxc-sdk`, `windows-sys`, in the root `Cargo.lock`), or the Rust version; a Windows feature update. A change of other code in these files, a version bump (the workspace's own version numbers in the root `Cargo.lock`) and a change of the Gateway alone do not count. `doctor`'s `drives` output only reports the probe and is not an input.
- **Not run**: the release record says P5-10 NOT_RUN with the reference of the run that last passed; `removable` stays in `TESTED_DRIVE_KINDS`. v0.6.1 changes none of the inputs (Gateway only) and names v0.6.0's release run, which had the stick attached and passed `smoke` and `file-canary` ([D-32](../../../specs/decisions.md#d-32) (4)), unless the Rust version or a Windows feature update changed.
- **`file-canary` without the stick**: the harness still makes its other-volume canaries on the system drive's Temp folder and on every other non-system fixed letter drive where a user can create a folder (`synthetic_parents`), so `volumes` is not empty. The stick is NTFS and never was the volume without ACLs. The expected verdict is therefore v0.6.0's: `blocked` with the one sub-item "N-02 no ACL-less (exFAT/FAT) fixed or removable volume canary: the spec §4 mandatory detail is unproven", which is a recorded limitation and not a blocker ([conformance §4](../../../specs/conformance.md#4-per-case-verdict-rules) file-canary other volumes, §3 unrun verdicts; [native-gate](../../../specs/native-gate.md) E-06 and §4 Limits; D-25 (3) and D-32 (4)), with the folder deny of D-30 (2) shown. Any other blocked sub-item, "N-02 other-volume canary not prepared" included, blocks as before.
- **A rule beside P5-10 that would block**: conformance §10, after the S11 rule: "A remaining unresolved timeout, failed BITS control, mismatch, refusal, unrun item (other than evidence reused under §5), residue or other missing evidence keeps full conformance incomplete. All required rows need proof on the same bytes, except the evidence reused under §5." A reused P5-10 is an unrun item without proof on the same bytes. Smallest text: "(other than evidence reused under §5 or the P5-10 row)" and "except the evidence reused under §5 and the P5-10 row". §10's opening ("Reuse evidence only where the row permits it and all inputs match") then holds through the row's list.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC1 | `src/tools.rs` `run_code_description_is_the_spec_text` (updated) | `g_tools()` | S1's text, 417 characters; schema and `_meta` as now | another change of the definition |
| AC2 | `src/tools.rs` `empty_query_is_whitespace` (new) | `""`, `" "`, three ready servers | equal results, every allowed tool | `InvalidRequest` |
| AC3 | `src/tools.rs` `refused_search_says_how` (new); `tests/modes.rs` `search_pages_matches_and_rejects_bad_input` (updated) | query `5`, 257 characters, `{"query":{}}`, cursor `"x"`, `20`, `"10"` past the set, an extra member | `InvalidRequest`, M in `codemode.message`, text = the JSON, no send | the old message on a search; M on `tools.describe` or another route |
| AC4 | `src/tools.rs` `hint_only_when_nothing_matches` (new) | a word with no hit; the same with a pending server; `" "` and `""`; a word with hits | the hint in the first case only | a hint beside `incomplete` or items |
| AC5 | `tests/generations.rs`; review | the vectors of the plan; root files | only those differ, hashes approved | a vector read before approval; a core, Worker or root lock change |
| AC6 | the model check (plan) | its tasks and cells | its pass rule, fixed before the first run | a check run after the full conformance or with a changed rule |
| AC7 | review | the next measurement | an effect stated only from it | a claim from this design |
| AC8 | review | conformance §10, decisions | P5-10 and the reuse sentence as S5 and Contracts changed say; D-33 (5); the v0.6.1 record NOT_RUN with v0.6.0's reference | `removable` dropped from the set; the stick required for v0.6.1 |

## Contracts changed

- [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode): the `run_code` description (S1); `tools.search`'s `query` of 0 to 256 characters and "a query with no word, empty or whitespace only, matches every tool" (S2); the refusal and the `hint` member of the result (S3).
- [gateway §11.6](../../../specs/gateway.md#116-reserved-discovery-id-routing-authorization-and-accounting): the row "Invalid input (schema, cursor)" says that a search's refusal carries S3's message.
- [conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes): the P5-10 row becomes (S5):

```text
| Drive kinds (P5-10) | Removable ([D-25](decisions.md#d-25), [D-33](decisions.md#d-33)): the release's full conformance runs with the owner's NTFS USB stick attached, never formatted or reset, only when a drive input changed since the bytes that last passed this row. The drive inputs: the code that lists the drives and builds the deny list or `probe.drives`, which is `volume_roots` in `crates/codemode-sandbox/src/windows/policy.rs`, `drive_types`, `drive_kinds_ok` and `TESTED_DRIVE_KINDS` in `gate.rs`, `drives_changed`, `same_roots` and `denied_roots` in `windows/mod.rs` and `denied_roots` in `launcher.rs` (a change of other code in these files does not count); the harness's volume cases, which are `crates/codemode-sandbox/src/windows/volumes.rs`, the other-volume code of the `file-canary` case in `crates/codemode-cli/src/conformance.rs` (`synthetic_parents_now`, the `volumes` report, `extension_items`) and its fixture `file_canary` in `crates/codemode-worker/src/native_fixture.rs`; an external dependency that enforces the deny list or that this code calls, `mxc-sdk` and `windows-sys` in the root `Cargo.lock`, or the Rust version; a Windows feature update. A version bump and a change of the Gateway alone do not count. When it runs, in `smoke` and `file-canary` `probe.drives` shows the stick's letter with kind `removable`, the `file-canary` `volumes` show the same letter with file system `NTFS`, and both cases are matched, or `file-canary` is blocked only by the missing canary on a volume without ACLs (owner decision 2026-12-24); the row records what that run shows, and if it fails no release is published with `removable` in the set. When it does not run, the release record says NOT_RUN with the reference of the run that last passed, and `removable` stays in the set. Network drives stay refused, a documented limit ([D-19](decisions.md#d-19)) |
```

  and the two sentences after the S11 rule read "unrun item (other than evidence reused under [§5](#5-n-08-observer) or the P5-10 row)" and "except the evidence reused under [§5](#5-n-08-observer) and the P5-10 row".
- [decisions](../../../specs/decisions.md), a new row (the number is the next free one at merge; D-33 on today's `main`):

```text
| <a id="d-33"></a>D-33 | 2026-12-25, owner decision for v0.6.1: fewer failed attempts in `run_code`, fixed before the next measurement. (1) The `run_code` description of [D-29](#d-29) (3) gains "(no top-level return)" after "returns the last expression" and the sentence "await tools.search('word') gives {structuredContent: {items}}." ([gateway §10.4](gateway.md#104-tools-per-mode)). This amends D-29 (3) and narrows D-29 (4): these two details go in every request, because in the v0.6.0 automatic-use test every Codex run lost a request to a top-level `return` and to refused search forms. (2) `tools.search` takes an empty query like whitespace: no word, every tool. (3) A refused `tools.search` carries a fixed message that says how to call it, as `codemode.message` and in a text block of the same JSON; a search with words that matches no tool, while no server is incomplete, carries a fixed `hint` beside `items`. This extends D-29 (4) to search results; D-29 (6) holds. (4) Unchanged: a top-level `return` stays a syntax error ([run-code §3](run-code.md#3-worker-js-surface-rquickjs)), `tools.describe` is not described, the instructions and mode H. The golden vectors that pin the description and these search results changed, each new hash approved by the owner. No effect is claimed before the next measurement. (5) Owner, 2026-12-25: the USB stick test of [D-25](#d-25) (3) is not run for v0.6.1 and, as a standing rule, runs only when a drive input of [conformance §10](conformance.md#10-release-run-on-the-release-bytes) row P5-10 changed since the bytes that last passed it (the code that lists the drives and builds the deny list or `probe.drives`, the harness's volume cases, `mxc-sdk` or `windows-sys`, the Rust version, a Windows feature update; not a version bump or a change of the Gateway alone); otherwise the release record says NOT_RUN with that reference and `removable` stays in the set. This amends D-25 (3). v0.6.1 names v0.6.0's run ([D-32](#d-32) (4)). | [gateway §10.4](gateway.md#104-tools-per-mode), [§11.6](gateway.md#116-reserved-discovery-id-routing-authorization-and-accounting), [conformance §10](conformance.md#10-release-run-on-the-release-bytes); design: [fewer-retries](../changes/archive/fewer-retries/spec.md) |
```

## Preservation

Everything else of D-29 and short-tool-text stays: `run_code` alone in mode G and loaded from the first request, the instructions, the search items' `ts`, the run result forms, the failure messages of a run, nothing twice. The core, the Worker, the IPC, the Broker decision, `tools.describe`, mode H and every Host setting are unchanged. The deny list, the probe, the refusal of other drive kinds and the stick test's pass rule when it runs are unchanged.

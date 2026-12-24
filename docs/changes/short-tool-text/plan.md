# Plan: Fewer tokens per use
Status: draft

## Goal

Check the two loading keys in both Hosts without a model, then make spec S1 to S7, S10 and S11 (the instructions' first line included) with their tests, vectors, contract texts and README sentences, for the next version.

## Files and order

1. **Host check, model-free**, done on 2026-12-24: both keys kept, the numbers of spec S7 read (spec S2 and S7). (Own owner approval; never while a measurement runs on this PC; details below). It settles spec S2 per Host and reads the numbers and the Codex command of spec S7. Its outcome goes to `artifacts/short-tool-text/verification.md` (redacted) before step 2.
2. `crates/codemode-gateway/src/tools.rs`: `INSTRUCTIONS` (S1's first line); the `run_code` description, schema and `_meta` (S1) in `g_tools()`; in `search`, the `incomplete` object and a text block of the same JSON (S6). Tests in the same file: update `instructions_are_the_spec_text` (302 characters), `instructions_keep_every_id_at_the_limits` (at most 2,446; first line 239, no line break), `run_code_description_is_the_spec_text` and the search tests that expect `true` or the server lines; `g_tools_are_the_three` becomes `g_lists_run_code_only` (the list is `run_code` alone with its `_meta`; spec AC1, AC14). Search items (S10): `Hit` also keeps the tool's input and output schema from the catalog entry, and `Hit::json` adds `ts` from a new `ts::search_form(input, output)` in `src/ts.rs`, which writes the same types as `declaration` without the JSDoc block and returns the fixed marker when the text passes 1,024 bytes; update the `page` and `item` helpers and the search tests, add `search_items_carry_the_declaration` in `src/tools.rs` and `search_form_has_no_doc_and_a_cap` in `src/ts.rs` (spec AC13). S11 in the same step: `g_tools()` keeps the `run_code` entry alone (doc "The G tool"); `g_call` goes, and `src/server.rs`'s G arm of `tools/call` returns `Err(result::unknown_tool())` for every name but `run_code`, with no catalog read, link start or send; `guard_answer`'s list of G tools holds `RUN_CODE` alone; `src/guard.rs` `Place::of` loses its `SEARCH_TOOLS` arm and the `Place` doc lines name what remains (Direct: H Broker-direct calls and the first `tools/list`; Read: a later `tools/list`); `discovery` stays for the in-code route, its doc saying a run gets it, and the module doc of `src/ts.rs` names `tools.describe`. The constants `SEARCH_TOOLS` and `GET_TOOL_DEFINITION` stay (reserved route names).
3. `crates/codemode-gateway/src/run.rs` and `src/result.rs`: in `present`, the good, problem, explicit and failed forms of S3; a pure function for the copy removal of S5 over a `serde_json::Value`; one function that picks the S4 message and its closing sentence from the code, the limit kinds and the `calls` entries; the `_meta` key `io.github.wotjr1649.local-codemode/run` beside `ORIGIN_KEY`; `failure_text` keeps its three lines and takes the S4 message as its first line in place of the code's fixed message. Tests in `src/run/tests.rs`: update the failure-text test; add `good_run_hides_the_ledger`, `problem_runs_keep_the_ledger`, `failure_messages_follow_the_table`, `explicit_content_reaches_the_host`, `exact_copies_leave_the_value` (spec AC4 to AC7).
4. The other readers of the old forms, each read where the new form puts it (a good run's ledger from the `_meta` key `io.github.wotjr1649.local-codemode/run`; problem and failed runs keep `codemode.run`):
   - `tests/run_code.rs` (`in_code_discovery_gives_the_defined_result`, below, with a pending and a failed server; the result-form assertions);
   - `tests/results.rs` :359-364 (`incomplete` `true` and the server line become the S6 object and its JSON text);
   - `tests/authorization.rs` :1594, :3173, :7539, :7725, :7909, :8330 and :9079 (the ledger of completed runs);
   - `tests/authorization.rs` :1271-1276 and the helpers `left_out_search` and `left_out_relayed` (:1670-1684) (`incomplete` `true` and the server lines become the S6 object and its JSON text);
   - the tests in `src/run/relay_order.rs` :2906 and :3226 (`codemode.run` of completed runs);
   - `tests/native_g.rs`, ignored, run as the relay rows on release bytes (conformance §10 *Relay rows (G)*): `completed` (:306, which `own_tokens` uses), the `ok` closure (:1025-1027) and the fake result `result_of` (:2211); its failed-run reads (:330, the `Timeout` run at :1119, the `RuntimeError` and `ResourceLimitExceeded` runs at :1154-1188) stay;
   - `tests/relay_exe.rs`, ignored: `handshake_between_executables` (:186) and `ended_lock_without_run_dir_is_released` (:237) read a good run's ledger;
   - `tests/plugins.rs` (the Codex key; `.mcp.json` unchanged);
   - the exact search items (S10, each gains `ts`): `tests/run_code.rs` :1107, `tests/modes.rs` :667-694, `tests/authorization.rs` :1233 and :1447, `tests/results.rs` :352.
   - S11, the Host discovery tests; each case keeps a test through the route that remains:
     - into a run (`run_code` with `tools.search` or `tools.describe`, or `tools.call` on the reserved pair for malformed input): `tests/modes.rs` `search_pages_matches_and_rejects_bad_input`; `tests/authorization.rs` `discovery`, `profile_modes`, `search_definition_and_h_across_servers`, `controls_f4_g_tool_receipt_survives_a_change_or_limit_before_delivery`, `controls_f5_lost_list_page_is_a_discovery_failure`, `controls_rr1_f7_g_relay_receipt_and_ledger_by_event`, `controls_rr1_f7_lost_discovery_is_stable_on_every_route`, `start`, `evidence_limits_g`; `tests/results.rs` `unexpressible_definitions_are_left_out_and_counted`, `hints_ignored_and_no_stale_metadata_after_close`; `tests/run_code.rs` `in_code_discovery_equals_the_host_result` (renamed `in_code_discovery_gives_the_defined_result`, against fixed expected JSON), `describe_metadata_failure_after_send`, `discovery_limits_are_equal_on_the_host_and_in_code` (renamed `discovery_limits_in_code`), `a_tool_result_over_the_run_total_ends_that_run_only`;
     - deleted with its subject: `tests/run_code.rs` `discovery_answers_while_all_run_places_are_taken` (a Host discovery request beside full run places); `src/tools.rs` `discovery_descriptions_are_the_spec_text`;
     - the old names answer "unknown tool": `tests/modes.rs` `g_lists_three_tools_and_h_only_allowed_ones` (renamed `g_lists_run_code_and_h_only_allowed_ones`), `denial_is_indistinguishable_on_every_route`, `malformed_arguments_are_answered_without_echo`, `absent_arguments_are_an_empty_object_and_null_is_invalid`, `run_code_checks_input_and_needs_a_core`; `tests/install.rs` :181 (the listed names are `run_code` alone); `src/tools.rs` `g_tools_are_the_three` (renamed `g_lists_run_code_only`);
     - a discovery call used only as a request of its class or as a slow request takes another request of the class the test means (Read: a later `tools/list`; Direct: an H Broker-direct call; a G `InvalidRequest` result: `run_code`): `tests/guard.rs` (the helpers `call` :78 and `padded_call` :416, `admission_has_three_classes` :641, `well_formed_is_rmcp_decoding_and_raw_shape`, `refused_work_requests_take_their_turn_and_never_reach_rmcp`, `stalled_write_closes_at_the_owning_deadline`, `queued_line_of_an_ended_request_is_withheld_not_sent_under_the_next`, `partial_line_of_an_ended_request_closes_the_connection`, `call_id`), `tests/budgets.rs` (`thirty_two_downstream_messages_per_request_cold_and_warm`, `oversized_result_becomes_resource_limit_exceeded`, `guard_answers_have_the_r4_and_r8_shapes`), `src/guard.rs` :4782, `src/server.rs` :1794 and :1878;
     - `tests/native_g.rs` `catalogued` (:234, ignored) waits with a run of `tools.search("echo")`; the doc comments of `settled` (`tests/support/harness.rs` :146, `tests/support/relay_harness.rs` :165) say "a search";
     - unchanged (reserved pairs and mode H): `src/run/tests.rs` :495, `src/run/relay_order.rs`, `tests/settings.rs` `reserved_id_is_refused`, the reserved-pair rows of `tests/authorization.rs` (`rejected`, `tool_routes`, `entry`, `ids`) and `tests/run_code.rs` (`a_completed_run_returns_its_value_and_run_object`, `a_run_reaches_the_last_of_64_servers`, `an_in_code_search_records_what_it_left_out`), the mode H tests. Any other reader the build finds follows the same rule.
5. `plugins/local-codemode/.codex-plugin/plugin.json`: `"omit_tools_from": ["deferred"]` in `mcpServers.codemode`, unless step 1 refuted it. No version change here (the release change sets it).
6. Vectors. Each changed file and why (S1 first line: every vector that holds the instructions; S11: the tool list and the Host discovery steps; S3, S6 and S10: result forms, the search `incomplete` object and `ts`). A Host discovery step moves into a run: a `run_code` step whose scripted core makes the same reserved calls in the same order with the same arguments, so each case keeps its vector and the Gateway's `tool_result` frames pin the results.
   - `2025-11-25/g-discovery`: instructions; the list is `run_code` alone with the S1 definition; Host steps #4 to #14 and #20 to #22 (matching, denial, malformed input, the appended `synth echo` query) move into a run; two new Host steps call `search_tools` and `get_tool_definition` and get "unknown tool"; items carry `ts`.
   - `2025-11-25/g-display-and-closed`: instructions; its four Host steps (a search, two definitions, the search after the latch closes) move into one run; the later search carries the `incomplete` object; items carry `ts`.
   - `2025-11-25/g-no-servers`: instructions; the list is `run_code` alone; the empty search and the denied definition move into its `run_code` step's scripted core.
   - `2025-11-25/g-run-code` and `2025-11-25/g-run-code-legacy-synth`: instructions; the S3 result forms; Host steps #3 and #4 (a definition and a search kept to compare with the run) go, the in-code results stay pinned by their own frames; items carry `ts`.
   - `2025-11-25/initialize-identity-mismatch`, `initialize-proposes-2026` and `initialize-third-revision`: the instructions only.
   - `2026-07-28/g-list-downstream-error`: the list is `run_code` alone with the S1 definition and its 2026-07-28 hints; the search and the two definitions (catalog read, live listing, `DownstreamError`) move into one run; items carry `ts`.
   - `2026-07-28/g-run-code` and `2026-07-28/g-run-code-legacy-synth`: the S3 result forms; the two Host steps go as in the 2025-11-25 pair; items carry `ts`.
   Eleven files in all, the same set as before S11, none new and none deleted. Unchanged: `2025-11-25/h-legacy-synth` and `2026-07-28/h-empty-allow` call `search_tools` in mode H and still get "unknown tool"; no other vector names either tool or holds the instructions. Vectors README: the coverage rows and notes of spec Contracts changed and the §7 hashes, after the owner approves them. Any other vector that differs is a defect, not an update.
7. Documents as spec Contracts changed: gateway §1, §3, §10.4, §10.6, §10.8, §11.4, §11.6, §11.7, §11.9; conformance N10-05; workspace §1; decisions (a new entry, the next free number at merge, amending D-14 (4) and D-26 (1)); README.md and README.ko.md in the same change; the vectors README.
8. Run the commands below.
9. Host smoke on the release candidate (owner-authorized; below).

## Step 1: the model-free Host check

It runs right after the Codex main measurement, before these documents are approved (owner, 2026-12-24). It ran on 2026-12-24 as written below; its outcome is in spec S2 and S7, its redacted record in `artifacts/short-tool-text/verification.md`, and it is closed.

- **Stub server.** `.local/short-text-check/stub.mjs`, own fixed code, reviewed before it runs: it reads newline-delimited JSON-RPC from stdin and answers `initialize` (revision 2025-11-25, the tools capability, the instructions of spec S1 with the line `Registered servers (server_id): s1`), `tools/list` (the three G tools exactly as spec S1 and gateway §10.4 give them) and `ping`; it ignores notifications, answers `tools/call` with a JSON-RPC error, opens no file or socket and exits at the end of stdin. A plugin copy under `.local/short-text-check/` runs it through `node`; it has no hook.
- **Claude Code.** In a new empty directory under `.local/short-text-check/`, start Claude Code with `--setting-sources local` (the user's settings, plugins and hooks stay out), `--strict-mcp-config --mcp-config <stub config>` (the stub alone as server `codemode`, so no user-scope or project server starts; the per-tool `_meta` comes from the stub's `tools/list`, so the plugin copy is not needed here) and, for this process only, `HTTPS_PROXY` and `HTTP_PROXY` pointed at `127.0.0.1:9`, so that nothing reaches the API. Expected: the folder trust prompt for this new empty directory; the answer is to trust it. Then `/mcp`: exactly one server, `codemode`, connected; anything else stops the check. Then `/context` as the last input (a local command; no prompt is sent). Record: whether `run_code` is among the loaded MCP tools and its token count, and that the other two are deferred. If Claude Code does not start, or `/context` fails or shows no MCP tools while the API is unreachable (it then needs the API, for example to count tokens), this version gives no model-free view: apply spec S2's rule.
- **Codex.** A temporary `CODEX_HOME` with no sign-in and the proxy variables pointed at `127.0.0.1:9` (as the v0.5.0 smoke's `codex-see.ps1`); add the copy's marketplace and plugin. For each manifest (no key as the control, and `["deferred"]`), with code mode on (the default catalog) and off (a `tool_mode` `direct` catalog in the temporary home), run `codex debug prompt-input` and record whether the `run_code` function with the S1 description is in the request, whether `tool_search` or `exec`'s description holds it, and that `anthropic/alwaysLoad` appears nowhere. If prompt-input shows no plugin MCP tool at all, apply the same rule. Read `codex plugin --help` (and its subcommands' help) for a command that disables a plugin's server without removing the plugin (spec S7).
- **After.** Remove the temporary homes and directories this step made; the Codex measurement home and the real install and state are never used. An unexpected prompt or dialog: answer none, stop and report.

## Git

Worktree `.local/wt-tokens`, branch `feat/short-tool-text`, made from `origin/main` (the v0.5.0 sources). No commit, push or PR without the owner. The approval files are not touched by this work.

## Inputs and conditions

The v0.5.0 sources; Claude Code 2.1.358 and codex-cli 0.180.0 as recorded (step 1 and the smoke record the versions they use; another Host version repeats step 1); the records named in Evidence links. No build or run before approval except step 1, and none while the Codex main measurement runs.

## Commands and expected assertions

Through `tether --timeout 1800 --`, each must exit 0 (AGENTS.md; Native conformance tests stay ignored):

```text
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

fmt prints nothing, clippy ends with "Finished" and no warning, every "test result" shows "0 failed" (the ignored `native_g.rs` tests compile and stay ignored). The root workspace commands run too and must pass (AGENTS.md); this change's diff touches no file of the root workspace's crates and not the root `Cargo.lock`. Then `git diff --check` and `scripts/privacy-check.ps1`.

## Host smoke

The release's Host smoke in both Hosts, with these additions:

- Claude Code (model turns, synthetic server, fixed prompts): the session's tool listing shows `run_code` loaded and no other tool of `codemode`, loaded or deferred, and no `ToolSearch` comes before the first `run_code`. One fixed prompt has the model pass four fixed scripts: F1 one call to a synthetic tool whose reply carries a text copy of its `structuredContent`, returned whole; F2 `setTimeout(() => 1, 1); 1`; F3 `tools.result([{type: "text", text: "F3-block"}], null)`; F4 a script that returns `await tools.search(" ")` (a query of whitespace only matches every tool; an empty query is `InvalidRequest`) while one registered server fails to start. From the transcript's `tool_result` of each, only these fields are extracted: F1 `{"value": …}` without `codemode` and without the copy; F2 `codemode.message` of S4 row 5; F3 the text `F3-block`; F4 `incomplete` naming the server. If any `tool_result` holds both forms of one result, stop (spec S6).
- Codex (no model turn, as in earlier smokes): the app-server listing and `codex debug prompt-input` with the real Gateway show the S1 first line and `run_code` alone (code mode off: the one direct function of `mcp__codemode`, whose bytes it records for spec S7, and the README takes that number; code mode on: inside `exec`), and the time from start to the listing is recorded against Codex's 1 s start grace. A Codex model turn only if the owner asks for it.
- Evidence goes to ignored `.local` and a redacted summary to `artifacts/<id>/verification.md`; no raw transcript is printed whole.

## Release evidence

This change touches the Gateway, its tests and vectors, and the Codex manifest; it touches no source of `codemode.exe` or `codemode-worker.exe` and not the root `Cargo.lock`. The judgement on the owner-run B-05 steps and the release evidence of the whole version belong to the release change. What this change adds to them: the relay rows of [conformance §10](../../specs/conformance.md#10-release-run-on-the-release-bytes) run the ignored tests of `tests/native_g.rs` on the release bytes, which step 4 updates, so those rows are the first end-to-end run of the new result forms; the Host smoke additions below; the plugin bytes change, while the open `PATH` note of workspace §1 (D-27) is untouched (the command stays). The new vector hashes need the owner's approval; the version number is the release change's.

## CI

None on a pull request (`.github/workflows` holds only `release.yml`, by `workflow_dispatch`); the local commands are the gate.

## Risks

- The keys are known from documentation and source only; step 1 and the smoke decide, and a Host update can change them (the versions are recorded).
- A Gateway that answers `tools/list` after the first request: Claude Code then defers `run_code` as today; Codex leaves a server that misses its 1 s grace out of that turn's list. The smoke records the time.
- A visible `run_code` may be called where no server is needed; the next measurement includes such sessions (Dependencies).
- S200's last sentence may not change behaviour, least of all in Codex; the effect is an estimate until measured.
- A model or a prompt that asks for `search_tools` or `get_tool_definition` gets "unknown tool"; the instructions and the `run_code` description name neither, and the records show 0 of 210 Codex and 2 of 60 Claude Code G runs using them (spec S11). Codex's S7 number is an estimate until the Host smoke reads it.
- A model may still describe after a search that gave the declaration; that run then saves nothing (if half of the Codex runs do, Codex's chance to pass is about 0.87; intent Expected effect). A server with many long schemas makes search pages larger, by at most 1 KiB an item (spec S10).
- After the copy removal the model sees a reply with an empty `content` where the script had a text block; reading `structuredContent` then works. If a pilot shows scripts failing on it, the owner decides.
- With `["deferred"]` and Codex's code mode on, the declarations in `exec`'s description may make nesting more frequent (as fewer-requests S6 noted); the README notice stays.
- Row 5 depends on the engine naming the identifier in its error; the smoke observes it once.
- The "when" line may raise needless use, or in default Codex nesting; the automatic-use test's cell without a server need judges it.

## Dependencies

- Owner: the vector hashes; the release.
- The automatic-use test of `report-auto-use.md` runs on this version's candidate with the S1 texts and is the evidence for use without the prompt naming the Gateway; the texts are fixed before it and not changed after seeing its results without a new owner decision.
- For next-measurement, the next measurement's own change (no edit now):
  - **Pass rule below 1.0.** next-measurement S1 fixes it: in each Host on its own, G against direct MCP and against the Host's code mode on each claim task (T1, T3, T7 and the held-out H1, H2, H3), 12 comparisons whose interval's upper bound is below 1.00 at the same look (two-sided 98% at look 1, 97% at look 2), with both success verdicts supported; every valid run counted, failed runs included, nothing pooled; H4 and N1 are reported without a verdict. It replaces today's non-inferiority at 1.10 with superiority only through the Bonferroni 99.375% interval.
  - **Held-out tasks**, written by next-measurement after the owner fixed the texts of spec S1 and S4 (2026-12-24), hashed before any run and not changed after; no text changes after a result without a new version and new tasks: a write whose order matters (an ID from one call used by the next), a run longer than 120 s, a large result (past the point where the Host truncates, and one past 1 MiB), a tool the prompt does not name (H1 there, which also shows spec S10); and from opt-3 §4 a partly refused or failing write (the problem-run ledger), reading and summarising text, a deep result with an output schema, a server with many tools. The synthetic tools they need are specified there.
  - **A larger base context**: one condition with a fixed, published filler of about 25k tokens for every arm, since the ratio grows with the base context.
  - **Sessions that never use the Gateway**: tasks without any MCP need, in both Hosts with and without the plugin: tokens per request (with spec S11 the plugin adds `run_code` alone in both Hosts), and whether `run_code` is called needlessly.
  - Per run: the executable hashes, the S1 texts, the Codex code-mode setting, and the Host versions, model and effort of all arms; the disclosure that the texts were designed from the v0.5.0 records, which stay on record unpooled and give no s or n; n fixed before any run by next-measurement S1's two looks (15 and 30 runs a cell), each cell's s from its own runs.
  - The parser: `bench/perf-effect/parse.ps1` counts calls from the tool-use items and the `run_code` `isError` and reads no ledger; it must not start reading `codemode.run`, which a good run no longer shows (it is in `_meta`, which no Host records). `bench/perf-effect/run.ps1` `Reply-Fields` (:325-332) reads `codemode.run.status`, `cleanup` and the limit for its failure columns; for good runs these are now absent, which next-measurement settles (failed runs keep them). `parse.ps1` (:40) and `codex.ps1` (:185) still match the names `search_tools` and `get_tool_definition`, which then count nothing; dropping them is next-measurement's.

## Evidence links

Under `.local/spike-scan/.work/`: `opt-7-short-text.md`, `opt-3-tokens.md`, `opt-4-claude.md`, `opt-5-codex.md`, `report-auto-use.md`. Claude Code transcripts under `.local/c-perf/runs/` `pilot`, `pilot-041`, `pilot-050`, `main-050` (the `tool_result` forms of spec S6); `codex-pilot-041` p04 (the recorded Codex failure). `opt-8-more-savings.md` read the Codex main measurement `codex-main-050` after its report, for counting only (spec S10, intent Expected effect). Step 1: `report-display-check.md`.

## Decided

Owner, 2026-12-24 (UI and chat): `run_code` from the first request with S200; a model uses the Gateway by itself, without the prompt naming it; details only in the error that needs them, six texts improved; no ledger after a run without a problem; nothing sent twice; no hook. Owner, 2026-12-24 (selection UI): the instructions' first line, the `run_code` description of 332 characters and the closing sentence on calls already sent are final; Codex's `omit_tools_from` is `["deferred"]`. Owner, 2026-12-24 (UI): step 1 runs right after the Codex main measurement, before these documents are approved. Owner, 2026-12-25 (selection UI): search items carry the TS declaration with a cap per item (spec S10). Owner, 2026-12-25 (selection UI): mode G lists `run_code` alone; `search_tools` and `get_tool_definition` leave its list and call routes, `tools.search` and `tools.describe` stay in a run, mode H is unchanged, no plugin key (spec S11). Accepted by the lead for the owner's approval: the search form without the JSDoc block and the marker text (spec S10).

## Rejected alternatives

- A SessionStart hook with the text (owner; opt-3 §5, opt-5 §4): read again in every request like a definition, a trust step in Codex and a synchronous hook, and the search request stays.
- Claude Code's server-level `alwaysLoad`: with one tool it would load the same, but step 1 verified the per-tool key, and it would change `.mcp.json`.
- Keeping `search_tools` and `get_tool_definition` (the design before S11): the Hosts show them differently, and Codex pays about 200 tokens a request for tools no recorded Codex run used.
- Renaming the reserved in-code IDs: it changes the Worker's JS surface, the CLI Mock Broker and the relay vectors and shrinks nothing.
- A plugin key that hides the two tools: Codex has no per-tool key, and the owner chose none.
- The details in the first result or a help function (opt-7 B, C): text in every using session, or one request more.
- In-code `tools.describe` with `ts` only (opt-3 e1) and replies changed before the script (opt-3 e3): spec S5.
- The full `ts` with its JSDoc block in search items: the description twice (spec S5). No cap: one long schema could make a page large.
- Shorter discovery descriptions: not asked for.
- Keeping "run_code alone is enough" and the Host-side sentence in the first line: they advertise two tools that S11 removes and leave no room for "when" within 250 characters.
- A per-server purpose in the settings (report-auto-use §6), or tool names or server text in the instructions: a new setting nobody asked for, and server text in a trusted place (D-24 (1)).
- Row 6 by changing `tool not authorized` in the core: `codemode-sandbox` `supervisor.rs` would change, which repeats the owner-run steps (D-20); the Gateway reaches the same model-visible text from the ledger.
- A Worker test that pins the engine's timer message: row 5 needs only the identifier, and the test would change Worker sources.
- Dropping the `run_code` text block: MCP asks for it, neither Host shows it, and the model would see nothing less.
- `omit_tools_from` `["deferred","code_mode"]` (owner, 2026-12-24): a default Codex session would have two code runners, against D-5.
- S200's first sentence as first decided, "Runs JavaScript; returns the last expression." (owner, 2026-12-24): it reads like a general code runner where the tool is shown without the instructions.

Results go to the PR body or the report, never here.

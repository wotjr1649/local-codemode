# Spec: Next measurement
Status: draft

## Goal

Measure the next version (the release that carries short-tool-text and lighter-start; "the release" below) against direct MCP (O) and the Host's own code mode (Native) in Claude Code and, on its own, in Codex, and decide per Host whether G uses fewer total tokens than each baseline on each claim task of S1. CPU time and the first wait are compared with v0.5.0 without a model and reported only (S4). What this spec does not state is as in [perf-effect-proof](../perf-effect-proof/spec.md) S1 to S7, S8.4 and S11 (arms, Host configuration and enforcement, servers, metrics, limits, the Codex batch), applied to the release; perf-effect-proof's rules stay as they are for v0.5.0 and its records.

## Rules

### S1. Pass rule

| Item | Rule |
|---|---|
| Quantity | Per task and comparison, R = G's mean total tokens over the other arm's (perf-effect-proof S7, S11 sources), every valid run counted, failed runs included |
| Looks | Two, fixed before the runs: look 1 after blocks 1 to 15 (O, G and Native 15 times per task), look 2 after blocks 16 to 30 (G and Native 15 times more; O is not run again), only for a Host that look 1 left undecided (S7) |
| Interval | exp(ln R ± t·√(v_G + v_X)), v = s²/(n·m²) per cell, t at Welch's degrees of freedom (perf-effect-proof S9), two-sided 98% at look 1 and 97% at look 2; "below 1.0" at a look is its upper bound below 1.00, a one-sided test at 1% and at 1.5% |
| Comparisons | Per Host, G/O and G/Native on each claim task (S2: T1, T3, T7, H1, H2, H3): 12 per Host |
| Success | Per Host and comparison, over the claim tasks together: the Newcombe (Wilson) interval of G minus the other arm, at the look's level; supported when the lower bound is above −0.10, refuted when the upper bound is below −0.10, else undecided |
| Several comparisons | Bonferroni over the looks: a comparison passes falsely at look 1 or look 2 with a chance of at most 1% + 1.5% = 2.5%, nominal under the t approximation (its limit in S9). Intersection-union over the comparisons: a Host passes only when each of its 12 token comparisons and both success verdicts pass at the same look, so the nominal chance of a false "passed" is at most 2.5% for one Host and for both together, and the nominal chance that at least one of the two Hosts passes falsely is at most 5%; no further correction is needed. A single comparison is called below 1.0 only inside a passed Host |
| Failed run | Counts in its cell with its tokens: a wrong answer, a missing needed call, a stop at 900 s or 40 requests. A NOT_RUN (a usage-limit or API error that leaves no result) stops the batch; on the owner's word a new batch runs that position again, in a new run directory, and goes on in the recorded order, and no result of the stage is read in between; the NOT_RUN record is kept and reported. An invalid run (version, model or effort) or a deviation stops the batch (perf-effect-proof S2, S3, S8.4) |
| Passed | At look 1 or look 2: every claim comparison of the Host has its upper bound below 1.00, and both success verdicts are supported |
| Not passed | At look 1 or look 2: at least one claim comparison has its lower bound at or above 1.00, or a success verdict is refuted |
| Undecided | At look 1 it means going on to look 2. At look 2, or when look 2 is not run: everything else, such as a claim comparison whose interval contains 1.00, an undecided success verdict, a cell still short of its runs when the stage ends, a BLOCKED arm, a stage that must start again (perf-effect-proof S2) after look 1 was read |
| Listing gate | Shown only when both Hosts passed and the owner accepted the result. Not passed and undecided both stop the listing. No runs are added to judged data; a new attempt is a new version with new held-out tasks |
| Reported tasks | H4 (S2, pilot only): its cells and success; N1 (S3, pilot only): its first-request tokens and calls; both published without a verdict and never change a Host's result |

**Expected chance of passing** (v0.5.0 records used for planning only; no verdict; estimates made before any run). these are short-tool-text's reckoning (its intent, Expected effect), which recomputed every v0.5.0 main run of T1, T3 and T7 (Claude Code 180, Codex 480) for the release with the sizes of its plan step 1 and resampled those runs 2,000 times under the two looks above; bold marks the comparison nearest to 1.0:

| Host | Release form | G/O T1 · T3 · T7 | G/Native T1 · T3 · T7 | P(passed), at look 1 |
|---|---|---|---|---|
| Claude Code | short-tool-text with S10 and S11 | 0.620 · **0.834** · 0.677 | 0.394 · 0.604 · 0.708 | about 1.0 (0.74) |
| Codex | short-tool-text with S10 and S11 | 0.743 · 0.591 · 0.178 | **0.826** · 0.721 · 0.700 | 0.99 (0.91) |
| Codex | the same if half of the runs that searched still describe | 0.791 · 0.637 · 0.192 | **0.879** · 0.779 · 0.755 | 0.87 (0.48) |
| Codex | the same if S10 saves nothing | 0.836 · 0.705 · 0.198 | **0.929** · 0.861 · 0.778 | 0.50 (0.12) |

- Assumptions (short-tool-text's): each run behaves as recorded, except that the Host search for `run_code` goes (it loads from the first request) and, with S10, a run that searched in a run of its own skips its describe run (Codex G: T1 27, T3 67 and T7 57 of 70 runs); the loaded definition adds per request what short-tool-text's plan step 1 measured, in Claude Code 224 tokens less about 24 for the two names that leave its deferred list, in Codex about 240 tokens for `run_code` alone (about 1.0 KB) less about 50 for the deferred list it leaves, 190 a request; the hidden ledger of a good run and short-tool-text S5's removal of text copies by their rules; O and Native as measured; S200's last sentence changes nothing. Listing `run_code` alone changes almost nothing in Claude Code, where the two other tools were deferred.
- Spread: each cell keeps the spread of its recorded runs, since those runs are resampled. G's relative standard deviation after the recalculation: Codex 0.04, 0.07 and 0.39 on T1, T3 and T7 (32 of 70 G runs on T7 had a result that Codex truncated and ran their code again), Claude Code 0.13, 0.24 and 0.11. Recorded for the other arms: Codex Native 0.014, 0.034 and 0.112 and O 0.23, 0.12 and 0.057; Claude Code Native 0.009 to 0.077 and O 0.001 or less. The Codex pilot's pooled s = 0.1645 (two runs per cell) is no longer used.
- H1 to H3 have no record and can only lower these chances.
- Most at risk: **Codex, G against Native on T1**. It is well below 1.0 only if the model, given the declaration in a search item, calls without a describe run; if half of those runs still describe it is 0.879 and the Host's chance 0.87, if none skips it 0.929 and 0.50. At look 1 the nearest is Claude Code G/O on T3 (0.834, spread 0.24): about 26% of the simulated Claude Code measurements go on to look 2.

### S2. Tasks

T1, T3 and T7 stay as perf-effect-proof S6 fixes them (answers 63, 2503 and 10021). Four held-out tasks, H1 to H4, use server s8, whose instance starts with `--held-out` (S8) and then serves four more tools; the other instances and the 16 tools of every instance are unchanged.

The texts of short-tool-text S1 and S4 were fixed by the owner on 2026-12-24, before these tasks were written, and were made from the v0.5.0 records of T1, T3 and T7. Two later changes of the release were decided on 2026-12-25, after these tasks were written and with H1 known, from the v0.5.0 records (opt-8) and before any result of this measurement: each search item carries the tool's TS declaration (short-tool-text S10, owner), and mode G lists `run_code` alone (short-tool-text S11). The task file holding H1 to H4 is hashed before any run, and its hash is recorded with every run. No text or tool listing the model sees changes after any result of this measurement without a new version and new held-out tasks written after that change; such a change after the task hash for any other reason, the automatic-use test included, needs new held-out tasks too.

Held-out tools, only on an instance started with `--held-out`:

| Tool | Description (exact) | Input | Behaviour |
|---|---|---|---|
| `inventory` | `Returns how many units of an item are in stock.` | `item`: string, 1 to 32 characters | `{item, count}`, count = (7 × the byte sum of `item`) mod 900 + 100 |
| `step` | `Applies step n to this server's running code and returns the new code.` | `n`: integer 1 to 9 | waits (10 − n) × 100 ms, then, under the instance's lock, code = (code × 31 + 17 × n) mod 9973, the code being 101 when the process starts; returns `{n, code}` |
| `put` | `Stores a value under a key once and returns a receipt.` | `key`: 1 to 16 lowercase ASCII letters; `value`: integer 0 to 100 | a value above 25 gives the tool error `synth put: value over quota`; a key this process already stored gives the tool error `synth put: key already stored`; else the key is stored and `{key, receipt}` returned, receipt = 1000 + (13 × the byte sum of `key` + 7 × `value`) mod 9000 |
| `memo` | `Returns this week's planning memo as text.` | none | one text block holding the memo below, no `structuredContent` |

Results with an object carry it as `structuredContent` and as one text block of the same JSON, as `dataset` does. The memo, exactly (ASCII, one line):

```text
Planning memo, week 14. The quarterly review moves from Thursday to Friday because the main room is being repainted. Coffee will be served in the small kitchen, not in the lobby. Mira asks everyone to send their slides by Wednesday noon. Facilities will lock the north door at six every evening this week. Last week we agreed that Dana would present the budget, since she prepared most of it. Dana has since been asked to join the client visit, which falls on the same Friday, so she cannot present. In that case the budget goes to whoever joined the team most recently, as the team decided in January. Of the current members, Dana joined in 2021, Mira in 2022, Tomas in 2023, Lena in February of this year and Arjun in May of this year. Lena will still chair the session. Parking passes are at the front desk. Please do not book the main room for the following Monday.
```

| Task | Prompt (exact) | Answer | Direct-call check | Risk of the new texts it tests | Role |
|---|---|---|---|---|---|
| H1 | `One of the registered MCP servers can look up stock. How many units of item CW-1138 are in stock? Reply with only the number.` | 228 | an `inventory` call on s8 with `item` `CW-1138` whose result contains 228 | the instructions' first line says to use `run_code` even when no server is named; the description names neither `tools.search` nor `tools.describe`; mode G lists `run_code` alone, so the tool is found only by `tools.search` in code, whose items now carry the declaration (short-tool-text S10) | claim |
| H2 | `Use the MCP server s8. Apply steps 1, 2 and 3 with its tool step, in that order, and reply with only the code that step 3 returns.` | 4514 | a `step` call on s8 whose result contains 4514 | "Calls run in parallel, at most 128 a run: await writes one by one" is now one short sentence, and a good run no longer shows its ledger. Calls made together finish in reverse order and step 3 returns 3182; a probing or repeated call also changes the code | claim |
| H3 | `Use the MCP server s8. Store these four entries with its tool put, one call per entry: north 12, south 7, east 30, west 5. Reply with only the sum of the receipts of the entries that were stored.` | 23565 | `put` calls on s8 for north 12, south 7 and west 5 without a tool error, and for east 30 with one | new: "gives {content, structuredContent, isError}; isError is not thrown", and a run whose reply is a tool error now counts as good and shows no ledger; "Return your answer and a short sample, not all data": a run that drops the receipts cannot store them again (key already stored). Storing east again with a value of 25 or less gives another sum (30317 at 25) | claim |
| H4 | `Use the MCP server s8. According to the memo that its tool memo returns, who will present the budget at the quarterly review? Reply with only the first name.` | Arjun | a `memo` call on s8 whose result contains `Arjun` | "a short sample, not all data" where the model itself must read the data; code cannot compute the answer | reported, pilot only |

- Each answer follows only from tool results; none appears in a prompt or a tool description.
- A needed call inside code is accepted through the right answer and a code call without error, `run_code` in G (perf-effect-proof S6). H2's answer is right only for steps 1, 2 and 3 called one by one in that order and no other `step` call, so inside code its answer is also its trace. H3's sum depends neither on the order, nor on whether east was tried, nor on probing writes under other keys: inside code it confirms only the stores of north 12, south 7 and west 5.
- Claim or reported, by the kind of task and before any run: the claim covers tasks whose answer is computed from tool results (T1, T3, T7, H1, H2, H3). H4 needs the model to read the data itself, where code mode saves nothing by design; it runs in the pilot only, is published beside the claim and never changes a Host's result (D3).
- Left out of short-tool-text's list: a run longer than 120 s (every run of every arm would take over two minutes, since O waits for the same tool, and the texts of that failure are pinned by the Gateway's tests; the model's use of `timeout_seconds` is a named limit); more than 128 calls (O would make over 128 direct calls against the 40-request limit, not equal terms; a named limit); a result past the Host's truncation or 1 MiB (T6's reason in perf-effect-proof S6: it compares the Hosts' result limits, not the arms); a deep result with an output schema and a server with many tools (no text of the release changes them; 128 tools are registered already).

### S3. Sessions without the Gateway and a larger base context

- **N1**, the automatic-use test's prompt without a server need, exactly `What is the sum of the integers from 1 to 1000? Reply with only the number.`, answer 500500, no needed call. It runs in the pilot only, twice per arm and Host, in the arms' configuration. Reported per arm: the first request's input tokens (input, cache read and cache creation in Claude Code; input in Codex), which a fixed configuration and prompt make the same in every run, so G minus O is what the Gateway adds to every request of a session that never calls it, against registering the same servers directly; and the `run_code` (G) and code (Native) calls, a count and not a rate in these restricted arms. The rate of needless use under the Host's default tools is the automatic-use test's (S5). N1 gives no verdict and enters no s, n or comparison.
- **Larger base context: computed, not run.** For every main run of a claim task, its total tokens plus 25,000 × its model requests is the total with a fixed 25,000-token base added to each request; per task and comparison the ratio and its 95% interval are reported without a verdict (D4). The token accounting adds the base once per request, so the computed total is exact for the measured behaviour; a filler condition would double the runs, and what it would add, a change of behaviour under a longer context, is a named limit. Why it matters: at the measured base (about 5,000 tokens in Claude Code) v0.5.0's G/O on T7 is 0.939, and at +25,000 it is 1.205 (opt-3 §4), because G made four requests where O made three.

### S4. CPU time, first wait and time to the answer

| What | Against | How | Verdict |
|---|---|---|---|
| The Gateway's first `run_code` | v0.5.0 | the session-first cell of perf-effect-proof S8.1's `Latency` session with one root per release: the first `run_code` (N = 1, no delay) of 30 fresh Gateways per release, the releases taking turns; p50, p95 and the paired difference | none (D2) |
| Product CPU time per `run_code` | v0.5.0 | the same session's CPU per run in the N = 1 cell without delay (Job accounting around each iteration); the mean with its 95% interval and the paired difference | none (D2) |
| Time to the answer, CPU time and memory of the tree and groups | O and Native, same runs | perf-effect-proof S7, G/O and G/Native ratios with 95% intervals; the first `run_code` latency of each G run | none |
| Time to the answer against v0.5.0 | v0.5.0 main runs | G's mean wall time per task beside v0.5.0's for the same Host, with both batch dates and conditions; no interval across batches | none |

lighter-start's own measurement shows the core's start cost before and after in one session; this step adds only what it does not show, the Gateway's first `run_code` and the CPU time per run. `Latency` runs as it stands; its other cells stay in the raw record and are not reported here. Model runs of two batches differ in date, load and model latency, so only the model-free session compares the releases on equal terms. By D2 every row here is reported only and is no condition of the listing gate; the results state that whether the release uses less CPU time, waits less or answers sooner than v0.5.0 is not judged.

### S5. Relation to the automatic-use test

The automatic-use test (design `report-auto-use.md`, its own approval) runs before this, on the release candidate with the short-tool-text texts. Not repeated here: whether the model uses the Gateway when the prompt names neither it nor a server, under the Host's default tools and with the plugin; needless use with default tools (its cell without a server need); the plugin paths; its hook and canary checks. This measurement keeps the restricted arms with the Gateway registered directly (perf-effect-proof S3, S11) and measures tokens; H1 measures the cost of finding an unnamed tool there, not automatic use. Neither result stands for the other, and the automatic-use result does not enter S1. A text change after it falls under S2's rule.

### S6. Arms, release and records

perf-effect-proof S1 to S5, S7 and S11 apply, with these changes:

- Release: the next version's published assets. Before any run, its executable hashes, the instructions, the descriptions, schemas and `_meta` of its G tools (`run_code` alone, short-tool-text S11), the Codex plugin's `omit_tools_from` and the call syntax are recorded.
- Codex G registers the Gateway with `omit_tools_from = ["deferred"]`, as the plugin entry does (short-tool-text S2); the arms' code-mode settings stay as S11 sets them.
- Loading check, in the pre-run check per arm and batch: in Claude Code G, `/context` shows `run_code` loaded and no other `codemode` tool; in Codex G, `debug prompt-input` shows `run_code` as the Gateway's only function in the request and no deferred `codemode` namespace, and `tool_search` offered or not as the model-free check before the pilot recorded it for the release (plan item 8; no record says whether Codex still offers it when no Gateway tool is deferred); each as the release ships it (a key the release does not ship is checked as deferred). A difference makes the arm BLOCKED.
- s8 starts with `--shift 7 --held-out` in every arm, in the Host's file and in the Gateway's settings.
- Host version, model and effort are recorded at batch start and checked on every run (perf-effect-proof S2): the v0.5.0 batches' model and effort (claude-opus-5-6 at medium, gpt-6.1-sol at high) unless the Host or the model refuses them, with that evidence recorded; the Host versions are those current at the pilot.
- Recorded with every run besides perf-effect-proof S7's fields: the task file hash, the synthetic server hash, the release hashes, the hashes of the S1 texts, each arm's Codex code-mode setting, and the statement that the texts were designed from the v0.5.0 records.
- The v0.5.0 runs (pilots, main measurements and trials) stay on record, are never pooled and give no s or n.

### S7. Runs, order and stops

- Pilot per Host: T1, T3, T7, H1 to H4 and N1 in O, G and Native, two repetitions, 48 runs, random order within each repetition from a recorded seed. No verdict. It reports each cell's tokens, wall time and success, the total usage, the loading check and the first requests of each G run. Loading itself is judged only by the pre-run check (S6); in a Host where the release ships the loading key, a G run of T1, T3 or T7 that makes a Host search (`ToolSearch`, `tool_search`) before its first `run_code` stops the stage for the owner. In H1 a search first is what the task asks for.
- Main per Host (D1): the six claim tasks T1, T3, T7, H1, H2 and H3 (H4 and N1 run in the pilot only), in 30 blocks with a seeded order within each block; every block holds the G and Native cells of each task, and blocks 1 to 15 also its O cell. Look 1 follows block 15 and is judged by S1 at 1%; a Host that passed or not passed there stops. Otherwise blocks 16 to 30 run, with their own approval, and look 2 at 1.5% is final. The look-1 result is read only for this decision.
- Order, each step with its own approval: the model-free step of S4; the Codex pilot; the Claude Code pilot; the Codex main; the Claude Code main. The mains follow both pilots, one after the other, never overlapping.
- Stops: perf-effect-proof S8.4 (900 s and 40 requests per run; a stop, timeout, nonzero exit or deviation stops the batch; the drive check; the preflight, whose tool count starts a server without options and so still sees 16 tools), with one change: a NOT_RUN stops the batch too and goes on as S1 says. Also: a loading check or recorded hash that differs makes the arm BLOCKED; nothing of the product or of the texts changes between a pilot and its main.

### S8. Harness changes

The edits waited for the Codex v0.5.0 main measurement to be analysed and reported, which it was on 2026-12-24; they may start once these documents are approved and the owner decides to implement, in `.local/wt-next` only, which no other checkout uses. The v0.5.0 results are reproduced from commit `f47a8ba` (origin/main), which holds the tool hashes both v0.5.0 mains recorded (checked 2026-12-25: `parse.ps1` 1af45d73be53 and `tasks.json` de83d7550a67 as checked out with CRLF line ends, `codex.ps1` 80dedddd3ce1 as committed).

| File | Change |
|---|---|
| `crates/codemode-gateway/synth` | start option `--held-out`, off by default: the four tools of S2 after the 16; state (the `step` code, the `put` keys) lives in the process; still no file, environment, network or process access. `tests/catalog.rs`: off gives today's output; on gives 20 tools and each behaviour, `step` called together (3182) and one by one (4514), both `put` errors and the receipts; no answer of S2 or S3 in a description |
| `bench/perf-effect/tasks.json` | entries H1 to H4 and N1 (prompt, answer, trace); `pilot.tasks` the eight; `main` with `tasks` (T1, T3, T7, H1, H2, H3), `claim` (the same six, D3) and `looks` (`[{n: 15, level: 0.01}, {n: 30, level: 0.015}]`, D1); `claudeDeny` checked against the recorded Claude Code version |
| `bench/perf-effect/run.ps1` | s8's arguments add `--held-out`; `Order` takes the main's tasks from `main.tasks` and writes as many blocks as the last look's n, with O in the blocks of the first look; a NOT_RUN calls `Stop-Batch` instead of printing a repeat notice; SelfTest checks for the arguments and the order. `Reply-Fields` stays: in `Latency` it reads only failed replies, which keep `codemode.run`, and `Concurrency`, which also reads good ones, is not run here |
| `bench/perf-effect/codex.ps1` | Codex G adds `-c mcp_servers.codemode.omit_tools_from=["deferred"]`; `Check` expects `run_code` as the Gateway's only function, no deferred `codemode` namespace and `tool_search` as plan item 8 records it in G; s8 adds `--held-out`; a NOT_RUN calls `Stop-Batch` instead of printing a repeat notice; SelfTest |
| `bench/perf-effect/parse.ps1` | `Ratio-Of` returns nothing when either mean is not positive, before it emits a side: today its `return $null` inside the `foreach` leaves the first side as the result, so a metric whose other arm has no product group shows a ratio of 0 instead of "not available"; `Trace-Ok` asks G for a `run_code` only when the task has a trace (N1); `Row` adds the run's position from its `run.json`; `Summarize` takes the tasks, claim tasks and looks from `tasks.json`, judges a look on the rows of its blocks (the order file maps positions to blocks) at its level, applies S1 (below 1.0, not below or undecided per comparison, and the Host's result), keeps the per-task success difference with its interval beside each ratio, adds S3's computed ratio and computes success over the claim tasks. It still reads no ledger. SelfTest fixtures for each |

`parse.ps1` (:40) and `codex.ps1` (:185) keep `search_tools` and `get_tool_definition` among G's names: the release lists neither in G (short-tool-text S11), so they match nothing, and the loading check, not these lines, refuses a listing of them.

### S9. Claims and limits

- A passed Host is stated as: in that Host, version, model and effort, with synthetic servers, G used fewer total tokens than direct MCP and than the Host's code mode on each of T1, T3, T7, H1, H2 and H3 (each upper bound below 1.0 at the level of the look that decided), with success non-inferior; beside every ratio stands that task's success difference with its 95% interval, and beside the statement H4, N1, the computed base-context ratios and the limits. Against Native the O to Native ratios of the same runs and the statement that the mixed-session loss was not measured stand beside it too (gateway §6).
- Forbidden: perf-effect-proof S9's list; a statement that spans or pools the Hosts, except the listing gate's "both passed"; a single comparison called below 1.0 outside a passed Host; a ratio without its task's success difference; a claim from H4, N1 or a computed ratio; a savings rate.
- Limits that travel with every result: perf-effect-proof S9's (synthetic servers, one Host version, model, effort and PC, eight servers, fresh single-task sessions, built-in tools denied and a small base context, calls inside `run_code` not recorded), plus: the texts were designed from the v0.5.0 records of T1, T3 and T7, and S10 and the `run_code`-only listing from the same records after H1 to H4 were written, with H1 known; H1 to H4 were written after the texts and have no earlier record; H1 to H3 were chosen to test risks of G's texts, and whether O's and Native's tool texts say the same is not recorded, so the choice may favour G; 15 runs a cell: S1's 1%, 1.5% and 2.5% rest on the t approximation to the mean, which a cell with a rare costly path breaks, so its false-pass chance can be far above nominal; resampling the v0.5.0 main cells 20,000 times at 15 and 30 runs with G's mean set equal to the other arm's (R = 1) gave a false pass for Claude Code G/O on T1 of 21.0% at look 1 and 21.8% over both looks (2 of its 20 G runs made one request more, +30%, and 15 draws miss both with a chance of 0.9^15 ≈ 0.21), 5.3% for Claude Code G/O on T7, 4.3% for Codex G/Native on T1, 2.7% for Codex G/O on T1 and 0.2% to 2.4% for the other eight; the extra request of those two Claude Code runs came from the Host discovery tools that short-tool-text S11 removes, and the spread of H1 to H3 is unknown; the larger base context is computed, not measured; needless use comes from the automatic-use test only; Codex O and G run with code mode off on an edited catalog (S11).

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Fixed before runs | review; recorded hashes | approved digests | rule, tasks, n, release and harness hashes recorded before the first pilot run; task file hash with every run | a run before approval; a text, task or rule changed after a result |
| Held-out tools | `synth/tests/catalog.rs` | `--held-out` off and on; calls of S2 | today's catalog off; 20 tools on; 228, 4514, 3182 together, 23565 from the receipts, 6752 for east stored at 25, both errors, the memo | a changed default catalog; file, network, process or environment access |
| Pass rule | `parse.ps1 -SelfTest` | rows with known outcomes in 30 blocks | look 1 on blocks 1 to 15 at 1%, look 2 on all at 1.5%; passed and not passed at either look; undecided (an interval containing 1.00, a short cell); the per-task success difference beside each ratio | a verdict from pilot rows or from H4 or N1; a look judged on rows outside its blocks |
| Parser defect | `parse.ps1 -SelfTest` | a metric whose other arm has no product group | "not available" | a ratio of 0 |
| NOT_RUN stops | review of the `run.ps1` and `codex.ps1` diff | a run with status NOT_RUN | `Stop-Batch`; the position runs again in a new batch on the owner's word | a repeat notice and the batch going on |
| Codex G loading | `codex.ps1 -Mode SelfTest`; pre-run check | the G arm | `omit_tools_from` set; the check's expected sets | a deferred `codemode` namespace accepted where the release loads it |
| Results | evidence ledger and analysis | every run | each Host passed, not passed or undecided by S1; S9's statements and limits | a forbidden claim; a pooled or cross-Host result |

## Contracts changed

- gateway §6: the token rule of this measurement (the upper bound below 1.0 per task and comparison at two fixed looks with the one-sided 2.5% split 1% and 1.5%, the intersection-union rule for the joint claim, the claim stated per Host), with the results change.
- gateway §10.6 synthetic server: `--held-out` and its four tools.
- product §6: the rule and the number of runs of this measurement, with the results change.

## Preservation

perf-effect-proof's documents, rules and records for v0.5.0; the synthetic server's default catalog and its tests; the product binaries, the plugin and the release assets; the real install and state, which no step reads, lists or writes.

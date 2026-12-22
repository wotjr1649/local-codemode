# Spec: Performance and effect proof
Status: draft

## Goal

In Claude Code, measure G against O and Native on fixed synthetic MCP tasks under the claim target of the [intent](intent.md): (a) total tokens and turns, (b) task success, (c) added latency per run. This revision replaces the v0.1.1 revision, which was never run. Latency without a model (S8.1) is measured on v0.3.1 and again on the next version; every model run (S8.2, S8.3) measures the next version.

## Rules

### S1. Arms

| Arm | Claude Code code mode | Tool search | MCP path |
|---|---|---|---|
| O | off | Host default (on), `ToolSearch` allowed | the synthetic servers registered directly in the Host |
| G | off | the same | the disposable Gateway (S2) in mode G, the synthetic servers in its settings |
| Native | on | the same | the synthetic servers registered directly in the Host |

The H arm and every Codex arm are superseded and not run; their harness paths stay unused. Native runs model-generated code outside the MXC Worker only under the AGENTS.md exception for measurements against `run_code`; an arm whose pre-run check (S3) fails is BLOCKED and is not run.

### S2. Release, versions and disposable install root

- `<root>\bin\` holds the three product executables of one release's published assets, each equal to that release's `SHA256SUMS`; the state root is `<root>` (gateway §10.2: a `bin` outside the installed layout), with `settings.json` written per arm in that release's format. The synthetic server, built from the repository with its hash recorded, lives in `<root>\synth\`, outside the image directory. Each release has its own root.
- The releases: the v0.3.1 published assets (the same bytes as the owner's install) for the "before" of S8.1; the next version for the "after", the pilot and the main measurement. When the next version is released, its executable hashes, its `run_code` tool description and its call syntax are recorded before any run on it.
- The Host registers `<root>\bin\codemode-gateway.exe serve --host claude-code` directly in the run's configuration; the plugin and the real install and state roots are not used, read or listed.
- The Claude Code version, the model ID and the effort level are recorded when a batch starts, passed on every launch (`--model`, `--effort`) and checked on every run; auto-update is off in the run's environment (`DISABLE_AUTOUPDATER=1`). A run whose version or recorded model differs is invalid and stops the batch. All batches of one stage use the same three values; if one must change, the stage starts again and the runs are not pooled.
- Before the first Worker run: the core doctor of C-08, `<root>\bin\codemode.exe doctor --json`, exits 0 with the state root `<root>` and the verdict `Ready`; then the conformance `smoke` case in the C-09 form against the disposable copies must PASS. Before each later batch, the core doctor must report `Ready` again.
- Each run starts from a fresh disposable working directory; transcripts and records are copied to `.local/c-perf/runs/`.

### S3. Host configuration and enforcement

"Every other tool and server denied" is met by Host-enforced configuration, checked before the runs, and by each run's own record, checked after it. No proxy or substitute model endpoint is used.

- Every run is an interactive session that the runner starts in a dedicated herdr pane, in the run's fresh working directory: `tether --timeout 900 -- claude --strict-mcp-config --mcp-config <arm file> --setting-sources project --settings <arm settings> --permission-mode dontAsk --model <id> --effort <level>`.
- Allowed: the arm's MCP tools and `ToolSearch`; in Native also the code-mode tools of the recorded version (`REPL`, and `Poll`, through which it returns results). `ToolSearch` only loads definitions and `Poll` only returns results of allowed code, so both are part of the measured Host behavior. Every other built-in tool that version lists is in `permissions.deny`, `REPL` included in O and G. Explicit denial is needed because `dontAsk` only refuses calls that would ask. Rules apply under each tool's own name inside code too. The settings also set `disableAllHooks`.
- Environment: `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` in Native only and removed otherwise; `ENABLE_TOOL_SEARCH` and `MAX_MCP_OUTPUT_TOKENS` removed in every arm, so the Host defaults apply.
- Pre-run check, once per arm and batch, with no model call: the lead records `/mcp`, `/permissions` and `/context` and confirms the arm's servers and tools, deferred MCP definitions, and no user instruction file or plugin. The hashes of the arm files are recorded, and every later run of that arm in the batch must generate equal files. A mismatch makes the arm BLOCKED.
- After each run, `parse.ps1` lists every tool call and attempt the transcript records. Claude Code records only the code call, not the calls inside it. A call or attempt outside the arm's set is a deviation: the run counts as a failure, the batch stops (S8.4), and the arm stays BLOCKED until its configuration is corrected and re-approved.
- The user's own Host configuration and authentication are not changed. A documented flag or variable that is missing or behaves differently in the pre-run check makes the arm BLOCKED.

### S4. Servers and scale

Eight instances `s1` to `s8` of the synthetic server, 16 tools each (128 tools), in every arm of the pilot and the main measurement. Instance `sK` starts with `--shift K-1`. Eight is the chosen scale, not a product limit.

### S5. Synthetic server

- `dataset {page?: 1..4}` returns a fixed page of 50 records `{id, category, amount}` as `structuredContent` and one text block with the same JSON; `id` runs from 1 to 200, `category = ["a","b","c","d"][(id*3) % 4]` and `amount = (id*37 + shift) % 97 + 1`.
- New start options, both off by default: `--delay-ms <0..5000>` (every `tools/call` waits that long before it answers, and the waits of concurrent calls overlap; needed by S8.1) and `--shift <0..7>` (the `shift` above; 0 gives today's data; needed by S8.2 and S8.3). The catalog keeps its 16 tools. The server still reads no file or environment variable, opens no network and starts no process. The catalog test pins the output.
- The fixed `slow` tool cannot replace `--delay-ms`: 16 calls of 7 s exceed the 20 s execution limit of v0.3.1.

### S6. Task set (fixed; prompts, expected answers and trace rules in the task file)

Each answer can only be derived from the tool results it needs: no answer appears in a prompt or a tool description.

| Task | What the model must do | Answer | Direct-call check |
|---|---|---|---|
| T1 small call | report the amount of record 41 on page 1 of `dataset` on `s1` | 63 | a `dataset` call for page 1 |
| T3 four pages | sum `amount` over category b on all four pages of `s1` | 2503 | `dataset` pages 1 to 4 on `s1` |
| T7 sixteen pages | sum `amount` over category b on all four pages of `s1`, `s2`, `s3` and `s4` | 10021 | `dataset` pages 1 to 4 on each of the four (16 calls) |

The T7 prompt says that the four servers hold different records. Its answer follows from S5: category b is `(id*3) % 4 = 1`, so `id % 4 = 3`, the 50 ids 3, 7, ..., 199, and on `sK` the amount is `(id*37 + K-1) % 97 + 1`.

| Server | Page 1 | Page 2 | Page 3 | Page 4 | Sum |
|---|---|---|---|---|---|
| s1 (shift 0) | 636 | 586 | 610 | 671 | 2503 |
| s2 (shift 1) | 648 | 599 | 622 | 684 | 2553 |
| s3 (shift 2) | 660 | 515 | 634 | 697 | 2506 |
| s4 (shift 3) | 672 | 528 | 549 | 710 | 2459 |
| Total | | | | | 10021 |

T2, T4, T5 and T6 stay in the task file and are not run. T6 is left out of the verdict because its 200,000-character result meets Claude Code's own limit for a direct MCP result (documented default 25,000 tokens; a larger result is saved to a file, which the arm may not read), while `run_code` code returns only the length: T6 would compare result limits, not the arms on equal terms.

- A call that the Host records directly must pass the direct-call check, with its arguments and result.
- A call made inside code is accepted through its answer: the code call that holds it must be recorded without error, and the answer must be right. In G a `run_code` call is required.
- A run succeeds only when all of these hold: the Host exits 0 without a stop or timeout, the answer is right, every needed call is shown as above, and no call or attempt is outside the arm's set.

### S7. Metrics and sources

For the model runs; S8.1 has its own.

| Metric | Source |
|---|---|
| Total tokens | transcript usage taken once per model message ID, from the last entry of that ID: input + output + cache read + cache creation, also reported separately |
| Turns (model requests) | distinct model message IDs |
| Tool calls | tool-use entries by name, `ToolSearch` and `Poll` included |
| Wall time | prompt entry to final answer entry, transcript timestamps |
| Tool latency | tool-use entry to its result entry |
| Memory | sampler every 100 ms over the run's process tree from the Host's `tether` process, membership refreshed every second; per process (PID and creation time); short peaks are lower bounds |
| Startup | per Gateway and server process, its creation time to the run's first tool call; Worker startup is inside `run_code` latency |

Only usage the transcript records is counted. A metric the source cannot give is recorded as not available, and a claim that needs it is undecided. Recorded per run: Claude Code version, model, effort, launch arguments, task file hash, executable hashes, batch, order seed and position.

### S8. Steps and limits

#### S8.1. Step 1: latency without a model, before and after (own approval each time)

A fixed script is an MCP client over stdio; no Host and no model take part, so it measures the mechanism's own cost, not Host latency. Its `run_code` code is fixed reviewed code. It runs on v0.3.1 ("before") and again on the next version ("after").

- Paths: direct (the script calls the synthetic servers) and `run_code` (the script calls the disposable Gateway in mode G with the same servers; the code makes the calls).
- Servers: one without delay and one with `--delay-ms 500`.
- Cells: N = 1, 4 and 16 sequential `echo` calls with no delay, and N = 16 with the delay. The two 16-call cells are the cost of serial calls.
- The "after" run adds one cell, once the contract of parallel calls exists: the 16 delayed calls made in parallel through `run_code`. It has no direct pair: only its `run_code` p50 and p95 are reported.
- 30 timed iterations per cell and path, after one untimed warm-up per server and path whose time is reported as the first call; the order is shuffled per iteration from a recorded seed. Time runs from writing the first request to reading the last reply, on a monotonic clock (`Stopwatch`). Request lines are built before the timer starts; inside the timed span the script only writes and reads lines, and it parses them afterwards. It waits for a reply at least as long as the Host-visible worst case (53 s in v0.3.1, gateway §11.8); an overrun is a failed iteration.
- One Gateway process (`serve --host claude-code`) and one direct session per server serve the whole run; the negotiated MCP revision of each path is recorded.
- Bounds: the whole latency run is under `tether --timeout 3600`, and `tether --list` confirms afterwards that its tree has exited.
- Report p50 and p95 (nearest rank: of 30, the 15th and the 29th) of each path and of the paired difference, which is the added latency per run. A failed iteration is not dropped: it ranks as the slowest value, for its path and for the paired difference, and the number of failures is reported.
- Stop: at the first `CleanupFailed` reply the script stops, writes what it has, marks the remaining iterations NOT_RUN and exits with code 4. A failed iteration's row keeps the reply's code, stage, status, cleanup, limit kind and observed value, without free text, and percentiles are given only for complete cells.
- Concurrency (a separate run on a new root per value): 1 to 16 Gateway processes on one root each send one `run_code` at the same moment, three calls of 5 s each, in three rounds after one untimed warm-up each. It records each run's total time (minus 15 s: the start and end cost) and, sampled every 200 ms, private bytes and working set per image. It stops the same way, also at a lock left behind.
- Scan time: the core doctor 30 times, each under `tether --timeout 60` as C-08; p50 and p95 of `denyScan.took_ms` (C-08).
- Comparable runs: the "after" uses the same synthetic server binary, equal by hash, and the same script except that its `run_code` code may differ in the call syntax of the release, if that changed, and adds the parallel cell; that diff is recorded. In the same session the script also runs again on the v0.3.1 root, so that a change of the PC is not read as a change of the product.

#### S8.2. Step 2: pilot (next version, own approval)

T1, T3 and T7, the arms O, G and Native, two repetitions: 18 runs, no warm-up runs, random order within each repetition from a recorded seed. No verdict comes from the pilot. It reports tokens and wall time per cell and the total usage; the main measurement's cost is estimated as ten times that usage. Pilot runs are not pooled into the main measurement.

#### S8.3. Step 3: main measurement (next version, own approval, after the pilot cost is known)

The same nine cells, 20 repetitions: 180 runs in 20 blocks of the nine cells, random order within each block.

#### S8.4. Limits

- Per run: 900 s under `tether`, which owns the Host process tree independently of the runner, and at most 40 model requests, after which the runner ends the session through the pane. A run stopped by either limit counts as a failure with its tokens and is reported separately.
- A stop, a timeout, a nonzero exit or any deviation from S1-S3 stops the batch. The runner refuses further runs until the tree's exit is confirmed with `tether --list` and a new batch starts with a fresh core doctor check; the recorded order then continues.
- A run ended by an API or rate-limit error that the transcript records has no result: NOT_RUN, repeated once after the last block.
- Before any model run the runner refuses unless the root was prepared and its executables still match, the batch has a core doctor `Ready`, the smoke PASS is recorded, and each synthetic server lists 16 tools. The Gateway's own `run_code` limits apply unchanged.

### S9. Analysis and claims

Each comparison (G against O, G against Native) is judged from the main measurement only, on the next version.

- Tokens, per task: the ratio of G's mean total tokens to the other arm's, all runs included, failures too; 95% percentile bootstrap interval (10,000 resamples within each cell, fixed seed). Supported when the upper bound is at most 1.10, refuted when the lower bound is above 1.10, else undecided.
- Success, the three tasks together (60 runs per arm): the difference G minus the other arm, 95% Newcombe (Wilson) interval. Supported when the lower bound is above -0.10, refuted when the upper bound is below -0.10, else undecided. Per task the difference and interval are reported without a verdict: with 20 runs per arm even 20 of 20 against 20 of 20 spans 0.16 each way.
- The claim "tokens on T non-inferior, success non-inferior over the three tasks" is supported when the token verdict of T and the success verdict are both supported, refuted when either is refuted, else undecided. Results are reported per task, with no average over tasks: T1 may well cost more with `run_code`, and that stands as measured.
- Turns and wall time: ratios and intervals per task, no verdict. Added latency is published as measured (S8.1 and wall time).
- Before and after (S8.1): p50 and p95 of each cell for both releases, published as measured with the test conditions, no verdict.
- Six token verdicts and two success verdicts carry no multiplicity correction, and the report says so.

Limits that travel with every result: synthetic servers (small fixed data, local, no authentication or real delay); one Host, version, model, effort level and PC; one scale of 8 servers; fresh single-task sessions, no mixed sessions; built-in tools denied, no plugin or user instructions and the Gateway registered directly, so the base context is smaller than a normal session's and ratios do not transfer to one; calls inside code are not recorded, so O has a stricter trace check than G and Native.

Forbidden claims: that G replaces Host code mode; that G is better than, or has an advantage over, Native or O (gateway §6 also needs the mixed-session loss, not measured); a savings rate or a promise of savings; anything about Codex, H, other versions or models, real servers or mixed sessions; a token, turn or success result for v0.3.1 or a change in them against it (no model run measures v0.3.1); an effect of parallel calls beyond what the S8.1 cells time; any effect of a longer run limit, which no cell reaches; security beyond conformance PASS items.

### S10. Results and publication

Raw values stay in `.local/c-perf/`; the redacted summary goes to `artifacts/perf-effect-proof/verification.md`. The tracked results change (README, README.ko.md) carries aggregated results with their test conditions after owner review, and no personal data or machine identifiers. The architecture comparison (where code runs, isolation, discovery, result limits, transports, published numbers with conditions) for Claude Code Code Mode, Codex code mode, Cloudflare Code Mode, cmcp, Skarn and Bifrost cites a primary source per fact, and each improvement candidate gets its disposition.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Intent AC1: fixed before runs | review of this spec, the task file and the harness | approved digests | release hashes, tool description, call syntax, task file and harness hashes recorded before the pilot and unchanged in the main measurement | a run before approval; a margin or rule changed after main data |
| Synthetic server, step 1 | `synth/tests/catalog.rs` | delay, concurrent delayed calls, bad values | each call waits; concurrent waits overlap; bad values refused | file, network, process or environment access |
| Synthetic server, pilot | `synth/tests/catalog.rs` | shift 0 and 1 to 7, bad values | pinned records; shift 0 equals today's; bad values refused | a change of the catalog |
| Before and after comparable | step 1 records | both runs | same synthetic server hash; script diff recorded and limited to the code differences of S8.1 | a comparison across different scripts or servers |
| Disposable root | S2 preflight | the disposable copies | hashes equal `SHA256SUMS`; `doctor` names `<root>` and `Ready`; smoke PASS | reading, listing or writing the real install or state root |
| Arms restricted | S3 check and audit | each arm and run | configuration as S3; no call or attempt outside the arm's set | a run continuing after a deviation; a change to the user's Host configuration or authentication |
| Usage counted once | `parse.ps1` fixture | a transcript with several entries per message ID | tokens and requests counted once per ID | double counting |
| Verdicts | `parse.ps1` summary fixtures | rows with known outcomes | each of supported, refuted and undecided as S9 | a verdict from pilot rows |
| Intent AC2, AC3 | evidence ledger and analysis | every run | S7 fields, success by S6, NOT_RUN or BLOCKED where applicable; claims by S9 | a PASS or claim for an unrun arm; a forbidden claim |
| Intent AC4, AC5 | results change | comparison and candidates | every fact cited, every candidate disposed | an uncited number, a machine identifier |

## Contracts changed

- gateway §10.6 synthetic server: `--delay-ms` (with step 1); `--shift` and the `dataset` row (with the pilot part) (S5).
- gateway §6: the S1 arms this measurement runs.
- product §6: the margins, repetitions and measured Host (with the results change).

## Preservation

Product binaries, the plugin, release assets and the real install and state roots do not change; the existing synth catalog rows and tests stay; the Gateway workspace checks of AGENTS.md exit 0 after the synth change.

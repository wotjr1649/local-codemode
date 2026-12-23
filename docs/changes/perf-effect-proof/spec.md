# Spec: Performance and effect proof
Status: draft

## Goal

In Claude Code, measure G against O and Native on fixed synthetic MCP tasks under the claim target of the [intent](intent.md): (a) total tokens and turns, (b) task success, (c) added latency per run, (d) CPU time and memory of the session's process tree. Tokens and success are judged for non-inferiority and then, where that is supported, for superiority (S9); the other axes are published as measured. This revision replaces the v0.1.1 revision, which was never run. Latency without a model (S8.1) is measured on v0.3.1 ("before") and again, with CPU time and memory, on v0.3.1 and the next version (v0.4.0) in one session ("after"); every model run (S8.2, S8.3) measures the next version.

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
- The releases: the v0.3.1 published assets (the same bytes as the owner's install) for the "before" of S8.1 and again in its "after"; the next version for the "after", the pilot and the main measurement. When the next version is released, its executable hashes, its `run_code` tool description and its call syntax are recorded before any run on it.
- The Host registers `<root>\bin\codemode-gateway.exe serve --host claude-code` directly in the run's configuration; the plugin and the real install and state roots are not used, read or listed.
- The Claude Code version, the model ID and the effort level are recorded when a batch starts, passed on every launch (`--model`, `--effort`) and checked on every run; auto-update is off in the run's environment (`DISABLE_AUTOUPDATER=1`). A run whose version, model or effort differs from the recorded ones, or whose model requests are not each recorded with the model and effort they sent, is invalid and stops the batch. All batches of one stage use the same three values; if one must change, the stage starts again and the runs are not pooled.
- Before the first Worker run: the core doctor of C-08, `<root>\bin\codemode.exe doctor --json`, exits 0 with the state root `<root>` and the verdict `Ready`; then the conformance `smoke` case in the C-09 form against the disposable copies must PASS. Before each later batch, the core doctor must report `Ready` again.
- Each run starts from a fresh disposable working directory; transcripts and records are copied to `.local/c-perf/runs/`.

### S3. Host configuration and enforcement

"Every other tool and server denied" is met by Host-enforced configuration, checked before the runs, and by each run's own record, checked after it. No proxy or substitute model endpoint is used.

- Every run is an interactive session that the runner starts in a dedicated herdr pane, in the run's fresh working directory: `pwsh -NoProfile -Command "& '<run.ps1>' -Mode Contain -Out '<run dir>' -- tether --timeout 900 -- claude --strict-mcp-config --mcp-config <arm file> --setting-sources project --settings <arm settings> --permission-mode dontAsk --model <id> --effort <level>; exit $LASTEXITCODE"`. `-File` does not pass `--` to the script, so the wrapper is started with `-Command`, which hands on `tether`'s exit code. The wrapper only creates a Job named for the run, without limits or breakaway, places itself and so the whole tree in it for CPU and memory accounting (S7), and passes `tether`'s exit code through.
- Allowed: the arm's MCP tools and `ToolSearch`; in Native also the code-mode tools of the recorded version (`REPL`, and `Poll`, through which it returns results). `ToolSearch` only loads definitions and `Poll` only returns results of allowed code, so both are part of the measured Host behavior. Every other built-in tool that version lists is in `permissions.deny`, `REPL` included in O and G, and so is the built-in `claude-artifacts` server (`mcp__claude-artifacts`), which `--strict-mcp-config` does not exclude. Explicit denial is needed because `dontAsk` only refuses calls that would ask. Rules apply under each tool's own name inside code too. The settings also set `disableAllHooks`.
- Environment: `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` in Native only and removed otherwise; `ENABLE_TOOL_SEARCH`, `MAX_MCP_OUTPUT_TOKENS` and `CLAUDE_CODE_EFFORT_LEVEL` removed in every arm, so the Host defaults apply and `--effort` is not overridden; `ENABLE_CLAUDEAI_MCP_SERVERS=false` in every arm, so that no claude.ai server is fetched. `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1` in every arm, so that no CLAUDE.md file or auto memory is loaded.
- Pre-run check, once per arm and batch, with no model call: the lead records `/mcp`, `/permissions` and `/context` and confirms the arm's servers and tools, deferred MCP definitions, and no user instruction file or plugin. The hashes of the arm files are recorded, and every later run of that arm in the batch must generate equal files. A mismatch makes the arm BLOCKED.
- After each run, `parse.ps1` lists every tool call and attempt the transcript records. Claude Code records each call made inside code as a virtual entry pair (`isVirtual`, model `<synthetic>`, no usage); such calls are audited like direct calls and are not model requests, and in Native the code helpers `searchTools` and `describeTool`, which only read definitions, are allowed. A call or attempt outside the arm's set is a deviation: the run counts as a failure, the batch stops (S8.4), and the arm stays BLOCKED until its configuration is corrected and re-approved.
- The user's own Host configuration and authentication are not changed. Claude Code itself adds to the user's profile: the owner's one trust of the runs' parent folder and a project entry per run in `~\.claude.json`, a transcript per run under `~\.claude\projects` and the prompts in `history.jsonl`. A documented flag or variable that is missing or behaves differently in the pre-run check makes the arm BLOCKED.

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
| Turns (model requests) | distinct model message IDs, virtual entries excluded |
| Tool calls | tool-use entries by name, `ToolSearch` and `Poll` included |
| Wall time | prompt entry to final answer entry, transcript timestamps |
| Tool latency | tool-use entry to its result entry |
| CPU time | Windows Job accounting of the run's whole process tree (user + kernel time, ended processes included), read when the prompt is sent and at the end, minus the harness's own; per process, cumulative times read through a handle kept from its first sighting, also after it ends; the part of the total that no seen process accounts for is reported as short-lived |
| Memory | for the tree, the Job's peak commit (harness included); per group, the largest sum over samples taken every 100 ms from the Job's process list (a lower bound); per process (PID and creation time), its peak commit and peak working set as last read through the same handle |
| Startup | per Gateway and server process, its creation time to the run's first tool call; Worker startup is inside `run_code` latency; CPU time before the prompt and memory at the prompt are the session's startup cost and idle footprint |

Groups for CPU time and memory: Host (`claude.exe` and every process in no other group), synthetic servers, product (`codemode-gateway.exe`, `codemode.exe` as core and launcher, `codemode-worker.exe`) and harness (the S3 wrapper and `tether`).

Only usage the transcript records is counted. A metric the source cannot give is recorded as not available, and a claim that needs it is undecided. Recorded per run: Claude Code version, model, effort, launch arguments, task file hash, executable hashes, batch, order seed and position.

### S8. Steps and limits

#### S8.1. Step 1: latency, CPU time and memory without a model, before and after (own approval each time)

A fixed script is an MCP client over stdio; no Host and no model take part, so it measures the mechanism's own cost, not Host latency. Its `run_code` code is fixed reviewed code. It runs on v0.3.1 ("before") and again on v0.3.1 and the next version in one session ("after").

- Paths: direct (the script calls the synthetic servers) and `run_code` (the script calls the disposable Gateway in mode G with the same servers; the code makes the calls).
- Servers: one without delay and one with `--delay-ms 500`.
- Cells: N = 1, 4 and 16 sequential `echo` calls with no delay, and N = 16 with the delay. The two 16-call cells are the cost of serial calls.
- The "after" run adds one cell, once the contract of parallel calls exists: the 16 delayed calls made in parallel in one `run_code` script, without a warm-up of its own; with at most 8 calls open at once ([ipc-protocol §3](../../specs/ipc-protocol.md#3-p0-limits)) its floor is two waits, about 1 s. It has no direct pair: only its `run_code` p50 and p95 are reported.
- 30 timed iterations per cell and path, after one untimed warm-up per server and path whose time is reported as the first call; the order is shuffled per iteration from a recorded seed. Time runs from writing the first request to reading the last reply, on a monotonic clock (`Stopwatch`). Request lines are built before the timer starts; inside the timed span the script only writes and reads lines, and it parses them afterwards. It waits for a reply at least as long as the Host-visible worst case (53 s in v0.3.1; T + 87 s, 107 s at T = 20, in v0.4.0; gateway §11.8; the script waits 110 s); an overrun is a failed iteration.
- The "after" run measures both releases in one `Latency` session: one Gateway per release root and one direct session per server; each iteration shuffles, from the recorded seed, the direct item and both releases' `run_code` items of every cell, and both releases are paired with the same direct times. v0.4.0's `run_code` passes `timeout_seconds` 20, the run limit of v0.3.1. The negotiated MCP revision of each path is recorded. Then a session-first cell times the first `run_code` (N = 1, no delay) of 30 fresh Gateways per release, and the scan time takes 30 core doctors per release, the releases taking turns in both.
- Bounds: the whole latency run is under `tether --timeout 3600`, and `tether --list` confirms afterwards that its tree has exited.
- Report p50 and p95 (nearest rank: of 30, the 15th and the 29th) of each path and of the paired difference, which is the added latency per run. A failed iteration is not dropped: it ranks as the slowest value, for its path and for the paired difference, and the number of failures is reported.
- Stop: at the first `CleanupFailed` reply the script stops, writes what it has, marks the remaining iterations NOT_RUN and exits with code 4. A failed iteration's row keeps the reply's code, stage, status, cleanup, limit kind and observed value, without free text, and percentiles are given only for complete cells.
- Concurrency (a separate run on a new root per value): 1 to 16 Gateway processes on one root each send one `run_code` at the same moment, three calls of 5 s each, in three rounds after one untimed warm-up each. It records each run's total time (minus 15 s: the start and end cost) and, sampled every 200 ms, private bytes and working set per image. It stops the same way, also at a lock left behind. On v0.4.0, whose Worker holds its run lock while it lives, a lock left behind is judged after the Gateways exited.
- Scan time: the core doctor 30 times, each under `tether --timeout 60` as C-08; p50 and p95 of `denyScan.took_ms` (C-08).
- Comparable runs: both roots use the same synthetic server binary, equal by hash, else BLOCKED, and one script measures both releases; the v0.3.1 run of 2026-12-22 stays a record and is not compared with the "after" session. The script's diff from that run (call syntax and `timeout_seconds`, the joint session, the session-first and parallel cells, the reply wait, the lock judgment, the per-version `latency.json`) is recorded.
- CPU per run: the script assigns itself to a new Job, without limits or breakaway, before it starts any child. Around each timed iteration, outside the timed span, it reads the Job's CPU total and its own; the difference is the CPU time of the servers and, on the `run_code` path, of the product processes. Per cell and path: the mean with its 95% interval, p50 and p95, and the paired difference (added CPU per run); the session-first cell gives the first run of a session. Work a process does after its reply (such as v0.4.0's runtime cleanup) falls into the next iteration's Job delta and is spread over the cells by the shuffle.
- Footprint: `Concurrency` with `-Parallel 1 -Repeat 10`, once per release in the same session, after the previous run left no lock. The warm-up uses the round's code. Phases: idle before the first run, the first run (the warm-up), the later runs (the rounds), and 10 s idle after the last round. Per phase and image: peak commit and peak working set (per process, and summed per image over samples) and CPU time from cumulative per-process times; for the tree, the Job's peak commit and the Job's CPU time per run minus the script's own. Membership comes from the Job's process list, not from executable paths.

#### S8.2. Step 2: pilot (next version, own approval)

T1, T3 and T7, the arms O, G and Native, two repetitions: 18 runs, no warm-up runs, random order within each repetition from a recorded seed. No verdict comes from the pilot. It reports tokens and wall time per cell, the total usage, and s and n of S8.3; the main measurement's cost is estimated as that usage per run times 60 + 6n (S8.3). Pilot runs are not pooled into the main measurement.

#### S8.3. Step 3: main measurement (next version, own approval, after the pilot cost is known)

The same nine cells. O runs 20 times per task; G and Native run n times per task, n fixed from the pilot before the main approval by this rule: s = the pooled standard deviation of ln(total tokens) over the six G and Native pilot cells (all runs, failures too; 6 degrees of freedom); s80 = 1.398·s, its one-sided 80% upper confidence limit √(6/χ²(6; 0.20)); n = ⌈1728·s80²⌉ (80% power of non-inferiority at equal mean tokens: 2(1.960 + 0.842)²/ln(1.10)²), at least 20 and at most 70. The runs form n blocks; each block holds the G and Native cells of every task, and the O cells are in the blocks b where ⌊20b/n⌋ > ⌊20(b − 1)/n⌋; random order within each block from a recorded seed. s, n and the order are recorded before the first main run; margins, levels and rules do not change with n, and pilot runs are never pooled.

#### S8.4. Limits

- Per run: 900 s under `tether`, which owns the Host process tree independently of the runner, and at most 40 model requests, after which the runner ends the session through the pane. A run stopped by either limit counts as a failure with its tokens and is reported separately.
- A stop, a timeout, a nonzero exit or any deviation from S1-S3 stops the batch. The runner refuses further runs until the tree's exit is confirmed with `tether --list` and a new batch starts with a fresh core doctor check; the recorded order then continues.
- A run ended by an API or rate-limit error that the transcript records has no result: NOT_RUN, repeated once after the last block.
- Before any model run the runner refuses unless the root was prepared and its executables still match, the batch has a core doctor `Ready`, the smoke PASS is recorded, and each synthetic server lists 16 tools. The Gateway's own `run_code` limits apply unchanged.

### S9. Analysis and claims

Each comparison (G against O, G against Native) is judged from the main measurement only, on the next version (v0.4.0). Margins, levels, rules and the rule for the number of runs are fixed before the pilot; nothing changes after it or after main data.

- Tokens, per task, in a fixed order, on the ratio R of G's mean total tokens to the other arm's, all runs included, failures too, with the interval exp(ln R ± t·√(v_G + v_X)), where v = s²/(n·m²) per cell (m the mean, s the standard deviation, n the runs) and t is the Student quantile at ν = (v_G + v_X)²/(v_G²/(n_G − 1) + v_X²/(n_X − 1)) degrees of freedom:
  1. Non-inferiority: the 95% interval. Supported when the upper bound is at most 1.10, refuted when the lower bound is above 1.10, else undecided.
  2. Superiority, only when step 1 is supported: the two-sided 99.375% interval (one-sided 0.025/8, Bonferroni over the eight superiority tests of this section). Supported when its upper bound is below 1.00, else not shown.
- Success, the three tasks together (3n runs for G and Native, 60 for O), in a fixed order:
  1. Non-inferiority: the difference G minus the other arm, 95% Newcombe (Wilson) interval. Supported when the lower bound is above -0.10, refuted when the upper bound is below -0.10, else undecided.
  2. Superiority, only when step 1 is supported: the Newcombe interval with z = 2.7344 (99.375%). Supported when its lower bound is above 0, else not shown.
  Per task the difference and its 95% interval are reported without a verdict: with 20 runs per arm even 20 of 20 against 20 of 20 spans 0.16 each way. At 60 of 60 against 60 of 60 the 95% interval is ±0.060: non-inferiority is supported and superiority is not shown.
- The claim "tokens on T non-inferior, success non-inferior over the three tasks" is supported when the token verdict of T and the success verdict are both supported, refuted when either is refuted, else undecided. A superiority statement names its axis, its task (for tokens), its comparison and its interval, and stands alone; there is no combined superiority claim. A supported superiority against Native is published only as the measured result on its task and axis, beside the O to Native ratios of the same runs and the statement that the mixed-session loss was not measured ([gateway §6](../../specs/gateway.md#6-claim-rules-and-measurement)); it is not stated as G being better than Host code mode. Results are reported per task, with no average over tasks or axes: T1 may well cost more with `run_code`, and that stands as measured.
- Error rates, stated in the report: each non-inferiority verdict has a one-sided error of 2.5% at its margin. Over the eight non-inferiority verdicts, up to 18% that at least one is wrong if all eight sit at their margins (less, since a task's two comparisons share G's cell); they carry no correction and every one is published. The combined claim needs all its verdicts and keeps the error of one. The chance of any false superiority statement is at most 2.5% overall.
- CPU time, memory, turns and wall time, per task: the ratio of G's mean to the other arm's with the same 95% interval, no verdict; CPU time and memory for the tree and per group (S7). The O to Native ratios of tokens, turns and success per task are reported as Host Code Mode's own effect on these tasks, no verdict.
- Without a model (S8.1): p50 and p95 of each cell for both releases, the added latency and the added CPU per run, the first run of a session apart from later ones, and the footprint phases, published as measured with the test conditions, no verdict.
- The pilot reports each cell's spread of tokens with its cost, and s and n of S8.3; no verdict and no change of margins, levels or rules follow from it.

Limits that travel with every result: synthetic servers (small fixed data, local, no authentication or real delay); one Host, version, model, effort level and PC; one scale of 8 servers; fresh single-task sessions, no mixed sessions; built-in tools denied, no plugin or user instructions and the Gateway registered directly, so the base context is smaller than a normal session's and ratios do not transfer to one; calls inside `run_code` are not recorded, so O has a stricter trace check than G and Native. For CPU time and memory also: Native's JavaScript runs in the Host's session and, unless the records show a separate process, has no number of its own; the Host's own CPU time differs by arm with the model's output; work that Windows services do for a Worker outside the tree is not counted; the tree's peak commit includes the harness (the same in every arm), while CPU time leaves it out; one run's CPU value is coarse (clock-tick accounting).

Forbidden claims: that G replaces Host code mode; that G is better than Host code mode; that G is better, faster, lighter or safer in general, or on an axis, task or comparison where S9 gives no supported superiority; a superiority statement without its interval, comparison, task and conditions, or, against Native, without the O to Native ratios and the statement that the mixed-session loss was not measured; a verdict on CPU time, memory, turns, wall time or latency; a score or average over axes or tasks; a savings rate or a promise of savings; anything about Codex, H, other versions, models or effort levels, real servers or mixed sessions; a token, turn or success result for v0.3.1 or a change in them against it (no model run measures v0.3.1); an effect of parallel calls beyond what the S8.1 cells time; any effect of a longer run limit, which no cell reaches; security beyond conformance PASS items and the dated documentation quote of S10.

### S10. Results and publication

Raw values stay in `.local/c-perf/`; the redacted summary goes to `artifacts/perf-effect-proof/verification.md`. The tracked results change (README, README.ko.md) carries aggregated results with their test conditions after owner review, and no personal data or machine identifiers. The architecture comparison (where code runs, isolation, discovery, result limits, transports, published numbers with conditions) for Claude Code Code Mode, Codex code mode, Cloudflare Code Mode, cmcp, Skarn and Bifrost cites a primary source per fact, and each improvement candidate gets its disposition.

Isolation is reported as its own axis and is not scored: what the conformance items listed as PASS in the measured release's ledger establish, with that ledger's limits (withdrawn items, named residual risks, the N-08 history, the shared-Worker limit of the README), beside Claude Code's own statement of where Code Mode's JavaScript runs, quoted from its current documentation with the date it was read and the measured Claude Code version. No test of the Host's isolation is run.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Intent AC1: fixed before runs | review of this spec, the task file and the harness | approved digests | release hashes, tool description, call syntax, task file and harness hashes recorded before the pilot and unchanged in the main measurement; s, n and the order of S8.3 recorded before the first main run | a run before approval; a margin or rule changed after main data |
| Synthetic server, step 1 | `synth/tests/catalog.rs` | delay, concurrent delayed calls, bad values | each call waits; concurrent waits overlap; bad values refused | file, network, process or environment access |
| Synthetic server, pilot | `synth/tests/catalog.rs` | shift 0 and 1 to 7, bad values | pinned records; shift 0 equals today's; bad values refused | a change of the catalog |
| Before and after comparable | step 1 records | both runs | same synthetic server hash on both roots; both releases in one session; script diff recorded as S8.1 | a comparison across sessions, scripts or servers |
| Disposable root | S2 preflight | the disposable copies | hashes equal `SHA256SUMS`; `doctor` names `<root>` and `Ready`; smoke PASS | reading, listing or writing the real install or state root |
| Arms restricted | S3 check and audit | each arm and run | configuration as S3; no call or attempt outside the arm's set | a run continuing after a deviation; a change to the user's Host configuration or authentication |
| Usage counted once | `parse.ps1` fixture | a transcript with several entries per message ID | tokens and requests counted once per ID | double counting |
| Verdicts | `parse.ps1` summary fixtures | rows with known outcomes | each of supported, refuted and undecided as S9 | a verdict from pilot rows |
| Resources per group | `parse.ps1` fixture | a run with a short-lived process, product and harness processes | groups as S7; short-lived remainder; harness CPU left out | the harness CPU inside a comparison |
| Superiority and the number of runs | `parse.ps1` summary fixtures; `run.ps1` SelfTest | rows with known outcomes; fixed pilot spreads | superiority supported; non-inferior but not shown; 60/60 against 60/60 non-inferior, not shown; 58/60 against 60/60 undecided; n at 20, at 70 and between by S8.3 | a superiority test where non-inferiority is not supported; a verdict on CPU, memory or time |
| Isolation statement | review of the results change | ledger and documentation quote | only PASS items with their limits; quote with date and version | "safer", "better than Host code mode" or an isolation score |
| Intent AC2, AC3 | evidence ledger and analysis | every run | S7 fields, success by S6, NOT_RUN or BLOCKED where applicable; claims by S9 | a PASS or claim for an unrun arm; a forbidden claim |
| Intent AC4, AC5 | results change | comparison and candidates | every fact cited, every candidate disposed | an uncited number, a machine identifier |

## Contracts changed

- gateway §10.6 synthetic server: `--delay-ms` (with step 1); `--shift` and the `dataset` row (with the pilot part) (S5).
- gateway §6: the S1 arms this measurement runs, and the claim rules per axis (superiority after non-inferiority, measured axes without a verdict, superiority over Host code mode only as a measured result with the unmeasured mixed-session loss stated, the isolation statement).
- product §6: the margins, the superiority rule and its correction, the repetitions or their rule, and the measured Host (with the results change).

## Preservation

Product binaries, the plugin, release assets and the real install and state roots do not change; the existing synth catalog rows and tests stay; the Gateway workspace checks of AGENTS.md exit 0 after the synth change.

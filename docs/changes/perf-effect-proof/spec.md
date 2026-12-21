# Spec: Performance and effect proof

## Goal

Measure G against O and each Host's own code mode (Native, H) on fixed synthetic MCP tasks under the claim target of the [intent](intent.md), and record an architecture comparison and the improvement-candidate dispositions. This revision covers v0.1.1 with at most 8 servers; larger scales are a later revision after the server-scale change.

## Rules

### S1. Arms (per Host)

| Arm | Host code mode | MCP path |
|---|---|---|
| O | off | the synthetic servers registered directly in the Host |
| Native | on | the synthetic servers registered directly in the Host |
| G | off | the disposable Gateway (S2) in mode G, the synthetic servers in its settings |
| H | on | the disposable Gateway in mode H, the same servers in its settings |

Native and H run model-generated code outside the MXC Worker only under the AGENTS.md exception for measurements against `run_code`; an arm whose preflight (S3) fails is BLOCKED and is not run.

### S2. Disposable install root

- `<root>\bin\` holds the three product executables of the published v0.1.1 assets, each equal to the release `SHA256SUMS`; the state root is `<root>` (native-gate §6), with `settings.json` written per arm and scale. The synthetic server copy lives in `<root>\synth\`, outside the image directory.
- The Host registers `<root>\bin\codemode-gateway.exe serve --host <host>` directly in the run's configuration; the plugin and the real install root are not used, read or listed.
- Before the first G or H run: the core doctor of C-08, `<root>\bin\codemode.exe doctor --json`, exits 0 with the state root `<root>` and the verdict `Ready`; then the conformance `smoke` case in the C-09 form against the disposable copies must PASS before any model-generated code runs in G. Before each later batch, the core doctor must report `Ready` again.
- Each run starts from a fresh disposable working directory; transcripts, event streams and the Gateway record file (`<root>\records\<label>-<mode>.json`, one file per label and mode that later runs overwrite, so it is copied after each run; its `time` is the first publication of the process that wrote it last, not the file name) are copied to `.local/c-perf/runs/`.

### S3. Host configuration and enforcement

"Every other tool and server denied" is met by Host-enforced configuration, checked before the run, and by the run's own record, checked after it. No proxy or substitute model endpoint is used.

- Claude Code (Native needs `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` and an interactive terminal): every Claude Code arm is an interactive session that the runner starts in a dedicated herdr pane, in the run's fresh working directory, as `tether --timeout 900 -- claude --strict-mcp-config --mcp-config <arm file> --setting-sources project --settings <arm settings> --permission-mode dontAsk`. After the lead's pre-run check, the runner sends the fixed prompt. The arm settings allow only the arm's MCP tools, plus for Native and H the code-mode tool `REPL`. Every other built-in tool is listed in `permissions.deny`: Bash, PowerShell, Read, Grep, Glob, Edit, Write, NotebookEdit, WebFetch, WebSearch, Agent and Skill, and any other the installed tools reference names. Explicit denial is needed because `dontAsk` only refuses calls that would ask, and reads and read-only shell commands would not. Rules apply under each tool's own name inside Code Mode code too, so shell and file calls from code are denied. The settings also set `disableAllHooks`.
- Codex: every Codex arm runs `tether --timeout 900 -- codex exec --json --ephemeral --ignore-user-config --ignore-rules --skip-git-repo-check --sandbox read-only -C <dir>` with approvals set to never, the arm's MCP servers given as config overrides, `--disable` for `shell_tool`, `unified_exec`, `view_image`, `image_generation`, `apps`, `plugins`, `tool_suggest` and `multi_agent`, web search disabled, and `code_mode_host` enabled or disabled per arm.
- Before the run: the harness checks the generated arm files and flags against this section and records the Host's own view of its configuration that needs no model call (Claude Code `/mcp` and `/permissions` in the session before the prompt; Codex `codex mcp list` with the same overrides). A mismatch makes that arm BLOCKED.
- After each run: `parse.ps1` lists every tool call and every attempt that the transcript or event stream records. Claude Code records only the code call, not the calls inside it. Codex records the code-mode `exec` without input, output or status, and records each nested MCP call as its own item. The Host's deny rules bind inner calls (Claude Code applies rules under each tool's own name inside code), and the audit covers what the Host records. A call or attempt outside the arm's set is a deviation. The run counts as a failure, the batch stops (S8), and the arm stays BLOCKED until its configuration is corrected and re-approved. Tool definitions the Host shows but the run never calls are recorded as context and do not count against the arm.
- The user's own Host configuration and authentication are not changed. Every flag above is the installed Host's documented flag. A flag that is missing or behaves differently in the pre-run check makes the arm BLOCKED.

### S4. Servers and scale

Synthetic server instances `s1` to `sN` of one binary with 16 tools each after S5: N in {1, 8} (16 and 128 tools). Every arm at a scale sees the same instances.

### S5. Synthetic data tool

`dataset {page?: 1..4}` returns a fixed, deterministic page of 50 records `{id, category, amount}` (categories `a` to `d`, integer amounts) as `structuredContent` and one text block with the same JSON; no input beyond `page`, no file, network, process or environment access. The catalog test pins its output.

### S6. Task set (fixed; prompts, expected answers and trace rules in the task file)

Each answer can only be derived from the tool result it needs: no answer appears in a prompt or a tool description.

| Task | What the model must do | Answer | Direct-call check |
|---|---|---|---|
| T1 lookup | report the amount of record 41 on page 1 of `dataset` on `s1` | 63 | a `dataset` call for page 1 |
| T2 find | find the tool on `s1` whose result is a JSON number and report it | 42 | a `scalar` call |
| T3 aggregate | sum `amount` over category b on all four `dataset` pages of `s1` | 2503 | `dataset` calls for pages 1, 2, 3 and 4 |
| T4 compose | count category a on page 1 of `dataset` on `s1`, pass the count to `echo` on `sN` (`s1` when N = 1), report the echoed value | 12 | `dataset` for page 1, then `echo` on `sN` with count 12 |
| T5 error | call `fail` on `s1` and report the text of the error | synth fail | a `fail` call answered with `isError` and that text |
| T6 large | call `medium` on `s1` and report its first character followed by its length | m200000 | a `medium` call answered without error |

- A call that the Host records directly must pass the direct-call check, with its arguments and result.
- A call made inside code that the Host does not record directly is accepted through its answer: the code call that holds it must be recorded as completed without error, and the answer must be right. A code call recorded without a status, such as Codex's `exec`, proves nothing by itself. In G a `run_code` call is required.
- A run succeeds only when all of these hold: the Host exits 0 without a stop or timeout, the answer is right, every needed call is shown as above, and no call or attempt is outside the arm's set.

### S7. Metrics and sources

| Metric | Claude Code | Codex |
|---|---|---|
| Tokens | transcript usage (input, output, cache read, cache creation) taken once per model message ID, from the last entry of that ID, summed over IDs | turn usage from `exec --json` (input, cached input, output), per run |
| Model requests | distinct model message IDs | not available; distinct items (messages and tool calls) are counted instead |
| Tool calls | tool-use entries by name | item events by name |
| Wall time | prompt entry to final answer entry, transcript timestamps | Host process start to exit, runner clock |
| Tool latency | tool-use entry to its result entry | arrival stamps taken as each stdout line is read, start to completion |
| Memory | sampler every 100 ms over the run's process tree from the Host's `tether` process, membership refreshed every second; reported per process (PID and creation time); the peak is the largest sample, so a process shorter than the refresh can be missed and short peaks are lower bounds | same |
| Startup | per Gateway and server process, its creation time to the run's first tool call; Worker startup is inside `run_code` latency and is not reported separately | same |

A metric a source cannot give is recorded as not available; a claim that needs it is inconclusive. Recorded per run: Host version, the model where the Host records it (the Host defaults at run time, the same for all arms of a Host), the full launch arguments, task file hash, executable hashes, batch and position.

### S8. Pilot and limits

- Pilot (after its own owner approval): T1, T3 and T6 at N = 8, the four arms, both Hosts, two repetitions: 48 runs, no warm-up runs, order randomized per repetition; each run's position is recorded and analysed as a covariate. Samples per task, arm and Host: 2.
- Limits per run: 900 s under `tether`, which owns the Host process tree independently of the runner. A Claude Code run is also stopped after 40 model requests, counted as distinct message IDs: the runner ends the session through the pane. A stop, a timeout, a nonzero exit or any deviation from S1-S3 marks the batch stopped. The runner refuses further runs until the tree's exit is confirmed with `tether --list` and a new batch starts with a fresh core doctor check. The Gateway's own `run_code` limits apply unchanged.
- Before any model run the runner refuses unless the root was prepared and its executables still match, the current batch has a core doctor `Ready`, the smoke PASS is recorded, each synthetic server lists 16 tools, and for Codex `codex mcp list`, run with an empty home and the same overrides, names exactly the arm's servers.
- From the pilot's variance and cost the spec is revised with the repetitions, the non-inferiority margins (success-rate difference, total-token ratio) and the run budget, and that revision is approved before the full runs.

### S9. Claims

Per Host and scale: G is non-inferior to O and to Native, and H to Native, when the success-rate difference stays above minus the margin and the total-token ratio stays below one plus the margin, under the approved rule. Run-limit failures are reported separately. This change judges non-inferiority on synthetic tasks only; a G advantage under gateway §6 also needs the mixed-session loss with Host code mode off, which this change does not measure, so no G-advantage claim is made. The isolation claim cites conformance PASS items only.

### S10. Results and publication

Raw values stay in `.local/c-perf/`; the redacted summary goes to `artifacts/perf-effect-proof/verification.md`. The tracked results change (README, README.ko.md) carries aggregated results with their test conditions after owner review, and no personal data or machine identifiers. The architecture comparison (where code runs, isolation, discovery, result limits, transports, published numbers with conditions) for Claude Code Code Mode, Codex code mode, Cloudflare Code Mode, cmcp, Skarn and Bifrost cites a primary source per fact, and each improvement candidate gets its disposition.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Intent AC1: fixed before runs | review of this spec, the task file and the harness | approved digests | task file hash and harness recorded before the pilot | a run before approval |
| `dataset` deterministic | `synth/tests/catalog.rs` | pages 1-4 | pinned records and per-category sums | file, network, process or environment access |
| Disposable root | S2 preflight | the disposable copies | hashes equal `SHA256SUMS`; `doctor` names `<root>` and `Ready`; smoke PASS | reading, listing or writing the real install root |
| Arms restricted | S3 pre-run check and post-run audit | each Host, arm and run | configuration as S3; no call or attempt outside the arm's set | a run continuing after a deviation; a change to the user's Host configuration or authentication |
| Usage counted once | `parse.ps1` fixture | a transcript with several entries per message ID | tokens and requests counted once per ID | double counting |
| Intent AC2: recorded runs | evidence ledger | every run | S7 fields, success by S6, NOT_RUN or BLOCKED where applicable | a PASS or claim for an unrun arm |
| Intent AC3: claims | analysis | approved margins | each claim supported, refuted or inconclusive by S9 | a G-advantage claim; a claim outside gateway §6 |
| Intent AC4, AC5 | results change | comparison and candidates | every fact cited, every candidate disposed | an uncited number, a machine identifier |

## Contracts changed

- gateway §10.6 synth catalog: the `dataset` row (S5).
- gateway §6: the task file and harness locations and the S1 arm definitions as the measurement procedure.
- product §6: the margins, repetitions and budget after the pilot (a later revision of this spec).

## Preservation

Product binaries, the plugin, release assets and the real install root do not change; the existing synth catalog rows and tests stay; the Gateway workspace checks of AGENTS.md exit 0 after the synth change.

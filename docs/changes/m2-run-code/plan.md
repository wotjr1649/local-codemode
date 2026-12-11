# Plan: M2 synthetic Gateway, second change (run_code relay, IPC version and regate)

Status: approved 2026-12-12 by owner (chat); sha256 08369174ba425a8671ca13587eee8d115314ce44a84d7b9479eb3a67999deb3c

## Goal

Implement [spec](spec.md) R1–R15 on branch `m2-run-code` so that AC-1–AC-16 hold: the relay and IPC version 2 in
code and tests first, the full regate on the final Release candidate, and Native G and Host evidence only after the new
row is approved.

## Files and order

Owner-only steps are marked **(owner)**. Nothing in a task runs before its approval gate. No task stages or commits.

1. Execution-input gate, before the first build or test of any change below. For the core workspace (`Cargo.lock`,
   `.cargo`, `rust-toolchain.toml`) and the Gateway workspace (`crates/codemode-gateway/Cargo.lock`, its resolved
   features): `lockcmp.mjs`, `featcmp.mjs` and `git diff --stat a9b6145` show no third-party change, so no dependency
   source, build script or proc-macro changes and nothing third-party needs a new review. Own-source inputs (the
   protocol, sandbox, Worker, core and Gateway sources, the relay fixtures, the vectors and `scripts/regate.ps1`) are
   those this spec names; **(owner)** approval of this spec and plan approves building and testing them in the
   non-Native checks of tasks 2–12. Native execution of the new images waits for task 15. A needed third-party change
   stops work until the owner reviews and approves it, before it is built. AC-1.
2. Protocol v2 (`crates/codemode-protocol/src/{message.rs, session.rs, lib.rs, codec.rs}`, `tests/wire_contract.rs`):
   version 2, McpToolResult any-JSON `structuredContent`, the `response_received` error branch, ErrorBody `limit` with
   the R4 kinds, the four call codes, the base64 check, one in flight; the session's `forwarded` state and
   `mark_forwarded` with the R6 transitions; `limit` on the session's `tool_calls` and `bridge_bytes` run errors.
   AC-2, AC-4, AC-7.
3. Sandbox (`crates/codemode-sandbox/src/{supervisor.rs, windows/control.rs}`, `tests/policy_contract.rs`):
   `Broker::FORWARDS`, `dispatch` with the remaining time and `Option`; `Sandbox::relay` choosing
   `mark_forwarded` or `mark_dispatched` and handling `None`; `cancel_if_due` taking the R10 cause instead of
   `signalled()` alone; `control::request_cancel` with its relay-stop flag (console paths unchanged); the
   `prepare_time` limit; the frame reader and both output pumps keep their byte counters and report
   `worker_frame_bytes`, `worker_stdout_declared_bytes` (the frame reader's declared charge, kept apart from bytes
   read), `worker_stdout_bytes` or `worker_stderr_bytes` (every cap unchanged). AC-4, AC-7, AC-8, AC-13.
4. Worker JS (`crates/codemode-worker/src/{js.rs, main.rs}`): the error table, `_meta` kept, `search`, `describe`,
   `tools.result` with its remembered identity, and the `argument_bytes`, `worker_result_bytes` (the "result not
   encodable" path), `js_heap` and `js_time` limit details (R5, R4). AC-6, AC-7.
5. Core relay (`crates/codemode-cli/src/{relay.rs, main.rs, run_code.rs, broker.rs, latch.rs}`): the `relay`
   subcommand with the existing preamble, handshake, invalid-`run` result, `RELAY_FIXTURES`, validation order,
   `RelayBroker`, the reader thread with the typed cause slot, the run lock (write with the core's process ID and
   creation time before `spawn`, delete after `verified`), `latch::relay_owner_state` and its doctor report (never a
   deletion), the `InvalidRequest` `code_bytes` and `request_bytes` details; `MockBroker` adapts to the
   changed trait (R1–R4, R10). AC-3, AC-4, AC-5, AC-7, AC-8, AC-9, AC-13.
6. Fixtures (`crates/codemode-cli/tests/fixtures/relay/g-*.js`): the six R1 files; the hash list is filled from their
   Git blob text. AC-5, AC-12.
7. Relay vectors (`crates/codemode-gateway/tests/vectors/relay/{pre-run-*, active-*}.json` and a README section): the
   R12 files, the Gateway reader and the core `include_str!` tests. AC-3.
8. Gateway relay (`crates/codemode-gateway/src/{run.rs, ts.rs, tools.rs, downstream.rs, server.rs, settings.rs,
   result.rs, record.rs, doctor.rs}`): core launch seam and checks, relay codec and phases, active-phase violation
   drain, the dispatcher with the reserved ID and the discovery mapping, the ledger, `narrow`, the backstop, the R8
   session-ending sequence on every guard and fatal path, R9 results and codes with the Gateway-owned `codemode.limit`
   (`host_response_bytes`, and `downstream_sends` and `downstream_receive_bytes` in tool ErrorBodies and discovery
   results alike), `ts`, the reserved-ID refusal in settings, doctor and
   records (R2, R3, R6–R11). AC-4, AC-6, AC-7, AC-8, AC-13.
9. Gateway tests (`tests/{run_code.rs, relay.rs, relay_exe.rs, native_g.rs}` and updates to `modes.rs`, `budgets.rs`,
   `lifecycle.rs`, `settings.rs`, `doctor.rs`, `record.rs`, `results.rs`, `generations.rs`): a scripted core peer
   with a paused Tokio clock and the spec's named cases; `relay_exe.rs` (handshake, planted run lock and restart) and
   `native_g.rs` (`pre_row_refusal`, `fixed_fixtures_end_to_end`, lifecycle and kill cases with the R15 guard) are
   ignored. AC-3–AC-8, AC-12, AC-13.
10. MCP vectors: the R12 `core` field, new `run_code` cases for both revisions and the four changed files, hashes
    recorded as drafts. **(owner)** approves changed and new vector files before any test reads them. AC-6.
11. Contracts and READMEs: the spec's "Contracts changed" list, D-14 and the D-12 addition, README.md and README.ko.md
    together, including the Host-shutdown limitation and the run-lock recovery procedure. AC-15.
12. Branch checks: the AGENTS.md commands for both workspaces and the conformance rows of AC-10. AC-1, AC-10.
13. Regate script: the R14 `Step-Cases` check, regate §3 step 4 and C-25 text. Static review of the diff, then C-24,
    before the changed script runs in any step. AC-9, AC-11.
13a. Gateway record location (spec R11 amendment, owner decision 2026-12-11): records and the doctor scan move to
    `.local/gateway/records/` (the shared path helper, the writer's and doctor's component loops and the fixed line);
    gateway §10.10, §10.11 and workspace §3; tests first, including the `tests/lifecycle.rs` record-failure case with
    its injected failure moved onto the new chain; then review and the Gateway AGENTS.md commands. **(owner)** before the
    next conformance run, moves the old directory itself, or moves its records and removes the verified-empty directory,
    so that `.local/runs/gateway` is absent (an empty directory still blocks). The first regate attempt on `637beed` stopped at `cases` on this orphan; a new regate run starts at
    `preflight` on the new final candidate (tasks 14–16). AC-16.
14. Final candidate: every task above done and checked; the commit to be regated is fixed. **(owner)** commits.
15. **(owner)** Final-candidate identity check: the own-source diff since `a9b6145` (core, Worker, fixtures, regate
    script) is the one reviewed under task 1 plus any later change, each later change reviewed once; task 1's
    comparison still shows no third-party change; the reviewed commit is recorded. Unchanged approved inputs are not
    reviewed again. AC-1, AC-11.
16. Regate on the final candidate, in this order ([regate §3](../../specs/regate.md#3-steps), [C-25](../../specs/conformance.md#c-25)):
    1. `preflight`; `build`; `static`;
    2. `cases`: C-08 not Ready and `row_matched` false, C-17 `echo` refused `MissingCapability` `Probed`, the R14
       `pre_row_refusal` check (exit 0, `1 passed`), then the fixed cases;
    3. `lifecycle` after the owner checks snapshots and deletes any lock; `n08` (C-26);
    4. **(owner)** `host-nested -HostName claude` and `-HostName codex`, each in its Host's shell; **(owner)**
       `elevated-host.ps1` in an administrator terminal with the 2-stage Ctrl-C (`0xC000013A`); **(owner)** the `ctrlc`
       step in a normal terminal;
    5. `draft`;
    6. independent review of the draft and its evidence lists by a reviewer other than the lead;
    7. **(owner)** UI approval naming the draft SHA-256;
    8. `apply -DraftSha256 <one wrong hex>`: nonzero exit, the table SHA-256 unchanged;
    9. `apply -DraftSha256 <approved hex>`; C-08 Ready and `row_matched`; the table SHA-256 recorded;
    10. **(owner)** the elevated C-17 `echo` the script shows; `post`;
    11. `drive-change` only with its own **(owner)** approval for that run.
    These are the regate's conformance runs before the row. AC-9, AC-11.
17. **(owner)** Approves the production Native G run: recheck this PC's support conditions, start with the smoke Worker,
    then the `native_g.rs` end-to-end, lifecycle, kill and Host shutdown pair cases (spec R15) with independent
    observation and the R15 guard; owner recovery of the locks (spec R10 procedure) after each kill sample, then one
    smoke that removes exactly the killed run's directory (nothing after the cooperative outcome of Host shutdown pair
    (a), which leaves no run lock or run directory) and a snapshot equal to the sample's before-snapshot (R15).
    AC-12, AC-13.
18. **(owner)** Host smoke in both Hosts (R15), recording each Host's version, its observed shutdown behavior during and
    after a run, and any run lock left; owner recovery per spec R10 when one is left. AC-14.
19. Evidence summary in `artifacts/m2-run-code/verification.md`; PR text drafted with no machine data. **(owner)** push
    and PR.

## Git

- Branch `m2-run-code` from `a9b6145`; intent approved at `e1f0637`. This change adds no Git settings.
- The privacy hook runs on every commit; `--no-verify` is never used. Commits and pushes are owner steps.
- Relay fixtures are committed with LF in the blob; `git ls-files --eol` shows `i/lf` for each before the hash list is
  filled. Any core, Worker, fixture or list change after task 15 returns to task 15.

## Inputs and conditions

- The approved [intent](intent.md) and this spec once approved. Contracts: [gateway](../../specs/gateway.md),
  [ipc-protocol](../../specs/ipc-protocol.md), [run-code](../../specs/run-code.md), [regate](../../specs/regate.md),
  [native-gate](../../specs/native-gate.md), [conformance](../../specs/conformance.md), [workspace](../../specs/workspace.md).
- Dependencies: none added; any need stops work for the owner's review (AC-1).
- Native work has two kinds. The regate's conformance runs (fixed conformance Workers, the two pre-row refusals) run
  before the row, under the regate's approvals (task 16). Production Native G runs (AC-12, the AC-13 Native cases) run
  only after the new row is applied, this PC's support conditions are rechecked and the owner approves each step
  (task 17). Both use synthetic tools only. The owner adds the Gateway profile `native-g` and its synth registration
  under ignored `.local/config/` before task 16.
- Tests use only self-written JS strings fixed in source, the R1 fixtures, the synth server and fake seams.

## Commands and expected assertions

`@gw` is the Gateway argument list of [AGENTS.md](../../../AGENTS.md). Long runs go through `jobrun`.

| AC | Command | Expected assertion |
|---|---|---|
| AC-1 | Task 1 before the first build, again in task 15: `node .work/devflow/lockcmp.mjs` and `node .work/devflow/featcmp.mjs` against `a9b6145`; C-06; C-23 for both locks; `git diff --stat a9b6145 -- Cargo.lock crates/codemode-gateway/Cargo.lock .cargo rust-toolchain.toml` | No third-party lock, feature or build-input difference; C-06 unchanged; C-23 exit 0; the own-source diff is the reviewed one |
| AC-2 | C-03; `cargo test --locked -p codemode-protocol --lib` | v2 round trips, v1 refusal, absent versus `null` and the in-flight refusal pass |
| AC-3 | `cargo test --locked -p codemode-cli --bins relay::`; `cargo test --locked @gw --test relay`; `relay_exe` with `--ignored` | Same verdict per vector on both sides; pre-run faults terminate the core with 0 latch, probe, prepare and spawn calls; an invalid `run` gets a `rejected` `result`; active faults are cancelled and drained, not killed |
| AC-4 | `cargo test --locked @gw --test run_code`, `--test settings`, `--test modes`; `cargo test --locked -p codemode-protocol --lib session::`; core `relay::` and `broker::`; C-04 | Denials with 0 downstream sends; `decide` called for forged pairs; aliases equal explicit calls; collision refused; the authorized Gateway `not_dispatched` is a `ToolCallError`, never `VerificationFailed`; a dispatched Mock Broker call still refuses `not_dispatched` |
| AC-5 | Core `relay::relay_fixtures_match_reviewed_files` and the non-fixture tests | The hash list equals the LF fixture text; a non-fixture is `InvalidRequest` `Validated` |
| AC-6 | `cargo test --locked @gw --test generations`, `--test run_code`; `cargo test --locked -p codemode-worker` | Approved vector hashes match; JSON equality to synth; discovery parity |
| AC-7 | `--test run_code`, `--test results`; Worker `js::`; core `relay::bridge_bytes_limit_reaches_result`; Worker `main::result_not_encodable_has_limit`; sandbox `windows::drain_counts_stream`; protocol `codec::declared_cost_refusal_reads_no_body`; C-03 schema cases for `limit` | R9 forms; the R5 table; `limit` and `observed` on every R4 path; bridge exhaustion visible in the Host result's `run.error.limit`; code caps `InvalidRequest` with detail; distinct stdout and stderr kinds; the declared-cost refusal immediate, reported as `worker_stdout_declared_bytes` and kept apart from bytes read; `codemode.limit` for the Host response and for discovery, equal on the Host and in-code, never in `run.error`; ledger separation |
| AC-8 | `--test budgets`, `--test run_code` (paused clock); C-04; core `relay::` | Exact boundaries pass and one more fails explicitly; the four scripted timelines of spec AC-8 (late preparation EOF, inspection EOF with and without `result`, preparation `cancel`) and the guard fatal path end as specified |
| AC-9 | Core `relay::` and `run_code::` with `gate_row` none; regate `cases` | `MissingCapability` `Probed` with 0 `spawn` on both paths |
| AC-10 | The three AGENTS.md commands for each workspace; C-02–C-07, C-10–C-13, C-16, C-18, C-20; the C-09 regression set | Every `test result` line shows `0 failed`; Native tests listed as ignored; the frozen set `matched` |
| AC-11 | C-24 after the task 13 change; `scripts/regate.ps1 -Step <step>` in the task 16 order; the wrong-hash `apply` | Each mandatory step PASS in `state.json` in order; `pre_row_refusal` exit 0 with `1 passed`; the wrong-hash `apply` exits nonzero with the table SHA-256 unchanged; C-08 Ready and `row_matched` after the approved `apply`; `post` PASS |
| AC-12 | **(owner)** `jobrun --timeout 900 -- cargo test --locked @gw --release --test native_g -- --ignored --exact fixed_fixtures_end_to_end` | Each R1 row as specified; `g-blocks` compared as a whole `content` array; `g-slow` counts from the R15 sources |
| AC-13 | `--test lifecycle`, `--test run_code`; core `relay::` cause tests; core `latch::relay_owner_state`; `relay_exe` `run_lock_refuses_after_restart` with `--ignored`; **(owner)** the `native_g` lifecycle and kill cases with `residue-snapshot.ps1` before and after (the cooperative case first observes process presence of the sample's synth and Worker, else blocked; the send itself stays unproven in Native) | No remaining task process; the R10 cause table; console Ctrl-C unchanged; the run lock survives a restart and refuses both paths with `CleanupFailed`; an active or unproven owner is never reported `ended`; Host shutdown pair (b) takes the Gateway-death path and pair (a) that path or R15's cooperative outcome; no retry |
| AC-14 | **(owner)** Host smoke per R15 | Observations recorded; no claim beyond them |
| AC-15 | `node .work/devflow/linkcheck.mjs` on changed documents; `node .work/devflow/doc-tokens.mjs defined docs/specs`; `scripts/privacy-check.ps1` | 0 link failures; all used IDs defined; privacy check exit 0 |
| AC-16 | `cargo test --locked @gw --test record`, `--test doctor`, `--test lifecycle` | Records written and read only under `.local/gateway/records/`; a record planted under `.local/runs/gateway/` neither read, moved nor deleted; the moved lifecycle failure prints the fixed line once and recovers |

## CI

No CI runs for this repository; the commands above run locally. Native, regate and Host steps never run in CI.

## Risks

| Risk | Mitigation and undo |
|---|---|
| A Host ends the Gateway's tree during a run (published Host behavior on Windows) | The run takes the Gateway-death path and keeps its run lock; owner recovery per spec R10; recorded at the Host smoke; no shorter cleanup, detached core or Host setting change |
| A Host waits less than the R8 worst case | The smoke records the Host limit; the bounds stay; a mismatch goes to a later change, never to shorter checks |
| A broken relay or a killed core leaves the run lock | Owner recovery by the spec R10 procedure (doctor owner state `ended` plus a residue observation, never age alone); tests inject failures through fake seams only; each Native kill sample is followed by owner recovery and a smoke that removes exactly the killed run's directory |
| A live relay run's lock refuses other runs on the same root | Stated in spec R10 as a limit; one run at a time is the expected use |
| Vector churn hides a result change | Each changed vector needs owner approval with its hash (task 10) |
| CRLF working trees break hash tests | Tests normalize CRLF to LF; the `git ls-files --eol` check of the Git section |
| The row drifts after the regate | Any image input change after task 15 returns to tasks 15–16 |
| A Gateway record directory under `.local/runs` blocks conformance | Spec R11 moves the records out (task 13a); the orphan search is unchanged; the old directory, even empty, keeps the cases blocked until the owner relocates it |
| Undo | The branch is not merged until AC-11 holds. Reverting the code does not restore the local gate table: `apply` replaced it with the new row, so reverted images stay refused (`MissingCapability`) until the owner restores a row through the approved regate procedure |

## Dependencies

No new crate in either workspace. Existing: rquickjs (Worker), windows (sandbox, Gateway), rmcp, tokio, serde and
serde_json (Gateway). The Gateway still depends on no core crate.

## Evidence links

- Progress: ignored `.work/m2-run-code.md`.
- Reviewed redacted summaries and hashes: ignored `artifacts/m2-run-code/verification.md`.
- Raw regate, Native G and Host smoke output: ignored `.local/` (the regate's own run folders and `.local/m2-run-code/`).

## Decided

- The intent's owner decisions 1–10 and P1–P3 as approved; the spec's settled choices once the spec is approved.

## Rejected alternatives

- Restricting `codemode run-code` to the list (spec R1 B): breaks C-17 on CRLF checkouts.
- A resident core or a named pipe (spec R2 B): a resident process and a new pipe contract.
- Keeping the 5 s shutdown bound with an active run: turns every Host exit into the Host-death path.
- A new IPC kind or a nested admission for discovery: excluded by the intent.
- A reserved data shape such as `{"$codemode_result": ...}` for content blocks (former option 1-B): ordinary data or tool
  output carrying the shape would choose presentation, which intent P3 forbids.
- Moving the Gateway pre-row refusal to an owner step before `draft` (former option 2-B): changes the approved AC-9
  location of that evidence and would need the intent approved again.
- A Gateway-process latch after core loss: it ends with the Gateway, so a restarted Gateway or the CLI path would run
  after an unverified cleanup.
- `ResourceLimitExceeded` for the code caps: the intent fixes them to `InvalidRequest`.
- Putting the Host response limit into `run.error`: that is the core's error, and a completed run has none.
- Deleting a run lock by age, by a missing Worker or by a failed request: none proves the owner ended.
- A separate 1 s result-delivery timer: its origin, the end of inspection, is not observable by the Gateway.
- An 11 s fixed wait on Host EOF: it does not cover a cancel that arrives during preparation or Worker creation.

Results go to the PR body or the report, never here.

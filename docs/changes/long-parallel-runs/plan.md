# Plan: Long parallel runs
Status: draft

Needs its own approval before any implementation. Implements the [spec](spec.md). Part A of perf-effect-proof (`--delay-ms` in the synthetic server) lands on main first.

## Git

Branch `docs/long-parallel-runs` holds these documents. Code follows on one branch and one PR after approval.

## Before the code

The tests on v0.3.1 are done (spec S14); starts at once is closed with 2. What is left needs the new code:

| MEASURE | Closed in |
| --- | --- |
| Commit limit L, with B, R and the mark and ceiling that follow (S8) | C3; the owner sees it before the join |
| Whether a stop at the mark closes the Worker (S8) | C3; the owner sees it before the join |
| Memory and start times for the README (S11) | Owner gate 4, `g-full` |

Task 0 to the join are merged. What is new is in "Isolation fixes".

## Owners

Two implementers. No file has two owners.

| Owner | Files |
| --- | --- |
| Core | `crates/codemode-{protocol,sandbox,worker,cli}/**`, root `Cargo.toml` and lock |
| Gateway | `crates/codemode-gateway/**` except the next row, `plugins/local-codemode/.mcp.json` |
| Task 0, then read-only | `crates/codemode-gateway/tests/vectors/relay/**` |

Each task starts with its failing test.

## Task 0: shared contract (Core, first)

- `codemode-protocol`: IPC 3, `worker_id`, `seq` per run, `Closed`, 128 calls, 8 open, `cpu_time`, `deferred`, the limits table, fixture IDs (S2, S7).
- Relay version 3 vectors: every frame of S7, two runs crossed, `closing` with an unstarted run, `started` before `closing`, `run` after `closing`, unknown run and call IDs, `timeout_seconds` 0, 1, 3600, 3601, and the vector with the two numbers of S4.
- Check: `cargo test --locked -p codemode-protocol`. C2 to C4 and G3 wait for it; C1, G1 and G2 need nothing from it.

## Core tasks (in order)

| Task | Content | Tests that must be there | Check |
| --- | --- | --- | --- |
| C1 lock fix (S9), on today's one-run Worker | `processes.` file, the judgement table, no main lock from the relay core, container SID check before Start, one preparation deadline, Hello wait wakes on a stop, `doctor` count | every row of the S9 table; a core that ends before each write; process ID used again, also with access denied; two judgements that cross; slow start, stop before Hello, launcher ended by the Host, Worker never identified, each followed by a start that goes on; a lock of v0.3.1 without the second file; a SID or container name seen before, and an unreadable list | `cargo test --locked -p codemode-sandbox -p codemode-cli` |
| C2 sandbox | One Worker, many runs: sessions by run ID, check before each Start, per-run deadline and Cancel, closing and ended-at-once rules, Job limits, drive mask | crossed frames of 8 runs, forged and late IDs, no `Closed` in 1 s, age, idle, CPU half, drive change, Worker death with calls open, T = 3600 | same |
| C3 worker | S1 and S2; a thread and Runtime per run, own allocator with mark and ceiling, thread CPU time, watch at 6 s, `Closed`, exit on stdin end, hard stop | every bullet of S1 and S2; many small objects stop at the mark and cannot be caught; one large request exits the Worker with `js_heap` sent first; no NULL ever reaches the engine; memory after 200 stops; array growth just below the mark; one script stuck, seven right; a built-in that ends after the 6 s answer sends only `Closed`; dropped late ToolResult; R measured | `cargo test --locked -p codemode-worker` |
| C4 cli | Relay 3 with several runs, lock check before each Start, `budget-cpu`, `budget-memory` cap, fixtures; `run-code` unchanged for its user | task 0 vectors; ninth run; `run` crossing `closing`; `started` is always written before Start | `cargo test --locked -p codemode-cli` |

## Gateway tasks (in order)

| Task | Content | Tests that must be there | Check |
| --- | --- | --- | --- |
| G1 surface | `parallel` setting, `run_code` schema and description, synth `slow {ms, meet}`, the two timeout keys | settings accept and refuse; argument bounds; synth overlap and order; exact plugin keys | `-p codemode-synth-server`, `--test settings`, `--test plugins` |
| G2 links | Several open requests per link, `parallel: false` queue, rules S4 (b) and (e), write stall, attribution, concurrent POSTs, cancel per call | crossed replies for two requests; two calls of one request on one link; eviction; line stalled or half written; late reply; link close, 404 and cap with 2 owners | `--test downstream`, `--test learn` |
| G0 kill samples, right after C1 | The kill samples in `native_g.rs` expect the next start to succeed: their own guard goes before it, "the run lock stays" goes, only a sample that does not match adds a main lock line (native-gate §9 exception 1), the snapshot check of `g-killed` comes in | compiles; its helper tests | `--test native_g` (Native rows stay ignored) |
| G3 Workers and places | Admission classes, the queue and start rules of S4, up to 8 cores, rules (a), (c), (d), relay 3 | first run starts one Worker and seven wait for it; the ninth starts a second; never 3 starting; a failed start; `closing` returns a run to the head, and not after its 60 s; the three `Busy` texts; core death fails only its runs; no resend after `outcome_unknown` | `--test guard`, `--test session`, `--test budgets`, `--test relay` |
| G4 time | Backstops, session end, `deferred` in the Host result | paused clock at T = 3600; session end with 64 runs, and with a start in progress | `--test run_code`, `--test lifecycle` |

The check column shows selectors after `cargo test --locked @gw` (AGENTS.md defines `@gw`).

## Join (Core; one person at a time)

1. Real Gateway against the real relay build: the `relay_exe` tests plus one run with two crossed scripts. Add the other ignored `native_g` rows of S11.
2. All checks of AGENTS.md for both workspaces, each exit 0.
3. Contracts, READMEs and 0.4.0 (S12).
4. Independent review of the final head; fixes until ready.

## Isolation fixes (2026-12-23)

On one branch and one PR, after this design is approved. Owners as above; each task starts with its failing test.

| Task | Owner | Content | Check |
| --- | --- | --- | --- |
| K1 ceiling | Core | S5: only the script at the ceiling is abandoned; `observed` of a refused block (S8) | `cargo test --locked -p codemode-worker` |
| K2 long texts | Core | The length check before parse (S8) | same |
| K3 relay, fixtures | Core | The relay rows of S11; the new `g-shared-heap` neighbour fixture and its Worker test | `-p codemode-cli -p codemode-worker` |
| H0 test tool (done, reviewed) | Gateway | The residue comparison of `native_g.rs`, `residue-snapshot.ps1`, its tests and conformance.md §3; its own commit in the same PR | done |
| H1 Native row | Gateway | The second `g-shared-heap` set in `native_g` (S11), on top of H0 | `--test native_g` (Native rows stay ignored) |
| H2 fixture race | Gateway | `src/run/relay_order.rs`: the fixture waits until the warm request's flush has ended before it holds the next flush. Today the late one can be held and the test times out | `--lib relay_order` |
| H3 stdio reply size | Gateway | S3: `guard.rs` skip scan, refusal and receipt; `downstream.rs` error; `result.rs`, `run.rs` message and limit; a mark on a start request's `Flight`; the golden vector text and its SHA-256 in the vectors README | `--lib guard`, `--test guard`, `--test downstream`, then the whole Gateway workspace |
| H4 HTTP size caps | Gateway | S3: in `remote.rs` a size cap of a tool request ends it without closing the link, the raw total at a head or a resume head too; not through `remote_limit` (`guard.rs`), which cuts the whole run | `--lib remote`, `--lib downstream`, `--test learn` |
| Join | Core | Contracts and READMEs of S12 "Isolation fixes", all checks of AGENTS.md for both workspaces, independent review | each exit 0 |

The measurement prototype is a reference, not the patch: it ends the run at a long `tools.result` and keeps results as text, which S8 and S15 do not.

**Evidence to collect again**, because the Worker and the Gateway change: a new release candidate (the earlier one stays unpublished), all seven Native relay rows, the full conformance run with the owner steps of D-20, then the Host smoke. Owner gates 1, 2 and 4 to 9 below apply to this round.

## Owner gates

Each is a separate approval, in this order:

1. The design with its MEASURE rules and proposals. The lock rule of S9 was decided separately on 2026-12-22.
2. Implementation.
3. The change of AGENTS.md, which lands with the contracts.
4. Native rows of S11 on this PC: `g-killed` with one script as soon as C1 and G0 stand, then `g-shared`, `g-killed` with 8 scripts, and `g-full` last.
5. Push, PR and merge.
6. The engine check of S8 (update or go on), then the release candidate.
7. Full release conformance and the owner steps of D-20.
8. Host smoke with the two long runs.
9. Release. The number of Workers is the largest that passed `g-full`.

## Riskiest parts

- **C2 and C3.** Worker and core were written for one run per process. A mistake can give one script another's reply or end eight scripts. Safeguards, each with a test: one `HostSession` per run, IDs never reused, a frame without an open run ends the Worker, no shared state between Runtimes.
- **G2 and G3.** The guard, driver and links were written for one request. G2 lands with one active request, so the existing tests prove it first. A reply reaches only the owner of its wire ID, a send needs its own unused decision, nothing is retried.
- **Not yet observed here:** a CPU limit on a nested Job (`budget cpu`) and a start after a session killed in mid-run without the owner (`g-killed`). Each stays BLOCKED until its case matches.

## Evidence

Progress in ignored `.work/long-parallel-runs.md`; results in ignored `artifacts/long-parallel-runs/verification.md`.

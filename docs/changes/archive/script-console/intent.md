# Intent: Console output and calls in one run
Status: draft

## Problem

The v0.6.1 pilot of [next-measurement](../../next-measurement/spec.md) (2026-12-25; two runs per cell; Codex with gpt-6.1-sol at high, Claude Code with claude-opus-5-6 at medium; read after both Hosts ended; no verdict; `.local/next-measurement/pilot-cx` and `pilot-cc`) shows Codex G losing requests that Claude Code does not:

- **`console`.** 6 of the 14 Codex G runs of the tool tasks (16 with N1's two, which call no tool), one each of T1, T3, H1, H2, H3 and H4, wrote `console.log(...)` in their first script, a search. A run has no `console` ([run-code §3](../../../specs/run-code.md#3-worker-js-surface-rquickjs)), so each failed with `RuntimeError` and cost one request (5.6k to 6.4k tokens with its carry). Claude Code: 0 of 14. The reason did reach the model: `codemode.run.error.message` "ReferenceError: console is not defined" in `structuredContent`, which Codex shows, and the `error:` line of the text block; every run dropped `console.log` on its next request. The same failure hit 2 of 6 Codex direct runs of fewer-retries' model check (both on its task M2); its pass rule counted only top-level `return` errors and refused searches, so it did not show.
- **v0.5.0.** Of its 210 Codex G runs (`.local/c-perf/runs/codex-main-050`, scripts kept in the rollouts), 8 had a failed or refused `run_code` result: 6 a refused search with an object argument (before [D-33](../../../specs/decisions.md#d-33)), 1 `console.log` (p301, the first script of a T1 run) and 1 `TypeError` (p447, a T3 search result read as an array). So `console` failed 1 in 210 then and 6 in 14 now, with the same model. The two releases differ in more than one way, so the cause is not known: v0.5.0's Codex loaded `run_code` through `tool_search` with a longer description (it held "The value of the last expression statement is returned as JSON"), v0.6.1 lists it in the first request with a short one.
- **One call per `run_code`.** In H2 both Codex G runs and in H3 one of two made each `step` or `put` call in a run of its own: 5 to 7 requests where one run needs 3. Claude Code: none. In v0.5.0 every G run searched in a run of its own, as the design expects ([spec](spec.md) S4), so a run with a single call occurred in T1 70 of 70, T3 70 of 70 and T7 53 of 70; the tool calls of a task spread over two or more runs in T7 48 of 70, mostly the same 16 calls made twice (once to show, once to sum) or after one or four probe calls; no run made each tool call in a run of its own, and no v0.5.0 task had ordered calls.
- With the console requests taken out, Codex G/O is 0.981 on H1, 0.985 on H2 (both runs split) and 0.980 on H4 (reported only): no margin.

## Outcome

- `console.log`, `info`, `warn`, `error` and `debug` work in a run; their text comes first in the reply of a completed run, without the text copies of `structuredContent` that the Host result leaves out too, and text over what the run's output allows ends the run with the existing limit error (S1).
- A runtime error keeps naming its reason, as it does now (S2).
- The description asks, once the tools are known, for all calls in one run, in the wording the owner picks (S3).
- What design cannot give on a one-call task, and under which condition, is stated with the ideas left out (S4).
- A model screen on the candidate counts every failed `run_code` result and every split run, its pass rule fixed before its first run ([plan](plan.md)).
- v0.6.2 is what next-measurement measures, after its own amendment with new held-out tasks (plan).

## Affected users and systems

Mode G in both Hosts: `crates/codemode-worker/src/js.rs` and its tests (the J5 allow-list test among them), the `surface` run-code fixture, `crates/codemode-gateway/src/tools.rs` with three golden vectors (only if the text changes), [run-code](../../../specs/run-code.md) §3, one sentence of [ipc-protocol](../../../specs/ipc-protocol.md) §4, [gateway](../../../specs/gateway.md) §10.4, §11.5 and §11.9, one C-12 bullet of [conformance](../../../specs/conformance.md) §6, [decisions](../../../specs/decisions.md) (a new row), README and README.ko. Unchanged: the IPC and relay frames, fields, codec and limits, the core, the Gateway code beside the description, the Broker, the instructions, mode H and the plugins.

## Constraints

- The owner's aims: total tokens below 1.0 against O and against Native on every claim task in both Hosts; the same behaviour in both Hosts; no over-design.
- Owner, 2026-12-25 (selection UI): fix first, then measure.
- The texts are the owner's to fix; no text grows without a reckoned gain; no benchmark task word in a text.
- Isolation and protocol unchanged: no new capability, frame, field or limit; no output is cut.
- [next-measurement S2](../../next-measurement/spec.md#s2-tasks): a text or behaviour change after a result needs a new version and new held-out tasks; its approved files are not edited here.
- Neither a task nor the pass rule changes because of an expected result.
- Documents only until approved; no build, Host, model or Native run.

## Decisions

Owner, 2026-12-25 (selection UI); implementation approved, the PR, the release and the screen asked separately:

- O1: spec S1, with the two surface checks narrowed by `console` alone: the `surface` fixture no longer probes `console` (23 names instead of 24), and the J5 allow-list test (`global_names_are_the_standard_set_plus_tools`) admits `console` as a second added global; both still pin every other name.
- O2: spec S3 option A.
- O3: the plan's screen: 36 runs (Codex 24, Claude Code 12), the call order counts in K3, a cap of 1.2 million tokens.

## Open questions

None: O1 to O3 are decided (Decisions).

## Expected effect (estimate, no claim)

Method: the per-request token records of the pilot's Codex G runs. A console run is recomputed without its first request and without that exchange's carry in each later request (it then lies within 0.5% of its clean twin). A split H2 or H3 run is recomputed as search, one run, answer: H3 from its batched run p41 (16,068), H2 from its own requests (about 15,900). O and Native as piloted (pilot means). The S3 text is not added: option A adds about 30 tokens to a three-request run (0.2%).

| Codex | T1 | T3 | T7 | H1 | H2 | H3 |
|---|---|---|---|---|---|---|
| G/O, pilot | 0.862 | 0.555 | 0.199 | 1.160 | 1.100 | 0.837 |
| G/O, console works | 0.737 | 0.499 | 0.199 | 0.981 | 0.985 | 0.740 |
| G/O, and every run batched | 0.737 | 0.499 | 0.199 | 0.981 | 0.588 | 0.490 |
| G/Native, pilot | 0.955 | 0.808 | 0.654 | 0.894 | 1.041 | 0.884 |
| G/Native, console works | 0.816 | 0.727 | 0.654 | 0.756 | 0.932 | 0.782 |
| G/Native, and every run batched | 0.816 | 0.727 | 0.654 | 0.756 | 0.557 | 0.518 |

A split H3 run without the console loss costs 32,424 tokens (G/O 0.989, G/Native 1.045). Claude Code lost nothing; its pilot ratios stay: G/O 0.572, 0.550, 0.529, 0.870, 0.519, 0.857 and G/Native 0.372, 0.399, 0.533, 0.470, 0.455, 0.545 (T1, T3, T7, H1, H2, H3).

Chance that Codex passes at look 1 (next-measurement S1: 15 runs a cell, Welch, 98%), by a parametric simulation with many assumptions (spreads from the duplicate pilot runs and v0.5.0; a lost or extra request adds 5,500 tokens):

| Assumption | P(passed) | Nearest |
|---|---|---|
| No lost or extra request in any arm, every H2 and H3 run batched | 0.97 | T1 G/O 0.97 |
| 3% of G runs lose a request, 90% batched | 0.58 | H1 G/O 0.63 |
| The same, and 10% of O runs take one more `tool_search` | 0.16 | H1 G/O 0.18 |

H1 G/O decides: on a one-call task both arms make three requests (spec S4), so it stays near 0.98 and passes only when neither arm's 15 runs holds an extra request.

## Acceptance criteria

- AC1: the five `console` methods format as spec S1 says, a logged reply loses its text copies of `structuredContent` by S1's rule, and a completed run's output content starts with one text block holding the text; a run without console output gives today's Result.
- AC2: console text over what the run's output allows ends the run with `ResourceLimitExceeded` `worker_result_bytes`, uncaught, with no cut and no added line; a console call sends nothing and is no call.
- AC3: a failed run shows no console text and names its reason as S2 says.
- AC4: in mode G the `run_code` description is exactly the text the owner picked in S3, in both revisions; nothing else of the definition, the instructions or mode H changes.
- AC5: only the tests, the fixture and the vectors the plan names change, each new vector hash approved by the owner; no protocol, relay, core Host or other Gateway code changes.
- AC6: the model screen ran on the candidate with its pass rule fixed before its first run and passed, before the full conformance; its redacted result is in `artifacts/script-console/verification.md`.
- AC7: no effect is claimed before the next measurement.

## Scope, exclusions, dependencies and permissions

In: spec S1, the S3 text, their tests, fixture, vectors, contract texts, the decisions row, the README lines and the model screen. Out: the ideas of spec S4; the version, the release and the README upgrade line (the release change); next-measurement's amendment with new held-out H1 to H4. Building, the vector hashes, the screen, the release and every model run need the owner's approval.

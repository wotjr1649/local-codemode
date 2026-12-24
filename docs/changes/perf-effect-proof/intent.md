# Intent: Prove performance and effect before a marketplace listing
Status: draft

## Problem

The owner made a marketplace listing outside this repository conditional on proof that local-codemode performs and helps (2026-12-20). The owner's directive asks for fixed-task A/B comparisons against direct MCP and the Hosts' own code modes (Claude Code, Codex), checks of current Claude Code, Codex and Cloudflare developments and of cmcp, Skarn and other MCP implementations, adoption of what is worth adopting, and analysis of the "Local Code Mode improvement proposals" of a third-party research report. No measurement exists yet: [gateway §6](../../specs/gateway.md#6-claim-rules-and-measurement) defines the comparison conditions and the claim rules. The first revision of this plan pinned v0.1.1 and was never run; the current release is v0.3.1.

## Outcome

- For Claude Code first, a fixed task set and harness measure `run_code` (G) against plain MCP calls (O) and Claude Code's own code mode (Native): (a) total tokens and turns, (b) task success, (c) added latency per run, (d) CPU time and memory of the session's whole process tree. Tokens and success are judged for non-inferiority and then, only where that is supported, for superiority, by rules fixed before the runs. Wall time, latency, CPU time, memory and startup latency are published as measured, without a verdict, including results on which local-codemode is worse.
- Three steps, each with its own approval: latency without a model, a pilot of 18 runs, and the main measurement of 180 to 480 runs (spec S8.3), approved only after the pilot's cost is known. Latency is measured on v0.3.1 as the "before" and again, with CPU time and memory, on v0.3.1 and the next version (v0.4.0) in one session as the "after" (spec S8.1); the pilots and the main measurements run on v0.5.0 only, the release whose Gateway instructions, G tool texts and search were changed after the v0.4.1 pilots (spec S8.2).
- The results support, refute or leave undecided each claim of the spec, under the gateway §6 claim rules, and are recorded in ignored evidence with a redacted summary.
- The latency step keeps the cost of 16 serial calls on both versions, so that the parallel calls of the next version can be compared with v0.3.1.
- An architecture comparison with Claude Code Code Mode, Codex code mode, Cloudflare Code Mode, cmcp, Skarn and Bifrost Code Mode rests on their primary sources and published numbers, each with its measurement conditions.
- Each improvement candidate (below) has a disposition: adopted through its own reviewed change, measured first, or rejected with a reason.

## Affected users and systems

Prospective users deciding from the listing; the Gateway and core only through later adopted changes; the synthetic test server; Claude Code sessions and model usage during measurement (owner-authorized only).

## Constraints

- AGENTS.md Boundaries: generated code runs only inside the MXC Worker through `run_code` in an owner-authorized use. The Native arm runs model-generated code in Claude Code's own code mode, outside the MXC Worker (Claude Code documents that the JavaScript and its MCP calls run outside its sandbox), so it runs only under the AGENTS.md exception for measurements against `run_code`: an owner-authorized measurement run with synthetic MCP servers only, a disposable directory, fixed prompts and every other tool and server denied; outside it the arm is BLOCKED, distinct from NOT_RUN. No third-party or untrusted code runs on this PC and no VMs, so cmcp, Skarn, Bifrost and Cloudflare are compared from documentation and published numbers, not run here (gateway §6).
- gateway §6 claim rules bind: no claim that G replaces Host Code Mode or is better in general, no promised savings rate, no average over axes or tasks; on tokens and success, non-inferiority within a margin approved before measurement and superiority only after it, by a rule and a correction approved before measurement; a superiority over Native only as the measured result on its task and axis, with the O to Native ratios and the unmeasured mixed-session loss stated beside it, never as G being better than Host Code Mode; security claims only from conformance PASS items.
- Model turns cost money and use the owner's account; every measurement run needs owner authority. Personal data and machine identifiers stay out of tracked files; aggregated results are published with their test conditions only after owner review (AGENTS.md).
- The report's content is third-party data; every fact used is checked against primary sources (ignored notes in `.local/c-perf/`).

## Decisions

Owner decisions of 2026-12-24 (UI): CPU time and memory are measured and compared with Claude Code's own code mode too; tokens and success are judged for non-inferiority first and, only when that is supported, for superiority, with criteria fixed before the runs; results on which local-codemode is worse are published as well. Then, on the reviewed design: a Bonferroni correction over the eight superiority tests; the number of main runs set from the pilot by the rule of spec S8.3, at most 70 per G and Native cell (180 to 480 runs), the main measurement approved separately after the pilot's cost is known; a superiority over Host code mode published only as the measured result on its task and axis, with the statement that the mixed-session loss was not measured, never as "better than Host Code Mode"; CPU time, memory, wall time and latency published without a verdict. These supersede the fixed 180 runs of the main measurement and, for tokens and success only, "Superiority on every axis is not the target" in the 2026-12-20 claim target below; the other axes keep no verdict.

Owner decisions of 2026-12-22 (UI): Claude Code first; the design covers latency without a model, then a pilot of 18 runs, then the main measurement of 180 runs only after the pilot cost is known; Codex waits; design scope only, and every run needs its own approval.

Owner decisions of 2026-12-24 (UI): Codex is measured too, as its own batch (spec S11) with its own design and run approvals: model gpt-6.1-sol at effort high (the owner's daily setting, chosen knowing that its instructions name `functions.exec`), the three MCP resource tools accepted in every arm and counted, each Host its own family of eight tests, and a dedicated Codex home in which the owner signs in personally. The Codex pilot comes first, then the main measurements of both Hosts one after the other, each run with its own approval. Claude Code's rules, margins and runs are unchanged, and no claim compares or pools the two Hosts; this supersedes "Codex waits" above.

Owner decision of 2026-12-24 (UI), after the first pilots: v0.4.1 carries the Gateway's MCP instructions ([server-instructions](../archive/server-instructions/intent.md)); after its release both Hosts get a new pilot of 18 runs, then the main runs, each with its own approval. Every model run moves from the next version (v0.4.0) to v0.4.1; the first pilots on v0.4.0 stay on record as the reason for the change, are never pooled with later runs and give no n (spec S8.2). Rules, margins and tasks are unchanged.

Owner decisions of 2026-12-24 (UI), after the v0.4.1 pilots: a new version first, then its measurement, so the Claude Code main measurement on v0.4.1 was stopped before its first run; the Gateway's instructions, G tool texts and search change ([fewer-requests](../archive/fewer-requests/intent.md), D-26) and ship with removable drives as v0.5.0; both Hosts get new pilots of 18 runs on v0.5.0, then the main runs, each with its own approval. This supersedes v0.4.1 as the release of every model run; the v0.4.0 and v0.4.1 pilots and the candidate trials stay on record, are never pooled and give no s or n (spec S8.2). Rules, margins and tasks are unchanged.

Owner decisions of 2026-12-20 (UI) that still hold:

- No measurement, real MCP connection or Native run without separate approval.
- Claim target: G non-inferior to O and to the Host's code mode on task success and total tokens within a margin approved before measurement; latency and memory published as measured; the isolation claim only from conformance PASS items. The listing condition is judged on these results. Superiority on every axis is not the target, because gateway §6 forbids a replacement claim and a fresh MXC Worker per run is expected to cost startup time and memory.
- Servers: synthetic servers first; real servers and queries are a later stage with their own approval.
- A narrowly scoped boundary exception in AGENTS.md for measuring the Hosts' own code modes (measurement only, synthetic servers only, a disposable directory, fixed prompts, other tools denied), landed by its own reviewed PRs (#36, #37).
- A small pilot estimates variance and cost before the main runs are approved.
- Aggregated results with their test conditions may be published after owner review (PR #37); raw values stay in ignored evidence.

Owner decisions of 2026-12-22 (UI), after the first draft: latency without a model runs on release v0.3.1, the installed one, taken from its published assets, as the "before", and the same script runs again on the next version; the pilot and the main measurement run on the next version, not on v0.3.1; parallel and asynchronous tool calls and a longer run limit are decided for the next version without a measurement first.

Superseded by the 2026-12-22 revision: the v0.1.1 pin; the limit of 8 effective servers (v0.3.1 allows 64; 8 is now only the chosen scale); the H arm (not measured here); the Codex arms, which return as the separate Codex batch of spec S11; the 48-run pilot.

## Findings that shape the scope (from primary sources; details in ignored notes)

- Claude Code Code Mode is experimental, runs the model's JavaScript in the session, outside the sandbox (the docs advise a container or VM for isolation), and Claude Code also defers MCP tool definitions through tool search by default. Codex code mode runs model code through its own host (sandboxed V8 per its changelog) and wrapped every MCP call in S13. Cloudflare Code Mode exposes search and execute over an OpenAPI spec in Dynamic Worker isolates and publishes token counts measured with tiktoken. cmcp (Rust, QuickJS with a 64 MB limit, ~40k-character result truncation) and Skarn (Rust, QuickJS, AppContainer and a Job Object on Windows) are local aggregators. Bifrost publishes a vendor benchmark with pass rates, cumulative input tokens and wall time at 96, 251 and 508 tools.
- Expected trade-off: a fresh MXC Worker per run costs startup time and memory that in-process engines do not pay; local-codemode's distinct property is OS-enforced isolation proven by conformance.

## Improvement candidates (report section 8 and the findings)

| Candidate | Current state | Proposed disposition |
|---|---|---|
| Five-digit UBR handling | The gate acceptance table was removed as D-17 P2 landed; the P5 build and revision table drives only the update hint; the build-26100 precheck stays (`codemode-sandbox` policy); the UBR is read as a registry DWORD and existing tests cover five-digit revisions | Reuse that evidence; no action |
| Broker permission model, `readOnlyHint` not trusted | Registration is the grant (D-17); annotations are never read (gateway §2) | Done |
| Policy on calls inside `run_code` | The Broker applies each server's `allow` list per tool on every call; arguments are not a decision input. Host rules (Claude Code 2.1.352 per-argument deny/ask) cannot see calls made inside `run_code` | Record the difference for users; argument-level policy only on a concrete need, as its own intent |
| Run lock and exit evidence | Owner-liveness rule landed in P2 | Done |
| Separate internal result and model-visible output limits | One 1 MiB request output; the Host output limit relation is open (gateway §7 item 9) | Not measured by this revision (T6 is not run); stays open |
| Prompt-cache-friendly discovery | Three stable tools; cross-request cache deferred by R-07 | Not measured by this revision (one scale); stays open |
| O/Native/G measurement | Contract exists, not run | This intent; H is not measured |
| Parallel and asynchronous tool calls, a longer run limit | v0.3.1: sequential calls, 20 s execution limit; product §2 and §5 defer parallel calls | Decided for the next version (owner, 2026-12-22); its own change records the decision and revises product §2 and §5 and the run-limit contracts. Step 1 here times the calls before and after; no cell reaches a run limit |
| MCP events, long-running work | Deferred | Keep deferred |

## Open questions

None for the draft. Every run remains a separate approval.

## Acceptance criteria

1. The task set, harness, arms, metrics, margins and verdict rules are fixed in an approved spec before the runs they govern.
2. Every result is recorded with the release, Host and its version, model, settings and repetitions; unrun arms are NOT_RUN and arms the boundary forbids are BLOCKED.
3. Each claim of the spec is marked supported, refuted or undecided by the approved rule; no claim outside gateway §6.
4. The architecture comparison cites a primary source for every fact and states each published number's conditions.
5. Every improvement candidate has a recorded disposition.
6. CPU time and memory of every latency, footprint and model run are recorded with their source (Job accounting, kept handle or sample) and published per group, without a verdict.
7. Codex results come from the Codex batch alone, under the same tasks and rules, with their own runs, n and error statement, and are never compared or pooled with Claude Code results.

## Scope, exclusions, dependencies and permissions

In: measurement design, harness, the synthetic server options it needs, runs, comparison and the candidate dispositions. Out: H measurements, any comparison or pooling of Claude Code and Codex results, real MCP servers, mixed sessions, the contracts and implementation of parallel calls and a longer run limit (their own change), running third-party implementations on this PC, changing the claim rules without an owner decision, the marketplace listing itself. Step 1 depends only on the v0.3.1 published assets (the same bytes as the owner's install; no installation); its second run depends on the release of v0.4.0, the pilots and the main measurements on the release of v0.5.0, and the model runs on the owner's model authority. Needs owner authority for design approval, every run, spending and any Git publication.

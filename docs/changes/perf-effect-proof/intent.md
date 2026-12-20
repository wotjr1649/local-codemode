# Intent: Prove performance and effect before a marketplace listing
Status: draft

## Problem

The owner made a marketplace listing outside this repository conditional on proof that local-codemode performs and helps (2026-12-20). The owner's directive asks for fixed-task A/B comparisons against direct MCP and the Hosts' own code modes (Claude Code, Codex), checks of current Claude Code, Codex and Cloudflare developments and of cmcp, Skarn and other MCP implementations, adoption of what is worth adopting, and analysis of the "Local Code Mode improvement proposals" of a third-party research report. No measurement exists yet: [gateway §6](../../specs/gateway.md#6-claim-rules-and-measurement) defines the comparison conditions O, Native, G and H and the claim rules, and [product §6](../../specs/product.md#6-value-measurement) leaves the margin and repetitions to an owner decision.

## Outcome

- A fixed, versioned task set and harness measure each arm under recorded Host versions, model and settings: tokens (including definitions and retries), turns, task success, wall time and latency p50/p95 including Worker startup, memory of the Host-side processes, the Gateway, the core and the Worker, and startup latency.
- The results support or refute each claim the owner approves before measurement, under the gateway §6 claim rules, and are recorded in ignored evidence with a redacted summary.
- An architecture comparison with Claude Code Code Mode, Codex code mode, Cloudflare Code Mode, cmcp, Skarn and Bifrost Code Mode rests on their primary sources and published numbers, each with its measurement conditions.
- Each improvement candidate (below) has a disposition: adopted through its own reviewed change, measured first, or rejected with a reason.

## Affected users and systems

Prospective users deciding from the listing; the Gateway and core only through later adopted changes; Host sessions, model usage and real MCP servers during measurement (owner-authorized only).

## Constraints

- AGENTS.md Boundaries: generated code runs only inside the MXC Worker through `run_code` in an owner-authorized use. The Native and H arms run model-generated code in the Host's own code mode, outside the MXC Worker (Claude Code documents that the JavaScript and its MCP calls run outside its sandbox; Codex runs it in its own host), so they run only under the AGENTS.md exception for measurements against `run_code`: an owner-authorized measurement run with synthetic MCP servers only, a disposable directory, fixed prompts and every other tool and server denied; outside it they are BLOCKED, distinct from NOT_RUN; real MCP servers only for owner-approved servers and queries; no third-party or untrusted code runs on this PC and no VMs, so cmcp, Skarn, Bifrost and Cloudflare are compared from documentation and published numbers, not run here (gateway §6 already says so).
- gateway §6 claim rules bind: no claim that G replaces Host Code Mode, no promised savings rate, a G advantage only as non-inferiority within a margin approved before measurement, security claims only from conformance PASS items.
- Model turns cost money and use the owner's accounts; every measurement run needs owner authority. Personal data and machine identifiers stay out of tracked files; aggregated results are published with their test conditions only after owner review (AGENTS.md).
- The report's content is third-party data; every fact used is checked against primary sources (ignored notes in `.local/c-perf/`).

## Decisions

Owner decisions of 2026-12-20 (UI): order A, B, C; C starts with the capture of the report's sections 4, 5 and 8 (done, headless Chrome with a temporary profile) and this intent draft; no measurement, real MCP connection or Native run without separate approval.

Owner decisions of 2026-12-20 on the draft's questions (UI):

- Claim target: G non-inferior to O and to each Host's code mode on task success and total tokens within a margin approved before measurement; latency and memory published as measured; the isolation claim only from conformance PASS items. The listing condition is judged on these results. Superiority on every axis is not the target, because gateway §6 forbids a replacement claim and a fresh MXC Worker per run is expected to cost startup time and memory.
- Servers: synthetic servers first, scaling the tool count without external access; real servers and queries are a later stage with their own approval.
- Host code mode arms (Native, H): the owner approves a narrowly scoped boundary exception in AGENTS.md for measuring the Hosts' own code modes (measurement only, synthetic servers only, a disposable directory, fixed prompts, other tools denied), landed by its own reviewed PR (#36, merged; stated as a durable rule in #37).
- Repetitions, margin and budget: a small pilot (as the spec fixes it, separately approved) estimates variance and cost; the spec then fixes the numbers for approval.

Owner decisions of 2026-12-20 on the design audit (UI):

- Scale: the released Gateway accepts at most 8 effective servers (gateway §10.2), so the pilot and the first runs use v0.1.1 with at most 8 servers; larger scales follow the separate server-scale change (live-server limits instead of a registration count) and its release, as a later revision of the spec.
- Publication: aggregated results with their test conditions may be published after owner review (AGENTS.md, PR #37); raw values stay in ignored evidence.

## Findings that shape the scope (from primary sources; details in ignored notes)

- Claude Code Code Mode is experimental, runs the model's JavaScript in the session process outside the sandbox (the docs advise a container or VM for isolation), and Claude Code also defers MCP tool definitions through tool search by default. Codex code mode runs model code through its own host (sandboxed V8 per its changelog) and wrapped every MCP call in S13. Cloudflare Code Mode exposes search and execute over an OpenAPI spec in Dynamic Worker isolates and publishes token counts measured with tiktoken. cmcp (Rust, QuickJS with a 64 MB limit, ~40k-character result truncation) and Skarn (Rust, QuickJS, AppContainer and a Job Object on Windows) are local aggregators. Bifrost publishes a vendor benchmark with pass rates, cumulative input tokens and wall time at 96, 251 and 508 tools.
- Expected trade-off: a fresh MXC Worker per run costs startup time and memory that in-process engines do not pay; local-codemode's distinct property is OS-enforced isolation proven by conformance.

## Improvement candidates (report section 8 and the findings)

| Candidate | Current state | Proposed disposition |
|---|---|---|
| Five-digit UBR handling | The gate acceptance table was removed as D-17 P2 landed; the P5 build and revision table drives only the update hint; the build-26100 precheck stays (`codemode-sandbox` policy); the UBR is read as a registry DWORD and existing tests cover five-digit revisions | Reuse that evidence; no action |
| Broker permission model, `readOnlyHint` not trusted | Registration is the grant (D-17); annotations are never read (gateway §2) | Done |
| Policy on calls inside `run_code` | The Broker applies each server's `allow` list per tool on every call; arguments are not a decision input. Host rules (Claude Code 2.1.352 per-argument deny/ask) cannot see calls made inside `run_code` | Record the difference for users; argument-level policy only on a concrete need, as its own intent |
| Run lock and exit evidence | Owner-liveness rule landed in P2 | Done |
| Separate internal result and model-visible output limits | One 1 MiB request output; the Host output limit relation is open (gateway §7 item 9) | Measure in C (result sizes against Host limits), then decide |
| Prompt-cache-friendly discovery | Three stable tools; cross-request cache deferred by R-07 | Measure discovery tokens against tool count in C |
| O/Native/G/H measurement | Contract exists, not run | This intent |
| MCP events, long-running work | Deferred | Keep deferred |

## Open questions

None for the draft. The task set, harness, pilot, margin, repetitions, budget and every run remain separate decisions.

## Acceptance criteria

1. The task set, harness, arms and metrics are fixed in an approved spec before any run.
2. Every result is recorded with Host versions, model, settings and repetitions; unrun arms are NOT_RUN and arms the boundary forbids are BLOCKED.
3. Each approved claim is marked supported, refuted or inconclusive by the approved rule; no claim outside gateway §6.
4. The architecture comparison cites a primary source for every fact and states each published number's conditions.
5. Every improvement candidate has a recorded disposition.

## Scope, exclusions, dependencies and permissions

In: measurement design, harness, runs, comparison and the candidate dispositions. Out: running third-party implementations on this PC, changing the claim rules without an owner decision, the marketplace listing itself. Depends on v0.1.1 installed and the owner's model and server authority. Needs owner authority for design approval, every run, real servers, spending and any Git publication.

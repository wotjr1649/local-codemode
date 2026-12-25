# Intent: Next measurement, fewer tokens than both baselines
Status: draft

## Problem

The owner made the marketplace listing depend on proof that the next version uses fewer tokens than the baseline: below 1.0, not within the 1.10 margin of [perf-effect-proof](../perf-effect-proof/spec.md). The baseline is direct MCP (O) and the Host's own code mode (Native), each on its own, in Claude Code and in Codex. The change marketplace-listing (spec R6 step 5) names this change's pass rule as its gate and leaves the rule to this change.

The v0.5.0 main measurement in Claude Code (180 runs, 2026-12-24) gave G over O 0.936, 1.153 and 0.939 on T1, T3 and T7, and G over Native 0.596, 0.836 and 0.981; the 95% upper bounds of T3 against O (1.263) and T7 against Native (1.031) are not below 1.0. The Codex v0.5.0 main measurement (480 runs, 2026-12-24, every run correct) gave G over O 1.157, 0.992 and 0.249 and G over Native 1.287, 1.212 and 0.976. The next version changes what the model sees and gets back (short-tool-text: the instructions' first line, a short `run_code` description loaded from the first request as mode G's only tool, the TS declaration in each search item, details only in failed results, no ledger after a good run, no text copies) and the start cost (lighter-start), and v0.6.1 adds fewer-retries (the description says there is no top-level return and how `tools.search` is called; refused and empty searches say what to do). Its token effect is so far a calculation from the v0.5.0 records. perf-effect-proof's rules stay as they are for v0.5.0.

The owner also wants less CPU time, less waiting and a shorter time to the answer than v0.5.0, and a model that uses the Gateway by itself.

## Outcome

- One pass rule, fixed before any run: per Host, G's 95% upper bound below 1.0 against O and against Native on each claim task of spec S1, success non-inferior, and the results passed, not passed or undecided (spec S1).
- T1, T3 and T7 kept, and four held-out tasks written after the texts were fixed, each testing one risk of the new texts; three carry the claim, and the fourth runs in the pilot only and is reported (spec S2).
- The per-request cost of the Gateway in a session that never calls it, and the ratios at a larger base context, as reported numbers without a verdict (spec S3).
- The Gateway's first `run_code` and the CPU time per run compared with v0.5.0 in one model-free session, what lighter-start's own measurement does not show; time to the answer, CPU time and memory of the model runs as ratios to the other arms; all reported, none a condition (spec S4).
- The fewest harness changes, including the known parser defect, a batch stop at every NOT_RUN, and `Reply-Fields` left as it is (spec S8), and a cost per Host computed from the recorded runs (plan).

## Affected users and systems

Prospective users reading the listing; the synthetic server (one new start option); `bench/perf-effect`; Claude Code and Codex sessions and model usage during the runs (owner-authorized only). No product code changes here.

## Constraints

- AGENTS.md Boundaries, as for perf-effect-proof: the Native arm runs model code outside the MXC Worker only under the exception for measurements against `run_code` (owner-authorized run, synthetic servers only, disposable directory, fixed prompts, every other tool and server denied); the real install and state are never used; every run needs its own owner approval.
- gateway §6 claim rules bind. An upper bound below 1.0 also supports non-inferiority at 1.10, and the joint claim uses the intersection-union rule as its multiplicity rule; gateway §6 and product §6 are updated with the results change (spec Contracts changed). No claim compares or pools the Hosts.
- The texts of short-tool-text were fixed on 2026-12-24 before the held-out tasks were written, and were made from the v0.5.0 records; no text or tool listing the model sees changes after a result without a new version and new held-out tasks. Two later changes of short-tool-text, the declaration in each search item (S10) and mode G listing `run_code` alone (S11), were decided on 2026-12-25 after the first H1 to H4 were written, from the v0.5.0 records with that H1 known, and before any result of this measurement (spec S2). fewer-retries changed the `run_code` description and the search results on 2026-12-25, after the v0.6.0 automatic-use test, with H1 to H4 known and before any result of this measurement; by spec S2's rule those H1 to H4 are withdrawn unrun, and H1 to H4 are written anew after fewer-retries' model check passed, on its final texts.
- The Codex v0.5.0 main measurement ended on 2026-12-24 and is analysed and reported. Its records and the Claude Code main's serve this design for planning only (spec S1's chances, the plan's cost) and are never data of this measurement. The harness edits may start after approval and an implementation decision (spec S8).
- Personal data and machine identifiers stay out of tracked files; aggregated results are published only after owner review.

## Decisions

Owner, 2026-12-24 (directive for this design): below 1.0, not 1.10, against direct MCP and against the Host's own code mode, each on its own, in Claude Code and in Codex; the listing depends on this result; less CPU time, less waiting and a shorter time to the answer than v0.5.0; the model uses the Gateway by itself. Owner, 2026-12-24 (short-tool-text): its texts are final. Owner, 2026-12-24 (chat): from the next measurement on, fewer runs; it takes too long. The automatic-use test runs before this measurement, with its own approval. Owner, 2026-12-25 (selection UI): D1 two fixed looks, at 15 and at 30 runs per G and Native cell with O 15, the one-sided 2.5% split 1% and 1.5% over the looks; D2 the Gateway's first `run_code`, CPU time, waiting and time to the answer are reported only, not a condition; D3 T1, T3, T7, H1, H2 and H3 carry the claim, H4 is reported from the pilot only; D4 the larger base context is computed from the main runs only. Short-tool-text, 2026-12-25: each search item carries the tool's TS declaration (S10), and mode G lists `run_code` alone (S11). Owner, 2026-12-25 (selection UI): fix first, then measure; the release is v0.6.1 with fewer-retries. Owner, 2026-12-25: the automatic-use test is not repeated on v0.6.1. Amendment of 2026-12-25 (approved the same day): the two Hosts' pilots, and then their mains, may run side by side (spec S7). Owner, 2026-12-25 (selection UI): the amendment's cut of Claude Code's O to 5 runs on T1, T3 and T7 is withdrawn, because the success verdict pools the claim tasks and the cut would weight them unequally between G and O; O runs 15 times on every claim task in both Hosts, as D1 set it.

## Open questions

None; D1 to D4 were decided on 2026-12-25 (Decisions); the choices not taken stand in the plan's rejected alternatives.

## Acceptance criteria

1. The pass rule, tasks, answers, checks, arms, n and harness hashes are approved and recorded before the first pilot run; the task file hash is recorded before any run and with every run.
2. Each Host is passed, not passed or undecided by spec S1 alone; the listing gate is "shown" only when both Hosts passed and the owner accepted the result.
3. The held-out tasks were written after the texts were fixed, as the spec records; no text changes after a result without a new version and new held-out tasks.
4. H4, N1, the computed base-context ratios and every CPU, memory and time number are published as measured, with their conditions and no verdict, and the results state that whether the release uses less CPU time, waits less or answers sooner than v0.5.0 is not judged; each token ratio stands beside its task's success difference and interval.
5. The harness changes of spec S8 pass their self-tests and the Gateway workspace checks; the v0.5.0 results stay reproducible from the commit that holds their recorded tool hashes.

## Scope, exclusions, dependencies and permissions

In: the pass rule, the tasks and synthetic tools, the harness changes, the model-free comparison with v0.5.0, the pilots and main measurements of the next version in both Hosts, and their analysis. Out: product changes, the automatic-use test (its own change and approval), real MCP servers, mixed sessions, mode H, a comparison or pooling of the Hosts, the listing itself. Depends on: the release of v0.6.1 (short-tool-text with S10 and S11, lighter-start and fewer-retries), the automatic-use test (v0.6.0), fewer-retries' model check passed on the v0.6.1 candidate, the rewritten H1 to H4, and owner approval of these documents, an implementation decision, every run and any Git publication.

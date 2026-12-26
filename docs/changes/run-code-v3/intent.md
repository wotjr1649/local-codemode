# Intent: Fewer requests in run_code
Status: draft

## Problem and evidence

Codex spends model requests on scripts that only search for tools already named in the task. In trial 2 (36 correct synthetic runs, 12 per variant), V0 to V3 went from 250,936 to 162,333 total tokens and from 12 to zero search-only runs. The Claude Code check (9 correct runs) used 38,210 versus 37,822 tokens in the three matched pairs (+388, about 1%), with six requests in each arm.

## Outcome and limits

Use V3 byte for byte in both Hosts. The owner selected it on 2026-12-26 and accepted the Claude Code cost. These are small trials on tasks that name the tools. A task with unnamed tools still needs discovery, and V3 still split the ordered calls in three of four Codex runs. The trials establish no release-wide savings.

## Observer evidence

The 2026-12-26 observer comparison passed using synthetic processes only. All 72 cells of 100 samples were valid, and neither observer misattributed a process. The old observer missed 1,193 of 3,600 samples and the new one missed 13 of 3,600. All 13 new misses were in the closed-handle 5 ms cells with forced GC. Release N-08 remains a candidate check.

## Acceptance and scope

The Gateway lists the exact description in the [spec](spec.md) and passes its existing checks with the expected vector updates. The [plan](plan.md) covers the separate observer change, release v0.6.4 and its fresh measurement. This draft awaits owner approval. Implementation, execution and publication require their respective owner authorizations.

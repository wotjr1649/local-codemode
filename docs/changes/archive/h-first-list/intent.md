# Intent: Let the first H tool list collect every server within its bound
Status: draft

## Problem

The [server-scale](../server-scale/intent.md) change lets the session's first H `tools/list` collect the catalog itself and publish what is ready, and relies on `notifications/tools/list_changed` for what becomes ready later. A 2026-07-28 Host gets no such notification ([gateway §10.4](../../../specs/gateway.md#104-tools-per-mode), server-scale S6 residual), so it keeps its first list for the whole session. The owner-authorized Host smoke of main 00b49e5 (Claude Code, 2026-07-28, 64 synthetic servers) showed the effect: the first list held 34 of the 64 servers, and the Host never saw the other 30, although the background sweep had all 64 entries ready about 3 s after start (artifacts/server-scale/verification.md, ignored).

The first list stops early for two reasons in the approved contract and its implementation:

- Its steps are charged to the list's own request budget (32 sends shared by all steps), and before each step it requires 8 sends to remain, so it can run about 25 steps at most.
- A step whose link finds no live place is skipped at once, although places held by just-stopped links free within milliseconds.

## Outcome

- The session's first H `tools/list` gives every eligible server one collection step within its existing 30 s collection bound, so a Host that is never notified still sees every server that can be listed in that time.
- Each such step has its own budget of 8 sends and 1 MiB received, counted inside the list's request scope so that its admission, cancellation and deadline still stop it; the list's request totals are not spent on collection.
- A step whose server has no live place waits for one under the capacity rule of a request start, within the 30 s bound; a server still without a place is left to the sweeps with its reason.
- Later lists, G discovery, the background sweeps, the live cap and the catalog limits are unchanged.

## Affected users and systems

H-mode users with many servers, chiefly on 2026-07-28 Hosts (current Claude Code). Gateway downstream collection and request budget (`crates/codemode-gateway/src/downstream.rs`, `guard.rs`), their tests, server-scale spec S3, S5, S6 and acceptance 7, gateway §3, §10.4, §10.7 and §12.7.

## Constraints

- Finite caps stay: the 30 s collection bound and the 40 s list deadline, at most 8 live links, per-step 8 pages, 8 sends and 1 MiB, the catalog totals.
- No new Host protocol surface (no `subscriptions/listen`).
- Every safety and isolation rule of AGENTS.md; synthetic servers only in tests and smokes.

## Decisions

- Owner (UI, 2026-12-21): make the first H list wait for the full collection within its bound and then release v0.2.0, rather than releasing with the limit documented or adding `subscriptions/listen`.
- Proposed: give the first list's steps per-step budgets (8 sends, 1 MiB) inside the list's request scope instead of the list's shared totals. This replaces the S6 wording the owner approved on 2026-12-21 for review finding 7 (8 pages plus the shared 32 sends), whose shared budget is what stops the list early.
- Proposed: the first list's steps wait for a live place like a request start (S3: eviction of an idle link past its grace, at most 10 s of capacity wait), bounded by the 30 s collection bound.
- Proposed: collection cleanup follows the link a collection start opened, whichever step lists it, so a link a background step opened does not keep its place through the first list.

## Open questions

None.

## Acceptance criteria

- With 64 scripted stdio servers and a cold catalog, the session's first H `tools/list` publishes the tools of all 64 servers.
- The first list's collection spends none of the list's request budget; a step over 8 sends or 1 MiB fails only its own entry.
- With 8 `keepAlive` links holding every live place, the first list ends within its 30 s bound and the other entries are `failed` with `Busy` or `pending`.
- Existing Gateway tests, fmt and clippy pass in the Gateway workspace.
- An owner-authorized Claude Code H smoke over 64 synthetic servers shows s64's tools in the first list.

## Scope, exclusions, dependencies and permissions

In scope: the first H list's collection, its tests, and the contract text above. Out of scope: `subscriptions/listen`, later lists, G discovery, release and publication. The H smoke rerun, commit, push, PR, merge and v0.2.0 each need the owner's approval.

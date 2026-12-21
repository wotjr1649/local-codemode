# Intent: Release v0.2.0
Status: draft

## Problem

The published release is v0.1.1. Since then main gained the [server-scale](../archive/server-scale/intent.md) change (no registration count cap; live links capped at 8; a background tool catalog) and the [h-first-list](../archive/h-first-list/intent.md) change (the first H tool list collects every server with per-step budgets), plus relay and codec fixes in the core. Installed users still run v0.1.1, which refuses more than 8 effective servers. The owner chose, on 2026-12-21 (UI), to ship these as v0.2.0 after h-first-list.

## Outcome

- One version number, 0.2.0, for both workspaces, the plugin, the Gateway identity vectors, the tag and `release.json`, with no other byte change in the bump.
- The two finished changes are closed and listed in the README.
- A v0.2.0 release that passes the same gates as v0.1.1 (reproducible attested build, release run on the release bytes, Host smoke) before the owner publishes it.

## Decisions

- Owner, 2026-12-21 (UI): follow-up change before v0.2.0, then v0.2.0 release preparation. A minor version because the registration cap is removed and the H list behavior changes.
- Proposal: reuse the v0.1.1 bump rules (archived p5-distribution plan task 14) unchanged except for the numbers.
- Proposal: every release step after the bump PR is a separate owner gate, in order.

## Scope

In: the version bump, closing server-scale and h-first-list, the stale release sentence in workspace §1, and the release gates. Out: any dependency, behavior or setting change; perf-effect-proof (still pinned to v0.1.1 by its own documents); a marketplace listing (only after performance and effect are proven).

## Acceptance

See [spec](spec.md) S4.

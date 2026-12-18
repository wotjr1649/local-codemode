# Intent: M4 Learn first contact
Status: draft

## Problem

The Learn leg ([gateway §13](../../specs/gateway.md#13-m4-first-change-microsoft-learn-read-only-connection)) was built and proved only against an in-memory fake. End-to-end TLS and the real server's 2026-07-28 answer are proved only by a configuration test and synthetic vectors (§13.10). Before the owner can authorize a first live contact, three gaps remain (code facts at base `5fc9f40`):

- The archived m4-learn-readonly plan set a first-contact limit of one `server/discover`, but the only production path sends `server/discover` and then `tools/list` inside the same Host `tools/list` request (downstream.rs:556-578, 580-684, 824-842).
- No reviewed code plays the Host against the built executable with a Learn settings file. Existing ignored tests (tests/relay_exe.rs) drive only synthetic downstreams.
- Seven Learn vectors omit `ttlMs` and `cacheScope`, which the 2026-07-28 `ListToolsResult` requires (through `CacheableResult`), so the synthetic proof is less faithful than its description says.

## Outcome

After approval and Build, and still without any real call: the seven vectors carry both fields with re-approved hashes, one reviewed fixed driver (an ignored test) exists, and the first contact has an exact, bounded procedure. The contact itself is metadata only (`server/discover`, then `tools/list`; never `microsoft_docs_search` or `microsoft_docs_fetch`). Its live run is a separate later owner authority.

## Affected users and systems

`crates/codemode-gateway` tests only: one new test file, seven vector files, seven hash lines in `tests/support/learn_fake.rs`. Documents: conformance L-13 wording. No product source, dependency, core, protocol, Worker, sandbox, root lock, Host setting or Worker image changes, so no regate. In the later live step the service sees the request time, transport metadata and this PC's source address.

## Constraints

- AGENTS.md boundaries and [gateway §13](../../specs/gateway.md#13-m4-first-change-microsoft-learn-read-only-connection) stay, in particular the archived rule L12: the production connector is built only from a verified `learn` settings snapshot, and no argument, environment variable or test helper selects it.
- Build and test are offline with fixed synthetic inputs. The only network use is the later live step.
- No Host setting is read or changed, no Host is launched with a Learn profile, and the repository's own `.local/config` is neither read nor written.

## Decisions

Owner (2026-12-18): draft a documents-only change for the first live contact of the Gateway with the Microsoft Learn MCP endpoint, metadata only, to be authorized as a separate step after these documents are approved; settle the execution path, the Host side, the settings path, the preconditions, the run limits, the evidence and the vector fidelity fix (items 1 to 7).

## Open owner decisions

Single-select questions are in the [plan](plan.md#open-owner-questions): Q1 (execution path, A or B) and Q2 (Native recheck when the Release core is missing). The [spec](spec.md) is written under the recommended answers.

## Acceptance criteria

- Every row of the [spec](spec.md) acceptance table passes with its own evidence; a row not run is NOT_RUN.
- The three Gateway commands exit 0, every `test result` line shows 0 failed, and the ignored count is the base count plus exactly one (the driver).
- `git diff` of `crates/codemode-gateway/src` against the base is empty (option B). Exactly seven vector hashes change; the other 41 vector files, including the README, are byte-unchanged.
- No live step has run: it is NOT_RUN until its own owner authority exists.

## Scope, exclusions, dependencies and permissions

In scope: items F1 to F8 of the [spec](spec.md).

Out of scope: any `microsoft_docs_search` or `microsoft_docs_fetch` call, G mode, audit residuals D4 to D7, dependency updates, any Host setting change, a retry or repeat run, the O/Native/G/H comparison trials, any new Gateway command or flag (unless the owner picks option A in Q1).

Needs separate owner authority: design approval; Build; the re-approved seven hashes before Build uses them; approval of the driver's SHA-256 after its review; the live run, which must name the exact messages; local commit; push. This change grants none of them.

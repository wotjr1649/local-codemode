# Plan: P4b session Streamable HTTP and longer call deadlines
Status: draft (owner decisions of 2026-12-19 applied)

## Goal

Land session Streamable HTTP for registered HTTP servers (an extension of the Gateway's own peer, no dependency) and the longer call deadlines with the core and Worker caps re-derived, as the [spec](spec.md) states. Two independent task groups, A (session, tasks 1–2) and B (deadlines and caps, tasks 3–4), so each can be reviewed alone; documents follow (task 5). Nothing here is approved until the owner answers P4b-1 to P4b-7 of the [intent](intent.md).

## Files and order

Gateway workspace unless named. Each task ends with that workspace's `cargo fmt`, `clippy` and a targeted `cargo test`; the full lists run at the end. Interfaces are proposals the build confirms.

1. **Session peer (S1–S4, P4b-1 to P4b-3).** `remote.rs`: legacy-era state per connection (era, negotiated revision, the session ID in the secret type), the legacy head variant, `admit` gains `initialize` (only after a legacy signal) and `notifications/initialized` under the S3 order rules, the 202 path and the start-completion signal for the notification POST, the made `-32601` line on a legacy signal only, refusal of the SDK's unconfirmed 10 s `initialize` as a failed start, the in-flight resume GET (S4: only after `Open`, each GET one of the 32 sends, a continuation check under the order gate, one tool-call record, `RAW_CAP` over the POST and all GETs, the bounded cursor and `retry` parsing), session ID read from the `initialize` reply only, the array-body and server-request violations. `downstream.rs`: HTTP links use `Auto` under the S1 start boundary, `Open` only after SDK startup and the start-completion signal, the accepted-revision set for HTTP, the negotiation refusals. `tests/support`: a fake session server (assigns, requires, expires, ignores; JSON or SSE with priming and `retry`; four revisions) behind the connector seam. New golden vectors under `tests/vectors/session/` (the resume GET bytes included) with the set check (hashes for the owner's approval). **Stop rule:** if the legacy fallback, the start boundary, the start-completion signal or the resume cannot be added without changing the guard's order gate, single-use decision or receipt rules ([§12.9](../../specs/gateway.md#129-ordering-writers-receipts-and-cancellation)), the resume's continuation check cannot be made within those rules, or the public SDK API cannot keep the S1 boundary, stop and report.
2. **Session loss and restart accounting (S5, P4b-4).** `guard.rs` and `downstream.rs`: the close reason for an HTTP 404 to a POST or a resume GET that carried a session ID (restartable; a 404 without a session ID is not one); the start counter counts the first start, ordinary restarts, failed starts and failed session restarts, and not a successful session restart; the `starts < 3` check is skipped for the one restart that follows a session loss, a failure there is counted and spends the exemption; no exemption after shutdown, a violation or a negotiation refusal; the unchanged 30 s bound and no-replay rule. Rows `a_session_loss_restarts_on_the_next_request`, `a_session_restart_is_not_a_counted_start`, `a_session_restart_at_the_cap_is_admitted`, `a_failed_session_restart_counts`.
3. **Gateway deadlines (S6, P4b-5).** `budget.rs` `DEADLINE` 40 s; `run.rs` `EXECUTION` 20 s and `BACKSTOP` 41 s and every derived figure (shutdown bound, test expectations); `tools.rs` and `downstream.rs`: the H `tools/list` start wait moves inside the deadline. Retarget the time asserts of `budgets.rs`, `run_code.rs`, `learn.rs` and the `#[cfg(test)]` modules that quote 5 s, 26 s or 31 s as the current rule (paused clock, as now).
4. **Core and Worker caps (S7, P4b-6; root workspace).** `codemode-sandbox` `policy.rs` run 20 s; `codemode-protocol` `lib.rs` `WORKER_HARD_STOP_MS` and `CANCEL_SELF_EXIT_MS` (and any cap that quotes them); `codemode-worker` `js.rs` engine time excluding only the shared native bridge wait (S7: not argument handling or result conversion; a run-total 4 s) and its unit tests; `codemode-cli` `conformance.rs` and `tests/native_conformance.rs` caps (the native test stays ignored); the constant tests of `main.rs` keep their inequalities with the new values. The root workspace's three commands run for this task. No change to the IPC or the relay frames; the core and Worker image bytes change (task 6).
5. **Documents (spec "Contracts changed").** gateway (§11.5 and the other sections listed), run-code, ipc-protocol §3 (with the profile revision note), native-gate, conformance, product (M4, §3, §4), both READMEs (lines 11 and 29, the limits text and a search for the 5 s and 26 s deadline values; the Native rows NOT_RUN); decisions and the D-17 phase note at closing; AGENTS.md only on the owner's request. This change folder moves to `docs/changes/archive/` at closing.
6. **Owner-gated C-09 regression gate, after the build and review and before merge (not part of the build commit).** The 10 C-09 regression cases (spec S7) run on the new bytes in the owner's test pane, under their own recorded owner authorization; this plan authorizes none. Until they are run and matched, verification complete, change closing and release are BLOCKED and each unrun case is NOT_RUN. The existing milestone `smoke` and release full-conformance requirements are unchanged. A live check against a session server the owner names is separate and optional. Both need the Native support conditions rechecked on this PC before any Native startup, the synthetic smoke Worker first, and the gates of [conformance](../../specs/conformance.md); a live check also needs the owner's authorization naming the server, the exact messages and the fixture root. The new conformance manifest and image hashes are made and reviewed in this step.

## Git

Base `b56b559` (main after PR #19). Design branch `design/p4b-session-http`; the build branch is `feat/p4b-session-http`, cut from main after the design is approved and merged. No separate worktree. No auto-stage or commit: the owner asks for each commit, push and pull request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- The owner's answers to P4b-1 to P4b-7 and the approved design; the spec is the build input.
- The build is offline. Both workspaces build with their own locks; `Cargo.toml` and `Cargo.lock` do not change. Golden-vector hashes of `session/` are approved by the owner before the build uses them.
- For the owner-gated step: the Native support conditions rechecked on this PC before any Native startup, the release bytes, the synthetic smoke Worker first, and the gates of [conformance](../../specs/conformance.md); for a live check, the owner's authorization naming the server, the exact messages and the fixture root.

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). Use pwsh 7.

```text
cargo fmt --all -- --check
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --locked --offline --workspace --no-fail-fast
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked --offline @gw --workspace --all-targets -- -D warnings
cargo test --locked --offline @gw --workspace --no-fail-fast
```

Expected: each exits 0; every `test result` line shows 0 failed; the ignored counts equal the base (Native conformance and the live driver stay ignored); the normal counts change by the tests the build report lists. Then the spec table's rows, and: `git diff --stat -- "*Cargo.toml" "*Cargo.lock"` empty; `rg -n "from_secs\(5\)" crates/codemode-gateway/src/budget.rs crates/codemode-gateway/src/run.rs` shows no deadline use; the Learn and relay vectors and their set hashes unchanged.

## CI

None: the repository has no workflow. The required checks are the commands above, run locally before review and again on the final tree.

## Risks

- **Fallback inside the guard (task 1).** The made `-32601` line and the second admitted request type touch the order gate, single-use decision and receipt rules. Limited by the stop rule, by keeping the made line fixed and never server text, and by running the existing guard and Learn suites unchanged against a modern-only fake before the session rows are added.
- **Era misdetection.** A server whose discover reply is not in the S1 legacy table is a failed start (restartable, at most 3) and is never initialized, and the SDK's 10 s fallback `initialize` is refused; a modern server answering after 10 s fails the start. Limited by the recognized-modern-code list and the legacy table in the spec; the build lists the codes it checked against the 2026-07-28 error table.
- **Session secret.** A session ID in a `Debug` derive, an error or a test message. Limited by the secret type and the canary rows.
- **Raised caps (task 4).** A Worker and a Host-supervised run may now live 20 s instead of 5 s, and the old Native results do not cover the new values. Limited by leaving every OS-enforced cap untouched, by the hard stop and Job termination staying as independent stops, and by the NOT_RUN rows and the BLOCKED completion until the C-09 gate is recorded; the README says so. The inequalities between the fixture caps are asserted by existing tests that the build must keep.
- **Engine-time accounting (task 4).** Excluding call waits must not let a script run unbounded: the wait is bounded by the run deadline and the 32-call cap, only the bridge wait is deducted, and tests show a loop and mixed waits-plus-work still cut at 4 s of own time.
- **Longer single slot.** A 40 s call holds the one active slot, so a waiting request gets `Busy` after 5 s more often. Recorded, not hidden.
- **Real servers.** Session behavior of real servers (idle expiry, SSE forms, header spelling) is only synthetic here; the first real use is the owner's.

## Dependencies

Design approval; the build, commit and push permissions; separately, the C-09 gate authorization and any live-check authorization. P4 (merged, `b56b559`) is the base. P5 (Host plugins, `setup`, the installer and release) depends on this change and records the Host timeout settings of P4b-5 (Codex `tool_timeout_sec`, for example 90 s).

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/p4b-session-http/verification.md`, progress in `.work/p4b-session-http.md`, raw output under `.local/`. Not opened or created by this draft.

## Decided

Owner (P4, 2026-12-18): P4-18, that session Streamable HTTP and the longer call deadline are one follow-up change, P4b, before the first P5 release, with OAuth, proxies, system roots and TLS 1.2 later.

Owner (2026-12-19): the in-flight SSE resume is in scope (P4b-3); 40 s direct and 20 s `run_code` stay with the two time origins and the P5 `tool_timeout_sec` (P4b-5); the Native C-09 regression gate before merge (P4b-7); no skip-discover start. The other parts of P4b-1 to P4b-7 are open proposals.

## Rejected alternatives

- rmcp's Streamable HTTP client transport (with or without reqwest): five or more new crates and the standalone GET listener, transparent re-initialization and replay that the closed request set and the no-replay rule exclude; its resume would also run outside the guard.
- Transparent re-initialization and retry after a 404: replays a call whose effect may be unknown.
- A deadline setting, per-server or global: a new settings member and an unbounded value; a fixed number tied to the Codex default is enough for the installed plugin.
- Raising only the engine time to 19 s with waits counted: leaves a CPU-bound loop 19 s instead of 4 s.
- Keeping `run_code` at 5 s while lengthening direct calls: leaves the main tool refusing any script that waits for one slow tool.
- Counting a session restart in the 3 starts: makes an idle-expiring server unavailable after three expiries.
- DELETE and `notifications/cancelled` for session links: more verbs in the closed set for tidiness; servers end idle sessions themselves.
- Supporting 2024-11-05 HTTP+SSE: deprecated, needs a GET stream and a second endpoint.
- A skip-discover start for modern servers that omit `server/discover`: the 2026-07-28 spec requires servers to implement it, so only non-conformant servers would gain.

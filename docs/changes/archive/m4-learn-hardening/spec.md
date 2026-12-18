# Spec: M4 Learn leg hardening
Status: draft

## Goal

Define the exact scope of the [intent](intent.md): items H1 to H8, nothing else. Sections are of [gateway](../../specs/gateway.md) §13 and the archived [m4-learn-readonly spec](../archive/m4-learn-readonly/spec.md) (L-rules); code lines are of base `8f9af85`.

## Rules

**H1 Empty SSE event (D1).** An SSE event whose data buffer is empty is not dispatched (WHATWG), whatever other fields it carries. A priming event (`id`, `retry`, empty `data:`) before the reply changes nothing. Code: `Sse::push`, remote.rs ~769.

**H2 Invalid JSON is a violation (D2, O1).** remote.rs parses each reply (JSON body or SSE event) before the CR/LF-to-space conversion, as `kind()` already does. A reply that does not parse (invalid UTF-8 included) is a violation: `outcome_unknown`, binding latched, nothing handed to the guard. SSE `data` lines are joined with LF, not a space, before the parse, so a split between tokens still passes and a split inside a string fails. `Kind::Unparsable` and `Done::Stop` are removed. **This amends** archived spec L4 ("It never re-encodes, reorders or validates the JSON; UTF-8 and JSON validity stay the guard's checks") through its binding successor, gateway §13.4; the archived file is a record and is not edited. In §13.4 the sentence "The peer never re-encodes, reorders or validates the JSON; UTF-8 and JSON validity stay the guard's checks, and a reply that is not valid JSON is handed over unchanged and ends the peer." becomes "The peer never re-encodes or reorders the JSON, but it parses each reply before that replacement: a reply that does not parse as JSON (invalid UTF-8 included) is a violation and nothing is handed to the guard. SSE `data` lines are joined with LF before the parse, and an event whose data buffer is empty is not dispatched." The guard's checks are unchanged. The CR/LF conversion stays and now only meets insignificant whitespace. Approved vector `sse/reply-over-several-data-lines.txt` splits between tokens and is unaffected.

**H3 Failed first discover (D3, documents only).** A failed first `server/discover` (connect, TLS, timeout or any failure) ends the start and latches the binding for the process, as the v2 rule "a failed start is never retried" does. Gateway §13.7 and conformance L-06 state this exception to "a plain connect or timeout failure ends only its request". The code stays. In §13.7 Outcomes, after "a later request opens a new connection under a new decision." add: " The exception is the start: a failed first `server/discover` (connect, TLS, timeout or any other failure) ends the start and latches the binding for the process, since no start is retried (§12.7)." In L-06 Expected, "a later call on a new connection" becomes "a later call on a new connection (not after a failed first `server/discover`, which latches the binding: gateway §13.7)". L-04 is not edited.

**H4 TLS configuration test.** The test asserts the `ClientConfig` fields directly: early data off, SNI on, no ALPN, resumption disabled (compared through its Debug form), no key log, no client authentication.
One shared `root_store()` builds the roots; `tls_config()` and the test both use it, and the count and digest are taken over that store, not over `webpki_roots::TLS_SERVER_ROOTS`.

**H5 Flaky test.** `run::relay_order::controls_b4_pipes_relay_held_flush_observation_stop_refusal_and_restoration` reads the flush tally once after waiting for `Fate::Parked`, which is already true while the adapter's real flush is pending; `Tally.held` rises a blocking-pool round trip later (root cause in the [plan](plan.md#evidence-links)). One `pipe_wait` for `held >= 1` (same 10 s bound and message style) is added in the `HeldFlush` arm of `pipe_relay_cell_with`, after the `Fate::Parked` wait and before the tally is read. Nothing else changes: no knob or field, no edit to `Counting`, `Tally`, `Taking`, the shared part of `pipe_relay_cell_with` or the assertion. None of the five held selectors (`#[ignore]`) is edited; the one that shares the cell runs `Pressure::ReaderClosed` and never enters the arm.

**H6 Dead test code.** Removed: `Step::DialAfter`, `Fake::wait_requests` and `assert_closed_set` with its one call (about 40 lines), then `#![allow(dead_code)]` in learn_fake.rs unless clippy shows another unused item (then the allow stays and the item is named in the report). No other test changes.

**H7 Documents.**
- `LINE_CAP` is defined once, in gateway §13.4 ("the guard's line cap, 1 MiB + 4 KiB"); conformance L-07 refers to it.
- O2: the cancel-line arm is defense in depth, unreachable in production because the flight retirement (`lost`) fires first on the same condition, and is covered by its unit test only. Fix the comments in learn.rs ~1346 and ~1399, and in §13.7 replace "At integration level each route alone is enough, so a test cannot tell them apart; the cancel-line arm is isolated by a unit test of `remote.rs`." with "In production the retirement is polled first and fires on the same condition, so the cancel-line arm is defense in depth that only a unit test of `remote.rs` reaches." Conformance L-08 already says so and is unchanged.
- README.md and README.ko.md in one change: index rows for current stage (M4 first change), decisions (D-1–D-16), the gateway row (§13) and the conformance row (Learn matrix §9); "dedicated settings file" becomes the trusted settings file with a v2 `learn` entry; Learn grants are invalid only in G profile lists.
- workspace.md: "no tool is installed" becomes "the build environment does not provide".
- O16: the time-bound status ("none of it has been exercised", "has never contacted the origin", "never contacted so far", gateway §12.10/§13 and workspace §2) becomes "no live step is authorized by this section".
- `tests/vectors/learn/README.md`: status line (the vectors are approved) and the approved list's place (`tests/support/learn_fake.rs`, not `tests/learn.rs`). The file is one of the 48 hashed vectors: **its approved SHA-256 changes, and the owner re-approves the new hash before Build puts it in `APPROVED`.** No other vector changes.

**H8 Checks and record.** C-23 on the core lock and on the Gateway lock with a freshly fetched advisory database, then the D-15 evidence check on the core lock with that database. Network: the database fetch and cargo-deny's `cargo fetch` of each lock (crates.io); the D-15 check runs with `--frozen` and uses none. The 2026-07-28 transport page (Streamable HTTP and cancellation, read 2026-12-18, after the vectors were approved) matches the code:
`Accept` with both types, `MCP-Protocol-Version`, `Mcp-Method` on every request, `Mcp-Name` on `tools/call` only, 400 for an unsupported version, cancellation by closing the response stream, no `notifications/cancelled` POST. So the L4 "mandatory set differs" clause does not apply.
Not stated on the page: `Content-Type` as a MUST, `User-Agent`, `Origin`, the JSON-RPC code of the 400 body (schema page not read); none contradicts the code. Recorded in the ignored verification summary.

## Acceptance criteria and assertions

| Item | Check | Expected | Must not |
|---|---|---|---|
| H1 | new remote.rs unit case: priming event then reply | reply delivered, binding open; fails first on the old code | an empty line handed over; binding latched |
| H2 | two unit cases: raw LF in a string, in a JSON body and in an SSE event split inside a string | violation, `outcome_unknown`, latched, guard saw no line; failing first | a repaired reply delivered |
| H3 | read the edited §13.7 and L-06 | exception stated; code diff has no change for it | a code change |
| H4 | the configuration test; once, `enable_early_data` set true in `tls_config()` locally, the test run, then restored | each field asserted; digest over `root_store()`; the flipped run fails; `PINNED_ROOTS` and `PINNED_ROOT_HASH` unchanged | hash of `TLS_SERVER_ROOTS` directly; the flip left in the diff |
| H5 | the test alone x30, `run::relay_order` x10, whole lib x5 default threads and x5 with `--test-threads=1` | 0 failures in every set (not failing-first: no deterministic trigger without the rejected knob; the base failures are the before-state) | any edit outside the `HeldFlush` arm; a held selector or shared fixture changed |
| H6 | grep: no `DialAfter`, `wait_requests`, `assert_closed_set`; clippy | gone; clippy clean | a new `allow`; another test changed |
| H7 | diff review and link check; README hash shown to the owner | each edit present; README.md and README.ko.md changed together; only the README hash differs | a code identifier added to a contract; personal or machine data |
| H8 | the two C-23 commands and the D-15 check, exit codes; the page record | exit 0 all three; the RUSTSEC-2026-0543 `chrono` entry quoted; record present | a warning silently accepted |
| Regression | the three Gateway commands | exit 0, 0 failed, ignored count equal to base | root lock, core inputs or other vector hashes changed |

## Contracts changed

Minimal edits only: [gateway](../../specs/gateway.md) §12.10 and §13 (§13.4, §13.7 and the time-bound status), [conformance](../../specs/conformance.md) L-06, L-07, [workspace](../../specs/workspace.md) §2 wording, README.md and README.ko.md.
No change to product, decisions, native-gate, ipc-protocol, run-code, regate or AGENTS.md.

## Preservation

Core, protocol, Worker, sandbox, images, the root workspace and lock, the Gateway lock (no dependency change), the budgets, the closed request set, the request vectors and every vector except the README, the ignored tests (count unchanged).

# Intent: Gateway run loop maintenance
Status: draft

## Problem

Four small defects in the implemented Gateway (`crates/codemode-gateway`), found in audit:

1. **Live-lock.** The run loop arms its preparation-deadline branch with `started.is_none() && !out.decided()`. A
   rejection result classified before `started` sets `halt` to Terminal but never `decided` (`decide_held` returns
   early on Terminal). After `t0 + PREPARATION` the biased `select!` keeps choosing the elapsed deadline branch and
   starves `from_core.recv()` until `BACKSTOP`; the Host gets `CleanupFailed` instead of the received result.
2. **Uncounted panic.** A run-task panic returns `VerificationFailed` from `server.rs` without the R11 result counter.
3. **Misclassified stop.** A stop during core start is returned and counted as `VerificationFailed` although the Host
   stopped the run; the neighbouring stop paths return `Cancelled`.
4. **Hold only on paper.** The five B-4 held selectors are held by [conformance §8.3.1](../../specs/conformance.md)
   prose, so the full Gateway test command, which the AGENTS.md commands require, cannot run without breaking the hold.

## Outcome

Items 1 to 3 behave as the surrounding code already intends and are covered by one regression test each. Item 4: the
five selectors carry an `#[ignore]` marker and §8.3.1 says so, so the rest of the Gateway suite and the AGENTS.md
Gateway commands run again with the five still held.

## Affected users and systems

`crates/codemode-gateway/src/run.rs` and `server.rs` (product code, three small fixes, plus tests) and
conformance §8.3.1. Host-visible effect: a Terminal rejection after the preparation time is returned, not
`CleanupFailed`; a stop during start is `Cancelled` and counted as such; a run-task panic is counted.

## Constraints

- Smallest diff: no refactor, no new type, helper, option, dependency or tool.
- No change to the core, protocol, Worker, sandbox or any isolation, so no regate and no root workspace command.
- The hold changes only in form (a marker); no held selector is edited, removed, filtered or released.

## Decisions

Owner: one lightweight change; exactly these four items; the owner approves this design before any code.

## Open questions

None.

## Acceptance criteria

- Each of items 1 to 3 has a test that fails on the old code and passes on the new.
- Exactly the five held selectors, and no other test, gain the marker; the Gateway ignored count rises from 9 to 14.
- The three AGENTS.md Gateway commands exit 0.
- A diff review finds changes only in the four sites of the [spec](spec.md), their tests and §8.3.1.

## Scope, exclusions, dependencies and permissions

Out of scope: `Sink.call_states` (separate owner decision), `sanitize` hardening (M4 input), any core, protocol or
Worker change, refactors, other audit items, hold release, and a panic of a run whose request was already cancelled
(`server.rs` `let _ = task.await;`), which stays uncounted; a separate item. No Native run, real MCP connection or publication. Depends
only on the current Gateway code (base `bacf4a7`). Build, commit and push each need a separate owner request.

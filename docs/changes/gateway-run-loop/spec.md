# Spec: Gateway run loop maintenance
Status: draft

## Goal

Make the four fixes of the [intent](intent.md) and nothing else. Line references are to base `bacf4a7`.

## Rules

- **G1 Deadline arm.** In `run.rs`, the run loop's `prepare` is `(started.is_none() && !out.decided() && !out.halted())`
  (`run.rs:2357`). A halted run no longer arms the preparation deadline, so `from_core.recv()` is polled and the
  classified result is returned. A Stop or Violation halt already sets `decided`, so only the Terminal case changes.
  The pre-run `hello` select and the backstop are unchanged.
- **G2 Panic count.** In `server.rs` (`server.rs:610`), the `Some(Err(_))` arm builds its `VerificationFailed` result
  as today and also calls `self.count(Some(code))`, as the two refusals above it do.
- **G3 Stop during start.** In `run.rs` (about line 2280), `StartError::Failed` returns `Code::Cancelled` when the Host
  stopped the run, that is `ctl.stop` is set or the guard's first accepted end cause is `EndCause::User` or
  `EndCause::Session` (the causes `RunCtl::stop` itself maps, `run.rs:333-337`), and `Code::VerificationFailed`
  otherwise. `start_checked` has already terminated any core it created, so nothing else changes. `StartError::Job`
  is unchanged. The existing `send_order` test in `crates/codemode-gateway/tests/authorization.rs` (case `BeforeStart`,
  the stop recorded before the start) asserted `VerificationFailed`; its expectation changes to `Cancelled` for all four
  rows (policy v1 and v2, both Host revisions), consistent with [gateway §11.10](../../specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)
  (user stop: `cancelled`). Its zero-core-start and empty-adapter checks stay, and the failure message text may be
  adjusted to match. No other assertion of that file changes. Earlier `send_order` results do not carry over to the four BeforeStart rows.
- **G4 Mechanical hold.** Add `#[ignore = "held under B-4 (conformance 8.3.1)"]` to exactly these selectors in
  `run.rs`: `controls_b4_pipes_v2_synth_delayed_read`, `controls_b4_pipes_v2_synth_reader_closed`,
  `controls_b4_pipes_synth_reader_closed_before_the_line_is_read`,
  `controls_b4_pipes_relay_reader_closed_at_pending_flush` and
  `controls_b4_pipes_host_output_reader_closed_at_pending_flush`. Nothing else in the holds changes.

## Acceptance criteria and assertions

| Criterion | Test (new, in the file of its site) | Input | Expected | Must not |
|---|---|---|---|---|
| G1 | `run.rs` test, `start_paused`, existing fake-core harness (`probe_launch_over`) | hello, full run handoff, no `started`; the core's rejection `result` is written to the core's stdout and, with no yield in between, the test calls `tokio::time::advance` past `t0 + PREPARATION`, so the reader classifies it Terminal before the loop's next poll; the test then advances past `t0 + BACKSTOP` itself before awaiting the task | the core's result is returned | `CleanupFailed`; a pass on the old code (the window was missed: redesign the arrangement, never count it); a hang (every bound is an explicit `advance`, never a tether timeout) |
| G2 | `server.rs` test on the existing session harness (`run(..)` as at `server.rs:1384-1397`) with `CoreLaunch::PanicsBeforeStart` in place of `CoreLaunch::unavailable()`; if that harness cannot reach the core start, the `run.rs` session harness (`run.rs:10240-10270`: `Gateway::with_core` over `HostGuard::for_policy`, `serve`, `run_code` by `host.start_call`) with `CoreLaunch::PanicsBeforeStart`, which goes through the same `server.rs` handler arm | one `run_code` tools/call whose task panics; the returned record is read | a `VerificationFailed` result, the record's `VerificationFailed` count exactly 1 and no other code counted for it | an uncounted result |
| G3 | `run.rs` test through `Gateway::launch_run` (the `served_over` setup) | (a) the run's `RunCtl` stopped with `ctl.stop(Stop::User)` before its task is first polled, so `valid()` refuses the first `boundary.enter`; (b) a `CoreLaunch::Pipes` whose open closure calls `ctl.owner.get().unwrap().stop(EndCause::User)` (no order lock), so the guard has accepted the end but `ctl.stop` is unset and the second `boundary.enter` refuses | `Cancelled` returned; the sink's `Cancelled` count 1 and `VerificationFailed` count 0 | `VerificationFailed` |
| G4 | the Gateway test run | the three commands of the [plan](plan.md) | the five selectors listed as ignored; ignored count 14; zero failures | any other new ignore, or a held selector run |

Each of G1 to G3 must be seen failing on the old code first, on its assertion (G4 has no such test).

## Contracts changed

[conformance §8.3.1](../../specs/conformance.md), minimal edits only, after Build is approved:

- **Held suites.** The five held selectors (`controls_b4_pipes_v2_synth_delayed_read`,
  `controls_b4_pipes_v2_synth_reader_closed`, `controls_b4_pipes_synth_reader_closed_before_the_line_is_read`,
  `controls_b4_pipes_relay_reader_closed_at_pending_flush`, `controls_b4_pipes_host_output_reader_closed_at_pending_flush`)
  carry `#[ignore = "held under B-4 (conformance 8.3.1)"]`. The rest of the Gateway suite, including the Gateway
  commands of AGENTS.md, may run with them ignored; such a run gives no evidence, pass credit or full-regression
  result for them. Any invocation that would run one of them (`--ignored`, `--include-ignored`, or a lifted marker)
  stays held until a separate ordering-only review and authority clear it. A held test is never removed or edited
  beyond the marker, and the marker is never removed or bypassed without that authority.
- **Holds** paragraph: replace "the full Gateway suite and the full-regression criterion stay held under B-4" with
  "and the full-regression criterion stay held under B-4; the full-regression criterion needs the five to run and is
  not met by a Gateway run that ignores them".

No other paragraph, selector table or `docs/specs` file changes; AGENTS.md is unchanged.

## Preservation

Every other hold, test, assertion and the Native conformance tests (still ignored, never run here). No pressure, retry
or pass credit.

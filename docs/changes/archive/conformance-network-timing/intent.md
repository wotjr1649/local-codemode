# Intent: Keep network controls outside Worker preparation
Status: draft

## Problem

The [P5 release check](../archive/p5-distribution/spec.md#part-b-release-conformance-host-smoke-and-publication) at [c858543](https://github.com/wotjr1649/local-codemode/tree/c858543a9bd88f368a02105cf86b57410a24bda1) stopped in C-09 `network-loopback`. The CLI prepared the sandbox, set up the Host receivers and controls, then tried to start the Worker. The controls consumed part of the Worker's preparation budget. The Ready checks succeeded individually, but the deadline expired before Start. The case was `mismatched`. No Worker network attempt ran.

Earlier runs reached the receivers' controls but left a different question open. Three local TCP attempts failed without a Winsock error number. The fixture reports only `allowed` and `os_error`. It loses the Rust error kind, the duration of the connect call and, for loopback, whether the failure was in connect or the subsequent write. A [Rust timeout](https://github.com/rust-lang/rust/blob/1.100.1/library/std/src/sys/net/connection/socket/windows.rs#L149-L196) can have no OS number. That observation alone cannot identify the enforcing filter.

## Outcome

One fixed set of Host controls precedes a freshly checked, fully timed Worker launch. An early stop leaves an account of the controls and their cleanup. A completed TCP attempt explains its result without exposing addresses or free-form errors. A real Worker preparation overrun still prevents Start.

## Affected users and systems

Release operators, the CLI conformance harness, the Worker's compiled network fixture and the [conformance contract](../../specs/conformance.md). Both shipped images change if implemented. The Gateway, registration, production execution policy and system settings stay unchanged.

## Constraints

Preserve [Native gates](../../specs/native-gate.md), all current limits, the one-Worker rule, the fixed controls, the existing trust checks and [S12](../archive/p5-distribution/spec.md#part-b-release-conformance-host-smoke-and-publication). Neither a timeout nor zero accepts proves TCP denial. Retain the earlier evidence and the failed candidate's result.

## Decisions

- The owner requested a separate design for control preparation, cleanup, TCP diagnostics and regression tests. Keep the 10 s Worker preparation deadline and the 10013 denial rule.
- Proposed: retain the current pre-control checks and perform the normal timed probe and prepare afresh after the controls. This keeps the existing safety checks before any control side effects and avoids giving the product a way to reset a deadline.
- Proposed: measure inside the fixed fixture. Host polling alone can miss a short-lived socket and cannot recover the Rust error kind.

## Open questions

None for drafting. Implementation, any new Native observation and release actions require separate decisions.

## Acceptance criteria

1. A slow control does not consume the Worker's preparation time. An overrun in actual Worker preparation still refuses before Start.
2. No receiver or service control starts before its existing prerequisites. Every created setup is finalized once on normal and early returns. No stale or failed preparation can launch a Worker.
3. The four TCP results distinguish connect, write, timeout and absent observations while preserving current verdicts and limits.
4. Other cases and product paths keep their behavior. Tests cover both the positive and failure paths in the [spec](spec.md).

## Scope, exclusions, dependencies and permissions

This change is confined to the existing C-09 case and its evidence. It adds no test target, capability, dependency, service configuration, network request or retry. Changing a verdict, proving the Windows filter, resolving intermittent launcher stalls, changing P5, retiring a draft and choosing a new release version are outside this design. Drafting gives no execution, commit, push, PR or publication authority.

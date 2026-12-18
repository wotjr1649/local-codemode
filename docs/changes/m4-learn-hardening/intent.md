# Intent: M4 Learn leg hardening
Status: draft

## Problem

An independent static audit of the Learn leg under review in PR #11 (base `8f9af85`) found two defects that matter before the first live
contact, one contract drift, and test and document debt. Nothing was built or contacted for the audit.

- D1: an SSE event whose data buffer is empty (a priming event such as `id`, `retry`, empty `data:`, which rmcp's own server emits) is dispatched,
  ends the peer and latches the binding, so a first live discover could fail.
- D2: a reply that is not valid JSON (a raw LF inside a string) is repaired by the CR/LF-to-space step and delivered as a result.
- D3: a failed first `server/discover` latches the binding for the process, but gateway §13.7 and conformance L-06 say a connect or timeout failure ends only its request.
- The TLS test hashes a root set it does not use, one flaky unit test waits for the wrong fact, some test code is dead, and several documents are stale.

## Outcome

A small change on top of #11, still without any real call: D1 and D2 fixed with unit tests, D3 documented as the real behavior, the TLS
configuration test strengthened, the flaky test deterministic, about 40 lines of dead test code deleted, the documents corrected, and C-23 run on both locks.
Evidence is the three Gateway commands and the checks of the [spec](spec.md) acceptance table.

## Affected users and systems

`crates/codemode-gateway` only: `src/remote.rs`, `src/run.rs` (test module), `tests/learn.rs`, `tests/support/learn_fake.rs`, `tests/vectors/learn/README.md`; the docs listed in the [spec](spec.md).
No core, protocol, Worker, sandbox, root lock, Host setting or dependency change, so no regate and no new package.

## Constraints

- AGENTS.md boundaries and the archived [m4-learn-readonly](../archive/m4-learn-readonly/spec.md) rules stay, except archived rule L4, which spec rule H2 amends through gateway §13.4 (the archived file is not edited).
- Fixed synthetic inputs and the in-memory fake only. The only network use is C-23: the advisory database fetch and cargo-deny's own `cargo fetch` of each lock, which can contact crates.io. No live call.
- Cargo offline for build and test; the command process sets `CARGO_NET_OFFLINE=true` and `RUSTUP_AUTO_INSTALL=0`.

## Decisions

Owner (2026-12-18): "a small change on top of #11: fix D1 and D2 with tests, correct the D3 docs, strengthen the TLS configuration test, add the one wait to
the flaky test, delete about 40 lines of dead test code, fix the docs, run C-23 on both locks (advisory DB download); design approval, Build, review, local commit;
one vector README hash re-approved."

## Acceptance criteria

- Each row of the [spec](spec.md) acceptance table passes with its own evidence; a row not run is NOT_RUN.
- The three Gateway commands exit 0 with 0 failed and the ignored count equal to the base count.
- C-23 exits 0 on both locks. Vectors other than `tests/vectors/learn/README.md` are byte-unchanged.

## Scope, exclusions, dependencies and permissions

In scope: items H1 to H8 of the [spec](spec.md).

Out of scope: D4, D5, D6, D7, audit items O6 to O15, the audit's test-tightening items (the two `yield_now` absence checks, learn.rs ~438, ~635, ~1664-1670), the resolver-thread residual, revocation, classical-only key exchange, an end-to-end TLS test, any live call.
Root workspace commands are not required: root crates, root lock and core inputs are unchanged, shown by the unchanged-input comparison.

Needs separate owner authority: design approval; Build; the re-approved README hash before Build uses it; the network use of C-23 (advisory database fetch and cargo-deny's `cargo fetch` against crates.io); a local commit.
Push and the live connection are not granted.

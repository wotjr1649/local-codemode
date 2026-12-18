# Plan: M4 Microsoft Learn read-only connection
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for review and, after separate approvals, build and synthetically verify the Learn leg. Scope of this
draft ends at documents; approval grants no dependency fetch, Build, commit, push or live call.

## Files and order

1. These three drafts; check links, language and privacy; independent review; owner answers Q1 and Q4 and approves the design.
2. Dependency review (static, no build): lock resolution and source download only after approval, then the review of L10 against the exact package list. The owner approves the list before the first build; the record stays in ignored evidence.
3. On Build authority, each step with its failing test first:
   1. `settings.rs`, `broker.rs`: `learn` entry, four grants, server-aware `Grant::call`, G-profile rule (L1, L2).
   2. `tools.rs`: compiled Learn descriptors, presence and object-root check, latched invalidation (L3).
   3. `remote.rs` (new) and `downstream.rs`: `Launch` gains a remote variant and a connector seam behind the same guard; `Downstream::start` skips the Job and child slots for it; Discover-only lifecycle, one discover, explicit `ProtocolError` mapping; send-start report into the receipt; a cancel line consumed as the abort (L4 to L7). Small guard hooks only where the receipt needs the transport's report.
   4. `tests/support` fake server, `tests/vectors/learn/` vectors (hashes owner-approved before use), `tests/learn.rs`, `broker::tests::n10_learn_grants` (L12).
   5. Contract edits of the spec's *Contracts changed* list, after the code is accepted.
4. Independent review of the whole diff before any commit.

Files: `crates/codemode-gateway/{Cargo.toml, Cargo.lock, src/{settings,broker,tools,downstream,guard,lib}.rs, src/remote.rs, tests/learn.rs, tests/support/*, tests/vectors/learn/*}` and the docs of *Contracts changed*. No file of the core crates, `codemode-gateway/synth` or the root workspace.

## Git

Base `3595ee8`; design branch `design/m4-learn-readonly` (documents only, nothing staged). The Build branch is created from the approved design commit and named by the owner. Commit and push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Fixed synthetic inputs only; the fake runs on in-memory streams through the connector seam, binds no socket, and the tests make no external call. `CARGO_NET_OFFLINE=true` is set in the command process after the approved fetch; a fetch is a separate owner-approved step.
- Before Build confirm the tool prerequisites of the approved TLS packages are present; nothing is installed.
- No `learn` settings file at the trusted path and no Host launched with a Learn profile until the live authority exists (spec L12). No real endpoint, account, Host setting change or Native run. Live access needs its own owner authority, and Native support conditions are rechecked then.

## Commands and expected assertions

Gateway commands of [AGENTS.md](../../../AGENTS.md), each through `tether --timeout SEC -- <cmd>` at about twice the expected time (a run over 10 minutes goes to the host background with `--log`); `RUSTUP_AUTO_INSTALL=0` and `GIT_OPTIONAL_LOCKS=0` set in the command process only.

- `cargo fmt ... --check`, `cargo clippy --locked @gw --workspace --all-targets -- -D warnings`, `cargo test --locked @gw --workspace --no-fail-fast`: each exits 0; every `test result` line shows 0 failed; the ignored count equals the base count; every new test listed and passed.
- Each acceptance row of the spec by `--test learn -- <selector> --exact` (and `--lib -- broker::tests::n10_learn_grants`): exactly one test selected, passed, none ignored; failing-first follows the spec's rule (rows whose positive behavior is new fail on their assertion on the step's code before its implementation, not by timeout or compile error; absence rows carry their positive counterpart).
- Lock check: the package set equals the owner-approved record; no registry source other than crates.io; rmcp resolved features equal `server` and `transport-child-process`; rustls and tokio-rustls resolve to the L10 features only; no file under `tests/` names the production launch variant.
- Regression: both locks, core inputs and golden vector hashes compare unchanged against the base (the root workspace commands are not required; no core crate changes).
- Doc check: links, English, no personal or machine data.

## CI

None configured.

## Risks

- A hand-written HTTP/1.1 parser is new security-relevant code: kept to one response shape, no features beyond the closed set, fuzzing not used (still out of scope); independent review and the bounds row cover it.
- Cumulative accounting and the receipt now depend on a transport report rather than a pipe poll: a missed report would over-state `dispatched` (safe direction) and the row for `not_dispatched` would fail.
- The undocumented 2026-07-28 HTTP details (exact required headers, cancel on HTTP, `Mcp-Name` rules, error bodies) are unverified here; the vectors fix them, so a surprise stops the change before any live call.
- TLS is checked by configuration test and review, not end to end; a certificate, SNI or trust-anchor error would first show live. Live is therefore a separate authority with a first-contact limit of one discover.
- The blocking resolver thread can outlive a request.
- Undo: revert the Build diff and the lock; nothing outside the Gateway workspace changes. No irreversible effect exists before the live step; a live request cannot be recalled and the service sees its time, query text, transport metadata and source address.

## Dependencies

Owner decisions: Q1 and Q4, design approval, dependency review result, Build, commit and push, and later the live authority. The M3 acceptance ([gateway §12](../../specs/gateway.md#12-m3-exact-synthetic-authorization-contract)) is the entry condition and is met.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): a redacted summary and hashes in `artifacts/m4-learn-readonly/verification.md`, progress in `.work/m4-learn-readonly.md`, raw material in `.local/`. Not opened or created by this draft.

## Decided

Owner (2026-12-18): M4 design draft for Microsoft Learn MCP, read-only, 2026-07-28, search and fetch only, sample search refused, synthetic verification first, live NO-GO. Owner (2026-12-16): the four exact argument objects, anonymous connection only, subscription allowance only.

Proposed from the independent audit, folded into the spec and approved with the design (the owner decides only Q1 and Q4):
- Settings v2 additive (an M3 binary refuses a `learn` file, so no downgrade risk); compiled origin (needs the gateway §2 wording edit); one downstream per file.
- Gateway-owned HTTP/1.1 client over `rustls` (`ring`, `std`), `tokio-rustls` (`ring`) and `webpki-roots`, TLS 1.3 only, exact-pinned, default features off; bundled roots.
- Upstream schema: tool present and object-rooted, `x-mcp-header` is a mismatch; Gateway publishes only compiled descriptors.
- Gateway adds no key to results; provenance is the released tuple plus source identity in the content.
- Duplicate Host registration (D-14 item 5): owner attestation in the live evidence, no Host settings read.
- `doctor` never connects; the negotiated era is recorded in ignored live evidence.
- Closed header list of L4, no `User-Agent`; the vectors pin the full request bytes.

## Rejected alternatives

- rmcp `transport-streamable-http-client` with its reqwest client: compiles SDK retry, reinit and redirect code and 16 MiB defaults; configuration alone would not prove no replay.
- Custom `StreamableHttpClient` inside rmcp's HTTP worker: still compiles the session recovery worker; the guard's accounting and receipts would be bypassed.
- Accepting 2025-11-25 as a fallback: larger closed set and session logic (Q1).
- A settings-supplied origin: lets a file name any host.
- New G fixtures now: changes the core and needs a regate (Q4).
- WinHTTP via the pinned `windows` crate: a new `unsafe` FFI module beyond the two workspace §2 exceptions, and OS defaults (auto-proxy and WPAD, default-credential autologon, cookies, redirects, CryptoAPI AIA and CRL fetching) to disable and prove one by one.
- The OS certificate store: Windows chain building can fetch AIA and CRL data, contradicting L9.
- `httparse` for the status line and headers: optional and not taken; framing for Content-Length, chunked and SSE stays hand-written either way, so the extra reviewed crate is not worth it.
- Per-request pooling and keep-alive: hidden resend and cross-request state.

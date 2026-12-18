# Plan: M3 server registration and authorization
Status: draft

## Goal

Produce the [M3 authorization design](spec.md) and an independently reviewable path to [N-10](../../specs/gateway.md#n-10).
The current authorization covers design and review only. The future Build sequence below is a proposal.
This document contains no test outcome or permission to start a product.

## Files and order

### Now, design and review

1. Keep the M2 candidate intact. Reconcile the earlier kernel series, exit events, exceptions and dependency
   decision with the available upstream evidence. Keep their open conditions and owners in private evidence.
2. Write only `intent.md`, `spec.md` and `plan.md` here. Check the example, references, public scope and mapping
   of every criterion. Review the actual code and both specification generations. Audit the exact proposal
   in a fresh context. Correct findings before requesting approval.
3. Submit the exact intent and design digests to the owner after the independent READY verdict. On approval
   record them in a separate `approval.json` through devflow. Check each commit with the owner. Even after
   build readiness, stop before implementation until the owner requests it.

### Future Build, only under separate authority

Paths in this list are relative to `crates/codemode-gateway/` unless they begin with `docs/` or `README`.
Implement against pinned inputs with regression controls first. Reuse the following existing components.

1. **Trust review and fixtures (AC-1, AC-6).** Record exact feature resolution, ownership assumptions,
   catalog and test fixture inventory before compiling anything new. Review the common settings proof, v2 image
   proof, launch assumptions and small synthetic peers. Independently review each new or changed test input and its expected
   observations before execution. Retain all v1 golden files. New golden vectors, if needed, go under
   `tests/vectors/` with the existing per-file review and hash rules. Never read an unapproved vector in a test.
2. **Settings and startup (AC-1).** In `src/settings.rs`, `src/root.rs`, `src/start.rs`, `src/main.rs`,
   `src/doctor.rs` and `src/server.rs` reuse the strict visitor, root layout, exact profile selection and hint
   checks. Prove the same opened settings object before a bounded read and again before interpreting the
   selector. Apply this to both versions. Add v2 and the immutable snapshot. Check refusal before any
   child or message. Preserve the existing client identity and mode controls.
3. **Intersection (AC-2, AC-4).** In `src/broker.rs` define closed operations and a single decision on immutable
   session and trusted operation data. Separate v1 compatibility from the v2 tuple intersection. Bind
   principal and registration once. Keep mock-only identities inside unit-test modules. Test each factor,
   empty results, mismatched principal and audience, disjoint values, and the independent local run grant.
4. **Route and presentation (AC-2–AC-4).** In `src/tools.rs`, `src/run.rs`, `src/result.rs` and `src/ts.rs`
   use the same projection for G search and definition, H direct and list, the core announcement and
   reserved relay discovery. Retain the strict relay decoder and the independent core check. Use only
   scripted peers and the existing fake core for the tests. Verify counts at both sides of the boundary.
5. **Launch and send (AC-3–AC-5).** In `src/server.rs`, `src/spawn.rs`, `src/run.rs`, `src/downstream.rs`
   and `src/guard.rs` order stop publication, suspended create, resume and the relay writer's first
   irrevocable handoff under R6. Bind synth attempts, receipts and publication to the same operation
   on both routes. Inspect the pinned Windows adapter. Check lock order, flush progress, blocked pipe
   shutdown, writer ownership and retirement under the existing bounds. Preserve the Job, bounded pipes,
   handshake, pending cancels, deadlines and independent core decision. Use `settings::strict_json` on
   original v2 messages before a map or the SDK discards ambiguity. Reuse `src/budget.rs` limits and the
   test clock. No change to the synth binary, external wire formats, launcher, Worker or core.
6. **Contracts and release decision (AC-6).** Add the approved behavior to `docs/specs/gateway.md`, the
   evidence matrix to `docs/specs/conformance.md` and the separately reviewed feature boundary, if any,
   to `docs/specs/workspace.md`. Keep `README.md` and `README.ko.md` aligned. Compare both locks, settings,
   fixtures, binaries and earlier row. Record the current N-10 ledger and obtain independent final review.
   Do not merge, enable any integration or enter M4 on these checks alone.

## Git

The M2 starting point is `7a0271263ded2059f970f6214860585aa87071bb` on `maint/m2-resource-checks`.
Use the current checkout on `design/m3-authorization` based on the operations-only child
`667d50d06890ceaea243c6297b7ffd3fc253cd62` on `maint/operations-clarity`. Compare that base against
the M2 starting point before the design commits. Only `docs/specs/product.md` and
`docs/specs/workspace.md` are in the separate explanatory change. No code changes are part of this step.

Keep the three drafts together and the approval record alone. Each proposed commit needs owner authorization.
No staging of other work, previous approvals, local evidence or settings. No push, PR, merge, release or archive.
Before future implementation, recheck the exact reviewed content and current tree, then work on a dedicated
non-default branch under the same rules.

## Inputs and conditions

- Follow [workspace §2](../../specs/workspace.md#2-cargo-and-package-boundaries). Keep both workspaces and
  dependency resolution separate. Keep the existing Rust toolchain, rmcp and SDK pins. No novel dependency
  or trust exception is approved by this plan. Reconcile inputs before running any changed code.
- The common settings and v2 image checks may need new features on the pinned Windows crate. Existing allowances
  are narrow. Before a new feature is enabled, review its source, safety, handles, cancellation, package and
  feature diffs, apply the existing dependency approval rule, and obtain a separate owner decision. A possible
  extension is `Win32_Storage_FileSystem` and `Win32_Security_Authorization` under the same pin. No broad
  unsafe allowance. Keep any proposed Windows calls within the existing reviewed scope in `src/spawn.rs`.
  If this needs a different unsafe boundary, module, exception, crate or broader feature surface, stop that task
  and amend the design before proceeding. Do not call unchecked FFI or relax proof requirements to avoid review.
- A future Windows implementation must account for share modes, reparse handling, owner and directory
  permissions and identity on an opened handle. See [file opening](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew),
  [object identity](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info) and
  [handle security information](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo).
  Neither a successful open nor a normalized path proves authorization. Use bounded mock interleavings plus
  fixed, isolated local test objects under the existing test rules. No permission edits, service operations,
  arbitrary targets or administrator requirements.
- Reuse the trusted synthetic catalog and previously reviewed fixtures. A future N-10 test must observe the
  real decision and send code with independent mock recipients. Exercise the existing guarded transport
  against a fixed synth only in a separately authorized Build. No account, live remote, Worker, real user
  setting, external network or production release run is an N-10 test input.
- Review the locked Tokio source for `ChildStdin` on Windows, the blocking writer and Host stdout.
  Compare [AsyncWrite](https://docs.rs/tokio/latest/tokio/io/trait.AsyncWrite.html),
  [write cancellation](https://docs.rs/tokio/latest/tokio/io/trait.AsyncWriteExt.html#method.write_all)
  and [blocking task completion](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html).
  The locked code is decisive. Exercise the `spawn.rs` adapter on fixed anonymous test pipes in
  private tests, with an independent reader and a controlled point to release it. Use the existing
  fake core and scripted synth paths with those adapters, plus a disposable test Gateway and fixed
  synth under the isolated layout in `tests/authorization.rs` for actual Host stdio and child exit.
  Do not use a live core process or Host application. No new shipped program, dependency or unsafe
  test API. On missing proof stop that row for a design revision.
- An operator must own the selected launch and stdio endpoints. Review only the fixed test harness's
  launch records for N-10. An operator-controlled harness can pin one named profile. A project-selected
  argument, an unknown source or an unverified endpoint cannot establish the same premise. Record such
  a setup as excluded from that claim even if the Gateway accepts the profile and no hint contradicts it.
  No new Host installation or real client configuration is required.
- Settings and live state stay read-only. Never generate v2 inside the operator's settings. Use the existing
  test root and an isolated synthetic file tree with finite limits. Use `tether` for tests, builds and commands
  that start children. After a timeout confirm tree exit and partial effects before retrying.

## Commands and expected assertions

### Design checks

Run each local check separately with PowerShell 7 under the normal repository process rules.
Use `tether --timeout 120 --` for the Node and PowerShell checks.

- `git diff --check` and a separate scan of every untracked draft for private values, line endings, whitespace
  and exact scope. Recheck the staged bytes before any authorized commit.
- `node .work/devflow/linkcheck.mjs docs/changes/m3-authorization/intent.md docs/changes/m3-authorization/spec.md docs/changes/m3-authorization/plan.md docs/specs/product.md docs/specs/gateway.md docs/specs/workspace.md`.
  Require zero failed links. `node .work/devflow/doc-tokens.mjs defined docs/specs` must report every ID defined.
  `pwsh -NoProfile -File scripts/privacy-check.ps1` must exit 0.
- Parse the example as data, check exact shape, distinct arrays, the two expected projections and every N-10
  row. Independently enumerate the finite intersections and disjoint-target example as design checks. A model
  result never substitutes for a test of the Gateway.
- Run the active devflow helper's `approval docs/changes/m3-authorization`. Before approval record the pending
  gates and exact digests, then independently audit the latter design. Only a verified record may produce
  approved gates and build readiness. A changed digest requires fresh review and approval.

### Future N-10 checks

Use `$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')`.
Create the named tests in the Gateway workspace during the authorized implementation. For each test row
run `tether --timeout 180 -- cargo test --locked @gw --test authorization -- <test> --exact` using the exact
name shown. Require precisely one selected passing test, zero failures and exit 0. Put the test harness in
`tests/authorization.rs`. Private decision tests belong in their owning modules and must also run under the
full workspace suite. A test-only adapter must not introduce a new production backend or public authority
constructor. Integration cases use the public Gateway behavior and independently observed synthetic peers.

| Row | Exact test | Required controls and evidence |
| --- | --- | --- |
| N10-01 | `settings_origin` | Both commands, valid v1 and v2, missing, wrong, unknown or mixed shape, repeated decoded names and boundary size. Change origin before selection in both directions. No fallback, child or message on refusal |
| N10-02 | `profile_modes` | Operator-controlled and excluded launch records. Each Host and mode, legacy initialize and modern request, absent optional or required identity, conflicting hint or later request, immutable lists and no mixed exposure |
| N10-03 | `intersection` | Remove each layer independently, empty and disjoint sets, valid narrower sets, positive sends. Also run the five-factor unit matrix below |
| N10-04 | `fixed_run` | Local grant on and off, unlisted input, empty downstream projection, fake core, stop before create, resume or first handoff. H never starts a core |
| N10-05 | `discovery` | G search, definition, both aliases, H list, hidden tools, duplicates and list changes. Compare projection, TS, counts and next-request behavior for both formats |
| N10-06 | `tool_routes` | H names and G relay, same permitted and denied operation, reserved names, filtered announcements and no premature second call |
| N10-07 | `argument_contract` | Each compiled argument object, absent versus null, extras, case or value difference, nested duplicate keys and non-authoritative annotations. Check raw bytes and actual recipient payload classification |
| N10-08 | `isolated_bindings` | Production parser refuses synthetic account, audience, server and redirect fields. Also run the test-only paired identity controls below |
| N10-09 | `object_binding` | Verified settings and image controls, changed path or target, untrusted owner or directory, links, aliases, unavailable proof, post-create refusal. Compare create, resume, wait and receipt counts |
| N10-10 | `send_order` | Real adapters and controlled writes, scope turnover, publication, stale owner, raw acceptance before and after cancel or invalidation, duplicate cancel and late reply |
| N10-11 | `bounded_effects` | Byte, page, send and reservation limits at and over boundaries. Deadline, failed write, loss at flush, malformed, late or unsupported reply, closure and stable accounting |
| N10-12 | `evidence_limits` | Confirm no new raw data in records, doctor, stdout or diagnostics. Denial and successful synthetic payload markers must have their expected distinct destinations. Reconcile every row separately |

- Use `tether --timeout 180 -- cargo test --locked @gw --lib -- broker::tests::n10` for private
  `n10_grant_matrix`, `n10_mock_identities` and `n10_target_generation`. Require all three named tests and no
  failure. The first covers every five-bit combination for each downstream operation, including a negative
  compiled-contract decision. The second has a working positive for both synthetic principals and rejects
  every cross-binding. The third makes deterministic identity changes and requires zero wrong-target effects.
  Use a common policy implementation. Test-only code supplies facts and observations, never a second decider.
- Use deterministic barriers on the actual loader and writer paths. Private test hooks may control the
  next poll, scheduling, clock, observed file facts or stop order. They may never supply a decision.
  Pair each private assertion with the corresponding named integration case. Require these controls
  in addition to the table before accepting a row.
  - N10-01/09. Use an isolated tree and controlled facts, including a valid positive for each version.
    Change a file or parent before the open, during the read and before selector use, including v1
    offered in place of v2 and the reverse. Test missing control proof, policy change rights, parent
    replacement rights and an extra link. On proof loss, no schema selection, grant, launch or send.
    Do not alter real ACLs. Test the v2 image change before create and after create before resume.
  - N10-02. Compare the same arguments and client hint under trusted and project-controlled launch
    records. Only the trusted record qualifies. Neither indicates caller authentication. Check that
    a request cannot switch profile and optional absent identity cannot widen the selected list.
  - N10-04. With the same reviewed inert non-fixture from the existing core rejection tests, expect
    zero core starts and `AuthorizationDenied` in v2 without the local grant. For valid v1 and v2 with
    the grant expect one unchanged submission to the fake core and the §11.3 rejection with no
    downstream sends. Separately require the existing core unit controls
    `relay_fixtures_match_reviewed_files` and `invalid_runs_are_rejected_before_any_backend_call`
    in the root suite. A scripted reply cannot establish the actual validator's behavior.
  - N10-04/10. In both formats, pause before start work runs, before suspended create, before resume,
    after resume and hello, on enqueue, before the first poll, on initial pending and after one prefix
    byte. Order Host cancel, shutdown and deadline on either side. Observe creates, resumes, handed-off
    bytes, terminations, process waits and retained slots independently. Verify irrevocable pre-run
    discard, active cleanup after progress, no relay cancel in a broken frame and the unchanged
    backstop. Include a complete frame with its one cancel. Use only the fake core.
  - N10-05. Keep the v1 `2025-11-25/h-deadline-and-list-changed.json` vector intact. In both
    generations check a list change during a request and while idle. Observe the v1 request ending,
    its owed cancel when applicable, no rediscovery and a fresh authorized echo on the same usable
    connection. In v2 use the same scripted notification with an allowed echo. Require no further
    work on that binding, including from a subsequent request. For both versions a broken transport
    remains closed. Check that independent local G admission does not restore the binding.
  - N10-06/10. Control both the relay reader and writer in a fixed fake run. Refuse work before full
    `run` handoff or before `started`. Inject a second increasing-ID call while the first is pending,
    after result enqueue, after the first prefix byte and one byte short of complete handoff. Defer
    consumption of a received frame across the handoff to check the reader's ordering. Require
    `VerificationFailed`, zero second effects, correct first-call accounting and one ordered violation
    cancel on a usable relay. On an interrupted write require closure and the existing wait.
    For the positive control hand off all result bytes, let the peer read the frame and issue a valid
    second call before releasing flush observation. Require that call to progress once and no frame
    interleaving. Include a discovery and a tool result and terminal abandonment without a second call.
  - N10-10/11. Exercise the synth writer before first poll, on pending, short write, zero, failure,
    full line and flush. Count attempts separately from handoffs and mock receipts. Check one charge
    and reservation, one release, no new owner, no further work handoff after stop and no replay.
    For G relay and H direct pause after raw acceptance before SDK delivery. Race cancellation,
    expiry, disconnect and a tools change in both orders. Verify the R6 outcome table, exact error
    or response suppression, stable G receipt even on abandonment, and independent core state.
    Include a prior accepted list page and a different call in the same scope as negative controls.
  - N10-05/10/11. For a v1 list change after only pending polls, prove zero handoff, one charge,
    one reservation release, no cancel, no later copy and one permitted fresh call on the same
    usable connection. Repeat the interruption after a positive prefix followed by pending. Also check zero
    completion and unknown progress. Those three close the transport. A v2 tools change always
    blocks the next operation on that binding.
  - N10-10/11. For H and G inject closure, flush failure and work expiry before guard acceptance,
    after acceptance before SDK delivery, after SDK delivery and on the output queue. Compare the
    R6 publication table, receipt state, error form, output count and next-request behavior. Check
    the timeout or close before SDK delivery of an accepted tool reply separately from a lost reply.
    Verify error delivery with a closed synth binding, no stale discovery result, and a live relay
    receiving a per-call timeout. As a separate control, stop that run before publication. Require
    suppression and the applicable owned cancellation, with no new send or retry of work.
  - N10-10/11. Also use fixed Windows test peers and the production pipe adapters for both writers
    and the Host path. Check real `ChildStdin` behavior under backpressure, including a full handoff
    while flush is pending, independently delayed reads, reader closure and a reply before observed
    flush completion. Use a finite input within current caps and a controlled barrier at flush
    observation. Compare attempted polls, accepted offsets, adapter completion, independently read
    bytes, complete frames and observed EOF separately. In process tests also observe actual exits. Bytes already handed off may
    appear after cancellation. Verify no later work submission, ordered cancel or unusable channel,
    bounded writer ownership and refusal while unsettled. A simulated poll or task drop alone is
    insufficient. Missing proof blocks the row.
  - N10-05/10/11. Pause G `tool_result` and Host replies for H and G after enqueue, on pending,
    immediately before and after first handoff, and after a partial write. Race list invalidation,
    cancel and EOF. Check queued success replacement or suppression, no partial-frame substitution,
    correct effect state, bounded release and no cross-scope delivery, including a completed modern
    request ID reused on a later request. Verify the existing run envelope separately.
- For each affected route use both supported Host revisions independently against both supported peer
  revisions. Include each mode, expected Host and a no-hint case where permitted. Include the v1 suite and
  negative checks that v1 cannot select v2 operations. Record separate rows for each combination. Never
  count tests of a simulator alone as evidence for production routing or a real account.
- Compare the admission decision, observed child count, guard counters and an independently recorded recipient
  trace. Include one successful deliberately delayed send as a positive before interpreting a cancellation.
  Use a bounded test-only receipt signal, not mere process presence. A blocked or failed observation, a zero
  selected test or a missing matrix cell blocks the affected claim. No kill sample or extra Native trial.
- All code changes require the exact root and Gateway formatting, lint and test commands in
  [AGENTS.md](../../../AGENTS.md) with `tether` limits appropriate to the work. Each must exit 0, with no
  failed test or warning and the Native tests still ignored. Keep the original test IDs, commands and golden
  file integrity controls. Verify `git diff --exit-code` against the implementation base for both lockfiles,
  all core inputs and the two existing fixture lists. Explicitly review the resolved feature diff before a
  changed dependency is compiled. Any proposed lock change goes back to the owner before Build.
- Recheck links, privacy, records, scoped input hashes, no new process or run entries and final review. An
  approved Native rerun, fresh advisory download, real Host registration, real connection or M4 policy is
  not contained in these commands.

## CI

Use existing local checks and offline test inputs. Do not create an automation or publish evidence. Generic
CI does not replace operator approval, per-path N-10 evidence, the Native gates or a real-server review.

## Risks

- Confusing settings and protocol versions could restore old privileges. Reject invalid selectors and keep
  policy fixed across peer negotiation. A v1 compatibility result cannot authorize v2.
- Project data, an untrusted descriptor or an earlier grant could appear authoritative. Bind the trusted
  snapshot, compare complete operations and use independent effect counters.
- The blocking adapter can finish handing bytes to the pipe after cancellation. Separate pending work
  in the adapter from bytes still controlled by the Gateway. Do not infer pipe closure from a drop.
- A simulator can miss timing and real server behavior. Exercise the real policy, transport guard and fake
  relay separately. Keep unproved capabilities blocked and preserve the remaining platform risks.
- The common check can refuse a previously accepted v1 location. Failure there blocks both formats.
  Record the failed assumption without local identities. Never retry as v1 or adjust permissions.
- The proposal has no product side effects. A future rollback uses owner-reviewed commits and a new launch.
  Do not rewrite settings, restore a previous gate row automatically, undo external effects by assumption
  or reissue work. Preserve previous records.

## Dependencies

Owner content and commit decisions, independent audits, the existing pinned toolchain and SDK, reviewed
Windows bindings and test inputs. No specific Host application version is required to read this design.
Unverified Host combinations remain unverified.

## Evidence links

- `artifacts/m3-authorization/verification.md` for private source review, gate digests, risk decisions and review.
- `.work/m3-authorization.md` for progress. A future authorized test may store raw receipts only under
  `.local/proofs/m3-authorization/`.
- Prior `artifacts/m2-resource-checks/verification.md` for the preserved kernel, observer, exception and
  dependency evidence. Earlier test passes are not M3 evidence.

## Decided

The owner selected v1 synthetic compatibility and explicit v2 without fallback or inherited grants. This stage
is design only. The common settings proof, operator launch premise, v2 tuple set, separate run grant,
handoff and publication rules (including retirement without cancel for a proven zero handoff),
refusal while an earlier writer is unsettled and mock controls are proposed for approval.

## Rejected alternatives

- Force every v1 user to migrate now. Existing fixed synthetic tooling can continue without acquiring new rights.
- Turn Host versions, hints, MCP annotations, a discovery response or script approval into a grant. None
  establishes the trusted policy or the intended operation.
- Combine independent allowlists of argument values and tool names. Such combinations can create a tuple
  that no principal approved.
- Recheck only when the SDK method is invoked. Queued work may outlive its owner. Preserve authority through
  the final send boundary.
- Introduce real credentials, a network client, project discovery or a long-lived Worker for the tests.
  Those would change the product scope and would not resolve the open Native issues.

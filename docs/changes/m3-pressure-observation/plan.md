# Plan: M3 scoped pressure observation
Status: draft

## Goal

Produce the [pressure observation design](spec.md) and an independently reviewable path to either a positively
attributed pressure observation or a named BLOCKED, without touching the M3 gates. The current authorization covers
design and review only. The Build sequence below is a proposal. This document contains no run result and no
permission to compile, run or call anything.

## Files and order

### Now, design and review

1. Keep the approved [M3 change](../m3-authorization/plan.md), both preloaded selectors and the 36 current working
   M3 inputs as they are.
2. Write only `intent.md`, `spec.md` and `plan.md` here. Check every criterion against a selector and every rule
   against a failure path. Audit the exact proposal in a fresh context. Correct findings before any approval request.
3. Submit the digests to the owner after the independent READY verdict with zero open findings, with the two
   decisions Q1 and Q2 of the [intent](intent.md) as separate single-select questions. On approval record them in a
   separate `approval.json` of this change through devflow. The approved M3 documents and their record are not edited.
   If the owner's approval explicitly covers both the scope and the start of implementation, no second request is
   needed; otherwise stop before implementation until the owner asks.

**Required approvals and gates of this supplemental contract.** (a) Independent READY of the three drafts. (b) The
owner's approval of the documents with Q1 and Q2, recorded in this change's own approval record. (c) The genuine devflow
gates for Build and its independent reviews: the probe and every fixture reviewed before the first calibration. (d)
The owner's approval of each commit; no automatic branch, commit, push or system action. (e) The execution conditions
below. (f) A separate ordering-only review and authority for the held selectors before any complete suite. None of
these is satisfied by another, and approval of the documents gives no guarantee of (f).

### Future Build, only under separate authority

Paths are relative to `crates/codemode-gateway/`. Each step is reviewed before the next; no step runs code before the
fixtures it contains have been reviewed (the M3 rule for first calibration).

1. **Pinned-source recheck (PO-AC-2, PO-AC-5).** Re-read each R2 fact against the locked Tokio and `windows` sources;
   confirm the lead's check of the std file flush (Rust 1.100.1, `fs.rs` 1452 and 1531, `sys/fs/windows.rs` 644) is
   still the pinned toolchain's; confirm `Cargo.toml`, both locks and features are unchanged. Stop on any difference.
2. **Native probe (PO-AC-1, PO-AC-5), only if Q1 is approved.** In the existing `#[cfg(test)]` part of `src/spawn.rs`:
   the worker-side capture, the reference-counted owned handle, the sample, the bounded exit wait, the opened and
   closed counters and the verdict token of R6, each unsafe call with a safety comment and checked result.
3. **Lifecycle owner, Pool and ledger (PO-AC-2, PO-AC-5).** In the `relay_order` module of `src/run.rs`: the
   `Lifecycle` record and its thread, registered with the existing supervisor and started before the runtime is built
   (R10); the Pool kept on that thread and the restricted `RouteHandle`; the ledger; the additive `pool_unclean`
   counter of the supervisor's ledger (existing fields and bounds unchanged); and the failure-injection seam used by
   the fail-closed and teardown selectors.
4. **Observer wrapper (PO-AC-2–PO-AC-4).** A new test wrapper beside the existing counting wrapper (which is not
   edited), with the gate of R5, the arming and the single routed write of R4, and the sampler of R7.
5. **Controls first (PO-AC-1, PO-AC-2, PO-AC-4, PO-AC-5).** Capability, the three rejections (queued target behind
   `Gate` with the peer released first, `Foreign` with the peer closed first, replaced worker), the fail-closed seam
   including every wait outcome, the teardown paths including the busy-worker history, then the unloaded gated control.
6. **Loaded cells (PO-AC-3).** The two observed selectors for both peer revisions, reusing the existing prefill,
   peer and call.
7. **Contracts and ledger (PO-AC-6).** The conformance section and the workspace note named under Contracts
   changed (no edit of the approved M3 documents), kept aligned with both READMEs only if they mention the boundary.
   Record the ledger and obtain independent final review. Do not accept M3, merge or enter M4 on these results.

## Git

The working checkout is on the M3 feature branch with 36 uncommitted M3 inputs that this change must never stage,
restore, reformat or rewrite. Use only `GIT_OPTIONAL_LOCKS=0` and `git --no-optional-locks` for reads. Keep the three
drafts together and any approval record alone. Each proposed commit needs owner authorization; nothing is staged
automatically. No push, PR, merge, release or archive. Before implementation recheck the exact reviewed content and
the tree, and work on a dedicated non-default branch under the same rules.

## Inputs and conditions

- Follow [workspace §2](../../specs/workspace.md#2-cargo-and-package-boundaries). Both workspaces, the locks, the Rust
  toolchain, the Tokio and `windows` pins and their features stay as they are. No dependency or feature is added.
- Q1 (unsafe boundary) and Q2 (narrowed claim) are owner decisions with the implications stated in the intent.
  Without Q1 steps 2 to 6 do not start. Approval of Q1 is an exception for the one probe, not a general unsafe allowance.
- Execution also needs: the independently isolated offline interval and the host offline procedure of the M3
  evidence ledger, which are unresolved and are a development evidence condition of this supplementary experiment, not a product offline,
  login or remote-session policy; the `tether` wrapper for every build and test; the supervisor of `run.rs`
  unchanged except the additive lifecycle result reader and `pool_unclean` accounting of R10 (existing bounds, fields and
  first-failure order preserved); and a current review of every new fixture. None of the existing selectors is run to satisfy these.
- Only fixed own fixtures run: own pipes, the existing 4096-byte prefill, the unchanged permitted call, own bounded
  jobs with absolute lifetimes. No real MCP, Worker, Host, network, Native start, process of another owner, setting
  or permission change. No larger load or retry may be added to calibrate; a change of any fixed size returns to
  design review.
- Raw observations go only under `.local/proofs/m3-pressure-observation/`. Reviewers and delegates extract only closed
  fields with a JSON tool, never print a raw report whole, and mask SIDs, personal paths and account names. Tracked
  text and reports carry closed verdict categories and booleans only, never thread or handle identifiers, timings or
  machine facts.

## Commands and expected assertions

### Design checks

Run each separately with PowerShell 7. Use `tether --timeout 120 --` for the Node and PowerShell checks.

- `git diff --check` and a scan of the three drafts for private values, line endings, whitespace and exact scope.
- `node .work/devflow/linkcheck.mjs docs/changes/m3-pressure-observation/intent.md docs/changes/m3-pressure-observation/spec.md docs/changes/m3-pressure-observation/plan.md`,
  zero failed links; `node .work/devflow/doc-tokens.mjs defined docs/specs`; `pwsh -NoProfile -File scripts/privacy-check.ps1` exit 0.
- Check that every spec rule has a selector or a table row, every verdict reason is produced by some row, and that
  the R10 timing sums stay inside `SETTLE_WAIT`. Then the devflow `approval docs/changes/m3-pressure-observation` check.

### Future checks

All run in the Gateway workspace with `$gw` defined as in [AGENTS.md](../../../AGENTS.md), one selector at a time, in
this order, stopping at the first failure:

`tether --timeout 180 -- cargo test --locked @gw --lib -- run::relay_order::<name> --exact`

1. `controls_b4_pressure_probe_capability`
2. `controls_b4_pressure_probe_fails_closed`
3. `controls_b4_pressure_probe_rejects_unstarted`, `controls_b4_pressure_probe_rejects_foreign_io`,
   `controls_b4_pressure_probe_rejects_replaced_worker`
4. `controls_b4_pressure_probe_teardown_paths`
5. `controls_b4_pressure_v2_unloaded_gated`
6. `controls_b4_pressure_v2_observed_delayed_read`, `controls_b4_pressure_v2_observed_reader_closed`

A selector counts only with exit 0, exactly one selected nonignored test, passed, zero failures. Zero selected, a
filter or ignore, a timeout or a failed observation is NOT_RUN or BLOCKED. After a timeout confirm the task-owned
process tree is gone and what partial effects remain; never rerun a hung writer blindly. Expected assertions are the
R8 and R9 tables of the spec. The row-level claim needs one recorded run set of the same revision and input hashes
containing selectors 1 to 6, followed by independent review; a single pass of one selector claims nothing.

**Regression is held where it includes the held selectors.** The Gateway test command of [AGENTS.md](../../../AGENTS.md)
includes the two preloaded selectors, which stay held, so it and every other invocation that includes them stay held until
a separate, scoped, ordering-only review of those two selectors and a separate execution authority clear every
included fixture. Approval of this change gives no guarantee of either. A held test is never removed, ignored or
filtered to make a suite pass, and their passing would be an ordering result, never pressure proof. The root workspace
excludes the Gateway crate, so its three commands do not include them: they stay required and unchanged, are subject only
to the build and offline environment condition, and are not blocked by a Gateway test. Formatting and lint checks do not
run test bodies but remain subject to all other execution conditions. Full regression rules are unchanged: when the hold
is cleared, each command of both workspaces must exit 0 with the Native tests still ignored, and both locks, the core inputs, the golden
vectors and the two preloaded selectors must compare unchanged against the implementation base, and the 36 M3 inputs
must match their recorded names and hashes exactly, never by count alone, except the files this change names. Until then PO-AC-6 stays NOT_RUN.

## CI

Existing local checks and offline inputs only. No automation and no publication of evidence. Generic CI does not
replace the owner's approval, the offline procedure, per-cell evidence or review.

## Risks

- The flag may never be positive for a synchronous pipe write here. The capability control decides that first; if it
  fails everything remains BLOCKED and no alternative is adopted in this change.
- The queued controls could be mistaken for covering the old real-Pending flush oracle. They assert accepted count, owed
  flush and true occupancy only, with a stated coverage limit.
- Cleanup could wrongly rely on a queued job being discarded at shutdown. The pinned pool can still run it, so every
  control closes or drains the peer before releasing the occupying job.
- The arrangement moves one job to another worker. It may behave differently from production scheduling, so the claim
  is limited as R1 and R11 state.
- A later Tokio or lock change, or the sharded queue variable, silently changes routing. The source recheck and the
  queue precondition stop on it.
- New unsafe code, even test-only, widens the reviewed boundary. Q1 keeps it to a small fixed set of calls and a handle owner with
  counters, and the fail-closed seam covers every protocol branch.
- Teardown can hang or hide the first failure, or the runtime can lack an owner between steps. The lifecycle thread is
  registered and started before the runtime exists, builds and keeps it, and its record feeds an additive ledger
  counter, so a normal return with an adverse record is not clean; the body's panic is propagated first.
- A native wait may fail or return an unexpected value. Only the expected results count; a failure latches
  `HandleProtocol` and no fallback exists.
- Timing margins on a slow host. Bounds are absolute and fixed; a miss is BLOCKED, never a raised bound.
- A passing selector could be mistaken for a gate result. The ledger and review remain the only verdict path.

## Dependencies

Owner decisions Q1 and Q2, independent audits, the pinned toolchain, Tokio and `windows` sources already in the
lock, the M3 supervisor and fixtures in `run.rs`, and the unresolved offline interval. No Host version is needed.

## Evidence links

- `artifacts/m3-pressure-observation/verification.md` for private source review, digests and review results.
- `.work/m3-pressure-observation.md` for progress; raw observations only under `.local/proofs/m3-pressure-observation/`.
- `artifacts/m3-authorization/verification.md` §§62 through 65 for the current M3 input inventory (exact paths and
  hashes, the latest entry per path wins), and §62 with the two M3 pressure review notes under `.work/` for the held
  selectors and the review that this design answers.

## Decided

The owner chose design review only after F1. This change is a supplemental contract with its own approval; it proposes one dedicated single-worker runtime built and
owned by a lifecycle thread started first, a gate that
never calls the inner adapter during the sample window, a native thread-flag sample as a candidate discriminator that
is never proof alone, calibration and contrast controls before any claim, and BLOCKED on any missing evidence.
Everything here awaits independent review and approval.

## Rejected alternatives

- A longer wait, a larger pipe, request or prefill, or a fake flush: they cannot separate queued from held work and
  they change fixed inputs.
- One shared or one-worker pool for both reader and writer: a stalled reader could keep the writer from starting.
- Taking the start callback, a thread identifier or a held handle as entry into the OS: they show a worker, not the job.
- A sentinel or marker job behind the target: it proves nothing about the target having entered I/O.
- Holding the async caller before submission: that tests a different history from accepted-but-queued work.
- Letting the observer poll the inner flush during the window: it could advance the adapter or submit a second job.
- A bounded runtime shutdown, `shutdown_background` or a joined thread as proof of worker exit: they return without it.
- Named-pipe size or peek queries, pipe-size suggestions, global thread enumeration, undocumented kernel queries,
  I/O cancellation, a privileged tool or a second technique: they add features, destroy the state under test or
  exceed the authority.
- Starting the teardown thread only after the runtime and handles exist, or handing the runtime between threads: a
  failure between the steps leaves a runtime with no owner.
- Reproducing the old real-Pending conjunction by polling the inner flush during the window, or counting an inserted
  Pending as a real one.
- Depending on shutdown to discard a queued target, or releasing the occupying job before the target's peer endpoint
  is closed or drained.
- Filtering the held selectors out of a complete suite, or rewriting the approved M3 plan merely to use this
  supplement.
- Waiving the physical gate by a code comment, a cap of the fixture or a reviewer's note.

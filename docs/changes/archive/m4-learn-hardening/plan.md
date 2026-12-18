# Plan: M4 Learn leg hardening
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for review and, after separate approvals, build and verify items H1 to H8. This draft ends at documents;
approval grants no Build, advisory download, commit or push.

## Files and order

1. These three drafts; link, language and privacy check; independent review; owner approves the design.
2. On Build authority, each code step with its failing test first, in this order:
   1. remote.rs: H1 case and H2 two cases fail on their assertion; then `Sse::push`, the JSON check and the `Kind::Unparsable`/`Done::Stop` removal.
   2. remote.rs: `root_store()` and the configuration test (H4).
   3. run.rs test module: the one `pipe_wait` (H5); reruns as in the spec table.
   4. learn.rs and learn_fake.rs: H6 removals; clippy decides whether `#![allow(dead_code)]` goes.
   5. Docs of H7, the vector README last. The new vector-README hash is computed and shown to the owner; Build waits for re-approval, then edits `APPROVED` in learn_fake.rs and runs `learn_vectors_are_the_approved_set`.
   6. H8: both C-23 commands and the D-15 check, then the page record.
3. Independent review of the whole diff, then a local commit on the owner's request.

Files: `crates/codemode-gateway/{src/remote.rs, src/run.rs, tests/learn.rs, tests/support/learn_fake.rs, tests/vectors/learn/README.md}`, gateway.md, conformance.md, workspace.md, README.md, README.ko.md. No file of the core crates or the root workspace.

## Git

Branch `fix/m4-learn-hardening` from `8f9af85`, stacked on PR #11; documents first, nothing staged by this draft. Commit locally only on owner request; push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Fixed synthetic inputs; the fake binds no socket. Build, test and clippy run with `CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0` and `GIT_OPTIONAL_LOCKS=0` in the command process only.
- C-23 is the one network step and runs only after the owner approves it, without `CARGO_NET_OFFLINE`: cargo-deny fetches the advisory database and, as the C-23 commands pass no `--offline`, first runs `cargo fetch` for each lock, which can contact crates.io. No other host and no build.
- No live call and no `learn` settings file at the trusted path.

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). The three Gateway commands of [AGENTS.md](../../../AGENTS.md) (fmt check, clippy, test): exit 0, every `test result` line 0 failed, ignored count equal to the base count.

- New remote.rs cases and the learn.rs rows by exact selector; one selected, passed, none ignored.
- H5 reruns: the test alone x30, `run::relay_order` x10, whole lib x5 and x5 with `--test-threads=1`: zero failures (the base failed in each set; counts only in the ignored verification summary).
- C-23: `cargo deny check -D yanked advisories` on the core lock and the same with `--manifest-path crates/codemode-gateway/Cargo.toml`: exit 0. Then the D-15 check on the core lock: `tether --timeout 300 -- cargo deny --frozen --format json check --audit-compatible-output -D yanked advisories`, exit 0, the `warnings.unmaintained` RUSTSEC-2026-0543 ID and title quoted in the ignored summary. A nonzero exit stops for an owner decision.
- Unchanged against the base: both locks, core inputs, vectors other than the README.

## Risks

- H2: invalid JSON now fails as `outcome_unknown` instead of a repaired result (intended); valid JSON is unaffected.
- H5 shares `pipe_relay_cell_with` with two held selectors: the wait sits in the `HeldFlush` arm only; the diff review checks that.
- The README hash is the only owner-approved hash that changes; a mismatch in the approved set panics the whole vector check, so the order above matters.
- The transport page was read through a summarizing agent; the schema page was not read.
- Undo: revert the Build diff. No irreversible effect.

## Dependencies

Owner decisions: design approval, Build, the README hash, the C-23 network use (advisory database fetch and `cargo fetch` against crates.io), local commit. Entry condition: PR #11's content at `8f9af85`.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): summary and hashes in `artifacts/m4-learn-hardening/verification.md`, progress in `.work/m4-learn-hardening.md`, raw material in `.local/`. Not opened or created by this draft.
Inputs of this draft (read-only audit, flaky-test root cause, transport-page and advisory check) are outside the repository; their findings are copied into the spec. Root cause of H5 in brief: the cell waits for `Fate::Parked`, which is also true while the adapter's flush is really pending,
then reads `Tally.held` once; `held` rises a blocking-pool round trip later.

## Decided

Owner (2026-12-18): the scope quoted in the intent. Proposed here and approved with the design: the H2 amendment of the archived rule; H5 option 1 + 3 (one wait, no knob in the shared fixtures).

## Rejected alternatives

- A deterministic stall knob in `Counting`/`Tally` for H5: adds a dormant field to fixtures shared with held selectors.
- Requiring `application/json` on error bodies (audit D4, optional part): not asked; the page gives no `Content-Type` MUST.

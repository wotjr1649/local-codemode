# Plan: Run with a removable drive attached
Status: draft

## Goal

Make the change of the [spec](spec.md) after the v0.4.1 measurement ends, on its own approval, and admit it for a release only after the stick test of spec R3.

## Files and order

1. `crates/codemode-sandbox/src/windows/gate.rs`: `TESTED_DRIVE_KINDS` and its doc comment; in `drive_kind_rows`, move `removable` from the refused rows to the admitted ones and update the set assertion.
2. `crates/codemode-sandbox/src/windows/volumes.rs`: a `DRIVE_REMOVABLE` value next to `DRIVE_FIXED`; the `synthetic_parents` filter accepts both; the comments it touches, in English; the test row with `E:` removable.
3. Docs in the same change:
   - native-gate §9 Volume limits.
   - conformance §4 other volumes and the §10 P5-10 row.
   - A new decisions entry (D-25).
   - README.md and README.ko.md requirements.
4. Release, with its own approval: the full conformance with the owner's NTFS stick attached (spec R3). Publish only if it passes.

Expected size: about 15–20 changed code lines (`gate.rs` about 6, `volumes.rs` about 10) plus documents.

## Git

Base `origin/main` at `3e780db`, branch `feat/removable-drives`, in a separate local worktree. No commit, push or approval record without the owner.

## Inputs and conditions

- The v0.4.1 measurement has ended.
- The owner's NTFS USB stick, attached as it is, for step 4 only.

## Commands and expected assertions

```text
tether --timeout 600 -- cargo fmt --all -- --check
tether --timeout 1800 -- cargo clippy --locked --workspace --all-targets -- -D warnings
tether --timeout 3600 -- cargo test --locked --workspace --no-fail-fast
```

fmt prints nothing; clippy ends with "Finished" and no warning; every "test result" line shows 0 failed, including `drive_kind_rows` and the `synthetic_parents` test; Native conformance tests stay ignored. The Gateway workspace does not change.

## CI

There is no CI on a pull request: `.github/workflows` holds only `release.yml`, started by `workflow_dispatch`. The three local commands above are the gate.

## Risks

- exFAT, FAT32 and empty card readers are admitted without a test (spec R4). This is stated, not hidden.
- A drive that cannot be read can make a start fail closed. Nothing is ever left out of the deny list.
- Step 4 writes `local-codemode-test\RUN_ID` on the owner's stick and removes it. If the stick is pulled mid-case, the folder stays until the next run's sweep with the stick attached.
- Undo: revert the change. A release that already shipped with `removable` needs a new release.

## Dependencies

The end of the v0.4.1 measurement; the owner's approvals; the owner's NTFS stick.

## Evidence links

- Raw evidence: `.local/removable-drives/`
- Redacted summary: `artifacts/removable-drives/verification.md`
- Progress: `.work/removable-drives.md`

## Decided

The owner decided the three points in the intent's Decisions on 2026-12-24 (chat and UI), and decided earlier that network drives stay refused ([D-19](../../../specs/decisions.md#d-19) (4)).

## Rejected alternatives

The intent's Out list, by the owner's decision of 2026-12-24 for a smaller design.

Results go to the PR body or the report, never here.

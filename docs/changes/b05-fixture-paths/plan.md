# Plan: Edit the B-05 fixture scripts and §5
Status: draft

## Goal

Apply the [spec](spec.md). Fixtures and one contract paragraph only.

## Files and order

1. `crates/codemode-cli/tests/fixtures/n08-observe.ps1`, `host-nested.ps1`, `elevated-host.ps1`: add the two parameters and use them; in n08 also expect `doctor` exit 0.
2. `docs/specs/conformance.md` §5: document the parameters.

## Git

Branch `fix/b05-fixture-paths` from `main`. No staging, commit or push without the owner's request.

## Inputs and conditions

The owner's brief. No Native run, no product run, no script run; no automated test reads these scripts' text.

## Commands and expected assertions

- PowerShell `Parser::ParseFile` of each script: no errors.
- `devflow-check.cjs stage docs/changes/b05-fixture-paths`: reports the intent and design state.
- Rust tests: NOT_RUN, no Rust file changed.

## CI

No workflow edit, dispatch or hosted run.

## Risks

- A missing or non-file path fails the parameter validation and nothing runs. Validation proves only that a file exists; the selected release executable and manifest still need review before any run.

## Dependencies

Independent static review of the scripts and owner approval precede any run.

## Evidence links

- [Private progress](../../../.work/b05-fixture-paths.md)

## Decided

Mandatory `-Codemode` and `-Manifest` per the owner's brief.

## Rejected alternatives

- Defaults for the parameters: a default would silently point at an unreviewed layout.
- Changing the product to accept the old path: it would weaken the state-root check.

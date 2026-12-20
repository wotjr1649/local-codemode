# Spec: Parameterize the B-05 fixture script paths
Status: draft

## Goal

Implement the [intent](intent.md). The release bytes are unchanged; only three test fixtures and one contract paragraph change.

## Rules

### R1. Parameters

`n08-observe.ps1`, `host-nested.ps1` and `elevated-host.ps1` each declare mandatory `-Codemode` (path to `<root>\bin\codemode.exe`) and `-Manifest` (path to the C-09 manifest), validate that both are existing files (`Test-Path -PathType Leaf`) and resolve them to absolute paths before any `Set-Location`.

### R2. Use

| Script | Replaced fixed value | Now |
| --- | --- | --- |
| `n08-observe.ps1` | `$Release`, `$Codemode`, `$Manifest` built from the repository root | `$Codemode`, `$Manifest` from the parameters; `$Release` is the directory of `$Codemode` and is only logged in the start event; the command list (smoke, cancel-timeout, crash, doctor) uses them unchanged otherwise, except the expected `doctor` exit code, see R2a |
| `host-nested.ps1` | `$cmd` executable and manifest literals | `$Codemode`, `$Manifest` |
| `elevated-host.ps1` | `$cmd` and `$cancelArgs` executable and manifest literals | `$Codemode`, `$Manifest` |

### R2a. Expected doctor exit code

In a valid install layout C-08 `doctor --json` is Ready and exits 0 ([conformance C-08](../../specs/conformance.md)). The n08 command list expects 0 instead of 3; the earlier 3 reflected the pre-D-17 build-output path, which is not an install layout. A different exit code still makes the observer report BLOCKED.

### R3. Contract text

[conformance §5](../../specs/conformance.md#5-n-08-observer) states the two parameters, the refusal when either is not a file, and that the scripts need static review before running.

## Acceptance criteria and assertions

| Criterion | Review | Expected | Must not |
| --- | --- | --- | --- |
| 1 | Search the scripts for `release/codemode.exe`, `release\\`, `native-fixtures` | No hit | Leave a fixed path |
| 2 | PowerShell parse check of each script | No parse error | Run a script |
| 3 | `git diff` | Only the three scripts, conformance §5 and this folder; in n08 the paths and the expected `doctor` exit code | Change Rust, harness, caps, command lists or verdicts |

## Preservation

Release bytes, the harness, C-09 and C-08 commands, caps, output locations, checks and verdicts are unchanged; only the expected `doctor` exit code of the n08 list moves from 3 to 0. Running the scripts and judging results stay separate owner-approved steps.

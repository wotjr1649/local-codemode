# Intent: Point the B-05 fixture scripts at the install layout
Status: draft

## Problem

The three B-05 fixture scripts (`n08-observe.ps1`, `host-nested.ps1`, `elevated-host.ps1`) hard-code the pre-D-17 paths `target/x86_64-pc-windows-msvc/release/codemode.exe` and `.local/config/native-fixtures.json`. The current bytes take the state root from the executable path and need the install layout `<root>\bin\codemode.exe` ([conformance §2](../../specs/conformance.md)). At the old path the product refuses (`doctor`: `PolicyNotEnforceable`, `stateRootOk` false) and every C-09 command exits 3 before any Worker, so B-05 cannot produce evidence.

## Outcome

Each script takes the executable and the manifest as mandatory parameters, so the owner points them at a staged install layout. The release bytes, the harness and every verdict stay unchanged.

## Affected users and systems

The owner and reviewers who run B-05, and [conformance §5](../../specs/conformance.md#5-n-08-observer). Product behavior, the Worker, isolation, Broker, Gateway and installs do not change.

## Constraints

- Keep caps, command lists, output locations, checks and the meaning of existing comments.
- The scripts are test fixtures that need the static review of conformance §5 before running, and again after this change. No agent runs them in this change; no Native or product run belongs here.
- The repository is public: no machine-specific data in tracked files.

## Decisions

None open. The two-parameter form was chosen by the owner's brief.

## Open questions

None for the draft. Design approval and every execution remain separate decisions.

## Acceptance criteria

1. No script contains the old fixed paths; each requires `-Codemode` and `-Manifest` as existing files and uses them everywhere the fixed paths were used.
2. conformance §5 names the two parameters and nothing else in the contract changes.
3. Each script passes a PowerShell parse check without being run.

## Scope, exclusions, dependencies and permissions

The three scripts, [conformance](../../specs/conformance.md) §5 and this folder. No Rust, harness, release-byte or other document change. It authorizes no Native run, Git action or release step.

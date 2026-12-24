# Intent: Run with a removable drive attached
Status: draft

## Problem

One lettered drive of kind `removable` refuses every `run_code` at probe, even when nobody uses it, because `TESTED_DRIVE_KINDS` is `["fixed"]` (`crates/codemode-sandbox/src/windows/gate.rs`; [native-gate §9](../../../specs/native-gate.md#9-implementation-and-preservation) Volume limits, [conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes) P5-10 BLOCKED). People keep data on USB sticks and will query it through an MCP server they registered, which runs outside the Worker. A USB disk that Windows reports as fixed already works (lead check 2026-12-24 on a healthy NTFS disk).

## Outcome

- A removable drive is treated exactly like a fixed drive: the probe admits it, its root is denied like every other root, and `file-canary` uses it as an other-volume target.
- Removable is in the set of a release only after that release's full conformance, run with a real NTFS USB stick attached, shows it in `smoke` and `file-canary`.
- The limits are stated plainly in native-gate and in README.md and README.ko.md.

## Affected users and systems

Users with USB sticks and other removable drives; `gate.rs` and `volumes.rs` in `codemode-sandbox`; native-gate, conformance, decisions, README.md and README.ko.md. The Worker's access does not change.

## Constraints

- Owner (2026-12-24): a disk is never reset or formatted and existing data on it is never touched.
- AGENTS.md: no relaxing of isolation, every lettered root stays in `deniedPaths`; unproven gates stay BLOCKED.
- No code, build or Native run now; the build follows the end of the v0.4.1 measurement, on its own approval.

## Decisions

Owner, 2026-12-24 (chat and UI):
1. A removable drive is treated exactly like a fixed drive, with no classes per kind or file system.
2. A BitLocker-locked drive is not supported: one README sentence, no code.
3. Removable is admitted for a release only after one test with a real NTFS USB stick that the owner attaches, never formatted or reset; it must pass before publication.

Earlier the same day: network drives stay out of scope; no effect on the running v0.4.1 measurement is claimed; the owner sets the version later.

## Open questions

None for the design. The version number is the owner's choice at release.

## Acceptance criteria

- AC1: `TESTED_DRIVE_KINDS` is `["fixed", "removable"]`; a removable drive passes the product probe; `remote`, `cdrom`, `ramdisk`, `unknown` and `no_root_dir` still refuse.
- AC2: `file-canary` targets each non-system removable drive like a fixed one; it writes only `X:\local-codemode-test\RUN_ID` and removes it.
- AC3: The release's full conformance, with the owner's NTFS stick attached, has `smoke` and `file-canary` matched, and their reports show the stick by letter, kind `removable` and file system `NTFS`. Without that, no release is published with `removable` in the set.
- AC4: native-gate Volume limits and README.md and README.ko.md state the limits of [spec R4](spec.md#r4-limits), and the three local commands of AGENTS.md exit 0.

## Scope, exclusions, dependencies and permissions

In: the set, its test rows and every place that states it; `synthetic_parents` in `volumes.rs`; the release evidence and P5-10; the limits.

Out, by the owner's decision of 2026-12-24 for a smaller design:
- Drive classes per kind or file system.
- Volume queries in the probe.
- A watch for medium changes under the same letter.
- A digest of the drive's contents.
- A free-space rule.
- Named drives in the conformance manifest.
- Admitting empty card readers or optical drives as their own classes.
- New refusals.
- New `doctor` members.
- The drive name in error messages.

Dependencies: the end of the v0.4.1 measurement; the owner's NTFS stick for the release run.

Permissions: the build, the release conformance and publication each need the owner's approval.

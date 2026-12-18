# Intent: P1 installed start
Status: draft

## Problem

[plugin-redesign](../plugin-redesign/intent.md) phase P1: the Gateway cannot start outside a development clone. It derives a repository root from its own path and requires `Cargo.toml` and `.local` there (`root.rs`), reads `.local/config/gateway.json` only after an account-based origin proof (gateway §12.2), proves the v2 images the same way (§12.8), and refuses a missing settings file. A refused start names no reason in `doctor` (`settings_valid` is a boolean). Code facts are at `df098b3`.

## Outcome

`codemode-gateway serve|doctor` works from an install directory that holds no marker file, with state in the install root (`%LOCALAPPDATA%\local-codemode`):
- The install directory is the executable's directory; the state root is computed from that path with no lookup: the parent when the directory is named `bin`, else the directory itself. Tests build their own root.
- Settings version 3 with `--host` and a default mode; a missing file means defaults; an invalid file refuses with the exact reason on stderr and in `doctor`.
- The account proofs, their error variants and their tests are gone.
- G `run_code` ends with an explicit error everywhere (the development clone included) until P2; no regate runs in between.

## Affected users and systems

The Gateway workspace only (`crates/codemode-gateway`): `root.rs`, `main.rs`, `start.rs`, `settings.rs`, `spawn.rs`, `downstream.rs`, `run.rs`, `doctor.rs`, `record.rs`, `Cargo.toml` features and the tests. Documents: gateway §1, §10–§12, workspace, conformance and both READMEs, in the build commit. No change to the core CLI, sandbox, Worker or protocol.

## Constraints

- The decisions and the threat model of [plugin-redesign](../plugin-redesign/intent.md) and [D-17](../../specs/decisions.md#d-17) bind; this change restates none of them. Kept: the 64 KiB cap, strict parsing, R-08, the Job, the per-run Worker checks.
- Until P3 only reviewed fixed fixtures and synthetic tools run; until P2 the core still needs the repository root. No real MCP server, network or Host setting is touched.
- Tests never read or write the real install or state (AGENTS.md).

## Decisions

Owner-approved in plugin-redesign decisions 1–12 (decision 2 as amended 2026-12-18): install directory, state root, removal of the account proofs, missing file means defaults, exact invalid-file reason, `--host` and per-Host mode, nested-variable warning, newest 100 records, the P1 scope. The choices below are **owner-approved 2026-12-18**, as are the version 3 registration of I4, the `VerificationFailed` result for a missing core, the retention unit and sweep rule of I9, and `Install` as the one test layout helper; the [spec](spec.md) states each.

| # | Choice (owner-approved 2026-12-18) | Reason |
|---|---|---|
| P-1 | Withdrawn: no test-home environment variable. | Tests isolate by building their own root: the `Install` helper copies the built executables into `<tmp>\bin\` and the state root is `<tmp>`; no test reads or writes the real install, and nothing redirects the product by environment. |
| P-2 | No link or reparse check on the install path, the state root or the settings file. Link checks stay on record files and directories and on the executables' own leaf (spec I6). | The path-wide checks guarded against other accounts; the record and leaf checks stop a read or write from leaving its directory. |
| P-3 | `record` defaults to `true` in version 3. | Records are the only source for the observed MCP revision and client category that `doctor` reports (D-10, decision 9); they hold closed values only, stay local and are capped at 100 files. |
| P-4 | The nested-variable warning and the client-name observation apply to version 3 starts; version 1 and 2 profile starts keep refusing. | The golden vectors and synthetic tests of those versions stay unchanged until P4 removes them. |
| P-5 | The state root is computed from the running executable's canonical path: if the executable's directory is named `bin` (case-insensitive), the root is its parent; otherwise the root is that directory. Settings are `<root>\settings.json`, records `<root>\records\`. | Replaces the profile lookup (decision 2 as amended). A launching configuration, such as a repository's `.mcp.json` in a session that loads it without asking, can set environment variables, so the location must not come from them (R-08); the executable's own path needs no lookup. No Known Folder call, no new `unsafe`, no new `windows` feature, no new module or crate; `Cargo.lock` stays unchanged. `Win32_Security_Authorization` and `Win32_Storage_FileSystem`, added for the proofs, are removed if nothing uses them after the proof removal; clippy and the build confirm it. |
| P-6 | Version 1 and 2 schema errors carry the reason `schema mismatch for version N` without a position. | Those parsers stay unchanged until P4; new schema errors carry a member path. |

## Open questions

None.

## Acceptance criteria

- Each row of the [spec](spec.md) acceptance table has its own evidence; a row not run is NOT_RUN.
- The three Gateway commands of [AGENTS.md](../../../AGENTS.md) exit 0 and every `test result` line shows 0 failed.
- A start from an install directory without `Cargo.toml` or `.local`, under a test root built by the helper, passes; the account-proof tests are removed; `git diff` against the base is empty outside the Gateway workspace and the listed documents.

## Scope, exclusions, dependencies and permissions

In scope: spec items I1–I11 and the lasting text of I12. Out of scope: the core, sandbox and Worker (P2), model-generated code (P3), the registry (P4), `setup`, `update`, `uninstall` and distribution (P5), any gate-table change. Needs owner authority: design approval, the build, local commit, push. This change grants none. Builds and tests run offline on synthetic inputs; no real install or state is touched.

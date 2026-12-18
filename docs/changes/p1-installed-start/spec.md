# Spec: P1 installed start
Status: draft

## Goal

The Gateway starts from an install directory, as the [intent](intent.md) states: items I1–I12, nothing else. Decisions 1–12 of [plugin-redesign](../plugin-redesign/intent.md) bind; the choices P-1 to P-6 and the other items the intent lists are owner-approved 2026-12-18 (intent, Decisions). Code facts are at `df098b3`; line numbers are hints to verify in the build. Gateway workspace only.

## Rules

**I1 Install directory.**
- The install directory is the canonical parent directory of the running executable (`current_exe`, canonicalized, verbatim prefix dropped). No file is looked for in it or above it: no `Cargo.toml`, no `.local`, no root search, no layout rule on the path names (I2 reads only the directory's final name). A failure to resolve it refuses the start with `InstallDir` (replaces `RootLayout`).
- Siblings by fixed name: the core image `<install dir>\codemode.exe` (`CORE_EXE`, `run::core_path`) and the synthetic server `<install dir>\codemode-synth-server.exe` (`SYNTH_EXE`). A missing core or synth is not a start refusal: `serve` starts, and `doctor` reports `missing`.

**I2 State root.**
- The state root is computed from the install directory of I1, that is, from the running executable's canonical path, with no lookup: if the install directory's final name is `bin` (ASCII case-insensitive), the root is its parent; otherwise the root is the install directory. For the installed layout `%LOCALAPPDATA%\local-codemode\bin\codemode-gateway.exe` the root is `%LOCALAPPDATA%\local-codemode`; an executable elsewhere, such as a build output directory, uses its own directory. Files: `<root>\settings.json` and `<root>\records\`. The root never comes from an environment variable, the working directory, a project file, a Known Folder call or any other profile lookup (R-08). Only the installed layout is supported: any other directory named `bin` makes its parent the root whatever it is (for example `%USERPROFILE%\.cargo` after `cargo install`, a drive root, or a folder shared with other users), where the Gateway reads `settings.json`, creates `records\` and prunes record-named files (I9); `doctor` shows the location in `settings_path`.
- One pure function in `root.rs` computes it from the install directory; there is no separate state-directory failure, so an unresolved install directory (`InstallDir`) is the only refusal. No new `unsafe`, `windows` feature, module or crate. `doctor` and settings loading create nothing; only the record writer creates `records\` (I9). Settings and records are never reopened to the Worker (plugin-redesign Constraints). In the `bin` layout the root lies outside the install directory that holds the images; when the root is the install directory itself, settings, records and the P2 run directories would sit inside the image directory, which the core reopens read-only to the Worker today (`codemode-sandbox` `policy.rs` `readonly_paths`). P2 keeps them unreachable before any Worker starts from such a directory; P1 starts no Worker (I10).
- Test isolation (P-1 withdrawn: no test-home variable): the `Install` helper copies the built executables into `<tmp>\bin\`, so the root is `<tmp>`. Every test that starts the built Gateway starts such a copy; none starts it from the build output directory. No test reads or writes the real install or state.

**I3 Commands.**
- `serve [--host claude-code|codex]` and `doctor [--host claude-code|codex]`. `--profile NAME` (`[a-z0-9-]{1,32}`) is accepted in place of `--host` for settings versions 1 and 2 only, and is removed at P4; it is not part of the usage line. `--host` and `--profile` together, a repeated flag, a missing value, an unknown command or any other argument refuse with exit 2 and this exact stderr line, with nothing on stdout:
  `codemode-gateway: bad arguments; run exactly 'serve [--host claude-code|codex]' or 'doctor [--host claude-code|codex]'`
- `serve` order: arguments, install directory, state root (I1, I2), settings (I5), environment hint (I8), Job, then MCP on stdin and stdout. A refused start writes one stderr line, nothing on stdout, and exits 2.

**I4 Settings version 3 (P1 subset).**
- File `<root>\settings.json`, at most 64 KiB, read once at start and then fixed. One JSON object with exactly these members; all but `version` optional; any other member refuses at every level:
  `{"version":3, "mode":"G"|"H", "hosts":{"claude-code":{"mode":"G"|"H"}, "codex":{"mode":"G"|"H"}}, "record":true|false}`
  Each `hosts` entry is an object whose only member is the optional `mode`.
- Effective mode = `hosts[host].mode`, else `mode`, else `G`, where `host` is the `--host` value. Without `--host` the `hosts` object is validated and ignored: mode is `mode`, else `G`.
- `record` defaults to `true` (P-3).
- Registration: the version 3 policy is the exact policy with no downstream server; G holds the fixed-fixture run grant and H holds none (D-14 binds until P3). Servers, grants and the registry are P4.
- The record label (§10.11 `profile` field, form `[a-z0-9-]{1,32}`) is the `--host` value, or `default` without it.

**I5 Load and refusal.**
- The loader makes one capped read (64 KiB plus a one-byte oversize probe) with plain `File` calls, skips one leading UTF-8 byte-order mark, and then applies the existing strict decode (UTF-8, one complete object, unique member names at every depth, no trailing data). No owner, DACL, volume, link, file-ID or handle-holding check applies to the file or its directories; nothing is retried.
- A missing file (`NotFound`) means the built-in defaults, which equal `{"version":3}`.
- Selection by the integer `version`: 1, 2 or 3; the parsers of 1 and 2 are unchanged (I11). Version 1 or 2 needs `--profile`; version 3 refuses `--profile`; a missing file with `--profile` refuses (defaults are version 3). Without `--profile`, a file of version 1 or 2 refuses.
- Every other case refuses the start with exit 2 and exactly one stderr line `codemode-gateway: settings invalid: <reason>`, nothing on stdout. Closed names and reasons (a position is `line L column C` from the parser or a member path `$.a.b`; `$` is the file's object):

| Name | Reason template |
|---|---|
| `SettingsUnreadable` | `cannot read the file` (not found is not this case: a directory at the path, a permission or I/O error is) |
| `SettingsTooLarge` | `file is larger than 65536 bytes` |
| `SettingsMalformed` | `not valid JSON at line L column C` |
| `SettingsDuplicate` | `duplicate member at line L column C` (the parser's position where the duplicate was detected) |
| `SettingsInvalid` | `missing member at <path>`, `unknown member in <path>` (the parent object; the key is not printed), `wrong type at <path>`, `unsupported value at <path>`, `unsupported version at $.version`, `version N needs --profile at $.version`, `version 3 does not accept --profile at $.version`, `no file: --profile needs a version 1 or 2 file`, and for versions 1 and 2 `schema mismatch for version N` (P-6) |

- A reason never prints a value from the file, a key, an argument or an OS message; `N` is only 1, 2 or 3. `UnknownProfile` (a `--profile` name absent from a version 1 or 2 file) keeps its fixed message.
- `SettingsMissing`, `SettingsLink` and `SettingsOrigin` no longer exist.

**I6 Removed account proofs.**
- Removed with their tests: the root markers and layout rule (`root_from_exe`, `StartError::RootLayout`, `RootLink`); the settings-origin proof (`Pinned`, `inspect`, `HoldDirectory`, `read_policy_between` and the owner, DACL, volume and file-ID helpers in `spawn.rs`; gateway §12.2); the version 2 image proof (`Boundary.image`, `Downstream::exact`'s use at `downstream.rs:601` and `run.rs:2275`, the held-image comparison in `guarded_start`; §12.8). `spawn.rs` keeps only child creation.
- **P-2:** no link check on the install path, the state root or the settings file; `refuse_links` is deleted and `check_core` becomes the leaf check of `check_synth`. `is_link` stays, and only where it keeps a read or write from leaving its directory and is not a rights proof: record files and the `records` directory (`record.rs` read and writer, `doctor.rs` scan), and the leaf of the synth and core images (`downstream.rs:716`, `doctor.rs`).
- Kept unchanged: the 64 KiB cap, the strict parse, R-08, the Job, suspended creation with the Job check, the per-run Worker checks.

**I7 doctor.**
- Prints one JSON object, never connects, starts no child. Existing members and their meaning stay: `root_found` (true when the install directory resolved), `settings_valid` (true for defaults), `profile`, `hint`, `job_probe`, `synth`, `core`, `rmcp_version`, `supported_revisions`, `observation`, `invalid_records`. Exit 0, except bad arguments (exit 2, I3).
- New members: `root_error` (null or `InstallDir`); `settings_path` (the absolute path of the settings file used or, when there is none, that would be used; null when `root_error` is set); `settings_error` (null or the closed settings name of I5); `settings_detail` (null or the reason of I5, byte-equal to the text after `settings invalid: ` on the stderr line); `host` (`claude-code`, `codex` or null); `mode` (`G`, `H` or null when no valid settings resolved); `nested_code_mode` (Boolean: true when the nested Host Code Mode variable is `1` with effective mode G).
- When the install directory is unresolved the root is unknown and the file is not read: `settings_valid` false, `settings_error`, `settings_detail` and `settings_path` null. `profile` is the object of a version 1 or 2 profile and null otherwise. For version 3 the observation reads the newest record with the same label and mode, whatever its client category, and adds `host` (the record's category) to `observation`; version 1 and 2 keep their matching rule and read no record under a version 2 policy.

**I8 Hint and client name.**
- **P-4:** in a version 3 start, `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` with effective mode G does not refuse: `hint` is `contradiction`, `doctor.nested_code_mode` is true and `serve` writes one fixed stderr warning line and proceeds. A client name that differs from the `--host` value is never refused: the record's category counts it (`other` or the other Host), the request proceeds, and `doctor` reports it through `observation.host`. Without `--host` no name is expected. Version 1 and 2 profile starts keep the refusals of §10.3 and the identity vectors unchanged.

**I9 Records.**
- Location `<root>\records\<UTC time>-<pid>.json`; the schema, caps and write rules of §10.11 are unchanged. The writer creates `records` when absent (the root itself exists, I2). The unit of retention is one record **file**: a process's file named `<time>-<pid>.json` (its versions replace it in place), ordered by name, which is the first-publication time doctor already uses.
- At `serve` start, after the settings load and before the first publication, the Gateway keeps the newest 100 names matching the record-name grammar of `doctor::name_time` and deletes the older ones with their `<name>.tmp`, each deletion best effort. Other names, links and directories are neither counted nor touched, a failure never refuses the start, and the sweep runs whether or not `record` is true. `doctor` never deletes. With the new process's own file the directory holds at most 101 record files until the next start.

**I10 Core and G `run_code`.**
- The core is started from `<install dir>\codemode.exe` (`CoreLaunch::Exe(install dir)`) with the same suspended creation and Job check. A missing or non-regular core ends the run through the existing path with the closed code `VerificationFailed`; no new code is added to §10.8.
- Until P2 the core still derives the repository root from its own path, so after P1 `run_code` ends with an explicit error everywhere, the development clone included: `VerificationFailed` when no core sits next to the Gateway, and the existing result for a copied core that exits before `hello`. No regate, relay Host smoke or release runs between P1 and P2; `scripts/regate.ps1` (its `native_g` release step) is not adapted here and is revisited by P2. The real-core tests stay ignored and NOT_RUN.

**I11 Versions 1 and 2.**
- Their parsers, grants, Learn selection, vectors and synthetic tests are unchanged and read from `<root>\settings.json` with `--profile`. Their removal is P4.

**I12 Lasting text.** The contract passages listed under *Contracts changed*, and both READMEs, are updated in the build commit in the house style, with no copy of this change's text.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Gateway commands | the three commands of [AGENTS.md](../../../AGENTS.md) | the Gateway workspace | exit 0, every `test result` 0 failed, ignored count = base minus the ignored tests the plan deletes, and no test newly ignored | a weakened or deleted check other than I6's |
| Start from an install directory (I1, I2) | `tests/install.rs` `serve_starts_from_a_plain_install_dir` | built gateway and synth copied by `Install` into `<tmp>\bin\`, no `Cargo.toml` or `.local`, no settings file in `<tmp>`; `serve --host claude-code`, `initialize`, `tools/list`, EOF | the G discovery tools; exit 0; `doctor`: `root_found` true, `root_error` null, `settings_path` equal to `<tmp>\settings.json` with `<tmp>` canonicalized and its verbatim prefix dropped | a read of `.local`, the real install or state, or a marker; a file created by `doctor` |
| Missing file = defaults (I5) | `tests/install.rs` `a_missing_file_equals_version_3_defaults` | `doctor` with no file, then with `{"version":3}` | identical JSON; `settings_valid` true; mode `G` | `settings_error` set |
| Invalid-file reasons (I5, I7) | `tests/install.rs` `each_invalid_file_gives_its_reason` | one case per row of I5: directory at the path, 65537 bytes, malformed, duplicate member, unknown member, wrong type, unsupported value and version, version 1 without `--profile`, version 3 with `--profile`, no file with `--profile`; values contain a canary string | `serve`: exit 2, empty stdout, the exact stderr line; `doctor`: `settings_valid` false, the closed `settings_error`, `settings_detail` equal to the stderr reason, exit 0 | the canary, any key or value, an OS message in either output |
| Host and mode resolution (I4) | `settings.rs` unit `effective_mode_rows` | the table: none; `mode` H; `hosts.codex.mode` G under `mode` H, with and without `--host`; an absent Host entry; `record` omitted | the I4 results; `record` true | a `hosts` entry used without `--host` |
| Arguments (I3) | `start.rs` unit `args_accept_only_the_forms` | the two commands with and without `--host` or `--profile`; both flags, repeats, a missing or unknown value, extra arguments | accepted forms parse; the rest give `Usage` and the exact line, exit 2 | `--profile` in the usage line |
| Versions 1 and 2 still pass (I11) | the existing suites in `authorization`, `lifecycle`, `doctor`, `learn`, `modes`, `results` and the vectors | their files under `<root>\settings.json` with `--profile` | unchanged results except the setup helpers and the additive doctor members of I7; `git diff` of `tests/vectors` empty | a changed vector, a removed or weakened assertion other than I6's |
| Account proofs removed (I6) | search | `rg -n -w -e SettingsOrigin -e SettingsLink -e SettingsMissing -e RootLink -e RootLayout -e HoldDirectory -e Pinned -e refuse_links -e root_from_exe -e read_policy_between -e matches_process crates/codemode-gateway`, and `rg -n "image:" crates/codemode-gateway/src` | no match; no `Boundary` field `image` | the tests of the deleted proofs kept as ignored or commented |
| State root (I2) | `root.rs` unit `state_root_rows`; searches | executable directories `<t>\bin`, `<t>\BIN`, `<t>\bin\bin` and `<t>\other`; `rg -n -e LOCAL_CODEMODE_TEST_HOME -e SHGetKnownFolderPath -e Win32_UI_Shell -e Win32_System_Com -e home\.rs crates/codemode-gateway`; search of tests for `Command::new` on the built gateway | `<t>` for the first two, `<t>\bin` for the third, `<t>\other` for the last; no match; every spawn starts an `Install` copy | an environment variable, the working directory or a Known Folder call in the resolution; a new `unsafe` or `windows` feature; a test that starts the built Gateway outside an `Install` root |
| Hint and client name (I8) | `tests/install.rs` `version_3_warns_and_observes` | `serve --host codex` with the variable `1` and a G file; `initialize` with `clientInfo.name` `claude-code` | proceeds; one stderr warning; `doctor.nested_code_mode` true; the record's category `claude-code`; `observation.host` reports it | a refusal; a value in the warning |
| Records pruned (I9) | `record.rs` unit `prune_keeps_the_newest_100`; `tests/install.rs` `serve_prunes_old_records` | 105 record-named files, 3 other names, one link; a `serve` start and EOF | after the unit: the 100 newest names remain, the other names and the link untouched; after the start: those 100 plus the process's own file | a deletion outside the grammar; a refused start |
| Core path (I10) | `tests/install.rs` `run_code_without_a_core_is_an_error`; `doctor.rs` `core_check_rows` | G `serve` from an install directory without `codemode.exe`; `run_code` | the `VerificationFailed` result, the Gateway stays up; `core` `missing`, `present`, `link` for none, a file, a junction at the leaf | a start refusal; a core search outside the install directory |
| Preservation | `git diff` against the base | paths outside the Gateway workspace and the listed documents | empty (the core, sandbox, Worker, protocol, root `Cargo.toml` and `Cargo.lock`); the Gateway `Cargo.lock` unchanged | a new crate or lock entry |

No row is a live, Native or real-Host check; each such item is NOT_RUN.

## Contracts changed

The build commit updates, and replaces rather than appends to, these passages (line numbers at `67e3db3`; the text is the owner):
- [gateway §1](../../specs/gateway.md#1-execution-modes) (lines 25 and 27): the mode setting and the clientInfo refusal read as I4 and I8 for version 3.
- [§10.1](../../specs/gateway.md#101-terms-and-boundaries) (180): "root" becomes install directory and state root.
- [§10.2](../../specs/gateway.md#102-settings-profiles-and-registration): the root rule, the file location, the missing-file refusal and the format text; the version 1 schema stays as the legacy format.
- [§10.3](../../specs/gateway.md#103-start-mode-hints-and-host-identity): commands, the `serve` order, the G-and-`1` row and the Host identity rule, for version 3.
- [§10.6](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection) (302–312, 334): the synth location and the image-proof sentence.
- [§10.10](../../specs/gateway.md#1010-doctor) and [§10.11](../../specs/gateway.md#1011-local-records-and-the-host-smoke): the doctor members, the state location, the default and the retention of I9.
- [§11.2](../../specs/gateway.md#112-process-chain-and-relay-transport) (538) and [§11.11](../../specs/gateway.md#1111-records-doctor-and-the-nesting-diagnosis): the core path and the nesting diagnosis.
- [§12](../../specs/gateway.md#12-m3-exact-synthetic-authorization-contract) intro (1001), [§12.1](../../specs/gateway.md#121-scope-precedence-and-versions) (the versions), [§12.2](../../specs/gateway.md#122-settings-origin-and-format-selection) (replaced by the load, selection and refusal rules of I5), [§12.3](../../specs/gateway.md#123-version-1-compatibility-and-version-2) (1029), [§12.4](../../specs/gateway.md#124-launch-trust-profile-and-hint-authority) (1061, the hint rule), the `Registration and profile` row and the Learn note (1096) of §12.6, [§12.8](../../specs/gateway.md#128-child-launch-and-image-proof) (the version 2 image proof); [§13.10](../../specs/gateway.md#1310-evidence-and-what-does-not-exist) if its "trusted settings path" wording names the removed file.
- [workspace](../../specs/workspace.md) §2 (the proof queries named in the `spawn.rs` `unsafe` sentence at line 75, the `windows` features at lines 81 and 90 and the feature boundary item: the two proof features go if unused; no `unsafe` exception or feature is added) and §3 (line 121, where Gateway settings and records live; `.local/` keeps evidence only).
- [conformance](../../specs/conformance.md) §8: rows N10-01 `settings_origin` and N10-09 `object_binding`, and every selector or note that names the origin proof, `PrivateRoot` or the root layout (found by search in the build).
- [README.md](../../../README.md) (lines 9, 23–26 and 45) and [README.ko.md](../../../README.ko.md) (the same passages), in the same commit.
- [D-17](../../specs/decisions.md#d-17) links to the final spec by commit permalink at closing, as the other entries.

## Preservation

The core CLI, sandbox, Worker and protocol, the root workspace and its lock; the relay, IPC and §11 frame contracts; MCP generations, golden vectors and the Learn vectors; the version 1 and 2 policies and grants; the 64 KiB cap and strict parse; the Job and suspended-creation checks; the record schema and caps; the ignored-test set (base count, and no test newly ignored). Checks: the `git diff` rows above and the three Gateway commands.

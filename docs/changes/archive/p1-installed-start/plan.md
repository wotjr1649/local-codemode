# Plan: P1 installed start
Status: draft

## Goal

Build the [spec](spec.md) in the Gateway workspace, step by step, each step ending on a compiling tree, then update the lasting text. This draft ends at documents; approval grants no build, commit or push.

## Files and order

Paths are under `crates/codemode-gateway/` unless they start with `docs/` or `README`. Every step ends with `cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all` and its own check; the full commands run at step 8.

1. **State root (I2).** `src/root.rs`: add the pure `state_root(install: &Path) -> PathBuf` (the parent when the final name is `bin`, ASCII case-insensitive, else the directory itself) and its unit test `state_root_rows`. No new module, `unsafe`, `windows` feature or crate. Check: `cargo test --locked @gw --lib root`; `git diff --exit-code crates/codemode-gateway/Cargo.lock`.
2. **Install directory, state paths and the proof removal (I1, I6, I11).** One step, four parts, each ending in `cargo check --locked @gw --workspace --all-targets`:
   1. `src/root.rs` becomes `install_dir_from_current_exe` (canonical parent, verbatim prefix dropped) and `is_link`; delete `root_from_exe`, `root_from_current_exe`, `refuse_links` and their six tests, add two (`install_dir_is_the_exe_parent`, `no_marker_is_read`). `src/run.rs`: `core_path(install)` = `install.join(CORE_EXE)`, `CoreLaunch::Exe(install)`, drop `image:` at `:109` and `:2275`; `src/doctor.rs`: `check_core(install)` = leaf `check_synth`; `src/main.rs`: remove `exe_dir`, pass the install directory to `Launch::Exe` and `CoreLaunch::Exe`.
   2. `src/spawn.rs`: delete the object-proof code (`Pinned`, `inspect`, `access`, `operator`, `trusted`, `final_name`, `HoldDirectory`, `read_policy_between`, `matches_process`, the image comparison in `guarded_start`, `Boundary.image`) and the imports they alone use; delete its tests at `:1534`, `:1555`, `:1587`, `:1625` and change the test at `:1664` (no `image: true`). `src/downstream.rs`: `:601` and `:691` lose `image`; remove `exact()` if unused. `Cargo.toml`: remove `Win32_Security_Authorization` and `Win32_Storage_FileSystem` if nothing uses them any more; clippy and the build confirm it, and `Cargo.lock` stays unchanged.
   3. `src/settings.rs`: `Configuration::load(root: &Path, …)` reads `<root>/settings.json` with one capped plain read (`MAX_SETTINGS_BYTES`+1) and the existing `decode`; `load_between` and its seam go. `src/record.rs`: `RECORDS_CHAIN = ["records"]`, `records_dir(root)`, the writer creates `records\` when absent. `src/start.rs`: drop `RootLayout`, `RootLink`, `SettingsLink`, `SettingsOrigin`; add `InstallDir`, `SettingsUnreadable`; messages and the message test follow. `SettingsMissing` stays one more step (the loader still refuses a missing file here). `src/main.rs` computes `state_root(install)` once and passes it on.
   4. Tests: new `tests/support/install.rs` (`Install::new(case)`: a `PrivateRoot` that is the state root and holds `bin\` with copies of the built Gateway and synth, `write_settings` (writes `<root>\settings.json`), `command(args)` that nulls stdin; no environment variable and no build-kind check); `tests/support/private_root.rs` loses `HoldDirectory` (field, parent pin and `verified` flag): `Drop` keeps the `uncertain` guard and otherwise always uses `remove_dir_all` with the same retry; `tests/support/synth.rs` loses the `Cargo.toml`/`.local` layout. Move every root helper onto them (table below). Delete `tests/settings.rs:274` (junction), `tests/authorization.rs` `settings_origin` (`:144`) and `object_binding` (`:465`) with their `junction` helper if unused; change `tests/settings.rs` `load_refuses_missing_file_and_directories` (`:248`) to the still-refused cases.
   Check: `cargo test --locked @gw --workspace --no-fail-fast` passes with the version 1 and 2 suites unchanged in meaning.
3. **Settings version 3, forms and refusals (I3–I5, I7 names).** `src/start.rs`: `Args` gets a `Selector` (`Profile(name)`, `Host(Option<Host>)`), the new usage line, `Refusal { error, detail }` and the stderr formatter; `Finish.line` and `main.rs` carry an owned string. `src/settings.rs`: position-aware `decode` (line and column from `serde_json`; first confirm in a unit test that the duplicate error carries the parser's position, else report the member path), the version 3 schema with path-named reasons, `Form`, the defaults, `effective_mode`, the version 3 registration (I4), `record` default; remove `SettingsMissing`. `Profile.host` becomes `Option<Host>` (`broker.rs`, `server.rs`, `tools.rs`, `downstream.rs`, `run.rs` and test constructors; version 1 and 2 always `Some`). Tests: `start.rs` `args_accept_only_the_forms` (replaces `args_accept_only_the_two_forms`, `:177`) and `messages_are_fixed_single_lines` (`:256`); `settings.rs` `effective_mode_rows` and the version 3 rows; new `tests/install.rs` with `serve_starts_from_a_plain_install_dir`, `a_missing_file_equals_version_3_defaults`, `each_invalid_file_gives_its_reason` (its `doctor` half waits for step 4).
   Check: `cargo test --locked @gw --lib`, `--test settings`, `--test install`.
4. **doctor, hint and client name (I7, I8).** `src/doctor.rs` (`Inputs` gets the root error, the settings error and detail, `settings_path`, host, mode and the `nested_code_mode` Boolean; `build_for`; the version 3 observation rule and `observation.host`); `src/main.rs` doctor path; `src/start.rs` (`enforce_hint` and `check_client_identity` take whether the start is a profile start: version 3 warns and observes); `src/server.rs` (`:154`, `:726`: version 3 never refuses a name and still records the category); `tests/doctor.rs` golden object (`:340`) and the `Err(StartError::RootLayout)` row (`:362`); `tests/install.rs` `version_3_warns_and_observes`, the doctor half of `each_invalid_file_gives_its_reason`.
   Check: `cargo test --locked @gw --test doctor --test install --test modes --test generations`.
5. **Records (I9).** `src/record.rs` `prune(dir)` (grammar from `doctor::name_time`, newest 100, best effort, `is_link` skip); `src/main.rs` calls it after the settings load; `tests/record.rs` `TestRoot` becomes a state root (`records\` only; its junction cases keep their meaning) plus `prune_keeps_the_newest_100`; `tests/install.rs` `serve_prunes_old_records`.
   Check: `cargo test --locked @gw --test record --test install`.
6. **Core path (I10).** `tests/install.rs` `run_code_without_a_core_is_an_error`; `tests/doctor.rs` `core_check_rows` replaces `a_junction_on_the_core_path_is_refused` (`:469`); `tests/relay_exe.rs` and `tests/native_g.rs` (all ignored) move to `Install` and the state paths so they compile; they stay ignored and are not run. `scripts/regate.ps1` (its release `native_g` step) is not adapted; P2 revisits it.
   Check: `cargo test --locked @gw --test install --test doctor`; `cargo test --locked @gw --workspace --no-run`.
7. **Lasting text (I12).** The passages under the spec's *Contracts changed*: `docs/specs/gateway.md`, `docs/specs/workspace.md`, `docs/specs/conformance.md`, `README.md`, `README.ko.md`; `docs/specs/decisions.md` (the D-17 link, at closing only). Check: link and anchor check by search, English in specs and README, Korean README updated in the same diff, and a search of the touched documents for the removed names (`root_from_exe`, `SettingsOrigin`, `.local/config/gateway.json`) shows only history text.
8. **Full run and review.** The three commands below, the searches and `git diff` rows of the spec, then an independent review of the diff against the spec and the AGENTS.md boundaries.

**Root-dependent tests and how each keeps passing** (found by searching `tests/` and `src/` for `core_path`, `Cargo.toml`, `.local`, `target/gateway`, `test-roots`, `CARGO_BIN_EXE`):

| Test file | Today | After |
|---|---|---|
| `tests/authorization.rs` `Root` (`:59`–`:141`, `Root::install`) | `PrivateRoot` with `Cargo.toml`, `.local/config`, exe copies at the Gateway layout | `Install`: `bin\` with copies, settings at `<root>\settings.json`, `--profile` |
| `tests/lifecycle.rs` (`:68`–`:90`, `:394`, `:562`) | same, plus `.local\gateway` file for the record-failure case | `Install`; the record-failure file is `<root>\records` |
| `tests/learn.rs` (`:83`–`:90`), `tests/learn_live.rs` (`:18`, `:26`, `:51`; the ignored driver, the marker and the `learn_root_passes_doctor` test) | root with `.local/config/gateway.json` | `Install` with the same fixed `SETTINGS` bytes at the state path; the marker stays `.local/learn-first-contact.authorized` in the repository (development evidence, not product state); the driver stays ignored and unrun |
| `tests/record.rs` (`:31`, `:284`, `:307`, `:354`, `:433`), `tests/doctor.rs` (`:34`, `:273`, `:289`, `:469`) | `target/gateway/test-roots/<case>/.local` | a state root under a unique test path (`records\` only); the legacy-location cases (`.local/runs/gateway`) are dropped with their meaning (no such location after P1) |
| `tests/downstream.rs` (`:925`–`:942`, `:990`, `:1032`), `tests/support/synth.rs` (`:70`), `tests/generations.rs` (`:1009`, the `keep` case) | synth copy at the AC-10 four-level layout with `Cargo.toml` and `.local` | synth copy in a plain directory; `Synth::remove` and the `keep` test drop the `ancestors().nth(4)` rule |
| `tests/relay_exe.rs` (ignored), `tests/native_g.rs` (ignored) | real core at `<root>\target\…\release\codemode.exe`, `.local/runs` and records in the repository | `Install` with a core copy at `<install>\codemode.exe`; records under the test root. They compile and stay ignored; the real core still needs the repository root until P2, so they are NOT_RUN and P2 revisits them |
| `tests/support/private_root.rs`, `bounded.rs`, unit tests of `spawn.rs`, `tests/spawn_handles.rs` | `HoldDirectory` pins the fixture root | a plain unique directory; `uncertain` guard unchanged, cleanup always `remove_dir_all`; `spawn_handles.rs` does not use root helpers |
| Unit tests in `run.rs`, `downstream.rs`, `server.rs`, `broker.rs`, `tools.rs` that build `Profile` or `Boundary` | struct literals | gain `host: Some(..)`; no `image` field |

## Git

Base `67e3db3` (the P0 record; `crates/codemode-gateway` is unchanged since `df098b3`). Design branch `design/p1-installed-start`, documents only, nothing staged. Build branch `feat/p1-installed-start` from the approved design commit, in the repository worktree. Commit and push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Build and test use fixed synthetic inputs, `CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0`, `GIT_OPTIONAL_LOCKS=0` in the command process only. Step 1 adds no crate: a `Cargo.lock` change stops the build for owner review.
- Tests start only copies of the built Gateway and synth placed by `Install` under a root the test owns (the root is computed from the copy's own path); no test reads or writes the real install or state, or starts the core, a Native Worker, a real MCP server or a Host.
- Record before step 1: the base counts of passed and ignored tests per `test result` line.

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). Use pwsh 7.

```text
cargo fmt --all -- --check                         (root workspace; only if root files changed: expected none)
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

Expected: each exits 0; every `test result` line shows 0 failed; the ignored count equals the base; the normal count changes by the deleted and added tests the plan lists. Then the search and `git diff` rows of the spec's acceptance table, with the stated expectations. The root workspace commands of AGENTS.md run only if a root file changed, which the plan does not expect.

## CI

None: the repository has no workflow. The required checks are the commands above, run locally before review and again on the final tree.

## Risks

- Deleting about a dozen account-proof tests removes coverage on purpose (D-17); the criteria require that no other test is removed or weakened, which the review checks against the list above.
- `Profile.host` as `Option` touches many literals; a missed site fails to compile, not silently.
- A refused-start reason could leak a value if built from parser text; the canary row guards it, and reasons are built only from the closed templates.
- The prune could delete a live Gateway's record file when more than 100 exist; that process then prints its one fixed write-failure line and keeps running (§10.11).
- Removing `Win32_Security_Authorization` and `Win32_Storage_FileSystem` if unused (P-5) changes the reviewed feature set; the lock must stay unchanged, and `workspace.md` §2 records the final features.
- Undo: revert the build commit. No effect leaves the working tree; the real home and install are never touched.

## Dependencies

Owner decisions: design approval, the build, commit and push. The D-17 permalink waits for the merge. Later phases (P2 core and sandbox) depend on this one for the install and state layout; P2 keeps settings, records and run directories unreachable to the Worker when the state root is the install directory itself (spec I2).

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/p1-installed-start/verification.md`, progress in `.work/p1-installed-start.md`, raw output in `.local/`. Not opened or created by this draft.

## Decided

Owner (2026-12-18): the P1 scope and the items of plugin-redesign decisions 1–12 as restated in the spec. Owner-approved 2026-12-18 with this design: P-2 to P-6 of the intent (P-1 withdrawn, P-5 replaced by the state root computed from the executable's path), the version 3 registration of I4, the `VerificationFailed` result for a missing core, the retention unit and sweep rule of I9, `Install` as the one test layout helper, and `settings_path` in `doctor`.

## Rejected alternatives

- A profile lookup (a Known Folder call, or `USERPROFILE`, `HOME` or `LOCALAPPDATA`): the call needs `unsafe` and two `windows` features, and the variables can be set by a launching configuration and so redirect the settings (R-08); the executable's own path needs neither.
- A test-home environment variable in any build: lets the environment redirect the product's state; tests isolate by their own root instead.
- Keeping `Pinned` for tests only: it is the account proof; the fixtures need only a plain directory.
- A new closed code for a missing core: widens the §10.8 set for a state that ends at P2.
- Pruning in `doctor` or only when `record` is true: `doctor` stays read-only, and old files must be bounded whatever the flag.

Results go to the PR body or the report, never here.

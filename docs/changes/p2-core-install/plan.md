# Plan: P2 core and sandbox on the install layout
Status: draft

## Goal

Land [spec](spec.md) items K1–K14 on a build branch in small steps, each with its own check, then run the owner-approved Native list on this PC. Intent: [intent](intent.md). The proposals P2-1 to P2-11 and the AGENTS.md edit are owner-approved 2026-12-18.

## Files and order

Line numbers are hints; the build verifies them. Search first, then edit: `rg -n -e repo_root -e gate:: -e stale_latch -e "\.local" crates/codemode-sandbox crates/codemode-cli crates/codemode-worker crates/codemode-gateway/tests`.

1. **State root and path moves (K1, K2, K10 paths).** Sandbox `windows/mod.rs`: new pure `install_dir()` and `state_root()` (`process::image_path` of the current process, canonicalized, verbatim prefix dropped; `bin` rule) and unit `state_root_rows`; `windows/gate.rs`: delete `repo_root`, `release_root`, `reparse` use for the root. Callers move from `repo_root().join(".local")…` to `state_root().join("runs")`: `control.rs` (`RUNS`), `launcher.rs` (`diagnostic_path`, `fail`), `policy.rs` (`app_writable_path`, `run_dir_grants_ok`, `deny_list_path`, `write_deny_list`), `runs.rs` (`open_runs_dir` opens the root, then `runs`), `mod.rs` (`ace_paths`). CLI: `latch.rs` `Dir::runs`, `broker.rs` `Registration::load` (file `<root>\mock-broker.json`), `run_code.rs` `execute`, and the path builders of `conformance.rs` (about `:1830–1880`, `:3799–3830`, `:4006`, `:4512`, `:5695`; `bits`, `proofs`, `runs`). Worker `native_fixture.rs`: the suffix constants (`:301`, `:648`) become `\runs\{id}` and `\bits\{id}\bits-w.tmp`, with their rows (the old forms are now refused). The first writer creates `runs` under the existing root; nothing creates the root. `policy::worker_image()` and `readonly_paths` take the Worker path from `install_dir()` (one canonical string for `readonly0`, K3 and the state root).
   Check: `cargo test --locked -p codemode-sandbox --lib`, `-p codemode-worker`, `-p codemode-cli --bins`.
2. **Remove the gate (K4, K5, K11).** `windows/gate.rs` keeps `sha256`, `hex`, `drive_types`, the image lock (`open_images`, `lock`, `HeldImage` with its file ID, `path_file_id`; hash computed only when the backend was made by `WindowsBackend::conformance()`), the drive observation and a compiled `TESTED_DRIVE_KINDS` (a lettered drive of another kind refuses at `probe` with `MissingCapability`, P2-11) and deletes the table, `Key`, `Row`, `probe`'s row half, the stale latch and `ProbeFacts`'s row fields. `windows/mod.rs`: drop `row`, `reread`, `stale_latch_write_failed`, `Reread`, `reread_verdict`, `record_stale`, `row_verdict_sha256`, `REREAD_BUDGET`; `credit` loses its row token argument (K4: nine credited for the P0 policy when supervised and `mxc_ok`, the per-run four for the conformance policy); the backend's former `gate_row` becomes the image-lock and drive observation without a row. `WindowsBackend::capabilities` drops its `is_supported()` condition. `supervisor.rs`: `probe_with` calls the host check only for `probe_conformance`. Crate `policy.rs`: `admit` and `credited` lose `row` and `needs_row`; `lib.rs` exports. `tests/policy_contract.rs`: remove the row rows; add `admit_needs_no_row`, `probe_ignores_the_os_build` `conformance_probe_keeps_the_os_check`; the search `rg -n is_supported crates/codemode-sandbox/src/windows/mod.rs` finds no call in `capabilities`. `windows/gate.rs` unit `drive_kind_rows` on the pure `drive_kinds_ok(drives, TESTED_DRIVE_KINDS)` (applied by the P0 probe only, not the conformance probe). CLI `run_code.rs`: `admitted` and `admit_on` lose the stale closure.
   Check: `cargo test --locked -p codemode-sandbox` (lib and `policy_contract`), `cargo clippy --locked --workspace --all-targets -- -D warnings` compiles every caller.
3. **Per-run deny list and the K3 refusal (K3, K6).** `policy.rs` (windows): `SubtreeScan::deny_list()` returns modifiable, unreadable, refused and reparse paths, sorted and unique; `state_root_clear(root, reopened)` pure function; `listed_scan`, `project_entry` and the `reopened_roots(None)` re-read removed when nothing else uses them. `windows/mod.rs` `prepare`: the K3 check first (before `run_dir_grants_ok`), then `subtree_dacl_scan_until(probe time + prepare deadline)` (the instant `prepare_expired` checks at spawn): `WindowsBackend` records its own `now()` when the probe calls it and scans until that value plus the prepare deadline; the `Backend` trait is unchanged; a pure `scan_verdict(result)` maps every incomplete outcome to `Fault::NotEnforceable`; the list is stored for `spawn_fixed_worker` as today. Tests: `deny_list_has_the_four_lists`, `scan_verdict_rows`, `state_root_clear_rows`; the existing verdict-hash test stays for the report field.
   Check: `cargo test --locked -p codemode-sandbox --lib`.
4. **Run locks and orphan cleanup (K7, K8).** `latch.rs`: move `running_since` from `doctor.rs`; new `admission(store, lookup, dir_exists)` returning the blocking names and the ended locks to release; `current()` uses it. `run_code.rs` `admitted` and `admit_on` keep their shape. `relay.rs` and `run_code.rs` start: `clean_stale_runs()` once, after validation and before admission; release removes only ended locks whose `<root>\runs\<RUN_ID>` is absent. Tests: `admission_by_owner_state` and `cleanup_runs_before_admission` on the `Mem` store; the existing run-lock rows keep passing.
   Check: `cargo test --locked -p codemode-cli --bins`.
5. **doctor (K9).** `doctor.rs`: remove the row, hashes, `staleGateRow` and `subtreeRecheck` (`Recheck`, `recheck`, `stale_verdict` and their tests); add `stateRoot`, `stateRootOk`, `denyScan` (with `reparse` and the `TooLarge`/`Unreadable` mapping) and the drive-kind check; verdict order. Tests `host_support_rows`, `report_members`.
   Check: `cargo test --locked -p codemode-cli --bins`.
6. **Conformance harness (K10).** `conformance.rs`: remove the `row` object, `gate_table_sha256`, B-05 recheck, stale fields, `ROW_EXCEPTIONS` and their rows; keep `same_images`. K14 (owner 2026-12-18): compiled tables of controls (`FILE_CONTROLS`), residuals (`RESIDUALS`) and excluded sub-items replace the removed exception code; the report gains the always-printed `residual` field; the excluded reap and injection sub-items move from the blocked list to `limitations`. `tests/native_conformance.rs`: `RELEASE` points at the staged `bin` copy (`.local/native/bin/codemode.exe`), `MANIFEST` stays; still ignored.
   Check: `cargo test --locked -p codemode-cli --bins`; `cargo test --locked -p codemode-cli --test native_conformance --no-run`.
6a. **Snapshot aid (K12).** `crates/codemode-cli/tests/fixtures/residue-snapshot.ps1` takes `-StateRoot PATH` and reads the SDDL of `PATH`, `PATH\runs`, `PATH\bin`, `PATH\bin\codemode.exe` and `PATH\bin\codemode-worker.exe` and the names under `PATH\runs`, instead of the fixed repository paths; `-Out` stays under the repository `.local`. `native_g.rs` passes its `Install` root. The script gets the conformance §2 static review again before V4.
   Check: a parse check and a run against a synthetic empty root under `.local` (no product process).
7. **Gateway ignored tests (K12).** `crates/codemode-gateway/tests/native_g.rs`: delete `pre_row_refusal` and the `native-g` profile; `fixed_fixtures_end_to_end` starts the Gateway from an `Install` copy with the real core and Worker beside it and default version 3 settings; paths from `state_root`; its snapshot calls pass the `Install` root to `residue-snapshot.ps1 -StateRoot`. `relay_exe.rs`: `test_root` copies the Worker too; `run_lock_refuses_after_restart` becomes the two K7 cases. Both stay ignored.
   Check: `cargo test --locked @gw --workspace --no-run`, then the Gateway three commands.
8. **Delete the regate tooling and edit AGENTS.md (K12).** `scripts/regate.ps1`, `docs/specs/regate.md`; remove every link to them, conformance C-24 to C-27 and the C-25 field notes. In the same commit, AGENTS.md (owner-approved 2026-12-18): the table row "Windows isolation, gate rows, regate" loses "gate rows, regate" and the `regate.md` link and keeps native-gate and conformance.
   Check: the search row of the spec; no link to `regate.md` remains in AGENTS.md, the specs or the READMEs.
9. **Lasting text (K13).** The passages under the spec's *Contracts changed*: native-gate, conformance, run-code, gateway, workspace, product and both READMEs; `decisions.md` at closing. Check: link and anchor search; English in specs and README, Korean README updated in the same diff; a search of the touched documents for `gate-table`, `stale-gate-row`, `regate`, `repo_root` and `.local/runs` shows only history text.
10. **Full run and review.** The root and Gateway commands below, the searches and `git diff` rows of the spec, then an independent review of the diff against the spec and the AGENTS.md boundaries.
11. **Native verification (owner-approved 2026-12-18).** After the build and the review, the list under *Commands and expected assertions*, in plan order, one step after another, stopping at the first unexpected result.

## Git

Base `b5c4106` (the P1 implementation; this design branch `design/p2-core-install` stacks on it, documents only, nothing staged). Build branch `feat/p2-core-install` from the approved design commit, in the repository worktree. Commit and push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Build and test use fixed synthetic inputs, `CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0`, `GIT_OPTIONAL_LOCKS=0` in the command process only. A `Cargo.lock` change in either workspace stops the build for owner review.
- Record before step 1: the passed and ignored counts per `test result` line of both workspaces.
- Automated tests start no core, Worker, Native Job or real MCP server and read or write no real install or state. Every Native step runs only against the staged copy `<repo>\.local\native\bin` (state root `<repo>\.local\native`), never the real install. No OS setting is changed.
- Native steps need: the build and the review done, a non-elevated session, no `codemode*` process, no `cleanup-uncertain*` name under the staged `runs`, and `tether --timeout SEC --` around every command.

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). Use pwsh 7.

```text
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

Expected: each exits 0; every `test result` line shows 0 failed; the ignored counts equal the base minus the ignored tests the plan deletes (`pre_row_refusal`, `run_lock_refuses_after_restart` replaced); the normal counts change by the tests the plan lists. Then the search and `git diff` rows of the spec table with their stated expectations.

**Native verification (owner-approved 2026-12-18 to run after the build and the review, in this order; every item NOT_RUN until its recorded run).** Support recheck first, the synthetic smoke Worker first, the staged copy under `.local\native\bin`, no OS setting change, a stop at the first unexpected result (residue, lock, unexpected process, mismatch), unrun items NOT_RUN. Owner-only actions inside it: reviewing and clearing the lock that V6 leaves.

- **V0 Preconditions.** The build and the review are done and recorded; the session is non-elevated; no `codemode*` process and no `cleanup-uncertain*` name exist.
- **V1 Build and stage (no Native creation).** The C-05 release build of `codemode-cli` and `codemode-worker`, and the Gateway release build; copy `codemode.exe` and `codemode-worker.exe` (and the Gateway for V8) to `<repo>\.local\native\bin\`; write their SHA-256 into the ignored manifest `.local/config/native-fixtures.json` `images` block with `Get-FileHash`. Expect: both images present; manifest `images` equals the staged bytes.
- **V2 Recheck this PC's support conditions (read only, no Worker).** `tether --timeout 60 -- <staged>\codemode.exe doctor --json`. Expect exit 0, `verdict` `Ready`, `host.supported` true, `stateRootOk` true, `denyScan.ok` true, every drive kind in the compiled set, no lock name. Record `denyScan.took_ms` and `denyScan.reparse` in the private evidence (the scan time on the P2 build, and whether this PC has any reparse entry). Anything else stops the list; V3–V8 are BLOCKED, never PASS. The evidence record keeps `stateRootOk` and `took_ms`, never `stateRoot`.
- **V3 Layout refusal (no Worker).** Copy the two images to `<repo>\.local\native-flat\` (not named `bin`) and run `run-code` with the `echo` fixture. Expect `PolicyNotEnforceable` at `Prepared`, no `runs` directory, lock or file created, no Worker process. Then remove `native-flat`.
- **V4 Synthetic smoke Worker.** `tether --timeout 60 -- <staged>\codemode.exe conformance --case smoke --manifest .local/config/native-fixtures.json`, the first Native creation, with `residue-snapshot.ps1 -StateRoot <repo>\.local\native` before and after. Expect exit 0, verdict `matched`, Ready observations all true, reclamation `verified`, the snapshots equal.
- **V5 Named cases, in the conformance §3 order, snapshots before and after each:** `file-canary` (the per-run list, the `ro` junction and hard-link rows; it does not show a denied reparse entry), `ipc-handles`, `cancel-timeout` (`--timeout 180`), `crash`, `concurrent-isolation` (two Workers, cross-open refused). Expect every case `matched` under the K14 classification (the N-02 controls allowed, every assertion denied), with residual items listed in `residual` (for example `ac-open-pipe` in `ipc-handles`), reclamation `verified`, no residue.
- **V6 Locks and lifecycle.** `child-deny-launcher-exit` (leaves its lock by design; the owner reviews and clears it), then `lifecycle-fault` (`--timeout 420`; only after the lock is cleared and the snapshots are clean; its by-design last-sample residue is cleaned by the next start's orphan cleanup, shown here on a real directory). Expect each `matched` under K14, with the reap and the injection sub-items listed in `limitations`, not as blocked.
- **V7 One `run-code` run.** `echo` with `<root>\mock-broker.json` permitting only `mock/echo`, its SHA-256 recorded first. Expect `completed`, cleanup `verified`.
- **V8 Gateway end to end from the installed layout.** The staged Gateway, core and Worker in one `bin`; `cargo test --locked @gw --release --test native_g -- --ignored --exact fixed_fixtures_end_to_end` and the adapted `relay_exe` lock cases that create a Worker. Expect the fixture results of gateway §11, cleanup `verified`, no residue, and an ended planted lock with no directory released at the next run.
- **V9 Record.** Each step PASS, FAIL, BLOCKED or NOT_RUN in the ignored `artifacts/p2-core-install/verification.md` with redacted summaries and hashes; the plan never holds results.

## CI

None: the repository has no workflow. The required checks are the commands above, run locally before review and again on the final tree.

## Risks

- Named residuals (K14): service-mediated requests through WinHTTP PAC and WebDAV (native-gate §8 (7); the class MXC #1666 and #1930 describe) and an OS or third-party named pipe open to ALL APPLICATION PACKAGES (`ac-open-pipe`). A `matched` case with a residual item says nothing about those routes: the observation is listed, never counted as evidence that the route or the pipe is closed.
- Removing the row removes the per-run token-set equality, the drive-type set and the image-hash checks; decision 5 accepts this. The fixed token allow lists, the per-run observations, the compiled drive-kind set (P2-11) and the per-release full conformance (P5) are the replacement. Until P5 the evidence is this PC's V-list only.
- The per-run scan is unmeasured on ordinary PCs (named limit); V2 measures it on this PC with the P2 build. If it does not fit the 10 s window, runs refuse (fail closed) and the owner picks a remedy before release.
- Named limit: whether PSEC enforces, refuses or follows a denied entry that is a link is shown by no P2 case. A reparse entry that is not a link is denied too, so a Worker-loaded file with such a tag stops the Worker on that PC (fail closed); V2's `reparse` count shows this PC.
- Cross-session concurrency: after K7 a live relay lock no longer blocks, so Workers of different Host sessions run at once. `concurrent-isolation` (two Workers, cross-open refused) runs in V5 after `crash`, in conformance §3 order.
- An ended relay lock is released on the word of kill-on-close and the orphan cleanup, without a re-check of AppContainer ACEs or keys (decision 10); doctor still lists every lock.
- The Worker image changes (suffixes), so earlier Native evidence is history, not reusable (native-gate E-06).
- Demotion is unchanged by P2; the elevated check runs in the P5 release conformance.
- A large mechanical edit of `conformance.rs`; a missed site fails to compile, not silently.
- Deleting `regate.ps1` removes its observer automation until P5; it stays in Git history. `residue-snapshot.ps1` is adapted, not deleted.
- Undo: revert the build commit. Native runs create AppContainer resources and `.local\native` files outside Git; reclamation is verified per case, `child-deny-launcher-exit` and `lifecycle-fault` leave residue by design, and the owner reviews and clears it; no Native effect is undone automatically.

## Dependencies

Design approval; the build, commit and push permissions. The AGENTS.md edit and the Native list are owner-approved 2026-12-18 (the list runs after the build and the review). The P1 implementation (the Gateway's install and state layout) is the base. The D-17 permalink waits for the merge. P3 (generated code) and P5 (release conformance, N-08, the elevated-Host check, drive-kind widening, `setup`) depend on this one.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/p2-core-install/verification.md`, progress in `.work/p2-core-install.md`, raw output under `.local/native/` (the staged copy, its `runs` and `proofs`) and `.local/`. Not opened or created by this draft.

## Decided

Owner (2026-12-18): conformance verdicts from documented semantics (K14: assertion, control, residual, excluded by design); the P2 row and decisions 1, 2, 5, 10 and 11 of plugin-redesign as restated in the spec; P2-1 to P2-11 with the reviewer's adjustments; the AGENTS.md table-row edit as part of this change; the Native list, to run after the build and the review in plan order.

## Rejected alternatives

- Keeping the gate table as an optional cache or as a doctor-only report: contradicts decision 5 and keeps the stale latch's failure mode.
- Denying the state paths when the root is the install directory (instead of refusing): needs a new deny-label form and leaves state inside the image directory; the refusal is smaller and safer (P2-2).
- Refusing a run on a link or odd-ACE entry, as the gate did: refuses on any PC with one such entry; denying is at least as strict (P2-3).
- A per-Gateway-session cache of the scan: new state and a stale-cache hazard; only if V2 shows the scan does not fit.
- Recording the AppContainer SID in the main lock to re-check and release it automatically: a new lock format and more code; later phase (P2-7).
- A shared crate for the root rule across the two workspaces: a new crate for six lines; both keep a test table.
- Keeping the row-gated exception rules as a compiled list that excuses failing sub-items: an exception that excuses a failure is evidence for nothing; controls, residuals and exclusions are classified up front instead (K14).
- Keeping `regate.ps1` with its row steps removed: mostly dead steps; P5 writes the release procedure (P2-9).
- Accepting untested drive kinds as a named residual risk instead of the compiled set: runs would proceed where root denial was never verified (P2-11).
- Running the seven fixtures and the elevated `echo` in P2: P2 changes only the registration path and the start-time lock decision, both covered by unit rows and V7; demotion is unchanged and the elevated check moves to P5.
- Running all fourteen conformance cases in P2: the untouched cases need the P5 release bytes anyway (P2-10).
- Locating the state by an environment variable for tests: lets a launching configuration redirect it (R-08); tests use a staged `bin` instead.

Results go to the PR body or the report, never here.

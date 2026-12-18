# Intent: P2 core and sandbox on the install layout
Status: draft

## Problem

[plugin-redesign](../plugin-redesign/intent.md) phase P2: after P1 the Gateway starts from an install directory, but the core (`codemode.exe`) and the sandbox still run only from the development clone, and a G `run_code` ends with an explicit error. Code facts are at `b5c4106`:

1. **Repository root.** `gate::repo_root` accepts only `<root>\target\x86_64-pc-windows-msvc\release\codemode.exe` with `Cargo.toml` and `.local` in the root, and refuses a link anywhere on the path. Run directories, locks, launcher diagnostics, the deny-list file, the Mock Broker file and the conformance evidence all live under `<root>\.local` (`control.rs`, `launcher.rs`, `policy.rs`, `runs.rs`, `latch.rs`, `broker.rs`, `conformance.rs`); the Worker's conformance fixtures check the suffix `\.local\runs\RUN_ID`.
2. **Gate row.** A P0 run needs a row in `.local\config\gate-table.json` keyed by the SHA-256 of both images and the exact OS build, with the lettered drive types, the Worker token set and the `deny_list` of the row. Per run the list is only re-read against the row (`gate::probe`, `WindowsBackend::prepare`); a difference writes `stale-gate-row` and refuses every later run. Most user PCs have no row.
3. **Per-run OS check.** `Sandbox::probe` refuses an unsupported build on every run, where decision 5 limits that check to `setup`, `update` and `doctor`.
4. **Locks.** Any name beginning `cleanup-uncertain` refuses every run (`latch::latched`), a live relay run's lock included, and the orphan cleanup of dead Hosts' run directories runs only inside conformance. With one state root per user, one stale run lock would block every repository.
5. **P1 leftover.** The state root can be the install directory itself (an executable outside a `bin` directory). The install directory is reopened read-only to the Worker (`readonly_paths`), so settings, records and run directories would then lie inside a reopened path (P1 spec I2).

## Outcome

A core and Worker installed in `%LOCALAPPDATA%\local-codemode\bin`, started by the installed Gateway, run a fixed fixture end to end with state in `%LOCALAPPDATA%\local-codemode`:
- The core and sandbox compute the install directory and the state root from the executable's own path by the rule of P1 (gateway I1, I2); no repository root, `Cargo.toml`, `.local` or path-wide link rule remains.
- No gate table, row, key, `stale-gate-row` or regate exists. A run proceeds when MXC reports PSEC and deny-path support, every lettered drive is of a tested kind (P2-11), the per-run observations hold and the Ready checks pass; otherwise it stops before payload.
- The deny list is computed per run from a read-only scan of the reopened paths, and every drive root is still denied per run.
- `doctor` reports the OS support verdict, the state root and the deny scan; the product start no longer re-checks the OS build.
- A relay run lock is judged by its owner process; a live one does not block other runs, and an ended one is released once the orphan cleanup has shown its run directory gone.
- A state root inside a reopened path refuses G runs before any file or Worker is created.
- Native verification of the sandbox on this PC is planned as an owner-approved list that runs after the build and review; every unrun item is NOT_RUN.

## Affected users and systems

The root workspace: `codemode-sandbox` (`windows/gate.rs`, `mod.rs`, `policy.rs`, `launcher.rs`, `control.rs`, `runs.rs`, `supervisor.rs`, the crate `policy.rs` and `policy_contract.rs`), `codemode-cli` (`latch.rs`, `run_code.rs`, `relay.rs`, `doctor.rs`, `broker.rs`, `conformance.rs`, `native_conformance.rs`, and the test aid `tests/fixtures/residue-snapshot.ps1`), and in `codemode-worker` only the path suffixes of `native_fixture.rs`. The Gateway workspace: only the ignored tests `native_g.rs` and `relay_exe.rs`. Removed: `scripts/regate.ps1` and `docs/specs/regate.md`. Documents: native-gate, conformance, run-code, gateway §11, workspace, decisions, product, both READMEs and the AGENTS.md table row (the spec lists each). No change to `codemode-protocol`, the Gateway's source or the IPC.

## Constraints

- The decisions and the threat model of [plugin-redesign](../plugin-redesign/intent.md) and [D-17](../../specs/decisions.md#d-17) bind; this change restates none of them. Kept in every form: MXC Native PSEC only with no fallback or elevation, refusal before payload when the sandbox or a Ready observation cannot be verified, the per-run Ready observation (Job set, Worker-only Job, token, image-load mitigations, Job limits), demotion of an elevated Host, the app-package write check on reopened paths and run directories, a fresh Worker per run, Job kill-on-close without breakaway, no diagnostic transmission, R-08, and an unrun check is never PASS.
- The Worker never reaches settings, records, run directories or locks (plugin-redesign Constraints; P1 spec I2).
- Until P3 only reviewed fixed fixtures run. No real MCP server, network or Host setting is touched. Native runs follow AGENTS.md: this PC's support conditions are rechecked first, the synthetic smoke Worker goes first, the Native list of the plan is owner-approved (see Decisions), and no VM is used.
- No new dependency, crate, `windows-sys` feature or `unsafe` block unless the build finds one unavoidable; then it stops for owner review.
- Automated tests never read or write the real install or state; Native verification uses a staged copy under the repository's ignored `.local/native`.

## Decisions

Owner-approved in plugin-redesign decisions 1, 2, 5, 10 and 11 and the P2 row: install and state directories, no gate table or per-run row matching, the deny list computed per run, the OS minimum checked by `doctor`, the liveness-based run lock, G `run_code` from an installed layout with fixed fixtures. The choices below are **owner-approved 2026-12-18** with the reviewer's adjustments. Also owner-approved 2026-12-18: the AGENTS.md edit as part of this change (the build removes "gate rows, regate" and the `regate.md` link from the table row and keeps native-gate and conformance), and the Native verification list of the [plan](plan.md), to run after the build and the review in plan order: support recheck first, the synthetic smoke Worker first, a staged copy under `.local\native\bin`, no OS setting change, a stop at the first unexpected result, and every unrun item NOT_RUN.

| # | Choice (owner-approved 2026-12-18) | Consequence |
|---|---|---|
| P2-1 | Under the state root the core uses `runs\` (run directories, locks, diagnostics), `bits\` and `proofs\` (conformance only) and `mock-broker.json` (the developer `run-code` path). No `.local` or `config` level below the root. | The Worker's conformance fixtures change their path suffixes, so the Worker image changes. |
| P2-2 | A state root that is, or lies inside, a reopened path (an executable outside a `bin` directory) refuses G runs with `PolicyNotEnforceable` before any file is created. | Such a layout can still run `serve` and `doctor` but not G code; development runs use a staged `bin` directory. |
| P2-3 | The per-run deny list holds the modifiable and unreadable entries (as the row's list did) plus the refused (null DACL, unknown ACE) and reparse entries; only an incomplete scan refuses. | No refusal for a link or odd ACE on a user PC. Whether PSEC enforces, refuses or follows a denied link entry is a named limit that no P2 case shows; a reparse entry that is not a link is denied too, so a Worker-loaded file with such a tag stops the Worker on that PC (fail closed). |
| P2-4 | The scan runs in `prepare` and must end within the 10 s preparation window that starts at the probe's validation; an overrun refuses with `PolicyNotEnforceable` at `Prepared`, no retry. `doctor` reports the scan so its duration is seen before the Native runs. | The scan and the rest of preparation share one 10 s window from probe. The conformance scan has a 15 s budget; V2 measures the scan on the P2 build. Ordinary user PCs stay unmeasured (named limit below). |
| P2-5 | `doctor` judges OS support by the unchanged exact-family minimums of native-gate §2 (no "any later build" rule); the product `probe` and `WindowsBackend::capabilities` drop the check, the conformance `probe` keeps it (E-02). | A newer Windows release is unsupported until the spec lists it; a run on an unsupported build fails at sandbox setup or Ready instead of a named refusal. |
| P2-6 | At the start of `relay` and `run-code` the existing orphan cleanup runs first; then relay run locks are judged by owner state: live does not block, ended is removed when its run directory is absent, unproven blocks. | The cleanup moves from conformance-only into the product start. |
| P2-7 | The main `cleanup-uncertain` lock and the close, sample and unknown `cleanup-uncertain*` names stay machine-wide and owner-cleared; `doctor` names them. | It blocks every repository until the owner clears it; no automatic release, because the lock records no proof of the residue. |
| P2-8 | Product runs lock both images and compare the Worker's file ID at Ready but compute no SHA-256; hashes exist only for the conformance manifest check. | Decision 5 is met; the share-deny lock against replacement stays. |
| P2-9 | Delete `scripts/regate.ps1`, `docs/specs/regate.md`, conformance C-24 to C-27 and the `pre_row_refusal` test; the release conformance procedure is written in P5. `residue-snapshot.ps1` is not a regate tool: it stays and is adapted to the new layout. The AGENTS.md table row loses "gate rows, regate" and the `regate.md` link in the same change. | The monthly regate and row steps end; the per-release full conformance has no script until P5. |
| P2-10 | P2's Native list covers the cases the change touches (`file-canary`, `ipc-handles`, `concurrent-isolation`, `cancel-timeout`, `crash`, `child-deny-launcher-exit`, `lifecycle-fault`), one `run-code` fixture run and one Gateway end-to-end run, on a staged copy under `<repo>\.local\native\bin`; the full case set, the seven-fixture set and the elevated-Host check run at P5 on release bytes. | Network, budget, registry, IPC-limit and capability-grant cases, the other six fixtures, the elevated-Host check and the N-08 observer stay NOT_RUN for P2. |
| P2-11 | The row's drive-type set is replaced by a compiled set of drive kinds that the last full conformance covered; a lettered drive of any other kind refuses at `probe` with `MissingCapability`. The set is widened only with conformance evidence on that kind, in P5. | A PC with a removable, optical or mapped network drive refuses G runs until the set is widened; root denial is never run unverified on an untested kind. |

## Open questions

None for the owner now. Named limits, recorded and not open questions:
- Whether the per-run scan fits the 10 s window on ordinary user PCs (cold cache, scanners) is unmeasured; V2 measures it on this PC with the P2 build. If it does not fit, runs refuse (fail closed) and the owner picks a remedy before release.
- Whether PSEC enforces, refuses or follows a denied entry that is a link (P2-3) is not shown by any P2 case: `file-canary` does not scan its `ro` path. V2 reports the reparse count under the reopened paths; with a count of 0 this stays a named limit.
- A reparse entry that is not a link (for example Data Deduplication or a WOF-compressed file, where the attribute is visible) is denied as well; if a file the Worker loads carries such a tag, the Worker fails to start on that PC (fail closed). `doctor`'s reparse count shows whether this PC has any.

## Acceptance criteria

- Each row of the [spec](spec.md) acceptance table has its own evidence; a row not run is NOT_RUN, and no Native item is PASS without its recorded run.
- The three root commands and the three Gateway commands of [AGENTS.md](../../../AGENTS.md) exit 0, every `test result` line shows 0 failed, and no test is newly ignored.
- The searches of the spec find no gate-table, row, stale-latch, `repo_root` or `.local` path in the core, sandbox or conformance code, and `git diff` against the base is empty outside the listed files and documents.
- The Native list of the plan is complete and runs in plan order after the build and the review under the owner's approval; its results go to the evidence record, not to the plan.

## Scope, exclusions, dependencies and permissions

In scope: spec items K1–K12 and the lasting text of K13. Out of scope: model-generated code and the relay fixture list (P3), the registry (P4), `setup`, `update`, `uninstall`, `install.ps1`, release conformance, the elevated-Host check, widening the drive-kind set and the N-08 run on release bytes (P5), any change to the Worker's isolation behavior, the protocol or the Gateway's source. Depends on P1 (the install and state layout of the Gateway). Needs owner authority: design approval, the build, local commit and push. Already approved 2026-12-18: the AGENTS.md table-row edit and the Native list (to run after the build and review). Builds and tests run offline on synthetic inputs and touch no real install or state.

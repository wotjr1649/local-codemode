# Intent: Install layout v0.3.0
Status: draft

## Problem

- The plugin hook cannot update an existing install under Claude Code. The session's own Gateway starts about 0.2 s after the background `SessionStart` hook, so the hook always finds `bin` in use and defers. Only a manual `install.ps1 -Action Update` with every Host session closed works (v0.2.0 Host smoke, [product §5](../../../specs/product.md#5-deferred-items-and-release-conditions)). The three executables cooperate, so replacing one file in place would let an old Gateway start a new core or Worker.
- The install root mixes executables, the release script and user state (`settings.json`, `records`, `runs`). The owner wants executables only in `bin` and state elsewhere, as membaton does, and no PowerShell installer.
- `records` keeps one file per Gateway process (up to 101 files of at most 16 KiB, [gateway §10.11](../../../specs/gateway.md#1011-local-records-and-the-host-smoke)) that repeat the same fixed fields. The only product reader is the `doctor` observation ([gateway §10.10](../../../specs/gateway.md#1010-doctor)); perf-effect-proof reads the per-method counters after each measured run.
- A failed run can leave a run directory behind (the launcher diagnostic file), and the stale-run cleanup does not report deletion failures (v0.2.0 handoff finding 4).
- Dependabot PR #41 updates 8 root dependencies; shipping it separately would need its own release run.

## Outcome

- A running Host session keeps its own set of executables while a newer version is installed beside it; new sessions use the newer set. No session has to be closed to update.
- `bin` holds only executables, one directory per version (`bin\<version>\` with the three executables) and a pointer naming the current version. Versions no process runs from are removed later.
- User state lives in `~/.local-codemode`. A v0.2.0 install moves by a documented one-time manual step; until then the v0.3.0 installer refuses before any change.
- `scripts/install.ps1` is gone. `codemode.exe install`, `update` and `uninstall` replace it; the plugin hook downloads only `codemode.exe` (in-process, as today) and runs it.
- `records` is one overwritten observation file per Host label and mode; `doctor` and the measurement counters still work.
- A failed run leaves no run directory except the fail-closed `cleanup-uncertain*` locks, and a cleanup deletion failure is reported.
- v0.3.0 ships with the reviewed PR #41 dependency updates and passes the same release gates as v0.2.0.

## Affected users and systems

Every installed user (update path from v0.2.0). `codemode.exe` (new installer commands, network download through `curl.exe`, the state root), the sandbox state-root and run-directory code, the Gateway (state root, records, doctor), the plugin (`.mcp.json` entry, `hooks/ensure.ps1`, `release.json`), the release workflow and asset set, `scripts/install.ps1` and its tests, both READMEs, [workspace](../../../specs/workspace.md), [gateway](../../../specs/gateway.md), [native-gate](../../../specs/native-gate.md), [conformance](../../../specs/conformance.md), [decisions D-17](../../../specs/decisions.md#d-17), [product](../../../specs/product.md) and AGENTS.md (its install-layout line). perf-effect-proof (its record check).

## Constraints

- MXC Native PSEC only; the per-run Ready observation, demotion, deny-list scan and app-package write check stay. The Worker reopens only its own version directory and required OS runtime files. No fallback, elevation or relaxed isolation.
- The state root must stay out of the reopened image directory, and no repository, project file, Host setting or other untrusted input may choose or redirect it (a repository-set environment variable must not point the Gateway at another `settings.json`).
- Downloads only from the release asset URLs named in `release.json`, SHA-256 checked against it before anything runs; provenance verification kept; Windows `curl.exe` by its absolute System32 path; no other network access; no diagnostic transmission.
- No deletion of user state; an existing `settings.json` is never overwritten. Deletion of old version directories only when no process runs from them. Fail-closed locks keep their rules.
- Automated tests never touch the real install or state; they use their own roots.
- Dependency updates follow the [workspace](../../../specs/workspace.md) dependency-update review before any build with the new lock.

## Decisions

- Owner, 2026-12-21 (UI): v0.3.0 change in the membaton style: remove `install.ps1`; `codemode.exe` gains install, update and uninstall (download via Windows `curl.exe`, hashes from `release.json`, provenance kept); the plugin hook downloads `codemode.exe` only; state under `~/.local-codemode`, `bin` executables only; per-version directories with a current-version pointer so running sessions keep their own set, old versions swept later; README first install through `gh attestation verify`.
- Owner, 2026-12-22 (UI): keep `~/.local-codemode` for state although D-17 item 2 was amended to the executable-derived root on 2026-12-18 (P-5: no profile lookup at run time, test isolation by executable placement). This change amends D-17 items 1 and 2.
- Owner, 2026-12-22 (UI): `records` becomes one observation file per Host label and mode, overwritten; the per-process files and the 100-file retention go.
- Owner, 2026-12-22 (UI): runs keep their structure; only failure leftovers are cleaned (the launcher diagnostic) and cleanup deletion failures are reported.
- Owner, 2026-12-22 (UI): PR #41 joins v0.3.0 after its dependency-update review.
- Owner, 2026-12-22 (UI), after comparing membaton (`src/daemon.rs` `resolve_home`, `src/upgrade.rs`): the state root is `<Known Folder Profile>\.local-codemode` (`SHGetKnownFolderPath(FOLDERID_Profile)`, never an environment variable) when the executable runs from the installed `bin`; an executable anywhere else keeps today's executable-derived root. Unlike membaton's debug-only test home, this keeps release-byte conformance and tests in their own roots without a test hook.
- Owner, 2026-12-22 (UI): binaries stay where membaton keeps its own, under `<Known Folder LocalAppData>\local-codemode\bin`, in per-version directories `bin\<version>\` with a current-version pointer (membaton's rename of the running exe does not fit three cooperating executables). As in membaton, install and `doctor` refuse or report when `LOCALAPPDATA` differs from the Known Folder, because the plugin entry finds the executables through that variable. `PATH` stays unchanged.
- Owner, 2026-12-22 (UI), after the design review: no automatic move from v0.2.0 (the only user is the developer and nothing is listed in a marketplace). The installer refuses while v0.2.0 members remain; the README gives the one-time steps (close Host sessions, copy `settings.json` to `~/.local-codemode`, run the v0.2.0 `install.ps1 -Action Uninstall -Purge`).
- Owner, 2026-12-22 (UI): a Host still holding the v0.2.0 plugin can, when no newer process runs, let its old installer move the versioned `bin` aside and install flat v0.2.0 files. Accepted as a residual for now (no external users, no marketplace listing); revisit before any listing.
- Proposed: a v0.2.0 `install.ps1 -Action Update` that meets the v0.3.0 asset set refuses without changes (its exact asset check); the README names the new update path.

## Open questions

None.

## Acceptance criteria

- With a Gateway running from one version directory, an install of another version adds its directory and moves the pointer; the running Gateway keeps serving and can still start its own core and Worker, and a new start uses the new version (Rust tests with fixed stand-ins check version selection and paths; Native continuity and the Host smoke of this behavior need a second v0.3.x release and stay NOT_RUN until then).
- `bin` contains only version directories with exactly the three executables and the pointer; state files exist only under `~/.local-codemode` (installer tests on their own roots).
- An install, update or uninstall refuses before any change on a hash mismatch, a failed provenance check, a download outside the listed URLs or an unknown root member; an existing `settings.json` is byte-equal afterwards (installer tests).
- A version directory is removed only when no process runs from it (installer tests).
- No code path reads the state root from an environment variable, the working directory or project content; an executable outside the installed `bin` uses its executable-derived root (code review and test rows).
- Install and `doctor` refuse or report a `LOCALAPPDATA` that differs from the Known Folder (installer and doctor tests).
- With any v0.2.0 member in `%LOCALAPPDATA%\local-codemode`, install refuses with a fixed reason and changes nothing (installer tests).
- `records` holds at most one file per label and mode after many sessions; `doctor` reports the observation as before (Gateway tests).
- A failed run leaves no run directory except `cleanup-uncertain*`; a deletion failure appears in the cleanup report (sandbox tests).
- The three AGENTS.md command sets exit 0 for both workspaces; release conformance on the v0.3.0 bytes and a Host smoke pass the same gates as v0.2.0; the asset set is the three executables and `SHA256SUMS`.

## Scope, exclusions, dependencies and permissions

In: the items above, the spec and plan, the contract amendments they need, and the v0.3.0 release gates. Out: Codex built-in `exec` research, the per-run VPN adapter self-check, perf-effect-proof measurements (only its record check is adjusted), a marketplace listing, any OS other than Windows. Depends on PR #41's review. Needs owner authority for: the AGENTS.md install-layout line, each Native run, touching the real install or state, every commit, push, PR, merge and release step. An independent design review precedes approval because the change adds downloads, deletion and a new state location.

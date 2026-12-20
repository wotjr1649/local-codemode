# Plan: P5 distribution (release, installer, lifecycle commands and Host plugin)
Status: draft (revised 2026-12-19; owner decisions P5-1 to P5-11 recorded, the design is not yet approved; amended 2026-12-20 (first release 0.1.1, S14 and plan task 14), the amended design awaits the owner's re-approval)

## Goal

Land D-17 phase P5 as the [spec](spec.md) states, in two changes (P5-1): **P5a** (tasks 1 to 8: code, offline checks, documents, fixtures; no release, no Host or Native run) and **P5b** (tasks 9 to 14: release workflow, the real install, the Host smoke, Native work and the publish gates; mostly owner-gated). Nothing here is approved until the owner approves the design; the proposals P5-12 to P5-17 of the [intent](intent.md) stay open until then.

## Files and order

Gateway workspace unless named. Each change runs the small checks it affects (a targeted test, or a document or fixture's own check); the required three commands run once on each changed workspace's final tree, and a valid full result is reused when nothing changed after it. Interfaces are proposals the build confirms.

**Part A (P5a), offline**
1. **AGENTS.md clarification (owner-requested, P5-7).** Add one sentence to the "No VMs" bullet: "'No VMs' applies to this development PC; a GitHub-hosted runner may build and attest reviewed code, and no Native run happens there." Nothing else in AGENTS.md changes (its header phase sentence only on the owner's request at closing).
2. **Static CRT (P5-8).** `.cargo/config.toml`: add `-C target-feature=+crt-static` to the `x86_64-pc-windows-msvc` rustflags and update its comment. Build and test both workspaces. **Stop rule:** if a build or test fails because of it, stop and report.
3. **Core OS check (S5; root workspace).** `codemode-sandbox` `policy.rs`: `precheck` (closed names) and the hint rule beside `is_supported` (kept for the conformance probe), the table rows. `codemode-cli` `doctor.rs`: `version`, `host.supported` as the precheck, `host.table`, `osCheck` from host and probe facts only, the verdict rewired to precheck then probe. `policy_contract.rs` and doctor units gain the S5 rows; the C-04 rows stay. The root workspace's three commands run for this task. **Stop rule:** if the verdict cannot use the precheck without changing the per-run probe or the conformance probe, stop and report.
4. **Host identity, key and line receipt (S2).** `start.rs` (optional `--host`, the exact name map), the settings and `server` code that freezes the mode at the first client identity, the key source (`CLAUDE_PROJECT_DIR` else the working directory), `guard.rs` `HOST_LINE_DEADLINE` to 2 s (gateway §10.7 text too), the doctor's key resolution. Units `host_rows`, the guard test, the worst-case assertion from the exported constants only. **Stop rule:** if mode freezing after the first identity needs a change to the I/O guard's ordering beyond the existing identity refusal, stop and report.
5. **Gateway `setup`, `doctor`, `version`, start check (S3, S4, S8).** `start.rs`, `main.rs`, new `setup.rs` (create-new default, loader check, leaf checks, the one JSON line), `doctor.rs` (`version`, `expected_version`, `worker`, `os`), a small `core_doctor` helper (std `Command`, the P4 S5 environment block, null stdin, 64 KiB stdout cap, 30 s kill), the `expected-version` reader and its one stderr line. `tests/install.rs` and `tests/support/install.rs` with a scripted stand-in core; `settings.rs` unit `default_content_selects_defaults`.
6. **`install.ps1` and its tests (S6).** `scripts/install.ps1` and `scripts/install.tests.ps1` (plain assertions in the style of `scripts/privacy-check.ps1 -SelfTest`; dot-sources the script, passes its own root, replaces network, `gh`, process and registry functions). Rows: the S6 rows and the ensure.ps1 rows. Runs under Windows PowerShell 5.1 and pwsh 7.
7. **Plugin files and tests (S7).** `plugins/local-codemode/{.claude-plugin/plugin.json,.mcp.json,hooks/hooks.json,hooks/ensure.ps1}`, the root `.claude-plugin/marketplace.json`, and `crates/codemode-gateway/tests/plugins.rs` (reads them with `serde_json`; `release.json` from a fixture, since the real one comes with the first release). No plugin file holds a drive path or a user name.
8. **Documents (spec "Contracts changed").** Both READMEs in the same commit; the specs listed there; decisions at closing.

**Part B (P5b), mostly owner-gated**
9. **Release workflow (S10).** `.github/workflows/release.yml` and its tag-to-version step; the pinned SHAs are looked up and checked against each action's repository when the file is written; the runner evidence steps (C-05, C-06, C-16, C-18, no-vcruntime). Independent review before the first run. **Prerequisite (owner request):** immutable releases enabled before the first workflow run. The first run (`dry_run` true) and `dry_run` false (a draft and a public attestation) are each owner-gated.
10. **`network-loopback` (S12), owner-gated step by step.** (i) The read-only classification of the ignored evidence, reported as the error class, its timing, the control and the receiver record. (ii) Only if (i) justifies it, one synthetic run on a separate approval. (iii) Otherwise BLOCKED stays, except a timeout meeting the conformance §10 rule. A verdict-rule change is a separate conformance change.
11. **Release conformance, clean environment and drive kinds (S11), owner-gated.** After the draft exists: download, hash and attestation check; a throwaway root; the table of S11 row by row; the clean-environment check on this PC, non-elevated; the drive-kind evidence (or the documented refusal). Redacted summary and hashes to the ignored `artifacts/p5-distribution/verification.md`. Stop and report at the first residue (the conformance §3 AppContainerNamedObjects exception aside), a reap that is not verified, a `cleanup-uncertain` lock or an unexpected process.
12. **Host smoke (S13), owner-gated per Host.** Each with the owner's authorization naming the Host, the real install root and the preservation of existing settings. Before a Native start: recheck this PC's support conditions and start with the synthetic smoke Worker. Observations go to the ignored evidence as observations. It runs through a temporary plugin copy whose `release.json` comes from the verified draft (S7, S13); the public `release.json` and the first marketplace listing are not part of it.
13. **Publication (owner request only).** Immutable releases are already confirmed (task 9); after tasks 11 and 12 the final candidate check (S14); the owner publishes; `gh release verify`, the release attestation and the unauthenticated public download check; then `release.json` and the plugin version commit; marketplace listing elsewhere only on a further request. This change folder moves to `docs/changes/archive/` at closing; the D-17 contract links become commit permalinks as for the other entries.

14. **Version bump to `0.1.1` (S14), future work on a separate owner approval, before the first workflow run of the new candidate.** Allowed changes, and no others: the version tokens and hash constants listed here; no dependency, source behavior, test behavior or setting change, and all other bytes unchanged. Targets (the `git grep -n "0\.1\.0"` result at `111d560`, read only): `Cargo.toml` and `crates/codemode-gateway/Cargo.toml` (the two workspace versions); `Cargo.lock` (4 own-package lines) and `crates/codemode-gateway/Cargo.lock` (2 own-package lines), checked by the content `git diff` (not `--stat` alone, which cannot show that `[dependencies]` is unchanged) to show only those `version` lines; `plugins/local-codemode/.claude-plugin/plugin.json` (`version`; `tests/plugins.rs` asserts it equals `CARGO_PKG_VERSION`); `.github/workflows/release.yml` `APPROVED_ROOT_LOCK_SHA256` and its comment. *Trust review rule for that pin:* the new value is accepted only if the root `Cargo.lock` differs from the approved one in own-package `version` lines and nothing else (no `checksum`, `source`, dependency or package added, removed or changed); the diff is shown with the new hash and independently reviewed before the workflow is dispatched. *Gateway identity vectors:* the version token `0.1.0` in the 20 `tests/vectors` files (`*.json` and `*.http`) that carry it and the vectors README (§5 item 1 and the SHA-256 rows of the changed files) changes to `0.1.1`, outside those tokens the bytes (including line endings and the unchanged Content-Length values of the same-length replacement) stay exact. The 13 JSON vectors are pinned by the 13 SHA-256 rows of the vectors README; the 7 HTTP vectors are pinned by hash constants in `crates/codemode-gateway/tests/support/learn_fake.rs` (six Learn requests) and `crates/codemode-gateway/tests/support/session_fake.rs` (one session request), which are the only other edits allowed: those seven constants, with no change to any test behavior. The owner approves the exact changed vectors and their new hashes ([gateway §11.12](../../specs/gateway.md#1112-golden-vectors)) before any test reads them; the pinned-commit hashes of upstream files and the relay vectors do not change. *Other pins to check, not assumed:* `crates/codemode-gateway/src/start.rs` (`expected_version_rows`) and `tests/record.rs` (`version_validation`) use `0.1.0` as sample input and `scripts/install.tests.ps1` as a fixture version; they pass unchanged and need no edit unless a test run shows one reading the real version (`install.rs`, `doctor.rs`, `plugins.rs` use `CARGO_PKG_VERSION`). Afterwards the S1 rule holds: tag `v0.1.1`, both workspaces, the plugin and `release.json` are one number (the workflow refuses a differing tag). Checks: the three commands for both workspaces, `tests/plugins.rs`, the installer tests, the vector hash and comparison tests (`tests/generations.rs` with the README rows; `learn_vectors_are_the_approved_set` and `learn_wire_closure` in `tests/learn.rs`; `session_vectors_are_the_approved_set` and `session_requests_match_the_vectors` in `tests/session.rs`, all inside the full Gateway suite), and the owner's re-approval of this amended design before the bump is built.

## Git

Base `86c97d0` (main after PR #20). Design branch `design/p5-distribution`; build branches `feat/p5a-lifecycle-plugins` and `feat/p5b-release`, cut from main after the design is approved and merged. No separate worktree. No auto-stage or commit: the owner asks for each commit, push and pull request; the pre-commit privacy hook is never bypassed. Release, tag and marketplace publication only on the owner's request.

## Inputs and conditions

- The owner's approval of the design (P5-12 to P5-17 open; P5-1 to P5-11 decided 2026-12-19); the spec is the build input.
- The build on this PC is offline; both workspaces build with their own locks; in P5a (tasks 1 to 8) no `Cargo.toml` or `Cargo.lock` change (task 14 is the only later one, with its exact allowed changes). The runner fetches with `--locked` and builds with `--locked --offline` (S10).
- For owner-gated steps: the Native support conditions rechecked on this PC before any Native startup, the release bytes, the synthetic smoke Worker first, the gates of [conformance](../../specs/conformance.md), and for a Host smoke the Host's own authorization. The first workflow run and every publication need the owner's explicit request.

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). Use pwsh 7.

```text
cargo fmt --all -- --check
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo test --locked --offline --workspace --no-fail-fast
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked --offline @gw --workspace --all-targets -- -D warnings
cargo test --locked --offline @gw --workspace --no-fail-fast
pwsh -NoProfile -File scripts/install.tests.ps1
powershell.exe -NoProfile -File scripts/install.tests.ps1
```

Expected: each exits 0; every `test result` line shows 0 failed; the ignored counts equal the base (Native conformance stays ignored); the installer tests print one line per row and no failure. Then the spec table's rows, and: (P5a) `git diff --stat -- "*Cargo.toml" "*Cargo.lock"` empty; `rg -n "os_check|precheck" crates/codemode-gateway/src/server.rs crates/codemode-gateway/src/run.rs` shows no run-time use; `rg -n "uses:" .github/workflows/release.yml` shows only 40-hex pins; (P5a) the existing vectors and their set hashes unchanged; after task 14 only the allowed version and hash changes of task 14 appear in the content diff.

**Correction note (P5a build):** the command `powershell.exe -NoProfile -File scripts/install.tests.ps1` as written above fails on this PC under Windows PowerShell 5.1's default execution policy (the script is not loaded; exit 1, no row runs). It is recorded as failed, not as passed. The P5a check instead runs `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/install.tests.ps1`, which sets the policy for that one child session only and changes no persistent policy, Host setting or verification; the same flag is used by the plugin hook and the README's manual commands.

## CI

The workflow of task 9 is the only workflow and only builds releases (`workflow_dispatch`). No pull-request or push workflow is added; the required checks stay the commands above, run locally on each changed workspace's final tree, with valid results reused under the rule at the start of Files and order.

## Risks

- **Codex format drift.** One plugin read by Codex through its Claude-compatibility manifest and marketplace path, and a hook file read through the legacy path; both read from source tags, not a stable contract. Limited by the plugin-file tests, the S13 smoke and the Gateway's start notice; a Codex release that drops them ends the Codex plugin, not the Gateway.
- **Entry through `cmd.exe`.** The entry runs only the installed file and exits 9009 when it is missing, so no other `PATH` entry (absolute or relative) is run by the inner command. Not covered: the Host's own choice of the outer `cmd.exe`, and the IF tokenization with spaces. Limited by the S13 rows (installed file present and absent, absolute and relative decoys, outer versus inner selection); a Host that cannot guarantee a trusted outer `cmd.exe` stays BLOCKED.
- **Repository key under Codex.** Codex gives no repository variable; the key is the working directory. Limited by the smoke's two-repository observation; the portable layout is not used (P5-2 limit).
- **Update never lands.** The hook defers while any Gateway runs, and a Host starts the Gateway about when the hook runs; that Gateway has already read `expected-version`. Limited by the hook's own deferral line, `doctor` naming the command and the README; Codex without the hook has no automatic notice (unmet).
- **Installer as a trust anchor.** `install.ps1` runs unattended code. Limited by SHA-256 and attestation checks, the plugin-pinned hashes on the hook path, fixed URLs, no `Invoke-Expression` of downloaded text, and the notice when `gh` is absent.
- **A half-finished swap.** Limited by keeping `bin.old` and `install.ps1.old` until the commit point (setup succeeded and the new script in place), the revert before it, the restore or the fixed `recovery_ambiguous` stop (nothing deleted) on the next run, the lock, and the injected-failure and interruption rows.
- **Deleting too much.** Limited by the fixed root, named members only, one rule that refuses any reparse root or member unchanged, the Purge order (lock last, non-recursive), and the `-Purge` confirmation with the exact path.
- **Static CRT.** Both gated images change bytes. Limited by the release conformance on the new bytes and the stop rule of task 2.
- **Public attestation.** A non-dry run writes digests to a public log. Limited by the dry run first.
- **Release conformance on one PC.** Native evidence is for the development PC's build only; stated in the README.
- **First-launch scanning.** A fresh executable may exceed a Host's startup timeout. The smoke observes it; no timeout key is set (P5-4).

## Dependencies

Design approval; the build, commit and push permissions; separately and one by one, the authorizations of tasks 9 (first run), 10, 11, 12 and 13. P4b (merged, `86c97d0`) is the base. The membaton comparison and the owner's marketplace depend on the open questions of the intent.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/p5-distribution/verification.md`, progress in `.work/p5-distribution.md`, raw output under `.local/`. Not opened or created by this design; the ignored C-09 evidence is read only in task 10 (i).

## Decided

Binding earlier decisions ([plugin-redesign](../plugin-redesign/intent.md), D-17): items 1, 2, 4, 5 (amended 2026-12-18), 8 and 9; P4 (2026-12-18) rules on the Codex `cwd` and key, **now replaced by P5-3**; P4b-5 (2026-12-19) that 40 s and 20 s stay, with its plugin `tool_timeout_sec` and 10 s receipt **now replaced by P5-4**. Owner decisions of 2026-12-19: P5-1 to P5-11 of the [intent](intent.md).

## Rejected alternatives

- A Gateway `update` or `uninstall` with download code: an HTTP client in the product, and a running image cannot replace itself.
- Per-Host plugins, a portable Codex layout, or a bare command with a user `PATH` edit: see P5-2.
- `env_names`, a manual Codex entry as the main path and a plugin `tool_timeout_sec`: see P5-4 and P5-6.
- A user-chosen install root: a destructive `-Purge` on an arbitrary path.
- A synchronous install hook: it delays the first prompt.
- `setup` writing Host settings: the product does not change Host settings ([D-10](../../specs/decisions.md#d-10)).
- A tag-triggered publishing workflow, or building the release on this PC: no owner gate, or machine paths and no attestation in the public bytes.
- Deciding support by the build table at run time, or changing the conformance probe to the precheck.
- The old `network-loopback` A/B/C branch, and a verdict from "zero receiver accepts".
- A fifth executable for the lifecycle commands.

# Plan: Install layout v0.3.0
Status: draft

## Git

Branch `docs/install-layout` for the documents; implementation continues on the same branch after the joint approval. Every commit, push, PR, merge and release step needs its own owner decision.

## Steps

1. Design review: the Codex reviewer pane reviews intent, spec and plan independently (security: downloads, deletion, the state root, the plugin entry). Rounds 1 to 3 (NOT READY: 11, 4 and 2 findings) were resolved or recorded, and round 4 found none (READY, 2026-12-22); then one joint owner approval (`approval.json`).
2. PR #41: static dependency-update review report; owner approval; merge it into the branch. Review of any new `windows`/`windows-sys` feature at the same time.
3. Root rule (S1) in the Gateway and the sandbox with their unit tests.
4. Gateway S6 (pointer notice, doctor member, records) with tests.
5. Sandbox S7 (stale cleanup) with tests.
6. `codemode` install, update, uninstall, sweep and the v0.2.0 refusal (S3, S4) with the test-root tests.
7. Plugin S2 (entry, `release.json` shape, hook and its tests); delete `scripts/install.ps1` and its tests; workflow S8.
8. Contracts, READMEs and the perf-effect-proof record check (S8); the AGENTS.md line only after the owner approves its text.
9. Version bump to 0.3.0 (identity vectors and their hashes approved by the owner before any test reads them).
10. Full local checks; independent diff review; owner decisions on commit, push and PR.
11. Release gates in order, each approved separately: dry run, draft, release conformance on the draft bytes, Host smoke, publication, `release.json` pin PR.

## Commands and expected assertions

The three AGENTS.md commands for the root workspace and the three for the Gateway workspace, each exit 0 with Native conformance tests ignored; the hook tests under `pwsh -NoProfile` and `powershell.exe -NoProfile -ExecutionPolicy Bypass`, exit 0. Long commands run under `tether` with a finite timeout.

## Inputs and conditions

pwsh 7, Rust 1.100.1, `CARGO_NET_OFFLINE=true` and `RUSTUP_AUTO_INSTALL=0` after the approved fetch. Tests use their own roots under ignored `.local` and never the real LA or S. No Native run, real install, real Host session or network download happens without its own owner authorization; Native runs start with the synthetic smoke Worker after rechecking this PC's support conditions.

## Risks

- A Host still holding the v0.2.0 plugin (S5): accepted residual; revisit before any listing.
- A Known Folder or `LOCALAPPDATA` that differs (redirection, roaming profiles): refused and reported, never guessed.
- Antivirus or indexers holding a file during rename: the step fails before the pointer moves and is retried by the next run.
- `curl.exe` missing on a supported Windows build: exit 3 with a fixed reason.
- Microsoft's guidance puts per-machine application data under LocalAppData; S is in the profile root by owner decision.

## Evidence

Redacted summaries in ignored `artifacts/install-layout/verification.md`, progress in ignored `.work/install-layout.md`, raw evidence in ignored `.local/install-layout/`.

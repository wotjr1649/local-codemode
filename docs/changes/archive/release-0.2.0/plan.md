# Plan: Release v0.2.0
Status: draft

## Git

Branch `release/v0.2.0` from main 2868294. One PR holds these documents, their approval, the bump (S1) and the closing (S2). The release steps (S3) follow its merge, each on its own owner approval.

## Steps

1. Documents; independent design review; owner approval recorded in `approval.json`.
2. S1 edits by exact token replacement; compute the new vector hashes; owner approval of the changed vectors and hashes (UI) before any test reads them; then the pin edits.
3. S2 moves and README/workspace edits.
4. Checks (below); independent implementation review; owner gates for commit, PR and merge.
5. S3 steps 1 to 6, each on its own owner approval.

## Commands and expected assertions

```text
git diff main -- Cargo.lock crates/codemode-gateway/Cargo.lock        # only own-package version lines
cargo fmt --all -- --check; cargo clippy --locked --workspace --all-targets -- -D warnings; cargo test --locked --workspace --no-fail-fast
(the same three for the Gateway workspace with its manifest, target and target dir)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/install.tests.ps1
pwsh -NoProfile -File scripts/install.tests.ps1
```

Each exits 0; every `test result` line shows 0 failed; Native conformance tests stay ignored.

## Inputs and conditions

Offline builds on this PC; no Native run before S3 step 3; nothing under `%LOCALAPPDATA%\local-codemode` before an owner-authorized S3 step.

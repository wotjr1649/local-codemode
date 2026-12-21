# Spec: Release v0.2.0
Status: draft

## S1 Version bump

Allowed changes, and no others (the `git grep -n "0\.1\.1"` targets at main 2868294, read only):

- `Cargo.toml` and `crates/codemode-gateway/Cargo.toml`: `version = "0.2.0"`.
- `Cargo.lock` (4 own-package `version` lines) and `crates/codemode-gateway/Cargo.lock` (2), nothing else in either lock.
- `plugins/local-codemode/.claude-plugin/plugin.json` `version` (`tests/plugins.rs` asserts it equals `CARGO_PKG_VERSION`).
- `.github/workflows/release.yml`: `APPROVED_ROOT_LOCK_SHA256` and its comment. Trust rule: the new value is accepted only if the root lock differs from the approved one in own-package `version` lines alone (no `checksum`, `source`, dependency or package change); the content diff and the new hash are shown in the review.
- Gateway identity vectors: the token `0.1.1` in the 13 JSON and 7 HTTP files of `crates/codemode-gateway/tests/vectors` that carry it becomes `0.2.0` (same length, so Content-Length values stay). Their pins change with them and nothing else: the vectors README (§5 item 1 and the SHA-256 rows of the changed files), the six Learn request constants in `tests/support/learn_fake.rs` and the one session request constant in `tests/support/session_fake.rs`. The owner approves the changed vector list and new hashes before any test reads them ([gateway §11.12](../../../specs/gateway.md#1112-golden-vectors)).
- Sample versions in tests and fixtures (`start.rs`, `tests/record.rs`, `scripts/install.tests.ps1`) stay unless a run shows one reading the real version.
- `plugins/local-codemode/release.json` stays at v0.1.1 until the v0.2.0 release exists (S3 step 6); until then the plugin hook keeps installing v0.1.1.

## S2 Closing the finished changes

- `docs/changes/server-scale/` and `docs/changes/h-first-list/` move to `docs/changes/archive/`, and their `approval.json` files are removed (as for next-release-followups, PR #35). Inside the moved documents only relative links change, so they still resolve (`../../specs/` becomes `../../../specs/`, `../perf-effect-proof/` becomes `../../perf-effect-proof/`; links between the two moved folders stay). Links into them from tracked files outside the archive are updated.
- README.md and README.ko.md add both to the closed changes list with the same meaning.
- `docs/specs/workspace.md` §1: the sentence that says the release workflow has not run and no release exists is corrected to say it built v0.1.1.

## S3 Release gates

Each step needs its own owner approval, in this order. A failure stops the sequence; it is recorded as FAIL or BLOCKED, never retried silently, and nothing is published.

1. Release workflow dry run on the merged bump commit (`version 0.2.0`, `dry_run true`).
2. Real run: attestations and a draft release with the five assets.
3. Release run on the draft bytes (downloaded authenticated, hash- and attestation-checked) as [conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes) defines, synthetic smoke Worker first. Ordinary runs are non-elevated; the owner-run elevated and Host-nested rows of that table keep their separate owner authorization. Every mandatory row is judged by §10's ledger rules before the next step; the candidate (five asset hashes, target commit) is recorded.
4. Host smoke through a temporary copy of the plugin whose `release.json` has `path` entries for the verified draft bytes and a locally supplied `SHA256SUMS` from the same directory, so the hook installs the candidate and never v0.1.1; the installed hashes are checked against the candidate. The owner names the Hosts and the install root it touches (an existing user settings file is never overwritten); synthetic servers only; it includes the [product §5](../../../specs/product.md) row items marked for the next release's Host smoke. The tracked `release.json` stays unchanged.
5. Final candidate check, then publication: the five draft assets' SHA-256 and the target commit and tag equal the step 3 candidate (a difference stops publication and the affected step is redone); the owner publishes the tag `v0.2.0` and the immutable release; then `gh release verify` and the release attestation are checked and the public asset URLs are fetched unauthenticated and their hashes compared.
6. A PR that points `release.json` at the published v0.2.0 assets with the published `SHA256SUMS` hashes (the same as the candidate).

## S4 Acceptance

- The content diff of the bump shows only the S1 changes (`git diff main -- Cargo.lock crates/codemode-gateway/Cargo.lock` shows only own-package `version` lines).
- Root and Gateway `cargo fmt --check`, `clippy -D warnings` and `cargo test` exit 0 (vector hash, Learn and session vector tests and `tests/plugins.rs` are inside the suites); the installer tests under Windows PowerShell 5.1 and pwsh 7 exit 0 with no failed row.
- `git grep -n "0\.1\.1"` outside archives, `release.json`, perf-effect-proof and the README's first-release sentence returns nothing a later step must change.
- S3 steps are recorded in `artifacts/release-0.2.0/verification.md` (ignored) with their status; unrun steps are NOT_RUN.

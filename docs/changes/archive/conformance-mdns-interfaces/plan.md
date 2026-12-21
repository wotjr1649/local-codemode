# Plan: Join the mDNS receiver on every interface
Status: draft

## Git

Branch `fix/conformance-mdns-interfaces` from main 1434b05. One PR holds these documents, their approval and the change.

## Steps

1. Documents; independent design review; owner approval recorded in `approval.json`.
2. S1 and S2 in `crates/codemode-worker/src/net_os.rs` and `crates/codemode-cli/src/conformance.rs`, with the S5 tests.
3. S3 and S4 edits.
4. Checks (below); independent implementation review; owner gates for commit, PR and merge.
5. On separate owner approvals: delete the unpublished v0.2.0 draft, then release-0.2.0 S3 from step 1 on the merge commit.

## Commands and expected assertions

```text
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
```

Each exits 0; every `test result` line shows 0 failed; Native conformance tests stay ignored.

## Inputs and conditions

Offline builds on this PC. No Native run before an owner-approved release step. The diagnosis script under `.local/` stays untracked.

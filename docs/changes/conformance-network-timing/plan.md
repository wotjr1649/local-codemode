# Plan: Keep network controls outside Worker preparation
Status: draft

## Goal

Implement [S1–S4](spec.md) without changing the product's deadlines, permissions or TCP verdict.

## Files and order

1. **CLI sequencing and cleanup.** In `crates/codemode-cli/src/conformance.rs`, use the existing fixture preparation as preflight for `network-loopback`. Carry the verified case facts into the one network run. Retain the current order for other fixtures. Exercise the actual sequencing with fake time, scripted checks and cleanup counters in the two S1/S2 units. Show the old ordering charges the control interval before making the fix. Keep the new seam private to the CLI and fixed to this case.
2. **CLI cleanup and evidence.** In `net_ext`, split the fallible listener setup in `http_receiver` from starting `Collector`. Acquire both sockets before either thread starts. Test the production pairing path with a fake acquisition that fails on the second call and a drop counter on the first resource. Assert zero collector starts and no port, and check that a successful pair is finished exactly once per collector. Record the setup measurement and check the existing blocked, refused, mismatched and matched outcomes. Ensure all exits with completed setup reach the same finalization as the normal path. Preserve the original failure if finalization also reports a problem. Check the report including the BITS and service observations and the pre-Start refusal path.
3. **Worker TCP results.** In `crates/codemode-worker/src/native_fixture.rs`, use the same TCP result construction for both loopback families, own LAN and external. Keep the generic non-TCP `attempt` behavior. Capture connect duration before the existing write. Add the S3 unit and extend the CLI verdict vectors from S4. Use scripted errors and fixed durations, with a guard that fails if a connect is repeated or a write is invoked after a failed connect.
4. **Contract and review.** Update only the affected passages of `docs/specs/conformance.md`. Check every assertion in the spec against the complete change. Review the setup failure, release of empty Jobs, console signal, BITS cleanup and pre-payload paths independently. Stop for design review if existing checks cannot be preserved or a verdict would change.

## Git

Base `main` at `c858543a9bd88f368a02105cf86b57410a24bda1`. Design branch `design/conformance-network-timing` in the existing checkout. Proposed implementation branch `fix/conformance-network-timing` after approval. Keep design approval records separate from content commits. No automatic staging, commit, push or PR.

## Inputs and conditions

The [workspace](../../specs/workspace.md) rules, [Native gates](../../specs/native-gate.md), [C-09](../../specs/conformance.md#c-09) and the [P5 failure and release rules](../archive/p5-distribution/intent.md) apply. Use the pinned toolchain, unchanged locks and reviewed dependencies. Windows x64, pwsh 7. Set `CARGO_NET_OFFLINE=true` and `RUSTUP_AUTO_INSTALL=0` for development. No real endpoints, Worker, install or system changes in the unit tests.

## Commands and expected assertions

During implementation run the new CLI and Worker tests and both existing TCP verdict tests by name on their owning binaries. Confirm each selects at least one test. Reuse the final root suite for those rows when it includes the same coverage. Under `tether` with the [conformance §2 caps](../../specs/conformance.md#2-commands), require exit 0 from each command.

```text
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
```

Each test summary must have zero failures and no newly ignored tests. Recheck C-02 through C-07, C-10 through C-13, C-16, C-18 and C-20 per §2 and §6, reusing exact evidence where permitted. Verify the diff contains no dependency, wire, Gateway, product policy or unrelated case change. Run the privacy hook on any authorized commit.

## CI

No workflow change or dispatch. Offline tests establish only the code-level behavior. Any replacement release follows the P5 workflow, evidence and publication gates under separate authority.

## Risks

- Stale preflight facts or loss of a guard could authorize an unintended launch. Compare fresh facts and fail before spawn. Test changed, missing and failed observations.
- A late control, failed probe or cancellation can leave resources. Keep the external cap and before/after snapshots. Stop on residue, unverified cleanup or a missing observation. Never clear a lock automatically.
- A slow Worker may still exceed 10 s. Preserve refusal and retain the closed diagnostic. For rollback revert only this change on owner authority, preserve evidence and keep the candidate on hold. A public attestation cannot be withdrawn.

## Dependencies

Before implementation obtain independent design review and owner approval. Before Native use, secure a new owner decision on scope and images. The prior one-shot observation is spent. Recheck the PC, manifest, C-08 and image hashes, then begin with smoke and follow [§3](../../specs/conformance.md#3-b-04-cases) in order. Each case needs its approved controls, a finite cap, snapshots, verified cleanup and a stop on the first mismatch or blocker. Retain stdout and stderr privately, including the original failure. Exact new bytes require the applicable regression and full release checks. Version selection and draft retirement belong to P5.

## Evidence links

The earlier incident is recorded in ignored `artifacts/p5-distribution/verification.md`. Use ignored `artifacts/conformance-network-timing/verification.md` for new redacted evidence, `.local/` for private observations and `.work/conformance-network-timing.md` for progress. No results in this plan.

## Decided

The owner authorized a separate local design on 2026-12-19. The scope is network control preparation, cleanup, TCP observations and regression tests. No further execution is authorized by this document.

## Rejected alternatives

- Extending the production timeout changes the isolation contract and still charges Host controls to the Worker.
- Running controls before admission skips checks on the state root and run directory.
- Treating silent receivers or a timeout as proof cannot distinguish an independent filter or receiver failure.
- Polling the socket table alone can miss a short attempt and supplies no Rust error kind.

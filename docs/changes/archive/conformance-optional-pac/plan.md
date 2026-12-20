# Plan: Separate optional PAC observation from release evidence
Status: draft

## Goal

Implement the [two exact scopes](spec.md) in the existing CLI harness. Preserve ordinary release obligations and the product boundary. This plan describes future work only.

## Files and order

1. In `crates/codemode-cli/src/conformance.rs`, start with the [acceptance vectors](spec.md#acceptance-criteria-and-assertions). Demonstrate the current rejection of the ten-entry list and the absence of scope reporting. Keep the existing full-list tests and their negative cases effective. Use literal expectations independent of the production lists.
2. Resolve the ordered list at `load` for `network-loopback` only. Carry the validated choice through the existing case and fixture path. Keep one case ID and no global mutable mode. Use the same choice for Host route setup, the input assembled by `NetExt::input`, and the report. Check the selected route before any PAC-specific setup or side effect.
3. In the same file, preserve the common control and finalization paths. Update the network evidence checks, including the route loop, load failures, successful calls without a receipt, collector health and residual attribution. Restrict the omission exception to the exact standard shape. Cover completed reports and early returns. Keep `credits` independent of the new field.
4. Review `crates/codemode-worker/src/native_fixture.rs`, `crates/codemode-protocol/src/lib.rs` and `crates/codemode-cli/tests/native_conformance.rs` for compatibility. The Worker already understands null. The ignored wrapper passes its configured manifest, so an old eleven-entry file still selects PAC. The wrapper does not decide S11 eligibility. Do not change it into an approval path or launch it during synthetic checks.
5. Update the [owning contracts](spec.md#contracts-changed), `README.md` and `README.ko.md` together. State the standard omission, unchanged BITS requirement, prior PAC and WebDAV observations, limits of sender attribution, and that direct TCP proof remains mandatory. Preserve approved change folders and historical results.
6. Independently review the diff and the S4 counterexamples. Before an authorized release review, prepare a new private standard manifest from the reviewed fixture definition. Keep the original intact. Check the full ordered list, the candidate images, all other cases, expectations and caps, and record the manifest hash before use. No supplemental observation is required to complete the standard row.

## Git

The local draft branch `design/conformance-optional-pac` starts at `ae85bdc38c6b096d9e75a717c01a470a28bb9d11` on `fix/conformance-tcp-evidence` in this checkout. Keep the diagnostic branches separate. No merge or cherry-pick of diagnostic code. Any later implementation branch must start at the approved design tip. Preserve separate document and approval commits only under individual owner authority. No staging, commit, push or PR in this draft.

## Inputs and conditions

Use the [workspace](../../specs/workspace.md), [Native rules](../../specs/native-gate.md) and [conformance commands](../../specs/conformance.md#2-commands). The planned local checks use pwsh 7, Windows x64 MSVC, Rust 1.100.1, locked trusted inputs, `CARGO_NET_OFFLINE=true` and `RUSTUP_AUTO_INSTALL=0`. Record build conditions and output hashes. A non-reproducible pair stops use of those bytes. This change does not set a new build or workflow policy.

## Commands and expected assertions

After implementation authorization, use the following offline checks. New unit tests use no live sockets, services, processes, Jobs or Native cases.

```text
tether --timeout 600 -- cargo test --locked -p codemode-cli --bin codemode -- pac_scope_
tether --timeout 120 -- cargo fmt --all -- --check
tether --timeout 600 -- cargo clippy --locked --workspace --all-targets -- -D warnings
tether --timeout 600 -- cargo test --locked --workspace --no-fail-fast
```

Require all three focused tests to run, zero failures, no new ignores and exit 0 after the change. Apply [§6 regression rules](../../specs/conformance.md#6-regression-failure-and-retry) including C-02–C-07, C-10–C-13, C-16, C-18 and C-20. Reuse only eligible unchanged evidence. Check the common network assertions with the standard scope and preserve the existing full observation vectors. Keep Native tests ignored during offline verification.

For later, separately authorized live checks use the unmodified C-09 syntax in §2. Recheck support, a disposable stage, image pins, manifest scope and digest, no stale process or lock, C-08 and the [§3 order](../../specs/conformance.md#3-b-04-cases) starting with synthetic smoke. Apply the reviewed before and after observations and stop rules to each case. The standard network check has its existing 60-second external cap. Follow the rest of the required regression and [release sequence](../../specs/conformance.md#10-release-run-on-the-release-bytes) only when eligible and authorized.

## CI

No workflow edit, dispatch or hosted Native run. Release evidence requires the reviewed release bytes under [S11](../archive/p5-distribution/spec.md). No developer build or supplemental observation can replace them.

## Risks

- A stale private manifest still requests PAC. Verify the intended scope and exact digest before execution. A conflict after execution disqualifies the evidence. Keep the original report and safety observations.
- BITS and WebClient may still change state within the documented bounds. PAC absence provides no guarantee about namespace lifetime. Any first difference still stops the run.
- To roll back, stop using the new CLI and manifest together and return to the previous reviewed pair under its original rules. Preserve both sets of records. Never relabel or erase an earlier failure.

## Dependencies

The [timing](../conformance-network-timing/spec.md) and [TCP evidence](../conformance-tcp-evidence/spec.md) changes must be present. Independent design audit and explicit owner approval of the final digests precede any build. Implementation, private evidence access, Git actions and each live or shared action require their own authority.

## Evidence links

- [Private progress](../../../.work/conformance-optional-pac.md)
- [Private verification](../../../artifacts/conformance-optional-pac/verification.md)

Keep raw evidence in the appropriate ignored trial directory. Record only reviewed summaries and digests in the private ledger.

## Decided

The owner selected the standard and supplemental lists in [S1](spec.md#s1-select-exactly-one-scope), with BITS and direct TCP still mandatory. Standalone PAC and BITS attribution trials are outside this plan.

## Rejected alternatives

- A generic skip switch could remove mandatory evidence.
- Treating a missing result as an intentional omission would hide failed controls.
- Removing BITS would give up the distinct assertion on requests and background-job cleanup.
- Waiting for the first difference to disappear would hide a safety stop.

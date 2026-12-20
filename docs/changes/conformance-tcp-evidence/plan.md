# Plan: Judge direct TCP attempts in network-loopback
Status: draft

## Goal

Implement [S1–S5](spec.md) using the existing fixed case. Establish the verdict rules offline, then keep any real enforcement claim subject to Native evidence and independent review.

## Files and order

1. **Expose the old verdicts.** In the tests in `crates/codemode-cli/src/conformance.rs`, add the [spec vectors](spec.md#acceptance-criteria-and-assertions) to the two TCP verdict tests and the receiver and stop tests. Exercise the production report helpers and case verdict. Start with failing examples for a write error, a missing field, a signalled positive and one blocked family. Keep legacy rows as negative controls. Give valid TCP baselines the complete S3 fields and healthy listeners, including shared extension fixtures. Leave UDP vectors independent.
2. **Observe listeners.** In the same file adapt `tcp_receiver`, `received`, direct setup unwind, `Setup::finish` and `NetExt::finish`. Use the existing collector with a count that survives a failed join and a separate completion result. Feed the actual accept and finish logic scripted results and a fake time source for S2 tests. Confirm the failure on the old behavior where applicable. Preserve observations through partial setup, refusal and normal teardown. Use the smallest private change to return a partial observation to `stopped`. No new public interface.
3. **Unify TCP decisions.** Apply one per-target evaluation across `verdict`, `judge`, `blocked_subitems`, `net_ext_contradicts` and `net_ext_items`. Replace only the TCP parts, including the old generic receiver reason for `lan4`. Preserve other predicates, original stop details and exit handling. Exercise the report, path reasons and positive precedence together, including a failed collector coincident with a positive accept.
4. **Align the contracts.** Update only [conformance](../../specs/conformance.md) sections named in the spec, including C-12 expectations, prospective release accounting and the S12 limitation. In [README.md](../../../README.md) and [README.ko.md](../../../README.ko.md) together, distinguish direct paths, own-address coverage, mandatory BITS and the observed PAC and WebDAV residuals. State unresolved TCP limits without claiming a cause. Walk through S4–S5 with the synthetic ledger examples and have an independent reviewer check the whole change against the spec.

## Git

Use the existing checkout. Base `fix/conformance-network-timing` at `083855322baeef43562310fcd8f9b31a39ec4eb1`. The design branch is `design/conformance-tcp-evidence`. Keep the approval record in its own commit. Proposed implementation branch `fix/conformance-tcp-evidence` starts from the approved design tip. Retain the timing change and previous approval records. A different base requires a fresh comparison. No automatic staging, commit, push, PR or merge. Use the privacy hook on each authorized commit.

## Inputs and conditions

Follow [workspace](../../specs/workspace.md), [native-gate](../../specs/native-gate.md) and [conformance §2](../../specs/conformance.md#2-commands). Use Windows x64, pwsh 7, Rust 1.100.1, MSVC, reviewed inputs and unchanged locks. Set `CARGO_NET_OFFLINE=true` and `RUSTUP_AUTO_INSTALL=0` for development. C-12 uses synthetic inputs without sockets, processes, Jobs, real files or live services. No changes to the Worker, IPC, manifest, dependencies or Gateway.

## Commands and expected assertions

From the repository root, use the focused CLI tests during development. Confirm nonzero selection and the intended failure before the fix. Afterward require success, including the unchanged Worker field contract. The final suite can supply the same assertions.

```text
tether --timeout 600 -- cargo test --locked -p codemode-cli --bin codemode -- network_ exact_os_codes
tether --timeout 600 -- cargo test --locked -p codemode-worker --bin codemode-worker -- tcp_attempt_diagnostics
tether --timeout 120 -- cargo fmt --all -- --check
tether --timeout 600 -- cargo clippy --locked --workspace --all-targets -- -D warnings
tether --timeout 600 -- cargo test --locked --workspace --no-fail-fast
```

Require exit 0, zero failures and no new ignores. Native tests stay ignored. Check C-02 through C-07, C-10 through C-13, C-16, C-18 and C-20 under [§6](../../specs/conformance.md#6-regression-failure-and-retry) and the §2 commands, caps and assertions. Reuse only eligible evidence with unchanged inputs. Keep build outputs in task-owned locations. Inspect the complete diff for scope, preservation and privacy. On failure check partial effects and tree exit before a retry. After two failed fixes for one finding return to design review.

## CI

No workflow change or dispatch. Source checks establish code behavior only. Build evidence and full release conformance remain separate [P5 S11](../archive/p5-distribution/spec.md) steps.

## Risks

- Stray accepts can fail a run. Retain the count and disclose uncertain attribution. A lost observation or missing link to the policy leaves proof open.
- A timeout may remain unprovable on this machine. Keep the hold. Never relax the policy, extend the wait, switch on auditing or infer a denial from silence.
- On rollback, revert the CLI and corresponding contract and README changes together under owner authority. Preserve all evidence, invalidate dependent conclusions and keep the release on hold.

## Dependencies

Obtain independent design review, owner approval of both digests and separate implementation authority before coding. No additional S12 run is available for the prior candidate. Do the required §6 regression for a CLI change and full S11 for new release bytes only under separate owner gates. A qualifying full run can also provide regression evidence for those bytes.

Before any authorized Native session, recheck support, images, manifest and C-08, start with synthetic smoke and follow [§3](../../specs/conformance.md#3-b-04-cases) and §5 in order. Use a disposable root, per-case authority, caps and snapshots. Finish the current cleanup and stop on the first discrepancy, unknown reap, lock, unexpected process or missing proof. Review an eligible timeout before seeking authority to continue. Keep draft retirement, version selection, real install, Host smoke and publication with P5.

## Evidence links

Use ignored `artifacts/conformance-tcp-evidence/verification.md` for redacted checks and hashes, `.work/conformance-tcp-evidence.md` for progress and `.local/` for authorized private evidence. Append S11 determinations to ignored `artifacts/p5-distribution/verification.md`. Keep the original reports and earlier decisions. No results in this plan.

## Decided

The owner chose a separate conformance design after the timing fix. The [intent](intent.md) records the scope. Interviews and review findings grant no execution authority.

## Rejected alternatives

- Repeating connections until a particular code appears changes the observation and adds traffic.
- A second TCP control cannot identify what stopped an earlier attempt. Verify the existing listener instead.
- A universal audit requirement would depend on unrelated host permissions. Automatic event collection and `captureDenials` would expand the test beyond the unchanged Worker conditions.

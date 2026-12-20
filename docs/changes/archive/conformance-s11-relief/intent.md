# Intent: Relieve three over-strict S11 evidence rules
Status: draft

## Problem

Three S11 evidence requirements can prevent release qualification even when the conditions that matter for the product's threat model hold. A fixed letter volume without ACLs (exFAT, FAT) is mandatory for `file-canary` although many PCs have none. A direct TCP connect timeout needs Windows Filtering Platform audit records that the review may not enable. Any difference in the AppContainerNamedObjects group stops the run, although Windows can finish that cleanup later. Each blocks release evidence without adding assurance the product claims.

## Outcome

The three rules are relaxed in the contract text. The conformance harness code, its automatic verdicts and its exit codes do not change. The relaxed rules are applied when the S11 ledger is judged, the pattern [conformance §10](../../specs/conformance.md#10-release-run-on-the-release-bytes) already uses for `network-loopback`.

## Affected users and systems

Release reviewers who judge the S11 ledger, and the contract documents they follow. Product behavior, the Worker, isolation, Broker, Gateway and users' installs do not change.

## Constraints

- Keep MXC Native PSEC only, the per-run Ready observation, fresh Workers, the four direct TCP requirements, BITS, supervision, independent observations and the stop rules not named below.
- No code, test, Cargo or Native run belongs to this change. An unrun check is never PASS.
- The repository is public: no machine-specific data or results in tracked files.

## Decisions

Owner decisions of 2026-12-20:

- A PC without a fixed letter volume without ACLs records that `file-canary` sub-item as a limitation, not a blocker. Behavior there stays UNKNOWN and is investigated if users report issues. If such a volume exists, the check runs and counts as before.
- A direct TCP connect timeout counts as a connect denial when the attempt completed, the Host control on the same path succeeded, the local receiver was healthy with zero additional accepts, and isolation, Ready, supervision, Worker completion, cleanup and the independent observations are clean. AppContainer loopback and network blocking drops packets silently, so a timeout is the expected signature. WFP 5157/5152 records are no longer required and auditing stays disabled.
- In the AppContainerNamedObjects group only, a removed entry, or an added entry that is gone in a read-only snapshot taken 10 s later, is Windows deferred cleanup, not residue.

## Open questions

None for the draft. Design approval and every execution remain separate decisions.

## Acceptance criteria

1. Each rule appears once in the owning contract and is repeated consistently in the p5-distribution and README text that restated the old rule.
2. The automatic `blocked` and exit 3 of `network-loopback` and `file-canary` are stated as unchanged.
3. Every other blocker, mismatch, refusal, unrun item, residue group and stop condition keeps the row incomplete.
4. No result, PASS claim or machine-specific value is written.

## Scope, exclusions, dependencies and permissions

Documents only: [conformance](../../specs/conformance.md), [native-gate](../../specs/native-gate.md), the [p5-distribution](../archive/p5-distribution/spec.md) intent, spec and plan, and both READMEs. It builds on the [TCP evidence](../conformance-tcp-evidence/spec.md) and [optional PAC](../conformance-optional-pac/spec.md) changes, whose approved folders and historical records stay as they are. It authorizes no implementation, Native run, Git action or release step.

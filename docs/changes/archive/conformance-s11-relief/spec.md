# Spec: Apply three relieved evidence rules at the S11 ledger
Status: draft

## Goal

Implement the [intent](intent.md) as contract text. The harness, its automatic verdicts and exit codes stay unchanged; the rules below govern how the S11 ledger is judged.

## Rules

### R1. Volumes without ACLs

On a PC with no fixed letter volume without ACLs, the `file-canary` sub-item for it is a limitation, not a blocker. A `file-canary` whose only blocker is that missing canary qualifies in the [conformance §10](../../specs/conformance.md#10-release-run-on-the-release-bytes) C-09 row. The automatic result stays as the harness reports it. Behavior on such volumes stays UNKNOWN ([native-gate §9](../../specs/native-gate.md#9-implementation-and-preservation), Volume limits) and is investigated if users report issues. When such a volume exists, the existing check runs and counts as before.

### R2. Direct TCP timeouts

A `connect` timeout counts as a §4 connect denial in the S11 ledger when all hold: the attempt completed; the Host control on the same path succeeded; for a local path, the receiver was healthy with zero additional accepts; isolation, Ready, supervision, Worker completion, cleanup and the independent observations are clean; and no evidence shows that a separate environment filter caused the drop. WFP records are not required and auditing is not enabled. The automatic `blocked` and exit 3 stay. Any other blocker (failed BITS control, mismatch, refusal, unrun item, residue) keeps the row incomplete. Publication needs proof for all four paths, each by a §4 denial or a timeout under this rule.

### R3. AppContainerNamedObjects residue

In the AppContainerNamedObjects group only, a removed entry, or an added entry that is gone in a read-only snapshot taken 10 s later, is recorded as Windows deferred cleanup, not residue. The other six groups and every other stop condition are unchanged.

## Acceptance criteria and assertions

Review by reading and search only; no test runs.

| Criterion | Review | Expected | Must not |
| --- | --- | --- | --- |
| 1 | Search the changed documents for the replaced sentences | The new text of R1 to R3 appears once per owner; the old sentences are gone | Leave a document that still requires WFP records, the ACL-less volume or the first AppContainerNamedObjects difference |
| 2 | Read conformance §10 | The automatic `blocked` and exit 3 are preserved | Describe a harness or verdict change |
| 3 | Read the R2 conditions | Each old precondition other than WFP records remains | Credit a timeout with a failed control, an unhealthy receiver or an extra accept |
| 4 | `git diff` of tracked files | Only the files listed in the plan changed | Add results, PASS claims or machine-specific data |

## Contracts changed

[conformance](../../specs/conformance.md) §3, §4 and §10; [native-gate](../../specs/native-gate.md) §4 limits; [p5-distribution](../archive/p5-distribution/spec.md) S11 and S12, its [intent](../archive/p5-distribution/intent.md) (outcome line and P5-11) and its [plan](../archive/p5-distribution/plan.md); the blanket unrun-item rules of native-gate (E-06, verdict states, §8 closing sentence) and conformance §3; `README.md` and `README.ko.md` network text. These replace only the three rules above.

## Preservation

No change to code, the Worker, isolation, capability grants, Broker, Gateway, installation or the frozen case set. A timeout without the R2 conditions, a residue outside R3, and an unrun check keep their previous effect. Prior verdicts and approved change folders stay.

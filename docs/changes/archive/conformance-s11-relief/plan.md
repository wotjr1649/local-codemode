# Plan: Edit the contracts for the three relieved S11 rules
Status: draft

## Goal

Apply the [three rules](spec.md) to the contract text. Documents only.

## Files and order

1. `docs/specs/conformance.md`: §3 Order and stopping (R3), §4 file-canary other volumes (R1), §10 C-09 row (R1), the direct TCP timeout section (R2) and the closing residue sentence (R3).
2. `docs/specs/native-gate.md`: the §4 Limits sentence on volumes without ACLs (R1), and the unrun-item rules of E-06, the verdict states and the §8 closing sentence.
3. `docs/changes/archive/p5-distribution/intent.md` (outcome line and P5-11), `spec.md` and `plan.md`: the S11 C-09 row, S12 (iii), the conformance link line and plan items 10 and 11 so they match the above.
4. `README.md` and `README.ko.md`: the TCP timeout paragraph (R2), edited together.

## Git

Branch `design/conformance-s11-relief` from `main`. No staging, commit or push without the owner's request.

## Inputs and conditions

The owner decisions of 2026-12-20 in the [intent](intent.md). No Native, build or test run and no private evidence read.

## Commands and expected assertions

- `devflow-check.cjs stage` and `approval` for this folder: both report the intent and design state.
- `git diff --stat`: only the files above and this folder.
- A search of the changed documents for `WFP`, `mandatory` near the volume rule and `first residue` shows no stale requirement.

## CI

No workflow edit, dispatch or hosted run.

## Risks

- A timeout also fits a drop by another filter. R2 keeps the independent-filter exclusion and the clean-observation conditions, and the limit stays disclosed.
- Deferred cleanup could hide a real leak. R3 requires the entry to be gone 10 s later and covers one group only.
- To roll back, revert this change; the earlier rules return unchanged.

## Dependencies

The [TCP evidence](../conformance-tcp-evidence/spec.md) and [optional PAC](../conformance-optional-pac/spec.md) changes are present. Independent review and explicit owner approval of the digests precede any use of these rules in a ledger.

## Evidence links

- [Private progress](../../../.work/conformance-s11-relief.md)
- [Private verification](../../../artifacts/conformance-s11-relief/verification.md)

## Decided

The three owner decisions of 2026-12-20 in the intent. The harness stays unchanged.

## Rejected alternatives

- Changing the harness verdicts or exit codes: it would rewrite the original failing records.
- Keeping WFP records as an optional aid: auditing stays off and the owner removed the requirement.
- Relaxing all residue groups: only the AppContainerNamedObjects group is known to finish cleanup late.

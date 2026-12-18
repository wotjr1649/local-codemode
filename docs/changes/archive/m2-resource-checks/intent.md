# Intent: M2 resource use and evidence quality
Status: draft

## Problem

M2 verification at ec534e6 left several questions for operators. Kernel pool counters kept growing across
otherwise clean executions. Checking large conformance reports spends most of its time and managed allocation
on the recursive walk for duplicate property names. A synthetic report with an unreadable nested name can
also pass the old walk when a property getter supplies null. The N-08 observer counted all starts but lacked
an exit message in each of two observations. Accepted isolation exceptions and the upstream chrono maintenance warning also need
explicit follow-up before anyone considers broader use.

## Outcome

Preserve the tested M2 candidate and its narrow scope. Account for the observed growth as far as existing records
permit. Make report checks cheaper while preserving all refusal rules. Explain what the observer evidence can
establish, reconcile the known exceptions and keep the dependency decision current.

## Affected users and systems

The operator of [regate](../../specs/regate.md) and the reviewers of [conformance](../../specs/conformance.md)
evidence. Only the PowerShell report walk, its synthetic checks and three operator contracts are candidates for
tracked implementation edits. Keep analysis and measurements private.

## Constraints

- Follow [AGENTS.md](../../../AGENTS.md), [workspace](../../specs/workspace.md) and the
  [Native gate](../../specs/native-gate.md). Keep fresh Workers, all isolation requirements and all failure states.
- Maintain the installed row, both release images, the M2 branch and all prior records. Work from a new branch.
  Do not run the product, the observer, live fixtures, extra load or a new regate sequence.
- No Host, system or dependency changes. Keep machine details, measurements, identifiers and raw records out of Git.
  Use only bounded, non-elevated read-only analysis and synthetic or pinned report checks under supervision.

## Decisions

The owner requested all five follow-ups in priority order. The existing fixture restriction makes environment
reuse and permission changes unsuitable responses to memory pressure. Prior Host results stay specific to their
observed sessions. Version metadata alone does not block independent work.

Proposed defaults are to investigate with retained evidence, limit implementation to the report validator and its
checks, and document the continuing operational limits. Attribute only what the evidence supports. A new Native
run or a change to the observer's verdict belongs to a separate decision.

## Open questions

None.

## Acceptance criteria

- AC-1. Reconcile pool allocation, free and byte counters with independent execution counts and the pinned source.
  Record the control, gaps, unexplained differences, operating limit and what would resolve the attribution.
- AC-2. Keep decisions on the original JSON. Pass C-24 and the comparison corpus. Preserve duplicate detection,
  including late and deeply nested repeats. Refuse attempted inspections of unreadable names, even when the
  earlier check accepted them, with a fixed error distinguishable from a duplicate. Recheck original evidence
  for the affected condition.
- AC-3. Show lower median processing time and cumulative managed allocation on a retained report and a large
  synthetic report using the paired protocol in the [spec](spec.md). Record smaller inputs, tails and limits.
- AC-4. Reconcile N-08 creation, notification, accounting and cleanup records per observation, including the
  command order around any discrepancy. Preserve the actual gaps in evidence.
- AC-5. Tie every compiled exception to its evidence, residual status and recheck condition. Retain the separate
  limits of the capability survey and all original verdicts.
- AC-6. Recheck both locks and the current advisory and upstream disposition under [D-15](../../specs/decisions.md#d-15).
  Keep the monthly review and retain the distinction between a maintenance warning and a tool failure.
- AC-7. Verify tracked scope, preserved inputs, private evidence placement and public text. Obtain independent
  reviews of the design and result.

## Scope, exclusions, dependencies and permissions

This is a follow-up to [M2 follow-ups](../m2-followups/intent.md). It requires access to the earlier local evidence,
the pinned SDK source and public primary documentation. No new integration, deployment, external diagnostic
transmission, automation, service or driver action, elevated trace, permission experiment or scope expansion.
Reuse the current monthly command receipts when valid. A new online C-23 run requires explicit authority.
Design approval, each commit and publication remain separate owner decisions.

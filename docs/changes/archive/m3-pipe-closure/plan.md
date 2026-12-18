# Plan: M3 pipe closure evidence
Status: draft

## Goal

Prepare the [intent](intent.md) and [spec](spec.md) for independent review. The current scope ends at
documents. This plan is not a command queue or an execution record.

## Files and order

### Now, documents only

1. Keep these three drafts together. Preserve the earlier [authorization](../m3-authorization/plan.md) and
   [pressure](../m3-pressure-observation/plan.md) changes, their approvals, failure history and all fixtures.
2. Check the C1-C6 rules against the actual test boundaries and the full selector matrix below. Check
   relative links, language, whitespace, privacy and that no existing file was changed by this proposal.
3. Obtain independent review of this exact text before seeking formal change approval. The owner's decision
   on the criteria does not grant Build or execution authority. Keep a future approval record separate.
   Do not reuse a prior inventory seal after the source set changes.

### Future design and Build gates, separately authorized

1. Reconcile the amendment with the existing intent, spec, plan and [conformance §8.3.1](../../specs/conformance.md)
   using a separately approved change. Carry the C6 limitation into the evidence contract. Do not overwrite
   historical approvals. Confirm the R2 source pins and the C1 error mapping pin, R5 forwarding behavior,
   R7 precedence, R10 timing sums
   and ownership rules before modifying tests. Stop if the implementation would require a new privilege,
   product change, new native call, timeout increase or additional I/O.
2. Limit future code edits to pressure-specific test code in
   [Gateway run.rs](../../../crates/codemode-gateway/src/run.rs). Preserve the production writer,
   `Counting`, `Taking`, the shared fixtures and all existing ordering tests. No extra job or poll.
   Review the feasibility of proving no read from the existing reader gate and exit before editing p1.
3. Retain the p1 job's actual terminal category and apply C2 to the Closed shape only. Keep the two
   good cases and all adverse cases in p1's existing ending table. Do not move that table to p2.
4. Have the R5 wrapper retain the target flush outcome while forwarding its inner result unchanged.
   Evaluate the single routed write and lack of intervening results **at the eligible result** (D1).
   Preserve both existing clocks and the pressure-only bounded call's distinction between closed-channel
   failure, timeout and other outcomes. If a result cannot be identified, block the claim.
5. For p4 require the target's own terminal flush result (D2), not a ledger flag. In `queued_cell`,
   apply the Quit-bound witness only to the normal Foreign closing proof. Leave the p3 Gate/drain
   witness and every abort plan unchanged (D3). Check the C3 terminal predicate independently of
   `REJECTED(ForeignIo)`. Apply C4 only to p9. Use the same pure terminal predicates in p2's C5 tables.
6. Review the exact diff and prove the unchanged branches and negative controls remain covered. Recheck
   the older closure assertions separately. If any required fact is unavailable, preserve the failure
   and stop. Do not make a later write, insert a wait or reinterpret another test to supply evidence.

## Selector order and assertions

The order below expands the [original schedule](../m3-pressure-observation/plan.md). Every name is relative
to `run::relay_order::` in the Gateway library test target. No selector is currently released for execution.

| Key | Exact name | Criterion | Required result |
| --- | --- | --- | --- |
| p1 | `controls_b4_pressure_probe_capability` | PO-AC-1 | Both loaded shapes and unloaded contrast, C2 and p1 tables. |
| p2 | `controls_b4_pressure_probe_fails_closed` | PO-AC-2 | Existing rule and latch controls plus pure C5 terminal cases. |
| p3 | `controls_b4_pressure_probe_rejects_unstarted` | PO-AC-2 | Original queued Gate rejection, drain and abort controls. |
| p4 | `controls_b4_pressure_probe_rejects_foreign_io` | PO-AC-2 | Foreign rejection plus C3 on both revisions, original abort plans. |
| p5 | `controls_b4_pressure_probe_rejects_replaced_worker` | PO-AC-2 | Original replacement rejection and handle checks. |
| p6 | `controls_b4_pressure_probe_teardown_paths` | PO-AC-5 | Every existing lifecycle, failure and teardown case. |
| p7 | `controls_b4_pressure_v2_unloaded_gated` | PO-AC-4 | Negative unloaded window and completed flush before peer release. |
| p8 | `controls_b4_pressure_v2_observed_delayed_read` | PO-AC-3 | Unchanged loaded verdict, receipt, reply, flush and EOF. |
| p9 | `controls_b4_pressure_v2_observed_reader_closed` | PO-AC-3 | Loaded verdict and C4 for both revisions, separate C3 evidence. |

## Future verification and stop rules

- A new candidate requires separate owner authority, a fresh input comparison and an independent review
  of all affected fixtures. Do not replay the stopped set. Preserve the approved isolation, no-transmission,
  preflight, independent process observation, external stop controls and verified cleanup conditions.
- Only after those gates, use the original exact one-selector invocation and limits from the pressure
  plan. One reviewed revision and one input set for all nine. Require a single selected nonignored pass,
  zero failures, exit zero, and every named observation per selector and revision. Stop at the first
  failed, missing or uncertain check. Keep workload, observation, inventory and cleanup failures separate.
- Preserve R12 B-3 for any failed calibration and B-4 for the existing ordering selectors. Do not run
  the Gateway full suite while it would repeat a prohibited or held selector. Never remove, ignore or
  filter one to claim PO-AC-6. A future release needs separate review and authority for all included tests.
- The root workspace is independent of the Gateway test hold. Both workspaces still owe their exact
  formatting, lint and test checks under [AGENTS.md](../../../AGENTS.md), with Native tests kept ignored.
  Retain both locks, core inputs, golden vectors, original fixture lists and mandatory N-10 evidence.
- Record the limited claim and all R11 limitations including L8. Require independent review of the
  complete evidence before any acceptance decision. No automatic fallback, second trial or partial credit.

## Git and evidence

Follow the [workspace contract](../../specs/workspace.md) and repository privacy rules. Keep raw evidence
private and reviewed summaries separate from this plan. A future Build needs a dedicated non-default
branch and the owner's approval of each commit. Do not stage, commit, push, generate approvals, replace
a reference or activate a validation route as part of this document change.

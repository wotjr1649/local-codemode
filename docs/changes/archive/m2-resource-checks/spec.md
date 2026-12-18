# Spec: M2 resource use and evidence quality
Status: draft

## Goal

Deliver the [intent](intent.md) by improving large-report validation without changing what evidence is admissible.
Keep the operating limits visible to the operator of the existing M2 fixtures.

## Rules

### R1. Bound the memory claim

Reconcile the existing workload windows and non-product controls with passive, aggregate pool measurements
from the same boot when available. Count known fixture executions independently of the counters. Separate
cumulative allocations, frees and bytes. A prefix aggregate includes its component tags. State any sampling gaps,
control activity, uncertainties in attribution and differences from the explicit policy. No inference of a leak-free
host from process cleanup or of a permanent driver leak from tags. Preserve finite approved use and defer any
expansion to sustained use pending owner review of attribution or an applicable upstream resolution and bounded
revalidation. Reusing an environment or narrowing the deny list would change the isolation contract.

### R2. Check the original JSON tree

In [regate](../../../scripts/regate.ps1) change only `Test-NoRepeatedNames`, the shared `Get-JsonNameCount`
inspection boundary and the self-test. Keep their call sites. The walk remains in `Test-CaseReport` on the
selected, live JsonDocument before object conversion. Use PowerShell 7 and the existing System.Text.Json API.
Process object members and array elements in encounter order without recursive PowerShell calls. Keep active
enumerator frames bounded by document depth and membership state for names in open objects. Each object starts
with its own empty ordinal, case-sensitive set of decoded property names. Siblings have independent scopes.
Scalars add no names. An empty string is a valid property name.

- A completed walk emits just Boolean true. The first repeated decoded name in the same object returns just
  Boolean false. Preserve the existing duplicate reason. No need to walk an unread suffix after a duplicate.
- An inspection failure terminates with the fixed message `cannot inspect report member names`. No Boolean,
  partial output, inner exception text, offending name, input or synthetic marker may escape on any stream.
  This includes a thrown getter or enumerator error and any missing or non-string decoded name, including a
  null getter result. Reject these before any string coercion or set insertion. Also fail this way on a disposed
  or undefined element or a non-element passed to the walker. Recognize missing kinds explicitly because a
  getter can return null without throwing.
- Apply the same inspection rule in `Get-JsonNameCount`, the first full name enumeration for
  `Get-CaseReportLine` and `Get-JsonOnly`. Keep a count of zero for absent or ordinary non-object fields.
  On a live immutable object, inspect every member name before returning a count or using the existing
  second exact-name scan. Preserve normal selection and alias checks. A successfully parsed line with
  an unreadable top-level name fails inspection even if no case has been selected yet.
- This also covers later field checks in `Test-CaseReport`, even if the walk found an earlier duplicate,
  and the retained report path `Test-LineKey` through `Test-ReportKey`. If a later inspection actually
  encounters an unreadable name, propagate the fixed failure instead of an earlier accumulated diagnostic.
  Use the existing outer failure handler. Do not add a whole-tree walk to draft or change its key scope.

Readable reports retain their existing decisions. The only intended differences are refusal where an inspected
name was unreadable but accepted and the fixed diagnostic for failed name inspection. Recheck original evidence
and report any affected record to the owner before relying on it. Do not change syntax failure handling, parser
options or depth, case/NUL protections on consumed fields, number and key types, exit pairs, exceptions, row
judgments, evidence selection, report conversion, cleanup or document lifetime. Unrelated metadata names
that differ in case, contain NUL or use distinct Unicode sequences remain distinct unless the decoded strings
are ordinally equal. No class compilation, new process, file cache, module, runtime floor or dependency in
the validator. Other readers and malformed values outside name inspection keep their existing behavior.

### R3. Compare like workloads

Use the same reviewed local harness and bind the input script to its exact SHA-256 for each revision. Keep the
original harness and prior logs. A reviewed local adapter may substitute only the source bytes from the base blob
or the candidate, the verified pin and the original helper directory for path resolution. Keep the workload and
timing code identical. Extract the same fixed functions. Never run the step dispatcher or evaluate
report text. Use the same pinned real report and matching key, plus synthetic 4 KiB and 1 MiB reports. In each of
three fresh processes per size per revision use three warmups and twenty timed valid pairs. Interleave the
base and candidate with their order reversed across rounds as in the [plan](plan.md). The earlier unpaired
baseline is exploratory only and remains in the evidence. Require rejection of a wrong key, a supervisor timeout and a duplicate case before timing.
Check the success path, key, case, verdict and draft slice in every iteration. Abort on any incomplete series.
Use a separate synthetic safety corpus for late duplicate, alias and depth checks.

Compare all 60 observations per size, keeping slow observations. Use the mean of the middle two sorted values
as median and nearest rank for p95. Compare validation plus the consumer on each input with the same measure
on the base. Report absolute and relative time, p95, per-process medians, median cumulative managed allocation
and peak working set privately. Record process startup, file I/O, Native execution and full draft assembly as
excluded from the timed section. Cumulative managed allocation includes transient runtime work. It does not
measure retained memory. This is an operator experiment, never a timing assertion in CI.

Proposed acceptance thresholds for both the retained report and 1 MiB are at least 30% lower median elapsed time
and 50% lower median managed allocation on each. For 4 KiB require median allocation no greater than the base.
Investigate a slower median or p95 on any size before closing. Timing variation, machine load and any
incomparable measurement are disclosed. Do not discard, replace or average away a failed comparison.

### R4. Preserve observer semantics

Review the two retained N-08 sets independently. Require the approved list and referenced file hashes before use.
Compare original event totals, distinct identities, command order, later event delivery, final accounting evidence,
module coverage, control detection and the separately recorded process-object waits. Exit messages carry a PID
only. Do not assign one across a reuse or ambiguous generation. Missing evidence stays missing. A later event
does not prove when a packet was dequeued. Document possible causes and which the records can distinguish.
The observer and regate verdicts, thresholds and retry counts remain unchanged. Do not credit a missing
notification as a delivered one or treat a notification count as proof of cleanup.

### R5. Reconcile existing exceptions

Cross-check the compiled exception identifiers and conditions with the retained case and controller records.
For every entry record the affected case, observed status, scope limit, owner disposition and evidence needed
to reconsider it. Keep command status, row eligibility and isolation claims separate. Separate unreadable
survey entries and unchecked pipes from verified results. Retain all FAIL, blocked and unknown items. No
new access tests, policy edits, side effects or suppression of exceptions.

### R6. Dependency maintenance

Follow [D-15](../../specs/decisions.md#d-15). Recheck the current public advisory and upstream release, locked
reverse dependency and absence from the other lock. Verify current-window C-23 receipts and the structured
warning against unchanged inputs. A frozen local comparison supplements the receipts and does not refresh them.
Do not label a cached run a fresh online check. Preserve warnings. Stop the affected check for a failing command,
missing expected entry, changed disposition or mismatched inputs. No automation, fork, patch, ignore or upgrade.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
| --- | --- | --- | --- | --- |
| AC-1 | Counter and execution reconciliation | Retained windows, endpoint, pinned source | Totals, release path, uncertainty and next evidence identified | Attribute all system traffic to the product |
| AC-2 | C-24 and differential corpus | Real and synthetic JSON, including negative controls | One Boolean on readable trees, same duplicate decisions, fixed inspection failure | Convert before checking or ignore a subtree |
| AC-3 | Same-harness comparison | Three sizes under R3 | Complete controls and R3 thresholds | Count the draft slice twice or relabel allocation as retention |
| AC-4 | Event and report reconciliation | Each retained observer set | Accounted starts, exit gaps and cleanup evidence distinguished | Change N-08 or fabricate an event |
| AC-5 | Exception matrix | Source, reports, survey and contracts | Each entry and uncovered surface remains explicit | Expand access or upgrade a verdict |
| AC-6 | D-15 review | Locks, release and advisory, C-23 and cached JSON | Current disposition and recheck trigger retained | Hide a warning or treat a cache as a refresh |
| AC-7 | Scope, privacy and independent audits | Proposed and final diffs | Named paths only, preserved inputs, no unresolved blocking finding | Publish, change settings or run a live step |

## Contracts changed

- [regate §3](../../specs/regate.md#3-steps) step 4 documents the inspection failure and unchanged equality rule.
  [Section 5](../../specs/regate.md#5-self-test) documents the added synthetic coverage.
- [conformance §5](../../specs/conformance.md#5-n-08-observer) explains exit evidence limits and the independent
  cleanup cross-check. Its §7 and [Native gate §6](../../specs/native-gate.md#6-creation-and-supervision)
  qualify the kernel memory statements to the scope of the upstream reports. Describe the limits of Verified
  cleanup, the absence of a proven general recovery condition and the caution on sustained use under R1.
  No new public result, gate, permission, system maintenance step or numeric resource limit is defined.

## Preservation

Keep all existing C-24 assertions, all case inputs, the original N-08 observer and control, both Cargo workspaces
and lockfiles, both READMEs, earlier change documents and live state unchanged. Compare the changed sections,
the exact branch base, previous evidence bindings and the seven private input digests. Keep raw inputs private.
Any inconsistent gate input, evidence gap or inconclusive result remains visible in the final report.

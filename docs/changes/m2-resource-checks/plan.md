# Plan: M2 resource use and evidence quality
Status: draft

## Goal

Implement the [spec](spec.md) on a separate branch, preserving the approved M2 evidence and the behavior of the
Native gate. Read-only diagnosis and baseline measurement can precede approval. No implementation starts before
the independent design review, owner approval and verified approval record.

## Files and order

1. AC-1. Recompute the existing pool series, correlate retained activity and trace the path assembly and teardown
   in the pinned source. A short passive endpoint using the previously reviewed operator tool is allowed. Record
   only aggregate measurements and scope limits privately. No Native workload. After approval, qualify the
   kernel memory statements and sustained-use caution in [conformance §7](../../specs/conformance.md#7-known-limits)
   and [Native gate §6](../../specs/native-gate.md#6-creation-and-supervision) in agreement with R1.
2. AC-2 and AC-3. Confirm the baseline using the reviewed operator harness. In [regate.ps1](../../../scripts/regate.ps1)
   add C-24 controls before changing the implementation. Require the original behavior controls to pass on
   readable inputs. Reproduce the missing fixed inspection error on the original source. Keep those controls
   unchanged through the fix. Guard the shared name count and the walk as in R2. Use a single
   iterative depth-first walk with active enumerators and per-object ordinal sets, without recursive PowerShell
   dispatch. Update [regate](../../specs/regate.md) §3 step 4 and §5. Compare the original and new
   implementations on the same corpus and measurements. A failed performance criterion holds completion.
3. AC-4. Reconcile both original N-08 sets and the affected Worker reports. Inspect only the fixed observer's source
   and confirmed evidence inputs. Document the exit-notification limitation and distinct cleanup evidence under
   [conformance](../../specs/conformance.md) §5. No observer execution or behavior change.
4. AC-5. Compare the exception list in the CLI with the original observations and gate contracts. Keep the matrix
   and recheck conditions in the private report. Do not run, reclassify or change a case.
5. AC-6. Compare both locks, current public sources, the existing monthly C-23 receipts and offline evidence under
   [D-15](../../specs/decisions.md#d-15). Leave the monthly rule unchanged.
6. AC-7. Complete the script, documentation, privacy and preservation checks. Review the entire change against the
   base in a fresh context. Bind the review to the resulting revision or exact file contents. Record all findings,
   limitations and owner decisions in the ignored report.

## Git

Base `ec534e6e57b225e9eaae71075b7d7056df29d031` on `m2-followups`. Use `maint/m2-resource-checks` in the same
checkout. The only tracked additions are the three documents here and the approval record. Commit the documents
together, then the approval record alone. Implementation files are only the four named in steps 1–3.
Each commit needs separate owner approval. Never bypass the privacy hook. No push, PR, merge or archive.

## Inputs and conditions

- Non-elevated PowerShell 7, the same reviewed .NET environment for both measurements, and the existing
  pinned tools, checkout, images and SDK. No package installation, Rust edits, application, network fixture,
  configuration edit or new evidence row.
- The original commands and hashes are in the M2 verification record. Compare the approved table with its draft
  allowing only the approval time, the earlier state with the preserved snapshot, and the nine list hashes and
  referenced files with the installed evidence digests. Keep the pinned real report and reference key separate.
- Supervise tests, benchmarks and long commands directly with `tether --timeout SEC --` under the repository
  process rules, with 120 s for ordinary checks, 300 s for dependency diagnostics. Use a unique ignored log
  for each benchmark. After a timeout check the tree and partial outputs before deciding further work. Never
  overwrite or erase prior receipts. Keep all critical inputs pinned. Do not send private evidence to reviewers.

## Commands and expected assertions

- AC-1. Read the fixed aggregate logs, original source, local pinned SDK and selected evidence using bounded
  field-only reads. For the supplemental control run the reviewed
  `pwsh -NoProfile -NonInteractive -File .work/m2-followups-pool-observe.ps1 -Count 16 -IntervalSeconds 1`
  under a 60 s limit. Require exit 0, all records, readable counters and boot continuity for comparison.
  Compare totals independently from entry counts and document alternate causes.
- AC-2. For each C-24 invocation including the base, tests-only and final stages, compare SHA-256 of
  `.local/config/native-fixtures.json` and `.local/config/gate-table.json` immediately before and after.
  Run a reviewed local measurement process in its own tether Job without breakaway. From this process invoke
  only the fixed `pwsh -NoProfile -File scripts/regate.ps1 -SelfTest` child. Check immediate Job accounting
  before and after with QueryInformationJobObject and JobObjectBasicAccountingInformation. Require one
  active wrapper and one total process initially, exactly one additional lifetime process for the known child, just the wrapper
  remaining and no product process or new run entry. Confirm the self-test source uses no external product
  launcher. A missing observation, settings change or extra process invalidates the check. The initial
  exploratory base run does not substitute for this evidence.
- AC-2. Require exit 0 for base and final, all base assertions preserved, and a tests-only failure restricted
  to the new inspection-error expectations. Require positive and negative cases for empty containers,
  sibling objects, arrays of mixed values, empty names, repeated decoded escapes, case and embedded NUL,
  combining characters, a deep object and a late duplicate in a wide array. Exercise the actual report validator,
  including rejection for the exact duplicate reason. Retain tests of consumed names, ambiguous lines and keys.
- AC-2. With a reviewed local PowerShell check, load only the hash-bound function definitions from the base
  blob and candidate in isolated scopes. Never evaluate a report. Compare to the original walker and an explicit
  expected result on those cases plus deterministic nested variations, the parser depth boundary, invalid
  syntax, a disposed document, an undefined element and escaped unpaired surrogates in top-level and nested
  names. Include non-element walker input, a missing optional field, independent alias checks, a nested
  unreadable metadata name without a duplicate, a duplicate before an unreadable probe key with ExpectedKey
  supplied, and the same key in the retained Test-LineKey path. Require a single Boolean on readable walker
  inputs. For attempted inspection failures require termination, no prior output, and only the fixed R2
  message. Capture all PowerShell streams and reject disclosure of a synthetic marker, name or exception
  detail. Exercise both validator and retained-key paths in C-24. Compare baseline outcomes separately for
  the explicitly tightened unreadable-name rule. No other decision change. Keep existing syntax handling.
  Recheck the bound original case reports for unreadable names and compare the two walks on those readable
  reports. Do not execute any report content or include its text in output.
- AC-3. Use the previously reviewed `.work/m2-followups-report-bench.ps1` with `-Size` set per input in fresh
  `pwsh -NoProfile -NonInteractive` processes. Run under `tether --timeout 90 --mem-mb 768` (180 s for
  1 MiB) with `--log`. For each size run both revisions back to back, A for the base and B for the candidate.
  Fix the order before measuring. Round 1 is 4 AB, actual BA, 1024 AB. Round 2 is 1024 BA, 4 BA, actual AB.
  Round 3 is actual BA, 1024 AB, 4 AB. Read A directly from the exact Git blob and B from the reviewed file,
  verifying both independent SHA-256 pins before the warmups. Use the same R3 adapter for both.
  Require nine zero exits per revision, matching byte lengths, complete samples and controls, the R3 thresholds,
  and no missing or silently replaced run. Use private results to compare medians and tails.
- AC-4 and AC-5. Read-only local field checks compare the bound event logs, summary, command reports and
  exception identities with the observer, controller, CLI and gate contracts. Check per-command start and exit
  counts, unique generations, ordering, later traffic, controls and independent waits. Record missing coverage
  and any conflicting observation. No inferred PASS for an unobserved exit or access.
- AC-6. Require `git diff --exit-code ec534e6 -- Cargo.lock crates/codemode-gateway/Cargo.lock` and locked
  `cargo tree --locked --offline --target x86_64-pc-windows-msvc -i chrono` to exit 0, confirming the core chain.
  Check Gateway absence by parsing its lock. Verify the current monthly receipts from both C-23 commands and
  the original offline core report. Repeat only
  `cargo deny --frozen --format json check --audit-compatible-output -D yanked advisories` with
  `CARGO_NET_OFFLINE=true`. Require exit 0 and compare the structured unmaintained ID, title and version.
  Retain the output privately. Inspect RustSec and the latest published MXC SDK for a change of disposition.
- AC-7. Require exit 0 for `git diff --check`, `pwsh -NoProfile -File scripts/privacy-check.ps1`,
  `node .work/devflow/linkcheck.mjs` with the three change documents and all three edited contracts, and
  `node .work/devflow/doc-tokens.mjs defined docs/specs`. Check untracked documents separately before staging.
  Compare the named scope and private digests, check ignored paths with `git check-ignore --no-index`,
  inspect the public diff directly and confirm no product or task process or run entry remains.
  With no Rust, Cargo or toolchain edits, the two full workspace suites are outside this operator-only change.

## CI

Run the listed local checks for this change. C-24 provides durable regression coverage. Do not register a new
workflow or put machine-specific performance, live Windows evidence or the private helpers into public CI.

## Risks

A walker can lose a subtree, mix siblings or change equality. The corpus and existing refusal checks guard those
cases. Short processes and system-wide memory counters leave uncertainty even with clean evidence. Document it.
Do not change the observer, the row or protection policy to obtain a result. If an input changes, stop the affected
comparison. Preserve failed logs. Revert a faulty implementation through an owner-approved change. A revert
cannot undo prior host activity or turn past observations into new evidence.

## Dependencies

The owner approves the two digests, commits and any request to expand scope separately. Independent design
and final reviews, the retained receipts and the previously reviewed local diagnostic tools are required.

## Evidence links

- `artifacts/m2-resource-checks/verification.md`, `.work/m2-resource-checks.md` and
  `.local/proofs/m2-resource-checks/` for this change.
- `artifacts/m2-followups/verification.md` and its bound original local evidence for comparison only.

## Decided

The owner chose the five priorities in order and preservation of the M2 candidate. The proposed R3 thresholds
and the restricted scope of the operator script are submitted with this design.

## Rejected alternatives

- Keep recursive PowerShell calls. They preserve behavior but carry the measured per-node dispatch cost.
- Compile C# at runtime or require a newer JSON library. Both expand the input or runtime requirements and
  runtime compilation adds startup cost. Reuse JsonDocument and ordinal sets already present.
- Convert to a hashtable first. The conversion can discard the duplicate being checked.
- Stack every child in a wide array. This would add a pending item per sibling. Prefer active enumerators.
- Require all exit messages as a new gate or count cleanup as a delivered message. Neither follows from the
  observer contract. Preserve each direct observation separately.
- Run more Workers, pool environments or suppress warning and exception records. These do not establish the
  missing causal link and would change the accepted risk.

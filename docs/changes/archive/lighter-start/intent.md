# Intent: A lighter check before a Worker starts
Status: draft

## Problem

Before every Worker the core scans each reopened root recursively and reads the DACL of every entry ([native-gate §5](../../../specs/native-gate.md#5-native-isolation-policy)): about 22 000 entries under `<windows>\System32` on the development PC. Local analyses of the v0.5.0 main measurement (2026-12-24, ignored evidence) found that this one scan takes nearly all of the core's CPU in a session (median about 2.3 s while a model ran, about 1.2 s on a quiet PC) and the first half of the first `run_code` wait (median about 0.8 s of about 1.8 s). It also hands Windows a deny list of about 500 paths, most of them below a few System32 subfolders; the second half of the wait is mostly Windows building the isolated environment, which a public report puts at about 1 ms per denied path (not measured here). Starting a Worker ahead of the first call would hide the wait but not the CPU, so the owner wants the check made lighter first.

## Outcome

- Each reopened root is scanned one level deep: every direct subfolder is denied as a whole, with nothing below it listed or read, and only the root and the files directly in it have their DACLs read, by the same rules as now.
- The rest of the check stays: before every Worker, no cache, refusal before payload delivery when the scan is incomplete, and the top-level DACL check of every reopened path and of the images.
- A new `file-canary` sub-item proves that a folder deny under a readonly-reopened parent holds for a protected file two levels below it.
- Before any other code, a probe on the existing conformance path shows whether folder denies hold and whether the Worker needs anything below a System32 subfolder; the change ends, or stops for the owner, as [spec R2](spec.md#r2-probe-first) says.
- The core's CPU per first run, the first wait and the deny-list size are measured before and after on the same PC in one session, without a model. The owner then decides on starting a Worker before the first call.

## Affected users and systems

Every user, through a shorter first `run_code` and less CPU per Worker. `policy.rs` in `codemode-sandbox`, the `file-canary` canary list in `codemode-protocol` and its harness in `codemode-cli`; native-gate §5 and §9, conformance §3 and §4, and decisions. The Gateway, `doctor` members, the conformance report fields and README.md and README.ko.md do not change.

## Constraints

- AGENTS.md Boundaries: never relax isolation; minimum read and execute access only; refuse before payload delivery when a check cannot be completed; unproven gates stay BLOCKED.
- Threat model ([D-17](../../../specs/decisions.md#d-17)): untrusted repositories, MCP servers, tool output and generated code are in scope; other local accounts are not.
- Frozen harness ([conformance §6](../../../specs/conformance.md#6-regression-failure-and-retry)): no new case; the canary is a new sub-item of `file-canary`.
- No build or Native run now: the Codex main measurement runs on this PC. Every build, Native run and measurement needs the owner's approval.
- No options and no settings.

## Decisions

Owner, 2026-12-24 (UI): reduce the check of the system folder now, measure again, and only then decide on starting a Worker ahead of the first call.

## Open questions

None. Decided by the owner on 2026-12-24: the new canary does not also try to create a file below the denied folder ([spec R5](spec.md#r5-the-new-canary)).

## Acceptance criteria

- AC1: The probe of plan step 2 ends in go ([spec R2](spec.md#r2-probe-first)); otherwise the change ends or stops there.
- AC2: Unit tests show the rule of [spec R3](spec.md#r3-the-new-rule): direct subfolders denied without being listed or read, the root and its files judged as now, the list sorted and de-duplicated, caps and refusals unchanged.
- AC3: `file-canary` is matched, or blocked only by the missing canary on a volume without ACLs ([D-25](../../../specs/decisions.md#d-25)), with every access to the new canary, direct and through each alias form, denied with 5 and its controls allowed.
- AC4: The code-change checks of [conformance §2](../../../specs/conformance.md#2-commands) (Rerun) and the three AGENTS.md commands pass; the C-09 regression set is matched on the candidate, or the release's full conformance supplies it.
- AC5: The numbers of [spec R1](spec.md#r1-goal-in-numbers) are measured and reported beside the estimates, without a verdict.
- AC6: native-gate, conformance and decisions carry the new rule ([spec](spec.md#contracts-changed)).

## Scope, exclusions, dependencies and permissions

In: the scan rule, its unit tests, the new `file-canary` sub-item and its alias target, the contract texts, the probe, the measurement, the regression evidence.

Out ([spec R8](spec.md#r8-left-out)): a cache between sessions; starting a Worker ahead of the first call; build profiles; the per-entry cost of the scan (a second step only if the numbers ask for it); the number of DACL readers; new `doctor` members or report fields; README changes.

Dependencies: the end of the Codex main measurement; the owner's approvals.

Permissions: the probe, the regression set, the measurement and any release each need the owner's approval. No commit, push or approval record without the owner.

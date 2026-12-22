# Plan: Reliability of v0.3.1
Status: draft

## Git

Branch `docs/reliability-0.3.1` from main 0195d8d. One PR holds these documents, their approval, the code and the contracts. Commit, push, PR, merge and every release gate have their own owner approval.

## Steps

1. Documents; independent design audit; owner approval recorded in `approval.json`.
2. Gateway and plugin: S1 (`crates/codemode-gateway/src/remote.rs`), S7 (`plugins/local-codemode/.mcp.json`, `tests/plugins.rs`: the exact argument text and the test without a pointer file change).
3. Core: S2 and S5 (`policy.rs`, `process.rs`), S3 (`windows/mod.rs`), S6 (`conformance.rs`).
4. Aid: S4 (`crates/codemode-cli/tests/fixtures/residue-snapshot.ps1` and a new `scripts/residue-snapshot.tests.ps1`).
5. Contracts, READMEs and version (S8).
6. The checks of S9 except the owner step; independent review of the final head; fixes until READY.
7. Owner approval: push, PR, merge.
8. The release gates of S10, one at a time.

Steps 2 to 4 touch separate files and can run in parallel. Each fix starts with the failing test.

## Commands and expected assertions

The three core and three Gateway commands of AGENTS.md, each exit 0, plus:

```text
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/ensure.tests.ps1     # failed: 0
pwsh -NoProfile -File scripts/residue-snapshot.tests.ps1                            # failed: 0
git diff --stat main                                                                # only the files of steps 1 to 5
```

## Risks

- The group list and the TCP rule loosen a check. S5 and S6 state why isolation does not change; the design audit and the final review look at both first.
- Several readers at once put a short load on the disk. The cap is 8 and the scan is shorter overall.
- The start limits of the Hosts can change. The wait does not depend on them; only the README sentence does.
- The cold scan can still pass 10 s. The release measures it once after a restart; a failure there is a finding for the owner, not a reason to raise the deadline silently.
- RDP can add a group that is not known now. The owner step then shows a refusal, and the case stays open in the release record.

## Evidence

Progress in ignored `.work/reliability-0.3.1.md`; results in ignored `artifacts/reliability-0.3.1/verification.md`.

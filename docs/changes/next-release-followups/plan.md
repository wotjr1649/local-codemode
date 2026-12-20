# Plan: Follow-ups from the v0.1.1 Host smoke

## Goal

Land the documentation of the [spec](spec.md) in one docs PR, with no product, plugin or release byte change.

## Files and order

1. `docs/specs/workspace.md`: §1 paragraph "Plugin entry and the Host's PATH" (spec S1); §2 tool prerequisites (S3).
2. `docs/specs/conformance.md`: §2 required tools line (S3).
3. `docs/specs/product.md`: §5 row (S5).
4. `README.md`, `README.ko.md`: S2 items 1-3, same meaning in both.
5. `crates/codemode-cli/tests/fixtures/elevated-host.ps1`, `host-nested.ps1`, `ctrlc-probe.ps1`: one header comment line each (S4).

## Git

Base `main` at `8c270de`; branch `docs/next-release-followups` (holds the intent commit). The design docs and the implementation go in this one branch and one PR; implementation starts only after design approval and a separate owner implementation decision; no worktree.

## Inputs and conditions

The S13 ledger section (ignored, owner-approved read scope) and the cited Host documentation, read on 2026-12-20. If a cited page changes its rule before merge, S1 is rechecked.

## Commands and expected assertions

- `git diff --stat main`: only the files of "Files and order" and this change folder.
- `git diff main -- crates/codemode-cli/tests/fixtures`: only added comment lines.
- `pwsh -NoProfile -Command` with `[System.Management.Automation.Language.Parser]::ParseFile` on each fixture: 0 errors; the added lines of `git diff main -- crates/codemode-cli/tests/fixtures` contain no non-ASCII byte (existing comments keep their bytes).
- `git grep -n tether -- docs/specs`: no match names `tether` as a required tool; every other match (conformance commands and prose, D-15, gateway and native-gate recovery text) is covered by the S3 definition.
- `git diff --check main`: no output.

## CI

No repository CI runs on docs changes; the pre-commit privacy hook runs on commit and is not bypassed.

## Risks

- A cited Host rule changes later: S1 names the reopen condition. Undo: revert the PR.
- Documentation overstating evidence: each statement is mapped to the S13 record or a cited page; the independent review checks this.

## Dependencies

Design approval of this folder (intent and design digests), a separate owner decision to implement, then the owner's commit, push, PR and merge decisions.

## Evidence links

`artifacts/p5-distribution/verification.md` (S13 section), `.work/s13-runbook.md` (U1-U12; not read in this change).

## Decided

- Owner, 2026-12-20 (UI): documentation first, byte changes deferred; fixtures keep `tether` with a header note; lead drafts and pY reviews.

## Rejected alternatives

- An absolute `%SystemRoot%\System32\cmd.exe` entry now: `${` is forbidden in `.mcp.json` by the S7 contract, a fixed drive path is not portable, the threat review finds no added privilege, and any plugin byte change brings a release cycle.
- Replacing every `tether` command in conformance: 21 command lines change for no behavioral gain; one definition covers them.
- A product change for the Codex daemon: the Gateway already exits on stdin close; the lifetime is the Host's choice and is documented.

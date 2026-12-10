# Plan: Docs consolidation and English transition

Status: approved 2026-12-10 by owner (chat); sha256 a2c5c357ccf68635a25aa45e26dc029b2494ab04216e0035f51e3d67a2b578f4

## Goal

Carry out [spec.md](spec.md): move the binding archive content into `docs/specs/`, delete the six old folders, then
translate `docs/specs/` and README.md to English.

## Files and order

1. Design audit: a fresh read-only reviewer audits intent, spec and plan (security contracts are touched) and must
   return READY on the approved hashes before step 2.
2. Diff A, commit A1, current binding rules: `docs/specs/native-gate.md`, new `docs/specs/conformance.md`,
   `docs/specs/run-code.md`, `docs/specs/ipc-protocol.md`, `docs/specs/regate.md`, `docs/specs/workspace.md`,
   `docs/specs/decisions.md` (D-1 to D-8 links), AGENTS.md task table, README.md document list. Korean, per spec R2
   to R4.
3. Diff A, commit A2, later-stage inputs and deletion: new `docs/specs/gateway.md`, `docs/specs/product.md`, the M2
   sentence of `docs/specs/decisions.md`, the workspace §5 pinned-history line, and `git rm -r` of the six folders.
4. Review A: an independent reviewer checks A1 and A2 row by row against spec R2 and the archive at the pinned commit.
   Findings are fixed before step 5.
5. Diff B, commit B: English `docs/specs/*.md` (9 files) and README.md, new README.ko.md, AGENTS.md Language and
   Commands example, workspace.md §4 and version line. Per spec R5.
6. Review B: an independent reviewer compares each Korean source (the A2 tree) with its English text condition by
   condition, security contracts first, checking negation, quantifiers, exceptions, subjects, timing and units, and
   README.ko.md against README.md.
7. Close: move this change to `docs/changes/archive/docs-consolidation/` with the last commit.

Roles: Claude writes diffs A and B. Codex (a separate pane, fresh context for each task) runs the design audit and
reviews A and B; it never edits tracked files. The writer never reviews its own diff.

## Git

Base `main` at `5eb93ae`; branch `docs-consolidation`; no worktree. Commit, push, PR and merge only with owner approval.

## Inputs and conditions

- The archive at commit `5eb93aef25581c80fcaf55d017db66b517a70fff` is the only source for moved content.
- Analysis and audit inputs (ignored): `.work/docs-consolidation-codex-analysis.md`,
  `.work/docs-consolidation-codex-analysis-2.md`, `.work/docs-consolidation-design-audit.md`.
- No Rust, `.cargo`, Cargo, script or fixture change, so the three cargo commands, Native, regate and Worker runs are
  not part of this plan.

## Commands and expected assertions

Commands run in pwsh 7 from the repository root. Helpers take explicit file lists (no glob expansion), so lists are
built in PowerShell and their length is checked.

- File list after A2: `$f = @('README.md','AGENTS.md') + @(Get-ChildItem docs/specs/*.md, docs/changes/docs-consolidation/*.md | Resolve-Path -Relative)`;
  `$f.Count` is 14 (9 specs, 3 change documents). After B, add `README.ko.md`: 15. After close, use the change's
  archive path instead.
- `node .work/devflow/linkcheck.mjs @f`: last line `fails=0`. It does not check scheme URLs, so also
  `node .work/devflow/doc-tokens.mjs pinned @f`: `pinned bad=0` (every pinned path exists at the pinned commit).
- `git grep -n -E "changes/archive/(direction-docs|local-codemode-foundation|maint-2026-12|native-gate|run-code-fixes|run-code-slice)" -- "*.md"`:
  only the convention text, this change's own documents and links starting with
  `https://github.com/wotjr1649/local-codemode/blob/5eb93aef25581c80fcaf55d017db66b517a70fff/`; each hit is
  classified in the review, since the search cannot tell them apart.
- `rg -n "plan §|intent §|spec §" docs/specs`: only the workspace §5 pinned-history line.
- `git ls-files docs/changes/archive` after A2: no path under the six old folders.
- `node .work/devflow/doc-tokens.mjs selftest`: `selftest ok`, run before relying on the helper.
- `node .work/devflow/doc-tokens.mjs defined docs/specs`: `all used IDs defined` (an N-, E-, R-, C- or D-ID counts
  as defined by an `<a id>` anchor or a table row starting with it; whether the definition is right is Review A's job).
- `node .work/devflow/doc-tokens.mjs compare <A2 commit> @specs README.md` after B, where `@specs` lists the nine
  spec files: `compared=10, differing=0`; a missing baseline is an error. Categories: IDs; upper-case words containing an
  underscore plus the words PASS, FAIL, BLOCKED, HOLD, READY, UNKNOWN and UNVERIFIED (other status or code spellings,
  such as `FAILED`, are left to Review B); CamelCase identifiers; inline code spans, fenced code lines, link paths without fragments, and numbers.
  `node .work/devflow/doc-tokens.mjs pair README.md README.ko.md`: `pair equal`.
- `rg -n "[가-힣]" docs/specs README.md` after B: no match. README.ko.md section structure and meaning are compared
  by hand in Review B.
- `git diff --stat main...docs-consolidation` plus `git status --short` (empty): only `docs/`, README.md, README.ko.md
  and AGENTS.md changed, nothing uncommitted.
- Each commit runs the pre-commit hook (`scripts/privacy-check.ps1`) and it passes; no `--no-verify`. The hook does
  not detect build numbers, hash prefixes, timings or service states, so the writer reads every diff for them before
  committing.
- The devflow `approval` helper (`devflow-check.cjs` in the installed devflow skill) on the three document paths
  named one by one: all `approved` before step 2.

## CI

The repository has no execution workflow; the checks above run locally before each review and before the PR.

## Risks

- A condition is lost while compressing long paragraphs (cleanup guards, lifecycle locks, N-08 thresholds): limited by
  the R2 checklist and row-by-row Review A.
- Translation weakens a refusal, timing or scope phrase: limited by the R5 glossary, the token comparison and Review B.
- Translated headings break links: explicit ID anchors and the link check.
- Machine-specific data from the archive enters a public file: the R1 exclusion list, the privacy hook and both reviews.
- A large PR is hard to review: three content commits (A1, A2, B) reviewed separately.
- Undo: revert the commits; the deleted folders stay in Git history. Nothing is irreversible until the PR is merged and
  the branch is published.

## Dependencies

Owner approval of spec and plan; a READY design audit; owner approval before any commit beyond the documents, and
before push, PR and merge.

## Evidence links

- `.work/docs-consolidation.md` (progress, ignored).
- Review reports in `.work/` (ignored); redacted review summaries go in the PR body.

## Decided

- Owner, 2026-12-10, chat: the decisions recorded in the intent (id, six folders only, comments untouched, full scope,
  two new files, neutral status text) and the role split (Claude writes, Codex audits and reviews).

## Rejected alternatives

- No new files (Codex proposal): mixes current run-code scope with unimplemented Gateway input and makes regate.md the
  home of case contracts; the owner chose two new files.
- Keeping the six folders: leaves binding rules in a folder AGENTS.md calls non-binding.
- Rewriting code comments or a table mapping old section numbers: comment edits can change image hashes; the owner
  chose one pinned-history line.
- Translating the archive: it is history only.
- Writing moved content directly in English: Review A then compares across languages; moving in Korean first keeps
  each review single-language.

Results go to the PR body or the report, never here.

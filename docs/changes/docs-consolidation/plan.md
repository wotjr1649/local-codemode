# Plan: Docs consolidation and English transition

Status: approved 2026-12-10 by owner (chat); sha256 a84ed9f6710b24ba8c0564e49d05dc655ab52a0a7c29f79386d4ab30e7b3f8fb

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
   condition, security contracts first.
7. Close: move this change to `docs/changes/archive/docs-consolidation/` with the last commit.

Roles: Claude writes diffs A and B. Codex (a separate pane, fresh context for each task) runs the design audit and
reviews A and B; it never edits tracked files. The writer never reviews its own diff.

## Git

Base `main` at `5eb93ae`; branch `docs-consolidation`; no worktree. Commit, push, PR and merge only with owner approval.

## Inputs and conditions

- The archive at commit `5eb93aef25581c80fcaf55d017db66b517a70fff` is the only source for moved content.
- Analysis inputs (ignored): `.work/docs-consolidation-codex-analysis.md`, `.work/docs-consolidation-codex-analysis-2.md`.
- No Rust, `.cargo`, Cargo, script or fixture change, so the three cargo commands, Native, regate and Worker runs are
  not part of this plan.

## Commands and expected assertions

- `node .work/devflow/linkcheck.mjs README.md README.ko.md AGENTS.md docs/specs/*.md docs/changes/docs-consolidation/*.md`
  after A2 and after B: last line `fails=0` (README.ko.md only after B).
- `rg -n "changes/archive/" README.md README.ko.md AGENTS.md docs/specs`: only convention text and links starting with
  `https://github.com/wotjr1649/local-codemode/blob/5eb93aef25581c80fcaf55d017db66b517a70fff/`.
- `rg -n "plan §|intent §|spec §" docs/specs`: only the workspace §5 pinned-history line.
- `git ls-files docs/changes/archive` after A2: no path under the six old folders.
- `node .work/devflow/doc-tokens.mjs defined docs/specs` (new ignored helper): every N-, E-, R- and C-ID used is
  defined by an anchor or a table's first column; exit 0.
- `node .work/devflow/doc-tokens.mjs compare <A2 commit> docs/specs README.md` after B: per file, equal sets of IDs,
  error codes, inline code spans and non-anchor link targets; exit 0. README.ko.md is compared with README.md the same
  way.
- `rg -n "[가-힣]" docs/specs README.md` after B: no match.
- `git diff --stat main...docs-consolidation`: only `docs/`, README.md, README.ko.md and AGENTS.md.
- Each commit runs the pre-commit hook (`scripts/privacy-check.ps1`) and it passes; no `--no-verify`.
- `node <devflow>/scripts/devflow-check.cjs approval docs/changes/docs-consolidation/*.md`: all `approved` before step 2.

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

# Intent: Docs consolidation and English transition

Status: approved 2026-12-10 by owner (chat); sha256 312768a98c1404b289d89a02805ad59d2cd4e67a014bca805851332a430bf5c0

## Problem

- `docs/specs/` holds the lasting contracts, yet 17 of its links point into `docs/changes/archive/`
  (decisions.md 9, regate.md 4, ipc-protocol.md 2, native-gate.md 1, run-code.md 1). Some binding rules live only in
  archived change documents: Native creation and supervision, supply chain, diagnostics and evidence, the N-01 to N-09
  acceptance table and the preservation rules; the regate command rows (C-nn) and the C-17 fixture table; the bases of
  D-6, D-7 and D-8; the E-07 exclusion of generated JS; the M2 design inputs; the staged MCP and JS capabilities.
  AGENTS.md says the archive is records, not instructions, so a reader meets binding rules in a folder declared
  non-binding.
- The owner decided (MemBaton decision `docs-language-english`) that the documents become English: new change
  documents and AGENTS.md already are, but `docs/specs/` and README.md are still Korean. Two languages for one
  contract set cost tokens and invite drift.
- Two nits from the PR #5 review remain: AGENTS.md Commands shows no healthy output, and the version line of
  `docs/specs/workspace.md` still mentions devflow 0.13.0.

## Outcome

- Every rule that still binds, now or for a later stage, is stated in `docs/specs/`. `docs/specs/` no longer depends on
  archive-only definitions (N-nn, C-nn, B-nn, E-nn, R-nn, "plan §2-nn", "intent §5" and the like); no tracked document
  links to the six old archive folders except through commit-pinned GitHub links, and those six folders are gone.
- Two new contracts exist: `docs/specs/conformance.md` (Native conformance cases and judgments, the command rows, the
  N-08 observer) and `docs/specs/gateway.md` (Gateway and Broker design inputs for M2 and later, marked as not
  implemented and not an authorization to run anything).
- `docs/specs/` and README.md are English, with unchanged meaning; README.ko.md is the Korean README and is kept in
  sync from then on.
- AGENTS.md and `docs/specs/workspace.md` state the new language rule and the PR #5 nits are fixed.

## Affected users and systems

- The owner and agents that read the contracts.
- Files: `docs/specs/*.md` (7, plus new conformance.md and gateway.md), README.md, new README.ko.md, AGENTS.md, and
  the six folders under
  `docs/changes/archive/` (direction-docs, local-codemode-foundation, maint-2026-12, native-gate, run-code-fixes,
  run-code-slice).
- No Rust, `.cargo`, script, fixture or product behaviour changes. Fixture hashes recorded as gate evidence stay valid.

## Constraints

- Meaning-preserving: moving and translating never changes what a rule allows, refuses or requires. Superseded archive
  text is not revived; the live documents win every conflict. The only intended wording changes are decision 6 and the
  fixes of incomplete live statements that the spec lists. Phrases such as
  "확인할 수 없으면 거부" (refuse if it cannot be verified), "payload 전달 전" (before payload delivery) and
  "별도 소유자 결정 전까지 범위 밖" (out of scope until a separate owner decision) keep their exact force.
- IDs (D-n, N-0n, C-nn, R-nn, E-nn and the like), error codes, commands and paths stay byte-identical.
- Two separately reviewable diffs in this change, in order: A consolidation (still Korean), then B English transition.
- The repository is public: no local absolute paths, machine-specific measurements or personal data in tracked files,
  commits or PR text. Archive details such as the measured edition, gate key and Worker hash prefixes and local
  service states are not carried over.
- No code comment or compiled string changes: a comment edit can shift line information compiled into the binaries,
  and a compiled string cites R-02, so either would change image hashes and force a regate.
- No Native, regate or Worker runs; a documentation change does not widen product scope.
- The pre-commit privacy hook is never bypassed.

## Decisions

Owner decisions, 2026-12-10, chat:

1. Change id `docs-consolidation`, the name AGENTS.md already uses for this change.
2. Delete only the six old archive folders and keep the archive convention (AGENTS.md, README.md, workspace.md),
   because devflow 0.16.0 still moves each finished change to `docs/changes/archive/<id>/`, this one included.
3. Leave the old "plan §…" and "spec §…" citations in code comments as they are, and add one line to
   `docs/specs/workspace.md` saying they refer to the archived change documents at a pinned commit.
4. The merged `devflow-0.16.0` branch is deleted locally and on origin (done 2026-12-10).

5. Scope, after an analysis by four explorer agents and an independent Codex review: move every rule that still binds,
   including design inputs for later stages, not only the linked items (owner: one thorough cleanup).
6. Layout: two new spec files, `conformance.md` and `gateway.md`, so current run-code scope and future design input do
   not mix; other material extends the existing specs.
7. Dated status text (`ipc-protocol.md`, `native-gate.md` and `workspace.md` still calling checks unproven,
   UNKNOWN or unverified) is rewritten neutrally: what the current gate row proves and what stays outside it, with no
   PASS claim; results stay in evidence records. This text is in the security review.

Earlier owner decision `docs-language-english`: documents become English to save tokens and match devflow defaults;
README.md is the English README and README.ko.md the Korean one; the archive is not translated.

Proposed defaults:

- History links pin to commit `5eb93aef25581c80fcaf55d017db66b517a70fff`, the last `main` commit that holds the six
  folders.
- Moved content keeps its IDs. `native-gate.md` keeps the archive spec numbers §6, §7 and §9 and puts the N-01 to N-09
  table into §8 beside the residual risks, so old code citations of those sections keep their meaning. The spec
  fixes the rest of the placement.
- Diff A lands as two commits: current binding rules first, then later-stage design inputs.
- Security contracts (native-gate, run-code, decisions, ipc-protocol, regate) are checked condition by condition
  against the Korean source by an independent reviewer agent that did not translate them.

## Open questions

None.

## Acceptance criteria

- [ ] Every item in the binding-content inventory of this change's spec is stated in `docs/specs/`; the
  independent review of diff A confirms each against its archive source, condition by condition.
- [ ] `rg -n "plan §|intent §|spec §" docs/specs` finds no citation of an archived change document outside the one
  pinned-history line in `workspace.md`; every N-, C-, E- and R-ID used in `docs/specs` is defined there.
- [ ] `gateway.md` states in its first lines that it is unimplemented design input and grants no authority to run.
- [ ] AGENTS.md and README.md list conformance.md and gateway.md.
- [ ] `rg -n "changes/archive/" README.md README.ko.md AGENTS.md docs/specs` shows only convention text and
  commit-pinned GitHub links, none relative.
- [ ] `git ls-files docs/changes/archive` lists none of the six old folders.
- [ ] `node .work/devflow/linkcheck.mjs README.md README.ko.md AGENTS.md docs/specs/*.md docs/changes/docs-consolidation/*.md`
  reports zero failures after diff A and after diff B.
- [ ] `rg -n "[가-힣]" docs/specs README.md` finds nothing except Korean quoted on purpose (none planned); README.ko.md
  has the same sections as README.md.
- [ ] A token check shows the sets of IDs, error codes, inline-code spans and link targets other than anchors are equal
  between each Korean source file and its English translation.
- [ ] The independent review of diff B reports, per security contract, no unresolved meaning difference.
- [ ] AGENTS.md Language and `docs/specs/workspace.md` §4 state the new rule; the "stay Korean until" clause is gone;
  AGENTS.md Commands shows a healthy-output example; the workspace version line no longer names devflow 0.13.0.
- [ ] Each commit passes `scripts/privacy-check.ps1` through the pre-commit hook.
- [ ] `git diff --stat main...docs-consolidation` touches only `docs/`, README.md, README.ko.md and AGENTS.md, so the
  three cargo commands are not required.

## Scope, exclusions, dependencies and permissions

- In scope: the consolidation, the English transition and the nits above.
- Out of scope: code comments, translating the archive, CLAUDE.md, `.work/` helpers, product scope, and the other old
  local branches (direction-docs, maint-2026-12, native-gate, run-code-fixes, run-code-slice,
  codex/foundation-native-poc), which stay until the owner decides.
- Depends on the owner's approval of intent, spec and plan before Build.
- Commit, push, PR and merge only with owner approval; this change never merges on its own.

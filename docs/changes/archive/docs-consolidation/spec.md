# Spec: Docs consolidation and English transition

Status: approved 2026-12-10 by owner (chat); sha256 606487b0d8dda2ba1df91a5a557e92f2a63763f874d822fb40207e24e8d4b6e2

## Goal

Carry every rule that still binds out of the six old archive folders into `docs/specs/`, delete those folders, then
translate `docs/specs/` and README.md to English without changing meaning. Intent:
[intent.md](intent.md).

## Rules

### R1. Sources and precedence

- Sources are the six folders under `docs/changes/archive/` at commit `5eb93aef25581c80fcaf55d017db66b517a70fff`
  (abbreviations below: FI/FS/FP foundation intent/spec/plan, NI/NS/NP native-gate, RI/RS/RP run-code-slice,
  XI/XS/XP run-code-fixes, DI/DS/DP direction-docs, MI/MS/MP maint-2026-12).
- Precedence: the live `docs/specs/`, AGENTS.md and README.md win over any archive text; a later change wins over an
  earlier one (FI/FS/FP, then NI/NS/NP, RI/RS/RP, XI/XS/XP, DI/DS/DP, MI/MS/MP). Superseded text is not revived.
- Moving a rule keeps its conditions: what it allows, refuses or requires, when (for example before payload delivery),
  the verdict it yields (PASS, FAIL, BLOCKED, NOT_RUN, NOT_APPLICABLE) and every exception and limit. Compressing
  prose is allowed; dropping a condition is not.
- Not carried over: review rounds, past results and measurements, dates of past events, closed-change acceptance
  criteria, task lists, source lists (S-nn), and machine-specific data (measured edition, build and UBR, CLI, Worker,
  table and gate key hash prefixes including those inside rollback prose, local run stamps, service states, Host
  installation versions, measured durations). Generic thresholds, public dependency versions and revisions, support
  thresholds and schema field names such as `edition` stay.

### R2. Target layout

| Target | Placement | Content (sources) |
|---|---|---|
| native-gate.md §1 (new) "Structure, requirements and verdicts" | before §2 | Trust boundary: Gateway never runs code in-process, Worker gets no server, token or Host handle, untrusted-input list, the Native boundary holds if the JS runtime is compromised, the launcher is no boundary, readOnlyHint is not evidence; the trusted computing base (Host, policy, Broker, SDK, reviewed OS) and the claim limits: no recovery or isolation of an already compromised administrator, kernel, Host or external MCP server, and query results and server-side effects need separate approval (FS §1). Native requirements R-02, R-04, R-05, R-07, R-12 to R-15 in their current form, NI §3 replacing FI R-07 (NI §3). E-01 to E-07 with anchors (NI §4, FS §14 where NI lacks a clause). Verdict states, the narrow NOT_APPLICABLE exception, `document_checked`, evidence reuse and the ledger rule (NI §4, FS §10). |
| native-gate.md §3 | extend | Demotion details: group list, five privileges, restricted-token parameters, `demoted` versus `marker-without-elevation` (NP §2-25 b, §2-26 c); complete the console-control statement (NP §2-26 a). |
| native-gate.md §4 | extend | The signed acceptance table of a release is an M5 duty (FS D-4). |
| native-gate.md §6 (new, archive number) "Creation and supervision" | after §5 | NS §6 in full; stop order and Cancel delivery (NI §5); NP §2-19 b, c, d, f, g; §2-20 a, b; §2-22 a, b, d, e, f; Host-death run-directory cleanup rules (i) to (vi) (NP §2-24); console control (NP §2-26 a); open owner decisions still open (NI §5). |
| native-gate.md §7 (new, archive number) "Supply chain, diagnostics and evidence" | after §6 | NS §7; the diagnostic-detail marker test (NP §2-13); CI success is never Native evidence (NP §6). |
| native-gate.md §8 | extend | Rename to "Acceptance and residual risks". N-01 to N-09 table with anchors, and "a missing mandatory sub-test fails the area" (NS §8); the C-04 boundary table it relies on (NP §2-12). Existing residual-risk and withdrawn bullets stay. |
| native-gate.md §9 (new, archive number) "Implementation and preservation" | after §8 | Product-side rules of NS §9: Worker-count rule and `cleanup-uncertain` lock, ConformanceEntry and C-13, launcher error lines and the 4 KiB diagnostic file, the 27 s hard stop with exit 14, refused versus blocked; the no-regression paragraph (NS §9); junction in place of symlink (NI §5); the limits that the diagnostic did not resolve the intermittent setup cause and that unresolved volumes stay UNKNOWN, with contrary primary evidence about ACL-less or non-fixed volumes leading to HOLD and owner review, never a silent contract edit or support inference (XS §3, MS §5). |
| conformance.md (new) | new file | Native conformance contract. §1 purpose and relation to native-gate §8 and regate. §2 command rows C-00, C-02 to C-13 with the C-13 block (a textual check, not call-graph proof), the controller note and the re-run rule (NP §3); the C-06 Worker-tree rule with the allowed crate-name set, exact engine pin and reviewed-lock comparison (RP, MP); C-16 including delay imports, C-18 with image and C-library marker checks and their coverage limits, C-19 with its response rules (404 means no entry, other non-200 or unparseable is BLOCKED) and when a maintenance run may skip it, C-20 (RP); the C-17 invocation and its prerequisites, linked from run-code §6 (RP); required tools per command, including an MSVC C compiler with C11 atomics, where a missing tool is BLOCKED and never a reason to install software or change global settings (RP and MP inputs); C-21 to C-27 maintenance check meanings and the report-field map (MP); C-05 and C-09 time limits. §3 case table: the 11 live B-04 rows with input, limit and judgment, time limits, the 1 GiB commit pre-check, helper ownership, "an unknown release needs an owner decision" (NP §4). §4 per-case rules: NS §9 accepted differences (`violation` meaning, scan caps, `ro` exclusions and deny order, handle-table method, budget split, controller inside C-09, manifest v2, file-canary variants, registry re-read, concurrent-isolation verdict, report fields, refusal reading, `child-deny-launcher-exit`); NP §2-4, §2-8, §2-9, §2-16, §2-20 e, f, h, §2-21, §2-22 c, §2-23 d to h, §2-27 b, §2-28, §2-29 b, c, f, g, h, i. §5 N-08 observer: B-05 rows (`n08-observe`, `host-nested`, `elevated-host`) and pass thresholds (NP §4), observer without admin tools (NI §5), warm-up (MS §3). §6 frozen harness, ten-case regression bundle and milestone smoke (NP §2-30 d), plus the unit, relay and serialization regression expectations and their triggers (RP) and the later regression assertions of XS §4 and XP T-1 to T-4 (revoked or nested Proxy and throwing getter, late response and deadline, signal and user cancellation, no Start after a refused Running entry, fixture-policy refusal, failed-delivery cause, drain-reader branches, diagnostic privacy and write failure, settle precedence), mutation sensitivity kept as review evidence; failure and retry rules: after inspecting the original input and environment, partial effects and the task-owned process tree, retry only once their termination and cleanup are proved; reuse unchanged passing checks; and an unknown or failed cleanup blocks the next Native run (NP §6, FP §11). §7 known limits (NP §5). |
| gateway.md (new) | new file | First lines: unimplemented design input for M2 and later; grants no authority to run anything; the owning M2 or M3 change spec restates and approves it. §1 modes G, H, X, mode selection and the hint matrix (FS §8, FS §9 D-5 table). §2 server registration and authorization, the intersection rule, the first real connection (FS §8). §3 budgets (FS §6.2). §4 external-call semantics (FS §7). §5 staged MCP and JS capabilities and fidelity (FS §9). §6 claim rules and measurement (FS §11, FP §10.2). §7 M2 design inputs 1 to 12, item 8 marked superseded by product §4 and D-10 (FP §10.1). §8 N-10 to N-12 and the Host support table (FS §11, FS §12 Q-05). §9 MCP generation and Codex flag observation in the M2 synthetic Host smoke (DI). |
| run-code.md §6 (new) "Fixed fixtures and expectations" | after §5 | The pre-row `echo` and the seven-fixture expectation table, with the rule that each fixture's SHA-256 is recorded before it runs and the `surface` judgment as the current parser applies it (RP C-17 table, MS §4 `wait`); boundary-fixture outcomes and the `js::edge` selection of at least five tests (RS §6, RP C-20); engine memory counts only engine allocations, Rust buffers are bounded by the Job commit (RP risks). |
| run-code.md §7 (new) "Known limitations" | after §6 | The three deferred gaps with their verified qualifications: `--code` opens any path without a file-type check or open deadline; early EOF or receive-validation failures before Start end `failed`, not `rejected`; a stdin-writer failure after enqueue is not propagated (XI scope exclusions; code read at the base commit). |
| ipc-protocol.md | edit | Native supervision points to native-gate §6; conformance points to conformance.md; staged-capability link points to gateway.md §5; "run-code-slice" becomes run-code.md; B-02, B-03b and foundation section names are replaced by live definitions. |
| product.md | extend | §2 non-goals: web admin UI, mutating tools and generic rollback, automatic install or download, JIT, FFI and plugins (FI §3); fuzzing needs an AGENTS.md revision first (RI); no Broker inside Worker. §3 M0, M1 and M5 definitions (FS §9, FP §10). §5 other-OS candidates (FS), the concurrency hold: P0 stays one Worker, the conformance-only two-Worker profile stays isolated, and a four-Worker profile or a 4/8/16 load study is held input that needs its own approved change, with no automatic progression after the two-Worker test (NI §5; run-code.md:5 and ipc-protocol §3 win); the separate Promise-call reopening conditions stay as they are; a pointer to the engine-selection criteria in workspace §2. §7 Dependabot rules not yet stated: transitive scope, individual PRs for excluded crates, 0.x review, manual check of the git-pinned SDK, toolchain and `rust-version` alignment, no merge outside trust review and regate (DS §3, DP risk); the policy points to `.github/dependabot.yml` instead of copying it. New §8 R-01 to R-16 index, one line each, pointing to the current owner. |
| workspace.md | edit | Version line without devflow 0.13.0. §2: engine-selection criteria ("any single failure rejects") next to the D-8 pin (RS §1); dependency trust-review scope and lock checksum comparison (RP T-1); the advisory-check rule (RS §6; command in conformance C-19); hardening judgment (`/GS` default, the CFG flag triad, the `-Zbuild-std` limit) (RS §6, RP risks); no patching or forking of the engine sources (RP rejected alternatives); the enduring tool prerequisites (RP and MP inputs); the dependency-update review procedure with the used-item FFI comparison and the owner trust checkpoint before updated build code runs, keeping static resolve and source inspection allowed before it (MS §1, MP). §3: the privacy-check contract and its limits (DS §4). §5: one line saying old "plan §…", "spec §…" and "intent §…" citations in code comments refer to the archived change documents at the pinned commit; after two failed fixes of one finding, return to design (FP §11). |
| decisions.md | edit | History links of D-1 to D-5 become commit-pinned GitHub links. D-6 location points to native-gate §3 and §8 and ipc-protocol §3; D-7 and D-8 bases point to live sections plus a pinned link; the M2 sentence points to gateway.md §7; D-10 and D-11 keep their text and gain links to gateway.md §5 and §9. |
| regate.md | edit | Archive links become links to conformance.md and run-code.md §6; the n08 step points to conformance.md §5. |
| AGENTS.md, README.md | edit | Task table and document list name conformance.md and gateway.md. |

Pinned links have the form
`https://github.com/wotjr1649/local-codemode/blob/5eb93aef25581c80fcaf55d017db66b517a70fff/docs/changes/archive/<id>/<file>.md`.

### R3. Corrections of live text

Only these wording changes are intended beyond moving and translating:

- native-gate.md:4: the archive disclaimer is removed.
- native-gate.md:15: the console-control statement is completed from NP §2-26 a.
- native-gate.md:30: the off-key risk list equals the §8 list, including the service-routed network item.
- Dated status text (ipc-protocol.md:5, native-gate.md:41, workspace.md:32) is rewritten neutrally: what the current
  gate row proves and what stays outside it, with no PASS claim (intent decision 7).
- run-code.md:3: "section numbers equal run-code-slice spec §2 to §5" becomes "code comments cite these numbers".
- workspace.md:73: the duty to put the gate-table SHA-256 in a closing commit message conflicts with AGENTS.md (no gate
  key hashes in public text) and regate §7; the hash comparison stays private in evidence, and only public count and
  status summaries go into commits.

### R4. IDs and anchors

- IDs keep their spelling: D-n, N-0n, C-nn, E-0n, R-nn, B-0n, M0 to M5, X. Each N-, E-, R- and C-ID used in
  `docs/specs/` is defined in `docs/specs/`; N-, E- and R-IDs get explicit `<a id="n-01"></a>` style anchors like
  decisions.md, so links survive translated headings.
- B-nn names stay only where they label a still-live case family (B-04, B-05); other B-nn citations are reworded.
- "plan §2-nn" citations in live docs are replaced by links to the section that now holds the rule.

### R5. Translation (diff B)

- All of `docs/specs/` and README.md become English; README.ko.md is the Korean README with the same sections. The
  archive is not translated.
- IDs, error codes, status words, commands, paths, file names, inline code and numbers stay byte-identical. The token
  script checks the categories the plan lists; number-to-condition and unit correspondence, negation, quantifiers,
  exceptions, subjects and timing are checked by Review B.
- Fixed renderings: "확인할 수 없으면 거부" = "refuse if it cannot be verified"; "payload 전달 전" = "before payload
  delivery"; "별도 소유자 결정 전까지 범위 밖" = "out of scope until a separate owner decision"; "관문 인정표" = "gate
  acceptance table"; "남은 위험" = "residual risk"; "철회 항목" = "withdrawn item"; "이름 붙은" = "named". Modal force
  is mapped by meaning in context, not by predicate form: obligation = must, prohibition = must not, permission =
  may, capability or possibility = can or cannot, factual description = does or does not. For example "접근할 수
  있다" about a capability SID is "can access", not "may access".
- AGENTS.md Language: documents are English, README.ko.md is updated in the same change as README.md, the "stay
  Korean until" clause goes; workspace.md §4 matches.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Binding inventory moved | Independent review of diff A | R2 table, archive at the pinned commit, diff A | Every R2 row present with its conditions | A dropped condition, a revived superseded rule |
| No archive dependency | Archive-path and citation searches (plan) over all tracked Markdown | Tree after diff A and after diff B | Only convention text, pinned links and the workspace §5 line | A relative link into the six folders |
| IDs defined | Token script (plan) | `docs/specs/` | Every used N-, E-, R-, C-ID has a definition in `docs/specs/` | An undefined ID |
| Folders gone | `git ls-files docs/changes/archive` | Tree after diff A | None of the six folders | Deleting another change's folder |
| Links valid | Link check and pinned-link check (plan) | README.md, AGENTS.md, docs/specs, this change; README.ko.md after B | `fails=0` with the expected file count; every pinned path exists at the pinned commit | A partial file list counted as success |
| English | `rg -n "[가-힣]" docs/specs README.md` | Tree after diff B | No match | |
| Tokens preserved | Token script (plan) | Each of the nine spec files and README.md against its A2 baseline; README.ko.md paired with README.md | Equal sets in each category the plan lists; a missing baseline fails | A skipped file counted as success; any changed command, path or number |
| Meaning preserved | Independent review of diff B | Korean and English of native-gate, conformance, run-code, decisions, ipc-protocol, regate, gateway | No unresolved meaning difference | Weaker refusal, timing or scope wording |
| gateway.md marked | Read gateway.md first lines | gateway.md | Unimplemented, no authority, restated by its change | Wording that permits a run |
| Rules and nits | Read AGENTS.md and workspace.md | Tree after diff B | Language rule updated, an illustrative healthy-output example, no devflow 0.13.0 | Invented test counts or a claim of a current run |
| Privacy | pre-commit hook (`scripts/privacy-check.ps1`) | Each commit | Hook passes | `--no-verify`; machine data |
| Docs only | `git diff --stat main...docs-consolidation` | Branch | Only docs/, README.md, README.ko.md, AGENTS.md | Code, fixture, script, `.cargo` or Cargo change |

## Contracts changed

- native-gate.md: new §1, §6, §7, §9; §3, §4 and §8 extended; R3 corrections.
- conformance.md and gateway.md: new.
- run-code.md: new §6 and §7; header wording.
- product.md, workspace.md, ipc-protocol.md, decisions.md, regate.md: per R2.
- AGENTS.md: task table, Language, Commands example. README.md: English; README.ko.md: new.

## Preservation

- No rule allows more, refuses less or later, or widens scope than before; shown by the two independent reviews.
- Code, fixtures, scripts, `.cargo` and Cargo files are unchanged, so this change does not itself alter any gate-key input or
  fixture hash; shown by `git diff --stat` together with a clean `git status`.
- Code comments and compiled strings are untouched (intent decision 3).
- The archive convention for finished changes stays (AGENTS.md, README.md, workspace.md).

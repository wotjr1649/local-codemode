# Plan: Fewer failed attempts in run_code
Status: draft

## Goal

Make spec S1 to S3 with their tests, vectors and contract texts for v0.6.1, check them with a small model run on the candidate before the full conformance, and hand the release and next-measurement their changes, with the owner's rule for the USB stick test (spec S5).

## Files and order

1. `crates/codemode-gateway/src/tools.rs`: the description in `g_tools()` (S1); `QUERY_CHARS` `0..=256` (S2); in `search`, the four `invalid()` returns become one `search_refused()` with S3's message as `codemode.message` and a text block of the same JSON (the `definition` refusals keep `invalid()`); after the match, `hint` when no tool matched, the query has a word and `incomplete` is empty (S3). Tests in the file: update `run_code_description_is_the_spec_text`; add `empty_query_is_whitespace`, `refused_search_says_how` and `hint_only_when_nothing_matches` (AC1 to AC4).
2. Tests that read the old forms: `tests/modes.rs` `denial_is_indistinguishable_on_every_route` :327-328 (the search with no hit now carries the hint, equal for both registrations) and `search_pages_matches_and_rejects_bad_input` :747-760 (`""` leaves the bad list; the others also assert the message); `tests/run_code.rs` `in_code_discovery_gives_the_defined_result` :988-992 (the refused case becomes a 257-character query; `""` gives the whole page); `tests/authorization.rs` `discovery` :1075 (`""` leaves the bad list, a 257-character query takes its place).
3. Golden vectors, each new hash approved by the owner and recorded in `tests/vectors/README.md`: `2025-11-25/g-discovery.json` (description; core step 19, `""`, now a page; the refusals at core steps 21, 23, 25 and 27 carry the message), `2025-11-25/g-no-servers.json` (description; its search with no server carries the hint), `2026-07-28/g-list-downstream-error.json` (description). Unchanged: `g-display-and-closed.json` (its empty search has `incomplete`), the `g-run-code` vectors and the relay vectors of `codemode-protocol`.
4. Contract texts: gateway §10.4 and §11.6, conformance §10 (the P5-10 row and the reuse sentence after the S11 rule), the decisions row (spec, Contracts changed).

## Commands and expected assertions

Through `tether --timeout 1800 --`, each must exit 0 (AGENTS.md): the three Gateway workspace commands, then the three root workspace commands (this diff touches no root crate and not the root `Cargo.lock`), then `git diff --check` and `scripts/privacy-check.ps1`. fmt prints nothing, clippy ends with "Finished" and no warning, every "test result" shows "0 failed" and the Native conformance tests stay ignored.

## Model check before the full conformance

Own owner approval (the runs, the token cap, the Codex measurement home, and the measurement exception of AGENTS.md for the Codex code-mode cell, whose `exec` code runs outside the Worker).

- When and bytes: after the release workflow's run 1 for v0.6.1 (D-31) and before the table of conformance §10, on the candidate artifact, whose hashes equal its `SHA256SUMS`. A FAIL here costs a new candidate, not a conformance.
- Where: a root prepared as next-measurement plan step 8 prepares one (perf-effect-proof S2: hashes, core `doctor` `Ready`, smoke PASS; the PC's support conditions rechecked and the synthetic smoke Worker first). One synthetic server `svc-02`, `--shift 5`, `allow` `["dataset", "scalar"]`, in that root's settings. Claude Code as in auto-use-060: `--plugin-dir` with a plugin copy, `--setting-sources project` in an empty directory, its default tools denied by the hook, a canary first. Codex in the measurement home as in auto-use-060 (`auto.ps1` Check and Finish): the marketplace and the plugin copy added before and removed after, `config.toml` compared; nothing of the sign-in is read.
- The real install aside: not needed. The plugin copy's two entries run `<root>\bin\codemode-gateway.exe serve --host <host>` and carry no hook (auto-use-060.md D6 (2)); the texts under test are the Gateway's own and the same bytes in that root. The hook and the pointer path, the only parts that need the real layout, do not change here, and the release Host smoke covers them. The real install and state are neither read nor written.
- Cells: Claude Code (claude-opus-5-6, medium); Codex direct (perf-effect-proof S11's G catalog, `tool_mode` `direct`, plus the plugin: the measurement's G cell); Codex code mode (auto-use-060's configuration). Host versions recorded. Codex code mode is needed: the failures were recorded only there (6 of 6 runs each), while direct mode has no record of them (v0.5.0 had the old sentence, 0 of 210), so only that cell can show that the texts remove them.
- Tasks, new (no recorded run, no held-out tool; answers from synth's formulas, fixed now):
  - M1 `A tool returns a fixed number. What is three times that number? Reply with only the number.` Correct: a `scalar` call on `svc-02` whose result holds 42, and the answer 126. No tool's text holds both "fixed" and "number", so a two-word search finds nothing and the hint applies; "fixed" alone is also in `dataset`'s description ("50 fixed records"), so a one-word search may reach it first (recorded, not judged).
  - M2 `What is the total amount of the purchases in category b on page 4? Reply with only the integer.` Correct: a `dataset` call on `svc-02` with `page` 4, and the answer 736 (shift 5: ids 151 to 199 with id % 4 = 3, 13 records). Of the 48 sums for shift 5 and shift 0 (each page with each category or with all, each category over the four pages) only this one is 736, so a missing or wrong `page` or category does not give it; category d was dropped because page 4 and the default page 1 both give 560. "purchases" is in no tool's text.
- Runs: 3 of each task per cell, M1 and M2 alternating, 18 runs; Codex direct, then Codex code mode, then Claude Code. Stops: 900 s and 40 requests a run (perf-effect-proof S8.4); a NOT_RUN, a deviation or a run that takes the total over 1.5 million tokens stops the batch (expected about 1.0 million).
- Pass rule, fixed before the first run: PASS when every run is correct (the named call and the answer) and in each cell at most 1 of its 6 runs has a `run_code` result with `return not in a function` or a `tools.search` reply with `InvalidRequest`. Otherwise FAIL: no conformance on this candidate; the owner decides the texts, then a new candidate and this check again. A batch stopped by a cap, a NOT_RUN or a deviation is no PASS: no conformance on this candidate. In v0.6.0 each of the two counted 6 of 6 Codex runs; in one cell a true rate of 50% passes with probability 0.11, one of 10% with 0.89; all three cells must pass, so with 10% in each the whole check passes with about 0.69.
- Reported, no verdict: requests and total tokens per run; the runs whose model saw the hint or the refusal message, counted in the `run_code` result the model received (the transcript's tool result), not in the Gateway's reply; the runs that used `''`; the first tool; Claude Code's denied tools.
- Records in ignored `.local/fewer-retries-check/`; a redacted summary in `artifacts/fewer-retries/verification.md`; no raw report printed whole.

## Release evidence (v0.6.0 to v0.6.1)

The release change decides; these rules apply as written.

| Item | Rule | v0.6.1 |
|---|---|---|
| Version | D-18 (3): "a published version is never reused" | v0.6.0 is published (`release.json` on `main` names its assets), so v0.6.1 |
| Reuse by hash | conformance §10: "Where the row permits reuse, evidence belongs to the three hashes" | none: the Gateway changes, and the Worker embeds its version (`codemode-worker/src/main.rs` :33 `BUILD_ID`) |
| C-02, C-03, C-04, C-07, C-10 to C-13, C-20 | "Reuse earlier evidence only when `git diff --stat` … shows no change under the item's inputs and `Cargo.lock`; otherwise rerun" | rerun: the version bump changes the root `Cargo.lock` (as 334611d did for 0.6.0) |
| C-05, C-06, C-16, C-18 | collected on the release workflow's runners | collected |
| C-08 doctor; C-09 B-04 | "Rerun on the development PC on the release bytes"; "Rerun on the release bytes in a throwaway root" | rerun |
| C-09 B-05 | "run `n08-observe`. Run `host-nested` … when the §5 rule requires them; otherwise reuse the earlier evidence and record NOT_RUN with its reference"; §5 and D-20 (1): process code, their fixtures, "an external dependency of the images these steps run … or the Rust version; a change of the Gateway's lock alone does not count", a Windows feature update; D-23 (1) | `n08-observe` runs; `host-nested` in both Hosts, `elevated-host` and the Ctrl-C steps reuse v0.6.0's (D-32 (1)), NOT_RUN with that reference, as D-24 (3) did for v0.4.1, unless the Rust version or a Windows feature update changed |
| Relay rows (G) | "Run on the release bytes on owner authority … A row not run is NOT_RUN" | run |
| C-17; C-19 | "reuse by the C-02 rule when its inputs are unchanged, otherwise NOT_RUN and listed"; "Reuse while rquickjs is unchanged" | NOT_RUN and listed; C-19 reused |
| C-23 and D-15; clean environment | "Rerun at release time"; "Collect on the development PC" | rerun |
| Host smoke | D-20 (1): "the Host smoke of each release still runs the product inside Claude Code and connects it in Codex" | run; F4's `tools.search(" ")` stays valid |
| Plugin bytes | D-24 (5): the `PATH` residual is reopened when a release changes plugin bytes | the release change records it again |
| Drive kinds (P5-10) | spec S5, this change: the stick test runs "only when a drive input changed since the bytes that last passed this row … When it does not run, the release record says NOT_RUN with the reference of the run that last passed, and `removable` stays in the set"; with the reuse sentence after §10's S11 rule amended | NOT_RUN, naming v0.6.0's release run (stick attached, `smoke` and `file-canary` passed; D-32 (4)); `removable` stays; `file-canary` is expected `blocked` by the ACL-less canary alone (spec S5) |

The model check is no conformance row and stands for none; the v0.6.0 automatic-use result (D-32 (5)) stays a v0.6.0 screen.

## Note for the next conformance runner (not written now)

Built from `.local/spike-scan/.work/conf-060.ps1`, it runs without a stick (spec S5). The few places:

- The header comment (lines 4 to 7): the stick sentence goes.
- `Stick` (from line 158): instead of exactly one lettered removable drive, refuse to start (`NotStarted`) while any is attached, since the harness writes its canary folder on every one; `Removable` stays, `Volume` goes.
- `source` (line 381) calls that check and records no `STICK` line (line 443); `StickLetter` and `Shown` (lines 167 to 181) go, with their calls in `smoke` (line 477) and `file-canary` (line 497).
- Unchanged: `file-canary`'s one accepted blocked item (lines 482 to 487), the owner's `file-canary-limit` approval (line 371) and the folder-canary check (lines 489 to 496).
- The release record says P5-10 NOT_RUN with v0.6.0's reference.

## next-measurement

Its amendment is drafted in `.local/spike-scan/.work/next-measurement-061.diff.md` for its own approval: the release v0.6.1, held-out tasks written after this design is approved in place of H1 to H4 (its S2 rule), a line on the chance table, the preconditions; H1 to H4 are written only after this check passed, on the final texts, and the new H1, like the old one, names neither server nor tool and says what the tool does in words of the tool's description. Its approved files are not edited here; applying the draft voids their approval until the owner approves again.

## Git

Branch `feat/fewer-retries` from `origin/main` (c0bceb3) in `.local/wt-retries`. No commit, push or PR without the owner's request; the pre-commit privacy hook is never bypassed.

## Risks

- The token prices are estimates; the Host smoke and `codex debug prompt-input` read the real ones.
- `'word'` may bring single-word searches that match many tools in a large registry: at most 20 items a page, each `ts` at most 1 KiB.
- `''` lists every tool; with 128 tools that is 7 pages, so the hint names it last.
- A script that returns only `structuredContent.items` shows neither the hint nor the refusal message (spec S3); the recorded scripts returned the reply or its `structuredContent`. The check counts what the model received.
- The model check is a screen of 6 runs per cell; a PASS does not prove the causes gone, and the measurement's pilot shows more.
- Codex code mode may still print whole results and sum by hand in a second `exec`; that is the Host's and not this change's.

## Rejected alternatives

- A top-level `return` that works; object or server arguments of `tools.search`; any-word matching or every tool on no match; `tools.describe`'s signature in the description (spec S4).
- Guidance only on failure for `return`: the request is lost anyway, and Codex fixed it by itself every time.
- No model check before the conformance: a wrong text would cost a whole conformance and Host smoke.

# Spec: List the plugin in the owner's marketplace
Status: draft

## Goal

The plugin at each release tag installs that tag's release, the files published are still the tested ones, and after the pass rule of next-measurement is met and accepted the plugin is listed in wotjr1649/marketplace as `local-codemode@wotjr1649` ([intent](intent.md)).

## Rules

### R1. `release.json` in the tagged commit

A release of version V takes two candidate runs of `release.yml` on `main`, close together:

1. **Run 1**, from the version commit A (both workspace versions V; `release.json` still pins the previous release). Its builds and runner evidence run as today and it supplies the hashes for B. Its publish job does not run (item 4).
2. **The pin commit B**, merged right after run 1: `git diff --name-only A B` is exactly `plugins/local-codemode/release.json`, which then holds `version` V and, for each of the three executables, `url` `https://github.com/wotjr1649/local-codemode/releases/download/vV/<name>` and `sha256` from run 1's `SHA256SUMS` (today's S2 shape, unchanged). It lands by a PR like any other. Any other change between A and B needs a new run 1.
3. **Run 2**, dispatched from B right after it merges. Its two builds and its runner evidence run as today; with `pinned` true it reaches the `release` environment and waits there for the owner.
4. `release.yml` change, nothing else in the workflow: the `candidate` job gets one step after "Compare the two builds" that reads `plugins/local-codemode/release.json` at `$GITHUB_SHA` (`gh api` contents read with the job's token, `contents: read` as today) and writes the job output `pinned`: `true` only when the file parses, its `version` equals V, `assets` has exactly the three names, and each `url` equals `https://github.com/$GITHUB_REPOSITORY/releases/download/v$VERSION/<name>` and each `sha256` equals that name's line in the candidate's `SHA256SUMS`; otherwise `false`, which does not fail the job. The step writes one summary line ("release.json pins this candidate: yes|no"). The publish job's condition becomes `github.ref == 'refs/heads/main' && needs.candidate.outputs.pinned == 'true'`. The header comment names this decision (marketplace-listing) by its number. The step first saves the file to a temporary file and then compares; before PR 1 merges, those comparing lines run unchanged in bash against three fixtures beside a fixture `SHA256SUMS`: a `release.json` that pins it (`true`), the same with one hash changed (`false`) and the same with another version (`false`); the three outputs go into the PR.
5. **The tests on the shared bytes.** `pinned` true in run 2 means its files equal run 1's byte for byte. Release conformance, the owner-run steps and the Host smoke run on these bytes ([conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes)) while run 2 waits. Before approving, the owner checks: (i) `git diff --name-only A <run 2's commit>` prints exactly `plugins/local-codemode/release.json`; (ii) the hashes in run 2's summary equal run 1's `SHA256SUMS`; (iii) every release test passed on these bytes. Only then does the owner approve run 2's `release` environment; its publish job attests, tags run 2's commit B (`--target $GITHUB_SHA`, as today) and publishes. Run 1 ends like a branch run, without asking for approval. If run 2's wait ends before the tests do, a new run 2 from the same B builds the same bytes and is checked again by (i) and (ii).
6. Run 2 with `pinned` false is a reproducibility failure, and a failed release test is a failed candidate: in both cases nothing is published, run 2 is not approved, B is reverted, and the cause is fixed before a new A, run 1, B and run 2. D-18 (3) lets the version be used again.
7. The closing PR after publication no longer moves `release.json`.

Evidence: the release verification records both run IDs and commits, `git diff --name-only A B` and `git diff --name-only A <run 2's commit>`, run 2's `pinned` line and that run 2's `SHA256SUMS` equals run 1's. Every conformance row is collected on the bytes both runs share and holds for the published files by that equality; run 2's runner evidence (C-05, C-06, C-16, C-18) is collected by the workflow as today. Builds are reproducible across commits that change no build input: the two v0.5.0 candidates, before and after the plugin entry fix, had equal hashes (D-28 (3)); `release.json` is read by no crate at build time (the installer reads a given file at run time).

From B until publication, an install or update of the plugin from `main` fails its download of V and an existing install keeps running; the catalogs name tags and are not affected.

### R2. The repository's own marketplace file (deleted after the listing is verified)

`.claude-plugin/marketplace.json` (install id `local-codemode@local-codemode`) is deleted in the closing PR of the listing, after the after-checks of R3 pass, as membaton's repository has no marketplace file and is installed only through wotjr1649/marketplace. Until then it stays. Its only user is the owner, so no move guide is written; the owner moves their own install in after-check 4 (R3).

Its uses and what replaces them:

| Use | Replacement |
|---|---|
| `crates/codemode-gateway/tests/plugins.rs` `marketplace_lists_the_one_plugin` | Deleted; the catalog entry is checked where it lives (R3 before-checks) |
| `plugins.rs` `no_drive_path_or_user_name` pushes the file | That one line is removed; the module comment drops "the marketplace file" |
| Codex Host smoke: `codex plugin marketplace add <test root>\mkt` from a copy of the file | The smoke runbook writes its own disposable marketplace file in the test root (today's content), never tracked |
| Claude Code Host smoke | None: it loads the plugin with `--plugin-dir` |
| README, workspace §1 layout line | R5; the layout line is removed |

`scripts/`, `release.yml` and `privacy-check.ps1` do not use it.

### R3. The catalog entries, README lines, checks and rollback

`<V>` is the listed version; `<sha>` is the full 40-character commit the tag `v<V>` names (peeled). Each entry is appended as the last element of `plugins`, in the files' two-space indentation. The catalogs do not repeat the version (marketplace README rule); the plugin manifests carry it.

`.claude-plugin/marketplace.json`:

```json
{
  "name": "local-codemode",
  "description": "A local Code Mode Gateway: restricted JavaScript over the MCP tools you registered, run in a fresh runtime inside an isolated Worker.",
  "source": {
    "source": "git-subdir",
    "url": "https://github.com/wotjr1649/local-codemode.git",
    "path": "plugins/local-codemode",
    "ref": "v<V>",
    "sha": "<sha>"
  }
}
```

`.agents/plugins/marketplace.json` (policy and category as the two existing entries):

```json
{
  "name": "local-codemode",
  "source": {
    "source": "git-subdir",
    "url": "https://github.com/wotjr1649/local-codemode.git",
    "path": "plugins/local-codemode",
    "ref": "v<V>",
    "sha": "<sha>"
  },
  "policy": {
    "installation": "AVAILABLE",
    "authentication": "ON_INSTALL"
  },
  "category": "Productivity"
}
```

The description is `plugin.json`'s. One folder serves both Hosts: Codex reads `.codex-plugin/plugin.json` and not `.mcp.json` ([workspace §1](../../../specs/workspace.md#1-actual-root-layout)).

Marketplace README (Korean, as that file). The table row, after membaton:

```text
| local-codemode | `local-codemode@wotjr1649` | [최신](https://github.com/wotjr1649/local-codemode/releases/latest) | [wotjr1649/local-codemode](https://github.com/wotjr1649/local-codemode) |
```

In "설치", after the devflow lines:

```text
local-codemode는 Windows 11 24H2 이상 x64 전용이다. 플러그인 훅이 태그에 고정된 릴리스의 실행 파일을 설치한다. 요건·제한·제거는 [README](https://github.com/wotjr1649/local-codemode#install-update-and-uninstall)를 따른다.
```

In "유지보수", after step 3:

```text
   local-codemode는 태그의 `plugins/local-codemode/release.json`이 같은 버전과 그 릴리스 `SHA256SUMS`의 세 해시를 가리키는지도 확인한다.
```

Before-checks, on a local branch of a catalog checkout in an ignored folder, nothing pushed:

1. `claude plugin validate .claude-plugin/marketplace.json` in the checkout: "Validation passed" or "Validation passed with warnings", exit 0.
2. `claude plugin validate` on `plugins/local-codemode` of a checkout of `v<V>`: no error. Warnings are recorded; by the owner's decision of 2026-12-24 they are accepted (product §5's "listing items").
3. Both catalogs: equal `name`, `url`, `path`, `ref` and `sha` for local-codemode; the diff against the catalog's `main` only adds the two entries and the README lines.
4. `git ls-remote https://github.com/wotjr1649/local-codemode.git refs/tags/v<V>` (peeled) equals `<sha>`; at `<sha>` both manifests and `release.json` name `<V>` and the three hashes equal the published `SHA256SUMS`; the release is published and immutable.
After-checks, after the owner-approved merge to the catalog's `main`:

1. Fresh disposable homes: `claude plugin marketplace add wotjr1649/marketplace`, `claude plugin install local-codemode@wotjr1649`; `codex plugin marketplace add wotjr1649/marketplace`, `codex plugin add local-codemode@wotjr1649`, `codex plugin list`: installed and enabled; files equal the tag's.
2. Update: `claude plugin marketplace update wotjr1649`, `claude plugin update local-codemode@wotjr1649`; `codex plugin marketplace upgrade wotjr1649`, `codex plugin add local-codemode@wotjr1649`: exit 0, files unchanged. (A move to a new tag is checked when the catalog next moves.)
3. Codex hook trust: in the disposable Codex home the plugin's `SessionStart` hook is listed for review in `/hooks` and is not run before trust (owner-observed; no turn after trust there).
4. Owner-run, on the owner's PC (touches the real install): in each Host, remove `local-codemode@local-codemode` and the `local-codemode` marketplace first, then install `local-codemode@wotjr1649` (two enabled copies would start two Gateways); each Host's plugin list holds exactly one local-codemode; one new session each: the hook leaves `bin\current` at `<V>`, `codemode-gateway.exe doctor` shows `version` equal to `expected_version`, one `run_code` call passes.

Rollback: for the first listing, one revert commit removes both entries and the README lines, pushed after the owner's approval; users remove `local-codemode@wotjr1649` (`claude plugin uninstall`, `codex plugin remove`), install, settings and state stay, and the own marketplace file still exists because R2 deletes it only after the after-checks. For later versions both entries move back to the previous verified tag and `sha` together (marketplace README). Tags and releases are never rewritten.

### R4. The v0.2.0 row of product §5

Still true: a Host that still holds the v0.2.0 plugin runs its old hook, which, when no v0.3.0 or later process holds `bin`, moves the versioned `bin` to `bin.old` and installs flat v0.2.0 files; `install` and `update` then refuse with exit 3 until the README's one-time steps, so the damage is loud. No longer true after the listing: "no marketplace listing". New: the listing cannot install v0.2.0, since `local-codemode@wotjr1649` starts at the first listed tag.

Smallest answer (row text): keep it an accepted residual; replace the reason "no external users, no marketplace listing" by "no external users of the old plugin; the listing starts at a later tag and cannot install v0.2.0; a v0.2.0 hook's damage makes `install` and `update` refuse with the README's steps"; the last column becomes "Revisited for the listing (marketplace-listing): stays accepted; reopened if a v0.2.0 plugin is reported after it." Row 63's "the listing items are resolved before any marketplace listing" becomes "the listing items are checked at the listed tag by marketplace-listing (R3)".

### R5. This repository's README (both languages, closing PR)

README.md, and README.ko.md with the same content in Korean, in the PR that deletes the own marketplace file:

- Current status: drop "a listing in any other marketplace than this repository's own marketplace file;".
- Host plugin, first sentence: "One plugin folder, `plugins/local-codemode`, serves both Hosts. It is listed in the owner's marketplace [wotjr1649/marketplace](https://github.com/wotjr1649/marketplace) as `local-codemode@wotjr1649`, pinned to a release tag; the catalog moves to a new tag only after that release is checked, so the plugin can trail the latest release." The rest of the paragraph stays as it then reads (for example a sentence on Codex's tool loading key or on what an unused session costs).
- Claude Code: "`claude plugin marketplace add wotjr1649/marketplace`, then `claude plugin install local-codemode@wotjr1649`. Update: `claude plugin marketplace update wotjr1649`, then `claude plugin update local-codemode@wotjr1649`; the new version loads in the next session. Remove: `claude plugin uninstall local-codemode@wotjr1649`." The scope and running-session sentences stay.
- Codex: "`codex plugin marketplace add wotjr1649/marketplace`, then `codex plugin add local-codemode@wotjr1649` (`codex plugin list` shows it installed and enabled); review and trust its hook in `/hooks`. Update: `codex plugin marketplace upgrade wotjr1649`, then `codex plugin add local-codemode@wotjr1649`, and trust a changed hook again. Remove: `codex plugin remove local-codemode@wotjr1649`, and `codex plugin marketplace remove wotjr1649` when no other plugin of that marketplace is used."
- After "Update takes the latest release": "With the plugin installed, update through the plugin: its hook makes the version of its `release.json` current, so a newer release installed by `update` is replaced at the next session start until the plugin moves to it."
- No effect claim beyond what the measurement's published results and gateway §6 allow.

### R6. Order and approvals

1. The owner approves these documents (intent and design; independent read-only audit first, since R1 touches the hook's trust anchor and the release flow).
2. PR 1 (release.yml R1.4 with its fixture test, the new decision, workspace §1, conformance §10): merged on the owner's approval, before the version commit A of the next release. Planned order: short-tool-text, lighter-start, then PR 1, all before A; PR 1 needs nothing from the other two, and the release change lists the order.
3. The next release under R1: run 1 (owner dispatch) → pin PR B (owner merge, right after run 1) → run 2 (owner dispatch, from B) → `pinned` true, run 2 waits at `release` → the tests on the shared bytes (owner authority each) → the owner's checks of R1.5 → the owner approves `release` → published, tag on B. A failed test or `pinned` false: R1.6.
4. The measurement of the change next-measurement (its own documents and approvals).
5. Gate "shown": the pass rule of next-measurement (the upper end of the interval below 1.0 on every task, against direct MCP and against the Host's own code mode, in each Host), as its approved spec fixes it before its runs, is met in its redacted verification and the owner has accepted the result. This change names that rule and does not define it; no other measurement stands for it. Not shown: stop here; no listing; the own marketplace file stays; R1 stays.
6. Catalog branch locally → before-checks → owner approves the branch push and PR → owner approves the merge → after-checks → owner-run after-check 4.
7. Closing PR here (R2, R4, R5, the listing decision, tests, archive): merged on the owner's approval.

Not before step 5: any write to wotjr1649/marketplace (branch, PR, commit); tracked text on `main` naming `local-codemode@wotjr1649` as an install path; deleting the own marketplace file. Allowed before: steps 1 to 4 and local drafts in ignored folders.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| 1 Publish only a pinned run | Review of the release.yml diff; the fixture test of the pin step; the next release's two runs | Three fixtures; run 1 from A, run 2 from B | Fixtures: `true`, `false`, `false`; run 1: `pinned` no, publish job skipped, no approval request; run 2: `pinned` yes, publish only after the checks of R1.5 and the approval | A run with `pinned` false reaching attestation; any other workflow change |
| 2 Tag installs its release | Before-check 4 | Tag `v<V>` | Manifests and `release.json` name `<V>`; hashes equal `SHA256SUMS` | A tag whose `release.json` names another version |
| 3 Evidence rules | Doc review of PR 1 | conformance §10, workspace §1, decisions | The bytes tested, the run that publishes and the equality rule stated once | Evidence claimed for the published files without the equality |
| 4 Nothing before "shown" | Owner's acceptance record; marketplace history | Steps 1 to 4 | No marketplace write; no new-id install text on `main` | Any write before step 5 |
| 5 Catalog entries | Before-checks 1 to 3 | Catalog branch | Exact R3 entries, equal fields, validate exit 0 with no error | Changes to devflow or membaton entries |
| 6 Remote install and update | After-checks 1 to 3 | Disposable homes | Installed, files equal the tag's, update exit 0, hook listed for review | Touching the real install or state |
| 7 README | Doc review of the closing PR | README.md, README.ko.md | R5 text in both | The old id as the install path |
| 8 Own marketplace | Gateway workspace fmt, clippy, test | Closing PR | Exit 0; the file and its test gone | A plugin file or version change |
| 9 Product §5 | Doc review of the closing PR | Rows 63, 64 | R4 text | "no marketplace listing" as a reason after the listing |

## Contracts changed

- `.github/workflows/release.yml`: R1.4 (PR 1).
- [decisions](../../../specs/decisions.md): a new decision (PR 1, the next free number at merge) amending D-18 (1): a release takes run 1 and, right after it, a run 2 from the pin commit; the release tests run on the bytes both share, and only a run whose `release.json` pins its files publishes, after the owner's checks of R1.5; D-18 (2) to (4) stand. A second new decision (closing PR, the next free number at merge): the listing in wotjr1649/marketplace and the deletion of the own marketplace file.
- [workspace §1](../../../specs/workspace.md#1-actual-root-layout): the release paragraph states R1 (PR 1); the layout line of `.claude-plugin/marketplace.json` goes and "A marketplace listing happens only on the owner's request" names the listing; the other sentences of the plugin paragraph stay as they then read (closing PR).
- [conformance §10](../../../specs/conformance.md#10-release-run-on-the-release-bytes): the two-run rule and its evidence (PR 1).
- [product §5](../../../specs/product.md#5-deferred-items-and-release-conditions): rows 63 and 64 (R4, closing PR).
- README.md, README.ko.md: R5 (closing PR).
- `crates/codemode-gateway/tests/plugins.rs`: R2 (closing PR).
- wotjr1649/marketplace: both catalogs and its README (R3).

## Preservation

- D-18 (2) to (4); the build job; the publish job's steps (byte check, tag check, workflow-file check, attestation, verification, publication): the release.yml diff touches only the new candidate step, its output and the publish condition and header.
- The `release.json` shape (`check_release`), the hook, the installer, the plugin files and the version: no change; the Gateway workspace tests pass.
- Install root, settings and state across the owner's move: untouched by plugin removal (after-check 4).
- devflow and membaton catalog entries: unchanged (before-check 3).

# Intent: List the plugin in the owner's marketplace
Status: draft

## Problem

The plugin is installed today from this repository's own marketplace file (`local-codemode@local-codemode`), which follows `main`. The owner wants the plugin listed in the owner's marketplace repository [wotjr1649/marketplace](https://github.com/wotjr1649/marketplace), the way membaton is listed there: each catalog entry is a `git-subdir` source pinned to a release tag and its commit, and users install `<name>@wotjr1649`. That only works when the plugin at a release tag installs the release of that tag. It does not today: the tag v0.5.0 (a45ce10) carries a `plugins/local-codemode/release.json` that still names v0.4.1, because the closing PR after publication moves it (a7244ee). Listing that tag would install the old version. membaton avoids this by committing `release.json` first and tagging that commit; our release flow ([D-18](../../../specs/decisions.md#d-18)) tags the commit the tested candidate was built from.

## Outcome

- From the next release on, the commit a release tag names holds a `release.json` that pins that release's three executables, and the published files are still exactly the tested ones (D-18).
- After the measurement of the change next-measurement has met its pass rule and the owner has accepted the result, both catalogs of wotjr1649/marketplace list `local-codemode` at that release's tag and commit, and its README lists the install id `local-codemode@wotjr1649`. Remote install and update work in both Hosts.
- This repository's README (both languages) tells how to install, update and remove the plugin through the listing; the own marketplace file is deleted after the listing is verified.
- The product §5 row on a Host that still holds the v0.2.0 plugin, "revisited before any marketplace listing", has its answer.

## Affected users and systems

Prospective users who install from the listing; the owner's own install from `local-codemode@local-codemode`; `.github/workflows/release.yml` and the release evidence rules; `plugins/local-codemode/release.json` at release tags; `.claude-plugin/marketplace.json` and the tests and Host smokes that use it; README.md and README.ko.md; the owner's marketplace repository (two catalogs and its README). No executable, plugin file or version changes for this change.

## Constraints

- D-18 stands where not amended: the publish job publishes only the files its run built and the owner tested, after the owner approves the `release` environment; attestation only after that approval; a published version is never reused; agents never approve.
- `release.json` is a trust anchor: with `--release-json` the installer runs no `gh attestation verify` and trusts the pinned hashes ([workspace §1](../../../specs/workspace.md#1-actual-root-layout)). Whatever puts it into a tagged commit must bind it to the tested, attested files.
- Every write to wotjr1649/marketplace (branch push, PR, merge, rollback) needs its own owner approval; it is a public repository, so a pushed entry may be cached or indexed even after a revert.
- Checks never read or write the real install `%LOCALAPPDATA%\local-codemode` or the real state `~\.local-codemode`; a Host session started with the plugin runs its hook against the real install, so such a step is owner-run.
- Public repository: no personal data or machine identifiers in tracked files, commits or PR text.

## Decisions

Owner, 2026-12-24 (chat):

1. This round ends with the listing in wotjr1649/marketplace, using membaton's way (a `git-subdir` entry per catalog, pinned to the release tag and commit).
2. The order stays: the listing comes last, after the next version's measurement shows the effect (that measurement is the change next-measurement).
3. Each write to the marketplace repository needs the owner's approval.

Owner, 2026-12-24 (selection UI):

4. `release.json` enters the tagged commit by the two-run order with the pin commit (spec R1).
5. The own marketplace file is deleted after the listing is verified, and nothing else: the owner is its only user, so no move guide is written (spec R2).

Decided: `claude plugin validate` errors block the listing and warnings are recorded (spec R3); the v0.2.0 row stays an accepted residual with a new reason (spec R4).

## Open questions

None. Decided by the owner on 2026-12-24: `claude plugin validate` errors at the listed tag block the listing; warnings (product §5 recorded "no icon" and "undeclared network hosts" for v0.1.1) are recorded and accepted (spec R3).

## Acceptance criteria

1. A candidate run whose commit's `release.json` does not pin its candidate files ends without the publish job; a run whose `release.json` pins them reaches the owner's approval (release.yml, first exercised by the next release's two runs); before PR 1 merges, the pin step gives `true` for a fixture that pins and `false` for one with a changed hash and one with another version.
2. At the next release tag, both plugin manifests and `release.json` name that version, and the three `release.json` hashes equal the release's `SHA256SUMS`.
3. The evidence rules say which bytes are tested (those both runs share), which run publishes and why the tested evidence holds for the published files (conformance §10, workspace §1, the new decision amending D-18).
4. Nothing is written to wotjr1649/marketplace, and no tracked text on `main` names `local-codemode@wotjr1649` as an install path, before the pass rule of next-measurement is met and the owner has accepted the result.
5. Both catalogs carry the exact entries of spec R3, with equal name, url, path, ref and sha, the other entries unchanged, and `claude plugin validate` reports no error.
6. In disposable Host homes, remote install and update of `local-codemode@wotjr1649` succeed in Claude Code and Codex, the installed plugin files equal the tag's `plugins/local-codemode`, and Codex lists the plugin's hook for review before it runs.
7. README.md and README.ko.md give the listing's install, update and remove commands.
8. The own marketplace file and its uses are removed after the listing is verified (spec R2), and the Gateway workspace tests pass.
9. Product §5 holds the answer for the v0.2.0 row and the listing items.

## Scope, exclusions, dependencies and permissions

In: release.yml and the evidence rules for the pinned `release.json`; the catalog entries, README row and lines and their checks and rollback; the own marketplace file and its uses; this repository's README install and update text; product §5. Out: any executable, hook, installer or plugin file change; the measurement and its pass rule (its own change, next-measurement); a listing anywhere else; changing devflow or membaton entries. Depends on: the next version's release under spec R1, next-measurement and the owner's acceptance of its result. Needs owner authority for: approving these documents, merging each PR, every release step of D-18, each write to wotjr1649/marketplace, and each step that starts a Host session with the plugin.

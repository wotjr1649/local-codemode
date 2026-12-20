# Spec: Follow-ups from the v0.1.1 Host smoke

## Goal

Record the plugin entry's PATH question as a reasoned residual, document the Codex daemon and Claude Code user-scope behavior for users, describe the supervisor generically, and give every remaining S13 gap a disposition, with no change to product, plugin or release bytes ([intent](intent.md)).

## Rules

### S1. Plugin entry and the Host's PATH (contract text in workspace §1)

The plugin entry stays as published: the Host finds `cmd.exe` through its own PATH, the entry sets `NoDefaultCurrentDirectoryInExePath=1` and runs only `!LOCALAPPDATA!\local-codemode\bin\codemode-gateway.exe`, exiting 9009 when that file is missing. The owner's criterion for a release (intent decisions) is a repository-controlled PATH change without a trust step that already allows running code. The Hosts' current documentation shows none:

- Claude Code applies `env` values from project and local settings after the workspace is trusted, or at startup in `-p` and SDK runs, which skip the dialog and count as accepted; only variables it classifies as safe ("model selection, timeouts and limits, and feature toggles") apply earlier ([when env values apply](https://code.claude.com/docs/en/settings-reference#when-claude-code-applies-env-values)). PATH is not named among them; that it is not "safe" is a reading of those categories, not a quoted rule.
- Trusting a folder is documented as letting its files run commands ("Once you trust a folder, its files can also run commands on your computer", [workspace trust](https://code.claude.com/docs/en/permissions#project-allow-rules-and-workspace-trust); [what runs before you trust a folder](https://code.claude.com/docs/en/permissions#what-runs-before-you-trust-a-folder)). In an interactive session in a folder never trusted, project `env` is not applied before the dialog, so a plugin server started then gets the user's environment.
- A user can turn project hooks off (`disableAllHooks`, or `allowManagedHooksOnly` in managed settings; [settings reference](https://code.claude.com/docs/en/settings-reference#disableallhooks)). A trusted repository's PATH then still redirects every bare-name launch of the Host (its shell commands and other servers started by name), so an absolute path in this entry alone would not remove that exposure; it stays a property of the Host's trust decision.
- Claude Code drops `LOCALAPPDATA`, `SystemRoot`, `ComSpec` and `PATHEXT` from project and local settings ([variables Claude Code ignores in env](https://code.claude.com/docs/en/settings-reference#variables-claude-code-ignores-in-env)), so a repository cannot redirect the Gateway path the entry builds.
- Codex loads project `.codex/` layers, including hooks, only for trusted projects, and plugin MCP servers are launched from the plugin; user configuration controls only their on/off state and tool policy ([Codex advanced configuration](https://learn.chatgpt.com/docs/config-file/config-advanced); [Codex MCP](https://learn.chatgpt.com/docs/extend/mcp?surface=cli)). Under Codex 0.179.0 a decoy `cmd.exe` first on the session's PATH did not stop the connection and a variable set in the launching shell did not reach the Gateway (S13).
- S13 status stays as recorded: the cwd decoy variant passed; the Claude Code PATH variant is unverified (the connection closed and the decoy was not captured), not PASS.

So the PATH variant is an accepted residual and no release is asked for. The residual is reopened when either Host changes these rules (for example classifying PATH as safe or applying project `env` before trust; checked in each release's S13 subset) or when a release changes plugin bytes anyway; making the entry start the System32 `cmd.exe` directly then needs its own approved release, because the S7 contract forbids `${` in `.mcp.json` and a fixed drive path is not portable.

### S2. README statements (README.md and README.ko.md, same meaning)

Existing statements that already satisfy intent AC2 and stay: the Codex process check and short Gateway lifetime (recovery step 1), the Codex working directory as the repository key (repository scope under Codex), and that a Codex plugin server gets none of the user's variables (`env` references). This change adds:

1. In the plugin section, after the Claude Code install command: the default `claude plugin install` scope is `user`, which loads codemode in every Claude Code session on the PC; `--scope local` (or `project`) limits it to one directory, and a running session keeps its Gateway until codemode is disabled there or the session ends.
2. In "Order and recovery": under Codex the Gateway can keep running after the session ends, so the hook can keep deferring until it exits; the deferral line may not be visible in the Host (in S13 it was not seen at the Claude Code level, and the deferral showed in the install root), so `doctor` (`version` against `expected_version`) is the check for a pending update.
3. In the plugin entry paragraph: one sentence that the Host finds `cmd.exe` through its PATH and why that is accepted (pointing to workspace §1).

### S3. Supervisor wording

- workspace §2 tool prerequisites: `tether` is replaced by "a process supervisor that enforces a timeout and confirms that the task-owned process tree exited"; the sentence states that commands written `tether --timeout N -- <cmd>` in docs/specs mean that supervisor with an `N`-second limit and that `tether` is the owner's private tool, and that `tether --list` in recovery steps means the supervisor's list of running tasks.
- conformance §2 required tools: `tether` is replaced by a link to that prerequisite; the command table, D-15, gateway and native-gate text stay as written and are covered by that definition.

### S4. Owner-run fixture headers

`elevated-host.ps1`, `host-nested.ps1` and `ctrlc-probe.ps1` get one ASCII comment line in their header: `tether` is the owner's private supervisor; another supervisor that enforces the timeout and reports the tree exit may stand in, with the command adapted by the person running it. No executable line changes.

### S5. Dispositions of the remaining S13 gaps (contract text: one row in product §5)

| Gap | Disposition |
|---|---|
| Codex shows no stale-version notice | Documented (README "Order and recovery", existing) |
| The hook's "update deferred" line was not seen at the Claude Code level (deferral shown by the install root) | Documented (S2 item 2) |
| Spaced plugin path unverified under Codex (it copies plugins to a space-free cache) | Open limitation |
| Runbook U1-U12 unverified (notably U7 busy-update deferral under Codex, U9 no-root recovery state, U12 per-mode tool names in Claude Code) | Open limitation |
| Installer and hook comments say the redirect host was not observed | Deferred to the next release that changes code |
| `claude plugin validate`: the marketplace and plugin manifests now pass; the plugin directory checks still report no icon (ICON_MISSING) and undeclared network hosts for the hook and server | Deferred to the marketplace listing (after the performance and effect proof) |

The product §5 row names these as "Host-level gaps of the first Host smoke" with the release condition "rechecked in the next release's S13 subset; the deferred byte changes join the next code release; the listing items before any listing".

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| Intent AC1: item 1 review recorded | Read workspace §1 | the new paragraph | S1 text with the four reasons and the cited URLs; entry described as unchanged | change `.mcp.json`, `ensure.ps1` or `install.ps1` (`git diff --stat` shows none) |
| Intent AC2: README statements | Read both READMEs | plugin and recovery sections | S2 items 1-3 present in both with the same meaning; existing statements kept | a timing value, a PASS claim or a personal path |
| Intent AC3: supervisor wording | `git grep -n tether -- docs/specs` and the fixtures | docs/specs, three fixtures | prerequisites and required tools generic; other mentions covered by the S3 definition; fixture headers per S4 | any executable fixture line changed (`git diff` of the fixtures shows only added comment lines) |
| Intent AC4: dispositions | Read product §5 | the new row | every S5 gap listed with its disposition | marking an unverified item verified |
| Intent AC5: no release | `git diff --stat main` | branch | no plugin, script, crate or Cargo file except the three fixture comments | a release step, Native run or Host smoke |
| Intent AC6: checks | fixture parse check | three fixtures | PowerShell parser reports 0 errors; the added comment lines are ASCII; existing bytes unchanged | — |

Intent AC6 (Rust and Cargo checks) does not apply: no Rust, Cargo or `.cargo` file changes; the fixture files are PowerShell read by no Rust test.

## Contracts changed

- workspace §1: new paragraph "Plugin entry and the Host's PATH" (S1). workspace §2: tool prerequisites (S3).
- conformance §2: required tools line (S3).
- product §5: one row (S5).
- README.md and README.ko.md: S2 items 1-3.

## Preservation

- Product, plugin and release bytes: no change (`git diff --stat` lists only the documents and the three fixtures).
- Archived records and the ignored S13 ledger stay as they are; the original S13 failure and unverified records keep their status.
- AGENTS.md Boundaries and the native-gate contract: untouched.

# Intent: Follow-ups from the v0.1.1 Host smoke
Status: draft

## Problem

The S13 Host smoke of v0.1.1 (Claude Code 2.1.353, Codex 0.179.0) left findings that the published contract and README do not cover:

1. The plugin entry `.mcp.json` starts `cmd.exe` by name. With a decoy `cmd.exe` first on PATH, Claude Code's codemode connection closed at once and the decoy was not captured, so the PATH variant is unverified, not PASS. The cwd variant passed, and under Codex the session's PATH does not reach the spawn.
2. Codex 0.179.0 runs plugin MCP servers under a shared, long-lived `codex app-server --managed-daemon`. The Gateway can stay alive after the Codex session exits; the session's PATH and a variable set in the launching shell did not reach the Gateway, while the per-repository scope selection (working directory) was correct. A ledger note that the working directory does not reach the spawn is an inference that conflicts with that scope observation. This affects the hook's update deferral, the README process check and `{"env":"NAME"}` references under Codex.
3. A user-scope plugin install exposes codemode to every Claude Code session on the PC: sessions of unrelated projects spawned Gateways during S13.
4. Tracked public text names `tether`, the owner's private supervisor, as a required tool: conformance (21 mentions), decisions D-15, gateway (two recovery steps), native-gate (owner recovery) and workspace (tool prerequisites); the owner-run fixtures `elevated-host.ps1` and `host-nested.ps1` invoke it and `ctrlc-probe.ps1` mentions it.
5. Smaller gaps: Codex shows no stale-version notice; the hook's "update deferred" line is not visible at the Claude Host level; the spaced plugin path is unverified for Codex (it copies plugins to a space-free cache); the installer and hook comments still say the redirect hosts were not observed (`scripts/install.ps1:26-28`, `plugins/local-codemode/hooks/ensure.ps1:18-20`), although S14 observed `release-assets.githubusercontent.com`; `claude plugin validate` warnings for the icon and network hosts remain for a listing.

## Outcome

- The threat-model question of item 1 is answered from primary sources and recorded: whether anything a repository controls can change the PATH a Host uses to start the plugin entry without a trust step that already allows running code. If no such path exists, the contract records why a PATH-only change grants nothing and the PATH variant stays an accepted residual; otherwise the owner is asked for a separate release that makes the entry start the System32 `cmd.exe` regardless of PATH.
- README.md and README.ko.md state the Codex daemon behavior (Gateway lifetime after a session, update deferral while it lives, no session PATH or shell variables at the spawn, per-repository scope following the observed working directory) and how to check for a live Gateway; the hook and recovery text match it.
- README.md and README.ko.md state that a user-scope install exposes codemode to every Claude Code session on the PC and show the narrower scope.
- Public specs describe the supervisor requirement generically (a timeout and a confirmed process-tree exit) instead of naming `tether` as required.
- The installer and hook comment fix (observed redirect host) is recorded as deferred to the next release that changes code.
- Each item of Problem 5 is either fixed, documented or recorded as an open limitation with its S13 evidence.

## Affected users and systems

Users installing the plugin in Claude Code or Codex; the plugin files (`.mcp.json`, `hooks/ensure.ps1`), `scripts/install.ps1`, both READMEs, the specs conformance, decisions, gateway, native-gate and workspace, and the owner-run fixtures `elevated-host.ps1`, `host-nested.ps1` and `ctrlc-probe.ps1`. The Worker, core, isolation, Broker authorization and settings format do not change.

## Constraints

- AGENTS.md Boundaries hold: MXC Native PSEC only, no fallback or relaxation, no repository-file server registration, no external diagnostic transmission, the public repository carries no machine-specific data or personal paths.
- The plugin version equals the workspace version and the `release.json` version (`crates/codemode-gateway/tests/plugins.rs:55`, archived p5-distribution spec S7). A plugin metadata change has landed without a version change (PR #30); whether a behavior change of the entry or hook needs a new version for installed plugins to pick it up is settled when such a change is proposed. A new release repeats the archived P5 process (dry run, real run, S11 on the new bytes, the relevant S13 subset, S14, publication), each step behind its own owner gate.
- The S7 contract forbids `${` in `.mcp.json` (`tests/plugins.rs`), so an environment-expanded absolute path is excluded unless that contract changes.
- Archived records and the original S13 failure records stay as they are; unrun items stay NOT_RUN or BLOCKED.
- Raw S13 evidence (`.local/p5-distribution/s13`, `s14`) and the S13 runbook and step scripts are kept until this change ends (owner decision).

## Decisions

Owner decisions of 2026-12-20 (UI):

- Items 1 to 3 (follow-ups ②, ③, ④ of the S13 ledger) form one next-version intent after publication; the tether wording and the Problem 5 gaps join it (handoff scope approved for this intent).
- The runbook's U1 to U12 table stays unverified as recorded; this intent lists it as open limitations and does not take those checks.
- The tether README recovery step was already replaced in PR #30; the developer spec and fixture wording was deferred to this change.

Owner decisions of 2026-12-20 on the draft's open questions (UI):

- Documentation first, byte changes deferred: README and spec changes land first. Item 1 starts with the primary-source threat-model review and records its conclusion; a release is asked for separately only if the review finds a repository-controlled PATH change without a code-running trust step. The installer and hook comment fix joins the next release that changes code. No product change targets the Codex daemon or the plugin scope (items 2 and 3 are documentation).
- Fixtures: the owner-run fixtures keep invoking `tether`; their header states that it is the owner's supervisor and how to substitute another. Their run behavior does not change. Specs describe the supervisor generically.

## Open questions

None for the draft. Design approval, implementation, any release and every Git publication step remain separate decisions.

## Acceptance criteria

1. The item 1 review cites current primary sources for both Hosts and records its conclusion in the contract. The entry stays unchanged in this change; a change to it happens only in a separately approved release, with `tests/plugins.rs` checking the new text.
2. Both READMEs state, consistently with each other, the hook, the recovery text and the S13 evidence: that a Gateway can outlive a Codex session and defers updates while it lives; how to check for a live Gateway; that the session's PATH and shell variables do not reach a Codex plugin server, so `{"env":"NAME"}` needs a literal value there; that per-repository scope under Codex follows the observed working directory; and that a user-scope Claude Code install exposes codemode to every session, with the narrower scope shown.
3. No tracked spec names `tether` as a required tool; `git grep tether -- docs/specs` shows only generic wording or explicitly owner-specific notes; the three fixture headers name `tether` as the owner's supervisor and say how to substitute another, with no change to their run behavior.
4. Every Problem 5 item has a recorded disposition.
5. If a new release is chosen, each P5 step's result is recorded in ignored evidence and unrun steps are NOT_RUN or BLOCKED; no PASS without a run.
6. After Rust or Cargo changes, the AGENTS.md checks of both workspaces exit 0.

## Scope, exclusions, dependencies and permissions

In: the documentation files and the fixture headers named under Affected users and systems. Deferred: `.mcp.json`, `ensure.ps1` and `install.ps1` byte changes (to a separately approved release). Out: U1 to U12, a Codex daemon workaround in the product, marketplace listing outside this repository (only after the performance and effect proof of intent C), and any Native run outside an approved release gate. Depends on v0.1.1 (published) and the S13 ledger in ignored `artifacts/p5-distribution/verification.md`. Needs owner authority for: design approval, implementation, every release step, Host smoke runs, commit, push, PR and merge.

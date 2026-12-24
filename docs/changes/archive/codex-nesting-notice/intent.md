# Intent: Tell Codex users that run_code runs inside exec by default
Status: draft

## Problem

Codex (codex-cli 0.180.0) turns on its own code mode by default: its model catalog gives its models `tool_mode` `code_mode_only`, which wins over the feature flags `code_mode`, `code_mode_only` and `code_mode_host` (tested; openai/codex issues 63611 and 68897 report the same). The model then calls `run_code` from inside Codex's `exec`, the nesting that [gateway §1](../../../specs/gateway.md#1-execution-modes) excludes from G claims, and Codex runs the code around it in its own code-mode host process, outside the Worker. The README does not say this. `doctor --host codex` reports `nested_code_mode` `false`: doctor reads only the Claude Code variable `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` in its own environment and nothing of Codex, so for default Codex that `false` is a false negative.

## Outcome

- README.md and README.ko.md say what happens, what it means, how to have `run_code` called directly and what that costs ([spec](spec.md) S2).
- `doctor --host codex` reports `nested_code_mode` as `"UNVERIFIED"` (spec S1).
- gateway §1, §10.10 and §11.11 say the same (spec S3).

## Affected users and systems

Codex users of mode G; the `codemode-gateway doctor` object with `--host codex`; README.md and README.ko.md; [gateway §1](../../../specs/gateway.md#1-execution-modes), [§10.10](../../../specs/gateway.md#1010-doctor) and [§11.11](../../../specs/gateway.md#1111-records-doctor-and-the-nesting-diagnosis); `tests/doctor.rs` and `tests/install.rs` of the Gateway.

## Constraints

- The product's behaviour does not change: `serve`, the start warning, records, vectors, mode H and the plugin stay, and the product changes no Host setting.
- doctor reads no Codex configuration ([gateway §10.10](../../../specs/gateway.md#1010-doctor) lists what it reads).
- No claim for the nested form and no performance claim.
- Development checks use no model turn and no owner Codex home or configuration.

## Decisions

Owner, 2026-12-24 (UI): v0.4.1 says this in README.md, README.ko.md and doctor, with no change of behaviour; the doctor proposal (`"UNVERIFIED"` with `--host codex`) and the shorter README text are approved, the Korean text to the letter; this change and server-instructions go into one PR and one release, v0.4.1.

## Open questions

None.

## Acceptance criteria

1. `doctor --host codex` gives `"nested_code_mode": "UNVERIFIED"` with valid settings, with invalid settings and with the variable `1`; `hint` is unchanged.
2. `doctor` without `--host` and `doctor --host claude-code` keep the current rule, and its `true` path stays tested.
3. README.md and README.ko.md carry the spec S2 texts byte for byte, and their code lines equal the tested lines.
4. gateway.md carries the spec S3 texts.
5. Nothing else changes: the three root and the three Gateway commands of AGENTS.md pass.

## Scope, exclusions, dependencies and permissions

In: one doctor member, its tests, the two README items, three gateway passages. Out: `serve`, records, vectors, modes H and X (`direct_only_tool_namespaces`), the plugin, any Host setting, any check or edit of the user's Codex configuration by the product, the release steps. Needs the owner's design approval; it is built after the build of [server-instructions](../server-instructions/intent.md), in the same worktree.

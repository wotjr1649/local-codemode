# local-codemode

[English](README.md) | [한국어](README.ko.md)

A local Code Mode Gateway developed in Rust. In Claude Code and Codex it explores existing MCP tools, combines them with restricted JS code the model writes, and returns only the needed results. Generated code runs only in a fresh Worker for each run; on Windows it is isolated with MXC Native PSEC and runs only on a combination that passed gate verification.

## Current status

- Closed changes: native-gate (Windows Native gate), run-code-slice (P0 `run-code`), run-code-fixes (defect fixes and gate row recollection), maint-2026-12 (dependency updates and regate automation).
- What exists: a 4-crate layout on Rust 1.100.1 (protocol, sandbox, worker, cli), pure IPC v1, an rquickjs-based Worker JS runtime and `tools.call`, Mock Broker authorization, gate acceptance table row matching, doctor and conformance.
- In progress: the first M2 change (m2-synthetic-gateway), a stdio MCP Gateway `codemode-gateway.exe` in its own Cargo workspace with a fixed synthetic MCP server, mode G discovery tools and mode H Broker-direct tools. `run_code` is listed in G but unavailable until the second M2 change, which adds the relay and the regate.
- What does not exist: real MCP servers or a real Broker connection, and the Gateway `run_code` relay. The only tools that can run are synthetic: the Mock Broker tools and the synthetic server of the first M2 change.
- Gate acceptance table rows live in a git-excluded location on each PC, and without a matching row execution is refused (fail-closed). Checks and limits follow the local evidence record of each change (git-excluded `artifacts/<id>/verification.md`).

## Direction

[product](docs/specs/product.md) owns goals, non-goals, stages, deferral conditions and development operations. The current stage is the synthetic MCP Gateway (M2), delivered in two changes: the first is the Gateway and synthetic server, the second the `run_code` relay.

## Troubleshooting

- Claude Code in mode G: the Gateway refuses to start when Claude Code passes `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` to it (otherwise it proceeds; only `0` is reported as a match). A settings `env` value replaces the shell value, and a project `.claude/settings.local.json` value does not reach the Gateway for this variable. Start the session with `--settings <file>` holding `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`. Details: [gateway §1](docs/specs/gateway.md#1-execution-modes).

## Development documents

| Document | Role |
|---|---|
| [product](docs/specs/product.md) | Goals, non-goals, stages, MCP version principles, deferral conditions, value measurement, development operations |
| [workspace](docs/specs/workspace.md) | Rust packages, build, Git, Host instruction wiring |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v1, run state, P0 limits, error contract |
| [native-gate](docs/specs/native-gate.md) | Windows Native gate: support conditions, gate acceptance table rows, Host demotion, Worker isolation, residual risks |
| [conformance](docs/specs/conformance.md) | Native conformance cases, commands (C-nn), verdicts, N-08 observer, regression rules |
| [run-code](docs/specs/run-code.md) | `run-code` execution path, Worker JS surface, Mock Broker authorization, Host relay, fixed fixture expectations, known limitations |
| [gateway](docs/specs/gateway.md) | Gateway and Broker design inputs (no authority to run; §10 is the binding contract of the M2 first change): execution modes G/H/X, authorization, budgets, staged MCP capabilities, gates N-10–N-12, Host support table |
| [regate](docs/specs/regate.md) | Regate procedure, `scripts/regate.ps1` steps, row draft rules, drive-change test |
| [decisions](docs/specs/decisions.md) | User design decisions D-1–D-13 |

The current change is the `docs/changes/<id>/` folder the request or branch names. A finished change moves to `docs/changes/archive/<id>/` and only its intent, spec and plan remain as history; the closing summary is in Git history.

Common working instructions follow [AGENTS.md](AGENTS.md). Without VMs, start with the reviewed fixed synthetic checks on the current PC, and do not move to a later stage while a mandatory Native gate is unproven. Document cleanup does not automatically permit product code, execution, OS changes, real MCP, distribution or commit/push.

## Pre-commit check

The repository is public. Once per clone, create `.git/hooks/pre-commit` with the following content to run the privacy check before each commit.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```

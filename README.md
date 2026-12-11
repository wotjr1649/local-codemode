# local-codemode

[English](README.md) | [한국어](README.ko.md)

A local Code Mode Gateway developed in Rust. In Claude Code and Codex it explores existing MCP tools, combines them with restricted JS code the model writes, and returns only the needed results. Generated code runs only in a fresh Worker for each run; on Windows it is isolated with MXC Native PSEC and runs only on a combination that passed gate verification.

## Current status

- Closed changes: native-gate (Windows Native gate), run-code-slice (P0 `run-code`), run-code-fixes (defect fixes and gate row recollection), maint-2026-12 (dependency updates and regate automation), m2-synthetic-gateway (the first M2 change: the stdio MCP Gateway `codemode-gateway.exe` in its own Cargo workspace, a fixed synthetic MCP server, mode G discovery tools and mode H Broker-direct tools).
- In progress: the second M2 change (m2-run-code). In mode G, `run_code` starts `codemode.exe relay` once per call; the core runs the code in a fresh gate-verified Worker, and the Worker reaches the allowed synthetic tools through the Gateway's Broker decision. It adds internal IPC version 2, in-code discovery (`tools.search`, `tools.describe`), TS declarations in `get_tool_definition` results and explicit content blocks (`tools.result`). The new core and Worker images need the full regate (its approved conformance runs come before the row) and a new gate row before any production Native G run.
- What exists: a 4-crate core on Rust 1.100.1 (protocol, sandbox, worker, cli), an rquickjs-based Worker JS runtime, Mock Broker authorization for `codemode run-code`, gate acceptance table row matching, doctor and conformance, and the Gateway workspace.
- What does not exist: real MCP servers, authentication or a real Broker connection. The only tools that can run are synthetic: the Mock Broker tools and the synthetic server's tools.
- Gate acceptance table rows live in a git-excluded location on each PC, and without a matching row execution is refused (fail-closed). Checks and limits follow the local evidence record of each change (git-excluded `artifacts/<id>/verification.md`).

## What `run_code` runs

- Only reviewed fixed fixtures: the core compares the SHA-256 of the received code with a compiled list (`g-echo`, `g-blocks`, `g-deny`, `g-errors`, `g-discover`, `g-slow` and `throw`) and refuses any other text with `InvalidRequest` before a Worker exists. It is not a general code runner; widening the scope needs an owner decision and a regate.
- Without a gate row that matches this PC and the current images, a listed fixture is refused with `MissingCapability` at stage `Probed`, and no Worker is created.
- A run holds the Gateway's single active slot for up to about 26 seconds (preparation, execution, reaping and inspection). Other tool calls from the Host wait in the queue and get `Busy` when they cannot start within 5 seconds.
- No token, round-trip or latency gain is claimed: with fixed fixtures only, nothing about model-written code is measured.

## Run lock and owner recovery

The relay core writes a run lock `.local/runs/cleanup-uncertain.relay-<RUN_ID>` before it creates a Worker and deletes it only after cleanup is verified. If the run does not end that way (for example when a Host ends the Gateway's process tree during a run, which Hosts can do when they shut down, or when the core is killed), the lock stays and every later `run_code` and `codemode run-code` on that root is refused with `CleanupFailed` until the owner recovers it:

1. Quiesce the root: end the Host sessions whose Gateway serves it, start no `codemode` command there, and check `jobrun --list` and the process list for that root's `codemode` and `codemode-gateway` processes.
2. Run `codemode doctor --json`. It reports each run lock as `live` (its owner process still exists), `ended` (it does not, and the lookup succeeded) or `unproven` (anything else), and never deletes.
3. Take a `residue-snapshot.ps1` observation and compare it with the last snapshot before the run when one exists; a read failure counts as unproven, not clean.
4. Delete only that `cleanup-uncertain.relay-<RUN_ID>` file, and only when step 2 says `ended` and step 3 shows no residue. A `live`, `unproven` or unidentified lock stays; age, a failed request or a missing Worker never justifies deletion. Other `cleanup-uncertain*` locks keep their own rules.

Details: [gateway §11.10](docs/specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock) and [native-gate §9](docs/specs/native-gate.md#9-implementation-and-preservation).

## Direction

[product](docs/specs/product.md) owns goals, non-goals, stages, deferral conditions and development operations. The current stage is the synthetic MCP Gateway (M2), delivered in two changes: the first (closed) is the Gateway and synthetic server, the second (in progress) the `run_code` relay.

## Troubleshooting

- Claude Code in mode G: the Gateway refuses to start when Claude Code passes `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` to it (otherwise it proceeds; only `0` is reported as a match). A settings `env` value replaces the shell value, and a project `.claude/settings.local.json` value does not reach the Gateway for this variable. Start the session with `--settings <file>` holding `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`. Details: [gateway §1](docs/specs/gateway.md#1-execution-modes).

## Development documents

| Document | Role |
|---|---|
| [product](docs/specs/product.md) | Goals, non-goals, stages, MCP version principles, deferral conditions, value measurement, development operations |
| [workspace](docs/specs/workspace.md) | Rust packages, build, Git, Host instruction wiring |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v2, run state, P0 limits, error contract |
| [native-gate](docs/specs/native-gate.md) | Windows Native gate: support conditions, gate acceptance table rows, Host demotion, Worker isolation, residual risks |
| [conformance](docs/specs/conformance.md) | Native conformance cases, commands (C-nn), verdicts, N-08 observer, regression rules |
| [run-code](docs/specs/run-code.md) | `run-code` and `relay` execution paths, Worker JS surface, Mock Broker authorization, Host relay, fixed and relay fixture expectations, known limitations |
| [gateway](docs/specs/gateway.md) | Gateway and Broker design inputs (no authority to run; §10 and §11 are the binding contracts of the two M2 changes, §11 the `run_code` relay): execution modes G/H/X, authorization, budgets, staged MCP capabilities, gates N-10–N-12, Host support table |
| [regate](docs/specs/regate.md) | Regate procedure, `scripts/regate.ps1` steps, row draft rules, drive-change test |
| [decisions](docs/specs/decisions.md) | User design decisions D-1–D-14 |

The current change is the `docs/changes/<id>/` folder the request or branch names. A finished change moves to `docs/changes/archive/<id>/` and only its intent, spec and plan remain as history; the closing summary is in Git history.

Common working instructions follow [AGENTS.md](AGENTS.md). Without VMs, start with the reviewed fixed synthetic checks on the current PC, and do not move to a later stage while a mandatory Native gate is unproven. Document cleanup does not automatically permit product code, execution, OS changes, real MCP, distribution or commit/push.

## Pre-commit check

The repository is public. Once per clone, create `.git/hooks/pre-commit` with the following content to run the privacy check before each commit.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```

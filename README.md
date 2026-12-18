# local-codemode

[English](README.md) | [한국어](README.ko.md)

A local Code Mode Gateway developed in Rust. In Claude Code and Codex it explores existing MCP tools, combines them with restricted JS code the model writes, and returns only the needed results. Generated code runs only in a fresh Worker for each run; on Windows it is isolated with MXC Native PSEC and refuses to run when a required capability or a per-run observation cannot be verified.

## Current status

- Closed changes: native-gate (Windows Native gate), run-code-slice (P0 `run-code`), run-code-fixes (defect fixes and gate row recollection), maint-2026-12 (dependency updates and regate automation), m2-synthetic-gateway (the first M2 change: the stdio MCP Gateway `codemode-gateway.exe` in its own Cargo workspace, a fixed synthetic MCP server, mode G discovery tools and mode H Broker-direct tools), m2-run-code (the second M2 change: in mode G, `run_code` relays only the reviewed fixed fixtures through `codemode.exe relay` into a fresh gate-verified Worker, which reaches the allowed synthetic tools through the Gateway's Broker decision; internal IPC version 2, in-code discovery (`tools.search`, `tools.describe`), TS declarations in `get_tool_definition` results and explicit content blocks (`tools.result`)), m2-followups (M2 follow-ups: run-ID check, relay result validation, pre-Worker run-lock release, explicit child handle list and supervised regate and fixture commands), m2-resource-checks (resource use and evidence quality), m3-authorization (the M3 server registration and authorization change: an explicit settings version 2 with exact synthetic grants, a settings-origin proof for both versions (since removed by the installed-start redesign), a separate local grant for the fixed `run_code` entry and synthetic evidence rows for N-10; it authorizes nothing real) and its six test-only evidence amendments m3-pressure-observation, m3-pipe-closure, m3-b4-order, m3-closed-order, m3-p6-teardown and m3-peer-death; gateway-run-loop (Gateway run loop maintenance: the preparation-deadline live-lock fix, stop and panic counts, and the B-4 holds marked as ignored tests); m4-learn-readonly (the first M4 change: the fixed read-only Microsoft Learn connection, proved against an in-memory fake only); m4-learn-hardening (stricter Learn reply parsing, a stronger TLS configuration test and the held-flush test fix); m4-learn-first-contact (the Learn live driver and the tools/list vector fix; its one authorized run was refused at start before any request); m4-learn-live-root (the live driver root moved to the private fixture directory with a zero-network start check; its one authorized metadata-only contact passed); p1-installed-start (D-17 P1: the Gateway starts from an install directory with settings version 3 and no account proofs); p2-core-install (D-17 P2: the core and sandbox on the install layout, the gate table removed, the deny list computed per run, liveness-based run locks and conformance verdicts from MXC's documented semantics); and p3-generated-code (D-17 P3: `run_code` runs model-generated code in the Worker, the fixture list and the `run-fixed` grant removed, and the failure cause shown to the model).
- What exists: a 4-crate core on Rust 1.100.1 (protocol, sandbox, worker, cli), an rquickjs-based Worker JS runtime, Mock Broker authorization for `codemode run-code`, run-time capability acceptance, doctor and conformance, and the Gateway workspace.
- What does not exist: use of a real MCP server beyond one metadata-only contact, authentication or a real Broker connection. The Gateway now contains a client for one fixed read-only origin (Microsoft Learn: `server/discover`, `tools/list` and four exact calls), reachable only in H mode through the trusted settings file with a v2 `learn` entry. It is tested against an in-memory fake; one owner-authorized contact through the isolated live driver (one `server/discover` and the `tools/list` of the same request, no search or fetch) passed. Any other live use needs a separate owner authority. The only tools that have run are synthetic: the Mock Broker tools and the synthetic server's tools.
- Capabilities that cannot be observed on every run are credited from the full conformance run on the release bytes, not from a stored per-PC record, and a run is refused (fail-closed) when a per-run observation fails. Checks and limits follow the local evidence record of each change (git-excluded `artifacts/<id>/verification.md`).

## What `run_code` runs

- Any code in the restricted Worker: the core validates the frame, the `announced` pairs and the size caps, then runs the code in a fresh Worker with no file, network or process access, a 5 s limit, 32 tool calls and a 1 MiB result. Generated code runs on this PC only in an owner-authorized Host smoke or use.
- If a required capability is missing, the run is refused with `MissingCapability` at stage `Probed`, and no Worker is created.
- A run holds the Gateway's single active slot for up to about 26 seconds (preparation, execution, reaping and inspection). Other tool calls from the Host wait in the queue and get `Busy` when they cannot start within 5 seconds.
- No token, round-trip or latency gain is claimed: nothing about model-written code is measured yet.

## Operator requirements and current limits

- The Gateway is a stdio server started by a Host application from its install directory. It reads one settings file, `settings.json`, from its state root and cannot be pointed at another file. The state root is computed from the running executable's own path alone: the parent of the install directory when that directory is named `bin` (any letter case), otherwise the install directory itself. A missing file means the built-in defaults (settings version 3: mode G, records on); an unreadable, oversized or invalid file refuses to start with one stderr line `codemode-gateway: settings invalid: <reason>` that never prints a value from the file. The Gateway makes no ownership, permission or link check of the file or its directories (other local accounts are outside the threat model), and it never retries or falls back. The Gateway starts from an install directory with no repository around it. The core and the Worker run from the same directory: with `codemode-gateway.exe`, `codemode.exe` and `codemode-worker.exe` side by side in one `bin` directory, the core reaches the same state root, which holds its run directories and locks (`runs`), the conformance directories (`bits`, `proofs`) and the developer registration (`mock-broker.json`). If that root equals or lies inside a path the Worker may read (an install outside a `bin` directory), a run is refused before anything is created.
- The operator fixes the launch (the Gateway executable, one `--host` value or, for settings versions 1 and 2, one `--profile` name, and both stdio endpoints) in user-controlled Host settings. A `--host` value, a profile name and a client hint do not authenticate a caller, and a party that controls the launch as the same user can choose any configured entry. A project-controlled launch is not a supported deployment.
- Settings version 3 is the default form (`mode`, per-Host `hosts.<host>.mode` and `record`, all optional) with no downstream server. Settings version 1 keeps the fixed synthetic catalog. Versions 1 and 2 are legacy forms that need `--profile` and are selected explicitly in the file; version 2 inherits nothing from version 1, never falls back to it, and allows only exact synthetic operations (`echo` with one of two fixed messages, `slow` with no arguments and the fixed `run_code` entry). A version 2 file may instead register the one fixed Learn server, with four exact grants that are invalid only in G profile lists; the origin is compiled in and never named by settings. The settings and the selected profile are read once at start; changing them needs a new process.
- Limits: one active request at a time; a list change on a version 2 connection blocks that connection for the rest of the process; no MCP server other than the one compiled Learn origin (uncontacted until a separate owner authority), and no account, credential, URL or arbitrary code, is accepted; the unproved N-10 rows and the Native sustained-use hold remain in force. Refusals print one fixed line without machine-specific paths or settings content.

## Run lock and owner recovery

Before attempting to create a Worker, the relay core writes `<state root>\runs\cleanup-uncertain.relay-<RUN_ID>`. Only the core that wrote the lock removes it automatically, after verified cleanup or when the Sandbox proves that the backend was never called; a later core also removes at its start a lock whose owner process has ended when the run directory is gone. A Host shutdown, an interrupted core or a failed deletion can leave a lock even if no Worker started. A lock whose owner process still runs does not block. A lock whose owner has ended blocks later `run_code` and `codemode run-code` requests on that root with `CleanupFailed` while its run directory remains, and a lock whose owner is unproven blocks them too. Other `cleanup-uncertain*` locks keep blocking until the owner clears them. Only the owner may recover a leftover lock.

1. End the Host sessions whose Gateway serves this root. Start no `codemode` command there. Run `tether --list .` from the root and check the process list for `codemode` and `codemode-gateway` processes belonging to it.
2. Run `codemode doctor --json`. It reports `live` if the owner process still exists, `ended` if a successful lookup confirms it has exited, and `unproven` otherwise. A run ID other than exactly 32 lowercase hexadecimal digits always yields `unproven`. The command never deletes a lock.
3. Take a `residue-snapshot.ps1` observation and compare it with the last snapshot before the run when one exists; a read failure counts as unproven, not clean.
4. Delete only that `cleanup-uncertain.relay-<RUN_ID>` file, and only when step 2 says `ended` and step 3 shows no residue. A `live`, `unproven` or unidentified lock stays; age, a failed request or a missing Worker never justifies deletion. Other `cleanup-uncertain*` locks keep their own rules.

Details: [gateway §11.10](docs/specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock) and [native-gate §9](docs/specs/native-gate.md#9-implementation-and-preservation).

## Direction

[product](docs/specs/product.md) owns goals, non-goals, stages, deferral conditions and development operations. The current stage is the synthetic MCP Gateway: M2 was delivered in two changes, the first (closed) the Gateway and synthetic server, the second (closed) the `run_code` relay, and M3 (server registration and authorization, still synthetic) was delivered in one change plus six test-only amendments (closed), and the first M4 change (the fixed read-only Microsoft Learn connection, proved against an in-memory fake only) was delivered in one change (closed).

## Troubleshooting

- Claude Code in mode G: with a `--profile` start the Gateway refuses to start when Claude Code passes `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` to it, and with a `--host` start (settings version 3) it writes one warning line to stderr and proceeds (otherwise it proceeds; only `0` is reported as a match). A settings `env` value replaces the shell value, and a project `.claude/settings.local.json` value does not reach the Gateway for this variable. Start the session with `--settings <file>` holding `{"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "0"}}`. Details: [gateway §1](docs/specs/gateway.md#1-execution-modes).

## Development documents

| Document | Role |
|---|---|
| [product](docs/specs/product.md) | Goals, non-goals, stages, MCP version principles, deferral conditions, value measurement, development operations |
| [workspace](docs/specs/workspace.md) | Rust packages, build, Git, Host instruction wiring |
| [ipc-protocol](docs/specs/ipc-protocol.md) | IPC v2, run state, P0 limits, error contract |
| [native-gate](docs/specs/native-gate.md) | Windows Native gate: support conditions, run-time capability acceptance, Host demotion, Worker isolation, state root and locks, residual risks |
| [conformance](docs/specs/conformance.md) | Native conformance cases, commands (C-nn), verdicts, N-08 observer, regression rules, synthetic N-10 evidence rows, Learn matrix (§9) |
| [run-code](docs/specs/run-code.md) | `run-code` and `relay` execution paths, Worker JS surface, Mock Broker authorization, Host relay, fixed and relay fixture expectations, known limitations |
| [gateway](docs/specs/gateway.md) | Gateway and Broker design inputs (no authority to run; §10 and §11 are the binding contracts of the two M2 changes, §11 the `run_code` relay, §12 the synthetic exact-authorization contract of M3, and §13 the first M4 change, the fixed read-only Learn connection): execution modes G/H/X, authorization, budgets, staged MCP capabilities, gates N-10–N-12, Host support table |
| [decisions](docs/specs/decisions.md) | User design decisions D-1–D-16 |

The current change is the `docs/changes/<id>/` folder the request or branch names. A finished change moves to `docs/changes/archive/<id>/` and only its intent, spec and plan remain as history; the closing summary is in Git history.

Common working instructions follow [AGENTS.md](AGENTS.md). Without VMs, start with the reviewed fixed synthetic checks on the current PC, and do not move to a later stage while a mandatory Native gate is unproven. Document cleanup does not automatically permit product code, execution, OS changes, real MCP, distribution or commit/push.

## Pre-commit check

The repository is public. Once per clone, create `.git/hooks/pre-commit` with the following content to run the privacy check before each commit.

```sh
#!/bin/sh
exec pwsh -NoProfile -File scripts/privacy-check.ps1
```

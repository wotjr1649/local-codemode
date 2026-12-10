# Intent: M2 synthetic Gateway, first change (Gateway, synthetic server and H path)

Status: approved 2026-12-11 by owner (chat); sha256 4f39de2355aa6f04c39fad5169b5fe0f19f93bb8c2b0c3d909a92ceb6783cdef

## Problem

local-codemode has a gated core (`codemode.exe`, the fresh Native Worker, the Mock Broker inside cli) but no MCP
surface. No Host app can reach it as an MCP server, so none of the comparisons in [product §6](../../specs/product.md#6-value-measurement)
can start, and the Gateway and Broker rules in [gateway](../../specs/gateway.md) are design input only. Product §3 puts
the M2 synthetic Gateway next, after the maintenance stage that PR #4 finished. The owner split M2 into two changes;
this is the first.

## Outcome

A separate executable `codemode-gateway.exe` (library crate `codemode-gateway`, [D-11](../../specs/decisions.md#d-11))
runs as a local stdio MCP server for Claude Code and Codex. Through it a Host can, using only a fixed synthetic MCP
server registered in trusted user settings:

- in mode G, call `search_tools` and `get_tool_definition`; `run_code` is listed but returns an explicit
  "not available in this build" error without creating a Worker (proposed; change 2 implements it);
- in mode H, call each Broker-authorized synthetic tool as its own MCP tool, with no Worker.

Every path goes through one Broker decision function and the admission, budget and deadline rules of
[gateway §2–§4](../../specs/gateway.md#2-server-registration-and-authorization). Results keep their content blocks,
errors and effect state. The Gateway negotiates the latest verified MCP revision and an approved subset of the previous
generation, proven by contract tests for both. A synthetic-only smoke with both Hosts records what each Host negotiated
and which mode hints it showed. `codemode.exe` and `codemode-worker.exe` are byte-identical to the build from main,
so no regate is needed.

Change 2 (not this change): the `run_code` relay contract between the two executables, the raised internal IPC
version, Worker-side result conversion, the regate and the G `run_code` Host smoke.

## Affected users and systems

- New: `crates/codemode-gateway` (library and executable) in its own Cargo workspace and lockfile; a fixed synthetic
  MCP server of our own; Gateway tests and golden vectors.
- Root `Cargo.toml`: excludes the Gateway workspace. Core crates (protocol, sandbox, worker, cli) do not change.
- Contracts: a new or revised spec for the Gateway (restating gateway §1–§5, §7 and §9 for this change), product,
  decisions, workspace (second workspace, trust review of rmcp), AGENTS.md and both READMEs where their status text
  changes.
- The owner's Host apps: a session-scoped MCP registration for the smoke. The product itself writes no Host settings.
- Dependencies: rmcp `=3.13.0` ([D-10](../../specs/decisions.md#d-10)) and what it pulls in, after trust review.

## Constraints

- [AGENTS.md](../../../AGENTS.md) Boundaries hold. No real MCP server, account, credential or authentication; synthetic
  tools only, and they also pass fixed local registration and allowlist authorization (product §3).
- Annotations, descriptions, project files, launch arguments, environment variables and tool output grant no
  permission and cannot set the mode. The mode comes only from a trusted user-level profile; hints are checked against
  it ([gateway §1](../../specs/gateway.md#1-execution-modes)).
- G and H tool sets are never exposed together; the mode does not change during a session.
- No cross-request search or definition cache; no Promise parallel calls; no Worker reuse (product §2, §5).
- New dependency code is not built or run before the owner approves its trust review ([E-01](../../specs/native-gate.md#e-01)).
- The Gateway does not depend on sandbox or MXC, and protocol and Worker gain no MCP dependency.
- No Native, regate or Worker runs. A Release build is allowed only to compare image hashes with main; the hash values
  stay in ignored local evidence.
- Public repository: no machine data, Host settings contents or timings in tracked files, commits or PR text.

## Decisions

Owner decisions of 2026-12-11 (chat UI), each with its reason:

1. M2 is two changes. This one has no core or Worker image change and needs no regate; it keeps audits smaller and
   lets the Gateway merge first. Change 2 carries `run_code`, the relay, the IPC version and the regate.
2. The Gateway has its own Cargo resolution (separate workspace and lockfile). Reason: Gateway-only updates must not
   change the gated images (product §7). A test shows the images are unchanged.
3. Mode profiles are per Host: named profiles in a user-level settings file, each with a mode (G or H) and an
   expected Host; each Host launches the Gateway with its own profile name. A clientInfo Host that differs from the
   profile's is refused for that request (gateway §1).
4. The product output cap stays 1 MiB. Host output limits (for example Claude Code `MAX_MCP_OUTPUT_TOKENS`) are observed
   in the smoke and handled only as doctor and README guidance; successful results are never silently truncated.

Proposed defaults (the spec settles them; the owner may change them at approval):

- P1. In G, `run_code` is listed and returns an explicit unavailable error with no Worker until change 2.
- P2. The previous-generation subset is MCP 2025-11-25 only, besides 2026-07-28.
- P3. The synthetic server is a separate own executable started over stdio from a fixed registered path, so the Broker
  client path is the one M3/M4 will use.
- P4. H exposes only tools (no `search_tools`/`get_tool_definition` in H, gateway §1); tools/list generation in H
  goes through admission and budgets, and no listChanged is sent for the mode.
- P5. doctor work in this change: the mode hint check result and the profile check. Duplicate Host registration
  detection (gateway §7 11) moves to change 2 unless the spec finds it small.

## Open questions

None for the intent. The spec restates gateway §7 items 1–12 and the proposed defaults above, and asks the owner
any that remain open.

## Acceptance criteria

- [ ] AC-1 Trust review: an rmcp `=3.13.0` review (features, transitive crates, build scripts, proc macros, advisories)
  is recorded in ignored evidence and approved by the owner before the first build with it.
- [ ] AC-2 Image isolation: Release `codemode.exe` and `codemode-worker.exe` built from this branch have the same
  SHA-256 as those built from the base commit; `git diff` against the base shows no change under the four core crates.
- [ ] AC-3 Mode and profile: tests show G lists exactly `search_tools`, `get_tool_definition` and `run_code`; H lists
  only authorized synthetic tools; a definite hint contradiction refuses start; a missing hint is `UNVERIFIED`; a
  clientInfo mismatch refuses that request; project files and environment cannot set the mode.
- [ ] AC-4 Authorization: tests show search, definition lookup and H calls all use the one Broker decision function;
  an unregistered server or tool, or a call outside the allowlist, is refused and makes 0 downstream calls.
- [ ] AC-5 Budgets: tests show admission (1 active, 32 waiting, 5 s wait), per-request input/output/receive/32-call
  caps and deadlines end with explicit errors, never truncated success.
- [ ] AC-6 Preservation and generations: golden-vector and contract tests for 2026-07-28 and the approved
  previous-generation subset pass; content block types, order, `isError` versus JSON-RPC errors and effect state are
  preserved; an unsupported version or type is refused or marked explicitly.
- [ ] AC-7 G `run_code`: in this change it returns the explicit unavailable error and creates no Worker or child
  process (P1, or as the spec decides).
- [ ] AC-8 Host smoke: with synthetic tools only, both Hosts connect in G and H; the negotiated generation, clientInfo
  and visible hints are recorded in ignored evidence; nothing is claimed for unobserved combinations.
- [ ] AC-9 Checks: the AGENTS.md commands exit 0 for the core workspace, the matching fmt/clippy/test commands exit 0
  for the Gateway workspace, and the pre-commit privacy hook passes on every commit.

## Scope, exclusions, dependencies and permissions

- In scope: everything under Outcome and the contract updates it needs.
- Out of scope: `run_code` execution, the relay contract, any IPC or Worker change, regate (change 2); real MCP servers,
  authentication and credentials (M3, M4); resources and prompts beyond explicit non-support; X mode; caches;
  load studies.
- Depends on: rmcp `=3.13.0` being available and passing trust review; if it fails, the spec goes back to the owner.
- Needs the owner's authority: approval of this intent, the spec and plan; the trust review result; the session-scoped
  Host registrations for the smoke; commit, push and PR.

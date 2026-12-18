# Intent: M3 server registration and authorization
Status: draft

## Problem

The current [synthetic Gateway](../../specs/gateway.md#10-m2-first-change-synthetic-gateway-contract) permits
one fixed server and a list of tools. Its Broker receives a Host and a mode but the allow decision uses only
server and tool names. That was the intended M2 boundary. It cannot express separate limits for two profiles,
two arguments of the same tool or two accounts. A list seen earlier cannot settle what may be sent later.

M3 must establish the [N-10 contract](../../specs/gateway.md#n-10) with synthetic evidence before any real
connection is considered. Repeated Native work also has outstanding kernel memory and lifecycle limits.
A Broker decision cannot repair the platform or replace Native evidence.

## Outcome

A future Gateway can select a strict v2 registration from trusted local settings and apply the same permission
intersection at every boundary, from registration and process start to discovery, a tool call and cancellation.
The synthetic checks demonstrate which operations reach a recipient and how often. The operator can see
what remains unproved. Existing v1 users keep the same fixed synthetic catalog and wire contract. The proposed
origin check precedes version selection. It can refuse an installation of either version if the Gateway
cannot establish who controls the settings.

## Affected users and systems

Operators of the local stdio Gateway, Claude Code and Codex users of G and H, and reviewers of the separate
Gateway workspace. The relevant inputs are trusted local profiles, the compiled synthetic catalog, original
JSON, requests on the existing relay and bounded synthetic observations. No real account or target is needed.

## Constraints

- Follow [AGENTS.md](../../../AGENTS.md), [product stages](../../specs/product.md#3-stages),
  [D-11](../../specs/decisions.md#d-11), [D-13](../../specs/decisions.md#d-13) and
  [D-14](../../specs/decisions.md#d-14). Keep the Gateway separate. Preserve all existing gates, limits,
  privacy rules, stop conditions, fixed Worker fixtures and independent core checks.
- No real MCP, credentials, account lookup, HTTP, arbitrary server launch, file target or permission changes.
  No additional Native start, broad load, generated payload, Host change, diagnostic transmission or publication.
- Mode stays fixed. G and H stay disjoint. Client metadata, app versions, script approval, a discovered tool,
  earlier output and a list sent by the Gateway never authorize a later call.

## Decisions

- The owner chose a design and review only, with separate future implementation authority. Keep the tested
  M2 candidate and the installed gate evidence unchanged.
- The owner chose v1 compatibility only for its existing fixed synthetic catalog. Select v2 explicitly, with
  no inherited grants, implicit upgrade, format retry or downgrade on failure.
- The proposal requires a common settings proof before choosing either version. The operator controls
  the launch profile and stdio endpoints. A profile cannot authenticate a caller who controls the launch.
  The v2 proposal adds a small compiled set of exact synthetic operations and an independent permission
  for a fixed G run. Bind decisions to a session and recheck at each actual start and write. Use deterministic
  tests for account, audience and target identity without credentials or a real target. Any real server
  and policy would require a later proposal.

## Open questions

None for this design. An implementation decision and any future M4 account and tool choices are separate.

## Acceptance criteria

These are future Build and Test obligations. Review of this document does not satisfy them.

- AC-1. Startup and doctor tests establish the settings origin before either format is selected. Check
  operator-controlled launch, one exact format, no v2 fallback, fixed mode and existing hint verdicts.
  A refused startup creates zero children.
- AC-2. A deterministic permission matrix demonstrates that every required layer can deny the same operation
  and that unrelated grants cannot be combined. Empty intersections create no downstream traffic.
- AC-3. Route tests cover registration, startup, synthetic authentication, both discovery surfaces, G relay,
  H direct, result publication and cancellation. Distinguish the Gateway's local run permission from
  the core's fixture validator. Required denials produce zero unauthorized sends. The two MCP
  generations are exercised independently on the two sides.
- AC-4. Semantic, target and isolation controls cover exact arguments, untrusted claims, two synthetic identities,
  target changes and incomplete inspection. Negative controls cannot reach another recipient or widen metadata.
- AC-5. Deterministic interleavings exercise child creation, resume, first write, partial progress,
  revocation and bounded cancellation. Separate each handoff to a writer, flush completion and
  independent peer receipt. Bytes already accepted by a writer may arrive after cancellation. Preserve
  each accepted reply even if its consumer stops. No stale work handoff or automatic retry. Each
  approved work item has at most one observable tool effect.
- AC-6. The N-10 matrix records per-path inputs, actual starts, sends, recipient effects, replies and gaps.
  Every required observation has independent evidence or remains blocked. Verify the unchanged M2 inputs
  and private/public separation.

## Scope, exclusions, dependencies and permissions

Only these change documents and their approval record are proposed now. Future implementation is limited to
the [plan](plan.md) after a separate owner instruction. Registration and routing are scoped to the Gateway.
The standalone CLI mock, relay and IPC wire contracts, the actual settings, Worker and Core binaries and
verified row remain untouched. No claim of N-10 success, platform remediation, M4 readiness, cost savings,
publication or support of new Host versions follows from approval.

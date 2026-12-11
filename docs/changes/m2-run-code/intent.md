# Intent: M2 synthetic Gateway, second change (run_code relay, IPC version and regate)

Status: approved 2026-12-11 by owner (chat); sha256 5b121e69476842c0ed1a49817a08535489c730f7d258d514ee739d5466410cb1

## Problem

The first M2 change ([archived intent](../archive/m2-synthetic-gateway/intent.md)) shipped `codemode-gateway.exe` with
`search_tools`, `get_tool_definition`, H Broker-direct tools and a `run_code` that only returns `UnsupportedFeature`
([gateway §10.4](../../specs/gateway.md#104-tools-per-mode)). In mode G, the default mode ([D-5](../../specs/decisions.md#d-5)), a
Host therefore cannot run code at all. The core still has its own path: `codemode run-code` runs the fixed fixtures against
the Mock Broker inside cli over IPC v1 ([run-code §4](../../specs/run-code.md#4-mock-broker-registration-and-authorization)).
The Gateway and the core do not talk to each other. Product §3 stage 3 and [D-13](../../specs/decisions.md#d-13) item 1 leave
four things to this change: the `run_code` relay, the raised internal IPC version, Worker-side result conversion and the
regate. [Gateway §7](../../specs/gateway.md#7-m2-design-inputs) also assigns items 1–5 and 11 to it. Until they land, G
cannot be compared with O, Native or H ([product §6](../../specs/product.md#6-value-measurement)). The owner and the M4
measurement are the ones affected.

## Outcome

In mode G, `run_code` runs reviewed fixed fixtures only (owner decision 1 under Decisions) in a fresh, gate-verified
Native Worker.
It reaches the authorized synthetic tools through one Broker, and the Host gets an MCP result that preserves the content.
In detail:

- `codemode-gateway.exe` and `codemode.exe` talk only through a narrow relay contract that carries a version
  ([D-11](../../specs/decisions.md#d-11)). The two executables check the version in a handshake before any Worker exists.
  The core still sets the isolation policy, the P0 caps and the per-run call budget without reading Gateway input. It
  refuses any ToolCall beyond that budget, and any ToolCall outside the set of allowed calls the Gateway announced; that set
  is used for comparison and grants no permission. The Gateway owns authorization: a Worker's ToolCalls go through the same
  `decide` function as search, definition lookup and H calls ([gateway §10.5](../../specs/gateway.md#105-broker-decision)).
- The internal Worker IPC version goes up from v1. The new version carries the Worker data contract of D-11: absent is
  distinguished from null, values can be any JSON, and error meanings are kept apart. Content blocks keep their type,
  order and `_meta` from synth, through the Worker and back to the Host. Images and audio travel as base64 plus their type
  and are counted in the budget ([gateway §5](../../specs/gateway.md#5-staged-mcp-and-js-capabilities-and-preservation)).
- `run_code` follows the admission, budgets and deadlines of [gateway §3](../../specs/gateway.md#3-budgets): 10 s
  preparation, 5 s execution and 5 s reaping. These stages do not yet make up the whole time a Host waits: the
  post-stop inspection of [native-gate §6](../../specs/native-gate.md#6-creation-and-supervision) (DACL, registry and
  drive checks after `stop()` returns) has its own budget, and the relay and result delivery to the Host come on top.
  The spec reconciles this full composition in the change spec and the affected contracts. It cuts no cleanup check and
  raises no P0 limit to fit a bound.
- When a gate acceptance table row is missing or does not match, `run_code` is refused before any Worker exists.
- The [gateway §7](../../specs/gateway.md#7-m2-design-inputs) items assigned to this change:
  - item 1: a Host-facing ExecutionResult, where a failed run is `isError: true` and carries the Host-only result in
    `structuredContent`, and a diagnosis for nesting;
  - item 2: the JS error model;
  - item 3: TS declarations;
  - item 4: in-code discovery, as thin `tools.search` and `tools.describe` aliases over the existing `tools.call`
    bridge;
  - item 5: the bridge cap;
  - item 11: duplicate registration detection, which is deferred to M4.
  Decisions records how each one is settled.
- The new core and Worker images get a new gate acceptance table row through the regate
  ([regate](../../specs/regate.md)), and the Native G path is shown end to end with fixed synthetic code.

## Affected users and systems

- Core crates. All four can change, and the CLI and Worker image hashes will change:
  - `codemode-protocol`: the new IPC version and message bodies;
  - `codemode-worker`: result conversion, the JS error model and the two discovery aliases;
  - `codemode-cli`: the relay entry point, the handshake, the ToolCall forwarding, the compiled fixture list, the check of
    the announced call set, and the Mock Broker's denial of the reserved discovery pairs;
  - `codemode-sandbox`: only where the relay needs it.
- The Gateway workspace: the `run_code` handler, the relay client and the Worker call path through the Broker. In-code
  discovery reuses the existing search and definition helpers through a narrow internal dispatcher, with no parallel
  authorization function or general internal-service registry. The golden vectors change: existing ones that contain
  `run_code` or the definition result change and need owner re-approval, and new vectors are added.
- Fixtures and conformance: the run-code fixed fixtures and any new fixed fixture this change needs, each with its hash
  in the core's compiled list. One of them is a reviewed discovery fixture that runs only through the Gateway path.
  C-17 and the regate `post` step stay unchanged (decision 8); `scripts/regate.ps1` changes only if the spec finds a
  tooling fix necessary.
- Contracts:
  - [run-code](../../specs/run-code.md) §2–§6; [ipc-protocol](../../specs/ipc-protocol.md) §2–§4, where the reserved
    discovery ID and its accounting are described and no new message kind is added;
  - [gateway](../../specs/gateway.md) §2–§5, the §7 dispositions and §10, or a new §11 next to it;
  - [conformance](../../specs/conformance.md) and [regate](../../specs/regate.md) where commands or expectations change;
  - [workspace](../../specs/workspace.md) if the dependency boundaries change;
  - [product](../../specs/product.md) and [decisions](../../specs/decisions.md), which record the decisions below;
  - both READMEs. The execution scope in AGENTS.md does not change.
- Local state: the gate acceptance table in `.local/config/` gets a new row through the owner-approved regate. The
  current row stops matching the new images.
- The owner's Host apps, only for the session-scoped synthetic smoke. The product writes no Host settings.

## Constraints

- The [AGENTS.md](../../../AGENTS.md) Boundaries hold:
  - no VMs, no real MCP server, account, credential or authentication, and no external diagnostic transmission;
  - protocol stays pure, and the Worker gains no sandbox, MXC, MCP or credential dependency;
  - MXC Native PSEC only, with refusal before payload delivery, and no fallback or relaxation.
- Execution scope ([E-07](../../specs/native-gate.md#e-07), the [run-code](../../specs/run-code.md) scope): only reviewed
  fixed fixtures run (owner decision 1). Model-generated or arbitrary code stays out of scope. Widening it needs a separate
  design, plan and owner decision, as E-07 requires. A row with P0 Ready does not authorize it.
- One fresh Worker per run, no Worker reuse, no cross-request cache, and a synchronous `tools.call` with no Promise
  parallel calls ([product §2 and §5](../../specs/product.md#5-deferred-items-and-release-conditions)).
- The gate row key is never relaxed ([D-12](../../specs/decisions.md#d-12)). Native runs happen only after this PC's support
  conditions are checked again. They start with the smoke Worker and follow the approved regate steps; the owner runs the
  elevated steps and approves the row. Day-to-day development uses Debug and the fake Backend. Release and regate are
  only for a stable final candidate ([product §7](../../specs/product.md#7-development-operations)).
- Dependencies:
  - No new dependency in protocol or the Worker, so the Worker crate-name set stays unchanged
    ([C-06](../../specs/conformance.md#c-06)).
  - Any other new or updated dependency needs a trust review that the owner approves before it is built
    ([E-01](../../specs/native-gate.md#e-01)).
  - A changed execution input needs the owner's approval before it is built, even when the lock is unchanged. That covers a
    source, a resolved feature or a build input such as build scripts, proc macros, native attachments, `.cargo` settings
    or the toolchain, in either workspace. It is compared with the approved trust record
    ([workspace §2](../../specs/workspace.md#2-cargo-and-package-boundaries)). Existing review evidence is reused while its
    inputs are unchanged.
  - Gateway dependency resolution stays separate (D-13 item 2).
- In-code discovery adds no discovery-specific IPC message kind, dependency, cache, runtime compiler or model callback.
  It uses the same Broker decision, admission slot, deadline and budgets as its parent `run_code`. Descriptions,
  titles, schemas and generated TS text are untrusted data: they are sanitized and capped, never evaluated or compiled,
  and they grant nothing.
- The Gateway's kill-on-close Job (D-13 item 5) also contains `codemode.exe`. The Gateway must never leave or weaken an
  enclosing boundary to make nesting work ([native-gate §2](../../specs/native-gate.md#2-support-and-refusal)).
- Results are preserved or refused explicitly, and never truncated into a success. Nothing is retried automatically,
  and `outcome_unknown` stays distinct from Worker termination ([gateway §4](../../specs/gateway.md#4-external-call-semantics)).
- This is a public repository: no machine data, build or UBR, edition, gate key hashes or timings go in tracked files,
  commits or PR text. Raw evidence goes in `.local/`, and redacted summaries go in `artifacts/m2-run-code/verification.md`.

## Decisions

Owner decisions for this change:

1. Execution scope (2026-12-11, chat UI): `run_code` runs reviewed fixed fixtures only. The core holds a compiled list of
   their SHA-256 values and refuses any other code before it creates a Worker. Reason: this keeps the execution boundary
   of [AGENTS.md](../../../AGENTS.md) and [E-07](../../specs/native-gate.md#e-07) as it is.

2. Host smoke (2026-12-11, chat UI): both Hosts run in G with synthetic tools only. Each Host passes one fixed fixture
   text verbatim, and makes one non-fixture attempt that must be refused before any Worker exists. The negotiated
   revision, the result shape, and the Host's time limit and cancellation behavior go in ignored evidence. Reason:
   product §3 and the first-change intent give this change the G `run_code` Host smoke, and only both Hosts show it.
   The regate's `host-nested` evidence for both Hosts is still required.
3. In-code discovery (2026-12-11, chat UI, chosen after web research and a brainstorm): it ships now over the existing
   `tools.call` bridge.
   - `tools.search(query, cursor?)` and `tools.describe(server_id, tool_id)` are thin synchronous aliases bound to the
     same native call as `tools.call`.
   - One reserved server ID has exactly two tool IDs, `search_tools` and `get_tool_definition`. A registration that
     collides with it is refused, and any other name under it is denied with no downstream send.
   - No discovery-specific IPC message kind is added.
   - The Gateway reuses its search and definition helpers. They run under the same Broker decision and inside the parent
     run's admission slot, deadline and budgets, with no nested admission and no budget reset.
   - Results use the same envelope and application JSON as the Host operations, and `describe` includes the TS field.
   - G keeps exactly three Host-facing tools, and H gains none.
   - The CLI Mock Broker denies the reserved pairs.
   - One reviewed fixed discovery fixture runs through the Gateway path only. It searches, describes and calls an allowed
     synth tool.

   Reason: current Code Mode designs ship in-code discovery, so the contract is worth testing now. The Worker, the IPC
   version and the full regate change in this change anyway, so the increment is small. No token or round-trip gain is
   claimed under the fixture-only scope.
4. TS declarations (2026-12-11, chat UI): they are a field of the `get_tool_definition` result, generated from the tool's
   JSON Schema with descriptions escaped and capped. They never go into the `run_code` description. Reason: definitions
   stay progressive ([gateway §5](../../specs/gateway.md#5-staged-mcp-and-js-capabilities-and-preservation)). The changed
   golden vectors need owner re-approval.
5. Duplicate Host registration detection (2026-12-11, chat UI): deferred to M4 and kept explicitly unresolved until then,
   through a decisions entry and a gateway §7 disposition. Reason: only synth exists now, reading Host settings files
   touches personal data, and parsing Codex TOML would need a new dependency and its trust review. The synthetic smoke is
   no evidence of safety against duplicate registration.
6. JS error model (2026-12-11, chat UI): `ToolCallError` keeps its name for `not_dispatched` and JSON-RPC errors and
   carries `status`, `code` and `detail`. `outcome_unknown` is thrown as a separate `ToolCallOutcomeUnknown`. Limit
   errors add the limit kind and the observed size. Reason: the existing `deny` fixture keeps working, and the unknown
   state cannot be mistaken for a refusal.
7. Concurrent bridge-call cap (2026-12-11, chat UI): 1 in flight. The core treats a second ToolCall before the first
   ToolResult as `VerificationFailed`. Reason: it matches the synchronous `tools.call` and the Promise hold. This
   tightens [ipc-protocol §2 and §4](../../specs/ipc-protocol.md#2-frames-and-envelope).
8. CLI Mock Broker (2026-12-11, chat UI): it stays for `codemode run-code` and its fixed fixtures, so C-17 and the regate
   `post` step stay as they are. The relay path uses the Gateway Broker only. Reason: the regate procedure keeps working
   unchanged.
9. Relay contract code (2026-12-11, chat UI): each side defines the relay frames on its own, and shared golden vectors and
   the handshake test prove they agree. Reason: the Gateway keeps depending on no core crate
   ([gateway §10.1](../../specs/gateway.md#101-terms-and-boundaries), [workspace](../../specs/workspace.md#2-cargo-and-package-boundaries)).
10. Split and regate schedule (2026-12-11, chat UI): one change. The full regate runs on the final Release candidate
    before merge, when that candidate is ready. This is the owner decision that [product §7](../../specs/product.md#7-development-operations)
    and [D-12](../../specs/decisions.md#d-12) require for a regate outside the monthly window, and it is recorded in
    decisions. Reason: the relay can only be proven from both sides together, and one regate covers it.

Owner decisions this change inherits, each with its reason:

11. [D-13](../../specs/decisions.md#d-13) item 1: this change carries `run_code`, the relay contract, the raised IPC version,
   Worker-side result conversion and the regate, because they change the gated images.
12. [D-13](../../specs/decisions.md#d-13) items 2–5:
   - separate Gateway resolution;
   - per-Host profiles;
   - the 1 MiB output cap with no silent truncation;
   - the Gateway self-Job.
   They stay as they are.
13. [D-11](../../specs/decisions.md#d-11): the relay is narrow and carries a version. The core enforces its caps by
   itself. The result layers stay separate.

   The product decision requires all of these:
   - core and Worker gate rows;
   - Gateway contract and security tests;
   - handshake tests between the two executables.
14. [D-5](../../specs/decisions.md#d-5) and [D-8](../../specs/decisions.md#d-8): `run_code` is the G path only, and the
   engine stays `rquickjs =0.15.0` with its current hardening.

Proposed defaults that are not open questions (the spec settles them, and the owner may change them at approval):

- P1. The Gateway starts `codemode.exe` once for each `run_code`, from the fixed path under the same root, as its child
  inside its self-Job. Neither process stays resident.
- P2. Nesting diagnosis: the existing start hint check and doctor report Host Code Mode in G. A `run_code` call is not
  refused on a guess per request, and nested runs are left out of G claims ([gateway §1](../../specs/gateway.md#1-execution-modes)).
- P3. The script's completion value becomes `structuredContent` plus one text block, and content blocks reach the Host
  only when the script returns them in an explicit form that the spec defines. Arbitrary objects are never turned into
  blocks ([ipc-protocol §4](../../specs/ipc-protocol.md#4-message-bodies-and-correlation)).

## Open questions

None. The owner answered every open question on 2026-12-11, and the answers are under Decisions.

## Acceptance criteria

- [ ] AC-1 Dependencies and execution inputs: both locks hold only owner-approved packages. For both workspaces, every
  change to a source, a resolved feature or a build input is compared with the approved trust record, and each changed
  execution input was approved before it was built. The C-06 Worker crate-name set is unchanged. Checks: `git diff a9b6145`
  of both locks and of `.cargo` and the toolchain, the Gateway feature comparison against its record
  ([workspace §2](../../specs/workspace.md#2-cargo-and-package-boundaries)), C-06, and C-23 on both locks.
- [ ] AC-2 IPC version: C-03 codec tests round-trip every message of the new version, including ToolCall and ToolResult
  carrying the reserved discovery IDs and discovery JSON. There is no discovery-specific frame family. A v1 frame or a
  version mismatch is `VerificationFailed` before payload delivery. Absent and null stay distinct.
- [ ] AC-3 Relay handshake: tests that run both executables show a successful handshake. A missing, unknown or mismatched
  relay version is refused with 0 Worker `spawn` calls, checked against a fake backend. Relay golden vectors, discovery
  traffic included, pass on both sides. Malformed traffic fails closed.
- [ ] AC-4 Authorization on the Worker path: Gateway tests show that every Worker ToolCall goes through `decide`. A refused
  call is `not_dispatched` and `AuthorizationDenied` with 0 downstream messages. Core fake-backend tests show the core
  refuses calls beyond the per-run budget, or outside the announced set, on its own. For discovery:
  - Host-side and in-code discovery see the same allowed catalog.
  - A denied or unknown describe target gets the same result as on the Host path, with 0 downstream sends.
  - Neither the aliases nor explicit calls to the reserved pairs bypass the decision.
  - The announced set is finite and is never widened from a search result.
  - A registration that collides with the reserved ID is refused, and an unknown name under it is denied with no send.
- [ ] AC-5 Execution scope: core fake-backend tests show that code whose SHA-256 is not in the compiled fixture list is
  refused on the relay path before Worker creation, with 0 `prepare` and `spawn` calls. The list holds only reviewed
  fixtures and names the discovery fixture explicitly. No fixture dispatches input to code. The spec states whether
  `codemode run-code` uses the same list.
- [ ] AC-6 Preservation: Worker, cli and Gateway tests and golden vectors for both MCP revisions show content block types,
  order, `_meta`, `structuredContent`, `isError` and the JSON-RPC error branch kept from synth to the Host. The four
  Host and synth revision combinations of [gateway §10.9](../../specs/gateway.md#109-mcp-generations-and-golden-vectors)
  stay covered. A result the Host revision cannot express becomes `UnsupportedFeature`. In-code search, definition and
  TS fields match the Host operations' application JSON. Owner-approved vector hashes are recorded.
- [ ] AC-7 Host errors and JS errors: tests show each run status mapped to its ExecutionResult and `isError`. Each call
  state is mapped to the error model of decision 6, limit errors carry their kind and observed size, and call counters
  show no retry. For discovery, tests cover these cases:
  - validation errors and authorization denial;
  - metadata errors after a send, which are never labelled `not_dispatched`;
  - `isError` results;
  - size errors;
  - cancellation, and the unknown outcome without retry.

  The calls ledger keeps local discovery, metadata sends and downstream tool effects apart.
- [ ] AC-8 Budgets and deadlines:
  - Fake-backend and Gateway tests show each cap ending with an explicit error, never a truncated success: admission; Host
    input and output of 1 MiB; the bridge receive cap of 1 MiB; the 32-call cap; the in-flight cap of 1.
  - Discovery and execution are counted in the same run:
    - the 32/33 bridge-call boundary, where every discovery invocation is one ToolCall, local or refused ones included;
    - downstream-send exhaustion through pagination, counted apart from ToolCalls;
    - cumulative bridge bytes, including the duplicated text and JSON and the framing;
    - the execution deadline and the in-flight cap of 1.

    No discovery call takes its own admission, starts its own deadline or resets a counter.
  - At the relay and core boundary, code over the 64 KiB cap is `InvalidRequest` with 0 backend `prepare` and `spawn`
    calls. This is checked apart from the 1 MiB cumulative code-plus-input cap and the framed bridge totals.
  - A fake-clock test shows the deadline composition the spec agrees: preparation, execution, reaping, post-stop
    inspection, and relay and result delivery.
- [ ] AC-9 Fail-closed without a row: tests show, and the regate `cases` precondition repeats, that with no matching row
  both `codemode run-code` and Gateway `run_code` end with `MissingCapability` before any Worker.
- [ ] AC-10 Checks: the AGENTS.md commands exit 0 for both workspaces. When code changes, C-02–C-07, C-10–C-13, C-16, C-18
  and C-20 pass, and the frozen regression set is `matched` through C-09
  ([conformance §6](../../specs/conformance.md#6-regression-failure-and-retry)). Fake-seam tests assert the counters on the
  discovery denial and empty-search paths.
- [ ] AC-11 Regate, in the order of [regate §3](../../specs/regate.md#3-steps):
  - `preflight` through `ctrlc` are PASS in `state.json`, including both Hosts' `host-nested` and C-26's two passing
    observer runs;
  - `draft` produces a draft with no unmet items;
  - independent review follows, then the owner's UI approval naming the draft SHA-256;
  - before the real `apply`, C-25 shows that `apply` with a wrong `-DraftSha256` fails and leaves the table SHA-256
    unchanged;
  - `apply` succeeds, after which C-08 is Ready with `row_matched`;
  - `post` meets its expectations, with C-17 unchanged (decision 8).

  At completion every mandatory step is PASS. `drive-change` stays optional and runs only with its own owner approval
  ([regate §6](../../specs/regate.md#6-drive-change-test)). The redacted summary goes in
  `artifacts/m2-run-code/verification.md`.
- [ ] AC-12 Native G end to end: with the new row, a test client sends the fixed fixtures through `codemode-gateway.exe`
  `run_code` to a Native Worker, the discovery fixture among them. The discovery fixture searches, describes and calls an
  allowed synth tool. The ExecutionResults match the spec's table, with cleanup `verified` and synthetic tools only. This
  stays outside the frozen C-09 case set.
- [ ] AC-13 Lifecycle of the new process chain: reviewed checks cover the chain Host → Gateway self-Job → `codemode.exe` →
  launcher and Worker. They use fake seams where they suffice and approved fixed Native fixtures with independent
  observation for real process effects. They stay outside the frozen C-09 case set. For each of these events:
  - Host cancellation or EOF during an active run, including while a discovery call waits;
  - Gateway death;
  - loss of the core or the relay before and after Worker start.

  The checks show that all task-owned descendants end, no new Worker starts after cancellation, an unverified cleanup
  blocks later runs, and a downstream unknown state is kept without retry. A controlled nesting failure is refused before
  payload delivery.
- [ ] AC-14 Host smoke, as decision 2 sets it: each Host's fixed fixture may be the discovery fixture, and each Host still
  makes the non-fixture attempt, which is refused before any Worker. No extra Host mode and no Host settings change. The
  observations go in ignored evidence only, and nothing is claimed for combinations that were not observed.
- [ ] AC-15 Contracts: the contracts listed under Affected users and systems and both READMEs describe what was
  implemented or deferred, in particular:
  - the gateway §7 dispositions of Decisions;
  - the reserved discovery ID with its errors and budgets;
  - the fixed execution scope;
  - the measurement limits.

  The pre-commit privacy hook passes on every commit.

## Scope, exclusions, dependencies and permissions

- In scope: everything under Outcome, and the gateway §7 items 1–5 as Decisions settles them, with the contract and
  evidence work they need.
- Out of scope:
  - model-generated or arbitrary code (decision 1);
  - duplicate Host registration detection (decision 5, M4);
  - discovery-specific IPC messages, discovery caches and any claim of a token or round-trip gain from discovery;
  - real MCP servers, accounts, authentication and credentials, and the N-10 authorization gate (M3);
  - the real read-only server and the §6 comparison (M4), and the M5 verified build;
  - resources and prompts beyond explicit non-support, and mode X;
  - caches, Worker reuse, Promise parallel calls, and concurrent Workers beyond P0;
  - any change to the gate row key, the isolation policy or the P0 values;
  - load studies.
- Depends on:
  - The base `a9b6145` and the current approved row. The new images void that row, and so would an OS key change, which
    is checked again at regate preflight.
  - The regate tooling in its current form. A script change is reviewed statically again before any run.
  - The current Native support conditions of this PC. An unmet condition is BLOCKED and is never worked around.
- Risks:
  - Core and Worker changes reopen gated code, and a regate failure blocks completion (decision 10).
  - In-code discovery: the reserved ID must stay reserved when general registration arrives. The calls ledger must not
    blur local discovery with downstream effects. Sanitizing descriptions does not stop prompt injection when a fixture
    returns them to the model.
  - Job nesting: the host-nested evidence (N-09) does not yet cover `codemode.exe` running inside the Gateway's self-Job,
    which sits inside the Host. The spec must show the Gateway Job adds no limit that breaks the core's Job setup, and
    AC-13 checks it.
  - The full `run_code` time may exceed what a Host waits: the stage deadlines, the separate post-stop inspection budget,
    the relay and result delivery, and up to 5 s of admission. The spec reconciles it (AC-8), and the smoke observes it
    rather than assuming it.
  - New fixed fixtures widen the [run-code §6](../../specs/run-code.md#6-fixed-fixtures-and-expectations) list. The frozen
    conformance harness adds no case, so G end-to-end evidence lives outside C-09.
  - Owner re-approval of the changed golden vectors.
- Needs the owner's authority:
  - approval of this intent, the spec and the plan;
  - any trust review;
  - the elevated and Ctrl-C regate steps, and the approval of the new row;
  - the session-scoped Host registrations for the smoke;
  - any later widening of the execution scope, through its own design, plan and decision (E-07);
  - commit, push and PR.

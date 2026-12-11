# Spec: M2 synthetic Gateway, second change (run_code relay, IPC version and regate)

Status: approved 2026-12-12 by owner (chat); sha256 23d50c844ecb1065a081007c458b96cca2d05e950ae0bf915b87ee088495ebaf

## Goal

In mode G, `run_code` runs only the reviewed fixed fixtures of R1 in a fresh, gate-verified Native Worker started by
`codemode.exe` over a narrow versioned relay, reaches the allowed synthetic tools through the Gateway's one Broker
decision, supports thin in-code discovery, and returns an MCP result that preserves content; the core and Worker images
get a new gate acceptance table row through the full regate ([intent](intent.md)).

## Rules

Terms are those of [gateway §10.1](../../specs/gateway.md#101-terms-and-boundaries). In addition: "core" is
`codemode.exe`; "relay" is the pipe pair between the Gateway and the core; "run" is one `run_code` request from
processing start to its Host response; "T0" is the run's processing start (it holds the admission slot); "started" is
the relay frame of R3 that the core sends right before Start; "reserved ID" is the server ID of R6.

### R1. Execution scope, fixtures and the compiled list

- The core holds a compiled list `RELAY_FIXTURES` of `(fixture_id, sha256)` pairs in `crates/codemode-cli/src/relay.rs`.
  The hash is SHA-256 over the exact UTF-8 bytes of the fixture text as stored in Git (LF line endings). The relay path
  computes SHA-256 over the received `code` bytes, unchanged, and refuses any code whose hash is not in the list with
  `rejected`, `InvalidRequest`, stage `Validated`, before probe, prepare or spawn. The core never normalizes code.
- The list holds exactly these reviewed fixtures, all own code under `crates/codemode-cli/tests/fixtures/relay/`
  except `throw`, which is the existing [run-code §6](../../specs/run-code.md#6-fixed-fixtures-and-expectations) file. None reads
  input, evaluates strings, builds code from tool output or dispatches input to code. Each new file is ASCII with
  English comments.

| ID | Content summary | Expected ExecutionResult (Native, settings allow `synth` tools `echo`, `blocks`, `fail`, `rpc-error`, `slow`) |
|---|---|---|
| `g-echo` | `tools.call("synth", "echo", {message: "synthetic"})` as the completion value | `completed`, `verified`; value is JSON-equal to synth's echo result for those arguments; one call, `response_received`, route `tool`, 1 tool send |
| `g-blocks` | Calls `synth/blocks` and returns `tools.result(r.content)` (R5) | `completed`, `verified`; output content equals synth's five blocks (types, order, annotations, `_meta`) JSON-equal; value `null` |
| `g-deny` | Catches each of `synth/annotated` (not allowed), `synth/nope`, `__codemode__/run_code` and `other/echo` and returns `[e.name, e.status, e.code]` per attempt | `completed`, `verified`; value four times `["ToolCallError", "not_dispatched", "AuthorizationDenied"]`; calls 0–3 `not_dispatched`, route `none`, 0 sends |
| `g-errors` | `synth/fail` (returned, not thrown) and `synth/rpc-error` (caught) | `completed`, `verified`; value `{"fail_is_error": true, "rpc": ["ToolCallError", "response_received", "RpcError", -32000]}`; both calls `response_received`, call 1 `rpc_error_code` -32000 |
| `g-discover` | `tools.search("echo")`, `tools.describe("synth", "echo")`, then `tools.call("synth", "echo", {message: "found"})` | `completed`, `verified`; value `{"has_echo": true, "has_ts": true, "echoed": {"message": "found"}}`; calls 0–1 route `discovery` with at least 1 metadata send each, call 2 route `tool` with 1 tool send |
| `g-slow` | `tools.call("synth", "slow", {})` | `timed_out`, `verified`; call 0 `cancel_requested`; Gateway downstream state `outcome_unknown`; Native shows one tool send, so no retry (`tool_sends` of call 0 in the run result), and zero late replies once synth's 7 s delay has passed (`late_replies` of the Gateway record). No Native output counts cancel notifications, and synth's rmcp discards the response of a request the client cancelled, so Native claims neither the cancel count nor a late-reply discard; the scripted tests `slow_times_out_and_is_cancelled_downstream` (real synth: one call, one cancel, no retry; `tests/budgets.rs`), `deadline_cancels_and_the_late_reply_is_discarded`, `receive_trip_after_send_cancels_once_and_the_reply_is_late` (`tests/downstream.rs`) and `host_cancel_then_late_reply` (`tests/results.rs`) cover them |
| `throw` | Existing run-code fixture | `failed`, `RuntimeError`, `verified` |

  Any other text (for example `1+1`) is `rejected`, `InvalidRequest`, `Validated`, cleanup `unknown`, with no
  Worker. Without a matching gate row, a listed fixture is `rejected`, `MissingCapability`, `Probed`, with no Worker.
- `codemode run-code --code FILE` keeps its current behavior and is not restricted by this list (choice below). Its
  scope stays the 7 C-17 fixtures by procedure ([C-17](../../specs/conformance.md#c-17)); the Gateway never invokes it.
- Changing a fixture or the list changes the core image and needs the regate; the list is never widened to avoid one.
- Canonical text: a working-tree copy may have CRLF line endings (the repository adds no eol attributes,
  [workspace §3](../../specs/workspace.md#3-git-settings-and-evidence)). Tests and the Host smoke pass the Git blob text with
  LF endings; tests that read a working-tree file normalize CRLF to LF before sending or hashing.

**Choice: is `codemode run-code` restricted to the list?**

| Option | Trade-off |
|---|---|
| A. No; only the relay path checks the list (recommended) | C-17 and `post` stay byte-for-byte as they are (decision 8). The CLI path is a developer command, not reachable from a Host. A CRLF working tree would make a hash check on `--code FILE` refuse C-17's own fixtures |
| B. Yes, same list plus the 7 C-17 fixtures | One rule for both paths, but C-17 breaks on CRLF checkouts unless the core normalizes code, which changes executed bytes and adds code |

### R2. Process chain and relay transport

- On each `run_code` that passes R9's Gateway checks, the Gateway starts the core once, as its child, from
  `<root>\target\x86_64-pc-windows-msvc\release\codemode.exe` (the canonical path, no link or reparse point on it, the
  same checks as for synth), with exactly one argument `relay`, cwd = that directory, environment cleared except
  `SystemRoot`, stdin and stdout piped, stderr discarded. Neither process stays resident; a core serves one run and
  exits.
- The core is created after the Gateway's self-Job assignment ([gateway §10.6](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection)),
  so it is in that Job from creation. The self-Job keeps exactly `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and no other
  limit, so the core's outer Job, the launcher and the Worker nest under it unchanged. If the self-Job is not in place,
  `run_code` is refused with `PolicyNotEnforceable` before any core starts. The Gateway never leaves, breaks away from
  or weakens an enclosing Job ([native-gate §2](../../specs/native-gate.md#2-support-and-refusal)).
- An elevated core demotes itself as it does today ([native-gate §3](../../specs/native-gate.md#3-host-token)); the
  demoted child inherits the relay pipes through its handle list. Console control events reach the core as in a shell.
- Transport: stdin and stdout of the core. Framing equals IPC: a 4-byte big-endian length, then strict UTF-8 JSON
  (duplicate keys, unknown fields and messages refused). One relay frame is at most 1 MiB + 64 KiB; each direction is at
  most 3 MiB in total per run; both are checked before allocation. The core writes nothing else to stdout.
- Seams: the Gateway starts the core through a launch seam like synth's `Launch` (an executable directory or in-memory
  pipes for tests). The core reaches the backend through the existing `execute_on` seam of `run_code.rs`.

**Choice: relay transport.**

| Option | Trade-off |
|---|---|
| A. Child process per run over stdin/stdout, length-framed (recommended, P1) | No resident process, death containment through the existing self-Job, IPC framing reused on the core side, nothing new to name or secure |
| B. Named pipe to a resident core | Needs a pipe name, ACL and lifetime contract, and a resident process the product rejects ([product §2](../../specs/product.md#2-non-goals)) |
| C. Newline-delimited JSON | Matches MCP stdio but needs a second framing in the core; the length frame bounds allocation before parsing |

### R3. Relay frames, phases, handshake and versioning

Each side defines these frames in its own code (decision 9): the core in `codemode-cli` with the protocol codec, the
Gateway in `codemode-gateway` with serde. Shared golden vectors (R12) prove they agree. `relay_version` is 1.

| Frame | Direction | Body |
|---|---|---|
| `hello` | core → Gateway, first | `{"type":"hello","relay_version":1,"ipc_version":2}` |
| `run` | Gateway → core, once after `hello` | `{"type":"run","relay_version":1,"code":string,"input"?:any,"announced":[{"server_id","tool_id"}]}` |
| `started` | core → Gateway, once, after Ready and right before Start | `{"type":"started"}` |
| `tool_call` | core → Gateway | `{"type":"tool_call","call_id","server_id","tool_id","arguments"}` (the IPC ToolCall body) |
| `tool_result` | Gateway → core | `{"type":"tool_result","call_id","outcome"}` (the IPC v2 CallOutcome, R4) |
| `cancel` | Gateway → core, at most once | `{"type":"cancel","reason":"user"\|"deadline"\|"shutdown"\|"violation"}` |
| `result` | core → Gateway, last | `{"type":"result","execution":ExecutionResult}` (the JSON of `run_code.rs` `result_json`, with R4's error fields) |

- Order: `hello`, `run`, then at most one `started`, then alternating `tool_call` and `tool_result` (one in flight),
  `cancel` at any point after `run`, and `result` last; the core exits after writing it. Anything else is a violation.
- Phases, as the Gateway sees them: **pre-run** until the Gateway starts writing `run`, **active** from the first byte
  of `run` until `result` or core exit. The start of writing `run` is the Gateway's conservative uncertainty boundary:
  from then on it assumes a Worker may exist, whether or not `started` arrived. No acknowledgement frame is added.
- Core preamble: the `relay` entry runs the existing entry preamble (demotion when elevated, then `control::install`,
  which resolves the repository root only to name `.local/runs`), sends `hello`, then reads `run`. Until `run` has
  passed validation it makes no latch, probe, prepare or spawn call and writes no file.
- Pre-run faults: a missing, unknown or different `relay_version` in `hello`, a malformed or oversize frame, any frame
  other than `hello`, or core exit. The Gateway terminates the core through its child handle and the Host result is
  `VerificationFailed` without a `run` object (R9). Only in this phase are immediate termination and the assertion of
  0 latch, probe, prepare and spawn calls made.
- An invalid `run` (different `relay_version`, malformed, oversize, or R3's `announced` and code rules broken) is
  answered by the core with a `result` that is `rejected`, `VerificationFailed` (version or form) or
  `InvalidRequest` (content), stage `Validated`, after 0 latch, probe, prepare and spawn calls; the core then exits.
- Active-phase faults seen by the Gateway (a malformed, oversize or out-of-order core frame, a second `tool_call` in
  flight): the Gateway records the violation, sends `cancel{violation}` once, answers no further `tool_call`, and reads
  and discards frames within the per-direction cap until `result`, core exit or the backstop (R8). It does not terminate
  the core before the backstop. The Host result is `VerificationFailed`; it carries the `run` object only when a
  well-formed `result` arrives (cleanup as the core reports it). Active-phase faults seen by the core are R10 causes.
- `ipc_version` is diagnostic only: the Gateway records it and compares nothing. The core's own envelope and Hello
  version checks of the Worker (R4) still refuse a mismatch before Start.
- `input`: absent in `run` means absent in `run_code`; it becomes Start's `input` (`null` when absent). The Worker
  exposes no input to scripts in this change; it only counts toward the 1 MiB code-plus-input cap.
- `announced`: the G profile's allowed pairs from the trusted settings (`synth` and each `allow` entry) plus the two
  reserved pairs of R6, at most 64 entries, no duplicates, IDs within IPC rules; computed before the core starts and never
  from tools/list or a search result. The core refuses a `run` that breaks these rules (`InvalidRequest`, `Validated`).
- Core validation order after `run`: code over 64 KiB → `InvalidRequest`; code plus serialized input over 1 MiB →
  `InvalidRequest`; hash not in R1's list → `InvalidRequest`; then the existing latch, stale-row and probe path of
  [run-code §2](../../specs/run-code.md#2-execution-path). All are `rejected` with 0 `prepare` and `spawn` calls.
- Core per call: a pair outside `announced` is refused by the core as `not_dispatched`, `AuthorizationDenied` with no
  relay frame (comparison only; it grants nothing). Otherwise the core marks the call forwarded (R6), sends `tool_call`
  and waits for the matching `tool_result` at most until the run deadline or a stop cause (R10). The core keeps its own caps: 32 ToolCalls, one in flight, 1 MiB bridge.

### R4. Internal IPC version 2

[ipc-protocol](../../specs/ipc-protocol.md) moves to version 2; `PROTOCOL_VERSION` is 2 in the envelope and in Hello. No
message kind is added; only bodies and checks change:

- A frame with version 1 or any other version, in the envelope or Hello, is `VerificationFailed` and ends the run
  before Start.
- McpToolResult: `content` (required), `structuredContent` (optional, any JSON value including `null`; absent and
  `null` differ), `isError` (optional boolean), `_meta` (optional object). Unknown fields are refused, so revision
  envelope fields such as `resultType` never cross IPC; the Gateway removes them (R6).
- CallOutcome gains one branch: `{status:"response_received", error:ErrorBody}` for a complete reply that cannot be
  presented (`UnsupportedFeature` for additional-input, task or undecodable replies; `ProtocolError` for a forged
  origin key). The other branches are unchanged.
- ErrorBody gains `limit: {kind, observed}` (core and Worker errors). It is allowed with `ResourceLimitExceeded` and
  required on every `ResourceLimitExceeded` path of this table, and it is allowed with `InvalidRequest` only for the
  two request-validation kinds `code_bytes` and `request_bytes`, whose code stays `InvalidRequest` as the intent
  fixes. `observed` is a JSON integer `0..2^53-1` in the unit given. A lower bound is labelled so in the table and
  never presented as an exact size.

| Path | Layer and carrier | Code | `kind` | `observed` |
|---|---|---|---|---|
| ToolCall frame over 1 MiB | Worker, refused call (no ToolCall sent or charged) | `ResourceLimitExceeded` | `argument_bytes` | encoded frame bytes |
| 33rd ToolCall | core session, run error | `ResourceLimitExceeded` | `tool_calls` | 33 |
| Bridge total over 1 MiB | core session, run error | `ResourceLimitExceeded` | `bridge_bytes` | bridge bytes including length headers and the refused ToolResult frame |
| Result frame not encodable within 1 MiB (`main.rs` "result not encodable") | Worker, run error sent instead of the Result | `ResourceLimitExceeded` | `worker_result_bytes` | encoded bytes of the refused Result frame |
| Worker frame header over 1 MiB | core frame reader, run error | `ResourceLimitExceeded` | `worker_frame_bytes` | declared frame length (not received bytes) |
| Cumulative Worker stdout over 1 MiB, frame reader budget (a valid header whose declared cost exceeds the remaining budget) | core frame reader, run error | `ResourceLimitExceeded` | `worker_stdout_declared_bytes` | stdout bytes already read plus the refused frame's declared cost (4 + declared length): a declared budget charge, neither bytes the Worker wrote nor a lower bound of them |
| Cumulative Worker stdout over 1 MiB, stdout pump | core, run error | `ResourceLimitExceeded` | `worker_stdout_bytes` | stdout bytes read, including the chunk that crossed: a lower bound of what the Worker wrote |
| Cumulative Worker stderr over 1 MiB (diagnostic pump) | core, run error | `ResourceLimitExceeded` | `worker_stderr_bytes` | bytes counted at the refusal, including the crossing chunk: a lower bound |
| Code over 64 KiB; code plus input over 1 MiB | core, `rejected` | `InvalidRequest` | `code_bytes`; `request_bytes` | bytes |
| Preparation deadline (own, or Gateway `cancel{deadline}` before Start) | core, run error | `ResourceLimitExceeded` | `prepare_time` | milliseconds since the core's own validation; neither time since the Gateway's T0 nor proof that the core's full 10 s elapsed |
| JS heap | Worker, run error | `ResourceLimitExceeded` | `js_heap` | bytes the engine reports allocated at the failure (`memory_usage`), excluding the refused allocation: a lower bound, never the attempted allocation size |
| JS time | Worker, run error | `ResourceLimitExceeded` | `js_time` | milliseconds at the interrupt (the 4 s engine limit and 5 s run deadline unchanged) |
| Downstream sends exhausted, tool call | Gateway, `not_dispatched` ErrorBody | `ResourceLimitExceeded` | `downstream_sends` | 33 (sends made stay at most 32) |
| Downstream receive over 1 MiB, tool call | Gateway, `outcome_unknown` ErrorBody | `ResourceLimitExceeded` | `downstream_receive_bytes` | bytes read before the stop: a lower bound |
| Discovery sends exhausted or receive over 1 MiB | Gateway result `codemode.limit` (R9), Host and in-code alike | `ResourceLimitExceeded` | `downstream_sends`; `downstream_receive_bytes` | as the two rows above |
| Host response over 1 MiB | Gateway result `codemode.limit` (R9) | `ResourceLimitExceeded` | `host_response_bytes` | serialized wire bytes of the response counted before the refusal |

  The stdout pump keeps its byte counter (today a discarded counter) and the violation records which stream crossed,
  so the stdout and stderr rows stay distinct; every cap is unchanged. The frame reader still refuses on the declared
  cost before it allocates or reads the body, and never reads a refused body to substantiate the number. Named paths without `limit`: engine runtime or
  context creation failure (no cap was crossed, no measured claim); the Host input cap, which stays the guard's
  existing refusal and is no tool result; relay frame and total caps, which are violations (`VerificationFailed`).
- ErrorCode gains `Timeout`, `MetadataChanged`, `ServerUnavailable` and `ProtocolError`. They appear only in
  ToolResult error bodies; a Worker may never send them, and the core never uses them as a run error.
- ContentBlock: `image` and `audio` `data` must be standard base64 with padding; the bytes count in every budget as
  sent. The closed union of five types is unchanged.
- One in flight: a ToolCall while an earlier call of the run has no recorded completion is `VerificationFailed`
  (decision 7). The session counter and the 32-call cap are unchanged; a refused or local call counts.
- The reserved ID of R6 travels in ordinary ToolCall and ToolResult bodies.

### R5. Worker JS surface and result conversion

- Globals stay `tools` only. `tools` has `call`, `search`, `describe` and `result`.
  `search(query, cursor)` calls the same native function as `call` with `("__codemode__", "search_tools", {query})`,
  adding `cursor` only when it is not `undefined`; `describe(server_id, tool_id)` calls it with
  `("__codemode__", "get_tool_definition", {server_id, tool_id})`. They add no check, state or retry of their own.
- `response_received` with a result returns an object holding exactly the fields present: `content`,
  `structuredContent` (also `null`), `isError`, `_meta`. An `isError: true` result is returned, not thrown.
- Error model (decision 6). Every thrown error is an `Error` with own properties `name`, `message`, `status`, `code`,
  `detail`, and `limit` and `observed` whenever the body has a limit (always on the R4 table paths):

| Outcome | `name` | `status` | `code` | `detail` |
|---|---|---|---|---|
| `not_dispatched` (Broker, core or Worker refusal) | `ToolCallError` | `not_dispatched` | ErrorCode name | `{stage, message}` |
| `response_received` with `rpc_error` | `ToolCallError` | `response_received` | `RpcError` | `{rpc_code, message}`, plus `data` when present |
| `response_received` with `error` | `ToolCallError` | `response_received` | ErrorCode name | `{stage, message}` |
| `outcome_unknown` | `ToolCallOutcomeUnknown` | `outcome_unknown` | ErrorCode name | `{stage, message}` |

  Worker-side refusals send no ToolCall: arguments that are not a plain object (`InvalidRequest`, as today) and a
  ToolCall frame over 1 MiB (`ResourceLimitExceeded`, `limit` `argument_bytes`). Nothing is retried; the `deny`
  fixture keeps working because `name` and `code` are unchanged for refusals.
- Result conversion: `tools.result(content, structured)` validates `content` against the R4 closed union (throwing
  `TypeError` otherwise) and returns a new frozen object that the Worker remembers by identity. Only when the completion
  value is one of those objects does the Worker send `Result{output:{value: structured, or null when absent, content}}`.
  Any other completion value is serialized as today into `value` with `content: []`; no object is ever turned into
  blocks by its shape ([ipc-protocol §4](../../specs/ipc-protocol.md#4-message-bodies-and-correlation)).
- Unchanged: one Runtime and Context per run, standard built-ins, engine limits, the interrupt, the 27 s hard stop and
  [run-code §3](../../specs/run-code.md#3-worker-js-surface-rquickjs) otherwise. The Worker gains no dependency (C-06).

### R6. Reserved discovery ID, routing, authorization and accounting

- The reserved server ID is `__codemode__` with exactly two tool IDs, `search_tools` and `get_tool_definition`. It is
  outside the settings name grammar `[a-z0-9-]{1,32}`, and the settings parser also refuses it by name, so a
  registration that collides is refused at start. The CLI Mock Broker denies both pairs (they are outside its catalog).
- Layer ownership. The core's `HostSession` owns the bridge-call state the Worker sees (the IPC call states and their
  counters). The Gateway owns downstream effects: sends, the §10.8 effect state of each tools/call and the ledger. The
  core never infers a downstream effect; it records the CallOutcome the Gateway reports, under one conservative rule for
  calls the run stops before a `tool_result` arrives (below). Only the Gateway may report `not_dispatched` for a
  forwarded call, and only when it started no downstream send for that call; after a send starts it reports a response,
  an `rpc_error`, the `response_received` error branch or `outcome_unknown`, never `not_dispatched`.
- Session transitions. The session gains an internal `forwarded` state; `Broker` gains `const FORWARDS: bool` (the
  Mock Broker `false`, the relay broker `true`), and `Sandbox::relay` calls `mark_forwarded` instead of
  `mark_dispatched` when it is `true`:

| Core event | Session transition | Worker sees |
|---|---|---|
| `authorize` false (outside `announced`, or Mock Broker denial) | issued → `not_dispatched`, nothing forwarded | `ToolCallError`, `not_dispatched`, `AuthorizationDenied` |
| Relay broker writes `tool_call` | issued → `forwarded` | — |
| `tool_result` `not_dispatched` | `forwarded` → `not_dispatched` | `ToolCallError`, `not_dispatched`, its code |
| `tool_result` result, `rpc_error` or error branch | `forwarded` → `response_received` | result returned, or `ToolCallError` `response_received` |
| `tool_result` `outcome_unknown` | `forwarded` → `outcome_unknown` | `ToolCallOutcomeUnknown` |
| Run stops with a Worker Cancel while `forwarded` | `forwarded` → `cancel_requested` | — |
| Run stops without a Cancel while `forwarded` | `forwarded` → `outcome_unknown` | — |
| Mock Broker path | unchanged: `dispatched` before `dispatch`; a `dispatched` call still refuses a `not_dispatched` outcome | unchanged |

- Gateway dispatch of a relayed `tool_call` (`src/run.rs`), in this order:
  1. a second `tool_call` before the `tool_result` of the first is a relay violation;
  2. `(__codemode__, search_tools)` and `(__codemode__, get_tool_definition)` run the existing `tools.rs` `search` and
     `definition` helpers with the run's scope; those helpers call `decide` for every downstream target as on the Host
     path ([gateway §10.5](../../specs/gateway.md#105-broker-decision)). The outcome is always `response_received` with
     the Host operation's result (discovery mapping below);
  3. any other name under `__codemode__` is `not_dispatched`, `AuthorizationDenied`, with no send (the only discovery
     path that throws in the script);
  4. every other pair goes through `decide(Target::Tool)`; a denial is `not_dispatched`, `AuthorizationDenied`, same
     message for unknown and not allowed, with no send; an allowed call sends one downstream tools/call through
     `RequestScope::call_tool`.
  No parallel authorization function, internal-service registry, cache or nested admission exists.
- Discovery mapping, separate from downstream tool calls. Each discovery result equals what the Host operation returns
  in the same session, minus the revision envelope field `resultType`, and reaches the Worker as `response_received`
  with that result, which the script receives as a returned value:

| Discovery event | Result (Host and in-code alike) | Ledger |
|---|---|---|
| Success | application JSON, its text block and `structuredContent` | metadata sends made |
| Invalid input (schema, cursor) | Gateway `isError` result, `InvalidRequest` | 0 sends |
| `describe` of a target `decide` denies, or an unknown target | Gateway `isError` result, `AuthorizationDenied`, same text for both | 0 sends when `decide` denies |
| Metadata failure before a send (closed latch, synth start, sends exhausted) | Gateway `isError` result with its code | 0 sends |
| Metadata failure after a send (`Timeout`, `MetadataChanged`, `ServerUnavailable`, `ProtocolError`, `DownstreamError`, `ResourceLimitExceeded`) | Gateway `isError` result with its code | the sends made, at least 1 |

  A discovery result with `ResourceLimitExceeded` carries the Gateway's `codemode.limit` (R4, R9) in both places.
  Discovery sends count as `metadata_sends` only, never as `tool_sends`; no discovery outcome is `not_dispatched`
  except the unknown reserved name, which makes no send.
- Tool call outcomes on the Worker path follow the H states of [gateway §10.8](../../specs/gateway.md#108-results-errors-and-effect-state):

| Gateway event | CallOutcome to the core |
|---|---|
| `decide` denial, unknown reserved name | `not_dispatched`, `AuthorizationDenied` |
| Sends exhausted, closed latch, synth start or negotiation failure, deadline before send | `not_dispatched`, `ResourceLimitExceeded` (`limit: downstream_sends`), `ServerUnavailable`, `ProtocolError` or `Timeout` |
| Complete tool result | `response_received` with the result, JSON-equal except `resultType` removed |
| Forged origin key; additional-input, task or undecodable reply | `response_received` with `error` `ProtocolError` or `UnsupportedFeature` |
| Downstream JSON-RPC error | `response_received` with `rpc_error`: same code, message `downstream error`, no `data` |
| After send start: deadline, receive cap, I/O violation or exit, `tools/list_changed` | `outcome_unknown` with `Timeout`, `ResourceLimitExceeded` (`limit: downstream_receive_bytes`), `ProtocolError` or `ServerUnavailable`, or `MetadataChanged`; a cancel notification goes to synth first when open |
| Host cancellation or shutdown during a call | No `tool_result`; the Gateway sends `cancel` and the core records `cancel_requested` |

- Accounting, all in the one run: every discovery invocation is one core ToolCall (local and refused ones included);
  every downstream tools/list page and tools/call is one of the run's 32 downstream sends at send start; every
  downstream byte counts in the run's 1 MiB receive budget; every ToolResult frame the core writes counts in the 1 MiB
  bridge (the duplicated text and `structuredContent` and the framing included). No discovery call takes admission,
  starts a deadline or resets a counter.
- Ledger: the Gateway keeps per relayed call `route` (`tool` or `discovery`), `server_id`, `tool_id`,
  `metadata_sends`, `tool_sends` and `downstream_state` (the §10.8 state of its tools/call, absent for discovery).
  A call the core refused has route `none` and no sends.

### R7. TS declarations

- `get_tool_definition` results (Host and in-code) gain `ts`: a string generated by `src/ts.rs` from the tool's
  `input_schema` and `output_schema`, never placed in the `run_code` description and never evaluated or compiled.
- Form: a JSDoc block with the sanitized description, then `type Input = <T>;` and, when an output schema exists,
  `type Output = <T>;`. Mapping: `string`, `number` and `integer` (`number`), `boolean`, `null`; `array` with
  `items` (`T[]`); `object` with `properties` and `required` (optional `?`; `additionalProperties` adds
  `[key: string]: unknown`); `enum` and `const` of JSON scalars (literal unions); `anyOf` and `oneOf` (unions);
  anything else, `$ref` included, is `unknown`.
- Untrusted text: every description goes through the existing `sanitize` (control characters removed, 1,024
  characters with a marker), then `*/` becomes `*\/`; property names and literals are written as JSON string
  literals. Limits: nesting depth 8 and 64 properties per object (beyond either, that subtree is `unknown`), and 16 KiB
  in total; over the total, `ts` is the fixed text `/* declaration omitted: over 16 KiB */ type Input = unknown;`.

### R8. Budgets and the deadline composition

Values are those of [gateway §3](../../specs/gateway.md#3-budgets), [ipc-protocol §3](../../specs/ipc-protocol.md#3-p0-limits) and
[native-gate §6](../../specs/native-gate.md#6-creation-and-supervision); none is raised and no check is cut.

| Segment | Bound | Enforced by | From |
|---|---|---|---|
| Host line receipt | 10 s | guard | first byte |
| Admission wait | 5 s | guard | acceptance |
| Preparation (core start, handshake, validation, probe, prepare, spawn, Ready) | 10 s | Gateway from T0 (sends `cancel` `deadline` if no `started`); the core from its own validation | T0 |
| Execution (all bridge and MCP waits, discovery included) | 5 s | core from Start (deadline Cancel); Gateway downstream waits end at `started` + 5 s | Start |
| Reaping (Cancel grace 1 s inside) | 5 s | core | Cancel or stop |
| Post-stop inspection (DACL, registry, drive set) | 5 s | core | `stop()` return |
| Result transport allowance | 1 s | no timer of its own: part of the backstop, because the Gateway cannot observe the end of inspection | — |
| Host response write | 5 s | guard writer | queue |

- Backstop: the one absolute bound the Gateway enforces after the boundary of R3 is T0 + 26 s (10 + 5 + 5 + 5 + 1). If
  neither `result` nor core exit has come by then, the Gateway terminates the core through its child handle and the run
  ends with `CleanupFailed` without a `run` object (R9). The run lock of R10 stays, so later runs are refused across
  processes. The core's own deadlines end it earlier on every path that follows the contracts; no earlier Gateway bound
  is claimed, because preparation and Worker creation are synchronous backend calls whose time to the next
  cancellation check is bounded by their own checks, not proven.
- Session-ending events (Host EOF, a guard fatal error, a Host write failure or timeout, a console signal to the
  Gateway): every one goes through the same state-dependent sequence; bounds count from the event:

| Gateway state | Sequence | Bound |
|---|---|---|
| No run | [gateway §10.6](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection) shutdown | 5 s |
| Pre-run (R3) | terminate the core, then §10.6 | 5 s |
| Active | cancel notification to synth for an in-flight tools/call (§10.8); `cancel{shutdown}`; wait for `result` or core exit until the backstop; then §10.6 | (T0 + 26 s − event) + 5 s: at most 31 s, while the Gateway stays alive and runnable |

  The wait covers cancel receipt, the rest of any preparation or creation call, reaping, inspection and result
  transport in one aggregate; every cleanup check and P0 stage limit stays. A `result` that arrives is discarded for the
  Host (no request is answered after EOF) but its cleanup verdict is kept for the R11 counters.
- The 31 s figure is the Gateway's own maximum, not a promise about the Host. A Host may end the Gateway's process tree
  or Job shortly after closing stdin, or without closing it; public Host release notes and source describe such
  shutdowns on Windows. That preempts the sequence and takes R10's Gateway-death path: the core, launcher and Worker end
  through the Jobs, the run lock stays when a Worker may have existed, and owner recovery (R10) may be needed before the
  next run. The design does not shorten cleanup checks, detach the core, change Host settings or leave an enclosing Job
  to avoid this. The Host smoke records each Host's version and observed shutdown behavior; reading release notes or
  source is not a local result.
- Host-visible worst case from request receipt: up to 5 s admission + 26 s + 5 s write, plus the line receipt. The
  Host smoke observes the real figure and the Hosts' own limits; nothing assumes a Host waits that long.
- Per run: Host input 1 MiB (guard), code 64 KiB and code plus input 1 MiB (core), 32 ToolCalls and one in flight
  (core), 32 downstream sends and 1 MiB downstream receive (Gateway scope), 1 MiB bridge (core), 1 MiB Worker output
  (core), 1 MiB Host response (Gateway), relay frame and total caps (R2). Each excess ends with an explicit error,
  never a truncated success; R4 lists the limit detail of each.
- `RequestScope` gains `narrow(deadline)`, which only shortens: the run's scope starts at T0 with deadline T0 + 26 s
  and is narrowed to `started` + 5 s when `started` arrives.
- `Broker::dispatch` in codemode-sandbox gains the remaining run time and returns `Option<CallOutcome>`; `None` means
  the call was abandoned by a stop, so `Sandbox::relay` records no completion and returns the timed-out outcome, and
  the stop cause of R10 (or the core's own deadline when no cause is recorded) selects the Cancel path. The Mock Broker
  always returns `Some`.

### R9. The `run_code` Host result

- Gateway checks before any core start: the R4 schema of [gateway §10.4](../../specs/gateway.md#104-tools-per-mode)
  (`code` a string, optional `input`), the input cap, and the self-Job (R2). Their refusals are
  the §10.8 Gateway results `{"codemode": {"error": <code>}}` with no `run` object.
- With a `result` frame, `run` is `{run_id, status, cleanup, error?, calls}`: `error` is the ExecutionResult error
  (`{code, stage, message, limit?}`), and each `calls` entry is the core's `{call_id, state, rpc_error_code?, error?}`
  merged with the R6 ledger fields.
- Completed with cleanup `verified`: `isError` absent; `structuredContent` = `{"value": <output.value>, "codemode":
  {"run": run}}`; `content` = output.content when it is non-empty (R5 explicit form), else one text block holding
  output.value as compact JSON; `_meta` = the Gateway origin key.
- Every other ExecutionResult: `isError: true`; one text block with the fixed message of the code;
  `structuredContent` = `{"codemode": {"error": <code>, "run": run}}`; `_meta` = the origin key. The code is
  `error.code` when present, else `Timeout` for `timed_out` and `Cancelled` for `cancelled`. No output is shown on
  failure ([ipc-protocol §4](../../specs/ipc-protocol.md#4-message-bodies-and-correlation)).
- Gateway-owned limit detail: a Gateway result with `ResourceLimitExceeded` carries `codemode.limit` =
  `{kind, observed}` with exactly those two fields, `kind` from the Gateway rows of R4 and `observed` a JSON integer
  `0..2^53-1`. It is the Gateway's field, separate from the core's `run.error`, which it never sets or overwrites. It
  appears in `run_code` results and in the G discovery results (Host operations and in-code alike, so parity holds);
  H mode results are unchanged in this change.
- A response over 1 MiB becomes the failure form with `ResourceLimitExceeded`, `codemode.limit`
  `host_response_bytes`, and the same `run` without value or content; a completed run keeps `run.error` absent. All blocks of the R4 union are expressible in both Host revisions; `structuredContent` is always an object.
- Relay without a `result`: in the pre-run phase (R3), `VerificationFailed`; in the active phase, `CleanupFailed`,
  even if no Worker was created (the Gateway cannot tell). Neither has a `run` object. The persistent refusal comes from
  the core's run lock (R10), which exists exactly when a Worker may have been created.
- The Gateway closed code list ([gateway §10.8](../../specs/gateway.md#108-results-errors-and-effect-state)) gains, for
  `run_code` only: `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`,
  `VerificationFailed`, `WorkerTerminated`, `CleanupFailed`, `RuntimeError` and `Cancelled`, each with a fixed
  message. `run_code` errors carry no `call_state`.
- The G tool `run_code` keeps its input schema; its description becomes "Runs a reviewed fixed script over the allowed
  tools in a fresh isolated Worker; any other code is refused." G still lists exactly three tools and H none of them.

### R10. Lifecycle, stop causes and the run lock

**Run lock (fail-closed across processes).** It reuses the `cleanup-uncertain*` lock family, its writer and its
refusal rule ([native-gate §9](../../specs/native-gate.md#9-implementation-and-preservation)):

- Creation: the relay core writes `.local/runs/cleanup-uncertain.relay-<RUN_ID>` (plain file, reparse not followed,
  one line `<RUN_ID>\tUnknown\t<time>\t<pid>\t<creation time>` with the writing core's process ID and
  creation time as its bound identity, no path, account or SID, synced) after the latch check, probe and prepare and before `spawn`, the first
  point at which a Worker may exist. If it cannot write it, the run is refused before Worker creation with
  `CleanupFailed`, stage `Prepared`.
- Clearing: only the core that wrote it, and only after the run's cleanup verdict is `verified` and the existing lock
  rules (`record_latch`, the CTRL_CLOSE close lock) have run. A non-verified verdict appends to the main lock as today
  and leaves the run lock; a failed deletion leaves it. Otherwise only the owner deletes it, by the recovery procedure
  below.
- What remains: Gateway death, core death and core termination at the backstop leave the run lock whenever a Worker
  may have existed. Every later relay run, `codemode run-code`, conformance call and lifecycle-fault Host then refuses
  with `CleanupFailed` before the probe, and doctor reports it. If the core dies before writing it, no Worker existed.
- Limit: while a relay run's lock exists, a run from another Gateway or from `codemode run-code` on the same root whose
  latch check observes the file is refused with `CleanupFailed`, since a live run's lock cannot be told from a dead
  one's. It is not a global mutex: the latch check comes before prepare and the lock write, so two cores already past
  their checks may overlap, as today. No P0 limit or row key changes, and recovery never relies on root-wide
  serialization. The `codemode run-code` path writes no run lock (decision 8); "CLI unchanged" means its own path and
  its C-17 behavior when no lock is present.

**Owner recovery of a run lock** (owner only; native-gate §9 states it next to the exception, and both READMEs repeat
it). Nothing in the product or tests deletes a run lock except its own core after `verified`.

1. Quiesce the root: end the Host sessions whose Gateway serves it and start no `codemode` command there; check
   `jobrun --list` and the process list for that root's `codemode` and `codemode-gateway` processes.
2. Identify the owner: run `codemode doctor --json`, which reports each run lock as `live` (a process with the lock's process
   ID and creation time exists), `ended` (none does, and the lookup succeeded) or `unproven` (a malformed or unreadable
   line, a lookup error, or anything else). doctor never deletes.
3. Establish that the task-owned descendants ended: the launcher and Worker live in the core's kill-on-close outer Job,
   so an `ended` core leaves none by contract; the owner confirms with a `residue-snapshot.ps1` observation compared
   with the last snapshot before the run when one exists, reading every read failure as unproven, not as clean.
4. Delete only that identified `cleanup-uncertain.relay-<RUN_ID>` file, and only when step 2 says `ended` and step 3
   shows no residue. A `live`, `unproven` or unidentified lock stays blocking; its age, a failed request or a missing
   Worker never authorizes deletion. Without baseline or identity evidence the state stays blocked for investigation.
   The main `cleanup-uncertain`, CTRL_CLOSE close locks and other controllers' locks keep their own rules.

**Stop causes.** The core's relay reader thread records a typed cause in its own slot and then calls the new
`control::request_cancel`. That sets a relay-stop flag that `enter(Starting | Running)` refuses exactly like a console
signal and sets the existing event so blocked waits wake. `signalled()` and `exit_if_signalled` stay console-only, so
ordinary Ctrl-C keeps its behavior and exit code. A protocol cause is recorded in the session before the stop
sequence begins. Precedence: `violation` overrides; otherwise the first recorded cause (relay or console) wins; the
core's own deadline applies only when no cause was recorded.

| Cause | Source | Before Start | Worker Cancel reason after Start | Final status and error |
|---|---|---|---|---|
| `user` | `cancel{user}` | no new Worker; a Worker already created is stopped and reaped | `user` | `cancelled` |
| `deadline` | `cancel{deadline}` | as above | `deadline` | `timed_out`; before Start with `ResourceLimitExceeded`, `limit` `prepare_time` |
| `shutdown` | `cancel{shutdown}` | as above | `shutdown` | `cancelled` |
| `relay_eof` | relay EOF or read error | as above | `shutdown` | `cancelled`; a failed `result` write is ignored |
| `violation` | `cancel{violation}`, or a malformed or unexpected Gateway frame | as above | `violation` | `failed`, `VerificationFailed` |
| own deadline | core clock, no cause recorded | existing preparation expiry | `deadline` | existing |
| console signal | console handler, no relay cause first | existing | `user` | existing |

A stop never starts another Worker: the core serves one run, and `enter(Starting)` refuses after any cause.

**Events.**

| Event | Rule |
|---|---|
| Host cancel of the active run | The Gateway cancels an in-flight downstream call (§10.8), sends `cancel{user}`, waits for `result` or core exit until the backstop, sends no Host response, then frees the slot |
| Host EOF or another session-ending event | The R8 state-dependent sequence |
| Gateway death | The self-Job ends the core; the core's kill-on-close outer Job ends the launcher and Worker; the run lock remains when a Worker may have existed |
| Core loss in the pre-run phase | `VerificationFailed`; no Worker can exist |
| Core loss in the active phase | `CleanupFailed`; the run lock remains when a Worker may have existed |
| Relay EOF or violation seen by the core | The cause table; the run's stop sequence, reaping and verdict as usual |
| Nesting failure | The core refuses before payload as today (`IsolationSetupFailed` or `PolicyNotEnforceable`); a missing self-Job refuses before any core start (R2) |

Downstream unknown states stay `outcome_unknown` without retry in every row.

### R11. Records, doctor and the nesting diagnosis

- Records ([gateway §10.11](../../specs/gateway.md#1011-local-records-and-the-host-smoke)): the per-code counters gain the
  R9 codes; nothing else from a run (no code, value, ledger or run ID) is recorded.
- Record location (amended 2026-12-11, owner decision after the first regate `cases` attempt was blocked): the Gateway
  writes its run records under `<root>/.local/gateway/records/` instead of `<root>/.local/runs/gateway/`, with the same
  names, schema, size cap, publication rules and link and reparse checks on each component of the new chain; doctor
  reads only the new location, and the fixed write-failure line names it. `.local/runs` belongs to the core: the
  conformance Host's orphan search ([native-gate §6](../../specs/native-gate.md#6-creation-and-supervision)) reports every
  directory there except the lock names as a run directory left behind and blocks the case, so a Gateway record
  directory there blocks every regate case. The orphan search and its rules are unchanged. The product moves and deletes
  nothing: before the next conformance run the owner moves the old directory itself, or moves its records (names and
  contents unchanged) and removes the verified-empty old directory, so that `.local/runs/gateway` is absent; while it
  exists, even empty, the cases stay blocked (fail-closed). No product cleanup and no orphan exception are added.
- doctor ([gateway §10.10](../../specs/gateway.md#1010-doctor)) adds whether the core executable is present at the R2 path
  and not a link. The core's `codemode doctor --json` reports each run lock's owner state (`live`, `ended`, `unproven`, R10). It still makes no downstream connection and starts no core.
- Nesting diagnosis (gateway §7 item 1, P2): the existing start hint check refuses G with
  `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`, and doctor reports the hint result. A `run_code` call is never refused on a
  per-request guess; runs in a session whose hint is not `match` are left out of G claims
  ([gateway §1](../../specs/gateway.md#1-execution-modes)).

### R12. Golden vectors

- Relay vectors: `crates/codemode-gateway/tests/vectors/relay/*.json`, each a sequence of relay frames with direction
  and the expected verdict of each side. Files are split by phase: `pre-run-*.json` (handshake: good, missing, unknown
  and different versions; malformed and oversize frames before `run`) and `active-*.json` (an invalid `run`, every
  later frame, discovery traffic with the reserved ID, every CallOutcome branch with absent versus `null`, a limit body,
  and active-phase order violations and oversize frames with the expected cancel and verdict). The Gateway reads them in `tests/relay.rs`; the core reads the same files
  through `include_str!` in `relay.rs` unit tests (the pattern the Worker uses for the cli fixtures).
- MCP vectors gain a `core` field (a scripted core peer, like the scripted synth peer) and add `run_code` cases for both
  Host revisions against normal and `--legacy-only` synth: success with a value, explicit blocks, every R9 failure
  form, discovery parity, and `ts`. Existing vectors that contain `run_code` or a definition result change
  (`25/g-discovery`, `25/g-display-and-closed`, `25/g-no-servers`, `26/g-list-downstream-error`).
- The README records the SHA-256 of each approved file; changed and new files need the owner's approval before any test
  reads them, as [gateway §10.9](../../specs/gateway.md#109-mcp-generations-and-golden-vectors) requires.

### R13. Gateway §7 dispositions and decision entries

| Item | Disposition |
|---|---|
| 1 Host error semantics | R9 (ExecutionResult in `structuredContent`, `isError` on failure); nesting diagnosis R11 |
| 2 JS error model | R5 |
| 3 TS declarations | R7 |
| 4 In-code discovery | R5 and R6 |
| 5 Concurrent bridge calls | One in flight (R4) |
| 11 Duplicate registration detection | Deferred to M4 and explicitly unresolved; synthetic smoke is no evidence of safety against it |

- decisions gains D-14 (this change's owner decisions 1–10 of the intent, each with its reason and contract location),
  and D-12 gains the rule that an off-cycle regate may also follow an owner decision recorded for a milestone change
  (D-14 item 10). [product §7](../../specs/product.md#7-development-operations) says the same.

### R14. Regate and tooling

- The `cases` precondition repeats AC-9 for both paths. `scripts/regate.ps1` `Step-Cases` adds one check right after
  the C-17 `echo` check: under `jobrun --timeout 900`,
  `cargo +1.100.1 test --locked --manifest-path crates/codemode-gateway/Cargo.toml --target x86_64-pc-windows-msvc
  --target-dir target/gateway --release --test native_g -- --ignored --exact pre_row_refusal`. That command builds the
  Release Gateway test binary from the same clean candidate the `preflight` step checked; it writes only under
  `target/gateway` and never rebuilds the core images of `build`. The test reads the owner-added profile `native-g`
  (below), sends `g-echo` and expects an `isError` result with `codemode.error` `MissingCapability`, `run.status`
  `rejected`, stage `Probed`, `calls` empty and no `started` frame, so no Worker. The check passes only
  with exit 0 and the output line `test result: ok. 1 passed`; 0 selected tests fail it. regate §3 step 4 and C-25 name
  the check. The changed script is reviewed statically and passes C-24 before any run.
- No regate-evidence-hardening fix is a prerequisite: the new images give a new key, so the old row stops matching and
  the pre-row refusal works without a same-key procedure. The existing C-08 pre-row check (not Ready, `row_matched`
  false) shows that the new key does not match; if it does match, the step stops, and no row is removed and no check is
  bypassed. Deferred with their limits
  stated: `build` does not recheck the clean tree, so the operator changes no input or evidence during the run;
  `static` gates cargo-deny on its exit status only, so its warnings are read by hand per C-23; `host-nested` runs its
  fixture directly under the reviewed wrapper's finite controls; `apply` reads the draft again after validating it, so
  the draft and evidence are reviewed independently and left untouched until `apply`. This change does not certify those
  tools as hardened.
- C-17, `post` and their expectations stay unchanged (decision 8). The frozen C-09 set gains no case; G end-to-end and
  lifecycle evidence stays outside it. The N-08 observer's fixed command list does not cover the relay path; the relay
  adds no network code, and no N-08 claim is made for it.

### R15. Native G evidence and the Host smoke

- The regate's conformance runs (fixed conformance Workers and the pre-row refusal) happen before the row, under the
  regate's own approvals. Production Native G runs (AC-12 and the AC-13 Native cases) happen only after `apply` gives
  the new row, after this PC's support conditions are rechecked, with the
  smoke Worker first. The test client is the ignored Gateway test `tests/native_g.rs`: it starts the Release-root
  Gateway executable that Cargo built for the test (`CARGO_BIN_EXE_codemode-gateway`), which relays to the Release core
  of the row, with the owner-added profile `native-g` (mode G, host `claude-code`, `record: false`) and a synth registration
  allowing `echo`, `blocks`, `fail`, `rpc-error` and `slow`. It reports the client name of host `claude-code` (an identity hint, not a claim).
- Production Native G observation sources (amendment of PR #8 review findings 2-4). `g-blocks`: the Host result's whole
  `content` array is compared as one value against a fixed literal copy of synth's five blocks (`tools.rs`
  `blocks_json`), and the `null` value check stays. `g-slow`: the tool-send count is `tool_sends` of call 0 in the run
  result; the late-reply count is `late_replies` of the Gateway record. Profile `native-g` keeps no record, so `g-slow`
  runs on its own Gateway process started with the owner-added profile `native-g-rec` (as `native-g`, with
  `record: true`). The test waits 8 s after the run result (synth answers after 7 s, and the call was sent before the
  result), closes that Gateway and requires a successful exit and a stderr, read to its end without error, that holds no
  record-publication failure line (the fixed R11 line, which says the final version was not published). It lists the records directory completely before starting that Gateway and
  again after closing it (any entry error is blocked) and requires exactly one new file whose name ends with that
  process's ID; it parses with profile `native-g-rec` and one `tools/call`, and `late_replies` is then required to be 0.
  A missing profile, an older file with the same ID, no or several new files, an unpublished final version or any read
  failure is blocked, never PASS.
- Lifecycle Native checks use `g-slow` with independent observation: process identities of the Gateway, core,
  launcher and Worker before and after, and `residue-snapshot.ps1` before and after each case. A controlled nesting
  failure is shown with fake seams only (a real injected Worker-creation failure would write the persistent latch).
  The cooperative Host cancel and EOF case first waits, within the preparation bound of 10 s, for process-presence
  evidence from one independent process query (PowerShell with errors terminating, under one absolute deadline, killed on expiry with its end
  observed within a short bound, else blocked; a failed, late, unreadable, partial or malformed query is no observation): a `codemode-synth-server.exe` that is a child of the sample's
  Gateway and a `codemode-worker.exe` absent at the sample's start whose parent chain leads to that Gateway. After a 1 s
  settle a second query must show the same Worker (PID and creation time) still present. When that is not observed in
  time, the case fails as blocked and ends its own Gateway. This is a proxy: it shows that the run reached Worker start
  with synth spawned, not that synth received the slow call (the Gateway spawns synth before negotiation and before the
  send), so Native cancel or EOF after the call was sent stays unproven. The scripted tests cover that point with their
  own limits: `host_cancel_sends_cancel_user_and_waits_for_the_result` (Host cancel after a tool call; scripted core,
  paused clock) and `session_end_timelines` (session end during a run; scripted core, paused clock) in
  `tests/run_code.rs`, and `host_cancel_then_late_reply` (Host cancel after a tool send; H mode, scripted peer) in
  `tests/results.rs`; none runs a Native Worker.
- Kill cases (Gateway or core killed mid-run) have an independently owned blocking guard. Before each kill, the test
  waits for the core's run lock (absent within the preparation bound: the sample is blocked and nothing is killed), then
  writes its own guard `.local/runs/cleanup-uncertain.ng-ctl-<n>` synchronously before the kill; if that write fails it
  kills nothing and fails with `CleanupFailed`. The guard follows the lifecycle-fault controller rules:
  - it deletes only its own guard, and only when the sample's after-snapshot was taken and shows no residue;
  - a failed or partial snapshot, residue, or a sample it cannot tie to its run keeps the guard (sample blocked);
  - at the end it appends Failed and Unknown samples to the main lock with the existing `fold` rule before deleting any
    guard; if that append fails it deletes nothing and exits non-zero with `CleanupFailed`;
  - a controller crash leaves its guards in place, so the blocking state is never lost.
  Snapshot comparison accounts for the expected entries one by one: the killed run's
  `cleanup-uncertain.relay-<RUN_ID>`, its run directory `<RUN_ID>` holding only `deny-list.txt` (the by-design residue
  of a killed core, as with the last sample of the regate `lifecycle` step), and the sample's own `ng-ctl-<n>` guard are
  named and checked to exist; any other lock change, and any other entry change, is a difference. The run lock of a
  killed core stays until the owner recovers it (R10), so each kill sample is followed by owner recovery before the
  next: after the owner deletes the locks, one conformance smoke must report `stale_runs_removed` equal to exactly that
  run directory (empty after the cooperative outcome of pair (a) below), and a fresh snapshot must equal the sample's before-snapshot outside the time field; anything else
  blocks the next sample. After a kill sample, a restarted
  Gateway's `run_code` and a `codemode run-code` C-17 `echo` must both be refused with `CleanupFailed` before any
  Worker.
- Host shutdown pairs (kill cases with the same guard): the test, acting as the Host, (a) closes the Gateway's stdin and
  ends the Gateway's process tree promptly after, and (b) ends the tree without closing stdin. Expected for (b): R10's
  Gateway-death path, all task-owned descendants gone, the run lock kept when a Worker may have existed. In (a) the EOF
  starts R8's cooperative end, which races the tree termination, so exactly one of two outcomes is accepted: the
  Gateway-death path as in (b), with the kill-sample expected entries; or the cooperative end finished first, so the
  core cleared its own run lock after `verified` (R10), the run lock and the run directory are both absent, the main
  lock gained no line, and the sample's guard is the only expected entry. Either way all task-owned descendants are
  gone, every other entry is unchanged, the restarted-path refusals still hold, and the test reports which outcome it
  observed. The 31 s aggregate of R8 is asserted only in the cooperative-EOF fake-clock cases.
- Host smoke (decision 2): each Host in G with a session-scoped registration, passing one R1 fixture as LF text verbatim
  and one non-fixture text. Recorded in ignored evidence: negotiated revision, result shape, observed duration, the
  Host's time limit and cancellation behavior. Nothing is claimed for unobserved combinations.

### Reuse

| Need | Reused | Not reused, and why |
|---|---|---|
| Core relay framing and JSON | `codemode-protocol` `FrameReader`, `write_frame`, `parse` | — |
| Core run path | `run_code.rs` `execute_on`, `settle`, `record_latch`, `result_json`; `Sandbox::run_bridged`; `HostSession` | — |
| Core per-call relay | The `Broker` trait with a relay implementation | The Mock Broker stays CLI-only (decision 8) |
| Fixture hashes | `codemode_sandbox::windows::gate::sha256` (BCrypt) | No new hash crate |
| Cancellation into the run | The console-control flag and event of `windows::control` | No second wake mechanism |
| Gateway child start and Job | synth's start checks, `Launch` seam and self-Job | rmcp child transport (as in change 1) |
| Gateway discovery | `tools.rs` `search`, `definition`, `current_tools`, `data_result`, `sanitize` | Re-entering the MCP handler; a parallel authorizer |
| Gateway results | `result.rs` `gateway_result`, `send_code`, the variant mapping of `present_call` | — |
| Budgets and admission | `RequestScope`, guard admission and cancel | — |
| Vectors and test roots | The vector format and README process; `lifecycle.rs` test roots | A schema validator crate |
| Native observation | `residue-snapshot.ps1`; `jobrun` | A new observer |
| Gateway-to-core types | — | The protocol crate in the Gateway (decision 9) |

### Settled choices (the owner may change them at approval)

- Shutdown with an active run waits for the core until the backstop (R8) instead of keeping the 5 s bound and letting
  the self-Job kill the core mid-reap. This keeps a cooperative EOF (stdin closed, Gateway left running) off the
  Host-death path; a Host that ends the Gateway's tree takes that path anyway (R8).
- Fail-closed after a lost core is the persistent run lock (R10), not a Gateway-process latch, which would end with the
  Gateway and lose the refusal.
- Content blocks come only from `tools.result` with the Worker-remembered identity (R5); an object of the same shape
  built in JS or returned by a tool stays ordinary JSON.
- The Gateway pre-row refusal is checked inside the regate `cases` step (R14), as approved AC-9 requires.
- The announced set is the allow list plus the reserved pairs, so the Worker path cannot reach `decide` with an
  unallowed pair except through a forged core; Gateway tests forge one to show `decide` still runs.

## Acceptance criteria and assertions

Gateway tests live under `crates/codemode-gateway/tests/`; core tests are unit tests in the named source file unless a
path is given. Every JS string in tests is self-authored and fixed in the source.

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC-1 Dependencies and execution inputs | `lockcmp.mjs` and `featcmp.mjs` against `a9b6145`; C-06; C-23 on both locks; `git diff a9b6145` of both locks, `.cargo` and `rust-toolchain.toml`; the plan's input gate before the first build | Both workspaces' third-party inputs (locks, resolved features, `.cargo`, toolchain, build scripts and proc-macros of dependencies) and the own-source change set | No third-party source, feature or build-input change; C-06 crate-name set unchanged; own-source changes are those of this approved spec, approved before the first build of them; any third-party change reviewed and approved before it is built | Compiling a changed input before its approval |
| AC-2 IPC version | `codemode-protocol/tests/wire_contract.rs` (C-03); `session.rs` units | Every v2 message; reserved-ID ToolCall and discovery JSON ToolResult; each CallOutcome branch with absent and `null` fields; a limit body; v1 envelope and v1 Hello; a second ToolCall in flight; bad base64 | Round trips equal; v1 and mismatches `VerificationFailed` before Start; in-flight second call `VerificationFailed`; no new kind | Absent read as `null`; a discovery-specific frame |
| AC-3 Relay handshake and phases | `codemode-cli/src/relay.rs` units (fake backend); `tests/relay.rs`; ignored `tests/relay_exe.rs` | `pre-run-*` vectors (missing, unknown, different `relay_version`; malformed, oversize and out-of-order frames before `run`); `active-*` vectors (invalid `run`, malformed or out-of-order frames during a run); both executables in a test root | Same verdict per vector on both sides; handshake between executables; pre-run faults: core terminated, `VerificationFailed`, 0 latch, probe, prepare and spawn calls; invalid `run`: `rejected` `result` with 0 backend calls; active faults: `cancel{violation}`, drain, `VerificationFailed`, no termination before the backstop | A Worker before `run` is accepted; the zero-backend claim on an active-phase fault |
| AC-4 Authorization and call state | `tests/run_code.rs`, `tests/settings.rs`, `relay.rs`, `session.rs`, `supervisor.rs` and cli `broker.rs` units, `js.rs` units | Forged `tool_call` outside the allow list; unknown and denied describe targets in-code and on the Host; alias and explicit reserved calls; unknown reserved name; settings with the reserved ID; calls outside `announced`; search results naming unannounced tools; `relay::authorized_call_not_dispatched_by_gateway` (Gateway answers `not_dispatched` `ServerUnavailable` for an announced pair); `session::forwarded_call_accepts_not_dispatched`, `session::dispatched_call_still_rejects_not_dispatched` | Every relayed call hits `decide`; denials `not_dispatched` `AuthorizationDenied` with 0 downstream sends; denied describe returns the Host `isError` result in-code, not a throw; the authorized `not_dispatched` call is a `ToolCallError` and the run `completed`; R6 transitions; collision refused at start; `announced` fixed before the run | `VerificationFailed` for a Gateway `not_dispatched`; a send reported `not_dispatched`; `announced` widened from search |
| AC-5 Execution scope | `relay.rs` units; `relay_fixtures_match_reviewed_files` | A non-fixture; each listed fixture (LF-normalized); the list | Non-fixture `rejected` `InvalidRequest` `Validated` with 0 `prepare`, `spawn`; hashes equal the files; `g-discover` listed by ID; `run-code` unrestricted (R1 A) | A fixture that reads input or builds code |
| AC-6 Preservation | `js.rs` units, `wire_contract.rs`, `tests/generations.rs` with approved vectors, `tests/run_code.rs` | `blocks`, `fail`, `rpc-error` (-32000, -32002), `scalar`, `forge`, `input-required`, `task` through a scripted core; four revision combinations; in-code search, definition and `ts`; an ordinary object with the same enumerable properties as a `tools.result` value, built in JS and returned by a tool (`js::ordinary_object_stays_json`) | Blocks, order, `_meta`, `structuredContent` (also `null`), `isError` and the RPC branch JSON-equal to synth on the Worker path and in explicit Host output; in-code discovery equals the Host result minus `resultType`; approved hashes recorded; the ordinary object stays JSON in `value` with `content: []` | Silent conversion; downstream RPC text or canary in Worker, Host output or records |
| AC-7 Host and JS errors | `tests/run_code.rs`, `js.rs` units, `relay.rs` units | Each run status and code; each CallOutcome branch; every R4 limit path; discovery validation, denial, metadata failure before and after a send (`describe_metadata_failure_after_send`), `isError`, size, cancellation; core bridge exhaustion (`relay::bridge_bytes_limit_reaches_result` and a scripted-core Host case); Worker `main::result_not_encodable_has_limit`; stdout and stderr pump overflow (`windows::drain_counts_stream`); a valid frame header whose declared cost exceeds the remaining stdout budget with no body supplied (`codec::declared_cost_refusal_reads_no_body`); a frame header over 1 MiB; code over 64 KiB and code plus input over 1 MiB; a Host response over 1 MiB on a completed run; discovery send exhaustion and receive overflow on the Host and in-code; schema cases for `limit` with each allowed code and refused with any other | R9 forms; R5 error table with `limit` and `observed` on every R4 path; bridge exhaustion: `failed`, `ResourceLimitExceeded`, `limit` `bridge_bytes` in `run.error` of the Host result; code caps stay `InvalidRequest` with `code_bytes` or `request_bytes`; stdout and stderr give distinct kinds; the declared-cost refusal is immediate, reports `worker_stdout_declared_bytes` and its read counter excludes the unread body; the Host response case has `codemode.limit` `host_response_bytes` with `run.error` absent; discovery limits equal on the Host and in-code; ledger keeps route, metadata and tool sends apart; no retry | A post-send failure labelled `not_dispatched`; a limit error without its detail; a retry |
| AC-8 Budgets and deadlines | `tests/budgets.rs`, `tests/run_code.rs` (paused Tokio clock), `relay.rs` units, `policy_contract.rs` (C-04) | 33 and 34 work requests during a run; Host input and output at 1 MiB and above; downstream receive at 1 MiB and above; 32 and 33 ToolCalls mixing discovery; send exhaustion by pagination; bridge bytes with duplicated JSON; two in flight; code of 64 KiB and 64 KiB + 1; code plus input over 1 MiB; scripted core timings: `cancel` at T0 + 10 s without `started`, EOF at T0 + 9 s with `started` at T0 + 9.5 s and `result` at T0 + 20 s, EOF at T0 + 12 s during inspection with `result` at T0 + 25.5 s, and the same with no `result` | Explicit errors at each boundary, exact boundaries pass; Gateway downstream waits end at `started` + 5 s; late `result` before T0 + 26 s accepted, then §10.6 within 5 s; no `result`: core terminated at T0 + 26 s, `CleanupFailed`, then §10.6; the same sequence for a guard fatal error; `dispatch` receives the remaining time | A truncated success; a nested admission, deadline or counter reset; a Gateway kill before the backstop in the active phase |
| AC-9 Fail-closed without a row | `relay.rs` and `run_code.rs` units (fake backend `gate_row` none); regate precondition (R14) | Both paths with a listed fixture and no matching row | `rejected` `MissingCapability` `Probed`, 0 `spawn` | Any Worker |
| AC-10 Checks | AGENTS.md commands for both workspaces; C-02–C-07, C-10–C-13, C-16, C-18, C-20; C-09 regression set; counter tests | Branch head and the final candidate | All exit 0; frozen set `matched`; denial and empty-search paths assert counters | `--no-verify`; weakened checks |
| AC-11 Regate | `scripts/regate.ps1` steps (C-24, C-25, C-26) | Final Release candidate | Regate §3 order: `preflight`, `build`, `static`, `cases` with both pre-row refusals (C-17 `echo` and `native_g::pre_row_refusal`, 1 test passed), `lifecycle`, `n08` (C-26), `host-nested` for both Hosts, the owner elevated and Ctrl-C steps, `draft`, independent review by a reviewer other than the lead, owner UI approval naming the draft SHA-256, `apply` with a wrong `-DraftSha256` refused and the table unchanged, `apply` with the approved value, C-08 Ready and `row_matched`, `post` with C-17 unchanged; each mandatory step PASS in `state.json` | Row approval before review; running the changed script before its static review and C-24; `drive-change` without its own approval |
| AC-12 Native G end to end | Ignored `tests/native_g.rs` `fixed_fixtures_end_to_end` (R15) | Each R1 fixture through the Release Gateway | The R1 table and R9 forms; cleanup `verified` except where R1 says otherwise; synthetic tools only; `g-blocks`'s whole `content` array equal to the fixed literal; `g-slow`'s tool-send and late-reply counts from the R15 sources | Running outside R1; adding a C-09 case |
| AC-13 Lifecycle | `tests/lifecycle.rs` and `tests/run_code.rs` with fake core seams; `relay.rs` units for the cause table; ignored `relay_exe.rs` `run_lock_refuses_after_restart`; ignored `native_g.rs` lifecycle and kill cases (R15) | Host cancel and EOF during a run (the Native cooperative case first observes process presence of the sample's synth and Worker, within a bound, else blocked; it does not prove the slow call was sent) and during a discovery wait; each R10 cause before and after Start, with a console Ctrl-C control; Gateway killed; core lost before and after Worker start; relay closed; a planted run lock, then a fresh Gateway `run_code` and `codemode run-code`; run-lock write failure; `latch::relay_owner_state` fake lookups (live owner, malformed line, lookup error, ended owner); Host shutdown pairs (EOF then prompt tree termination, termination without EOF); self-Job failure; core-side nesting refusal seam | R10 cause table (status, error, Cancel reason, `violation` recorded before cleanup); console Ctrl-C unchanged; run lock written before `spawn`, deleted only after `verified`, kept otherwise; both paths refused `CleanupFailed` before probe after a restart; write failure refuses before Worker; doctor reports `live` or `unproven` for an active or unproven owner, so the procedure refuses deletion, and `ended` only for an ended identity; Host shutdown pair (b) takes the Gateway-death path with the run lock kept, and pair (a) takes either that path or R15's cooperative outcome (run lock and run directory absent, the guard the only added entry); all task-owned descendants gone within the R8 bounds; no Worker after a stop; `outcome_unknown` kept without retry | A remaining process; a retried call; a second Worker after a stop; a refusal lost on restart |
| AC-14 Host smoke | Owner-run R15 smoke | Both Hosts in G | Observations in ignored evidence | Real servers; Host settings changes; claims for unobserved combinations |
| AC-15 Contracts | Document review; linkcheck; doc-tokens; pre-commit hook | Changed contracts and READMEs | Contracts changed below and both READMEs describe what was built and deferred | Machine data in tracked text |
| AC-16 Record location | `tests/record.rs`, `tests/doctor.rs`, `tests/lifecycle.rs` `record_failures_print_one_line_and_a_later_version_recovers` | Record publication and the doctor scan; a record planted under `.local/runs/gateway/`; a failure injected on a component of the new chain | Records are written and read only under `.local/gateway/records/`, with the link and reparse checks on each component; the planted record is neither read nor moved nor deleted; nothing is created under `.local/runs/`; the injected failure prints the fixed line once and a later version recovers | Writing or reading records under `.local/runs/`; moving or deleting existing records |

## Contracts changed

- [gateway](../../specs/gateway.md): header and §10 intro (run_code available for reviewed fixtures; §11 binds it); §1 G
  row (execution limited to reviewed fixed fixtures); §3 (R8 composition, the backstop and the Host-visible bound); §5 M2
  row; §7 second-change disposition table (R13); §10.1 (children are synth and the core); §10.2 (reserved ID refused);
  §10.4 (`run_code` points to §11, `ts` in definitions, new description); §10.6 (core start; shutdown with an active
  run bounded at 31 s only while the Gateway stays alive, Host tree termination taking the Gateway-death path, R8);
  §10.8 (`run_code` codes, the Gateway-owned `codemode.limit`); §10.9 (relay vectors, `core` field); §10.10 (core
  presence; records read from `.local/gateway/records/`); §10.11 (counters; the record location `.local/gateway/records/`, R11; the Host smoke records each Host's version and shutdown behavior).
  A new §11 holds R1–R12 as the binding relay contract.
- [ipc-protocol](../../specs/ipc-protocol.md): title and source line (v2); §2 (version 2, one in flight, v1 refused); §4
  (McpToolResult any-JSON `structuredContent`, the `response_received` error branch, the ErrorBody `limit`, the reserved
  ID and its accounting); §5 (the four call error codes, where they may appear).
- [run-code](../../specs/run-code.md): header scope (C-17's 7 plus R1's relay fixtures); §2 (the `relay` entry and its
  validation order); §3 (R5); §4 (reserved pairs denied); §5 (`Broker::dispatch` remaining time and `None`, the relay
  broker, `request_cancel`); §6 (R1 table); §7 (canonical LF text; the N-08 observer gap).
- [conformance](../../specs/conformance.md): §6 C-03, C-04 and C-12 assertions for R4, R6, R8, R10 and the relay; C-25 names
  the Gateway pre-row refusal; [regate §3](../../specs/regate.md#3-steps) step 4 adds it (R14).
- [workspace §2](../../specs/workspace.md#2-cargo-and-package-boundaries): the public commands are `run-code --code FILE` and
  `relay`, both sending only P0 javascript. Dependency boundaries are unchanged.
- [workspace §3](../../specs/workspace.md#3-git-settings-and-evidence): the Gateway run records live under
  `.local/gateway/records/` (R11).
- [decisions](../../specs/decisions.md): D-14 and the D-12 addition (R13); [product](../../specs/product.md) §3 stage 3 (second
  change scope) and §7 (off-cycle regate by recorded owner decision).
- README.md and README.ko.md: current status, the fixed execution scope, Busy during a run, `MissingCapability` without a
  row, the measurement limits (no token or round-trip claim), the limitation that a Host ending the Gateway during a
  run can leave a run lock that blocks every run until owner recovery, and the R10 owner recovery procedure.
- [native-gate](../../specs/native-gate.md) §9 reclamation lock: a third named deletion exception, the relay core's own
  `cleanup-uncertain.relay-<RUN_ID>` after `verified` (R10), with the owner recovery procedure of R10 next to it, and the
  controller exception widened to the `native_g` kill guard `cleanup-uncertain.ng-ctl-<n>` (R15); §6 gains the run
  lock's creation point and its bound identity. The row key still excludes the
  parent Job ([D-4](../../specs/decisions.md#d-4)), and §2 nesting and §6 supervision otherwise apply as written. AGENTS.md
  is unchanged.

## Preservation

- P0 values, the gate row key, the isolation policy, the Worker dependency set (C-06) and both locks are unchanged
  (AC-1). The frozen C-09 regression set stays `matched` (AC-10, AC-11).
- `codemode run-code`, the Mock Broker and its registration file, C-17, the 7 fixtures and their expectations, and the
  regate `post` step are unchanged as their own path and when no lock is present; a live or stale relay run lock
  refuses them like any `cleanup-uncertain*` lock (R10); `deny` still reads `ToolCallError` and `AuthorizationDenied` (AC-11 `post`).
- H mode, the guard, admission, `decide`, synth, Host identity, hints, records outside R11 and every Gateway route
  other than `run_code` and the definition `ts` field keep their vectors and tests (`cargo test @gw`).
- The Gateway still depends on no core crate, and protocol and the Worker gain no MCP, sandbox or credential dependency.

## Open decisions

None. The content-return form (R5, `tools.result`) and the place of the Gateway pre-row refusal (R14, inside `cases`)
are settled design choices; the plan records the rejected alternatives.

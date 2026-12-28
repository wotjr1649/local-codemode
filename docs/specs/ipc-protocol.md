# IPC v3, run state and result contract

- Source: the pure contract implemented in `codemode-protocol` (IPC version 3: one Worker serves several runs) and the sandbox policy. The codec checks ([C-03](conformance.md#c-03), including the conformance profile), the policy check ([C-04](conformance.md#c-04)) and the frame memory regression ([C-11](conformance.md#c-11)) verify this contract.
- This document owns the format of Worker frames, messages, the states of Workers and runs, errors, and the limit values. [native-gate](native-gate.md) owns the Windows pipe layout and Ready observation, [native-gate §6](native-gate.md#6-creation-and-supervision) owns Native creation, supervision and the run lock, [gateway](gateway.md) owns the relay between the Gateway and the core, admission and the Gateway's budgets and external call handling, and [conformance](conformance.md) owns the conformance cases and commands. The decision background is in [decisions](decisions.md).
- Proof scope: the Native gate judges the OS enforcement of the P0 values, the Ready and Reaped conditions and Job-based enforcement. The product credits the capabilities from each Worker's own observations and the check before each Start, with no stored acceptance row ([native-gate §4](native-gate.md#4-capability-acceptance)), and the conformance run's evidence (N-01–N-09) covers only the combination it observed. Native evidence for JavaScript payloads and ToolCall relay covers the 7 fixed fixtures ([run-code §6](run-code.md#6-fixed-fixtures-and-expectations)) and the relay fixtures ([gateway §11.1](gateway.md#111-execution-scope-and-fixtures), [conformance §10](conformance.md#10-release-run-on-the-release-bytes)) and the owner-authorized Host smoke of P3; it does not cover other code. The Gateway's handling of the calls of registered MCP servers ([gateway §10](gateway.md#10-m2-first-change-synthetic-gateway-contract), [§13](gateway.md#13-m4-first-change-microsoft-learn-read-only-connection)) is proved by its synthetic tests only; no Native evidence covers a registered server's calls. Verdicts are kept in the evidence record. In the current implementation, the pipe and process binding is per Worker ([native-gate](native-gate.md)); inside a Worker the run ID is the Worker's claim, which protects against mistakes and not against a broken-out script, only the code of a JSON-RPC error remains in the call report, and a ToolCall dropped in a race with cancellation does not appear in `calls`. Fake backend results are not OS evidence.

## Scripts of an app's own session

The [app script engine](gateway.md#app-script-engine) keeps the wire format and every limit of section 3. It announces the one pair `app/call`. The arguments carry the number of the app's tool, its input as JSON text and the output made so far. The Gateway maps the number to the tool list of that script and keeps the session, script and call outside the Worker. Answers travel as JSON text in `structuredContent`. Each call of the app, each batch of output and the end of the script count toward the 128 calls and the byte limits.

## 1. Run state

`codemode run-code` and conformance use one Worker per run, and the table holds as written. On the relay path ([gateway §11](gateway.md#11-m2-second-change-run_code-relay-contract)) one Worker serves several runs: the states up to Ready, and Reaped, belong to the Worker; each run goes from Ready through Running and Stopping to its own result.

| State | Allowed effects | Next state/failure |
|---|---|---|
| Validated | Validate the Host request and budget, issue the run ID | Probed / refusal |
| Probed | Check OS/layer/capabilities | Prepared / refusal |
| Prepared | Prepare policy, pipe and dedicated resources, build restrictions | Bootstrapping / cleanup |
| Bootstrapping | Create only the fixed Worker, apply Native restrictions and supervision | Ready / termination, cleanup |
| Ready | The Host verifies the real layer and restrictions; properties that cannot be observed on each Worker, such as inheritance and the dedicated channel, are verified by checking against the [D-4](decisions.md#d-4) row | Running / termination, cleanup |
| Running | From this point, delivery of generated code/input and Broker requests are possible | Stopping |
| Stopping | No new calls; end execution and collect the states of calls in progress | Reaped / CleanupFailed |
| Reaped | Confirm that the process is gone and handles/dedicated resources are reclaimed | Final result once |

Hello/Ready sent by the Worker only confirm version and liveness. The Host settles the Ready condition by its own OS observation, and properties that cannot be observed on each Worker are replaced by the [D-4](decisions.md#d-4) row and a check against it at run time. Before Ready, no code, real tool input or credentials may be sent. A Worker that serves one run must not report final success before Reaped is confirmed.

### A Worker with several runs

One core, one launcher and one Worker form a set, and a Worker serves one Gateway session. Each run gets a fresh JavaScript Runtime, Context and thread; runtimes share nothing but the frame writer and reader. The token, mitigation, Job limits and access scan are checked once, before the Worker's first Start. Before every Start the core checks again that no lock blocks ([native-gate §6](native-gate.md#6-creation-and-supervision)), that the drive letters of the probe are unchanged, that the outer Job holds exactly launcher and Worker, and that the Worker lives.

A run is `completed` when its Result and its `Closed` have arrived. This says that the script ended and its Runtime was closed, by the Worker's own word; it is no proof by the OS. Its `cleanup` is `deferred`: the Worker lives on, or its end has not been checked yet. No answer waits for the Worker's cleanup, and a later cleanup that is not verified changes no result already given; the lock decides whether new runs start.

A **closing** Worker takes no new run. The core announces it, the Worker's other scripts go on, and the set ends when the last of them has ended.

| Closing event | How it is seen |
|---|---|
| An engine error or an unclassified error, a caught panic included | `reusable: false` in `Closed`, or no `Closed` |
| A script stopped at its heap mark (§3) | `reusable: false` in `Closed` |
| A script does not react, or is at the hard heap ceiling | No `Closed` within 1 s of the run's Result, Error or Cancel |
| 60 minutes since Ready | Core clock |
| Half of the Worker's CPU limit used | Job accounting |
| 10 minutes without a script | Core clock; the Worker then ends |

Some built-in operations never reach the engine's interrupt, and Windows has no safe way to end one thread. The Worker therefore reads each script thread's CPU time once a second, and at the watch value of §3 it reports `js_time` for that run itself and leaves the thread. The run is answered at once; the Worker is closing.

A script at the hard heap ceiling (§3), or with an engine block that Windows refuses, is abandoned alone. The Worker reports `js_heap` for that run, sends no `Closed` and leaves the thread parked, with its heap, until the Worker ends; the other scripts go on and the Worker is closing. When it is the last script not abandoned, the Worker ends at once.

A Worker is **ended at once** by a protocol violation, a changed drive letter set, the end of the Worker process or an OS limit of the Worker. Each open run of it is `failed`: the run that caused a violation, when known, and every run after a drive change with `VerificationFailed`; the others with `ResourceLimitExceeded` `cpu_time` when the Worker reached its CPU limit, else with `WorkerTerminated` "the shared Worker ended". Their sent calls are `outcome_unknown` and are never retried. Other Workers are not touched, except that every core sees a drive change. A Cancel of one run concerns that run only.

## 2. Frames and envelope

A frame is a 4-byte big-endian length followed by UTF-8 JSON of that length. A buffer is allocated only after the maximum length is validated. Duplicate object keys, unknown fields/messages, malformed UTF-8, incomplete/oversized frames, excess depth, version mismatch, out-of-order messages, duplicate request IDs and a run ID that is not open are refused. Besides the length limit, JSON depth is 32, and cumulative received bytes are also limited. The state transition is checked after each message is processed.

The common envelope is `version=3`, `run_id`, `seq`, `kind`, `body`. A frame with any other version, in the envelope or in Hello, is `VerificationFailed` and ends the Worker before a Start. `seq` starts at 0 and increases by exactly 1 per run and per sending direction, so order is strict inside a run and free between runs. A frame is written whole. The JSON depth of 32 applies to the whole frame, including the envelope. The messages are Worker `Hello`, Host `Start`, Worker `ToolCall`/`Result`/`Closed`, Host `ToolResult`/`Cancel` and bidirectional `Error`.

- One pipe pair serves one Worker. The core makes a `worker_id` (same form as a run ID) for the process argument, the run directory, the lock and Hello. Hello is sent once, with the `worker_id` as `run_id` and `seq` 0. Every other frame carries the `run_id` of its run.
- Start, after Ready, opens a run ID that this Worker has not seen; at most the scripts of §3 are open at once.
- The Worker's messages of a run are ToolCalls, then at most one Result or Error, then `Closed`, which is the last frame of the run. After a Cancel it sends only `Closed`.
- A run takes one Start, ToolResult messages for the call_ids it awaits and at most one Cancel from the Host.
- In the Native gate stage (M0) ToolCall is prohibited, and receiving one is `VerificationFailed`. In `run-code` ([run-code](run-code.md)) and the relay path, a run has at most 8 open calls (sent and not completed) and 128 calls. The Worker refuses the 129th itself, which ends the run with `ResourceLimitExceeded` `tool_calls`. Every ToolCall sent counts, also one the Host refuses or answers itself; a call the Worker refuses sends nothing.
- **Violations** end the Worker: a run ID never opened, any frame after `Closed`, a second Result or Error, a wrong `seq`, a ninth open run or open call, an unknown or repeated call ID, a run over its output limit. Frames that can cross are allowed: a ToolCall, Result or Error sent before the Cancel arrived is counted and dropped, and one late `Closed` of a script that did not react is taken.
- The Worker drops a ToolResult or Cancel for a run it has ended; one for a run never opened ends the Worker.
- The core keeps one session per run: its calls, bridge bytes, output bytes and frames are counted there. Every frame belongs to an open run, so the Worker's total output is bounded by its runs. Bytes not yet decoded are bounded by a queue of 1 MiB, which makes the Worker wait. stderr is bounded at 1 MiB per Worker.
- The Worker exits when its stdin closes; the core ends an idle or finished Worker this way before the stop sequence. Cleanup after a Host crash does not rely on IPC EOF alone.

Call IDs are unique within a run and consume limits and queue. Responses, EOF or truncated frames after termination are not interpreted as success.

## 3. P0 limits

The following values are the product profile and the profile of `codemode run-code` and conformance (the [D-4](decisions.md#d-4) test policy), both with the profile id `P0`. They are not a performance guarantee or a claim that the SDK provides the feature. The Native results of earlier values credit nothing for new ones. [native-gate](native-gate.md) defines the enforcement means based on source/API, [conformance](conformance.md) defines the fixed Worker tests, and the Native gate verifies the real enforcement. If enforcement is impossible, the gate does not pass. Changing a value requires a profile revision and re-review of the related evidence. The model/Worker cannot raise a value or change it to 0/unlimited; only `timeout_seconds` is chosen per run, inside its range.

| Item | Product (relay path) | `run-code`, conformance | Enforcement/verdict |
|---|---:|---:|---|
| Generated code | 64 KiB | 64 KiB | Host validates before Start |
| One frame | 1 MiB | 1 MiB | Checked before allocation by the decoders on both sides |
| Cumulative run input | 1 MiB | 1 MiB | Code + initial data; bridge inflow is a separate total |
| Cumulative result/diagnostics and bridge responses | 1 MiB each / run | 1 MiB each / run | The Host counts from the raw received amount and fails at once on excess; never succeeds by truncating. The ToolCall frames of a run, queued and sent, and its console text count against its output; the call that would pass it rejects with `argument_bytes`, and the console line that would pass it ends the run with `worker_result_bytes`. 8 KiB stay reserved for the run's end |
| Run wall time | `timeout_seconds`: 1 to 3600, default 120 | 20 s | Host monotonic supervision from Start time; includes MCP waits |
| Preparation / termination check | 30 s / 5 s | 10 s / 5 s | Separate monotonic deadlines, preparation per Worker; on excess, failure/residual check |
| Cancel answer | 1 s | 1 s | After it the script counts as not reacting (§1) or the Worker is stopped |
| Worker process memory | 1024 MiB | 128 MiB | Windows' enforceable process commit metric (the per-process commit limit of the outer Job); distinct from Working Set measurement |
| JS heap per script | mark 64 MiB, ceiling 96 MiB | mark 64 MiB, ceiling 96 MiB | The Worker's own allocator counts each Runtime's blocks; the engine's memory limit is off. At the mark the script is stopped with `ResourceLimitExceeded` `js_heap` and the Worker closes. At the ceiling, also by one request or by a block Windows refuses, the script is abandoned alone with `js_heap` and the Worker closes (§1); the allocator never returns NULL to the engine |
| JS stack per script | 256 KiB | 256 KiB | Engine stack limit |
| Engine time per script | 4 s; watch at 6 s | 4 s; watch at 6 s | CPU time of the script's thread: the engine interrupt stops it with `ResourceLimitExceeded` `js_time`; the watch reports a script that no interrupt reaches |
| Worker CPU time | 240 s user time per Worker | none | A per-process user time limit on the Worker-only Job; at half of it the Worker closes, at the limit the OS ends it (`cpu_time`). The `budget-cpu` test policy sets 2 s |
| Worker life | 60 min since Ready, 10 min idle | one run | Core clock (§1). Independently the Worker ends itself 7,260 s after its process start ([native-gate §9](native-gate.md#9-implementation-and-preservation)) |
| Worker process count | 1 | 1 | The OS limits creation with 1 active process in the Worker-only Job (the outer Job's active-process limit of 2 is supplementary); indirect creation is blocked separately |
| Tool calls per run, open at once | 128, 8 | 128, 8 | Worker and Host; the M0 and `conformance` profiles allow none |
| Scripts at once in one Worker | 8 | 1 | Enforced by the core and the Gateway |
| Workers of one session | 8 | 1 | Enforced by the Gateway; each core has one Worker. Only the conformance-only test policy of native-gate `concurrent-isolation` allows 2 Workers ([D-6](decisions.md#d-6)) |

The two numbers of scripts per Worker and Workers per session have their one home in this table; the relay vector `limits.json` holds them, and each side's test compares its constant with it. The heap values of the scripts of one Worker do not add up to less than its process limit: scripts that are heavy at once can pass it, and the Worker then ends with all its runs ([D-21](decisions.md#d-21)).

Slow transfers on idle IPC also cannot exceed the preparation/run deadlines. Endless frames, small logs and notifications also consume the totals and time. Host/downstream bridge memory is bounded by finite queue, frame and result limits, and is not claimed to be included in the Worker's process limit. A single process's limits do not guarantee global concurrency across several Host processes or external server memory. The Gateway's admission, waiting queue and time bounds are in [gateway](gateway.md). The Host heap amplification of decoding a 1 MiB frame, measured when the frame codec was implemented, was at most about x16.5 by retained capacity (excluding allocator overhead and decode copies). P0 sets no node-count limit, includes this amplification in the Host bridge memory plan, and keeps it below x24 with the measurement regression check ([C-11](conformance.md#c-11)).

## 4. Message bodies and correlation

`run_id` (and `worker_id`) is 32 lowercase hex characters of a 128-bit random number generated by the Host, and `seq` and `call_id` are JSON integers `0..2^32-1`. The Worker increments call_id from 0 and never rewinds or reuses it. server_id/tool_id are UTF-8 strings of 1–128 bytes each, bound to the trusted settings, and control characters are not allowed. JSON values follow the depth/byte budgets above. All fields below are required, and extra fields are refused. In enum branches only the stated fields are allowed.

| kind / direction | body contract |
|---|---|
| Hello / W→H | `{protocol_version:3, worker_build_id:string}`. The build ID is a diagnostic value of at most 64 ASCII characters and does not replace checking the real binary hash |
| Start / H→W | `{profile_id:"P0"|"conformance", payload:Payload}`. `conformance` is the [D-4](decisions.md#d-4) test policy and allows only native_fixture. Payload is `{kind:"native_fixture", fixture_id:string, input:Json}` or the later `{kind:"javascript", code:string, input:Json}`. fixture_id may only be an ID of at most 64 ASCII characters from the reviewed fixed own-Worker manifest; no arbitrary execution images/paths/commands. M0 refuses javascript. P0 `run-code` and the relay path allow javascript (`conformance` still refuses it); a Worker that runs a script takes no fixture beside it |
| ToolCall / W→H | `{call_id:u32, server_id:string, tool_id:string, arguments:JsonObject}` |
| ToolResult / H→W | `{call_id:u32, outcome:CallOutcome}`. CallOutcome is `{status:"response_received", result:McpToolResult}`, `{status:"response_received", rpc_error:{...}}` (below), `{status:"response_received", error:ErrorBody}` for a complete reply that cannot be presented (`UnsupportedFeature` for additional-input, task or undecodable replies; `ProtocolError` for a forged origin key) or `{status:"not_dispatched"\|"outcome_unknown", error:ErrorBody}` |
| Result / W→H | `{output:{value:Json, content:ContentBlock[]}}`. Pure computation without console text has an empty content array. Content is non-empty only when the run wrote console text (one text block, first; [run-code §3](run-code.md#3-worker-js-surface-rquickjs)) or the completion value is an object `tools.result` returned ([gateway §11.5](gateway.md#115-worker-js-surface-and-result-conversion)); an arbitrary object, of any shape, is never promoted to an MCP block |
| Cancel / H→W | `{reason:"user"\|"deadline"\|"shutdown"\|"violation"}`. It targets its whole run and no other run of the Worker; the Host manages individual tool cancellation notifications separately |
| Closed / W→H | `{reusable:boolean}`, the last frame of a run. `false` stops new runs in the Worker (§1) |
| Error / bidirectional | ErrorBody is `{code:ErrorCode, stage:string, message:string, limit?:{kind:string, observed:integer}}`. `limit` is allowed with `ResourceLimitExceeded` (and required on every path of the [gateway §11.4](gateway.md#114-internal-ipc-version-3) table) and with `InvalidRequest` only for the kinds `code_bytes` and `request_bytes`; `observed` is a JSON integer `0..2^53-1` in the unit that table gives, and a lower bound is labelled so there. The kind `cpu_time` is the Worker's CPU limit, in milliseconds of user time, and only the Host sets it. stage is one of the state names above, and message is redacted UTF-8 of at most 1 KiB. code is from the closed error list of §5, and the Worker may report only its own input/Runtime/resource failures |

`McpToolResult` is `{content, structuredContent?, isError?, _meta?}`: `content` is required, `structuredContent` is any JSON value including `null` (absent and `null` differ), `isError` a boolean and `_meta` an object. Unknown fields are refused, so revision envelope fields such as `resultType` never cross IPC (the Gateway removes them). ContentBlock is the closed union of five types (text, image, audio, resource_link, embedded resource); `image` and `audio` `data` must be standard base64 with padding, and the bytes count in every budget as sent. JSON-RPC errors are not converted to tool isError; they are carried in the CallOutcome branch `{status:"response_received", rpc_error:{code:integer,message:string,data?:Json}}`. message/data are redacted values and are also preserved as the remote error classification. Unsupported versions/kinds are explicit errors according to the staged capabilities in [gateway §5](gateway.md#5-staged-mcp-and-js-capabilities-and-preservation). Preserving resource tool results does not mean declaring resources/read support or fetching URIs automatically.

The reserved discovery server ID `__codemode__` with the tool IDs `search_tools` and `get_tool_definition` ([gateway §11.6](gateway.md#116-reserved-discovery-id-routing-authorization-and-accounting)) travels in ordinary ToolCall and ToolResult bodies; no discovery-specific kind exists. Every discovery invocation is one ToolCall of the run, and every ToolResult frame the Host writes counts in the 1 MiB bridge.

The Host owns the active call map, binding call_id to the real pipe/run. The ToolResult messages of several calls are attributed by call_id even when they arrive out of order. Unissued IDs and duplicate responses are protocol violations, and a call completed once is never completed again. If the Worker's Result/Error arrives while calls are active, success is refused and the run moves to Stopping to collect the confirmed/unknown state of each external call. A late result after cancellation only updates the Host's evidence state; it is not passed to the Worker and does not turn the run into success. No loop requires a reply to Error/Cancel itself.

**Only the Host** creates the final `ExecutionResult`, which holds `{run_id, status, output?, error?, cleanup, calls}`. status/cleanup are the §5 enums, and calls holds, per call_id, the §5 external call state, the remote error classification and redacted failure information. output is passed on as success output only when the run is `completed` (cleanup `verified` or `deferred`), even when a normal Result exists. Output that existed on failure is not disclosed as a successful result and is kept only as a redacted local diagnostic. The Worker cannot settle cleanup or external dispatch state. An absent optional field is distinct from JSON null, and the codec check (C-03) reflects this contract exactly.

## 5. Errors and result status

The common Native errors are `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`, `VerificationFailed`, `ResourceLimitExceeded`, `WorkerTerminated`, `CleanupFailed`. A protocol violation is a stage/cause of `VerificationFailed`; Broker refusal is the separate `AuthorizationDenied`, argument errors are `InvalidRequest`, unsupported MCP features are `UnsupportedFeature`, and JS execution exceptions are `RuntimeError`. The call error codes `Timeout`, `MetadataChanged`, `ServerUnavailable` and `ProtocolError` appear only in ToolResult error bodies: a Worker may never send them, and the Host never uses them as a run error. The only ErrorCode values the Worker may send are `InvalidRequest`/`VerificationFailed`/`ResourceLimitExceeded`/`RuntimeError`; any other code or a wrong stage is a violation. OS-specific detailed causes are kept in redacted local evidence, and error messages must not expose secrets, personal paths or tool bodies.

A run result holds, separately, `completed / rejected / cancelled / timed_out / failed`, local cleanup `verified / deferred / failed / unknown` and the state of each external call. `completed` requires a normal terminal response and cleanup `verified` (a Worker that served this run only) or `deferred` (a shared Worker, where it also requires the run's `Closed`, §1). Overlapping errors do not hide a cleanup failure and also preserve the original cause. Input/output truncation must not be packaged as normal success.

External calls distinguish `not_dispatched → dispatched → response_received` from `cancel_requested` and `outcome_unknown`. not_dispatched applies only when the Host refused before writing. An incomplete call after cancellation keeps cancel_requested. If the reaping deadline is exceeded, cleanup is failed even when observation was normal. The owning follow-up change spec owns Broker behavior such as the interpretation of post-send states and the ban on retries.

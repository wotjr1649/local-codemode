# IPC v1, run state and result contract

- Source: the pure contract implemented in `codemode-protocol` and the sandbox policy. The codec checks ([C-03](conformance.md#c-03), including the conformance profile), the policy check ([C-04](conformance.md#c-04)) and the frame memory regression ([C-11](conformance.md#c-11)) verify this contract.
- This document owns the format of Worker frames, messages, run states and errors, and the P0 limit values. [native-gate](native-gate.md) owns the Windows pipe layout and Ready observation, [native-gate §6](native-gate.md#6-creation-and-supervision) owns Native creation and supervision, [conformance](conformance.md) owns the conformance cases and commands, and the owning follow-up change spec owns Gateway/Broker budgets and external call handling. The decision background is in [decisions](decisions.md).
- Proof scope: the Native gate judges the OS enforcement of the P0 values, the Ready and Reaped conditions and Job-based enforcement. A gate acceptance table row accepts only the combination observed with that row's key and gates (N-01–N-09), and accepts nothing for any other key or combination ([native-gate §4](native-gate.md#4-capability-acceptance)). Native execution of JavaScript payloads and ToolCall relay is subject to verification only up to the 7 fixed fixtures ([run-code §6](run-code.md#6-fixed-fixtures-and-expectations)). External call handling of a real MCP Broker is not implemented, and no row proves it. Verdicts are kept in the evidence record. In the current implementation, run_id binding is only a name comparison (the real pipe and process binding is in native-gate), only the code of a JSON-RPC error remains in the call report, and a ToolCall dropped in a race with cancellation does not appear in `calls`. Fake backend results are not OS evidence.

## 1. Run state

| State | Allowed effects | Next state/failure |
|---|---|---|
| Validated | Validate the Host request and budget, issue the run ID | Probed / refusal |
| Probed | Check OS/layer/capabilities | Prepared / refusal |
| Prepared | Prepare policy, pipe and dedicated resources, build restrictions | Bootstrapping / cleanup |
| Bootstrapping | Create only the fixed Worker, apply Native restrictions and supervision | Ready / termination, cleanup |
| Ready | The Host verifies the real layer and restrictions; properties that cannot be observed on each run, such as inheritance and the dedicated channel, are verified by checking against the [D-4](decisions.md#d-4) row | Running / termination, cleanup |
| Running | From this point, delivery of generated code/input and Broker requests are possible | Stopping |
| Stopping | No new calls; end execution and collect the states of calls in progress | Reaped / CleanupFailed |
| Reaped | Confirm that the process is gone and handles/dedicated resources are reclaimed | Final result once |

Hello/Ready sent by the Worker only confirm version and liveness. The Host settles the Ready condition by its own OS observation, and properties that cannot be observed on each run are replaced by the [D-4](decisions.md#d-4) row and a check against it at run time. Before Ready, no code, real tool input or credentials may be sent. Even a successful result must not be reported as final success before Reaped is confirmed.

## 2. Frames and envelope

A frame is a 4-byte big-endian length followed by UTF-8 JSON of that length. A buffer is allocated only after the maximum length is validated. Duplicate object keys, unknown fields/messages, malformed UTF-8, incomplete/oversized frames, excess depth, version mismatch, out-of-order messages, duplicate request IDs and a different run ID are refused and end the run. Besides the length limit, JSON depth is 32, and cumulative received bytes are also limited. The state transition is checked after each message is processed.

The common envelope is `version=1`, `run_id`, `seq`, `kind`, `body`. In each sending direction, seq starts at 0 and increases by exactly 1. The JSON depth of 32 applies to the whole frame, including the envelope. The messages are Worker `Hello`, Host `Start`, Worker `ToolCall`/`Result`, Host `ToolResult`/`Cancel` and bidirectional `Error`. Hello is sent once, Start once after Ready, and a terminal Result/Error once. In the Native gate stage (M0), ToolCall is prohibited, and receiving one is `VerificationFailed`. In P0 `run-code` ([run-code](run-code.md)), up to 32 ToolCall messages per run are allowed, and the Worker receives only one Start, ToolResult messages for the call_ids it awaits (at most 32) and one Cancel, in this order; any other frame is `VerificationFailed`. Call IDs are unique within a run and consume limits and queue. Responses, EOF or truncated frames after termination are not interpreted as success. Cleanup after a Host crash does not rely on IPC EOF alone.

## 3. P0 limits

The following values are the **proposed initial product profile P0** (the [D-4](decisions.md#d-4) test policy uses the same values), not a performance guarantee or a claim that the SDK provides the feature. [native-gate](native-gate.md) defines the enforcement means based on source/API, [conformance](conformance.md) defines the fixed Worker tests, and the Native gate verifies the real enforcement. If enforcement is impossible, the gate does not pass. Changing a value requires a profile revision and re-review of the related evidence. The model/Worker cannot raise a value or change it to 0/unlimited.

| Item | P0 limit | Enforcement/verdict |
|---|---:|---|
| Generated code | 64 KiB | Host validates before Start |
| One frame | 1 MiB | Checked before allocation by the decoders on both sides |
| Cumulative run input | 1 MiB | Code + initial data; bridge inflow is a separate total |
| Cumulative result/diagnostics and bridge responses | 1 MiB each / run | The Host counts from the raw received amount and fails at once on excess; never succeeds by truncating |
| Run wall time | 5 s | Host monotonic supervision from Start time; includes MCP waits |
| Preparation / termination check | 10 s / 5 s respectively | Separate monotonic deadlines; on excess, failure/residual check |
| Worker process memory | 128 MiB | Windows' enforceable process commit metric (the per-process commit limit of the outer Job); distinct from Working Set measurement |
| JS heap | 64 MiB | Engine memory limit (`set_memory_limit`), applied together with the OS memory limit; excess is `ResourceLimitExceeded` |
| Engine time | 4 s | Engine interrupt in the Worker, from Start receipt; excess is `ResourceLimitExceeded`. It does not run while waiting on `tools.call`, so the Host deadline Cancel of the run wall time covers that |
| Worker process count | 1 | The OS limits creation with 1 active process in the Worker-only Job (the outer Job's active-process limit of 2 is supplementary); indirect creation is blocked separately |
| Tool requests / queue / concurrent Workers | 32 / 32 / 1 | Host admission; the M0 tool count is 0, P0 `run-code` is 32; excess is refused immediately. Only the conformance-only profile of native-gate `concurrent-isolation` has 2 concurrent Workers (other values the same, [D-6](decisions.md#d-6)) |

Slow transfers on idle IPC also cannot exceed the preparation/run deadlines. Endless frames, small logs and notifications also consume the totals and time. Host/downstream bridge memory is bounded by finite queue, frame and result limits, and is not claimed to be included in the Worker's 128 MiB. A single process's limits do not guarantee global concurrency across several Host processes or external server memory. Concurrency 4/8/16 is verified in a separately specified test profile and does not implicitly widen the product profile. The Host heap amplification of decoding a 1 MiB frame, measured when the frame codec was implemented, was at most about x16.5 by retained capacity (excluding allocator overhead and decode copies). P0 sets no node-count limit, includes this amplification in the Host bridge memory plan, and keeps it below x24 with the measurement regression check ([C-11](conformance.md#c-11)).

## 4. Message bodies and correlation

`run_id` is 32 lowercase hex characters of a 128-bit random number generated by the Host, and `seq` and `call_id` are JSON integers `0..2^32-1`. The Worker increments call_id from 0 and never rewinds or reuses it. server_id/tool_id are UTF-8 strings of 1–128 bytes each, bound to the trusted settings, and control characters are not allowed. JSON values follow the depth/byte budgets above. All fields below are required, and extra fields are refused. In enum branches only the stated fields are allowed.

| kind / direction | body contract |
|---|---|
| Hello / W→H | `{protocol_version:1, worker_build_id:string}`. The build ID is a diagnostic value of at most 64 ASCII characters and does not replace checking the real binary hash |
| Start / H→W | `{profile_id:"P0"|"conformance", payload:Payload}`. `conformance` is the [D-4](decisions.md#d-4) test policy and allows only native_fixture. Payload is `{kind:"native_fixture", fixture_id:string, input:Json}` or the later `{kind:"javascript", code:string, input:Json}`. fixture_id may only be an ID of at most 64 ASCII characters from the reviewed fixed own-Worker manifest; no arbitrary execution images/paths/commands. M0 refuses javascript. P0 `run-code` allows javascript (`conformance` still refuses it) |
| ToolCall / W→H | `{call_id:u32, server_id:string, tool_id:string, arguments:JsonObject}` |
| ToolResult / H→W | `{call_id:u32, outcome:CallOutcome}`. CallOutcome is `{status:"response_received", result:McpToolResult}` or `{status:"not_dispatched"\|"outcome_unknown", error:ErrorBody}` |
| Result / W→H | `{output:{value:Json, content:ContentBlock[]}}`. Pure computation has an empty content array. The final JS return value is validated against this output structure, and an arbitrary object is not promoted to an MCP block automatically |
| Cancel / H→W | `{reason:"user"\|"deadline"\|"shutdown"\|"violation"}`. It targets the whole run; the Host manages individual tool cancellation notifications separately |
| Error / bidirectional | ErrorBody is `{code:ErrorCode, stage:string, message:string}`. stage is one of the state names above, and message is redacted UTF-8 of at most 1 KiB. code is from the closed error list of §5, and the Worker may report only its own input/Runtime/resource failures |

`McpToolResult` is an object that preserves the negotiated version's `content` and the optional fields `structuredContent`/`isError`/`_meta` without loss. ContentBlock is a closed union that distinguishes that version's text/image/audio/resource_link/embedded resource and so on. JSON-RPC errors are not converted to tool isError; they are carried in the CallOutcome branch `{status:"response_received", rpc_error:{code:integer,message:string,data?:Json}}`. message/data are redacted values and are also preserved as the remote error classification. Unsupported versions/kinds are explicit errors according to the staged capabilities in [gateway §5](gateway.md#5-staged-mcp-and-js-capabilities-and-preservation). Preserving resource tool results does not mean declaring resources/read support or fetching URIs automatically.

The Host owns the active call map, binding call_id to the real pipe/run. The ToolResult messages of several calls are attributed by call_id even when they arrive out of order. Unissued IDs and duplicate responses are protocol violations, and a call completed once is never completed again. If the Worker's Result/Error arrives while calls are active, success is refused and the run moves to Stopping to collect the confirmed/unknown state of each external call. A late result after cancellation only updates the Host's evidence state; it is not passed to the Worker and does not turn the run into success. No loop requires a reply to Error/Cancel itself.

**Only the Host** creates the final `ExecutionResult`, which holds `{run_id, status, output?, error?, cleanup, calls}`. status/cleanup are the §5 enums, and calls holds, per call_id, the §5 external call state, the remote error classification and redacted failure information. output is passed on as success output only when completed+cleanup verified, even when a normal Result exists. Output that existed on failure is not disclosed as a successful result and is kept only as a redacted local diagnostic. The Worker cannot settle cleanup or external dispatch state. An absent optional field is distinct from JSON null, and the codec check (C-03) reflects this contract exactly.

## 5. Errors and result status

The common Native errors are `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`, `VerificationFailed`, `ResourceLimitExceeded`, `WorkerTerminated`, `CleanupFailed`. A protocol violation is a stage/cause of `VerificationFailed`; Broker refusal is the separate `AuthorizationDenied`, argument errors are `InvalidRequest`, unsupported MCP features are `UnsupportedFeature`, and JS execution exceptions are `RuntimeError`. The only ErrorCode values the Worker may send are `InvalidRequest`/`VerificationFailed`/`ResourceLimitExceeded`/`RuntimeError`; any other code or a wrong stage is a violation. OS-specific detailed causes are kept in redacted local evidence, and error messages must not expose secrets, personal paths or tool bodies.

A run result holds, separately, `completed / rejected / cancelled / timed_out / failed`, local cleanup `verified / failed / unknown` and the state of each external call. `completed` requires both cleanup verified and a normal terminal response. Overlapping errors do not hide a cleanup failure and also preserve the original cause. Input/output truncation must not be packaged as normal success.

External calls distinguish `not_dispatched → dispatched → response_received` from `cancel_requested` and `outcome_unknown`. not_dispatched applies only when the Host refused before writing. An incomplete call after cancellation keeps cancel_requested. If the reaping deadline is exceeded, cleanup is failed even when observation was normal. The owning follow-up change spec owns Broker behavior such as the interpretation of post-send states and the ban on retries.

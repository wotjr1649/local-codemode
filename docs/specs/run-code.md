# run-code execution contract

This document owns the `run-code` execution path, the Worker JS surface, Mock Broker registration and authorization, and the Host relay. Code comments cite this document's section numbers §2–§5. IPC format, common states, errors and P0 caps follow [ipc-protocol](ipc-protocol.md); Native support, Ready, gate rows, locks, isolation and residual risk follow [native-gate](native-gate.md). Engine pinning, dependency boundaries and build hardening follow [workspace §2](workspace.md#2-cargo-and-package-boundaries) and [D-8](decisions.md#d-8).

The scope of execution verification is limited to the 7 reviewed, fixed, self-authored fixtures `echo`, `deny`, `memory`, `cpu`, `surface`, `throw` and `wait`. The existence of the general path or P0 Ready does not authorize running other real JS or model-generated JS. Generated JS is out of scope until a separate owner scope decision ([E-07](native-gate.md#e-07), [gate contract §4](native-gate.md#4-capability-acceptance), [AGENTS.md](../../AGENTS.md)). The expectation for each fixture is in §6. Real MCP servers, network, authentication and credentials; MCP Gateway stdio, `search_tools` and `get_tool_definition`; H mode; caches across requests, Worker reuse and 2 or more concurrent Workers; Promise-based `tools.call`, modules and timers; and round trips of content blocks other than text are out of scope. Verification results, observations and history belong in the change spec and evidence records.

## 2. Execution path

`codemode run-code --code FILE` is the G mode path and follows the state transitions of [ipc-protocol §1](ipc-protocol.md#1-run-state).

1. **Validated:** FILE is UTF-8 and within the 64 KiB code cap. Start's `input` is always `null`, so it does not exceed the 1 MiB cumulative execution input. The §4 registration file is also validated. On failure, the result is `rejected` and `InvalidRequest` without a Worker.
2. **Probed–Ready:** Uses the P0 path `probe` → `prepare` → `spawn` → Hello → `verify_ready`. A missing or mismatched gate row and a `cleanup-uncertain*` or `stale-gate-row` lock are refused before Worker creation. Row, lock and Ready decisions follow [native-gate §4](native-gate.md#4-capability-acceptance), and no code is sent before Ready.
3. **Running:** The session is `Profile::P0`, and Start is `{profile_id:"P0", payload:{kind:"javascript", code, input:null}}`. Each ToolCall is relayed per §5.
4. **Stopping–Reaped:** Reaps with `terminate_and_collect` and writes the ExecutionResult of `HostSession::finish` to stdout as one JSON line. Exit 0 only when the result is `completed` and cleanup is `verified`; otherwise exit 1. If the drive set after reaping differs from the one at probe (including when the list cannot be read again), that run is `failed` and `VerificationFailed` (stage `Reaped`, message `drive set changed`) with no output. If reaping is `verified`, this violation does not write a lock (if reaping is not `verified`, the lock is written separately), and an earlier cause and cancellation take precedence ([ipc-protocol §5](ipc-protocol.md#5-errors-and-result-status), overlapping errors). Error text is redacted. Result, cleanup and call states and output handling on failure follow [ipc-protocol §4–§5](ipc-protocol.md#4-message-bodies-and-correlation).

## 3. Worker JS surface (rquickjs)

- Each run uses one Runtime and one Context in a fresh Worker, and the process ends when the run ends. It is not reused.
- Only ECMAScript standard built-ins are registered. No module loader is set, and the `loader`, `dyn-load`, `futures`, `allocator`, `rust-alloc` and `bindgen` features are not used. FFI, dynamic modules, file, network, process and Shell APIs are not exposed to JS.
- Only one global, `tools.call(server_id, tool_id, args)`, is added. The call is synchronous: it sends one ToolCall and waits for the ToolResult. If `args` is not a plain object (not a Proxy, with a prototype that is the engine's `Object.prototype` or null), it sends no ToolCall and throws a `ToolCallError` with `code="InvalidRequest"`.
- On `response_received`, it returns a McpToolResult object (`content`, plus `structuredContent` and `isError` when present). On `not_dispatched`, `outcome_unknown` or `rpc_error`, it throws an Error with `name="ToolCallError"` and `code` set to an ErrorCode name or `"RpcError"`. Wire bodies and call correlation follow [ipc-protocol §4](ipc-protocol.md#4-message-bodies-and-correlation).
- The script's completion value is serialized with `JSON.stringify` inside the engine and sent as `Result{output:{value, content:[]}}`. `undefined` becomes `null`. An uncaught exception or a serialization failure is `RuntimeError` (stage `Running`, message at most 1 KiB).
- The engine applies `set_memory_limit(64 MiB)` and `set_max_stack_size(256 KiB)`. A stack overflow is an engine exception and, if uncaught, is `RuntimeError`. The interrupt handler interrupts once 4 seconds have passed since Start was received; exceeding memory and the interrupt are `ResourceLimitExceeded`. The interrupt does not run while waiting in `tools.call`, so the Host's 5-second deadline Cancel covers that case. The common P0 budget and OS memory enforcement follow [ipc-protocol §3](ipc-protocol.md#3-p0-limits).
- The Worker accepts as input only one Start, ToolResult frames matching an awaited `call_id` (at most 32) and one Cancel. The cumulative input cap is the two frame caps of Start and Cancel (each including its length header) plus the 1 MiB bridge. The Host `HostSession` counts each ToolResult including the length header and envelope and keeps the total within the 1 MiB bridge. Any other frame is `VerificationFailed`. Order, run and seq validation follow [ipc-protocol §2](ipc-protocol.md#2-frames-and-envelope). The existing 27-second hard stop and the Cancel exit code are kept.
- `profile_id:"conformance"` refuses JS. The test policy is not used as a JS execution path.

## 4. Mock Broker registration and authorization

- The Mock Broker lives inside the Host (cli). The Worker sends only `server_id`, `tool_id` and `arguments` data and does not depend on MCP, authorization or credentials.
- The compiled catalog has only two tools of server `mock`: `echo` and `annotated`. No server or tool is added during a run. `echo` returns `{content:[{type:"text", text:<args JSON>}], structuredContent:args}`, and `annotated` is a tool with the same behavior that has the annotation `readOnlyHint:true`. Neither touches files, network or processes.
- The registration file is the git-ignored `.local/config/mock-broker.json`, with the format `{"version":1,"allow":[{"server_id":"mock","tool_id":"echo"}]}`. Unknown fields, duplicate entries, entries outside the catalog, links and reparse points are refused at the Validated stage. If the file does not exist, the allow list is empty and every call is refused. A server with no allow entry is an unregistered server, and every call to that server is refused.
- As with the [root rule of the gate acceptance table](native-gate.md#4-capability-acceptance), the root is determined only from the canonical path of the running `codemode.exe`. It does not use cwd, environment variables or project content. The registration file is read once at run start and then fixed.
- The decision is `authorize(&Registration, server_id, tool_id) -> bool`. Its inputs contain no annotations, descriptions, tool output or Worker markings, so these cannot grant or widen permissions at the signature level. If allowed, the mock runs after `mark_dispatched` and produces the Response. If refused, the result is `NotDispatched{AuthorizationDenied, stage:"Running"}`.
- A cap of 32 tool requests, a cumulative bridge response cap of 1 MiB (the `HostSession` total) and a run deadline of 5 seconds apply. Budget and error states follow [ipc-protocol §3–§5](ipc-protocol.md#3-p0-limits).

## 5. Host relay

- The default of `Backend::write(&mut self, process, frame: &[u8]) -> bool` is false. It sends one frame through the input sender thread opened after Start, on the same channel as Cancel.
- The default of `Backend::bridge(&mut self, process)` does nothing. Only `run_bridged` calls it, before Start, to switch that Worker's output reading to relay use. A blocked read is woken with `TimedOut` on a console control signal and with `QuotaExceeded` on an output budget violation. When the channel is disconnected, it also checks the same wake conditions once before returning EOF. A drain that exceeds the budget closes the sender side only after marking the violation, so the read then sees `QuotaExceeded`, not EOF, and the run fails with `ResourceLimitExceeded` ([ipc-protocol §3·§5](ipc-protocol.md#3-p0-limits)). Fixture and conformance reads do not call it, so their behavior does not change.
- `Sandbox::run_bridged(ready, session, payload, frames, broker)` uses the same refusal conditions as `run` (fixture policy, conformance session). After it `send`s Start, it reads `frames` until the run deadline and passes them to `session.receive`.
- For a ToolCall, it goes through §4 authorization, calls `broker` and `write`s the frame from `session.tool_result`. After a terminal message or EOF, it waits for termination with `supervise`. Deadlines and signals go through the existing Cancel path, and a protocol violation leads to `session.fail` and the stop-and-reap sequence. EOF by itself is not treated as a normal result, and the final result follows §2 and [ipc-protocol](ipc-protocol.md#5-errors-and-result-status).

## 6. Fixed fixtures and expectations

- The targets are only the 7 fixed IDs in `crates/codemode-cli/tests/fixtures/run-code/ID.js`. The invocation form and preconditions are in [C-17](conformance.md#c-17). It must not be used for other files, real JS or model-generated JS ([E-07](native-gate.md#e-07)).
- Before a run, the SHA-256 of that fixture is recorded in the evidence.
- Before the gate row is written, `echo` must be `rejected`, `MissingCapability`, stage `Probed`, create no Worker and exit 1.

| ID | Expected |
|---|---|
| `echo` | `completed`, cleanup `verified`, value holds the echo result (including the synthetic argument `synthetic`), calls is a single `response_received` with `call_id` 0, exit 0 |
| `deny` | `completed`, `verified`, value `["AuthorizationDenied"×3]`, calls 0–2 all three `not_dispatched`, exit 0 |
| `memory` / `cpu` | `failed`, `ResourceLimitExceeded`, stage `Running`, `verified`, exit 1. `cpu` within 5 seconds after Start |
| `surface` | `completed`, `verified`, exit 0. value is an object with at least one probe, and every probe value is exactly `"undefined"` (FAIL if any one differs or there is no probe) |
| `throw` | `failed`, `RuntimeError`, `verified`, exit 1 |
| `wait` | `completed`, `verified`, value `"waited"`, calls `[]`, exit 0. A 2500 ms busy wait, within the engine's 4-second interrupt and the Host's 5-second deadline, using no other API |

- **Edge fixtures:** Each result code is fixed to one value. Deep recursion is `RuntimeError`, a huge string or array allocation is `ResourceLimitExceeded`, catastrophic regex backtracking is `ResourceLimitExceeded` through the interrupt, serializing a cyclic object is `RuntimeError`, and a finite exception storm (repeated throw/catch) completes normally. They must not crash. They are self-authored strings fixed in the source, reviewed own code running in the cargo test process. They are not generated code.
- The decision is the `js::edge` tests of `codemode-worker` (name filter without `--exact`) ([C-20](conformance.md#c-20)). The regex case uses a short test-only time limit. The test process must stay alive, and the number of selected tests must be 5 or more.
- JS runs on the Worker's existing fixture execution thread (2 MiB reserved). Deep recursion must end as an engine exception without the process dying.
- The engine memory limit counts only engine allocations. Rust-side buffers are bounded by the 128 MiB Job commit ([ipc-protocol §3](ipc-protocol.md#3-p0-limits)).

## 7. Known limitations

The following gaps are known limitations; fixing them is a separate change.

- The `--code` FILE is opened at the given path with no file type check and no open deadline. Reading stops at 64 KiB+1 bytes.
- An early EOF before Start or a receive validation failure (including at the Hello stage) ends as `failed`, not `rejected`.
- A stdin write failure that occurs after a frame is placed in the input sender thread is not reported to the caller of `Backend::write`.

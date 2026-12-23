# Spec: Long parallel runs
Status: draft

Implements the [intent](intent.md). The code of this spec is merged; the isolation fixes of 2026-12-23 (oversized replies in S3, the script at the hard ceiling in S5, long JSON texts in S8, the tables "Isolation fixes" in S11 and S12) are not built yet. `T` is the run time of one run in seconds. No new dependency. "MEASURE" marks a value that a test decides, with the rule for choosing it and the task that closes it. What was measured already is in S14.

## S1 Code form (Worker `js.rs`)

- The script is evaluated with rquickjs 0.15.0 `eval_promise` (global async eval, strict as today). Top-level `await` works; there is still no top-level `return`. The engine resolves it to `{value: <completion value>}`: the Worker takes `.value` and, if that is a Promise, waits for it as for the top-level one. `tools.result` identity and `undefined` to `null` are unchanged.
- `tools.call`, `tools.search` and `tools.describe` return Promises; `tools.result` stays synchronous. A refusal or a tool error rejects with the same Error object as today.
- Jobs run through the top-level Promise's `finish` (`WouldBlock` means the queue is empty) and, once it is settled, through `Ctx::drain_jobs`. A job error or the interrupt mark ends the run at once, before any other verdict. Today's `classify` names it: interrupt mark `js_time`, heap limit mark (S8) `js_heap`, anything else `RuntimeError`.
- Calls are sent only when the job queue is empty, in call order. So a script that fails at the top level before it first waits has sent nothing.
- **`tools.wait(ms)`**: a Promise that resolves `undefined` after `ms`, an integer 0 to 3,600,000; anything else throws `RangeError`. It sends nothing and is not a call. At most 4 are pending; a fifth throws `RangeError`. Cancel and `T` end it.
- **Old code without `await`.** Each Promise of a call has enumerable getters `content`, `structuredContent` and `isError` that throw `TypeError` "tools.call returns a Promise; use await". Reading a result field or serializing the Promise fails loudly; `await` and `Promise.all` never read these names.
- **End of a run**, in this order:
  1. Jobs run, queued calls are sent and waits fire until the job queue is empty, no call is queued or open and no wait is pending, also after the top-level Promise resolves. 128 calls and `T` bound it.
  2. A rejected Promise that still has no handler (the top-level one excluded) makes the run `failed`, `RuntimeError`, with the first such reason. So a failed write is never silent.
  3. The completion value is serialized once. A call or wait made during serialization is not sent. A text over the frame cap is refused before it is parsed (S8).
- **Script error.** When the top-level Promise rejects, queued calls and pending waits are dropped unsent, the Worker waits for the sent calls, runs no more script and reports `RuntimeError`. If `T` ends first, the run is `timed_out`.
- **Never settles.** Job queue empty, no call queued or open, no wait pending, top-level still pending: `RuntimeError` "the script waits for a Promise that nothing can settle".
- An engine limit, a Cancel or a protocol violation ends the run at once, with calls still open.

## S2 Calls in one run

| Value | Today | New | Reason |
| --- | --- | --- | --- |
| Calls without a result | 1 | 8 | Proposal, not measured |
| ToolCalls per run | 32 | 128 | The 1 MiB bridge still bounds data (about 8 KiB per call at 128) |
| Downstream sends per run | 32 | 160 | Each call uses at least one; 32 for listing pages, cancellations and resumes |
| Bridge, result, Worker output, code | 1, 1, 1 MiB, 64 KiB | unchanged, per run | |

- A ninth call waits in the Worker, in call order, until one of the 8 has its result. The 129th call is refused at the call and ends the run with `ResourceLimitExceeded` `tool_calls`, so a script that queues 1,000 calls sends nothing.
- The Worker counts the bytes of queued and sent ToolCall frames and refuses the call that would pass the run's 1 MiB output cap with `argument_bytes`; `observed` is those bytes.
- `call_id` is given at send time, from 0, in call order. Results arrive in any order and are matched by ID.
- Cancel stops the whole run: every open call becomes `cancel_requested`, the Gateway cancels each downstream call, and each late reply is discarded once. A run that ends without Cancel while calls are open records them `outcome_unknown` and the Gateway cancels them. Nothing is ever retried.
- Servers may finish calls in any order. A rejected `Promise.all` neither stops nor undoes the other calls. Writes that depend on order must be awaited one by one (the tool description says so).

## S3 One server, several calls

MCP lets a client have several requests open: JSON-RPC pairs replies by ID, and [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/index) says clients may interleave unrelated requests on one connection. A stdio server that handles one line at a time only queues, and the wait counts against the run. A server with shared state (one browser page, one REPL, one transaction) can mix two calls; the owner chose concurrency with an opt-out. Both Hosts are more careful for their own direct calls: Claude Code runs only `readOnlyHint` tools in parallel; Codex does so for tools marked `readOnlyHint` and for servers with `supports_parallel_tool_calls`. Annotations are not read here.

- `parallel` is a new optional boolean of a server entry in settings version 3, default `true`. `false`: one `tools/list` or `tools/call` in flight on that link, first come first served, across all requests. A call still queued when its owner stops is `not_dispatched`. An older Gateway refuses the unknown member.
- A reply is charged to the owner of its wire ID (unique for the process). A late or unknown-ID reply uses the outside-request window as today. Only a notification is charged, in bytes, to every request with a call open on that link; with none it uses that window.
- A stdio line not fully handed over 5 s after its first poll closes the link as `WriteStalled`.
- **One call can end others**, from other runs and direct requests. A link closed by a violation, an exit, a write stall or a half-written stopped line ends every open call on it as `outcome_unknown` (queued ones `not_dispatched`); a stdio server is ended. On HTTP, a POST in violation latches the binding, and a 404 to a request with a session ID closes the link. A 429 or 5xx without a JSON-RPC body is `outcome_unknown`, with no retry.
- The `tools/list_changed` rule applies to each request with an operation open on the link.
- The HTTP peer (`remote.rs`) runs one POST per open request at the same time, each with its own connection (at most 4 dials, as today).

**Oversized reply** (2026-12-23). A reply to a `tools/list` or `tools/call` whose line, newline included, is over 1 MiB ends that operation alone, with `ResourceLimitExceeded`, `limit` `downstream_receive_bytes` and the bytes read. A `tools/call` is `outcome_unknown` with the message "The tool server sent more than this call may receive and it was discarded. The call may have run. Ask for less: filter, page or limit the result." A `tools/list` reports `codemode.limit` as today. The reply is not delivered and none of its bytes is charged. Every other dropped line over 1 MiB + 4 KiB (late, unknown ID, a second reply) costs one message of the outside-request window, also when its owner still lives. The link, the request's other operations and its later calls go on. The operation is retired at once, so a second reply is late and a call owes its one cancellation. Nothing is resent. Before, such a reply ended the run's receive budget or the server's link for the session.

- **stdio:** a line over 1 MiB + 4 KiB is read to its newline and dropped when it is a reply: an object that starts with `{` and closes at the newline (trailing whitespace only), with exactly one top-level `id`, no top-level `method` and no `\` in a top-level key. A top-level key is a depth-1 string followed by `:` (whitespace may stand between), compared as raw bytes; `id` is `0|[1-9][0-9]*`, at most 20 digits and within u64, compared with the wire ID as text, and it is not that of a start request. Anything else is the Oversize violation, decided at the first byte that breaks the rule; a line not finished is `Oversize` at 16 MiB and `Incomplete` at 5 s. Not checked: bracket kinds, depth, `jsonrpc`, `result` or `error`, UTF-8; the line is dropped unparsed, so none of these changes which call it answers. A kept prefix is not enough, because the official TypeScript SDK writes the id after the result ([protocol.ts](https://github.com/modelcontextprotocol/typescript-sdk/blob/v1.x/src/shared/protocol.ts), [stdio.ts](https://github.com/modelcontextprotocol/typescript-sdk/blob/v1.x/src/shared/stdio.ts)).
- **HTTP:** each request has its own connection, so every size cap of a `tools/list` or `tools/call` (head, error body, JSON body, SSE event or field line, raw total) ends that request alone in the same way, also when notifications or an endless stream passed it and no reply was seen: the connection is dropped, the binding and session ID stay, no resume follows and nothing is sent. These caps latched the binding before (conformance L-07). Violations, chunk-size and chunk-end lines over their cap among them, latch as before, and so does a start request over any cap.
- A hostile server gains the failure of its own calls, as before, and reads of up to 16 MiB that are dropped, one per call and then as many as the window admits; no other link and no memory growth.

## S4 Places and Workers

| Value | First step |
| --- | --- |
| Scripts at once in one Worker | 8 |
| Workers of one session | 8 |

These two numbers have one home, the limits table of ipc-protocol §3. The core enforces the first, the Gateway both; one shared test vector holds them and each side's test compares its constant with it. 64 is their product and is written nowhere else as a value.

**Requests.** Admission has three classes. *Run:* `run_code`, 64 active. *Direct:* `get_tool_definition`, H calls and the first H `tools/list`, 4 active. *Read:* `search_tools` and a later H `tools/list`, 1 active; they read memory only. One waiting queue of 32 as today, oldest first in each class. A direct or read request waits 5 s as today. Catalog collection steps run only while no direct request waits, take one direct place and ignore runs.

**Which Worker.** Runs that have a place but no Worker yet form one queue in arrival order.

- The oldest one goes to the oldest Ready Worker that takes new scripts and has a free place. So existing Workers fill first.
- A new Worker starts only when the queued runs are more than the places of the Workers now starting, fewer than 8 Workers live, and fewer than 2 are starting. So the first run starts one Worker and the next seven wait for it. No Worker starts before the first run.
- Starts at once: 2 per session. With s starts at once, 8 Workers need ⌈8/s⌉ rounds inside the 60 s wait, so each start must be Ready within 60 s / ⌈8/s⌉ less a margin: about 12 s for 2. Two sessions starting together are 4 starts, measured at 4.2 s at most (S14). The rule alone would allow more; 2 stays because the cost grows with the number and 16 at once all failed.
- A failed start answers the 8 oldest queued runs with its error; nothing was started for them and the start is not repeated for them.
- A run not sent to a Worker 60 s after its acceptance gets `Busy`: "Busy: all 64 run_code places are taken. Nothing was started.", "Busy: all 8 Workers are full or finishing older scripts. Nothing was started." when 8 live and none takes it, else "Busy: no Worker was ready within 60 s. Nothing was started." A request that finds the waiting queue full gets `Busy` at once. A run that `closing` gave back is sent again only within the same 60 s.
- A closing Worker still counts as one of the 8. So 64 is an upper bound: with one closing Worker fewer runs fit, and 8 closing Workers, each kept by one long run, refuse every new run for up to an hour. It needs more than 56 runs at once when the Workers grow old. Accepted for the first step and recorded in D-21.

**One request's state.** Five rules replace the one-request assumptions:

- (a) Admission is kept by request serial; a reply binds only to its own request's admission.
- (b) The send decision and the receipt are per operation, up to 8 per run and link; issuing one never voids another.
- (c) The run driver keeps `call_id` → receipt, with 8 bridge places (amends D-14(7)).
- (d) The unsettled-writer latch is per core. A core with an unsettled writer gets no new run.
- (e) A link that another live request has used is not an eviction candidate. Live link places stay 8; with no candidate the call gets today's capacity refusal.

Each request has its own budget: a run 160 sends, 1 MiB receive, its own deadline and trip; a direct request 32 sends, 1 MiB, 40 s.

## S5 Scripts inside one Worker

One core, one launcher and one Worker form a set; a Gateway has at most 8 sets and shares none with another session. The core owns the Worker's life, the Gateway places runs.

**Each script** gets a fresh Runtime, Context and thread. Runtimes share no object and no Rust state except the frame writer and the frame reader. At the end the Runtime is dropped, the thread ends and the Worker sends `Closed` for that run. Each run has one send gate: once the watch below has answered for it, only its `Closed` passes. The frame reader never waits for a script; it puts frames into an inbox per run, bounded by 8 open calls and the 1 MiB bridge.

**Before every Start** the core checks again: no blocking name (S9), the drive letters of the probe, the outer Job holds exactly launcher and Worker, and the Worker lives. Token, mitigation, Job limits and the access scan are checked once, before the Worker's first Start.

**Result.** A run is `completed` when its Result and its `Closed` have arrived. This says that the script ended and its Runtime was closed, by the Worker's own word; it is no proof by the OS. The result's `cleanup` is the new value `deferred`: the Worker lives on, or its end has not been checked yet. No answer waits for the Worker's cleanup. `verified` remains for `codemode run-code` and conformance, which keep one Worker per run.

If the later cleanup is not Verified, results already given stand. Whether new runs start is decided by S9; the Gateway's counters keep the verdict.

**No new script (closing).** The core announces it, the Worker's other scripts go on, and the set ends when the last one has ended:

| Event | How it is seen |
| --- | --- |
| An engine error or an unclassified error, a caught panic included | Flag in `Closed`, or no `Closed` |
| A script does not react, or is at the hard ceiling (below) | No `Closed` within 1 s |
| 60 minutes since Ready | Core clock |
| Half of the Worker's CPU limit used (S8) | Job accounting |
| 10 minutes without a script | Core clock; the Worker then ends |

**Ended at once.** A protocol violation, a changed drive letter set, the end of the Worker process or a Worker limit of the OS. Each open run of that Worker is `failed`: the run that caused a violation, if known, and every run after a drive change with `VerificationFailed`, the others with `WorkerTerminated` "the shared Worker ended". Their sent calls are `outcome_unknown` and are never retried. The other Workers are not touched, except that every core sees a drive change.

**A script at the hard ceiling** (S8: 96 MiB, or a block of the engine that Windows refuses) is abandoned alone.

- The Worker sends `js_heap` for that run and no `Closed`. The thread stays parked in the allocator, with its heap, until the Worker ends. It is abandoned also when the run's gate refused the Error (a Cancel came first).
- The core does what it does for a script that does not react: after 1 s without `Closed` it closes the Worker and answers the run. The siblings go on and end normally. A run started in that second runs there to its end, or is `WorkerTerminated`, as today, when the Worker has already ended.
- When the script at the ceiling is the last one not abandoned, the Worker ends at once, as before.
- A block on the Rust side that Windows refuses (a parsed tree, a text, a frame) still aborts the process with all its runs, the one that asked included; they are `WorkerTerminated` without a reason.

**A script that does not react.** Some built-in operations never reach the engine's interrupt, for example `indexOf` on very long strings, and Windows has no safe way to end one thread.

- The Worker's main thread reads each script thread's CPU time once a second. At 6 s without an end it reports `js_time` for that run itself and leaves the thread alone. After a Cancel without `Closed` within 1 s the core records the Cancel's outcome.
- The run is answered at once and its place in the session is free. The Worker is closing. Its other scripts go on.
- The Worker is ended anyway when its last other script has ended, or by the CPU limit of S8, which can end the other scripts too.

**Host cancel** of one run sends a Cancel for that run only.

## S6 Time

`run_code` gets `timeout_seconds`, an optional integer 1 to 3600, default 120. Anything else is `InvalidRequest` and nothing starts. The core checks the range itself. `codemode run-code` and the conformance profile keep today's values (10, 20, 5, 40, 45, 50 s). One exception: the JavaScript Worker's own hard stop is 7,260 s there too, because the Worker cannot tell the two uses apart; the core's deadline, the Job and the closed input end it before.

| Bound | Today | New |
| --- | --- | --- |
| Wait for a place and a Worker | 5 s | 60 s from acceptance |
| Preparation of a Worker | 10 s from the call | 30 s from the start's turn |
| Run | 20 s | T from Start |
| Cancel answer | 1 s | 1 s, then "does not react" |
| Gateway backstop of one run | T0 + 41 s | `started` + T + 10 s; 10 s from `run` to `started`; Cancel + 10 s |
| Host-visible worst case (2 line + 60 wait + 10 to `started` + T + 10 + 5 write) | 53 s | T + 87 s; 3687 s at most |
| Stop of a Worker / check after it | 5 / 5 s | unchanged |
| Worker hard stop, from process start | 45 s | 7,260 s (30 + 3600 age + 3600 run + 5 stop, rounded up) |
| Direct request | 40 s | unchanged |

- Preparation has one deadline for scan, creation, Worker identification, Hello and Ready. The separate 10 s window from launcher creation goes. The Gateway stops a start only 2 s after the core's own deadline, so the core always decides first.
- At a run's backstop the core is broken: the Gateway ends it, and all its runs end as in "ended at once" with `CleanupFailed`.
- **Session end:** the Gateway cancels all downstream calls and sends `stop` to every core at once. A core ends its Worker without Cancel frames, also during a start. An idle Worker sees its stdin close and exits by itself. Bound: 16 s from the signal; today 46 s. A core gets 12 s of it for its own end (1 + 5 stop + 5 check, and 1 s of room) before the Gateway ends it; the last 4 s are for the confirmed exit, the servers, the record and the output.
- A core's output that ends cleanly without `ended` ends its runs at once with `CleanupFailed`. When a write to a core fails, the Gateway sends nothing more and reads on for at most 12 s, so that the core can finish its own cleanup, then ends it. A read of an ended core that has not returned holds up no other core.
- A Host may not wait that long. Codex 0.179.0 on Windows terminates the server's Job at once ([stdio_server_launcher.rs](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/rmcp-client/src/stdio_server_launcher.rs)). The MCP TypeScript SDK closes stdin and kills after 2 s ([stdio.ts](https://github.com/modelcontextprotocol/typescript-sdk/blob/main/packages/client/src/client/stdio.ts)). No public source says what Claude Code does. Then the Jobs end every set and the next start clears what is left (S9), also when scripts were running.

## S7 IPC and relay version 3

**IPC.** Core and Worker keep one pipe pair per Worker. The core makes a `worker_id` (same form as a run ID) for the process argument, the run directory, the lock and Hello.

- Every other frame carries the `run_id` of its run. `seq` counts per run and direction from 0, so the order is strict inside a run and free between runs. A frame is written whole.
- Start opens a run ID that this Worker has not seen. A ninth open run is a violation. The Worker's messages of a run are ToolCalls, then at most one Result or Error, then `Closed {reusable}`. After Cancel it sends only `Closed`. `Closed` is new and is the last frame of a run.
- **Violations** (end the Worker): a run ID never opened, any frame after `Closed`, a second Result or Error, a wrong `seq`, a ninth open call, an unknown or repeated call ID. Allowed because they can cross: a ToolCall, Result or Error sent before Cancel arrived (counted and dropped, as today), and one late `Closed` of a script that did not react.
- The Worker drops a ToolResult or Cancel for a run it has ended; one for a run never opened ends the Worker.
- The core keeps one `HostSession` per run: calls, bridge bytes, output bytes and frames are counted there. Every frame belongs to an open run, so the Worker's total output is bounded by its runs. Bytes not yet decoded are bounded by a queue of 1 MiB, which makes the Worker wait. stderr stays at 1 MiB per Worker.
- The Worker exits when its stdin closes; the core ends an idle or finished Worker this way before the stop sequence.
- The run ID is the Worker's claim. It protects against mistakes, not against a broken-out script (intent, "What is lost"). The Gateway decides every call by itself as today, and all runs of a session have the same registry.

**Relay.** One core serves one Worker. Frames after `hello`:

| Frame | Direction | Body |
| --- | --- | --- |
| `open` | Gateway → core, once | `relay_version`, `announced`; starts the Worker |
| `ready` | core → Gateway, once | |
| `run` | Gateway → core | `run` (0, 1, 2 …), `code`, `input`, `timeout_seconds` |
| `started`, `tool_call`, `tool_result`, `cancel`, `result` | as today | as today plus `run` |
| `closing` | core → Gateway, once | reason; a `run` without `started` goes back to the head of the queue |
| `stop` | Gateway → core, once | reason (`shutdown` or `violation`) |
| `ended` | core → Gateway, last | `cleanup` of the Worker |

The core writes `started` before it writes Start to the Worker, and starts no run after `closing`. So a run given back never ran, and no call is sent twice.

Frame caps stay (`open` and `run` may use the larger run cap); the 3 MiB total counts per run and direction. A relay violation ends that core and its runs only. The new limit kind is `cpu_time`.

## S8 Limits and security

File, network and child process rules do not change. No fallback, no elevation.

| Limit | Value | Who enforces it | What it is worth |
| --- | --- | --- | --- |
| Heap of a script | 64 MiB, hard ceiling 96 MiB | Our allocator in the Worker | Own limit. Holds while the engine is intact |
| Own time of a script | 4 s CPU time of its thread | Engine interrupt; watch at 6 s | Own limit. Waiting and a busy PC no longer count |
| Stack | 256 KiB | Engine | Own limit |
| Calls, bridge, output, T of a run | S2, S6 | Core | Holds against a broken engine in total, but a broken-out script can spend another run's share |
| Commit of a Worker | 1024 MiB, below | Job | OS limit for all 8 together |
| CPU of a Worker | 240 s user time over its life | Worker-only Job (`JOB_OBJECT_LIMIT_PROCESS_TIME`) | OS limit for all together; ends the Worker |
| Process count | 1 | Job | OS limit, unchanged |

- **Heap.** The Worker uses its own allocator (the `Allocator` trait of the present rquickjs, given to `Runtime::new_with_alloc`), with the engine's own limit off. It never returns NULL, because the open engine errors below lie on that path.
  - *64 MiB:* it sets a mark, and the next engine interrupt ends the script with `js_heap`. The script cannot catch it.
  - *96 MiB, also by one request, or no memory from Windows:* the allocator does not return. The run ends with `js_heap` alone and the Worker closes (S5). `observed` is the live bytes plus the request.
  - The engine asks the interrupt only once per 10,000 loop steps or calls, and never inside many built-ins, for example `repeat`, `concat`, `join`, `fill`, `JSON`, `sort`, typed arrays or the compiler. So many small objects stop at the mark. A loop that adds more than about 3 KiB per step, a long string that doubles, or one very large `repeat` or `ArrayBuffer` can pass the ceiling. 96 is 64 × 1.5, the step by which arrays grow; a `realloc` is checked before the call and by its net growth only.
  - A stop at the mark closes the Worker (S5): its other scripts go on and end normally, but it takes no new one. Measured: after 200 such stops about 80 MiB stay, more than R; no further growth up to 600.
- **Worker commit limit** L = 1024 MiB, owner decision of 2026-12-22 after the measurement of C3. Measured, outside MXC: a Ready Worker holds 1.2 MiB; one script that returns 1 MiB of numbers holds up to 68 MiB outside the engine heap, and a call with such arguments up to 78 MiB with the engine heap. Eight scripts all at the ceiling would need 1.3 to 1.4 GiB (a sum, not a measurement), so the sum of the own limits does not fit L. Measured on 2026-12-23 with a prototype of the two Worker fixes that also kept `tools.result` as text, which the call-argument case below does not use (a release test build of the Worker with rquickjs 0.15.0, its serving loop against a synthetic host, outside MXC, in a Job with a 1 GiB process commit limit, 5 runs, one PC with 16 logical processors at 23 to 63 % load): eight scripts of about 60 MiB that each send a call with 1 MB of numbers peak at 1007 MiB at worst, 17 MiB below L; with L at 896 MiB the same case aborted in 5 of 5. The margin is small. Eight scripts that each make six `tools.result` objects of 1 MB of numbers still pass L and abort (1.8 GiB without a limit, measured without the fixes, which do not change this), because those objects are also kept as trees (S15). When a Rust block is refused, the Worker ends and up to 8 runs with it (S5). Lower limits for each script or 12 GiB for a session were the alternatives. The README says this. The outer Job applies L per process, so the launcher gets the same number; it only copies fixed buffers. The commit limit of one session is 8 × L, about 8 GiB at most (before: 128 MiB per process and one Worker); the intent and the README name it.
- **Long JSON texts.** A shared array makes a long JSON text from a small heap, and parsing it takes about 50 times the text outside the engine heap (measured as above: 16 MiB of text, 835 MiB; 24 MiB, an abort of the whole Worker). The Worker measures the text without copying it into Rust memory and compares the length with the 1 MiB frame cap before it parses it; `observed` is that length:

  | Text | Over the cap |
  | --- | --- |
  | Completion value | `ResourceLimitExceeded` `worker_result_bytes`; the run ends, as before |
  | Arguments of a call | The call rejects with `argument_bytes`, as before; `observed` adds the bytes already counted |
  | `content` or structured value of `tools.result` | It throws the Error of a refused call with `limit` `worker_result_bytes`; the script can catch it and the run goes on. Before, only returning such an object failed |

- **CPU.** The core closes a Worker at 120 s; 8 scripts at 6 s fit in the rest. When the Worker ended with 240 s of user time or more and no stop is recorded, its open runs get `ResourceLimitExceeded` `cpu_time`.
- **Drive** letters are compared every second; a change ends every Worker (S5). A window of 1 s remains.
- **Scan age.** An app-package-writable item created during a Worker's life is seen only by the next Worker: up to 60 minutes plus T.
- **Engine errors at the memory limit.** QuickJS-NG 0.18.0, the pinned and newest release, has open reports and unmerged fixes for memory errors after a failed allocation ([#2000](https://github.com/quickjs-ng/quickjs/issues/2000), [#2002](https://github.com/quickjs-ng/quickjs/pull/2002), [#2007](https://github.com/quickjs-ng/quickjs/pull/2007); read 2026-12-22). With the allocator above a script no longer reaches them by using up memory; a size that overflows inside the engine is still refused there. Other engine errors stay possible (intent, "What is lost"). When an rquickjs release with these fixes exists before the release candidate is built, it is taken after the D-8 trust review; when none exists, the release goes on.
- **Kernel memory.** MXC leaves kernel memory behind per environment ([#1486](https://github.com/microsoft/mxc/issues/1486), [#1487](https://github.com/microsoft/mxc/issues/1487)). One environment per Worker instead of per script lowers the rate; the owner review before sustained use stays.
- **Side effects:** 128 calls per run and 64 runs. Registration and `allow` remain the only grant; the README says so next to `allow`.

## S9 Cleanup and the lock

**What v0.3.1 does already.** A run lock whose core has ended is removed at the next start when its run directory could be removed. So a session killed in mid-run should clear itself; that path has no Native record yet (`g-killed`). The access entries of the run directory are looked at, those of the image directory and the Worker image and the registry keys are not. What stays until the owner acts is the main lock: a core that lives and could not prove a clean end writes it, also after a slow start.

**New rule (owner decision).** Today: no new run while something may be left. New: **no new run while a process of an ended core's run may live. Other leftovers do not block; they are counted, shown by `doctor`, and removed where the product can prove they are its own.**

Why leftovers give a new Worker no access:

- An access entry counts only for a SID in the token ([AccessCheck](https://learn.microsoft.com/en-us/windows/win32/secauthz/how-dacls-control-access-to-an-object)). Windows, not the product, chooses the container and its SID. No Microsoft text promises a new one per environment, so each core **checks** it: before the spawn it reads the container SIDs in `Mappings` and in the access lists of the image directory and the Worker image, and the names in `Storage`. At Ready the Worker's SID and its container name must be in none of them. Otherwise, or when one of these reads fails, the start ends with `VerificationFailed` before any Start.
- Entries for shared SIDs (all app packages, the capability SID) would count for a new Worker. The access scan before each Worker covers them in the scanned trees as today.
- The order and inheritance of entries do not matter for a SID that no token has. A new run directory has a new name.

**Records.** Each core writes one run lock per Worker, `cleanup-uncertain.relay-<worker_id>`, in today's form, so an older version beside it still reads it. A second file `processes.<worker_id>` exists before the lock. It gets the process ID and creation time of the launcher when it is created, and of the Worker when it is identified. **No Start is sent before the Worker's line is on disk.** If a line cannot be written, the start ends with `CleanupFailed`.

**Judgement**, at each Worker start and before each Start. Before a Start the core judges first and does the cleanup of the table only when a lock would refuse the Start, then judges again: the cleanup can take some 100 ms, which the deadlines of the running scripts cannot wait for.

| State | Result |
| --- | --- |
| The core lives | Does not block; that core supervises its Worker |
| Core and every recorded process ended (ID and creation time) | Orphan cleanup as today, except that a container entry on this run's own directory no longer keeps it (content rules unchanged); then the lock and after it the second file are removed, also when the directory stays |
| A recorded process still runs | A start looks again for 5 s, then `CleanupFailed` "a process of an earlier run still runs"; the next start looks again |
| The process ID exists but cannot be opened (access denied) | Ended when the process list shows another image name than `codemode.exe` or `codemode-worker.exe`; otherwise blocks |
| Another lookup error, or a malformed file | Blocks. An unfinished last line of the second file only means "not recorded": no Start was sent |
| A lock without the second file (older version) | Today's rule |

Several sessions judge the same lock at once: a lock or second file that disappears during the judgement or before its removal counts as removed.

- **Gap.** The launcher is unrecorded for the time of one write after its creation, the Worker for the time from its creation until the core finds it (looked for every 10 ms) and writes. No script has been sent then, so such a process can hold only our own fixed code. It ends with the core: the launcher is created in the core's kill-on-close Job, a child is in its parent's Job unless breakaway is allowed ([Job objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)), and neither the Job nor the SDK allows it. That is documented; the evidence for this gap is N-05 of the full conformance run (the parent dies during creation).
- **Main lock.** The relay core no longer writes it: after a failed or slow start or a forced stop its run lock stays, and the table decides. `codemode run-code` and conformance keep today's main lock.
- **Leftovers.** `doctor` shows the run directories (`runDirs`, as today) and a new count of single-container entries on the image directory and the Worker image, which means leftovers only while no Worker runs. Registry keys are not counted: without the SID they cannot be told from another app's.
- **Inside a session** the end check of one Worker may still run while another gets a Start. That is allowed, because its core lives.
- **README** (both languages), for a main lock and for a run lock that keeps blocking:
  1. End all Host sessions that use the tool. `Get-Process codemode, codemode-gateway, codemode-worker -ErrorAction SilentlyContinue` must print nothing; if it does not become empty, restart Windows.
  2. `(Get-Acl <path>).Sddl` for the installed version's directory and its `codemode-worker.exe`: neither contains `S-1-15-2-` followed by seven numbers (`S-1-15-2-1` and `S-1-15-2-2` are normal groups). If one does, or the command fails, keep the lock and report it.
  3. Delete the file that `codemode doctor --json` names, and for a run lock also its `processes.` file. The next `run_code` starts a new Worker.

## S10 Hosts and versions

| Host | Source, read 2026-12-22 | Fact |
| --- | --- | --- |
| Claude Code | [mcp](https://code.claude.com/docs/en/mcp) | Entry `timeout` (ms) caps a whole call. A stdio call with no response or progress fails after 30 min; a longer entry `timeout` extends that. A main-conversation call over 2 min becomes a background task; subagent calls do not |
| Codex 0.179.0 | [rmcp_client.rs](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/codex-mcp/src/rmcp_client.rs), [plugin_config.rs](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/codex-mcp/src/plugin_config.rs), [mcp_types.rs](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/config/src/mcp_types.rs) | Default tool timeout 300 s, set by `tool_timeout_sec`. Unknown keys of a plugin entry are ignored |

- The shared entry in `.mcp.json` sets `"timeout": 3720000` and `"tool_timeout_sec": 3720` (3687 s plus a margin of 33 s). This replaces "no timeout key" (P5-4). `claude plugin validate` accepted both keys on a copy with 3660; no session was run with them, so the Host smoke confirms it.
- No progress notifications: they need a `progressToken` and do not extend Claude Code's `timeout`.
- Both Hosts run `run_code` calls of one turn one after another by default, so parallel runs come from background calls and subagents.
- IPC and relay are version 3; the version check refuses mixed binaries. Profile ID stays `P0`. Release **0.4.0**: a script that used a result without `await` no longer works.
- `run_code` description: "Runs JavaScript in an isolated Worker with no file, network or process access. Each call gets a fresh JavaScript runtime. Call allowed tools with await tools.call(server_id, tool_id, args); tools.search(query) and tools.describe(server_id, tool_id) discover them. All three return Promises; Promise.all, allSettled and race work. tools.wait(ms) resolves after ms and sends nothing: to poll, wait between status calls. A run ends only after every call and wait it started has finished. At most 8 calls run at once and may finish in any order: await writes one by one when order matters. The value of the last expression statement is returned as JSON; there is no top-level return. No other timers. The input argument is ignored. timeout_seconds: 1 to 3600, default 120. Limits: 64 KiB code, 128 calls, 1 MiB result."

## S11 Tests and conformance

**Synthetic server:** it keeps 16 tools. `slow` takes optional `ms` (1 to 3,600,000; default 7,000) and `meet` (2 to 64). With `meet` n, a call answers as soon as n such calls wait, newest first; `ms` is then the longest wait, after which the call answers with a tool error.

**Long times:** every bound of S6 is tested at T = 3600 with fake clocks. Once for this change, one real run in Claude Code with `timeout_seconds` 3600 and a synthetic call of 1,900 s (its limits are 2 and 30 minutes), and one of 330 s in Codex (its default is 300 s).

**Native relay rows** (synthetic tools, reviewed fixed scripts, ignored tests of the Gateway workspace):

| Row | Shows |
| --- | --- |
| `g-echo`, `g-deny`, `g-discover`, `g-errors`, `g-slow` | As today with `await` |
| `g-shared` | 8 scripts in one Worker, their calls answered together (`meet` 8) and crossed; each gets its own result |
| `g-shared-heap` | One script passes the mark while seven compute: it gets `js_heap`, the seven end normally, the Worker takes no new script. Then one passes the ceiling while seven have a call open: the same, and the next run gets a new Worker. Those seven are a new fixture whose open call lasts 10 s; each returns 499999 |
| `g-shared-end` | The Worker process is ended with calls open: all its runs fail, calls are `outcome_unknown` and were sent once, runs in a second Worker finish |
| `g-killed` | The Gateway is killed with 8 scripts running, and once with an idle Worker: no process stays, and the next Gateway's `run_code` starts without the owner. After that start the run directories are gone and the snapshot (`Mappings`, `Storage`, `Packages`, named objects, access lists of the image) equals the one before the kill; this shows whether leftovers are rare. It replaces the expected refusal in today's kill samples, which their own guard file causes |
| `g-full` | 64 scripts at once in 8 Workers, all right; every cleanup Verified; no residue between two snapshots. MEASURE: start times and private bytes per process, for the README |

If `g-full` does not pass, the release lowers the number of Workers to the largest that passed, and the texts with it.

**Isolation fixes: Worker unit tests.** From the measurement matrix (17 ways for one script to fail beside seven and 4 long texts), only the rows whose behaviour changes become tests, each with a sibling that has a call open and ends right. The other rows keep the tests they have; the measurement harness is not kept.

| Test | Shows |
| --- | --- |
| One request over the ceiling (`ArrayBuffer`) | `js_heap` and no `Closed` for that run; the sibling ends; alone, or as the last one not abandoned, the Worker ends |
| Ceiling with its own call open | The reply that comes later changes nothing |
| Cancel before the ceiling | No frame; the script counts as abandoned |
| Block that Windows refuses (allocator test) | `observed` is live bytes plus the request |
| Shared array of 24 MiB of text as completion value, `tools.result` value and call arguments | `worker_result_bytes`; `worker_result_bytes`, caught, and the run completes; `argument_bytes`, caught, nothing sent; each with `observed` the length of the text |

**Isolation fixes: core and relay tests.**

| Test | Change |
| --- | --- |
| `relay.rs` `the_ceiling_gives_its_run_js_heap_and_ends_the_others` | The fake Worker goes on after the Error: the run gets `js_heap`, the other one its result, then `ended`. Renamed |
| `native_g` | The verdict of the second `g-shared-heap` set is that of the first; `heap_sets_need_the_named_end_of_every_script` with it |

The core needs no new test: `a_result_without_closed_is_answered_after_a_second` covers its path.

**Isolation fixes: Gateway reply size.**

| Test | Shows |
| --- | --- |
| New, `guard.rs` unit: id scan | `id` first and last, spaces, nested and quoted `id`, escapes in values, one byte per chunk; no id, two ids, `method`, an escaped top-level key, an `id` of another form or over u64, bytes after the object: violation |
| New, `tests/guard.rs`: long line | A reply over 1 MiB + 4 KiB is dropped, the next line passes, the link is open; over 16 MiB or 5 s closes; an unwanted one keeps the link, the 33rd in a window is `OutsideWindow`. A notification or server request over the line cap, escaped keys included, and an `initialize` reply over it close the link |
| `synth_framing_violations_close` | The unfinished over-cap line ends as `Incomplete` at 5 s |
| New, `tests/downstream.rs`: sibling | A 2 MiB reply with `id` last: that call fails, the other run's open call and this scope's next call succeed, one cancellation, a second reply is late; in mode G the error has `limit` and `observed` |
| `over_cap_complete_reply_cancels_once_on_an_open_connection` | Also: the same scope calls again with success |
| `remote.rs`: head, error body, JSON, SSE, raw total and resume cap rows | Their events lose the transport close; chunk-line rows keep it. A `server/discover` or `initialize` over a cap still latches |
| `a_raw_size_cap_is_a_resource_limit_with_the_receipt_kept`, `learn_bounds` | After a size cap the link is open and the next request succeeds |
| `learn_a_cap_on_one_post_ends_every_open_call` | Renamed `..._fails_only_that_call` |

**Conformance harness.** The full existing run is repeated, because IPC, supervision and Worker change; by D-20 also `host-nested` in both Hosts, `elevated-host` and the Ctrl-C steps. Changes to the frozen set:

| Case | Change | Permission |
| --- | --- | --- |
| `budget` | New item `cpu` (fixture `budget-cpu`): its test policy sets the CPU limit to 2 s. `matched`: no Cancel or Host stop recorded, user time 2 s or more, ended before the run deadline, launcher exit 0, `Verified` | Owner, 2026-12-22 |
| `budget` | `budget-memory`: own cap L + 64 MiB instead of 192 MiB, and 2 GiB of free commit required, so the real limit is reached | Proposal |
| `concurrent-isolation` | Same case and verdict; "1 per Gateway" becomes "1 per core process" | Text only |

The drive change has no Native case: a unit test with the fake backend covers it.

**Host smoke (owner-approved):** synthetic tools only. In both Hosts: the timeout keys, several runs at once with a search answering beside them, and ending the Host while runs are active, and once with an idle Worker, after which no process is left and a new session's `run_code` starts. The README gives the memory measured in `g-full` and, named as a limit, 8 × L.

## S12 Contracts that change

| File | Lines and sections |
| --- | --- |
| AGENTS.md | First line and "Run generated code only in a fresh Worker" become "Run generated code only in a fresh JavaScript runtime inside an MXC Worker; a Worker serves one session and at most the scripts and time of ipc-protocol §3". "per-run Ready observation" becomes "Ready observation of each Worker and the check before each Start" |
| product.md | §1 (fresh Worker for each run), §2 (Worker reuse, Promise parallel calls), §3 (`run_code` 20 s, load sentence), §5 (rows Worker reuse, Promise parallel calls, Concurrent Workers), §6, §8 R-07 |
| decisions.md | New D-21: the owner decisions and accepted losses of the intent. Notes on D-1, D-2, D-6, D-9, D-11, D-14(7) and (8), D-17(5), D-19 (scan per Worker) and the round 14 note (one-shot Worker) |
| native-gate.md | §1 (structure, R-07, R-12), §3 (Ready on every run), §4 (limits, test policy), §5 (scan and drives per Worker), §6 (one Job set per run, output cap, Cancel, preparation, termination, run lock admission, container SID check before Start), §8 (N-05, N-06, N-07), §9 (concurrent limit, hard stop, reclamation lock and owner recovery) |
| run-code.md | §1 to §7; §3 also the own allocator |
| ipc-protocol.md | §1 to §5: states per Worker and per run, envelope, limits table with the two numbers, `Closed`, meaning of `completed` and `deferred` |
| gateway.md | §1, §3, §7, §10.2, §10.4, §10.6 to §10.8, §10.11, §11.1 to §11.6, §11.8 to §11.12, §12.7, §12.9, §12.10, §13.4, §13.7 |
| conformance.md | §3, §4, §6, §7, §9, §10 |
| workspace.md | §2 (Worker features; the rule that allows `unsafe` in the Worker only for Native checks and image loading gets two more uses: the allocator and the thread CPU time) and the plugin entry paragraph. The rquickjs code behind the `Allocator` trait goes through the D-8 trust review |
| README.md, README.ko.md | Script form, limits, shared Workers and what is lost, `parallel`, one call can end others, time limits, lock steps (S9), upgrade note |
| plugins/local-codemode/.mcp.json, versions | The two timeout keys; 0.4.0 in both workspaces and the plugin manifest |

**Isolation fixes, on top of the merged contracts.** No IPC or relay version changes.

| File | Change |
| --- | --- |
| ipc-protocol.md | §1: the script at the ceiling moves from "ended at once" to its own rule beside "does not react"; the closing table (a ceiling with neighbours is announced as `unresponsive`). §3: the JS heap row |
| run-code.md | §3: the heap bullets; a text over the cap is refused before parsing, and `tools.result` throws. §6: `memory` ends at the ceiling, not at the mark |
| gateway.md | §11.4: `observed` of `argument_bytes`, `worker_result_bytes` (the length of the text) and `js_heap` (also a refused block); `tools.result` as a path of `worker_result_bytes`; a new row for a reply over 1 MiB or an HTTP size cap (bytes read; on HTTP a lower bound). §10.7: the oversized reply rule of S3, excepted from the bytes a request is charged. §10.8 and §11.6: "receive cap, oversized reply" in the outcome tables. §13.4, §13.7: a size cap of a tool request ends it alone; violations and start requests latch |
| conformance.md | §6 C-12 worker: the ceiling and long texts; §9 L-07 (every row, head, error body, JSON body, SSE event, raw total, one-byte chunk overhead, notification flood and endless stream: the cap ends its request instead of latching, and the next one succeeds) and L-14 (only a session loss ends every open call); §10 `g-shared-heap` |
| workspace.md | The limit row: at the ceiling the Worker reports the run; it does not exit for it |
| decisions.md | A note on D-21: the decision of 2026-12-23; the hard heap ceiling leaves the list of what ends other scripts |
| README.md, README.ko.md | What ends other scripts: a crash, the process memory limit or the CPU limit, not the memory limit of one script; an oversized reply fails only its call, named under limits and no longer under "One call can end others" |

## S13 Acceptance

- Each rule of S1 to S9 has a test that fails without it; the AGENTS.md commands of both workspaces exit 0.
- 64 runs wait on `slow` at once on fake cores while a search and an H call answer; the 65th gets the `Busy` text after 60 s, or starts when a place becomes free before that.
- 8 calls of one run overlap and the ninth starts when one ends; with `"parallel": false` they never overlap.
- No frame, result, budget or cancel of one run reaches another run of the same Worker, also with crossed, late and forged run IDs.
- A session end with 64 active runs finishes within 16 s on the paused clock.
- Every row of the S9 table has a test, with a process ID used again, an access-denied lookup, two judgements crossing, a process that ends late, and a core that dies before each write. After a failed start, a slow start and a forced stop the next run starts once the processes have ended.
- A Worker whose container SID or name was seen before gets no Start.
- The allocator never returns NULL to the engine in any heap test.
- The siblings of a script at the ceiling, of a refused engine block, of a text over the cap and of an oversized server reply end normally, and the server stays usable (S11, "Isolation fixes").
- The rows of S11 match. An unrun row is reported as NOT_RUN, never PASS. No MEASURE value is left open before the release candidate.

## S14 Measured facts

One development PC, 2026-12-22. They are observations, not limits.

| What | Conditions | Result |
| --- | --- | --- |
| Start and end cost of a run, median / maximum | v0.3.1, n runs started at once | 1: 2.4 / 2.7 s; 2: 2.2 / 2.5 s; 4: 3.4 / 4.2 s; 8: 5.8 / 5.9 s; all good |
| The same with 16 at once | As above | 0 of 48 good: all exceeded the 10 s preparation limit; cleanup verified, no lock |
| Time a run adds | v0.3.1 | p50 1.3 to 1.6 s, p95 2.7 to 4.0 s; on a slow PC 1 of 120 went over 10 s, the reason for the 30 s of S6 |
| Private bytes per run | v0.3.1 | About 23 MB, of it the Worker 1.4 MB |
| Runtimes with a typical script in one process | One-off test program with the Worker's engine settings, outside MXC | 8: 11.6 MiB; 64: 75 MiB |
| Runtime with its thread, created and closed | Same program | 0.4 ms median |
| One script over its heap limit, seven computing | Same program, engine's own limit, 1,000 rounds | No crash, no wrong neighbour; up to 90 MiB stayed after the end, cause not known |
| Siblings of a failing script, 2026-12-23 | Conditions of S8, 3 rounds each | 17 ways to fail and 4 long texts: all seven siblings right. Without the fixes no sibling lived at the ceiling or at 24 MiB of text |
| Worker commit peak, 2026-12-23 | Conditions of S8 | Eight heavy scripts of about 60 MiB: 1007 MiB at worst (S8) |

## S15 Open points

Not in 0.4.0:

- A collection before the `js_heap` verdict: cyclic garbage can fail a script whose live data fits. Whether the engine's collector is safe at every place it asks the interrupt is not examined.
- `tools.result` kept as text instead of trees: until then heavy use in eight scripts can pass L (S8).
- A run that loses a server, after a crash of the server or a changed tool list during an open call, stays without it until the run ends.
- A thrown error's name and message are copied into Rust memory in full before they are cut to 1 KiB; this is no tree, and outside the three fixes.

Rejected:

| Idea | Reason |
| --- | --- |
| A lock around JSON conversions | A `toJSON` callback re-enters it and a parked script would hold it: deadlock; it gives no margin |
| A memory limit as a share of the PC's memory | The limit and its test results would differ from PC to PC, and a share says nothing about what is free |
| A check of free commit before a Worker starts | A snapshot; a Ready Worker takes 1.2 MiB, so it would refuse starts that work |
| Higher limits | They move the edge and raise what one session can take |

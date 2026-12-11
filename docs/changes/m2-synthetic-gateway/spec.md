# Spec: M2 synthetic Gateway, first change

Status: approved 2026-12-11 by owner (chat); sha256 a17003a16c3f643495a0e2e96d54783d880212f6bb952936273ab8a708790089

## Goal

Ship `codemode-gateway.exe`, a stdio MCP server for Claude Code and Codex that serves mode G discovery
(`search_tools`, `get_tool_definition`, an unavailable `run_code`) or mode H Broker-direct tools over one fixed
synthetic MCP server, with one Broker decision, bounded I/O and admission, result preservation and two MCP generations,
without changing the gated core images ([intent](intent.md)).

## Rules

Terms: "Host" is the Host app (Claude Code or Codex) connected over stdio; "synth" is the synthetic server; "root" is
the repository root found by R2; "send start" is the moment the Gateway begins writing a message to synth's stdin.

### R1. Layout, dependencies and build

- `crates/codemode-gateway/` holds package `codemode-gateway` (library and binary `codemode-gateway`) and is the root of
  its own Cargo workspace with members `.` and `synth`. `crates/codemode-gateway/synth/` holds package
  `codemode-synth-server` (binary `codemode-synth-server`). The Gateway workspace has its own tracked `Cargo.lock`.
- The root `Cargo.toml` gains only `exclude = ["crates/codemode-gateway"]`. The root `Cargo.lock`, the four core crates,
  `.cargo/` and `rust-toolchain.toml` do not change.
- Workspace settings equal the core: edition 2024, resolver 3, rust-version 1.100.1, Apache-2.0, `publish = false`,
  `unsafe_code = "deny"`. The only exception is the module of R6 that puts the Gateway in a Job; it allows `unsafe`
  for those Windows calls alone, each with a safety comment. Builds run from the repository root with the root
  `.cargo/config.toml` in effect (hardening) and output under `target/gateway/`.
- Direct dependencies and features, each a subset of the owner-approved trust review record
  (`.work/rmcp-review/`, approved 2026-12-11):
  - `rmcp = "=3.13.0"`, `default-features = false`, features `server` and `transport-child-process` (kept so that the
    resolved graph equals the reviewed one; the child transport API is not used);
  - `tokio` with `rt`, `io-std`, `io-util`, `process`, `sync`, `time`, `macros`;
  - `windows = "=0.101.0"` with `Win32_Foundation`, `Win32_Security`, `Win32_System_JobObjects`, `Win32_System_Threading`;
  - `serde`, `serde_json` at the reviewed versions.
- Lock and graph equality: the Gateway `Cargo.lock` holds exactly the approved registry packages (name, version, source,
  checksum) plus the two local packages, and no other source; the resolved Windows features of every registry package
  equal the approved record. Any difference needs a new review before it is compiled.
- Neither package depends on codemode-protocol, codemode-sandbox, codemode-cli, codemode-worker, mxc-sdk or rquickjs.
  The Gateway installs no tracing subscriber and has no network client code. Its only child process is synth (R6).

### R2. Settings, profiles and registration

- Root: only from the canonical path of the running executable, which must be
  `<root>\target\gateway\x86_64-pc-windows-msvc\(release|debug)\`, with `Cargo.toml` and `.local` in `<root>`. Links and
  reparse points on the path are refused. cwd, environment variables and project content are not used (the gate table
  rule of [native-gate §4](../../specs/native-gate.md#4-capability-acceptance)).
- File: git-ignored `<root>/.local/config/gateway.json`, at most 64 KiB, read once at start and then fixed.
- Format:
  `{"version":1,"profiles":{"<name>":{"mode":"G"|"H","host":"claude-code"|"codex","record":true|false}},
  "servers":[{"server_id":"synth","allow":["<tool_id>", ...]}]}`.
  Names match `[a-z0-9-]{1,32}`. Unknown fields, duplicate names or entries, a server other than `synth`, a tool outside
  the R6 catalog, a missing file, or a link or reparse point refuse the start. `servers` may be empty and `allow` may be
  empty; both authorize nothing (R5).
- A profile is one trusted mode decision for one Host (D-13 item 3, added by this change). Launch arguments select a
  profile by name only; they cannot set the mode, the Host or an allow entry.

### R3. Start, mode, hints and Host identity

- Commands: `codemode-gateway serve --profile <name>` and `codemode-gateway doctor --profile <name>`. Any other argument,
  or an unknown profile, refuses the start.
- `serve` order: root, settings, profile, environment hint check, Job (R6), then MCP on stdin and stdout through the I/O
  guard (R7). A refused start writes one fixed line to stderr naming the cause and the fix, writes nothing to stdout and
  exits non-zero.
- Environment hint, read once at start from `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`:

| Profile mode | Value `1` | Value `0` | Absent or other |
|---|---|---|---|
| G | `contradiction`: refuse the start (message names the variable and the fixes of [gateway §1](../../specs/gateway.md#1-execution-modes)) | `match` | `UNVERIFIED` |
| H | `match` | `UNVERIFIED` (H with Host Code Mode off is allowed, outside H claims) | `UNVERIFIED` |

  No other variable changes behavior.
- Host identity: the client name is read from initialize (2025-11-25) and from the client identity of every 2026-07-28
  request. Expected names: `claude-code` for host `claude-code`, `codex-mcp-client` for host `codex`. A different name
  refuses that request with a JSON-RPC error, on every request where it appears (a later contradictory request is
  refused even after an accepted one). Where the revision requires client identity and it is missing or malformed, the
  request is refused; where the revision allows it to be absent, the result is `UNVERIFIED` and the request proceeds.
- The mode never changes during a process. The tools capability advertises `listChanged: false`.

### R4. Tools per mode

- G lists exactly three tools and H never lists them:
  - `search_tools {query: string (1–256 chars), cursor?: string}`: case-insensitive substring match over tool_id, title and
    description of tools that are allowed (R5) and in synth's current tools/list; 20 items a page, ordered by
    (server_id, tool_id). `cursor` is the decimal offset the previous page returned; any other value is `InvalidRequest`.
    Result `structuredContent`: `{items:[{server_id, tool_id, title?, description}], next_cursor?}`, and one text block
    holding the same JSON.
  - `get_tool_definition {server_id, tool_id}`: an allowed tool present in synth's current tools/list returns
    `{server_id, tool_id, title?, description, input_schema, output_schema?}`.
  - `run_code {code: string, input?: any}`: passes admission and the input cap, then returns `UnsupportedFeature`. No Worker,
    child process or downstream message, also when synth is already running.
- H lists one tool per tool that is allowed and in synth's current tools/list, named `<server_id>__<tool_id>`, with
  title, description, inputSchema and outputSchema. Annotations are not forwarded, so Host permission rules cannot loosen
  on downstream claims. An H call maps the name back, runs R5, then sends one downstream tools/call; it does not fetch
  the definition again.
- Descriptions and titles are untrusted text: control characters other than newline are removed and each is cut to
  1,024 characters with a marker. They grant nothing.
- Host-facing list responses carry the most conservative cache hints the session revision defines (TTL 0, private).
- In H, a tool whose definition the Host session's revision cannot express (for example a non-object `outputSchema` root
  for a 2025-11-25 Host) is left out of that tools/list response and counted; the SDK never strips it silently. G search
  and definition lookup are unaffected, since they return definitions as application JSON. A direct H call to such a tool
  is decided like any other call (R5) and its result follows R8; no metadata is kept between requests for it.
- Resources and prompts are not advertised; their methods get JSON-RPC `-32601`.

Denial is indistinguishable per route (no existence oracle):

| Route | Not allowed, unknown, or no registration | Malformed input |
|---|---|---|
| G `search_tools` | The tool is absent from the items; no other signal | `InvalidRequest` result |
| G `get_tool_definition` | `AuthorizationDenied` result, same detail for both | `InvalidRequest` result |
| H tools/list | The tool is absent | — |
| H tools/call (also any G-only name in H and any synth name in G) | JSON-RPC `-32602` "unknown tool", same message for both | JSON-RPC `-32602` "invalid arguments" |

### R5. Broker decision

- One function decides every path: `decide(&Registration, &Principal, Target) -> Decision`, where `Target` is
  `Server(server_id)` or `Tool(server_id, tool_id)` and `Principal` is the profile's mode and Host. Its inputs carry no
  annotation, description, tool output, argument content or Host claim.
- `Server(id)` is allowed only when `id` is registered with a non-empty `allow` list; `Tool(id, t)` only when `t` is in that
  list. Starting synth and every downstream tools/list need `Server` allowed, and every downstream tools/call needs `Tool`
  allowed. With no allowed server, search returns empty items, the H list is empty, and definition and H calls are
  denied, all with no synth start and no downstream message.
- All downstream messages pass one send function, which counts per method at send start. Tests read these counters and
  the synth start counter; no path writes to synth without going through it.
- Arguments must be a JSON object within the input cap. Per-argument and target semantics are M3
  ([gateway §2](../../specs/gateway.md#2-server-registration-and-authorization)); synth tools have no targets.

### R6. Synthetic server, child supervision and the downstream connection

- synth is our own fixed code. It reads no files, opens no network, starts no process and reads no environment variable.
  It takes no argument, except `--legacy-only` (serve only 2025-11-25, and answer `server/discover` with JSON-RPC `-32601`
  as a server of that revision does), which only tests use. Catalog:

| tool_id | Behavior |
|---|---|
| `echo` | text block with the arguments as JSON, `structuredContent` = arguments |
| `annotated` | as `echo`, with annotation `readOnlyHint: true` |
| `blocks` | fixed text, image (PNG), audio (WAV), resource link and embedded resource blocks in that order, each with `_meta` |
| `fail` | `isError: true` with one text block |
| `rpc-error {code?}` | a JSON-RPC error instead of a result: code `-32000` by default or `-32002` when asked, a fixed message containing a canary string |
| `scalar` | `structuredContent` that is a JSON number (not an object) |
| `slow` | answers after 7 s |
| `big` | one text block of 1 MiB + 1 byte |
| `medium` | one text block of 200,000 ASCII characters (Host output-limit observation) |
| `notify` | sends `notifications/tools/list_changed`, then answers as `echo` (under 2026-07-28, where list changes need a subscription, this is a deliberate fault injection) |
| `notify-during {bytes}` | before answering, sends log notifications totalling `bytes` (at most 2 MiB) |
| `notify-after {count}` | answers as `echo`, then sends `count` (1–64) log notifications |
| `forge` | a result whose `_meta` carries the Gateway origin key of R8 |
| `input-required` | under 2026-07-28, an additional-input reply instead of a result; under `--legacy-only`, a fixed tool error |
| `task` | under 2026-07-28, a task reply instead of a result; rmcp delivers it only to a client that declared tasks, so against the Gateway (which declares none) it arrives as JSON-RPC `-32021`; under `--legacy-only`, a fixed tool error. The Gateway's handling of a task reply that arrives anyway is tested with a scripted peer |

  Every synth tools/list response carries a positive cache TTL hint (3,600 s), so tests can show it is ignored.
- Job: at `serve` start, before any child exists, the Gateway creates a Job object with
  `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, holds its only handle (not inheritable) until process exit and assigns its own
  process to it. The Gateway never terminates that Job and never closes the handle itself; it is parent-death containment
  only. If that fails, the Gateway serves but never starts synth; requests that need synth get `ServerUnavailable`, and doctor reports
  the failure. A child created afterwards is in the Job from creation, so the Gateway's death at any moment ends synth.
- Start: on the first request that needs synth and is allowed by `Server`, once per Gateway process, from the canonical
  path `codemode-synth-server.exe` in the Gateway executable's directory (no link or reparse point), no arguments, cwd =
  that directory, environment cleared except `SystemRoot`, stdin and stdout piped through the I/O guard (R7), stderr
  discarded. The Gateway starts it with Tokio's process API and hands rmcp the guarded pipes; rmcp's child transport is
  not used.
- Client lifecycle: prefer 2026-07-28 with 2025-11-25 as the legacy fallback; the downstream peer's SDK list cache is
  disabled before its first request, with no stale fallback. A negotiated revision outside the two closes the connection
  with `ProtocolError`. Start and negotiation count against the requesting request's deadline.
- Closed latch: a connection that closes, breaks R7's I/O rules or fails negotiation is closed for the rest of the
  process and is not restarted; later requests that need it get `ServerUnavailable`.
- Shutdown: on Host EOF, a session-ending R7 violation or a fatal error, the Gateway kills synth through its own child
  handle and waits at most 1 s for it, writes the final record version (R11) within 1 s, flushes stdout and stderr, and exits through
  process exit within 5 s in total, without waiting for the blocked stdin reader thread (a known Tokio limit). Closing the
  Job handle at process exit then ends anything left in the Job.
- Only `serve` assigns a process to a Job. doctor and in-process tests never do: tests use a Job provider seam, and the
  real self-Job is exercised only in disposable Gateway processes (AC-10).

### R7. I/O guard, admission and budgets

The values are those of [gateway §3](../../specs/gateway.md#3-budgets). The guard is the Gateway's own code between each
pipe and rmcp; rmcp sees only lines the guard passed on, through bounded in-memory pipes, so SDK buffering is bounded by
what the guard admits. The SDK line limits are set as well but are not the enforcement.

- Framing on both pipes: a line is at most 1 MiB + 4 KiB; a line must complete within 10 s (Host) or 5 s (synth) of its
  first byte; each line must parse as one JSON-RPC message. Every received byte is counted before parsing.
- Host-side violations (oversize, incomplete, unparsable, not JSON-RPC) end the session (R6 shutdown). Synth-side
  violations close the synth connection (closed latch); a request in flight ends per R8.
- Every message from the Host gets exactly one disposition at the guard, before rmcp:

| Host message | Disposition |
|---|---|
| Request `tools/list` or `tools/call` | Work: admission below |
| Request `initialize`, `ping`, `server/discover` | Control: passed to rmcp, counted in the control window |
| Notification `notifications/initialized` or `notifications/cancelled` | Control: passed to rmcp (a cancel for a waiting request removes it, below) |
| Any other request (resources, prompts, completion, logging, unknown) | Answered by the guard with JSON-RPC `-32601`, counted in the control window; rmcp never sees it |
| Any other notification | Dropped, counted in the control window |
| A response or error (the Gateway sends the Host no requests) | Protocol violation: the session ends |

- Admission: work requests take a slot; at most 1 active and 32 waiting across the process. The guard keeps waiting
  requests itself and passes a work request to rmcp only when it becomes the active one, so rmcp holds at most one work
  request plus control messages. A request arriving with all 33 slots taken gets JSON-RPC `Busy` from the guard; a waiting
  request that cannot start within 5 s gets `Busy`. A cancel for a waiting request removes it and frees its slot with no
  response; a cancel for the active request is passed to rmcp, and its slot is freed when the handler has ended (within
  its deadline) and any response has been written or discarded. A repeated cancel is a no-op counted in the control
  window.
- Control window: at most 32 control messages and 1 MiB per fixed 5 s window; excess ends the session.
- Output: one writer task owns stdout and reads one queue of at most 40 messages, fed by rmcp's responses and the guard's
  own `Busy` and `-32601` answers. When the queue is full the guard stops reading stdin until it has room, so a refusal
  never creates a task or an unbounded buffer. Each write must finish within 5 s; a blocked write ends the session. A
  response, Gateway errors included, is at most 1 MiB; the handler turns a larger result into `ResourceLimitExceeded`
  before it reaches the queue, and a larger line reaching the writer ends the session.
- In-memory pipes between the guard and rmcp hold at most 1 MiB + 4 KiB each way on each side.
- Per request: Host input 1 MiB, cumulative downstream receive 1 MiB (all bytes received from synth while it is the
  active request, notifications included), 32 downstream messages counted at send start, and a 5 s deadline from
  processing start. Exceeding any one ends the request with `ResourceLimitExceeded` or `Timeout`, never a truncated
  success.
- Every message from synth gets one disposition: a response or error whose id matches the in-flight downstream request
  goes to rmcp; a response with any other id is late or unknown and is discarded, counted as `late`, and charged to the
  outside-request window below (it never completes or changes another request; ids are never reused in a process);
  a notification goes to rmcp under the rules here; a request from synth closes the synth connection (the Gateway serves
  no downstream-initiated requests).
- Downstream notifications outside a request: at most 32 messages and 1 MiB per fixed 5 s window, and at most 32 held in
  the guard's own queue; the guard's ownership ends when it writes a line into the in-memory pipe to rmcp, which is bounded
  in bytes. Excess in the window or the queue, or a parse violation, closes the synth connection. A `tools/list_changed` during a request ends it with
  `MetadataChanged`; nothing is fetched again inside that request.
- No cache: tool metadata lives only inside the request that fetched it. Every search, definition and H list sends a new
  downstream tools/list; a failed fetch is an error, never older metadata.
- Memory is bounded by these caps; the Gateway's own memory is not claimed to be inside any Worker limit, and JSON
  decoding of one admitted line may use a multiple of its size.

### R8. Results, errors and effect state

- Presentation: when synth's result can be expressed in the Host session's revision, H success and downstream tool errors
  (`isError: true`) reach the Host with their content blocks, `structuredContent`, `isError` and block `_meta` JSON-equal
  to what synth sent. Envelope fields that differ by revision may differ, and only those in the approved revision
  difference list (R9). A result the Host revision cannot express (for example `scalar` to a 2025-11-25 Host) is
  replaced by `UnsupportedFeature`; the Gateway checks this before the SDK could convert it silently.
- Supported reply variants in this change: a complete tool result and a JSON-RPC error. The Gateway reads each
  downstream call through rmcp's variant-preserving call (`call_tool_once`), never a convenience call that folds variants
  into a generic error. An additional-input reply, a task reply or any other complete reply becomes `UnsupportedFeature`
  with `call_state: response_received`; the Gateway sends no follow-up request, polls nothing, elicits nothing and does
  not retry.
- Receipt is decided by the guard's view of the raw reply, not by SDK decoding: a complete reply whose id matches the
  in-flight call counts as received even when the SDK cannot decode it, and then becomes `UnsupportedFeature` with
  `response_received`.
- Downstream JSON-RPC errors in H stay JSON-RPC errors: same `code` (except a code mapping the Host revision defines, listed
  in the approved revision difference list, such as `-32002` to `-32602` for 2026-07-28), a fixed message "downstream error", and
  `data: {"codemode": {"error": "DownstreamError", "call_state": "response_received"}}`. The downstream message and data are
  dropped. In G, a downstream JSON-RPC error during a tools/list becomes a `DownstreamError` result.
- A Gateway-originated result has `isError: true`, one text block with the fixed message of its code,
  `structuredContent: {"codemode": {"error": <code>, "call_state": <state, H calls only>}}` and
  `_meta: {"io.github.wotjr1649.local-codemode/origin": "gateway"}`. It carries no downstream content, input value, path or
  peer message. A downstream result that carries that `_meta` key becomes `ProtocolError` (`forge`).
- Codes: `InvalidRequest`, `AuthorizationDenied`, `Busy`, `Timeout`, `ResourceLimitExceeded`, `MetadataChanged`,
  `ServerUnavailable`, `ProtocolError`, `DownstreamError`, `UnsupportedFeature`.
- `call_state` applies to H tools/call only (states of [ipc-protocol §5](../../specs/ipc-protocol.md#5-errors-and-result-status));
  discovery and `run_code` errors carry none. Nothing is retried automatically, read-only tools included.

| Cause | `call_state` |
|---|---|
| Refused before send start: decision, admission, input cap, closed latch, synth start or negotiation failure | `not_dispatched` |
| Complete reply of any variant or JSON-RPC error received, including when presenting it fails (output cap, `forge`, additional-input or task reply, `UnsupportedFeature`) | `response_received` |
| After send start and before a complete response: deadline, receive cap, synth I/O violation or exit, `MetadataChanged`, Host cancellation | `outcome_unknown` (a cancel notification is sent to synth first when its connection is still open). A reply arriving later is discarded as `late` (R7) and does not change this state |

### R9. MCP generations and golden vectors

- The Gateway server's supported revisions are exactly `2026-07-28` and `2025-11-25` (the SDK default of five is
  overridden). Host and synth revisions are negotiated independently; all four combinations are tested.
- Sequence before any test reads a vector: (1) pin the official MCP schema commit and record the two schema files'
  SHA-256 in `crates/codemode-gateway/tests/vectors/README.md` (schema files are not copied); (2) list, in that README, the
  differences between the two revisions that touch initialize or discovery, tools/list, tools/call, results, errors,
  cancellation and cache hints; (3) write the fixed vectors, each a Host request (or synth reply) with the exact expected
  Gateway output as JSON values, covering every R4 route, every R8 cause, every difference listed, absent versus null
  fields, and the unsupported-revision refusal; (4) the owner reviews the README and vectors; (5) the README records the
  SHA-256 of each approved vector, and a test fails if a vector file differs from it.
- Contract tests run the Gateway in-process with a Host client fixed to each revision, against synth started normally and
  with `--legacy-only`.

### R10. doctor

`codemode-gateway doctor --profile <name>` prints one JSON object and makes no downstream connection: root found;
settings valid; profile mode and Host; environment hint result (`contradiction`, `match` or `UNVERIFIED`, R3); whether a
kill-on-close Job can be created and configured (doctor assigns no process to it, so whether `serve` can join it is
reported only through the records below); synth executable present and not a link; rmcp version; supported
revisions; and, separately, the historical observation: the newest record whose profile, Host and mode equal the
requested profile's and whose Host revision is not `none`, reported with its revisions, Job result and time, or
`UNVERIFIED` when there is none. "Newest" is by name, whose time is the first publication of that process's record
(R11), not its last update; an observation is a negotiated snapshot and can belong to a process still running. doctor reads at most the 100 newest files of `<root>/.local/runs/gateway/` by name, each
at most 16 KiB, not a link or reparse point, parsed against the R11 schema; any other file is skipped and only counted
as `invalid_records`, and no text from it is printed. It reads no Host settings file. Detecting a duplicate Host registration of the same server
([gateway §7](../../specs/gateway.md#7-m2-design-inputs) item 11) moves to change 2.

### R11. Local records and the Host smoke

- With `record: true`, the Gateway keeps one JSON file of at most 16 KiB at
  `<root>/.local/runs/gateway/<UTC time>-<pid>.json`, the time taken once, at the first publication. It publishes a
  version whenever the content changes, starting with the first Host request it answers, and the final version at
  shutdown (R6). A Host may terminate the Gateway before or without closing stdin (the reviewed Codex source,
  rust-v0.175.0, does so on Windows); a hard termination leaves the last successfully published version, if any, which
  can omit changes from requests already answered. Each version is written to `<name>.tmp` and renamed over the file;
  every attempt checks the directory chain (created when absent) and the target for links and reparse points; the first
  publication requires the target to be absent, a later one a regular file this writer published. Writes never run on
  the Host request path and never overlap; changes made during a write go into the next version, and a change from any
  producer (a handler, the guard, a late downstream reply, synth negotiation) leads to a later version. Counters contain
  the accounting events observed when the snapshot is taken: they may include requests still in progress and omit later
  changes. Fields, all from closed sets or validated forms: profile name (R2 form), mode, Host category (`claude-code`,
  `codex`, `other` or `absent`), client version when it matches `[0-9][0-9A-Za-z.+-]{0,31}` else `invalid`, negotiated
  Host and synth revisions (one of the two or `none`), hint result, Job result, and counters per method (`initialize`,
  `ping`, `tools/list`, `tools/call`, `other`), per R8 code, of late replies and of tools left out as unexpressible
  (R4). Never arguments, results, descriptions, peer messages, environment values or raw client strings. A failed write
  prints one fixed stderr line, at most once per process, keeps the last good version and changes nothing else; later
  versions are still attempted. At shutdown, waiting for a write in progress and writing the final version share the
  single 1 s record budget of R6.
- Smoke (owner-run, synthetic only): each Host in G and in H with a session-scoped registration (Claude Code
  `--mcp-config <file> --strict-mcp-config`, and `--settings <file>` for the hint, since settings `env` overrides
  the launching shell; Codex `-c mcp_servers.<id>...` overrides), files under `.local/`, no change
  to global Host settings. Tasks: list tools; G search, definition and `run_code`; H `echo`, `blocks`, `fail`, `medium`.
  Redacted observations go to `artifacts/m2-synthetic-gateway/verification.md`; nothing is claimed for unobserved
  combinations. A client name or revision that contradicts R3 or R9 stops the change for a spec revision.

### R12. Gateway §7 inputs in this change

| Item | Disposition |
|---|---|
| 1 Host error semantics | Gateway errors: R8. The `run_code` ExecutionResult and the nesting diagnosis: change 2 |
| 2 JS error model, 3 TS declarations, 4 in-code discovery, 5 concurrent bridge calls | Change 2 (they serve `run_code`) |
| 6 Source separation | R8 |
| 7 5 s includes MCP waits | R7 for search, definition and H; re-measured in M4 |
| 8 Generation | Superseded; R9 |
| 9 Host output limit | D-13 item 4; observed in R11 |
| 10 H exposure | R4 and R7: naming, no discovery tools in H, list under admission, no definition refetch, no listChanged |
| 11 doctor | R10; duplicate registration detection in change 2 |
| 12 Mode profile | R2 and R3 |

## Acceptance criteria and assertions

Tests live under `crates/codemode-gateway/tests/` unless named otherwise. AC-1–AC-9 are the intent's; AC-10 adds the
child supervision R6 requires. Each test uses only the fixed synth catalog and finite inputs.

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC-1 Trust review | lock and feature comparison helpers; `cargo deny` on the Gateway lock | Gateway `Cargo.lock` and its resolved Windows graph | Equal to the approved record (registry packages, sources, features); only the two local packages besides; no unresolved advisory or yank | Compiling a package set that differs |
| AC-2 Image isolation | Independent Release rebuilds at the final candidate (plan) | Base `3f7bff4` and the final commit | `codemode.exe` and `codemode-worker.exe` SHA-256 equal; no diff in the core paths | Comparing a reused artifact; running either image; hashes in tracked files |
| AC-3 Mode, profile, identity, doctor | `settings.rs`, `modes.rs`, `doctor.rs` | Valid and invalid settings; G and H profiles; the env table of R3; client name match, mismatch on the first and on a later request, absent where allowed, missing where required, both revisions; doctor with a newer record of another profile, no matching record, a matching record with no negotiation, malformed, oversized and reparse-point record files, a record rewritten under the same name, and an older session's record updated after a newer session's | G lists the three tools, H only allowed tools; refusals and `UNVERIFIED` as R3; doctor reports only the matching negotiated observation or `UNVERIFIED`, still newest by name with `time` the first publication, and counts the bad files without printing their text | Mode, Host or allow taken from arguments, env or cwd |
| AC-4 Authorization | `broker.rs` | No servers; empty allow; unknown and denied tools on every R4 route | R4 denial table; synth start count and downstream list and call counts 0 where R5 says so | Any synth start or downstream message without `Allow`; a response that differs between unknown and denied |
| AC-5 Bounds | `guard.rs`, `budgets.rs` | Oversize, incomplete, unparsable lines on each pipe; every Host message class of R7 and a Host response; a request from synth; 33 and 34 concurrent requests; all slots full with repeated refusals and a stopped stdout reader; cancels for waiting, active and delivering requests and repeated cancels; 33 control messages in a window; `slow`, `big`, `notify`, `notify-during` at 1 MiB and above, `notify-after` 32 and 33; 32 and 33 queued outside-request notifications with rmcp's reader paused across a window boundary; 32 and 33 downstream messages | Session end or synth closed latch per R7; `Busy`; `-32601` from the guard; retained messages never above the R7 capacities; `Timeout` with `outcome_unknown`; `ResourceLimitExceeded`; `MetadataChanged`; exact boundaries pass | Truncated success; retry; synth restart; a second fetch hidden by a cache |
| AC-6 Preservation and generations | `results.rs`, `generations.rs`, approved vectors | `blocks`, `fail`, `rpc-error` with `-32000` and `-32002`, `scalar`, `forge`, `input-required`, `task` (and a scripted peer sending a task reply and an undecodable complete reply), a tool with a non-object `outputSchema` for a 2025-11-25 Host (scripted peer), `slow` with a deadline and with a Host cancel followed by its late reply, absent and null fields; four revision combinations; a third revision; synth TTL 3,600 and a second search after the connection closed | JSON-equal pass-through within R8; R8 error shapes and states, one downstream send per call and no follow-up; late replies discarded and counted; vector hashes equal the approved list; unsupported revision refused; second search sends again or fails | Downstream messages or canaries in Gateway output, records or stderr; silent conversion; stale metadata |
| AC-7 `run_code` unavailable | `modes.rs` | `run_code` in G, before and after synth started | `UnsupportedFeature` | Worker, child process or downstream message |
| AC-8 Host smoke | Owner-run R11 smoke | Both Hosts, G and H | Observations recorded in ignored evidence | Real servers, credentials or global Host settings changes |
| AC-9 Checks | AGENTS.md commands; the same three for the Gateway workspace; pre-commit hook | Branch head | All exit 0 | `--no-verify` |
| AC-10 Child supervision | `lifecycle.rs` (runs the built executables, finite waits, process-identity checks) | A test root `target/gateway/test-roots/<case>/` holding `Cargo.toml`, `.local/config/gateway.json` and copies of both built executables at `target/gateway/x86_64-pc-windows-msvc/debug/` under it, so R2 resolves it with no bypass; Host EOF; Gateway killed while synth runs; Gateway killed during synth start; stdin kept open while killing; in-process, a Job provider that fails (a library seam the executable cannot reach) | synth gone within 6 s in every case; with no Job, no synth start and `ServerUnavailable`; after an ordinary EOF exactly one record file and no `.tmp` file remain; once a published version shows both negotiated revisions and a completed call (awaited with a finite deadline, no fixed sleep), a kill with stdin open leaves that complete version; rewrites replace the same file, refuse a link or reparse-point target substituted after the first publication, and leave complete JSON under a concurrent read; writes never overlap, coalesce, follow idle producers (late reply, guard `-32601`) without double counting, and an older version never overwrites the final one; a write blocked at shutdown stays within the 1 s record budget; repeated failures print at most one line, keep the last good version, and a later version recovers (`record.rs`, a writer seam in `server.rs`); doctor prints complete JSON; the test runner survives | A remaining synth process; a synth started outside the Job |

## Contracts changed

- [gateway](../../specs/gateway.md): a new section holds the binding contract of R2–R11 for the implemented part; the
  header and §7 say which inputs it settles and that the rest stays design input.
- [decisions](../../specs/decisions.md): D-13 records the owner decisions of 2026-12-11 (two changes, separate
  resolution, per-Host profiles, 1 MiB output with guidance, the Gateway's own Job).
- [product §3](../../specs/product.md#3-stages): M2 is delivered in two changes; the first needs no regate.
- [workspace](../../specs/workspace.md) §1 and §2: the second workspace, its dependency graph, the rmcp trust review rule
  (exact pin, review before download and build, lock and feature graph equal to the record) and build commands; §3:
  Gateway records stay in `.local/`.
- [conformance C-23](../../specs/conformance.md#c-23): the advisory check also runs on the Gateway lock.
- [AGENTS.md](../../../AGENTS.md): the Gateway workspace commands and the read-first row. README.md and README.ko.md: status.

## Preservation

- The four core crates, the root `Cargo.lock`, `.cargo/` and the toolchain are unchanged, and the core images are
  byte-identical at the final candidate (AC-2), so the current gate row stays valid.
- IPC v1, [run-code §4](../../specs/run-code.md#4-mock-broker-registration-and-authorization) (the Mock Broker inside cli)
  and every existing test are unchanged and pass (AC-9).

# Golden vectors for the M2 synthetic Gateway (R9)

Status: R9 steps 1–5 done: the owner approved these vectors on 2026-12-11 after an independent static review, and
section 7 records the SHA-256 of each approved file. `tests/generations.rs` verifies that list before reading any vector.

Every expected value comes from the approved spec (`docs/changes/archive/m2-synthetic-gateway/spec.md`, R3–R9), the pinned
schemas and the owner decisions recorded in section 5. No vector was produced by running the Gateway.

## 1. Pinned official schema (R9 step 1)

Repository: `https://github.com/modelcontextprotocol/modelcontextprotocol`, commit
`f440e1ea5997b8d47a736435652f99ccb7b5eeed`. Hashes are SHA-256 of the exact bytes of each file at that commit (as served
by the GitHub contents API, no newline or encoding conversion). The schema files are not copied into this repository.

| Path at the pinned commit | SHA-256 |
|---|---|
| `schema/2025-11-25/schema.json` | `268a5f82ba70fd7e4b6dc4aa1e64f116f74b4d0edcb69dc046829c79dd4e97e7` |
| `schema/2026-07-28/schema.json` | `2e3a8972df2154523045cd33e388f8856b3505cbcd7d38d048f3cd3cf6c5d937` |

Both files use JSON Schema 2020-12 with `$defs`; names below are `$defs` entries. Normative comments of the
`schema.ts` files at the same commit are cited where the JSON schema cannot express a rule.

## 2. Revision differences and Gateway handling (R9 step 2)

Scope: initialize or discovery, tools/list, tools/call, results, errors, cancellation and cache hints. "Gateway
handling" is the approved spec's rule. The envelope differences the Gateway may apply (R8 "only those in the approved
revision difference list") are exactly: the lifecycle messages (D01), the location of server identity (D03), the
`resultType` field (D06), the cache hint fields (D05), and the JSON-RPC error code mapping `-32002` to `-32602` for a
2026-07-28 Host (D14). Every other field of a passed-through result is JSON-equal.

Synth fixture note (owner decision F1): rmcp, which serves synth, removes a non-object `structuredContent` from a
successful result sent to a 2025-11-25 peer and keeps the first text block that already holds its JSON. So under
`--legacy-only` the `scalar` tool arrives at the Gateway as `{"content":[{"type":"text","text":"42"}],"isError":false}`
with no `structuredContent`. The legacy-synth vectors expect exactly that wire result (plus `resultType: "complete"` for
a 2026-07-28 Host); the Gateway cannot and does not recreate the removed value. Scalar rejection (2025-11-25 Host) and
scalar preservation (2026-07-28 Host) are pinned with the 2026-07-28 synth.

| Id | Area | 2025-11-25 | 2026-07-28 | Gateway handling | Vectors |
|---|---|---|---|---|---|
| D01 | Lifecycle | `initialize` / `notifications/initialized`, `ping` | No `initialize`, `notifications/initialized` or `ping`; `server/discover` (`supportedVersions`), or a first request with inline metadata and no discovery | Host side: both lifecycles; supported revisions exactly `2026-07-28`, `2025-11-25` (R9). An inline request naming another revision is refused (`-32022`); an `initialize` proposing another revision (also `2026-07-28`) is answered with `2025-11-25`; `ping` in a 2026-07-28 session gets `-32601`. Synth side: prefer 2026-07-28, fall back to 2025-11-25; any other negotiated revision closes the connection with `ProtocolError` (R6) | 25/initialize-third-revision, 25/initialize-proposes-2026, 25/g-discovery, 26/lifecycle-discover, 26/h-inline-legacy-synth, 26/h-negotiation-third-revision |
| D02 | Request metadata, identity, logging | `_meta` optional; identity in `InitializeRequestParams.clientInfo` (required); `logging/setLevel` | `RequestMetaObject` required on every request: `io.modelcontextprotocol/protocolVersion`, `io.modelcontextprotocol/clientCapabilities`; optional `io.modelcontextprotocol/clientInfo`; optional `io.modelcontextprotocol/logLevel` replaces `logging/setLevel`, and without it a server must not send request log notifications; `ListToolsRequest.params` required | R3: identity from `initialize` (2025) and from every request (2026); mismatch refused on every request, also after an accepted one; absent where allowed is `UNVERIFIED` and proceeds; missing or malformed where required is refused. Missing, `null` or malformed required metadata (also absent `params`) is refused. The Gateway advertises no logging; `logging/setLevel` gets `-32601`; log notifications from synth in a 2026-07-28 session are deliberate fault injections (`notify-during`, `notify-after`, the receive-cap case) | 25/initialize-identity-mismatch, 25/initialize-identity-missing, 26/lifecycle-discover, 26/h-scripted-replies #10 |
| D03 | Server and result identity | `InitializeResult.serverInfo` (required); result `_meta` open | `DiscoverResult` has no `serverInfo`; optional `_meta["io.modelcontextprotocol/serverInfo"]` (`ResultMetaObject`) | Gateway identity in the location of the session's revision; result and block `_meta` from synth pass unchanged; the Gateway origin key in a downstream result is `ProtocolError` (R8) | 25/g-discovery, 26/lifecycle-discover, 26/h-scripted-replies #5, 25/h-modern-synth #7 |
| D04 | Capabilities | `tasks` in client and server capabilities, `Tool.execution`, `ClientCapabilities.roots.listChanged` and `notifications/roots/list_changed` | Core task members and `ToolExecution` removed (task extension in `extensions`); roots list-change capability and notification removed | Gateway advertises only `tools: {listChanged: false}` in both (R3); declares no tasks, extensions or roots downstream and requests no roots feature; capabilities and annotations grant nothing (R4, R5) | 25/g-discovery, 26/lifecycle-discover |
| D05 | Cache hints | No hint fields on list results | `CacheableResult` (`ListToolsResult`, `DiscoverResult`): required `ttlMs` (integer >= 0), `cacheScope` (`public`/`private`) | Host lists: `ttlMs: 0`, `cacheScope: "private"` for a 2026-07-28 Host, no hint fields for 2025-11-25 (R4); synth's positive hint (3,600 s, also `public` from a scripted peer) is ignored: every search, definition and H list sends a new downstream tools/list, and a failed fetch is an error, never the earlier result (R7) | 25/g-discovery, 25/g-display-and-closed, 26/lifecycle-discover, 26/g-list-downstream-error, 26/h-empty-allow |
| D06 | Result discriminator | No `resultType` | `Result.resultType` required (`"complete"`, `"input_required"`, extension values such as `"task"`) | `resultType: "complete"` on every result to a 2026-07-28 Host, absent for 2025-11-25; any complete reply that is not a complete tool result, or that cannot be decoded, is `UnsupportedFeature` / `response_received` (R8) | 26/h-inline-legacy-synth, 26/h-scripted-replies |
| D07 | Tool input schema | `Tool.inputSchema` with root `type: "object"` | Root `type: "object"` still required; any JSON Schema keywords | Passed JSON-equal, including composition, `$ref`/`$defs` and conditional keywords, in H lists and G definitions (R4) | 25/g-display-and-closed #2, 25/h-unexpressible-and-null #1, 26/h-scripted-replies #1 |
| D08 | Tool output schema | `Tool.outputSchema` root `type: "object"` | Any JSON Schema object (array, scalar, union roots) | H: a tool whose `outputSchema` the Host revision cannot express is left out of that list and counted; a direct call is still decided by R5; a 2026-07-28 Host gets it JSON-equal. G returns it as application JSON (R4). Source in all three cases is a valid 2026-07-28 peer | 25/h-unexpressible-and-null, 25/g-display-and-closed, 26/h-scripted-replies #1 |
| D09 | Structured content | `structuredContent` optional object | Any JSON value, including `null` | Non-object or `null` to a 2025-11-25 Host: `UnsupportedFeature` / `response_received`, never a text conversion; to a 2026-07-28 Host: JSON-equal; absent stays absent (R8). See the synth fixture note above for `--legacy-only` | 25/h-modern-synth #4, 25/h-unexpressible-and-null, 26/h-modern-synth #3, 26/h-scripted-replies #5 |
| D10 | Additional input | None | `InputRequiredResult` (`resultType: "input_required"`) with `inputRequests` and/or `requestState` (at least one); a follow-up call may carry `inputResponses` and `requestState` | `UnsupportedFeature` / `response_received`; no follow-up, no elicitation (R8). Under `--legacy-only` synth returns a fixed tool error, passed through | 25/h-modern-synth #8, 26/h-scripted-replies #7, 25/h-legacy-synth #6 |
| D11 | Tasks | Core task types, `CallToolRequestParams.task`, wrapped `CreateTaskResult` (`{task: {...}}`, `ttl`, `pollInterval`) | Task extension `io.modelcontextprotocol/tasks`, flattened task reply `resultType: "task"` (`ttlMs`, `pollIntervalMs`) | A task reply of either shape is `UnsupportedFeature` / `response_received` with no polling (R8). Normal synth refuses the undeclared task with JSON-RPC `-32021`, passed as a downstream error (R6) | 26/h-scripted-replies #2, 26/h-legacy-scripted-peer #3, 25/h-modern-synth #9, 26/h-modern-synth #8 |
| D12 | Content blocks | text, image, audio, resource_link, resource | Same five; `_meta` typed as `MetaObject` | All five blocks, their order, annotations, embedded text and blob resources and block `_meta` (nested `null` included) JSON-equal (R8) | 25/h-legacy-synth #3, 25/h-modern-synth #3, 26/h-inline-legacy-synth #2, 26/h-scripted-replies #5 |
| D13 | Server-to-client requests, sampling-only blocks | Separate requests (sampling, roots, elicitation); `tool_use` / `tool_result` exist only in sampling messages | No server request type; embedded in `InputRequiredResult`; sampling-only blocks still not ordinary content | A request from synth closes the synth connection (R7); an in-flight call ends `outcome_unknown`. A tool result carrying a sampling-only block is unsupported complete-reply data: `UnsupportedFeature` / `response_received` | 26/h-scripted-replies #8 #12 |
| D14 | Errors | `Error {code, message, data?}`; `-32002` resource not found | Same envelope; new `-32020`, `-32021` (`data.requiredCapabilities`), `-32022` (`data.requested`, `data.supported`); `-32002` reserved, "replaced by `-32602`" (`schema.ts` comment) | H downstream JSON-RPC error: same code, except `-32002` becomes `-32602` for a 2026-07-28 Host; message `"downstream error"`; data `{"codemode": {"error": "DownstreamError", "call_state": "response_received"}}` on calls. G list error: `DownstreamError` result. `isError: true` stays a result (R8) | 25/h-modern-synth, 26/h-inline-legacy-synth, 26/h-modern-synth, 26/h-legacy-scripted-peer, 26/g-list-downstream-error |
| D15 | URL elicitation error | `-32042` with `data.elicitations` | Not defined (reserved) | Code kept, message and data replaced (R8); no interaction | 26/h-scripted-replies #6 |
| D16 | Cancellation, subscriptions | `CancelledNotificationParams.requestId` optional in JSON, but its normative comment requires it for non-task requests; `resources/subscribe` / `unsubscribe` | `requestId` required; only the client cancels ordinary requests (a stdio server cancels only to end a `subscriptions/listen` stream); `subscriptions/listen`, acknowledgement, `io.modelcontextprotocol/subscriptionId` notification metadata; old subscribe/unsubscribe removed; `notifications/tools/list_changed` only on a requested stream | Host cancel: waiting request removed with no response; active request cancelled downstream, `outcome_unknown`, no response; repeat is a no-op. A cancel without `requestId` or with `null` is dropped and counted (no response, no downstream send), in both revisions (R7, R8). `subscriptions/listen` and other unlisted requests get `-32601`; a subscription notification is dropped. A downstream `tools/list_changed` during a request (fault injection under 2026-07-28) ends it with `MetadataChanged` | 26/h-admission-and-cancel, 25/h-deadline-and-list-changed, 26/lifecycle-discover #11 |

## 3. Vector format

One file per case: `<host revision>/<name>.json`. Fields:

- `name`, `purpose` (one line), `host_revision` (`2025-11-25` or `2026-07-28`; the folder name).
- `synth`: `{"kind": "normal"}` (synth started normally), `{"kind": "legacy-only"}` (`--legacy-only`), or
  `{"kind": "scripted", "revision": ..., "on": {<method>: [[<line>, ...], ...]}}`: a peer used only where synth cannot
  produce the condition. For the n-th downstream message of a method it writes the n-th list of lines, in order; a method
  or occurrence with no entry gets no reply. `revision` is descriptive; the lines decide the behavior. Line forms:
  a JSON value written as one line, where the string value `"$id"` stands for the id of the downstream request being
  answered; `{"$raw": "<text>"}` writes the text as one line; `{"$delay_ms": n}` waits n ms before the next line;
  `{"$close": true}` closes the peer's output (peer exit).
- `profile`: the trusted settings of R2 for this case: `mode`, `host`, `record`, `servers`.
- `core` (optional, m2-run-code R12): a scripted core peer for `run_code`, like the scripted synth peer. A list of
  scripts; the n-th core the Gateway starts runs the n-th script, and a start past the list gets a core that writes
  nothing. Steps: `{"write": <frame>}` writes one relay frame, where the string value `"$outcome"` stands for the
  `outcome` of the last `tool_result` read; `{"read": "<type>"}` reads the next Gateway frame, which must have that
  `type`. After the last step the core closes its output (core exit). Without `core`, no core can start.
- `conditions` (optional), a fixed test seam, never an OS containment proof: `{"job": "fails"}` (the Gateway's own Job
  cannot be set up, R6) or `{"job": "child-membership-fails"}` (synth is spawned but the check of its Job membership
  right after spawn fails).
- `host`: Host messages in order, each `{"send": <message>, "after": <condition>?}`. Without `after` a message is sent
  right after the previous one. Conditions: `"downstream:<method>:<n>"` (the n-th downstream send of that method has
  started), `"response:<id>"` (that response has been received), `"script:<method>:<n>"` (the scripted peer has
  written all lines for its n-th message of that method).
- Each Host message is written as one line: its compact JSON serialization (no whitespace) and a newline. All size
  fixtures are ASCII, so member order does not change a line's length; sizes count the line without its newline.
- `{"$repeat": ["<text>", n]}` anywhere a string is expected stands for the text repeated n times (large fixed inputs).
- `expected`:
  - `responses`: one Host-facing response per request id, compared as JSON values (key order and whitespace ignored;
    strings, numbers and array order exact). Order across ids is not compared.
  - `no_response`: request ids that get no response. Any other output line, a response to an unlisted id or any
    Gateway-to-Host notification fails the case.
  - `downstream_sends`: the R5 send counters at the end of the case for `tools/list`, `tools/call` and
    `notifications/cancelled`; `synth_starts`: synth spawn attempts. Lifecycle messages are not compared here, but
    they count against each request's 32-message budget.
  - `record`: the in-memory projection of the session's R11 record (`host_revision`, `synth_revision` with `none`
    when not negotiated, `late_replies`, `unexpressible_tools`); every profile has `record: false`, so no file is
    written or read.
  - `effects` (optional): the R8 `call_state` of requests that have no response. It is not an R11 record field. The
    test observes it through a fixed in-process seam that reports each work request's terminal state; it never infers
    it from missing output, never echoes the expected value, and the product record gains no payload data for it.
  - `null` in a counter or record field means "not compared", allowed only where section 5 says so.
- A case ends when every expected response has arrived, every `after` condition has held, every cancelled handler has
  reached its terminal state and every process the case owns has reached the specified state; the test then closes the
  Host input, drains and checks all remaining output (forbidden extra lines included), and reads counters, effects and
  the record.

## 4. Coverage

Vector names are `25/<name>` for `2025-11-25/<name>.json` and `26/<name>` for `2026-07-28/<name>.json`; `#n` is a
request id; "long id" is the 3,000-character id in 26/h-scripted-replies.

### R4 routes

| Route and case | Vectors |
|---|---|
| G tools/list: exactly three tools, per-revision hints | 25/g-discovery #1, 25/g-no-servers #1, 26/g-list-downstream-error #1 |
| G `search_tools`: match by tool_id, title, description, case-insensitive, sorted, allowed only | 25/g-discovery #2 #3, 25/g-display-and-closed #1, 26/g-list-downstream-error #2 |
| G `search_tools`: denied or unregistered tools absent, no other signal | 25/g-discovery #3, 25/g-no-servers #2 |
| G `search_tools`: malformed (empty and 257-character query, `null`, non-numeric and past-the-end `"20"` cursor, non-object arguments) | 25/g-discovery #9–#12 #18 #19 |
| G `get_tool_definition`: found, with and without title and output_schema | 25/g-discovery #4, 25/g-display-and-closed #2 |
| G `get_tool_definition`: not allowed, unknown, unregistered server, no registration (same result) | 25/g-discovery #5–#7, 25/g-no-servers #3 |
| G `get_tool_definition`: malformed | 25/g-discovery #8 |
| G `run_code`: synth not started / already started | 25/g-no-servers #4, 25/g-discovery #13 |
| Synth name in G: unknown / malformed | 25/g-discovery #14 / #15 |
| H tools/list: allowed and current only, renamed, no annotations | 25/h-legacy-synth #1, 26/lifecycle-discover #2, 26/h-inline-legacy-synth #1, 26/h-scripted-replies #1 |
| H tools/list: empty allow; unexpressible tool left out and counted | 26/h-empty-allow #1; 25/h-unexpressible-and-null #1 |
| tools/list malformed (non-object `params`, `null` or non-string cursor): `-32602` "invalid arguments", no downstream list | 25/h-legacy-synth #18 #19, 26/lifecycle-discover #16 |
| H tools/call: allowed, one downstream call, no definition refetch | 25/h-legacy-synth, 26/h-scripted-replies (one explicit list, twelve calls) |
| H tools/call: absent arguments (accepted as `{}`) vs `null` | 25/h-legacy-synth #17 vs #15 |
| H tools/call: not allowed, unknown, other server, no separator, G-only name, empty allow | 25/h-legacy-synth #9–#13, 26/h-empty-allow #2 #3 |
| H tools/call: malformed (array, `null`, G-only name with array), also under admission | 25/h-legacy-synth #14–#16, 26/h-admission-and-cancel #33 #34 |
| Resources, prompts, subscriptions, logging and other requests: `-32601` | 25/g-discovery #16 #17, 26/lifecycle-discover #9–#13 |
| Title and description sanitizing (Unicode characters counted) | 25/g-display-and-closed #1 #2 |
| Host list cache hints | 26/lifecycle-discover #2, 26/h-empty-allow #1, 26/g-list-downstream-error #1 |

### R8 causes and states

| Cause | Code / state | Vectors |
|---|---|---|
| Decision (H) | `-32602` "unknown tool", no send | 25/h-legacy-synth #9–#13, 26/h-empty-allow |
| Decision (G definition) | `AuthorizationDenied`, no downstream list | 25/g-discovery #5–#7 |
| Admission (all slots taken) | JSON-RPC `Busy` (`not_dispatched`) | 26/h-admission-and-cancel #34 |
| Input cap (whole line) | exactly 1 MiB passes; 1 MiB + 1: `ResourceLimitExceeded` / `not_dispatched` (call), `-32000` (list) | 26/h-modern-synth #9 #10 #11 |
| Closed latch | `ServerUnavailable` / `not_dispatched` | 25/h-unexpressible-and-null #6, 26/h-scripted-replies #13, 26/h-negotiation-third-revision #2, 25/g-display-and-closed #4, 26/h-child-job-membership #2 |
| Synth start (no Job; child Job membership fails) | `ServerUnavailable` / `not_dispatched` | 26/h-job-unavailable, 26/h-child-job-membership |
| Negotiation failure | `ProtocolError` / `not_dispatched` | 26/h-negotiation-third-revision #1 |
| Complete result, tool error | pass-through | 25/h-legacy-synth #2–#8, 25/h-unexpressible-and-null #4, 26/h-scripted-replies #5 |
| JSON-RPC error | downstream error / `response_received` | 25/h-modern-synth #5 #6 #9, 26/h-inline-legacy-synth #4 #5, 26/h-modern-synth #4 #5 #8, 26/h-scripted-replies #6 |
| Output cap after receipt | `ResourceLimitExceeded` / `response_received` | 26/h-scripted-replies (long id) |
| `forge` | `ProtocolError` / `response_received` | 25/h-modern-synth #7, 26/h-modern-synth #6 |
| Additional-input reply | `UnsupportedFeature` / `response_received` | 25/h-modern-synth #8, 26/h-modern-synth #7, 26/h-scripted-replies #7 |
| Task reply (flattened, legacy wrapped) | `UnsupportedFeature` / `response_received` | 26/h-scripted-replies #2, 26/h-legacy-scripted-peer #3 |
| Other or undecodable complete reply, sampling-only block | `UnsupportedFeature` / `response_received` | 26/h-scripted-replies #3 #4 #8 |
| Unexpressible result | `UnsupportedFeature` / `response_received` | 25/h-modern-synth #4, 25/h-unexpressible-and-null #2 #3 |
| Deadline | `Timeout` / `outcome_unknown`, one downstream cancel | 25/h-deadline-and-list-changed #1, 26/h-scripted-replies #9 |
| Receive cap, connection open | `ResourceLimitExceeded` / `outcome_unknown`, one downstream cancel | 26/h-scripted-replies #10 (notifications, reply withheld), 26/h-modern-synth #12 (`big`) |
| Synth I/O violation | `ServerUnavailable` / `outcome_unknown`, no cancel | 26/h-scripted-replies #12 (request from synth), 25/g-display-and-closed #3 (G, unparsable line) |
| Synth exit | `ServerUnavailable` / `outcome_unknown`, no cancel | 25/h-unexpressible-and-null #5 |
| `MetadataChanged` | `MetadataChanged` / `outcome_unknown`, one downstream cancel | 25/h-deadline-and-list-changed #2 |
| Host cancellation | no response, `outcome_unknown` (effects), one downstream cancel | 26/h-admission-and-cancel #1 |
| Late reply | discarded, counted, no state change | 26/h-scripted-replies #9 #10 #11 (`late_replies: 2`) |
| G discovery errors (no `call_state`) | `InvalidRequest`, `AuthorizationDenied`, `DownstreamError`, `ServerUnavailable`, `UnsupportedFeature` | 25/g-discovery, 26/g-list-downstream-error, 25/g-display-and-closed, 25/g-no-servers |
| H tools/list errors (no `call_state`) | downstream: same code, `-32002` mapped; Gateway: `-32000` | 26/h-legacy-scripted-peer #1 #2, 26/h-job-unavailable #1, 26/h-modern-synth #11 |

### Other R9 axes

| Axis | Vectors |
|---|---|
| Host 2025-11-25 / synth 2025-11-25 | 25/h-legacy-synth |
| Host 2025-11-25 / synth 2026-07-28 | 25/h-modern-synth, 25/g-discovery, 25/h-deadline-and-list-changed, 25/h-unexpressible-and-null, 25/g-display-and-closed |
| Host 2026-07-28 / synth 2025-11-25 | 26/h-inline-legacy-synth, 26/h-legacy-scripted-peer, 26/g-list-downstream-error |
| Host 2026-07-28 / synth 2026-07-28 | 26/h-modern-synth, 26/lifecycle-discover, 26/h-admission-and-cancel, 26/h-scripted-replies |
| Unsupported revision refused | 26/lifecycle-discover #7 (Host, `-32022`), 26/h-negotiation-third-revision (synth), 25/initialize-third-revision, 25/initialize-proposes-2026 |
| Absent vs `null` | `structuredContent` `null` (26/h-scripted-replies #5, 25/h-unexpressible-and-null #3) vs absent (25/h-legacy-synth #3 #4); nested `null` in arguments, block and result `_meta` (25/h-legacy-synth #2, 26/h-scripted-replies #5); `isError` absent (25/h-unexpressible-and-null #4); `cursor: null` (25/g-discovery #10, 25/h-legacy-synth #19) vs absent; `arguments: null` (25/h-legacy-synth #15) vs absent (#17); `clientInfo` absent (26/lifecycle-discover #4) vs malformed (#6); required metadata `null` (#14) vs absent (#15, #8); `requestId` absent vs `null` (26/h-admission-and-cancel); `title`, `outputSchema`, `output_schema`, `next_cursor` absent, never `null` (25/g-discovery, 25/h-legacy-synth) |

Coverage outside the vectors (other AC tests): Host-side framing and control-window violations, the waiting-request
5 s `Busy` (its timing races the active request's own 5 s deadline; its envelope is section 5 item 13; #34 of
26/h-admission-and-cancel pins the H tools/call form), notification windows (`notify-during`, `notify-after`), downstream paging, and the
per-request send budget. That budget counts every downstream message at send start, lifecycle included, and a
tools/call is sent only when there is room for it and a reserved cancel: `a_call_keeps_room_for_its_cancel` and
`a_call_at_the_boundary_is_refused_and_a_timed_out_call_sends_its_cancel` (AC-5) assert the one-slot refusal and the
two-slot dispatch. The session-wide 32 calls of 26/h-admission-and-cancel are a different budget and prove nothing
about it.

## 5. Decided values

Owner decisions of 2026-12-11 (vector review F1, F3, F5 and every recommendation of its section 5 table). These were
values the spec left open; they are now fixed for these vectors.

1. Gateway identity: `{"name": "codemode-gateway", "version": "0.1.0"}` (the package version; a version bump changes
   every vector that carries an `initialize` or discover result); no `instructions`; for 2026-07-28 it sits in
   `_meta["io.modelcontextprotocol/serverInfo"]` of the discover result.
2. Discover result: `supportedVersions` newest first, `["2026-07-28", "2025-11-25"]`; `ttlMs: 0`, `cacheScope: "private"`.
3. The three G tool definitions: the descriptions and closed object input schemas of 25/g-discovery #1;
   `additionalProperties: false` stays consistent with argument validation.
4. The fixed message of each R8 code: InvalidRequest "The arguments do not match the tool's input rules.";
   AuthorizationDenied "The tool is not available."; Busy "The Gateway is busy; try again later."; Timeout "The request
   did not finish within its deadline."; ResourceLimitExceeded "The request exceeded a Gateway resource limit.";
   MetadataChanged "The tool list changed during the request; list the tools again."; ServerUnavailable "The tool server
   is unavailable."; ProtocolError "The tool server broke the protocol."; DownstreamError "The tool server returned an
   error."; UnsupportedFeature "The Gateway does not support this feature."
   A failed `run_code` result that carries a `run` object (P3-9) keeps the fixed message of its code on the first line and
   adds `error: <code> at <stage>: <message>` (left out without `run.error`; `: <message>` left out when empty) and
   `cleanup: <cleanup>` from the core's report, one line each, joined by a newline with none at the end. Each value is
   sanitized as in item 7 and each newline, U+2028 and U+2029 becomes a space. A Gateway result with no `run` object keeps
   the fixed message alone.
5. The text block holding G application JSON: compact JSON, object keys in lexicographic order, no whitespace; this
   string is compared exactly.
6. H tools/list order: synth's downstream order.
7. Sanitizing: control characters other than newline removed first; then a text longer than 1,024 Unicode characters
   (code points, not UTF-8 bytes or UTF-16 units) is cut to 1,012 characters plus `" [truncated]"`; search matches the
   sanitized title and description.
8. `-32601`: message `"Method not found"`, no `data`.
9. Host identity refusal (R3): `-32602`, message `"client identity does not match this Gateway profile"`, no `data`,
   for a mismatch, a missing required identity (2025-11-25 `initialize` without `clientInfo`) and a present but
   malformed one (2026-07-28 `clientInfo` without `version`).
10. Missing, `null` or malformed required 2026-07-28 request metadata: `-32602`, message `"request _meta is missing or
    has malformed required fields: <names>"`, naming keys only, in lexicographic order separated by `", "` (no values,
    no decoder text).
11. Unsupported inline revision: `-32022`, message `"Unsupported protocol version"`, `data: {"requested": ...,
    "supported": ["2026-07-28", "2025-11-25"]}`.
12. `initialize` proposing any revision other than `2025-11-25` (a third one or `2026-07-28`) is answered with
    `2025-11-25`; no error on that path.
13. `Busy` (owner decision F3, R7 wording; R8 decides `call_state`): a JSON-RPC error from the guard, code `-32000`,
    the fixed Busy message, for full admission and waiting expiry alike. `data` is
    `{"codemode": {"error": "Busy", "call_state": "not_dispatched"}}` for an H tools/call only; for an H tools/list and
    every G route (tools/list, `search_tools`, `get_tool_definition`, `run_code`) it is `{"codemode": {"error": "Busy"}}`
    without `call_state`.
14. A Gateway-originated error with no tool-result form (an H or G tools/list ending in `ServerUnavailable`,
    `Timeout`, `ResourceLimitExceeded` or similar): `-32000`, the code's fixed message, `data: {"codemode": {"error":
    <code>}}` without `call_state`.
15. A downstream JSON-RPC error behind an H tools/list carries no `call_state` (R8 limits it to H tools/call).
16. Synth I/O violation (unparsable line, request from synth) or synth exit after send start: `ServerUnavailable`, state
    `outcome_unknown`, no downstream cancel (the connection is closed); in G the same code without state. Unsupported
    complete replies stay `UnsupportedFeature`.
17. Malformed tools/call: `arguments` present and not an object (array, `null`, ...) or `name` missing or not a
    string; absent `arguments` is accepted as `{}`. A G-only name in H, or a non-G name in G, with malformed
    arguments gets `-32602` "invalid arguments". Malformed tools/list (non-object `params`, or a cursor that is `null`
    or not a string): `-32602` "invalid arguments", no downstream list. Malformed work requests go through admission.
18. A G definition refused by `decide` sends no downstream tools/list (R5).
19. Compared downstream counters: `tools/list`, `tools/call`, `notifications/cancelled` and synth spawn attempts.
    Lifecycle sends are not compared but count against each request's 32-message budget (section 4).
20. A Host-cancelled active call has no response and the state `outcome_unknown`, observed through the effects seam
    of section 3.
21. Search paging: no successful second-page vector (R2 allows at most the 15 catalog tools). A cursor that is not an
    offset a previous page could have returned, such as `"20"` with 20 or fewer matches, is `InvalidRequest`.
22. `ping`: `{}` in a 2025-11-25 session; `-32601` "Method not found" in a 2026-07-28 session.
23. Receive cap: when the cap ends a call and the connection is still open, exactly one downstream cancel is sent, the
    state is `outcome_unknown`, nothing is retried and a later reply is a discarded, counted late reply (26/h-scripted-replies
    #10; also `big` in 26/h-modern-synth #12, whose cancel count is pinned). If a connection is closed first, no cancel
    is sent and the latch holds (item 16).
24. `late_replies` is `null` only where a normal synth itself drops the reply of a request the Gateway cancelled
    (25/h-deadline-and-list-changed, 26/h-admission-and-cancel, 26/h-modern-synth); the scripted late-reply cases pin it.
25. `record.host_revision` after a refused `initialize` is `none`.
26. A cancel without `requestId` (2025-11-25) is a dropped, counted control no-op: no response, no downstream send; a
    2026-07-28 cancel with a missing or `null` `requestId` is invalid and dropped the same way.

Also decided (2026-12-11, chosen while applying the decisions above and accepted by the owner): the line-size count
excludes the newline (section 3); the cut keeps 1,012 characters so the result is exactly 1,024 with the marker;
required-metadata key names are sorted lexicographically (item 10).

## 6. Spec/implementation disagreements

Resolved 2026-12-11 (the brief's corrections, confirmed by the vector review's source reading):

1. A non-G name in G with malformed arguments gets `-32602` "invalid arguments" (25/g-discovery #15), as R4 says.
2. Malformed work requests go through admission like any other work request (R7); 26/h-admission-and-cancel #33 #34
   observe it (a malformed request waits, is cancelled with no response, or is refused with `Busy`).

No open disagreement is recorded. These vectors were not run against the implementation.

## 7. Approved vector hashes

Approved by the owner on 2026-12-11 (chat) after an independent static review. SHA-256 of each file's exact bytes
(the folder is stored with `-text` in `.gitattributes`, so line endings are never converted). `tests/generations.rs`
fails if any vector file is missing, extra or differs from this list.

| Vector | SHA-256 |
|---|---|
| `2025-11-25/g-discovery.json` | `89ccfb061882552069be1dedb5c1749a995cb4dae649a04e52f8b757cbea7452` |
| `2025-11-25/g-display-and-closed.json` | `793978d33836979106b5230fb23dea6fbbe6da17a97b41a9fb7b05d4b14c37ac` |
| `2025-11-25/g-no-servers.json` | `a903ffa9ef9b828052b75cd6adca890b2a546693dac3505a59ae1024a83345ea` |
| `2025-11-25/g-run-code-legacy-synth.json` | `2cddf20bb90c6e1e4d95f84632fce7fa79119886812b69cd804faead6f880c42` |
| `2025-11-25/g-run-code.json` | `20fbf44cba0d44740852d8f3c63c13a31f37371776ab574a4161b2d49701006d` |
| `2025-11-25/h-deadline-and-list-changed.json` | `4659a38496529725d11de0227eabceef221b640036c22727fec02bb1ad2bdc9e` |
| `2025-11-25/h-legacy-synth.json` | `e581b36800f3cdad1b95ef8a4964467c1a5afc95a3f46220b8084d5e23e0c04e` |
| `2025-11-25/h-modern-synth.json` | `f66e4c425adfc5e7d48b6aeaaa24f6548b239826cc6a70322acbafc1a680e54f` |
| `2025-11-25/h-unexpressible-and-null.json` | `904af84dd9bc1099822e63123d6bcd3a144c28c88df7969567394fb0c11c67b0` |
| `2025-11-25/initialize-identity-mismatch.json` | `f5157b533864601d8b7122b08797e2dbb9c57f77d7e9b39cbc387e32c210b750` |
| `2025-11-25/initialize-identity-missing.json` | `0c87e544a1b5ef99a338250798e1b536badf4ed99d6371f6f77b1294301b44dd` |
| `2025-11-25/initialize-proposes-2026.json` | `c37458ad8fa105a27310999b85c6d2ffe1c7d230a0cef2df117b22214259ae7e` |
| `2025-11-25/initialize-third-revision.json` | `71e9e98c671cc0df3fc7ac5853839ca6d1edc47b33946383147b25d3e028bebe` |
| `2026-07-28/g-list-downstream-error.json` | `9ece778fe433b6092d1792b365a0d26c83678d3bb4d6dae80a48d51a6c2ad100` |
| `2026-07-28/g-run-code-legacy-synth.json` | `ab27746374347686631038fa9cc60817fcef5e14a5082a4ae940c25b1bbe67fe` |
| `2026-07-28/g-run-code.json` | `e116e2eadf40e70df8f12ababd590770814f75662371c7e062cdbad887b590a7` |
| `2026-07-28/h-admission-and-cancel.json` | `6f5dc2c8214fec08d626073814802cf7850bb998436f1afed32019ef2df022b7` |
| `2026-07-28/h-child-job-membership.json` | `d602bb9dd87e597156f06a1bf8099d9ccba2bec7cb3ef465449eb99f6db50e42` |
| `2026-07-28/h-empty-allow.json` | `61aa32c102f484febba64ebad992dd70352e822d088ecbe3be716a3f5f5a7caa` |
| `2026-07-28/h-inline-legacy-synth.json` | `ce6ded769c2bd44da4110661b3c9a2e07ccebb9261ae1f87d0bade4abb087834` |
| `2026-07-28/h-job-unavailable.json` | `03d29a327a17c17ca040e660196baa4d67b52a99431d936d607d7ea7e02114ab` |
| `2026-07-28/h-legacy-scripted-peer.json` | `1a213b93d32f0465e418cde1ba629583516c2149cc9700c27af1437d93e38541` |
| `2026-07-28/h-modern-synth.json` | `34a5d356d44ee98bfc89278db42c12a26c06908e581aae7657c042c8d60d1ff4` |
| `2026-07-28/h-negotiation-third-revision.json` | `ff2428694a6b6b5bea2312ea8e654ded9254258045bb22df9fa28bb29af485df` |
| `2026-07-28/h-scripted-replies.json` | `02fd5ecd56914060e8ee484ed90eee4a75d55e685789a92947a0c5d773162d8c` |
| `2026-07-28/lifecycle-discover.json` | `4f82345727b4fdccc93e35bad7dcfdc363dff447183a42c354870cbb49c653bf` |

## 8. Relay vectors (m2-run-code R12)

`relay/*.json` hold relay frame sequences between the Gateway and the core (spec R3). `pre-run-*` files cover the
handshake before `run`; `active-*` files cover `run` and every later frame. The Gateway reads them in
`tests/relay.rs` through its run driver against a scripted core peer, with the run's log of its verdict on each core
frame; the core reads the same files through `include_str!` in the `relay.rs` unit tests. `tests/generations.rs`
skips this folder.

A file is one object: `name` (the file stem), `purpose`, `phase` (`pre-run` or `active`), `allow` (synth tool
IDs of the one G server entry), `host` (the `run_code` arguments), `frames` and `expected`.

Each frame has `from` (`core` or `gateway`) and exactly one body: `json` (a JSON value, written compact; an object
`{"$repeat": [s, n]}` stands for the string `s` repeated `n` times), `raw` (the body as UTF-8 text) or `declared` (a
header declaring that many bytes, with no body). A `run` frame from the Gateway also has `run: true`.

- A core frame has `gateway`: the Gateway's verdict, recorded for every core frame the Gateway reads. `accept`;
  `fault` (pre-run: the Gateway terminates the core and writes no `run`); `violation` (active: the Gateway's next
  frame is `cancel` `violation`, sent once, and later frames are drained).
- A Gateway frame has `core`: the core's verdict. `accept`; `violation` (the core's reader records a violation);
  `rejected:<Code>` (a `run` the core refuses with that error code, with no backend call and no latch). Each `run`
  frame is judged alone; later Gateway frames are judged in order through one reader, so one direction budget spans
  them, with each earlier core `tool_call` awaited. A `pre-run` file's core gets no `run` and makes no backend call.
- An optional `gateway_side` on a Gateway frame says the core side is forged: `replaced` (the Gateway writes the
  frame in `written` here instead, compared exactly) or `none` (the Gateway never writes it; its reader skips the
  frame).

`expected` is the Host result: `host_error` (the `codemode.error` code, or `null` for a success),
`run` (whether `codemode.run` is present), optional `calls` (`codemode.run.calls` exactly: the core's call records
with the Gateway's ledger, spec R6 and R9) and `terminated` (whether the Gateway terminated the core). After the last
frame the core peer closes its output and exits.

### Approved relay vector hashes

Approved by the owner on 2026-12-11 (chat) after an independent static review. SHA-256 of each file's exact bytes, in
the core's `include_str!` order. `tests/relay.rs` and the core `include_str!` test fail if any relay vector is missing,
extra or differs from this list.

| Vector | SHA-256 |
|---|---|
| `relay/active-call-outcomes.json` | `73888a59a9a4745d99635f8f9ae78df9d0c5cc1d3c383e8ca042eb5dedb2a7b5` |
| `relay/active-discovery-and-denials.json` | `4e3facef76ad7e4325b9f8fe212e4c64f11d184360d7ea88f0e02b61cd759dd8` |
| `relay/active-gateway-faults.json` | `ff1f6241abd930ac0e0976e09e22cacb0da6102121b1c92f5fea6dbb956a3462` |
| `relay/active-invalid-run-content.json` | `4b0846e44221e689108654be6cf9d3684c9fc5b2cd507fac4a2c14b6dab225cd` |
| `relay/active-invalid-run-version.json` | `70019ec7d03c090df91f49bf0420872400010f85ccc338e1526cd8966517c067` |
| `relay/active-limit-body.json` | `366fba7ab649dc967447d601841617e87d2677e335c6ca8d3014134796b1fcba` |
| `relay/active-order-violation.json` | `9c2799d21ba1a451fc9b6ba8e4b6d85999598b81d9c55c42962d6277db24d99a` |
| `relay/active-oversize.json` | `28aa79a84e789fb7e086349526c060194d6a2bde0003f5813b7e03aef0f5ed83` |
| `relay/active-second-call.json` | `daed95db8f9d3da9a0758e4335cd6d44aba7f37c53f1ba46116cc65581c5c3c9` |
| `relay/pre-run-hello-different-version.json` | `5ee09bed613d90af07f84c02f4069f596ac0b4fcd6f1b09784f41813f5d3a76b` |
| `relay/pre-run-hello-good.json` | `e0df5ba61d83d10ac62448a2e7f6b7bb7bd4587b56af57d5d24485b0d37b1030` |
| `relay/pre-run-hello-malformed.json` | `6cfbab8e23aca5d7544931f0f70c2b197962063ec64da2e5975e8af3f324442b` |
| `relay/pre-run-hello-missing-version.json` | `c5ab76e626db4cd1b56b7054d010d9f3b6fe7456cd434f1b3a17c1625bc57627` |
| `relay/pre-run-hello-out-of-order.json` | `734673697a2016b6c24a9e28802a4dc88d23ed076ee1881e92774b2c07f3452e` |
| `relay/pre-run-hello-oversize.json` | `7e933c159159ca5e7f903d0cb073264bd11fb717f763e8a29e52256665acb792` |
| `relay/pre-run-hello-unknown-field.json` | `d09099ec53ca718b7f0043cd4ad7c4423cae247005e9e0b979ed47f68875e0fb` |
| `relay/pre-run-hello-unknown-version.json` | `8ae5f9de79213bee9877099a00772e4e24ebf2ffb3d0e48e1ab892e4838c4799` |

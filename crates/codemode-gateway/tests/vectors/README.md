# Golden vectors for the M2 synthetic Gateway (R9)

Status: R9 steps 1–5 done: the owner approved these vectors on 2026-12-11 after an independent static review, and
section 7 records the SHA-256 of each approved file. `tests/generations.rs` verifies that list before reading any vector.

p4-server-registry: the owner approved the new hashes of the 30 files that change changed (the 18 listed at the head of
section 7 and the 12 listed at the head of the relay hash table in section 8) on 2026-12-19 after two independent reviews.
The 2026-12-11 approval covers the unchanged files and the earlier hashes of the changed files in Git history.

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
| D01 | Lifecycle | `initialize` / `notifications/initialized`, `ping` | No `initialize`, `notifications/initialized` or `ping`; `server/discover` (`supportedVersions`), or a first request with inline metadata and no discovery | Host side: both lifecycles; supported revisions exactly `2026-07-28`, `2025-11-25` (R9). An inline request naming another revision is refused (`-32022`); an `initialize` proposing another revision (also `2026-07-28`) is answered with `2025-11-25`; `ping` in a 2026-07-28 session gets `-32601`. Synth side (every stdio link since P4): prefer 2026-07-28, fall back to 2025-11-25 or an older revision rmcp defines (2025-06-18, 2025-03-26, 2024-11-05; the downstream unit test `older_stdio_revisions_negotiate`, no vector); any other negotiated revision closes the link for the process, so after a refused background start every request gets `ServerUnavailable` (R6, p4-server-registry S7) | 25/initialize-third-revision, 25/initialize-proposes-2026, 25/g-discovery, 26/lifecycle-discover, 26/h-inline-legacy-synth, 26/h-negotiation-third-revision |
| D02 | Request metadata, identity, logging | `_meta` optional; identity in `InitializeRequestParams.clientInfo` (required); `logging/setLevel` | `RequestMetaObject` required on every request: `io.modelcontextprotocol/protocolVersion`, `io.modelcontextprotocol/clientCapabilities`; optional `io.modelcontextprotocol/clientInfo`; optional `io.modelcontextprotocol/logLevel` replaces `logging/setLevel`, and without it a server must not send request log notifications; `ListToolsRequest.params` required | Since p4-server-registry S9 no client name is checked: another name, in `initialize` or in any 2026-07-28 request, is accepted, and an absent or malformed request `clientInfo` proceeds; only a 2025-11-25 `initialize` without a well-formed `clientInfo` is refused. Missing, `null` or malformed required metadata (also absent `params`) is refused. The Gateway advertises no logging; `logging/setLevel` gets `-32601`; log notifications from synth in a 2026-07-28 session are deliberate fault injections (`notify-during`, `notify-after`, the receive-cap case) | 25/initialize-identity-mismatch, 25/initialize-identity-missing, 26/lifecycle-discover, 26/h-scripted-replies #10 |
| D03 | Server and result identity | `InitializeResult.serverInfo` (required); result `_meta` open | `DiscoverResult` has no `serverInfo`; optional `_meta["io.modelcontextprotocol/serverInfo"]` (`ResultMetaObject`) | Gateway identity in the location of the session's revision; result and block `_meta` from synth pass unchanged; the Gateway origin key in a downstream result is `ProtocolError` (R8) | 25/g-discovery, 26/lifecycle-discover, 26/h-scripted-replies #5, 25/h-modern-synth #7 |
| D04 | Capabilities | `tasks` in client and server capabilities, `Tool.execution`, `ClientCapabilities.roots.listChanged` and `notifications/roots/list_changed` | Core task members and `ToolExecution` removed (task extension in `extensions`); roots list-change capability and notification removed | Gateway advertises only `tools: {listChanged: false}` in G and `tools: {listChanged: true}` in H (R3; server-scale S6); declares no tasks, extensions or roots downstream and requests no roots feature; capabilities and annotations grant nothing (R4, R5) | 25/g-discovery, 26/lifecycle-discover |
| D05 | Cache hints | No hint fields on list results | `CacheableResult` (`ListToolsResult`, `DiscoverResult`): required `ttlMs` (integer >= 0), `cacheScope` (`public`/`private`) | Host lists: `ttlMs: 0`, `cacheScope: "private"` for a 2026-07-28 Host, no hint fields for 2025-11-25 (R4); synth's positive hint (3,600 s, also `public` from a scripted peer) is ignored: every definition sends a new downstream tools/list; a search and an H list read the catalog that collection steps fill and refresh (server-scale S5), and a failed fetch is an error or a failed entry, never the earlier result (R7) | 25/g-discovery, 25/g-display-and-closed, 26/lifecycle-discover, 26/g-list-downstream-error, 26/h-empty-allow |
| D06 | Result discriminator | No `resultType` | `Result.resultType` required (`"complete"`, `"input_required"`, extension values such as `"task"`) | `resultType: "complete"` on every result to a 2026-07-28 Host, absent for 2025-11-25; any complete reply that is not a complete tool result, or that cannot be decoded, is `UnsupportedFeature` / `response_received` (R8) | 26/h-inline-legacy-synth, 26/h-scripted-replies |
| D07 | Tool input schema | `Tool.inputSchema` with root `type: "object"` | Root `type: "object"` still required; any JSON Schema keywords | Passed JSON-equal, including composition, `$ref`/`$defs` and conditional keywords, in H lists and G definitions (R4) | 25/g-display-and-closed #2, 25/h-unexpressible-and-null #1, 26/h-scripted-replies #1 |
| D08 | Tool output schema | `Tool.outputSchema` root `type: "object"` | Any JSON Schema object (array, scalar, union roots) | H: a tool whose `outputSchema` the Host revision cannot express is left out of that list and counted; a direct call is still decided by R5; a 2026-07-28 Host gets it JSON-equal. G returns it as application JSON (R4). Source in all three cases is a valid 2026-07-28 peer | 25/h-unexpressible-and-null, 25/g-display-and-closed, 26/h-scripted-replies #1 |
| D09 | Structured content | `structuredContent` optional object | Any JSON value, including `null` | Non-object or `null` to a 2025-11-25 Host: `UnsupportedFeature` / `response_received`, never a text conversion; to a 2026-07-28 Host: JSON-equal; absent stays absent (R8). See the synth fixture note above for `--legacy-only` | 25/h-modern-synth #4, 25/h-unexpressible-and-null, 26/h-modern-synth #3, 26/h-scripted-replies #5 |
| D10 | Additional input | None | `InputRequiredResult` (`resultType: "input_required"`) with `inputRequests` and/or `requestState` (at least one); a follow-up call may carry `inputResponses` and `requestState` | `UnsupportedFeature` / `response_received`; no follow-up, no elicitation (R8). Under `--legacy-only` synth returns a fixed tool error, passed through | 25/h-modern-synth #8, 26/h-scripted-replies #7, 25/h-legacy-synth #6 |
| D11 | Tasks | Core task types, `CallToolRequestParams.task`, wrapped `CreateTaskResult` (`{task: {...}}`, `ttl`, `pollInterval`) | Task extension `io.modelcontextprotocol/tasks`, flattened task reply `resultType: "task"` (`ttlMs`, `pollIntervalMs`) | A task reply of either shape is `UnsupportedFeature` / `response_received` with no polling (R8). Normal synth refuses the undeclared task with JSON-RPC `-32021`, passed as a downstream error (R6) | 26/h-scripted-replies #2, 26/h-legacy-scripted-peer #3, 25/h-modern-synth #9, 26/h-modern-synth #8 |
| D12 | Content blocks | text, image, audio, resource_link, resource | Same five; `_meta` typed as `MetaObject` | All five blocks, their order, annotations, embedded text and blob resources and block `_meta` (nested `null` included) JSON-equal (R8) | 25/h-legacy-synth #3, 25/h-modern-synth #3, 26/h-inline-legacy-synth #2, 26/h-scripted-replies #5 |
| D13 | Server-to-client requests, sampling-only blocks | Separate requests (sampling, roots, elicitation); `tool_use` / `tool_result` exist only in sampling messages | No server request type; embedded in `InputRequiredResult`; sampling-only blocks still not ordinary content | A request from synth closes the synth connection (R7); an in-flight call ends `outcome_unknown`. A tool result carrying a sampling-only block is unsupported complete-reply data: `UnsupportedFeature` / `response_received` | 26/h-scripted-replies #8 #12 |
| D14 | Errors | `Error {code, message, data?}`; `-32002` resource not found | Same envelope; new `-32020`, `-32021` (`data.requiredCapabilities`), `-32022` (`data.requested`, `data.supported`); `-32002` reserved, "replaced by `-32602`" (`schema.ts` comment) | H downstream JSON-RPC error: same code, except `-32002` becomes `-32602` for a 2026-07-28 Host; message `"downstream error"`; data `{"codemode": {"error": "DownstreamError", "call_state": "response_received"}}` on calls. A list error leaves the server out (p4-server-registry S8): of an H list, counted; of a G search, named in its fixed line `server <id> unavailable: DownstreamError` (tools unit tests since server-scale). A G definition error: `DownstreamError` result. `isError: true` stays a result (R8) | 25/h-modern-synth, 26/h-inline-legacy-synth, 26/h-modern-synth, 26/h-legacy-scripted-peer, 26/g-list-downstream-error |
| D15 | URL elicitation error | `-32042` with `data.elicitations` | Not defined (reserved) | Code kept, message and data replaced (R8); no interaction | 26/h-scripted-replies #6 |
| D16 | Cancellation, subscriptions | `CancelledNotificationParams.requestId` optional in JSON, but its normative comment requires it for non-task requests; `resources/subscribe` / `unsubscribe` | `requestId` required; only the client cancels ordinary requests (a stdio server cancels only to end a `subscriptions/listen` stream); `subscriptions/listen`, acknowledgement, `io.modelcontextprotocol/subscriptionId` notification metadata; old subscribe/unsubscribe removed; `notifications/tools/list_changed` only on a requested stream | Host cancel: waiting request removed with no response; active request cancelled downstream, `outcome_unknown`, no response; repeat is a no-op. A cancel without `requestId` or with `null` is dropped and counted (no response, no downstream send), in both revisions (R7, R8). `subscriptions/listen` and other unlisted requests get `-32601`; a subscription notification is dropped. A downstream `tools/list_changed` during a request (fault injection under 2026-07-28) ends it with `MetadataChanged` | 26/h-admission-and-cancel, 25/h-deadline-and-list-changed, 26/lifecycle-discover #11 |

## 3. Vector format

One file per case: `<host revision>/<name>.json`. Fields:

- `name`, `purpose` (one line), `host_revision` (`2025-11-25` or `2026-07-28`; the folder name).
- `synth`: `{"kind": "normal"}` (synth started normally), `{"kind": "legacy-only"}` (`--legacy-only`), or
  `{"kind": "scripted", "revision": ..., "on": {<method>: [[<line>, ...], ...]}}`: a peer used only where synth cannot
  produce the condition. For the n-th downstream message of a method on one connection it writes the n-th list of lines,
  in order (a restarted peer starts again at the first list); a method or occurrence with no entry gets no reply.
  `revision` is descriptive; the lines decide the behavior. Line forms:
  a JSON value written as one line, where the string value `"$id"` stands for the id of the downstream request being
  answered; `{"$raw": "<text>"}` writes the text as one line; `{"$delay_ms": n}` waits n ms before the next line;
  `{"$close": true}` closes the peer's output (peer exit).
- `profile`: the trusted settings of R2 for this case: `mode`, `host`, `record`, `servers`. The test registers each
  `servers` entry as a version 3 stdio server with its `allow` (a normal synth by the absolute path of its copy, a
  `legacy-only` or scripted peer through the test's pipe seam); `host` is descriptive only.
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
    `notifications/cancelled`; `synth_starts`: synth spawn attempts, the collection step's start and each restart included.
    Lifecycle messages are not compared here; a start's negotiation is charged to no request (p4-server-registry S7).
  - `record`: the in-memory projection of the session's R11 record (`host_revision`, `synth_revision` with `none`
    when not negotiated, `late_replies`, `unexpressible_tools`); every profile has `record: false`, so no file is
    written or read.
  - `effects` (optional): the R8 `call_state` of requests that have no response. It is not an R11 record field. The
    test observes it through a fixed in-process seam that reports each work request's terminal state; it never infers
    it from missing output, never echoes the expected value, and the product record gains no payload data for it.
  - `null` in a counter or record field means "not compared", allowed only where section 5 says so.
- Before the first Host message the test waits until the first collection sweep of the serve task has ended
  (server-scale S5), so a G search and an H list read a filled catalog. The sweep's own sends are not counted in
  `downstream_sends`; the link a step started is stopped after it, so a later use starts it again.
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
| G `get_tool_definition`: found, with and without title and output_schema | 25/g-discovery #4, 25/g-display-and-closed #2, 26/g-list-downstream-error #3 |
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
| Closed latch | `ServerUnavailable` / `not_dispatched` | 26/h-scripted-replies #13 |
| Synth start (no Job; child Job membership fails, each request starting it again) | `ServerUnavailable` / `not_dispatched`; an H list leaves the server out | 26/h-job-unavailable, 26/h-child-job-membership #1 #2 |
| Negotiation failure at the background start | link closed for the process; every request `ServerUnavailable` / `not_dispatched` | 26/h-negotiation-third-revision #1 #2 |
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
| Synth I/O violation | `ServerUnavailable` / `outcome_unknown`, no cancel | 26/h-scripted-replies #12 (request from synth) |
| Synth exit | `ServerUnavailable` / `outcome_unknown`, no cancel | 25/h-unexpressible-and-null #5 |
| Restart after an exit | a later request starts synth again (`synth_starts` 2) and gets its own reply | 25/h-unexpressible-and-null #6 |
| `MetadataChanged` | `MetadataChanged` / `outcome_unknown`, one downstream cancel | 25/h-deadline-and-list-changed #2 |
| Host cancellation | no response, `outcome_unknown` (effects), one downstream cancel | 26/h-admission-and-cancel #1 |
| Late reply | discarded, counted, no state change | 26/h-scripted-replies #9 #10 #11 (`late_replies: 2`) |
| G search with a closed or failing server | success: the server left out, `server <id> unavailable: <Code>` after the JSON in the one text block, `isError` false | 25/g-display-and-closed #4 (after an unparsable line during definition #3) |
| G discovery errors (no `call_state`) | `InvalidRequest`, `AuthorizationDenied`, `DownstreamError`, `ServerUnavailable`, `UnsupportedFeature` | 25/g-discovery, 26/g-list-downstream-error, 25/g-no-servers |
| H tools/list errors (no `call_state`) | Gateway: `-32000`; a server's own failure leaves it out of the list instead (26/h-legacy-scripted-peer #1 #2, 26/h-job-unavailable #1) | 26/h-modern-synth #11 |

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
5 s `Busy` (its timing races the active request's own 40 s deadline; its envelope is section 5 item 13; #34 of
26/h-admission-and-cancel pins the H tools/call form), notification windows (`notify-during`, `notify-after`), downstream paging, and the
per-request send budget. That budget counts every downstream message of the request at send start (a start's negotiation is charged to no request), and a
tools/call is sent only when there is room for it and a reserved cancel: `a_call_keeps_room_for_its_cancel` and
`a_call_at_the_boundary_is_refused_and_a_timed_out_call_sends_its_cancel` (AC-5) assert the one-slot refusal and the
two-slot dispatch. The session-wide 32 calls of 26/h-admission-and-cancel are a different budget and prove nothing
about it.

## 5. Decided values

Owner decisions of 2026-12-11 (vector review F1, F3, F5 and every recommendation of its section 5 table). These were
values the spec left open; they are now fixed for these vectors.

1. Gateway identity: `{"name": "codemode-gateway", "version": "0.3.1"}` (the package version; a version bump changes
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
   since p4-server-registry S9 only for a 2025-11-25 `initialize` without a well-formed `clientInfo`; another client
   name and a 2026-07-28 request identity are never refused.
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
14. A Gateway-originated error with no tool-result form (an H tools/list ending in `Timeout`,
    `ResourceLimitExceeded` or similar; a server's own failure leaves it out instead, item 15): `-32000`, the code's fixed message, `data: {"codemode": {"error":
    <code>}}` without `call_state`.
15. A downstream JSON-RPC error behind an H tools/list leaves that server out of the list, counted (p4-server-registry
    S8; 26/h-legacy-scripted-peer #1 #2); no error and no `call_state` reaches the Host.
16. Synth I/O violation (unparsable line, request from synth) or synth exit after send start: `ServerUnavailable`, state
    `outcome_unknown`, no downstream cancel (the connection is closed); in G the same code without state. An exit is
    restartable: a later request starts synth again (25/h-unexpressible-and-null #6); a violation is not. Unsupported
    complete replies stay `UnsupportedFeature`.
17. Malformed tools/call: `arguments` present and not an object (array, `null`, ...) or `name` missing or not a
    string; absent `arguments` is accepted as `{}`. A G-only name in H, or a non-G name in G, with malformed
    arguments gets `-32602` "invalid arguments". Malformed tools/list (non-object `params`, or a cursor that is `null`
    or not a string): `-32602` "invalid arguments", no downstream list. Malformed work requests go through admission.
18. A G definition refused by `decide` sends no downstream tools/list (R5).
19. Compared downstream counters: `tools/list`, `tools/call`, `notifications/cancelled` and synth spawn attempts.
    Lifecycle sends are not compared; a start's negotiation is charged to no request (section 4).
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

Changed by long-parallel-runs (owner approval pending; this paragraph is replaced by the approval record): the three
vectors that carry the G tool list get the new `run_code` description and the optional `timeout_seconds` member of its
input schema (`docs/changes/long-parallel-runs`, spec S6 and S10), nothing else. Their new hashes are in the table below:
`2025-11-25/g-discovery.json`, `2025-11-25/g-no-servers.json` and `2026-07-28/g-list-downstream-error.json`.

Also changed by long-parallel-runs, G3 (owner approval pending). Relay version 3 (spec S7): the scripted cores write
`ready` and `run` numbers, read `open`, send `cleanup` `deferred` and serve several runs, and the expected results say
`deferred`; a run whose core ends without a result is a `failed` run with its calls (spec S6). That is: the four `g-run-code` vectors, `g-discovery` and `g-no-servers`. Admission classes (spec S4): where a case
relied on one active request, each request now waits for the response before it (`g-list-downstream-error`,
`g-display-and-closed`, `h-unexpressible-and-null`, `h-legacy-scripted-peer`, `h-child-job-membership`,
`h-scripted-replies`), and `h-admission-and-cancel` holds three of the four H places with three more slow calls. The
new hashes of the 13 changed files are in the table below.

Changed by server-scale (owner approval pending; this paragraph is replaced by the approval record): H sessions declare
`tools.listChanged: true`; a search and an H list read the catalog and send nothing, the collection sweep at serve start
is not counted and its link is stopped after its step, so a later use starts synth again; in-code searches have no
metadata sends. `2025-11-25/g-display-and-closed.json`, `2026-07-28/g-list-downstream-error.json` and
`2026-07-28/h-legacy-scripted-peer.json` also change their steps or purpose (a definition, which reads the live
listing, takes the place of a search that would have listed again). The new hashes of the 17 changed files are in the
table below.

Approved by the owner on 2026-12-19 (chat), p4b-session-http: the hashes of `2025-11-25/h-deadline-and-list-changed.json` and
`2026-07-28/h-scripted-replies.json` below are new. Both encode the old 5 s request deadline, which P4b replaces by
40 s: the first now scripts a 41 s delay on a synthetic peer, the second changed its one delay from 6000 to 41000 ms.
The session request vectors have their own set under `session/`.

Also approved by the owner on 2026-12-19 (chat), p4b-session-http (owner-approved exception of 2026-12-19 to the preservation rule: the public
`run_code` description changes its limit from "5 s" to "20 s", only that token). New SHA-256 of each vector that carries the description:

- `2025-11-25/g-no-servers.json` `3354e6ceb561a6e828f1638b91773b1639741c93b191e0bfeb0b1264064340b2` (was `82d8acd38ec9bff74bb64e4a1d99fc07ce2fc22c076c48bcd68ff0ea19c86d8a`)
- `2025-11-25/g-discovery.json` `f9a0e3c6a8cfc399c9d2ce87048167fec36e1e8dcc5f1e931f1c3be7673ad394` (was `4161f27603ade4dea8f5c7ba5a64477d66788d067e5a4c728a6ff55bd7e5cea8`)
- `2026-07-28/g-list-downstream-error.json` `ac5144150d6c091252626b9bcceb30cdabe670ff2cb72df3736a1bbb022094dc` (was `836c1b7515b569f79687c6a23856ae86b58da5f75d200ba0763f018f03d9717b`)

Approved by the owner on 2026-12-19 (chat): the hashes of these 18 files, changed by p4-server-registry. The 2026-12-11
approval covers the unchanged files and the earlier hashes of these files in Git history.

- `2025-11-25/g-discovery.json`
- `2025-11-25/g-display-and-closed.json`
- `2025-11-25/g-no-servers.json`
- `2025-11-25/g-run-code-legacy-synth.json`
- `2025-11-25/g-run-code.json`
- `2025-11-25/h-unexpressible-and-null.json`
- `2025-11-25/initialize-identity-mismatch.json`
- `2025-11-25/initialize-identity-missing.json`
- `2025-11-25/initialize-proposes-2026.json`
- `2025-11-25/initialize-third-revision.json`
- `2026-07-28/g-list-downstream-error.json`
- `2026-07-28/g-run-code-legacy-synth.json`
- `2026-07-28/g-run-code.json`
- `2026-07-28/h-child-job-membership.json`
- `2026-07-28/h-job-unavailable.json`
- `2026-07-28/h-legacy-scripted-peer.json`
- `2026-07-28/h-negotiation-third-revision.json`
- `2026-07-28/lifecycle-discover.json`

Approved by the owner on 2026-12-11 (chat) after an independent static review, and for the files above on 2026-12-19.
SHA-256 of each file's exact bytes (the folder is stored with `-text` in `.gitattributes`, so line endings are never converted).
`tests/generations.rs` fails if any vector file is missing, extra or differs from this list.

| Vector | SHA-256 |
|---|---|
| `2025-11-25/g-discovery.json` | `5ca300c0ea50e716948559cadc66a217e3b3c83c9ec4716f4ce121a3cac538c8` |
| `2025-11-25/g-display-and-closed.json` | `cacd9b0332c54b5f558ad6ec4cda6f18dcaf882d8391bafe48730b35a46d4d46` |
| `2025-11-25/g-no-servers.json` | `6550f414ee407cc9acb1cec6585c813d662d82d55a2a3e278f17c165b8ed5600` |
| `2025-11-25/g-run-code-legacy-synth.json` | `2029aa903d1764e6e3018a5b169344a3c229a412c409c38a630104b656657b6b` |
| `2025-11-25/g-run-code.json` | `00618f610057556cc1e0a832bbf3072f32df7eca6a28b0956d55e39a571d44ae` |
| `2025-11-25/h-deadline-and-list-changed.json` | `9b725d57ba6042ea0cdaf47f30a1c0f55f30809e27d052849374ddaa7d92c0a0` |
| `2025-11-25/h-legacy-synth.json` | `d90f49871c5ad0ad19d179565381212dfb8dda928cd66f72b2e81ebeaf7c0144` |
| `2025-11-25/h-modern-synth.json` | `21910afa57a2ccaba19b93dba03c8a5e9b87cb7bfb8cc5c22bc0d419f4af4c81` |
| `2025-11-25/h-unexpressible-and-null.json` | `79c8dcb439302547c0982ecf903ff22552f38d12790a858a2075e5758777b74a` |
| `2025-11-25/initialize-identity-mismatch.json` | `71334d3dc474db80a97207bf92fd58162db076b041903f557b41e241291e022c` |
| `2025-11-25/initialize-identity-missing.json` | `0c917b86e1dc35cf5162905e286751f506c5792c1f8606ecfb5d9f4097bb95be` |
| `2025-11-25/initialize-proposes-2026.json` | `ab9ea49eaf3ae88dd4e029d27c9f835c2610b24ec8970c94005b5558c8a6dcd2` |
| `2025-11-25/initialize-third-revision.json` | `dcf1894e8d90d62278615384dc30a8dff2d3bb1b5fb295d563d879430a1d6e81` |
| `2026-07-28/g-list-downstream-error.json` | `771feb83b7b1fc7bc42313a16c9f4f9e90fab9b224514fbd7708962fb7e69b5e` |
| `2026-07-28/g-run-code-legacy-synth.json` | `3ce8d59fbbdb63539d8cb278a01ffb74d546d87d318b03193d57a71195386aba` |
| `2026-07-28/g-run-code.json` | `22a4c65998a155f1911b2c259a43a2155ad86c8910b2ceaa34f00719f96f11e6` |
| `2026-07-28/h-admission-and-cancel.json` | `912e055c9fc777069069386800c67325b86ac7e603c1bd37ccd7249f950fca91` |
| `2026-07-28/h-child-job-membership.json` | `235e16be4572d0475bd97bb7cad441c1ce2eaf1eaca9151a9918781194107d4d` |
| `2026-07-28/h-empty-allow.json` | `61aa32c102f484febba64ebad992dd70352e822d088ecbe3be716a3f5f5a7caa` |
| `2026-07-28/h-inline-legacy-synth.json` | `de0e5e052f5f613e8ada3deff2d26a1f84f460f3b677b8014f518ce21e6a5b71` |
| `2026-07-28/h-job-unavailable.json` | `5517b03bdaa8bd3d608d69d602b9411f890a794498b4aedab14a90ec16794fcc` |
| `2026-07-28/h-legacy-scripted-peer.json` | `f6111793706f6d2fae1408372ae2039f220b49ab06f4873e6952b85225238e1c` |
| `2026-07-28/h-modern-synth.json` | `5c514e5fbc649a9d21d2c8f6558b9d55c0ddf5dcaba949f49cfccdf070654a53` |
| `2026-07-28/h-negotiation-third-revision.json` | `e58a4692abb81603eba9da8078ea7383417f3fe5b710f7f4364e1432b893b09e` |
| `2026-07-28/h-scripted-replies.json` | `65de4fbc6cecfcacd3ce1f755ac5f0142199baf2b7cd283e99d396a7459c7cfc` |
| `2026-07-28/lifecycle-discover.json` | `7eed8cd8eaac1d6b24018853654eb208c7920a7d4211edab2d12e11799f74ccc` |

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

Approved by the owner on 2026-12-19 (chat): the hashes of these 12 files, changed by p4-server-registry. The 2026-12-11
approval covers the unchanged files and the earlier hashes of these files in Git history.

- `relay/active-call-outcomes.json`
- `relay/active-discovery-and-denials.json`
- `relay/active-gateway-faults.json`
- `relay/active-invalid-run-content.json`
- `relay/active-invalid-run-version.json`
- `relay/active-limit-body.json`
- `relay/active-order-violation.json`
- `relay/active-oversize.json`
- `relay/active-second-call.json`
- `relay/pre-run-hello-different-version.json`
- `relay/pre-run-hello-good.json`
- `relay/pre-run-hello-unknown-field.json`

Approved by the owner on 2026-12-11 (chat) after an independent static review, and for the files above on 2026-12-19.
SHA-256 of each file's exact bytes, in the core's `include_str!` order. `tests/relay.rs` and the core `include_str!` test fail if
any relay vector is missing, extra or differs from this list.

| Vector | SHA-256 |
|---|---|
| `relay/active-call-outcomes.json` | `51a390f8b9868c5be245217132210097942a8c7143f091ec96e2322c6afbd21b` |
| `relay/active-discovery-and-denials.json` | `d1d478e3539a58bb4f0496582ce4f7866367cf513067324d6eb15e96dcfcd7c8` |
| `relay/active-gateway-faults.json` | `f350a91473ca45688127024277e53ab4ebf24b768211bdbf54b255e3c4a89d45` |
| `relay/active-invalid-run-content.json` | `a1eccb678261087bb6550f13576a5663d5a314b9018bfecb0345a7ceb0c2cb17` |
| `relay/active-invalid-run-version.json` | `a709373555467b48683a538c72a68899eb5a53157885008d6354c80055a454c5` |
| `relay/active-limit-body.json` | `d863d484a1ff7aedc8fc15f41835ccf60d1fb3c9fe94bbe26ba3486113c02a5b` |
| `relay/active-order-violation.json` | `d827b6fa8fc470db720cbe125e89c4c31939dfb009a56c304973dba07e2b4ba3` |
| `relay/active-oversize.json` | `81b47cf50cc0cc9cbbde0fab088529c663ebaf3a20ef6314526f129d5ce46dc7` |
| `relay/active-second-call.json` | `9bc2bd81c130e6e2ffe17600f1a02b30735157a80e5921d22fcd1c7977614953` |
| `relay/pre-run-hello-different-version.json` | `8a2081d2f8c2e81c97b73c822b973c93a59df58722297a663eea7566002eb320` |
| `relay/pre-run-hello-good.json` | `ee846d463892f4fb2e60fb37477b3a5a14aa319c211f901dcca07b8afb93829c` |
| `relay/pre-run-hello-malformed.json` | `6cfbab8e23aca5d7544931f0f70c2b197962063ec64da2e5975e8af3f324442b` |
| `relay/pre-run-hello-missing-version.json` | `c5ab76e626db4cd1b56b7054d010d9f3b6fe7456cd434f1b3a17c1625bc57627` |
| `relay/pre-run-hello-out-of-order.json` | `734673697a2016b6c24a9e28802a4dc88d23ed076ee1881e92774b2c07f3452e` |
| `relay/pre-run-hello-oversize.json` | `7e933c159159ca5e7f903d0cb073264bd11fb717f763e8a29e52256665acb792` |
| `relay/pre-run-hello-unknown-field.json` | `08856e3ae5918bba683fff7b5a7b174736e97366129a0c857fe1d63b4b839fd2` |
| `relay/pre-run-hello-unknown-version.json` | `8ae5f9de79213bee9877099a00772e4e24ebf2ffb3d0e48e1ab892e4838c4799` |
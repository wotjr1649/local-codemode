# Gateway and Broker design inputs

- This document is design input for the Gateway and Broker (M2 and later), which are not implemented yet, and it grants no authority to run anything. The owning M2 or M3 change spec restates and approves it (the change spec of that stage restates M4 and M5 inputs). This document alone does not widen implementation, real MCP connections or execution scope.
- Current decisions and contracts take precedence over this document: [D-5](decisions.md#d-5), [D-9](decisions.md#d-9)–[D-12](decisions.md#d-12), [product §3–§6](product.md#3-stages). Until M2, [run-code §4](run-code.md#4-mock-broker-registration-and-authorization) (the Mock Broker is inside cli) and IPC v1 ([ipc-protocol](ipc-protocol.md)) remain in effect. The Gateway is a separate executable `codemode-gateway.exe` of the library crate `codemode-gateway`, and it communicates with the gate core `codemode.exe` only through a narrow, versioned relay contract ([D-11](decisions.md#d-11)).

## 1. Execution modes

- The Gateway is a local MCP server that many projects and MCP servers reuse, and it does not require individual projects or downstream MCP servers to be modified or to implement Code Mode ([R-01](product.md#r-01)). The Host connection is stdio, and no resident service or web admin server is built.
- Each session has exactly one code-execution owner. Exactly one of Host built-in Code Mode (Claude Code, Codex) and this product's `run_code` must be active ([D-5](decisions.md#d-5), [R-16](product.md#r-16)).

| Mode | Public tools | Generated-code execution | Security claim | Deployment condition |
|---|---|---|---|---|
| G (default) | Exactly three: `search_tools(query, cursor)`, `get_tool_definition(server_id, tool_id)`, `run_code(code, input)` | A new Native Worker ([native-gate](native-gate.md)) | Worker isolation only for combinations that have a gate acceptance table row (N-01–N-09, [native-gate §8](native-gate.md#8-acceptance-tests-and-residual-risks)); Broker authorization only after [N-10](#n-10) PASS | Host built-in Code Mode OFF. The same downstream server is not registered directly with the Host |
| H (optional, user setting) | Each downstream tool the Broker authorized, as its own MCP tool. No `run_code`. `search_tools` and `get_tool_definition` are not exposed until the M2 spec is revised and audited (§7 10) | The product runs nothing. No Worker. Results flow into Host code | No code-isolation claim. Only Broker authorization, credential custody and per-request budgets ([N-10](#n-10)) | Assumes Host built-in Code Mode ON. If it is off, the Host calls Broker-direct tools directly; this is allowed and authorized but is excluded from H measurements and claims. The same downstream server is not registered directly with the Host |
| X (on hold) | Mixing G and Host Code Mode through Codex `direct_only_tool_namespaces` | — | — | On hold until that Codex feature is stable; reviewed again after it is stable |

- A session must not expose the G and H tool sets together. The mode does not change during a session, and no tools change notification (listChanged) is sent because of the mode.
- No mode has a path that bypasses the Broker. H's Broker-direct tools use the same Broker decision function (§2) and per-request admission and budgets (§3) as G. No passthrough that bypasses the Broker is built, and any path added later also goes through the common Broker.
- The product cannot enforce the deployment conditions. doctor warns within what it can verify and reports items it could not verify as `UNVERIFIED`. If the same server is registered directly with the Host, calls on that path have no Broker guarantee.
- In G, if Host built-in Code Mode is on, Host code calls `run_code`, which is nesting. The Worker guarantees do not weaken, but it violates the deployment conditions, and its results are not used for G measurements or claims.
- H creates no Worker, so Worker isolation ([native-gate](native-gate.md)) does not apply.

**Mode selection.**

- The mode is a single value in a trusted user-level setting (profile), and the default is G. Project files, `.mcp.json` launch arguments, environment variables, tool output and the Worker cannot set or change the mode. Launch arguments and environment variables are used only as hints checked against the setting.
- The profile's fields, location and schema (including the expected Host), and the handling when several Hosts share one Gateway, are decided in M2 (§7 12).
- Environment-variable hints are checked once at process start. clientInfo is checked on every request that carries it; a mismatch is refused, and an absent value is `UNVERIFIED`. The MCP generation follows [product §4](product.md#4-mcp-version-principles) and §9.

| Hint check result | Handling |
|---|---|
| Definite contradiction: G but `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` is inherited, or the Host name in clientInfo differs from the profile's Host | Refuse the start (for clientInfo, that request). The refusal message names the causing variable and the fix (remove that variable from the shell environment or the user settings, or change the profile to H). This rule accepts the known false positives below (owner decision) |
| No hint | doctor reports `UNVERIFIED` and the Gateway proceeds |
| Hints match | Proceed. A match grants no permission and does not prove that the deployment conditions are met |

| Host | Visible hints | Known false positives and false negatives |
|---|---|---|
| Claude Code | It passes the user's shell environment to stdio MCP servers by default, so `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` and `CLAUDECODE` can be visible. clientInfo is a value the Host reports about itself | False positives (Host Code Mode is off even though the value is `1`): managed settings `0` together with shell `1`; a `REPL` deny rule, `--disallowedTools REPL`, `--restricted`; an unsupported model or surface (VS Code panel, Desktop app, non-interactive run). False negatives: a value turned on only in the env of `~/.claude/settings.json` (whether it reaches MCP child processes is UNVERIFIED); `CLAUDE_CODE_MCP_ALLOWLIST_ENV=1` filters that variable out |
| Codex | Based on analysis of the public source rust-v0.174.0: it clears the stdio server environment, then adds only the `DEFAULT_ENV_VARS` allowlist, the variables named in `mcp_servers.<id>.env_vars`, the values of `mcp_servers.<id>.env` and CA-related variables, and removes non-inheritable variables, so there is no mode hint. clientInfo reports `codex-mcp-client` | No environment-variable hint. The actual behavior is observed in §9 |

## 2. Server registration and authorization

- **Registration:** Server IDs, launch images/arguments or remote origins/allowed redirects, account/tenant/credential scope and per-tool allowed targets are registered only in trusted user/Host settings. The repository, the Worker and MCP responses cannot override a server or add permissions ([R-08](product.md#r-08)). The Gateway does not search for and run arbitrary project configuration files, and does not follow endpoints or commands in tool results. Starting an existing MCP process is itself an execution with user privileges, so the origin and approved scope of the configuration are verified before start. Synthetic servers also go through fixed local registration and allowlist authorization ([product §3](product.md#3-stages)).
- **Credentials:** Only the Gateway owns them ([D-11](decisions.md#d-11)); they are not put into the Worker, code, dynamic definitions or logs.
- **Intersection rule:** Every call is the intersection of `user ∩ Host ∩ session ∩ server ∩ tool` with meaning, arguments, path/remote target and budget. The same decision function applies to search, definition lookup, direct tool paths (including H Broker-direct), the Worker and resource/prompt routing. Worker requests are judged only when received on the real dedicated IPC bound to the run. Tools that a request can discover must also be within the authorized scope.
  - MCP annotations/descriptions, approval marks from the Worker and Host name strings grant no permission. That the Host approved a script or `run_code`, or that a Host permission rule (per tool name) allowed it, also does not replace or widen the Broker decision on each call (the same principle as "Approving the script does not grant blanket approval for every tool call" in MCP client best-practices (2026-07-28)). Schema checks do not replace meaning checks.
  - Even when the core refuses a ToolCall outside the allowed call set the Gateway announced, that set is for comparison only and is not a basis for permission ([D-11](decisions.md#d-11)).
- **First real connection:** Only lookup servers/accounts/targets/tools/arguments reviewed in advance are allowed (an explicitly allowed read-only scope, [R-09](product.md#r-09)).
  - Create, modify, delete, Shell, general code execution, file changes, privilege escalation and arbitrary URL browsing must not be registered in the allowlist by a workaround. Read-only annotations and tool names are not trusted as guarantees, and the effects of tools whose names do not look like writes are also reviewed.
  - Path tools must check, after normalization, the final target, links, case/aliases and change races according to the server's real semantics. If a remote server cannot enforce or verify that boundary, that tool is excluded from initial support.
  - Worker isolation is not claimed to protect the downstream server's own code and side effects. Lookup results and the risk of the service's own side effects need separate approval.
  - A follow-up change that states the concrete account/tool policy settles the allowed scope of real server connections. Entering M4 requires [N-10](#n-10) PASS and owner confirmation of that policy (server, launch configuration, account, target, tool, arguments).
- **Server isolation:** Sessions, authentication and token audiences are isolated per server, and results or server change notifications do not widen permissions already approved. A tools/list change invalidates the current metadata and triggers re-review. Calls to an approved endpoint do not mix in product diagnostics or other servers' data/tokens ([R-13](product.md#r-13)).

## 3. Budgets

- **admission:** Across the whole Host process, the Gateway has 1 active request and a waiting queue of 32. `search_tools`, `get_tool_definition`, `run_code` and H Broker-direct tool calls all count here. One Broker-direct call is one request. Calls that Host code makes in parallel also follow active 1 / waiting 32, so they are serialized or refused by the waiting deadline. A waiting request that cannot start processing within 5 s of acceptance is also refused.
- **Request-owned budget:** Each request has input 1 MiB, output 1 MiB, cumulative bridge receive 1 MiB and 32 downstream requests. Worker/bridge bytes and call counts keep accumulating in this budget, and intermediate stage transitions do not reset the counters.
- **deadline:** `search_tools`, `get_tool_definition` and H Broker-direct calls get 5 s from processing start. `run_code` gets 10 s of preparation for input validation, probe, prepare and Ready, 5 s of execution activated when Start is sent (including all MCP/bridge waits), and a separate 5 s for reaping. Excluding the waiting queue, the maximum stage time is preparation 10 s + execution 5 s + reaping 5 s; even if preparation takes 6 s, execution can use 5 s after a successful Ready. A stage that ends early does not raise another stage's limit. Slow frames before and after Host input receipt are also bounded by the admission/preparation deadline and size limits.
- **Charging:** Each tools/list page of `search_tools`, the downstream request of a definition lookup and later authorized resource/prompt calls are charged once per downstream send. Local operations with no real send need not charge the remote call count, but they use the request/queue/deadline/input-output budgets. Refused requests also bear admission/input-check costs and limits, and the remote call count is charged when the send starts. On excess, the request does not succeed truncated but ends with an explicit error. Decoders/HTTP bodies also do not allocate the whole body without limit before the cumulative check.
- **No cache:** There is no cross-request search/definition cache ([product §5](product.md#5-deferred-items-and-release-conditions)). Metadata during processing is held only within that request's receive/output budget and is discarded when the request ends. A product cache is introduced only after a total bytes/items/eviction contract is added to the spec. Host/model caches in performance comparisons continue to be measured separately from the product cache.
- **Notifications:** Asynchronous change/progress notifications use the receive budget of the active request when they can be attributed to it. Notifications and control messages outside a request are limited per MCP connection to 32 messages and 1 MiB per fixed 5 s window, plus a queue of 32; on excess or a parse violation that connection is closed and is not restarted automatically before re-approval. When a tools change invalidates the current metadata, that request ends with an explicit error and no synchronous endless re-discovery is done.
- **Connections:** At most 32 allowed server connections per session. No separate, unaccounted discovery path exists outside the given connections/requests.
- **Meaning:** This does not cap the lifetime total of repeated requests. Finite active/waiting/unit request and notification limits and the absence of cross-request caches control memory and work. All related limits are part of P0 ([ipc-protocol §3](ipc-protocol.md#3-p0-limits)), and the core sets the isolation policy, P0 limits and per-run call budgets independently of Gateway input ([D-11](decisions.md#d-11)).

## 4. External call semantics

- [ipc-protocol §5](ipc-protocol.md#5-errors-and-result-status) owns the lists of external call states and run result states.
- After a send starts, response loss, cancellation or a server crash is not assumed to have had no effect. An MCP cancellation notification does not guarantee forced termination or cancellation of side effects.
- Even read-only calls are not re-run automatically; the user sees the unknown state and makes a new request (no automatic re-call of non-idempotent or outcome-unknown calls, [product §5](product.md#5-deferred-items-and-release-conditions) Replay).
- External MCP cancellation, a confirmed result and an unknown outcome are distinct from Worker termination ([R-12](product.md#r-12)). The authority to terminate an external server differs from the authority to terminate the Worker.

## 5. Staged MCP and JS capabilities and preservation

| Stage | Provided and verified | Handling of capabilities not yet provided |
|---|---|---|
| M0 Native | Fixed own Worker, IPC, policy, budgets, termination ([native-gate](native-gate.md)) | No JS/MCP execution |
| M1 JS | Pure computation and input/output on the [D-8](decisions.md#d-8) engine, mock `tools.call` ([run-code](run-code.md)) | No JIT, FFI, dynamic modules/files/network/Shell/plugins |
| M2 Synthetic Gateway | Progressive search, definition and code execution in the stdio Gateway, a fixed synthetic MCP server and mock bridge, H Broker-direct (mock) with mode selection and hint checks, the §3 discovery/notification/queue limits, no cache, full result preservation, contract tests for both generations, a Host smoke that uses only synthetic tools (§9) | No real servers or authentication. Local mocks are not evidence of real MCP or authorization |
| M3 Authorization | The intersection on every path (including H Broker-direct) from server registration/start/authentication on, argument/target semantics, forgery, privilege escalation, links/races, target/audience isolation, cancellation, unknown state, no automatic retry. Passes [N-10](#n-10) with synthetic mocks without real accounts | Real MCP stays blocked |
| M4 Real lookup | One approved read-only server ([product §3](product.md#3-stages)). Downstream stdio/Streamable HTTP negotiation, pages, change notifications, text/image/audio/resource/structured, progress/cancellation, errors, authentication/sessions, [N-11](#n-11) and common authorization and budgets | resources/prompts explicitly unsupported: not advertised, and a standard error on request |
| M5 Windows verified build | Real paths of both Hosts (per G/H mode), distributables, support table, no transmission, regression, [N-12](#n-12) | No support declaration for unverified OS/CPU/Host combinations |

- The M2 change fixes the real MCP tool names and input/output schemas. Full schemas are not injected into context every time; definitions are returned only when needed. Real server commands not chosen yet are not specified as if they were executable.
- **Compatibility tests (M4–M5):** initialization/version negotiation and capabilities, pagination, tools change notifications, distinguishing JSON-RPC errors from tool isError, text/image/audio/structured results, progress and cancellation, authentication/session isolation, transport termination. The supported generations are [product §4](product.md#4-mcp-version-principles) and [D-10](decisions.md#d-10), fixed by per-generation evidence of what real Hosts/SDKs negotiated (§9). A supported-version mismatch is not ignored. Streamable HTTP origin/authentication/session handling and local stdio lifecycle are checked separately.
- **Preservation:** An explicit intermediate representation keeps the type, order and metadata of every content block. Binary data that passes through the Worker is handled as base64 plus type information counted in the budget, and is restored to a supported type in the final MCP response. URLs are not fetched automatically, and image/audio is not silently dropped as text. If a version, type or size cannot be handled, it is refused before dispatch or marked as an explicit error after the response is received, and the remote-effect state is preserved (not flattened into success text). The same limits apply to conversion between Runtimes and to held definitions. The result layers (per-revision MCP adapter, Gateway control result, Worker data contract) are in [D-11](decisions.md#d-11), and the result format of the current IPC v1 is in [ipc-protocol §4](ipc-protocol.md#4-message-bodies-and-correlation).
- **JS:** The choice to implement the product in Rust does not guarantee that third-party SDKs/interpreters are implemented internally in Rust. Trusted Rust Native bindings are distinct from the FFI ban for generated JS. Hiding Runtime APIs alone does not replace Native blocking tests. The engine-selection criteria are in [workspace §2](workspace.md#2-cargo-and-package-boundaries).

## 6. Claim rules and measurement

- **Comparison conditions:** O (Host Code Mode OFF, direct MCP without the Gateway), Native (Host built-in Code Mode calls MCP directly), G (Host Code Mode OFF), H (Host Code Mode ON, Broker-direct). The comparison timing, non-inferiority margin, repetition count and the location of measurements are in [product §6](product.md#6-value-measurement).
- The Host version, model, mode settings, task set and repetition count of Claude Code and Codex are fixed and recorded, and the results apply only to that version.
- The baselines are direct MCP, the dynamic discovery of both Hosts, and Host built-in Code Mode at a fixed version. For both Hosts, report total tokens (including definitions, retries and one-shot reinjection), code generation/search overhead, cache and result costs, and accuracy, latency, memory and concurrency. Native preparation, JS, MCP and model/search/cache costs are separated, and targets are not met by lowering accuracy or blocking. A follow-up change fixes quantitative targets and finite load profiles, and concurrency profiles follow the hold in [product §5](product.md#5-deferred-items-and-release-conditions) (concurrency 16 is not enabled without a separate test profile).
- A claim that G is better than Host built-in Code Mode is made only when all of the following hold.
  - The scope is MCP composition tasks. At a fixed Host version and model, task success rate and total tokens must be non-inferior to Host built-in Code Mode within a margin approved before measurement.
  - Latency p50/p95 including Worker startup is published, and failures of the 5 s limit are reported separately. The mixed-session loss that Host tool work suffers when Host Code Mode is turned off in G is also measured and published.
  - Security advantages cite only items proven by gate acceptance table rows (N-01–N-09) and [N-10](#n-10) PASS. For surfaces that cannot use Host Code Mode, only combinations that actually passed go into the support table.
- Not claimed: that G replaces Host Code Mode, that it is an overall safer code mode, OS isolation before a row exists, guaranteed token savings (no savings rate is promised in advance), ZDR/HIPAA compliance, or an advantage on versions that were not measured.
- The Windows comparison with Cloudflare Code Mode, cmcp and Skarn is unfinished separate work and is not treated as done. The change for that work sets its scope and timing, and there is no scope for running those projects' untrusted code on this PC.

## 7. M2 design inputs

These are the M2 design inputs of user decision round 14. This list does not authorize implementation or contract changes; at M2 start it moves into the M2 change spec and gets an independent audit. The same decision's One-shot Worker and the absence of cross-request state, search and definition caches visible to generated code remain, and [product §2 and §5](product.md#5-deferred-items-and-release-conditions) owns the conditions for reopening them.

1. Error semantics for Host callers: returning a failed run as `isError=true` and putting the Host-only ExecutionResult in `structuredContent`. Semantics and diagnostics for the misconfiguration where Host Code Mode is on in G (nesting where Host code calls `run_code`).
2. JS error model: `tools.call` throws failures as typed exceptions (status, code, detail). outcome_unknown is a separate type and is not retried automatically. Limit-exceeded errors carry the observed size and the kind of limit.
3. TS declarations: generated from JSON Schema. Downstream descriptions are treated as untrusted text, length-limited and escaped, and grant no permission.
4. In-code discovery (search/describe): a bridge path that uses the same Broker decision (§2) and the §3 budgets.
5. A cap on the number of bridge calls in progress at the same time within one run (keeping synchronous `tools.call` and the hold on parallel Promise calls are in [product §5 and §6](product.md#5-deferred-items-and-release-conditions)).
6. Source separation: distinguish Gateway state from downstream content (for example, Gateway state goes only in `structuredContent` fields).
7. The 5 s execution limit includes all MCP waits. It is to be measured again with real MCP in M4.
8. (Superseded) MCP protocol version: superseded by [product §4](product.md#4-mcp-version-principles) and [D-10](decisions.md#d-10) (latest revision first with compatibility for earlier generations, conservative cache hints, the Host generation judged only by observation). Observation of the negotiated generation is §9.
9. Host MCP output limit: Claude Code's `MAX_MCP_OUTPUT_TOKENS` defaults to 25,000 tokens, and text over 50,000 characters is saved to a file. Decide its relation to the product's 1 MiB output.
10. Per-tool exposure in H: the naming rule, list size, whether `search_tools` and `get_tool_definition` are exposed alongside (not exposed until decided), and the relation to Host permission rules (per tool name). The budget gaps are also decided:
    - Do admission and budgets apply to tools/list generation that the Host starts?
    - The cost of fetching definitions again on each call without a cache, and whether it fits within the budget of 32 downstream requests.
    - Is listChanged sent to the Host when the downstream list changes?
11. doctor: a warning about direct Host registration of the same downstream server, and a report of the mode hint check result (match, contradiction, UNVERIFIED). Duplicate-registration detection reads only server-identifying fields from Host settings files (`~/.claude.json`, `.mcp.json`, `~/.codex/config.toml` and so on). env and header values are not parsed, stored or printed. If the format cannot be parsed, the result is UNVERIFIED.
12. Mode profile: fields, location, schema (including the expected Host), and the handling when several Hosts share one Gateway ([R-01](product.md#r-01)).

## 8. Authorization and verified-build gates and Host support table

- N-10 is the authorization and real-MCP transition gate (the condition for completing M3 and entering M4), and N-11 and N-12 are verified-build (M5) gates. The Native gates N-01–N-09 are in [native-gate §8](native-gate.md#8-acceptance-tests-and-residual-risks).
- If even one mandatory sub-test in an area is missing, that area does not pass. The path→input→effect→verdict→evidence below is the design basis for the commands and fixtures of the owning change, not a run result. Verdict states and evidence rules follow [native-gate §1](native-gate.md#1-structure-requirements-and-verdicts), and an unattempted path, an absent target or an observation failure is not PASS.

| Test | Path and input → effect/verdict | Required evidence |
|---|---|---|
| <a id="n-10"></a>N-10 Authorization | Registration/start/authentication/discovery/tools (including H Broker-direct)/cancellation and the origin of the mode setting → permission intersection, blocking of forgery and out-of-scope requests, preservation of unknown state, no union of G/H tools, start refused on a definite contradiction, proceeding as UNVERIFIED when there is no hint, mode fixed during a session (no listChanged for the mode) | synthetic Mock responses/authentication/path races, call counts per path, 0 duplicate side effects, tools/list per mode |
| <a id="n-11"></a>N-11 MCP preservation | Each transport/negotiation/block/error/progress/cancellation/change notification → exact conversion or explicit non-support | Comparison of frames and redacted results on both sides, conformance of the two real Hosts |
| <a id="n-12"></a>N-12 Distribution/measurement | The same candidate ([D-6](decisions.md#d-6)) in a clean standard user environment, both Hosts, repetition/load, comparison with plain MCP and Host built-in Code Mode (per G/H mode) → support table/cost/accuracy | lock/commit/features/build/binary hashes, real installation requirements, fixed Host version/model, pre-approved margin, total tokens/cache, latency/memory |

**Host support table.** The common fields of a support table row (release, build, CPU, Host version/mode, edition (attribute), artifact hash) and the support verdict are defined by [native-gate §2](native-gate.md#2-support-and-refusal). The Host-side rules are as follows.

| Item | Rule |
|---|---|
| Host mode of a row | For each of the two Hosts (Claude Code, Codex), record Host built-in Code Mode ON/OFF and the G/H mode separately |
| What to verify | Show, with evidence per exact Host version/mode/support row, whether nesting, stdio and MCP negotiation work in that mode |
| Adding rows | Record only combinations that actually passed. For surfaces that cannot use Host Code Mode, also record only combinations that passed. Unverified OS/CPU/Host combinations are not declared supported, and success on one PC and one Host is not extended to other combinations |
| Failure | A failure in one row does not relax the policy for all Hosts |
| Host tokens | There is no support table per token kind ([native-gate §3](native-gate.md#3-host-token)) |
| Distribution build | The signed gate acceptance table is an M5 duty ([native-gate §4](native-gate.md#4-capability-acceptance)) |

## 9. M2 synthetic Host smoke observations

- The MCP generation that Host apps actually negotiate and the behavior of the Codex flags are unconfirmed items, and they are observed in the M2 synthetic Host smoke. The smoke uses only synthetic tools and has no real servers or authentication ([product §3](product.md#3-stages)).
- The generation is judged only by observation, and doctor reports it. If an earlier generation is observed, only manual-setting guidance based on the Host app's documentation is shown (marked as such if the feature is in development), and the product does not change Host app settings ([product §4](product.md#4-mcp-version-principles), [D-10](decisions.md#d-10)).
- Before observation, the generation and flag behavior are not settled from documentation or source analysis alone. Observation results go in the M2 evidence record; if they conflict with the §1 hint checks, the §5 compatibility tests or the §7 inputs, the M2 change spec decides again.

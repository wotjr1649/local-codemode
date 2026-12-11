# Gateway and Broker design inputs

- This document is design input for the Gateway and Broker (M2 and later), except §10, which is the binding contract of the implemented part of M2 (the first M2 change: synthetic Gateway) and settles the §7 inputs listed in its disposition table. Everything else stays design input and grants no authority to run anything. The owning M2 or M3 change spec restates and approves it (the change spec of that stage restates M4 and M5 inputs). This document alone does not widen implementation, real MCP connections or execution scope.
- Current decisions and contracts take precedence over this document: [D-5](decisions.md#d-5), [D-9](decisions.md#d-9)–[D-13](decisions.md#d-13), [product §3–§6](product.md#3-stages). Until the second M2 change, [run-code §4](run-code.md#4-mock-broker-registration-and-authorization) (the Mock Broker is inside cli) and IPC v1 ([ipc-protocol](ipc-protocol.md)) remain in effect. The Gateway is a separate executable `codemode-gateway.exe` of the library crate `codemode-gateway`, and it communicates with the gate core `codemode.exe` only through a narrow, versioned relay contract ([D-11](decisions.md#d-11)).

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
| Claude Code | It passes the user's shell environment to stdio MCP servers by default, so `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` and `CLAUDECODE` can be visible. clientInfo is a value the Host reports about itself | False positives (Host Code Mode is off even though the value is `1`): managed settings `0` together with shell `1`; user settings `env` `1` with the shell at `0` (observed in the M2 synthetic smoke, with project local settings also at `0`: the Gateway sees `1` and refuses G while Host Code Mode is off); a `REPL` deny rule, `--disallowedTools REPL`, `--restricted`; an unsupported model or surface (VS Code panel, Desktop app, non-interactive run). False negatives: `CLAUDE_CODE_MCP_ALLOWLIST_ENV=1` filters that variable out. Observed in the M2 synthetic smoke: a settings `env` value (user settings or a `--settings` file) replaces the value inherited from the launching shell for stdio MCP children, so it is not a false negative; a project `.claude/settings.local.json` value for `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` did not reach the Gateway |
| Codex | Based on analysis of the public source rust-v0.174.0: it clears the stdio server environment, then adds only the `DEFAULT_ENV_VARS` allowlist, the variables named in `mcp_servers.<id>.env_vars`, the values of `mcp_servers.<id>.env` and CA-related variables, and removes non-inheritable variables, so there is no mode hint. clientInfo reports `codex-mcp-client` | No environment-variable hint. The actual behavior is observed in §9. On Windows the reviewed source (rust-v0.175.0) terminates the stdio server's Job (or process) before closing stdin, so only record versions published during the session survive ([§10.11](#1011-local-records-and-the-host-smoke)) |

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

These are the M2 design inputs of user decision round 14. This list does not authorize implementation or contract changes; at M2 start it moves into the M2 change spec and gets an independent audit. The first M2 change settled the items as the disposition table after the list says; the items it assigns to the second M2 change stay design input. The same decision's One-shot Worker and the absence of cross-request state, search and definition caches visible to generated code remain, and [product §2 and §5](product.md#5-deferred-items-and-release-conditions) owns the conditions for reopening them.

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

**Disposition in the first M2 change.**

| Item | Disposition |
|---|---|
| 1 Host error semantics | Gateway errors: [§10.8](#108-results-errors-and-effect-state). The `run_code` ExecutionResult and the nesting diagnosis: second M2 change |
| 2 JS error model, 3 TS declarations, 4 in-code discovery, 5 concurrent bridge calls | Second M2 change (they serve `run_code`) |
| 6 Source separation | [§10.8](#108-results-errors-and-effect-state) |
| 7 5 s includes MCP waits | [§10.7](#107-io-guard-admission-and-budgets) for search, definition and H; re-measured in M4 |
| 8 Generation | Superseded; [§10.9](#109-mcp-generations-and-golden-vectors) |
| 9 Host output limit | [D-13](decisions.md#d-13) item 4; observed in the Host smoke ([§10.11](#1011-local-records-and-the-host-smoke)) |
| 10 H exposure | [§10.4](#104-tools-per-mode) and [§10.7](#107-io-guard-admission-and-budgets): naming, no discovery tools in H, list under admission, no definition refetch, no listChanged |
| 11 doctor | [§10.10](#1010-doctor); duplicate registration detection in the second M2 change |
| 12 Mode profile | [§10.2](#102-settings-profiles-and-registration) and [§10.3](#103-start-mode-hints-and-host-identity) |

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

## 10. M2 first change: synthetic Gateway contract

This section is the binding contract of the implemented part of M2: the stdio MCP server `codemode-gateway.exe` with one fixed synthetic MCP server `codemode-synth-server.exe`, mode G discovery, mode H Broker-direct tools and an unavailable `run_code`. It settles the §7 inputs as the disposition table there says. Everything outside this section stays design input, including `run_code` execution, the relay contract between the two executables, the raised internal IPC version, Worker-side result conversion, real servers and authentication.

### 10.1 Terms and boundaries

- "Host" is the Host app (Claude Code or Codex) connected over stdio; "synth" is the synthetic server; "root" is the repository root found by §10.2; "send start" is the moment the Gateway begins writing a message to synth's stdin.
- The Gateway depends on no sandbox, MXC, protocol or Worker code, and protocol and Worker gain no MCP dependency. `codemode.exe` and `codemode-worker.exe` and IPC v1 are unchanged by this contract.
- The Gateway has no network client code, installs no tracing subscriber, sends no diagnostics, and its only child process is synth.

### 10.2 Settings, profiles and registration

- Root: only from the canonical path of the running executable, which must be
  `<root>\target\gateway\x86_64-pc-windows-msvc\(release|debug)\`, with `Cargo.toml` and `.local` in `<root>`. Links and
  reparse points on the path are refused. cwd, environment variables and project content are not used (the gate table
  rule of [native-gate §4](native-gate.md#4-capability-acceptance)).
- File: git-ignored `<root>/.local/config/gateway.json`, at most 64 KiB, read once at start and then fixed.
- Format:
  `{"version":1,"profiles":{"<name>":{"mode":"G"|"H","host":"claude-code"|"codex","record":true|false}},
  "servers":[{"server_id":"synth","allow":["<tool_id>", ...]}]}`.
  Names match `[a-z0-9-]{1,32}`. Unknown fields, duplicate names or entries, a server other than `synth`, a tool outside
  the §10.6 catalog, a missing file, or a link or reparse point refuse the start. `servers` may be empty and `allow` may be
  empty; both authorize nothing (§10.5).
- A profile is one trusted mode decision for one Host ([D-13](decisions.md#d-13) item 3). Launch arguments select a
  profile by name only; they cannot set the mode, the Host or an allow entry.

### 10.3 Start, mode, hints and Host identity

- Commands: `codemode-gateway serve --profile <name>` and `codemode-gateway doctor --profile <name>`. Any other argument,
  or an unknown profile, refuses the start.
- `serve` order: root, settings, profile, environment hint check, Job (§10.6), then MCP on stdin and stdout through the I/O
  guard (§10.7). A refused start writes one fixed line to stderr naming the cause and the fix, writes nothing to stdout and
  exits non-zero.
- Environment hint, read once at start from `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`:

| Profile mode | Value `1` | Value `0` | Absent or other |
|---|---|---|---|
| G | `contradiction`: refuse the start (message names the variable and the fixes of [§1](#1-execution-modes)) | `match` | `UNVERIFIED` |
| H | `match` | `UNVERIFIED` (H with Host Code Mode off is allowed, outside H claims) | `UNVERIFIED` |

  No other variable changes behavior.
- Host identity: the client name is read from initialize (2025-11-25) and from the client identity of every 2026-07-28
  request. Expected names: `claude-code` for host `claude-code`, `codex-mcp-client` for host `codex`. A different name
  refuses that request with a JSON-RPC error, on every request where it appears (a later contradictory request is
  refused even after an accepted one). Where the revision requires client identity and it is missing or malformed, the
  request is refused; where the revision allows it to be absent, the result is `UNVERIFIED` and the request proceeds.
- The mode never changes during a process. The tools capability advertises `listChanged: false`.

### 10.4 Tools per mode

- G lists exactly three tools and H never lists them:
  - `search_tools {query: string (1–256 chars), cursor?: string}`: case-insensitive substring match over tool_id, title and
    description of tools that are allowed (§10.5) and in synth's current tools/list; 20 items a page, ordered by
    (server_id, tool_id). `cursor` is the decimal offset the previous page returned; any other value is `InvalidRequest`.
    Result `structuredContent`: `{items:[{server_id, tool_id, title?, description}], next_cursor?}`, and one text block
    holding the same JSON.
  - `get_tool_definition {server_id, tool_id}`: an allowed tool present in synth's current tools/list returns
    `{server_id, tool_id, title?, description, input_schema, output_schema?}`.
  - `run_code {code: string, input?: any}`: passes admission and the input cap, then returns `UnsupportedFeature`. No Worker,
    child process or downstream message, also when synth is already running.
- H lists one tool per tool that is allowed and in synth's current tools/list, named `<server_id>__<tool_id>`, with
  title, description, inputSchema and outputSchema. Annotations are not forwarded, so Host permission rules cannot loosen
  on downstream claims. An H call maps the name back, runs §10.5, then sends one downstream tools/call; it does not fetch
  the definition again.
- Descriptions and titles are untrusted text: control characters other than newline are removed and each is cut to
  1,024 characters with a marker. They grant nothing.
- Host-facing list responses carry the most conservative cache hints the session revision defines (TTL 0, private).
- In H, a tool whose definition the Host session's revision cannot express (for example a non-object `outputSchema` root
  for a 2025-11-25 Host) is left out of that tools/list response and counted; the SDK never strips it silently. G search
  and definition lookup are unaffected, since they return definitions as application JSON. A direct H call to such a tool
  is decided like any other call (§10.5) and its result follows §10.8; no metadata is kept between requests for it.
- Resources and prompts are not advertised; their methods get JSON-RPC `-32601`.

Denial is indistinguishable per route (no existence oracle):

| Route | Not allowed, unknown, or no registration | Malformed input |
|---|---|---|
| G `search_tools` | The tool is absent from the items; no other signal | `InvalidRequest` result |
| G `get_tool_definition` | `AuthorizationDenied` result, same detail for both | `InvalidRequest` result |
| H tools/list | The tool is absent | — |
| H tools/call (also any G-only name in H and any synth name in G) | JSON-RPC `-32602` "unknown tool", same message for both | JSON-RPC `-32602` "invalid arguments" |

### 10.5 Broker decision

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
  ([§2](#2-server-registration-and-authorization)); synth tools have no targets.

### 10.6 Synthetic server, child supervision and the downstream connection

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
| `forge` | a result whose `_meta` carries the Gateway origin key of §10.8 |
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
  that directory, environment cleared except `SystemRoot`, stdin and stdout piped through the I/O guard (§10.7), stderr
  discarded. The Gateway starts it with Tokio's process API and hands rmcp the guarded pipes; rmcp's child transport is
  not used.
- Client lifecycle: prefer 2026-07-28 with 2025-11-25 as the legacy fallback; the downstream peer's SDK list cache is
  disabled before its first request, with no stale fallback. A negotiated revision outside the two closes the connection
  with `ProtocolError`. Start and negotiation count against the requesting request's deadline.
- Closed latch: a connection that closes, breaks §10.7's I/O rules or fails negotiation is closed for the rest of the
  process and is not restarted; later requests that need it get `ServerUnavailable`.
- Shutdown: on Host EOF, a session-ending §10.7 violation or a fatal error, the Gateway kills synth through its own child
  handle and waits at most 1 s for it, writes the final record version (§10.11) within 1 s (sharing that budget with a write in progress), flushes stdout and stderr, and exits through
  process exit within 5 s in total, without waiting for the blocked stdin reader thread (a known Tokio limit). Closing the
  Job handle at process exit then ends anything left in the Job.
- Only `serve` assigns a process to a Job. doctor and in-process tests never do: tests use a Job provider seam, and the
  real self-Job is exercised only in disposable Gateway processes.

### 10.7 I/O guard, admission and budgets

The values are those of [§3](#3-budgets). The guard is the Gateway's own code between each
pipe and rmcp; rmcp sees only lines the guard passed on, through bounded in-memory pipes, so SDK buffering is bounded by
what the guard admits. The SDK line limits are set as well but are not the enforcement.

- Framing on both pipes: a line is at most 1 MiB + 4 KiB; a line must complete within 10 s (Host) or 5 s (synth) of its
  first byte; each line must parse as one JSON-RPC message. Every received byte is counted before parsing.
- Host-side violations (oversize, incomplete, unparsable, not JSON-RPC) end the session (§10.6 shutdown). Synth-side
  violations close the synth connection (closed latch); a request in flight ends per §10.8.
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

### 10.8 Results, errors and effect state

- Presentation: when synth's result can be expressed in the Host session's revision, H success and downstream tool errors
  (`isError: true`) reach the Host with their content blocks, `structuredContent`, `isError` and block `_meta` JSON-equal
  to what synth sent. Envelope fields that differ by revision may differ, and only those in the revision difference list of §10.9. A result the Host revision cannot express (for example `scalar` to a 2025-11-25 Host) is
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
  in the revision difference list of §10.9, such as `-32002` to `-32602` for 2026-07-28), a fixed message "downstream error", and
  `data: {"codemode": {"error": "DownstreamError", "call_state": "response_received"}}`. The downstream message and data are
  dropped. In G, a downstream JSON-RPC error during a tools/list becomes a `DownstreamError` result.
- A Gateway-originated result has `isError: true`, one text block with the fixed message of its code,
  `structuredContent: {"codemode": {"error": <code>, "call_state": <state, H calls only>}}` and
  `_meta: {"io.github.wotjr1649.local-codemode/origin": "gateway"}`. It carries no downstream content, input value, path or
  peer message. A downstream result that carries that `_meta` key becomes `ProtocolError` (`forge`).
- Codes: `InvalidRequest`, `AuthorizationDenied`, `Busy`, `Timeout`, `ResourceLimitExceeded`, `MetadataChanged`,
  `ServerUnavailable`, `ProtocolError`, `DownstreamError`, `UnsupportedFeature`.
- `call_state` applies to H tools/call only (states of [ipc-protocol §5](ipc-protocol.md#5-errors-and-result-status));
  discovery and `run_code` errors carry none. Nothing is retried automatically, read-only tools included.

| Cause | `call_state` |
|---|---|
| Refused before send start: decision, admission, input cap, closed latch, synth start or negotiation failure | `not_dispatched` |
| Complete reply of any variant or JSON-RPC error received, including when presenting it fails (output cap, `forge`, additional-input or task reply, `UnsupportedFeature`) | `response_received` |
| After send start and before a complete response: deadline, receive cap, synth I/O violation or exit, `MetadataChanged`, Host cancellation | `outcome_unknown` (a cancel notification is sent to synth first when its connection is still open). A reply arriving later is discarded as `late` (§10.7) and does not change this state |


### 10.9 MCP generations and golden vectors

- The Gateway server's supported revisions are exactly `2026-07-28` and `2025-11-25` (the SDK default of five is overridden). Host and synth revisions are negotiated independently; contract tests cover all four combinations, running the Gateway in-process with a Host client fixed to each revision, against synth started normally and with `--legacy-only`.
- Expected outputs are fixed golden vectors under `crates/codemode-gateway/tests/vectors/`: each is a Host request (or synth reply) with the exact expected Gateway output as JSON values. The `README.md` there pins the official MCP schema commit and the SHA-256 of the two schema files (the schema files are not copied), lists the differences between the two revisions that touch initialize or discovery, tools/list, tools/call, results, errors, cancellation and cache hints, and records the SHA-256 of each owner-approved vector. A test fails if a vector file differs from its recorded hash, and no test reads a vector before the owner has approved it.
- The vectors cover every §10.4 route, every §10.8 cause, every listed difference, absent versus null fields and the unsupported-revision refusal.
### 10.10 doctor

`codemode-gateway doctor --profile <name>` prints one JSON object and makes no downstream connection: root found;
settings valid; profile mode and Host; environment hint result (`contradiction`, `match` or `UNVERIFIED`, §10.3); whether a
kill-on-close Job can be created and configured (doctor assigns no process to it, so whether `serve` can join it is
reported only through the records below); synth executable present and not a link; rmcp version; supported
revisions; and, separately, the historical observation: the newest record whose profile, Host and mode equal the
requested profile's and whose Host revision is not `none`, reported with its revisions, Job result and time, or
`UNVERIFIED` when there is none. "Newest" is by name, whose time is the first publication of that process's record (§10.11), not its last update; an observation is a negotiated snapshot and can belong to a process still running. doctor reads at most the 100 newest files of `<root>/.local/runs/gateway/` by name, each
at most 16 KiB, not a link or reparse point, parsed against the §10.11 schema; any other file is skipped and only counted
as `invalid_records`, and no text from it is printed. It reads no Host settings file. Detecting a duplicate Host registration of the same server
([§7](#7-m2-design-inputs) item 11) is left to the second M2 change.

### 10.11 Local records and the Host smoke

- With `record: true`, the Gateway keeps one JSON file of at most 16 KiB at
  `<root>/.local/runs/gateway/<UTC time>-<pid>.json`, the time taken once, at the first publication. It publishes a
  version whenever the content changes, starting with the first Host request it answers, and the final version at
  shutdown (§10.6). A Host may terminate the Gateway before or without closing stdin (the reviewed Codex source,
  rust-v0.175.0, does so on Windows); a hard termination leaves the last successfully published version, if any, which
  can omit changes from requests already answered. Each version is written to `<name>.tmp` and renamed over the file;
  every attempt checks the directory chain (created when absent) and the target for links and reparse points; the first
  publication requires the target to be absent, a later one a regular file this writer published. Writes never run on
  the Host request path and never overlap; changes made during a write go into the next version, and a change from any
  producer (a handler, the guard, a late downstream reply, synth negotiation) leads to a later version. Counters contain
  the accounting events observed when the snapshot is taken: they may include requests still in progress and omit later
  changes. Fields, all from closed sets or validated forms: profile name (§10.2 form), mode, Host category
  (`claude-code`, `codex`, `other` or `absent`), client version when it matches `[0-9][0-9A-Za-z.+-]{0,31}` else
  `invalid`, negotiated Host and synth revisions (one of the two or `none`), hint result, Job result, and counters per
  method (`initialize`, `ping`, `tools/list`, `tools/call`, `other`), per §10.8 code, of late replies and of tools left out as
  unexpressible (§10.4). Never arguments, results,
  descriptions, peer messages, environment values or raw client strings. A failed write
  prints one fixed stderr line, at most once per process, keeps the last good version and changes nothing else; later
  versions are still attempted. At shutdown, waiting for a write in progress and writing the final version share the
  single 1 s record budget of §10.6.
- Host smoke observations (negotiated revisions, client names, visible hints, and the Host output-limit behavior seen with the `medium` tool) are recorded in ignored evidence only, from session-scoped Host registrations under `.local/` (for Claude Code, `--settings <file>` carries the hint, since settings `env` overrides the launching shell) that never change global Host settings, using synthetic tools only. Nothing is claimed for unobserved Host and mode combinations. A client name or revision that contradicts §10.3 or §10.9 stops the work for a contract revision.

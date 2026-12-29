# Gateway and Broker design inputs

- This document is design input for the Gateway and Broker (M2 and later), except the [app script engine](#app-script-engine), which binds for the paths it names, and §10 to §13, which are the binding contract of the implemented part of M2 (§10 the first M2 change: synthetic Gateway; §11 the second: the `run_code` relay, which since P3 runs any code that passes its admission checks inside the restricted Worker), of M3 (§12: the one decision function and the ordering of sends, receipts and cancellation) and of the first M4 change (§13: the HTTP peer, proved against a synthetic fake only), each as [D-17](decisions.md#d-17) phase P4 amends it: the downstream is the set of MCP servers the user registered in the settings file (stdio and HTTP, several at once), registration is the grant, and Microsoft Learn is an ordinary registered HTTP server. §10 and §11 settle the §7 inputs listed in its disposition tables. Everything else stays design input and grants no authority to run anything. The owning M2 or M3 change spec restates and approves it (the change spec of that stage restates M4 and M5 inputs). This document alone does not widen implementation, real MCP connections or execution scope.
- Current decisions and contracts take precedence over this document: [D-5](decisions.md#d-5), [D-9](decisions.md#d-9)–[D-13](decisions.md#d-13), [product §3–§6](product.md#3-stages). The internal IPC is at version 3 ([ipc-protocol](ipc-protocol.md)); the Mock Broker inside cli ([run-code §4](run-code.md#4-mock-broker-registration-and-authorization)) stays for `codemode run-code` only, and the relay path uses the Gateway Broker (§11). The Gateway is a separate executable `codemode-gateway.exe` of the library crate `codemode-gateway`, and it communicates with the gate core `codemode.exe` only through a narrow, versioned relay contract ([D-11](decisions.md#d-11)). Within this document §12 binds over §10 and §11 wherever they differ ([§12.1](#121-scope-precedence-and-versions)), and §13 binds over them for a registered HTTP server.

## App script engine

[D-41](decisions.md#d-41). On these paths a script comes from an app's own session instead of the MCP entry `run_code`, which keeps sections 1 to 13. The Gateway never evaluates a script. It gives it to the Worker pool of section 11, with the same Ready observation, check before each Start, limits and cleanup. Which tools of each app a script takes over, and which the model still calls itself, is in [host-tools](host-tools.md).

- **Authority.** The tool list that the app sends with a script is the grant, and the app decides each call again with its own approvals, rules, sandbox and hooks. The Worker is announced the one pair `app/call`, and a call names a tool by its number in that list. Any other number or form is refused in the Gateway. Tools whose names a script cannot tell apart get a number each, and none keeps the shared name. No name, description, input or output grants anything. When the user trusts a project in the app, servers of that project can be in the list. The rule that only user settings register servers ([§2](#2-server-registration-and-authorization)) stays for `run_code`.
- **Sessions.** A script belongs to one open session and runs once. Each session has its own Workers and stored values. At most 32 sessions of one process have Workers at the same time; a further one gets `Busy` and nothing starts. A session whose connection ends is ended with its scripts and is never moved to another connection.
- **Calls.** Each call is passed on once. None is passed on after a cancel, a closed session or a lost Worker, and one that still waits to be sent then is left out. A call that was already passed on may still finish. Its answer is dropped and it is never sent again.
- **Script surface.** `tools.NAME(input)` for each tool of the list, `ALL_TOOLS`, `text`, `image`, `audio`, `generatedImage`, `notify`, `yield_control`, `store`, `load`, `setTimeout`, `clearTimeout` and `exit`. `store` takes JSON only, up to 512 KiB for one session, in memory. There is no `console`, module, file, network or process access. The globals are built inside the Worker from `src/exec/prelude.js`.
- **Limits.** Those of [ipc-protocol §3](ipc-protocol.md#3-p0-limits). Six app calls of a script run at once, because two of its eight places serve its output and its end. A script runs for at most 3600 s. Images and sounds stay outside the Worker, at most 64 MiB for one session, and a script holds a short name for them. At most 128 MiB for one session and 512 MiB in all may wait for an app to read it. Calls and events over that end the session. Output over that is replaced by a note.

### Codex server

A plain `codex` joins an App Server that listens on its default socket. The commands below keep one there that sends its scripts to this Gateway.

- `codex serve` holds `<state root>\codex\running` without sharing, so one runs for each user. It puts itself in the kill-on-close Job of §10.6 before it starts any child. It ends without starting anything when `codex.exe` is not the first `codex` on `PATH`, when its version is older than 0.180.0 or when another server answers on the default socket.
- **Check of a Codex version.** Before the first start with a version of Codex or of local-codemode it renews both model lists and runs one fixed script through that Codex: `codex app-server --listen stdio://` with the same script host option, a new empty `CODEX_HOME` at `<state root>\codex\check`, plugins, analytics and telemetry off, a stand-in for the model on loopback and every proxy set to a closed loopback port. It passes only when a script in a Worker of this process called a tool that this process gave the app, got the answer, and the answer came back to the stand-in, and when `codex` still has that version. Otherwise, and after 20 s, nothing is started, and `codex start` says why. A pass is kept in `<state root>\codex\checked` with both versions, and the file goes before the lists change. No sign-in, model or setting of the user is used. Settings of the whole PC still apply, so a stdio MCP server that they register may be started once. Variables that begin with `CODEX_` or `OPENAI_` do not reach the check. The check shows the path of a script and of one call, not approvals or cancelling.
- It opens a port on 127.0.0.1 with `SO_EXCLUSIVEADDRUSE`, so no other process can share it. Then it starts `codex app-server --listen unix://` with that address as `--code-mode-host`, code mode on for every model and the rest of the user's Codex settings unchanged.
- It reads a connection only when Windows names the App Server child as the owner of the other end and that child still runs. Every other connection is closed unread. A connection that the App Server itself shares with another process cannot be told apart.
- It speaks `codex.code_mode.v1.CodeModeHost` over HTTP/2 without TLS. One message is at most 64 MiB. One App Server has at most 16 connections and 256 sessions, and a session that is asked for more than 16,384 scripts ends instead. The IDs of its scripts are remembered so that none runs twice. A message the App Server does not take within 60 s ends its session. Output that did not arrive, or that the app gave up within 10 s after it was sent, goes to its next look at that script. While an answer is on its way, another look at the same script is refused. Unknown methods, filtered subscriptions and tool lists kept between scripts are refused.
- When the child ends, the port, every session and the process end. Nothing is started again before the next sign-in or `codex start`.
- `codex setup` shows each file, the sign-in entry, the two settings lines and the lines they replace, and changes nothing. `codex setup --add` shows the same, writes two model lists below `<state root>\codex`, a folder that holds only files of setup, and one entry in the user's Startup folder, ends a server that runs before the lists change, and runs `codex start`. It adds nothing while `config.toml` cannot be read. Neither writes a Codex setting. Of `config.toml` only the two settings are shown, by line. Both refuse from an executable that is not installed and when the Startup folder has a file of that name that setup did not write or that was changed. The lists come from `codex debug models --bundled`, and the first start after a Codex update renews them, so a new model appears then.
- `codex start` starts `codex serve` without a window and waits until the default socket answers, at most 120 s. It waits as long for one that is still coming up.
- `codex remove` asks the server to end through the file `stop`, waits for it and deletes the entry and the files. It ends no process itself. While it or setup changes files it holds `running`, so no server starts. It keeps a file in the Startup folder that setup did not write or that was changed. It keeps the user's model list, and says so, while `config.toml` still names it or cannot be read, because Codex does not open with a list that is missing.

### Claude Code tool

The plugin registers one tool, `mcp__local-codemode__run_script`, unless the app's own Code Mode is on. Its body starts `codemode-gateway claude` of the installed version as a private child and makes each call with `$.agent.call` for the agent that called the tool, so the app's rules, hooks and prompts apply. It never uses `$.tool.call`, which skips approval.

- `claude` reads and writes lines of JSON on stdin and stdout. A line to it is at most 4 MiB. A line from it can be longer, because it carries the images of a script. It ends when its output cannot be written. A line starts a script, answers a call, asks for the output so far or stops a script. The other way come calls, dropped calls, notes, output and the end of a script, which says so with `begun: false` when the script did not start. It ends at the end of its input or at a line of another form. At most 256 scripts wait or run at once. An answer over 4 MiB fails its own call with a note that the call finished.
- `REPL`, `Workflow` and the tools of this plugin are left out of a script's list, so no script starts another.
- After a stop or a lost process the model gets the names of the calls that were given to the app and whose effect is not known.
- **Going on alone** ([D-46](decisions.md#d-46)). In the main conversation of an interactive session a script that runs longer than `seconds` (10 if left out, at most 3600) answers with its number, its output so far and that it still runs. The plugin then reads for it outside any hook. The same tool takes `wait` with a number or `next` (240 s if left out) and `stop` with a number. One answer holds the output of one script and names the others. The app takes at most 15 images in an answer, and little text beside them, so the rest comes with the next `wait` for that number, and the answer says so. A result that was shown can be read again by its number. A subagent, a `-p` run and every other session that the app does not call interactive get each answer at the end of the script, and `wait` and `stop` are refused there.
- **Checks of these answers.** For `wait` and `stop` the plugin's `tool.call` hook, ahead of the app's checks, finds the script and puts its text into the call. The body behind the checks shows output or stops a script only when text and number belong together, so a hook of the app that decides by the text has it with every answer. A `wait` or `stop` whose number or text a hook took out or changed on the way starts, shows and stops nothing. A new script runs as the hooks left its text, as before.
- **Turns.** A call of such a conversation's script is given to the app only while a turn of that conversation runs. Until then it is held. When the user presses Stop, and when the session ends, every script of that conversation is stopped, those of earlier turns included, and no further call leaves. A stopped script has ended when the child process says so, and its answer has the output that was left. Until then it counts as one that runs, and an answer about it says that it was told to stop. A stop that the app cannot send is sent again each second for ten minutes, and with each further stop.
- **Notice.** When scripts have ended that nobody waits for and no turn runs, the plugin asks the app to begin a turn with one line for all of them, with their numbers and no output. When the app does not take it, the numbers are in the line after the next turn or end. The status line has the number of scripts that go on alone.
- **Bounds.** At most 256 scripts of a session run or have a result that was not shown. A further one is refused before it starts. What is kept, with the text of every script that runs, is at most 128 MiB at two bytes a character. Results that were shown go first, the oldest before the others. The output of one that was not shown is then replaced by a note. When the text of a new script still has no room, the script is refused before it starts. An answer counts as shown when it comes back to the plugin's `tool.call` hook with all its text. Output that a hook took out comes again with the next answer about that script. `next` gives each result once, whatever became of it. One that a hook changed is kept until the results that were shown have made room, and one that was hidden with its number also counts among the 256.
- **Numbers.** A number begins with a random part made when the app loads the plugin, so none is used twice. After another load, or in a resumed session, an old number answers that the script was lost and that the effect of its last calls is not known. No script runs twice.
- **Shown alone** ([D-47](decisions.md#d-47)). The plugin's `tool.offer` hook hides from the model of an interactive main conversation the tools that were seen to do the same from a script: the engine's `Bash`, `PowerShell`, `Read`, `Write`, `Edit`, `Glob` and `Grep`, and the tools of `mcp:` servers but those for a browser or the desktop. Any other tool, one of another plugin or one not known here included, stays shown. This changes the model's list alone. The tools stay in the session for scripts and subagents, and the app checks each call.
  - Hidden only while a fixed script without a call ends well within eight seconds before the first answer, `run_script` is offered, and the mode is not `plan`, in which the app asks before each `run_script` whatever the rules say.
  - They come back when that script fails after a script ended with an error or the child process ended, when two scripts asked for one after the other are refused before they start, and when `run_script` leaves the list. That is kept with the conversation (`$.state`, `lasts: 'transcript'`), so it holds after a reload and a resume. The answer and the status line say it. Where the user's No ends the turn, the app drops what is added to the answer, so it is said beside the next prompt, and once more after a reload or a resume. Nothing is called again.
  - A clear, a resume or a rewind inside the process raises `session.load` and no `session.start`. All this is settled anew there.
  - The app leaves hidden tools out of the names it gives the model. So a `prompt.submit` hook puts the names of the hidden tools of `mcp:` servers beside the next prompt: each once, those of a server that connects later with the prompt after that, and all again after a compaction or a change of the conversation.
  - A change back to the tools, and each change of plan mode, asks the app to send the new list with the next request, which drops the prompt cache once.

## 1. Execution modes

- The Gateway is a local MCP server that many projects and MCP servers reuse, and it does not require individual projects or downstream MCP servers to be modified or to implement Code Mode ([R-01](product.md#r-01)). The Host connection is stdio, and no resident service or web admin server is built. This section is about the MCP path. The [app script engine](#app-script-engine) has the one resident program and the one listener, and in a session that uses it that engine is the code-execution owner.
- Each session has exactly one code-execution owner. On the MCP path exactly one of Host built-in Code Mode (Claude Code, Codex) and this product's `run_code` must be active ([D-5](decisions.md#d-5), [R-16](product.md#r-16)).

| Mode | Public tools | Generated-code execution | Security claim | Deployment condition |
|---|---|---|---|---|
| G (default) | Exactly one: `run_code(code, timeout_seconds)` | A fresh JavaScript runtime in a Native Worker of this session ([ipc-protocol §1](ipc-protocol.md#1-run-state), [native-gate](native-gate.md)) runs any code that passes the admission checks of [§11.1](#111-execution-scope-and-fixtures) (frame, `announced` pairs, size caps); no grant is needed | Worker isolation by the Native requirements N-01–N-09 ([native-gate §8](native-gate.md#8-acceptance-tests-and-residual-risks)), credited at run time from the release conformance run ([native-gate §4](native-gate.md#4-capability-acceptance)); Broker authorization only after [N-10](#n-10) PASS | Host built-in Code Mode OFF. The same downstream server is not registered directly with the Host |
| H (optional, user setting) | Each downstream tool the Broker authorized, as its own MCP tool. No `run_code`. `search_tools` and `get_tool_definition` are not exposed until the M2 spec is revised and audited (§7 10) | The product runs nothing. No Worker. Results flow into Host code | No code-isolation claim. Only Broker authorization, credential custody and per-request budgets ([N-10](#n-10)) | Assumes Host built-in Code Mode ON. If it is off, the Host calls Broker-direct tools directly; this is allowed and authorized but is excluded from H measurements and claims. The same downstream server is not registered directly with the Host |
| X (on hold) | Mixing G and Host Code Mode through Codex `direct_only_tool_namespaces` | — | — | On hold until that Codex feature is stable; reviewed again after it is stable |

- A session must not expose the G and H tool sets together. The mode does not change during a session, and no tools change notification (listChanged) is sent because of the mode; an H session sends one only when its published tool set changes ([§10.4](#104-tools-per-mode)).
- No mode has a path that bypasses the Broker. H's Broker-direct tools use the same Broker decision function (§2) and per-request admission and budgets (§3) as G. No passthrough that bypasses the Broker is built, and any path added later also goes through the common Broker.
- The product cannot enforce the deployment conditions. doctor warns within what it can verify and reports items it could not verify as `UNVERIFIED`. If the same server is registered directly with the Host, calls on that path have no Broker guarantee.
- In G, if Host built-in Code Mode is on, Host code calls `run_code`, which is nesting. The Worker guarantees do not weaken, but it violates the deployment conditions, and its results are not used for G measurements or claims.
- Codex (codex-cli 0.180.0) turns its code mode on by default: its model catalog gives its models `tool_mode`
  `code_mode_only`, which wins over the feature flags `code_mode`, `code_mode_only` and `code_mode_host`. So `run_code`
  in a default Codex session is nested in `exec`, and the JavaScript around it runs in Codex's code-mode host process
  (`codex-code-mode-host`), outside the Worker. A catalog file set with `model_catalog_json` whose models all have
  `tool_mode` `direct` turns it off; that file is static and Codex does not document `tool_mode`. The README tells users
  this and the steps; the product changes no Host setting.
- H creates no Worker, so Worker isolation ([native-gate](native-gate.md)) does not apply.

**Mode selection.**

- The mode is a single value in a trusted user-level setting (`mode` or the `hosts` entry of the Host in settings version 3, [§10.2](#102-settings-profiles-and-registration); the Host is the `--host` value or, without it, the one the first client identity selects, [§10.3](#103-start-mode-hints-and-host-identity)), and the default is G. Project files, `.mcp.json` launch arguments, environment variables, tool output and the Worker cannot set or change the mode. Launch arguments and environment variables are used only as hints checked against the setting.
- The settings fields, location and schema, and the handling when several Hosts share one Gateway, are in §10.2 and §12.2 (§7 12).
- Environment-variable hints are checked once at process start. No client name is expected, checked or refused; the record counts its category ([§10.3](#103-start-mode-hints-and-host-identity)). The MCP generation follows [product §4](product.md#4-mcp-version-principles) and §9.

| Hint check result | Handling |
|---|---|
| Definite contradiction: G but `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` is inherited | One fixed warning line on stderr at start that names the causing variable and the fix (remove that variable from the shell environment or the user settings, or set the mode to H); the start proceeds. This rule accepts the known false positives below (owner decision) |
| No hint | doctor reports `UNVERIFIED` and the Gateway proceeds |
| Hints match | Proceed. A match grants no permission and does not prove that the deployment conditions are met |

| Host | Visible hints | Known false positives and false negatives |
|---|---|---|
| Claude Code | It passes the user's shell environment to stdio MCP servers by default, so `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` and `CLAUDECODE` can be visible. clientInfo is a value the Host reports about itself | False positives (Host Code Mode is off even though the value is `1`): managed settings `0` together with shell `1`; user settings `env` `1` with the shell at `0` (observed in the M2 synthetic smoke, with project local settings also at `0`: the Gateway sees `1` and reports a contradiction while Host Code Mode is off); a `REPL` deny rule, `--disallowedTools REPL`, `--restricted`; an unsupported model or surface (VS Code panel, Desktop app, non-interactive run). False negatives: `CLAUDE_CODE_MCP_ALLOWLIST_ENV=1` filters that variable out. Observed in the M2 synthetic smoke: a settings `env` value (user settings or a `--settings` file) replaces the value inherited from the launching shell for stdio MCP children, so it is not a false negative; a project `.claude/settings.local.json` value for `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` did not reach the Gateway |
| Codex | Based on analysis of the public source rust-v0.174.0: it clears the stdio server environment, then adds only the `DEFAULT_ENV_VARS` allowlist, the variables named in `mcp_servers.<id>.env_vars`, the values of `mcp_servers.<id>.env` and CA-related variables, and removes non-inheritable variables, so there is no mode hint. clientInfo reports `codex-mcp-client` | No environment-variable hint. The actual behavior is observed in §9. On Windows the reviewed source (rust-v0.175.0) terminates the stdio server's Job (or process) before closing stdin, so only record versions published during the session survive ([§10.11](#1011-local-records-and-the-host-smoke)) |

## 2. Server registration and authorization

- **Registration:** Servers are registered only in the trusted user settings file ([§10.2](#102-settings-profiles-and-registration)), globally or per repository path: a server ID, a stdio launch (command, arguments, environment) or an HTTP endpoint (URL, headers), and an optional `allow` list of tool names. The repository, the Worker and MCP responses cannot register or override a server or add permissions ([R-08](product.md#r-08)). The Gateway reads no repository file to choose or register a server, and does not follow endpoints or commands in tool results. Registration is the grant ([D-17](decisions.md#d-17) decision 7): an omitted `allow` permits every tool the server lists, and `[]` permits none. Starting a registered stdio server is itself an execution with user privileges: it is trusted user code outside the sandbox ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)).
- **Credentials:** Only the Gateway owns them ([D-11](decisions.md#d-11)); they are not put into the Worker, code, dynamic definitions or logs. A registered environment or header value, literal or resolved from an environment reference, is written only into its child's environment block or its request's head (§10.2).
- **Decision:** One decision function applies to search, definition lookup, direct tool paths (including H Broker-direct), the Worker and resource/prompt routing. It reads the registration and the mode only, never arguments ([§12.5](#125-the-decision)), and every request stays inside its budget (§3). Worker requests are judged only when received on the real dedicated IPC bound to the run. Tools that a request can discover must also be within the registered scope.
  - MCP annotations/descriptions, approval marks from the Worker and Host name strings grant no permission. That the Host approved a script or `run_code`, or that a Host permission rule (per tool name) allowed it, also does not replace or widen the Broker decision on each call (the same principle as "Approving the script does not grant blanket approval for every tool call" in MCP client best-practices (2026-07-28)). Schema checks do not replace meaning checks.
  - Even when the core refuses a ToolCall outside the allowed call set the Gateway announced, that set is for comparison only and is not a basis for permission ([D-11](decisions.md#d-11)).
- **Registered servers:** The user chooses each server and its `allow`; the product registers none by default. At most 64 servers are in effect at once ([§10.2](#102-settings-profiles-and-registration)). An omitted `allow` lets `run_code` scripts and H call every tool the server lists, including tools that write or run commands, so the README recommends an explicit `allow` for such servers.
  - Read-only annotations and tool names are not trusted as guarantees, and the decision never reads them.
  - A path tool's final target, links, case/aliases and change races are the server's own semantics; the Gateway claims no such boundary for a registered server.
  - Worker isolation is not claimed to protect the downstream server's own code and side effects.
  - Development work contacts real servers only for owner-approved servers and queries ([AGENTS.md](../../AGENTS.md)); the product itself uses the servers and tools the user registered ([D-17](decisions.md#d-17) P4).
- **Server isolation:** Each registered server has its own link (connection, guard state, latch, credentials and generation, §10.6), and results or server change notifications do not widen the registration. A tools/list change ends only the request whose listing it interrupts, drops that server's catalog entry ([§12.7](#127-catalog-projection-and-metadata)) and adds no grant ([§10.7](#107-io-guard-admission-and-budgets)). Calls to a registered endpoint do not mix in product diagnostics or other servers' data or credentials ([R-13](product.md#r-13)).

## 3. Budgets

- **admission:** Requests of the Host process are admitted by class. Each class has its own active places, and one waiting queue of 32 holds all of them ([§10.7](#107-io-guard-admission-and-budgets)).

  | Class | Requests | Active at once | Waits for a place at most |
  |---|---|---|---|
  | Run | `run_code` | scripts per Worker × Workers per session ([ipc-protocol §3](ipc-protocol.md#3-p0-limits)) | 60 s from acceptance |
  | Direct | H Broker-direct calls, the session's first H tools/list | 4 | 5 s |
  | Read | a later tools/list (it reads memory only) | 1 | 5 s |

  One Broker-direct call is one request. Catalog collection steps ([§12.7](#127-catalog-projection-and-metadata)) are an internal requester of this same admission, not a nested one: a step takes one direct place only while no direct request waits, ignores runs and holds it for at most 3 s.
- **Request-owned budget:** Each request has input 1 MiB, output 1 MiB, cumulative bridge receive 1 MiB and its own count of downstream requests: 160 for a `run_code` run, 32 for any other request. The downstream send and receive budgets are totals over every server the request reaches ([§10.7](#107-io-guard-admission-and-budgets)). Worker/bridge bytes and call counts keep accumulating in this budget, and intermediate stage transitions do not reset the counters. Each request also has its own deadline and trip.
- **deadline:** H Broker-direct calls get 40 s from processing start (the session's first H tools/list collects the catalog inside the 40 s, for at most 30 s, [§10.4](#104-tools-per-mode)). A `run_code` run has no single fixed deadline: its wait for a Worker, the Worker's answer to it and its run time of `timeout_seconds` are bounded one by one ([§11.8](#118-budgets-and-the-deadline-composition)). The Host-visible worst case, counted from the first byte of the request line, is 52 s for a direct call and `timeout_seconds` + 87 s for `run_code`, at most 3687 s; the plugin entry sets the Host's tool timeout above it.
- **Charging:** The downstream request of a definition lookup and later authorized resource/prompt calls are charged once per downstream send; the pages of the collection steps of the session's first H tools/list are charged per step (8 sends and 1 MiB received each) under that list's request scope, outside the request's totals ([§10.4](#104-tools-per-mode)); a search and later H lists read the catalog and send nothing, and the sends of background collection steps are charged to no Host request ([§12.7](#127-catalog-projection-and-metadata)). Local operations with no real send need not charge the remote call count, but they use the request/queue/deadline/input-output budgets. Refused requests also bear admission/input-check costs and limits, and the remote call count is charged when the send starts. On excess, the request does not succeed truncated but ends with an explicit error. Decoders/HTTP bodies also do not allocate the whole body without limit before the cumulative check.
- **Cache:** There is no cross-request cache of run results, definitions or Host input ([product §5](product.md#5-deferred-items-and-release-conditions)). Metadata that a request fetches itself (a definition lookup) is held only within that request's receive/output budget and is discarded when the request ends. The one cross-request store is the in-memory tool catalog of server-provided tool metadata that backs discovery ([§12.7](#127-catalog-projection-and-metadata)): it has total byte and tool limits, eviction, expiry and invalidation, is never written to disk and grants nothing. Host/model caches in performance comparisons continue to be measured separately from the product cache.
- **Notifications:** Asynchronous change/progress notifications use the receive budget of every request with an operation open on that link ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)). Notifications and control messages outside a request are limited per MCP connection to 32 messages and 1 MiB per fixed 5 s window, plus a queue of 32; on excess or a parse violation that connection is closed for the process (a violation never restarts a link, [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)). When a tools change invalidates the current metadata, that request ends with an explicit error, that server's catalog entry drops to `pending` ([§12.7](#127-catalog-projection-and-metadata)) and no synchronous endless re-discovery is done.
- **Connections:** At most 32 allowed server connections per session; the registry allows at most 64 effective servers, one link each, and at most 8 links are live at once, stdio and HTTP together ([§10.2](#102-settings-profiles-and-registration), [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)). A link starts on need (a call, a definition lookup or a catalog collection step), charged to no request, and starts again after a normal stop or, for a later request, after an exit, a start timeout or a failed start; 3 failed starts or unrequested exits since the link's last normal stop close it for the process (§10.6). No separate, unaccounted discovery path exists outside the given connections/requests: collection steps carry their own budget ([§12.7](#127-catalog-projection-and-metadata)). A server connection is the MCP binding; for a remote server ([§13](#13-m4-first-change-microsoft-learn-read-only-connection)) the HTTP connections are one per send, one per open request at a time ([§13.4](#134-transport-a-gateway-owned-peer-behind-the-guard)), are not server connections and are bounded by each request's send budget.
- **Meaning:** This does not cap the lifetime total of repeated requests. Finite active/waiting/unit request and notification limits and the bounded catalog without cross-request caches of run results control memory and work. All related limits are part of P0 ([ipc-protocol §3](ipc-protocol.md#3-p0-limits)), and the core sets the isolation policy, P0 limits and per-run call budgets independently of Gateway input ([D-11](decisions.md#d-11)).

**Gateway memory (computed, not measured).** At most 516 downstream calls can be open at once: 64 runs × 8 calls and the
4 direct places, one of which a collection step may hold. With every one an HTTP POST holding a response at its raw cap (about 1.08 MiB,
[§13.4](#134-transport-a-gateway-owned-peer-behind-the-guard)) the buffers are about 556 MiB, and the receive budgets of
64 runs add 64 MiB: about 620 MiB for the Gateway. No separate cap enforces this sum. The memory of the Workers is bounded
by [ipc-protocol §3](ipc-protocol.md#3-p0-limits).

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
| M2 Synthetic Gateway | Progressive search, definition and code execution (any code in the restricted Worker, [§11](#11-m2-second-change-run_code-relay-contract)) in the stdio Gateway, in-code discovery and TS declarations, a fixed synthetic MCP server and mock bridge, H Broker-direct (mock) with mode selection and hint checks, the §3 discovery/notification/queue limits, no cache (the catalog of [§12.7](#127-catalog-projection-and-metadata) came with server-scale), full result preservation, contract tests for both generations, a Host smoke that uses only synthetic tools (§9) | No real servers or authentication. Local mocks are not evidence of real MCP or authorization |
| M3 Authorization | The intersection on every path (including H Broker-direct) from server registration/start/authentication on, argument/target semantics, forgery, privilege escalation, links/races, target/audience isolation, cancellation, unknown state, no automatic retry. Passes [N-10](#n-10) with synthetic mocks without real accounts | Real MCP stays blocked |
| M4 Real lookup | One approved read-only server ([product §3](product.md#3-stages)). Downstream stdio/Streamable HTTP negotiation, pages, change notifications, text/image/audio/resource/structured, progress/cancellation, errors, authentication/sessions, [N-11](#n-11) and common authorization and budgets | resources/prompts explicitly unsupported: not advertised, and a standard error on request |
| M5 Windows verified build | Real paths of both Hosts (per G/H mode), distributables, support table, no transmission, regression, [N-12](#n-12) | No support declaration for unverified OS/CPU/Host combinations |

- The M2 change fixes the real MCP tool names and input/output schemas. Full schemas are not injected into context every time; definitions are returned only when needed. Real server commands not chosen yet are not specified as if they were executable.
- **Compatibility tests (M4–M5):** initialization/version negotiation and capabilities, pagination, tools change notifications, distinguishing JSON-RPC errors from tool isError, text/image/audio/structured results, progress and cancellation, authentication/session isolation, transport termination. The supported generations are [product §4](product.md#4-mcp-version-principles) and [D-10](decisions.md#d-10), fixed by per-generation evidence of what real Hosts/SDKs negotiated (§9). A supported-version mismatch is not ignored. Streamable HTTP origin/authentication/session handling and local stdio lifecycle are checked separately.
- **Preservation:** An explicit intermediate representation keeps the type, order and metadata of every content block. Binary data that passes through the Worker is handled as base64 plus type information counted in the budget, and is restored to a supported type in the final MCP response. URLs are not fetched automatically, and image/audio is not silently dropped as text. If a version, type or size cannot be handled, it is refused before dispatch or marked as an explicit error after the response is received, and the remote-effect state is preserved (not flattened into success text). The same limits apply to conversion between Runtimes and to held definitions. The result layers (per-revision MCP adapter, Gateway control result, Worker data contract) are in [D-11](decisions.md#d-11), and the result format of the current IPC is in [ipc-protocol §4](ipc-protocol.md#4-message-bodies-and-correlation).
- **JS:** The choice to implement the product in Rust does not guarantee that third-party SDKs/interpreters are implemented internally in Rust. Trusted Rust Native bindings are distinct from the FFI ban for generated JS. Hiding Runtime APIs alone does not replace Native blocking tests. The engine-selection criteria are in [workspace §2](workspace.md#2-cargo-and-package-boundaries).

## 6. Claim rules and measurement

- **Comparison conditions:** O (Host Code Mode OFF, direct MCP without the Gateway), Native (Host built-in Code Mode calls MCP directly), G (Host Code Mode OFF), H (Host Code Mode ON, Broker-direct). The comparison timing, the non-inferiority margin, the superiority rule, the repetition count or its rule and the location of measurements are in [product §6](product.md#6-value-measurement) and the approved spec of the measuring change.
- The Host version, model, effort level, mode settings, task set and repetition count or its rule of Claude Code and Codex are fixed and recorded, and the results apply only to that version, model and effort level.
- The baselines are direct MCP, the dynamic discovery of both Hosts, and Host built-in Code Mode at a fixed version. For both Hosts, report total tokens (including definitions, retries and one-shot reinjection), code generation/search overhead, cache and result costs, task success, latency, CPU time and memory of the session's process tree, and concurrency. Native costs are reported apart where the Host's records separate them. In Claude Code, Native's JavaScript runs in the Host's session, and its documentation names no separate process; unless the run records show one, its CPU time and memory are reported only together with the Host's own. In Codex it runs in the Host's own code-mode host process, whose CPU time and memory are reported as their own group. Each Host's results stand alone, with their own runs, verdicts and error statement; no claim compares or pools the Hosts. Targets are not met by lowering accuracy or blocking. A follow-up change fixes quantitative targets and finite load profiles, and concurrency profiles follow the hold in [product §5](product.md#5-deferred-items-and-release-conditions) (concurrency 16 is not enabled without a separate test profile).
- **Claims per axis.** Each claim names its comparison, its task where the axis is per task, its interval and its test conditions; nothing is averaged over tasks or axes, and a result where G is worse is published like one where it is better.
  - Task success and total tokens, on MCP composition tasks at a fixed Host version and model: G is non-inferior to O or to Host built-in Code Mode only within a margin approved before measurement. G is better on one of these axes only where its non-inferiority is supported and its superiority is then supported by a rule, a level and a multiplicity correction approved before measurement.
  - Latency (the added latency per run without a model, p50/p95 including Worker startup; the wall time per task with a model), CPU time and memory: published as measured, with failures of the run limit reported separately. A verdict on these axes needs its own rule approved before measurement.
  - A claim that G is better than Host built-in Code Mode also needs the mixed-session loss, what Host built-in tool work loses when Host Code Mode is turned off for G, measured and published. Where it is not measured, a supported superiority against Host built-in Code Mode is published only as the measured result on its task and axis, beside the O against Native ratios of the same runs (Host Code Mode's own effect on those MCP tasks) and the statement that the mixed-session loss was not measured; it is not stated as G being better than Host Code Mode.
  - Security and isolation: only items proven by the conformance run (N-01–N-09) and [N-10](#n-10) PASS on the measured release bytes, with the limits their ledger records. Host Code Mode's isolation is described only by quoting its current public documentation with the date it was read. For surfaces that cannot use Host Code Mode, only combinations that actually passed go into the support table.
- Not claimed: that G replaces Host Code Mode; that G is better, faster, lighter or safer in general or overall; a score or average over axes or tasks; a verdict on an axis without a rule approved before measurement; guaranteed token savings (no savings rate is promised in advance); results for other Hosts, Host versions, models, effort levels, releases, scales, real servers or mixed sessions; OS isolation where the run-time capability check has not passed; ZDR/HIPAA compliance.
- **Measurement procedure:** the fixed tasks, the per-arm Host configuration and the parser are in `bench/perf-effect/` (`tasks.json`, `run.ps1`, `parse.ps1`). Each arm runs in a disposable install root with copies of the published executables, the Host allows only the arm's tools and explicitly denies every other one, and a run with a call or attempt outside the arm's set is a failure that stops its batch. CPU time comes from Windows Job accounting over the run's whole process tree, the harness's own CPU time left out; memory from the Job's peak commit and from per-process peaks and per-group samples of the same tree.
- The Windows comparison with Cloudflare Code Mode, cmcp and Skarn is unfinished separate work and is not treated as done. The change for that work sets its scope and timing, and there is no scope for running those projects' untrusted code on this PC.

## 7. M2 design inputs

These are the M2 design inputs of user decision round 14. This list does not authorize implementation or contract changes; at M2 start it moves into the M2 change spec and gets an independent audit. The first M2 change settled the items as the first disposition table after the list says, and the second M2 change settled the items assigned to it as the second table says (item 11 stays deferred to M4). Of the same decision, the One-shot Worker was replaced by a Worker that serves one session ([D-21](decisions.md#d-21)); the absence of cross-request state visible to generated code remains, each script getting a fresh runtime, with one exception: the catalog of server-provided tool metadata that backs discovery ([§12.7](#127-catalog-projection-and-metadata), [product R-07](product.md#r-07)). [product §2 and §5](product.md#5-deferred-items-and-release-conditions) owns the conditions for reopening the rest.

1. Error semantics for Host callers: returning a failed run as `isError=true` and putting the Host-only ExecutionResult in `structuredContent`. Semantics and diagnostics for the misconfiguration where Host Code Mode is on in G (nesting where Host code calls `run_code`).
2. JS error model: `tools.call` throws failures as typed exceptions (status, code, detail). outcome_unknown is a separate type and is not retried automatically. Limit-exceeded errors carry the observed size and the kind of limit.
3. TS declarations: generated from JSON Schema. Downstream descriptions are treated as untrusted text, length-limited and escaped, and grant no permission.
4. In-code discovery (search/describe): a bridge path that uses the same Broker decision (§2) and the §3 budgets.
5. A cap on the number of bridge calls in progress at the same time within one run (synchronous `tools.call` was replaced by Promises, [D-21](decisions.md#d-21)).
6. Source separation: distinguish Gateway state from downstream content (for example, Gateway state goes only in `structuredContent` fields).
7. A run's time ([§11.8](#118-budgets-and-the-deadline-composition)) includes all MCP waits. It is to be measured again with real MCP in M4.
8. (Superseded) MCP protocol version: superseded by [product §4](product.md#4-mcp-version-principles) and [D-10](decisions.md#d-10) (latest revision first with compatibility for earlier generations, conservative cache hints, the Host generation judged only by observation). Observation of the negotiated generation is §9.
9. Host MCP output limit: Claude Code's `MAX_MCP_OUTPUT_TOKENS` defaults to 25,000 tokens, and text over 50,000 characters is saved to a file. Decide its relation to the product's 1 MiB output.
10. Per-tool exposure in H: the naming rule, list size, whether `search_tools` and `get_tool_definition` are exposed alongside (not exposed until decided), and the relation to Host permission rules (per tool name). The budget gaps are also decided:
    - Do admission and budgets apply to tools/list generation that the Host starts?
    - The cost of fetching definitions again on each call without a cache, and whether it fits within the request's budget of downstream requests.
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
| 10 H exposure | [§10.4](#104-tools-per-mode) and [§10.7](#107-io-guard-admission-and-budgets): naming, no discovery tools in H, list under admission, no definition refetch, no listChanged (H sends it since server-scale, §10.4) |
| 11 doctor | [§10.10](#1010-doctor); duplicate registration detection in the second M2 change |
| 12 Mode profile | [§10.2](#102-settings-profiles-and-registration) and [§10.3](#103-start-mode-hints-and-host-identity) |

**Disposition in the second M2 change** ([D-14](decisions.md#d-14)).

| Item | Disposition |
|---|---|
| 1 Host error semantics | [§11.9](#119-the-run_code-host-result) (ExecutionResult in `structuredContent`, `isError` on failure); nesting diagnosis [§11.11](#1111-records-doctor-and-the-nesting-diagnosis) |
| 2 JS error model | [§11.5](#115-worker-js-surface-and-result-conversion) |
| 3 TS declarations | [§11.7](#117-ts-declarations) |
| 4 In-code discovery | [§11.5](#115-worker-js-surface-and-result-conversion) and [§11.6](#116-reserved-discovery-id-routing-authorization-and-accounting) |
| 5 Concurrent bridge calls | Several open at once within the limits of [ipc-protocol §3](ipc-protocol.md#3-p0-limits) ([§11.6](#116-reserved-discovery-id-routing-authorization-and-accounting)) |
| 11 Duplicate registration detection | Deferred to M4 and explicitly unresolved; synthetic smoke is no evidence of safety against it |

## 8. Authorization and verified-build gates and Host support table

- N-10 is the authorization and real-MCP transition gate (the condition for completing M3 and entering M4), and N-11 and N-12 are verified-build (M5) gates. The Native gates N-01–N-09 are in [native-gate §8](native-gate.md#8-acceptance-tests-and-residual-risks).
- If even one mandatory sub-test in an area is missing, that area does not pass. The path→input→effect→verdict→evidence below is the design basis for the commands and fixtures of the owning change, not a run result. Verdict states and evidence rules follow [native-gate §1](native-gate.md#1-structure-requirements-and-verdicts), and an unattempted path, an absent target or an observation failure is not PASS.

| Test | Path and input → effect/verdict | Required evidence |
|---|---|---|
| <a id="n-10"></a>N-10 Authorization | Registration/start/authentication/discovery/tools (including H Broker-direct)/cancellation and the origin of the mode setting → permission intersection, blocking of forgery and out-of-scope requests, preservation of unknown state, no union of G/H tools, start refused on a definite contradiction, proceeding as UNVERIFIED when there is no hint, mode fixed during a session (no listChanged for the mode) | synthetic Mock responses/authentication/path races, call counts per path, 0 duplicate side effects, tools/list per mode; the synthetic rows, commands and limits are in [conformance §8](conformance.md#8-n-10-synthetic-authorization-matrix) |
| <a id="n-11"></a>N-11 MCP preservation | Each transport/negotiation/block/error/progress/cancellation/change notification → exact conversion or explicit non-support | Comparison of frames and redacted results on both sides, conformance of the two real Hosts |
| <a id="n-12"></a>N-12 Distribution/measurement | The same candidate ([D-6](decisions.md#d-6)) in a clean environment on the development PC, non-elevated (p5-distribution P5-9; a separate standard account is not used), both Hosts, repetition/load, comparison with plain MCP and Host built-in Code Mode (per G/H mode) → support table/cost/accuracy | lock/commit/features/build/binary hashes, real installation requirements, fixed Host version/model, pre-approved margin, total tokens/cache, latency/memory |

**Host support table.** The common fields of a support table row (release, build, CPU, Host version/mode, edition (attribute), artifact hash) and the support verdict are defined by [native-gate §2](native-gate.md#2-support-and-refusal). The Host-side rules are as follows.

| Item | Rule |
|---|---|
| Host mode of a row | For each of the two Hosts (Claude Code, Codex), record Host built-in Code Mode ON/OFF and the G/H mode separately |
| What to verify | Show, with evidence per exact Host version/mode/support row, whether nesting, stdio and MCP negotiation work in that mode |
| Adding rows | Record only combinations that actually passed. For surfaces that cannot use Host Code Mode, also record only combinations that passed. Unverified OS/CPU/Host combinations are not declared supported, and success on one PC and one Host is not extended to other combinations |
| Failure | A failure in one row does not relax the policy for all Hosts |
| Host tokens | There is no support table per token kind ([native-gate §3](native-gate.md#3-host-token)) |
| Distribution build | The release conformance run on the distribution build is an M5 duty ([native-gate §4](native-gate.md#4-capability-acceptance)) |

## 9. M2 synthetic Host smoke observations

- The MCP generation that Host apps actually negotiate and the behavior of the Codex flags are unconfirmed items, and they are observed in the M2 synthetic Host smoke. The smoke uses only synthetic tools and has no real servers or authentication ([product §3](product.md#3-stages)).
- The generation is judged only by observation, and doctor reports it. If an earlier generation is observed, only manual-setting guidance based on the Host app's documentation is shown (marked as such if the feature is in development), and the product does not change Host app settings ([product §4](product.md#4-mcp-version-principles), [D-10](decisions.md#d-10)).
- Before observation, the generation and flag behavior are not settled from documentation or source analysis alone. Observation results go in the M2 evidence record; if they conflict with the §1 hint checks, the §5 compatibility tests or the §7 inputs, the M2 change spec decides again.

## 10. M2 first change: synthetic Gateway contract

This section is the binding contract of the first M2 change as P4 amends it: the stdio MCP server `codemode-gateway.exe`, mode G discovery and mode H Broker-direct tools over the MCP servers the user registered (§10.2; before P4, one fixed synthetic server `codemode-synth-server.exe`). It settles the §7 inputs as the first disposition table there says. `run_code` runs JavaScript in the restricted Worker, and [§11](#11-m2-second-change-run_code-relay-contract) binds it: the relay contract between the two executables, the raised internal IPC version and Worker-side result conversion. Authentication beyond the header and environment values the user registers stays design input.

### 10.1 Terms and boundaries

- "Host" is the Host app (Claude Code or Codex) connected over stdio; a "registered server" is an entry of the settings registry (§10.2), and its "link" is the Gateway's connection state for it (§10.6); "synth" is the synthetic test server (§10.6). Where §10 to §12 describe the downstream as synth (its pipes, I/O, exit, latch and replies), the rule holds for the link of every registered stdio server, and the rules that are not about a child (guard, receipts, results) hold for every link. "install directory" and "state root" are the directories found by §10.2; "send start" is the moment the Gateway begins writing a message to a link (a stdio server's stdin, or the send start of [§13.7](#137-time-cancellation-receipts-and-unknown-outcomes)).
- The Gateway depends on no sandbox, MXC, protocol or Worker code, and protocol and Worker gain no MCP dependency. `codemode.exe`, `codemode-worker.exe` and the IPC change only as §11 states.
- Apart from the HTTP peer of the registered HTTP servers ([§13](#13-m4-first-change-microsoft-learn-read-only-connection)), the Gateway has no network client code; it installs no tracing subscriber, sends no diagnostics, and its child processes are the registered stdio servers and the cores, one per Worker ([§11.2](#112-process-chain-and-relay-transport)).

### 10.2 Settings, profiles and registration

- Install directory: the canonical path of the directory of the running executable, with a Windows verbatim prefix dropped. It holds `codemode-gateway.exe`, `codemode.exe` and `codemode-worker.exe` (no synthetic server is shipped). An unresolved install directory refuses the start (`InstallDir`). A `serve` whose install directory lies under the install root `<Known Folder LocalAppData>\local-codemode` but not directly in `bin\<V>\`, or whose version directory cannot be held, refuses with `Displaced` (§10.3). No link, owner, DACL or volume check applies to it.
- State root: one function of the install directory D and the two Known Folders. When D is named as a version `X.Y.Z` (three decimal parts, no leading zero except `0`) and its parent equals the canonical `<Known Folder LocalAppData>\local-codemode\bin` (ASCII case-insensitive), the state root is `<Known Folder Profile>\.local-codemode`; a Known Folder that cannot be read in that case refuses the start (`InstallDir`), with no fallback. Any other D (a test tree, the release-byte conformance root) keeps the path rule: its parent when its final name is `bin` (ASCII case-insensitive), else the install directory itself. The Known Folders come from `SHGetKnownFolderPath` with `KF_FLAG_DEFAULT_PATH` and no token (`KF_FLAG_DEFAULT` would expand `USERPROFILE` from the environment); environment variables, the working directory, marker files, project content and arguments do not choose the root (the rule of [native-gate §6](native-gate.md#6-creation-and-supervision), which the core uses too). It holds `settings.json` and `records\` ([§10.11](#1011-local-records-and-the-host-smoke)). `doctor` and the settings load create nothing; only the record writer creates `records\`. The one `unsafe` call is the Known Folder lookup, `known_folder` in `src/root.rs` ([workspace §2](workspace.md#2-cargo-and-package-boundaries)).
- File: `<state root>\settings.json`, at most 64 KiB, read once at start and then fixed; a missing file means the defaults `{"version":3}`. `codemode-gateway setup` ([§10.3](#103-start-mode-hints-and-host-identity)) writes `{"version":3,"mode":"G","record":true}` and a newline when there is no file; its effective profile equals the missing-file defaults (a unit test compares them). The load, the version check and the refusal reasons are in [§12.2](#122-settings-origin-and-format-selection). Servers are registered only in this user settings file, globally or per repository path; repository files are never read, searched or followed to choose or register one.
- Format (version 3, the only one): `{"version":3,"mode":"G"|"H","hosts":{"claude-code":{"mode":"G"|"H"},"codex":{"mode":"G"|"H"}},"record":true|false,"servers":{...},"repositories":{...}}`. Only `version` is required and any other member refuses at every level; each `hosts` entry is an object whose only member is the optional `mode`. The effective mode is `hosts[host].mode`, else `mode`, else G, where `host` is the `--host` value or, without it, the Host selected by the first client identity ([§10.3](#103-start-mode-hints-and-host-identity)); with no Host the `hosts` object is validated and ignored. `record` defaults to true. A file without `servers` and `repositories` registers no server: G reaches `run_code` by its mode alone and H has no `run_code` ([§12.5](#125-the-decision)). The record label (§10.11) is that Host (`claude-code` or `codex`), or `default` when there is none. Versions 1 and 2, their profiles and `--profile` were removed in P4.
- Registry: `servers` maps server IDs to entries; `repositories` maps repository keys (below) to objects whose one member `servers` has the same form. A server ID matches `[a-z0-9-]{1,32}`, so `<id>__<tool>` splits at its first `__`; the reserved discovery ID `__codemode__` ([§11.6](#116-reserved-discovery-id-routing-authorization-and-accounting)) is outside that grammar and is also refused by name. An ID is unique across `servers` and every repository's `servers` (`SettingsDuplicate`). An entry has `transport` (required, `"stdio"` or `"http"`), the optional `keepAlive` (`true` or `false`, default `false`; a link with `keepAlive: true` is never stopped for idleness, eviction or collection cleanup, [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)), the optional `parallel` (`true` or `false`, default `true`; `false` allows one listing or call in flight on that server's link, [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)) and the optional `allow`: at most 64 distinct non-empty strings of at most 128 bytes without control characters, never `*`; omitted means every tool the server lists, `[]` means none (the server is registered but never started); a repeated name is `SettingsDuplicate`.
  - stdio: `command` (required), `args` (at most 32 strings of at most 1024 bytes, no NUL) and `env` (at most 16 entries; a name matches `[A-Za-z_][A-Za-z0-9_]{0,127}`, is not `SystemRoot` and is unique case-insensitively). `command` is an absolute path (a drive letter, `:` and `\` components, no `.`, `..` or empty component, none of `/ : * ? " < > |`, at most 260 bytes, a last component not ending in `.` or a space, not a drive root, not required to exist at load) or a bare name (1–64 bytes of `[A-Za-z0-9._+-]`, neither `.` nor `..`, not ending in `.`) resolved at the start ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)). When `command` names a `.cmd` or `.bat` file, `args` may not contain `"`, `%`, CR or LF.
  - http: `url` (required) and `headers` (at most 4), with the rules of [§13.1](#13-m4-first-change-microsoft-learn-read-only-connection).
  - A member of the other transport, or any other member, refuses.
  - Limits (`value out of range at <path>`): at most 64 servers in the global scope and any one repository's scope together, and at most 8 entries with `keepAlive: true` (either transport) in that same union. Each `allow` keeps its own limit of 64 entries, and the number of announced entries has no limit of its own: it is at most 64 × 64 pairs plus the two reserved ones, 4,098 ([§11.3](#113-relay-frames-phases-handshake-and-versioning)).
- Values: an `env` or header value is a string or `{"env":"NAME"}`, a reference to the environment variable NAME (the `env` name grammar). A reference resolves once at start; it is unresolved when the variable is absent, empty or not Unicode or the value is not valid for its place (a NUL in an `env` value; the header rules of §13.1). An unresolved reference makes only its server unavailable (`ServerUnavailable` at the point of use); the start does not refuse. A resolved or literal value lives only in the registry snapshot, in a type with no `Debug` or `Display` output of it, and is written only into its child's environment block or its request's head; it never appears in a stderr line, a refusal reason, a `doctor` member, a record, a tool result, a Host-visible error, a vector or a document.
- Effective set and repository key: the effective set is `servers` plus the `servers` of the one `repositories` entry that matches the start's repository key, computed once at start; with no key or no match it is `servers` alone. A key is canonical: a drive letter (either case), `:`, then one or more `\<component>` parts under the rules of an absolute `command`, no trailing `\`, at most 260 bytes. Keys compare by ASCII case-insensitive equality of whole components; an entry matches when its key equals the start's key or is a component prefix of it (`C:\work\app` matches `C:\work\app\sub`, not `C:\work\app2`), and the longest matching key wins. Two keys equal under that compare refuse as `SettingsDuplicate`. Nothing touches the file system (no canonicalization, link, junction or short-name resolution), so a path spelled differently does not match. A repository entry other than the matching one is validated at load and otherwise inert: its references are never resolved and its commands never examined.
- The start's key is one value whatever the Host: `CLAUDE_PROJECT_DIR` when it is a valid key, else the Gateway's working directory at start when that is a valid key, else none. Codex gives no repository variable and starts the child in the session directory unless its entry sets `cwd`, which then changes the key. Each is read once, `/` is read as `\`, and one `\\?\` prefix and one trailing `\` are dropped; a value that is absent, not Unicode or not canonical after that is not a key. No `roots/list`, project file, argument, client name or tool output is a source; no key means the global servers only. The registry (the global `servers` plus the matching repository entry) does not depend on the Host.
- `--host` selects a Host entry and wins over the client identity ([§10.3](#103-start-mode-hints-and-host-identity)); launch arguments cannot set the mode, a server or an `allow` entry.

### 10.3 Start, mode, hints and Host identity

- Commands: `codemode-gateway serve [--host claude-code|codex]`, `doctor [--host claude-code|codex]`, `setup`, `version`, `claude` and `codex setup [--add]|start|serve|remove` (the last two: [App script engine](#app-script-engine)); `setup`, `version` and `claude` take no other argument. A repeated flag, a missing value, an unknown command, `--profile` or any other argument refuses with exit 2, nothing on stdout and this exact stderr line: `codemode-gateway: bad arguments; run exactly 'serve [--host claude-code|codex]', 'doctor [--host claude-code|codex]', 'setup', 'version', 'claude' or 'codex setup [--add]|start|serve|remove'`.
- `version` prints the Gateway's own version as `X.Y.Z` and a newline, exits 0 and does nothing else (the plugin hook's fast comparison).
- `setup` (p5-distribution S3) checks the install and the OS and creates the default settings file; it stops at the first failure, in this order. (1) The install directory and the state root as `serve` computes them (an unresolved install directory refuses as for `serve`). (2) The leaves `codemode.exe` and `codemode-worker.exe` of the install directory must be regular files that are not links; otherwise exit 1 with `codemode-gateway: setup failed: <name> is missing` or `<name> is not a regular file`, and a missing part is never reported as an OS refusal. (3) The OS check by the one bounded core child of [§10.10](#1010-doctor). A refusal exits 3 with `codemode-gateway: setup refused: <reason>`, where the reason is a precheck name (`os_too_old`, `arch_not_x64`, `os_unreadable`), `missing_capability` (the probe refused) or `core_not_runnable` (the core cannot be started, or its reply does not parse); a precheck refusal adds the line `Windows 11 24H2 or later on x64 is required`, and the hint code `install_latest_cumulative_update` adds `install the latest Windows cumulative update, then run setup again`. Nothing is written before this step succeeds. (4) Settings: an existing file is read by the loader of [§12.2](#122-settings-origin-and-format-selection) and never modified (valid means kept; invalid exits 2 with `codemode-gateway: settings invalid: <reason>`, never a value). With no file, setup creates the state root if it is missing and writes the default content of [§10.2](#102-settings-profiles-and-registration) with create-new; if that write fails it removes the file it created and exits 1 with `codemode-gateway: setup failed: cannot write the default settings file`. (5) One stdout line `{"setup":"ok","settings":"written"|"kept","version":"X.Y.Z"}` and exit 0; `"written"` is the only signal that this run created the file. `setup` is idempotent, makes no network connection, edits no Host setting and no `PATH`, and starts no child but the one of step 3.
- `serve` order: arguments, install directory, the version directory hold (Held version directory bullet below), state root ([§10.2](#102-settings-profiles-and-registration)), the pointer check (below), settings ([§12.2](#122-settings-origin-and-format-selection)) and the registry snapshot with its references resolved (§10.2), without `--host` the first Host line read for the client identity (below), environment hint check, Job (§10.6), then MCP on stdin and stdout through the I/O
  guard (§10.7), with the first catalog sweep started in the background ([§12.7](#127-catalog-projection-and-metadata)); `serve` starts no link itself. A refused start writes one fixed line to stderr naming the cause and the fix (for settings, `codemode-gateway: settings invalid: <reason>` with the reasons of §12.2), writes nothing to stdout and
  exits 2; the version notice of the Version check bullet below, when it applies, is written first because `serve` reads the pointer before the settings.
- Environment hint, read once at start from `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`:

| Effective mode | Value `1` | Value `0` | Absent or other |
|---|---|---|---|
| G | `contradiction`: one fixed stderr warning (it names the variable and the fixes of [§1](#1-execution-modes)), and the start proceeds | `match` | `UNVERIFIED` |
| H | `match` | `UNVERIFIED` (H with Host Code Mode off is allowed, outside H claims) | `UNVERIFIED` |

  The Gateway reads, each once at start, only this variable, `CLAUDE_PROJECT_DIR` (the first key source for every Host, §10.2), the variables named by references of the effective servers, `SystemRoot`, `PATH` and the fixed default list of §10.6; no other variable is read or changes behavior.
- Host identity: a client name is never refused, on `initialize` or on any 2026-07-28 request, and it authenticates nothing. With `--host` the Host is that value and no name changes it. Without it the Gateway takes the Host once from the first client identity, the `initialize` `clientInfo.name` or the client identity of the first 2026-07-28 request, by an exact, case-sensitive map: `claude-code` gives `claude-code`, `codex-mcp-client` gives `codex`, and any other name or none gives no Host (label `default`). It reads that first Host line before the session is built (`guard::first_line`: at most 1 MiB + 4 KiB, complete within the 2 s line receipt of §10.7 from its first byte; a completed line is handed back in front of the rest of stdin, so the I/O guard reads the same stream. A line that is oversize, late, cut by EOF or absent gives no Host and stays the guard's terminal framing refusal: the bytes read are replayed once and the stream then ends, so the session ends at once as `Oversize`, `Incomplete` or `Eof`, no fresh 2 s receipt starts from a partial line, and bytes that arrive later recover nothing). The effective mode (the `hosts` entry of that Host, else the top-level `mode`, else G) and the label are frozen at that point; no tool is answered before it, and a later different name changes neither (the record's category (`claude-code`, `codex`, `other` or `absent`) counts it, and `doctor` reports it through `observation.host`, [§10.10](#1010-doctor)). A name outside the map selects the top-level mode, not another Host's entry; the registry and the key do not change. A matching name selects only among entries the user wrote. The I/O guard still answers an `initialize` without a well-formed client identity with the identity refusal. `codex-mcp-client` is read from the Codex source; the name Claude Code sends is an assumption that stays NOT_RUN until the Host smoke (p5-distribution S13).
- Held version directory (install-layout S4): before it reads the pointer, settings or policy, `serve` opens its own version directory with a handle that shares read and write but not delete, and keeps it until the process exits (the OS closes it then), so the installer's sweep or uninstall, which open a version directory with delete access, cannot rename or delete the directory that this Gateway and the core and Worker it starts run from. When D lies under the install root `LA` (`<Known Folder LocalAppData>\local-codemode`) but not directly in `LA\bin\<V>\`, or the handle cannot be opened, `serve` refuses with `StartError::Displaced` and the one fixed stderr line `codemode-gateway: this executable is not in an installed version directory, or that directory is being removed; restart the Host session`. A D outside `LA` is not held. `doctor`, `setup` and `version` do not hold it.
- Version check (install-layout S6): in the installed case of the state root rule the Gateway reads the pointer file `LA\bin\current` at `serve` start. It is valid when it is a regular file that is not a link, at most 16 bytes, exactly a version `X.Y.Z` in ASCII (no line end, no BOM); anything else, no file, or a D outside the installed layout is ignored. When the value differs from the Gateway's own version it writes the one fixed stderr line `codemode-gateway: version <own> differs from the version the plugin expects (<current>); restart the Host session` and serves on; `doctor` shows `expected_version`. The file selects no policy, mode, key or server. A Gateway that started before the installer moved the pointer has already checked and prints no notice in that session. The Gateway has no network or update code.
- The mode never changes during a process. The tools capability advertises `listChanged: false` in G and `listChanged: true` in H ([§10.4](#104-tools-per-mode) says when H sends the notification).

### 10.4 Tools per mode

- G lists `run_code` alone and H never lists it:
  - `run_code {code: string, timeout_seconds?: integer}`, described as "Runs JavaScript over the registered MCP servers' tools; returns the last expression (no top-level return). await tools.call(server_id, tool_id, args) gives {content, structuredContent, isError}; isError is not thrown. await tools.search('word') gives {structuredContent: {items}}. Each run costs a model turn, so do the whole task in as few runs as you can. When the task names the server and tool, call it without searching first. At most 128 calls a run: they run in parallel, or await them one after another in the same run when order matters. Return your answer and a short sample, not all data, in the same run. Await ordered calls in one script and stop on isError or rejection.", with the input schema `{"type":"object","properties":{"code":{"type":"string"},"timeout_seconds":{"type":"integer","maximum":3600,"default":120}},"required":["code"],"additionalProperties":false}` and `_meta` `{"anthropic/alwaysLoad": true}`. The Gateway still accepts and ignores `input` (it counts in the 1 MiB of code plus input) and refuses a `timeout_seconds` outside 1 to 3600 as `InvalidRequest`; the schema only stops advertising them: [§11](#11-m2-second-change-run_code-relay-contract).
- `search_tools` and `get_tool_definition` are no MCP tools in G: a `tools/call` of either name gets the unknown-tool answer of the table below. They stay the route names of the in-code `tools.search` and `tools.describe` ([§11.6](#116-reserved-discovery-id-routing-authorization-and-accounting)), whose results are defined here:
  - `tools.search(query, cursor)` (`query` a string of 0–256 characters, `cursor` an optional string): the query is lowercased
    and split at Unicode whitespace into words, and a tool matches when every word is a substring of at least one of its
    server ID, tool_id, sanitized title or sanitized description, each lowercased (different words may be found in
    different fields, in any order; a query with no word, empty or whitespace only, matches every tool). It searches the tools
    that are allowed (§10.5) and in the `ready` catalog entries of the effective servers
    ([§12.7](#127-catalog-projection-and-metadata)); 20 items a page, ordered by server ID, then by the tool_id within a
    server. It reads the catalog only and sends nothing: it starts no link, waits for none and charges no downstream
    send; a server whose `allow` is `[]` has no entry and is skipped. `cursor` is the decimal offset the previous page
    returned into that recomputed ordering; any other value is `InvalidRequest`. Result `structuredContent`:
    `{items:[{server_id, tool_id, title?, description, ts}], next_cursor?, incomplete?, hint?}`, and one text block holding
    the same JSON. Each item's `ts` is the search form of the TS declaration of [§11.7](#117-ts-declarations). When some effective
    server with a non-empty `allow` has no `ready` entry, `incomplete` is an object with one member per such server in ID
    order, `"pending"` (the entry is `pending`) or `"unavailable: <Code>"` (the entry is `failed`; `<Code>` is its reason,
    the error code's name with no value: `Busy` while the server waits for a live place, `Timeout` for a start that passed
    its bound); `isError` stays false. Only a failure of the request itself (an invalid input, a limit, the deadline or a
    trip) ends the whole search with its error.
    A search whose query has at least one word, that matches no tool and has no `incomplete` member, returns instead the
    tools that hold the most distinct words of the query (each counted once, found as above) when at least one such word
    is found and at most 20 tools hold that many: those tools, in the same order, on one page with no `next_cursor` (any
    cursor is past it), and the `hint` member "No tool has every word of the query; these tools have the most of its
    words." Otherwise it returns no item and adds the `hint` member "No tool has every word of the query: search fewer
    or other words, or '' for every tool." Only allowed tools in `ready` entries are counted.
    Every refusal of `tools.search` (a `query` that is not a string or is over 256 characters, a bad `cursor`, an unknown
    member, a cursor past the matched set) is the Gateway `isError` result `InvalidRequest` with `structuredContent`
    `{"codemode": {"error": "InvalidRequest", "message": M}}` and one text block holding the same JSON; M is
    "Use tools.search(query) with one string of at most 256 characters; a second argument may only be a next_cursor it returned."
    `tools.describe` refusals and every other `InvalidRequest` keep the code's fixed message.
  - `tools.describe(server_id, tool_id)`: `decide` first, then the named server's tools/list alone, until the
    tool is found; an allowed tool present there returns
    `{server_id, tool_id, title?, description, input_schema, output_schema?, ts}`, where `ts` is the TS declaration of
    [§11.7](#117-ts-declarations). An unknown server and a denied pair give the same denial with no send; an unavailable
    server gives its own error code. It starts the named server's link on need ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)) and reads that server's live listing; it neither reads nor updates the catalog, and with no live place within 10 s it returns the Gateway `isError` result `Busy`.
- Server instructions (G only): the `initialize` result (2025-11-25) and the `server/discover` result (2026-07-28)
  carry `instructions`, built at start from the registry snapshot and the mode with no read, start or send: the first
  line
  "Use run_code when a task needs data or actions of the MCP servers the user registered, even if none is named: in its JavaScript, tools.search, tools.describe and tools.call find and call their tools. Not for work that needs no such server."
  and, when at least one effective server has an `allow` other than `[]` (the §10.5 decision allows `Server(id)`),
  a line feed and "Registered servers (server_id): " followed by those server IDs in ID order, separated by ", ".
  Nothing else goes in: no tool name, title, description or other text from a server, no catalog state, value, path or
  Host name. With at most 64 IDs of at most 32 bytes the text is at most 2,446 ASCII characters, and no ID is left out.
  It describes the running snapshot; a settings change shows from the next process (§12.2). H sends no instructions.
- Loading from the first request: G sets `_meta` `anthropic/alwaysLoad` on `run_code` only, and the Codex plugin manifest
  sets `omit_tools_from` `["deferred", "code_mode"]` in its server entry ([workspace §1](workspace.md#1-actual-root-layout)).
- H lists one tool per tool that is allowed and in the `ready` catalog entries of the effective servers
  ([§12.7](#127-catalog-projection-and-metadata)), in server-ID order and each server's order, named
  `<server_id>__<tool_id>`, with title, description, inputSchema and outputSchema. A later H tools/list answers at once from
  the catalog and sends nothing. The session's first H tools/list collects itself: holding its direct place it runs
  one collection step for each server without a `ready` entry, in server-ID order, starting the links of the steps ahead
  as live places allow. Each step counts its own sends and received bytes from its start against 8 sends and 1 MiB at
  the send and receive boundaries of the list's request scope, so the list's admission, a Host cancel the guard
  accepted, the session end and the collection deadline stop it as for any send; a step over either ends its own entry
  as `failed` with `ResourceLimitExceeded` and the list goes on. A step's link leaves the list's scope when the step
  ends, so traffic of an earlier step's link never charges a later step, and the list's 32-send and 1 MiB totals do not
  apply to collection. A step whose link has no live place starts it as a request start does (§10.6: one idle link past
  its grace may be stopped, otherwise at most 10 s of waiting, never past the 30 s collection bound) and otherwise leaves
  its entry `failed` with `Busy`; a start ahead that finds no place only defers to its own step. Each link a collection
  start opened (a background step's or the list's) is stopped after the step that lists it unless it has `keepAlive` or
  a request used it meanwhile. It stops collecting when every such server has had one attempt or 30 s from
  processing start have passed (a step still waiting for its reply then ends as `Timeout`), then publishes what is `ready`, inside the request's 40 s deadline. It holds one direct place meanwhile ([§10.7](#107-io-guard-admission-and-budgets)); a later list reads the catalog and does not wait for it. A server without a
  `ready` entry is left out (its reason stays in the catalog) and the Host sees the other servers' tools. Annotations are
  not forwarded, so Host permission rules cannot loosen on downstream claims. An H call splits the name at its first
  `__`, runs §10.5, then sends one downstream tools/call for exactly the released name and arguments; it does not fetch
  the definition again and needs no prior listing.
- H list changes: the H tools capability advertises `listChanged: true` (G keeps `false`, since its one tool never
  changes). After the first H publication, each change of the published set (an entry becomes `ready`, its tools change,
  or it goes away; a refresh with the same tools changes nothing) sends `notifications/tools/list_changed` to a 2025-11-25
  Host. A 2026-07-28 Host gets no notification, because that revision ties list changes to a subscription this Gateway
  does not offer, and sees the change on its next `tools/list`; this is recorded as a residual. A notification grants
  nothing.
- A listed tool that cannot be projected (a duplicate name in one listing, a non-object input schema, an `x-mcp-header`
  annotation in an HTTP server's input schema) is left out of every discovery route and counted; the server's other
  tools are published and nothing closes the link ([§12.7](#127-catalog-projection-and-metadata)).
- Descriptions and titles are untrusted text: control characters other than newline are removed and each is cut to
  1,024 characters with a marker. They grant nothing.
- Host-facing list responses carry the most conservative cache hints the session revision defines (TTL 0, private).
- In H, a tool whose definition the Host session's revision cannot express (for example a non-object `outputSchema` root
  for a 2025-11-25 Host) is left out of that tools/list response and counted; the SDK never strips it silently. G search
  and definition lookup are unaffected, since they return definitions as application JSON. A direct H call to such a tool
  is decided like any other call (§10.5) and its result follows §10.8; it needs no prior listing.
- Resources and prompts are not advertised; their methods get JSON-RPC `-32601`.

Denial is indistinguishable per route (no existence oracle):

| Route | Not allowed, unknown, or no registration | Malformed input |
|---|---|---|
| G `tools.search` in a run | The tool is absent from the items; no other signal | `InvalidRequest` result, received in the run |
| G `tools.describe` in a run | `AuthorizationDenied` result, same detail for both, received in the run | `InvalidRequest` result, received in the run |
| H tools/list | The tool is absent | — |
| H tools/call (also any G-only name in H; any synth name, `search_tools` and `get_tool_definition` in G) | JSON-RPC `-32602` "unknown tool", same message for both | JSON-RPC `-32602` "invalid arguments" |

### 10.5 Broker decision

- One function decides every path: `decide(&Registration, &Principal, Target) -> Decision`, where `Target` is
  `Run`, `Server(server_id)` or `Tool(server_id, tool_id)` and `Principal` is the mode alone. Its inputs carry no
  annotation, description, tool output, argument content or Host claim.
- `Server(id)` is allowed only when `id` is effective and its `allow` is not `[]`; `Tool(id, t)` only when `t` is not `*`
  and that `allow` is omitted or contains `t` ([§12.5](#125-the-decision)). Starting a link and every downstream
  tools/list need `Server` allowed, and every downstream tools/call needs `Tool` allowed. With no allowed server, search
  returns empty items, the H list is empty, and definition and H calls are denied, all with no start and no downstream
  message.
- All downstream messages pass one send function per link, which counts per method at send start. Tests read these
  counters and the start counter; no path writes to a server without going through it.
- Arguments must be a JSON object within the input cap; they never take part in the decision.

### 10.6 Synthetic server, child supervision and the downstream connection

- synth is our own fixed test code (the Gateway workspace member `codemode-synth-server`): tests register it as an
  ordinary stdio server by the absolute path of a built copy under their own root, and it is not shipped. It reads no
  files, opens no network, starts no process and reads no environment variable on its server path. Only the test
  scripted core stand-in of p5-distribution S9 differs: when a test copies the binary as `codemode.exe` and runs it with
  `doctor --json`, it answers from a `stand-in-core.txt` beside it and starts no server. It takes no argument, except
  four start options, all off by default and each given at most once: `--legacy-only` (serve only 2025-11-25, and
  answer `server/discover` with JSON-RPC `-32601` as a server of that revision does), which only tests use,
  `--delay-ms <0..5000>` (every `tools/call` waits that long before it answers, and the waits of concurrent calls
  overlap), which tests and the latency measurement of perf-effect-proof use, `--shift <0..7>` (other `dataset`
  amounts, so that several instances hold different records), which tests and the model runs of perf-effect-proof use,
  and `--held-out` (the four tools of next-measurement below follow the catalog), which tests and the runs of
  next-measurement use.
  Catalog:

| tool_id | Behavior |
|---|---|
| `echo` | text block with the arguments as JSON, `structuredContent` = arguments |
| `annotated` | as `echo`, with annotation `readOnlyHint: true` |
| `blocks` | fixed text, image (PNG), audio (WAV), resource link and embedded resource blocks in that order, each with `_meta` |
| `fail` | `isError: true` with one text block |
| `rpc-error {code?}` | a JSON-RPC error instead of a result: code `-32000` by default or `-32002` when asked, a fixed message containing a canary string |
| `scalar` | `structuredContent` that is a JSON number (not an object) |
| `slow {ms?, meet?}` | answers after `ms` milliseconds (1–3,600,000; default 7,000). With `meet` n (2–64) it answers as soon as n such calls wait, the last to arrive first and then the others newest first; `ms` is then the longest wait, after which it answers with a tool error |
| `big` | one text block of 1 MiB + 1 byte |
| `medium` | one text block of 200,000 ASCII characters (Host output-limit observation) |
| `notify` | sends `notifications/tools/list_changed`, then answers as `echo` (under 2026-07-28, where list changes need a subscription, this is a deliberate fault injection) |
| `notify-during {bytes}` | before answering, sends log notifications totalling `bytes` (at most 2 MiB) |
| `notify-after {count}` | answers as `echo`, then sends `count` (1–64) log notifications |
| `forge` | a result whose `_meta` carries the Gateway origin key of §10.8 |
| `input-required` | under 2026-07-28, an additional-input reply instead of a result; under `--legacy-only`, a fixed tool error |
| `task` | under 2026-07-28, a task reply instead of a result; rmcp delivers it only to a client that declared tasks, so against the Gateway (which declares none) it arrives as JSON-RPC `-32021`; under `--legacy-only`, a fixed tool error. The Gateway's handling of a task reply that arrives anyway is tested with a scripted peer |
| `dataset {page?}` | page 1–4 (default 1) of 50 fixed records `{id, category, amount}`, from fixed formulas (`--shift` moves the amounts: `amount = (id*37 + shift) % 97 + 1`), as `structuredContent` `{page, records}` and one text block with the same JSON; any other argument is the fixed argument tool error (measurement tasks of perf-effect-proof) |

  Only with `--held-out` (tasks H1 to H4 of next-measurement S2; their state lives in the process, and an argument
  outside a tool's schema is the fixed argument tool error):

| tool_id | Behavior |
|---|---|
| `inventory {item}` | `{item, count}` for 1–32 characters, `count = (7 × byte sum of item) % 900 + 100` |
| `step {n}` | `n` 1–9: waits `(10 − n) × 100` ms, then, under a lock, `code = (code × 31 + 17 × n) % 9973`, the first code being 101; `{n, code}` |
| `put {key, value}` | `key` 1–16 lowercase ASCII letters, `value` 0–100; above 25 the tool error `synth put: value over quota`, a stored key the tool error `synth put: key already stored`, else `{key, receipt}`, `receipt = 1000 + (13 × byte sum of key + 7 × value) % 9000` |
| `memo` | one text block holding the fixed planning memo of next-measurement S2, without `structuredContent` |

  A result with an object carries it as `structuredContent` and as one text block of the same JSON, as `dataset` does.

  Every synth tools/list response carries a positive cache TTL hint (3,600 s), so tests can show it is ignored.
- Job: at `serve` start, before any child exists, the Gateway creates a Job object with
  `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, holds its only handle (not inheritable) until process exit and assigns its own
  process to it. The Gateway never terminates that Job and never closes the handle itself; it is parent-death containment
  only. If that fails, the Gateway serves but never starts a registered stdio server; requests that need one get `ServerUnavailable` (an HTTP link needs no Job), and doctor reports
  the failure. A child created afterwards is in the Job from creation. It is created suspended and resumed only after the
  check that its process is in the Job passes (Child start below), so a child that fails the check never runs. The
  Gateway's death at any moment ends a child that is in the Job.
- Start (stdio): a registered stdio server whose `allow` is not `[]` starts on need, when a call, a run's `tools.describe` or a catalog collection step needs it and its link is not open (Links below),
  and `serve` itself starts none. The executable is the entry's
  `command`, resolved once per start: an absolute path is used as written; a bare name is searched in the absolute
  entries of the Gateway's own `PATH`, in order, trying `.exe`, `.cmd` and `.bat` when the name has no extension,
  skipping a relative entry and an entry equal to or under the Gateway's working directory or the start's repository
  key; nothing else is searched. A `.cmd` or `.bat` path runs as `%SystemRoot%\System32\cmd.exe` with the command line
  `cmd.exe /d /v:off /s /c ""<path>" "<arg>" ..."`, every part quoted, and a path or argument containing `"`, `%`, CR, LF
  or NUL ends as `ServerUnavailable`; any other path runs directly, with `args` quoted by the MSVC rules. The working
  directory is the resolved command's directory, never the repository. The environment block is `SystemRoot`, then each
  variable of a fixed default list that is present in the Gateway's environment (`APPDATA`, `COMSPEC`, `HOMEDRIVE`,
  `HOMEPATH`, `LOCALAPPDATA`, `PATH`, `PATHEXT`, `PROCESSOR_ARCHITECTURE`, `PROGRAMDATA`, `PROGRAMFILES`,
  `PROGRAMFILES(X86)`, `PROGRAMW6432`, `SYSTEMDRIVE`, `TEMP`, `TMP`, `USERNAME`, `USERPROFILE`, `WINDIR`), then the declared
  `env` entries; a declared name replaces a default one, names compare case-insensitively, the block is sorted by name
  case-insensitively, and nothing else is inherited. stdin and stdout are piped through the I/O guard (§10.7) and stderr
  is discarded, so a failing server's text never reaches an error. A command that cannot be resolved or created ends as
  `ServerUnavailable` with zero resumes and zero messages. The leaf of a registered command is not checked for links or
  reparse points (App Execution Aliases and package-manager links are user choices). The Gateway downloads nothing; a
  launcher the user registers may. A registered stdio server is trusted user code outside the sandbox, and no isolation
  of its own effects is claimed. The Gateway starts each child through `spawn.rs` with an explicit handle list (Child
  start below) and hands rmcp the guarded pipes. rmcp's child transport is not used, because it cannot take a process
  created that way. A core is started once per Worker ([§11.2](#112-process-chain-and-relay-transport)) from `codemode.exe` in the install directory, after the self-Job
  assignment, and `run_code` is refused with `PolicyNotEnforceable` before any core start when the self-Job is not in place
  ([§11.2](#112-process-chain-and-relay-transport)).
- Child start: `spawn.rs` is the only place the Gateway's product code creates a child process, for the core and for
  every registered stdio server alike. One start runs under a process-wide mutex that is held across no `await`.
  1. If the startup slot of the child's kind is occupied, the start fails before anything is created.
  2. It creates the stdin and stdout pipes, whose ends are not inheritable, and opens `NUL` for stderr. Only these three
     child-side ends are made inheritable.
  3. It calls `CreateProcessW` suspended, with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` naming exactly those three handles
     and no breakaway flag. The child inherits those three handles and no other handle of the Gateway, whatever other
     threads do at that moment. A failure up to this step creates nothing.
  4. From here a guard owns the created process. It wraps the parent-side ends and runs the Job check (`IsProcessInJob`
     on the self-Job) on the suspended process. Only a process that passes is resumed and handed over, and a process that
     fails the check never runs.

  If the wrapping fails, the check refuses, the resume fails or an unwind starts, the guard requests termination and
  observes the process object for at most 1 s. An observed exit closes the handles and the start fails. Otherwise the guard
  moves the process into the fixed slot of its kind: its core's (one slot for each of the session's Worker places,
  [ipc-protocol §3](ipc-protocol.md#3-p0-limits)), or its server's (one slot per effective server, a fixed
  array of 64 indexed by the server's position in ID order; an occupied slot refuses only that server's or that
  place's start, and no slot is shared). These slots own children; they are not the live places of Links below, which the downstream counts
  over every link. A failed start returns no child, so the slot is its only owner. For the core, a refused check or a
  failed resume is `PolicyNotEnforceable` and every other failure (an occupied slot, creation, wrapping) is
  `VerificationFailed`, with no calls and no Worker. For a server, a failed start closes its link until a later request or
  collection step starts it again (Links below). While a slot is occupied, a start of that
  kind fails before anything is created. A server's child is also assigned, while suspended and after the self-Job
  check, to its own Job, nested in the self-Job, created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and no breakaway, whose
  only (not inheritable) handle its link holds; closing the link (a restartable or permanent close, a normal stop or shutdown) closes
  that handle, which ends the child and every descendant. Shutdown calls `reap` last. It requests termination again for each occupied
  slot and observes the process objects against one shared 1 s deadline, and only a process object seen signaled empties
  its slot. A kill request alone never does. For a child still in a slot, the Gateway can rely on the self-Job to end it at
  process exit only if its Job check passed. If the check failed or never ran, the child remains suspended. The owner
  checks `tether --list` and the process list and ends any such child still present. No run lock, cleanup verdict or `Cleanup` value
  changes. The images are checked only by their leaves ([§12.8](#128-child-launch-and-image-proof)).
- Links: one per effective server, each with its own guard state, child slot or HTTP peer, connection latch, negotiated
  revision, notification window and generation; the per-session parts (the Job step, the core writer and reader fates,
  the Host attachment, the shutdown stage) are shared. A link starts on need (below), at most one
  start in progress per link, with 30 s for its spawn and negotiation together, charged to no request. A stdio link
  prefers 2026-07-28 and accepts every revision rmcp 3.13 defines (§10.9). When a stdio server answers `server/discover`
  with older ones of them alone, the guard hands the SDK the -32601 line of a server without that method, and the SDK
  sends `initialize`; an HTTP link prefers 2026-07-28 and, after a
  legacy signal, accepts 2025-11-25, 2025-06-18 and 2025-03-26 with a session ([§13.6](#136-negotiation-and-era)). The downstream peer's SDK list cache is disabled before its first request, with no
  stale fallback. Any other negotiated revision closes the link with `ProtocolError`.
- A call or a run's `tools.describe` that needs a link that is not open starts it (live places, below) and waits for it
  within its own deadline, a link already starting included; `tools.search` and a later H tools/list read the catalog and
  neither start nor wait for a link (the session's first H tools/list collects, §10.4).
- Several open requests: one link carries the open requests of unrelated runs and direct requests at once; JSON-RPC
  pairs replies by ID. A server with shared state (a browser page, a REPL, a transaction) can mix them, so
  `"parallel": false` (§10.2) allows one `tools/list` or `tools/call` in flight on that link, first come first served
  across all requests. A call still queued when its owner stops or its deadline passes is `not_dispatched`; a catalog
  collection step does not queue behind another request and records `Busy`. A stdio line not fully handed over 5 s
  after its first poll closes the link as `WriteStalled`, since it would hold every other request. Replies and
  notifications are attributed as [§10.7](#107-io-guard-admission-and-budgets) states.
- One call can end others: a link closed by a violation, an exit, a write stall or a half-written stopped line ends
  every open call on it, those of other runs and direct requests included, as `outcome_unknown` (queued ones
  `not_dispatched`), and a stdio server is ended. The HTTP cases are in
  [§13.7](#137-time-cancellation-receipts-and-unknown-outcomes). Nothing is retried.
- Latch and restart: a violation (an I/O rule of §10.7, notification excess, a malformed reply) or a negotiation refusal
  closes the link for the process, and no stop resets that. An exit, a start timeout or a failed start closes it until a
  later request or collection step that needs it starts it again. Start bound: a failed start (a start timeout included) and
  an exit the Gateway did not request each spend one of 3 since the link's last normal stop (below); the third closes the
  link for the process, and a normal stop resets the count. A restart closes the earlier child's Job and waits within
  its start bound for that child's exit to be observed; when it is not, the restart fails as a start timeout and the
  child keeps the link's live place. The restart's spawn and negotiation are a background start (30 s, charged to no request),
  which the request waits for as for a link still starting (above); a request that waited for a start that did not
  connect ends in that start's error. A restart is not a retry: no request or message is re-sent, a request in flight
  when its link closed keeps its outcome (§10.8), and a link whose connection closed after the current request used it
  stays unavailable for the rest of that request (`ServerUnavailable`, nothing sent); only a later request starts it
  again. This rule applies only to closes the Gateway did not request, not to a normal stop (below). A failed start or
  restart never counts as the loss of a connection the request used, so it trips no request (§10.7). No failure closes
  another link. A request that finds a link closed for good, or its start bound spent, gets `ServerUnavailable`. An HTTP
  session loss (a 404 to a request that carried a session ID, §13.7) closes the link like an exit: the next request that
  needs it starts it again, and that restart is not held to the start bound and, when it connects, is not counted; a
  failed one is counted and spends the exemption. The exemption never applies after a shutdown, a violation or a
  negotiation refusal.
- Live places and eviction: at most 8 links are live at once, stdio and HTTP together. A link is live from the moment its
  start takes a live place until it is stopped: for stdio, until its child's exit is observed signaled; for HTTP, until its
  binding (negotiated state and any legacy session ID) is dropped. A starting link, an open link and a stdio link whose exit
  is not yet observed each hold a place, and a kill request alone never frees one. A link's use is the last time a Host
  request or a run sent on it or received its reply; collection steps are not use. When a start needs a live place and none
  is free, the Gateway stops one candidate and the new start proceeds when that place is free. A candidate is an open link
  without `keepAlive`, with nothing in flight and no operation open, that no other live request has used, and that the
  needing request used itself or that no request refers to and has been unused for at least 60 s; the least recently
  used candidate goes first, and a link with a call in flight is never one.
  With no candidate the start waits for one for at most 10 s, inside the needing request's own deadline. When the 10 s pass
  first, the call ends with the capacity refusal: for an H tool call a Gateway result `Busy` with `not_dispatched`; for a
  call relayed from a run, `not_dispatched` with `ServerUnavailable` (the IPC's closed error set has no `Busy`); for
  a run's `tools.describe`, the Gateway `isError` result `Busy`, which the script receives as
  `response_received`, as for every discovery result
  ([§11.6](#116-reserved-discovery-id-routing-authorization-and-accounting)). When the request's deadline passes first, the
  request ends with `Timeout`. A collection step does not wait ([§12.7](#127-catalog-projection-and-metadata)).
- Idle stop and normal stops: an open link without `keepAlive` and with no downstream request in flight that has been
  unused for 30 minutes is stopped. `keepAlive` links are never stopped for idleness, eviction or collection cleanup, and
  start on need like any other link. A normal stop (idle, eviction or collection cleanup) is not a failure: a stdio link's
  Job is closed and its exit observed for at most 1 s, an HTTP link's binding is dropped and nothing is sent, the link's
  state becomes stopped and its start bound resets. A later need starts it again, also within the request that last used it,
  since nothing was in flight.
- Shutdown: on Host EOF, a session-ending §10.7 violation or a fatal error, the Gateway requests termination of every
  link's child at once (closing each link's Job) and observes each exit, together within at most 1 s, writes the final record version (§10.11) within 1 s (sharing that budget with a write in progress), flushes stdout and stderr, and exits through
  process exit within 16 s of that event in total, without waiting for the blocked stdin reader thread (a known Tokio limit). Closing the
  Job handle at process exit then ends anything left in the Job. The cores come first: each is told
  to stop and given its cleanup time before the links are closed
  ([§11.8](#118-budgets-and-the-deadline-composition)); the 16 s hold only while the Gateway stays alive and runnable. A Host that
  ends the Gateway's process tree or Job preempts that sequence and takes the Gateway-death path of
  [§11.10](#1110-lifecycle-stop-causes-and-the-run-lock): the Jobs end the cores, launchers and Workers, and a
  Worker's run lock stays until a later start judges it.
- Only `serve` assigns a process to a Job. doctor and in-process tests never do: tests use a Job provider seam, and the
  real self-Job is exercised only in disposable Gateway processes.

### 10.7 I/O guard, admission and budgets

The values are those of [§3](#3-budgets). The guard is the Gateway's own code between each
pipe and rmcp; rmcp sees only lines the guard passed on, through bounded in-memory pipes, so SDK buffering is bounded by
what the guard admits. The SDK line limits are set as well but are not the enforcement.

- Framing on both pipes: a line is at most 1 MiB + 4 KiB, a dropped server reply excepted (below); a line must complete
  within 2 s (Host) or 5 s (a server) of its first byte; each line that is passed on must parse as one JSON-RPC message.
  Every received byte is counted before parsing, those of an oversized reply excepted.
- Host-side violations (oversize, incomplete, unparsable, not JSON-RPC) end the session (§10.6 shutdown). Synth-side
  violations close that link for the process (§10.6); a request in flight ends per §10.8.
- Oversized reply: a reply to a `tools/list` or `tools/call` whose line, newline included, is over 1 MiB ends that
  operation alone, with `ResourceLimitExceeded`, `limit` `downstream_receive_bytes` and the bytes read. A `tools/call`
  is `outcome_unknown` with the message "The tool server sent more than this call may receive and it was discarded. The
  call may have run. Ask for less: filter, page or limit the result."; a `tools/list` reports `codemode.limit` (§11.9).
  The reply is not delivered and none of its bytes is charged. The link, the request's other operations and its later
  calls go on. The operation is retired at once, so a second reply is late and a call owes its one cancellation. Nothing
  is resent. Every other dropped line over 1 MiB + 4 KiB (late, unknown ID, a second reply) costs one message of the
  outside-request window, also when its owner still lives.
- A server line over 1 MiB + 4 KiB is read to its newline and dropped unparsed when it is a reply: an object that starts
  with `{` and closes at the newline (trailing whitespace only), with exactly one top-level `id`, no top-level `method`
  and no `\` in a top-level key. A top-level key is a depth-1 string followed by `:` (whitespace may stand between),
  compared as raw bytes; `id` is `0|[1-9][0-9]*`, at most 20 digits and within u64, compared with the wire ID as text,
  and it is not that of a start request. Anything else is the oversize violation, decided at the first byte that breaks
  the rule; a line not finished is one at 16 MiB (oversize) or after 5 s (incomplete). Bracket kinds, depth, `jsonrpc`,
  `result`, `error` and UTF-8 are not checked: the line is dropped, so none of these changes which call it answers. A
  kept prefix would not be enough, because a server may write the `id` after the result.
- Every message from the Host gets exactly one disposition at the guard, before rmcp:

| Host message | Disposition |
|---|---|
| Request `tools/list` or `tools/call` | Work: admission below |
| Request `initialize`, `ping`, `server/discover` | Control: passed to rmcp, counted in the control window |
| Notification `notifications/initialized` or `notifications/cancelled` | Control: passed to rmcp (a cancel for a waiting request removes it, below) |
| Any other request (resources, prompts, completion, logging, unknown) | Answered by the guard with JSON-RPC `-32601`, counted in the control window; rmcp never sees it |
| Any other notification | Dropped, counted in the control window |
| A response or error (the Gateway sends the Host no requests) | Protocol violation: the session ends |

- Admission: work requests take a place of their class (Run, Direct or Read, [§3](#3-budgets)), with at most 32 waiting
  across all classes. A class starts its waiting requests oldest first, and a full class holds no other. The guard keeps
  waiting requests itself and passes a work request to rmcp only when it gets a place. A request arriving while the
  queue is full gets JSON-RPC `Busy` from the guard at once. A waiting request that cannot start within its class's wait
  gets `Busy`; for `run_code` that is 60 s from acceptance, its message is "Busy: all 64 run_code places are taken.
  Nothing was started.", and an admitted run keeps the same 60 s for its Worker
  ([§11.2](#112-process-chain-and-relay-transport)). A cancel for a waiting request removes it and frees its slot with no
  response; a cancel for an active request is passed to rmcp, and its place is freed when the handler has ended (within
  its bounds) and any response has been written or discarded. A repeated cancel is a no-op counted in the control
  window. Catalog collection steps ([§12.7](#127-catalog-projection-and-metadata)) are an internal requester of this
  same admission, not a nested one: a step takes one direct place only while no direct request waits, ignores runs, and
  holds it for at most 3 s, so a direct request that arrives during a step starts within its 5 s wait.
- Control window: at most 32 control messages and 1 MiB per fixed 5 s window; excess ends the session. A
  `notifications/cancelled` that takes back a waiting or active request is not counted: there is at most one per request,
  and a Host may cancel more runs at once than one window admits. A cancel that hits nothing, repeats or names no request
  is counted as any control message.
- Output: one writer task owns stdout and reads one queue of at most 40 messages, fed by rmcp's responses and the guard's
  own `Busy` and `-32601` answers. When the queue is full the guard stops reading stdin until it has room, so a refusal
  never creates a task or an unbounded buffer. Each write must finish within 5 s; a blocked write ends the session. A
  response, Gateway errors included, is at most 1 MiB; the handler turns a larger result into `ResourceLimitExceeded`
  before it reaches the queue, and a larger line reaching the writer ends the session.
- In-memory pipes between the guard and rmcp hold at most 1 MiB + 4 KiB each way on each side.
- Per request: Host input 1 MiB, cumulative downstream receive 1 MiB (the replies to its own requests and the
  notifications charged to it, from every link; an oversized reply excepted), 32 downstream messages counted at send start, 160 for a `run_code` run
  (cancellations included; a start's negotiation is charged to no request, §10.6), and a 40 s deadline from
  processing start (`run_code` uses the bounds of [§11.8](#118-budgets-and-the-deadline-composition) instead). Exceeding any one ends the request with `ResourceLimitExceeded` or `Timeout`, never a truncated
  success.
- The request budget (its messages, receive bytes and deadline, which a scope can only narrow, and the trip conditions:
  receive cap, message budget, list change, a refused message) is one object that the request's scope on every link
  references, so a send on any link spends from the same count and the first link to trip trips the request. Requests
  share no budget. A run's one scope serves all links. Each link keeps its own guard state, writer, latch and generation.
- Every message from a server gets one disposition: a response or error whose id matches an open downstream request
  whose owner still has its authority is charged to that owner and goes to rmcp; a response with any other id is late or
  unknown and is discarded, counted as `late`, and charged to the outside-request window below unless its owner was
  already charged (it never completes or changes another request; ids are never reused in a process);
  a notification goes to rmcp under the rules here; a request from a server closes its link for the process (the Gateway serves
  no downstream-initiated requests).
- A notification is charged, in bytes, to every request with an operation open on its link, and to none of the others.
- Downstream notifications outside a request (no operation open on the link): at most 32 messages and 1 MiB per fixed 5 s window, and at most 32 held in
  the guard's own queue; the guard's ownership ends when it writes a line into the in-memory pipe to rmcp, which is bounded
  in bytes. Excess in the window or the queue, or a parse violation, closes that link for the process. A
  `tools/list_changed` ends each request with an operation open on that link, or with a reply from it not yet published,
  with `MetadataChanged`, and no other request; nothing is fetched again inside an ended request, the link stays usable, the server's catalog entry drops to `pending` at once ([§12.7](#127-catalog-projection-and-metadata)) and a later definition lookup lists again.
  A notification on an idle link ends no other request and grants nothing.
- Cache: every definition lookup sends a new downstream tools/list, and a failed fetch is an error, never older metadata.
  A search and every H list after the session's first (which collects, [§10.4](#104-tools-per-mode)) read the in-memory tool catalog and send nothing; only collection steps fill and refresh it, within the
  limits, expiry and invalidation of [§12.7](#127-catalog-projection-and-metadata).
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
  `response_received`. An oversized reply (§10.7) does not count as received.
- Downstream JSON-RPC errors in H stay JSON-RPC errors: same `code` (except a code mapping the Host revision defines, listed
  in the revision difference list of §10.9, such as `-32002` to `-32602` for 2026-07-28), a fixed message "downstream error", and
  `data: {"codemode": {"error": "DownstreamError", "call_state": "response_received"}}`. The downstream message and data are
  dropped. In G, a downstream JSON-RPC error during a tools/list becomes a `DownstreamError` result.
- A Gateway-originated result has `isError: true`, one text block with the fixed message of its code,
  `structuredContent: {"codemode": {"error": <code>, "call_state": <state, H calls only>}}` and
  `_meta: {"io.github.wotjr1649.local-codemode/origin": "gateway"}`. It carries no downstream content, input value, path or
  peer message. A downstream result that carries that `_meta` key becomes `ProtocolError` (`forge`).
- State loss: when a link's child or HTTP binding is replaced after a tools/call send started on the earlier one (whatever its
  outcome, `outcome_unknown` included), the next tools/call result from that link that is delivered to the Host (H) or to a
  run's script carries the `_meta` member `io.github.wotjr1649.local-codemode/restarted` with the value `true`, once; the flag
  is then cleared. A result is delivered when its first byte is handed to the Host output or the relay; one that is not
  (a cancelled call, a result replaced by a Gateway result or before its first byte, a suppressed reply) leaves the flag set. A Gateway-originated result, a discovery result and a collection step neither carry nor clear it. A
  downstream result that already carries that key becomes `ProtocolError`, as the origin key does.
- Codes: `InvalidRequest`, `AuthorizationDenied`, `Busy`, `Timeout`, `ResourceLimitExceeded`, `MetadataChanged`,
  `ServerUnavailable`, `ProtocolError`, `DownstreamError`, `UnsupportedFeature`; for `run_code` only, also
  `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`, `VerificationFailed`,
  `WorkerTerminated`, `CleanupFailed`, `RuntimeError` and `Cancelled` ([§11.9](#119-the-run_code-host-result)).
- `Busy` is also the capacity refusal of [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection): no live
  place came free within 10 s. An H call gets the Gateway result `Busy` with `not_dispatched`, a run's `tools.describe` the Gateway
  `isError` result `Busy`, and a call relayed from a run is `not_dispatched` with `ServerUnavailable` (§11.6). It is also the
  admission refusal of §10.7, a JSON-RPC error on every route, and a `run_code` run that got no Worker in time
  ([§11.2](#112-process-chain-and-relay-transport)).
- A G result with `ResourceLimitExceeded` for a limit the Gateway enforces (the `run_code` Host response cap and the
  discovery limits) carries the Gateway-owned `codemode.limit` `{kind, observed}`; a core or Worker limit stays only in
  `codemode.run.error.limit` ([§11.9](#119-the-run_code-host-result)). H results do not carry `codemode.limit`.
- `call_state` applies to H tools/call only (states of [ipc-protocol §5](ipc-protocol.md#5-errors-and-result-status));
  discovery and `run_code` errors carry none. Nothing is retried automatically, read-only tools included.

| Cause | `call_state` |
|---|---|
| Refused before send start: decision, admission, input cap, closed latch, synth start or negotiation failure, capacity refusal | `not_dispatched` |
| Complete reply of any variant or JSON-RPC error received, including when presenting it fails (output cap, `forge`, additional-input or task reply, `UnsupportedFeature`) | `response_received` |
| After send start and before a complete response: deadline, receive cap, oversized reply, synth I/O violation or exit, `MetadataChanged`, Host cancellation | `outcome_unknown` (a cancel notification is sent to synth first when its connection is still open). A reply arriving later is discarded as `late` (§10.7) and does not change this state |

A cancel notification is never sent for an ID whose line was proved never handed off, and send, receipt and publication ordering follows [§12.9](#129-ordering-writers-receipts-and-cancellation) for both settings versions.


### 10.9 MCP generations and golden vectors

- The Gateway server's supported revisions are exactly `2026-07-28` and `2025-11-25` (the SDK default of five is overridden). Host and synth revisions are negotiated independently; contract tests cover all four combinations, running the Gateway in-process with a Host client fixed to each revision, against synth started normally and with `--legacy-only`. A downstream stdio link also accepts the older revisions rmcp 3.13 defines (2025-06-18, 2025-03-26, 2024-11-05) through the `Auto` lifecycle with its legacy fallback, mapped onto the 2025-11-25 adapter with the missing fields absent; the downstream unit test `older_stdio_revisions_negotiate` covers each with a scripted peer (no golden vector, no full matrix). Any other revision is a negotiation refusal. An HTTP link accepts 2026-07-28, 2025-11-25, 2025-06-18 and 2025-03-26 (never 2024-11-05, [§13.6](#136-negotiation-and-era)).
- Expected outputs are fixed golden vectors under `crates/codemode-gateway/tests/vectors/`: each is a Host request (or synth reply) with the exact expected Gateway output as JSON values. The `README.md` there pins the official MCP schema commit and the SHA-256 of the two schema files (the schema files are not copied), lists the differences between the two revisions that touch initialize or discovery, tools/list, tools/call, results, errors, cancellation and cache hints, and records the SHA-256 of each owner-approved vector. A test fails if a vector file differs from its recorded hash, and no test reads a vector before the owner has approved it.
- The vectors cover every §10.4 route, every §10.8 cause, every listed difference, absent versus null fields and the unsupported-revision refusal.
- The relay vectors are in `crates/codemode-protocol/tests/vectors/relay-v3/` ([§11.12](#1112-golden-vectors)); MCP vectors keep a `core` field for a scripted core peer, with `run_code` cases for both revisions.
- P4 changed the vectors that pinned a removed form or a changed rule (the client-name refusal, a whole-request discovery error for one failing server, the first-request start, relay version 1); the vectors README names them, and their new hashes need the owner's approval.
### 10.10 doctor

`codemode-gateway doctor [--host claude-code|codex]` prints one JSON object and makes no downstream connection, starts no registered server and makes no network connection; it starts one bounded child, the core's own `doctor --json` (below), and exits 0 except for bad arguments (exit 2, §10.3). Members: `root_found` (the install directory resolved) and `root_error` (`null` or `InstallDir`); `settings_path` (the absolute path of the settings file used or, when there is none, that would be used; `null` when `root_error` is set); `settings_valid` (true for the defaults of a missing file), `settings_error` (`null` or the closed name of [§12.2](#122-settings-origin-and-format-selection)) and `settings_detail` (`null` or the reason, byte-equal to the text after `settings invalid: ` on the `serve` line); with no install directory the file is not read and these three settings members are `null` or false; `host` (the `--host` value or `null`); `mode` (the effective mode, or `null` when no valid settings resolved); the environment hint result (`hint`: `contradiction`, `match` or `UNVERIFIED`, §10.3) and `nested_code_mode` (`"UNVERIFIED"` with `--host codex`, since doctor reads no Codex setting and Codex turns its code mode on by default, §1; otherwise true when the variable is `1` with effective mode G, else false); whether a
kill-on-close Job can be created and configured (doctor assigns no process to it, so whether `serve` can join it is
reported only through the records below); `servers` (the number of effective servers) and `servers_unresolved` (those with
an unresolved reference), both `null` without valid settings; the core executable present at its
[§11.2](#112-process-chain-and-relay-transport) path and not a link; `worker` (the same leaf check of `codemode-worker.exe` in the install directory); `version` (the Gateway's own `X.Y.Z`); `expected_version` (the version the pointer file `bin\current` names when valid in the installed case, else `null`, §10.3); `os` (the closed `osCheck` of the core's reply, `{"precheck":null|"os_too_old"|"arch_not_x64"|"os_unreadable","probe":"ready"|"skipped"|"MissingCapability"|"unavailable","hint":null|"install_latest_cumulative_update"}`, or `{"precheck":null,"probe":"unavailable","hint":null}` when the core cannot be run or its reply does not parse); rmcp version; supported
revisions; and, separately, the historical observation: the record of the requested label and mode (the file `<label>-<mode>.json`, newest write wins) when it is valid and its Host revision is not `none`, reported with its revisions, Job result, time and the record's client category (`observation.host`), or
`UNVERIFIED` when there is none. The time is the record's `time` field, the first publication of the process that wrote the file last (§10.11), not that process's last update; an observation is a negotiated snapshot and can belong to a process still running. doctor reads only files of the form `<label>-<mode>.json` in `<state root>\records\` (any label and mode of the closed sets), each
at most 16 KiB, not a link or reparse point, parsed against the §10.11 schema and carrying the label and mode of its own name; such a file that is not valid is skipped and only counted
as `invalid_records`, and no text from it is printed; a file of any other name, a temporary file included, is neither read nor counted. It creates and deletes nothing and reads only this location and the settings file. Its effective set follows §10.2 for its own environment (a valid `CLAUDE_PROJECT_DIR`, else its own valid working directory, whatever `--host` says; its mode follows its own `--host` value only), so the counts reflect doctor's own environment and working directory, which can differ from what a Host gives the Gateway; doctor reports no repository key or match. It resolves references only to count them and prints no server ID, command, URL, argument or value. Detecting a duplicate Host registration of the same server
([§7](#7-m2-design-inputs) item 11) is deferred to M4 and unresolved (the second-change disposition there). "Settings valid" is judged by the loader of [§12.2](#122-settings-origin-and-format-selection).

The core child (p5-distribution S4, S5): the core's own `codemode doctor --json` ([C-08](conformance.md#c-08): no Worker, no file written) is started from the install directory with the fixed default environment block of §10.6, a null stdin and a discarded stderr; its stdout is read to at most 64 KiB and the child is killed after 30 s. A start failure, a timeout, an over-cap reply, a reply that is not JSON or an `osCheck` with an unlisted name gives the `os` member `{"precheck":null,"probe":"unavailable","hint":null}`. The `osCheck` itself is computed in the core from host and probe facts only ([native-gate §2](native-gate.md#2-support-and-refusal)); the Gateway copies its closed names and nothing else. No `serve` or `run_code` path calls it.

### 10.11 Local records and the Host smoke

- With `record` true (the default of version 3), the Gateway keeps one JSON file of at most 16 KiB at
  `<state root>\records\<label>-<mode>.json` (label and mode as below), shared by every process of that label and mode, so the newest write wins; the content's `time` is taken once per process, at its first publication. It publishes a
  version whenever the content changes, starting with the first Host request it answers, and the final version at
  shutdown (§10.6). A Host may terminate the Gateway before or without closing stdin (the reviewed Codex source,
  rust-v0.175.0, does so on Windows); a hard termination leaves the last successfully published version, if any, which
  can omit changes from requests already answered. Each version is written to its own new temporary file `<name>.<pid>-<random>.tmp` (create-new) and renamed over the file;
  every attempt checks the directory chain (created when absent) and the target for links and reparse points; the target
  may be absent or a regular file any writer published. A process removes only a temporary file its own attempt created; a crashed writer's temporary file stays and `doctor` ignores it. Writes never run on
  the Host request path and never overlap; changes made during a write go into the next version, and a change from any
  producer (a handler, the guard, a late downstream reply, synth negotiation) leads to a later version. Counters contain
  the accounting events observed when the snapshot is taken: they may include requests still in progress and omit later
  changes. Fields, all from closed sets or validated forms: label (the Host from `--host` or the first client identity, else `default`, §10.2, §10.3), mode, `time` (UTC, `YYYY-MM-DDTHH:MM:SSZ`, whole seconds: this process's first publication), Host category
  (`claude-code`, `codex`, `other` or `absent`), client version when it matches `[0-9][0-9A-Za-z.+-]{0,31}` else
  `invalid`, negotiated Host and synth revisions (one of the two or `none`; the synth revision is the one negotiated by the first link that connected, and a revision outside the two is `none`), hint result, Job result, and counters per
  method (`initialize`, `ping`, `tools/list`, `tools/call`, `other`), per §10.8 code (the `run_code` codes of §11.9 included, and `CleanupFailed` once for a Worker whose end was not verified and that no run's answer says, [§11.11](#1111-records-doctor-and-the-nesting-diagnosis); nothing else from a run is recorded), of late replies and of tools left out as
  unexpressible (§10.4); a capacity refusal is counted under its §10.8 code, and background collection steps are not recorded (the steps of the session's first H `tools/list` belong to that request). Never arguments, results,
  descriptions, peer messages, environment values or raw client strings. A failed write
  prints one fixed stderr line, at most once per process, keeps the last good version and changes nothing else; later
  versions are still attempted. At shutdown, waiting for a write in progress and writing the final version share the
- No retention: the file name is the label and mode, so `records\` holds at most one record file per label and mode (the labels `claude-code`, `codex` and `default`, and the modes `G` and `H`), plus the temporary files of crashed writers. No process prunes or deletes record files, and `doctor` never deletes.
- Host smoke observations (negotiated revisions, client names, visible hints, and the Host output-limit behavior seen with the `medium` tool) are recorded in ignored evidence only, from session-scoped Host registrations under `.local/` (for Claude Code, `--settings <file>` carries the hint, since settings `env` overrides the launching shell) that never change global Host settings, using synthetic tools only. Nothing is claimed for unobserved Host and mode combinations. A client name or revision that contradicts §10.3 or §10.9 stops the work for a contract revision. The `run_code` Host smoke ([§11](#11-m2-second-change-run_code-relay-contract), [D-14](decisions.md#d-14) item 2) also records each Host's version and its observed shutdown behavior during and after a run, and any run lock left.

## 11. M2 second change: run_code relay contract

This section is the binding contract of the second M2 change as P3 and long-parallel-runs
([D-21](decisions.md#d-21)) amend it: in mode G, `run_code` runs JavaScript in a fresh runtime of a Native Worker,
verified at Ready and started by `codemode.exe` over a narrow versioned relay,
reaches the allowed tools of the registered servers through the Gateway's one Broker decision (§10.5), supports thin in-code discovery,
and returns an MCP result that preserves content. It settles the §7 items its disposition table assigns to the second
change. It grants no wider scope: the Worker's surface, caps and isolation are those of P0 and §11.5, and the servers
it reaches are those the user registered (§10.2).

Terms are those of §10.1. In addition: "core" is one `codemode.exe relay` process, which serves one Worker; "relay" is the
pipe pair between the Gateway and a core; "run" is one `run_code` request from acceptance to its Host response; "started"
is the relay frame of §11.3 that the core sends right before Start; "reserved ID" is the server ID of §11.6.

### 11.1 Execution scope and fixtures

- The relay admits any code that passes the validation of §11.3 and [run-code §2](run-code.md#2-execution-path): the frame
  form, the `announced` rules, code at most 64 KiB and code plus serialized input at most 1 MiB. The core holds no list of
  code and computes no hash of it; it never normalizes code. The code runs only in a fresh runtime of a Worker of the P0
  path, with its caps ([ipc-protocol §3](ipc-protocol.md#3-p0-limits)), and its only authority beyond the Worker is the Broker
  decision of each `tools.call` (§10.5). On this PC, generated code runs only in an owner-authorized Host smoke or use
  ([D-17](decisions.md#d-17) P3, AGENTS.md).
- The fixtures below are reviewed own code under `crates/codemode-cli/tests/fixtures/relay/` except `throw`, which is the
  existing [run-code §6](run-code.md#6-fixed-fixtures-and-expectations) file. They are test inputs with expectations, not
  an allow-list. None reads input, evaluates strings, builds code from tool output or dispatches input to code. Each relay
  fixture file is ASCII with English comments.

| ID | Content summary | Expected ExecutionResult (Native, settings allow `synth` tools `echo`, `blocks`, `fail`, `rpc-error`, `slow`) |
|---|---|---|
| `g-echo` | `tools.call("synth", "echo", {message: "synthetic"})` as the completion value | `completed`, `deferred`; value is JSON-equal to synth's echo result for those arguments; one call, `response_received`, route `tool`, 1 tool send |
| `g-blocks` | Calls `synth/blocks` and returns `tools.result(r.content)` (§11.5) | `completed`, `deferred`; output content equals synth's five blocks (types, order, annotations, `_meta`) JSON-equal; value `null` |
| `g-deny` | Catches each of `synth/annotated` (not allowed), `synth/nope`, `__codemode__/run_code` and `other/echo` and returns `[e.name, e.status, e.code]` per attempt | `completed`, `deferred`; value four times `["ToolCallError", "not_dispatched", "AuthorizationDenied"]`; calls 0–3 `not_dispatched`, route `none`, 0 sends |
| `g-errors` | `synth/fail` (returned, not thrown) and `synth/rpc-error` (caught) | `completed`, `deferred`; value `{"fail_is_error": true, "rpc": ["ToolCallError", "response_received", "RpcError", -32000]}`; both calls `response_received`, call 1 `rpc_error_code` -32000 |
| `g-discover` | `tools.search("echo")`, `tools.describe("synth", "echo")`, then `tools.call("synth", "echo", {message: "found"})` | `completed`, `deferred`; value `{"has_echo": true, "has_ts": true, "echoed": {"message": "found"}}`; call 0 route `discovery` with no metadata send (it reads the catalog), call 1 route `discovery` with at least 1 metadata send, call 2 route `tool` with 1 tool send |
| `g-slow` | `tools.call("synth", "slow", {})` | With `timeout_seconds` 5 (`slow` takes 7 s): `timed_out`, `deferred`; call 0 `cancel_requested`; Gateway downstream state `outcome_unknown`; Native shows one tool send, so no retry (`tool_sends` of call 0 in the run result), and zero late replies once synth's 7 s delay has passed (`late_replies` of the Gateway record). No Native output counts cancel notifications, and synth's rmcp discards the response of a request the client cancelled, so Native claims neither the cancel count nor a late-reply discard; the scripted tests `slow_times_out_and_is_cancelled_downstream` (real synth: one call, one cancel, no retry; `tests/budgets.rs`), `deadline_cancels_and_the_late_reply_is_discarded`, `receive_trip_after_send_cancels_once_and_the_reply_is_late` (`tests/downstream.rs`) and `host_cancel_then_late_reply` (`tests/results.rs`) cover them |
| `throw` | Existing run-code fixture | `failed`, `RuntimeError`, `deferred` |

  The fixtures that run several scripts at once (`g-shared` and the others) are
  [the G rows of conformance §10](conformance.md#relay-rows-g). When the core's probe finds a required capability missing, any code is `rejected`, `MissingCapability`, `Probed`, with no Worker.
- `codemode run-code --code FILE` keeps its current behavior. Its scope stays the 7 C-17 fixtures by procedure
  ([C-17](conformance.md#c-17)); the Gateway never invokes it.


### 11.2 Process chain and relay transport

**Cores and Workers.** One core serves one Worker. The numbers of scripts in one Worker and of Workers in one session are
in [ipc-protocol §3](ipc-protocol.md#3-p0-limits); the Gateway enforces both.

- Runs that have a place but no Worker yet form one queue in the order of their acceptance. The oldest goes to the oldest
  Ready core that takes new scripts and has a free place, so existing Workers fill first. A core with a written frame not
  yet flushed gets no new run.
- A new core starts only when the queued runs are more than the places of the cores now starting, fewer Workers live than
  a session may have, and fewer than 2 are starting. No core starts before the first run.
  In this count the free places of a Ready core whose written frame has not been flushed for less than 1 s are like
  those of a starting core; after that they no longer count, and the start is decided again at that moment.
- A Worker that does not become ready answers the oldest queued runs, as many as one Worker takes, with its error.
  Nothing was started for them and the start is not repeated for them.
- A run not written to a core 60 s after its acceptance gets `Busy` with one of these texts: "Busy: all 64 run_code places
  are taken. Nothing was started.", "Busy: all 8 Workers are full or finishing older scripts. Nothing was started." (every
  Worker place is taken and none takes it) or "Busy: no Worker was ready within 60 s. Nothing was started."
- A closing core still counts as one of the Workers, and so does a core whose exit is not confirmed. So the session's
  product of the two numbers is an upper bound: a closing Worker takes no new script, and if every Worker is closing, each
  kept by one long run, every new run is refused until one ends.
- A run that a `closing` core gives back never started. It goes back to the queue at its acceptance order, within the
  same 60 s.

**Launch and transport.**

- The Gateway starts each core, as its child, from `<install dir>\codemode.exe` (only its leaf is checked: a regular
  file, not a link or reparse point), with exactly one argument `relay`, cwd = the install directory, environment cleared
  except `SystemRoot`, stdin and stdout piped, stderr discarded. The core derives its state root from its own path and the
  Known Folders by the same rule ([native-gate §6](native-gate.md#6-creation-and-supervision)), so a core in the Gateway's
  directory reaches the same root as the Gateway; a missing core is a failed start with `VerificationFailed`. The Gateway
  reuses each link's connection across requests. As described in
  [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection), `spawn.rs` creates each child suspended
  with an explicit list of its three standard handles and resumes it only after the Job check passes.
- A core is created after the Gateway's self-Job assignment ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)),
  and must belong to that Job from creation. Its only limit is `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so the core's
  outer Job, the launcher and the Worker nest under it unchanged. If the self-Job is not in place,
  `run_code` is refused with `PolicyNotEnforceable` before any core starts. The Gateway never leaves, breaks away from
  or weakens an enclosing Job ([native-gate §2](native-gate.md#2-support-and-refusal)).
- An elevated core demotes itself as before ([native-gate §3](native-gate.md#3-host-token)); the
  demoted child inherits the relay pipes through its handle list. Console control events reach the core as in a shell.
- Transport: stdin and stdout of the core. Framing equals IPC: a 4-byte big-endian length, then strict UTF-8 JSON
  (duplicate keys, unknown fields and messages refused). The core writes nothing else to stdout.
- Seams: the Gateway starts a core through a launch seam like synth's `Launch` (an executable directory or in-memory
  pipes for tests). The core reaches the backend through the sandbox's shared-Worker seam.

### 11.3 Relay frames, phases, handshake and versioning

Each side defines these frames in its own code ([D-14](decisions.md#d-14) item 9): the core with the protocol crate, the
Gateway in `codemode-gateway` with serde. Shared golden vectors (§11.12) prove they agree. `relay_version` is 3; a frame
of any other version is refused. The relay writer and call-order rules are qualified by
[§12.9](#129-ordering-writers-receipts-and-cancellation) for both settings versions.

| Frame | Writer | Fields after `type` |
|---|---|---|
| `hello` | core, first | `relay_version` 3, `ipc_version` |
| `open` | Gateway, once | `relay_version` 3, `announced`; starts the Worker |
| `ready` | core, once | |
| `run` | Gateway | `run` (0, 1, 2 … with no gap), `code`, `input` (optional), `timeout_seconds` |
| `started` | core, right before Start | `run` |
| `tool_call` | core | `run`, `call_id`, `server_id`, `tool_id`, `arguments` |
| `tool_result` | Gateway | `run`, `call_id`, `outcome` (the IPC CallOutcome) |
| `cancel` | Gateway | `run`, `reason`: `user`, `deadline`, `shutdown`, `violation` |
| `result` | core | `run`, `execution`: `run_id`, `status`, `output`, `error`, `cleanup` (`deferred`), `calls` |
| `closing` | core, once | `reason`: `engine`, `unresponsive`, `age`, `cpu`, `idle`, `failed` |
| `stop` | Gateway, once | `reason`: `shutdown`, `violation` |
| `ended` | core, last | `cleanup` (`verified`, `failed`, `unknown`) of the Worker; `error`: ErrorBody or `null` |

- **Bounds.** A frame is at most 1 MiB + 64 KiB; `open` and `run` at most 1 MiB + 576 KiB. The frames of one run are at
  most 3 MiB in each direction, headers included; before its `result` a core leaves room for one full frame. `hello`,
  `open`, `ready`, `closing`, `stop` and `ended` count nowhere. All sizes are checked before allocation. A run has the
  calls of [ipc-protocol §3](ipc-protocol.md#3-p0-limits), `call_id` from 0 in order. One core has at most the scripts of
  that table without a `result`, not counting those it gives back.
- **Order.** `ended.error` is set when the core never wrote `ready` and is `null` otherwise: it is how a failed start or
  a refused `open` reaches the queued runs. A ready core writes `closing` before `ended` (not needed after `stop`);
  without `stop` every started run has its `result` first. After `closing` no frame speaks of a run without `started`, so
  a run given back never ran and no call is sent twice.
- **Crossing frames.** A `cancel` or `tool_result` that crosses its run's `result` is dropped; a call that crosses
  `cancel` or `stop` is not answered. A second `cancel` of a run, a reply for a call that is not open and any Gateway frame
  after `stop` are violations.
- **Results.** A `result` over the frame bound is written with the `message` of every `calls[].error` empty. `calls` lists
  every `tool_call` written for the run; a call still open is `cancel_requested` after a `cancel` and `outcome_unknown`
  otherwise. A `result` whose `cleanup` is not `deferred` is a violation.
- **Phases,** per core, as the Gateway sees them: from the first byte of `open` it assumes a Worker may exist; no run is
  written before `ready`. A bad core frame before `ready` (wrong or missing `relay_version`, malformed, oversize, out of
  order) terminates the core through its child handle: a failed start with `VerificationFailed`.
- **Core violation** after `ready`: the Gateway records it, sends `stop` `violation` once, reads and discards for at most
  12 s, then ends the core. Every run of that core without a result fails with `VerificationFailed`; a `result` that
  arrives after the `stop` only adds the account of its calls.
- **Gateway violation**, as the core sees it: it writes `closing` `failed`, a `failed` result with `VerificationFailed`
  for each started run without one (the others are given back), and `ended`.
- **Limits are not violations.** A limit that tool output or the core causes ends its own run: the core records it, sends
  the Worker `Cancel` and goes on. The Gateway never writes past a run's 3 MiB: a `tool_result` that would not fit ends
  that run only, with `ResourceLimitExceeded` `bridge_bytes` and a `cancel`, for which room is kept.
- **A broken relay.** A core that leaves a `cancel` unanswered for 10 s is ended. A core's output that ends cleanly
  without `ended` ends its runs at once. When a write to a core fails, the Gateway sends nothing more, reads on for at most
  12 s so that the core can finish its own cleanup, then ends it. A core that does not end holds up no other core.
- Core preamble: the `relay` entry runs the existing entry preamble (demotion when elevated, then `control::install`,
  which resolves the state root only to name `<root>\runs`), sends `hello`, then reads `open`. Until `open` has passed
  validation it makes no latch, probe, prepare or spawn call, runs no cleanup and writes no file.
- `ipc_version` is diagnostic only: the Gateway records it and compares nothing. The core's own envelope and Hello
  version checks of the Worker (§11.4) still refuse a mismatch before Start.
- `input`: absent in `run` means absent in `run_code`; it becomes Start's `input` (`null` when absent). The Worker
  exposes no input to scripts; it only counts toward the 1 MiB code-plus-input cap.
- `announced`: the explicit `allow` pairs of every effective server in server-ID order, then one server-wide pair
  `(server_id, "*")` for each effective server whose `allow` is omitted, then the two reserved pairs of §11.6; at most 4,098
  entries (64 servers × 64 `allow` entries + the two reserved pairs; the registry limits of §10.2 keep it there), in the
  Gateway and in the core, no duplicates, IDs within IPC rules; computed without a listing, start or send, and never from
  tools/list or a search result. A `tool_id` of exactly `*` is a server-wide pair; `*` as a `server_id` is refused, and a
  server-wide pair together with an exact pair of the same server in one frame is refused like a repeated pair. The core
  answers an `open` that breaks these rules with `ended` and the error. The wildcard is never a tool: `decide` denies
  `Tool(id, "*")` and settings refuse an `allow` entry `*`.
- The `open` frame's extra 512 KiB cover any announcement a valid settings file yields: per entry at most 29 bytes of JSON
  syntax and a 32-byte server ID, at most 4,098 entries, plus the tool names, which a 64 KiB settings file bounds to
  128 KiB after escaping (under 400 KiB in total); a unit test builds the largest such announcement and checks it. The core
  and the Gateway ship together and the installer checks their hashes.
- Run validation in the core is [run-code §2](run-code.md#2-execution-path): a `run` with a good number and bad content
  gets a `rejected` result and reaches no Worker; a bad or wrong number, or a `run` before `ready`, is a violation.
- Core per call: a pair that is neither announced nor covered by its server's `*` pair (the two reserved pairs stay exact)
  is refused by the core as `not_dispatched`, `AuthorizationDenied` with no relay frame (comparison only; it grants
  nothing). Otherwise the core marks the call forwarded (§11.6), sends `tool_call` and waits for the matching
  `tool_result` at most until the run deadline or a stop cause (§11.10). The core keeps its own caps.

### 11.4 Internal IPC version 3

[ipc-protocol](ipc-protocol.md) is at version 3 and owns the frames, the bodies (`McpToolResult`, `CallOutcome`,
`ErrorBody`, `ContentBlock`), the states of Workers and runs, the error codes and the limit values. A run has at most the
open calls of [ipc-protocol §3](ipc-protocol.md#3-p0-limits), in any order of their results; the reserved ID of §11.6
travels in ordinary ToolCall and ToolResult bodies.

This section owns the `limit` detail `{kind, observed}` of every `ResourceLimitExceeded` path. `observed` is a JSON integer
`0..2^53-1` in the unit given. A lower bound is labelled so and never presented as an exact size.

| Path | Layer and carrier | Code | `kind` | `observed` |
|---|---|---|---|---|
| Arguments whose JSON text is over 1 MiB, or the run's queued and sent ToolCall bytes, this frame included, over its output limit | Worker, refused call (no ToolCall sent or charged) | `ResourceLimitExceeded` | `argument_bytes` | the run's counted ToolCall bytes plus this frame's, or plus the length of a text over 1 MiB |
| 129th ToolCall | Worker, refused call, and the run fails | `ResourceLimitExceeded` | `tool_calls` | 129 |
| Bridge total over 1 MiB | core session, run error | `ResourceLimitExceeded` | `bridge_bytes` | bridge bytes including length headers and the refused ToolResult frame |
| Completion value whose JSON text is over 1 MiB, or a Result frame not encodable within its limits ("result not encodable") | Worker, run error sent instead of the Result | `ResourceLimitExceeded` | `worker_result_bytes` | length of the text, or encoded bytes of the refused Result frame |
| A console line that would take the run's console text and queued and sent ToolCall bytes, this line included, over its output limit | Worker, run error sent instead of the Result; the script cannot catch it | `ResourceLimitExceeded` | `worker_result_bytes` | the run's counted ToolCall bytes and console text plus this line's length |
| `content` or structured value of `tools.result` whose JSON text is over 1 MiB | Worker, thrown Error that the script can catch; the run goes on | `ResourceLimitExceeded` | `worker_result_bytes` | length of the text |
| Worker frame header over 1 MiB, a Worker of one run | core frame reader, run error | `ResourceLimitExceeded` | `worker_frame_bytes` | declared frame length (not received bytes) |
| Cumulative Worker stdout over 1 MiB, a Worker of one run, frame reader budget (a valid header whose declared cost exceeds the remaining budget) | core frame reader, run error | `ResourceLimitExceeded` | `worker_stdout_declared_bytes` | stdout bytes already read plus the refused frame's declared cost (4 + declared length): a declared budget charge, neither bytes the Worker wrote nor a lower bound of them |
| A run's output over 1 MiB (core session), or the stdout pump of a Worker of one run | core, run error | `ResourceLimitExceeded` | `worker_stdout_bytes` | bytes counted, including the frame or chunk that crossed: a lower bound of what the Worker wrote |
| Cumulative Worker stderr over 1 MiB, a Worker of one run (diagnostic pump) | core, run error | `ResourceLimitExceeded` | `worker_stderr_bytes` | bytes counted at the refusal, including the crossing chunk: a lower bound |
| Code over 64 KiB; code plus input over 1 MiB | core, `rejected` | `InvalidRequest` | `code_bytes`; `request_bytes` | bytes |
| Preparation deadline of a Worker | core, error of every run that waited for that Worker | `ResourceLimitExceeded` | `prepare_time` | milliseconds since the core's own validation; no proof that the full preparation time elapsed |
| JS heap | Worker, run error | `ResourceLimitExceeded` | `js_heap` | bytes the script's allocator had been asked to hold when the mark or the ceiling was passed, or when Windows refused a block |
| JS time | Worker, run error | `ResourceLimitExceeded` | `js_time` | milliseconds of CPU time of the script's thread when it was stopped |
| Worker CPU time | core, error of every open run of that Worker | `ResourceLimitExceeded` | `cpu_time` | milliseconds of user time of the Worker process |
| Downstream sends exhausted, tool call | Gateway, `not_dispatched` ErrorBody | `ResourceLimitExceeded` | `downstream_sends` | 161 for a run (sends made stay at most 160) |
| Downstream receive over 1 MiB, tool call | Gateway, `outcome_unknown` ErrorBody | `ResourceLimitExceeded` | `downstream_receive_bytes` | bytes read before the stop: a lower bound |
| One reply to a `tools/list` or `tools/call` over 1 MiB (§10.7) or over an HTTP size cap (§13.4) | Gateway, `outcome_unknown` ErrorBody, or discovery `codemode.limit` | `ResourceLimitExceeded` | `downstream_receive_bytes` | bytes read; over HTTP a lower bound |
| Discovery sends exhausted or receive over 1 MiB | Gateway result `codemode.limit` (§11.9) | `ResourceLimitExceeded` | `downstream_sends`; `downstream_receive_bytes` | as the two rows above |
| Host response over 1 MiB | Gateway result `codemode.limit` (§11.9) | `ResourceLimitExceeded` | `host_response_bytes` | serialized wire bytes of the response counted before the refusal |

The heap, time and CPU values and what happens to the other runs of a shared Worker are owned by
[ipc-protocol §1](ipc-protocol.md#1-run-state) and [§3](ipc-protocol.md#3-p0-limits). The pumps keep separate byte
counters, so the stdout and stderr rows stay distinct. The frame reader refuses on the declared cost before it allocates
or reads the body, and never reads a refused body to substantiate the number. Named paths without `limit`: engine
runtime or context creation failure (no cap was crossed, no measured claim); the Host input cap, which stays the
guard's existing refusal and is no tool result; relay frame and total caps, which are violations
(`VerificationFailed`), except the Gateway's own refusal of a ToolResult that would pass a run's cap (§11.3).

### 11.5 Worker JS surface and result conversion

[run-code §3](run-code.md#3-worker-js-surface-rquickjs) owns the JS surface: the globals `tools`, with `call`, `search`,
`describe`, `wait` (Promises) and `result` (synchronous), and `console`, when a run ends and how the completion value is serialized.
This section owns the thrown errors.

- `search(query, cursor)` calls the same native function as `call` with `("__codemode__", "search_tools", {query})`,
  adding `cursor` only when it is not `undefined`; `describe(server_id, tool_id)` calls it with
  `("__codemode__", "get_tool_definition", {server_id, tool_id})`.
- `response_received` with a result resolves to an object holding exactly the fields present: `content`,
  `structuredContent` (also `null`), `isError`, `_meta`. An `isError: true` result resolves; it does not reject.
- Error model ([D-14](decisions.md#d-14) item 6). Every other outcome rejects with an `Error` with own properties `name`,
  `message`, `status`, `code`, `detail`, and `limit` and `observed` whenever the body has a limit (always on the §11.4
  table paths):

| Outcome | `name` | `status` | `code` | `detail` |
|---|---|---|---|---|
| `not_dispatched` (Broker, core or Worker refusal) | `ToolCallError` | `not_dispatched` | ErrorCode name | `{stage, message}` |
| `response_received` with `rpc_error` | `ToolCallError` | `response_received` | `RpcError` | `{rpc_code, message}`, plus `data` when present |
| `response_received` with `error` | `ToolCallError` | `response_received` | ErrorCode name | `{stage, message}` |
| `outcome_unknown` | `ToolCallOutcomeUnknown` | `outcome_unknown` | ErrorCode name | `{stage, message}` |

  Worker-side refusals send no ToolCall: arguments that are not a plain object (`InvalidRequest`) and the
  `argument_bytes` path of §11.4. Nothing is retried.
- Result conversion: `tools.result(content, structured)` validates `content` against the closed block union of
  [ipc-protocol §4](ipc-protocol.md#4-message-bodies-and-correlation) (throwing `TypeError` otherwise) and returns a new
  frozen object that the Worker remembers by identity. A `content` or structured value
  whose JSON text is over 1 MiB throws the Error of a refused call with `limit` `worker_result_bytes` (§11.4). Only when
  the completion value is one of those objects does the Worker send `Result{output:{value: structured, or null when absent, content}}`. Any other completion value is
  serialized into `value` with `content: []` unless the run wrote console text, which is one text block before any
  `tools.result` content; no object is ever turned into blocks by its shape.
- The Worker gains no dependency (C-06).

### 11.6 Reserved discovery ID, routing, authorization and accounting

- The reserved server ID is `__codemode__` with exactly two tool IDs, `search_tools` and `get_tool_definition`. It is
  outside the settings name grammar `[a-z0-9-]{1,32}`, and the settings parser also refuses it by name, so a
  registration that collides is refused at start. The CLI Mock Broker denies both pairs (they are outside its catalog).
- Layer ownership. The core's `HostSession` owns the bridge-call state the Worker sees (the IPC call states and their
  counters). The Gateway owns downstream effects: sends, the §10.8 effect state of each tools/call and the ledger. The
  core never infers a downstream effect; it records the CallOutcome the Gateway reports, under one conservative rule for
  calls the run stops before a `tool_result` arrives (below). Only the Gateway may report `not_dispatched` for a
  forwarded call, and only when it started no downstream send for that call; after a send starts it reports a response,
  an `rpc_error`, the `response_received` error branch or `outcome_unknown`, never `not_dispatched`.
- Session transitions. The session has an internal `forwarded` state; `Broker` has `const FORWARDS: bool` (the
  Mock Broker `false`, the relay broker `true`), and `Sandbox::relay` calls `mark_forwarded` instead of
  `mark_dispatched` when it is `true`:

| Core event | Session transition | Worker sees |
|---|---|---|
| `authorize` false (not announced, exactly or by its server's `*` pair, or Mock Broker denial) | issued → `not_dispatched`, nothing forwarded | `ToolCallError`, `not_dispatched`, `AuthorizationDenied` |
| Relay broker writes `tool_call` | issued → `forwarded` | — |
| `tool_result` `not_dispatched` | `forwarded` → `not_dispatched` | `ToolCallError`, `not_dispatched`, its code |
| `tool_result` result, `rpc_error` or error branch | `forwarded` → `response_received` | result returned, or `ToolCallError` `response_received` |
| `tool_result` `outcome_unknown` | `forwarded` → `outcome_unknown` | `ToolCallOutcomeUnknown` |
| Run stops with a Worker Cancel while `forwarded` | `forwarded` → `cancel_requested` | — |
| Run stops without a Cancel while `forwarded` | `forwarded` → `outcome_unknown` | — |
| Mock Broker path | unchanged: `dispatched` before `dispatch`; a `dispatched` call still refuses a `not_dispatched` outcome | unchanged |

- Gateway dispatch of a relayed `tool_call` (`src/run.rs`). The calls of a run are dispatched concurrently, each in this
  order:
  1. a `call_id` out of order, or more open calls than a run may have (§11.3), is a relay violation;
  2. `(__codemode__, search_tools)` and `(__codemode__, get_tool_definition)` run the existing `tools.rs` `search` and
     `definition` helpers with the run's scope; those helpers call `decide` for every downstream target
     ([§10.5](#105-broker-decision)). The outcome is always `response_received` with
     the result as §10.4 defines (discovery mapping below);
  3. any other name under `__codemode__` is `not_dispatched`, `AuthorizationDenied`, with no send (the only discovery
     path that throws in the script);
  4. every other pair goes through `decide(Target::Tool)`; a denial is `not_dispatched`, `AuthorizationDenied`, same
     message for unknown and not allowed, with no send; an allowed call sends one downstream tools/call through
     `RequestScope::call_tool`.
  No parallel authorization function, internal-service registry, run-result cache or nested admission exists; catalog collection ([§12.7](#127-catalog-projection-and-metadata)) is a separate internal requester of the one admission, never nested inside a run's.
- Discovery mapping, separate from downstream tool calls. Each discovery result is the result §10.4 defines, without
  `resultType`, and reaches the Worker as `response_received`
  with that result, which the script receives as a returned value:

| Discovery event | Result | Ledger |
|---|---|---|
| Success | application JSON, its text block and `structuredContent` | metadata sends made |
| Invalid input (schema, cursor) | Gateway `isError` result, `InvalidRequest`; a search's refusal carries the message of [§10.4](#104-tools-per-mode) | 0 sends |
| `describe` of a target `decide` denies, or an unknown target | Gateway `isError` result, `AuthorizationDenied`, same text for both | 0 sends when `decide` denies |
| Metadata failure before a send (closed latch, synth start, sends exhausted) | Gateway `isError` result with its code | 0 sends |
| No live place within 10 s (`describe`) | Gateway `isError` result, `Busy` | 0 sends |
| Metadata failure after a send (`Timeout`, `MetadataChanged`, `ServerUnavailable`, `ProtocolError`, `DownstreamError`, `ResourceLimitExceeded`) | Gateway `isError` result with its code | the sends made, at least 1 |

  A discovery result with `ResourceLimitExceeded` carries the Gateway's `codemode.limit` (§11.4, §11.9) in both places.
  A search reads the catalog only and makes no send (no `metadata_sends`); a server without a `ready` entry leaves it a
  success, named in its `incomplete` object ([§10.4](#104-tools-per-mode)); only a failure of the request
  itself (a limit, the deadline, a trip) gives the error rows above for a search.
  Discovery sends count as `metadata_sends` only, never as `tool_sends`; no discovery outcome is `not_dispatched`
  except the unknown reserved name, which makes no send.
- Tool call outcomes on the Worker path follow the H states of [§10.8](#108-results-errors-and-effect-state):

| Gateway event | CallOutcome to the core |
|---|---|
| `decide` denial, unknown reserved name | `not_dispatched`, `AuthorizationDenied` |
| Sends exhausted, closed latch, synth start or negotiation failure, no live place within 10 s, deadline before send | `not_dispatched`, `ResourceLimitExceeded` (`limit: downstream_sends`), `ServerUnavailable` (also for the capacity refusal: the IPC's closed error set has no `Busy`), `ProtocolError` or `Timeout` |
| Complete tool result the core can carry | `response_received` with the result, JSON-equal except `resultType` removed and, once after a state loss, the `restarted` `_meta` key of [§10.8](#108-results-errors-and-effect-state) added |
| Complete tool result the core cannot carry (below) | `response_received` with `error` `UnsupportedFeature`, no result |
| Forged origin or `restarted` key; additional-input, task or undecodable reply | `response_received` with `error` `ProtocolError` or `UnsupportedFeature` |
| Downstream JSON-RPC error | `response_received` with `rpc_error`: same code, message `downstream error`, no `data` |
| After send start: deadline, receive cap, oversized reply, I/O violation or exit, `tools/list_changed` | `outcome_unknown` with `Timeout`, `ResourceLimitExceeded` (`limit: downstream_receive_bytes`), `ProtocolError` or `ServerUnavailable`, or `MetadataChanged`; a cancel notification goes to synth first when open |
| A call still queued for a `"parallel": false` link when its run stops or its deadline passes | `not_dispatched`, no send ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)) |
| Host cancellation or shutdown during a call | No `tool_result`; the Gateway sends `cancel` for the run, or `stop` to the core, and the core records `cancel_requested` |

- A complete reply the core cannot carry. After the forged-origin check and before the reply is relayed, the Gateway
  checks the JSON that the relay would send (the typed result serialized with `resultType` removed). A reply that fails
  the check becomes that call's `response_received` with `error` `UnsupportedFeature` and the usual fixed message, and
  nothing of it is relayed. The run continues as for any per-call error, with no relay violation, no `cancel{violation}` and
  no ledger change beyond the call's own state. The check mirrors what the core's parsers refuse, in three rules.
  1. The member set is closed to `content`, `structuredContent`, `isError` and `_meta`, with `isError` a boolean and
     `_meta` an object when present. The validator is a pure function over a `serde_json::Value`, and this rule is
     tested at that raw-JSON seam. On the integration path rmcp's typed result has already dropped any unknown
     top-level member of the downstream reply, and its serialization emits only these four, so the rule is the mirror of
     the core's parser and fails closed should a later rmcp version serialize another member. It does not reject an
     unknown member of the raw downstream reply, which would need interception before rmcp's typing.
  2. `content` passes the closed block union of §11.4: required
     strings, image and audio `data` in standard base64 with padding, and exactly one of `text` or `blob` for an
     embedded resource.
  3. The result, counting the result object itself as 1 and every nested array or object as one more, is at most 29
     containers deep. The core's parser allows 32 containers per frame, the relay frame wraps the result in 2 and the
     Worker ToolResult envelope in 3, so the Worker path (32 - 3 = 29) binds first. A result at depth 30 would pass the
     relay parse and fail when the core encodes it for the Worker. The walk is iterative. Size is not part of this rule,
     because the 1 MiB response cap sits below the relay frame cap.
  A reply the core can carry is relayed unchanged.

- Accounting, all in the one run: every discovery invocation is one core ToolCall (local and refused ones included);
  every downstream tools/list page and tools/call is one of the run's 160 downstream sends at send start, so one run
  makes at most 128 tool calls; every
  downstream byte counts in the run's 1 MiB receive budget, those of an oversized reply excepted (§10.7); every ToolResult frame the core writes counts in the 1 MiB
  bridge (the duplicated text and `structuredContent` and the framing included). No discovery call takes admission,
  starts a deadline or resets a counter. Runs share none of these counts.
- Ledger: the Gateway keeps per relayed call `route` (`tool` or `discovery`), `server_id`, `tool_id`,
  `metadata_sends`, `tool_sends` and `downstream_state` (the §10.8 state of its tools/call, absent for discovery).
  A call the core refused has route `none` and no sends.

### 11.7 TS declarations

- `tools.describe` results and `tools.search` items carry `ts`: a string generated by `src/ts.rs` from the tool's
  `input_schema` and `output_schema`, never placed in the `run_code` description and never evaluated or compiled.
- Search form (the `ts` of a search item): no JSDoc block, only `type Input = <T>;` and, when an output schema exists,
  one line feed and `type Output = <T>;`, with the mapping and limits below. Over 1,024 bytes (UTF-8), `ts` is the fixed
  text `/* declaration over 1 KiB: use tools.describe */`. The 16 KiB rule below stays for `tools.describe`.
- `tools.describe` form: a JSDoc block with the sanitized description, then `type Input = <T>;` and, when an output schema exists,
  `type Output = <T>;`. Mapping: `string`, `number` and `integer` (`number`), `boolean`, `null`; `array` with
  `items` (`T[]`); `object` with `properties` and `required` (optional `?`; `additionalProperties` adds
  `[key: string]: unknown`); `enum` and `const` of JSON scalars (literal unions); `anyOf` and `oneOf` (unions);
  anything else, `$ref` included, is `unknown`.
- Untrusted text: every description goes through the existing `sanitize` (control characters removed, 1,024
  characters with a marker), then `*/` becomes `*\/`; property names and literals are written as JSON string
  literals. Limits: nesting depth 8 and 64 properties per object (beyond either, that subtree is `unknown`), and 16 KiB
  in total; over the total, `ts` is the fixed text `/* declaration omitted: over 16 KiB */ type Input = unknown;`.

### 11.8 Budgets and the deadline composition

Values are those of [§3](#3-budgets), [ipc-protocol §3](ipc-protocol.md#3-p0-limits) and
[native-gate §6](native-gate.md#6-creation-and-supervision). `run_code` takes `timeout_seconds`, an integer 1 to 3600,
default 120 (T below); the Gateway and the core each refuse anything else.

| Segment | Bound | Enforced by | From |
|---|---|---|---|
| Host line receipt | 2 s | guard | first byte |
| Wait for a place and a Worker | 60 s | guard (place), Gateway (Worker) | acceptance |
| Preparation of a Worker (scan, probe, prepare, spawn, Worker identification, Hello, Ready) | 30 s | the core; the Gateway ends a start 2 s later, without `stop`, so the core decides first | the start's turn |
| `started` | 10 s | Gateway | `run` written |
| Run (all bridge and MCP waits, discovery included) | T | core from Start (deadline Cancel); Gateway downstream waits end at `started` + T | Start |
| Cancel answer | 1 s, then the script counts as not reacting | core | Cancel |
| Stop of a Worker, and the check after it | 5 s and 5 s | core | stop |
| Worker's own hard stop | 7,260 s | Worker | process start |
| Direct request | 40 s | Gateway | processing start |
| Host response write | 5 s | guard writer | queue |

- Backstops of one run, enforced by the Gateway: 10 s from `run` to `started`, `started` + T + 10 s, and 10 s from a
  `cancel`. At a backstop the core counts as broken: the Gateway ends it, and every run of it ends with `CleanupFailed`
  (§11.9). Its run lock stays and the judgement of [native-gate §6](native-gate.md#6-creation-and-supervision) decides.
- Host-visible worst case, from the first byte of the request line: 2 s line + 60 s wait + 10 s to `started` + T + 10 s +
  5 s write = T + 87 s for `run_code`, at most 3687 s; a direct request 2 + 5 + 40 + 5 = 52 s. The plugin entry sets the
  Hosts' tool timeout above it: `"timeout": 3720000` (milliseconds, Claude Code) and `"tool_timeout_sec": 3720` (Codex).
  The Host smoke observes the real figures; nothing assumes that a Host waits that long.
- Session-ending events (Host EOF, a guard fatal error, a Host write failure or timeout, Ctrl-C or Ctrl-Break to the
  Gateway): the Gateway cancels every downstream call and sends `stop` `shutdown` to every core at once. A core ends its
  Worker without Cancel frames, also during a start; a core that was never sent `open` is ended at once. A core has 12 s
  for its own end before the Gateway ends it; the rest is for its confirmed exit, the servers
  ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)), the record and the output. Bound: 16 s
  from the event, while the Gateway stays alive and runnable. A `result` that arrives is not sent to the Host (no request
  is answered after EOF), but its cleanup verdict is kept for the §11.11 counters. The Gateway handles only Ctrl-C and
  Ctrl-Break, through Tokio's `signal` feature (owner decision 2026-12-11); a console close, logoff or shutdown event and
  forced termination keep the default handling, which ends the process: the §11.10 Gateway-death path.
- The 16 s are the Gateway's own maximum, not a promise about the Host. A Host may end the Gateway's process tree or Job
  sooner: Codex 0.179.0 on Windows
  [terminates the server's Job at once](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/rmcp-client/src/stdio_server_launcher.rs),
  the MCP TypeScript SDK
  [closes stdin and kills after 2 s](https://github.com/modelcontextprotocol/typescript-sdk/blob/main/packages/client/src/client/stdio.ts),
  and no public source says what Claude Code does. Then the Jobs end every core, launcher and Worker, running scripts
  included, and the next start clears what is left ([native-gate §6](native-gate.md#6-creation-and-supervision)). The
  design does not shorten cleanup checks, detach a core, change Host settings or leave an enclosing Job to avoid this.
  The Host smoke records each Host's version and observed shutdown behavior; reading release notes or source is not a
  local result.
- Per run: Host input 1 MiB (guard), code 64 KiB and code plus input 1 MiB (core), the calls of
  [ipc-protocol §3](ipc-protocol.md#3-p0-limits), 160 downstream sends and 1 MiB downstream receive (Gateway scope), 1 MiB
  bridge and 1 MiB Worker output (core), 1 MiB Host response (Gateway) and the relay caps (§11.3). Each excess ends with an
  explicit error, never a truncated success; §11.4 lists the limit detail of each.
- `RequestScope` has `narrow(deadline)`, which only shortens: a run's scope starts with the sum of the bounds above and is
  narrowed to `started` + T when `started` arrives.
- `Broker::dispatch` in codemode-sandbox takes the remaining run time and returns `Option<CallOutcome>`; `None` means
  the call was abandoned by a stop, so `Sandbox::relay` records no completion and returns the timed-out outcome, and
  the stop cause of §11.10 (or the core's own deadline when no cause is recorded) selects the Cancel path. The Mock Broker
  always returns `Some`.

### 11.9 The `run_code` Host result

- Gateway checks before a run is queued for a Worker: the argument check of [§10.4](#104-tools-per-mode) (`code` a string,
  optional `input`, optional `timeout_seconds`; outside 1 to 3600 is `InvalidRequest`), the input cap and the self-Job
  (§11.2). `run_code` needs no grant ([§12.5](#125-the-decision)). Their refusals are the §10.8 Gateway results
  `{"codemode": {"error": <code>}}` with no `run` object.
- `Busy` has two forms. A run that got no place is refused by the guard with the JSON-RPC `Busy` error (§10.7). A run that
  got a place and no Worker is an `isError` result with the code `Busy` and the text of §11.2; nothing was started for it.
- With a `result` frame, `run` is `{run_id, status, cleanup, error?, calls}`: `error` is the ExecutionResult error
  (`{code, stage, message, limit?}`), and each `calls` entry is the core's `{call_id, state, rpc_error_code?, error?}`
  merged with the §11.6 ledger fields.
- The Host result of a run with a `result` frame or a `run` object. Terms:
  - **good run**: status `completed`, cleanup `verified` or `deferred`, an output, and every `calls` entry has state
    `response_received` with neither `rpc_error_code` nor `error` (no calls at all is good). A downstream `isError: true`
    result is a received result.
  - **problem run**: the same, except that at least one entry is refused (`not_dispatched`), failed (`rpc_error_code` or
    `error`) or has an unknown outcome (`outcome_unknown`, `cancel_requested`).
  - **failed run**: every other ExecutionResult, and a run without a `result` that has a `run` object (below).

  V is `output.value` after the copy removal below. The explicit form is an output with non-empty `content`: console
  text, a completion value made by `tools.result` with non-empty `content` (§11.5), or both. `deferred` is the run's
  success and no claim about the Worker's end, which comes later (§11.10).

  | Run | `isError` | `structuredContent` | `content` | `_meta` |
  |---|---|---|---|---|
  | good | absent | `{"value": V}` | one text block: the compact JSON of `structuredContent` | the origin key and `"io.github.wotjr1649.local-codemode/run": run` |
  | problem | absent | `{"value": V, "codemode": {"run": run}}`, plus `codemode.message` when the message rule below gives a problem run one (row 6, the closing sentence or both) | one text block: the compact JSON of `structuredContent` | the origin key |
  | good or problem, explicit form | absent | absent | `output.content`, then, unless the object the row above would hold is exactly `{"value": null}`, one text block with that object's compact JSON | as the row above |
  | failed | `true` | `{"codemode": {"error": <code>, "message": <codemode.message>, "run": run}}`, plus `codemode.limit` where set below | one text block: the three lines of this section, the first line `codemode.message` in place of the code's fixed message | the origin key |
  | Gateway refusal without `run` (schema, input cap, self-Job, `Busy`, `Cancelled`, a failed Worker start) | `true` | unchanged (§10.8) | unchanged | unchanged |

- Copy removal (nothing reaches the model twice): in V, for each object that has a `structuredContent` member that is not `null` and a `content` member that is an array, every element of that array that is an object with exactly the members `type` (`"text"`) and `text` (a string) whose text parses as strict JSON (one value, no duplicate member) equal to that `structuredContent` and writes each of its numbers as the f64 it parses to prints (at most 17 significant digits, zeros at either end not counted, the same digits as that f64's shortest form or as its correctly rounded form of that length) is removed from the array. So a text leaves only when the value shows the model all it says, and a copy written with more than 17 significant digits stays. The Gateway's `serde_json` has the feature `float_roundtrip`, because without it the float parse can be one unit off in the last place (`0.9149486631096431` reads as `0.9149486631096432`): that alters such numbers in every result that passes the Gateway and lets the copy check, which parses the text with the same error, drop the correct text beside the altered value. Nothing else changes: other blocks, the order of the rest, every other member and every other value stay, and `1` and `1.0` count as different. The walk is iterative and visits each container of V once (V is at most 1 MiB, so at most 1 MiB of text is parsed). It applies to the Host result of the run, the explicit form's value included, and in the Worker to console text, compared as the protocol's `Json` compares ([run-code §3](run-code.md#3-worker-js-surface-rquickjs)); never to what the script reads, the relay, the ledger or the bridge accounting.
- `codemode.message` of a failed run is the first row below that applies, else the fixed message of its code (§10.8). After
  it, separated by one space, comes the closing sentence
  `Calls with tool_sends 1 ran or may have run: check them before you run again.` when at least one `calls` entry has
  `tool_sends` 1 or more. A problem run carries row 6 when it applies, then the closing sentence when at least one entry
  has an unknown outcome (`outcome_unknown`) or a cancelled call (`cancel_requested`); either alone when only it applies,
  and no message when neither does. Each text is a fixed ASCII string of the Gateway. Only row 5 reads script-controlled
  text, and all it can do is add its fixed hint.

  | Row | Applies when | `codemode.message` |
  |---|---|---|
  | 1 | the code is `Timeout` | `The run passed timeout_seconds (default 120, at most 3600) and its result is lost.` |
  | 2 | `run.error.limit.kind` is `tool_calls` | `The run stopped at its 129th tool call (at most 128 a run): do the rest in a new run.` |
  | 3 | `run.error.limit.kind` is `worker_result_bytes`, or `codemode.limit.kind` is `host_response_bytes` | `The result is over the 1 MiB limit and is lost. Return less: your answer and a short sample.` |
  | 4 | `run.error.limit.kind` or `codemode.limit.kind` is `bridge_bytes` | `The replies to this run's calls passed the run's limit together and the run stopped. Fetch less in one run.` |
  | 5 | the code is `RuntimeError` and `run.error.message` contains `setTimeout`, `setInterval` or `setImmediate` | `There are no timers in a run: use await tools.wait(ms).` |
  | 6 | a `calls` entry has `error.code` `AuthorizationDenied` | `A tool call was refused: the tool is unknown or not allowed. Find the allowed tools with tools.search(query).` |

- Every other ExecutionResult: `isError: true`; one text block of up to three lines, `<codemode.message>`,
  `error: <code> at <stage>: <message>` and `cleanup: <cleanup>`, joined by a newline with none at the end, where
  `<code>`, `<stage>`, `<message>` and `<cleanup>` are `run.error` and `run.cleanup` as the core reported them: the
  `error:` line is left out without `run.error` and `: <message>` when it is empty, and each value goes through the
  existing `sanitize` (control characters removed, 1,024 characters at most, §11.7) and has each newline, U+2028 and
  U+2029 replaced by a space, so a script cannot add or imitate a line. The first line is the Gateway's verdict and the
  other two are the core's report, which the Gateway does not rewrite (a Gateway override such as `CleanupFailed` can
  sit above a `cleanup` line that says otherwise). The message is script-controlled text, untrusted data for the Host's
  model. A Gateway result with no `run` object keeps the fixed message alone. `structuredContent` =
  `{"codemode": {"error": <code>, "message": <codemode.message>, "run": run}}`; `_meta` = the origin key. The code is `error.code` when present, else
  `Timeout` for `timed_out` and `Cancelled` for `cancelled`. No output is shown on failure
  ([ipc-protocol §4](ipc-protocol.md#4-message-bodies-and-correlation)). Claude Code 2.1.358 gives the model only the text
  block of an `isError` result, so the `run` object, `tool_sends` included, does not reach the model there; Codex sends
  `structuredContent`.
- Gateway-owned limit detail: a Gateway result with `ResourceLimitExceeded` carries `codemode.limit` =
  `{kind, observed}` with exactly those two fields, `kind` from the Gateway rows of §11.4 and `observed` a JSON integer
  `0..2^53-1`. It is the Gateway's field, separate from the core's `run.error`, which it never sets or overwrites. It
  appears in `run_code` results and in the in-code discovery results;
  H mode results do not carry it.
- A response over 1 MiB becomes the failure form with `ResourceLimitExceeded`, `codemode.limit`
  `host_response_bytes`, its `codemode.message`, and the same `run` without value or content; a completed run keeps `run.error` absent. All blocks
  of the §11.4 union are expressible in both Host revisions; `structuredContent` is an object whenever present.
- A run without a `result`:
  - never sent to a core: the Gateway's own result without `run` (`Busy`, `Cancelled`, or the error of the failed Worker
    start that held it);
  - sent, and the core's end came instead: `isError` with `run` =
    `{run_id: null, status: "failed", cleanup: "unknown", error: null, calls}`, the calls from the ledger. The code is
    `VerificationFailed` after a relay violation, `Cancelled` at a session stop whose Worker end was `verified`, else
    `CleanupFailed`.
- The Gateway closed code list ([§10.8](#108-results-errors-and-effect-state)) adds, for
  `run_code` only: `UnsupportedHost`, `MissingCapability`, `PolicyNotEnforceable`, `IsolationSetupFailed`,
  `VerificationFailed`, `WorkerTerminated`, `CleanupFailed`, `RuntimeError` and `Cancelled`, each with a fixed
  message. `run_code` errors carry no `call_state`.
- G lists `run_code` alone; H never lists it.

### 11.10 Lifecycle, stop causes and the run lock

**Run lock.** [native-gate §6](native-gate.md#6-creation-and-supervision) owns the relay core's run lock, its process
record and the judgement, and [native-gate §9](native-gate.md#9-implementation-and-preservation) the owner recovery, which
both READMEs repeat. In short: there is one lock per Worker, and no new run starts while a process of an ended core's run
may live. The relay core writes no main lock and no close lock. A shared Worker's end is checked after its runs have
their results, so a run says `cleanup: deferred`; an end that is not `verified` keeps the lock and is counted (§11.11).

**Stop causes.** A `cancel` stops its one run; the other runs of the Worker go on. `stop`, the end of input, a failed
write and a relay violation end the Worker and every run of it. For those the core's relay reader thread records a typed
cause and then calls `control::request_cancel`, which sets a relay-stop flag that `enter(Starting | Running)` refuses
exactly like a console signal and sets the existing event so blocked waits wake. `signalled()` and `exit_if_signalled`
stay console-only, so ordinary Ctrl-C keeps its behavior and exit code. A protocol cause is recorded before the stop
sequence begins. Precedence: `violation` overrides; otherwise the first recorded cause of the run wins; the core's own
deadline applies only when no cause was recorded.

| Cause | Source | Scope | Final status and error |
|---|---|---|---|
| `user` | `cancel{user}`: Host cancel, or a ToolResult that would pass the run's caps (§11.3) | the run | `cancelled`, or the recorded limit error |
| `shutdown` | `cancel{shutdown}` for its run; `stop{shutdown}`, or relay EOF or read error | the run; the Worker | `cancelled` |
| `violation` | `stop{violation}`, or a malformed or unexpected Gateway frame | the Worker | `failed`, `VerificationFailed` |
| deadline | core clock, T from Start | the run | `timed_out` |
| console signal | console handler | the Worker | `cancelled` |

**Events.**

| Event | Rule |
|---|---|
| Host cancel of a run | A run not yet written to a core leaves the queue; nothing was started. Else the Gateway abandons its downstream calls (§10.8) and sends `cancel{user}` once; no Host response is sent and the places are freed |
| Host EOF or another session-ending event | The §11.8 sequence |
| Gateway death | The self-Job ends the cores; each core's kill-on-close outer Job ends its launcher and Worker; a run lock remains when a Worker may have existed |
| A Worker does not become ready | The 8 oldest queued runs get the start's error; nothing was started for them and the start is not repeated for them |
| A core is lost after `open` | Its unanswered runs fail (§11.9); other cores go on |
| Relay violation by a core | That core is told `stop{violation}` (after `ready`) or ended (before it); only its runs fail |
| Nesting failure | The core refuses before payload (`IsolationSetupFailed` or `PolicyNotEnforceable`); a missing self-Job refuses before any core start (§11.2) |

Downstream unknown states stay `outcome_unknown` without retry in every row.

### 11.11 Records, doctor and the nesting diagnosis

- Records ([§10.11](#1011-local-records-and-the-host-smoke)): the per-code counters include the
  §11.9 codes; a Worker whose end was not verified, and that no run's answer says, adds one `CleanupFailed`. Nothing else
  from a run (no code, value, ledger or run ID) is recorded.
- doctor ([§10.10](#1010-doctor)) also reports whether the core executable is present at the §11.2 path
  and not a link. The core's `codemode doctor --json` reports each run lock's owner state (`live`, `ended`, `unproven`,
  [native-gate §9](native-gate.md#9-implementation-and-preservation)). doctor starts that one bounded child (§10.10) and
  makes no downstream connection.
- Nesting diagnosis ([§7](#7-m2-design-inputs) item 1): the start hint check warns on stderr for G with
  `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` and proceeds, and doctor reports the hint result and `nested_code_mode` ([§10.3](#103-start-mode-hints-and-host-identity), [§10.10](#1010-doctor)).
  With `--host codex` it is `UNVERIFIED` (§10.10); a default Codex session is nested (§1). A `run_code` call is never refused on a
  per-request guess; runs in a session whose hint is not `match` are left out of G claims
  ([§1](#1-execution-modes)).

### 11.12 Golden vectors

- Relay vectors: `crates/codemode-protocol/tests/vectors/relay-v3/`, each a sequence of relay frames with direction and
  the expected verdict of each side; its README states the frames, the readings and the list. `limits.json` holds the two
  numbers of scripts per Worker and Workers per session. The core's relay tests and the Gateway's `tests/relay.rs` read the
  same files.
- MCP vectors have a `core` field (a scripted core peer, like the scripted synth peer) and hold `run_code` cases for both
  Host revisions against normal and `--legacy-only` synth: success with a value, explicit blocks, every §11.9 failure
  form, the in-code discovery results, and `ts`.
- The vectors READMEs record the SHA-256 of each file; changed and new files need the owner's approval, as
  [§10.9](#109-mcp-generations-and-golden-vectors) requires.

## 12. M3: exact synthetic authorization contract

This section is the binding contract of the M3 change as P4 amends it: a common settings loader, one typed permission decision at every effect boundary, and the ordering of sends, receipts and cancellation. P4 ([D-17](decisions.md#d-17)) replaced the exact synthetic grants of settings version 2 by the registry of settings version 3, in which registration is the grant; the section numbers and headings stay for their links. It settles the [§2](#2-server-registration-and-authorization) intersection rule as that decision and the N-10 inputs of §8. It records no result. [N-10](#n-10) stays unproved until each row of [conformance §8](conformance.md#8-n-10-synthetic-authorization-matrix) is met with its own independent evidence.

### 12.1 Scope, precedence and versions

- Precedence: where this section and §10 or §11 differ, this section binds. That covers the settings load and refusals (§12.2), the registry and its decision (§12.3–§12.5) and the send, receipt, cancellation and publication ordering of §12.9. Everything else in §10 and §11 stands, with its caps, error forms, fixed fixtures and golden vectors. The settings version is independent of the MCP revisions of §10.9, and neither selects the other.
- Unchanged by M3: the standalone Mock Broker, the relay and IPC wire contracts, the core's validation, the Worker, the synth catalog and executable, the Job, the fixed mode of a start and the local records format.
- The settings version is 3 ([§10.2](#102-settings-profiles-and-registration)), its Host entry selected by `--host` or by the first client identity; versions 1 and 2, their profiles and `--profile` were removed in P4. A start has no profile or expected Host, only the label, the effective mode and the registry snapshot. The registry snapshot is frozen before any stdio is read; the label and the mode are frozen at the Host's first client identity (§10.3), or at start with `--host`, and none of them changes in a process.

### 12.2 Settings origin and format selection

- Commands: exactly the forms of §10.3 (`serve` or `doctor` with at most one `--host claude-code|codex`, `setup`, `version`, `claude`, `codex` with its words). No other launch form, argument, environment variable or working directory (other than the repository-key sources of §10.2), second file, project content, tool output or `serverInfo` selects a policy, a version or a server, and the pointer file `bin\current` selects none. The one input on stdio that selects anything is the first client identity, and only among the Host entries the user wrote (§10.3).
- Origin and order, for both commands and every version:
  1. The origin is one fixed path: `<state root>\settings.json`, where the state root comes from the running executable's install directory by the pure rule of [§10.2](#102-settings-profiles-and-registration). No marker file, environment variable or working directory is read; the two Known Folders are read only for the installed case of that rule.
  2. One capped plain read (at most 64 KiB, with a one-byte oversize probe) with ordinary file calls, skipping one leading UTF-8 byte-order mark. No owner, DACL, volume, link, file-ID or handle-holding check applies to the file or its directories, and nothing is retried. A missing file (`NotFound`) means the built-in defaults, which equal `{"version":3}`.
  3. Parse the bytes once with the strict visitor (UTF-8, one complete object, exact fields and types, unique decoded names at every depth) and check the required top-level integer `version`: only 3 is accepted. A signed, fractional, exponential, string, Boolean or null selector, any other number (1 and 2 included) or a missing selector refuses the start.
- Every refusal writes exactly one stderr line `codemode-gateway: settings invalid: <reason>`, nothing on stdout, and exits 2. The names are closed and each reason is built from a fixed template, a parser position (`line L column C`) or a member path (`$` is the file's object, `$.a.b` a member, and a dynamic key (a server ID, an `env` or header name, a repository key) is written `*`, for example `wrong type at $.servers.*.args`); a reason never prints a value, a key, a command, a URL, an argument or an operating-system message:

| Name | Reason |
|---|---|
| `SettingsUnreadable` | `cannot read the file` (a directory at the path, a permission or an I/O error; a missing file is not this case) |
| `SettingsTooLarge` | `file is larger than 65536 bytes` |
| `SettingsMalformed` | `not valid JSON at line L column C` |
| `SettingsDuplicate` | `duplicate member at line L column C` (the parser's position where the duplicate was detected), or `duplicate member at <path>` for a repeated server ID, `allow` entry, `env` or header name, or repository key under the comparisons of §10.2 |
| `SettingsInvalid` | `missing member at <path>`, `unknown member in <path>` (the parent object; the key is not printed), `wrong type at <path>`, `unsupported value at <path>`, `value out of range at <path>` (a registry limit), `unsupported version at $.version` |

- Every scope and registration, effective or not, is validated before an immutable process snapshot is built. A change needs a deliberate new launch. No file watcher, reload or merged source exists. Editing the file does not revoke a running snapshot; to withdraw a server, stop its session and start a new process.
- The threat model of [D-17](decisions.md#d-17) leaves other local accounts out of scope, so the file's location and rights are not proven; repositories, MCP servers, tool output and generated code cannot register a server or reach the file's meaning, because only the user settings register servers ([R-08](product.md#r-08)).
- `doctor` uses the same loader, never launches a peer, never authenticates and prints no server ID, command, URL, argument or value of the file; it resolves references only to count them, and its settings members carry the closed name and the same reason ([§10.10](#1010-doctor)).

### 12.3 Version 1 compatibility and version 2

- Versions 1 and 2 are removed (P4, [D-17](decisions.md#d-17)): their parsers, profiles, the exact synthetic and Learn grant tables and `--profile` no longer exist, and a file with `version` 1 or 2 is refused as an unsupported version (§12.2). Nothing migrates: a version 3 file without the registry members is exactly the P1 form.
- The registry of version 3 is [§10.2](#102-settings-profiles-and-registration): server entries globally and per repository path, each with a transport and an optional `allow` of tool names. Registration is the grant (§12.5): there is no grant ID, no argument tuple and no intersection of layers; an `allow` entry `*`, a duplicate entry, an unknown member and the reserved discovery ID invalidate the whole file. Identifiers compare by exact UTF-8 string equality, except that repository keys, `env` names and header names compare case-insensitively as §10.2 and §13.1 state.

### 12.4 Launch trust, profile and hint authority

- The trusted operator fixes the executable, the argument vector including the one `--host` value and both stdio endpoints in user-controlled launch settings. Neither a `--host` value, a client name, a version nor a matching hint authenticates a caller, and a party that controls the launch as the same user can select any Host entry, and any repository scope its environment or working directory names. No separation from such a party is claimed. A client name that matches the map of §10.3 selects only among the Host entries the user wrote, and a name never refuses, registers or authorizes anything. The repository key selects only among the scopes the user registered: a wrong key selects another registered scope or the global servers alone, never an unregistered server; a Codex entry that sets `cwd` changes its key when no valid `CLAUDE_PROJECT_DIR` is present (§10.2).
- A project-controlled launch (a project-selected argument, an unknown source or an unverified endpoint) is ineligible for deployment and for N-10 evidence. Provenance is never inferred from argv; launch control is recorded separately in the evidence ([conformance §8](conformance.md#8-n-10-synthetic-authorization-matrix)).
- Hints keep the rules of §10.3: a definite environment contradiction is one stderr warning, no client name is expected or refused, and the record's category counts it; an `initialize` without a well-formed client identity is refused by the guard. Optional unknown hints proceed as UNVERIFIED with no new grant. Client metadata, application versions, script approval, a discovered tool, earlier output and an announcement never authorize a later call.

### 12.5 The decision

- One policy function decides on typed operation inputs and an immutable session: `decide(&Registration, &Principal, Target)`, where `Principal` is the mode alone, denial first. The selected Host, mode, protocol context, server binding, connection generation, current request and optional run identity stay inside the Gateway. No permission flag, rule string, SDK metadata or cancellation identity supplied by a peer is an authority.

| Target | Allowed when |
|---|---|
| `Run` | no arguments and the mode is G |
| `Server(id)` | `id` is effective and its `allow` is not `[]` |
| `Tool(id, tool)` | `id` is effective, `tool` is not `*`, and its `allow` is omitted or contains `tool` |

- Registration is the grant: the registration holds, per effective server, its transport and its `allow` (omitted or a set), and nothing else decides. Arguments never take part in a permission; the 1 MiB input cap and the object-argument rule stay. A listing never adds a grant: `tools/list` only enumerates, and a tool an omitted `allow` permits that the server does not list is still decided (the server refuses it). A denial gives the existing indistinguishable `AuthorizationDenied` or unknown-tool result with no downstream message.
- The same decision covers startup eligibility, negotiation, list pages, visibility, definitions, invocation and owned cancellation; a denial at any of them wins. With no allowed server there is no start, no list and no downstream traffic. A server whose references do not resolve or whose start fails is registered and decided as above; it is unavailable (`ServerUnavailable`) at the point of use, never silently dropped. Read-only annotations, descriptions, a Host permission prompt, a server's claimed name, project files, tool output, a previous response, the Worker's requests and the core's announced pair list add no authority.
- **Run entry.** The G entry `run_code` needs no grant: mode G alone permits it, and H has no `run_code`. A well-formed G request (the §11.9 checks) joins the Worker queue of §11.2; the core decides admission by §11.1 and the Broker decides each tool call by this one function. It cannot start a server, discover or reach a tool effect by itself: with no allowed server only the two reserved discovery pairs are announced and no downstream permission exists. The registration is the only permission a script has.
- **Identity.** The Gateway holds no accounts, tenants or audiences; its only credential material is the environment and header values the user registers (§10.2). For tests only, a typed supplier inside the test build binds one principal, tenant, server, audience, tool, operation, target identity and generation together; a distinct server with the same tool name, or a mismatched or missing proof, cannot consume a decision. These labels are closed in-memory values, are excluded from production inputs and shipped builds, and prove the policy contract, not a real server's path, OAuth or account enforcement.
- **Target.** A simulated target is an immutable identity plus generation. A decision authorizes and consumes the same binding; a changed identity, link, alias, case ambiguity, unexpected destination or unavailable inspection withholds the effect. A lexical match or a later return to the same name never suffices.

### 12.6 Routes and effect boundaries

Each row needs its decision before its effect, and an expected denial alone never proves a working path: the positive counterpart runs through the same route.

| Operation | Required decision before effect | Observable |
|---|---|---|
| Registration and Host | Settings load (§12.2), strict settings, the effective set, Host, mode and hint checks | Refusal before any child, negotiation or tool traffic |
| Start or reuse a link | `Server` allowed for that server, its resolved entry, the Job (stdio) and the start rules of §10.6 | A start only on need (a call, a definition lookup or a collection step), at most 8 links live, 3 failed starts or unrequested exits since a link's last normal stop close it for the process, none after a violation or a negotiation refusal; a `run_code` that makes no downstream call starts nothing, and a search or an H list after the first starts nothing |
| Negotiate | The startup decision, permitted phase, live deadline and budget | Each attempt is accounted; negotiation never changes policy |
| Authenticate | No credentials exist; test identities follow §12.5 | No authentication exchange in the shipped Gateway |
| G public list | Fixed G surface | Exactly the three wrappers of §10.4; listing grants no right to invoke |
| G search, H list | The catalog entries of allowed servers (`Server` before every collection page), then allowed tool and compatible presentation | No hidden entry, count, cursor or schema; a server without a `ready` entry is left out (named in G search, §10.4) |
| G definition | Authorized pair before metadata lookup, and the same projection at publication | Denied or unknown gives the existing indistinguishable denial, no metadata send on a policy denial |
| G run entry | Fixed mode (no grant), original input, Job and readiness | Denial gives `AuthorizationDenied` with no core |
| Core create, resume, first `run` handoff | The same G permission, run owner, stop and deadline, rechecked at each §12.9 boundary | Creates, resumes, handed-off bytes and waits are counted independently |
| Announce to core | Explicit `allow` pairs, one `*` pair per server whose `allow` is omitted, then the two reserved discovery pairs | No labels on the wire; an announcement is no authority |
| In-code discovery | Current owned run, reserved pair, same search or definition decision | Existing discovery mapping and accounting of §11.6; unknown reserved names never dispatch |
| Relayed tool | Current owned run and call, `Tool` allowed | Denial before send is `not_dispatched` with `AuthorizationDenied`; a pair blocked in the core is never forwarded |
| H direct call | The exact H name split at its first `__`, `Tool` allowed, live session | An unauthorized well-formed request and an unknown tool give the same `-32602` unknown-tool error, with no downstream effect |
| Final send or cancel | §12.9, including inside the asynchronous writer | No duplicate effect, stale owner or new authority at the queue boundary |
| Publish a result | The same owner and the §12.9 final check at the Host or relay writer | An unpublished success can be suppressed or replaced; a committed frame is never retracted |
| Resources, prompts, unknown methods | Existing non-support | No capability advertised, no forwarding |

- Strict decoding of the original bytes applies to the settings and to authorization-bearing Host, relay and downstream messages, including nested duplicate decoded names; ambiguity is rejected before conversion to a map. A malformed Host envelope follows the existing guard path, a malformed relay frame is a relay violation, and a malformed downstream line closes the link and keeps any send already started. A malformed argument is distinct from an unauthorized well-formed operation: for H, a structurally invalid argument keeps the existing invalid-argument error, and arguments never take part in the decision. Raw byte, depth and admission limits apply to the original messages. No peer scope marker survives ingress.
- For a registered HTTP server the rows above read as [§13.2](#132-broker) states: *Start or reuse* dials the registered endpoint (no child or Job). No route reaches a network connection except through the peer of §13.4, and a denial of any of them has zero connections.

### 12.7 Catalog, projection and metadata

- Projection (P4): published tool metadata is the existing `host_tool` form for every server: the name, a description and title sanitized and cut at 1,024 characters, the input schema as the server listed it, and for 2025-11-25 Hosts the output schema; no annotations, icons or `_meta`. No compiled catalog or descriptor exists. A tool the server lists that cannot be projected (a duplicate name in one listing, a non-object input schema, `x-mcp-header` in an HTTP server's input schema, a definition the Host revision cannot express) is left out and counted, and the server's other tools are published; nothing closes the link. Filter by the decision before matching, counting, sorting or building a cursor, never read annotations, result links or text as destinations, keep the page size of 20 and the private zero-TTL hints, and cache nothing across requests except the catalog below. Generate TS only from the published schema under the original caps.
- A direct H or relay call acquires no permission from a list and needs no prior lookup; its authority is the registration and the current decision.
- A `tools/list_changed` ends only the requests with an operation open on that link, or with a reply from it not yet published ([§10.7](#107-io-guard-admission-and-budgets)), with the existing `MetadataChanged` outcome, invalidates only their pending publications and drops that server's catalog entry to `pending`; a later independently decided request lists again on the intact link. A definition missing from the returned listing keeps the existing `AuthorizationDenied` result and its metadata sends still count. Stale metadata is never published, and nothing is rediscovered or retried within a request. An idle notification grants nothing. A new session establishes its bindings from scratch; no mode-driven list change exists.
- Catalog: the Gateway keeps one tool catalog in memory for the process; it is never written to disk. For each effective server whose `allow` is not `[]` it holds one entry: the server's complete `tools/list` result after the projection above and the decision filter (name, title, description, input schema and output schema). Nothing else enters it: no tool result, run output, definition lookup or Host input. An entry is `pending` (never listed, or dropped), `ready` (listed, with a list time) or `failed` (the last collection step ended with an error code, kept as its reason; `Busy` while the server waits for a live place). A search and every H list but the session's first read the catalog and send nothing ([§10.4](#104-tools-per-mode)). A catalog entry grants nothing: the registration and the decision (§10.5) decide every call, which needs no prior listing, and a denied tool stays denied with an entry present.
- Catalog limits: a collection step reads at most 8 pages and 1 MiB from one server; over either, that entry is `failed` with `ResourceLimitExceeded` and the other entries are unaffected. The catalog holds at most 16 MiB of entry bytes (as serialized JSON) and 8,192 tools in total; storing an entry that would exceed either first drops the `ready` entries of the least recently used servers to `pending` (ties: the oldest list time first) until it fits, and an entry that alone exceeds a total is `failed` with `ResourceLimitExceeded`.
- Staleness: a `tools/list_changed` from a server, on any of its connections, drops its entry to `pending` at once (apart from any sweep in progress) and starts a sweep; a listing that saw fewer of them is not stored, so metadata the server said was outdated is never served: a search or H list result built from that entry and not yet published when the notification arrives is replaced by `MetadataChanged` before its first byte. A `ready` entry is refreshed when its list time is older than 10 minutes or its connection was replaced (the state-loss rule of [§10.8](#108-results-errors-and-effect-state)), and it keeps answering until its refresh completes or fails. A link closed for the process drops its entry to `failed` with `ServerUnavailable` and starts a sweep, so the change is published at once.
- Sweeps: collection runs in the background in sweeps, at `serve` start, when wanted (an entry was invalidated or dropped), when a live place frees while a server waits for one, and every 10 minutes. A sweep gives each eligible server whose entry is not `ready` or is due for refresh at most one step, in server-ID order, and ends; a request for a sweep during one is remembered and runs after it. An entry dropped for capacity during a sweep waits for the next sweep, so a registry larger than the catalog's totals never makes a sweep loop. A deferred or `failed` server is tried again only in a later sweep, and a server whose link is closed for the process is not tried again. With 8 `keepAlive` links holding every live place, the other entries stay `pending` or `failed` with `Busy`, and the sweeps end.
- Steps: one background task runs at most one step at a time. A step first gets the server's link open (a start of §10.6, 30 s, outside admission); a link that cannot get a live place may stop one eviction candidate past its 60 s grace ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)), one at a time, but does not wait, and its entry records `Busy` (a step of the session's first H `tools/list` waits as a request start, [§10.4](#104-tools-per-mode)). With the link open, the step takes one direct place as an internal requester of the one Host admission ([§10.7](#107-io-guard-admission-and-budgets)), not a nested one, only while no direct request waits and no Host frame is being handled; runs do not stop it. It holds the place for at most 3 s with its own budget of 8 sends and 1 MiB received, and at the 3 s its listing ends as `failed` with `Timeout` and the place is released; a direct request that arrives during a step therefore starts within its 5 s admission wait, with its own full budgets. A step that finds the turn of a `"parallel": false` link taken does not wait and records `Busy`. A link that closes during a step ends the step with the link's error. A link that a collection start opened is stopped right after the step that lists it (collection cleanup) unless it has `keepAlive` or a request used it meanwhile; one still starting then is stopped when it opens, and a background step whose server the first H `tools/list` listed meanwhile ends without listing. Collection sends are charged to no Host request and are not recorded ([§10.11](#1011-local-records-and-the-host-smoke)), except the steps of the session's first H `tools/list`, which run under that list's request scope with their own step budgets ([§10.4](#104-tools-per-mode)).

### 12.8 Child launch and image proof

- Every child keeps the launcher contract of §10.6 and the core boundary of §11.2: the exact handle list, created suspended, checked against the Job, then resumed. A registered stdio server's executable, arguments and environment come only from the user settings (§10.2); nothing from protocol input or test metadata names an executable, and nothing changes permissions or elevates.
- The fixed image is the leaf `codemode.exe` of the install directory ([§10.2](#102-settings-profiles-and-registration)): a regular file that is not a link or reparse point, which `doctor` also reports. The leaf of a registered command is not checked (§10.6). No owner, DACL, volume, file-ID or held-handle proof of an image or of the directories above it exists: the threat model of [D-17](decisions.md#d-17) leaves other local accounts out of scope, and the per-run checks that remain are the Job check before resume and the sandbox's own checks. A start whose image is missing or cannot be created ends through the existing path (a server: `ServerUnavailable`; core: `VerificationFailed`) with zero resumes and zero peer messages.
- The leaf check establishes launch identity only for this process. Nothing sandboxes a registered server.

### 12.9 Ordering, writers, receipts and cancellation

These rules apply to every link; the request budget that the links of a request share is §10.7's.

- **Decision binding.** Keep a small single-use decision for the exact next work message, bound to the method, normalized arguments or list cursor, policy, Host and route, connection generation, scope serial, optional run and relay call, and the expected operation. Rights are never attached to a bare request ID or user metadata, internal correlation data is stripped before sending, and a stale, repeated or mismatched binding cannot substitute another owner. A decision and its receipt are per operation: a run may have as many outstanding on a link as it has open calls, and issuing one never voids another. Revocation means binding invalidation, scope abandonment or termination; editing the file revokes nothing in a running snapshot.
- **Where work starts.** Validate input, operation, mode and budget before a start that a request triggers; a refusal there creates no child or protocol message. Consult stop state at each boundary even before a handler runs, and recheck owner, authority, invalidation, time and budget after every wait. Use one ordering per competing decision and effect, add no await or queue hop after the final check and never hold a synchronous lock across an await. A blocked writer must not delay a stop decision.
- **Children.** Check before each suspended create and again before each resume, bound to the selected Host, current request, run or startup owner, and approved image. A stop that wins before create means zero creates. After create and before resume, never resume or send: terminate and observe the child under §10.6 and keep its slot if the exit is uncertain. A failed start closes the link until a later request starts it again (§10.6).
- **What the Windows writer knows.** The pinned adapter can copy bytes and schedule a blocking write before it returns a positive count. Decide at the last point where the Gateway can still withhold the bytes and keep these observations apart:

| Observation | Meaning |
|---|---|
| First nonempty write poll | One attempted write. A pending poll adds no bytes from that buffer |
| Positive write return | Irrevocable handoff of that prefix to the adapter; advance the offset once |
| Successful flush after full handoff | Completion reported by the adapter for that frame |
| Matching raw reply or independent test receipt | Separate evidence of the peer's behavior |

  Bytes already handed off may reach the pipe after a stop. A later pending poll or a dropped future cannot recall them or prove a handle closed, so physical delivery, non-delivery, EOF and child exit are never inferred from a poll, flush, drop or cancel. After a stop submit no further work bytes. Keep one bounded writer owner per child kind until its pending writes settle; a closed binding rejects new work at once; a failed or unobserved drain forbids binding reuse; while an earlier writer may still hold pending bytes, a core gets no new run (each core has its own latch) and a server refuses another start (`ServerUnavailable`). Do not accumulate orphan tasks or wait past the existing shutdown bounds.

- **Core transport.** For each `run` frame, recheck the G decision, run owner, stop, deadline and frozen frame at the relay writer, ordered with the poll and progress update. With proven zero handoff a stop, expiry or cancel discards the frame: the run was never sent, and no `cancel` follows. The first handoff, even of one length-prefix byte, means the run may run, and uncertain progress counts as that; the frame is then written in full and the run's `cancel` follows it in order, never spliced behind an incomplete frame. A core whose writer fails gets no further frame and takes the broken-relay rule of §11.3. In every such case the possible-Worker assumption, process supervision, wait and §11.8 backstops remain, with no early kill, replay or reset.
- **Relay call order.** Keep the open-call rule of [ipc-protocol §3](ipc-protocol.md#3-p0-limits) distinct from admission, receipt and publication. Require a fully handed-off `run` and the §11.3 frame order before `started` or bridge work. Reserve one of the run's bridge places at ingress of each valid `tool_call` and keep it through dispatch, enqueue and partial publication until the last byte of that `tool_result` is irrevocably handed off; flush observation does not hold it. A `call_id` that is repeated or skipped, or a call with no free place, is a relay violation: never start it, abandon the pending work of that core and follow §11.3 with `VerificationFailed` and the one `stop{violation}`. An unpublished result is discarded; a partially published one is finished within the existing bounds before the `stop`. A stalled consumer cannot turn an early call into a valid one, and a stopped or abandoned place never passes to another call or run.
- **Synth transport.** Prepare the complete bounded line with its delimiter, compare the actual message with the single-use decision at the final writer, and serialize that check, the first nonempty poll, accounting and progress with invalidation, stop and guard receipt.
  - Before the first poll, loss of authority gives zero charges and zero handoff. The first poll counts as a §10.6 send start even when it is pending, zero or an error: bind the wire ID, consume the decision, charge once and reserve one cancellation for a tool call.
  - If authority is lost after only pending polls and zero handoff is proved for the whole line, discard the line atomically, retire the ID, keep the charge and the conservative `outcome_unknown`, release the reservation once and send **no** cancel for an ID never handed off. This qualifies the cancel rule of §10.8. The connection stays framed, and a later request may send on it.
  - A zero-byte completion on a nonempty write, an I/O error, uncertain progress, or interruption after a positive prefix closes the transport, with no refund, replay, following line or cancel; release the reservation once. A pending poll after a prefix is still partial.
  - After full handoff an interrupted tool call owes one cancel against its original reservation on a usable channel, even after expiry or invalidation, after any pending flush. Drain and cancel share the existing bounded cancel window; a failed or stalled drain or a broken cancel closes the binding, and neither frame is replayed. Check session, connection, generation, operation, ID and reservation at the cancel writer; suppress duplicate, unknown or completed targets. The work deadline never revives work or erases the cancel obligation, and a waiting Host cancel frees its slot without a send.
- **Remote transport (a registered HTTP server).** The peer of [§13.4](#13-m4-first-change-microsoft-learn-read-only-connection) is the writer: it reports send start under the same order gate just before its single write, abandons a request whose owner is gone before writing anything, and an abort of the in-flight request is its dropped connection. The outcome and cancellation rules are [§13.7](#13-m4-first-change-microsoft-learn-read-only-connection).
- **Receipts.** Keep a bounded receipt per session, connection generation, scope serial, operation, run and call, and wire ID. At the guard accept only a complete matching reply or error to a fully handed-off request within the receive cap and deadline, and record it before SDK decoding or waking the consumer. It survives abandonment and a failed flush until the operation settles. A negotiation, page or earlier call cannot supply a tool receipt, and the state is never reconstructed from aggregate sends or an SDK error.

| First decisive event for a downstream tool call | H and G state | Consequence |
|---|---|---|
| Refusal or stop before send start | `not_dispatched` | Zero tool sends, no cancel |
| Interruption after send start, before acceptance | `outcome_unknown` | No retry; a late reply is discarded without rewriting the state |
| Complete accepted reply before interruption | `response_received` | No cancel for that call; the receipt survives consumer abandonment, decode or presentation failure, expiry and list changes |

- **Which result to publish.** A live Host or relay owner may still receive a bounded terminal error after loss of downstream permission, a closed binding or an expired deadline: this needs the original owner, correlation, an open output route and the existing frame, byte and write limits, not a new grant.

| Ordered event before publication | Disposition for that owner |
|---|---|
| Host cancel or session end, or an actual run stop for the relay | Suppress the unsent reply. Keep the ledger, run cleanup and the applicable stop path |
| No accepted receipt when a downstream deadline, cap or tools change wins | `Timeout`, `ResourceLimitExceeded` or `MetadataChanged` |
| No receipt when the synth pipe closes or its write or flush fails | `ServerUnavailable`; `ProtocolError` stays for incompatible negotiation or a separately classified refusal |
| Complete tool receipt, then SDK timeout or closure before it delivers a variant (including closure from a failed flush) | `UnsupportedFeature` with `response_received` |
| Complete tool receipt, then a delivered variant | The existing supported result, sanitized JSON-RPC error or fixed presentation error. Connection loss or a failed flush after delivery closes the binding for future work and does not retract the reply |
| A tools change or cap trip after receipt, before SDK delivery or while success awaits publication | `MetadataChanged` or `ResourceLimitExceeded` ends that operation; `response_received` stays |
| A discovery fetch loses its binding before publication | Discard stale metadata: `MetadataChanged`, `ServerUnavailable` or the classified fetch error; a metadata deadline gives `Timeout`. A G search or H list reads the catalog and loses no binding; a collection step that loses its binding ends with that error and leaves its entry `failed` (§12.7) |

  The first classified error stands, but a later owner stop before publication still suppresses output. On simultaneous events keep tools change first, then limits, then the work timeout. A valid complete reply the SDK cannot decode keeps `UnsupportedFeature`. The work deadline governs acquisition and preparation and is never extended; once a result is prepared in time, the separate output budgets and publication checks govern delivery. For G a narrowed downstream deadline can produce a `Timeout` tool result while the relay is live. It is distinct from a run stop, the core's decision and the §11.8 backstop, and a per-call code is never promoted to a run error.

- **Publication.** Guard receipt and publication are different decisions. Carry bounded ownership through the SDK and output queue to the actual Host writer, and through the relay queue to the `tool_result` writer. Check operation serial, binding generation, stop and invalidation at the first irrevocable handoff of that result, including a delimiter or frame prefix; a queued response, SDK completion or initial pending poll has published nothing. Never bind a stale response to a later use of a Host ID, keep downstream IDs unique for the process and keep no history of Host IDs.
  - The first positive handoff commits the result; nothing later replaces it. A list change alone finishes the same frame within bounds. A Host cancel after commitment is a completed-request cancel, and session end stops Host output.
  - For a stop during relay publication, a `tool_result` whose frame has not started is replaced by the `cancel` or `stop`; one whose frame has started is written in full and the `cancel` or `stop` follows it on the usable relay. A broken writer or uncertain progress closes the affected output without appending a frame. Never replay, expose a second result or assume complete reception, and free each admission place once the handler and its output disposition have both settled.

### 12.10 Limits and evidence

- Caps and budgets are those of §10.7 and §11.8: the places of each class and 32 waiting, a run's open calls, one listing or call in flight on a `"parallel": false` link, one link per effective server (at most 64 servers, at most 8 links live at once) and each request's downstream message cap including reservations (32; 160 for a run), shared by every link of that request. Every discovery page a request sends is charged, and there is no separate authorization queue, nested quota, reset, definition cache across requests or lifetime history. Count all bytes before conversion so a budget failure never leaves partial success. No policy permits a retry of an unknown result.
- The HTTP peer of [§13](#13-m4-first-change-microsoft-learn-read-only-connection) is the Gateway's only network client. Diagnostics, denials and records contain no argument, target, permission list, raw exception, identity label, path, command, URL or registered value; test counters use closed categories. A registered stdio server's own traffic is its own (trusted user code, §10.6); the Gateway's own outbound traffic is the closed request set of §13.4 to each registered HTTP endpoint, and no live step is authorized by this section.
- The evidence rows, commands and what each may and may not prove are in [conformance §8](conformance.md#8-n-10-synthetic-authorization-matrix). A fixture's own cap, a scripted peer, a simulator or a poll never proves OS behavior; a missing fixture, absent positive control, contradictory or uncertain observation or an unexercised mandatory path leaves the area BLOCKED. An expected `outcome_unknown` qualifies only with independent evidence of what the mock received and no retry. Evidence for one revision, Host, registry or launch record never stands in for another, and a pass of the synthetic rows proves nothing about a real registered server.

## 13. M4 first change: Microsoft Learn read-only connection

This section is the binding contract of the first M4 change (m4-learn-readonly) as P4 amends it: the Gateway-owned peer of every registered HTTP server ([§10.2](#102-settings-profiles-and-registration)), a closed request set, and synthetic proof only. Since P4 Microsoft Learn is no compiled origin but an ordinary registered HTTP server, the entry `{"transport":"http","url":"https://learn.microsoft.com/api/mcp"}` with an optional `allow` (for example `["microsoft_docs_search","microsoft_docs_fetch"]`), in G and in H; the headings keep their names for their links. The code is in the Gateway workspace; no live step is authorized by this section, and a live call is a separate owner authority (§13.10). Where this section and §10, §11 or §12 differ for a registered HTTP server, this section binds. The relay and IPC wire, the core, the Worker and the budgets of §3 are unchanged. §12.9 binds the peer as well, with the send start of §13.7 in place of a pipe's first poll.

### 13.1 Origin, settings and grants

- The endpoint is the entry's `url`, validated at load: `https://` or `http://`, a host, an optional `:port` (1–65535; default 443 for `https` and 80 for `http`), a path that starts with `/` and an optional `?query`; the path and the query hold only letters, digits, `-._~!$&'()*+,;=:@/` (and `?` in the query) and `%XX`; no userinfo, fragment or whitespace; at most 2048 bytes. For `https` the host is a DNS name (labels of letters, digits and `-`, at most 253 bytes, not an IP literal). `http` is allowed only for the host `127.0.0.1`, `[::1]` or `localhost`, and a dial goes ahead only when every address the system resolver returns for it is loopback (`127.0.0.0/8` or `::1`); a non-loopback answer fails that dial before any connection (at a start a failed start, for a request's send `not_dispatched` with `ServerUnavailable`). Any other scheme or form refuses at load (`unsupported value at <path>`). The URL, query included, is a value (§10.2): never printed. It is the whole endpoint: no redirect is followed, and no argument, environment variable or test helper selects another one. Nothing selects an origin except the registered URL, and no registered URL is the default of anything.
- Headers: at most 4; a name matches `[A-Za-z0-9-]{1,64}` and is unique case-insensitively. `host`, `content-*`, `accept*`, `connection`, `transfer-encoding`, `te`, `upgrade`, `expect`, `proxy-*`, `cookie` and every name that starts with `mcp-` refuse at load (`unsupported value at <path>`). A value is a literal or a reference (§10.2); a resolved value is 1–4096 bytes of printable ASCII and space, with no CR or LF, and a value that is not is unresolved, which makes the server unavailable.
- Registration is the grant ([§12.5](#125-the-decision)), with every `allow` form, in G and in H: G `run_code` reaches a registered HTTP server through the relay like any other server, and no exact argument tuple exists. Before any live step the owner attests in ignored evidence that no direct registration of the same server exists in either Host; the Gateway does not read Host settings.

### 13.2 Broker

- The single decision function of §12.5 applies to start, discovery, each list page, definition, call and owned cancellation: *connect*, `server/discover` and `tools/list` need `Server(id)` allowed, and `tools/call` needs `Tool(id, tool)`. A denied name gets the existing indistinguishable denial with zero network traffic. Arguments are never compared.
- Descriptions, annotations, result text and result URLs add no grant; a URL in a result is never a fetch target and is never followed.

### 13.3 Projection and metadata

- Published metadata is the `host_tool` form of [§12.7](#127-catalog-projection-and-metadata), as for a stdio server: the server's names, sanitized descriptions and titles, and input schemas. `ttlMs` and `cacheScope` of the server are never published; Host lists carry the Gateway's own conservative hints.
- A listed tool whose input schema carries an `x-mcp-header` annotation anywhere (its call would need an argument in a header), a duplicate name or a non-object root is left out and counted, and the server's other tools are published. A `tools/list_changed` ends only the request whose listing it interrupts (§10.7). Cursors are authorized page by page under the existing page size and send cap, and the catalog of §12.7 is the only store across requests.

### 13.4 Transport: a Gateway-owned peer behind the guard

- rmcp sees only the guard's bounded in-memory pipes, as for synth. Its features stay `server` and `transport-child-process`; no rmcp HTTP, SSE, reqwest or OAuth feature is compiled, so SDK session recovery, re-initialization, SSE resume and the GET listener do not exist in the build. The client starts with `ClientLifecycleMode::Auto` (preferred 2026-07-28, legacy 2025-11-25, as for stdio); because `Auto` also sends `initialize` 10 s after a `server/discover` with no reply, the peer sends `initialize` only after a legacy signal of §13.6 and refuses the SDK's fallback otherwise.
- `remote.rs` reads the guard's permitted lines and performs one HTTP/1.1 POST per line over a fresh connection to the registered endpoint. The open requests of a link are posted concurrently, each in its own task and connection (one at a time with `"parallel": false`); at most 4 addresses are tried per dial. It is not a decider: it admits a line only when its method is `server/discover`, `tools/list` or `tools/call` (with a tool name matching `[A-Za-z0-9_.-]{1,128}` and an absent, `null` or object `arguments`); which call goes out is the guard's single-use decision for every work message (§12.9), and a line the guard did not release is never written. After a legacy signal (§13.6) it also admits `initialize` once, and `notifications/initialized` once after the `initialize` reply is complete; an `initialize` with no legacy signal is no violation but a failed start that sends nothing, and a second one is a negotiation refusal. Anything else, including any notification other than `notifications/cancelled` with a string or number `requestId`, is a violation that latches the binding and is never sent. A cancel line is never sent either; it is consumed as §13.7 states. It never writes a line twice.
- Request bytes: `POST <path>[?<query>] HTTP/1.1` and exactly these headers in this order: `Host: <host>` (`<host>:<port>` when the port is not the scheme's default; an IPv6 host in brackets), `Content-Type: application/json`, `Accept: application/json, text/event-stream`, `Accept-Encoding: identity`, `Connection: close`, `Content-Length`, `MCP-Protocol-Version: 2026-07-28`, `Mcp-Method` and, for `tools/call` only, `Mcp-Name` (the tool name), then the entry's headers in lower-cased name order, one `Name: value` line each. A legacy session head (after `initialize`) has no `Mcp-Method` or `Mcp-Name`; it carries `MCP-Protocol-Version: <negotiated>` for 2025-06-18 and 2025-11-25 and none for 2025-03-26, then `Mcp-Session-Id` when the `initialize` reply assigned one (a non-empty value of visible ASCII 0x21–0x7E from that reply's one header; empty, other bytes or a duplicate are a violation), before the entry's headers; the `initialize` POST carries neither. The session ID and the resume cursor are held in secret types and never printed. No `Mcp-Param-*`, `User-Agent`, `Cookie` or other header is sent (`Mcp-Session-Id` and `Last-Event-ID` only as stated here), and no credential enters the head except the entry's resolved headers. The body is the released line without its delimiter, unchanged: rmcp's per-request `_meta` (protocol version, empty client capabilities, client info `codemode-gateway` with the package version, a numeric `progressToken`), the JSON-RPC id and the released arguments. Nothing from the Host, a run, a path or the machine enters a request. For the Learn entry (no headers) the golden vectors under `tests/vectors/learn/request/` pin the full bytes of the requests they cover.
- Response handling. `remote.rs` enforces its own raw caps before parsing: head at most 16 KiB, one JSON body or one SSE event at most `LINE_CAP` (the guard's line cap, 1 MiB + 4 KiB), an error-status body at most 64 KiB, and raw bytes per request (head, framing, bodies, discarded bytes) at most 1 MiB + 16 KiB + 64 KiB. The guard keeps its 1 MiB per-request receive accounting on the lines it reads. Over any of these size caps (head, error body, JSON body, SSE event or field line, raw total) a `tools/list` or `tools/call` ends alone with `ResourceLimitExceeded`, never as truncated success, also when notifications or an endless stream passed the cap and no reply was seen: no further byte is read, the connection is dropped, the binding and session ID stay, no resume follows and nothing is sent. A start request over any cap latches the binding. A declared or read error-status body over 64 KiB is such a limit, never a violation or a truncated body. A reply line over 1 MiB within these caps reaches the guard and follows the oversized reply rule of §10.7.
- A violation (outcome per §13.7) ends the operation and latches the binding: `Content-Encoding` other than identity, a response id other than the request's, a server-initiated request inside a stream, a second final reply, an unsolicited status or content type, a 1xx response, a close-delimited JSON or error-status body, any `3xx`, and a chunk-size or chunk-end line longer than its cap, even when its terminator is already buffered. An error-status body (any status other than 200, 1xx and 3xx) is read under its own framing and may be of any media type: only an `application/json` body within 64 KiB that is a JSON-RPC error for the request's id (for example -32022) is handed to the guard as the reply, and any other body ends that request with no reply (`outcome_unknown`) and leaves the binding open. Statuses `401`, `403`, `404`, `429`, `5xx` and the headers `Retry-After`, `Set-Cookie`, `WWW-Authenticate` and `Location` have no effect beyond that: nothing is retried, authenticated, stored or followed.
- Each complete JSON reply or SSE event is handed to the guard as one line: the JSON text with every CR and LF byte replaced by a space (in valid JSON they can only be insignificant whitespace), then one LF. The peer never re-encodes or reorders the JSON, but it parses each reply before that replacement: a reply that does not parse as JSON (invalid UTF-8 included) is a violation and nothing is handed to the guard. SSE `data` lines are joined with LF before the parse, and an event whose data buffer is empty is not dispatched. SSE `id` and `retry` fields are read for the resume below and never executed; `event` fields and comments are discarded. **Resume (legacy revisions only, `tools/list` and `tools/call` after the link is `Open`):** when a POST stream ends before the matching reply and a cursor (the last `id`, visible ASCII only, never truncated or transformed; an empty or unusable `id` leaves none) exists, the peer waits the `retry` time (digits only, else 1 s) and sends a GET of the same endpoint with the legacy head, `Accept: text/event-stream`, `Last-Event-ID` and no body, repeatedly until the reply arrives. Each GET spends one of the request's sends; immediately before it the peer asks the guard (`remote_continue`, under the order gate) that the request, connection and owner are still live and unfinished, and that check records no send start, call count or receipt: the POST alone is the tool invocation. The raw cap counts the POST and every GET together. A GET answered by anything but a 200 SSE stream, or a cut with no cursor, is `outcome_unknown`; 2026-07-28 has no resume. A JSON (non-SSE) body needs `Content-Length` or chunked framing. After the matching complete reply the connection is dropped and trailing bytes are never read. Notifications before the reply follow the notification rules of §3, and `tools/list_changed` ends the request with `MetadataChanged`.

### 13.5 Connection and TLS

- Per POST: a fresh connection, closed after the reply. There is no pool, keep-alive, HTTP/2, proxy (the environment is ignored), cookie store, `Authorization`, compression, TLS session resumption or early data. At most 4 of the resolved addresses of the entry's host are used, in order: the first connection starts at once, and the next address starts when 250 ms have passed without a connection, or at once when a started attempt fails; started attempts go on. The first connected stream is used and the others are dropped before TLS, so no byte is sent on a connection that is not used (at most 4 TCP connections to the same registered server can be open for a moment). When all fail, the last error is returned; name resolution and the whole dial stay inside the request's deadlines. Any TLS or certificate failure ends the request (`not_dispatched`, `ServerUnavailable`); no other address is tried. Once a request byte is written no other connection is opened for that request.
- TLS is TLS 1.3 only (`rustls` with the `ring` provider, no `tls12`, `logging` or `brotli` feature), verified against the entry's host name with the bundled `webpki-roots` set; there is no ALPN or client authentication, SNI is on with the entry's host name, resumption and early data are off and no key log is written. No AIA or other side fetch happens and revocation is not checked (an accepted residual of the bundled set). The configuration test asserts these settings on the real ClientHello and the config object, and it pins the count and digest of the root set as a drift detector against the locked `webpki-roots` (the values are what the lock gave, not independently reviewed values).
- `http` (loopback only, §13.1): plain TCP through the same peer, no TLS.
- Accepted residual: the `ring` provider's constructor is deprecated upstream because it offers no post-quantum key exchange. The Gateway uses it with classical key exchange only (the deprecation lint is allowed on that one function; the builder still pins the protocol version and verification). Recorded in [D-16](decisions.md#d-16) and kept by P4 for every registered `https` server; a later move to a provider with hybrid key exchange needs its own dependency review.
- The dependency set and its review rules are in [workspace §2](workspace.md#2-cargo-and-package-boundaries).

### 13.6 Negotiation and era

- The start is one `server/discover`. A reply selecting another revision, a recognized modern rejection (-32022, -32020, -32021) and a refused second discover end the start as `ProtocolError` and close the link for the process, and no `tools/list` or `tools/call` follows. A legacy signal (HTTP 400 or 405 with an empty, non-JSON or non-modern body, or a correlated -32601 at 200, 400 or 405; never a 404) makes the peer hand the SDK one fixed line, `{"jsonrpc":"2.0","id":<discover id>,"error":{"code":-32601,"message":"Method not found"}}`, and the SDK then sends one `initialize` (no version or session header). The accepted revisions are 2026-07-28, 2025-11-25, 2025-06-18 and 2025-03-26; 2024-11-05 or an unknown one is a negotiation refusal. After the `initialize` reply the peer POSTs `notifications/initialized` and expects 202 (200 with no body is tolerated); the link is `Open` only when the SDK start and that result both succeeded within the 30 s start bound, and any other result (status, EOF, timeout) is a failed start. Every other outcome of the discover (connect, TLS, 401, 403, 404, 429, 5xx, another error code, no reply) is a failed start, restartable. The Gateway admits exactly one `server/discover` per connection of a link: a second one is refused before any byte (`not_dispatched`, never written). The start is that discover, a start on need or by a collection step ([§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)). An HTTP link is a live link like a stdio one (§10.6): it takes one of the 8 live places while it starts and while it is open, a normal stop (idle, eviction or collection cleanup) drops its binding (negotiated state and any legacy session ID) and sends nothing, and the catalog collects it like a stdio link (§12.7). A start contacts only the server whose link it starts. No DELETE and no GET other than the resume is ever sent. `resultType` `input_required` and task replies end as `UnsupportedFeature` with `response_received` and the Gateway sends no follow-up.
- The negotiated era is exposed by `Downstream::negotiated()` and is the record's synth revision when the link is the first to connect (§10.11). `doctor` never connects and prints no URL or header. The Host's own era stays independent.

### 13.7 Time, cancellation, receipts and unknown outcomes

- Limits: those of §10.7 per request (1 MiB input, output and receive; 32 downstream messages counted at send start, the `server/discover` of a start charged to no request, §10.6) and forty seconds from processing start for a direct request; a `run_code` run has 160 messages and the bounds of §11.8. A call longer than its request's time fails with an explicit error. DNS, connect, handshake, request and reply all race that one deadline. The resolver runs on the blocking pool and cannot be cancelled: the request ends at the deadline and the thread may outlive it.
- **Send start.** The transport reports send start into the operation's receipt just before its single write of head and body, decided under the guard's order gate like a pipe's first poll: only a request the binding still holds, whose owner is live, untripped and before its deadline, is written; otherwise nothing is written. The report precedes the write, so a failed write or flush is already after send start and is `outcome_unknown`: `dispatched` can be overstated, never understated. No request byte is ever sent on 0-RTT. A line the guard released but the transport never reported (resolve, connect, handshake, certificate, decision mismatch, refusal at the gate) is `not_dispatched` and `ServerUnavailable`, except the refused second `server/discover`, which is `ProtocolError`; the send is still charged once.
- **Cancellation.** A Host cancel, session end, deadline, cap or list change after send start aborts that request's connection, and no other request's. A `notifications/cancelled` line for the in-flight request ID is consumed by the peer as that abort, is never sent, satisfies the guard's one owed cancel and does not latch the binding; a cancel line for a request still queued in the peer removes it unsent, and one for any other ID is discarded. No notification of any kind is ever POSTed, so the closed set does not grow. Whether the server treats a closed connection as cancellation is unverified and irrelevant to a read-only call. The abort is reached by two routes: the cancel line, and the guard's retirement of the flight (an owner that ended, tripped or passed its deadline, or the owed line having been written), which resolves the transport's own loss wait. In production the retirement is polled first and fires on the same condition, so the cancel-line arm is defense in depth that only a unit test of `remote.rs` reaches.
- **Outcomes** extend the §12.9 table. Refusal or loss before send start is `not_dispatched`. After it and before a complete matching JSON-RPC reply (timeout, reset, EOF, abort, an HTTP error without a JSON-RPC body, `3xx`, any violation or cap) it is `outcome_unknown`, with no retry and no late byte ever read. A complete reply (a full JSON body or a full SSE event) recorded at the guard before SDK decoding is `response_received` and survives a later framing failure, closure or abandonment. A `404` to a POST or resume GET that carried a session ID is a session loss: that request is `outcome_unknown` with nothing replayed and the link closes restartable (§10.6); any other `404` is an ordinary `outcome_unknown`, and a 404 is never a legacy signal. A framing or protocol violation latches the binding closed for the process and so ends every open request on the link, other runs' included, while a size cap of a tool request (§13.4) or a plain connect, I/O or timeout failure of a call ends only its request and a later request opens a new connection under a new decision. The start differs: a `server/discover` that fails without a negotiated binding (connect, TLS, timeout, an error status without a JSON-RPC reply) is a failed start, which closes the link until a later request starts it again (within the start bound of [§10.6](#106-synthetic-server-child-supervision-and-the-downstream-connection)), and a negotiation refusal (§13.6), a violation or a size cap closes it for the process.

### 13.8 Results, errors and provenance

- A complete result reaches the H Host with content blocks, `structuredContent`, `isError` and block `_meta` JSON-equal to what the server sent, within the 1 MiB output cap (over: `ResourceLimitExceeded`, never truncated; the line delimiter counts, so a reply line of exactly the cap is over). Downstream JSON-RPC errors keep their code and drop message and data, as for synth. A result carrying the Gateway origin `_meta` key is `ProtocolError`. Resources and prompts stay unsupported.
- The Gateway adds no key to a downstream result, except the `restarted` key of §10.8, once after a state loss. Provenance is the exact server, tool and arguments the Broker released plus the source identity inside the preserved content. Result text is untrusted data delivered unchanged.

### 13.9 Diagnostics and privacy

- No product, SDK or helper diagnostic leaves: the TLS library's logging feature is off, no log sink exists, and there is no telemetry, update, certificate or proxy lookup. The system resolver for the exact host name is the only other lookup. Errors, records and `doctor` carry fixed text and closed categories, never a URL, argument, header, status text, peer message or certificate detail, so server-supplied text reaches none of the Host's output, the record or `doctor`. The Gateway's own standard error is not observable in the test harness and is covered by the absence of any log sink.

### 13.10 Evidence and what does not exist

- The proof is synthetic. A fake Streamable HTTP server (own test code under `tests/support`, no socket) sits behind the connector seam of `Launch::Remote`, which takes a connector per server ID in place of the production dial while the endpoint and request head still come from the registered entry; the production path is the registry alone, and the former `Launch::Learn` no longer exists. Wire frames are golden vectors under `tests/vectors/learn/` with owner-approved hashes, unchanged by P4, and the session requests are the vectors under `tests/vectors/session/` (P4b), checked as a set by `tests/support/session_fake.rs`. `tests/generations.rs` skips that folder; `tests/support/learn_fake.rs` checks it as a whole set (the approved file list and a SHA-256 of every file, with a panic on any missing, extra or changed file). The rows and commands are in [conformance §9](conformance.md#9-learn-synthetic-matrix-m4).
- TLS is covered by the configuration test and static review; end to end it was shown only by the one owner-authorized metadata-only contact of m4-learn-live-root (one `server/discover` and the `tools/list` of the same Host request, through the ignored live driver in a private fixture root, before P4), which passed. The live driver retargeted by P4 (a version 3 file registering the `learn` entry, `--host claude-code`) is NOT_RUN until the owner authorizes and runs it. Every further live step needs its own owner authority and rechecks the Native support conditions; without it no settings file registering the `learn` entry is placed at the settings path of [§10.2](#102-settings-profiles-and-registration) of a real install, and no Host is launched with one. A live request cannot be recalled: the service sees its time, query text, transport metadata and the source address.

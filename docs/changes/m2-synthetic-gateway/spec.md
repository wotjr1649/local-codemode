# Spec: M2 synthetic Gateway, first change

Status: approved 2026-12-11 by owner (chat); sha256 cc26e371a452f3475b0ca5cce0124b3e86c2cbc5f6ae6911f0885fbefc48e99d

## Goal

Ship `codemode-gateway.exe`, a stdio MCP server for Claude Code and Codex that serves mode G discovery
(`search_tools`, `get_tool_definition`, an unavailable `run_code`) or mode H Broker-direct tools over one fixed
synthetic MCP server, with one Broker decision, the gateway §3 budgets, result preservation and two MCP generations,
without changing the gated core images ([intent](intent.md)).

## Rules

Terms: "Host" is the Host app (Claude Code or Codex) connected over stdio; "synth" is the synthetic server; "root" is
the repository root found by R2. Gateway error codes are those of R8.

### R1. Layout, dependencies and build

- `crates/codemode-gateway/` holds package `codemode-gateway` (library and binary `codemode-gateway`) and is the root of
  its own Cargo workspace with members `.` and `synth`. `crates/codemode-gateway/synth/` holds package
  `codemode-synth-server` (binary `codemode-synth-server`). The Gateway workspace has its own tracked `Cargo.lock`.
- The root `Cargo.toml` gains only `exclude = ["crates/codemode-gateway"]`. The root `Cargo.lock`, the four core crates,
  `.cargo/` and `rust-toolchain.toml` do not change.
- Workspace settings equal the core: edition 2024, resolver 3, rust-version 1.100.1, Apache-2.0, `publish = false`,
  `unsafe_code = "deny"`. Builds run from the repository root with `--manifest-path crates/codemode-gateway/Cargo.toml
  --target x86_64-pc-windows-msvc --target-dir target/gateway`, so the root `.cargo/config.toml` hardening applies and
  output stays under the ignored `target/`.
- Direct dependencies: `rmcp = "=3.13.0"` with `default-features = false` and features `server` and
  `transport-child-process` only; `tokio`, `serde` and `serde_json` with features limited to those in the reviewed
  resolution plus `tokio/io-std`. The package names, versions and checksums in the Gateway `Cargo.lock` equal the
  owner-approved trust review record (AC-1); any difference, a new crate or a new feature needs a new review first.
- Neither package depends on codemode-protocol, codemode-sandbox, codemode-cli, codemode-worker, mxc-sdk or rquickjs.
- The Gateway installs no tracing subscriber and has no network client code. Its only child process is synth (R6).

### R2. Settings, profiles and registration

- Root: only from the canonical path of the running executable, which must be
  `<root>\target\gateway\x86_64-pc-windows-msvc\(release|debug)\`, with `Cargo.toml` and `.local` in `<root>`. Links and
  reparse points on the path are refused. cwd, environment variables and project content are not used (the gate table
  rule of [native-gate §4](../../specs/native-gate.md#4-capability-acceptance)). Proposed; R2 holds unless the owner picks
  another trusted user-level location at approval.
- File: git-ignored `<root>/.local/config/gateway.json`, at most 64 KiB, read once at start and then fixed.
- Format:
  `{"version":1,"profiles":{"<name>":{"mode":"G"|"H","host":"claude-code"|"codex","record":true|false}},
  "servers":[{"server_id":"synth","allow":["<tool_id>", ...]}]}`.
  Names match `[a-z0-9-]{1,32}`. Unknown fields, duplicate names or entries, a server other than `synth`, a tool outside
  the R6 catalog, a missing file, or a link or reparse point refuse the start. An empty `allow` is valid and authorizes
  nothing.
- A profile is one trusted mode decision for one Host (D-13 item 3, added by this change). Launch arguments
  select a profile by name only; they cannot set the mode, the Host or an allow entry.

### R3. Start, mode and hint checks

- Commands: `codemode-gateway serve --profile <name>` and `codemode-gateway doctor --profile <name>`. Any other argument,
  or an unknown profile, refuses the start.
- `serve` order: root, settings, profile, environment hint check, then MCP on stdin and stdout. A refused start writes one
  line to stderr naming the cause and the fix, writes nothing to stdout and exits non-zero.
- Environment hint (checked once at start): in G, `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` equal to `1` refuses the start; the
  message names the variable and the fixes of [gateway §1](../../specs/gateway.md#1-execution-modes). No other variable
  changes behavior; `CLAUDECODE` is only recorded.
- Host identity: the clientInfo name is checked on initialize (2025-11-25) and on every request that carries client
  identity in `_meta` (2026-07-28). Expected names: `claude-code` for host `claude-code`, `codex-mcp-client` for host
  `codex` (proposed, confirmed by the smoke, R11). Any other name refuses that request with a JSON-RPC error; an absent
  name is `UNVERIFIED` and the request proceeds.
- The mode never changes during a process. The tools capability advertises `listChanged: false`.

### R4. Tools per mode

- G lists exactly three tools and H never lists them:
  - `search_tools {query: string (1–256 chars), cursor?: string}`: case-insensitive substring match over tool_id, title and
    description of tools that are both allowed (R5) and in synth's current tools/list; 20 items a page, ordered by
    (server_id, tool_id). `cursor` is the decimal offset the previous page returned; any other value is `InvalidRequest`.
    Result `structuredContent`: `{items:[{server_id, tool_id, title?, description}], next_cursor?}`, and one text block
    holding the same JSON.
  - `get_tool_definition {server_id, tool_id}`: an allowed tool present in synth's current tools/list returns
    `{server_id, tool_id, title?, description, input_schema, output_schema?}`. A tool that is not allowed and a tool that
    does not exist both return `AuthorizationDenied`, and a not-allowed tool makes no downstream request.
  - `run_code {code: string, input?: any}`: passes admission and the input cap, then returns `UnsupportedFeature` with
    detail "run_code is not available in this build". No Worker, child process or downstream request.
- H lists one tool per tool that is allowed and in synth's current tools/list, named `<server_id>__<tool_id>`, with
  title, description, inputSchema and outputSchema. Annotations are not forwarded (proposed: Host permission rules must
  not loosen on downstream claims). An H call maps the name back, runs R5, then sends one downstream tools/call; it does
  not fetch the definition again.
- Descriptions and titles are untrusted text: control characters other than newline are removed and each is cut to
  1,024 characters with a marker. They grant nothing.
- Resources and prompts are not advertised; their methods get JSON-RPC `-32601`. A tools/call name outside the mode's
  list gets JSON-RPC `-32602`.

### R5. Broker decision

- One function decides every path: `decide(&Registration, &Principal, server_id, tool_id) -> Decision`. `Principal` is
  the profile's mode and Host. Its inputs carry no annotation, description, tool output, argument content or Host claim,
  so none of these can grant or widen a permission.
- Allow only when `server_id` is registered and `tool_id` is in its `allow` list. Search results, definitions, the H list
  and H calls are all filtered or gated by it; no code path sends a downstream tools/call without `Allow`.
- Arguments must be a JSON object within the input cap. Per-argument and target semantics are M3
  ([gateway §2](../../specs/gateway.md#2-server-registration-and-authorization)); synth tools have no targets.

### R6. Synthetic server and downstream connection

- synth is our own fixed code. It reads no files, opens no network, starts no process and reads no environment variable.
  Catalog (each tool's behavior is fixed in source):

| tool_id | Behavior |
|---|---|
| `echo` | text block with the arguments as JSON, `structuredContent` = arguments |
| `annotated` | as `echo`, with annotation `readOnlyHint: true` |
| `blocks` | fixed text, image (PNG), audio (WAV), resource link and embedded resource blocks in that order, each with `_meta` |
| `fail` | `isError: true` with one text block |
| `rpc-error` | a JSON-RPC error instead of a result |
| `slow` | answers after 7 s |
| `big` | one text block of 1 MiB + 1 byte |
| `medium` | one text block of 200,000 ASCII characters (Host output-limit observation) |
| `notify` | sends `notifications/tools/list_changed`, then answers as `echo` |
| `flood` | sends 33 log notifications, then answers as `echo` |
| `forge` | a result whose `_meta` carries the Gateway origin key of R8 |

- Start: on the first request that needs synth, once per Gateway process, from the canonical path
  `codemode-synth-server.exe` in the Gateway executable's directory (no link or reparse point), no arguments, cwd = that
  directory, environment cleared except `SystemRoot`, stdin and stdout piped, stderr discarded, inside a kill-on-close
  Job object so that the Gateway's exit ends it.
- Client lifecycle: prefer 2026-07-28 with 2025-11-25 as the legacy fallback. A negotiated revision outside those two
  closes the connection with `ProtocolError`. Start and negotiation count against the requesting request's deadline.
- A connection that closes, breaks the line cap or breaks the notification limits (R7) is closed for the rest of the
  process and is not restarted; later requests that need it get `ServerUnavailable`.
- Shutdown: on Host EOF or session end, the Gateway closes the synth Job and exits within 5 s through process exit. It does
  not wait for the blocked stdin reader thread (a known Tokio limit).

### R7. Budgets and admission

The values are those of [gateway §3](../../specs/gateway.md#3-budgets); this change enforces the following.

- Admission: across the process, 1 active request, 32 waiting, and a waiting request that cannot start within 5 s is
  refused with `Busy`. tools/list and tools/call in both modes count; initialize, ping and notifications are control
  messages.
- Per request: Host input 1 MiB, serialized output 1 MiB, cumulative downstream receive 1 MiB, 32 downstream requests
  (each tools/list page and each tools/call counts once at send start), and a 5 s deadline from processing start.
  Exceeding any one ends the request with `ResourceLimitExceeded` or `Timeout`, never a truncated success.
- Transport line caps: 1 MiB + 4 KiB on both the Host and synth transports. A longer Host line ends the session; a longer
  synth line closes the synth connection.
- Downstream notifications: during a request they count against its receive budget; outside a request, at most 32
  messages and 1 MiB per fixed 5 s window plus a queue of 32. Excess or a parse violation closes the synth connection.
  A `tools/list_changed` during a request ends it with `MetadataChanged`.
- No cache: tool metadata lives only inside the request that fetched it. Every search, definition and H list fetches synth's
  list again.

### R8. Results, errors and effect state

- H success and downstream tool errors (`isError: true`) pass through as the same JSON value: block types, order, `_meta`,
  `structuredContent` and `isError`. The Gateway adds nothing to them.
- A Gateway-originated result has `isError: true`, one text block with a short message,
  `structuredContent: {"codemode": {"error": <code>, "detail": <string, at most 512 chars>, "call_state": <state>}}` and
  `_meta: {"io.github.wotjr1649.local-codemode/origin": "gateway"}`. It never carries downstream content. A downstream
  result that carries that `_meta` key is replaced by `ProtocolError` (`forge`).
- Codes: `InvalidRequest`, `AuthorizationDenied`, `Busy`, `Timeout`, `ResourceLimitExceeded`, `MetadataChanged`,
  `ServerUnavailable`, `ProtocolError`, `DownstreamError` (a downstream JSON-RPC error; detail holds its code and its
  message cut to 256 chars), `UnsupportedFeature`.
- `call_state` follows [ipc-protocol §5](../../specs/ipc-protocol.md#5-errors-and-result-status): `not_dispatched` only when
  refused before the downstream write; a deadline or connection loss after the write sends an MCP cancel notification
  and ends `outcome_unknown`. Nothing is retried automatically, read-only tools included.
- A downstream result type that the Host session's revision cannot express is replaced by `UnsupportedFeature` with
  `call_state: response_received`; a request the Host revision cannot express is refused before dispatch.

### R9. MCP generations and golden vectors

- The Gateway server's supported revisions are exactly `2026-07-28` and `2025-11-25` (the SDK default of five is
  overridden). Legacy initialize settles on 2025-11-25; 2026-07-28 requests carry their version in `_meta` and an
  unsupported version is rejected.
- Golden vectors: `crates/codemode-gateway/tests/vectors/<revision>/*.json`, each a Host request and the exact expected
  Gateway response as JSON values, covering every R4 tool, an R8 error, list and call in H, and each schema difference
  between the two revisions that touches tools or results. The pinned official schema commit and the schema files'
  SHA-256 are recorded in `tests/vectors/README.md`; schema files are not copied. The owner reviews the vectors before
  they become test inputs (D-11).
- Contract tests run the Gateway in-process against the synth binary, once with a Host client fixed to each revision.

### R10. doctor

`codemode-gateway doctor --profile <name>` prints one JSON object: root found, settings valid, profile mode and Host,
environment hint result (`contradiction` or `none`), synth executable present and not a link, rmcp version, supported
revisions. It reads no Host settings file and makes no downstream connection. Detecting a duplicate Host registration of
the same server ([gateway §7](../../specs/gateway.md#7-m2-design-inputs) item 11) moves to change 2.

### R11. Local records and the Host smoke

- With `record: true`, the Gateway writes one JSON file per process to `<root>/.local/runs/gateway/<UTC time>-<pid>.json`:
  profile, mode, Host, negotiated revisions on both sides, clientInfo name and version as reported, the hint result,
  request counts per method and error code. Never arguments, results, descriptions or environment values.
- Smoke (owner-run, synthetic only): each Host in G and in H with a session-scoped registration (Claude Code
  `--mcp-config <file> --strict-mcp-config`; Codex `-c mcp_servers.<id>...` overrides), files under `.local/`, no change
  to global Host settings. Tasks: list tools; G search, definition and `run_code`; H `echo`, `blocks`, `fail`, `medium`.
  Redacted observations go to `artifacts/m2-synthetic-gateway/verification.md`; nothing is claimed for unobserved
  combinations.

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

All tests live under `crates/codemode-gateway/tests/` unless named otherwise. AC-1–AC-9 are the intent's; AC-10 adds the child lifecycle that R6 requires.

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC-1 Trust review | Review record, `cargo deny` on the Gateway lock | Gateway `Cargo.lock` | Packages, versions and checksums equal the approved record; no unresolved advisory or yank | Build before owner approval |
| AC-2 Image isolation | Release build of both workspaces; `git diff --stat <base> -- Cargo.lock crates/codemode-{protocol,sandbox,worker,cli} .cargo rust-toolchain.toml` | Base and branch | `codemode.exe` and `codemode-worker.exe` SHA-256 equal; empty diff | Hash values in tracked files |
| AC-3 Mode and profile | `settings.rs`, `modes.rs` | Valid and invalid settings; G and H profiles; `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`; clientInfo match, mismatch, absent | G lists the three tools, H only allowed synth tools; invalid settings, contradiction and unknown profile refuse the start; mismatch refuses that request; absent is `UNVERIFIED` | Mode or allow entries taken from arguments, env or cwd |
| AC-4 Authorization | `broker.rs` | Not-allowed, unknown and allowed tools on every path | Not-allowed and unknown give `AuthorizationDenied` | Any downstream tools/call for a not-allowed tool (counted by synth) |
| AC-5 Budgets | `budgets.rs` | 34 concurrent requests; `slow`, `big`, `flood`, `notify`; 33 downstream requests; oversize input | `Busy`, `Timeout` with `outcome_unknown`, `ResourceLimitExceeded`, connection closed, `MetadataChanged` | Truncated success; automatic retry; synth restart |
| AC-6 Preservation and generations | `results.rs`, `generations.rs`, owner-reviewed vectors | `blocks`, `fail`, `rpc-error`, `forge`; both revisions | JSON-equal pass-through; R8 error shapes; vectors match | Downstream content in Gateway errors; a third revision accepted |
| AC-7 `run_code` unavailable | `modes.rs` | `run_code` in G | `UnsupportedFeature`, `not_dispatched` | Worker, child process or downstream request |
| AC-8 Host smoke | Owner-run R11 smoke | Both Hosts, G and H | Observations recorded in ignored evidence | Real servers, credentials or global Host settings changes |
| AC-9 Checks | AGENTS.md commands; the same three for the Gateway workspace; pre-commit hook | Branch head | All exit 0 | `--no-verify` |
| AC-10 Lifecycle | `lifecycle.rs` (runs the built executables) | Host EOF; Gateway killed | Gateway exits within 6 s; synth gone after either | A remaining synth process |

## Contracts changed

- [gateway](../../specs/gateway.md): a new section holds the binding contract of R2–R11 for the implemented part; the
  header and §7 say which inputs it settles and that the rest stays design input.
- [decisions](../../specs/decisions.md): D-13 records the four owner decisions of 2026-12-11.
- [product §3](../../specs/product.md#3-stages): M2 is delivered in two changes; the first needs no regate.
- [workspace](../../specs/workspace.md) §1 and §2: the second workspace, its dependency graph, the rmcp trust review rule
  (exact pin, review before download and build, lock equal to the record) and build commands; §3: Gateway records stay
  in `.local/`.
- [conformance C-23](../../specs/conformance.md#c-23): the advisory check also runs on the Gateway lock.
- [AGENTS.md](../../../AGENTS.md): the Gateway workspace commands and the read-first row. README.md and README.ko.md: status.

## Preservation

- The four core crates, the root `Cargo.lock`, `.cargo/` and the toolchain are unchanged (AC-2 diff), and the core images
  are byte-identical (AC-2 hashes), so the current gate row stays valid.
- IPC v1, [run-code §4](../../specs/run-code.md#4-mock-broker-registration-and-authorization) (the Mock Broker inside cli)
  and every existing test are unchanged and pass (AC-9).

# Plan: P4 server registry
Status: draft (owner decisions of 2026-12-18 applied)

## Goal

Land the registered-server registry, the multi-server downstream (background start, restart, a Job per link) and Learn as a registered HTTP server in the Gateway workspace, with the relay version 2 wildcard pair in the core's relay validation, as the [spec](spec.md) states, with the version 1 and 2 parsers, `--profile` and the compiled Learn origin removed. Session Streamable HTTP and the longer call deadline are the follow-up P4b, not this plan.

## Files and order

Gateway workspace unless named. Task 0 (owner-gated) is done; tasks 1–8 follow in order; each task ends with that workspace's `cargo fmt`, `clippy` and a targeted `cargo test` of what it touches, and the full lists run at the end. Interfaces are proposals the build confirms.

0. **Measurement before the build (S15, P4-11): done.** M1a, M1b, M1c, M2a and M2b ran under the owner's recorded authorization, by the lead in an owner-provided terminal pane (see Commands); results are in the ignored evidence. They revised S3: for `--host codex` the repository key is the Gateway's working directory at start. Not part of the build commit.

1. **Registry types, loader, decision (S1–S4, S9).**
   - `settings.rs`: version 3 gains `servers` and `repositories`; new `Registry` (effective entries, ID-ordered), `ServerEntry { id, transport, allow: Option<BTreeSet<String>> }`, `Transport::{Stdio { command, args, env }, Http { url, headers }}`, `Value::{Literal, Ref}`, a secret-holding type with no value in its `Debug` or `Display` (the URL and query included); `repository_key(host, source)` and the component-prefix, longest-match selection; the version 1 and 2 parsers, `Policy`, `Settings`, `TOOL_IDS`, `SERVER_ID`, `LEARN_ID` and the profile forms deleted. `Configuration::select` takes the `--host` value and the one source string read once by `main.rs` (`CLAUDE_PROJECT_DIR` for claude-code, the working directory for codex).
   - `broker.rs`: `Registration` over the registry, `decide` per the S2 table, `Principal { mode }`; `Grant`, `Grants`, `Selection`, the Learn constants and `Grant::call` deleted.
   - `start.rs`, `main.rs`: `Selector` reduced to the host, `--profile` a `Usage` error, `UnknownProfile`, `HintContradiction`, the profile hint and identity branches deleted; `main.rs` reads `CLAUDE_PROJECT_DIR` (claude-code only) and the working directory (codex only), and nothing else new.
2. **Child launch (S5, P4-5, P4-17).** `spawn.rs`: `Kind` keeps `Core` and gains one slot per effective server (an array of 8); bare-name resolution over the absolute `PATH` entries outside the working directory and the repository key; the `cmd.exe /d /v:off /s /c` path for `.cmd` and `.bat` with its refusals; `Spec` gains the declared environment and `env_block` writes `SystemRoot`, the present default-list variables and the declared entries, sorted case-insensitively; the leaf link check applies to the core and the Worker only; a nested kill-on-close Job per link, closed with the link; `reap` observes every slot against its one bound. Existing slot, Job-check and suspended-start behavior is otherwise untouched. New units `path_resolution_rows`, `cmd_shim_command_line`, `a_link_close_ends_the_grandchild`.
3. **Links, the shared budget and background start (S5 revisions, S7, S11 D6) — the largest change.** `guard.rs` and `downstream.rs`: `Link` (the per-server part of today's `Downstream`), `Downstream` holding the links and the per-session parts, a request-wide `RequestBudget` (messages, receive bytes, deadline, trip flags) that every link's `RequestReceive` references, `RequestScope` serving all links, `shutdown_until` and `exit_settled` over all links, `Launch` reduced to the registry plus the `Pipes` and `Remote` test seams chosen per server ID, the D6 change in `remote_lost`, the background start at `serve` start (30 s bound, charged to no request, a waiting request within its own deadline), the restart rule (at most 3 starts per process, none after a violation or negotiation refusal) and the older stdio revisions accepted through the legacy adapter, shown by the unit rows of `older_stdio_revisions_negotiate` (owner decision, instead of golden vectors). **Stop rule:** if the shared budget cannot be added without changing the guard's ordering invariants (the order gate, the single-use decision, the receipt and cancellation rules of [§12.9](../../specs/gateway.md#129-ordering-writers-receipts-and-cancellation)), stop and report; the fallback of P4-4 (a full budget per link) needs the owner's explicit approval.
4. **Registered peer (S6, S11 D4, D5).** `remote.rs`: an `Endpoint` (scheme, host, port, path, query, resolved headers) replaces the compiled constants; `Connector` dials that host, with the unchanged TLS configuration for `https` and plain TCP with the loopback-only resolution check for `http`; `admit` drops the tuple check; request bytes per S6; the D4 error-path framing and media rules (a non-JSON error body fails only its request) and the D5 `crlf_line` check. `dial_learn`, `HOST`, `PORT`, `PATH` and `Connector::learn()` go.
5. **Discovery, H and announcement (S8, S16).** `tools.rs`: `current_tools`, `search`, `definition`, `h_list`, `h_call` over the effective servers, a failing server left out and counted (the fixed line in `search_tools`), an unprojectable tool left out and counted, a list change ending only its request; `project`, `project_learn`, the compiled texts and the catalog `Listing` checks deleted; `host_tool` stays. `run.rs`: `announced` becomes a pure build of explicit pairs, one `*` pair per omitted-`allow` server and the two reserved pairs, sent as relay version 2. **Core (root workspace):** `codemode-cli` `relay.rs` validates and compares the wildcard pair (S16) and its relay vectors change their version number only; the root workspace's three commands run for this task. `server.rs`: the registration and downstream wiring.
6. **doctor and records (S12, P4-14, P4-16).** `doctor.rs`: remove `synth` and `profile`, add `servers` and `servers_unresolved`; `record.rs` keeps its schema, the revision slot follows S7 and records an older revision in the existing absent form.
7. **Tests, support and vectors (S13).** Retarget the Gateway tests listed in the spec table to version 3 with `synth` registered by path: `tests/support/{common,install,synth,legacy,learn_fake}.rs` (registration helpers, the `Install` and `Synth` copies, the scripted peers selected per server ID), `tests/{settings,authorization,lifecycle,install,learn,downstream,run_code,relay_exe,native_g,modes,generations,guard,doctor,relay}.rs` and the `#[cfg(test)]` modules of the files above. Add the new units and rows of the spec table. Keep every assertion whose behavior is unchanged; list every deleted or replaced test (name and reason) in the build report. No golden vector hash changes except vectors that hold a removed form's text, each listed for the owner's approval; the Learn request vectors stay byte-equal.
8. **Documents (spec "Contracts changed").** The gateway (including §11.3), run-code §5, conformance, workspace, product, native-gate, ipc-protocol and both READMEs (the omitted-`allow` warning, the Codex `env_vars` and `cwd` notes, P4b named as the main remaining refusals); the D-13 and D-16 supersession notes at closing; AGENTS.md only on the owner's request.
9. **Owner-gated, after the build and review (not part of the build commit).** The live run ([spec S14](spec.md)) needs its own recorded authorization and the owner-placed marker file. M1 and M2 are task 0.

## Git

Base `57968ee` (main after PR #18). Design branch `design/p4-server-registry`; the build branch is `feat/p4-server-registry`, cut from main after the design is approved and merged. No separate worktree. No auto-stage or commit: the owner asks for each commit, push and pull request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- The owner's answers to P4-1 to P4-18 (approved 2026-12-18 with the adjustments of the intent) and the approved design; the spec is the build input.
- The build is offline. The Gateway workspace builds with its own lock and target ([workspace](../../specs/workspace.md)); the root workspace changes only the relay validation of `codemode-cli` (task 5), and its three commands run.
- Golden-vector hashes: the owner approves any changed hash before the build uses it; the set check of `tests/support/learn_fake.rs` and `tests/generations.rs` keeps its rules.
- Git-free input: none (the project has Git; there is no REVIEW.md hash condition beyond the repository's `REVIEW.md` as committed).
- For the owner-gated step (M1 and M2 are done): the live run needs the network, a private fixture root under the repository's ignored `.local`, the staged Gateway build, the owner-placed marker file, the owner's authorization naming the exact messages, and no Native support recheck (it starts no Worker).

## Commands and expected assertions

Each through `tether --timeout SEC -- <cmd>` at about twice the expected time (over 10 minutes: host background with `--log`). Use pwsh 7.

```text
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')
cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check
cargo clippy --locked @gw --workspace --all-targets -- -D warnings
cargo test --locked @gw --workspace --no-fail-fast
```

Expected: each exits 0; every `test result` line shows 0 failed; the ignored counts equal the base (the live driver and the Native tests stay ignored); the normal counts change by the tests the build report lists. The root workspace's three commands run because `codemode-cli` `relay.rs` changes. Then the `rg` rows and the `git diff` rows of the spec table with their stated expectations, and a check that the Learn request vectors and their set hash are unchanged.

**M1 and M2 (task 0; done, results in the ignored evidence).** The lead runs these in an owner-provided terminal pane under the owner's recorded authorization, after design approval and before task 1. The registration is per session: a Claude Code `--mcp-config` file with `--strict-mcp-config`, and for Codex `-c mcp_servers.<id>.command=...` and `-c mcp_servers.<id>.args=[...]` if `codex --help` shows `-c`; otherwise the lead stops and the owner decides how. Each is a stdio entry whose command is `pwsh` running the reviewed probe below. No Host user setting is written. The probe does not speak MCP, so the Host reports the server failed; its result file is the observation. It prints no value:

```powershell
param([string]$Expected, [string]$Steer = 'C:\p4-steer')  # the repository path the Host session was started in
$n = { param($s) if ($s) { $s.Replace('/','\').TrimEnd('\').ToLowerInvariant() } }
$v = $env:CLAUDE_PROJECT_DIR
$k = if ($v) { $v.Replace('/','\') -replace '^\\\\\?\\','' } else { $null }
if ($k -and $k.Length -gt 3) { $k = $k.TrimEnd('\') }
$names = @(Get-ChildItem Env: | Where-Object { $_.Name -match '(?i)PROJECT|WORKSPACE|CWD|ROOT|CODEX|CLAUDE' } | ForEach-Object Name | Sort-Object)
[ordered]@{
  claude_project_dir_set = [bool]$v
  claude_project_dir_canonical = [bool]($k -and $k -match '^[A-Za-z]:(\\[^\\/:*?"<>|]+)+$' -and $k -notmatch '\\\.{1,2}(\\|$)')
  claude_project_dir_equals_expected = ((& $n $v) -eq (& $n $Expected))
  claude_project_dir_equals_steer = ((& $n $v) -eq (& $n $Steer))
  cwd_equals_expected = ((& $n (Get-Location).Path) -eq (& $n $Expected))
  canary_reference_set = [bool]$env:CM_P4_CANARY
  matching_variable_names = $names
} | ConvertTo-Json -Compress | Set-Content -LiteralPath (Join-Path $PSScriptRoot 'result.json')
```

Before each run the owner sets `CM_P4_CANARY=1` in the shell that starts the Host and adds it to no Host MCP setting. Runs in order, stopping at the first unexpected result: **M1a** Claude Code at this repository's root (already trusted; the probe records only Booleans and variable names); **M1b** the same from a subdirectory of it; **M1c** a throwaway synthetic repository under the ignored `.local` whose `.claude/settings.json` holds `"env": {"CLAUDE_PROJECT_DIR": "C:\\p4-steer"}`; **M2a** Codex at the root; **M2b** Codex from a subdirectory. If any Host shows a trust prompt in any run, the lead stops and asks the owner; the lead grants no trust. Recorded per run, as observations and never as PASS: the Booleans, the names list and the Host version. `canary_reference_set` shows whether a P4-6 reference reaches a process under each Host without `env_vars`; M1c tests the steering residual.

Expect for M1a and M1b: `claude_project_dir_set`, `claude_project_dir_canonical` and the equals Booleans, and the names list. Expect for M1c: `claude_project_dir_equals_steer` true shows that a repository's project settings can steer the key (the README residual applies); false with `claude_project_dir_equals_expected` true shows they cannot. Expect for M2a and M2b: the same Booleans, plus whether a name in the list carries the project path. The Codex source is the working directory at start (owner decision 2026-12-18, S3); nothing else in the build uses the working directory as a key (S5 reads it only to skip `PATH` entries).

**Live run (owner-gated; NOT_RUN until recorded).** Order: the owner's authorization (date, scope, exact messages), the built and staged Gateway, a private fixture root with a version 3 file registering the `learn` entry of spec S10, `doctor --host claude-code` shows valid settings, the effective mode H and `servers` 1, then the retargeted ignored driver (still gated by the owner-placed marker file `.local/learn-first-contact.authorized` and still driving the staged `codemode-gateway.exe serve` over stdio, now with `--host claude-code` and a version 3 file, not `--profile`; `cargo test --locked @gw --test learn_live -- --ignored --exact <name>`, the name fixed at build review). The background start sends the one `server/discover` at `serve` start (charged to no request). The driver's one Host `tools/list` then makes the Gateway send the one downstream `tools/list`. Expect negotiation 2026-07-28, an H listing that contains `learn__microsoft_docs_search` and `learn__microsoft_docs_fetch`, the process ended, no residue and no Host path or credential in any output. A stop at the first unexpected result; no retry.

## CI

None: the repository has no workflow. The required checks are the commands above, run locally before review and again on the final tree.

## Risks

- **Shared budget (task 3).** The guard's per-request counters, trip conditions and wakes are tuned for one connection; sharing them is the most invasive change and could weaken ordering or cancellation guarantees. Limited by the stop rule, by keeping each link's guard state and writer separate, and by running the existing guard, cancellation and budget suites unchanged against a single registered server before the two-server rows are added.
- **Background start (task 3).** Every Gateway start now spawns each registered stdio server and contacts each registered HTTP server (P4-17), without a user request; a slow or hostile server costs at most its 30 s bound and three starts, never a request's budget. Limited by the per-link bound, the restart cap, and the rule that a violation or negotiation refusal never restarts.
- **Launch widening (task 2).** PATH resolution and `cmd.exe` quoting let a settings string start more programs. Limited by absolute `PATH` entries only (never the working directory or the repository), the fixed quoting with `"`, `%`, CR, LF and NUL refused, strings that come only from user settings, and the Job per link.
- **Real servers.** A third-party stdio server that is slow to start for more than 30 s, prints non-protocol text to stdout, needs a session over HTTP or runs a tool for more than 5 s fails with an explicit error (named limits; P4b). The first real use is the owner's; automated tests cannot show it.
- **Secrets.** A derived `Debug` on a snapshot type, an error that formats an environment value, or a test failure message could print a value. Limited by the secret type having no value output, by the canary rows, and by the existing rule that errors and records are built from closed names.
- **Repository key.** A key that is wrong selects the wrong repository's registered servers (never an unregistered one); a Codex entry whose `cwd` is set changes the key (the P5 plugin entry must not set it). Limited by component-wise lexical match, no file-system resolution, the working directory read for codex only, and the README note on `cwd`.
- **Test rewrite breadth.** About fifteen test files and the support code change at once; a careless port could weaken a check. Limited by keeping each unchanged assertion, listing every deleted or replaced test, and the preservation rows.
- **doctor shape.** Removing `synth` and `profile` changes a documented output; the new members and the doctor tests change together, and the owner's answer to P4-14 decides it.
- **Live exposure.** The real endpoint sees the request time, transport metadata, the source address and the request; it cannot be recalled. Limited by metadata-only scope and the separate authorization; nothing in the build contacts it.
- Undo: revert the build commit; restore the removed parsers and the compiled origin from Git history. The live run's service-side effect is not undone by the plan. M1 and M2 register the probe per session only and write no Host user setting; their only leftovers are the probe result files and the throwaway M1c repository under the ignored `.local`.

## Dependencies

Design approval (the answers to P4-1 to P4-18 are recorded in the intent); the build, commit and push permissions; and, separately, the live-run authorization. P3 (merged, `57968ee`) is the base. P5 (Host plugins, `setup`, a default settings file, the OS-support check, release and attestation) depends on this change; P4b (session Streamable HTTP and the longer call deadline) lands before the first P5 release; M1 and M2 are done (results in the ignored evidence).

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/p4-server-registry/verification.md`, progress in `.work/p4-server-registry.md`, raw output and the private fixture root under `.local/`. Not opened or created by this draft.

## Decided

Owner (plugin-redesign, 2026-12-18): decisions 7, 9, 11 and 12 and the P4 row (registered servers in user settings, global or per repository path, stdio and HTTP, registration is the grant; profiles removed; synth not shipped; multi-server budgets, the launch contract, the HTTP scope and the repository key fixed in this spec; Learn as a registered HTTP server with D4–D6; the version 1 and 2 parsers and the compiled Learn origin removed; Codex measured, unknown means global only).

Owner (this change, 2026-12-18): P4-1 to P4-18 approved with the adjustments recorded in the intent: the compatibility widening is in P4 (PATH resolution, `cmd.exe` shims, the default environment, no leaf link check, every rmcp stdio revision, loopback `http`, a URL query); session Streamable HTTP is not; P4-17 (background start, 30 s bound, restart, at most 3 starts) is an owner decision on the P0 timing rule; P4-18 is the follow-up change P4b (session Streamable HTTP and the longer call deadline, before the first P5 release); the `*` announce pair and relay version 2; M1 and M2 run before task 1 by the lead in an owner-provided terminal pane, with no trust granted by the lead and no Host setting written; after M1 and M2, for `--host codex` the repository key is the Gateway's working directory at start (same rules as S3), and for `--host claude-code` it stays `CLAUDE_PROJECT_DIR`.

## Rejected alternatives

- Repository-file registration (`.mcp.json`, a project settings file) or any read of repository content to choose servers: contradicts R-08 and decision 7.
- The Gateway's working directory as the key for any host but Codex, `roots/list` or a project file as the repository key: undocumented or attacker-influenced; Claude Code documents `CLAUDE_PROJECT_DIR`; for Codex M2 showed the child starts in the session directory, so the working directory is its source (S3).
- A run-start listing to announce omitted-`allow` servers: a start and a send inside the preparation stage, a 62-pair lockout and a per-code counter set, for a case the wildcard pair covers with a small core change.
- A full budget per server: multiplies the approved caps by the server count.
- Keeping the version 1 and 2 parsers or `--profile` as test helpers: the tests move to version 3 with synth registered by path; a kept parser is a form to defend.
- Argument-level grants for registered servers: not in decision 7, and a tool-level list is what the user can state and review.
- A shipped or defaulted Learn entry: the default settings file is `setup`'s (P5).
- A credential store or secret broker: a dependency and a surface for P5 or later; references to environment variables are enough for P4.
- A shell launch or an unquoted `.cmd` line, a PATH search that includes the working directory or the repository, and a full inherited environment: they let repository or model content steer what starts or leak variables. The absolute-PATH resolution, the fixed `cmd.exe` quoting and the fixed non-secret default list are the reviewed form.
- Running registered stdio servers inside the MXC sandbox: it protects the Worker, not user-chosen servers, and is a separate product decision.
- A *silent* partial listing: the failing server is left out and counted, and `search_tools` names it with its error code, so the omission is visible; ending the whole request for one broken registration would hide every other server.
- Session-based Streamable HTTP in P4, and the longer call deadline: each needs its own review and the Gateway and core composition; both go together into the follow-up change P4b before the first P5 release. OAuth, proxies, system roots and TLS 1.2 stay later. Loopback `http` and a URL query are in P4 (P4-7).
- A record field for the repository key as the measurement tool: a record schema change for a one-time observation; the probe needs none.

Results go to the PR body or the report, never here.

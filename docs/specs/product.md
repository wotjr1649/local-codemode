# Product direction

- This document owns local-codemode's goals, non-goals, development stages, MCP version principles, deferred items and release conditions, value measurement, development operations and the requirement ID index (§8). It was set by the owner decisions of 2026-12-10 ([decisions](decisions.md) D-9–D-12). Each contract document owns its technical contract text, and the change spec of the relevant stage restates any contract not yet implemented.

## 1. Goals

Reach a state where Claude Code and Codex fetch the same read-only MCP data and return only the needed results and sources, and where direct calls (O), the Code Mode built into the Host apps (Claude Code, Codex) (Native), Gateway `run_code` (G) and Broker direct (H) can be compared by quality, cost and latency. Throughout, keep the following properties.

- Generated code runs only in a fresh Worker for each run. On Windows it is isolated with MXC Native PSEC and its capabilities are credited from the run's own observations, with no stored acceptance row ([native-gate](native-gate.md)).
- Every Broker path is authorized. Annotations, project content and tool output do not grant or widen permissions.

## 2. Non-goals

Not built now. Reopening one needs an owner decision, and an item listed in §5 must also meet its release condition.

- Persistent storage and resumption of run state (journal, Replay)
- OSes other than Windows, a second JS engine
- Worker reuse, cross-request caches of run results, Promise parallel calls (the in-memory catalog of server-provided tool metadata that backs discovery is not one of these: [R-07](#r-07), [gateway §12.7](gateway.md#127-catalog-projection-and-metadata))
- The product changing Host app settings (it only gives setup guidance)
- Remote or HTTP Gateway and session binding (the Gateway is stdio)
- Claims of full MCP conformance (only the supported subset gets contract tests)
- Web admin UI and resident services
- Mutating (write) tools and generic rollback
- Install or download code in the product (`serve` has none; the installer `scripts/install.ps1`, run by the user or by the plugin's background hook, is a separate script), mandatory dependence on WSL, Docker or VMs
- JIT, FFI, dynamic plugins
- A Broker inside the Worker (placing server connections, tokens or credentials in the Worker)
- Fuzzing (mass runs of generated input): it first needs an AGENTS.md revision and is done in a separate change

## 3. Stages

1. Documents: set this direction and the operating rules as a contract.
2. Maintenance: dependency updates (§7), conformance run automation, the subst drive-change Native test, n08 observation warm-up.
3. M2 synthetic Gateway: a fixed synthetic MCP server, `search_tools`, `get_tool_definition` and `run_code` of the stdio Gateway, H Broker direct (mock), contract tests for two generations, a Host app smoke that uses only synthetic tools. No real server or authentication. The synthetic server also goes through fixed local registration and allowlist authorization. M2 is delivered in two changes ([D-13](decisions.md#d-13)). The first covers the Gateway, the synthetic server, `search_tools`, `get_tool_definition`, H Broker direct and the smoke, with `run_code` listed but unavailable; it changes no core or Worker image and needs no new conformance run ([gateway §10](gateway.md#10-m2-first-change-synthetic-gateway-contract)). The second adds the `run_code` relay (reviewed fixed fixtures only until P3, then any code in the restricted Worker), the raised internal IPC version (2), Worker-side result conversion, in-code discovery and TS declarations, and the conformance run of the new core and Worker images ([gateway §11](gateway.md#11-m2-second-change-run_code-relay-contract), [D-14](decisions.md#d-14)). It claims no token or round-trip gain.
4. M3: server registration and authorization.
5. M4: connect real MCP servers and run the comparison of §6. M4 is delivered in several changes. The first (m4-learn-readonly, [D-16](decisions.md#d-16)) added the Gateway's connection to one fixed read-only server (Microsoft Learn) in H mode, proved against a synthetic fake only. Since [D-17](decisions.md#d-17) phase P4 (p4-server-registry) the Gateway uses the stdio and HTTP servers the user registers in the settings file, globally or per repository path, each with an optional `allow` list of tool names, in G and H; Learn is one such registered HTTP server ([gateway §10.2](gateway.md#102-settings-profiles-and-registration), [§13](gateway.md#13-m4-first-change-microsoft-learn-read-only-connection)). Since [D-17](decisions.md#d-17) phase P4b (p4b-session-http) an HTTP server may also speak the session Streamable HTTP of 2025-03-26, 2025-06-18 and 2025-11-25, and a direct call has a 40 s deadline (`run_code` execution 20 s). The comparison, including its G column, follows in a later change with its own approvals. From [D-17](decisions.md#d-17) phase P5 (p5-distribution) the product is installed from a release by `install.ps1`, with `codemode-gateway setup`, `doctor` and `version` for the offline parts and one Host plugin for both Hosts; the Host identity is taken from the first client identity and the OS check is the precheck plus the run-time probe ([native-gate §2](native-gate.md#2-support-and-refusal)). P5a is code, documents and fixtures; the release workflow, the release run, the Host smoke and publication are P5b and owner-gated (NOT_RUN until each is authorized).

Each stage proceeds only on the approval of its own change, and only an owner decision changes the order. The design input for the Gateway and Broker stages (M2–M5) is [gateway](gateway.md), and each change spec restates it.

- **M0 Native gate:** verifies IPC, policy, budgets and termination with a fixed own Worker. No JS or MCP execution. Moving to M1 requires N-01–N-09 all to be PASS ([native-gate §8](native-gate.md#8-acceptance-tests-and-residual-risks)).
- **M1 restricted JS:** pure computation and input/output of the [D-8](decisions.md#d-8) engine and mock `tools.call`. No JIT, FFI, dynamic modules/files/network/Shell/plugins ([run-code](run-code.md)).
- **M5 Windows verified build:** prepared only after M4 and all distribution, support-table, no-install and no-transmission gates have passed. It covers the real paths of both Hosts (per G/H mode), verification of the same distribution candidate in a clean environment on the development PC, non-elevated, installed into a fresh install root from the release assets (p5-distribution P5-9, which amends [D-6](decisions.md#d-6) at closing; no separate standard account) with evidence for the minimum and supported combinations, distributables, the support table, no transmission and regression, the verified-build gates N-11 and N-12 ([gateway §8](gateway.md#8-authorization-and-verified-build-gates-and-host-support-table)), and the release conformance run on the distribution build ([native-gate §4](native-gate.md#4-capability-acceptance)). Unverified OS/CPU/Host combinations are not declared supported. 10,000 repetitions and 4/8/16 concurrent load run only after a separate finite load profile and safety limits are approved (§5). Actual publication or upload needs separate approval.

## 4. MCP version principles

- The Gateway (server) and Broker (client) prefer the latest verified revision (currently 2026-07-28) and explicitly support an approved subset of the previous generation (2025-11-25 and earlier). Version selection between Host app and Gateway and between Broker and upstream are independent of each other.
- A latest-generation feature that the previous generation cannot express is refused if it can be detected before dispatch; if it is found after dispatch, it is returned with its effect state preserved. It is not flattened into success text.
- Cache hints stay conservative (list TTL 0, private). The SDK's implicit cache is turned off.
- The generation a Host app connected with is judged only by actual observation, and doctor reports it. If the previous generation is observed, only manual setup guidance based on the Host app documentation is shown, and a feature still in development is marked as such. The product does not change Host app settings.
- Removing previous-generation support is a separate decision.
- A registered HTTP server is spoken to in 2026-07-28 and, after a legacy signal, in 2025-11-25, 2025-06-18 and 2025-03-26 with a session (P4b, which widens owner decision Q1 of [D-16](decisions.md#d-16)): 2024-11-05 and any other era are refused before tool traffic. A registered stdio server is spoken to in 2026-07-28 or any earlier revision the SDK defines ([gateway §10.9](gateway.md#109-mcp-generations-and-golden-vectors)). This narrows the dual-era rule above for the downstream side only; the Host side keeps both generations.

## 5. Deferred items and release conditions

| Item | Boundary to keep now | Release condition |
|---|---|---|
| Run-record DB | Define run and call IDs, event order, end status, and the distinction between dispatch and effect by meaning only. Arguments, raw results and credentials are not put in events. | When lookup and resumption after restart become a mandatory requirement and the owner approves the persistence, retention, deletion and sensitive-data policy |
| Replay | Define re-execution, record lookup and resumption after interruption as different features, and forbid automatic re-calls of non-idempotent calls and calls with unknown results. | When the work to recover, the reproduction scope and the external idempotency strategy are set and crash tests for persistent records are designed |
| Second engine (V8 etc.) | Keep the engine inside the Worker and do not expose engine types in core or protocol. | When compatibility or performance problems are measured on representative work, and it is still a gain after counting trust review, memory limits and the cost of re-proving the gate |
| OSes other than Windows | Keep the direction in which the MCP and Gateway layers depend on a platform-isolation core, and refuse explicitly when a capability is missing. | When there is real demand, per-OS guarantees, distribution and test environments, and owner approval (each OS gets a verified core) |
| Worker reuse | Keep request state from leaking outside the Worker and build no pool API. | First a decision changing the "fresh Worker for each run" rule is needed. After that, when state and permission residue, cumulative limits and termination guarantees can be proved again |
| Cross-request cache | Distinguish tool metadata from run results, and document the invalidation boundaries driven by authorization principal, revision and policy changes. By owner decision (2026-12-20) a catalog of server-provided tool metadata may back discovery, including `tools.search` in a run: its limits, expiry, invalidation and separation are in [gateway §12.7](gateway.md#127-catalog-projection-and-metadata), and run results, definitions, Host input and any state of an earlier run stay out of anything a run can see. | For tool metadata, replaced by that decision and those limits. For run results (and any other cache): when cost is measured repeatedly on approved real read calls and TTL, total size, invalidation and separation policies are agreed |
| Promise parallel calls | Preserve call IDs, call budgets and the attribution of late responses after cancellation, and add no concurrent execution hidden behind the sequential API. | When sequential waiting on independent I/O is a measured bottleneck and there is an approved stage that verifies concurrency limits, total deadline and upstream limits together |
| Concurrent Workers in a session | P0 is one Worker ([ipc-protocol §3](ipc-protocol.md#3-p0-limits), [run-code](run-code.md)). The conformance-only two-Worker profile (`concurrent-isolation`) is isolated inside that test and does not widen the product profile ([D-6](decisions.md#d-6)). | A four-Worker-per-session profile or a 4/8/16 load study is deferred input and needs its own approved change. Passing the two-Worker test does not lead to automatic progression. The release condition of Promise parallel calls stays as in the row above |
| Host-level gaps of the first Host smoke (v0.1.1) | Keep the recorded status: runbook items U1-U12 unverified (notably busy-update deferral under Codex, the no-root recovery state and the per-mode tool names Claude Code shows); the spaced plugin path unverified under Codex, which copies plugins to a space-free cache; the hook's "update deferred" line not seen at the Claude Code level and no stale-version notice in Codex (both documented in the README); the installer and hook comments still saying the redirect host was not observed; `claude plugin validate` directory checks reporting no icon and undeclared network hosts. | Rechecked in the next release's Host smoke; the comment fix joins the next release that changes code; the listing items are resolved before any marketplace listing. |

- **Candidate OSes other than Windows:** the candidates are seccomp+Landlock+no_new_privs on Linux and Seatbelt+supervision on macOS. Kernel ABI, distribution, macOS version and CPU minimums are not settled. Each OS is supported only after, following Windows, it gets its own environment scope and change approval starting from a native backend and fixed Worker and passes the same N gates (resources, parent death, service bypass, reclamation, distribution); Windows results and the meaning of the Windows SDK or Job are not used as porting evidence. An environment that cannot be supported refuses to run and is not put on the support list ([R-03](#r-03)). External bwrap or VM installation is not made a product run condition, and no VM is used. Passing another OS's gates is separate from completing the Windows verified build.
- **Second engine:** the engine-selection criteria (any single failure means it is not adopted) are in [workspace §2](workspace.md#2-cargo-and-package-boundaries).

## 6. Value measurement

- In M4, compare O/Native/G/H on small tasks. The non-inferiority margin and number of repetitions are set through the owner UI before the experiment, and measurements go only in git-excluded records.
- Up to the synthetic stage, keep the P0 limits ([ipc-protocol §3](ipc-protocol.md#3-p0-limits)) and synchronous `tools.call`. If measurements show a bottleneck, revise through a contract and evidence.

## 7. Development operations

- Support minimums are not relaxed: the release, build family and revision rule of [native-gate §2](native-gate.md#2-support-and-refusal) is checked by `doctor` and the conformance probe, and a release that is not listed is unsupported.
- A change that alters the core or Worker image is covered by running the conformance cases again on the new bytes ([native-gate §4](native-gate.md#4-capability-acceptance)), whatever crate caused it. Dependency resolution in the shared lockfile and revisions of the protocol or relay contract change core and Worker. The purpose of shipping the Gateway as a separate executable is to avoid those reruns for releases that change only the Gateway; M2 either shows a way for Gateway dependency updates not to change the core and Worker images (for example separate dependency resolution, a workspace revision) or reruns conformance when they do change.
- Conformance rerun cost is reduced as follows.
  - The conformance commands are the fixed list of [conformance §2](conformance.md#2-commands). Elevated runs and the owner-run cases are the owner's part.
  - Everyday development uses Debug and the fake Backend; Release and conformance runs are done only for a stable final candidate.
  - Group routine dependency updates in the [monthly maintenance window](decisions.md#d-12). A Windows update or restart is outside the project and is never a prerequisite for the monthly review. If the host build changes, `doctor` and the conformance probe judge it by the existing support rule.
- A conformance rerun outside the cycle happens only for a security advisory, an urgent OS update, a fix of an important core defect, an error in the evidence, or an owner decision recorded for a milestone change ([D-12](decisions.md#d-12), [D-14](decisions.md#d-14) item 10).
- Dependencies are updated only after trust review (public advisories, source, build scripts, proc macros, native libraries). windows-sys (FFI), mxc-sdk (PSEC SDK, pinned to a reviewed release commit, never an unreleased commit on main), rquickjs (engine) and rmcp (MCP SDK) are reviewed separately.
- Dependabot ([.github/dependabot.yml](../../.github/dependabot.yml); that file owns the settings) is weekly candidate discovery. Its PRs, grouped PRs included, are not trust approval, and there is no automatic merge. Dependabot alerts and security updates stay on.
  - Indirect dependencies that exist only in the lock also count as candidates. Dependencies excluded from groups (the separately reviewed core dependencies above) are not left out of updates; they get individual PRs.
  - Grouped minor updates of 0.x are reviewed, because they are no Cargo compatibility guarantee.
  - Dependabot can fail to create a PR for a git-pinned dependency (mxc-sdk), so it is checked manually in the monthly maintenance window.
  - A rust-toolchain PR changes only `rust-toolchain.toml`, so a person aligns `rust-version` in `Cargo.toml` and the check commands.
  - Because a merge that changes the core or Worker image needs the conformance rerun (above), a Dependabot PR must not be merged outside trust review and that rerun.

## 8. Requirement IDs

The current form and owning document of the foundation requirements R-01–R-16. The owning document sets the text; where this index differs, the owning document prevails.

| ID | Current requirement | Owner |
|---|---|---|
| <a id="r-01"></a>R-01 | Be reused across many projects and MCP servers as an independent local Rust Gateway, without requiring individual MCP servers to implement Code Mode | §1, [gateway §1](gateway.md#1-execution-modes) |
| <a id="r-02"></a>R-02 | Work without a separate Sandbox, VM, resident service or administrator rights, and do not change existing Host security settings | [native-gate R-02](native-gate.md#r-02) |
| <a id="r-03"></a>R-03 | A supported OS must satisfy the same contract for mandatory capabilities, results, security, errors, refusal and termination; an environment that cannot be supported refuses to run and is not put on the support list. OSes other than Windows are deferred | §2, §5 |
| <a id="r-04"></a>R-04 | Windows support minimums and release and build verdicts; success on one PC is not widened to other combinations | [native-gate R-04](native-gate.md#r-04) |
| <a id="r-05"></a>R-05 | MXC Native PSEC only, no fallback, refuse before payload delivery if it cannot be applied or verified | [native-gate R-05](native-gate.md#r-05) |
| <a id="r-06"></a>R-06 | The stage order is §3; each stage proceeds only on the approval of its own change, and only an owner decision changes the order | §3 |
| <a id="r-07"></a>R-07 | A fresh Worker for each run (One-shot) and the Native blocking scope. No cross-request state visible to generated code, and no Worker reuse; the one exception is the catalog of server-provided tool metadata that backs discovery, including `tools.search` in a run ([gateway §12.7](gateway.md#127-catalog-projection-and-metadata)), and no run result, definition, Host input or state of an earlier run is visible to a run | [native-gate R-07](native-gate.md#r-07), §2, §5 |
| <a id="r-08"></a>R-08 | Authorize everything from server registration, startup and authentication to every tool call by trusted settings and the intersection of permissions; the repository, Worker, MCP responses and annotations grant no permission | [gateway §2](gateway.md#2-server-registration-and-authorization), Mock before M2: [run-code §4](run-code.md#4-mock-broker-registration-and-authorization) |
| <a id="r-09"></a>R-09 | The first real MCP uses only explicitly allowed read-only servers, accounts, targets, tools and arguments, and blocks mutating, Shell and permission-widening calls | [gateway §2](gateway.md#2-server-registration-and-authorization), §3 M4 |
| <a id="r-10"></a>R-10 | Provide progressive definition exposure and in-code intermediate processing, and measure O/Native/G/H. No savings rate is promised in advance, and a G advantage is used only within the claim rules | §6, [gateway §6](gateway.md#6-claim-rules-and-measurement) |
| <a id="r-11"></a>R-11 | MCP transport, negotiation and result preservation, authorized routing or explicit non-support of Resources/Prompts, the same authorization and budgets on every path, no silent dropping of results | §4, [gateway §5](gateway.md#5-staged-mcp-and-js-capabilities-and-preservation) |
| <a id="r-12"></a>R-12 | Real enforcement and reclamation of input, output, time, memory, tool/bridge call, queue and concurrency budgets; external MCP cancellation and unknown results are distinguished from Worker termination and not re-run automatically | [native-gate R-12](native-gate.md#r-12), [ipc-protocol §3](ipc-protocol.md#3-p0-limits), [gateway §3](gateway.md#3-budgets), [§4](gateway.md#4-external-call-semantics) |
| <a id="r-13"></a>R-13 | No diagnostic data transmission; no product diagnostics mixed into approved MCP traffic | [native-gate R-13](native-gate.md#r-13), [gateway §2](gateway.md#2-server-registration-and-authorization) |
| <a id="r-14"></a>R-14 | Pin SDK, JSON contract, commit, features, build environment, toolchain, dependencies and distributable hashes, and verify with the same artifacts | [native-gate R-14](native-gate.md#r-14) |
| <a id="r-15"></a>R-15 | Reviewed fixed synthetic checks on the current PC, no VM, unmet mandatory gates are BLOCKED | [native-gate R-15](native-gate.md#r-15) |
| <a id="r-16"></a>R-16 | Each session has one code-execution owner: G by default, H optional, X deferred; the mode is set only by trusted user settings | [D-5](decisions.md#d-5), [gateway §1](gateway.md#1-execution-modes) |

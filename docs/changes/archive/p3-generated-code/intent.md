# Intent: P3 generated code through `run_code`
Status: draft

## Problem

[plugin-redesign](../plugin-redesign/intent.md) phase P3: after P2 the core and sandbox run from an install layout, but `run_code` still runs only seven reviewed fixtures, so the product cannot do what it exists for. Code facts are at `84b8f4d`:

1. **Core hash list.** `RELAY_FIXTURES` in `crates/codemode-cli/src/relay.rs` lists seven SHA-256 values, and `listed()` refuses any other code with `InvalidRequest` at `Validated` before a probe or a Worker. The ignored real-core Gateway tests send `1+1` as the "refused" case.
2. **Gateway grant.** `Grant::RunFixed` (`broker.rs`, `settings.rs`) gates G `run_code` under a version 2 policy at the user, Host and profile layers; the version 3 loader inserts it for G. The decision text is [gateway §12.5](../../specs/gateway.md#125-the-decision) "Local run grant".
3. **Model-facing text.** The G tool description says "Runs a reviewed fixed script ...; any other code is refused." (`tools.rs`, three golden vectors). Several specs, D-14, E-07, C-17 and the README state the fixed-fixture scope.
4. **Evidence for arbitrary code.** The JS-surface evidence is shaped for fixtures: the `surface` fixture probes 24 named globals for `undefined` and the `js::edge` tests are runtime cases. No test shows that no other global exists, that dynamic `import()` fails, that hostile source text (deep nesting, a huge literal) ends as an error, or that engine error text and `stack` carry no Host path. P2's Native list ran one `run-code` fixture; the seven-fixture set is a P5 item.
5. **Downstream.** Only synthetic tools exist until P4; the approved Learn calls stay as they are.
6. **Failure text.** On a failed run the model-visible text block of `run_code` is only the code's fixed message (`result.rs`, `run.rs` `failure`), and `structuredContent` carries the core's error and the cleanup state. The Host smoke (stage B, Claude Code; revision in the evidence) showed that Claude Code does not surface `structuredContent` of an `isError` result, so the model saw only "The script failed with a runtime error." and could not fix its own code.

## Outcome

In mode G, `run_code` runs model-generated JavaScript in a fresh MXC Worker on the unchanged P0 path, and the product has no fixture list or run grant:
- The core's `relay` accepts any code that passes frame, `announced` and size validation (64 KiB code, 1 MiB request). `RELAY_FIXTURES` and `listed()` are gone; `1+1` completes.
- The `run-fixed` grant is gone from the code and the grammar. G `run_code` is allowed by mode alone, so G works with no servers; H still has no `run_code`.
- The `run_code` description tells the model the true surface and limits.
- A failed run's text block also carries the error code, the stage, the core's error message (for a script exception the Worker's own text) and the cleanup state, so the model can read why its script failed.
- The fixtures stay as files and as test inputs (Worker tests, core unit tests, ignored Native tests).
- The safety basis is written down layer by layer ([spec J4](spec.md)), each layer has a check, and the gaps found are closed by tests or a named later phase.
- The P0 caps, the Worker's isolation, the IPC and the P2 residual-risk model do not change.
- Generated code runs on this PC only in an owner-authorized Host smoke whose steps are listed in the [plan](plan.md); every unrun item is NOT_RUN.

## Affected users and systems

Core: `codemode-cli` (`relay.rs` and its tests, and the relay vectors that rely on the removed refusal). Gateway `run.rs` `failure` (P3-9). Worker: `codemode-worker` `js.rs`: the J5 tests plus the Promise-completion check in `output`. Gateway workspace: `broker.rs`, `settings.rs`, `tools.rs`, `run.rs` unit rows, the tests that name the grant or send an unlisted code (`authorization.rs`, `learn.rs`, `relay_exe.rs`, `native_g.rs`), the relay and G vectors listed in spec J3, and the failed-run vectors and text assertions of spec J11. Documents: gateway, run-code, native-gate (the test-contract bullet and E-07), ipc-protocol, conformance, product, decisions and both READMEs (the spec lists each). No change to `codemode-protocol`, `codemode-sandbox`, the relay frames (version 1) or the IPC.

## Constraints

- The decisions and the threat model of [plugin-redesign](../plugin-redesign/intent.md) and [D-17](../../specs/decisions.md#d-17) bind; this change restates none of them. Kept in every form: MXC Native PSEC only with no fallback or elevation, refusal before payload when the sandbox or a Ready observation cannot be verified, a fresh Worker per run, restricted JS ([D-8](../../specs/decisions.md#d-8)) and the P0 caps, one Broker decision with denial first, no diagnostic transmission, R-08, and an unrun check is never PASS.
- The P2 residual risks stay and are not claimed closed: service-mediated requests (WinHTTP PAC and WebDAV) and pipes open to ALL APPLICATION PACKAGES. The restricted JS surface is their first layer: generated code has no API that reaches them, so only an engine escape would.
- Until P4 downstream tools stay synthetic (synth and mock) and the Learn calls are unchanged. No real MCP server, network or Host setting is touched by the product.
- Automated tests on this PC keep fixtures and synthetic tools. They start no core, Worker or Native Job, and run only reviewed fixed own strings in the cargo test process (as `js::edge` does). Generated code runs on this PC only in the owner-authorized Host smoke of the plan.
- No new dependency, crate or engine change; the pinned engine of D-8 stays.
- Native steps follow AGENTS.md: this PC's support conditions rechecked first, the synthetic smoke Worker first, a staged copy under the repository's ignored `.local`, no VM, a stop at the first unexpected result.

## Decisions

Owner-approved in plugin-redesign decision 6 and 11 and the P3 row: `run_code` runs model-generated code only inside restricted JS, the MXC Worker and the caps; the `run-fixed` grant is removed; fixtures stay as test inputs; generated code runs on this PC only in an owner-authorized Host smoke or use. Owner decision 2026-12-18: all proposals P3-1 to P3-8 below are approved, with the design review's adjustments written into each row. Owner decision 2026-12-18 (after the stage B finding): P3-9 below is approved. The Host smoke itself (stage A and stage B) is a separate owner approval after the build and the review.

| # | Approved proposal | Consequence |
|---|---|---|
| P3-1 | Delete `RELAY_FIXTURES`, `listed()` and the "not a reviewed fixture" refusal; keep every other relay validation. | **Approved.** The core image changes, and unlisted code now runs in a Worker; the Worker stack and the caps are the only barrier. The relay vectors that replay the removed refusal change (spec J3). |
| P3-2 | Delete the `run-fixed` grant outright: the enum member, the name in the grammar, the v3 insert and the v2 layer rule; G `run_code` is allowed by mode. | **Approved.** A version 2 file that names `run-fixed` becomes `SettingsInvalid` and many Gateway test files drop the token; `Grants::only` takes its Learn mask from the Learn grants so no grant shifts across the synth/Learn split; version 2 stays synthetic-test-only until P4 removes it. |
| P3-3 | Replace the `run_code` description (text in spec J3). | **Approved.** The model-visible text and the golden vectors that hold it change; their new hashes need owner approval in the build. |
| P3-4 | Add Worker unit tests for the generated-code surface (allow-list of global names, dynamic import and Promise completion values, hostile source including regular-expression and `JSON.parse` nesting, error and stack text, deep completion value, Promise callbacks) and fix in P3, by the smallest change, any defect they show. One change is planned: a Promise completion value ends as `RuntimeError` (P3-5). | **Approved.** The Worker image changes by that one check (no extra cost after D-17); any further fix is reported to the owner. |
| P3-5 | Keep the P0 caps and the surface as they are: no `input` global, no Promise job pump, no async `tools.call`, no new API; the description says so. A completion value that is a Promise ends as an explicit `RuntimeError` (one check in `output`). | **Approved.** Code that needs more than 5 s, 32 calls, `input` or `await` ends with an explicit error; each is a later revision with its own evidence. |
| P3-6 | Keep the Worker's exception text verbatim (at most 1 KiB) in `run.error.message` and document it as script-controlled; every other message stays a fixed or redacted code. | **Approved.** The model sees its own exception text (debuggable); the Worker holds no Host data, which P3-4's path test shows. |
| P3-7 | Run the existing advisory procedure [C-19](../../specs/conformance.md#c-19) once for the pinned engine (rquickjs =0.15.0, QuickJS-NG `d06a85c`) before the Host smoke; an advisory that applies blocks the smoke. | **Approved.** One lookup of public sources with no private data; the engine is not changed in P3 and the smoke may end BLOCKED for an owner decision on the engine ([D-8](../../specs/decisions.md#d-8)). |
| P3-8 | Host smoke in two stages, under its own owner approval: (A) no model: the existing ignored `native_g` test `fixed_fixtures_end_to_end`, with its `1+1` row now `completed` and the `cpu`, `memory` and one nesting-snippet rows added; (B) one Claude Code session started with a per-session MCP config that names only the staged Gateway and with built-in tools off, so model-written code reaches only `run_code`. Codex waits for the plugin phase. | **Approved.** Stage B uses a per-session MCP config with built-in tools off, so model-written code can only reach `run_code`; no Host setting is written; the Codex G path stays unobserved until P5. |
| P3-9 | The failure text block of `run_code` also carries the error code, the stage, the core's `run.error.message` and the cleanup state, in one fixed format ([spec J11](spec.md)). `structuredContent`, Gateway-owned results without a `run` object and successful results do not change. | **Approved (owner, 2026-12-18, after stage B).** The model sees the Worker's exception text (script-controlled, at most 1 KiB, no Host path, J7) and fixed core literals; this adds no exposure, because tool output already reaches the model through successful results. The golden vectors that hold a failed run's text change and need owner approval of their new hashes; a stage B re-check of prompt 4 is an owner action. |

## Open questions

None.

## Named limits

Recorded, not open questions:
- The Native evidence for the engine and OS limits on generated code is this PC's staged build only; the seven-fixture set, the elevated-Host check, N-08 coverage of the relay path and full conformance on release bytes are P5.
- A QuickJS memory-safety bug reachable from JavaScript would give code execution inside the Worker; the Worker's isolation (P2) is the next layer and the P2 residual routes are then reachable. C-19 checks known advisories only.
- The core's developer `run-code --code FILE` path prints a debug form of its own error on stderr; it is a developer path, not the relay (the Gateway discards core stderr), and P3 leaves it.

## Acceptance criteria

- Each row of the [spec](spec.md) acceptance table has its own evidence; a row not run is NOT_RUN, and no Native or Host item is PASS without its recorded run.
- The three root commands and the three Gateway commands of [AGENTS.md](../../../AGENTS.md) exit 0, every `test result` line shows 0 failed, and no test is newly ignored.
- The searches of the spec find no `RELAY_FIXTURES`, `listed` admission, `RunFixed`, `run-fixed`, "reviewed fixed script" or "reviewed fixture" as a current rule in code, specs, READMEs or vectors, and `git diff` against the base is empty outside the listed files and documents.
- The Host smoke list of the plan is complete, gated by the owner's separate approval and runs after the build and the review; its results go to the evidence record, not to the plan.

## Scope, exclusions, dependencies and permissions

In scope: spec items J1–J9 and the lasting text of J10. Out of scope, one line each: registered servers, real downstream tools, credentials and the real-server error text (P4); an `input` global, Promise jobs or an async `tools.call`, and any change of a P0 cap (a later change with a profile revision and evidence); the seven-fixture Native set, N-08 coverage of the relay path, the elevated-Host check, the Codex smoke and full conformance on release bytes (P5); an engine upgrade (a dependency review of its own). Depends on P2 (the install layout, per-run deny list and run locks, its implementation PR #17) and on P2's Native list having run: without it the Host smoke is BLOCKED. Needs owner authority: design approval, the build, local commit and push, and, as a separate approval after the build and the review, the Host smoke (stage A and stage B). Builds and tests run offline on synthetic inputs and touch no real install or state.

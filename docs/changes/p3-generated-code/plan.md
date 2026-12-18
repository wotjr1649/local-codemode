# Plan: P3 generated code through `run_code`
Status: draft

## Goal

Land [spec](spec.md) items J1–J11 on a build branch in small steps, each with its own check, then run the owner-gated Host smoke on this PC. Intent: [intent](intent.md). The proposals P3-1 to P3-8 are owner-approved (2026-12-18, with the design review's adjustments), and P3-9 (2026-12-18, after the stage B finding). The Host smoke is a separate owner approval after the build and the review.

## Files and order

Line numbers are hints; the build verifies them. Search first, then edit: `rg -n -e RELAY_FIXTURES -e "fn listed" -e RunFixed -e run-fixed -e "reviewed fixed script" -e "reviewed fixture" crates docs/specs README.md README.ko.md`.

1. **Core relay (J1, P3-1).** `crates/codemode-cli/src/relay.rs`: delete `RELAY_FIXTURES`, `listed()`, the refusal at the end of `validate` and the unit `relay_fixtures_match_reviewed_files`; rename `a_listed_fixture_without_capabilities_is_missing_capability`; add `unlisted_code_is_admitted_to_probe`. Drop imports that only the list used. Nothing else in `run_code.rs` or the sandbox changes; the relay vector rows of J3 change with this step (`cargo test --locked -p codemode-cli --bins` replays them).
   Check: `cargo test --locked -p codemode-cli --bins`.
2. **Worker check and evidence tests (J5, J6, P3-4, P3-5).** `crates/codemode-worker/src/js.rs`: the Promise-completion check in `output` before `json_stringify` (`if value.is_promise()` throws a TypeError, "the completion value is a Promise; await and Promise jobs are not supported", which `classify` turns into `RuntimeError`), and a `generated` test module with the six tests of J5 and the compiled allow-list of global names (taken from the engine's own list in the first run, then reviewed by hand against ECMAScript). A failing test is a finding: report it, fix by the smallest change, rerun.
   Check: `cargo test --locked -p codemode-worker` (name filter `generated` without `--exact`; at least 6 selected).
3. **Gateway grant (J2, P3-2).** `crates/codemode-gateway/src/broker.rs` (enum member, `parse`, `effective`, the `Target::Run` condition, `Grants::only` near `:97` with one Learn mask built from the four Learn grants instead of the `0x0f`/`0xf0` nibbles, and the name table and bit-count unit near `:614`, now seven bits), `settings.rs` (`Allowed.run`, the `grants` check, the v3 insert near `:434`, the G comment near `:504`). Tests: `authorization.rs` (the `run-fixed` pushes and the grant rows: the denial rows go, `g_run_code_needs_no_grant` is added), `learn.rs` (the two invalid-list rows now name an unknown grant for `run-fixed` or are dropped if they only tested placement), `settings.rs` units (`run_fixed_is_an_unknown_grant`), `run.rs` units (the `RunFixed` inserts and the grant matrix near `:10076` lose the grant axis), `broker.rs` unit `run_target_needs_only_mode_g`. No test is weakened except by deleting the grant axis.
   Check: `cargo test --locked @gw --workspace --no-run`, then the targeted suites.
4. **Description and vectors (J3, P3-3).** `crates/codemode-gateway/src/tools.rs` line `:78`; the three description vectors and the relay and G vectors of spec J3 (the non-fixture trigger replaced by a repeated `announced` pair, with its `purpose` and core message), and `crates/codemode-gateway/tests/vectors/README.md`; unit `run_code_description_is_the_spec_text`. List the changed vector hashes for the owner's approval; do not approve them.
   Check: the vector suites, `cargo test --locked -p codemode-cli --bins` and `git diff` of `crates/codemode-gateway/tests/vectors` (only the description string and the replaced trigger rows).
4a. **Failure text (J11, P3-9).** `crates/codemode-gateway/src/run.rs` `failure` (the text block of a failed result that carries a `run` object, in the exact three-line format of spec J11, `tools::sanitize` plus the newline step); unit `failure_text_carries_the_core_error` (rows of the spec acceptance row, and the no-`run` and successful results unchanged); the exact-text assertions of the existing tests that read a failed run's block (found by search in the build: `tests/run_code.rs`, `tests/authorization.rs` and the unit rows of `run.rs`); the vectors `2025-11-25/g-run-code.json`, `2025-11-25/g-run-code-legacy-synth.json`, `2026-07-28/g-run-code.json`, `2026-07-28/g-run-code-legacy-synth.json`, `2025-11-25/g-no-servers.json` and `2025-11-25/g-discovery.json` (the text block of each failed run only) and, in `crates/codemode-gateway/tests/vectors/README.md`, their section 7 hashes and one item beside item 4 stating the J11 text form of a failed `run_code` result; gateway `docs` text is step 6. List the new hashes for the owner's approval; do not approve them.
   Check: the Gateway test suites including the vector replay, and `git diff` of `crates/codemode-gateway/tests/vectors` (only the text block of a failed run in those six files, on top of step 4).
5. **Real-core Gateway tests (J1, J2).** `relay_exe.rs` and `native_g.rs` (ignored): the `1+1` rows expect `completed`, cleanup `verified`, value `2`; `fixed_fixtures_end_to_end` adds, after `throw`, the `cpu` and `memory` fixtures (`failed`, `ResourceLimitExceeded`, cleanup `verified`) and one reviewed inline snippet of 60 000 nested `(` (the code J5 records for the same string, `RuntimeError` expected). They stay ignored and unrun.
   Check: `cargo test --locked @gw --workspace --no-run`.
6. **Lasting text (J10).** The passages under the spec's *Contracts changed* (the native-gate test-contract bullet and E-07 included, and the failure text block of gateway §11.9); `decisions.md` at closing only. Check: link and anchor search; English in specs and README, Korean README updated in the same diff; the search of the spec finds no `run-fixed`, `RELAY_FIXTURES` or "reviewed fixed script" outside history text.
7. **Full run and review.** The commands below, the searches and `git diff` rows of the spec, then an independent review of the diff against the spec and the AGENTS.md boundaries. Record the passed and ignored counts before step 1 and after.
8. **Engine advisory check (J8, P3-7).** [C-19](../../specs/conformance.md#c-19) run once for the pinned engine, recorded in the evidence record. Runs before H0.
9. **Host smoke (J9, P3-8).** Only after steps 1–8, the review, the owner's separate explicit authorization of the smoke and P2's Native list on record; the list below, in order.

## Git

Base `84b8f4d` (this design branch `design/p3-generated-code` is stacked on the P2 implementation, PR #17; rebase onto `main` once that PR merges; documents only, nothing staged). Build branch `feat/p3-generated-code` from the approved design commit, in the repository worktree. Commit and push only on owner request; the pre-commit privacy hook is never bypassed.

## Inputs and conditions

- Build and test use fixed synthetic inputs, `CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0`, `GIT_OPTIONAL_LOCKS=0` in the command process only. A `Cargo.lock` change in either workspace stops the build for owner review. The C-19 lookup is the only online step and carries no private data.
- Record before step 1: the passed and ignored counts per `test result` line of both workspaces.
- Automated tests start no core, Worker, Native Job or real MCP server, read or write no real install or state, and run only reviewed fixed own strings in the cargo test process.
- Smoke steps need: the build and the review done, P2's Native list recorded (a P2 item still NOT_RUN makes the smoke BLOCKED), the C-19 result without an unresolved advisory, a non-elevated session, no `codemode*` process, no `cleanup-uncertain*` name under the staged `runs`, and `tether --timeout SEC --` around every command. Stage A runs on its test's private install root under `target`; H2, H3 and stage B run only against the staged copy `<repo>\.local\native\bin` (state root `<repo>\.local\native`). Nothing runs against the real install. No OS setting is changed.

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

Expected: each exits 0; every `test result` line shows 0 failed; the ignored counts equal the base; the normal counts change by the tests the plan lists. Then the search and `git diff` rows of the spec table with their stated expectations.

**Host smoke (owner-gated; every item NOT_RUN until its recorded run).** Order: support recheck first, the synthetic smoke Worker first, the staged copy, no OS setting change, a stop at the first unexpected result (residue, lock, unexpected process, mismatch, a cleanup that is not `verified`), unrun items NOT_RUN. Owner-only actions: the authorization, the decision of H5, the stage B setup of H6, and reviewing and clearing any lock.

- **H0 Authorization and preconditions.** The owner's authorization of this smoke (date and scope) is recorded; the conditions above hold. Without the authorization nothing below runs.
- **H1 Build and stage (no Native creation).** The C-05 release build of `codemode-cli` and `codemode-worker` (target `x86_64-pc-windows-msvc`, which stage A reads from `target`), and the release build of the Gateway and the synth server with `@gw`; copy the four images to `<repo>\.local\native\bin\`; write their SHA-256 into the ignored manifest `images` block. Expect: images present, manifest equal to the staged bytes.
- **H2 Support recheck (read only, no Worker).** The staged core `doctor --json` as in P2 V2 (exit 0, `verdict` `Ready`, `stateRootOk` and `denyScan.ok` true, no lock name). Anything else stops the list; H3–H8 are BLOCKED.
- **H3 Synthetic smoke Worker.** `conformance --case smoke` on the staged core, the first Native creation, with `residue-snapshot.ps1 -StateRoot <repo>\.local\native` before and after. Expect `matched`, reclamation `verified`, equal snapshots.
- **H4 Stage A (harness, no model).** `cargo test --locked @gw --release --test native_g -- --ignored --exact fixed_fixtures_end_to_end`, with `residue-snapshot.ps1 -StateRoot <repo>\.local\native` before and after (its system-wide part, including AppContainerNamedObjects, shows residue of the test's runs; the test's private root is removed on drop and kept when product state is left). Expect every row as in the test, including `1+1` `completed` `2`, `cpu` and `memory` `ResourceLimitExceeded` and the nesting snippet with the code J5 records for that string; every cleanup `verified`, no run lock, the private root removed, equal snapshots and no Host path in any result text.
- **H5 Owner decision point.** The owner reviews stage A's recorded results and decides whether stage B runs. A FAIL or BLOCKED in H3 or H4 ends the smoke.
- **H6 Stage B setup (owner action).** The staged Gateway's synthetic version 1 settings file `<repo>\.local\native\settings.json`, of the form of `native_g.rs` `SETTINGS` (profile `g-smoke`, mode G, Host `claude-code`, `record` false, server `synth` allowing `echo`, `blocks`, `fail`, `rpc-error`, `slow`), is written and its SHA-256 recorded; the staged Gateway `doctor --profile g-smoke` shows valid settings and the core present. The owner writes a per-session MCP config file `<repo>\.local\native\host-mcp.json` naming only the staged Gateway (`serve --profile g-smoke`) and notes the Host's revision. Before H7, `claude --help` of that revision is checked for the flags H7 uses (the Host's own documentation is the source); a missing flag makes stage B BLOCKED. No Host setting is written by the product or the owner.
- **H7 Stage B session.** One fresh Claude Code session started with `--strict-mcp-config --mcp-config <repo>\.local\native\host-mcp.json`, built-in tools off (the Host's flag for the built-in tool set, for example `--tools ""`, or `--disallowedTools` for every shell, file-write, notebook and web tool) and the default permission mode, so any other tool use prompts and the owner denies it: list the tools (three in G), one `search_tools` for `echo`, then a task for which the model writes `run_code` over the synthetic `echo` tool, then one prompt that makes the model write code that throws an error (prompt 4). The time limit is not exercised by a model prompt; H4 covers it. Expect for each run: the result shape of [gateway §11.9](../../specs/gateway.md#119-the-run_code-host-result), cleanup `verified`, no residue and no Host path in any visible text. The evidence keeps each code's SHA-256 and a redacted summary, never the model's code or the Host's transcript. The owner's installed plugins and hooks still load in that session; the owner decides before H7 whether that is acceptable.
- **H7b Prompt 4 re-check after P3-9 (owner action).** Only after the J11 build and its review, and with the owner's authorization of this re-check recorded as in H0 (date and scope: prompt 4 only). The H0 conditions are rechecked; the Gateway image with J11 is staged as in H1 (that image and its SHA-256 only; core and Worker unchanged), and `residue-snapshot.ps1 -StateRoot <repo>\.local\native` is taken before and after. The owner repeats prompt 4 alone in one fresh session set up as in H6 and H7. Expect: the model's visible text for the failed run has the three lines of spec J11 (the fixed message, `error: RuntimeError at Running: <name>: <message>`, `cleanup: verified`), and the model can state the cause of its error; no Host path, equal snapshots, cleanup `verified`. Recorded in the evidence as the others (code SHA-256, redacted summary); NOT_RUN until run.
- **H8 Record.** Each step PASS, FAIL, BLOCKED or NOT_RUN in the ignored `artifacts/p3-generated-code/verification.md` with redacted summaries and hashes; the plan never holds results.

## CI

None: the repository has no workflow. The required checks are the commands above, run locally before review and again on the final tree.

## Risks

- Unlisted code now reaches a Worker: the layers of spec J4 are the barrier, the P2 residual routes (service-mediated requests, pipes open to ALL APPLICATION PACKAGES) stay unclosed, and a `matched` or `completed` result says nothing about them. Their first layer, the JS surface, is checked by J5 and by H4.
- An engine memory-safety bug reachable from JavaScript is not excluded by a test; C-19 checks known advisories only, and the Worker's isolation, the Job and the deny list limit the effect.
- A preliminary lookup found QuickJS-NG advisories fixed in 0.16.0 (two of them 32-bit only per their GHSA). C-19 in the build decides whether `d06a85c` is affected; an unresolved advisory leaves the smoke BLOCKED for an owner decision on the engine ([D-8](../../specs/decisions.md#d-8)), and P3 does not upgrade the engine.
- Hostile source may crash the Worker: the run then fails closed (the Worker ends, the Host reaps, cleanup is checked), and the J5 test records which it is.
- The 5 s run deadline and 32 calls may be tight for real tasks, and a script cannot use `await` or `input` (P3-5): runs fail with explicit errors until a later revision.
- Removing the grant breaks every version 2 file that names it; version 2 is synthetic-test-only until P4, so no user file is affected.
- Golden vector hashes change for the description vectors and the relay and G vectors of spec J3, and again for the six failed-run vectors of spec J11; the owner approves them or the step stays open.
- The failure text puts the Worker's exception text (script-controlled, at most 1 KiB) in the model's visible text. It is untrusted data, holds no Host path (J5 test) and adds no exposure beyond successful tool output; sanitizing and the one-line rule keep the three-line format stable.
- The Host smoke needs the owner's per-session MCP config and Host flags (H6) and the C-19 check; either can leave stage B NOT_RUN or BLOCKED. A stage A or B run creates AppContainer resources and `.local\native` files outside Git; reclamation is verified per run, and any lock left is cleared by the owner.
- Undo: revert the build commit; restore the removed list and grant from Git history. Native effects are not undone automatically.

## Dependencies

Design approval; the build, commit and push permissions; the smoke authorization. The P2 implementation (PR #17) is the base and its Native list must be on record before H0. P4 (registered servers, real tools, the real-server error text, the removal of the version 1 and 2 parsers) and P5 (the seven-fixture Native set, N-08 coverage of the relay path, the elevated-Host check, the Codex smoke, release conformance) depend on this one.

## Evidence links

Ignored locations of the [workspace contract](../../specs/workspace.md): redacted summary and hashes in `artifacts/p3-generated-code/verification.md`, progress in `.work/p3-generated-code.md`, raw output under `.local/native/` and `.local/`. Not opened or created by this draft.

## Decided

Owner (plugin-redesign, 2026-12-18): decisions 6 and 11 and the P3 row (generated code only inside restricted JS, the Worker and the caps; the `run-fixed` grant removed; fixtures stay as test inputs; generated code on this PC only in an owner-authorized Host smoke or use). Owner (2026-12-18): P3-1 to P3-8 are approved with the design review's adjustments; the Host smoke is a separate approval after the build and the review.

## Rejected alternatives

- Keeping the hash list as an optional allow-list or a doctor-only report: contradicts decision 6 and keeps the fixture scope the product cannot use.
- Keeping `run-fixed` as a parsed no-op token: a dead name in the grammar, and a file that "grants" nothing; version 2 is test-only, so deleting it is cheaper.
- A static screen of generated code (identifier deny list, AST rules): the restricted surface is the control, and a screen adds false assurance and a parser to review.
- A separate "generated" mode or flag: G is the only mode with `run_code`, and a flag would be a second path to keep safe.
- Redacting or replacing the Worker's exception text with a fixed message: it hides the only debugging feedback, and the Worker holds no Host data to protect.
- Exposing `input`, running Promise jobs or an asynchronous `tools.call` in P3: each adds surface to a phase whose job is to remove a gate; they come with evidence in a later change.
- Raising the 5 s or 32-call caps for real use: a profile revision with its own Native evidence, not part of lifting the fixture scope.
- Upgrading the engine for any advisory in P3: a dependency review of its own ([D-8](../../specs/decisions.md#d-8)).
- Running model-written or hostile snippets in automated tests as a Worker process: AGENTS.md allows generated code on this PC only in the owner-authorized smoke; the cargo-process tests use reviewed fixed strings.
- A new Native conformance case for generated code: the conformance set tests the sandbox, which P3 does not change; the relay-path evidence is the smoke now and the seven-fixture set in P5.
- Running both Hosts in the smoke: Codex has no staged plugin until P5; one Host shows the G path, and a second adds a Host setting change for no new product check.
- A user-level Host MCP registration for stage B: it loads the owner's other servers and leaves a persistent Host setting; a per-session config with built-in tools off keeps model-written code inside `run_code`.

Results go to the PR body or the report, never here.

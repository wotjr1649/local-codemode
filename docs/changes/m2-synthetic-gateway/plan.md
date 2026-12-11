# Plan: M2 synthetic Gateway, first change

Status: approved 2026-12-11 by owner (chat); sha256 d9da5e43a9d3e335747ee84e2c6160bf737f1d8b77795ddef644d0677d18d715

## Goal

Build and verify the Gateway, synth and their contracts of the [spec](spec.md) on a branch whose core images stay
byte-identical to main.

## Files and order

Claude implements (with subagents); Codex reviews. A task ends when its own tests pass and the Gateway commands below
exit 0; no test reads a golden vector before task 11 records the owner's approval.

1. Trust review (AC-1): done before Build. The owner approved the build on 2026-12-11 for the package set in
   `.work/rmcp-review/`.
2. Skeleton (R1): `crates/codemode-gateway/{Cargo.toml,Cargo.lock,src/lib.rs,src/main.rs}`,
   `crates/codemode-gateway/synth/{Cargo.toml,src/main.rs}`, root `Cargo.toml` `exclude`. Resolve the lock without
   compiling, run the lock and feature comparisons, and compile only when both print `differing=0`.
3. Settings and start (R2, R3): `src/root.rs` (`root_from_exe()`), `src/settings.rs` (`Settings::parse(&[u8])`,
   `Settings::load(root)`), `src/start.rs` (arguments, environment hint table, client identity check);
   `tests/settings.rs`.
4. Job and synth start (R6): `src/job.rs` (the one module that allows `unsafe`: create, set kill-on-close, assign self;
   a `JobProvider` seam for tests), `src/downstream.rs` (start, lifecycle, revision check, cache disabled, closed latch);
   `tests/lifecycle.rs` with test roots under `target/gateway/test-roots/` (AC-10). In-process tests use the seam only; only
   disposable Gateway processes join a real Job.
5. I/O guard (R7): `src/guard.rs` (framing, byte counting, line deadlines, admission slots, control window, output write
   deadline, the message-class table, the 40-message output queue, the 32-notification outside-request queue, late-reply discarding, raw receipt evidence for
   task 10, bounded in-memory pipes to rmcp);
   `tests/guard.rs` (AC-5 framing, class, admission, cancellation and capacity rows).
6. Broker and send boundary (R5): `src/broker.rs` (`Registration`, `Principal`, `Target`, `decide`), the single downstream
   send function with per-method counters; `tests/broker.rs` (AC-4). Written fresh: the cli Mock Broker stays inside
   cli until change 2, and the Gateway must not depend on cli.
7. synth (R6 catalog): `synth/src/lib.rs`, `synth/src/main.rs`, `synth/src/tools.rs`, `--legacy-only`; `synth/tests/`.
8. MCP server and tools (R3, R4): `src/server.rs` (`ServerHandler`, the two revisions, per-request identity),
   `src/tools.rs` (G tools, H list and call, text sanitizing, cache hints, denial table); `tests/modes.rs` (AC-3, AC-7).
9. Budgets (R7): `src/budget.rs` (per-request counters, notification windows, `MetadataChanged`); `tests/budgets.rs` (AC-5).
10. Results (R8): `src/result.rs` (variant-preserving downstream call, presentation check, JSON-RPC error mapping, Gateway errors, origin key, cause-to-state
    table); `tests/results.rs` (AC-6 without vectors), including canary checks on output, stderr and records.
11. Vectors (R9): pin the official schema commit; write `tests/vectors/README.md` (schema SHA-256, revision difference list)
    and `tests/vectors/<revision>/*.json`; the owner reviews them; record each approved vector's SHA-256 in the README;
    then `tests/generations.rs` (AC-6) reads them.
12. doctor and records (R10, R11): `src/doctor.rs` (bounded, validated record selection), `src/record.rs`; `tests/doctor.rs`
    and record tests in `tests/results.rs`.
13. Contracts (spec "Contracts changed"): gateway, decisions (D-13), product §3, workspace §1–§3, conformance C-23,
    AGENTS.md, README.md and README.ko.md together.
14. Final candidate (AC-1, AC-2): repeat the lock and feature comparisons and `cargo deny`, then the image comparison below.
15. Review: Codex reviews the branch diff against the spec; fixes, then a bounded recheck. A code change after step 14
    repeats step 14.
16. Smoke (AC-8): the owner runs R11 with both Hosts; redacted observations into
    `artifacts/m2-synthetic-gateway/verification.md`.
16a. Record versions (R11 revision after the smoke): `record.rs` (name fixed at the first publication, rewrite over the
    writer's own file, checks at every attempt, one failure line per process), `server.rs` and `main.rs` (one serial
    writer off the request path, coalesced, derived values taken at write time without mutating their base totals,
    every producer leading to a later version, final version inside the 1 s record budget). Tests per AC-10 and AC-3:
    a paused write with several changes (no overlap, coalescing, fresh next snapshot, final not overwritten, responses
    independent of the paused write); shutdown with a blocked write; synth revision, an idle late reply and a guard-only
    `-32601` in new snapshots without double counting; repeated failures then recovery (one line, last good version
    kept, same name; first-publication collision refusal and `record: false` kept; size, schema and canary checks on
    the new entry point); a rewrite under a concurrent read handle; a reparse target substituted after the first
    publication; a kill after a published version shows the completed call; a snapshot during an active call; doctor
    on a live record, a same-name rewrite and an older session updated after a newer one. Then the Gateway three
    checks, step 14, and a bounded Codex review of this diff.
16b. Docs: gateway §1 hint rows from the smoke, §10.6 shutdown, §10.10 doctor selection and time, §10.11 record
    versions, a short hint note in README.md and README.ko.md.
16c. Codex smoke again in G and H (sessions resumed); doctor must report the Codex observation from a record this run
    created (new name after the run started); observations appended to
    `artifacts/m2-synthetic-gateway/verification.md`.
17. Close: move this folder to `docs/changes/archive/m2-synthetic-gateway/`; push and PR only on the owner's request.

## Git

Base `main` at `3f7bff4`; branch `m2-synthetic-gateway` in the main checkout; no worktree. Commits only with the owner's
approval, never `--no-verify`.

## Inputs and conditions

- Toolchain 1.100.1 (rust-toolchain.toml), MSVC, `jobrun`, cargo-deny 0.22.1, `gh`
  ([conformance §1](../../specs/conformance.md#1-purpose-and-relations)).
- The approved trust review record: `.work/rmcp-review/Cargo.lock`, `.work/rmcp-review/metadata-windows.json` and
  `.work/m2-rmcp-review.md`. If the registry source location of rmcp or its `build.rs` changes, recheck its guard first.
- The pinned official MCP schema commit (task 11).
- For AC-8: both Hosts installed; versions recorded at smoke time.
- No Native, regate or Worker run is needed or allowed in this change.

## Commands and expected assertions

Run in pwsh 7 from the repository root. Define once per shell:
`$gw = @('--manifest-path','crates/codemode-gateway/Cargo.toml','--target','x86_64-pc-windows-msvc','--target-dir','target/gateway')`.
A command that exits non-zero or reaches its `jobrun` limit stops the task; after a limit, confirm the process tree is gone
before any retry.

- Core: the three AGENTS.md commands each exit 0, each under `jobrun --timeout 1800 --`.
- Gateway: `cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check` exits 0;
  `jobrun --timeout 1800 -- cargo clippy --locked @gw --workspace --all-targets -- -D warnings` exits 0;
  `jobrun --timeout 1800 -- cargo test --locked @gw --workspace --no-fail-fast` exits 0.
- Lock (AC-1): `node .work/devflow/lockcmp.mjs .work/rmcp-review/Cargo.lock crates/codemode-gateway/Cargo.lock` prints
  `differing=0` and exits 0. The helper compares name, version, source and checksum of every registry package, fails on
  any git or other non-registry source, and accepts only `codemode-gateway` and `codemode-synth-server` as local packages.
- Features (AC-1): `jobrun --timeout 180 -- cargo metadata --locked --offline --format-version 1 --filter-platform
  x86_64-pc-windows-msvc --manifest-path crates/codemode-gateway/Cargo.toml` written to `.work/m2-metadata.json`, then
  `node .work/devflow/featcmp.mjs .work/rmcp-review/metadata-windows.json .work/m2-metadata.json` prints `differing=0`
  (resolved features of every registry package equal).
- Advisories (AC-1): `jobrun --timeout 300 -- cargo deny --manifest-path crates/codemode-gateway/Cargo.toml check -D yanked
  advisories` exits 0; each warning is recorded for the owner (C-23).
- Images (AC-2), at the final candidate with a clean working tree (`git status --porcelain` prints nothing; otherwise
  stop): `git switch --detach 3f7bff4`; remove `target/ac2` only if it exists and holds nothing but this comparison's
  output; `jobrun --timeout 3600 -- cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir target/ac2 -p
  codemode-cli -p codemode-worker`; `Get-FileHash -Algorithm SHA256 target/ac2/x86_64-pc-windows-msvc/release/codemode.exe,
  target/ac2/x86_64-pc-windows-msvc/release/codemode-worker.exe` into `.work/m2-ac2.txt`; `git switch m2-synthetic-gateway`
  (also on any failure); remove `target/ac2` the same way; build and hash again. Both pairs are equal. The same
  `target/ac2` path keeps the embedded PDB path identical while each build starts empty. Neither image is run.
  `git diff --stat 3f7bff4 -- Cargo.lock crates/codemode-protocol crates/codemode-sandbox crates/codemode-worker
  crates/codemode-cli .cargo rust-toolchain.toml` prints nothing.
- Documents: `node .work/devflow/linkcheck.mjs` with every changed Markdown file named prints a checked count above 0
  and `fails=0`; `node .work/devflow/doc-tokens.mjs defined docs/specs` prints "all used IDs defined"; `rg -n "\p{Hangul}"
  docs/specs README.md` finds only the README language-switch line.
- Every commit passes the pre-commit privacy hook.

## CI

None on GitHub for this repository; the commands above are the required checks, run before each commit that touches
code and before the PR.

## Risks

- rmcp's API cannot express a rule (for example the per-request identity check or the revision override): stop that
  task and revise the spec, which then needs re-approval and re-audit. No SDK patch and no workaround outside the spec.
- The guard and rmcp disagree on framing or limits: the guard is authoritative; a badly framed or oversized message rmcp
  rejects after the guard passed it is a test failure to fix in the guard, not a relaxed limit. A validly framed complete
  reply the SDK cannot decode is not such a case: R8 makes it `UnsupportedFeature` with `response_received`.
- The Host's own Job forbids nesting, so the Gateway cannot join its Job: synth never starts (R6); doctor and the smoke
  report it, and the owner decides.
- A Tokio stdin read blocks shutdown: R6 ends by process exit; AC-10 proves the bound with stdin kept open.
- The client names or negotiated revisions differ in the smoke: record them, stop and revise R3 or R9.
- A root `Cargo.toml` edit changes the core images: AC-2 at the final candidate catches it; undo by reverting the edit.
- Undo: the branch alone; nothing is pushed until the owner asks. Effects outside Git: `target/gateway/`, `target/ac2/`,
  files under `.local/config/`, `.local/runs/gateway/` and `.local/` smoke configs, and downloaded crates in the Cargo cache.

## Dependencies

The owner's approvals: this spec and plan, the golden vectors, the smoke runs, and each commit, push and PR. A READY
re-audit of the revised documents before Build.

## Evidence links

- `.work/m2-rmcp-review.md`, `.work/rmcp-review/`, `.work/m2-design-audit.md`
- `.work/m2-metadata.json`, `.work/m2-ac2.txt`
- `artifacts/m2-synthetic-gateway/verification.md`
- `.local/runs/gateway/`

## Decided

- Owner, 2026-12-11: two changes; separate Cargo resolution; per-Host profiles; 1 MiB output cap with guidance
  ([intent](intent.md) Decisions 1–4).
- Owner, 2026-12-11: the rmcp download stage; the build with the reviewed package set; the Gateway puts itself in a
  kill-on-close Job (after design audit finding 4).
- Settled by the spec's approval: settings location (R2), client names (R3), no annotations in H (R4), synth catalog
  (R6), the guard's limits and the error codes (R7, R8).

## Rejected alternatives

- One workspace with a shared lock: rmcp's closure would change shared resolution and could change the core images.
- Reusing the cli Mock Broker: the Gateway owns authorization (D-11) and must not depend on cli.
- rmcp's child transport with process-wrap's Job: the child joins the Job only after creation, so a Gateway death in
  between leaves a suspended synth.
- Relying on rmcp's line limits: they keep the connection open and skip malformed lines, so they cannot enforce R7.
- A JSON Schema validator crate for the vectors: a new dependency; exact JSON expectations reviewed by the owner suffice.
- Forwarding downstream annotations in H: Host permission rules could loosen on downstream claims.
- An in-process synth: it would skip the child-process Broker path that M3 and M4 use.

Results go to the PR body or the report, never here.

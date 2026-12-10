# Plan: M2 synthetic Gateway, first change

Status: approved 2026-12-11 by owner (chat); sha256 fec839b53bdcc90923c00820cc1643bb7d04327b244e42e80d73abc47c07af21

## Goal

Build and verify the Gateway, synth and their contracts of the [spec](spec.md) on a branch whose core images stay
byte-identical to main.

## Files and order

Each task ends with its tests passing and the Gateway commands below exiting 0. Claude implements (with subagents);
Codex reviews.

1. Trust review (AC-1): complete the download-stage checks in `.work/m2-rmcp-review.md`; the owner approves the build
   with the recorded package set. Nothing compiles rmcp before this.
2. Skeleton (R1, AC-2): `crates/codemode-gateway/{Cargo.toml,Cargo.lock,src/lib.rs,src/main.rs}`,
   `crates/codemode-gateway/synth/{Cargo.toml,src/main.rs}`, root `Cargo.toml` `exclude`. Then the AC-2 image comparison.
3. Settings and start (R2, R3): `src/settings.rs` (`Settings::load(root) -> Result<Settings, StartError>`,
   `Settings::parse(&[u8])`), `src/root.rs` (`root_from_exe()`), `src/start.rs` (argument parsing, hint check);
   `tests/settings.rs`.
4. Broker decision (R5): `src/broker.rs` (`Registration`, `Principal`, `decide`); unit tests in place. Written fresh:
   the cli Mock Broker stays inside cli until change 2, and the Gateway must not depend on cli.
5. synth (R6 catalog): `synth/src/main.rs`, `synth/src/tools.rs`; synth unit tests. AC-4 counts downstream
   tools/call sends through the Gateway's own send counter, so synth gains no extra tool.
6. Downstream client (R6): `src/downstream.rs` (start in a kill-on-close Job, lifecycle and revision check, line cap,
   closed state); `tests/lifecycle.rs` (AC-10).
7. MCP server and tools (R4): `src/server.rs` (`ServerHandler`, supported revisions, clientInfo check),
   `src/tools.rs` (G tools, H list and call, text sanitizing); `tests/modes.rs` (AC-3, AC-7).
8. Budgets (R7): `src/budget.rs` (admission, per-request counters, notification window); `tests/budgets.rs` (AC-5).
9. Results (R8): `src/result.rs` (pass-through, Gateway error builder, call states, origin key check);
   `tests/results.rs`, `tests/broker.rs` (AC-4, AC-6).
10. Generations (R9): `tests/vectors/2025-11-25/`, `tests/vectors/2026-07-28/`, `tests/vectors/README.md`,
    `tests/generations.rs`. The owner reviews the vectors before they are committed as test inputs.
11. doctor and records (R10, R11): `src/doctor.rs`, `src/record.rs`.
12. Contracts (spec "Contracts changed"): gateway, decisions (D-13), product §3, workspace §1–§3, conformance C-23,
    AGENTS.md, README.md and README.ko.md together.
13. Review: Codex reviews the branch diff against the spec; fixes, then a bounded recheck.
14. Smoke (AC-8): the owner runs R11 with both Hosts; redacted observations into
    `artifacts/m2-synthetic-gateway/verification.md`. A conflict with R3's clientInfo names or R9 goes back to the spec.
15. Close: move this folder to `docs/changes/archive/m2-synthetic-gateway/`; push and PR only on the owner's request.

## Git

Base `main` at `3f7bff4`; branch `m2-synthetic-gateway` in the main checkout; no worktree. Commits only with the owner's
approval, never `--no-verify`.

## Inputs and conditions

- Toolchain 1.100.1 (rust-toolchain.toml), MSVC, `jobrun`, cargo-deny 0.22.1, `gh` (as [conformance §1](../../specs/conformance.md#1-purpose-and-relations)).
- The approved trust review record: `.work/rmcp-review/Cargo.lock` and `.work/m2-rmcp-review.md`.
- The pinned official MCP schema commit (recorded in `tests/vectors/README.md` in task 10).
- For AC-8: both Hosts installed; versions recorded at smoke time.
- No Native, regate or Worker run is needed or allowed in this change.

## Commands and expected assertions

Run in pwsh 7 from the repository root. `$gw` stands for
`--manifest-path crates/codemode-gateway/Cargo.toml --target x86_64-pc-windows-msvc --target-dir target/gateway`.

- Core: the three AGENTS.md commands each exit 0.
- Gateway: `cargo fmt --manifest-path crates/codemode-gateway/Cargo.toml --all -- --check`,
  `cargo clippy --locked $gw --workspace --all-targets -- -D warnings` and `cargo test --locked $gw --workspace --no-fail-fast`
  each exit 0.
- AC-1: a helper in `.work/devflow/` compares the registry packages of `crates/codemode-gateway/Cargo.lock` with the
  approved record and prints `differing=0`; `cargo deny --manifest-path crates/codemode-gateway/Cargo.toml check -D yanked
  advisories` exits 0 with warnings recorded.
- AC-2: in the same checkout, `git switch --detach 3f7bff4`, `cargo build --locked --release --target x86_64-pc-windows-msvc`,
  `Get-FileHash` of `codemode.exe` and `codemode-worker.exe`; `git switch m2-synthetic-gateway` and repeat; the two pairs are
  equal. (Same directory, because the image embeds the PDB path.) `git diff --stat 3f7bff4 -- Cargo.lock crates/codemode-protocol
  crates/codemode-sandbox crates/codemode-worker crates/codemode-cli .cargo rust-toolchain.toml` prints nothing.
- Documents: `node .work/devflow/linkcheck.mjs` on every changed Markdown file prints `fails=0`; `doc-tokens defined` on
  docs/specs prints "all used IDs defined"; no Hangul in docs/specs or README.md except the README switch line.
- Every commit passes the pre-commit privacy hook.

## CI

None on GitHub for this repository; the commands above are the required checks, run before each commit that touches
code and before the PR.

## Risks

- rmcp's API cannot express a rule (for example the per-request clientInfo check or a line cap): stop that task and
  revise the spec, which then needs re-approval and re-audit. No workaround outside the spec.
- A Tokio stdin read blocks shutdown: R6 ends by process exit; AC-10 proves the time bound and that synth is gone.
- process-wrap's Job wrapper is not applied by default: R6 requires it explicitly; AC-10 kills the Gateway and checks.
- The clientInfo names or the negotiated revisions differ in the smoke: record them, stop and revise R3 or R9.
- A root `Cargo.toml` edit changes the core images: AC-2 catches it before any commit of the skeleton; undo by
  reverting the edit.
- Undo: the branch alone; nothing is pushed until the owner asks. Effects outside Git: `target/gateway/`, files under
  `.local/config/`, `.local/runs/gateway/` and `.local/` smoke configs, and downloaded crates in the Cargo cache.

## Dependencies

The owner's approvals: this spec and plan, the trust review, the golden vectors, the smoke runs, and each commit,
push and PR.

## Evidence links

- `.work/m2-rmcp-review.md`, `.work/rmcp-review/`
- `artifacts/m2-synthetic-gateway/verification.md`
- `.local/runs/gateway/`

## Decided

- Owner, 2026-12-11: two changes; separate Cargo resolution; per-Host profiles; 1 MiB output cap with guidance
  ([intent](intent.md) Decisions 1–4).
- Owner, 2026-12-11: the rmcp download-stage review may run before spec approval.
- Proposed in the spec, settled by its approval: settings location (R2), clientInfo names (R3), annotations not
  forwarded in H (R4), synth catalog (R6), line caps and error codes (R7, R8).

## Rejected alternatives

- One workspace with a shared lock: rmcp's closure would change shared resolution and could change the core images.
- Reusing the cli Mock Broker: the Gateway owns authorization (D-11) and must not depend on cli.
- A JSON Schema validator crate for the vectors: a new dependency; exact JSON expectations reviewed by the owner suffice.
- Forwarding downstream annotations in H: Host permission rules could loosen on downstream claims.
- An in-process synth: it would skip the child-process Broker path that M3 and M4 use.

Results go to the PR body or the report, never here.

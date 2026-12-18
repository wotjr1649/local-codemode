# Plan: M2 follow-ups (run-ID check, relay result validation, pre-Worker run-lock release, child handle inheritance, five-digit UBR, chrono, tether)

Status: draft

## Goal

Implement [spec](spec.md) R1-R9 on branch `m2-followups` so that AC-1 to AC-13 hold: the code and tests first, the
contracts and READMEs with them, then one regate on the final Release candidate on the current stable, supported
host and the two named Native G checks on the new row.

## Files and order

Owner-only steps are marked **(owner)**. Nothing in a task runs before its approval gate. No task stages or commits;
each commit is a separate **(owner)** approval (see Git). A task that finds a defect in code outside its list stops
and reports; it does not widen itself.

**Native execution rule (one place; spec R8).** Native runs are of two kinds only. (a) Pre-row conformance: the
`regate.ps1` steps `cases` (pre-row refusals, then the fixed cases from `smoke`), `lifecycle`, `n08`,
`host-nested`, the owner's elevated and `ctrlc` steps, and the Gateway `pre_row_refusal` inside `cases`, each only on
the final candidate and each after its own **(owner checkpoint)** (the owner starts or names the step; this PC's
support conditions were rechecked; the smoke Worker is first; independent observation and the step's stop conditions
apply). (b) Post-row Native G (task 15), each run approved by the owner by name. Nothing else runs Native, and no
Worker-creating step runs before the `preflight` checks and the tether probe of task 8 have passed.

1. Execution-input gate, before the first build or test below. For both workspaces (`Cargo.lock`,
   `crates/codemode-gateway/Cargo.lock`, resolved features, `.cargo`, `rust-toolchain.toml`): `lockcmp.mjs`,
   `featcmp.mjs` and `git diff --stat 135cf3b` show no third-party change. **(owner)** approval of the spec and plan
   approves building and testing the own-source inputs the tasks name; Native execution follows the rule above. A
   needed third-party change (a `windows` feature, a tokio feature) stops work until the owner reviews it. Also read from the
   ignored verification summary which commit the current row's images were built from and record it (spec R9, Worker
   hash evidence); no claim of equality with main's Worker source is made. AC-9.
2. Finding 1 (`crates/codemode-cli/src/latch.rs`, `doctor.rs`): tests first and shown failing, then the `RunId::parse`
   check at the top of `relay_owner_state`; the doctor test plants a malformed-suffix lock. No interface change. AC-1.
3. L2 seam. `crates/codemode-sandbox/src/supervisor.rs`: the per-call `backend_entered` flag and its public read-only
   accessor (re-exported in `lib.rs` if needed), tests in `tests/policy_contract.rs`.
   `crates/codemode-cli/src/run_code.rs`: the new `Steps::entry_not_reached(&mut self)` with a no-op default, called
   from the spawn-error arm after the refusal is recorded and only when the flag is false. `relay.rs`: the `Relay`
   implementation removes its own lock (only when `locked`) and the scripted-backend schedules of AC-3 (positive and
   negative, each cause at each point). Tests first. AC-3.
4. L1. `crates/codemode-gateway/src/run.rs`: the validator (a pure function over `serde_json::Value`: member set,
   `content_blocks`, iterative depth walk, one constant for the bound) called in `tool_outcome` before `response`;
   unit tests of the validator over raw JSON (including the unknown member) in `run.rs`, integration cases for base64
   and depth in `tests/run_code.rs`. `crates/codemode-cli/src/relay.rs` (tests only): the boundary test that a result
   at depth 29 passes `gateway_frame` and `encode` and one at 30 fails `encode`; each side's test names the other. No
   vector, protocol or Worker change. AC-2.
5. L3. New module `crates/codemode-gateway/src/spawn.rs` (declared in `lib.rs`; `#![allow(unsafe_code)]` like `job.rs`,
   each call with a `SAFETY` comment): the mutex, the three standard-stream ends (`std::io::pipe`, `NUL`), the handle
   list and attribute list, `CreateProcessW` suspended, the private guard that owns the process and thread handles from
   creation to handover (terminate and observe within `CLEANUP_WAIT` on a refused `holds`, a failed wrapper step, a failed resume or an unwind; the child goes to its slot when the exit is not observed), the `holds` check, resume, the `Child` type (wait by
   20 ms polling, `TerminateProcess`, `Drop`), implementing the core's `Supervised` trait, all behind one small private
   trait for the Win32 calls so that tests can make each fail. Two fixed slots in `spawn.rs` (core, synth) own an unreaped child: the guard is the only depositor and a failed call returns no `Child`, a start of an occupied kind is refused before creation, and `reap(KILL_WAIT)` with one shared deadline runs at the end of `Downstream::shutdown` (spec R4 terminal state); no run lock or `Cleanup` meaning changes. `CoreLaunch::start` in `run.rs`
   and `Downstream::spawn` in `downstream.rs` call it; `Downstream`'s stored child type changes to `spawn::Child`.
   Tests first: the units in `spawn.rs` and the harness-free integration test `tests/spawn_handles.rs` (a `[[test]]
   harness = false` entry in the Gateway manifest, `#![allow(unsafe_code)]` for the synthetic-handle setup and its read-only
   queries only, the queries through one reviewed test-local Kernel32 `PeekNamedPipe` declaration, no dependency or
   feature change; it re-runs its own executable as a single-threaded probe with a 20 s external cap), with the control
   spawn shown leaking before the function is used, and the failure-cleanup seam tests (refused `holds`, failed resume,
   failed termination, unconfirmed exit, failed wrapper step, caught panic) plus the caller-level tests that drive an occupied core slot and an occupied synth slot through the core and synth handling, a second observation or termination failure, a shutdown whose reap times out with both slots occupied and an unwind. Record in the task notes what of `launcher.rs` and `mitigation.rs` the module follows
   (spec R4 Reuse). AC-4.
6. Five-digit UBR tests, then fixes only for a defect a test shows:
   `crates/codemode-sandbox/tests/policy_contract.rs`, the `gate.rs` and `doctor.rs` test modules, and
   `scripts/regate.ps1` (the `-SelfTest` five-digit key). A `regate.ps1` change gets a static review of its diff and
   then C-24 before any step runs it. AC-5.
7. Public-text check. `scripts/privacy-check.ps1`: the shared scan function with the fail-closed rule for every kind,
   the `os-build` kind with both scopes, and `-SelfTest` (dotted and JSON-member pairs, collisions, boundaries,
   registry-read and per-scope git failures, sanitized output). Its first run over the current
   index and tracked tree records only kind, scope, file and count; a hit on a tracked value of this PC (the fixtures
   named in spec R5 are the first suspects) is remediated as spec R6 says (a different synthetic pair, or prose
   reworded so it no longer discloses the pair, never split or adjacent numbers; content that cannot be expressed goes
   to the owner). AC-6.
8. Supervisor (spec R9). `scripts/regate.ps1` (`Get-SupervisorArgv`, `Invoke-Job`, the two `Start-Process` users,
   `Step-N08` with the pure `Get-N08Attempt` (read `n08-observe.ps1` first to pin the observer's normal exit code),
   the owner-command texts, the `preflight` checks, the `-SelfTest` cases), `host-nested.ps1`, `elevated-host.ps1`, the new fixed helper `ctrlc-probe.ps1` (spec R9: childless, one cleanup function, finite 30 s self-limit; no driver script); the document text edits belong to task 10. Comments (owner decision: remove
   what is not about the code): the `jobrun` parenthesis cut from one line each in `codemode-worker/src/main.rs` and
   `codemode-protocol/src/lib.rs` within the existing line, and the `jobrun` clauses cut from the two
   `native_conformance.rs` comments. Order for the Worker hash evidence: first the scratch Worker build and its hash
   (`tether --timeout 900 -- cargo +1.100.1 build --locked --release --target x86_64-pc-windows-msvc -p codemode-worker
   --target-dir target/hashcheck`, which leaves the images of the current row alone), then the comment edits, then the
   same build in the same directory and the comparison; `git diff --numstat` on the two files shows one changed line
   each. A static review of the script and helper diff, covering the implementation-review items of spec R9 (the `CancelKeyPress` flag and the PowerShell unwind control flow, the probe command's `finally`, no process creation in the helper), then C-24 (`-SelfTest`), before any step or the probe runs them.
   **Non-elevated Ctrl-C probe** (no Worker, spec R9). The owner runs it manually or authorizes the lead to run one
   pair in a dedicated PTY. Before launch, verify the reviewed helper and control commands by hash and check
   `tether --list .` and the process list for leftovers. Stop on a mismatch or uncertainty.
   For the delegated path, use one fresh, attached `tether --timeout 420 -- pwsh -NoLogo -NoProfile -NoExit` session
   with terminal input and output. The outer tether bounds the whole session. Allow at least 120 s of remaining
   outer time before each launch so the inner 60 s limit is preserved. Load only the reviewed function definitions.
   For either path, start a fresh in-memory attempt and continue to the second control only after the first passes.
   Compare in the same session and check for leftover processes again. For the PTY, exit the session before that
   check. Record the execution mode, both results, comparison and any outer exit. Apply R9's stop rule on any failure.
   For each control, make a fresh marker directory under
   `.local/tmp/` with the fixed prefix; start the control with `Start-Process -NoNewWindow -PassThru`, holding the
   process object, directly (`pwsh -NoProfile -File ctrlc-probe.ps1 <dir>`) and then as `tether --timeout 60 -- pwsh
   -NoProfile -File ctrlc-probe.ps1 <dir>` (stderr kept to read tether's `status=` line); wait on the object (50 s
   deadline, stop the object only afterwards). On that control's `ready` prompt, send one Ctrl-C. Read the markers, the exit
   code and the exit observation of spec R9. Pass only by that rule: `received`, `cleaned`, the resource gone, the
   dedicated code, the helper's and (tether path) the wrapper's exit observed, direct equal to tether, and the supervisor
   status recorded (124, 125, 126 and 137 never count). The outcome goes, redacted, into the verification summary; the
   marker directories stay as raw evidence. A mismatch or an unproven exit stops work for the owner (nothing is relaxed
   or edited to fit; the owner ends any leftover it names). AC-13, AC-9.
9. chrono. Decision D-15 in `docs/specs/decisions.md` and the C-23 sentence in `conformance.md`. **(owner)**
   authorizes the network run of C-23 on both locks. Follow it with the separate offline core check in spec R7.
   Keep the original outputs and the JSON separately under `.local/` and quote the warning ID and title in the
   verification summary and PR text. A nonzero exit stops for an owner decision. AC-7.

   **9a. Gateway quality follow-up to tasks 4 and 5** (separate commit). In `crates/codemode-gateway/src/run.rs`,
   remove the temporary child vectors in the iterative depth check and release the deep test value iteratively.
   In `src/spawn.rs` of that workspace, scope the test slots to their thread without leaking the allocation. Preserve
   the production slots, termination authority and explicit exit checks. Cover empty and wide values, the 29/30
   boundary, the very deep test and per-thread isolation. Check allocations by inspection and exercise the existing
   deadline and cleanup tests. No new dependency, protocol or timeout change. AC-2, AC-4, AC-8.
10. Contracts and READMEs: the spec's "Contracts changed" list, including the workspace §2 unsafe sentence, the gateway
    §11.10 recovery introduction, the `jobrun`-to-`tether` text edits and recovery step 1, `README.md` and
    `README.ko.md` in the same commit. AC-12, AC-13.

    **10a. Pre-row refusal guard** (separate commit). In `scripts/regate.ps1`, record the old control flow and add
    synthetic C-24 regression checks first. Implement the R8 check in `Step-Cases` before `echo` and preserve both
    subsequent refusal checks. Update only the relevant parts of `docs/specs/regate.md` and
    `docs/specs/conformance.md`. Independently review the script diff and call order statically before running the
    changed script, including `-SelfTest`. Run C-24 without the product or config writes. Repeat tasks 11 and 12 for
    the amended candidate under AC-10.

    **10b. Case observations and command exits** (separate commit). In `scripts/regate.ps1` pin the old
    `Invoke-Case` and `Step-HostNested` control flow by static checks. Add synthetic C-24 regressions first.
    Implement the R9 case rules, including snapshot validation, stop order and the CLI exit versus row distinction.
    Update only the related sections of `docs/specs/regate.md` and `docs/specs/conformance.md`. No producer, fixture
    or live test changes. Require independent static review before any script execution, then C-24. Repeat tasks
    11–13 on the new candidate. Preserve earlier evidence separately. Start task 14 from a new preflight ID with
    fresh owner checkpoints, even when the image hashes are unchanged. AC-10, AC-13.
11. Branch checks: the AGENTS.md commands for both workspaces, conformance rows C-04 and C-12, `linkcheck`,
    `doc-tokens`, `privacy-check` (both scopes) and its `-SelfTest`, `regate.ps1 -SelfTest`, and the `jobrun` search.
    AC-8.
12. Final candidate. All tasks done and checked, tree clean. **(owner)** commits. Independent review of the whole diff
    by someone other than the lead, including the public-text review (the new check on index and tracked tree, the
    commit messages, the drafted PR text). Task 1's comparison repeats; the reviewed commit is recorded. Any later
    change to the core, Worker, fixtures, regate script or contracts returns to this task. AC-6, AC-8, AC-9.
13. Read-only host verification. For the task 12 commit verify the clean tree and record the current release, full
    build including UBR, architecture, edition, Host and support lifecycle per [conformance](../../specs/conformance.md)
    and [native-gate §2](../../specs/native-gate.md#2-support-and-refusal). Check both preflight restart markers,
    locks, running product processes and the existing table hash. Keep raw values local. Rerun the public-text check
    on index and tracked tree even on an unchanged OS. A hit returns to task 12 under R6. Do not run the old CLI,
    install updates or restart. Stop for the owner on pending restart, unsupported or uncertain state, or a conflict.
    Repeat these host and input checks at each task 14 and 15 checkpoint under R8, with the documented lock handling
    and approved manifest and table transitions. No evidence from a different key counts.
14. Regate on the final candidate, in this order ([regate §3](../../specs/regate.md#3-steps), C-25), under the Native
    execution rule above. When a step is wrapped in an outer `tether --timeout N`, N exceeds the sum of that step's own
    limits read from the script plus 120 s (inner limits shrink to the outer deadline minus 60 s); steps run from the
    owner's terminal need no outer wrapper.
    1. **(owner checkpoint for each step)** `preflight` (clean tree, no locks, no restart pending, `tether` resolves
       and passes a synthetic exit code through, a 1 s limit returns 124), `build` (first Release rebuild in the
       normal target, including the scoped clean, repeated hashes and manifest update), `static` (the core C-23
       download needs the owner's explicit go-ahead at this step). Immediately after `static`, run the separate
       offline core check of R7. Require its exit and warning evidence before `cases`. None creates a Worker.
    2. **(owner checkpoint)** `cases`. Confirm the candidate key has no matching row. Enforce the full R8 C-08
       guard before C-17 `echo`. Its required refusal precedes the Gateway `pre_row_refusal` with exit 0 and
       `1 passed`. Only then run the fixed cases from `smoke`. Require explicit owner instruction for the included
       final `child-deny-launcher-exit` case before starting this step. Apply R9 observation and exit checks here
       and in `lifecycle`, and its Host exit checks in each `host-nested` run.
    3. **(owner checkpoint)** `lifecycle`, after the owner checks snapshots and deletes any lock; **(owner
       checkpoint)** `n08`.
    4. **(owner checkpoint)** The owner repeats the Ctrl-C probe of task 8 (same pass rule, no Worker) in an administrator terminal, then **(owner checkpoint)**
       `host-nested` for each Host in that Host's shell with no outer wrapper; **(owner checkpoint)**
       `elevated-host.ps1` with the two-stage Ctrl-C and the `ctrlc` step.
    5. **(owner checkpoint)** `draft`, independent review of the draft and its evidence lists by someone other than
       the lead, then **(owner)** UI approval naming the draft SHA-256.
    6. **(owner checkpoint)** `apply` with one wrong hash (non-zero exit, table hash unchanged), then with the
       approved hash (C-08 Ready with `row_matched`).
    7. **(owner)** the elevated C-17 `echo` the script shows; `post`; `drive-change` only with its own approval.
    AC-10.
15. **(owner)** Native G on the new row (post-row, each run approved by name), with this PC's support conditions
    rechecked and the smoke Worker first: `fixed_fixtures_end_to_end`, then `cooperative_ends_during_g_slow`; no kill
    sample (decided). Independent observation as in the archived R15. AC-11.
16. Evidence summary in `artifacts/m2-followups/verification.md`; progress in `.work/m2-followups.md`; PR text with no
    machine data. **(owner)** push, PR and merge.

## Git

- Base `135cf3b` (the merged PR #8); branch `m2-followups` in the main checkout, no worktree; the intent is committed.
- One commit per task 2–10b (docs of task 10 may go with their task when the owner prefers), each after **(owner)**
  approval of that commit; commit messages in English with the `m2-followups:` prefix. The privacy hook runs on every
  commit and `--no-verify` is never used. No automatic staging or commit. Push, PR and merge are **(owner)**.
- The regate needs a clean tree, so the commits of tasks 2–10b land before task 14; the candidate commit is the one
  recorded in task 12.

## Inputs and conditions

- The approved [intent](intent.md), this spec and plan once approved; the contracts named in the spec.
- Dependencies: none added (AC-9). Tools: Git, Rust 1.100.1 and MSVC, Node (the `.work/devflow` helpers), pwsh 7,
  cargo-deny 0.22.1 (network for C-23) and `tether` for long commands and the repository's supervised commands.
- Tests use only self-written data, the fixed fixtures, the synthetic server, fake seams and synthetic probe commands.
  Synthetic UBR values are 9999, 10000 and 54321.
- Leave the existing Release images alone until task 14 `build`. Do not assume a row match or mismatch before or
  after building. Prove the final key and both refusal paths before the first smoke Worker.

## Commands and expected assertions

`@gw` is the Gateway argument list of [AGENTS.md](../../../AGENTS.md); `$gw` in pwsh. Long runs go through `tether
--timeout N --` with N about twice the expected time.

| AC | Command | Expected assertion |
|---|---|---|
| AC-1 | `cargo test --locked -p codemode-cli --bins -- latch:: doctor::` | The new suffix test failed before the fix and passes; live, ended, lookup-error and no-deletion tests pass |
| AC-2 | `cargo test --locked @gw --lib run::`; `cargo test --locked @gw --test run_code`; `cargo test --locked -p codemode-cli --bins -- relay::` | The validator's raw-JSON cases (unknown member included) pass; invalid base64 and depth replies end `UnsupportedFeature` with the run continuing; 29 relayed, 30 refused; the core boundary (29 passes `encode`, 30 fails it) holds; no vector file differs from `HEAD` |
| AC-3 | `cargo test --locked -p codemode-sandbox --test policy_contract`; `cargo test --locked -p codemode-cli --bins -- relay:: run_code::` | Every schedule and cause: spawn count 0, flag false, `entry_not_reached` once, no lock; negative cases keep the lock, never call the hook and the later run gets `CleanupFailed`; existing lock tests pass |
| AC-4 | `cargo test --locked @gw --lib spawn::`; `cargo test --locked @gw --test spawn_handles` (under `tether --timeout 120`); `rg -n "Command::new\|CreateProcessW" crates/codemode-gateway/src`; `cargo test --locked @gw --test downstream --test lifecycle`; C-04 | The probe finds no planted token in the children of the shared function and finds A and B in the control child; stdin and stdout work; marker present with the check passing, absent with it refusing, with the exit separately confirmed by the process object and the slot empty; failed resume the same; failed termination and unconfirmed exit leave the child in its slot with the authority kept and the failure carrying no `Child`; a caught panic leaves one termination request and one bounded observation and the child in its slot; through the core and synth callers an occupied slot stays occupied across a second wait or termination failure, a shutdown whose reap times out and an unwind, later starts of that kind are refused (core with `VerificationFailed`, synth `ServerUnavailable`), `reap` stays inside one `KILL_WAIT` with both slots occupied, a wrapper failure before `holds` is classed not proven, only an observed exit empties a slot; a missing executable creates nothing; the search lists only `spawn.rs` and the pre-existing `#[cfg(test)]` junction helper in `src/root.rs`; Job, shutdown and Worker handle tests pass; `featcmp` shows no feature change |
| AC-5 | `cargo test --locked -p codemode-sandbox --test policy_contract` and `--lib windows::gate`; `cargo test --locked -p codemode-cli --bins -- doctor::`; `pwsh -NoProfile -File scripts/regate.ps1 -SelfTest` (C-24) | Each synthetic revision round-trips exactly; exit 0 with every self-test item true |
| AC-6 | `pwsh -NoProfile -File scripts/privacy-check.ps1 -SelfTest` (C-28) and `pwsh -NoProfile -File scripts/privacy-check.ps1` in tasks 11 and 13 | Self-test exit 0 with every case as in spec R6 and no number, git message or path printed. The real run exits 0 and the review of task 12 finds nothing |
| AC-7 | `tether --timeout 300 -- cargo deny check -D yanked advisories` and the same with `--manifest-path crates/codemode-gateway/Cargo.toml` and the separate offline core command of spec R7 | All exit 0. Keep the unfiltered outputs and the matching chrono warning in the separate core JSON. D-15 is present and no ignore entry is added. |
| AC-8 | `cargo fmt --all -- --check`; `cargo clippy --locked --workspace --all-targets -- -D warnings`; `cargo test --locked --workspace --no-fail-fast`; the three Gateway commands of AGENTS.md; `node .work/devflow/linkcheck.mjs` on the changed documents; `node .work/devflow/doc-tokens.mjs defined docs/specs` | All exit 0; every `test result` line shows `0 failed`; Native tests ignored; 0 link failures; all IDs defined |
| AC-9 | `node .work/devflow/lockcmp.mjs` and `featcmp.mjs` against `135cf3b`; C-06; `git diff --stat 135cf3b -- Cargo.lock crates/codemode-gateway/Cargo.lock .cargo rust-toolchain.toml`; `git diff --numstat 135cf3b -- crates/codemode-worker crates/codemode-protocol`; the scratch Worker builds of task 8 | No third-party difference and no feature difference (the Gateway manifest gains only a `[[test]]` entry); Worker dependency set unchanged; the Worker and protocol diff is one changed line per file (same line count); the two scratch Worker hashes are equal, or the difference is recorded with its cause in the verification summary; no equality with the current row is claimed; the regate `build` records the final hashes |
| AC-10 | C-24 then `scripts/regate.ps1 -Step <step>` in the task 14 order with owner checkpoints | R8 and R9 synthetic assertions pass and failed preconditions prevent `echo`. Each mandatory step PASS in `state.json`, `pre_row_refusal` exit 0 with `1 passed`, wrong-hash `apply` non-zero with the table hash unchanged, C-08 Ready with `row_matched`, `post` PASS |
| AC-11 | **(owner)** `tether --timeout 900 -- cargo test --locked @gw --release --test native_g -- --ignored --exact fixed_fixtures_end_to_end`, then the same with `cooperative_ends_during_g_slow` | Each passes with `1 passed`; the archived R15 observations hold; no lock left after the cooperative case |
| AC-12 | Document review; `linkcheck`; `doc-tokens`; `privacy-check` | Contracts and both READMEs match what was built; workspace §2 and gateway §11.10 amended as listed |
| AC-13 | `pwsh -NoProfile -File scripts/regate.ps1 -SelfTest`; `regate.ps1 -Step preflight`; the non-elevated probe of task 8 and the owner's administrator repeat in task 14; `git grep -n -i jobrun -- . ':!docs/changes/archive' ':!docs/conversations' ':!docs/changes/m2-followups'` | Self-test exit 0 (R9 case observations and exit matrix, `Get-SupervisorArgv` cases; `Get-N08Attempt`: a passing-looking summary with 124, 125, 126 or 137 is `supervisor-failed`, never `pass`); preflight's two synthetic supervisor checks true; the probe passes by the spec R9 rule (`received` and `cleaned`, the resource gone, the dedicated code, the observed exit of the helper and, on its path, of tether, direct equal to tether, supervisor status recorded, reserved codes never success) or is reported to the owner; the search lists nothing |

## CI

No CI runs for this repository; the commands above run locally. Native, regate and Host steps never run in CI.

## Risks

| Risk | Mitigation and undo |
|---|---|
| `CreateProcessW` with the handle list fails (a listed handle is not inheritable or the list is rejected), so every child start is refused | Fail closed; the unit and integration tests show it on the first run; the list is never widened or the call replaced by a plain spawn. Revert the task 5 commit; the spec is revised by owner decision |
| A suspended child is never resumed, or the wait never sees the exit | The marker test (child code runs when `holds` passes) and the existing lifecycle and shutdown tests; an unconfirmed exit is already `false` in `supervise` (fail closed) |
| The planted-token probe passes vacuously (a handle value above its scan bound, or no leak possible) | The control spawn must show tokens A and B, the test fails when a planted value is outside the scan, and the flags of A, B and C are checked afterwards |
| The depth constant drifts from the core's constants in a later change | Both boundary tests (AC-2) fail together; the spec names both numbers |
| A backend entry error path is added later between the flag and the call | The flag is set before the call and the negative tests count backend calls independently of it (AC-3) |
| The L2 removal deletes a lock it should keep | It runs only when the flag is false, only for this run's own name and only when `locked`; a failing removal keeps the lock; the negative tests and the planted other-run lock cover it. Revert the task 3 commit |
| `tether` treats a console Ctrl-C differently from `jobrun` (the `ctrlc` and `elevated-host` expectations of `0xC000013A`) | Task 8 probe by the single pass rule (cleanup marker, confirmed tree exit, direct equal to tether, status recorded) before any Worker-creating step, repeated in the administrator terminal in task 14; a mismatch goes to the owner, nothing is relaxed |
| A supervisor failure hides behind a passing-looking n08 summary | `Get-N08Attempt` keeps the invocation result; `supervisor-failed` is never `pass`; self-test shows it for each reserved code |
| A suspended child is terminated but its exit never observed | The guard observes within `CLEANUP_WAIT` and, when it cannot, moves the child into its slot (core or synth; handle open, one owner) until an observed exit; that kind is closed to later starts and the slot is reaped again at shutdown under one shared deadline; a membership-proven child is also ended by the kill-on-close self-Job at Gateway exit, a not-proven one (refused `holds`, or any failure before the check) is a never-resumed process that the owner ends; seam and caller-level tests cover refused `holds`, failed wrapper step, failed resume, failed termination, unconfirmed exit, second failures, shutdown timeout and unwind |
| The Ctrl-C probe leaves a stray process (no signal, early failure, forced stop) | The helper creates no process and has a 30 s self-limit; each control has a fresh marker directory, a 60 s tether limit, a 50 s held-object deadline and the exact exit observation of spec R9; an unproven exit stops work at the owner checkpoint, which also precedes the administrator run and every Native step |
| The two comment edits move the Worker hash | Same line count and comment-only. Record the scratch comparison and explain any difference. The regate `build` records the final hashes and only `apply` replaces the table |
| Tether's Job differs from jobrun's, so recorded lineages (`host-nested`, `elevated-host`) or the nesting check behave differently | The evidence records the supervisor; a refusal by the product is a regate FAIL for the owner, with no fallback or relaxed isolation |
| An outer `tether` wrapper shortens the inner step limits | Task 14 sets N by the rule above; `preflight` shows the deadline code 124 is recognised |
| A pending restart, host drift or unexpected row match invalidates the run | Stop at R8. Preserve the table and evidence for the owner. Require fresh verification on a changed key |
| A Release rebuild before `build` invalidates the current row early | Not done before task 14; the old images stay on disk until `build` |
| `tether` is gone when the regate runs | `preflight` fails; no script is edited ad hoc; the owner decides |
| `cargo deny` exits non-zero on the chrono advisory | Stop for the owner (spec R7); nothing is suppressed |
| A tracked value of this PC exists already (task 7 first run), or a public release number or synthetic value equals this PC's pair at any checkpoint | The check rejects it. Remediation is a genuinely different synthetic pair for fixtures, reworded prose that no longer discloses the pair, or, for content that cannot be expressed (a support-floor statement), an owner content decision; never split, adjacent or recombinable numbers; the check is not loosened and the review rejects what the scan misses |
| A privacy scan failure (git error, unreadable registry value) blocks a commit | Intended: the output names only kind, scope and exit number; fix the cause and rerun, never `--no-verify` |
| Public history gets machine data | The `os-build` check, the task 12 review and the hook; the PR text and verification summary keep numbers out |

Reverting commits cannot undo a table replacement, the advisory database download or Native effects. The run
directory retains the previous table. Only another approved regate may replace the active table.

## Dependencies

- Owner approval is required for the intent, spec and plan, each commit, every regate owner step and checkpoint,
  the row, each Native run, push, PR and merge. The owner runs or delegates the task 8 probe and performs the
  task 14 administrator repeat.
- A reviewer other than the lead for tasks 10a, 10b, 12 and 14.
- Network access for C-23. The pinned toolchain and crates as they are; `tether` installed on this PC.

## Evidence links

- `.local/proofs/regate/<ID>/` (regate raw records), `.local/proofs/m2-followups/` (raw check output of tasks 7, 8 and 11; the Ctrl-C probe's marker directories stay under `.local/tmp/`), `.local/runs/` (locks and run records, never edited by hand).
- `artifacts/m2-followups/verification.md` (redacted summary and hashes), `.work/m2-followups.md` (progress).

## Decided

- Owner (UI, 2026-12-12) grouped the PR #8 deferrals, five-digit check and accepted upstream-owned chrono
  warning in one maintenance change before M3. Recheck chrono monthly, with no fork or replacement.
- Owner (2026-12-13) included failed observation and command exit handling in `Invoke-Case` and
  `Step-HostNested` before Native execution. No additional Native authority is granted.
- Owner (2026-12-13) chose a single milestone regate on the current stable supported host under
  [D-12](../../specs/decisions.md#d-12), superseding the December servicing schedule. Windows maintenance is
  outside the project. Any later change in the gate key requires fresh verification.
- Owner (UI, 2026-12-12, after the design audit): L3 for both children by an explicit handle list (`CreateProcessW`
  with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`); the public-text check rejects every occurrence of this PC's exact pair, no
  allowlist; the repository's supervisor changes from `jobrun` to `tether` in this change.
- Proposed in the intent and carried into the spec for approval: the maint-2026-12 nits and n08 robustness stay out
  of scope.
- Owner (UI, 2026-12-12, on the spec's open decisions): L2 as a named deletion exception; no Native kill sample; other
  privacy kinds index-only with every kind failing closed; comments not directly related to the code are removed, not
  renamed (the two Rust comments naming `jobrun` as an external cap, within their lines, and the `native_conformance.rs`
  ones).
- Owner (UI, 2026-12-12, after the third audit): simplify the Ctrl-C probe to one childless helper with no driver, self-check
  mode or persistent record, and keep an unreaped startup child in two fixed slots (core, synth) instead of a registry.
- Proposed here, for the owner to change at approval: every choice marked recommended in the spec's "Choices and
  alternatives".

## Rejected alternatives

Per-choice alternatives are in the spec's "Choices and alternatives". At plan level:

- A child-bearing Ctrl-C helper with a driver script, a self-check mode and a persistent attempt record, and a
  process-wide growable registry for unreaped startup children: replaced by the childless helper and two fixed slots
  (owner, spec Decisions 5).

- Waiting for a Windows update to force a mismatch would couple the milestone to external maintenance. R8 checks the actual key on the supported host.
- Splitting L1-L3 across separate changes: shared files (`run.rs`, `relay.rs`, `run_code.rs`) and one regate make one
  change cheaper and the review easier.
- Selecting all four kill samples: they cannot reach the code R3 adds (spec Choices).
- Keeping `jobrun` in the repository and supervising only the top-level invocation with `tether`: the owner chose the
  full switch.

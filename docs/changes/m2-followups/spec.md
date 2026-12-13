# Spec: M2 follow-ups (run-ID check, relay result validation, pre-Worker run-lock release, child handle inheritance, five-digit UBR, chrono)

Status: draft

## Goal

Close the four known issues deferred from PR #8 (finding 1, L1, L2, L3), show that every path that reads, stores,
compares or prints the OS revision handles a five-digit UBR, record the chrono disposition, move the repository's own
supervisor from `jobrun` to `tether`, and obtain one new gate row on the final Release candidate on the current
supported host ([intent](intent.md)). Execution stays limited to fixed fixtures and the synthetic server.

## Rules

Terms are those of [gateway §10.1](../../specs/gateway.md#101-terms-and-boundaries) and
[gateway §11](../../specs/gateway.md#11-m2-second-change-run_code-relay-contract). "Run lock" is
`.local/runs/cleanup-uncertain.relay-<RUN_ID>`
([gateway §11.10](../../specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock)). "Backend entry" is the call of
`Backend::spawn_fixed_worker` inside `Sandbox::spawn`, the first point at which a Worker may exist. A rule marked
**[proposed]** changes an owning contract; its text lands in "Contracts changed" only if the owner approves this spec.

### R1. Finding 1: the run-ID check in doctor

- `latch::relay_owner_state` parses its `run_id` argument (the lock name suffix) with
  `codemode_protocol::RunId::parse` (32 lowercase hex digits) before it reads the line and before it consults the
  lookup. A suffix that does not parse is `unproven` and the lookup closure is not called.
- The remaining order and the three states are unchanged: a malformed line, a line whose ID differs from the suffix, a
  lookup error or anything else is `unproven`; a valid lock whose exact owner identity (process ID and creation time)
  still runs is `live`; a valid lock whose lookup succeeded and shows no such process is `ended`.
- doctor lists a lock with a non-parsing suffix (it keeps the case-insensitive prefix match) and reports `unproven`.
  doctor never deletes. The recovery procedure of
  [gateway §11.10](../../specs/gateway.md#1110-lifecycle-stop-causes-and-the-run-lock) is unchanged; an upper-case
  suffix is `unproven` because every writer uses `RunId::as_str` (lower case).

### R2. L1: validation of a complete downstream reply before it is relayed

- In `run.rs::tool_outcome`, after the forged-origin check and before `response`, a complete `CallToolResult` is
  checked against the core's data contract. A reply the core cannot carry becomes that call's
  `{"status":"response_received","error":{"code":"UnsupportedFeature",...}}` with the usual fixed message, state
  `response_received`, and no relayed result. The run continues as for any per-call error; no relay violation, no
  `cancel{violation}`, no ledger change beyond the call's own state ([archived R4](../archive/m2-run-code/spec.md),
  [gateway §11.6 table](../../specs/gateway.md#116-reserved-discovery-id-routing-authorization-and-accounting)).
- The check is a mirror of what the core's parsers refuse, applied to the JSON that `response` would send (the typed
  result serialized after `resultType` is removed):
  1. The member set is closed: only `content`, `structuredContent`, `isError` and `_meta`; `isError` is a boolean and
     `_meta` an object when present (core `message.rs::tool_result`). The validator is a pure function over a
     `serde_json::Value` and this rule is tested at that raw-JSON seam. On the integration path rmcp's typed
     `CallToolResult` has already discarded any unknown top-level member of the downstream reply before `tool_outcome`
     sees it, and its serialization emits only these four members, so no integration test can produce or claims to
     produce an unknown member. The rule stays as the mirror of the core's parser and fails closed should a later rmcp
     version serialize another member. Rejecting an unknown member of the raw reply would need interception before
     rmcp's typing; that is not specified here and is not added implicitly.
  2. `content` passes the existing `run.rs::content_blocks` (closed block union, required strings, image and audio
     `data` standard base64 with padding, exactly one of `text` or `blob` for an embedded resource). It is reused as
     is.
  3. Depth: the result value, counting the result object itself as 1 and every nested array or object as one more, is
     at most **29** containers deep. The bound is the deepest wrapper the core puts around the result, not the bare
     value: the core's parser allows 32 containers per frame (`MAX_DEPTH`), the relay frame wraps the result in 2
     (frame, outcome) and the Worker ToolResult envelope in 3 (envelope, body, outcome), so the Worker path (32 - 3 =
     29) binds first. A result at depth 30 passes the relay parse and then fails when the core encodes it for the
     Worker. The numbers are derived from reading; AC-2 pins them with boundary tests on both sides.
- The depth walk is iterative (no recursion over untrusted nesting). Size is not part of this rule: `RESPONSE_CAP` (1
  MiB) already sits below the relay frame cap.
- Relay vectors do not change (see Choices). The core gains no change for L1.


### R3. L2: release of a run lock when backend entry was provably not reached

- `Sandbox` keeps a per-call flag `backend_entered`: `spawn` sets it false when it starts, and sets it true as the
  statement immediately before it calls `spawn_fixed_worker` (before the call, so that an error, an unwind or a later
  edit between the two cannot leave a possible entry unmarked). A public read-only accessor reports it. Every path
  that returns before that statement (admission, preparation expiry, `enter(Starting)` refused by a console or relay
  stop) leaves it false. A backend error, a success and any path after the statement leave it true.
- `run_code::launch` gets one new `Steps` method, `entry_not_reached(&mut self)` (default no-op), called only from the
  spawn-error arm and only when `backend_entered` is false, after the refusal is recorded. The relay's implementation
  removes the lock it wrote itself (`run_lock_name(self.run_id)`, only when `locked` is true). A failed removal leaves
  the lock exactly as today. Nothing else changes: the returned cleanup stays `Unknown`, the existing `record_latch`
  condition (backend failure at `Bootstrapping`) is untouched, and the Host-visible status, code, stage and limit of
  the refusal are those of the existing R10 cause table.
- Non-entry is proven only by the flag. An error stage, an error code, a recorded stop cause and the absence of a
  Worker are never evidence. A lock is never removed when the flag is true, when the lock was not written by this core
  for this run, or by any other path; locks of other runs, old locks and the main `cleanup-uncertain` stay.
- **[proposed]** Contract: this is a fourth narrowly named deletion exception, not a `Verified` verdict. `Verified`
  keeps meaning "reclamation of a created Worker was observed" ([native-gate §6](../../specs/native-gate.md)); the
  launch return value `Cleanup::Unknown` and every Host-visible field stay as they are.


### R4. L3: child handle inheritance (core and synth), explicit handle list

- Both Gateway children (the core in `CoreLaunch::start` and synth in `Downstream::spawn`) are created by one new
  Gateway module, `spawn.rs`, through a raw `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
  ([owner decision](intent.md#decisions)). It is the only place in the Gateway's product code that creates a child process
  (`tokio::process::Command` is no longer used in `crates/codemode-gateway/src`; the pre-existing junction helper in
  `src/root.rs`, compiled only under `#[cfg(test)]`, still starts `cmd` in unit tests and is not a Gateway child). The sweep of the first draft
  (clearing `HANDLE_FLAG_INHERIT` on the Gateway's own handles) is dropped: it could not prove that it had seen every
  inheritable handle while other threads open and close handles. A handle list needs no enumeration and touches no
  other handle of the Gateway.
- The module offers one entry that takes the executable, its arguments, the working directory, the environment
  (`SystemRoot` only, or none when unset), a `kill_on_drop` flag and a `holds` check (the Job check, see Job order). It
  works in this order, all in one critical section of a process-wide `std::sync::Mutex` that is held across no `await` (the same mutex owns the two startup slots of the terminal state below; the section ends when the child is handed over or its failure is settled). Before step 1 it refuses, creating nothing, when the slot of the child's kind (core or synth) is occupied:
  1. Creates the three standard-stream ends: a stdin pipe and a stdout pipe with `std::io::pipe` (std 1.87+; its
     Windows body is `CreatePipe` with no security attributes, so both ends of each pipe are not inheritable), and
     `NUL` opened for writing as stderr (inheritable only through step 2).
  2. Sets `HANDLE_FLAG_INHERIT` with `SetHandleInformation` on exactly the three child-side ends (stdin read end,
     stdout write end, the `NUL` handle). The parent-side ends stay non-inheritable.
  3. Builds the attribute list holding one attribute, `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`, with exactly those three
     handles, and a `STARTUPINFOEXW` with `STARTF_USESTDHANDLES` naming them as stdin, stdout and stderr. The attribute
     list is a small RAII type that ties the value slice's lifetime to the list and calls
     `DeleteProcThreadAttributeList` on drop.
  4. Calls `CreateProcessW` with `bInheritHandles` true and the flags `EXTENDED_STARTUPINFO_PRESENT |
     CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED`: the application name is the executable path, the command line is
     the quoted path followed by the arguments, the environment block is `SystemRoot=<value>` (or an empty block), and
     the working directory is the given directory. No `CREATE_BREAKAWAY_FROM_JOB`, no `PROC_THREAD_ATTRIBUTE_JOB_LIST`
     and no console flag is passed, so console behaviour and Job membership are those of today's spawn. A failure
     returns the existing failure of the caller and nothing exists.
  5. Closes the three child-side ends (the child holds its own inherited copies) and wraps the parent-side ends:
     `std::process::ChildStdin/ChildStdout::from(OwnedHandle)` (std 1.74+), then
     `tokio::process::ChildStdin/ChildStdout::from_std` (tokio 1.54.1), the same blocking-pool pipe wrapper that today's
     `Command` pipes get. This is done before the resume so that the interval in which a created process exists
     suspended is as short as possible.
  6. Runs the `holds` check on the still-suspended process, then `ResumeThread` (see Job order), then hands the
     process over (see Ownership).
  The child inherits exactly the three handles of the list, whatever other threads create, duplicate or close at that
  moment; the Gateway's own stdio, Job handle, synth pipes and the other child's ends are never listed. The critical section covers the whole call, so the Gateway's two spawns cannot overlap and the child-side ends are inheritable only inside it (the launcher's own `CREATE` mutex serves the same purpose). The mutex is not what excludes other handles; the list is.
  shortcut: during that interval a foreign spawn without a handle list would inherit the three child-side ends; the
  Gateway's product code has no other spawner (AC-4 searches for one; the test-only junction helper of `src/root.rs` is
  the one known exception and runs only in unit tests), so upgrade to a shared lock if one is ever added.
- **Reuse (recorded).** The pattern of `crates/codemode-sandbox/src/windows/launcher.rs` (`start`, `spawn_in_job`,
  `std_ends`, `handle_list`, `command_line` and quoting, `AttributeList`, `pipe`, the `CREATE` mutex), which uses
  `windows-sys` and its own `JOB_LIST`, and the child-side checks of `crates/codemode-worker/src/mitigation.rs`
  (`stop_std_inheritance`, `handle_flags`). The Gateway cannot import them (it depends on no core crate, decision 9;
  no Worker code is touched), so the module re-implements the same shape with the `windows` crate the Gateway
  already has; `JOB_LIST` is not used because the Gateway's children join the Gateway's self-Job by inheritance.
- **Job order.** The Gateway is in its kill-on-close self-Job before any child exists (`job.rs`; no child is started
  when it is not). A process created by a Job member joins that Job at creation, and the module passes no breakaway
  flag. The child is created suspended, the existing `JobProvider::holds` check (`IsProcessInJob`) runs on its process
  handle, and only a child that is held is resumed; a child that is not held, or whose `ResumeThread` fails, takes the
  failure cleanup below and the call fails closed (`StartError::Job` for the core, the existing `PermissionDenied`
  start failure for synth, with the closed-latch behaviour unchanged). So no child code runs outside the Job; today's
  order (spawn, then check, then kill) let it run briefly.
- **Ownership and failure cleanup** (re-audit N1). A suspended, never-resumed process still has to be observed to have
  ended: `TerminateProcess` on another process is only a request, and a marker's absence proves non-execution, not
  disappearance. From the moment `CreateProcessW` succeeds, a private guard owns the process handle, the thread handle
  and the wrapped parent-side ends, through resume and the handover to the caller, and through any error return or
  unwind in between.
  1. On a refused `holds`, a failed `ResumeThread`, a failed wrapper step or an unwind, the guard requests
     termination and observes the process object for at most `CLEANUP_WAIT` (1 s, the `KILL_WAIT` of today's synth
     shutdown). An unwind observes by the same bound in the guard's `Drop`; that blocking bound is the only synchronous
     wait of the module and applies to failure paths only.
  2. Exit observed: the handles close and the call returns its failure (`Job`, `Resume` or `Failed`).
  3. Exit not observed within the bound (the termination request failed or the process object did not signal): the guard moves the owned `Child`, already holding its termination authority, into the slot of its kind (the terminal state below) and the call still returns its failure, which carries no `Child`; the exit stays an unconfirmed outcome and not a success. The same happens for an unwind, in the guard's `Drop`.
  4. These are Gateway-child outcomes only: no run lock, cleanup verdict or `Cleanup` value changes, and a core that
     failed to start never reached the relay, so no Worker can exist (gateway §11.10 "Core loss in the pre-run phase").
  5. The Win32 calls of the cleanup (the wrapper step, `ResumeThread`, `TerminateProcess`, the bounded observation) sit behind one small
     private trait, with the real implementation used in production, so the unit tests can make each one fail.
- **Terminal state of an unreaped startup child** (re-audit 2, R2-1; two fixed slots by [Decisions](#decisions) 5).
  Read from the code, not assumed: the self-Job of `job.rs` is created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, its
  only handle is held until process exit and is never closed by the Gateway, and `JobProvider::holds` (`IsProcessInJob`
  against that Job) is what proves a child's membership; a child created after the self-Job is in it from creation
  (gateway §10.6). Membership is classified by the one fact the code establishes, a passed `holds`:
  - *Membership proven*: `holds` passed, and the resume or a later step then failed, or an unwind began after it. The
    child is a proven member of a kill-on-close Job, so the Job ends it at the latest when the Gateway process ends.
  - *Membership not proven*: `holds` refused or itself failed, **and any failure before `holds` runs** (a failed
    wrapper step, step 5, or an unwind before step 6; the creation order puts the wrapper before the check, so such a
    failure is not assigned the proven case). No containment is assumed. The child never ran an instruction (it is still
    suspended), so the remaining risk is a leaked, never-resumed process, not running code; it is dealt with by the
    owned handle below and, if that fails, by the owner (a leftover process named by `tether --list` or the process
    list at the recovery step).
  The owner of an unreaped child is one fixed pair of slots in `spawn.rs`, `core` and `synth`, each an
  `Option<Child>`, inside the mutex of the steps above (no growable collection: the Gateway has exactly these two child
  kinds). A poisoned lock is used as is. Four rules:
  1. **Single owner, one transfer.** The guard is the only depositor. When the exit is not observed (or in its `Drop`
     on an unwind) it moves its `Child` into the slot of the call's kind while the critical section is still held, so
     it borrows the slots from the held lock and never locks again. A failed call returns its failure only, never a
     `Child`, so no caller can hold a second owner of what the guard deposited. The slot is empty at that moment,
     because a call refuses before creating anything when its slot is occupied.
  2. **First failure closes the kind.** While a slot is occupied, every later start of that kind is refused before any
     creation, with the existing failure of the caller.
  3. **Held until observed.** A slot's `Child` is never closed or dropped before Gateway process exit unless its
     process object was observed signaled; a later wait error, another failed termination and a shutdown timeout leave it
     in place, and a kill request is never counted as collection.
  4. **Reap with one deadline.** `reap(total)` is called last in `Downstream::shutdown` (the Gateway's one shutdown
     path, `server.rs`, after its own synth kill) with `KILL_WAIT`: under the lock it requests termination for each
     occupied slot and observes the process objects against one shared deadline of `total` from the call (each wait is
     the time left, not a bound of its own), then empties only the slots whose object is signaled. Shutdown therefore
     adds at most 1 s to its 5 s total budget whatever the slot count. What remains unconfirmed stays in its slot until
     process exit, where the self-Job ends a proven member; a not-proven suspended child needs the owner. No background
     reaper and no retry scheduler exist.
  Host-visible results, exact and with no new code: the failed start maps as today (`StartError::Job` is
  `PolicyNotEnforceable`, `StartError::Failed` is `VerificationFailed`, both with no calls and no Worker). While the core
  slot is occupied every later `run_code` is refused before any child is created with `StartError::Failed`
  (`VerificationFailed`); while the synth slot is occupied `Downstream::spawn` refuses and, with the existing closed
  latch of a failed start (never retried), requests that need synth get `ServerUnavailable`, `not_dispatched`. The
  Gateway therefore starts no other child of that kind until it exits, and `reap` still runs at shutdown. Nothing
  here touches a run lock, a cleanup verdict or `Cleanup`.
- **Transport to rmcp.** Nothing changes between the pipes and rmcp. synth's guarded pipes already reach rmcp through
  `AsyncRwTransport::new_client(read, write)` with `R: Send + AsyncRead + Unpin` and `W: Send + AsyncWrite + Unpin +
  'static` (rmcp 3.13.0, `transport/async_rw.rs`), and the core's pipes reach the relay reader and writer as boxed
  `AsyncRead` and `AsyncWrite`. rmcp's `TokioChildProcess` (`transport/child_process.rs`) takes a
  `process_wrap::CommandWrap` over `tokio::process::Command`, so it cannot take a process created by `CreateProcessW`;
  the Gateway does not use it ([gateway §10.6](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection)).
  No rmcp feature, tokio feature or lock changes (the Gateway keeps `process` for the pipe wrappers).
- **Wait and exit status.** The module's `Child` type owns the process handle and implements the wait, the kill and
  the Drop of today's `tokio::process::Child` use: `wait` is a loop of `WaitForSingleObject(process, 0)` with a 20 ms
  `tokio::time::sleep`, resolving `Ok` only when the process object is signaled (exit confirmed) and an error on
  `WAIT_FAILED`; it spawns no thread and holds no callback, so dropping the future leaves nothing behind (a
  `spawn_blocking` wait would hold the runtime open at shutdown). `start_kill` is `TerminateProcess` with exit code 1
  (what Tokio's does) and ignores its error as today. `Drop` terminates the process when `kill_on_drop` is set (synth:
  true, core: false, as today). The exit code is not read, because no caller reads it. shortcut: 20 ms polling bounds
  the exit-detection latency; upgrade to `RegisterWaitForSingleObject` only if that latency ever matters.
- **Cancellation and shutdown equal today's** (except that a failed startup child is kept in its slot above). `Child` implements the core's existing `Supervised` trait, so
  `supervise`, `unwind_is_failure`, the kill `Notify`, the `exit` oneshot and the unit tests with `Unobservable` and
  `Unwinding` stay as they are. `Downstream::shutdown` still kills through its own handle and waits at most
  `KILL_WAIT` (1 s); the closed-watch task still kills; synth's `kill_on_drop` is the `Drop`. A kill is a request:
  the exit is observed by `wait` and an unobserved exit stays unconfirmed (`supervise` reports `false`). Parent death
  is still the Job. The cleared environment, the canonical-path checks and the stderr discard are unchanged.
- No new crate, feature or lock change. The calls used are in `windows` 0.101.0 under the features already enabled
  (checked in its source: `CreateProcessW` needs `Win32_Foundation` and `Win32_Security`; `STARTUPINFOEXW`,
  `InitializeProcThreadAttributeList`, `UpdateProcThreadAttribute`, `DeleteProcThreadAttributeList`, `ResumeThread`,
  `TerminateProcess`, `WaitForSingleObject` and `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` need `Win32_Foundation` or nothing;
  `SetHandleInformation` is in `Win32_Foundation`), and the Gateway manifest gains only one `[[test]]` entry (R4 test).
  The module is the second place of the Gateway that allows `unsafe` (like `job.rs`), each call with a `SAFETY`
  comment. The harness-free test target `tests/spawn_handles.rs` also allows it, narrowly: for the synthetic-handle
  setup (setting the inheritable flag on, or duplicating, the test's own pipe handles with `SetHandleInformation` from
  the enabled `Win32_Foundation` feature or std handle duplication) and for read-only handle queries through one
  test-local Kernel32 declaration of `PeekNamedPipe` (the `windows` crate gates it behind `Win32_System_Pipes`, which is
  not enabled, and enabling it would be a dependency-input change needing a new review; a reviewed `extern "system"`
  block in the test file adds no crate and no feature). Nothing else in the test may use `unsafe`.
- **[proposed]** Contract:
  [gateway §10.6](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection) (Start
  bullet: the Gateway creates synth itself with an explicit handle list, no longer "with Tokio's process API") and
  [§11.2](../../specs/gateway.md#112-process-chain-and-relay-transport) state that a Gateway child inherits exactly its
  three standard handles and is resumed only after the Job check;
  [workspace §2](../../specs/workspace.md#2-cargo-and-package-boundaries) lists the module and the test target (for
  its synthetic-handle setup and read-only queries only, with the test-local Kernel32 declaration) next to the Job
  module as narrow `unsafe` exceptions.

### R5. Five-digit UBR

- Every path that reads, stores, compares or prints the revision treats it as a full `u32` (registry DWORD) or an
  unbounded decimal: no fixed width, no four-digit assumption. The audit by reading found no defect in these paths;
  the tests of AC-5 turn that into evidence and any defect they show is fixed in the same change.

| Path | Reading | Test (synthetic values at 9999, 10000 and 54321) |
|---|---|---|
| `windows/mod.rs::reg_dword`, `host_facts` | DWORD copied to `u32`, no formatting | The type is the evidence; no unit test can plant a registry value. The `HostInfo` it fills is exercised below |
| `policy.rs::HostInfo::is_supported` | `build == build && revision >= floor` | `policy_contract.rs`: each release at 10000 and 54321 is supported; other release, Arm64 and a wrong build stay refused |
| `gate.rs::Key`, `uint`, row parse and equality | `u32`; `uint` takes ASCII digits of any length that fit `u32` | `gate.rs` tests: a row with 10000 parses, matches an equal key, and 10001 or 1000 does not match; a value above `u32::MAX` is refused |
| `gate.rs::stale_line` | `{}` display of `u32` | The line holds `<build>.54321` exactly and no digit is cut |
| `doctor.rs` host and key serializers | `to_string` and `number` | doctor output holds `"revision":54321` in both the host and the key object |
| conformance report key | The same doctor key serializer | The report key object holds `54321` (C-25 field check unchanged) |
| `scripts/regate.ps1` key compare, draft row, evidence list | `Test-SameKey` compares the text of each field; `[int]`; `ConvertTo-Json -Compress` | `-SelfTest` gets a five-digit key: a draft keeps it, same and different keys compare right (54321 vs 54322, 10000 vs 1000), the draft row text holds `"revision":54321` |
| Gateway workspace | Reads no OS revision | None (checked by search; the word there means the MCP revision) |
| Existing tracked fixtures | Values named `recorded_pc` and the floors in tests | R6 checks both scopes for this PC's pair, including at the final host check even if the OS is unchanged. A hit goes to the owner (R6 consequence) |

- [native-gate §2](../../specs/native-gate.md#2-support-and-refusal) C-04 table gets one row (**[proposed]**): a
  revision above 9999 on a release's own build is judged by the floor only, so it is allowed.
- The row key still contains the exact UBR; no UBR exclusion, no partial match
  ([D-12](../../specs/decisions.md#d-12)).


### R6. Public-text check for this PC's build marker

- `scripts/privacy-check.ps1` gets a new kind `os-build`. Like the SID, account and host-name kinds, its comparison
  value is read on this PC when the script runs and is stored nowhere: the full build number from `CurrentBuildNumber`
  and the revision from `UBR` of the Windows version key. An unreadable or non-numeric value is a failure (exit 1,
  kind `os-build-unreadable`), never a silent pass.
- **Policy ([owner decision](intent.md#decisions)): every occurrence of this PC's exact pair is rejected, with no
  allowlist and no context or provenance judgement.** A hit is the pair in either form: the dotted pair
  `<build>.<revision>` (also inside a longer dotted version such as `10.0.<build>.<revision>`), or the same build and
  revision as members of one object on one line (`"build": <build>` and `"revision": <revision>`, either order). Both
  numbers must match whole digit runs (no digit directly before the build or after the revision). The build alone, the
  revision alone, any other pair and synthetic test values do not match. A five-digit revision is covered because the
  value is compared as a decimal string of whatever length it has.
  Consequence, stated here and not hidden: a quoted public release number (a minimum, a KB note) that equals this PC's
  pair is rejected as well, and so is a synthetic test value that happens to equal it; other release numbers pass.
  Remediation when a tracked text collides (re-audit N5): a fixture or test value is replaced by a genuinely different
  synthetic pair; prose is reworded so that it no longer discloses the exact pair, in particular it is never kept as
  separate tokens, lines or members that a reader can recombine (that would only exploit the check's multiline
  limit and still publish this PC's build and revision); content that cannot be expressed without the exact pair, such
  as a support-floor statement, goes back to the owner as a content decision. The check is not loosened, and the final
  human review rejects any recoverable machine measurement the narrow scan misses (split or adjacent numbers, prose
  that describes the pair, other machine values).
- **Scopes.** `os-build` scans the index (`git grep --cached`) and the tracked working tree (`git grep` without
  `--cached`); the other kinds keep scanning the index only (Decisions, item 3). The two scans of `os-build` are two
  separate results; success of one never masks failure or a hit of the other.
- **Fail closed (every kind, one shared scan function).** Each `git grep` invocation must complete: only git exit code
  0 (matches) or 1 (no match) is accepted, and any other exit code, a failure to start git, or any text on git's
  standard error is a scan failure, printed as `privacy-check: scan-failed <kind> <scope> exit=<n>` (a fixed
  vocabulary, no git message, no path and no comparison value; stderr is captured and discarded, never echoed), and the
  script exits 1 after the remaining scans have run. The previous script had no exit-code check at all, so this
  also closes the same gap for the SID, account, host-name, domain-SID and webmail kinds. A registry or process
  read that cannot be completed is `os-build-unreadable`/the existing kinds' failure and exit 1.
- **Output.** Kind, scope, file and count, never the value; exit 1 on any hit or failure.
- **Self-test.** `privacy-check.ps1 -SelfTest` builds a temporary Git repository outside the checkout, injects synthetic
  host values (a build outside any Windows release and a five-digit revision) and runs the same scan function. It
  asserts, one case each:
  1. a staged file with the dotted pair is rejected (index scope); a tracked file whose working-tree copy, not staged,
     holds the JSON-member pair is rejected (tree scope); a four-digit synthetic revision pair is rejected too;
  2. collisions, with no allowlist: a sentence quoting the injected pair as a "public release number" is rejected; the
     same sentence with a different pair (revision one digit off, build one digit off) is accepted; a longer dotted
     version containing the pair is rejected; a run of digits that merely contains the build or the revision is
     accepted; the build alone and the revision alone are accepted; an untracked file is not scanned;
  3. failure paths: a registry-read failure (the self-test supplies an unreadable value) exits 1 with
     `os-build-unreadable`; a git failure per scope (a corrupt index file makes the index scan fail; a directory that is
     no repository makes the tree scan fail) exits 1 with `scan-failed` for that scope while the other scope still
     reports its own result; stderr text of git never reaches the output; a clean repository exits 0;
  4. the whole output of every case contains neither injected number, no git message and no path of this PC.
  It writes nothing outside the temporary directory and deletes it. The `-SelfTest` switch is the only way to supply
  values; the normal run takes none from arguments or the environment.
- **[proposed]** Contract: [workspace §3](../../specs/workspace.md#3-git-settings-and-evidence) names the new kind, its
  policy and two scopes, the fail-closed rule and its limits (it finds only this PC's marker, not another machine's;
  not multiline JSON member pairs, untracked text, or binary/UTF-16 content that `git grep -I` skips; it is not a
  complete machine-data detector and the final human review remains), replacing the sentence that the check cannot
  find build numbers. A new conformance row **C-28** runs the self-test.

### R7. chrono

- A new decision **D-15** records: RUSTSEC-2026-0543 marks `chrono` (all versions) unmaintained; it reaches the core
  lock only through `mxc-sdk` and not the Gateway lock; no patched version exists and no exploitable vulnerability is
  claimed. The owner accepts it as a maintenance warning owned upstream by `mxc-sdk`: no fork, no replacement, no
  `deny.toml` ignore entry or other suppression, and no dependency change here. It is rechecked in each monthly window
  (regate step 1); a patched or replacement upstream release, or an advisory change that claims exploitability,
  reopens it.
- Preserve both [C-23](../../specs/conformance.md#c-23) commands and their exit requirements. D-15 accepts only
  this maintenance warning. Keep all warnings in the evidence and refer other warnings to the owner.
  The [default scope](https://embarkstudios.github.io/cargo-deny/checks/advisories/cfg.html#unmaintained) for
  unmaintained crates in cargo-deny 0.22.1 covers direct dependencies. To retain the transitive warning, also run
  `tether --timeout 300 -- cargo deny --frozen --format json check --audit-compatible-output -D yanked advisories`
  on the core lock using the freshly downloaded database. Do this separately after the branch checks and again
  immediately after regate `static`. Keep each command's exit and output separately. Require exit 0 and a
  `warnings.unmaintained` entry for RUSTSEC-2026-0543 matching the locked `chrono` version. Quote its ID and title
  in the verification summary and PR text. Missing evidence stops the check for review even if `static` passed.
- Contingency (not a plan to change anything): if `cargo deny check -D yanked advisories` exits non-zero because of
  this advisory alone, work on C-23 stops for an owner decision; the change does not add an ignore entry or a config
  that hides the advisory.


### R8. Images, regate and Native scope

- The change touches `codemode-cli` (latch, doctor, run_code, relay) and `codemode-sandbox` (supervisor), so the CLI
  image is expected to change. It changes no code under `codemode-protocol` or `codemode-worker`: R9 edits one comment line in
  each, within the existing line (same line count, so no code or panic location moves), and the Worker image is
  expected unchanged. Evidence is in R9 ("Worker hash evidence"); the regate `build` records both final hashes in any
  case. The Gateway, the scripts, the fixtures and the test files R9 changes are not part of the key.
- Run one milestone [regate](../../specs/regate.md) on a stable host supported under
  [native-gate §2](../../specs/native-gate.md#2-support-and-refusal). No online update check, installation or restart
  belongs to this procedure. A pending restart or uncertain support blocks it. The old Release images may still match
  the old row. Only the final build and actual host determine the candidate key.
- At each checkpoint the operator verifies the reviewed commit and clean tree, unchanged release, build, exact UBR
  and architecture, and absence of both pending-restart markers from regate preflight. Keep the table unchanged until
  the approved replacement and both Release SHA-256 values fixed after `build`. Stop for the owner on drift, an
  unexpected lock, residue or uncertain evidence. A changed key needs a fresh run from host verification, including
  new preflight and new evidence. Never carry a row, draft approval or PASS across keys.
- In `cases`, save the C-08 evidence and stop **before** C-17 `echo` unless all the following hold together.
  - The one doctor report is unambiguous, exit 3, verdict `MissingCapability`, `host.supported` true,
    `probe.row_matched` false, `probe.reason` exactly `no row for this key`, `staleGateRow` false and
    `cleanupLatch` present and null. Reject missing or mistyped evidence without PowerShell coercion.
  - The key's release, build, revision and architecture agree with the reported host (display version and x64),
    its CLI and Worker hashes match both the recorded build and a fresh reading of the images, and the reported
    table hash matches the file. No lock may be present.
  - C-24 covers the valid no-row case, Ready and an already matched row, other refusal reasons, unsupported host,
    bad exit including supervisor failure, malformed or ambiguous evidence, locks and mismatched key, image or table.
    Verify the stop precedes `echo` without running the product. Only the expected C-17 refusal permits the
    Gateway refusal test. Only both fixture refusals permit smoke. A matching key stops for owner review.
    Never remove a row, change a key or skip a refusal to proceed.
- **Native execution has two kinds, and one rule for both.** (a) *Pre-row conformance*, the owner-approved procedure of
  [regate §3](../../specs/regate.md#3-steps): the `cases` step (its pre-row refusals and the fixed cases, which create
  Workers by design), `lifecycle`, `n08`, `host-nested`, the owner's elevated and `ctrlc` steps, and the Gateway
  `pre_row_refusal` test (which expects a refusal before any Worker). These are the only Native runs before the new row
  exists, and only through `regate.ps1` steps on the final candidate. (b) *Post-row Native G*: the checks below, only
  after `apply`. Before every step of kind (a) the owner checkpoint holds: the owner starts or names that step, this
  PC's support conditions were rechecked by the operator (the C-08 check inside `cases` creates no Worker), the
  synthetic smoke Worker is the first Worker (the `cases` order starts with `smoke`), independent observation runs
  (residue snapshots before and after each case, the n08 observer, the lock listing) and the step's stop conditions
  apply (first mismatch, any lock or residue stops for the owner). Before every run of kind (b) the owner approves that
  run by name. Nothing else runs Native: no ad hoc fixture run, no run on a non-final candidate, no Worker-creating step
  before the preflight and the tether probe of R9 pass.
- The Native G checks named for the new row are `fixed_fixtures_end_to_end` and `cooperative_ends_during_g_slow`, plus
  the regate's own `pre_row_refusal` (kind (a)). No kill sample is required (see Choices). Host smoke is out of scope:
  no Host-facing result changes.

### R9. Supervisor: `tether` replaces `jobrun`

- The repository's own supervisor changes in this change ([owner decision](intent.md#decisions)). The command syntax is
  the same (`tether --timeout SEC -- <command>`), so commands change by name; what each caller relies on is stated
  below. `tether --help` is the contract read here: it runs the command in a kill-on-close Job; the exit code is the
  command's own, except that 124 is the deadline, 125 the launching chain gone, 126 a setup, usage or start failure and
  137 a stop by `--stop`; it prints `tether: status=...` on stderr only when it chose the code; runs under an agent are
  capped at 10800 s; `--list [DIR]` lists tether runs under DIR, recently ended runs, legacy `jobrun` runs and other
  processes whose command line mentions DIR; an inner tether ends 60 s before an outer one. Nothing in it says how a
  console Ctrl-C is treated, so nothing about Ctrl-C is assumed.
- Files that change (`git grep -n -i jobrun` outside `docs/changes/archive/` and `docs/conversations/` is the list):
  `scripts/regate.ps1`; `crates/codemode-cli/tests/fixtures/host-nested.ps1` and `elevated-host.ps1`; one new fixed
  script, `crates/codemode-cli/tests/fixtures/ctrlc-probe.ps1` (the Ctrl-C probe below);
  [conformance](../../specs/conformance.md) (required tools, C-02 to C-23 command text, the controller sentence, the time
  sentence, the N-08 and host-nested rows), [regate](../../specs/regate.md) (common rules, `cases`, `n08`),
  [workspace](../../specs/workspace.md) (tool prerequisites), [native-gate](../../specs/native-gate.md) (owner recovery
  step 1), [gateway](../../specs/gateway.md) (§11.10 recovery step 1), `README.md` and `README.ko.md` (recovery step
  1, together).
- **Rust comments (owner decision: remove comments that are not directly related to the code).** Nothing is renamed to
  `tether`; the supervisor part is removed and the rest of each comment stays. Worker and protocol: in
  `crates/codemode-worker/src/main.rs` (about line 636) the parenthesis "(jobrun 60 s)" is cut from the plan note, and
  in `crates/codemode-protocol/src/lib.rs` (about line 203) the same parenthesis is cut from the doc comment; each edit
  stays inside its existing line, so both files keep their line count and no code, column of code or panic location
  moves. `crates/codemode-cli/tests/native_conformance.rs` (test file, not part of any image): the clause "does not go
  through jobrun --timeout 60" is cut from the `shortcut:` comment (it keeps the rest: the recorded C-09 command is the
  official run path and this file is a convenience wrapper, rewritten in English because it is changed), and the
  "(plan §3 C-09 jobrun 360 s)" parenthesis is cut from the lifecycle cap comment (the cap and its reason stay).
- **Worker hash evidence.** The Worker image is expected unchanged, because the two edits are comment-only within
  existing lines; this is shown, not assumed: (1) before the edit, task 8 builds the Worker once in a scratch target
  directory (`--target-dir target/hashcheck`, the C-05 command for `codemode-worker` alone, which does not touch the
  images the current row matches) and records its SHA-256; after the edit it builds again in the same directory and
  compares; equal is the expected result; a difference is recorded in the verification summary with the diff of the two
  edits and is not hidden, and the owner is told, but it does not block, because (2) the regate `build` of the final
  candidate records both final hashes and writes a new row anyway. (3) No equality between the current row's Worker hash
  and the Worker source of main is claimed: git history shows the Worker and protocol sources changed on main
  (`6ad15a5`, `f3bb719`) after the maint-2026-12 refresh (`4e5a31e`), so whether the current row was built before or
  after those commits is read from the ignored verification summary at task 1 and recorded; the previous-row hash
  comparison of the earlier draft is dropped.
- What each caller relies on, and what changes (no universal "fails closed" claim is made; each row says what it needs):

| Caller | Relies on | Under `tether` | Test |
|---|---|---|---|
| `regate.ps1` `Invoke-Job` callers that test the code (`-eq 0`, `-eq 1`, `-ne 0`; the additional case rules below and the N-08 row have their own checks) | The command's own exit code, stdout in the out file, stderr in `.err` or discarded | The code is the command's own; 124, 125, 126 and 137 are non-zero and never 1, so these comparisons reject them; tether's status line goes to stderr only. The argument list comes from one function, `Get-SupervisorArgv`, that refuses a limit below 1 s or above 10800 s (`--timeout 0` is for the owner's terminal only) | `-SelfTest`: the argument shape, both refusals; `preflight` gets two synthetic checks: `tether` resolves, and a fixed synthetic command (`pwsh -NoProfile -Command exit 7`) returns 7 while a 1 s limit on a fixed sleeping command returns 124 |
| `regate.ps1` `Step-N08` (about lines 684-695), which discards the `Invoke-Job` result and counts an attempt from the observer's newly written summary alone | An admissible invocation, then the observer's summary | Corrected here, because a summary file that looks passing is not proof that the supervised invocation completed (the observer may have written it and the supervisor still returned 124, 125 or 137). The step keeps the result and passes it with the summary to one pure function, `Get-N08Attempt`: an attempt whose code is a supervisor reserved code (124, 125, 126, 137), or is not the observer's own normal exit code (pinned from `n08-observe.ps1` in the task; expected 0), is `supervisor-failed:<code>`, never `pass` and never merged into `not pass`; the summary is read only for an admissible code; the step records the supervisor failure separately from the observer content and the check fails when fewer than two attempts pass. This is the return-status boundary only: the observation thresholds, the attempt count and the excluded n08 robustness item are unchanged | `-SelfTest`: a passing-looking synthetic summary with each of 124, 125, 126 and 137 gives `supervisor-failed` (not `pass`); code 0 with the passing summary gives `pass`; code 0 with a failing summary gives `not pass`; a missing summary with code 0 gives `not pass`; the table lists every attempt outcome |
| `regate.ps1` `Step-Ctrlc` (`Start-Process`, about line 730) | One owner Ctrl-C reaches the supervised command and its exit `0xC000013A` is the process exit code | Unproven until the Ctrl-C probe below passes; the `ctrlc` step keeps its expectation unchanged and records its result as before | The non-elevated probe (plan task 8, no Worker); then the `ctrlc` step itself |
| `elevated-host.ps1` (`& jobrun` about line 91; `Start-Process` about line 120; the two-stage Ctrl-C) | The command's code in `$LASTEXITCODE`; the same Ctrl-C reaching the command from an administrator terminal | Same as above; its comment that a supervisor that ends its Job on Ctrl-C would end the Host before reclamation applies to tether and is kept. Runs only from the owner's administrator terminal | The probe is repeated once in an administrator terminal before the `elevated-host` step (plan task 14); the step records its own result |
| `regate.ps1` `drive-change` (`Start-Process`, about line 898) | `$p.ExitCode` of the supervised `run-code` and a redirected output | Same `Start-Process` pattern; tether returns the command's code | `drive-change` runs only with its own owner approval; argument building shares `Get-SupervisorArgv` |
| `host-nested.ps1` (`& jobrun`, line 74) | The Host app's own shell with no outer supervisor, so the recorded Job lineage is the Host's; the command's code in `$LASTEXITCODE` | The supervisor stays innermost. The step requires the fixture exit and report to agree under the case rules below. The recorded lineage shows tether's Job instead of jobrun's, which is evidence, not a gate condition | The `host-nested` owner step (plan task 14) |
| Documents and the recovery step | `jobrun --list` to check for the root's `codemode` and `codemode-gateway` processes | `tether --list [DIR]` lists tether runs, recent runs, legacy jobrun runs and processes whose command line mentions DIR, which covers runs started before the switch | Document review; `linkcheck`; `git grep` |
| An outer wrapper around a regate step (the owner's or an agent's) | A deadline longer than the step | The inner limits shrink to the outer deadline minus 60 s, so an outer `tether --timeout N` must exceed the longest chain of the step's own limits plus 120 s, or no outer wrapper is used from the owner's terminal | Plan task 14 states N per step |

- **Ctrl-C probe (one pass rule; re-audit N3, R2-2 and R3; simplified by [Decisions](#decisions) 5).** The probe decides
  whether tether can stand where `jobrun` stood for the `ctrlc` and `elevated-host` steps before any Worker-creating
  step. It is one reviewed fixed synthetic helper, `ctrlc-probe.ps1`, which creates no process and runs nothing it is
  given. Each run uses the two reviewed commands of plan task 8. The owner still confirms the outcome and absence of
  leftover probe processes before the administrator repeat and before any Native step (R8).
  - **Who runs the probe.** For task 8 only, the owner may delegate one non-elevated attempt to the lead in a fresh
    pseudoterminal (PTY) dedicated to that attempt. Both controls use the same PowerShell 7 session and the same
    reviewed commands as the manual run. The lead sends one Ctrl-C through that PTY only after the current control
    reports ready. Never signal a shared console or substitute Ctrl-Break, cancellation or a forced stop for Ctrl-C.
    The owner retains the manual path and runs the administrator repeat in task 14. No regate or Native step is delegated
    by this provision.
  - **Helper.** It takes one argument, a marker directory, and refuses (nothing created, the failure code) a directory
    that is not a fresh, empty directory directly under `.local/tmp/` with the fixed name prefix. Otherwise it creates a
    synthetic resource file `resource.tmp` in that directory, writes `self.json` (its own process ID and creation time)
    and then `ready`, and waits at most 30 s (its finite self-limit). One Ctrl-C is received by a C# `CancelKeyPress`
    handler (a static flag, `Cancel` true, compiled through `Add-Type` as `elevated-host.ps1` already does for its own
    calls; no new dependency) that the main loop polls every 200 ms. On the flag it writes `received`, runs the cleanup
    and exits with its dedicated Ctrl-C code; at 30 s without a signal it writes `expired`, runs the same cleanup and
    exits with its dedicated expiry code; a cleanup that fails exits with the failure code and no `cleaned`. The three
    dedicated codes lie outside {0, 1, 124, 125, 126, 137, `0xC000013A`}.
  - **Cleanup and the `cleaned` marker (one meaning).** The cleanup is one function used by both paths: it waits a
    finite 1 s (a cooperative cleanup that a supervisor cutting the helper off at once would interrupt), deletes
    `resource.tmp`, checks that it is gone and only then writes `cleaned`. `cleaned` therefore means "the cleanup
    completed and was verified", after `received` as well as after `expired`; which path ran is told by `received` or
    `expired` and by the exit code, and a pass needs `received` and the Ctrl-C code, so an expiry can never pass.
  - **Writes.** The helper writes only inside its marker directory (the markers, `self.json`, `resource.tmp`), so no
    evidence-write exception is needed. The marker directories stay under `.local/tmp/` as the raw evidence; the
    outcome goes, redacted, into the verification summary by hand.
  - **Controls.** Two, each with a marker directory of its own made fresh for it (so a marker of an earlier attempt can
    never satisfy a later control): direct, and under `tether --timeout 60 --`. Each is started with the
    `Start-Process` form of `Step-Ctrlc` (`-NoNewWindow -PassThru`), and the probe command holds the original
    `System.Diagnostics.Process` object of what it started (the helper on the direct path, tether on the other). Finite
    limits: the helper's 30 s, tether's 60 s and a 50 s deadline of the command. The independent stop means is that
    command: on the deadline or on any exception it stops the held object (never a bare process ID), and killing tether
    ends the helper through tether's Job. It never stops the held object before its wait has ended by exit, deadline or
    exception, so a cooperative cleanup is not cut off by the probe itself. Each control receives one Ctrl-C after its own `ready` marker appears.
  - **Exit observation (exact).** After each control the held object's exit and exit code are read (tether on its path)
    and the helper's own exit is read from its identity: the command opens the process whose ID and creation time are in
    `self.json`; absent, or present with a different creation time (ID reused), is exited; present with the same
    creation time is not exited, so it is stopped through that opened object and awaited for at most 10 s, and the
    control fails. A missing or unreadable `self.json` leaves the helper's exit unproven: the control fails, and the owner
    checks `tether --list` and the process list for leftovers before anything continues. The helper creates no process,
    so the helper (and tether on its path) are all the identities there are.
  - **Pass rule.** The probe passes only when, for both controls: (1) `received` and `cleaned` exist and
    `resource.tmp` is gone; (2) the held object's exit code is the helper's dedicated Ctrl-C code (on the tether path
    the command's own code passed through); (3) the exits of the helper and of the wrapper on that path are observed as
    above; and (4) the direct and the tether outcomes are equal in (1) to (3). The supervisor-chosen status (tether's
    `status=` line on stderr, or its absence) is recorded for each control; 124, 125, 126 and 137, or any tether-chosen
    status, never count as cooperative success. Equal exit codes alone prove nothing, which is why the cleanup markers and
    the observed exits are required. Any mismatch stops work for the owner; nothing is relaxed and no expectation is
    edited to fit tether. The actual Native expectations (`0xC000013A` for `ctrlc` and `elevated-host`) are unchanged;
    the probe is a necessary precondition, and those steps remain the evidence for Worker and tree reclamation. It is
    repeated once by the owner in the administrator terminal before the `elevated-host` step.
    For a PTY attempt, record the common outer supervisor separately from the inner tether under test. Require the
    current session's final comparison and confirmed exit of the PTY shell and its outer supervisor. Loss of the
    session, uncertain input delivery, an outer supervisor intervention or an unproven exit stops the attempt for the
    owner. Never combine attempts, recover a pass from saved files or retry automatically.
  - **Implementation-review items (re-audit 3; the probe is the runtime evidence, these are checked in the static
    review of the script and the probe command).** (a) The `CancelKeyPress` event runs on a thread-pool thread: the
    flag is `volatile` (or set through `Interlocked`) and no PowerShell script block is the handler. (b) PowerShell
    also processes the same console Ctrl-C and can unwind its pipeline: the review states the control flow explicitly,
    that is, that every way the flag can be seen (the poll, or an unwind into `finally`) reaches `received`, the
    cleanup and the dedicated exit, and `Cancel` true alone is not assumed to settle the host's behavior; a path that
    misses fails the probe. (c) The probe command waits on the held object first and its `finally` stops the object only
    after that wait ended, so the helper's 1 s cleanup is never cut off by the probe. (d) The script contains no process
    creation (no `Start-Process`, call operator, `System.Diagnostics.Process` or API call that creates one).
- Preserve the remaining regate state format, evidence, verdict rules, C-09 time caps and fixed commands outside the
  R8 pre-row check and the following observation and exit checks.

#### Case observations and command exits

- In `Invoke-Case` require a fresh successful `Get-Snapshot` **before** starting the C-09 command. An observer
  failure, missing or unreadable output, malformed snapshot or incomplete observation fails the step without starting
  that case. Apply the same validation to the after, delayed and settlement snapshots. Never use a later retry to
  erase an observation failure. Still attempt the required after observations when the launched command returns
  a failure. Preserve local evidence and use fixed diagnostics without output content or personal data.
- Require observer exit 0 and one object with the comparison fields of `residue-snapshot.ps1`. Require the arrays
  `mappings`, `storage`, `packages`, `acno`, `acl`, `runs` and `procs`, the six fixed ACL paths with nonempty SDDL,
  an integer `read_errors` of zero and `acno_last_status` equal to `0x8000001A` (enumeration complete). Reject
  unexpected product processes and locks. Keep the existing comparison rules and only the documented residue
  exceptions in [regate §3](../../specs/regate.md#3-steps). The lifecycle follow-on smoke also needs a fresh
  before snapshot showing exactly the expected last sample directory added to the saved baseline. Retain the
  saved baseline for the final comparison and require the exact removal evidence as before.
- In `Invoke-Case` use the actual supervisor exit. In `Step-HostNested` capture the directly invoked fixture's
  own exit immediately, with no stale value from an earlier command. Keep the existing Host lineage and Job
  evidence and the no-outer-wrapper rule. Require a single unambiguous case report for the expected ID and a
  matching build key. Keep the original report and record the actual exit separately in local step evidence.
  Missing, conflicting or mistyped evidence fails closed.
  - Ordinary and lifecycle controller reports require `row.verdict` equal to `matched`. Require an explicit null
    `cleanup_latch_write_failed` for ordinary reports or `cleanup_latch.cleanup_failed` for the controller.
  - Only the report-only `capability-grants` case uses the distinct [C-25](../../specs/conformance.md#c-25)
    shape without a row or either latch field. Require top-level `matched` with exit 0 and the `grants` object
    with `truncated` false, a lower-case SHA-256 in `sha256` and the three arrays `matches`, `unreadable` and
    `pipes_dacl_unchecked` matching their integer counts (`match_count`, `unreadable_count`, `pipe_count`).
    Nonempty lists remain for owner review. Keep the same snapshot rules and never print list contents.
- Match the integer exit to the **top-level** CLI verdict. Accept `matched` with 0. A `mismatched` with 1 is
  eligible only for the existing file-canary, ipc-handles or network-loopback exceptions. A `blocked` with 3 is
  eligible only for child-deny-launcher-exit or lifecycle-fault. In either nonzero case require the product's
  matching row verdict and nonempty applicable `row.exceptions`. The CLI owns the exception list and conditions.
  The two cases with a mandatory blocked item require `blocked` with 3. Host-nested requires `matched` with 0.
  No new exception is added. Reject all other combinations including `refused`, a missing code and
  supervisor codes 124, 125, 126 and 137 even with a passing-looking report.
- C-24 exercises valid and invalid snapshots, lifecycle baseline handling, each admissible verdict and exit pair,
  incorrect and reserved codes, wrong case, missing or mismatched required row, absent exceptions and cleanup
  failure. Cover the distinct report-only shape with a complete positive example and failures for `blocked`/3,
  incomplete grants, mismatched ID, key, exit or invalid snapshot. Keep ordinary missing-row and latch rejection.
  Inspect actual call order, early return, fresh exit capture and result checks without running a fixture, snapshot
  tool, Host or product. Failures stop the step before another case or a PASS. No test starts a Worker.

### Reuse

| Need | Reused | Not reused, and why |
|---|---|---|
| Run-ID syntax | `codemode_protocol::RunId::parse` (the CLI already depends on protocol) | A second hex check in doctor |
| Result content rules | `run.rs::content_blocks` and `is_base64` | A new base64 or block validator; the protocol crate in the Gateway (decision 9) |
| Depth rule | The core's constant and wrapper counts, mirrored as one Gateway constant with two boundary tests | A shared crate; a recursive walker |
| Per-call error | `tool_outcome`'s existing `received(Code::UnsupportedFeature)` | A new code or relay frame |
| Non-entry proof | The `Sandbox` field pattern of `cleanup_uncertain` and the `Steps` trait with a default no-op | A callback in `spawn`, a second spawn API |
| Lock removal | `Relay::settled`'s `store.remove(run_lock_name(...))` | A new store method or a doctor-side deletion |
| Child creation with a handle list | The pattern of the launcher (`launcher.rs`: `start`, `spawn_in_job`, `std_ends`, `handle_list`, `command_line`, `AttributeList`, `pipe`, the `CREATE` mutex) and the child-side checks of the Worker (`mitigation.rs`: `stop_std_inheritance`, `handle_flags`), re-written in the Gateway on the `windows` crate (R4) | Importing them (the Gateway depends on no core crate); the launcher's `JOB_LIST` (the Gateway's children inherit its self-Job); a handle-table sweep |
| Child supervision seams | `CoreLaunch::start`, `Downstream::spawn`, `Supervised`, `supervise`, `KILL_WAIT`, the Job check, the guarded pipes and `AsyncRwTransport::new_client` | rmcp's `TokioChildProcess` (it needs a `tokio::process::Command`; not used by the Gateway, [gateway §10.6](../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection)) |
| Pipes | `std::io::pipe`, `From<OwnedHandle>` for the std child streams and `tokio::process::ChildStdin/ChildStdout::from_std` | A `windows` `CreatePipe` import (needs `Win32_System_Pipes`, a feature change), Tokio `net` named pipes (a feature change) |
| Win32 calls | `windows` 0.101 features already enabled; the `job.rs` module style | A new feature or crate |
| UBR tests | Existing `policy_contract.rs`, `gate.rs`, `doctor.rs` tests and the `regate.ps1 -SelfTest` harness | A new test framework |
| Public-text check | `privacy-check.ps1`'s run-time comparison values, kind/file/count output and `git grep` plumbing; the `regate.ps1 -SelfTest` pattern | A second scan script and a second hook entry |
| chrono | C-23 and the regate `static` step | `deny.toml` |
| Supervisor | `tether`'s `--timeout SEC --` syntax, the same shape as `jobrun`'s; `tether --list`, `--help` | Any wrapper script or alias of the old name |

### Choices and alternatives

Each choice names the viable options, the trade-off and the recommendation the owner may change at approval.

**Finding 1, where the run ID is checked.**

| Option | Trade-off | |
|---|---|---|
| In `relay_owner_state` | One owner of the three states and of their tests; every caller gets the rule; the lookup is skipped by construction | **Recommended** |
| In doctor's prefix slice (skip or mark before the call) | doctor would hold part of the state logic; a second caller would repeat it | Rejected |

**L1, where and how the reply is checked.**

| Option | Trade-off | |
|---|---|---|
| Gateway validates before `response` with a mirror of the core rules, reusing `content_blocks` | Per-call `UnsupportedFeature` as R4 requires; no core change; the depth number must track the core | **Recommended** |
| Core turns the unparseable frame into a per-call error | Core parsing is the single source, but a frame that fails to parse cannot be attributed to a call (no `call_id` is trusted), and a core change moves both images | Rejected |
| Relay vectors for the two boundaries | They pin core frame verdicts, but they cannot drive a downstream reply or the Worker envelope, and need owner approval of new vector files and hashes | Rejected: vectors stay unchanged; two boundary tests (core: relay frame and Worker envelope, Gateway: validator) carry the same literal numbers and cite each other |

**L2, how non-entry is proven and what the outcome is.**

| Option | Trade-off | |
|---|---|---|
| Per-call flag set right before `spawn_fixed_worker`, plus a named deletion exception | Smallest change; the proof is the code position, independent of causes; keeps the window but removes its cost | **Chosen (owner)** |
| Split the checks out of `spawn` and run them before the lock write | The window only narrows (stop, expiry or the write itself still land between check and entry), so the lock cost remains | Rejected |
| Write the lock inside `spawn` through a callback after the checks | No deletion needed if nothing is re-checked, but a stop recorded during the sync write would then create a Worker (against "no new Worker after a cause"), and a re-check brings the deletion back; it also changes the sandbox API and leaves `Starting` registered when the write fails | Rejected |
| Report non-entry as a `Verified` cleanup verdict | Reuses the deletion rule, but `Verified` then means two things and the returned cleanup (visible in results) changes for every pre-Worker refusal | Rejected |

**L3, the method for both children** (decided by the owner after the audit; the table records why).

| Option | Trade-off | |
|---|---|---|
| Raw `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (R4) | Allow-list: the child inherits exactly the listed handles whatever other threads do, with no enumeration; costs a small `unsafe` module, its own wait and kill (replacing `tokio::process::Child`), and a suspended start so the Job check precedes the first instruction | **Chosen (owner)** |
| Serialized sweep that clears `HANDLE_FLAG_INHERIT` on the Gateway's own handles, then Tokio's spawn | Deny-list by enumeration; `GetProcessHandleCount` is a count, not a snapshot, so a closed counted handle and a new unvisited one can fake completeness, and the mutex does not serialize other code that opens or closes handles | Rejected (audit finding 1) |
| Clear the flag only on the three standard handles at startup | Cheap, but not an unrelated inheritable handle created later or by the Host | Rejected |
| rmcp `TokioChildProcess` for synth | Needs `tokio::process::Command` and hides the child handle the Job check and bounded wait need; wraps the same default spawn | Rejected |
| std `Command` with a raw attribute | The std attribute API is unstable on the pinned toolchain | Rejected |

Sub-choices of the chosen method:

| Question | Option | Trade-off | |
|---|---|---|---|
| Parent-side pipes and their async wrappers | `std::io::pipe` plus `From<OwnedHandle>` and `tokio::process::*::from_std` | No new feature; the same Tokio blocking-pool wrapper as today's pipes; `CreatePipe` ends are non-inheritable | **Recommended** |
| | `windows` `CreatePipe` | Needs the `Win32_System_Pipes` feature (a recorded-feature change needing a new review) | Rejected |
| | Named pipes through Tokio `net` | A tokio feature and lock-visible change | Rejected |
| Exit wait | 20 ms `WaitForSingleObject(…, 0)` polling in an async loop | No thread or callback; cancel-safe; at most 20 ms latency | **Recommended** |
| | `spawn_blocking` around `WaitForSingleObject` | A blocked pool thread outlives a dropped future and can hold the runtime open at shutdown | Rejected |
| | `RegisterWaitForSingleObject` (Tokio's own method) | No latency, but callback ownership and more `unsafe` | Rejected for now |
| Job order | Create suspended, check `holds`, then resume | No child code outside the Job; one more call | **Recommended** |
| | Spawn, then check, then kill (today) | The child runs until the check | Rejected |
| Owner of an unreaped startup child | Two fixed slots, core and synth, in the module's mutex | The Gateway has exactly two child kinds; one owner, one transfer, one shared reap deadline | **Chosen (owner, [Decisions](#decisions) 5)** |
| | A process-wide growable registry with a generic reap | More general than two kinds need; a per-entry wait bound needs an aggregate bound | Rejected (owner) |

**Public-text check.**

| Option | Trade-off | |
|---|---|---|
| New kind in `privacy-check.ps1` with the run-time comparison pair; every occurrence rejected, no allowlist | Matches the existing pattern (nothing machine-specific stored); one hook entry; the AGENTS.md rule is applied literally. A public release number equal to this PC's pair is rejected too (stated consequence) | **Chosen (owner)** |
| The same with a reviewed context or provenance allowlist for public release numbers | Lets a quoted public number through, but needs a place to store and review the allowlist and cannot tell a public number from this PC's value by bytes | Rejected (owner) |
| A general regex for any `build.five-digit` pair | Needs no registry read, but flags every public release number and cannot single out this PC's | Rejected |
| A separate named scan script | Clean separation, but a second hook entry and a second self-test to keep in step | Rejected |

**Supervisor.** Replace `jobrun` by `tether` everywhere the repository runs or documents a supervised command (owner decision),
with the per-caller handling of R9. Alternatives (keep `jobrun`; supervise only the top-level invocation with `tether`
and keep the repository tool name) were weighed by the audit and not chosen: the owner wants one supervisor, and the
open point they leave (how tether treats a console Ctrl-C) is probed, by the single pass rule of R9, before any Worker-creating step instead of assumed. The probe is one childless helper compared direct and under tether; a child-bearing helper with a driver script, a self-check mode and a persistent attempt record was designed first and rejected as disproportionate ([Decisions](#decisions) 5).

**Owner-step selection for Native G.** `fixed_fixtures_end_to_end` exercises the new core and Gateway children end to
end, including the new spawn path and `g-blocks`; `cooperative_ends_during_g_slow` exercises cancel and EOF with the
run-lock removal after `verified`, the path R3 edits. The four kill samples are not selected: the only code R3 adds
runs inside a live core, so a killed core or Gateway cannot reach it, and Native cannot make a real backend fail after
partial creation without an injected fault, which the boundaries forbid; the scripted negative tests of AC-3 are the
evidence for that path. The owner decided against any kill sample (Decisions, item 2).

## Acceptance criteria and assertions

Core tests are unit tests in the named source file unless a path is given; Gateway tests live under
`crates/codemode-gateway/`. Test names are proposals fixed in the plan. All JS and data in tests are self-authored.
Synthetic UBR values are 9999, 10000 and 54321; no value of this PC enters a tracked file.

| Criterion | Test | Input | Expected | Must not |
|---|---|---|---|---|
| AC-1 Finding 1 | `latch.rs` `relay_owner_state_refuses_a_malformed_suffix_before_lookup`; `doctor.rs` `run_locks_report_owner_states_without_deleting` extended; the existing `relay_owner_state_needs_an_ended_identity` | Suffixes `bad`, 31 and 33 characters, 32 upper-case hex, 32 characters with a non-hex digit, empty; each with an otherwise valid line whose ID equals the suffix and a lookup that reports no process | `unproven` for each; the lookup call count is 0; doctor lists the planted lock as `unproven`; live, ended, lookup-error and no-deletion tests pass; the new test fails on the unfixed code | Any lock deleted; `ended` for a suffix that does not parse |
| AC-2 L1 | `run.rs` units of the validator over raw JSON (an unknown top-level member, a non-boolean `isError`, a non-object `_meta`, image and audio `data` not base64, depth 29 and 30); Gateway `tests/run_code.rs` cases through a scripted downstream (image data not base64, audio data not base64, `structuredContent` at depth 29 and 30 as part of the full result); core `relay.rs` boundary test | The raw JSON cases; the complete replies; the core test builds the relay `tool_result` frame and the Worker ToolResult envelope for a result at depth 29 and 30 | The validator rejects each raw case (including the unknown member) and accepts depth 29; each invalid integration reply ends `response_received` `UnsupportedFeature` and the run reaches its fixture result; depth 29 is relayed unchanged and depth 30 is refused by the Gateway; the core test shows 29 passes `gateway_frame` and `encode` and 30 passes `gateway_frame` but fails `encode` (so 29 is the largest value both accept); fail before, pass after | A relay violation, `cancel{violation}` or a failed run; a changed valid reply; relay vectors changed; an integration test that claims to deliver an unknown member through rmcp's typed result |
| AC-3 L2 positive | `relay.rs` units with the scripted backend and store (hooks that record a cause or advance the clock), and a `policy_contract.rs` seam test | Cause in {user cancel, relay EOF, preparation expiry} recorded at each of: after the pre-lock stop check and before the lock write; during the synced write; after the write and before `enter(Starting)`. The seam test: each pre-check refusal (admission after an uncertain run, expiry, `enter` refused), then a refusal after backend entry, then a pre-check refusal again | Backend spawn calls counted by the scripted backend are 0, `backend_entered` is false and `Steps::entry_not_reached` ran exactly once; no lock remains; a lock of another run planted by the hook is untouched; status, code, stage and limit follow the R10 table; returned cleanup `Unknown`; main latch not written; a following run passes the latch check; the flag is per call | Inferring non-entry from stage, code or cause; a lock removed when the flag is true |
| AC-3 L2 negative | Same file | `spawn_fixed_worker` returns an error (alone; with each cause recorded before, inside and after the call); a successful spawn followed by a non-verified cleanup (existing); non-entry with a failing `remove` | `backend_entered` true, `entry_not_reached` never called; the lock stays; the next run is refused with `CleanupFailed` before the probe; the existing `run_lock_is_written_before_spawn_and_kept_unless_verified` passes; a failing removal leaves the lock and the run result unchanged | Any lock deletion after possible partial creation; a changed verdict mapping |
| AC-4 L3 | `spawn.rs` units (including the failure-cleanup seam tests); harness-free `tests/spawn_handles.rs` (`[[test]] harness = false`, re-runs its own executable as the probe); a control spawn with `std::process::Command`; the source search | Units: the handle list is exactly the three child-side ends, all inheritable, the parent-side ends are not, the environment block holds `SystemRoot` only (or is empty), the command line quotes the path. Failure-cleanup seam (the private Win32 trait of R4 with a fake that fails on demand, over a real suspended probe process): holds refused; `ResumeThread` failing; termination failing; termination requested but exit not observed within `CLEANUP_WAIT`; a panic in the fake between creation and handover caught by `catch_unwind`. Caller-level, with the fake trait over real suspended probe processes whose exit stays unobserved: the guard leaves one in the core slot and one in the synth slot through the real entry; the core caller (`CoreLaunch::start`'s error mapping) and the synth caller (`Downstream::spawn`'s mapping and latch) are driven with them, then through a second observation failure, another failed termination, a `shutdown` whose reap times out (both slots occupied), a caught unwind, a wrapper failure before the `holds` check (classified membership not proven) and a failure after a passing `holds` (membership proven). Integration: the test plants three pipe read ends in the test process, each pre-loaded with its own random token: A inheritable and created by the test (`SetHandleInformation` on its own pipe handle), B an inheritable duplicate of another pipe's read end, C not inheritable. It starts the probe through the shared function with core-style and synth-style options (each with the `holds` check passing, and once refusing) and, as the control, through `std::process::Command`, the default inheritance Tokio's spawn uses. The probe child is single-threaded and works in a fixed order, with no other thread touching any handle: read one stdin line; scan every handle value from 4 to 0x4000 in steps of 4 with `PeekNamedPipe` (test-local Kernel32 declaration: no feature change; it succeeds only on a pipe and consumes nothing, and with no concurrent reader it cannot block on a synchronous handle; the test fails if any planted value is not below the bound); write the findings and the echoed line to stdout; write to stderr; exit. The parent bounds every probe run by a 20 s limit (it then kills the probe through the child's own authority and fails the test) and the whole target runs under `tether --timeout 120` | Through the shared function the probe finds none of A, B or C at any value (the identity of the object, not whether a number is valid), its stdin line round-trips to stdout and the stderr write succeeds, and a missing executable returns an error with no process created; with the holds check passing the probe's marker file exists; with it refusing, the marker is absent (non-execution) and, as a separate assertion, the exit of the process is confirmed by the signaled process object within `CLEANUP_WAIT` and the slot of its kind stays empty; for a failed `ResumeThread` the same two assertions hold; with termination failing or the exit unobserved, the call fails and the child sits in the slot of its kind (the failed call returns no `Child`: one owner), keeps its termination authority (a later `reap` confirms the exit) and the outcome stays failed; after a caught panic the fake saw one termination request and one bounded observation, the marker is absent and the child is in its slot; after each caller-level step above the slot is still occupied with its handle open, the next start of that kind is refused before any creation (the core caller maps it to `VerificationFailed`, the synth path answers `ServerUnavailable` with `not_dispatched`), `Downstream::shutdown` ends with `reap` inside one total `KILL_WAIT` even with both slots occupied and unobservable (the elapsed time is bounded by one shared deadline, not one per slot), and only a real termination with the process object observed signaled empties a slot (a kill request alone never does); a deposit puts the moved `Child` into an empty slot exactly once and no caller holds a second owner; no run lock or `Cleanup` changes; the control spawn finds A and B at their own values and not C, so the probe is shown able to detect leakage; after the spawns the inherit flags of A, B and C are unchanged (the function touches no handle of the test); the search shows no child creation in `crates/codemode-gateway/src` outside `spawn.rs` except the pre-existing `#[cfg(test)]` junction helper in `src/root.rs` (not compiled into the product, not a Gateway child); the existing Job, shutdown, lifecycle and downstream tests (including `a_child_outside_the_job_is_killed_and_never_used`) pass; no run lock, cleanup verdict or `Cleanup` value is touched; the Worker handle-list tests (C-04, `ipc-handles`) pass unchanged | An unconfirmed child dropped, closed or counted as collected by a kill request; a `Child` both returned to a caller and deposited; a reap that waits once per slot; a planted token found in a child started by the shared function; child code run when `holds` refused; a refusal or failed resume that returns without an observed exit and without the child in its slot; a handle of the test changed; a `windows` feature added; `unsafe` in the test beyond the setup and the declared query |
| AC-5 Five-digit UBR | The tests of the R5 table: `policy_contract.rs`, `gate.rs` tests, `doctor.rs` tests, `regate.ps1 -SelfTest` (C-24) | Synthetic revisions 9999, 10000, 54321 and a value above `u32::MAX` | Parse, match, `is_supported`, `stale_line`, doctor output, regate key compare and draft row round-trip each value exactly; 1000 does not equal 10000 | A truncated, padded or re-formatted revision; a defect left unfixed |
| AC-6 Public-text check | `privacy-check.ps1 -SelfTest` (C-28), the hook, a final review | The R6 cases (dotted and JSON-member pairs in the index and in the tree; the collision, boundary and untracked cases; the registry-read failure and each git failure per scope); then the index and the tracked tree of the branch and the final diff and commit messages | Every R6 case as stated; no injected number, git message or path in any output; exit 0 on the real tree and index; the review (a reviewer other than the lead) finds no machine value in the change, its commit messages or the PR text, including numbers the scan cannot see (split or adjacent numbers, prose that describes the pair) | A value of this PC in a tracked fixture; a collision resolved by splitting or rewording the pair into recombinable pieces; a success of one scope masking a failure of the other; `--no-verify` |
| AC-7 chrono | C-23 on both locks; D-15 text | C-23 on both locks plus the separate offline core check in R7 | All commands exit 0. D-15 is recorded. The core JSON warning is saved and its ID and title appear in the verification summary and PR text. Both locks stay unchanged. | A missing warning, an ignore entry, a hiding config or a dependency change |
| AC-8 Checks | AGENTS.md fmt, clippy and test commands for the core and the Gateway workspace; `linkcheck`, `doc-tokens`, `privacy-check` | Branch head and the final candidate | Every command exits 0; no failed test; Native tests listed as ignored | Weakened or deleted tests; `--no-verify` |
| AC-9 Inputs | `lockcmp`, `featcmp`, C-06, C-23 and `git diff --stat` against `135cf3b`; the Worker hash check of R9 | Both locks, resolved features, `.cargo`, `rust-toolchain.toml`; the two Worker builds in the scratch target directory before and after the comment edits; the current row's build commit read from the ignored verification summary | No third-party difference and no feature difference; Worker dependency set unchanged; the diff of `crates/codemode-worker` and `crates/codemode-protocol` against `135cf3b` is the two comment lines and nothing else (same line count); the two scratch Worker hashes are equal, or the difference is recorded with its cause in the verification summary (no equality with the current row's Worker hash is claimed) | A dependency, feature or build-input change; a hidden hash difference |
| AC-10 Regate | C-24 synthetic checks and C-25 steps in [regate §3](../../specs/regate.md#3-steps) order | Stable supported host and reviewed final Release candidate, each Worker-creating step after its owner checkpoint (R8) | R8 stops failed preconditions before `echo`. R9 requires usable snapshots before each observed case and the correct exit for every accepted case report. Every mandatory step passes in order. Independent draft review, owner approval naming the draft hash, wrong-hash `apply` refused, correct `apply`, C-08 Ready with `row_matched` and `post` PASS | A hand-edited row, missing UBR, premature fixture, mixed-key evidence or non-final candidate |
| AC-11 Native | **(owner)** `native_g` `fixed_fixtures_end_to_end` and `cooperative_ends_during_g_slow` (each `--ignored --exact`, Release) on the new row | Fixed fixtures through the Release Gateway | Each as the R15 evidence of the archived change requires; cleanup `verified` where it says so; no lock left after the cooperative case | A claim for an unrun test |
| AC-12 Contracts | Document review; `linkcheck`; `doc-tokens`; privacy check | The list below, both READMEs and the `jobrun`-to-`tether` text edits | Each changed contract and both READMEs state what was built; README.md and README.ko.md change together | Machine data in tracked text |
| AC-13 Supervisor | `regate.ps1 -SelfTest` (C-24); `regate.ps1 -Step preflight`; the Ctrl-C probe (plan tasks 8 and 14) with `ctrlc-probe.ps1`; `git grep -n -i jobrun`; `linkcheck` | The self-test cases for `Get-SupervisorArgv` (the argument shape, a limit below 1 s refused, a limit above 10800 s refused) and for `Get-N08Attempt` (a passing-looking summary with each of 124, 125, 126 and 137 is `supervisor-failed`, never `pass`; code 0 with a passing summary is `pass`; code 0 with a failing or missing summary is `not pass`); preflight's two synthetic checks (`tether` resolves; the fixed command `pwsh -NoProfile -Command exit 7` returns 7 and a 1 s limit on a fixed sleeping command returns 124); the probe of R9 (direct and under tether, one Ctrl-C each, non-elevated manual or delegated PTY run, then the owner repeats it in an administrator terminal before `elevated-host`); the search outside `docs/changes/archive/`, `docs/conversations/` and `docs/changes/m2-followups/` | Self-test exit 0 including R9 case observations and command exits; preflight checks true; the probe passes by the R9 rule (`received` and `cleaned` markers, the cleanup resource gone, the helper's dedicated Ctrl-C code, the exit of the helper and, on its path, of tether observed from the held object and the helper's identity record, direct equal to tether, supervisor status recorded and never 124, 125, 126 or 137 as success) or the mismatch is reported to the owner before any Worker-creating step; the search lists nothing; the changed documents and scripts read `tether` | A Worker-creating step before the probe and preflight pass; an accepted n08 attempt with a reserved supervisor code; a relaxed check or an edited expectation to fit tether; a probe helper that creates a process |

## Contracts changed

All entries are **[proposed]** until the owner approves this spec.

- [gateway](../../specs/gateway.md): §10.6 Job bullet (a child is created suspended and resumed only after the Job check)
  and Start bullet (the Gateway creates synth itself with an explicit handle list, no longer "with Tokio's process
  API"), and §11.2 first bullets (children inherit exactly their three standard handles, R4); §11.6 outcome table (a
  complete reply the core cannot carry is `response_received` `UnsupportedFeature`, with the R2 rules and the depth
  bound); §11.10: the **introduction of the owner recovery procedure** ("Nothing in the product or tests deletes a run
  lock except its own core after `verified`" gains "or after the Sandbox reports that backend entry was not reached",
  R3), the Clearing bullet and "What remains" (the same exception), recovery step 1 (`tether --list`, R9) and step 2
  text (a suffix that is not a run ID is `unproven`, R1).
- [native-gate](../../specs/native-gate.md): §2 C-04 table (a revision above 9999, R5); §6 relay run lock bullet and §9
  reclamation lock ("only three exceptions" becomes four: the relay core deletes its own lock when
  `backend_entered` is false; `Verified` keeps its meaning) and its owner recovery steps 1 and 2 (R9, R1).
- [workspace](../../specs/workspace.md): §2 unsafe sentence for the Gateway ("the one exception is the Gateway's own Job
  module" becomes the Job module and `spawn.rs`, each for its Windows calls alone with a safety comment, plus the
  `tests/spawn_handles.rs` target, narrowly: for the synthetic-handle setup on the test's own pipe handles (`SetHandleInformation`,
  duplication) and for read-only handle queries through one reviewed test-local Kernel32 `PeekNamedPipe` declaration,
  with no `windows` feature added; R4) and the tool prerequisites (`tether` for
  `jobrun`, R9); §3 privacy check bullets (the `os-build` kind, its policy, two scopes, fail-closed rule and limits;
  R6).
- [regate](../../specs/regate.md): §2 common rule (every external command is supervised with `tether --timeout N --`),
  §3 `cases` (R8 pre-row checks, R9 observations and exits), `lifecycle`, `host-nested`, `n08` (R9), `preflight`
  (the two synthetic supervisor checks), and the §5 self-test list (R5, R8 and R9).
- [conformance](../../specs/conformance.md): the required-tool and supervision sentences and every command text that
  names `jobrun` (C-02 to C-23, the controller and time sentences, the N-08 and host-nested rows; R9); C-04 (seam
  assertions), C-12 (relay lock release and L1 boundary), C-23 (the accepted advisory sentence), C-24 (five-digit key,
  pre-row, case observation, exit and supervisor checks), C-25 (order, observations and exits), new C-28 (privacy self-test).
- [decisions](../../specs/decisions.md): D-15 (R7); D-14's run-lock item is referenced, not rewritten.
- README.md and README.ko.md: the run-lock paragraph (the lock is also removed when no Worker creation was attempted),
  recovery step 1 (`tether --list`) and, if the status line changes, the status line; both in one commit.
- Not contracts but changed by R9: `scripts/regate.ps1`, `host-nested.ps1`, `elevated-host.ps1`, the one new fixed
  script `ctrlc-probe.ps1`, the comment lines of `native_conformance.rs`, and one comment line each in `codemode-worker`
  `main.rs` and `codemode-protocol` `lib.rs` (within their existing lines).
- Unchanged: [ipc-protocol](../../specs/ipc-protocol.md), [run-code](../../specs/run-code.md),
  [product](../../specs/product.md), AGENTS.md.

## Preservation

- The gate row key, P0 values, the isolation policy, the Worker dependency set (C-06) and both lock files are
  unchanged (AC-9). The relay and MCP vectors and their hashes are unchanged (R2).
- doctor still has exactly the three owner states and never deletes; a `live` or `unproven` lock stays blocking;
  nothing deletes an existing lock or record automatically.
- A lock is removed only by its own core after `verified` (existing) or after a flag-proven non-entry (R3). Any path
  where a Worker may have existed keeps the lock exactly as today (AC-3 negative).
- A reply the core can carry is relayed byte for byte as before (AC-2); the fixed fixtures and synth results are
  unchanged.
- Child start keeps the Job membership check (now run before the child's first instruction), piped stdio,
  `kill_on_drop`, cancellation, bounded shutdown and the cleared environment; the launcher's handle list and the
  Worker handle checks are untouched. The only edits under `codemode-worker` and `codemode-protocol` are the two comment lines of R9, inside their existing lines.
- The execution scope, Mock Broker, `codemode run-code` path and the Host-facing result forms do not change.

## Decisions

Owner decisions on this spec's open questions (UI, 2026-12-12), after the design audits. The earlier owner decisions (L3
handle list, the exact-pair public-text policy, `tether`) are in the [intent](intent.md#decisions) and are applied in R4,
R6 and R9.

1. L2: a named deletion exception; `Cleanup::Unknown` and every Host-visible field stay unchanged (R3, Choices).
2. No Native kill sample; the Native G checks are `fixed_fixtures_end_to_end` and `cooperative_ends_during_g_slow` (R8).
3. The other privacy kinds stay index-only; `os-build` scans the index and the tracked tree; every kind fails closed on a
   scan failure (R6).
4. Comments that are not directly related to the code are removed rather than renamed: the external-supervisor part of
   the two Rust comments that name `jobrun` as an external cap (`codemode-worker` `main.rs`, `codemode-protocol`
   `lib.rs`), within their existing lines so that the line count and every panic location stay, and the same for the
   `native_conformance.rs` comments (R9, Worker hash evidence).
5. Simplify, after the third design audit (UI, 2026-12-12): the Ctrl-C probe is one childless helper compared direct and
   under tether, with no separate driver script, no self-check mode and no persistent attempt record (the existing owner
   checkpoint is the gate); the Gateway keeps an unreaped startup child in two fixed slots, core and synth, instead of a
   process-wide growable registry (R4, R9).
6. For the non-elevated task 8 probe, allow a dedicated PTY to reduce manual input. This tests the supervised command
   in that session only. The administrator repeat and the actual owner-operated console steps remain mandatory (R9).

## Open decisions

None.

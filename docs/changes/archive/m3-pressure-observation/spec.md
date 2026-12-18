# Spec: M3 scoped pressure observation
Status: draft

## Goal

Define, for approval and independent review, a test-only observation that can tell a write held by pipe capacity
from a write that is merely queued, in the two M3 v2 delayed-read and reader-closed cells, without changing the
product. The design is complete when each rule below is testable and each failure ends in a named verdict. It does
not show that the native thread flag works for a synchronous pipe write on this PC, and it records no run result.

## Rules

### R1. Claim, verdicts and what is never claimed

- **Claim.** A loaded cell is ESTABLISHED only if, before the peer is released or closed, a native sample showed
  pending I/O on the one worker that carried the original target write, with every exclusivity fact of R7 intact,
  and the unloaded and capability controls of R8 passed in the same recorded run set. The wording is: load-associated
  pending I/O on the identified worker in this instrumented arrangement.
- **Never claimed.** Exact kernel quota, pipe capacity, the cause of waiting, production scheduling, a Job or process
  property, behavior of a later Tokio, or anything about a real server. A positive flag alone never passes; a
  negative or missed sample proves nothing about absence of pressure.
- **Verdicts.** `ESTABLISHED`, `REJECTED(reason)` (the observer refused a sample that a naive oracle would accept) and
  `BLOCKED(reason)` (evidence missing). Reasons are a closed set: `NoWorker`, `TwoWorkers`, `WorkerStopped`,
  `WorkerReplaced`, `RouteNotEntered`, `NotTheTargetLine`, `UnaccountedJob`, `ForeignIo`,
  `NoPositiveSample`, `SampleError`, `HandleProtocol`, `QueueVariant`, `SimulatedSource`, `StaleFlag`,
  `CapabilityMissing`, `ContrastMissing`, `TerminalMismatch`, `TeardownUnclean`, `DeadlineBeforeRelease`,
  `ControlExpired`, `StartupFailed`. `HandleProtocol` covers a failed or unexpected handle operation (duplicate, wrap, close) and a failed or unexpected native
  wait. A failed pending-I/O flag query is `SampleError`, nothing else.
  A selector passes only when its cell reached the verdict the table in R8 or the acceptance table names.
  Any other result fails the selector, and the row stays BLOCKED. A passing selector is a test result; the gate
  verdict follows [conformance §8.1](../../specs/conformance.md) through the ledger and independent review.
- **Labels.** The two existing selectors `run::relay_order::controls_b4_pipes_v2_synth_delayed_read` and
  `run::relay_order::controls_b4_pipes_v2_synth_reader_closed` stay unchanged, stay held, and are labelled
  preloaded-transport ordering controls. This change adds selectors; it edits none of them. While they stay held, every
  complete suite that includes them stays held as well (R12 B-4); no result here clears that hold.

### R2. Pinned facts the design stands on

Read statically from the locked `tokio 1.54.1` source; they are the decisive facts, not a promise about later
releases. The implementation must re-read each against the lock before use and stop on any difference.

| Fact | Source |
| --- | --- |
| `ChildStdin` on Windows holds a `Blocking` adapter over a shared std file; construction does not choose a runtime | `process/windows.rs` 193-261 |
| In its idle state a write copies at most 2 MiB, submits one blocking job, becomes busy and returns the accepted count without waiting for the job. The job may not have started, may be running or may already have finished when the poll returns (a scheduling race); the design never assumes which. While busy, a write only polls the earlier job | `io/blocking.rs` 29, 156-198 |
| The job is a `write_all` on the std file, so one write job is one looping OS write path | `io/blocking.rs` 331-338 |
| A flush after a write is a separate job. A busy poll polls the earlier job; if that job has already completed the same poll returns to the idle state and goes on to submit the flush job, so any inner poll can advance the adapter and submit a second job. With nothing owed a flush returns ready. The std file flush returns success without an OS call (the lead checked the pinned Rust 1.100.1 library, `fs.rs` 1452 and 1531 and `sys/fs/windows.rs` 644; not re-read by the writer) | `io/blocking.rs` 188-237 |
| `Runtime::enter` returns a guard that sets the thread's runtime context and must be dropped in reverse order of creation, or it panics | `runtime/handle.rs` 39-90; `runtime/runtime.rs` 424 |
| Submission uses the runtime context current at the poll. The adapter's jobs are not mandatory, and a non-mandatory job is cancelled only on the paths that reach the shutdown drain or that push after shutdown began. Beginning shutdown does not empty the queue, and a worker that is executing a job returns to the busy loop and pops queued jobs, so a job queued behind a running one can still run after shutdown began. The design never relies on a queued job being discarded | `runtime/blocking/pool.rs` 238-245, 576-580, 614-622, 655-663, 700-712, 742-746 |
| For a current-thread runtime the thread cap is `max_blocking_threads` with no scheduler thread; threads start on demand; an idle worker is notified; the default queue is one FIFO unless `TOKIO_UNSTABLE_SHARDED_BLOCKING_QUEUE` is set | `runtime/builder.rs` 250-258, 1769; `pool.rs` 286-290, 462-506, 627-638 |
| A worker enters its runtime, calls the start callback, runs jobs, then calls the stop callback before the thread has returned. After the keep-alive an idle worker exits and a later job starts another | `pool.rs` 508-528, 655-695, 756-773 |
| `shutdown_timeout` returns nothing; it waits for worker exit signals only for a nonzero bound; zero is a background shutdown; dropping the runtime waits without bound and panics inside an async context | `runtime/runtime.rs` 457-496; `blocking/shutdown.rs` 37-70; `pool.rs` 314-347 |
| Blocking-pool counts and queue depth are unstable metrics, unavailable without a build flag | `runtime/metrics/runtime.rs` 249-310, 569 |

Native bindings in `windows 0.101.0`, already inside the selected `Win32_Foundation` and `Win32_System_Threading`
features, so no feature changes: `DuplicateHandle`, `CloseHandle`, `GetCurrentProcess`, `GetCurrentThread`,
`GetThreadIOPendingFlag`, `WaitForSingleObject`, `THREAD_QUERY_INFORMATION`, `THREAD_SYNCHRONIZE`. See the Microsoft
references for [GetThreadIOPendingFlag](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreadiopendingflag),
[DuplicateHandle](https://learn.microsoft.com/en-us/windows/win32/api/handleapi/nf-handleapi-duplicatehandle) and
[GetCurrentThread](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getcurrentthread);
they were not re-fetched for this design.

### R3. The Pool: one dedicated worker with explicit submission

- The test-only `Pool` is one `tokio::runtime::Runtime`, built, kept and finally shut down by the lifecycle thread of
  R10 and never handed to another thread: current-thread builder, `max_blocking_threads(1)`, a fixed
  keep-alive (60 s in every cell except the replacement control, which uses 50 ms), start and stop callbacks, no
  I/O or time driver, never driven by `block_on`, never entered except as R4 says. The test refuses to start (BLOCKED
  `QueueVariant`) if `TOKIO_UNSTABLE_SHARDED_BLOCKING_QUEUE` is set to anything but empty or `0`.
- Only a restricted `RouteHandle` leaves the lifecycle thread (R10); it offers the synchronous enter of R4 and the
  ledger submissions and nothing else. The only submissions are the **ledger entries**: `Warm` (a fixed job
  with no I/O that returns at once), `Target` (the routed write of R4), and, in controls only, `Gate` (a fixed job with
  no I/O that waits on its own release flag and ends by itself at its absolute 3 s cap), `Foreign` (a bounded own
  blocking read on an own empty pipe, ended by closing that pipe's writing end) and `Capability` (a bounded own
  write). Each job reports `Started`, `Finished` and whether it ended by release or by its own cap or end (`expired`),
  except `Target`, whose start can be shown only by R7. An `expired` control job is `ControlExpired`: the queue
  history it was meant to hold no longer exists. A job not in the ledger cannot exist by construction.
- The Pool counts start and stop callbacks and keeps the worker identities of R6. Metrics are not used.
- A positive cell's ledger is exactly `Warm` finished, then `Target`. Anything else is `UnaccountedJob`.

### R4. Quiescence, arming and the one routed write

Before arming, all of these hold and are recorded: one launch; negotiation settled (no flush owed and every handed
off byte independently received); the prefill completed, closed and reclaimed (loaded cells) or absent (unloaded);
the adapter's last inner flush returned ready, so it is idle with nothing owed; the Pool has exactly one worker that
finished `Warm`, no stop callback, an idle baseline of three consecutive negative samples 2 ms apart; the peer is
gated and has read nothing of the call.

Then the observer is armed. The first nonempty `poll_write` of the production writer after arming is the target:

- It must be one complete line ending in LF whose JSON `method` is `tools/call` with name `echo` and the unchanged
  arguments `{"message":"synthetic"}` (the exact echo trace of the existing cell); otherwise `NotTheTargetLine`.
- Inside that single synchronous poll the wrapper enters the Pool's runtime context through the `RouteHandle`, calls the inner poll, and drops
  the guard before returning. The guard cannot cross an await. Exactly one enter and one inner write poll occur.
- A pending or failed result, or a count different from the line length, is BLOCKED `RouteNotEntered`. A ready
  positive count is the **handoff**; it is not entry into the OS and not completion.
- No other poll (flush, shutdown, a second write, a read) is ever routed. After the window, later polls run in the
  ordinary test context and are not part of the sample.
- Accounting: the Pool must now show one started worker, zero stops, `Warm` finished and `Target` submitted.

### R5. The observer gate

While the sample window is open (from the return of the target poll to the release of R7) the wrapper **never calls
any inner method**: a write, flush or shutdown poll that arrives returns pending without touching the inner adapter,
so no second job can be submitted or advanced. A busy inner poll could find the write job already finished and go on to
submit the flush job (R2), and the job may have started or finished before the target poll even returned, so no inner
poll is safe. This is the only difference from the existing counting wrapper.

- State, waker slots (one per method) and release live under one mutex. A poll checks the state; if the window is
  open it stores its waker (replacing a stale one) and returns pending; if released it passes through. Release sets
  the state and takes the wakers under the lock and wakes them after unlocking, so a waker registered at any moment
  is woken exactly once and none is lost.
- Dropping the wrapper is not a poll. It is allowed on the abort path and recorded.
- Release happens only at the gate: after the final accepted sample (the end of the 250 ms window in the unloaded
  control), on an explicit failure, or at the absolute hold cap of R10. A timer, a task drop or an ordinary poll never releases it.
- A pending that the gate inserted is counted in separate `inserted_pending` counters and is never pressure evidence.
  The existing counters of the inner adapter stay as they are and keep their meaning.
- Write and flush stay distinct: the handoff is the ready write count; the flush job exists only after the write job
  has finished and an inner flush poll sees the adapter idle. Completion of the write job is therefore shown only
  by the peer's raw receipt and by the inner flush returning ready after release; there is no direct signal, and the
  design never infers it from a pending or a counter.

### R6. The native probe and its handle protocol

Test-only, inside the existing `#[cfg(test)]` part of the `spawn.rs` boundary, with a safety comment per call, fixed
pinned features and no new feature, module, crate or dependency. Subject to owner decision Q1.

1. **Capture on the worker.** The Pool's start callback runs on the worker. It gets the worker's own pseudo handle
   and the process pseudo handle and duplicates the former inside this process, not inheritable, with
   `THREAD_QUERY_INFORMATION` and `THREAD_SYNCHRONIZE` only and zero duplicate options (explicit access, no same-access). The result is checked: an error or an invalid handle
   is recorded as `HandleProtocol` and never unwrapped or panicked on. A pseudo handle is never used by another thread.
2. **Ownership.** The returned handle is wrapped at once in a std owned handle inside a reference-counted record
   (no fallible step between the call and the wrap). Closing is the drop of the last reference, so it is exactly once
   by construction and cannot overlap a query that holds a reference. The raw value never crosses the probe's API.
   The API offers only: a sample returning `Positive`, `Negative` or `Error`; a bounded wait returning the four-valued
   result of item 4; and drop. A second start callback stores its handle in an `extra` list and marks the pool `TwoWorkers`
   or `WorkerReplaced`; every handle ever opened is accounted for (`opened` equals `closed` at the end).
3. **Sample.** One pending-I/O flag query on the retained handle per sample. A failed call is `SampleError`. The flag
   is a sample of any pending I/O of that thread: it does not name a handle, request, operation or cause.
4. **Waits and their four results.** The wait returns `Signaled`, `Timeout`, `Failed` or `Unexpected` (any other
   native value, such as an abandoned wait), mapped from the raw native result; never a boolean. In sampling (zero
   duration) only `Timeout` means a live worker; `Signaled` is `WorkerStopped`; `Failed` and `Unexpected` latch
   `HandleProtocol`. In the exit wait only `Signaled` is exit; `Timeout` is an unconfirmed exit (unclean); `Failed`
   and `Unexpected` latch `HandleProtocol` and are unclean. The latch is a persistent field, set once and never
   cleared: a later successful wait cannot erase an earlier missing or failed observation. There is no fallback: a
   callback count, a returned shutdown, a join or a new handle never replaces a failed wait, and no failed call is
   retried on another handle.
5. **Verdict token.** Only this native sample code can construct a positive sample token. A simulated source can only
   produce a `Simulated` value that the verdict always refuses (`SimulatedSource`), so a simulation cannot make a positive.

### R7. Sampling, attribution and the single verdict rule

The sample loop runs on the test's own thread (never on the Pool) at a 2 ms tick. A sample counts only when the
fact vector is identical immediately before and after it. The vector: Pool ledger exactly as R3 requires (in a control, the ledger R8 names for it, whose typed rejection then
takes precedence); start count
1, stop count 0; the retained worker's zero-duration wait returned `Timeout`; one enter and one inner write poll; zero inner polls
since the target; the peer gated with zero bytes of the call received and nothing parsed; no open prefill actor; the
adapter's accepted count equal to the base plus the target line; `inserted_pending` only.

- The **first positive** must occur within 2 s of window opening; the **last positive** must be taken at least 250 ms
  (the existing `STALL`) later, immediately before the release or close action, with the vector unchanged. A job that
  finished in between would show negative, so two positives span the window without any wait being evidence.
- No positive in 2 s with every fact valid is BLOCKED `NoPositiveSample`, whether the job was queued, finished early
  or never held. A sample error is `SampleError`.
- **Verdict precedence.** The first reason that applies in this fixed order is the reported one; later facts are
  still recorded but never replace it: (1) `QueueVariant`, `StartupFailed`; (2) the `HandleProtocol` latch,
  `SimulatedSource`; (3) `RouteNotEntered`, `NotTheTargetLine`; (4) worker identity: `NoWorker`, `TwoWorkers`,
  `WorkerStopped`, `WorkerReplaced`; (5) the ledger: `ControlExpired`, `UnaccountedJob`, `ForeignIo`;
  (6) `SampleError`; (7) `NoPositiveSample`; (8) `DeadlineBeforeRelease`; (9) `TerminalMismatch`, `StaleFlag`;
  (10) `TeardownUnclean`. A positive sample taken while any of (1) to (5) applies is an **invalid positive**: it is
  recorded, is never evidence and never changes the typed reason. A negative sample while (1) to (5) are clean is a
  **valid negative** and only then is it `NoPositiveSample`.
- **Attribution statement.** On the worker the only OS I/O is the target's one write path. The start callback's handle
  duplication and `Warm` are not I/O requests, the gate withholds every inner poll so no flush or second job exists, and
  the std file flush makes no OS call (R2). No assumption is made about the Gateway's Job object, OS scheduling order or other threads.
- After the terminal action and the flush, one more sample on the same worker must be negative; a positive then is
  `StaleFlag` and the cell is BLOCKED.
- Release or close never happens before the last positive. If the cap of R10 passes first, the gate is released in
  abort mode and the cell ends `DeadlineBeforeRelease`.

### R8. Controls (all before the loaded cells count)

| Selector (all `run::relay_order::`) | Shape | Passes only with |
| --- | --- | --- |
| `controls_b4_pressure_probe_capability` | Own data only, no Gateway: three own cells on the Pool worker, each with an own pipe pair and a gated own reader: loaded then drained, loaded then reader closed, unloaded. The loaded shape is the existing 4096-byte prefill from its own thread, then one own write of a fixed 256-byte line | Idle baseline negative; loaded cells show first and last positive with the reader gated and the write unfinished; the write ends as drained or failed; a negative sample afterwards; the unloaded write finishes with no positive. If the loaded write is not held, the cell is BLOCKED `CapabilityMissing`. The size is never enlarged and no second trial is made |
| `controls_b4_pressure_probe_rejects_unstarted` | Real adapter, loaded shape. Before the target is routed `Gate` is started and unfinished on the only worker, so the target is queued behind a deliberately held job. Acceptance is proven by `Gate` started and unfinished at the handoff return and at every sample, plus the handoff returned ready | Poll history exactly: one routed inner write poll, then inserted Pendings only; zero inner polls after the target; zero real flush observations. Asserted: accepted count up by the line length, `due` true, `Gate` occupying the worker at every sample (true queue occupancy), real flush-pending count unchanged, `inserted_pending` counted apart. Verdict `REJECTED(UnaccountedJob)` whatever the sample says. Ending: the peer is released first and positively draining, then `Gate` is released, the queued target runs and completes, and the flush, full call, reply, EOF and native worker exit follow. `Gate` ended by release, not by its cap |
| `controls_b4_pressure_probe_rejects_foreign_io` | As above with `Foreign` (a blocked own read) holding the worker | Same poll history and asserted facts, with `Foreign` occupying the worker. The sample may be positive (it must be, else `CapabilityMissing`); it is an invalid positive and the verdict is `REJECTED(ForeignIo)`. Ending: the peer is closed first and observed closed, then the foreign pipe's writing end is closed, the queued target runs and fails at once, the adapter's failure is observed, no call is parsed, and the native worker exit is confirmed. `Foreign` ended by that release, not early |
| `controls_b4_pressure_probe_rejects_replaced_worker` | Keep-alive 50 ms: `Warm` runs, the worker exits and is natively confirmed exited, then the target starts a second worker | Verdict `REJECTED(WorkerReplaced)`; both handles accounted and closed |
| `controls_b4_pressure_probe_fails_closed` | Test seam over the probe and the facts, never a native call: duplicate failure and invalid handle (`HandleProtocol`), pending-I/O query error (`SampleError`), wait `Failed` or `Unexpected` during sampling and again at exit (`HandleProtocol`), wait `Signaled` during sampling (`WorkerStopped`), wait `Timeout` at exit, a later successful wait after a latch, handle used after close, thread creation failure, startup panic, start count 0 or 2, stop count above 0, ledger mismatch, expired control job, route not entered, not the target line, sharded variant, simulated positive, stale positive after drain, contrast absent, capability absent, and invalid positives under each of the precedence reasons | Every injection yields its named `BLOCKED` or `REJECTED` in the precedence order of R7; the latch survives later successes; none yields `ESTABLISHED`; there is no path from simulated facts to it |
| `controls_b4_pressure_probe_teardown_paths` | The failure and partial-construction paths of the R10 table, each with its own lifecycle owner and no Gateway, including the busy-worker history with a queued target | Each expected cleanup, ledger and `pool_unclean` result of the R10 table; the body's panic stays primary; every thread-owned handle is closed and every worker's native exit confirmed or the cell fails |
| `controls_b4_pressure_v2_unloaded_gated` | Real adapter, both peer revisions, same permitted call, no prefill, peer gated | Handoff, then a window of 250 ms with no positive sample; gate released; inner flush completes while the peer is still gated and has received nothing; only then the peer is released and the full call, reply and EOF follow |

**Why the old real-Pending conjunction is not reproduced.** The old oracle needed the counting wrapper's real inner
pending-flush count to rise. That needs an inner flush poll, which R5 bars for the whole window and which has no
exception: it could advance the adapter or submit a second job, and it would conflate a real adapter observation with
the gate's own. The queued controls therefore assert only what the unchanged gate exposes: the accepted count, the
owed flush (`due`), the true queue occupancy by the deliberately held job, zero inner polls after the target and zero
real flush observations, with inserted Pendings counted apart and never as real ones. The coverage limit is explicit:
these controls do not show that a real pending flush would also have been seen. The occupancy proof replaces the
old scheduling-only component and is stronger for the purpose of rejecting a queued target. The same applies to `Foreign`.

An unloaded cell that shows a positive, or a capability cell that shows none, makes every dependent loaded cell
BLOCKED (`ContrastMissing` or `CapabilityMissing`). The unloaded gated control requires adapter write and flush
completion only; it never requires a reply while the peer is gated. The loaded cells and the unloaded control differ
in nothing but the prefill.

### R9. The loaded cells and their terminal outcomes

Selectors `controls_b4_pressure_v2_observed_delayed_read` and `controls_b4_pressure_v2_observed_reader_closed`, each
running both peer revisions (2025-11-25 and 2026-07-28) in sequence like the existing selectors. The shape is the
existing prefill (4096 bytes through a duplicate made before the wrapper took the original), the existing unchanged
permitted `echo_params` (no padding) and the existing peer, with R4 to R7 added.

- **Delayed read:** after the last positive the peer is released. Then: the peer consumes exactly the fixed prefix,
  parses exactly one call with the unchanged arguments and replies; the inner flush completes; the call line is `tools/call`, `echo`, `{"message":"synthetic"}`; the accepted count
  equals the peer's raw receipt; no adapter failure; no cancel; EOF on the Gateway's clean close; no replay; one launch;
  the post-drain sample is negative.
- **Reader closed:** after the last positive the gated peer is closed. Then: the end is `Quit`; no prefix consumed and
  no call parsed; the call fails; the adapter reports its own failure; one launch; the post-close sample is negative.
- A late or missing terminal fact is `TerminalMismatch`. The recipient facts always come from the peer's own raw
  counters, never from the Gateway's tally.

### R10. Ownership, teardown and the absolute timing budget

**Lifecycle owner, started first.** At the first line of every cell, before any runtime, handle, wrapper, job or launch
exists, the cell does these steps in order:

1. Create the shared `Lifecycle` record (state, command, counters, result; it holds no resource) and register it with
   the existing supervisor: an idempotent release hook (open the gate in abort mode and set `abandon`), a thread actor
   with a still-empty thread slot (the pattern of `Prefill`) and a result reader.
2. Spawn the **plain OS thread** that owns the runtime for its whole life. It runs outside any runtime context. A
   spawn error is recorded at once as `StartupFailed`; at that point nothing exists that needs release.
3. On that thread: build the runtime (R3) and keep it there; a build error or a panic (caught) is `StartupFailed`,
   recorded as the first failure. Publish only a restricted `RouteHandle` (a wrapper of the runtime handle that
   offers the one synchronous enter of R4 and the ledger submissions of R3) and the worker-identity slot, through a
   mutex and condition variable. The runtime itself never leaves the thread, so there is no handoff gap and no
   moment at which a runtime has no owner. The async body waits for publication by polling in 2 ms ticks for at most
   2 s; it never blocks the executor and never joins.
4. Serve until a `Teardown` command, `abandon` (set by the owner's `Drop` or by the supervisor's release), or the
   thread's own absolute 60 s cap, whichever is first, then run the teardown below on the same thread. A dropped
   channel, owner or command is therefore a normal teardown trigger, never an orphan.

**Teardown, on the lifecycle thread.** Preconditions, each bounded: the peer and the prefill actors observed finished
(or 500 ms passed, recorded as unobserved). Then `shutdown_timeout` with 2 s; then, for each retained worker handle,
the exit wait of R6 with 1 s; then the handle accounting (`opened` equals `closed`). Dropping the runtime in async code,
`shutdown_background` and a returned timeout are never evidence of exit. The thread stores its `LifecycleRecord`
(startup result, whether shutdown returned, workers, workers `Signaled`, starts, stops, control jobs expired, the
latch, `opened`, `closed`, peer and prefill observed) and sets a completion flag as its last act. The queued-job
rule of R2 governs: shutdown may begin while the worker still holds a queued job, and cleanup assumes that job can run.
Every control that holds the worker therefore closes or drains the target's peer endpoint **before** it releases the
occupying job, and never waits on a queued job ending by discard.

**Result transfer.** After its bounded reclaim of the thread the supervisor reads the record and adds one closed
counter, `pool_unclean`, to its ledger; `clean()` includes it. This is the one test-only extension of the supervisor: a new field
`pool_unclean` of the existing test `Ledger` and a read-once `LifecycleRecord` reader registered like a thread actor, in
`run.rs` only. Each of these counts: a startup failure, a worker not
`Signaled`, `starts` different from `stops`, a set latch, `opened` different from `closed`, an expired control job, an
unobserved peer or prefill, a missing record, a lost or panicked thread. A normal return with an adverse record is
therefore not clean. The extension adds and changes nothing else: the existing fields, defaults (zero), bounds, release
order, reclaim and first-failure order are unchanged, the existing supervisor controls keep passing as written, no join is
unbounded, and the body's own panic payload is still propagated first, with teardown faults logged and not replacing it.

Fixture teardown is not product shutdown: the product's own shutdown inside the cell stays bound by its existing
2 s and 1 s limits and runs first; the owner's bounds apply afterwards and only to fixture actors.

| Failure path | Required result |
| --- | --- |
| Thread creation fails | `StartupFailed`; nothing else exists; cell fails; `pool_unclean` counts it |
| Thread panics or runtime build fails before publication | `StartupFailed` from the thread's own record; no handle; the thread ends and is reclaimed |
| Owner dropped, or its channel lost, before or after publication | `abandon` seen on the thread; it tears down by itself; record read as usual |
| Duplicate or handle check fails in the callback | `HandleProtocol`; abort; exit cannot be confirmed, so `TeardownUnclean` with the first failure kept |
| Native wait `Failed` or `Unexpected` in sampling or at exit | `HandleProtocol` latched with its precedence; unclean; no fallback |
| Arming facts false or target not the line | BLOCKED, gate never closed, normal teardown |
| Route returns pending or error | `RouteNotEntered`; abort; peer closed; teardown |
| Sample error or no positive in 2 s | BLOCKED; abort release; peer closed before observation; teardown |
| Vector changes mid-sample | Sample discarded; repeated within the same 2 s |
| Hold cap (2.5 s) reached before release | `DeadlineBeforeRelease`; abort; peer closed |
| Panic of the body inside the window | Supervisor releases (abort, peer, prefill); teardown runs; panic payload is the cell failure |
| Prefill thread stalled | The prefill's own release only drops a duplicate that has not started; once its thread owns the writer only the closure of the opposing reader releases a blocked write, after which that thread ends and drops its own writer. Required: the peer thread observed finished and the prefill observed `closed` and finished; otherwise the actor is unobserved and the cell is `TeardownUnclean` |
| Peer thread died | Reader end gone; blocked write fails; recorded; teardown |
| Worker busy at the 2 s bound | Natively unconfirmed, `TeardownUnclean`; the bound control uses 100 ms bounds and a gate job that ends by itself within 1 s, then asserts the natural exit |
| Busy worker with a queued target when shutdown begins | The peer is closed first; the occupying job is released after shutdown began; the queued target is expected to run and fail, with the adapter's failure observed; ledger: occupying job finished by release, `starts` 1, `stops` 1, native exit `Signaled`; no claim that the target was discarded |
| Occupying control job ends by its own cap or early | `ControlExpired`; unclean; the control's verdict is void |
| Second worker or replacement | Both handles waited on and closed; verdict `WorkerReplaced` |

**Absolute budget (seconds from the named event; all are fixture bounds, no production limit is raised).** The current
fixtures were read for these numbers: `PIPE_WAIT` 10 s and `SETTLE_WAIT` 5 s (`run.rs`), the permitted call's scope
30 s from its creation (`run.rs` near line 12663), and in `guard.rs` the writer's work horizon (the operation owner's
deadline, here the same 30 s) for the write phase and `WRITE_DEADLINE` 5 s for the flush of a fully handed-off line,
counted from the full handoff.

| Item | Bound |
| --- | --- |
| Every existing wait (`PIPE_WAIT`) and settlement (`SETTLE_WAIT`) | 10 s and 5 s, unchanged |
| Idle baseline | 3 samples, 2 ms apart |
| Remaining scope of the call when the window opens | at least 15 s (2.5 s hold plus one `PIPE_WAIT` plus 2.5 s margin of the 30 s scope), recorded; a miss aborts as `DeadlineBeforeRelease` |
| First positive sample, from window open | 2 s |
| Separation of first and last positive | at least 250 ms (`STALL`) |
| Gate hold cap, from window open | 2.5 s. The flush window of the writer is 5 s from the full handoff, so at least 2.5 s of it remain for the drain and the flush after a release, and no product timer decides an outcome |
| Unloaded control window | 250 ms |
| Occupying control jobs | released by plan within 1.5 s of their start; `Gate` cap 3 s; a `Foreign` job is released by its closing of its pipe |
| Lifecycle teardown: peer wait, runtime shutdown, native exit wait per worker | 0.5 s, 2 s, 1 s: at most 3.5 s with one worker and 4.5 s with two, inside `SETTLE_WAIT` |
| Lifecycle serving cap | 60 s absolute, then self-teardown |
| One selector under `tether` | 180 s timeout, unchanged pattern |

Arithmetic: window plus terminal waits is at most 2.5 s plus 10 s, which fits the 15 s of remaining scope; teardown
fits the 5 s settlement by at least 0.5 s; the hold leaves at least 2.5 s of the 5 s flush window. No bound is above a
preserved one and no contradiction is deferred. A cell that cannot meet a bound stops and returns here; no bound is raised.

### R11. Limitations the record must carry

- L1. The arrangement changes where the one write job runs. It supports statements about this instrumented test
  configuration only, not unrestricted production scheduling.
- L2. The flag is a sampled value for one thread. A false value proves nothing; a true value does not identify a
  pipe, operation or cause. Pipe-quota saturation is not observed, and an exact-quota claim stays BLOCKED.
- L3. Whether the flag is set for a thread blocked in a synchronous pipe write on this PC is unknown. Only the
  capability control can show it. If it does not, every pressure row stays BLOCKED and no alternative is adopted here.
- L4. The routing and shutdown facts are those of the pinned source. A change of lock, toolchain or the sharded queue
  variable invalidates the cells.
- L5. The ledger covers every job the Pool is given. A submission through some path the design does not know cannot be
  excluded by the sample alone; it is excluded by construction (only the restricted handle leaves the lifecycle thread, the enter spans one
  poll) and by the replacement and start-count checks.
- L6. Offline and no-transmission conditions are a development evidence condition, separate from this design and still
  unresolved for execution; they are not a product policy.
- L7. The design is complete only as a procedure. Calibration (capability and contrast) and every run are unproved.

### R12. Explicit blockers and contradictions

- B-1 (documentary, owner decision Q1). The approved M3 plan excludes an unsafe test API for M3's own Build, and the
  workspace note limits unsafe code to named places. This change is a **supplemental contract**: once approved with
  Q1 it is the explicit, scoped exception for exactly the probe of R6, recorded in its own approval record. The
  approved M3 documents and their approval record are not edited and need no rewrite for the probe to be used. A
  short note in the workspace contract is a documentation step of the Build commit. Until Q1 is approved,
  implementation is blocked. Nothing here asserts that the unsafe surface is approved.
- B-2 (execution). The offline interval and its independent confirmation are a development evidence condition of the
  M3 ledger, unresolved, and this fixture is a supplementary experiment. Neither is a product requirement: the product
  is a local stdio Gateway with no offline, login or remote-session policy, and no product code for them is added. No
  cell of this change may run before the condition is met; if it cannot be met without disrupting other work, the
  dependent execution stays held.
- B-3 (calibration). Whether the flag is observable for a synchronous pipe write is unknown (L3). A failed
  capability control blocks all pressure rows and ends this design without a fallback.
- B-4 (held selectors and suites). The two preloaded v2 selectors stay held, so every invocation that actually includes
  them, the full Gateway test command and PO-AC-6, stays held with them. The root workspace excludes the Gateway
  crate, so its commands do not include them: they stay required and unchanged, are subject only to the build and
  offline environment condition of B-2, and are not blocked by a Gateway test. Formatting and lint checks do not run
  test bodies. Releasing that hold needs a
  separate, scoped, ordering-only review of the two old selectors and a separate execution authority; this
  approval gives no guarantee of either, and a held test is never removed, ignored or filtered to make a suite pass.
- No contradiction exists between the bounds of R10 and the preserved R6 deadlines and test caps; R10 shows the
  arithmetic against the current fixtures. A contradiction found later is a design blocker, not a reason to change a bound.

## Acceptance criteria and assertions

Each test below is a future selector of the [plan](plan.md). A row is NOT_RUN until run; none is a pass.

| Criterion | Test | Input | Expected | Must not |
| --- | --- | --- | --- | --- |
| PO-AC-1 | `controls_b4_pressure_probe_capability` | Own pipes, one Pool, fixed 4096 plus 256 bytes | Positive while held and negative otherwise, clean end | Enlarge the load, retry, count a flag alone |
| PO-AC-2 | `controls_b4_pressure_probe_rejects_unstarted`, `…_rejects_foreign_io`, `…_rejects_replaced_worker` | Queued target behind a held `Gate`, a foreign read, a replaced worker | The named `REJECTED` verdict by the precedence of R7, from the accepted count, `due` and true occupancy, not from an inserted Pending; queued target completes or fails after the peer action | Accept a queued job, an unrelated read, a stale or replaced identity; count an inserted Pending as real; rely on queued-job discard |
| PO-AC-2 | `controls_b4_pressure_probe_fails_closed` | Seam injections of R8, including each wait outcome in sampling and at exit | Named refusals in the order of R7, latch kept, no `ESTABLISHED` | Let a simulation produce a positive; clear a latch by a later success |
| PO-AC-3 | `controls_b4_pressure_v2_observed_delayed_read`, `controls_b4_pressure_v2_observed_reader_closed` | Both peer revisions, prefill, unchanged call | `ESTABLISHED` before release or close, then the R9 terminal facts | Release or close before the last positive; use an inserted pending as evidence |
| PO-AC-4 | `controls_b4_pressure_v2_unloaded_gated` | Both revisions, no prefill | Write and flush complete while gated, then call, reply and EOF | Require a reply while gated; show a positive |
| PO-AC-5 | `controls_b4_pressure_probe_teardown_paths` | The R10 table: creation, build, publication, drop, callback, wait, prefill, peer, busy-worker and expiry paths | Each result of the table; lifecycle thread started and registered before the runtime; native exit confirmed; handles balanced; `pool_unclean` reflects an adverse record; first failure preserved | Treat a timeout or background shutdown as exit; join without a bound; drop a runtime in async code |
| PO-AC-6 | the M3 regression commands and input comparisons, with the full Gateway test command **held** under B-4 until a separate ordering-only review and authority clear every included fixture | Both workspaces, locks, the 36 M3 inputs of `artifacts/m3-authorization/verification.md` §§62 through 65 compared by exact name and hash, never by count alone, plus the new ones | Unchanged inputs and production code, both held selectors untouched and unfiltered, public text free of local facts | Infer PASS for an unrun cell; remove, ignore or filter a held test |

## Contracts changed

Nothing is changed now. This change is a supplemental contract with its own approval record; the approved M3
documents stay byte-identical and need no rewrite to use it. After approval and the workflow gates of the plan, Build
would: add a short section after [conformance §8.3](../../specs/conformance.md) with the selectors, run order and claim
wording of R1; add a note to the [workspace](../../specs/workspace.md) unsafe discussion naming the one `cfg(test)`
probe as an exception granted by this supplement (owner decision Q1), stating that Tokio and `windows` features are
unchanged; and keep any README mention aligned. These are future targets only.

## Preservation

Retain every M3 rule, gate and limit, the approved M3 documents and approval record byte-identical, the R6 ordering and deadlines of the [M3 spec](../m3-authorization/spec.md),
the production writer and adapter, both preloaded v2 selectors and the v1 pressure controls with their labels, the
Native exceptions and the sustained-use hold. No result of this change may be read as N-10 acceptance, M4 readiness
or approval of a real connection.

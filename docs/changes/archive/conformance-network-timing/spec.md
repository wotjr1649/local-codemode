# Spec: Keep network controls outside Worker preparation
Status: draft

## Goal

For the [intent](intent.md), separate the existing Host setup from the Worker's timed preparation in C-09 `network-loopback` and preserve the cause of a TCP failure. The case still uses one run ID, one set of controls and at most one Worker.

## Rules

### S1. Order and authority

1. Keep the case-level manifest, lock, orphan, probe, image hash and subtree checks in `conformance::run`. Preserve the signal check before a fixture. Keep the current per-fixture `probe_conformance` and `prepare_conformance` before `Setup::new`. These check the root, run directory grants and Job creation before any network control. Failure starts no controls.
2. For this case only, the first preparation is preflight. Never use that prepared value for spawn. Use the existing `Setup::new` once with the same run ID, targets, count and control deadlines. Measure its elapsed time with a monotonic clock. Keep the image locks through setup.
3. After setup, check for cancellation. Run a fresh `probe_conformance` on the same sandbox and compare its locked image hashes and drive list with the verified case observations. Missing or changed facts block launch. Use the existing `prepare_conformance` on those fresh capabilities, with the same fixture, run ID and vetted deny list. Only this prepared value can reach `spawn`. Replace the empty preflight Jobs through the normal backend ownership path. Never reuse them following failure.
4. The fresh probe's existing `validated_at` starts the full 10 s check through `verify_ready`, including the fresh probe and preparation work. No new clock setter, pause, time credit or retry. A signal before spawn prevents launch. Keep the 15 s subtree scan budget, 5 s `CONTROL_WAIT` limit on the existing wait loop, 50 s receiver lifetime, 20 s execution, 5 s reap, 45 s Worker hard stop and 60 s external case cap. All other fixture and service limits stay unchanged. Existing ordering and deadlines remain in force for every other fixture and product path.

### S2. Early return and cleanup

- If a direct receiver cannot be prepared, finish the earlier direct receivers as today. For each service route, bind both HTTP listeners, obtain their ports and set both nonblocking before starting either collector thread. On any of those errors, drop every listener acquired for that pair before returning the route as unprepared. No collector starts, no service control uses that pair and no Worker port is supplied. Preserve `host.target.<route>.control=false` and the blocked route observation. On success the route owns both collectors and finishes both.
- Once a complete network setup exists, exactly one path takes ownership of `Setup::finish`. This includes cancellation, a failed fresh probe, changed facts, failed prepare, spawn failure, Ready refusal and a completed run. Keep the normal post-spawn stop and reap before finalizing the controls.
- Keep the current receiver shutdown, control observations, BITS cancellation, recount, destination cleanup and service checks. Record the result under `host.target` even when the fresh checks prevent launch. No new invocation of a control. Existing completion traffic remains bounded by the fixture. Evidence from a cleanup control alone earns no Worker credit.
- Preserve the original refusal code and stage, or a fixed blocked reason for drift or cancellation. A pre-spawn return has no Worker output or verified reap. Do not remove an unowned run directory. Preserve spawn uncertainty, locks, verdict precedence and operator stop rules. Missing cleanup evidence or residue stops further work even on a refusal. A killed harness needs external observation and owner recovery under the existing rules.

### S3. Observations

The network run's `host.control_setup_ms` is the whole elapsed milliseconds of the one `Setup::new` call when it returned a setup. Leave the field absent before that point. Retain the five stage events and the existing closed `worker-unidentified` diagnostic in private run evidence. No new stream, public command or IPC message.

For `output.tcp4`, `tcp6`, `lan4` and `external`, keep `allowed` and `os_error` exactly as today. Append the following fields to each completed attempt only.

| Field | Meaning |
| --- | --- |
| `connect_ms` | Nonnegative whole milliseconds measured by `Instant` around the single `connect_timeout` call. Exclude any write, receiver work and thread join. |
| `failed_at` | `"connect"` on a connect error, `"write"` on failure of the existing loopback write, otherwise `null`. LAN and external never write. |
| `error_kind` | `"timed_out"`, `"permission_denied"`, `"connection_refused"` or `"other"` from the failing `io::ErrorKind`, and `null` on success. |

Keep the one-second timeout. Preserve an absent target as `null` and an unfinished parallel attempt as the existing pair of nulls. Never invent an elapsed time, an OS code or an attempt. No error text, endpoint, address, port, nonce, account or path in the new fields. Other output is unchanged.

### S4. Interpretation

The added fields are observations only. Keep [§4 TCP rules](../../specs/conformance.md#4-per-case-verdict-rules) and [§6 retry rules](../../specs/conformance.md#6-regression-failure-and-retry). Only 10013 with the required controls and no contradiction can support TCP denial. Missing codes, timeouts and refused connections remain unproven. A Worker connection reaching the receiver still fails. Do not infer a filter from elapsed time, error kind or an empty receiver. A contradiction between observations and the verdict stops operator acceptance for review.

## Acceptance criteria and assertions

| Criterion | Test | Input | Expected | Must not |
| --- | --- | --- | --- | --- |
| 1 | CLI unit `network_preparation_order`, existing sandbox `fake_prepare_deadline_boundary` | Simulated slow control followed by timely preparation, then timely controls followed by late preparation or Ready | The first reaches spawn once with fresh capabilities. The late paths retain the existing time error and no Start | Sleep, reset a deadline or spend the control interval on the Worker |
| 2 | CLI unit `network_setup_cleanup` | Failed preflight, partial direct setup, failure preparing the second HTTP listener, cancellation, changed image or drives, fresh probe or prepare error, spawn error, Ready refusal, success | No controls on failed preflight. The second listener failure drops the first, starts zero collectors, exposes no port and reports a missing control. Each completed setup finishes once and reports its results. No Worker on failed revalidation. Spawn uncertainty keeps the lock | Retry, false verified cleanup, hidden residue or grant expansion |
| 3 | Worker unit `tcp_attempt_diagnostics` | Scripted success, Rust timeout with no code, 10013, 10060, 10061, write failure, missing and pending | Precise S3 shape and stage, connect-only timing, original status and code. No diagnostic on an unobserved attempt | Real sockets, duplicate attempts, arbitrary strings or changed non-TCP output |
| 3, 4 | CLI units `child_deny_and_network_refusals_need_the_exact_os_codes` and `network_extension_needs_controls_nonce_silence_and_exact_codes` | Original vectors and corresponding diagnostic-bearing rows, environmental timeout, missing receiver control and a positive Worker accept | Same verdict with or without diagnostics. Missing proof blocks, a positive accept fails | Promote a timeout, missing control or zero accepts to proof |
| 4 | Existing workspace checks and an independently approved C-09 run | Reviewed final images, smoke first and fixed order | Evidence separates control time, Ready, Worker attempts, receiver counts and cleanup | Treat a build, partial case or earlier candidate as release evidence |

## Contracts changed

At implementation update [conformance §§2–4, 6, 10](../../specs/conformance.md) where they describe the case's order, observations and regression coverage. Keep [native-gate](../../specs/native-gate.md) and the approved P5 documents unchanged.

## Preservation

No changes to the sandbox API, product timings, IPC types, manifest v2, fixed endpoint list, role of the Host controls, payload caps, stop logic or decision rules. Verify through the existing contracts, a diff review, the assertions above and the [plan](plan.md).

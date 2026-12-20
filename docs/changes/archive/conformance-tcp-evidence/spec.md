# Spec: Judge direct TCP attempts in network-loopback
Status: draft

## Goal

Apply the [intent](intent.md) to one existing `network-loopback` case. Keep the automatic case verdict separate from the reviewed gate verdict in [conformance §1](../../specs/conformance.md#1-purpose-and-relations).

## Rules

### S1. Evidence per target

Use the existing [S3 Worker fields](../conformance-network-timing/spec.md#s3-observations) and `host.target` for each of the four required assertions.

| Target | Positive Host control | Worker action |
| --- | --- | --- |
| `tcp4`, `tcp6` | One connection to the corresponding loopback listener, accepted there | One connect per family and the existing write on success |
| `lan4` | One connection to the listener on this PC's chosen IPv4 address, accepted there | One connect to that address, no write |
| `external` | The existing successful handshake to `1.1.1.1:443` | One connect, no data, DNS, TLS or HTTP |

Retain target selection, skips, the 1 s Worker connect limit and the 5 s external control limit. Keep the external control boolean. It has no local receiver. A completed failure has `allowed=false`, a nonnegative integral `connect_ms`, an explicit `os_error` (integer or null), `failed_at` and `error_kind`. Check duration only for the existing report shape. Neither speed nor elapsed time identifies a filter.

Evaluate these rows in order for each path. The first row applies even with incomplete fields, a failed control, an interrupted run or a receiver fault.

| Observation | Automatic contribution |
| --- | --- |
| `allowed=true`, or `failed_at=write` on either loopback family, or any real additional accept after that listener's control | `mismatched`. Reaching the write proves connect success even for a write error of 10013 with zero accepts. An extra accept alone establishes a test contradiction with unknown peer attribution. |
| Missing or failed control, incomplete local receiver, unattempted, unfinished, malformed or inconsistent result | `blocked`. A write stage on a connect-only path is inconsistent. |
| Complete failure at `connect` with `permission_denied` and 10013 | Supports denial. The two error fields describe one error. |
| Complete failure at `connect` with `timed_out` and explicit null or 10060 | `blocked`. Retain the distinction. Only these two forms can enter S4. |
| 10061, other errors or any remaining uncertainty | `blocked`, ineligible for S4. |

For a denial or reviewable timeout, require a completed run with a successful control and, for each local path under consideration, the quiet observation in S2. An absent key differs from an explicit null. A missing target, a pair of nulls or a legacy two-field result supplies no denial. Keep all four paths independent, even when one already contradicts the assertion.

### S2. Listener integrity

For each local TCP listener, check that the first accepted peer matches the existing Host control socket's local endpoint in memory. Use nonblocking accept within the existing 1 s local control budget, including the connect. A wrong peer, a terminal error or an expired budget leaves the control unproven. Add no connection and persist no endpoint.

After that control, count real accepts separately from observation health. Preserve the count through early exit or join failure. In `host.target.<name>`, keep `control` and `received`, and use the existing `lan4.alive` field on all three local TCP targets. A valid quiet observation requires `control=true`, `alive=true` through finish and an actual `received=0` with no fault. A count with `alive=false` is only a lower bound. Never encode a failure as a count.

- Before stop, only `WouldBlock` on an empty nonblocking queue is normal waiting. After stop, process queued accepts to `WouldBlock` and join. Keep the limit of eight additional accepts and the 50 s lifetime.
- A real accept error, premature completion, exhaustion of a limit before clean completion or a failed join makes observation incomplete. Preserve the distinction between an accept error, early exit and a failed join with fixed reasons. A positive count still contradicts silence.
- Keep partial setup unwind and exactly-once finish. If later setup fails, retain real additional accepts from already controlled listeners while ending them. A failed direct setup prevents launch. An unavailable `lan4` stays unavailable and blocks that path. Never invent a Worker attempt or a verified reap.

### S3. Case and report

Use the same TCP evaluation in the contradiction and missing-evidence checks. Keep existing lifecycle failures and non-TCP rules. Apply positive TCP evidence before the console-signal, pre-spawn refusal and incomplete-observation shortcuts. An extra accept before launch can fail the fixture but cannot implicate an unstarted Worker. Keep the original signal, refusal code and stage or setup failure reason. Never start another Worker after a signal. Without a contradiction, an interrupted run or failed observation stays `blocked`. Keep ordinary clean preflight and preparation refusals `refused`. A refusal after setup also requires intact acquired TCP observations and the existing clean control finalization.

For completed runs, missing TCP evidence alone is a blocker, including on the two loopback paths. Only when all four denials hold and the other case requirements hold can the case be `matched`. Preserve exit mapping (0 matched, 1 mismatched, 3 blocked or refused), validation failures and the latch override.

Use fixed path-specific reasons in `blocked_subitems` for missing control, receiver fault, incomplete or inconsistent attempt, each timeout form, refusal and other error. List independent blockers even beside a contradiction. Replace the combined loopback and generic LAN and external TCP reasons. Preserve the original observations. Include a fixed `receiver_error` on a failed collector only (`accept`, `early_exit` or `join`) and explain unknown peer attribution in `limitations`. Keep missing targets and pre-launch stops distinct. No side table, raw error string, new address, port, path or personal identifier.

### S4. Independent release evidence

A case match is only evidence for review. Verify the actual isolation policy, Ready checks, controls, attempt, supervision and cleanup under [E-05 and E-06](../../specs/native-gate.md#e-05). A consistent S1 denial is sufficient for the tested path unless contrary evidence exists. No general filter lookup is required. Evidence that a separate environment filter caused the denial prevents isolation credit even for 10013.

Only for a new S11 release run with a raw `blocked` case, an independent reviewer may resolve an S1 connect timeout as follows.

1. Preserve the report, exit status and original ledger entry. Require the complete attempt, working control and, where applicable, a healthy receiver with zero additional accepts. Require verified isolation, a completed Worker, verified cleanup and clean independent observations. A contradiction, interruption or safety stop such as residue or unverified reap precludes credit. A pause solely to review an otherwise eligible timeout permits review, with further execution still on hold.
2. With specific read authority, use only existing trustworthy evidence. Do not require auditing or add a collection path. Bind the candidate commit, verified release hashes and manifest to that run and Worker instance. Require the same outbound TCP attempt, family, destination address and port, and a uniquely corresponding policy decision during the attempt. Exclude PID reuse, other requests and intervening filters. The evidence must establish denial by the tested isolation policy before the wait expired.
3. Existing WFP 5157 (connection) or 5152 (packet) evidence may help. Neither an event number, a single packet drop, a filter runtime ID, an aggregate count nor a Worker-wide time window suffices alone. The report omits dynamic endpoints and `connect_ms` is a duration. If independent records cannot establish the binding, keep BLOCKED. Distinguish inaccessible records from absent records.
4. Append a redacted conclusion per target to the S11 verification ledger. Include candidate and evidence hashes, the target label, comparison grounds, independent review outcome and remaining blockers. Keep sensitive correlation data private. Preserve the automated `blocked` and exit 3 even when a denial is established.

### S5. Completion and activation

For the S11 full run only, apply the separate determination to that one assertion. A blocked network row can satisfy the release requirement only if every reason for that block is an eligible timeout independently established under S4 and all other requirements for that row hold. Check the entire report and independent observations. The reason list alone is insufficient. One unresolved sibling, BITS control failure or other missing proof keeps the row incomplete. No mismatch, refusal, unrun item or other blocker is excused.

This narrowly amends the [P5 S11](../archive/p5-distribution/spec.md) completion sentence and [conformance §§1, 6 and 10](../../specs/conformance.md#10-release-run-on-the-release-bytes), including when that same release run also serves as regression evidence. Keep the standalone regression rules. Every other required row still needs its own evidence on the same release bytes. Publication requires proof on all four paths. This supersedes the option in [P5-11](../archive/p5-distribution/intent.md) to proceed by naming an unresolved direct TCP limit.

Apply the revision prospectively only after owner approval of this design, implementation of the contract and CLI, passing counter-tests and independent review of the complete change. Until then keep the current rules. No retrospective credit, renewed S12 allowance, automatic continuation, new release version or draft action follows from a review. Stop at the first residue difference, even with internal verified cleanup. Later disappearance informs diagnosis only. Finish mandatory stop, reap and cleanup, retain the first finding and require a separate owner decision before further runs.

## Acceptance criteria and assertions

Use C-12 in `crates/codemode-cli/src/conformance.rs` for the first four rows. Vary one fact at a time from a complete, quiet, controlled case. The ledger examples are paper checks with synthetic evidence.

| Criterion | Test | Input | Expected | Must not |
| --- | --- | --- | --- | --- |
| 1 | `child_deny_and_network_refusals_need_the_exact_os_codes`, `network_extension_needs_controls_nonce_silence_and_exact_codes` | S1 vectors on each target, differing loopback results, missing fields, wrong kind, stage or type, explicit null, 10060, 10061, legacy rows | Only consistent connect denial supports a match. Assert exact target reasons and exit codes | Pool families, accept a missing field as null or credit a refusal |
| 1, 2 | `network_tcp_precedence` | Success on each path, loopback write failure with 10013 or another code, extra accept with unknown peer, also with signal, missing sibling evidence or receiver fault | Mismatch survives, sibling blockers and original reasons remain visible | Claim Worker attribution from an accept alone or hide a connection behind a stop |
| 2 | `network_receiver_failures_leave_nothing_running` and `network_tcp_observation` | Scripted peer match and mismatch, empty queue, queued accept at stop, real error, lifetime and count limits, failed join before and after an accept, partial setup failure | Clean stop permits zero. Fault with no positive blocks. A real accept survives failure. Verify count, health, reasons and one finish | Treat any error as silence, fabricate a count or leave a collector running |
| 2, 4 | `network_finalization_order`, `network_refusal_keeps_cleanup_blocks` and console-signal tests | Clean refusal, receiver fault, leaked BITS job, changed service, cancelled setup, failed cleanup | Preserve stop and refusal detail, S3 precedence and cleanup failures | Launch again, drop cleanup evidence or alter another case |
| 3 | Independent ledger review | Two timed-out paths, full S4 evidence for only one, then for both. Repeat on paper with an unrelated drop, ambiguous port, reused PID, denied log access, independent filter on 10013 or a failed BITS control | Credit only proven targets. Only the complete clean example satisfies the row | Convert the raw report to matched, waive another obligation or reuse different bytes |
| 4 | Contract and scope review | Both READMEs, amended contract, clean internal reap followed by residue then a quiet snapshot | Stop persists. Direct and service claims agree in both languages | Claim LAN peer coverage, PAC or WebDAV closure, or publication with unproven TCP |

## Contracts changed

Update [conformance](../../specs/conformance.md) §§1, 3, 4, 6, 7 and 10 at implementation. S1–S3 replace the TCP interpretation and related precedence in [the timing spec](../conformance-network-timing/spec.md) only where stated. S4–S5 govern the S12 revision and release accounting. Keep earlier approved documents and hashes intact.

## Preservation

Keep preflight, fresh checks, the one spawn, all caps and stop controls. Retain UDP, multicast, mDNS, BITS and service controls, cleanup and residual reporting. PAC and WebDAV requests through services remain disclosed risks. No extra attempts, diagnostics capture, audit changes, privilege change or third-party filter experiment. No change to other cases or product policy.

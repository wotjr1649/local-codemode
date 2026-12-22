# Relay version 3 vectors

The contract of both sides for relay version 3 (long-parallel-runs spec S7). `codemode-protocol` holds the rules in
`relay.rs` and `tests/relay3.rs` runs every vector through them. They stand here, not under the Gateway's
`tests/vectors/`, because `relay.rs` and `generations.rs` there refuse any added file or folder; version 2 stays in
use until G3. Core C4 and Gateway G3 read these files and check the hashes below. Not approved by the owner yet.

## Frames

One core serves one Worker. Every object is closed. An unknown field is a violation, except in a Gateway's `run`
(that run gets a `rejected` result) and `open` (answered with `ended`).

| Frame | Writer | Fields after `type` |
| --- | --- | --- |
| `hello` | core, first | `relay_version` 3, `ipc_version` |
| `open` | Gateway, once | `relay_version` 3, `announced` (at most 4,098 pairs) |
| `ready` | core, once | |
| `run` | Gateway | `run`, `code` (64 KiB), `input` (optional; with code 1 MiB), `timeout_seconds` 1 to 3600 |
| `started` | core | `run` |
| `tool_call` | core | `run`, `call_id`, `server_id`, `tool_id`, `arguments` (object) |
| `tool_result` | Gateway | `run`, `call_id`, `outcome` |
| `cancel` | Gateway | `run`, `reason`: `user`, `deadline`, `shutdown`, `violation` |
| `result` | core | `run`, `execution`: `run_id`, `status`, `output`, `error`, `cleanup` `deferred`, `calls` |
| `closing` | core, once | `reason`: `engine`, `unresponsive`, `age`, `cpu`, `idle`, `failed` |
| `stop` | Gateway, once | `reason`: `shutdown`, `violation` |
| `ended` | core, last | `cleanup`: `verified`, `failed`, `unknown`; `error`: ErrorBody or null |

Bounds: a frame is at most 1 MiB + 64 KiB, `open` and `run` 1 MiB + 576 KiB. The frames of one run are at most 3 MiB
in each direction, headers included; before its `result` a core leaves room for one full frame. `hello`, `open`,
`ready`, `closing`, `stop` and `ended` count nowhere. Calls: 8 open and 128 in all per run, `call_id` from 0 in order.
Runs: at most 8 without a `result` on one core, not counting those it gives back.

## Readings of S7

Where S7 does not say, the safest reading was taken:

1. `ended.error` is required when the core never wrote `ready` and null otherwise: it is how a failed start or a
   refused `open` reaches the queued runs.
2. A ready core writes `closing` before `ended` (not needed after `stop`), so that a `run` crossing its end is given
   back. Without `stop` every started run has its `result` first; after `stop` runs may stay open.
3. `run` numbers are 0, 1, 2 with no gap. A `run` with a good number and bad content gets a `rejected` result, also
   for `timeout_seconds` out of bounds; a bad or wrong number is a violation. A `run` before `ready` is a violation.
4. After `closing` no frame speaks of a run without `started`; the Gateway gives it to another core. So a core
   writes the `result` of a refused or cancelled run that never started before `closing` only. A core that answers a
   run before its `Closed` (the script did not react) writes `closing` first, so that the Gateway sends no run to a
   Worker without a place for it.
5. A `cancel` or `tool_result` that crosses a `result` is dropped. A second `cancel` of a run, a reply for a call that
   is not open and any Gateway frame after `stop` are violations.
6. A violating core: the Gateway writes `stop` `violation`, drains, and every run of that core without a result fails
   with `VerificationFailed`. A bad core frame before `ready` terminates the core.
7. A violating Gateway: the core writes `closing` `failed`, a `failed` result with `VerificationFailed` for each
   started run without one (the others are given back), and `ended`.
8. A violation is only what its writer did wrong. A limit that tool output or the core causes ends its own run: the
   core records it, sends the Worker `Cancel` and goes on. The Gateway never writes past a run's 3 MiB: a
   `tool_result` that would not fit ends that run only, with room kept for its `cancel`.
9. A `result` over 1 MiB + 64 KiB is written with the `message` of every `calls[].error` empty; `code`, `stage` and
   `state` stay (the script already got each message). `relay::result_frame` does it, and a core writes every
   `result` through it.
10. `calls` of a `result` lists every `tool_call` written for the run. A call still open is `cancel_requested` after
    a `cancel` and `outcome_unknown` otherwise (S2).

## Form

One file is one object: `name`, `purpose`, `phase` (`pre-run` or `active`), `allow`, `host`, `frames`, `expected`;
`limits.json` holds only the two numbers. `host[i]` is the `run_code` call that becomes relay run `i`.

Each frame has `from` and one body: `json` (written compact, `{"$repeat": [s, n]}` as in version 2), `raw` or
`declared`. A core frame has `gateway`, the Gateway's verdict: `accept`, `fault` (before `ready`) or `violation`. A
Gateway frame has `core`: `accept`, `ignored` (crossed: no action), `rejected:<Code>` or `violation`. As in version 2,
`gateway_side` says the core side is forged: `replaced` (the Gateway writes `written`) or `none` (it never writes
it). `expected.runs[i]` is the Host result of `host[i]`: `host_error` and `run`, or `requeued` for a run this core
gives back. `expected.terminated` says whether the Gateway terminated the core.

## Passing a vector

Running these files through `Order` again checks only the order rules and passes a wrong core or Gateway.

- **C4** drives the core's relay with a fake Worker that makes the calls and results of the vector. The test feeds the
  Gateway frames in order, checks the core's verdict on each (`accept`, `ignored`, `rejected`, `violation`) and compares
  every core frame the relay writes with the vector's bytes.
- **G3** plays the core frames to the Gateway with its own reader, issues the `run_code` calls of `host`, and checks its
  verdicts, the frames it writes and `expected`.
- `active-timeout-bounds` checks the core's bounds only. G3 also has a unit test: `run_code` with `timeout_seconds`
  0 or 3601 is `InvalidRequest` and nothing is sent to a core (S6).

## Vectors

| Vector | Must pass | Proves |
| --- | --- | --- |
| pre-run-hello-good | C4, G3 | hello, open, ready, then one run to its result; an idle core says closing and ended. |
| pre-run-hello-other-version | G3 | A hello with relay_version 2: the Gateway terminates the core and writes nothing. |
| pre-run-open-refused | C4, G3 | An open with a repeated announced pair (forged for the core): the core answers with ended and the error, never ready. The Gateway answers the queued run with that error. |
| pre-run-start-failed | C4, G3 | The Worker does not become ready: ended carries the error, and the queued run gets it. |
| active-two-runs-crossed | C4, G3 | Two runs on one core: calls, results and ends cross, each frame stays with its run. |
| active-closing-unstarted-run | C4, G3 | closing with a run that has no started: it never ran and goes back to the head of the queue; the started run finishes. |
| active-started-before-closing | C4, G3 | Runs with started before closing go on to their result on this core. |
| active-run-after-closing | C4, G3 | A run that crossed closing: the core takes no action on it, and the Gateway sends it to another core. |
| active-started-after-closing | G3 | A core that starts a run after closing is in violation. |
| active-cancel-one-run | C4, G3 | A Cancel stops one run: a call that crossed it counts, a late tool_result is dropped, the other run goes on. A Cancel that crosses a result is dropped. |
| active-stop-open-runs | C4, G3 | stop ends the core without Cancel frames; it may end with runs open. |
| active-unknown-run-core | G3 | A core tool_call for a run that was never sent is a violation. |
| active-unknown-call-core | G3 | A core tool_call whose call_id skips a number is a violation. |
| active-unknown-run-gateway | C4, G3 | A tool_result for a run that was never sent (forged for the core) ends the core. |
| active-unknown-call-gateway | C4, G3 | A tool_result for a call_id that is not open (forged for the core) ends the core. |
| active-ninth-call | G3 (C4 never writes it) | Eight calls of one run may be open; a ninth is a violation. |
| active-second-result | G3 | A second result for a run is a violation; a completed result the core writes after stop is not believed. |
| active-ninth-run | C4, G3 | A core takes eight runs without a result; a ninth ends it, and the Gateway keeps that call queued. |
| active-timeout-bounds | C4, G3 | timeout_seconds 0 and 3601 (forged for the core) are refused per run with no started; 1 and 3600 are taken. |
| active-unknown-field | G3 | A core frame with an unknown field is a violation. |
| active-oversize | G3 | A core frame header declaring more than 1 MiB + 64 KiB is a violation; the core output cannot be read further. |
| limits | C2/C4 (protocol test), G3 | The two numbers of spec S4. Each side compares its own constant with these. |

## Hashes

SHA-256 of each file's exact bytes.

| File | SHA-256 |
| --- | --- |
| `active-cancel-one-run.json` | `b2d53b6d7a86b5efd3f93dc875704284a4ccbec18171a050f0719321ef4ed827` |
| `active-closing-unstarted-run.json` | `2dd18ad199a9020b42ea0d66d404f7275888240e9fc9e31e97595761fdfe98a8` |
| `active-ninth-call.json` | `d2429bf55a7c6e5ae53d8ce3c42d417b0fcf03608d88fdd7cdf7a1cc28f02718` |
| `active-ninth-run.json` | `5a9bcde925e3c8d438960a204e6b9d3a4be43146bc29b6db9c3ba036a96b209d` |
| `active-oversize.json` | `eaaa614f602d10bba0b9c1d0697885fec03151e74d2537580a075003a34dc8d7` |
| `active-run-after-closing.json` | `b401c8f45db91638c86851c5605b59cde910db259ea04ccc323dacada679b8f5` |
| `active-second-result.json` | `e584728e7d0d70c6fa20f7b89b22270273ff9af53a360c74e3cd03868a2c60d5` |
| `active-started-after-closing.json` | `71c45713817e1790b244b633025135e28724036d1297489c4000a49eb06a02de` |
| `active-started-before-closing.json` | `c62f36c826d96067875005733abbd0e3ac3fbfd6b0f1c0f6a88da6c2840c8020` |
| `active-stop-open-runs.json` | `c3a3d086598c11b0b789695d9e35aba728bdb63d394bf9f8aaac43a83fdebb08` |
| `active-timeout-bounds.json` | `aa9ce353ffbf27b0ba79015ab2cef8befb641df8ea060435442d78b859a8aa94` |
| `active-two-runs-crossed.json` | `a4798468f1ae637a175bdfb41246e348110e5c6631858c12eaa5e294bcaf75e3` |
| `active-unknown-call-core.json` | `6d09dbbf85399fe93d95f25aa87d0eb73914e6dbedbe947c64af23c74408198d` |
| `active-unknown-call-gateway.json` | `2ac72fc743fad3ba4fd729cfba742246cdd5a182d7903bb11257ac7d048b36ad` |
| `active-unknown-field.json` | `e71a6de8ee6acadc128c00da351b53af31f59e0182e419b5bf88b0b24184c9ef` |
| `active-unknown-run-core.json` | `f96e0afd444c3f4364cd13a3b5188182151c8575dca315a8dfcf138865607e3a` |
| `active-unknown-run-gateway.json` | `aaf847975be5a03b1992f53f22a5ce2c8f0685e83daeabeed34bcce48e3e25a1` |
| `limits.json` | `c627c1b5727c59d4057982cdb1fba7c52c24b4f494ff9cd9004855b805d7a9af` |
| `pre-run-hello-good.json` | `0d63ac983d9c9e73ec12364295d4754db2451f3f8a3645519dee4180d119c646` |
| `pre-run-hello-other-version.json` | `ad498f26eeab051d65944df076cbd09a986502346b1dc09fbd35f28975d78e2d` |
| `pre-run-open-refused.json` | `d057c670a9acefe91107576c043eebecec3cb3ca8d2b88c159bcd69d6fa787d4` |
| `pre-run-start-failed.json` | `c6feee96da0efe276606bbe4b04fefe2bce68c9d3176f1e8b408fbd59e7d89da` |

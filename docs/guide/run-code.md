# What run_code does

[README](../../README.md) | [English](run-code.md) | [한국어](run-code.ko.md)

## What `run_code` runs

`run_code` takes a JavaScript script (`code`) and an optional `timeout_seconds`. The script runs in a restricted Worker with no file, network or process access. Its only way out is the tools you registered.

`tools.call(server_id, tool_id, args)`, `tools.search(query)` and `tools.describe(server_id, tool_id)` return Promises, so use `await`. Top-level `await` works. There is no top-level `return`: the value of the last expression is the result. `console.log` text comes before the result of a run that completes; a run that fails shows only its error.

```js
const [a, b] = await Promise.all([
  tools.call("files", "read", { path: "a.txt" }),
  tools.call("files", "read", { path: "b.txt" }),
]);
[a.content, b.content]
```

(The server and tool names are examples; use your own.)

To wait for something slow, poll with `tools.wait(ms)` and set `timeout_seconds` to cover the whole wait (default 120). It sends nothing and is the only timer.

```js
let status = await tools.call("ci", "status", { id: 1 });
while (status.structuredContent.state === "running") {
  await tools.wait(30000);
  status = await tools.call("ci", "status", { id: 1 });
}
status.structuredContent
```

- A run ends only when every call and wait it started has finished. A rejected Promise that nothing handled makes the run fail.
- Calls that run at once may finish in any order. When writes depend on order, `await` them one by one. A failed `Promise.all` does not stop or undo the other calls. Nothing is ever retried.
- **Time:** `timeout_seconds` is 1 to 3600, default 120, and includes the time tools take. The script's own computing is limited to 4 s of CPU time; waiting does not count.
- **Limits of one run:** 64 KiB of code, 128 tool calls with at most 8 at once (a ninth waits), 1 MiB of tool results in total, a 1 MiB result, about 64 MiB of JavaScript memory. A server reply over 1 MiB fails only its own call, and the server stays usable; the call may have run, so ask for less (filter, page or limit).
- If a required Windows capability is missing, the run is refused with `MissingCapability` and no Worker is created.
- Latency, CPU time and memory were measured once without a model ([Measured cost without a model](#measured-cost-without-a-model)); tokens and time with a model were measured with v0.5.0 ([Token use with a model](#token-use-with-a-model)), with mixed results, and no savings are promised.

## Parallel runs and shared Workers

One session runs up to 64 scripts at once: up to 8 scripts in one Worker process and up to 8 Workers. Each script gets its own JavaScript runtime. A script waits up to 60 seconds for a free place and then gets `Busy`; nothing was started, so it is safe to try again. A Worker that only finishes old scripts still counts toward the 8, so in a rare case long runs can keep new ones `Busy` for up to an hour. Hosts run the `run_code` calls of one turn one after another by default; parallel runs come from background calls and subagents.

Sharing a Worker has a price:

- **One script can end up to seven others** in its Worker, through a crash or by pushing the whole Worker past its memory or CPU limit. Their calls that were already sent end as `outcome_unknown`: check the state before you repeat a write. A script that only passes its own memory limit ends alone.
- **The scripts of one Worker are not isolated from each other by Windows.** A script that broke out of the JavaScript engine could read the code, tool results and output of the others, forge their results and call tools in their name until the Worker ends (up to about 2 hours), and the Host might not notice. Use a separate session for work that must not mix.
- **One call can end others.** If a call breaks a server's connection (the server exits or breaks the protocol), every open call on that connection ends as `outcome_unknown`, including calls of other scripts.
- A result can arrive before its Worker has ended (`cleanup: deferred`). A later cleanup problem does not take the result back.
- A script's own memory, time and output limits are kept by the product, not by Windows, which limits only the whole Worker.
- The access scan and the checks at Worker start are made once per Worker, so they can be up to about 2 hours old.

**Servers with shared state.** Calls to one server run in parallel. If a server has one browser page, one REPL or one open transaction, set `"parallel": false` in its entry: it then gets one call at a time, across all scripts. The waiting counts toward each script's time.

**Memory.** The Workers of one session are limited to about 8 GiB together (1 GiB each). That is a limit, not the expected use. The Gateway needs memory on top; its computed worst case is about 620 MiB. Measured once on one Windows 11 PC that was also running other work: with 64 light scripts running at the same time in 8 Workers, the Gateway and all its processes held about 90 MiB of private memory together, and all 64 had answered about 6 s after the first request, starts included. Scripts that hold much data use more.

### Measured cost without a model

Measured once on 2026-12-23 on one Windows 11 PC, with no Host and no model. A fixed script called each release's Gateway (mode G, a disposable install) over stdio MCP. Both releases were measured in one run, taking turns in a shuffled order. The server was the project's synthetic MCP server (local, small fixed data, no authentication), answering at once or after 500 ms. Each cell ran 30 times after one untimed warm-up, and the table gives medians (nearest rank). v0.4.0 used `timeout_seconds` 20, the run limit of v0.3.1. "Added" means a `run_code` call minus the same calls made directly in the same iteration. CPU time comes from Windows Job accounting of the servers and product processes. It counts in clock ticks of about 15.6 ms, so small values are approximate. Memory is the private memory of `codemode-gateway.exe`, `codemode.exe` and `codemode-worker.exe` added up at the same moment. It was sampled every 200 ms, so it is a lower bound (1 MB = 10^6 bytes). No run failed and no run lock was left.

| Median of 30 | v0.3.1 | v0.4.0 |
|---|---|---|
| Added time per run: 1 / 4 / 16 calls without delay | 768 / 782 / 798 ms | 1.8 / 3.1 / 6.6 ms |
| Added time per run: 16 calls of 500 ms, one by one | 798 ms | 33 ms |
| 16 calls of 500 ms in one script: one by one / all at once | 8.99 s / no parallel calls | 8.21 s / 1.03 s |
| First run of a new session (95th percentile) | 800 ms (1027 ms) | 730 ms (995 ms) |
| Added CPU time per run (mean) | about 1.3 s | about 2 to 21 ms |
| CPU time of the first run of a new session (mean) | about 1.3 s | about 1.3 s |
| Memory, highest at one moment: first run / later runs | 17.6 / 25.4 MB | 15.3 / 12.7 MB |
| Memory, time average: later runs / 10 s idle after them | 12.6 / 2.7 MB | 12.5 / 12.4 MB |

In v0.4.0 the later runs of a session reuse its Worker. Each script still gets a new JavaScript runtime. The first-run cost comes back with every new Worker, which starts:
- in a new session;
- after 10 minutes without a run;
- 60 minutes after the Worker started;
- when the Worker has used half of its 240 s of CPU time;
- when the Worker ends itself, 7,260 s after its start;
- when a crash or a script's memory limit closes the Worker;
- when more than 8 scripts run at once.

While a Worker lives, it holds about 12 MB even when idle, against about 3 MB for v0.3.1. These numbers leave out:
- the end of a v0.4.0 Worker and its cleanup check (`cleanup: deferred`), which come after the timed spans;
- Host and model time;
- real servers;
- work that Windows services do for a Worker.

These are measurements under these conditions, not a verdict or a promise.

## Token use with a model

Measured with v0.5.0 on 2026-12-24, each app on its own. The two results are not compared or pooled, and later releases changed the texts the model reads. Three ways to do the same task were compared: direct MCP calls, local-codemode with the app's own code mode off, and the app's own code mode. Unless a table says otherwise, a value is local-codemode's mean divided by the other way's, so below 1 means less.

Every task read fixed pages of 50 records: one page (one call), four pages of one server (four calls), or four pages of each of four servers (sixteen calls). The rules were fixed before the runs. "At most 10% more tokens" is judged on the 95% interval, and "fewer tokens" only after it, on the stricter 99.375% interval. Requests, time, CPU and memory have no verdict.

### Claude Code

Claude Code 2.1.358, claude-opus-5-6, medium effort, 20 runs per task and way (180 in all). Every answer was right. Over the three tasks the difference in success is 0.000 [-0.060, 0.060] against each other way: at most 10 points worse is supported, better is not shown.

| Task | Against | Tokens [95%] | At most 10% more tokens | Fewer tokens [99.375%] |
|---|---|---|---|---|
| One call | direct calls | 0.936 [0.895, 0.978] | supported | supported [0.877, 0.998] |
| Four calls | direct calls | 1.153 [1.054, 1.263] | undecided | not tested |
| Sixteen calls | direct calls | 0.939 [0.904, 0.974] | supported | supported [0.889, 0.991] |
| One call | own code mode | 0.596 [0.570, 0.623] | supported | supported [0.558, 0.635] |
| Four calls | own code mode | 0.836 [0.763, 0.915] | supported | supported [0.732, 0.954] |
| Sixteen calls | own code mode | 0.981 [0.933, 1.031] | supported | not shown [0.913, 1.054] |

| Task | Against | Model requests | Time to the answer | CPU time | Peak memory |
|---|---|---|---|---|---|
| One call | direct calls | 1.033 [0.986, 1.083] | 1.683 [1.493, 1.897] | 4.951 [3.961, 6.189] | 0.996 [0.973, 1.019] |
| Four calls | direct calls | 1.233 [1.162, 1.309] | 1.449 [1.333, 1.574] | 4.610 [3.719, 5.714] | 0.973 [0.960, 0.987] |
| Sixteen calls | direct calls | 1.333 [1.333, 1.333] | 0.836 [0.790, 0.884] | 2.947 [2.427, 3.579] | 0.993 [0.982, 1.005] |
| One call | own code mode | 1.033 [0.986, 1.083] | 1.387 [1.251, 1.538] | 4.424 [3.585, 5.461] | 1.002 [0.979, 1.025] |
| Four calls | own code mode | 1.233 [1.162, 1.309] | 1.393 [1.296, 1.498] | 4.524 [3.727, 5.491] | 0.981 [0.970, 0.992] |
| Sixteen calls | own code mode | 1.333 [1.333, 1.333] | 1.385 [1.307, 1.467] | 3.834 [3.067, 4.794] | 0.990 [0.979, 1.001] |

The app's own code mode has its own effect on these tasks. Here direct calls are divided by that mode:

| Task | Tokens [95%] | Model requests [95%] |
|---|---|---|
| One call | 0.636 [0.634, 0.639] | 1.000 [1.000, 1.000] |
| Four calls | 0.724 [0.721, 0.728] | 1.000 [1.000, 1.000] |
| Sixteen calls | 1.045 [1.008, 1.083] | 1.000 [1.000, 1.000] |

### Codex

Codex 0.180.0, gpt-6.1-sol, high effort, 70 runs per task for local-codemode and Codex's own code mode and 20 for direct calls (480 in all). The planned number was 92, cut to the limit of 70. Every answer was right. Over the three tasks the difference in success is 0.000 [-0.018, 0.060] against direct calls and 0.000 [-0.018, 0.018] against its own code mode: at most 10 points worse is supported, better is not shown.

| Task | Against | Tokens [95%] | At most 10% more tokens | Fewer tokens [99.375%] |
|---|---|---|---|---|
| One call | direct calls | 1.157 [1.036, 1.293] | undecided | not tested |
| Four calls | direct calls | 0.992 [0.937, 1.051] | supported | not shown [0.913, 1.079] |
| Sixteen calls | direct calls | 0.249 [0.231, 0.268] | supported | supported [0.224, 0.276] |
| One call | own code mode | 1.287 [1.248, 1.326] | refuted | not tested |
| Four calls | own code mode | 1.212 [1.189, 1.236] | refuted | not tested |
| Sixteen calls | own code mode | 0.976 [0.907, 1.051] | supported | not shown [0.880, 1.083] |

| Task | Against | Model requests | Time to the answer | CPU time | Peak memory |
|---|---|---|---|---|---|
| One call | direct calls | 1.086 [0.984, 1.199] | 1.454 [1.290, 1.639] | 9.956 [8.336, 11.892] | 1.054 [1.048, 1.060] |
| Four calls | direct calls | 0.853 [0.813, 0.895] | 0.959 [0.885, 1.039] | 7.910 [6.957, 8.995] | 1.057 [1.050, 1.064] |
| Sixteen calls | direct calls | 0.274 [0.264, 0.284] | 0.426 [0.383, 0.475] | 3.404 [3.078, 3.765] | 1.045 [1.029, 1.062] |
| One call | own code mode | 1.467 [1.426, 1.509] | 1.521 [1.408, 1.644] | 7.791 [7.155, 8.484] | 0.983 [0.978, 0.989] |
| Four calls | own code mode | 1.482 [1.459, 1.506] | 1.420 [1.318, 1.531] | 6.818 [6.213, 7.483] | 0.979 [0.975, 0.983] |
| Sixteen calls | own code mode | 1.396 [1.354, 1.441] | 1.350 [1.256, 1.451] | 4.688 [4.379, 5.020] | 0.951 [0.947, 0.955] |

The app's own code mode has its own effect on these tasks. Here direct calls are divided by that mode:

| Task | Tokens [95%] | Model requests [95%] |
|---|---|---|
| One call | 1.112 [0.998, 1.238] | 1.350 [1.227, 1.485] |
| Four calls | 1.222 [1.155, 1.292] | 1.738 [1.659, 1.820] |
| Sixteen calls | 3.928 [3.785, 4.075] | 5.100 [4.998, 5.204] |

### What limits these results

- **Codex's default setup is not covered.** Codex turns on its own code mode by default and calls `run_code` from inside it. The runs turned that off with an edited model list, whose key Codex does not document ([Troubleshooting](operations.md#troubleshooting)). The model's instructions name Codex's own `functions.exec`, which may favor its code mode; no run tried to call it where it was not offered.
- **Fewer tokens than the app's own code mode does not make local-codemode better than it.** What a session loses when that mode is turned off was not measured.
- **A normal session will differ.** Each run was a new session with one task, one model and effort level, no plugin, no user instructions and other built-in tools denied, and the Gateway was registered directly. The starting context was smaller than usual, so the ratios do not carry over.
- **The servers were synthetic:** eight local servers with 128 tools and small fixed data, no sign-in or real delay, on one PC.
- **The product was tuned on these tasks.** It changed twice after pilot runs, six-run Codex trials preceded v0.4.1 and v0.5.0, the texts were written after these tasks were known, and no task was held back.
- **Direct calls were checked more strictly,** because calls made inside `run_code` are not recorded by the app.
- **Time, CPU and memory are coarse.** Other programs ran during many runs. CPU time counts in clock ticks and leaves out work that Windows services do; peak memory includes the test harness. In Claude Code its own code mode runs inside the app's process, so it has no figures of its own.
- **Chance of error, per app:** each "at most 10% more" verdict can be wrong with 2.5% at its limit, and at least one of the eight (six on tokens, two on success) with up to 18%. Any false "fewer" or "better" has at most 2.5%. Over both apps these are up to 33% and 5%.

These are measurements under these conditions, not a promise of savings. The [measurement spec](../changes/perf-effect-proof/spec.md) holds the tasks and the rules.

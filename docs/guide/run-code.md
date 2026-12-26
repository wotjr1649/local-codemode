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

Each app was measured on its own with v0.5.0 on 2026-12-24. The two results are not compared or pooled, and later releases changed the texts the model reads. Three ways to do the same task were compared: direct MCP calls, local-codemode with the app's own code mode off, and the app's own code mode. A ratio is local-codemode's mean total tokens divided by the other way's, so below 1.00 means fewer tokens; brackets hold the 95% interval.

Every task read fixed pages of 50 records: one page (one call), four pages of one server (four calls), or four pages of each of four servers (sixteen calls). Every run gave the right answer, so no difference in task success was seen.

**Claude Code** 2.1.358, claude-opus-5-6, medium effort, 20 runs per task and way (180 in all):

| Task | Tokens against direct calls | Tokens against its own code mode | Its own code mode against direct calls | Seconds to the answer: local-codemode / direct / own code mode |
|---|---|---|---|---|
| One call | 0.94 [0.90, 0.98] | 0.60 [0.57, 0.62] | 1.57 | 7.7 / 4.6 / 5.5 |
| Four calls | 1.15 [1.05, 1.26] | 0.84 [0.76, 0.91] | 1.38 | 9.9 / 6.8 / 7.1 |
| Sixteen calls | 0.94 [0.90, 0.97] | 0.98 [0.93, 1.03] | 0.96 | 11.4 / 13.6 / 8.2 |

**Codex** 0.180.0, gpt-6.1-sol, high effort, 70 runs per task for local-codemode and Codex's own code mode and 20 for direct calls (480 in all):

| Task | Tokens against direct calls | Tokens against its own code mode | Its own code mode against direct calls | Seconds to the answer: local-codemode / direct / own code mode |
|---|---|---|---|---|
| One call | 1.16 [1.04, 1.29] | 1.29 [1.25, 1.33] | 0.90 | 13.7 / 9.4 / 9.0 |
| Four calls | 0.99 [0.94, 1.05] | 1.21 [1.19, 1.24] | 0.82 | 19.2 / 20.1 / 13.5 |
| Sixteen calls | 0.25 [0.23, 0.27] | 0.98 [0.91, 1.05] | 0.25 | 22.3 / 52.3 / 16.5 |

- **Fewer tokens than direct calls** is supported by the rule fixed before the runs, which uses a stricter 99.375% interval, for one call [0.877, 0.998] and sixteen calls [0.889, 0.991] in Claude Code and for sixteen calls [0.224, 0.276] in Codex. It is not shown for the other tasks.
- **Against the app's own code mode**, fewer tokens are supported for one call [0.558, 0.635] and four calls [0.732, 0.954] in Claude Code and for nothing in Codex, where one and four calls used more. This does not make local-codemode better than that mode: what a session loses when it is turned off was not measured.
- **Codex's default setup is not covered.** Codex turns on its own code mode by default and calls `run_code` from inside it. The runs turned that off with an edited model list, whose key Codex does not document ([Troubleshooting](operations.md#troubleshooting)). The model's instructions also name Codex's code mode, which may favor it.
- **The tasks were small and synthetic:** eight local servers with 128 tools, no sign-in or real delay, one PC, a new session per task, other tools denied and no user instructions. A normal session starts with more context, so its ratios will differ. The texts of v0.5.0 were written after these tasks were known.
- **Processor time was higher:** a task used about 3.2 to 3.6 s in Claude Code (0.6 to 1.2 s with direct calls) and about 2.0 to 2.1 s in Codex (0.2 to 0.6 s). Other programs were running during many runs, which can affect the times.

These are measurements under these conditions, not a promise of savings. The [measurement spec](../changes/perf-effect-proof/spec.md) holds the tasks and the rules.

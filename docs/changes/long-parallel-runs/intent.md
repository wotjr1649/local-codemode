# Intent: Long parallel runs
Status: draft

## Problem

| # | Today | Effect |
| --- | --- | --- |
| 1 | `tools.call` is synchronous and there is no `await` | Independent calls wait for each other |
| 2 | A run has 20 s and 32 calls | A build, a test or a slow tool cannot be used |
| 3 | The Gateway has one active request | A second `run_code`, a search or an H call gets `Busy` after 5 s |
| 4 | Every script starts its own core, launcher and Worker | 2 to 3 s and a full access scan per script; 64 at once would be 192 processes |
| 5 | A slow start or a forced stop writes a lock that only the owner may clear | One slow start blocks every later run until the owner deletes a file |

## Outcome

- A script can `await`, and has up to 8 calls open at once.
- A run lasts as long as the call asks: 120 s by default, 3600 s at most.
- A session runs up to 64 scripts at once: up to 8 in one Worker, up to 8 Workers. Search, definitions and H calls do not wait for them.
- A slow start, a forced stop or a closed or killed session no longer needs the owner: the next start proves that the old processes have ended and goes on.
- A Worker still has no file, network or child process access, and scripts get no new tool permission.

## What is lost

Today each script has its own process, and that process ends with it. With shared Workers:

- A script that breaks out of the JavaScript engine can read the code, tool results and output of other scripts in its Worker, forge their results, make calls in their name, and stay until the Worker ends (up to about 2 hours). The Host may not notice. Open memory errors in the engine make this realistic (spec S8).
- A crash or a forced end stops up to 8 scripts. Their open calls become `outcome_unknown`.
- The heap, own computing time and output limits of one script are the product's own limits. Windows enforces only the limits of the whole Worker.
- Scripts that are heavy together can still pass the memory limit of their Worker process and end all of them. One script that passes its own hard ceiling (96 MiB) ends alone.
- One session may use far more memory: its Workers together are limited to 8 times the commit limit of one Worker, about 8 GiB at most (spec S8). Typical use is far below.
- The access scan and the start checks run once per Worker, not per script, so they can be up to about 2 hours old.

It is accepted because all scripts of a session already have the same tool permissions. Workers are never shared between sessions.

## Decisions

Owner, 2026-12-22:

- Up to 64 runs at once per session, in batches: 8 scripts per Worker, 8 Workers. This is a first step; both numbers can change after a test, in one place.
- One version with asynchronous and parallel calls, longer runs and no serial Gateway slot. The condition "measured bottleneck first" of product.md section 5 is waived; tests with synthetic servers replace it.
- Run time per call: default 120 s, maximum 3600 s. A long run does not by itself make other runs fail.
- Calls to one server run at the same time unless its entry says `"parallel": false`.
- `tools.wait(ms)` is the only timer.
- The permanent lock is fixed in 0.4.0. The way chosen that day, to look at what is left after a forced stop and keep "no new run while something may be left", is replaced by the lock rule below.
- The frozen conformance set gets the item `budget cpu`. MXC SDK stays at v1.2.0.
- Design only. Implementation, runs and release each need their own approval.

Owner, 2026-12-23: 0.4.0 also gets three isolation fixes, and this design is approved again before they are built:

1. A script at the hard memory ceiling is ended alone; its siblings finish (spec S5).
2. A JSON text over its cap is refused before it is parsed (spec S8).
3. A server reply over 1 MiB fails only its own call; the server stays usable (spec S3).

**Lock rule (spec S9), owner, 2026-12-22, decided after the list above:** "no new run while a process of an ended core's run may live. Other leftovers are counted, shown by `doctor`, and removed where the product can prove they are its own."

- Why: with runs of up to an hour and idle Workers, a session closed in mid-run is normal use. For a killed session v0.3.1 already works nearly this way; the main lock does not.
- Lost: a registry key, package folder, access entry or run directory that stays behind no longer stops the product, so such leftovers can grow until someone reads `doctor`, and registry keys do not appear there. A leftover of a kind we do not know is not noticed. That it gives a new Worker no access rests on the container SID being new, which is checked at each Worker start.

Proposals of this design, approved with it:

- A run that finds no place waits in arrival order up to 60 s, then gets `Busy` with the reason.
- Preparation has 30 s (was 10 s), counted from the start's turn; at most 2 starts at once.
- When a Worker takes no new script and when it is ended at once (spec S5); 60 minutes of age, 10 minutes idle.
- A result is given when the script's Runtime is closed, before the Worker is cleaned up. A later cleanup problem does not take back results (spec S5).
- 4 direct requests (definitions, H calls) at once, beside the runs.
- Old code that reads a result without `await` fails with a clear message.
- The plugin entry sets both Hosts' tool time limits to 3720 s.
- A script over 64 MiB of heap is stopped without an engine error; over 96 MiB it alone is ended and its Worker closes after about 1 s (spec S5, S8).
- `tools.result` with a text over 1 MiB throws an error the script can catch (spec S8, 2026-12-23).
- On HTTP every size cap of one tool request, not only that of a reply, ends that request alone (spec S3, 2026-12-23).
- A refused server reply is recorded `outcome_unknown`, and one Gateway golden vector changes its error text (`2026-07-28/h-modern-synth.json`, id 12; spec S3, 2026-12-23).
- For the first step, Workers that only finish old scripts count toward the 8, so in a rare case long runs can make new ones `Busy` (spec S4).
- One more change to the frozen conformance set: a new cap in `budget-memory` (spec S11).
- The release version is 0.4.0.

## Scope

In: the five problems, IPC and relay version 3, the contracts and READMEs of spec S12, tests and release gates.

Out: a "single Worker" option per run or server. The counter review asked for it, so that a script that handles sensitive data shares its process with no other. Without it that data is exposed to an engine break-out by another script of the same session. It is left out because it keeps a second run path to prove and most users would not know when to use it. Until it exists, a separate session is the way to separate such work.

Also out: start-and-wait tools, MCP tasks, write approval, OAuth, resources, `tools.input`, a result store, shell and file tools.

## Acceptance

See [spec](spec.md) S13.

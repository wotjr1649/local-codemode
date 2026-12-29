# Contract: In Claude Code a finished script answers while the others go on

## Goal

In the main conversation of an interactive Claude Code session, long scripts no longer hold back finished ones. A script that runs longer than about ten seconds answers "still running" and goes on alone. The model takes each result when that script has ended, or stops it. So Claude Code gives what Codex already gives with `exec` and `wait`, and comes close to the built-in Code Mode.

## Done when

1. Early answer. One reply starts three scripts of about 2, 25 and 60 seconds. The app shows the answers of one reply together, so after about ten seconds the model has the result of the first, and for the other two a number, the output so far and "still running". Today it has them after 60 seconds. The model can choose another time for a script, up to its whole length.
2. Taking results. The same tool takes `wait` in place of a script. Without a number it answers when the next script has ended, while the last one still runs. One answer holds the output of one script and names the others that have ended or still run. With a number it answers for that script, also again for a result already shown. What a script prints or hands out with `yield_control` is in the next answer.
3. Stopping. The tool can stop one script by its number, and its neighbours finish. Esc during a turn of the main conversation stops all its scripts, also those of an earlier turn, and none of a subagent. A `wait` that reaches its time stops none. After a stop no new call leaves, and calls whose effect is unknown are named. While no turn runs, the user asks Claude to stop a script or closes the session. The status line shows how many run.
4. Permissions. Each call of a script that goes on alone uses the tool list it started with and meets the same rules, hooks and prompts as before. A user's rule or hook for `run_script`, also one that hides output, applies to every answer of the tool: early, final and read again. A hook that decides by the text of the script sees it before the script starts, as today, and again with every answer that holds output of it, before and after the call. If the plugin cannot put the right text into a call, or the text and the number do not belong together, the call is refused: it shows no output and stops nothing. The run in the real app tries this with hooks of the user, before and after the call, each refusing one script and hiding the output of another, for `wait` with a number, without one, and for a result read again. An administrator's hook before the call may see only the number. The README says so. Hooks of an administrator are not tried, and the record says so. Where any of this fails, scripts answer at their end as today. New calls leave only while a turn of the main conversation runs. Otherwise they are held until the next turn. A refused call fails in the script and is not tried again.
5. Losses. A number is never used twice, also after the plugin was loaded again. When the plugin sees its process end, it names the calls that were open. When the plugin itself was loaded again, an old number answers that the script was lost and that the effect of its last calls is unknown. No script runs twice.
6. Everything else is as before: a subagent and a `claude -p` run wait for the end of each script, Codex is unchanged, and a script that ends in time answers as today.
7. Notice, only if it works. When a script ends that nobody waits for, the conversation gets one short line with its number and no output, and goes on without a message from the user. Several ends give one line. This is tried in the real app. If it does not work there, it is left out, the README says so, and items 1 to 6 still count.

Items 1 to 6 are checked by automatic tests of the plugin and the Gateway. Then items 1 to 5 and 7 are checked once in the original Claude Code with synthetic files and servers, after the owner's word for that run. The change is not done before that run has passed.

## Out of scope

The engine, the number of scripts and Workers, the limits of one script, large results kept outside the answer, more functions in the script, `run_code`, early answers in subagents, and any change for Codex. This text allows no run in the real app, no commit, push, version or release. Each needs the owner's word.

## Decisions

- Long scripts go on alone after a time and `wait` takes their results or stops them. Claude Code and Codex are to give the same (owner, 2026-12-28).
- The finished result is not to wait for the other scripts (owner, 2026-12-29).
- Hooks of an administrator are not tried, because that takes administrator rights and settings of the whole PC (owner, 2026-12-29).
- Proposed: ten seconds before the early answer, the value OpenClaw uses. The run in the real app compares it with the number of steps the model needs.
- Proposed: only the main conversation of an interactive session answers early. A subagent or a `-p` run can end while a script still runs, and nobody would take its result.
- Proposed: `wait` and stop are inputs of `run_script`, not a second tool, so the user's rules and hooks for it hold without a change. Before the app's checks the plugin puts the text of the script that the answer is about into the call.
- Proposed: the plugin and the Gateway's existing way to look at a running script are reused. No new process, listener or package.
- Proposed: the notice carries numbers only, because the app shows it to the model as a message and a script's output must not get that weight.
- Proposed: at most 256 scripts of a session run or hold a result not shown yet, and a further one is refused before it starts. Output kept for later is at most 128 MiB. A result not shown yet is never dropped to make room. Its output is then replaced by a note that says so. Results already shown go first, the oldest before the others.

## Risks and undo

- The model may take one more step for a script that ends just after ten seconds. The run in the real app shows it, and the time can be raised.
- The app may treat calls or prompts of a script that goes on alone differently from its page. Then the run fails and the change is not released.
- A rule that asks before each `run_script` asks for each `wait` too.
- The change is undone by the version before it. Files, commands and actions of a script that has already run stay.

# Contract: Claude Code uses the script tool without being told

## Goal

In the main conversation of an interactive Claude Code session whose own Code Mode is off, the model is shown `run_script` in place of the tools a script can call. So it works through scripts at an ordinary request, as with the own Code Mode, and nobody has to name a tool. A trial on 2026-12-29 with ordinary requests in `claude -p` saw `run_script` used in 4 of 10 sessions beside the other tools, and in 10 of 10 with the others hidden, with about a quarter of the input tokens. 9 of those 10 answers were right, against 10 of 10.

## Done when

1. Used without being named. Five fixed requests that name no tool, server or plugin (sum a data set over its pages, count lines in many files, rename a function in many files, look up many stocks and write a table, read a title) are given to `sonnet` and to `opus`, each in an interactive session of its own. All ten take `run_script` for reading, searching, writing, commands and server calls, and all answers and files are right against values fixed before. A wrong answer, or a session that stops at a refusal, is no pass and is reported with its cause.
2. Same rules. Each call of a script meets the app's rules, hooks and prompts as before. A tool that the session does not have is not made reachable, and no call skips an approval. Nothing is approved that was not approved before, `run_script` itself included.
3. Nothing is lost. Only tools that were seen to do the same from a script are hidden: file tools, search, shell, web and the tools of connected MCP servers, and others that a first look in the app proves one by one. All others stay shown: `run_code` and the other tools of local-codemode, `Workflow`, tools that ask the person or change the conversation (questions, plan mode, skills), tools the model must load itself such as those for a browser or the desktop, `ToolSearch` while a shown tool needs it, and any tool this version does not know. The list is written down before the ten sessions. The tool names offered in the main conversation's requests are checked against it, before and after each change of what is shown.
4. Plan mode. In a session that starts in plan mode, and after switching to it and back, the model can read and search with no approval it did not need before, a write that was forbidden in plan mode stays forbidden, and leaving plan mode brings the rules back that held before it. Where `run_script` cannot do that, the direct tools are shown in plan mode.
5. No session without tools. Before the first answer one fixed script without a tool call shows that the Worker runs. If it does not end well within eight seconds, nothing is hidden. Tools are hidden only while the main conversation is offered `run_script`: where a user's rule or another mod's hook takes it away, or that cannot be told, nothing is hidden, and tools that are hidden are shown again. The other tools are shown again for the rest of the session when that fixed script fails after a script ended with an error or the Gateway ended, or when two calls of an offered `run_script` in a row are refused before their script starts, whoever refuses them. The app may show them one request late, and only after its next compaction where another mod's hook around this one drops the word to send the list at once. The README says that. The answer and the status line say it. A refused call inside a script, and an error of the script itself, change nothing. A call whose effect is unknown is named as before, and no refused or unknown call is made again by the plugin. After the plugin was loaded again and in a resumed session the list is asked for again, so all this holds there too.
6. Everything else is as before: subagents, `claude -p`, a session whose own Code Mode is on, and Codex. A fork of the main conversation keeps the list of its parent, as the app does it. While scripts work, a session that began with all tools shown and is resumed may keep them until its next compaction. A user keeps the direct tools by a deny rule for `run_script`, and the README says so.

Automatic tests cover what needs no app. Items 1 to 5, and of item 6 a subagent, `claude -p` and the deny rule, are then checked in the original Claude Code. The change is not done before that has passed.

The first look and the check use synthetic files and servers, a folder and a copy of the plugin of their own, fixed prompts, a hook that refuses all else, a time limit, and a watcher that can end every process. Each starts with the check of this PC and one synthetic script in one Worker. Codex reviews each plan first.

## Out of scope

Hiding tools in subagents or in `claude -p`, the engine, more functions in the script, a setting of its own, the same trial for Codex, and any claim about speed, answers or the own Code Mode. This text allows no change of the installed product or the user's settings, and no commit, push, version or release. Each needs the owner's word.

## Decisions

- The model of the main conversation is shown `run_script` alone. Reading files, commands and the rest are used inside scripts, and approvals and hooks stay with the app. When the Gateway cannot be used, the direct tools are shown again (owner, 2026-12-29).
- Once codex has passed a text for this in full, the build, the automatic tests and the check in the app with synthetic files are approved (owner, 2026-12-29). The approval is the owner's. A review gives no right of its own.
- Proposed: the official `tool.offer` event is used, for the list of the main conversation alone. It changes what the model is shown and leaves the session's tools and their checks alone. An answer of another hook that hides more stands.
- Proposed: the exceptions of item 3, because hiding those tools would take them away and not move them into scripts.
- Proposed: the direct tools in plan mode where they are needed (item 4). The app has no way to call a plugin's tool read-only, and the plugin does not approve itself.
- Proposed: only interactive sessions, because a `claude -p` run without a rule for `run_script` would be left with a tool it may not use.
- Proposed: two refusals in a row bring the tools back, not one, because one may be about that script only.
- Proposed: the description of `run_script` says that the other tools are reached through it and gives the inputs of the usual ones, so the model need not ask for the list first.

## Risks and undo

- A model may stop at a refusal inside a script instead of taking another way. One session of the trial did.
- Showing the tools again in a running session sends the whole conversation once more without the prompt cache and drops the model's earlier thinking. It happens at most once in a session for item 5, and at each change of plan mode if item 4 needs it.
- The tools that stay shown cost tokens, so the saving is smaller than in the trial.
- The app may change `tool.offer`. A failed hook passes through only the tool being evaluated. Other tools may remain hidden.
- The change is undone by the version before it, or for one user by the deny rule.

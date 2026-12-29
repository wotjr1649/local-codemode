# Tools that scripts take over, and tools of the apps

This document lists for Claude Code and Codex which tools a script of local-codemode calls in place of the model, which tools the model still calls itself and why, and which nobody has tried from a script. How a script runs and how its calls are decided is in [gateway](gateway.md#app-script-engine).

## How to read the lists

- local-codemode has no file, command or network tool of its own. Every tool below belongs to the app, and the app decides each call with its own rules, hooks and prompts, from a script as from the model.
- There are two ways to a tool. `run_code` reaches only the MCP servers registered in the settings of local-codemode, in both apps. The app's own script tool, `run_script` in Claude Code and `exec` in Codex, reaches the tools of the app's session. The lists are about the second way.
- "Seen" means seen in the original app with synthetic files and servers: Claude Code 2.1.358 and Codex 0.180.0. "By source" means read in the public source of Codex at `rust-v0.180.0` and not run.
- Which tools a session has depends on the app's version, the model, the plan and the settings. For a tool that is not named here the rule of its app below holds.

## The same work in both apps

| Work | Claude Code, in `run_script` | Codex, in `exec` |
| --- | --- | --- |
| Run a command | `Bash`, `PowerShell` | `exec_command`, and `write_stdin` for one that still runs |
| Read a file | `Read` | `exec_command`. An image: `view_image` |
| Find files and text | `Glob`, `Grep` | `exec_command` |
| Create or change a file | `Write`, `Edit` | `apply_patch` |
| Call an MCP server of the app | `mcp__SERVER__TOOL` | `mcp__SERVER__TOOL` |
| Give output, keep a value, wait in the script | `text`, `image`, `audio`, `store`, `load`, `setTimeout` and the other [globals](gateway.md#app-script-engine) | the same |
| Take the rest of a long script, or stop it | the inputs `wait` and `stop` of `run_script` | the tool `wait` |

## Claude Code

Rule: a script can call every tool of the session but `REPL`, `Workflow` and the tools of local-codemode. Of these, the model of an interactive main conversation is no longer shown those that were seen to do the same from a script. Every other tool stays shown, one that is not known here included ([Shown alone](gateway.md#claude-code-tool)).

**Taken over by scripts:** `Bash`, `PowerShell`, `Read`, `Write`, `Edit`, `Glob`, `Grep`, each seen, and the tools of connected MCP servers except those for a browser (`claude-in-chrome`) or the desktop (`computer-use`). For MCP servers this is a rule for all of them: it was seen with one synthetic server, and a server that was never tried is hidden too.

**Called by the model itself:**

| Tool | From a script | Why the model calls it |
| --- | --- | --- |
| `run_script`, `run_code` | refused | No script starts another |
| `Workflow` | refused | The app refuses it to plugins |
| `Agent` | differs, seen | The agent goes on in the background, and the script gets only the word that it was started |
| `Skill` | differs, seen | The skill starts, but its text does not reach the conversation |
| `AskUserQuestion`, `EnterPlanMode` | works, seen | They ask the person or change the conversation |
| `NotebookEdit` | works, seen | The app loads it only when it is needed, so hiding it saves nothing |
| `ToolSearch`, the tools for a browser and the desktop | not tried | The model must load the definitions of such tools itself |
| `ExitPlanMode`, `EnterWorktree`, `ExitWorktree`, `EndConversation` | not tried | They change the conversation or where it works |
| `WebSearch`, `WebFetch` | not tried | They need a real network, which no check has used |
| `CronCreate`, `CronDelete`, `CronList`, `ScheduleWakeup`, `RemoteTrigger`, `Monitor`, `TaskStop`, `McpTaskCheck` | not tried | They set up, look up or end work that goes on beside the turn |
| `ListAgents`, `SendMessage`, `SendToProject`, `SendToProjectContext`, `PushNotification` | not tried | They look up or reach other agents, sessions or the person |
| `ReportFindings`, `SavePlugin`, any tool not named here, tools of other plugins | not tried | Not known to do the same |

A tool of the app itself moves to the first list only after it was seen to do the same from a script in the original app.

Nothing is hidden in subagents, `claude -p`, the Code tab of Claude Desktop, plan mode and a session where scripts do not run. There `run_script`, where the session has it, is one tool beside all the others.

## Codex CLI

Rule: Codex decides. With the [Codex server](gateway.md#codex-server) every model has the tool mode `code_mode_only`. In it Codex offers a tool either inside `exec` or to the model, not both (`tool_search` below can be an exception), and inside `exec` unless Codex marks the tool for the model alone. The two lists below are about this case.

Without the server, a `codex` that is set up as `codex setup` says has no script tool: no `exec` and no `wait`. Commands, patches, images, MCP servers and the rest are then calls of the model, `run_code` among them (seen).

**Taken over by scripts:**

| Tool | State |
| --- | --- |
| `exec_command`, `apply_patch`, tools of the MCP servers in `config.toml` | called from a script, seen |
| `write_stdin`, `view_image`, `list_mcp_resources`, `list_mcp_resource_templates`, `read_mcp_resource`, `clock.curr_time` | offered inside `exec`, seen. Not called in a check |
| `web.run`, `image_gen.imagegen`, `message_user.request_user_input`, `permissions.request_permissions`, `update_plan`, `get_context_remaining`, `environment_info`, `wait_for_environment`, `multi_env_copy_file`, `request_plugin_install`, `list_available_plugins_to_install`, the groups `goals`, `memories`, `skills` and `codex_settings`, tools that the app's client adds | inside `exec` where the session has them, by source |
| Tools of connectors | inside `exec`, by source, except those with encrypted arguments: they are for the model alone, or left out where Codex does not support them |
| The older agent tools `multi_agent_v1.*`, and `list_agent_models` beside them | inside `exec` where the session has them in place of `collaboration`, by source |

In a script a dot in a name is two underscores: `tools.clock__curr_time`.

**Called by the model itself:**

| Tool | State | Why the model calls it |
| --- | --- | --- |
| `exec`, `wait` | seen | They start a script and take its rest. No script starts another |
| `run_code` | seen | The plugin keeps it out of `exec` ([gateway §10.4](gateway.md#104-tools-per-mode)) |
| `request_user_input_async`, `send_message_to_user_async` | seen | Codex keeps questions and messages to the person with the model. `direct_only = false` in `features.send_message_to_user_async` moves the second into `exec` (by source) |
| `collaboration.spawn_agent`, `send_message`, `followup_task`, `wait_agent`, `interrupt_agent`, `list_agents`, and `list_agent_models` | seen. A newer set with `stop_agent`: by source | Codex keeps work with agents with the model, unless `non_code_mode_only` of `features.multi_agent_v2` is `false` or its model list says otherwise |
| `clock.sleep` | seen | It pauses the turn. A script waits with `setTimeout` |
| `new_context`, the groups `history` and `notes`, the `web_search` that the API runs | by source, where the session has them | They change or read the conversation, or run outside the app |

`tool_search` is in neither list by default: a script finds tools in `ALL_TOOLS`. It stays with the model where Codex holds back its tools for messages to the person until they are searched for, and the feature `code_mode_tool_search` puts it inside `exec`. With both it is in both (by source). Two settings of Codex move tools: `omit_tools_from` of an MCP server, and `direct_only_tool_namespaces` of `features.code_mode`.

## Codex desktop

Only `run_code` was seen there, called by the model, with several MCP calls at once. Commands and file changes stay calls of the model. The app's own JavaScript tools `node_repl` and `cua_repl` stay offered, and what they run does not run in a Worker of local-codemode.

## Limits

- A model that follows an instruction to use `run_code` for everything has no files and no commands there. Such work belongs in `run_script` or `exec`.
- Codex's own engine has three more globals, `content`, `as_settled` and `stream_settled` (by source). Its description of `exec` does not name them, and a script here does not have them.
- The lists for Codex hold for the bundled model list. Codex can fetch another one, which may place agents, history and notes elsewhere.

## Checks

- `scripts/script-tool.test.ts`: "the main conversation is shown the tool in place of those it covers" and "plan mode shows the other tools, and leaving it hides them at once".
- `codex/setup.rs`, its test of the two model lists: every model of the list for scripts has `code_mode_only`.
- After an update of an app: compare the tools in the app's own request with these lists.

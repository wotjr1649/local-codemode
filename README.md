# local-codemode

**Let Claude Code and Codex combine your MCP tools in one short script and get back only the result they need.**

[English](README.md) | [한국어](README.ko.md)

> **Status:** early development, checked on one development PC ([latest release](https://github.com/wotjr1649/local-codemode/releases/latest)) | Windows 11 24H2 or later, x64

## Why
With MCP, the protocol that connects these assistants to outside tools, every tool result goes into the conversation in full. With local-codemode the model can write one JavaScript script that makes the calls, filters the results and returns only what the task needs.

| Today | With local-codemode |
|---|---|
| The model makes sixteen tool calls to read sixteen pages | The model writes one script |
| All sixteen pages enter the conversation | Only the script's result enters |
| The model adds up the numbers | The script adds up the numbers |

## Results
The goal is to use fewer tokens (the units a model reads and writes) than direct MCP calls. So far the results are mixed, and savings are not promised.

| Tokens, direct calls = 1.00 | Claude Code, own code mode off | Codex, own code mode off |
|---|---|---|
| One tool call | 0.94 (0.90 to 0.98) | 1.16 (1.04 to 1.29) |
| Four tool calls | 1.15 (1.05 to 1.26) | 0.99 (0.94 to 1.05) |
| Sixteen tool calls | 0.94 (0.90 to 0.97) | 0.25 (0.23 to 0.27) |

Lower is better, and parentheses hold the 95% interval. The one-call task also took 1.68 times as long to answer (1.49 to 1.90) in Claude Code and 1.45 times (1.29 to 1.64) in Codex.

Measured on 2026-12-24 with v0.5.0 on one PC with synthetic servers, each app on its own: Claude Code 2.1.358 with claude-opus-5-6 at medium effort (180 runs), Codex 0.180.0 with gpt-6.1-sol at high effort (480 runs). Codex's default setup was not measured, and a normal session has more context, so its ratios will differ. See [all results, verdicts and limits](docs/guide/run-code.md#token-use-with-a-model).

## Install
Needs Windows 11 24H2 (build 26100) or later on x64, Claude Code or Codex, and access to github.com and its release downloads. Add the plugin to the app you use, start a new session and send a first message: the plugin downloads the program and checks its hashes.

```sh
# Claude Code
claude plugin marketplace add wotjr1649/local-codemode
claude plugin install local-codemode@local-codemode

# Codex
codex plugin marketplace add wotjr1649/local-codemode
codex plugin add local-codemode@local-codemode
```

In Codex, review and trust the plugin's startup hook in `/hooks` first; without it nothing is downloaded. If the server did not start on the first try, wait for the download to finish and reconnect or start another session, then check the version in PowerShell:

```powershell
$bin = "$env:LOCALAPPDATA\local-codemode\bin"
& "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode-gateway.exe" version
```

It prints the installed version, such as `0.6.1`.

## First use
local-codemode reaches only the MCP servers you register yourself. The install creates `~\.local-codemode\settings.json` (`~` is your user profile folder); keep its first three settings and add `servers`. This example registers the public Microsoft Learn documentation server.

```json
{
  "version": 3,
  "mode": "G",
  "record": true,
  "servers": {
    "learn": {
      "transport": "http",
      "url": "https://learn.microsoft.com/api/mcp",
      "allow": ["microsoft_docs_search", "microsoft_docs_fetch"]
    }
  }
}
```

Do not also register the same server in the app itself, because those calls skip local-codemode and its `allow` list. Codex runs `run_code` inside its own code mode unless you [turn that off](docs/guide/operations.md#troubleshooting). Then restart the session and paste this request; `run_code` is the tool local-codemode adds.

```text
Use run_code to search Microsoft Learn for "Windows AppContainer". Return only the titles and URLs of the first three results.
```

The assistant calls `run_code` with a script that searches the server, and answers with three titles and links instead of the full search result.

| To | Do |
|---|---|
| Limit which tools a server offers to scripts | `"allow": ["tool_name"]` |
| Send a server one call at a time | `"parallel": false` |
| Diagnose the installation (after the lines above) | `& "$bin\$((Get-Content -Raw "$bin\current").Trim())\codemode-gateway.exe" doctor` |
| Update or uninstall | [Install guide](docs/guide/install.md#install-update-and-uninstall) |

## How it works
```mermaid
flowchart LR
  A["The model writes a script"] --> B["An isolated process runs it"]
  B --> C["The local gateway checks the server is registered"]
  C --> D["Your MCP server answers"]
  D --> E["The script's result goes back"]
```

A script looks like this (the server and tool names are examples):

```js
const pages = await Promise.all(
  [1, 2, 3, 4].map((page) => tools.call("shop", "orders", { page })),
);
pages.flatMap((p) => p.structuredContent.orders).filter((o) => o.late).length
```

The script has no file, network or process access of its own; its only way out is the tools you registered. Each script gets a new JavaScript runtime inside an isolated Windows process, and a run is refused when a required protection cannot be verified.

## Limits
- **Registering a server grants its tools.** Without an `allow` list, scripts can call every tool it offers, including ones that write files or run commands, and a locally started server runs outside the isolation as your user.
- **Scripts running at the same time can share a process.** Windows does not isolate them from each other, so use a separate session for work that must not mix.
- **Only code given to `run_code` is isolated.** Codex's own code mode, on by default, runs the code around it outside this isolation.
- **Isolation has been checked on one development PC only.** Requests that Windows services make on the script's behalf remain a [known risk](docs/guide/operations.md#network-isolation-checks).

## Documentation
- [Install guide](docs/guide/install.md): how to update, uninstall, move from v0.2.0, and what to do when the automatic install fails; also what the plugin adds to each request.
- [What run_code does](docs/guide/run-code.md): the script functions, limits, parallel runs and measured cost.
- [Operations and troubleshooting](docs/guide/operations.md): all settings, isolation checks, stuck run locks and Codex code mode.
- [Project status and development](docs/guide/development.md): history, direction, contracts and the pre-commit check.

## License
[Apache License 2.0](LICENSE)

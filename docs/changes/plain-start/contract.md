# Contract: Scripts run in local-codemode after a plain start

## Goal

After one setup, a user types `codex` or `claude` with no option, or opens the Codex desktop app or the Code tab of Claude Desktop. The built-in code mode is off, and scripts given to local-codemode run only in its isolated Worker. The app still decides every tool call. Claude's separate dynamic workflows feature is not changed.

## Done when

1. Codex CLI. In a normal terminal, `codex` is started with no option and given a mixed task. One script finds and edits files, runs a command, calls an MCP tool, makes parallel calls and waits for a long one. The files and results are right, each script the app accepted matches one Worker start, and the built-in engine evaluates none. Checked in the original app with synthetic files and servers.
2. Refusal and stopping. A call the user or a rule refuses fails in the script and has no effect. After a cancel, a closed session or a lost Worker no new call is dispatched. A call already sent may still finish. It is recorded as finished or unknown and never sent again. Checked in the original apps and by automatic tests.
3. Server missing. With our background server stopped, `codex` still opens, offers `run_code` directly and has no built-in script tool. If the server or Worker is lost during a script, that script ends with an error in any app still open. Checked in the original app.
4. Claude Code. Items 1 and 2 also hold in the terminal with the built-in Code Mode off, and in a local session of the Desktop Code tab with the same plugin. If the plugin's Gateway process or its calls cannot be verified in the tab, the tab passes with `run_code` and MCP tools only, and the README says so.
5. Codex desktop. Opened normally, the model calls `run_code` directly, combines tools of registered MCP servers and has no built-in script tool. File edits and commands stay separate app calls.
6. Setup and removal. Setup shows every file, the login entry and the settings lines, with any line they replace, before it adds anything. Removal stops our processes and deletes our entry and files. After the user puts the settings back as printed, the app works as before. Checked with test roots, then once for real.

## Out of scope

Chat and Cowork in Claude Desktop, Claude's dynamic workflows, which stay on and run their own scripts in the app, cloud, WSL and SSH sessions, and elevated terminals. No replaced or copied app executable. Agents, web, PDF and speed are measured and published but do not hold the release. This text allows no original-app run, model use, real setup, commit, push or release. Each needs the owner's word.

## Decisions

- Drop the step that proved acceptance of each script before it left the app. The original Codex has no such step, and it blocked every app. A script of a turn that was just cancelled may still start, but the Worker can reach nothing by itself and the app decides each call. Keep a fresh Worker runtime per script, the Ready and pre-Start checks, current limits and no replay of an uncertain write.
- Codex CLI uses a background server that a per-user login entry starts, since a plain `codex` joins a server on its default socket. The Gateway first opens a loopback port that no other process can share. It then starts the installed Codex App Server as its child with that address, in a Job that ends it with the Gateway. It reads a connection only after checking that this live child owns it. When the child ends, the Gateway closes the port and its sessions. It does not start with a Codex version that was not tested.
- Each script belongs to one open session, runs once and sees only the tools Codex sent with it. Sessions stay apart, also when Codex shares or adds connections. A session that loses its connection ends and is not moved to a new one. Calls return through the same session, where Codex applies its approvals, sandbox and hooks.
- On these paths the app's own tool list is the grant, and the app must still allow each call. If the user trusts a project in the app, servers that project adds or replaces can be used without a separate registration. The rule that only user settings register servers stays for `run_code`.
- The user's Codex settings get two lines, printed by setup and added by the user. One names a model list with the built-in code mode off for every model. The other stops Codex from starting its own background server. Only our server uses a second list with code mode on. Setup checks that no other server holds the default socket, and is run again after a Codex update.
- Claude Code uses one plugin tool. Its body keeps a private Gateway child process and makes each call with `$.agent.call`, which applies the app's rules, hooks and prompts. Calls that skip approval are never used. A permission given earlier in the turn may be asked again.
- Codex desktop passes with MCP tools only, because no official setting that selects an outside engine there was found. The plugin entry also keeps `run_code` out of the built-in `exec`.
- Add `h2`, `http`, `atomic-waker` and `fnv` to the Gateway after a recorded trust review. Use no gRPC framework.
- This replaces `host-integrated-code-mode`, `host-adapter-equivalence` and `host-provider-checks`. In `unified-code-mode` it replaces the pre-send proofs, the ban on a resident service and the full-feature and comparison gates. The separate Phase 1 and B1 trials are no longer needed, and their records stay. Kept from them are exact tool and caller binding, no script inside a script, no silent change of engine, and proved cleanup before a Worker slot is reused.
- Code that served only the dropped step is removed. The same change updates AGENTS.md and the specs on resident programs, loopback listeners, server registration and release criteria.

## Risks and undo

- The connection protocol and the model list's `tool_mode` may change with a Codex update. Then our server stays off until local-codemode is updated, and `run_code` counts as working only after a check on the new version.
- New models appear only after setup runs again. Commands may see the login environment, not variables set in the terminal.
- Another program of the same user could reach the loopback port. Nothing is read from it unless the App Server owns the connection. A connection the App Server itself shares with another process cannot be told apart.
- Windows may redirect files that Claude Desktop installs, so the first install is done from a terminal.
- Finished edits, commands and MCP actions cannot be undone by removal.

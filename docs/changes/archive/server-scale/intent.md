# Intent: Scale the server registry by live resources, not by a registration count
Status: draft

## Problem

The released Gateway accepts at most 8 effective servers and 62 announced entries per Host start ([gateway §10.2](../../../specs/gateway.md#102-settings-profiles-and-registration)). A user with more servers is refused at start, and the performance measurement of [perf-effect-proof](../../perf-effect-proof/intent.md) cannot go beyond 8 servers (128 tools in its configuration of 16 tools per server; the Gateway has no tool-count cap of its own). The count is not a limit chosen for safety on its own. It is tied to four design choices:

- Every registered server whose `allow` is not `[]` starts in the background at `serve` start ([gateway §10.6](../../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection)): a stdio server as a child process, an HTTP server by a contact. Each such stdio server that starts successfully is a child process the Host session keeps for as long as the Gateway lives (a Codex Gateway can outlive its session).
- Child supervision keeps one fixed slot per effective server, in an array of 8.
- `search_tools` pages through the `tools/list` of every allowed and open server on each request, inside the request-wide budget of 32 downstream sends shared by all servers of the request ([gateway §10.7](../../../specs/gateway.md#107-io-guard-admission-and-budgets)).
- The core relay accepts at most 64 announced entries per run (`codemode-cli` `relay.rs`). The Gateway announces the whole allowed registry plus two reserved discovery pairs before each run, so 62 entries remain.

## Outcome

- The registry accepts up to 64 servers. The finite caps that protect the machine and the session apply to live resources: running server processes and open links, discovery work per request, and announced entries per run.
- A server starts when a request first needs it. At most 8 links are live at once, counting starting ones, so the child processes of a session stay at today's maximum whatever the registry size. A link with a call in flight is never stopped. A link idle for 30 minutes stops; when the cap is reached, the least recently used idle link stops first, but only after at least 60 seconds of idleness, and otherwise the new start waits within the request deadline and then fails with an explicit, retryable error. A server can be marked `keepAlive` in settings so that it is never stopped for idleness or eviction; settings with more `keepAlive` servers than the live cap are refused. When a restart may have lost a server's state, the next result from that server says so.
- Discovery answers from a catalog held in Gateway memory for the session of each server's last `tools/list` result, refreshed on `tools/list_changed`, expiry or failure, with finite total bytes and items, an eviction rule and separation per server. A search no longer contacts every server and keeps the existing request budgets: over a cold or partial catalog it answers at once with what is known and marks its result incomplete. The rest is collected in the background under its own finite collection budget, never charged to a request, and under the same live cap and capacity rule as any start; a server that gets no slot (for example while 8 `keepAlive` links hold every slot) stays missing with its reason, and the collection ends instead of waiting indefinitely. The first H publication publishes what is collected within its deadline, and the Gateway sends a tools change notification when the rest arrives. The catalog only describes tools and never grants a permission.
- A normal idle stop is not a failure: a server stopped for idleness can start again on later use for the life of the Gateway, while the bound on failed starts and the permanent latch for a protocol violation stay. The core run lock and its recovery do not change.
- `run_code` keeps today's meaning for any valid registry: code may search and then call any tool its registration allows, and an explicit `allow` keeps its exact meaning. The relay limit must hold without a registry-wide count, so the core relay's announced cap rises to a finite bound that covers the registration cap and a fixed per-server allow cap, with the announcement inside the relay frame. The `run_code` input does not change, and the Worker, the sandbox and the IPC stay as they are.
- Mode H keeps publishing every allowed, expressible tool; a large registry relies on the Host's own tool search.
- The change ships as v0.2.0, core and Gateway together, after its own release approval. After the release, perf-effect-proof extends its scale sweep beyond 8 servers.

## Affected users and systems

Users with more than 8 MCP servers; the Gateway (settings limits, supervision, links, discovery, the `run_code` announcement), for stdio and HTTP servers alike; possibly the core relay; [gateway](../../../specs/gateway.md) §3, §10.2, §10.4, §10.6, §10.7, §11.3, §11.6, §12 and §13 (its no-cache and start rules); the cross-request cache condition of [product §5](../../../specs/product.md#5-deferred-items-and-release-conditions) and gateway §3; a new release.

## Constraints

- AGENTS.md Boundaries bind unchanged. Every Broker path stays authorized from server registration on. A cached catalog, annotations and tool output never grant or widen a permission. The Worker, the sandbox, MXC isolation and the IPC do not change. Every new limit is finite and its failure is reported, never silently widened.
- Failure isolation stays per server: a slow, failing or hostile server never closes another server's link or latch, and its cost ends within the existing deadlines and budgets, after which requests to healthy servers proceed. Concurrency is not widened: one active request and the shared per-request budgets stay.
- The threat model of the decisions record holds: untrusted MCP servers and tool output are in scope.
- Settings stay version 3 unless a change of form is unavoidable. Existing valid settings keep their meaning.

## Findings (primary sources; details in ignored notes)

- No MCP client or gateway examined caps the number of servers: Claude Code, Codex, VS Code, Docker MCP Gateway, Bifrost, cmcp, Skarn, ContextForge, LiteLLM, Microsoft MCP Gateway and MetaMCP. The only fixed tool cap found is VS Code's 128 tools per request, which is a context limit on the model side.
- They bound live resources instead: lazy or on-demand start (Codex optional stdio servers, Docker), idle shutdown (Claude Code idle timeouts, ContextForge pool eviction), startup and call timeouts, output caps, concurrency and rate limits, and per-server failure isolation (circuit breakers, health checks).
- Discovery scales by search over a catalog instead of listing (Anthropic and OpenAI deferred tool loading, Cloudflare, cmcp, Skarn and Bifrost meta-tools). This is already the shape of mode G.

## Decisions

Owner decisions of 2026-12-20 (UI):

- Solve the limit at its root in a separate change, capping live resources instead of registrations. The perf-effect-proof pilot runs on v0.1.1 with at most 8 servers, and its larger scales follow this change's release.
- A fixed registration cap of 64 servers.
- Live links: 8 at most, never stopping a link with a call in flight, least-recently-used eviction of idle links after a 60-second grace, a 30-minute idle stop and a per-server `keepAlive`. The numbers are fixed, not settings.
- The catalog stays in Gateway memory; persistence across sessions is a later change.
- Cold or partial catalogs: a search answers with what is known, marked incomplete, and the rest is collected in the background; the first H publication publishes what is collected within its deadline and sends a tools change notification when the rest arrives.
- Mode H publishes every allowed tool.
- The core relay's announced cap rises to cover the registration cap, instead of a per-run subset or one entry per server.
- Long-running work (the 40 s and 20 s deadlines, one active request, progress, MCP Tasks) is a separate later change, `long-calls`, because it changes the core's run deadlines and budgets.
- Release as v0.2.0.

## Acceptance criteria

1. Settings with more than 8 servers, within the new cap, load. The cap and every live-resource limit are finite and tested at their boundaries.
2. A session with many registered servers runs no more server processes than the live-link cap, and an idle server stops within the bounded time.
3. A search answers from the catalog without contacting every server. With a cold catalog and more servers than one request budget can list, the first search is marked incomplete and, while a slot can be had, a later search finds the tools of the last server; with 8 `keepAlive` links holding every slot, the catalog stays incomplete with its reason and the collection ends. During background collection, foreground requests keep their admission, send, receive and deadline limits. Catalog refresh on list change, expiry and failure, its total caps and eviction are tested. A catalog entry never authorizes a call.
4. In mode H, the first publication holds the tools collected within its deadline, and after a tools change notification the allowed, expressible tools of the last-registered server are published, while a slot can be had.
5. With more allowed entries than 62, `run_code` can search and call a tool of the last-registered server and is refused a tool outside its registration; announcements stay within the relay limit.
6. A server stopped for idleness starts again more than three times over the Gateway's life; failed starts stay bounded and a protocol violation stays latched; a link with a call in flight is never stopped; with the live cap full, the least recently used idle link past its grace stops, and with none, the start fails within the deadline with a retryable error; `keepAlive` links are never evicted and too many are refused; after a restart that may have lost state, the next result delivered to the Host or the Worker from that server carries the state-loss signal, and background collection does not consume it; an unconfirmed exit keeps its slot until confirmed; a failing server does not close another server's link.
7. Every existing authorization, isolation and Gateway test passes, and the AGENTS.md command checks exit 0 for both workspaces.

## Scope, exclusions, dependencies and permissions

In: the registry limits, lazy start and idle stop, the live-link cap, the discovery catalog, the `run_code` announcement, and the matching spec and tests. Out: catalog persistence across sessions and long-running work (`long-calls`), both later changes; HTTP transport changes beyond these limits, argument-level policy, any change to the Worker, sandbox or IPC, and the measurement itself. Depends on the owner decisions above. Needs owner authority for design approval, implementation, Git publication and the release.

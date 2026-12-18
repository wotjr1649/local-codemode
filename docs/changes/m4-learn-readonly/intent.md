# Intent: M4 Microsoft Learn read-only connection
Status: draft

## Problem

The Gateway reaches only its fixed synthetic server over a child-process pipe. [Product M4](../../specs/product.md) needs one real read-only
MCP server, and M3 closed the synthetic authorization gate. A remote Streamable HTTP leg has none of the protections the pipe
path has by construction, and the SDK defaults conflict with the contracts: rmcp 3.13.0 re-sends an ordinary POST after a session
expiry, defaults its HTTP client to 16 MiB per JSON body (`max_json_response_size`) and per SSE event (the Gateway budget is 1 MiB per request in total), and its reqwest client follows
redirects. The current Gateway lock has no HTTP or TLS client. Without a design the first real connection would inherit those defaults. This is the first M4 change: product M4 (connect one server and run the comparison) is split, and the comparison, including its G column (new fixtures, a core change, a regate), needs later changes.

## Outcome

After approval and Build, and still without any real call, the Gateway can connect in H mode to exactly one registered remote
downstream, `https://learn.microsoft.com/api/mcp`, and nothing else. Its closed request set is `server/discover`, `tools/list`,
`microsoft_docs_search` with exactly `{"query":"System.Byte.MaxValue Field"}` and `microsoft_docs_fetch` with exactly one of three
approved `url` literals. Everything else, including `microsoft_code_sample_search`, is refused by the Broker before any
network traffic. Negotiation, refusals, size and time limits, cancellation, unknown outcomes and no-replay are proved against a reviewed
local fake server only. A live call is a separate later owner authority and stays NO-GO.

## Affected users and systems

`crates/codemode-gateway` (settings, broker, tools, downstream, one new transport module, tests, an in-memory fake server in the tests),
its `Cargo.toml` and `Cargo.lock` (a dependency delta needing trust review), and the contracts listed in the [spec](spec.md).
No core, protocol, Worker, sandbox, root lock, Host setting or Worker image changes, so no regate.

## Constraints

- AGENTS.md boundaries: every Broker path authorized from registration on; annotations, tool output and project content grant nothing;
  no external diagnostic transmission; no VM; Worker has no MCP, network or credentials; no real MCP connection from this change.
- Product §4: 2026-07-28 preferred, era judged by observation. Gateway stays local stdio; only its downstream leg uses HTTP.
- Existing budgets are unchanged: 1 active request, 1 MiB input, output and cumulative receive, 32 downstream messages, 5 s deadline.
- Anonymous only: no credentials, cookies, redirects, alternate host, proxy, experimental option or page-following.
- A new dependency, feature or source is not compiled before the owner approves its static trust review ([workspace §2](../../specs/workspace.md)).
- Owner input 2026-12-16/18: one search object, three fetch literals; sample search out; subscription allowance only.

## Decisions

Owner: "M4 design draft: Microsoft Learn MCP read-only design change, MCP 2026-07-28, search and fetch only, sample search refused,
synthetic verification first; live connection stays NO-GO." Positions taken from the independent audit and folded into the [spec](spec.md) rules,
listed in the [plan](plan.md) *Decided*, and approved with the design: additive settings v2, a compiled origin, the Gateway-owned HTTP/1.1 client over named rustls
crates with bundled roots, an object-rooted schema check, no Gateway provenance key, owner attestation for duplicate registration, `doctor` never connecting, and a fixed
closed header list. This change contains no O/Native/G/H comparison trial.

## Open questions

Two owner decisions remain; the [spec](spec.md) is written under the recommended option of each.

| # | Question | Options (recommended first) |
|---|---|---|
| Q1 | Accept 2025-11-25 on the Learn leg? It narrows the dual-era rule of [product §4](../../specs/product.md#4-mcp-version-principles) and [D-10](../../specs/decisions.md#d-10) for this leg. | **(a) No: 2026-07-28 only; any other era is a refusal before any tool traffic.** The endpoint moved to 2026-07-28 on 2026-12-15, the legacy leg adds session state, `initialize`, GET and DELETE to the closed set, and older-client behavior is undocumented. (b) Yes, a measured subset; needs a larger closed set and a session-expiry design. |
| Q4 | When does the comparison's G column (G `run_code` calling Learn) happen? `run_code` runs only compiled fixtures, so a G call needs three new fixtures, a core change and a regate. | **(a) In a later change; here Learn grants are valid in H profiles only and G cannot call Learn.** (b) Add the fixtures, core change and regate to this change. |

## Acceptance criteria

- Every row of the [spec](spec.md) acceptance table passes with its own evidence against the fake server and scripted peers; a row not run is NOT_RUN.
- The fake server's own request log shows only the closed set, one request per permitted operation, zero retries, zero redirected or cookie-bearing requests.
- No call outside the closed set produces a connection attempt (connection counter 0).
- The three AGENTS.md Gateway commands exit 0, the Native tests stay ignored, and the root lock, core inputs and golden vector hashes compare unchanged.
- The new packages in the Gateway lock equal the owner-approved review list exactly.

## Scope, exclusions, dependencies and permissions

In scope: the closed Learn request set over a Gateway-owned HTTP transport, settings v2 grants, Broker decisions, projection, limits,
unknown outcomes, the in-memory fake and its tests, and the contract edits listed in the spec.

Out of scope: any real endpoint, DNS or TLS contact; the O/Native/G/H comparison trials (later changes, with the G column per Q4); G `run_code` calls to Learn; authentication,
OAuth, `microsoft_code_sample_search`, `subscriptions/listen`, resources, prompts, other servers; a response cache; Host settings;
the core, Worker and `sanitize` (no remote text enters a definition, see the spec).

Needs separate owner authority: design approval (with Q1 and Q4); the dependency review result before `cargo fetch` and again before the first build;
Build; commit and push; and the live connection. This change grants none of them.

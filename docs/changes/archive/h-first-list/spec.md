# Spec: Let the first H tool list collect every server within its bound
Status: draft

Amends [server-scale](../server-scale/spec.md) S3, S5, S6 and acceptance criterion 7, and the matching text of [gateway](../../../specs/gateway.md) §3, §10.4, §10.7 and §12.7. Terms are those of server-scale.

## S1. First-list steps and their budget

The session's first H `tools/list` runs, inside its own admission slot, one collection step for each eligible server without a `ready` entry, in server-ID order, starting the links of the steps ahead as live places allow (unchanged). Each step's sends and received bytes are counted from the step's start against 8 sends and 1 MiB, at the existing send and receive boundaries of the list's own request scope; a step over either ends its own entry as `failed` with `ResourceLimitExceeded`, and the list goes on with the next server. Because the steps stay in the list's scope, the list's admission, a Host cancel the guard accepted, the session end and the collection deadline stop every send at those boundaries as today ([§12.9](../../../specs/gateway.md)). A step's window counts only its own server's link: when a step ends, that link leaves the list's request scope, and its later messages (a notification from a `keepAlive` link, say) are handled as those of a link no request is using (unchanged), so traffic of an earlier step's link never charges a later step. The list's 32-send and 1 MiB totals do not apply to collection, and the list no longer checks for remaining sends before a step. Collection sends are not use of a link (unchanged).

## S2. Capacity in the first list

A step whose link has no live place starts it as a request start does (server-scale S3): it may stop one idle link whose 60 s grace has passed, and otherwise waits for a place for at most 10 s, never past the list's 30 s collection bound. A step that gets no place leaves its entry `failed` with `Busy`. A start of a step ahead that finds no place only defers that start to the step itself. Background steps keep not waiting (server-scale S3, S5).

## S3. Links opened by collection

Collection cleanup applies to every link a collection start opened (a background step or the first list) and no request used since, whichever step lists it: the first list stops such a link after its step, unless it has `keepAlive`. A background step that gets admission after its server's entry became `ready` from a listing that began after its own start ends without listing and without cleanup of its own.

## S4. End of collection and unchanged behaviour

The list stops collecting when every eligible server has had its step or 30 s from processing start have passed, and publishes what is `ready` within its 40 s deadline (unchanged); servers it did not reach and `Busy` entries are the sweeps' work. A Host request that waits behind the first list in admission gets `Busy` after its 5 s wait, as today. Unchanged: later lists, `search_tools`, `get_tool_definition`, background sweeps and steps, the live cap, idle stop and eviction, catalog limits and invalidation, notifications, and the record schema; the record still counts the first list's omissions under its request (each failing or pending server once, by its code).

## S5. Acceptance tests

| Criterion | Test | Bound |
| --- | --- | --- |
| All servers in the first list | lib: 64 scripted stdio servers, cold catalog: the first H list publishes 128 tools | 30 s collection bound (paused clock) |
| Per-step budget | lib: a step's 9th send (a listing that needs 9 pages, and an HTTP resume GET counted in the step's 8) and a step's 1 MiB + 1 received byte fail only that entry; the list's request totals are not tripped | 8 sends, 1 MiB per step |
| Window isolation | lib: after keepAlive server `a`'s step, `a` sends a 600 KiB notification during `b`'s step while `b` returns a 600 KiB listing: `b` is `ready`, and `a`'s notification is handled as an idle link's | 1 MiB per step |
| Authority | lib: a Host cancel accepted by the guard while a step's send is queued stops that send; the session end stops the collection | existing boundaries |
| Capacity | lib: 8 `keepAlive` links hold every place: the first list ends by its bound, the rest `failed` `Busy` or `pending` | 30 s |
| Handoff | lib: 7 `keepAlive` links ready, a background step has opened non-keepAlive `h` and waits for admission while the first list holds it: the list lists `h`, stops it after the step, and later fast servers get places; the background step then ends without listing | 30 s |
| Admission | lib: a Host request arriving during the first list's collection gets `Busy` after 5 s | 5 s |
| Regression | Gateway workspace fmt, clippy -D warnings, test | exit 0 |
| Host | owner-authorized Claude Code H smoke, 64 synthetic servers: s64's tools in the first list | 900 s session |

## S6. Contract text

- server-scale S6: replace "Each step is charged to the list's own request budget ... binds background steps. Before a step the list checks that at least 8 sends remain and otherwise leaves the remaining servers to the background sweeps; an actual excess of the request budget ends the list with its explicit error as today." with S1 to S3 above.
- server-scale S3: "A collection step does not wait (S5)." becomes "A background collection step does not wait (S5); a step of the session's first H list waits as a request start, within the list's 30 s collection bound (S6)."
- server-scale acceptance 7: "with fast servers whose listings together exceed 32 sends or 1 MiB its sends and received bytes stay within the request budget (servers beyond it are left to the sweeps, an actual excess ends the list with the explicit error)" becomes "with 64 fast servers it holds every server, each step within its own 8 sends and 1 MiB".
- gateway §3 Charging: the first list's pages are charged per step (8 sends, 1 MiB) under the list's request scope, outside the request's totals.
- gateway §10.4, §10.7 and §12.7: the same change where they describe the first list's steps, budget, waiting and cleanup.

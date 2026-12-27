# Spec: Fewer requests in run_code
Status: draft

## S1. The description

Both MCP revisions and both Hosts get this single line in mode G (684 ASCII bytes, with no trailing newline). It is the 281-byte v0.6.3 prefix ending in a space, followed by the 403-byte V3 entry in `text-trial/trial2-tools/variants.json`.

```text
Runs JavaScript over the registered MCP servers' tools; returns the last expression (no top-level return). await tools.call(server_id, tool_id, args) gives {content, structuredContent, isError}; isError is not thrown. await tools.search('word') gives {structuredContent: {items}}. Each run costs a model turn, so do the whole task in as few runs as you can. When the task names the server and tool, call it without searching first. At most 128 calls a run: they run in parallel, or await them one after another in the same run when order matters. Return your answer and a short sample, not all data, in the same run. Await ordered calls in one script and stop on isError or rejection.
```

Update [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode) and add D-37 (next free number at merge) to [decisions](../../../specs/decisions.md). Record the owner's choice, the trial scope and accepted Claude Code cost, and that V3 amends D-35 (2). The product change is confined to the mode G description. Instructions, schema, `_meta`, mode H, dispatch, authorization, validation and results retain their existing contracts.

## S2. What the guidance means

| Wording | Existing contract |
|---|---|
| Last expression, `await` and search items | Top-level `await` works. The final value is used, and top-level `return` is invalid. Search resolves with `structuredContent.items` on success and keeps its existing cursor, hint and incomplete rules. [run-code §3](../../../specs/run-code.md#3-worker-js-surface-rquickjs), [gateway §10.4](../../../specs/gateway.md#104-tools-per-mode) |
| At most 128 calls, in parallel | 128 sent calls per run, including discovery and calls the Broker refuses. The 129th ends the run with `tool_calls`. At most eight are open, and further calls wait. A `parallel: false` link processes one operation at a time. Run deadlines, CPU and byte limits still apply. [IPC §3](../../../specs/ipc-protocol.md#3-p0-limits), [gateway §10.6](../../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection) |
| Await ordered calls and stop on error | Await each call before issuing the next and check a fulfilled result for `isError: true`. Results include `structuredContent` and `isError` only when those fields are present in the reply. Broker refusal, RPC failure and unknown outcome reject. The script controls whether it issues another call and stops on either failure. [gateway §11.5](../../../specs/gateway.md#115-worker-js-surface-and-result-conversion) |
| Call a named server and tool without searching first | Direct calls need no prior catalog listing and still go through authorization, argument size and transport checks. A non-object argument is refused before sending. The Gateway sends an admitted argument object as supplied, without checking its fields against the tool schema. The server decides whether it succeeds, returns a tool error or returns an RPC error. When the required arguments are unknown, use `tools.describe` to read the schema. [gateway §10.5](../../../specs/gateway.md#105-broker-decision), [§11.5](../../../specs/gateway.md#115-worker-js-surface-and-result-conversion), [§12.7](../../../specs/gateway.md#127-catalog-projection-and-metadata) |

Fewer turns and a short returned sample are model guidance. The trial measured neither a bound on the number of model turns nor error recovery by the model.

## Acceptance

Change `run_code_description_is_the_spec_text` first to pin exact bytes and length (465 → 684). Keep its schema and benchmark-word assertions. The fixed Gateway description is separate from the 1,024-character cap for downstream titles and descriptions. No size limit is raised.

The only description-bearing golden vectors are `2025-11-25/g-discovery.json`, `2025-11-25/g-no-servers.json` and `2026-07-28/g-list-downstream-error.json` under `crates/codemode-gateway/tests/vectors/`. Review byte diffs and approve each changed hash, including version-bearing vectors and HTTP requests, and update the vector README's pins. Check full equality in both Hosts' smoke wherever the complete definition is exposed.

In both READMEs give the expected Codex definition size of 1,314 bytes (about 1.3 KB, roughly 310 tokens at the AC10 estimate of `473/2022` tokens per byte, rounded to tens). For Claude Code, the trial loading check showed +59 tokens over V0, giving a provisional estimate of about 310 from the current estimate of about 250. Verify the figures with the candidate's model-free loading check and confirm them in release smoke.

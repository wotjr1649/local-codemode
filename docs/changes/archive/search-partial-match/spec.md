# Spec: Partial matches in tool search
Status: draft

## Goal

A `tools.search` whose words no allowed tool holds all of returns, instead of nothing, the few tools that hold the most of them, marked as a partial answer; every other search answers as in v0.6.2, byte for byte ([intent](intent.md)).

## Rules

Terms: a query's words are as today (lowercased, split at Unicode whitespace); its distinct words are those words without repeats, n of them. A tool's count is the number of distinct words that are a substring of at least one of its four fields (server ID, tool_id, sanitized title, sanitized description, each lowercased), as today's match tests each word. Only tools that are allowed and in `ready` catalog entries are counted, as today.

### S1. The best partial match, its order and paging

- **When.** Only where v0.6.2 adds the no-hit hint: n ≥ 1, no tool has count n, and no `incomplete` member. Every other search is unchanged.
- **Which tools.** Let m be the highest count. When m ≥ 1 and at most 20 tools (one page, `PAGE`) have count m, the items are those tools; otherwise the answer is today's: no item and the no-hit hint.
- **Order.** As today: by server ID, then by tool_id within a server. All items have the same count, so no ranking is added and none is shown.
- **Paging.** A partial answer is one page and has no `next_cursor`. The cursor rule is unchanged: a cursor is an offset into the recomputed set, and every cursor is past a partial set of at most 20, so it is refused with today's `InvalidRequest` and message, as for any set that shrank between pages.
- **Why.** The tie class of the most words is the smallest rule that answers the recorded miss (one word naming data, the others naming the tool) and adds no ordering. Distinct words: a repeated word is the same word and must not outweigh another. Ranking every tool with count ≥ 1 would return weak matches with strong ones and need a new order and paging; "every tool" is what `''` already gives.

### S2. The mark, and what stays of the no-hit hint

- A partial answer carries `"hint": P`, where P, exactly (76 ASCII characters):

```text
No tool has every word of the query; these tools have the most of its words.
```

- The no-hit hint H of fewer-retries S3 stays, unchanged, for a search with words, no `incomplete` member and no partial answer (m = 0, or more than 20 tools tied).
- **Why.** Without a mark a partial item looks like a full match. P only says that the answer is partial; it does not tell the model what to do, and the model may still call a tool that lacks what one word asked for. P costs about 27 tokens in Claude Code and 16 in Codex (estimate, scaled from H's), only in a partial result; a full match pays nothing. P names no word, count or tool, so it carries no catalog text. The member name `hint` and the result shape `{items, next_cursor?, incomplete?, hint?}` stay.

### S3. The `incomplete` member

A search with an `incomplete` member answers as today: the full matches of the ready servers, or no item, with no hint and no partial answer. Why: a server that is pending or unavailable may hold the full match; a partial answer from the others could lead to the wrong tool and would switch to the full match once that server is ready, while `incomplete` already tells the model the search was not whole. Residual: `incomplete` is not only a cold-start state. A server whose link was closed for the process stays `failed` (`ServerUnavailable`) and is not tried again, and a server waiting for a live place while `keepAlive` links hold every place stays `Busy` ([§12.7](../../../specs/gateway.md#127-catalog-projection-and-metadata), [§10.6](../../../specs/gateway.md#106-synthetic-server-child-supervision-and-the-downstream-connection)). While one registered server stays so, every search of that process carries `incomplete`, and partial answers are off for that process: a missed word costs a request as in v0.6.2. This is accepted to keep the rule simple and never to prefer a partial answer over a full match that a missing server may hold.

### S4. A weak match

A short common word (one letter, say) can give many tools the highest count. The answer is bounded by S1: at most 20 items, each with today's item size (description and title at most 1,024 characters, `ts` at most its search form), which is no more than the first page of `''`, the search H itself suggests. More than 20 tied tools give H, as today. A weak partial answer of up to 20 items costs one page where today it cost H; the model reads the items or searches again, as after H. No new limit and no minimum word length, which would change what a query means.

### S5. CPU

Counting needs each distinct word tested against every tool, where today's `all` stops at the first missing word. The bound is the same product as today's worst case (a query whose words every tool holds, which tests them all): at most 128 words (256 characters) times the catalog's text (at most 8,192 tools, 16 MiB, [gateway §12.7](../../../specs/gateway.md#127-catalog-projection-and-metadata)). Distinct words make a repeated word cost once, which today it does not. The search keeps its candidates (tools with count ≥ 1) as today's `''` keeps every tool. The request deadline bounds the rest. No new limit.

### S6. Security

The partial set is a subset of the allowed tools in `ready` entries, that is of what `''` returns, with the same sanitized fields and item form. A tool that is not allowed is never counted, so it cannot change which tools are returned or whether H or P is given; the denial table of gateway §10.4 holds as written ("The tool is absent from the items; no other signal"). P and H are fixed texts. The search still reads the catalog only and sends nothing.

### S7. Left out

- Partial answers with `incomplete` (S3), ranking across counts, every tool with count ≥ 1 (S1), stemming, fuzzy or word-boundary matching, a minimum word length (S4).
- A change of the `run_code` description: the search's call form and answer shape are unchanged, so nothing new needs saying.
- Mode H and `tools.describe`.

## Acceptance criteria and assertions

Each a test in `tools.rs` against synthetic tools (no word or name of a measured task), written first; AC1 to AC3, AC5, AC7 and AC8 fail on v0.6.2, and AC4 and AC6 pin what stays. Each also asserts that the search sent nothing and that the text block is the same JSON.

- **AC1 partial answer.** Tools `dataset` (description "Rows of a table.") and `echo`; query `dataset zz9` gives `{"hint": P, "items": [dataset]}`.
- **AC2 most words, ties in order.** Two servers; one tool holds `rows` and `table`, another only `rows`: `rows table zz9` gives the first only; `rows zz9` gives both, by server ID then tool_id.
- **AC3 distinct words.** Tools `echo` and `zz9`: `echo echo zz9` gives both (each holds one of two distinct words).
- **AC4 unchanged answers.** A query some tool matches in full, a one-word query with no hit, a query of two words that no tool holds (`zz8 zz9`, giving `{"hint": H, "items": []}`), `''` and `' '` give exactly v0.6.2's structured content and text; with a server `pending`, a query that a ready tool matches in part gives `{"incomplete": {...}, "items": []}` with no hint.
- **AC5 bound.** 20 tools tied give 20 items, P and no `next_cursor`; 21 tied give `{"hint": H, "items": []}`.
- **AC6 cursor.** A partial query with cursor `"20"` is refused with `InvalidRequest` and `SEARCH_USAGE`.
- **AC7 only allowed tools.** A tool that is not allowed and holds every word does not count: an allowed tool with fewer words is returned with P, and no item names the other.
- **AC8 changed expectation.** In `search_matches_server_id_and_every_word`, `s1 nothing` now gives s1's two tools with P (the server ID is a word); the other cases stay.

Golden vectors: none of their search steps changes (each query has one word or a full match: `echo`, `RETURNS`, `title-MATCH`, `plain`, `''`, `synth echo`, the 256-character `e` query); `g-no-servers` keeps H. Only the version-bearing vectors and their README hashes change with 0.6.3, as in the v0.6.2 version commit, each new hash approved by the owner. The `run_code` description and its hashes are unchanged. `modes.rs` (`e`, no servers) and `run_code.rs` (`synth o`, a full match with `incomplete`) stay.

## Contracts changed

[gateway §10.4](../../../specs/gateway.md#104-tools-per-mode), the sentence on the hint, replaced by:

> A search whose query has at least one word, that matches no tool and has no `incomplete` member, returns instead the tools that hold the most distinct words of the query (each counted once, found as above) when at least one such word is found and at most 20 tools hold that many: those tools, in the same order, on one page with no `next_cursor` (any cursor is past it), and the `hint` member "No tool has every word of the query; these tools have the most of its words." Otherwise it returns no item and adds the `hint` member "No tool has every word of the query: search fewer or other words, or '' for every tool." Only allowed tools in `ready` entries are counted.

A [decisions](../../../specs/decisions.md) row, D-36 (text in the [plan](plan.md)); README.md and README.ko.md each gain an "Upgrading to v0.6.3" line.

## Preservation

Every search that today matches a tool, has no word, or has an `incomplete` member; H and its condition outside the partial case; the refusals and their message; the item form, page size, order and cursor rule; reading the catalog only; the denial table; mode H; the `run_code` description and instructions.

# Golden vectors of the M4 Learn leg (m4-learn-readonly)

Status: draft, not yet approved. The owner approves the SHA-256 of every file below before any test reads one; the
approved list then lives in `tests/learn.rs` and is checked before the first read. Synthetic content only: nothing here
is copied from a Microsoft page, and no personal or machine data is in any file. `example.invalid` is the reserved
non-resolving test domain. Files are byte-exact (`-text`): CRLF stays CRLF.

## request/

The six requests of the canonical session, exactly as the Gateway sends them (head and body), in the order they are
sent: `server/discover`, `tools/list`, the search call, then the three fetch calls. JSON-RPC ids and `progressToken`s
are the ones the SDK assigns in that order, so a test compares the fake's request log with these files after running
that same session. The `clientInfo` version is the package version: a version bump changes these files on purpose.
They were captured from the code (the `Request::bytes` head and the released line) through one run of that session
against an in-memory fake, twice, byte-identical; none was typed by hand.

## rpc/, sse/, head/ (what the fake says)

- `rpc/*.json`: one JSON-RPC message, no trailing newline. Results are the SDK's own serialization of synthetic values
  (keys therefore sorted), changed only where a row needs a fault (a hostile description, a missing tool, ...). They
  come from the same one-off run as `request/`; the generator was not kept.
- `sse/*.txt`: a complete `text/event-stream` body.
- `head/*.http`: a status line and headers ending with the blank line. `status-*` heads carry `Content-Length: 0` and
  stand alone; the others are followed by a body.
- Placeholders, filled by `tests/support/learn_fake.rs` and nothing else: `"@id"` (with quotes) is the JSON id of the
  request being answered, `@len` is the body length, `"@origin"` is the Gateway's origin `_meta` key.

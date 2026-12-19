# Session vectors (P4b)

Request vectors of the legacy session leg, captured byte-exact from the Gateway's own requests (head, blank line, body; CRLF;
`Content-Length` of the body; the files are `-text` in `.gitattributes`). They are owner-approved as a set: the session fake
(`tests/support/session_fake.rs`) holds the SHA-256 of every file and refuses to read any of them when one differs, is
missing or is unlisted. The session ID in them is the synthetic canary `sess-canary-7c41d9e2`; no real server is involved.

| File | What it is |
| --- | --- |
| request/1-initialize.http | the `initialize` POST: no `MCP-Protocol-Version`, no `Mcp-Session-Id`, no `Mcp-Method` |
| request/2-initialized-2025-11-25.http | `notifications/initialized` on 2025-11-25: version header, then session ID |
| request/3-call-2025-11-25.http | a `tools/call` on 2025-11-25: version header, session ID, no `Mcp-Method` or `Mcp-Name` |
| request/4-resume-get-2025-11-25.http | the resume GET: `Accept: text/event-stream`, version, session, `Last-Event-ID`, no body |
| request/5-list-2025-06-18-no-session.http | a `tools/list` on 2025-06-18 with no session assigned: version header only |
| request/6-initialized-2025-03-26.http | `notifications/initialized` on 2025-03-26: session ID and no version header |
| request/7-call-2025-03-26.http | a `tools/call` on 2025-03-26: session ID and no version header |

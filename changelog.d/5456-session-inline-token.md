---
kind: added
---
`session_open {mcp: {inline_token: true}}` returns the session's MCP token itself in `mcp.token`, for a client that can't read the token file. Off by default; the value never reaches the audit log or the stored session.

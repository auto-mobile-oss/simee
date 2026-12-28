---
kind: added
---
`session_token {session, toolsets?, tools_disabled?, ttl_s?}` (`simee session-token`) makes another MCP token for a session opened with `mcp`, with the same tools as its first token or fewer. It ends with the session, after `ttl_s`, or when a `session_open` retried by its `request_id` replaces the first token.

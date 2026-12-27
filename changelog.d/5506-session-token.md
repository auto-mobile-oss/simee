---
kind: added
---
`session_token {session, toolsets?, tools_disabled?, ttl_s?}` (`simee session-token`) makes another MCP token for a session opened with `mcp`, with the same tools as its first token or fewer. It ends with the session or after `ttl_s`.

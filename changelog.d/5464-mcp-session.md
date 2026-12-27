---
kind: added
---
`simee mcp --session <id>` binds a stdio MCP server to one open broker session: calls that name no `device` or `owner` get the session's, any other is refused, and the session is heartbeated while the server runs.

---
kind: added
---
`simee serve --mcp-http ADDR` serves the JSON socket and MCP over HTTP from one process, with the bind, TLS, token and policy flags of `simee mcp --http`. `session_open {mcp: {}}` on the socket returns the session's own MCP endpoint, and `session_close` ends it.

---
kind: changed
---
An ended session's MCP token still gets `401`, and for 10 minutes the answer says why: `error_detail` has `session_ended`, and `WWW-Authenticate` a description. A session's token (`session_open {mcp}`) is refused when it names another `owner`.

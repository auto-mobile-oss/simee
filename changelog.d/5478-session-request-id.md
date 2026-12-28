---
kind: added
---
`session_open` takes a `request_id` of the client's, a random UUID: a retry after a lost reply returns the session the first call opened instead of a second one, also after a server restart (#5478). `reissue: true` returns that session, with a new scoped MCP token if it has one, and never opens another. `session_status` reads one session by its id or its `request_id`.

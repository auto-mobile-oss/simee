---
kind: changed
---
A broker session lasts while it is used, as AutoMobile's does, instead of for a fixed `ttl_s` (#5119). It is released 2 minutes after its last call ends, never during one, and about 10 s after its client's last heartbeat. `session_heartbeat` is new; `simee mcp` and the Python client send it every 2 s. A one-shot CLI session has no heartbeat and can ask for up to 60 idle minutes: `simee session-open <requirements> --idle-s 1800`. `session_open` no longer takes `ttl_s` or answers `expires_at_ms`: it answers `liveness`, and an ended session says why in `close_reason`. A session-scoped MCP token's calls now carry the session's owner, and the token lasts as long as the session.

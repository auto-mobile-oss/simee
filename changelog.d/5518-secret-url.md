---
kind: added
---
`open_url`, `intent` and `content` take `secret: true` for a URL that carries a secret in its path: the MCP
audit log, recordings and the navigation graph keep only its scheme and host (#5518). `simee open-url --secret`
and `simee intent --secret` too.

---
kind: fixed
---
`network_flows`, `network_har` and `network_replay` undo Brotli bodies, as they do gzip and deflate (#4858). iOS and Chrome ask servers for Brotli, so most text bodies used to show as base64.

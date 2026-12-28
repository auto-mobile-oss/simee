---
kind: added
---
`network_stats` sums a device's logged requests by host and endpoint: counts, error rate, and median and 95th percentile times. `network_flows` filters by `method`, `status`, `min_ms` and `limit`, and MCP clients can subscribe to only the failed or slow requests (#4782).

---
kind: added
---
`network_flows` (#4193): `page: true` answers `{flows, first_seq, next_seq, dropped}` and says `seq_status` `dropped` or `not_yet` for a seq the 500-flow log does not hold, and `host` and `process` keep only that host (and its subdomains) or process. `Access-Control-Allow-Credentials` is no longer redacted, and the "turn on network_inspect" hints no longer appear while inspection is on.

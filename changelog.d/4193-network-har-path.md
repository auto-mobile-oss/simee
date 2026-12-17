---
kind: changed
---
`network_har` (#4193) refuses a relative `path` (it wrote into the server's working directory) and, like `network_flows`, needs `reveal: true` with `bodies: true`.

---
kind: fixed
---
`network_inspect` answers the CA's `label` and its whole `subject`, as `inspect_ca` does, and refuses `trust` on iOS instead of ignoring it. `network_replay` answers the flow it was logged as (`new_flow`), which is marked with `replay_of`. `cellular` answers the `rssi` it set (#4228).

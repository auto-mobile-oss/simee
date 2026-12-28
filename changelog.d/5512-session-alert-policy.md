---
kind: added
---
`session_open` takes `system_alert_policy` `{mode, match?}`: it applies while the session is open, also after a server restart, and ends with the session, so the next one on the device starts with none (#5512). A policy set on a session's device with its `lease.owner` is the session's too.

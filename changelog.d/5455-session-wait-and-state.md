---
kind: added
---
`session_open {admission: "wait"}` queues for a device in arrival order until `timeout_s` instead of refusing, and `requirements.state` restores a snapshot, or on iOS a clone of a golden, before the session is returned.

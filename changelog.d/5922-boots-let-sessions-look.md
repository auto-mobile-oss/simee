---
kind: fixed
---
Queued boots no longer overtake a `session_open {admission: "wait"}` that waits for the host's room to have a device made: a boot behind it that finds room lets it look first, for 10 s at most. A session that waits for a held device only still holds back no boot (#5922).

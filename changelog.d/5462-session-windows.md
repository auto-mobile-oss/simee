---
kind: added
---
When a broker session is released can be set per server (`simee serve --session-windows idle_s=60,owner_gone_s=20`, `SIMEE_SESSION_WINDOWS`, or `[sessions]` in the host config) and shortened per session (`session_open {idle_s, owner_gone_s}`); `liveness` says `owner_gone_s` (#5462). The defaults are as before, and `idle_s` now goes down to 10.

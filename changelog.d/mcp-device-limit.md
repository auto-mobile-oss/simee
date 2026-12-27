---
kind: changed
---
`simee mcp`: a client's device limit now also covers sessions, pools and plans. A client limited to some devices can open, close or keep alive sessions, run, change or delete pools, and cancel plans only when every device in them is its own. It can read `farm_ceiling` and `perf_retention` but no longer set them. `sessions`, `pools`, `device_incidents`, `golden_list` and `plan_runs` show only its devices, performance records, memory artifacts and goldens are judged by their device too, and tools that reach any device without `device` ask it to name one. A token from `session_open {mcp}` starts from the policy of the client that opened the session, not the server's default. Clients without a limit see no change (docs/mcp-safety.md).

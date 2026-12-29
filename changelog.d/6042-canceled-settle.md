---
kind: fixed
---
A canceled `golden_ensure`, `boot`, `boot_many` or `session_open` that is waiting for its device to settle stops at the next settle sample: it shuts down the boot it started, frees the golden build lock and answers `canceled` with the timings so far. An MCP client that goes (its stdio streams or its HTTP connection) cancels them too. A device another owner has leased since is left running, and the error says so.

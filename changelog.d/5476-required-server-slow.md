---
kind: fixed
---
With `SIMEE_REQUIRE_SERVER=1` a command waits up to 10 s for the server's first answer. It gave up after 1 s, so a command failed when the machine was busy (#5476).

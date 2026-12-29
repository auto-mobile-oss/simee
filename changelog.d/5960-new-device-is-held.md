---
kind: fixed
---
A `session_open` no longer takes the device another open has just made and not leased yet. Such a device counts as held, so with room each open gets a device of its own, and without room the second is refused with `device_cap` instead of `host_hold`. `requirement_resolve` shows it as held (#5960).

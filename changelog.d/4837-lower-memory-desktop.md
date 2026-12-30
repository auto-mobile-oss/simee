---
kind: added
---
Desktop, Android without KVM (#4837): the Boot button asks whether a second device should start with some 440 MiB less memory and slower
app starts, as `simee boot` does on a terminal. Closing the question starts nothing, and `SIMEE_LOWER_MEMORY` or `lower_memory` in `host.toml` set to `yes` or `no` answers it for good.

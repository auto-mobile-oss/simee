---
kind: added
---
Android without KVM (#4837): `simee boot` and `boot-many` ask on a terminal whether to start a second device with some 440 MiB less memory and slower
app starts. Scripts and CI are never asked: `--lower-memory`, `SIMEE_LOWER_MEMORY` or `lower_memory` in `host.toml` sets it, and the output says what a start took. The API's `boot` and `boot_many` take `lower_memory`.

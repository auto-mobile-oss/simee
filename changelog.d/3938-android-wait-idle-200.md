---
kind: changed
---
`wait_idle` on Android (#3938): `quiet_ms` defaults to 200, not 300, so each step that waits for a still screen
ends about 100 ms sooner. Its stock path and iOS keep 300, and a call that gives `quiet_ms` is unchanged.

---
kind: fixed
---
`fault` (#2514): `memory_pressure` returns once the memory is held (it timed out after 30 s with the memory held);
`inactive` unplugs the battery first, so the app really is inactive, and says so with a `note` when Android keeps it
active; `package_hide` runs as root where the device gives it, since Android 16 refuses adb's own user; and `trim_memory`
at a level the app already has answers `already: true` instead of an error.

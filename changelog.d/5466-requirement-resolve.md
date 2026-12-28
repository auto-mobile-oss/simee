---
kind: added
---
`requirement_resolve` and `simee requirement-resolve` say what `session_open` would do with a requirement: the matching
devices, the one it would take or create, or its refusal, without booting, creating, installing or leasing (#5466). On
Android `os` accepts `{api_level}` and `{api_level_min}`, which creates the lowest installed image that satisfies it, and
the receipt has the device's `api_level`.

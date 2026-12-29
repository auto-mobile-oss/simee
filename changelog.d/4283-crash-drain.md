---
kind: added
---
`crash_reports {wait_ms}` waits, up to 60 s, for the reports of processes that just crashed and answers `{reports, pending, unreported}`, naming each process still without one (#4283). macOS files a simulator app's report many seconds after the crash; call it before `session_close`.

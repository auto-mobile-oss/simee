---
kind: changed
---
Closing a broker session that already ended answers how it ended, with `already_closed: true`, instead of an error, and `sessions {session: <id>}` returns one session, open or ended (#5467). `session_close` says why a device isn't clean in `reset_reason`: `no_baseline`, `baseline_mismatch`, `reset_failed`, `reset_incomplete`, `device_gone` or `remote` (#5517). `session_open` takes a `label` and an `owner` to find a session by, and `sessions` filters on `label` (`ci-*` for a prefix), `owner`, `state` and `device` (#5516). When a client names an `owner`, the calls in its session still carry `lease.owner`.

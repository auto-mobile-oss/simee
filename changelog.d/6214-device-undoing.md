---
kind: changed
---
A call refused because the undo of a canceled call still has the device fails with the code `device_undoing` (class `device`, retryable) and a `retry_after_ms`, no longer with `device_owned_by_other`: nobody owns the device, and the same call works a few seconds later. The text after the code is unchanged. `session_open` says so too where it said `device_cap`, and so do `requirement_resolve` and `pool_delete`; its text still ends in `(retryable, retry_after_ms ...)`, by which released JUnit runners wait. The JUnit runner now reads `error_detail` first. The Python client raises `RetryableError` for it and the Go client's `Leased()` is false. A client that also talks to older servers: docs/clients.md, "A device that is being undone". (#6214)

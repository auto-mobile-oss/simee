---
kind: changed
---
More calls simee refuses for their parameters no longer wake a parked device (#4541, #4672). On Android: `db_list`, `db_tables`, `db_query`, `db_exec`, `logs_watch`, `failures_watch`, `cert_install`, `cert_remove`, `ls`, `read`, `write`, `rm`, `du`, `clear_container` (a path outside an app's container, a write to the container itself or an APK, `pm_clear` outside a whole data dir, `write` with neither `text` nor `base64`), `port_reverse`, `fold`, `vehicle`'s `value`, `clone`, `wear`, `window_mode` and `button`. On iOS: the same `db_*`, `logs_watch`, `cert_*`, `clone`, `read`, `write`, `rm` and `clear_container`. Each is read by the function its handler reads, so the error is the one a device that isn't parked gives.

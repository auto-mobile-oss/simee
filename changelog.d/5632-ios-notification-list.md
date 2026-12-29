---
kind: changed
---
iOS: `notifications` and `notification {action: find}` read what the simulator keeps as delivered instead of opening Notification Center, so a locked device is listed too (#5632, #5633). `time` and `stacked` are gone from their answers, where `posted_ms` says when, and `app` is the app's own name instead of the capitals the row shows. `notifications` with `source: screen` answers the drawn rows as before, and `source` in the answer says which it is.

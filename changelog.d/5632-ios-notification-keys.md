---
kind: added
---
iOS: each listed notification has a `key`, its `bundle_id` and when it was posted. `notification` takes that `key` and acts on the right one of two that read the same, or refuses when nothing tells them apart. `notification {action: wait}` and `notifications_watch` work on iOS too (#5632, #5630).

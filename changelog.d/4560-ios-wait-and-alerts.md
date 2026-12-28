---
kind: added
---
iOS `tap` and `act` take `wait_settled`, and `tap`, `swipe` and `act` answer system alerts by
`system_alerts` or the device's `system_alert_policy`, as on Android (#4560). `system_alert` reads and
presses an iOS alert. `retry_if_no_change` is accepted on iOS and never repeats the tap, as in
AutoMobile; the answer's `retry` says it was skipped. `plan_run` waits for a settled screen after an
iOS tap, up to 1 s (1.5 s while only text ticks); `wait_settled: false` skips it.

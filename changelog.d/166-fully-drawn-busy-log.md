---
kind: fixed
---
Android `startup_time {fully_drawn: true}` finds an app's "Fully drawn" report on a device that logs a lot: it read only the last 500 lines of the whole log, and an app that logs more than that as it starts was counted as `missing` (#166).

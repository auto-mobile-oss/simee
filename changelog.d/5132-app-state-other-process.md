---
kind: fixed
---
Android `app_state`, `wait_for_app_state`, `background_app` and `crash_app` find an app whose process is named `<package>:something` (#5132), and never call an app in front `terminated`.

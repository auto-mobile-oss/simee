---
kind: changed
---
`host_app` doesn't read and hash an APK again that hasn't changed since the last run, so each start is shorter by the time that takes, which grows with the size of the APK (#6010).

---
kind: changed
---
`host_app` doesn't read and hash an APK again that hasn't changed since the last run, so each start is shorter by the time that takes: about 40 ms for 40 MB on a Mac, more on a CPU without SHA-256 instructions (#6010).

---
kind: fixed
---
Android `launch` answers an error with the exception when the app crashed as it started, and a warning when it has no process left (#5128): it answered success with a null `pid`.

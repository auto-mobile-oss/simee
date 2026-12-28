---
kind: fixed
---
`uninstall` without `user` no longer answers `already` when a user whose name contains `}` still has the app, and fails when `pm list users` prints a row it can't read (#4611). A `not installed for N` answer counts only for the user that was asked about. A UI server start retries an adb error while reading its log until its deadline (#4599).

---
kind: added
---
`host_app` on a Mac: an app's native library can end a thread with `pthread_exit`, whose cleanup blocks run, and use more of the wide-character functions, `setitimer` and `tmpfile` (#5573).

---
kind: fixed
---
A session opens for an iOS app whose executable is over 512 MiB (#5636). `session_open` used to refuse it with "can't read its executable", as `install {if_changed}` did, and `app_info` called it unsigned. The executable is now read in pieces, so there is no size limit and memory use stays the same for any app. When an executable can't be read, the error says why.

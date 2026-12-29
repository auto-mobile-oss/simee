---
kind: added
---
`host_app` on Linux (#5912): an app's own library that opens the phone's fonts by their paths (`/system/fonts/Roboto-Regular.ttf`, `/system/etc/fonts.xml`) with `open`, `openat`, `fopen`, `freopen`, `stat`, `lstat`, `fstatat` or `access` now reads the files of the folder the program names, as on a Mac. Only a name directly below `/system/fonts/` is answered that way; every other path goes to the host's function unchanged. On both hosts `/system/fonts/..` and `/system/fonts/.` are no longer taken for fonts.

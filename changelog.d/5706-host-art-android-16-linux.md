---
kind: changed
---
`host_test` and `host_app` on Linux x86_64 run Android 16 (API 36) on simee's own host ART, as an Apple silicon Mac does, in place of R8's prebuilt Android 15 runtime: a 29 MB download in place of 979 MB, and an API 36 x86_64 system image and layoutlib 16.0.1 for the framework. The Linux archive has no `dex2oat` yet, so there is no boot image there (#5706).

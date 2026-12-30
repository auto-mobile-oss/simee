---
kind: changed
---
`host_test` and `host_app` on Linux x86_64 run Android 16 (API 36) on simee's own host ART, as an Apple silicon Mac does, in place of R8's prebuilt Android 15 runtime: a 34 MB download in place of 979 MB (host-art's release `art-16.0.0_r4-4`), and an API 36 x86_64 system image and layoutlib 16.0.1 for the framework. `host_app` makes a boot image of the framework on Linux too, once, with the runtime's `dex2oat` (#5706).

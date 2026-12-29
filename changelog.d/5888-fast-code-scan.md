---
kind: changed
---
`host_app` on x86-64 Linux loads a native library faster: the scan of its code for reads of the thread pointer runs on several threads and decodes instructions without building the ones that have no 0x64 prefix byte, with the same findings and the same message (#5888).

---
kind: fixed
---
The patched QEMU of `scripts/qemu-build.sh` no longer runs old code after a guest remaps a 2 MiB page, a bug of QEMU 11.1.3 (#1654).

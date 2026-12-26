---
kind: changed
---
Unpacking an Xcode `.xip` writes files of up to 1 MiB on four threads of their own (#5160). Files are still created in archive order.

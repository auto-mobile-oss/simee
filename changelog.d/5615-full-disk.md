---
kind: added
---
A full disk on the host no longer corrupts an Android device: what the guest writes waits until there is space again, and `simee info` (`disk_full`) and the console's `disk status` say so. Before, the guest got an I/O error.

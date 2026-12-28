---
kind: added
---
When the host's disk is full, what an Android guest writes waits until there is space again, and `simee info` (`disk_full`) and the console's `disk status` say so. Before, the guest got an I/O error.

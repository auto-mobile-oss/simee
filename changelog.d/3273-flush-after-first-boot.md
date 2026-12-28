---
kind: changed
---
What an Android app has saved survives a power cut or a crash of the host by default (#3273). Once a new device has finished
its first boot, what its guest flushes reaches the drive; a cut before that starts the first boot over. `-disk-cache unsafe`
is the old behavior.

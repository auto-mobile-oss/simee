---
kind: fixed
---
Linux with KVM (#4820): stopping the emulator no longer depends on starting one more thread, so a host that is out of threads can't leave it hanging.

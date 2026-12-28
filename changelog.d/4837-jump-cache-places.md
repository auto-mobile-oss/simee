---
kind: changed
---
simee's own x86-64 CPU (#4837) finds the target of an indirect jump in its jump cache more often: two addresses in the same 16 bytes no longer
take turns there. With 4 vCPUs compiling an app on the device takes 4 to 5% less time.

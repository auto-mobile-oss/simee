---
kind: fixed
---
On a host without an adb key, such as a new CI runner, the first device emu booted could stay `unauthorized` in adb for good. emu now makes the key before the boot, as adb does on first use (#5662).

---
kind: fixed
---
emu: on a computer without an adb key, the first device could stay `unauthorized` for good when adb started at the same moment and replaced the key emu had just made (#6052). emu now waits about 2 seconds, once per computer, until the key is settled.

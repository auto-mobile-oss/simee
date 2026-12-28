---
kind: fixed
---
A power cut within about half a minute of making an Android device could leave its `config.ini` empty, and `emu` then refused to
start it (#3273). The device's settings are on the drive when `emu` says it is created.

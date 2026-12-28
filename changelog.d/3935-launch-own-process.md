---
kind: fixed
---
Android `launch` of an app whose launcher activity runs in a process of its own, as the Google app's does, answers with that process's `pid` at once. It used to wait 3 s and answer null (#3935).

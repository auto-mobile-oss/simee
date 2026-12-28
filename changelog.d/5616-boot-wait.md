---
kind: changed
---
`simee boot` waits up to 300 s by default, as `simee boot-many` and the API do (it was 120 s, too short for several devices on a slow disk). From 120 s on, it says what it is still waiting for.

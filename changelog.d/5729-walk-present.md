---
kind: changed
---
A stamped prototype checks its spec faster at its start on Android: for each node only the fields it has and the ones it must have are looked at, not every field its type may have (#5729).

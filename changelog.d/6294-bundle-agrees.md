---
kind: fixed
---
A recording's exported bundle keeps the sound that isn't in its WebM, and its manifest agrees with it: each file it names is in the bundle, and each one left out is in `redaction.omitted` with the reason in `redaction.omitted_why` (#6294).

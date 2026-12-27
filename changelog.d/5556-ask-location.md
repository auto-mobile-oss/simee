---
kind: fixed
---
ProtoViewer asks for location when an open prototype calls `permissions.request` for it, instead of leaving that to Android's settings, and the prototype's `location` updates start with the grant. A prototype saved on CtrlProxy's launcher can also ask with `location.request`; the time in the prompt doesn't count against the call's deadline.

---
kind: fixed
---
ProtoViewer asks for location when an open prototype calls `location.request`, instead of answering `permission_denied` until the user allowed it in Android's settings. The time in the prompt doesn't count against the call's deadline.

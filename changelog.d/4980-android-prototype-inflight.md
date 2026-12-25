---
kind: fixed
---
The Android prototype agent (#4980): the event a platform call sends when it finishes counts the calls its `onSuccess` or `onError` start in `inFlight`, and still comes before their events.

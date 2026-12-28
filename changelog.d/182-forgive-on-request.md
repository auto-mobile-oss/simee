---
kind: fixed
---
Network inspection no longer takes a host for pinned while requests to it are being decrypted: a request clears the app's early closes as it is logged, not when its connection ends, so a kept-alive connection counts.

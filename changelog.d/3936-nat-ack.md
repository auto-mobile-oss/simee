---
kind: changed
---
The Android guest's network answers small writes without a 10 ms wait: the NAT acknowledges at once, so an app that sends a request in two parts isn't held between them (#3936).

---
kind: fixed
---
On Windows the shaping proxy lets go of a connection it ends (a host going offline, inspection turned
off) at once, not when the app closes its end (#5010): shutting a socket there doesn't wake the thread
reading it, so its thread and sockets stayed.

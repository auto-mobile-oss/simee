---
kind: fixed
---
A guest that hangs in the middle of a write no longer keeps simee's connection to it, and the threads that carry
it, for good (#5061): the connection ends once the next write has waited 30 seconds. On Windows dropping a kept
guest shell wakes its reader at once, and a connection the guest closes first lets go of both its threads.

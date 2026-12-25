---
kind: fixed
---
A guest that hangs in the middle of a write no longer keeps simee's connection to it, and the threads that carry
it, for good (#5061): the connection ends once the write has waited 30 seconds. On Windows a kept guest
shell and a connection the guest closed first let go of their threads at once.

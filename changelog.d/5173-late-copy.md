---
kind: fixed
---
`emu` keeps a graphics buffer's memory for 100 ms after the guest frees it, unless the guest needs the space, so a copy the renderer starts in that time still has it. Before, such a copy could find nothing there, or write into the buffer that got the memory next (#5173).

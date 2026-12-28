---
kind: changed
---
Installing SDK packages is faster (#5160): SHA-1 uses the CPU's own instructions, and a system image is unpacked on one thread while another writes it, zero blocks left as holes.

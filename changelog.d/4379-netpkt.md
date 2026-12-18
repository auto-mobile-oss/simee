---
kind: added
---
The userspace network stack's header math proved with Aeneas (#4379): the IPv4, TCP and UDP length
checks and IPv4 fragmentation moved into `simee-emu-netpkt`, and `verify/` proves in Lean that no
header a guest writes can make them panic, that every slice of a guest frame they bound is inside
it, that fragments carry exact lengths and offsets and cover a datagram once, and that the checksum
fold is the Internet checksum of its sum (docs/verification.md). Frames whose IPv4 header is shorter
than 20 bytes are no longer treated as TCP control frames.

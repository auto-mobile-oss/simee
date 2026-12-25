---
kind: fixed
---
x86-64 translator: `iret` from a 16-bit stack to 64-bit code no longer wraps RSP at 64 KiB (#4834), and the flags from before
an `fcomi`, `fcomip`, `fucomi` or `fucomip` are kept for a CPU that sets none when the compare's exception isn't masked (#4839).

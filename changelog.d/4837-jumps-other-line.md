---
kind: changed
---
Android on x86-64 Linux without KVM: code that jumps between many small pieces close together, as a bytecode interpreter does, runs faster. A call to
one of 8 addresses in the same 64 bytes takes 17 ns in place of 123 (#4837).

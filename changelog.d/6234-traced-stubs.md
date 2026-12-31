---
kind: changed
---
Native arm64 user code (`EMU_ARM_NATIVE=1`, experimental and off by default) now traces its stub threads with `ptrace`
for as long as they live. A trapped system call or fault costs more than before, a host must allow `ptrace`, and a host
with SME gets no stub (#6234).

---
kind: fixed
---
`emu` on arm64 Linux keeps a graphics buffer's memory until the guest's mapping of it is gone, as it does on x86_64: `KVM_RUN failed: Bad address` could end the VM when the renderer freed the buffer first. On macOS and Linux, a mapping that fails half way now leaves nothing behind, and a buffer never takes the place of another (#5056).

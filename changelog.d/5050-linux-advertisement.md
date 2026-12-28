---
kind: fixed
---
On Linux, `emu` now also advertises itself where the stock emulator does, `$XDG_RUNTIME_DIR/avd/running` (`/run/user/<uid>/avd/running` without that variable), so other tools find its ports and its gRPC service. On x86_64 Linux emu's own board now serves `-grpc`, which was silently ignored there; the QEMU board says it can't (#5050).

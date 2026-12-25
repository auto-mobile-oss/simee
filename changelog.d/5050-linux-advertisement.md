---
kind: fixed
---
On Linux, `emu` now also advertises itself where the stock emulator does, `$XDG_RUNTIME_DIR/avd/running` (`/run/user/<uid>/avd/running` without that variable), so other tools find its ports and its gRPC service. AutoMobile's audio tools failed for want of it (#5050).

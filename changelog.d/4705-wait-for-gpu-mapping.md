---
kind: fixed
---
Linux with KVM: an app, System UI or SurfaceFlinger no longer dies now and then with SIGILL while
it draws (#4705). QEMU answered that a GPU buffer was mapped just before the guest could use it;
`emu` now waits until it can.

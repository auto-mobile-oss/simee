---
kind: fixed
---
x86_64 Linux with KVM: Android XR's system interface no longer crashes on a warm start because its textures took too long to copy
([#5591](https://github.com/auto-mobile-oss/simee/issues/5591)). `emu` now has KVM map a new graphics buffer of 1 to 256 MB in one step (Linux 6.11 or
newer, and a CPU whose accessed bits KVM can use: `/sys/module/kvm_intel/parameters/eptad` isn't `N`), where the guest stopped at each 4 KB page of it, and a buffer that goes no longer takes the guest's other memory mappings along (Linux 6.12 or newer).

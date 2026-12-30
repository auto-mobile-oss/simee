---
kind: fixed
---
Android XR's SystemUI no longer crashes as it starts on x86_64 Linux hosts whose KVM can't fill graphics memory ahead of the guest, such as Intel hosts with `kvm_intel.eptad=N`: `emu` puts 2 MB pages behind the headset's buffers there (#5900).

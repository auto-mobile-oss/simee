# crates/emu-kvm: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Linux KVM on `kvm-ioctls`: `open` (checks `/dev/kvm` and says how to get access), `Vm` (memory slots, `KVM_IRQ_LINE`, ioeventfd, irqfd, the arm64 vGICv3), `Vcpu` and its decoded exits, `Kicks` (signals that force vCPU threads out of `KVM_RUN`). Linux only; `x86_tests.rs` drives real-mode guests on a host with `/dev/kvm` (CI's Linux job).



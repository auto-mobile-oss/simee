# crates/emu-kvm: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Linux KVM on `kvm-ioctls`: `open` (checks `/dev/kvm` and says how to get access), `Vm` (memory slots, `KVM_IRQ_LINE`, ioeventfd, irqfd, the arm64 vGICv3), `Vcpu` and its decoded exits, `Kicks` (forcing vCPU threads out of `KVM_RUN`). Linux only, but for `slots.rs` and `kick_table.rs`; `x86_tests.rs` drives real-mode guests on a host with `/dev/kvm` (CI's Linux job).

- `access.rs` (why `/dev/kvm` can't be used and what the user does about it, from the `errno` and the user's groups)
- `cpuid.rs` (what `cpuid` tells an x86 guest: the host's list with each vCPU's APIC ID and one package of single-threaded cores; pure)
- `irqchip.rs` (x86's split interrupt controller: `split_irqchip`, `signal_msi`, the GSI routes for IOAPIC EOIs and MSI irqfds)
- `kick.rs` (`Kicks`: `kick_table.rs` over real threads: the vCPU's `immediate_exit` and a signal force it out of `KVM_RUN`)
- `kick_table.rs` (`KickTable`: which vCPU threads run, and the order of a kick's steps that keeps one from being lost as a vCPU enters; pure, on every host)
- `kvm.rs` (`/dev/kvm` itself: opening it, what this host's KVM has, creating a VM, the crate's errors)
- `ready.rs` (memory mapped into a running x86 guest filled before the guest uses it, through a spare vCPU that never runs, and a slot that goes without the others' mappings)
- `slots.rs` (`Slots`: which memory slots are in use and for what; a call the kernel fails changes nothing; pure, on every host)
- `state.rs` (an x86_64 vCPU's whole register state read and written at once, exact CPUID answers, and KVM's counts of its exits and of the instructions it emulated; what `emu-x86diff` drives)
- `tsc.rs` (an x86 guest's time: a vCPU's TSC offset and its armed deadline, whether it is idle, the VM's kvm-clock, the host's TSC)
- `vcpu.rs` (`Vcpu` and its decoded exits (`Exit`): MMIO and power events remain after the kernel handles WFI, the timer, PSCI and the GIC; on x86 also port accesses at their width, IOAPIC EOIs and triple faults, and `describe` for a fault's registers)
- `vm.rs` (`Vm`: guest memory slots, IRQ lines, ioeventfds and irqfds, the in-kernel GIC (v3, or v2 on a GICv2-only host), and its halt polling)
- `x86.rs` (an x86_64 vCPU's state before it runs: `set_cpuid`, `set_firmware_state`, `set_long_mode`)

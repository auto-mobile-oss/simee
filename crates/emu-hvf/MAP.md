# crates/emu-hvf: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`Vm` (GIC, RAM mapping, SPIs), `Vcpu` (run/regs/vtimer), `GuestRam`, `SharedMap` (a file or shared memory object mapped shared: the display server's frame ring), `SharedView` (a client's read-only mapping of one) and `shm` (`shm_open` through rustix). `GuestRam`, `SharedMap` and `host` (thread QoS, process liveness) build on any unix host; the hypervisor (`hv.rs`) is Apple silicon only.



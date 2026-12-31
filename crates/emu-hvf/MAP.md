# crates/emu-hvf: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`Vm` (GIC, RAM mapping, SPIs), `Vcpu` (run/regs/vtimer), `GuestRam`, `SharedMap` (a file or shared memory object mapped shared: the display server's frame ring), `SharedView` (a client's read-only mapping of one) and `shm` (`shm_open` through rustix). `GuestRam`, `SharedMap` and `host` (thread QoS, process liveness) build on any unix host; the hypervisor (`hv.rs`) is Apple silicon only.

- `ffi.rs` (raw Hypervisor.framework declarations (arm64); newer functions are looked up at run time so a missing symbol can't stop dyld loading the binary)
- `host.rs` (host thread and process operations std and rustix don't wrap: thread QoS classes, process liveness, which start of the host this is, giving freed heap memory back to the host, and whether a socket's peer has read it all)
- `ram.rs` (`GuestRam`: guest RAM addressed by guest physical address, anonymous, in two pieces around a device hole, or another process's shared memory fd, followed by address space nobody can access, with `preadv`/`pwritev` and host ranges for native libraries, and a listener for what the host writes; `HostMemory`, the owner of mapped host memory, and `RamRange`, a part of some RAM as one)
- `shared.rs` (`SharedMap` and `SharedView`: a file mapped shared and writable, read by other processes through the file; the display server's frame ring)
- `shm.rs` (POSIX shared memory objects (`shm_open`) for frame rings, with no file on disk; `Unsupported` off unix)
- `win.rs` (the few kernel32 calls guest RAM, the shared map and process checks need on Windows, declared here without a binding crate)
